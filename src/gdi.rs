//! 分层窗口（逐像素 alpha）用的 32bpp DIB 绘制辅助。

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::Win32::Foundation::*;

const BG_OPAQUE_MODE: i32 = 2; // OPAQUE
const ULW_ALPHA_FLAG: u32 = 2;

pub struct LayerDib {
    pub w: i32,
    pub h: i32,
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    screen_dc: HDC,
    bits: *mut u8,
    pub len: usize,
}

impl LayerDib {
    pub fn new(w: u32, h: u32) -> Result<Self, String> {
        let w = w.max(1) as i32;
        let h = h.max(1) as i32;
        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err("无法获取屏幕设备上下文".into());
            }
            let dc = CreateCompatibleDC(screen_dc);
            if dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err("无法创建内存设备上下文".into());
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err("无法创建 DIB 位图".into());
            }
            let old = SelectObject(dc, bmp);
            let len = (w as usize) * (h as usize) * 4;
            std::ptr::write_bytes(bits as *mut u8, 0, len);
            Ok(Self {
                w,
                h,
                dc,
                bmp,
                old,
                screen_dc,
                bits: bits as *mut u8,
                len,
            })
        }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.len) }
    }

    /// 清空整幅位图（复用同一 DIB 重绘前调用，避免反复创建/销毁位图）。
    pub fn clear_all(&mut self) {
        self.bytes_mut().fill(0);
    }

    fn clamp_rect(&self, x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
        let x0 = x.max(0).min(self.w);
        let y0 = y.max(0).min(self.h);
        let x1 = (x + w).max(0).min(self.w);
        let y1 = (y + h).max(0).min(self.h);
        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some((x0, y0, x1 - x0, y1 - y0))
        }
    }

    /// 填充矩形，参数为内存顺序 BGRA（已预乘 alpha）。
    pub fn fill_bgra(&mut self, x: i32, y: i32, w: i32, h: i32, bgra: [u8; 4]) {
        let Some((rx, ry, rw, rh)) = self.clamp_rect(x, y, w, h) else {
            return;
        };
        let self_w = self.w;
        let buf = self.bytes_mut();
        for row in 0..rh {
            let start = (((ry + row) * self_w + rx) * 4) as usize;
            for col in 0..rw {
                let o = start + (col * 4) as usize;
                buf[o..o + 4].copy_from_slice(&bgra);
            }
        }
    }

    pub fn clear_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.fill_bgra(x, y, w, h, [0, 0, 0, 0]);
    }

    pub fn set_alpha_rect(&mut self, x: i32, y: i32, w: i32, h: i32, a: u8) {
        let Some((rx, ry, rw, rh)) = self.clamp_rect(x, y, w, h) else {
            return;
        };
        let self_w = self.w;
        let buf = self.bytes_mut();
        for row in 0..rh {
            let start = (((ry + row) * self_w + rx) * 4) as usize;
            for col in 0..rw {
                buf[start + (col as usize) * 4 + 3] = a;
            }
        }
    }

    fn make_font(&self, px: i32) -> HFONT {
        let face = crate::winutil::to_wide("Microsoft YaHei");
        unsafe {
            CreateFontW(
                -px.max(6),
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                0,
                face.as_ptr(),
            )
        }
    }

    /// 在给定宽度下按词换行测量文本高度。
    pub fn text_height(&self, text: &str, px: i32, width: i32) -> i32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let font = self.make_font(px);
            if font.is_null() {
                return px;
            }
            let old = SelectObject(self.dc, font);
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: width.max(1),
                bottom: 0,
            };
            DrawTextW(
                self.dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut rc,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
            (rc.bottom - rc.top).max(0)
        }
    }

    /// 在矩形内绘制文本（不透明背景模式，因此复用框的底色做抗锯齿混合）。
    /// `center_v` 为真时在矩形内垂直居中；`single_line` 为真时不换行。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        text: &str,
        px: i32,
        fg: [u8; 3],
        bg: [u8; 3],
        center_v: bool,
        single_line: bool,
    ) {
        if text.is_empty() || w <= 0 || h <= 0 {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let fg_c = (fg[0] as u32) | ((fg[1] as u32) << 8) | ((fg[2] as u32) << 16);
        let bg_c = (bg[0] as u32) | ((bg[1] as u32) << 8) | ((bg[2] as u32) << 16);
        unsafe {
            let font = self.make_font(px);
            if font.is_null() {
                return;
            }
            let old = SelectObject(self.dc, font);
            SetBkMode(self.dc, BG_OPAQUE_MODE);
            SetBkColor(self.dc, bg_c);
            SetTextColor(self.dc, fg_c);
            let mut rc = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            let flags;
            if single_line {
                flags = DT_SINGLELINE | DT_NOPREFIX | DT_LEFT | if center_v { DT_VCENTER } else { 0 };
            } else {
                flags = DT_WORDBREAK | DT_NOPREFIX | DT_LEFT;
                if center_v {
                    let mut calc = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: 0,
                    };
                    DrawTextW(
                        self.dc,
                        wide.as_ptr(),
                        wide.len() as i32,
                        &mut calc,
                        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                    );
                    let th = calc.bottom - calc.top;
                    if th > 0 && th < h {
                        rc.top += (h - th) / 2;
                        rc.bottom = rc.top + th;
                    }
                }
            }
            DrawTextW(
                self.dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut rc,
                flags,
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
            self.set_alpha_rect(x, y, w, h, 255);
        }
    }

    /// 把整幅位图按不透明度缩放为预乘 alpha（0.5..=1.0）。
    pub fn scale_alpha(&mut self, opacity: f32) {
        let op = ((opacity.clamp(0.0, 1.0)) * 255.0).round() as u32;
        if op >= 255 {
            return;
        }
        let buf = self.bytes_mut();
        for px in buf.chunks_exact_mut(4) {
            if px[3] == 0 && px[0] == 0 && px[1] == 0 && px[2] == 0 {
                continue;
            }
            px[0] = ((px[0] as u32 * op) / 255) as u8;
            px[1] = ((px[1] as u32 * op) / 255) as u8;
            px[2] = ((px[2] as u32 * op) / 255) as u8;
            px[3] = ((px[3] as u32 * op) / 255) as u8;
        }
    }

    pub fn update_layered(&self, hwnd: HWND, dst_x: i32, dst_y: i32) -> Result<(), String> {
        let size = SIZE {
            cx: self.w,
            cy: self.h,
        };
        let src = POINT { x: 0, y: 0 };
        let dst = POINT {
            x: dst_x,
            y: dst_y,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = unsafe {
            UpdateLayeredWindow(
                hwnd,
                null_mut(),
                &dst,
                &size,
                self.dc,
                &src,
                0,
                &blend,
                ULW_ALPHA_FLAG,
            )
        };
        if ok == 0 {
            Err(format!(
                "UpdateLayeredWindow 失败：{}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

impl Drop for LayerDib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
            ReleaseDC(null_mut(), self.screen_dc);
        }
    }
}
