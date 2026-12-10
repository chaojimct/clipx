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
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_CAPTION, WS_MAXIMIZEBOX,
        WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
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
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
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
    let (x, y, pw, ph) = crate::win_popup::document_rect_for(raw, logical_w, logical_h, scale);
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
