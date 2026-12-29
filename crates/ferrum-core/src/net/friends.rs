//! Друзья: видим, кто в сети, какой пинг и каким путём идёт соединение (напрямую или через relay).
//! Работает через тот же P2P (iroh), что и туннель. Код друга = публичный ключ. С вами разговаривают только те,
//! кого вы добавили в список; чужие попытки подключиться отклоняются.
//! Тем же узлом друг получает описание открытого мира (`share`) и заходит в него через туннель.
use super::share::{self, HostLink, Hosting, ShareSlot, JOIN_ALPN};
use super::tunnel::{self, selected_path, PathKind};
use crate::paths::Paths;
use anyhow::{anyhow, Result};
use iroh::endpoint::{presets, ConnectionError, VarInt};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};

pub const FRIENDS_ALPN: &[u8] = b"ferrum/friends/1";
const POLL_EVERY: Duration = Duration::from_secs(10);
const PRESENCE_GRACE_SECS: u64 = 35;
/// Код закрытия «вас нет в моём списке друзей».
const NOT_FRIENDS: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Friend {
    /// Код друга (публичный ключ).
    pub id: String,
    /// Имя, которое вы дали другу.
    pub name: String,
    /// Длинный код с адресом ретранслятора: с ним друг находится и без поиска по DNS.
    #[serde(default)]
    pub addr: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Hello {
    name: String,
    status: String,
    /// Открытый мир, в который можно зайти (старые версии лаунчера это поле не присылают).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hosting: Option<Hosting>,
}

#[derive(Clone, Debug, Default)]
pub struct FriendState {
    pub online: bool,
    pub rtt_ms: Option<u32>,
    pub path: Option<PathKind>,
    /// Имя, под которым друг представился сам.
    pub nick: String,
    /// «В меню», «Играет в …» и т.п.
    pub status: String,
    /// Когда последний раз видели в сети (unix, секунды).
    pub last_seen: u64,
    /// Друг открыл мир — можно «Играть вместе».
    pub hosting: Option<Hosting>,
    /// Последняя ошибка связи при опросе.
    pub last_error: Option<String>,
    /// Друг не добавил ваш код к себе.
    pub rejected: bool,
}

fn dir(paths: &Paths) -> PathBuf {
    paths.root.join("friends")
}

pub fn load_friends(paths: &Paths) -> Vec<Friend> {
    std::fs::read_to_string(dir(paths).join("friends.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_friends(paths: &Paths, list: &[Friend]) -> Result<()> {
    std::fs::create_dir_all(dir(paths))?;
    crate::util::write_atomic(&dir(paths).join("friends.json"), serde_json::to_string_pretty(list)?.as_bytes())?;
    Ok(())
}

/// Постоянный ключ этого компьютера: код друга не меняется между запусками.
fn identity(paths: &Paths) -> SecretKey {
    let file = dir(paths).join("identity.key");
    if let Ok(b) = std::fs::read(&file) {
        if let Ok(arr) = <[u8; 32]>::try_from(b.as_slice()) {
            return SecretKey::from_bytes(&arr);
        }
    }
    let key = SecretKey::generate();
    let _ = std::fs::create_dir_all(dir(paths));
    let _ = crate::util::write_atomic(&file, &key.to_bytes());
    key
}

/// Ваш код для друзей, не поднимая сеть (по сохранённому ключу).
pub fn my_code(paths: &Paths) -> String {
    identity(paths).public().to_string()
}

pub fn parse_code(s: &str) -> Result<String> {
    let addr = super::tunnel::parse_ticket(s).map_err(|_| anyhow!("{}", crate::i18n::tr("некорректный код друга")))?;
    Ok(addr.id.to_string())
}

/// Адрес друга: из его длинного кода (если он от этого же друга), иначе по одному ключу.
fn friend_addr(id: &str, code: &str) -> Option<EndpointAddr> {
    let known = tunnel::parse_ticket(code).ok().filter(|a| a.id.to_string() == id);
    known.or_else(|| id.parse::<EndpointId>().ok().map(Into::into))
}

/// Ошибка «друг не добавил вас».
#[derive(Debug)]
pub struct NotFriends;

impl std::fmt::Display for NotFriends {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::i18n::tr("друг не добавил ваш код к себе в список"))
    }
}
impl std::error::Error for NotFriends {}

pub(crate) fn closed_as_stranger(conn: &iroh::endpoint::Connection) -> bool {
    matches!(conn.close_reason(), Some(ConnectionError::ApplicationClosed(c)) if c.error_code == VarInt::from_u32(NOT_FRIENDS))
}

pub struct Presence {
    pub my_id: String,
    /// Что отправлять другу: ключ вместе с адресом ретранслятора.
    pub my_code: String,
    ep: Endpoint,
    state: Arc<Mutex<HashMap<String, FriendState>>>,
    me: Arc<Mutex<Hello>>,
    friends: Arc<Mutex<HashSet<String>>>,
    wake: Arc<Notify>,
    stop: watch::Sender<bool>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

async fn ask(ep: &Endpoint, target: impl Into<EndpointAddr>, me: &Hello) -> Result<(Hello, Option<(PathKind, u32)>)> {
    let conn = tokio::time::timeout(Duration::from_secs(20), ep.connect(target, FRIENDS_ALPN)).await.map_err(|_| anyhow!("timeout"))??;
    let talk = async {
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&serde_json::to_vec(me)?).await?;
        send.finish()?;
        let bytes = tokio::time::timeout(Duration::from_secs(8), recv.read_to_end(4096)).await.map_err(|_| anyhow!("timeout"))??;
        Ok::<Hello, anyhow::Error>(serde_json::from_slice(&bytes)?)
    };
    let hello = talk.await.map_err(|e| if closed_as_stranger(&conn) { NotFriends.into() } else { e })?;
    let path = selected_path(&conn);
    conn.close(0u32.into(), b"bye");
    Ok((hello, path))
}

/// Отвечает на запрос статуса.
async fn serve_friend(conn: iroh::endpoint::Connection, me: Arc<Mutex<Hello>>, slot: ShareSlot) {
    if let Ok((mut send, mut recv)) = conn.accept_bi().await {
        let _ = recv.read_to_end(4096).await;
        let mut reply = me.lock().unwrap().clone();
        reply.hosting = slot.current().map(|s| s.hosting());
        let _ = send.write_all(&serde_json::to_vec(&reply).unwrap_or_default()).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    }
}

/// Входящее соединение: чужим (не из списка) отказывает, друзьям — статус, сборка или туннель в игру.
async fn serve_incoming(conn: iroh::endpoint::Connection, me: Arc<Mutex<Hello>>, friends: Arc<Mutex<HashSet<String>>>, slot: ShareSlot) {
    let remote = conn.remote_id().to_string();
    if !friends.lock().unwrap().contains(&remote) {
        conn.close(NOT_FRIENDS.into(), b"not friends");
        return;
    }
    let alpn = conn.alpn().to_vec();
    if alpn == JOIN_ALPN {
        share::serve(conn, move || slot.current()).await;
    } else if alpn == tunnel::ALPN {
        tunnel::serve_shared(conn, slot).await;
    } else {
        serve_friend(conn, me, slot).await;
    }
}

impl Presence {
    /// Запускает узел: отвечает друзьям и раз в 10 секунд опрашивает их. `slot` — что открыто для друзей.
    pub async fn start(paths: &Paths, name: &str, slot: ShareSlot) -> Result<Presence> {
        let ep = Endpoint::builder(presets::N0)
            .secret_key(identity(paths))
            .alpns(vec![FRIENDS_ALPN.to_vec(), JOIN_ALPN.to_vec(), tunnel::ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| anyhow!("{}", crate::tf!("не удалось запустить P2P-узел: {}", e)))?;
        let my_id = ep.id().to_string();
        match tokio::time::timeout(Duration::from_secs(30), ep.online()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => bail!("{}", crate::tf!("P2P-узел не смог подключиться к ретранслятору: {}", e)),
            Err(_) => bail!("{}", crate::i18n::tr("P2P-узел не подключился к ретранслятору за 30 секунд. Проверьте интернет или VPN.")),
        }
        let my_code = super::tunnel::encode_ticket(&ep.addr());
        let book = paths.clone();
        let state: Arc<Mutex<HashMap<String, FriendState>>> = Arc::default();
        let me = Arc::new(Mutex::new(Hello { name: name.to_string(), ..Hello::default() }));
        let friends: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(load_friends(paths).into_iter().map(|f| f.id).collect()));
        let wake = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = watch::channel(false);

        // входящие: отвечаем только друзьям
        {
            let (ep, me, friends, mut stop) = (ep.clone(), me.clone(), friends.clone(), stop_rx.clone());
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        inc = ep.accept() => {
                            let Some(inc) = inc else { break };
                            let (me, friends, slot) = (me.clone(), friends.clone(), slot.clone());
                            tokio::spawn(async move {
                                if let Ok(conn) = inc.await {
                                    serve_incoming(conn, me, friends, slot).await;
                                }
                            });
                        }
                        _ = stop.changed() => break,
                    }
                }
            });
        }
        // опрос друзей
        {
            let (ep, me, friends, state, wake, mut stop) = (ep.clone(), me.clone(), friends.clone(), state.clone(), wake.clone(), stop_rx);
            tokio::spawn(async move {
                loop {
                    let ids: Vec<String> = friends.lock().unwrap().iter().cloned().collect();
                    let hello = me.lock().unwrap().clone();
                    let addrs: HashMap<String, String> = load_friends(&book).into_iter().map(|f| (f.id, f.addr)).collect();
                    let mut set = tokio::task::JoinSet::new();
                    for id in ids {
                        let (ep, hello) = (ep.clone(), hello.clone());
                        let target = friend_addr(&id, addrs.get(&id).map_or("", String::as_str));
                        set.spawn(async move {
                            let r = match target {
                                Some(target) => ask(&ep, target, &hello).await,
                                None => Err(anyhow!("bad id")),
                            };
                            (id, r)
                        });
                    }
                    while let Some(joined) = set.join_next().await {
                        let Ok((id, res)) = joined else { continue };
                        let mut st = state.lock().unwrap();
                        let e = st.entry(id).or_default();
                        match res {
                            Ok((h, path)) => {
                                e.online = true;
                                e.rejected = false;
                                e.nick = h.name;
                                e.status = h.status;
                                e.hosting = h.hosting;
                                e.last_seen = now();
                                e.path = path.map(|p| p.0);
                                e.rtt_ms = path.map(|p| p.1);
                                e.last_error = None;
                            }
                            Err(err) => {
                                e.rejected = err.is::<NotFriends>();
                                e.last_error = Some(format!("{err:#}"));
                                let recent = e.last_seen > 0 && now().saturating_sub(e.last_seen) <= PRESENCE_GRACE_SECS;
                                e.online = !e.rejected && recent;
                                if !e.online {
                                    e.hosting = None;
                                    e.rtt_ms = None;
                                    e.path = None;
                                }
                            }
                        }
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(POLL_EVERY) => {}
                        // список друзей изменился — спрашиваем сразу
                        _ = wake.notified() => {}
                        _ = stop.changed() => break,
                    }
                }
                ep.close().await;
            });
        }
        Ok(Presence { my_id, my_code, ep, state, me, friends, wake, stop: stop_tx })
    }

    /// Связь с другом для «Играть вместе»: через этот же узел, чтобы друг узнал нас по ключу.
    pub fn link(&self, friend: &Friend) -> Option<HostLink> {
        friend_addr(&friend.id, &friend.addr).map(|addr| HostLink { ep: self.ep.clone(), addr })
    }

    pub fn set_me(&self, name: &str, status: &str) {
        let mut m = self.me.lock().unwrap();
        m.name = name.to_string();
        m.status = status.to_string();
    }

    /// Обновляет список разрешённых друзей (после добавления/удаления).
    pub fn set_friends(&self, ids: Vec<String>) {
        *self.friends.lock().unwrap() = ids.into_iter().collect();
        self.wake.notify_one();
    }

    pub fn snapshot(&self) -> HashMap<String, FriendState> {
        self.state.lock().unwrap().clone()
    }

    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_grace_window_tolerates_one_missed_poll() {
        let last_seen = 1_000u64;
        assert!(last_seen > 0 && 1_020u64.saturating_sub(last_seen) <= PRESENCE_GRACE_SECS);
        assert!(!(last_seen > 0 && 1_040u64.saturating_sub(last_seen) <= PRESENCE_GRACE_SECS));
    }

    #[test]
    fn friends_file_roundtrip_and_identity_is_stable() {
        let base = std::env::temp_dir().join(format!("ferrum-friends-{}", std::process::id()));
        let paths = Paths::at(&base);
        assert!(load_friends(&paths).is_empty());
        let list = vec![Friend { id: my_code(&paths), name: "Вася".into(), addr: String::new() }];
        save_friends(&paths, &list).unwrap();
        assert_eq!(load_friends(&paths), list);
        assert_eq!(my_code(&paths), my_code(&paths));
        assert!(parse_code(&my_code(&paths)).is_ok());
        assert!(parse_code("не код").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    async fn local_ep() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .alpns(vec![FRIENDS_ALPN.to_vec()])
            .bind()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn presence_protocol_answers_friends_and_rejects_strangers() {
        let (a, b, stranger) = (local_ep().await, local_ep().await, local_ep().await);
        let me = Arc::new(Mutex::new(Hello { name: "Алиса".into(), status: "В лаунчере".into(), hosting: None }));
        let friends: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new([b.id().to_string()].into_iter().collect()));
        let (a2, me2, fr2) = (a.clone(), me.clone(), friends.clone());
        tokio::spawn(async move {
            while let Some(inc) = a2.accept().await {
                let (m, f) = (me2.clone(), fr2.clone());
                tokio::spawn(async move {
                    if let Ok(conn) = inc.await {
                        serve_incoming(conn, m, f, ShareSlot::default()).await;
                    }
                });
            }
        });
        let hello = Hello { name: "Боб".into(), ..Hello::default() };
        let (got, path) = ask(&b, a.addr(), &hello).await.expect("friend answered");
        assert_eq!(got.name, "Алиса");
        assert_eq!(got.status, "В лаунчере");
        assert!(path.is_some());
        let refused = ask(&stranger, a.addr(), &hello).await.expect_err("stranger must be rejected");
        assert!(refused.is::<NotFriends>(), "{refused:#}");
    }

    /// Весь путь «Играть вместе» на одной машине: статус → описание сборки → файлы → туннель в мир.
    #[tokio::test]
    async fn friend_gets_the_pack_and_enters_the_world() {
        use crate::net::share::{Invite, Owner, Share, WorldKind};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // «мир»: эхо на локальном порту
        let world = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = world.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = world.accept().await {
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });

        let base = std::env::temp_dir().join(format!("ferrum-join-net-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let gd = base.join("host");
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        for (path, data) in [
            ("mods/a.jar", big.as_slice()),
            ("mods/1.7.10/b.jar", b"bbb".as_slice()),
            ("mods/off.jar.disabled", b"x"),
            ("mods/notes.txt", b"x"),
            ("config/x.cfg", b"speed=1"),
            ("config/x.cfg.bak", b"old"),
            ("config/bot.toml", b"botToken = \"MTAxNDk4ODc2NTQzMjEwOTg3Ng.abcdef\""),
            ("config/web_password.txt", b"1"),
            ("saves/w/level.dat", b"world"),
            ("options.txt", b"fov:1"),
        ] {
            let f = gd.join(path);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, data).unwrap();
        }
        let invite = Invite {
            title: "Наша сборка".into(),
            host_nick: "Алиса".into(),
            world: WorldKind::Lan,
            online_mode: true,
            mc_version: "1.7.10".into(),
            loader: crate::loaders::Loader::Forge,
            loader_version: Some("10.13.4.1614-1.7.10".into()),
            files: vec![],
        };
        let slot = ShareSlot::default();
        slot.set(Owner::Game, Some(Share::build(invite, port, Some(&gd), &Default::default())));

        let host = Endpoint::builder(presets::Minimal)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .alpns(vec![FRIENDS_ALPN.to_vec(), JOIN_ALPN.to_vec(), tunnel::ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let (guest, stranger) = (local_ep().await, local_ep().await);
        let me = Arc::new(Mutex::new(Hello { name: "Алиса".into(), ..Hello::default() }));
        let friends: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new([guest.id().to_string()].into_iter().collect()));
        {
            let (host, slot) = (host.clone(), slot.clone());
            tokio::spawn(async move {
                while let Some(inc) = host.accept().await {
                    let (me, friends, slot) = (me.clone(), friends.clone(), slot.clone());
                    tokio::spawn(async move {
                        if let Ok(conn) = inc.await {
                            serve_incoming(conn, me, friends, slot).await;
                        }
                    });
                }
            });
        }

        let (status, _) = ask(&guest, host.addr(), &Hello::default()).await.unwrap();
        let hosting = status.hosting.expect("мир виден другу");
        assert_eq!((hosting.title.as_str(), hosting.mods), ("Наша сборка", 2));

        let link = HostLink { ep: guest.clone(), addr: host.addr() };
        let got = link.invite().await.unwrap();
        let mut paths: Vec<&str> = got.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, ["config/x.cfg", "mods/1.7.10/b.jar", "mods/a.jar"]);

        let dir = base.join("guest");
        let wanted: Vec<_> = got.files.iter().map(|f| (f.clone(), dir.join(&f.path))).collect();
        let progress = crate::progress::Progress::new();
        link.files(&wanted, &progress).await.unwrap();
        for (_, dest) in &wanted {
            let rel = dest.strip_prefix(&dir).unwrap();
            assert_eq!(std::fs::read(dest).unwrap(), std::fs::read(gd.join(rel)).unwrap(), "{rel:?}");
        }
        assert_eq!(progress.done_bytes(), got.files.iter().map(|f| f.size).sum::<u64>());
        // повторный вызов ничего не качает
        link.files(&wanted, &progress).await.unwrap();

        let j = tunnel::join_shared(guest.clone(), host.addr(), 0).await.unwrap();
        let mut c = tokio::net::TcpStream::connect(j.local_addr).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut buf)).await.expect("таймаут").unwrap();
        assert_eq!(&buf, b"ping");
        j.stop();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // общий узел после туннеля жив
        assert!(link.invite().await.is_ok());

        let outsider = HostLink { ep: stranger, addr: host.addr() };
        let refused = outsider.invite().await.expect_err("чужой не получает сборку");
        assert!(refused.is::<NotFriends>(), "{refused:#}");

        // мир закрыли — сборку больше не отдают
        slot.set(Owner::Game, None);
        assert!(link.invite().await.is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
