use crate::http;
use crate::paths::Paths;
use crate::progress::SharedProgress;
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Debug)]
pub struct JavaInstall {
    pub path: PathBuf,
    pub major: u32,
    pub version: String,
}

/// `openjdk version "17.0.9"` / `java version "1.8.0_391"` → (строка версии, major).
pub fn parse_java_version(output: &str) -> Option<(String, u32)> {
    let marker = "version \"";
    let start = output.find(marker)? + marker.len();
    let rest = &output[start..];
    let end = rest.find('"')?;
    let v = &rest[..end];
    let mut parts = v.split(|c: char| c == '.' || c == '_' || c == '-' || c == '+');
    let first: u32 = parts.next()?.parse().ok()?;
    let major = if first == 1 { parts.next()?.parse().ok()? } else { first };
    Some((v.to_string(), major))
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

pub fn probe(path: &Path) -> Option<JavaInstall> {
    let mut cmd = std::process::Command::new(path);
    cmd.arg("-version").stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    let (version, major) = parse_java_version(&text)?;
    Some(JavaInstall { path: path.to_path_buf(), major, version })
}

fn find_in_root(root: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let cand = root.join("bin").join(exe_name());
    if cand.is_file() {
        out.push(cand);
        return;
    }
    if depth == 0 {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                find_in_root(&p, depth - 1, out);
            }
        }
    }
}

/// Ищет установленные Java: JAVA_HOME, PATH, типичные папки, собственные рантаймы лаунчера.
pub fn discover(runtimes_dir: &Path) -> Vec<JavaInstall> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(h) = std::env::var("JAVA_HOME") {
        cands.push(Path::new(&h).join("bin").join(exe_name()));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            cands.push(dir.join(exe_name()));
        }
    }
    #[cfg(windows)]
    for base in [
        "C:\\Program Files\\Java",
        "C:\\Program Files (x86)\\Java",
        "C:\\Program Files\\Eclipse Adoptium",
        "C:\\Program Files\\Microsoft",
        "C:\\Program Files\\Zulu",
        "C:\\Program Files\\BellSoft",
        "C:\\Program Files\\Amazon Corretto",
        "C:\\Program Files\\Semeru",
    ] {
        find_in_root(Path::new(base), 2, &mut cands);
    }
    #[cfg(not(windows))]
    find_in_root(Path::new("/usr/lib/jvm"), 2, &mut cands);
    // Java, которую уже скачал официальный лаунчер Minecraft: работает и без интернета
    #[cfg(windows)]
    {
        if let Some(a) = std::env::var_os("APPDATA") {
            find_in_root(&Path::new(&a).join(".minecraft").join("runtime"), 5, &mut cands);
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            let l = Path::new(&l);
            find_in_root(&l.join("Programs").join("Eclipse Adoptium"), 2, &mut cands);
            if let Ok(rd) = std::fs::read_dir(l.join("Packages")) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy().starts_with("Microsoft.4297127D64EC6") {
                        find_in_root(&e.path().join("LocalCache").join("Local").join("runtime"), 5, &mut cands);
                    }
                }
            }
        }
        find_in_root(Path::new("C:\\Program Files\\Eclipse Foundation"), 2, &mut cands);
    }
    find_in_root(runtimes_dir, 4, &mut cands);

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in cands {
        if !c.is_file() {
            continue;
        }
        let key = c.canonicalize().unwrap_or_else(|_| c.clone());
        if !seen.insert(key) {
            continue;
        }
        if let Some(j) = probe(&c) {
            out.push(j);
        }
    }
    out
}

/// Для Java ≤ 8 нужна именно 8 (старый Forge ломается на 9+); иначе — точная или ближайшая новее.
pub fn choose(installs: &[JavaInstall], required: u32) -> Option<&JavaInstall> {
    if let Some(j) = installs.iter().find(|j| j.major == required) {
        return Some(j);
    }
    if required <= 8 {
        return None;
    }
    installs.iter().filter(|j| j.major >= required).min_by_key(|j| j.major)
}

pub async fn ensure_java(
    paths: &Paths,
    c: &reqwest::Client,
    user_path: &str,
    required: u32,
    progress: &SharedProgress,
) -> Result<PathBuf> {
    if !user_path.trim().is_empty() {
        return Ok(PathBuf::from(user_path.trim()));
    }
    let rd = paths.runtimes_dir();
    let installs = tokio::task::spawn_blocking(move || discover(&rd)).await?;
    if let Some(j) = choose(&installs, required) {
        return Ok(j.path.clone());
    }
    match download_adoptium(paths, c, required, progress).await {
        Ok(p) => Ok(p),
        Err(e) => {
            // нет интернета или сервер недоступен: берём любую подходящую уже установленную Java новее нужной
            if required > 8 {
                if let Some(j) = installs.iter().filter(|j| j.major >= required).min_by_key(|j| j.major) {
                    return Ok(j.path.clone());
                }
            }
            Err(anyhow!("{}", crate::tf!("Нужна Java {}, её нет на компьютере, а скачать не удалось (проверьте интернет): {}. Установите Java {} или укажите путь к ней в «Настройках»", required, format!("{e:#}"), required)))
        }
    }
}

/// Скачивает JRE Temurin (только Windows). Java 16 заменяется на 17 (16 больше не выпускается).
pub async fn download_adoptium(
    paths: &Paths,
    c: &reqwest::Client,
    major: u32,
    progress: &SharedProgress,
) -> Result<PathBuf> {
    if !cfg!(windows) {
        bail!("{}", crate::tf!("Автоскачивание Java работает только в Windows: установите Java {} вручную или укажите путь в настройках", major));
    }
    let m = if major == 16 { 17 } else { major };
    progress.set_label(&crate::tf!("Скачивание Java {}", m));
    let url = format!("https://api.adoptium.net/v3/binary/latest/{m}/ga/windows/x64/jre/hotspot/normal/eclipse");
    let archive = paths.cache_dir().join(format!("java-{m}.zip"));
    let dest = paths.runtimes_dir().join(format!("java-{m}"));
    http::download_file(c, &url, &archive, None, Some(progress)).await?;
    let (a, d) = (archive.clone(), dest.clone());
    tokio::task::spawn_blocking(move || crate::util::extract_zip(&a, &d)).await??;
    let mut found = Vec::new();
    find_in_root(&dest, 3, &mut found);
    found.into_iter().next().ok_or_else(|| anyhow!("{}", crate::i18n::tr("после распаковки java.exe не найден")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_java_version("openjdk version \"17.0.9\" 2023-10-17").unwrap().1, 17);
        assert_eq!(parse_java_version("java version \"1.8.0_391\"").unwrap().1, 8);
        assert_eq!(parse_java_version("openjdk version \"21\" 2023-09-19").unwrap().1, 21);
        assert_eq!(parse_java_version("openjdk version \"25-ea\"").unwrap().1, 25);
        assert!(parse_java_version("nonsense").is_none());
    }

    #[test]
    fn choosing() {
        let mk = |m| JavaInstall { path: PathBuf::from("j"), major: m, version: m.to_string() };
        let list = vec![mk(17), mk(21)];
        assert_eq!(choose(&list, 17).unwrap().major, 17);
        assert_eq!(choose(&list, 16).unwrap().major, 17);
        assert!(choose(&list, 8).is_none());
        assert_eq!(choose(&list, 21).unwrap().major, 21);
    }
}
