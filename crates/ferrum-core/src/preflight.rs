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
    fn warns_on_too_little_or_too_much_memory() {
        assert!(!memory_warnings(2048, 150, Loader::Forge, 16384).is_empty());
        assert!(memory_warnings(8192, 150, Loader::Forge, 16384).is_empty());
        assert!(!memory_warnings(20000, 10, Loader::Fabric, 14000).is_empty());
        assert!(memory_warnings(2048, 0, Loader::Vanilla, 16384).is_empty());
    }
}
