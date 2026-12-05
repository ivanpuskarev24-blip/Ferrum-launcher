use crate::http;
use crate::paths::Paths;
use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VersionEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default, rename = "releaseTime")]
    pub release_time: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<VersionEntry>,
}

impl VersionManifest {
    pub fn find(&self, id: &str) -> Option<&VersionEntry> {
        self.versions.iter().find(|v| v.id == id)
    }
}

/// Сеть → кэш на диске; без сети берётся последний сохранённый манифест.
pub async fn load_manifest(paths: &Paths, c: &reqwest::Client) -> Result<VersionManifest> {
    let cache = paths.cache_dir().join("version_manifest_v2.json");
    match http::get_text(c, MANIFEST_URL).await {
        Ok(text) => {
            let m: VersionManifest = serde_json::from_str(&text)?;
            let _ = std::fs::create_dir_all(paths.cache_dir());
            let _ = std::fs::write(&cache, text);
            Ok(m)
        }
        Err(net_err) => {
            let text = std::fs::read_to_string(&cache).map_err(|_| net_err)?;
            Ok(serde_json::from_str(&text)?)
        }
    }
}
