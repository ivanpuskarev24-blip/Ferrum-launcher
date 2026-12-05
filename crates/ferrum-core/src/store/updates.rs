//! Обновления установленного: моды, плагины, ресурспаки и шейдеры.
//! Проверяются файлы, которые ставил лаунчер (запись в манифесте), а также файлы, добавленные вручную или
//! пришедшие со сборкой: Modrinth опознаёт их по хэшу, после чего для них заводится такая же запись.
use super::*;
use crate::mods::scan;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct UpdateItem {
    pub kind: ProjectKind,
    /// Имя файла (ключ в манифесте, без `.disabled`).
    pub key: String,
    pub title: String,
    pub source: Source,
    pub project_id: String,
    pub current_file_id: String,
    pub latest: StoreFile,
    /// Файл сейчас включён (отключённый после обновления остаётся отключённым).
    pub enabled: bool,
}

/// Новее ли лучшая версия установленной. Список — «новые первыми». Если установленной версии в списке нет
/// (автор убрал, другая версия игры), предлагается лучшая из доступных.
pub fn pick_update<'a>(installed: &str, files: &'a [StoreFile]) -> Option<&'a StoreFile> {
    let best = best_file(files)?;
    if best.file_id == installed {
        return None;
    }
    let best_pos = files.iter().position(|f| f.file_id == best.file_id)?;
    match files.iter().position(|f| f.file_id == installed) {
        Some(p) if p <= best_pos => None, // установленная версия новее или такая же
        _ => Some(best),
    }
}

fn is_content_file(name: &str) -> bool {
    let low = name.to_lowercase();
    let low = low.trim_end_matches(".disabled");
    low.ends_with(".jar") || low.ends_with(".zip")
}

fn source_from_id(s: &str) -> Option<Source> {
    match s {
        "modrinth" => Some(Source::Modrinth),
        "curseforge" => Some(Source::CurseForge),
        _ => None,
    }
}

impl Store {
    /// Опознаёт по хэшу (Modrinth) файлы папки, которых нет в манифесте, и добавляет записи. Возвращает, сколько опознано.
    pub async fn adopt_unknown(&self, dir: &Path, manifest: &mut ModsManifest) -> usize {
        let known: HashSet<String> = manifest.mods.keys().cloned().collect();
        let dir = dir.to_path_buf();
        let hashes: HashMap<String, String> = tokio::task::spawn_blocking(move || {
            let mut out = HashMap::new();
            let Ok(rd) = std::fs::read_dir(&dir) else { return out };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let key = name.trim_end_matches(".disabled").to_string();
                if known.contains(&key) || !e.path().is_file() || !is_content_file(&name) {
                    continue;
                }
                if let Ok(h) = http::file_sha1(&e.path()) {
                    out.insert(h, key);
                }
            }
            out
        })
        .await
        .unwrap_or_default();
        if hashes.is_empty() {
            return 0;
        }
        let list: Vec<String> = hashes.keys().cloned().collect();
        let Ok(found) = modrinth::identify(&self.http, &list).await else { return 0 };
        let mut n = 0;
        for (hash, (project_id, version_id)) in found {
            let Some(key) = hashes.get(&hash) else { continue };
            let title = key.rsplit_once('.').map(|(a, _)| a).unwrap_or(key).to_string();
            manifest.mods.insert(
                key.clone(),
                InstalledRecord { source: "modrinth".into(), project_id, file_id: version_id, slug: String::new(), title, client_side: None, server_side: None },
            );
            n += 1;
        }
        n
    }

    /// Ищет обновления для содержимого папки `ctx.mods_dir` (моды, плагины, ресурспаки или шейдеры — по `kind`).
    pub async fn check_updates(&self, kind: ProjectKind, ctx: &InstallCtx<'_>) -> Result<Vec<UpdateItem>> {
        let dir = ctx.mods_dir.to_path_buf();
        let mut manifest = ModsManifest::load(ctx.manifest_path);
        let adopted = self.adopt_unknown(&dir, &mut manifest).await;
        let before = manifest.mods.len();
        manifest.mods.retain(|k, _| dir.join(k).exists() || dir.join(format!("{k}.disabled")).exists());
        if adopted > 0 || manifest.mods.len() != before {
            manifest.save(ctx.manifest_path)?;
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(6));
        let mut set = tokio::task::JoinSet::new();
        for (key, rec) in manifest.mods.clone() {
            let Some(source) = source_from_id(&rec.source) else { continue };
            let (me, sem) = (self.clone(), sem.clone());
            let (mc, loader, core) = (ctx.mc_version.to_string(), ctx.loader, ctx.plugin_core);
            let enabled = dir.join(&key).exists();
            set.spawn(async move {
                let _p = sem.acquire().await.ok()?;
                let files = me.files_ex(source, &rec.project_id, Some(&mc), Some(loader), core).await.ok()?;
                let latest = pick_update(&rec.file_id, &files)?.clone();
                let stem = key.rsplit_once('.').map(|(a, _)| a).unwrap_or(&key).to_string();
                let mut title = rec.title.clone();
                if title.is_empty() || title == stem {
                    if let Ok(p) = me.project(source, &rec.project_id).await {
                        title = p.title;
                    }
                }
                Some(UpdateItem { kind, key, title, source, project_id: rec.project_id, current_file_id: rec.file_id, latest, enabled })
            });
        }
        let mut out = Vec::new();
        while let Some(r) = set.join_next().await {
            if let Ok(Some(item)) = r {
                out.push(item);
            }
        }
        out.sort_by_key(|i| i.title.to_lowercase());
        Ok(out)
    }

    /// Ставит новую версию вместо старой (с обязательными зависимостями); отключённый файл остаётся отключённым.
    pub async fn apply_update(&self, item: &UpdateItem, ctx: &InstallCtx<'_>, progress: &SharedProgress) -> Result<InstallResult> {
        let res = self.install_mod_file(&item.latest, ctx, true, progress).await?;
        if res.installed.is_empty() {
            return Ok(res); // автор запретил скачивание — старый файл не тронут
        }
        let stale = ctx.mods_dir.join(format!("{}.disabled", item.key));
        if stale.exists() && item.latest.file_name != item.key {
            let _ = std::fs::remove_file(stale);
        }
        if !item.enabled {
            let new = ctx.mods_dir.join(&item.latest.file_name);
            if new.exists() {
                let _ = scan::set_enabled(&new, false);
            }
        }
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: &str, release: u8) -> StoreFile {
        StoreFile {
            source: Source::Modrinth,
            project_id: "p".into(),
            file_id: id.into(),
            version_name: id.into(),
            file_name: format!("{id}.jar"),
            url: None,
            sha1: None,
            size: 1,
            game_versions: vec![],
            loaders: vec![],
            release,
            client_side: None,
            server_side: None,
            required_deps: vec![],
        }
    }

    #[test]
    fn update_decision() {
        let files = vec![f("c", 1), f("b", 1), f("a", 1)]; // новые первыми
        assert_eq!(pick_update("a", &files).map(|x| x.file_id.as_str()), Some("c"));
        assert_eq!(pick_update("b", &files).map(|x| x.file_id.as_str()), Some("c"));
        assert!(pick_update("c", &files).is_none());
        // установленной версии нет в списке — предлагаем лучшую
        assert_eq!(pick_update("zzz", &files).map(|x| x.file_id.as_str()), Some("c"));
        // установлена свежая бета, а лучший релиз старше — не «обновляем» назад
        let files = vec![f("beta", 2), f("rel", 1)];
        assert!(pick_update("beta", &files).is_none());
        assert_eq!(pick_update("old", &files).map(|x| x.file_id.as_str()), Some("rel"));
        assert!(pick_update("a", &[]).is_none());
    }

    #[test]
    fn content_files_and_sources() {
        assert!(is_content_file("a.jar") && is_content_file("A.ZIP") && is_content_file("a.jar.disabled"));
        assert!(!is_content_file("readme.txt") && !is_content_file("a.jar.bak"));
        assert_eq!(source_from_id("modrinth"), Some(Source::Modrinth));
        assert_eq!(source_from_id("x"), None);
    }
}
