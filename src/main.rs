#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod afx;
mod anim;
mod app;
mod audio;
mod cache;
mod carry;
mod clean;
mod comp;
mod cst;
mod decode;
mod edl;
mod enhance;
mod export;
mod ff;
mod flow;
mod fx;
mod grade;
mod hdr;
mod loud;
mod lut;
mod matte;
mod mcp;
mod mf;
mod monitor;
mod mp4;
mod motion;
mod nest;
mod nvafx;
mod player;
mod project;
mod onnx;
mod pack;
mod caption;
mod smart;
mod speech;
mod srt;
mod text;
mod timeline;
mod track;
mod update;

use eframe::egui;

/// The windows' icon (the program file's own is put in by build.rs).
fn icon() -> std::sync::Arc<egui::IconData> {
    static ICON: std::sync::LazyLock<std::sync::Arc<egui::IconData>> = std::sync::LazyLock::new(|| eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("our own icon").into());
    ICON.clone()
}

fn main() -> eframe::Result {
    // Started by an AI app, to talk to the window that's open: no window of its own.
    if std::env::args().nth(1).is_some_and(|a| a == "--mcp") {
        mcp::bridge();
        return Ok(());
    }
    // Says "RustCut is open" to the installer (AppMutex in tools/installer.iss); Windows drops it when the program ends.
    let open = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("RustCutIsOpen")) };
    // SAFETY: reads this thread's last error, which the call above set.
    let second = open.is_ok() && unsafe { windows::Win32::Foundation::GetLastError() } == windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    app::ONLY_WINDOW.store(!second, std::sync::atomic::Ordering::Relaxed);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustCut")
            .with_icon(icon())
            .with_inner_size([1600.0, 900.0])
            .with_maximized(true)
            .with_min_inner_size([1000.0, 600.0]),
        ..Default::default()
    };
    let end = eframe::run_native("RustCut", options, Box::new(|cc| {
        let mut app = app::App::new(cc);
        app.first_start(&cc.egui_ctx);
        Ok(Box::new(app))
    }));
    if let Ok(open) = open {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(open) }; // the update would wait for it
    }
    update::hand_over();
    end
}
