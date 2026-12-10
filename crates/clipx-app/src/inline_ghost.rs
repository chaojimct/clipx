//! 行内补全的 ghost 浮层：原生分层窗 + GDI 画字。
//!
//! 只负责「光标后一行灰字 + ↓N」：不抢焦点、点击穿透、不进 Alt+Tab。
//! 用 Win32 而不是 GPUI —— 每键重绘，GPUI 的一个窗一帧太重。

#![cfg_attr(not(windows), allow(unused))]

#[cfg(windows)]
pub fn show(x: i32, y: i32, font_px: i32, h: i32, suffix: &str, badge: usize, dark: bool) {
    win::show(x, y, font_px, h, suffix, badge, dark);
}

#[cfg(windows)]
pub fn hide() {
    win::hide();
}

#[cfg(not(windows))]
pub fn show(_x: i32, _y: i32, _f: i32, _h: i32, _s: &str, _b: usize, _d: bool) {}
#[cfg(not(windows))]
pub fn hide() {}

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};
    use std::sync::Mutex;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetDC,
        GetTextExtentPoint32W, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TextOutW,
        ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, HFONT,
        DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, FW_NORMAL, HGDIOBJ, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
    static FONT: AtomicIsize = AtomicIsize::new(0);
    static FONT_H: AtomicI32 = AtomicI32::new(0);
    // 创建放在逻辑线程，句柄只在同一线程用；Mutex 只用来串行化 show/hide。
    static LOCK: Mutex<()> = Mutex::new(());

    const CLASS: windows::core::PCWSTR = windows::core::w!("clipx_inline_ghost");

    pub(super) fn show(x: i32, y: i32, font_px: i32, h: i32, suffix: &str, badge: usize, dark: bool) {
        let _g = LOCK.lock();
        unsafe {
            let hwnd = ensure_window();
            if hwnd.0.is_null() {
                return;
            }
            let font_px = font_px.max(11);
            if FONT_H.load(Ordering::Relaxed) != font_px {
                let old = FONT.swap(0, Ordering::Relaxed);
                if old != 0 {
                    let _ = DeleteObject(HGDIOBJ(old as *mut _));
                }
                let f = CreateFontW(
                    -font_px,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    windows::Win32::Graphics::Gdi::OUT_TT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    DEFAULT_PITCH.0 as u32,
                    windows::core::w!("Segoe UI"),
                );
                FONT.store(f.0 as isize, Ordering::Relaxed);
                FONT_H.store(font_px, Ordering::Relaxed);
            }
            let font = HFONT(FONT.load(Ordering::Relaxed) as *mut _);

            // 度量：后缀 + 间距 + ↓N
            let badge_text = format!("  ↓{badge}");
            let (sw, _) = measure(font, suffix);
            let (bw, _) = measure(font, &badge_text);
            let w = (sw + bw + 10).max(12);
            let h = h.max(font_px + 4);
            let (bg, fg, badge_fg) = if dark {
                (0u32, 0xC8D0D8u32, 0x8A94A0u32)
            } else {
                (0u32, 0x8A929Cu32, 0xA9B1BAu32)
            };
            let _ = bg;

            // 画到 32bpp DIB：白底黑字，亮度即 alpha。
            let dc = CreateCompatibleDC(None);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(dc);
                return;
            }
            let old = SelectObject(dc, HGDIOBJ(dib.0));
            let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            px.fill(0xFF);
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, COLORREF(0));
            let _ = SelectObject(dc, HGDIOBJ(font.0));
            let dy = ((h - font_px) / 2).max(0);
            draw(dc, 5, dy, suffix);
            draw(dc, 5 + sw, dy, &badge_text);

            // 白底黑字 → 预乘 BGRA（颜色按 x 分段：后缀 / 角标）
            for yy in 0..h {
                for xx in 0..w {
                    let i = ((yy * w + xx) * 4) as usize;
                    let a = 255 - px[i + 2] as u32;
                    if a == 0 {
                        px[i] = 0;
                        px[i + 1] = 0;
                        px[i + 2] = 0;
                        px[i + 3] = 0;
                        continue;
                    }
                    let c = if (xx as i32) < 5 + sw { fg } else { badge_fg };
                    let r = (c & 0xFF) as u32;
                    let g = ((c >> 8) & 0xFF) as u32;
                    let b = ((c >> 16) & 0xFF) as u32;
                    px[i] = ((b * a) / 255) as u8;
                    px[i + 1] = ((g * a) / 255) as u8;
                    px[i + 2] = ((r * a) / 255) as u8;
                    px[i + 3] = a as u8;
                }
            }
            let _ = SelectObject(dc, old);

            let screen = GetDC(None);
            let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
                BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
            };
            let dst = POINT { x, y };
            let size = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&dst),
                Some(&size),
                Some(dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(dc);

            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub(super) fn hide() {
        let _g = LOCK.lock();
        let raw = HWND_RAW.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                let _ = ShowWindow(HWND(raw as *mut _), SW_HIDE);
            }
        }
    }

    unsafe fn measure(font: HFONT, text: &str) -> (i32, i32) {
        if text.is_empty() {
            return (0, 0);
        }
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut sz);
        let _ = SelectObject(dc, old);
        let _ = DeleteDC(dc);
        (sz.cx, sz.cy)
    }

    unsafe fn draw(dc: windows::Win32::Graphics::Gdi::HDC, x: i32, y: i32, text: &str) {
        if text.is_empty() {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(dc, x, y, &wide);
    }

    unsafe fn ensure_window() -> HWND {
        let raw = HWND_RAW.load(Ordering::Relaxed);
        if raw != 0 {
            let h = HWND(raw as *mut _);
            if IsWindow(Some(h)).as_bool() {
                return h;
            }
        }
        let Ok(hinst) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) else {
            return HWND::default();
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: windows::Win32::Foundation::HINSTANCE(hinst.0),
            lpszClassName: CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            windows::core::w!("clipx-ghost"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(windows::Win32::Foundation::HINSTANCE(hinst.0)),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return HWND::default(),
        };
        HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
        hwnd
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
