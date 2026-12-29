use crate::app::*;
use crate::i18n::tr;
use crate::theme;
use eframe::egui;
use ferrum_core::packs;
use ferrum_core::tf;

impl App {
    pub fn load_packs(&mut self) {
        if self.packs_loading { return; }
        self.packs_loading = true;
        let (core, n) = (self.core.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = packs::list(&core.http, &core.paths, &core.config.packs_token).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::PacksListed(res));
        });
    }

    pub fn ui_packs(&mut self, ui: &mut egui::Ui) {
        if !packs::configured() {
            ui.colored_label(theme::WARN, tr("Каталог авторских сборок не настроен в этой версии лаунчера."));
            return;
        }
        if !self.packs_loaded && !self.packs_loading { self.load_packs(); }
        let idle = self.busy == 0;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(tr("Сборки команды Ferrum"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.packs_loading, egui::Button::new(tr("Обновить список"))).clicked() { self.load_packs(); }
                    if self.packs_loading { ui.spinner(); }
                });
            });
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.pack_query)
                    .hint_text(tr("Название, автор или описание…"))
                    .desired_width(ui.available_width()));
            });
            if let Some(e) = &self.packs_error {
                ui.colored_label(theme::BAD, tf!("Каталог недоступен: {}", e));
            }
        });
        let query = self.pack_query.trim().to_lowercase();
        let visible: Vec<packs::PackMeta> = self.packs.iter().filter(|m| {
            query.is_empty() || m.name.to_lowercase().contains(&query)
                || m.author.to_lowercase().contains(&query) || m.description.to_lowercase().contains(&query)
        }).cloned().collect();

        let my_count = visible.iter().filter(|m| m.is_mine).count();
        if !self.core.config.packs_token.trim().is_empty() {
            ui.collapsing(tf!("Мои публикации ({})", my_count), |ui| {
                let sel_name = self.pack_pub_inst.as_ref()
                    .and_then(|id| self.instances.iter().find(|i| &i.id == id))
                    .map(|i| i.name.clone()).unwrap_or_default();
                egui::ComboBox::from_label(tr("Локальная сборка для обновления публикации"))
                    .selected_text(if sel_name.is_empty() { tr("Выберите сборку").to_string() } else { sel_name })
                    .show_ui(ui, |ui| {
                        for i in &self.instances {
                            ui.selectable_value(&mut self.pack_pub_inst, Some(i.id.clone()), &i.name);
                        }
                    });
                let local = self.pack_pub_inst.as_ref()
                    .and_then(|id| self.instances.iter().find(|i| &i.id == id)).cloned();
                if my_count == 0 { ui.weak(tr("По этому GitHub-аккаунту не найдено публикаций, соответствующих поиску.")); }
                let mut update_action: Option<(ferrum_core::instance::Instance, packs::PackMeta)> = None;
                let mut delete_action: Option<packs::PackMeta> = None;
                for m in visible.iter().filter(|m| m.is_mine) {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.strong(&m.name);
                        ui.weak(tf!("GitHub: {} · обновлено {}", m.publisher, m.updated));
                        if !m.description.is_empty() { ui.label(&m.description); }
                        ui.horizontal_wrapped(|ui| {
                            if ui.add_enabled(idle && self.game_running.is_none() && local.is_some(),
                                egui::Button::new(tr("Обновить публикацию"))).clicked() {
                                if let Some(inst) = &local { update_action = Some((inst.clone(), m.clone())); }
                            }
                            if self.pack_delete_confirm.as_deref() == Some(m.id.as_str()) {
                                ui.colored_label(theme::BAD, tr("Удалить публикацию?"));
                                if ui.add_enabled(idle, egui::Button::new(tr("Подтвердить"))).clicked() {
                                    delete_action = Some(m.clone());
                                    self.pack_delete_confirm = None;
                                }
                                if ui.button(tr("Отмена")).clicked() { self.pack_delete_confirm = None; }
                            } else if ui.add_enabled(idle, egui::Button::new(tr("Удалить"))).clicked() {
                                self.pack_delete_confirm = Some(m.id.clone());
                            }
                        });
                    });
                }
                if let Some((inst, m)) = update_action {
                    self.begin(tf!("Обновление публикации «{}»", m.name));
                    let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
                    let author = if self.core.config.packs_author.trim().is_empty() { m.author.clone() } else { self.core.config.packs_author.clone() };
                    let token = self.core.config.packs_token.clone();
                    self.rt.spawn(async move {
                        let res = packs::publish_instance(&core, &inst, Some(&m.id), &m.name, &author, &m.description, &token, &p)
                            .await.map_err(|e| format!("{e:#}"));
                        n.send(Msg::TaskFinished(res));
                        n.send(Msg::PacksMutationFinished);
                    });
                }
                if let Some(m) = delete_action {
                    self.begin(tf!("Удаление публикации «{}»", m.name));
                    let (http, token, n) = (self.core.http.clone(), self.core.config.packs_token.clone(), self.notifier());
                    self.rt.spawn(async move {
                        let res = packs::delete_published(&http, &m, &token).await.map_err(|e| format!("{e:#}"));
                        n.send(Msg::TaskFinished(res));
                        n.send(Msg::PacksMutationFinished);
                    });
                }
            });
        } else {
            ui.weak(tr("Чтобы искать свои публикации, обновлять и удалять их, укажите GitHub-токен в настройках."));
        }

        let mut install: Option<packs::PackMeta> = None;
        let mut update: Option<(ferrum_core::instance::Instance, packs::PackMeta)> = None;
        egui::ScrollArea::vertical().id_salt("packs_list").max_height(ui.available_height().max(250.0) - 230.0).show(ui, |ui| {
            if visible.is_empty() && self.packs_loaded && self.packs_error.is_none() {
                ui.weak(if query.is_empty() { tr("Пока в каталоге нет сборок") } else { tr("По этому запросу сборок не найдено") });
            }
            for m in &visible {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong(&m.name);
                        ui.weak(tf!("автор {} · Minecraft {} · {} · {} МБ", m.author, m.mc_version, m.loader.label(), m.size / 1_000_000));
                    });
                    if !m.description.is_empty() { ui.label(&m.description); }
                    let have = self.instances.iter().find(|i| i.pack_id.as_deref() == Some(m.id.as_str()));
                    match have {
                        Some(i) if m.updated > i.pack_updated => {
                            ui.colored_label(theme::WARN, tf!("Есть новая версия сборки (у вас установлена «{}»)", i.name));
                            if ui.add_enabled(idle && self.game_running.is_none(), egui::Button::new(tr("Обновить сборку")))
                                .on_hover_text(tr("Моды и конфиги заменятся новыми, миры и настройки игры останутся. Перед этим сохраняется снимок модов.")).clicked() {
                                update = Some((i.clone(), m.clone()));
                            }
                        }
                        Some(i) => { ui.weak(tf!("Установлена как «{}» — это последняя версия", i.name)); }
                        None => {
                            if ui.add_enabled(idle, egui::Button::new(tr("Скачать и установить"))).clicked() { install = Some(m.clone()); }
                        }
                    }
                });
            }
        });
        if let Some((inst, m)) = update {
            self.begin(tf!("Обновление сборки «{}»", m.name));
            let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
            self.rt.spawn(async move {
                let res = packs::update(&core, &inst, &m, &p).await.map(|i| tf!("Сборка «{}» обновлена", i.name)).map_err(|e| format!("{e:#}"));
                n.send(Msg::TaskFinished(res));
            });
        }
        if let Some(m) = install {
            self.begin(tf!("Установка сборки «{}»", m.name));
            let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
            self.rt.spawn(async move {
                let res = packs::install(&core, &m, &p).await.map_err(|e| format!("{e:#}"));
                n.send(Msg::InstanceCreated(res));
            });
        }

        ui.separator();
        ui.collapsing(tr("Опубликовать свою сборку"), |ui| {
            if self.core.config.packs_token.trim().is_empty() {
                ui.weak(tr("Чтобы публиковать, вставьте токен GitHub в «Настройках»."));
                return;
            }
            let sel_name = self.pack_pub_inst.as_ref().and_then(|id| self.instances.iter().find(|i| &i.id == id)).map(|i| i.name.clone()).unwrap_or_default();
            egui::ComboBox::from_label(tr("Сборка")).selected_text(sel_name).show_ui(ui, |ui| {
                for i in &self.instances { ui.selectable_value(&mut self.pack_pub_inst, Some(i.id.clone()), &i.name); }
            });
            ui.add(egui::TextEdit::singleline(&mut self.pack_pub_name).hint_text(tr("Название в каталоге (пусто = как у сборки)")).desired_width(380.0));
            ui.add(egui::TextEdit::multiline(&mut self.pack_pub_desc).hint_text(tr("Описание")).desired_rows(3).desired_width(380.0));
            let inst = self.pack_pub_inst.as_ref().and_then(|id| self.instances.iter().find(|i| &i.id == id)).cloned();
            if ui.add_enabled(idle && inst.is_some(), egui::Button::new(tr("Опубликовать"))).clicked() {
                if let Some(inst) = inst {
                    self.begin(tf!("Публикация сборки «{}»", inst.name));
                    let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
                    let (name, desc, token, author) = (self.pack_pub_name.clone(), self.pack_pub_desc.clone(), self.core.config.packs_token.clone(), self.core.config.packs_author.clone());
                    self.rt.spawn(async move {
                        let res = packs::publish_instance(&core, &inst, None, &name, &author, &desc, &token, &p)
                            .await.map_err(|e| format!("{e:#}"));
                        n.send(Msg::TaskFinished(res));
                        n.send(Msg::PacksMutationFinished);
                    });
                }
            }
        });
    }
}
