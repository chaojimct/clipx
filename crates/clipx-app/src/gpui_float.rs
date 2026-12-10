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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
pub(crate) fn move_float(_raw: isize, _x: i32, _y: i32, _w: f32, _h: f32) {}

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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
pub(crate) fn window_origin(_raw: isize) -> (i32, i32) {
    (0, 0)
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

#[cfg(not(windows))]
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

#[cfg(not(windows))]
pub(crate) fn hide_float(_raw: isize) {}
