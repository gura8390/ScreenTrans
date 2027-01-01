//! 翻译覆盖层：置顶、逐像素 alpha、点击穿透（WS_EX_TRANSPARENT），并排除在屏幕截图之外。

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;

use image::RgbaImage;
use serde::Serialize;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gdi::LayerDib;
use crate::shared::{Region, Shared};
use crate::winutil::{hinstance, to_wide};

#[derive(Clone, Debug, Serialize)]
pub struct OverlayItem {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub text: String,
    pub bg: [u8; 3],
    pub line_h: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct OverlayStyle {
    pub text_mode: String,
    pub font_mode: String,
    pub min_font: f32,
    pub opacity: f32,
}

pub enum OverlayMsg {
    Render {
        region: Region,
        items: Vec<OverlayItem>,
        style: OverlayStyle,
    },
    Hide,
    Shutdown,
}

pub fn spawn_overlay(shared: Arc<Shared>) -> (std::sync::mpsc::Sender<OverlayMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<OverlayMsg>();
    let handle = std::thread::Builder::new()
        .name("overlay".into())
        .spawn(move || worker_loop(shared, rx))
        .expect("spawn overlay");
    (tx, handle)
}

fn worker_loop(shared: Arc<Shared>, rx: std::sync::mpsc::Receiver<OverlayMsg>) {
    let dump_dir: Option<PathBuf> = std::env::var_os("SCREENTRANS_TEST_OVERLAY_DUMP").map(PathBuf::from);
    let mut hwnd: HWND = null_mut();
    if dump_dir.is_none() {
        match unsafe { create_window() } {
            Ok(h) => hwnd = h,
            Err(e) => {
                shared.set_status(|s| s.pipeline_error = format!("覆盖层创建失败：{e}"));
            }
        }
    }
    while let Ok(msg) = rx.recv() {
        match msg {
            OverlayMsg::Render {
                region,
                items,
                style,
            } => {
                if !region.valid() {
                    continue;
                }
                match render_frame(&region, &items, &style) {
                    Ok(dib) => {
                        if let Some(dir) = &dump_dir {
                            if let Err(e) = dump_frame(dir, &region, &dib, &items, true) {
                                shared.set_status(|s| s.pipeline_error = format!("覆盖层转储失败：{e}"));
                            }
                            shared.set_status(|s| s.overlay_visible = true);
                        } else if !hwnd.is_null() {
                            unsafe {
                                SetWindowPos(
                                    hwnd,
                                    HWND_TOPMOST,
                                    region.x,
                                    region.y,
                                    region.w as i32,
                                    region.h as i32,
                                    SWP_NOACTIVATE,
                                );
                            }
                            match dib.update_layered(hwnd, region.x, region.y) {
                                Ok(()) => {
                                    unsafe {
                                        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                                    }
                                    shared.set_status(|s| s.overlay_visible = true);
                                }
                                Err(e) => {
                                    shared.set_status(|s| {
                                        s.overlay_visible = false;
                                        s.pipeline_error = format!("覆盖层绘制失败：{e}");
                                    });
                                }
                            }
                        }
                    }
                    Err(e) => {
                        shared.set_status(|s| s.pipeline_error = format!("覆盖层绘制失败：{e}"));
                    }
                }
            }
            OverlayMsg::Hide => {
                if let Some(dir) = &dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let meta = serde_json::json!({"visible": false});
                    let _ = std::fs::write(dir.join("overlay.json"), meta.to_string());
                }
                if !hwnd.is_null() {
                    unsafe {
                        ShowWindow(hwnd, SW_HIDE);
                    }
                }
                shared.set_status(|s| s.overlay_visible = false);
            }
            OverlayMsg::Shutdown => break,
        }
    }
    if !hwnd.is_null() {
        unsafe {
            DestroyWindow(hwnd);
        }
    }
    shared.set_status(|s| s.overlay_visible = false);
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn create_window() -> Result<HWND, String> {
    unsafe {
        let class = to_wide("ScreenTransOverlay");
        let title = to_wide("屏幕实译覆盖层");
        let hinst = hinstance();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(overlay_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst as HINSTANCE,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        let _ = RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            hinst as HINSTANCE,
            null(),
        );
        if hwnd.is_null() {
            return Err(format!(
                "无法创建覆盖层窗口：{}",
                std::io::Error::last_os_error()
            ));
        }
        // WDA_EXCLUDEFROMCAPTURE：覆盖层不出现在截图里，下一帧截到的仍是原日文。
        let _ = SetWindowDisplayAffinity(hwnd, 0x0000_0011);
        Ok(hwnd)
    }
}

fn text_color(bg: [u8; 3], mode: &str) -> [u8; 3] {
    match mode {
        "black" => [17, 24, 39],
        "white" => [245, 245, 245],
        _ => {
            let luma = (bg[0] as u32 * 77 + bg[1] as u32 * 150 + bg[2] as u32 * 29) >> 8;
            if luma > 150 { [17, 24, 39] } else { [245, 245, 245] }
        }
    }
}

fn font_px(dib: &LayerDib, item: &OverlayItem, avail_w: i32, avail_h: i32, style: &OverlayStyle) -> i32 {
    match style.font_mode.as_str() {
        "14" => return 14,
        "16" => return 16,
        "18" => return 18,
        _ => {}
    }
    let start = ((item.line_h.max(10) as f32) * 0.92).round() as i32;
    let start = start.clamp(10, 48);
    let min = style.min_font.round() as i32;
    let mut px = start;
    while px > min {
        if dib.text_height(&item.text, px, avail_w) <= avail_h {
            return px;
        }
        px -= 1;
    }
    min
}

fn render_frame(
    region: &Region,
    items: &[OverlayItem],
    style: &OverlayStyle,
) -> Result<LayerDib, String> {
    let mut dib = LayerDib::new(region.w, region.h)?;
    let w = region.w as i32;
    let h = region.h as i32;
    for item in items {
        let x0 = item.x.max(0);
        let y0 = item.y.max(0);
        let x1 = (item.x + item.w as i32).min(w);
        let y1 = (item.y + item.h as i32).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let bg = item.bg;
        dib.fill_bgra(x0, y0, x1 - x0, y1 - y0, [bg[2], bg[1], bg[0], 255]);
        let avail_w = (x1 - x0 - 4).max(8);
        let avail_h = (y1 - y0 - 2).max(8);
        let px = font_px(&dib, item, avail_w, avail_h, style);
        let fg = text_color(bg, &style.text_mode);
        dib.draw_text(
            x0 + 2,
            y0 + 1,
            avail_w,
            avail_h,
            &item.text,
            px,
            fg,
            bg,
            true,
            false,
        );
    }
    dib.scale_alpha(style.opacity);
    Ok(dib)
}

fn dump_frame(
    dir: &Path,
    region: &Region,
    dib: &LayerDib,
    items: &[OverlayItem],
    visible: bool,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建转储目录失败：{e}"))?;
    let (w, h) = (dib.w as u32, dib.h as u32);
    let mut img = RgbaImage::new(w, h);
    let bytes = dib.bytes();
    for (i, px) in bytes.chunks_exact(4).enumerate() {
        let a = px[3] as u32;
        let (r, g, b) = if a > 0 {
            (
                ((px[2] as u32 * 255) / a).min(255) as u8,
                ((px[1] as u32 * 255) / a).min(255) as u8,
                ((px[0] as u32 * 255) / a).min(255) as u8,
            )
        } else {
            (0, 0, 0)
        };
        let x = (i as u32) % w;
        let y = (i as u32) / w;
        img.put_pixel(x, y, image::Rgba([r, g, b, a as u8]));
    }
    img.save(dir.join("overlay.png"))
        .map_err(|e| format!("保存覆盖层 PNG 失败：{e}"))?;
    let meta = serde_json::json!({
        "visible": visible,
        "region": region,
        "items": items,
    });
    std::fs::write(dir.join("overlay.json"), meta.to_string())
        .map_err(|e| format!("保存覆盖层元数据失败：{e}"))?;
    Ok(())
}
