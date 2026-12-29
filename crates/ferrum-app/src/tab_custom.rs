use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::custom_pack::{self, CustomPlan, InstallChoice, PlanKind, ServerChoice};
use ferrum_core::server::ServerCore;
use ferrum_core::instance;
use ferrum_core::loaders::Loader;

fn is_image_path(p: &std::path::Path) -> bool {
    p.extension()
        .map(|e| ["png", "jpg", "jpeg", "webp"].contains(&e.to_string_lossy().to_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_pack_path(p: &std::path::Path) -> bool {
    if p.is_dir() {
        return true;
    }
    let n = p.to_string_lossy().to_lowercase();
    [".zip", ".mrpack", ".7z", ".rar"].iter().any(|e| n.ends_with(e))
}

impl App {
    /// Квадратный аватар сборки (иконка или цветная плашка с первой буквой).
    pub fn draw_avatar(&mut self, ui: &mut egui::Ui, id: &str, name: &str, size: f32) {
        if let Some(t) = self.instance_icon(id) {
            ui.image((t.id(), egui::vec2(size, size)));
            return;
        }
        let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        ui.painter().rect_filled(rect, 6.0, egui::Color32::from_rgb(70, 46, 34));
        let letter = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(size * 0.5), theme::accent());
    }

    fn instance_icon(&mut self, id: &str) -> Option<egui::TextureHandle> {
        if !self.icon_cache.contains_key(id) {
            let tex = instance::load_icon_rgba(&self.core.paths, id)
                .map(|(size, px)| self.ctx.load_texture(format!("icon-{id}"), egui::ColorImage::from_rgba_unmultiplied(size, &px), Default::default()));
            self.icon_cache.insert(id.to_string(), tex);
        }
        self.icon_cache.get(id).cloned().flatten()
    }

    fn set_instance_icon(&mut self, id: &str, path: &std::path::Path) {
        match instance::set_icon_from_file(&self.core.paths, id, path) {
            Ok(()) => {
                self.icon_cache.remove(id);
                self.status = tr("Картинка сборки обновлена");
            }
            Err(e) => self.status = tf!("Картинка: {}", format!("{:#}", e)),
        }
    }

    pub fn start_custom_prepare(&mut self, path: std::path::PathBuf) {
        if self.busy > 0 {
            self.status = tr("Дождитесь окончания текущей операции");
            return;
        }
        self.custom_open = true;
        self.custom_error = None;
        self.begin(tr("Анализ сборки"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = custom_pack::prepare(&core, &path, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::CustomPrepared(res));
        });
    }

    fn close_custom(&mut self) {
        if let Some(plan) = self.custom_plan.take() {
            custom_pack::discard(&plan);
        }
        self.custom_preview = None;
        self.custom_open = false;
    }

    fn start_custom_install(&mut self) {
        let Some(plan) = self.custom_plan.take() else { return };
        if plan.is_server_pack && self.custom_as_server {
            let choice = ServerChoice {
                name: self.custom_name.trim().to_string(),
                mc_version: self.custom_mc.clone(),
                core: self.custom_server_core,
                core_version: None,
            };
            self.custom_open = false;
            self.custom_preview = None;
            self.begin(tr("Создание сервера"));
            let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
            self.rt.spawn(async move {
                let res = custom_pack::install_server_pack(&core, &plan, &choice, &p).await.map_err(|e| format!("{e:#}"));
                n.send(Msg::ServerPackImported(res));
            });
            return;
        }
        let choice = InstallChoice {
            name: self.custom_name.trim().to_string(),
            mc_version: self.custom_mc.clone(),
            loader: self.custom_loader,
            loader_version: None,
        };
        self.custom_open = false;
        self.custom_preview = None;
        self.begin(tr("Установка сборки"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = custom_pack::install(&core, &plan, &choice, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::PackImported(res));
        });
    }

    /// Куда класть перетащенные `.jar`: по текущей вкладке — в мод/плагины сервера, в цель магазина или в сборку.
    fn jar_drop_target(&self) -> Option<(std::path::PathBuf, String)> {
        match self.tab {
            Tab::Server => {
                let s = self.selected_server()?;
                let info = s.core.info();
                let data = ferrum_core::server::data_dir(&self.core.paths, &s.id);
                if info.supports_plugins {
                    Some((data.join("plugins"), tf!("плагины сервера «{}»", s.name)))
                } else if info.supports_mods {
                    Some((data.join("mods"), tf!("моды сервера «{}»", s.name)))
                } else {
                    None
                }
            }
            Tab::Store => self.store_drop_dir(),
            _ => {
                let i = self.selected_instance()?;
                Some((instance::mods_dir(&self.core.paths, &i.id), tf!("моды сборки «{}»", i.name)))
            }
        }
    }

    /// Перетащили файл/папку: `.jar` — добавить мод/плагин (для запрещённых автором к скачиванию);
    /// архив или папка — «Загрузить свою сборку»; картинка — аватар выбранной сборки.
    pub fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        let paths: Vec<std::path::PathBuf> = dropped.iter().map(|f| f.path().to_path_buf()).collect();
        let jars: Vec<&std::path::PathBuf> = paths.iter().filter(|p| p.to_string_lossy().to_lowercase().ends_with(".jar")).collect();
        if !jars.is_empty() {
            match self.jar_drop_target() {
                Some((dir, label)) => {
                    let _ = std::fs::create_dir_all(&dir);
                    let mut n = 0;
                    for j in jars {
                        if let Some(name) = j.file_name() {
                            match std::fs::copy(j, dir.join(name)) {
                                Ok(_) => n += 1,
                                Err(e) => self.status = format!("{}: {e}", name.to_string_lossy()),
                            }
                        }
                    }
                    if n > 0 {
                        self.status = tf!("Добавлено файлов: {} → {}", n, label);
                        self.mods_for = None;
                        self.srv_content_for = None;
                        self.store_installed_for = None;
                    }
                }
                None => self.status = tr("Некуда добавить мод: выберите сборку или сервер с поддержкой модов/плагинов"),
            }
            return;
        }
        if self.tab == Tab::Store && self.store_kind == ferrum_core::store::ProjectKind::World {
            if let Some(archive) = paths.iter().find(|path| {
                path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            }).cloned() {
                let saves = match self.store_target.as_ref() {
                    Some(StoreTarget::Instance(_)) => self.store_drop_dir().map(|(dir, _)| dir),
                    _ => None,
                };
                let Some(saves) = saves else {
                    self.status = tr("Для импорта карты выберите сборку в магазине карт.").to_string();
                    return;
                };
                let name = archive.file_stem().and_then(|s| s.to_str()).unwrap_or("Карта").to_string();
                self.begin(tf!("Импорт карты «{}»", name));
                let (n, name) = (self.notifier(), name);
                self.rt.spawn(async move {
                    let res = tokio::task::spawn_blocking(move || ferrum_core::store::install_world_zip(&archive, &saves, &name))
                        .await
                        .map_err(|e| format!("{e:#}"))
                        .and_then(|result| result.map(|path| tf!("Карта установлена: {}", path.display())).map_err(|e| format!("{e:#}")));
                    n.send(Msg::TaskFinished(res));
                });
                return;
            }
        }
        for path in paths {
            if is_image_path(&path) {
                if self.tab == Tab::Settings {
                    self.cfg_draft.background_image = path.to_string_lossy().to_string();
                    self.background_texture = load_background_texture(ctx, &self.cfg_draft.background_image);
                    self.status = if self.background_texture.is_some() {
                        tr("Фон применён. Нажмите «Сохранить» в настройках, чтобы он остался после перезапуска.").to_string()
                    } else {
                        tr("Не удалось загрузить изображение фона. Проверьте формат и размер файла.").to_string()
                    };
                } else if let Some(id) = self.sel_inst.clone() {
                    self.tab = Tab::Play;
                    self.set_instance_icon(&id, &path);
                } else {
                    self.status = tr("Сначала выберите сборку или откройте «Настройки», чтобы задать фоновое изображение").to_string();
                }
                break;
            }
            if is_pack_path(&path) {
                self.tab = Tab::Play;
                self.custom_path = path.to_string_lossy().to_string();
                self.start_custom_prepare(path);
                break;
            }
        }
    }

    fn custom_server_form(&mut self, ui: &mut egui::Ui, plan: &CustomPlan) {
        ui.label(tr("Название сервера"));
        ui.text_edit_singleline(&mut self.custom_name);
        ui.horizontal(|ui| {
            ui.label("Minecraft");
            let mut list = self.mc_versions.clone();
            if !self.custom_mc.is_empty() && !list.contains(&self.custom_mc) {
                list.insert(0, self.custom_mc.clone());
            }
            egui::ComboBox::from_id_salt("custom_srv_mc").selected_text(self.custom_mc.clone()).show_ui(ui, |ui| {
                for v in &list {
                    ui.selectable_value(&mut self.custom_mc, v.clone(), v);
                }
            });
            if plan.server_hint.mc_version.is_none() && !plan.mc_confident {
                ui.colored_label(theme::WARN, tr("проверьте"));
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr("Ядро"));
            egui::ComboBox::from_id_salt("custom_srv_core").selected_text(self.custom_server_core.info().name).show_ui(ui, |ui| {
                for c in ServerCore::ALL {
                    ui.selectable_value(&mut self.custom_server_core, c, c.info().name);
                }
            });
            if plan.server_hint.core.is_none() {
                ui.colored_label(theme::WARN, tr("не определено — выберите"));
            }
        });
        ui.weak(self.custom_server_core.info().description);
        ui.label(tf!("Файлов модов: {}", plan.mod_count));
    }

    pub fn ui_custom_dialog(&mut self, ctx: &egui::Context) {
        if !self.custom_open {
            return;
        }
        let mut open = true;
        let (mut check, mut install, mut reset, mut cancel) = (false, false, false, false);
        egui::Window::new(tr("Загрузить свою сборку")).open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(580.0).show(ctx, |ui| {
            let Some(plan) = self.custom_plan.clone() else {
                ui.label(tr("Перетащите в окно лаунчера архив (.zip, .rar, .7z, .mrpack) или папку со сборкой — лаунчер сам распакует, найдёт нужные папки, определит версию и загрузчик и поставит картинку сборки на аватар."));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.custom_path).hint_text(tr("или вставьте путь к файлу / папке")).desired_width(380.0));
                    if ui.add_enabled(self.busy == 0 && !self.custom_path.trim().is_empty(), egui::Button::new(tr("Проверить"))).clicked() {
                        check = true;
                    }
                });
                if self.busy > 0 {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(self.progress.label());
                    });
                }
                if let Some(e) = &self.custom_error {
                    ui.colored_label(theme::BAD, e);
                }
                return;
            };
            let generic = plan.kind == PlanKind::Generic;
            if plan.is_server_pack {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.custom_as_server, true, tr("Поставить как локальный сервер"));
                    ui.selectable_value(&mut self.custom_as_server, false, tr("Поставить как сборку для игры"));
                });
                ui.separator();
            }
            if plan.is_server_pack && self.custom_as_server {
                self.custom_server_form(ui, &plan);
            } else {
                ui.horizontal(|ui| {
                    if let Some(t) = &self.custom_preview {
                        ui.image((t.id(), egui::vec2(96.0, 96.0)));
                    }
                    ui.vertical(|ui| {
                        ui.label(tr("Название сборки"));
                        ui.text_edit_singleline(&mut self.custom_name);
                        if generic {
                            ui.horizontal(|ui| {
                                ui.label("Minecraft");
                                let mut list = self.mc_versions.clone();
                                if !self.custom_mc.is_empty() && !list.contains(&self.custom_mc) {
                                    list.insert(0, self.custom_mc.clone());
                                }
                                egui::ComboBox::from_id_salt("custom_mc").selected_text(self.custom_mc.clone()).show_ui(ui, |ui| {
                                    for v in &list {
                                        ui.selectable_value(&mut self.custom_mc, v.clone(), v);
                                    }
                                });
                                if !plan.mc_confident {
                                    ui.colored_label(theme::WARN, tr("проверьте"));
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(tr("Загрузчик"));
                                egui::ComboBox::from_id_salt("custom_loader").selected_text(self.custom_loader.label()).show_ui(ui, |ui| {
                                    for l in Loader::ALL {
                                        ui.selectable_value(&mut self.custom_loader, l, l.label());
                                    }
                                });
                                if plan.loader.is_none() {
                                    ui.colored_label(theme::WARN, tr("не определён — выберите"));
                                }
                            });
                        } else {
                            ui.label(format!(
                                "Minecraft {} · {}",
                                plan.mc_version.clone().unwrap_or_default(),
                                plan.loader.map(|l| l.label()).unwrap_or("Vanilla")
                            ));
                        }
                        ui.label(tf!("Модов/файлов: {}", plan.mod_count));
                    });
                });
            }
            ui.separator();
            for n in &plan.notes {
                ui.label(format!("+ {n}"));
            }
            for w in &plan.warnings {
                ui.colored_label(theme::WARN, format!("! {w}"));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let can = self.busy == 0 && !self.custom_name.trim().is_empty() && (!generic || !self.custom_mc.is_empty());
                let _ = generic;
                if ui.add_enabled(can, egui::Button::new(egui::RichText::new(if plan.is_server_pack && self.custom_as_server { tr("Установить сервер") } else { tr("Установить") }).strong().color(theme::accent()))).clicked() {
                    install = true;
                }
                if ui.button(tr("Выбрать другой файл")).clicked() {
                    reset = true;
                }
                if ui.button(tr("Отмена")).clicked() {
                    cancel = true;
                }
            });
        });
        if check {
            let p = std::path::PathBuf::from(self.custom_path.trim().trim_matches('"'));
            self.start_custom_prepare(p);
        }
        if install {
            self.start_custom_install();
        }
        if reset {
            if let Some(plan) = self.custom_plan.take() {
                custom_pack::discard(&plan);
            }
            self.custom_preview = None;
        }
        if cancel || !open {
            self.close_custom();
        }
    }
}
