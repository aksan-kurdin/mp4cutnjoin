#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod ui;

use app::AvidemuxApp;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("mp4cutnjoin — Avidemux Rust")
            .with_inner_size([1200.0, 780.0])
            .with_min_inner_size([960.0, 620.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "mp4cutnjoin",
        options,
        Box::new(|cc| Ok(Box::new(AvidemuxApp::new(cc)))),
    )
}
