//! «Играть вместе»: лаунчер хоста отдаёт другу описание открытого мира (версия, загрузчик, файлы сборки)
//! и те файлы, которых тот не нашёл в магазинах. Всё идёт по P2P-соединению, отдельного сервера нет.
use crate::instance::{self, Instance};
use crate::loaders::Loader;
use crate::mods::manifest::ModsManifest;
use crate::paths::Paths;
use crate::progress::SharedProgress;
use crate::server::{self, ServerEntry};
use crate::{i18n::tr, tf};
use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const JOIN_ALPN: &[u8] = b"ferrum/join/1";

/// Что нужно другу, чтобы зайти: моды и их настройки. Миры, скриншоты, логи и настройки самой игры не отдаются.
const SHARED_DIRS: [&str; 6] = ["mods", "config", "defaultconfigs", "kubejs", "scripts", "resourcepacks"];
const MOD_EXT: [&str; 3] = [".jar", ".zip", ".litemod"];
const MAX_CONFIG_FILE: u64 = 4 * 1024 * 1024;
const MAX_CONFIG_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 20_000;
const MAX_FILE: u64 = 1 << 30;
const MAX_TOTAL: u64 = 4 << 30;
const MAX_REQUEST: usize = 2 * 1024 * 1024;
const MAX_REPLY: usize = 8 * 1024 * 1024;
/// Столько тишины от друга — и соединение считается оборванным.
const QUIET: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum WorldKind {
    /// Мир, открытый «для сети» из игры.
    #[default]
    Lan,
    /// Локальный сервер из вкладки «Сервер».
    Server,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SharedFile {
    /// Путь внутри папки игры через «/»: `mods/x.jar`.
    pub path: String,
    pub sha1: String,
    pub size: u64,
    /// (проект, файл) CurseForge — чтобы качать оттуда, а не у друга.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf: Option<(u64, u64)>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Invite {
    pub title: String,
    pub host_nick: String,
    #[serde(default)]
    pub world: WorldKind,
    /// Проверяет ли мир/сервер лицензию у входящих.
    pub online_mode: bool,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub files: Vec<SharedFile>,
}

/// Краткое описание открытого мира для списка друзей.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hosting {
    pub title: String,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub mods: u32,
}

enum FileSource {
    Disk(PathBuf),
    /// Настройки снимаются в память: игра может переписать их уже после того, как другу названа сумма.
    Memory(Vec<u8>),
}

/// Открытый мир, доступный друзьям.
pub struct Share {
    pub port: u16,
    pub invite: Invite,
    files: HashMap<String, FileSource>,
}

/// Файл настроек с токеном или паролем (Discord-боты, веб-панели некоторых модов) другу не отдаётся.
fn looks_secret(name: &str, data: &[u8]) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let name = name.to_lowercase();
    if ["token", "secret", "password", "credential"].iter().any(|w| name.contains(w)) {
        return true;
    }
    let re = RE.get_or_init(|| {
        regex::Regex::new(r#"(?i)(discord(app)?\.com/api/webhooks/|(token|secret|password|passwd|api[_-]?key)["']?\s*[=:]\s*["']?[A-Za-z0-9_\-.]{16,})"#)
            .expect("шаблон секретов")
    });
    re.is_match(&String::from_utf8_lossy(data))
}

/// Путь из приглашения: только разрешённые папки, без «..» и имён, опасных для Windows.
pub fn safe_shared_path(p: &str) -> Option<PathBuf> {
    if p.len() > 240 {
        return None;
    }
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() < 2 || !SHARED_DIRS.contains(&parts[0]) {
        return None;
    }
    for part in &parts {
        let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
        if part.is_empty() || part.ends_with('.') || part.ends_with(' ') || device || part.chars().any(|c| c.is_control() || "<>:\"|?*\\".contains(c)) {
            return None;
        }
    }
    let file = parts[parts.len() - 1].to_ascii_lowercase();
    if parts[0] == "mods" && !MOD_EXT.iter().any(|e| file.ends_with(e)) {
        return None;
    }
    crate::modpack::safe_rel(p)
}

fn walk(dir: &Path, rel: &str, depth: u32, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let (Ok(kind), Ok(name)) = (e.file_type(), e.file_name().into_string()) else { continue };
        // ссылки не разворачиваем: иначе другу могут уехать посторонние файлы
        if kind.is_symlink() {
            continue;
        }
        let rel = format!("{rel}/{name}");
        if kind.is_dir() && depth < 12 {
            walk(&e.path(), &rel, depth + 1, out);
        } else if kind.is_file() {
            out.push((rel, e.path()));
        }
    }
}

/// Включённые моды в папке игры (и во вложенных папках) — тот же отбор, что и у хозяина мира.
pub fn mod_files(game_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(&game_dir.join("mods"), "mods", 0, &mut found);
    found.into_iter().filter(|(rel, _)| safe_shared_path(rel).is_some()).map(|(_, p)| p).collect()
}

impl Share {
    /// Описывает сборку из папки игры. `invite.files` заполняется здесь; читает и хэширует файлы (не в UI-потоке).
    pub fn build(mut invite: Invite, port: u16, game_dir: Option<&Path>, manifest: &ModsManifest) -> Share {
        let mut files = HashMap::new();
        invite.files.clear();
        let mut found = Vec::new();
        if let Some(gd) = game_dir {
            for d in SHARED_DIRS {
                walk(&gd.join(d), d, 0, &mut found);
            }
        }
        let mut config_bytes = 0u64;
        for (rel, path) in found {
            if invite.files.len() >= MAX_FILES || safe_shared_path(&rel).is_none() {
                continue;
            }
            let Ok(size) = std::fs::metadata(&path).map(|m| m.len()) else { continue };
            let (sha1, source, cf) = if rel.starts_with("mods/") || rel.starts_with("resourcepacks/") {
                if size > MAX_FILE { continue; }
                let Ok(sha1) = crate::http::file_sha1(&path) else { continue };
                let name = rel.rsplit('/').next().unwrap_or(&rel);
                let cf = if rel.starts_with("mods/") { manifest.mods.get(name).filter(|r| r.source == "curseforge").and_then(|r| Some((r.project_id.parse().ok()?, r.file_id.parse().ok()?))) } else { None };
                (sha1, FileSource::Disk(path), cf)
            } else {
                let low = rel.to_ascii_lowercase();
                let junk = [".bak", ".log", ".tmp", ".lock", ".part"].iter().any(|e| low.ends_with(e));
                if junk || size > MAX_CONFIG_FILE || config_bytes + size > MAX_CONFIG_TOTAL {
                    continue;
                }
                let Ok(data) = std::fs::read(&path) else { continue };
                if looks_secret(rel.rsplit('/').next().unwrap_or(&rel), &data) {
                    continue;
                }
                config_bytes += data.len() as u64;
                (hex::encode(Sha1::digest(&data)), FileSource::Memory(data), None)
            };
            let size = match &source {
                FileSource::Memory(d) => d.len() as u64,
                FileSource::Disk(_) => size,
            };
            invite.files.push(SharedFile { path: rel, sha1: sha1.clone(), size, cf });
            files.insert(sha1, source);
        }
        Share { port, invite, files }
    }

    /// Мир, открытый «для сети» из запущенной сборки.
    pub fn of_instance(paths: &Paths, inst: &Instance, nick: &str, port: u16) -> Share {
        let manifest = ModsManifest::load(&instance::mods_manifest_path(paths, &inst.id));
        // открытый из игры мир проверяет входящих; офлайн-другу это обходит заглушка входа
        let invite = describe(&inst.name, nick, WorldKind::Lan, true, &inst.mc_version, inst.loader, inst.loader_version.clone());
        Share::build(invite, port, Some(&instance::game_dir(paths, &inst.id)), &manifest)
    }

    /// Локальный сервер из вкладки «Сервер»: моды берутся из сборки, из которой он сделан, иначе из самого сервера.
    pub fn of_server(paths: &Paths, entry: &ServerEntry, source: Option<&Instance>, nick: &str, port: u16) -> Share {
        let dir = server::data_dir(paths, &entry.id);
        let online_mode = server_checks_license(&dir);
        match source {
            Some(i) => {
                let manifest = ModsManifest::load(&instance::mods_manifest_path(paths, &i.id));
                let invite = describe(&entry.name, nick, WorldKind::Server, online_mode, &i.mc_version, i.loader, i.loader_version.clone());
                Share::build(invite, port, Some(&instance::game_dir(paths, &i.id)), &manifest)
            }
            None => {
                let loader = entry.core.loader();
                let manifest = ModsManifest::load(&server::server_dir(paths, &entry.id).join("ferrum-mods.json"));
                // у Paper и прочих ядер без модов заходят чистой игрой: их настройки и плагины другу не нужны
                let version = loader.and(entry.core_version.clone());
                let invite = describe(&entry.name, nick, WorldKind::Server, online_mode, &entry.mc_version, loader.unwrap_or(Loader::Vanilla), version);
                Share::build(invite, port, loader.map(|_| dir.as_path()), &manifest)
            }
        }
    }

    pub fn mods(&self) -> u32 {
        self.invite.files.iter().filter(|f| f.path.starts_with("mods/")).count() as u32
    }

    pub fn hosting(&self) -> Hosting {
        Hosting { title: self.invite.title.clone(), mc_version: self.invite.mc_version.clone(), loader: self.invite.loader, mods: self.mods() }
    }
}

/// Проверяет ли локальный сервер лицензию у входящих (по умолчанию в Minecraft — да).
pub fn server_checks_license(data_dir: &Path) -> bool {
    !server::read_properties(data_dir).iter().any(|(k, v)| k == "online-mode" && v.trim().eq_ignore_ascii_case("false"))
}

/// Приглашение без файлов; длинные названия обрезаются под то, что примет получатель.
fn describe(title: &str, nick: &str, world: WorldKind, online_mode: bool, mc: &str, loader: Loader, loader_version: Option<String>) -> Invite {
    Invite {
        title: title.chars().take(100).collect(),
        host_nick: nick.chars().take(32).collect(),
        world,
        online_mode,
        mc_version: mc.to_string(),
        loader,
        loader_version,
        files: vec![],
    }
}

/// Кто открыл мир: запущенная игра или локальный сервер.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    Game,
    Server,
}

/// Что сейчас открыто для друзей (общее для лаунчера и сетевых задач).
#[derive(Clone, Default)]
pub struct ShareSlot(Arc<RwLock<[Option<Arc<Share>>; 2]>>);

impl ShareSlot {
    pub fn set(&self, owner: Owner, share: Option<Share>) {
        self.0.write().unwrap()[owner as usize] = share.map(Arc::new);
    }

    /// Мир из игры важнее локального сервера.
    pub fn current(&self) -> Option<Arc<Share>> {
        let s = self.0.read().unwrap();
        s[0].clone().or_else(|| s[1].clone())
    }

    /// Описание для конкретного порта (ручной туннель отдаёт только то, что сам открывает).
    pub fn for_port(&self, port: u16) -> Option<Arc<Share>> {
        self.0.read().unwrap().iter().flatten().find(|s| s.port == port).cloned()
    }
}

// ---------- связь с хостом ----------

/// Связь с тем, у кого открыт мир: свой узел и адрес хоста.
#[derive(Clone)]
pub struct HostLink {
    pub ep: Endpoint,
    pub addr: EndpointAddr,
}

impl HostLink {
    /// Соединение для получения сборки: три попытки по 20 секунд.
    pub async fn connect(&self) -> Result<Connection> {
        let mut last = tr("нет ответа за 20 секунд").to_string();
        for i in 0..3 {
            match tokio::time::timeout(Duration::from_secs(20), self.ep.connect(self.addr.clone(), JOIN_ALPN)).await {
                Ok(Ok(c)) => return Ok(c),
                Ok(Err(e)) => last = e.to_string(),
                Err(_) => {}
            }
            if i < 2 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        bail!("{}", tf!("не удалось подключиться к хосту: {}", last))
    }

    /// Ошибка обмена: если хост закрыл связь потому, что нас нет у него в друзьях, говорим именно это.
    fn explain(conn: &Connection, e: anyhow::Error) -> anyhow::Error {
        if super::friends::closed_as_stranger(conn) {
            super::friends::NotFriends.into()
        } else {
            e
        }
    }

    pub async fn invite(&self) -> Result<Invite> {
        let conn = self.connect().await?;
        let r = fetch_invite(&conn).await.map_err(|e| Self::explain(&conn, e));
        conn.close(0u32.into(), b"bye");
        r
    }

    /// Скачивает файлы у друга, переподключаясь после обрывов (готовые не качаются повторно).
    pub async fn files(&self, wanted: &[(SharedFile, PathBuf)], progress: &SharedProgress) -> Result<()> {
        let mut last = None;
        for attempt in 0..4u64 {
            if wanted.iter().all(|(f, dest)| has_sha1(dest, &f.sha1)) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(attempt)).await;
            let conn = self.connect().await?;
            let r = fetch_files(&conn, wanted, progress).await.map_err(|e| Self::explain(&conn, e));
            conn.close(0u32.into(), b"bye");
            match r {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("{}", tr("передача от друга оборвалась"))))
    }
}

// ---------- протокол ----------

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request {
    Invite,
    Files { sha1: Vec<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Reply {
    Invite(Box<Invite>),
    Closed,
}

async fn write_msg<T: Serialize>(s: &mut SendStream, v: &T) -> Result<()> {
    let body = serde_json::to_vec(v)?;
    s.write_all(&(body.len() as u32).to_le_bytes()).await?;
    s.write_all(&body).await?;
    Ok(())
}

async fn read_msg<T: DeserializeOwned>(r: &mut RecvStream, limit: usize) -> Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > limit {
        bail!("{}", tr("слишком большое сообщение от друга"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

/// Отвечает на запросы по одному соединению. Кому отвечать, уже проверил вызывающий;
/// `current` — что открыто прямо сейчас.
pub async fn serve<F>(conn: Connection, current: F)
where
    F: Fn() -> Option<Arc<Share>> + Clone + Send + 'static,
{
    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
        let current = current.clone();
        tokio::spawn(async move {
            if answer(current(), &mut send, &mut recv).await.is_ok() {
                let _ = send.finish();
            }
        });
    }
}

async fn answer(share: Option<Arc<Share>>, send: &mut SendStream, recv: &mut RecvStream) -> Result<()> {
    match tokio::time::timeout(QUIET, read_msg::<Request>(recv, MAX_REQUEST)).await?? {
        Request::Invite => {
            let reply = match &share {
                Some(s) => Reply::Invite(Box::new(s.invite.clone())),
                None => Reply::Closed,
            };
            write_msg(send, &reply).await?;
        }
        Request::Files { sha1 } => {
            for h in sha1.iter().take(MAX_FILES) {
                // отдаём только то, что сами перечислили в приглашении
                match share.as_deref().and_then(|s| s.files.get(h)) {
                    Some(FileSource::Memory(data)) => {
                        send.write_all(&(data.len() as u64).to_le_bytes()).await?;
                        send.write_all(data).await?;
                    }
                    Some(FileSource::Disk(path)) => {
                        let mut f = tokio::fs::File::open(path).await?;
                        let len = f.metadata().await?.len();
                        send.write_all(&len.to_le_bytes()).await?;
                        let mut buf = vec![0u8; 64 * 1024];
                        let mut left = len;
                        while left > 0 {
                            let n = tokio::io::AsyncReadExt::read(&mut f, &mut buf).await?;
                            if n == 0 {
                                bail!("file shrank");
                            }
                            let n = n.min(left as usize);
                            send.write_all(&buf[..n]).await?;
                            left -= n as u64;
                        }
                    }
                    None => send.write_all(&u64::MAX.to_le_bytes()).await?,
                }
            }
        }
    }
    Ok(())
}

/// Проверка присланного другом: версии и пути попадают на диск, доверять им нельзя.
pub fn validate(inv: &Invite) -> Result<()> {
    let bad = |what: &str| anyhow!("{}", tf!("приглашение друга повреждено: {}", what));
    let version_ok = |v: &str| {
        !v.is_empty() && v.len() <= 60 && !v.contains("..") && !v.starts_with('.') && !v.ends_with('.') && !v.ends_with(' ')
            && v.chars().all(|c| c.is_ascii_alphanumeric() || " ._-+".contains(c))
    };
    if !version_ok(&inv.mc_version) || inv.loader_version.as_deref().is_some_and(|v| !version_ok(v)) {
        return Err(bad("version"));
    }
    if inv.title.chars().count() > 100 || inv.host_nick.chars().count() > 32 {
        return Err(bad("name"));
    }
    if inv.files.len() > MAX_FILES {
        return Err(bad("files"));
    }
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for f in &inv.files {
        total = total.saturating_add(f.size);
        if safe_shared_path(&f.path).is_none() || !seen.insert(f.path.to_lowercase()) || f.size > MAX_FILE || total > MAX_TOTAL {
            return Err(bad(&f.path));
        }
        if f.sha1.len() != 40 || !f.sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad(&f.path));
        }
    }
    Ok(())
}

/// Спрашивает у друга, что у него открыто.
pub async fn fetch_invite(conn: &Connection) -> Result<Invite> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(&mut send, &Request::Invite).await?;
    send.finish()?;
    let reply = tokio::time::timeout(QUIET, read_msg::<Reply>(&mut recv, MAX_REPLY)).await.map_err(|_| anyhow!("{}", tr("друг не отвечает")))??;
    match reply {
        Reply::Invite(invite) => {
            validate(&invite)?;
            Ok(*invite)
        }
        Reply::Closed => bail!("{}", tr("друг уже закрыл мир")),
    }
}

pub fn has_sha1(path: &Path, sha1: &str) -> bool {
    path.is_file() && crate::http::file_sha1(path).is_ok_and(|h| h.eq_ignore_ascii_case(sha1))
}

/// Одна передача файлов по открытому соединению. Уже скачанные пропускаются.
pub async fn fetch_files(conn: &Connection, wanted: &[(SharedFile, PathBuf)], progress: &SharedProgress) -> Result<()> {
    let todo: Vec<&(SharedFile, PathBuf)> = wanted.iter().filter(|(f, dest)| !has_sha1(dest, &f.sha1)).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(&mut send, &Request::Files { sha1: todo.iter().map(|(f, _)| f.sha1.clone()).collect() }).await?;
    send.finish()?;
    let quiet = || anyhow!("{}", tr("передача от друга оборвалась"));
    let mut buf = vec![0u8; 64 * 1024];
    for (file, dest) in todo {
        let mut len = [0u8; 8];
        tokio::time::timeout(QUIET, recv.read_exact(&mut len)).await.map_err(|_| quiet())??;
        if u64::from_le_bytes(len) != file.size {
            bail!("{}", tf!("друг не отдал файл {} (мир закрыт или файл изменился)", file.path));
        }
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let tmp = crate::util::with_suffix(dest, ".part");
        // свой счётчик на файл: при обрыве его байты вычитаются, и полоса не убегает вперёд
        let counted = crate::progress::Progress::child(Some(progress));
        let got: Result<()> = async {
            let mut out = tokio::fs::File::create(&tmp).await.with_context(|| tmp.display().to_string())?;
            let mut hash = Sha1::new();
            let mut left = file.size;
            while left > 0 {
                let want = buf.len().min(left as usize);
                let n = tokio::time::timeout(QUIET, recv.read(&mut buf[..want])).await.map_err(|_| quiet())??.ok_or_else(quiet)?;
                out.write_all(&buf[..n]).await?;
                hash.update(&buf[..n]);
                counted.add_done(n as u64);
                left -= n as u64;
            }
            out.flush().await?;
            drop(out);
            if !hex::encode(hash.finalize()).eq_ignore_ascii_case(&file.sha1) {
                bail!("{}", tf!("файл {} от друга повреждён", file.path));
            }
            tokio::fs::rename(&tmp, dest).await?;
            Ok(())
        }
        .await;
        if let Err(e) = got {
            counted.rollback();
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
        progress.file_done();
    }
    Ok(())
}
