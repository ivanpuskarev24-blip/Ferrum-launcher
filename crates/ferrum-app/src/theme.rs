use eframe::egui::{self, Color32};
use ferrum_core::config::Config;
use std::sync::atomic::{AtomicU32, Ordering};

pub const DEFAULT_ACCENT: Color32 = Color32::from_rgb(224, 112, 56);
pub const ACCENT: Color32 = DEFAULT_ACCENT;
static ACCENT_RGB: AtomicU32 = AtomicU32::new(0xE07038);

pub const OK: Color32 = Color32::from_rgb(110, 190, 120);
pub const WARN: Color32 = Color32::from_rgb(230, 190, 90);
pub const BAD: Color32 = Color32::from_rgb(230, 100, 100);

/// Текущий акцентный цвет. Хранится отдельно, чтобы им пользовались все вкладки.
pub fn accent() -> Color32 {
    let rgb = ACCENT_RGB.load(Ordering::Relaxed);
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub fn parse_color(value: &str) -> Option<Color32> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8))
}

pub fn color_to_hex(color: Color32) -> String {
    let [r, g, b, _] = color.to_array();
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Ключ, по которому можно понять, поменялись ли параметры оформления.
pub fn appearance_key(config: &Config) -> String {
    format!("{}|{}|{}|{}", config.theme_mode, config.accent_color, config.ui_density, config.background_color)
}

/// Применяет оформление ко всему окну лаунчера.
pub fn apply(ctx: &egui::Context, config: &Config) {
    let accent = parse_color(&config.accent_color).unwrap_or(DEFAULT_ACCENT);
    let rgb = ((accent.r() as u32) << 16) | ((accent.g() as u32) << 8) | accent.b() as u32;
    ACCENT_RGB.store(rgb, Ordering::Relaxed);

    let light = config.theme_mode == "light";
    let selected_theme = if light { egui::Theme::Light } else { egui::Theme::Dark };
    let mut visuals = if light { egui::Visuals::light() } else { egui::Visuals::dark() };

    // Единая палитра поверх стандартных native visuals egui: никаких WebView и отдельного рендера.
    let panel = if light {
        egui::Color32::from_rgb(248, 249, 252)
    } else {
        egui::Color32::from_rgb(22, 27, 37)
    };
    let surface = if light {
        egui::Color32::from_rgb(255, 255, 255)
    } else {
        egui::Color32::from_rgb(31, 38, 51)
    };
    let surface_alt = if light {
        egui::Color32::from_rgb(241, 244, 249)
    } else {
        egui::Color32::from_rgb(39, 47, 62)
    };
    let border = if light {
        egui::Color32::from_rgb(220, 225, 234)
    } else {
        egui::Color32::from_rgb(54, 64, 82)
    };

    visuals.panel_fill = panel;
    visuals.window_fill = surface;
    visuals.extreme_bg_color = surface_alt;
    visuals.faint_bg_color = surface_alt.gamma_multiply(if light { 0.62 } else { 0.75 });
    visuals.code_bg_color = surface_alt;
    visuals.window_stroke = egui::Stroke::new(1.0, border);
    visuals.selection.bg_fill = accent.gamma_multiply(if light { 0.25 } else { 0.38 });
    visuals.hyperlink_color = accent;

    visuals.widgets.noninteractive.bg_fill = surface;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, border);
    visuals.widgets.inactive.bg_fill = surface_alt;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, border);
    visuals.widgets.hovered.bg_fill = accent.gamma_multiply(if light { 0.14 } else { 0.22 });
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, accent.gamma_multiply(0.75));
    visuals.widgets.active.bg_fill = accent.gamma_multiply(0.90);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, accent);
    visuals.widgets.open.bg_fill = accent.gamma_multiply(if light { 0.13 } else { 0.20 });
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, border);
    let radius = egui::CornerRadius::same(8);
    visuals.widgets.noninteractive.corner_radius = radius;
    visuals.widgets.inactive.corner_radius = radius;
    visuals.widgets.hovered.corner_radius = radius;
    visuals.widgets.active.corner_radius = radius;
    visuals.widgets.open.corner_radius = radius;

    let compact = config.ui_density == "compact";
    let mut style = (*ctx.style_of(selected_theme)).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(10.0, if compact { 5.0 } else { 9.0 });
    style.spacing.button_padding = egui::vec2(12.0, if compact { 5.0 } else { 8.0 });
    style.spacing.interact_size = egui::vec2(42.0, if compact { 27.0 } else { 34.0 });
    style.spacing.indent = if compact { 16.0 } else { 22.0 };
    style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(23.0));
    style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
    ctx.set_style_of(selected_theme, style);
    ctx.set_theme(selected_theme);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_color_roundtrips_as_hex() {
        let color = parse_color("#4C91D2").unwrap();
        assert_eq!(color_to_hex(color), "#4C91D2");
        assert_eq!(parse_color("not-a-color"), None);
    }
}
