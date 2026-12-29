use super::Loader;
use crate::http;
use crate::mojang::install::version_json_path;
use crate::paths::Paths;
use anyhow::{anyhow, bail, Result};
use serde_json::Value;

fn base(loader: Loader) -> &'static str {
    match loader {
        Loader::Quilt => "https://meta.quiltmc.org/v3",
        _ => "https://meta.fabricmc.net/v2",
    }
}

#[derive(serde::Deserialize)]
struct Entry {
    loader: Info,
}
#[derive(serde::Deserialize)]
struct Info {
    version: String,
}

pub async fn list_versions(c: &reqwest::Client, loader: Loader, mc: &str) -> Result<Vec<String>> {
    let url = format!("{}/versions/loader/{mc}", base(loader));
    let v: Vec<Entry> = http::get_json(c, &url).await?;
    // Fabric и Quilt уже возвращают версии в порядке от новых к старым.
    Ok(v.into_iter().map(|e| e.loader.version).collect())
}

pub fn expected_id(loader: Loader, mc: &str, lv: &str) -> String {
    let prefix = if loader == Loader::Quilt { "quilt-loader" } else { "fabric-loader" };
    format!("{prefix}-{lv}-{mc}")
}

fn expected_library(loader: Loader, lv: &str) -> String {
    let coordinate = if loader == Loader::Quilt {
        "org.quiltmc:quilt-loader"
    } else {
        "net.fabricmc:fabric-loader"
    };
    format!("{coordinate}:{lv}")
}

/// Профиль считается установленным только если это корректный JSON именно нужной версии,
/// он наследует выбранную версию Minecraft и содержит сам загрузчик в libraries.
fn validate_profile(text: &str, loader: Loader, mc: &str, lv: &str) -> Result<String> {
    let profile: Value = serde_json::from_str(text)
        .map_err(|e| anyhow!("профиль {} повреждён: {e}", loader.label()))?;
    let expected = expected_id(loader, mc, lv);
    let id = profile["id"]
        .as_str()
        .ok_or_else(|| anyhow!("в профиле {} отсутствует id", loader.label()))?;
    if id != expected {
        bail!("профиль {} имеет неожиданный id: {id}, ожидался {expected}", loader.label());
    }
    let parent = profile["inheritsFrom"].as_str().unwrap_or_default();
    if parent != mc {
        bail!("профиль {} наследует Minecraft {parent}, ожидался {mc}", loader.label());
    }
    let library = expected_library(loader, lv);
    let has_loader = profile["libraries"]
        .as_array()
        .is_some_and(|libs| libs.iter().any(|lib| lib["name"].as_str() == Some(library.as_str())));
    if !has_loader {
        bail!("в профиле {} отсутствует библиотека {library}", loader.label());
    }
    Ok(id.to_string())
}

pub fn find_existing(paths: &Paths, loader: Loader, mc: &str, lv: &str) -> Option<String> {
    if !matches!(loader, Loader::Fabric | Loader::Quilt) {
        return None;
    }
    let id = expected_id(loader, mc, lv);
    let text = std::fs::read_to_string(version_json_path(paths, &id)).ok()?;
    validate_profile(&text, loader, mc, lv).ok()
}

/// Fabric/Quilt отдают готовый профиль версии (с inheritsFrom) — достаточно сохранить его.
pub async fn install(paths: &Paths, c: &reqwest::Client, loader: Loader, mc: &str, lv: &str) -> Result<String> {
    let known = expected_id(loader, mc, lv);
    if let Some(id) = find_existing(paths, loader, mc, lv) {
        return Ok(id);
    }

    let dest = version_json_path(paths, &known);
    if dest.exists() {
        // Не принимаем повреждённый или чужой JSON за установленный загрузчик.
        std::fs::remove_file(&dest)?;
    }

    let url = format!("{}/versions/loader/{mc}/{lv}/profile/json", base(loader));
    let text = http::get_text(c, &url).await?;
    let id = validate_profile(&text, loader, mc, lv)?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }

    // Запись через временный файл не оставляет частичный JSON при остановке лаунчера.
    let tmp = dest.with_extension("json.tmp");
    if let Err(error) = std::fs::write(&tmp, &text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(expected_id(Loader::Fabric, "1.20.1", "0.15.11"), "fabric-loader-0.15.11-1.20.1");
        assert_eq!(expected_id(Loader::Quilt, "1.20.1", "0.26.0"), "quilt-loader-0.26.0-1.20.1");
    }

    #[test]
    fn profile_validation_checks_parent_and_loader_library() {
        let fabric = r#"{"id":"fabric-loader-0.16.0-1.20.1","inheritsFrom":"1.20.1","libraries":[{"name":"net.fabricmc:fabric-loader:0.16.0"}]}"#;
        assert_eq!(validate_profile(fabric, Loader::Fabric, "1.20.1", "0.16.0").unwrap(), "fabric-loader-0.16.0-1.20.1");
        assert!(validate_profile(fabric, Loader::Fabric, "1.19.2", "0.16.0").is_err());
        assert!(validate_profile(fabric, Loader::Fabric, "1.20.1", "0.16.1").is_err());

        let quilt = r#"{"id":"quilt-loader-0.26.0-1.20.1","inheritsFrom":"1.20.1","libraries":[{"name":"org.quiltmc:quilt-loader:0.26.0"}]}"#;
        assert!(validate_profile(quilt, Loader::Quilt, "1.20.1", "0.26.0").is_ok());
    }
}
