//! Резервные копии миров (zip): для сборок — папка `saves`, для серверов — мир, Нижний мир и Энд.
//! Копии лежат в `<данные лаунчера>/backups/<inst-ID | srv-ID>/`.
use crate::i18n::tr;
use crate::tf;
use crate::instance;
use crate::paths::Paths;
use crate::server;
use anyhow::{anyhow, bail, Context, Result};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Что копировать: (имя папки в архиве, путь).
pub type Sources = Vec<(String, PathBuf)>;

#[derive(Clone, Debug)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub file_name: String,
    pub size: u64,
    /// Время изменения файла, секунды с 1970 (UTC).
    pub modified: u64,
}

pub fn backups_dir(paths: &Paths, scope: &str) -> PathBuf {
    paths.root.join("backups").join(scope)
}

/// Миры сборки: вся папка `saves`.
pub fn instance_sources(paths: &Paths, id: &str) -> Sources {
    vec![("saves".into(), instance::game_dir(paths, id).join("saves"))]
}

/// Миры сервера: имя из `level-name` (по умолчанию `world`) плюс `_nether` и `_the_end` (Paper и др.).
pub fn server_sources(paths: &Paths, id: &str) -> Sources {
    let data = server::data_dir(paths, id);
    let level = server::read_properties(&data).into_iter().find(|(k, _)| k == "level-name").map(|(_, v)| v).filter(|v| !v.is_empty()).unwrap_or_else(|| "world".into());
    [level.clone(), format!("{level}_nether"), format!("{level}_the_end")].into_iter().map(|n| (n.clone(), data.join(&n))).collect()
}

/// Снимок папки модов сборки (для отката после неудачного обновления).
pub fn mods_sources(paths: &Paths, id: &str) -> Sources {
    vec![("mods".into(), instance::mods_dir(paths, id))]
}

/// Корень, относительно которого лежат папки из `Sources` (куда распаковывать при восстановлении).
pub fn instance_root(paths: &Paths, id: &str) -> PathBuf {
    instance::game_dir(paths, id)
}
pub fn server_root(paths: &Paths, id: &str) -> PathBuf {
    server::data_dir(paths, id)
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Дата из числа дней с 1970 (алгоритм Говарда Хиннанта).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// «20261204-210305» (UTC) — для имён файлов.
pub fn utc_stamp(secs: u64) -> String {
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// «04.12.2026 21:03» (UTC) — для показа.
pub fn utc_display(secs: u64) -> String {
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!("{d:02}.{m:02}.{y:04} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk_files(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

fn mtime_secs(p: &Path) -> u64 {
    p.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// Самое свежее изменение в папке; учитываются и папки (удаление файла меняет время папки).
fn newest_mtime(dir: &Path) -> u64 {
    let mut newest = mtime_secs(dir);
    let Ok(rd) = fs::read_dir(dir) else { return newest };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => newest = newest.max(newest_mtime(&p)),
            Ok(t) if t.is_file() => newest = newest.max(mtime_secs(&p)),
            _ => {}
        }
    }
    newest
}

/// Нужна ли новая копия: миры менялись после последней копии (и вообще есть).
pub fn needs_backup(dest_dir: &Path, sources: &Sources) -> bool {
    let newest = sources.iter().map(|(_, p)| newest_mtime(p)).max().unwrap_or(0);
    newest > 0 && newest > list_backups(dest_dir).first().map(|b| b.modified).unwrap_or(0)
}

fn clean_label(label: &str) -> String {
    let s: String = label.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    if s.is_empty() { "backup".into() } else { s }
}

/// Создаёт архив `<метка>-<дата UTC>.zip`. Файлы, которые не удалось прочитать, и `session.lock` пропускаются.
pub fn create_backup(dest_dir: &Path, label: &str, sources: &Sources) -> Result<BackupInfo> {
    let present: Vec<&(String, PathBuf)> = sources.iter().filter(|(_, p)| p.is_dir()).collect();
    if present.is_empty() {
        bail!("{}", tr("нет миров для копирования"));
    }
    fs::create_dir_all(dest_dir)?;
    let base = format!("{}-{}", clean_label(label), utc_stamp(now_secs()));
    let mut path = dest_dir.join(format!("{base}.zip"));
    let mut n = 1;
    while path.exists() {
        path = dest_dir.join(format!("{base}-{n}.zip"));
        n += 1;
    }
    let part = path.with_extension("part");
    let result = (|| -> Result<()> {
        let mut zw = ZipWriter::new(File::create(&part)?);
        // jar-файлы уже сжаты: снимок папки модов пишем без сжатия — это в разы быстрее
        let method = if present.iter().all(|(n, _)| n == "mods") { CompressionMethod::Stored } else { CompressionMethod::Deflated };
        let opts = SimpleFileOptions::default().compression_method(method).large_file(true);
        for (name, root) in &present {
            let mut files = Vec::new();
            walk_files(root, &mut files);
            for f in files {
                if f.file_name().map(|n| n == "session.lock").unwrap_or(false) {
                    continue;
                }
                let Ok(mut src) = File::open(&f) else { continue };
                let rel = f.strip_prefix(root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
                zw.start_file(format!("{name}/{rel}"), opts)?;
                // ошибка чтения/записи — копия неполная, поэтому её не оставляем
                io::copy(&mut src, &mut zw).with_context(|| tf!("не удалось скопировать {}", f.display()))?;
            }
        }
        zw.finish()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, &path)?;
    info_for(&path).ok_or_else(|| anyhow!("{}", tr("копия не создалась")))
}

fn info_for(p: &Path) -> Option<BackupInfo> {
    let m = p.metadata().ok()?;
    Some(BackupInfo {
        path: p.to_path_buf(),
        file_name: p.file_name()?.to_string_lossy().to_string(),
        size: m.len(),
        modified: m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs(),
    })
}

/// Копии в папке, новые первыми.
pub fn list_backups(dir: &Path) -> Vec<BackupInfo> {
    let mut v: Vec<BackupInfo> = fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().map(|e| e == "zip").unwrap_or(false)).filter_map(|p| info_for(&p)).collect())
        .unwrap_or_default();
    v.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.file_name.cmp(&a.file_name)));
    v
}

pub fn delete_backup(b: &BackupInfo) -> Result<()> {
    fs::remove_file(&b.path).with_context(|| tf!("не удалось удалить {}", b.file_name))
}

/// Оставляет `keep` самых новых копий, остальные удаляет. Возвращает, сколько удалено.
pub fn prune(dir: &Path, keep: usize) -> usize {
    list_backups(dir).into_iter().skip(keep.max(1)).filter(|b| delete_backup(b).is_ok()).count()
}

/// Автокопия перед запуском: делается, только если миры менялись после последней копии; старые удаляются.
/// Возвращает `true`, если копия создана.
pub fn auto_backup(dest_dir: &Path, sources: &Sources, keep: usize) -> Result<bool> {
    if !needs_backup(dest_dir, sources) {
        return Ok(false);
    }
    create_backup(dest_dir, "auto", sources)?;
    prune(dest_dir, keep);
    Ok(true)
}

/// Восстановление: перед заменой делается копия текущего состояния («before-restore»).
/// Папки, которые есть в архиве, заменяются целиком; остальное не трогается.
pub fn restore_backup(zip_path: &Path, target_root: &Path, safety_dir: &Path, sources: &Sources) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(zip_path)?)?;
    let mut tops = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        let Some(p) = f.enclosed_name() else { bail!("{}", tf!("в архиве небезопасный путь: {}", String::from_utf8_lossy(f.name_raw()))) };
        if let Some(first) = p.components().next() {
            tops.insert(first.as_os_str().to_string_lossy().to_string());
        }
    }
    if tops.is_empty() {
        bail!("{}", tr("архив пуст"));
    }
    if sources.iter().any(|(_, p)| p.is_dir()) {
        create_backup(safety_dir, "before-restore", sources)?;
    }
    for t in &tops {
        let d = target_root.join(t);
        if d.is_dir() {
            fs::remove_dir_all(&d).with_context(|| tf!("не удалось заменить {} (закрыта ли игра/сервер?)", t))?;
        }
    }
    fs::create_dir_all(target_root)?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = target_root.join(rel);
        if f.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(d) = out.parent() {
                fs::create_dir_all(d)?;
            }
            io::copy(&mut f, &mut File::create(&out)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ferrum-bk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn dates() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(1_796_418_185), "20261204-210305");
        assert_eq!(utc_display(1_796_418_185), "04.12.2026 21:03");
        assert_eq!(utc_stamp(951_782_400), "20000229-000000"); // високосный день
    }

    #[test]
    fn backup_roundtrip_and_prune() {
        let root = tmp("rt");
        let game = root.join("game");
        let w = game.join("saves/World1");
        fs::create_dir_all(w.join("region")).unwrap();
        fs::write(w.join("level.dat"), b"LEVEL").unwrap();
        fs::write(w.join("region/r.0.0.mca"), vec![7u8; 5000]).unwrap();
        fs::write(w.join("session.lock"), b"lock").unwrap();
        let sources: Sources = vec![("saves".into(), game.join("saves")), ("absent".into(), game.join("nope"))];
        let dest = root.join("backups");

        assert!(needs_backup(&dest, &sources));
        let b = create_backup(&dest, "manual", &sources).unwrap();
        assert!(b.file_name.starts_with("manual-") && b.size > 0);
        let mut za = ZipArchive::new(File::open(&b.path).unwrap()).unwrap();
        let names: Vec<String> = (0..za.len()).map(|i| String::from_utf8_lossy(za.by_index(i).unwrap().name_raw()).to_string()).collect();
        assert!(names.contains(&"saves/World1/level.dat".to_string()));
        assert!(!names.iter().any(|n| n.contains("session.lock")));
        assert!(!needs_backup(&dest, &sources), "после копии без изменений новая не нужна");

        // портим мир и восстанавливаем
        fs::write(w.join("level.dat"), b"BROKEN").unwrap();
        fs::write(w.join("extra.txt"), b"x").unwrap();
        restore_backup(&b.path, &game, &dest, &sources).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"LEVEL");
        assert!(!w.join("extra.txt").exists());
        assert_eq!(list_backups(&dest).len(), 2, "перед восстановлением сделана страховочная копия");
        assert!(list_backups(&dest).iter().any(|x| x.file_name.starts_with("before-restore-")));

        assert_eq!(prune(&dest, 1), 1);
        assert_eq!(list_backups(&dest).len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_unsafe_archive_and_missing_worlds() {
        let root = tmp("bad");
        assert!(create_backup(&root.join("b"), "x", &vec![("w".into(), root.join("none"))]).is_err());
        let evil = root.join("evil.zip");
        let mut zw = ZipWriter::new(File::create(&evil).unwrap());
        zw.start_file("../escape.txt", SimpleFileOptions::default()).unwrap();
        io::Write::write_all(&mut zw, b"x").unwrap();
        zw.finish().unwrap();
        assert!(restore_backup(&evil, &root.join("target"), &root.join("safe"), &vec![]).is_err());
        assert!(!root.join("escape.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn server_level_name() {
        let root = tmp("srv");
        let paths = Paths::at(&root);
        let data = server::data_dir(&paths, "s1");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("server.properties"), "level-name=Мир\nmotd=x\n").unwrap();
        let s = server_sources(&paths, "s1");
        assert_eq!(s.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["Мир", "Мир_nether", "Мир_the_end"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mods_snapshot_roundtrip() {
        let base = tmp("modsnap");
        let game = base.join("game");
        fs::create_dir_all(game.join("mods")).unwrap();
        fs::write(game.join("mods/a.jar"), b"old").unwrap();
        let src: Sources = vec![("mods".into(), game.join("mods"))];
        let b = create_backup(&base.join("dest"), "before-update", &src).unwrap();
        fs::write(game.join("mods/a.jar"), b"new").unwrap();
        fs::write(game.join("mods/b.jar"), b"extra").unwrap();
        restore_backup(&b.path, &game, &base.join("dest"), &src).unwrap();
        assert_eq!(fs::read(game.join("mods/a.jar")).unwrap(), b"old");
        assert!(!game.join("mods/b.jar").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
