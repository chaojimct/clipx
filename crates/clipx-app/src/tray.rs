//! 原生托盘（Win32 Shell_NotifyIconW）。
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

/// 起托盘线程。`initial` 是**带图标的**首帧状态。
///
/// 必须带图标：`NIM_ADD` 时 `hIcon` 为空会**注册成功但托盘里什么都不画**
/// （右键菜单照样能弹，因为回调消息是通的）—— 2026-12-13 用户报的
/// 「托盘没有图标，右键却正常」正是这个：旧实现 `TrayState::default()`
/// 的 `icon` 是空 Vec，`make_icon` 返回 None，于是 `NIM_ADD` 挂了个空图标；
/// 之后只有等某次 `refresh_tray` 才会补上，而启动路径一次都没调过。
///
/// 返回 None = 系统托盘不可用（与旧实现一致：只打日志，不致命）。
#[cfg(windows)]
pub fn spawn(evt_tx: Sender<crate::logic::AppEvt>, initial: TrayState) -> Option<TrayHandle> {
    let (tx, rx) = channel::<Cmd>();
    let (ready_tx, ready_rx) = channel::<bool>();
    std::thread::Builder::new()
        .name("clipx-tray".into())
        .spawn(move || win::run(evt_tx, rx, ready_tx, initial))
        .ok()?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(true) => Some(TrayHandle { tx }),
        _ => None,
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn spawn(
    _evt_tx: Sender<crate::logic::AppEvt>,
    _initial: TrayState,
) -> Option<TrayHandle> {
    None
}

/// macOS：菜单栏状态项由 `mac_win::install_status_item` 在 GPUI 主线程建好，
/// 这里只收逻辑线程推来的最新状态，菜单展开前（`menuNeedsUpdate:`）读取。
#[cfg(target_os = "macos")]
static MAC_LATEST: std::sync::Mutex<Option<TrayState>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
pub fn mac_latest() -> Option<TrayState> {
    MAC_LATEST.lock().ok().and_then(|g| g.clone())
}

#[cfg(target_os = "macos")]
pub fn spawn(_evt_tx: Sender<crate::logic::AppEvt>, initial: TrayState) -> Option<TrayHandle> {
    let (tx, rx) = channel::<Cmd>();
    if let Ok(mut g) = MAC_LATEST.lock() {
        *g = Some(initial);
    }
    let spawned = std::thread::Builder::new()
        .name("clipx-tray-mac".into())
        .spawn(move || {
            while let Ok(Cmd::State(st)) = rx.recv() {
                if let Ok(mut g) = MAC_LATEST.lock() {
                    *g = Some(*st);
                }
            }
        });
    match spawned {
        Ok(_) => Some(TrayHandle { tx }),
        Err(e) => {
            eprintln!("菜单栏状态线程启动失败: {e}");
            None
        }
    }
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
    const ID_ONBOARDING: usize = 7;
    const ID_MCP: usize = 8;
    const ID_REPAIR: usize = 9;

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
        initial: TrayState,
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

            // 首帧图标来自逻辑层（已按批量模式上色 + 叠 F/L 字母）。
            // 拿不到（资产缺失/解码失败）时退回内置的青色剪贴板，
            // 绝不能让 NIM_ADD 挂一个空图标——那正是「托盘没图标」的成因。
            let (hicon, icon_src) = match make_icon(&initial.icon, initial.icon_w, initial.icon_h) {
                Some(h) => (h, "asset"),
                None => (fallback_icon().unwrap_or_default(), "fallback"),
            };
            if hicon.is_invalid() {
                crate::win_popup::write_data_log("tray.log", "icon build failed (empty HICON)");
            }
            let tip = truncate_tip(if initial.tip.is_empty() {
                "clipx"
            } else {
                &initial.tip
            });
            // 下面 `initial` 会被移进 Shared，日志里要用的字段先取出来。
            let (icon_w, icon_h) = (initial.icon_w, initial.icon_h);

            let shared = Box::into_raw(Box::new(Shared {
                evt_tx,
                state: Mutex::new(initial),
                hwnd,
                hicon: Mutex::new(hicon),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared as isize);

            let mut nid = notify_data(hwnd, hicon, "clipx");
            nid.szTip = tip;
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                crate::win_popup::write_data_log("tray.log", "NIM_ADD failed");
                let _ = ready_tx.send(false);
                return;
            }
            crate::win_popup::write_data_log(
                "tray.log",
                &format!(
                    "NIM_ADD ok icon={}x{} src={}",
                    icon_w, icon_h, icon_src
                ),
            );
            // 图标真画出来才算 ready：空 HICON 时 NIM_ADD 也返回 true。
            let _ = ready_tx.send(!hicon.is_invalid());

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
        append(menu, MF_STRING, ID_TOGGLE, crate::i18n::t("显示 / 隐藏"));
        append(menu, MF_STRING, ID_PAUSE, &st.pause_label);
        let clear_flags = if st.clear_label.contains("确认")
            || st.clear_label.contains("confirm")
            || st.clear_label.contains("Confirm")
        {
            MF_STRING
        } else {
            MF_STRING
        };
        append(menu, clear_flags, ID_CLEAR, &st.clear_label);
        append(menu, MF_STRING, ID_REPAIR, crate::i18n::t("修复剪贴板"));
        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, ID_SETTINGS, crate::i18n::t("设置"));
        append(menu, MF_STRING, ID_MCP, crate::i18n::t("MCP 服务"));
        append(menu, MF_STRING, ID_ONBOARDING, crate::i18n::t("新手引导"));
        append(menu, MF_STRING, ID_ABOUT, &st.about_label);
        append(menu, MF_SEPARATOR, 0, "");
        append(menu, MF_STRING, ID_QUIT, crate::i18n::t("退出"));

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
            ID_REPAIR => {
                let _ = sh.evt_tx.send(AppEvt::TrayRepairClipboard);
            }
            ID_SETTINGS => {
                let _ = sh.evt_tx.send(AppEvt::OpenPlugin);
            }
            ID_MCP => {
                let _ = sh.evt_tx.send(AppEvt::OpenPluginAt("mcp".to_string()));
            }
            ID_ONBOARDING => {
                let _ = sh.evt_tx.send(AppEvt::OnboardingOpen);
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

    /// 内置兜底图标：资产解码失败 / 逻辑层还没推首帧时用。
    ///
    /// 托盘图标**绝不能为空**：`NIM_ADD` 挂空 HICON 会注册成功但托盘里什么都不画
    /// （右键菜单照样能弹）——2026-12-13 用户报的「托盘没有图标」就是这个。
    /// 形状对齐 `assets/tray.png`：青色剪贴板 + 浅色夹子，64×64（与资产同画布）。
    unsafe fn fallback_icon() -> Option<HICON> {
        const S: i32 = 64;
        const MAIN: [u8; 4] = [19, 148, 147, 255];
        const BAR: [u8; 4] = [181, 232, 231, 255];
        const PAPER: [u8; 4] = [248, 250, 250, 255];
        let mut rgba = vec![0u8; (S * S * 4) as usize];
        let mut put = |x: i32, y: i32, c: [u8; 4]| {
            if !(0..S).contains(&x) || !(0..S).contains(&y) {
                return;
            }
            let i = ((y * S + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&c);
        };
        // 主体：圆角剪贴板（外圈主色）。
        for y in 6..58 {
            for x in 10..54 {
                // 2px 圆角：四角各切掉一个直角三角形。
                let cx = (x - 10).min(53 - x);
                let cy = (y - 6).min(57 - y);
                if cx + cy < 2 {
                    continue;
                }
                put(x, y, MAIN);
            }
        }
        // 纸面：内部浅色，留出主色边框。
        for y in 16..52 {
            for x in 16..48 {
                put(x, y, PAPER);
            }
        }
        // 顶部夹子：实体块 + 中心浅色开口，16px 下仍能看出「剪贴板」。
        for y in 2..12 {
            for x in 22..42 {
                put(x, y, BAR);
            }
        }
        for y in 5..9 {
            for x in 27..37 {
                put(x, y, MAIN);
            }
        }
        make_icon(&rgba, S as u32, S as u32)
    }
}
