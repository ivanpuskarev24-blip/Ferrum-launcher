use crate::app::*;
use eframe::egui;

impl App {
    pub fn ui_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Настройки лаунчера");
        egui::Grid::new("settings_grid").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
            ui.label("Ник (офлайн-профиль)");
            ui.text_edit_singleline(&mut self.cfg_draft.username);
            ui.end_row();

            ui.label("Память по умолчанию, МБ");
            ui.add(egui::Slider::new(&mut self.cfg_draft.default_memory_mb, 1024..=self.max_mem.max(2048)).step_by(512.0));
            ui.end_row();

            ui.label("JVM-аргументы по умолчанию");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.default_jvm_args).desired_width(380.0));
            ui.end_row();

            ui.label("Путь к Java");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.java_path).hint_text("пусто = подобрать/скачать автоматически").desired_width(380.0));
            ui.end_row();

            ui.label("API-ключ CurseForge");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.curseforge_api_key).password(true).desired_width(380.0));
            ui.end_row();

            ui.label("Репозиторий для обновлений");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_draft.github_repo).hint_text("владелец/репозиторий").desired_width(380.0));
            ui.end_row();

            ui.label("Параллельных загрузок");
            ui.add(egui::Slider::new(&mut self.cfg_draft.download_concurrency, 1..=32));
            ui.end_row();
        });
        ui.checkbox(&mut self.cfg_draft.check_updates, "Проверять обновления лаунчера при запуске (без интернета пропускается)");
        ui.checkbox(&mut self.cfg_draft.show_snapshots, "Показывать снапшоты в списке версий (применится после перезапуска)");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Сохранить").clicked() {
                self.core.config = self.cfg_draft.clone();
                match self.core.config.save(&self.core.paths) {
                    Ok(()) => self.status = "Настройки сохранены".into(),
                    Err(e) => self.status = format!("Не удалось сохранить: {e:#}"),
                }
            }
            if ui.button("Папка данных лаунчера").clicked() {
                open_path(&self.core.paths.root);
            }
        });
        ui.add_space(8.0);
        ui.weak(format!("Данные: {}", self.core.paths.root.display()));
        ui.weak("Вход через Microsoft пока не реализован — используется офлайн-профиль (для локальных серверов и LAN).");
    }
}
