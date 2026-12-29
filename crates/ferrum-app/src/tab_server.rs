use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::mods::Side;
use ferrum_core::server::{self, runner::ServerEvent, ServerCore};
use ferrum_core::net::share::{self, Share};

impl App {
    pub fn ui_server(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("servers").exact_size(290.0).show(ui, |ui| self.server_list(ui));
        egui::CentralPanel::default().show(ui, |ui| self.server_detail(ui));
    }

    fn server_list(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tr("Мои серверы")).strong().size(16.0));
            ui.label(egui::RichText::new(self.servers.len().to_string()).small().color(ui.visuals().weak_text_color()));
        });
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::CollapsingHeader::new(tr("Новый сервер"))
                .default_open(self.servers.is_empty())
                .show(ui, |ui| self.new_server_form(ui));
        });
        ui.add_space(6.0);

        let items: Vec<(String, String, String)> = self
            .servers
            .iter()
            .map(|s| (s.id.clone(), s.name.clone(), format!("{} {}", s.core.info().name, s.mc_version)))
            .collect();
        egui::ScrollArea::vertical().id_salt("srv_scroll").show(ui, |ui| {
            for (id, name, sub) in items {
                let sel = self.sel_server.as_deref() == Some(id.as_str());
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if ui.selectable_label(
                        sel,
                        egui::RichText::new(format!("{name}\n{sub}"))
                            .strong_if(sel)
                            .color(if sel { theme::accent() } else { ui.visuals().text_color() }),
                    ).clicked() {
                        self.sel_server = Some(id.clone());
                        self.props_for = None;
                    }
                });
                ui.add_space(4.0);
            }
        });
    }

    fn new_server_form(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::TextEdit::singleline(&mut self.srv_new_name).hint_text(tr("Название сервера")));
        let mut core_changed = false;
        let mut mc_changed = false;
        ui.label(tr("Ядро:"));
        egui::ComboBox::from_id_salt("srv_core").selected_text(self.srv_core.info().name).show_ui(ui, |ui| {
            for c in ServerCore::ALL {
                if ui.selectable_value(&mut self.srv_core, c, c.info().name).clicked() {
                    core_changed = true;
                }
            }
        });
        let info = self.srv_core.info();
        ui.weak(info.description);
        ui.weak(tf!("Моды: {} · Плагины: {}", if info.supports_mods { tr("да") } else { tr("нет") }, if info.supports_plugins { tr("да") } else { tr("нет") }));
        ui.horizontal(|ui| {
            ui.label("Minecraft");
            let list: Vec<String> = self.srv_mc_list.clone().unwrap_or_else(|| self.mc_versions.clone());
            egui::ComboBox::from_id_salt("srv_mc").selected_text(self.srv_mc.clone()).show_ui(ui, |ui| {
                for v in &list {
                    if ui.selectable_value(&mut self.srv_mc, v.clone(), v).clicked() {
                        mc_changed = true;
                    }
                }
            });
        });
        if self.srv_core != ServerCore::Vanilla {
            ui.horizontal(|ui| {
                ui.label(tr("Сборка/версия"));
                let text = self.srv_core_ver.clone().unwrap_or_else(|| tr("последняя").into());
                egui::ComboBox::from_id_salt("srv_core_ver").selected_text(text).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.srv_core_ver, None, tr("последняя"));
                    for v in &self.srv_core_versions {
                        ui.selectable_value(&mut self.srv_core_ver, Some(v.clone()), v);
                    }
                });
            });
        }
        if core_changed {
            self.srv_core_ver = None;
            self.srv_core_versions.clear();
            self.fetch_server_versions();
        } else if mc_changed {
            self.srv_core_ver = None;
            self.srv_core_versions.clear();
            self.fetch_server_core_versions();
        }
        let can = self.busy == 0 && !self.srv_new_name.trim().is_empty() && !self.srv_mc.is_empty();
        if ui.add_enabled(can, egui::Button::new(tr("Создать и установить"))).clicked() {
            self.create_server();
        }
    }

    fn create_server(&mut self) {
        self.begin(tr("Установка сервера"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        let (name, mc, sc, cv) = (self.srv_new_name.clone(), self.srv_mc.clone(), self.srv_core, self.srv_core_ver.clone());
        self.rt.spawn(async move {
            let res = async {
                let entry = server::create(&core.paths, &name, &mc, sc, cv)?;
                core.install_server(&entry, &p).await.map_err(|e| anyhow::anyhow!("{}", tf!("сервер «{}» создан, но установка не завершилась: {}", entry.name, format!("{e:#}"))))?;
                Ok::<String, anyhow::Error>(tf!("Сервер «{}» установлен. Примите EULA и нажмите «Запустить»", entry.name))
            }
            .await
            .map_err(|e| format!("{e:#}"));
            n.send(Msg::TaskFinished(res));
        });
        self.srv_new_name.clear();
    }

    /// «Создать сервер из этой сборки».
    pub fn create_server_from_instance(&mut self, inst: ferrum_core::instance::Instance) {
        self.begin(tr("Создание сервера из сборки"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = core.create_server_from_instance(&inst, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::ServerPackImported(res));
        });
    }

    fn start_server(&mut self) {
        let Some(entry) = self.selected_server().cloned() else { return };
        self.server_restart_at = None; // ручной запуск отменяет отложенный перезапуск
        self.start_server_entry(entry);
    }

    /// Показывает друзьям запущенный сервер (моды читаются и хэшируются в фоне).
    pub fn share_server(&mut self) {
        if !self.core.config.share_worlds {
            return;
        }
        let Some(entry) = self.server_running.as_ref().and_then(|id| self.servers.iter().find(|s| &s.id == id)).cloned() else { return };
        let source = entry.source_instance.as_ref().and_then(|i| self.instances.iter().find(|x| &x.id == i)).cloned();
        let nick = self.ely.as_ref().map_or_else(|| self.core.config.username.clone(), |a| a.username.clone());
        let (paths, port, n) = (self.core.paths.clone(), self.server_port.unwrap_or(25565), self.notifier());
        self.rt.spawn_blocking(move || {
            let world = Box::new(Share::of_server(&paths, &entry, source.as_ref(), &nick, port));
            n.send(Msg::ServerShared { id: entry.id.clone(), world });
        });
    }

    pub fn start_server_entry(&mut self, entry: ferrum_core::server::ServerEntry) {
        self.begin(tr("Запуск сервера"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            if core.config.auto_backup {
                p.set_label(&tr("Резервная копия миров"));
                let dest = ferrum_core::backup::backups_dir(&core.paths, &format!("srv-{}", entry.id));
                let sources = ferrum_core::backup::server_sources(&core.paths, &entry.id);
                let keep = core.config.backup_keep.max(1) as usize;
                let _ = tokio::task::spawn_blocking(move || ferrum_core::backup::auto_backup(&dest, &sources, keep)).await;
            }
            match core.start_server(&entry, &p).await {
                Ok((mut handle, sync)) => {
                    let (ctl_tx, mut ctl_rx) = tokio::sync::mpsc::unbounded_channel::<ServerCmd>();
                    n.send(Msg::ServerStarted { id: entry.id.clone(), sync, ctl: ctl_tx });
                    let mut ctl_open = true;
                    loop {
                        tokio::select! {
                            ev = handle.events.recv() => match ev {
                                Some(ServerEvent::Line(l)) => n.send(Msg::ServerLine(l)),
                                Some(ServerEvent::Exited(code)) => {
                                    n.send(Msg::ServerExited { id: entry.id.clone(), code });
                                    break;
                                }
                                None => {
                                    n.send(Msg::ServerExited { id: entry.id.clone(), code: None });
                                    break;
                                }
                            },
                            cmd = ctl_rx.recv(), if ctl_open => match cmd {
                                Some(ServerCmd::Send(s)) => handle.send(&s),
                                Some(ServerCmd::Stop) => handle.stop(),
                                Some(ServerCmd::Kill) => handle.kill(),
                                None => ctl_open = false,
                            },
                        }
                    }
                }
                Err(e) => n.send(Msg::ServerStartFailed(format!("{e:#}"))),
            }
        });
    }

    fn sync_server_mods(&mut self, entry: ferrum_core::server::ServerEntry) {
        let Some(iid) = entry.source_instance.clone() else { return };
        let Some(inst) = self.instances.iter().find(|i| i.id == iid).cloned() else { return };
        self.begin(tr("Синхронизация модов"));
        let (paths, n) = (self.core.paths.clone(), self.notifier());
        self.rt.spawn_blocking(move || {
            let res = server::sync_mods_from_instance(&paths, &entry, &inst).map_err(|e| format!("{e:#}"));
            n.send(Msg::SyncDone(res));
        });
    }

    fn server_detail(&mut self, ui: &mut egui::Ui) {
        let Some(mut entry) = self.selected_server().cloned() else {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.heading(tr("Создайте локальный сервер"));
                ui.label(tr("Слева: «Новый сервер» — выберите ядро — у каждого есть описание."));
            });
            return;
        };
        let dir = server::data_dir(&self.core.paths, &entry.id);
        let info = entry.core.info();
        let running_this = self.server_running.as_deref() == Some(entry.id.as_str());

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(&entry.name).size(20.0).strong());
            ui.label(egui::RichText::new(format!("{} · Minecraft {}", info.name, entry.mc_version))
                .color(ui.visuals().weak_text_color()));
            ui.label(info.description);
            ui.add_space(4.0);
            let mut eula = server::eula_accepted(&dir);
            if ui.checkbox(&mut eula, tr("Принимаю лицензионное соглашение Minecraft (EULA, aka.ms/MinecraftEULA)")).changed() {
                if let Err(e) = server::write_eula(&dir, eula) {
                    self.status = format!("EULA: {e:#}");
                }
            }
            ui.add_space(4.0);
        });
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
            let can_start = self.busy == 0 && self.server_running.is_none() && eula;
            if ui.add_enabled(can_start, egui::Button::new(egui::RichText::new(tr("Запустить")).strong().color(theme::accent()))).clicked() {
                self.start_server();
            }
            if ui.add_enabled(running_this, egui::Button::new(tr("Остановить"))).clicked() {
                self.server_stopping = true;
                if let Some(c) = &self.server_ctl {
                    let _ = c.send(ServerCmd::Stop);
                }
            }
            if ui.add_enabled(running_this, egui::Button::new(tr("Убить процесс"))).clicked() {
                self.server_stopping = true;
                if let Some(c) = &self.server_ctl {
                    let _ = c.send(ServerCmd::Kill);
                }
            }
            if ui.button(tr("Папка сервера")).clicked() {
                open_path(&dir);
            }
            let store_ok = info.supports_mods || info.supports_plugins;
            if ui
                .add_enabled(store_ok, egui::Button::new(if info.supports_plugins { tr("Плагины из магазина") } else { tr("Моды из магазина") }))
                .on_hover_text(tr("Откроет магазин с фильтром под ядро и версию этого сервера"))
                .clicked()
            {
                self.store_target = Some(StoreTarget::Server(entry.id.clone()));
                self.clear_store_results();
                self.tab = Tab::Store;
            }
            if ui.add_enabled(!running_this, egui::Button::new(tr("Удалить"))).clicked() {
                let _ = server::delete(&self.core.paths, &entry.id);
                self.refresh_lists();
            }
            });
        });
        if share::server_checks_license(&dir) {
            ui.colored_label(theme::WARN, tr("Включена проверка лицензии (online-mode): с офлайн-ником на сервер не зайти."));
            if ui.button(tr("Выключить проверку (после перезапуска сервера)")).clicked() {
                match server::set_property(&dir, "online-mode", "false") {
                    Ok(()) => self.props_for = None,
                    Err(e) => self.status = tf!("Ошибка: {}", format!("{e:#}")),
                }
            }
        }
        if running_this {
            ui.colored_label(theme::OK, tr("Сервер работает"));
            if self.core.config.share_worlds {
                ui.small(tr("Друзья из списка могут зайти кнопкой «Играть вместе» во вкладке «Друзья»."));
            }
            if self.server_announce_stop.is_some() {
                ui.small(tr("Виден в «Сетевая игра → Локальная сеть» (запись «Ferrum: …»), адрес localhost тоже работает."));
            }
        }

        let mut dirty = false;
        egui::CollapsingHeader::new(tr("Настройки сервера")).show(ui, |ui| {
            if ui.add(egui::Slider::new(&mut entry.memory_mb, 1024..=self.max_mem.max(2048)).step_by(512.0).text(tr("Память, МБ"))).changed() {
                dirty = true;
            }
            if info.supports_mods {
                ui.horizontal(|ui| {
                    ui.label(tr("Брать моды из сборки:"));
                    let cur = entry
                        .source_instance
                        .as_ref()
                        .and_then(|id| self.instances.iter().find(|i| &i.id == id))
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| tr("— не выбрано —").into());
                    egui::ComboBox::from_id_salt("srv_src").selected_text(cur).show_ui(ui, |ui| {
                        if ui.selectable_value(&mut entry.source_instance, None, tr("— не выбрано —")).clicked() {
                            dirty = true;
                        }
                        for i in &self.instances {
                            if ui.selectable_value(&mut entry.source_instance, Some(i.id.clone()), &i.name).clicked() {
                                dirty = true;
                            }
                        }
                    });
                });
                ui.small(tr("Клиентские моды (оптимизация, миникарты, шейдеры…) на сервер не копируются автоматически."));
                if ui.add_enabled(entry.source_instance.is_some() && self.busy == 0, egui::Button::new(tr("Синхронизировать моды сейчас"))).clicked() {
                    self.sync_server_mods(entry.clone());
                }
                if let Some(s) = &self.last_sync {
                    ui.small(tf!("Последняя синхронизация: на сервер {}, клиентских пропущено {}, не определено {}", s.copied.len(), s.client_only.len(), s.unknown.len()));
                    for (f, why) in s.client_only.iter().take(30) {
                        ui.weak(format!("  • {f} — {why}"));
                    }
                }
            }
            self.props_editor(ui, &dir, &entry.id);
        });
        if dirty {
            if let Err(e) = server::save(&self.core.paths, &entry) {
                self.status = tf!("Не удалось сохранить: {}", format!("{:#}", e));
            }
            if let Some(slot) = self.servers.iter_mut().find(|s| s.id == entry.id) {
                *slot = entry.clone();
            }
        }

        self.server_content_table(ui, &entry);
        let scope = format!("s:{}", entry.id);
        egui::CollapsingHeader::new(tr("Резервные копии мира")).id_salt("srv_bk").show(ui, |ui| self.ui_backups(ui, &scope));

        ui.separator();
        ui.heading(tr("Консоль"));
        let console_text = self.server_log.iter().cloned().collect::<Vec<_>>().join("\n");
        crate::tab_play::log_buttons(ui, &console_text, &self.core.paths.root, "server-log.txt", &mut self.status);
        let h = (ui.available_height() - 40.0).max(120.0);
        egui::ScrollArea::vertical().id_salt("srv_console").max_height(h).stick_to_bottom(true).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for l in self.server_log.iter() {
                let color = if l.contains("/ERROR") || l.contains("Exception") {
                    theme::BAD
                } else if l.contains("/WARN") {
                    theme::WARN
                } else if l.starts_with("[Ferrum]") {
                    theme::accent()
                } else {
                    ui.visuals().text_color()
                };
                ui.label(egui::RichText::new(l).monospace().color(color));
            }
        });
        ui.horizontal(|ui| {
            let r = ui.add_enabled(running_this, egui::TextEdit::singleline(&mut self.server_cmd).hint_text(tr("Команда сервера (например: list, say Привет, op Ник)")).desired_width(ui.available_width() - 90.0));
            let send = ui.add_enabled(running_this, egui::Button::new(tr("Отправить"))).clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if send && !self.server_cmd.trim().is_empty() {
                let cmd = self.server_cmd.trim().to_string();
                Self::push_log(&mut self.server_log, format!("> {cmd}"));
                if let Some(c) = &self.server_ctl {
                    let _ = c.send(ServerCmd::Send(cmd));
                }
                self.server_cmd.clear();
                r.request_focus();
            }
        });
    }

    fn server_content_table(&mut self, ui: &mut egui::Ui, entry: &ferrum_core::server::ServerEntry) {
        let info = entry.core.info();
        if !info.supports_mods && !info.supports_plugins {
            return;
        }
        if self.srv_content_for.as_deref() != Some(entry.id.as_str()) {
            self.srv_content_for = Some(entry.id.clone());
            let (paths, e, n) = (self.core.paths.clone(), entry.clone(), self.notifier());
            self.rt.spawn_blocking(move || {
                let rows = compute_server_rows(&paths, &e);
                n.send(Msg::ServerContent { id: e.id.clone(), rows });
            });
        }
        let (what, folder) = if info.supports_plugins { (tr("Плагины"), "plugins") } else { (tr("Моды"), "mods") };
        let dir = server::data_dir(&self.core.paths, &entry.id).join(folder);
        let mut toggles: Vec<(String, bool)> = Vec::new();
        let mut delete_ask: Option<Option<String>> = None;
        let mut delete_do: Option<String> = None;
        egui::CollapsingHeader::new(tf!("{} сервера ({})", what, self.srv_content.len())).id_salt("srv_content").show(ui, |ui| {
            self.ui_updates(ui, &format!("s:{}", entry.id));
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button(tr("Обновить")).clicked() {
                    self.srv_content_for = None;
                }
                if ui.button(tf!("Папка {}", folder)).clicked() {
                    open_path(&dir);
                }
                if !info.supports_plugins {
                    let client = self.srv_content.iter().filter(|r| r.side == Side::Client).count();
                    if client > 0 {
                        ui.colored_label(theme::WARN, tf!("клиентских на сервере: {} — лишние уберёт «Починить»", client));
                    }
                }
            });
            if self.srv_content.is_empty() {
                ui.weak(tf!("Пока пусто. Добавьте {} через магазин или синхронизацию.", what.to_lowercase()));
            }
            egui::ScrollArea::vertical().id_salt("srv_content_scroll").max_height(240.0).show(ui, |ui| {
                egui::Grid::new("srv_content_grid").striped(true).num_columns(5).show(ui, |ui| {
                    for r in &self.srv_content {
                        let mut en = r.enabled;
                        if ui.checkbox(&mut en, "").changed() {
                            toggles.push((r.file_name.clone(), en));
                        }
                        ui.label(&r.name).on_hover_text(&r.file_name);
                        ui.weak(&r.version);
                        if !info.supports_plugins {
                            let color = match r.side {
                                Side::Client => theme::WARN,
                                Side::Server => theme::accent(),
                                Side::Both => theme::OK,
                                Side::Unknown => theme::BAD,
                            };
                            ui.colored_label(color, r.side.label()).on_hover_text(&r.reason);
                        } else {
                            ui.label("");
                        }
                        if self.del_confirm.as_deref() == Some(r.file_name.as_str()) {
                            ui.horizontal(|ui| {
                                ui.colored_label(theme::BAD, tr("Удалить?"));
                                if ui.button(tr("Да")).clicked() {
                                    delete_do = Some(r.file_name.clone());
                                }
                                if ui.button(tr("Нет")).clicked() {
                                    delete_ask = Some(None);
                                }
                            });
                        } else if ui.button("🗑").on_hover_text(tr("Удалить с сервера")).clicked() {
                            delete_ask = Some(Some(r.file_name.clone()));
                        }
                        ui.end_row();
                    }
                });
            });
            ui.small(tr("Выключенный на сервере файл не включается обратно при синхронизации со сборкой."));
        });
        if let Some(a) = delete_ask {
            self.del_confirm = a;
        }
        if let Some(file) = delete_do {
            self.del_confirm = None;
            if self.server_running.as_deref() == Some(entry.id.as_str()) {
                self.status = tr("Остановите сервер перед удалением");
            } else {
                let manifest = server::server_dir(&self.core.paths, &entry.id).join("ferrum-mods.json");
                match ferrum_core::mods::scan::remove_mod(&dir, &manifest, &file) {
                    Ok(()) => self.status = tf!("Удалено: {}", file.trim_end_matches(".disabled")),
                    Err(e) => self.status = format!("{file}: {e:#}"),
                }
                self.srv_content_for = None;
            }
        }
        for (file, enabled) in toggles {
            if self.server_running.as_deref() == Some(entry.id.as_str()) {
                self.status = tr("Остановите сервер перед включением/выключением");
                break;
            }
            if let Err(e) = ferrum_core::mods::scan::set_enabled(&dir.join(&file), enabled) {
                self.status = format!("{file}: {e:#}");
            }
            self.srv_content_for = None;
        }
    }

    fn props_editor(&mut self, ui: &mut egui::Ui, dir: &std::path::Path, id: &str) {
        if self.props_for.as_deref() != Some(id) {
            self.server_props = server::read_properties(dir);
            self.props_for = Some(id.to_string());
        }
        ui.separator();
        if self.server_props.is_empty() {
            ui.weak(tr("server.properties появится после первого запуска сервера."));
            return;
        }
        ui.label("server.properties");
        egui::ScrollArea::vertical().id_salt("props_scroll").max_height(220.0).show(ui, |ui| {
            egui::Grid::new("props_grid").num_columns(2).striped(true).show(ui, |ui| {
                for (k, v) in self.server_props.iter_mut() {
                    ui.label(k.as_str());
                    ui.add(egui::TextEdit::singleline(v).desired_width(260.0));
                    ui.end_row();
                }
            });
        });
        if ui.button(tr("Сохранить server.properties")).clicked() {
            match server::write_properties(dir, &self.server_props) {
                Ok(()) => self.status = tr("server.properties сохранён (перезапустите сервер)"),
                Err(e) => self.status = tf!("Не удалось сохранить: {}", format!("{:#}", e)),
            }
        }
    }
}
