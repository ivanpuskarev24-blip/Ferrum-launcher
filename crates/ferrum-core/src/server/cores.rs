use crate::http;
use crate::loaders::{self, Loader};
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Ядро (тип) локального сервера.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ServerCore {
    Vanilla,
    Paper,
    Purpur,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

pub struct CoreInfo {
    pub name: &'static str,
    pub description: String,
    pub supports_mods: bool,
    pub supports_plugins: bool,
}

impl ServerCore {
    pub const ALL: [ServerCore; 7] = [
        ServerCore::Vanilla,
        ServerCore::Paper,
        ServerCore::Purpur,
        ServerCore::Fabric,
        ServerCore::Quilt,
        ServerCore::Forge,
        ServerCore::NeoForge,
    ];

    pub fn info(&self) -> CoreInfo {
        match self {
            ServerCore::Vanilla => CoreInfo {
                name: "Vanilla",
                description: crate::i18n::tr("Официальный сервер Mojang без модов и плагинов. Самый «чистый» геймплей, подходит, если играете с друзьями без дополнений."),
                supports_mods: false,
                supports_plugins: false,
            },
            ServerCore::Paper => CoreInfo {
                name: "Paper",
                description: crate::i18n::tr("Быстрый форк Spigot: плагины Bukkit/Spigot, много оптимизаций и исправлений. Лучший выбор для сервера с плагинами; игрокам моды на клиенте не нужны."),
                supports_mods: false,
                supports_plugins: true,
            },
            ServerCore::Purpur => CoreInfo {
                name: "Purpur",
                description: crate::i18n::tr("Форк Paper с большим числом настроек геймплея. Те же плагины, что у Paper, плюс тонкая настройка механик."),
                supports_mods: false,
                supports_plugins: true,
            },
            ServerCore::Fabric => CoreInfo {
                name: "Fabric",
                description: crate::i18n::tr("Лёгкий загрузчик модов, быстро обновляется до новых версий игры. Нужен для модов Fabric (обычно вместе с Fabric API); клиенты должны иметь те же моды."),
                supports_mods: true,
                supports_plugins: false,
            },
            ServerCore::Quilt => CoreInfo {
                name: "Quilt",
                description: crate::i18n::tr("Форк Fabric с дополнительными возможностями. Запускает моды Quilt и большинство модов Fabric (с Quilted Fabric API). Клиентам нужен Quilt или Fabric и те же моды."),
                supports_mods: true,
                supports_plugins: false,
            },
            ServerCore::Forge => CoreInfo {
                name: "Forge",
                description: crate::i18n::tr("Классический загрузчик модов с самой большой библиотекой, особенно для старых версий (1.7.10–1.12.2). Клиентам нужен Forge и те же моды."),
                supports_mods: true,
                supports_plugins: false,
            },
            ServerCore::NeoForge => CoreInfo {
                name: "NeoForge",
                description: crate::i18n::tr("Современное продолжение Forge для новых версий (1.20.2+). Моды NeoForge; клиентам нужен NeoForge и те же моды."),
                supports_mods: true,
                supports_plugins: false,
            },
        }
    }

    /// Платформы плагинов в Modrinth, которые подходят этому ядру (Purpur принимает плагины Paper/Spigot/Bukkit).
    pub fn plugin_loaders(&self) -> &'static [&'static str] {
        match self {
            ServerCore::Paper => &["paper", "spigot", "bukkit"],
            ServerCore::Purpur => &["purpur", "paper", "spigot", "bukkit"],
            _ => &[],
        }
    }

    /// Загрузчик модов для ядер-«модоносцев».
    pub fn loader(&self) -> Option<Loader> {
        match self {
            ServerCore::Fabric => Some(Loader::Fabric),
            ServerCore::Quilt => Some(Loader::Quilt),
            ServerCore::Forge => Some(Loader::Forge),
            ServerCore::NeoForge => Some(Loader::NeoForge),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct PaperVersions {
    #[serde(default)]
    versions: Vec<String>,
}
#[derive(Deserialize)]
struct PaperBuilds {
    #[serde(default)]
    builds: Vec<u32>,
}
#[derive(Deserialize)]
struct PurpurBuilds {
    builds: PurpurInner,
}
#[derive(Deserialize)]
struct PurpurInner {
    #[serde(default)]
    all: Vec<String>,
}

/// Версии Minecraft, которые поддерживает ядро. `None` — любые из манифеста Mojang.
pub async fn list_mc_versions(c: &reqwest::Client, core: ServerCore) -> Result<Option<Vec<String>>> {
    match core {
        ServerCore::Paper => {
            let r: PaperVersions = http::get_json(c, "https://api.papermc.io/v2/projects/paper").await?;
            Ok(Some(r.versions.into_iter().rev().collect()))
        }
        ServerCore::Purpur => {
            let r: PaperVersions = http::get_json(c, "https://api.purpurmc.org/v2/purpur").await?;
            Ok(Some(r.versions.into_iter().rev().collect()))
        }
        _ => Ok(None),
    }
}

/// Сборки/версии ядра для версии игры (новые первыми). У Vanilla пусто.
pub async fn list_core_versions(c: &reqwest::Client, core: ServerCore, mc: &str) -> Result<Vec<String>> {
    match core {
        ServerCore::Vanilla => Ok(vec![]),
        ServerCore::Paper => {
            let r: PaperBuilds = http::get_json(c, &format!("https://api.papermc.io/v2/projects/paper/versions/{mc}")).await?;
            Ok(r.builds.into_iter().rev().map(|b| b.to_string()).collect())
        }
        ServerCore::Purpur => {
            let r: PurpurBuilds = http::get_json(c, &format!("https://api.purpurmc.org/v2/purpur/{mc}")).await?;
            Ok(r.builds.all.into_iter().rev().collect())
        }
        ServerCore::Fabric => loaders::list_loader_versions(c, Loader::Fabric, mc).await,
        ServerCore::Quilt => loaders::list_loader_versions(c, Loader::Quilt, mc).await,
        ServerCore::Forge => loaders::list_loader_versions(c, Loader::Forge, mc).await,
        ServerCore::NeoForge => loaders::list_loader_versions(c, Loader::NeoForge, mc).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_core_is_described() {
        for c in ServerCore::ALL {
            let i = c.info();
            assert!(!i.name.is_empty() && i.description.len() > 40);
            assert_eq!(i.supports_mods, c.loader().is_some());
        }
        assert!(ServerCore::Paper.info().supports_plugins);
    }

    #[test]
    fn plugin_platforms() {
        assert_eq!(ServerCore::Paper.plugin_loaders(), &["paper", "spigot", "bukkit"]);
        assert!(ServerCore::Purpur.plugin_loaders().contains(&"purpur"));
        for c in ServerCore::ALL {
            assert_eq!(c.info().supports_plugins, !c.plugin_loaders().is_empty());
        }
    }

    #[test]
    fn parse_apis() {
        let p: PaperBuilds = serde_json::from_str(r#"{"project_id":"paper","builds":[1,2,3]}"#).unwrap();
        assert_eq!(p.builds, vec![1, 2, 3]);
        let u: PurpurBuilds = serde_json::from_str(r#"{"builds":{"latest":"2200","all":["2198","2200"]}}"#).unwrap();
        assert_eq!(u.builds.all.len(), 2);
    }
}
