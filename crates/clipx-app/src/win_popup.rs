use std::sync::atomic::{AtomicBool, Ordering};

/// WorkBuddy 等追不到真 caret 时：锚点是输入大框左上，禁止再翻到屏幕顶。
static PLACE_ON_BOX: AtomicBool = AtomicBool::new(false);
static INPUT_BOX: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);
static HOST_FG: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);

/// 自检注入：强制 `is_shell_foreground()` 返回 true（`--shell-demo`）。
/// 开始菜单前台这条件外部往返才能出现，不注入则本机以外无法稳定复现 Shell 定位分支。
static SHELL_DEMO_FORCE: AtomicBool = AtomicBool::new(false);

/// 自检用：见 `SHELL_DEMO_FORCE`。
pub fn set_shell_demo(on: bool) {
    SHELL_DEMO_FORCE.store(on, Ordering::SeqCst);
}

#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

/// 浮窗 owner（message-only 常驻窗口）：Slint 后端建窗前即挂此 owner
/// （`main.rs` 用 `with_window_attributes_hook` 下发），窗口出生就没有
/// 任务栏按钮 —— 根治 `show → apply_style` 之间的那一闪。
/// 背景：winit 的 show 会重置 EXSTYLE，事后补 TOOLWINDOW 永远慢一帧，
/// 任务栏先加后删按钮，用户看到一闪（`apply_style` 注释记过这笔账）。
#[cfg(windows)]
static OWNER_HWND: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

/// 创建（单例）message-only owner 窗口，返回 HWND（isize；0 = 失败，
/// 调用方此时退回无 owner，即今日行为，不崩）。
/// 主线程启动时调一次；窗口永不显示，只当 owner 用（不进任务栏/Alt+Tab，
/// 不抢焦点；owner 永不最小化，被拥窗口不受影响）。
/// 非 Windows：没有 owner 窗口概念，统一返回 0（= 无 owner，调用方照常走）。
#[cfg(not(windows))]
pub fn ensure_owner_window() -> isize {
    0
}

#[cfg(windows)]
pub fn ensure_owner_window() -> isize {
    *OWNER_HWND.get_or_init(|| {
        unsafe {
            use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::*;

            unsafe extern "system" fn wndproc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }

            let hinstance = HINSTANCE(
                GetModuleHandleW(None)
                    .map(|m| m.0)
                    .unwrap_or(std::ptr::null_mut()),
            );
            let class_name = windows::core::w!("clipx_owner");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            // 单例只调一次；重复注册直接继续（`..Default::default()` 外全是静态量）。
            let _ = RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                windows::core::w!("clipx-owner"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
            .map(|h| h.0 as isize)
            .unwrap_or(0)
        }
    })
}










/// 弹窗矩形（纯函数，跨平台可测）。
///
/// 输入：物理锚点 `(ax, ay)`（已含偏移）、逻辑宽高、锚点屏缩放、锚点屏工作区。
/// 输出：`(x, y, 物理宽, 物理高)`。
/// 规则：右溢出 → 右贴边；下溢出 → **翻到光标正上方**（水平仍对齐插入点）。
/// 上方超出工作区时贴顶，不再侧移成一块「侧栏」——底栏输入要露出来。
pub fn popup_rect(
    ax: i32,
    ay: i32,
    logical_w: f32,
    logical_h: f32,
    scale_x: f64,
    scale_y: f64,
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let pw = ((logical_w as f64 * scale_x).round() as i32).max(1);
    let ph = ((logical_h as f64 * scale_y).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    let mut x = ax;
    let mut y = ay;
    if x + pw > wr {
        x = wr - pw;
    }
    if PLACE_ON_BOX.load(Ordering::Relaxed) {
        if let Ok(guard) = INPUT_BOX.lock() {
            if let Some(box_rc) = *guard {
                let host = HOST_FG.lock().ok().and_then(|g| *g);
                // 关键：work/dpi 必须按 **输入框中心** 所在屏重取，不能用锚点屏。
                // 跨屏时（WorkBuddy 主窗横跨两块屏）锚点判屏与输入框实际所在屏不一致，
                // 会把弹窗 clamp 到错误屏（pos_debug 实锤 rect 甩到主屏右端）。
                #[cfg(windows)]
                let (work, (sx, sy)) = {
                    let cx = box_rc.0 + (box_rc.2 - box_rc.0) / 2;
                    let cy = box_rc.1 + (box_rc.3 - box_rc.1) / 2;
                    monitor_work_and_dpi(cx, cy)
                };
                #[cfg(not(windows))]
                let (work, (sx, sy)) = (work, (scale_x, scale_y));
                let _ = (scale_x, scale_y);
                return popup_rect_on_box(box_rc, logical_w, logical_h, sx, sy, work, host);
            }
        }
    }
    if y + ph > wb {
        y = ay - ph - 12;
    }
    if x < wl {
        x = wl;
    }
    if y < wt {
        y = wt;
    }
    if x + pw > wr {
        x = (wr - pw).max(wl);
    }
    if y + ph > wb {
        y = (wb - ph).max(wt);
    }
    (x, y, pw, ph)
}

/// 焦点控件是否是那块大输入（宽卡片），排除整窗和侧栏。
pub fn is_usable_composer(
    ctrl: Option<(f64, f64, f64, f64)>,
    fg: (i32, i32, i32, i32),
) -> bool {
    let Some((cl, _ct, cw, ch)) = ctrl else {
        return false;
    };
    let (l, t, r, b) = fg;
    let fw = (r - l) as f64;
    let fh = (b - t) as f64;
    if fw < 80.0 || fh < 80.0 {
        return false;
    }
    if cw < 240.0 || ch < 36.0 || ch > 280.0 || ch > fh * 0.45 {
        return false;
    }
    // 整页：又宽又高。底栏输入可以很宽（小窗里经常超过窗口 85%）。
    if cw > fw * 0.92 && ch > fh * 0.40 {
        return false;
    }
    // 窄侧栏控件，不要当成输入框。
    if cw < 280.0 && cl < (l as f64) + 72.0 {
        return false;
    }
    true
}

/// UIA 插入点（「今」）扩成输入卡片，弹窗贴这个框。
pub fn box_from_insert_pt(pt: (i32, i32), fg: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = fg;
    let il = pt.0.max(l + 80);
    let it = (pt.1 - 16).max(t + 24);
    let ir = (il + 760).min(r - 32);
    let ib = (it + 128).min(b - 12);
    (il, it, ir.max(il + 80), ib.max(it + 48))
}

/// 几何回退：对话/首页输入都在窗口底部，不要猜成窗中部卡片。
pub fn estimate_large_input_box(fg: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (l, _t, r, b) = fg;
    let w = (r - l).max(1);
    let h = (b - fg.1).max(1);
    let pad_x = (w / 12).clamp(16, 48);
    let ih = (h * 16 / 100).clamp(72, 140);
    let il = l + pad_x;
    let ir = r - pad_x;
    let ib = b - 12;
    let it = ib - ih;
    (il, it, ir.max(il + 80), ib)
}

/// 相对前台窗判断上下：输入在窗下半（底栏）→ 放上面；在上半 → 放下面，否则贴地。
/// `host` 是前台窗；没有时才退回工作区中线（不要用屏幕中线判对话小窗）。
///
/// 2026-09-22 晚：`work` 由调用方（`popup_rect` 的 PLACE_ON_BOX 分支）**按输入框中心**
/// 重取，避免跨屏错屏；未特判应用也一并受益。
pub fn popup_rect_on_box(
    box_rc: (i32, i32, i32, i32),
    logical_w: f32,
    logical_h: f32,
    scale_x: f64,
    scale_y: f64,
    work: (i32, i32, i32, i32),
    host: Option<(i32, i32, i32, i32)>,
) -> (i32, i32, i32, i32) {
    let pw = ((logical_w as f64 * scale_x).round() as i32).max(1);
    let ph = ((logical_h as f64 * scale_y).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    let (bl, bt, br, bb) = box_rc;
    let bw = (br - bl).max(1);
    let mut x = bl + (bw - pw) / 2;
    let lower = match host {
        Some((_, ft, _, fb)) => {
            let h = (fb - ft).max(1);
            bb >= ft + h * 65 / 100
        }
        None => bt >= wt + (wb - wt) / 2,
    };
    let mut y = if lower {
        let above = bt - ph - 12;
        if above >= wt {
            above
        } else {
            wt
        }
    } else {
        let below = bb + 12;
        if below + ph <= wb {
            below
        } else {
            (wb - ph).max(wt)
        }
    };
    if x < wl {
        x = wl;
    }
    if x + pw > wr {
        x = (wr - pw).max(wl);
    }
    if y < wt {
        y = wt;
    }
    if y + ph > wb {
        y = (wb - ph).max(wt);
    }
    (x, y, pw, ph)
}

/// IUIAutomationTextRange::GetBoundingRectangles 的首矩形提取 (x, y, w, h)，单位 f64。
///
/// **必须校验元素个数**：collapsed range 会返回 0 元素但非空的 SAFEARRAY，
/// `SafeArrayAccessData` 仍返回成功，且 pvData = psa + 0x20 指向分配块末尾
/// （v0.10.29 闪退根因：直接读 4 个 f64 跨入未提交页 → 0xc0000005）。
/// 这里同时校验维数、元素字节数、LBound/UBound，不足 4 个 double 一律返回 None。
#[cfg(windows)]
unsafe fn safe_array_first_rect(
    psa: *mut windows::Win32::System::Com::SAFEARRAY,
) -> Option<[f64; 4]> {
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayGetDim, SafeArrayGetElemsize, SafeArrayGetLBound,
        SafeArrayGetUBound, SafeArrayUnaccessData,
    };
    unsafe {
        if psa.is_null() || SafeArrayGetDim(psa) != 1 || SafeArrayGetElemsize(psa) != 8 {
            return None;
        }
        let lb = SafeArrayGetLBound(psa, 1).ok()?;
        let ub = SafeArrayGetUBound(psa, 1).ok()?;
        let count = (ub as i64) - (lb as i64) + 1;
        if count < 4 {
            return None;
        }
        let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
        if SafeArrayAccessData(psa, &mut data).is_err() || data.is_null() {
            return None;
        }
        let nums = data as *const f64;
        let rect = [*nums.add(0), *nums.add(1), *nums.add(2), *nums.add(3)];
        let _ = SafeArrayUnaccessData(psa);
        Some(rect)
    }
}

#[cfg(windows)]
fn text_range_first_rect_f64(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
) -> Option<[f64; 4]> {
    use windows::Win32::System::Ole::SafeArrayDestroy;
    unsafe {
        let psa = range.GetBoundingRectangles().ok()?;
        let out = safe_array_first_rect(psa);
        let _ = SafeArrayDestroy(psa);
        out
    }
}

/// IUIAutomationTextRange::GetBoundingRectangles 的首矩形提取 (x, y, w, h)。
/// 空 SafeArray（collapsed range 未扩展时的常态）返回 None。
#[cfg(windows)]
fn text_range_first_rect(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
) -> Option<(i32, i32, i32, i32)> {
    let [x, y, w, h] = text_range_first_rect_f64(range)?;
    Some((
        x.round() as i32,
        y.round() as i32,
        w.round() as i32,
        h.round() as i32,
    ))
}

/// 微信空输入框：`mmui::ChatInputField` 元素 BBox → 「框内首行」锚点。
/// 空框时 TextPattern selection 是 collapsed range，文字级矩形为空；元素级 BBox
/// 仍可用作首行锚点（越窗几何由 `caret_point_usable` 拦截）。
fn wechat_field_caret_from_box(b: (f64, f64, f64, f64)) -> Option<(i32, i32)> {
    let (l, t, w, h) = b;
    if w < 120.0 || h < 40.0 {
        return None; // 尺寸不像输入框
    }
    Some((l.round() as i32 + 8, t.round() as i32 + ((h as i32) / 4).min(32)))
}

/// 微信 4.x（mmui）聊天输入区几何估算（UIA 真框/真 caret 拿不到时的兜底）。
///
/// 依据（2026-09-21 UIA 探针，微信 4.1.15.11，DPI 2.0 主窗 1002x679 物理）：
/// - 右栏（聊天面板）占水平 36%..100%，输入区占窗底 ~34% 高；
/// - 输入区顶下移 112 物理对齐「框内首行」，小窗至少给框留 80。
/// 独立聊天小窗与主窗同布局，同样适用。
pub fn wechat_input_box(fg: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = fg;
    let w = (r - l).max(1);
    let h = (b - t).max(1);
    let il = l + w * 36 / 100;
    let it = b - (h * 34 / 100).clamp(72, 320);
    let it = (it + 112).min(b - 80);
    (il, it, r - 8, b - 6)
}

/// 点是否在盒内（含 margin 松弛）：输入区几何是估计值，卡太死会把框边点击误杀；
/// 松 48px 后框外点击（消息区/成员列表）仍然显著落在外面，不会误收。
#[cfg(windows)]
fn point_in_box_margin(p: (i32, i32), b: (i32, i32, i32, i32), m: i32) -> bool {
    p.0 >= b.0 - m && p.0 < b.2 + m && p.1 >= b.1 - m && p.1 < b.3 + m
}

/// 旧启发式（无宿主 DPI 信息时的兜底）：点已在前台框内就原样返回；
/// 否则若所在屏缩放 >1，尝试按屏幕缩放除一次，落进前台窗才采纳。
#[cfg(windows)]
fn normalize_point_with_scale(
    p: (i32, i32),
    fg: (i32, i32, i32, i32),
    sx: f64,
    sy: f64,
) -> (i32, i32) {
    if point_in_fg(p.0, p.1, fg) {
        return p;
    }
    if sx > 1.001 || sy > 1.001 {
        let q = (
            (p.0 as f64 / sx).round() as i32,
            (p.1 as f64 / sy).round() as i32,
        );
        if point_in_fg(q.0, q.1, fg) {
            return q;
        }
    }
    p
}

/// 把 TSF `GetTextExt` 返回的屏幕点换算到 clipx 的 PerMonitorV2 物理像素坐标。
///
/// 宿主进程不一定是 per-monitor DPI aware：企业微信（WXWork.exe）是
/// system-DPI-aware，`GetDpiForWindow` 恒为系统 DPI（如主屏 200% 时为 192）。
/// 当它位于缩放比例与系统 DPI 不同的副屏（如副屏 100%）时，TSF 返回的是
/// 宿主虚拟坐标 = 物理像素 × (系统缩放 ÷ 该屏缩放)，直接当物理像素会被
/// 前台窗口框判定拒绝，表现为「主屏正常、副屏完全定位不到」。
///
/// 换算统一为：物理 = 宿主坐标 × (所在屏缩放 ÷ 宿主窗口 DPI 缩放)。
/// per-monitor 宿主两项相等、比例为 1；system-aware/unaware 宿主自动修正。
#[cfg(windows)]
fn normalize_tsf_point_for_host(
    p: (i32, i32),
    fg: (i32, i32, i32, i32),
    monitor_scale: (f64, f64),
    host_dpi: u32,
    host_awareness: i32,
) -> (i32, i32) {
    let (sx, sy) = monitor_scale;
    if host_dpi == 0 || host_awareness < 0 {
        return normalize_point_with_scale(p, fg, sx, sy);
    }
    // PROCESS_PER_MONITOR_DPI_AWARE：坐标已经是物理像素，不能再缩放。
    if host_awareness == 2 {
        return p;
    }
    let host_scale = host_dpi as f64 / 96.0;
    let rx = sx / host_scale;
    let ry = sy / host_scale;
    let q = (
        (p.0 as f64 * rx).round() as i32,
        (p.1 as f64 * ry).round() as i32,
    );
    if point_in_fg(q.0, q.1, fg) {
        return q;
    }
    // 换算后不在前台窗内：宁可原样交给 caret_point_usable 拒绝，也不猜。
    p
}

#[cfg(windows)]
fn normalize_tsf_point(p: (i32, i32), fg: Option<(i32, i32, i32, i32)>) -> (i32, i32) {
    let Some(fg_rc) = fg else {
        return p;
    };
    let hwnd = foreground_hwnd();
    if hwnd == 0 {
        return p;
    }
    let (host_dpi, host_awareness) = unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::HiDpi::{
            GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetWindowDpiAwarenessContext,
        };
        let h = HWND(hwnd as *mut std::ffi::c_void);
        let ctx = GetWindowDpiAwarenessContext(h);
        (
            GetDpiForWindow(h),
            GetAwarenessFromDpiAwarenessContext(ctx).0,
        )
    };
    let cx = fg_rc.0 + (fg_rc.2 - fg_rc.0).max(1) / 2;
    let cy = fg_rc.1 + (fg_rc.3 - fg_rc.1).max(1) / 2;
    let (center_work, center_scale) = monitor_work_and_dpi(cx, cy);
    // per-monitor 宿主 / 未知 DPI 信息：沿用原口径，无需跨屏尝试。
    if host_awareness == 2 || host_awareness < 0 || host_dpi == 0 {
        return normalize_tsf_point_for_host(p, fg_rc, center_scale, host_dpi, host_awareness);
    }
    let q = normalize_tsf_point_for_host(p, fg_rc, center_scale, host_dpi, host_awareness);
    if point_in_fg(q.0, q.1, fg_rc) && point_in_fg(q.0, q.1, center_work) {
        return q;
    }
    // 宿主窗口跨多块不同缩放比例的屏幕时，窗中心所在屏未必是插入点所在屏：
    // 依次取窗口四边中点所在屏的缩放换算，结果需同时落在前台窗与该屏工作区内。
    let samples = [
        (fg_rc.0 + 2, cy),
        (fg_rc.2 - 2, cy),
        (cx, fg_rc.1 + 2),
        (cx, fg_rc.3 - 2),
    ];
    let mut fallback = q;
    for (sx, sy) in samples {
        let (work, scale) = monitor_work_and_dpi(sx, sy);
        if scale == center_scale {
            continue;
        }
        let q = normalize_tsf_point_for_host(p, fg_rc, scale, host_dpi, host_awareness);
        if point_in_fg(q.0, q.1, fg_rc) && point_in_fg(q.0, q.1, work) {
            return q;
        }
        if point_in_fg(q.0, q.1, fg_rc) && !point_in_fg(fallback.0, fallback.1, center_work) {
            fallback = q;
        }
    }
    if point_in_fg(fallback.0, fallback.1, fg_rc) {
        return fallback;
    }
    p
}

/// 插入点是否能当锚点：必须在前台窗内，且不是桌面原点垃圾。
/// 不再用「窗口上半/下半」猜微信——大控件 BoundingRectangle 已不再当作光标。
pub fn caret_point_usable(
    x: i32,
    y: i32,
    fg: Option<(i32, i32, i32, i32)>,
    _wechat: bool,
) -> bool {
    if x.abs() < 8 && y.abs() < 8 {
        return false;
    }
    let Some(fg) = fg else {
        return true;
    };
    point_in_fg(x, y, fg)
}

/// UIA 选区是否像真实 caret。副屏允许负坐标；原点附近的退化矩形一律丢掉。
pub fn uia_text_sel_ok(
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    fg: Option<(i32, i32, i32, i32)>,
    wechat: bool,
) -> bool {
    if width < 0.0 || height <= 0.5 {
        return false;
    }
    if left.abs() < 2.0 && top.abs() < 2.0 {
        return false;
    }
    let x = left.round() as i32;
    let y = (top + height).round() as i32;
    caret_point_usable(x, y, fg, wechat)
}

/// Electron/Chromium 焦点控件 ClassName 常为空；窗口级矩形要拒，caret 大小的选区要收。
/// 零宽高条贴满输入框（高≈整块编辑区）也要拒，否则弹窗会盖住输入区。
pub fn uia_rect_is_caret_sized(width: f64, height: f64) -> bool {
    if width < 0.0 || width >= 120.0 || height <= 0.5 || height >= 80.0 {
        return false;
    }
    // 竖条撑满多行输入框：宽像 caret、高几乎等于控件。
    // 单行高 DPI 输入框（控件 ~48，真 caret ~40）不能误杀，要求高度贴近控件高。
    if width < 8.0 && height > 48.0 {
        return false;
    }
    true
}

/// 文本范围是否其实是整块输入框（相对焦点控件的 BoundingRectangle）。
pub fn uia_range_is_control_box(
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    ctrl: Option<(f64, f64, f64, f64)>,
) -> bool {
    let Some((cl, ct, cw, ch)) = ctrl else {
        return false;
    };
    if cw < 80.0 && ch < 40.0 {
        return false;
    }
    if (width - cw).abs() < 12.0 && (height - ch).abs() < 12.0 {
        return true;
    }
    if width > cw * 0.45 && height > ch * 0.45 {
        return true;
    }
    if width < 8.0 && ch > 40.0 && height >= ch * 0.95 {
        return true;
    }
    let on_left = (left - cl).abs() < 10.0;
    let on_bottom = ((top + height) - (ct + ch)).abs() < 2.0;
    if on_left && on_bottom && (cw > 80.0 || ch > 40.0) {
        return true;
    }
    false
}

/// 宽输入框左上角的「假 caret」：WorkBuddy 的选区/CaretRange 会钉在文档开头。
pub fn caret_at_pad_origin(x: i32, y: i32, ctrl: Option<(f64, f64, f64, f64)>) -> bool {
    let Some((cl, ct, cw, _ch)) = ctrl else {
        return false;
    };
    if cw < 180.0 {
        return false;
    }
    (x as f64 - cl) < 48.0 && (y as f64 - ct) < 64.0
}

/// 聊天/助手底栏：宽、不太高、落在窗口下半。WorkBuddy 首页焦点常在窗中部假 caret。
pub fn is_bottom_composer(
    ctrl: Option<(f64, f64, f64, f64)>,
    fg: Option<(i32, i32, i32, i32)>,
) -> bool {
    let Some((_cl, ct, cw, ch)) = ctrl else {
        return false;
    };
    if cw < 200.0 || ch < 36.0 {
        return false;
    }
    let Some((_, ft, _, fb)) = fg else {
        return false;
    };
    let h = (fb - ft) as f64;
    if h < 200.0 || ch > h * 0.55 {
        return false;
    }
    ct + ch > (ft as f64) + h * 0.55
}

/// 底栏圆角输入 + 底边距。锚到这个高度，弹窗翻上去后底边贴着输入框顶。
pub const BOTTOM_COMPOSER_RESERVE: i32 = 120;

/// Shell 前台（开始菜单/搜索）固定定位时距工作区左上角的留白（WPF `margin`）。
pub const SHELL_MARGIN: i32 = 16;

/// Electron 网页 caret 落在窗口上半（WorkBuddy 空 ClassName 假插入点）时，
/// 改锚到窗口底栏输入顶，让弹窗翻在输入框之上而不是贴工作区顶。
pub fn snap_mid_window_caret_to_bottom(
    pt: (i32, i32),
    fg: (i32, i32, i32, i32),
    web_ghost: bool,
) -> Option<(i32, i32)> {
    if !web_ghost {
        return None;
    }
    let (l, t, r, b) = fg;
    let h = b - t;
    if h < 400 {
        return None;
    }
    // 真插入点应在窗口最下 25%；中部假 caret（WorkBuddy 钉死在 ~y=476）要丢掉。
    if pt.1 >= t + h * 3 / 4 {
        return None;
    }
    let y = b - BOTTOM_COMPOSER_RESERVE;
    let x = pt.0.clamp(l + 16, r - 16);
    Some((x, y))
}

fn point_in_fg(x: i32, y: i32, fg: (i32, i32, i32, i32)) -> bool {
    let (l, t, r, b) = fg;
    // 半开 [left, right)：左副屏 rc.right=0 时，主屏原点 (0,y) 不算落在副屏上。
    x >= l && x < r && y >= t && y < b
}

/// 锚点所在显示器的工作区 + DPI（物理像素；失败回 96dpi + 虚拟大区，调用方照常夹紧）。
#[cfg(windows)]
pub fn monitor_work_and_dpi(x: i32, y: i32) -> ((i32, i32, i32, i32), (f64, f64)) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    unsafe {
        let pt = POINT { x, y };
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(monitor, &mut mi as *mut MONITORINFO).as_bool() {
            let w = mi.rcWork;
            (w.left, w.top, w.right, w.bottom)
        } else {
            (0, 0, 65535, 65535)
        };
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() {
            if dpi_x == 0 {
                dpi_x = 96;
            }
            if dpi_y == 0 {
                dpi_y = 96;
            }
        }
        (work, (dpi_x as f64 / 96.0, dpi_y as f64 / 96.0))
    }
}

/// 非 Windows：无多显示器/DPI 查询，给一个虚拟大区 + 96dpi，调用方照常夹紧。
#[cfg(not(windows))]
pub fn monitor_work_and_dpi(x: i32, y: i32) -> ((i32, i32, i32, i32), (f64, f64)) {
    let _ = (x, y);
    ((0, 0, 65535, 65535), (1.0, 1.0))
}

#[cfg(not(windows))]
pub fn clamp_to_work(x: i32, y: i32, _logical_w: f32, _logical_h: f32) -> (i32, i32) {
    (x, y)
}

/// 锚点钳入所在显示器工作区（幽灵坐标/断开副屏残留防线）：小窗按逻辑尺寸
/// 换算物理占位，保证整个窗落在工作区内。已在区内即原样返回。
#[cfg(windows)]
pub fn clamp_to_work(x: i32, y: i32, logical_w: f32, logical_h: f32) -> (i32, i32) {
    let (work, (sx, sy)) = monitor_work_and_dpi(x, y);
    let (l, t, r, b) = work;
    let pw = (logical_w as f64 * sx).round() as i32;
    let ph = (logical_h as f64 * sy).round() as i32;
    (
        x.clamp(l, (r - pw).max(l)),
        y.clamp(t, (b - ph).max(t)),
    )
}


/// 在逻辑线程解析锚点（物理像素，已含偏移）。UIA 在独立线程，超时不挡 UI。
/// 返回锚点 + 命中分支（错位现场抓取用，见 `append_pos_log`）。
/// 禁止回退到 (0,0)：那是主屏左上，GetCursorPos 失败或 UIA 原点噪声都会把弹窗甩过去。
#[cfg(windows)]
pub fn resolve_popup_anchor(mode: &str) -> (i32, i32, String) {
    PLACE_ON_BOX.store(false, Ordering::Relaxed);
    if let Ok(mut guard) = INPUT_BOX.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = HOST_FG.lock() {
        *guard = None;
    }
    // 开始菜单/搜索等 Shell 前台：光标的插入点都不属于「要粘东西的目标」，
    // 且 Shell 是居中全屏浮层、Z 序更高，跟光标放必被盖。固定到工作区左上
    // （对齐 WPF `PositionPopupFixedShellWorkArea`），重叠面积最小。
    if is_shell_foreground() {
        if let Some(a) = shell_corner_anchor() {
            remember_anchor(a);
            return (a.0, a.1, "shell-workarea".to_string());
        }
    }
    if mode == "Caret" {
        let exe = fg_exe_name().to_ascii_lowercase();
        // WorkBuddy 定位：优先注入链路拿**像素级真 caret**（2026-10-22 路线乙打通后），
        // 拿不到再回落「输入框 BBox 居中」。9/22 当时只能测不准才定的「不跟光标」，
        // 现在注入能精确到像素，该跟光标就跟着走。
        // 残余不稳项（UIA 底栏常判 no-composer、对话小窗/首页偶贴地）见 ROADMAP 欠账。
        if exe.contains("workbuddy") {
            // 1) 注入链路（优先）：真 caret，像素级（后台预热结果，非阻塞读取）。
            if let Some((p, tag)) = crate::tsf_caret::caret_screen_point() {
                let p = normalize_tsf_point(p, fg_rect());
                if caret_point_usable(p.0, p.1, fg_rect(), false) {
                    if let Some(fg) = fg_rect() {
                        if let Ok(mut guard) = INPUT_BOX.lock() {
                            *guard = None;
                        }
                        if let Ok(mut guard) = HOST_FG.lock() {
                            *guard = Some(fg);
                        }
                        PLACE_ON_BOX.store(false, Ordering::Relaxed);
                        remember_anchor((p.0, p.1));
                        return (p.0, p.1, format!("workbuddy:{tag}"));
                    }
                }
            }
            // 2) 回落：输入框 BBox 居中（9/22 老策略）。
            if let Some(fg) = fg_rect() {
                // prefer_caret=false：跳过 TextPattern2 的 caret 假框，只用 parent/field-box
                // 链拿真实输入框 BBox（拿不到再几何估）。见 `uia_composer_box` 注释。
                let (found, why) = wait_uia_composer_box(150, fg, false);
                let box_rc = found.unwrap_or_else(|| estimate_large_input_box(fg));
                if let Ok(mut guard) = INPUT_BOX.lock() {
                    *guard = Some(box_rc);
                }
                if let Ok(mut guard) = HOST_FG.lock() {
                    *guard = Some(fg);
                }
                PLACE_ON_BOX.store(true, Ordering::Relaxed);
                remember_anchor((box_rc.0, box_rc.1));
                return (box_rc.0, box_rc.1, format!("workbuddy:{why}"));
            }
        }
        // 企业微信不再用「窗口几何 / 最后点击点」猜输入框：主弹窗走通用 TSF
        // 信标（32 位 DLL 注入 + ITfContextView::GetTextExt）读真实插入点；
        // 拿不到就走通用回退，不伪造 caret 锚点。
        let (pt, branch) = caret_screen_point_dbg_fresh(false);
        if let Some((x, y)) = pt {
            let fg = fg_rect();
            let exe = fg_exe_name().to_ascii_lowercase();
            let web_ghost = branch.contains("cls=''") || exe.contains("workbuddy");
            let (x, y, branch) = match fg {
                Some(fg) => {
                    if let Some(s) = snap_mid_window_caret_to_bottom((x, y), fg, web_ghost) {
                        (s.0, s.1, format!("{branch}+bottom-snap"))
                    } else {
                        (x, y, branch)
                    }
                }
                None => (x, y, branch),
            };
            let a = (x, y + 8);
            if caret_point_usable(a.0, a.1, fg_rect(), is_wechat_fg()) {
                remember_anchor(a);
                return (a.0, a.1, format!("caret:{branch}"));
            }
            return recover_from_bad_caret(&format!("caret-trap({branch})"));
        }
        // 微信 4.x（mmui）：UIA/TSF 都取不到时按窗口底部输入区几何兜底。
        // 框内点击优先（x 跟点击，y 用标定首行）；框外点击不认，走输入框几何。
        if is_wechat_fg() {
            if let Some(fg) = fg_rect() {
                let box_rc = wechat_input_box(fg);
                if let Some((_, x, cy, _)) = last_click_in_foreground() {
                    if point_in_box_margin((x, cy), box_rc, 48) {
                        remember_anchor((x, box_rc.1));
                        return (x, box_rc.1, format!("caret-miss({branch})>click-text"));
                    }
                }
                if let Ok(mut guard) = INPUT_BOX.lock() {
                    *guard = Some(box_rc);
                }
                if let Ok(mut guard) = HOST_FG.lock() {
                    *guard = Some(fg);
                }
                PLACE_ON_BOX.store(true, Ordering::Relaxed);
                remember_anchor((box_rc.0, box_rc.1));
                return (box_rc.0, box_rc.1, "wechat-input-box".to_string());
            }
        }
        // 通用分级回退（点击 → 窗内鼠标 → 窗几何 → 同屏记忆点 → 本屏中心）。
        return fallback_anchor(&format!("caret-miss({branch})"));
    }
    if let Some((x, y)) = cursor_screen_point() {
        let a = (x + 8, y + 20);
        remember_anchor(a);
        return (a.0, a.1, "cursor".to_string());
    }
    fallback_anchor("cursor-fail")
}

/// 行内补全专用锚点：与 `resolve_popup_anchor("Caret")` 同链路，
/// 但**不用任何跨次缓存**（30s 的 cached_caret_fast / cached_caret 会把
/// 上次位置钉住「很长一段」；LAST_ANCHOR 还会跨应用串味）。
/// 拿不到真 caret 就回退鼠标（打字时鼠标一般就在附近），绝不用旧锚点。
/// 由逻辑线程调用（与主窗 show 时同线程），调用方自行节流。
#[cfg(windows)]
pub fn resolve_inline_anchor() -> (i32, i32, String) {
    PLACE_ON_BOX.store(false, Ordering::Relaxed);
    if let Ok(mut guard) = INPUT_BOX.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = HOST_FG.lock() {
        *guard = None;
    }
    if is_shell_foreground() {
        if let Some(a) = shell_corner_anchor() {
            return (a.0, a.1, "inline:shell-workarea".to_string());
        }
    }
    // 企业微信主聊天窗（WeWorkWindow）：只认注入信标测出的真实插入点，
    // 不用窗口几何 / 最近点击点估算。信标尚未注入时先异步预热，首帧宁可不显示；
    // 拿不到真 caret（不在输入框 / 组字跳过）直接返回 unfocused，由逻辑层隐藏卡片与 HUD。
    if is_wework_fg() && is_wework_main_chat_fg() {
        if !crate::tsf_inject::foreground_beacon_warm() {
            crate::tsf_inject::warm_foreground_beacon_async();
            return (0, 0, "inline:unfocused:wework:warming".to_string());
        }
        if let Some((p, tag)) = crate::tsf_caret::caret_screen_point() {
            let p = normalize_tsf_point(p, fg_rect());
            let a = (p.0, p.1 + 8);
            if caret_point_usable(a.0, a.1, fg_rect(), false) {
                return (a.0, a.1, format!("inline:caret:{tag}"));
            }
        }
        return (0, 0, "inline:unfocused:wework:no-caret".to_string());
    }
    // 行内补全**不走 TSF**：每次锚点刷新都做 TSF edit session 会把
    // Electron/WeType 的组字搅坏（现场：随便一输入输入法就没了/乱粘）。
    // 位置精度让位于输入法稳定；主弹窗仍走完整链路。
    let (pt, branch) = caret_screen_point_dbg_fresh_ex(true, false);
    if let Some((x, y)) = pt {
        let fg = fg_rect();
        let exe = fg_exe_name().to_ascii_lowercase();
        let web_ghost = branch.contains("cls=''") || exe.contains("workbuddy");
        let (x, y, branch) = match fg {
            Some(fg) => {
                if let Some(s) = snap_mid_window_caret_to_bottom((x, y), fg, web_ghost) {
                    (s.0, s.1, format!("{branch}+bottom-snap"))
                } else {
                    (x, y, branch)
                }
            }
            None => (x, y, branch),
        };
        let a = (x, y + 8);
        if caret_point_usable(a.0, a.1, fg_rect(), is_wechat_fg()) {
            return (a.0, a.1, format!("inline:caret:{branch}"));
        }
        if let Some(fb) = wechat_inline_geometry_anchor() {
            return fb;
        }
        return inline_fallback_anchor(&format!("inline:caret-trap({branch})"));
    }
    if let Some(fb) = wechat_inline_geometry_anchor() {
        return fb;
    }
    inline_fallback_anchor(&format!("inline:caret-miss({branch})"))
}

/// 微信行内定位兜底：UIA/TSF 取不到真 caret 时，若最近点击在输入框内（或
/// UIA 确认焦点可编辑），按标定输入区首行定位；分支以 `inline:caret:` 开头，
/// 这样逻辑层不会再用点击 y 覆盖，队列 HUD 也会跟随这个锚点。
#[cfg(windows)]
fn wechat_inline_geometry_anchor() -> Option<(i32, i32, String)> {
    if !is_wechat_fg() {
        return None;
    }
    let fg = fg_rect()?;
    let box_rc = wechat_input_box(fg);
    if let Some((_, x, cy, _)) = last_click_in_foreground() {
        if point_in_box_margin((x, cy), box_rc, 48) {
            return Some((x, box_rc.1, "inline:caret:wechat-geo-click".to_string()));
        }
    }
    if wait_uia_focus_editable_bool(150) {
        return Some((box_rc.0, box_rc.1, "inline:caret:wechat-geo-box".to_string()));
    }
    None
}

/// 行内分级回退（与主窗同 ladder，刻意跳过 LAST_ANCHOR——
/// 跨应用串味就是这么来的，上个应用的旧点在新应用里复活）。
/// T1 点击 → T2 窗内鼠标 → T3 前台窗几何 → T4 本屏工作区中心。
#[cfg(windows)]
fn inline_fallback_anchor(why: &str) -> (i32, i32, String) {
    // 点框落点优先（同主窗 fallback 顺序）：打字前必然先点输入框聚焦。
    if let Some(((x, y), tag)) = click_point_anchor() {
        return (x, y, format!("{why}>{tag}"));
    }
    // 鼠标必须在前台窗内，否则打字时鼠标停在别处会把小窗拽飞。
    if let Some((x, y)) = cursor_screen_point() {
        if caret_point_usable(x + 8, y + 20, fg_rect(), false) {
            let a = (x + 8, y + 20);
            return (a.0, a.1, format!("{why}>cursor-in-fg"));
        }
    }
    if let Some((x, y)) = fg_window_anchor() {
        return (x, y, format!("{why}>fg"));
    }
    let (cx, cy) = work_center_foreground();
    (cx, cy, format!("{why}>work-center"))
}

#[cfg(target_os = "macos")]
pub fn resolve_popup_anchor(_mode: &str) -> (i32, i32, String) {
    crate::mac_win::mouse_anchor()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn resolve_popup_anchor(_mode: &str) -> (i32, i32, String) {
    (0, 0, "unsupported".to_string())
}

/// macOS 光标高（pt）：锚点只带一个点，卡片翻到光标下方时要知道行高。
#[cfg(target_os = "macos")]
static MAC_CARET_H: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(18);

/// macOS：AX 焦点元素的插入点（CG 坐标：x = 光标左缘，y = 光标顶边）。
/// 拿不到插入点（自绘控件 / 部分 Electron）退到输入框左上；焦点不是输入框 → unfocused。
#[cfg(target_os = "macos")]
pub fn resolve_inline_anchor() -> (i32, i32, String) {
    use std::sync::atomic::Ordering;
    let Some(e) = crate::mac_ax::focused_element() else {
        return (0, 0, "inline:unfocused".to_string());
    };
    if e.pid() as u32 == std::process::id() {
        return (0, 0, "inline:unfocused".to_string());
    }
    if let Some((x, y, _w, h)) = crate::mac_ax::caret_rect(&e) {
        MAC_CARET_H.store(h.round().clamp(8.0, 64.0) as i32, Ordering::SeqCst);
        return (x.round() as i32, y.round() as i32, "inline:caret:ax".to_string());
    }
    if !crate::mac_ax::is_text_input(&e) {
        return (0, 0, "inline:unfocused".to_string());
    }
    match e.frame() {
        // 单行框：贴框左缘、取框高当行高；多行区域（编辑器正文）没有可信落点，跟鼠标。
        Some((x, y, _w, h)) if h <= 48.0 => {
            MAC_CARET_H.store(h.round().max(8.0) as i32, Ordering::SeqCst);
            (x.round() as i32 + 6, y.round() as i32, "inline:field".to_string())
        }
        _ => {
            let (cx, cy) = crate::mac_win::cursor_pos();
            let cg_y = (crate::mac_ax::main_screen_height() - cy as f64).round() as i32;
            MAC_CARET_H.store(18, Ordering::SeqCst);
            (cx, cg_y, "inline:mouse".to_string())
        }
    }
}

#[cfg(target_os = "macos")]
fn mac_caret_h() -> f64 {
    MAC_CARET_H.load(std::sync::atomic::Ordering::SeqCst) as f64
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn resolve_inline_anchor() -> (i32, i32, String) {
    (0, 0, "unsupported".to_string())
}

/// 定位诊断行：追加到 exe 旁 `Data/pos_debug.log`（>512KB 轮转一次）。
/// 呼出定位专用，不受 CLIPX_DEBUG 开关影响，方便对照错位分支。
#[cfg(windows)]
pub fn append_pos_log(line: &str) {
    write_data_log("pos_debug.log", line);
}

/// 日志超过 `max_bytes` 时轮转成同名 `.old.log`；旧轮转文件直接覆盖。
/// 返回是否发生了轮转。失败一律忽略（日志不能反过来影响主流程）。
pub fn rotate_file_if_oversized(path: &std::path::Path, max_bytes: u64) -> bool {
    let oversized = std::fs::metadata(path)
        .map(|m| m.len() > max_bytes)
        .unwrap_or(false);
    if !oversized {
        return false;
    }
    let old = path.with_extension("old.log");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(path, old).is_ok()
}

/// 通用诊断日志：exe 旁 `Data/{file}`（>512KB 轮转一次），失败一律忽略。
/// 须设环境变量 `CLIPX_DEBUG=1` 才写盘（钩子心跳默认关闭，避免日用刷盘）。
#[cfg(windows)]
pub fn append_debug_log(file: &str, line: &str) {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    let enabled = *ON.get_or_init(|| {
        std::env::var("CLIPX_DEBUG")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
    });
    if !enabled {
        return;
    }
    write_data_log(file, line);
}

#[cfg(windows)]
/// 无条件落盘（不受 `CLIPX_DEBUG` 门控）。迁移收尾这类一次性低频动作必须
/// 恒留痕——出问题时用户不会去设调试变量，事后也无从复现。
pub fn write_data_log(file: &str, line: &str) {
    use std::io::Write as _;
    let mut path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    path.push("Data");
    let _ = std::fs::create_dir_all(&path);
    path.push(file);
    rotate_file_if_oversized(&path, 512 * 1024);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "[{ts}] {line}");
    }
}

/// macOS 诊断日志：写入实际数据目录（`.app` 内运行时为 Application Support/clipx），
/// 仅 `CLIPX_DEBUG=1` 时落盘。
#[cfg(target_os = "macos")]
pub fn append_debug_log(file: &str, line: &str) {
    use std::io::Write as _;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ON.get_or_init(|| {
        std::env::var("CLIPX_DEBUG")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
    });
    if !enabled {
        return;
    }
    let Ok(mut path) = crate::default_data_dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&path);
    path.push(file);
    rotate_file_if_oversized(&path, 512 * 1024);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "[{ts}] {line}");
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn append_debug_log(_file: &str, _line: &str) {}

/// 非 Windows 存根：`write_data_log` 的 Windows 版写 exe 旁 `Data/`，
/// 而迁移收尾（`legacy_wpf`）本身只在 Windows 存在，这里保持同名空实现即可。
///
/// **不能省**：省了会让 `legacy_wpf::log()`（跨平台 `pub fn`）在 ubuntu/macos 的
/// test job 上报 `E0425: cannot find function write_data_log` —— 2026-09-22 就红了两轮
/// （本机 `cargo check` 是 Windows target，看不见）。同目录的 `append_debug_log`/
/// `resolve_popup_anchor`/`fg_debug` 都早有 `not(windows)` 存根，这个当初漏了。
#[cfg(not(windows))]
pub fn write_data_log(_file: &str, _line: &str) {
    // mac 上行内补全诊断按设置页说明走 CLIPX_DEBUG 门控。
    #[cfg(target_os = "macos")]
    if _file == "inline_focus.log" {
        append_debug_log(_file, _line);
    }
}

#[cfg(not(windows))]
pub fn fg_debug() -> String {
    String::new()
}

/// 前台窗快照：hwnd/类名/pid/进程名/矩形（错位时判断 UIA 是不是看错了窗）。
#[cfg(windows)]
pub fn fg_debug() -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    };
    unsafe {
        let fg = GetForegroundWindow();
        let hwnd = fg.0 as isize;
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let mut cls = [0u16; 256];
        let n = GetClassNameW(fg, &mut cls);
        let class = String::from_utf16_lossy(&cls[..(n as usize).min(cls.len())]);
        let mut exe = format!("pid:{pid}");
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
            {
                let full = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
                exe = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
            }
            let _ = windows::Win32::Foundation::CloseHandle(h);
        }
        let mut rc = windows::Win32::Foundation::RECT::default();
        let rect = if GetWindowRect(fg, &mut rc).is_ok() {
            format!("({},{},{},{})", rc.left, rc.top, rc.right, rc.bottom)
        } else {
            "?".to_string()
        };
        format!("fg=0x{hwnd:X} cls={class} exe={exe} fgrect={rect}")
    }
}

/// 不碰窗口、纯按锚点算出的工作区/DPI/终矩形（与 `place_in_work` 同源，逻辑线程可记）。
#[cfg(windows)]
pub fn placement_debug(logical_w: f32, logical_h: f32, x: i32, y: i32) -> String {
    let (work, (sx, sy)) = monitor_work_and_dpi(x, y);
    let (px, py, pw, ph) = popup_rect(x, y, logical_w, logical_h, sx, sy, work);
    format!(
        "anchor=({x},{y}) work=({},{},{},{}) dpi={sx:.2}/{sy:.2} rect=({px},{py},{pw}x{ph})",
        work.0, work.1, work.2, work.3
    )
}




/// GPUI 主弹窗用同一套锚点矩形。调用方已经拿到 HWND。
/// 最后一次弹窗中心（物理像素）：弹窗收起后，设置/密码库窗仍要落在它那块屏上。
static LAST_POPUP_CENTER: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

/// 某点所在显示器的缩放（ghost 字号/行高按它换算）。
pub fn dpi_scale_at(x: i32, y: i32) -> f32 {
    let (_, (sx, _)) = monitor_work_and_dpi(x, y);
    sx as f32
}

pub fn last_popup_center() -> Option<(i32, i32)> {
    LAST_POPUP_CENTER.lock().ok().and_then(|g| *g)
}

#[cfg(windows)]
pub fn place_hwnd(raw: isize, logical_w: f32, logical_h: f32, x: i32, y: i32) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE};
    let (work, (sx, sy)) = monitor_work_and_dpi(x, y);
    let (x, y, pw, ph) = popup_rect(x, y, logical_w, logical_h, sx, sy, work);
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            pw.max(1),
            ph.max(1),
            SWP_NOACTIVATE,
        );
    }
    crate::mouse_hook::POPUP_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = LAST_POPUP_CENTER.lock() {
        *g = Some((x + pw / 2, y + ph / 2));
    }
}

/// 只改尺寸，不动已拖过的位置。预览展开这种刷新走这里。
#[cfg(windows)]
pub fn resize_hwnd(raw: isize, logical_w: f32, logical_h: f32) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    };
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let (_, (sx, sy)) = monitor_work_and_dpi(rc.left, rc.top);
        let pw = ((logical_w as f64 * sx).round() as i32).max(1);
        let ph = ((logical_h as f64 * sy).round() as i32).max(1);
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
    crate::mouse_hook::POPUP_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "macos")]
pub fn place_hwnd(raw: isize, logical_w: f32, logical_h: f32, x: i32, y: i32) {
    crate::mac_win::place(raw, logical_w, logical_h, x, y);
    crate::mouse_hook::POPUP_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = LAST_POPUP_CENTER.lock() {
        *g = Some((x + (logical_w as i32) / 2, y - (logical_h as i32) / 2));
    }
}

#[cfg(target_os = "macos")]
pub fn resize_hwnd(raw: isize, logical_w: f32, logical_h: f32) {
    crate::mac_win::resize(raw, logical_w, logical_h);
    crate::mouse_hook::POPUP_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn place_hwnd(_raw: isize, _logical_w: f32, _logical_h: f32, _x: i32, _y: i32) {}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn resize_hwnd(_raw: isize, _logical_w: f32, _logical_h: f32) {}

/// 启动时预热 UIA，避免第一次从 Word/Chromium 呼出时冷启动超时落到鼠标。
pub fn warmup_caret_uia() {
    #[cfg(windows)]
    {
        let _ = std::thread::Builder::new()
            .name("clipx-uia-warmup".into())
            .spawn(|| {
                let _ = uia_caret_point();
            });
    }
}

#[cfg(windows)]
fn cursor_screen_point() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).ok()?;
        let p = (pt.x, pt.y);
        remember_cursor(p);
        Some(p)
    }
}

#[cfg(windows)]
static LAST_CURSOR: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);
#[cfg(windows)]
static LAST_ANCHOR: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);
#[cfg(windows)]
static LAST_ANCHOR_AT: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

#[cfg(windows)]
fn remember_cursor(pt: (i32, i32)) {
    if let Ok(mut g) = LAST_CURSOR.lock() {
        *g = Some(pt);
    }
}

#[cfg(windows)]
fn remember_anchor(pt: (i32, i32)) {
    if let Ok(mut g) = LAST_ANCHOR.lock() {
        *g = Some(pt);
    }
    if let Ok(mut g) = LAST_ANCHOR_AT.lock() {
        *g = Some(std::time::Instant::now());
    }
}

/// 上次成功锚点：只认 60 秒内、同显示器的——跨屏旧点和跨应用串味都从这里来。
#[cfg(windows)]
fn last_anchor_same_monitor() -> Option<(i32, i32)> {
    let anchor = LAST_ANCHOR.lock().ok().and_then(|g| *g)?;
    let at = LAST_ANCHOR_AT.lock().ok().and_then(|g| *g)?;
    if at.elapsed().as_secs() > 60 {
        write_data_log("inline_focus.log", "last-anchor reject: stale");
        return None;
    }
    let ref_pt = fg_rect()
        .map(|(l, t, r, b)| ((l + r) / 2, (t + b) / 2))
        .or_else(|| LAST_CURSOR.lock().ok().and_then(|g| *g));
    match ref_pt {
        Some(rp) if !same_monitor(anchor, rp) => {
            write_data_log("inline_focus.log", "last-anchor reject: other-monitor");
            None
        }
        _ => Some(anchor),
    }
}

/// 两点是否在同一显示器上（记忆点防跨屏复活的判据）。
#[cfg(windows)]
fn same_monitor(a: (i32, i32), b: (i32, i32)) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    unsafe {
        let ma = MonitorFromPoint(POINT { x: a.0, y: a.1 }, MONITOR_DEFAULTTONEAREST);
        let mb = MonitorFromPoint(POINT { x: b.0, y: b.1 }, MONITOR_DEFAULTTONEAREST);
        !ma.0.is_null() && ma.0 == mb.0
    }
}

/// 当前屏工作区中心：按前台窗中心 → 上次鼠标 → (1,1) 的顺序定屏，
/// 再取该屏工作区中心。绝不用写死的 (1,1) 主屏点——副屏兜底会弹到主屏去。
#[cfg(windows)]
fn work_center_foreground() -> (i32, i32) {
    let pt = fg_rect()
        .map(|(l, t, r, b)| ((l + r) / 2, (t + b) / 2))
        .or_else(|| LAST_CURSOR.lock().ok().and_then(|g| *g))
        .unwrap_or((1, 1));
    let (work, _) = monitor_work_and_dpi(pt.0, pt.1);
    (
        work.0 + (work.2 - work.0).max(0) / 2,
        work.1 + (work.3 - work.1).max(0) / 2,
    )
}

/// 前台窗矩形（物理像素）。ghost 用「点击是否落在窗口下 40%（输入区）」。
#[cfg(windows)]
pub fn foreground_rect() -> Option<(i32, i32, i32, i32)> {
    fg_rect()
}

#[cfg(not(windows))]
pub fn foreground_rect() -> Option<(i32, i32, i32, i32)> {
    None
}

/// 前台窗客户区（屏幕物理像素）。微信主窗的输入框布局按客户区量：
/// 文字起点 = 客户区左 + 435*scale，首行顶 = 客户区底 - 135*scale。
#[cfg(windows)]
pub fn foreground_client_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetClientRect(fg, &mut rc).ok()?;
        let mut p0 = POINT { x: rc.left, y: rc.top };
        let mut p1 = POINT { x: rc.right, y: rc.bottom };
        if !ClientToScreen(fg, &mut p0).as_bool() {
            return None;
        }
        let _ = ClientToScreen(fg, &mut p1);
        Some((p0.x, p0.y, p1.x, p1.y))
    }
}

#[cfg(not(windows))]
pub fn foreground_client_rect() -> Option<(i32, i32, i32, i32)> {
    None
}

/// 弹窗同款 UIA caret 点（caret 底边中点/左缘），微信这类矩形校验不通过的
/// 宿主走这条。慢（~50-150ms），只由 ghost worker 调用。
#[cfg(windows)]
pub fn uia_caret_point_now() -> (Option<(i32, i32)>, String) {
    uia_caret_point()
}

#[cfg(not(windows))]
pub fn uia_caret_point_now() -> (Option<(i32, i32)>, String) {
    (None, "non-windows".to_string())
}

/// 无 caret API 的宿主（Qt 自绘）的 ghost 插入点：上次点进输入框的真实落点。
/// 只校验同一前台窗 + 非自家窗 + 落在前台窗内；age 放宽到 180s —— 打字前
/// 点一下输入框后往往会停顿，60s 会把有效锚点误杀。
#[cfg(windows)]
pub fn last_click_origin() -> Option<(i32, i32)> {
    let (fg, x, y, age) = crate::mouse_hook::last_click_anchor()?;
    if age > std::time::Duration::from_secs(180) {
        write_data_log("inline_focus.log", "click-origin reject: stale");
        return None;
    }
    if fg != foreground_hwnd() {
        write_data_log("inline_focus.log", "click-origin reject: fg-mismatch");
        return None;
    }
    if window_is_own_process(fg) {
        return None;
    }
    if !caret_point_usable(x, y, fg_rect(), false) {
        write_data_log("inline_focus.log", "click-origin reject: unusable");
        return None;
    }
    Some((x, y))
}

#[cfg(not(windows))]
pub fn last_click_origin() -> Option<(i32, i32)> {
    None
}

/// 上次点进输入框的落点（鼠标钩子在左键抬起时记的）：caret 全 miss 的宿主
/// （Qt 自绘之类）只能靠这个猜插入点。三个门限缺一不可：
/// 同一前台窗口（切窗口即作废，防串味）、60 秒内（防 stale）、
/// 非自家窗口（点自家弹窗不算数）、落在当前前台窗几何内。
#[cfg(windows)]
fn click_point_anchor() -> Option<((i32, i32), &'static str)> {
    let (fg, x, y, age) = crate::mouse_hook::last_click_anchor()?;
    if age > std::time::Duration::from_secs(60) {
        write_data_log("inline_focus.log", "click-point reject: stale");
        return None;
    }
    if fg != foreground_hwnd() {
        write_data_log(
            "inline_focus.log",
            &format!("click-point reject: fg-mismatch click_fg={fg}"),
        );
        return None;
    }
    if window_is_own_process(fg) {
        return None;
    }
    if !caret_point_usable(x, y, fg_rect(), false) {
        write_data_log("inline_focus.log", "click-point reject: unusable");
        return None;
    }
    // +8 贴齐 caret 锚点语义（弹窗从插入点下方起排）。
    Some(((x, y + 8), "click-point"))
}

/// 钥匙按钮降级落点：点击行 Y（真实）+ 点击窗缘 X（真实）。
/// 普通窗贴**窗内**右缘（用户原话：放软件窗口边上就行，别飞出去）；
/// 窄窗（QQEdit 密码窗这类不足 200px 的）贴窗外右，免盖输入区。
/// X 必须取点击窗自己的右缘——焦点 flux 时当前前台窗可能根本不是点的那个窗
///（用当前窗取 X 会飞到另一个窗的边上去，2026-11-05 右下角血案）。
#[cfg(windows)]
pub fn key_fallback_anchor() -> Option<(i32, i32)> {
    let (fg, _x, y, age) = crate::mouse_hook::last_click_anchor()?;
    if age > std::time::Duration::from_secs(60) {
        return None;
    }
    // 同 fresh_click_in_fg 的门（同应用/非自家），只差窗内校验：
    // 这里 Y 取点击行，X 取点击窗右缘，本来就是一对，不另校验。
    let cur = foreground_hwnd();
    if window_is_own_process(fg) || window_is_own_process(cur) {
        return None;
    }
    let a = exe_base_of(fg);
    let b = exe_base_of(cur);
    if a.is_empty() || a != b {
        return None;
    }
    let rc = window_rect_of(fg)?;
    let (l, _t, r, _b) = (rc.0, rc.1, rc.0 + rc.2, rc.1 + rc.3);
    if !(y >= _t && y < _b) {
        return None;
    }
    // 窄窗（QQEdit 密码窗这类不足 200px 的）贴窗外右，免盖输入区；
    // 普通窗贴窗内右缘（36px 裸 glyph，-42）。
    if r - l < 200 {
        Some((r + 6, y - 18))
    } else {
        Some((r - 42, y - 18))
    }
}

/// 钥匙按钮落位总入口（Chromium 混合 DPI 下 UIA 矩形整体偏移且不稳定，
/// QQ 上各样本偏几百像素、互相不一致，没法做固定校准）：
/// - UIA 锚点在屏内 + 与新鲜点击同行（|dy|<50）且在点击右侧附近 → UIA
///   （右缘对齐，不挡字）`uia`
/// - 否则有新鲜点击 → 点击行 + 窗缘（全真实坐标）`clk-far` / `clk-fb`
/// - 否则 → UIA 钳制（最后防线）`uia-clamped`
/// 返回（坐标，来源）。调用方只管落位与记日志。
#[cfg(windows)]
pub fn resolve_key_anchor(
    uia_x: i32,
    uia_y: i32,
    logical_w: f32,
    logical_h: f32,
) -> ((i32, i32), &'static str) {
    let (cx, cy) = clamp_to_work(uia_x, uia_y, logical_w, logical_h);
    let uia_ok = (cx, cy) == (uia_x, uia_y);
    let click = fresh_click_in_fg();
    if uia_ok {
        if let Some((kx, ky)) = click {
            // 同行校验：宽行左端点击不受影响（dy 小即过）；偏移幽灵必然换行。
            if (uia_y - ky).abs() < 50 && uia_x > kx - 200 {
                return ((uia_x, uia_y), "uia");
            }
            if let Some(p) = key_fallback_anchor() {
                let (px, py) = clamp_to_work(p.0, p.1, logical_w, logical_h);
                append_debug_log(
                    "vaultkey_watch.log",
                    &format!("key-anchor clk-far uia={uia_x},{uia_y} click={kx},{ky}"),
                );
                return ((px, py), "clk-far");
            }
        } else {
            return ((uia_x, uia_y), "uia");
        }
        return ((uia_x, uia_y), "uia");
    }
    if key_fallback_anchor().is_some() {
        // UIA 越界：点击行 + 窗缘（全真实坐标）。
        if let Some(p) = key_fallback_anchor() {
            let (px, py) = clamp_to_work(p.0, p.1, logical_w, logical_h);
            append_debug_log(
                "vaultkey_watch.log",
                &format!("key-anchor clk-fb uia={uia_x},{uia_y}"),
            );
            return ((px, py), "clk-fb");
        }
    }
    ((cx, cy), "uia-clamped")
}

/// 新鲜点击（同应用/60s/窗内/非自家），返回真实物理坐标。
/// UIA 桥偏移时唯一可信的定位源。
/// "同应用"按进程判，不按 HWND：瞬态窗（QQEdit）与主窗 HWND 不同但进程相同，
/// 按 HWND 相等判会永远失配（2026-11-05 QQ 登录血案）。
/// "窗内"按点击窗自己的矩形判（不能按当前前台窗：点主窗、当前 QQEdit 时，
/// 点必然落在 QQEdit 小框外——那正是要排除的误杀）。
#[cfg(windows)]
fn fresh_click_in_fg() -> Option<(i32, i32)> {
    let (fg, x, y, age) = crate::mouse_hook::last_click_anchor()?;
    if age > std::time::Duration::from_secs(60) {
        return None;
    }
    let cur = foreground_hwnd();
    if window_is_own_process(fg) || window_is_own_process(cur) {
        return None;
    }
    let a = exe_base_of(fg);
    let b = exe_base_of(cur);
    if a.is_empty() || a != b {
        return None;
    }
    let rc = window_rect_of(fg)?;
    if !(x >= rc.0 && x < rc.0 + rc.2 && y >= rc.1 && y < rc.1 + rc.3) {
        return None;
    }
    Some((x, y))
}

#[cfg(not(windows))]
pub fn resolve_key_anchor(
    uia_x: i32,
    uia_y: i32,
    _logical_w: f32,
    _logical_h: f32,
) -> ((i32, i32), &'static str) {
    ((uia_x, uia_y), "uia")
}

#[cfg(not(windows))]
fn click_point_anchor() -> Option<((i32, i32), &'static str)> {
    None
}

/// 全应用统一分级回退（真光标拿不到时）：
/// T1 框内/窗内点击 → T2 窗内鼠标（窗外不认） → T3 前台窗几何 →
/// T4 同屏 60s 记忆点 → T5 本屏工作区中心。
/// 绝不返回 (0,0)（主屏左上）；绝不跨屏（记忆点/中心点都按当前屏取）。
#[cfg(windows)]
fn fallback_anchor(why: &str) -> (i32, i32, String) {
    // T1 点框落点：用户必然先点输入框聚焦再打字，落点即插入点；
    // 只认同一前台窗口 + 60 秒内的新鲜点击，换窗口/隔太久就作废。
    if let Some(((x, y), tag)) = click_point_anchor() {
        return (x, y, format!("{why}>{tag}"));
    }
    // T2 鼠标：必须在前台窗内——鼠标停在别屏/别窗时跟过去就是错位。
    // stale 的 LAST_CURSOR 不再单独用：读不到新鲜鼠标就往下走。
    if let Some((x, y)) = cursor_screen_point() {
        if caret_point_usable(x + 8, y + 20, fg_rect(), false) {
            return (x + 8, y + 20, format!("{why}>cursor-in-fg"));
        }
        write_data_log("inline_focus.log", "cursor reject: outside-fg");
    }
    // T3 前台窗几何（高窗偏下：输入区一般在底部）。
    if let Some((x, y)) = fg_window_anchor() {
        return (x, y, format!("{why}>fg"));
    }
    // T4 上次成功锚点：同显示器 + 60 秒内，防跨屏/跨应用串味。
    if let Some((x, y)) = last_anchor_same_monitor() {
        return (x, y, format!("{why}>last-anchor"));
    }
    // T5 本屏工作区中心。
    let (cx, cy) = work_center_foreground();
    (cx, cy, format!("{why}>work-center"))
}

#[cfg(windows)]
fn recover_from_bad_caret(why: &str) -> (i32, i32, String) {
    let fg = fg_rect();
    if let Some((x, y)) = cursor_screen_point() {
        if fg.map(|f| point_in_fg(x, y, f)).unwrap_or(false) {
            let a = (x + 8, y + 20);
            remember_anchor(a);
            return (a.0, a.1, format!("{why}>cursor-in-fg"));
        }
    }
    // 窗外鼠标不再直接用：进统一分级回退（点击 → 窗几何 → 记忆点 → 本屏中心）。
    fallback_anchor(why)
}

#[cfg(windows)]
fn fg_window_anchor() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetWindowRect(fg, &mut rc).ok()?;
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 {
            return None;
        }
        // 大窗锚在下部（微信输入区），不要 left+24/top+48 那就是标题栏左上。
        let x = rc.left + w / 3;
        let y = if h > 240 {
            rc.top + h * 4 / 5
        } else {
            rc.top + h / 2
        };
        Some((x, y))
    }
}

#[cfg(windows)]
fn fg_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetWindowRect(fg, &mut rc).ok()?;
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return None;
        }
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

/// 任意窗口所属进程的 exe 基名小写（无 `.exe`；失败即空串）。
/// 点击锚点的"同应用"判定用：瞬态窗（QQEdit）与主窗 HWND 不同但进程相同，
/// 按 HWND 相等判会永远失配。
#[cfg(windows)]
pub fn exe_base_of(hwnd: isize) -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return String::new();
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        if pid == 0 || pid == windows::Win32::System::Threading::GetCurrentProcessId() {
            return String::new();
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            let full = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
            let base = full.rsplit(['\\', '/']).next().unwrap_or("");
            let lower = base.to_lowercase();
            lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
        } else {
            String::new()
        };
        let _ = windows::Win32::Foundation::CloseHandle(h);
        name
    }
}

#[cfg(not(windows))]
pub fn exe_base_of(_hwnd: isize) -> String {
    String::new()
}

/// 前台窗口所属进程的 exe **文件名**（含 `.exe` 后缀，如 "Weixin.exe"）。
/// 名字曾叫 `fg_exe_stem`——但实现从没去掉过后缀，2026-09-21 的微信特判
/// 就是被这个误导按「stem」精确比较 `== "weixin"` 坑死的，故改名正名。
#[cfg(windows)]
fn fg_exe_name() -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            let full = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
            full.rsplit(['\\', '/'])
                .next()
                .unwrap_or(&full)
                .to_string()
        } else {
            String::new()
        };
        let _ = windows::Win32::Foundation::CloseHandle(h);
        name
    }
}

/// 前台是否微信**主进程**（Weixin.exe / 旧版 WeChat.exe）。
/// 不用 `is_wechat_token`：它会把 WeChatAppEx.exe（小程序/内置浏览器）也算进来，
/// 而那类窗口输入框不固定在底部，几何猜输入区会错位。
/// exe 文件名是否微信**主进程**（Weixin.exe / 旧版 WeChat.exe）。
/// 后缀归一化后精确比较，不用 token 匹配：`WeChatAppEx.exe`（小程序/内置浏览器）
/// 的输入框不固定在底部，几何猜输入区会错位，必须排除。
fn exe_matches_wechat(name: &str) -> bool {
    clipx_host::quirks::AppQuirks::for_exe(name).wechat_main
}

#[cfg(windows)]
fn is_wechat_fg() -> bool {
    exe_matches_wechat(&fg_exe_name())
}

/// 企业微信（WXWork.exe，32 位）：主聊天窗输入框没有可用的 UIA 编辑元素，
/// 但注入的 32 位 TSF 信标（ITfContextView::GetTextExt）可以读到真实插入点；
/// 不再用窗口几何或最近点击点估算输入框位置。
#[cfg(windows)]
fn is_wework_fg() -> bool {
    clipx_host::quirks::AppQuirks::for_exe(&fg_exe_name()).wework
}

/// 企业微信主聊天窗类名：主聊天输入框所在窗口。
/// 企业微信开发者中心等内置页是独立的 `WXworkWindow`（注意不是 WeWorkWindow），
/// 不走主聊天窗的 TSF-only 行内定位，继续由通用链路把关。
pub fn wework_is_main_chat_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("WeWorkWindow")
}

#[cfg(windows)]
pub(crate) fn is_wework_main_chat_fg() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let cls = hwnd_class_name(unsafe { GetForegroundWindow() });
    wework_is_main_chat_class(&cls)
}

/// 前台是否开始菜单/搜索等 Shell 层（WPF `IsShellForegroundWindow`）。
///
/// 这些进程的窗口是「全屏浮层 + 居中面板」，我们的弹窗若跟光标/输入框放置会被
/// 它盖住（Win11 下 Shell 处于更高 Z 带，用户态 TOPMOST 也压不过）。检测到就
/// 退到工作区左上角固定位（对齐 WPF `PositionPopupFixedShellWorkArea`），
/// 把重叠面积降到最低。
///
/// 专门宿主进程直接命中；explorer.exe 需再看类名 —— 只认 WinUI CoreWindow
/// （任务栏搜索等），**不能**把 CabinetWClass/ExploreWClass 文件窗口误判成 Shell。
#[cfg(windows)]
pub(crate) fn is_shell_foreground() -> bool {
    if SHELL_DEMO_FORCE.load(Ordering::SeqCst) {
        return true;
    }
    let exe = fg_exe_name().to_ascii_lowercase();
    let stem = exe.strip_suffix(".exe").unwrap_or(exe.as_str());
    if is_dedicated_shell_host(stem) {
        return true;
    }
    if stem == "explorer" {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let fg = unsafe { GetForegroundWindow() };
        return hwnd_class_name(fg).eq_ignore_ascii_case("Windows.UI.Core.CoreWindow");
    }
    false
}

/// 纯逻辑：Shell 宿主进程名（不含 .exe）。可单测。实现见 `clipx_host::quirks`。
fn is_dedicated_shell_host(stem: &str) -> bool {
    clipx_host::quirks::is_dedicated_shell_host(stem)
}

/// Shell 前台时的固定锚点：当前显示器工作区左上 + 16px（WPF margin）。
/// 取光标所在屏；无光标信息则退回主屏工作区原点。
#[cfg(windows)]
fn shell_corner_anchor() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let (cx, cy) = unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    };
    let (work, _) = monitor_work_and_dpi(cx, cy);
    Some((work.0 + SHELL_MARGIN, work.1 + SHELL_MARGIN))
}

/// Chromium / Electron 宿主窗（WorkBuddy、VS Code、网页壳）。实现见 `clipx_host::quirks`。
pub fn is_chromium_token(s: &str) -> bool {
    clipx_host::quirks::is_chromium_token(s)
}

#[cfg(windows)]
fn hwnd_class_name(hwnd: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])
    }
}

#[cfg(windows)]
fn is_chromium_fg() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { is_chromium_token(&hwnd_class_name(GetForegroundWindow())) }
}

/// Firefox/zen 等 Gecko 宿主的顶层窗口类。
///
/// 这类程序走 TSF，外部 IMM composition 经常读不到；但跨线程 `ImmGetContext`
/// /`ImmReleaseContext` 与 caret 查询又可能干扰其组字状态，需要单独走保守路径。
fn is_mozilla_window_class(class: &str) -> bool {
    class
        .to_ascii_lowercase()
        .contains("mozillawindowclass")
}

#[cfg(windows)]
pub fn is_mozilla_fg() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { is_mozilla_window_class(&hwnd_class_name(GetForegroundWindow())) }
}

#[cfg(not(windows))]
pub fn is_mozilla_fg() -> bool {
    false
}

#[cfg(windows)]
unsafe extern "system" fn push_render_widget(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<windows::Win32::Foundation::HWND>) };
    if hwnd_class_name(hwnd).contains("Chrome_RenderWidgetHostHWND") {
        out.push(hwnd);
    }
    windows::Win32::Foundation::BOOL(1)
}

#[cfg(windows)]
fn chromium_render_hwnds() -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetForegroundWindow};
    unsafe {
        let fg = GetForegroundWindow();
        let mut hwnds: Vec<HWND> = Vec::new();
        if !fg.0.is_null() {
            hwnds.push(fg);
            let _ = EnumChildWindows(
                Some(fg),
                Some(push_render_widget),
                LPARAM(&mut hwnds as *mut Vec<HWND> as isize),
            );
        }
        hwnds
    }
}

#[cfg(windows)]
struct CaretCache {
    hwnd: isize,
    x: i32,
    y: i32,
    at: std::time::Instant,
    /// 写入时的前台窗口矩形。窗口被拖动时按 delta 换算缓存坐标；
    /// 尺寸大改说明换了窗口/换了布局，缓存直接作废。
    fg: Option<(i32, i32, i32, i32)>,
}

#[cfg(windows)]
static CARET_CACHE: std::sync::Mutex<Option<CaretCache>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn cache_caret(hwnd: isize, pt: (i32, i32)) {
    if let Ok(mut g) = CARET_CACHE.lock() {
        *g = Some(CaretCache {
            hwnd,
            x: pt.0,
            y: pt.1,
            at: std::time::Instant::now(),
            fg: fg_rect(),
        });
    }
}

/// 呼出瞬间的快速定位：30 秒内同一前台窗口，直接复用上次算好的插入点。
///
/// 完整链路是 `beacon(400ms 超时) → imm → gui → attached → msaa → ime → uia(400ms)`
/// 的串行探测。企业微信（32 位 CEF 宿主）实测要走满 **1.9 秒**才出结果
/// （pos 日志：`measure: TIMEOUT` 之后 1922ms 才有下一次 `measure_fg`）。
/// 而用户按热键呼出时，窗口和输入框几乎不会变 —— 继续串行探测纯属浪费。
///
/// 窗口被拖动时按 delta 平移缓存坐标（输入框相对窗口的位置不变，所以平移是对的）；
/// 尺寸变化超过阈值说明换了窗口或布局，缓存作废、走完整链路。
#[cfg(windows)]
fn cached_caret_fast(hwnd: isize, now_fg: Option<(i32, i32, i32, i32)>) -> Option<(i32, i32)> {
    let g = CARET_CACHE.lock().ok()?;
    let c = g.as_ref()?;
    if c.hwnd != hwnd || c.at.elapsed() > std::time::Duration::from_secs(30) {
        return None;
    }
    match (c.fg, now_fg) {
        (Some(old), Some(new)) => {
            if (new.2 - old.2).abs() > 120 || (new.3 - old.3).abs() > 120 {
                return None;
            }
            Some((c.x + (new.0 - old.0), c.y + (new.1 - old.1)))
        }
        // 拿不到窗口矩形时按原样用：同 hwnd + 30s 已经足够强。
        _ => Some((c.x, c.y)),
    }
}

#[cfg(windows)]
fn cached_caret(hwnd: isize) -> Option<(i32, i32)> {
    let g = CARET_CACHE.lock().ok()?;
    let c = g.as_ref()?;
    if c.hwnd != hwnd || c.at.elapsed() > std::time::Duration::from_secs(30) {
        return None;
    }
    Some((c.x, c.y))
}

/// MSAA `OBJID_CARET`：Chromium 把插入符暴露成独立 accessible，不依赖 IMM。
#[cfg(windows)]
fn msaa_caret_on(hwnd: windows::Win32::Foundation::HWND) -> Option<(i32, i32)> {
    use windows::core::{Interface, Type};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
    use windows::Win32::UI::WindowsAndMessaging::OBJID_CARET;
    unsafe {
        if hwnd.0.is_null() {
            return None;
        }
        let mut raw: *mut core::ffi::c_void = core::ptr::null_mut();
        AccessibleObjectFromWindow(
            hwnd,
            OBJID_CARET.0 as u32,
            &IAccessible::IID,
            &mut raw,
        )
        .ok()?;
        if raw.is_null() {
            return None;
        }
        let acc: IAccessible = Type::from_abi(raw).ok()?;
        let child = VARIANT::from(0i32);
        if let Ok(role) = acc.get_accRole(&child) {
            if let Ok(v) = i32::try_from(&role) {
                if v != windows::Win32::UI::Accessibility::ROLE_SYSTEM_CARET as i32 {
                    return None;
                }
            }
        }
        let mut x = 0i32;
        let mut y = 0i32;
        let mut w = 0i32;
        let mut h = 0i32;
        acc.accLocation(&mut x, &mut y, &mut w, &mut h, &child)
            .ok()?;
        if !uia_rect_is_caret_sized(w as f64, h as f64) {
            return None;
        }
        let pt = (x, y + h);
        if pt.0 == 0 && pt.1 == 0 {
            return None;
        }
        Some(pt)
    }
}

#[cfg(windows)]
fn msaa_caret_point() -> Option<(i32, i32)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    unsafe {
        let fg = GetForegroundWindow();
        let mut hwnds = chromium_render_hwnds();
        let tid = GetWindowThreadProcessId(fg, None);
        if tid != 0 {
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if GetGUIThreadInfo(tid, &mut info).is_ok() && !info.hwndCaret.0.is_null() {
                hwnds.insert(0, info.hwndCaret);
            }
        }
        for hwnd in hwnds {
            if let Some(pt) = msaa_caret_on(hwnd) {
                return Some(pt);
            }
        }
        None
    }
}

/// `IMR_QUERYCHARPOSITION`：IME 跟光标用的官方查询，Electron 在渲染窗上会答。
#[cfg(windows)]
fn ime_query_char_point() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::Input::Ime::{IMECHARPOSITION, IMR_QUERYCHARPOSITION};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, WM_IME_REQUEST, SMTO_ABORTIFHUNG,
    };
    let fg_rc = fg_rect();
    unsafe {
        for hwnd in chromium_render_hwnds() {
            let mut icp = IMECHARPOSITION {
                dwSize: std::mem::size_of::<IMECHARPOSITION>() as u32,
                dwCharPos: 0,
                ..Default::default()
            };
            let mut result = 0usize;
            let lr = SendMessageTimeoutW(
                hwnd,
                WM_IME_REQUEST,
                WPARAM(IMR_QUERYCHARPOSITION as usize),
                LPARAM((&mut icp as *mut IMECHARPOSITION) as isize),
                SMTO_ABORTIFHUNG,
                50,
                Some(&mut result),
            );
            if lr.0 == 0 || result == 0 {
                continue;
            }
            let h = icp.cLineHeight as i32;
            // 行高接近整块输入框 / 文档时，这是控件矩形不是插入点。
            let doc_h = icp.rcDocument.bottom - icp.rcDocument.top;
            if h <= 0 || h > 36 || (doc_h > 40 && h >= doc_h - 8) {
                continue;
            }
            let mut pt = icp.pt;
            let screen = if fg_rc
                .map(|rc| point_in_fg(pt.x, pt.y, rc) || point_in_fg(pt.x, pt.y + h, rc))
                .unwrap_or(false)
            {
                (pt.x, pt.y + h)
            } else if ClientToScreen(hwnd, &mut pt).as_bool() {
                (pt.x, pt.y + h)
            } else {
                continue;
            };
            if uia_range_is_control_box(
                screen.0 as f64,
                (screen.1 - h) as f64,
                1.0,
                h as f64,
                fg_rc.map(|(l, t, r, b)| (l as f64, t as f64, (r - l) as f64, (b - t) as f64)),
            ) {
                continue;
            }
            if screen.0 != 0 || screen.1 != 0 {
                return Some(screen);
            }
        }
        None
    }
}

/// Electron 的系统 caret 挂在 `Chrome_RenderWidgetHostHWND` 上，不一定在顶层窗。
/// `GetCaretPos` 是线程级的，必须对拥有 caret 的那个子窗做 ClientToScreen。
#[cfg(windows)]
fn chromium_host_caret() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCaretPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    };
    if !is_chromium_fg() {
        return None;
    }
    unsafe {
        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        if fg_tid == 0 {
            return None;
        }
        let my_tid = GetCurrentThreadId();
        if !AttachThreadInput(my_tid, fg_tid, true).as_bool() {
            return None;
        }
        let mut caret = POINT::default();
        let ok = GetCaretPos(&mut caret).is_ok() && (caret.x != 0 || caret.y != 0);
        let mut found = None;
        if ok {
            for hwnd in chromium_render_hwnds() {
                if hwnd == fg {
                    continue;
                }
                let mut pt = caret;
                if !ClientToScreen(hwnd, &mut pt).as_bool() {
                    continue;
                }
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_err() {
                    continue;
                }
                if pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom {
                    found = Some((pt.x, pt.y));
                    break;
                }
            }
        }
        let _ = AttachThreadInput(my_tid, fg_tid, false);
        found
    }
}

#[cfg(windows)]
fn wait_uia_caret(ms: u64) -> (Option<(i32, i32)>, String) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("clipx-uia-caret".into())
        .spawn(move || {
            let (pt, branch) = uia_caret_point();
            let _ = tx.send((pt, branch));
        });
    rx.recv_timeout(std::time::Duration::from_millis(ms))
        .unwrap_or((None, "timeout".to_string()))
}

/// 只问焦点控件矩形 / 选区起点，不扫整棵 UIA 树（避免卡顿）。
///
/// `prefer_caret`：true 时优先用 TextPattern2 的 caret 位置（跟光标走，适合
/// 微信/Office 这类输入框本身不稳定的宿主）；false 时跳过 caret，只用焦点
/// 输入控件的 BBox（WorkBuddy 用，保证「输入框上方居中」不随光标横抖）。
#[cfg(windows)]
fn wait_uia_composer_box(
    ms: u64,
    fg: (i32, i32, i32, i32),
    prefer_caret: bool,
) -> (Option<(i32, i32, i32, i32)>, String) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("clipx-uia-box".into())
        .spawn(move || {
            let _ = tx.send(uia_composer_box(fg, prefer_caret));
        });
    rx.recv_timeout(std::time::Duration::from_millis(ms))
        .unwrap_or((None, "timeout".to_string()))
}

#[cfg(windows)]
fn uia_composer_box(
    fg: (i32, i32, i32, i32),
    prefer_caret: bool,
) -> (Option<(i32, i32, i32, i32)>, String) {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
        IUIAutomationTextPattern2, TextUnit_Character, TreeScope_Descendants,
        UIA_HasKeyboardFocusPropertyId, UIA_TextPattern2Id, UIA_TextPatternId,
    };

    fn box_of(ctrl: (f64, f64, f64, f64)) -> (i32, i32, i32, i32) {
        let (cl, ct, cw, ch) = ctrl;
        (
            cl.round() as i32,
            ct.round() as i32,
            (cl + cw).round() as i32,
            (ct + ch).round() as i32,
        )
    }

    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(_) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return (None, "no-uia".to_string());
                }
            };
        let done = |v, why: String| {
            if co.is_ok() {
                CoUninitialize();
            }
            (v, why)
        };
        let mut el = match auto.GetFocusedElement() {
            Ok(e) => e,
            Err(_) => return done(None, "no-focus".to_string()),
        };
        let class = el
            .CurrentClassName()
            .ok()
            .map(|b| b.to_string())
            .unwrap_or_default();
        if class.contains("Chrome_WidgetWin") || class.contains("Chrome_RenderWidgetHostHWND") {
            if let Ok(cond) =
                auto.CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &VARIANT::from(true))
            {
                if let Ok(child) = el.FindFirst(TreeScope_Descendants, &cond) {
                    el = child;
                }
            }
        }
        let bounds = |e: &IUIAutomationElement| {
            e.CurrentBoundingRectangle().ok().map(|r| {
                (
                    r.left as f64,
                    r.top as f64,
                    (r.right - r.left) as f64,
                    (r.bottom - r.top) as f64,
                )
            })
        };
        // TextPattern2 GetCaretRange（优先级最高 = 跟光标走）：
        // GetSelection 只反映「选中文字」，无选区时恒 collapsed 且 rects 空
        // （v30/v31 实锤，与输入框有无内容无关）；真光标在 GetCaretRange 的
        // zero-length range 里，collapsed 直取矩形为空时先扩到一个字符再取
        // （2026-09-22 v34 实锤 Chromium 140 的 Edit 支持 TextPattern2，QI 可用）。
        // miss 原因带进 branch 串（pos_debug 单行可见），用于命中率校准。
        let mut caret2_miss = if prefer_caret {
            "no-tp2".to_string()
        } else {
            "skipped(host-wants-box)".to_string()
        };
        if prefer_caret {
            if let Ok(tp2) = el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) {
                caret2_miss = "no-range".to_string();
                let mut active = Default::default();
                if let Ok(range) = tp2.GetCaretRange(&mut active) {
                    caret2_miss = "no-rect".to_string();
                    let mut rect = text_range_first_rect(&range);
                    if rect.is_none() && range.ExpandToEnclosingUnit(TextUnit_Character).is_ok() {
                        rect = text_range_first_rect(&range);
                    }
                    if let Some((rx, ry, rw, rh)) = rect {
                        if rw < 48 {
                            // caret 矩形是窄条；过宽的不是光标（选区/整行）
                            let pt = (rx, ry + rh); // 光标底部 = 插入行基线
                            if point_in_fg(pt.0, pt.1, fg) {
                                // 弹窗水平中心对准光标（对称插入框）——非对称 760 框会把
                                // 弹窗整体推向光标右侧 154px，视觉上「没跟着挪」。
                                let bx0 = (pt.0 - 380).max(fg.0 + 8);
                                let bx1 = (pt.0 + 380).min(fg.2 - 8);
                                let by0 = (pt.1 - 16).max(fg.1 + 24);
                                let by1 = (pt.1 + 112).min(fg.3 - 12);
                                return done(
                                    Some((bx0, by0, bx1.max(bx0 + 80), by1.max(by0 + 48))),
                                    "caret2".to_string(),
                                );
                            }
                            caret2_miss = format!("out-of-fg({},{})", pt.0, pt.1);
                        } else {
                            caret2_miss = format!("too-wide({}x{})", rw, rh);
                        }
                    }
                }
            }
        }
        let mut best = None;
        let mut cur = el.clone();
        if let Ok(walker) = auto.ControlViewWalker() {
            for _ in 0..8 {
                let ctrl = bounds(&cur);
                if is_usable_composer(ctrl, fg) {
                    best = ctrl;
                }
                match walker.GetParentElement(&cur) {
                    Ok(p) => cur = p,
                    Err(_) => break,
                }
            }
        } else if is_usable_composer(bounds(&el), fg) {
            best = bounds(&el);
        }
        if let Some(ctrl) = best {
            let b = box_of(ctrl);
            return done(
                Some(b),
                format!(
                    "parent ({},{},{}x{})|c2={}",
                    b.0,
                    b.1,
                    b.2 - b.0,
                    b.3 - b.1,
                    caret2_miss
                ),
            );
        }
        if let Ok(pattern) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
            if let Ok(sel) = pattern.GetSelection() {
                if sel.Length().unwrap_or(0) > 0 {
                    if let Ok(range) = sel.GetElement(0) {
                        if let Some([left, top, _, _]) = text_range_first_rect_f64(&range) {
                            let pt = (left.round() as i32, top.round() as i32);
                            if point_in_fg(pt.0, pt.1, fg) {
                                return done(
                                    Some(box_from_insert_pt(pt, fg)),
                                    "focused-caret".to_string(),
                                );
                            }
                        }
                    }
                }
            }
        }
        // TextPattern selection 是 collapsed range 时 GetBoundingRectangles
        // 返回空数组（2026-09-22 v30 探针实锤：WorkBuddy 空输入框 selections=1
        // 但 rects=[]，与微信 4.x 空框同构）——上面 focused-caret 分支因此
        // 拿不到点。此时元素级 BBox 仍可信：空框也给、跟随窗口宽度/布局
        // 自适应（v27 实锤 762↔778 随窗宽变化），直接作定位框。
        if let Some(b) = bounds(&el) {
            if is_usable_composer(Some(b), fg) {
                let bb = box_of(b);
                return done(
                    Some(bb),
                    format!(
                        "field-box ({},{},{}x{})",
                        bb.0,
                        bb.1,
                        bb.2 - bb.0,
                        bb.3 - bb.1
                    ),
                );
            }
        }
        done(None, format!("no-composer|c2={caret2_miss}"))
    }
}

/// 定位链分段耗时（只读诊断，不改语义）：`caret_screen_point_dbg_fresh` 跑完
/// 哪段烧了多少毫秒，show 时随 `pos_debug.log` 一起落盘。
/// 用 Drop 记账 —— 函数内十几个早退点，手动收尾必漏。
#[cfg(windows)]
static LAST_MEASURE_TIMINGS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(windows)]
struct MeasureTimer {
    t0: std::time::Instant,
    last: std::time::Instant,
    stages: Vec<(&'static str, u128)>,
}

#[cfg(windows)]
impl MeasureTimer {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            t0: now,
            last: now,
            stages: Vec::new(),
        }
    }
    /// 自上次 stamp 起的增量（毫秒）：哪段烧时间一目了然。
    fn stamp(&mut self, name: &'static str) {
        let now = std::time::Instant::now();
        self.stages.push((name, now.duration_since(self.last).as_millis()));
        self.last = now;
    }
}

#[cfg(windows)]
impl Drop for MeasureTimer {
    fn drop(&mut self) {
        let total = self.t0.elapsed().as_millis();
        let parts: Vec<String> = self
            .stages
            .iter()
            .map(|(n, ms)| format!("{n}={ms}"))
            .collect();
        let s = format!("total={total}ms {}", parts.join(" "));
        if let Ok(mut g) = LAST_MEASURE_TIMINGS.lock() {
            *g = s;
        }
    }
}

/// 上次定位链分段耗时（`pos_debug.log` 的 show 行用；非 Windows 返回空串）。
#[cfg(windows)]
pub fn last_measure_timings() -> String {
    LAST_MEASURE_TIMINGS.lock().ok().map(|g| g.clone()).unwrap_or_default()
}

/// UIA 探测分段耗时（`uia_caret_point` 内部，`wait_uia_caret` 线程里跑）。
/// show 线程 `recv_timeout` 等它结束才继续，所以 show 时读到的一定是本轮新鲜值。
#[cfg(windows)]
static LAST_UIA_TIMINGS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// 上次 UIA 探测分段耗时（`pos_debug.log` 的 show 行用；非 Windows 返回空串）。
#[cfg(windows)]
pub fn last_uia_timings() -> String {
    LAST_UIA_TIMINGS.lock().ok().map(|g| g.clone()).unwrap_or_default()
}

#[cfg(not(windows))]
pub fn last_uia_timings() -> String {
    String::new()
}

#[cfg(windows)]
struct UiaTimer {
    t0: std::time::Instant,
    last: std::time::Instant,
    stages: Vec<(&'static str, u128)>,
}

#[cfg(windows)]
impl UiaTimer {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            t0: now,
            last: now,
            stages: Vec::new(),
        }
    }
    fn stamp(&mut self, name: &'static str) {
        let now = std::time::Instant::now();
        self.stages.push((name, now.duration_since(self.last).as_millis()));
        self.last = now;
    }
}

#[cfg(windows)]
impl Drop for UiaTimer {
    fn drop(&mut self) {
        let total = self.t0.elapsed().as_millis();
        let parts: Vec<String> = self
            .stages
            .iter()
            .map(|(n, ms)| format!("{n}={ms}"))
            .collect();
        let s = format!("total={total}ms {}", parts.join(" "));
        if let Ok(mut g) = LAST_UIA_TIMINGS.lock() {
            *g = s;
        }
    }
}

#[cfg(not(windows))]
pub fn last_measure_timings() -> String {
    String::new()
}

#[cfg(windows)]
fn caret_screen_point_dbg_fresh(fresh: bool) -> (Option<(i32, i32)>, String) {
    caret_screen_point_dbg_fresh_ex(fresh, true)
}

/// `allow_tsf=false`：跳过 TSF 信标注入，只走 IMM/gui/UIA/MSAA 等本地链路。
/// 行内补全用它——TSF 的 `RequestEditSession/GetTextExt` 在 Electron 的
/// composition 上会搅坏输入法，不能每键/每 700ms 调一次。
#[cfg(windows)]
fn caret_screen_point_dbg_fresh_ex(
    fresh: bool,
    allow_tsf: bool,
) -> (Option<(i32, i32)>, String) {
    let mut timer = MeasureTimer::new();
    let fg = foreground_hwnd();
    let wechat = is_wechat_fg();
    let chromium = is_chromium_fg();
    let mozilla = is_mozilla_fg();
    let fg_rc = fg_rect();
    // TSF 光标信标：像素级精确的真 caret，**排在缓存之前**。
    // 曾经的顺序是「缓存 → 信标」，理由是缓存能绕开企业微信 1.9s 的慢链；
    // 但 32 位信标打通后（企业微信 `caret:tsf:inject` 实测可用），缓存反而成了
    // 主角 —— 30s TTL 内光标一移动，窗口就钉在老位置不动（用户实测「只有第一下对」）。
    // 信标 warm 路径只发一次请求/应答（几毫秒），没有理由让陈旧缓存抢先。
    if allow_tsf {
        // 主弹窗是用户显式呼出，同步取一次精确真 caret（宿主已热时仅几毫秒）；
        // 行内补全/HUD 传 allow_tsf=false，打字期绝不碰 TSF。
        if let Some((p, tag)) = crate::tsf_caret::caret_screen_point() {
            let p = normalize_tsf_point(p, fg_rc);
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), tag);
            }
        }
        // 企业微信主聊天窗只认 TSF 真 caret：MSAA/IMM/UIA 在这里会给假 caret
        // 或空等超时，拿不到真插入点就直接走通用回退，不再伪造位置。
        if is_wework_fg() && is_wework_main_chat_fg() {
            timer.stamp("beacon");
            return (None, "miss(wework-tsf)".to_string());
        }
    }
    timer.stamp("beacon");
    // 快速路径：30s 内同一窗口复用上次插入点（窗口平移按 delta 跟随）。
    // 只服务信标拿不到的宿主（CEF 一类），避开它们的 1.9s 慢链。
    // 行内补全（fresh=true）禁用 30s 缓存：跟随光标的小窗一旦吃到旧点，
    // 表现就是「触发过一次后，很长一段都钉在上次的位置」。
    if !fresh {
        if let Some(p) = cached_caret_fast(fg, fg_rc) {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                return (Some(p), "cached-fast".to_string());
            }
        }
    }
    timer.stamp("cached-fast");
    // Firefox/zen 走 TSF：外部 IMM context 查询可能打断/重排组字，跳过 IMM caret，
    // 直接使用不 AttachThreadInput 的 GUI caret；行内补全在 CJK 布局下还会整体不显示。
    if !chromium && !mozilla {
        if let Some(p) = imm_caret_point() {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), "imm".to_string());
            }
        }
    }
    timer.stamp("imm");
    // gui 的 rcCaret 在 Qt 自绘宿主上不随光标移动（见 `gui_caret_low_trust`），
    // 这类宿主把它降到最后兜底，优先让 UIA TextPattern 给真插入点。
    let gui_low = gui_caret_low_trust();
    if !gui_low {
        if let Some(p) = gui_thread_caret() {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), "gui".to_string());
            }
        }
    }
    timer.stamp("gui");
    if allow_tsf {
        if let Some(p) = attached_caret() {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), "attached".to_string());
            }
        }
    }
    timer.stamp("attached");
    // Electron：先 UIA（HasKeyboardFocus + 真 caret），避免 MSAA/IME 把输入框当光标。
    let mut uia_sub = "skip".to_string();
    let mut chromium_focus_box: Option<(f64, f64, f64, f64)> = None;
    if chromium {
        let (uia, sub) = wait_uia_caret(250);
        uia_sub = sub;
        if let Some(p) = uia {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), format!("uia:{uia_sub}"));
            }
        }
        // 非可编辑焦点：后面的 MSAA/chrome-host 在 Chromium 静态页面上会给出
        // DOM 选区/残影 caret（并随窗口移动），不能当插入点。直接按无光标返回。
        if uia_sub.starts_with("non-edit-focus") {
            timer.stamp("uia250");
            return (None, uia_sub);
        }
        // 主 UIA 超时/未命中时，仍要确认焦点是可编辑控件且有有效矩形，
        // 才允许走 MSAA/chrome-host 兜底；否则 Cursor/Edge 的非输入区点击后
        // MSAA 残影会让 HUD 继续显示并跟随窗口。
        match wait_uia_focused_editable(200) {
            Some(b) => chromium_focus_box = Some(b),
            None => {
                timer.stamp("uia250");
                return (None, "non-edit-focus:probe".to_string());
            }
        }
    }
    timer.stamp("uia250");
    if let Some(p) = msaa_caret_point() {
        let in_focus = chromium_focus_box
            .map(|b| point_in_rect_pad(b, p, 6.0))
            .unwrap_or(true);
        if in_focus && caret_point_usable(p.0, p.1, fg_rc, wechat) {
            cache_caret(fg, p);
            return (Some(p), "msaa".to_string());
        }
    }
    timer.stamp("msaa");
    if allow_tsf {
        if let Some(p) = ime_query_char_point() {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), "ime-char".to_string());
            }
        }
    }
    timer.stamp("ime");
    if let Some(p) = chromium_host_caret() {
        let in_focus = chromium_focus_box
            .map(|b| point_in_rect_pad(b, p, 6.0))
            .unwrap_or(true);
        if in_focus && caret_point_usable(p.0, p.1, fg_rc, wechat) {
            cache_caret(fg, p);
            return (Some(p), "chrome-host".to_string());
        }
    }
    timer.stamp("chrome-host");
    if !chromium {
        // 非 Chromium/Firefox 的自绘/原生宿主：UIA 往往没有 TextPattern，
        // 等满 400ms 只是让逻辑线程空转；短超时后直接交给通用点击落点会话。
        let uia_ms = if mozilla { 400 } else { 60 };
        let (uia, sub) = wait_uia_caret(uia_ms);
        uia_sub = sub;
        if let Some(p) = uia {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), format!("uia:{uia_sub}"));
            }
        }
    }
    timer.stamp("uia400");
    // 低可信 gui 的兜底位：UIA 也拿不到时才用它（总比贴鼠标好）。
    if gui_low {
        if let Some(p) = gui_thread_caret() {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                cache_caret(fg, p);
                return (Some(p), "gui-low".to_string());
            }
        }
    }
    timer.stamp("gui-low");
    if !fresh {
        if let Some(p) = cached_caret(fg) {
            if caret_point_usable(p.0, p.1, fg_rc, wechat) {
                return (Some(p), format!("cached(uia:{uia_sub})"));
            }
        }
    }
    timer.stamp("cached");
    (None, format!("miss(imm/gui/msaa/uia:{uia_sub})"))
}

#[cfg(windows)]
unsafe fn point_from_text_range(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
    class_name: &str,
    fg: Option<(i32, i32, i32, i32)>,
    wechat: bool,
    ctrl: Option<(f64, f64, f64, f64)>,
    at_end: bool,
) -> Option<((i32, i32), String)> {
    if let Ok(text) = range.GetText(24) {
        if text.to_string().chars().count() > 12 {
            return None;
        }
    }
    let [left, top, width, height] = text_range_first_rect_f64(range)?;
    let seen = format!("({left:.0},{top:.0},{width:.0}x{height:.0}) cls='{class_name}'");
    if uia_range_is_control_box(left, top, width, height, ctrl) {
        return None;
    }
    if !uia_rect_is_caret_sized(width, height) {
        return None;
    }
    if uia_text_sel_ok(left, top, width, height, fg, wechat) {
        let x = if at_end {
            (left + width).round() as i32
        } else {
            left.round() as i32
        };
        Some(((x, (top + height).round() as i32), seen))
    } else {
        None
    }
}

/// Chromium/Electron 焦点元素是否真的可承载文本插入点。
/// 标准输入框/文本域/contenteditable 暴露 Edit；少数自绘编辑区暴露
/// Document/Custom 且带可写的 ValuePattern。静态网页的 Document/Pane/Text 一律拒绝。
#[cfg(windows)]
fn chromium_focus_allows_caret(control_type: i32, has_editable_value: bool) -> bool {
    use windows::Win32::UI::Accessibility::{
        UIA_CustomControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    };
    if control_type == UIA_EditControlTypeId.0 {
        return true;
    }
    (control_type == UIA_DocumentControlTypeId.0 || control_type == UIA_CustomControlTypeId.0)
        && has_editable_value
}

#[cfg(windows)]
unsafe fn uia_focus_is_editable(el: &windows::Win32::UI::Accessibility::IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::{
        IUIAutomationValuePattern, UIA_ValuePatternId,
    };
    let ct = el.CurrentControlType().map(|t| t.0).unwrap_or(-1);
    // Edge 静态页的 Document 也带 ValuePattern，但它是只读的 URL/文本；
    // 只认「可写」的 ValuePattern，避免把整页 Document 放进来。
    let has_editable_value = el
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        .ok()
        .and_then(|vp| vp.CurrentIsReadOnly().ok())
        .is_some_and(|ro| !ro.as_bool());
    if chromium_focus_allows_caret(ct, has_editable_value) {
        return true;
    }
    // contenteditable（DoubaoWork/ProseMirror 等）在 Chromium UIA 里常暴露为 Group，
    // 而不是 Edit：要求它本身持有键盘焦点且是编辑区大小（整块聊天滚动区/整页不算）。
    if ct == 50026 && el.CurrentHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false) {
        if let Ok(r) = el.CurrentBoundingRectangle() {
            let w = (r.right - r.left) as f64;
            let h = (r.bottom - r.top) as f64;
            if w > 40.0 && w < 4000.0 && h > 8.0 && h <= 520.0 {
                return true;
            }
        }
    }
    false
}

/// 点是否落在可编辑焦点矩形内（允许 caret 贴边/亚像素误差）。
#[cfg(windows)]
fn point_in_rect_pad(rect: (f64, f64, f64, f64), p: (i32, i32), pad: f64) -> bool {
    let (l, t, w, h) = rect;
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let x = p.0 as f64;
    let y = p.1 as f64;
    x >= l - pad && x <= l + w + pad && y >= t - pad && y <= t + h + pad
}

/// 在当前前台窗口的焦点/带键盘焦点后代里找真正可编辑的元素。
/// Electron 的 GetFocusedElement 常常只是宿主容器，输入框是 HasKeyboardFocus 后代。
#[cfg(windows)]
unsafe fn uia_find_editable_focus(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_HasKeyboardFocusPropertyId,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let focused = auto.GetFocusedElement().ok()?;
    if uia_focus_is_editable(&focused) {
        return Some(focused);
    }
    // 只有焦点落在宿主容器（Electron 常见 Chrome_WidgetWin_1 / Window / Pane）时，
    // 才往下找 HasKeyboardFocus 的可编辑后代；菜单栏/静态 Document/列表项等
    // 明确不是编辑宿主，直接拒绝，避免对整棵网页树做 FindAll。
    let cls = focused
        .CurrentClassName()
        .ok()
        .map(|b| b.to_string())
        .unwrap_or_default();
    let ct = focused.CurrentControlType().map(|t| t.0).unwrap_or(-1);
    let host_like = cls.contains("Chrome_WidgetWin")
        || cls.contains("Chrome_RenderWidgetHostHWND")
        || ct == 50032 // Window
        || ct == 50033; // Pane
    if !host_like {
        return None;
    }
    let root = auto.ElementFromHandle(GetForegroundWindow()).ok()?;
    let cond = auto
        .CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &VARIANT::from(true))
        .ok()?;
    if let Ok(all) = root.FindAll(TreeScope_Descendants, &cond) {
        let n = all.Length().unwrap_or(0);
        for i in 0..n {
            if let Ok(el) = all.GetElement(i) {
                if uia_focus_is_editable(&el) {
                    return Some(el);
                }
            }
        }
    }
    None
}

/// 轻量查询 UIA 当前焦点是否可编辑（不要求矩形有效）。
/// 微信回退到几何输入框锚点前过这一关：焦点在消息列表/菜单栏时不能硬显示浮窗。
#[cfg(windows)]
fn wait_uia_focus_editable_bool(ms: u64) -> bool {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("clipx-uia-focus-edit".into())
        .spawn(move || {
            let ok = unsafe {
                use windows::Win32::System::Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                };
                use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
                let co = CoInitializeEx(None, COINIT_MULTITHREADED);
                let res = CoCreateInstance::<_, IUIAutomation>(
                    &CUIAutomation,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
                .ok()
                .map(|auto: IUIAutomation| uia_find_editable_focus(&auto).is_some())
                .unwrap_or(false);
                if co.is_ok() {
                    CoUninitialize();
                }
                res
            };
            let _ = tx.send(ok);
        });
    rx.recv_timeout(std::time::Duration::from_millis(ms))
        .unwrap_or(false)
}

/// 轻量补查 Chromium 当前焦点是否可编辑，返回焦点控件矩形（必须非空）。
/// 主 UIA 取点超时/未命中时，MSAA/chrome-host 仍可能在无输入框页面给出残影 caret
/// （且随窗口走）：只有确认焦点是可编辑控件，且残影点落在该控件矩形内才允许兜底。
#[cfg(windows)]
fn wait_uia_focused_editable(ms: u64) -> Option<(f64, f64, f64, f64)> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("clipx-uia-focus".into())
        .spawn(move || {
            let res = unsafe {
                use windows::Win32::System::Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                };
                use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
                let co = CoInitializeEx(None, COINIT_MULTITHREADED);
                let out = CoCreateInstance::<_, IUIAutomation>(
                    &CUIAutomation,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
                .ok()
                .and_then(|auto: IUIAutomation| uia_find_editable_focus(&auto))
                .and_then(|el| {
                    el.CurrentBoundingRectangle().ok().and_then(|r| {
                        let w = (r.right - r.left) as f64;
                        let h = (r.bottom - r.top) as f64;
                        if w > 0.0 && h > 0.0 {
                            Some((r.left as f64, r.top as f64, w, h))
                        } else {
                            None
                        }
                    })
                });
                if co.is_ok() {
                    CoUninitialize();
                }
                out
            };
            let _ = tx.send(res);
        });
    rx.recv_timeout(std::time::Duration::from_millis(ms))
        .ok()
        .flatten()
}

/// UIA TextPattern 选区。空 ClassName 或铺满前台窗的矩形视为无效。
/// Electron 的 GetFocusedElement 常是 `Chrome_WidgetWin_1`，要再找 HasKeyboardFocus 后代。
#[cfg(windows)]
fn uia_caret_point() -> (Option<(i32, i32)>, String) {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
        IUIAutomationTextPattern2, IUIAutomationTreeWalker, TreeScope_Descendants,
        UIA_HasKeyboardFocusPropertyId, UIA_ListItemControlTypeId, UIA_TextPattern2Id,
        UIA_TextPatternId, UIA_TreeItemControlTypeId,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    unsafe fn class_of(el: &IUIAutomationElement) -> String {
        el.CurrentClassName()
            .ok()
            .map(|b| b.to_string())
            .unwrap_or_default()
    }

    unsafe fn try_el(
        el: &IUIAutomationElement,
        fg_rc: Option<(i32, i32, i32, i32)>,
        wechat: bool,
        tag: &str,
    ) -> Option<((i32, i32), String)> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextRange, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
            TextUnit_Character,
        };
        let class_name = class_of(el);
        if class_name.contains("Chrome_RenderWidgetHostHWND")
            || class_name.contains("Chrome_WidgetWin")
        {
            return None;
        }
        // 逐元素校验：Electron 的 GetFocusedElement 常是宿主容器，真正的输入框是
        // 带 HasKeyboardFocus 的后代（ControlType=Edit / 可写 ValuePattern）。
        // 不能因为顶层容器不可编辑就整条拒绝；也不能让静态网页的 Document/段落
        // 文本选区混进来。门控放在实际产出选区的元素上。
        if is_chromium_fg() && !uia_focus_is_editable(el) {
            return None;
        }
        let ctrl = el.CurrentBoundingRectangle().ok().map(|r| {
            (
                r.left as f64,
                r.top as f64,
                (r.right - r.left) as f64,
                (r.bottom - r.top) as f64,
            )
        });
        unsafe fn from_range(
            range: &IUIAutomationTextRange,
            class_name: &str,
            fg_rc: Option<(i32, i32, i32, i32)>,
            wechat: bool,
            ctrl: Option<(f64, f64, f64, f64)>,
        ) -> Option<((i32, i32), String)> {
            if let Some(hit) = point_from_text_range(range, class_name, fg_rc, wechat, ctrl, false) {
                return Some(hit);
            }
            let collapsed = range
                .CompareEndpoints(
                    TextPatternRangeEndpoint_Start,
                    range,
                    TextPatternRangeEndpoint_End,
                )
                .ok()
                == Some(0);
            if !collapsed {
                return None;
            }
            let cloned = range.Clone().ok()?;
            cloned.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
            point_from_text_range(&cloned, class_name, fg_rc, wechat, ctrl, false)
        }
        unsafe fn last_char_caret(
            el: &IUIAutomationElement,
            class_name: &str,
            fg_rc: Option<(i32, i32, i32, i32)>,
            wechat: bool,
            ctrl: Option<(f64, f64, f64, f64)>,
        ) -> Option<((i32, i32), String)> {
            let pattern = el
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok()?;
            let doc = pattern.DocumentRange().ok()?;
            let raw = doc.GetText(64).ok()?.to_string();
            let n = raw
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '\u{200b}' && *c != '\u{feff}')
                .count();
            if n == 0 || n > 32 {
                return None;
            }
            let end = doc.Clone().ok()?;
            end.MoveEndpointByRange(
                TextPatternRangeEndpoint_Start,
                &doc,
                TextPatternRangeEndpoint_End,
            )
            .ok()?;
            let _ = end.MoveEndpointByUnit(
                TextPatternRangeEndpoint_Start,
                TextUnit_Character,
                -1,
            );
            point_from_text_range(&end, class_name, fg_rc, wechat, ctrl, true)
        }
        let mut hit = None;
        if let Ok(pattern) =
            el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        {
            if let Ok(sel) = pattern.GetSelection() {
                if sel.Length().unwrap_or(0) > 0 {
                    if let Ok(range) = sel.GetElement(0) {
                        if let Some((pt, seen)) =
                            from_range(&range, &class_name, fg_rc, wechat, ctrl)
                        {
                            hit = Some((pt, format!("{tag}:text-sel {seen}")));
                        }
                    }
                }
            }
        }
        if hit.is_none() {
            if let Ok(p2) =
                el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
            {
                let mut active = BOOL(0);
                if let Ok(range) = p2.GetCaretRange(&mut active) {
                    if let Some((pt, seen)) =
                        from_range(&range, &class_name, fg_rc, wechat, ctrl)
                    {
                        hit = Some((pt, format!("{tag}:caret-range {seen}")));
                    }
                }
            }
        }
        if let Some((pt, seen)) = hit {
            if caret_at_pad_origin(pt.0, pt.1, ctrl) {
                if let Some((ept, eseen)) =
                    last_char_caret(el, &class_name, fg_rc, wechat, ctrl)
                {
                    return Some((ept, format!("{tag}:doc-end {eseen}")));
                }
            }
            return Some((pt, seen));
        }
        None
    }

    unsafe fn find_focus(
        auto: &IUIAutomation,
        root: &IUIAutomationElement,
    ) -> Option<IUIAutomationElement> {
        let cond = auto
            .CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &VARIANT::from(true))
            .ok()?;
        root.FindFirst(TreeScope_Descendants, &cond).ok()
    }

    unsafe fn bounds_of(el: &IUIAutomationElement) -> Option<(f64, f64, f64, f64)> {
        el.CurrentBoundingRectangle().ok().map(|r| {
            (
                r.left as f64,
                r.top as f64,
                (r.right - r.left) as f64,
                (r.bottom - r.top) as f64,
            )
        })
    }

    fn is_large_host(ctrl: Option<(f64, f64, f64, f64)>, fg_rc: Option<(i32, i32, i32, i32)>) -> bool {
        let Some((_, _, w, h)) = ctrl else {
            return false;
        };
        if h > 240.0 {
            return true;
        }
        if let Some((l, t, r, b)) = fg_rc {
            let fa = (r - l) as f64 * (b - t) as f64;
            if fa > 0.0 && w * h > fa * 0.25 {
                return true;
            }
        }
        false
    }

    unsafe fn walk_compact_caret(
        walker: &IUIAutomationTreeWalker,
        el: &IUIAutomationElement,
        fg_rc: Option<(i32, i32, i32, i32)>,
        wechat: bool,
        tag: &str,
        depth: i32,
        left: &mut i32,
        best: &mut Option<((i32, i32), String, f64)>,
    ) {
        if *left <= 0 || depth < 0 {
            return;
        }
        *left -= 1;
        let ctrl = bounds_of(el);
        let compact = ctrl
            .map(|(_, _, w, h)| h > 20.0 && h < 240.0 && w > 40.0)
            .unwrap_or(false);
        if compact {
            if let Some((pt, seen)) = try_el(el, fg_rc, wechat, tag) {
                let area = ctrl.map(|(_, _, w, h)| w * h).unwrap_or(f64::MAX);
                let better = match best {
                    None => true,
                    Some((_, _, a)) => area < *a,
                };
                if better {
                    *best = Some((pt, seen, area));
                }
            }
        }
        if let Ok(child) = walker.GetFirstChildElement(el) {
            let mut cur = Some(child);
            while let Some(node) = cur {
                walk_compact_caret(
                    walker, &node, fg_rc, wechat, tag, depth - 1, left, best,
                );
                cur = walker.GetNextSiblingElement(&node).ok();
            }
        }
    }

    unsafe {
        let mut utimer = UiaTimer::new();
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(_) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return (None, "no-uia".to_string());
                }
            };
        utimer.stamp("cocreate");
        let wechat = is_wechat_fg();
        let fg_rc = fg_rect();
        let focused = auto.GetFocusedElement().ok();
        // 叶子项门：ListItem/TreeItem 自身不可能 host caret，子树里也不可能有
        // 可聚焦的可编辑后代（F2 重命名时焦点会移到 Edit 上，那时 focused 就不是它们）。
        // 深搜（FindFirst Descendants）在资源管理器这种大树上一次 ~80ms，
        // 对叶子只做 try_el 本体（~1ms），miss 即回落。hit 语义完全不变。
        let focused_is_leaf_item = focused.as_ref().is_some_and(|el| {
            matches!(
                el.CurrentControlType().map(|t| t.0).unwrap_or(-1),
                x if x == UIA_ListItemControlTypeId.0 || x == UIA_TreeItemControlTypeId.0
            )
        });
        utimer.stamp("getfocused");
        let hwnd_el = {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                None
            } else {
                auto.ElementFromHandle(fg).ok()
            }
        };
        utimer.stamp("fromhandle");

        let mut last_miss = "no-focused".to_string();

        if let Some(ref root) = hwnd_el {
            if focused_is_leaf_item {
                // 整窗子树也不搜：键盘焦点在叶子项上时，别处不可能有活 caret。
                utimer.stamp("find-skipped-leaf");
            } else if let Some(child) = find_focus(&auto, root) {
                utimer.stamp("find-hwnd");
                if is_bottom_composer(bounds_of(&child), fg_rc) {
                    if let Some((pt, seen)) = try_el(&child, fg_rc, wechat, "hwnd-focus") {
                        if co.is_ok() {
                            CoUninitialize();
                        }
                        return (Some(pt), seen);
                    }
                }
            } else {
                utimer.stamp("find-hwnd-miss");
            }
        }

        if let Some(ref el) = focused {
            let large = is_large_host(bounds_of(el), fg_rc);
            if large {
                if let Some(child) = find_focus(&auto, el) {
                    utimer.stamp("find-focused-large");
                    if let Some((pt, seen)) = try_el(&child, fg_rc, wechat, "focused-desc") {
                        if co.is_ok() {
                            CoUninitialize();
                        }
                        return (Some(pt), seen);
                    }
                } else {
                    utimer.stamp("find-focused-large-miss");
                }
                if let Ok(walker) = auto.ControlViewWalker() {
                    let mut best = None;
                    let mut budget = 40i32;
                    walk_compact_caret(
                        &walker, el, fg_rc, wechat, "focused-walk", 5, &mut budget, &mut best,
                    );
                    utimer.stamp("walk");
                    if let Some((pt, seen, _)) = best {
                        if co.is_ok() {
                            CoUninitialize();
                        }
                        return (Some(pt), seen);
                    }
                }
            }
            if let Some((pt, seen)) = try_el(el, fg_rc, wechat, "focused") {
                utimer.stamp("try-focused-hit");
                if co.is_ok() {
                    CoUninitialize();
                }
                return (Some(pt), seen);
            }
            utimer.stamp("try-focused-miss");
            // 微信 4.x 空输入框：ChatInputField 带焦点但 TextPattern selection 是
            // collapsed range（GetBoundingRectangles 返回空数组）→ 元素级 BBox 兜底
            // 当「框内首行」锚点（越窗坐标由 caret_point_usable 拦截）。
            if wechat && class_of(el) == "mmui::ChatInputField" {
                if let Some(b) = bounds_of(el) {
                    if let Some(pt) = wechat_field_caret_from_box(b) {
                        if caret_point_usable(pt.0, pt.1, fg_rc, true) {
                            if co.is_ok() {
                                CoUninitialize();
                            }
                            return (Some(pt), "uia:field-box".to_string());
                        }
                    }
                }
            }
            last_miss = format!("focused-miss cls='{}'", class_of(el));
            if focused_is_leaf_item {
                // 叶子项：子树不可能有 caret，深搜（FindFirst Descendants）
                // 在大树上一次 ~80ms，直接标 miss 回落（见 focused_is_leaf_item）。
                utimer.stamp("find-skipped-leaf");
                last_miss = format!("focused-leaf-skip cls='{}'", class_of(el));
            } else if let Some(child) = find_focus(&auto, el) {
                utimer.stamp("find-focused");
                if let Some((pt, seen)) = try_el(&child, fg_rc, wechat, "focused-desc") {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return (Some(pt), seen);
                }
                last_miss = format!("focused-desc-miss cls='{}'", class_of(&child));
            } else {
                utimer.stamp("find-focused-miss");
            }
        }

        if let Some(ref el) = hwnd_el {
            if let Some((pt, seen)) = try_el(el, fg_rc, wechat, "hwnd") {
                utimer.stamp("try-hwnd-hit");
                if co.is_ok() {
                    CoUninitialize();
                }
                return (Some(pt), seen);
            }
            utimer.stamp("try-hwnd-miss");
            if focused_is_leaf_item {
                utimer.stamp("find-skipped-leaf");
            } else if let Some(child) = find_focus(&auto, el) {
                utimer.stamp("find-hwnd2");
                if let Some((pt, seen)) = try_el(&child, fg_rc, wechat, "hwnd-focus") {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return (Some(pt), seen);
                }
                last_miss = format!("hwnd-focus-miss cls='{}'", class_of(&child));
            } else if last_miss.starts_with("no-focused") {
                utimer.stamp("find-hwnd2-miss");
                last_miss = format!("hwnd-no-kb-focus cls='{}'", class_of(el));
            }
        }

        if co.is_ok() {
            CoUninitialize();
        }
        (None, last_miss)
    }
}

/// 诊断：把定位链**每条分支的原始候选点**都跑一遍并打印（`--caret-probe` 用）。
///
/// 正常定位是「命中即返回」，出错时只能看到第一个命中的分支名，看不到其它分支
/// 到底给了什么。这个探针把所有分支并列输出（含是否通过 `caret_point_usable`），
/// 用来判断「哪条路其实拿得到真插入点，只是被顺序挡住了」。
#[cfg(windows)]
pub fn caret_branch_probe() -> Vec<(String, Option<(i32, i32)>, bool)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    type Row = (String, Option<(i32, i32)>, bool);
    fn add(
        out: &mut Vec<Row>,
        name: &str,
        p: Option<(i32, i32)>,
        fg_rc: Option<(i32, i32, i32, i32)>,
        wechat: bool,
    ) {
        let ok = p
            .map(|(x, y)| caret_point_usable(x, y, fg_rc, wechat))
            .unwrap_or(false);
        out.push((name.to_string(), p, ok));
    }
    let fg_rc = fg_rect();
    let wechat = is_wechat_fg();
    let mut out: Vec<Row> = Vec::new();
    // 上下文
    let cls = unsafe { hwnd_class_name(GetForegroundWindow()) };
    out.push((format!("fg cls='{cls}' rect={fg_rc:?} wechat={wechat}"), None, false));
    // gui 原始 rcCaret（看它的真实形状，判断「假 caret」长什么样）
    unsafe {
        let fg = GetForegroundWindow();
        let tid = GetWindowThreadProcessId(fg, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut info).is_ok() {
            out.push((
                format!(
                    "gui-raw hwndCaret={:?} cls='{}' rc=({},{},{},{}) hwndFocus={:?}",
                    info.hwndCaret.0,
                    hwnd_class_name(info.hwndCaret),
                    info.rcCaret.left,
                    info.rcCaret.top,
                    info.rcCaret.right,
                    info.rcCaret.bottom,
                    info.hwndFocus.0
                ),
                None,
                false,
            ));
        }
    }
    add(&mut out, "gui", gui_thread_caret(), fg_rc, wechat);
    add(&mut out, "imm", imm_caret_point(), fg_rc, wechat);
    add(&mut out, "msaa", msaa_caret_point(), fg_rc, wechat);
    let (uia, sub) = wait_uia_caret(800);
    add(&mut out, &format!("uia[{sub}]"), uia, fg_rc, wechat);
    add(&mut out, "cursor", cursor_screen_point(), fg_rc, wechat);
    out
}

#[cfg(not(windows))]
pub fn caret_branch_probe() -> Vec<(String, Option<(i32, i32)>, bool)> {
    Vec::new()
}

/// `GetGUIThreadInfo` 给出的 caret 是否「低可信」：形状合法，但**不随光标移动**。
///
/// Qt 自绘输入框是典型例子：企业微信（窗口类 `WeWorkWindow`）的 `rcCaret` 恒指输入框
/// 左侧同一个点，用户打十个字它也不动 —— 拿它当插入点等于永远贴输入框左沿
/// （实测 anchor x=856，而真光标在 1950）。这类宿主必须让 UIA TextPattern 先给真插入点，
/// gui 只留作最后兜底。
///
/// 判据用**窗口类**而不是 exe：同一个程序的不同窗口行为可以完全不同，
/// 按类名也便于以后把其它自绘宿主机型加进这张名单。
#[cfg(windows)]
fn gui_caret_low_trust() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let cls = hwnd_class_name(unsafe { GetForegroundWindow() }).to_ascii_lowercase();
    cls.starts_with("weworkwindow")
}

#[cfg(not(windows))]
fn gui_caret_low_trust() -> bool {
    false
}

#[cfg(windows)]
fn gui_thread_caret() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        if tid == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(tid, &mut info).ok()?;
        if info.hwndCaret.0.is_null() {
            return None;
        }
        if info.rcCaret.right <= info.rcCaret.left || info.rcCaret.bottom <= info.rcCaret.top {
            return None;
        }
        // 主窗客户区原点上的 1px「假 caret」不要；Chromium 的系统 caret 在窗口客户区任意处，要收。
        if info.hwndCaret == fg && info.rcCaret.left <= 2 && info.rcCaret.top <= 2 {
            return None;
        }
        let mut pt = POINT {
            x: info.rcCaret.left,
            y: info.rcCaret.bottom,
        };
        if !ClientToScreen(info.hwndCaret, &mut pt).as_bool() {
            return None;
        }
        if pt.x == 0 && pt.y == 0 {
            return None;
        }
        Some((pt.x, pt.y))
    }
}

/// Chromium 为中文 IME 调用 CreateCaret/SetCaretPos。GetCaretPos 的坐标相对 **拥有 caret 的 HWND**（hwndCaret），
/// 不能对 GetFocus() 做 ClientToScreen，否则会偏到控件/窗口左上。
#[cfg(windows)]
fn attached_caret() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCaretPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let fg_tid = GetWindowThreadProcessId(fg, None);
        if fg_tid == 0 {
            return None;
        }
        let my_tid = GetCurrentThreadId();
        if !AttachThreadInput(my_tid, fg_tid, true).as_bool() {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let _ = GetGUIThreadInfo(fg_tid, &mut info);
        let focus = GetFocus();
        let hwnd = if !info.hwndCaret.0.is_null() {
            info.hwndCaret
        } else {
            focus
        };
        let mut caret = POINT::default();
        let ok = !hwnd.0.is_null() && GetCaretPos(&mut caret).is_ok();
        let pt = if ok && (caret.x != 0 || caret.y != 0) && ClientToScreen(hwnd, &mut caret).as_bool()
        {
            Some((caret.x, caret.y))
        } else {
            None
        };
        let _ = AttachThreadInput(my_tid, fg_tid, false);
        pt
    }
}

/// 输入法候选框跟的就是这个点：ImmGetCompositionWindow / CandidateWindow。
/// 微信自绘输入、部分 Qt 不暴露 Win32 caret，但会把位置告诉 IMM。
#[cfg(windows)]
fn imm_caret_point() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::Ime::{
        ImmGetCandidateWindow, ImmGetCompositionWindow, ImmGetContext, ImmReleaseContext,
        CANDIDATEFORM, COMPOSITIONFORM, CFS_RECT,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };

    unsafe fn screen_from_client(
        hwnd: HWND,
        pt: POINT,
        rc: RECT,
        style: u32,
    ) -> Option<(i32, i32)> {
        let mut p = pt;
        if (style == CFS_RECT || (p.x == 0 && p.y == 0))
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            p.x = rc.left;
            p.y = rc.bottom;
        }
        if p.x == 0 && p.y == 0 {
            return None;
        }
        if !ClientToScreen(hwnd, &mut p).as_bool() {
            return None;
        }
        Some((p.x, p.y))
    }

    unsafe fn from_hwnd(hwnd: HWND) -> Option<(i32, i32)> {
        if hwnd.0.is_null() {
            return None;
        }
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return None;
        }
        let mut found = None;
        let mut cf = COMPOSITIONFORM::default();
        if ImmGetCompositionWindow(himc, &mut cf).as_bool() {
            found = screen_from_client(hwnd, cf.ptCurrentPos, cf.rcArea, cf.dwStyle);
        }
        if found.is_none() {
            let mut cand = CANDIDATEFORM::default();
            if ImmGetCandidateWindow(himc, 0, &mut cand).as_bool() {
                found = screen_from_client(hwnd, cand.ptCurrentPos, cand.rcArea, cand.dwStyle);
            }
        }
        let _ = ImmReleaseContext(hwnd, himc);
        found
    }

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        if tid == 0 {
            return None;
        }
        let my = GetCurrentThreadId();
        let attached = AttachThreadInput(my, tid, true).as_bool();
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let _ = GetGUIThreadInfo(tid, &mut info);
        let focus = GetFocus();
        let hwnds = [info.hwndCaret, info.hwndFocus, focus, fg];
        let mut out = None;
        for hwnd in hwnds {
            if let Some(pt) = from_hwnd(hwnd) {
                out = Some(pt);
                break;
            }
        }
        if attached {
            let _ = AttachThreadInput(my, tid, false);
        }
        out
    }
}

/// 输入法候选窗预留高度：绝大多数输入法优先贴光标下方展示，
/// 放不下才翻到上方。行内小窗默认站光标上方；只有和候选窗撞到同一侧时，
/// 才朝上或朝下多让出这个高度。
/// 单排候选约 60px；九宫格+工具条能到 250px 以上的极端情况暂不考虑，
/// 先保证常见情况不浮空。
#[cfg(windows)]
const INLINE_IME_RESERVE_H: i32 = 80;

/// 行内小窗定位：默认站光标上方；只有和输入法候选窗撞到同一侧时，
/// 才朝上或朝下多让出一个输入法高度（INLINE_IME_RESERVE_H）。
/// `ax, ay` 是光标锚点（ay 已是光标下方 +8）。
#[cfg(windows)]
fn inline_popup_rect(
    ax: i32,
    ay: i32,
    logical_w: f32,
    logical_h: f32,
    scale_x: f64,
    scale_y: f64,
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32, &'static str) {
    // 大输入框模式（微信/WorkBuddy）沿用主窗逻辑：本函数只管普通 caret 跟随。
    if PLACE_ON_BOX.load(Ordering::Relaxed) {
        let (x, y, pw, ph) = popup_rect(ax, ay, logical_w, logical_h, scale_x, scale_y, work);
        return (x, y, pw, ph, "on-box");
    }
    let pw = ((logical_w as f64 * scale_x).round() as i32).max(1);
    let ph = ((logical_h as f64 * scale_y).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    // 默认站上方（光标上方 8px 起往上摆），再整体上抬 `HUD_LIFT`：
    // 队列胶囊与补全卡片共用这个抬升量，两者才始终一个高度（2026-12-14 用户要求）。
    let lift = (crate::queue_hud::HUD_LIFT as f64 * scale_y).round() as i32;
    let mut x = ax;
    let mut y = ay - 8 - ph - lift;
    let mut side = "above";
    if y < wt {
        // 上方不够，被挤到下方。
        y = ay;
        side = "below-squeezed";
        if wb - ay >= INLINE_IME_RESERVE_H {
            // 输入法也在下方：同侧，朝下多让出一个输入法高度。
            y = ay + INLINE_IME_RESERVE_H;
            side = "below-squeezed-ime";
        }
        // 否则输入法在上方：不同侧，不用让。
    } else if wb - ay < INLINE_IME_RESERVE_H {
        // 输入法翻到上方，和我们同侧：再往上多让出一个输入法高度。
        y -= INLINE_IME_RESERVE_H;
        side = "above-shifted";
        if y < wt {
            // 上到顶了还放不下：朝下备选（输入法在上，无同侧冲突）。
            y = ay;
            side = "below-fallback";
        }
    }
    if x < wl {
        x = wl;
    }
    if y < wt {
        y = wt;
    }
    if x + pw > wr {
        x = (wr - pw).max(wl);
    }
    if y + ph > wb {
        y = (wb - ph).max(wt);
    }
    (x, y, pw, ph, side)
}

/// 行内小窗落位（`place_in_work` 的行内版：定位规则换成避让输入法）。
#[cfg(windows)]
/// 文档窗（设置/密码库）落点：光标所在屏居中，逻辑尺寸 → 物理 rect。
#[cfg(windows)]
pub fn document_rect(logical_w: f32, logical_h: f32) -> (i32, i32, i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let (work, (sx, sy)) = monitor_work_and_dpi(pt.x, pt.y);
        let pw = (logical_w as f64 * sx).round() as i32;
        let ph = (logical_h as f64 * sy).round() as i32;
        let (wl, wt, wr, wb) = work;
        let x = wl + ((wr - wl - pw) / 2).max(0);
        let y = wt + ((wb - wt - ph) / 2).max(0);
        (x, y, pw, ph)
    }
}

#[cfg(not(windows))]
pub fn document_rect(_logical_w: f32, _logical_h: f32) -> (i32, i32, i32, i32) {
    (0, 0, 780, 620)
}

/// 文档窗落点：窗口所在屏居中；尺寸用 **GPUI 自己的 scale**，
/// 避免跨 DPI 显示器时 GPUI 按另一套 scale 把窗口再缩一半。
#[cfg(windows)]
pub fn document_rect_for(
    raw: isize,
    logical_w: f32,
    logical_h: f32,
    scale: f32,
    anchor: Option<(i32, i32)>,
) -> (i32, i32, i32, i32) {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let pw = (logical_w * scale.max(0.5)).round() as i32;
    let ph = (logical_h * scale.max(0.5)).round() as i32;
    unsafe {
        // 有锚点（剪贴板弹窗中心）就落到那一屏；没有才用本窗当前所在屏。
        let mon = match anchor {
            Some((x, y)) => MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(HWND(raw as *mut _), MONITOR_DEFAULTTONEAREST),
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi as *mut MONITORINFO).as_bool() {
            let (wl, wt, wr, wb) = (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom);
            let x = wl + ((wr - wl - pw) / 2).max(0);
            let y = wt + ((wb - wt - ph) / 2).max(0);
            return (x, y, pw, ph);
        }
    }
    (0, 0, pw, ph)
}

#[cfg(not(windows))]
pub fn document_rect_for(
    _raw: isize,
    logical_w: f32,
    logical_h: f32,
    _scale: f32,
    _anchor: Option<(i32, i32)>,
) -> (i32, i32, i32, i32) {
    (0, 0, logical_w as i32, logical_h as i32)
}

/// 行内补全落点（逻辑尺寸 → 物理 rect），GPUI 侧用。
#[cfg(windows)]
pub fn inline_rect(logical_w: f32, logical_h: f32, ax: i32, ay: i32) -> (i32, i32, i32, i32) {
    let (work, (sx, sy)) = monitor_work_and_dpi(ax, ay);
    let (x, y, pw, ph, side) = inline_popup_rect(ax, ay, logical_w, logical_h, sx, sy, work);
    write_data_log(
        "inline_focus.log",
        &format!("inline-place side={side} x={x} y={y} pw={pw} ph={ph}"),
    );
    (x, y, pw, ph)
}

/// macOS：展开列表放光标下方（放不下翻到上方）；返回 AppKit `(x, 顶边, w, h)`。
#[cfg(target_os = "macos")]
pub fn inline_rect(logical_w: f32, logical_h: f32, ax: i32, ay: i32) -> (i32, i32, i32, i32) {
    let (x, top) = crate::mac_win::caret_card(ax, ay, mac_caret_h(), logical_w, logical_h, false);
    (x, top, logical_w as i32, logical_h as i32)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn inline_rect(_logical_w: f32, _logical_h: f32, _ax: i32, _ay: i32) -> (i32, i32, i32, i32) {
    (0, 0, 1, 1)
}


/// 输入法候选窗/工具条挡在浮窗位置上时的**一步**避让：优先抬到候选窗上方，
/// 上方放不下就挪到候选窗右侧。行内补全卡片与队列 HUD 共用同一规则。
#[cfg(windows)]
fn obstruction_avoid_step(
    x: i32,
    y: i32,
    pw: i32,
    ph: i32,
    work: (i32, i32, i32, i32),
    obstruction: (i32, i32, i32, i32),
) -> Option<(i32, i32, &'static str)> {
    let (_ol, ot, orr, _ob) = obstruction;
    let (_wl, wt, wr, _wb) = work;
    let ny = ot - 6 - ph;
    if ny >= wt {
        Some((x, ny, "above-obstruction"))
    } else {
        let nx = orr + 8;
        if nx + pw <= wr {
            Some((nx, y, "right-obstruction"))
        } else {
            None
        }
    }
}

/// 卡片位置上的「外来小浮层」：从 Z 序顶部往下枚举，停在宿主窗之前。
/// 这段里可见、和卡片相交、又不属于宿主进程的小窗，典型就是输入法候选窗/
/// 输入法工具条（TextInputHost / 搜狗 / QQ 拼音都是独立进程的小窗）。
#[cfg(windows)]
fn obstruction_rect(x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetTopWindow, GetWindow, GetWindowRect, GetWindowThreadProcessId,
        IsWindowVisible, GW_HWNDNEXT,
    };
    unsafe {
        let fg = GetForegroundWindow();
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        let me = std::process::id();
        let mut cur = GetTopWindow(None).ok();
        while let Some(win) = cur {
            if win.0.is_null() {
                break;
            }
            // 走到宿主窗就停：它下面的是「被宿主盖住」的窗，不会挡在卡片上。
            if win == fg {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(win, Some(&mut pid));
            if pid != me && pid != fg_pid && IsWindowVisible(win).as_bool() {
                let mut rc = RECT::default();
                if GetWindowRect(win, &mut rc).is_ok() {
                    let (l, t0, r, b) = (rc.left, rc.top, rc.right, rc.bottom);
                    let (ww, wh) = (r - l, b - t0);
                    // 只躲小浮层；全屏/大窗是宿主或桌面，躲不完也不该躲。
                    if ww > 0 && wh > 0 && wh <= 320 && ww <= 1000 && r > x && l < x + w
                        && b > y && t0 < y + h
                    {
                        return Some((l, t0, r, b));
                    }
                }
            }
            cur = GetWindow(win, GW_HWNDNEXT).ok();
        }
        None
    }
}

/// caret 附近是否有外来小浮层（输入法候选窗/工具条）。
///
/// **只用于判断“当前是组字态还是已提交文本”**，不参与吞键、不控制卡片显隐。
/// 组字态下不能发合成退格（会把输入法搅坏），只能直接用完整命中替换组字串。
#[cfg(windows)]
pub fn ime_overlay_near(ax: i32, ay: i32) -> bool {
    let m = 180;
    obstruction_rect(ax - m, ay - m, m * 2, m * 2).is_some()
}

#[cfg(not(windows))]
pub fn ime_overlay_near(_ax: i32, _ay: i32) -> bool {
    false
}

/// 单行补全提示卡落点：光标右上角（右移 16 逻辑px，底边贴光标底边）。
/// 只要求「在光标附近」，越界时翻到左上/下方。
#[cfg(windows)]
pub fn inline_preview_rect(
    logical_w: f32,
    logical_h: f32,
    ax: i32,
    ay: i32,
) -> (i32, i32, i32, i32) {
    let (work, (sx, sy)) = monitor_work_and_dpi(ax, ay);
    let pw = ((logical_w as f64 * sx).round() as i32).max(1);
    let ph = ((logical_h as f64 * sy).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    let gap = (16.0 * sx).round() as i32;
    // 与展开态同一套抬升（见 inline_popup_rect）：卡片整体上移，胶囊跟着走。
    let lift = (crate::queue_hud::HUD_LIFT as f64 * sy).round() as i32;
    let mut x = ax + gap;
    let mut y = ay - 8 - ph - lift;
    let mut side = "above-right";
    if x + pw > wr {
        x = ax - pw - gap;
        side = "above-left";
    }
    if x < wl {
        x = wl;
    }
    if y < wt {
        y = ay + 8;
        side = "below-right";
        if y + ph > wb {
            y = (wb - ph).max(wt);
        }
    }
    // 输入法候选窗/工具条压在同一位置时：抬到它上方；上面放不下就挪到它右侧。
    for _ in 0..2 {
        let Some(obs) = obstruction_rect(x, y, pw, ph) else {
            break;
        };
        let Some((nx, ny, s)) = obstruction_avoid_step(x, y, pw, ph, work, obs) else {
            break;
        };
        x = nx;
        y = ny;
        side = s;
    }
    write_data_log(
        "inline_focus.log",
        &format!("inline-preview side={side} x={x} y={y} pw={pw} ph={ph}"),
    );
    (x, y, pw, ph)
}

/// macOS：收起态提示卡放光标右上方（放不下翻到下方）；返回 AppKit `(x, 顶边, w, h)`。
#[cfg(target_os = "macos")]
pub fn inline_preview_rect(
    logical_w: f32,
    logical_h: f32,
    ax: i32,
    ay: i32,
) -> (i32, i32, i32, i32) {
    let (x, top) = crate::mac_win::caret_card(ax, ay, mac_caret_h(), logical_w, logical_h, true);
    (x, top, logical_w as i32, logical_h as i32)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn inline_preview_rect(
    _logical_w: f32,
    _logical_h: f32,
    _ax: i32,
    _ay: i32,
) -> (i32, i32, i32, i32) {
    (0, 0, 1, 1)
}

/// 队列 HUD 的落位：**抬到插入点所在文本行的上方**，不是压在行内。
///
/// 为什么不直接复用 `inline_preview_rect`：那个偏移（`ay - 8 - ph`）是按行内卡片
/// （32/92 高、贴行上沿）调的；HUD 只有 22 高，实测会压在文字行上（2026-12-14 现场）。
/// 这里在同样的锚点基础上多抬一行文本高度，保证胶囊整个落在文字上方；
/// 屏幕顶端放不下就翻到插入点下方。
#[cfg(windows)]
pub fn queue_hud_rect(
    logical_w: f32,
    logical_h: f32,
    ax: i32,
    ay: i32,
) -> (i32, i32, i32, i32) {
    let (work, (sx, sy)) = monitor_work_and_dpi(ax, ay);
    let pw = ((logical_w as f64 * sx).round() as i32).max(1);
    let ph = ((logical_h as f64 * sy).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    let gap = (10.0 * sx).round() as i32;
    // 和「补全卡片位」用同一公式：光标上方 8px 起、再整体上抬 HUD_LIFT。
    // 这样补全卡片出现/消失时，胶囊只是平移，不会跳高度。
    let lift = (crate::queue_hud::HUD_LIFT as f64 * sy).round() as i32;
    let mut x = ax + gap;
    let mut y = ay - 8 - ph - lift;
    if x + pw > wr {
        x = ax - pw - gap;
    }
    if x < wl {
        x = wl;
    }
    if y < wt {
        y = ay + 6;
    }
    if y + ph > wb {
        y = (wb - ph).max(wt);
    }
    // 输入法候选窗/工具条压在同一位置时，和行内补全卡片一样避让：
    // 抬到候选窗上方；上面放不下就挪到它右侧。
    for _ in 0..2 {
        let Some(obs) = obstruction_rect(x, y, pw, ph) else {
            break;
        };
        let Some((nx, ny, _s)) = obstruction_avoid_step(x, y, pw, ph, work, obs) else {
            break;
        };
        x = nx;
        y = ny;
    }
    (x, y, pw, ph)
}

/// macOS：HUD 落在插入点所在文本行上方（放不下翻到下方）；返回 AppKit `(x, 顶边, w, h)`。
/// 全程只用 CG 显示器查询，逻辑线程也能调（算 beside_hud / 帧签名都在那条线程）。
#[cfg(target_os = "macos")]
pub fn queue_hud_rect(
    logical_w: f32,
    logical_h: f32,
    ax: i32,
    ay: i32,
) -> (i32, i32, i32, i32) {
    mac_hud_geom(
        logical_w,
        logical_h,
        ax,
        ay,
        mac_caret_h().round() as i32,
        mac_work_cg(ax, ay),
        crate::mac_ax::main_screen_height(),
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn queue_hud_rect(
    _logical_w: f32,
    _logical_h: f32,
    _ax: i32,
    _ay: i32,
) -> (i32, i32, i32, i32) {
    (0, 0, 1, 1)
}

/// macOS 菜单栏高度（pt）：CG 显示器边界不扣它，落位时手动让开。
#[cfg(target_os = "macos")]
const MAC_MENU_BAR: i32 = 25;

/// 点 `(x, y)`（CG）所在屏的工作区 `(l, t, r, b)`（CG，已让开菜单栏）；查不到为 None。
#[cfg(target_os = "macos")]
fn mac_work_cg(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    crate::mac_ax::display_bounds_at(x as f64 + 1.0, y as f64 + 1.0).map(|(l, t, r, b)| {
        (l as i32, t as i32 + MAC_MENU_BAR, r as i32, b as i32)
    })
}

/// HUD 几何纯计算（CG 坐标进，AppKit `(x, 顶边, w, h)` 出，便于单测）。
/// `(ax, ay)` 为插入点左缘/顶边（CG，y 向下），`caret_h` 为行高；
/// 规则与 Windows `queue_hud_rect` 同口径：光标上方 8px 起再抬 HUD_LIFT，
/// 右侧放不下翻左侧，顶部放不下翻到插入点下方。
#[cfg(any(target_os = "macos", test))]
fn mac_hud_geom(
    logical_w: f32,
    logical_h: f32,
    ax: i32,
    ay: i32,
    caret_h: i32,
    work: Option<(i32, i32, i32, i32)>,
    main_h: f64,
) -> (i32, i32, i32, i32) {
    let pw = (logical_w.round() as i32).max(1);
    let ph = (logical_h.round() as i32).max(1);
    let gap = 10;
    let lift = crate::queue_hud::HUD_LIFT.round() as i32;
    let mut x = ax + gap;
    let mut y = ay - 8 - ph - lift;
    if let Some((wl, wt, wr, wb)) = work {
        if x + pw > wr {
            x = ax - pw - gap;
        }
        if x < wl {
            x = wl;
        }
        if y < wt {
            y = ay + caret_h.max(8) + 6;
        }
        if y + ph > wb {
            y = (wb - ph).max(wt);
        }
    }
    (x, (main_h - y as f64).round() as i32, pw, ph)
}

/// 行内补全卡片贴到队列 HUD 的**右侧、上下居中**（HUD 位置保持不动，卡片从
/// 右侧出现）。右侧放不下才翻到 HUD 左侧，再钳进工作区。
#[cfg(windows)]
pub fn inline_rect_beside_hud(
    hud: (i32, i32, i32, i32),
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    // 入参是矩形 (x, y, w, h)（同 queue_hud_rect 返回值），先换算成边坐标。
    let (hx, hy, hw, hh) = hud;
    let (hl, ht, hr, hb) = (hx, hy, hx + hw, hy + hh);
    let (work, (sx, sy)) = monitor_work_and_dpi(hl, ht);
    let pw = ((logical_w as f64 * sx).round() as i32).max(1);
    let ph = ((logical_h as f64 * sy).round() as i32).max(1);
    let (wl, wt, wr, wb) = work;
    let gap = (8.0 * sx).round() as i32;
    let x = beside_hud_x(hl, hr, pw, gap, wl, wr);
    let mut y = ht + ((hb - ht - ph) / 2);
    if y + ph > wb {
        y = (wb - ph).max(wt);
    }
    if y < wt {
        y = wt;
    }
    let side = if x >= hr + gap {
        "beside-hud-right"
    } else {
        "beside-hud-left"
    };
    write_data_log(
        "inline_focus.log",
        &format!("inline-preview side={side} x={x} y={y} pw={pw} ph={ph}"),
    );
    (x, y, pw, ph)
}

/// macOS：补全卡片贴 HUD 右侧、上下居中（右侧放不下翻左侧）。
/// 入参 `hud` 是 `queue_hud_rect` 的 AppKit `(x, 顶边, w, h)`；返回同口径。
#[cfg(target_os = "macos")]
pub fn inline_rect_beside_hud(
    hud: (i32, i32, i32, i32),
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    let main_h = crate::mac_ax::main_screen_height();
    let cg_top = (main_h - hud.1 as f64).round() as i32;
    mac_beside_hud_geom(hud, logical_w, logical_h, mac_work_cg(hud.0, cg_top))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn inline_rect_beside_hud(
    _hud: (i32, i32, i32, i32),
    _logical_w: f32,
    _logical_h: f32,
) -> (i32, i32, i32, i32) {
    (0, 0, 1, 1)
}

/// 贴 HUD 的几何纯计算：`work` 只用左右边界（CG 与 AppKit 横坐标相同）。
#[cfg(any(target_os = "macos", test))]
fn mac_beside_hud_geom(
    hud: (i32, i32, i32, i32),
    logical_w: f32,
    logical_h: f32,
    work: Option<(i32, i32, i32, i32)>,
) -> (i32, i32, i32, i32) {
    let (hx, htop, hw, hh) = hud;
    let pw = (logical_w.round() as i32).max(1);
    let ph = (logical_h.round() as i32).max(1);
    let gap = 8;
    let mut x = hx + hw + gap;
    if let Some((wl, _, wr, _)) = work {
        if x + pw > wr {
            x = hx - pw - gap;
        }
        if x < wl {
            x = wl;
        }
        if x + pw > wr {
            x = (wr - pw).max(wl);
        }
    }
    // 上下居中：卡片顶边 = HUD 顶边 - (HUD 高 - 卡片高)/2（AppKit y 向上）。
    (x, htop - (hh - ph) / 2, pw, ph)
}

/// HUD 旁的水平落位纯计算：**优先右侧**，右侧越出工作区才翻到左侧。
#[cfg(windows)]
fn beside_hud_x(hl: i32, hr: i32, pw: i32, gap: i32, wl: i32, wr: i32) -> i32 {
    let mut x = hr + gap;
    if x + pw > wr {
        x = hl - pw - gap;
    }
    if x < wl {
        x = wl;
    }
    if x + pw > wr {
        x = (wr - pw).max(wl);
    }
    x
}



/// Shell 前台时返回其**根窗口**句柄（用于把弹窗插到它之上）；
/// 非 Shell 前台或取不到时返回 None。对齐 WPF `GetAncestor(fg, GA_ROOT)`。
#[cfg(windows)]
fn shell_insert_after(me: windows::Win32::Foundation::HWND) -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetForegroundWindow, GA_ROOT};
    if !is_shell_foreground() {
        return None;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == me {
            return None;
        }
        let root = GetAncestor(fg, GA_ROOT);
        let after = if root.0.is_null() { fg } else { root };
        if after == me {
            None
        } else {
            Some(after)
        }
    }
}





/// UIA 回退读对话框当前文件夹：遍历子树找 ValuePattern 的目录路径
/// （地址栏 ComboBox 的 Value 即使面包屑显示「桌面」也常是全路径）。
/// 对齐 WPF `TryReadCurrentFolder` 的 UIA 回退段。注入失败时用。
#[cfg(windows)]
pub fn uia_dialog_folder(dialog_hwnd: isize) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern,
        TreeScope_Children, UIA_ValuePatternId,
    };

    if dialog_hwnd == 0 {
        return None;
    }
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(_) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return None;
                }
            };
        let done = |v: Option<String>| {
            if co.is_ok() {
                CoUninitialize();
            }
            v
        };
        let root = match auto.ElementFromHandle(HWND(dialog_hwnd as *mut _)) {
            Ok(e) => e,
            Err(_) => return done(None),
        };
        // BFS 遍历，最多 200 个节点（地址栏通常在前两层）。
        let mut queue: std::collections::VecDeque<IUIAutomationElement> =
            std::collections::VecDeque::new();
        queue.push_back(root);
        let mut seen = 0;
        while let Some(el) = queue.pop_front() {
            seen += 1;
            if seen > 200 {
                break;
            }
            // ValuePattern 的值若是现存目录，就是答案。
            if let Ok(vp) =
                el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            {
                if let Ok(v) = vp.CurrentValue() {
                    let s = v.to_string();
                    let trimmed = s.trim().trim_matches('"');
                    if !trimmed.is_empty()
                        && std::path::Path::new(trimmed).is_dir()
                    {
                        return done(Some(trimmed.to_string()));
                    }
                }
            }
            let true_cond = match auto.CreateTrueCondition() {
                Ok(c) => c,
                Err(_) => continue,
            };
            if let Ok(children) = el.FindAll(TreeScope_Children, &true_cond) {
                let n = children.Length().unwrap_or(0);
                for i in 0..n {
                    if let Ok(c) = children.GetElement(i) {
                        queue.push_back(c);
                    }
                }
            }
        }
        done(None)
    }
}

#[cfg(not(windows))]
pub fn uia_dialog_folder(_dialog_hwnd: isize) -> Option<String> {
    None
}

/// 选文件对话框里**把某个文件在列表视图中选中**（UIA 真选中，不是只填文件名）。
///
/// 现代（Vista+）文件对话框的文件列表是 DirectUIHWND，Win32 消息无法定位条目；
/// UIA 的 SelectionItemPattern 是官方通道。找不到同名项返回 false。
#[cfg(windows)]
pub fn uia_select_file(dialog_hwnd: isize, file_name: &str) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationScrollItemPattern,
        IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_ScrollItemPatternId,
        UIA_SelectionItemPatternId,
    };

    if dialog_hwnd == 0 || file_name.is_empty() {
        return false;
    }
    let want = file_name.to_lowercase();
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation = match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        {
            Ok(v) => v,
            Err(_) => {
                if co.is_ok() {
                    CoUninitialize();
                }
                return false;
            }
        };
        let done = |v: bool| {
            if co.is_ok() {
                CoUninitialize();
            }
            v
        };
        let root: IUIAutomationElement =
            match auto.ElementFromHandle(HWND(dialog_hwnd as *mut _)) {
                Ok(e) => e,
                Err(_) => return done(false),
            };
        let all = match auto.CreateTrueCondition() {
            Ok(c) => c,
            Err(_) => return done(false),
        };
        // 一次 Descendants 抓全子树（文件列表条目也在内），逐个比 Name。
        let coll = match root.FindAll(TreeScope_Descendants, &all) {
            Ok(c) => c,
            Err(_) => return done(false),
        };
        let n = coll.Length().unwrap_or(0).min(4000);
        let mut hit: Option<IUIAutomationElement> = None;
        for i in 0..n {
            let Ok(el) = coll.GetElement(i) else { continue };
            let Ok(name) = el.CurrentName() else { continue };
            if name.to_string().to_lowercase() == want {
                hit = Some(el);
                break;
            }
        }
        let Some(el) = hit else {
            fj_ilog("uia_select_file: 列表里没找到同名项");
            return done(false);
        };
        let mut ok = false;
        if let Ok(sel) =
            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        {
            ok = sel.Select().is_ok();
        }
        if let Ok(sc) = el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(
            UIA_ScrollItemPatternId,
        ) {
            let _ = sc.ScrollIntoView();
        }
        fj_ilog(&format!("uia_select_file: name={file_name} selected={ok}"));
        done(ok)
    }
}

#[cfg(not(windows))]
pub fn uia_select_file(_dialog_hwnd: isize, _file_name: &str) -> bool {
    false
}

#[cfg(windows)]
fn fj_ilog(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("clipx_inject.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[fj {}] {msg}", clipx_core::time::hms_now());
    }
}

#[cfg(not(windows))]
fn fj_ilog(_msg: &str) {}

/// 对话框矩形（物理像素，左/上/右/下），窗口已销毁或取不到返回 None。
#[cfg(windows)]
pub fn dialog_rect(anchor: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};

    if anchor == 0 {
        return None;
    }
    unsafe {
        let h = HWND(anchor as *mut _);
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut rc = RECT::default();
        if GetWindowRect(h, &mut rc).is_err() {
            return None;
        }
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

/// mac：anchor 是宿主 pid，矩形为 CG 坐标（左上原点、y 向下）。
#[cfg(target_os = "macos")]
pub fn dialog_rect(anchor: isize) -> Option<(i32, i32, i32, i32)> {
    crate::mac_filejump::panel_rect(anchor)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn dialog_rect(_anchor: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

/// 对话框是否还活着（销毁即 false，Picker 应跟着关闭）。
#[cfg(windows)]
pub fn dialog_alive(anchor: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    if anchor == 0 {
        return false;
    }
    unsafe { IsWindow(Some(HWND(anchor as *mut _))).as_bool() }
}

#[cfg(target_os = "macos")]
pub fn dialog_alive(anchor: isize) -> bool {
    crate::mac_filejump::panel_alive(anchor)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn dialog_alive(_anchor: isize) -> bool {
    false
}

/// FileJump Picker 停靠定位（对齐 WPF `FileJumpPickerDockPlacement`）：
/// 右 → 左 → 底部居中 → 工作区夹紧（物理像素，gap=4，y 与框顶对齐）。
/// 显示器取对话框中心所在屏；anchor 无效时跟光标。
/// Picker 重算停靠（对话框移动/缩放跟随用，对齐 WPF `TryRealtimeDockFollow`）：
/// 用 Picker 当前物理尺寸重跑 dock 规则，位置不变则跳过；
/// 对话框已死返回 false（调用方关闭 Picker）。
/// SetWindowPos 不抢焦点不改层级（NOZORDER|NOACTIVATE|NOSIZE）。
#[cfg(windows)]
pub fn redock_picker(anchor: isize) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    let hwnd = crate::mouse_hook::FJ_HWND.load(std::sync::atomic::Ordering::SeqCst);
    if hwnd == 0 {
        return true;
    }
    let Some((l, t, r, b)) = dialog_rect(anchor) else {
        return false;
    };
    unsafe {
        let h = HWND(hwnd as *mut _);
        let mut rc = RECT::default();
        if GetWindowRect(h, &mut rc).is_err() {
            return true;
        }
        let pw = rc.right - rc.left;
        let ph = rc.bottom - rc.top;
        if pw <= 0 || ph <= 0 {
            return true;
        }
        let center = POINT {
            x: (l + r) / 2,
            y: (t + b) / 2,
        };
        let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi as *mut MONITORINFO).as_bool() {
            return true;
        }
        let work = mi.rcWork;
        let (x, y) = clipx_filejump::dock::dock_position(
            (l, t, r, b),
            pw,
            ph,
            (work.left, work.top, work.right, work.bottom),
        );
        if x == rc.left && y == rc.top {
            return true;
        }
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        true
    }
}

#[cfg(target_os = "macos")]
pub fn redock_picker(anchor: isize) -> bool {
    let hwnd = crate::mouse_hook::FJ_HWND.load(std::sync::atomic::Ordering::SeqCst);
    if hwnd == 0 {
        return true;
    }
    let Some(rect) = dialog_rect(anchor) else {
        return false;
    };
    crate::mac_win::redock_cg(hwnd, rect);
    true
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn redock_picker(_anchor: isize) -> bool {
    true
}




#[cfg(windows)]
pub fn foreground_hwnd() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow().0 as isize }
}

/// 最近一次左键落点（同一前台窗口 + 非自家进程 + 落在窗内 + 30 分钟内）。
/// 通用「输入会话」的位置来源：无真实 caret 的宿主用它替代按应用布局估算。
#[cfg(windows)]
pub fn last_click_in_foreground() -> Option<(isize, i32, i32, std::time::Instant)> {
    let (click_fg, x, y, at) = crate::mouse_hook::last_click_stamp()?;
    let fg = foreground_hwnd();
    if fg == 0 || click_fg != fg || window_is_own_process(fg) {
        return None;
    }
    if at.elapsed() > std::time::Duration::from_secs(30 * 60) {
        return None;
    }
    if !caret_point_usable(x, y, fg_rect(), false) {
        return None;
    }
    Some((fg, x, y, at))
}

/// 最近一次候选选区手势（拖选/双击选词收笔点）：同一前台窗、非自家进程、
/// 非 Shell、落点在前台窗内。是否真完成了文本复制由逻辑层再判定。
#[cfg(windows)]
pub fn last_selection_gesture_in_foreground() -> Option<(isize, i32, i32, std::time::Instant)> {
    let (gesture_fg, x, y, at) = crate::mouse_hook::last_selection_gesture()?;
    let fg = foreground_hwnd();
    if fg == 0 || gesture_fg != fg || window_is_own_process(fg) || is_shell_foreground() {
        return None;
    }
    let rect = fg_rect()?;
    if !point_in_box_margin((x, y), rect, 24) {
        return None;
    }
    Some((fg, x, y, at))
}

/// macOS：手势发生在当前前台应用里（pid 相同），且不是自家窗口。
/// 不再校验落点是否在前台窗内：mac 鼠标监听记账时已排除自家窗口，
/// 而取前台窗矩形要走 AX，不值得在逻辑线程上为它付一次 IPC。
#[cfg(target_os = "macos")]
pub fn last_selection_gesture_in_foreground() -> Option<(isize, i32, i32, std::time::Instant)> {
    let (gesture_fg, x, y, at) = crate::mouse_hook::last_selection_gesture()?;
    let fg = foreground_hwnd();
    if fg == 0 || gesture_fg != fg || window_is_own_process(fg) {
        return None;
    }
    Some((fg, x, y, at))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn last_selection_gesture_in_foreground() -> Option<(isize, i32, i32, std::time::Instant)> {
    None
}

/// macOS：最近左键落点（同一前台应用、非自家、30 分钟内）。
#[cfg(target_os = "macos")]
pub fn last_click_in_foreground() -> Option<(isize, i32, i32, std::time::Instant)> {
    let (click_fg, x, y, at) = crate::mouse_hook::last_click_stamp()?;
    let fg = foreground_hwnd();
    if fg == 0 || click_fg != fg || window_is_own_process(fg) {
        return None;
    }
    if at.elapsed() > std::time::Duration::from_secs(30 * 60) {
        return None;
    }
    Some((fg, x, y, at))
}

/// 悬浮环呼出时面板的锚点（面板左上角）：贴在球的空旷一侧、顶边与球对齐。
/// `(bx, by)` 为球本体左上角（物理像素），`ball_w` 为球逻辑直径（随尺寸档变化）；
/// 落位时 `popup_rect` 再钳进工作区。
#[cfg(windows)]
pub fn popup_anchor_beside_ball(bx: i32, by: i32, popup_w: f32, ball_w: f32) -> (i32, i32) {
    let ((l, _, r, _), (scale, _)) = monitor_work_and_dpi(bx + 1, by + 1);
    let px_of = |v: f32| (v as f64 * scale).round() as i32;
    let x = crate::float_ball::popup_x_beside_ball(
        bx,
        px_of(ball_w),
        px_of(popup_w),
        (l + r) / 2,
        px_of(crate::float_ball::POPUP_GAP),
    );
    (x, by)
}

/// macOS：`(bx, by)` 为球本体顶边左角；返回同口径锚点（`mac_win::place` 落位时钳屏）。
/// 屏幕中线用 CG 显示器边界（横坐标两套口径一致），逻辑线程可调。
#[cfg(target_os = "macos")]
pub fn popup_anchor_beside_ball(bx: i32, by: i32, popup_w: f32, ball_w: f32) -> (i32, i32) {
    let cg_y = crate::mac_ax::main_screen_height() - by as f64 + 1.0;
    let mid = crate::mac_ax::display_bounds_at(bx as f64 + 1.0, cg_y)
        .map(|(l, _, r, _)| ((l + r) / 2.0).round() as i32)
        .unwrap_or(bx);
    let x = crate::float_ball::popup_x_beside_ball(
        bx,
        ball_w.round() as i32,
        popup_w.round() as i32,
        mid,
        crate::float_ball::POPUP_GAP.round() as i32,
    );
    (x, by)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn popup_anchor_beside_ball(bx: i32, by: i32, _popup_w: f32, _ball_w: f32) -> (i32, i32) {
    (bx, by)
}

/// macOS 没有微信/企业微信自绘输入框的几何估算：点击落点一律认。
#[cfg(target_os = "macos")]
pub fn session_click_in_estimated_input(_x: i32, _y: i32) -> bool {
    true
}

/// macOS 没有 Windows 的 Shell 前台概念（开始菜单/任务栏搜索）。
#[cfg(target_os = "macos")]
pub(crate) fn is_shell_foreground() -> bool {
    false
}

/// 微信/企业微信主聊天窗的通用输入会话是否落在估算输入框内。
/// 微信仍保留几何兜底；企业微信只用 TSF 真 caret，拿不到就隐藏浮窗，
/// 不再用「点了窗口任意位置 + 打字」充当输入会话（否则会钉在无光标位置）。
#[cfg(windows)]
pub fn session_click_in_estimated_input(x: i32, y: i32) -> bool {
    let fg = foreground_hwnd();
    if fg == 0 || window_is_own_process(fg) {
        return false;
    }
    if is_wework_fg() {
        return false;
    }
    if is_wechat_fg() {
        return fg_rect()
            .map(|r| point_in_box_margin((x, y), wechat_input_box(r), 48))
            .unwrap_or(false);
    }
    true
}

/// 窗口是否属于本进程（Picker / 设置窗 / 剪贴板主窗 / 托盘隐藏宿主）。
/// 用于把"焦点落在自己家窗口"从"用户离开了当前界面"里摘出去。
#[cfg(windows)]
pub fn window_is_own_process(hwnd: isize) -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(windows::Win32::Foundation::HWND(hwnd as *mut _), Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

/// 诊断摘要：句柄是否有效/可见/矩形/类名。`CLIPX_DEBUG` 下的显隐日志用。
#[cfg(windows)]
pub fn hwnd_summary(raw: isize) -> String {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowRect, IsWindow, IsWindowVisible,
    };
    if raw == 0 {
        return "raw=0".into();
    }
    let hwnd = HWND(raw as *mut _);
    unsafe {
        let mut rect = RECT::default();
        let rect_ok = GetWindowRect(hwnd, &mut rect).is_ok();
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        format!(
            "raw={raw:#x} is={} vis={} rect_ok={rect_ok} rect=({},{},{},{}) class={}",
            IsWindow(Some(hwnd)).as_bool(),
            IsWindowVisible(hwnd).as_bool(),
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            String::from_utf16_lossy(&class[..n.min(class.len())]),
        )
    }
}

#[cfg(not(windows))]
pub fn hwnd_summary(_raw: isize) -> String {
    String::new()
}

/// macOS：`hwnd` 是前台应用 pid；是本进程（自家浮窗/设置窗）就算自家。
#[cfg(target_os = "macos")]
pub fn window_is_own_process(hwnd: isize) -> bool {
    hwnd > 0 && hwnd as u32 == std::process::id()
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn window_is_own_process(_hwnd: isize) -> bool {
    false
}

#[cfg(windows)]
pub fn foreground_is_file_dialog() -> bool {
    let h = foreground_hwnd();
    h != 0
        && clipx_filejump::dialog::win::classify_hwnd(h)
            .map(|k| k != clipx_filejump::DialogKind::NotDialog)
            .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn foreground_is_file_dialog() -> bool {
    false
}


/// 粘贴前把前台抢回呼出时的目标窗（对齐 WPF SetForegroundWindowAggressive）。
#[cfg(windows)]
pub fn restore_foreground(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
    };

    if hwnd == 0 {
        return;
    }
    let target = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(target)).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        if fg == target {
            return;
        }
        let cur = GetCurrentThreadId();
        let mut fg_pid = 0u32;
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, Some(&mut fg_pid))
        };
        let mut target_pid = 0u32;
        let target_tid = GetWindowThreadProcessId(target, Some(&mut target_pid));
        let attach_fg = fg_tid != 0 && fg_tid != cur;
        let attach_target = target_tid != 0 && target_tid != cur && target_tid != fg_tid;
        if attach_fg {
            let _ = AttachThreadInput(cur, fg_tid, true);
        }
        if attach_target {
            let _ = AttachThreadInput(cur, target_tid, true);
        }
        let _ = SetForegroundWindow(target);
        if attach_target {
            let _ = AttachThreadInput(cur, target_tid, false);
        }
        if attach_fg {
            let _ = AttachThreadInput(cur, fg_tid, false);
        }
    }
}

/// 普通窗口（设置窗口）show 后确保到最前：winit 的 show 不绕过前台锁，
/// 呼出时前台是别的进程，窗口会落在底部或被遮挡。
///
/// 两个坑：一是新建窗口后 winit 仍会补一次 SetWindowPos（首帧/DPI 落定），
/// 过早置顶会被它覆盖回底部，故延迟到窗口稳定后再动手；二是本进程若从未当过
/// 前台进程（首次打开），SetForegroundWindow 会被驳回，需 Alt 键 hack 造一次
/// 用户输入。拿到前台后降回普通 z 序；始终拿不到就保持 TOPMOST 兜底
///（窗口生命周期短，关闭即销毁，不会长期挡住别的窗口）。
#[cfg(windows)]
pub fn activate_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    std::thread::Builder::new()
        .name("clipx-activate".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            try_activate(hwnd);
            if foreground_is(hwnd) {
                release_topmost(hwnd);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
            try_activate(hwnd);
            if foreground_is(hwnd) {
                release_topmost(hwnd);
            }
        })
        .ok();
}

#[cfg(windows)]
fn foreground_is(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow().0 as isize == hwnd }
}

/// 文档型窗口收编（设置窗 / 登录解锁弹窗）：摘 message-only owner + 显式
/// `WS_EX_APPWINDOW`。
///
/// 背景：`with_window_attributes_hook` 把浮窗 owner（治任务栏一闪）挂到了
/// **所有** Slint 窗口上，文档窗被误伤出三宗罪——不进任务栏、`CW_USEDEFAULT`
/// 对被拥窗口非法而退化为 (0,0)（主屏左上角）、不抢前台（垫底）。owner 对
/// 顶层窗口就是 `GWL_HWNDPARENT`（名字带 Parent 是历史误导），置 0 即摘除。
///
/// **同步写活不下来**：winit 的 refresh_window_state 会整段重写 exstyle
///（首帧/DPI 落定/任何 SetWindowPos 都触发），故除首枪外延迟补三枪（幂等，
/// 窗口销毁则退场）。owner 是建窗属性、没人回头重写，摘一次就永久生效
///（任务栏项随之出现，APPWINDOW 只是额外保险）。
/// 句柄由调用方经 `find_window_by_title` 拿——raw_window_handle 对事件循环
/// 内新建的窗口返回 None（实测 `hwnd_of=none`）。
///
/// 按 HWND 收编文档型窗口（调用方经 `find_window_by_title` 拿句柄）。
#[cfg(windows)]
pub fn unown_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unown_once(HWND(hwnd as *mut _), "open");
    let _ = std::thread::Builder::new()
        .name("clipx-unown".into())
        .spawn(move || {
            for delay_ms in [300u64, 900, 1800] {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                unsafe {
                    use windows::Win32::Foundation::HWND;
                    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
                    if !IsWindow(Some(HWND(hwnd as *mut _))).as_bool() {
                        append_debug_log("unown_debug.log", "retry: 窗口已销毁，退场");
                        return;
                    }
                }
                unown_once(HWND(hwnd as *mut _), "retry");
            }
            // 出生风暴全部打完后的存活核对：样式真落下了才叫收编完成。
            std::thread::sleep(std::time::Duration::from_millis(600));
            unsafe {
                let ex = GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_EXSTYLE);
                append_debug_log(
                    "unown_debug.log",
                    &format!("final hwnd={:x} ex={:x} appwindow={}", hwnd, ex, ex & 0x40000 != 0),
                );
            }
        });
}

#[cfg(not(windows))]
pub fn unown_hwnd(_hwnd: isize) {}

/// 文档型窗口出生后的收编总入口（事件循环 `show` 后立刻调）：
/// 后台等一拍再找窗——Win32 可见性要到下一拍才落定，同帧 find 永远扑空
///（此前「激活从未生效、窗口垫底」的根因正是它），然后按标题找 →
/// 摘 owner（任务栏项/定位/前台三宗罪一起治）+ `activate_window` 抢前台。
#[cfg(windows)]
pub fn adopt_document_window(title: &str) {
    let title = title.to_string();
    let _ = std::thread::Builder::new()
        .name("clipx-adopt-win".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            let Some(hwnd) = find_window_by_title(&title) else {
                append_debug_log("unown_debug.log", &format!("find 扑空：{title}"));
                return;
            };
            unown_hwnd(hwnd);
            activate_window(hwnd);
        });
}

#[cfg(not(windows))]
pub fn adopt_document_window(_title: &str) {}

#[cfg(windows)]
fn unown_once(hwnd: HWND, tag: &str) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::GWL_HWNDPARENT;
        // 顺序即生死：SetWindowPos(FRAMECHANGED) 会触发 winit 的
        // refresh_window_state（dirty 时整段重写 exstyle）——样式写必须
        // 放在它**后面**，否则同帧设同帧被抹（2026-11-21 实测：同步写
        // 三枪全灭，裸 SetWindowLongPtr 才活得下来）。
        let owner_before = SetWindowLongPtrW(hwnd, GWL_HWNDPARENT, 0);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | WS_EX_APPWINDOW.0 as isize) & !(WS_EX_TOOLWINDOW.0 as isize),
        );
        // 诊断（CLIPX_DEBUG=1）：owner 的写前值、exstyle 的写后值，
        // 一眼看出收编是否落上、被谁抹。
        append_debug_log(
            "unown_debug.log",
            &format!(
                "{tag} hwnd={:x} owner_before={:x} ex_after={:x}",
                hwnd.0 as isize,
                owner_before,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE)
            ),
        );
    }
}



/// 枚举本进程可见顶层窗口，按标题子串找 HWND（FindWindowW 在本工程环境
/// 实测报 error 0x800700CB，不可用；Slint 的 raw_window_handle 也拿不到）。
/// **线程安全**：NEEDLE/RESULT 静态量并发会串台（设置窗 + 登录弹窗同帧收编），
/// 整段互斥。
#[cfg(windows)]
pub fn find_window_by_title(needle: &str) -> Option<isize> {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, TRUE};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible,
    };

    static RESULT: AtomicIsize = AtomicIsize::new(0);
    static NEEDLE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    static FIND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = FIND_LOCK.lock().ok()?;
    if let Ok(mut n) = NEEDLE.lock() {
        *n = needle.to_lowercase();
    }
    RESULT.store(0, Ordering::SeqCst);

    unsafe extern "system" fn on_window(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        if RESULT.load(Ordering::SeqCst) != 0 {
            return TRUE;
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() {
            return TRUE;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return TRUE;
        }
        let mut buf = [0u16; 128];
        let n = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if let Ok(needle) = NEEDLE.lock() {
            if title.to_lowercase().contains(needle.as_str()) {
                RESULT.store(hwnd.0 as isize, Ordering::SeqCst);
            }
        }
        TRUE
    }

    unsafe {
        let _ = EnumWindows(Some(on_window), LPARAM(0));
    }
    match RESULT.load(Ordering::SeqCst) {
        0 => None,
        v => Some(v),
    }
}

#[cfg(windows)]
fn release_topmost(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_NOTOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_NOACTIVATE,
    };
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

#[cfg(windows)]
fn try_activate(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, SetForegroundWindow, SetWindowPos, HWND_TOPMOST,
        SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let h = HWND(hwnd as *mut _);
    unsafe {
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        restore_foreground(hwnd);
        if GetForegroundWindow() == h {
            return;
        }
        // 造一次用户输入，让系统放行前台切换。
        let _ = keybd_event(VK_MENU.0 as u8, 0, Default::default(), 0);
        let _ = keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        restore_foreground(hwnd);
        let _ = SetForegroundWindow(h);
    }
}

#[cfg(not(windows))]
pub fn activate_window(_hwnd: isize) {}

/// 空闲时归还工作集给 OS（经典 SetProcessWorkingSetSize(-1,-1) 惯用法）。
/// 峰值操作（4K 预览解码等）后防止 WS 虚高；下次访问 soft fault 廉价拉回。
#[cfg(windows)]
pub fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let h = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(h, usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
pub fn trim_working_set() {}

/// 行内取证：一行说清前台是谁（exe 类名 句柄），复现一次即可定位抢焦点。
#[cfg(windows)]
pub fn fg_info_line(hwnd: isize) -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};
    if hwnd == 0 {
        return "exe=? class=? hwnd=0".to_string();
    }
    let h = HWND(hwnd as *mut _);
    let mut class_buf = [0u16; 128];
    let class = unsafe {
        let n = GetClassNameW(h, &mut class_buf);
        String::from_utf16_lossy(&class_buf[..n as usize])
    };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    let mut exe = String::from("?");
    if pid != 0 {
        unsafe {
            if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = [0u16; 260];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(
                    proc,
                    PROCESS_NAME_WIN32,
                    windows::core::PWSTR(buf.as_mut_ptr()),
                    &mut len,
                )
                .is_ok()
                {
                    let full = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
                    exe = full.rsplit(['\\', '/']).next().unwrap_or("?").to_string();
                }
                let _ = windows::Win32::Foundation::CloseHandle(proc);
            }
        }
    }
    format!("exe={exe} class={class} hwnd={hwnd} own={}", window_is_own_process(hwnd))
}


/// 窗口屏幕矩形（诊断用：验证 set_position/commit 是否真落位）。
/// 失败（无 HWND/取不到）返回 None，调用方记 `nohwnd`。
#[cfg(windows)]
pub fn window_rect_of(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if hwnd == 0 {
        return None;
    }
    let mut rc = RECT::default();
    unsafe {
        GetWindowRect(HWND(hwnd as *mut _), &mut rc).ok()?;
    }
    Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top))
}


/// UIA 组字检测：Chromium/Electron 的输入法组字通过 TextPattern 暴露，
/// Win32 Imm 路径在它们身上拿不到（焦点在渲染进程，OS 级 GetFocus 为空；
/// 微软拼音本身也是 TSF，不走 IMM 组字串）。
/// 有活跃组字区间 = 正在选词。失败/不支持一律按 false（= 不压制，原行为）。
/// 调用方负责节流（只在将要 show / 吞键前查一次），别每键都调。
#[cfg(windows)]
pub fn uia_composing() -> bool {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::CUIAutomation;
    unsafe {
        if window_is_own_process(foreground_hwnd()) {
            return false;
        }
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: windows::Win32::UI::Accessibility::IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(_) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return false;
                }
            };
        let mut composing = false;
        // 先看焦点元素本身，再看它的 HasKeyboardFocus 后代
        //（Electron 的 GetFocusedElement 常是整块 Chrome_WidgetWin_1）。
        if let Ok(el) = auto.GetFocusedElement() {
            composing = has_active_composition(&el)
                || focused_descendant_composing(&auto, &el);
        }
        if co.is_ok() {
            CoUninitialize();
        }
        composing
    }
}

#[cfg(windows)]
unsafe fn has_active_composition(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    use windows::Win32::UI::Accessibility::{IUIAutomationTextEditPattern, UIA_TextEditPatternId};
    let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationTextEditPattern>(UIA_TextEditPatternId)
    else {
        return false;
    };
    // Chromium 没组字也可能返回 Ok，必须验区间非空：
    // 起止端点重合（collapsed）或取不出文本的都算无组字。
    let Ok(range) = pat.GetActiveComposition() else {
        return false;
    };
    use windows::Win32::UI::Accessibility::{TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start};
    let collapsed = range
        .CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            &range,
            TextPatternRangeEndpoint_End,
        )
        .unwrap_or(0)
        == 0;
    if collapsed {
        return false;
    }
    let Ok(text) = range.GetText(128) else {
        return false;
    };
    let n = text
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{200b}' && *c != '\u{feff}')
        .count();
    // 真组字是几个字符的拼音串；整篇文档那么长一定是误报。
    n > 0 && n <= 128
}

#[cfg(windows)]
unsafe fn focused_descendant_composing(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    root: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_HasKeyboardFocusPropertyId,
    };
    let Ok(cond) = auto.CreatePropertyCondition(
        UIA_HasKeyboardFocusPropertyId,
        &true.into(),
    ) else {
        return false;
    };
    let Ok(found) = root.FindFirst(TreeScope_Descendants, &cond) else {
        return false;
    };
    has_active_composition(&found)
}

#[cfg(not(windows))]
pub fn uia_composing() -> bool {
    false
}





/// macOS：返回前台应用 pid（充当粘贴目标句柄）；前台是自己时为 0。
#[cfg(target_os = "macos")]
pub fn foreground_hwnd() -> isize {
    crate::mac_win::frontmost_pid()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn foreground_hwnd() -> isize {
    0
}

/// macOS：粘贴前把前台交回呼出时的目标应用（`target` 为 pid）。
#[cfg(target_os = "macos")]
pub fn restore_foreground(target: isize) {
    crate::mac_win::activate_pid(target);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn restore_foreground(_target: isize) {}

#[cfg(target_os = "macos")]
pub fn fg_info_line(pid: isize) -> String {
    match crate::mac_win::app_of_pid(pid) {
        Some(a) => format!("exe={} bundle={} pid={pid}", a.exe, a.bundle_id),
        None => format!("exe=? bundle=? pid={pid}"),
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn fg_info_line(_hwnd: isize) -> String {
    "exe=? class=? hwnd=0".to_string()
}

/// 行内补全：当前焦点是否落在密码框（ES_PASSWORD 样式）。
#[cfg(windows)]
pub fn focus_is_password() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE};
    unsafe {
        let focus = GetFocus();
        if focus.0.is_null() {
            return false;
        }
        const ES_PASSWORD: isize = 0x20;
        let style = GetWindowLongPtrW(HWND(focus.0 as *mut _), GWL_STYLE);
        (style & ES_PASSWORD) != 0
    }
}

/// macOS：焦点是 `AXSecureTextField`。（系统安全输入开着时 tap 本来就收不到键，这里兜竞态。）
#[cfg(target_os = "macos")]
pub fn focus_is_password() -> bool {
    crate::mac_ax::focused_element()
        .map(|e| crate::mac_ax::is_secure(&e))
        .unwrap_or(false)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn focus_is_password() -> bool {
    false
}

/// 行内补全：前台进程基名小写（无 .exe），供黑名单比对。
#[cfg(windows)]
pub fn foreground_exe_base() -> String {
    let name = fg_exe_name().to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// 前台窗口类名（原样返回；失败即空串）。QQ `QQEdit` 安全输入窗判定用。
#[cfg(windows)]
pub fn foreground_class() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let n = GetClassNameW(fg, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

#[cfg(not(windows))]
pub fn foreground_class() -> String {
    String::new()
}

/// mac：前台应用可执行文件名（小写）；前台是自己/取不到为空串。
#[cfg(target_os = "macos")]
pub fn foreground_exe_base() -> String {
    crate::mac_win::frontmost_app().map(|a| a.exe).unwrap_or_default()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn foreground_exe_base() -> String {
    String::new()
}

/// Vault 匹配置顶：前台窗口标题（原样返回，调用方做大小写归一）。
/// 失败/无前台即空串（调用方按无信号处理，不降级不报错）。
#[cfg(windows)]
pub fn foreground_title() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return String::new();
        }
        let len = GetWindowTextLengthW(fg);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize + 1).min(512)];
        let n = GetWindowTextW(fg, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// macOS：前台应用焦点窗口的 AXTitle（带 300ms 缓存，避免每次键入都跨进程查询）。
#[cfg(target_os = "macos")]
pub fn foreground_title() -> String {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(isize, Instant, String)>> = Mutex::new(None);
    let pid = crate::mac_win::frontmost_pid();
    if pid == 0 || !crate::mac_ax::trusted() {
        return String::new();
    }
    if let Ok(g) = CACHE.lock() {
        if let Some((p, at, t)) = g.as_ref() {
            if *p == pid && at.elapsed() < Duration::from_millis(300) {
                return t.clone();
            }
        }
    }
    let title = crate::mac_ax::app(pid as i32)
        .and_then(|a| a.elem("AXFocusedWindow"))
        .and_then(|w| w.string("AXTitle"))
        .unwrap_or_default();
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((pid, Instant::now(), title.clone()));
    }
    title
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn foreground_title() -> String {
    String::new()
}

/// 边缘拖拽改尺寸（对齐 WPF `WindowResizeHelper`）。

#[cfg(windows)]
pub fn set_resize_handler(on_size: impl Fn(f32, f32) + Send + 'static) {
    // 主弹窗已迁 GPUI（固定尺寸、无边缘拖拽），这里只保留旧调用点的空实现。
    let _ = on_size;
}

#[cfg(not(windows))]
pub fn set_resize_handler(_on_size: impl Fn(f32, f32) + Send + 'static) {}







#[cfg(windows)]
pub fn is_resizing() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_resizing() -> bool {
    false
}



#[cfg(test)]
mod tests {
    use super::*;

    const WORK: (i32, i32, i32, i32) = (0, 0, 1920, 1040);

    #[test]
    fn log_rotation_moves_oversized_file_to_old_log() {
        let dir = std::env::temp_dir().join(format!(
            "clipx-log-rotate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panic.log");
        std::fs::write(&path, vec![b'x'; 2048]).unwrap();

        assert!(rotate_file_if_oversized(&path, 1024));
        assert!(!path.exists());
        assert!(dir.join("panic.old.log").exists());

        // 未超阈值不轮转。
        std::fs::write(&path, b"small").unwrap();
        assert!(!rotate_file_if_oversized(&path, 1024));
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mac_hud_goes_above_caret_and_flips_when_cramped() {
        // 屏 1440x900（CG），菜单栏已让开 → 工作区 top=25。主屏高 900。
        let work = Some((0, 25, 1440, 900));
        // 插入点 (500, 400)：HUD 上边 = 400-8-22-44 = 326；AppKit 顶边 = 900-326 = 574。
        assert_eq!(
            mac_hud_geom(60.0, 22.0, 500, 400, 18, work, 900.0),
            (510, 574, 60, 22)
        );
        // 贴顶放不下（上边 < 工作区顶）→ 翻到插入点下方：y = 40+18+6 = 64 → 836。
        assert_eq!(
            mac_hud_geom(60.0, 22.0, 500, 40, 18, work, 900.0),
            (510, 836, 60, 22)
        );
        // 右侧放不下翻到插入点左侧。
        let (x, _, _, _) = mac_hud_geom(60.0, 22.0, 1420, 400, 18, work, 900.0);
        assert_eq!(x, 1420 - 60 - 10);
        // 查不到屏幕：不钳制，仍按上抬规则出值。
        assert_eq!(
            mac_hud_geom(60.0, 22.0, 500, 400, 18, None, 900.0),
            (510, 574, 60, 22)
        );
    }

    #[test]
    fn mac_card_sits_right_of_hud_and_flips_left_at_edge() {
        let work = Some((0, 25, 1440, 900));
        let hud = (510, 574, 60, 22);
        // 右侧：x = 510+60+8 = 578；上下居中：顶边 = 574 - (22-32)/2 = 579。
        assert_eq!(mac_beside_hud_geom(hud, 200.0, 32.0, work), (578, 579, 200, 32));
        // 右缘放不下 → 翻到 HUD 左侧：x = 1300 - 200 - 8。
        let hud = (1300, 574, 60, 22);
        let (x, _, _, _) = mac_beside_hud_geom(hud, 200.0, 32.0, work);
        assert_eq!(x, 1300 - 200 - 8);
    }

    #[test]
    fn anchor_kept_when_fits() {
        // 锚点 (500,500)，400x300 @100%：原样落。
        assert_eq!(popup_rect(500, 500, 400.0, 300.0, 1.0, 1.0, WORK), (500, 500, 400, 300));
    }

    #[test]
    fn right_overflow_clings_to_work_right() {
        // x+400 > 1920 → 右贴边。
        assert_eq!(
            popup_rect(1700, 100, 400.0, 300.0, 1.0, 1.0, WORK),
            (1520, 100, 400, 300)
        );
    }

    #[test]
    fn bottom_overflow_prefers_above() {
        // 下方放不下且上方能放下：翻到 caret 上方，露出底栏输入。
        assert_eq!(
            popup_rect(100, 900, 400.0, 300.0, 1.0, 1.0, WORK),
            (100, 588, 400, 300)
        );
    }

    #[test]
    fn bottom_overflow_above_clamps_right() {
        assert_eq!(
            popup_rect(1700, 900, 400.0, 300.0, 1.0, 1.0, WORK),
            (1520, 588, 400, 300)
        );
    }

    #[test]
    fn above_does_not_escape_work_top() {
        // 锚点贴底且弹窗高：上方也放不下 → 夹到工作区顶部。
        assert_eq!(popup_rect(100, 1030, 400.0, 1200.0, 1.0, 1.0, WORK).1, 0);
    }

    #[test]
    fn hidpi_scales_physical_size() {
        // 150% 屏：400x300 逻辑 → 600x450 物理。
        assert_eq!(
            popup_rect(100, 100, 400.0, 300.0, 1.5, 1.5, WORK),
            (100, 100, 600, 450)
        );
    }

    #[test]
    fn negative_origin_monitor() {
        // 副屏在主屏左侧（工作区原点为负）：锚点 (-1500,400) 正常落，不被夹回主屏。
        let work = (-1920, 0, 0, 1040);
        assert_eq!(
            popup_rect(-1500, 400, 400.0, 300.0, 1.0, 1.0, work),
            (-1500, 400, 400, 300)
        );
    }

    #[test]
    fn origin_noise_text_sel_rejected() {
        assert!(!uia_text_sel_ok(0.0, 0.0, 0.0, 16.0, None, false));
        assert!(!uia_text_sel_ok(0.2, 0.4, 0.0, 18.0, None, false));
        assert!(!uia_text_sel_ok(0.0, 0.0, 1.0, 0.0, None, false));
    }

    #[test]
    fn negative_monitor_caret_accepted() {
        let fg = (-1920, 0, 0, 1080);
        assert!(uia_text_sel_ok(-1500.0, 400.0, 1.0, 18.0, Some(fg), false));
    }

    #[test]
    fn origin_caret_not_on_left_secondary() {
        // 左副屏右缘是 x=0：主屏原点不算落在副屏前台窗内。
        let fg = (-1920, 0, 0, 1080);
        assert!(!uia_text_sel_ok(0.0, 24.0, 1.0, 18.0, Some(fg), false));
        assert!(!uia_text_sel_ok(0.5, 0.5, 1.0, 18.0, Some(fg), false));
    }

    #[test]
    fn real_caret_on_primary_accepted() {
        let fg = (0, 0, 1920, 1080);
        assert!(uia_text_sel_ok(120.0, 200.0, 1.0, 18.0, Some(fg), false));
    }

    #[test]
    fn electron_empty_cls_caret_sized() {
        assert!(uia_rect_is_caret_sized(1.0, 18.0));
        assert!(uia_rect_is_caret_sized(2.0, 22.0));
        assert!(!uia_rect_is_caret_sized(1920.0, 1032.0));
        // 整块输入框不是 caret，不能拿来当锚点（否则弹窗盖住真正的插入点）。
        assert!(!uia_rect_is_caret_sized(400.0, 80.0));
        assert!(!uia_rect_is_caret_sized(800.0, 48.0));
        assert!(!uia_rect_is_caret_sized(1.0, 56.0));
        assert!(!uia_rect_is_caret_sized(0.0, 50.0));
        assert!(uia_rect_is_caret_sized(1.0, 22.0));
        // 高 DPI 单行输入框：控件 48 高，真 caret 2x40（Cursor ProseMirror 实测）。
        assert!(uia_rect_is_caret_sized(2.0, 40.0));
        let input48 = Some((100.0, 152.0, 808.0, 48.0));
        assert!(!uia_range_is_control_box(100.0, 156.0, 2.0, 40.0, input48));
        assert!(uia_range_is_control_box(100.0, 152.0, 1.0, 48.0, input48));
    }

    #[test]
    fn control_box_range_rejected() {
        let input = Some((100.0, 800.0, 720.0, 56.0));
        assert!(uia_range_is_control_box(100.0, 800.0, 720.0, 56.0, input));
        assert!(uia_range_is_control_box(100.0, 800.0, 1.0, 56.0, input));
        assert!(uia_range_is_control_box(100.0, 836.0, 2.0, 20.0, input));
        assert!(!uia_range_is_control_box(320.0, 818.0, 2.0, 18.0, input));
    }

    #[test]
    fn pad_origin_of_wide_input() {
        let input = Some((3500.0, 460.0, 800.0, 180.0));
        assert!(caret_at_pad_origin(3506, 497, input));
        assert!(!caret_at_pad_origin(3720, 497, input));
    }

    #[test]
    fn bottom_composer_in_lower_window() {
        let fg = Some((2867, -14, 4813, 1044));
        let mid = Some((3400.0, 450.0, 800.0, 80.0));
        let bottom = Some((3200.0, 860.0, 900.0, 120.0));
        assert!(!is_bottom_composer(mid, fg));
        assert!(is_bottom_composer(bottom, fg));
    }

    #[test]
    fn workbuddy_mid_caret_snaps_to_window_bottom() {
        let fg = (2867, -14, 4813, 1044);
        assert_eq!(
            snap_mid_window_caret_to_bottom((3506, 505), fg, true),
            Some((3506, 924))
        );
        assert_eq!(
            snap_mid_window_caret_to_bottom((3506, 920), fg, true),
            None
        );
        assert_eq!(
            snap_mid_window_caret_to_bottom((3506, 505), fg, false),
            None
        );
    }

    #[test]
    fn mid_screen_stays_above_caret_x() {
        let work = (2880, -1, 4800, 1031);
        assert_eq!(
            popup_rect(3506, 505, 452.0, 592.0, 1.0, 1.0, work),
            (3506, -1, 452, 592)
        );
    }

    #[test]
    fn workbuddy_popup_sticks_to_input_box() {
        let fg = (2867, -14, 4813, 1044);
        let work = (2880, -1, 4800, 1031);
        let box_rc = estimate_large_input_box(fg);
        assert!(box_rc.1 > 800, "input is at window bottom, top={}", box_rc.1);
        let (x, y, pw, ph) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, Some(fg));
        let cx = box_rc.0 + (box_rc.2 - box_rc.0 - pw) / 2;
        assert_eq!(x, cx, "must center on the input");
        assert!(y + ph <= box_rc.1, "must sit above the bottom input");
    }

    #[test]
    fn workbuddy_chat_window_popup_goes_above() {
        // 现场：800x600 对话窗，输入在底部，UIA 曾判 no-composer 后贴地。
        let fg = (3397, 261, 4197, 861);
        let work = (2880, -1, 4800, 1031);
        let box_rc = estimate_large_input_box(fg);
        assert!(box_rc.1 > 700, "bottom composer, top={}", box_rc.1);
        let (_, y, _, ph) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, Some(fg));
        assert!(y + ph <= box_rc.1, "above the input, y={y} bottom={}", y + ph);
        assert!(y < 300, "not glued to work bottom, y={y}");
    }

    #[test]
    fn workbuddy_uia_caret_becomes_input_box() {
        let fg = (2867, -14, 4813, 1044);
        let work = (2880, -1, 4800, 1031);
        let box_rc = box_from_insert_pt((3506, 476), fg);
        assert_eq!(box_rc.0, 3506);
        let (x, y, pw, _) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, Some(fg));
        let cx = box_rc.0 + (box_rc.2 - box_rc.0 - pw) / 2;
        assert_eq!(x, cx);
        assert_eq!(y, work.3 - 592);
        assert!(is_usable_composer(Some((3400.0, 380.0, 900.0, 140.0)), fg));
        assert!(!is_usable_composer(Some((2867.0, -14.0, 1946.0, 1058.0)), fg));
        assert!(is_usable_composer(Some((3413.0, 780.0, 720.0, 64.0)), (3397, 261, 4197, 861)));
    }

    #[test]
    fn workbuddy_small_window_popup_centered() {
        let fg = (3704, 117, 4504, 717);
        let work = (2880, -1, 4800, 1031);
        let box_rc = estimate_large_input_box(fg);
        let (x, _, pw, _) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, Some(fg));
        let mid = (box_rc.0 + box_rc.2) / 2;
        assert!((x + pw / 2 - mid).abs() < 8, "x={x} mid={mid}");
    }

    #[test]
    fn workbuddy_small_window_popup_above_bottom_input() {
        let fg = (3183, 2, 3983, 602);
        let work = (2880, -1, 4800, 1031);
        let box_rc = estimate_large_input_box(fg);
        let (_, y, _, ph) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, Some(fg));
        assert!(y < box_rc.1, "must sit above the input, y={y} box={}", box_rc.1);
        assert_ne!(y, work.3 - ph, "must not glue to work bottom, y={y}");
    }

    #[test]
    fn chromium_token_matches_electron_host() {
        assert!(is_chromium_token("Chrome_WidgetWin_1"));
        assert!(is_chromium_token("Chrome_RenderWidgetHostHWND"));
        assert!(!is_chromium_token("Weixin.exe"));
        assert!(!is_chromium_token("WorkBuddy.exe"));
    }

    #[test]
    fn wechat_token_and_real_input_point() {
        let fg = (0, 0, 1920, 1080);
        assert!(caret_point_usable(480, 920, Some(fg), true));
    }

    #[test]
    fn wechat_input_box_geometry() {
        let fg = (19, 71, 1021, 750);
        let (il, it, ir, ib) = wechat_input_box(fg);
        assert!(il > fg.0 + (fg.2 - fg.0) / 3, "左边界应越过左侧栏: {il}");
        assert_eq!(ir, fg.2 - 8);
        assert_eq!(ib, fg.1 + (fg.3 - fg.1) - 6);
        let h = fg.3 - fg.1;
        assert_eq!(it, fg.3 - (h * 34 / 100).clamp(72, 320) + 112);
        assert!(ib > it);
        let tall = (0, 0, 1600, 1200);
        let (_, it2, _, ib2) = wechat_input_box(tall);
        assert_eq!(it2, tall.3 - 320 + 112);
        assert!(ib2 > it2);
        let tiny = (0, 0, 800, 300);
        let (_, it3, _, ib3) = wechat_input_box(tiny);
        assert_eq!(it3, tiny.3 - 80);
        assert!(ib3 > it3);
        assert!(ib2 > it2);
    }

    #[test]
    fn wework_only_main_chat_window_class() {
        assert!(wework_is_main_chat_class("WeWorkWindow"));
        assert!(wework_is_main_chat_class("weworkwindow"));
        assert!(!wework_is_main_chat_class("WXworkWindow"));
        assert!(!wework_is_main_chat_class("Chrome_WidgetWin_1"));
        assert!(!wework_is_main_chat_class(""));
    }

    #[cfg(windows)]
    #[test]
    fn tsf_physical_point_scales_into_logical_fg() {
        // 旧兜底：无宿主 DPI 信息时，TSF 物理点落在逻辑前台框外则按屏缩放除一次。
        let fg = (204, 63, 1290, 863);
        assert_eq!(normalize_point_with_scale((1302, 1524), fg, 2.0, 2.0), (651, 762));
        // 已经在逻辑前台框内（微信/Electron）的点不缩放。
        assert_eq!(normalize_point_with_scale((651, 762), fg, 2.0, 2.0), (651, 762));
        // 缩放后仍落在框外的垃圾点原样返回，交给 caret_point_usable 拒绝。
        assert_eq!(normalize_point_with_scale((10, 10), fg, 2.0, 2.0), (10, 10));
    }

    #[cfg(windows)]
    #[test]
    fn tsf_system_aware_host_on_100pct_secondary_scales_by_system_dpi() {
        // 企业微信真实现场（2026-12-17 复现）：主屏 2880x1920@200%（系统 DPI 192），
        // 副屏 1920x1080@100%。企业微信是 system-DPI-aware，GetDpiForWindow=192；
        // 在副屏上 TSF 返回宿主虚拟坐标（物理 × 2）：实测 rect=(7196,1444)-(7233,1479)，
        // to_screen_point 兜底取右边缘中心 (7233,1461)，前台窗物理框 (3170,107)-(4256,832)。
        let fg = (3170, 107, 4256, 832);
        assert_eq!(
            normalize_tsf_point_for_host((7233, 1461), fg, (1.0, 1.0), 192, 1),
            (3617, 731)
        );
        // 同为主屏 200%：宿主虚拟坐标=物理坐标，比例 1 不缩放。
        let fg_primary = (315, 160, 2487, 1760);
        assert_eq!(
            normalize_tsf_point_for_host((1283, 1526), fg_primary, (2.0, 2.0), 192, 1),
            (1283, 1526)
        );
        // per-monitor aware 宿主（GetDpiForWindow=所在屏 DPI）：坐标已是物理像素。
        assert_eq!(
            normalize_tsf_point_for_host((3617, 731), fg, (1.0, 1.0), 96, 2),
            (3617, 731)
        );
        // per-monitor aware 宿主在 200% 屏：窗外点不能按旧逻辑除 2 误落进前台窗。
        assert_eq!(
            normalize_tsf_point_for_host((10, 10), fg_primary, (2.0, 2.0), 192, 2),
            (10, 10)
        );
        // DPI-unaware 宿主在主屏 200%：TSF 返回 96dpi 逻辑坐标，需要 ×2 还原物理像素。
        assert_eq!(
            normalize_tsf_point_for_host((642, 763), fg_primary, (2.0, 2.0), 96, 0),
            (1284, 1526)
        );
        // system-aware 宿主在 150% 屏（系统 200%）：虚拟坐标 × 0.75 = 物理像素。
        let fg_150 = (200, 100, 1800, 900);
        assert_eq!(
            normalize_tsf_point_for_host((800, 600), fg_150, (1.5, 1.5), 192, 1),
            (600, 450)
        );
    }

    #[cfg(windows)]
    #[test]
    fn obstruction_avoid_lifts_hud_and_inline_same_rule() {
        let work = (0, 0, 1920, 1080);
        // 候选窗挡在浮窗位置：优先抬到候选窗上方，留 6px 间距。
        let obs = (60, 260, 460, 300);
        assert_eq!(
            obstruction_avoid_step(100, 300, 34, 22, work, obs),
            Some((100, 232, "above-obstruction"))
        );
        // 上方已到顶：挪到候选窗右侧，留 8px 间距。
        let obs_top = (60, 4, 140, 36);
        assert_eq!(
            obstruction_avoid_step(100, 30, 34, 22, work, obs_top),
            Some((148, 30, "right-obstruction"))
        );
        // 上方、右侧都放不下：放弃避让，交给调用方保持在工作区内。
        let obs_edge = (1000, 4, 1910, 40);
        assert_eq!(
            obstruction_avoid_step(100, 30, 34, 22, work, obs_edge),
            None
        );
        // 行内补全卡片（32 高）走同一规则。
        let obs2 = (100, 200, 500, 240);
        assert_eq!(
            obstruction_avoid_step(100, 240, 200, 32, work, obs2),
            Some((100, 162, "above-obstruction"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn beside_hud_x_prefers_right_and_flips_left_when_no_room() {
        // 正常：贴在队列 HUD 右侧 8px 间距。
        assert_eq!(beside_hud_x(100, 134, 120, 8, 0, 1920), 134 + 8);
        // 右侧放不下：翻到 HUD 左侧。
        assert_eq!(beside_hud_x(1780, 1814, 120, 8, 0, 1920), 1780 - 120 - 8);
        // 两侧都放不下（组件比工作区还宽）：钳在工作区左缘内。
        assert_eq!(beside_hud_x(70, 100, 140, 8, 0, 130), 0);
    }

    #[test]
    fn wechat_field_caret_from_box_checks() {
        let pt = wechat_field_caret_from_box((3750.0, 1218.0, 1154.0, 578.0)).unwrap();
        assert_eq!(pt, (3758, 1250));
        let tall = wechat_field_caret_from_box((0.0, 0.0, 1900.0, 1200.0)).unwrap();
        assert_eq!(tall, (8, 32));
        assert!(wechat_field_caret_from_box((0.0, 0.0, 100.0, 30.0)).is_none());
        assert!(wechat_field_caret_from_box((0.0, 0.0, 50.0, 800.0)).is_none());
    }

    #[test]
    fn caret_in_fg_anywhere_ok() {
        let fg = (-1920, 0, 0, 1080);
        assert!(caret_point_usable(-1600, 80, Some(fg), true));
        assert!(caret_point_usable(-800, 900, Some(fg), true));
    }

    #[test]
    fn exe_matches_wechat_names() {
        // 2026-09-21 事故回归：fg_exe_name 返回的是含 .exe 的完整文件名，
        // 曾按 "stem" 精确比较 == "weixin" 恒 false，微信特判整条失效。
        assert!(exe_matches_wechat("Weixin.exe"));
        assert!(exe_matches_wechat("weixin.exe"));
        assert!(exe_matches_wechat("WeChat.exe"));
        assert!(exe_matches_wechat("Weixin")); // 无后缀防御
        assert!(exe_matches_wechat("wechat"));
        assert!(!exe_matches_wechat("WeChatAppEx.exe")); // 小程序/内置浏览器不算
        assert!(!exe_matches_wechat("WXWork.exe")); // 企业微信走 caret:gui，无关
        assert!(!exe_matches_wechat("explorer.exe"));
        assert!(!exe_matches_wechat(""));
    }

    #[test]
    fn shell_host_process_names_detected() {
        // Win11 开始菜单/搜索的专用宿主
        assert!(is_dedicated_shell_host("StartMenuExperienceHost"));
        assert!(is_dedicated_shell_host("SearchHost"));
        assert!(is_dedicated_shell_host("ShellExperienceHost"));
        assert!(is_dedicated_shell_host("ShellHost"));
        assert!(is_dedicated_shell_host("searchhost")); // 大小写不敏感
        // explorer / 文件窗口 / 普通应用不能算 Shell
        assert!(!is_dedicated_shell_host("explorer"));
        assert!(!is_dedicated_shell_host("WorkBuddy"));
        assert!(!is_dedicated_shell_host(""));
    }

    #[test]
    fn shell_corner_anchor_offsets_by_margin() {
        // 纯逻辑校验：工作区左上 + 16，且必落在工作区内
        let work = (1920, 0, 3840, 1080);
        let a = (work.0 + SHELL_MARGIN, work.1 + SHELL_MARGIN);
        assert_eq!(a, (1936, 16));
        assert!(a.0 >= work.0 && a.1 >= work.1);
        assert!(a.0 < work.2 && a.1 < work.3);
    }

    #[test]
    fn cross_monitor_box_clamps_to_box_monitor() {
        // 跨屏回归：锚点判屏在副屏，但输入框 BBox 其实在主屏时，
        // popup_rect_on_box 必须按传入 work（=box 所在屏）夹紧，不越界。
        let box_rc = (100, 800, 900, 1000); // 主屏输入框
        let work = (0, 0, 1920, 1040); // 主屏工作区
        let (x, y, pw, ph) = popup_rect_on_box(box_rc, 452.0, 592.0, 1.0, 1.0, work, None);
        assert!(x >= work.0 && x + pw <= work.2, "x={x} pw={pw}");
        assert!(y >= work.1 && y + ph <= work.3, "y={y} ph={ph}");
        // 水平居中于输入框
        let mid = (box_rc.0 + box_rc.2) / 2;
        assert!((x + pw / 2 - mid).abs() < 2, "x={x} mid={mid}");
    }

    #[test]
    fn mozilla_window_class_matches_gecko_family() {
        assert!(is_mozilla_window_class("MozillaWindowClass"));
        assert!(is_mozilla_window_class("MozillaWindowClass_0"));
        assert!(!is_mozilla_window_class("Chrome_WidgetWin_1"));
        assert!(!is_mozilla_window_class(""));
    }

    #[cfg(windows)]
    #[test]
    fn safe_array_empty_and_short_rejected() {
        // 回归 v0.10.29 闪退：collapsed UIA range 返回 0 元素 SAFEARRAY，
        // SafeArrayAccessData 依然成功且 data=psa+0x20；不校验长度直接读 4 个 f64
        // 会跨出分配块触发 0xc0000005。
        use windows::Win32::System::Ole::{
            SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayUnaccessData,
        };
        use windows::Win32::System::Variant::VT_R8;
        unsafe {
            for n in [0u32, 1, 3] {
                let psa = SafeArrayCreateVector(VT_R8, 0, n);
                assert!(!psa.is_null());
                assert!(
                    safe_array_first_rect(psa).is_none(),
                    "{n} 个 double 不应被当成完整矩形"
                );
                let _ = SafeArrayDestroy(psa);
            }
            let psa = SafeArrayCreateVector(VT_R8, 0, 4);
            assert!(!psa.is_null());
            let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
            assert!(SafeArrayAccessData(psa, &mut data).is_ok());
            let p = data as *mut f64;
            for (i, v) in [10.0, 20.0, 30.0, 40.0].iter().enumerate() {
                *p.add(i) = *v;
            }
            let _ = SafeArrayUnaccessData(psa);
            assert_eq!(
                safe_array_first_rect(psa),
                Some([10.0, 20.0, 30.0, 40.0])
            );
            let _ = SafeArrayDestroy(psa);
        }
    }

    #[cfg(windows)]
    #[test]
    fn chromium_non_editable_focus_rejected() {
        use windows::Win32::UI::Accessibility::{
            UIA_CustomControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
        };
        // Edge/Chrome 无输入框页面焦点落在 Document/Pane/Text 上，
        // 不能把 DOM 文本选区或 MSAA 残影当插入点。
        assert!(chromium_focus_allows_caret(UIA_EditControlTypeId.0, false));
        assert!(chromium_focus_allows_caret(
            UIA_DocumentControlTypeId.0,
            true
        ));
        assert!(chromium_focus_allows_caret(UIA_CustomControlTypeId.0, true));
        assert!(!chromium_focus_allows_caret(
            UIA_DocumentControlTypeId.0,
            false
        ));
        assert!(!chromium_focus_allows_caret(50033, false)); // Pane
        assert!(!chromium_focus_allows_caret(50020, false)); // Text
        let input = (100.0, 200.0, 300.0, 40.0);
        assert!(point_in_rect_pad(input, (250, 220), 6.0));
        assert!(point_in_rect_pad(input, (99, 240), 6.0));
        assert!(!point_in_rect_pad(input, (3200, 927), 6.0));
        assert!(!point_in_rect_pad((0.0, 0.0, 0.0, 0.0), (10, 10), 6.0));
    }

}
/// FileJump 浮层的落点（逻辑尺寸 → 物理 rect）。
///
/// 规则与 Slint 版一致：
/// - 跟随鼠标 / 无对话框锚点 → 光标右下 12px，夹进工作区（`popup_rect`）
/// - 有对话框 → 停靠在对话框旁（`clipx_filejump::dock::dock_position`）
#[cfg(windows)]
pub fn fj_rect(
    follow_mouse: bool,
    anchor_dialog: isize,
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    unsafe {
        if !follow_mouse && anchor_dialog != 0 {
            if let Some((l, t, r, b)) = dialog_rect(anchor_dialog) {
                let center = POINT {
                    x: (l + r) / 2,
                    y: (t + b) / 2,
                };
                let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut mi as *mut MONITORINFO).as_bool() {
                    let (mut sx, mut sy) = (1.0_f64, 1.0_f64);
                    {
                        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
                        let mut dx = 96u32;
                        let mut dy = 96u32;
                        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok()
                            && dx != 0
                            && dy != 0
                        {
                            sx = dx as f64 / 96.0;
                            sy = dy as f64 / 96.0;
                        }
                    }
                    let pw = ((logical_w as f64 * sx).round() as i32).max(1);
                    let ph = ((logical_h as f64 * sy).round() as i32).max(1);
                    let work = mi.rcWork;
                    let (x, y) = clipx_filejump::dock::dock_position(
                        (l, t, r, b),
                        pw,
                        ph,
                        (work.left, work.top, work.right, work.bottom),
                    );
                    return (x, y, pw, ph);
                }
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let ax = pt.x + 12;
        let ay = pt.y + 12;
        let (work, (sx, sy)) = monitor_work_and_dpi(ax, ay);
        popup_rect(ax, ay, logical_w, logical_h, sx, sy, work)
    }
}

/// mac：返回 `(x, 顶边, w, h)`，AppKit 坐标（与 `mac_win::show_float` 同口径）。
#[cfg(target_os = "macos")]
pub fn fj_rect(
    follow_mouse: bool,
    anchor_dialog: isize,
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    let w = logical_w.max(1.0) as i32;
    let h = logical_h.max(1.0) as i32;
    if !follow_mouse && anchor_dialog != 0 {
        if let Some(rect) = dialog_rect(anchor_dialog) {
            if let Some((x, top)) = crate::mac_win::dock_beside_cg(rect, logical_w, logical_h) {
                return (x, top, w, h);
            }
        }
    }
    let (x, top, _) = crate::mac_win::mouse_anchor();
    (x, top, w, h)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn fj_rect(
    _follow_mouse: bool,
    _anchor_dialog: isize,
    logical_w: f32,
    logical_h: f32,
) -> (i32, i32, i32, i32) {
    (0, 0, (logical_w.max(1.0)) as i32, (logical_h.max(1.0)) as i32)
}
/// 把浮层夹回所在显示器工作区（只挪位置，不改尺寸）。
/// 停靠/结果增多导致长高时，贴底或贴右的窗口会顶出屏幕——这里兜底。
#[cfg(windows)]
pub fn clamp_floating(raw: isize) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let monitor = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi as *mut MONITORINFO).as_bool() {
            return;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let work = mi.rcWork;
        let x = rc.left.clamp(work.left, (work.right - w).max(work.left));
        let y = rc.top.clamp(work.top, (work.bottom - h).max(work.top));
        if x != rc.left || y != rc.top {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(target_os = "macos")]
pub fn clamp_floating(raw: isize) {
    crate::mac_win::clamp_on_screen(raw);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn clamp_floating(_raw: isize) {}
