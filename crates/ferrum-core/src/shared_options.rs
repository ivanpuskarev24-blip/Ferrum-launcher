//! Общие настройки игры (графика, управление, язык Minecraft) для всех сборок.
//! Файлы `options.txt` и т.п. хранятся в одном месте и подставляются в новые сборки, чтобы не настраивать всё заново.
use crate::paths::Paths;
use std::path::{Path, PathBuf};

const FILES: [&str; 3] = ["options.txt", "optionsof.txt", "optionsshaders.txt"];

/// До 1.13 управление хранится в другом формате (коды клавиш LWJGL2), поэтому «старые» и «новые» версии не смешиваем.
fn era(mc: &str) -> &'static str {
    match mc.split('.').nth(1).and_then(|m| m.parse::<u32>().ok()) {
        Some(minor) if minor < 13 => "legacy",
        _ => "modern",
    }
}

pub fn shared_dir(paths: &Paths, mc: &str) -> PathBuf {
    paths.root.join("shared-settings").join(era(mc))
}

/// Сохраняет настройки сборки как общие. Возвращает число скопированных файлов.
pub fn save(paths: &Paths, game_dir: &Path, mc: &str) -> usize {
    let dir = shared_dir(paths, mc);
    if std::fs::create_dir_all(&dir).is_err() {
        return 0;
    }
    FILES.iter().filter(|f| game_dir.join(f).is_file() && std::fs::copy(game_dir.join(f), dir.join(f)).is_ok()).count()
}

/// Применяет общие настройки к сборке. `overwrite = false` — только недостающие файлы (новая сборка).
pub fn apply(paths: &Paths, game_dir: &Path, mc: &str, overwrite: bool) -> usize {
    let dir = shared_dir(paths, mc);
    let _ = std::fs::create_dir_all(game_dir);
    FILES
        .iter()
        .filter(|f| dir.join(f).is_file() && (overwrite || !game_dir.join(f).exists()) && std::fs::copy(dir.join(f), game_dir.join(f)).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_options_roundtrip_by_era() {
        let base = std::env::temp_dir().join(format!("ferrum-shared-{}", std::process::id()));
        let paths = Paths::at(base.join("root"));
        let (a, b, c) = (base.join("a"), base.join("b"), base.join("c"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("options.txt"), "lang:ru_ru\nfov:1.0").unwrap();
        assert_eq!(save(&paths, &a, "1.20.1"), 1);
        assert_eq!(apply(&paths, &b, "1.21.1", false), 1); // та же эпоха
        assert_eq!(std::fs::read_to_string(b.join("options.txt")).unwrap(), "lang:ru_ru\nfov:1.0");
        assert_eq!(apply(&paths, &c, "1.7.10", false), 0); // старая эпоха — свои настройки
        assert_eq!(apply(&paths, &b, "1.20.1", false), 0); // не перезаписываем без overwrite
        assert_eq!(apply(&paths, &b, "1.20.1", true), 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
