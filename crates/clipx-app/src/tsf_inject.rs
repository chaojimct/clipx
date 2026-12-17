//! 路线乙：按需注入 —— 在目标进程内自主测量 caret（Windows）。
//!
//! 与路线甲（注册成 TSF TIP profile）的本质区别：**全程不碰输入法**。
//! 不调用任何 profile API，不销毁/重建用户的 TIP 实例，不动 keyboard
//! openclose compartment ⇒ 微信输入法的中/英态（存在它自己实例内存里）
//! 原样保留；也不往 HKLM 注册，Win+Space 输入法列表里不会多出一项。
//!
//! 流程（按需 + 钩子短驻留，平衡"零常驻"与"首次慢"）：
//! 1. 取当前焦点窗口线程（Electron 的 TSF 上下文挂在浏览器 UI 线程上）。
//! 2. `SetWindowsHookExW(WH_GETMESSAGE, …, target_tid)` 把信标 DLL 注入该进程；
//!    钩子回调 `ClipxCaretHookProc` 在**宿主 UI 线程内**跑一次只读测量。
//! 3. `PostThreadMessageW` 唤醒目标线程，等共享内存里出现本 pid 的新结果。
//! 4. 钩子**驻留 `HOOK_GRACE_MS`**（默认 5s）：同一应用连续呼出不重复装钩，
//!    首次注入的 DLL 加载成本只付一次；过期或换目标进程时自动摘除。
//!
//! 失败一律静默返回 None，由 `win_popup` 的老链路兜底。

use clipx_core::tsf_caret as proto;
use std::sync::Mutex;
use std::time::Instant;

/// 诊断日志：写 `%TEMP%\clipx_inject.log`，用于定位注入失败原因。
fn ilog(msg: &str) {
    use std::io::Write;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    let tick = unsafe { GetTickCount64() };
    let path = std::env::temp_dir().join("clipx_inject.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{tick}ms] {msg}");
    }
}

/// 钩子驻留时长（毫秒）：同一目标线程在此窗口内重复测量不再装钩。
const HOOK_GRACE_MS: u64 = 5_000;
/// 等目标线程应答的总超时（毫秒）——**首次装钩**（DLL 要进目标进程）。
///
/// 400 → 600：宿主 UI 线程被渲染/模态循环占住时，`PostThreadMessageW` 唤醒
/// 可能晚到几百毫秒；首次没测出来就是「首呼位置不对」，比多等 100ms 更伤。
/// 正常路径注入 + 测量只要 110~130ms，这个上界只在极端情况才会吃满。
const WAIT_TIMEOUT_FRESH_MS: u64 = 600;
/// 等目标线程应答的总超时（毫秒）——钩子已驻留（热路径）。
const WAIT_TIMEOUT_WARM_MS: u64 = 80;
/// 轮询间隔（毫秒）。
const POLL_MS: u64 = 4;
/// 结果新鲜度上限（毫秒），与 tsf_caret 侧保持一致。
const MAX_AGE_MS: u64 = 1500;

/// 驻留钩子缓存：同一 UI 线程短时间内的重复测量直接复用，省掉重复装钩。
struct HookEntry {
    hook: windows::Win32::UI::WindowsAndMessaging::HHOOK,
    tid: u32,
    /// 装钩时的目标进程：排查「同一 tid 换进程」用，当前只落日志不参与判定。
    #[allow(dead_code)]
    pid: u32,
    installed_at: Instant,
}

// HHOOK 是内核句柄（非指针），跨线程持有没有数据竞争。
unsafe impl Send for HookEntry {}
unsafe impl Sync for HookEntry {}

impl Drop for HookEntry {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx;
            let _ = UnhookWindowsHookEx(self.hook);
        }
    }
}

static HOOK_CACHE: Mutex<Option<HookEntry>> = Mutex::new(None);

/// 「连应答都没有」的进程临时跳过记账（注入失败 / 钩子装不上）。
///
/// **只统计真超时**：信标按时应答、只是矩形退化（宿主此刻没有 TSF 文档，
/// 例如企业微信焦点停在聊天列表而不是输入框）不计入 —— 那是宿主环境问题，
/// 不是信标坏了。曾经把退化也计入，结果在非输入区呼出两次就把整个进程拉黑
/// 60 秒，期间用户点回输入框也只吃启发式假点（现场复现：位置整段错）。
///
/// 冷却窗口同时从 60s 收到 6s：信标是唯一像素级真值，宁可偶尔多等几十毫秒，
/// 也不该长时间放弃它 —— 放弃的代价是落点不可信。
const BEACON_FAIL_LIMIT: u32 = 3;
const BEACON_FAIL_COOLDOWN_MS: u128 = 6_000;
static BEACON_FAIL: Mutex<Option<(u32, u32, Instant)>> = Mutex::new(None); // (pid, fails, last_fail)

/// 上次测量是否确认目标里有钩子（装上新的或复用驻留的）。
/// `caret_screen_point` 据此决定兜底等待时长：没钩子就不会有"我们的"应答，
/// 只给短等待 + 扫现成，不烧足 400ms（DLL 缺失/目标拒绝/UIPI 下每 show 省 ~320ms）。
static LAST_HAD_HOOK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 上次 `measure_*` 是否确认目标里有钩子（见 `LAST_HAD_HOOK`）。
pub fn last_measure_had_hook() -> bool {
    LAST_HAD_HOOK.load(std::sync::atomic::Ordering::SeqCst)
}

/// 上次测量宿主是否应答过（OK / 退化 / ack 无结果都算；TIMEOUT/装不上/黑名单不算）。
/// 应答过 = 本轮已问清（有就是有、没有就是没有），`caret_screen_point` 不再调
/// `request_caret` 写新序号问第二遍 —— 宿主刚说完无文档，再问一次还是无文档，
/// 白烧一轮等待（桌面每 show 多 ~100ms 的来源）。每次测量入口先清零。
static LAST_LIVENESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 上次 `measure_*` 宿主是否应答过（见 `LAST_LIVENESS`）。
pub fn last_measure_saw_liveness() -> bool {
    LAST_LIVENESS.load(std::sync::atomic::Ordering::SeqCst)
}

/// 没钩子时的静默记账（pid → 上次"等了也没人理"的时刻）：
/// 短等待没捡到新鲜结果 → 同 pid 短时间内不再重复等，直接写请求 + 扫现成。
/// 下次扫到新鲜结果即自愈（`clear_no_hook_quiet`）。
/// 只影响"装不上钩子"的路径（dev 没 DLL / 目标拒绝 / UIPI），有钩子时恒走全等待。
const QUIET_TTL_MS: u128 = 10_000;
static NO_HOOK_QUIET: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

/// 同 pid 短时间内已确认"等也没人理" → 跳过短等待（调用方只扫现成，~0ms）。
pub fn no_hook_quiet(pid: u32) -> bool {
    if let Ok(guard) = NO_HOOK_QUIET.lock() {
        if let Some((p, at)) = *guard {
            if p == pid && at.elapsed().as_millis() < QUIET_TTL_MS {
                return true;
            }
        }
    }
    false
}

/// 短等待结束也没捡到新鲜结果 → 记一笔（同 pid 10s 内不再等）。
pub fn note_no_hook_quiet(pid: u32) {
    if let Ok(mut guard) = NO_HOOK_QUIET.lock() {
        *guard = Some((pid, Instant::now()));
    }
}

/// 捡到新鲜结果 → 静默记账作废（有人在听，下次照常等）。
pub fn clear_no_hook_quiet() {
    if let Ok(mut guard) = NO_HOOK_QUIET.lock() {
        *guard = None;
    }
}

fn beacon_blacklisted(pid: u32) -> bool {
    let Ok(mut guard) = BEACON_FAIL.lock() else {
        return false;
    };
    match *guard {
        Some((p, fails, since)) if p == pid => {
            if fails >= BEACON_FAIL_LIMIT {
                if since.elapsed().as_millis() < BEACON_FAIL_COOLDOWN_MS {
                    return true;
                }
                // 冷却结束：清零重试（应用可能换了输入框）。
                *guard = Some((pid, 0, Instant::now()));
            }
            false
        }
        _ => false,
    }
}

fn beacon_note_fail(pid: u32) {
    if let Ok(mut guard) = BEACON_FAIL.lock() {
        match *guard {
            Some((p, fails, _)) if p == pid => {
                *guard = Some((pid, fails + 1, Instant::now()));
            }
            _ => {
                *guard = Some((pid, 1, Instant::now()));
            }
        }
    }
}

fn beacon_note_ok(pid: u32) {
    if let Ok(mut guard) = BEACON_FAIL.lock() {
        if matches!(*guard, Some((p, _, _)) if p == pid) {
            *guard = None;
        }
    }
}

/// 注入模式下的测量入口。
///
/// 返回 `(CaretRect, tag)`；拿不到就 `None`，由调用方回落老链路。
pub fn measure_foreground_caret() -> Option<(proto::CaretRect, u32)> {
    let (target_tid, target_pid) = focus_thread()?;
    ilog(&format!(
        "measure_fg: tid={target_tid} pid={target_pid}"
    ));
    measure_thread_caret(target_tid, target_pid)
}

/// 请求信标结束当前输入法组字（TSF composition），供 Tab 整段替换前使用。
///
/// 通过共享内存 `cancel_seq/cancel_ack` 下发；信标在宿主 UI 线程的
/// `WH_GETMESSAGE` 回调里执行 `ITfEditSession`：清空 composition range 的
/// 文本并把 selection 收拢到末尾，让 IME 结束组字。返回 true = 信标已 ack。
pub fn cancel_foreground_composition() -> u32 {
    let Some((target_tid, target_pid)) = focus_thread() else {
        ilog("cancel composition: no focus thread");
        return 0;
    };
    if target_pid == std::process::id() {
        return 0;
    }
    let ready = if target_is_32bit(target_pid) {
        ensure_injected_beacon(target_pid).is_some()
    } else {
        ensure_hook(target_tid, target_pid).is_some()
    };
    if !ready {
        ilog(&format!(
            "cancel composition: beacon not ready tid={target_tid} pid={target_pid}"
        ));
        return 0;
    }
    let Some(base) = crate::tsf_caret::shm_init() else {
        return 0;
    };
    let Some(seq) = crate::tsf_caret::write_cancel_request(base) else {
        return 0;
    };
    unsafe {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        let _ = PostThreadMessageW(target_tid, 0 /*WM_NULL*/, WPARAM(0), LPARAM(0));
    }
    let deadline = Instant::now() + std::time::Duration::from_millis(200);
    while Instant::now() < deadline {
        if crate::tsf_caret::read_cancel_ack(base) == seq {
            let result = crate::tsf_caret::read_cancel_result(base);
            ilog(&format!(
                "cancel composition: acked seq={seq} pid={target_pid} result={result}"
            ));
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(POLL_MS));
    }
    ilog(&format!(
        "cancel composition: timeout seq={seq} pid={target_pid}"
    ));
    0
}

/// 对指定 pid 的 UI 线程做一次注入测量（自检用，不依赖抢焦点）。
///
/// 与 `measure_foreground_caret` 同一条链路，只是目标线程由调用方指定。
pub fn measure_pid_caret(target_pid: u32) -> Option<(proto::CaretRect, u32)> {
    if target_pid == 0 || target_pid == std::process::id() {
        return None;
    }
    let target_tid = ui_thread_of(target_pid)?;
    measure_thread_caret(target_tid, target_pid)
}

/// 目标进程是否 32 位（WOW64）。
///
/// 本进程是 x64 时，32 位目标无法加载 x64 信标 DLL；这种进程一次都不可能成功，
/// 与其每次呼出白等 400ms 再进黑名单，不如一次问清直接跳过。
fn target_is_32bit(pid: u32) -> bool {
    #[cfg(not(windows))]
    {
        let _ = pid;
        return false;
    }
    #[cfg(windows)]
    {
        // 仅当自己是 64 位时才有「x64 DLL 进不去 32 位进程」的问题。
        if cfg!(target_pointer_width = "32") {
            return false;
        }
        use windows::Win32::Foundation::{CloseHandle, BOOL};
        use windows::Win32::System::Threading::{
            IsWow64Process, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut wow = BOOL(0);
            let ok = IsWow64Process(h, &mut wow).is_ok();
            let _ = CloseHandle(h);
            ok && wow.as_bool()
        }
    }
}

fn measure_thread_caret(target_tid: u32, target_pid: u32) -> Option<(proto::CaretRect, u32)> {
    if target_pid == std::process::id() {
        return None; // 自己不注入
    }
    // 本轮先清活性：只有宿主实际应答才置 true（OK/退化/ack 无结果）。
    LAST_LIVENESS.store(false, std::sync::atomic::Ordering::SeqCst);
    // 黑名单先查：已确认测不出的宿主（CEF 一类）不该再付注入/装钩的代价。
    // 顺序曾经反了 —— 32 位目标先进再判黑名单，等于每次白花 130ms 重注入。
    if beacon_blacklisted(target_pid) {
        ilog(&format!(
            "measure: skip pid={target_pid} (blacklisted, beacon never works here)"
        ));
        return None;
    }
    // 32 位目标：x64 进程的 `SetWindowsHookEx` 装不进 WOW64 宿主（位数必须一致）。
    // 改走「远程注入 x86 信标 → 由 DLL 在宿主内自装钩子」。
    // 以前这里直接放弃，企业微信/WPS/腾讯会议等 32 位应用只能吃启发式落点；
    // 现在它们和 64 位应用一样能拿到像素级 caret。
    let mut is32 = false;
    let mut injected_now = false;
    if target_is_32bit(target_pid) {
        match ensure_injected_beacon(target_pid) {
            Some(fresh) => {
                is32 = true;
                injected_now = fresh;
            }
            None => {
                ilog(&format!(
                    "measure: skip pid={target_pid} (32-bit target, beacon injection failed)"
                ));
                LAST_HAD_HOOK.store(false, std::sync::atomic::Ordering::SeqCst);
                return None;
            }
        }
    }
    let base = crate::tsf_caret::shm_init()?;
    let start_tick = now_tick();
    let seq = crate::tsf_caret::write_request(base)?;

    // 32 位宿主走「注入 + DLL 自装钩子」，钩子常驻在宿主里，无需再从这边装。
    let warm = if is32 {
        !injected_now
    } else {
        // 复用驻留钩子，或装新的。
        match ensure_hook(target_tid, target_pid) {
            Some(w) => w,
            None => {
                // 钩子没装上：后继的等待注定落空，记一笔，调用方走短等待。
                LAST_HAD_HOOK.store(false, std::sync::atomic::Ordering::SeqCst);
                return None;
            }
        }
    };
    LAST_HAD_HOOK.store(true, std::sync::atomic::Ordering::SeqCst);
    let wait_ms = if warm {
        WAIT_TIMEOUT_WARM_MS
    } else {
        WAIT_TIMEOUT_FRESH_MS
    };
    ilog(&format!(
        "measure: tid={target_tid} pid={target_pid} warm={warm} wait={wait_ms}ms"
    ));

    // 唤醒目标线程，让 WH_GETMESSAGE 立刻回调。
    unsafe {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        let _ = PostThreadMessageW(target_tid, 0 /*WM_NULL*/, WPARAM(0), LPARAM(0));
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
    while std::time::Instant::now() < deadline {
        // 不过滤 sane：退化矩形（宿主此刻无 TSF 文档）也可见 —— 信标活着，
        // 等满超时毫无意义，直接回落（过滤版会把它吞掉，桌面每 show 白烧 600ms）。
        if let Some(c) = crate::tsf_caret::scan_latest_any(base, target_pid) {
            if c.tick >= start_tick && proto::is_fresh(&c, now_tick(), MAX_AGE_MS) {
                if c.sane() {
                    ilog(&format!("measure: OK rect={:?}", c.rect));
                    beacon_note_ok(target_pid);
                    LAST_LIVENESS.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Some((c, target_pid));
                }
                // 信标活着、也按时应答了，但矩形退化（高度 0，如企业微信的 Qt 自绘
                // 输入框给 `GetTextExt` 返回 (2559,1379)-(2560,1379)，桌面 Shell
                // 给 (2879,1823)-(2880,1823)）——说明该宿主此刻没有可测的 TSF 文档。
                // 等满超时毫无意义，立刻回落启发式。
                //
                // 这里**记成功不记失败**：能应答就证明「注入成功 + 钩子活着」，
                // 通信链路是好的，退化只是宿主当前没有文本焦点。记失败会把用户
                // 正常的使用节奏（先在列表里呼出一两次、再点进输入框）变成
                // 「进程被拉黑、落点整段错」。
                // 故意**不**抹注入缓存：信标本身是好的，用户点进真正的输入框后
                // 同一个 DLL 还能测出结果，抹掉只会白付一次 130ms 重注入。
                ilog(&format!(
                    "measure: degenerate rect={:?} pid={target_pid} (beacon alive, no TSF document)",
                    c.rect
                ));
                beacon_note_ok(target_pid);
                LAST_LIVENESS.store(true, std::sync::atomic::Ordering::SeqCst);
                return None;
            }
        }
        // 宿主已处理本次请求（ack 落盘）但无可用结果：publish 先于 ack，
        // ack 到时结果一定可见 —— 收尾再扫一次确认，仍无即回落，不等足。
        if crate::tsf_caret::read_ack(base) == seq {
            if let Some(c) = crate::tsf_caret::scan_latest_any(base, target_pid) {
                if c.tick >= start_tick
                    && proto::is_fresh(&c, now_tick(), MAX_AGE_MS)
                    && c.sane()
                {
                    ilog(&format!("measure: OK(late) rect={:?}", c.rect));
                    beacon_note_ok(target_pid);
                    LAST_LIVENESS.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Some((c, target_pid));
                }
            }
            ilog(&format!(
                "measure: acked pid={target_pid} (no usable result, fall back)"
            ));
            beacon_note_ok(target_pid);
            LAST_LIVENESS.store(true, std::sync::atomic::Ordering::SeqCst);
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(POLL_MS));
    }
    ilog(&format!(
        "measure: TIMEOUT pid={target_pid} (no result in {wait_ms}ms)"
    ));
    beacon_note_fail(target_pid);
    // 32 位注入缓存一旦测量失败就作废：可能是 pid 被复用（缓存里的进程已退出，
    // 新进程没装信标），也可能是信标装歪了。下次呼出重新注入比一直吃旧缓存稳。
    if is32 {
        forget_injected(target_pid);
    }
    None
}

/// 抹掉某 pid 的「已注入」记账，迫使下次重新注入。
fn forget_injected(pid: u32) {
    if let Ok(mut g) = INJECTED.lock() {
        g.retain(|(p, _)| *p != pid);
    }
}

/// 已注入信标的 32 位进程缓存：pid → 注入时刻。
///
/// 进程退出后 pid 可能被复用，所以带 TTL 兜底（不追求精确，只在过期后重注一次）。
const INJECT_TTL_MS: u128 = 600_000; // 10 分钟
static INJECTED: Mutex<Vec<(u32, Instant)>> = Mutex::new(Vec::new());

/// 32 位宿主的信标是否已经注入并可用（热通道）。
pub fn foreground_beacon_warm() -> bool {
    let Some((_tid, pid)) = focus_thread() else {
        return false;
    };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    if !target_is_32bit(pid) {
        // 64 位宿主走按需 SetWindowsHookEx 链路，不依赖 32 位注入缓存。
        return true;
    }
    let Ok(mut g) = INJECTED.lock() else {
        return false;
    };
    g.retain(|(p, at)| *p != pid || at.elapsed().as_millis() < INJECT_TTL_MS);
    g.iter().any(|(p, _)| *p == pid)
}

/// 后台预热 32 位前台宿主的信标 DLL（只注入并装钩子，不写测量请求、
/// 不调用 GetTextExt）。供企业微信行内补全的首帧定位使用：避免冷注入
/// 卡住逻辑线程，同时不触碰输入法组字。
pub fn warm_foreground_beacon_async() {
    if foreground_beacon_warm() {
        return;
    }
    let Some((_tid, pid)) = focus_thread() else {
        return;
    };
    if pid == 0 || pid == std::process::id() || !target_is_32bit(pid) {
        return;
    }
    static WARM_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static WARM_LAST: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
    if let Ok(mut last) = WARM_LAST.lock() {
        if let Some((p, at)) = *last {
            if p == pid && at.elapsed().as_millis() < 800 {
                return;
            }
        }
        *last = Some((pid, Instant::now()));
    }
    let prev = WARM_PID.swap(pid, std::sync::atomic::Ordering::SeqCst);
    if prev == pid {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("clipx-beacon-warm".into())
        .spawn(move || {
            let _ = ensure_injected_beacon(pid);
            if WARM_PID.load(std::sync::atomic::Ordering::SeqCst) == pid {
                WARM_PID.store(0, std::sync::atomic::Ordering::SeqCst);
            }
        });
    if spawned.is_err() {
        if WARM_PID.load(std::sync::atomic::Ordering::SeqCst) == pid {
            WARM_PID.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// 确保 32 位宿主进程里已加载 x86 信标、且钩子已挂上。
///
/// 返回 `Some(true)` = 本次刚注入（首次，等待窗口要放宽）；
/// `Some(false)` = 之前注入过（热路径）；`None` = 注入失败，调用方回落启发式。
///
/// 幂等：同一 pid 在 TTL 内只注入一次。信标的 `ClipxBeaconStart` 自身也幂等，
/// 即使并发进来重复调用，也只会装一套钩子。
fn ensure_injected_beacon(pid: u32) -> Option<bool> {
    {
        let mut g = INJECTED.lock().ok()?;
        g.retain(|(p, at)| *p != pid || at.elapsed().as_millis() < INJECT_TTL_MS);
        if g.iter().any(|(p, _)| *p == pid) {
            return Some(false);
        }
    }
    let t0 = Instant::now();
    match clipx_filejump::inject::win::inject_caret_beacon(pid) {
        Ok(n) if n > 0 => {
            ilog(&format!(
                "inject_beacon: ok pid={pid} hooks={n} in {:?}",
                t0.elapsed()
            ));
            if let Ok(mut g) = INJECTED.lock() {
                if g.len() >= 16 {
                    g.remove(0);
                }
                g.push((pid, Instant::now()));
            }
            Some(true)
        }
        Ok(n) => {
            ilog(&format!(
                "inject_beacon: zero hooks pid={pid} (n={n}) in {:?}",
                t0.elapsed()
            ));
            None
        }
        Err(e) => {
            ilog(&format!("inject_beacon: failed pid={pid} err={e:?}"));
            None
        }
    }
}

/// 确保目标线程上有可用的钩子。返回 `true` 表示复用了驻留钩子（热路径）。
fn ensure_hook(target_tid: u32, target_pid: u32) -> Option<bool> {
    let mut cache = HOOK_CACHE.lock().ok()?;

    // 命中：同 tid 且未过期 → 直接复用。
    if let Some(entry) = cache.as_ref() {
        if entry.tid == target_tid
            && entry.installed_at.elapsed().as_millis() as u64 <= HOOK_GRACE_MS
        {
            ilog(&format!("ensure_hook: reuse warm tid={target_tid}"));
            return Some(true);
        }
    }

    // 未命中：先摘旧的（换目标或过期），再装新的。
    *cache = None;
    ilog(&format!("ensure_hook: installing new tid={target_tid} pid={target_pid}"));
    let hook = install_hook(target_tid)?;
    ilog(&format!("ensure_hook: installed ok tid={target_tid}"));
    *cache = Some(HookEntry {
        hook,
        tid: target_tid,
        pid: target_pid,
        installed_at: Instant::now(),
    });
    Some(false)
}

/// 找出指定进程里「拥有可见顶层窗口」的 UI 线程 id。
fn ui_thread_of(target_pid: u32) -> Option<u32> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };

    struct Ctx {
        pid: u32,
        tid: u32,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.pid && tid != 0 {
            ctx.tid = tid;
            return BOOL(0); // 找到即停
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pid: target_pid, tid: 0 };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    if ctx.tid == 0 {
        None
    } else {
        Some(ctx.tid)
    }
}

/// 取「当前真正持有键盘焦点」的窗口线程。
///
/// Electron 的 TSF 上下文挂在**浏览器 UI 线程**（顶层窗口线程）上，
/// 所以这里优先用 `GetGUIThreadInfo` 的焦点窗，回落到前台窗口。
fn focus_thread() -> Option<(u32, u32)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };
    unsafe {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut gti).is_ok() && !gti.hwndFocus.is_invalid() {
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(gti.hwndFocus, Some(&mut pid));
            if tid != 0 && pid != 0 {
                return Some((tid, pid));
            }
        }
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(fg, Some(&mut pid));
        if tid == 0 || pid == 0 {
            return None;
        }
        Some((tid, pid))
    }
}

/// 把信标 DLL 挂到目标线程上（`WH_GETMESSAGE`）。
///
/// 返回 `HHOOK`，由调用方（`HookEntry`）负责摘除。
fn install_hook(target_tid: u32) -> Option<windows::Win32::UI::WindowsAndMessaging::HHOOK> {
    use windows::Win32::Foundation::{FARPROC, HINSTANCE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_GETMESSAGE};

    let dll_path = beacon_dll_path()?;
    ilog(&format!("install_hook: dll={}", dll_path.display()));
    let wide: Vec<u16> = dll_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let hmod = LoadLibraryW(windows::core::PCWSTR(wide.as_ptr())).ok()?;
        let proc: FARPROC =
            GetProcAddress(hmod, windows::core::s!("ClipxCaretHookProc"));
        let Some(proc) = proc else {
            ilog("install_hook: GetProcAddress(ClipxCaretHookProc) failed");
            return None;
        };
        let hook_proc: windows::Win32::UI::WindowsAndMessaging::HOOKPROC =
            Some(std::mem::transmute::<_, unsafe extern "system" fn(_, _, _) -> _>(proc));

        let hhk = match SetWindowsHookExW(WH_GETMESSAGE, hook_proc, Some(HINSTANCE(hmod.0)), target_tid) {
            Ok(h) => h,
            Err(e) => {
                ilog(&format!("install_hook: SetWindowsHookExW failed tid={target_tid} err={e}"));
                return None;
            }
        };
        ilog(&format!("install_hook: ok hhk={:?}", hhk));
        Some(hhk)
    }
}

/// 信标 DLL 路径：优先 clipx.exe 同目录（安装态），回落仓库 target/release（开发态）。
fn beacon_dll_path() -> Option<std::path::PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let candidates = [
        exe_dir.join("clipx_caret_beacon.dll"),
        exe_dir.join("../../clipx_caret_beacon.dll"),
        exe_dir.join("../clipx_caret_beacon.dll"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

/// 自检用：把解析到的信标 DLL 路径打出来。
pub fn debug_dll_path() -> Option<std::path::PathBuf> {
    beacon_dll_path()
}

fn now_tick() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    unsafe { GetTickCount64() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 黑名单策略：只对「连应答都没有」计数，退化（宿主此刻没有 TSF 文档）不算。
    ///
    /// 现场事故：企业微信焦点停在会话列表时呼出两次 → 两次退化被当成失败 →
    /// 整个进程被拉黑 60 秒 → 用户点回输入框，落点整段错（只吃 gui 假点）。
    ///
    /// 三个记账函数共用一个进程内静态，所以合成一个用例（多测例会互相覆盖）。
    #[test]
    fn beacon_fail_policy_only_counts_real_timeouts() {
        let pid = u32::MAX - 7;

        // 退化走 note_ok：任意多次都不该被拉黑。
        for _ in 0..10 {
            beacon_note_ok(pid);
        }
        assert!(!beacon_blacklisted(pid), "退化不等于失败，不该拉黑");

        // 真超时才计数，且要到阈值才拉黑。
        for i in 1..BEACON_FAIL_LIMIT {
            beacon_note_fail(pid);
            assert!(!beacon_blacklisted(pid), "第 {i} 次超时未达阈值，不该拉黑");
        }
        beacon_note_fail(pid);
        assert!(beacon_blacklisted(pid), "达到阈值后应拉黑");

        // 一次成功立即解禁（用户可能刚换到真正的输入框）。
        beacon_note_ok(pid);
        assert!(!beacon_blacklisted(pid), "成功一次应立刻解禁");

        // 冷却窗口不能太长：信标是唯一像素级真值，长时间放弃等于落点不可信。
        assert!(BEACON_FAIL_COOLDOWN_MS <= 6_000);
    }
}
