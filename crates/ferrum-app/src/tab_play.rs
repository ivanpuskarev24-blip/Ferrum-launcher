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
}

impl App {
    pub fn ui_play(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("instances").exact_size(270.0).show(ui, |ui| self.instance_list(ui));
        egui::CentralPanel::default().show(ui, |ui| self.instance_detail(ui));
    }

    fn instance_list(&mut self, ui: &mut egui::Ui) {
        ui.heading("Сборки");
        egui::CollapsingHeader::new("Новая сборка").default_open(self.instances.is_empty()).show(ui, |ui| self.new_instance_form(ui));
        if ui.add(egui::Button::new(egui::RichText::new("Загрузить свою сборку").strong().color(theme::ACCENT))).clicked() {
            self.custom_open = true;
        }
        ui.small("Архив или папка с сборкой — лаунчер сам всё разложит");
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
        ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text("Название сборки"));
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
            ui.label("Загрузчик");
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
                ui.label("Версия");
                let text = self.new_loader_ver.clone().unwrap_or_else(|| "последняя".into());
                egui::ComboBox::from_id_salt("new_loader_ver").selected_text(text).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.new_loader_ver, None, "последняя");
                    for v in &self.loader_versions {
                        ui.selectable_value(&mut self.new_loader_ver, Some(v.clone()), v);
                    }
                });
            });
        }
        let can = self.busy == 0 && !self.new_name.trim().is_empty() && !self.new_mc.is_empty();
        if ui.add_enabled(can, egui::Button::new("Создать и установить")).clicked() {
            self.create_instance();
        }
    }

    pub fn ui_pack_report(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.pack_report else { return };
        let summary = format!("«{}»: файлов обработано {}, настроек скопировано {}.", r.instance.name, r.installed, r.overrides);
        let manual = r.manual.clone();
        let notes = r.notes.clone();
        let mut open = true;
        egui::Window::new("Сборка импортирована").open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(520.0).show(ctx, |ui| {
            ui.label(summary);
            if !notes.is_empty() {
                ui.separator();
                ui.colored_label(theme::OK, "Что сделал лаунчер:");
                for n in &notes {
                    ui.label(format!("+ {n}"));
                }
            }
            if !manual.is_empty() {
                ui.separator();
                ui.colored_label(theme::WARN, "Обратите внимание:");
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for m in &manual {
                        ui.label(m);
                    }
                });
            }
        });
        if !open {
            self.pack_report = None;
        }
    }

    fn create_instance(&mut self) {
        self.begin("Создание сборки");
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
            self.status = "Игра уже запущена".into();
            return;
        }
        self.begin("Запуск игры");
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            match core.launch(&inst, &core.account(), &p).await {
                Ok((mut proc, cmd)) => {
                    n.send(Msg::GameStarted { id: inst.id.clone(), cmdline: cmd.display_redacted("") });
                    let code;
                    loop {
                        tokio::select! {
                            l = proc.lines.recv() => match l {
                                Some(l) => n.send(Msg::GameLine(l)),
                                None => {
                                    code = proc.child.wait().await.ok().and_then(|s| s.code());
                                    break;
                                }
                            },
                            s = proc.child.wait() => {
                                code = s.ok().and_then(|s| s.code());
                                while let Ok(l) = proc.lines.try_recv() {
                                    n.send(Msg::GameLine(l));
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

    fn save_instance(&mut self, inst: ferrum_core::instance::Instance) {
        if let Err(e) = instance::save(&self.core.paths, &inst) {
            self.status = format!("Не удалось сохранить: {e:#}");
        }
        if let Some(slot) = self.instances.iter_mut().find(|i| i.id == inst.id) {
            *slot = inst;
        }
    }

    fn instance_detail(&mut self, ui: &mut egui::Ui) {
        let Some(mut inst) = self.selected_instance().cloned() else {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.heading("Создайте первую сборку");
                ui.label("Слева: «Новая сборка» — выберите версию и загрузчик.");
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
                ui.small("Картинку для сборки можно перетащить в окно лаунчера");
            });
        });
        ui.horizontal(|ui| {
            let can_play = self.busy == 0 && self.game_running.is_none();
            if ui.add_enabled(can_play, egui::Button::new(egui::RichText::new("Играть").strong().color(theme::ACCENT))).clicked() {
                self.launch_selected();
            }
            if ui.button("Папка игры").clicked() {
                open_path(&instance::game_dir(&self.core.paths, &inst.id));
            }
            if ui.button("Папка модов").clicked() {
                open_path(&instance::mods_dir(&self.core.paths, &inst.id));
            }
            if ui.add_enabled(self.busy == 0, egui::Button::new("Создать сервер из сборки")).on_hover_text("Ядро и версия подберутся по сборке, подходящие серверу моды скопируются сами").clicked() {
                self.create_server_from_instance(inst.clone());
            }
            if self.confirm_delete {
                if ui.button(egui::RichText::new("Точно удалить").color(theme::BAD)).clicked() {
                    let _ = instance::delete(&self.core.paths, &inst.id);
                    self.confirm_delete = false;
                    self.refresh_lists();
                    return;
                }
            } else if ui.button("Удалить").clicked() {
                self.confirm_delete = true;
            }
        });
        if let Some(id) = &self.game_running {
            ui.colored_label(theme::OK, format!("Игра запущена ({id})"));
        }
        ui.separator();

        let mut dirty = false;
        egui::CollapsingHeader::new("Настройки сборки").default_open(false).show(ui, |ui| {
            let mut mem = inst.memory_mb.unwrap_or(self.core.config.default_memory_mb);
            if ui.add(egui::Slider::new(&mut mem, 1024..=self.max_mem.max(2048)).step_by(512.0).text("Память, МБ")).changed() {
                inst.memory_mb = Some(mem);
                dirty = true;
            }
            let mut java = inst.java_path.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("Java");
                if ui.add(egui::TextEdit::singleline(&mut java).hint_text("авто (подберётся/скачается)")).changed() {
                    inst.java_path = if java.trim().is_empty() { None } else { Some(java.clone()) };
                    dirty = true;
                }
            });
            let mut jvm = inst.jvm_args.clone().unwrap_or_else(|| self.core.config.default_jvm_args.clone());
            ui.horizontal(|ui| {
                ui.label("JVM-аргументы");
                if ui.text_edit_singleline(&mut jvm).changed() {
                    inst.jvm_args = Some(jvm.clone());
                    dirty = true;
                }
            });
            let (mut w, mut h) = inst.resolution.unwrap_or((854, 480));
            let mut custom = inst.resolution.is_some();
            ui.horizontal(|ui| {
                if ui.checkbox(&mut custom, "Размер окна").changed() {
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
            if ui.checkbox(&mut inst.fullscreen, "Полный экран").changed() {
                dirty = true;
            }
        });
        if dirty {
            self.save_instance(inst.clone());
        }

        ui.add_space(6.0);
        self.mods_table(ui, &inst);
        ui.add_space(6.0);
        egui::CollapsingHeader::new("Лог игры").default_open(self.game_running.is_some()).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("game_log").max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
                for l in self.game_log.iter().rev().take(400).collect::<Vec<_>>().into_iter().rev() {
                    ui.monospace(l);
                }
            });
        });
    }

    fn mods_table(&mut self, ui: &mut egui::Ui, inst: &ferrum_core::instance::Instance) {
        let server_only = self.mods.iter().filter(|m| m.side == Side::Client).count();
        ui.horizontal(|ui| {
            ui.heading(format!("Моды ({})", self.mods.len()));
            if ui.button("Обновить").clicked() {
                self.mods_for = None;
            }
            ui.weak(format!("клиентских (не пойдут на сервер): {server_only}"));
        });
        let mut actions: Vec<ModAction> = Vec::new();
        egui::ScrollArea::vertical().id_salt("mods_scroll").max_height(320.0).show(ui, |ui| {
            egui::Grid::new("mods_grid").striped(true).num_columns(5).show(ui, |ui| {
                for m in &self.mods {
                    let mut en = m.enabled;
                    if ui.checkbox(&mut en, "").changed() {
                        actions.push(ModAction::Toggle(m.file_name.clone(), en));
                    }
                    ui.label(&m.name).on_hover_text(&m.file_name);
                    ui.weak(&m.version);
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
                        .selected_text(if m.overridden { "вручную" } else { "авто" })
                        .width(80.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut pick, None, "авто");
                            ui.selectable_value(&mut pick, Some(Side::Client), "клиент");
                            ui.selectable_value(&mut pick, Some(Side::Server), "сервер");
                            ui.selectable_value(&mut pick, Some(Side::Both), "оба");
                        });
                    if pick != cur {
                        actions.push(ModAction::Override(m.file_name.clone(), pick));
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
                ModAction::Toggle(file, enabled) => {
                    let p = instance::mods_dir(&self.core.paths, &inst.id).join(&file);
                    if let Err(e) = scan::set_enabled(&p, enabled) {
                        self.status = format!("{file}: {e:#}");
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
