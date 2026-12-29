//! Обновления установленного: моды, ресурспаки, шейдеры (сборка) и моды/плагины (сервер).
use crate::app::*;
use crate::i18n::tr;
use ferrum_core::tf;
use eframe::egui;
use ferrum_core::instance;
use ferrum_core::loaders::Loader;
use ferrum_core::server::{self, ServerCore};
use ferrum_core::store::updates::UpdateItem;
use ferrum_core::store::{InstallCtx, ProjectKind};
use std::path::PathBuf;

#[derive(Default)]
pub struct UpdatesState {
    pub checking: bool,
    pub checked: bool,
    pub items: Vec<UpdateItem>,
    pub error: Option<String>,
}

/// Что проверять и куда ставить обновления для сборки (`i:<id>`) или сервера (`s:<id>`).
pub struct UpdScope {
    mc: String,
    loader: Loader,
    plugin_core: Option<ServerCore>,
    /// (вид, папка, манифест)
    parts: Vec<(ProjectKind, PathBuf, PathBuf)>,
}

pub fn item_id(i: &UpdateItem) -> String {
    format!("{}|{}", i.kind.label(), i.key)
}

impl App {
    fn update_scope(&self, scope: &str) -> Option<UpdScope> {
        let (what, id) = scope.split_once(':')?;
        let paths = &self.core.paths;
        if what == "i" {
            let i = self.instances.iter().find(|i| i.id == id)?;
            let parts = [ProjectKind::Mod, ProjectKind::ResourcePack, ProjectKind::Shader]
                .into_iter()
                .map(|k| (k, instance::content_dir(paths, id, k), instance::content_manifest_path(paths, id, k)))
                .collect();
            return Some(UpdScope { mc: i.mc_version.clone(), loader: i.loader, plugin_core: None, parts });
        }
        let s = self.servers.iter().find(|s| s.id == id)?;
        let data = server::data_dir(paths, id);
        let manifest = server::server_dir(paths, id).join("ferrum-mods.json");
        if s.core.info().supports_plugins {
            Some(UpdScope { mc: s.mc_version.clone(), loader: Loader::Vanilla, plugin_core: Some(s.core), parts: vec![(ProjectKind::Plugin, data.join("plugins"), manifest)] })
        } else {
            let l = s.core.loader()?;
            Some(UpdScope { mc: s.mc_version.clone(), loader: l, plugin_core: None, parts: vec![(ProjectKind::Mod, data.join("mods"), manifest)] })
        }
    }

    pub fn content_busy(&self, scope: &str) -> bool {
        match scope.split_once(':') {
            Some(("i", _)) | Some(("m", _)) => self.game_running.is_some(),
            Some((_, id)) => self.server_running.as_deref() == Some(id),
            _ => false,
        }
    }

    pub fn start_update_check(&mut self, scope: &str) {
        let Some(sc) = self.update_scope(scope) else { return };
        let st = self.updates.entry(scope.to_string()).or_default();
        st.checking = true;
        st.error = None;
        let (store, n, scope) = (self.core.store(), self.notifier(), scope.to_string());
        self.rt.spawn(async move {
            let (mut items, mut err) = (Vec::new(), None);
            for (kind, dir, man) in &sc.parts {
                let ctx = InstallCtx { mc_version: &sc.mc, loader: sc.loader, mods_dir: dir, manifest_path: man, plugin_core: sc.plugin_core, kind: *kind };
                match store.check_updates(*kind, &ctx).await {
                    Ok(v) => items.extend(v),
                    Err(e) => err = Some(format!("{e:#}")),
                }
            }
            let res = match err {
                Some(e) if items.is_empty() => Err(e),
                _ => Ok(items),
            };
            n.send(Msg::UpdatesChecked { scope, res });
        });
    }

    /// Ставит обновления: все найденные (`only = None`) или один файл (`only = Some(item_id)`).
    pub fn start_update_apply(&mut self, scope: &str, only: Option<String>) {
        if self.content_busy(scope) {
            self.status = tr("Закройте игру или остановите сервер перед обновлением");
            return;
        }
        let Some(sc) = self.update_scope(scope) else { return };
        let items: Vec<UpdateItem> = self
            .updates
            .get(scope)
            .map(|s| s.items.iter().filter(|i| only.as_ref().map(|o| *o == item_id(i)).unwrap_or(true)).cloned().collect())
            .unwrap_or_default();
        if items.is_empty() {
            return;
        }
        self.begin(tr("Обновление"));
        let (store, p, n, scope) = (self.core.store(), self.progress.clone(), self.notifier(), scope.to_string());
        let paths = self.core.paths.clone();
        self.rt.spawn(async move {
            // снимок модов перед обновлением: если что-то сломается — откат одной кнопкой
            if let Some(id) = scope.strip_prefix("i:").map(|s| s.to_string()) {
                p.set_label(&tr("Снимок модов перед обновлением"));
                let _ = tokio::task::spawn_blocking(move || {
                    let dest = ferrum_core::backup::backups_dir(&paths, &format!("mods-{id}"));
                    let _ = ferrum_core::backup::create_backup(&dest, "before-update", &ferrum_core::backup::mods_sources(&paths, &id));
                    ferrum_core::backup::prune(&dest, 5);
                })
                .await;
            }
            let (mut done, mut errors, mut manual) = (Vec::new(), Vec::new(), Vec::new());
            let total = items.len();
            for (idx, it) in items.iter().enumerate() {
                p.set_label(&tf!("Обновление {} из {}: {}", idx + 1, total, it.title));
                let Some((_, dir, man)) = sc.parts.iter().find(|(k, _, _)| *k == it.kind) else { continue };
                let ctx = InstallCtx { mc_version: &sc.mc, loader: sc.loader, mods_dir: dir, manifest_path: man, plugin_core: sc.plugin_core, kind: it.kind };
                match store.apply_update(it, &ctx, &p).await {
                    Ok(r) => {
                        if !r.installed.is_empty() {
                            done.push(item_id(it));
                        }
                        manual.extend(r.manual);
                    }
                    Err(e) => errors.push(format!("{}: {e:#}", it.title)),
                }
            }
            n.send(Msg::UpdatesApplied { scope, done, errors, manual });
        });
    }

    /// Панель «Обновления»: проверка, «Обновить всё» и кнопка у каждого файла.
    pub fn ui_updates(&mut self, ui: &mut egui::Ui, scope: &str) {
        if self.update_scope(scope).is_none() {
            return;
        }
        let (checking, checked, err, items) = match self.updates.get(scope) {
            Some(s) => (s.checking, s.checked, s.error.clone(), s.items.clone()),
            None => (false, false, None, Vec::new()),
        };
        let (mut check, mut apply_all, mut apply_one) = (false, false, None::<String>);
        let idle = self.busy == 0 && !checking;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(idle, egui::Button::new(tr("Проверить обновления")))
                    .on_hover_text(tr("Моды, ресурспаки, шейдеры и плагины, установленные из магазина, а также файлы, которые удалось опознать по хэшу на Modrinth"))
                    .clicked()
                {
                    check = true;
                }
                if checking {
                    ui.spinner();
                    ui.label(tr("Проверка обновлений…"));
                } else if !items.is_empty() {
                    if ui.add_enabled(idle, egui::Button::new(tf!("Обновить всё ({})", items.len()))).clicked() {
                        apply_all = true;
                    }
                } else if checked && err.is_none() {
                    ui.weak(tr("Всё актуально"));
                }
                if let Some(e) = &err {
                    ui.colored_label(crate::theme::BAD, e);
                }
            });
        });
        if !items.is_empty() {
            egui::ScrollArea::vertical().id_salt(format!("upd_scroll_{scope}")).max_height(240.0).show(ui, |ui| {
                let mut last: Option<ProjectKind> = None;
                for it in &items {
                    if last != Some(it.kind) {
                        ui.strong(tr(it.kind.label()));
                        last = Some(it.kind);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(&it.title).strong());
                        let lv = if it.latest.version_name.trim().is_empty() { &it.latest.file_name } else { &it.latest.version_name };
                        ui.weak(tf!("{} → {}", it.key, lv));
                        if !it.enabled {
                            ui.weak(tr("(отключён)"));
                        }
                        if ui.add_enabled(idle, egui::Button::new(tr("Обновить"))).clicked() {
                            apply_one = Some(item_id(it));
                        }
                    });
                }
            });
        }
        if check {
            self.start_update_check(scope);
        } else if apply_all {
            self.start_update_apply(scope, None);
        } else if let Some(id) = apply_one {
            self.start_update_apply(scope, Some(id));
        }
    }
}
