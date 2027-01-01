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
