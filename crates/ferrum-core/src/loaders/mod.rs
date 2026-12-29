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

    // Центральная проверка защищает все пути установки: интерфейс, импорт сборок
    // и серверные профили не смогут передать случайную/несовместимую версию.
    let available = list_loader_versions(c, loader, mc).await?;
    let resolved = crate::modpack::resolve_loader_version(&available, loader_version, loader, mc)?;

    match loader {
        Loader::Vanilla => Ok(mc.to_string()),
        Loader::Fabric | Loader::Quilt => fabric::install(paths, c, loader, mc, &resolved).await,
        Loader::Forge | Loader::NeoForge => {
            forge::install(paths, c, manifest, java, loader, mc, &resolved, progress, download_concurrency).await
        }
    }
}
