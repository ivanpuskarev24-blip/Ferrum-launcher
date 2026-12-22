use super::Action;
use crate::mods::scan::set_enabled;
use crate::mods::Side;
use crate::util::split_args;
use std::collections::HashMap;
use std::path::Path;
use crate::tf;

/// Настройки, которые докторы могут менять; вызывающий код переносит их в Instance / ServerEntry и сохраняет.
#[derive(Clone, Debug, Default)]
pub struct RepairSettings {
    pub memory_mb: u32,
    /// Запрошенная версия Java (путь подбирается вызывающим кодом).
    pub java_major: Option<u32>,
    pub jvm_args: String,
    pub overrides: HashMap<String, Side>,
}

#[derive(Clone, Debug, Default)]
pub struct ApplyReport {
    pub done: Vec<String>,
    /// Нужен интернет/магазин — выполняет вызывающий код.
    pub pending: Vec<Action>,
    pub advice: Vec<String>,
    pub errors: Vec<String>,
}

fn join_args(v: &[String]) -> String {
    v.iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Выполняет локальные действия. Всё необратимое заменено переименованием (`.disabled`, `.ferrum-bak`).
pub fn apply_local(
    actions: &[Action],
    mods_dir: &Path,
    config_dir: &Path,
    settings: &mut RepairSettings,
) -> ApplyReport {
    let mut r = ApplyReport::default();
    for a in actions {
        match a {
            Action::DisableMod { file_name, why } => {
                let p = mods_dir.join(file_name);
                if p.exists() {
                    match set_enabled(&p, false) {
                        Ok(_) => r.done.push(tf!("Отключён мод {} ({})", file_name, why)),
                        Err(e) => r.errors.push(format!("{file_name}: {e}")),
                    }
                }
            }
            Action::MarkClientOnly { file_name } => {
                settings.overrides.insert(file_name.clone(), Side::Client);
                let p = mods_dir.join(file_name);
                if p.exists() {
                    if let Err(e) = std::fs::remove_file(&p) {
                        r.errors.push(format!("{file_name}: {e}"));
                        continue;
                    }
                }
                r.done.push(tf!("{} помечен как клиентский и убран с сервера", file_name));
            }
            Action::SetMemory { mb } => {
                settings.memory_mb = *mb;
                r.done.push(tf!("Память: {} МБ", mb));
            }
            Action::UseJava { major } => {
                settings.java_major = Some(*major);
                r.done.push(tf!("Будет использована Java {}", major));
            }
            Action::RemoveJvmArg { arg } => {
                let kept: Vec<String> = split_args(&settings.jvm_args).into_iter().filter(|t| !t.contains(arg.as_str())).collect();
                settings.jvm_args = join_args(&kept);
                r.done.push(tf!("Из аргументов JVM убран параметр «{}»", arg));
            }
            Action::ResetConfig { file } => {
                let p = config_dir.join(file);
                if p.exists() {
                    let bak = crate::util::with_suffix(&p, ".ferrum-bak");
                    match std::fs::rename(&p, &bak) {
                        Ok(_) => r.done.push(tf!("Конфиг {} сохранён как резервная копия, будет создан заново", file)),
                        Err(e) => r.errors.push(format!("{file}: {e}")),
                    }
                } else {
                    r.errors.push(tf!("Конфиг {} не найден в {}", file, config_dir.display()));
                }
            }
            Action::InstallDependency { .. } | Action::UpdateLoader { .. } => r.pending.push(a.clone()),
            Action::Advice { text } => r.advice.push(text.clone()),
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_actions() {
        let base = std::env::temp_dir().join(format!("ferrum-test-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mods = base.join("mods");
        let cfg = base.join("config");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(mods.join("a.jar"), b"a").unwrap();
        std::fs::write(mods.join("c.jar"), b"c").unwrap();
        std::fs::write(cfg.join("x-common.toml"), b"broken").unwrap();

        let mut s = RepairSettings { memory_mb: 2048, jvm_args: "-XX:+UseG1GC -XX:+UseConcMarkSweepGC \"-Dfoo=a b\"".into(), ..Default::default() };
        let actions = vec![
            Action::DisableMod { file_name: "a.jar".into(), why: "t".into() },
            Action::MarkClientOnly { file_name: "c.jar".into() },
            Action::SetMemory { mb: 4096 },
            Action::UseJava { major: 21 },
            Action::RemoveJvmArg { arg: "UseConcMarkSweepGC".into() },
            Action::ResetConfig { file: "x-common.toml".into() },
            Action::InstallDependency { mod_id: "fabric-api".into(), required_by: None },
            Action::Advice { text: "совет".into() },
        ];
        let r = apply_local(&actions, &mods, &cfg, &mut s);
        assert!(mods.join("a.jar.disabled").exists() && !mods.join("a.jar").exists());
        assert!(!mods.join("c.jar").exists());
        assert_eq!(s.overrides.get("c.jar"), Some(&Side::Client));
        assert_eq!((s.memory_mb, s.java_major), (4096, Some(21)));
        assert_eq!(s.jvm_args, "-XX:+UseG1GC \"-Dfoo=a b\"");
        assert!(cfg.join("x-common.toml.ferrum-bak").exists());
        assert_eq!(r.pending.len(), 1);
        assert_eq!(r.advice, vec!["совет"]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let _ = std::fs::remove_dir_all(&base);
    }
}
