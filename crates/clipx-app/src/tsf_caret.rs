//! TSF 光标信标的 clipx 侧消费者（Windows）。
//!
//! 职责：与 `crates/clipx-tsf` 的信标 DLL 通过共享内存 `Local\clipx-tsf-caret` 通信。
//!
//! 流程：
//! 1. 打开/创建共享内存视图。
//! 2. 控制块写 `request_seq`（自增），表示「请测一次当前光标」。
//! 3. 等 `ack_seq >= request_seq`（信标常驻线程每 40ms 轮询一次控制块）。
//! 4. 扫描结果槽 1..=63，取「前台 pid + 足够新鲜 + 尺寸合理」的最新一条。
//!
//! 协议常量与解析器在 `clipx-core::tsf_caret`（纯 Rust，三平台可测）。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use clipx_core::tsf_caret as proto;

/// 控制块魔数验证失败时的重试间隔（毫秒）。
const POLL_INTERVAL_MS: u64 = 8;
/// 等应答的总超时（毫秒）：确信目标里有钩子时才值得等足。
const ACK_TIMEOUT_MS: u64 = 400;
/// 等应答的短超时（毫秒）：钩子没装上时，只给别实例钩子一个合作应答的机会
/// （共享内存 seq 是跨进程的），不等足 400ms —— 没人听就是纯空烧。
const ACK_TIMEOUT_SHORT_MS: u64 = 80;
/// 结果槽的新鲜度上限（毫秒）。
pub const MAX_AGE_MS: u64 = 1500;

static REQUEST_SEQ: AtomicU32 = AtomicU32::new(1);
static CANCEL_SEQ: AtomicU32 = AtomicU32::new(1);

/// 共享内存视图（进程内单例）。
struct ShmView {
    ptr: *mut u8,
}

// 共享内存视图的指针是进程内固定的裸指针，跨线程只做定长读写。
unsafe impl Send for ShmView {}
unsafe impl Sync for ShmView {}

static SHM: std::sync::OnceLock<Option<ShmView>> = std::sync::OnceLock::new();

fn shm_view() -> Option<&'static ShmView> {
    SHM.get_or_init(|| {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, FILE_MAP_ALL_ACCESS, PAGE_READWRITE,
        };

        let name: Vec<u16> = proto::SHM_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let mapping = unsafe {
            CreateFileMappingW(
                HANDLE::default(),
                None,
                PAGE_READWRITE,
                0,
                (proto::SLOT_COUNT * proto::SLOT_SIZE) as u32,
                PCWSTR(name.as_ptr()),
            )
        };
        let Ok(mapping) = mapping else { return None };
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        if view.Value.is_null() {
            return None;
        }
        let ptr = view.Value as *mut u8;
        // 清掉上次运行可能残留的组字取消请求：cancel_seq 悬空会让宿主
        // 每收到一条消息都尝试结束 composition（输入法被反复打断）。
        unsafe {
            core::ptr::write_volatile((ptr as *mut u32).add(proto::ctrl::CANCEL_SEQ), 0);
            core::ptr::write_volatile((ptr as *mut u32).add(proto::ctrl::CANCEL_ACK), 0);
            core::ptr::write_volatile((ptr as *mut u32).add(proto::ctrl::CANCEL_RESULT), 0);
        }
        Some(ShmView { ptr })
    })
    .as_ref()
}

unsafe fn read_u32(base: *mut u8, index: usize) -> u32 {
    unsafe { core::ptr::read_volatile((base as *const u32).add(index)) }
}

unsafe fn write_u32(base: *mut u8, index: usize, value: u32) {
    unsafe { core::ptr::write_volatile((base as *mut u32).add(index), value) }
}

/// 共享内存视图指针（注入器与本模块共用）。
pub fn shm_init() -> Option<*mut u8> {
    shm_view().map(|v| v.ptr)
}

/// 写一次「请测一次」请求，返回本次 request_seq。
///
/// 首次使用会把控制块魔数/版本写好（信标侧只认 MAGIC_CTRL）。
///
/// **request_seq 必须跨 clipx 进程单调递增**：目标进程里的钩子用
/// `request_seq != ack_seq` 判断「有没有新请求」，而 `REQUEST_SEQ` 这个
/// 进程内计数器每次重启都从 1 开始，会与上次运行留下的 ack 撞车
/// （实测：第二次注入因 req==ack 被钩子直接跳过）。这里以共享内存里
/// 已有的值为基准取大者。
pub fn write_request(base: *mut u8) -> Option<u32> {
    let tick = now_tick();
    let seq = unsafe {
        let magic = read_u32(base, proto::ctrl::MAGIC);
        if magic != proto::MAGIC_CTRL {
            write_u32(base, proto::ctrl::MAGIC, proto::MAGIC_CTRL);
            write_u32(base, proto::ctrl::VERSION, proto::PROTOCOL_VERSION);
        }
        let prev = read_u32(base, proto::ctrl::REQUEST_SEQ);
        let local = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
        // 保证严格递增且不与历史 ack 冲突。
        let seq = prev.wrapping_add(1).max(local);
        write_u32(base, proto::ctrl::REQUEST_SEQ, seq);
        write_u32(base, proto::ctrl::REQUEST_TICK_LO, tick as u32);
        write_u32(base, proto::ctrl::REQUEST_TICK_HI, (tick >> 32) as u32);
        seq
    };
    Some(seq)
}

/// 写一次「请结束当前输入法组字」请求，返回本次 cancel_seq。
///
/// 与 `write_request` 共用控制块；旧 DLL 不认这两个字段，ack 不会推进，
/// 调用方等超时后按原逻辑继续（最多多等 100~200ms）。
pub fn write_cancel_request(base: *mut u8) -> Option<u32> {
    let seq = unsafe {
        let prev = read_u32(base, proto::ctrl::CANCEL_SEQ);
        let local = CANCEL_SEQ.fetch_add(1, Ordering::Relaxed);
        let seq = prev.wrapping_add(1).max(local);
        write_u32(base, proto::ctrl::CANCEL_SEQ, seq);
        seq
    };
    Some(seq)
}

/// 读控制块的 cancel_ack（信标已处理到的组字取消序号）。
pub fn read_cancel_ack(base: *mut u8) -> u32 {
    unsafe { read_u32(base, proto::ctrl::CANCEL_ACK) }
}

/// 读组字取消结果：0=失败，1=已清空，2=本来没有组字。
pub fn read_cancel_result(base: *mut u8) -> u32 {
    unsafe { read_u32(base, proto::ctrl::CANCEL_RESULT) }
}

/// 扫结果槽，取目标 pid 的最新一条（不发请求、不等应答）。
///
/// `want_pid == 0` 表示不按 pid 过滤，只要最新一条合理的。
pub fn scan_results(base: *mut u8, want_pid: u32) -> Option<proto::CaretRect> {
    let slots = read_slots(base);
    if want_pid == 0 {
        slots
            .iter()
            .flatten()
            .filter(|c| c.sane())
            .max_by_key(|c| (c.tick, c.seq))
            .copied()
    } else {
        proto::pick_latest(&slots, want_pid)
    }
}

/// 只扫现成：读共享内存里该 pid 的最新鲜结果，不写请求、不等应答（~0ms）。
/// 给"问过一次没人理"的短路路径用；扫到即自愈（调用方清静默记账）。
pub fn latest_fresh_result(want_pid: u32) -> Option<proto::CaretRect> {
    let base = shm_init()?;
    scan_results(base, want_pid).filter(|c| proto::is_fresh(c, now_tick(), MAX_AGE_MS))
}

/// 无 sane 过滤的扫描（退化矩形可见，供"活着但无文档"快速回落用）。
/// 见 `proto::pick_latest_any` 注释 —— 过滤版会把宿主的退化应答吞掉，
/// 等足超时才 TIMEOUT（实测桌面每 show 白烧 600ms）。
pub fn scan_latest_any(base: *mut u8, want_pid: u32) -> Option<proto::CaretRect> {
    proto::pick_latest_any(&read_slots(base), want_pid)
}

/// 读控制块的 ack_seq（宿主已处理的请求序号；== 本次 seq 即本次请求已处理）。
pub fn read_ack(base: *mut u8) -> u32 {
    unsafe { read_u32(base, proto::ctrl::ACK_SEQ) }
}

fn read_slots(base: *mut u8) -> Vec<Option<proto::CaretRect>> {
    let mut slots: Vec<Option<proto::CaretRect>> = Vec::with_capacity(proto::SLOT_COUNT - 1);
    for i in 1..proto::SLOT_COUNT {
        let off = i * proto::SLOT_SIZE;
        let buf =
            unsafe { std::slice::from_raw_parts((base as *const u8).add(off), proto::SLOT_SIZE) };
        slots.push(proto::parse_slot(buf));
    }
    slots
}

/// 当前系统 tick（毫秒），与信标侧的 `GetTickCount64` 同源。
fn now_tick() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    unsafe { GetTickCount64() }
}

/// 请求信标测一次光标，并返回前台 pid 对应的最新结果。
/// `timeout_ms`：等应答的上界。确信有钩子（刚装上/已驻留）时给足 400ms；
/// 钩子没装上时只给 80ms（扫别实例钩子的合作应答，不空烧）。
/// `want_pid` 传 0 表示不按 pid 过滤（只要最新一条）。
pub fn request_caret(want_pid: u32) -> Option<proto::CaretRect> {
    request_caret_with_timeout(want_pid, ACK_TIMEOUT_MS)
}

/// `request_caret` 的超时可配版（见 `ACK_TIMEOUT_SHORT_MS` 注释）。
pub fn request_caret_with_timeout(want_pid: u32, timeout_ms: u64) -> Option<proto::CaretRect> {
    let view = shm_view()?;
    let base = view.ptr;

    // 探测协议版本：v1（spike 旧 DLL）槽 0 即结果；v2 槽 0 是控制块。
    let magic0 = unsafe { read_u32(base, 0) };
    let version = match magic0 {
        proto::MAGIC_CTRL => 2u32,
        proto::MAGIC_SLOT => 1u32,
        // 首次使用：控制块还没初始化，按 v2 写好魔数/版本再走请求/应答。
        _ => 2u32,
    };

    if version == 1 {
        return read_v1_slot(base, want_pid);
    }

    let seq = write_request(base)?;

    // 等应答。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let mut acked = false;
    while std::time::Instant::now() < deadline {
        unsafe {
            if read_u32(base, proto::ctrl::ACK_SEQ) == seq {
                acked = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(POLL_INTERVAL_MS));
    }
    if !acked {
        // 没等到应答也照样扫一遍结果槽 —— 信标可能在更早的请求里已经测过。
        log_once_per(3_000, &format!("beacon: ack timeout for seq={seq}"));
    }

    scan_results(base, want_pid).filter(|c| proto::is_fresh(c, now_tick(), MAX_AGE_MS))
}

/// v1 协议读取：槽 0 就是结果槽，没有请求/应答。
fn read_v1_slot(base: *mut u8, want_pid: u32) -> Option<proto::CaretRect> {
    let mut best: Option<proto::CaretRect> = None;
    for i in 0..proto::SLOT_COUNT {
        let off = i * proto::SLOT_SIZE;
        let buf = unsafe {
            std::slice::from_raw_parts((base as *const u8).add(off), proto::SLOT_SIZE)
        };
        let Some(c) = proto::parse_slot(buf) else { continue };
        if want_pid != 0 && c.pid != want_pid {
            continue;
        }
        if !c.sane() {
            continue;
        }
        best = match best {
            Some(b) if b.tick > c.tick || (b.tick == c.tick && b.seq >= c.seq) => Some(b),
            _ => Some(c),
        };
    }
    best
}

static LAST_LOG: std::sync::Mutex<Option<(std::time::Instant, String)>> =
    std::sync::Mutex::new(None);

/// 节流日志（同一类消息最多每 `interval_ms` 打一次）。
fn log_once_per(interval_ms: u64, msg: &str) {
    use std::time::Instant;
    let mut guard = LAST_LOG.lock().unwrap();
    let now = Instant::now();
    if let Some((t, _)) = guard.as_ref() {
        if (now.duration_since(*t).as_millis() as u64) < interval_ms {
            return;
        }
    }
    *guard = Some((now, msg.to_string()));
    let path = std::env::temp_dir().join("clipx_beacon_client.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{}", msg);
    }
}

/// 取当前前台窗口的进程 id。
pub fn foreground_pid() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid
    }
}

/// 信标给出的矩形是**宿主客户区**坐标，需要换算到屏幕坐标。
///
/// 做法：拿前台窗口的 client→screen 偏移量加上。若结果明显不在前台窗口范围内，
/// 说明信标给的是屏幕坐标，直接用。
/// 诊断：前台窗口矩形 + 客户区矩形（屏幕坐标），用于核对 caret rect 的换算。
pub fn fg_geometry() -> String {
    let win = foreground_window_rect();
    let cli = client_rect_screen();
    format!("win={win:?} client={cli:?}")
}

/// 前台窗口**客户区**的屏幕矩形（比窗口矩形严格：排除标题栏）。
fn client_rect_screen() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow};
    let (ox, oy) = client_origin()?;
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetClientRect(fg, &mut rc).ok()?;
        Some((ox, oy, ox + rc.right, oy + rc.bottom))
    }
}

/// 整条光标矩形做同一套「屏幕坐标 / 客户区偏移」判定。
pub fn to_screen_rect(rect: &proto::CaretRect) -> Option<(i32, i32, i32, i32)> {
    let (l, t, r, b) = rect.rect;
    let (cx, cy) = rect.center();
    if let Some((cl, ct, cr, cb)) = client_rect_screen() {
        // 客户区矩形更严格：窗口贴左上角时，客户区坐标也落在窗口矩形内，
        // 用窗口矩形会把「客户区坐标」误判成「屏幕坐标」，整体偏移一个标题栏。
        if cl <= cx && cx <= cr && ct <= cy && cy <= cb {
            return Some((l, t, r, b));
        }
        if let Some((ox, oy)) = client_origin() {
            let s = (l + ox, t + oy, r + ox, b + oy);
            if cl <= s.0 && s.0 <= cr && ct <= s.1 && s.1 <= cb {
                return Some(s);
            }
        }
    }
    Some((l, t, r, b))
}

pub fn to_screen_point(rect: &proto::CaretRect) -> Option<(i32, i32)> {
    let (_l, t, r, b) = rect.rect;
    let (cx, cy) = rect.center();

    // 先按屏幕坐标试：落在**客户区**内就认为是屏幕坐标（窗口矩形会误判）。
    if let Some((cl, ct, cr, cb)) = client_rect_screen() {
        if cl <= cx && cx <= cr && ct <= cy && cy <= cb {
            return Some((cx, cy));
        }
        // 否则按客户区偏移换算。
        if let Some((ox, oy)) = client_origin() {
            let sx = cx + ox;
            let sy = cy + oy;
            if cl <= sx && sx <= cr && ct <= sy && sy <= cb {
                return Some((sx, sy));
            }
        }
    }
    // 兜底：用矩形右边缘（光标竖线的位置）作锚点。
    Some((r, (t + b) / 2))
}

fn foreground_window_rect() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetWindowRect(fg, &mut rc).ok()?;
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

fn client_origin() -> Option<(i32, i32)> {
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
        let mut pt = POINT { x: rc.left, y: rc.top };
        // windows 0.59: ClientToScreen 返回 Result<Infallible>（不会失败）
        let _ = ClientToScreen(fg, &mut pt);
        Some((pt.x, pt.y))
    }
}

/// 对外主入口：拿当前前台窗口的光标屏幕坐标。
///
/// 返回 `(点, 来源标签)`，来源标签形如 `tsf:beacon`，便于写进 `pos_debug.log`。
///
/// 路线乙：先按需注入到前台进程测一次（不碰 profile / 不碰输入法）；
/// 注入拿不到再退回「读共享内存里已有结果」（兼容路线甲/TIP 常驻形态）。
pub fn caret_screen_point() -> Option<((i32, i32), String)> {
    let (rect, tag) = measure_rect()?;
    let point = to_screen_point(&rect)?;
    Some((point, tag))
}

/// **非阻塞**读取共享内存里已有的新鲜结果（不写请求、不注入、不等应答，~0ms）。
///
/// 信标测量由 `warm_foreground_caret_async` 在后台线程完成，UI/逻辑线程只读
/// 现成结果，避免冷注入 600ms 同步等待把弹窗/行内补全拖慢。
pub fn latest_cached_point() -> Option<((i32, i32), String)> {
    let pid = foreground_pid();
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let rect = latest_fresh_result(pid)?;
    let point = to_screen_point(&rect)?;
    Some((point, "tsf:cached".to_string()))
}

/// 给弹窗主链路用的快速查询：先读缓存；缓存没有但目标已有热通道时，
/// 做一次短同步测量（通常 5~10ms）。冷目标直接返回 `None`，绝不触发慢注入。
pub fn quick_point() -> Option<((i32, i32), String)> {
    if let Some(p) = latest_cached_point() {
        return Some(p);
    }
    let pid = foreground_pid();
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    if !crate::tsf_inject::has_warm_target(pid) {
        return None;
    }
    let (rect, _) = crate::tsf_inject::measure_pid_caret(pid)?;
    let point = to_screen_point(&rect)?;
    Some((point, "tsf:inject".to_string()))
}

/// 后台预热一次当前前台窗口的 TSF 光标信标（同一进程 1.5s 内只跑一个）。
///
/// 仍保留 DLL 注入 + 宿主内 `ITfContextView::GetTextExt` 查询；只是把
/// 「注入/等应答」从逻辑线程挪到后台线程，结果写入共享内存供下一次读取。
pub fn warm_foreground_caret_async() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    let pid = foreground_pid();
    if pid == 0 || pid == std::process::id() {
        return;
    }
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static LAST: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    {
        let Ok(mut guard) = LAST.lock() else {
            RUNNING.store(false, Ordering::SeqCst);
            return;
        };
        if let Some((p, at)) = *guard {
            if p == pid && at.elapsed() < Duration::from_millis(1500) {
                RUNNING.store(false, Ordering::SeqCst);
                return;
            }
        }
        *guard = Some((pid, Instant::now()));
    }
    let spawned = std::thread::Builder::new()
        .name("clipx-caret-warm".into())
        .spawn(move || {
            // 按发起时的 pid 测（不让工作线程启动竞态把信标注入到刚切过去的别的进程）。
            let _ = crate::tsf_inject::measure_pid_caret(pid);
            RUNNING.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// 光标矩形（屏幕坐标，l/t/r/b）。ghost 要靠它对齐行底与字号。
pub fn caret_screen_rect() -> Option<((i32, i32, i32, i32), String)> {
    let (rect, tag) = measure_rect()?;
    let r = to_screen_rect(&rect)?;
    Some((r, tag))
}

fn measure_rect() -> Option<(proto::CaretRect, String)> {
    let pid = foreground_pid();
    if pid == 0 {
        return None;
    }

    // 注入测量（按需、一次一个、用完即摘）。
    if let Some((rect, got_pid)) = crate::tsf_inject::measure_foreground_caret() {
        let _ = got_pid;
        return Some((rect, "tsf:inject".to_string()));
    }

    // 本轮宿主已应答（sane 的上面已返回；剩下的是退化/无结果）→ 直接回落，
    // 不再写新序号问第二遍（刚说完无文档，再问还是无文档，白烧一轮等待）。
    if crate::tsf_inject::last_measure_saw_liveness() {
        return None;
    }

    // 兜底：读共享内存里的既有结果（路线甲常驻信标 / 协议 v1）。
    // 钩子没装上（DLL 缺失/目标拒绝/UIPI）时不等足 400ms —— 不会有人应答，
    // 等满就是纯空烧（实测 dev 构建每 show 烧 401ms）。只给 80ms 短等待
    // （别实例的钩子可能合作应答）+ 扫现成新鲜结果；同 pid 短时间内问过
    // 一次没人理（`no_hook_quiet`），连 80ms 都省了，只写请求 + 扫现成。
    // 落点语义不变：扫不到就走后面的启发式链。
    let rect = if crate::tsf_inject::last_measure_had_hook() {
        request_caret(pid)?
    } else if crate::tsf_inject::no_hook_quiet(pid) {
        write_request(shm_init()?)?;
        let hit = latest_fresh_result(pid);
        if hit.is_some() {
            crate::tsf_inject::clear_no_hook_quiet();
        }
        hit?
    } else {
        let hit = request_caret_with_timeout(pid, ACK_TIMEOUT_SHORT_MS);
        if hit.is_some() {
            crate::tsf_inject::clear_no_hook_quiet();
        } else {
            crate::tsf_inject::note_no_hook_quiet(pid);
        }
        hit?
    };
    Some((rect, "tsf:beacon".to_string()))
}
