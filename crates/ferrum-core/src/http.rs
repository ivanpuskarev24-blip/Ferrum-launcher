use crate::progress::SharedProgress;
use crate::util::with_suffix;
use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const USER_AGENT: &str = concat!("FerrumLauncher/", env!("CARGO_PKG_VERSION"));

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
        .tcp_keepalive(Duration::from_secs(30));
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

/// GET с повтором при перегрузке API (429/503/502): ждёт `Retry-After` (но не дольше 20 с) или нарастающую паузу.
async fn get_with_retry(c: &reqwest::Client, url: &str) -> Result<reqwest::Response> {
    let mut last: Option<anyhow::Error> = None;
    for u in expand_urls(&[url.to_string()]) {
        match get_with_retry_one(c, &u).await {
            Ok(r) => return Ok(r),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("GET {url}")))
}

async fn get_with_retry_one(c: &reqwest::Client, url: &str) -> Result<reqwest::Response> {
    let mut attempt = 0u64;
    loop {
        let resp = c.get(url).send().await.with_context(|| format!("GET {url}"))?;
        let st = resp.status().as_u16();
        if matches!(st, 429 | 502 | 503) && attempt < 3 {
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
        return resp.error_for_status().with_context(|| format!("GET {url}"));
    }
}

pub async fn get_json<T: DeserializeOwned>(c: &reqwest::Client, url: &str) -> Result<T> {
    let resp = get_with_retry(c, url).await?;
    resp.json::<T>().await.with_context(|| crate::tf!("разбор JSON от {}", url))
}

pub async fn get_text(c: &reqwest::Client, url: &str) -> Result<String> {
    Ok(get_with_retry(c, url).await?.text().await?)
}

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

/// Скачивает файл (с повторами). Если файл уже есть и хэш совпал (или хэша нет) — ничего не делает.
pub async fn download_file(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
) -> Result<()> {
    if dest.exists() {
        match sha1 {
            None => return Ok(()),
            Some(h) => {
                if file_sha1(dest).map(|x| x.eq_ignore_ascii_case(h)).unwrap_or(false) {
                    return Ok(());
                }
            }
        }
    }
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut last: Option<anyhow::Error> = None;
    for attempt in 0..3u64 {
        match try_download(c, url, dest, sha1, progress).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("{}", crate::i18n::tr("загрузка не удалась"))))
}

/// Файлы от этого размера качаем несколькими соединениями сразу: одно TCP-соединение у многих CDN/провайдеров
/// упирается в потолок (200 КБ/с – 1.5 МБ/с), а несколько параллельных суммируются.
const PARALLEL_MIN: u64 = 8 * 1024 * 1024;
const MAX_SEGMENTS: u64 = 8;

/// Размер файла по ответу сервера, если он умеет отдавать куски и файл достаточно большой.
fn ranged_size(resp: &reqwest::Response) -> Option<u64> {
    let h = resp.headers();
    let ranges_ok = h.get(reqwest::header::ACCEPT_RANGES).and_then(|v| v.to_str().ok()).map(|v| v.eq_ignore_ascii_case("bytes")).unwrap_or(false);
    let len = h.get(reqwest::header::CONTENT_LENGTH)?.to_str().ok()?.parse::<u64>().ok()?;
    // Content-Encoding (сжатие) ломает смещения — такие ответы качаем обычным потоком
    let plain = !h.contains_key(reqwest::header::CONTENT_ENCODING);
    (ranges_ok && plain && len >= PARALLEL_MIN).then_some(len)
}

async fn fetch_segment(c: &reqwest::Client, url: &str, tmp: &Path, start: u64, end: u64, progress: Option<&SharedProgress>) -> Result<()> {
    let mut resp = c.get(url).header(reqwest::header::RANGE, format!("bytes={start}-{end}")).send().await?.error_for_status()?;
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        bail!("{}", crate::tf!("сервер не отдал часть файла: {}", url));
    }
    let mut f = tokio::fs::OpenOptions::new().write(true).open(tmp).await?;
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let mut w = BufWriter::with_capacity(256 * 1024, f);
    let mut got = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        w.write_all(&chunk).await?;
        got += chunk.len() as u64;
        if let Some(p) = progress {
            p.add_done(chunk.len() as u64);
        }
    }
    w.flush().await?;
    if got != end - start + 1 {
        bail!("{}", crate::tf!("часть файла получена не полностью: {}", url));
    }
    Ok(())
}

async fn download_segmented(c: &reqwest::Client, url: &str, dest: &Path, sha1: Option<&str>, progress: Option<&SharedProgress>, size: u64) -> Result<()> {
    let tmp = with_suffix(dest, ".part");
    {
        let f = tokio::fs::File::create(&tmp).await?;
        f.set_len(size).await?;
    }
    let n = (size / (2 * 1024 * 1024)).clamp(2, MAX_SEGMENTS);
    let step = size.div_ceil(n);
    let mut set: JoinSet<Result<()>> = JoinSet::new();
    for i in 0..n {
        let (start, end) = (i * step, ((i + 1) * step).min(size) - 1);
        if start > end {
            break;
        }
        let (c, url, tmp, p) = (c.clone(), url.to_string(), tmp.clone(), progress.cloned());
        set.spawn(async move { fetch_segment(&c, &url, &tmp, start, end, p.as_ref()).await });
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
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    if let Some(expected) = sha1 {
        let t2 = tmp.clone();
        let got = tokio::task::spawn_blocking(move || file_sha1(&t2)).await??;
        if !got.eq_ignore_ascii_case(expected) {
            let _ = tokio::fs::remove_file(&tmp).await;
            bail!("{}", crate::tf!("контрольная сумма не совпала для {}: ожидалось {}, получено {}", url, expected, got));
        }
    }
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}

async fn try_download(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
) -> Result<()> {
    let mut resp = c.get(url).send().await?.error_for_status()?;
    // Большой файл, сервер умеет куски: бросаем этот поток и качаем несколькими соединениями сразу
    // (мелкие файлы идут как раньше, без лишних запросов). Не вышло — продолжаем обычной загрузкой.
    if let Some(size) = ranged_size(&resp) {
        let seg = crate::progress::Progress::child(progress);
        if download_segmented(c, url, dest, sha1, Some(&seg), size).await.is_ok() {
            return Ok(());
        }
        seg.rollback();
        resp = c.get(url).send().await?.error_for_status()?;
    }
    let tmp = with_suffix(dest, ".part");
    let mut file = BufWriter::with_capacity(256 * 1024, tokio::fs::File::create(&tmp).await?);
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
        let got = hex::encode(hasher.finalize());
        if !got.eq_ignore_ascii_case(expected) {
            let _ = tokio::fs::remove_file(&tmp).await;
            bail!("{}", crate::tf!("контрольная сумма не совпала для {}: ожидалось {}, получено {}", url, expected, got));
        }
    }
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}

/// Задача загрузки с несколькими зеркалами: берётся первое, которое ответило.
#[derive(Clone, Debug)]
pub struct DownloadJob {
    pub urls: Vec<String>,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: u64,
}

const STALL_WINDOW: Duration = Duration::from_secs(12);
const STALL_MIN_BYTES: u64 = 48 * 1024;

async fn unless_stalled(fut: impl std::future::Future<Output = Result<()>>, attempt: &SharedProgress, size: u64) -> Result<()> {
    tokio::pin!(fut);
    let mut seen = 0u64;
    loop {
        tokio::select! {
            r = &mut fut => return r,
            _ = tokio::time::sleep(STALL_WINDOW) => {
                let now = attempt.done_bytes();
                // всё уже скачано — идёт проверка суммы, не прерываем
                if now.saturating_sub(seen) < STALL_MIN_BYTES && !(size > 0 && now >= size) {
                    bail!("{}", crate::i18n::tr("загрузка почти остановилась"));
                }
                seen = now;
            }
        }
    }
}

pub async fn download_job(c: &reqwest::Client, job: &DownloadJob, progress: Option<&SharedProgress>) -> Result<()> {
    let mut last: Option<anyhow::Error> = None;
    let mut urls = expand_urls(&job.urls);
    // стороннее зеркало модов используем только когда файл можно проверить по контрольной сумме
    if job.sha1.is_none() {
        urls.retain(|u| !u.starts_with(MCIM));
    }
    for (i, url) in urls.iter().enumerate() {
        let attempt = crate::progress::Progress::child(progress);
        let fut = download_file(c, url, &job.dest, job.sha1.as_deref(), Some(&attempt));
        // пока есть запасной адрес, «зависшую» загрузку не ждём, а переходим к нему
        let res = if i + 1 < urls.len() { unless_stalled(fut, &attempt, job.size).await } else { fut.await };
        match res {
            Ok(()) => {
                // размер из манифеста должен совпасть с реальным (защита от обрезанных/подменённых файлов)
                let got = std::fs::metadata(&job.dest).map(|m| m.len()).unwrap_or(0);
                if job.size > 0 && got != job.size {
                    let _ = std::fs::remove_file(&job.dest);
                    attempt.rollback();
                    last = Some(anyhow!("{}", crate::tf!("размер файла не совпал для {}: ожидалось {}, получено {}", job.dest.display(), job.size, got)));
                    continue;
                }
                return Ok(());
            }
            Err(e) => {
                attempt.rollback();
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("{}", crate::tf!("нет ссылок для {}", job.dest.display()))))
}

/// Параллельная загрузка списка задач.
pub async fn download_all(
    c: &reqwest::Client,
    jobs: Vec<DownloadJob>,
    concurrency: usize,
    progress: &SharedProgress,
) -> Result<()> {
    let sem = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut set: JoinSet<Result<()>> = JoinSet::new();
    for job in jobs {
        progress.add_total(job.size);
        progress.add_files(1);
        let c = c.clone();
        let sem = sem.clone();
        let p = progress.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await?;
            let r = download_job(&c, &job, Some(&p)).await;
            if r.is_ok() {
                p.file_done();
            }
            r
        });
    }
    let mut first_err: Option<anyhow::Error> = None;
    while let Some(res) = set.join_next().await {
        let outcome = match res {
            Ok(r) => r,
            Err(e) => Err(anyhow!("{}", crate::tf!("задача загрузки прервана: {}", e))),
        };
        if let Err(e) = outcome {
            if first_err.is_none() {
                first_err = Some(e);
                set.abort_all();
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Мини-сервер с поддержкой HEAD и Range; считает, сколько соединений получило куски.
    async fn serve(data: Arc<Vec<u8>>, ranged: Arc<std::sync::atomic::AtomicUsize>) -> u16 {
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
                    if req.starts_with("HEAD") {
                        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n").as_bytes()).await;
                    } else if let Some(r) = req.lines().find_map(|l| l.to_lowercase().strip_prefix("range: bytes=").map(str::to_string)) {
                        ranged.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let (a, b) = r.trim().split_once('-').unwrap();
                        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                        let _ = s.write_all(format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b - a + 1).as_bytes()).await;
                        let _ = s.write_all(&data[a..=b]).await;
                    } else {
                        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n").as_bytes()).await;
                        let _ = s.write_all(&data).await;
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn big_file_is_downloaded_in_parallel_segments_and_matches_sha1() {
        let data: Vec<u8> = (0..(20 * 1024 * 1024u32)).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
        let sha = hex::encode(Sha1::digest(&data));
        let ranged = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let port = serve(Arc::new(data.clone()), ranged.clone()).await;
        let dir = std::env::temp_dir().join(format!("ferrum-range-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("big.bin");
        let c = build_client().unwrap();
        let progress = SharedProgress::default();
        download_file(&c, &format!("http://127.0.0.1:{port}/big.bin"), &dest, Some(&sha), Some(&progress)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert!(ranged.load(std::sync::atomic::Ordering::Relaxed) >= 4, "ожидали несколько параллельных кусков");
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
