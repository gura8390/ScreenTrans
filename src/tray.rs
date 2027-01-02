//! 系统托盘：隐藏消息窗口 + 中文菜单（打开主窗口 / 设置 / 退出）。

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::shared::{Notify, UiEvent};
use crate::winutil::{hinstance, to_wide};

pub const TRAY_CLASS: &str = "ScreenTransTray";
const WM_TRAY: u32 = WM_APP + 1;
/// 第二个实例启动时投递给已有实例的消息。
pub const WM_SHOW_MAIN: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;
const NIN_KEYSELECT_LOCAL: u32 = NIN_SELECT | 1;
const MENU_SHOW: usize = 1;
const MENU_SETTINGS: usize = 2;
const MENU_EXIT: usize = 3;

struct TrayCtx {
    ui_tx: Sender<UiEvent>,
    notify: Notify,
    taskbar_created: u32,
    hwnd: HWND,
}

pub struct TrayHandle {
    hwnd: HWND,
    join: Option<JoinHandle<()>>,
}

impl TrayHandle {
    pub fn close(mut self) {
        unsafe {
            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn spawn(ui_tx: Sender<UiEvent>, notify: Notify) -> Result<TrayHandle, String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<isize, String>>();
    let join = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            let _ = unsafe { run_tray(ui_tx, notify, &tx) };
        })
        .map_err(|e| e.to_string())?;
    let hwnd = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(h)) => h as HWND,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("托盘线程启动超时".into()),
    };
    // 不阻塞等待线程（线程继续跑消息循环）
    Ok(TrayHandle {
        hwnd,
        join: Some(join),
    })
}

unsafe fn run_tray(
    ui_tx: Sender<UiEvent>,
    notify: Notify,
    ready: &Sender<Result<isize, String>>,
) -> Result<(), String> {
    unsafe {
        let class = to_wide(TRAY_CLASS);
        let title = to_wide("屏幕实译");
        let hinst = hinstance();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(tray_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst as HINSTANCE,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        let _ = RegisterClassExW(&wc);
        let ctx = Box::new(TrayCtx {
            ui_tx,
            notify,
            taskbar_created: RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr()),
            hwnd: null_mut(),
        });
        let ctx_ptr = Box::into_raw(ctx);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst as HINSTANCE,
            null(),
        );
        if hwnd.is_null() {
            let _ = Box::from_raw(ctx_ptr);
            let msg = format!("创建托盘窗口失败：{}", std::io::Error::last_os_error());
            let _ = ready.send(Err(msg.clone()));
            return Err(msg);
        }
        (*ctx_ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
        add_icon(&*ctx_ptr);
        let _ = ready.send(Ok(hwnd as isize));

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = Box::from_raw(ctx_ptr);
        Ok(())
    }
}

unsafe fn add_icon(ctx: &TrayCtx) -> bool {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = ctx.hwnd;
        data.uID = TRAY_ID;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY;
        let tip: Vec<u16> = "屏幕实译".encode_utf16().collect();
        data.szTip[..tip.len()].copy_from_slice(&tip);
        let icon = LoadImageW(
            hinstance() as HINSTANCE,
            1 as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            0,
        ) as HICON;
        if icon.is_null() {
            return false;
        }
        data.hIcon = icon;
        let added =
            Shell_NotifyIconW(NIM_ADD, &data) != 0 || Shell_NotifyIconW(NIM_MODIFY, &data) != 0;
        DestroyIcon(icon);
        if added {
            let mut version: NOTIFYICONDATAW = std::mem::zeroed();
            version.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            version.hWnd = ctx.hwnd;
            version.uID = TRAY_ID;
            version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &version);
        }
        added
    }
}

unsafe fn delete_icon(ctx: &TrayCtx) {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = ctx.hwnd;
        data.uID = TRAY_ID;
        Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn send_event(ctx: &TrayCtx, ev: UiEvent) {
    let _ = ctx.ui_tx.send(ev);
    (ctx.notify)();
}

unsafe fn popup_menu(ctx: &TrayCtx) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, text) in [(MENU_SHOW, "打开主窗口"), (MENU_SETTINGS, "设置")] {
            AppendMenuW(menu, MF_STRING, id, to_wide(text).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, to_wide("退出").as_ptr());
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        let _ = SetWindowPos(
            ctx.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(ctx.hwnd);
        let command = TrackPopupMenuEx(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            ctx.hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(ctx.hwnd, WM_NULL, 0, 0);
        match command as usize {
            MENU_SHOW => send_event(ctx, UiEvent::TrayOpenMain),
            MENU_SETTINGS => send_event(ctx, UiEvent::TrayOpenSettings),
            MENU_EXIT => send_event(ctx, UiEvent::TrayExit),
            _ => {}
        }
    }
}

extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayCtx;
        if msg == WM_NCCREATE {
            return 1;
        }
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ctx = &*ptr;
        if msg == WM_TRAY {
            let event = (lparam & 0xFFFF) as u32;
            let id = ((lparam >> 16) & 0xFFFF) as u32;
            if id != TRAY_ID {
                return 0;
            }
            // NOTIFYICON_VERSION_4：右键只响应 WM_CONTEXTMENU；左键/回车打开主窗口
            match event {
                NIN_SELECT | NIN_KEYSELECT_LOCAL | WM_LBUTTONUP => {
                    send_event(ctx, UiEvent::TrayOpenMain);
                }
                WM_CONTEXTMENU => popup_menu(ctx),
                _ => {}
            }
            return 0;
        }
        if ctx.taskbar_created != 0 && msg == ctx.taskbar_created {
            add_icon(ctx);
            return 0;
        }
        match msg {
            WM_COMMAND => {
                match (wparam & 0xFFFF) as usize {
                    MENU_SHOW => send_event(ctx, UiEvent::TrayOpenMain),
                    MENU_SETTINGS => send_event(ctx, UiEvent::TrayOpenSettings),
                    MENU_EXIT => send_event(ctx, UiEvent::TrayExit),
                    _ => {}
                }
                0
            }
            WM_SHOW_MAIN => {
                send_event(ctx, UiEvent::TrayOpenMain);
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                delete_icon(ctx);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
