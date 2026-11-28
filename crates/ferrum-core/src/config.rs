use crate::paths::Paths;
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Глобальные настройки лаунчера (`config.json`).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub username: String,
    pub default_memory_mb: u32,
    pub default_jvm_args: String,
    /// Пусто = подобрать Java автоматически (или скачать).
    pub java_path: String,
    pub curseforge_api_key: String,
    pub check_updates: bool,
    /// Репозиторий для автообновления в формате `owner/repo`.
    pub github_repo: String,
    pub download_concurrency: usize,
    pub show_snapshots: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            username: "Player".into(),
            default_memory_mb: 4096,
            default_jvm_args: "-XX:+UseG1GC -XX:MaxGCPauseMillis=200".into(),
            java_path: String::new(),
            curseforge_api_key: option_env!("FERRUM_CURSEFORGE_KEY").unwrap_or("").into(),
            check_updates: true,
            github_repo: option_env!("FERRUM_GITHUB_REPO")
                .unwrap_or("YOUR_NAME/ferrum-launcher")
                .into(),
            download_concurrency: 16,
            show_snapshots: false,
        }
    }
}

impl Config {
    pub fn load(paths: &Paths) -> Config {
        std::fs::read_to_string(paths.config_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.root)?;
        std::fs::write(paths.config_file(), serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
