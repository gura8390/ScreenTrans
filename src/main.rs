#![windows_subsystem = "windows"]

mod app;
mod autostart;
mod capture;
mod config;
mod gdi;
mod http;
mod mcp;
mod model;
mod ocrclient;
mod overlay;
mod pipeline;
mod selector;
mod shared;
mod tray;
mod ui;
mod winutil;

use std::ptr::null_mut;

fn load_icon() -> Option<std::sync::Arc<eframe::egui::IconData>> {
    let img = image::load_from_memory(include_bytes!("../assets/app.ico"))
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Some(std::sync::Arc::new(eframe::egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    }))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let no_mcp = args.iter().any(|a| a == "--no-mcp");
    let minimized_arg = args.iter().any(|a| a == "--minimized");

    // 单实例互斥；重复启动时唤回已有实例的主窗口
    let _mutex = unsafe {
        let name = winutil::to_wide("Local\\ScreenTrans.SingleInstance");
        windows_sys::Win32::System::Threading::CreateMutexW(null_mut(), 0, name.as_ptr())
    };
    unsafe {
        if windows_sys::Win32::Foundation::GetLastError()
            == windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS
        {
            let class = winutil::to_wide(tray::TRAY_CLASS);
            let hwnd =
                windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(class.as_ptr(), null_mut());
            if !hwnd.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    hwnd,
                    tray::WM_SHOW_MAIN,
                    0,
                    0,
                );
            }
            return;
        }
    }

    let (cfg, notice) = config::Config::load();
    let startup_minimized = minimized_arg || cfg.start_minimized;

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("屏幕实译")
        // 默认窗口逻辑宽度确保内容区 ≥ 980 pt，首启/重启默认完整展示侧栏（窄窗才自动折叠）
        .with_inner_size([1120.0, 720.0])
        .with_min_inner_size([820.0, 540.0])
        .with_visible(!startup_minimized);
    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport,
        ..Default::default()
    };
    let result = ui::run_app(
        "屏幕实译",
        options,
        Box::new(move |cc| {
            let app = app::ScreenTransApp::new(
                cc,
                cfg.clone(),
                notice.clone(),
                no_mcp,
                startup_minimized,
            );
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    );
    if let Err(e) = result {
        let dir = config::log_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("startup-error.log"), format!("{e:#?}"));
    }
}
