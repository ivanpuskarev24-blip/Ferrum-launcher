//! Поиск мода, который ломает запуск, методом половинного деления: лаунчер отключает половину подозреваемых,
//! пользователь запускает игру и отвечает, вылетела ли она. Каждый ответ сокращает круг подозреваемых вдвое.
//! Моды, от которых зависят другие (библиотеки), остаются включёнными, чтобы не плодить побочные ошибки.
use crate::mods::scan::{self, ModInfo};
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Идёт деление: часть подозреваемых отключена, ждём ответ.
    Splitting,
    /// Остался один подозреваемый: он отключён, проверяем, пропал ли вылет.
    Verifying,
    /// Готово: виновник найден и подтверждён.
    Found(String),
    /// Вылет не связан с одним модом (или виноват отключённый ранее мод/библиотека).
    Inconclusive,
}

#[derive(Clone, Debug)]
pub struct Bisect {
    pub mods_dir: PathBuf,
    /// Все моды, включённые на старте (по именам `.jar`).
    pub all: Vec<String>,
    pub suspects: Vec<String>,
    pub disabled: Vec<String>,
    pub step: u32,
    pub phase: Phase,
}

fn set(dir: &Path, name: &str, enabled: bool) -> Result<()> {
    let (on, off) = (dir.join(name), dir.join(format!("{name}.disabled")));
    if enabled && off.exists() {
        scan::set_enabled(&off, true)?;
    } else if !enabled && on.exists() {
        scan::set_enabled(&on, false)?;
    }
    Ok(())
}

/// Идентификаторы, которые мод «требует», но это не моды (игра, загрузчик, Java).
fn is_builtin(id: &str) -> bool {
    matches!(id, "minecraft" | "forge" | "neoforge" | "fabricloader" | "fabric-loader" | "quilt_loader" | "java" | "fml" | "javafml" | "mcp" | "fabric" | "quilt")
}

/// Чистая часть: из списка модов выбирает подозреваемых (не библиотеки) и «всегда включённые».
pub fn split_suspects(mods: &[ModInfo]) -> (Vec<String>, Vec<String>) {
    let needed: std::collections::HashSet<String> = mods.iter().filter(|m| m.enabled).flat_map(|m| m.depends.iter().map(|d| d.to_lowercase())).filter(|d| !is_builtin(d)).collect();
    let (mut sus, mut keep) = (Vec::new(), Vec::new());
    for m in mods.iter().filter(|m| m.enabled) {
        let is_lib = m.mod_id.as_ref().map(|id| needed.contains(&id.to_lowercase())).unwrap_or(false);
        if is_lib { keep.push(m.file_name.clone()) } else { sus.push(m.file_name.clone()) }
    }
    (sus, keep)
}

impl Bisect {
    pub fn start(mods_dir: &Path) -> Result<Bisect> {
        let mods = scan::scan_dir(mods_dir);
        let all: Vec<String> = mods.iter().filter(|m| m.enabled).map(|m| m.file_name.clone()).collect();
        let (suspects, _) = split_suspects(&mods);
        let mut b = Bisect { mods_dir: mods_dir.to_path_buf(), all, suspects, disabled: Vec::new(), step: 0, phase: Phase::Splitting };
        if b.suspects.is_empty() {
            b.phase = Phase::Inconclusive;
            return Ok(b);
        }
        if b.suspects.len() == 1 {
            b.begin_verify()?;
        } else {
            b.apply_split()?;
        }
        Ok(b)
    }

    fn restore_all(&mut self) -> Result<()> {
        for n in &self.all {
            set(&self.mods_dir, n, true)?;
        }
        self.disabled.clear();
        Ok(())
    }

    fn apply_split(&mut self) -> Result<()> {
        self.restore_all()?;
        let mid = self.suspects.len() / 2;
        let off: Vec<String> = self.suspects[..mid].to_vec();
        for n in &off {
            set(&self.mods_dir, n, false)?;
        }
        self.disabled = off;
        self.step += 1;
        self.phase = Phase::Splitting;
        Ok(())
    }

    fn begin_verify(&mut self) -> Result<()> {
        self.restore_all()?;
        let n = self.suspects[0].clone();
        set(&self.mods_dir, &n, false)?;
        self.disabled = vec![n];
        self.step += 1;
        self.phase = Phase::Verifying;
        Ok(())
    }

    /// Ответ пользователя: вылетела ли игра при текущем наборе модов.
    pub fn answer(&mut self, crashed: bool) -> Result<()> {
        match self.phase.clone() {
            Phase::Splitting => {
                let mid = self.suspects.len() / 2;
                // вылет остался → виновник среди оставшихся включёнными; игра запустилась → среди отключённых
                self.suspects = if crashed { self.suspects[mid..].to_vec() } else { self.suspects[..mid].to_vec() };
                if self.suspects.len() == 1 {
                    self.begin_verify()?;
                } else {
                    self.apply_split()?;
                }
            }
            Phase::Verifying => {
                if crashed {
                    self.restore_all()?;
                    self.phase = Phase::Inconclusive;
                } else {
                    let n = self.suspects[0].clone();
                    self.phase = Phase::Found(n);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Закончить: вернуть все моды; виновника оставить отключённым, если `keep_off`.
    pub fn finish(&mut self, keep_off: bool) -> Result<()> {
        self.restore_all()?;
        if let (true, Phase::Found(n)) = (keep_off, &self.phase) {
            set(&self.mods_dir, n, false)?;
        }
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<()> {
        self.restore_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(n: usize) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ferrum-bisect-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..n {
            std::fs::write(d.join(format!("m{i}.jar")), b"x").unwrap();
        }
        d
    }

    #[test]
    fn finds_the_culprit() {
        for (n, bad) in [(8usize, 5usize), (11, 0), (11, 10), (2, 1), (1, 0)] {
            let d = setup(n);
            let culprit = format!("m{bad}.jar");
            let mut b = Bisect::start(&d).unwrap();
            for _ in 0..20 {
                if matches!(b.phase, Phase::Found(_) | Phase::Inconclusive) {
                    break;
                }
                // «вылет», пока виновник включён
                let crashed = !b.disabled.contains(&culprit);
                b.answer(crashed).unwrap();
            }
            assert_eq!(b.phase, Phase::Found(culprit.clone()), "n={n} bad={bad}");
            b.finish(true).unwrap();
            assert!(d.join(format!("{culprit}.disabled")).exists());
            assert_eq!(std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".jar")).count(), n - 1);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn cancel_restores_everything() {
        let d = setup(6);
        let mut b = Bisect::start(&d).unwrap();
        assert!(!b.disabled.is_empty());
        b.cancel().unwrap();
        assert_eq!(std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".jar")).count(), 6);
        let _ = std::fs::remove_dir_all(&d);
    }
}
