use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::instance;
use ferrum_core::loaders::Loader;
use ferrum_core::mods::manifest::ModsManifest;
use ferrum_core::mods::scan;
use ferrum_core::server::{self, ServerCore};
use ferrum_core::store::installed::{find_installed, index_mods, index_plugins};
use ferrum_core::store::{InstallCtx, ProjectKind, SearchQuery, SortBy, Source, StoreFile, StoreProject};
use std::path::PathBuf;

/// Куда ставим и что показываем в магазине для выбранной цели.
#[derive(Clone)]
struct Dest {
    mc: String,
    loader: Loader,
    plugin_core: Option<ServerCore>,
    dir: PathBuf,
    manifest: PathBuf,
    kind: ProjectKind,
    server_only: bool,
}

enum CardAction {
    None,
    Install(String),
    InstallPack(String),
    SearchModrinth(String),
    Details(StoreProject),
}

/// Обрезка описания для карточки (по символам, с многоточием).
fn short(text: &str, max: usize) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        one_line.chars().take(max).collect::<String>() + "…"
    }
}

fn source_label(id: &str) -> &'static str {
    if id == "curseforge" {
        "CurseForge"
    } else {
        "Modrinth"
    }
}

#[allow(clippy::too_many_arguments)]
/// Состояние превью карточки.
#[derive(Clone)]
pub enum Preview {
    /// У проекта нет картинки.
    None,
    /// Место зарезервировано, картинки нет (выравнивание плиток).
    Blank,
    Loading,
    Ready(egui::TextureId, egui::Vec2),
}

/// Картинка, обрезанная по центру под нужный размер (без искажения пропорций).
fn cover_image(ui: &mut egui::Ui, id: egui::TextureId, tex: egui::Vec2, size: egui::Vec2) -> egui::Response {
    let ta = size.x / size.y;
    let sa = tex.x / tex.y.max(1.0);
    let uv = if sa > ta {
        let w = ta / sa;
        egui::Rect::from_min_max(egui::pos2((1.0 - w) / 2.0, 0.0), egui::pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = sa / ta;
        egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - h) / 2.0), egui::pos2(1.0, (1.0 + h) / 2.0))
    };
    ui.add(egui::Image::new((id, size)).uv(uv).corner_radius(6.0).sense(egui::Sense::click()))
}

fn placeholder(ui: &mut egui::Ui, size: egui::Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    ui.painter().rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
    resp
}

fn show_preview(ui: &mut egui::Ui, pv: &Preview, size: egui::Vec2, title: &str) {
    match pv {
        Preview::None => {}
        Preview::Loading => {
            placeholder(ui, size);
        }
        Preview::Blank => {
            // у проекта нет скриншота: плашка с крупной первой буквой
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            ui.painter().rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
            let letter = title.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(44.0), theme::accent().gamma_multiply(0.35));
        }
        Preview::Ready(id, tex) => {
            cover_image(ui, *id, *tex, size);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn card_body(
    ui: &mut egui::Ui,
    p: &StoreProject,
    tiles: bool,
    icon: Option<egui::TextureHandle>,
    preview: Preview,
    installed: Option<(String, Option<String>, bool)>,
    kind: ProjectKind,
    show_sides: bool,
    idle: bool,
    dest_ok: bool,
) -> CardAction {
    if matches!(preview, Preview::None) {
        return card_content(ui, p, tiles, icon, installed, kind, show_sides, idle, dest_ok);
    }
    if tiles {
        show_preview(ui, &preview, egui::vec2(252.0, 110.0), &p.title);
        ui.add_space(4.0);
        return card_content(ui, p, tiles, icon, installed, kind, show_sides, idle, dest_ok);
    }
    // список: небольшое превью справа от текста
    let total = ui.available_width();
    ui.horizontal_top(|ui| {
        let w = (total - 164.0).max(220.0);
        let a = ui
            .allocate_ui_with_layout(egui::vec2(w, 10.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_width(w);
                ui.set_max_width(w);
                card_content(ui, p, tiles, icon, installed, kind, show_sides, idle, dest_ok)
            })
            .inner;
        show_preview(ui, &preview, egui::vec2(144.0, 81.0), &p.title);
        a
    })
    .inner
}

#[allow(clippy::too_many_arguments)]
fn card_content(
    ui: &mut egui::Ui,
    p: &StoreProject,
    tiles: bool,
    icon: Option<egui::TextureHandle>,
    installed: Option<(String, Option<String>, bool)>,
    kind: ProjectKind,
    show_sides: bool,
    idle: bool,
    dest_ok: bool,
) -> CardAction {
    let mut action = CardAction::None;
    let size = if tiles { 56.0 } else { 40.0 };
    ui.horizontal(|ui| {
        match &icon {
            Some(t) => {
                ui.image((t.id(), egui::vec2(size, size)));
            }
            None => letter_box(ui, &p.title, size),
        }
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(&p.title).strong());
            ui.weak(tf!("{} · {} загрузок", p.author, fmt_downloads(p.downloads)));
            if show_sides {
                let cs = p.client_side.as_deref().unwrap_or("");
                let ss = p.server_side.as_deref().unwrap_or("");
                if ss == "unsupported" {
                    ui.colored_label(theme::WARN, tr("только клиент"));
                } else if cs == "unsupported" {
                    ui.colored_label(theme::accent(), tr("только сервер"));
                }
            }
        });
    });
    ui.label(short(&p.description, if tiles { 120 } else { 240 }));
    ui.horizontal_wrapped(|ui| {
        if kind == ProjectKind::Modpack {
            if ui.add_enabled(idle, egui::Button::new(tr("Установить сборку"))).clicked() {
                action = CardAction::InstallPack(p.id.clone());
            }
        } else if let Some((file, src, same)) = &installed {
            let text = if *same {
                tr("Установлено").to_string()
            } else {
                match src {
                    Some(s) => tf!("Уже установлено (из {})", source_label(s)),
                    None => tr("Уже установлено").to_string(),
                }
            };
            ui.colored_label(theme::OK, text).on_hover_text(file);
        } else if !p.allow_distribution {
            ui.colored_label(theme::WARN, tr("автор запретил установку из лаунчеров"));
            if p.source == Source::CurseForge && ui.button(tr("Искать на Modrinth")).clicked() {
                action = CardAction::SearchModrinth(p.title.clone());
            }
            ui.small(tr("Можно скачать файл на сайте вручную и перетащить .jar в окно лаунчера."));
        } else if ui.add_enabled(idle && dest_ok, egui::Button::new(if kind == ProjectKind::World { tr("Установить карту") } else { tr("Установить") })).clicked() {
            action = CardAction::Install(p.id.clone());
        }
        if ui.button(tr("Подробнее")).clicked() {
            action = CardAction::Details(p.clone());
        }
        ui.hyperlink_to(tr("Страница"), &p.page_url);
    });
    action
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
                // ресурспаки и шейдеры не зависят от загрузчика и лежат в своих папках
                let kind = match self.store_kind {
                    ProjectKind::ResourcePack | ProjectKind::Shader | ProjectKind::World => self.store_kind,
                    _ => ProjectKind::Mod,
                };
                Some(Dest {
                    mc: i.mc_version.clone(),
                    loader: if kind == ProjectKind::Mod { i.loader } else { Loader::Vanilla },
                    plugin_core: None,
                    dir: instance::content_dir(&self.core.paths, &i.id, kind),
                    manifest: instance::content_manifest_path(&self.core.paths, &i.id, kind),
                    kind,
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

    /// Папка цели магазина — для перетаскивания `.jar` на вкладке «Магазин».
    pub fn store_drop_dir(&self) -> Option<(PathBuf, String)> {
        self.store_dest().map(|d| (d.dir, self.target_label()))
    }

    fn effective_kind(&self) -> ProjectKind {
        if !self.target_is_server() && self.store_kind == ProjectKind::Modpack {
            return ProjectKind::Modpack;
        }
        match self.store_dest() {
            Some(d) => d.kind,
            None if self.store_target.is_none() => self.store_kind, // режим просмотра без сборки
            None => ProjectKind::Mod,
        }
    }

    fn store_query_for(&self, offset: u32) -> Option<SearchQuery> {
        let text = self.store_query.trim().to_string();
        let (sort, categories, categories_any) = (self.store_sort, self.store_cat_sel.clone(), self.store_cat_any);
        let manual_mc = Some(self.store_manual_mc.clone()).filter(|s| !s.is_empty());
        if self.effective_kind() == ProjectKind::Modpack {
            return Some(SearchQuery {
                text,
                mc_version: manual_mc,
                loader: self.store_manual_loader,
                kind: ProjectKind::Modpack,
                offset,
                limit: 20,
                plugin_core: None,
                server_only: false,
                sort,
                categories,
                categories_any,
            });
        }
        let Some(d) = self.store_dest() else {
            // Просмотр без выбранной сборки: каталог целиком, фильтры (версия игры, загрузчик) — вручную.
            if self.store_target.is_some() {
                return None;
            }
            let kind = match self.store_kind {
                ProjectKind::ResourcePack | ProjectKind::Shader | ProjectKind::World => self.store_kind,
                _ => ProjectKind::Mod,
            };
            return Some(SearchQuery {
                text,
                mc_version: manual_mc,
                loader: if kind == ProjectKind::Mod { self.store_manual_loader } else { None },
                kind,
                offset,
                limit: 20,
                plugin_core: None,
                server_only: false,
                sort,
                categories,
                categories_any,
            });
        };
        let filter = self.store_filter;
        Some(SearchQuery {
            text,
            mc_version: if filter { Some(d.mc) } else { manual_mc },
            loader: if d.plugin_core.is_some() || matches!(d.kind, ProjectKind::ResourcePack | ProjectKind::Shader | ProjectKind::World) {
                None
            } else if filter {
                Some(d.loader)
            } else {
                self.store_manual_loader
            },
            kind: d.kind,
            offset,
            limit: 20,
            plugin_core: d.plugin_core,
            server_only: d.server_only,
            sort,
            categories,
            categories_any,
        })
    }

    fn store_search(&mut self, append: bool) {
        let offset = if append { self.store_results.len() as u32 } else { 0 };
        let Some(q) = self.store_query_for(offset) else {
            self.status = tr("Для этого ядра нет ни модов, ни плагинов");
            return;
        };
        let (store, source, n, gen) = (self.core.store(), self.store_source, self.notifier(), self.store_gen);
        self.store_loading = true;
        self.rt.spawn(async move {
            let res = store.search(source, &q).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreResults { append, gen, res });
        });
    }

    /// Список категорий для фильтра (один раз на источник и тип проектов).
    fn ensure_categories(&mut self, kind: ProjectKind) {
        let key = (self.store_source, kind);
        if self.store_cat_requested.contains(&key) || (key.0 == Source::CurseForge && !self.core.store().has_curseforge()) {
            return;
        }
        self.store_cat_requested.insert(key);
        let (store, n) = (self.core.store(), self.notifier());
        self.rt.spawn(async move {
            let res = store.categories(key.0, kind).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreCategories { source: key.0, kind, res });
        });
    }

    /// Открывает карточку проекта: описание и список версий грузятся в фоне.
    pub fn open_detail(&mut self, p: StoreProject, kind: ProjectKind) {
        let (store, n) = (self.core.store(), self.notifier());
        let (source, id) = (p.source, p.id.clone());
        let plugin_core = self.store_dest().and_then(|d| d.plugin_core);
        {
            let (store, n, id) = (store.clone(), n.clone(), id.clone());
            self.rt.spawn(async move {
                let res = store.description(source, &id).await.map_err(|e| format!("{e:#}"));
                n.send(Msg::DetailBody { source, id, res });
            });
        }
        self.rt.spawn(async move {
            let res = store.files_ex(source, &id, None, None, plugin_core).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::DetailFiles { source, id, res });
        });
        self.store_detail = Some(Detail { project: p, kind, tab: 0, body: None, files: None, only_matching: true, translated: None, translating: false, show_translated: false, viewing: None });
    }

    fn store_install_file(&mut self, f: StoreFile) {
        let Some(d) = self.store_dest() else {
            self.status = tr("Выберите сборку, куда ставить карту");
            return;
        };
        if d.kind == ProjectKind::World {
            let world_name = self.store_detail.as_ref()
                .map(|detail| detail.project.title.clone())
                .unwrap_or_else(|| f.file_name.clone());
            self.begin(tr("Установка карты"));
            let (store, p, n, cache) = (self.core.store(), self.progress.clone(), self.notifier(), self.core.paths.cache_dir());
            self.rt.spawn(async move {
                let res = store.install_world_file(&f, &world_name, &d.dir, &cache, &p)
                    .await
                    .map(|path| tf!("Карта установлена: {}", path.display()))
                    .map_err(|e| format!("{e:#}"));
                n.send(Msg::TaskFinished(res));
            });
            return;
        }
        self.begin(tr("Установка"));
        let (store, p, n) = (self.core.store(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let ctx = InstallCtx { mc_version: &d.mc, loader: d.loader, mods_dir: &d.dir, manifest_path: &d.manifest, plugin_core: d.plugin_core, kind: d.kind };
            let res = store.install_mod_file(&f, &ctx, true, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreInstalled(res));
        });
    }

    fn store_install_pack_file(&mut self, f: StoreFile) {
        self.begin(tr("Установка сборки"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = ferrum_core::modpack::install_from_store_version(&core, f.source, &f.project_id, Some(&f), &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::PackImported(res));
        });
    }

    fn store_install(&mut self, project_id: String) {
        let Some(d) = self.store_dest() else {
            self.status = tr("Выберите сборку, куда ставить карту");
            return;
        };
        if d.kind == ProjectKind::World {
            let world_name = self.store_results.iter()
                .find(|item| item.id == project_id)
                .map(|item| item.title.clone())
                .unwrap_or_else(|| tr("Карта"));
            self.begin(tr("Установка карты"));
            let (store, source, p, n, cache) = (self.core.store(), self.store_source, self.progress.clone(), self.notifier(), self.core.paths.cache_dir());
            self.rt.spawn(async move {
                let res = store.install_world_project(source, &project_id, &world_name, &d.mc, &d.dir, &cache, &p)
                    .await
                    .map(|path| tf!("Карта установлена: {}", path.display()))
                    .map_err(|e| format!("{e:#}"));
                n.send(Msg::TaskFinished(res));
            });
            return;
        }
        self.begin(tr("Установка"));
        let (store, source, p, n) = (self.core.store(), self.store_source, self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let ctx = InstallCtx { mc_version: &d.mc, loader: d.loader, mods_dir: &d.dir, manifest_path: &d.manifest, plugin_core: d.plugin_core, kind: d.kind };
            let res = store.install_mod(source, &project_id, &ctx, true, &p).await.map_err(|e| format!("{e:#}"));
            n.send(Msg::StoreInstalled(res));
        });
    }

    fn store_install_pack(&mut self, project_id: String) {
        self.begin(tr("Установка сборки"));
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
                .map(|i| tf!("Сборка: {} ({} {})", i.name, i.loader.label(), i.mc_version))
                .unwrap_or_default(),
            Some(StoreTarget::Server(id)) => self
                .servers
                .iter()
                .find(|s| &s.id == id)
                .map(|s| tf!("Сервер: {} ({} {})", s.name, s.core.info().name, s.mc_version))
                .unwrap_or_default(),
            None if self.store_browse_only || !self.instances.is_empty() || !self.servers.is_empty() => tr("Без сборки — просто просмотр").into(),
            None => tr("— нет сборок и серверов —").into(),
        }
    }

    /// Что уже лежит в папке цели (для скрытия «Установить» у установленного, в т. ч. из другого магазина).
    fn ensure_installed_index(&mut self) {
        if matches!(self.effective_kind(), ProjectKind::Modpack | ProjectKind::World) || self.store_installed_for == self.store_target {
            return;
        }
        self.store_installed_for = self.store_target.clone();
        let Some(d) = self.store_dest() else {
            self.store_installed.clear();
            return;
        };
        let (n, target) = (self.notifier(), self.store_target.clone());
        self.rt.spawn_blocking(move || {
            let manifest = ModsManifest::load(&d.manifest);
            let entries = if d.plugin_core.is_some() {
                index_plugins(&scan::scan_plugin_dir(&d.dir), &manifest)
            } else {
                index_mods(&scan::scan_dir(&d.dir), &manifest)
            };
            n.send(Msg::InstalledIndex { target, entries });
        });
    }

    /// Значок проекта: скачивается один раз в фоне, пока нет — буква-заглушка.
    /// Картинка из кэша; при первом обращении грузится в фоне (`side` — размер по большей стороне).
    fn image_tex(&mut self, key: &str, url: &str, side: u32, max_bytes: usize) -> Option<(egui::TextureId, egui::Vec2)> {
        if let Some(t) = self.desc_images.get(key) {
            return t.as_ref().map(|t| (t.id(), t.size_vec2()));
        }
        if self.desc_failed.contains(key) {
            return None;
        }
        self.desc_images.insert(key.to_string(), None);
        let (http, n, u, k) = (self.core.http.clone(), self.notifier(), url.to_string(), key.to_string());
        self.rt.spawn(async move {
            let img = ferrum_core::store::fetch_image(&http, &u, side, max_bytes).await;
            n.send(Msg::DescImage { key: k, img });
        });
        None
    }

    /// Картинка внутри описания проекта.
    fn desc_image(&mut self, url: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        self.image_tex(url, url, 720, 8_000_000)
    }

    /// Превью для списка/плиток и миниатюры галереи.
    fn preview_tex(&mut self, url: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        self.image_tex(&format!("p:{url}"), url, 420, 8_000_000)
    }

    /// Скриншот в большом размере (просмотр в галерее).
    fn full_tex(&mut self, url: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        self.image_tex(&format!("f:{url}"), url, 1280, 16_000_000)
    }

    fn image_failed(&self, key: &str) -> bool {
        self.desc_failed.contains(key)
    }

    /// Превью карточки: грузится только когда карточка попала на экран.
    fn card_preview(&mut self, ui: &egui::Ui, p: &StoreProject, tiles: bool) -> Preview {
        let Some(url) = p.preview_url.as_deref() else { return Preview::None };
        if self.image_failed(&format!("p:{url}")) {
            return Preview::None;
        }
        let h = if tiles { 340.0 } else { 120.0 };
        let rect = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(ui.available_width().min(300.0), h));
        if !ui.is_rect_visible(rect) {
            return Preview::Loading;
        }
        match self.preview_tex(url) {
            Some((id, size)) => Preview::Ready(id, size),
            None => Preview::Loading,
        }
    }

    fn store_icon(&mut self, url: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.store_icons.get(url) {
            return t.clone();
        }
        self.store_icons.insert(url.to_string(), None);
        let (http, n, u) = (self.core.http.clone(), self.notifier(), url.to_string());
        self.rt.spawn(async move {
            let img = ferrum_core::store::fetch_thumbnail(&http, &u).await;
            n.send(Msg::StoreIcon { url: u, img });
        });
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn store_card(&mut self, ui: &mut egui::Ui, p: &StoreProject, tiles: bool, kind: ProjectKind, show_sides: bool, dest_ok: bool) -> CardAction {
        let installed = if matches!(kind, ProjectKind::Modpack | ProjectKind::World) {
            None
        } else {
            find_installed(p, &self.store_installed).map(|(e, same)| (e.file_name.clone(), e.source.clone(), same))
        };
        let icon = p.icon_url.clone().and_then(|u| self.store_icon(&u));
        let idle = self.busy == 0;
        let frame = egui::Frame::group(ui.style());
        let mut preview = self.card_preview(ui, p, tiles);
        if tiles && matches!(preview, Preview::None) && self.store_results.iter().any(|r| r.preview_url.is_some()) {
            preview = Preview::Blank; // одинаковая высота плиток в ряду
        }
        if tiles {
            let h = if matches!(preview, Preview::None) { 205.0 } else { 205.0 + 118.0 };
            ui.allocate_ui_with_layout(egui::vec2(276.0, h), egui::Layout::top_down(egui::Align::Min), |ui| {
                frame
                    .show(ui, |ui| {
                        ui.set_min_size(egui::vec2(252.0, 176.0));
                        ui.set_max_width(252.0);
                        card_body(ui, p, true, icon, preview, installed, kind, show_sides, idle, dest_ok)
                    })
                    .inner
            })
            .inner
        } else {
            frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    card_body(ui, p, false, icon, preview, installed, kind, show_sides, idle, dest_ok)
                })
                .inner
        }
    }

    pub fn ui_store(&mut self, ui: &mut egui::Ui) {
        if self.store_detail.is_some() {
            self.ui_store_detail(ui);
            return;
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if !self.target_is_server() {
                    for k in ProjectKind::ALL {
                        if ui.selectable_value(&mut self.store_kind, k, tr(k.label())).clicked() {
                            self.clear_store_results();
                        }
                    }
                    ui.separator();
                }
                ui.label(tr("Вид:"));
                let mut tiles = self.core.config.store_tiles;
                ui.selectable_value(&mut tiles, false, tr("Список"));
                ui.selectable_value(&mut tiles, true, tr("Плитки"));
                if tiles != self.core.config.store_tiles {
                    self.core.config.store_tiles = tiles;
                    self.cfg_draft.store_tiles = tiles;
                    let _ = self.core.config.save(&self.core.paths);
                }
            });
        });
        let kind = self.effective_kind();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(tr("Источник")).strong());
                let before_src = self.store_source;
                ui.selectable_value(&mut self.store_source, Source::Modrinth, "Modrinth");
                ui.selectable_value(&mut self.store_source, Source::CurseForge, "CurseForge");
                if before_src != self.store_source {
                    self.store_cat_sel.clear(); // у источников разные категории
                    self.clear_store_results();
                }
                if kind != ProjectKind::Modpack {
                    ui.separator();
                    ui.label(tr("Ставить в:"));
                    let before = self.store_target.clone();
                    egui::ComboBox::from_id_salt("store_target").selected_text(self.target_label()).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.store_target, None, tr("Без сборки — просто просмотр"));
                        for i in &self.instances {
                            ui.selectable_value(
                                &mut self.store_target,
                                Some(StoreTarget::Instance(i.id.clone())),
                                tf!("Сборка: {} ({} {})", i.name, i.loader.label(), i.mc_version),
                            );
                        }
                        for s in &self.servers {
                            ui.selectable_value(
                                &mut self.store_target,
                                Some(StoreTarget::Server(s.id.clone())),
                                tf!("Сервер: {} ({} {})", s.name, s.core.info().name, s.mc_version),
                            );
                        }
                    });
                    if before != self.store_target {
                        self.store_browse_only = self.store_target.is_none();
                        self.clear_store_results();
                    }
                }
            });
        });
        if kind == ProjectKind::World && self.store_source == Source::Modrinth {
            ui.small(tr("На Modrinth карты публикуются как Modpack с обязательной зависимостью Better Worlds; обычные сборки отфильтрованы."));
        } else if kind == ProjectKind::World && self.store_source == Source::CurseForge {
            ui.small(tr("На CurseForge используется отдельная категория Minecraft Worlds."));
        }

        if self.target_is_server() {
            match self.store_dest() {
                None => {
                    ui.colored_label(theme::WARN, tr("У этого сервера ядро Vanilla — моды и плагины на него не ставятся. Создайте сервер с ядром Paper, Purpur, Fabric, Forge или NeoForge."));
                    return;
                }
                Some(d) => {
                    let what = if d.kind == ProjectKind::Plugin { tr("плагины") } else { tr("моды, работающие на сервере") };
                    ui.small(tf!("Показываются только {}, подходящие для этого сервера (Minecraft {}).", what, d.mc));
                }
            }
        } else if kind == ProjectKind::World && self.store_target.is_none() {
            ui.small(tr("Просмотр карт без сборки. Чтобы установить мир, выберите сборку выше."));
        } else if kind == ProjectKind::World {
            ui.small(tr("Карты распаковываются в папку saves выбранной сборки. Существующие миры не перезаписываются."));
        } else if self.store_target.is_none() && kind != ProjectKind::Modpack {
            ui.small(tr("Просмотр без сборки: показан весь каталог. Чтобы установить мод, выберите сборку или сервер выше."));
        } else if kind == ProjectKind::Mod {
            ui.small(tr("Список фильтруется по версии и загрузчику выбранной сборки. Обязательные зависимости ставятся автоматически."));
        } else {
            ui.small(tr("Сборка устанавливается как новая сборка: игра, загрузчик, моды и конфиги."));
        }
        if self.store_source == Source::CurseForge && self.core.config.curseforge_key().is_empty() {
            ui.colored_label(theme::WARN, tr("Для CurseForge нужен бесплатный API-ключ (console.curseforge.com) — вставьте его в «Настройках»."));
        }
        let mut changed = false;
        if kind != ProjectKind::Modpack && self.store_target.is_some() {
            let label = if kind == ProjectKind::World {
                tr("Только подходящие по версии Minecraft")
            } else {
                tr("Только подходящие выбранной цели (версия игры и загрузчик)")
            };
            changed |= ui.checkbox(&mut self.store_filter, label).changed();
        }
        let cats = self.store_categories.get(&(self.store_source, kind)).cloned().unwrap_or_default();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
            ui.label(tr("Сортировка:"));
            egui::ComboBox::from_id_salt("store_sort").selected_text(tr(self.store_sort.label())).show_ui(ui, |ui| {
                for s in SortBy::ALL {
                    changed |= ui.selectable_value(&mut self.store_sort, s, tr(s.label())).changed();
                }
            });
            if !cats.is_empty() {
                ui.label(tr("Категория:"));
                let sel = match self.store_cat_sel.len() {
                    0 => tr("Все"),
                    1 => cats.iter().find(|c| c.id == self.store_cat_sel[0]).map(|c| c.name.clone()).unwrap_or_else(|| tr("Все")),
                    n => tf!("Выбрано: {}", n),
                };
                egui::ComboBox::from_id_salt("store_cat")
                    .selected_text(sel)
                    .height(360.0)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show_ui(ui, |ui| {
                        if ui.button(tr("Сбросить")).clicked() && !self.store_cat_sel.is_empty() {
                            self.store_cat_sel.clear();
                            changed = true;
                        }
                        for c in &cats {
                            let mut on = self.store_cat_sel.contains(&c.id);
                            if ui.checkbox(&mut on, &c.name).changed() {
                                if on {
                                    self.store_cat_sel.push(c.id.clone());
                                } else {
                                    self.store_cat_sel.retain(|x| x != &c.id);
                                }
                                changed = true;
                            }
                        }
                    });
                if self.store_cat_sel.len() > 1 {
                    changed |= ui.selectable_value(&mut self.store_cat_any, false, tr("Все выбранные")).changed();
                    changed |= ui.selectable_value(&mut self.store_cat_any, true, tr("Любая из выбранных")).changed();
                }
            }
            });
        });
        let loaderless = matches!(kind, ProjectKind::ResourcePack | ProjectKind::Shader | ProjectKind::World);
        if kind == ProjectKind::Modpack || ((!self.store_filter || self.store_target.is_none()) && !self.target_is_server() && (!loaderless || kind == ProjectKind::World)) {
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Версия игры:"));
                let mc_text = if self.store_manual_mc.is_empty() { tr("Любая").to_string() } else { self.store_manual_mc.clone() };
                egui::ComboBox::from_id_salt("store_mc").selected_text(mc_text).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut self.store_manual_mc, String::new(), tr("Любая")).changed();
                    for v in &self.mc_versions {
                        changed |= ui.selectable_value(&mut self.store_manual_mc, v.clone(), v).changed();
                    }
                });
                if !loaderless {
                    ui.label(tr("Загрузчик:"));
                    egui::ComboBox::from_id_salt("store_ld")
                        .selected_text(self.store_manual_loader.map(|l| l.label().to_string()).unwrap_or_else(|| tr("Любой")))
                        .show_ui(ui, |ui| {
                            changed |= ui.selectable_value(&mut self.store_manual_loader, None, tr("Любой")).changed();
                            for l in [Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge] {
                                changed |= ui.selectable_value(&mut self.store_manual_loader, Some(l), l.label()).changed();
                            }
                        });
                }
            });
        }
        if changed {
            self.clear_store_results();
        }
        self.ensure_categories(kind);
        // при открытии вкладки и после смены фильтров сразу показываем выдачу (популярное), а не пустой экран
        if !self.store_searched && !self.store_loading && self.store_error.is_none() && !self.store_auto_done {
            self.store_auto_done = true;
            self.store_search(false);
        }
        let mut go = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("⌕").size(18.0).color(theme::accent()));
                let r = ui.add(egui::TextEdit::singleline(&mut self.store_query)
                    .hint_text(tr("Поиск… — результаты обновляются при вводе"))
                    .desired_width(ui.available_width()));
                if r.changed() {
                    self.clear_store_results();
                    self.store_auto_done = true;
                    self.store_search_due = Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) { go = true; }
                if self.store_loading { ui.spinner(); }
            });
        });
        if go {
            self.store_search_due = None;
            self.store_search(false);
        } else if let Some(due) = self.store_search_due {
            if std::time::Instant::now() >= due && !self.store_loading {
                self.store_search_due = None;
                self.store_search(false);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
            }
        }
        ui.separator();
        if let Some(e) = &self.store_error {
            ui.colored_label(theme::BAD, tf!("Ошибка поиска: {}", e));
        } else if self.store_searched && self.store_results.is_empty() {
            ui.colored_label(
                theme::WARN,
                tr("Ничего не найдено. Попробуйте другой запрос или снимите галочку «Только подходящие…» — возможно, под версию этой цели ещё нет проектов."),
            );
        }

        self.ensure_installed_index();
        let dest_ok = self.store_dest().is_some();
        let show_sides = kind == ProjectKind::Mod && !self.target_is_server();
        let tiles = self.core.config.store_tiles;
        let mut action = CardAction::None;
        let mut more = false;
        let results = self.store_results.clone();
        egui::ScrollArea::vertical().id_salt("store_scroll").show(ui, |ui| {
            if tiles {
                let cols = ((ui.available_width() / 284.0).floor() as usize).max(1);
                for chunk in results.chunks(cols) {
                    ui.horizontal_top(|ui| {
                        for p in chunk {
                            let a = self.store_card(ui, p, true, kind, show_sides, dest_ok);
                            if !matches!(a, CardAction::None) {
                                action = a;
                            }
                        }
                    });
                }
            } else {
                for p in &results {
                    let a = self.store_card(ui, p, false, kind, show_sides, dest_ok);
                    if !matches!(a, CardAction::None) {
                        action = a;
                    }
                }
            }
            if !results.is_empty() && (results.len() as u64) < self.store_total && ui.button(tr("Показать ещё")).clicked() {
                more = true;
            }
        });
        match action {
            CardAction::Install(id) => self.store_install(id),
            CardAction::InstallPack(id) => self.store_install_pack(id),
            CardAction::SearchModrinth(title) => {
                self.store_source = Source::Modrinth;
                self.store_query = title;
                self.clear_store_results();
                self.store_search(false);
            }
            CardAction::Details(p) => self.open_detail(p, kind),
            CardAction::None => {}
        }
        if more {
            self.store_search(true);
        }
    }

    /// Страница проекта: описание и выбор версии прямо в лаунчере.
    fn ui_store_detail(&mut self, ui: &mut egui::Ui) {
        let Some(mut d) = self.store_detail.take() else { return };
        let dest = self.store_dest();
        let icon = d.project.icon_url.clone().and_then(|u| self.store_icon(&u));
        let (mut close, mut install, mut install_pack) = (false, None::<StoreFile>, None::<StoreFile>);
        let mut translate = false;
        let has_gemini = self.core.config.has_ai();
        let idle = self.busy == 0;
        let is_pack = d.kind == ProjectKind::Modpack;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if ui.button(tr("← Назад к списку")).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.hyperlink_to(tr("Открыть на сайте"), &d.project.page_url);
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                match &icon {
                    Some(t) => {
                        ui.image((t.id(), egui::vec2(68.0, 68.0)));
                    }
                    None => letter_box(ui, &d.project.title, 68.0),
                }
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&d.project.title).size(20.0).strong());
                    ui.weak(tf!("{} · {} · {} загрузок", d.project.source.label(), d.project.author, fmt_downloads(d.project.downloads)));
                    ui.label(short(&d.project.description, 240));
                });
            });
            if !is_pack {
                ui.small(tf!("Ставить в: {}", self.target_label()));
            }
            if !d.project.allow_distribution {
                ui.colored_label(theme::WARN, if d.kind == ProjectKind::World {
                    tr("Автор запретил автоматическую загрузку карты: скачайте ZIP на странице проекта и перетащите его в окно Ferrum при открытой вкладке «Карты».")
                } else {
                    tr("Автор запретил установку из лаунчеров: скачайте файл на сайте и перетащите .jar в окно лаунчера.")
                });
            }
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut d.tab, 0, tr("Описание"));
            let n = match &d.files {
                Some(Ok(f)) => tf!("Версии ({})", f.len()),
                _ => tr("Версии").to_string(),
            };
            ui.selectable_value(&mut d.tab, 1, n);
            if !d.project.gallery.is_empty() {
                ui.selectable_value(&mut d.tab, 2, tf!("Галерея ({})", d.project.gallery.len()));
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().id_salt("store_detail_scroll").show(ui, |ui| {
            if d.tab == 2 {
                let n = d.project.gallery.len();
                if n == 0 {
                    return;
                }
                if let Some(i) = d.viewing.map(|i| i.min(n - 1)) {
                    let (prev_key, next_key, esc) = ui.ctx().input(|inp| (inp.key_pressed(egui::Key::ArrowLeft), inp.key_pressed(egui::Key::ArrowRight), inp.key_pressed(egui::Key::Escape)));
                    ui.horizontal(|ui| {
                        if ui.button("◀").clicked() || prev_key {
                            d.viewing = Some((i + n - 1) % n);
                        }
                        ui.label(format!("{} / {}", i + 1, n));
                        if ui.button("▶").clicked() || next_key {
                            d.viewing = Some((i + 1) % n);
                        }
                        if ui.button(tr("Закрыть")).clicked() || esc {
                            d.viewing = None;
                        }
                    });
                    let url = d.project.gallery[i].full.clone();
                    match self.full_tex(&url) {
                        Some((id, sz)) => {
                            let w = sz.x.min(ui.available_width());
                            ui.add(egui::Image::new((id, egui::vec2(w, w * sz.y / sz.x.max(1.0)))).corner_radius(6.0));
                        }
                        None if self.image_failed(&format!("f:{url}")) => {
                            ui.colored_label(theme::BAD, tr("Не удалось загрузить картинку"));
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(tr("Загрузка…"));
                            });
                        }
                    }
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for i in 0..n {
                            let size = egui::vec2(220.0, 124.0);
                            let vis = ui.is_rect_visible(egui::Rect::from_min_size(ui.next_widget_position(), size));
                            let thumb = d.project.gallery[i].thumb.clone();
                            let pv = if vis { self.preview_tex(&thumb) } else { None };
                            let resp = match pv {
                                Some((id, sz)) => cover_image(ui, id, sz, size),
                                None => placeholder(ui, size),
                            };
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                d.viewing = Some(i);
                            }
                        }
                    });
                }
                return;
            }
            if d.tab == 0 {
                if matches!(&d.body, Some(Ok(b)) if !b.is_empty()) {
                    ui.horizontal(|ui| {
                        if d.translating {
                            ui.spinner();
                            ui.label(tr("Перевод…"));
                        } else if matches!(d.translated, Some(Ok(_))) {
                            ui.selectable_value(&mut d.show_translated, true, tr("Перевод"));
                            ui.selectable_value(&mut d.show_translated, false, tr("Оригинал"));
                        } else if has_gemini {
                            if ui.add_enabled(idle, egui::Button::new(tr("Перевести описание"))).clicked() {
                                translate = true;
                            }
                        } else {
                            ui.weak(tr("Для перевода описаний вставьте бесплатный ключ Gemini API в «Настройках»."));
                        }
                    });
                    if let Some(Err(e)) = &d.translated {
                        ui.colored_label(theme::BAD, format!("{}: {e}", tr("Перевод не удался")));
                    }
                }
                let view = match (&d.translated, d.show_translated) {
                    (Some(Ok(t)), true) => Some(Ok(t)),
                    _ => d.body.as_ref().map(|b| b.as_ref().map_err(|e| e.clone())),
                };
                match view {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr("Загрузка описания…"));
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(theme::BAD, format!("{}: {e}", tr("Не удалось загрузить описание")));
                    }
                    Some(Ok(b)) if b.is_empty() => {
                        ui.weak(tr("У проекта нет подробного описания."));
                    }
                    Some(Ok(b)) => crate::richtext_ui::render_blocks(ui, b, &mut |u| self.desc_image(u)),
                }
                return;
            }
            if !is_pack && dest.is_some() {
                ui.checkbox(&mut d.only_matching, tr("Только подходящие выбранной цели (версия игры и загрузчик)"));
            }
            match &d.files {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr("Загрузка списка версий…"));
                    });
                }
                Some(Err(e)) => {
                    ui.colored_label(theme::BAD, tf!("Не удалось получить версии: {}", e));
                }
                Some(Ok(files)) => {
                    let shown: Vec<&StoreFile> = files
                        .iter()
                        .filter(|f| is_pack || !d.only_matching || dest.as_ref().map(|x| file_matches(f, x)).unwrap_or(true))
                        .take(80)
                        .collect();
                    if shown.is_empty() {
                        ui.colored_label(theme::WARN, tr("Нет версий, подходящих этой цели. Снимите галочку, чтобы увидеть все."));
                    }
                    for f in shown {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                let (tag, col) = match f.release {
                                    1 => (tr("Релиз"), theme::OK),
                                    2 => (tr("Бета"), theme::WARN),
                                    _ => (tr("Альфа"), theme::BAD),
                                };
                                ui.colored_label(col, tag);
                                let name = if f.version_name.trim().is_empty() { &f.file_name } else { &f.version_name };
                                ui.label(egui::RichText::new(name).strong());
                            });
                            ui.weak(format!("Minecraft: {} · {} · {}", mc_summary(f), loader_summary(f), fmt_bytes(f.size)));
                            if is_pack {
                                if ui.add_enabled(idle, egui::Button::new(tr("Установить эту версию сборки"))).clicked() {
                                    install_pack = Some(f.clone());
                                }
                            } else if d.project.allow_distribution && ui.add_enabled(idle && dest.is_some(), egui::Button::new(if d.kind == ProjectKind::World { tr("Установить эту карту") } else { tr("Установить эту версию") })).clicked() {
                                install = Some(f.clone());
                            }
                        });
                    }
                }
            }
        });
        if translate {
            if let Some(Ok(blocks)) = d.body.clone() {
                d.translating = true;
                let c = &self.core.config;
                let (http, key, model, backup, n) = (self.core.http.clone(), c.gemini_key(), c.gemini_model.clone(), c.backup_ai(), self.notifier());
                let lang = if crate::i18n::is_en() { "English" } else { "Russian" };
                let (source, id) = (d.project.source, d.project.id.clone());
                self.rt.spawn(async move {
                    let res = ferrum_core::translate::translate_blocks(&http, &key, &model, &backup, lang, &blocks).await.map_err(|e| format!("{e:#}"));
                    n.send(Msg::DetailTranslated { source, id, res });
                });
            }
        }
        if !close {
            self.store_detail = Some(d);
        }
        if let Some(f) = install {
            self.store_install_file(f);
        }
        if let Some(f) = install_pack {
            self.store_install_pack_file(f);
        }
    }
}

/// Версии Minecraft файла (без названий загрузчиков и Client/Server): первые три и «+N».
fn mc_summary(f: &StoreFile) -> String {
    let v: Vec<&str> = f.game_versions.iter().map(|s| s.as_str()).filter(|g| g.starts_with(|c: char| c.is_ascii_digit())).collect();
    match v.len() {
        0 => "—".into(),
        1..=3 => v.join(", "),
        n => format!("{}, … (+{})", v[..3].join(", "), n - 3),
    }
}

fn loader_summary(f: &StoreFile) -> String {
    let mut v: Vec<String> = f.loaders.clone();
    for g in &f.game_versions {
        if g.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if ["Forge", "Fabric", "Quilt", "NeoForge"].iter().any(|l| l.eq_ignore_ascii_case(g)) && !v.iter().any(|x| x.eq_ignore_ascii_case(g)) {
            v.push(g.clone());
        }
    }
    if v.is_empty() {
        tr("загрузчик не указан").into()
    } else {
        v.join(", ")
    }
}

/// Подходит ли файл цели установки (версия игры и загрузчик).
fn file_matches(f: &StoreFile, d: &Dest) -> bool {
    if d.kind == ProjectKind::World {
        f.matches_target(&d.mc, Loader::Vanilla, true)
    } else {
        f.matches_target(&d.mc, d.loader, d.plugin_core.is_some())
    }
}
