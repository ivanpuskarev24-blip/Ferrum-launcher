use super::scan::ModInfo;
use super::sides::Decision;
use super::Side;
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub copied: Vec<String>,
    /// (файл, причина) — не попали на сервер.
    pub client_only: Vec<(String, String)>,
    /// Попали на сервер, но сторона не определена — кандидаты при крэше.
    pub unknown: Vec<String>,
    pub removed: Vec<String>,
}

fn state_path(server_mods: &Path) -> std::path::PathBuf {
    server_mods.parent().unwrap_or(server_mods).join("ferrum-synced.json")
}

fn load_state(p: &Path) -> HashSet<String> {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

/// Собирает набор серверных модов: клиентские пропускаются, ранее синхронизированные лишние — удаляются.
/// Файлы, которых лаунчер не создавал, не трогаются.
pub fn sync_server_mods(decided: &[(ModInfo, Decision)], server_mods: &Path) -> Result<SyncReport> {
    std::fs::create_dir_all(server_mods)?;
    let state_file = state_path(server_mods);
    let old = load_state(&state_file);
    let mut report = SyncReport::default();
    let mut now: HashSet<String> = HashSet::new();

    for (info, d) in decided {
        if !info.enabled {
            continue;
        }
        if d.side == Side::Client {
            report.client_only.push((info.file_name.clone(), d.reason.clone()));
            continue;
        }
        if d.side == Side::Unknown {
            report.unknown.push(info.file_name.clone());
        }
        // мод выключен на сервере вручную (`x.jar.disabled`) — не включаем обратно
        if server_mods.join(format!("{}.disabled", info.file_name)).exists() {
            continue;
        }
        let dest = server_mods.join(&info.file_name);
        let same = std::fs::metadata(&dest).map(|m| m.len() == info.size).unwrap_or(false);
        if !same {
            if dest.exists() {
                std::fs::remove_file(&dest)?;
            }
            if std::fs::hard_link(&info.path, &dest).is_err() {
                std::fs::copy(&info.path, &dest)?;
            }
            report.copied.push(info.file_name.clone());
        }
        now.insert(info.file_name.clone());
    }

    for stale in old.difference(&now) {
        let p = server_mods.join(stale);
        if p.exists() && std::fs::remove_file(&p).is_ok() {
            report.removed.push(stale.clone());
        }
    }
    let mut list: Vec<&String> = now.iter().collect();
    list.sort();
    std::fs::write(&state_file, serde_json::to_string_pretty(&list)?)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_cleans() {
        let base = std::env::temp_dir().join(format!("ferrum-test-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        let srv = base.join("server").join("mods");
        std::fs::create_dir_all(&src).unwrap();
        let mut decided = Vec::new();
        for (name, side) in [("a.jar", Side::Both), ("sodium.jar", Side::Client), ("u.jar", Side::Unknown)] {
            let p = src.join(name);
            std::fs::write(&p, name.as_bytes()).unwrap();
            let mut i = ModInfo::empty(&p);
            i.size = name.len() as u64;
            decided.push((i, Decision { side, reason: "t".into() }));
        }
        std::fs::create_dir_all(&srv).unwrap();
        std::fs::write(srv.parent().unwrap().join("ferrum-synced.json"), r#"["old.jar"]"#).unwrap();
        std::fs::write(srv.join("old.jar"), b"o").unwrap();
        std::fs::write(srv.join("user-own.jar"), b"u").unwrap();

        let r = sync_server_mods(&decided, &srv).unwrap();
        assert!(srv.join("a.jar").exists() && srv.join("u.jar").exists());
        assert!(!srv.join("sodium.jar").exists());
        assert_eq!(r.client_only.len(), 1);
        assert_eq!(r.unknown, vec!["u.jar"]);
        assert!(!srv.join("old.jar").exists(), "ранее синхронизированный лишний файл удаляется");
        assert!(srv.join("user-own.jar").exists(), "чужие файлы не трогаем");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn manual_disable_on_server_survives_sync() {
        let base = std::env::temp_dir().join(format!("ferrum-test-sync2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        let srv = base.join("server").join("mods");
        std::fs::create_dir_all(&src).unwrap();
        let p = src.join("a.jar");
        std::fs::write(&p, b"a").unwrap();
        let mut i = ModInfo::empty(&p);
        i.size = 1;
        let decided = vec![(i, Decision { side: Side::Both, reason: "t".into() })];
        sync_server_mods(&decided, &srv).unwrap();
        assert!(srv.join("a.jar").exists());
        std::fs::rename(srv.join("a.jar"), srv.join("a.jar.disabled")).unwrap();
        sync_server_mods(&decided, &srv).unwrap();
        assert!(!srv.join("a.jar").exists(), "выключенный на сервере мод не должен вернуться");
        assert!(srv.join("a.jar.disabled").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
