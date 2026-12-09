use super::manifest::InstalledRecord;
use super::scan::ModInfo;
use super::Side;
use std::collections::HashMap;
use crate::tf;
use crate::i18n::tr;

/// Моды, которые заведомо клиентские (рендер, миникарты, меню). Эвристика — можно переопределить вручную.
const KNOWN_CLIENT_ONLY: &[&str] = &[
    "optifine", "optifabric", "sodium", "iris", "irisshaders", "indium", "embeddium", "rubidium", "oculus",
    "modmenu", "dynamic_fps", "dynamicfps", "betterf3", "xaerominimap", "xaeroworldmap", "xaerominimapfair",
    "replaymod", "reeses_sodium_options", "sodium-extra", "sodiumextra", "entityculling", "immediatelyfast",
    "moreculling", "lambdynlights", "lambdynamiclights", "continuity", "ctm", "presencefootsteps",
    "skinlayers3d", "3dskinlayers", "enhancedblockentities", "angelica", "beddium", "falsetweaks",
    "sodiumdynamiclights", "cullleaves", "cull-less-leaves",
];

#[derive(Clone, Debug)]
pub struct Decision {
    pub side: Side,
    pub reason: String,
}

fn from_store(r: &InstalledRecord) -> Option<Decision> {
    let c = r.client_side.as_deref().unwrap_or("");
    let s = r.server_side.as_deref().unwrap_or("");
    if s == "unsupported" && c != "unsupported" {
        return Some(Decision { side: Side::Client, reason: tf!("{}: сервер не поддерживается", r.source) });
    }
    if c == "unsupported" && s != "unsupported" {
        return Some(Decision { side: Side::Server, reason: tf!("{}: клиент не поддерживается", r.source) });
    }
    None
}

/// Приоритет: ручная настройка → объявление в jar (Client/Server) → данные магазина → аннотация старого Forge
/// → список известных клиентских → Both из jar → Unknown.
pub fn classify(
    info: &ModInfo,
    record: Option<&InstalledRecord>,
    overrides: &HashMap<String, Side>,
) -> Decision {
    let key = info.file_name.trim_end_matches(".disabled").to_string();
    if let Some(side) = overrides.get(&key) {
        return Decision { side: *side, reason: tr("задано вручную") };
    }
    if matches!(info.meta_side, Side::Client | Side::Server) {
        return Decision { side: info.meta_side, reason: info.side_reason.clone() };
    }
    if let Some(d) = record.and_then(from_store) {
        return d;
    }
    if info.legacy_client_only {
        return Decision { side: Side::Client, reason: "@Mod(clientSideOnly=true)".into() };
    }
    let id = info.mod_id.clone().unwrap_or_default().to_lowercase();
    let file = info.file_name.to_lowercase();
    if KNOWN_CLIENT_ONLY.iter().any(|k| id == *k || (!id.is_empty() && id.starts_with(k) && k.len() > 5) || file.starts_with(k)) {
        return Decision { side: Side::Client, reason: tr("в списке известных клиентских модов") };
    }
    if info.meta_side == Side::Both {
        return Decision { side: Side::Both, reason: info.side_reason.clone() };
    }
    Decision { side: Side::Unknown, reason: tr("мод не объявляет сторону") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn mk(file: &str, id: &str, side: Side) -> ModInfo {
        let mut i = ModInfo::empty(Path::new(file));
        i.mod_id = Some(id.into());
        i.meta_side = side;
        i.side_reason = "jar".into();
        i
    }

    #[test]
    fn precedence() {
        let none = HashMap::new();
        // jar говорит Client — это решает
        assert_eq!(classify(&mk("a.jar", "a", Side::Client), None, &none).side, Side::Client);
        // jar "*" + магазин "сервер не поддерживается" → Client
        let rec = InstalledRecord {
            source: "modrinth".into(),
            client_side: Some("required".into()),
            server_side: Some("unsupported".into()),
            ..Default::default()
        };
        assert_eq!(classify(&mk("b.jar", "b", Side::Both), Some(&rec), &none).side, Side::Client);
        // известный клиентский
        assert_eq!(classify(&mk("sodium-1.jar", "sodium", Side::Both), None, &none).side, Side::Client);
        // обычный Both
        assert_eq!(classify(&mk("c.jar", "c", Side::Both), None, &none).side, Side::Both);
        // неизвестный
        assert_eq!(classify(&mk("d.jar", "d", Side::Unknown), None, &none).side, Side::Unknown);
        // ручной override сильнее всего
        let mut ov = HashMap::new();
        ov.insert("a.jar".to_string(), Side::Both);
        assert_eq!(classify(&mk("a.jar", "a", Side::Client), None, &ov).side, Side::Both);
    }
}
