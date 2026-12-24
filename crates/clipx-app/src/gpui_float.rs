//! 无边框浮层的 Win32 显示/隐藏（主弹窗、FileJump、快速查找共用）。
//!
//! GPUI 建窗后是普通顶层窗；这里统一去掉标题栏样式、加 TOOLWINDOW/NOACTIVATE/
//! NOREDIRECTIONBITMAP，套亚克力并按逻辑尺寸落位。

#![cfg_attr(not(windows), allow(unused))]

use crate::gpui_popup::apply_window_acrylic;

#[cfg(windows)]
pub(crate) fn show_float(raw: isize, dark: bool, glass: bool, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOSIZE, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32)
            | (0x0004_0000i32)
            | (0x0008_0000i32)
            | (0x0002_0000i32)
            | (0x0001_0000i32);
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
    apply_window_acrylic(raw, dark, glass);
    crate::win_popup::resize_hwnd(raw, w, h);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn show_float(
    raw: isize,
    _dark: bool,
    _glass: bool,
    x: i32,
    y: i32,
    w: f32,
    h: f32,
) {
    crate::mac_win::show_float(raw, x, y, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn show_float(
    _raw: isize,
    _dark: bool,
    _glass: bool,
    _x: i32,
    _y: i32,
    _w: f32,
    _h: f32,
) {
}

#[cfg(windows)]
pub(crate) fn move_float(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE,
    };
    if raw == 0 {
        return;
    }
    crate::win_popup::resize_hwnd(raw, w, h);
    unsafe {
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn move_float(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    crate::mac_win::move_float(raw, x, y, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn move_float(_raw: isize, _x: i32, _y: i32, _w: f32, _h: f32) {}

/// 动画开始前先把窗口尺寸对齐到新值（位置留给逐帧 `set_float_pos`）。
#[cfg(windows)]
pub(crate) fn prepare_float(raw: isize, w: f32, h: f32) {
    if raw == 0 {
        return;
    }
    crate::win_popup::resize_hwnd(raw, w, h);
}

#[cfg(target_os = "macos")]
pub(crate) fn prepare_float(raw: isize, w: f32, h: f32) {
    crate::mac_win::resize(raw, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn prepare_float(_raw: isize, _w: f32, _h: f32) {}

/// 跟随动画逐帧挪窗：不换尺寸、不重设样式，只改位置。
#[cfg(windows)]
pub(crate) fn set_float_pos(raw: isize, x: i32, y: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE,
    };
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

/// mac：`y` 是 AppKit 顶边（与 `show_float` / `move_float` 同口径）。
#[cfg(target_os = "macos")]
pub(crate) fn set_float_pos(raw: isize, x: i32, y: i32) {
    crate::mac_win::set_top_left(raw, x, y);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn set_float_pos(_raw: isize, _x: i32, _y: i32) {}

/// 「素窗」显示：不带亚克力/系统阴影，窗口区域裁成圆角胶囊。
///
/// 给队列 HUD 这种**小尺寸**浮窗用（2026-12-14 现场）：
/// - `apply_window_acrylic` 会给整窗铺一层材质，小窗上会溢出一条灰带；
/// - DWM 还会给 topmost 窗画系统阴影，22px 高的胶囊下面拖着一条长影子。
/// 这里关掉非客户区渲染（阴影/边框）并把窗口 region 裁成胶囊形状，
/// 视觉上只剩 GPUI 自己画的那一枚圆角胶囊（含半透明）。
#[cfg(windows)]
pub(crate) fn show_float_plain(raw: isize, dark: bool, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOSIZE, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32)
            | (0x0004_0000i32)
            | (0x0008_0000i32)
            | (0x0002_0000i32)
            | (0x0001_0000i32);
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
        // DWMWA_NCRENDERING_POLICY = 2；DWMNCRP_DISABLED = 1：不画系统阴影/边框。
        let nc: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(2),
            &nc as *const _ as *const _,
            std::mem::size_of_val(&nc) as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
        crate::win_popup::resize_hwnd(raw, w, h);
        apply_pill_region(hwnd, w, h, x, y);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn show_float_plain(raw: isize, _dark: bool, x: i32, y: i32, w: f32, h: f32) {
    crate::mac_win::show_float(raw, x, y, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn show_float_plain(_raw: isize, _dark: bool, _x: i32, _y: i32, _w: f32, _h: f32) {}

/// 队列环承载窗显示：不加圆角 region（环、徽标、阴影、悬停胶囊都要画在球体之外），
/// 命中测试由子类化 WndProc 按圆判断，透明区返回 HTTRANSPARENT 点击穿透。
#[cfg(windows)]
pub(crate) fn show_balloon(raw: isize, dark: bool, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::Graphics::Gdi::SetWindowRgn;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, GetWindowRect, SetWindowLongPtrW, SetWindowLongW,
        SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW,
        WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32)
            | (0x0004_0000i32)
            | (0x0008_0000i32)
            | (0x0002_0000i32)
            | (0x0001_0000i32);
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        // 旧悬浮球曾套过圆角 region；确保解开，否则环外内容会被裁掉。
        let _ = SetWindowRgn(hwnd, None, true);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &(if dark { 1u32 } else { 0u32 }) as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let nc: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(2),
            &nc as *const _ as *const _,
            std::mem::size_of_val(&nc) as u32,
        );
        // 直接改尺寸，不走 resize_hwnd（它会把自己的 POPUP_HWND 覆盖成悬浮环窗）。
        let mut rc = windows::Win32::Foundation::RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            let (_, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(rc.left, rc.top);
            let pw = ((w as f64 * sx).round() as i32).max(1);
            let ph = ((h as f64 * sy).round() as i32).max(1);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                pw,
                ph,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        crate::mouse_hook::BALL_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        // 显示后再抬一次顶置 z-order，避免被后出现的顶置窗压住。
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn show_balloon(raw: isize, _dark: bool, x: i32, y: i32, w: f32, h: f32) {
    crate::mac_win::show_float(raw, x, y, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn show_balloon(_raw: isize, _dark: bool, _x: i32, _y: i32, _w: f32, _h: f32) {}

#[cfg(windows)]
static BALL_HIT_SIZE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// 当前球尺寸档（命中测试换算圆半径用）。
#[cfg(windows)]
pub(crate) fn set_ball_hit_size(size: crate::float_ball::BallSize) {
    use std::sync::atomic::Ordering;
    let v = match size {
        crate::float_ball::BallSize::Small => 0,
        crate::float_ball::BallSize::Medium => 1,
        crate::float_ball::BallSize::Large => 2,
    };
    BALL_HIT_SIZE.store(v, Ordering::Relaxed);
}

#[cfg(windows)]
fn ball_hit_size() -> crate::float_ball::BallSize {
    use std::sync::atomic::Ordering;
    match BALL_HIT_SIZE.load(Ordering::Relaxed) {
        0 => crate::float_ball::BallSize::Small,
        2 => crate::float_ball::BallSize::Large,
        _ => crate::float_ball::BallSize::Medium,
    }
}

/// 命中测试子类：只有球体圆内响应鼠标，其余透明区直接穿透给桌面/下层窗口。
#[cfg(windows)]
pub(crate) fn install_ball_hit_subclass(raw: isize) {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GetClientRect, GetWindowLongPtrW, SetWindowLongPtrW,
        GWLP_WNDPROC, HTCLIENT, HTTRANSPARENT, MA_NOACTIVATE, WM_MOUSEACTIVATE, WM_NCHITTEST,
    };

    static ORIG: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let current = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        let mine = wndproc as *const () as usize as isize;
        if current == mine {
            return;
        }
        ORIG.store(current, std::sync::atomic::Ordering::SeqCst);

        unsafe extern "system" fn wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let orig = ORIG.load(std::sync::atomic::Ordering::SeqCst);
            if orig == 0 {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            match msg {
                WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
                WM_NCHITTEST => {
                    let mut rect = RECT::default();
                    if GetClientRect(hwnd, &mut rect).is_ok() {
                        let mut pt = POINT {
                            x: (lparam.0 & 0xffff) as i16 as i32,
                            y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                        };
                        let _ = ScreenToClient(hwnd, &mut pt);
                        let cw = rect.right.max(1) as f32;
                        let ch = rect.bottom.max(1) as f32;
                        let sx = cw / crate::float_ball::BALLOON_W;
                        let sy = ch / crate::float_ball::BALLOON_H;
                        let d = ball_hit_size().diameter() * sx;
                        let bx = cw - crate::float_ball::BALLOON_RIGHT_INSET * sx - d;
                        let by = crate::float_ball::BALLOON_TOP_INSET * sy;
                        let (cx, cy, r) = (bx + d / 2.0, by + d / 2.0, d / 2.0 + 1.0);
                        let (dx, dy) = (pt.x as f32 - cx, pt.y as f32 - cy);
                        if dx * dx + dy * dy <= r * r {
                            return LRESULT(HTCLIENT as isize);
                        }
                    }
                    return LRESULT(HTTRANSPARENT as isize);
                }
                _ => {}
            }
            CallWindowProcW(
                Some(std::mem::transmute(orig)),
                hwnd,
                msg,
                wparam,
                lparam,
            )
        }

        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, mine);
    }
}

/// 素窗移动/换尺寸（宽度随角标位数变），同步重算胶囊 region。
#[cfg(windows)]
pub(crate) fn move_float_plain(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE,
    };
    if raw == 0 {
        return;
    }
    crate::win_popup::resize_hwnd(raw, w, h);
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        apply_pill_region(hwnd, w, h, x, y);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn move_float_plain(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    crate::mac_win::move_float(raw, x, y, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn move_float_plain(_raw: isize, _x: i32, _y: i32, _w: f32, _h: f32) {}

/// 胶囊 HUD 动画开始前：换尺寸 + 按目标位置所在屏重算圆角 region，
/// 位置留给逐帧 `set_float_plain_pos`（region 不用每帧重建，避免重绘闪烁）。
#[cfg(windows)]
pub(crate) fn prepare_float_plain(raw: isize, w: f32, h: f32, ax: i32, ay: i32) {
    use windows::Win32::Foundation::HWND;
    if raw == 0 {
        return;
    }
    crate::win_popup::resize_hwnd(raw, w, h);
    unsafe {
        apply_pill_region(HWND(raw as *mut std::ffi::c_void), w, h, ax, ay);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn prepare_float_plain(raw: isize, w: f32, h: f32, _ax: i32, _ay: i32) {
    crate::mac_win::resize(raw, w, h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn prepare_float_plain(_raw: isize, _w: f32, _h: f32, _ax: i32, _ay: i32) {}

/// 胶囊 HUD 跟随动画逐帧挪窗：只改位置（尺寸与 region 已由 prepare 设好）。
#[cfg(windows)]
pub(crate) fn set_float_plain_pos(raw: isize, x: i32, y: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE,
    };
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn set_float_plain_pos(raw: isize, x: i32, y: i32) {
    crate::mac_win::set_top_left(raw, x, y);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn set_float_plain_pos(_raw: isize, _x: i32, _y: i32) {}

/// 把窗口裁成胶囊（圆角 = 半高）。region 交给系统管理，不手动 DeleteObject。
#[cfg(windows)]
fn apply_pill_region(
    hwnd: windows::Win32::Foundation::HWND,
    w: f32,
    h: f32,
    ax: i32,
    ay: i32,
) {
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
    let (_work, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(ax, ay);
    let pw = ((w as f64 * sx).round() as i32).max(1);
    let ph = ((h as f64 * sy).round() as i32).max(1);
    let radius = ((7.0 * sy).round() as i32).clamp(2, ph.max(2));
    unsafe {
        let region = CreateRoundRectRgn(0, 0, pw + 1, ph + 1, radius, radius);
        let _ = SetWindowRgn(hwnd, Some(region), true);
    }
}

/// 文档窗（设置/密码库）外观：去标题栏 + DWM 圆角 + 亚克力。
#[cfg(windows)]
pub(crate) fn style_document(raw: isize, dark: bool, glass: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, WS_CAPTION, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU,
        WS_THICKFRAME,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0) as i32;
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        // 设置/密码库窗永远压在最上层：从剪贴板点进来时不能被别的窗口盖住。
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOPMOST.0 as isize);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
        // 圆角（Win11）+ 深色边框，和主弹窗同一观感。
        let round: u32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &round as *const _ as *const _,
            std::mem::size_of_val(&round) as u32,
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
    }
    apply_window_acrylic(raw, dark, glass);
}

#[cfg(not(windows))]
pub(crate) fn style_document(_raw: isize, _dark: bool, _glass: bool) {}

#[cfg(windows)]
pub(crate) fn show_document(
    raw: isize,
    logical_w: f32,
    logical_h: f32,
    dark: bool,
    glass: bool,
    scale: f32,
    anchor: Option<(i32, i32)>,
) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOZORDER,
        SWP_SHOWWINDOW, SW_SHOW,
    };
    if raw == 0 {
        return;
    }
    style_document(raw, dark, glass);
    let (x, y, pw, ph) =
        crate::win_popup::document_rect_for(raw, logical_w, logical_h, scale, anchor);
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            pw,
            ph,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        unsafe {
            let _ = SetForegroundWindow(HWND(raw as *mut std::ffi::c_void));
        }
    });
}

/// mac：所在屏居中 + 激活成 key window（文档窗要接收键盘）。尺寸是 pt，不乘 scale。
#[cfg(target_os = "macos")]
pub(crate) fn show_document(
    raw: isize,
    logical_w: f32,
    logical_h: f32,
    _dark: bool,
    _glass: bool,
    _scale: f32,
    anchor: Option<(i32, i32)>,
) {
    crate::mac_win::show_document(raw, logical_w, logical_h, anchor);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn show_document(
    _raw: isize,
    _logical_w: f32,
    _logical_h: f32,
    _dark: bool,
    _glass: bool,
    _scale: f32,
    _anchor: Option<(i32, i32)>,
) {
}

#[cfg(windows)]
pub(crate) fn resize_document(raw: isize, logical_w: f32, logical_h: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    if raw == 0 {
        return;
    }
    let (x, y, pw, ph) = crate::win_popup::document_rect(logical_w, logical_h);
    unsafe {
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            None,
            x,
            y,
            pw,
            ph,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn resize_document(raw: isize, logical_w: f32, logical_h: f32) {
    crate::mac_win::resize(raw, logical_w, logical_h);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn resize_document(_raw: isize, _logical_w: f32, _logical_h: f32) {}

/// 屏幕光标（物理像素）。
#[cfg(windows)]
pub(crate) fn cursor_pos() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (pt.x, pt.y)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn cursor_pos() -> (i32, i32) {
    crate::mac_win::cursor_pos()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn cursor_pos() -> (i32, i32) {
    (0, 0)
}

/// 窗口左上角（物理像素）。
#[cfg(windows)]
pub(crate) fn window_origin(raw: isize) -> (i32, i32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if raw == 0 {
        return (0, 0);
    }
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(HWND(raw as *mut std::ffi::c_void), &mut rc);
        (rc.left, rc.top)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn window_origin(raw: isize) -> (i32, i32) {
    crate::mac_win::window_origin(raw)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn window_origin(_raw: isize) -> (i32, i32) {
    (0, 0)
}

/// 鼠标左键此刻是否按着（悬浮球拖动结束判定用；不依赖抬起事件能否投递到窗口）。
#[cfg(windows)]
pub(crate) fn left_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // SAFETY: 无副作用的全局键态查询；0x01 = VK_LBUTTON。
    unsafe { (GetAsyncKeyState(0x01) as u16) & 0x8000 != 0 }
}

#[cfg(target_os = "macos")]
pub(crate) fn left_button_down() -> bool {
    crate::mac_win::left_button_down()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn left_button_down() -> bool {
    false
}

/// 悬浮球默认落点（鼠标所在屏工作区右侧、纵向 60%），坐标口径同 `show_float`。
///
/// 多屏时不能再用 (0,0) 所在主屏：Windows 的「主屏」未必是用户正在用的那块屏，
/// 而且主屏右侧可能被桌面挂件占住。首次出现跟随鼠标所在屏，用户拖动后落盘为准。
#[cfg(windows)]
pub(crate) fn default_ball_pos(size: f32) -> (i32, i32) {
    let (cx, cy) = cursor_point().unwrap_or((0, 0));
    let ((l, t, r, b), (scale, _)) = crate::win_popup::monitor_work_and_dpi(cx, cy);
    let s = (size as f64 * scale).round() as i32;
    let margin = (24.0 * scale).round() as i32;
    let x = (r - s - margin).max(l);
    let y = t + ((b - t) as f64 * 0.6).round() as i32 - s;
    (x, y.clamp(t, (b - s).max(t)))
}

/// 鼠标当前物理坐标。
#[cfg(windows)]
pub(crate) fn cursor_point() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// 球体是否被拖到了屏幕外/失效显示器：失效或越界就回默认落点，部分出界则夹回工作区。
#[cfg(windows)]
pub(crate) fn clamp_ball_pos(x: i32, y: i32, size: crate::float_ball::BallSize) -> (i32, i32) {
    let d = size.diameter();
    // 先用球心近似探测所在屏缩放，再用物理球径判断工作区。
    let mut probe = (x + 8, y + 8);
    let mut s;
    for _ in 0..2 {
        let (_, (sx, _)) = crate::win_popup::monitor_work_and_dpi(probe.0, probe.1);
        s = (d * sx as f32).round() as i32;
        probe = (x + s / 2, y + s / 2);
    }
    let ((l, t, r, b), (sx, _)) = crate::win_popup::monitor_work_and_dpi(probe.0, probe.1);
    s = (d * sx as f32).round() as i32;
    let center_in = probe.0 >= l && probe.0 < r && probe.1 >= t && probe.1 < b;
    if !center_in {
        return default_ball_pos(d);
    }
    let nx = x.clamp(l, (r - s).max(l));
    let ny = y.clamp(t, (b - s).max(t));
    (nx, ny)
}

/// 轮询鼠标是否在球体圆内（透明区被子类化命中测试放行后 GPUI 收不到 mouse-leave，
/// 悬停态必须靠全局光标位置兜底，否则胶囊会粘住不消失）。
#[cfg(windows)]
pub(crate) fn cursor_over_ball(raw: isize) -> Option<bool> {
    // 诊断开关：自动化/无交互桌面抓图时设置 CLIPX_FLOATBALL_FORCE_HOVER=1 固定展示悬停胶囊。
    static FORCE_HOVER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FORCE_HOVER.get_or_init(|| std::env::var_os("CLIPX_FLOATBALL_FORCE_HOVER").is_some()) {
        return Some(true);
    }
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
    if raw == 0 {
        return Some(false);
    }
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return Some(false);
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return Some(false);
        }
        let _ = ScreenToClient(hwnd, &mut pt);
        let cw = rc.right.max(1) as f32;
        let ch = rc.bottom.max(1) as f32;
        let sx = cw / crate::float_ball::BALLOON_W;
        let sy = ch / crate::float_ball::BALLOON_H;
        let d = ball_hit_size().diameter() * sx;
        let bx = cw - crate::float_ball::BALLOON_RIGHT_INSET * sx - d;
        let by = crate::float_ball::BALLOON_TOP_INSET * sy;
        let (cx, cy, r) = (bx + d / 2.0, by + d / 2.0, d / 2.0 + 1.0);
        let (dx, dy) = (pt.x as f32 - cx, pt.y as f32 - cy);
        Some(dx * dx + dy * dy <= r * r)
    }
}

#[cfg(not(windows))]
pub(crate) fn clamp_ball_pos(x: i32, y: i32, _size: crate::float_ball::BallSize) -> (i32, i32) {
    (x, y)
}

#[cfg(not(windows))]
pub(crate) fn cursor_over_ball(_raw: isize) -> Option<bool> {
    None
}

#[cfg(target_os = "macos")]
pub(crate) fn default_ball_pos(size: f32) -> (i32, i32) {
    crate::mac_win::default_ball_pos(size)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn default_ball_pos(_size: f32) -> (i32, i32) {
    (0, 0)
}

/// 由球本体左上角（物理像素）反推承载窗左上角。
/// 承载窗比球大：球靠右、距顶 88 逻辑像素，其余透明区给胶囊/阴影/徽标留位。
#[cfg(windows)]
pub(crate) fn ball_window_pos(ball_x: i32, ball_y: i32, size: crate::float_ball::BallSize) -> (i32, i32) {
    // 先按球心所在显示器取 DPI（跨屏时缩放可能不同）。
    let mut probe = (ball_x + 8, ball_y + 8);
    for _ in 0..2 {
        let (_, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(probe.0, probe.1);
        let d = size.diameter();
        probe = (
            ball_x + (d * sx as f32 * 0.5).round() as i32,
            ball_y + (d * sy as f32 * 0.5).round() as i32,
        );
    }
    let (_, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(probe.0, probe.1);
    let (ix, iy) = crate::float_ball::logical_ball_inset(size, sx, sy);
    (ball_x - ix, ball_y - iy)
}

#[cfg(target_os = "macos")]
pub(crate) fn ball_window_pos(ball_x: i32, ball_y: i32, size: crate::float_ball::BallSize) -> (i32, i32) {
    let (ix, iy) = crate::float_ball::logical_ball_inset(size, 1.0, 1.0);
    (ball_x - ix, ball_y - iy)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn ball_window_pos(ball_x: i32, ball_y: i32, _size: crate::float_ball::BallSize) -> (i32, i32) {
    (ball_x, ball_y)
}

/// 由承载窗左上角（物理像素）正推球本体左上角；拖拽结束后回投落盘用。
#[cfg(windows)]
pub(crate) fn ball_origin_from_window(win_x: i32, win_y: i32, size: crate::float_ball::BallSize) -> (i32, i32) {
    let mut probe = (win_x + 8, win_y + 8);
    let mut inset = (0, 0);
    for _ in 0..2 {
        let (_, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(probe.0, probe.1);
        inset = crate::float_ball::logical_ball_inset(size, sx, sy);
        probe = (win_x + inset.0, win_y + inset.1);
    }
    (win_x + inset.0, win_y + inset.1)
}

#[cfg(target_os = "macos")]
pub(crate) fn ball_origin_from_window(win_x: i32, win_y: i32, size: crate::float_ball::BallSize) -> (i32, i32) {
    let (ix, iy) = crate::float_ball::logical_ball_inset(size, 1.0, 1.0);
    (win_x + ix, win_y + iy)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn ball_origin_from_window(win_x: i32, win_y: i32, _size: crate::float_ball::BallSize) -> (i32, i32) {
    (win_x, win_y)
}

/// 拖动排队：SetWindowPos 不能在 GPUI 鼠标事件里同步跑
/// （跨屏 WM_MOVE 会重入 AsyncApp::update 崩）。独立 worker 只保留最新一条。
#[cfg(windows)]
pub(crate) fn queue_window_move(raw: isize, x: i32, y: i32) {
    use std::sync::mpsc;
    use std::sync::OnceLock;
    static TX: OnceLock<mpsc::Sender<(isize, i32, i32)>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(isize, i32, i32)>();
        std::thread::Builder::new()
            .name("clipx-window-move".into())
            .spawn(move || {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{
                    SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
                };
                while let Ok((raw, x, y)) = rx.recv() {
                    unsafe {
                        let _ = SetWindowPos(
                            HWND(raw as *mut std::ffi::c_void),
                            None,
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            })
            .ok();
        tx
    });
    let _ = tx.send((raw, x, y));
}

#[cfg(target_os = "macos")]
pub(crate) fn queue_window_move(raw: isize, x: i32, y: i32) {
    crate::mac_win::queue_move(raw, x, y, 0, 0.0);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn queue_window_move(_raw: isize, _x: i32, _y: i32) {}

#[cfg(windows)]
pub(crate) fn hide_float(raw: isize) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut std::ffi::c_void), SW_HIDE);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn hide_float(raw: isize) {
    crate::mac_win::hide(raw);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn hide_float(_raw: isize) {}
