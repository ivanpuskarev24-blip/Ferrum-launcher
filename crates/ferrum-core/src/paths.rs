use directories::ProjectDirs;
use std::path::PathBuf;

/// Все пути лаунчера. Корень: `FERRUM_HOME` → portable (`portable.txt` рядом с exe) → папка пользователя.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn discover() -> Self {
        if let Ok(p) = std::env::var("FERRUM_HOME") {
            return Self::at(p);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dir.join("portable.txt").exists() {
                    return Self::at(dir.join("ferrum-data"));
                }
            }
        }
        match ProjectDirs::from("dev", "Ferrum", "Ferrum") {
            Some(d) => {
                let legacy = d.data_dir().to_path_buf();
                // На Windows ProjectDirs даёт Ferrum\Ferrum\data — слишком глубоко. Новым установкам — просто Ferrum;
                // уже существующую папку не трогаем, чтобы не потерять сборки.
                if cfg!(windows) && !legacy.exists() {
                    if let Some(short) = legacy.parent().and_then(|p| p.parent()) {
                        return Self::at(short);
                    }
                }
                Self::at(legacy)
            }
            None => Self::at(".ferrum"),
        }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Paths { root: root.into() }
    }

    pub fn config_file(&self) -> PathBuf { self.root.join("config.json") }
    pub fn versions_dir(&self) -> PathBuf { self.root.join("versions") }
    pub fn libraries_dir(&self) -> PathBuf { self.root.join("libraries") }
    pub fn assets_dir(&self) -> PathBuf { self.root.join("assets") }
    pub fn runtimes_dir(&self) -> PathBuf { self.root.join("runtimes") }
    pub fn instances_dir(&self) -> PathBuf { self.root.join("instances") }
    pub fn servers_dir(&self) -> PathBuf { self.root.join("servers") }
    pub fn cache_dir(&self) -> PathBuf { self.root.join("cache") }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for d in [
            self.versions_dir(),
            self.libraries_dir(),
            self.assets_dir(),
            self.runtimes_dir(),
            self.instances_dir(),
            self.servers_dir(),
            self.cache_dir(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}
