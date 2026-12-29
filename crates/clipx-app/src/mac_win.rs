//! macOS 浮层窗口：用 AppKit NSWindow 做显隐/落位（对齐 Windows 的 HWND 路径）。
//!
//! GPUI 建窗后 `show: false` 处于 orderOut；呼出时必须自己 `orderFrontRegardless`
//! 并设浮动层级，否则热键到了也看不见窗。
//!
//! 另装菜单栏状态项（mac 无 Win 托盘）：菜单项对齐 Windows 托盘六项。

#![cfg(target_os = "macos")]

use std::sync::mpsc;
use std::sync::OnceLock;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSEvent,
    NSFloatingWindowLevel, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSRunningApplication,
    NSScreen, NSStatusBar, NSVariableStatusItemLength, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{ns_string, NSObject, NSObjectProtocol, NSPoint, NSSize, NSString};

use crate::logic::AppEvt;

static TOGGLE_TX: OnceLock<mpsc::Sender<AppEvt>> = OnceLock::new();

/// 从 GPUI `Window` 的 AppKit handle 取出 NSWindow*，存成 isize（与 Win HWND 同角色）。
pub fn ns_window_raw(window: &gpui_kit::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(appkit) => {
            let view = appkit.ns_view.as_ptr() as *mut AnyObject;
            if view.is_null() {
                return None;
            }
            // SAFETY: ns_view 由 GPUI 持有，主线程调用；window 消息返回关联的 NSWindow。
            let win: *mut AnyObject = unsafe { msg_send![view, window] };
            if win.is_null() {
                return None;
            }
            Some(win as isize)
        }
        _ => None,
    }
}

fn as_window(raw: isize) -> Option<&'static NSWindow> {
    if raw == 0 {
        return None;
    }
    // SAFETY: raw 来自本模块 ns_window_raw / 同源调用；窗口由 GPUI 保活。
    Some(unsafe { &*(raw as *const NSWindow) })
}

/// 呼出浮层：无边框 + 浮动层 + 置前（不抢 key，避免抢走前台输入法）。
pub fn show(raw: isize) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let _mtm = MainThreadMarker::new();
    win.setStyleMask(NSWindowStyleMask::Borderless);
    win.setLevel(NSFloatingWindowLevel);
    win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    win.setHasShadow(true);
    // 面板窗建窗时带了模糊底（`panel_background`）：每次显示都把它裁成卡片圆角；
    // 没有模糊层的窗（HUD / 钥匙图标）这里是空操作。
    round_blur_views(raw, 8.0);
    win.orderFrontRegardless();
}

/// 把 contentView 下的模糊层（NSVisualEffectView）裁成圆角，与卡片外缘对齐。
pub fn round_blur_views(raw: isize, radius: f64) {
    let Some(win) = as_window(raw) else {
        return;
    };
    // SAFETY: 主线程调用；contentView / subviews 由 AppKit 持有，只读遍历并改 layer 属性。
    unsafe {
        let content: *mut AnyObject = msg_send![win, contentView];
        if content.is_null() {
            return;
        }
        let subviews: *mut AnyObject = msg_send![content, subviews];
        if subviews.is_null() {
            return;
        }
        let count: usize = msg_send![subviews, count];
        for i in 0..count {
            let view: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            let is_blur: bool = msg_send![view, isKindOfClass: objc2::class!(NSVisualEffectView)];
            if !is_blur {
                continue;
            }
            let _: () = msg_send![view, setWantsLayer: true];
            let layer: *mut AnyObject = msg_send![view, layer];
            if layer.is_null() {
                continue;
            }
            let _: () = msg_send![layer, setCornerRadius: radius];
            let _: () = msg_send![layer, setMasksToBounds: true];
        }
    }
    win.invalidateShadow();
}

pub fn hide(raw: isize) {
    let Some(win) = as_window(raw) else {
        return;
    };
    detach_children(win);
    // SAFETY: 主线程；自己是子窗（预览）时先从父窗解绑，再隐藏。
    unsafe {
        let parent: *mut AnyObject = msg_send![win, parentWindow];
        if !parent.is_null() {
            let _: () = msg_send![parent, removeChildWindow: win];
        }
    }
    win.orderOut(None);
}

/// 拖动挂上的子窗（预览）在主窗隐藏时解绑，免得下次呼出被连带显隐/挪位。
fn detach_children(win: &NSWindow) {
    // SAFETY: 主线程；childWindows 返回快照数组，遍历时解绑不影响迭代。
    unsafe {
        let children: *mut AnyObject = msg_send![win, childWindows];
        if children.is_null() {
            return;
        }
        let count: usize = msg_send![children, count];
        for i in (0..count).rev() {
            let child: *mut AnyObject = msg_send![children, objectAtIndex: i];
            let _: () = msg_send![win, removeChildWindow: child];
        }
    }
}

/// 标题区按下：原生窗口拖动（`performWindowDragWithEvent`，由窗口服务器跟手移动）。
/// 可见的预览窗挂成子窗，系统拖主窗时连带平移，不会滞后一拍。
pub fn begin_native_drag(raw: isize, preview: isize) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(pwin) = as_window(preview) {
        if pwin.isVisible() {
            // SAFETY: 主线程；NSWindowOrderingMode::Above = 1。
            unsafe {
                let parent: *mut AnyObject = msg_send![pwin, parentWindow];
                if parent.is_null() {
                    let _: () = msg_send![win, addChildWindow: pwin, ordered: 1isize];
                }
            }
        }
    }
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: 主线程；currentEvent 是触发本次 mouseDown 的事件。
    unsafe {
        let event: *mut AnyObject = msg_send![&*app, currentEvent];
        if event.is_null() {
            return;
        }
        // GPUI 建窗时 setMovable:NO，原生拖动需要可移动；无边框窗没有标题栏，放开无副作用。
        let _: () = msg_send![win, setMovable: true];
        let _: () = msg_send![win, performWindowDragWithEvent: event];
    }
}

/// `x/y`：AppKit 屏幕坐标下窗口**顶边左角**（`setFrameTopLeftPoint`）。
pub fn place(raw: isize, logical_w: f32, logical_h: f32, x: i32, y: i32) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let pw = (logical_w as f64).max(1.0);
    let ph = (logical_h as f64).max(1.0);
    // 钳入锚点所在屏的可见区（副屏断开残留 / 靠边呼出时整窗不能掉到屏外）。
    let (x, y) = clamp_top_left(x as f64, y as f64, pw, ph);
    win.setFrameTopLeftPoint(NSPoint::new(x, y));
    let mut frame = win.frame();
    let top = frame.origin.y + frame.size.height;
    frame.size = NSSize::new(pw, ph);
    frame.origin.y = top - ph;
    win.setFrame_display(frame, true);
    win.setLevel(NSFloatingWindowLevel);
}

pub fn resize(raw: isize, logical_w: f32, logical_h: f32) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let pw = (logical_w as f64).max(1.0);
    let ph = (logical_h as f64).max(1.0);
    let mut frame = win.frame();
    let top = frame.origin.y + frame.size.height;
    frame.size = NSSize::new(pw, ph);
    frame.origin.y = top - ph;
    win.setFrame_display(frame, true);
}

/// 鼠标旁锚点（AppKit 坐标）；钳到主屏可见区。
pub fn mouse_anchor() -> (i32, i32, String) {
    let pt = NSEvent::mouseLocation();
    let mut x = (pt.x as i32) + 12;
    let mut y = (pt.y as i32) - 24;
    // 钳到**光标所在屏**（不是主屏）：多显示器下在副屏呼出，锚点必须留在副屏上。
    if let Some((l, b, w, h)) = visible_frame_at(pt.x, pt.y) {
        let max_x = (l + w - 360.0) as i32;
        let min_x = l as i32;
        let max_y = (b + h - 40.0) as i32;
        let min_y = (b + 240.0) as i32;
        x = x.clamp(min_x, max_x.max(min_x));
        y = y.clamp(min_y, max_y.max(min_y));
    }
    (x, y, "macos-mouse".into())
}

#[allow(dead_code)]
pub fn screen_center_anchor() -> (i32, i32, String) {
    let Some(mtm) = MainThreadMarker::new() else {
        return (100, 400, "macos-fallback".into());
    };
    let Some(screen) = NSScreen::mainScreen(mtm) else {
        return (100, 400, "macos-fallback".into());
    };
    let f = screen.frame();
    let x = (f.origin.x + f.size.width * 0.5 - 180.0) as i32;
    let y = (f.origin.y + f.size.height * 0.55) as i32;
    (x, y, "macos-screen".into())
}

/// 停靠计算：`dlg` 是 CG 坐标（左上原点、y 向下）的对话框矩形 `(l, t, r, b)`，
/// 与 `clipx_filejump::dock::dock_position` 同口径；结果换回 AppKit `(x, 顶边)`。
/// mac 的 pt 就是逻辑尺寸，不需要 DPI 换算。只能在主线程调（要查 `NSScreen`）。
pub fn dock_beside_cg(dlg: (i32, i32, i32, i32), logical_w: f32, logical_h: f32) -> Option<(i32, i32)> {
    let main_h = crate::mac_ax::main_screen_height();
    let (l, t, r, b) = dlg;
    let cx = (l + r) as f64 / 2.0;
    let cy_appkit = main_h - (t + b) as f64 / 2.0;
    let (vl, vb, vw, vh) = visible_frame_at(cx, cy_appkit)?;
    let vt_cg = main_h - (vb + vh);
    let work = (
        vl as i32,
        vt_cg as i32,
        (vl + vw) as i32,
        (vt_cg + vh) as i32,
    );
    let pw = logical_w.round().max(1.0) as i32;
    let ph = logical_h.round().max(1.0) as i32;
    let (x, y_cg) = clipx_filejump::dock::dock_position(dlg, pw, ph, work);
    Some((x, (main_h - y_cg as f64).round() as i32))
}

/// 光标旁卡片落点。锚点 `(ax, ay)` 为 CG 坐标的光标左缘/顶边，`caret_h` 为行高（pt）。
/// `above`：优先放光标上方（收起态提示卡，右移 16 让开光标）；否则优先下方（展开列表）。
/// 优先侧放不下就翻面；返回 AppKit `(x, 顶边)`。只能在主线程调。
pub fn caret_card(ax: i32, ay: i32, caret_h: f64, w: f32, h: f32, above: bool) -> (i32, i32) {
    let main_h = crate::mac_ax::main_screen_height();
    let caret_top = main_h - ay as f64;
    let caret_bot = caret_top - caret_h;
    let (w, h) = (w as f64, h as f64);
    let gap = 6.0;
    let dx = if above { 16.0 } else { 0.0 };
    let Some((l, b, vw, vh)) = visible_frame_at(ax as f64 + 1.0, caret_top - 1.0) else {
        return ((ax as f64 + dx) as i32, (caret_top + gap + h) as i32);
    };
    let fits_above = caret_top + gap + h <= b + vh;
    let fits_below = caret_bot - gap - h >= b;
    let go_above = if above { fits_above || !fits_below } else { !fits_below && fits_above };
    let top = if go_above { caret_top + gap + h } else { caret_bot - gap };
    let mut x = ax as f64 + dx;
    if x + w > l + vw {
        x = (ax as f64 - w - dx).max(l);
    }
    (x.round() as i32, top.round() as i32)
}

/// 按对话框重新停靠（跟随用，任意线程可调：真正挪窗排到主线程）。
pub fn redock_cg(raw: isize, dlg: (i32, i32, i32, i32)) {
    if raw == 0 {
        return;
    }
    run_on_main_async(Box::new(move || {
        let Some(win) = as_window(raw) else {
            return;
        };
        let f = win.frame();
        let (w, h) = (f.size.width as f32, f.size.height as f32);
        let Some((x, top)) = dock_beside_cg(dlg, w, h) else {
            return;
        };
        let cur_top = (f.origin.y + f.size.height).round() as i32;
        if x == f.origin.x.round() as i32 && top == cur_top {
            return;
        }
        place(raw, w, h, x, top);
    }));
}

/// 尺寸变化后把窗夹回所在屏（位置不变时 `place` 内部钳位不动它）。
pub fn clamp_on_screen(raw: isize) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let f = win.frame();
    let top = (f.origin.y + f.size.height).round() as i32;
    place(
        raw,
        f.size.width as f32,
        f.size.height as f32,
        f.origin.x.round() as i32,
        top,
    );
}

pub fn show_float(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    place(raw, w, h, x, y);
    show(raw);
}

/// 悬浮球承载窗：按给定顶边左角落位，**不**把整窗钳进屏内（钳屏只针对球体本身），
/// 并关掉系统阴影——透明承载窗开阴影会在透明区留下残影。
pub fn show_ball(raw: isize, x: i32, top: i32, w: f32, h: f32) {
    let Some(win) = as_window(raw) else {
        return;
    };
    win.setStyleMask(NSWindowStyleMask::Borderless);
    place_ball(raw, x, top, w, h);
    show(raw);
    win.setHasShadow(false);
    win.setAcceptsMouseMovedEvents(true);
    BALL_WINDOW_NO.store(win.windowNumber() as i32, std::sync::atomic::Ordering::SeqCst);
}

/// 悬浮球承载窗落位（不钳屏）。
fn place_ball(raw: isize, x: i32, top: i32, w: f32, h: f32) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let (pw, ph) = ((w as f64).max(1.0), (h as f64).max(1.0));
    win.setFrame_display(
        objc2_foundation::NSRect::new(NSPoint::new(x as f64, top as f64 - ph), NSSize::new(pw, ph)),
        true,
    );
}

/// 悬浮球承载窗的 CGWindowID（鼠标监听线程据此识别它，不直接碰 NSWindow）。
pub static BALL_WINDOW_NO: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// 整窗鼠标穿透开关（状态未变不重复设置）。
pub fn set_ignores_mouse(raw: isize, ignore: bool) {
    let Some(win) = as_window(raw) else {
        return;
    };
    if win.ignoresMouseEvents() != ignore {
        win.setIgnoresMouseEvents(ignore);
    }
}

/// 光标在窗口内的位置（左上原点、y 向下，pt）与窗口尺寸。
pub fn cursor_in_window(raw: isize) -> Option<(f64, f64, f64, f64)> {
    let win = as_window(raw)?;
    let f = win.frame();
    let p = NSEvent::mouseLocation();
    let lx = p.x - f.origin.x;
    let ly = (f.origin.y + f.size.height) - p.y;
    Some((lx, ly, f.size.width.max(1.0), f.size.height.max(1.0)))
}

/// 球体落点钳制：球心不在任何屏可见区内返回 None（调用方回默认落点），否则夹回可见区。
pub fn clamp_ball(x: i32, top: i32, d: f32) -> Option<(i32, i32)> {
    let d = d as f64;
    let (cx, cy) = (x as f64 + d / 2.0, top as f64 - d / 2.0);
    let Some((l, b, w, h)) = visible_frame_at(cx, cy) else {
        return Some((x, top));
    };
    if cx < l || cx >= l + w || cy < b || cy >= b + h {
        return None;
    }
    let nx = (x as f64).clamp(l, (l + w - d).max(l));
    let nt = (top as f64).clamp((b + d).min(b + h), b + h);
    Some((nx.round() as i32, nt.round() as i32))
}

pub fn is_visible(raw: isize) -> bool {
    as_window(raw).map(|w| w.isVisible()).unwrap_or(false)
}

/// 按窗口中心所在屏钳制目标顶边左角（悬浮球拖动时弹窗跟随用）。
pub fn clamp_follow(raw: isize, x: i32, top: i32) -> (i32, i32) {
    let Some(win) = as_window(raw) else {
        return (x, top);
    };
    let f = win.frame();
    let (w, h) = (f.size.width, f.size.height);
    let Some((l, b, vw, vh)) = visible_frame_at(x as f64 + w / 2.0, top as f64 - h / 2.0) else {
        return (x, top);
    };
    let nx = (x as f64).clamp(l, (l + vw - w).max(l));
    let nt = (top as f64).clamp((b + h).min(b + vh), b + vh);
    (nx.round() as i32, nt.round() as i32)
}

pub fn move_float(raw: isize, x: i32, y: i32, w: f32, h: f32) {
    place(raw, w, h, x, y);
}

/// 只改位置（跟随动画逐帧用）：`x` / `top` 为 AppKit 顶边左角；不换尺寸、不改层级，
/// 只按当前窗尺寸钳进所在屏可见区（与 `place` 终点一致，动画不会滑到屏外再跳回）。
pub fn set_top_left(raw: isize, x: i32, top: i32) {
    if let Some(win) = as_window(raw) {
        let f = win.frame();
        let (cx, ct) = clamp_top_left(x as f64, top as f64, f.size.width, f.size.height);
        win.setFrameTopLeftPoint(NSPoint::new(cx, ct));
    }
}

/// 含 `(x, y)`（AppKit 坐标）的屏幕可见区 `(左, 下, 宽, 高)`；点不在任何屏就回退主屏。
/// 只能在主线程调（`NSScreen` 要 `MainThreadMarker`），非主线程返回 None。
fn visible_frame_at(x: f64, y: f64) -> Option<(f64, f64, f64, f64)> {
    let mtm = MainThreadMarker::new()?;
    let pt = NSPoint::new(x, y);
    for screen in NSScreen::screens(mtm).iter() {
        let f = screen.frame();
        let inside = pt.x >= f.origin.x
            && pt.x <= f.origin.x + f.size.width
            && pt.y >= f.origin.y
            && pt.y <= f.origin.y + f.size.height;
        if inside {
            let v = screen.visibleFrame();
            return Some((v.origin.x, v.origin.y, v.size.width, v.size.height));
        }
    }
    let v = NSScreen::mainScreen(mtm)?.visibleFrame();
    Some((v.origin.x, v.origin.y, v.size.width, v.size.height))
}

/// 把「顶边左角 `(x, top)`、尺寸 `w×h`」的窗钳进它所在屏的可见区。
/// 所在屏按窗口左上角内侧一点判定；不在任何屏内回退主屏。非主线程原样返回。
fn clamp_top_left(x: f64, top: f64, w: f64, h: f64) -> (f64, f64) {
    let Some((l, b, vw, vh)) = visible_frame_at(x + 1.0, top - 1.0) else {
        return (x, top);
    };
    let cx = x.clamp(l, (l + vw - w).max(l));
    // top 的合法范围：窗底不低于屏底（top ≥ b + h），窗顶不高于屏顶（top ≤ b + vh）。
    let min_top = (b + h).min(b + vh);
    let ct = top.clamp(min_top, b + vh);
    (cx, ct)
}

// ===== 主线程异步派发（libdispatch） =====
//
// GPUI 在鼠标事件里持有 App 借用；此时同步 setFrame 会触发 windowDidMove 回调，
// 回调再去借用 App 就会 panic（Windows 的 SetWindowPos 同理）。所以拖动挪窗要排到
// 当前事件处理完之后，由主队列异步执行。

#[link(name = "System", kind = "dylib")]
extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_async_f(
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

fn run_on_main_async(f: Box<dyn FnOnce() + Send>) {
    extern "C" fn trampoline(ctx: *mut std::ffi::c_void) {
        // SAFETY: ctx 来自下面 Box::into_raw，且 trampoline 只会被调用一次。
        let f = unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce() + Send>) };
        (*f)();
    }
    let ctx = Box::into_raw(Box::new(f)) as *mut std::ffi::c_void;
    // SAFETY: 主队列常驻；ctx 所有权移交 trampoline。
    unsafe { dispatch_async_f(&_dispatch_main_q as *const _, ctx, trampoline) };
}

/// 屏幕光标（AppKit 坐标：原点在主屏左下，y 向上）。
pub fn cursor_pos() -> (i32, i32) {
    let p = NSEvent::mouseLocation();
    (p.x.round() as i32, p.y.round() as i32)
}

/// 窗口顶边左角（AppKit 坐标）。与 `cursor_pos` 同坐标系，拖动按差值平移即可。
/// 鼠标左键此刻是否按着（全局状态，不依赖事件投递）。
pub fn left_button_down() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

/// 悬浮球默认落点：主屏可见区右侧、纵向 60% 处；返回 AppKit 顶边左角。只能在主线程调。
pub fn default_ball_pos(size: f32) -> (i32, i32) {
    let Some(mtm) = MainThreadMarker::new() else {
        return (0, 0);
    };
    let Some(screen) = NSScreen::mainScreen(mtm) else {
        return (0, 0);
    };
    let v = screen.visibleFrame();
    let s = size as f64;
    // 多屏时跟随光标所在屏（与 Windows 默认落点同口径）。
    let p = NSEvent::mouseLocation();
    let (l, b, w, h) = visible_frame_at(p.x, p.y)
        .unwrap_or((v.origin.x, v.origin.y, v.size.width, v.size.height));
    let x = l + w - s - 24.0;
    let top = b + h * 0.4 + s;
    (x.round() as i32, top.round() as i32)
}

pub fn window_origin(raw: isize) -> (i32, i32) {
    let Some(win) = as_window(raw) else {
        return (0, 0);
    };
    let f = win.frame();
    (f.origin.x.round() as i32, (f.origin.y + f.size.height).round() as i32)
}

struct DragReq {
    raw: isize,
    x: i32,
    top: i32,
    preview: isize,
    preview_w: f32,
}

static DRAG_REQ: std::sync::Mutex<Option<DragReq>> = std::sync::Mutex::new(None);
static DRAG_SCHEDULED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 拖动挪窗（`x/top` 为 AppKit 顶边左角）。排到当前事件之后执行，同一时刻只保留最新位置；
/// `preview != 0` 时连同右侧预览窗一起贴到新位置旁（同一次主线程回调里算，不滞后一拍）。
pub fn queue_move(raw: isize, x: i32, top: i32, preview: isize, preview_w: f32) {
    if let Ok(mut g) = DRAG_REQ.lock() {
        *g = Some(DragReq {
            raw,
            x,
            top,
            preview,
            preview_w,
        });
    }
    if DRAG_SCHEDULED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    run_on_main_async(Box::new(|| {
        DRAG_SCHEDULED.store(false, std::sync::atomic::Ordering::SeqCst);
        let req = DRAG_REQ.lock().ok().and_then(|mut g| g.take());
        let Some(r) = req else {
            return;
        };
        if let Some(win) = as_window(r.raw) {
            win.setFrameTopLeftPoint(NSPoint::new(r.x as f64, r.top as f64));
        }
        if r.preview != 0 {
            place_beside(r.raw, r.preview, r.preview_w);
        }
    }));
}

/// 取消还没执行的拖动（弹窗隐藏时调，免得隐藏后又被挪一下）。
pub fn cancel_queued_move() {
    if let Ok(mut g) = DRAG_REQ.lock() {
        *g = None;
    }
}

const PREVIEW_GAP: f64 = 10.0;

/// 主窗所在屏可见区 + 主窗 frame：`(屏 l,b,w,h, 窗 x,y,w,h)`。
fn main_and_screen(main: isize) -> Option<((f64, f64, f64, f64), (f64, f64, f64, f64))> {
    let win = as_window(main)?;
    let f = win.frame();
    let screen = visible_frame_at(f.origin.x + f.size.width / 2.0, f.origin.y + f.size.height / 2.0)?;
    Some((screen, (f.origin.x, f.origin.y, f.size.width, f.size.height)))
}

/// 主窗两侧可用宽度的较大者（pt），预览放不下时据此收窄。
pub fn preview_width_cap(main: isize) -> Option<f32> {
    let ((l, _, sw, _), (x, _, w, _)) = main_and_screen(main)?;
    let right = (l + sw) - (x + w + PREVIEW_GAP);
    let left = (x - PREVIEW_GAP) - l;
    Some(right.max(left).max(0.0) as f32)
}

/// 预览窗贴主窗右侧（顶边对齐、同高）；右侧放不下翻到左侧，再钳进屏内。
pub fn place_beside(main: isize, preview: isize, logical_w: f32) {
    let Some(pwin) = as_window(preview) else {
        return;
    };
    let Some(((l, b, sw, sh), (mx, my, mw, mh))) = main_and_screen(main) else {
        return;
    };
    let pw = (logical_w as f64).max(1.0);
    let ph = mh.max(1.0);
    let mut x = mx + mw + PREVIEW_GAP;
    if x + pw > l + sw {
        x = mx - PREVIEW_GAP - pw;
    }
    x = x.max(l);
    // 顶边与主窗对齐；整窗钳进屏内。
    let top = (my + mh).clamp(b + ph.min(sh), b + sh);
    pwin.setFrame_display(
        objc2_foundation::NSRect::new(NSPoint::new(x, top - ph), NSSize::new(pw, ph)),
        true,
    );
    pwin.setLevel(NSFloatingWindowLevel);
}

/// 文档窗（设置窗 / 密码库登录窗）：所在屏居中显示，并**激活本应用成 key window**。
///
/// 与不抢焦点的剪贴板弹窗相反：文档窗要接收键盘输入（输入主密码、改设置），
/// 所以这里 `makeKeyAndOrderFront` + 激活应用。Accessory 应用不激活就收不到键盘。
/// 样式沿用 GPUI 建窗时的设置（不动 styleMask，免得把标题栏/圆角改坏）。
pub fn show_document(raw: isize, logical_w: f32, logical_h: f32, anchor: Option<(i32, i32)>) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let (ax, ay) = match anchor {
        Some((x, y)) => (x as f64, y as f64),
        None => {
            let p = NSEvent::mouseLocation();
            (p.x, p.y)
        }
    };
    if let Some((l, b, w, h)) = visible_frame_at(ax, ay) {
        let pw = (logical_w as f64).min(w).max(1.0);
        let ph = (logical_h as f64).min(h).max(1.0);
        let x = l + ((w - pw) / 2.0).max(0.0);
        let top = b + h - ((h - ph) / 2.0).max(0.0);
        win.setFrame_display(
            objc2_foundation::NSRect::new(NSPoint::new(x, top - ph), NSSize::new(pw, ph)),
            true,
        );
    }
    win.setLevel(NSFloatingWindowLevel);
    // 跟随当前桌面空间：用户在哪个 Space 呼出就在哪个 Space 出现。
    win.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
    win.setHasShadow(true);
    round_blur_views(raw, 8.0);
    #[allow(deprecated)]
    let _ = NSRunningApplication::currentApplication()
        .activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
    win.makeKeyAndOrderFront(None);
    if std::env::var_os("CLIPX_DEBUG").is_some() {
        let f = win.frame();
        eprintln!(
            "文档窗落位: visible={} key={} frame=({:.0},{:.0}) {:.0}x{:.0}",
            win.isVisible(),
            win.isKeyWindow(),
            f.origin.x,
            f.origin.y,
            f.size.width,
            f.size.height
        );
    }
}

/// 提示条：光标所在屏的右下角（留 16pt 边距），不激活、不抢键盘。
pub fn place_toast(raw: isize, logical_w: f32, logical_h: f32) {
    let Some(win) = as_window(raw) else {
        return;
    };
    let p = NSEvent::mouseLocation();
    let Some((l, b, w, _h)) = visible_frame_at(p.x, p.y) else {
        return;
    };
    const MARGIN: f64 = 16.0;
    let x = (l + w - logical_w as f64 - MARGIN).max(l);
    let top = b + logical_h as f64 + MARGIN;
    place(raw, logical_w, logical_h, x as i32, top as i32);
    show(raw);
    if std::env::var_os("CLIPX_DEBUG").is_some() {
        let f = win.frame();
        eprintln!(
            "提示条落位: visible={} frame=({:.0},{:.0}) {:.0}x{:.0}",
            win.isVisible(),
            f.origin.x,
            f.origin.y,
            f.size.width,
            f.size.height
        );
    }
}

// ===== 前台应用（粘贴目标）：mac 上用 pid 充当 Windows 的「前台 HWND」 =====

/// 前台应用身份：可执行文件名（小写）+ bundle id（小写）。
pub struct FrontApp {
    pub exe: String,
    pub bundle_id: String,
}

/// 前台应用身份；前台是自己或取不到时为 None。
/// 对应 Windows 的「前台进程基名」：排除名单、密码管理器门、来源应用都靠它。
/// `NSWorkspace` / `NSRunningApplication` 线程安全，处理线程可直接调。
pub fn frontmost_app() -> Option<FrontApp> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let pid = app.processIdentifier();
    if pid <= 0 || pid as u32 == std::process::id() {
        return None;
    }
    Some(app_identity(&app))
}

fn app_identity(app: &NSRunningApplication) -> FrontApp {
    let exe_from_url = app
        .executableURL()
        .and_then(|u| u.path())
        .map(|p| p.to_string())
        .and_then(|p| p.rsplit('/').next().map(str::to_string))
        .unwrap_or_default();
    let exe = if exe_from_url.is_empty() {
        app.localizedName().map(|n| n.to_string()).unwrap_or_default()
    } else {
        exe_from_url
    };
    FrontApp {
        exe: exe.to_lowercase(),
        bundle_id: app
            .bundleIdentifier()
            .map(|b| b.to_string())
            .unwrap_or_default()
            .to_lowercase(),
    }
}

/// 正在运行的「常规」应用可执行名（小写去重排序），供排除应用添加器用。
pub fn running_app_names() -> Vec<String> {
    let mut names: Vec<String> = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter(|a| a.processIdentifier() as u32 != std::process::id())
        .map(|a| app_identity(&a).exe)
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// 当前前台应用 pid；前台是自己（用户点过弹窗）时返回 0，调用方保留上一次目标。
/// `NSWorkspace` / `NSRunningApplication` 线程安全，逻辑线程可直接调。
/// 前台是不是终端（行内补全「终端里不启用」用）。按 bundle id 判，名单与 Windows 的
/// 终端进程表同义：真终端模拟器，不含编辑器（见 CLAUDE.md「终端判定」）。
pub fn frontmost_is_terminal() -> bool {
    const TERMINALS: &[&str] = &[
        "com.apple.terminal",
        "com.googlecode.iterm2",
        "dev.warp.warp-stable",
        "net.kovidgoyal.kitty",
        "org.alacritty",
        "io.alacritty",
        "com.github.wez.wezterm",
        "co.zeit.hyper",
        "com.mitchellh.ghostty",
        "com.raphaelamorim.rio",
    ];
    frontmost_app()
        .map(|a| TERMINALS.iter().any(|t| a.bundle_id == *t))
        .unwrap_or(false)
}

pub fn frontmost_pid() -> isize {
    let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return 0;
    };
    let pid = app.processIdentifier();
    if pid <= 0 || pid as u32 == std::process::id() {
        return 0;
    }
    LAST_FRONT_PID.store(pid as isize, std::sync::atomic::Ordering::Relaxed);
    pid as isize
}

/// 最近一次观察到的外部前台应用 pid。
static LAST_FRONT_PID: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 粘贴目标：当前外部前台；点悬浮球/填充窗把本应用激活时回退到最近一次外部前台。
pub fn paste_target_pid() -> isize {
    let fg = frontmost_pid();
    if fg != 0 {
        return fg;
    }
    let last = LAST_FRONT_PID.load(std::sync::atomic::Ordering::Relaxed);
    if last > 0 && NSRunningApplication::runningApplicationWithProcessIdentifier(last as i32).is_some() {
        last
    } else {
        0
    }
}

/// 本地时区相对 UTC 的偏移秒数。
pub fn local_utc_offset_secs() -> i64 {
    // SAFETY: NSTimeZone 线程安全，只读查询。
    unsafe {
        let tz: *mut AnyObject = msg_send![objc2::class!(NSTimeZone), localTimeZone];
        if tz.is_null() {
            return 0;
        }
        let off: isize = msg_send![tz, secondsFromGMT];
        off as i64
    }
}

/// 指定 pid 的应用身份。
pub fn app_of_pid(pid: isize) -> Option<FrontApp> {
    if pid <= 0 {
        return None;
    }
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)?;
    Some(app_identity(&app))
}

/// 把前台还给呼出时的目标应用（粘贴前 / 关窗时）。
pub fn activate_pid(pid: isize) {
    if pid <= 0 {
        return;
    }
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
    else {
        return;
    };
    #[allow(deprecated)]
    let _ = app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
}

static SKIP_YIELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 标记下一次 `yield_focus` 不归还前台（仅「点击外部关窗」路径使用，一次性）。
pub fn skip_next_yield() {
    SKIP_YIELD.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 关弹窗时：只有自己被激活过（用户点了弹窗）才需要把前台交回目标。
/// 弹窗本身不抢激活，没点过时目标一直在前台，什么都不用做。
pub fn yield_focus(pid: isize) {
    // 点击弹窗外部关窗：用户已经在把焦点交给被点的应用，不能再抢回呼出时的目标。
    if SKIP_YIELD.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if NSRunningApplication::currentApplication().isActive() {
        activate_pid(pid);
    }
}

// ===== 菜单栏（对齐 Windows 托盘六项：显隐 / 暂停 / 清空 / 设置 / 关于 / 退出） =====

const TAG_PAUSE: isize = 2;
const TAG_CLEAR: isize = 3;
const TAG_ABOUT: isize = 5;

fn send_evt(evt: AppEvt) {
    if let Some(tx) = TOGGLE_TX.get() {
        let _ = tx.send(evt);
    }
}

define_class!(
    // SAFETY: NSObject 无额外子类约束；本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ClipxMacStatusTarget"]
    struct StatusTarget;

    unsafe impl NSObjectProtocol for StatusTarget {}

    unsafe impl NSMenuDelegate for StatusTarget {
        /// 每次展开菜单前按逻辑线程推来的最新托盘状态改文案（暂停/继续、两段清空）。
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let set = |tag: isize, text: &str| {
                if text.is_empty() {
                    return;
                }
                if let Some(item) = menu.itemWithTag(tag) {
                    item.setTitle(&NSString::from_str(text));
                }
            };
            // 固定项随界面语言切换刷新。
            for (tag, key) in [
                (1, "显示 / 隐藏剪贴板"),
                (4, "设置…"),
                (8, "MCP 服务"),
                (7, "新手引导"),
                (6, "退出 clipx"),
            ] {
                set(tag, crate::i18n::t(key));
            }
            let Some(st) = crate::tray::mac_latest() else {
                return;
            };
            set(TAG_PAUSE, &st.pause_label);
            set(TAG_CLEAR, &st.clear_label);
            set(TAG_ABOUT, &st.about_label);
        }
    }

    impl StatusTarget {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::Toggle);
        }

        #[unsafe(method(pause:))]
        fn pause(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::TrayPause);
        }

        #[unsafe(method(clear:))]
        fn clear(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::TrayClear);
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::OpenPlugin);
        }

        #[unsafe(method(onboarding:))]
        fn onboarding(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::OnboardingOpen);
        }

        #[unsafe(method(mcp:))]
        fn mcp(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::OpenPluginAt("mcp".to_string()));
        }

        #[unsafe(method(about:))]
        fn about(&self, _sender: Option<&AnyObject>) {
            send_evt(AppEvt::OpenPluginAt("about".to_string()));
        }

        #[unsafe(method(quitApp:))]
        fn quit_app(&self, _sender: Option<&AnyObject>) {
            crate::quit();
        }
    }
);

impl StatusTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this: Allocated<Self> = StatusTarget::alloc(mtm);
        // SAFETY: 自定义类的 init 走 NSObject；不能用 super(...) 形式（RetainSemantics 不认）。
        unsafe { msg_send![this, init] }
    }
}

/// 菜单栏图标期望显隐（设置 `show_menubar_icon`）。安装前后都可设：
/// 安装时读它决定初始态，安装后由 [`set_status_item_visible`] 派发到主线程生效。
static STATUS_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

thread_local! {
    /// 状态项只能在主线程碰；Retained 不是 Send，故放主线程的 thread_local。
    static STATUS_ITEM: std::cell::RefCell<Option<Retained<objc2_app_kit::NSStatusItem>>> =
        const { std::cell::RefCell::new(None) };
}

/// 显示/隐藏菜单栏图标（任意线程可调）。隐藏只是不画，菜单与状态项仍在。
pub fn set_status_item_visible(visible: bool) {
    STATUS_VISIBLE.store(visible, std::sync::atomic::Ordering::SeqCst);
    run_on_main_async(Box::new(|| {
        STATUS_ITEM.with(|c| {
            if let Some(item) = c.borrow().as_ref() {
                item.setVisible(STATUS_VISIBLE.load(std::sync::atomic::Ordering::SeqCst));
            }
        });
    }));
}

/// 在 GPUI 主线程安装菜单栏图标（须在 NSApp 跑起来之后调）。
pub fn install_status_item(evt_tx: mpsc::Sender<AppEvt>) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("clipx: 菜单栏图标跳过（非主线程）");
        return;
    };
    let _ = TOGGLE_TX.set(evt_tx);
    // 菜单栏工具：不占 Dock、不进 Cmd+Tab（打包后 Info.plist 的 LSUIElement 同义；
    // `cargo run` 没有 Info.plist，这里运行期再设一次）。
    NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let target = StatusTarget::new(mtm);
    let bar = NSStatusBar::systemStatusBar();
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        let icon = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("doc.on.clipboard"),
            Some(ns_string!("clipx")),
        );
        match icon {
            Some(img) => {
                img.setTemplate(true);
                button.setImage(Some(&img));
            }
            None => button.setTitle(ns_string!("cx")),
        }
    }

    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let add = |title: &str, action: objc2::runtime::Sel, tag: isize| {
        // SAFETY: action 均为 StatusTarget 上已注册的选择子，target 随菜单项一起泄漏保活。
        let it = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                ns_string!(""),
            )
        };
        unsafe {
            it.setTarget(Some(&*target as &AnyObject));
        }
        it.setTag(tag);
        menu.addItem(&it);
    };
    add(crate::i18n::t("显示 / 隐藏剪贴板"), sel!(toggle:), 1);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(crate::i18n::t("暂停采集"), sel!(pause:), TAG_PAUSE);
    add(crate::i18n::t("清空历史"), sel!(clear:), TAG_CLEAR);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(crate::i18n::t("设置…"), sel!(settings:), 4);
    add(crate::i18n::t("MCP 服务"), sel!(mcp:), 8);
    add(crate::i18n::t("新手引导"), sel!(onboarding:), 7);
    add(crate::i18n::t("关于 clipx"), sel!(about:), TAG_ABOUT);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(crate::i18n::t("退出 clipx"), sel!(quitApp:), 6);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    item.setMenu(Some(&menu));

    item.setVisible(STATUS_VISIBLE.load(std::sync::atomic::Ordering::SeqCst));
    // 故意泄漏：菜单/target 须活到进程退出；状态项存主线程 thread_local（显隐开关要用）。
    std::mem::forget(menu);
    std::mem::forget(target);
    STATUS_ITEM.with(|c| *c.borrow_mut() = Some(item));
    eprintln!("clipx: 菜单栏已就绪");
}
