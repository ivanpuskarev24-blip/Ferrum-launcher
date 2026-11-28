// В релизе под Windows скрываем консольное окно.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod doctor;
mod tab_custom;
mod tab_network;
mod tab_play;
mod tab_server;
mod tab_settings;
mod tab_store;
mod theme;

use std::sync::Arc;

fn main() -> eframe::Result {
    let rt = Arc::new(tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("не удалось создать runtime"));
    let _guard = rt.enter();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1180.0, 760.0]).with_min_inner_size([900.0, 560.0]).with_title("Ferrum Launcher"),
        ..Default::default()
    };
    eframe::run_native("Ferrum Launcher", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, rt.clone())))))
}
