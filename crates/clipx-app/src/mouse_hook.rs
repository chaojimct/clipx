//! WPF 版对齐：WH_MOUSE_LL 钩子实现“弹窗可见时点击外部关闭”。
//! 弹窗为 WS_EX_NOACTIVATE，点击自身不改变前台窗口，
//! 因此外部点击必须由鼠标钩子捕捉（WPF 版同为 MouseHook 方案）。

use std::sync::atomic::AtomicIsize;

/// 弹窗 HWND（isize），显示时由逻辑层写入。
pub static POPUP_HWND: AtomicIsize = AtomicIsize::new(0);

/// 独立预览浮层 HWND。主列表窗之外的右侧卡片，点它不能当外部点击。
pub static PREVIEW_HWND: AtomicIsize = AtomicIsize::new(0);

/// FileJump Picker HWND（isize）：点击落在任一窗口内都视为内部，不关闭。
pub static FJ_HWND: AtomicIsize = AtomicIsize::new(0);

/// 桌面悬浮球 HWND：点它是「呼出/收起」本身，不能被当成外部点击先关一次面板，
/// 也不能记成目标应用的点框落点。
pub static BALL_HWND: AtomicIsize = AtomicIsize::new(0);

type HideSender = std::sync::mpsc::Sender<()>;
static SENDER: std::sync::Mutex<Option<HideSender>> = std::sync::Mutex::new(None);

/// 浮窗可见时允许跳过钩子链的鼠标消息。
///
/// 只覆盖按键 down/up/dblclk：真机定位到的 300ms 阻塞发生在点击链上。
/// 移动、滚轮等高频事件继续调用 `CallNextHookEx`，尽量保留鼠标高亮、
/// 远程控制、宏工具等第三方钩子的原有能力，把短路影响限制在“点击瞬间”。
const SHORT_CIRCUIT_MOUSE_MESSAGES: &[u32] = &[
    0x0201, // WM_LBUTTONDOWN
    0x0202, // WM_LBUTTONUP
    0x0203, // WM_LBUTTONDBLCLK
    0x0204, // WM_RBUTTONDOWN
    0x0205, // WM_RBUTTONUP
    0x0206, // WM_RBUTTONDBLCLK
    0x0207, // WM_MBUTTONDOWN
    0x0208, // WM_MBUTTONUP
    0x0209, // WM_MBUTTONDBLCLK
    0x020B, // WM_XBUTTONDOWN
    0x020C, // WM_XBUTTONUP
    0x020D, // WM_XBUTTONDBLCLK
];

pub(crate) fn should_skip_hook_chain(message: u32, any_window_shown: bool) -> bool {
    any_window_shown && SHORT_CIRCUIT_MOUSE_MESSAGES.contains(&message)
}

/// 上次左键点起时的（前台窗口，落点，距今）：caret 全 miss 的宿主
/// （Qt 自绘之类）里，用户必然先点输入框聚焦再打字，落点即插入点。
/// 比「此刻鼠标在哪」准：打字时鼠标可能早已移开。
static LAST_CLICK: std::sync::Mutex<Option<(isize, i32, i32, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// 最近一次「可能是文本选区」的左键手势（拖选 / 双击选词）：
/// (前台窗口, 选区终点 x, y, 抬手时刻)。只读宿主里队列 HUD 用它当锚点：
/// 必须与 `LAST_CLICK` 是同一时刻同一落点，才说明选区仍然有效（之后没再点别处）。
static LAST_SELECTION_GESTURE: std::sync::Mutex<Option<(isize, i32, i32, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// 左键按下 -> 抬起位移达到该像素数才算「拖选」（过滤手抖/单击）。
pub(crate) const SELECTION_DRAG_MIN_PX: i32 = 4;

/// 位移是否达到拖选手势阈值（纯函数，单测覆盖）。
pub(crate) fn is_selection_drag(dx: i32, dy: i32) -> bool {
    let (dx, dy) = (dx as i64, dy as i64);
    dx * dx + dy * dy >= (SELECTION_DRAG_MIN_PX as i64) * (SELECTION_DRAG_MIN_PX as i64)
}

/// 取最近一次候选选区手势（调用方自行按同窗口/新鲜度/与 LAST_CLICK 对齐过滤）。
pub fn last_selection_gesture() -> Option<(isize, i32, i32, std::time::Instant)> {
    let g = LAST_SELECTION_GESTURE.lock().ok()?;
    *g
}

/// 左键按下记账（选区手势起点）；非前台/自家窗口/落在自家浮窗上不记。
#[cfg(windows)]
static DOWN_VALID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static DOWN_FG: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
#[cfg(windows)]
static DOWN_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
#[cfg(windows)]
static DOWN_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// 双击（选词）第二击：WM_LBUTTONDBLCLK 不走 WM_LBUTTONDOWN，单独置位。
#[cfg(windows)]
static DBLCLICK_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// macOS 鼠标监听抬起时记账：落点必写 `LAST_CLICK`；`selection` 为真（拖选 / 双击选词）
/// 再写同一时刻同一落点的 `LAST_SELECTION_GESTURE`（逻辑层靠两者对齐判断选区仍有效）。
#[cfg(target_os = "macos")]
pub(crate) fn record_mouse_up(fg: isize, x: i32, y: i32, selection: bool) {
    let now = std::time::Instant::now();
    if let Ok(mut g) = LAST_CLICK.lock() {
        *g = Some((fg, x, y, now));
    }
    if selection {
        if let Ok(mut g) = LAST_SELECTION_GESTURE.lock() {
            *g = Some((fg, x, y, now));
        }
    }
}

/// 取上次点框落点（调用方自行按“同窗口 + 新鲜度”过滤）。
pub fn last_click_anchor() -> Option<(isize, i32, i32, std::time::Duration)> {
    let g = LAST_CLICK.lock().ok()?;
    let (fg, x, y, at) = g.as_ref()?;
    Some((*fg, *x, *y, at.elapsed()))
}

/// 取上次点框落点 + 精确时刻（供输入会话判断「有没有新点击」）。
pub fn last_click_stamp() -> Option<(isize, i32, i32, std::time::Instant)> {
    let g = LAST_CLICK.lock().ok()?;
    *g
}

/// 平台钩子判定「点在弹窗外」后调用：向主线程投一发 Hide。
#[allow(dead_code)]
pub(crate) fn send_hide() {
    if let Ok(g) = SENDER.lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(());
        }
    }
}

pub fn hide_channel() -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    *SENDER.lock().unwrap() = Some(tx);
    rx
}

#[cfg(windows)]
mod platform {
    use super::{BALL_HWND, FJ_HWND, POPUP_HWND, PREVIEW_HWND, SENDER};

    use std::sync::atomic::Ordering;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowRect,
        PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, MSG, WH_MOUSE_LL,
        WM_QUIT,
    };

    const WM_LBUTTONDOWN: usize = 0x0201;
    const WM_LBUTTONUP: usize = 0x0202;
    const WM_LBUTTONDBLCLK: usize = 0x0203;
    const WM_RBUTTONDOWN: usize = 0x0204;

    /// 光标当前位置是否落在本进程自己的窗口上（HUD/弹窗都是 NOACTIVATE，
    /// 点它们时前台仍是目标应用，不能把这种点击记成选区起笔/收笔）。
    fn cursor_on_own_window() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return true;
            }
            let hit = WindowFromPoint(pt);
            !hit.0.is_null() && crate::win_popup::window_is_own_process(hit.0 as isize)
        }
    }

    /// 记一次左键按下起点（仅当前台是别的进程且光标不在自家浮窗上）。
    fn note_left_down() {
        let fg = unsafe { GetForegroundWindow() };
        let mut pt = POINT::default();
        let ok = unsafe { GetCursorPos(&mut pt).is_ok() }
            && !fg.0.is_null()
            && !crate::win_popup::window_is_own_process(fg.0 as isize)
            && !cursor_on_own_window();
        if ok {
            super::DOWN_FG.store(fg.0 as isize, Ordering::Relaxed);
            super::DOWN_X.store(pt.x, Ordering::Relaxed);
            super::DOWN_Y.store(pt.y, Ordering::Relaxed);
        }
        super::DOWN_VALID.store(ok, Ordering::Relaxed);
    }

    static HOOK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    /// 诊断计数：LL 鼠标钩子回调次数 / 最近一次外点判定（`CLIPX_DEBUG` 下由
    /// 看门狗落盘）。「点外面不关窗」要先分清是钩子没回调、还是判定成内部。
    static HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// 0 = 未判定，1 = 落在弹窗内部（含预览/FileJump），2 = 判成外部并投递 Hide。
    static LAST_DECISION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static LAST_POPUP: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    static LAST_PREVIEW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    static LAST_FJ: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// 判成外部并投递 Hide 的累计次数 + 最近一次落点（(y<<32)|(x as u32)）。
    static OUTSIDE_SENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static LAST_OUTSIDE_PT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// 最近一次外部判定时 `WindowFromPoint` 命中的窗口（区分「误判成自家 GPUI 窗」）。
    static LAST_HIT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    /// 钩子**专用线程** id（同 keyboard_hook::HOOK_TID：LL 钩子回调超时会被
    /// 系统静默摘钩，不能装在 Slint UI 线程；2026-09-22 随键盘钩子一并搬迁）。
    static HOOK_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    fn cursor_inside(hwnd: HWND) -> bool {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
            // **不可见窗口必须先排除**：GPUI 的 FileJump/预览窗自启动就常驻（只是
            // `ShowWindow(SW_HIDE)`），`GetWindowRect` 照样返回它们上次的矩形 ——
            // 那块矩形常常覆盖大半个屏幕。若只按矩形判「内部」，点哪里都算点在
            // FileJump 上，`AppEvt::Hide` 永远发不出去（2026-12-13 用户报的
            // 「点剪贴板外面不隐藏」就是这个）。顺带把已销毁的句柄也一起挡掉。
            if hwnd.0.is_null()
                || !IsWindow(Some(hwnd)).as_bool()
                || !IsWindowVisible(hwnd).as_bool()
            {
                return false;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                // 可见窗拿不到矩形极罕见；判成外部比永久不关更符合直觉。
                return false;
            }
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return false;
            }
            pt.x >= rect.left && pt.x <= rect.right && pt.y >= rect.top && pt.y <= rect.bottom
        }
    }

    /// 点在已登记的弹窗矩形内，或者落在本进程可见的 GPUI 窗上。
    /// GPUI 同时有 Zed::Window 和 Zed::PlatformWindow，登记到的 HWND 不一定是光标命中的那个。
    fn cursor_hits_popup(popup: isize) -> bool {
        if cursor_inside(HWND(popup as *mut _)) {
            return true;
        }
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetClassNameW, IsWindowVisible, WindowFromPoint,
            };
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return true;
            }
            let hit = WindowFromPoint(pt);
            if hit.0.is_null() {
                return false;
            }
            LAST_HIT.store(hit.0 as isize, Ordering::Relaxed);
            if hit.0 as isize == popup {
                return true;
            }
            if !crate::win_popup::window_is_own_process(hit.0 as isize)
                || !IsWindowVisible(hit).as_bool()
            {
                return false;
            }
            let mut class = [0u16; 64];
            let n = GetClassNameW(hit, &mut class) as usize;
            if n == 0 {
                return false;
            }
            let name = String::from_utf16_lossy(&class[..n.min(class.len())]);
            name.starts_with("Zed::")
        }
    }

    /// 句柄在场且窗口真的可见。`FJ_HWND`/`PREVIEW_HWND` 是常驻句柄，不可见时
    /// 仍然非零（只是 `SW_HIDE`），只判非零会让**每一次全系统点击**都投一次 Hide。
    fn window_shown(hwnd: isize) -> bool {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
            if hwnd == 0 {
                return false;
            }
            let h = HWND(hwnd as *mut _);
            IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool()
        }
    }

    /// 光标是否落在悬浮环本体上。承载窗比球大一圈（胶囊/徽标/阴影的透明留白），
    /// 命中测试会放行透明区，这里用 `WindowFromPoint` 精确判断圆内，而不是整窗矩形。
    fn cursor_on_ball(ball: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};
        if ball == 0 || !window_shown(ball) {
            return false;
        }
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return false;
            }
            WindowFromPoint(pt).0 as isize == ball
        }
    }

    /// 本进程任一浮窗（主弹窗/预览/FileJump）当前可见。
    fn any_window_shown() -> bool {
        let popup = POPUP_HWND.load(Ordering::SeqCst);
        if popup != 0 && window_shown(popup) {
            return true;
        }
        let preview = PREVIEW_HWND.load(Ordering::SeqCst);
        if preview != 0 && window_shown(preview) {
            return true;
        }
        let fj = FJ_HWND.load(Ordering::SeqCst);
        fj != 0 && window_shown(fj)
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        HITS.fetch_add(1, Ordering::Relaxed);
        // 选区手势起笔：独立于「点外关闭」分支，弹窗不可见时也要记。
        if code == 0 && wparam.0 == WM_LBUTTONDOWN {
            super::DBLCLICK_ARMED.store(false, Ordering::Relaxed);
            note_left_down();
        }
        if code == 0 && wparam.0 == WM_LBUTTONDBLCLK {
            note_left_down();
            super::DBLCLICK_ARMED.store(true, Ordering::Relaxed);
        }
        if code == 0 && (wparam.0 == WM_LBUTTONDOWN || wparam.0 == WM_RBUTTONDOWN) {
            // 不在 LL 鼠标钩子里写盘。写日志一旦卡住超过系统超时，钩子会被静默摘掉。
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, Ordering::Relaxed);
            }
            let popup = POPUP_HWND.load(Ordering::SeqCst);
            let preview = PREVIEW_HWND.load(Ordering::SeqCst);
            let fj = FJ_HWND.load(Ordering::SeqCst);
            if !window_shown(popup) && !window_shown(preview) && !window_shown(fj) {
                // 没有可见弹窗：FileJump 自动跳转的"首次左键兜底"由前台轮询覆盖，此处不处理。
                // 只判句柄非零会把「常驻但已隐藏」的窗当成在场，每次点击都白投一发 Hide。
            } else {
                let inside_popup = popup != 0 && cursor_hits_popup(popup);
                let inside_preview = preview != 0 && cursor_hits_popup(preview);
                let inside_fj = fj != 0 && cursor_inside(HWND(fj as *mut _));
                let inside_ball = cursor_on_ball(BALL_HWND.load(Ordering::SeqCst));
                LAST_POPUP.store(popup, Ordering::Relaxed);
                LAST_PREVIEW.store(preview, Ordering::Relaxed);
                LAST_FJ.store(fj, Ordering::Relaxed);
                if fj != 0 {
                    crate::keyboard_hook::fj_note_click(inside_fj);
                }
                if !inside_popup
                    && !inside_preview
                    && !inside_fj
                    && !inside_ball
                    && !crate::win_popup::is_resizing()
                {
                    LAST_DECISION.store(2, Ordering::Relaxed);
                    OUTSIDE_SENDS.fetch_add(1, Ordering::Relaxed);
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        LAST_OUTSIDE_PT.store(
                            ((pt.y as u32 as u64) << 32) | (pt.x as u32 as u64),
                            Ordering::Relaxed,
                        );
                    }
                    if let Some(tx) = SENDER.lock().unwrap().as_ref() {
                        let _ = tx.send(());
                    }
                } else {
                    LAST_DECISION.store(1, Ordering::Relaxed);
                }
            }
        }
        if code == 0 && wparam.0 == WM_LBUTTONUP {
            // 点框落点记账（caret 全 miss 的宿主用）：抬起时前台已切到被点窗口，
            // 落点即用户刚聚焦的输入框位置。点在自家弹窗上/自家进程的不记
            // （NOACTIVATE 弹窗不抢焦点，那种点击的前台还是目标应用，
            // 落点却是弹窗位置，会把锚点钉错地方）。
            let popup = POPUP_HWND.load(Ordering::SeqCst);
            let preview = PREVIEW_HWND.load(Ordering::SeqCst);
            let fj = FJ_HWND.load(Ordering::SeqCst);
            let inside_popup = popup != 0 && cursor_hits_popup(popup);
            let inside_preview = preview != 0 && cursor_hits_popup(preview);
            let inside_fj = fj != 0 && cursor_inside(HWND(fj as *mut _));
            let inside_popup = inside_popup || inside_preview;
            let inside_fj = inside_fj || cursor_on_ball(BALL_HWND.load(Ordering::SeqCst));
            if !inside_popup && !inside_fj {
                unsafe {
                    let fg = GetForegroundWindow();
                    if !fg.0.is_null()
                        && !crate::win_popup::window_is_own_process(fg.0 as isize)
                    {
                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt).is_ok() {
                            // 不在 LL 钩子里写盘。写日志卡住超过系统超时，钩子会被静默摘掉。
                            let now = std::time::Instant::now();
                            let fg_raw = fg.0 as isize;
                            if let Ok(mut g) = super::LAST_CLICK.lock() {
                                *g = Some((fg_raw, pt.x, pt.y, now));
                            }
                            // 选区手势收笔：拖选（位移达阈值）或双击选词。
                            // 只记候选，逻辑层还要等剪贴板文本变更（Ctrl+C）才认。
                            let valid = super::DOWN_VALID.swap(false, Ordering::Relaxed);
                            let dbl = super::DBLCLICK_ARMED.swap(false, Ordering::Relaxed);
                            let down_fg = super::DOWN_FG.load(Ordering::Relaxed);
                            let dx = pt.x - super::DOWN_X.load(Ordering::Relaxed);
                            let dy = pt.y - super::DOWN_Y.load(Ordering::Relaxed);
                            if valid
                                && down_fg == fg_raw
                                && (super::is_selection_drag(dx, dy) || dbl)
                                && !cursor_on_own_window()
                            {
                                if let Ok(mut g) = super::LAST_SELECTION_GESTURE.lock() {
                                    *g = Some((fg_raw, pt.x, pt.y, now));
                                }
                            }
                        }
                    }
                }
            }
        }
        // 浮窗可见期间，只对点击类消息跳过 CallNextHookEx：实测全局鼠标钩子链里有
        // 第三方钩子会把点击阻塞约 300ms（CallNextHookEx 实测卡了 312ms），只在呼出后
        // 的第一下点击发作。WH_MOUSE_LL 返回 0 仍会把消息送达目标窗口，只是跳过链中
        // 其余钩子；移动/滚轮等消息继续下传，减少对其它鼠标工具的影响。浮窗隐藏后
        // 立即恢复完整调用链。配合呼出时 promote() 把本钩子重装到链头，确保点击事件
        // 先到本钩子，不被链中更新的钩子先拦住。
        if code == 0 && super::should_skip_hook_chain(wparam.0 as u32, any_window_shown()) {
            return LRESULT(0);
        }
        let hhk = HOOK.load(Ordering::SeqCst);
        let handle = if hhk == 0 {
            None
        } else {
            Some(HHOOK(hhk as *mut _))
        };
        CallNextHookEx(handle, code, wparam, lparam)
    }

    /// 在**专用线程**安装 LL 鼠标钩子并跑消息循环（同 keyboard_hook::install，
    /// 同步等待安装结果；避免 Slint UI 线程卡顿导致系统静默摘钩）。
    pub fn hook_alive() -> bool {
        HOOK.load(Ordering::SeqCst) != 0 && HOOK_TID.load(Ordering::SeqCst) != 0
    }

    pub fn install() -> bool {
        if hook_alive() {
            return true;
        }
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("clipx-mouse-hook".into())
            .spawn(move || unsafe {
                HOOK_TID.store(GetCurrentThreadId(), Ordering::SeqCst);
                match SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) {
                    Ok(handle) => {
                        HOOK.store(handle.0 as isize, Ordering::SeqCst);
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("mouse hook installed h=0x{:X}", handle.0 as isize),
                        );
                        let _ = tx.send(true);
                        let my_hook = handle;
                        let mut msg = MSG::default();
                        loop {
                            let r = GetMessageW(&mut msg, None, 0, 0);
                            if r.0 <= 0 {
                                break;
                            }
                        }
                        let _ = UnhookWindowsHookEx(my_hook);
                    }
                    Err(e) => {
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("mouse hook install FAILED: {e}"),
                        );
                        let _ = tx.send(false);
                    }
                }
                HOOK_TID.store(0, Ordering::SeqCst);
            });
        match spawned {
            Err(_) => false,
            Ok(_) => rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false),
        }
    }

    pub fn uninstall() {
        use windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx;
        let hhk = HOOK.swap(0, Ordering::SeqCst);
        if hhk != 0 {
            unsafe {
                let _ = UnhookWindowsHookEx(HHOOK(hhk as *mut _));
            }
        }
        let tid = HOOK_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 诊断快照（`CLIPX_DEBUG` 下由看门狗写盘）。
    pub fn diag() -> String {
        let pt = LAST_OUTSIDE_PT.load(Ordering::Relaxed);
        let hit = LAST_HIT.load(Ordering::Relaxed);
        let hit_info = if hit == 0 {
            "none".to_string()
        } else {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetClassNameW, IsWindowVisible,
            };
            let h = HWND(hit as *mut _);
            let mut class = [0u16; 64];
            let n = unsafe { GetClassNameW(h, &mut class) } as usize;
            let name = String::from_utf16_lossy(&class[..n.min(class.len())]);
            unsafe {
                format!(
                    "{:#x} own={} vis={} class={}",
                    hit,
                    crate::win_popup::window_is_own_process(hit),
                    IsWindowVisible(h).as_bool(),
                    name
                )
            }
        };
        format!(
            "mouse_hits={} decision={} sends={} pt=({},{}) hit=[{}] popup={:#x} preview={:#x} fj={:#x}",
            HITS.load(Ordering::Relaxed),
            match LAST_DECISION.load(Ordering::Relaxed) {
                1 => "inside",
                2 => "outside->Hide",
                _ => "none",
            },
            OUTSIDE_SENDS.load(Ordering::Relaxed),
            pt as u32 as i32,
            (pt >> 32) as u32 as i32,
            hit_info,
            LAST_POPUP.load(Ordering::Relaxed),
            LAST_PREVIEW.load(Ordering::Relaxed),
            LAST_FJ.load(Ordering::Relaxed),
        )
    }
}

#[cfg(windows)]
pub use platform::{install, uninstall};

#[cfg(windows)]
pub use platform::diag;

#[cfg(not(windows))]
pub fn diag() -> String {
    String::new()
}

/// 同 keyboard_hook::reinstall（钩子已搬专用线程，本函数保留为看门狗兜底）。
/// 看门狗每 30 秒都进来。活钩子先卸再装会空一截，这段时间点外部关不了窗。
/// 线程还在就不动；只有句柄或线程已经没了才重装。
#[cfg(windows)]
pub fn reinstall() {
    if platform::hook_alive() {
        return;
    }
    uninstall();
    let _ = install();
}

#[cfg(not(windows))]
pub fn reinstall() {}

/// 把鼠标钩子卸掉重装，让它排到 LL 钩子链头（后安装的钩子先回调）。
/// 呼出浮窗前调用：只有本钩子在链头，「浮窗可见时跳过 CallNextHookEx」
/// 才能保证鼠标事件不再经过其它可能阻塞的第三方全局钩子。
#[cfg(windows)]
pub fn promote() {
    uninstall();
    let _ = install();
}

#[cfg(not(windows))]
pub fn promote() {}

#[cfg(target_os = "macos")]
#[path = "mouse_hook_mac.rs"]
mod mac;

#[cfg(target_os = "macos")]
pub use mac::install;

#[cfg(all(not(windows), not(target_os = "macos")))]
mod fallback {
    pub fn install() -> bool {
        true
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub use fallback::install;

#[cfg(test)]
mod tests {
    use super::{is_selection_drag, should_skip_hook_chain};

    #[test]
    fn selection_drag_requires_real_movement() {
        // 普通单击/手抖（< 4px）不算拖选。
        assert!(!is_selection_drag(0, 0));
        assert!(!is_selection_drag(3, 0));
        assert!(!is_selection_drag(2, 2));
        // 达到 4px 的任意方向都算。
        assert!(is_selection_drag(4, 0));
        assert!(is_selection_drag(-4, 0));
        assert!(is_selection_drag(3, 3));
        assert!(is_selection_drag(0, -10));
    }

    #[test]
    fn only_click_messages_skip_chain_while_popup_shown() {
        assert!(should_skip_hook_chain(0x0201, true));
        assert!(should_skip_hook_chain(0x0202, true));
        assert!(should_skip_hook_chain(0x0205, true));

        // 鼠标移动 / 滚轮即使在浮窗可见时也继续交给钩子链。
        assert!(!should_skip_hook_chain(0x0200, true)); // WM_MOUSEMOVE
        assert!(!should_skip_hook_chain(0x020A, true)); // WM_MOUSEWHEEL

        // 浮窗隐藏后所有事件恢复正常链式传递。
        assert!(!should_skip_hook_chain(0x0201, false));
    }
}
