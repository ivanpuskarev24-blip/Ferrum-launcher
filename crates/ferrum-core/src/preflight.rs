//! Проверка перед запуском игры: заметные заранее проблемы с памятью и Java.
//! Предупреждения показываются в логе игры; запуск они не блокируют.
use crate::i18n::tr;
use crate::instance::{self, Instance};
use crate::java;
use crate::play::{max_memory_mb, recommend_memory_mb, Core};
use crate::tf;
use std::path::Path;

/// Сколько `.jar` (включённых модов) лежит в папке.
fn count_mods(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".jar")).count())
        .unwrap_or(0)
}

/// Архив — шейдерпак, а не ресурспак: внутри есть `shaders/` и нет `assets/`.
fn is_shader_zip(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else { return false };
    let Ok(z) = zip::ZipArchive::new(f) else { return false };
    let mut shaders = false;
    for n in z.file_names() {
        let Ok(n) = n else { continue };
        if n.starts_with("assets/") {
            return false;
        }
        shaders |= n.starts_with("shaders/");
    }
    shaders
}

/// Переносит шейдерпаки, по ошибке лежащие в resourcepacks. Возвращает имена перенесённых.
fn move_misplaced_shaders(game: &Path) -> Vec<String> {
    let mut moved = Vec::new();
    let Ok(rd) = std::fs::read_dir(game.join("resourcepacks")) else { return moved };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.to_lowercase().ends_with(".zip") || !is_shader_zip(&e.path()) {
            continue;
        }
        let dest = game.join("shaderpacks").join(&name);
        if !dest.exists() && std::fs::create_dir_all(game.join("shaderpacks")).is_ok() && std::fs::rename(e.path(), dest).is_ok() {
            moved.push(name);
        }
    }
    moved
}

/// Есть мод для шейдеров (Oculus/Iris), но ни одного шейдерпака.
fn shader_loader_without_packs(game: &Path) -> bool {
    let has_loader = std::fs::read_dir(game.join("mods")).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.ends_with(".jar") && (n.starts_with("oculus") || n.starts_with("iris"))
        })
    });
    has_loader && std::fs::read_dir(game.join("shaderpacks")).map_or(true, |mut rd| rd.next().is_none())
}

/// Чистая логика проверки памяти (вынесена ради тестов).
pub fn memory_warnings(mem_mb: u32, mods: usize, loader: crate::loaders::Loader, max_mb: u32) -> Vec<String> {
    let mut out = Vec::new();
    let want = recommend_memory_mb(mods, loader, max_mb);
    if mods > 0 && mem_mb * 4 < want * 3 {
        out.push(tf!("Выделено {} МБ памяти, а для {} модов рекомендуется около {} МБ — игра может вылететь или тормозить.", mem_mb, mods, want));
    }
    if mem_mb > max_mb {
        out.push(tf!("Выделено {} МБ — это почти вся память компьютера (безопасный предел {} МБ). Уменьшите значение, иначе система начнёт тормозить.", mem_mb, max_mb));
    }
    out
}

impl Core {
    pub fn preflight(&self, inst: &Instance) -> Vec<String> {
        let mut out = Vec::new();
        let mods = count_mods(&instance::mods_dir(&self.paths, &inst.id));
        let game = instance::game_dir(&self.paths, &inst.id);
        let moved = move_misplaced_shaders(&game);
        if !moved.is_empty() {
            out.push(tf!("Шейдеры лежали в папке ресурспаков, перенёс в shaderpacks: {}. Выберите их в настройках видео.", moved.join(", ")));
        }
        if shader_loader_without_packs(&game) {
            out.push(tr("В сборке есть мод для шейдеров (Oculus/Iris), но самих шейдеров нет. Скачайте шейдерпак: «Магазин» → «Шейдеры».").to_string());
        }
        let mem = inst.memory_mb.unwrap_or(self.config.default_memory_mb);
        out.extend(memory_warnings(mem, mods, inst.loader, max_memory_mb()));
        if let Some(req) = self.required_java_local(&inst.version_id) {
            let own = inst.java_path.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(self.config.java_path.as_str());
            if !own.trim().is_empty() {
                match java::probe(Path::new(own.trim())) {
                    Some(j) if j.major < req => out.push(tf!("Для этой версии игры нужна Java {}, а указана Java {}. Очистите «Путь к Java» — лаунчер подберёт нужную сам.", req, j.major)),
                    None => out.push(tf!("Указанная Java не запускается: {}. Очистите «Путь к Java» в настройках.", own)),
                    _ => {}
                }
            }
        }
        if let Some(a) = inst.jvm_args.as_deref() {
            let l = a.to_lowercase();
            if l.contains("-xmx") || l.contains("-xms") {
                out.push(tr("В JVM-аргументах сборки заданы -Xmx/-Xms: они конфликтуют с настройкой памяти лаунчера. Уберите их из аргументов.").to_string());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loaders::Loader;

    #[test]
    fn moves_shader_zip_out_of_resourcepacks() {
        let game = std::env::temp_dir().join(format!("ferrum-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(game.join("resourcepacks")).unwrap();
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods").join("oculus-1.0.jar"), "").unwrap();
        assert!(shader_loader_without_packs(&game));
        for (name, entry) in [("s.zip", "shaders/final.fsh"), ("r.zip", "assets/minecraft/x.png")] {
            let mut z = zip::ZipWriter::new(std::fs::File::create(game.join("resourcepacks").join(name)).unwrap());
            z.start_file(entry, zip::write::SimpleFileOptions::default()).unwrap();
            z.finish().unwrap();
        }
        assert_eq!(move_misplaced_shaders(&game), vec!["s.zip"]);
        assert!(game.join("shaderpacks").join("s.zip").exists() && game.join("resourcepacks").join("r.zip").exists());
        assert!(!shader_loader_without_packs(&game));
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn warns_on_too_little_or_too_much_memory() {
        assert!(!memory_warnings(2048, 150, Loader::Forge, 16384).is_empty());
        assert!(memory_warnings(8192, 150, Loader::Forge, 16384).is_empty());
        assert!(!memory_warnings(20000, 10, Loader::Fabric, 14000).is_empty());
        assert!(memory_warnings(2048, 0, Loader::Vanilla, 16384).is_empty());
    }
}
