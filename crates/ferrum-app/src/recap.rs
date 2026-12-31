//! «Итоги года»: анимированный ролик внутри лаунчера по статистике сессий.
//! Каждый год открывается сам с 20 декабря и доступен из меню до конца января.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Shape, Stroke};
use ferrum_core::paths::Paths;
use ferrum_core::stats::{self, Summary};
use ferrum_core::tf;

use crate::i18n::tr;

/// Первый год, за который собирается статистика.
const FIRST_YEAR: i64 = 2027;
const SLIDES: usize = 8;
const SLIDE_SECS: f64 = 7.0;

const GOLD: Color32 = Color32::from_rgb(255, 224, 130);
const PALETTE: [Color32; 6] = [
    Color32::from_rgb(255, 138, 76),
    Color32::from_rgb(90, 200, 255),
    Color32::from_rgb(100, 230, 140),
    Color32::from_rgb(180, 120, 255),
    Color32::from_rgb(255, 205, 64),
    Color32::from_rgb(255, 110, 160),
];

#[derive(Clone)]
struct State {
    data: Arc<Summary>,
    year: i64,
    time: f64,
    paused: bool,
}

fn key() -> egui::Id {
    egui::Id::unique("year_recap")
}

/// За какой год сейчас можно смотреть итоги: с 20 декабря по 31 января.
fn recap_year(unix_secs: u64) -> Option<i64> {
    let (year, month, day) = stats::civil((unix_secs as i64 + 3 * 3600).div_euclid(86_400));
    let recap = match (month, day) {
        (12, 20..) => year,
        (1, _) => year - 1,
        _ => return None,
    };
    (recap >= FIRST_YEAR).then_some(recap)
}

pub fn year() -> Option<i64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    recap_year(now).or_else(|| preview().then_some(FIRST_YEAR))
}

/// Просмотр заранее в отладочной сборке: `FERRUM_RECAP_PREVIEW=1`.
fn preview() -> bool {
    cfg!(debug_assertions) && std::env::var_os("FERRUM_RECAP_PREVIEW").is_some()
}

pub fn open(ctx: &egui::Context, paths: &Paths, year: i64) {
    let data = Arc::new(stats::summarize(&stats::load(paths), year));
    ctx.data_mut(|d| d.insert_temp(key(), State { data, year, time: 0.0, paused: false }));
}

/// Рисует ролик, если он открыт; один раз открывает его сам, когда пришло время.
pub fn show(ctx: &egui::Context, paths: &Paths, game_running: bool) {
    if let Some(year) = year().filter(|_| !game_running) {
        let seen = paths.root.join(".stats").join(format!("recap-{year}-seen"));
        // открываем, только если за год есть что показать
        if !seen.exists() && stats::summarize(&stats::load(paths), year).sessions > 0 && std::fs::write(&seen, b"").is_ok() {
            open(ctx, paths, year);
        }
    }
    let Some(mut state) = ctx.data(|d| d.get_temp::<State>(key())) else { return };
    let total = SLIDES as f64 * SLIDE_SECS;
    if !state.paused {
        state.time = (state.time + f64::from(ctx.input(|i| i.stable_dt).min(0.1))).min(total - 0.01);
    }
    ctx.request_repaint();
    let screen = ctx.content_rect();
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    egui::Area::new(egui::Id::unique("year_recap_area")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        ui.allocate_rect(screen, egui::Sense::click_and_drag()); // не пропускаем нажатия к лаунчеру
        let painter = ui.painter().clone();
        painter.rect_filled(screen, 0.0, Color32::from_rgb(11, 17, 38));
        let now = ui.input(|i| i.time);
        crate::holiday::backdrop(&painter, screen, now);
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(120));
        let index = (state.time / SLIDE_SECS) as usize;
        let local = (state.time % SLIDE_SECS) as f32;
        slide(&painter, screen.shrink2(vec2(60.0, 80.0)), &state.data, state.year, index, local);

        // полоски прогресса сверху
        let w = (screen.width() - 80.0) / SLIDES as f32;
        for i in 0..SLIDES {
            let bar = Rect::from_min_size(pos2(screen.left() + 40.0 + i as f32 * w, screen.top() + 22.0), vec2(w - 6.0, 4.0));
            painter.rect_filled(bar, 2.0, Color32::from_white_alpha(50));
            let done = ((state.time / SLIDE_SECS) as f32 - i as f32).clamp(0.0, 1.0);
            painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * done, 4.0)), 2.0, GOLD);
        }

        let buttons = Rect::from_center_size(pos2(screen.center().x, screen.bottom() - 34.0), vec2(420.0, 30.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(buttons), |ui| {
            ui.horizontal(|ui| {
                if ui.button(tr("Назад")).clicked() {
                    state.time = (index.saturating_sub(1)) as f64 * SLIDE_SECS;
                }
                if ui.button(if state.paused { tr("Продолжить") } else { tr("Пауза") }).clicked() {
                    state.paused = !state.paused;
                }
                if ui.button(tr("Дальше")).clicked() {
                    state.time = ((index + 1).min(SLIDES - 1)) as f64 * SLIDE_SECS;
                }
                if ui.button(tr("Сначала")).clicked() {
                    state.time = 0.0;
                }
                close |= ui.button(tr("Закрыть")).clicked();
            });
        });
    });
    ctx.data_mut(|d| {
        if close {
            d.remove::<State>(key());
        } else {
            d.insert_temp(key(), state);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recap_returns_every_year() {
        assert_eq!(recap_year(1_798_761_600), None); // январь 2027: статистики за 2026 нет
        assert_eq!(recap_year(1_829_250_000), Some(2027)); // 20 декабря 2027
        assert_eq!(recap_year(1_832_965_199), Some(2027)); // 31 января 2028
        assert_eq!(recap_year(1_832_965_200), None);
        assert_eq!(recap_year(1_860_872_400), Some(2028)); // 20 декабря 2028
    }
}

fn hours(secs: u64) -> String {
    tf!("{} ч {} мин", secs / 3600, secs % 3600 / 60)
}

fn text(p: &egui::Painter, at: egui::Pos2, value: impl ToString, size: f32, color: Color32) {
    p.text(at, Align2::CENTER_CENTER, value, FontId::proportional(size), color);
}

/// Растущие столбики; самый высокий выделен золотом.
fn bars(p: &egui::Painter, rect: Rect, values: &[u64], labels: &[String], grow: f32, a: f32) {
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    let w = rect.width() / values.len() as f32;
    for (i, &v) in values.iter().enumerate() {
        let delay = i as f32 / values.len() as f32 * 0.4;
        let k = ((grow - delay) / 0.6).clamp(0.0, 1.0);
        let k = 1.0 - (1.0 - k).powi(3);
        let h = (rect.height() - 40.0) * (v as f32 / max as f32) * k;
        let x = rect.left() + i as f32 * w;
        let base = rect.bottom() - 20.0;
        let color = if v == max { GOLD } else { PALETTE[1] };
        p.rect_filled(Rect::from_min_max(pos2(x + w * 0.15, base - h), pos2(x + w * 0.85, base)), 4.0, color.gamma_multiply(a));
        text(p, pos2(x + w / 2.0, rect.bottom() - 8.0), &labels[i], 13.0, Color32::WHITE.gamma_multiply(a));
        if v > 0 && w > 34.0 {
            text(p, pos2(x + w / 2.0, base - h - 10.0), v / 3600, 13.0, color.gamma_multiply(a));
        }
    }
}

/// Кольцевая диаграмма с легендой.
fn donut(p: &egui::Painter, rect: Rect, items: &[(String, u64)], grow: f32, a: f32) {
    let shown: Vec<_> = items.iter().take(5).collect();
    let total = shown.iter().map(|i| i.1).sum::<u64>().max(1) as f32;
    let radius = (rect.height() * 0.4).min(rect.width() * 0.2);
    let center = pos2(rect.left() + rect.width() * 0.27, rect.center().y);
    let sweep = (grow / 0.8).clamp(0.0, 1.0) * std::f32::consts::TAU;
    let mut start = 0.0;
    for (i, (name, secs)) in shown.iter().enumerate() {
        let end = start + *secs as f32 / total * std::f32::consts::TAU;
        let color = PALETTE[i % PALETTE.len()].gamma_multiply(a);
        let until = end.min(sweep);
        if until > start {
            let steps = ((until - start) * 30.0).ceil().max(2.0) as usize;
            let points = (0..=steps)
                .map(|n| {
                    let angle = start + (until - start) * n as f32 / steps as f32 - std::f32::consts::FRAC_PI_2;
                    center + vec2(angle.cos(), angle.sin()) * radius
                })
                .collect();
            p.add(Shape::line(points, Stroke::new(radius * 0.38, color)));
        }
        start = end;
        let y = rect.center().y - shown.len() as f32 * 16.0 + i as f32 * 32.0;
        let x = rect.left() + rect.width() * 0.52;
        p.circle_filled(pos2(x, y), 7.0, color);
        let short: String = name.chars().take(28).collect();
        p.text(pos2(x + 16.0, y), Align2::LEFT_CENTER, format!("{short} — {}", hours(*secs)), FontId::proportional(16.0), Color32::WHITE.gamma_multiply(a));
    }
}

fn slide(p: &egui::Painter, rect: Rect, s: &Summary, year: i64, index: usize, t: f32) {
    // плавное появление и уход
    let a = (t / 0.5).min((SLIDE_SECS as f32 - t) / 0.5).clamp(0.0, 1.0);
    let a = if index == SLIDES - 1 { (t / 0.5).min(1.0) } else { a };
    let grow = (t / 2.5).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - grow).powi(3);
    let c = rect.center() + vec2(0.0, (1.0 - (t / 0.6).min(1.0)) * 24.0);
    let white = Color32::WHITE.gamma_multiply(a);
    let gold = GOLD.gamma_multiply(a);
    let big = (rect.width() * 0.07).clamp(28.0, 64.0);
    let title = |value: String| text(p, pos2(c.x, rect.top() + 10.0), value, 28.0, gold);
    let chart = Rect::from_min_max(pos2(rect.left(), rect.top() + 56.0), rect.max);
    if s.sessions == 0 {
        text(p, c, tr("За этот год пока нет сыгранных сессий"), 26.0, white);
        return;
    }
    match index {
        0 => {
            text(p, c - vec2(0.0, 30.0), tf!("Ваш {} год в Ferrum", year), big, gold);
            text(p, c + vec2(0.0, 40.0), tr("Вспомним, как это было"), 22.0, white);
        }
        1 => {
            title(tr("Всего в игре").to_string());
            text(p, c - vec2(0.0, 20.0), hours((s.total_secs as f32 * ease) as u64), big, white);
            text(p, c + vec2(0.0, 50.0), tf!("Сессий: {} · дней с игрой: {}", s.sessions, s.active_days), 22.0, gold);
        }
        2 => {
            title(tr("Самая долгая сессия").to_string());
            if let Some(l) = &s.longest {
                text(p, c - vec2(0.0, 30.0), hours((l.secs as f32 * ease) as u64), big, white);
                text(p, c + vec2(0.0, 40.0), format!("{:02}.{:02} · {}", s.longest_date.0, s.longest_date.1, l.instance), 22.0, gold);
            }
        }
        3 => {
            let names = ["янв", "фев", "мар", "апр", "май", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];
            let labels: Vec<String> = names.iter().map(|m| tr(m).to_string()).collect();
            let best = (0..12).max_by_key(|&i| s.months[i]).unwrap_or(0);
            title(tf!("Самый игровой месяц: {}", labels[best]));
            bars(p, chart, &s.months, &labels, grow, a);
        }
        4 => {
            title(tr("Когда вы играли (часы по дням недели и времени суток)").to_string());
            let days: Vec<String> = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"].iter().map(|d| tr(d).to_string()).collect();
            let clock: Vec<String> = (0..24).map(|h| h.to_string()).collect();
            let (top, bottom) = chart.split_top_bottom_at_fraction(0.5);
            bars(p, top, &s.weekdays, &days, grow, a);
            bars(p, bottom, &s.hours, &clock, grow, a);
        }
        5 => {
            title(tr("Любимые сборки").to_string());
            donut(p, chart, &s.instances, grow, a);
        }
        6 => {
            title(tr("Версии и загрузчики").to_string());
            donut(p, chart, &s.versions, grow, a);
        }
        _ => {
            title(tr("Итог").to_string());
            let favorite = s.instances.first().map(|i| i.0.as_str()).unwrap_or("—");
            let lines = [
                tf!("Наиграно: {}", hours(s.total_secs)),
                tf!("Любимая сборка: {}", favorite),
                tf!("Дней подряд: {}", s.streak),
                tf!("Вылетов пережито: {}", s.crashes),
                tr("С наступающим новым годом!").to_string(),
            ];
            for (i, line) in lines.iter().enumerate() {
                let show = (t - i as f32 * 0.4).clamp(0.0, 1.0);
                text(p, pos2(c.x, c.y - 80.0 + i as f32 * 42.0), line, 24.0, white.gamma_multiply(show));
            }
        }
    }
}
