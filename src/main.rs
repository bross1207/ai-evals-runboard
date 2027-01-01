// Don't open a console window alongside the app on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod diff;
mod event;
mod feedback;
mod host;
mod lab;
mod lab_view;
mod prices;
mod store;
mod trends;
mod watcher;

use std::path::PathBuf;

use eframe::egui;

/// Folder to watch: the first command-line argument, else `RUNBOARD_DIR`,
/// else `~/.runboard/runs` (the default emitters write to; see SPEC.md).
fn runs_folder() -> PathBuf {
    if let Some(arg) = std::env::args_os().nth(1) {
        return PathBuf::from(arg);
    }
    if let Some(dir) = std::env::var_os("RUNBOARD_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".runboard")
        .join("runs")
}

/// The app icon, embedded in the binary. It shows in the Dock while the app
/// runs; without it eframe would show its own default icon there.
fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png"))
        .expect("assets/icon-256.png is a valid PNG")
}

fn main() -> eframe::Result {
    let folder = runs_folder();
    // Make the default location exist so emitters and the app agree on it.
    let _ = std::fs::create_dir_all(&folder);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Runboard")
            .with_icon(app_icon())
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Runboard",
        options,
        Box::new(move |cc| {
            industrial_egui_theme::apply(&cc.egui_ctx);
            Ok(Box::new(app::RunboardApp::new(cc, folder)))
        }),
    )
}
