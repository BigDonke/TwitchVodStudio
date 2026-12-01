#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod jobs;
mod overlay;
mod rate;
mod settings;
mod time_field;

use eframe::egui;

fn main() -> eframe::Result {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TwitchVodStudio")
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([860.0, 600.0]),
        ..Default::default()
    };
    // Dev hooks for screenshots: TVS_POS=x,y and TVS_SIZE=w,h place the window, TVS_DATA=<dir> keeps settings there
    if let Some(p) = env_pair("TVS_POS") {
        options.viewport = options.viewport.with_position(p);
    }
    if let Some(s) = env_pair("TVS_SIZE") {
        options.viewport = options.viewport.with_inner_size(s);
    }
    if let Some(dir) = std::env::var_os("TVS_DATA") {
        options.persistence_path = Some(dir.into());
    }
    eframe::run_native("TwitchVodStudio", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

fn env_pair(name: &str) -> Option<[f32; 2]> {
    let v = std::env::var(name).ok()?;
    let (a, b) = v.split_once(',')?;
    Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
}
