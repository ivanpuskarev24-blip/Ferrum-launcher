//! LAN-маячок Minecraft: игра с «Открыть для сети» шлёт UDP-пакеты на 224.0.2.60:4445,
//! по ним другие клиенты видят мир в списке «Локальная сеть».
use crate::i18n::tr;
use anyhow::{Context, Result};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

pub const LAN_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 2, 60);
pub const LAN_PORT: u16 = 4445;

#[derive(Clone, Debug, PartialEq)]
pub struct LanWorld {
    pub motd: String,
    pub port: u16,
    pub from: Option<IpAddr>,
}

pub fn make_beacon(motd: &str, port: u16) -> String {
    format!("[MOTD]{motd}[/MOTD][AD]{port}[/AD]")
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let i = s.find(a)? + a.len();
    let j = s[i..].find(b)? + i;
    Some(&s[i..j])
}

pub fn parse_beacon(s: &str) -> Option<LanWorld> {
    let motd = between(s, "[MOTD]", "[/MOTD]")?;
    let ad = between(s, "[AD]", "[/AD]")?;
    let port: u16 = ad.rsplit(':').next()?.trim().parse().ok()?;
    Some(LanWorld { motd: motd.to_string(), port, from: None })
}

/// Порт из строки лога сервера: `Starting Minecraft server on *:25565`.
pub fn parse_server_port(line: &str) -> Option<u16> {
    let rest = line.split("Starting Minecraft server on ").nth(1)?;
    rest.rsplit(':').next()?.trim().parse().ok()
}

/// Сервер завершил запуск: `Done (3.2s)! For help, type "help"`.
pub fn is_server_ready(line: &str) -> bool {
    line.contains("Done (") && line.contains("For help")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LanEvent {
    /// Мир открыт «для сети» на этом порту.
    Opened(u16),
    /// Мир закрыт (выход из мира или остановка).
    Closed,
}

/// Строка лога клиента игры об открытии/закрытии мира «для сети».
/// Сообщения чата пропускаются: иначе игрок мог бы текстом в чате подсунуть лаунчеру чужой порт.
pub fn parse_lan_line(line: &str) -> Option<LanEvent> {
    if line.contains("[CHAT]") {
        return None;
    }
    // «[12:00:01] [Server thread/INFO]: Сообщение» или (после разбора XML-лога) «[INFO] Сообщение»
    let msg = match line.split_once("]: ") {
        Some((head, m)) if !head.contains('<') => m,
        _ => line.split_once("] ").map_or(line, |x| x.1),
    }
    .trim();
    if msg == "Stopping server" || msg.starts_with("Stopping singleplayer server") {
        return Some(LanEvent::Closed);
    }
    let port = msg.strip_prefix("Started serving on ").or_else(|| msg.strip_prefix("Started on "))?;
    port.parse::<u16>().ok().filter(|p| *p >= 1024).map(LanEvent::Opened)
}

/// Сколько без маячка считать мир, найденный по маячку, закрытым.
const BEACON_TIMEOUT: Duration = Duration::from_secs(8);

/// Следит, открыт ли мир запущенной игры: по логу, а если моды меняют лог — по её LAN-маячку.
#[derive(Default)]
pub struct LanWatch {
    port: Option<u16>,
    /// Порт найден только по маячку: тогда и закрытие определяется по нему.
    beacon_only: bool,
    last_beacon: Option<std::time::Instant>,
}

impl LanWatch {
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Возвращает событие, если состояние изменилось. Первый найденный порт держится до закрытия мира.
    pub fn on_line(&mut self, line: &str) -> Option<LanEvent> {
        match parse_lan_line(line)? {
            LanEvent::Opened(p) => {
                self.beacon_only = false;
                (self.port.is_none()).then(|| {
                    self.port = Some(p);
                    LanEvent::Opened(p)
                })
            }
            LanEvent::Closed => self.close(),
        }
    }

    /// Маячок своей игры (проверки «своя ли» делает вызывающий).
    pub fn on_beacon(&mut self, port: u16) -> Option<LanEvent> {
        match self.port {
            None => {
                self.port = Some(port);
                self.beacon_only = true;
                self.last_beacon = Some(std::time::Instant::now());
                Some(LanEvent::Opened(port))
            }
            Some(p) => {
                if p == port {
                    self.last_beacon = Some(std::time::Instant::now());
                }
                None
            }
        }
    }

    pub fn tick(&mut self) -> Option<LanEvent> {
        if self.beacon_only && self.last_beacon.is_some_and(|t| t.elapsed() > BEACON_TIMEOUT) {
            return self.close();
        }
        None
    }

    fn close(&mut self) -> Option<LanEvent> {
        self.beacon_only = false;
        self.port.take().map(|_| LanEvent::Closed)
    }
}

/// Маячок пришёл от игры на этом компьютере и принадлежит игроку `nick` («Ник - Название мира»).
pub fn is_own_beacon(w: &LanWorld, nick: &str) -> bool {
    let local = w.from.is_some_and(|ip| std::net::UdpSocket::bind((ip, 0)).is_ok());
    local && w.motd.strip_prefix(nick).is_some_and(|rest| rest.starts_with(" - "))
}

/// Рассылает маячок каждые 1.5 с, пока `stop` не станет true. Так мир друга (через туннель на localhost)
/// появляется в списке «Локальная сеть» без ввода адреса.
pub async fn announce(motd: String, port: u16, mut stop: watch::Receiver<bool>) -> Result<()> {
    let sock = UdpSocket::bind("0.0.0.0:0").await.with_context(|| tr("UDP-сокет для LAN-маячка"))?;
    let _ = sock.set_multicast_ttl_v4(4);
    let beacon = make_beacon(&motd, port);
    loop {
        let _ = sock.send_to(beacon.as_bytes(), SocketAddrV4::new(LAN_GROUP, LAN_PORT)).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
            _ = stop.changed() => break,
        }
    }
    Ok(())
}

fn listener_socket() -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    s.set_reuse_port(true)?;
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, LAN_PORT).into())?;
    s.set_nonblocking(true)?;
    let sock = UdpSocket::from_std(s.into())?;
    sock.join_multicast_v4(LAN_GROUP, Ipv4Addr::UNSPECIFIED)?;
    Ok(sock)
}

/// Слушает маячки миров, открытых в игре на этом компьютере/в сети. Нужен хосту, чтобы одним кликом
/// пробросить через туннель мир, открытый «Для сети» (порт у него каждый раз случайный).
pub async fn listen(tx: mpsc::UnboundedSender<LanWorld>, mut stop: watch::Receiver<bool>) -> Result<()> {
    let sock = listener_socket().with_context(|| tr("не удалось слушать LAN-маячки (порт 4445)"))?;
    let mut buf = [0u8; 1024];
    loop {
        tokio::select! {
            r = sock.recv_from(&mut buf) => {
                let Ok((n, from)) = r else { continue };
                if let Some(mut w) = parse_beacon(&String::from_utf8_lossy(&buf[..n])) {
                    w.from = Some(from.ip());
                    let _ = tx.send(w);
                }
            }
            _ = stop.changed() => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_log_lines() {
        assert_eq!(parse_server_port("[12:00:01] [Server thread/INFO]: Starting Minecraft server on *:25565"), Some(25565));
        assert_eq!(parse_server_port("[Server thread/INFO]: Starting Minecraft server on 192.168.0.5:25570"), Some(25570));
        assert_eq!(parse_server_port("Starting minecraft server version 1.20.1"), None);
        assert!(is_server_ready("[12:00:09] [Server thread/INFO]: Done (3.214s)! For help, type \"help\""));
        assert!(!is_server_ready("Preparing spawn area: 42%"));
    }

    #[test]
    fn own_world_is_recognised_and_chat_cannot_fake_it() {
        use LanEvent::*;
        for ok in [
            "[12:00:01] [Server thread/INFO]: Started serving on 54321",
            "[12:00:01] [Server thread/INFO] [minecraft/IntegratedServer]: Started serving on 54321",
            "[fqm/INFO] Started serving on 54321",
            "[12:00:01] [Client thread/INFO]: Started on 54321",
            "[INFO] Started on 54321",
        ] {
            assert_eq!(parse_lan_line(ok), Some(Opened(54321)), "{ok}");
        }
        for bad in [
            "[12:00:01] [Render thread/INFO]: [System] [CHAT] Started serving on 54321",
            "[12:00:01] [Render thread/INFO]: <Vasya> ]: Started serving on 54321",
            "[INFO] Vasya: Started serving on 54321",
            "[INFO] Started serving on 80",
            "[INFO] Started on 54321 threads",
        ] {
            assert_eq!(parse_lan_line(bad), None, "{bad}");
        }
        assert_eq!(parse_lan_line("[12:00:09] [Server thread/INFO]: Stopping server"), Some(Closed));

        let mut w = LanWatch::default();
        assert_eq!(w.on_line("[INFO] Started serving on 50000"), Some(Opened(50000)));
        assert_eq!(w.on_line("[INFO] Started serving on 60000"), None, "порт не подменяется, пока мир открыт");
        assert_eq!(w.on_beacon(50000), None);
        assert_eq!(w.on_line("[INFO] Stopping server"), Some(Closed));
        assert_eq!(w.on_line("[INFO] Stopping server"), None);
        assert_eq!(w.on_beacon(50001), Some(Opened(50001)));
        assert_eq!(w.tick(), None);
        assert_eq!(w.port(), Some(50001));

        let mine = LanWorld { motd: "Vasya - Новый мир".into(), port: 1, from: Some("127.0.0.1".parse().unwrap()) };
        assert!(is_own_beacon(&mine, "Vasya"));
        assert!(!is_own_beacon(&mine, "Vas"));
        assert!(!is_own_beacon(&LanWorld { from: Some("203.0.113.7".parse().unwrap()), ..mine }, "Vasya"));
    }

    #[test]
    fn beacon_roundtrip() {
        let b = make_beacon("§eМой мир", 54321);
        assert_eq!(b, "[MOTD]§eМой мир[/MOTD][AD]54321[/AD]");
        let w = parse_beacon(&b).unwrap();
        assert_eq!((w.motd.as_str(), w.port), ("§eМой мир", 54321));
        assert_eq!(parse_beacon("[MOTD]x[/MOTD][AD]192.168.0.2:25565[/AD]").unwrap().port, 25565);
        assert!(parse_beacon("garbage").is_none());
        assert!(parse_beacon("[MOTD]x[/MOTD][AD]nope[/AD]").is_none());
    }
}
