use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::crash::{Action, Confidence};
use ferrum_core::instance;
use ferrum_core::server;

fn describe(a: &Action) -> String {
    match a {
        Action::DisableMod { file_name, why } => format!("Отключить мод {file_name} ({why})"),
        Action::MarkClientOnly { file_name } => format!("Убрать {file_name} с сервера и пометить клиентским"),
        Action::InstallDependency { mod_id, .. } => format!("Найти и установить мод «{mod_id}»"),
        Action::SetMemory { mb } => format!("Выделить памяти: {mb} МБ"),
        Action::UseJava { major } => format!("Использовать Java {major}"),
        Action::RemoveJvmArg { arg } => format!("Убрать JVM-параметр «{arg}»"),
        Action::ResetConfig { file } => format!("Сбросить конфиг {file} (с резервной копией)"),
        Action::Advice { text } => text.clone(),
    }
}

impl App {
    fn doctor_apply(&mut self, all: bool) {
        let Some(st) = self.doctor.as_mut() else { return };
        let actions = if all { st.plan.all_actions() } else { st.plan.auto_actions() };
        if actions.is_empty() {
            return;
        }
        st.busy = true;
        st.report = None;
        let target = st.target.clone();
        self.begin("Исправление мод-пака");
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = match target {
                Target::Instance(id) => match instance::list(&core.paths).into_iter().find(|i| i.id == id) {
                    Some(mut inst) => core.repair_instance(&mut inst, &actions, &p).await.map_err(|e| format!("{e:#}")),
                    None => Err("сборка не найдена".to_string()),
                },
                Target::Server(id) => match server::list(&core.paths).into_iter().find(|s| s.id == id) {
                    Some(mut entry) => core.repair_server(&mut entry, &actions, &p).await.map_err(|e| format!("{e:#}")),
                    None => Err("сервер не найден".to_string()),
                },
            };
            n.send(Msg::Repaired(res));
        });
    }

    pub fn ui_doctor(&mut self, ctx: &egui::Context) {
        let Some(st) = self.doctor.as_ref() else { return };
        let is_server = matches!(st.target, Target::Server(_));
        let n_auto = st.plan.auto_actions().len();
        let n_all = st.plan.all_actions().len();
        let busy = st.busy;
        let has_report = st.report.is_some();
        let findings: Vec<(String, String, Confidence, Vec<String>)> = st
            .plan
            .findings
            .iter()
            .map(|f| (f.title.clone(), f.details.clone(), f.confidence, f.actions.iter().map(describe).collect()))
            .collect();
        let report = st.report.clone();

        let mut open = true;
        let (mut auto, mut all) = (false, false);
        let title = if is_server { "Сервер упал — починить" } else { "Игра упала — починить мод-пак" };
        egui::Window::new(title).open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(560.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (t, d, c, acts) in &findings {
                    let color = match c {
                        Confidence::High => theme::OK,
                        Confidence::Medium => theme::WARN,
                        Confidence::Low => theme::BAD,
                    };
                    let tag = match c {
                        Confidence::High => "уверенно",
                        Confidence::Medium => "вероятно",
                        Confidence::Low => "догадка",
                    };
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(t).strong());
                            ui.colored_label(color, tag);
                        });
                        ui.label(d);
                        for a in acts {
                            ui.weak(format!("- {a}"));
                        }
                    });
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy && n_auto > 0, egui::Button::new(format!("Починить автоматически ({n_auto})"))).clicked() {
                    auto = true;
                }
                if n_all > n_auto && ui.add_enabled(!busy, egui::Button::new(format!("Применить всё, включая догадки ({n_all})"))).clicked() {
                    all = true;
                }
                if busy {
                    ui.spinner();
                }
            });
            if let Some(r) = &report {
                ui.separator();
                for d in &r.done {
                    ui.colored_label(theme::OK, format!("+ {d}"));
                }
                for a in &r.advice {
                    ui.label(format!("• {a}"));
                }
                for e in &r.errors {
                    ui.colored_label(theme::BAD, format!("! {e}"));
                }
                ui.label("Запустите снова и проверьте — если упадёт опять, доктор разберёт новый лог.");
            }
        });
        if auto {
            self.doctor_apply(false);
        }
        if all {
            self.doctor_apply(true);
        }
        let _ = has_report;
        if !open {
            self.doctor = None;
        }
    }
}
