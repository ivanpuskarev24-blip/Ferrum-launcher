pub mod fabric;
pub mod forge;

use crate::mojang::manifest::VersionManifest;
use crate::paths::Paths;
use crate::progress::SharedProgress;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl Loader {
    pub const ALL: [Loader; 5] = [Loader::Vanilla, Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge];

    pub fn label(&self) -> &'static str {
        match self {
            Loader::Vanilla => "Vanilla",
            Loader::Fabric => "Fabric",
            Loader::Quilt => "Quilt",
            Loader::Forge => "Forge",
            Loader::NeoForge => "NeoForge",
        }
    }

    /// Имя загрузчика в API Modrinth.
    pub fn modrinth_name(&self) -> Option<&'static str> {
        match self {
            Loader::Vanilla => None,
            Loader::Fabric => Some("fabric"),
            Loader::Quilt => Some("quilt"),
            Loader::Forge => Some("forge"),
            Loader::NeoForge => Some("neoforge"),
        }
    }

    /// ModLoaderType в API CurseForge.
    pub fn curseforge_type(&self) -> Option<u32> {
        match self {
            Loader::Vanilla => None,
            Loader::Forge => Some(1),
            Loader::Fabric => Some(4),
            Loader::Quilt => Some(5),
            Loader::NeoForge => Some(6),
        }
    }
}

/// Доступные версии загрузчика для данной версии Minecraft (новые первыми).
pub async fn list_loader_versions(c: &reqwest::Client, loader: Loader, mc: &str) -> Result<Vec<String>> {
    match loader {
        Loader::Vanilla => Ok(vec![]),
        Loader::Fabric | Loader::Quilt => fabric::list_versions(c, loader, mc).await,
        Loader::Forge | Loader::NeoForge => forge::list_versions(c, loader, mc).await,
    }
}

/// Возвращает id только если профиль загрузчика действительно соответствует выбранным версиям.
pub fn find_existing(paths: &Paths, loader: Loader, mc: &str, loader_version: &str) -> Option<String> {
    match loader {
        Loader::Vanilla => None,
        Loader::Fabric | Loader::Quilt => fabric::find_existing(paths, loader, mc, loader_version),
        Loader::Forge | Loader::NeoForge => forge::find_existing(paths, loader, mc, loader_version),
    }
}

/// Устанавливает загрузчик и возвращает id запускаемой версии (папка в `versions/`).
#[allow(clippy::too_many_arguments)]
pub async fn install_loader(
    paths: &Paths,
    c: &reqwest::Client,
    manifest: Option<&VersionManifest>,
    java: &Path,
    loader: Loader,
    mc: &str,
    loader_version: &str,
    progress: &SharedProgress,
    download_concurrency: usize,
) -> Result<String> {
    if loader == Loader::Vanilla {
        return Ok(mc.to_string());
    }

    // Уже установленному загрузчику сеть не нужна.
    if let Some(id) = find_existing(paths, loader, mc, loader_version) {
        return Ok(id);
    }

    // Центральная проверка защищает все пути установки: интерфейс, импорт сборок
    // и серверные профили не смогут передать случайную/несовместимую версию.
    let resolved = match list_loader_versions(c, loader, mc).await {
        Ok(available) => crate::modpack::resolve_loader_version(&available, loader_version, loader, mc)?,
        // Список версий недоступен, но версия задана точно (сборка из каталога):
        // пробуем её напрямую — несуществующую отклонит сам сервер загрузчика.
        Err(_) if loader_version.starts_with(|ch: char| ch.is_ascii_digit()) => {
            loader_version.strip_prefix(&format!("{mc}-")).unwrap_or(loader_version).to_string()
        }
        Err(e) => return Err(e),
    };

    match loader {
        Loader::Vanilla => Ok(mc.to_string()),
        Loader::Fabric | Loader::Quilt => fabric::install(paths, c, loader, mc, &resolved).await,
        Loader::Forge | Loader::NeoForge => {
            forge::install(paths, c, manifest, java, loader, mc, &resolved, progress, download_concurrency).await
        }
    }
}

#[cfg(test)]
mod offline_tests {
    use super::*;

    #[tokio::test]
    async fn installed_loader_needs_no_network() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-offline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::at(dir.clone());
        let id = "1.20.1-forge-47.2.0";
        let folder = paths.versions_dir().join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let json = r#"{"id":"1.20.1-forge-47.2.0","inheritsFrom":"1.20.1","arguments":{"game":["--fml.forgeVersion","47.2.0"]},"libraries":[]}"#;
        std::fs::write(folder.join(format!("{id}.json")), json).unwrap();
        // прокси на закрытом порту: любой сетевой запрос завершится ошибкой
        let client = reqwest::Client::builder().proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap()).build().unwrap();
        let progress = SharedProgress::default();
        let got = install_loader(&paths, &client, None, Path::new("java"), Loader::Forge, "1.20.1", "47.2.0", &progress, 1).await;
        assert_eq!(got.unwrap(), id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
