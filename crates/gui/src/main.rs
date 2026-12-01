#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod jobs;
mod overlay;
mod rate;
mod settings;
mod time_field;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TwitchVodStudio")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([860.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native("TwitchVodStudio", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
