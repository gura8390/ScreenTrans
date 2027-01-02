//! 全屏选区遮罩：鼠标拖拽选择翻译区域，Esc / 右键取消。
//!
//! 生命周期：`start_selection` 启动一个线程 → 创建全屏分层窗口 → 消息循环 →
//! 选择完成 / 取消 / 失焦 / WM_CLOSE 时 `finish()` 销毁窗口（WM_DESTROY 中
//! `PostQuitMessage(0)`）→ `GetMessageW` 返回 0 → 线程退出并回收状态对象。

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::gdi::LayerDib;
use crate::shared::{Region, Shared};
use crate::winutil::{hinstance, to_wide};

const ACCENT: [u8; 4] = [0xEB, 0x6F, 0x1F, 255]; // BGRA #1F6FEB
const PANEL_BG: [u8; 4] = [0x1B, 0x14, 0x0F, 255]; // BGRA #0F141B
const PANEL_FG: [u8; 3] = [0xF2, 0xF5, 0xFA];
const WA_INACTIVE: u32 = 0;

/// 启动一次全屏选区。条件不满足时返回中文原因（不静默忽略）。
pub fn start_selection(shared: Arc<Shared>) -> Result<(), String> {
    {
        let mut s = shared.status.lock().unwrap();
        if s.selecting {
            return Err("正在选择区域，请先在遮罩上完成或取消当前选择。".into());
        }
        if s.pipeline == "running" || s.pipeline == "starting" {
            return Err("翻译正在进行中，请先点击「停止翻译」再重新选择区域。".into());
        }
        if s.model_phase != "ready" {
            return Err("模型未就绪：请先点击「启动模型」后再选择区域。".into());
        }
        s.selecting = true;
    }
    shared.notify();
    let shared2 = shared.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("selector".into())
        .spawn(move || {
            if let Err(e) = run_selector(shared2.clone()) {
                shared2.set_status(|s| {
                    s.selecting = false;
                    s.pipeline_error = format!("无法打开选区遮罩：{e}");
                });
            }
        })
    {
        shared.set_status(|s| {
            s.selecting = false;
            s.pipeline_error = format!("无法启动选区线程：{e}");
        });
        return Err(format!("无法启动选区线程：{e}"));
    }
    Ok(())
}

struct SelectorState {
    shared: Arc<Shared>,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    hwnd: HWND,
    start: Option<(i32, i32)>,
    cur: (i32, i32),
    dib: Option<LayerDib>,
    last_render: Instant,
    finished: bool,
}

fn norm_rect(a: (i32, i32), b: (i32, i32)) -> (i32, i32, i32, i32) {
    let x0 = a.0.min(b.0);
    let y0 = a.1.min(b.1);
    let x1 = a.0.max(b.0);
    let y1 = a.1.max(b.1);
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

impl SelectorState {
    fn render(&mut self, force: bool) {
        if !force && self.last_render.elapsed() < Duration::from_millis(16) {
            return;
        }
        self.last_render = Instant::now();
        if self.dib.is_none() {
            match LayerDib::new(self.vw as u32, self.vh as u32) {
                Ok(d) => self.dib = Some(d),
                Err(_) => return,
            }
        }
        let Some(dib) = self.dib.as_mut() else {
            return;
        };
        // 全屏 35% 黑遮罩（预乘 alpha：rgb=0，a=100）
        dib.fill_bgra(0, 0, self.vw, self.vh, [0, 0, 0, 100]);
        // 顶部提示条
        let hint = "拖动选择翻译区域 · Esc / 右键取消";
        let hint_w = (hint.chars().count() as i32) * 16 + 36;
        let hx = (self.vw - hint_w) / 2;
        dib.fill_bgra(hx, 20, hint_w, 34, PANEL_BG);
        dib.draw_text(hx, 20, hint_w, 34, hint, 16, PANEL_FG, [0x0F, 0x14, 0x1B], true, true);
        if let Some(s) = self.start {
            let (rx, ry, rw, rh) = norm_rect(s, self.cur);
            if rw > 0 && rh > 0 {
                // 选区内部恢复透明（露出原画面）
                dib.clear_rect(rx, ry, rw, rh);
                // 2px 强调色边框
                dib.fill_bgra(rx - 2, ry - 2, rw + 4, 2, ACCENT);
                dib.fill_bgra(rx - 2, ry + rh, rw + 4, 2, ACCENT);
                dib.fill_bgra(rx - 2, ry, 2, rh, ACCENT);
                dib.fill_bgra(rx + rw, ry, 2, rh, ACCENT);
                if rw >= 8 && rh >= 8 {
                    let label = format!("{rw} × {rh} px");
                    let lw = (label.chars().count() as i32) * 8 + 20;
                    let lx = (rx + rw - lw).clamp(0, (self.vw - lw).max(0));
                    let ly = if ry + rh + 6 + 28 <= self.vh {
                        ry + rh + 6
                    } else {
                        (ry - 34).max(0)
                    };
                    dib.fill_bgra(lx, ly, lw, 28, PANEL_BG);
                    dib.draw_text(lx, ly, lw, 28, &label, 14, PANEL_FG, [0x0F, 0x14, 0x1B], true, true);
                }
            }
        }
        let _ = dib.update_layered(self.hwnd, self.vx, self.vy);
    }

    fn finish(&mut self, result: Option<Region>) {
        if self.finished {
            return;
        }
        self.finished = true;
        unsafe {
            if GetCapture() == self.hwnd {
                ReleaseCapture();
            }
        }
        match result {
            Some(r) => self.shared.set_status(|s| {
                s.selecting = false;
                s.region = Some(r);
                s.pipeline_error.clear();
            }),
            None => self.shared.set_status(|s| s.selecting = false),
        }
        // 销毁窗口；WM_DESTROY 里 PostQuitMessage(0)，让线程的消息循环结束
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

extern "system" fn selector_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = lparam as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
                return 1;
            }
            return 0;
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SelectorState;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let st = &mut *ptr;
        match msg {
            WM_LBUTTONDOWN => {
                if !st.finished {
                    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
                    st.start = Some((x, y));
                    st.cur = (x, y);
                    SetCapture(hwnd);
                    st.render(true);
                }
                0
            }
            WM_MOUSEMOVE => {
                if st.start.is_some() && !st.finished {
                    let x = (lparam & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
                    let x = x.clamp(0, st.vw);
                    let y = y.clamp(0, st.vh);
                    st.cur = (x, y);
                    st.render(false);
                }
                0
            }
            WM_LBUTTONUP => {
                if !st.finished {
                    if let Some(s) = st.start.take() {
                        let x = (lparam & 0xFFFF) as u16 as i16 as i32;
                        let y = ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32;
                        let x = x.clamp(0, st.vw);
                        let y = y.clamp(0, st.vh);
                        st.cur = (x, y);
                        let (rx, ry, rw, rh) = norm_rect(s, (x, y));
                        if rw >= 8 && rh >= 8 {
                            let region = Region {
                                x: st.vx + rx,
                                y: st.vy + ry,
                                w: rw as u32,
                                h: rh as u32,
                            };
                            st.finish(Some(region));
                        } else {
                            st.start = None;
                            st.render(true);
                        }
                    }
                }
                0
            }
            WM_RBUTTONUP => {
                st.finish(None);
                0
            }
            WM_KEYDOWN => {
                if wparam as u32 == VK_ESCAPE as u32 {
                    st.finish(None);
                }
                0
            }
            // 切窗（Alt+Tab 等）导致遮罩失去激活：取消本次选择，避免 selecting 卡死
            WM_ACTIVATE => {
                if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
                    st.finish(None);
                }
                0
            }
            // 鼠标捕获被抢走（外部关闭/弹层/切换）：取消本次选择
            WM_CAPTURECHANGED => {
                if !st.finished && st.start.is_some() {
                    st.finish(None);
                }
                0
            }
            WM_CLOSE => {
                st.finish(None);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn run_selector(shared: Arc<Shared>) -> Result<(), String> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return Err("无法读取虚拟桌面尺寸".into());
        }
        let class = to_wide("ScreenTransSelector");
        let title = to_wide("选择翻译区域");
        let hinst = hinstance();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(selector_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst as HINSTANCE,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_CROSS),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        let _ = RegisterClassExW(&wc);
        let state = Box::new(SelectorState {
            shared: shared.clone(),
            vx,
            vy,
            vw,
            vh,
            hwnd: null_mut(),
            start: None,
            cur: (0, 0),
            dib: None,
            last_render: Instant::now() - Duration::from_secs(1),
            finished: false,
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            null_mut(),
            null_mut(),
            hinst as HINSTANCE,
            state_ptr as *const c_void,
        );
        if hwnd.is_null() {
            let _ = Box::from_raw(state_ptr);
            return Err(format!(
                "创建选区窗口失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        (*state_ptr).hwnd = hwnd;
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        (*state_ptr).render(true);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // 回收状态（窗口已销毁；DIB 随 State 释放）
        let state = Box::from_raw(state_ptr);
        // 兜底：若因外部原因消息循环退出而尚未清理 selecting，这里复位
        if !state.finished {
            state.shared.set_status(|s| s.selecting = false);
        }
        Ok(())
    }
}
