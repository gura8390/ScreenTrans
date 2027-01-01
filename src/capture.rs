//! 屏幕区域截图（GDI BitBlt，物理像素）与画面变化检测。

use image::RgbaImage;
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC,
    DeleteObject, GetDC, ReleaseDC, SelectObject,
};

const SRCCOPY: u32 = 0x00CC_0020;
const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;

pub fn capture_region(x: i32, y: i32, w: u32, h: u32) -> Result<RgbaImage, String> {
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(format!("截图尺寸无效：{w}×{h}"));
    }
    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return Err("无法获取屏幕设备上下文".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err("无法创建内存设备上下文".into());
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return Err("无法创建位图缓冲区".into());
        }
        let old = SelectObject(mem_dc, hbmp);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            w as i32,
            h as i32,
            screen_dc,
            x,
            y,
            SRCCOPY,
        );
        let mut img = None;
        if ok != 0 {
            let total = (w as usize) * (h as usize) * 4;
            let slice = std::slice::from_raw_parts(bits as *const u8, total);
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            for (i, px) in slice.chunks_exact(4).enumerate() {
                let o = i * 4;
                buf[o] = px[2];
                buf[o + 1] = px[1];
                buf[o + 2] = px[0];
                buf[o + 3] = 255;
            }
            img = RgbaImage::from_raw(w, h, buf);
        }
        SelectObject(mem_dc, old);
        DeleteObject(hbmp);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        img.ok_or_else(|| "区域截图失败".to_string())
    }
}

/// 96 像素宽灰度缩略图（每格取最多 4×4 个采样点的平均亮度），用于帧间差异比较。
pub fn thumbnail_luma(img: &RgbaImage, target_w: u32) -> Vec<u8> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let tw = target_w.min(w).max(1);
    let th = ((h as u64 * tw as u64) / w as u64).max(1) as u32;
    let raw = img.as_raw();
    let mut out = vec![0u8; (tw * th) as usize];
    let step_x = w as f32 / tw as f32;
    let step_y = h as f32 / th as f32;
    for ty in 0..th {
        let y0 = (ty as f32 * step_y) as u32;
        let y1 = (((ty + 1) as f32 * step_y) as u32).max(y0 + 1).min(h);
        for tx in 0..tw {
            let x0 = (tx as f32 * step_x) as u32;
            let x1 = (((tx + 1) as f32 * step_x) as u32).max(x0 + 1).min(w);
            let sx = ((x1 - x0) / 4).max(1);
            let sy = ((y1 - y0) / 4).max(1);
            let mut sum = 0u32;
            let mut n = 0u32;
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let o = ((y * w + x) * 4) as usize;
                    let r = raw[o] as u32;
                    let g = raw[o + 1] as u32;
                    let b = raw[o + 2] as u32;
                    sum += (r * 77 + g * 150 + b * 29) >> 8;
                    n += 1;
                    x += sx;
                }
                y += sy;
            }
            out[(ty * tw + tx) as usize] = (sum / n.max(1)) as u8;
        }
    }
    out
}

/// 两帧缩略图的变化面积百分比：灰度差超过 12 的格子占比（0–100）。
pub fn diff_percent(a: &[u8], b: &[u8]) -> f32 {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return 100.0;
    }
    let changed = a
        .iter()
        .zip(b.iter())
        .filter(|(x, y)| x.abs_diff(**y) > 12)
        .count();
    (changed as f64 / a.len() as f64 * 100.0) as f32
}

/// 整帧近黑检测（独占全屏/受保护 DirectX 常见 BitBlt 黑屏）。
pub fn looks_black(img: &RgbaImage) -> bool {
    let mut dark = 0usize;
    let mut total = 0usize;
    for p in img.pixels().step_by(17) {
        let [r, g, b, _] = p.0;
        if (r as u32 + g as u32 + b as u32) < 27 {
            dark += 1;
        }
        total += 1;
    }
    total > 0 && dark as f32 / total as f32 > 0.98
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let enc = image::codecs::png::PngEncoder::new(&mut buf);
    image::ImageEncoder::write_image(
        enc,
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| format!("PNG 编码失败：{e}"))?;
    Ok(buf.into_inner())
}

/// 取框内像素的中位色作为背景色（无有效像素时返回白色）。
pub fn median_color(img: &RgbaImage, x: i32, y: i32, w: i32, h: i32) -> [u8; 3] {
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    let x0 = x.max(0).min(iw);
    let y0 = y.max(0).min(ih);
    let x1 = (x + w).max(0).min(iw);
    let y1 = (y + h).max(0).min(ih);
    if x1 <= x0 || y1 <= y0 {
        return [255, 255, 255];
    }
    let step = ((((x1 - x0) * (y1 - y0)) / 6000).max(1)) as i32;
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let mut yy = y0;
    while yy < y1 {
        let mut xx = x0;
        while xx < x1 {
            let p = img.get_pixel(xx as u32, yy as u32);
            rs.push(p.0[0]);
            gs.push(p.0[1]);
            bs.push(p.0[2]);
            xx += step.max(1);
        }
        yy += step.max(1);
    }
    if rs.is_empty() {
        return [255, 255, 255];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let m = rs.len() / 2;
    [rs[m], gs[m], bs[m]]
}
