//! Окно «Найти виновный мод»: пошаговое половинное деление списка модов.
use crate::app::*;
use crate::i18n::tr;
use crate::theme;
use eframe::egui;
use ferrum_core::bisect::{Bisect, Phase};
use ferrum_core::tf;

impl App {
    pub fn start_bisect(&mut self, inst: &ferrum_core::instance::Instance) {
        let paths = &self.core.paths;
        let dest = ferrum_core::backup::backups_dir(paths, &format!("mods-{}", inst.id));
        let _ = ferrum_core::backup::create_backup(&dest, "before-search", &ferrum_core::backup::mods_sources(paths, &inst.id));
        self.backups.remove(&format!("m:{}", inst.id));
        match Bisect::start(&ferrum_core::instance::mods_dir(paths, &inst.id)) {
            Ok(b) => {
                self.bisect = Some(b);
                self.bisect_inst = Some(inst.id.clone());
            }
            Err(e) => self.status = tf!("Ошибка: {}", format!("{e:#}")),
        }
        self.mods_for = None;
    }

    pub fn ui_bisect(&mut self, ctx: &egui::Context) {
        let Some(mut b) = self.bisect.take() else { return };
        let (idle, running) = (self.busy == 0, self.game_running.is_some());
        let (mut play, mut crashed, mut ok, mut cancel, mut keep, mut restore) = (false, false, false, false, false, false);
        let mut open = true;
        egui::Window::new(tr("Поиск виновного мода")).open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(520.0).show(ctx, |ui| {
            match &b.phase {
                Phase::Splitting => {
                    ui.label(tf!("Шаг {}. Подозреваемых модов: {}, сейчас отключено: {}.", b.step, b.suspects.len(), b.disabled.len()));
                    ui.label(tr("Нажмите «Играть» и дождитесь главного меню (или вылета), затем ответьте, что произошло. Лаунчер сам включит и отключит нужные моды."));
                }
                Phase::Verifying => {
                    ui.label(tf!("Остался один подозреваемый: {}. Он отключён.", b.suspects[0]));
                    ui.label(tr("Запустите игру ещё раз: вылет пропал?"));
                }
                Phase::Found(n) => {
                    ui.colored_label(theme::OK, tf!("Виновник найден: {}", n));
                    ui.label(tr("Без него игра запускается. Обновите этот мод или уберите его."));
                }
                Phase::Inconclusive => {
                    ui.colored_label(theme::WARN, tr("Не удалось свести вылет к одному моду."));
                    ui.label(tr("Возможно, виноват мод-библиотека, конфиг или несовместимость двух модов сразу. Все моды возвращены на место; воспользуйтесь кнопкой «Починить сборку» и отчётом для разработчика."));
                }
            }
            if !b.disabled.is_empty() && matches!(b.phase, Phase::Splitting | Phase::Verifying) {
                egui::CollapsingHeader::new(tf!("Отключено сейчас ({})", b.disabled.len())).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                        for n in &b.disabled {
                            ui.weak(n);
                        }
                    });
                });
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| match &b.phase {
                Phase::Splitting | Phase::Verifying => {
                    if ui.add_enabled(idle && !running, egui::Button::new(egui::RichText::new(tr("Играть")).strong().color(theme::accent()))).clicked() {
                        play = true;
                    }
                    let can = idle && !running;
                    if ui.add_enabled(can, egui::Button::new(tr("Игра вылетела"))).clicked() {
                        crashed = true;
                    }
                    if ui.add_enabled(can, egui::Button::new(tr("Игра запустилась"))).clicked() {
                        ok = true;
                    }
                    if ui.add_enabled(can, egui::Button::new(tr("Отмена — вернуть всё"))).clicked() {
                        cancel = true;
                    }
                }
                Phase::Found(_) => {
                    if ui.button(tr("Оставить отключённым")).clicked() {
                        keep = true;
                    }
                    if ui.button(tr("Вернуть всё как было")).clicked() {
                        restore = true;
                    }
                }
                Phase::Inconclusive => {
                    if ui.button(tr("Закрыть")).clicked() {
                        restore = true;
                    }
                }
            });
        });
        let mut done = !open && !matches!(b.phase, Phase::Found(_));
        if !open && matches!(b.phase, Phase::Found(_)) {
            restore = true;
        }
        if play {
            self.launch_selected();
        }
        let res = if crashed || ok {
            b.answer(crashed)
        } else if cancel || (!open && !matches!(b.phase, Phase::Found(_) | Phase::Inconclusive)) {
            done = true;
            b.cancel()
        } else if keep {
            done = true;
            b.finish(true)
        } else if restore {
            done = true;
            b.finish(false)
        } else {
            Ok(())
        };
        if let Err(e) = res {
            self.status = tf!("Ошибка: {}", format!("{e:#}"));
        }
        if crashed || ok || done {
            self.mods_for = None;
        }
        if !done {
            self.bisect = Some(b);
        } else {
            self.bisect_inst = None;
        }
    }
}
