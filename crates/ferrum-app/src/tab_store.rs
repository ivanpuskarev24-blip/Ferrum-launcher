use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::instance;
use ferrum_core::loaders::Loader;
use ferrum_core::server::{self, ServerCore};
use ferrum_core::store::{InstallCtx, ProjectKind, SearchQuery, Source};
use std::path::PathBuf;

/// Куда ставим и что показываем в магазине для выбранной цели.
struct Dest {
    mc: String,
    loader: Loader,
    plugin_core: Option<ServerCore>,
    dir: PathBuf,
    manifest: PathBuf,
    kind: ProjectKind,
    server_only: bool,
}

impl App {
    fn target_is_server(&self) -> bool {
        matches!(self.store_target, Some(StoreTarget::Server(_)))
    }

    /// Цель установки. Для сервера: плагины (Paper/Purpur) или моды, работающие на сервере (Fabric/Forge/NeoForge);
    /// для Vanilla — None (ничего ставить нельзя).
    fn store_dest(&self) -> Option<Dest> {
        match self.store_target.as_ref()? {
            StoreTarget::Instance(id) => {
                let i = self.instances.iter().find(|i| &i.id == id)?;
                Some(Dest {
                    mc: i.mc_version.clone(),
                    loader: i.loader,
                    plugin_core: None,
                    dir: instance::mods_dir(&self.core.paths, &i.id),
                    manifest: instance::mods_manifest_path(&self.core.paths, &i.id),
                    kind: ProjectKind::Mod,
                    server_only: false,
                })
            }
            StoreTarget::Server(id) => {
                let s = self.servers.iter().find(|s| &s.id == id)?;
                let data = server::data_dir(&self.core.paths, &s.id);
                let manifest = server::server_dir(&self.core.paths, &s.id).join("ferrum-mods.json");
                if s.core.info().supports_plugins {
                    Some(Dest { mc: s.mc_version.clone(), loader: Loader::Vanilla, plugin_core: Some(s.core), dir: data.join("plugins"), manifest, kind: ProjectKind::Plugin, server_only: false })
                } else {
                    s.core.loader().map(|l| Dest { mc: s.mc_version.clone(), loader: l, plugin_core: None, dir: data.join("mods"), manifest, kind: ProjectKind::Mod, server_only: true })
                }
            }
        }
    }

    fn effective_kind(&self) -> ProjectKind {
        if !self.target_is_server() && self.store_kind == ProjectKind::Modpack {
            return ProjectKind::Modpack;
        }
        self.store_dest().map(|d| d.kind).unwrap_or(ProjectKind::Mod)
    }

    fn store_query_for(&self, offset: u32) -> Option<SearchQuery> {
        let text = self.store_query.trim().to_string();
        if self.effective_kind() == ProjectKind::Modpack {
            return Some(SearchQuery { text, mc_version: None, loader: None, kind: ProjectKind::Modpack, offset, limit: 20, plugin_core: None, server_only: false });
        }
        let d = self.store_dest()?;
        Some(SearchQuery {
            text,
            mc_version: Some(d.mc),
            loader: if d.plugin_core.is_some() { None } else { Some(d.loader) },
            kind: d.kind,
            offset,
            limit: 20,
            plugin_core: d.plugin_core,
            server_only: d.server_only,
        })
    }

    fn store_search(&mut self, append: bool) {
        let offset = if append { self.store_results.len() as u32 } else { 0 };
        let Some(q) = self.store_query_for(offset) else {
            self.status = "Для этого ядра нет ни модов, ни плагинов".into();
            return;
        };
        let (store, source, n) = (self.core.store(), self.store_source, self.notifier());
        self.store_loading = true;
        self.rt.spawn(async move {
            let res = store.search(source, &q).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreResults { append, res });
        });
    }

    fn store_install(&mut self, project_id: String) {
        let Some(d) = self.store_dest() else {
            self.status = "Выберите сборку или сервер, куда ставить".into();
            return;
        };
        self.begin("Установка");
        let (store, source, p, n) = (self.core.store(), self.store_source, self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let ctx = InstallCtx { mc_version: &d.mc, loader: d.loader, mods_dir: &d.dir, manifest_path: &d.manifest, plugin_core: d.plugin_core };
            let res = store.install_mod(source, &project_id, &ctx, true, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreInstalled(res));
        });
    }

    fn store_install_pack(&mut self, project_id: String) {
        self.begin("Установка сборки");
        let (core, source, p, n) = (self.core.clone(), self.store_source, self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = ferrum_core::modpack::install_from_store(&core, source, &project_id, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::PackImported(res));
        });
    }

    fn target_label(&self) -> String {
        match &self.store_target {
            Some(StoreTarget::Instance(id)) => self
                .instances
                .iter()
                .find(|i| &i.id == id)
                .map(|i| format!("Сборка: {} ({} {})", i.name, i.loader.label(), i.mc_version))
                .unwrap_or_default(),
            Some(StoreTarget::Server(id)) => self
                .servers
                .iter()
                .find(|s| &s.id == id)
                .map(|s| format!("Сервер: {} ({} {})", s.name, s.core.info().name, s.mc_version))
                .unwrap_or_default(),
            None => "— нет сборок и серверов —".into(),
        }
    }

    pub fn ui_store(&mut self, ui: &mut egui::Ui) {
        ui.heading("Магазин");
        if !self.target_is_server() {
            ui.horizontal(|ui| {
                for k in [ProjectKind::Mod, ProjectKind::Modpack] {
                    if ui.selectable_value(&mut self.store_kind, k, k.label()).clicked() {
                        self.store_results.clear();
                        self.store_total = 0;
                    }
                }
            });
        }
        let kind = self.effective_kind();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.store_source, Source::Modrinth, "Modrinth");
            ui.selectable_value(&mut self.store_source, Source::CurseForge, "CurseForge");
            if kind != ProjectKind::Modpack {
                ui.separator();
                ui.label("Ставить в:");
                let before = self.store_target.clone();
                egui::ComboBox::from_id_salt("store_target").selected_text(self.target_label()).show_ui(ui, |ui| {
                    for i in &self.instances {
                        ui.selectable_value(
                            &mut self.store_target,
                            Some(StoreTarget::Instance(i.id.clone())),
                            format!("Сборка: {} ({} {})", i.name, i.loader.label(), i.mc_version),
                        );
                    }
                    for s in &self.servers {
                        ui.selectable_value(
                            &mut self.store_target,
                            Some(StoreTarget::Server(s.id.clone())),
                            format!("Сервер: {} ({} {})", s.name, s.core.info().name, s.mc_version),
                        );
                    }
                });
                if before != self.store_target {
                    self.store_results.clear();
                    self.store_total = 0;
                }
            }
        });

        // что именно покажем для выбранной цели
        if self.target_is_server() {
            match self.store_dest() {
                None => {
                    ui.colored_label(theme::WARN, "У этого сервера ядро Vanilla — моды и плагины на него не ставятся. Создайте сервер с ядром Paper, Purpur, Fabric, Forge или NeoForge.");
                    return;
                }
                Some(d) => {
                    let what = if d.kind == ProjectKind::Plugin { "плагины" } else { "моды, работающие на сервере" };
                    ui.small(format!("Показываются только {what}, подходящие для этого сервера (Minecraft {}).", d.mc));
                }
            }
        } else if kind == ProjectKind::Mod {
            ui.small("Список фильтруется по версии и загрузчику выбранной сборки. Обязательные зависимости ставятся автоматически.");
        } else {
            ui.small("Сборка устанавливается как новая сборка: игра, загрузчик, моды и конфиги.");
        }
        if self.store_source == Source::CurseForge && self.core.config.curseforge_api_key.trim().is_empty() {
            ui.colored_label(theme::WARN, "Для CurseForge нужен бесплатный API-ключ (console.curseforge.com) — вставьте его в «Настройках».");
        }
        let mut go = false;
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.store_query).hint_text("Поиск…").desired_width(360.0));
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            if ui.add_enabled(!self.store_loading, egui::Button::new("Найти")).clicked() {
                go = true;
            }
            if self.store_loading {
                ui.spinner();
            }
        });
        if go {
            self.store_search(false);
        }
        ui.separator();

        let dest_ok = self.store_dest().is_some();
        let show_sides = kind == ProjectKind::Mod && !self.target_is_server();
        let mut install: Option<String> = None;
        let mut install_pack: Option<String> = None;
        let mut more = false;
        let results = self.store_results.clone();
        egui::ScrollArea::vertical().id_salt("store_scroll").show(ui, |ui| {
            for p in &results {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&p.title).strong());
                        ui.weak(format!("{} · {} загрузок", p.author, p.downloads));
                        if show_sides {
                            let cs = p.client_side.as_deref().unwrap_or("");
                            let ss = p.server_side.as_deref().unwrap_or("");
                            if ss == "unsupported" {
                                ui.colored_label(theme::WARN, "только клиент");
                            } else if cs == "unsupported" {
                                ui.colored_label(theme::ACCENT, "только сервер");
                            }
                        }
                    });
                    ui.label(&p.description);
                    ui.horizontal(|ui| {
                        if kind == ProjectKind::Modpack {
                            if ui.add_enabled(self.busy == 0, egui::Button::new("Установить сборку")).clicked() {
                                install_pack = Some(p.id.clone());
                            }
                        } else {
                            let can = self.busy == 0 && dest_ok && p.allow_distribution;
                            if ui.add_enabled(can, egui::Button::new("Установить")).clicked() {
                                install = Some(p.id.clone());
                            }
                        }
                        ui.hyperlink_to("Страница", &p.page_url);
                        if !p.allow_distribution {
                            ui.colored_label(theme::WARN, "автор запретил установку из лаунчеров — только вручную");
                        }
                    });
                });
            }
            if !results.is_empty() && (results.len() as u64) < self.store_total && ui.button("Показать ещё").clicked() {
                more = true;
            }
        });
        if let Some(id) = install {
            self.store_install(id);
        }
        if let Some(id) = install_pack {
            self.store_install_pack(id);
        }
        if more {
            self.store_search(true);
        }
    }
}
