use eframe::egui;
use ferrum_core::config::Config;
use ferrum_core::custom_pack::{self, CustomPlan, ServerImport};
use ferrum_core::crash::{ApplyReport, RepairPlan};
use ferrum_core::instance::{self, Instance};
use ferrum_core::loaders::Loader;
use ferrum_core::modpack::ImportReport;
use ferrum_core::mods::manifest::ModsManifest;
use ferrum_core::mods::scan;
use ferrum_core::mods::sides::classify;
use ferrum_core::mods::sync::SyncReport;
use ferrum_core::mods::Side;
use ferrum_core::net::lan::LanWorld;
use ferrum_core::net::tunnel::{TunnelHost, TunnelJoin};
use ferrum_core::paths::Paths;
use ferrum_core::play::{self, Core};
use ferrum_core::progress::{Progress, SharedProgress};
use ferrum_core::server::{self, ServerCore, ServerEntry};
use ferrum_core::store::{InstallResult, ProjectKind, SearchPage, Source, StoreProject};
use ferrum_core::updater::{self, UpdateInfo};
use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc};
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Play,
    Store,
    Server,
    Network,
    Settings,
}

/// Куда ставим из магазина: в сборку или на сервер.
#[derive(Clone, PartialEq)]
pub enum StoreTarget {
    Instance(String),
    Server(String),
}

#[derive(Clone)]
pub enum Target {
    Instance(String),
    Server(String),
}

pub enum ServerCmd {
    Send(String),
    Stop,
    Kill,
}

#[derive(Clone)]
pub struct ModRow {
    pub file_name: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub side: Side,
    pub reason: String,
    pub overridden: bool,
}

pub struct DoctorState {
    pub target: Target,
    pub plan: RepairPlan,
    pub report: Option<ApplyReport>,
    pub busy: bool,
}

pub enum Msg {
    McVersions(Result<Vec<String>, String>),
    LoaderVersions { loader: Loader, mc: String, res: Result<Vec<String>, String> },
    ServerMcVersions { core: ServerCore, res: Result<Option<Vec<String>>, String> },
    ServerCoreVersions { core: ServerCore, mc: String, res: Result<Vec<String>, String> },
    TaskFinished(Result<String, String>),
    InstanceCreated(Result<Instance, String>),
    GameStarted { id: String, cmdline: String },
    GameLine(String),
    GameExited { id: String, code: Option<i32> },
    Mods { id: String, rows: Vec<ModRow> },
    Plan { target: Target, plan: RepairPlan },
    Repaired(Result<ApplyReport, String>),
    StoreResults { append: bool, res: Result<SearchPage, String> },
    StoreInstalled(Result<InstallResult, String>),
    ServerStarted { id: String, sync: Option<SyncReport>, ctl: UnboundedSender<ServerCmd> },
    ServerStartFailed(String),
    ServerLine(String),
    ServerExited { id: String, code: Option<i32> },
    SyncDone(Result<SyncReport, String>),
    Update(Option<UpdateInfo>),
    HostStarted(Result<TunnelHost, String>),
    JoinStarted(Result<(TunnelJoin, watch::Sender<bool>), String>),
    LanWorld(LanWorld),
    PackImported(Result<ImportReport, String>),
    CustomPrepared(Result<CustomPlan, String>),
    ServerPackImported(Result<ServerImport, String>),
    ServerContent { id: String, rows: Vec<ModRow> },
}

#[derive(Clone)]
pub struct Notifier {
    tx: mpsc::Sender<Msg>,
    ctx: egui::Context,
}

impl Notifier {
    pub fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }
}

pub struct App {
    pub rt: Arc<tokio::runtime::Runtime>,
    pub tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    pub ctx: egui::Context,
    pub core: Core,
    pub progress: SharedProgress,
    pub busy: usize,
    pub status: String,
    pub tab: Tab,
    pub max_mem: u32,
    pub cfg_draft: Config,
    // сборки
    pub instances: Vec<Instance>,
    pub sel_inst: Option<String>,
    pub mc_versions: Vec<String>,
    pub new_name: String,
    pub new_mc: String,
    pub new_loader: Loader,
    pub loader_versions: Vec<String>,
    pub new_loader_ver: Option<String>,
    pub mods: Vec<ModRow>,
    pub mods_for: Option<String>,
    pub game_running: Option<String>,
    pub game_log: VecDeque<String>,
    pub confirm_delete: bool,
    // магазин
    pub store_query: String,
    pub store_source: Source,
    pub store_target: Option<StoreTarget>,
    pub store_results: Vec<StoreProject>,
    pub store_total: u64,
    pub store_loading: bool,
    // сервер
    pub servers: Vec<ServerEntry>,
    pub sel_server: Option<String>,
    pub srv_new_name: String,
    pub srv_core: ServerCore,
    pub srv_mc: String,
    pub srv_mc_list: Option<Vec<String>>,
    pub srv_core_versions: Vec<String>,
    pub srv_core_ver: Option<String>,
    pub server_ctl: Option<UnboundedSender<ServerCmd>>,
    pub server_running: Option<String>,
    pub server_stopping: bool,
    pub server_log: VecDeque<String>,
    pub server_cmd: String,
    pub server_props: Vec<(String, String)>,
    pub props_for: Option<String>,
    pub last_sync: Option<SyncReport>,
    pub srv_content: Vec<ModRow>,
    pub srv_content_for: Option<String>,
    // сеть
    pub net_host: Option<TunnelHost>,
    pub net_join: Option<TunnelJoin>,
    pub net_announce_stop: Option<watch::Sender<bool>>,
    pub lan_worlds: Vec<(LanWorld, Instant)>,
    pub lan_listening: bool,
    pub lan_stop: Option<watch::Sender<bool>>,
    pub net_port: u16,
    pub net_ticket_input: String,
    pub net_join_port: u16,
    // импорт сборок
    pub pack_path: String,
    pub pack_report: Option<ImportReport>,
    pub store_kind: ProjectKind,
    // «Загрузить свою сборку»
    pub custom_open: bool,
    pub custom_path: String,
    pub custom_plan: Option<CustomPlan>,
    pub custom_name: String,
    pub custom_mc: String,
    pub custom_loader: Loader,
    pub custom_preview: Option<egui::TextureHandle>,
    pub custom_error: Option<String>,
    pub custom_as_server: bool,
    pub custom_server_core: ServerCore,
    pub icon_cache: HashMap<String, Option<egui::TextureHandle>>,
    // прочее
    pub doctor: Option<DoctorState>,
    pub update: Option<UpdateInfo>,
}

pub fn compute_mod_rows(paths: &Paths, inst: &Instance) -> Vec<ModRow> {
    let mods = scan::scan_dir(&instance::mods_dir(paths, &inst.id));
    let manifest = ModsManifest::load(&instance::mods_manifest_path(paths, &inst.id));
    mods.into_iter()
        .map(|m| {
            let key = m.file_name.trim_end_matches(".disabled").to_string();
            let d = classify(&m, manifest.mods.get(&key), &inst.mod_overrides);
            ModRow {
                name: m.display_name(),
                version: m.version.clone().unwrap_or_default(),
                enabled: m.enabled,
                side: d.side,
                reason: d.reason,
                overridden: inst.mod_overrides.contains_key(&key),
                file_name: m.file_name,
            }
        })
        .collect()
}

/// Моды или плагины сервера (в зависимости от ядра) для таблицы в карточке сервера.
pub fn compute_server_rows(paths: &Paths, e: &ServerEntry) -> Vec<ModRow> {
    let data = server::data_dir(paths, &e.id);
    if e.core.info().supports_plugins {
        return scan::scan_plugin_dir(&data.join("plugins"))
            .into_iter()
            .map(|p| ModRow {
                name: p.name.clone().unwrap_or_else(|| p.file_name.clone()),
                version: p.version.clone().unwrap_or_default(),
                enabled: p.enabled,
                side: Side::Server,
                reason: "плагин".into(),
                overridden: false,
                file_name: p.file_name,
            })
            .collect();
    }
    if e.core.info().supports_mods {
        let mods = scan::scan_dir(&data.join("mods"));
        let manifest = ModsManifest::load(&server::server_dir(paths, &e.id).join("ferrum-mods.json"));
        return mods
            .into_iter()
            .map(|m| {
                let key = m.file_name.trim_end_matches(".disabled").to_string();
                let d = classify(&m, manifest.mods.get(&key), &e.mod_overrides);
                ModRow {
                    name: m.display_name(),
                    version: m.version.clone().unwrap_or_default(),
                    enabled: m.enabled,
                    side: d.side,
                    reason: d.reason,
                    overridden: e.mod_overrides.contains_key(&key),
                    file_name: m.file_name,
                }
            })
            .collect();
    }
    vec![]
}

pub fn open_path(p: &std::path::Path) {
    let _ = std::fs::create_dir_all(p);
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(p).spawn();
    #[cfg(not(windows))]
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Arc<tokio::runtime::Runtime>) -> App {
        let paths = Paths::discover();
        let config = Config::load(&paths);
        let core = Core::new(paths, config.clone()).expect("не удалось создать папку данных лаунчера");
        crate::theme::apply(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let mut app = App {
            rt,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            core,
            progress: Progress::new(),
            busy: 0,
            status: String::new(),
            tab: Tab::Play,
            max_mem: play::max_memory_mb(),
            cfg_draft: config,
            instances: vec![],
            sel_inst: None,
            mc_versions: vec![],
            new_name: String::new(),
            new_mc: String::new(),
            new_loader: Loader::Fabric,
            loader_versions: vec![],
            new_loader_ver: None,
            mods: vec![],
            mods_for: None,
            game_running: None,
            game_log: VecDeque::new(),
            confirm_delete: false,
            store_query: String::new(),
            store_source: Source::Modrinth,
            store_target: None,
            store_results: vec![],
            store_total: 0,
            store_loading: false,
            servers: vec![],
            sel_server: None,
            srv_new_name: String::new(),
            srv_core: ServerCore::Paper,
            srv_mc: String::new(),
            srv_mc_list: None,
            srv_core_versions: vec![],
            srv_core_ver: None,
            server_ctl: None,
            server_running: None,
            server_stopping: false,
            server_log: VecDeque::new(),
            server_cmd: String::new(),
            server_props: vec![],
            props_for: None,
            last_sync: None,
            srv_content: vec![],
            srv_content_for: None,
            net_host: None,
            net_join: None,
            net_announce_stop: None,
            lan_worlds: vec![],
            lan_listening: false,
            lan_stop: None,
            net_port: 25565,
            net_ticket_input: String::new(),
            net_join_port: 25565,
            pack_path: String::new(),
            pack_report: None,
            store_kind: ProjectKind::Mod,
            custom_open: false,
            custom_path: String::new(),
            custom_plan: None,
            custom_name: String::new(),
            custom_mc: String::new(),
            custom_loader: Loader::Forge,
            custom_preview: None,
            custom_error: None,
            custom_as_server: false,
            custom_server_core: ServerCore::Vanilla,
            icon_cache: HashMap::new(),
            doctor: None,
            update: None,
        };
        app.refresh_lists();
        app.load_mc_versions();
        app.check_update();
        app
    }

    pub fn notifier(&self) -> Notifier {
        Notifier { tx: self.tx.clone(), ctx: self.ctx.clone() }
    }

    pub fn begin(&mut self, label: &str) {
        self.progress.reset(label);
        self.busy += 1;
    }

    pub fn refresh_lists(&mut self) {
        self.instances = instance::list(&self.core.paths);
        if self.sel_inst.as_ref().map(|id| !self.instances.iter().any(|i| &i.id == id)).unwrap_or(true) {
            self.sel_inst = self.instances.first().map(|i| i.id.clone());
            self.mods_for = None;
        }
        self.servers = server::list(&self.core.paths);
        if self.sel_server.as_ref().map(|id| !self.servers.iter().any(|s| &s.id == id)).unwrap_or(true) {
            self.sel_server = self.servers.first().map(|s| s.id.clone());
            self.props_for = None;
        }
        let valid = match &self.store_target {
            Some(StoreTarget::Instance(id)) => self.instances.iter().any(|i| &i.id == id),
            Some(StoreTarget::Server(id)) => self.servers.iter().any(|s| &s.id == id),
            None => false,
        };
        if !valid {
            self.store_target = self
                .instances
                .first()
                .map(|i| StoreTarget::Instance(i.id.clone()))
                .or_else(|| self.servers.first().map(|s| StoreTarget::Server(s.id.clone())));
        }
    }

    pub fn selected_instance(&self) -> Option<&Instance> {
        let id = self.sel_inst.as_ref()?;
        self.instances.iter().find(|i| &i.id == id)
    }

    pub fn selected_server(&self) -> Option<&ServerEntry> {
        let id = self.sel_server.as_ref()?;
        self.servers.iter().find(|s| &s.id == id)
    }

    fn load_mc_versions(&mut self) {
        let (core, n) = (self.core.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = core.mc_versions().await.map(|v| v.into_iter().map(|e| e.id).collect()).map_err(|e| format!("{e:#}"));
            n.send(Msg::McVersions(res));
        });
    }

    fn check_update(&mut self) {
        if !self.core.config.check_updates {
            return;
        }
        let (core, n) = (self.core.clone(), self.notifier());
        self.rt.spawn(async move {
            n.send(Msg::Update(updater::check_quiet(&core.http, &core.config.github_repo).await));
        });
    }

    pub fn fetch_loader_versions(&mut self) {
        if self.new_loader == Loader::Vanilla || self.new_mc.is_empty() {
            return;
        }
        let (core, n, loader, mc) = (self.core.clone(), self.notifier(), self.new_loader, self.new_mc.clone());
        self.rt.spawn(async move {
            let res = ferrum_core::loaders::list_loader_versions(&core.http, loader, &mc).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::LoaderVersions { loader, mc, res });
        });
    }

    pub fn fetch_server_versions(&mut self) {
        let (core, n, sc) = (self.core.clone(), self.notifier(), self.srv_core);
        self.srv_mc_list = None;
        self.rt.spawn(async move {
            let res = server::cores::list_mc_versions(&core.http, sc).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::ServerMcVersions { core: sc, res });
        });
    }

    pub fn fetch_server_core_versions(&mut self) {
        if self.srv_mc.is_empty() {
            return;
        }
        let (core, n, sc, mc) = (self.core.clone(), self.notifier(), self.srv_core, self.srv_mc.clone());
        self.rt.spawn(async move {
            let res = server::cores::list_core_versions(&core.http, sc, &mc).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::ServerCoreVersions { core: sc, mc, res });
        });
    }

    pub fn load_mods(&mut self, id: &str) {
        self.mods_for = Some(id.to_string());
        let Some(inst) = self.instances.iter().find(|i| i.id == id).cloned() else { return };
        let (paths, n) = (self.core.paths.clone(), self.notifier());
        self.rt.spawn_blocking(move || {
            let rows = compute_mod_rows(&paths, &inst);
            n.send(Msg::Mods { id: inst.id.clone(), rows });
        });
    }

    pub fn push_log(log: &mut VecDeque<String>, line: String) {
        if log.len() >= 2000 {
            log.pop_front();
        }
        log.push_back(line);
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::McVersions(Ok(v)) => {
                if self.new_mc.is_empty() {
                    self.new_mc = v.first().cloned().unwrap_or_default();
                }
                if self.srv_mc.is_empty() {
                    self.srv_mc = v.first().cloned().unwrap_or_default();
                }
                self.mc_versions = v;
                self.fetch_loader_versions();
                self.fetch_server_versions();
                self.fetch_server_core_versions();
            }
            Msg::McVersions(Err(e)) => self.status = format!("Список версий Minecraft недоступен: {e}"),
            Msg::LoaderVersions { loader, mc, res } => {
                if loader == self.new_loader && mc == self.new_mc {
                    match res {
                        Ok(v) => self.loader_versions = v,
                        Err(e) => self.status = format!("Версии загрузчика: {e}"),
                    }
                }
            }
            Msg::ServerMcVersions { core, res } => {
                if core == self.srv_core {
                    if let Ok(v) = res {
                        self.srv_mc_list = v;
                        if let Some(list) = &self.srv_mc_list {
                            if !list.contains(&self.srv_mc) {
                                self.srv_mc = list.first().cloned().unwrap_or_default();
                            }
                        }
                    }
                    self.fetch_server_core_versions();
                }
            }
            Msg::ServerCoreVersions { core, mc, res } => {
                if core == self.srv_core && mc == self.srv_mc {
                    self.srv_core_versions = res.unwrap_or_default();
                }
            }
            Msg::TaskFinished(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.status = match r {
                    Ok(s) => s,
                    Err(e) => format!("Ошибка: {e}"),
                };
                self.refresh_lists();
                self.mods_for = None;
            }
            Msg::InstanceCreated(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(i) => {
                        self.status = format!("Сборка «{}» готова", i.name);
                        self.sel_inst = Some(i.id.clone());
                        self.new_name.clear();
                    }
                    Err(e) => self.status = format!("Ошибка: {e}"),
                }
                let keep = self.sel_inst.clone();
                self.refresh_lists();
                if keep.is_some() {
                    self.sel_inst = keep;
                }
                self.mods_for = None;
            }
            Msg::GameStarted { id, cmdline } => {
                self.busy = self.busy.saturating_sub(1);
                self.game_running = Some(id);
                self.game_log.clear();
                Self::push_log(&mut self.game_log, format!("$ {cmdline}"));
                self.status = "Игра запущена".into();
            }
            Msg::GameLine(l) => Self::push_log(&mut self.game_log, l),
            Msg::GameExited { id, code } => {
                self.game_running = None;
                self.status = format!("Игра закрыта (код {})", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()));
                if code != Some(0) {
                    if let Some(inst) = self.instances.iter().find(|i| i.id == id).cloned() {
                        let (core, n) = (self.core.clone(), self.notifier());
                        self.rt.spawn_blocking(move || {
                            let plan = core.analyze_client_crash(&inst, code);
                            n.send(Msg::Plan { target: Target::Instance(inst.id.clone()), plan });
                        });
                    }
                }
            }
            Msg::Mods { id, rows } => {
                if self.mods_for.as_deref() == Some(id.as_str()) {
                    self.mods = rows;
                }
            }
            Msg::Plan { target, plan } => {
                if !plan.is_empty() {
                    self.doctor = Some(DoctorState { target, plan, report: None, busy: false });
                }
            }
            Msg::Repaired(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                if let Some(d) = self.doctor.as_mut() {
                    d.busy = false;
                    match r {
                        Ok(rep) => d.report = Some(rep),
                        Err(e) => self.status = format!("Ошибка исправления: {e}"),
                    }
                }
                let keep = self.sel_inst.clone();
                self.refresh_lists();
                self.sel_inst = keep.or(self.sel_inst.take());
                self.mods_for = None;
            }
            Msg::StoreResults { append, res } => {
                self.store_loading = false;
                match res {
                    Ok(p) => {
                        self.store_total = p.total;
                        if append {
                            self.store_results.extend(p.items);
                        } else {
                            self.store_results = p.items;
                        }
                    }
                    Err(e) => self.status = format!("Поиск: {e}"),
                }
            }
            Msg::StoreInstalled(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.status = match r {
                    Ok(res) => {
                        let mut s = format!("Установлено: {}", res.installed.join(", "));
                        if !res.manual.is_empty() {
                            s.push_str(&format!(" · скачайте вручную: {}", res.manual.join(" ")));
                        }
                        s
                    }
                    Err(e) => format!("Ошибка установки: {e}"),
                };
                self.mods_for = None;
            }
            Msg::ServerStarted { id, sync, ctl } => {
                self.busy = self.busy.saturating_sub(1);
                self.server_running = Some(id);
                self.server_ctl = Some(ctl);
                self.server_stopping = false;
                self.server_log.clear();
                if let Some(s) = &sync {
                    Self::push_log(
                        &mut self.server_log,
                        format!("[Ferrum] Моды синхронизированы: +{} на сервер, клиентских пропущено {}, не определено {}", s.copied.len(), s.client_only.len(), s.unknown.len()),
                    );
                }
                self.last_sync = sync;
            }
            Msg::ServerStartFailed(e) => {
                self.busy = self.busy.saturating_sub(1);
                self.status = format!("Сервер не запустился: {e}");
            }
            Msg::ServerLine(l) => Self::push_log(&mut self.server_log, l),
            Msg::ServerExited { id, code } => {
                self.server_running = None;
                self.server_ctl = None;
                let asked = self.server_stopping;
                self.server_stopping = false;
                self.status = format!("Сервер остановлен (код {})", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()));
                if !asked && code != Some(0) {
                    if let Some(entry) = self.servers.iter().find(|s| s.id == id).cloned() {
                        let (core, n) = (self.core.clone(), self.notifier());
                        self.rt.spawn_blocking(move || {
                            let plan = core.analyze_server_crash(&entry, code);
                            n.send(Msg::Plan { target: Target::Server(entry.id.clone()), plan });
                        });
                    }
                }
            }
            Msg::SyncDone(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                match r {
                    Ok(s) => {
                        self.status = format!("Моды синхронизированы: скопировано {}, клиентских пропущено {}, удалено лишних {}", s.copied.len(), s.client_only.len(), s.removed.len());
                        self.last_sync = Some(s);
                    }
                    Err(e) => self.status = format!("Синхронизация: {e}"),
                }
            }
            Msg::Update(u) => self.update = u,
            Msg::ServerContent { id, rows } => {
                if self.srv_content_for.as_deref() == Some(id.as_str()) {
                    self.srv_content = rows;
                }
            }
            Msg::HostStarted(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(h) => {
                        self.net_host = Some(h);
                        self.status = "Доступ открыт — передайте другу код".into();
                    }
                    Err(e) => self.status = format!("Не удалось открыть доступ: {e}"),
                }
            }
            Msg::JoinStarted(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok((j, stop)) => {
                        self.status = format!("Подключено. В игре: localhost:{}", j.local_addr.port());
                        self.net_join = Some(j);
                        self.net_announce_stop = Some(stop);
                    }
                    Err(e) => self.status = format!("Не удалось подключиться: {e}"),
                }
            }
            Msg::LanWorld(w) => {
                if let Some(slot) = self.lan_worlds.iter_mut().find(|(x, _)| x.port == w.port) {
                    *slot = (w, Instant::now());
                } else {
                    self.lan_worlds.push((w, Instant::now()));
                }
            }
            Msg::CustomPrepared(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(plan) => {
                        self.custom_name = plan.name.clone();
                        self.custom_mc = plan.mc_version.clone().unwrap_or_else(|| self.mc_versions.first().cloned().unwrap_or_default());
                        self.custom_loader = plan.loader.unwrap_or(Loader::Forge);
                        self.custom_error = None;
                        self.custom_as_server = plan.is_server_pack;
                        self.custom_server_core = plan.server_hint.core.unwrap_or(match plan.loader {
                            Some(Loader::Fabric) => ServerCore::Fabric,
                            Some(Loader::Forge) => ServerCore::Forge,
                            Some(Loader::NeoForge) => ServerCore::NeoForge,
                            _ => ServerCore::Vanilla,
                        });
                        if plan.mc_version.is_none() {
                            if let Some(v) = &plan.server_hint.mc_version {
                                self.custom_mc = v.clone();
                            }
                        }
                        self.custom_preview = plan
                            .icon
                            .as_ref()
                            .and_then(|p| instance::load_image_preview(p))
                            .map(|(size, px)| self.ctx.load_texture("custom_preview", egui::ColorImage::from_rgba_unmultiplied(size, &px), Default::default()));
                        if let Some(old) = self.custom_plan.take() {
                            custom_pack::discard(&old);
                        }
                        self.custom_plan = Some(plan);
                        self.custom_open = true;
                    }
                    Err(e) => {
                        self.custom_error = Some(e.clone());
                        self.status = format!("Не удалось разобрать сборку: {e}");
                    }
                }
            }
            Msg::ServerPackImported(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                match r {
                    Ok(rep) => {
                        self.status = format!("Сервер «{}» создан — примите EULA и нажмите «Запустить»", rep.entry.name);
                        self.sel_server = Some(rep.entry.id.clone());
                        self.tab = Tab::Server;
                        self.props_for = None;
                        self.refresh_lists();
                        self.sel_server = Some(rep.entry.id.clone());
                        if self.server_running.is_none() {
                            self.server_log.clear();
                            for n in &rep.notes {
                                Self::push_log(&mut self.server_log, format!("[Ferrum] {n}"));
                            }
                            for w in &rep.warnings {
                                Self::push_log(&mut self.server_log, format!("[Ferrum] ВНИМАНИЕ: {w}"));
                            }
                        }
                    }
                    Err(e) => {
                        self.status = format!("Ошибка установки сервера: {e}");
                        self.refresh_lists();
                    }
                }
            }
            Msg::PackImported(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(rep) => {
                        self.status = format!("Сборка «{}» импортирована", rep.instance.name);
                        self.sel_inst = Some(rep.instance.id.clone());
                        self.pack_report = Some(rep);
                        self.pack_path.clear();
                    }
                    Err(e) => self.status = format!("Ошибка импорта: {e}"),
                }
                let keep = self.sel_inst.clone();
                self.refresh_lists();
                if keep.is_some() {
                    self.sel_inst = keep;
                }
                self.mods_for = None;
            }
        }
    }

    pub fn drain_messages(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
    }

    pub fn apply_update(&mut self) {
        let Some(info) = self.update.clone() else { return };
        self.begin("Обновление лаунчера");
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            match updater::download_and_apply(&core.http, &info, &p).await {
                Ok(()) => {
                    let _ = updater::restart_self();
                    std::process::exit(0);
                }
                Err(e) => n.send(Msg::TaskFinished(Err(format!("обновление не удалось: {e:#}")))),
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_messages();
        egui::Panel::left("nav").exact_size(150.0).show(ui, |ui| self.ui_nav(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.ui_status(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            self.ui_update_banner(ui);
            match self.tab {
                Tab::Play => self.ui_play(ui),
                Tab::Store => self.ui_store(ui),
                Tab::Server => self.ui_server(ui),
                Tab::Network => self.ui_network(ui),
                Tab::Settings => self.ui_settings(ui),
            }
        });
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);
        self.ui_doctor(&ctx);
        self.ui_custom_dialog(&ctx);
        self.ui_pack_report(&ctx);
    }
}

impl App {
    fn ui_nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(egui::RichText::new("Ferrum").heading().color(crate::theme::ACCENT));
        ui.small(format!("v{}", updater::current_version()));
        ui.add_space(10.0);
        for (t, label) in [(Tab::Play, "Играть"), (Tab::Store, "Магазин"), (Tab::Server, "Сервер"), (Tab::Network, "Сеть"), (Tab::Settings, "Настройки")] {
            ui.selectable_value(&mut self.tab, t, label);
        }
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.busy > 0 {
                ui.spinner();
                ui.label(self.progress.label());
                ui.add(egui::ProgressBar::new(self.progress.fraction()).desired_width(220.0));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
            } else {
                ui.add(egui::Label::new(self.status.as_str()).truncate());
            }
        });
    }

    fn ui_update_banner(&mut self, ui: &mut egui::Ui) {
        let Some(u) = self.update.clone() else { return };
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(crate::theme::ACCENT, format!("Доступна версия {}", u.tag));
                if ui.add_enabled(self.busy == 0, egui::Button::new("Обновить и перезапустить")).clicked() {
                    self.apply_update();
                }
                if ui.button("Позже").clicked() {
                    self.update = None;
                }
            });
        });
    }
}
