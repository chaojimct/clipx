//! macOS 键盘钩子：会话级主动 CGEventTap，对齐 Windows 的 WH_KEYBOARD_LL。
//!
//! 架构与 Windows 一致：弹窗**不抢焦点**（目标应用始终在前台，粘贴只需 Cmd+V），
//! 弹窗可见期间吞掉普通按键、翻译成 [`KeyEvt`] 交给逻辑线程。绑定表复用跨平台的
//! `keymap::route`，按键码先换成 Windows 虚键码（物理位置等价），字符走
//! `CGEventKeyboardGetUnicodeString`（布局感知，等价 `ToUnicodeEx`）。
//!
//! 与 Windows 的差异：
//! - 修饰键 `flagsChanged` 一律放行、只记账 —— mac 没有「单按 Alt 进窗口菜单」，
//!   不需要吞修饰键，也就没有「吞 down 必吞 up」的修饰键卡死问题；
//! - 普通键「吞 down 必吞 up」照旧（按键码位图记账）；
//! - Cmd 组合先按原样路由，没命中再把 Cmd 当 Ctrl 重路由一次：
//!   mac 用户的 Cmd+A/Z/P/回车 与 Windows 的 Ctrl 系同义；
//! - Control/Cmd 组合没命中绑定就放行（输入法切换 Ctrl+Space、Cmd+Tab 等归系统）。
//!
//! 主动 tap 需要「辅助功能」授权：未授权时 `CGEventTapCreate` 返回 NULL，
//! 钩子线程弹一次系统授权框后每 2s 重试，用户授权后无需重启即生效。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, Ordering};

use super::{send, KeyEvt};
use crate::settings::{Hotkey, MOD_ALT, MOD_CAPS, MOD_CONTROL, MOD_SHIFT, MOD_WIN};

type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;
type TapCallback = unsafe extern "C" fn(
    proxy: *mut c_void,
    etype: u32,
    event: CGEventRef,
    user: *mut c_void,
) -> CGEventRef;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventKeyboardGetUnicodeString(
        event: CGEventRef,
        max_len: usize,
        actual_len: *mut usize,
        buf: *mut u16,
    );
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(
        alloc: *const c_void,
        port: CFMachPortRef,
        order: isize,
    ) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

// CGEventTapLocation / Placement / Options
const SESSION_TAP: u32 = 1;
const HEAD_INSERT: u32 = 0;
const TAP_DEFAULT: u32 = 0;
// CGEventType
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
// CGEventField
const FIELD_KEYCODE: u32 = 9;
const FIELD_USER_DATA: u32 = 42;
// CGEventFlags
const F_CAPS: u64 = 0x0001_0000;
const F_SHIFT: u64 = 0x0002_0000;
const F_CTRL: u64 = 0x0004_0000;
const F_ALT: u64 = 0x0008_0000;
const F_CMD: u64 = 0x0010_0000;
// CGEventSourceStateID::CombinedSessionState
const COMBINED_SESSION_STATE: i32 = 0;

/// kVK_ANSI_V（批量推进看它的松键）。
const KC_V: u16 = 0x09;

static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
/// 吞掉 keydown 的按键码位图（0..128）：对应 keyup 也必须吞，否则前台应用收到半个按键。
static SWALLOWED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// 批量推进：目标应用里 Cmd+V 按下时武装，松开时消费（与 Windows `PASTE_ARMED` 同语义）。
static PASTE_ARMED: AtomicBool = AtomicBool::new(false);
/// tap 最近一次自己上报全局热键（呼出/文件跳转/批量）的时刻：
/// 同一下按键 Carbon 全局热键可能再报一次，热键线程据此去重。
static LAST_HOTKEY_EMIT_MS: AtomicU64 = AtomicU64::new(0);

// ===== Finder 快速查找（对应 Windows 的 Explorer 快查钩子快路径） =====
//
// tap 回调里不能跑 AX（单次消息可能卡到 0.25s，tap 超时会被系统摘掉），所以前台
// 状态由 `finder_watch` 线程 120ms 采样一次写进原子量，回调只读原子量。
/// 前台 Finder 的 pid（不是 Finder 为 0）。
static FINDER_FG: AtomicI32 = AtomicI32::new(0);
/// Finder 焦点在输入框里（重命名 / 搜索栏 / 前往框）。
static FINDER_EDIT: AtomicBool = AtomicBool::new(true);
/// Finder 前台但没有焦点窗口 = 桌面。
static FINDER_DESKTOP: AtomicBool = AtomicBool::new(false);
/// 最近一次在 Finder 里按回车（= 重命名）/ Cmd 组合（Cmd+F 等会把焦点挪进输入框）的时刻：
/// 采样有 120ms 滞后，这段时间内的字符留给 Finder。
static FINDER_GRACE_MS: AtomicU64 = AtomicU64::new(0);
static FINDER_WATCH: std::sync::Once = std::sync::Once::new();
/// 前台应用 pid（前台是自己时为 0）：行内补全换应用即重置 buffer。
static FRONT_PID: AtomicI32 = AtomicI32::new(-1);
/// 前台是否终端应用（观察线程采样，回调只读）。
static FRONT_TERMINAL: AtomicBool = AtomicBool::new(false);

fn finder_watch_start() {
    FINDER_WATCH.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("clipx-finder-watch".into())
            .spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_millis(120));
                let front = crate::mac_win::frontmost_pid() as i32;
                let prev_front = FRONT_PID.swap(front, Ordering::SeqCst);
                if prev_front != front {
                    FRONT_TERMINAL.store(
                        front != 0 && crate::mac_win::frontmost_is_terminal(),
                        Ordering::SeqCst,
                    );
                }
                if prev_front != front && super::INLINE_ENABLED.load(Ordering::SeqCst) {
                    send(KeyEvt::InlineReset);
                }
                let fg = if crate::mac_filejump::finder_is_frontmost() {
                    crate::mac_win::frontmost_pid() as i32
                } else {
                    0
                };
                if fg != 0 {
                    FINDER_EDIT.store(crate::mac_filejump::finder_focus_is_edit(), Ordering::SeqCst);
                    let desk = crate::mac_ax::app(fg)
                        .and_then(|a| a.elem("AXFocusedWindow"))
                        .map(|w| w.role() != "AXWindow")
                        .unwrap_or(true);
                    FINDER_DESKTOP.store(desk, Ordering::SeqCst);
                } else {
                    FINDER_EDIT.store(true, Ordering::SeqCst);
                }
                let prev = FINDER_FG.swap(fg, Ordering::SeqCst);
                // 会话中前台离开 Finder（Cmd+Tab / 点了别的应用）→ 收掉浮层。
                if super::QF_ACTIVE.load(Ordering::SeqCst) && prev != 0 && fg == 0 {
                    send(KeyEvt::QfEnd);
                }
            });
    });
}

/// 返回 true = 吞键。只在 Finder 前台、快查开启且主弹窗隐藏时调用。
fn qf_handle(vk: u32, mods: u32, event: CGEventRef) -> bool {
    let finder = FINDER_FG.load(Ordering::SeqCst);
    if super::QF_ACTIVE.load(Ordering::SeqCst) {
        if finder == 0 || FINDER_EDIT.load(Ordering::SeqCst) {
            send(KeyEvt::QfEnd);
            return false;
        }
        return qf_session_key(vk, mods, event);
    }
    if finder == 0 {
        return false;
    }
    let cmdish = mods & (MOD_WIN | MOD_CONTROL | MOD_ALT) != 0;
    if vk == 0x0D || cmdish {
        FINDER_GRACE_MS.store(now_ms(), Ordering::SeqCst);
        return false;
    }
    // 导航/功能键/空格（Quick Look）不触发会话（与 Windows 排除表一致）。
    if matches!(
        vk,
        0x1B | 0x08 | 0x25 | 0x26 | 0x27 | 0x28 | 0x2E | 0x09 | 0x20 | 0x21 | 0x22 | 0x23 | 0x24
    ) || (0x70..=0x87).contains(&vk)
    {
        return false;
    }
    if FINDER_EDIT.load(Ordering::SeqCst)
        || now_ms().saturating_sub(FINDER_GRACE_MS.load(Ordering::SeqCst)) < 1500
    {
        return false;
    }
    let Some(ch) = event_char(event) else {
        return false;
    };
    if ch <= ' ' {
        return false;
    }
    let frame = finder as isize;
    super::qf_set_session(frame);
    send(KeyEvt::QfStart {
        frame,
        desktop: FINDER_DESKTOP.load(Ordering::SeqCst),
        ch,
    });
    true
}

/// 会话中：接管键盘（Finder 自带的「按名字跳选」不再收到字符）。
fn qf_session_key(vk: u32, mods: u32, event: CGEventRef) -> bool {
    let cmd_or_ctrl = mods & (MOD_WIN | MOD_CONTROL) != 0;
    // Cmd/Ctrl+1..9：快选对应行（Windows 是 Ctrl+数字）。
    if cmd_or_ctrl && mods & MOD_ALT == 0 && (0x31..=0x39).contains(&vk) {
        send(KeyEvt::QfQuickSelect((vk - 0x31) as u8));
        return true;
    }
    // 其它修饰组合：结束会话并放行（系统快捷键照常可用）。
    if cmd_or_ctrl || mods & MOD_ALT != 0 {
        send(KeyEvt::QfEnd);
        return false;
    }
    match vk {
        0x1B => send(KeyEvt::QfEsc),
        0x0D => send(KeyEvt::QfEnter),
        0x26 => send(KeyEvt::QfUp),
        0x28 => send(KeyEvt::QfDown),
        0x25 | 0x21 => send(KeyEvt::QfPage(-1)),
        0x27 | 0x22 => send(KeyEvt::QfPage(1)),
        0x08 => send(KeyEvt::QfBackspace),
        0x24 => send(KeyEvt::QfHome),
        0x23 => send(KeyEvt::QfEndKey),
        0x2E => {}
        _ => {
            if let Some(c) = event_char(event) {
                if c >= ' ' {
                    send(KeyEvt::QfChar(c));
                }
            }
        }
    }
    true
}

// ===== 行内补全观察者（对应 Windows `inline_handle`） =====
//
// 普通字符只观察不吞（照常进前台输入框，逻辑层镜像一份 buffer 做检索）；
// 只有行内卡片/列表可见时才吞导航、Tab、Esc。
fn inline_handle(vk: u32, mods: u32, event: CGEventRef) -> bool {
    if FRONT_PID.load(Ordering::SeqCst) == 0 {
        // 前台是自己（设置窗等）：不参与。
        return false;
    }
    // 关掉「终端里也启用」时，终端里的按键不进 buffer，也不被卡片接管。
    if FRONT_TERMINAL.load(Ordering::SeqCst) && !super::INLINE_IN_TERMINAL.load(Ordering::SeqCst) {
        send(KeyEvt::InlineReset);
        return false;
    }
    // Cmd/Ctrl/Option 组合：快捷键语义，重置不吞。
    if mods & (MOD_WIN | MOD_CONTROL | MOD_ALT) != 0 {
        send(KeyEvt::InlineReset);
        return false;
    }
    let visible = super::INLINE_VISIBLE.load(Ordering::SeqCst);
    let ghost = super::INLINE_GHOST.load(Ordering::SeqCst);
    match vk {
        0x1B => {
            if visible || ghost {
                send(KeyEvt::InlineEsc);
                return true;
            }
            send(KeyEvt::InlineReset);
            return false;
        }
        0x26 => {
            if visible {
                send(KeyEvt::InlineNav(-1));
                return true;
            }
            send(KeyEvt::InlineReset);
            return false;
        }
        0x28 => {
            if visible {
                send(KeyEvt::InlineNav(1));
                return true;
            }
            if ghost {
                send(KeyEvt::InlineExpand);
                return true;
            }
            send(KeyEvt::InlineReset);
            return false;
        }
        0x09 => {
            if let Some(evt) = super::inline_tab_evt(
                visible,
                ghost,
                super::INLINE_ACCEPTABLE.load(Ordering::SeqCst),
            ) {
                send(evt);
                return true;
            }
            send(KeyEvt::InlineReset);
            return false;
        }
        0x0D => {
            if visible {
                send(KeyEvt::InlineEnter);
                return true;
            }
            send(KeyEvt::InlineDismiss);
            return false;
        }
        0x08 => {
            send(KeyEvt::InlineBackspace);
            return false;
        }
        0x25 | 0x27 | 0x24 | 0x23 | 0x21 | 0x22 | 0x2E | 0x20 => {
            send(KeyEvt::InlineReset);
            return false;
        }
        _ => {}
    }
    if (0x70..=0x87).contains(&vk) {
        send(KeyEvt::InlineReset);
        return false;
    }
    match event_char(event) {
        Some(c) if c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '/' | ':') => {
            send(KeyEvt::InlineChar(c));
        }
        Some(_) => send(KeyEvt::InlineReset),
        None => {}
    }
    false
}

/// 账号填充下拉窗按键（语义同 Windows `fill_handle`）：普通字符只观察不吞；
/// Esc/↑↓/回车在下拉窗可见时吞（回车 = 填充确认，防表单提前提交）；Tab 放行并关窗。
fn fill_handle(vk: u32, mods: u32, event: CGEventRef) -> bool {
    if FRONT_PID.load(Ordering::SeqCst) == 0 || !super::FILL_VISIBLE.load(Ordering::SeqCst) {
        return false;
    }
    if mods & (MOD_WIN | MOD_CONTROL | MOD_ALT) != 0 {
        send(KeyEvt::FillReset);
        return false;
    }
    match vk {
        0x1B => {
            send(KeyEvt::FillEsc);
            return true;
        }
        0x26 => {
            send(KeyEvt::FillNav(-1));
            return true;
        }
        0x28 => {
            send(KeyEvt::FillNav(1));
            return true;
        }
        0x09 => {
            send(KeyEvt::FillReset);
            return false;
        }
        0x0D => {
            send(KeyEvt::FillPick);
            return true;
        }
        0x08 => {
            send(KeyEvt::FillBackspace);
            return false;
        }
        0x25 | 0x27 | 0x24 | 0x23 | 0x21 | 0x22 | 0x2E | 0x20 => {
            send(KeyEvt::FillReset);
            return false;
        }
        _ => {}
    }
    if (0x70..=0x87).contains(&vk) {
        send(KeyEvt::FillReset);
        return false;
    }
    if let Some(c) = event_char(event).filter(|c| !c.is_control()) {
        send(KeyEvt::FillChar(c));
    }
    false
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn mark_swallowed(kc: u16) {
    if kc < 128 {
        SWALLOWED[(kc / 64) as usize].fetch_or(1u64 << (kc % 64), Ordering::SeqCst);
    }
}

fn take_swallowed(kc: u16) -> bool {
    if kc >= 128 {
        return false;
    }
    let bit = 1u64 << (kc % 64);
    SWALLOWED[(kc / 64) as usize].fetch_and(!bit, Ordering::SeqCst) & bit != 0
}

fn mods_of(flags: u64) -> u32 {
    let mut m = 0u32;
    if flags & F_CTRL != 0 {
        m |= MOD_CONTROL;
    }
    if flags & F_ALT != 0 {
        m |= MOD_ALT;
    }
    if flags & F_SHIFT != 0 {
        m |= MOD_SHIFT;
    }
    if flags & F_CMD != 0 {
        m |= MOD_WIN;
    }
    if flags & F_CAPS != 0 {
        m |= MOD_CAPS;
    }
    m
}

/// 系统此刻的修饰键物理态（`settings::MOD_*` 位，不含 CapsLock）。
pub fn phys_mask() -> u32 {
    // SAFETY: 纯查询，无副作用。
    mods_of(unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) }) & !MOD_CAPS
}

pub fn current_modifiers() -> u32 {
    phys_mask()
}

/// mac 不吞修饰键，不存在被吞的 Alt↑ / 卡死的系统键态，以下三项无事可做。
pub fn clear_alt_tap_state() {}
pub fn heal_stuck_modifiers() {}
pub fn release_hotkey_modifiers() {}

/// tap 刚刚（400ms 内）已经处理过一次全局热键：Carbon 再报同一下就丢掉。
pub fn tap_hotkey_recent() -> bool {
    now_ms().saturating_sub(LAST_HOTKEY_EMIT_MS.load(Ordering::SeqCst)) < 400
}

fn note_hotkey_emit() {
    LAST_HOTKEY_EMIT_MS.store(now_ms(), Ordering::SeqCst);
}

/// 弹一次系统「辅助功能」授权框（已授权时不弹）。
fn prompt_accessibility() -> bool {
    // SAFETY: CF 对象按 Create 规则创建、用完即释放；键/值是系统常量。
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let dict = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        if dict.is_null() {
            return AXIsProcessTrusted();
        }
        let ok = AXIsProcessTrustedWithOptions(dict);
        CFRelease(dict);
        ok
    }
}

/// 起钩子线程（自带 CFRunLoop）。线程起来即返回 true；授权缺失时线程内部重试。
pub fn install() -> bool {
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    finder_watch_start();
    let spawned = std::thread::Builder::new()
        .name("clipx-kbd-tap".into())
        .spawn(|| {
            let mut warned = false;
            loop {
                let mask = (1u64 << KEY_DOWN) | (1u64 << KEY_UP) | (1u64 << FLAGS_CHANGED);
                // SAFETY: 回调是 'static 的 extern "C" 函数，不使用 user_info。
                let tap = unsafe {
                    CGEventTapCreate(
                        SESSION_TAP,
                        HEAD_INSERT,
                        TAP_DEFAULT,
                        mask,
                        tap_callback,
                        std::ptr::null_mut(),
                    )
                };
                if tap.is_null() {
                    if !warned {
                        warned = true;
                        eprintln!(
                            "键盘钩子未就绪：需要在「系统设置 → 隐私与安全性 → 辅助功能」里允许 clipx（授权后自动生效）"
                        );
                        prompt_accessibility();
                        crate::sys_notify::show(
                            "clipx 需要辅助功能权限",
                            "在「系统设置 → 隐私与安全性 → 辅助功能」里允许 clipx，弹窗内按键与自动粘贴才能用",
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    continue;
                }
                // SAFETY: tap 非空；runloop source 加到本线程 runloop 后由 runloop 持有。
                unsafe {
                    let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                    if src.is_null() {
                        eprintln!("键盘钩子：创建 runloop source 失败，弹窗键盘输入不可用");
                        return;
                    }
                    CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                    CFRelease(src);
                    TAP.store(tap, Ordering::SeqCst);
                    CGEventTapEnable(tap, true);
                    ACTIVE.store(true, Ordering::SeqCst);
                    eprintln!("键盘钩子已就绪（CGEventTap）");
                    CFRunLoopRun();
                }
                ACTIVE.store(false, Ordering::SeqCst);
                return;
            }
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            eprintln!("键盘钩子线程启动失败: {e}");
            STARTED.store(false, Ordering::SeqCst);
            false
        }
    }
}

pub fn uninstall() {
    let tap = TAP.load(Ordering::SeqCst);
    if !tap.is_null() {
        // SAFETY: tap 由本模块创建且从不释放（进程级常驻）。
        unsafe { CGEventTapEnable(tap, false) };
    }
    ACTIVE.store(false, Ordering::SeqCst);
}

unsafe extern "C" fn tap_callback(
    _proxy: *mut c_void,
    etype: u32,
    event: CGEventRef,
    _user: *mut c_void,
) -> CGEventRef {
    // 回调超时（系统默认约 1s 无响应）或用户输入会被系统摘掉：立即重新启用。
    if etype == TAP_DISABLED_BY_TIMEOUT || etype == TAP_DISABLED_BY_USER_INPUT {
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            CGEventTapEnable(tap, true);
        }
        return event;
    }
    if event.is_null() {
        return event;
    }
    // 自家注入（模拟 Cmd+V / 逐字输入）：一律放行。
    if CGEventGetIntegerValueField(event, FIELD_USER_DATA) == super::MAC_INJECT_MAGIC {
        return event;
    }
    let kc = CGEventGetIntegerValueField(event, FIELD_KEYCODE) as u16;
    let flags = CGEventGetFlags(event);
    let swallow = match etype {
        KEY_DOWN => on_key_down(kc, flags, event),
        KEY_UP => on_key_up(kc),
        FLAGS_CHANGED => {
            on_flags_changed(kc, flags);
            false
        }
        _ => false,
    };
    if swallow {
        std::ptr::null_mut()
    } else {
        event
    }
}

fn on_key_down(kc: u16, flags: u64, event: CGEventRef) -> bool {
    if super::VAULT_DIALOG_OPEN.load(Ordering::SeqCst) {
        // 密码库登录/解锁窗持有焦点：成对放行，交给 GPUI/输入法。
        return false;
    }
    let mods = mods_of(flags);
    let Some(vk) = super::mac_keycode_to_vk(kc) else {
        return false;
    };
    let hidden_plain = !super::is_visible() && super::recording_slot() < 0;
    // 输入会话观察者：先于其它通道记一笔文本活动（不吞键，与 inline 开关无关）。
    // 对应 Windows `text_activity_handle`；只在前台是别家应用、无 Cmd/Ctrl/Option 时算。
    if hidden_plain
        && FRONT_PID.load(Ordering::SeqCst) != 0
        && mods & (MOD_WIN | MOD_CONTROL | MOD_ALT) == 0
        && matches!(
            vk,
            0x08 | 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF
        )
    {
        send(KeyEvt::TextActivity);
    }
    let swallow = if hidden_plain
        && super::VAULT_ENABLED.load(Ordering::SeqCst)
        && fill_handle(vk, mods & !(MOD_CAPS | MOD_SHIFT), event)
    {
        true
    } else if hidden_plain
        && super::QF_ENABLED.load(Ordering::SeqCst)
        && qf_handle(vk, mods & !MOD_CAPS, event)
    {
        true
    } else if hidden_plain
        && super::INLINE_ENABLED.load(Ordering::SeqCst)
        && !super::QF_ACTIVE.load(Ordering::SeqCst)
        && inline_handle(vk, mods & !(MOD_CAPS | MOD_SHIFT), event)
    {
        true
    } else if super::is_visible() {
        visible_key(vk, mods, event)
    } else if super::recording_slot() >= 0 {
        // 设置窗口热键录制：吞并上报原始码 + 修饰快照（Cmd 记为 Win 位 → 注册成 Command）。
        send(KeyEvt::RecordVk(vk, mods & !MOD_CAPS));
        true
    } else {
        hidden_key(vk, mods)
    };
    if swallow {
        mark_swallowed(kc);
    }
    swallow
}

fn on_key_up(kc: u16) -> bool {
    let swallowed = take_swallowed(kc);
    if kc == KC_V
        && PASTE_ARMED.swap(false, Ordering::SeqCst)
        && !super::is_visible()
        && super::BATCH_WATCH.load(Ordering::SeqCst)
    {
        send(KeyEvt::BatchAdvance);
    }
    swallowed
}

fn on_flags_changed(kc: u16, flags: u64) {
    let (vk, bit) = match kc {
        0x38 | 0x3C => (0xA0u32, F_SHIFT),
        0x3B | 0x3E => (0xA2, F_CTRL),
        0x3A | 0x3D => (0xA4, F_ALT),
        0x37 | 0x36 => (0x5B, F_CMD),
        _ => return,
    };
    let down = flags & bit != 0;
    super::note_modifier(vk, down, false);
    if down {
        return;
    }
    let mods = mods_of(flags) & !MOD_CAPS;
    let clip_mod = super::CLIP_MOD.load(Ordering::SeqCst);
    // 呼出修饰键松开 → 「自上次热键后松过」（轮选判定的历史位，见 Windows 同名分支）。
    if super::clip_combo_broken(clip_mod, mods) || clip_mod & super::mod_bit_for_vk(vk) != 0 {
        super::CYCLE_MOD_RELEASED.store(true, Ordering::SeqCst);
    }
    // 连打轮选的修饰键松手 → 粘贴当前选中。
    if super::is_visible()
        && crate::gesture::release_should_paste(true, super::CYCLE_ARMED.load(Ordering::SeqCst))
        && super::cycle_release_should_fire(
            super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
            mods,
            vk,
        )
    {
        super::CYCLE_ARMED.store(false, Ordering::SeqCst);
        send(KeyEvt::CycleRelease);
    }
}

/// 隐藏态：只做两件事 —— 记下呼出键按下（轮选历史位），以及批量模式的 Cmd+V 推进。
/// 全局热键本身交给 Carbon（`global-hotkey`），这里一律放行。
fn hidden_key(vk: u32, mods: u32) -> bool {
    let mods = mods & !MOD_CAPS;
    let clip = Hotkey::new(
        super::CLIP_MOD.load(Ordering::SeqCst),
        super::CLIP_VK.load(Ordering::SeqCst),
    );
    if clip.matches(mods, vk) {
        super::CYCLE_MOD_RELEASED.store(false, Ordering::SeqCst);
        return false;
    }
    if vk == 0x56 && super::BATCH_WATCH.load(Ordering::SeqCst) {
        let cmdish = mods & (MOD_WIN | MOD_CONTROL) != 0 && mods & MOD_ALT == 0;
        if cmdish && mods & MOD_SHIFT != 0 {
            send(KeyEvt::PasteQueueAll);
            return true;
        }
        if cmdish {
            PASTE_ARMED.store(true, Ordering::SeqCst);
        }
    }
    false
}

fn route_with(mods: u32, vk: u32) -> crate::keymap::Decision {
    let ld = |a: &std::sync::atomic::AtomicU32| a.load(Ordering::SeqCst);
    let keys = crate::keymap::Keys {
        clip: Hotkey::new(ld(&super::CLIP_MOD), ld(&super::CLIP_VK)),
        file_jump: Hotkey::new(ld(&super::FJ_MOD), ld(&super::FJ_VK)),
        batch: Hotkey::new(ld(&super::BATCH_MOD), ld(&super::BATCH_VK)),
        vault: Hotkey::new(ld(&super::VAULT_MOD), ld(&super::VAULT_VK)),
        page_up: Hotkey::new(ld(&super::PAGE_UP_MOD), ld(&super::PAGE_UP_VK)),
        page_down: Hotkey::new(ld(&super::PAGE_DN_MOD), ld(&super::PAGE_DN_VK)),
    };
    let shift = mods & MOD_SHIFT != 0;
    let others = |m: u32| mods & m != 0;
    let flags = crate::keymap::Flags {
        vault_enabled: super::VAULT_ENABLED.load(Ordering::SeqCst),
        alt_only: others(MOD_ALT) && !others(MOD_CONTROL | MOD_SHIFT | MOD_WIN),
        ctrl_only: others(MOD_CONTROL) && !others(MOD_ALT | MOD_WIN),
        shift,
        shift_only: shift && !others(MOD_CONTROL | MOD_ALT | MOD_WIN),
        panel_down: panel_down(mods),
        input_active: !super::FJ_PICKER.load(Ordering::SeqCst) && super::edit_mode() == 0,
        // R2 延伸：呼出功能键（Cmd+` 的 Cmd、Win+V 等）还按着 → 方向键导航。
        summon_mod_held: super::cycle_nav_mod_held(),
    };
    crate::keymap::route(&keys, mods, vk, &flags)
}

fn panel_down(mods: u32) -> bool {
    let vk = crate::policy::panel_vk();
    if vk == 0x14 {
        // CapsLock 在 mac 上只有锁定态，没有「按着」语义。
        return false;
    }
    let bit = match super::mod_bit_for_vk(vk) {
        0 => MOD_CONTROL,
        b => b,
    };
    mods & bit != 0
}

/// 呼出热键在可见态再按：修饰键没松过 = 轮选下一条，否则 = 隐藏（与 Windows 同一判定）。
fn summon_evt() -> KeyEvt {
    let clip_mod = super::CLIP_MOD.load(Ordering::SeqCst);
    let cycle = crate::gesture::hotkey_press(
        clip_mod != 0,
        super::CYCLE_MOD_RELEASED.load(Ordering::SeqCst),
    ) == crate::gesture::Press::Cycle;
    super::CYCLE_MOD_RELEASED.store(false, Ordering::SeqCst);
    if cycle {
        super::CYCLE_ARMED.store(true, Ordering::SeqCst);
        super::CYCLE_COMBO_MOD.store(clip_mod, Ordering::SeqCst);
        return KeyEvt::CycleNext;
    }
    KeyEvt::Toggle
}

fn is_hotkey_evt(evt: &KeyEvt) -> bool {
    matches!(
        evt,
        KeyEvt::FileJumpHotkey | KeyEvt::BatchHotkey | KeyEvt::VaultHotkey
    )
}

/// 条目/短语编辑浮层：只拦 Esc 与提交键，其余放行给 TextInput / 输入法。
fn edit_key(mode: u8, vk: u32, mods: u32) -> bool {
    if vk == 0x1B {
        send(KeyEvt::Esc);
        return true;
    }
    if vk == 0x0D {
        if mode == 2 {
            send(KeyEvt::Enter);
            return true;
        }
        if mode == 1 && mods & (MOD_CONTROL | MOD_WIN) != 0 {
            send(KeyEvt::CtrlEnter);
            return true;
        }
    }
    false
}

fn nav_evt(vk: u32) -> Option<KeyEvt> {
    Some(match vk {
        0x08 => KeyEvt::Backspace,
        0x0D => KeyEvt::Enter,
        0x1B => KeyEvt::Esc,
        0x2E => KeyEvt::Delete,
        0x24 => KeyEvt::Home,
        0x23 => KeyEvt::End,
        0x21 => KeyEvt::PgUp,
        0x22 => KeyEvt::PgDn,
        0x26 => KeyEvt::Up,
        0x28 => KeyEvt::Down,
        0x25 => KeyEvt::Left,
        0x27 => KeyEvt::Right,
        0x09 => KeyEvt::Tab,
        0x20 => KeyEvt::Space,
        _ => return None,
    })
}

fn event_char(event: CGEventRef) -> Option<char> {
    let mut buf = [0u16; 8];
    let mut len = 0usize;
    // SAFETY: buf 长度与 max_len 一致；event 在回调期间有效。
    unsafe { CGEventKeyboardGetUnicodeString(event, buf.len(), &mut len, buf.as_mut_ptr()) };
    let s = String::from_utf16(&buf[..len.min(buf.len())]).ok()?;
    s.chars().next().filter(|c| !c.is_control())
}

/// 可见态按键：返回是否吞掉。
fn visible_key(vk: u32, mods: u32, event: CGEventRef) -> bool {
    let edit = super::edit_mode();
    if edit != 0 {
        return edit_key(edit, vk, mods);
    }
    let mods = mods & !MOD_CAPS;
    let mut decision = route_with(mods, vk);
    if matches!(decision, crate::keymap::Decision::Fallback)
        && mods & MOD_WIN != 0
        && mods & MOD_CONTROL == 0
    {
        decision = route_with((mods & !MOD_WIN) | MOD_CONTROL, vk);
    }
    match decision {
        crate::keymap::Decision::Summon => {
            note_hotkey_emit();
            send(summon_evt());
            true
        }
        crate::keymap::Decision::Emit(evt) => {
            if is_hotkey_evt(&evt) {
                note_hotkey_emit();
            }
            // 按住功能键 + 方向键（R2 延伸）：导航即「本轮轮选过」，松开功能键粘贴。
            if matches!(evt, KeyEvt::CycleStep(_) | KeyEvt::CyclePage(_)) {
                super::note_cycle_nav_armed();
            }
            send(evt);
            true
        }
        crate::keymap::Decision::EmitPass(evt) => {
            let swallow = matches!(evt, KeyEvt::CtrlC) && super::preview_text_selection().is_some();
            send(evt);
            // 预览文档正文有文字选区时吞掉这次 Cmd+C（对应 Windows `rung_keymap_emit`）：
            // 预览窗不抢焦点，放行的话前台应用会把剪贴板又改回去；逻辑层负责复制预览选区。
            swallow
        }
        crate::keymap::Decision::Fallback => {
            // 没有绑定的 Control / Cmd 组合归系统与前台（输入法切换、Cmd+Tab、截图……）。
            if mods & (MOD_CONTROL | MOD_WIN) != 0 {
                return false;
            }
            // Option 组合会打出特殊字符：既不进搜索框，也不能漏给前台。
            if mods & MOD_ALT != 0 {
                return true;
            }
            if let Some(evt) = nav_evt(vk) {
                send(evt);
                return true;
            }
            let shifted = mods & MOD_SHIFT != 0;
            match vk {
                0x30..=0x39 if !shifted => send(KeyEvt::Digit((vk - 0x30) as u8)),
                0x60..=0x69 => send(KeyEvt::Digit((vk - 0x60) as u8)),
                _ => {
                    if let Some(c) = event_char(event) {
                        send(KeyEvt::Char(c));
                    }
                }
            }
            true
        }
    }
}
