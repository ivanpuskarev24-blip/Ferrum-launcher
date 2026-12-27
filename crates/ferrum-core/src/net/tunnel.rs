//! P2P-туннель TCP-порта Minecraft через iroh (QUIC, пробитие NAT, relay как запасной путь).
//!
//! Хост: `host(порт)` → «код подключения» (публичный ключ). Друг: `join(код, порт)` → локальный порт на
//! 127.0.0.1, к которому подключается игра. Драйверы и права администратора не нужны.
use super::share::{self, ShareSlot, JOIN_ALPN};
use crate::i18n::tr;
use crate::tf;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub const ALPN: &[u8] = b"ferrum/mc-tunnel/1";

/// Префикс «длинного» кода: в нём не только ключ хоста, но и его адреса (relay и прямые).
/// Так друг подключается, даже если служба поиска по ключу медленная или недоступна.
pub const TICKET_PREFIX: &str = "ferrum1:";

pub fn encode_ticket(addr: &EndpointAddr) -> String {
    match serde_json::to_vec(addr) {
        Ok(j) => format!("{TICKET_PREFIX}{}", URL_SAFE_NO_PAD.encode(j)),
        Err(_) => addr.id.to_string(),
    }
}

/// Разбирает код от хоста: длинный (`ferrum1:…`) или просто ключ. Пробелы и переносы строк при вставке игнорируются.
pub fn parse_ticket(s: &str) -> Result<EndpointAddr> {
    let t: String = s.split_whitespace().collect();
    if let Some(b) = t.strip_prefix(TICKET_PREFIX) {
        let raw = URL_SAFE_NO_PAD.decode(b).map_err(|_| anyhow!("{}", tr("некорректный код подключения")))?;
        return serde_json::from_slice(&raw).map_err(|_| anyhow!("{}", tr("некорректный код подключения")));
    }
    let id: EndpointId = t.parse().map_err(|_| anyhow!("{}", tr("некорректный код подключения")))?;
    Ok(EndpointAddr::new(id))
}

/// Каким путём идёт трафик сейчас.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathKind {
    Unknown,
    /// Напрямую между компьютерами (быстро, минимальная задержка).
    Direct,
    /// Через relay-сервер (работает всегда, но медленнее).
    Relay,
}

pub struct TunnelHost {
    /// Этот код нужно передать другу (длинный, с адресами).
    pub ticket: String,
    /// Короткий код — только ключ хоста (подойдёт, если поиск по ключу работает).
    pub short_ticket: String,
    pub addr: EndpointAddr,
    /// Сколько игровых соединений сейчас идёт через туннель.
    pub active: Arc<AtomicUsize>,
    stop: watch::Sender<bool>,
}

impl TunnelHost {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

pub struct TunnelJoin {
    /// Адрес для игры (127.0.0.1:порт).
    pub local_addr: SocketAddr,
    pub alive: Arc<AtomicBool>,
    pub active: Arc<AtomicUsize>,
    /// Сколько раз соединение с хостом пришлось восстанавливать.
    pub reconnects: Arc<AtomicU32>,
    path: Arc<AtomicU8>,
    rtt_ms: Arc<AtomicU32>,
    stop: watch::Sender<bool>,
}

impl TunnelJoin {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    pub fn path_kind(&self) -> PathKind {
        match self.path.load(Ordering::Relaxed) {
            1 => PathKind::Direct,
            2 => PathKind::Relay,
            _ => PathKind::Unknown,
        }
    }

    /// Задержка до хоста в миллисекундах (если путь уже известен).
    pub fn rtt_ms(&self) -> Option<u32> {
        match self.rtt_ms.load(Ordering::Relaxed) {
            u32::MAX => None,
            v => Some(v),
        }
    }
}

/// Выбранный путь соединения: (вид, задержка мс).
pub(crate) fn selected_path(conn: &iroh::endpoint::Connection) -> Option<(PathKind, u32)> {
    let list = conn.paths();
    for p in list.iter() {
        if p.is_selected() {
            let kind = if p.is_ip() { PathKind::Direct } else { PathKind::Relay };
            return Some((kind, p.rtt().as_millis().min(u32::MAX as u128 - 1) as u32));
        }
    }
    None
}

/// Подключение к хосту с повторами: каждая попытка до 20 с, между ними пауза.
async fn connect_retry(ep: &Endpoint, addr: &EndpointAddr, attempts: u32) -> Result<iroh::endpoint::Connection> {
    let mut last = String::new();
    for i in 0..attempts {
        match tokio::time::timeout(Duration::from_secs(20), ep.connect(addr.clone(), ALPN)).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => last = e.to_string(),
            Err(_) => last = tr("нет ответа за 20 секунд"),
        }
        if i + 1 < attempts {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    bail!("{}", tf!("не удалось подключиться к хосту: {}", last))
}

async fn pump<R, W>(mut r: R, mut w: W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let _ = tokio::io::copy(&mut r, &mut w).await;
    let _ = w.shutdown().await;
}

/// Двунаправленная перекачка: a_r→b_w и b_r→a_w. Когда одна сторона закончила — даём второй 5 с дописать хвост.
async fn bridge<AR, AW, BR, BW>(a_r: AR, a_w: AW, b_r: BR, b_w: BW)
where
    AR: AsyncRead + Unpin + Send + 'static,
    AW: AsyncWrite + Unpin + Send + 'static,
    BR: AsyncRead + Unpin + Send + 'static,
    BW: AsyncWrite + Unpin + Send + 'static,
{
    let mut t1 = tokio::spawn(pump(a_r, b_w));
    let mut t2 = tokio::spawn(pump(b_r, a_w));
    tokio::select! {
        _ = &mut t1 => { let _ = tokio::time::timeout(Duration::from_secs(5), &mut t2).await; }
        _ = &mut t2 => { let _ = tokio::time::timeout(Duration::from_secs(5), &mut t1).await; }
    }
    t1.abort();
    t2.abort();
}

/// Пробрасывает игровые соединения друга на локальный порт; порт спрашивается для каждого соединения заново
/// (мир могли переоткрыть на другом).
async fn serve<P: Fn() -> Option<u16>>(conn: iroh::endpoint::Connection, port: P, active: Arc<AtomicUsize>) {
    loop {
        let Ok((send, recv)) = conn.accept_bi().await else { break };
        let Some(local_port) = port() else { continue };
        let act = active.clone();
        tokio::spawn(async move {
            // мир может слушать только IPv6 — пробуем оба адреса
            let tcp = match TcpStream::connect(("127.0.0.1", local_port)).await {
                Ok(t) => Ok(t),
                Err(_) => TcpStream::connect(("::1", local_port)).await,
            };
            if let Ok(tcp) = tcp {
                let _ = tcp.set_nodelay(true); // Minecraft шлёт мелкие пакеты — не копим их
                act.fetch_add(1, Ordering::Relaxed);
                let (tr, tw) = tcp.into_split();
                bridge(recv, send, tr, tw).await;
                act.fetch_sub(1, Ordering::Relaxed);
            }
        });
    }
}

/// Туннель для друга из списка: ведёт в то, что открыто прямо сейчас.
pub(crate) async fn serve_shared(conn: iroh::endpoint::Connection, slot: ShareSlot) {
    serve(conn, move || slot.current().map(|s| s.port), Arc::default()).await;
}

pub async fn host_with(ep: Endpoint, local_port: u16) -> Result<TunnelHost> {
    host_endpoint(ep, local_port, ShareSlot::default()).await
}

async fn host_endpoint(ep: Endpoint, local_port: u16, slot: ShareSlot) -> Result<TunnelHost> {
    let active = Arc::new(AtomicUsize::new(0));
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let short_ticket = ep.id().to_string();
    let addr = ep.addr();
    let ticket = encode_ticket(&addr);
    let (ep2, act2) = (ep.clone(), active.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                inc = ep2.accept() => {
                    let Some(inc) = inc else { break };
                    let (act, slot) = (act2.clone(), slot.clone());
                    tokio::spawn(async move {
                        let Ok(conn) = inc.await else { return };
                        if conn.alpn() == JOIN_ALPN {
                            // сборку отдаём, только если открытый мир — тот самый порт, что и в туннеле
                            share::serve(conn, move || slot.for_port(local_port)).await;
                        } else {
                            serve(conn, move || Some(local_port), act).await;
                        }
                    });
                }
                _ = stop_rx.changed() => break,
            }
        }
        ep2.close().await;
    });
    Ok(TunnelHost { ticket, short_ticket, addr, active, stop: stop_tx })
}

/// Открывает доступ к локальному порту (сервер или открытый «для сети» мир) для друга по коду.
/// Если про этот порт известна сборка (`slot`), друг сможет поставить её и зайти в один клик.
pub async fn host(local_port: u16, slot: ShareSlot) -> Result<TunnelHost> {
    let ep = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec(), JOIN_ALPN.to_vec()])
        .bind()
        .await
        .map_err(|e| anyhow!("{}", tf!("не удалось запустить P2P-узел: {}", e)))?;
    // дать узлу связаться с relay и опубликовать адрес — иначе друг не сможет найти хоста по коду
    let _ = tokio::time::timeout(Duration::from_secs(8), ep.online()).await;
    host_endpoint(ep, local_port, slot).await
}

/// Туннель со своим узлом: узел закрывается вместе с туннелем.
pub async fn join_with(ep: Endpoint, addr: impl Into<EndpointAddr>, listen_port: u16) -> Result<TunnelJoin> {
    join_endpoint(ep, addr, listen_port, true).await
}

/// Туннель через общий узел лаунчера (друзья): сам узел остаётся работать.
pub async fn join_shared(ep: Endpoint, addr: impl Into<EndpointAddr>, listen_port: u16) -> Result<TunnelJoin> {
    join_endpoint(ep, addr, listen_port, false).await
}

async fn join_endpoint(ep: Endpoint, addr: impl Into<EndpointAddr>, listen_port: u16, own: bool) -> Result<TunnelJoin> {
    let addr: EndpointAddr = addr.into();
    let mut conn = connect_retry(&ep, &addr, 3).await?;
    // выбранный порт занят — берём любой свободный, адрес всё равно показывается на экране
    let bound = match TcpListener::bind(("127.0.0.1", listen_port)).await {
        Ok(l) => Ok(l),
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await,
    };
    let listener = bound
        .with_context(|| tf!("порт {} на этом компьютере занят", listen_port))?;
    let local_addr = listener.local_addr()?;
    let alive = Arc::new(AtomicBool::new(true));
    let active = Arc::new(AtomicUsize::new(0));
    let reconnects = Arc::new(AtomicU32::new(0));
    let path = Arc::new(AtomicU8::new(0));
    let rtt_ms = Arc::new(AtomicU32::new(u32::MAX));
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (al, act, rc, pa, rt) = (alive.clone(), active.clone(), reconnects.clone(), path.clone(), rtt_ms.clone());
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            let closed = {
                let c = conn.clone();
                async move { c.closed().await }
            };
            tokio::select! {
                acc = listener.accept() => {
                    let Ok((tcp, _)) = acc else { break };
                    let _ = tcp.set_nodelay(true);
                    let conn = conn.clone();
                    let act = act.clone();
                    tokio::spawn(async move {
                        if let Ok((send, recv)) = conn.open_bi().await {
                            act.fetch_add(1, Ordering::Relaxed);
                            let (tr, tw) = tcp.into_split();
                            bridge(tr, tw, recv, send).await;
                            act.fetch_sub(1, Ordering::Relaxed);
                        }
                    });
                }
                _ = tick.tick() => {
                    if let Some((kind, ms)) = selected_path(&conn) {
                        pa.store(if kind == PathKind::Direct { 1 } else { 2 }, Ordering::Relaxed);
                        rt.store(ms, Ordering::Relaxed);
                    }
                }
                _ = closed => {
                    // Связь с хостом оборвалась (сеть моргнула, Wi-Fi переподключился): пробуем восстановить сами.
                    pa.store(0, Ordering::Relaxed);
                    rt.store(u32::MAX, Ordering::Relaxed);
                    tokio::select! {
                        r = connect_retry(&ep, &addr, 6) => match r {
                            Ok(c) => { conn = c; rc.fetch_add(1, Ordering::Relaxed); }
                            Err(_) => break,
                        },
                        _ = stop_rx.changed() => break,
                    }
                }
                _ = stop_rx.changed() => break,
            }
        }
        al.store(false, Ordering::Relaxed);
        conn.close(0u32.into(), b"bye");
        if own {
            ep.close().await;
        }
    });
    Ok(TunnelJoin { local_addr, alive, active, reconnects, path, rtt_ms, stop: stop_tx })
}

/// Подключается к хосту по коду и поднимает локальный порт для игры.
pub async fn join(ticket: &str, listen_port: u16) -> Result<TunnelJoin> {
    // длинный код (с адресами) и короткий (только ключ) — оба
    let addr = parse_ticket(ticket)?;
    let ep = Endpoint::bind(presets::N0)
        .await
        .map_err(|e| anyhow!("{}", tf!("не удалось запустить P2P-узел: {}", e)))?;
    join_with(ep, addr, listen_port).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn local_endpoint(alpn: bool) -> Endpoint {
        let mut b = Endpoint::builder(presets::Minimal).clear_ip_transports().bind_addr("127.0.0.1:0").unwrap();
        if alpn {
            b = b.alpns(vec![ALPN.to_vec()]);
        }
        b.bind().await.unwrap()
    }

    #[tokio::test]
    async fn tcp_over_p2p_loopback() {
        // «сервер Minecraft»: эхо на случайном порту
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = echo.accept().await else { break };
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });

        let host_ep = local_endpoint(true).await;
        let sock = host_ep.bound_sockets().into_iter().find(|s| s.is_ipv4()).expect("ipv4 сокет");
        let addr = EndpointAddr::new(host_ep.id()).with_ip_addr(sock);
        let h = host_with(host_ep, echo_port).await.unwrap();

        let client_ep = local_endpoint(false).await;
        let j = join_with(client_ep, addr, 0).await.unwrap();

        let mut c = TcpStream::connect(j.local_addr).await.unwrap();
        c.write_all(b"hello minecraft").await.unwrap();
        let mut buf = [0u8; 15];
        tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut buf)).await.expect("таймаут").unwrap();
        assert_eq!(&buf, b"hello minecraft");
        assert_eq!(h.active.load(Ordering::Relaxed), 1);
        h.stop();
        j.stop();
    }

    #[test]
    fn ticket_is_parseable() {
        assert!("not a key".parse::<EndpointId>().is_err());
        assert!(parse_ticket("not a key").is_err());
        assert!(parse_ticket("ferrum1:!!!").is_err());
    }

    #[tokio::test]
    async fn long_ticket_roundtrip_and_direct_path() {
        let host_ep = local_endpoint(true).await;
        let sock = host_ep.bound_sockets().into_iter().find(|s| s.is_ipv4()).expect("ipv4 сокет");
        let addr = EndpointAddr::new(host_ep.id()).with_ip_addr(sock);
        let t = encode_ticket(&addr);
        assert!(t.starts_with(TICKET_PREFIX));
        // вставка с переносами строк тоже работает; короткий код (только ключ) — тоже
        let wrapped = format!("{}\n{}", &t[..20], &t[20..]);
        assert_eq!(parse_ticket(&wrapped).unwrap(), addr);
        assert_eq!(parse_ticket(&addr.id.to_string()).unwrap().id, addr.id);

        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = echo.accept().await else { break };
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        let h = host_with(host_ep, echo_port).await.unwrap();
        assert!(h.ticket.starts_with(TICKET_PREFIX) && h.short_ticket == h.addr.id.to_string());

        let j = join_with(local_endpoint(false).await, parse_ticket(&t).unwrap(), 0).await.unwrap();
        let mut c = TcpStream::connect(j.local_addr).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut buf)).await.expect("таймаут").unwrap();
        assert_eq!(&buf, b"ping");
        // на одной машине путь прямой; статус обновляется раз в 2 с
        let mut kind = PathKind::Unknown;
        for _ in 0..40 {
            kind = j.path_kind();
            if kind != PathKind::Unknown {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(kind, PathKind::Direct);
        assert!(j.rtt_ms().is_some());
        h.stop();
        j.stop();
    }
}
