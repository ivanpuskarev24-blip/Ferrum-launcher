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
    /// Внешний вид окна лаунчера: dark / light.
    pub theme_mode: String,
    /// Пользовательский акцентный цвет в формате #RRGGBB.
    pub accent_color: String,
    /// Путь к пользовательскому фоновому изображению лаунчера.
    pub background_image: String,
    /// Однотонный фон окна в формате #RRGGBB; пусто — фон темы.
    pub background_color: String,
    /// Плотность интерфейса: comfortable / compact.
    pub ui_density: String,
    /// Последняя версия, для которой пользователь закрыл окно изменений.
    pub last_seen_release_notes: String,
    /// Ключ Gemini API для перевода описаний проектов (бесплатный, aistudio.google.com).
    pub gemini_api_key: String,
    pub gemini_model: String,
    /// Запасной ИИ с OpenAI-совместимым API (Cloud.ru и т. п.): включается, когда Gemini не отвечает.
    pub ai_url: String,
    pub ai_model: String,
    pub ai_key: String,
    /// Общие настройки игры (options.txt) для всех сборок.
    pub share_options: bool,
    /// Имя автора и токен GitHub для публикации авторских сборок (нужны только автору).
    pub packs_author: String,
    /// Открытый «для сети» мир и запущенный сервер виден друзьям из списка: они могут зайти в один клик.
    pub share_worlds: bool,
    pub packs_token: String,
    /// Прокси для всех загрузок: http://host:port, https://… или socks5://host:port (пусто = без прокси).
    pub proxy_url: String,
    /// Зеркало BMCLAPI для файлов Mojang/Forge/Fabric: "off", "fallback" (если основной сервер не отвечает) или "prefer" (сначала зеркало).
    pub mirror_mode: String,
    /// Версия формата настроек (для одноразовых миграций значений по умолчанию).
    #[serde(default = "rev_missing")]
    pub rev: u32,
}

/// Для старых файлов настроек без поля `rev` — 0 (а не значение по умолчанию), чтобы сработали миграции.
fn rev_missing() -> u32 {
    0
}

/// Модель Gemini по умолчанию. Старые gemini-2.0/2.5-flash закрыты для новых пользователей (ответ 404).
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

/// Репозиторий обновлений по умолчанию — работает и в локальных сборках без CI-переменных.
const DEFAULT_GITHUB_REPO: &str = "ivanpuskarev24-blip/Ferrum-launcher";

fn github_repo_default() -> &'static str {
    option_env!("FERRUM_GITHUB_REPO")
        .filter(|repo| !repo.trim().is_empty() && !repo.starts_with("YOUR_NAME/"))
        .unwrap_or(DEFAULT_GITHUB_REPO)
}

impl Default for Config {
    fn default() -> Self {
        Config {
            username: "Player".into(),
            default_memory_mb: 4096,
            default_jvm_args: "-XX:+UseG1GC -XX:MaxGCPauseMillis=200".into(),
            java_path: String::new(),
            curseforge_api_key: String::new(),
            check_updates: true,
            github_repo: github_repo_default().into(),
            download_concurrency: 16,
            show_snapshots: false,
            store_tiles: false,
            minimize_on_game: true,
            auto_backup: true,
            server_autorestart: false,
            backup_keep: 5,
            language: "ru".into(),
            theme_mode: "dark".into(),
            accent_color: "#E07038".into(),
            background_image: String::new(),
            background_color: String::new(),
            ui_density: "comfortable".into(),
            last_seen_release_notes: String::new(),
            gemini_api_key: String::new(),
            gemini_model: DEFAULT_GEMINI_MODEL.into(),
            ai_url: "https://foundation-models.api.cloud.ru/v1".into(),
            ai_model: "GigaChat/GigaChat-4-708B-A41".into(),
            ai_key: String::new(),
            share_options: true,
            packs_author: String::new(),
            share_worlds: true,
            packs_token: String::new(),
            proxy_url: String::new(),
            mirror_mode: "fallback".into(),
            rev: 2,
        }
    }
}

/// Ключи, вшитые при сборке (из секретов CI), в исходниках их нет.
const BUILTIN_CURSEFORGE_KEY: &str = match option_env!("FERRUM_CURSEFORGE_KEY") { Some(k) => k, None => "" };
const BUILTIN_GEMINI_KEY: &str = match option_env!("FERRUM_GEMINI_KEY") { Some(k) => k, None => "" };

impl Config {
    /// Ключ CurseForge: свой из конфига, иначе вшитый.
    pub fn curseforge_key(&self) -> String {
        let own = self.curseforge_api_key.trim();
        if own.is_empty() { BUILTIN_CURSEFORGE_KEY.trim().to_string() } else { own.to_string() }
    }
    /// Ключ Gemini: свой из настроек, иначе вшитый.
    pub fn backup_ai(&self) -> crate::translate::Backup {
        crate::translate::Backup { url: self.ai_url.trim().into(), model: self.ai_model.trim().into(), key: self.ai_key.trim().into() }
    }

    /// Настроен хотя бы один ИИ.
    pub fn has_ai(&self) -> bool {
        !self.gemini_key().is_empty() || self.backup_ai().ready()
    }

    pub fn gemini_key(&self) -> String {
        let own = self.gemini_api_key.trim();
        if own.is_empty() { BUILTIN_GEMINI_KEY.trim().to_string() } else { own.to_string() }
    }

    pub fn load(paths: &Paths) -> Config {
        let mut c: Config = std::fs::read_to_string(paths.config_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Старые/локальные сборки могли сохранить шаблон YOUR_NAME/ferrum-launcher.
        // Такой адрес невалиден и навсегда отключает проверку обновлений.
        if c.github_repo.trim().is_empty() || c.github_repo.trim().starts_with("YOUR_NAME/") {
            c.github_repo = github_repo_default().into();
        }
        // Сохранённая устаревшая модель по умолчанию → новая (свою нестандартную не трогаем).
        if matches!(c.gemini_model.trim(), "" | "gemini-2.5-flash" | "gemini-2.0-flash" | "gemini-1.5-flash") {
            c.gemini_model = DEFAULT_GEMINI_MODEL.into();
        }
        // Одноразово: автокопии миров теперь включены по умолчанию (раньше были выключены).
        if c.rev < 2 {
            c.auto_backup = true;
            c.rev = 2;
        }
        c
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.root)?;
        crate::util::write_atomic(&paths.config_file(), serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_points_to_the_real_launcher_repository() {
        assert_eq!(Config::default().github_repo, DEFAULT_GITHUB_REPO);
    }

    #[test]
    fn old_placeholder_repository_is_migrated_on_load() {
        let base = std::env::temp_dir().join(format!(
            "ferrum-config-repo-migration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths::at(&base);
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(
            paths.config_file(),
            r#"{"github_repo":"YOUR_NAME/ferrum-launcher"}"#,
        )
        .unwrap();

        let config = Config::load(&paths);
        assert_eq!(config.github_repo, DEFAULT_GITHUB_REPO);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn solid_background_color_survives_config_save_and_reload() {
        let base = std::env::temp_dir().join(format!(
            "ferrum-config-background-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths::at(&base);
        let mut config = Config::default();
        config.background_color = "#233149".into();
        config.save(&paths).unwrap();

        let loaded = Config::load(&paths);
        assert_eq!(loaded.background_color, "#233149");
        let _ = std::fs::remove_dir_all(&base);
    }
}
