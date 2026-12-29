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
    visuals.selection.bg_fill = accent.gamma_multiply(if light { 0.34 } else { 0.48 });
    visuals.hyperlink_color = accent;
    visuals.widgets.active.bg_fill = accent.gamma_multiply(0.90);
    visuals.widgets.hovered.bg_fill = accent.gamma_multiply(if light { 0.20 } else { 0.28 });
    visuals.widgets.open.bg_fill = accent.gamma_multiply(if light { 0.16 } else { 0.22 });

    let compact = config.ui_density == "compact";
    let mut style = (*ctx.style_of(selected_theme)).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, if compact { 4.0 } else { 8.0 });
    style.spacing.button_padding = egui::vec2(10.0, if compact { 4.0 } else { 7.0 });
    style.spacing.interact_size = egui::vec2(40.0, if compact { 25.0 } else { 32.0 });
    style.spacing.indent = if compact { 16.0 } else { 22.0 };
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
