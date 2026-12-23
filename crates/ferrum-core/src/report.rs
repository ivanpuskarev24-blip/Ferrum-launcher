//! Отчёт для разработчика: один текстовый файл с версией лаунчера, системой, настройками (без ключей),
//! списком модов, хвостом лога и выводом детектора крашей.
use crate::instance::{self, Instance};
use crate::mods::scan;
use crate::paths::Paths;
use crate::play::Core;
use anyhow::Result;
use std::fmt::Write as _;
use std::path::PathBuf;

/// Скрывает имя пользователя Windows в путях и токены доступа.
pub fn redact(s: &str) -> String {
    let users = regex::Regex::new(r"(?i)([A-Z]:[\\/]+Users[\\/]+)[^\\/\s]+").unwrap();
    let s = users.replace_all(s, "${1}<user>");
    let tok = regex::Regex::new(r"(?i)(--accessToken\s+|access_token[=:]\s*|Bearer\s+)[A-Za-z0-9._\-]{8,}").unwrap();
    let s = tok.replace_all(&s, "${1}<hidden>");
    let sec = regex::Regex::new(r"(?i)(-D[\w.\-]*(?:token|password|passwd|secret|key|auth)[\w.\-]*=)\S+").unwrap();
    sec.replace_all(&s, "${1}<hidden>").into_owned()
}

fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn read_lossy(p: &std::path::Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn reports_dir(paths: &Paths) -> PathBuf {
    paths.root.join("reports")
}

pub fn build(core: &Core, inst: Option<&Instance>, console: &str) -> Result<PathBuf> {
    let mut r = String::new();
    let _ = writeln!(r, "=== Ferrum Launcher: отчёт ===");
    let _ = writeln!(r, "Версия лаунчера: {}", crate::updater::current_version());
    let _ = writeln!(r, "Система: {} / {}", std::env::consts::OS, std::env::consts::ARCH);
    if let Ok(mut s) = sysinfo::System::new() {
        s.refresh_memory();
        let _ = writeln!(r, "Память компьютера: {} МБ, свободно {} МБ", s.total_memory() / 1048576, s.available_memory() / 1048576);
    }
    let c = &core.config;
    let _ = writeln!(r, "\n--- Настройки ---");
    let _ = writeln!(r, "Память по умолчанию: {} МБ", c.default_memory_mb);
    let _ = writeln!(r, "Java (общая): {}", if c.java_path.trim().is_empty() { "авто".into() } else { redact(&c.java_path) });
    let _ = writeln!(r, "Язык: {} | зеркало: {} | прокси: {}", c.language, c.mirror_mode, if c.proxy_url.trim().is_empty() { "нет" } else { "задан" });
    let _ = writeln!(r, "Общие настройки игры: {} | автокопии миров: {}", c.share_options, c.auto_backup);

    let list = instance::list(&core.paths);
    let targets: Vec<&Instance> = match inst {
        Some(i) => vec![i],
        None => list.iter().collect(),
    };
    for i in targets {
        let _ = writeln!(r, "\n--- Сборка «{}» ---", i.name);
        let _ = writeln!(r, "Minecraft {} | {} {} | память {:?} МБ | Java {:?}", i.mc_version, i.loader.label(), i.loader_version.clone().unwrap_or_default(), i.memory_mb, i.java_path.as_deref().map(redact));
        let _ = writeln!(r, "JVM-аргументы: {}", redact(&i.jvm_args.clone().unwrap_or_default()));
        let mods = scan::scan_dir(&instance::mods_dir(&core.paths, &i.id));
        let on = mods.iter().filter(|m| m.enabled).count();
        let _ = writeln!(r, "Модов: {} (включено {})", mods.len(), on);
        for m in mods.iter().take(400) {
            let _ = writeln!(r, "  [{}] {} ({} {})", if m.enabled { "+" } else { "-" }, m.file_name, m.mod_id.clone().unwrap_or_default(), m.version.clone().unwrap_or_default());
        }
        let gd = instance::game_dir(&core.paths, &i.id);
        let plan = core.analyze_client_crash(i, None, console);
        let _ = writeln!(r, "\nДетектор крашей:");
        for f in &plan.findings {
            let _ = writeln!(r, "  * {} [{}] — {}", f.title, f.id, f.details);
        }
        if let Some(t) = read_lossy(&gd.join("logs").join("latest.log")) {
            let _ = writeln!(r, "\n--- logs/latest.log (последние 250 строк) ---\n{}", redact(&tail(&t, 250)));
        }
        let crashes = gd.join("crash-reports");
        let mut cr: Vec<_> = std::fs::read_dir(&crashes).into_iter().flatten().flatten().collect();
        cr.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        if let Some(e) = cr.last() {
            if let Some(t) = read_lossy(&e.path()) {
                let _ = writeln!(r, "\n--- {} (первые 120 строк) ---\n{}", e.file_name().to_string_lossy(), redact(&t.lines().take(120).collect::<Vec<_>>().join("\n")));
            }
        }
    }
    if !console.trim().is_empty() {
        let _ = writeln!(r, "\n--- Консоль лаунчера (последние 200 строк) ---\n{}", redact(&tail(console, 200)));
    }
    let dir = reports_dir(&core.paths);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("ferrum-report-{}.txt", crate::backup::utc_stamp(crate::backup::now_secs())));
    std::fs::write(&path, r)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_user_and_tokens() {
        let s = redact("C:\\Users\\Ivan\\AppData\\x --accessToken abcdef123456789 Bearer ABCDEFGH12345 -Dapi.token=SECRETVALUE1");
        assert!(!s.contains("SECRETVALUE1"), "{s}");
        assert!(!s.contains("Ivan") && !s.contains("abcdef123456789") && !s.contains("ABCDEFGH12345"), "{s}");
    }
}
