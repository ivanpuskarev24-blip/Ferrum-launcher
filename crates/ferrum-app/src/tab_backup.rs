//! Резервные копии миров: сборки (`i:<id>`) и серверы (`s:<id>`).
use crate::app::*;
use crate::i18n::tr;
use ferrum_core::tf;
use eframe::egui;
use ferrum_core::backup::{self, BackupInfo, Sources};
use std::path::PathBuf;

/// Папка копий, что копировать и корень для восстановления.
pub struct BackupScope {
    pub dest: PathBuf,
    pub sources: Sources,
    pub root: PathBuf,
}

fn age(secs: u64) -> String {
    let d = backup::now_secs().saturating_sub(secs);
    match d {
        0..=119 => tr("только что"),
        120..=7199 => tf!("{} мин назад", d / 60),
        7200..=172_799 => tf!("{} ч назад", d / 3600),
        _ => tf!("{} дн. назад", d / 86_400),
    }
}

impl App {
    pub fn backup_scope(&self, scope: &str) -> Option<BackupScope> {
        let (what, id) = scope.split_once(':')?;
        let paths = &self.core.paths;
        Some(match what {
            "i" => BackupScope { dest: backup::backups_dir(paths, &format!("inst-{id}")), sources: backup::instance_sources(paths, id), root: backup::instance_root(paths, id) },
            "m" => BackupScope { dest: backup::backups_dir(paths, &format!("mods-{id}")), sources: backup::mods_sources(paths, id), root: backup::instance_root(paths, id) },
            "s" => BackupScope { dest: backup::backups_dir(paths, &format!("srv-{id}")), sources: backup::server_sources(paths, id), root: backup::server_root(paths, id) },
            _ => return None,
        })
    }

    fn start_backup(&mut self, scope: &str) {
        let Some(sc) = self.backup_scope(scope) else { return };
        self.begin(tr("Копирование миров"));
        let (n, scope, keep) = (self.notifier(), scope.to_string(), self.core.config.backup_keep.max(1) as usize);
        self.rt.spawn_blocking(move || {
            let res = backup::create_backup(&sc.dest, "manual", &sc.sources)
                .map(|b| {
                    backup::prune(&sc.dest, keep);
                    tf!("Копия создана: {}", b.file_name)
                })
                .map_err(|e| format!("{e:#}"));
            n.send(Msg::BackupDone { scope, res });
        });
    }

    fn start_restore(&mut self, scope: &str, b: BackupInfo) {
        if self.content_busy(scope) {
            self.status = tr("Закройте игру или остановите сервер перед восстановлением");
            return;
        }
        let Some(sc) = self.backup_scope(scope) else { return };
        self.begin(tr("Восстановление миров"));
        let (n, scope) = (self.notifier(), scope.to_string());
        self.rt.spawn_blocking(move || {
            let res = backup::restore_backup(&b.path, &sc.root, &sc.dest, &sc.sources)
                .map(|_| tr("Миры восстановлены (перед этим сделана страховочная копия)"))
                .map_err(|e| format!("{e:#}"));
            n.send(Msg::BackupDone { scope, res });
        });
    }

    pub fn ui_backups(&mut self, ui: &mut egui::Ui, scope: &str) {
        let Some(sc) = self.backup_scope(scope) else { return };
        if !self.backups.contains_key(scope) {
            self.backups.insert(scope.to_string(), backup::list_backups(&sc.dest));
        }
        let list = self.backups.get(scope).cloned().unwrap_or_default();
        let has_worlds = sc.sources.iter().any(|(_, p)| p.is_dir());
        let idle = self.busy == 0;
        let mods_scope = scope.starts_with("m:");
        let (mut create, mut open, mut restore, mut delete) = (false, false, None::<BackupInfo>, None::<BackupInfo>);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let (btn, hint) = if mods_scope {
                    (tr("Сохранить снимок модов"), tr("Папка модов упаковывается в zip. Снимок делается и сам перед каждым обновлением модов — если после него игра не запускается, восстановите его."))
                } else {
                    (tr("Создать копию миров"), tr("Миры упаковываются в zip; хранится столько копий, сколько указано в настройках"))
                };
                if ui.add_enabled(idle && has_worlds, egui::Button::new(btn)).on_hover_text(hint).clicked() {
                    create = true;
                }
                if ui.button(tr("Папка копий")).clicked() {
                    open = true;
                }
                if !has_worlds {
                    ui.weak(if mods_scope { tr("Модов пока нет") } else { tr("Миров пока нет") });
                } else if mods_scope {
                    ui.weak(tf!("Снимков: {}", list.len()));
                } else {
                    ui.weak(tf!("Копий: {}", list.len()));
                }
            });
        });
        for b in &list {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{} UTC", backup::utc_display(b.modified)));
                ui.weak(format!("{} · {}", fmt_bytes(b.size), age(b.modified)));
                ui.weak(&b.file_name);
                let confirming = self.backup_confirm.as_deref() == Some(b.file_name.as_str());
                let label = if confirming { egui::RichText::new(tr("Точно восстановить")).color(crate::theme::BAD) } else { egui::RichText::new(tr("Восстановить")) };
                if ui.add_enabled(idle, egui::Button::new(label)).clicked() {
                    if confirming {
                        restore = Some(b.clone());
                    } else {
                        self.backup_confirm = Some(b.file_name.clone());
                    }
                }
                if ui.add_enabled(idle, egui::Button::new(tr("Удалить"))).clicked() {
                    delete = Some(b.clone());
                }
            });
        }
        if self.backup_confirm.is_some() {
            ui.colored_label(crate::theme::WARN, if mods_scope { tr("Папка модов будет заменена снимком; перед этим автоматически сохраняется страховочный снимок.") } else { tr("Текущие миры будут заменены содержимым копии; перед этим автоматически создаётся страховочная копия.") });
        }
        if create {
            self.start_backup(scope);
        }
        if open {
            let _ = std::fs::create_dir_all(&sc.dest);
            open_path(&sc.dest);
        }
        if let Some(b) = restore {
            self.backup_confirm = None;
            self.start_restore(scope, b);
        }
        if let Some(b) = delete {
            match backup::delete_backup(&b) {
                Ok(_) => self.status = tf!("Копия удалена: {}", b.file_name),
                Err(e) => self.status = tf!("Ошибка: {}", format!("{e:#}")),
            }
            self.backups.remove(scope);
        }
    }
}
