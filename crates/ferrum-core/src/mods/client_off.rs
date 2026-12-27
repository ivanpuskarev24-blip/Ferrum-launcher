//! «Сделать сборку серверной»: отключает в самой сборке моды, которые точно работают только на клиенте,
//! и умеет вернуть их обратно. Моды с неопределённой стороной не трогаются.
use super::manifest::ModsManifest;
use super::sides::classify;
use super::{scan, Side};
use crate::instance::{self, Instance};
use crate::paths::Paths;
use anyhow::Result;
use std::path::PathBuf;

#[derive(Debug, Default, Clone)]
pub struct ClientOffReport {
    pub disabled: Vec<String>,
    /// Сколько модов осталось включёнными, потому что сторона не определена.
    pub unknown: usize,
}

fn state_path(paths: &Paths, id: &str) -> PathBuf {
    instance::instance_dir(paths, id).join("ferrum-client-off.json")
}

fn load_state(paths: &Paths, id: &str) -> Vec<String> {
    std::fs::read_to_string(state_path(paths, id)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Есть ли отключённые этой функцией моды (можно вернуть).
pub fn has_disabled(paths: &Paths, id: &str) -> bool {
    !load_state(paths, id).is_empty()
}

/// Отключает (`.jar.disabled`) все включённые моды со стороной «только клиент». Список запоминается.
pub fn disable_client_mods(paths: &Paths, inst: &Instance) -> Result<ClientOffReport> {
    let mods = scan::scan_dir(&instance::mods_dir(paths, &inst.id));
    let manifest = ModsManifest::load(&instance::mods_manifest_path(paths, &inst.id));
    let mut state = load_state(paths, &inst.id);
    let mut rep = ClientOffReport::default();
    for m in mods.into_iter().filter(|m| m.enabled) {
        match classify(&m, manifest.mods.get(&m.file_name), &inst.mod_overrides).side {
            Side::Client => {
                scan::set_enabled(&m.path, false)?;
                state.push(m.file_name.clone());
                rep.disabled.push(m.file_name);
            }
            Side::Unknown => rep.unknown += 1,
            _ => {}
        }
    }
    if !rep.disabled.is_empty() {
        std::fs::write(state_path(paths, &inst.id), serde_json::to_vec_pretty(&state)?)?;
    }
    Ok(rep)
}

/// Включает обратно моды, отключённые `disable_client_mods`. Возвращает, сколько включено.
pub fn restore_client_mods(paths: &Paths, inst: &Instance) -> Result<usize> {
    let dir = instance::mods_dir(paths, &inst.id);
    let mut n = 0;
    for name in load_state(paths, &inst.id) {
        let off = dir.join(format!("{name}.disabled"));
        if off.exists() && !dir.join(&name).exists() {
            scan::set_enabled(&off, true)?;
            n += 1;
        }
    }
    let _ = std::fs::remove_file(state_path(paths, &inst.id));
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::scan::tests::make_jar;

    #[test]
    fn disable_and_restore() {
        let root = std::env::temp_dir().join(format!("ferrum-clientoff-{}", std::process::id()));
        let paths = Paths::at(&root);
        let mut inst = Instance {
            id: "t1".into(),
            name: "t".into(),
            mc_version: "1.20.1".into(),
            loader: crate::loaders::Loader::Fabric,
            loader_version: None,
            version_id: "x".into(),
            memory_mb: None,
            java_path: None,
            jvm_args: None,
            resolution: None,
            fullscreen: false,
            created: 0,
            mod_overrides: Default::default(),
            pack_id: None,
            pack_updated: 0,
            join_host: None,
        };
        let mods = instance::mods_dir(&paths, &inst.id);
        std::fs::create_dir_all(&mods).unwrap();
        let jar = make_jar(&[("readme.txt", b"x")]);
        std::fs::write(mods.join("replaymod-1.0.jar"), &jar).unwrap(); // известный клиентский
        std::fs::write(mods.join("mystery.jar"), &jar).unwrap(); // сторона не определена
        std::fs::write(mods.join("manual-client.jar"), &jar).unwrap();
        inst.mod_overrides.insert("manual-client.jar".into(), Side::Client); // задано вручную
        std::fs::write(mods.join("manual-server.jar"), &jar).unwrap();
        inst.mod_overrides.insert("manual-server.jar".into(), Side::Server);

        let rep = disable_client_mods(&paths, &inst).unwrap();
        let mut off = rep.disabled.clone();
        off.sort();
        assert_eq!(off, vec!["manual-client.jar", "replaymod-1.0.jar"]);
        assert_eq!(rep.unknown, 1);
        assert!(mods.join("replaymod-1.0.jar.disabled").exists() && !mods.join("replaymod-1.0.jar").exists());
        assert!(mods.join("mystery.jar").exists() && mods.join("manual-server.jar").exists());
        assert!(has_disabled(&paths, &inst.id));
        // повторный вызов ничего не отключает
        assert!(disable_client_mods(&paths, &inst).unwrap().disabled.is_empty());

        assert_eq!(restore_client_mods(&paths, &inst).unwrap(), 2);
        assert!(mods.join("replaymod-1.0.jar").exists() && mods.join("manual-client.jar").exists());
        assert!(!has_disabled(&paths, &inst.id));
        let _ = std::fs::remove_dir_all(root);
    }
}
