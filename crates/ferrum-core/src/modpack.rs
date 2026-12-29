//! Импорт сборок: Modrinth (.mrpack) и CurseForge (zip с manifest.json).
use crate::http::{self, DownloadJob};
use crate::instance::{self, Instance};
use crate::loaders::Loader;
use crate::mods::manifest::{InstalledRecord, ModsManifest};
use crate::play::Core;
use crate::progress::SharedProgress;
use crate::store::{self, curseforge, Source};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use crate::tf;
use crate::i18n::tr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackFormat {
    Modrinth,
    CurseForge,
}

#[derive(Clone, Debug)]
pub struct PackFile {
    pub rel_path: String,
    pub urls: Vec<String>,
    pub sha1: Option<String>,
    pub size: u64,
    pub client_side: Option<String>,
    pub server_side: Option<String>,
    /// (projectID, fileID) — только CurseForge, до разрешения через API.
    pub cf: Option<(u64, u64)>,
}

#[derive(Clone, Debug)]
pub struct PackSpec {
    pub format: PackFormat,
    pub name: String,
    pub mc_version: String,
    pub loader: Loader,
    pub loader_version: String,
    pub files: Vec<PackFile>,
    /// Префиксы папок внутри архива, содержимое которых копируется в папку игры (по порядку).
    pub overrides: Vec<String>,
}

#[derive(Debug)]
pub struct ImportReport {
    pub instance: Instance,
    pub installed: usize,
    pub overrides: usize,
    /// Что не удалось поставить автоматически (ссылки/пояснения).
    pub manual: Vec<String>,
    /// Файлы, которые автор запретил ставить из лаунчеров: (путь внутри игры, страница для ручной загрузки).
    pub manual_files: Vec<(String, String)>,
    /// Что лаунчер сделал сам (для экрана результата).
    pub notes: Vec<String>,
}

// ---------- Modrinth ----------

#[derive(Deserialize)]
struct MrIndex {
    #[serde(default)]
    name: String,
    #[serde(default)]
    files: Vec<MrFile>,
    #[serde(default)]
    dependencies: HashMap<String, String>,
}
#[derive(Deserialize)]
struct MrFile {
    path: String,
    #[serde(default)]
    hashes: HashMap<String, String>,
    #[serde(default)]
    env: Option<MrEnv>,
    #[serde(default)]
    downloads: Vec<String>,
    #[serde(default, rename = "fileSize")]
    file_size: u64,
}
#[derive(Deserialize)]
struct MrEnv {
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    server: Option<String>,
}

pub fn parse_mrpack(json: &str) -> Result<PackSpec> {
    let idx: MrIndex = serde_json::from_str(json).with_context(|| tr("modrinth.index.json повреждён"))?;
    let mc = idx.dependencies.get("minecraft").cloned().ok_or_else(|| anyhow!("{}", tr("в сборке не указана версия Minecraft")))?;
    let supported = [
        ("fabric-loader", Loader::Fabric),
        ("quilt-loader", Loader::Quilt),
        ("neoforge", Loader::NeoForge),
        ("forge", Loader::Forge),
    ];
    let selected: Vec<(Loader, String)> = supported
        .iter()
        .filter_map(|(key, loader)| idx.dependencies.get(*key).map(|version| (*loader, version.clone())))
        .collect();
    if selected.len() > 1 {
        bail!("{}", tr("сборка указывает сразу несколько загрузчиков Minecraft; выберите совместимую сборку вручную"));
    }
    let unsupported: Vec<&str> = idx.dependencies.keys().map(String::as_str).filter(|key| {
        let lower = key.to_ascii_lowercase();
        ["optifine", "liteloader", "rift", "legacy-fabric", "babric"].contains(&lower.as_str())
            || (lower.ends_with("-loader")
                && !supported.iter().any(|(supported_key, _)| *supported_key == lower.as_str()))
    }).collect();
    if !unsupported.is_empty() {
        bail!(
            "{}",
            tf!("сборка требует неподдерживаемый загрузчик или модовую платформу: {}", unsupported.join(", "))
        );
    }
    let (loader, lv) = selected.into_iter().next().unwrap_or((Loader::Vanilla, String::new()));
    let files = idx
        .files
        .into_iter()
        .map(|f| PackFile {
            rel_path: f.path,
            urls: f.downloads,
            sha1: f.hashes.get("sha1").cloned(),
            size: f.file_size,
            client_side: f.env.as_ref().and_then(|e| e.client.clone()),
            server_side: f.env.as_ref().and_then(|e| e.server.clone()),
            cf: None,
        })
        .collect();
    Ok(PackSpec {
        format: PackFormat::Modrinth,
        name: if idx.name.trim().is_empty() { tr("Сборка Modrinth") } else { idx.name },
        mc_version: mc,
        loader,
        loader_version: lv,
        files,
        overrides: vec!["overrides/".into(), "client-overrides/".into()],
    })
}

// ---------- CurseForge ----------

#[derive(Deserialize)]
struct CfManifest {
    minecraft: CfMc,
    #[serde(default)]
    name: String,
    #[serde(default)]
    files: Vec<CfRef>,
    #[serde(default)]
    overrides: Option<String>,
}
#[derive(Deserialize)]
struct CfMc {
    version: String,
    #[serde(default, rename = "modLoaders")]
    mod_loaders: Vec<CfLoader>,
}
#[derive(Deserialize)]
struct CfLoader {
    id: String,
    #[serde(default)]
    primary: bool,
}
#[derive(Deserialize)]
struct CfRef {
    #[serde(rename = "projectID")]
    project_id: u64,
    #[serde(rename = "fileID")]
    file_id: u64,
}

/// "forge-47.2.0" → (Forge, "47.2.0").
pub fn parse_cf_loader(id: &str) -> Option<(Loader, String)> {
    for (prefix, l) in [("neoforge-", Loader::NeoForge), ("forge-", Loader::Forge), ("fabric-", Loader::Fabric), ("quilt-", Loader::Quilt)] {
        if let Some(v) = id.strip_prefix(prefix) {
            return Some((l, v.to_string()));
        }
    }
    None
}

pub fn parse_cf_manifest(json: &str) -> Result<PackSpec> {
    let m: CfManifest = serde_json::from_str(json).with_context(|| tr("manifest.json повреждён"))?;
    let selected = m
        .minecraft
        .mod_loaders
        .iter()
        .find(|l| l.primary)
        .or(m.minecraft.mod_loaders.first());
    let (loader, lv) = match selected {
        None => (Loader::Vanilla, String::new()),
        Some(entry) => parse_cf_loader(&entry.id).ok_or_else(|| {
            anyhow!("{}", tf!("тип загрузчика CurseForge «{}» пока не поддерживается", entry.id))
        })?,
    };
    let files = m
        .files
        .into_iter()
        .map(|f| PackFile {
            rel_path: String::new(),
            urls: vec![],
            sha1: None,
            size: 0,
            client_side: None,
            server_side: None,
            cf: Some((f.project_id, f.file_id)),
        })
        .collect();
    Ok(PackSpec {
        format: PackFormat::CurseForge,
        name: if m.name.trim().is_empty() { tr("Сборка CurseForge") } else { m.name },
        mc_version: m.minecraft.version,
        loader,
        loader_version: lv,
        files,
        overrides: vec![format!("{}/", m.overrides.unwrap_or_else(|| "overrides".into()).trim_end_matches('/'))],
    })
}

// ---------- общее ----------

/// Относительный путь внутри папки игры без выхода за её пределы.
pub fn safe_rel(p: &str) -> Option<PathBuf> {
    let norm = p.replace('\\', "/");
    if norm.is_empty() || norm.starts_with('/') {
        return None;
    }
    let path = PathBuf::from(&norm);
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(s) => out.push(s),
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Спецификация Modrinth разрешает качать только с этих хостов.
pub fn host_allowed(url: &str) -> bool {
    // Полноценный разбор URL: «https://cdn.modrinth.com:443@evil.example/» на деле ведёт на evil.example.
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() || u.port().is_some_and(|p| p != 443) {
        return false;
    }
    let Some(host) = u.host_str() else { return false };
    ["cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com"].contains(&host)
}

fn read_zip_text(archive: &Path, name: &str) -> Result<Option<String>> {
    let f = std::fs::File::open(archive).with_context(|| tf!("не удалось открыть {}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f)).with_context(|| tr("файл не является zip-архивом"))?;
    let Ok(mut e) = zip.by_name(name) else { return Ok(None) };
    let mut buf = Vec::new();
    (&mut e).take(MAX_TEXT_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_TEXT_BYTES {
        bail!("{}", tr("описание сборки слишком большое"));
    }
    Ok(Some(String::from_utf8_lossy(&buf).trim_start_matches('\u{feff}').to_string()))
}

/// Проверяет, содержит ли ZIP стандартный манифест Modrinth или CurseForge.
/// Нужно отличать ошибку неподдерживаемой сборки от обычного произвольного ZIP.
pub fn has_standard_manifest(archive: &Path) -> Result<bool> {
    let file = std::fs::File::open(archive)
        .with_context(|| tf!("не удалось открыть {}", archive.display()))?;
    let zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .with_context(|| tr("файл не является zip-архивом"))?;
    let found = zip
        .file_names()
        .filter_map(Result::ok)
        .any(|name| name == "modrinth.index.json" || name == "manifest.json");
    Ok(found)
}

/// Определяет формат архива и читает его описание (файлы CurseForge ещё не разрешены).
pub fn inspect(archive: &Path) -> Result<PackSpec> {
    if let Some(t) = read_zip_text(archive, "modrinth.index.json")? {
        return parse_mrpack(&t);
    }
    if let Some(t) = read_zip_text(archive, "manifest.json")? {
        return parse_cf_manifest(&t);
    }
    bail!("{}", tr("это не сборка: нет ни modrinth.index.json (.mrpack), ни manifest.json (CurseForge)"))
}

/// Копирует содержимое папок overrides в папку игры (позднейший префикс перезаписывает ранний).
pub const MAX_UNPACK_BYTES: u64 = 12 * 1024 * 1024 * 1024;
pub const MAX_UNPACK_FILES: usize = 60_000;
pub const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;

/// Копирует с общим лимитом распакованного объёма (защита от zip-бомб).
pub fn copy_limited<R: std::io::Read, W: std::io::Write>(r: &mut R, w: &mut W, budget: &mut u64) -> Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        if (n as u64) > *budget {
            bail!("{}", tr("архив распаковывается в слишком большой объём — отменено"));
        }
        *budget -= n as u64;
        w.write_all(&buf[..n])?;
    }
}

pub fn extract_overrides(archive: &Path, prefixes: &[String], dest: &Path) -> Result<usize> {
    let f = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    let mut count = 0;
    let mut budget = MAX_UNPACK_BYTES;
    for prefix in prefixes {
        for i in 0..zip.len() {
            if count >= MAX_UNPACK_FILES {
                bail!("{}", tr("в архиве слишком много файлов — отменено"));
            }
            let mut e = zip.by_index(i)?;
            let name = e.name().map(|n| n.to_string()).unwrap_or_default();
            let Some(rest) = name.strip_prefix(prefix.as_str()) else { continue };
            if rest.is_empty() || rest.ends_with('/') {
                continue;
            }
            let Some(rel) = safe_rel(rest) else { continue };
            let out = dest.join(rel);
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut o = std::fs::File::create(&out)?;
            copy_limited(&mut e, &mut o, &mut budget)?;
            count += 1;
        }
    }
    Ok(count)
}

pub fn pick_version(list: &[String], wanted: &str) -> String {
    if wanted.is_empty() {
        return list.first().cloned().unwrap_or_default();
    }
    list.iter()
        .find(|v| v.as_str() == wanted)
        .or_else(|| list.iter().find(|v| v.starts_with(&format!("{wanted}-"))))
        .cloned()
        .unwrap_or_else(|| wanted.to_string())
}

/// Выбирает только версию, которую официальный список действительно предлагает для этой игры.
/// Для старых Forge-версий учитывает полную Maven-версию с суффиксом Minecraft.
pub fn resolve_loader_version(
    list: &[String],
    wanted: &str,
    loader: Loader,
    mc: &str,
) -> Result<String> {
    if list.is_empty() {
        bail!("{}", tf!("для загрузчика {} нет доступных версий под Minecraft {}", loader.label(), mc));
    }
    let normalized = wanted.strip_prefix(&format!("{mc}-")).unwrap_or(wanted);
    let selected = pick_version(list, normalized);
    if !list.iter().any(|version| version == &selected) {
        bail!(
            "{}",
            tf!("версия загрузчика {} для Minecraft {} не найдена в официальном списке совместимых версий: {}", loader.label(), mc, wanted)
        );
    }
    Ok(selected)
}

fn record(source: &str, project: String, file_id: String, title: &str, f: &PackFile) -> InstalledRecord {
    InstalledRecord {
        source: source.into(),
        project_id: project,
        file_id,
        slug: String::new(),
        title: title.into(),
        client_side: f.client_side.clone(),
        server_side: f.server_side.clone(),
    }
}

/// Куда класть файл CurseForge. Раньше все .zip попадали в resourcepacks, и шейдеры там «пропадали».
fn cf_folder(class: Option<u32>, file_name: &str) -> &'static str {
    match class {
        Some(6552) => "shaderpacks",
        Some(12) => "resourcepacks",
        _ if file_name.to_lowercase().ends_with(".zip") => "resourcepacks",
        _ => "mods",
    }
}

async fn resolve_cf_files(core: &Core, refs: &[PackFile], manual: &mut Vec<String>, manual_files: &mut Vec<(String, String)>) -> Result<Vec<PackFile>> {
    let key = core.config.curseforge_key();
    if key.is_empty() {
        bail!("{}", tr("для сборок CurseForge нужен API-ключ (получите на console.curseforge.com и вставьте в «Настройках»)"));
    }
    let ids: Vec<u64> = refs.iter().filter_map(|f| f.cf.map(|c| c.1)).collect();
    let infos = curseforge::files_by_ids(&core.http, &key, &ids).await?;
    // У части файлов `downloadUrl` пуст — адрес берём отдельным запросом. Делаем это параллельно (по 8),
    // а не по одному: на сборке в сотни модов последовательные запросы занимали минуты.
    let mut urls: std::collections::HashMap<u64, Option<String>> = std::collections::HashMap::new();
    {
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        let mut set = tokio::task::JoinSet::new();
        for r in refs {
            let Some((pid, fid)) = r.cf else { continue };
            if infos.iter().any(|i| i.file_id == fid.to_string() && i.url.is_none()) {
                let (c, k, sem) = (core.http.clone(), key.clone(), sem.clone());
                set.spawn(async move {
                    let _p = sem.acquire_owned().await;
                    (fid, curseforge::download_url(&c, &k, &pid.to_string(), &fid.to_string()).await)
                });
            }
        }
        while let Some(r) = set.join_next().await {
            let (fid, url) = r.map_err(|e| anyhow!("задача получения ссылки CurseForge прервана: {e}"))?;
            urls.insert(fid, url?);
        }
    }
    // Файлы, которые автор не отдаёт через CurseForge: ищем идентичные (по sha1) на Modrinth.
    let blocked: Vec<String> = refs
        .iter()
        .filter_map(|r| r.cf)
        .filter_map(|(_, fid)| infos.iter().find(|i| i.file_id == fid.to_string()))
        .filter(|i| i.url.is_none() && urls.get(&i.file_id.parse::<u64>().unwrap_or(0)).cloned().flatten().is_none())
        .filter_map(|i| i.sha1.clone())
        .collect();
    let alt = crate::store::modrinth::urls_by_sha1(&core.http, &blocked).await.unwrap_or_default();
    let pids: Vec<u64> = refs.iter().filter_map(|f| f.cf.map(|c| c.0)).collect();
    let classes = curseforge::classes_by_ids(&core.http, &key, &pids).await.unwrap_or_default();
    let mut out = Vec::new();
    for r in refs {
        let Some((pid, fid)) = r.cf else { continue };
        let Some(info) = infos.iter().find(|i| i.file_id == fid.to_string()) else {
            manual.push(tf!("файл {} (проект {}) не найден в CurseForge — https://www.curseforge.com/projects/{}", fid, pid, pid));
            continue;
        };
        let url = match &info.url {
            Some(u) => Some(u.clone()),
            None => urls.get(&fid).cloned().flatten().or_else(|| info.sha1.as_ref().and_then(|h| alt.get(h)).map(|(u, _)| u.clone())),
        };
        let Some(url) = url else {
            manual.push(tf!("{} — автор запретил установку из лаунчеров, скачайте вручную: https://www.curseforge.com/projects/{}", info.file_name, pid));
            let folder = cf_folder(classes.get(&pid).copied(), &info.file_name);
            manual_files.push((format!("{folder}/{}", info.file_name), format!("https://www.curseforge.com/projects/{pid}")));
            continue;
        };
        let folder = cf_folder(classes.get(&pid).copied(), &info.file_name);
        out.push(PackFile {
            rel_path: format!("{folder}/{}", info.file_name),
            urls: vec![url],
            sha1: info.sha1.clone(),
            size: info.size,
            client_side: info.client_side.clone(),
            server_side: info.server_side.clone(),
            cf: Some((pid, fid)),
        });
    }
    Ok(out)
}

/// Создаёт сборку из архива: ставит игру и загрузчик, скачивает файлы, копирует overrides.
pub async fn import(core: &Core, archive: &Path, name: Option<&str>, p: &SharedProgress) -> Result<ImportReport> {
    p.reset(&tr("Чтение сборки"));
    let spec = inspect(archive)?;
    let display = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| spec.name.clone());

    let lv = if spec.loader == Loader::Vanilla {
        None
    } else {
        let list = crate::loaders::list_loader_versions(&core.http, spec.loader, &spec.mc_version)
            .await
            .with_context(|| tf!("не удалось получить совместимые версии {}", spec.loader.label()))?;
        Some(resolve_loader_version(&list, &spec.loader_version, spec.loader, &spec.mc_version)?)
    };
    let inst = core.create_instance(&display, &spec.mc_version, spec.loader, lv, p).await?;

    let game_dir = instance::game_dir(&core.paths, &inst.id);
    let mut manual: Vec<String> = Vec::new();
    let mut manual_files: Vec<(String, String)> = Vec::new();
    let files = match spec.format {
        PackFormat::Modrinth => spec.files.clone(),
        PackFormat::CurseForge => {
            p.set_label(&tr("Запрос данных файлов CurseForge"));
            resolve_cf_files(core, &spec.files, &mut manual, &mut manual_files).await?
        }
    };
    let mut jobs: Vec<DownloadJob> = Vec::new();
    let mut manifest = ModsManifest::default();
    for f in &files {
        let Some(rel) = safe_rel(&f.rel_path) else {
            manual.push(tf!("пропущен файл с небезопасным путём: {}", f.rel_path));
            continue;
        };
        let urls: Vec<String> = if spec.format == PackFormat::Modrinth {
            f.urls.iter().filter(|u| host_allowed(u)).cloned().collect()
        } else {
            f.urls.clone()
        };
        if urls.is_empty() {
            manual.push(tf!("{} — нет разрешённой ссылки для скачивания", f.rel_path));
            continue;
        }
        if rel.starts_with("mods") {
            if let Some(fname) = rel.file_name().map(|n| n.to_string_lossy().to_string()) {
                let rec = match f.cf {
                    Some((pid, fid)) => record("curseforge", pid.to_string(), fid.to_string(), &fname, f),
                    None => record("modrinth", format!("mrpack:{fname}"), String::new(), &fname, f),
                };
                manifest.mods.insert(fname, rec);
            }
        }
        jobs.push(DownloadJob {
            urls,
            dest: game_dir.join(&rel),
            sha1: f.sha1.clone(),
            size: f.size,
            curseforge_key: (spec.format == PackFormat::CurseForge).then(|| core.config.curseforge_key()),
        });
    }
    let installed = jobs.len();
    if !jobs.is_empty() {
        p.set_label(&tf!("Скачивание файлов сборки ({})", installed));
        http::download_all(&core.http, jobs, core.config.download_concurrency, p).await?;
    }
    manifest.save(&instance::mods_manifest_path(&core.paths, &inst.id))?;

    p.set_label(&tr("Копирование настроек и конфигов сборки"));
    let (a, prefixes, gd) = (archive.to_path_buf(), spec.overrides.clone(), game_dir.clone());
    let overrides = tokio::task::spawn_blocking(move || extract_overrides(&a, &prefixes, &gd)).await??;
    Ok(ImportReport { instance: inst, installed, overrides, manual, manual_files, notes: vec![] })
}

/// Скачивает файл сборки из магазина (последнюю версию) и импортирует.
pub async fn install_from_store(core: &Core, source: Source, project_id: &str, p: &SharedProgress) -> Result<ImportReport> {
    install_from_store_version(core, source, project_id, None, p).await
}

/// Как `install_from_store`, но можно указать конкретную версию сборки (файл из `Store::files`).
pub async fn install_from_store_version(
    core: &Core,
    source: Source,
    project_id: &str,
    chosen: Option<&store::StoreFile>,
    p: &SharedProgress,
) -> Result<ImportReport> {
    p.reset(&tr("Поиск версии сборки"));
    let st = core.store();
    let files = if chosen.is_some() { Vec::new() } else { st.files(source, project_id, None, None).await? };
    let best = match chosen {
        Some(f) => f,
        None => store::best_file(&files).ok_or_else(|| anyhow!("{}", tr("у сборки нет доступных файлов")))?,
    };
    let url = match &best.url {
        Some(u) => u.clone(),
        None => {
            let from_curseforge = curseforge::download_url(&core.http, &core.config.curseforge_key(), project_id, &best.file_id).await?;
            match from_curseforge {
                Some(url) => url,
                None => {
                    // Пробуем найти идентичный архив сборки по SHA-1 в Modrinth.
                    let alternate = if let Some(hash) = best.sha1.as_deref() {
                        let hashes = vec![hash.to_string()];
                        let found = store::modrinth::urls_by_sha1(&core.http, &hashes).await?;
                        found.iter()
                            .find(|(h, _)| h.eq_ignore_ascii_case(hash))
                            .map(|(_, (url, _))| url.clone())
                    } else {
                        None
                    };
                    alternate.ok_or_else(|| anyhow!("{}", tr("автор запретил установку сборки из лаунчеров — скачайте архив на сайте и перетащите в окно лаунчера")))?
                }
            }
        },
    };
    let dest = core.paths.cache_dir().join("modpacks").join(&best.file_name);
    p.set_label(&tf!("Скачивание {}", best.file_name));
    if source == Source::CurseForge {
        http::download_file_with_curseforge_key(
            &core.http,
            &url,
            &dest,
            best.sha1.as_deref(),
            Some(p),
            &core.config.curseforge_key(),
        )
        .await?;
    } else {
        http::download_file(&core.http, &url, &dest, best.sha1.as_deref(), Some(p)).await?;
    }
    let mut rep = import(core, &dest, None, p).await?;
    // аватар сборки — картинка проекта из магазина
    if let Ok(proj) = st.project(source, project_id).await {
        if let Some(url) = proj.icon_url {
            if let Ok(resp) = core.http.get(&url).send().await {
                if let Ok(bytes) = resp.bytes().await {
                    if instance::set_icon_from_bytes(&core.paths, &rep.instance.id, &bytes).is_ok() {
                        rep.notes.push(tr("Установлена картинка сборки из магазина"));
                    }
                }
            }
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::scan::tests::make_jar;

    const MR: &str = r#"{"formatVersion":1,"game":"minecraft","name":"Cool Pack","versionId":"1.0",
      "files":[
        {"path":"mods/sodium.jar","hashes":{"sha1":"abc","sha512":"x"},"env":{"client":"required","server":"unsupported"},
         "downloads":["https://cdn.modrinth.com/data/a/versions/b/sodium.jar"],"fileSize":10},
        {"path":"../evil.jar","hashes":{},"downloads":["https://evil.example/x.jar"],"fileSize":1}],
      "dependencies":{"minecraft":"1.20.1","fabric-loader":"0.15.11"}}"#;

    #[test]
    fn parses_mrpack() {
        let s = parse_mrpack(MR).unwrap();
        assert_eq!((s.name.as_str(), s.mc_version.as_str(), s.loader), ("Cool Pack", "1.20.1", Loader::Fabric));
        assert_eq!(s.loader_version, "0.15.11");
        assert_eq!(s.files[0].server_side.as_deref(), Some("unsupported"));
        assert_eq!(s.files[0].sha1.as_deref(), Some("abc"));
        assert!(parse_mrpack(r#"{"name":"x","dependencies":{}}"#).is_err());
        let v = parse_mrpack(r#"{"name":"x","dependencies":{"minecraft":"1.21"}}"#).unwrap();
        assert_eq!(v.loader, Loader::Vanilla);
    }

    #[test]
    fn parses_curseforge_manifest() {
        let j = r#"{"minecraft":{"version":"1.7.10","modLoaders":[{"id":"forge-10.13.4.1614","primary":true}]},
          "manifestType":"minecraftModpack","name":"Old Pack","files":[{"projectID":1,"fileID":2,"required":true},{"projectID":3,"fileID":4}],"overrides":"overrides"}"#;
        let s = parse_cf_manifest(j).unwrap();
        assert_eq!((s.loader, s.loader_version.as_str()), (Loader::Forge, "10.13.4.1614"));
        assert_eq!(s.files.len(), 2);
        assert_eq!(s.files[1].cf, Some((3, 4)));
        assert_eq!(s.overrides, vec!["overrides/"]);
        assert_eq!(parse_cf_loader("neoforge-21.1.172"), Some((Loader::NeoForge, "21.1.172".into())));
        assert_eq!(parse_cf_loader("fabric-0.15.11"), Some((Loader::Fabric, "0.15.11".into())));
        assert!(parse_cf_loader("weird-1").is_none());
        assert!(parse_cf_manifest(
            r#"{"minecraft":{"version":"1.20.1","modLoaders":[{"id":"liteloader-1.0","primary":true}]}}"#
        ).is_err());
        assert!(parse_mrpack(
            r#"{"name":"Unsupported","dependencies":{"minecraft":"1.20.1","optifine":"HD_U_I6"}}"#
        ).is_err());
        assert!(parse_mrpack(
            r#"{"name":"Conflicting","dependencies":{"minecraft":"1.20.1","forge":"47.2.0","fabric-loader":"0.16.0"}}"#
        ).is_err());
    }

    #[test]
    fn path_and_host_safety() {
        assert_eq!(safe_rel("mods/a.jar"), Some(PathBuf::from("mods/a.jar")));
        assert_eq!(safe_rel("config\\x.toml"), Some(PathBuf::from("config/x.toml")));
        for bad in ["../x", "/etc/passwd", "a/../../b", "", "C:/x"] {
            assert!(safe_rel(bad).is_none() || cfg!(not(windows)) && bad == "C:/x", "{bad}");
        }
        assert!(host_allowed("https://cdn.modrinth.com/data/x.jar"));
        assert!(host_allowed("https://github.com/a/b/releases/x.jar"));
        assert!(!host_allowed("https://evil.example/x.jar"));
        assert!(!host_allowed("http://cdn.modrinth.com/x.jar"));
        assert!(!host_allowed("https://cdn.modrinth.com.evil.example/x.jar"));
        assert!(!host_allowed("https://cdn.modrinth.com:443@evil.example/file.jar"));
        assert!(!host_allowed("https://user:pw@cdn.modrinth.com/file.jar"));
        assert!(!host_allowed("https://cdn.modrinth.com:8443/file.jar"));
        assert!(host_allowed("https://cdn.modrinth.com:443/file.jar"));
    }

    #[test]
    fn version_picking() {
        let l = vec!["10.13.4.1614-1.7.10".to_string(), "10.13.3.0-1.7.10".to_string()];
        assert_eq!(pick_version(&l, "10.13.4.1614"), "10.13.4.1614-1.7.10");
        assert_eq!(pick_version(&l, "10.13.3.0-1.7.10"), "10.13.3.0-1.7.10");
        assert_eq!(pick_version(&l, "9.9"), "9.9");
        assert_eq!(pick_version(&l, ""), "10.13.4.1614-1.7.10");
        assert_eq!(
            resolve_loader_version(&l, "10.13.4.1614", Loader::Forge, "1.7.10").unwrap(),
            "10.13.4.1614-1.7.10"
        );
        assert!(resolve_loader_version(&l, "10.13.4.9999", Loader::Forge, "1.7.10").is_err());
        assert!(resolve_loader_version(&[], "", Loader::Quilt, "1.20.1").is_err());
    }

    #[test]
    fn inspect_and_overrides() {
        let dir = std::env::temp_dir().join(format!("ferrum-test-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pack = dir.join("p.mrpack");
        std::fs::write(
            &pack,
            make_jar(&[
                ("modrinth.index.json", MR.as_bytes()),
                ("overrides/config/a.cfg", b"base"),
                ("overrides/options.txt", b"o"),
                ("client-overrides/config/a.cfg", b"client"),
                ("overrides/../escape.txt", b"bad"),
                ("server-overrides/s.txt", b"srv"),
            ]),
        )
        .unwrap();
        let spec = inspect(&pack).unwrap();
        assert_eq!(spec.format, PackFormat::Modrinth);
        let game = dir.join("game");
        let n = extract_overrides(&pack, &spec.overrides, &game).unwrap();
        assert_eq!(n, 3);
        assert_eq!(std::fs::read_to_string(game.join("config/a.cfg")).unwrap(), "client", "client-overrides сильнее");
        assert!(game.join("options.txt").exists());
        assert!(!dir.join("escape.txt").exists() && !game.join("s.txt").exists());

        let notpack = dir.join("x.zip");
        std::fs::write(&notpack, make_jar(&[("readme.txt", b"hi")])).unwrap();
        assert!(inspect(&notpack).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Подбирает вручную скачанные файлы из папки «Загрузки» и кладёт их в сборку.
/// Возвращает (найдено и скопировано, всё ещё не найдено).
pub fn adopt_manual_files(game_dir: &Path, files: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    let downloads = directories::UserDirs::new().and_then(|d| d.download_dir().map(|p| p.to_path_buf()));
    adopt_from(game_dir, files, downloads.as_deref())
}

fn adopt_from(game_dir: &Path, files: &[(String, String)], downloads: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for (rel, _) in files {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let src = downloads.map(|d| d.join(name)).filter(|p| p.is_file());
        let ok = match (&src, safe_rel(rel)) {
            (Some(src), Some(rel_path)) => {
                let dest = game_dir.join(rel_path);
                dest.parent().map(|p| std::fs::create_dir_all(p).is_ok()).unwrap_or(false) && std::fs::copy(src, &dest).is_ok()
            }
            _ => false,
        };
        if ok { found.push(name.to_string()) } else { missing.push(name.to_string()) }
    }
    (found, missing)
}

#[cfg(test)]
mod adopt_tests {
    use super::*;

    #[test]
    fn adopts_files_from_downloads() {
        let base = std::env::temp_dir().join(format!("ferrum-adopt-{}", std::process::id()));
        let (dl, gd) = (base.join("dl"), base.join("gd"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(dl.join("a.jar"), b"x").unwrap();
        let files = vec![("mods/a.jar".to_string(), "u".to_string()), ("mods/b.jar".to_string(), "u".to_string())];
        let (found, missing) = adopt_from(&gd, &files, Some(&dl));
        assert_eq!(found, vec!["a.jar"]);
        assert_eq!(missing, vec!["b.jar"]);
        assert!(gd.join("mods/a.jar").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
