use std::{env, fs, io, path::PathBuf};

const ICON_PATH: &str = "assets/app.ico";
const ICON: &[u8] = include_bytes!("assets/app.ico");
const ICON_GROUP_ID: u16 = 1;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed={ICON_PATH}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let num = numeric_version(&version);
    let manifest = manifest_xml(&format!("{}.{}.{}.{}", num[0], num[1], num[2], num[3]));
    let resource =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR")).join("app-icon.res");
    fs::write(&resource, icon_resources(&manifest, &version, num))?;
    println!(
        "cargo:rustc-link-arg-bin=ScreenTrans={}",
        resource.display()
    );
    Ok(())
}

/// Cargo 版本（SemVer，如 `0.1.0-p2`）→ Windows 四段数字版本（`0.1.0.2`）。
fn numeric_version(v: &str) -> [u16; 4] {
    let (core, pre) = match v.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (v, None),
    };
    let mut out = [0u16; 4];
    for (i, part) in core.split('.').take(3).enumerate() {
        out[i] = part.parse::<u16>().unwrap_or(0);
    }
    if let Some(pre) = pre {
        // 补丁后缀 p1 / p2 → 第 4 段；其它后缀尽量取末尾数字
        let digits: String = pre
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        out[3] = digits.parse::<u16>().unwrap_or(0);
    }
    out
}

fn manifest_xml(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="{version}" processorArchitecture="*" name="ScreenTrans.ScreenTrans" type="win32"/>
  <description>屏幕实译</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/PM</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#
    )
}

fn icon_resources(manifest: &str, version: &str, num: [u16; 4]) -> Vec<u8> {
    assert_eq!(&ICON[..4], &[0, 0, 1, 0], "expected an ICO file");
    let count = u16::from_le_bytes([ICON[4], ICON[5]]);
    assert_ne!(count, 0, "ICO file has no frames");
    let mut group = ICON[..6].to_vec();
    let mut resource = Vec::new();

    // Compiled Win32 resource files begin with a null resource header.
    append_resource(&mut resource, 0, 0, &[]);
    for id in 1..=count {
        let start = 6 + 16 * usize::from(id - 1);
        let entry = &ICON[start..start + 16];
        let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        append_resource(&mut resource, RT_ICON, id, &ICON[offset..offset + length]);

        // The .res group refers to a resource ID in place of the ICO byte offset.
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    append_resource(&mut resource, RT_GROUP_ICON, ICON_GROUP_ID, &group);
    append_resource(&mut resource, RT_MANIFEST, 1, manifest.as_bytes());
    append_resource(
        &mut resource,
        RT_VERSION,
        1,
        &version_info(version, num),
    );
    resource
}

// ---------------------------------------------------------------------------
// VS_VERSION_INFO（RT_VERSION）：FileVersion / ProductVersion / ProductName 等
// ---------------------------------------------------------------------------

fn push_utf16z(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&[0, 0]);
}

fn pad4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

/// 构造一个 VS_VERSIONINFO 子块：wLength / wValueLength / wType / szKey（4 对齐）/ 值（4 对齐）/ 子块。
fn vblock(key: &str, value: &[u8], wvalue_len: u16, wtype: u16, children: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&0u16.to_le_bytes()); // wLength 占位
    b.extend_from_slice(&wvalue_len.to_le_bytes());
    b.extend_from_slice(&wtype.to_le_bytes());
    push_utf16z(&mut b, key);
    pad4(&mut b);
    if !value.is_empty() {
        b.extend_from_slice(value);
        pad4(&mut b);
    }
    b.extend_from_slice(children);
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn version_info(version: &str, num: [u16; 4]) -> Vec<u8> {
    let dotted = format!("{}.{}.{}.{}", num[0], num[1], num[2], num[3]);
    let mut fixed = Vec::with_capacity(52);
    fixed.extend_from_slice(&0xFEEF_04BDu32.to_le_bytes()); // dwSignature
    fixed.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwStrucVersion
    let file_ms = (u32::from(num[0]) << 16) | u32::from(num[1]);
    let file_ls = (u32::from(num[2]) << 16) | u32::from(num[3]);
    fixed.extend_from_slice(&file_ms.to_le_bytes());
    fixed.extend_from_slice(&file_ls.to_le_bytes());
    fixed.extend_from_slice(&file_ms.to_le_bytes()); // ProductVersion 同 FileVersion
    fixed.extend_from_slice(&file_ls.to_le_bytes());
    fixed.extend_from_slice(&0x3Fu32.to_le_bytes()); // dwFileFlagsMask
    fixed.extend_from_slice(&0u32.to_le_bytes()); // dwFileFlags
    fixed.extend_from_slice(&0x0004_0004u32.to_le_bytes()); // VOS_NT_WINDOWS32
    fixed.extend_from_slice(&1u32.to_le_bytes()); // VFT_APP
    fixed.extend_from_slice(&0u32.to_le_bytes()); // dwFileSubtype
    fixed.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateMS
    fixed.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateLS

    let mut strings = Vec::new();
    let entries: [(&str, &str); 8] = [
        ("CompanyName", "ScreenTrans"),
        ("FileDescription", "屏幕实译"),
        ("FileVersion", &dotted),
        ("InternalName", "ScreenTrans"),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", "ScreenTrans.exe"),
        ("ProductName", "屏幕实译"),
        ("ProductVersion", &dotted),
    ];
    for (k, v) in entries {
        let mut val = Vec::new();
        push_utf16z(&mut val, v);
        // wValueLength 为字符数（含结尾 NUL），按字节存为 (chars)*2
        let chars = (val.len() / 2) as u16;
        strings.extend_from_slice(&vblock(k, &val, chars, 1, &[]));
    }
    let table = vblock("080404B0", &[], 0, 1, &strings);
    let string_file_info = vblock("StringFileInfo", &[], 0, 1, &table);

    let mut translation_val = Vec::new();
    // 与 StringTable 键 "080404B0" 保持一致：语言 zh-CN (0x0804)，代码页 Unicode (0x04B0)
    translation_val.extend_from_slice(&0x0804u16.to_le_bytes());
    translation_val.extend_from_slice(&0x04B0u16.to_le_bytes());
    let var = vblock("Translation", &translation_val, 4, 0, &[]);
    let var_file_info = vblock("VarFileInfo", &[], 0, 1, &var);

    let mut children = Vec::new();
    children.extend_from_slice(&string_file_info);
    children.extend_from_slice(&var_file_info);
    let mut root = vblock("VS_VERSION_INFO", &fixed, fixed.len() as u16, 0, &children);
    let _ = version; // version 已转为 dotted 数字版本
    // 资源以 DWORD 对齐
    pad4(&mut root);
    root
}

fn append_resource(output: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_le_bytes());
    output.extend_from_slice(&32_u32.to_le_bytes()); // fixed header with ordinal IDs
    for ordinal in [kind, name] {
        output.extend_from_slice(&u16::MAX.to_le_bytes());
        output.extend_from_slice(&ordinal.to_le_bytes());
    }
    output.extend_from_slice(&[0; 16]); // version, flags, neutral language, characteristics
    output.extend_from_slice(data);
    output.resize(output.len().next_multiple_of(4), 0);
}
