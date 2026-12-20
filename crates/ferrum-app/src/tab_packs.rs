use crate::app::*;
use crate::i18n::tr;
use crate::theme;
use eframe::egui;
use ferrum_core::packs;
use ferrum_core::tf;

impl App {
    fn load_packs(&mut self) {
        if self.packs_loading {
            return;
        }
        self.packs_loading = true;
        let (http, n) = (self.core.http.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = packs::list(&http).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::PacksListed(res));
        });
    }

    pub fn ui_packs(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr("Сборки авторов"));
        if !packs::configured() {
            ui.colored_label(theme::WARN, tr("Каталог авторских сборок не настроен в этой версии лаунчера."));
            return;
        }
        if !self.packs_loaded && !self.packs_loading {
            self.load_packs();
        }
        ui.small(tr("Сборки, которые выложили авторы Ferrum. Скачиваются и ставятся прямо из лаунчера."));
        let idle = self.busy == 0;
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.packs_loading, egui::Button::new(tr("Обновить список"))).clicked() {
                self.load_packs();
            }
            if self.packs_loading {
                ui.spinner();
            }
        });
        if let Some(e) = &self.packs_error {
            ui.colored_label(theme::BAD, tf!("Каталог недоступен: {}", e));
        }
        let mut install: Option<packs::PackMeta> = None;
        egui::ScrollArea::vertical().id_salt("packs_list").max_height(ui.available_height() - 230.0).show(ui, |ui| {
            if self.packs.is_empty() && self.packs_loaded && self.packs_error.is_none() {
                ui.weak(tr("Пока в каталоге нет сборок"));
            }
            for m in &self.packs {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong(&m.name);
                        ui.weak(tf!("автор {} · Minecraft {} · {} · {} МБ", m.author, m.mc_version, m.loader.label(), m.size / 1_000_000));
                    });
                    if !m.description.is_empty() {
                        ui.label(&m.description);
                    }
                    if ui.add_enabled(idle, egui::Button::new(tr("Скачать и установить"))).clicked() {
                        install = Some(m.clone());
                    }
                });
            }
        });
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
                for i in &self.instances {
                    ui.selectable_value(&mut self.pack_pub_inst, Some(i.id.clone()), &i.name);
                }
            });
            ui.add(egui::TextEdit::singleline(&mut self.pack_pub_name).hint_text(tr("Название в каталоге (пусто = как у сборки)")).desired_width(380.0));
            ui.add(egui::TextEdit::multiline(&mut self.pack_pub_desc).hint_text(tr("Описание")).desired_rows(3).desired_width(380.0));
            let inst = self.pack_pub_inst.as_ref().and_then(|id| self.instances.iter().find(|i| &i.id == id)).cloned();
            if ui.add_enabled(idle && inst.is_some(), egui::Button::new(tr("Опубликовать"))).clicked() {
                if let Some(inst) = inst {
                    self.begin(tf!("Публикация сборки «{}»", inst.name));
                    let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
                    let (name, desc) = (self.pack_pub_name.clone(), self.pack_pub_desc.clone());
                    self.rt.spawn(async move {
                        let c = &core.config;
                        let res = packs::publish_instance(&core, &inst, &name, &c.packs_author, &desc, &c.packs_token, &p).await.map_err(|e| format!("{e:#}"));
                        n.send(Msg::TaskFinished(res));
                    });
                    self.packs_loaded = false; // после публикации обновим каталог
                }
            }
        });
    }
}
