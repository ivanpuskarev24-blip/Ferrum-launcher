//! Автообновление: на старте (если есть интернет) проверяет последний релиз на GitHub.
//! Без интернета проверка молча пропускается.
use crate::http;
use crate::progress::SharedProgress;
use anyhow::{bail, Result};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: Version,
    pub tag: String,
    pub notes: String,
    pub asset_url: String,
    pub asset_name: String,
    pub sha256_url: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Deserialize, Clone)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// Версия, вшитая при сборке (в CI из тега релиза через `FERRUM_VERSION`, иначе из Cargo.toml).
fn built_version() -> Version {
    option_env!("FERRUM_VERSION")
        .and_then(parse_tag)
        .or_else(|| Version::parse(env!("CARGO_PKG_VERSION")).ok())
        .unwrap_or_else(|| Version::new(0, 0, 0))
}

fn installed_marker() -> std::path::PathBuf {
    crate::paths::Paths::discover().root.join("installed_version.txt")
}

/// Версия, до которой этот лаунчер уже обновлял сам себя (если вшитая версия отстала от тега).
fn installed_version() -> Option<Version> {
    parse_tag(&std::fs::read_to_string(installed_marker()).ok()?)
}

/// Текущая версия: большая из вшитой и той, что записана после самообновления.
/// Без этого exe, собранный с неподнятой версией в Cargo.toml, видел бы свой же релиз как «новый» вечно.
pub fn current_version() -> Version {
    let built = built_version();
    match installed_version() {
        Some(v) if v > built => v,
        _ => built,
    }
}

/// `v1.2.3` / `v.1.2.3` → 1.2.3
pub fn parse_tag(tag: &str) -> Option<Version> {
    // терпим «v1.2.3», «v.1.2.3», «release-1.2.3»: всё до первой цифры отбрасываем
    Version::parse(tag.trim().trim_start_matches(|c: char| !c.is_ascii_digit())).ok()
}

/// Для Windows ищем .exe; если несколько — предпочитаем с «windows» в имени.
pub fn pick_asset(assets: &[Asset]) -> Option<&Asset> {
    let exes: Vec<&Asset> = assets.iter().filter(|a| a.name.to_lowercase().ends_with(".exe")).collect();
    exes.iter().find(|a| a.name.to_lowercase().contains("windows")).or(exes.first()).copied()
}

pub fn evaluate(rel: &Release, current: &Version) -> Option<UpdateInfo> {
    if rel.draft || rel.prerelease {
        return None;
    }
    let v = parse_tag(&rel.tag_name)?;
    if v <= *current {
        return None;
    }
    let asset = pick_asset(&rel.assets)?;
    let sha = rel.assets.iter().find(|a| a.name == format!("{}.sha256", asset.name));
    Some(UpdateInfo {
        version: v,
        tag: rel.tag_name.clone(),
        notes: rel.body.clone().unwrap_or_default(),
        asset_url: asset.browser_download_url.clone(),
        asset_name: asset.name.clone(),
        sha256_url: sha.map(|a| a.browser_download_url.clone()),
    })
}

pub fn valid_repo(repo: &str) -> bool {
    let r = repo.trim();
    r.split('/').count() == 2 && !r.starts_with("YOUR_NAME/") && !r.contains(' ') && r.split('/').all(|p| !p.is_empty())
}

/// Ok(None) — обновлений нет или репозиторий не настроен; Err — нет сети/ответа (вызывающий код молча пропускает).
pub async fn check(c: &reqwest::Client, repo: &str) -> Result<Option<UpdateInfo>> {
    if !valid_repo(repo) {
        return Ok(None);
    }
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo.trim());
    let resp = c
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(6))
        .send()
        .await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // релизов ещё нет
    }
    let rel: Release = resp.error_for_status()?.json().await?;
    Ok(evaluate(&rel, &current_version()))
}

/// Удобная обёртка для старта лаунчера: любая ошибка (в т.ч. нет интернета) → None.
pub async fn check_quiet(c: &reqwest::Client, repo: &str) -> Option<UpdateInfo> {
    check(c, repo).await.ok().flatten()
}

fn parse_sha256_file(text: &str) -> Option<String> {
    let t = text.split_whitespace().next()?.to_lowercase();
    (t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit())).then_some(t)
}

fn file_sha256(p: &Path) -> Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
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

/// Скачивает новый exe, сверяет SHA-256 (если он опубликован в релизе) и подменяет текущий файл.
/// После успеха вызовите `restart_self()` и завершите процесс.
pub async fn download_and_apply(c: &reqwest::Client, info: &UpdateInfo, progress: &SharedProgress) -> Result<()> {
    progress.set_label(&crate::tf!("Скачивание обновления {}", info.tag));
    let tmp = std::env::temp_dir().join(format!("ferrum-update-{}.exe", info.version));
    let _ = std::fs::remove_file(&tmp);
    http::download_file(c, &info.asset_url, &tmp, None, Some(progress)).await?;
    // Без опубликованной и корректной контрольной суммы обновление не ставится.
    let Some(u) = &info.sha256_url else {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", crate::i18n::tr("в релизе нет файла контрольной суммы — установка отменена"));
    };
    let Some(exp) = parse_sha256_file(&http::get_text(c, u).await?) else {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", crate::i18n::tr("файл контрольной суммы повреждён — установка отменена"));
    };
    if file_sha256(&tmp)? != exp {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", crate::i18n::tr("контрольная сумма обновления не совпала — установка отменена"));
    }
    // это должен быть исполняемый файл Windows
    let mut magic = [0u8; 2];
    if std::fs::File::open(&tmp).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic)).is_err() || &magic != b"MZ" {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", crate::i18n::tr("скачанный файл не является программой — установка отменена"));
    }
    self_replace::self_replace(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    // Запоминаем установленную версию: новый exe может нести старый номер, и баннер не должен вернуться.
    let m = installed_marker();
    if let Some(dir) = m.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(m, info.version.to_string());
    Ok(())
}

pub fn restart_self() -> Result<()> {
    std::process::Command::new(std::env::current_exe()?).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn tag_with_stray_dot_is_parsed() {
        assert_eq!(parse_tag("v.0.1.7"), Version::parse("0.1.7").ok());
        assert_eq!(parse_tag("v0.1.10"), Version::parse("0.1.10").ok());
        assert!(parse_tag("nightly").is_none());
    }

    use super::*;

    fn rel(tag: &str, assets: &[&str], pre: bool) -> Release {
        Release {
            tag_name: tag.into(),
            body: Some("notes".into()),
            draft: false,
            prerelease: pre,
            assets: assets
                .iter()
                .map(|n| Asset { name: n.to_string(), browser_download_url: format!("https://dl/{n}") })
                .collect(),
        }
    }

    #[test]
    fn tags_and_versions() {
        assert_eq!(parse_tag("v1.2.3"), Some(Version::new(1, 2, 3)));
        assert_eq!(parse_tag("0.10.0"), Some(Version::new(0, 10, 0)));
        assert!(parse_tag("nightly").is_none());
        assert!(parse_tag("v0.10.0").unwrap() > parse_tag("v0.9.9").unwrap());
    }

    #[test]
    fn evaluate_release() {
        let cur = Version::new(0, 1, 0);
        let r = rel("v0.2.0", &["ferrum-launcher-windows-x64.exe", "ferrum-launcher-windows-x64.exe.sha256", "src.zip"], false);
        let u = evaluate(&r, &cur).unwrap();
        assert_eq!(u.asset_name, "ferrum-launcher-windows-x64.exe");
        assert!(u.sha256_url.is_some());
        assert!(evaluate(&rel("v0.1.0", &["a.exe"], false), &cur).is_none(), "та же версия");
        assert!(evaluate(&rel("v0.3.0", &["a.zip"], false), &cur).is_none(), "нет exe");
        assert!(evaluate(&rel("v0.3.0", &["a.exe"], true), &cur).is_none(), "пре-релиз пропускаем");
    }

    #[test]
    fn repo_and_sha() {
        assert!(valid_repo("fuagra/ferrum-launcher"));
        assert!(!valid_repo("YOUR_NAME/ferrum-launcher"));
        assert!(!valid_repo("nonsense"));
        let h = "a".repeat(64);
        assert_eq!(parse_sha256_file(&format!("{h}  file.exe\n")), Some(h));
        assert!(parse_sha256_file("short").is_none());
    }
}
