use super::Loader;
use crate::http::{self, DownloadJob};
use crate::mojang::install::{self, read_version_json, version_json_path};
use crate::mojang::manifest::VersionManifest;
use crate::paths::Paths;
use crate::process::hide_window;
use crate::progress::SharedProgress;
use crate::util::maven_path;
use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FORGE_META: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml";
const NEO_META: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml";
const NEO_1201_META: &str = "https://maven.neoforged.net/releases/net/neoforged/forge/maven-metadata.xml";
const MAX_INSTALLER_JSON_BYTES: u64 = 16 * 1024 * 1024;

/// Версии `<version>…</version>` из maven-metadata.xml.
pub fn parse_metadata_versions(xml: &str) -> Vec<String> {
    let re = regex::Regex::new(r"<version>([^<]+)</version>").unwrap();
    re.captures_iter(xml).map(|c| c[1].to_string()).collect()
}

/// Старые версии NeoForge для Minecraft 1.20.1 публиковались под Maven-артефактом
/// net.neoforged:forge, более новые — под net.neoforged:neoforge.
fn is_neoforge_legacy_line(mc: &str) -> bool {
    mc == "1.20.1"
}

/// 1.21.1 → "21.1."; 1.21 → "21.0."; 26.1 → "26.1.0."; 26.1.2 → "26.1.2."
pub fn neoforge_prefix(mc: &str) -> String {
    let parts: Vec<&str> = mc.split('.').collect();
    if parts.first() == Some(&"1") && parts.len() >= 2 {
        let patch = parts.get(2).copied().unwrap_or("0");
        format!("{}.{}.", parts[1], patch)
    } else if parts.len() == 2 {
        format!("{mc}.0.")
    } else {
        format!("{mc}.")
    }
}

fn numeric_core_and_suffix(v: &str) -> (Vec<u64>, Option<&str>) {
    let (core, suffix) = v.split_once('-').map_or((v, None), |(a, b)| (a, Some(b)));
    let core = core.split('+').next().unwrap_or(core);
    let parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect();
    (parts, suffix)
}

fn compare_prerelease_desc(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let aa: Vec<&str> = a.split(|c| c == '.' || c == '-').collect();
    let bb: Vec<&str> = b.split(|c| c == '.' || c == '-').collect();
    for i in 0..aa.len().max(bb.len()) {
        match (aa.get(i), bb.get(i)) {
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(xn), Ok(yn)) => yn.cmp(&xn),
                    (Ok(_), Err(_)) => Ordering::Greater,
                    (Err(_), Ok(_)) => Ordering::Less,
                    (Err(_), Err(_)) => y.cmp(x),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => break,
        }
    }
    Ordering::Equal
}

fn compare_versions_newest(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (ap, asuf) = numeric_core_and_suffix(a);
    let (bp, bsuf) = numeric_core_and_suffix(b);
    // Prefer a stable build over any prerelease for the same Minecraft line.
    // If only prereleases exist, compare their numeric parts as usual.
    match (asuf, bsuf) {
        (None, Some(_)) => return Ordering::Less,
        (Some(_), None) => return Ordering::Greater,
        _ => {}
    }
    for i in 0..ap.len().max(bp.len()) {
        let order = bp.get(i).copied().unwrap_or(0).cmp(&ap.get(i).copied().unwrap_or(0));
        if order != Ordering::Equal {
            return order;
        }
    }
    match (asuf, bsuf) {
        (Some(x), Some(y)) => compare_prerelease_desc(x, y),
        _ => Ordering::Equal,
    }
}

fn sort_versions_newest(versions: &mut [String]) {
    versions.sort_by(|a, b| compare_versions_newest(a, b));
}

pub fn filter_versions(loader: Loader, mc: &str, all: Vec<String>) -> Vec<String> {
    let mut versions: Vec<String> = match loader {
        Loader::Forge => {
            let prefix = format!("{mc}-");
            all.into_iter().filter_map(|v| v.strip_prefix(&prefix).map(str::to_string)).collect()
        }
        Loader::NeoForge if is_neoforge_legacy_line(mc) => {
            let prefix = format!("{mc}-");
            all.into_iter().filter_map(|v| v.strip_prefix(&prefix).map(str::to_string)).collect()
        }
        Loader::NeoForge => {
            let prefix = neoforge_prefix(mc);
            all.into_iter().filter(|v| v.starts_with(&prefix)).collect()
        }
        _ => Vec::new(),
    };
    sort_versions_newest(&mut versions);
    versions
}

pub async fn list_versions(c: &reqwest::Client, loader: Loader, mc: &str) -> Result<Vec<String>> {
    let url = match loader {
        Loader::Forge => FORGE_META,
        Loader::NeoForge if is_neoforge_legacy_line(mc) => NEO_1201_META,
        Loader::NeoForge => NEO_META,
        _ => bail!("{} не использует Maven-метаданные Forge", loader.label()),
    };
    let xml = http::get_text(c, url).await?;
    Ok(filter_versions(loader, mc, parse_metadata_versions(&xml)))
}

/// Forge до 1.12.2 включительно использует старый формат установщика (install_profile v1).
pub fn is_legacy(mc: &str) -> bool {
    let mut it = mc.split('.');
    let major: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(1);
    let minor: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(99);
    major == 1 && minor <= 12
}

pub(crate) fn installer_url(loader: Loader, mc: &str, lv: &str) -> (String, String) {
    if loader == Loader::Forge {
        let full = format!("{mc}-{lv}");
        (
            format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{full}/forge-{full}-installer.jar"),
            format!("forge-{full}-installer.jar"),
        )
    } else if loader == Loader::NeoForge && is_neoforge_legacy_line(mc) {
        let full = format!("{mc}-{lv}");
        (
            format!("https://maven.neoforged.net/releases/net/neoforged/forge/{full}/forge-{full}-installer.jar"),
            format!("neoforge-{full}-installer.jar"),
        )
    } else {
        (
            format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{lv}/neoforge-{lv}-installer.jar"),
            format!("neoforge-{lv}-installer.jar"),
        )
    }
}

/// Проверяет точное Maven-имя загрузчика в профиле. Допускает classifier (например, `:client`),
/// но не принимает соседние версии с совпадающим текстовым префиксом.
fn has_exact_loader_coordinate(name: &str, prefix: &str) -> bool {
    let coordinate = name.split('@').next().unwrap_or(name);
    coordinate
        .strip_prefix(prefix)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(':'))
}

/// Совпадает ли версия загрузчика в `arguments.game` профиля (`--fml.*`).
fn has_fml_version(paths: &Paths, id: &str, loader: Loader, mc: &str, lv: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(version_json_path(paths, id)) else { return false };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) else { return false };
    let Some(args) = json["arguments"]["game"].as_array() else { return false };
    let value = |key: &str| args.windows(2).find(|w| w[0].as_str() == Some(key)).and_then(|w| w[1].as_str());
    let group = value("--fml.forgeGroup");
    // Ранние NeoForge 47.1.x не пишут forgeGroup — отличаем их по библиотекам net.neoforged.
    let neo = group == Some("net.neoforged")
        || json["libraries"].as_array().is_some_and(|libs| {
            libs.iter().any(|l| l["name"].as_str().is_some_and(|n| n.starts_with("net.neoforged")))
        });
    match loader {
        Loader::Forge => !neo && value("--fml.forgeVersion") == Some(lv),
        Loader::NeoForge if is_neoforge_legacy_line(mc) => neo && value("--fml.forgeVersion") == Some(lv),
        Loader::NeoForge => value("--fml.neoForgeVersion") == Some(lv),
        _ => false,
    }
}

/// Ищет установленный профиль загрузчика среди `versions/`.
/// Наличие профиля и наличие JAR-библиотеки — разные этапы: если JAR отсутствует или повреждён,
/// его докачает mojang::install::prepare. Повторно запускать установщик Forge из-за кэша нельзя.
pub fn find_existing(paths: &Paths, loader: Loader, mc: &str, lv: &str) -> Option<String> {
    // NeoForge 1.20.1 used the artifact name "forge" and some installer
    // releases did not include "neoforge" in the generated profile id.
    let library_prefix = match loader {
        Loader::Forge => format!("net.minecraftforge:forge:{mc}-{lv}"),
        Loader::NeoForge if is_neoforge_legacy_line(mc) => format!("net.neoforged:forge:{mc}-{lv}"),
        Loader::NeoForge => format!("net.neoforged:neoforge:{lv}"),
        _ => return None,
    };
    for e in std::fs::read_dir(paths.versions_dir()).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let low = name.to_lowercase();
        if loader == Loader::Forge && (!low.contains("forge") || low.contains("neoforge")) {
            continue;
        }
        if let Ok(j) = read_version_json(paths, &name) {
            let parent_matches = j.inherits_from.as_deref().is_some_and(|parent| {
                parent == mc || (loader == Loader::NeoForge && parent.starts_with(&format!("{mc}.")))
            });
            let has_loader_library = j.libraries
                .iter()
                .any(|lib| {
                    has_exact_loader_coordinate(&lib.name, &library_prefix)
                        // Forge 1.6 и старше публиковался как net.minecraftforge:minecraftforge
                        || (loader == Loader::Forge
                            && has_exact_loader_coordinate(&lib.name, &format!("net.minecraftforge:minecraftforge:{lv}")))
                });
            // Многие современные профили не содержат библиотеку forge/neoforge в libraries:
            // версия загрузчика передаётся игре аргументами FML.
            if j.id == name && parent_matches && (has_loader_library || has_fml_version(paths, &name, loader, mc, lv)) {
                return Some(name);
            }
        }
    }
    None
}

/// Библиотеки, перечисленные в установщике Forge/NeoForge (1.13+). Качаем их сами — в несколько потоков и с
/// зеркалами: установщик увидит готовые файлы с верной суммой и не будет тянуть их по одному с одного сервера.
pub(crate) fn installer_libraries(installer: &Path, libs_dir: &Path) -> Vec<DownloadJob> {
    let mut jobs = Vec::new();
    let Ok(f) = std::fs::File::open(installer) else { return jobs };
    let Ok(mut zip) = zip::ZipArchive::new(std::io::BufReader::new(f)) else { return jobs };
    let mut seen = std::collections::HashSet::new();
    for name in ["install_profile.json", "version.json"] {
        let mut text = String::new();
        if !zip.by_name(name).is_ok_and(|mut e| e.read_to_string(&mut text).is_ok()) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) else { continue };
        for lib in v["libraries"].as_array().into_iter().flatten() {
            let a = &lib["downloads"]["artifact"];
            let (Some(path), Some(url), Some(sha1)) = (a["path"].as_str(), a["url"].as_str(), a["sha1"].as_str()) else { continue };
            // пустая ссылка — файл лежит внутри самого установщика
            if !url.starts_with("https://") {
                continue;
            }
            let Some(rel) = crate::modpack::safe_rel(path) else { continue };
            let dest = libs_dir.join(&rel);
            if !seen.insert(rel) {
                continue;
            }
            let cached_ok = dest.is_file()
                && a["size"].as_u64().map(|size| {
                    std::fs::metadata(&dest).is_ok_and(|metadata| metadata.len() == size)
                }).unwrap_or(true)
                && http::file_sha1(&dest).is_ok_and(|got| got.eq_ignore_ascii_case(sha1));
            if cached_ok {
                continue;
            }
            if dest.exists() {
                let _ = std::fs::remove_file(&dest);
            }
            jobs.push(DownloadJob {
                urls: vec![url.to_string()],
                dest,
                sha1: Some(sha1.to_string()),
                size: a["size"].as_u64().unwrap_or(0),
                curseforge_key: None,
            });
        }
    }
    jobs
}

/// Проверяет JAR по ZIP-структуре и читает манифест, чтобы не принять обрезанный архив.
pub fn is_valid_jar(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    let Ok(mut zip) = zip::ZipArchive::new(std::io::BufReader::new(file)) else { return false };
    for index in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(index) else { return false };
        if !entry.is_dir() {
            return std::io::copy(&mut entry, &mut std::io::sink()).is_ok();
        }
    }
    false
}

/// Качает JAR с проверкой SHA-1 (если Maven его предоставляет) и проверкой структуры архива.
/// Невалидный старый кэш удаляется до повторной загрузки.
pub async fn download_valid_jar(
    c: &reqwest::Client,
    url: &str,
    dest: &Path,
    sha1: Option<&str>,
    progress: Option<&SharedProgress>,
) -> Result<()> {
    if dest.exists() {
        let checksum_ok = sha1.map(|expected| {
            http::file_sha1(dest).is_ok_and(|got| got.eq_ignore_ascii_case(expected))
        }).unwrap_or(true);
        if is_valid_jar(dest) && checksum_ok {
            return Ok(());
        }
        std::fs::remove_file(dest)?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    http::download_file(c, url, dest, sha1, progress).await?;
    if !is_valid_jar(dest) {
        let _ = std::fs::remove_file(dest);
        bail!("загруженный файл не является корректным JAR: {url}");
    }
    if let Some(expected) = sha1 {
        let got = http::file_sha1(dest)?;
        if !got.eq_ignore_ascii_case(expected) {
            let _ = std::fs::remove_file(dest);
            bail!("SHA-1 установщика не совпал: ожидалось {expected}, получено {got}");
        }
    }
    Ok(())
}

fn parse_sha1(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find(|token| token.len() == 40)
        .map(str::to_ascii_lowercase)
}

/// Проверяет, что JAR содержит узнаваемый корректный JSON-файл установщика.
fn validate_installer_profile(installer: &Path) -> Result<()> {
    let file = std::fs::File::open(installer)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .context("установщик не является корректным ZIP/JAR-архивом")?;
    let mut valid = false;
    for name in ["install_profile.json", "version.json"] {
        let Ok(mut entry) = zip.by_name(name) else { continue };
        let mut bytes = Vec::new();
        (&mut entry).take(MAX_INSTALLER_JSON_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_INSTALLER_JSON_BYTES {
            bail!("файл {name} внутри установщика слишком большой");
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("{name} внутри установщика повреждён"))?;
        let recognized = if name == "install_profile.json" {
            value.get("install").is_some()
                || value.get("versionInfo").is_some()
                || value.get("libraries").is_some()
        } else {
            value.get("id").and_then(|v| v.as_str()).is_some()
                && value.get("libraries").and_then(|v| v.as_array()).is_some()
        };
        valid |= recognized;
    }
    if !valid {
        bail!("в установщике отсутствуют поддерживаемые install_profile.json/version.json");
    }
    Ok(())
}

/// Загружает и проверяет установщик по Maven coordinates. SHA-1 берётся из стандартного sidecar-файла.
pub async fn download_installer(
    c: &reqwest::Client,
    cache_dir: &Path,
    loader: Loader,
    mc: &str,
    lv: &str,
    progress: Option<&SharedProgress>,
) -> Result<PathBuf> {
    let (url, filename) = installer_url(loader, mc, lv);
    let dest = cache_dir.join(filename);
    let sha1 = http::get_text(c, &format!("{url}.sha1"))
        .await
        .ok()
        .and_then(|body| parse_sha1(&body));

    // Проверяем не только ZIP/JAR-манифест, но и содержимое установочного профиля
    // до того, как доверять уже существующему файлу из кэша.
    if dest.exists() {
        let checksum_ok = sha1.as_deref().map(|expected| {
            http::file_sha1(&dest).is_ok_and(|got| got.eq_ignore_ascii_case(expected))
        }).unwrap_or(true);
        if !is_valid_jar(&dest) || !checksum_ok || validate_installer_profile(&dest).is_err() {
            std::fs::remove_file(&dest)?;
        } else {
            return Ok(dest);
        }
    }

    download_valid_jar(c, &url, &dest, sha1.as_deref(), progress).await?;
    if let Err(error) = validate_installer_profile(&dest) {
        let _ = std::fs::remove_file(&dest);
        return Err(error.context("структура установщика не распознана"));
    }
    Ok(dest)
}

/// Заранее скачивает библиотеки установщика. Чего не вышло — установщик попробует сам.
pub(crate) async fn prefetch_libraries(
    c: &reqwest::Client,
    installer: &Path,
    libs_dir: &Path,
    loader: Loader,
    concurrency: usize,
    progress: &SharedProgress,
) {
    let jobs = installer_libraries(installer, libs_dir);
    if !jobs.is_empty() {
        progress.set_label(&crate::tf!("Скачивание библиотек {}", loader.label()));
        let failed = http::download_all_soft(c, jobs, concurrency.max(1), progress).await;
        if !failed.is_empty() {
            progress.set_label(&crate::tf!(
                "Не удалось предварительно скачать {} библиотек {} — установщик попробует загрузить их сам",
                failed.len(),
                loader.label()
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn install(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    java: &Path,
    loader: Loader,
    mc: &str,
    lv: &str,
    progress: &SharedProgress,
    download_concurrency: usize,
) -> Result<String> {
    if let Some(id) = find_existing(paths, loader, mc, lv) {
        return Ok(id);
    }
    progress.set_label(&crate::tf!("Загрузка установщика {}", loader.label()));
    let installer = download_installer(c, &paths.cache_dir(), loader, mc, lv, Some(progress)).await?;

    if loader == Loader::Forge && is_legacy(mc) && has_legacy_version_info(&installer)? {
        let (p, i) = (paths.clone(), installer.clone());
        let mc_owned = mc.to_string();
        let id = tokio::task::spawn_blocking(move || install_legacy(&p, &i, &mc_owned)).await??;
        if find_existing(paths, loader, mc, lv).as_deref() == Some(id.as_str()) {
            return Ok(id);
        }
        bail!("старый установщик Forge завершился, но его профиль или библиотека не прошли проверку");
    }

    progress.set_label(&crate::i18n::tr("Подготовка Minecraft для установщика"));
    install::ensure_vanilla_jar(paths, c, manifest, mc).await?;
    let profiles = paths.root.join("launcher_profiles.json");
    if !profiles.exists() {
        std::fs::write(&profiles, r#"{"profiles":{},"settings":{},"version":3}"#)?;
    }
    prefetch_libraries(c, &installer, &paths.libraries_dir(), loader, download_concurrency, progress).await;
    progress.set_label(&crate::tf!("Установка {} (может занять несколько минут)", loader.label()));
    let mut cmd = tokio::process::Command::new(java);
    cmd.arg("-jar")
        .arg(&installer)
        .arg("--installClient")
        .arg(&paths.root)
        .current_dir(&paths.root)
        .stdin(std::process::Stdio::null());
    hide_window(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(900), cmd.output())
        .await
        .map_err(|_| anyhow!("{}", crate::tf!("установщик {} завис (15 минут)", loader.label())))?
        .with_context(|| crate::tf!("не удалось запустить Java: {}", java.display()))?;
    if !out.status.success() {
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let tail: Vec<&str> = text.lines().rev().take(15).collect();
        bail!(
            "{}",
            crate::tf!(
                "установщик {} завершился с ошибкой (код {}):\n{}",
                loader.label(),
                format!("{:?}", out.status.code()),
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            )
        );
    }
    if let Some(id) = find_existing(paths, loader, mc, lv) {
        return Ok(id);
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let tail: Vec<&str> = text.lines().rev().take(15).collect();
    bail!(
        "{}",
        crate::tf!(
            "установщик {} завершился без корректного профиля и библиотеки (код {}):\n{}",
            loader.label(),
            format!("{:?}", out.status.code()),
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        )
    )
}

/// Проверяет фактическую структуру установщика. Встречаются архивы старых версий,
/// в которых вместо V1-блока versionInfo лежит отдельный version.json.
/// Их нельзя разбирать через install_legacy — следует передать установку самому Forge installer.
fn has_legacy_version_info(installer: &Path) -> Result<bool> {
    let f = std::fs::File::open(installer)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    let mut entry = match zip.by_name("install_profile.json") {
        Ok(entry) => entry,
        Err(_) => return Ok(false),
    };
    let mut text = String::new();
    (&mut entry).take(MAX_INSTALLER_JSON_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_INSTALLER_JSON_BYTES {
        return Ok(false);
    }
    let profile: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    let install = &profile["install"];
    Ok(profile["versionInfo"].as_object().is_some()
        && profile["versionInfo"]["id"].as_str().is_some()
        && install["path"].as_str().is_some()
        && install["filePath"].as_str().is_some())
}

/// Старый Forge (1.7.10 … 1.12.2): достаём versionInfo и universal-jar прямо из установщика.
fn install_legacy(paths: &Paths, installer: &Path, mc: &str) -> Result<String> {
    let f = std::fs::File::open(installer)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    let profile: serde_json::Value = {
        let mut e = zip.by_name("install_profile.json").context(crate::i18n::tr("в установщике нет install_profile.json"))?;
        let mut s = String::new();
        e.read_to_string(&mut s)?;
        serde_json::from_str(s.trim_start_matches('\u{feff}'))?
    };
    let mut info = profile
        .get("versionInfo")
        .cloned()
        .ok_or_else(|| anyhow!("{}", crate::i18n::tr("install_profile.json без versionInfo (формат установщика не поддерживается)")))?;
    let id = info["id"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("в versionInfo нет id")))?.to_string();
    let install = profile.get("install").ok_or_else(|| anyhow!("{}", crate::i18n::tr("в install_profile.json нет блока install")))?;
    let lib_name = install["path"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("install.path отсутствует")))?;
    let file_path = install["filePath"].as_str().ok_or_else(|| anyhow!("{}", crate::i18n::tr("install.filePath отсутствует")))?;

    let dest: PathBuf = paths
        .libraries_dir()
        .join(maven_path(lib_name).ok_or_else(|| anyhow!("{}", crate::tf!("некорректные координаты {}", lib_name)))?);
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    {
        let mut e = zip.by_name(file_path).with_context(|| crate::tf!("в установщике нет {}", file_path))?;
        let mut o = std::fs::File::create(&dest)?;
        std::io::copy(&mut e, &mut o)?;
    }
    if info.get("inheritsFrom").is_none() {
        info["inheritsFrom"] = serde_json::Value::String(mc.to_string());
    }
    let jp = version_json_path(paths, &id);
    if let Some(p) = jp.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(&jp, serde_json::to_string_pretty(&info)?)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;


    fn write_test_jar(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        archive.start_file("META-INF/MANIFEST.MF", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"Manifest-Version: 1.0\n").unwrap();
        archive.finish().unwrap();
    }

    #[test]
    fn jar_validation_requires_a_readable_zip_entry() {
        let dir = std::env::temp_dir().join(format!("ferrum-jar-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.jar");
        std::fs::write(&bad, b"not a jar").unwrap();
        assert!(!is_valid_jar(&bad));

        let good = dir.join("good.jar");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&good).unwrap());
        archive.start_file("META-INF/MANIFEST.MF", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"Manifest-Version: 1.0\n").unwrap();
        archive.finish().unwrap();
        assert!(is_valid_jar(&good));
        let without_manifest = dir.join("without-manifest.jar");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&without_manifest).unwrap());
        archive.start_file("example/Loader.class", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"bytecode").unwrap();
        archive.finish().unwrap();
        assert!(is_valid_jar(&without_manifest));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_and_filters() {
        let xml = "<versions><version>1.20.1-47.2.0</version><version>1.20.1-47.3.0</version><version>1.19.2-43.2.0</version></versions>";
        let all = parse_metadata_versions(xml);
        assert_eq!(filter_versions(Loader::Forge, "1.20.1", all), vec!["47.3.0", "47.2.0"]);
        let neo = vec!["21.0.5".to_string(), "21.1.10".to_string(), "21.1.172".to_string(), "20.4.9".to_string()];
        assert_eq!(filter_versions(Loader::NeoForge, "1.21.1", neo), vec!["21.1.172", "21.1.10"]);
        assert_eq!(neoforge_prefix("1.21"), "21.0.");
        assert_eq!(neoforge_prefix("26.1"), "26.1.0.");
        assert_eq!(neoforge_prefix("26.1.2"), "26.1.2.");

        let neo26 = vec![
            "26.3.0.90".to_string(),
            "26.3.0.102".to_string(),
            "26.3.0.100-beta".to_string(),
            "26.3.0.99".to_string(),
        ];
        assert_eq!(
            filter_versions(Loader::NeoForge, "26.3", neo26),
            vec!["26.3.0.102", "26.3.0.99", "26.3.0.90", "26.3.0.100-beta"]
        );
        let legacy_neo = vec!["1.20.1-47.1.54".to_string(), "1.20.1-47.1.106".to_string()];
        assert_eq!(filter_versions(Loader::NeoForge, "1.20.1", legacy_neo), vec!["47.1.106", "47.1.54"]);
        assert_eq!(
            installer_url(Loader::NeoForge, "1.20.1", "47.1.106").0,
            "https://maven.neoforged.net/releases/net/neoforged/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar"
        );
        assert_eq!(parse_sha1(&"0".repeat(40)).unwrap(), "0".repeat(40));
        let current_forge = vec![
            "26.4.1-68.0.0".to_string(),
            "26.4.1-68.0.2".to_string(),
            "26.4.0-67.0.5".to_string(),
        ];
        assert_eq!(
            filter_versions(Loader::Forge, "26.4.1", current_forge),
            vec!["68.0.2", "68.0.0"]
        );

        let old_forge = vec![
            "1.7.10-10.13.4.1558-1.7.10".to_string(),
            "1.7.10-10.13.4.1614-1.7.10".to_string(),
            "1.6.4-9.11.1.965-1.6.4".to_string(),
        ];
        assert_eq!(
            filter_versions(Loader::Forge, "1.7.10", old_forge),
            vec!["10.13.4.1614-1.7.10", "10.13.4.1558-1.7.10"]
        );
        assert_eq!(
            installer_url(Loader::Forge, "1.7.10", "10.13.4.1614-1.7.10").0,
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.7.10-10.13.4.1614-1.7.10/forge-1.7.10-10.13.4.1614-1.7.10-installer.jar"
        );
    }

    #[test]
    fn installer_libraries_are_listed_once_and_stay_inside_the_folder() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-installer-libs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("libs/have")).unwrap();
        std::fs::write(dir.join("libs/have/x.jar"), b"abc").unwrap();
        std::fs::create_dir_all(dir.join("libs/stale")).unwrap();
        std::fs::write(dir.join("libs/stale/stale.jar"), b"bad").unwrap();
        let installer = dir.join("installer.jar");
        {
            let sha = "a9993e364706816aba3e25717850c26c9cd0d89d";
            let lib = |path: &str, url: &str| format!(r#"{{"name":"n","downloads":{{"artifact":{{"path":"{path}","url":"{url}","sha1":"{sha}","size":3}}}}}}"#);
            let mut z = zip::ZipWriter::new(std::fs::File::create(&installer).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("install_profile.json", opts).unwrap();
            let a = [lib("a/a.jar", "https://maven.example/a.jar"), lib("embedded.jar", ""), lib("../evil.jar", "https://maven.example/e"), lib("have/x.jar", "https://maven.example/x"), lib("stale/stale.jar", "https://maven.example/stale.jar")];
            z.write_all(format!(r#"{{"libraries":[{}]}}"#, a.join(",")).as_bytes()).unwrap();
            z.start_file("version.json", opts).unwrap();
            let b = [lib("a/a.jar", "https://maven.example/a.jar"), lib("b/b.jar", "https://maven.example/b.jar")];
            z.write_all(format!(r#"{{"libraries":[{}]}}"#, b.join(",")).as_bytes()).unwrap();
            z.finish().unwrap();
        }
        let jobs = installer_libraries(&installer, &dir.join("libs"));
        let mut names: Vec<_> = jobs.iter().map(|j| j.dest.strip_prefix(dir.join("libs")).unwrap().to_string_lossy().replace('\\', "/")).collect();
        names.sort();
        assert_eq!(names, ["a/a.jar", "b/b.jar", "stale/stale.jar"]);
        assert_eq!(jobs[0].size, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_forge_profile_is_found_before_its_library_cache_is_complete() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-forge-profile-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::at(dir.join("data"));
        let id = "1.20.1-forge-47.4.0";
        let version_dir = paths.versions_dir().join(id);
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(
            version_dir.join(format!("{id}.json")),
            r#"{"id":"1.20.1-forge-47.4.0","inheritsFrom":"1.20.1","mainClass":"cpw.mods.modlauncher.Launcher","libraries":[{"name":"net.minecraftforge:forge:1.20.1-47.4.0"}]}"#,
        ).unwrap();

        // Installer-created profile is enough to identify the installed loader.
        // The missing library must be repaired by the normal dependency resolver,
        // not by running the Forge installer a second time.
        assert!(!paths.libraries_dir().join(maven_path("net.minecraftforge:forge:1.20.1-47.4.0").unwrap()).exists());
        assert_eq!(
            find_existing(&paths, Loader::Forge, "1.20.1", "47.4.0").as_deref(),
            Some(id)
        );
        assert!(!has_exact_loader_coordinate("net.minecraftforge:forge:1.20.1-47.4.01", "net.minecraftforge:forge:1.20.1-47.4.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn neoforge_accepts_patch_level_parent_for_short_minecraft_line() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-neoforge-parent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::at(dir.join("data"));
        let version_dir = paths.versions_dir().join("26.4.1.7-neoforge");
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(
            version_dir.join("26.4.1.7-neoforge.json"),
            r#"{"id":"26.4.1.7-neoforge","inheritsFrom":"26.4.1","mainClass":"net.neoforged.fml.loading.targets.CommonLaunchHandler","libraries":[{"name":"net.neoforged:neoforge:26.4.1.7"}]}"#,
        ).unwrap();
        write_test_jar(
            &paths.libraries_dir().join(maven_path("net.neoforged:neoforge:26.4.1.7").unwrap()),
        );

        assert_eq!(
            find_existing(&paths, Loader::NeoForge, "26.4", "26.4.1.7").as_deref(),
            Some("26.4.1.7-neoforge")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn neoforge_legacy_profile_is_detected_by_its_maven_coordinate() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-neoforge-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::at(dir.join("data"));
        let id = "1.20.1-47.1.106";
        let version_dir = paths.versions_dir().join(id);
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(
            version_dir.join(format!("{id}.json")),
            r#"{"id":"1.20.1-47.1.106","inheritsFrom":"1.20.1","mainClass":"net.neoforged.fml.loading.targets.CommonLaunchHandler","libraries":[{"name":"net.neoforged:forge:1.20.1-47.1.106"}]}"#,
        ).unwrap();
        write_test_jar(
            &paths.libraries_dir().join(maven_path("net.neoforged:forge:1.20.1-47.1.106").unwrap()),
        );

        assert_eq!(
            find_existing(&paths, Loader::NeoForge, "1.20.1", "47.1.106").as_deref(),
            Some(id)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_without_loader_library_are_found_by_fml_arguments() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-fml-args-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::at(dir.join("data"));
        let add = |id: &str, mc: &str, args: &str| {
            let d = paths.versions_dir().join(id);
            std::fs::create_dir_all(&d).unwrap();
            let json = format!(r#"{{"id":"{id}","inheritsFrom":"{mc}","arguments":{{"game":[{args}]}},"libraries":[]}}"#);
            std::fs::write(d.join(format!("{id}.json")), json).unwrap();
        };
        add("1.20.1-forge-47.2.0", "1.20.1", r#""--fml.forgeVersion","47.2.0","--fml.forgeGroup","net.minecraftforge""#);
        add("neoforge-21.1.172", "1.21.1", r#""--fml.neoForgeVersion","21.1.172""#);
        add("1.20.1-forge-47.1.106", "1.20.1", r#""--fml.forgeVersion","47.1.106","--fml.forgeGroup","net.neoforged""#);

        let find = |l, mc, lv| find_existing(&paths, l, mc, lv);
        // Ранний NeoForge без forgeGroup и Forge 1.6 с артефактом minecraftforge
        let raw = |id: &str, json: &str| {
            let d = paths.versions_dir().join(id);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{id}.json")), json).unwrap();
        };
        raw("1.20.1-forge-47.1.25", r#"{"id":"1.20.1-forge-47.1.25","inheritsFrom":"1.20.1","arguments":{"game":["--fml.forgeVersion","47.1.25"]},"libraries":[{"name":"net.neoforged.fancymodloader:loader:47.1.40"}]}"#);
        raw("1.6.2-Forge9.10.1.854", r#"{"id":"1.6.2-Forge9.10.1.854","inheritsFrom":"1.6.2","libraries":[{"name":"net.minecraftforge:minecraftforge:9.10.1.854"}]}"#);
        assert_eq!(find(Loader::NeoForge, "1.20.1", "47.1.25").as_deref(), Some("1.20.1-forge-47.1.25"));
        assert_eq!(find(Loader::Forge, "1.20.1", "47.1.25"), None);
        assert_eq!(find(Loader::Forge, "1.6.2", "9.10.1.854").as_deref(), Some("1.6.2-Forge9.10.1.854"));
        assert_eq!(find(Loader::Forge, "1.20.1", "47.2.0").as_deref(), Some("1.20.1-forge-47.2.0"));
        assert_eq!(find(Loader::NeoForge, "1.21.1", "21.1.172").as_deref(), Some("neoforge-21.1.172"));
        assert_eq!(find(Loader::NeoForge, "1.20.1", "47.1.106").as_deref(), Some("1.20.1-forge-47.1.106"));
        assert_eq!(find(Loader::Forge, "1.20.1", "47.1.106"), None);
        assert_eq!(find(Loader::Forge, "1.20.1", "47.2.1"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_detection() {
        assert!(is_legacy("1.7.10"));
        assert!(is_legacy("1.12.2"));
        assert!(!is_legacy("1.16.5"));
        assert!(!is_legacy("1.20.1"));
    }

    #[test]
    fn installer_format_detection_distinguishes_legacy_and_version_json_profiles() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-installer-format-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let legacy = dir.join("legacy-installer.jar");
        {
            let f = std::fs::File::create(&legacy).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("install_profile.json", opts).unwrap();
            z.write_all(br#"{"install":{"path":"net.minecraftforge:forge:test","filePath":"forge.jar"},"versionInfo":{"id":"legacy"}} "#).unwrap();
            z.finish().unwrap();
        }
        assert!(has_legacy_version_info(&legacy).unwrap());

        let modern = dir.join("modern-installer.jar");
        {
            let f = std::fs::File::create(&modern).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("install_profile.json", opts).unwrap();
            z.write_all(br#"{"install":{"minecraft":"1.7.10"},"libraries":[]}"#).unwrap();
            z.start_file("version.json", opts).unwrap();
            z.write_all(br#"{"id":"1.7.10-Forge-modern","libraries":[]}"#).unwrap();
            z.finish().unwrap();
        }
        assert!(!has_legacy_version_info(&modern).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_install_from_fake_installer() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let installer = dir.join("forge-installer.jar");
        let embedded_jar = dir.join("embedded-universal.jar");
        write_test_jar(&embedded_jar);
        let embedded_jar_bytes = std::fs::read(&embedded_jar).unwrap();
        {
            let f = std::fs::File::create(&installer).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("install_profile.json", opts).unwrap();
            z.write_all(br#"{"install":{"path":"net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10","filePath":"forge-1.7.10-10.13.4.1614-1.7.10-universal.jar","minecraft":"1.7.10"},
                "versionInfo":{"id":"1.7.10-Forge10.13.4.1614-1.7.10","mainClass":"net.minecraft.launchwrapper.Launch","libraries":[{"name":"net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10"}]}}"#).unwrap();
            z.start_file("forge-1.7.10-10.13.4.1614-1.7.10-universal.jar", opts).unwrap();
            z.write_all(&embedded_jar_bytes).unwrap();
            z.finish().unwrap();
        }
        let paths = Paths::at(dir.join("data"));
        let id = install_legacy(&paths, &installer, "1.7.10").unwrap();
        assert_eq!(id, "1.7.10-Forge10.13.4.1614-1.7.10");
        let j = read_version_json(&paths, &id).unwrap();
        assert_eq!(j.inherits_from.as_deref(), Some("1.7.10"));
        assert!(paths
            .libraries_dir()
            .join("net/minecraftforge/forge/1.7.10-10.13.4.1614-1.7.10/forge-1.7.10-10.13.4.1614-1.7.10.jar")
            .exists());
        assert_eq!(find_existing(&paths, Loader::Forge, "1.7.10", "10.13.4.1614-1.7.10").as_deref(), Some(id.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
