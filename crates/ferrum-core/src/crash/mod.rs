//! «Краш-доктор»: читает логи/крэш-репорты, находит причину и предлагает (или сразу делает) исправление.
//! Правила основаны на типовых форматах логов Fabric/Forge/NeoForge/JVM и легко расширяются.
pub mod analyze;
pub mod apply;
pub mod online;

pub use analyze::{analyze, suspects};
pub use apply::{apply_local, ApplyReport, RepairSettings};

use crate::loaders::Loader;
use crate::mods::scan::ModInfo;
use std::path::Path;
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GameSide {
    Client,
    Server,
}

#[derive(Clone, Debug)]
pub struct CrashContext {
    pub side: GameSide,
    pub mc_version: String,
    pub loader: Loader,
    pub java_major: Option<u32>,
    pub required_java: Option<u32>,
    pub memory_mb: u32,
    /// Верхняя граница, которую разумно выделять (физическая память минус запас).
    pub max_memory_mb: u32,
    pub mods: Vec<ModInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct CrashInput {
    pub log: String,
    pub crash_report: Option<String>,
    pub hs_err: Option<String>,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Отключить мод (`.jar` → `.jar.disabled`).
    DisableMod { file_name: String, why: String },
    /// Серверный краш из-за клиентского мода: убрать с сервера и запомнить, что мод клиентский.
    MarkClientOnly { file_name: String },
    /// Найти и поставить мод-зависимость через магазин (выполняет вызывающий код).
    InstallDependency { mod_id: String, required_by: Option<String> },
    SetMemory { mb: u32 },
    UseJava { major: u32 },
    /// Обновить версию загрузчика сборки (`None` — до последней для этой версии игры). Выполняет `repair_instance`.
    UpdateLoader { to: Option<String> },
    RemoveJvmArg { arg: String },
    /// Переименовать битый конфиг, чтобы мод создал новый.
    ResetConfig { file: String },
    /// Совет пользователю — автоматически сделать нельзя.
    Advice { text: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub id: &'static str,
    pub title: String,
    pub details: String,
    pub confidence: Confidence,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, Default)]
pub struct RepairPlan {
    pub findings: Vec<Finding>,
}

impl RepairPlan {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    fn collect(&self, only_high: bool) -> Vec<Action> {
        let mut out: Vec<Action> = Vec::new();
        for f in &self.findings {
            if only_high && f.confidence != Confidence::High {
                continue;
            }
            for a in &f.actions {
                if !matches!(a, Action::Advice { .. }) && !out.contains(a) {
                    out.push(a.clone());
                }
            }
        }
        out
    }

    /// Действия, которые безопасно выполнить без дополнительных вопросов (уверенность High).
    pub fn auto_actions(&self) -> Vec<Action> {
        self.collect(true)
    }

    /// Все исполнимые действия (включая менее уверенные) — по подтверждению пользователя.
    pub fn all_actions(&self) -> Vec<Action> {
        self.collect(false)
    }

    pub fn advice(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in &self.findings {
            for a in &f.actions {
                if let Action::Advice { text } = a {
                    if !out.contains(text) {
                        out.push(text.clone());
                    }
                }
            }
        }
        out
    }
}

fn recent(path: &Path, max_age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|d| d <= max_age)
        .unwrap_or(false)
}

fn newest_matching(dir: &Path, prefix: &str, suffix: &str, max_age: Duration) -> Option<std::path::PathBuf> {
    let mut best: Option<(SystemTime, std::path::PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with(prefix) || !name.ends_with(suffix) {
            continue;
        }
        let p = e.path();
        if !recent(&p, max_age) {
            continue;
        }
        let t = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().map(|b| t > b.0).unwrap_or(true) {
            best = Some((t, p));
        }
    }
    best.map(|b| b.1)
}

fn tail(text: &str, lines: usize) -> String {
    let v: Vec<&str> = text.lines().collect();
    let start = v.len().saturating_sub(lines);
    v[start..].join("\n")
}

/// Собирает материалы для анализа из папки игры/сервера: свежий crash-report, хвост логов, hs_err_pid*.log
/// и то, что игра вывела в консоль (`console`): ошибки запуска Java и загрузчика часто не попадают в latest.log.
pub fn collect_inputs(game_dir: &Path, exit_code: Option<i32>, console: &str) -> CrashInput {
    let age = Duration::from_secs(30 * 60);
    let logs = game_dir.join("logs");
    // старые Forge (1.7.10–1.12) пишут не в latest.log, а в fml-client-latest.log / ForgeModLoader-client-0.log
    let mut log = String::new();
    for p in [logs.join("latest.log"), logs.join("fml-client-latest.log"), logs.join("fml-server-latest.log"), game_dir.join("ForgeModLoader-client-0.log"), game_dir.join("ForgeModLoader-server-0.log")] {
        if let Ok(s) = std::fs::read_to_string(&p) {
            if !s.trim().is_empty() {
                log = tail(&s, 3000);
                break;
            }
        }
    }
    if !console.trim().is_empty() {
        if !log.is_empty() {
            log.push('\n');
        }
        log.push_str(&tail(console, 1500));
    }
    let crash_report = newest_matching(&game_dir.join("crash-reports"), "crash-", ".txt", age)
        .and_then(|p| std::fs::read_to_string(p).ok());
    let hs_err = newest_matching(game_dir, "hs_err_pid", ".log", age)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| tail(&s, 400));
    CrashInput { log, crash_report, hs_err, exit_code }
}

#[cfg(test)]
mod collect_tests {
    use super::*;

    #[test]
    fn old_forge_log_and_console_are_collected() {
        let dir = std::env::temp_dir().join(format!("ferrum-collect-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs").join("fml-client-latest.log"), "FML: loading mods\nCaused by: X").unwrap();
        let inp = collect_inputs(&dir, Some(1), "Error: Could not find or load main class foo");
        assert!(inp.log.contains("FML: loading mods") && inp.log.contains("Could not find or load main class"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
