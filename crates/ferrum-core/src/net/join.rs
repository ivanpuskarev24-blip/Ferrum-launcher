//! «Играть вместе» у друга: подобрать или завести такую же сборку, как у хозяина мира.
//!
//! Свои сборки игрока не переделываются: сборка с тем же набором модов берётся как есть, иначе заводится
//! отдельная «С другом: ник» и дальше подгоняется под хозяина при каждом входе. Файлы берутся из других сборок
//! на этом компьютере, потом из Modrinth и CurseForge, и только остальное — напрямую от друга.
use super::authstub::{self, AuthStub};
use super::share::{self, HostLink, Invite, SharedFile, WorldKind};
use super::{lan, tunnel};
use crate::http::{self, DownloadJob};
use crate::instance::{self, Instance};
use crate::mods::scan;
use crate::mojang::launch::Account;
use crate::paths::Paths;
use crate::play::{max_memory_mb, recommend_memory_mb, Core};
use crate::progress::SharedProgress;
use crate::store::{curseforge, modrinth};
use crate::util::with_suffix;
use crate::{i18n::tr, tf};
use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::presets;
use iroh::Endpoint;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;

const TRACK_FILE: &str = "ferrum-join.json";

/// Что положено в сборку из приглашения: путь → sha1. Так хозяйские файлы отличаются от своих.
#[derive(Serialize, Deserialize, Default)]
struct Tracked {
    files: BTreeMap<String, String>,
}

/// Готовая к запуску сборка.
pub struct Prepared {
    pub instance: Instance,
    /// Нашлась своя сборка с тем же набором модов — в ней ничего не менялось.
    pub reused: bool,
    /// Сколько файлов скачано из магазинов и получено от друга.
    pub from_stores: usize,
    pub from_friend: usize,
}

/// Что сделала подгонка сборки.
#[derive(Debug, Default, PartialEq)]
struct Synced {
    from_disk: usize,
    from_stores: usize,
    from_friend: usize,
}

type Need = (SharedFile, PathBuf);

fn is_mod(f: &SharedFile) -> bool {
    f.path.starts_with("mods/")
}

fn same_game(i: &Instance, inv: &Invite) -> bool {
    i.mc_version == inv.mc_version && i.loader == inv.loader && (inv.loader_version.is_none() || i.loader_version == inv.loader_version)
}

fn resourcepack_fingerprints(game_dir: &Path) -> Vec<(u64, String)> {
    fn walk(dir: &Path, out: &mut Vec<(u64, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() { continue; }
            if kind.is_dir() {
                walk(&path, out);
            } else if kind.is_file() {
                if let (Ok(meta), Ok(hash)) = (entry.metadata(), http::file_sha1(&path)) {
                    out.push((meta.len(), hash.to_lowercase()));
                }
            }
        }
    }
    let mut files = Vec::new();
    walk(&game_dir.join("resourcepacks"), &mut files);
    files.sort();
    files
}

/// Своя сборка с той же версией, загрузчиком, модами и ресурспаками.
fn find_same(paths: &Paths, inv: &Invite) -> Option<Instance> {
    let mut want: Vec<(u64, String)> = inv.files.iter().filter(|f| is_mod(f)).map(|f| (f.size, f.sha1.to_lowercase())).collect();
    want.sort();
    let want_sizes: Vec<u64> = want.iter().map(|w| w.0).collect();
    let mut want_resourcepacks: Vec<(u64, String)> = inv.files.iter()
        .filter(|f| f.path.starts_with("resourcepacks/"))
        .map(|f| (f.size, f.sha1.to_lowercase()))
        .collect();
    want_resourcepacks.sort();
    instance::list(paths).into_iter().filter(|i| i.join_host.is_none() && same_game(i, inv)).find(|i| {
        let game_dir = instance::game_dir(paths, &i.id);
        if resourcepack_fingerprints(&game_dir) != want_resourcepacks {
            return false;
        }
        let files = share::mod_files(&game_dir);
        let size = |p: &Path| p.metadata().map(|m| m.len()).unwrap_or(0);
        // сначала размеры: хэшировать каждую сборку целиком незачем
        let mut sizes: Vec<u64> = files.iter().map(|p| size(p)).collect();
        sizes.sort_unstable();
        if sizes != want_sizes {
            return false;
        }
        let mut got: Vec<(u64, String)> = files.iter().filter_map(|p| Some((size(p), http::file_sha1(p).ok()?))).collect();
        got.sort();
        got == want
    })
}

/// Сборка, заведённая раньше для этого друга под ту же версию и загрузчик.
fn find_own(paths: &Paths, inv: &Invite, host: &str) -> Option<Instance> {
    instance::list(paths).into_iter().find(|i| i.join_host.as_deref() == Some(host) && same_game(i, inv))
}

/// Всё готово к игре: сборка, профиль и локальный адрес, ведущий в мир друга.
pub struct Session {
    pub instance: Instance,
    pub account: Account,
    /// Адрес, на который заходит игра.
    pub server: SocketAddr,
    /// Что произошло со сборкой — строка для лога.
    pub note: String,
    tunnel: tunnel::TunnelJoin,
    announce: watch::Sender<bool>,
    _stub: Option<AuthStub>,
    /// Свой временный узел (вход по коду): закрывается вместе с сеансом.
    own_ep: Option<Endpoint>,
}

impl Session {
    /// Вызывать после выхода из игры.
    pub async fn close(self) {
        self.tunnel.stop();
        let _ = self.announce.send(true);
        if let Some(ep) = self.own_ep {
            ep.close().await;
        }
    }
}

/// Связь по коду подключения (вкладка «Сеть»): свой временный узел.
pub async fn link_by_code(code: &str) -> Result<HostLink> {
    let addr = tunnel::parse_ticket(code)?;
    let ep = Endpoint::builder(presets::N0).bind().await.map_err(|e| anyhow!("{}", tf!("не удалось запустить P2P-узел: {}", e)))?;
    Ok(HostLink { ep, addr })
}

/// Весь путь «Играть вместе» до запуска игры. `friend` — ключ друга из списка; `None` — вход по коду
/// (тогда узел `link` закрывается вместе с сеансом, а сборка запоминается по нику хозяина).
pub async fn open_session(core: &Core, link: HostLink, friend: Option<&str>, account: Account, p: &SharedProgress) -> Result<Session> {
    let own = friend.is_none().then(|| link.ep.clone());
    match open(core, &link, friend, account, p).await {
        Ok(mut s) => {
            s.own_ep = own;
            Ok(s)
        }
        Err(e) => {
            if let Some(ep) = own {
                ep.close().await;
            }
            Err(e)
        }
    }
}

async fn open(core: &Core, link: &HostLink, friend: Option<&str>, account: Account, p: &SharedProgress) -> Result<Session> {
    p.set_label(&tr("Спрашиваю у друга, что открыто"));
    let inv = link.invite().await?;
    // ники и проверка лицензии выясняются до долгой загрузки
    let (account, stub) = account_for(&inv, account).await?;
    let host = friend.map(String::from).unwrap_or_else(|| format!("nick:{}", inv.host_nick.to_lowercase()));
    let got = prepare(core, &inv, &host, link, p).await?;
    let name = &got.instance.name;
    let note = if got.reused {
        tf!("Сборка «{}» уже есть — скачивать нечего", name)
    } else {
        tf!("Сборка «{}»: файлов из интернета {}, от друга {}", name, got.from_stores, got.from_friend)
    };
    // пока качались файлы, друг мог закрыть мир
    p.reset(&tr("Подключаюсь к миру друга"));
    link.invite().await.context(tr("сборка готова, но мир друга уже недоступен — подключитесь ещё раз, когда он его откроет"))?;
    let tunnel = tunnel::join_shared(link.ep.clone(), link.addr.clone(), 0).await?;
    // запасной путь, если игра не зайдёт сама: мир виден в «Сетевая игра»
    let (announce, stop) = watch::channel(false);
    tokio::spawn(lan::announce(tr("Ferrum: мир друга"), tunnel.local_addr.port(), stop));
    Ok(Session { instance: got.instance, account, server: tunnel.local_addr, note, tunnel, announce, _stub: stub, own_ep: None })
}

/// Подбирает или создаёт сборку под открытый мир и приводит её в порядок. `host` — ключ друга.
pub async fn prepare(core: &Core, inv: &Invite, host: &str, link: &HostLink, p: &SharedProgress) -> Result<Prepared> {
    share::validate(inv)?;
    p.reset(&tr("Проверяю, есть ли такая же сборка"));
    let (paths, invite, key) = (core.paths.clone(), inv.clone(), host.to_string());
    let found = tokio::task::spawn_blocking(move || {
        find_own(&paths, &invite, &key).map(|i| (i, false)).or_else(|| find_same(&paths, &invite).map(|i| (i, true)))
    })
    .await?;
    let inst = match found {
        Some((inst, true)) => return Ok(Prepared { instance: inst, reused: true, from_stores: 0, from_friend: 0 }),
        Some((inst, false)) => inst,
        None => {
            let name = tf!("С другом: {}", if inv.host_nick.trim().is_empty() { &inv.title } else { &inv.host_nick });
            let mut inst = core.create_instance_marked(&name, &inv.mc_version, inv.loader, inv.loader_version.clone(), Some(host.to_string()), p).await?;
            let memory = recommend_memory_mb(inv.files.iter().filter(|f| is_mod(f)).count(), inv.loader, max_memory_mb());
            if memory > core.config.default_memory_mb {
                inst.memory_mb = Some(memory);
                instance::save(&core.paths, &inst)?;
            }
            inst
        }
    };
    let done = sync(core, &inst, inv, link, true, p).await?;
    Ok(Prepared { instance: inst, reused: false, from_stores: done.from_stores, from_friend: done.from_friend })
}

/// Профиль, с которым входить. Офлайн-игроку в открытый «для сети» мир нужна локальная заглушка входа
/// (значение `AuthStub` держите, пока идёт игра).
pub async fn account_for(inv: &Invite, account: Account) -> Result<(Account, Option<AuthStub>)> {
    if account.username.to_lowercase() == inv.host_nick.to_lowercase() {
        bail!("{}", tf!("у вас и у друга один ник «{}», а мир пустит только одного. Поменяйте свой в «Настройках»", account.username));
    }
    if !inv.online_mode {
        return Ok((account, None));
    }
    // сервер сверяется с Mojang: его не пройдёт ни офлайн-ник, ни Ely.by
    if inv.world == WorldKind::Server {
        bail!("{}", tr("на сервере друга включена проверка лицензии (online-mode): без лицензии Minecraft он не пустит. Пусть друг выключит её в настройках сервера и перезапустит его"));
    }
    // мир «для сети» пускает и непроверенных, нужен только пройденный вход на стороне игры
    if account.authlib_root.is_some() {
        return Ok((account, None));
    }
    let stub = authstub::start().await?;
    let account = Account { authlib_root: Some(stub.root.clone()), ..account };
    Ok((account, Some(stub)))
}

/// Убирает положенное в прошлый раз, чего у хозяина больше нет, и возвращает то, чего не хватает.
fn plan(game: &Path, inv: &Invite, tracked: &mut Tracked) -> Result<Vec<Need>> {
    let wanted: HashSet<&str> = inv.files.iter().map(|f| f.path.as_str()).collect();
    tracked.files.retain(|path, sha| {
        if wanted.contains(path.as_str()) {
            return true;
        }
        // изменённый игроком файл не трогаем
        if let Some(dest) = share::safe_shared_path(path).map(|r| game.join(r)) {
            if share::has_sha1(&dest, sha) {
                let _ = std::fs::remove_file(dest);
            }
        }
        false
    });
    let mut need = Vec::new();
    for f in &inv.files {
        let Some(rel) = share::safe_shared_path(&f.path) else { bail!("{}", tf!("приглашение друга повреждено: {}", f.path)) };
        let dest = game.join(rel);
        if share::has_sha1(&dest, &f.sha1) {
            continue;
        }
        if is_mod(f) {
            // мод отключён игроком или лаунчером после вылета — не возвращаем
            if share::has_sha1(&with_suffix(&dest, ".disabled"), &f.sha1) {
                continue;
            }
        } else if dest.exists() && tracked.files.get(&f.path).is_some_and(|h| h.eq_ignore_ascii_case(&f.sha1)) {
            // хозяин эту настройку не менял, а здесь её могли подправить под себя
            continue;
        }
        need.push((f.clone(), dest));
    }
    Ok(need)
}

fn copy_checked(src: &Path, dest: &Path, sha1: &str) -> bool {
    let tmp = with_suffix(dest, ".part");
    if let Some(dir) = dest.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let ok = std::fs::copy(src, &tmp).is_ok() && share::has_sha1(&tmp, sha1) && std::fs::rename(&tmp, dest).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

/// Моды, которые уже лежат в других сборках на этом компьютере, просто копируются.
fn copy_local(paths: &Paths, need: Vec<Need>) -> Vec<Need> {
    let sizes: HashSet<u64> = need.iter().filter(|(f, _)| is_mod(f)).map(|(f, _)| f.size).collect();
    if sizes.is_empty() {
        return need;
    }
    let mut have: HashMap<String, PathBuf> = HashMap::new();
    for i in instance::list(paths) {
        let Ok(rd) = std::fs::read_dir(instance::mods_dir(paths, &i.id)) else { continue };
        for e in rd.flatten() {
            if e.metadata().is_ok_and(|m| m.is_file() && sizes.contains(&m.len())) {
                if let Ok(h) = http::file_sha1(&e.path()) {
                    have.entry(h).or_insert_with(|| e.path());
                }
            }
        }
    }
    need.into_iter()
        .filter(|(f, dest)| !(is_mod(f) && have.get(&f.sha1.to_lowercase()).is_some_and(|src| src != dest && copy_checked(src, dest, &f.sha1))))
        .collect()
}

/// Задания на скачивание модов из Modrinth и CurseForge. Чего там нет, отдаст сам друг.
async fn store_jobs(core: &Core, need: &[Need]) -> Vec<DownloadJob> {
    let mods: Vec<&Need> = need.iter().filter(|(f, _)| is_mod(f)).collect();
    if mods.is_empty() {
        return Vec::new();
    }
    let job = |url: String, f: &SharedFile, dest: &Path, curseforge_key: Option<String>| DownloadJob {
        urls: vec![url],
        dest: dest.to_path_buf(),
        sha1: Some(f.sha1.to_lowercase()),
        size: f.size,
        curseforge_key,
    };
    let hashes: Vec<String> = mods.iter().map(|(f, _)| f.sha1.to_lowercase()).collect();
    let by_hash = match tokio::time::timeout(Duration::from_secs(15), modrinth::urls_by_sha1(&core.http, &hashes)).await {
        Ok(Ok(found)) => found,
        _ => HashMap::new(),
    };
    let mut jobs = Vec::new();
    let mut cf: HashMap<u64, &Need> = HashMap::new();
    for item in mods {
        match by_hash.get(&item.0.sha1.to_lowercase()) {
            Some((url, _)) => jobs.push(job(url.clone(), &item.0, &item.1, None)),
            None => {
                if let Some((_, file)) = item.0.cf {
                    cf.insert(file, item);
                }
            }
        }
    }
    let key = core.config.curseforge_key();
    if !cf.is_empty() && !key.is_empty() {
        let ids: Vec<u64> = cf.keys().copied().collect();
        if let Ok(Ok(files)) = tokio::time::timeout(Duration::from_secs(20), curseforge::files_by_ids(&core.http, &key, &ids)).await {
            // CurseForge иногда возвращает пустой downloadUrl. Запрашиваем отдельную ссылку параллельно,
            // а если автор запретил распространение — файл позже будет получен от самого друга.
            let missing: Vec<_> = files.iter().filter(|f| f.url.is_none()).cloned().collect();
            let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
            let mut set = tokio::task::JoinSet::new();
            for file in missing {
                let (c, k, sem) = (core.http.clone(), key.clone(), sem.clone());
                set.spawn(async move {
                    let _permit = sem.acquire_owned().await;
                    let result = curseforge::download_url(&c, &k, &file.project_id, &file.file_id).await;
                    (file.file_id.parse::<u64>().ok(), result)
                });
            }
            let mut resolved = HashMap::new();
            while let Some(Ok((Some(id), Ok(url)))) = set.join_next().await {
                resolved.insert(id, url);
            }
            for file in files {
                let item = file.file_id.parse::<u64>().ok().and_then(|id| cf.get(&id));
                let url = file.url.or_else(|| file.file_id.parse::<u64>().ok().and_then(|id| resolved.remove(&id).flatten()));
                if let (Some(item), Some(url)) = (item, url) {
                    jobs.push(job(url, &item.0, &item.1, Some(key.clone())));
                }
            }
        }
    }
    jobs
}

/// Свой мод, повторяющий хозяйский под другим именем (другая версия), отключается: два одинаковых мода роняют игру.
fn disable_duplicates(mods_dir: &Path, inv: &Invite) {
    let names: HashSet<String> = inv.files.iter().filter(|f| is_mod(f)).filter_map(|f| f.path.rsplit('/').next()).map(str::to_lowercase).collect();
    let infos = scan::scan_dir(mods_dir);
    let ours = |m: &scan::ModInfo| names.contains(&m.file_name.to_lowercase());
    let ids: HashSet<&str> = infos.iter().filter(|m| m.enabled && ours(m)).filter_map(|m| m.mod_id.as_deref()).collect();
    for m in &infos {
        if m.enabled && !ours(m) && m.mod_id.as_deref().is_some_and(|id| ids.contains(id)) {
            let _ = scan::set_enabled(&m.path, false);
        }
    }
}

/// Запоминает, что из приглашения теперь действительно лежит в сборке.
fn record(game: &Path, inv: &Invite, tracked: &mut Tracked) {
    for f in &inv.files {
        if share::safe_shared_path(&f.path).is_some_and(|r| share::has_sha1(&game.join(r), &f.sha1)) {
            tracked.files.insert(f.path.clone(), f.sha1.clone());
        }
    }
}

/// Приводит моды и настройки сборки в соответствие с приглашением. `stores` — искать ли моды в магазинах.
async fn sync(core: &Core, inst: &Instance, inv: &Invite, link: &HostLink, stores: bool, p: &SharedProgress) -> Result<Synced> {
    let game = instance::game_dir(&core.paths, &inst.id);
    let track_path = instance::instance_dir(&core.paths, &inst.id).join(TRACK_FILE);
    let mut tracked: Tracked = std::fs::read(&track_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    p.reset(&tr("Сверяю моды и настройки с другом"));
    std::fs::create_dir_all(&game)?;

    let (paths, game2, invite) = (core.paths.clone(), game.clone(), inv.clone());
    let (need, mut tracked, from_disk) = tokio::task::spawn_blocking(move || -> Result<_> {
        let need = plan(&game2, &invite, &mut tracked)?;
        let total = need.len();
        let need = copy_local(&paths, need);
        let copied = total - need.len();
        Ok((need, tracked, copied))
    })
    .await??;
    let mut done = Synced { from_disk, ..Synced::default() };

    let got = fetch(core, &need, link, stores, p, &mut done).await;

    let (game2, invite, mods_dir) = (game.clone(), inv.clone(), instance::mods_dir(&core.paths, &inst.id));
    // запоминаем скачанное, даже если передача оборвалась: иначе эти файлы потом никто не уберёт
    let tracked = tokio::task::spawn_blocking(move || {
        record(&game2, &invite, &mut tracked);
        disable_duplicates(&mods_dir, &invite);
        tracked
    })
    .await?;
    std::fs::write(&track_path, serde_json::to_vec_pretty(&tracked)?)?;
    got?;
    Ok(done)
}

async fn fetch(core: &Core, need: &[Need], link: &HostLink, stores: bool, p: &SharedProgress, done: &mut Synced) -> Result<()> {
    if need.is_empty() {
        return Ok(());
    }
    if stores {
        p.reset(&tr("Скачиваю моды друга из интернета"));
        let jobs = store_jobs(core, need).await;
        if !jobs.is_empty() {
            let total = jobs.len();
            let failed = http::download_all_soft(&core.http, jobs, core.config.download_concurrency, p).await;
            done.from_stores = total - failed.len();
        }
    }
    let rest: Vec<Need> = need.iter().filter(|(f, dest)| !share::has_sha1(dest, &f.sha1)).cloned().collect();
    if !rest.is_empty() {
        p.reset(&tf!("Получаю от друга файлы ({})", rest.len()));
        p.add_total(rest.iter().map(|(f, _)| f.size).sum());
        p.add_files(rest.len() as u64);
        link.files(&rest, p).await?;
        done.from_friend = rest.len();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::loaders::Loader;
    use crate::mods::scan::tests::make_jar;
    use crate::net::share::{Owner, Share, ShareSlot, JOIN_ALPN};
    use iroh::endpoint::presets;
    use iroh::Endpoint;

    fn write(dir: &Path, rel: &str, data: &[u8]) {
        let f = dir.join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, data).unwrap();
    }

    fn jar(id: &str, version: &str) -> Vec<u8> {
        make_jar(&[("fabric.mod.json", format!("{{\"id\":\"{id}\",\"version\":\"{version}\"}}").as_bytes())])
    }

    fn invite() -> Invite {
        Invite {
            title: "Наша сборка".into(),
            host_nick: "Алиса".into(),
            world: WorldKind::Lan,
            online_mode: true,
            mc_version: "1.20.1".into(),
            loader: Loader::Fabric,
            loader_version: Some("0.15".into()),
            files: vec![],
        }
    }

    fn instance(core: &Core, name: &str, join_host: Option<&str>) -> Instance {
        let mut i = instance::create(&core.paths, name, "1.20.1", Loader::Fabric, Some("0.15".into()), "v").unwrap();
        i.join_host = join_host.map(String::from);
        instance::save(&core.paths, &i).unwrap();
        i
    }

    async fn ep() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .alpns(vec![JOIN_ALPN.to_vec()])
            .bind()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn join_instance_follows_the_host() {
        let base = std::env::temp_dir().join(format!("ferrum-join-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let core = Core::new(Paths::at(base.join("friend")), Config::default()).unwrap();
        let host_game = base.join("host");
        write(&host_game, "mods/a.jar", &jar("a", "1"));
        write(&host_game, "mods/sub/b.jar", &jar("b", "1"));
        write(&host_game, "mods/jei-new.jar", &jar("jei", "2"));
        write(&host_game, "config/x.cfg", b"speed=1");
        write(&host_game, "resourcepacks/MapPack.zip", b"map-resourcepack");

        // у друга один из модов уже есть в другой сборке под другим именем
        let other = instance(&core, "Своя", None);
        write(&instance::mods_dir(&core.paths, &other.id), "renamed.jar", &jar("a", "1"));
        let inst = instance(&core, "С другом: Алиса", Some("host"));
        let (game, mods) = (instance::game_dir(&core.paths, &inst.id), instance::mods_dir(&core.paths, &inst.id));

        let slot = ShareSlot::default();
        let publish = || slot.set(Owner::Game, Some(Share::build(invite(), 1, Some(&host_game), &Default::default())));
        let host = ep().await;
        {
            let (host, slot) = (host.clone(), slot.clone());
            tokio::spawn(async move {
                while let Some(inc) = host.accept().await {
                    let slot = slot.clone();
                    tokio::spawn(async move {
                        if let Ok(conn) = inc.await {
                            share::serve(conn, move || slot.current()).await;
                        }
                    });
                }
            });
        }
        let link = HostLink { ep: ep().await, addr: host.addr() };
        let p = crate::progress::Progress::new();

        // первый вход: всё появляется, найденное на диске не тянется по сети
        publish();
        let inv = link.invite().await.unwrap();
        let done = sync(&core, &inst, &inv, &link, false, &p).await.unwrap();
        assert_eq!(done, Synced { from_disk: 1, from_stores: 0, from_friend: 4 });
        assert_eq!(std::fs::read(mods.join("a.jar")).unwrap(), jar("a", "1"));
        assert_eq!(std::fs::read(mods.join("sub/b.jar")).unwrap(), jar("b", "1"));
        assert_eq!(std::fs::read(game.join("config/x.cfg")).unwrap(), b"speed=1");
        assert_eq!(std::fs::read(game.join("resourcepacks/MapPack.zip")).unwrap(), b"map-resourcepack");

        // игрок подправил настройку и добавил свои моды: его настройка и моды остаются, дубль мода отключается
        write(&game, "config/x.cfg", b"speed=9");
        write(&mods, "own.jar", &jar("own", "1"));
        write(&mods, "jei-old.jar", &jar("jei", "1"));
        assert_eq!(sync(&core, &inst, &inv, &link, false, &p).await.unwrap(), Synced::default());
        assert_eq!(std::fs::read(game.join("config/x.cfg")).unwrap(), b"speed=9");
        assert!(mods.join("own.jar").is_file());
        assert!(!mods.join("jei-old.jar").exists() && mods.join("jei-old.jar.disabled").is_file());

        // хозяин поменял настройку, убрал один мод и добавил другой
        write(&host_game, "config/x.cfg", b"speed=2");
        std::fs::remove_file(host_game.join("mods/sub/b.jar")).unwrap();
        write(&host_game, "mods/c.jar", &jar("c", "1"));
        publish();
        let inv = link.invite().await.unwrap();
        let done = sync(&core, &inst, &inv, &link, false, &p).await.unwrap();
        assert_eq!(done, Synced { from_disk: 0, from_stores: 0, from_friend: 2 });
        assert_eq!(std::fs::read(game.join("config/x.cfg")).unwrap(), b"speed=2");
        assert!(!mods.join("sub/b.jar").exists());
        assert!(mods.join("c.jar").is_file() && mods.join("own.jar").is_file() && mods.join("a.jar").is_file());

        // отключённый мод (игроком или после вылета) сам не возвращается
        std::fs::rename(mods.join("c.jar"), mods.join("c.jar.disabled")).unwrap();
        assert_eq!(sync(&core, &inst, &inv, &link, false, &p).await.unwrap(), Synced::default());
        assert!(!mods.join("c.jar").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn picks_instance_and_account() {
        let base = std::env::temp_dir().join(format!("ferrum-join-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let core = Core::new(Paths::at(base.join("friend")), Config::default()).unwrap();
        let host_game = base.join("host");
        write(&host_game, "mods/a.jar", &jar("a", "1"));
        write(&host_game, "resourcepacks/MapPack.zip", b"map-resourcepack");
        let inv = Share::build(invite(), 1, Some(&host_game), &Default::default()).invite.clone();

        let extra = instance(&core, "С лишним модом", None);
        write(&instance::mods_dir(&core.paths, &extra.id), "a.jar", &jar("a", "1"));
        write(&instance::mods_dir(&core.paths, &extra.id), "more.jar", &jar("more", "1"));
        assert!(find_same(&core.paths, &inv).is_none());

        let same = instance(&core, "Та же", None);
        write(&instance::mods_dir(&core.paths, &same.id), "other-name.jar", &jar("a", "1"));
        write(&instance::mods_dir(&core.paths, &same.id), "off.jar.disabled", b"x");
        assert!(find_same(&core.paths, &inv).is_none(), "без ресурспака экземпляр не подходит");
        write(&instance::game_dir(&core.paths, &same.id), "resourcepacks/MapPack.zip", b"map-resourcepack");
        assert_eq!(find_same(&core.paths, &inv).map(|i| i.id), Some(same.id.clone()));
        let older = Invite { loader_version: Some("0.14".into()), ..inv.clone() };
        assert!(find_same(&core.paths, &older).is_none());

        assert!(find_own(&core.paths, &inv, "host").is_none());
        let own = instance(&core, "С другом: Алиса", Some("host"));
        assert_eq!(find_own(&core.paths, &inv, "host").map(|i| i.id), Some(own.id));
        assert!(find_own(&core.paths, &inv, "кто-то другой").is_none());

        // офлайн-игроку в открытый мир нужна заглушка, остальным — нет
        let me = Account::offline("Боб");
        let (account, stub) = account_for(&inv, me.clone()).await.unwrap();
        assert_eq!(account.authlib_root, stub.map(|s| s.root.clone()));
        assert!(account.authlib_root.is_some() && account.user_type == "legacy");
        assert!(account_for(&inv, Account::offline("алиса")).await.is_err(), "одинаковые ники");
        let server = Invite { world: WorldKind::Server, ..inv.clone() };
        assert!(account_for(&server, me.clone()).await.is_err());
        // Ely.by: в мир «для сети» идёт своим входом, на сервер с проверкой лицензии — нет
        let ely = Account { authlib_root: Some("ely".into()), ..me.clone() };
        assert!(account_for(&inv, ely.clone()).await.unwrap().1.is_none());
        assert!(account_for(&server, ely).await.is_err());
        let open_server = Invite { online_mode: false, ..server };
        assert!(account_for(&open_server, me).await.unwrap().1.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
