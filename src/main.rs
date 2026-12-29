#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;
use rdp_tabs::{app::App, keyboard, titlebar};
use winit::{
    platform::windows::EventLoopBuilderExtWindows as _,
    raw_window_handle::{HasWindowHandle as _, RawWindowHandle},
};

fn main() {
    if let Err(e) = run() {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("RDP Tabs 無法啟動")
            .set_description(&e)
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let dir = std::env::var_os("RDP_TABS_DATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("RdpTabs")))
        .ok_or("找不到 APPDATA 資料夾")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("無法建立 {}：{e}", dir.display()))?;
    let app = App::new(&dir)?;

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).map_err(|e| format!("無法讀取圖示：{e}"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 420.0])
            .with_icon(icon),
        event_loop_builder: Some(Box::new(|b| {
            b.with_msg_hook(keyboard::hook);
        })),
        ..Default::default()
    };
    eframe::run_native(
        "RDP Tabs",
        options,
        Box::new(|cc| {
            app.setup(&cc.egui_ctx);
            if let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) {
                titlebar::install(h.hwnd.get());
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| format!("無法建立視窗：{e}"))
}
