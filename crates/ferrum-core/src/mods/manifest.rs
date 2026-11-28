use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Откуда установлен мод (для сторонних сторон, обновлений и классификации).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct InstalledRecord {
    pub source: String,
    pub project_id: String,
    pub file_id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub client_side: Option<String>,
    #[serde(default)]
    pub server_side: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ModsManifest {
    #[serde(default)]
    pub mods: HashMap<String, InstalledRecord>,
}

impl ModsManifest {
    pub fn load(path: &Path) -> ModsManifest {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
    pub fn has_project(&self, source: &str, project_id: &str) -> bool {
        self.mods.values().any(|r| r.source == source && r.project_id == project_id)
    }
}
