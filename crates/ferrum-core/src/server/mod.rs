//! Локальный сервер: выбор ядра, установка, EULA, настройки, консоль, синхронизация серверных модов.
pub mod cores;
pub mod install;
pub mod runner;

use crate::i18n::tr;
use crate::tf;
pub use cores::ServerCore;

use crate::instance::{self, Instance};
use crate::mods::manifest::ModsManifest;
use crate::mods::scan;
use crate::mods::sides::classify;
use crate::mods::sync::{sync_server_mods, SyncReport};
use crate::mods::Side;
use crate::paths::Paths;
use crate::util::{now_secs, slugify};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

fn default_memory() -> u32 {
    4096
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ServerEntry {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub core: ServerCore,
    /// Сборка ядра / версия загрузчика (None — последняя).
    #[serde(default)]
    pub core_version: Option<String>,
    #[serde(default = "default_memory")]
    pub memory_mb: u32,
    #[serde(default)]
    pub java_path: Option<String>,
    #[serde(default)]
    pub jvm_args: Option<String>,
    /// Сборка клиента, из которой берутся моды для сервера.
    #[serde(default)]
    pub source_instance: Option<String>,
    #[serde(default)]
    pub mod_overrides: HashMap<String, Side>,
    #[serde(default)]
    pub created: u64,
}

pub fn server_dir(paths: &Paths, id: &str) -> PathBuf {
    paths.servers_dir().join(id)
}
/// Рабочая папка самого сервера (миры, моды, server.properties).
pub fn data_dir(paths: &Paths, id: &str) -> PathBuf {
    server_dir(paths, id).join("data")
}

pub fn list(paths: &Paths) -> Vec<ServerEntry> {
    let mut out: Vec<ServerEntry> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(paths.servers_dir()) {
        for e in rd.flatten() {
            if let Ok(s) = std::fs::read_to_string(e.path().join("server.json")) {
                if let Ok(x) = serde_json::from_str::<ServerEntry>(&s) {
                    out.push(x);
                }
            }
        }
    }
    out.sort_by(|a, b| b.created.cmp(&a.created).then(a.name.cmp(&b.name)));
    out
}

pub fn save(paths: &Paths, e: &ServerEntry) -> Result<()> {
    let dir = server_dir(paths, &e.id);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("server.json"), serde_json::to_string_pretty(e)?)?;
    Ok(())
}

pub fn create(paths: &Paths, name: &str, mc_version: &str, core: ServerCore, core_version: Option<String>) -> Result<ServerEntry> {
    let name = name.trim();
    if name.is_empty() {
        bail!("{}", tr("укажите название сервера"));
    }
    let base = slugify(name, "server");
    let mut id = base.clone();
    let mut n = 2;
    while server_dir(paths, &id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    let e = ServerEntry {
        id: id.clone(),
        name: name.to_string(),
        mc_version: mc_version.to_string(),
        core,
        core_version,
        memory_mb: default_memory(),
        java_path: None,
        jvm_args: None,
        source_instance: None,
        mod_overrides: HashMap::new(),
        created: now_secs(),
    };
    std::fs::create_dir_all(data_dir(paths, &id))?;
    save(paths, &e)?;
    Ok(e)
}

pub fn delete(paths: &Paths, id: &str) -> Result<()> {
    let d = server_dir(paths, id);
    if d.exists() {
        std::fs::remove_dir_all(d)?;
    }
    Ok(())
}

/// EULA пишется только после явного согласия пользователя в интерфейсе.
pub fn write_eula(dir: &std::path::Path, accepted: bool) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        dir.join("eula.txt"),
        format!("# https://aka.ms/MinecraftEULA (принято через Ferrum Launcher)\neula={accepted}\n"),
    )?;
    Ok(())
}

pub fn eula_accepted(dir: &std::path::Path) -> bool {
    std::fs::read_to_string(dir.join("eula.txt"))
        .map(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("eula=true")))
        .unwrap_or(false)
}

/// Максимум автоперезапусков сервера за окно времени и пауза перед перезапуском (секунды).
pub const AUTO_RESTART_MAX: usize = 3;
pub const AUTO_RESTART_WINDOW_SECS: u64 = 600;
pub const AUTO_RESTART_DELAY_SECS: u64 = 5;

/// Можно ли перезапустить сервер сам: `ago` — сколько секунд назад были прошлые автоперезапуски.
/// Защита от бесконечного цикла, если сервер падает сразу после старта.
pub fn may_auto_restart(ago: &[u64]) -> bool {
    ago.iter().filter(|a| **a < AUTO_RESTART_WINDOW_SECS).count() < AUTO_RESTART_MAX
}

#[cfg(test)]
mod restart_tests {
    use super::*;

    #[test]
    fn restart_limit() {
        assert!(may_auto_restart(&[]));
        assert!(may_auto_restart(&[10, 20]));
        assert!(!may_auto_restart(&[10, 20, 30]));
        // старые перезапуски за окном не считаются
        assert!(may_auto_restart(&[10, 20, 700, 5000]));
    }
}

pub fn read_properties(dir: &std::path::Path) -> Vec<(String, String)> {
    let Ok(s) = std::fs::read_to_string(dir.join("server.properties")) else { return vec![] };
    s.lines()
        .filter(|l| !l.trim_start().starts_with('#') && l.contains('='))
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect()
}

pub fn write_properties(dir: &std::path::Path, props: &[(String, String)]) -> Result<()> {
    let mut s = String::from("#Minecraft server properties (Ferrum Launcher)\n");
    for (k, v) in props {
        s.push_str(&format!("{k}={v}\n"));
    }
    std::fs::write(dir.join("server.properties"), s)?;
    Ok(())
}

/// Задаёт одно свойство, сохраняя остальные.
pub fn set_property(dir: &std::path::Path, key: &str, value: &str) -> Result<()> {
    let mut props = read_properties(dir);
    match props.iter_mut().find(|(k, _)| k == key) {
        Some(p) => p.1 = value.to_string(),
        None => props.push((key.to_string(), value.to_string())),
    }
    write_properties(dir, &props)
}

/// Какое серверное ядро соответствует загрузчику сборки.
pub fn server_core_for_loader(l: crate::loaders::Loader) -> Result<ServerCore> {
    use crate::loaders::Loader;
    Ok(match l {
        Loader::Vanilla => ServerCore::Vanilla,
        Loader::Fabric => ServerCore::Fabric,
        Loader::Forge => ServerCore::Forge,
        Loader::NeoForge => ServerCore::NeoForge,
        Loader::Quilt => ServerCore::Quilt,
    })
}

/// Человекочитаемые строки по итогам синхронизации модов.
pub fn describe_sync(r: &SyncReport) -> Vec<String> {
    let mut v = vec![tf!("На сервер скопировано модов: {}", r.copied.len())];
    if !r.client_only.is_empty() {
        let list: Vec<String> = r.client_only.iter().take(12).map(|(f, why)| format!("{f} ({why})")).collect();
        let more = r.client_only.len().saturating_sub(12);
        v.push(tf!(
            "Только клиентские, на сервер не пойдут ({}): {}{}",
            r.client_only.len(),
            list.join("; "),
            if more > 0 { tf!(" … и ещё {}", more) } else { String::new() }
        ));
    }
    if !r.unknown.is_empty() {
        v.push(tf!(
            "Сторона не определена у {} модов — они поставлены на сервер; если сервер упадёт, «Починить» уберёт лишние",
            r.unknown.len()
        ));
    }
    v
}

/// Авто-деление модов: из сборки клиента на сервер попадают только подходящие.
/// Ручные настройки сборки и сервера объединяются (серверные сильнее).
pub fn sync_mods_from_instance(paths: &Paths, entry: &ServerEntry, inst: &Instance) -> Result<SyncReport> {
    if !entry.core.info().supports_mods {
        bail!("{}", tf!("ядро {} не поддерживает моды", entry.core.info().name));
    }
    let mods = scan::scan_dir(&instance::mods_dir(paths, &inst.id));
    let manifest = ModsManifest::load(&instance::mods_manifest_path(paths, &inst.id));
    let mut overrides = inst.mod_overrides.clone();
    overrides.extend(entry.mod_overrides.clone());
    let decided: Vec<_> = mods
        .into_iter()
        .map(|m| {
            let key = m.file_name.trim_end_matches(".disabled").to_string();
            let d = classify(&m, manifest.mods.get(&key), &overrides);
            (m, d)
        })
        .collect();
    sync_server_mods(&decided, &data_dir(paths, &entry.id).join("mods"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loaders::Loader;
    use crate::mods::scan::tests::make_jar;

    #[test]
    fn core_mapping_and_sync_description() {
        use crate::loaders::Loader;
        assert_eq!(server_core_for_loader(Loader::Fabric).unwrap(), ServerCore::Fabric);
        assert_eq!(server_core_for_loader(Loader::Vanilla).unwrap(), ServerCore::Vanilla);
        assert_eq!(server_core_for_loader(Loader::Quilt).unwrap(), ServerCore::Quilt);
        let r = SyncReport {
            copied: vec!["a.jar".into(), "b.jar".into()],
            client_only: vec![("sodium.jar".into(), "известный клиентский".into())],
            unknown: vec!["x.jar".into()],
            removed: vec![],
        };
        let d = describe_sync(&r);
        assert_eq!(d.len(), 3);
        assert!(d[0].contains('2') && d[1].contains("sodium.jar") && d[2].contains('1'));
    }

    #[test]
    fn eula_and_properties() {
        let d = std::env::temp_dir().join(format!("ferrum-test-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(!eula_accepted(&d));
        write_eula(&d, false).unwrap();
        assert!(!eula_accepted(&d));
        write_eula(&d, true).unwrap();
        assert!(eula_accepted(&d));
        set_property(&d, "server-port", "25570").unwrap();
        set_property(&d, "online-mode", "false").unwrap();
        set_property(&d, "server-port", "25575").unwrap();
        let p = read_properties(&d);
        assert_eq!(p, vec![("server-port".into(), "25575".into()), ("online-mode".into(), "false".into())]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sync_splits_client_mods_for_server() {
        let root = std::env::temp_dir().join(format!("ferrum-test-srvsync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        let inst = instance::create(&paths, "Pack", "1.20.1", Loader::Fabric, None, "x").unwrap();
        let md = instance::mods_dir(&paths, &inst.id);
        let both = br#"{"id":"lib","environment":"*"}"#;
        let client = br#"{"id":"hud","environment":"client"}"#;
        std::fs::write(md.join("lib.jar"), make_jar(&[("fabric.mod.json", both)])).unwrap();
        std::fs::write(md.join("hud.jar"), make_jar(&[("fabric.mod.json", client)])).unwrap();
        let entry = create(&paths, "Мой сервер", "1.20.1", ServerCore::Fabric, None).unwrap();
        let r = sync_mods_from_instance(&paths, &entry, &inst).unwrap();
        let sm = data_dir(&paths, &entry.id).join("mods");
        assert!(sm.join("lib.jar").exists());
        assert!(!sm.join("hud.jar").exists());
        assert_eq!(r.client_only.len(), 1);
        let vanilla = create(&paths, "Ваниль", "1.20.1", ServerCore::Vanilla, None).unwrap();
        assert!(sync_mods_from_instance(&paths, &vanilla, &inst).is_err());
        assert_eq!(list(&paths).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
