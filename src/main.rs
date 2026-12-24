#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod clock;
mod engine;
mod schedule;
mod studio;
mod trim;

fn main() -> eframe::Result {
    eframe::run_native(
        "timerecoder",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([940.0, 700.0])
                .with_min_inner_size([700.0, 530.0]),
            ..Default::default()
        },
        Box::new(|context| Ok(Box::new(app::RecorderApp::new(context)))),
    )
}

use eframe::egui;
