use crate::progress::SharedProgress;
use crate::util::with_suffix;
use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const USER_AGENT: &str = concat!("FerrumLauncher/", env!("CARGO_PKG_VERSION"));

/// Хосты CurseForge CDN, которым разрешено передавать ключ API.
fn is_curseforge_cdn_host(host: &str) -> bool {
    matches!(host.to_ascii_lowercase().as_str(), "edge.forgecdn.net" | "mediafilez.forgecdn.net")
}

fn is_curseforge_cdn_url(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.scheme() == "https"
            && u.port_or_known_default() == Some(443)
            && u.host_str().is_some_and(is_curseforge_cdn_host)
    })
}

/// Заголовок с ключом добавляется только к адресам CurseForge CDN.
fn with_curseforge_key(
    request: reqwest::RequestBuilder,
    url: &str,
    key: Option<&str>,
) -> reqwest::RequestBuilder {
    match key.filter(|_| is_curseforge_cdn_url(url)) {
        Some(key) => request.header("x-api-key", key),
        None => request,
    }
}

/// Reqwest не удаляет произвольный заголовок x-api-key при смене хоста.
/// Поэтому переход с CurseForge CDN на посторонний домен запрещён: ключ не покинет CDN.
fn may_follow_redirect(from: &str, to: &str) -> bool {
    !is_curseforge_cdn_url(from) || is_curseforge_cdn_url(to)
}

fn safe_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error(std::io::Error::other("too many redirects"));
        }
        let from = attempt.previous().last().map(|u| u.as_str());
        if from.is_some_and(|from| !may_follow_redirect(from, attempt.url().as_str())) {
            return attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "blocked cross-host redirect from CurseForge CDN to protect its API key",
            ));
        }
        attempt.follow()
    })
}

pub fn build_client() -> Result<reqwest::Client> {
    build_client_with("")
}

/// Клиент с необязательным прокси (`http://`, `https://`, `socks5://`).
pub fn build_client_with(proxy: &str) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(32)
        .tcp_keepalive(Duration::from_secs(30))
        .redirect(safe_redirect_policy());
    let proxy = proxy.trim();
    if !proxy.is_empty() {
        b = b.proxy(reqwest::Proxy::all(proxy).with_context(|| crate::tf!("некорректный адрес прокси: {}", proxy))?);
    }
    Ok(b.build()?)
}

/// Клиент для больших загрузок (публикация сборок): длинные таймауты, без таймаута чтения.
pub fn build_upload_client(proxy: &str) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(60))
        .tcp_keepalive(Duration::from_secs(30));
    let proxy = proxy.trim();
    if !proxy.is_empty() {
        b = b.proxy(reqwest::Proxy::all(proxy).with_context(|| crate::tf!("некорректный адрес прокси: {}", proxy))?);
    }
    Ok(b.build()?)
}

// ---------- зеркало BMCLAPI ----------

static MIRROR_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// "off" — только официальные серверы; "fallback" — зеркало после официального; "prefer" — зеркало первым.
pub fn set_mirror_mode(mode: &str) {
    let v = match mode.trim() {
        "off" => 0,
        "prefer" => 2,
        _ => 1,
    };
    MIRROR_MODE.store(v, std::sync::atomic::Ordering::Relaxed);
}

const BMCL: &str = "https://bmclapi2.bangbang93.com";
/// Зеркало файлов модов (то же, что использует HMCL).
const MCIM: &str = "https://mod.mcimirror.top";

/// Адрес на зеркале BMCLAPI для известных хостов Mojang, Forge и Fabric; для остальных `None`.
pub fn mirror_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, String::new()));
    if host == "maven.neoforged.net" {
        return path.strip_prefix("/releases").map(|p| format!("{BMCL}/maven{p}"));
    }
    let prefix = match host {
        "launchermeta.mojang.com" | "piston-meta.mojang.com" | "launcher.mojang.com" | "piston-data.mojang.com" => "",
        "resources.download.minecraft.net" => "/assets",
        "libraries.minecraft.net" | "maven.minecraftforge.net" | "maven.fabricmc.net" => "/maven",
        "meta.fabricmc.net" => "/fabric-meta",
        "cdn.modrinth.com" | "edge.forgecdn.net" | "mediafilez.forgecdn.net" => return Some(format!("{MCIM}{path}")),
        _ => return None,
    };
    Some(format!("{BMCL}{prefix}{path}"))
}

/// Список адресов для одного файла с учётом режима зеркала (без повторов).
pub fn expand_urls(urls: &[String]) -> Vec<String> {
    let mode = MIRROR_MODE.load(std::sync::atomic::Ordering::Relaxed);
    if mode == 0 {
        return urls.to_vec();
    }
    let mut out: Vec<String> = Vec::new();
    for u in urls {
        let m = mirror_url(u);
        let order: Vec<String> = match (mode, m) {
            (2, Some(m)) => vec![m, u.clone()],
            (_, Some(m)) => vec![u.clone(), m],
            (_, None) => vec![u.clone()],
        };
        for x in order {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    out
}

/// Узнаёт IPv4-адреса хоста через DNS-over-HTTPS (в обход системного DNS, который у части провайдеров
/// подменяет или режет ответы). Серверы указаны по IP, поэтому сам их адрес в DNS не нужен.
pub async fn doh_resolve(host: &str) -> Result<Vec<std::net::SocketAddr>> {
    #[derive(serde::Deserialize)]
    struct Answer {
        #[serde(rename = "type")]
        kind: u32,
        data: String,
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        #[serde(rename = "Answer", default)]
        answer: Vec<Answer>,
    }
    let plain = reqwest::Client::builder().user_agent(USER_AGENT).connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(8)).build()?;
    let mut last: Option<anyhow::Error> = None;
    for base in ["https://1.1.1.1/dns-query", "https://8.8.8.8/resolve", "https://9.9.9.9:5053/dns-query"] {
        let res = plain.get(base).query(&[("name", host), ("type", "A")]).header("accept", "application/dns-json").send().await;
        match res {
            Ok(r) => match r.error_for_status() {
                Ok(r) => match r.json::<Reply>().await {
                    Ok(rep) => {
                        let addrs: Vec<std::net::SocketAddr> = rep
                            .answer
                            .iter()
                            .filter(|a| a.kind == 1)
                            .filter_map(|a| a.data.parse::<std::net::Ipv4Addr>().ok())
                            .map(|ip| std::net::SocketAddr::new(ip.into(), 443))
                            .collect();
                        if !addrs.is_empty() {
                            return Ok(addrs);
                        }
                    }
                    Err(e) => last = Some(e.into()),
                },
                Err(e) => last = Some(e.into()),
            },
            Err(e) => last = Some(e.into()),
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("{}", crate::tf!("DoH не вернул адресов для {}", host))))
}

/// Клиент, у которого `host` заранее разрешён через DoH (запасной путь, когда системный DNS не работает).
pub async fn client_with_doh(host: &str) -> Result<reqwest::Client> {
    let addrs = doh_resolve(host).await.with_context(|| crate::tf!("не удалось узнать адрес {} через DoH", host))?;
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .resolve_to_addrs(host, &addrs)
        .build()?)
}

// ---------- какие серверы сейчас «плохие» ----------

/// Столько сбоев связи за `BAD_FOR` делают сервер «плохим»: его адрес пробуется последним, чтобы каждый следующий
/// файл не ждал заново, пока заблокированный или замедленный сервер не ответит.
const BAD_AFTER: u32 = 3;
const BAD_FOR: Duration = Duration::from_secs(180);
/// Только такая скачанная порция доказывает, что сервер «ожил»: замедление часто пропускает первые килобайты.
const PROOF_BYTES: u64 = 64 * 1024;

fn health() -> &'static Mutex<HashMap<String, (u32, Instant)>> {
    static H: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

fn host_key(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, r)| r).split('/').next().unwrap_or(url)
}

fn note_host_ok(url: &str, bytes: u64) {
    let mut h = health().lock().unwrap();
    if bytes >= PROOF_BYTES {
        h.remove(host_key(url));
    } else if let Some(e) = h.get_mut(host_key(url)) {
        e.0 = e.0.saturating_sub(1);
    }
}

fn note_host_fail(url: &str) {
    let mut h = health().lock().unwrap();
    let e = h.entry(host_key(url).to_string()).or_insert((0, Instant::now()));
    let before = if e.1.elapsed() > BAD_FOR { 0 } else { e.0 };
    *e = (before.saturating_add(1), Instant::now());
}

/// 0 — сервер в порядке; иначе число недавних сбоев (из двух плохих первым пробуется менее плохой).
fn badness(url: &str) -> u32 {
    let h = health().lock().unwrap();
    match h.get(host_key(url)) {
        Some((n, t)) if *n >= BAD_AFTER && t.elapsed() < BAD_FOR => *n,
        _ => 0,
    }
}

/// Тот же список, «плохие» серверы — в конце (порядок остальных не меняется).
fn by_health(urls: &[String]) -> Vec<String> {
    let mut v = urls.to_vec();
    v.sort_by_cached_key(|u| badness(u));
    v
}

/// Стоит ли повторять: всё, кроме честного «такого файла здесь нет» и подобных отказов.
fn is_transient(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<reqwest::Error>().and_then(|e| e.status()) {
        Some(s) => s.is_server_error() || matches!(s.as_u16(), 408 | 429 | 451),
        None => true,
    }
}

/// Сбой связи или самого сервера. Ошибки нашего диска (нет места, файл занят антивирусом) сюда не относятся.
fn is_host_trouble(e: &anyhow::Error) -> bool {
    is_transient(e) && e.downcast_ref::<std::io::Error>().is_none()
}

/// Адреса файла по порядку: с зеркалами, «плохие» сейчас серверы — в конце.
fn candidates(urls: &[String], has_sha1: bool) -> Vec<String> {
    let mut out = expand_urls(urls);
    // стороннее зеркало модов используем только когда файл можно проверить по контрольной сумме
    if !has_sha1 {
        out.retain(|u| !u.starts_with(MCIM));
    }
    by_health(&out)
}

// ---------- запросы к API ----------

/// GET целиком. Пока есть запасной адрес, на ответ даётся ограниченное время; на последнем — ждём дольше
/// и повторяем при перегрузке (429/502/503, с учётом `Retry-After`, но не дольше 20 с).
async fn get_bytes(c: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let list = candidates(&[url.to_string()], false);
    let mut queue: Vec<(String, bool)> = list.iter().enumerate().map(|(i, u)| (u.clone(), i + 1 == list.len())).collect();
    let mut last: Option<anyhow::Error> = None;
    let mut i = 0;
    while i < queue.len() {
        let (u, patient) = queue[i].clone();
        i += 1;
        match get_bytes_one(c, &u, patient).await {
            Ok(b) => {
                note_host_ok(&u, b.len() as u64);
                return Ok(b);
            }
            Err(e) => {
                if is_host_trouble(&e) {
                    note_host_fail(&u);
                }
                // не уложился в срок, но может быть жив — в конце подождём его без ограничения
                if !patient && e.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_timeout()) {
                    queue.push((u, true));
                }
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("GET {url}")))
}

async fn get_bytes_one(c: &reqwest::Client, url: &str, patient: bool) -> Result<Vec<u8>> {
    let mut attempt = 0u64;
    loop {
        let mut rq = c.get(url);
        if !patient {
            rq = rq.timeout(Duration::from_secs(12));
        }
        let resp = rq.send().await.with_context(|| format!("GET {url}"))?;
        let st = resp.status().as_u16();
        if patient && matches!(st, 429 | 502 | 503) && attempt < 3 {
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(1 << attempt)
                .clamp(1, 20);
            tokio::time::sleep(Duration::from_secs(wait)).await;
            attempt += 1;
            continue;
        }
        let resp = resp.error_for_status().with_context(|| format!("GET {url}"))?;
        return Ok(resp.bytes().await.with_context(|| format!("GET {url}"))?.to_vec());
    }
}

pub async fn get_json<T: DeserializeOwned>(c: &reqwest::Client, url: &str) -> Result<T> {
    let body = get_bytes(c, url).await?;
    serde_json::from_slice(&body).with_context(|| crate::tf!("разбор JSON от {}", url))
}

pub async fn get_text(c: &reqwest::Client, url: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&get_bytes(c, url).await?).into_owned())
}

// ---------- скачивание файлов ----------

pub fn file_sha1(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Скачивает файл (с повторами и зеркалами). Если файл уже есть и хэш совпал (или хэша нет) — ничего не делает.
pub async fn download_file(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
) -> Result<()> {
    let job = DownloadJob {
        urls: vec![url.to_string()],
        dest: dest.to_path_buf(),
        sha1: sha1.map(str::to_string),
        size: 0,
        curseforge_key: None,
    };
    download_job(c, &job, progress).await
}

/// Скачивает файл CurseForge с обязательным для CDN заголовком x-api-key.
pub async fn download_file_with_curseforge_key(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
    key: &str,
) -> Result<()> {
    if key.trim().is_empty() {
        bail!("{}", crate::i18n::tr("для скачивания с CurseForge нужен API-ключ"));
    }
    let job = DownloadJob {
        urls: vec![url.to_string()],
        dest: dest.to_path_buf(),
        sha1: sha1.map(str::to_string),
        size: 0,
        curseforge_key: Some(key.trim().to_string()),
    };
    download_job(c, &job, progress).await
}

/// Файлы от этого размера качаем несколькими соединениями сразу: одно TCP-соединение у многих CDN/провайдеров
/// упирается в потолок (200 КБ/с – 1.5 МБ/с), а несколько параллельных суммируются.
const PARALLEL_MIN: u64 = 3 * 1024 * 1024;
const MAX_SEGMENTS: u64 = 8;
/// Сколько раз подряд часть файла переподключается без заметного продвижения.
const SEGMENT_RETRIES: u32 = 3;
/// Столько тишины внутри части — и соединение открывается заново.
const CHUNK_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(20) };

/// Временный файл загрузки. У каждой попытки своё имя (брошенная попытка не испортит следующую);
/// не переименованный на место файл удаляется сам.
struct TempFile(Option<PathBuf>);

impl TempFile {
    fn new(dest: &Path) -> TempFile {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TempFile(Some(with_suffix(dest, &format!(".{}-{n}.part", std::process::id()))))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("временный файл уже перенесён")
    }

    async fn commit(mut self, dest: &Path) -> Result<()> {
        static BACKUP_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = BACKUP_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let backup = with_suffix(dest, &format!(".{}-{n}.bak", std::process::id()));

        // Windows не заменяет существующий файл через rename. Сохраняем старый
        // файл рядом, пока новая проверенная версия не окажется на его месте.
        let had_old = match tokio::fs::rename(dest, &backup).await {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };

        if let Err(error) = tokio::fs::rename(self.path(), dest).await {
            if had_old {
                if let Err(restore) = tokio::fs::rename(&backup, dest).await {
                    return Err(anyhow!(
                        "не удалось установить новый файл ({error}) и вернуть старый ({restore}); резервная копия: {}",
                        backup.display()
                    ));
                }
            }
            return Err(error.into());
        }

        self.0 = None;
        if had_old {
            // Очистка резервной копии не влияет на успешно завершённую замену.
            let _ = tokio::fs::remove_file(&backup).await;
        }
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Размер файла по ответу сервера, если он умеет отдавать куски и файл достаточно большой.
fn ranged_size(resp: &reqwest::Response) -> Option<u64> {
    let h = resp.headers();
    let ranges_ok = h.get(reqwest::header::ACCEPT_RANGES).and_then(|v| v.to_str().ok()).map(|v| v.eq_ignore_ascii_case("bytes")).unwrap_or(false);
    let len = h.get(reqwest::header::CONTENT_LENGTH)?.to_str().ok()?.parse::<u64>().ok()?;
    // Content-Encoding (сжатие) ломает смещения — такие ответы качаем обычным потоком
    let plain = !h.contains_key(reqwest::header::CONTENT_ENCODING);
    (resp.status() == reqwest::StatusCode::OK && ranges_ok && plain && len >= PARALLEL_MIN).then_some(len)
}

/// Сервер обещал куски, но не отдал — тогда качаем одним потоком.
#[derive(Debug)]
struct NoRanges;

impl std::fmt::Display for NoRanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::i18n::tr("сервер не отдал часть файла"))
    }
}
impl std::error::Error for NoRanges {}

/// Качает байты `start..=end`. Оборвалось соединение — продолжает с того же места, а не заново.
/// `head` — уже открытый ответ с начала файла (только для первой части).
async fn fetch_segment(
    c: &reqwest::Client,
    url: &str,
    tmp: &Path,
    start: u64,
    end: u64,
    mut head: Option<reqwest::Response>,
    progress: &SharedProgress,
    curseforge_key: Option<&str>,
) -> Result<()> {
    let mut f = tokio::fs::OpenOptions::new().write(true).open(tmp).await?;
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let mut w = BufWriter::with_capacity(256 * 1024, f);
    let mut pos = start;
    let mut fails = 0u32;
    while pos <= end {
        let before = pos;
        let outcome: Result<()> = async {
            let mut resp = match head.take() {
                Some(r) => r,
                None => {
                    let request = c.get(url).header(reqwest::header::RANGE, format!("bytes={pos}-{end}"));
                    let r = with_curseforge_key(request, url, curseforge_key).send().await?.error_for_status()?;
                    if r.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                        return Err(NoRanges.into());
                    }
                    r
                }
            };
            while pos <= end {
                let next = tokio::time::timeout(CHUNK_TIMEOUT, resp.chunk()).await.map_err(|_| anyhow!("{}", crate::i18n::tr("загрузка почти остановилась")))??;
                let Some(chunk) = next else { break };
                let n = (chunk.len() as u64).min(end + 1 - pos) as usize;
                w.write_all(&chunk[..n]).await?;
                pos += n as u64;
                progress.add_done(n as u64);
            }
            Ok(())
        }
        .await;
        if pos > end {
            break;
        }
        // сервер без кусков или ошибка нашего диска — переподключение не поможет
        if outcome.as_ref().err().is_some_and(|e| e.is::<NoRanges>() || e.is::<std::io::Error>()) {
            return outcome;
        }
        if pos - before >= 256 * 1024 {
            fails = 0;
        }
        fails += 1;
        if fails > SEGMENT_RETRIES {
            return Err(outcome.err().unwrap_or_else(|| anyhow!("{}", crate::tf!("часть файла получена не полностью: {}", url))));
        }
        tokio::time::sleep(Duration::from_millis(250 * fails as u64)).await;
    }
    w.flush().await?;
    Ok(())
}

fn ensure_sha1(got: &str, expected: &str, url: &str) -> Result<()> {
    if !got.eq_ignore_ascii_case(expected) {
        bail!("{}", crate::tf!("контрольная сумма не совпала для {}: ожидалось {}, получено {}", url, expected, got));
    }
    Ok(())
}

async fn download_segmented(
    c: &reqwest::Client,
    first: reqwest::Response,
    dest: &Path,
    sha1: Option<&str>,
    progress: &SharedProgress,
    size: u64,
    curseforge_key: Option<&str>,
) -> Result<()> {
    // конечный адрес после перенаправлений: части не должны каждый раз проходить их заново
    let url = first.url().to_string();
    let guard = TempFile::new(dest);
    let tmp = guard.path().to_path_buf();
    {
        let f = tokio::fs::File::create(&tmp).await?;
        f.set_len(size).await?;
    }
    let n = (size / (1024 * 1024)).clamp(2, MAX_SEGMENTS);
    let step = size.div_ceil(n);
    let mut set: JoinSet<Result<()>> = JoinSet::new();
    let mut head = Some(first);
    for i in 0..n {
        let (start, end) = (i * step, ((i + 1) * step).min(size) - 1);
        if start > end {
            break;
        }
        let (c, url, tmp, p, head, key) =
            (c.clone(), url.clone(), tmp.clone(), progress.clone(), head.take(), curseforge_key.map(str::to_owned));
        set.spawn(async move { fetch_segment(&c, &url, &tmp, start, end, head, &p, key.as_deref()).await });
    }
    let mut err: Option<anyhow::Error> = None;
    while let Some(r) = set.join_next().await {
        let r = r.map_err(|e| anyhow!("{}", crate::tf!("задача загрузки прервана: {}", e))).and_then(|x| x);
        if let Err(e) = r {
            if err.is_none() {
                err = Some(e);
                set.abort_all();
            }
        }
    }
    if let Some(e) = err {
        return Err(e);
    }
    if let Some(expected) = sha1 {
        let got = tokio::task::spawn_blocking(move || file_sha1(&tmp)).await??;
        ensure_sha1(&got, expected, &url)?;
    }
    guard.commit(dest).await
}

async fn stream_to_file(mut resp: reqwest::Response, dest: &Path, sha1: Option<&str>, progress: Option<&SharedProgress>) -> Result<()> {
    let url = resp.url().to_string();
    if let (Some(p), Some(size)) = (progress, resp.content_length()) { p.set_total_if_empty(size); }
    let tmp = TempFile::new(dest);
    let mut file = BufWriter::with_capacity(256 * 1024, tokio::fs::File::create(tmp.path()).await?);
    let mut hasher = Sha1::new();
    while let Some(chunk) = resp.chunk().await? {
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        if let Some(p) = progress {
            p.add_done(chunk.len() as u64);
        }
    }
    file.flush().await?;
    drop(file);
    if let Some(expected) = sha1 {
        ensure_sha1(&hex::encode(hasher.finalize()), expected, &url)?;
    }
    tmp.commit(dest).await
}

/// Сохраняет ответ с контролем устойчивого падения скорости.
/// При деградации возвращает Stalled, чтобы вызывающий код мог перейти на новый URL.
pub(crate) async fn save_response_monitored(
    c: &reqwest::Client,
    resp: reqwest::Response,
    dest: &Path,
    sha1: Option<&str>,
    progress: &SharedProgress,
    size: u64,
) -> Result<()> {
    let save = save_response(c, resp, dest, sha1, Some(progress), None);
    unless_stalled(save, progress, size).await
}

/// Сохраняет уже начатый ответ в файл: большой файл с поддержкой кусков — несколькими соединениями.
pub(crate) async fn save_response(
    c: &reqwest::Client,
    resp: reqwest::Response,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
    curseforge_key: Option<&str>,
) -> Result<()> {
    if let Some(size) = ranged_size(&resp) {
        if let Some(p) = progress { p.set_total_if_empty(size); }
        let seg = crate::progress::Progress::child(progress);
        let r = download_segmented(c, resp, dest, sha1, &seg, size, curseforge_key).await;
        if r.is_err() {
            seg.rollback();
        }
        return r;
    }
    stream_to_file(resp, dest, sha1, progress).await
}

async fn try_download(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
    curseforge_key: Option<&str>,
) -> Result<()> {
    let resp = with_curseforge_key(c.get(url), url, curseforge_key).send().await?.error_for_status()?;
    match save_response(c, resp, dest, sha1, progress, curseforge_key).await {
        Err(e) if e.is::<NoRanges>() => {
            let resp = with_curseforge_key(c.get(url), url, curseforge_key).send().await?.error_for_status()?;
            stream_to_file(resp, dest, sha1, progress).await
        }
        r => r,
    }
}

/// Задача загрузки с несколькими зеркалами: берётся первое, которое ответило.
#[derive(Clone)]
pub struct DownloadJob {
    pub urls: Vec<String>,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: u64,
    /// Ключ применяется только к официальным хостам CurseForge CDN.
    pub curseforge_key: Option<String>,
}

impl std::fmt::Debug for DownloadJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadJob")
            .field("urls", &self.urls)
            .field("dest", &self.dest)
            .field("sha1", &self.sha1)
            .field("size", &self.size)
            .field("curseforge_key", &self.curseforge_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

const STALL_WINDOW: Duration = if cfg!(test) { Duration::from_millis(900) } else { Duration::from_secs(8) };
/// Полностью остановившийся канал.
const STALL_MIN_BYTES: u64 = 8 * 1024;
/// Адрес переключается только после того, как успел показать заметную скорость.
const SPEED_BASELINE_BPS: f64 = if cfg!(test) { 32.0 * 1024.0 } else { 128.0 * 1024.0 };
const SPEED_FLOOR_BPS: f64 = if cfg!(test) { 8.0 * 1024.0 } else { 64.0 * 1024.0 };
const SPEED_DROP_RATIO: f64 = 0.25;
const SPEED_SLOW_WINDOWS: u8 = 2;

fn should_switch_for_speed(baseline_bps: f64, current_bps: f64) -> bool {
    baseline_bps >= SPEED_BASELINE_BPS
        && current_bps < (baseline_bps * SPEED_DROP_RATIO).max(SPEED_FLOOR_BPS)
}

/// Попытку бросили, потому что данные почти не шли.
#[derive(Debug)]
struct Stalled;

impl std::fmt::Display for Stalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::i18n::tr("загрузка почти остановилась"))
    }
}
impl std::error::Error for Stalled {}

async fn unless_stalled(fut: impl std::future::Future<Output = Result<()>>, attempt: &SharedProgress, size: u64) -> Result<()> {
    tokio::pin!(fut);
    let mut seen = 0u64;
    let mut baseline_bps: Option<f64> = None;
    let mut slow_windows = 0u8;
    loop {
        tokio::select! {
            r = &mut fut => return r,
            _ = tokio::time::sleep(STALL_WINDOW) => {
                let now = attempt.done_bytes();
                let delta = now.saturating_sub(seen);
                // Все байты уже получены — может идти проверка SHA-1, не прерываем её.
                if size > 0 && now >= size {
                    seen = now;
                    continue;
                }
                if delta < STALL_MIN_BYTES {
                    return Err(Stalled.into());
                }
                let rate = delta as f64 / STALL_WINDOW.as_secs_f64().max(0.001);
                if let Some(base) = baseline_bps {
                    if should_switch_for_speed(base, rate) {
                        slow_windows = slow_windows.saturating_add(1);
                        if slow_windows >= SPEED_SLOW_WINDOWS {
                            return Err(Stalled.into());
                        }
                    } else {
                        slow_windows = 0;
                    }
                    // Краткий всплеск не снижает накопленную оценку хорошей скорости.
                    baseline_bps = Some(base.max(rate));
                } else if rate >= SPEED_BASELINE_BPS {
                    baseline_bps = Some(rate);
                }
                seen = now;
            }
        }
    }
}

fn is_present(dest: &Path, sha1: Option<&str>) -> bool {
    dest.exists()
        && match sha1 {
            None => true,
            Some(h) => file_sha1(dest).map(|x| x.eq_ignore_ascii_case(h)).unwrap_or(false),
        }
}

/// Размер из манифеста должен совпасть с реальным (защита от обрезанных/подменённых файлов).
fn check_size(job: &DownloadJob) -> Result<()> {
    if job.size == 0 {
        return Ok(());
    }
    let got = std::fs::metadata(&job.dest).map(|m| m.len()).unwrap_or(0);
    if got != job.size {
        let _ = std::fs::remove_file(&job.dest);
        bail!("{}", crate::tf!("размер файла не совпал для {}: ожидалось {}, получено {}", job.dest.display(), job.size, got));
    }
    Ok(())
}

pub async fn download_job(c: &reqwest::Client, job: &DownloadJob, progress: Option<&SharedProgress>) -> Result<()> {
    if is_present(&job.dest, job.sha1.as_deref()) {
        return Ok(());
    }
    if let Some(dir) = job.dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let list = candidates(&job.urls, job.sha1.is_some());
    // Есть запасной адрес — по одной попытке на каждый и два круга; адрес один — три попытки.
    let rounds = if list.len() > 1 { 2 } else { 3 };
    let mut last: Option<anyhow::Error> = None;
    let mut stalled: Option<String> = None;
    for round in 0..rounds {
        let order = by_health(&list);
        let mut trouble = false;
        for url in &order {
            let attempt = crate::progress::Progress::child(progress);
            let fut = try_download(c, url, &job.dest, job.sha1.as_deref(), Some(&attempt), job.curseforge_key.as_deref());
            // Контролируем скорость и для единственной ссылки: именно так скачиваются
            // многие файлы Modrinth/CurseForge без зеркала. После нескольких переподключений
            // ниже остаётся одна терпеливая попытка, если источник всё же живой.
            let res = unless_stalled(fut, &attempt, job.size).await;
            match res.and_then(|()| check_size(job)) {
                Ok(()) => {
                    note_host_ok(url, attempt.done_bytes());
                    return Ok(());
                }
                Err(e) => {
                    attempt.rollback();
                    if e.is::<Stalled>() {
                        stalled.get_or_insert_with(|| url.clone());
                    }
                    if is_host_trouble(&e) {
                        note_host_fail(url);
                    }
                    trouble |= is_transient(&e);
                    last = Some(e);
                }
            }
        }
        // везде честное «нет такого файла» — повторять незачем
        if !trouble || round + 1 == rounds {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500 * (round as u64 + 1))).await;
    }
    // Очень медленный, но живой адрес: после нескольких быстрых переподключений даём ему
    // последнюю возможность завершить файл. Это особенно важно, когда альтернативной ссылки нет.
    if let Some(url) = stalled {
        let attempt = crate::progress::Progress::child(progress);
        match try_download(c, &url, &job.dest, job.sha1.as_deref(), Some(&attempt), job.curseforge_key.as_deref()).await.and_then(|()| check_size(job)) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempt.rollback();
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("{}", crate::tf!("нет ссылок для {}", job.dest.display()))))
}

/// Параллельная загрузка списка задач. Неудачные в конце пробуются ещё раз.
pub async fn download_all(c: &reqwest::Client, jobs: Vec<DownloadJob>, concurrency: usize, progress: &SharedProgress) -> Result<()> {
    let failed = download_all_soft(c, jobs, concurrency, progress).await;
    let n = failed.len();
    match failed.into_iter().next() {
        None => Ok(()),
        Some((_, e)) => Err(e.context(crate::tf!("не скачано файлов: {}. Повторите — готовые файлы заново не качаются", n))),
    }
}

/// То же, но вместо ошибки возвращает задачи, которые так и не удалось выполнить.
pub async fn download_all_soft(c: &reqwest::Client, mut jobs: Vec<DownloadJob>, concurrency: usize, progress: &SharedProgress) -> Vec<(DownloadJob, anyhow::Error)> {
    // крупные первыми: мелкие потом заполняют канал, и в конце не ждём один большой файл
    jobs.sort_by(|a, b| b.size.cmp(&a.size));
    for job in &jobs {
        progress.add_total(job.size);
        progress.add_files(1);
    }
    let (failed, gave_up) = run_jobs(c, jobs, concurrency, progress).await;
    if failed.is_empty() || gave_up {
        return failed;
    }
    let again: Vec<DownloadJob> = failed.into_iter().map(|(j, _)| j).collect();
    run_jobs(c, again, (concurrency / 4).max(2), progress).await.0
}

/// Сколько «мест» занимает задача: мелкие файлы идут гуще, крупные (каждый и так в несколько соединений) — реже.
fn weight(size: u64) -> u32 {
    match size {
        0 => 4,
        s if s <= 256 * 1024 => 2,
        s if s < PARALLEL_MIN => 4,
        _ => 16,
    }
}

/// Возвращает неудачные задачи и признак «бросили всё»: сбоев так много, что мучить тысячи файлов незачем.
async fn run_jobs(c: &reqwest::Client, jobs: Vec<DownloadJob>, concurrency: usize, progress: &SharedProgress) -> (Vec<(DownloadJob, anyhow::Error)>, bool) {
    let slots = (concurrency.max(1) * 4) as u32;
    let sem = Arc::new(Semaphore::new(slots as usize));
    let limit = (jobs.len() / 20).max(20);
    let jobs = Arc::new(jobs);
    let mut finished = vec![false; jobs.len()];
    let mut set: JoinSet<(usize, Result<()>)> = JoinSet::new();
    for i in 0..jobs.len() {
        let (c, sem, p, jobs) = (c.clone(), sem.clone(), progress.clone(), jobs.clone());
        let need = weight(jobs[i].size).min(slots);
        set.spawn(async move {
            let _permit = sem.acquire_many_owned(need).await;
            let r = download_job(&c, &jobs[i], Some(&p)).await;
            if r.is_ok() {
                p.file_done();
            }
            (i, r)
        });
    }
    let (mut failed, mut done, mut gave_up) = (Vec::new(), 0usize, false);
    while let Some(res) = set.join_next().await {
        // прерванные и упавшие задачи сюда не попадут — их подберём ниже по `finished`
        let Ok((i, r)) = res else { continue };
        finished[i] = true;
        match r {
            Ok(()) => done += 1,
            Err(e) => failed.push((jobs[i].clone(), e)),
        }
        if !gave_up && (failed.len() > limit || (done == 0 && failed.len() >= 16)) {
            gave_up = true;
            set.abort_all();
        }
    }
    for (i, job) in jobs.iter().enumerate() {
        if !finished[i] {
            failed.push((job.clone(), anyhow!("{}", crate::i18n::tr("загрузка прервана: слишком много сбоев подряд"))));
        }
    }
    (failed, gave_up)
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone, Copy)]
    enum Mode {
        Normal,
        /// Каждое соединение обрывается после стольких байт тела.
        DropAfter(usize),
        /// Отдаёт чуть-чуть и замолкает.
        Stall,
        /// Сначала быстро, затем долго отдаёт небольшие порции.
        SpeedDrop,
        NotFound,
    }

    /// Мини-сервер с поддержкой Range; считает, сколько соединений получило куски.
    async fn serve(data: Arc<Vec<u8>>, mode: Mode, ranged: Arc<AtomicUsize>) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { break };
                let (data, ranged) = (data.clone(), ranged.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let total = data.len();
                    let range = req.lines().find_map(|l| l.to_lowercase().strip_prefix("range: bytes=").map(str::to_string));
                    let (head, body) = if matches!(mode, Mode::NotFound) {
                        ("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(), &data[0..0])
                    } else if let Some(r) = range {
                        ranged.fetch_add(1, Ordering::Relaxed);
                        let (a, b) = r.trim().split_once('-').unwrap();
                        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                        (format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b - a + 1), &data[a..=b])
                    } else {
                        (format!("HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"), &data[..])
                    };
                    let _ = s.write_all(head.as_bytes()).await;
                    match mode {
                        Mode::DropAfter(n) => {
                            let _ = s.write_all(&body[..body.len().min(n)]).await;
                            let _ = s.shutdown().await;
                        }
                        Mode::Stall => {
                            let _ = s.write_all(&body[..body.len().min(1000)]).await;
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        }
                        Mode::SpeedDrop => {
                            let fast = body.len().min(128 * 1024);
                            let _ = s.write_all(&body[..fast]).await;
                            for chunk in body[fast..].chunks(1024) {
                                if s.write_all(chunk).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(80)).await;
                            }
                        }
                        _ => {
                            let _ = s.write_all(body).await;
                        }
                    }
                });
            }
        });
        port
    }

    fn sample(len: u32) -> (Vec<u8>, String) {
        let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
        let sha = hex::encode(Sha1::digest(&data));
        (data, sha)
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferrum-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".part")).collect()
    }

    #[tokio::test]
    async fn big_file_is_downloaded_in_parallel_segments_and_matches_sha1() {
        let (data, sha) = sample(20 * 1024 * 1024);
        let ranged = Arc::new(AtomicUsize::new(0));
        let port = serve(Arc::new(data.clone()), Mode::Normal, ranged.clone()).await;
        let dir = scratch("range");
        let dest = dir.join("big.bin");
        let progress = SharedProgress::default();
        download_file(&build_client().unwrap(), &format!("http://127.0.0.1:{port}/big.bin"), &dest, Some(&sha), Some(&progress)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert!(ranged.load(Ordering::Relaxed) >= 4, "ожидали несколько параллельных кусков");
        assert_eq!(progress.done_bytes(), data.len() as u64);
        assert!(leftovers(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn broken_connections_are_resumed_from_where_they_stopped() {
        let (data, sha) = sample(6 * 1024 * 1024);
        let ranged = Arc::new(AtomicUsize::new(0));
        let port = serve(Arc::new(data.clone()), Mode::DropAfter(300 * 1024), ranged.clone()).await;
        let dir = scratch("resume");
        let dest = dir.join("big.bin");
        let progress = SharedProgress::default();
        download_file(&build_client().unwrap(), &format!("http://127.0.0.1:{port}/big.bin"), &dest, Some(&sha), Some(&progress)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        // 6 МиБ кусками по 300 КиБ: без докачки это было бы невозможно
        assert!(ranged.load(Ordering::Relaxed) >= 15, "{}", ranged.load(Ordering::Relaxed));
        assert_eq!(progress.done_bytes(), data.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sustained_speed_drop_switches_to_the_next_download_source() {
        let (data, sha) = sample(512 * 1024);
        let shared = Arc::new(data.clone());
        let slow = serve(shared.clone(), Mode::SpeedDrop, Default::default()).await;
        let fast = serve(shared, Mode::Normal, Default::default()).await;
        let dir = scratch("speed-drop");
        let job = DownloadJob {
            urls: vec![
                format!("http://127.0.0.1:{slow}/slow"),
                format!("http://127.0.0.1:{fast}/fast"),
            ],
            dest: dir.join("mod.jar"),
            sha1: Some(sha),
            size: data.len() as u64,
            curseforge_key: None,
        };
        let progress = SharedProgress::default();
        let started = Instant::now();
        download_job(&build_client().unwrap(), &job, Some(&progress)).await.unwrap();

        assert_eq!(std::fs::read(&job.dest).unwrap(), data);
        assert!(started.elapsed() < Duration::from_secs(5), "slow source was not abandoned: {:?}", started.elapsed());
        assert_eq!(progress.done_bytes(), data.len() as u64);
        assert!(leftovers(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stalled_address_is_left_for_the_next_one_and_remembered() {
        let (data, sha) = sample(200 * 1024);
        let shared = Arc::new(data.clone());
        let bad = serve(shared.clone(), Mode::Stall, Default::default()).await;
        let good = serve(shared, Mode::Normal, Default::default()).await;
        let (bad_url, good_url) = (format!("http://127.0.0.1:{bad}/f"), format!("http://127.0.0.1:{good}/f"));
        let dir = scratch("stall");
        let c = build_client().unwrap();
        let progress = SharedProgress::default();
        let mut took = Vec::new();
        for i in 0..4 {
            let started = Instant::now();
            let job = DownloadJob {
                urls: vec![bad_url.clone(), good_url.clone()],
                dest: dir.join(format!("f{i}")),
                sha1: Some(sha.clone()),
                size: data.len() as u64,
                curseforge_key: None,
            };
            download_job(&c, &job, Some(&progress)).await.unwrap();
            assert_eq!(std::fs::read(&job.dest).unwrap(), data);
            took.push(started.elapsed());
        }
        // после трёх зависаний «плохой» адрес уходит в конец, и четвёртый файл его не ждёт
        assert!(badness(&bad_url) >= BAD_AFTER);
        assert_eq!(by_health(&[bad_url.clone(), good_url.clone()]), vec![good_url, bad_url]);
        assert!(took[0] >= STALL_WINDOW && took[3] < STALL_WINDOW, "{took:?}");
        // брошенные попытки не посчитаны в прогрессе и не оставили мусора
        assert_eq!(progress.done_bytes(), 4 * data.len() as u64);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_file_is_reported_and_others_are_still_downloaded() {
        let (data, sha) = sample(50 * 1024);
        let shared = Arc::new(data.clone());
        let none = serve(shared.clone(), Mode::NotFound, Default::default()).await;
        let good = serve(shared, Mode::Normal, Default::default()).await;
        let dir = scratch("missing");
        let job = |port: u16, name: &str| DownloadJob {
            urls: vec![format!("http://127.0.0.1:{port}/{name}")],
            dest: dir.join(name),
            sha1: Some(sha.clone()),
            size: data.len() as u64,
            curseforge_key: None,
        };
        let c = build_client().unwrap();
        let p = SharedProgress::default();
        let failed = download_all_soft(&c, vec![job(none, "gone"), job(good, "ok")], 4, &p).await;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0.dest, dir.join("gone"));
        assert_eq!(std::fs::read(dir.join("ok")).unwrap(), data);
        assert!(download_all(&c, vec![job(none, "gone")], 4, &p).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod mirror_tests {
    use super::*;

    #[test]
    fn mirror_mapping_and_ordering() {
        assert_eq!(mirror_url("https://libraries.minecraft.net/a/b.jar").unwrap(), "https://bmclapi2.bangbang93.com/maven/a/b.jar");
        assert_eq!(mirror_url("https://resources.download.minecraft.net/ab/abc").unwrap(), "https://bmclapi2.bangbang93.com/assets/ab/abc");
        assert_eq!(mirror_url("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json").unwrap(), "https://bmclapi2.bangbang93.com/mc/game/version_manifest_v2.json");
        assert_eq!(mirror_url("https://meta.fabricmc.net/v2/versions/loader").unwrap(), "https://bmclapi2.bangbang93.com/fabric-meta/v2/versions/loader");
        assert_eq!(mirror_url("https://cdn.modrinth.com/data/x/y.jar").unwrap(), "https://mod.mcimirror.top/data/x/y.jar");
        assert!(mirror_url("https://example.com/a.jar").is_none());
        let u = vec!["https://libraries.minecraft.net/x.jar".to_string()];
        set_mirror_mode("fallback");
        assert_eq!(expand_urls(&u)[0], u[0]);
        assert_eq!(expand_urls(&u).len(), 2);
        set_mirror_mode("prefer");
        assert!(expand_urls(&u)[0].starts_with("https://bmclapi2"));
        set_mirror_mode("off");
        assert_eq!(expand_urls(&u), u);
        set_mirror_mode("fallback");
    }

    #[test]
    fn proxy_validation() {
        assert!(build_client_with("").is_ok());
        assert!(build_client_with("socks5://127.0.0.1:1080").is_ok());
        assert!(build_client_with("http://127.0.0.1:8080").is_ok());
        assert!(build_client_with("не адрес").is_err());
    }
}

#[cfg(test)]
mod curseforge_download_auth_tests {
    use super::*;

    #[test]
    fn curseforge_key_is_scoped_to_official_https_cdn_hosts() {
        assert!(is_curseforge_cdn_url("https://edge.forgecdn.net/files/123/4/mod.jar"));
        assert!(is_curseforge_cdn_url("https://mediafilez.forgecdn.net/files/123/4/mod.jar"));
        assert!(!is_curseforge_cdn_url("http://edge.forgecdn.net/files/123/4/mod.jar"));
        assert!(!is_curseforge_cdn_url("https://edge.forgecdn.net.evil.example/mod.jar"));
        assert!(!is_curseforge_cdn_url("https://cdn.modrinth.com/mod.jar"));
        assert!(!is_curseforge_cdn_url("https://edge.forgecdn.net:444/mod.jar"));
    }

    #[test]
    fn api_key_header_is_only_added_to_curseforge_cdn_requests() {
        let c = build_client().unwrap();
        let cf = with_curseforge_key(
            c.get("https://edge.forgecdn.net/files/123/4/mod.jar"),
            "https://edge.forgecdn.net/files/123/4/mod.jar",
            Some("example-key"),
        ).build().unwrap();
        assert_eq!(cf.headers().get("x-api-key").unwrap(), "example-key");

        let mr = with_curseforge_key(
            c.get("https://cdn.modrinth.com/mod.jar"),
            "https://cdn.modrinth.com/mod.jar",
            Some("example-key"),
        ).build().unwrap();
        assert!(mr.headers().get("x-api-key").is_none());
    }

    #[test]
    fn cross_host_curseforge_redirect_is_blocked_but_cdn_redirect_is_allowed() {
        assert!(may_follow_redirect(
            "https://edge.forgecdn.net/files/123/4/mod.jar",
            "https://mediafilez.forgecdn.net/files/123/4/mod.jar",
        ));
        assert!(!may_follow_redirect(
            "https://edge.forgecdn.net/files/123/4/mod.jar",
            "https://downloads.evil.example/mod.jar",
        ));
        assert!(may_follow_redirect(
            "https://cdn.modrinth.com/mod.jar",
            "https://downloads.example/mod.jar",
        ));
    }
}


#[cfg(test)]
mod adaptive_speed_tests {
    use super::*;

    #[test]
    fn detects_sustained_speed_degradation_without_rejecting_slow_links() {
        let baseline = 7.5 * 1024.0 * 1024.0;
        assert!(should_switch_for_speed(baseline, 300.0 * 1024.0));
        assert!(!should_switch_for_speed(90.0 * 1024.0, 70.0 * 1024.0));
        assert!(!should_switch_for_speed(baseline, baseline * 0.5));
    }
}


#[cfg(test)]
mod atomic_replace_tests {
    use super::*;

    #[tokio::test]
    async fn temp_file_commit_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("ferrum-atomic-replace-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let dest = dir.join("mod.jar");
        tokio::fs::write(&dest, b"old-mod").await.unwrap();

        let temp = TempFile::new(&dest);
        tokio::fs::write(temp.path(), b"new-mod").await.unwrap();
        temp.commit(&dest).await.unwrap();

        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"new-mod");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
