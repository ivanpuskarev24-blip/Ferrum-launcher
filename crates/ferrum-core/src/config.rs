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
    /// Магазин: плитки (true) или список (false).
    pub store_tiles: bool,
    /// Сворачивать лаунчер на время игры и возвращать после её закрытия.
    pub minimize_on_game: bool,
    /// Делать резервную копию миров перед запуском игры/сервера (если миры менялись).
    pub auto_backup: bool,
    /// Перезапускать локальный сервер после падения (не чаще 3 раз за 10 минут).
    pub server_autorestart: bool,
    /// Сколько копий хранить для каждой сборки/сервера.
    pub backup_keep: u32,
    /// Язык интерфейса: "ru" или "en".
    pub language: String,
    /// Ключ Gemini API для перевода описаний проектов (бесплатный, aistudio.google.com).
    pub gemini_api_key: String,
    pub gemini_model: String,
    /// Прокси для всех загрузок: http://host:port, https://… или socks5://host:port (пусто = без прокси).
    pub proxy_url: String,
    /// Зеркало BMCLAPI для файлов Mojang/Forge/Fabric: "off", "fallback" (если основной сервер не отвечает) или "prefer" (сначала зеркало).
    pub mirror_mode: String,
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
            store_tiles: false,
            minimize_on_game: true,
            auto_backup: false,
            server_autorestart: false,
            backup_keep: 5,
            language: "ru".into(),
            gemini_api_key: String::new(),
            gemini_model: "gemini-2.5-flash".into(),
            proxy_url: String::new(),
            mirror_mode: "fallback".into(),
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
        crate::util::write_atomic(&paths.config_file(), serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }
}
