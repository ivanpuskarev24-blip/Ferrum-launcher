//! Общие native-egui компоненты интерфейса Ferrum Launcher.
use eframe::egui;

/// Компактная шапка страницы для единой иерархии всех основных вкладок.
pub fn page_header(ui: &mut egui::Ui, eyebrow: &str, title: &str, description: &str) {
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new(eyebrow)
                    .size(10.5)
                    .strong()
                    .color(crate::theme::accent()),
            );
            ui.label(egui::RichText::new(title).size(23.0).strong());
            ui.label(
                egui::RichText::new(description)
                    .size(12.5)
                    .color(ui.visuals().weak_text_color()),
            );
        });
    });
    ui.add_space(5.0);
    ui.separator();
    ui.add_space(5.0);
}

/// Заголовок раздела внутри карточек и длинных экранов.
pub fn section_title(ui: &mut egui::Ui, title: &str, description: Option<&str>) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).strong().size(15.0));
        if let Some(description) = description {
            ui.label(
                egui::RichText::new(description)
                    .small()
                    .color(ui.visuals().weak_text_color()),
            );
        }
    });
}

/// Карточка с одинаковыми отступами и рамкой во всех вкладках.
pub fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_space(2.0);
            add_contents(ui);
            ui.add_space(2.0);
        });
}
