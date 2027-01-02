//! 翻译覆盖层：置顶、逐像素 alpha、点击穿透（WS_EX_TRANSPARENT），并排除在屏幕截图之外。
//!
//! 线程模型：覆盖层线程创建窗口后运行标准 Win32 消息循环（GetMessageW 阻塞，空闲零 CPU，
//! 不再阻塞系统广播消息）；发送方 `send_overlay_msg` 先投递通道消息，再向窗口 PostMessage
//! 一个 `WM_OVERLAY_RENDER` 唤醒消息泵处理。DIB 缓冲按选区尺寸复用，避免每次重绘重建 GDI 对象。

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use image::RgbaImage;
use serde::Serialize;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gdi::LayerDib;
use crate::shared::{Region, Shared};
use crate::winutil::{hinstance, to_wide};

/// 发送方 → 覆盖层线程的唤醒消息（覆盖层线程在 GetMessageW 中阻塞等待）。
const WM_OVERLAY_RENDER: u32 = WM_APP + 10;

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

/// 向覆盖层线程投递消息并唤醒其消息循环。返回通道是否仍连通。
pub fn send_overlay_msg(shared: &Shared, msg: OverlayMsg) -> bool {
    let tx = shared.overlay_tx.lock().unwrap().clone();
    let ok = if let Some(tx) = tx {
        tx.send(msg).is_ok()
    } else {
        false
    };
    if ok {
        let h = shared.overlay_hwnd.load(Ordering::SeqCst);
        if h != 0 {
            unsafe {
                PostMessageW(h as HWND, WM_OVERLAY_RENDER, 0, 0);
            }
        }
    }
    ok
}

pub fn spawn_overlay(shared: Arc<Shared>) -> (std::sync::mpsc::Sender<OverlayMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<OverlayMsg>();
    let handle = std::thread::Builder::new()
        .name("overlay".into())
        .spawn(move || worker_loop(shared, rx))
        .expect("spawn overlay");
    (tx, handle)
}

struct OverlayWorker {
    shared: Arc<Shared>,
    dump_dir: Option<PathBuf>,
    hwnd: HWND,
    dib: Option<LayerDib>,
    last: Option<(Region, Vec<OverlayItem>, OverlayStyle)>,
}

impl OverlayWorker {
    fn new(shared: Arc<Shared>, dump_dir: Option<PathBuf>, hwnd: HWND) -> Self {
        Self {
            shared,
            dump_dir,
            hwnd,
            dib: None,
            last: None,
        }
    }

    /// 处理一条消息；返回 false 表示应退出线程（Shutdown）。
    fn handle(&mut self, msg: OverlayMsg) -> bool {
        match msg {
            OverlayMsg::Render {
                region,
                items,
                style,
            } => {
                if !region.valid() {
                    return true;
                }
                self.last = Some((region, items.clone(), style.clone()));
                self.render_now(&region, &items, &style);
                true
            }
            OverlayMsg::Hide => {
                self.last = None;
                if let Some(dir) = &self.dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let meta = serde_json::json!({"visible": false});
                    let _ = std::fs::write(dir.join("overlay.json"), meta.to_string());
                }
                if !self.hwnd.is_null() {
                    unsafe {
                        ShowWindow(self.hwnd, SW_HIDE);
                    }
                }
                self.shared.set_status(|s| s.overlay_visible = false);
                true
            }
            OverlayMsg::Shutdown => {
                if !self.hwnd.is_null() {
                    unsafe {
                        DestroyWindow(self.hwnd);
                    }
                }
                self.shared.set_status(|s| s.overlay_visible = false);
                false
            }
        }
    }

    fn rerender_last(&mut self) {
        if let Some((region, items, style)) = self.last.clone() {
            self.render_now(&region, &items, &style);
        }
    }

    fn render_now(&mut self, region: &Region, items: &[OverlayItem], style: &OverlayStyle) {
        let mut dib = match self.dib.take() {
            Some(d) if d.w == region.w.max(1) as i32 && d.h == region.h.max(1) as i32 => d,
            _ => match LayerDib::new(region.w, region.h) {
                Ok(d) => d,
                Err(e) => {
                    self.shared
                        .set_status(|s| s.pipeline_error = format!("覆盖层绘制失败：{e}"));
                    return;
                }
            },
        };
        if let Err(e) = render_into(&mut dib, region, items, style) {
            self.dib = Some(dib);
            self.shared
                .set_status(|s| s.pipeline_error = format!("覆盖层绘制失败：{e}"));
            return;
        }
        if let Some(dir) = &self.dump_dir {
            if let Err(e) = dump_frame(dir, region, &dib, items, true) {
                self.shared
                    .set_status(|s| s.pipeline_error = format!("覆盖层转储失败：{e}"));
            }
            self.shared.set_status(|s| s.overlay_visible = true);
            self.dib = Some(dib);
            return;
        }
        if self.hwnd.is_null() {
            self.dib = Some(dib);
            return;
        }
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                region.x,
                region.y,
                region.w as i32,
                region.h as i32,
                SWP_NOACTIVATE,
            );
        }
        match dib.update_layered(self.hwnd, region.x, region.y) {
            Ok(()) => {
                unsafe {
                    ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
                self.shared.set_status(|s| s.overlay_visible = true);
            }
            Err(e) => {
                self.shared.set_status(|s| {
                    s.overlay_visible = false;
                    s.pipeline_error = format!("覆盖层绘制失败：{e}");
                });
            }
        }
        self.dib = Some(dib);
    }
}

fn worker_loop(shared: Arc<Shared>, rx: std::sync::mpsc::Receiver<OverlayMsg>) {
    let dump_dir: Option<PathBuf> = std::env::var_os("SCREENTRANS_TEST_OVERLAY_DUMP").map(PathBuf::from);
    if let Some(dir) = dump_dir {
        // 测试转储模式：不创建窗口，阻塞等待消息（空闲零 CPU）
        let mut w = OverlayWorker::new(shared.clone(), Some(dir), null_mut());
        while let Ok(msg) = rx.recv() {
            if !w.handle(msg) {
                break;
            }
        }
        shared.set_status(|s| s.overlay_visible = false);
        return;
    }
    let hwnd = match unsafe { create_window() } {
        Ok(h) => h,
        Err(e) => {
            shared.set_status(|s| s.pipeline_error = format!("覆盖层创建失败：{e}"));
            // 无窗口可泵消息：阻塞等待直到 Shutdown，避免空转
            loop {
                match rx.recv() {
                    Ok(OverlayMsg::Shutdown) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            return;
        }
    };
    shared.overlay_hwnd.store(hwnd as isize, Ordering::SeqCst);
    let mut w = OverlayWorker::new(shared.clone(), None, hwnd);
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if r <= 0 {
            break;
        }
        if msg.message == WM_OVERLAY_RENDER {
            // 取出本轮投递的所有覆盖层消息（最后一次 Render/Hide 生效）
            let mut keep_going = true;
            while let Ok(m) = rx.try_recv() {
                if !w.handle(m) {
                    keep_going = false;
                    break;
                }
            }
            if !keep_going {
                break;
            }
        } else if msg.message == WM_DISPLAYCHANGE
            || msg.message == WM_SETTINGCHANGE
            || msg.message == WM_DPICHANGED
        {
            // 显示设置变化后按最近一次样式/内容重绘（重新置顶、重新定位）
            w.rerender_last();
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        } else {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    shared.overlay_hwnd.store(0, Ordering::SeqCst);
    // 若循环因外部原因退出（如窗口已被销毁），确保清理窗口
    if !w.hwnd.is_null() && unsafe { IsWindow(w.hwnd) } != 0 {
        unsafe {
            DestroyWindow(w.hwnd);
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
    unsafe {
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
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

/// 在已清空的 DIB 上绘制覆盖层内容（缓冲由调用方复用）。
fn render_into(
    dib: &mut LayerDib,
    region: &Region,
    items: &[OverlayItem],
    style: &OverlayStyle,
) -> Result<(), String> {
    dib.clear_all();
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
        // 极窄/极矮文本框只铺底色，不绘制文字（避免原实现 .max(8) 把文字画到框外）
        let avail_w = x1 - x0 - 4;
        let avail_h = y1 - y0 - 2;
        if avail_w < 8 || avail_h < 8 {
            continue;
        }
        let px = font_px(dib, item, avail_w, avail_h, style);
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
    Ok(())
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
