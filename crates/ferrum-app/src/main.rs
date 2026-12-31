// В релизе под Windows скрываем консольное окно.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]


mod app;
mod doctor;
mod game_run;
mod holiday;
mod recap;
mod i18n;
mod i18n_en;
mod richtext_ui;
#[cfg(windows)]
mod tray;
mod tab_backup;
mod tab_bisect;
mod tab_custom;
mod tab_friends;
mod tab_network;
mod tab_packs;
mod tab_play;
mod tab_server;
mod tab_settings;
mod tab_store;
mod tab_updates;
mod theme;
mod ui_components;

use std::sync::Arc;

fn main() -> eframe::Result {
    i18n::init();
    let rt = Arc::new(tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("не удалось создать runtime"));
    let _guard = rt.enter();
    let mut viewport = eframe::egui::ViewportBuilder::default().with_inner_size([1080.0, 660.0]).with_min_inner_size([820.0, 520.0]).with_clamp_size_to_monitor_size(true).with_title("Ferrum Launcher");
    // иконка окна (панель задач/заголовок); иконка самого .exe встраивается в build.rs
    if let Some(([w, h], rgba)) = ferrum_core::instance::decode_thumbnail(include_bytes!("../assets/icon.png"), 256) {
        viewport = viewport.with_icon(eframe::egui::IconData { rgba, width: w as u32, height: h as u32 });
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Ferrum Launcher", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, rt.clone())))))
}
