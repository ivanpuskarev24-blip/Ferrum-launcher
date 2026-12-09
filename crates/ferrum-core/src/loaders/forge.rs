use super::Loader;
use crate::http;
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

/// Версии `<version>…</version>` из maven-metadata.xml.
pub fn parse_metadata_versions(xml: &str) -> Vec<String> {
    let re = regex::Regex::new(r"<version>([^<]+)</version>").unwrap();
    re.captures_iter(xml).map(|c| c[1].to_string()).collect()
}

/// 1.21.1 → "21.1."; 1.21 → "21.0."; 1.20.4 → "20.4."
pub fn neoforge_prefix(mc: &str) -> String {
    let parts: Vec<&str> = mc.split('.').collect();
    if parts.first() == Some(&"1") && parts.len() >= 2 {
        let patch = parts.get(2).copied().unwrap_or("0");
        format!("{}.{}.", parts[1], patch)
    } else {
        format!("{mc}.")
    }
}

pub fn filter_versions(loader: Loader, mc: &str, all: Vec<String>) -> Vec<String> {
    let mut v: Vec<String> = match loader {
        Loader::Forge => {
            let p = format!("{mc}-");
            all.into_iter().filter_map(|x| x.strip_prefix(&p).map(|s| s.to_string())).collect()
        }
        _ => {
            let p = neoforge_prefix(mc);
            all.into_iter().filter(|x| x.starts_with(&p)).collect()
        }
    };
    v.reverse(); // в metadata — по возрастанию
    v
}

pub async fn list_versions(c: &reqwest::Client, loader: Loader, mc: &str) -> Result<Vec<String>> {
    let url = if loader == Loader::Forge { FORGE_META } else { NEO_META };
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
    } else {
        (
            format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{lv}/neoforge-{lv}-installer.jar"),
            format!("neoforge-{lv}-installer.jar"),
        )
    }
}

/// Ищет уже установленную версию загрузчика среди `versions/`.
pub fn find_existing(paths: &Paths, loader: Loader, mc: &str, lv: &str) -> Option<String> {
    let key = if loader == Loader::Forge { "forge" } else { "neoforge" };
    let lv_l = lv.to_lowercase();
    for e in std::fs::read_dir(paths.versions_dir()).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let low = name.to_lowercase();
        if !low.contains(key) || !low.contains(&lv_l) {
            continue;
        }
        if loader == Loader::Forge && low.contains("neoforge") {
            continue;
        }
        if !version_json_path(paths, &name).exists() {
            continue;
        }
        if let Ok(j) = read_version_json(paths, &name) {
            if j.inherits_from.as_deref() == Some(mc) {
                return Some(name);
            }
        }
    }
    None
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
) -> Result<String> {
    if let Some(id) = find_existing(paths, loader, mc, lv) {
        return Ok(id);
    }
    progress.set_label(&crate::tf!("Загрузка установщика {}", loader.label()));
    let (url, fname) = installer_url(loader, mc, lv);
    let installer = paths.cache_dir().join(fname);
    http::download_file(c, &url, &installer, None, Some(progress)).await?;

    if loader == Loader::Forge && is_legacy(mc) {
        let (p, i) = (paths.clone(), installer.clone());
        let mc = mc.to_string();
        return tokio::task::spawn_blocking(move || install_legacy(&p, &i, &mc)).await?;
    }

    progress.set_label(&crate::i18n::tr("Подготовка Minecraft для установщика"));
    install::ensure_vanilla_jar(paths, c, manifest, mc).await?;
    let profiles = paths.root.join("launcher_profiles.json");
    if !profiles.exists() {
        std::fs::write(&profiles, r#"{"profiles":{},"settings":{},"version":3}"#)?;
    }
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
    if let Some(id) = find_existing(paths, loader, mc, lv) {
        return Ok(id);
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let tail: Vec<&str> = text.lines().rev().take(15).collect();
    bail!(
        "{}",
        crate::tf!(
            "установщик {} завершился без результата (код {}):\n{}",
            loader.label(),
            format!("{:?}", out.status.code()),
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        )
    )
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

    #[test]
    fn metadata_and_filters() {
        let xml = "<versions><version>1.20.1-47.2.0</version><version>1.20.1-47.3.0</version><version>1.19.2-43.2.0</version></versions>";
        let all = parse_metadata_versions(xml);
        assert_eq!(filter_versions(Loader::Forge, "1.20.1", all), vec!["47.3.0", "47.2.0"]);
        let neo = vec!["21.0.5".to_string(), "21.1.10".to_string(), "21.1.172".to_string(), "20.4.9".to_string()];
        assert_eq!(filter_versions(Loader::NeoForge, "1.21.1", neo), vec!["21.1.172", "21.1.10"]);
        assert_eq!(neoforge_prefix("1.21"), "21.0.");
    }

    #[test]
    fn legacy_detection() {
        assert!(is_legacy("1.7.10"));
        assert!(is_legacy("1.12.2"));
        assert!(!is_legacy("1.16.5"));
        assert!(!is_legacy("1.20.1"));
    }

    #[test]
    fn legacy_install_from_fake_installer() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let installer = dir.join("forge-installer.jar");
        {
            let f = std::fs::File::create(&installer).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("install_profile.json", opts).unwrap();
            z.write_all(br#"{"install":{"path":"net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10","filePath":"forge-1.7.10-10.13.4.1614-1.7.10-universal.jar","minecraft":"1.7.10"},
                "versionInfo":{"id":"1.7.10-Forge10.13.4.1614-1.7.10","mainClass":"net.minecraft.launchwrapper.Launch","libraries":[{"name":"net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10"}]}}"#).unwrap();
            z.start_file("forge-1.7.10-10.13.4.1614-1.7.10-universal.jar", opts).unwrap();
            z.write_all(b"fake-jar").unwrap();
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
