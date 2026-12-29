//! Магазин модов: Modrinth + CurseForge под одним интерфейсом.
pub mod curseforge;
pub mod installed;
pub mod modrinth;
pub mod updates;

use crate::http;
use crate::loaders::Loader;
use crate::mods::manifest::{InstalledRecord, ModsManifest};
use crate::progress::SharedProgress;
use crate::server::ServerCore;
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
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

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ProjectKind {
    Mod,
    Modpack,
    ResourcePack,
    Shader,
    /// Плагины Bukkit/Spigot/Paper для серверов.
    Plugin,
    /// Готовые миры и карты для одиночных сборок.
    World,
}

impl ProjectKind {
    pub const ALL: [ProjectKind; 5] = [ProjectKind::Mod, ProjectKind::Modpack, ProjectKind::ResourcePack, ProjectKind::Shader, ProjectKind::World];
    pub fn label(&self) -> &'static str {
        match self {
            ProjectKind::Mod => "Моды",
            ProjectKind::Modpack => "Сборки",
            ProjectKind::ResourcePack => "Ресурспаки",
            ProjectKind::Shader => "Шейдеры",
            ProjectKind::Plugin => "Плагины",
            ProjectKind::World => "Карты",
        }
    }
}

/// Порядок выдачи в магазине.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortBy {
    #[default]
    Relevance,
    Downloads,
    Updated,
    Newest,
}

impl SortBy {
    pub const ALL: [SortBy; 4] = [SortBy::Relevance, SortBy::Downloads, SortBy::Updated, SortBy::Newest];
    pub fn label(&self) -> &'static str {
        match self {
            SortBy::Relevance => "Популярные / по запросу",
            SortBy::Downloads => "По скачиваниям",
            SortBy::Updated => "Недавно обновлённые",
            SortBy::Newest => "Новые",
        }
    }
}

/// Категория проекта (Modrinth — slug, CurseForge — числовой id).
#[derive(Clone, Debug)]
pub struct Category {
    pub id: String,
    pub name: String,
}

/// «technology-tools» → «Technology tools».
pub fn pretty_slug(s: &str) -> String {
    let t = s.replace(['-', '_'], " ");
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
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
    pub sort: SortBy,
    /// Выбранные категории (id из `Store::categories`).
    pub categories: Vec<String>,
    /// `true` — подходит любая из категорий, `false` — все выбранные сразу.
    pub categories_any: bool,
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
    /// Картинка для превью в списке (главный скриншот), если источник её отдаёт.
    pub preview_url: Option<String>,
    /// Скриншоты проекта (до 10): миниатюра и полный размер.
    pub gallery: Vec<GalleryImage>,
}

/// Скриншот проекта.
#[derive(Clone, Debug, PartialEq)]
pub struct GalleryImage {
    pub thumb: String,
    pub full: String,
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

/// Значок проекта для плиток/списка: скачивает и уменьшает (до 4 МБ, таймаут 12 с). Ошибки — None (будет заглушка).
pub async fn fetch_thumbnail(c: &reqwest::Client, url: &str) -> Option<crate::instance::Rgba> {
    // не больше 6 одновременных загрузок значков + до 3 попыток: на медленной сети часть значков раньше пропадала насовсем
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
    let _permit = SLOTS.acquire().await.ok()?;
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(800 * attempt)).await;
        }
        let Ok(resp) = c.get(url).timeout(std::time::Duration::from_secs(20)).send().await else { continue };
        let Ok(resp) = resp.error_for_status() else { continue };
        if resp.content_length().map(|l| l > 4_000_000).unwrap_or(false) {
            return None;
        }
        let Ok(bytes) = resp.bytes().await else { continue };
        if bytes.len() > 4_000_000 {
            return None;
        }
        return tokio::task::spawn_blocking(move || crate::instance::decode_thumbnail(&bytes, 96)).await.ok()?;
    }
    None
}

/// Картинка из описания/галереи проекта (до `max_bytes`), уменьшенная до `side` пикселей по большей стороне.
pub async fn fetch_image(c: &reqwest::Client, url: &str, side: u32, max_bytes: usize) -> Option<crate::instance::Rgba> {
    // не больше 4 одновременных загрузок картинок, чтобы лист с десятками превью не забивал канал
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _permit = SLOTS.acquire().await.ok()?;
    let resp = c.get(url).timeout(std::time::Duration::from_secs(25)).send().await.ok()?.error_for_status().ok()?;
    if resp.content_length().map(|l| l as usize > max_bytes).unwrap_or(false) {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    tokio::task::spawn_blocking(move || crate::instance::decode_thumbnail(&bytes, side)).await.ok()?
}

/// Лучший файл из списка «новые первыми»: самый свежий релиз, иначе самый свежий вообще.
pub fn best_file(files: &[StoreFile]) -> Option<&StoreFile> {
    files.iter().find(|f| f.release == 1).or_else(|| files.first())
}

fn safe_world_folder_name(name: &str) -> String {
    let invalid = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    let mut value: String = name
        .chars()
        .filter(|c| !c.is_control() && !invalid.contains(c))
        .take(80)
        .collect();
    value = value.trim().trim_matches('.').to_string();
    if value.is_empty() {
        value = "Downloaded World".into();
    }
    let upper = value.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].into_iter().any(|x| upper == x)
        || (1..=9).any(|n| upper == format!("COM{n}") || upper == format!("LPT{n}"));
    if reserved { format!("_{value}") } else { value }
}

fn copy_world_resourcepacks(world_dir: &Path, game_dir: &Path, world_name: &str) -> Result<usize> {
    fn copy_tree(src: &Path, base: &Path, dst: &Path, copied: &mut usize) -> Result<()> {
        let Ok(entries) = std::fs::read_dir(src) else { return Ok(()) };
        for entry in entries.flatten() {
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() { continue; }
            if kind.is_dir() {
                copy_tree(&path, base, dst, copied)?;
            } else if kind.is_file() {
                let rel = path.strip_prefix(base)?;
                let target = dst.join(rel);
                if let Some(parent) = target.parent() { std::fs::create_dir_all(parent)?; }
                if !target.exists() {
                    std::fs::copy(&path, &target)?;
                    *copied += 1;
                }
            }
        }
        Ok(())
    }

    let target = game_dir.join("resourcepacks");
    let mut copied = 0;
    let bundled = world_dir.join("resources.zip");
    if bundled.is_file() {
        std::fs::create_dir_all(&target)?;
        let stem = safe_world_folder_name(world_name);
        let mut name = format!("{stem}-resources.zip");
        let mut n = 2;
        while target.join(&name).exists() { name = format!("{stem}-resources-{n}.zip"); n += 1; }
        std::fs::copy(bundled, target.join(name))?;
        copied += 1;
    }
    let from = world_dir.join("resourcepacks");
    if from.is_dir() {
        std::fs::create_dir_all(&target)?;
        copy_tree(&from, &from, &target, &mut copied)?;
    }
    Ok(copied)
}

fn safe_world_rel(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let invalid = ['<', '>', ':', '"', '|', '?', '*'];
    if normalized.chars().any(|c| c.is_control() || invalid.contains(&c)) {
        return None;
    }
    crate::modpack::safe_rel(&normalized)
}

/// Извлекает ZIP карты в отдельный каталог saves.
/// Поддерживает Map/level.dat и Modrinth overrides/saves/Map/level.dat.
/// Внешние файлы сборки не копируются. Существующий мир никогда не перезаписывается.
pub fn install_world_zip(archive: &Path, saves_dir: &Path, display_name: &str) -> Result<PathBuf> {
    let input = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(input))
        .map_err(|e| anyhow!("файл карты не является ZIP-архивом: {e}"))?;
    if zip.len() > crate::modpack::MAX_UNPACK_FILES {
        bail!("в архиве слишком много файлов");
    }

    let mut entries: Vec<(usize, String)> = Vec::new();
    let mut roots: Vec<String> = Vec::new();
    let mut total_size = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        if entry.is_dir() || entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            continue;
        }
        let raw = entry.name()?.replace('\\', "/");
        let Some(rel) = safe_world_rel(&raw) else { continue };
        let name = rel.to_string_lossy().replace('\\', "/");
        if name.split('/').any(|part| part.eq_ignore_ascii_case("__MACOSX"))
            || name.rsplit('/').next().is_some_and(|part| part.eq_ignore_ascii_case(".DS_Store"))
        {
            continue;
        }
        total_size = total_size.saturating_add(entry.size());
        if total_size > crate::modpack::MAX_UNPACK_BYTES {
            bail!("карта слишком большая после распаковки");
        }
        if name.rsplit('/').next().is_some_and(|part| part.eq_ignore_ascii_case("level.dat")) {
            roots.push(name.rsplit_once('/').map(|(parent, _)| parent.to_string()).unwrap_or_default());
        }
        entries.push((index, name));
    }

    let root = roots
        .into_iter()
        .max_by_key(|candidate| {
            if candidate.is_empty() {
                entries.len()
            } else {
                entries.iter().filter(|(_, name)| name.starts_with(&format!("{candidate}/"))).count()
            }
        })
        .ok_or_else(|| anyhow!("в архиве не найден level.dat — это не сохранённый мир Minecraft"))?;

    std::fs::create_dir_all(saves_dir)?;
    let base = safe_world_folder_name(display_name);
    let mut destination = saves_dir.join(&base);
    let mut suffix = 2u32;
    while destination.exists() {
        destination = saves_dir.join(format!("{base} ({suffix})"));
        suffix = suffix.saturating_add(1);
    }

    static NEXT_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let stage_id = NEXT_STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stage = saves_dir.join(format!(".ferrum-world-stage-{}-{stage_id}", std::process::id()));
    std::fs::create_dir(&stage)?;

    let result = (|| -> Result<()> {
        let mut budget = crate::modpack::MAX_UNPACK_BYTES;
        let mut seen: HashSet<String> = HashSet::new();
        for (index, name) in &entries {
            let relative = if root.is_empty() {
                name.as_str()
            } else if let Some(rest) = name.strip_prefix(&format!("{root}/")) {
                rest
            } else {
                continue;
            };
            let Some(rel) = safe_world_rel(relative) else { continue };
            if !seen.insert(rel.to_string_lossy().to_lowercase()) {
                continue;
            }
            let target = stage.join(&rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut entry = zip.by_index(*index)?;
            let mut output = std::fs::File::create(target)?;
            crate::modpack::copy_limited(&mut entry, &mut output, &mut budget)?;
        }
        if !stage.join("level.dat").is_file() {
            bail!("не удалось извлечь level.dat из архива карты");
        }
        Ok(())
    })();

    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&stage, &destination) {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(error.into());
    }
    if let Some(game_dir) = saves_dir.parent() { copy_world_resourcepacks(&destination, game_dir, display_name)?; }
    Ok(destination)
}

impl StoreFile {
    /// Подходит ли файл цели: версия игры и загрузчик. Если файл не указывает версии/загрузчики — считаем подходящим
    /// (нельзя проверить), иначе строго: мод не под эту версию игры ломает запуск Minecraft.
    pub fn matches_target(&self, mc: &str, loader: Loader, plugins: bool) -> bool {
        let numeric = |g: &&String| g.starts_with(|c: char| c.is_ascii_digit());
        let has_versions = self.game_versions.iter().any(|g| numeric(&g));
        if has_versions && !self.game_versions.iter().any(|g| g == mc) {
            return false;
        }
        if plugins || loader == Loader::Vanilla {
            return true;
        }
        let known = ["fabric", "quilt", "forge", "neoforge"];
        let listed: Vec<String> = self
            .loaders
            .iter()
            .chain(self.game_versions.iter())
            .map(|s| s.to_lowercase())
            .filter(|s| known.contains(&s.as_str()))
            .collect();
        if listed.is_empty() {
            return true;
        }
        let want = loader.modrinth_name().unwrap_or("");
        listed.iter().any(|l| l == want || (loader == Loader::Quilt && l == "fabric"))
    }
}

pub struct InstallCtx<'a> {
    pub mc_version: &'a str,
    pub loader: Loader,
    pub mods_dir: &'a Path,
    pub manifest_path: &'a Path,
    /// Установка плагинов для этого ядра (mods_dir — папка plugins).
    pub plugin_core: Option<ServerCore>,
    /// Что ставим: моды требуют загрузчик, ресурспаки и шейдеры — нет.
    pub kind: ProjectKind,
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

    /// Категории для фильтра магазина.
    pub async fn categories(&self, source: Source, kind: ProjectKind) -> Result<Vec<Category>> {
        match source {
            Source::Modrinth => modrinth::categories(&self.http, kind).await,
            Source::CurseForge => curseforge::categories(&self.http, &self.curseforge_key, kind).await,
        }
    }

    /// Полное описание проекта (Modrinth — Markdown, CurseForge — HTML), уже разобранное в блоки.
    pub async fn description(&self, source: Source, id: &str) -> Result<Vec<crate::richtext::Block>> {
        match source {
            Source::Modrinth => Ok(crate::richtext::from_markdown(&modrinth::body(&self.http, id).await?)),
            Source::CurseForge => Ok(crate::richtext::from_html(&curseforge::description(&self.http, &self.curseforge_key, id).await?)),
        }
    }

    pub async fn project(&self, source: Source, id: &str) -> Result<StoreProject> {
        match source {
            Source::Modrinth => modrinth::project(&self.http, id).await,
            Source::CurseForge => curseforge::project(&self.http, &self.curseforge_key, id).await,
        }
    }

    /// Устанавливает карту в saves выбранной сборки.
    pub async fn install_world_project(
        &self,
        source: Source,
        project_id: &str,
        world_name: &str,
        mc_version: &str,
        saves_dir: &Path,
        cache_dir: &Path,
        progress: &SharedProgress,
    ) -> Result<PathBuf> {
        let files = self.files(source, project_id, Some(mc_version), None).await?;
        let file = best_file(&files).ok_or_else(|| anyhow!(
            "нет версии карты для Minecraft {} в {}",
            mc_version,
            source.label()
        ))?;
        self.install_world_file(file, world_name, saves_dir, cache_dir, progress).await
    }

    /// Устанавливает выбранную пользователем версию карты.
    pub async fn install_world_file(
        &self,
        file: &StoreFile,
        world_name: &str,
        saves_dir: &Path,
        cache_dir: &Path,
        progress: &SharedProgress,
    ) -> Result<PathBuf> {
        if !file.file_name.to_ascii_lowercase().ends_with(".zip") {
            bail!("файл карты {} не является ZIP-архивом", file.file_name);
        }
        let url = match file.url.clone() {
            Some(url) => Some(url),
            None if file.source == Source::CurseForge => {
                match curseforge::download_url(&self.http, &self.curseforge_key, &file.project_id, &file.file_id).await? {
                    Some(url) => Some(url),
                    None => {
                        if let Some(hash) = file.sha1.as_deref() {
                            let found = modrinth::urls_by_sha1(&self.http, &[hash.to_string()]).await?;
                            found.iter()
                                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(hash))
                                .map(|(_, (url, _))| url.clone())
                        } else {
                            None
                        }
                    }
                }
            }
            None => None,
        }.ok_or_else(|| anyhow!(
            "автор не разрешил автоматическое скачивание карты «{}»; скачайте её на странице проекта",
            file.file_name
        ))?;

        std::fs::create_dir_all(cache_dir)?;
        static NEXT_DOWNLOAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let suffix = NEXT_DOWNLOAD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let archive = cache_dir.join(format!("ferrum-world-{}-{suffix}.zip", std::process::id()));
        let job = http::DownloadJob {
            urls: vec![url],
            dest: archive.clone(),
            sha1: file.sha1.clone(),
            size: file.size,
            curseforge_key: (file.source == Source::CurseForge).then(|| self.curseforge_key.clone()),
        };
        progress.set_label(&crate::tf!("Скачивание карты {}", world_name));
        let downloaded = http::download_job(&self.http, &job, Some(progress)).await;
        if let Err(error) = downloaded {
            let _ = std::fs::remove_file(&archive);
            return Err(error);
        }

        let archive_for_worker = archive.clone();
        let saves = saves_dir.to_path_buf();
        let name = world_name.to_string();
        let extracted = tokio::task::spawn_blocking(move || install_world_zip(&archive_for_worker, &saves, &name)).await?;
        let _ = std::fs::remove_file(&archive);
        extracted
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
        if ctx.kind == ProjectKind::Mod && ctx.loader == Loader::Vanilla && ctx.plugin_core.is_none() {
            bail!("{}", crate::i18n::tr("у цели нет загрузчика модов (Vanilla) — выберите Fabric/Forge/… или ядро с плагинами"));
        }
        let mut manifest = ModsManifest::load(ctx.manifest_path);
        let mut visited = HashSet::new();
        let mut res = InstallResult::default();
        self.install_inner(source, project_id, ctx, with_deps, None, 0, &mut visited, &mut manifest, &mut res, progress).await?;
        manifest.save(ctx.manifest_path)?;
        Ok(res)
    }

    /// Ставит конкретную версию (файл) мода, выбранную пользователем, и обязательные зависимости.
    pub async fn install_mod_file(&self, file: &StoreFile, ctx: &InstallCtx<'_>, with_deps: bool, progress: &SharedProgress) -> Result<InstallResult> {
        if ctx.kind == ProjectKind::Mod && ctx.loader == Loader::Vanilla && ctx.plugin_core.is_none() {
            bail!("{}", crate::i18n::tr("у цели нет загрузчика модов (Vanilla) — выберите Fabric/Forge/… или ядро с плагинами"));
        }
        let mut manifest = ModsManifest::load(ctx.manifest_path);
        let mut visited = HashSet::new();
        let mut res = InstallResult::default();
        let (source, pid) = (file.source, file.project_id.clone());
        self.install_inner(source, &pid, ctx, with_deps, Some(file.clone()), 0, &mut visited, &mut manifest, &mut res, progress).await?;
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
        forced: Option<StoreFile>,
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
            let mut files = match &forced {
                Some(_) => Vec::new(),
                None => self.files_ex(source, project_id, Some(ctx.mc_version), Some(ctx.loader), ctx.plugin_core).await?,
            };
            // Не доверяем фильтру API: файл не под эту версию игры/загрузчик не ставим (иначе Minecraft не запустится).
            let (mc, ld, plugins) = (ctx.mc_version, ctx.loader, ctx.plugin_core.is_some() || ctx.kind != ProjectKind::Mod);
            if ctx.kind == ProjectKind::Mod {
                files.retain(|f| f.matches_target(mc, ld, plugins));
            }
            if let Some(f) = &forced {
                if ctx.kind == ProjectKind::Mod && !f.matches_target(mc, ld, plugins) {
                    bail!("{}", crate::tf!("файл {} не подходит для Minecraft {} / {} — установка отменена, иначе игра не запустится", f.file_name, mc, ld.label()));
                }
            }
            let best = match &forced {
                Some(f) => f,
                None => best_file(&files).ok_or_else(|| {
                    anyhow!("{}", crate::tf!("нет версии для Minecraft {} / {} в {}", ctx.mc_version, ctx.loader.label(), source.label()))
                })?,
            };
            let proj = self.project(source, project_id).await.ok();
            let url = match &best.url {
                Some(u) => Some(u.clone()),
                None if source == Source::CurseForge => {
                    match curseforge::download_url(&self.http, &self.curseforge_key, project_id, &best.file_id).await? {
                        Some(url) => Some(url),
                        None => {
                            // Если CurseForge не выдаёт прямую ссылку, ищем точно такой же файл по SHA-1 на Modrinth.
                            // Это допустимо только при совпадении контрольной суммы; другой файл не подставляем.
                            if let Some(hash) = best.sha1.as_deref() {
                                let hashes = vec![hash.to_string()];
                                let found = modrinth::urls_by_sha1(&self.http, &hashes).await?;
                                found.iter()
                                    .find(|(h, _)| h.eq_ignore_ascii_case(hash))
                                    .map(|(_, (url, _))| url.clone())
                            } else {
                                None
                            }
                        }
                    }
                }
                None => None,
            };
            let Some(url) = url else {
                res.manual.push(proj.map(|p| p.page_url).unwrap_or_else(|| best.file_name.clone()));
                return Ok(());
            };
            progress.set_label(&crate::tf!("Установка {}", best.file_name));
            let dest = ctx.mods_dir.join(&best.file_name);
            std::fs::create_dir_all(ctx.mods_dir)?;
            progress.add_total(best.size);
            let job = http::DownloadJob {
                urls: vec![url],
                dest: dest.clone(),
                sha1: best.sha1.clone(),
                size: best.size,
                curseforge_key: (source == Source::CurseForge).then(|| self.curseforge_key.clone()),
            };
            // Сначала полностью скачиваем и проверяем новую версию. Если сеть оборвётся,
            // текущий мод останется на месте.
            http::download_job(&self.http, &job, Some(progress)).await?;

            // Только после успешной проверки файла удаляем предыдущие версии этого проекта.
            let old: Vec<String> = manifest
                .mods
                .iter()
                .filter(|(n, r)| r.source == source.id() && r.project_id == project_id && **n != best.file_name)
                .map(|(n, _)| n.clone())
                .collect();
            for n in old {
                let old_path = ctx.mods_dir.join(&n);
                if old_path.exists() {
                    std::fs::remove_file(&old_path)
                        .map_err(|e| anyhow::anyhow!("новый файл скачан, но старую версию {} нельзя заменить: {}", n, e))?;
                }
                manifest.mods.remove(&n);
            }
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
                        .install_inner(source, &dep, ctx, with_deps, None, depth + 1, visited, manifest, res, progress)
                        .await
                    {
                        res.manual.push(crate::tf!("зависимость {}: {}", dep, e));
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
            sort: SortBy::Relevance,
            categories: Vec::new(),
            categories_any: false,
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
        bail!("{}", crate::tf!("мод «{}» не найден в магазинах для {} / {}", mod_id, ctx.mc_version, ctx.loader.label()))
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
    fn copies_map_resourcepacks_into_instance_resourcepacks() {
        let root = std::env::temp_dir().join(format!("ferrum-world-resources-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let world = root.join("saves/Map");
        let game = root.join("instance");
        std::fs::create_dir_all(world.join("resourcepacks/custom/assets/example")).unwrap();
        std::fs::write(world.join("resources.zip"), b"bundled-world-pack").unwrap();
        std::fs::write(world.join("resourcepacks/custom/pack.mcmeta"), b"{\"pack\":{}}").unwrap();
        std::fs::write(world.join("resourcepacks/custom/assets/example/test.txt"), b"asset").unwrap();

        let copied = copy_world_resourcepacks(&world, &game, "Adventure Map").unwrap();
        assert_eq!(copied, 3);
        assert!(game.join("resourcepacks/Adventure Map-resources.zip").is_file());
        assert_eq!(
            std::fs::read(game.join("resourcepacks/custom/pack.mcmeta")).unwrap(),
            b"{\"pack\":{}}"
        );
        assert_eq!(
            std::fs::read(game.join("resourcepacks/custom/assets/example/test.txt")).unwrap(),
            b"asset"
        );

        // Повторная установка не должна перезаписывать файлы пользователя.
        std::fs::write(game.join("resourcepacks/custom/pack.mcmeta"), b"user-customized").unwrap();
        assert_eq!(copy_world_resourcepacks(&world, &game, "Adventure Map").unwrap(), 1);
        assert_eq!(
            std::fs::read(game.join("resourcepacks/custom/pack.mcmeta")).unwrap(),
            b"user-customized"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn best_prefers_release() {
        let v = vec![f(2, "beta-new"), f(1, "rel"), f(1, "rel-old")];
        assert_eq!(best_file(&v).unwrap().file_name, "rel");
        let v = vec![f(3, "alpha"), f(2, "beta")];
        assert_eq!(best_file(&v).unwrap().file_name, "alpha");
        assert!(best_file(&[]).is_none());
    }

    #[test]
    fn matches_target_is_strict_about_version_and_loader() {
        let mut f = StoreFile { source: Source::Modrinth, project_id: "p".into(), file_id: "f".into(), version_name: "v".into(), file_name: "a.jar".into(), url: None, sha1: None, size: 1, game_versions: vec!["1.20.1".into()], loaders: vec!["fabric".into()], release: 1, client_side: None, server_side: None, required_deps: vec![] };
        assert!(f.matches_target("1.20.1", Loader::Fabric, false));
        assert!(f.matches_target("1.20.1", Loader::Quilt, false)); // Quilt запускает Fabric-моды
        assert!(!f.matches_target("1.7.10", Loader::Fabric, false)); // другая версия игры
        assert!(!f.matches_target("1.20.1", Loader::Forge, false)); // другой загрузчик
        f.game_versions.clear();
        f.loaders.clear();
        assert!(f.matches_target("1.7.10", Loader::Forge, false)); // ничего не указано — не можем проверить
    }
}
