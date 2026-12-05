//! Показ описаний проектов (блоки из `ferrum_core::richtext`) средствами egui.
use eframe::egui;
use ferrum_core::richtext::{Block, Span};

fn spans(ui: &mut egui::Ui, s: &[Span], size: Option<f32>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for sp in s {
            let mut t = egui::RichText::new(&sp.text);
            if sp.bold {
                t = t.strong();
            }
            if sp.italic {
                t = t.italics();
            }
            if sp.code {
                t = t.code();
            }
            if let Some(sz) = size {
                t = t.size(sz);
            }
            match sp.link.as_deref().filter(|u| u.starts_with("http")) {
                Some(u) => {
                    ui.hyperlink_to(t, u);
                }
                None => {
                    ui.label(t);
                }
            }
        }
    });
}

pub fn render_blocks(ui: &mut egui::Ui, blocks: &[Block], image: &mut dyn FnMut(&str) -> Option<(egui::TextureId, egui::Vec2)>) {
    for (i, b) in blocks.iter().enumerate() {
        match b {
            Block::Heading(n, s) => {
                ui.add_space(8.0);
                spans(ui, s, Some(match n {
                    1 => 22.0,
                    2 => 19.0,
                    3 => 17.0,
                    _ => 15.0,
                }));
                ui.add_space(2.0);
            }
            Block::Para(s) => {
                spans(ui, s, None);
                ui.add_space(6.0);
            }
            Block::Item(d, s) => {
                ui.horizontal_top(|ui| {
                    ui.add_space(10.0 + 16.0 * *d as f32);
                    ui.label("•");
                    ui.vertical(|ui| spans(ui, s, None));
                });
            }
            Block::Quote(s) => {
                ui.indent(("q", i), |ui| spans(ui, s, None));
                ui.add_space(6.0);
            }
            Block::Code(c) => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(egui::RichText::new(c).monospace()).wrap());
                });
                ui.add_space(6.0);
            }
            Block::Image(url) => {
                match image(url) {
                    Some((id, size)) => {
                        let w = size.x.min(ui.available_width()).min(640.0);
                        ui.add(egui::Image::new((id, egui::vec2(w, w * size.y / size.x.max(1.0)))));
                    }
                    None => {
                        ui.weak("…");
                    }
                }
                ui.add_space(6.0);
            }
            Block::Rule => {
                ui.separator();
            }
        }
    }
}
