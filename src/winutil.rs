use std::ffi::c_void;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA,
    SetProcessWorkingSetSize,
};

/// 收缩当前进程工作集到最小（已释放的内存页立即归还，页面按需从后备存储/映像重新载入）。
pub fn trim_current_process() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// 收缩指定进程的工作集（用于停止翻译后释放 llama-server 的文件缓存页）。
pub fn trim_process(pid: u32) {
    if pid == 0 {
        return;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, 0, pid);
        if !h.is_null() {
            let _ = SetProcessWorkingSetSize(h, usize::MAX, usize::MAX);
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn hinstance() -> *mut c_void {
    unsafe { GetModuleHandleW(std::ptr::null()) as *mut c_void }
}

/// 当前 UNIX 毫秒时间戳（用于空闲计时）。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn now_local_string() -> String {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

pub fn now_local_compact() -> String {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

// ---------------------------------------------------------------------------
// 多屏 / 窗口位置 / DPI
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub device: String,
    /// 工作区（物理像素，不含任务栏）
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorInfo {
    pub fn work_w(&self) -> i32 {
        self.right - self.left
    }
    pub fn work_h(&self) -> i32 {
        self.bottom - self.top
    }
}

unsafe extern "system" fn enum_monitor_proc(
    hmon: windows_sys::Win32::Graphics::Gdi::HMONITOR,
    _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    _rect: *mut windows_sys::Win32::Foundation::RECT,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> i32 {
    unsafe {
        let out = &mut *(lparam as *mut Vec<MonitorInfo>);
        let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW = std::mem::zeroed();
        mi.monitorInfo.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW>() as u32;
        let ok = windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(
            hmon,
            (&mut mi as *mut windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW)
                as *mut windows_sys::Win32::Graphics::Gdi::MONITORINFO,
        );
        if ok != 0 {
            let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
            out.push(MonitorInfo {
                device: String::from_utf16_lossy(&mi.szDevice[..len]),
                left: mi.monitorInfo.rcWork.left,
                top: mi.monitorInfo.rcWork.top,
                right: mi.monitorInfo.rcWork.right,
                bottom: mi.monitorInfo.rcWork.bottom,
            });
        }
        1
    }
}

/// 当前拓扑中所有显示器的设备名与工作区（物理像素）。
pub fn enum_monitors() -> Vec<MonitorInfo> {
    let mut out: Vec<MonitorInfo> = Vec::new();
    unsafe {
        windows_sys::Win32::Graphics::Gdi::EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_monitor_proc),
            (&mut out as *mut Vec<MonitorInfo>) as isize,
        );
    }
    out
}

/// 窗口所在显示器的工作区与设备名（物理像素）。
pub fn monitor_work_for_window(hwnd: isize) -> Option<MonitorInfo> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let hmon = windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(
            hwnd as windows_sys::Win32::Foundation::HWND,
            windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        );
        if hmon.is_null() {
            return None;
        }
        let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW = std::mem::zeroed();
        mi.monitorInfo.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW>() as u32;
        let ok = windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(
            hmon,
            (&mut mi as *mut windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW)
                as *mut windows_sys::Win32::Graphics::Gdi::MONITORINFO,
        );
        if ok == 0 {
            return None;
        }
        let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
        Some(MonitorInfo {
            device: String::from_utf16_lossy(&mi.szDevice[..len]),
            left: mi.monitorInfo.rcWork.left,
            top: mi.monitorInfo.rcWork.top,
            right: mi.monitorInfo.rcWork.right,
            bottom: mi.monitorInfo.rcWork.bottom,
        })
    }
}

/// 窗口当前外框矩形（物理像素）：(left, top, right, bottom)。
pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let mut r: windows_sys::Win32::Foundation::RECT = std::mem::zeroed();
        if windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(
            hwnd as windows_sys::Win32::Foundation::HWND,
            &mut r,
        ) == 0
        {
            return None;
        }
        Some((r.left, r.top, r.right, r.bottom))
    }
}

/// 窗口是否最小化（最小化状态不记入位置记忆）。
pub fn window_is_minimized(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(
            hwnd as windows_sys::Win32::Foundation::HWND,
        ) != 0
    }
}

/// 窗口当前 DPI（基于 96 的百分比，如 100 / 125 / 150 / 200）。
pub fn window_dpi_percent(hwnd: isize) -> u32 {
    if hwnd == 0 {
        return 100;
    }
    unsafe {
        let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(
            hwnd as windows_sys::Win32::Foundation::HWND,
        );
        if dpi == 0 {
            100
        } else {
            ((dpi as f64) * 100.0 / 96.0).round() as u32
        }
    }
}

/// 以物理像素设置窗口位置与尺寸（不激活、不改变 Z 序）。
pub fn set_window_rect(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let _ = SetWindowPos(
            hwnd as windows_sys::Win32::Foundation::HWND,
            std::ptr::null_mut(),
            x,
            y,
            w.max(200),
            h.max(150),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

/// 校验并返回应恢复的窗口矩形（物理像素）：原显示器仍在拓扑中且与旧矩形交集至少 160×90；
/// 否则返回 None（由调用方在主显示器工作区居中）。
pub fn validated_window_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    monitor: Option<&str>,
) -> Option<(i32, i32, i32, i32)> {
    let monitors = enum_monitors();
    if monitors.is_empty() {
        return None;
    }
    let m = match monitor {
        Some(name) => monitors.iter().find(|m| m.device == name)?,
        None => return None,
    };
    let vw = ((x + w).min(m.right) - x.max(m.left)).max(0);
    let vh = ((y + h).min(m.bottom) - y.max(m.top)).max(0);
    if vw < 160 || vh < 90 {
        return None;
    }
    let w = w.max(300).min(m.work_w().max(300));
    let h = h.max(200).min(m.work_h().max(200));
    let x = x.clamp(m.left, (m.right - w).max(m.left));
    let y = y.clamp(m.top, (m.bottom - h).max(m.top));
    Some((x, y, w, h))
}

/// 主显示器工作区（物理像素），取第一个显示器；枚举失败时回退 0,0,1920,1080。
pub fn primary_work() -> (i32, i32, i32, i32) {
    match enum_monitors().into_iter().next() {
        Some(m) => (m.left, m.top, m.right, m.bottom),
        None => (0, 0, 1920, 1080),
    }
}
