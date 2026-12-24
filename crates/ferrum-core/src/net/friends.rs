//! Друзья: видим, кто в сети, какой пинг и каким путём идёт соединение (напрямую или через relay).
//! Работает через тот же P2P (iroh), что и туннель. Код друга = публичный ключ. С вами разговаривают только те,
//! кого вы добавили в список; чужие попытки подключиться отклоняются.
use super::tunnel::{selected_path, PathKind};
use crate::paths::Paths;
use anyhow::{anyhow, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

pub const FRIENDS_ALPN: &[u8] = b"ferrum/friends/1";
const POLL_EVERY: Duration = Duration::from_secs(20);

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

pub struct Presence {
    pub my_id: String,
    /// Что отправлять другу: ключ вместе с адресом ретранслятора.
    pub my_code: String,
    state: Arc<Mutex<HashMap<String, FriendState>>>,
    me: Arc<Mutex<Hello>>,
    friends: Arc<Mutex<HashSet<String>>>,
    stop: watch::Sender<bool>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

async fn ask(ep: &Endpoint, target: impl Into<iroh::EndpointAddr>, me: &Hello) -> Result<(Hello, Option<(PathKind, u32)>)> {
    let conn = tokio::time::timeout(Duration::from_secs(20), ep.connect(target, FRIENDS_ALPN)).await.map_err(|_| anyhow!("timeout"))??;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&serde_json::to_vec(me)?).await?;
    send.finish()?;
    let bytes = tokio::time::timeout(Duration::from_secs(8), recv.read_to_end(4096)).await.map_err(|_| anyhow!("timeout"))??;
    let hello: Hello = serde_json::from_slice(&bytes)?;
    let path = selected_path(&conn);
    conn.close(0u32.into(), b"bye");
    Ok((hello, path))
}

/// Отвечает на запрос друга; чужим (не из списка) отказывает.
async fn serve_friend(conn: iroh::endpoint::Connection, me: Arc<Mutex<Hello>>, friends: Arc<Mutex<HashSet<String>>>) {
    let remote = conn.remote_id().to_string();
    if !friends.lock().unwrap().contains(&remote) {
        conn.close(1u32.into(), b"not friends");
        return;
    }
    if let Ok((mut send, mut recv)) = conn.accept_bi().await {
        let _ = recv.read_to_end(4096).await;
        let reply = serde_json::to_vec(&*me.lock().unwrap()).unwrap_or_default();
        let _ = send.write_all(&reply).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    }
}

impl Presence {
    /// Запускает узел: отвечает друзьям и раз в 20 секунд опрашивает их.
    pub async fn start(paths: &Paths, name: &str) -> Result<Presence> {
        let ep = Endpoint::builder(presets::N0)
            .secret_key(identity(paths))
            .alpns(vec![FRIENDS_ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| anyhow!("{}", crate::tf!("не удалось запустить P2P-узел: {}", e)))?;
        let my_id = ep.id().to_string();
        let _ = tokio::time::timeout(Duration::from_secs(8), ep.online()).await;
        let my_code = super::tunnel::encode_ticket(&ep.addr());
        let book = paths.clone();
        let state: Arc<Mutex<HashMap<String, FriendState>>> = Arc::default();
        let me = Arc::new(Mutex::new(Hello { name: name.to_string(), status: String::new() }));
        let friends: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(load_friends(paths).into_iter().map(|f| f.id).collect()));
        let (stop_tx, stop_rx) = watch::channel(false);

        // входящие: отвечаем только друзьям
        {
            let (ep, me, friends, mut stop) = (ep.clone(), me.clone(), friends.clone(), stop_rx.clone());
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        inc = ep.accept() => {
                            let Some(inc) = inc else { break };
                            let (me, friends) = (me.clone(), friends.clone());
                            tokio::spawn(async move {
                                if let Ok(conn) = inc.await {
                                    serve_friend(conn, me, friends).await;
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
            let (ep, me, friends, state, mut stop) = (ep.clone(), me.clone(), friends.clone(), state.clone(), stop_rx);
            tokio::spawn(async move {
                loop {
                    let ids: Vec<String> = friends.lock().unwrap().iter().cloned().collect();
                    let hello = me.lock().unwrap().clone();
                    let addrs: HashMap<String, String> = load_friends(&book).into_iter().map(|f| (f.id, f.addr)).collect();
                    let mut set = tokio::task::JoinSet::new();
                    for id in ids {
                        let (ep, hello) = (ep.clone(), hello.clone());
                        let known = addrs.get(&id).filter(|a| !a.is_empty()).and_then(|a| super::tunnel::parse_ticket(a).ok());
                        set.spawn(async move {
                            let r = match known.map(Ok).unwrap_or_else(|| id.parse::<EndpointId>().map(Into::into)) {
                                Ok(target) => ask(&ep, target, &hello).await,
                                Err(_) => Err(anyhow!("bad id")),
                            };
                            (id, r)
                        });
                    }
                    while let Some(Ok((id, res))) = set.join_next().await {
                        let mut st = state.lock().unwrap();
                        let e = st.entry(id).or_default();
                        match res {
                            Ok((h, path)) => {
                                e.online = true;
                                e.nick = h.name;
                                e.status = h.status;
                                e.last_seen = now();
                                e.path = path.map(|p| p.0);
                                e.rtt_ms = path.map(|p| p.1);
                            }
                            Err(_) => {
                                e.online = false;
                                e.rtt_ms = None;
                                e.path = None;
                            }
                        }
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(POLL_EVERY) => {}
                        _ = stop.changed() => break,
                    }
                }
                ep.close().await;
            });
        }
        Ok(Presence { my_id, my_code, state, me, friends, stop: stop_tx })
    }

    pub fn set_me(&self, name: &str, status: &str) {
        let mut m = self.me.lock().unwrap();
        m.name = name.to_string();
        m.status = status.to_string();
    }

    /// Обновляет список разрешённых друзей (после добавления/удаления).
    pub fn set_friends(&self, ids: Vec<String>) {
        *self.friends.lock().unwrap() = ids.into_iter().collect();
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
        let me = Arc::new(Mutex::new(Hello { name: "Алиса".into(), status: "В лаунчере".into() }));
        let friends: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new([b.id().to_string()].into_iter().collect()));
        let (a2, me2, fr2) = (a.clone(), me.clone(), friends.clone());
        tokio::spawn(async move {
            while let Some(inc) = a2.accept().await {
                let (m, f) = (me2.clone(), fr2.clone());
                tokio::spawn(async move {
                    if let Ok(conn) = inc.await {
                        serve_friend(conn, m, f).await;
                    }
                });
            }
        });
        let hello = Hello { name: "Боб".into(), status: String::new() };
        let (got, path) = ask(&b, a.addr(), &hello).await.expect("friend answered");
        assert_eq!(got.name, "Алиса");
        assert_eq!(got.status, "В лаунчере");
        assert!(path.is_some());
        assert!(ask(&stranger, a.addr(), &hello).await.is_err(), "stranger must be rejected");
    }
}
