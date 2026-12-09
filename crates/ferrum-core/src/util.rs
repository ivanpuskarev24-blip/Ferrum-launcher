use anyhow::{Context, Result};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "Fabric 1.20.1!" -> "fabric-1-20-1". Пустой результат заменяется на `fallback`.
pub fn slugify(name: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

/// Maven-координаты -> относительный путь: `group:artifact:version[:classifier][@ext]`.
pub fn maven_path(name: &str) -> Option<String> {
    let (coords, ext) = match name.split_once('@') {
        Some((c, e)) => (c, e),
        None => (name, "jar"),
    };
    let parts: Vec<&str> = coords.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let (group, artifact, version) = (parts[0], parts[1], parts[2]);
    let file = match parts.get(3) {
        Some(cl) => format!("{artifact}-{version}-{cl}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    Some(format!("{}/{artifact}/{version}/{file}", group.replace('.', "/")))
}

/// Разбор строки аргументов с учётом кавычек: `-Xmx2G "-Dfoo=a b"`.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut has = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_q = !in_q;
                has = true;
            }
            c if c.is_whitespace() && !in_q => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Безопасная распаковка zip (защита от zip-slip через `enclosed_name`).
pub fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    extract_zip_with_progress(archive, dest, None)
}

/// То же с прогрессом: «файлов распаковано N из M».
pub fn extract_zip_with_progress(archive: &Path, dest: &Path, progress: Option<&crate::progress::SharedProgress>) -> Result<()> {
    let file = fs::File::open(archive).with_context(|| crate::tf!("открытие {}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(io::BufReader::new(file))?;
    if let Some(p) = progress {
        p.add_files(zip.len() as u64);
    }
    for i in 0..zip.len() {
        if let Some(p) = progress {
            if i > 0 {
                p.file_done();
            }
        }
        let mut entry = zip.by_index(i)?;
        let rel: PathBuf = match entry.enclosed_name() {
            Some(p) => p.to_path_buf(),
            None => continue,
        };
        let out = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(p) = out.parent() {
            fs::create_dir_all(p)?;
        }
        let mut f = fs::File::create(&out)?;
        io::copy(&mut entry, &mut f)?;
    }
    if let Some(p) = progress {
        p.file_done();
    }
    Ok(())
}

pub fn bytes_contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Путь `.../name.ext.tmp-suffix` без потери исходного расширения.
/// Записывает файл атомарно (во временный файл, затем переименование): сбой посреди записи не портит старую копию.
/// На Unix доступ только владельцу (файлы с токенами и настройками).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = with_suffix(path, ".tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)
}

pub fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug() {
        assert_eq!(slugify("Fabric 1.20.1!", "x"), "fabric-1-20-1");
        assert_eq!(slugify("Мой мир", "instance"), "instance");
    }

    #[test]
    fn maven() {
        assert_eq!(
            maven_path("net.fabricmc:fabric-loader:0.15.11").unwrap(),
            "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar"
        );
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.3:natives-windows").unwrap(),
            "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-windows.jar"
        );
        assert_eq!(
            maven_path("net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10:universal@zip").unwrap(),
            "net/minecraftforge/forge/1.7.10-10.13.4.1614-1.7.10/forge-1.7.10-10.13.4.1614-1.7.10-universal.zip"
        );
        assert!(maven_path("broken").is_none());
    }

    #[test]
    fn args() {
        assert_eq!(split_args("-Xmx2G  \"-Dfoo=a b\" -X"), vec!["-Xmx2G", "-Dfoo=a b", "-X"]);
        assert!(split_args("   ").is_empty());
    }
}
