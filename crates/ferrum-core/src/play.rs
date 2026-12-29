//! Склейка модулей для интерфейса: создать сборку, играть, поставить/запустить сервер,
//! разобрать краш и применить исправления.
use crate::config::Config;
use crate::crash::{self, Action, ApplyReport, CrashContext, GameSide, RepairPlan, RepairSettings};
use crate::http;
use crate::i18n::tr;
use crate::tf;
use crate::instance::{self, Instance};
use crate::java;
use crate::loaders::{self, Loader};
use crate::mojang::install::{self, ResolvedVersion};
use crate::mojang::launch::{self, Account, GameProcess, LaunchCommand, LaunchOptions};
use crate::mojang::manifest::{self, VersionEntry, VersionManifest};
use crate::mods::scan;
use crate::paths::Paths;
use crate::progress::SharedProgress;
use crate::server::{self, runner::ServerHandle, ServerEntry};
use crate::store::{InstallCtx, ProjectKind, Store};
use anyhow::{anyhow, bail, Result};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Core {
    pub paths: Paths,
    pub http: reqwest::Client,
    pub config: Config,
}

/// Сколько памяти разумно выделять игре: физическая минус запас для системы.
pub fn max_memory_mb() -> u32 {
    let total_mb = sysinfo::System::new()
        .map(|mut s| {
            s.refresh_memory();
            s.total_memory() / (1024 * 1024)
        })
        .unwrap_or(8192);
    (total_mb.saturating_sub(2048) as u32).clamp(2048, 32768)
}

/// Подбор оперативной памяти для сборки: чем больше включённых модов, тем больше; не выше `max_mb`.
pub fn recommend_memory_mb(enabled_mods: usize, loader: crate::loaders::Loader, max_mb: u32) -> u32 {
    let want: u32 = match enabled_mods {
        0 if loader == crate::loaders::Loader::Vanilla => 2048,
        0 => 3072,
        1..=40 => 4096,
        41..=120 => 6144,
        121..=250 => 8192,
        _ => 10240,
    };
    (want.min(max_mb) / 512 * 512).max(2048)
}

impl Core {
    pub fn new(paths: Paths, config: Config) -> Result<Core> {
        paths.ensure_dirs()?;
        http::set_mirror_mode(&config.mirror_mode);
        let client = http::build_client_with(&config.proxy_url).or_else(|_| http::build_client())?;
        Ok(Core { paths, http: client, config })
    }

    pub fn store(&self) -> Store {
        Store::new(self.http.clone(), &self.config.curseforge_key())
    }

    /// Версии Minecraft для выбора (снапшоты — по настройке). Без сети берётся кэш.
    pub async fn mc_versions(&self) -> Result<Vec<VersionEntry>> {
        let m = manifest::load_manifest(&self.paths, &self.http).await?;
        Ok(m.versions.into_iter().filter(|v| self.config.show_snapshots || v.kind == "release").collect())
    }

    /// Цепочка JSON версии (с родителями) полностью на диске?
    fn chain_present(&self, id: &str) -> bool {
        let mut cur = id.to_string();
        for _ in 0..7 {
            match install::read_version_json(&self.paths, &cur) {
                Ok(j) => match j.inherits_from {
                    Some(p) => cur = p,
                    None => return true,
                },
                Err(_) => return false,
            }
        }
        false
    }

    /// Манифест Mojang скачиваем, только если чего-то нет на диске — так офлайн-запуск не ждёт сеть.
    async fn manifest_for(&self, id: &str) -> Option<VersionManifest> {
        if self.chain_present(id) {
            return None;
        }
        manifest::load_manifest(&self.paths, &self.http).await.ok()
    }

    pub(crate) fn required_java_local(&self, id: &str) -> Option<u32> {
        let mut cur = id.to_string();
        for _ in 0..7 {
            let j = install::read_version_json(&self.paths, &cur).ok()?;
            if let Some(jv) = &j.java_version {
                return Some(jv.major_version);
            }
            match j.inherits_from {
                Some(p) => cur = p,
                None => return Some(8),
            }
        }
        None
    }

    fn java_override(&self, own: Option<&str>) -> String {
        own.filter(|s| !s.trim().is_empty()).map(|s| s.to_string()).unwrap_or_else(|| self.config.java_path.clone())
    }

    pub async fn java_for(&self, own: Option<&str>, required: u32, p: &SharedProgress) -> Result<PathBuf> {
        java::ensure_java(&self.paths, &self.http, &self.java_override(own), required, p).await
    }

    async fn installer_java(&self, loader: Loader, mc: &str, manifest: Option<&VersionManifest>, p: &SharedProgress) -> Result<PathBuf> {
        if !matches!(loader, Loader::Forge | Loader::NeoForge) {
            return Ok(PathBuf::new()); // Fabric/Quilt ставятся без Java
        }
        let req = server::install::required_java(&self.paths, &self.http, manifest, mc).await?;
        self.java_for(None, req, p).await
    }

    /// Создаёт сборку: ставит загрузчик, скачивает игру (версия загрузчика None — последняя).
    pub async fn create_instance(
        &self,
        name: &str,
        mc: &str,
        loader: Loader,
        loader_version: Option<String>,
        p: &SharedProgress,
    ) -> Result<Instance> {
        self.create_instance_marked(name, mc, loader, loader_version, None, p).await
    }

    /// То же; `join_host` помечает сборку для игры с другом сразу, чтобы оборванная загрузка не плодила дубли.
    pub(crate) async fn create_instance_marked(
        &self,
        name: &str,
        mc: &str,
        loader: Loader,
        loader_version: Option<String>,
        join_host: Option<String>,
        p: &SharedProgress,
    ) -> Result<Instance> {
        p.reset(&tr("Создание сборки"));
        let manifest = manifest::load_manifest(&self.paths, &self.http).await.ok();
        let (lv, version_id) = if loader == Loader::Vanilla {
            (None, mc.to_string())
        } else {
            let lv = match loader_version {
                Some(v) => v,
                None => loaders::list_loader_versions(&self.http, loader, mc)
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("{}", tf!("для {} нет версий под Minecraft {}", loader.label(), mc)))?,
            };
            let java = self.installer_java(loader, mc, manifest.as_ref(), p).await?;
            let id = loaders::install_loader(&self.paths, &self.http, manifest.as_ref(), &java, loader, mc, &lv, p, self.config.download_concurrency).await?;
            (Some(lv), id)
        };
        let mut inst = instance::create(&self.paths, name, mc, loader, lv, &version_id)?;
        if join_host.is_some() {
            inst.join_host = join_host;
            instance::save(&self.paths, &inst)?;
        }
        self.install_instance(&inst, p)
            .await
            .map_err(|e| anyhow!("{}", tf!("сборка «{}» создана, но файлы игры скачаны не полностью: {}", inst.name, format!("{e:#}"))))?;
        Ok(inst)
    }

    /// Меняет версию загрузчика у готовой сборки (мир, моды и настройки остаются). `to = None` — самая новая.
    /// Возвращает установленную версию.
    pub async fn change_loader_version(&self, inst: &mut Instance, to: Option<String>, p: &SharedProgress) -> Result<String> {
        if inst.loader == Loader::Vanilla {
            bail!("{}", tr("у чистой сборки нет загрузчика"));
        }
        let lv = match to {
            Some(v) => v,
            None => loaders::list_loader_versions(&self.http, inst.loader, &inst.mc_version)
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("{}", tf!("для {} нет версий под Minecraft {}", inst.loader.label(), inst.mc_version)))?,
        };
        if inst.loader_version.as_deref() == Some(lv.as_str()) {
            return Ok(lv);
        }
        p.reset(&tr("Установка загрузчика"));
        let manifest = manifest::load_manifest(&self.paths, &self.http).await.ok();
        let java = self.installer_java(inst.loader, &inst.mc_version, manifest.as_ref(), p).await?;
        let id = loaders::install_loader(&self.paths, &self.http, manifest.as_ref(), &java, inst.loader, &inst.mc_version, &lv, p, self.config.download_concurrency).await?;
        inst.loader_version = Some(lv.clone());
        inst.version_id = id;
        instance::save(&self.paths, inst)?;
        self.install_instance(inst, p).await?;
        Ok(lv)
    }

    /// Докачивает всё нужное сборке (идемпотентно; без сети работает, если всё уже на диске).
    pub async fn install_instance(&self, inst: &Instance, p: &SharedProgress) -> Result<ResolvedVersion> {
        let manifest = self.manifest_for(&inst.version_id).await;
        if inst.loader != Loader::Vanilla {
            let lv = inst.loader_version.clone().ok_or_else(|| anyhow!("{}", tr("у сборки не указана версия загрузчика")))?;
            // Проверяем содержимое профиля и библиотеку загрузчика, а не только наличие JSON-файла.
            let installed = loaders::find_existing(&self.paths, inst.loader, &inst.mc_version, &lv);
            if installed.as_deref() != Some(inst.version_id.as_str()) {
                let manifest = manifest::load_manifest(&self.paths, &self.http).await.ok();
                let java = self.installer_java(inst.loader, &inst.mc_version, manifest.as_ref(), p).await?;
                let repaired = loaders::install_loader(
                    &self.paths, &self.http, manifest.as_ref(), &java, inst.loader,
                    &inst.mc_version, &lv, p, self.config.download_concurrency
                ).await?;
                if repaired != inst.version_id {
                    bail!(
                        "{}",
                        tf!("загрузчик установился под профилем {}, а сборка ожидает {}; создайте сборку заново или смените версию загрузчика", repaired, inst.version_id)
                    );
                }
            }
        }
        let manifest = if manifest.is_some() { manifest } else { self.manifest_for(&inst.version_id).await };
        install::prepare(&self.paths, &self.http, manifest.as_ref(), &inst.version_id, self.config.download_concurrency, p).await
    }

    pub fn account(&self) -> Account {
        Account::offline(&self.config.username)
    }

    /// Профиль для запуска: Ely.by (токен проверяется и при необходимости обновляется) или офлайн-ник.
    /// Вторым значением — пояснение, если пришлось откатиться на офлайн.
    pub async fn launch_account(&self) -> (Account, Option<String>) {
        use crate::auth::{self, Validity};
        let Some(acc) = auth::load(&self.paths) else { return (self.account(), None) };
        match auth::validate(&self.http, &acc).await {
            Validity::Valid | Validity::Unknown => (Account::ely(&acc), None),
            Validity::Invalid => match auth::refresh(&self.http, &acc).await {
                Ok(n) => {
                    let _ = auth::save(&self.paths, &n);
                    (Account::ely(&n), None)
                }
                Err(e) => (
                    Account::offline(&acc.username),
                    Some(tf!("Сессия Ely.by не обновилась ({}) — запуск с офлайн-ником. Войдите заново в «Настройках».", e)),
                ),
            },
        }
    }

    /// Запускает игру. Строки лога приходят в `GameProcess::lines`.
    pub async fn launch(&self, inst: &Instance, account: &Account, p: &SharedProgress) -> Result<(GameProcess, LaunchCommand)> {
        self.launch_with(inst, account, None, p).await
    }

    /// То же, но игра сразу после запуска заходит на `server`.
    pub async fn launch_with(&self, inst: &Instance, account: &Account, server: Option<(&str, u16)>, p: &SharedProgress) -> Result<(GameProcess, LaunchCommand)> {
        let resolved = self.install_instance(inst, p).await?;
        let java = self.java_for(inst.java_path.as_deref(), resolved.required_java, p).await?;
        let game_dir = instance::game_dir(&self.paths, &inst.id);
        std::fs::create_dir_all(&game_dir)?;
        if self.config.share_options {
            // новая сборка получает ваши настройки графики, управления и языка
            crate::shared_options::apply(&self.paths, &game_dir, &inst.mc_version, false);
        }
        let mut jvm = inst.jvm_args.clone().unwrap_or_else(|| self.config.default_jvm_args.clone());
        if let Some(root) = &account.authlib_root {
            // Ely.by — скины и вход на серверах; иначе это заглушка входа для мира друга
            let ely = root == crate::auth::ELY_INJECTOR_ROOT;
            p.set_label(&if ely { tr("Подготовка входа Ely.by") } else { tr("Подготовка входа в мир друга") });
            match crate::auth::ensure_injector(&self.paths, &self.http).await {
                Ok(jar) => jvm = format!("{} {jvm}", crate::auth::agent_arg(&jar, root)),
                // без injector игра с Ely.by всё равно запустится, только без скинов
                Err(e) if ely => p.set_label(&tf!("Не удалось скачать authlib-injector ({}) — скины Ely.by не будут работать", format!("{e:#}"))),
                Err(e) => return Err(e.context(tr("Не удалось скачать authlib-injector — без него мир друга не пустит офлайн-игрока"))),
            }
        }
        let cmd = launch::build_command(&LaunchOptions {
            paths: &self.paths,
            resolved: &resolved,
            java: &java,
            game_dir: &game_dir,
            account,
            memory_mb: inst.memory_mb.unwrap_or(self.config.default_memory_mb),
            jvm_args: &jvm,
            resolution: inst.resolution,
            fullscreen: inst.fullscreen,
            server,
        })?;
        let proc = launch::spawn(&cmd)?;
        Ok((proc, cmd))
    }

    // ---------------- сервер ----------------

    /// «Создать сервер из этой сборки»: подбирает ядро и версию по сборке, ставит сервер,
    /// связывает со сборкой и сразу раскладывает подходящие серверу моды.
    pub async fn create_server_from_instance(&self, inst: &Instance, p: &SharedProgress) -> Result<crate::custom_pack::ServerImport> {
        let sc = server::server_core_for_loader(inst.loader)?;
        p.reset(&tr("Создание сервера из сборки"));
        let name = tf!("{} (сервер)", inst.name);
        let mut entry = server::create(&self.paths, &name, &inst.mc_version, sc, inst.loader_version.clone())?;
        entry.source_instance = Some(inst.id.clone());
        entry.memory_mb = inst.memory_mb.unwrap_or(self.config.default_memory_mb).clamp(1024, max_memory_mb().max(2048));
        server::save(&self.paths, &entry)?;
        self.install_server(&entry, p)
            .await
            .map_err(|e| anyhow!("{}", tf!("сервер «{}» создан, но ядро не установилось: {}", entry.name, format!("{e:#}"))))?;

        let mut notes = vec![tf!("Ядро {} · Minecraft {}", sc.info().name, inst.mc_version)];
        let mut warnings = Vec::new();
        let mut copied = 0;
        if sc.info().supports_mods {
            p.set_label(&tr("Выбираю моды для сервера…"));
            let report = server::sync_mods_from_instance(&self.paths, &entry, inst)?;
            copied = report.copied.len();
            notes.extend(server::describe_sync(&report));
            // конфиги сборки нужны серверу тем же модам (не перезаписываем существующее)
            let gd = instance::game_dir(&self.paths, &inst.id);
            let dd = server::data_dir(&self.paths, &entry.id);
            for d in ["config", "defaultconfigs", "kubejs", "scripts"] {
                if gd.join(d).is_dir() {
                    match copy_dir_missing(&gd.join(d), &dd.join(d)) {
                        Ok(n) if n > 0 => notes.push(tf!("Скопированы настройки модов ({}): {} файлов", d, n)),
                        Ok(_) => {}
                        Err(e) => warnings.push(format!("{d}: {e}")),
                    }
                }
            }
        } else {
            warnings.push(tr("У этой сборки нет загрузчика модов — создан чистый сервер"));
        }
        notes.push(tr("EULA нужно принять самому в карточке сервера"));
        Ok(crate::custom_pack::ServerImport { entry, copied, notes, warnings })
    }

    pub async fn install_server(&self, entry: &ServerEntry, p: &SharedProgress) -> Result<()> {
        p.reset(&tr("Установка сервера"));
        let manifest = manifest::load_manifest(&self.paths, &self.http).await.ok();
        let req = server::install::required_java(&self.paths, &self.http, manifest.as_ref(), &entry.mc_version).await?;
        let java = self.java_for(entry.java_path.as_deref(), req, p).await?;
        server::install::install_server(&self.paths, &self.http, manifest.as_ref(), &java, entry, self.config.download_concurrency, p).await
    }

    /// Запуск сервера: проверка EULA, авто-деление модов из связанной сборки, старт процесса.
    pub async fn start_server(&self, entry: &ServerEntry, p: &SharedProgress) -> Result<(ServerHandle, Option<crate::mods::sync::SyncReport>)> {
        let dir = server::data_dir(&self.paths, &entry.id);
        if !server::eula_accepted(&dir) {
            bail!("{}", tr("сначала примите лицензионное соглашение Minecraft (EULA)"));
        }
        let args = server::install::detect_launch(&dir)?;
        let mut report = None;
        if entry.core.info().supports_mods {
            if let Some(iid) = &entry.source_instance {
                if let Some(inst) = instance::list(&self.paths).into_iter().find(|i| &i.id == iid) {
                    report = Some(server::sync_mods_from_instance(&self.paths, entry, &inst)?);
                }
            }
        }
        let manifest = self.manifest_for(&entry.mc_version).await;
        let req = match self.required_java_local(&entry.mc_version) {
            Some(r) => r,
            None => server::install::required_java(&self.paths, &self.http, manifest.as_ref(), &entry.mc_version).await?,
        };
        let java = self.java_for(entry.java_path.as_deref(), req, p).await?;
        let jvm = entry.jvm_args.clone().unwrap_or_else(|| self.config.default_jvm_args.clone());
        let h = server::runner::start(&dir, &java, entry.memory_mb, &jvm, &args)?;
        Ok((h, report))
    }

    // ---------------- краш-доктор ----------------

    pub fn analyze_client_crash(&self, inst: &Instance, exit_code: Option<i32>, console: &str) -> RepairPlan {
        let game_dir = instance::game_dir(&self.paths, &inst.id);
        let ctx = CrashContext {
            side: GameSide::Client,
            mc_version: inst.mc_version.clone(),
            loader: inst.loader,
            java_major: None,
            required_java: self.required_java_local(&inst.version_id),
            memory_mb: inst.memory_mb.unwrap_or(self.config.default_memory_mb),
            max_memory_mb: max_memory_mb(),
            mods: scan::scan_dir(&game_dir.join("mods")),
        };
        let inputs = crash::collect_inputs(&game_dir, exit_code, console);
        let mut plan = crash::analyze(&ctx, &inputs);
        crash::online::apply(&mut plan, &crash::online::load(&self.paths), &inputs);
        plan
    }

    pub fn analyze_server_crash(&self, entry: &ServerEntry, exit_code: Option<i32>, console: &str) -> RepairPlan {
        let dir = server::data_dir(&self.paths, &entry.id);
        let ctx = CrashContext {
            side: GameSide::Server,
            mc_version: entry.mc_version.clone(),
            loader: entry.core.loader().unwrap_or(Loader::Vanilla),
            java_major: None,
            required_java: self.required_java_local(&entry.mc_version),
            memory_mb: entry.memory_mb,
            max_memory_mb: max_memory_mb(),
            mods: scan::scan_dir(&dir.join("mods")),
        };
        let inputs = crash::collect_inputs(&dir, exit_code, console);
        let mut plan = crash::analyze(&ctx, &inputs);
        crash::online::apply(&mut plan, &crash::online::load(&self.paths), &inputs);
        plan
    }

    async fn finish_repair(
        &self,
        report: &mut ApplyReport,
        loader: Loader,
        mc: &str,
        mods_dir: &Path,
        manifest_path: &Path,
        p: &SharedProgress,
    ) {
        let store = self.store();
        let ctx = InstallCtx { mc_version: mc, loader, mods_dir, manifest_path, plugin_core: None, kind: ProjectKind::Mod };
        for a in std::mem::take(&mut report.pending) {
            if let Action::InstallDependency { mod_id, .. } = &a {
                match store.install_by_mod_id(mod_id, &ctx, p).await {
                    Ok(r) => {
                        for n in &r.installed {
                            report.done.push(tf!("Установлен {}", n));
                        }
                        for m in &r.manual {
                            report.advice.push(tf!("Скачайте вручную: {}", m));
                        }
                        if r.installed.is_empty() && r.manual.is_empty() {
                            report.errors.push(tf!("{}: ничего не установлено", mod_id));
                        }
                    }
                    Err(e) => report.errors.push(format!("{mod_id}: {e:#}")),
                }
            }
        }
    }

    /// Применяет действия доктора к сборке и сохраняет изменённые настройки.
    pub async fn repair_instance(&self, inst: &mut Instance, actions: &[Action], p: &SharedProgress) -> Result<ApplyReport> {
        let gd = instance::game_dir(&self.paths, &inst.id);
        let mods = gd.join("mods");
        let mut s = RepairSettings {
            memory_mb: inst.memory_mb.unwrap_or(self.config.default_memory_mb),
            java_major: None,
            jvm_args: inst.jvm_args.clone().unwrap_or_else(|| self.config.default_jvm_args.clone()),
            overrides: inst.mod_overrides.clone(),
        };
        let mut report = crash::apply_local(actions, &mods, &gd.join("config"), &mut s);
        let mp = instance::mods_manifest_path(&self.paths, &inst.id);
        let updates: Vec<Option<String>> = report.pending.iter().filter_map(|a| if let Action::UpdateLoader { to } = a { Some(to.clone()) } else { None }).collect();
        report.pending.retain(|a| !matches!(a, Action::UpdateLoader { .. }));
        self.finish_repair(&mut report, inst.loader, &inst.mc_version, &mods, &mp, p).await;
        for to in updates {
            let before = inst.loader_version.clone();
            match self.change_loader_version(inst, to, p).await {
                Ok(v) if before.as_deref() == Some(v.as_str()) => report.advice.push(tf!("Загрузчик уже последней версии ({}): обновлять нечего — уберите или обновите мод из подсказки выше", v)),
                Ok(v) => report.done.push(tf!("Загрузчик обновлён до {}", v)),
                Err(e) => report.errors.push(tf!("Загрузчик: {}", format!("{e:#}"))),
            }
        }
        inst.memory_mb = Some(s.memory_mb);
        inst.jvm_args = Some(s.jvm_args);
        inst.mod_overrides = s.overrides;
        if let Some(m) = s.java_major {
            match self.java_for(None, m, p).await {
                Ok(path) => inst.java_path = Some(path.to_string_lossy().to_string()),
                Err(e) => report.errors.push(format!("Java {m}: {e:#}")),
            }
        }
        instance::save(&self.paths, inst)?;
        Ok(report)
    }

    pub async fn repair_server(&self, entry: &mut ServerEntry, actions: &[Action], p: &SharedProgress) -> Result<ApplyReport> {
        let dir = server::data_dir(&self.paths, &entry.id);
        let mods = dir.join("mods");
        let mut s = RepairSettings {
            memory_mb: entry.memory_mb,
            java_major: None,
            jvm_args: entry.jvm_args.clone().unwrap_or_else(|| self.config.default_jvm_args.clone()),
            overrides: entry.mod_overrides.clone(),
        };
        let mut report = crash::apply_local(actions, &mods, &dir.join("config"), &mut s);
        let mp = server::server_dir(&self.paths, &entry.id).join("ferrum-mods.json");
        let loader = entry.core.loader().unwrap_or(Loader::Vanilla);
        self.finish_repair(&mut report, loader, &entry.mc_version, &mods, &mp, p).await;
        entry.memory_mb = s.memory_mb;
        entry.jvm_args = Some(s.jvm_args);
        entry.mod_overrides = s.overrides;
        if let Some(m) = s.java_major {
            match self.java_for(None, m, p).await {
                Ok(path) => entry.java_path = Some(path.to_string_lossy().to_string()),
                Err(e) => report.errors.push(format!("Java {m}: {e:#}")),
            }
        }
        server::save(&self.paths, entry)?;
        Ok(report)
    }
}

/// Копирует папку, не трогая уже существующие файлы. Возвращает число скопированных.
fn copy_dir_missing(src: &Path, dst: &Path) -> Result<usize> {
    let mut n = 0;
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        let ft = e.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            n += copy_dir_missing(&p, &t)?;
        } else if !t.exists() {
            std::fs::copy(&p, &t)?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crash::Confidence;
    use crate::progress::Progress;

    fn core(tag: &str) -> (Core, PathBuf) {
        let root = std::env::temp_dir().join(format!("ferrum-test-play-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        (Core::new(Paths::at(&root), Config::default()).unwrap(), root)
    }

    #[test]
    fn recommended_memory_scales_with_mods() {
        use crate::loaders::Loader;
        assert_eq!(recommend_memory_mb(0, Loader::Vanilla, 16384), 2048);
        assert_eq!(recommend_memory_mb(30, Loader::Fabric, 16384), 4096);
        assert_eq!(recommend_memory_mb(100, Loader::Forge, 16384), 6144);
        assert_eq!(recommend_memory_mb(300, Loader::Forge, 16384), 10240);
        // на слабом ПК не выше лимита, но и не ниже 2 ГБ
        assert_eq!(recommend_memory_mb(300, Loader::Forge, 6144), 6144);
        assert_eq!(recommend_memory_mb(100, Loader::Forge, 1000), 2048);
    }

    #[test]
    fn memory_limit_is_sane() {
        let m = max_memory_mb();
        assert!((2048..=32768).contains(&m));
    }

    #[tokio::test]
    async fn crash_analysis_and_local_repair_end_to_end() {
        let (c, root) = core("crash");
        let mut inst = instance::create(&c.paths, "Test", "1.20.1", Loader::Fabric, None, "fabric-loader-0.15.11-1.20.1").unwrap();
        let gd = instance::game_dir(&c.paths, &inst.id);
        std::fs::create_dir_all(gd.join("logs")).unwrap();
        std::fs::write(gd.join("mods").join("broken.jar"), b"not a zip").unwrap();
        std::fs::write(
            gd.join("logs").join("latest.log"),
            "java.lang.OutOfMemoryError: Java heap space\nUnrecognized VM option 'UseConcMarkSweepGC'\n",
        )
        .unwrap();

        inst.memory_mb = Some(1024); // меньше любого лимита, чтобы тест не зависел от памяти машины
        let plan = c.analyze_client_crash(&inst, Some(1), "");
        assert!(plan.findings.iter().any(|f| f.id == "oom" && f.confidence == Confidence::High));
        let actions = plan.auto_actions();
        assert!(!actions.is_empty());

        inst.jvm_args = Some("-XX:+UseG1GC -XX:+UseConcMarkSweepGC".into());
        let p = Progress::new();
        let rep = c.repair_instance(&mut inst, &actions, &p).await.unwrap();
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert!(inst.memory_mb.unwrap() > 1024);
        assert_eq!(inst.jvm_args.as_deref(), Some("-XX:+UseG1GC"));
        let saved = instance::list(&c.paths).into_iter().next().unwrap();
        assert_eq!(saved.jvm_args.as_deref(), Some("-XX:+UseG1GC"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_missing_keeps_existing() {
        let d = std::env::temp_dir().join(format!("ferrum-test-cdm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, dst) = (d.join("s"), d.join("d"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.toml"), "new").unwrap();
        std::fs::write(src.join("sub/b.toml"), "b").unwrap();
        std::fs::write(dst.join("a.toml"), "old").unwrap();
        assert_eq!(copy_dir_missing(&src, &dst).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(dst.join("a.toml")).unwrap(), "old");
        assert!(dst.join("sub/b.toml").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn server_start_requires_eula_and_install() {
        let (c, root) = core("srv");
        let e = server::create(&c.paths, "S", "1.20.1", server::ServerCore::Vanilla, None).unwrap();
        let p = Progress::new();
        let err = c.start_server(&e, &p).await.err().unwrap().to_string();
        assert!(err.contains("EULA"));
        server::write_eula(&server::data_dir(&c.paths, &e.id), true).unwrap();
        let err = c.start_server(&e, &p).await.err().unwrap().to_string();
        assert!(err.contains("установку"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
