//! Вход через Ely.by (Yggdrasil-совместимый сервер авторизации) и authlib-injector:
//! последний нужен, чтобы игра брала скины и проверяла вход на серверах Ely.by.
//! Пароль нигде не хранится — только токены (`account.json` в папке данных).
use crate::paths::Paths;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ELY_AUTH: &str = "https://authserver.ely.by/auth";
/// Корень API для authlib-injector.
pub const ELY_INJECTOR_ROOT: &str = "https://authserver.ely.by/api/authlib-injector";
const INJECTOR_LATEST: &str = "https://authlib-injector.yushi.moe/artifact/latest.json";
const INJECTOR_GITHUB: &str = "https://api.github.com/repos/yushijinhun/authlib-injector/releases/latest";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ElyAccount {
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub client_token: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoginError {
    /// Включена двухфакторная защита: нужен код из приложения.
    TwoFactor,
    Message(String),
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginError::TwoFactor => write!(f, "{}", crate::i18n::tr("включена двухфакторная защита — введите код из приложения")),
            LoginError::Message(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Validity {
    Valid,
    Invalid,
    /// Нет связи с сервером: считаем токен годным, игра запустится.
    Unknown,
}

fn account_path(p: &Paths) -> PathBuf {
    p.root.join("account.json")
}

pub fn load(p: &Paths) -> Option<ElyAccount> {
    let a: ElyAccount = serde_json::from_slice(&std::fs::read(account_path(p)).ok()?).ok()?;
    (!a.access_token.is_empty() && !a.username.is_empty()).then_some(a)
}

pub fn save(p: &Paths, a: &ElyAccount) -> Result<()> {
    std::fs::create_dir_all(&p.root)?;
    crate::util::write_atomic(&account_path(p), &serde_json::to_vec_pretty(a)?)?;
    Ok(())
}

pub fn clear(p: &Paths) {
    let _ = std::fs::remove_file(account_path(p));
}

/// Случайный идентификатор клиента (32 hex-символа).
fn new_client_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(t);
        h.write_u64(i);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Ely.by принимает код двухфакторной защиты в поле пароля: «пароль:код».
pub fn password_field(password: &str, totp: Option<&str>) -> String {
    match totp.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("{password}:{t}"),
        None => password.to_string(),
    }
}

/// Разбирает ответ `authenticate` / `refresh`.
pub fn parse_session(body: &str) -> Result<ElyAccount> {
    let v: Value = serde_json::from_str(body).context(crate::i18n::tr("ответ сервера не JSON"))?;
    let token = v["accessToken"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("в ответе нет accessToken")))?;
    let client = v["clientToken"].as_str().unwrap_or("");
    let prof = &v["selectedProfile"];
    let (id, name) = (prof["id"].as_str().unwrap_or(""), prof["name"].as_str().unwrap_or(""));
    if id.is_empty() || name.is_empty() {
        bail!("{}", crate::i18n::tr("у аккаунта Ely.by нет игрового профиля"));
    }
    Ok(ElyAccount { username: name.into(), uuid: id.into(), access_token: token.into(), client_token: client.into() })
}

/// Превращает ошибку сервера в понятное сообщение.
pub fn classify_error(status: u16, body: &str) -> LoginError {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let msg = v["errorMessage"].as_str().or_else(|| v["error"].as_str()).unwrap_or("");
    let low = msg.to_lowercase();
    if low.contains("two factor") || low.contains("two-factor") {
        return LoginError::TwoFactor;
    }
    if low.contains("invalid credentials") || low.contains("invalid nickname or password") {
        return LoginError::Message(crate::i18n::tr("Неверный логин или пароль (если включена двухфакторная защита, введите и код)"));
    }
    if low.contains("token") && (low.contains("invalid") || low.contains("expired")) {
        return LoginError::Message(crate::i18n::tr("Сессия Ely.by истекла — войдите заново"));
    }
    if status == 429 || low.contains("too many") {
        return LoginError::Message(crate::i18n::tr("Слишком много попыток входа — подождите несколько минут"));
    }
    if msg.is_empty() {
        LoginError::Message(crate::tf!("Ely.by ответил кодом {}", status))
    } else {
        LoginError::Message(format!("Ely.by: {msg}"))
    }
}

async fn post(c: &reqwest::Client, base: &str, path: &str, body: Value) -> Result<(u16, String), LoginError> {
    let resp = c
        .post(format!("{base}/{path}"))
        .timeout(Duration::from_secs(20))
        .json(&body)
        .send()
        .await
        .map_err(|e| LoginError::Message(crate::tf!("нет связи с Ely.by: {}", e)))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    Ok((status, text))
}

pub async fn login(c: &reqwest::Client, login: &str, password: &str, totp: Option<&str>) -> Result<ElyAccount, LoginError> {
    login_at(c, ELY_AUTH, login, password, totp).await
}

/// То же, что `login`, но с указанным адресом сервера (для тестов).
pub async fn login_at(c: &reqwest::Client, base: &str, login: &str, password: &str, totp: Option<&str>) -> Result<ElyAccount, LoginError> {
    if login.trim().is_empty() || password.is_empty() {
        return Err(LoginError::Message(crate::i18n::tr("Введите логин (или e-mail) и пароль")));
    }
    let body = json!({
        "username": login.trim(),
        "password": password_field(password, totp),
        "clientToken": new_client_token(),
        "requestUser": false,
    });
    let (status, text) = post(c, base, "authenticate", body).await?;
    if !(200..300).contains(&status) {
        return Err(classify_error(status, &text));
    }
    parse_session(&text).map_err(|e| LoginError::Message(format!("{e:#}")))
}

pub async fn validate(c: &reqwest::Client, a: &ElyAccount) -> Validity {
    validate_at(c, ELY_AUTH, a).await
}

pub async fn validate_at(c: &reqwest::Client, base: &str, a: &ElyAccount) -> Validity {
    match post(c, base, "validate", json!({ "accessToken": a.access_token })).await {
        Ok((s, _)) if (200..300).contains(&s) => Validity::Valid,
        Ok((400 | 401 | 403, _)) => Validity::Invalid,
        _ => Validity::Unknown,
    }
}

/// Обновляет токен; клиентский токен сохраняется прежним.
pub async fn refresh(c: &reqwest::Client, a: &ElyAccount) -> Result<ElyAccount, LoginError> {
    refresh_at(c, ELY_AUTH, a).await
}

pub async fn refresh_at(c: &reqwest::Client, base: &str, a: &ElyAccount) -> Result<ElyAccount, LoginError> {
    let body = json!({ "accessToken": a.access_token, "clientToken": a.client_token, "requestUser": false });
    let (status, text) = post(c, base, "refresh", body).await?;
    if !(200..300).contains(&status) {
        return Err(classify_error(status, &text));
    }
    let mut n = parse_session(&text).map_err(|e| LoginError::Message(format!("{e:#}")))?;
    if n.client_token.is_empty() {
        n.client_token = a.client_token.clone();
    }
    Ok(n)
}

/// Выход: токен аннулируется на сервере (если получится) и удаляется с диска.
pub async fn logout(c: &reqwest::Client, p: &Paths) {
    if let Some(a) = load(p) {
        let _ = post(c, ELY_AUTH, "invalidate", json!({ "accessToken": a.access_token, "clientToken": a.client_token })).await;
    }
    clear(p);
}

// ---------------- authlib-injector ----------------

pub fn injector_path(p: &Paths) -> PathBuf {
    p.root.join("agents").join("authlib-injector.jar")
}

/// `-javaagent:"путь"=адрес` (кавычки нужны для путей с пробелами; их понимает `split_args`).
pub fn agent_arg(jar: &Path, root: &str) -> String {
    format!("-javaagent:\"{}\"={root}", jar.display())
}

/// (ссылка, sha256) из `latest.json` сервиса authlib-injector.
pub fn parse_injector_latest(body: &str) -> Result<(String, Option<String>)> {
    let v: Value = serde_json::from_str(body)?;
    let url = v["download_url"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("в latest.json нет download_url")))?;
    Ok((url.into(), v["checksums"]["sha256"].as_str().map(|s| s.to_string())))
}

/// (ссылка, sha256 если есть) из ответа GitHub Releases.
fn parse_github_release(body: &str) -> Result<(String, Option<String>)> {
    let v: Value = serde_json::from_str(body)?;
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str().map(|n| n.ends_with(".jar")).unwrap_or(false)))
        .ok_or_else(|| anyhow!("{}", crate::i18n::tr("в релизе нет .jar")))?;
    let digest = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|s| s.to_string());
    Ok((asset["browser_download_url"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("нет ссылки на скачивание")))?.into(), digest))
}

async fn get_text(c: &reqwest::Client, url: &str) -> Result<String> {
    Ok(c.get(url).timeout(Duration::from_secs(20)).send().await?.error_for_status()?.text().await?)
}

/// Скачивает authlib-injector при первом входе через Ely.by; дальше берёт файл с диска.
pub async fn ensure_injector(p: &Paths, c: &reqwest::Client) -> Result<PathBuf> {
    let jar = injector_path(p);
    if jar.metadata().map(|m| m.len() > 10_000).unwrap_or(false) {
        return Ok(jar);
    }
    let (url, sha) = match get_text(c, INJECTOR_LATEST).await.and_then(|b| parse_injector_latest(&b)) {
        Ok(x) => x,
        Err(_) => parse_github_release(&get_text(c, INJECTOR_GITHUB).await?)?,
    };
    let bytes = c.get(&url).timeout(Duration::from_secs(60)).send().await?.error_for_status()?.bytes().await?;
    if let Some(want) = sha {
        let got = hex::encode(Sha256::digest(&bytes));
        if !got.eq_ignore_ascii_case(&want) {
            bail!("{}", crate::i18n::tr("authlib-injector: контрольная сумма не совпала"));
        }
    }
    if bytes.len() < 10_000 {
        bail!("{}", crate::i18n::tr("authlib-injector: скачан слишком маленький файл"));
    }
    if let Some(d) = jar.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = jar.with_extension("part");
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, &jar)?;
    Ok(jar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_with_totp() {
        assert_eq!(password_field("secret", None), "secret");
        assert_eq!(password_field("secret", Some("  ")), "secret");
        assert_eq!(password_field("secret", Some(" 123456 ")), "secret:123456");
    }

    #[test]
    fn parse_login_response() {
        let ok = r#"{"accessToken":"AT","clientToken":"CT","selectedProfile":{"id":"abc123","name":"Steve"},"availableProfiles":[]}"#;
        let a = parse_session(ok).unwrap();
        assert_eq!((a.username.as_str(), a.uuid.as_str(), a.access_token.as_str(), a.client_token.as_str()), ("Steve", "abc123", "AT", "CT"));
        assert!(parse_session(r#"{"accessToken":"AT","selectedProfile":null}"#).is_err());
        assert!(parse_session("не json").is_err());
    }

    #[test]
    fn error_classification() {
        let tf = r#"{"error":"ForbiddenOperationException","errorMessage":"Account protected with two factor auth."}"#;
        assert_eq!(classify_error(401, tf), LoginError::TwoFactor);
        let bad = r#"{"error":"ForbiddenOperationException","errorMessage":"Invalid credentials. Invalid nickname or password."}"#;
        assert!(matches!(classify_error(401, bad), LoginError::Message(m) if m.contains("Неверный логин")));
        assert!(matches!(classify_error(429, "{}"), LoginError::Message(m) if m.contains("Слишком много")));
        assert!(matches!(classify_error(500, ""), LoginError::Message(m) if m.contains("500")));
    }

    #[test]
    fn account_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ferrum-auth-{}", std::process::id()));
        let p = Paths::at(&dir);
        assert!(load(&p).is_none());
        let a = ElyAccount { username: "Steve".into(), uuid: "abc".into(), access_token: "AT".into(), client_token: "CT".into() };
        save(&p, &a).unwrap();
        assert_eq!(load(&p), Some(a));
        clear(&p);
        assert!(load(&p).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn injector_json_and_agent_arg() {
        let (u, s) = parse_injector_latest(r#"{"version":"1.2.5","download_url":"https://x/a.jar","checksums":{"sha256":"ab"}}"#).unwrap();
        assert_eq!((u.as_str(), s.as_deref()), ("https://x/a.jar", Some("ab")));
        let (u, s) = parse_github_release(r#"{"assets":[{"name":"x.txt","browser_download_url":"https://x/x.txt"},{"name":"authlib-injector-1.2.5.jar","browser_download_url":"https://g/a.jar","digest":"sha256:ff"}]}"#).unwrap();
        assert_eq!((u.as_str(), s.as_deref()), ("https://g/a.jar", Some("ff")));
        let a = agent_arg(Path::new("/d a/x.jar"), ELY_INJECTOR_ROOT);
        assert_eq!(crate::util::split_args(&a), vec![format!("-javaagent:/d a/x.jar={ELY_INJECTOR_ROOT}")]);
    }

    /// Мини-сервер: на каждое соединение отдаёт очередной ответ и запоминает тело запроса.
    fn mock_server(replies: Vec<(u16, &'static str)>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for (status, body) in replies {
                let Ok((mut s, _)) = listener.accept() else { return };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i].to_lowercase().split("content-length:").nth(1).and_then(|r| r.trim().split_whitespace().next().and_then(|x| x.parse::<usize>().ok())).unwrap_or(0);
                        if buf.len() >= i + 4 + len || n == 0 {
                            seen2.lock().unwrap().push(format!("{} {}", text.lines().next().unwrap_or(""), &text[i + 4..]));
                            break;
                        }
                    } else if n == 0 {
                        break;
                    }
                }
                let resp = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes());
            }
        });
        (base, seen)
    }

    #[tokio::test]
    async fn login_flow_against_mock_server() {
        let ok = r#"{"accessToken":"AT","clientToken":"CT","selectedProfile":{"id":"abc","name":"Steve"}}"#;
        let tf = r#"{"error":"ForbiddenOperationException","errorMessage":"Account protected with two factor auth."}"#;
        let (base, seen) = mock_server(vec![(401, tf), (200, ok), (401, r#"{"errorMessage":"Invalid credentials. Invalid nickname or password."}"#)]);
        let c = reqwest::Client::new();
        // 1) пароль верный, но нужен код
        assert_eq!(login_at(&c, &base, "steve@x.y", "pw", None).await, Err(LoginError::TwoFactor));
        // 2) с кодом: пароль уходит как «пароль:код»
        let a = login_at(&c, &base, "steve@x.y", "pw", Some("123456")).await.unwrap();
        assert_eq!((a.username.as_str(), a.access_token.as_str()), ("Steve", "AT"));
        // 3) неверный пароль
        assert!(matches!(login_at(&c, &base, "steve@x.y", "bad", None).await, Err(LoginError::Message(m)) if m.contains("Неверный логин")));
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("POST /authenticate"), "{}", seen[0]);
        let v: Value = serde_json::from_str(&seen[1][seen[1].find('{').unwrap()..]).unwrap();
        assert_eq!(v["password"], "pw:123456");
        assert_eq!(v["username"], "steve@x.y");
        assert_eq!(v["clientToken"].as_str().unwrap().len(), 32);
    }

    #[tokio::test]
    async fn validate_and_refresh_against_mock_server() {
        let a = ElyAccount { username: "Steve".into(), uuid: "abc".into(), access_token: "OLD".into(), client_token: "CT".into() };
        let (base, seen) = mock_server(vec![(200, ""), (401, r#"{"errorMessage":"Invalid token."}"#), (200, r#"{"accessToken":"NEW","selectedProfile":{"id":"abc","name":"Steve"}}"#)]);
        let c = reqwest::Client::new();
        assert_eq!(validate_at(&c, &base, &a).await, Validity::Valid);
        assert_eq!(validate_at(&c, &base, &a).await, Validity::Invalid);
        let n = refresh_at(&c, &base, &a).await.unwrap();
        assert_eq!((n.access_token.as_str(), n.client_token.as_str()), ("NEW", "CT")); // clientToken сохранился
        assert!(seen.lock().unwrap()[2].starts_with("POST /refresh"));
        // сервер недоступен — токен считается годным
        assert_eq!(validate_at(&c, "http://127.0.0.1:1", &a).await, Validity::Unknown);
    }

    #[test]
    fn client_tokens_differ() {
        let (a, b) = (new_client_token(), new_client_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
