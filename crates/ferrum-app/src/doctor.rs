use ferrum_core::tf;
use crate::i18n::tr;
use crate::app::*;
use crate::theme;
use eframe::egui;
use ferrum_core::crash::{Action, Confidence};
use ferrum_core::instance;
use ferrum_core::server;

fn describe(a: &Action) -> String {
    match a {
        Action::DisableMod { file_name, why } => tf!("Отключить мод {} ({})", file_name, why),
        Action::MarkClientOnly { file_name } => tf!("Убрать {} с сервера и пометить клиентским", file_name),
        Action::InstallDependency { mod_id, .. } => tf!("Найти и установить мод «{}»", mod_id),
        Action::SetMemory { mb } => tf!("Выделить памяти: {} МБ", mb),
        Action::UseJava { major } => tf!("Использовать Java {}", major),
        Action::UpdateLoader { to: Some(v) } => tf!("Сменить версию загрузчика на {}", v),
        Action::UpdateLoader { to: None } => tr("Обновить загрузчик до последней версии").to_string(),
        Action::RemoveJvmArg { arg } => tf!("Убрать JVM-параметр «{}»", arg),
        Action::ResetConfig { file } => tf!("Сбросить конфиг {} (с резервной копией)", file),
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
        self.begin(tr("Исправление мод-пака"));
        let (core, p, n) = (self.core.clone(), self.progress.clone(), self.notifier());
        self.rt.spawn(async move {
            let res = match target {
                Target::Instance(id) => match instance::list(&core.paths).into_iter().find(|i| i.id == id) {
                    Some(mut inst) => core.repair_instance(&mut inst, &actions, &p).await.map_err(|e| format!("{e:#}")),
                    None => Err(tr("сборка не найдена").to_string()),
                },
                Target::Server(id) => match server::list(&core.paths).into_iter().find(|s| s.id == id) {
                    Some(mut entry) => core.repair_server(&mut entry, &actions, &p).await.map_err(|e| format!("{e:#}")),
                    None => Err(tr("сервер не найден").to_string()),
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
        let (ai, ai_busy) = (st.ai.clone(), st.ai_busy);
        let target = st.target.clone();
        let has_key = self.core.config.has_ai();
        let repo = self.core.config.github_repo.trim().to_string();
        let (mut ask, mut send) = (false, false);

        let mut open = true;
        let (mut auto, mut all) = (false, false);
        let title = if is_server { tr("Сервер упал — починить") } else { tr("Игра упала — починить мод-пак") };
        egui::Window::new(title).open(&mut open).collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).default_width(560.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                if findings.is_empty() {
                    ui.label(tr("Причина не распознана. Спросите ИИ или отправьте отчёт автору."));
                }
                for (t, d, c, acts) in &findings {
                    let color = match c {
                        Confidence::High => theme::OK,
                        Confidence::Medium => theme::WARN,
                        Confidence::Low => theme::BAD,
                    };
                    let tag = match c {
                        Confidence::High => tr("уверенно"),
                        Confidence::Medium => tr("вероятно"),
                        Confidence::Low => tr("догадка"),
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
                if ui.add_enabled(!busy && n_auto > 0, egui::Button::new(tf!("Починить автоматически ({})", n_auto))).clicked() {
                    auto = true;
                }
                if n_all > n_auto && ui.add_enabled(!busy, egui::Button::new(tf!("Применить всё, включая догадки ({})", n_all))).clicked() {
                    all = true;
                }
                if busy {
                    ui.spinner();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if has_key && ui.add_enabled(!ai_busy, egui::Button::new(tr("Спросить ИИ"))).on_hover_text(tr("Отчёт (без имени пользователя и токенов) отправится в ИИ: Google Gemini или запасной")).clicked() {
                    ask = true;
                }
                if !repo.is_empty() && ui.button(tr("Отправить отчёт автору")).clicked() {
                    send = true;
                }
                if ai_busy {
                    ui.spinner();
                }
            });
            if !repo.is_empty() {
                ui.weak(tr("Откроется GitHub и папка с отчётом: перетащите файл в сообщение. Отчёт увидят все."));
            }
            if let Some(a) = &ai {
                ui.separator();
                ui.weak(tr("Ответ ИИ (может ошибаться):"));
                egui::ScrollArea::vertical().id_salt("doctor_ai").max_height(200.0).show(ui, |ui| {
                    ui.label(a);
                });
            }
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
                ui.label(tr("Запустите снова и проверьте — если упадёт опять, доктор разберёт новый лог."));
            }
        });
        let inst = match &target {
            Target::Instance(id) => self.instances.iter().find(|i| &i.id == id).cloned(),
            Target::Server(_) => None,
        };
        if ask {
            if let Some(d) = self.doctor.as_mut() {
                d.ai_busy = true;
            }
            let (core, n) = (self.core.clone(), self.notifier());
            let console = self.game_log.iter().cloned().collect::<Vec<_>>().join("\n");
            let inst = inst.clone();
            self.rt.spawn(async move {
                let res = async {
                    let path = ferrum_core::report::build(&core, inst.as_ref(), &console)?;
                    let text = std::fs::read_to_string(path)?;
                    let lang = if core.config.language == "en" { "English" } else { "Russian" };
                    ferrum_core::translate::ask_crash(&core.http, &core.config.gemini_key(), &core.config.gemini_model, &core.config.backup_ai(), lang, &text).await
                }
                .await;
                n.send(Msg::AiAnswer(res.map_err(|e: anyhow::Error| format!("{e:#}"))));
            });
        }
        if send {
            let title = format!("Crash report, Ferrum {}", ferrum_core::updater::current_version()).replace(' ', "%20").replace(',', "%2C");
            ctx.open_url(egui::OpenUrl::new_tab(format!("https://github.com/{repo}/issues/new?title={title}")));
            self.make_report(inst);
        }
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
