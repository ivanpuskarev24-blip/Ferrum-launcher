//! Магазин модов: Modrinth + CurseForge под одним интерфейсом.
pub mod curseforge;
pub mod modrinth;

use crate::http;
use crate::loaders::Loader;
use crate::mods::manifest::{InstalledRecord, ModsManifest};
use crate::progress::SharedProgress;
use crate::server::ServerCore;
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Modrinth,
    CurseForge,
}

impl Source {
    pub fn id(&self) -> &'static str {
        match self {
            Source::Modrinth => "modrinth",
            Source::CurseForge => "curseforge",
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Source::Modrinth => "Modrinth",
            Source::CurseForge => "CurseForge",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProjectKind {
    Mod,
    Modpack,
    ResourcePack,
    Shader,
    /// Плагины Bukkit/Spigot/Paper для серверов.
    Plugin,
}

impl ProjectKind {
    pub const ALL: [ProjectKind; 4] = [ProjectKind::Mod, ProjectKind::Modpack, ProjectKind::ResourcePack, ProjectKind::Shader];
    pub fn label(&self) -> &'static str {
        match self {
            ProjectKind::Mod => "Моды",
            ProjectKind::Modpack => "Сборки",
            ProjectKind::ResourcePack => "Ресурспаки",
            ProjectKind::Shader => "Шейдеры",
            ProjectKind::Plugin => "Плагины",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchQuery {
    pub text: String,
    pub mc_version: Option<String>,
    pub loader: Option<Loader>,
    pub kind: ProjectKind,
    pub offset: u32,
    pub limit: u32,
    /// Для `Plugin`: ядро сервера, под которое подбираются плагины.
    pub plugin_core: Option<ServerCore>,
    /// Для серверных целей: только моды, которые работают на сервере (Modrinth `server_side`).
    pub server_only: bool,
}

#[derive(Clone, Debug)]
pub struct StoreProject {
    pub source: Source,
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub downloads: u64,
    pub icon_url: Option<String>,
    /// "required" / "optional" / "unsupported" (Modrinth).
    pub client_side: Option<String>,
    pub server_side: Option<String>,
    pub page_url: String,
    pub allow_distribution: bool,
}

#[derive(Clone, Debug)]
pub struct StoreFile {
    pub source: Source,
    pub project_id: String,
    pub file_id: String,
    pub version_name: String,
    pub file_name: String,
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: u64,
    pub game_versions: Vec<String>,
    pub loaders: Vec<String>,
    /// 1 — release, 2 — beta, 3 — alpha.
    pub release: u8,
    pub client_side: Option<String>,
    pub server_side: Option<String>,
    pub required_deps: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SearchPage {
    pub items: Vec<StoreProject>,
    pub total: u64,
}

/// Лучший файл из списка «новые первыми»: самый свежий релиз, иначе самый свежий вообще.
pub fn best_file(files: &[StoreFile]) -> Option<&StoreFile> {
    files.iter().find(|f| f.release == 1).or_else(|| files.first())
}

pub struct InstallCtx<'a> {
    pub mc_version: &'a str,
    pub loader: Loader,
    pub mods_dir: &'a Path,
    pub manifest_path: &'a Path,
    /// Установка плагинов для этого ядра (mods_dir — папка plugins).
    pub plugin_core: Option<ServerCore>,
}

#[derive(Clone, Debug, Default)]
pub struct InstallResult {
    pub installed: Vec<String>,
    /// Ссылки на страницы, откуда автор запретил скачивание через сторонние программы.
    pub manual: Vec<String>,
}

#[derive(Clone)]
pub struct Store {
    pub http: reqwest::Client,
    pub curseforge_key: String,
}

impl Store {
    pub fn new(http: reqwest::Client, curseforge_key: &str) -> Store {
        Store { http, curseforge_key: curseforge_key.trim().to_string() }
    }

    pub fn has_curseforge(&self) -> bool {
        !self.curseforge_key.is_empty()
    }

    pub async fn search(&self, source: Source, q: &SearchQuery) -> Result<SearchPage> {
        match source {
            Source::Modrinth => modrinth::search(&self.http, q).await,
            Source::CurseForge => curseforge::search(&self.http, &self.curseforge_key, q).await,
        }
    }

    pub async fn files(&self, source: Source, project_id: &str, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<StoreFile>> {
        self.files_ex(source, project_id, mc, loader, None).await
    }

    /// Версии проекта; для плагинов (`plugin_core`) фильтр идёт по платформам плагинов, а не по загрузчику модов.
    pub async fn files_ex(
        &self,
        source: Source,
        project_id: &str,
        mc: Option<&str>,
        loader: Option<Loader>,
        plugin_core: Option<ServerCore>,
    ) -> Result<Vec<StoreFile>> {
        match source {
            Source::Modrinth => modrinth::files(&self.http, project_id, mc, loader, plugin_core.map(|c| c.plugin_loaders())).await,
            Source::CurseForge => {
                let l = if plugin_core.is_some() { None } else { loader };
                curseforge::files(&self.http, &self.curseforge_key, project_id, mc, l).await
            }
        }
    }

    pub async fn project(&self, source: Source, id: &str) -> Result<StoreProject> {
        match source {
            Source::Modrinth => modrinth::project(&self.http, id).await,
            Source::CurseForge => curseforge::project(&self.http, &self.curseforge_key, id).await,
        }
    }

    /// Ставит мод (и обязательные зависимости) в папку mods сборки; пишет учёт в ferrum-mods.json.
    pub async fn install_mod(
        &self,
        source: Source,
        project_id: &str,
        ctx: &InstallCtx<'_>,
        with_deps: bool,
        progress: &SharedProgress,
    ) -> Result<InstallResult> {
        if ctx.loader == Loader::Vanilla && ctx.plugin_core.is_none() {
            bail!("у цели нет загрузчика модов (Vanilla) — выберите Fabric/Forge/… или ядро с плагинами");
        }
        let mut manifest = ModsManifest::load(ctx.manifest_path);
        let mut visited = HashSet::new();
        let mut res = InstallResult::default();
        self.install_inner(source, project_id, ctx, with_deps, 0, &mut visited, &mut manifest, &mut res, progress).await?;
        manifest.save(ctx.manifest_path)?;
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    fn install_inner<'a>(
        &'a self,
        source: Source,
        project_id: &'a str,
        ctx: &'a InstallCtx<'a>,
        with_deps: bool,
        depth: u32,
        visited: &'a mut HashSet<String>,
        manifest: &'a mut ModsManifest,
        res: &'a mut InstallResult,
        progress: &'a SharedProgress,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if !visited.insert(format!("{}:{project_id}", source.id())) || depth > 6 {
                return Ok(());
            }
            let files = self
                .files_ex(source, project_id, Some(ctx.mc_version), Some(ctx.loader), ctx.plugin_core)
                .await?;
            let best = best_file(&files).ok_or_else(|| {
                anyhow!("нет версии для Minecraft {} / {} в {}", ctx.mc_version, ctx.loader.label(), source.label())
            })?;
            let proj = self.project(source, project_id).await.ok();
            let url = match &best.url {
                Some(u) => Some(u.clone()),
                None if source == Source::CurseForge => {
                    curseforge::download_url(&self.http, &self.curseforge_key, project_id, &best.file_id).await.ok().flatten()
                }
                None => None,
            };
            let Some(url) = url else {
                res.manual.push(proj.map(|p| p.page_url).unwrap_or_else(|| best.file_name.clone()));
                return Ok(());
            };
            progress.set_label(&format!("Установка {}", best.file_name));
            let dest = ctx.mods_dir.join(&best.file_name);
            std::fs::create_dir_all(ctx.mods_dir)?;
            // обновление: убираем прежнюю версию этого же проекта
            let old: Vec<String> = manifest
                .mods
                .iter()
                .filter(|(n, r)| r.source == source.id() && r.project_id == project_id && **n != best.file_name)
                .map(|(n, _)| n.clone())
                .collect();
            for n in old {
                let _ = std::fs::remove_file(ctx.mods_dir.join(&n));
                manifest.mods.remove(&n);
            }
            progress.add_total(best.size);
            http::download_file(&self.http, &url, &dest, best.sha1.as_deref(), Some(progress)).await?;
            let (cs, ss) = match (&best.client_side, &best.server_side) {
                (None, None) => proj.as_ref().map(|p| (p.client_side.clone(), p.server_side.clone())).unwrap_or((None, None)),
                (c, s) => (c.clone(), s.clone()),
            };
            manifest.mods.insert(
                best.file_name.clone(),
                InstalledRecord {
                    source: source.id().into(),
                    project_id: project_id.into(),
                    file_id: best.file_id.clone(),
                    slug: proj.as_ref().map(|p| p.slug.clone()).unwrap_or_default(),
                    title: proj.as_ref().map(|p| p.title.clone()).unwrap_or_else(|| best.version_name.clone()),
                    client_side: cs,
                    server_side: ss,
                },
            );
            res.installed.push(best.file_name.clone());
            if with_deps {
                for dep in best.required_deps.clone() {
                    if manifest.has_project(source.id(), &dep) {
                        continue;
                    }
                    // зависимость не должна ронять установку основного мода
                    if let Err(e) = self
                        .install_inner(source, &dep, ctx, with_deps, depth + 1, visited, manifest, res, progress)
                        .await
                    {
                        res.manual.push(format!("зависимость {dep}: {e}"));
                    }
                }
            }
            Ok(())
        })
    }

    /// Для краш-доктора: ищет мод по id/слагу в Modrinth, затем в CurseForge, и ставит.
    pub async fn install_by_mod_id(&self, mod_id: &str, ctx: &InstallCtx<'_>, progress: &SharedProgress) -> Result<InstallResult> {
        let q = |kind| SearchQuery {
            text: mod_id.to_string(),
            mc_version: Some(ctx.mc_version.to_string()),
            loader: Some(ctx.loader),
            kind,
            offset: 0,
            limit: 5,
            plugin_core: None,
            server_only: false,
        };
        if let Ok(p) = modrinth::project(&self.http, mod_id).await {
            if let Ok(r) = self.install_mod(Source::Modrinth, &p.id, ctx, true, progress).await {
                if !r.installed.is_empty() || !r.manual.is_empty() {
                    return Ok(r);
                }
            }
        }
        if let Ok(page) = modrinth::search(&self.http, &q(ProjectKind::Mod)).await {
            let pick = page.items.iter().find(|p| p.slug.eq_ignore_ascii_case(mod_id) || p.title.eq_ignore_ascii_case(mod_id)).or(page.items.first());
            if let Some(p) = pick {
                if let Ok(r) = self.install_mod(Source::Modrinth, &p.id, ctx, true, progress).await {
                    if !r.installed.is_empty() {
                        return Ok(r);
                    }
                }
            }
        }
        if self.has_curseforge() {
            let page = curseforge::search(&self.http, &self.curseforge_key, &q(ProjectKind::Mod)).await?;
            let pick = page.items.iter().find(|p| p.slug.eq_ignore_ascii_case(mod_id)).or(page.items.first());
            if let Some(p) = pick {
                return self.install_mod(Source::CurseForge, &p.id, ctx, true, progress).await;
            }
        }
        bail!("мод «{mod_id}» не найден в магазинах для {} / {}", ctx.mc_version, ctx.loader.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(release: u8, name: &str) -> StoreFile {
        StoreFile {
            source: Source::Modrinth,
            project_id: "p".into(),
            file_id: name.into(),
            version_name: name.into(),
            file_name: name.into(),
            url: None,
            sha1: None,
            size: 0,
            game_versions: vec![],
            loaders: vec![],
            release,
            client_side: None,
            server_side: None,
            required_deps: vec![],
        }
    }

    #[test]
    fn best_prefers_release() {
        let v = vec![f(2, "beta-new"), f(1, "rel"), f(1, "rel-old")];
        assert_eq!(best_file(&v).unwrap().file_name, "rel");
        let v = vec![f(3, "alpha"), f(2, "beta")];
        assert_eq!(best_file(&v).unwrap().file_name, "alpha");
        assert!(best_file(&[]).is_none());
    }
}
