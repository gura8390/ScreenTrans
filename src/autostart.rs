//! 开机自启动：通过 Windows 启动文件夹中的 .lnk 快捷方式实现，不写注册表。

use std::path::PathBuf;
use std::process::Command;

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

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let lnk = shortcut_path();
    if !enabled {
        if lnk.exists() {
            std::fs::remove_file(&lnk)
                .map_err(|e| format!("移除启动快捷方式失败：{e}"))?;
        }
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))?;
    let workdir = exe
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| exe.clone());
    let script = r#"
$ErrorActionPreference='Stop'
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut($env:ST_LNK)
$lnk.TargetPath = $env:ST_TARGET
$lnk.Arguments = '--minimized'
$lnk.WorkingDirectory = $env:ST_WORKDIR
$lnk.IconLocation = ($env:ST_TARGET + ',0')
$lnk.Save()
"#;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .env("ST_LNK", &lnk)
        .env("ST_TARGET", &exe)
        .env("ST_WORKDIR", &workdir)
        .output()
        .map_err(|e| format!("无法运行 PowerShell 创建快捷方式：{e}"))?;
    if !output.status.success() || !lnk.exists() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("创建启动快捷方式失败：{err}"));
    }
    Ok(())
}
