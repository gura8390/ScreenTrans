//! 开机自启动：通过 Windows 启动文件夹中的 `.lnk` 快捷方式实现（原生 COM IShellLinkW + IPersistFile），
//! 不写注册表、不拉起 PowerShell。

use std::path::PathBuf;

use windows::core::{HSTRING, Interface};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

pub fn shortcut_path() -> PathBuf {
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\"));
    appdata
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
        .join("屏幕实译.lnk")
}

pub fn is_enabled() -> bool {
    shortcut_path().exists()
}

/// 创建 `--minimized` 的启动快捷方式。原生 COM 调用，单线程 STA 初始化，结束后成对 CoUninitialize。
fn create_shortcut(lnk: &std::path::Path, exe: &std::path::Path) -> Result<(), String> {
    let workdir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| exe.to_path_buf());
    let h_exe = HSTRING::from(exe.as_os_str());
    let h_args = HSTRING::from("--minimized");
    let h_work = HSTRING::from(workdir.as_os_str());
    let h_lnk = HSTRING::from(lnk.as_os_str());

    unsafe {
        // 已初始化（如某些宿主）时 RPC_E_CHANGED_MODE 也可继续；无论结果都配对调用 CoUninitialize
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> Result<(), String> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(ShellLink) 失败：{e}"))?;
            link.SetPath(&h_exe)
                .map_err(|e| format!("设置快捷方式目标失败：{e}"))?;
            link.SetArguments(&h_args)
                .map_err(|e| format!("设置快捷方式参数失败：{e}"))?;
            link.SetWorkingDirectory(&h_work)
                .map_err(|e| format!("设置快捷方式工作目录失败：{e}"))?;
            link.SetIconLocation(&h_exe, 0)
                .map_err(|e| format!("设置快捷方式图标失败：{e}"))?;
            let persist: IPersistFile = link
                .cast()
                .map_err(|e| format!("获取 IPersistFile 接口失败：{e}"))?;
            persist
                .Save(&h_lnk, true)
                .map_err(|e| format!("保存快捷方式失败：{e}"))?;
            Ok(())
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        res
    }
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let lnk = shortcut_path();
    if !enabled {
        if lnk.exists() {
            std::fs::remove_file(&lnk).map_err(|e| format!("移除启动快捷方式失败：{e}"))?;
        }
        return Ok(());
    }
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建启动文件夹失败：{e}"))?;
    }
    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))?;
    create_shortcut(&lnk, &exe)?;
    if !lnk.exists() {
        return Err("创建启动快捷方式失败：快捷方式文件未生成".into());
    }
    Ok(())
}
