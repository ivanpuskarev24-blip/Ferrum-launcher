//! P2P-туннель TCP-порта Minecraft через iroh (QUIC, пробитие NAT, relay как запасной путь).
//!
//! Хост: `host(порт)` → «код подключения» (публичный ключ). Друг: `join(код, порт)` → локальный порт на
//! 127.0.0.1, к которому подключается игра. Драйверы и права администратора не нужны.
use anyhow::{anyhow, Context, Result};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub const ALPN: &[u8] = b"ferrum/mc-tunnel/1";

pub struct TunnelHost {
    /// Этот код нужно передать другу.
    pub ticket: String,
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
    stop: watch::Sender<bool>,
}

impl TunnelJoin {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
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

async fn serve(conn: iroh::endpoint::Connection, local_port: u16, active: Arc<AtomicUsize>) {
    loop {
        let Ok((send, recv)) = conn.accept_bi().await else { break };
        let act = active.clone();
        tokio::spawn(async move {
            if let Ok(tcp) = TcpStream::connect(("127.0.0.1", local_port)).await {
                act.fetch_add(1, Ordering::Relaxed);
                let (tr, tw) = tcp.into_split();
                bridge(recv, send, tr, tw).await;
                act.fetch_sub(1, Ordering::Relaxed);
            }
        });
    }
}

pub async fn host_with(ep: Endpoint, local_port: u16) -> Result<TunnelHost> {
    let active = Arc::new(AtomicUsize::new(0));
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let ticket = ep.id().to_string();
    let addr = ep.addr();
    let (ep2, act2) = (ep.clone(), active.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                inc = ep2.accept() => {
                    let Some(inc) = inc else { break };
                    let act = act2.clone();
                    tokio::spawn(async move {
                        if let Ok(conn) = inc.await {
                            serve(conn, local_port, act).await;
                        }
                    });
                }
                _ = stop_rx.changed() => break,
            }
        }
        ep2.close().await;
    });
    Ok(TunnelHost { ticket, addr, active, stop: stop_tx })
}

/// Открывает доступ к локальному порту (сервер или открытый «для сети» мир) для друга по коду.
pub async fn host(local_port: u16) -> Result<TunnelHost> {
    let ep = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .map_err(|e| anyhow!("не удалось запустить P2P-узел: {e}"))?;
    // дать узлу связаться с relay и опубликовать адрес — иначе друг не сможет найти хоста по коду
    let _ = tokio::time::timeout(Duration::from_secs(8), ep.online()).await;
    host_with(ep, local_port).await
}

pub async fn join_with(ep: Endpoint, addr: impl Into<EndpointAddr>, listen_port: u16) -> Result<TunnelJoin> {
    let conn = ep
        .connect(addr, ALPN)
        .await
        .map_err(|e| anyhow!("не удалось подключиться к хосту: {e}"))?;
    let listener = TcpListener::bind(("127.0.0.1", listen_port))
        .await
        .with_context(|| format!("порт {listen_port} на этом компьютере занят"))?;
    let local_addr = listener.local_addr()?;
    let alive = Arc::new(AtomicBool::new(true));
    let active = Arc::new(AtomicUsize::new(0));
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let (al, act) = (alive.clone(), active.clone());
    tokio::spawn(async move {
        let closed = conn.closed();
        tokio::pin!(closed);
        loop {
            tokio::select! {
                acc = listener.accept() => {
                    let Ok((tcp, _)) = acc else { break };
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
                _ = &mut closed => break,
                _ = stop_rx.changed() => break,
            }
        }
        al.store(false, Ordering::Relaxed);
        conn.close(0u32.into(), b"bye");
        ep.close().await;
    });
    Ok(TunnelJoin { local_addr, alive, active, stop: stop_tx })
}

/// Подключается к хосту по коду и поднимает локальный порт для игры.
pub async fn join(ticket: &str, listen_port: u16) -> Result<TunnelJoin> {
    let id: EndpointId = ticket.trim().parse().map_err(|_| anyhow!("некорректный код подключения"))?;
    let ep = Endpoint::bind(presets::N0)
        .await
        .map_err(|e| anyhow!("не удалось запустить P2P-узел: {e}"))?;
    join_with(ep, id, listen_port).await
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
    }
}
