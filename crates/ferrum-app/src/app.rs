use ferrum_core::tf;
use crate::i18n::tr;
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
use ferrum_core::net::lan::{self, LanWorld};
use ferrum_core::net::tunnel::{TunnelHost, TunnelJoin};
use ferrum_core::paths::Paths;
use ferrum_core::play::{self, Core};
use ferrum_core::progress::{Progress, SharedProgress};
use ferrum_core::server::{self, ServerCore, ServerEntry};
use ferrum_core::store::installed::InstalledEntry;
use ferrum_core::richtext::Block;
use ferrum_core::store::{Category, InstallResult, ProjectKind, SearchPage, SortBy, Source, StoreFile, StoreProject};
use ferrum_core::updater::{self, UpdateInfo};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Play,
    Store,
    Server,
    Friends,
    Packs,
    Settings,
    /// Новогодний раздел, виден только пока действует праздничное оформление.
    Holiday,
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
    pub ai: Option<String>,
    pub ai_busy: bool,
}

pub enum Msg {
    AiAnswer(Result<String, String>),
    McVersions(Result<Vec<String>, String>),
    LoaderVersions { loader: Loader, mc: String, res: Result<Vec<String>, String> },
    ChgLoaderVersions { id: String, res: Result<Vec<String>, String> },
    ServerMcVersions { core: ServerCore, res: Result<Option<Vec<String>>, String> },
    ServerCoreVersions { core: ServerCore, mc: String, res: Result<Vec<String>, String> },
    TaskFinished(Result<String, String>),
    InstanceCreated(Result<Instance, String>),
    PacksListed(Result<Vec<ferrum_core::packs::PackMeta>, String>),
    PacksMutationFinished,
    PresenceStarted(Result<std::sync::Arc<ferrum_core::net::friends::Presence>, String>),
    GameStarted { id: String, cmdline: String },
    /// «Играть вместе» не получилось.
    JoinFailed(String),
    /// Сервер готов — его можно показывать друзьям.
    ServerShared { id: String, world: Box<ferrum_core::net::share::Share> },
    /// Результат входа через Ely.by.
    ElyLogin(Result<ferrum_core::auth::ElyAccount, ferrum_core::auth::LoginError>),
    ElyLoggedOut,
    BackupDone { scope: String, res: Result<String, String> },
    UpdatesChecked { scope: String, res: Result<Vec<ferrum_core::store::updates::UpdateItem>, String> },
    UpdatesApplied { scope: String, done: Vec<String>, errors: Vec<String>, manual: Vec<String> },
    GameLine(String),
    GameExited { id: String, code: Option<i32> },
    Mods { id: String, rows: Vec<ModRow> },
    Plan { target: Target, plan: RepairPlan },
    Repaired(Result<ApplyReport, String>),
    StoreResults { append: bool, gen: u64, res: Result<SearchPage, String> },
    StoreCategories { source: Source, kind: ProjectKind, res: Result<Vec<Category>, String> },
    DetailBody { source: Source, id: String, res: Result<Vec<Block>, String> },
    DetailFiles { source: Source, id: String, res: Result<Vec<StoreFile>, String> },
    DetailTranslated { source: Source, id: String, res: Result<Vec<Block>, String> },
    StoreInstalled(Result<InstallResult, String>),
    ServerStarted { id: String, sync: Option<SyncReport>, ctl: UnboundedSender<ServerCmd> },
    ServerStartFailed(String),
    ServerLine(String),
    ServerExited { id: String, code: Option<i32> },
    SyncDone(Result<SyncReport, String>),
    Update(Option<UpdateInfo>),
    UpdateCheckResult(Result<Option<UpdateInfo>, String>),
    HostStarted(Result<TunnelHost, String>),
    JoinStarted(Result<(TunnelJoin, watch::Sender<bool>), String>),
    LanWorld(LanWorld),
    PackImported(Result<ImportReport, String>),
    CustomPrepared(Result<CustomPlan, String>),
    ServerPackImported(Result<ServerImport, String>),
    ServerContent { id: String, rows: Vec<ModRow> },
    KeyChecked(Result<(), String>),
    InstalledIndex { target: Option<StoreTarget>, entries: Vec<InstalledEntry> },
    StoreIcon { url: String, img: Option<instance::Rgba> },
    /// Картинка из описания/превью/галереи (`key` — ключ кэша).
    DescImage { key: String, img: Option<instance::Rgba> },
}

/// Дескриптор окна для управления из трея (только Windows).
fn window_hwnd(_cc: &eframe::CreationContext<'_>) -> isize {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = _cc.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                return w.hwnd.get();
            }
        }
    }
    0
}

/// Открытая в магазине карточка проекта (описание + версии).
pub struct Detail {
    pub project: StoreProject,
    pub kind: ProjectKind,
    /// 0 — описание, 1 — версии.
    pub tab: u8,
    pub body: Option<Result<Vec<Block>, String>>,
    pub files: Option<Result<Vec<StoreFile>, String>>,
    pub only_matching: bool,
    pub translated: Option<Result<Vec<Block>, String>>,
    pub translating: bool,
    pub show_translated: bool,
    /// Номер открытого в галерее скриншота.
    pub viewing: Option<usize>,
}

#[derive(Clone)]
pub struct Notifier {
    tx: mpsc::Sender<Msg>,
    ctx: egui::Context,
    /// Вызывается при закрытии игры: возвращает окно из трея напрямую (без цикла egui).
    restore: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Notifier {
    pub fn send(&self, m: Msg) {
        if matches!(m, Msg::GameExited { .. }) {
            if let Some(f) = &self.restore {
                f();
            }
        }
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }
}

pub struct App {
    pub rt: Arc<tokio::runtime::Runtime>,
    pub tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    pub ctx: egui::Context,
    pub background_texture: Option<egui::TextureHandle>,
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
    pub mods_search: String,
    pub game_running: Option<String>,
    pub chg_versions: Vec<String>,
    pub chg_for: Option<String>,
    pub chg_sel: Option<String>,
    pub packs_boot: bool,
    pub bisect: Option<ferrum_core::bisect::Bisect>,
    pub bisect_inst: Option<String>,
    pub game_started_at: Option<std::time::Instant>,
    pub game_log: VecDeque<String>,
    pub confirm_delete: bool,
    // магазин
    pub store_query: String,
    pub store_search_due: Option<Instant>,
    pub store_source: Source,
    pub store_target: Option<StoreTarget>,
    /// Магазин открыт без привязки к сборке/серверу (только просмотр).
    pub store_browse_only: bool,
    /// Файл мода, для которого ждём подтверждения удаления.
    pub del_confirm: Option<String>,
    pub store_results: Vec<StoreProject>,
    pub store_total: u64,
    pub store_loading: bool,
    pub store_error: Option<String>,
    pub store_installed: Vec<InstalledEntry>,
    pub store_installed_for: Option<StoreTarget>,
    pub store_icons: HashMap<String, Option<egui::TextureHandle>>,
    pub store_icon_fails: HashMap<String, u8>,
    /// Картинки из описаний проектов (None — ещё грузится или не удалось).
    pub desc_images: HashMap<String, Option<egui::TextureHandle>>,
    pub desc_order: VecDeque<String>,
    pub desc_failed: HashSet<String>,
    pub store_searched: bool,
    pub store_filter: bool,
    pub store_sort: SortBy,
    /// Выбранные категории магазина и режим «любая из выбранных».
    pub store_cat_sel: Vec<String>,
    pub store_cat_any: bool,
    pub store_manual_mc: String,
    pub store_manual_loader: Option<Loader>,
    pub store_categories: HashMap<(Source, ProjectKind), Vec<Category>>,
    pub store_cat_requested: HashSet<(Source, ProjectKind)>,
    pub store_auto_done: bool,
    pub store_gen: u64,
    pub store_detail: Option<Detail>,
    /// Найденные обновления по областям (`i:<сборка>` / `s:<сервер>`).
    pub updates: HashMap<String, crate::tab_updates::UpdatesState>,
    /// Копии миров по областям; удалить запись — список перечитается.
    pub backups: HashMap<String, Vec<ferrum_core::backup::BackupInfo>>,
    pub backup_confirm: Option<String>,
    /// Вошедший аккаунт Ely.by (None — офлайн-ник).
    pub ely: Option<ferrum_core::auth::ElyAccount>,
    pub ely_login: String,
    pub ely_password: String,
    pub ely_totp: String,
    pub ely_need_totp: bool,
    pub ely_error: Option<String>,
    pub ely_busy: bool,
    /// Окно (HWND) для работы с треем; 0 — нет (не Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub hwnd: isize,
    /// Окно сейчас скрыто в трей.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub hidden: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(windows)]
    pub tray: Option<crate::tray::Tray>,
    pub key_status: Option<Result<(), String>>,
    /// Показывать ли окно изменений текущей версии.
    pub release_notes_open: bool,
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
    pub server_announce_stop: Option<watch::Sender<bool>>,
    pub server_port: Option<u16>,
    pub server_stopping: bool,
    /// Когда запускать сервер после падения: (id сервера, момент).
    pub server_restart_at: Option<(String, std::time::Instant)>,
    /// Моменты прошлых автоперезапусков (для ограничения частоты).
    pub server_restarts: Vec<(String, std::time::Instant)>,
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
    pub presence: Option<std::sync::Arc<ferrum_core::net::friends::Presence>>,
    pub presence_starting: bool,
    pub presence_error: Option<String>,
    pub presence_retry_at: Option<std::time::Instant>,
    pub friends: Vec<ferrum_core::net::friends::Friend>,
    pub friend_code: String,
    pub friend_name: String,
    pub friend_msg: Option<String>,
    /// Что сейчас открыто для друзей: мир из игры или локальный сервер.
    pub share: ferrum_core::net::share::ShareSlot,
    /// Почему не вышло последнее «Играть вместе».
    pub join_error: Option<String>,
    pub packs: Vec<ferrum_core::packs::PackMeta>,
    pub packs_loaded: bool,
    pub packs_loading: bool,
    pub packs_error: Option<String>,
    pub pack_pub_inst: Option<String>,
    pub pack_pub_name: String,
    pub pack_pub_desc: String,
    pub pack_query: String,
    pub pack_delete_confirm: Option<String>,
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
    pub update_checking: bool,
    pub update_checked: bool,
    pub update_error: Option<String>,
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
                reason: tr("плагин").into(),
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

/// 15408490 → «15,4 млн», 12345 → «12,3 тыс».
pub fn fmt_downloads(n: u64) -> String {
    if n >= 1_000_000 {
        tf!("{} млн", format!("{:.1}", n as f64 / 1_000_000.0)).replace('.', ",")
    } else if n >= 1_000 {
        tf!("{} тыс", format!("{:.1}", n as f64 / 1_000.0)).replace('.', ",")
    } else {
        n.to_string()
    }
}

/// Плашка с первой буквой вместо отсутствующей картинки.
pub fn letter_box(ui: &mut egui::Ui, name: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    ui.painter().rect_filled(rect, 6.0, egui::Color32::from_rgb(70, 46, 34));
    let letter = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(size * 0.5), crate::theme::accent());
}

pub fn fmt_bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let f = n as f64;
    if f >= 1024.0 * MB {
        tf!("{} ГБ", format!("{:.2}", f / (1024.0 * MB)))
    } else if f >= MB {
        tf!("{} МБ", format!("{:.1}", f / MB))
    } else {
        tf!("{} КБ", format!("{:.0}", f / 1024.0))
    }
}

pub fn open_path(p: &std::path::Path) {
    let _ = std::fs::create_dir_all(p);
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(p).spawn();
    #[cfg(not(windows))]
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
}

pub(crate) fn load_background_texture(ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
    let path = std::path::Path::new(path.trim());
    if !path.is_file() || std::fs::metadata(path).ok()?.len() > 25 * 1024 * 1024 { return None; }
    let bytes = std::fs::read(path).ok()?;
    let (size, pixels) = ferrum_core::instance::decode_thumbnail(&bytes, 2560)?;
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
    Some(ctx.load_texture("launcher-background", image, egui::TextureOptions::LINEAR))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Arc<tokio::runtime::Runtime>) -> App {
        let paths = Paths::discover();
        let config = Config::load(&paths);
        let release_notes_open = config.last_seen_release_notes != updater::current_version().to_string();
        let core_paths = paths.clone();
        let core = Core::new(paths, config.clone()).expect("не удалось создать папку данных лаунчера");
        crate::theme::apply(&cc.egui_ctx, &config);
        crate::i18n::set_lang(&config.language);
        let (tx, rx) = mpsc::channel();
        let mut app = App {
            rt,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            background_texture: None,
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
            mods_search: String::new(),
            game_running: None,
            chg_versions: Vec::new(),
            chg_for: None,
            chg_sel: None,
            packs_boot: false,
            bisect: None,
            bisect_inst: None,
            game_started_at: None,
            game_log: VecDeque::new(),
            confirm_delete: false,
            store_query: String::new(),
            store_search_due: None,
            store_source: Source::Modrinth,
            store_target: None,
            store_browse_only: false,
            del_confirm: None,
            store_results: vec![],
            store_total: 0,
            store_loading: false,
            store_error: None,
            store_installed: vec![],
            store_installed_for: None,
            store_icons: HashMap::new(),
            store_icon_fails: HashMap::new(),
            desc_images: HashMap::new(),
            desc_order: VecDeque::new(),
            desc_failed: HashSet::new(),
            store_searched: false,
            store_filter: true,
            store_sort: SortBy::Relevance,
            store_cat_sel: Vec::new(),
            store_cat_any: false,
            store_manual_mc: String::new(),
            store_manual_loader: None,
            store_categories: HashMap::new(),
            store_cat_requested: HashSet::new(),
            store_auto_done: false,
            store_gen: 0,
            store_detail: None,
            updates: HashMap::new(),
            backups: HashMap::new(),
            backup_confirm: None,
            ely: ferrum_core::auth::load(&core_paths),
            ely_login: String::new(),
            ely_password: String::new(),
            ely_totp: String::new(),
            ely_need_totp: false,
            ely_error: None,
            ely_busy: false,
            hwnd: window_hwnd(cc),
            hidden: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(windows)]
            tray: None,
            key_status: None,
            release_notes_open,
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
            server_announce_stop: None,
            server_port: None,
            server_stopping: false,
            server_restart_at: None,
            server_restarts: Vec::new(),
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
            presence: None,
            presence_starting: false,
            presence_error: None,
            presence_retry_at: None,
            friends: Vec::new(),
            friend_code: String::new(),
            friend_name: String::new(),
            friend_msg: None,
            share: Default::default(),
            join_error: None,
            packs: Vec::new(),
            packs_loaded: false,
            packs_loading: false,
            packs_error: None,
            pack_pub_inst: None,
            pack_pub_name: String::new(),
            pack_pub_desc: String::new(),
            pack_query: String::new(),
            pack_delete_confirm: None,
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
            update_checking: false,
            update_checked: false,
            update_error: None,
        };
        app.background_texture = load_background_texture(&app.ctx, &app.core.config.background_image);
        app.refresh_lists();
        #[cfg(windows)]
        if app.hwnd != 0 {
            app.tray = crate::tray::create(app.hwnd, app.hidden.clone(), &tr("Показать лаунчер"), &tr("Выход"));
        }
        #[cfg(debug_assertions)]
        if std::env::var("FERRUM_DEMO").is_ok() {
            app.load_demo();
        }
        app.load_mc_versions();
        app.check_update(false);
        // друзья должны видеть нас и наш мир сразу, а не после захода во вкладку «Друзья»
        app.friends = ferrum_core::net::friends::load_friends(&app.core.paths);
        if !app.friends.is_empty() {
            app.start_presence();
        }
        app
    }

    pub fn notifier(&self) -> Notifier {
        #[allow(unused_mut)]
        let mut restore: Option<Arc<dyn Fn() + Send + Sync>> = None;
        #[cfg(windows)]
        if self.hwnd != 0 {
            let (h, hid) = (self.hwnd, self.hidden.clone());
            restore = Some(Arc::new(move || {
                if hid.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    crate::tray::show(h);
                }
            }));
        }
        Notifier { tx: self.tx.clone(), ctx: self.ctx.clone(), restore }
    }

    /// Убирает лаунчер на время игры: в трей (Windows) или сворачивает в панель задач.
    fn hide_for_game(&mut self) {
        #[cfg(windows)]
        if self.tray.is_some() && self.hwnd != 0 {
            self.hidden.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::tray::hide(self.hwnd);
            return;
        }
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    /// Что друзья видят о нас в списке.
    pub fn update_presence_status(&self) {
        if let Some(p) = &self.presence {
            let status = if self.game_running.is_some() { tr("Играет в Minecraft") } else { tr("В лаунчере") };
            p.set_me(&self.core.config.username, &status);
        }
    }

    pub fn begin(&mut self, label: impl AsRef<str>) {
        let label = label.as_ref();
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
        if !valid && !self.store_browse_only {
            self.store_target = self
                .instances
                .first()
                .map(|i| StoreTarget::Instance(i.id.clone()))
                .or_else(|| self.servers.first().map(|s| StoreTarget::Server(s.id.clone())));
        }
    }

    /// Только для отладочной сборки: примеры карточек магазина без сети (`FERRUM_DEMO=1`).
    #[cfg(debug_assertions)]
    fn load_demo(&mut self) {
        let mk = |source, id: &str, slug: &str, title: &str, desc: &str, dl: u64, allow: bool| StoreProject {
            source,
            id: id.into(),
            slug: slug.into(),
            title: title.into(),
            description: desc.into(),
            author: tr("автор").into(),
            downloads: dl,
            icon_url: None,
            client_side: Some("required".into()),
            server_side: Some("optional".into()),
            page_url: "https://modrinth.com".into(),
            allow_distribution: allow,
            preview_url: None,
            gallery: Vec::new(),
        };
        self.store_results = vec![
            mk(Source::Modrinth, "a", "sodium", "Sodium", "Мощный движок отрисовки, который заметно повышает FPS и убирает микрофризы.", 15_408_490, true),
            mk(Source::Modrinth, "b", "ferrite-core", "FerriteCore", "Снижает потребление оперативной памяти модами и игрой.", 8_300_000, true),
            mk(Source::CurseForge, "c", "secret-mod", "Secret Mod", "Автор запретил распространение через сторонние программы.", 120_000, false),
            mk(Source::Modrinth, "d", "fabric-api", "Fabric API", "Библиотека хуков и API для модов Fabric.", 42_000_000, true),
            mk(Source::Modrinth, "e", "lithium", "Lithium", "Оптимизация игровой логики: тики, ИИ, физика.", 12_000_000, true),
        ];
        // демо-превью: градиенты вместо загрузки из сети
        let colors: [([u8; 3], [u8; 3]); 3] = [([30, 120, 200], [20, 40, 90]), ([200, 110, 40], [90, 30, 20]), ([60, 160, 90], [20, 70, 60])];
        for (i, (a, b)) in colors.iter().enumerate() {
            let (w, h) = (420usize, 236usize);
            let mut px = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                for x in 0..w {
                    let t = (x + y) as f32 / (w + h) as f32;
                    for c in 0..3 {
                        px.push((a[c] as f32 + (b[c] as f32 - a[c] as f32) * t) as u8);
                    }
                    px.push(255);
                }
            }
            let tex = self.ctx.load_texture(format!("demo-{i}"), egui::ColorImage::from_rgba_unmultiplied([w, h], &px), Default::default());
            self.desc_images.insert(format!("p:demo-{i}"), Some(tex.clone()));
            self.desc_images.insert(format!("f:demo-{i}"), Some(tex));
        }
        for i in [0usize, 1, 3] {
            self.store_results[i].preview_url = Some(format!("demo-{}", i % 3));
            self.store_results[i].gallery = (0..3).map(|k| ferrum_core::store::GalleryImage { thumb: format!("demo-{k}"), full: format!("demo-{k}") }).collect();
        }
        let cats = ["Adventure", "Decoration", "Magic", "Optimization", "Technology", "Utility"].iter().map(|n| ferrum_core::store::Category { id: n.to_lowercase(), name: n.to_string() }).collect();
        self.store_categories.insert((Source::Modrinth, ProjectKind::Mod), cats);
        self.store_cat_requested.insert((Source::Modrinth, ProjectKind::Mod));
        if std::env::var("FERRUM_DEMO").as_deref() == Ok("cats") {
            self.store_cat_sel = vec!["magic".into(), "technology".into()];
        }
        self.store_total = 5;
        self.store_searched = true;
        self.tab = Tab::Store;
        if matches!(std::env::var("FERRUM_DEMO").as_deref(), Ok("updates") | Ok("backups")) {
            use ferrum_core::store::{updates::UpdateItem, StoreFile};
            let inst = Instance {
                id: "demo".into(),
                name: "Демо-сборка".into(),
                mc_version: "1.20.1".into(),
                loader: Loader::Fabric,
                loader_version: None,
                version_id: "x".into(),
                memory_mb: None,
                java_path: None,
                jvm_args: None,
                resolution: None,
                fullscreen: false,
                created: 0,
                mod_overrides: Default::default(),
            pack_id: None,
            pack_updated: 0,
            join_host: None,
            };
            self.instances = vec![inst];
            self.sel_inst = Some("demo".into());
            self.mods_for = Some("demo".into());
            self.mods = ["Sodium", "Lithium", "Fabric API"]
                .iter()
                .map(|n| ModRow { file_name: format!("{}.jar", n.to_lowercase().replace(' ', "-")), name: n.to_string(), version: "1.0".into(), enabled: true, side: Side::Both, reason: String::new(), overridden: false })
                .collect();
            let mk = |kind: ProjectKind, key: &str, title: &str, ver: &str, enabled: bool| UpdateItem {
                kind,
                key: key.into(),
                title: title.into(),
                source: Source::Modrinth,
                project_id: "p".into(),
                current_file_id: "old".into(),
                enabled,
                latest: StoreFile {
                    source: Source::Modrinth,
                    project_id: "p".into(),
                    file_id: "new".into(),
                    version_name: ver.into(),
                    file_name: format!("{key}-new.jar"),
                    url: None,
                    sha1: None,
                    size: 1,
                    game_versions: vec![],
                    loaders: vec![],
                    release: 1,
                    client_side: None,
                    server_side: None,
                    required_deps: vec![],
                },
            };
            let st = self.updates.entry("i:demo".into()).or_default();
            st.checked = true;
            st.items = vec![
                mk(ProjectKind::Mod, "sodium.jar", "Sodium", "0.5.8", true),
                mk(ProjectKind::Mod, "fabric-api.jar", "Fabric API", "0.92.1", false),
                mk(ProjectKind::ResourcePack, "faithful.zip", "Faithful 32x", "1.20.1-r2", true),
                mk(ProjectKind::Shader, "complementary.zip", "Complementary Shaders", "r5.2", true),
            ];
            if std::env::var("FERRUM_DEMO").as_deref() == Ok("backups") {
                st.items.clear();
            }
            self.tab = Tab::Play;
        }
        if std::env::var("FERRUM_DEMO").as_deref() == Ok("tiles") {
            self.core.config.store_tiles = true;
        }
        if std::env::var("FERRUM_DEMO").as_deref() == Ok("gallery") {
            let p = self.store_results[0].clone();
            self.open_detail(p, ProjectKind::Mod);
            if let Some(d) = self.store_detail.as_mut() {
                d.tab = 2;
            }
        }
    }

    pub fn clear_store_results(&mut self) {
        self.store_results.clear();
        self.store_loading = false;
        self.store_search_due = None;
        self.store_total = 0;
        self.store_searched = false;
        self.store_error = None;
        self.store_auto_done = false;
        self.store_gen += 1;
    }

    /// Сервер запущен — рассылаем «маячок», чтобы он появился в «Сетевая игра → Локальная сеть» (обычные серверы сами этого не делают).
    fn start_server_announce(&mut self) {
        if self.server_announce_stop.is_some() {
            return;
        }
        let Some(id) = self.server_running.clone() else { return };
        let name = self.servers.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_else(|| tr("сервер").into());
        let port = self.server_port.unwrap_or(25565);
        let (tx, rx) = watch::channel(false);
        self.server_announce_stop = Some(tx);
        self.rt.spawn(lan::announce(format!("Ferrum: {name}"), port, rx));
        Self::push_log(&mut self.server_log, tf!("[Ferrum] Сервер виден в «Сетевая игра → Локальная сеть» (порт {})", port));
    }

    fn stop_server_announce(&mut self) {
        if let Some(s) = self.server_announce_stop.take() {
            let _ = s.send(true);
        }
        self.server_port = None;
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

    fn check_update(&mut self, force: bool) {
        if (!force && !self.core.config.check_updates) || self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_error = None;
        let (core, n) = (self.core.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = updater::check(&core.http, &core.config.github_repo).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::UpdateCheckResult(res));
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
            Msg::McVersions(Err(e)) => self.status = tf!("Список версий Minecraft недоступен: {}", e),
            Msg::ChgLoaderVersions { id, res } => {
                if self.chg_for.as_deref() == Some(id.as_str()) {
                    match res {
                        Ok(v) => self.chg_versions = v,
                        Err(e) => self.status = tf!("Версии загрузчика: {}", e),
                    }
                }
            }
            Msg::LoaderVersions { loader, mc, res } => {
                if loader == self.new_loader && mc == self.new_mc {
                    match res {
                        Ok(v) => self.loader_versions = v,
                        Err(e) => self.status = tf!("Версии загрузчика: {}", e),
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
                self.store_installed_for = None;
                self.status = match r {
                    Ok(s) => s,
                    Err(e) => tf!("Ошибка: {}", e),
                };
                self.refresh_lists();
                self.mods_for = None;
            }
            Msg::PresenceStarted(r) => {
                self.presence_starting = false;
                match r {
                    Ok(p) => {
                        p.set_friends(self.friends.iter().map(|f| f.id.clone()).collect());
                        self.presence = Some(p);
                        self.presence_error = None;
                        self.presence_retry_at = None;
                        self.update_presence_status();
                    }
                    Err(e) => {
                        self.presence_error = Some(e);
                        self.presence_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                    }
                }
            }
            Msg::PacksMutationFinished => {
                self.packs_loaded = false;
                self.pack_delete_confirm = None;
            }
            Msg::PacksListed(r) => {
                self.packs_loading = false;
                self.packs_loaded = true;
                match r {
                    Ok(v) => {
                        if let Some(m) = v.iter().find(|m| self.instances.iter().any(|i| i.pack_id.as_deref() == Some(m.id.as_str()) && m.updated > i.pack_updated)) {
                            self.status = tf!("Вышло обновление сборки «{}» — вкладка «Сборки авторов»", m.name);
                        }
                        self.packs = v;
                        self.packs_error = None;
                    }
                    Err(e) => self.packs_error = Some(e),
                }
            }
            Msg::InstanceCreated(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(i) => {
                        self.status = tf!("Сборка «{}» готова", i.name);
                        self.sel_inst = Some(i.id.clone());
                        self.new_name.clear();
                    }
                    Err(e) => self.status = tf!("Ошибка: {}", e),
                }
                let keep = self.sel_inst.clone();
                self.refresh_lists();
                if keep.is_some() {
                    self.sel_inst = keep;
                }
                self.mods_for = None;
            }
            Msg::ElyLogin(r) => {
                self.ely_busy = false;
                match r {
                    Ok(acc) => {
                        if let Err(e) = ferrum_core::auth::save(&self.core.paths, &acc) {
                            self.ely_error = Some(tf!("Не удалось сохранить вход: {}", e));
                        } else {
                            self.status = tf!("Вход выполнен: {}", acc.username);
                            self.ely = Some(acc);
                            self.ely_password.clear();
                            self.ely_totp.clear();
                            self.ely_need_totp = false;
                            self.ely_error = None;
                        }
                    }
                    Err(ferrum_core::auth::LoginError::TwoFactor) => {
                        self.ely_need_totp = true;
                        self.ely_error = Some(tr("Включена двухфакторная защита — введите код из приложения и нажмите «Войти»"));
                    }
                    Err(ferrum_core::auth::LoginError::Message(m)) => self.ely_error = Some(m),
                }
            }
            Msg::UpdatesChecked { scope, res } => {
                let st = self.updates.entry(scope).or_default();
                st.checking = false;
                st.checked = true;
                match res {
                    Ok(items) => {
                        st.items = items;
                        st.error = None;
                    }
                    Err(e) => {
                        st.items.clear();
                        st.error = Some(e);
                    }
                }
            }
            Msg::UpdatesApplied { scope, done, errors, manual } => {
                self.busy = self.busy.saturating_sub(1);
                if let Some(st) = self.updates.get_mut(&scope) {
                    st.items.retain(|i| !done.contains(&crate::tab_updates::item_id(i)));
                }
                self.mods_for = None;
                self.srv_content_for = None;
                self.store_installed_for = None;
                let mut s = tf!("Обновлено: {}", done.len());
                if !errors.is_empty() {
                    s.push_str(&tf!(" · ошибки: {}", errors.join("; ")));
                }
                if !manual.is_empty() {
                    s.push_str(&tf!(" · скачайте вручную: {}", manual.join(" ")));
                }
                self.status = s;
            }
            Msg::BackupDone { scope, res } => {
                self.busy = self.busy.saturating_sub(1);
                self.backups.remove(&scope);
                self.backup_confirm = None;
                self.mods_for = None;
                self.srv_content_for = None;
                self.status = match res {
                    Ok(s) => s,
                    Err(e) => tf!("Ошибка: {}", e),
                };
            }
            Msg::ElyLoggedOut => {
                self.ely = None;
                self.status = tr("Вы вышли из аккаунта Ely.by");
            }
            Msg::GameStarted { id, cmdline } => {
                self.busy = self.busy.saturating_sub(1);
                // «Играть вместе» могло только что создать сборку
                self.refresh_lists();
                self.sel_inst = Some(id.clone());
                self.mods_for = None;
                self.game_running = Some(id);
                self.update_presence_status();
                self.game_started_at = Some(std::time::Instant::now());
                self.game_log.clear();
                Self::push_log(&mut self.game_log, format!("$ {cmdline}"));
                self.status = tr("Игра запущена");
                if self.core.config.minimize_on_game {
                    self.hide_for_game();
                }
            }
            Msg::GameLine(l) => Self::push_log(&mut self.game_log, l),
            Msg::GameExited { id, code } => {
                self.game_running = None;
                self.update_presence_status();
                if self.core.config.minimize_on_game {
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                self.status = tf!("Игра закрыта (код {})", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()));
                if self.core.config.auto_backup {
                    let (paths, bid, keep) = (self.core.paths.clone(), id.clone(), self.core.config.backup_keep.max(1) as usize);
                    self.rt.spawn_blocking(move || {
                        let dest = ferrum_core::backup::backups_dir(&paths, &format!("inst-{bid}"));
                        let _ = ferrum_core::backup::auto_backup(&dest, &ferrum_core::backup::instance_sources(&paths, &bid), keep);
                    });
                }
                if self.core.config.share_options {
                    if let Some(inst) = self.instances.iter().find(|i| i.id == id) {
                        let gd = ferrum_core::instance::game_dir(&self.core.paths, &inst.id);
                        ferrum_core::shared_options::save(&self.core.paths, &gd, &inst.mc_version);
                    }
                }
                // Старые Forge (1.7.10) глотают ошибку и выходят с кодом 0: быстрый выход с ошибками в логе тоже разбираем.
                let quick = self.game_started_at.take().map(|t| t.elapsed().as_secs() < 180).unwrap_or(false);
                let has_errors = self.game_log.iter().any(|l| l.contains("Exception") || l.contains("Caused by") || l.contains("FATAL") || l.contains("/ERROR]") || l.starts_with("[ERROR]"));
                if code != Some(0) || (quick && has_errors) {
                    if let Some(inst) = self.instances.iter().find(|i| i.id == id).cloned() {
                        let (core, n) = (self.core.clone(), self.notifier());
                        let console = self.game_log.iter().cloned().collect::<Vec<_>>().join("\n");
                        self.rt.spawn_blocking(move || {
                            let plan = core.analyze_client_crash(&inst, code, &console);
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
                // даже если причина не распознана — окно нужно: из него можно спросить ИИ и отправить отчёт
                self.doctor = Some(DoctorState { target, plan, report: None, busy: false, ai: None, ai_busy: false });
            }
            Msg::AiAnswer(r) => {
                if let Some(d) = self.doctor.as_mut() {
                    d.ai_busy = false;
                    d.ai = Some(r.unwrap_or_else(|e| e));
                }
            }
            Msg::Repaired(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.store_installed_for = None;
                if let Some(d) = self.doctor.as_mut() {
                    d.busy = false;
                    match r {
                        Ok(rep) => d.report = Some(rep),
                        Err(e) => self.status = tf!("Ошибка исправления: {}", e),
                    }
                }
                let keep = self.sel_inst.clone();
                self.refresh_lists();
                self.sel_inst = keep.or(self.sel_inst.take());
                self.mods_for = None;
            }
            Msg::StoreCategories { source, kind, res } => {
                if let Ok(list) = res {
                    self.store_categories.insert((source, kind), list);
                }
            }
            Msg::DetailBody { source, id, res } => {
                if let Some(d) = self.store_detail.as_mut().filter(|d| d.project.source == source && d.project.id == id) {
                    d.body = Some(res);
                }
            }
            Msg::DetailTranslated { source, id, res } => {
                if let Some(d) = self.store_detail.as_mut().filter(|d| d.project.source == source && d.project.id == id) {
                    d.translating = false;
                    d.show_translated = res.is_ok();
                    d.translated = Some(res);
                }
            }
            Msg::DetailFiles { source, id, res } => {
                if let Some(d) = self.store_detail.as_mut().filter(|d| d.project.source == source && d.project.id == id) {
                    d.files = Some(res);
                }
            }
            Msg::StoreResults { append, gen, res } => {
                if gen != self.store_gen {
                    return; // результат устаревшего запроса (фильтры уже поменялись)
                }
                self.store_loading = false;
                match res {
                    Ok(p) => {
                        self.store_error = None;
                        self.store_searched = true;
                        self.store_total = p.total;
                        if append {
                            self.store_results.extend(p.items);
                        } else {
                            self.store_results = p.items;
                        }
                    }
                    Err(e) => {
                        self.store_searched = false;
                        self.status = tf!("Поиск: {}", e);
                        self.store_error = Some(e);
                    }
                }
            }
            Msg::StoreInstalled(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.store_installed_for = None;
                self.status = match r {
                    Ok(res) => {
                        let mut s = tf!("Установлено: {}", res.installed.join(", "));
                        if !res.manual.is_empty() {
                            s.push_str(&tf!(" · скачайте вручную: {}", res.manual.join(" ")));
                        }
                        s
                    }
                    Err(e) => tf!("Ошибка установки: {}", e),
                };
                self.mods_for = None;
            }
            Msg::ServerStarted { id, sync, ctl } => {
                self.busy = self.busy.saturating_sub(1);
                self.stop_server_announce();
                self.share.set(ferrum_core::net::share::Owner::Server, None);
                self.server_running = Some(id);
                self.server_ctl = Some(ctl);
                self.server_stopping = false;
                self.server_log.clear();
                if let Some(s) = &sync {
                    Self::push_log(
                        &mut self.server_log,
                        tf!("[Ferrum] Моды синхронизированы: +{} на сервер, клиентских пропущено {}, не определено {}", s.copied.len(), s.client_only.len(), s.unknown.len()),
                    );
                }
                self.last_sync = sync;
            }
            Msg::ServerStartFailed(e) => {
                self.busy = self.busy.saturating_sub(1);
                self.status = tf!("Сервер не запустился: {}", e);
            }
            Msg::ServerLine(l) => {
                if let Some(p) = lan::parse_server_port(&l) {
                    self.server_port = Some(p);
                }
                if lan::is_server_ready(&l) {
                    self.start_server_announce();
                    self.share_server();
                }
                Self::push_log(&mut self.server_log, l);
            }
            Msg::ServerExited { id, code } => {
                self.stop_server_announce();
                self.share.set(ferrum_core::net::share::Owner::Server, None);
                self.server_running = None;
                self.server_ctl = None;
                let asked = self.server_stopping;
                self.server_stopping = false;
                self.status = tf!("Сервер остановлен (код {})", code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()));
                if !asked && code != Some(0) {
                    self.schedule_server_restart(&id);
                    if let Some(entry) = self.servers.iter().find(|s| s.id == id).cloned() {
                        let (core, n) = (self.core.clone(), self.notifier());
                        let console = self.server_log.iter().cloned().collect::<Vec<_>>().join("\n");
                        self.rt.spawn_blocking(move || {
                            let plan = core.analyze_server_crash(&entry, code, &console);
                            n.send(Msg::Plan { target: Target::Server(entry.id.clone()), plan });
                        });
                    }
                }
            }
            Msg::SyncDone(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.store_installed_for = None;
                match r {
                    Ok(s) => {
                        self.status = tf!("Моды синхронизированы: скопировано {}, клиентских пропущено {}, удалено лишних {}", s.copied.len(), s.client_only.len(), s.removed.len());
                        self.last_sync = Some(s);
                    }
                    Err(e) => self.status = tf!("Синхронизация: {}", e),
                }
            }
            Msg::Update(u) => self.update = u,
            Msg::UpdateCheckResult(result) => {
                self.update_checking = false;
                self.update_checked = true;
                match result {
                    Ok(update) => {
                        self.update = update;
                        self.update_error = None;
                    }
                    Err(error) => {
                        self.update = None;
                        self.update_error = Some(error);
                    }
                }
            }
            Msg::InstalledIndex { target, entries } => {
                if self.store_target == target {
                    self.store_installed = entries;
                }
            }
            Msg::StoreIcon { url, img } => {
                if img.is_none() {
                    // значок не загрузился: до 2 повторных запросов позже (кадр перерисуется и запросит снова)
                    let n = self.store_icon_fails.entry(url.clone()).or_insert(0);
                    *n += 1;
                    if *n <= 2 {
                        self.store_icons.remove(&url);
                        self.ctx.request_repaint_after(std::time::Duration::from_secs(5));
                        return;
                    }
                }
                let tex = img.map(|(size, px)| self.ctx.load_texture(format!("store-{url}"), egui::ColorImage::from_rgba_unmultiplied(size, &px), Default::default()));
                self.store_icons.insert(url, tex);
            }
            Msg::DescImage { key, img } => {
                if img.is_none() {
                    self.desc_failed.insert(key.clone());
                }
                let tex = img.map(|(size, px)| self.ctx.load_texture(format!("img-{key}"), egui::ColorImage::from_rgba_unmultiplied(size, &px), Default::default()));
                self.desc_images.insert(key.clone(), tex);
                // кэш ограничен: самые старые картинки выгружаются (при необходимости загрузятся снова)
                self.desc_order.push_back(key);
                while self.desc_order.len() > 160 {
                    if let Some(old) = self.desc_order.pop_front() {
                        self.desc_images.remove(&old);
                    }
                }
            }
            Msg::KeyChecked(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.key_status = Some(r);
            }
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
                        self.status = tr("Доступ открыт — передайте другу код");
                    }
                    Err(e) => self.status = tf!("Не удалось открыть доступ: {}", e),
                }
            }
            Msg::JoinStarted(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok((j, stop)) => {
                        self.status = tf!("Подключено. В игре: localhost:{}", j.local_addr.port());
                        self.net_join = Some(j);
                        self.net_announce_stop = Some(stop);
                    }
                    Err(e) => self.status = tf!("Не удалось подключиться: {}", e),
                }
            }
            Msg::JoinFailed(e) => {
                self.busy = self.busy.saturating_sub(1);
                self.status = tf!("Ошибка: {}", e);
                self.join_error = Some(e);
                // сборка могла успеть создаться, а моды в ней — обновиться
                self.refresh_lists();
                self.mods_for = None;
            }
            Msg::ServerShared { id, world } => {
                if self.server_running.as_deref() == Some(id.as_str()) {
                    self.share.set(ferrum_core::net::share::Owner::Server, Some(*world));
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
                            Some(Loader::Quilt) => ServerCore::Quilt,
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
                        self.status = tf!("Не удалось разобрать сборку: {}", e);
                    }
                }
            }
            Msg::ServerPackImported(r) => {
                self.busy = self.busy.saturating_sub(1);
                self.srv_content_for = None;
                self.store_installed_for = None;
                match r {
                    Ok(rep) => {
                        self.status = tf!("Сервер «{}» создан — примите EULA и нажмите «Запустить»", rep.entry.name);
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
                                Self::push_log(&mut self.server_log, tf!("[Ferrum] ВНИМАНИЕ: {}", w));
                            }
                        }
                    }
                    Err(e) => {
                        self.status = tf!("Ошибка установки сервера: {}", e);
                        self.refresh_lists();
                    }
                }
            }
            Msg::PackImported(r) => {
                self.busy = self.busy.saturating_sub(1);
                match r {
                    Ok(rep) => {
                        self.status = tf!("Сборка «{}» импортирована", rep.instance.name);
                        self.sel_inst = Some(rep.instance.id.clone());
                        self.pack_report = Some(rep);
                        self.pack_path.clear();
                    }
                    Err(e) => self.status = tf!("Ошибка импорта: {}", e),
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

    /// Автоперезапуск после падения: не чаще `AUTO_RESTART_MAX` раз за окно времени.
    fn schedule_server_restart(&mut self, id: &str) {
        if !self.core.config.server_autorestart {
            return;
        }
        let now = std::time::Instant::now();
        self.server_restarts.retain(|(_, t)| now.duration_since(*t).as_secs() < ferrum_core::server::AUTO_RESTART_WINDOW_SECS);
        let ago: Vec<u64> = self.server_restarts.iter().filter(|(i, _)| i == id).map(|(_, t)| now.duration_since(*t).as_secs()).collect();
        if !ferrum_core::server::may_auto_restart(&ago) {
            self.status = tf!("Автоперезапуск остановлен: сервер падает слишком часто ({} раза за {} мин)", ferrum_core::server::AUTO_RESTART_MAX, ferrum_core::server::AUTO_RESTART_WINDOW_SECS / 60);
            return;
        }
        let delay = std::time::Duration::from_secs(ferrum_core::server::AUTO_RESTART_DELAY_SECS);
        self.server_restart_at = Some((id.to_string(), now + delay));
        self.status = tf!("Сервер упал — перезапуск через {} с (попытка {} из {})", ferrum_core::server::AUTO_RESTART_DELAY_SECS, ago.len() + 1, ferrum_core::server::AUTO_RESTART_MAX);
        self.ctx.request_repaint_after(delay);
    }

    /// Запускает отложенный перезапуск, когда подошло время и сервер не запущен.
    fn tick_server_restart(&mut self) {
        let Some((id, at)) = self.server_restart_at.clone() else { return };
        if std::time::Instant::now() < at {
            self.ctx.request_repaint_after(at.saturating_duration_since(std::time::Instant::now()));
            return;
        }
        self.server_restart_at = None;
        if self.server_running.is_some() || self.busy != 0 {
            return;
        }
        if let Some(entry) = self.servers.iter().find(|s| s.id == id).cloned() {
            self.server_restarts.push((id, std::time::Instant::now()));
            self.start_server_entry(entry);
        }
    }

    pub fn drain_messages(&mut self) {
        self.tick_server_restart();
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
    }

    pub fn apply_update(&mut self) {
        let Some(info) = self.update.clone() else { return };
        self.begin(tr("Обновление лаунчера"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            match updater::download_and_apply(&core.http, &info, &p).await {
                Ok(()) => {
                    let _ = updater::restart_self();
                    std::process::exit(0);
                }
                Err(e) => n.send(Msg::TaskFinished(Err(tf!("обновление не удалось: {}", format!("{:#}", e))))),
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_messages();
        // Присутствие друзей не зависит от того, открыта ли сейчас вкладка «Друзья».
        self.start_presence();
        if !self.packs_boot {
            self.packs_boot = true;
            let core = self.core.clone();
            self.rt.spawn(async move { ferrum_core::crash::online::refresh(&core.paths, &core.http, &core.config.github_repo).await });
            if ferrum_core::packs::configured() && !self.packs_loaded && !self.packs_loading {
                self.load_packs();
            }
        }
        let holiday = crate::holiday::active();
        if !holiday && self.tab == Tab::Holiday {
            self.tab = Tab::Play;
        }
        let rect = ui.max_rect();
        let painter = ui.ctx().layer_painter(egui::LayerId::background());
        let custom_background = self.background_texture.is_some()
            || !self.core.config.background_color.trim().is_empty();
        if let Some(texture) = &self.background_texture {
            let size = texture.size_vec2();
            let target_aspect = rect.width() / rect.height().max(1.0);
            let source_aspect = size.x / size.y.max(1.0);
            let uv = if source_aspect > target_aspect {
                let w = target_aspect / source_aspect;
                egui::Rect::from_min_max(egui::pos2((1.0 - w) * 0.5, 0.0), egui::pos2((1.0 + w) * 0.5, 1.0))
            } else {
                let h = source_aspect / target_aspect.max(0.01);
                egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - h) * 0.5), egui::pos2(1.0, (1.0 + h) * 0.5))
            };
            painter.image(texture.id(), rect, uv, egui::Color32::WHITE);
        } else if let Some(color) = crate::theme::parse_color(&self.core.config.background_color) {
            painter.rect_filled(rect, 0.0, color);
        }
        // Полупрозрачную вуаль кладём только на фотографии: однотонный цвет
        // должен оставаться ровно таким, каким его выбрал пользователь.
        if self.background_texture.is_some() {
            let veil = if self.core.config.theme_mode == "light" {
                egui::Color32::from_white_alpha(145)
            } else {
                egui::Color32::from_black_alpha(105)
            };
            painter.rect_filled(rect, 0.0, veil);
        }

        let mut nav = egui::Panel::left("nav").exact_size(176.0);
        let mut status = egui::Panel::bottom("status");
        let mut central = egui::CentralPanel::default();
        if custom_background {
            nav = nav.frame(egui::Frame::NONE);
            status = status.frame(egui::Frame::NONE);
            central = central.frame(egui::Frame::NONE);
        }
        nav.show(ui, |ui| self.ui_nav(ui));
        status.show(ui, |ui| self.ui_status(ui));
        central.show(ui, |ui| {
            self.ui_update_banner(ui);
            let (eyebrow, title, subtitle) = match self.tab {
                Tab::Play => (tr("РАБОЧЕЕ ПРОСТРАНСТВО"), tr("Играть"), tr("Ваши сборки, моды и игровые настройки в одном месте")),
                Tab::Store => (tr("КАТАЛОГ КОНТЕНТА"), tr("Магазин"), tr("Моды, карты, ресурспаки и дополнения для Minecraft")),
                Tab::Server => (tr("СВОЯ ИГРОВАЯ СРЕДА"), tr("Серверы"), tr("Создавайте, запускайте и обслуживайте свои серверы")),
                Tab::Friends => (tr("СОВМЕСТНАЯ ИГРА"), tr("Друзья"), tr("Статус друзей и подключение к общим мирам")),
                Tab::Packs => (tr("БИБЛИОТЕКА КОМАНДЫ"), tr("Сборки авторов"), tr("Установка и обновление общих сборок Ferrum")),
                Tab::Settings => (tr("ПЕРСОНАЛИЗАЦИЯ"), tr("Настройки"), tr("Внешний вид, загрузки, игра и подключённые сервисы")),
                Tab::Holiday => (tr("ПРАЗДНИК"), tr("С Новым годом!"), tr("")),
            };
            crate::ui_components::page_header(ui, &eyebrow, &title, &subtitle);
            match self.tab {
                Tab::Play => self.ui_play(ui),
                Tab::Store => self.ui_store(ui),
                Tab::Server => self.ui_server(ui),
                Tab::Friends => {
                    egui::ScrollArea::vertical().id_salt("friends_scroll").auto_shrink([false, false]).show(ui, |ui| self.ui_friends(ui));
                }
                Tab::Packs => self.ui_packs(ui),
                Tab::Holiday => crate::holiday::scene(ui),
                Tab::Settings => {
                    egui::ScrollArea::vertical().id_salt("settings_scroll").auto_shrink([false, false]).show(ui, |ui| self.ui_settings(ui));
                }
            }
        });
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);
        self.ui_doctor(&ctx);
        self.ui_custom_dialog(&ctx);
        self.ui_pack_report(&ctx);
        self.ui_bisect(&ctx);
        self.ui_release_notes(&ctx);
        crate::recap::show(&ctx, &self.core.paths, self.game_running.is_some());
        if holiday {
            crate::holiday::snow(&ctx, rect, !ctx.global_style().visuals.dark_mode);
        }
    }
}

impl App {
    fn ui_nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("F").size(30.0).strong().color(crate::theme::accent()));
            ui.vertical(|ui| {
                ui.label(egui::RichText::new("FERRUM").size(17.0).strong());
            });
        });
        ui.small(egui::RichText::new(format!("v{}", updater::current_version())).color(ui.visuals().weak_text_color()));
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(6.0);

        let mut items = vec![
            (Tab::Play, "01", tr("Играть")),
            (Tab::Store, "02", tr("Магазин")),
            (Tab::Server, "03", tr("Сервер")),
            (Tab::Friends, "04", tr("Друзья")),
            (Tab::Packs, "05", tr("Сборки авторов")),
            (Tab::Settings, "06", tr("Настройки")),
        ];
        if crate::holiday::active() {
            items.push((Tab::Holiday, "07", tr("Новый год")));
        }
        for (t, mark, label) in items {
            let selected = self.tab == t;
            let response = ui.add_sized(
                [ui.available_width(), 38.0],
                egui::Button::selectable(
                    selected,
                    egui::RichText::new(format!("{mark}   {label}"))
                        .strong()
                        .color(if selected { crate::theme::accent() } else { ui.visuals().text_color() }),
                ),
            );
            if response.clicked() {
                self.tab = t;
            }
        }

        if let Some(year) = crate::recap::year() {
            if ui.button(tf!("Итоги {} года", year)).clicked() {
                crate::recap::open(ui.ctx(), &self.core.paths, year);
            }
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.separator();
            if crate::holiday::active() {
                crate::holiday::nav_tree(ui);
            }
        });
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        if self.busy == 0 {
            ui.add(egui::Label::new(self.status.as_str()).truncate());
            return;
        }
        let s = self.progress.snapshot();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new(&s.label).strong());
        });
        let mut bar = egui::ProgressBar::new(s.fraction).desired_width(ui.available_width()).animate(s.indeterminate);
        if !s.indeterminate {
            bar = bar.show_percentage();
        }
        ui.add(bar);
        let mut parts: Vec<String> = Vec::new();
        if s.files_total > 0 {
            parts.push(tf!("файлов {} из {}", s.files_done, s.files_total));
        }
        if s.bytes_total > 0 {
            parts.push(tf!("{} из {}", fmt_bytes(s.bytes_done), fmt_bytes(s.bytes_total)));
        }
        if s.speed_bps > 0.0 {
            parts.push(tf!("{}/с", fmt_bytes(s.speed_bps as u64)));
        }
        if s.indeterminate {
            parts.push(tr("идёт подготовка…").into());
        }
        if !parts.is_empty() {
            ui.small(parts.join(" · "));
        }
        ui.add_space(4.0);
        ui.ctx().request_repaint_after(Duration::from_millis(150));
    }


    fn ui_release_notes(&mut self, ctx: &egui::Context) {
        if !self.release_notes_open {
            return;
        }

        let version = updater::current_version().to_string();
        let mut open = self.release_notes_open;
        let mut acknowledged = false;
        egui::Window::new(tf!("Что нового в Ferrum · {}", version))
            .id(egui::Id::new("ferrum_release_notes"))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .collapsible(false)
            .resizable(true)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(520.0);
                ui.set_max_width(660.0);
                ui.add_space(2.0);
                ui.heading(tr("Надёжнее установка, удобнее повседневная работа"));
                ui.label(tr("Что действительно изменилось в Ferrum 0.2.18."));
                ui.add_space(8.0);

                egui::ScrollArea::vertical().max_height(470.0).show(ui, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.heading(egui::RichText::new(tr("Добавлено")).color(crate::theme::OK));
                        ui.label(egui::RichText::new(tr("Поддержка NeoForge для Minecraft 1.20.1")).strong());
                        ui.label(tr("Добавлен отдельный адрес Maven для этой старой ветки NeoForge. Версии 1.20.1 больше не ищутся в современном каталоге, где их нет."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Проверка установщиков перед запуском")).strong());
                        ui.label(tr("Для Forge и NeoForge загружается контрольная сумма SHA-1, когда она опубликована. Сам JAR дополнительно проверяется как архив с файлами установочного профиля. Повреждённый кэш удаляется и скачивается заново."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Проверка профилей Fabric и Quilt")).strong());
                        ui.label(tr("Лаунчер проверяет JSON, версию Minecraft и наличие библиотеки самого загрузчика. Неполный или чужой профиль больше не принимается за успешную установку."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Ясные ошибки для неизвестных загрузчиков сборок")).strong());
                        ui.label(tr("Сборка с неподдерживаемой платформой или конфликтующими загрузчиками теперь останавливается с объяснением, а не импортируется как обычный Minecraft."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Проверка версии загрузчика из сборки")).strong());
                        ui.label(tr("Modrinth, CurseForge и импорт своих сборок сверяют выбранную версию с официальным списком для конкретной версии Minecraft. Старые Forge-версии с дополнительным суффиксом Minecraft приводятся к точному Maven-артефакту. При недоступном списке или отсутствующей версии импорт сообщает об ошибке, а не подставляет случайную."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Надёжное распознавание форматов архивов")).strong());
                        ui.label(tr("Распознанный mrpack или CurseForge-архив с ошибкой загрузчика больше не переключается молча в режим произвольного ZIP."));
                    });
                    ui.add_space(7.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.heading(egui::RichText::new(tr("Изменено")).color(crate::theme::accent()));
                        ui.label(egui::RichText::new(tr("Выбор новых и старых версий")).strong());
                        ui.label(tr("Версии Forge и NeoForge сортируются по числовым компонентам, а не по порядку строк в Maven. Учтена новая схема NeoForge 26.x и старые обозначения 1.20–1.21. Для Fabric и Quilt сохраняется порядок официальных API."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Установка Forge и NeoForge на компьютере и сервере")).strong());
                        ui.label(tr("Клиентская и серверная установка используют один проверенный загрузчик JAR. Завершение установки подтверждается созданным профилем, библиотекой загрузчика или файлами запуска сервера. Выбранная версия дополнительно сверяется со списком, совместимым с этой версией Minecraft."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Серверные установщики Fabric и Quilt")).strong());
                        ui.label(tr("Проверяется целостность JAR-архивов до передачи их Java. Установка Quilt считается завершённой только после появления корректного server-launch JAR."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Распознавание старых и новых серверных профилей")).strong());
                        ui.label(tr("Определение серверных сборок учитывает NeoForge 1.20.1 с его старым Maven-именем и новую четырёхчастную нумерацию NeoForge 26.x."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Скорость загрузки файлов")).strong());
                        ui.label(tr("Мониторинг падения скорости применяется к модам, библиотекам Minecraft, файлам серверов и авторским сборкам. При наличии запасных адресов лаунчер переключается на другой источник; загрузки с одним источником тоже контролируются."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Обновление модов и сборок")).strong());
                        ui.label(tr("Новые файлы сначала скачиваются и проверяются. Старые остаются на месте до успешного завершения замены; публикация новой сборки не скрывает предыдущую версию раньше времени."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Оформление и настройки")).strong());
                        ui.label(tr("Все основные вкладки приведены к единому нативному интерфейсу без WebView. В настройках можно выбрать изображение или однотонный цвет фона."));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(tr("Обновления и сеть друзей")).strong());
                        ui.label(tr("Добавлен запасной способ проверки обновлений при сбое GitHub API. Ошибка подключения к сети друзей отображается в интерфейсе, подключение можно повторить."));
                    });
                    ui.add_space(7.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.heading(egui::RichText::new(tr("Убрано")).color(crate::theme::BAD));
                        ui.label(tr("Принятие повреждённого файла или JSON-профиля только потому, что он существует на диске."));
                        ui.label(tr("Выбор последней версии Forge/NeoForge простым переворотом списка Maven без сравнения номеров."));
                        ui.label(tr("Молчаливый переход на Vanilla при обнаружении неизвестного загрузчика в сборке."));
                        ui.label(tr("Преждевременное удаление старых файлов при неудачной загрузке или обновлении."));
                    });
                    ui.add_space(7.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.heading(egui::RichText::new(tr("Что пока не поддерживается")).color(ui.visuals().weak_text_color()));
                        ui.label(tr("В клиентских сборках доступны Vanilla, Fabric, Quilt, Forge и NeoForge. OptiFine, LiteLoader, Rift и другие отдельные загрузчики не реализованы. Если архив требует такую платформу, Ferrum теперь сообщает об этом вместо неверной установки."));
                        ui.add_space(6.0);
                        ui.label(tr("Некоторые очень старые установщики Forge могут быть неисправны на стороне самого проекта. Ferrum проверяет результат и не сообщает об успешной установке, пока не появились корректный профиль и JAR загрузчика."));
                    });
                });
                ui.add_space(9.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tf!("Версия {}", version)).weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(tr("Понятно")).clicked() {
                            acknowledged = true;
                        }
                    });
                });
            });

        self.release_notes_open = open && !acknowledged;
        if acknowledged {
            self.core.config.last_seen_release_notes = version.clone();
            self.cfg_draft.last_seen_release_notes = version;
            if let Err(error) = self.core.config.save(&self.core.paths) {
                self.status = tf!("Не удалось сохранить: {}", format!("{error:#}"));
            }
            self.release_notes_open = false;
        }
    }

    fn ui_update_banner(&mut self, ui: &mut egui::Ui) {
        if let Some(u) = self.update.clone() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(crate::theme::accent(), tf!("Доступна версия {}", u.tag));
                    if ui.add_enabled(self.busy == 0, egui::Button::new(tr("Обновить и перезапустить"))).clicked() {
                        self.apply_update();
                    }
                    if ui.button(tr("Позже")).clicked() {
                        self.update = None;
                    }
                });
            });
            return;
        }

        ui.horizontal_wrapped(|ui| {
            if self.update_checking {
                ui.spinner();
                ui.weak(tr("Проверяю обновления лаунчера…"));
            } else if let Some(error) = self.update_error.clone() {
                ui.colored_label(crate::theme::BAD, tf!("Не удалось проверить обновления: {}", error));
            } else if self.update_checked {
                ui.weak(tr("Обновлений лаунчера не найдено"));
            }
            if ui.add_enabled(!self.update_checking, egui::Button::new(tr("Проверить обновления"))).clicked() {
                self.check_update(true);
            }
        });
    }
}
