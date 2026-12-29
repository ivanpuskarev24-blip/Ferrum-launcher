//! Авторские сборки: автор публикует сборку в приватный GitHub-репозиторий (как зашифрованный архив),
//! остальные пользователи Ferrum видят каталог и ставят сборки прямо из лаунчера.
//! Репозиторий и ключи вшиваются при сборке (секреты CI), в исходниках их нет.
use crate::instance::{self, Instance};
use crate::loaders::Loader;
use crate::paths::Paths;
use crate::play::Core;
use crate::progress::SharedProgress;
use crate::{i18n::tr, tf};
use anyhow::{anyhow, bail, Result};
use chacha20poly1305::aead::stream::{DecryptorBE32, EncryptorBE32};
use chacha20poly1305::aead::KeyInit;
use chacha20poly1305::ChaCha20Poly1305;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const BUILTIN_REPO: &str = match option_env!("FERRUM_PACKS_REPO") { Some(v) => v, None => "" };
const BUILTIN_TOKEN: &str = match option_env!("FERRUM_PACKS_TOKEN") { Some(v) => v, None => "" };
const BUILTIN_KEY: &str = match option_env!("FERRUM_PACKS_KEY") { Some(v) => v, None => "" };

const MAGIC: &[u8; 5] = b"FRMP1";
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const META_NAME: &str = "ferrum-pack.json";
/// Что попадает в сборку автора (миры, логи, скриншоты — нет).
const INCLUDE_DIRS: [&str; 8] = ["mods", "config", "defaultconfigs", "resourcepacks", "shaderpacks", "kubejs", "scripts", "datapacks"];

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PackMeta {
    pub id: String,
    pub name: String,
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub updated: u64,
    /// Размер файла в каталоге (заполняется при чтении списка).
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub asset_id: u64,
    /// Номера файлов-частей (большая сборка режется на куски по ~45 МБ: так загрузка на GitHub надёжнее).
    #[serde(default, skip_serializing)]
    pub parts: Vec<u64>,
    /// Размеры частей в том же порядке (нужны, чтобы не качать готовую часть заново).
    #[serde(default, skip_serializing)]
    pub part_sizes: Vec<u64>,
    /// GitHub-пользователь, создавший релиз. Не входит в метаданные публикации.
    #[serde(skip)]
    pub publisher: String,
    #[serde(skip)]
    pub is_mine: bool,
}

/// Размер одной части при загрузке на GitHub.
const PART_SIZE: u64 = 45 * 1024 * 1024;

/// Каталог настроен в этой сборке лаунчера (репозиторий и ключ шифрования вшиты; токен чтения необязателен —
/// для публичного репозитория он только поднимает лимит запросов GitHub).
pub fn configured() -> bool {
    !BUILTIN_REPO.trim().is_empty() && !BUILTIN_KEY.trim().is_empty()
}

fn key() -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"ferrum-pack-key-v1");
    h.update(BUILTIN_KEY.trim().as_bytes());
    h.finalize().into()
}

// ---------- шифрование ----------

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = r.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

pub fn encrypt_file(src: &Path, dst: &Path, key: &[u8; 32]) -> Result<()> {
    let mut nonce = [0u8; 7];
    let mut h = Sha256::new();
    h.update(key);
    h.update(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(src.to_string_lossy().as_bytes());
    nonce.copy_from_slice(&h.finalize()[..7]);
    let mut enc = Some(EncryptorBE32::from_aead(ChaCha20Poly1305::new(key.into()), (&nonce).into()));
    let mut r = std::io::BufReader::new(std::fs::File::open(src)?);
    let mut w = std::io::BufWriter::new(std::fs::File::create(dst)?);
    w.write_all(MAGIC)?;
    w.write_all(&nonce)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = read_full(&mut r, &mut buf)?;
        if n == CHUNK {
            let out = enc.as_mut().unwrap().encrypt_next(&buf[..]).map_err(|_| anyhow!("encrypt"))?;
            w.write_all(&out)?;
        } else {
            let out = enc.take().unwrap().encrypt_last(&buf[..n]).map_err(|_| anyhow!("encrypt"))?;
            w.write_all(&out)?;
            break;
        }
    }
    w.flush()?;
    Ok(())
}

pub fn decrypt_file(src: &Path, dst: &Path, key: &[u8; 32]) -> Result<()> {
    let bad = || anyhow!("{}", tr("файл сборки повреждён или создан другим лаунчером"));
    let mut r = std::io::BufReader::new(std::fs::File::open(src)?);
    let mut head = [0u8; 12];
    r.read_exact(&mut head).map_err(|_| bad())?;
    if &head[..5] != MAGIC {
        return Err(bad());
    }
    let mut dec = Some(DecryptorBE32::from_aead(ChaCha20Poly1305::new(key.into()), (&head[5..12]).into()));
    let mut w = std::io::BufWriter::new(std::fs::File::create(dst)?);
    let mut buf = vec![0u8; CHUNK + TAG];
    loop {
        let n = read_full(&mut r, &mut buf)?;
        if n == CHUNK + TAG {
            let out = dec.as_mut().unwrap().decrypt_next(&buf[..]).map_err(|_| bad())?;
            w.write_all(&out)?;
        } else {
            let out = dec.take().unwrap().decrypt_last(&buf[..n]).map_err(|_| bad())?;
            w.write_all(&out)?;
            break;
        }
    }
    w.flush()?;
    Ok(())
}

// ---------- упаковка сборки ----------

fn add_dir(zw: &mut zip::ZipWriter<std::fs::File>, root: &Path, dir: &Path, count: &mut usize) -> Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        let path = e.path();
        // символические ссылки не разворачиваем: иначе в сборку могут попасть чужие файлы
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            add_dir(zw, root, &path, count)?;
        } else if ft.is_file() && !path.to_string_lossy().ends_with(".disabled") {
            let rel = path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zw.start_file(rel, opts)?;
            std::io::copy(&mut std::io::BufReader::new(std::fs::File::open(&path)?), zw)?;
            *count += 1;
        }
    }
    Ok(())
}

/// Собирает zip из папки игры сборки. Возвращает число файлов.
pub fn export_instance(paths: &Paths, inst: &Instance, meta: &PackMeta, out: &Path) -> Result<usize> {
    let gd = instance::game_dir(paths, &inst.id);
    let mut zw = zip::ZipWriter::new(std::fs::File::create(out)?);
    zw.start_file(META_NAME, zip::write::SimpleFileOptions::default())?;
    zw.write_all(serde_json::to_string_pretty(meta)?.as_bytes())?;
    let mut count = 0;
    for d in INCLUDE_DIRS {
        let p = gd.join(d);
        if p.is_dir() {
            add_dir(&mut zw, &gd, &p, &mut count)?;
        }
    }
    zw.finish()?;
    Ok(count)
}

/// Распаковывает файлы сборки в папку игры (только разрешённые папки, без выхода за пределы).
pub fn extract_pack(zip_path: &Path, game_dir: &Path) -> Result<usize> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    let mut n = 0;
    let mut budget = crate::modpack::MAX_UNPACK_BYTES;
    for i in 0..z.len() {
        if n >= crate::modpack::MAX_UNPACK_FILES {
            bail!("{}", tr("в архиве слишком много файлов — отменено"));
        }
        let mut f = z.by_index(i)?;
        if f.is_dir() {
            continue;
        }
        let Some(rel) = f.enclosed_name() else { continue };
        let first = rel.components().next().map(|c| c.as_os_str().to_string_lossy().to_string()).unwrap_or_default();
        if !INCLUDE_DIRS.contains(&first.as_str()) {
            continue;
        }
        let dest = game_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::modpack::copy_limited(&mut f, &mut std::fs::File::create(&dest)?, &mut budget)?;
        n += 1;
    }
    Ok(n)
}

fn read_meta(zip_path: &Path) -> Result<PackMeta> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    let mut s = String::new();
    z.by_name(META_NAME).map_err(|_| anyhow!("{}", tr("в архиве нет описания сборки")))?.read_to_string(&mut s)?;
    Ok(serde_json::from_str(&s)?)
}

// ---------- GitHub ----------

fn req(c: &reqwest::Client, m: reqwest::Method, url: &str, token: &str) -> reqwest::RequestBuilder {
    let b = c.request(m, url).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28");
    if token.trim().is_empty() { b } else { b.header("Authorization", format!("Bearer {}", token.trim())) }
}

async fn check(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["message"].as_str().map(|s| s.to_string())).unwrap_or_default();
        bail!("{}", tf!("каталог сборок ответил {}: {}", status, msg));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn current_user_login(c: &reqwest::Client, token: &str) -> Result<String> {
    if token.trim().is_empty() {
        bail!("{}", tr("для управления своими сборками укажите токен GitHub в настройках"));
    }
    let user = check(req(c, reqwest::Method::GET, "https://api.github.com/user", token).send().await?).await?;
    user["login"].as_str().map(str::to_string).ok_or_else(|| anyhow!("{}", tr("GitHub не сообщил имя пользователя для токена")))
}

/// Список опубликованных сборок.
/// `own_token` — токен автора из настроек (если есть): с токеном лимит GitHub 5000 запросов в час вместо 60.
/// Последний удачный ответ сохраняется и показывается, когда GitHub временно отказывает.
pub async fn list(c: &reqwest::Client, paths: &Paths, own_token: &str) -> Result<Vec<PackMeta>> {
    if !configured() {
        bail!("{}", tr("каталог авторских сборок не настроен в этой версии лаунчера"));
    }
    let url = format!("https://api.github.com/repos/{}/releases?per_page=100", BUILTIN_REPO.trim());
    let token = if own_token.trim().is_empty() { BUILTIN_TOKEN } else { own_token };
    let cache = paths.cache_dir().join("packs-list.json");
    let fresh: Result<Value> = async {
        check(req(c, reqwest::Method::GET, &url, token).timeout(std::time::Duration::from_secs(30)).send().await?).await
    }
    .await;
    let v = match fresh {
        Ok(v) => {
            let _ = std::fs::create_dir_all(paths.cache_dir());
            let _ = std::fs::write(&cache, v.to_string());
            v
        }
        // лимит запросов или нет сети — показываем сохранённый список
        Err(e) => std::fs::read_to_string(&cache).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).ok_or(e)?,
    };
    let login = if own_token.trim().is_empty() { String::new() } else { current_user_login(c, own_token).await.unwrap_or_default() };
    let mut out = Vec::new();
    for r in v.as_array().cloned().unwrap_or_default() {
        if !r["tag_name"].as_str().unwrap_or("").starts_with("pack-") {
            continue;
        }
        let Some(body) = r["body"].as_str() else { continue };
        let Ok(mut m) = serde_json::from_str::<PackMeta>(body) else { continue };
        m.publisher = r["author"]["login"].as_str().unwrap_or_default().to_string();
        m.is_mine = !login.is_empty() && login.eq_ignore_ascii_case(&m.publisher);
        // части: «<id>.fpack» (одним файлом) или «<id>.fpack.001», «.002» …
        let mut assets: Vec<(String, u64, u64)> = r["assets"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|a| Some((a["name"].as_str()?.to_string(), a["id"].as_u64()?, a["size"].as_u64().unwrap_or(0))))
            .filter(|(n, _, _)| n.contains(".fpack"))
            .collect();
        assets.sort();
        m.size = assets.iter().map(|a| a.2).sum();
        m.parts = assets.iter().map(|a| a.1).collect();
        m.part_sizes = assets.iter().map(|a| a.2).collect();
        m.asset_id = m.parts.first().copied().unwrap_or(0);
        if !m.parts.is_empty() {
            out.push(m);
        }
    }
    out.sort_by(|a, b| b.updated.cmp(&a.updated));
    Ok(out)
}

/// Сколько частей сборки качается одновременно (каждая — ещё и в несколько соединений).
const PARALLEL_PARTS: usize = 2;

/// Одна часть сборки: готовая не качается заново, недокачанная повторяется несколько раз.
async fn fetch_part(c: reqwest::Client, url: String, dest: PathBuf, size: u64, p: SharedProgress) -> Result<()> {
    let got = |dest: &Path| std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if size > 0 && got(&dest) == size {
        p.add_done(size);
        return Ok(());
    }
    let mut last = anyhow!("{}", tr("загрузка не удалась"));
    for attempt in 0..4u64 {
        tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
        let counted = crate::progress::Progress::child(Some(&p));
        let mut rq = c
            .get(&url)
            .header("Accept", "application/octet-stream")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .timeout(std::time::Duration::from_secs(3600));
        if !BUILTIN_TOKEN.trim().is_empty() {
            rq = rq.header("Authorization", format!("Bearer {}", BUILTIN_TOKEN.trim()));
        }
        match rq.send().await {
            Ok(resp) if resp.status().is_success() => match crate::http::save_response(&c, resp, &dest, None, Some(&counted), None).await {
                Ok(()) if size == 0 || got(&dest) == size => return Ok(()),
                Ok(()) => last = anyhow!("{}", tf!("часть файла получена не полностью: {}", url)),
                Err(e) => last = e,
            },
            Ok(resp) => {
                let st = resp.status();
                last = anyhow!("{}", tf!("не удалось скачать сборку: {}", st));
                // нет доступа или нет файла — повторять незачем
                if st.is_client_error() && !matches!(st.as_u16(), 408 | 429) {
                    return Err(last);
                }
            }
            Err(e) => last = e.into(),
        }
        counted.rollback();
        let _ = std::fs::remove_file(&dest);
    }
    Err(last)
}

/// Скачивает и расшифровывает сборку из каталога; возвращает путь к zip и описание внутри него.
async fn fetch_pack(core: &Core, meta: &PackMeta, p: &SharedProgress) -> Result<(PathBuf, PackMeta)> {
    let tmp = core.paths.cache_dir().join("packs");
    let part_dir = tmp.join(slug(&meta.id));
    std::fs::create_dir_all(&part_dir)?;
    let (enc, zip_path) = (tmp.join(format!("{}.fpack", slug(&meta.id))), tmp.join(format!("{}.zip", slug(&meta.id))));
    p.reset(&tf!("Скачивание сборки «{}»", meta.name));
    p.add_total(meta.size);
    let ids = if meta.parts.is_empty() { vec![meta.asset_id] } else { meta.parts.clone() };
    let files: Vec<PathBuf> = ids.iter().map(|id| part_dir.join(format!("{id}.bin"))).collect();
    // остатки прошлых версий этой сборки больше не нужны
    for e in std::fs::read_dir(&part_dir)?.flatten() {
        if !files.contains(&e.path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(PARALLEL_PARTS));
    let mut set = tokio::task::JoinSet::new();
    for (i, id) in ids.iter().enumerate() {
        let url = format!("https://api.github.com/repos/{}/releases/assets/{}", BUILTIN_REPO.trim(), id);
        let size = meta.part_sizes.get(i).copied().unwrap_or(0);
        let (c, dest, p, sem) = (core.http.clone(), files[i].clone(), p.clone(), sem.clone());
        set.spawn(async move {
            let _permit = sem.acquire_owned().await?;
            fetch_part(c, url, dest, size, p).await
        });
    }
    // остальные части докачиваются, даже если одна не удалась: при повторе они уже будут на диске
    let mut failed = None;
    while let Some(r) = set.join_next().await {
        if let Err(e) = r.map_err(anyhow::Error::from).and_then(|x| x) {
            failed.get_or_insert(e);
        }
    }
    if let Some(e) = failed {
        return Err(e.context(tr("сборка скачана не полностью — повторите, готовые части заново не качаются")));
    }
    p.set_label(&tr("Распаковка сборки"));
    let (e2, z2, parts) = (enc.clone(), zip_path.clone(), files.clone());
    let unpacked = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut out = std::fs::File::create(&e2)?;
        for part in &parts {
            std::io::copy(&mut std::fs::File::open(part)?, &mut out)?;
        }
        drop(out);
        decrypt_file(&e2, &z2, &key())
    })
    .await?;
    let _ = std::fs::remove_file(&enc);
    // при ошибке расшифровки части тоже выбрасываем: в следующий раз скачаются заново
    let _ = std::fs::remove_dir_all(&part_dir);
    unpacked?;
    let z3 = zip_path.clone();
    let inner = tokio::task::spawn_blocking(move || read_meta(&z3)).await??;
    Ok((zip_path, inner))
}

/// Скачивает, расшифровывает и устанавливает сборку из каталога.
pub async fn install(core: &Core, meta: &PackMeta, p: &SharedProgress) -> Result<Instance> {
    let (zip_path, inner) = fetch_pack(core, meta, p).await?;
    let mut inst = core.create_instance(&meta.name, &inner.mc_version, inner.loader, inner.loader_version.clone(), p).await?;
    let gd = instance::game_dir(&core.paths, &inst.id);
    let z4 = zip_path.clone();
    tokio::task::spawn_blocking(move || extract_pack(&z4, &gd)).await??;
    let _ = std::fs::remove_file(&zip_path);
    inst.pack_id = Some(meta.id.clone());
    inst.pack_updated = meta.updated;
    instance::save(&core.paths, &inst)?;
    Ok(inst)
}

/// Обновляет уже установленную сборку до версии из каталога: моды и конфиги заменяются, миры и настройки игры не трогаются.
/// Перед заменой делается снимок папки модов (кнопка «Откат модов»).
pub async fn update(core: &Core, inst: &Instance, meta: &PackMeta, p: &SharedProgress) -> Result<Instance> {
    if inst.pack_id.as_deref() != Some(meta.id.as_str()) {
        bail!("{}", tr("эта сборка поставлена не из каталога"));
    }
    let (zip_path, inner) = fetch_pack(core, meta, p).await?;
    if inner.mc_version != inst.mc_version || inner.loader != inst.loader {
        let _ = std::fs::remove_file(&zip_path);
        bail!("{}", tr("автор перевёл сборку на другую версию игры или загрузчик — поставьте её заново"));
    }
    p.set_label(&tr("Обновление сборки"));
    let (paths, id) = (core.paths.clone(), inst.id.clone());
    let z = zip_path.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let dest = crate::backup::backups_dir(&paths, &format!("mods-{id}"));
        // без снимка модов обновление не начинаем: иначе при сбое сборку не вернуть
        let snap = crate::backup::create_backup(&dest, "before-pack-update", &crate::backup::mods_sources(&paths, &id))
            .map_err(|e| anyhow!("{}", tf!("не удалось сохранить снимок модов, обновление отменено: {}", e)))?;
        crate::backup::prune(&dest, 5);
        let gd = instance::game_dir(&paths, &id);
        for e in std::fs::read_dir(instance::mods_dir(&paths, &id))?.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n.ends_with(".jar") || n.ends_with(".jar.disabled") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        if let Err(e) = extract_pack(&z, &gd) {
            // откат: возвращаем моды из снимка
            let safety = crate::backup::backups_dir(&paths, &format!("safety-{id}"));
            let rb = crate::backup::restore_backup(&snap.path, &crate::backup::instance_root(&paths, &id), &safety, &crate::backup::mods_sources(&paths, &id));
            return Err(match rb {
                Ok(()) => anyhow!("{}", tf!("обновление не удалось, моды возвращены: {}", e)),
                Err(r) => anyhow!("{}", tf!("обновление не удалось ({}), и откат тоже: {}", e, r)),
            });
        }
        Ok(())
    })
    .await??;
    let _ = std::fs::remove_file(&zip_path);
    let mut inst = inst.clone();
    inst.pack_updated = meta.updated;
    instance::save(&core.paths, &inst)?;
    Ok(inst)
}

fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "pack".into() } else { s }
}

async fn create_release(c: &reqwest::Client, repo: &str, token: &str, tag: &str, name: &str, body: &str) -> Result<reqwest::Response> {
    Ok(req(c, reqwest::Method::POST, &format!("https://api.github.com/repos/{repo}/releases"), token)
        .json(&serde_json::json!({"tag_name": tag, "name": name, "body": body, "draft": false, "prerelease": false}))
        .send()
        .await?)
}

/// Создаёт в пустом репозитории первый файл (README), чтобы в нём можно было публиковать релизы.
async fn init_repo(c: &reqwest::Client, repo: &str, token: &str) -> Result<()> {
    use base64::Engine;
    let content = base64::engine::general_purpose::STANDARD.encode("# Ferrum packs\n\nКаталог авторских сборок Ferrum Launcher.\n");
    let resp = req(c, reqwest::Method::PUT, &format!("https://api.github.com/repos/{repo}/contents/README.md"), token)
        .json(&serde_json::json!({"message": "Initial commit", "content": content}))
        .send()
        .await?;
    // 422 «sha wasn't supplied»: файл уже есть — значит, репозиторий не пуст, и этого достаточно
    if resp.status().as_u16() == 422 {
        return Ok(());
    }
    check(resp).await.map(|_| ())
}

/// Публикует сборку автора (нужен токен GitHub с правом записи в репозиторий каталога).
pub async fn publish_instance(core: &Core, inst: &Instance, existing_id: Option<&str>, name: &str, author: &str, description: &str, token: &str, p: &SharedProgress) -> Result<String> {
    if !configured() {
        bail!("{}", tr("каталог авторских сборок не настроен в этой версии лаунчера"));
    }
    if token.trim().is_empty() {
        bail!("{}", tr("укажите токен GitHub для публикации в «Настройках»"));
    }
    let name = if name.trim().is_empty() { inst.name.clone() } else { name.trim().to_string() };
    let id = existing_id.map(str::to_string).unwrap_or_else(|| slug(&name));
    let mut meta = PackMeta {
        id: id.clone(),
        name: name.clone(),
        author: if author.trim().is_empty() { "Ferrum".into() } else { author.trim().to_string() },
        description: description.trim().to_string(),
        mc_version: inst.mc_version.clone(),
        loader: inst.loader,
        loader_version: inst.loader_version.clone(),
        updated: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        size: 0,
        asset_id: 0,
        parts: Vec::new(),
        part_sizes: Vec::new(),
        publisher: String::new(),
        is_mine: false,
    };
    let tmp = core.paths.cache_dir().join("packs");
    std::fs::create_dir_all(&tmp)?;
    let (zip_path, enc) = (tmp.join(format!("{id}-pub.zip")), tmp.join(format!("{id}-pub.fpack")));
    p.reset(&tf!("Упаковка сборки «{}»", name));
    let (paths, i2, m2, z2) = (core.paths.clone(), inst.clone(), meta.clone(), zip_path.clone());
    let files = tokio::task::spawn_blocking(move || export_instance(&paths, &i2, &m2, &z2)).await??;
    let (z3, e3) = (zip_path.clone(), enc.clone());
    tokio::task::spawn_blocking(move || encrypt_file(&z3, &e3, &key())).await??;
    let len = std::fs::metadata(&enc)?.len();
    meta.size = len;
    p.set_label(&tf!("Загрузка сборки «{}» ({} МБ)", name, len / 1_000_000));

    let repo = BUILTIN_REPO.trim();
    let tag = format!("pack-{id}");
    let body = serde_json::to_string(&meta)?;
    let c = &core.http;
    let existing = req(c, reqwest::Method::GET, &format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"), token).send().await?;
    let rel: Value = if existing.status().as_u16() == 404 {
        let mut resp = create_release(c, repo, token, &tag, &name, &body).await?;
        if resp.status().as_u16() == 422 {
            // репозиторий пуст: у него нет ни одного коммита, и релизу не на что опереться — создаём первый файл сами
            init_repo(c, repo, token).await?;
            resp = create_release(c, repo, token, &tag, &name, &body).await?;
        }
        check(resp).await?
    } else {
        let r = check(existing).await?;
        let login = current_user_login(c, token).await?;
        let owner = r["author"]["login"].as_str().unwrap_or_default();
        if !login.eq_ignore_ascii_case(owner) {
            bail!("{}", tf!("Сборка «{}» опубликована другим GitHub-пользователем. Обновлять её может только автор.", name));
        }
        let rid = r["id"].as_u64().unwrap_or(0);
        for a in r["assets"].as_array().cloned().unwrap_or_default() {
            if let Some(aid) = a["id"].as_u64() {
                let _ = req(c, reqwest::Method::DELETE, &format!("https://api.github.com/repos/{repo}/releases/assets/{aid}"), token).send().await;
            }
        }
        check(
            req(c, reqwest::Method::PATCH, &format!("https://api.github.com/repos/{repo}/releases/{rid}"), token)
                .json(&serde_json::json!({"name": name, "body": body}))
                .send()
                .await?,
        )
        .await?
    };
    let rid = rel["id"].as_u64().ok_or_else(|| anyhow!("{}", tr("GitHub не вернул номер релиза")))?;
    let up_client = crate::http::build_upload_client(&core.config.proxy_url).unwrap_or_else(|_| core.http.clone());
    let nparts = ((len + PART_SIZE - 1) / PART_SIZE).max(1);
    for n in 0..nparts {
        let (off, plen) = (n * PART_SIZE, PART_SIZE.min(len - n * PART_SIZE));
        let up = format!("https://uploads.github.com/repos/{repo}/releases/{rid}/assets?name={id}.fpack.{:03}", n + 1);
        let mut last_err = None;
        for attempt in 1..=5u32 {
            p.set_label(&tf!("Загрузка сборки «{}»: часть {} из {} (попытка {})", name, n + 1, nparts, attempt));
            if attempt > 1 {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                // от прошлой попытки мог остаться недогруженный файл этой части
                if let Ok(v) = req(&up_client, reqwest::Method::GET, &format!("https://api.github.com/repos/{repo}/releases/{rid}"), token).send().await {
                    if let Ok(r) = check(v).await {
                        for a in r["assets"].as_array().cloned().unwrap_or_default() {
                            if a["name"].as_str() == Some(&format!("{id}.fpack.{:03}", n + 1)) {
                                if let Some(aid) = a["id"].as_u64() {
                                    let _ = req(&up_client, reqwest::Method::DELETE, &format!("https://api.github.com/repos/{repo}/releases/assets/{aid}"), token).send().await;
                                }
                            }
                        }
                    }
                }
            }
            let buf = {
                use std::io::{Seek, SeekFrom};
                let mut f = std::fs::File::open(&enc)?;
                f.seek(SeekFrom::Start(off))?;
                let mut b = vec![0u8; plen as usize];
                f.read_exact(&mut b)?;
                b
            };
            let sent = req(&up_client, reqwest::Method::POST, &up, token)
                .header("Content-Type", "application/octet-stream")
                .timeout(std::time::Duration::from_secs(900))
                .body(buf)
                .send()
                .await;
            match sent {
                Ok(resp) => match check(resp).await {
                    Ok(_) => {
                        last_err = None;
                        break;
                    }
                    Err(e) => last_err = Some(e),
                },
                Err(e) => last_err = Some(anyhow!("{e:#}")),
            }
        }
        if let Some(e) = last_err {
            return Err(e.context(tr("загрузка на GitHub не удалась (медленная сеть? включите прокси в «Настройках» → «Сеть и скорость загрузки»)")));
        }
    }
    let _ = std::fs::remove_file(&zip_path);
    let _ = std::fs::remove_file(&enc);
    Ok(tf!("Сборка «{}» опубликована (файлов: {}, {} МБ)", name, files, len / 1_000_000))
}


/// Удаляет опубликованную сборку только от имени GitHub-аккаунта, создавшего релиз.
pub async fn delete_published(c: &reqwest::Client, meta: &PackMeta, token: &str) -> Result<String> {
    if token.trim().is_empty() {
        bail!("{}", tr("для удаления своей сборки укажите токен GitHub в настройках"));
    }
    let login = current_user_login(c, token).await?;
    let repo = BUILTIN_REPO.trim();
    let tag = format!("pack-{}", meta.id);
    let response = req(c, reqwest::Method::GET, &format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"), token).send().await?;
    if response.status().as_u16() == 404 {
        bail!("{}", tr("эта публикация уже отсутствует в каталоге"));
    }
    let release = check(response).await?;
    let owner = release["author"]["login"].as_str().unwrap_or_default();
    if !login.eq_ignore_ascii_case(owner) {
        bail!("{}", tr("Удалить эту сборку может только GitHub-пользователь, который её опубликовал."));
    }
    let release_id = release["id"].as_u64().ok_or_else(|| anyhow!("{}", tr("GitHub не вернул номер публикации")))?;
    check(req(c, reqwest::Method::DELETE, &format!("https://api.github.com/repos/{repo}/releases/{release_id}"), token).send().await?).await?;
    let tag_response = req(c, reqwest::Method::DELETE, &format!("https://api.github.com/repos/{repo}/git/refs/tags/{tag}"), token).send().await?;
    if tag_response.status().as_u16() != 404 {
        check(tag_response).await?;
    }
    Ok(tf!("Публикация «{}» удалена", meta.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_roundtrip_and_wrong_key() {
        let base = std::env::temp_dir().join(format!("ferrum-packs-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let key = [7u8; 32];
        for len in [0usize, 1, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * 3 + 17] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let (src, enc, dec) = (base.join("s"), base.join("e"), base.join("d"));
            std::fs::write(&src, &data).unwrap();
            encrypt_file(&src, &enc, &key).unwrap();
            decrypt_file(&enc, &dec, &key).unwrap();
            assert_eq!(std::fs::read(&dec).unwrap(), data, "len {len}");
            assert!(decrypt_file(&enc, &base.join("x"), &[9u8; 32]).is_err());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn export_and_extract_keep_only_allowed_dirs() {
        let base = std::env::temp_dir().join(format!("ferrum-packs2-{}", std::process::id()));
        let paths = Paths::at(base.join("root"));
        let inst = instance::create(&paths, "T", "1.20.1", Loader::Fabric, None, "1.20.1").unwrap();
        let gd = instance::game_dir(&paths, &inst.id);
        std::fs::create_dir_all(gd.join("mods")).unwrap();
        std::fs::create_dir_all(gd.join("saves/w")).unwrap();
        std::fs::write(gd.join("mods/a.jar"), b"jar").unwrap();
        std::fs::write(gd.join("mods/b.jar.disabled"), b"x").unwrap();
        std::fs::write(gd.join("saves/w/level.dat"), b"x").unwrap();
        let meta = PackMeta { id: "t".into(), name: "T".into(), author: "a".into(), description: String::new(), mc_version: "1.20.1".into(), loader: Loader::Fabric, loader_version: None, updated: 1, size: 0, asset_id: 0, parts: vec![], part_sizes: vec![], publisher: String::new(), is_mine: false };
        let zip_path = base.join("p.zip");
        assert_eq!(export_instance(&paths, &inst, &meta, &zip_path).unwrap(), 1);
        assert_eq!(read_meta(&zip_path).unwrap().mc_version, "1.20.1");
        let out = base.join("out");
        assert_eq!(extract_pack(&zip_path, &out).unwrap(), 1);
        assert!(out.join("mods/a.jar").exists() && !out.join("saves").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn slug_is_safe() {
        assert_eq!(slug("Мой Pack №1!"), "мой-pack-1");
        assert_eq!(slug("***"), "pack");
    }
}
