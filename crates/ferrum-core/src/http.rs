use crate::progress::SharedProgress;
use crate::util::with_suffix;
use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const USER_AGENT: &str = concat!("FerrumLauncher/", env!("CARGO_PKG_VERSION"));

pub fn build_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

pub async fn get_json<T: DeserializeOwned>(c: &reqwest::Client, url: &str) -> Result<T> {
    let resp = c.get(url).send().await.with_context(|| format!("GET {url}"))?;
    let resp = resp.error_for_status().with_context(|| format!("GET {url}"))?;
    resp.json::<T>().await.with_context(|| format!("разбор JSON от {url}"))
}

pub async fn get_text(c: &reqwest::Client, url: &str) -> Result<String> {
    let resp = c.get(url).send().await.with_context(|| format!("GET {url}"))?;
    let resp = resp.error_for_status().with_context(|| format!("GET {url}"))?;
    Ok(resp.text().await?)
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
    Err(last.unwrap_or_else(|| anyhow!("загрузка не удалась")))
}

async fn try_download(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
) -> Result<()> {
    let mut resp = c.get(url).send().await?.error_for_status()?;
    let tmp = with_suffix(dest, ".part");
    let mut file = tokio::fs::File::create(&tmp).await?;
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
            bail!("контрольная сумма не совпала для {url}: ожидалось {expected}, получено {got}");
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

pub async fn download_job(c: &reqwest::Client, job: &DownloadJob, progress: Option<&SharedProgress>) -> Result<()> {
    let mut last: Option<anyhow::Error> = None;
    for url in &job.urls {
        match download_file(c, url, &job.dest, job.sha1.as_deref(), progress).await {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("нет ссылок для {}", job.dest.display())))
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
            Err(e) => Err(anyhow!("задача загрузки прервана: {e}")),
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
