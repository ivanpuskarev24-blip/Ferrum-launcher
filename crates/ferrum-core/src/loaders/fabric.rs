use super::Loader;
use crate::http;
use crate::mojang::install::version_json_path;
use crate::paths::Paths;
use anyhow::{anyhow, Result};
use serde::Deserialize;

fn base(loader: Loader) -> &'static str {
    match loader {
        Loader::Quilt => "https://meta.quiltmc.org/v3",
        _ => "https://meta.fabricmc.net/v2",
    }
}

#[derive(Deserialize)]
struct Entry {
    loader: Info,
}
#[derive(Deserialize)]
struct Info {
    version: String,
}

pub async fn list_versions(c: &reqwest::Client, loader: Loader, mc: &str) -> Result<Vec<String>> {
    let url = format!("{}/versions/loader/{mc}", base(loader));
    let v: Vec<Entry> = http::get_json(c, &url).await?;
    Ok(v.into_iter().map(|e| e.loader.version).collect())
}

pub fn expected_id(loader: Loader, mc: &str, lv: &str) -> String {
    let prefix = if loader == Loader::Quilt { "quilt-loader" } else { "fabric-loader" };
    format!("{prefix}-{lv}-{mc}")
}

/// Fabric/Quilt отдают готовый профиль версии (с inheritsFrom) — достаточно сохранить его.
pub async fn install(paths: &Paths, c: &reqwest::Client, loader: Loader, mc: &str, lv: &str) -> Result<String> {
    let known = expected_id(loader, mc, lv);
    if version_json_path(paths, &known).exists() {
        return Ok(known);
    }
    let url = format!("{}/versions/loader/{mc}/{lv}/profile/json", base(loader));
    let text = http::get_text(c, &url).await?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let id = v["id"]
        .as_str()
        .ok_or_else(|| anyhow!("{}", crate::tf!("в профиле {} нет поля id", loader.label())))?
        .to_string();
    let dest = version_json_path(paths, &id);
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&dest, text)?;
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
}
