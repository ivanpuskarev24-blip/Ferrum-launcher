//! Локальная заглушка сервиса входа для офлайн-игрока, который заходит в открытый «для сети» мир друга.
//!
//! Перед входом клиент Minecraft сообщает серверу Mojang, что хочет зайти; с офлайн-ником Mojang отказывает
//! («Недействительная сессия»). Заглушка подключается через authlib-injector только к этому запуску игры и
//! отвечает «разрешено». Мир друга проводит свою проверку сам и при игре по сети пускает офлайн-игрока.
//! Заглушка слушает только 127.0.0.1.
use anyhow::{bail, Result};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Ключ-пустышка: authlib-injector ждёт его в описании сервиса, подписывать им нечего (закрытой части нет).
const DUMMY_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAwa1IEnSrH6sOsgxfCnrj\n\
/Xmbkb5S0HMLBd5HnO8ewKdNwNolk7z7g/li5KAsnEjfDXTnenreAQyWhNMx9Z7W\n\
os0g1tWvzgK2YlO59KiAOICp8pl35/N9nJYxOCt78G7MwgVqSTwwtOw4u9OhwR8Y\n\
d3EcgJ2dSrvtcmKQ7kSA7nl/hQmxr/phAQydb6mSXDPBEMi6hFHsygqllbdQFHzX\n\
ZbJSUBdnGz8ZElOLxNQFAa0KljID0zoIA0dkWZ7o54GtuYV+S308hj3EsHVLgJ06\n\
RnbdBHkDFYZMoEVy1jKE+TvhnXWFbqL4tstVTiEzUXUWtbDxTOTOEY3MIvm6rrcK\n\
iQIDAQAB\n\
-----END PUBLIC KEY-----\n";

/// Работает, пока значение не выброшено.
pub struct AuthStub {
    /// Адрес для `-javaagent:authlib-injector.jar=<root>`.
    pub root: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for AuthStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn start() -> Result<AuthStub> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(10), handle(s)).await;
            });
        }
    });
    Ok(AuthStub { root: format!("http://127.0.0.1:{port}/"), task })
}

fn answer(method: &str, path: &str) -> (&'static str, String) {
    if method == "GET" && path == "/" {
        // feature.enable_profile_key: без этого authlib-injector сам выдаёт игре поддельный ключ подписи чата,
        // и мир друга отключает игрока за неверную подпись. С ним запрос ключа приходит сюда и получает отказ.
        let meta = serde_json::json!({
            "meta": {"serverName": "Ferrum", "implementationName": "ferrum-stub", "implementationVersion": "1", "feature.enable_profile_key": true},
            "skinDomains": [],
            "signaturePublickey": DUMMY_KEY,
        });
        ("200 OK", meta.to_string())
    } else if ["/session/minecraft/join", "/session/minecraft/hasJoined", "/session/minecraft/profile/"].iter().any(|p| path.contains(p)) {
        ("204 No Content", String::new())
    } else if path.ends_with("/profiles/minecraft") {
        ("200 OK", "[]".into())
    } else if path.starts_with("/minecraftservices/") {
        // то же, что получает обычный офлайн-запуск: игра считает, что особых прав и ограничений нет
        ("401 Unauthorized", "{}".into())
    } else {
        ("404 Not Found", "{}".into())
    }
}

async fn handle(mut s: TcpStream) -> Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        let n = s.read(&mut chunk).await?;
        if n == 0 || buf.len() > 32 * 1024 {
            bail!("bad request");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut first = head.split_whitespace();
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let length = head
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse::<usize>().ok()))
        .unwrap_or(0)
        .min(64 * 1024);
    // тело запроса нам не нужно, но вычитываем: иначе клиент может получить обрыв вместо ответа
    let mut left = (head_end + length).saturating_sub(buf.len());
    while left > 0 {
        let n = s.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        left = left.saturating_sub(n);
    }
    let path = target.split('?').next().unwrap_or("");
    let (status, body) = answer(method, path);
    let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    s.write_all(reply.as_bytes()).await?;
    s.shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stub_allows_join_and_describes_itself() {
        let stub = start().await.unwrap();
        let c = reqwest::Client::builder().no_proxy().build().unwrap();
        let meta: serde_json::Value = c.get(&stub.root).send().await.unwrap().json().await.unwrap();
        assert!(meta["signaturePublickey"].as_str().unwrap().starts_with("-----BEGIN PUBLIC KEY-----\n"));
        assert_eq!(meta["meta"]["feature.enable_profile_key"], true);
        let join = c.post(format!("{}sessionserver/session/minecraft/join", stub.root)).body("{\"serverId\":\"x\"}".repeat(500)).send().await.unwrap();
        assert_eq!(join.status(), 204);
        let attrs = c.get(format!("{}minecraftservices/player/attributes", stub.root)).send().await.unwrap();
        assert_eq!(attrs.status(), 401);
        let root = stub.root.clone();
        drop(stub);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(c.get(&root).send().await.is_err(), "после выброса значения заглушка выключена");
    }
}
