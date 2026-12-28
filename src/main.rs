#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod auth;
mod clock;
mod deck;
mod editor;
mod engine;
mod playback;
mod schedule;
mod startup;
mod studio;
mod theme;
mod tray;
mod trim;
mod updater;

const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/app-icon-128.rgba");

fn main() -> eframe::Result {
    updater::cleanup_old();
    let preview = std::env::args_os().any(|s| s == "--preview")
        || std::env::current_exe().is_ok_and(|exe| {
            exe.file_stem().is_some_and(|s| {
                s == "녹음톡-preview" || s.eq_ignore_ascii_case("timerecoder-preview")
            })
        });
    eframe::run_native(
        if preview {
            concat!(
                "녹음 톡 ",
                env!("CARGO_PKG_VERSION"),
                " · 미리보기 (녹음 꺼짐)"
            )
        } else {
            "녹음 톡"
        },
        eframe::NativeOptions {
            centered: true,
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([760.0, 720.0])
                .with_min_inner_size([660.0, 480.0])
                .with_icon(egui::IconData {
                    rgba: APP_ICON_RGBA.to_vec(),
                    width: 128,
                    height: 128,
                }),
            ..Default::default()
        },
        Box::new(move |context| Ok(Box::new(app::RecorderApp::new(context, preview)))),
    )
}

use eframe::egui;
