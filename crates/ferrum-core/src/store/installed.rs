//! «Уже установлено»: сопоставление проекта из магазина с тем, что лежит в папке модов/плагинов —
//! в том числе если мод поставили из другого магазина или руками.
use super::StoreProject;
use crate::mods::manifest::ModsManifest;
use crate::mods::scan::{ModInfo, PluginInfo};

#[derive(Clone, Debug, Default)]
pub struct InstalledEntry {
    pub file_name: String,
    pub mod_id: Option<String>,
    pub name: String,
    /// "modrinth" / "curseforge" — если файл ставил лаунчер.
    pub source: Option<String>,
    pub project_id: Option<String>,
    pub slug: Option<String>,
    pub title: Option<String>,
}

pub fn index_mods(mods: &[ModInfo], manifest: &ModsManifest) -> Vec<InstalledEntry> {
    mods.iter()
        .map(|m| {
            let key = m.file_name.trim_end_matches(".disabled");
            let r = manifest.mods.get(key);
            InstalledEntry {
                file_name: m.file_name.clone(),
                mod_id: m.mod_id.clone(),
                name: m.display_name(),
                source: r.map(|r| r.source.clone()),
                project_id: r.map(|r| r.project_id.clone()),
                slug: r.map(|r| r.slug.clone()).filter(|s| !s.is_empty()),
                title: r.map(|r| r.title.clone()).filter(|s| !s.is_empty()),
            }
        })
        .collect()
}

pub fn index_plugins(plugins: &[PluginInfo], manifest: &ModsManifest) -> Vec<InstalledEntry> {
    plugins
        .iter()
        .map(|p| {
            let key = p.file_name.trim_end_matches(".disabled");
            let r = manifest.mods.get(key);
            InstalledEntry {
                file_name: p.file_name.clone(),
                mod_id: p.name.clone(),
                name: p.name.clone().unwrap_or_else(|| p.file_name.clone()),
                source: r.map(|r| r.source.clone()),
                project_id: r.map(|r| r.project_id.clone()),
                slug: r.map(|r| r.slug.clone()).filter(|s| !s.is_empty()),
                title: r.map(|r| r.title.clone()).filter(|s| !s.is_empty()),
            }
        })
        .collect()
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Совпадение проекта с установленным файлом. `true` во втором поле — установлен из этого же магазина.
/// Из разных магазинов проект узнаётся по одинаковому слагу/id мода/названию (без регистра и знаков).
pub fn find_installed<'a>(p: &StoreProject, entries: &'a [InstalledEntry]) -> Option<(&'a InstalledEntry, bool)> {
    for e in entries {
        if e.source.as_deref() == Some(p.source.id()) && e.project_id.as_deref() == Some(p.id.as_str()) {
            return Some((e, true));
        }
    }
    let (ps, pt) = (norm(&p.slug), norm(&p.title));
    for e in entries {
        let cands: Vec<String> = [e.slug.as_deref(), e.mod_id.as_deref(), e.title.as_deref(), Some(e.name.as_str())]
            .into_iter()
            .flatten()
            .map(norm)
            .filter(|c| !c.is_empty())
            .collect();
        let by_slug = !ps.is_empty() && cands.contains(&ps);
        let by_title = pt.chars().count() >= 4 && cands.contains(&pt);
        if by_slug || by_title {
            let same = e.source.as_deref() == Some(p.source.id());
            return Some((e, same));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Source;

    fn proj(source: Source, id: &str, slug: &str, title: &str) -> StoreProject {
        StoreProject {
            source,
            id: id.into(),
            slug: slug.into(),
            title: title.into(),
            description: String::new(),
            author: String::new(),
            downloads: 0,
            icon_url: None,
            client_side: None,
            server_side: None,
            page_url: String::new(),
            allow_distribution: true,
            preview_url: None,
            gallery: Vec::new(),
        }
    }

    fn entries() -> Vec<InstalledEntry> {
        vec![
            InstalledEntry {
                file_name: "jei-1.20.1.jar".into(),
                mod_id: Some("jei".into()),
                name: "Just Enough Items".into(),
                source: Some("curseforge".into()),
                project_id: Some("238222".into()),
                slug: Some("jei".into()),
                title: Some("Just Enough Items".into()),
            },
            // поставлен руками, без записи лаунчера
            InstalledEntry { file_name: "sodium.jar.disabled".into(), mod_id: Some("sodium".into()), name: "Sodium".into(), ..Default::default() },
        ]
    }

    #[test]
    fn same_and_cross_source_matches() {
        let e = entries();
        let (m, same) = find_installed(&proj(Source::CurseForge, "238222", "jei", "Just Enough Items"), &e).unwrap();
        assert!(same && m.file_name == "jei-1.20.1.jar");
        // тот же мод на Modrinth: другой id, но тот же слаг — кнопку скрываем, источник другой
        let (m, same) = find_installed(&proj(Source::Modrinth, "u6dRKJwZ", "jei", "Just Enough Items (JEI)"), &e).unwrap();
        assert!(!same && m.file_name == "jei-1.20.1.jar");
        // файл без записи лаунчера (и выключенный) тоже считается установленным
        assert!(find_installed(&proj(Source::Modrinth, "AANobbMI", "sodium", "Sodium"), &e).is_some());
        // разные моды не путаются
        assert!(find_installed(&proj(Source::Modrinth, "x", "sodium-extra", "Sodium Extra"), &e).is_none());
        assert!(find_installed(&proj(Source::Modrinth, "y", "lithium", "Lithium"), &e).is_none());
    }

    #[test]
    fn normalization_ignores_case_and_punctuation() {
        assert_eq!(norm("Just_Enough-Items!"), "justenoughitems");
        let e = vec![InstalledEntry { file_name: "a.jar".into(), name: "Cloth Config API".into(), ..Default::default() }];
        assert!(find_installed(&proj(Source::Modrinth, "q", "cloth-config", "cloth config api"), &e).is_some());
    }
}
