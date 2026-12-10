//! 原生托盘（Win32 Shell_NotifyIconW），替代 Slint 的 SystemTrayIcon。
//!
//! 独立线程建一个隐藏顶层窗 + 消息泵；逻辑线程通过 mpsc 推状态（提示文案 /
//! 菜单文案 / 图标），菜单动作回投 `AppEvt`。不引入新依赖，沿用 windows crate。

#![cfg_attr(not(windows), allow(unused))]

use std::sync::mpsc::{channel, Receiver, Sender};

/// 托盘一次完整状态（逻辑线程整包推，托盘线程整包应用）。
#[derive(Clone, Default)]
pub struct TrayState {
    pub tip: String,
    pub pause_label: String,
    pub clear_label: String,
    pub about_label: String,
    /// RGBA8，行优先。
    pub icon: Vec<u8>,
    pub icon_w: u32,
    pub icon_h: u32,
}

#[derive(Clone)]
pub struct TrayHandle {
    tx: Sender<Cmd>,
}

enum Cmd {
    State(Box<TrayState>),
}

impl TrayHandle {
    pub fn set_state(&self, state: TrayState) {
        let _ = self.tx.send(Cmd::State(Box::new(state)));
    }
}

/// 起托盘线程。返回 None = 系统托盘不可用（与旧实现一致：只打日志，不致命）。
#[cfg(windows)]
pub fn spawn(evt_tx: Sender<crate::logic::AppEvt>) -> Option<TrayHandle> {
    let (tx, rx) = channel::<Cmd>();
    let (ready_tx, ready_rx) = channel::<bool>();
    std::thread::Builder::new()
        .name("clipx-tray".into())
        .spawn(move || win::run(evt_tx, rx, ready_tx))
        .ok()?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(true) => Some(TrayHandle { tx }),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn spawn(_evt_tx: Sender<crate::logic::AppEvt>) -> Option<TrayHandle> {
    None
}

#[cfg(windows)]
mod win {
    use super::{Cmd, Receiver, Sender, TrayState};
    use crate::logic::AppEvt;
    use std::sync::Mutex;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetWindowLongPtrW, LoadCursorW, PeekMessageW, PostMessageW, RegisterClassW,
        SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
        CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HCURSOR, HICON, HMENU, ICONINFO,
        MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        WM_APP, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };

    const TRAY_UID: u32 = 1;
    const CB_MSG: u32 = WM_APP + 0x51;
    const ID_TOGGLE: usize = 1;
    const ID_PAUSE: usize = 2;
    const ID_CLEAR: usize = 3;
    const ID_SETTINGS: usize = 4;
    const ID_ABOUT: usize = 5;
    const ID_QUIT: usize = 6;

    struct Shared {
        evt_tx: Sender<AppEvt>,
        state: Mutex<TrayState>,
        hwnd: HWND,
        hicon: Mutex<HICON>,
    }
    // 只在托盘线程内使用（HWND/HICON 非 Send 的约束由「不跨线程访问」保证）。
    unsafe impl Send for Shared {}

    pub(super) fn run(
        evt_tx: Sender<AppEvt>,
        rx: Receiver<Cmd>,
        ready_tx: Sender<bool>,
    ) {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                let _ = ready_tx.send(false);
                return;
            };
            let hinst = HINSTANCE(hinst.0);
            let cls_name = windows::core::w!("clipx_tray_wnd");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_ARROW)
                    .unwrap_or(HCURSOR::default()),
                lpszClassName: cls_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW,
                cls_name,
                windows::core::w!("clipx-tray"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst),
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    let _ = ready_tx.send(false);
                    return;
                }
            };

            let mut init = TrayState::default();
            init.tip = "clipx".into();
            init.pause_label = "暂停采集".into();
            init.clear_label = "清空历史".into();
            init.about_label = "关于 clipx".into();
            let hicon = make_icon(&init.icon, init.icon_w, init.icon_h).unwrap_or_default();

            let shared = Box::into_raw(Box::new(Shared {
                evt_tx,
                state: Mutex::new(init),
                hwnd,
                hicon: Mutex::new(hicon),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared as isize);

            let mut nid = notify_data(hwnd, hicon, "clipx");
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                crate::win_popup::write_data_log("tray.log", "NIM_ADD failed");
                let _ = ready_tx.send(false);
                return;
            }
            crate::win_popup::write_data_log("tray.log", "NIM_ADD ok");
            let _ = ready_tx.send(true);

            loop {
                // 状态更新优先（不阻塞消息泵）
                let mut quit = false;
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::State(st)) => {
                            let sh = &*shared;
                            let tip = truncate_tip(&st.tip);
                            if st.icon_w > 0 && st.icon_h > 0 {
                                if let Some(new_icon) =
                                    make_icon(&st.icon, st.icon_w, st.icon_h)
                                {
                                    let old = *sh.hicon.lock().unwrap();
                                    *sh.hicon.lock().unwrap() = new_icon;
                                    nid.hIcon = new_icon;
                                    if !old.is_invalid() {
                                        let _ = DestroyIcon(old);
                                    }
                                }
                            }
                            nid.szTip = tip;
                            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                            *sh.state.lock().unwrap() = *st;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            quit = true;
                            break;
                        }
                    }
                }
                if quit {
                    break;
                }
                // 泵托盘窗口消息（右键菜单 / 点击回调都在这里派发）
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }

            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !nid.hIcon.is_invalid() {
                let _ = DestroyIcon(nid.hIcon);
            }
            let _ = DestroyWindow(hwnd);
        }
    }

    fn notify_data(hwnd: HWND, hicon: HICON, tip: &str) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: CB_MSG,
            hIcon: hicon,
            szTip: truncate_tip(tip),
            ..Default::default()
        }
    }

    fn truncate_tip(s: &str) -> [u16; 128] {
        let mut out = [0u16; 128];
        for (i, c) in s.encode_utf16().take(127).enumerate() {
            out[i] = c;
        }
        out
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Shared;
        if msg == CB_MSG && !ptr.is_null() {
            let sh = &*ptr;
            match (lp.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP => {
                    let _ = sh.evt_tx.send(AppEvt::Toggle);
                }
                WM_RBUTTONUP => show_menu(sh),
                _ => {}
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    unsafe fn show_menu(sh: &Shared) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let st = sh.state.lock().unwrap().clone();
        append(menu, MF_STRING, ID_TOGGLE, "显示 / 隐藏");
        append(menu, MF_STRING, ID_PAUSE, &st.pause_label);
        let clear_flags = if st.clear_label.contains("确认") {
            MF_STRING
        } else {
            MF_STRING
        };
        append(menu, clear_flags, ID_CLEAR, &st.clear_label);
        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, ID_SETTINGS, "设置");
        append(menu, MF_STRING, ID_ABOUT, &st.about_label);
        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, ID_QUIT, "退出");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // 经典要求：弹菜单前把窗口设前台，弹完补一条 WM_NULL，否则点外面菜单不消失。
        let _ = SetForegroundWindow(sh.hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            sh.hwnd,
            None,
        );
        let _ = PostMessageW(Some(sh.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            ID_TOGGLE => {
                let _ = sh.evt_tx.send(AppEvt::Toggle);
            }
            ID_PAUSE => {
                let _ = sh.evt_tx.send(AppEvt::TrayPause);
            }
            ID_CLEAR => {
                let _ = sh.evt_tx.send(AppEvt::TrayClear);
            }
            ID_SETTINGS => {
                let _ = sh.evt_tx.send(AppEvt::OpenPlugin);
            }
            ID_ABOUT => {
                let _ = sh.evt_tx.send(AppEvt::OpenPluginAt("about".to_string()));
            }
            ID_QUIT => crate::quit(),
            _ => {}
        }
    }

    unsafe fn append(menu: HMENU, flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS, id: usize, text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    }

    /// RGBA → HICON（32bpp DIB + 全零掩码，保留 alpha）。
    unsafe fn make_icon(rgba: &[u8], w: u32, h: u32) -> Option<HICON> {
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return None;
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(color.0));
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        for i in 0..(w * h) as usize {
            dst[i * 4] = rgba[i * 4 + 2];
            dst[i * 4 + 1] = rgba[i * 4 + 1];
            dst[i * 4 + 2] = rgba[i * 4];
            dst[i * 4 + 3] = rgba[i * 4 + 3];
        }
        let mask = CreateBitmap(w as i32, h as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: windows::Win32::Foundation::BOOL(1),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(HGDIOBJ(mask.0));
        let _ = DeleteObject(HGDIOBJ(color.0));
        icon
    }
}
