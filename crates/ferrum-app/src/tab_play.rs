use ferrum_core::tf;
use ferrum_core::store::ProjectKind;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::instance;
use ferrum_core::loaders::Loader;
use ferrum_core::mods::scan;
use ferrum_core::mods::Side;

enum ModAction {
    Toggle(String, bool),
    Override(String, Option<Side>),
    Update(String),
    Delete(String),
    AskDelete(String),
    CancelDelete,
}

impl App {
    pub fn ui_play(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("instances").exact_size(270.0).show(ui, |ui| self.instance_list(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("detail_scroll").auto_shrink([false, false]).show(ui, |ui| self.instance_detail(ui));
        });
    }

    fn instance_list(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr("Сборки"));
        egui::CollapsingHeader::new(tr("Новая сборка")).default_open(self.instances.is_empty()).show(ui, |ui| self.new_instance_form(ui));
        if ui.add(egui::Button::new(egui::RichText::new(tr("Загрузить свою сборку")).strong().color(theme::ACCENT))).clicked() {
            self.custom_open = true;
        }
        ui.small(tr("Архив или папка с сборкой — лаунчер сам всё разложит"));
        ui.separator();
        let items: Vec<(String, String, String)> = self
            .instances
            .iter()
            .map(|i| (i.id.clone(), i.name.clone(), format!("{} {}", i.loader.label(), i.mc_version)))
            .collect();
        egui::ScrollArea::vertical().id_salt("inst_scroll").show(ui, |ui| {
            for (id, name, sub) in items {
                let sel = self.sel_inst.as_deref() == Some(id.as_str());
                ui.horizontal(|ui| {
                    self.draw_avatar(ui, &id, &name, 36.0);
                    if ui.selectable_label(sel, format!("{name}\n{sub}")).clicked() {
                        self.sel_inst = Some(id.clone());
                        self.mods_for = None;
                        self.confirm_delete = false;
                    }
                });
            }
        });
    }

    fn new_instance_form(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text(tr("Название сборки")));
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Minecraft");
            egui::ComboBox::from_id_salt("new_mc").selected_text(self.new_mc.clone()).show_ui(ui, |ui| {
                for v in &self.mc_versions {
                    if ui.selectable_value(&mut self.new_mc, v.clone(), v).clicked() {
                        changed = true;
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label(tr("Загрузчик"));
            egui::ComboBox::from_id_salt("new_loader").selected_text(self.new_loader.label()).show_ui(ui, |ui| {
                for l in Loader::ALL {
                    if ui.selectable_value(&mut self.new_loader, l, l.label()).clicked() {
                        changed = true;
                    }
                }
            });
        });
        if changed {
            self.new_loader_ver = None;
            self.loader_versions.clear();
            self.fetch_loader_versions();
        }
        if self.new_loader != Loader::Vanilla {
            ui.horizontal(|ui| {
                ui.label(tr("Версия"));
                let text = self.new_loader_ver.clone().unwrap_or_else(|| tr("последняя").into());
                egui::ComboBox::from_id_salt("new_loader_ver").selected_text(text).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.new_loader_ver, None, tr("последняя"));
                    for v in &self.loader_versions {
                        ui.selectable_value(&mut self.new_loader_ver, Some(v.clone()), v);
                    }
                });
            });
        }
        let can = self.busy == 0 && !self.new_name.trim().is_empty() && !self.new_mc.is_empty();
        if ui.add_enabled(can, egui::Button::new(tr("Создать и установить"))).clicked() {
            self.create_instance();
        }
    }

    pub fn ui_pack_report(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.pack_report else { return };
        let summary = tf!("«{}»: файлов обработано {}, настроек скопировано {}.", r.instance.name, r.installed, r.overrides);
        let manual = r.manual.clone();
        let notes = r.notes.clone();
        let manual_files = r.manual_files.clone();
        let game_dir = ferrum_core::instance::game_dir(&self.core.paths, &r.instance.id);
        let mut adopt = false;
        let mut open = true;
        // раз в ~2 секунды сами проверяем «Загрузки»: скачанные вручную файлы подхватываются без нажатий
        if !manual_files.is_empty() {
            let now = ctx.input(|i| i.time);
            static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let last = f64::from_bits(LAST.load(std::sync::atomic::Ordering::Relaxed));
            if now - last > 2.0 {
                LAST.store(now.to_bits(), std::sync::atomic::Ordering::Relaxed);
                adopt = true;
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }
        let max_h = (ctx.content_rect().height() - 140.0).max(200.0);
        let names: Vec<String> = manual_files.iter().map(|(rel, _)| rel.rsplit('/').next().unwrap_or(rel).to_string()).collect();
        egui::Window::new(tr("Сборка импортирована")).open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(560.0).max_height(max_h + 60.0).show(ctx, |ui| {
            ui.label(summary);
            egui::ScrollArea::vertical().max_height(max_h).auto_shrink([true, true]).show(ui, |ui| {
                if !notes.is_empty() {
                    ui.separator();
                    ui.colored_label(theme::OK, tr("Что сделал лаунчер:"));
                    for n in &notes {
                        ui.label(format!("+ {n}"));
                    }
                }
                let other: Vec<&String> = manual.iter().filter(|m| !names.iter().any(|n| m.starts_with(n.as_str()))).collect();
                if !other.is_empty() {
                    ui.separator();
                    ui.colored_label(theme::WARN, tr("Обратите внимание:"));
                    for m in other {
                        ui.label(m.as_str());
                    }
                }
                if !manual_files.is_empty() {
                    ui.separator();
                    ui.colored_label(theme::WARN, tf!("Авторы запретили установку из лаунчеров: файлов {}", manual_files.len()));
                    ui.label(tr("Скачайте их по ссылкам в папку «Загрузки» — лаунчер сам заберёт их в сборку (проверка каждые 2 секунды)."));
                    for (rel, url) in &manual_files {
                        ui.hyperlink_to(rel.rsplit('/').next().unwrap_or(rel), url);
                    }
                }
            });
            if !manual_files.is_empty() {
                ui.separator();
                if ui.button(tr("Подобрать скачанные из «Загрузок»")).clicked() {
                    adopt = true;
                }
            }
        });
        if adopt {
            let (found, missing) = ferrum_core::modpack::adopt_manual_files(&game_dir, &manual_files);
            if !found.is_empty() {
                self.status = tf!("Из «Загрузок» добавлено файлов: {}, не найдено: {}", found.len(), missing.len());
            }
            if let Some(r) = &mut self.pack_report {
                r.manual_files.retain(|(rel, _)| missing.iter().any(|m| rel.ends_with(m.as_str())));
                r.manual.retain(|m| !found.iter().any(|f| m.starts_with(f.as_str())));
                if !found.is_empty() {
                    r.notes.push(tf!("Добавлено вручную скачанных файлов: {}", found.len()));
                }
            }
        }
        if !open {
            self.pack_report = None;
        }
    }

    /// Смена версии загрузчика у готовой сборки: моды, миры и настройки остаются.
    fn ui_change_loader(&mut self, ui: &mut egui::Ui, inst: &ferrum_core::instance::Instance) {
        let cur = inst.loader_version.clone().unwrap_or_default();
        let resp = egui::CollapsingHeader::new(tf!("Версия загрузчика: {} {}", inst.loader.label(), cur)).id_salt("chg_loader").show(ui, |ui| {
            let idle = self.busy == 0 && self.game_running.is_none();
            ui.small(tr("Моды, миры и настройки сохраняются. Если какой-то мод рассчитан на другую версию загрузчика, он может перестать работать — вернуться можно тем же способом."));
            let sel = self.chg_sel.clone().unwrap_or_else(|| cur.clone());
            egui::ComboBox::from_id_salt("chg_loader_ver").selected_text(sel.clone()).show_ui(ui, |ui| {
                for v in &self.chg_versions {
                    ui.selectable_value(&mut self.chg_sel, Some(v.clone()), v);
                }
            });
            if self.chg_versions.is_empty() {
                ui.weak(tr("Загрузка списка версий…"));
            }
            let latest = self.chg_versions.first().cloned();
            ui.horizontal_wrapped(|ui| {
                let target = self.chg_sel.clone().filter(|v| *v != cur);
                if ui.add_enabled(idle && target.is_some(), egui::Button::new(tr("Сменить на выбранную"))).clicked() {
                    self.start_change_loader(inst, target);
                }
                if ui.add_enabled(idle && latest.as_deref().map(|l| l != cur).unwrap_or(false), egui::Button::new(tr("Обновить до последней"))).clicked() {
                    self.start_change_loader(inst, None);
                }
                if latest.as_deref() == Some(cur.as_str()) {
                    ui.weak(tr("Установлена последняя версия"));
                }
            });
        });
        if resp.body_returned.is_some() && self.chg_for.as_deref() != Some(inst.id.as_str()) {
            self.chg_for = Some(inst.id.clone());
            self.chg_versions.clear();
            self.chg_sel = None;
            let (core, n, id, loader, mc) = (self.core.clone(), self.notifier(), inst.id.clone(), inst.loader, inst.mc_version.clone());
            self.rt.spawn(async move {
                let res = ferrum_core::loaders::list_loader_versions(&core.http, loader, &mc).await.map_err(|e| format!("{e:#}"));
                n.send(Msg::ChgLoaderVersions { id, res });
            });
        }
    }

    fn start_change_loader(&mut self, inst: &ferrum_core::instance::Instance, to: Option<String>) {
        self.begin(tr("Смена версии загрузчика"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        let mut inst = inst.clone();
        self.chg_for = None;
        self.rt.spawn(async move {
            let res = core.change_loader_version(&mut inst, to, &p).await.map(|_| inst).map_err(|e| format!("{e:#}"));
            n.send(Msg::InstanceCreated(res));
        });
    }

    /// Собирает отчёт для разработчика (файл в папке данных лаунчера) и открывает его папку.
    pub fn make_report(&mut self, inst: Option<ferrum_core::instance::Instance>) {
        self.begin(tr("Сбор отчёта"));
        let (core, n) = (self.core.clone(), self.notifier());
        let console = self.game_log.iter().cloned().collect::<Vec<_>>().join("\n");
        self.rt.spawn_blocking(move || match ferrum_core::report::build(&core, inst.as_ref(), &console) {
            Ok(path) => {
                if let Some(dir) = path.parent() {
                    open_path(dir);
                }
                n.send(Msg::TaskFinished(Ok(tf!("Отчёт сохранён: {}", path.display()))));
            }
            Err(e) => n.send(Msg::TaskFinished(Err(format!("{e:#}")))),
        });
    }

    fn create_instance(&mut self) {
        self.begin(tr("Создание сборки"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        let (name, mc, loader, lv) = (self.new_name.clone(), self.new_mc.clone(), self.new_loader, self.new_loader_ver.clone());
        self.rt.spawn(async move {
            let res = core.create_instance(&name, &mc, loader, lv, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::InstanceCreated(res));
        });
    }

    pub fn launch_selected(&mut self) {
        let Some(inst) = self.selected_instance().cloned() else { return };
        if self.game_running.is_some() {
            self.status = tr("Игра уже запущена");
            return;
        }
        self.begin(tr("Запуск игры"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            if core.config.auto_backup {
                p.set_label(&tr("Резервная копия миров"));
                let dest = ferrum_core::backup::backups_dir(&core.paths, &format!("inst-{}", inst.id));
                let sources = ferrum_core::backup::instance_sources(&core.paths, &inst.id);
                let keep = core.config.backup_keep.max(1) as usize;
                let _ = tokio::task::spawn_blocking(move || ferrum_core::backup::auto_backup(&dest, &sources, keep)).await;
            }
            let (account, notice) = core.launch_account().await;
            match core.launch(&inst, &account, &p).await {
                Ok((mut proc, cmd)) => {
                    // токен Ely.by скрывается в показываемой командной строке
                    n.send(Msg::GameStarted { id: inst.id.clone(), cmdline: cmd.display_redacted(&account.access_token) });
                    let warns = {
                        let (c, i) = (core.clone(), inst.clone());
                        tokio::task::spawn_blocking(move || c.preflight(&i)).await.unwrap_or_default()
                    };
                    for w in warns {
                        n.send(Msg::GameLine(format!("[Ferrum] ⚠ {w}")));
                    }
                    if let Some(nt) = notice {
                        n.send(Msg::GameLine(format!("[Ferrum] {nt}")));
                    }
                    let code;
                    let mut cleaner = ferrum_core::logclean::LogCleaner::default();
                    loop {
                        tokio::select! {
                            l = proc.lines.recv() => match l {
                                Some(l) => {
                                    if let Some(l) = cleaner.feed(&l) {
                                        n.send(Msg::GameLine(l));
                                    }
                                }
                                None => {
                                    code = proc.child.wait().await.ok().and_then(|s| s.code());
                                    break;
                                }
                            },
                            s = proc.child.wait() => {
                                code = s.ok().and_then(|s| s.code());
                                while let Ok(l) = proc.lines.try_recv() {
                                    if let Some(l) = cleaner.feed(&l) {
                                        n.send(Msg::GameLine(l));
                                    }
                                }
                                break;
                            }
                        }
                    }
                    n.send(Msg::GameExited { id: inst.id.clone(), code });
                }
                Err(e) => n.send(Msg::TaskFinished(Err(format!("{e:#}")))),
            }
        });
    }

    fn disable_client_mods(&mut self, inst: ferrum_core::instance::Instance) {
        match ferrum_core::mods::client_off::disable_client_mods(&self.core.paths, &inst) {
            Ok(r) => self.status = tf!("Отключено клиентских модов: {}, не определено (оставлены включёнными): {}", r.disabled.len(), r.unknown),
            Err(e) => self.status = tf!("Ошибка: {}", format!("{e:#}")),
        }
        self.load_mods(&inst.id);
    }

    fn restore_client_mods(&mut self, inst: ferrum_core::instance::Instance) {
        match ferrum_core::mods::client_off::restore_client_mods(&self.core.paths, &inst) {
            Ok(n) => self.status = tf!("Возвращено модов: {}", n),
            Err(e) => self.status = tf!("Ошибка: {}", format!("{e:#}")),
        }
        self.load_mods(&inst.id);
    }

    fn save_instance(&mut self, inst: ferrum_core::instance::Instance) {
        if let Err(e) = instance::save(&self.core.paths, &inst) {
            self.status = tf!("Не удалось сохранить: {}", format!("{:#}", e));
        }
        if let Some(slot) = self.instances.iter_mut().find(|i| i.id == inst.id) {
            *slot = inst;
        }
    }

    fn instance_detail(&mut self, ui: &mut egui::Ui) {
        let Some(mut inst) = self.selected_instance().cloned() else {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.heading(tr("Создайте первую сборку"));
                ui.label(tr("Слева: «Новая сборка» — выберите версию и загрузчик."));
            });
            return;
        };
        if self.mods_for.as_deref() != Some(inst.id.as_str()) {
            self.load_mods(&inst.id);
        }
        ui.horizontal(|ui| {
            self.draw_avatar(ui, &inst.id, &inst.name, 56.0);
            ui.vertical(|ui| {
                ui.heading(&inst.name);
                ui.label(format!("{} · Minecraft {}", inst.loader.label(), inst.mc_version));
                ui.small(tr("Картинку для сборки можно перетащить в окно лаунчера"));
            });
        });
        ui.horizontal_wrapped(|ui| {
            let can_play = self.busy == 0 && self.game_running.is_none();
            if ui.add_enabled(can_play, egui::Button::new(egui::RichText::new(tr("Играть")).strong().color(theme::ACCENT))).clicked() {
                self.launch_selected();
            }
            if ui.button(tr("Папка игры")).clicked() {
                open_path(&instance::game_dir(&self.core.paths, &inst.id));
            }
            if ui.button(tr("Папка модов")).clicked() {
                open_path(&instance::mods_dir(&self.core.paths, &inst.id));
            }
            if ui.add_enabled(self.busy == 0 && self.game_running.is_none() && self.bisect.is_none(), egui::Button::new(tr("Найти виновный мод"))).on_hover_text(tr("Если сборка не запускается, а причину детектор не назвал: лаунчер по очереди отключает половину модов, вы запускаете игру и отвечаете, вылетела ли она. За несколько шагов виновный мод найдётся.")).clicked() {
                self.start_bisect(&inst);
            }
            if ui.add_enabled(self.busy == 0, egui::Button::new(tr("Создать сервер из сборки"))).on_hover_text(tr("Ядро и версия подберутся по сборке, подходящие серверу моды скопируются сами")).clicked() {
                self.create_server_from_instance(inst.clone());
            }
            let can_edit_mods = self.game_running.is_none();
            if ui.add_enabled(can_edit_mods, egui::Button::new(tr("Отключить клиентские моды"))).on_hover_text(tr("Для серверной сборки: отключает моды, которые работают только на клиенте (оптимизация, миникарты, шейдеры…). Моды с неопределённой стороной остаются включёнными. Вернуть можно кнопкой рядом.")).clicked() {
                self.disable_client_mods(inst.clone());
            }
            if ferrum_core::mods::client_off::has_disabled(&self.core.paths, &inst.id)
                && ui.add_enabled(can_edit_mods, egui::Button::new(tr("Вернуть клиентские моды"))).clicked()
            {
                self.restore_client_mods(inst.clone());
            }
            if ui.add_enabled(can_edit_mods, egui::Button::new(tr("Применить общие настройки игры"))).on_hover_text(tr("Заменяет графику, управление и язык этой сборки сохранёнными общими (options.txt)")).clicked() {
                let gd = instance::game_dir(&self.core.paths, &inst.id);
                let n = ferrum_core::shared_options::apply(&self.core.paths, &gd, &inst.mc_version, true);
                self.status = if n > 0 { tf!("Общие настройки применены (файлов: {})", n) } else { tr("Общих настроек для этой версии ещё нет — они сохранятся после первой закрытой игры").to_string() };
            }
            if self.confirm_delete {
                if ui.button(egui::RichText::new(tr("Точно удалить")).color(theme::BAD)).clicked() {
                    let _ = instance::delete(&self.core.paths, &inst.id);
                    self.confirm_delete = false;
                    self.refresh_lists();
                    return;
                }
            } else if ui.button(tr("Удалить")).clicked() {
                self.confirm_delete = true;
            }
        });
        if let Some(id) = &self.game_running {
            ui.colored_label(theme::OK, tf!("Игра запущена ({})", id));
        }
        ui.separator();

        let mut dirty = false;
        egui::CollapsingHeader::new(tr("Настройки сборки")).default_open(false).show(ui, |ui| {
            let mut mem = inst.memory_mb.unwrap_or(self.core.config.default_memory_mb);
            if ui.add(egui::Slider::new(&mut mem, 1024..=self.max_mem.max(2048)).step_by(512.0).text(tr("Память, МБ"))).changed() {
                inst.memory_mb = Some(mem);
                dirty = true;
            }
            let rec = ferrum_core::play::recommend_memory_mb(self.mods.iter().filter(|m| m.enabled).count(), inst.loader, self.max_mem);
            if ui.button(tf!("Подобрать автоматически ({} МБ)", rec)).on_hover_text(tr("По числу включённых модов и объёму памяти компьютера")).clicked() {
                inst.memory_mb = Some(rec);
                dirty = true;
            }
            let mut java = inst.java_path.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Java");
                if ui.add(egui::TextEdit::singleline(&mut java).hint_text(tr("авто (подберётся/скачается)"))).changed() {
                    inst.java_path = if java.trim().is_empty() { None } else { Some(java.clone()) };
                    dirty = true;
                }
            });
            let mut jvm = inst.jvm_args.clone().unwrap_or_else(|| self.core.config.default_jvm_args.clone());
            ui.horizontal(|ui| {
                ui.label(tr("JVM-аргументы"));
                if ui.text_edit_singleline(&mut jvm).changed() {
                    inst.jvm_args = Some(jvm.clone());
                    dirty = true;
                }
            });
            let (mut w, mut h) = inst.resolution.unwrap_or((854, 480));
            let mut custom = inst.resolution.is_some();
            ui.horizontal(|ui| {
                if ui.checkbox(&mut custom, tr("Размер окна")).changed() {
                    inst.resolution = if custom { Some((w, h)) } else { None };
                    dirty = true;
                }
                if custom {
                    let a = ui.add(egui::DragValue::new(&mut w).range(320..=7680)).changed();
                    ui.label("×");
                    let b = ui.add(egui::DragValue::new(&mut h).range(240..=4320)).changed();
                    if a || b {
                        inst.resolution = Some((w, h));
                        dirty = true;
                    }
                }
            });
            if ui.checkbox(&mut inst.fullscreen, tr("Полный экран")).changed() {
                dirty = true;
            }
        });
        if dirty {
            self.save_instance(inst.clone());
        }

        ui.add_space(6.0);
        let scope = format!("i:{}", inst.id);
        egui::CollapsingHeader::new(tr("Обновления")).id_salt("upd_panel").default_open(true).show(ui, |ui| self.ui_updates(ui, &scope));
        egui::CollapsingHeader::new(tr("Резервные копии миров")).id_salt("bk_panel").show(ui, |ui| self.ui_backups(ui, &scope));
        if inst.loader != Loader::Vanilla {
            self.ui_change_loader(ui, &inst);
        }
        let mscope = format!("m:{}", inst.id);
        egui::CollapsingHeader::new(tr("Откат модов (снимки)")).id_salt("msnap_panel").show(ui, |ui| self.ui_backups(ui, &mscope));
        ui.add_space(6.0);
        self.mods_table(ui, &inst);
        ui.add_space(6.0);
        egui::CollapsingHeader::new(tr("Лог игры")).default_open(self.game_running.is_some()).show(ui, |ui| {
            let text = self.game_log.iter().cloned().collect::<Vec<_>>().join("\n");
            log_buttons(ui, &text, &self.core.paths.root, "game-log.txt", &mut self.status);
            if ui.button(tr("Собрать отчёт для разработчика")).on_hover_text(tr("Один файл: версия лаунчера, система, список модов, последний лог и вывод детектора. Ключи и токены не включаются.")).clicked() {
                self.make_report(Some(inst.clone()));
            }
            egui::ScrollArea::vertical().id_salt("game_log").max_height(260.0).stick_to_bottom(true).show(ui, |ui| {
                // Только для чтения, но текст можно выделять и копировать.
                let mut view: &str = &text;
                ui.add(egui::TextEdit::multiline(&mut view).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).desired_rows(10));
            });
        });
    }

    fn mods_table(&mut self, ui: &mut egui::Ui, inst: &ferrum_core::instance::Instance) {
        let server_only = self.mods.iter().filter(|m| m.side == Side::Client).count();
        ui.horizontal(|ui| {
            ui.heading(tf!("Моды ({})", self.mods.len()));
            if ui.button(tr("Обновить")).clicked() {
                self.mods_for = None;
            }
            ui.weak(tf!("клиентских (не пойдут на сервер): {}", server_only));
        });
        let mut actions: Vec<ModAction> = Vec::new();
        let upd: Vec<ferrum_core::store::updates::UpdateItem> = self.updates.get(&format!("i:{}", inst.id)).map(|s| s.items.clone()).unwrap_or_default();
        egui::ScrollArea::vertical().id_salt("mods_scroll").max_height(320.0).show(ui, |ui| {
            egui::Grid::new("mods_grid").striped(true).num_columns(7).show(ui, |ui| {
                for m in &self.mods {
                    let mut en = m.enabled;
                    if ui.checkbox(&mut en, "").changed() {
                        actions.push(ModAction::Toggle(m.file_name.clone(), en));
                    }
                    ui.label(&m.name).on_hover_text(&m.file_name);
                    ui.weak(if m.version.contains("${") { "—" } else { m.version.as_str() });
                    let color = match m.side {
                        Side::Client => theme::WARN,
                        Side::Server => theme::ACCENT,
                        Side::Both => theme::OK,
                        Side::Unknown => theme::BAD,
                    };
                    ui.colored_label(color, m.side.label()).on_hover_text(&m.reason);
                    let cur = if m.overridden { Some(m.side) } else { None };
                    let mut pick = cur;
                    egui::ComboBox::from_id_salt(format!("ov_{}", m.file_name))
                        .selected_text(if m.overridden { tr("вручную") } else { tr("авто") })
                        .width(80.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut pick, None, tr("авто"));
                            ui.selectable_value(&mut pick, Some(Side::Client), tr("клиент"));
                            ui.selectable_value(&mut pick, Some(Side::Server), tr("сервер"));
                            ui.selectable_value(&mut pick, Some(Side::Both), tr("оба"));
                        });
                    if pick != cur {
                        actions.push(ModAction::Override(m.file_name.clone(), pick));
                    }
                    let key = m.file_name.trim_end_matches(".disabled");
                    match upd.iter().find(|u| u.kind == ProjectKind::Mod && u.key == key) {
                        Some(u) => {
                            let lv = if u.latest.version_name.trim().is_empty() { &u.latest.file_name } else { &u.latest.version_name };
                            if ui.add_enabled(self.busy == 0, egui::Button::new(tf!("Обновить до {}", lv))).clicked() {
                                actions.push(ModAction::Update(crate::tab_updates::item_id(u)));
                            }
                        }
                        None => {
                            ui.label("");
                        }
                    }
                    if self.del_confirm.as_deref() == Some(m.file_name.as_str()) {
                        ui.horizontal(|ui| {
                            ui.colored_label(theme::BAD, tr("Удалить?"));
                            if ui.add_enabled(self.busy == 0, egui::Button::new(tr("Да"))).clicked() {
                                actions.push(ModAction::Delete(m.file_name.clone()));
                            }
                            if ui.button(tr("Нет")).clicked() {
                                actions.push(ModAction::CancelDelete);
                            }
                        });
                    } else if ui.button("🗑").on_hover_text(tr("Удалить мод из сборки")).clicked() {
                        actions.push(ModAction::AskDelete(m.file_name.clone()));
                    }
                    ui.end_row();
                }
            });
        });
        if actions.is_empty() {
            return;
        }
        let mut inst = inst.clone();
        for a in actions {
            match a {
                ModAction::Update(id) => {
                    self.start_update_apply(&format!("i:{}", inst.id), Some(id));
                }
                ModAction::Toggle(file, enabled) => {
                    let p = instance::mods_dir(&self.core.paths, &inst.id).join(&file);
                    if let Err(e) = scan::set_enabled(&p, enabled) {
                        self.status = format!("{file}: {e:#}");
                    }
                }
                ModAction::AskDelete(file) => self.del_confirm = Some(file),
                ModAction::CancelDelete => self.del_confirm = None,
                ModAction::Delete(file) => {
                    self.del_confirm = None;
                    let dir = instance::mods_dir(&self.core.paths, &inst.id);
                    let manifest = instance::mods_manifest_path(&self.core.paths, &inst.id);
                    match scan::remove_mod(&dir, &manifest, &file) {
                        Ok(()) => {
                            inst.mod_overrides.remove(file.trim_end_matches(".disabled"));
                            self.status = tf!("Удалён мод: {}", file.trim_end_matches(".disabled"));
                        }
                        Err(e) => self.status = format!("{file}: {e:#}"),
                    }
                }
                ModAction::Override(file, side) => {
                    let key = file.trim_end_matches(".disabled").to_string();
                    match side {
                        Some(s) => {
                            inst.mod_overrides.insert(key, s);
                        }
                        None => {
                            inst.mod_overrides.remove(&key);
                        }
                    }
                }
            }
        }
        self.save_instance(inst);
        self.mods_for = None;
    }
}

/// Кнопки «Копировать всё» и «Сохранить в файл» для логов (на телефоне и при долгом логе выделять мышью неудобно).
pub fn log_buttons(ui: &mut egui::Ui, text: &str, root: &std::path::Path, file: &str, status: &mut String) {
    ui.horizontal(|ui| {
        if ui.button(tr("Копировать всё")).clicked() {
            ui.ctx().copy_text(text.to_string());
            *status = tr("Лог скопирован в буфер обмена").to_string();
        }
        if ui.button(tr("Сохранить в файл")).clicked() {
            let path = root.join(file);
            *status = match std::fs::write(&path, text) {
                Ok(()) => tf!("Лог сохранён: {}", path.display()),
                Err(e) => tf!("Не удалось сохранить лог: {}", e),
            };
        }
        ui.weak(tf!("строк: {}", text.lines().count()));
    });
}
