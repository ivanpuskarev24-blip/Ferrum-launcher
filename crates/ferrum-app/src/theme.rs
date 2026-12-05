use eframe::egui::{self, Color32};

pub const ACCENT: Color32 = Color32::from_rgb(224, 112, 56);
pub const OK: Color32 = Color32::from_rgb(110, 190, 120);
pub const WARN: Color32 = Color32::from_rgb(230, 190, 90);
pub const BAD: Color32 = Color32::from_rgb(230, 100, 100);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.selection.bg_fill = Color32::from_rgb(150, 76, 40);
    v.hyperlink_color = ACCENT;
    ctx.set_visuals(v);
}
