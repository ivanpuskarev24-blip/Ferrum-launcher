//! «Загрузить свою сборку»: для тех, кто скачал сборку неизвестно откуда и не знает, куда что класть.
//! Принимает архив (.zip/.mrpack/.7z) или папку, сам находит нужные папки, определяет версию игры и
//! загрузчик, раскладывает файлы, ставит картинку сборки на аватар и предупреждает о проблемах.
use crate::crash::{self, Action, CrashContext, CrashInput, GameSide};
use crate::instance;
use crate::loaders::Loader;
use crate::modpack::{self, ImportReport, PackFormat};
use crate::mods::scan;
use crate::play::Core;
use crate::server::{self, ServerCore, ServerEntry};
use crate::progress::SharedProgress;
use crate::util::{extract_zip_with_progress, now_secs};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use crate::tf;
use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanKind {
    Modrinth,
    CurseForge,
    /// Произвольная папка/архив — раскладываем сами.
    Generic,
}

#[derive(Clone, Debug)]
pub struct CustomPlan {
    pub kind: PlanKind,
    pub source: PathBuf,
    /// Временная папка распаковки (удаляется после установки/отмены).
    pub staging: Option<PathBuf>,
    /// Папка, которая станет `.minecraft` сборки.
    pub game_root: PathBuf,
    pub mods_in_root: bool,
    pub name: String,
    pub mc_version: Option<String>,
    /// Версия Minecraft определена уверенно (из метаданных сборки или по большинству модов).
    pub mc_confident: bool,
    pub loader: Option<Loader>,
    pub loader_version: Option<String>,
    pub icon: Option<PathBuf>,
    pub mod_count: usize,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    /// Похоже на серверную сборку (можно поставить как локальный сервер).
    pub is_server_pack: bool,
    pub server_hint: ServerHint,
}

/// Что удалось узнать о серверном ядре по файлам сборки.
#[derive(Clone, Debug, Default)]
pub struct ServerHint {
    pub core: Option<ServerCore>,
    pub mc_version: Option<String>,
    pub core_version: Option<String>,
    /// Память из -Xmx в скриптах запуска, МБ.
    pub memory_mb: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct ServerChoice {
    pub name: String,
    pub mc_version: String,
    pub core: ServerCore,
    pub core_version: Option<String>,
}

#[derive(Debug)]
pub struct ServerImport {
    pub entry: ServerEntry,
    pub copied: usize,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct InstallChoice {
    pub name: String,
    pub mc_version: String,
    pub loader: Loader,
    /// None — взять найденную в сборке или последнюю.
    pub loader_version: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub game_root: PathBuf,
    pub mods_in_root: bool,
    pub mc_version: Option<String>,
    pub mc_confident: bool,
    pub loader: Option<Loader>,
    pub loader_version: Option<String>,
    pub icon: Option<PathBuf>,
    pub mod_count: usize,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub is_server_pack: bool,
    pub server_hint: ServerHint,
}

const SKIP_DIRS: &[&str] = &["__macosx", ".git", ".svn", "logs", "crash-reports", "libraries", "versions", "assets", "runtime", "jre", "natives"];
const SKIP_FILES: &[&str] = &[
    "thumbs.db", "desktop.ini", ".ds_store", "instance.cfg", "mmc-pack.json", "minecraftinstance.json",
    "launcher_profiles.json", "usercache.json", "usernamecache.json",
];
const IMG_EXT: &[&str] = &["png", "jpg", "jpeg", "webp"];
const ICON_STEMS: &[&str] = &["icon", "logo", "pack", "avatar", "cover", "thumbnail", "instance", "image", "server-icon"];

fn lower_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn has_jars(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| {
            let n = lower_name(&e.path());
            n.ends_with(".jar") || n.ends_with(".jar.disabled")
        }))
        .unwrap_or(false)
}

fn score_dir(d: &Path) -> u32 {
    let mut s = 0;
    for (name, w) in [("mods", 4), ("config", 2), ("saves", 1), ("resourcepacks", 1), ("shaderpacks", 1), ("scripts", 1), ("kubejs", 1), ("options.txt", 1)] {
        if d.join(name).exists() {
            s += w;
        }
    }
    if has_jars(&d.join("mods")) {
        s += 3;
    }
    s
}

/// Папка, где лежат mods/config/saves…, на глубину до 4 уровней (учитывает обёртки вроде `Pack-1.0/.minecraft/`).
pub fn find_game_root(root: &Path) -> Option<PathBuf> {
    let mut best: Option<(u32, usize, PathBuf)> = None;
    let mut level: Vec<PathBuf> = vec![root.to_path_buf()];
    for depth in 0..=4usize {
        let mut next = Vec::new();
        for d in &level {
            let sc = score_dir(d);
            if sc >= 3 && best.as_ref().map(|b| sc > b.0 || (sc == b.0 && depth < b.1)).unwrap_or(true) {
                best = Some((sc, depth, d.clone()));
            }
            if let Ok(rd) = std::fs::read_dir(d) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() && !SKIP_DIRS.contains(&lower_name(&p).as_str()) {
                        next.push(p);
                    }
                }
            }
        }
        level = next;
    }
    best.map(|b| b.2)
}

fn is_image(p: &Path) -> bool {
    p.extension().map(|e| IMG_EXT.contains(&e.to_string_lossy().to_lowercase().as_str())).unwrap_or(false)
}

/// Картинка сборки: icon/logo/pack… в корне; иначе единственная картинка разумного размера.
pub fn find_icon(dirs: &[PathBuf]) -> Option<PathBuf> {
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        let files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_image(p)).collect();
        for stem in ICON_STEMS {
            if let Some(f) = files.iter().find(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase() == *stem).unwrap_or(false)) {
                return Some(f.clone());
            }
        }
        let sized: Vec<&PathBuf> = files
            .iter()
            .filter(|p| std::fs::metadata(p).map(|m| (2_000..=8_000_000).contains(&m.len())).unwrap_or(false))
            .collect();
        if sized.len() == 1 {
            return Some(sized[0].clone());
        }
    }
    None
}

/// Похоже на папку сервера, а не клиентскую сборку.
pub fn looks_like_server(dir: &Path) -> bool {
    let signs = ["server.properties", "eula.txt", "start.bat", "run.bat", "start.sh", "run.sh", "user_jvm_args.txt"];
    signs.iter().any(|s| dir.join(s).exists()) && !dir.join("options.txt").exists()
}

fn find_file(root: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let p = root.join(name);
    if p.is_file() {
        return Some(p);
    }
    if depth == 0 {
        return None;
    }
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let c = e.path();
        if c.is_dir() && !SKIP_DIRS.contains(&lower_name(&c).as_str()) {
            if let Some(f) = find_file(&c, name, depth - 1) {
                return Some(f);
            }
        }
    }
    None
}

/// Prism/MultiMC: `mmc-pack.json` → (Minecraft, загрузчик).
pub fn parse_mmc_pack(json: &str) -> (Option<String>, Option<(Loader, String)>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return (None, None) };
    let (mut mc, mut ld) = (None, None);
    for c in v["components"].as_array().into_iter().flatten() {
        let (uid, ver) = (c["uid"].as_str().unwrap_or(""), c["version"].as_str().unwrap_or("").to_string());
        if ver.is_empty() {
            continue;
        }
        match uid {
            "net.minecraft" => mc = Some(ver),
            "net.minecraftforge" => ld = Some((Loader::Forge, ver)),
            "net.neoforged" => ld = Some((Loader::NeoForge, ver)),
            "net.fabricmc.fabric-loader" => ld = Some((Loader::Fabric, ver)),
            "org.quiltmc.quilt-loader" => ld = Some((Loader::Quilt, ver)),
            _ => {}
        }
    }
    (mc, ld)
}

/// Приложение CurseForge: `minecraftinstance.json`.
pub fn parse_cf_instance(json: &str) -> (Option<String>, Option<(Loader, String)>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return (None, None) };
    let mc = v["gameVersion"].as_str().map(|s| s.to_string());
    let ld = v["baseModLoader"]["name"].as_str().and_then(modpack::parse_cf_loader);
    (mc, ld)
}

/// Анализ распакованной сборки. `known_mc` — версии из манифеста Mojang для проверки догадок (пусто = не проверять).
pub fn analyze_dir(root: &Path, known_mc: &HashSet<String>) -> Analysis {
    let mut a = Analysis::default();
    let found = find_game_root(root);
    a.game_root = found.clone().unwrap_or_else(|| root.to_path_buf());
    if let Some(f) = &found {
        if f != root {
            let rel = f.strip_prefix(root).unwrap_or(f);
            a.notes.push(tf!("Нашёл папку игры внутри архива: {}", rel.display()));
        }
    } else if has_jars(root) {
        a.mods_in_root = true;
        a.notes.push(tr("В архиве только файлы модов без папок — положу их в папку mods"));
    } else {
        a.warnings.push(tr("Не нашёл ни папки mods, ни config — возможно, это не сборка"));
    }

    // 1. точные метаданные (Prism/MultiMC, приложение CurseForge)
    let mut meta_mc = None;
    let mut meta_loader = None;
    if let Some(f) = find_file(root, "mmc-pack.json", 3) {
        let (m, l) = parse_mmc_pack(&std::fs::read_to_string(&f).unwrap_or_default());
        meta_mc = m;
        meta_loader = l;
        if meta_mc.is_some() {
            a.notes.push(tr("Версии взяты из экспорта Prism/MultiMC"));
        }
    }
    if meta_mc.is_none() {
        if let Some(f) = find_file(root, "minecraftinstance.json", 3) {
            let (m, l) = parse_cf_instance(&std::fs::read_to_string(&f).unwrap_or_default());
            meta_mc = m;
            meta_loader = l;
            if meta_mc.is_some() {
                a.notes.push(tr("Версии взяты из экспорта приложения CurseForge"));
            }
        }
    }

    // 2. моды
    let mods_dir = if a.mods_in_root { a.game_root.clone() } else { a.game_root.join("mods") };
    let mods = scan::scan_dir(&mods_dir);
    a.mod_count = mods.len();

    if let Some(m) = meta_mc {
        a.mc_version = Some(m);
        a.mc_confident = true;
    } else {
        let mut votes: HashMap<String, usize> = HashMap::new();
        for m in &mods {
            for h in &m.mc_hints {
                if known_mc.is_empty() || known_mc.contains(h) {
                    *votes.entry(h.clone()).or_default() += 1;
                }
            }
        }
        let total: usize = votes.values().sum();
        let mut ranked: Vec<(&String, &usize)> = votes.iter().collect();
        ranked.sort_by(|x, y| y.1.cmp(x.1).then(y.0.matches('.').count().cmp(&x.0.matches('.').count())).then(y.0.cmp(x.0)));
        if let Some((v, n)) = ranked.first() {
            a.mc_version = Some((*v).clone());
            a.mc_confident = **n >= 3 && (**n as f32) >= 0.35 * total as f32;
            a.notes.push(tf!("Версия Minecraft {} — по метаданным {} модов", v, n));
            if !a.mc_confident {
                a.warnings.push(tf!("Версию Minecraft определил неуверенно ({}) — проверьте её перед установкой", v));
            }
        }
    }

    if let Some((l, v)) = meta_loader {
        a.loader = Some(l);
        a.loader_version = Some(v);
    } else {
        let mut cnt: HashMap<Loader, usize> = HashMap::new();
        for m in &mods {
            for l in &m.loaders {
                *cnt.entry(*l).or_default() += 1;
            }
        }
        // Forge и NeoForge в одном jar (мульти-загрузчик): при равенстве выбираем по версии игры ниже
        let best = cnt.iter().max_by(|x, y| x.1.cmp(y.1).then((*x.0 as u8).cmp(&(*y.0 as u8)))).map(|(l, _)| *l);
        a.loader = best;
        if let Some(l) = best {
            a.notes.push(tf!("Загрузчик {} — по файлам модов", l.label()));
        }
    }
    if a.loader.is_none() {
        let minor = a.mc_version.as_deref().and_then(|v| v.split('.').nth(1)).and_then(|x| x.parse::<u32>().ok());
        if minor.map(|m| m <= 12).unwrap_or(false) && a.mod_count > 0 {
            a.loader = Some(Loader::Forge);
            a.notes.push(tr("Для такой старой версии моды работают только на Forge"));
        }
    }
    if let (Some(l), true) = (a.loader, a.mod_count > 0) {
        let bad = mods.iter().filter(|m| !m.loaders.is_empty() && !m.supports(l) && !(l == Loader::NeoForge && m.loaders.contains(&Loader::Forge))).count();
        if bad > 0 {
            a.warnings.push(tf!("{} модов не подходят для загрузчика {} — возможно, выбран не тот загрузчик", bad, l.label()));
        }
    }

    // 3. картинка сборки
    let mut dirs = vec![a.game_root.clone()];
    if root != a.game_root {
        dirs.push(root.to_path_buf());
    }
    if let Some(p) = a.game_root.parent() {
        if p.starts_with(root) && !dirs.contains(&p.to_path_buf()) {
            dirs.push(p.to_path_buf());
        }
    }
    a.icon = find_icon(&dirs);
    if a.icon.is_some() {
        a.notes.push(tr("Нашёл картинку сборки — поставлю на аватар"));
    }

    if looks_like_server(&a.game_root) || looks_like_server(root) {
        a.is_server_pack = true;
        let mut hint = detect_server_core(&a.game_root);
        if hint.core.is_none() && a.game_root != root {
            hint = detect_server_core(root);
        }
        a.server_hint = hint;
        a.notes.push(tr("Похоже на серверную сборку — её можно поставить как локальный сервер"));
    }
    a
}

fn guess_name(source: &Path) -> String {
    let n = if source.is_dir() {
        source.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    } else {
        source.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    };
    let n = n.trim().to_string();
    if n.is_empty() { tr("Моя сборка") } else { n }
}

fn zip_total_size(src: &Path) -> Result<u64> {
    let f = std::fs::File::open(src)?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    let mut total = 0u64;
    for i in 0..z.len() {
        total = total.saturating_add(z.by_index(i)?.size());
    }
    Ok(total)
}

const MAX_UNPACKED: u64 = 12 * 1024 * 1024 * 1024;

/// RAR (RAR4 и RAR5). Пути из архива проходят через `safe_rel`, выход за папку распаковки невозможен.
fn unpack_rar(src: &Path, dst: &Path, p: &SharedProgress) -> Result<()> {
    // первый проход: сколько файлов в архиве (для полоски)
    if let Ok(list) = unrar_ng::Archive::new(src).open_for_listing() {
        let n = list.filter(|h| h.as_ref().map(|x| x.is_file()).unwrap_or(false)).count();
        p.add_files(n as u64);
    }
    let mut total = 0u64;
    let mut archive = unrar_ng::Archive::new(src)
        .open_for_processing()
        .map_err(|e| anyhow!("{}", tf!("не удалось открыть RAR: {}", e)))?;
    loop {
        let Some(header) = archive.read_header().map_err(|e| anyhow!("{}", tf!("RAR повреждён или не читается: {}", e)))? else { break };
        let (is_file, encrypted, size, name) = {
            let e = header.entry();
            (e.is_file(), e.is_encrypted(), e.unpacked_size, e.filename.to_string_lossy().to_string())
        };
        if encrypted {
            bail!("{}", tr("архив защищён паролем — распакуйте его вручную (с паролем) и перетащите папку в лаунчер"));
        }
        archive = if is_file {
            total = total.saturating_add(size);
            if total > MAX_UNPACKED {
                bail!("{}", tf!("архив слишком большой после распаковки ({} ГБ)", total / 1024 / 1024 / 1024));
            }
            p.file_done();
            match modpack::safe_rel(&name) {
                Some(rel) => {
                    let out = dst.join(rel);
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    header.extract_to(&out).map_err(|e| anyhow!("{}", tf!("не удалось распаковать {}: {}", name, e)))?
                }
                None => header.skip().map_err(|e| anyhow!("RAR: {e}"))?,
            }
        } else {
            header.skip().map_err(|e| anyhow!("RAR: {e}"))?
        };
    }
    Ok(())
}

fn unpack_archive(src: &Path, dst: &Path, p: &SharedProgress) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    let l = src.to_string_lossy().to_lowercase();
    if l.ends_with(".7z") {
        p.set_label(&tr("Распаковка 7z (для этого формата процент недоступен)"));
        let mut remaining = modpack::MAX_UNPACK_BYTES;
        let mut file_count = 0usize;
        sevenz_rust2::decompress_file_with_extract_fn(src, dst, |entry, reader, path| {
            if !entry.is_directory() {
                file_count = file_count.saturating_add(1);
                if file_count > modpack::MAX_UNPACK_FILES {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "в архиве слишком много файлов").into());
                }
                if entry.size > remaining {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "архив слишком большой после распаковки").into());
                }
                remaining -= entry.size;
            }

            // Ограничиваем чтение размером, объявленным в заголовке, и проверяем,
            // что поток действительно отдал весь ожидаемый объём.
            let expected = entry.size;
            let mut limited = std::io::Read::take(reader, expected);
            let result = sevenz_rust2::default_entry_extract_fn(entry, &mut limited, path)?;
            if !entry.is_directory() && limited.limit() != 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "часть файла 7z оказалась короче заявленного размера").into());
            }
            Ok(result)
        })
        .map_err(|e| anyhow!("{}", tf!("не удалось распаковать 7z: {}", e)))?;
    } else if l.ends_with(".rar") {
        p.set_label(&tr("Распаковка RAR"));
        unpack_rar(src, dst, p)?;
    } else {
        let total = zip_total_size(src).with_context(|| tr("не удалось прочитать архив (он повреждён или это не ZIP)"))?;
        if total > 12 * 1024 * 1024 * 1024 {
            bail!("{}", tf!("архив слишком большой после распаковки ({} ГБ)", total / 1024 / 1024 / 1024));
        }
        p.set_label(&tr("Распаковка архива"));
        extract_zip_with_progress(src, dst, Some(p)).with_context(|| tr("не удалось распаковать архив"))?;
    }
    Ok(())
}

/// Шаг 1: понять, что за сборка. Архив распаковывается во временную папку.
pub async fn prepare(core: &Core, source: &Path, p: &SharedProgress) -> Result<CustomPlan> {
    p.reset(&tr("Анализ сборки"));
    if !source.exists() {
        bail!("{}", tf!("не найдено: {}", source.display()));
    }
    let name = guess_name(source);
    let lower = source.to_string_lossy().to_lowercase();
    if source.is_file() && (lower.ends_with(".mrpack") || lower.ends_with(".zip")) {
        match modpack::inspect(source) {
            Ok(spec) => {
                let kind = if spec.format == PackFormat::Modrinth { PlanKind::Modrinth } else { PlanKind::CurseForge };
                return Ok(CustomPlan {
                    kind,
                    source: source.to_path_buf(),
                    staging: None,
                    game_root: source.to_path_buf(),
                    mods_in_root: false,
                    name: if spec.name.is_empty() { name } else { spec.name.clone() },
                    mc_version: Some(spec.mc_version.clone()),
                    mc_confident: true,
                    loader: Some(spec.loader),
                    loader_version: if spec.loader_version.is_empty() { None } else { Some(spec.loader_version.clone()) },
                    icon: None,
                    mod_count: spec.files.len(),
                    notes: vec![tf!(
                        "Распознал готовую сборку {} — установлю по её описанию",
                        if kind == PlanKind::Modrinth { "Modrinth" } else { "CurseForge" }
                    )],
                    warnings: vec![],
                    is_server_pack: false,
                    server_hint: ServerHint::default(),
                });
            }
            Err(error) => {
                // Не превращаем распознанный, но неподдерживаемый mrpack/CurseForge pack
                // в обычный ZIP: иначе он мог бы обойти проверку типа загрузчика.
                let is_standard = lower.ends_with(".mrpack")
                    || modpack::has_standard_manifest(source).unwrap_or(false);
                if is_standard {
                    return Err(error);
                }
            }
        }
    }
    let (root, staging) = if source.is_dir() {
        (source.to_path_buf(), None)
    } else {
        let st = core.paths.cache_dir().join("unpack").join(format!("{}-{}", now_secs(), std::process::id()));
        p.reset(&tr("Распаковка архива"));
        let (s, d, pp) = (source.to_path_buf(), st.clone(), p.clone());
        let r = tokio::task::spawn_blocking(move || unpack_archive(&s, &d, &pp)).await?;
        if let Err(e) = r {
            let _ = std::fs::remove_dir_all(&st);
            return Err(e);
        }
        (st.clone(), Some(st))
    };
    p.reset(&tr("Анализ сборки: определяю версию игры, загрузчик, картинку…"));
    let known: HashSet<String> = crate::mojang::manifest::load_manifest(&core.paths, &core.http)
        .await
        .map(|m| m.versions.into_iter().map(|v| v.id).collect())
        .unwrap_or_default();
    let r2 = root.clone();
    let a = tokio::task::spawn_blocking(move || analyze_dir(&r2, &known)).await?;
    Ok(CustomPlan {
        kind: PlanKind::Generic,
        source: source.to_path_buf(),
        staging,
        game_root: a.game_root,
        mods_in_root: a.mods_in_root,
        name,
        mc_version: a.mc_version,
        mc_confident: a.mc_confident,
        loader: a.loader,
        loader_version: a.loader_version,
        icon: a.icon,
        mod_count: a.mod_count,
        notes: a.notes,
        warnings: a.warnings,
        is_server_pack: a.is_server_pack,
        server_hint: a.server_hint,
    })
}

/// Убирает временную папку распаковки.
pub fn discard(plan: &CustomPlan) {
    if let Some(s) = &plan.staging {
        let _ = std::fs::remove_dir_all(s);
    }
}

/// Версия Minecraft по версии NeoForge: 21.1.172 → 1.21.1; 21.0.5 → 1.21.
fn neoforge_mc(v: &str) -> Option<String> {
    let mut it = v.split('-').next()?.split('.');
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    if (19..26).contains(&major) {
        return Some(if minor == 0 { format!("1.{major}") } else { format!("1.{major}.{minor}") });
    }
    if major >= 26 {
        let patch: u32 = it.next().unwrap_or("0").parse().ok()?;
        // NeoForge 26.x uses four components: the first three identify the game line.
        return Some(if patch == 0 {
            format!("{major}.{minor}")
        } else {
            format!("{major}.{minor}.{patch}")
        });
    }
    None
}

/// `-Xmx6G` / `-Xmx4096M` → МБ.
pub fn parse_xmx(text: &str) -> Option<u32> {
    let re = regex::Regex::new(r"-Xmx(\d+)([GgMm])").unwrap();
    let c = re.captures(text)?;
    let n: u32 = c[1].parse().ok()?;
    Some(if c[2].eq_ignore_ascii_case("g") { n.saturating_mul(1024) } else { n })
}

/// Определяет ядро сервера, версию игры и память по файлам серверной сборки.
pub fn detect_server_core(root: &Path) -> ServerHint {
    let mut hint = ServerHint::default();
    let names: Vec<String> = std::fs::read_dir(root)
        .map(|rd| rd.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    let forge = regex::Regex::new(r"^forge-(1\.\d+(?:\.\d+)?)-([\w.\-]+?)(?:-universal|-installer|-server|-shim)?\.jar$").unwrap();
    let neo = regex::Regex::new(r"^neoforge-([\d.]+(?:-beta)?)(?:-universal|-installer|-server|-shim)?\.jar$").unwrap();
    let paper = regex::Regex::new(r"^(paper|purpur)-(1\.\d+(?:\.\d+)?)-(\d+)\.jar$").unwrap();

    // Ignore Maven metadata files and inspect only version directories.
    let sub = |p: &str| {
        let mut versions: Vec<String> = std::fs::read_dir(root.join(p))
            .ok()?
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        versions.sort();
        versions.pop()
    };

    // NeoForge 1.20.1 used net/neoforged/forge, so its root Forge-named JAR
    // must not be detected as Minecraft Forge when that directory is present.
    if let Some(version) = sub("libraries/net/neoforged/forge") {
        if let Some((mc, loader_version)) = version.split_once('-') {
            hint.core = Some(ServerCore::NeoForge);
            hint.mc_version = Some(mc.to_string());
            hint.core_version = Some(loader_version.to_string());
        }
    }

    for n in &names {
        if hint.core.is_some() {
            break;
        }
        if let Some(c) = forge.captures(n) {
            hint.core = Some(ServerCore::Forge);
            hint.mc_version = Some(c[1].to_string());
            hint.core_version = Some(c[2].to_string());
        } else if let Some(c) = neo.captures(n) {
            hint.core = Some(ServerCore::NeoForge);
            hint.mc_version = neoforge_mc(&c[1]);
            hint.core_version = Some(c[1].to_string());
        } else if let Some(c) = paper.captures(n) {
            hint.core = Some(if &c[1] == "paper" { ServerCore::Paper } else { ServerCore::Purpur });
            hint.mc_version = Some(c[2].to_string());
            hint.core_version = Some(c[3].to_string());
        }
        if hint.core.is_some() {
            break;
        }
    }
    if hint.core.is_none() && names.iter().any(|n| n.starts_with("fabric-server-launch")) {
        hint.core = Some(ServerCore::Fabric);
    }
    if hint.core.is_none() {
        // установщики Forge/NeoForge кладут версию в libraries/…
        if let Some(d) = sub("libraries/net/minecraftforge/forge") {
            if let Some((mc, v)) = d.split_once('-') {
                hint.core = Some(ServerCore::Forge);
                hint.mc_version = Some(mc.to_string());
                hint.core_version = Some(v.to_string());
            }
        } else if let Some(d) = sub("libraries/net/neoforged/neoforge") {
            hint.core = Some(ServerCore::NeoForge);
            hint.mc_version = neoforge_mc(&d);
            hint.core_version = Some(d);
        }
    }
    if hint.core.is_none() {
        let vanilla = regex::Regex::new(r"^minecraft_server\.(1\.\d+(?:\.\d+)?)\.jar$").unwrap();
        if let Some(c) = names.iter().find_map(|n| vanilla.captures(n)) {
            hint.core = Some(ServerCore::Vanilla);
            hint.mc_version = Some(c[1].to_string());
        } else if names.iter().any(|n| n == "server.jar") {
            hint.core = Some(ServerCore::Vanilla);
        }
    }
    for f in ["user_jvm_args.txt", "start.bat", "run.bat", "start.sh", "run.sh"] {
        if let Ok(t) = std::fs::read_to_string(root.join(f)) {
            if let Some(m) = parse_xmx(&t) {
                hint.memory_mb = Some(m);
                break;
            }
        }
    }
    hint
}

/// Копирует игровые файлы в сборку, пропуская мусор. Возвращает число файлов.
pub fn copy_game_files(src: &Path, dst: &Path, mods_in_root: bool) -> Result<usize> {
    copy_files(src, dst, mods_in_root, false, None)
}

/// Серверная сборка: без корневых jar (ядро ставит лаунчер), без eula.txt (принимает пользователь) и скриптов запуска.
pub fn copy_server_files(src: &Path, dst: &Path) -> Result<usize> {
    copy_files(src, dst, false, true, None)
}

fn copy_files(src: &Path, dst: &Path, mods_in_root: bool, server: bool, prog: Option<&SharedProgress>) -> Result<usize> {
    struct Opts<'a> {
        mods_in_root: bool,
        server: bool,
        dry: bool,
        prog: Option<&'a SharedProgress>,
    }
    fn walk(src: &Path, dst: &Path, top: bool, o: &Opts, count: &mut usize) -> Result<()> {
        if !o.dry {
            std::fs::create_dir_all(dst)?;
        }
        for e in std::fs::read_dir(src)?.flatten() {
            let p = e.path();
            let name = lower_name(&p);
            let ft = e.file_type()?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                walk(&p, &dst.join(e.file_name()), false, o, count)?;
            } else {
                let is_jar = name.ends_with(".jar") || name.ends_with(".jar.disabled");
                if SKIP_FILES.contains(&name.as_str()) || name.starts_with("hs_err_pid") {
                    continue;
                }
                if top && [".exe", ".bat", ".cmd", ".sh", ".msi"].iter().any(|x| name.ends_with(x)) {
                    continue;
                }
                if o.server && top && (is_jar || name == "eula.txt" || name == "user_jvm_args.txt") {
                    continue;
                }
                if !o.dry {
                    let target = if top && o.mods_in_root && is_jar { dst.join("mods").join(e.file_name()) } else { dst.join(e.file_name()) };
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::copy(&p, &target)?;
                    if let Some(pr) = o.prog {
                        pr.file_done();
                    }
                }
                *count += 1;
            }
        }
        Ok(())
    }
    if let Some(pr) = prog {
        let mut n = 0;
        walk(src, dst, true, &Opts { mods_in_root, server, dry: true, prog: None }, &mut n)?;
        pr.add_files(n as u64);
    }
    let mut count = 0;
    walk(src, dst, true, &Opts { mods_in_root, server, dry: false, prog }, &mut count)?;
    Ok(count)
}

/// Шаг 2: создать сборку и разложить файлы.
pub async fn install(core: &Core, plan: &CustomPlan, choice: &InstallChoice, p: &SharedProgress) -> Result<ImportReport> {
    let res = install_inner(core, plan, choice, p).await;
    discard(plan);
    res
}

async fn install_inner(core: &Core, plan: &CustomPlan, choice: &InstallChoice, p: &SharedProgress) -> Result<ImportReport> {
    if plan.kind != PlanKind::Generic {
        let mut rep = modpack::import(core, &plan.source, Some(&choice.name), p).await?;
        let mut notes = plan.notes.clone();
        notes.extend(rep.notes);
        rep.notes = notes;
        return Ok(rep);
    }
    // версия загрузчика: из сборки (если подходит) или последняя
    let lv = if choice.loader == Loader::Vanilla {
        None
    } else {
        let wanted = choice.loader_version.clone().or_else(|| if Some(choice.loader) == plan.loader { plan.loader_version.clone() } else { None });
        match wanted {
            Some(w) => {
                let list = crate::loaders::list_loader_versions(&core.http, choice.loader, &choice.mc_version)
                    .await
                    .with_context(|| tf!("не удалось получить совместимые версии {}", choice.loader.label()))?;
                Some(modpack::resolve_loader_version(&list, &w, choice.loader, &choice.mc_version)?)
            }
            None => None,
        }
    };
    let inst = core.create_instance(&choice.name, &choice.mc_version, choice.loader, lv, p).await?;
    let game_dir = instance::game_dir(&core.paths, &inst.id);

    p.reset(&tr("Раскладываю файлы сборки по папкам"));
    let (src, dst, mir, pp) = (plan.game_root.clone(), game_dir.clone(), plan.mods_in_root, p.clone());
    let copied = tokio::task::spawn_blocking(move || copy_files(&src, &dst, mir, false, Some(&pp))).await??;

    let mut notes = plan.notes.clone();
    let mut warnings = plan.warnings.clone();
    notes.push(tf!("Скопировано файлов: {}", copied));

    if let Some(icon) = &plan.icon {
        match instance::set_icon_from_file(&core.paths, &inst.id, icon) {
            Ok(()) => notes.push(tr("Картинка сборки установлена на аватар")),
            Err(e) => warnings.push(tf!("Не удалось использовать картинку: {}", format!("{e:#}"))),
        }
    }

    // автоисправление очевидного: дубликаты одного мода
    let mods_dir = game_dir.join("mods");
    let mods = scan::scan_dir(&mods_dir);
    let ctx = CrashContext {
        side: GameSide::Client,
        mc_version: choice.mc_version.clone(),
        loader: choice.loader,
        java_major: None,
        required_java: None,
        memory_mb: core.config.default_memory_mb,
        max_memory_mb: crate::play::max_memory_mb(),
        mods,
    };
    let plan_fix = crash::analyze(&ctx, &CrashInput::default());
    let dups: Vec<Action> = plan_fix
        .findings
        .iter()
        .filter(|f| f.id == "duplicate-mod")
        .flat_map(|f| f.actions.clone())
        .collect();
    if !dups.is_empty() {
        let mut settings = crash::RepairSettings::default();
        let rep = crash::apply_local(&dups, &mods_dir, &game_dir.join("config"), &mut settings);
        for d in rep.done {
            notes.push(tf!("{} (дубликат, можно включить обратно в списке модов)", d));
        }
    }
    Ok(ImportReport { instance: inst, installed: copied, overrides: 0, manual: warnings, manual_files: Vec::new(), notes })
}

/// Ставит серверную сборку как локальный сервер: ядро — лаунчером, файлы (моды, конфиги, мир) — из сборки.
pub async fn install_server_pack(core: &Core, plan: &CustomPlan, choice: &ServerChoice, p: &SharedProgress) -> Result<ServerImport> {
    let res = install_server_inner(core, plan, choice, p).await;
    discard(plan);
    res
}

async fn install_server_inner(core: &Core, plan: &CustomPlan, choice: &ServerChoice, p: &SharedProgress) -> Result<ServerImport> {
    p.reset(&tr("Создание сервера"));
    let core_version = choice.core_version.clone().or_else(|| if Some(choice.core) == plan.server_hint.core { plan.server_hint.core_version.clone() } else { None });
    // версия ядра из сборки приводится к формату списка версий
    let core_version = match (&core_version, choice.core.loader()) {
        (Some(w), Some(l)) => {
            let list = crate::loaders::list_loader_versions(&core.http, l, &choice.mc_version)
                .await
                .with_context(|| tf!("не удалось получить совместимые версии {}", l.label()))?;
            Some(modpack::resolve_loader_version(&list, w, l, &choice.mc_version)?)
        }
        (v, _) => v.clone(),
    };
    let mut entry = server::create(&core.paths, &choice.name, &choice.mc_version, choice.core, core_version)?;
    if let Some(mb) = plan.server_hint.memory_mb {
        entry.memory_mb = mb.clamp(1024, crate::play::max_memory_mb().max(2048));
        server::save(&core.paths, &entry)?;
    }
    core.install_server(&entry, p).await.map_err(|e| anyhow!("{}", tf!("сервер «{}» создан, но ядро не установилось: {}", entry.name, format!("{e:#}"))))?;

    p.reset(&tr("Раскладываю файлы сервера по папкам"));
    let dir = server::data_dir(&core.paths, &entry.id);
    let (src, dst, pp) = (plan.game_root.clone(), dir.clone(), p.clone());
    let copied = tokio::task::spawn_blocking(move || copy_files(&src, &dst, false, true, Some(&pp))).await??;
    std::fs::create_dir_all(dir.join("mods"))?;

    let mut notes = plan.notes.clone();
    notes.push(tf!("Скопировано файлов: {}", copied));
    notes.push(tf!("Ядро {} установлено лаунчером; EULA нужно принять самому", entry.core.info().name));
    let mut warnings = plan.warnings.clone();
    if plan.server_hint.core.is_some() && plan.server_hint.core != Some(choice.core) {
        warnings.push(tr("Выбранное ядро отличается от того, что было в сборке — моды могут не запуститься"));
    }
    Ok(ServerImport { entry, copied, notes, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::scan::tests::make_jar;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ferrum-test-custom-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn fabric_jar(id: &str, mc: &str) -> Vec<u8> {
        make_jar(&[("fabric.mod.json", format!(r#"{{"id":"{id}","name":"{id}","version":"1.0","depends":{{"minecraft":"~{mc}"}}}}"#).as_bytes())])
    }

    #[test]
    fn neoforge_version_to_minecraft_supports_old_and_new_schemes() {
        assert_eq!(neoforge_mc("21.1.172"), Some("1.21.1".into()));
        assert_eq!(neoforge_mc("20.2.93"), Some("1.20.2".into()));
        assert_eq!(neoforge_mc("26.1.0.10-beta"), Some("26.1".into()));
        assert_eq!(neoforge_mc("26.4.1.4-beta"), Some("26.4.1".into()));
    }

    #[test]
    fn legacy_neoforge_server_directory_is_not_mistaken_for_forge() {
        let dir = tmp("legacy-neo-server");
        let path = dir.join("libraries/net/neoforged/forge/1.20.1-47.1.106");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(dir.join("forge-1.20.1-47.1.106-universal.jar"), b"stub").unwrap();
        let hint = detect_server_core(&dir);
        assert_eq!(hint.core, Some(ServerCore::NeoForge));
        assert_eq!(hint.mc_version.as_deref(), Some("1.20.1"));
        assert_eq!(hint.core_version.as_deref(), Some("47.1.106"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_nested_game_root_icon_and_versions() {
        let d = tmp("nested");
        // Обёртка: MyPack-1.2/.minecraft/{mods,config}
        let base = d.join("MyPack-1.2").join(".minecraft");
        for (i, id) in ["a", "b", "c", "d"].iter().enumerate() {
            put(&base.join("mods").join(format!("{id}.jar")), &fabric_jar(id, if i == 3 { "1.19.4" } else { "1.20.1" }));
        }
        put(&base.join("config").join("x.toml"), b"x");
        put(&base.join("logs").join("latest.log"), b"junk");
        put(&d.join("MyPack-1.2").join("icon.png"), &vec![1u8; 3000]);
        let known: HashSet<String> = ["1.20.1", "1.19.4"].iter().map(|s| s.to_string()).collect();
        let a = analyze_dir(&d, &known);
        assert_eq!(a.game_root, base);
        assert_eq!(a.mod_count, 4);
        assert_eq!(a.mc_version.as_deref(), Some("1.20.1"));
        assert!(a.mc_confident);
        assert_eq!(a.loader, Some(Loader::Fabric));
        assert!(a.icon.as_ref().map(|p| lower_name(p) == "icon.png").unwrap_or(false));
        assert!(a.warnings.is_empty(), "{:?}", a.warnings);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mods_only_archive_and_old_forge_default() {
        let d = tmp("modsonly");
        let old = br#"[{"modid":"m","name":"M","version":"1","mcversion":"1.7.10"}]"#;
        for n in ["a.jar", "b.jar", "c.jar"] {
            put(&d.join(n), &make_jar(&[("mcmod.info", old)]));
        }
        let known: HashSet<String> = ["1.7.10"].iter().map(|s| s.to_string()).collect();
        let a = analyze_dir(&d, &known);
        assert!(a.mods_in_root);
        assert_eq!(a.mc_version.as_deref(), Some("1.7.10"));
        assert_eq!(a.loader, Some(Loader::Forge));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn metadata_beats_guessing_and_prism_layout() {
        let d = tmp("prism");
        put(&d.join("mmc-pack.json"), br#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.2.0"}]}"#);
        put(&d.join("instance.cfg"), b"name=X");
        put(&d.join("minecraft").join("mods").join("z.jar"), &fabric_jar("z", "1.16.5"));
        put(&d.join("minecraft").join("options.txt"), b"o");
        let a = analyze_dir(&d, &HashSet::new());
        assert_eq!(a.game_root, d.join("minecraft"));
        assert_eq!((a.mc_version.as_deref(), a.loader, a.loader_version.as_deref()), (Some("1.20.1"), Some(Loader::Forge), Some("47.2.0")));
        // fabric-мод в forge-сборке — предупреждение
        assert!(a.warnings.iter().any(|w| w.contains("не подходят")), "{:?}", a.warnings);
        let (m, l) = parse_cf_instance(r#"{"gameVersion":"1.12.2","baseModLoader":{"name":"forge-14.23.5.2860"}}"#);
        assert_eq!((m.as_deref(), l), (Some("1.12.2"), Some((Loader::Forge, "14.23.5.2860".to_string()))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn icon_choice_and_server_detection() {
        let d = tmp("icon");
        put(&d.join("banner_big.png"), &vec![0u8; 3000]);
        put(&d.join("other.jpg"), &vec![0u8; 3000]);
        assert!(find_icon(&[d.clone()]).is_none(), "две неименованные картинки — не гадаем");
        std::fs::remove_file(d.join("other.jpg")).unwrap();
        assert!(find_icon(&[d.clone()]).is_some(), "единственная картинка подходит");
        put(&d.join("Logo.PNG"), &vec![0u8; 3000]);
        assert!(lower_name(&find_icon(&[d.clone()]).unwrap()) == "logo.png");
        let s = tmp("server");
        put(&s.join("server.properties"), b"a=b");
        assert!(looks_like_server(&s));
        put(&s.join("options.txt"), b"x");
        assert!(!looks_like_server(&s));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&s);
    }

    #[test]
    fn copy_skips_junk_and_places_loose_mods() {
        let d = tmp("copy");
        let src = d.join("src");
        put(&src.join("loose.jar"), b"j");
        put(&src.join("start.bat"), b"b");
        put(&src.join("config").join("a.cfg"), b"c");
        put(&src.join("logs").join("latest.log"), b"l");
        put(&src.join("saves").join("W").join("level.dat"), b"w");
        put(&src.join("instance.cfg"), b"i");
        let dst = d.join("dst");
        let n = copy_game_files(&src, &dst, true).unwrap();
        assert_eq!(n, 3);
        assert!(dst.join("mods/loose.jar").exists() && dst.join("config/a.cfg").exists() && dst.join("saves/W/level.dat").exists());
        assert!(!dst.join("logs").exists() && !dst.join("start.bat").exists() && !dst.join("instance.cfg").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_server_cores() {
        let d = tmp("srvcore");
        put(&d.join("forge-1.7.10-10.13.4.1614-1.7.10-universal.jar"), b"x");
        put(&d.join("start.bat"), b"java -Xmx6G -jar forge.jar nogui");
        let h = detect_server_core(&d);
        assert_eq!(h.core, Some(ServerCore::Forge));
        assert_eq!((h.mc_version.as_deref(), h.core_version.as_deref()), (Some("1.7.10"), Some("10.13.4.1614-1.7.10")));
        assert_eq!(h.memory_mb, Some(6144));

        let n = tmp("srvneo");
        put(&n.join("libraries/net/neoforged/neoforge/21.1.172/x.txt"), b"x");
        let h = detect_server_core(&n);
        assert_eq!((h.core, h.mc_version.as_deref(), h.core_version.as_deref()), (Some(ServerCore::NeoForge), Some("1.21.1"), Some("21.1.172")));

        let m = tmp("srvmodern");
        put(&m.join("libraries/net/minecraftforge/forge/1.20.1-47.3.0/win_args.txt"), b"x");
        let h = detect_server_core(&m);
        assert_eq!((h.core, h.mc_version.as_deref(), h.core_version.as_deref()), (Some(ServerCore::Forge), Some("1.20.1"), Some("47.3.0")));

        let pp = tmp("srvpaper");
        put(&pp.join("paper-1.20.4-496.jar"), b"x");
        let h = detect_server_core(&pp);
        assert_eq!((h.core, h.mc_version.as_deref(), h.core_version.as_deref()), (Some(ServerCore::Paper), Some("1.20.4"), Some("496")));

        let f = tmp("srvfabric");
        put(&f.join("fabric-server-launch.jar"), b"x");
        assert_eq!(detect_server_core(&f).core, Some(ServerCore::Fabric));
        let v = tmp("srvvanilla");
        put(&v.join("minecraft_server.1.12.2.jar"), b"x");
        let h = detect_server_core(&v);
        assert_eq!((h.core, h.mc_version.as_deref()), (Some(ServerCore::Vanilla), Some("1.12.2")));
        assert_eq!(detect_server_core(&tmp("srvnone")).core, None);
        assert_eq!(parse_xmx("-Xmx4096M"), Some(4096));
        assert_eq!(neoforge_mc("21.0.5"), Some("1.21".into()));
        for x in [d, n, m, pp, f, v] {
            let _ = std::fs::remove_dir_all(x);
        }
    }

    #[test]
    fn server_pack_analysis_and_copy() {
        let d = tmp("srvpack");
        put(&d.join("server.properties"), b"server-port=25565");
        put(&d.join("eula.txt"), b"eula=true");
        put(&d.join("forge-1.20.1-47.3.0-shim.jar"), b"x");
        put(&d.join("run.bat"), b"java @user_jvm_args.txt");
        put(&d.join("user_jvm_args.txt"), b"-Xmx8G");
        put(&d.join("mods/a.jar"), &fabric_jar("a", "1.20.1"));
        put(&d.join("config/c.toml"), b"c");
        put(&d.join("world/level.dat"), b"w");
        let a = analyze_dir(&d, &HashSet::new());
        assert!(a.is_server_pack);
        assert_eq!(a.server_hint.core, Some(ServerCore::Forge));
        assert_eq!(a.server_hint.memory_mb, Some(8192));
        let dst = tmp("srvpack-out");
        let n = copy_server_files(&d, &dst).unwrap();
        assert!(dst.join("mods/a.jar").exists() && dst.join("config/c.toml").exists() && dst.join("world/level.dat").exists() && dst.join("server.properties").exists());
        assert!(!dst.join("eula.txt").exists(), "EULA принимает только пользователь");
        assert!(!dst.join("forge-1.20.1-47.3.0-shim.jar").exists() && !dst.join("run.bat").exists() && !dst.join("user_jvm_args.txt").exists());
        assert_eq!(n, 4);
        // клиентская сборка (есть options.txt) серверной не считается
        put(&d.join("options.txt"), b"x");
        assert!(!analyze_dir(&d, &HashSet::new()).is_server_pack);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn unpack_real_rar_archives() {
        let d = tmp("rar");
        let f = d.join("pack5.rar");
        put(&f, include_bytes!("fixtures/pack5.rar"));
        let out = d.join("out");
        unpack_archive(&f, &out, &crate::progress::Progress::new()).unwrap_or_else(|e| panic!("{e:#}"));
        fn tree(p: &Path, acc: &mut Vec<String>) {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    acc.push(e.path().display().to_string());
                    tree(&e.path(), acc);
                }
            }
        }
        let mut listing = Vec::new();
        tree(&d, &mut listing);
        assert!(out.join("Pack/mods/a.jar").exists(), "содержимое: {listing:#?}");
        assert_eq!(std::fs::read(out.join("Pack/mods/a.jar")).unwrap(), b"jar-a");
        assert_eq!(std::fs::read(out.join("Pack/config/c.cfg")).unwrap(), b"a=1");
        // кириллица в путях
        assert!(out.join("Сборка/mods/m.jar").exists(), "содержимое: {listing:#?}");
        assert_eq!(std::fs::read(out.join("Сборка/mods/m.jar")).unwrap(), b"jar-m");
        // распакованное узнаётся как сборка
        assert!(find_game_root(&out).is_some());
        // защищённый паролем — понятная ошибка
        let enc = d.join("enc.rar");
        put(&enc, include_bytes!("fixtures/enc.rar"));
        let err = unpack_archive(&enc, &d.join("out-enc"), &crate::progress::Progress::new()).unwrap_err().to_string();
        assert!(err.contains("паролем"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unpack_reports_file_progress() {
        let d = tmp("unpackprog");
        let z = d.join("p.zip");
        put(&z, &make_jar(&[("a/1.txt", b"1"), ("a/2.txt", b"2"), ("a/3.txt", b"3")]));
        let p = crate::progress::Progress::new();
        p.reset("t");
        unpack_archive(&z, &d.join("out"), &p).unwrap();
        let s = p.snapshot();
        assert_eq!((s.files_done, s.files_total), (3, 3));
        assert!((s.fraction - 1.0).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unpack_zip_and_reject_rar() {
        let d = tmp("unpack");
        let z = d.join("pack.zip");
        put(&z, &make_jar(&[("Pack/mods/a.jar", b"x"), ("Pack/config/c.cfg", b"y")]));
        let out = d.join("out");
        unpack_archive(&z, &out, &crate::progress::Progress::new()).unwrap();
        assert!(out.join("Pack/mods/a.jar").exists());
        assert_eq!(find_game_root(&out), Some(out.join("Pack")), "обёртка Pack/ пропускается");
        let rar = d.join("x.rar");
        put(&rar, b"Rar!");
        assert!(unpack_archive(&rar, &d.join("o2"), &crate::progress::Progress::new()).unwrap_err().to_string().contains("RAR"), "битый RAR — понятная ошибка");
        let _ = std::fs::remove_dir_all(&d);
    }
}
