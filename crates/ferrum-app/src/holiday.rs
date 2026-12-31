//! Новогоднее оформление: снег на всех вкладках и раздел с ёлкой и салютами.
//! Включается каждый год с 20 декабря по 10 января включительно (по Москве).

use std::f32::consts::TAU;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, Shape, Stroke};

use ferrum_core::tf;

/// Какой Новый год празднуем в этот момент; `None` — не праздники.
fn holiday_year(unix_secs: u64) -> Option<i64> {
    let (year, month, day) = ferrum_core::stats::civil((unix_secs as i64 + 3 * 3600).div_euclid(86_400));
    match (month, day) {
        (12, 20..) => Some(year + 1),
        (1, ..=10) => Some(year),
        _ => None,
    }
}

fn current_year() -> Option<i64> {
    holiday_year(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
}

pub fn active() -> bool {
    current_year().is_some()
}

/// Постоянное «случайное» число 0..1 для частицы: состояние хранить не нужно.
fn rnd(i: u32, salt: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    (x % 10_000) as f32 / 10_000.0
}

fn glow(painter: &egui::Painter, p: Pos2, r: f32, color: Color32) {
    painter.circle_filled(p, r * 2.6, color.gamma_multiply(0.12));
    painter.circle_filled(p, r * 1.6, color.gamma_multiply(0.28));
    painter.circle_filled(p, r, color);
}

/// Гирлянда по верхнему краю окна.
fn garland(painter: &egui::Painter, screen: Rect, time: f64) {
    let spans = (screen.width() / 150.0).ceil().max(1.0) as u32;
    let width = screen.width() / spans as f32;
    for span in 0..spans {
        let point = |k: f32| pos2(screen.left() + (span as f32 + k) * width, screen.top() + 1.0 + (k * std::f32::consts::PI).sin() * 7.0);
        painter.add(Shape::line((0..=12).map(|n| point(n as f32 / 12.0)).collect(), Stroke::new(1.2, Color32::from_rgb(60, 110, 80))));
        for n in 0..6u32 {
            let i = span * 6 + n;
            let blink = 0.65 + 0.35 * ((time * 3.0 + f64::from(i) * 1.9).sin() as f32);
            glow(painter, point((n as f32 + 0.5) / 6.0) + vec2(0.0, 3.0), 2.6, COLORS[i as usize % COLORS.len()].gamma_multiply(blink));
        }
    }
}

/// Невысокие сугробы вдоль нижнего края.
fn drifts(painter: &egui::Painter, screen: Rect, time: f64) {
    let color = Color32::from_rgb(214, 232, 250).gamma_multiply(0.55);
    let count = (screen.width() / 36.0).ceil() as u32 + 1;
    for i in 0..count {
        let p = pos2(screen.left() + i as f32 * 36.0, screen.bottom() + 22.0);
        painter.circle_filled(p, 24.0 + rnd(i, 50) * 4.0, color);
        let shine = ((time * 2.0 + f64::from(rnd(i, 51)) * 9.0).sin() as f32).max(0.0);
        painter.circle_filled(pos2(p.x + (rnd(i, 52) - 0.5) * 24.0, screen.bottom() - 3.0), 1.8, Color32::WHITE.gamma_multiply(shine));
    }
}

/// Маленькая ёлочка внизу бокового меню.
pub fn nav_tree(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), egui::Sense::hover());
    // На низком окне не вылезаем на пункты меню.
    if ui.is_rect_visible(rect) && ui.clip_rect().contains_rect(rect) {
        tree(&ui.painter_at(rect), rect, ui.input(|i| i.time), rect.center().x);
    }
}

/// Снег и украшения поверх всего окна. Нажатиям мыши не мешает.
pub fn snow(ctx: &egui::Context, screen: Rect, light: bool) {
    // Свёрнутое или неактивное окно не анимируем, чтобы не отнимать ресурсы у игры.
    let awake = ctx.input(|i| i.viewport().minimized != Some(true) && i.viewport().focused != Some(false));
    if awake {
        ctx.request_repaint_after(Duration::from_millis(33));
    }
    let time = ctx.input(|i| i.time);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("holiday_snow")));
    // Голубоватые хлопья видны и на светлой теме.
    let color = if light { Color32::from_rgb(120, 165, 215) } else { Color32::WHITE };
    garland(&painter, screen, time);
    drifts(&painter, screen, time);
    for i in 0..220 {
        let depth = rnd(i, 1);
        let speed = 18.0 + depth * 48.0;
        let height = f64::from(screen.height() + 20.0);
        let y = ((f64::from(rnd(i, 2)) * height + time * f64::from(speed)) % height) as f32 - 10.0;
        let sway = ((time * f64::from(0.4 + rnd(i, 3))) as f32 + rnd(i, 4) * TAU).sin() * (6.0 + depth * 14.0);
        let p = pos2(screen.left() + rnd(i, 5) * screen.width() + sway, screen.top() + y);
        painter.circle_filled(p, 0.8 + depth * 2.0, color.gamma_multiply(0.25 + depth * 0.45));
    }
}

const COLORS: [Color32; 6] = [
    Color32::from_rgb(255, 82, 82),
    Color32::from_rgb(255, 205, 64),
    Color32::from_rgb(90, 200, 255),
    Color32::from_rgb(180, 120, 255),
    Color32::from_rgb(100, 230, 140),
    Color32::from_rgb(255, 130, 200),
];

fn fireworks(painter: &egui::Painter, rect: Rect, time: f64) {
    for slot in 0..7u32 {
        let period = 2.6 + f64::from(rnd(slot, 10)) * 1.4;
        let shifted = time + f64::from(rnd(slot, 11)) * period;
        let shot = (shifted / period) as u32;
        let age = (shifted % period) as f32;
        let seed = shot.wrapping_mul(31).wrapping_add(slot);
        let color = COLORS[(rnd(seed, 12) * COLORS.len() as f32) as usize % COLORS.len()];
        let top = pos2(
            rect.left() + (0.08 + rnd(seed, 13) * 0.84) * rect.width(),
            rect.top() + (0.08 + rnd(seed, 14) * 0.34) * rect.height(),
        );
        let rise = 0.9;
        if age < rise {
            let k = 1.0 - (1.0 - age / rise).powi(2);
            let y = egui::lerp(rect.bottom()..=top.y, k);
            painter.line_segment([pos2(top.x, y + 18.0), pos2(top.x, y)], Stroke::new(2.0, color.gamma_multiply(0.6)));
            glow(painter, pos2(top.x, y), 2.0, color);
            continue;
        }
        let t = age - rise;
        let fade = 1.0 - t / 1.6;
        if fade <= 0.0 {
            continue;
        }
        let size = rect.width().min(rect.height()) * (0.16 + rnd(seed, 15) * 0.14);
        let at = |spark: u32, t: f32| {
            let angle = rnd(spark, seed.wrapping_add(16)) * TAU;
            let reach = size * (0.35 + 0.65 * rnd(spark, seed.wrapping_add(17)).sqrt()) * (1.0 - (-3.2 * t).exp());
            top + vec2(angle.cos() * reach, angle.sin() * reach + 26.0 * t * t)
        };
        for spark in 0..90u32 {
            let p = at(spark, t);
            painter.line_segment([at(spark, (t - 0.09).max(0.0)), p], Stroke::new(1.4, color.gamma_multiply(fade * 0.6)));
            painter.circle_filled(p, 1.8 * fade + 0.4, color.gamma_multiply(fade));
        }
    }
}

/// Салюты, разлетающиеся из надписи в центре.
fn title_fireworks(painter: &egui::Painter, rect: Rect, time: f64) {
    let center = rect.center();
    for slot in 0..8u32 {
        let shifted = time + f64::from(slot) * 0.3;
        let shot = (shifted / 2.4) as u32;
        let age = (shifted % 2.4) as f32;
        let seed = shot.wrapping_mul(53).wrapping_add(slot);
        let color = COLORS[(seed as usize) % COLORS.len()];
        let angle = slot as f32 / 8.0 * TAU + (rnd(seed, 60) - 0.5) * 0.6;
        let end = center + vec2(angle.cos() * rect.width() * 0.34, angle.sin() * rect.height() * 0.36);
        if age < 0.7 {
            let k = 1.0 - (1.0 - age / 0.7).powi(2);
            painter.line_segment([center.lerp(end, (k - 0.18).max(0.0)), center.lerp(end, k)], Stroke::new(2.0, color.gamma_multiply(0.7)));
            glow(painter, center.lerp(end, k), 2.2, color);
            continue;
        }
        let t = age - 0.7;
        let fade = 1.0 - t / 1.3;
        if fade <= 0.0 {
            continue;
        }
        let reach = rect.height() * 0.16 * (1.0 - (-3.5 * t).exp());
        for spark in 0..48u32 {
            let a = spark as f32 / 48.0 * TAU;
            let r = reach * (0.55 + 0.45 * rnd(spark, seed));
            let p = end + vec2(a.cos() * r, a.sin() * r + 22.0 * t * t);
            painter.line_segment([end.lerp(p, 0.82), p], Stroke::new(1.3, color.gamma_multiply(fade * 0.6)));
            painter.circle_filled(p, 1.6 * fade + 0.4, color.gamma_multiply(fade));
        }
    }
}

/// Надпись в центре на светящейся плашке.
fn title(painter: &egui::Painter, rect: Rect, time: f64) {
    let gold = Color32::from_rgb(255, 224, 130);
    let size = (rect.width() * 0.032).clamp(16.0, 30.0);
    let text = painter.layout(tf!("Ёлка и салюты в честь {} года", current_year().unwrap_or_default()), egui::FontId::proportional(size), gold, rect.width() * 0.56);
    let plate = Rect::from_center_size(rect.center(), text.size() + vec2(36.0, 24.0));
    let pulse = 0.6 + 0.4 * ((time * 2.0).sin() as f32);
    painter.rect_filled(plate.expand(8.0), 20.0, gold.gamma_multiply(0.07 * pulse));
    painter.rect_filled(plate, 14.0, Color32::from_rgb(20, 28, 58));
    painter.rect_stroke(plate, 14.0, Stroke::new(1.5, gold.gamma_multiply(0.5 + 0.5 * pulse)), egui::StrokeKind::Inside);
    painter.galley(plate.center() - text.size() / 2.0, text, gold);
}

fn tree(painter: &egui::Painter, rect: Rect, time: f64, x: f32) {
    let h = (rect.height() * 0.78).min(rect.width() * 0.85);
    let base = pos2(x, rect.bottom() - rect.height() * 0.07);
    let up = |k: f32| base.y - h * k;

    painter.rect_filled(Rect::from_min_max(pos2(base.x - h * 0.04, up(0.14)), pos2(base.x + h * 0.04, base.y)), 3.0, Color32::from_rgb(112, 72, 46));

    // Ярусы снизу вверх: (низ, верх, половина ширины) в долях высоты.
    let tiers = [(0.10, 0.43, 0.36), (0.27, 0.60, 0.30), (0.45, 0.76, 0.235), (0.62, 0.91, 0.165)];
    for (i, (lo, hi, half)) in tiers.into_iter().enumerate() {
        let green = Color32::from_rgb(20 + i as u8 * 6, 104 + i as u8 * 14, 62 + i as u8 * 5);
        let sway = (time * 1.3 + i as f64 * 0.5).sin() as f32 * h * 0.004 * (i + 1) as f32;
        let apex = pos2(base.x + sway, up(hi));
        let left = pos2(base.x - h * half, up(lo));
        let right = pos2(base.x + h * half, up(lo));
        painter.add(Shape::convex_polygon(vec![apex, right, left], green, Stroke::NONE));

        // Гирлянда с мигающими огнями.
        for n in 0..=10u32 {
            let k = n as f32 / 10.0;
            let sag = (k * std::f32::consts::PI).sin() * h * 0.045;
            let p = pos2(
                egui::lerp(left.x + h * half * 0.14..=right.x - h * half * 0.14, k),
                up(lo) - h * 0.075 + sag,
            );
            let blink = (0.6 + 0.4 * ((time * 3.0 + f64::from(n + i as u32 * 3) * 1.7).sin() as f32)).clamp(0.2, 1.0);
            glow(painter, p, (h * 0.008).max(2.0), COLORS[(n as usize + i * 2) % COLORS.len()].gamma_multiply(blink));
        }
        // Шары.
        for n in 0..3u32 {
            let p = pos2(base.x + (rnd(n, 20 + i as u32) - 0.5) * h * half * 0.9, up(lo + 0.11 + 0.035 * n as f32));
            painter.circle_filled(p, h * 0.018, COLORS[(i + n as usize * 2 + 1) % COLORS.len()]);
            painter.circle_filled(p - vec2(h * 0.006, h * 0.006), h * 0.005, Color32::from_white_alpha(190));
        }
    }

    // Звезда: пятиугольник и пять лучей.
    let center = pos2(base.x + (time * 1.3 + 1.5).sin() as f32 * h * 0.016, up(0.93));
    let pulse = 1.0 + 0.08 * (time * 2.5).sin() as f32;
    let gold = Color32::from_rgb(255, 214, 70);
    let point = |n: u32, r: f32| {
        let angle = n as f32 * TAU / 10.0 - TAU / 4.0;
        center + vec2(angle.cos(), angle.sin()) * r
    };
    let (outer, inner) = (h * 0.06 * pulse, h * 0.026 * pulse);
    painter.circle_filled(center, outer * 1.7, gold.gamma_multiply(0.16));
    painter.add(Shape::convex_polygon((0..5).map(|n| point(n * 2 + 1, inner)).collect(), gold, Stroke::NONE));
    for n in 0..5 {
        painter.add(Shape::convex_polygon(vec![point(n * 2, outer), point(n * 2 + 1, inner), point(n * 2 + 9, inner)], gold, Stroke::NONE));
    }

    // Подарки под ёлкой.
    for (i, dx) in [-0.30_f32, -0.19, 0.17, 0.29].into_iter().enumerate() {
        let s = h * (0.075 + 0.025 * rnd(i as u32, 30));
        let hop = ((time * 2.4 + i as f64 * 1.6).sin() as f32 - 0.7).max(0.0) * h * 0.09;
        let gift = Rect::from_min_max(pos2(base.x + dx * h - s / 2.0, base.y - s - hop), pos2(base.x + dx * h + s / 2.0, base.y - hop));
        painter.rect_filled(gift, 3.0, COLORS[(i * 2) % COLORS.len()]);
        painter.rect_filled(Rect::from_center_size(gift.center(), vec2(s * 0.16, s)), 0.0, Color32::from_white_alpha(220));
        painter.rect_filled(Rect::from_center_size(gift.center(), vec2(s, s * 0.16)), 0.0, Color32::from_white_alpha(220));
    }
}

/// Звёзды и салюты: фон для «Итогов года».
pub fn backdrop(painter: &egui::Painter, rect: Rect, time: f64) {
    for i in 0..90 {
        let twinkle = 0.35 + 0.3 * ((time * 1.5 + f64::from(rnd(i, 40)) * 6.0).sin() as f32);
        let p = rect.min + vec2(rnd(i, 41) * rect.width(), rnd(i, 42) * rect.height() * 0.75);
        painter.circle_filled(p, 1.0, Color32::WHITE.gamma_multiply(twinkle));
    }
    fireworks(painter, rect, time);
}

/// Содержимое праздничной вкладки.
pub fn scene(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let time = ui.input(|i| i.time);
    // Ночное небо, чтобы салют был виден и на светлой теме.
    painter.rect_filled(rect, 12.0, Color32::from_rgb(11, 17, 38));
    backdrop(&painter, rect, time);
    let ground = Rect::from_min_max(pos2(rect.left(), rect.bottom() - rect.height() * 0.08), rect.max);
    painter.rect_filled(ground, 12.0, Color32::from_rgb(222, 234, 248));
    for x in [0.14, 0.86] {
        let side = Rect::from_min_max(pos2(rect.left(), rect.top()), pos2(rect.left() + rect.width() * 0.34, rect.bottom()));
        tree(&painter, side, time, rect.left() + rect.width() * x);
    }
    title_fireworks(&painter, rect, time);
    title(&painter, rect, time);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_year_from_december_20_to_january_10() {
        // границы по московскому времени
        assert_eq!(holiday_year(1_798_761_600), Some(2027)); // 1 января 2027
        assert_eq!(holiday_year(1_799_614_799), Some(2027)); // 10 января, 23:59:59
        assert_eq!(holiday_year(1_799_614_800), None); // 11 января
        assert_eq!(holiday_year(1_829_249_999), None); // 19 декабря 2027
        assert_eq!(holiday_year(1_829_250_000), Some(2028)); // 20 декабря 2027
        assert_eq!(holiday_year(1_830_297_600), Some(2028)); // 1 января 2028
    }
}
