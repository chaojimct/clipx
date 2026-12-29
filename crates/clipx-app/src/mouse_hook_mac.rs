//! macOS「弹窗可见时点击外部关闭」：listen-only CGEventTap 监听鼠标按下。
//!
//! 对应 Windows 的 WH_MOUSE_LL（见 `mouse_hook.rs`）。弹窗不激活，点自身不改变前台，
//! 所以外部点击只能靠全局鼠标监听捕捉。
//!
//! 判定「点在内部」：用 `CGWindowListCopyWindowInfo` 枚举**本进程当前在屏**的窗口，
//! 落点在任一窗口矩形内即内部（主弹窗/预览/提示条/菜单栏图标都算）。
//! 只看在屏窗口 —— GPUI 的预览/FileJump 等窗常驻只是 `orderOut`，不在在屏列表里，
//! 不会像 Windows 上 `GetWindowRect` 那样把「已隐藏窗的旧矩形」误判成内部。
//!
//! listen-only 不改事件、不吞点击；回调里只做一次窗口枚举 + 一次 channel 发送。

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicPtr, Ordering};

type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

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
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CGRect) -> bool;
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
    fn CFRelease(cf: *const c_void);
    fn CFArrayGetCount(arr: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(arr: *const c_void, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(num: *const c_void, kind: isize, out: *mut c_void) -> bool;
    static kCFRunLoopCommonModes: *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowBounds: *const c_void;
    static kCGWindowAlpha: *const c_void;
    static kCGWindowNumber: *const c_void;
}

// CGEventTapLocation / Placement / Options
const SESSION_TAP: u32 = 1;
const HEAD_INSERT: u32 = 0;
const TAP_LISTEN_ONLY: u32 = 1;
// CGEventType
const LEFT_MOUSE_DOWN: u32 = 1;
const LEFT_MOUSE_UP: u32 = 2;
const RIGHT_MOUSE_DOWN: u32 = 3;
// CGEventField：kCGMouseEventClickState（连击计数，双击选词时 ≥ 2）
const MOUSE_EVENT_CLICK_STATE: u32 = 1;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
// CGWindowListOption：只要在屏窗口 + 排除桌面元素
const LIST_ON_SCREEN_ONLY: u32 = 1;
const LIST_EXCLUDE_DESKTOP: u32 = 1 << 4;
// CFNumberType
const CF_NUMBER_SINT32: isize = 3;
const CF_NUMBER_FLOAT64: isize = 6;

static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 左键按下记账（选区手势起点）：前台应用 pid（0 = 无效/自家）+ 落点（CG，pt 取整）。
static DOWN_FG: AtomicIsize = AtomicIsize::new(0);
static DOWN_X: AtomicI32 = AtomicI32::new(0);
static DOWN_Y: AtomicI32 = AtomicI32::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

/// 点 `(x, y)`（CGEvent 全局坐标，原点在主屏左上）是否落在本进程任一在屏窗口内。
fn point_in_own_window(x: f64, y: f64) -> bool {
    let me = std::process::id() as i32;
    // SAFETY: CGWindowListCopyWindowInfo 按 Create 规则返回数组，用完 CFRelease；
    // 数组元素/字典值是借用，不单独释放；所有 key 为系统常量。
    unsafe {
        let list = CGWindowListCopyWindowInfo(LIST_ON_SCREEN_ONLY | LIST_EXCLUDE_DESKTOP, 0);
        if list.is_null() {
            // 取不到窗口表：保守视为内部，宁可不关也别误关正在用的弹窗。
            return true;
        }
        let mut inside = false;
        let n = CFArrayGetCount(list);
        for i in 0..n {
            let dict = CFArrayGetValueAtIndex(list, i);
            if dict.is_null() {
                continue;
            }
            let pid_ref = CFDictionaryGetValue(dict, kCGWindowOwnerPID);
            let mut pid: i32 = 0;
            if pid_ref.is_null()
                || !CFNumberGetValue(pid_ref, CF_NUMBER_SINT32, &mut pid as *mut i32 as *mut c_void)
                || pid != me
            {
                continue;
            }
            // 全透明窗（alpha≈0）不算：它们不可见，也点不到。
            let alpha_ref = CFDictionaryGetValue(dict, kCGWindowAlpha);
            let mut alpha: f64 = 1.0;
            if !alpha_ref.is_null() {
                let _ = CFNumberGetValue(
                    alpha_ref,
                    CF_NUMBER_FLOAT64,
                    &mut alpha as *mut f64 as *mut c_void,
                );
            }
            if alpha < 0.01 {
                continue;
            }
            let bounds_ref = CFDictionaryGetValue(dict, kCGWindowBounds);
            if bounds_ref.is_null() {
                continue;
            }
            let mut r = CGRect::default();
            if !CGRectMakeWithDictionaryRepresentation(bounds_ref, &mut r) {
                continue;
            }
            if std::env::var_os("CLIPX_DEBUG").is_some() {
                eprintln!(
                    "鼠标监听: 自家窗 ({:.0},{:.0}) {:.0}x{:.0}",
                    r.origin.x, r.origin.y, r.size.width, r.size.height
                );
            }
            if x >= r.origin.x
                && x <= r.origin.x + r.size.width
                && y >= r.origin.y
                && y <= r.origin.y + r.size.height
            {
                // 悬浮球承载窗大部分是透明穿透区：只有球体和右键菜单算内部。
                let ball_no = crate::mac_win::BALL_WINDOW_NO.load(Ordering::SeqCst);
                if ball_no > 0 {
                    let no_ref = CFDictionaryGetValue(dict, kCGWindowNumber);
                    let mut no: i32 = 0;
                    if !no_ref.is_null()
                        && CFNumberGetValue(no_ref, CF_NUMBER_SINT32, &mut no as *mut i32 as *mut c_void)
                        && no == ball_no
                    {
                        let lx = ((x - r.origin.x) / r.size.width.max(1.0)) as f32
                            * crate::float_ball::BALLOON_W;
                        let ly = ((y - r.origin.y) / r.size.height.max(1.0)) as f32
                            * crate::float_ball::BALLOON_H;
                        if !crate::gpui_float::ball_hit_logical(lx, ly) {
                            continue;
                        }
                    }
                }
                inside = true;
                break;
            }
        }
        CFRelease(list);
        inside
    }
}

/// 左键按下：记选区手势起点（前台应用 + 落点）；点在自家窗口上不记。
/// 与 Windows `WM_LBUTTONDOWN` 记账同义，供「队列 HUD 跟选区」用。
unsafe fn note_left_down(event: CGEventRef) {
    let pt = CGEventGetLocation(event);
    let fg = crate::mac_win::frontmost_pid();
    if fg == 0 || point_in_own_window(pt.x, pt.y) {
        DOWN_FG.store(0, Ordering::Relaxed);
        return;
    }
    DOWN_FG.store(fg, Ordering::Relaxed);
    DOWN_X.store(pt.x.round() as i32, Ordering::Relaxed);
    DOWN_Y.store(pt.y.round() as i32, Ordering::Relaxed);
}

/// 左键抬起：落点记入 `LAST_CLICK`；拖选（位移 ≥ 阈值）或双击选词再记选区手势候选。
/// 逻辑层还要等剪贴板文本变更（Cmd+C）才认，这里只是候选。
unsafe fn note_left_up(event: CGEventRef) {
    let pt = CGEventGetLocation(event);
    let fg = crate::mac_win::frontmost_pid();
    let down_fg = DOWN_FG.swap(0, Ordering::Relaxed);
    if fg == 0 || point_in_own_window(pt.x, pt.y) {
        return;
    }
    let (x, y) = (pt.x.round() as i32, pt.y.round() as i32);
    let dbl = CGEventGetIntegerValueField(event, MOUSE_EVENT_CLICK_STATE) >= 2;
    let dx = x - DOWN_X.load(Ordering::Relaxed);
    let dy = y - DOWN_Y.load(Ordering::Relaxed);
    let selection = down_fg == fg && (crate::mouse_hook::is_selection_drag(dx, dy) || dbl);
    crate::mouse_hook::record_mouse_up(fg, x, y, selection);
}

unsafe extern "C" fn tap_callback(
    _proxy: *mut c_void,
    etype: u32,
    event: CGEventRef,
    _user: *mut c_void,
) -> CGEventRef {
    if etype == TAP_DISABLED_BY_TIMEOUT || etype == TAP_DISABLED_BY_USER_INPUT {
        // 系统因回调超时/用户输入把 tap 关了：立即重新启用，免得点外部从此失效。
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            CGEventTapEnable(tap, true);
        }
        return event;
    }
    if etype == LEFT_MOUSE_DOWN && !event.is_null() {
        note_left_down(event);
    }
    if etype == LEFT_MOUSE_UP && !event.is_null() {
        note_left_up(event);
        return event;
    }
    if (etype == LEFT_MOUSE_DOWN || etype == RIGHT_MOUSE_DOWN) && !event.is_null() {
        let visible = crate::keyboard_hook::is_visible();
        let pt = CGEventGetLocation(event);
        if !visible {
            if std::env::var_os("CLIPX_DEBUG").is_some() {
                eprintln!("鼠标监听: 按下 ({:.0},{:.0}) 弹窗未显示，忽略", pt.x, pt.y);
            }
            return event;
        }
        let inside = point_in_own_window(pt.x, pt.y);
        if std::env::var_os("CLIPX_DEBUG").is_some() {
            eprintln!("鼠标监听: 按下 ({:.0},{:.0}) 弹窗可见 inside={inside}", pt.x, pt.y);
        }
        if !inside {
            crate::mouse_hook::send_hide();
        }
    }
    event
}

/// 起鼠标监听线程（自带 CFRunLoop）。授权未就绪时线程内部每 2s 重试
///（辅助功能授权提示由键盘钩子负责，这里不重复弹）。
pub fn install() -> bool {
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    let spawned = std::thread::Builder::new()
        .name("clipx-mouse-tap".into())
        .spawn(|| loop {
            let mask = (1u64 << LEFT_MOUSE_DOWN)
                | (1u64 << LEFT_MOUSE_UP)
                | (1u64 << RIGHT_MOUSE_DOWN);
            // SAFETY: 回调是 'static 的 extern "C" 函数，不使用 user_info。
            let tap = unsafe {
                CGEventTapCreate(
                    SESSION_TAP,
                    HEAD_INSERT,
                    TAP_LISTEN_ONLY,
                    mask,
                    tap_callback,
                    std::ptr::null_mut(),
                )
            };
            if tap.is_null() {
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
            // SAFETY: tap 非空；runloop source 加到本线程 runloop 后由 runloop 持有。
            unsafe {
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                if src.is_null() {
                    eprintln!("鼠标监听：创建 runloop source 失败，点击外部关闭弹窗不可用");
                    return;
                }
                CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                CFRelease(src);
                TAP.store(tap, Ordering::SeqCst);
                CGEventTapEnable(tap, true);
                eprintln!("鼠标监听已就绪（点击弹窗外部自动关闭）");
                CFRunLoopRun();
            }
            return;
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            eprintln!("鼠标监听线程启动失败: {e}");
            STARTED.store(false, Ordering::SeqCst);
            false
        }
    }
}
