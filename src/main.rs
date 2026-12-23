#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod afx;
mod anim;
mod app;
mod audio;
mod cache;
mod clean;
mod comp;
mod cst;
mod decode;
mod export;
mod ff;
mod fx;
mod grade;
mod loud;
mod lut;
mod mf;
mod monitor;
mod motion;
mod nvafx;
mod player;
mod project;
mod onnx;
mod smart;
mod srt;
mod text;
mod timeline;
mod track;

use eframe::egui;

/// The windows' icon (the program file's own is put in by build.rs).
fn icon() -> std::sync::Arc<egui::IconData> {
    static ICON: std::sync::LazyLock<std::sync::Arc<egui::IconData>> = std::sync::LazyLock::new(|| eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("our own icon").into());
    ICON.clone()
}

fn main() -> eframe::Result {
    // Says "RustCut is open" to the installer (AppMutex in tools/installer.iss); Windows drops it when the program ends.
    let _ = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("RustCutIsOpen")) };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustCut")
            .with_icon(icon())
            .with_inner_size([1600.0, 900.0])
            .with_maximized(true)
            .with_min_inner_size([1000.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native("RustCut", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
