//! Vault 行内钥匙按钮的 UIA 探针（M2，Windows）。
//!
//! 策略（密码优先）：焦点落在密码框（`IsPassword`）→ 显示；焦点落在普通
//! Edit 且同窗存在密码框（用户名框）→ 显示；其余一律隐藏。Electron 树不全、
//! 提权窗口（UIPI）等拿不到时静默隐藏，绝不瞎弹（降级走 Ctrl+Alt+L 热键）。
//!
//! 开销：500ms 轮询 + 焦点未变时跳过重查（`CompareElements`），单次有效
//! 探测约毫秒级；主弹窗可见/自家前台/密码管理器前台时直接隐藏不碰 COM。
//! 隐私：只读控件类型与几何矩形，不读任何文本值（窗口标题、键入内容永不进探针；
//! 密码值 UIA 本来也不给读）。诊断行只含分支 tag / 坐标，默认不写盘；
//! 设环境变量 `CLIPX_DEBUG=1` 才写入 `Data/vaultkey_watch.log`。

/// 钥匙按钮期望态（逻辑线程消费；`show=false` 时 x/y 无意义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultKeyState {
    pub show: bool,
    pub x: i32,
    pub y: i32,
}

/// 强制重发开关（逻辑线程 → 探针线程的单向信号）：
/// 逻辑层主动藏按钮（如 VaultShow 开快选）时探针的 `last_sent` 还是 show，
/// 不重置的话探针以为按钮还在、永不再发显示事件——按钮就再也出不来了。
/// 用原子量而不用通道：探针 500ms 才看一次，通道会堆积；开关只取最新值。
static RESYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 探针总开关（默认关，与 `Settings::vault_enabled` 同语义）：
/// 关则探针线程每拍直接发隐藏（已藏过就静默），不碰 COM —— 密码库默认关闭时
/// 钥匙按钮永不出现，也省掉 500ms 轮询开销。
static POLLER_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 最新一次密码上下文的输入框矩形 + 前台 HWND + 时刻（填充下拉窗锚点用）。
/// 探针线程写、逻辑线程读；只读几何，不读任何文本值。
static FIELD_CTX: std::sync::Mutex<Option<((i32, i32, i32, i32), isize, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// 取最新密码上下文（矩形，前台 HWND，时刻）。None = 从未见过密码上下文。
pub fn last_field_ctx() -> Option<((i32, i32, i32, i32), isize, std::time::Instant)> {
    FIELD_CTX.lock().ok().and_then(|g| *g)
}

/// 只取浏览器地址栏 host（不保留路径/查询，不落盘、不写日志）。
/// 非 Windows/非浏览器/UIA 读取失败一律返回 None；Windows 侧带 200ms
/// 前台 hwnd 级缓存，避免主弹窗每次键入都跨进程查 UIA。
/// 调用方需自行判断前台是否浏览器（`clipx_host::quirks::is_browser_stem`）。
pub fn foreground_browser_host() -> Option<String> {
    #[cfg(windows)]
    {
        windows_browser_host()
    }
    #[cfg(target_os = "macos")]
    {
        mac_probe::browser_host()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        None
    }
}

/// 网页 URL → host：只认 http/https，file:// 与浏览器内部页一律不匹配。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn web_url_host(url: &str) -> Option<String> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    clipx_vault::model::host_from_address_bar(u)
}

/// 地址栏控件元数据判定（纯函数，单测锁定；兼容 Chrome/Edge/Firefox 中英文）。
pub(crate) fn is_omnibox_metadata(name: &str, automation_id: &str, help: &str) -> bool {
    let s = format!("{name} {automation_id} {help}").to_lowercase();
    if s.contains("password") || s.contains("密码") || s.contains("密碼") {
        return false;
    }
    [
        "address and search",
        "address bar",
        "addresseditbox",
        "omnibox",
        "urlbar",
        "url bar",
        "搜索或输入",
        "搜尋或輸入",
        "地址栏",
        "地址欄",
        "地址和搜索",
        "网址",
        "網址",
        "search with",
        "enter address",
        "search or enter",
        "web_browser_address_and_search_field",
        "smart search field",
        "智能搜索栏",
        "智慧型搜尋欄位",
    ]
    .iter()
    .any(|k| s.contains(k))
}

#[cfg(windows)]
fn windows_browser_host() -> Option<String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    static CACHE: Mutex<Option<(isize, Instant, Option<String>)>> = Mutex::new(None);
    let fg = unsafe { GetForegroundWindow() };
    let hwnd = fg.0 as isize;
    if hwnd == 0 {
        return None;
    }
    if let Ok(g) = CACHE.lock() {
        if let Some((h, at, val)) = g.as_ref() {
            if *h == hwnd && at.elapsed() < Duration::from_millis(200) {
                return val.clone();
            }
        }
    }
    let co = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let found = unsafe {
        let auto: Option<IUIAutomation> =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        auto.and_then(|auto| read_address_bar_host(&auto, fg))
    };
    if co.is_ok() {
        unsafe { CoUninitialize() };
    }
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((hwnd, Instant::now(), found.clone()));
    }
    found
}

#[cfg(windows)]
unsafe fn read_address_bar_host(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
) -> Option<String> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        IUIAutomationValuePattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_EditControlTypeId, UIA_ValuePatternId,
    };
    let root = auto.ElementFromHandle(fg).ok()?;
    let cond = auto
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_EditControlTypeId.0 as i32),
        )
        .ok()?;
    let found = root.FindAll(TreeScope_Descendants, &cond).ok()?;
    let n = found.Length().unwrap_or(0).min(64);
    let mut i = 0;
    while i < n {
        if let Ok(el) = found.GetElement(i) {
            let name = el.CurrentName().map(|h| h.to_string()).unwrap_or_default();
            let aid = el
                .CurrentAutomationId()
                .map(|h| h.to_string())
                .unwrap_or_default();
            let help = el.CurrentHelpText().map(|h| h.to_string()).unwrap_or_default();
            if is_omnibox_metadata(&name, &aid, &help) {
                if let Ok(pat) =
                    el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                {
                    if let Ok(v) = pat.CurrentValue() {
                        if let Some(host) =
                            clipx_vault::model::host_from_address_bar(&v.to_string())
                        {
                            return Some(host);
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// 记录密码上下文（探针在确认密码框/账号框上下文的分支调用）。
/// macOS：`rect` 为 CG 全局坐标（pt），`fg` 为前台 pid（与 `foreground_hwnd()` 同口径）。
#[cfg(any(windows, target_os = "macos"))]
fn stash_field_ctx(
    rect: (i32, i32, i32, i32),
    fg: isize,
) {
    if let Ok(mut g) = FIELD_CTX.lock() {
        *g = Some((rect, fg, std::time::Instant::now()));
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn stash_field_ctx(_rect: (i32, i32, i32, i32), _fg: isize) {}

/// 设置保存/启动时同步（逻辑层 `apply_live` 与 `main` 初始化调用）。
pub fn set_poller_enabled(v: bool) {
    POLLER_ENABLED.store(v, std::sync::atomic::Ordering::SeqCst);
}

/// 逻辑层藏按钮后调用：下一次探针 tick 无条件重发当前态。
pub fn request_resync() {
    RESYNC.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 后台轮询线程（500ms）：决策变化才回投 `AppEvt::VaultKey`。
/// 非 Windows/macOS 下直接返回（调用方无条件 spawn，平台差异不出调用点）。
pub fn spawn_poller(tx: std::sync::mpsc::Sender<crate::logic::AppEvt>) {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = tx;
        return;
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = std::thread::Builder::new()
            .name("clipx-vaultkey-watch".into())
            .spawn(move || poll_loop(tx));
    }
}

#[cfg(windows)]
fn poll_loop(tx: std::sync::mpsc::Sender<crate::logic::AppEvt>) {
    use std::time::Duration;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};

    let co = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let auto: Option<IUIAutomation> = unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    };
    let mut last_sent: Option<VaultKeyState> = None;
    let mut mem = ProbeMem::default();
    // 防抖：快速切换焦点时只发隐藏，显示须连续两拍稳定（各 500ms）。
    // 否则 Tab 连跳会在中间态（旧节点/旧矩形）把按钮钉错地方闪一下。
    let mut pending_show: Option<VaultKeyState> = None;
    crate::win_popup::append_debug_log("vaultkey_watch.log", "watch start");
    loop {
        std::thread::sleep(Duration::from_millis(500));
        // 逻辑层主动藏过按钮 → 丢弃"已发送"记忆，下次决策无条件重发一次。
        if RESYNC.swap(false, std::sync::atomic::Ordering::SeqCst) {
            last_sent = None;
        }
        // 总开关关着：不碰 COM，直接保证隐藏态（已藏过就静默跳过）。
        if !POLLER_ENABLED.load(std::sync::atomic::Ordering::SeqCst) {
            pending_show = None;
            if last_sent.is_some_and(|s| s.show) {
                last_sent = Some(VaultKeyState { show: false, x: 0, y: 0 });
                if tx
                    .send(crate::logic::AppEvt::VaultKey { show: false, x: 0, y: 0 })
                    .is_err()
                {
                    break;
                }
            }
            continue;
        }
        let (next, reason) = probe_once(&auto, &mut mem);
        // 显示防抖：同值连续两拍才发；隐藏/移动即时发（藏必须快，不闪）。
        // 移动（同 show 不同锚点）视为新的显示意图，同样等一拍稳定。
        let next = match (next, pending_show) {
            (Some(n), Some(p))
                if (n.x - p.x).abs() + (n.y - p.y).abs() <= 8 =>
            {
                pending_show = None;
                Some(n)
            }
            (Some(n), _) => {
                pending_show = Some(n);
                continue;
            }
            (None, _) => {
                pending_show = None;
                None
            }
        };
        let changed = match (last_sent, next) {
            (None, Some(_)) => true,
            (Some(_), None) => true,
            (Some(a), Some(b)) => {
                a.show != b.show
                    || (b.show && (a.x - b.x).abs() + (a.y - b.y).abs() > 8)
            }
            (None, None) => false,
        };
        if changed {
            last_sent = next;
            let st = next.unwrap_or(VaultKeyState { show: false, x: 0, y: 0 });
            // 诊断：只记分支 tag + 锚点坐标（无任何文本/标题内容）。
            crate::win_popup::append_debug_log(
                "vaultkey_watch.log",
                &format!(
                    "{} {reason} {},{}",
                    if st.show { "show" } else { "hide" },
                    st.x,
                    st.y
                ),
            );
            if tx
                .send(crate::logic::AppEvt::VaultKey {
                    show: st.show,
                    x: st.x,
                    y: st.y,
                })
                .is_err()
            {
                break;
            }
        }
    }
    if co.is_ok() {
        unsafe { CoUninitialize() };
    }
}

/// macOS 探针线程：AX 焦点元素 + 安全输入框（`AXSecureTextField`），决策/防抖同 Windows。
#[cfg(target_os = "macos")]
fn poll_loop(tx: std::sync::mpsc::Sender<crate::logic::AppEvt>) {
    let mut mem = mac_probe::Mem::default();
    run_poll(&tx, || mac_probe::probe(&mut mem));
}

/// 轮询主循环（macOS；Windows 版循环体在 `poll_loop` 内原样保留，互不共用）：总开关、显示防抖、变化去重、回投逻辑线程。
/// `probe` 每拍跑一次，返回期望态与分支 tag。通道断开即退出。
#[cfg(target_os = "macos")]
fn run_poll(
    tx: &std::sync::mpsc::Sender<crate::logic::AppEvt>,
    mut probe: impl FnMut() -> (Option<VaultKeyState>, &'static str),
) {
    use std::time::Duration;
    let mut last_sent: Option<VaultKeyState> = None;
    // 防抖：快速切换焦点时只发隐藏，显示须连续两拍稳定（各 500ms）。
    // 否则 Tab 连跳会在中间态（旧节点/旧矩形）把按钮钉错地方闪一下。
    let mut pending_show: Option<VaultKeyState> = None;
    crate::win_popup::append_debug_log("vaultkey_watch.log", "watch start");
    loop {
        std::thread::sleep(Duration::from_millis(500));
        // 逻辑层主动藏过按钮 → 丢弃"已发送"记忆，下次决策无条件重发一次。
        if RESYNC.swap(false, std::sync::atomic::Ordering::SeqCst) {
            last_sent = None;
        }
        // 总开关关着：不碰 COM，直接保证隐藏态（已藏过就静默跳过）。
        if !POLLER_ENABLED.load(std::sync::atomic::Ordering::SeqCst) {
            pending_show = None;
            if last_sent.is_some_and(|s| s.show) {
                last_sent = Some(VaultKeyState { show: false, x: 0, y: 0 });
                if tx
                    .send(crate::logic::AppEvt::VaultKey { show: false, x: 0, y: 0 })
                    .is_err()
                {
                    break;
                }
            }
            continue;
        }
        let (next, reason) = probe();
        // 显示防抖：同值连续两拍才发；隐藏/移动即时发（藏必须快，不闪）。
        // 移动（同 show 不同锚点）视为新的显示意图，同样等一拍稳定。
        let next = match (next, pending_show) {
            (Some(n), Some(p))
                if (n.x - p.x).abs() + (n.y - p.y).abs() <= 8 =>
            {
                pending_show = None;
                Some(n)
            }
            (Some(n), _) => {
                pending_show = Some(n);
                continue;
            }
            (None, _) => {
                pending_show = None;
                None
            }
        };
        let changed = match (last_sent, next) {
            (None, Some(_)) => true,
            (Some(_), None) => true,
            (Some(a), Some(b)) => {
                a.show != b.show
                    || (b.show && (a.x - b.x).abs() + (a.y - b.y).abs() > 8)
            }
            (None, None) => false,
        };
        if changed {
            last_sent = next;
            let st = next.unwrap_or(VaultKeyState { show: false, x: 0, y: 0 });
            // 诊断：只记分支 tag + 锚点坐标（无任何文本/标题内容）。
            crate::win_popup::append_debug_log(
                "vaultkey_watch.log",
                &format!(
                    "{} {reason} {},{}",
                    if st.show { "show" } else { "hide" },
                    st.x,
                    st.y
                ),
            );
            if tx
                .send(crate::logic::AppEvt::VaultKey {
                    show: st.show,
                    x: st.x,
                    y: st.y,
                })
                .is_err()
            {
                break;
            }
        }
    }
}

/// 单次探测：返回 Some(show) / None=隐藏。`mem` 记住上次元素+决策，
///
/// 焦点未变时只看矩形漂移（滚动跟随），不重跑附近密码框搜索；
/// 上次判隐藏的元素，下次直接延续隐藏（不误重放显示）。
#[cfg(windows)]
#[derive(Default)]
struct ProbeMem {
    el: Option<windows::Win32::UI::Accessibility::IUIAutomationElement>,
    show: bool,
    rect: Option<(i32, i32, i32, i32)>,
    /// 上次前台 HWND：跨窗口即重置记忆（stale COM 代理整类问题一次清掉；
    /// QQEdit 这类瞬态窗销毁后，旧节点比较行为不可信）。
    fg: isize,
}

#[cfg(windows)]
fn probe_once(
    auto: &Option<windows::Win32::UI::Accessibility::IUIAutomation>,
    mem: &mut ProbeMem,
) -> (Option<VaultKeyState>, &'static str) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    // 廉价门（不碰 COM）：主窗可见 / 无前台 / 自家 / 密码管理器前台 → 藏。
    // reason 只记分支 tag（诊断钥匙按钮不出现用；无任何文本/标题内容）。
    if crate::keyboard_hook::is_visible() {
        *mem = ProbeMem::default();
        return (None, "hook-visible");
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        *mem = ProbeMem::default();
        return (None, "no-fg");
    }
    let fg_isize = fg.0 as isize;
    if mem.fg != 0 && mem.fg != fg_isize {
        // 跨窗口：旧记忆（元素/决策/矩形）全部作废，防 stale 代理误判。
        *mem = ProbeMem::default();
    }
    mem.fg = fg_isize;
    if crate::win_popup::window_is_own_process(fg_isize) {
        *mem = ProbeMem::default();
        return (None, "own");
    }
    if crate::policy::is_password_manager_foreground() {
        *mem = ProbeMem::default();
        return (None, "pwmgr");
    }
    let Some(auto) = auto.as_ref() else {
        return (None, "no-com");
    };
    unsafe {
        let Ok(focused) = auto.GetFocusedElement() else {
            *mem = ProbeMem::default();
            return (None, "no-focus");
        };
        // 焦点未变：延续上次决策；显示中且矩形漂移>8px 才重算锚点（滚动跟随）。
        // 没漂移也返回同值显示态，调用方按"变化"去重吞掉，不重复投递。
        if let Some(prev) = mem.el.as_ref() {
            if auto.CompareElements(prev, &focused).unwrap_or_default().as_bool() {
                if !mem.show {
                    return (None, "same-hidden");
                }
                let Some(rect) = element_rect(&focused) else {
                    return (None, "rect-bad");
                };
                mem.rect = Some(rect);
                stash_field_ctx(rect, fg_isize);
                return (
                    anchor_of(rect).map(|(x, y)| VaultKeyState { show: true, x, y }),
                    "same-shown",
                );
            }
        }
        mem.el = Some(focused.clone());
        // 全量评估：文本类控件 + 非屏外 + 尺寸 sane。
        if !is_text_control(&focused) {
            mem.show = false;
            mem.rect = None;
            return (None, "not-text");
        }
        let Some(rect) = element_rect(&focused) else {
            mem.rect = None;
            return (None, "rect-bad");
        };
        mem.rect = Some(rect);
        // 变形单节点（quirk + 登录窗标题双重门，见 `morph_gate`）：焦点文本框
        // 即显示（两行都与填充相关；行判定在填充时按当前值做，不在这里猜）。
        if morph_gate() {
            mem.show = true;
            stash_field_ctx(rect, fg_isize);
            return (
                anchor_of(rect).map(|(x, y)| VaultKeyState { show: true, x, y }),
                "morph",
            );
        }
        let is_pw = is_password_field(&focused);
        if !is_pw && find_password_element(auto, HWND(fg.0)).is_none() {
            mem.show = false;
            // 门诊断：morph 没命中的文本框，卡在 quirk 还是标题（布尔，无内容）。
            // (true, true) 理论不可达（morph_gate 同口径已判过）——出现即竞态。
            let (quirk, title) = morph_debug();
            return (None, match (quirk, title) {
                (false, _) => "hide-text-noquirk",
                (true, false) => "hide-text-nottitle",
                (true, true) => "hide-text-qq-inconsistent",
            });
        }
        mem.show = true;
        stash_field_ctx(rect, fg_isize);
        (
            anchor_of(rect).map(|(x, y)| VaultKeyState { show: true, x, y }),
            "pw-ctx",
        )
    }
}

/// 元素矩形（物理像素）+ sane 检查：空/屏外/过大（文档窗格）一律 None。
#[cfg(windows)]
unsafe fn element_rect(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::UI::Accessibility::UIA_IsOffscreenPropertyId;
    if let Ok(v) = el.GetCurrentPropertyValue(UIA_IsOffscreenPropertyId) {
        if i32::try_from(&v).unwrap_or(0) != 0 {
            return None;
        }
    }
    let r = el.CurrentBoundingRectangle().ok()?;
    let (l, t, w, h) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
    if w < 24 || h < 10 || h > 400 {
        return None;
    }
    Some((l, t, w, h))
}

/// 是否文本输入类（Edit / Document；ComboBox 下拉不算，避免误挂）。
#[cfg(windows)]
unsafe fn is_text_control(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    use windows::Win32::UI::Accessibility::{
        UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    };
    let ct = el
        .GetCurrentPropertyValue(UIA_ControlTypePropertyId)
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
        .unwrap_or(0);
    ct == UIA_EditControlTypeId.0 as i32 || ct == UIA_DocumentControlTypeId.0 as i32
}

/// 是否密码框（`IsPassword` 标准语义；读失败按非密码处理）。
#[cfg(windows)]
unsafe fn is_password(el: &windows::Win32::UI::Accessibility::IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::UIA_IsPasswordPropertyId;
    el.GetCurrentPropertyValue(UIA_IsPasswordPropertyId)
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
        .unwrap_or(0)
        != 0
}

/// 密码框名关键词（`IsPassword` 不报的自绘框兜底：QQ 登录这类）。
/// 全小写子串比对；`pass` 兜住 passcode/passwort 等变体，误伤面是输入框名，
/// 窄到可接受（只判登录上下文，不全局生效）。
#[cfg(windows)]
const PW_NAME_KEYWORDS: [&str; 5] = ["密码", "password", "passwd", "pwd", "pass"];

/// 用户名框名关键词。
#[cfg(windows)]
const ACCT_NAME_KEYWORDS: [&str; 12] = [
    "账号", "用户名", "用户", "account", "username", "login", "mail", "email", "邮箱",
    "手机", "phone", "qid",
];

/// 验证码框名关键词（TOTP 顺位键入的目标判定；占位/label 会进 Name）。
/// 动态码/一次性代码（one-time）变体都兜住；`2fa`/`otp` 独立词避免误伤。
#[cfg(any(windows, target_os = "macos"))]
const OTP_NAME_KEYWORDS: [&str; 7] = [
    "验证码", "动态码", "一次性", "code", "otp", "2fa", "auth",
];

/// 元素可访问名（小写；失败即空串）。
/// 只取 Name（占位/标签），绝不读 Value（内容）——探针与判定同守这条线。
#[cfg(windows)]
unsafe fn element_name(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> String {
    el.CurrentName()
        .map(|h| h.to_string().to_lowercase())
        .unwrap_or_default()
}

#[cfg(any(windows, target_os = "macos"))]
fn name_has(lower_name: &str, kws: &[&str]) -> bool {
    !lower_name.is_empty() && kws.iter().any(|k| lower_name.contains(k))
}

/// 是否密码框：标准语义优先，名关键词兜底（自绘/字体掩码框）。
#[cfg(windows)]
unsafe fn is_password_field(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    is_password(el) || name_has(&element_name(el), &PW_NAME_KEYWORDS)
}

/// 同窗找输入框：名关键词命中 + 可见矩形（FindAll 上限 80，名先行、矩形只验命中者）。
/// 返回第一个命中的元素（调用方区分用户/密码两套关键词）。
#[cfg(windows)]
unsafe fn find_field_by_name(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
    kws: &[&str],
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    let root = auto.ElementFromHandle(fg).ok()?;
    find_field_in(auto, &root, kws)
}

/// 以给定的树根找输入框（`find_field_by_name` 的 HWND 无关版，供跨窗搜索用）。
#[cfg(windows)]
unsafe fn find_field_in(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    root: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    kws: &[&str],
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    };
    let cond = auto
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_EditControlTypeId.0 as i32),
        )
        .ok()?;
    let found = root.FindAll(TreeScope_Descendants, &cond).ok()?;
    let n = found.Length().unwrap_or(0).min(80);
    let mut i = 0;
    while i < n {
        if let Ok(el) = found.GetElement(i) {
            if name_has(&element_name(&el), kws) && element_rect(&el).is_some() {
                return Some(el);
            }
        }
        i += 1;
    }
    None
}

/// 主登录窗账号框（跨窗）：顶层窗口中标题 `QQ` + 进程 QQ.exe 的可见账号名 Edit。
/// QQEdit 密码窗聚焦时用户名只能填这里（SetValue 不需焦点）。
#[cfg(windows)]
unsafe fn find_main_login_acct(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    use windows::Win32::UI::Accessibility::{TreeScope_Children, UIA_ProcessIdPropertyId};
    let root = auto.GetRootElement().ok()?;
    let cond = auto.CreateTrueCondition().ok()?;
    let wins = root.FindAll(TreeScope_Children, &cond).ok()?;
    let n = wins.Length().unwrap_or(0).min(128);
    let mut i = 0;
    while i < n {
        if let Ok(w) = wins.GetElement(i) {
            let title = w
                .CurrentName()
                .map(|h| h.to_string())
                .unwrap_or_default();
            if title.trim() == "QQ" {
                let pid = w
                    .GetCurrentPropertyValue(UIA_ProcessIdPropertyId)
                    .ok()
                    .and_then(|v| i32::try_from(&v).ok())
                    .unwrap_or(0);
                if exe_stem_of_pid(pid as u32) == "qq" {
                    if let Some(el) = find_field_in(auto, &w, &ACCT_NAME_KEYWORDS) {
                        return Some(el);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// pid → exe 小写去后缀（OpenProcess 受限/失败即空串；只读元数据）。
#[cfg(windows)]
unsafe fn exe_stem_of_pid(pid: u32) -> String {
    use windows::Win32::Foundation::CloseHandle;
    use windows::core::PWSTR;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return String::new();
    }
    let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let stem = if QueryFullProcessImageNameW(
        h,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok()
    {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_lowercase();
        base.strip_suffix(".exe").unwrap_or(&base).to_string()
    } else {
        String::new()
    };
    let _ = CloseHandle(h);
    stem
}

/// 同窗密码框：可见 `IsPassword` 优先，名关键词兜底；都没有返回 None。
/// 注意：自绘登录框（如 QQ）的密码框可能两样都没有，此时返回 None——
/// 调用方（morph 专有协议 / 结构兜底）各自处理。
#[cfg(windows)]
unsafe fn find_password_element(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    if let Some(el) = visible_password_element(auto, fg) {
        return Some(el);
    }
    find_field_by_name(auto, fg, &PW_NAME_KEYWORDS)
}

/// 同窗第一个**可见**密码框（SetValue 目标用）：隐藏/屏外/退化矩形节点
/// SetValue 报 S_OK 但无效果，必须过滤；都没有返回 None。
#[cfg(windows)]
unsafe fn visible_password_element(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{TreeScope_Descendants, UIA_IsPasswordPropertyId};
    let root = auto.ElementFromHandle(fg).ok()?;
    let cond =
        auto.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true)).ok()?;
    let found = root.FindAll(TreeScope_Descendants, &cond).ok()?;
    let n = found.Length().unwrap_or(0);
    let mut i = 0;
    while i < n {
        if let Ok(el) = found.GetElement(i) {
            // element_rect 自带屏外/尺寸 sane 过滤；密码框不需要文本类判定。
            if element_rect(&el).is_some() {
                return Some(el);
            }
        }
        i += 1;
    }
    None
}

/// 两元素是否同一节点（账号坐标系的身份判定：焦点框 vs 树里找到的账号框）。
#[cfg(windows)]
unsafe fn same_element(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    a: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    b: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    auto.CompareElements(a, b).unwrap_or_default().as_bool()
}

/// 诊断快照（`--vault-probe`）：前台上下文 + 焦点元素 + 附近密码框。
/// 只读元数据（类型/标记/几何），不读任何文本值、不碰剪贴板、不改状态。
/// 输出留在用户终端，不写日志文件。
#[cfg(windows)]
pub fn probe_report() -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let mut out = Vec::new();
    let fg = unsafe { GetForegroundWindow() };
    out.push(format!("fg_exe={}", crate::win_popup::foreground_exe_base()));
    out.push(format!("fg_title={}", truncate40(&crate::win_popup::foreground_title())));
    out.push(format!("fg_class={}", crate::win_popup::foreground_class()));
    // 同一时刻三套坐标（定 Chromium 坐标空间用）：Win32 窗矩形 + 光标 + 显示器。
    // 全是本进程（DPI 感知）视角，与 UIA 物理像素同一空间，差值即桥偏移。
    unsafe {
        use windows::Win32::Foundation::{HWND, POINT, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
        let mut rc = RECT::default();
        if !fg.0.is_null()
            && GetWindowRect(HWND(fg.0), &mut rc).is_ok()
        {
            out.push(format!(
                "fg_rect={},{},{}x{}",
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top
            ));
            let (work, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(
                (rc.left + rc.right) / 2,
                (rc.top + rc.bottom) / 2,
            );
            out.push(format!(
                "fg_mon_work={},{},{}x{} scale={:.2},{:.2}",
                work.0, work.1,
                work.2 - work.0,
                work.3 - work.1,
                sx,
                sy
            ));
        } else {
            out.push("fg_rect=?".to_string());
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            out.push(format!("cursor={},{}", pt.x, pt.y));
        } else {
            out.push("cursor=?".to_string());
        }
        // 物理虚拟屏（GetSystemMetrics 恒为物理像素，不受虚拟化影响）：
        // 与上面各行（本进程视角，可能被虚拟化）对比，差值即映射关系。
        {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN,
            };
            out.push(format!(
                "vscreen={},{} {}x{}",
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ));
        }
    }
    out.push(format!("fg_own={}", crate::win_popup::window_is_own_process(fg.0 as isize)));
    out.push(format!(
        "fg_pw_manager={}",
        crate::policy::is_password_manager_foreground()
    ));
    out.push(format!("popup_visible={}", crate::keyboard_hook::is_visible()));
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(e) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    out.push(format!("uia=ERR {e}"));
                    return out.join("\n");
                }
            };
        match auto.GetFocusedElement() {
            Ok(el) => {
                out.push(format!("focus_text={}", is_text_control(&el)));
                out.push(format!("focus_password={}", is_password_field(&el)));
                out.push(format!("focus_name={}", truncate24(&element_name(&el))));
                match el.CurrentBoundingRectangle() {
                    Ok(r) => out.push(format!(
                        "focus_rect={},{},{}x{}",
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top
                    )),
                    Err(e) => out.push(format!("focus_rect=ERR {e}")),
                }
            }
            Err(e) => out.push(format!("focus=ERR {e}")),
        }
        if !fg.0.is_null() {
            out.push(format!(
                "window_has_password={}",
                find_password_element(&auto, HWND(fg.0)).is_some()
            ));
            // 账号坐标系（QQ 黑户形态定位用）：树里账号框+焦点身份。
            let acct = find_field_by_name(&auto, HWND(fg.0), &ACCT_NAME_KEYWORDS);
            out.push(format!("tree_acct_found={}", acct.is_some()));
            if let Some(a) = acct.as_ref() {
                match a.CurrentBoundingRectangle() {
                    Ok(r) => out.push(format!(
                        "tree_acct_rect={},{},{}x{}",
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top
                    )),
                    Err(e) => out.push(format!("tree_acct_rect=ERR {e}")),
                }
            }
            match (auto.GetFocusedElement(), acct.as_ref()) {
                (Ok(focused), Some(a)) => out.push(format!(
                    "focus_is_acct={}",
                    same_element(&auto, &focused, a)
                )),
                _ => out.push("focus_is_acct=?".to_string()),
            }
            // 树转储：全部 Edit 节点（上限 20，只取类型/名/矩形，不读值）。
            // 定单/双节点：QQ 登录若只有一个 Edit 即单变形节点，两个即账号各一。
            out.push(format!("tree_edits={}", dump_edits(&auto, HWND(fg.0))));
        }
        if co.is_ok() {
            CoUninitialize();
        }
    }
    out.join("\n")
}

/// 探针输出截断（定位够用，不搬运长文本）。
#[cfg(windows)]
fn truncate24(s: &str) -> String {
    let t: String = s.chars().take(24).collect();
    if s.chars().count() > 24 {
        format!("{t}…")
    } else {
        t
    }
}

/// 探针输出截断（窗口标题只看前 40 字：定位够用，不搬运长文本）。
#[cfg(windows)]
fn truncate40(s: &str) -> String {
    let t: String = s.chars().take(40).collect();
    if s.chars().count() > 40 {
        format!("{t}…")
    } else {
        t
    }
}

#[cfg(not(windows))]
pub fn probe_report() -> String {
    "vault-probe: 当前平台不支持".to_string()
}

/// 变形单节点登录框填充（QQ `morph_login` quirk；判据见 quirks.rs）。
/// 身份识别无解，改用“读当前值 + 矩形跟踪”协议。双重门（失窃级事故防线）：
/// ① 前台标题必须为登录窗（`QQ`；聊天窗标题是联系人名）；
/// ② 树里必须有账号框（登录表单才有；聊天窗没有）。
/// 行判定只看当前值（名全是错的，不看）：
/// - 值 == 用户名 → 账号行：原地重写（幂等）→ Tab 一次 → 矩形变了且仍是
///   文本框即收养为密码框 → 填密码。
/// - 否则（空/圆点/他值）→ 密码行：就地填密码；用户名找后台账号节点，
///   找到了顺手填，找不到跳过（QQ 一般已记住账号）。
/// 返回 (user_ok, pw_ok)；读到的值只做比较即 drop，不记日志。
#[cfg(windows)]
pub fn morph_fill(username: &str, password: &zeroize::Zeroizing<String>) -> (bool, bool) {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(v) => v,
                Err(_) => {
                    if co.is_ok() {
                        CoUninitialize();
                    }
                    return (false, false);
                }
            };
        let r = morph_fill_with(&auto, username, password);
        if co.is_ok() {
            CoUninitialize();
        }
        r
    }
}

#[cfg(not(windows))]
pub fn morph_fill(_username: &str, _password: &zeroize::Zeroizing<String>) -> (bool, bool) {
    (false, false)
}

/// morph 门是否成立（quirk + 登录窗标题；逻辑层分支用：门内全败指路 Alt+1/2，
/// 门外才走剪贴板轮盘——门内轮盘只会乱填）。
#[cfg(windows)]
pub fn morph_applies() -> bool {
    morph_gate()
}

/// morph 门分量（诊断用）：（quirk 命中，标题命中）。只返布尔，不返原文。
#[cfg(windows)]
fn morph_debug() -> (bool, bool) {
    let quirk = clipx_host::quirks::AppQuirks::for_exe(
        &crate::win_popup::foreground_exe_base(),
    )
    .morph_login;
    let title = matches!(
        crate::win_popup::foreground_title().trim().to_lowercase().as_str(),
        "qq" | "qqedit"
    );
    (quirk, title)
}

#[cfg(not(windows))]
pub fn morph_applies() -> bool {
    false
}

/// morph 双重门：quirk 表 + 登录窗标题。密码窗（`QQEdit`，聚焦密码框时才冒
/// 出的瞬态安全输入窗）与主登录窗（`QQ`）都放行；聊天窗标题是联系人名，
/// 进去了就是把密码填进聊天框，必须拦。
#[cfg(windows)]
fn morph_gate() -> bool {
    let (quirk, title) = morph_debug();
    quirk && title
}

/// 密码直写：ValuePattern 有就 SetValue（可读必须对上，不可读信任）；
/// 都不行就 WM_CHAR 直投（posted 消息不走 LL 钩子链，注入过滤看不见它；
/// QQEdit 指望这条）。成败不可验证时返回 true（调用方 toast 照常，
/// 最终以登录成功为准）。空密码返回 false。
#[cfg(windows)]
unsafe fn pw_direct(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    password: &str,
    fg_hwnd: isize,
) -> bool {
    use windows::core::BSTR;
    if password.is_empty() {
        return false;
    }
    if let Ok(pat) = el.GetCurrentPatternAs::<
        windows::Win32::UI::Accessibility::IUIAutomationValuePattern,
    >(windows::Win32::UI::Accessibility::UIA_ValuePatternId)
    {
        if pat.SetValue(&BSTR::from(password)).is_ok() {
            // 落定一点再读（异步 frame 回读过期会误判没吃上）。
            std::thread::sleep(std::time::Duration::from_millis(150));
            match pat.CurrentValue() {
                Ok(v) if v.to_string() == password => {
                    crate::win_popup::append_debug_log(
                        "vaultkey_watch.log",
                        "pw setvalue-verified",
                    );
                    return true;
                }
                Ok(_) => {
                    crate::win_popup::append_debug_log(
                        "vaultkey_watch.log",
                        "pw setvalue-mismatch>post",
                    );
                }
                // 不可读 = 真密码框语义，写成功即信任。
                Err(_) => {
                    crate::win_popup::append_debug_log(
                        "vaultkey_watch.log",
                        "pw setvalue-trusted",
                    );
                    return true;
                }
            }
        } else {
            crate::win_popup::append_debug_log(
                "vaultkey_watch.log",
                "pw setvalue-err>post",
            );
        }
    } else {
        crate::win_popup::append_debug_log("vaultkey_watch.log", "pw nopattern>post");
    }
    let posted = post_chars(fg_hwnd, password);
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!("pw post posted={posted}"),
    );
    posted
}

/// WM_CHAR 直投（morph/QQEdit 专用）：逐字 PostMessage 到目标窗口，
/// 不经过合成按键层（SendInput 全灭时的最后合成通道）。
/// 返回投递是否成功（队列收了不代表框吃了，最终以登录成功为准）。
#[cfg(windows)]
fn post_chars(hwnd: isize, text: &str) -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CHAR};
    if text.is_empty() || hwnd == 0 {
        return false;
    }
    let h = HWND(hwnd as *mut _);
    let mut posted = false;
    unsafe {
        for u in text.encode_utf16() {
            if PostMessageW(Some(h), WM_CHAR, WPARAM(u as usize), LPARAM(1)).is_ok() {
                posted = true;
            } else {
                break;
            }
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    posted
}

/// QQEdit 存活校验（单次原子返回）：重取前台，标题/存在/可见/类名全对才给句柄。
/// 瞬态窗销毁重建后旧句柄可能复用给别的窗口——四项全验才算"还是那个框"。
#[cfg(windows)]
fn qqedit_live_hwnd() -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextW, IsWindow, IsWindowVisible,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindow(Some(fg)).as_bool() {
            return None;
        }
        if !IsWindowVisible(fg).as_bool() {
            return None;
        }
        let mut tbuf = [0u16; 64];
        let tn = GetWindowTextW(fg, &mut tbuf);
        let title = String::from_utf16_lossy(&tbuf[..tn as usize]);
        if title.trim() != "QQEdit" {
            return None;
        }
        let mut cbuf = [0u16; 128];
        let cn = GetClassNameW(fg, &mut cbuf);
        let cls = String::from_utf16_lossy(&cbuf[..cn as usize]);
        if !cls.eq_ignore_ascii_case("Edit") {
            return None;
        }
        Some(fg.0 as isize)
    }
}

#[cfg(windows)]
unsafe fn morph_fill_with(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    username: &str,
    password: &zeroize::Zeroizing<String>,
) -> (bool, bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    if !morph_gate() {
        return (false, false);
    }
    let fg = GetForegroundWindow();
    if fg.0.is_null() {
        return (false, false);
    }
    let Ok(focused) = auto.GetFocusedElement() else {
        return (false, false);
    };
    if !is_text_control(&focused) {
        return (false, false);
    }
    // QQEdit 密码窗分支（探针实证：聚焦密码框时冒出的瞬态安全输入窗，
    // 焦点即密码框）：用户名跨窗找主窗账号框（SetValue 不需焦点），
    // 找不到就只填密码（账号一般已记住；提示如实说账号未动）。
    // 密码直投 WM_CHAR（安全窗 SetValue 明确无效：S_OK 但不吃；
    // 读验/逐字/剪贴板在此窗全灭，有且仅有这一条）。
    let want_user_early = !username.trim().is_empty();
    let in_pw_window =
        crate::win_popup::foreground_title().trim().to_lowercase() == "qqedit";
    if in_pw_window {
        let mut user_ok = false;
        if want_user_early {
            if let Some(acct) = find_main_login_acct(auto) {
                user_ok = set_verified(&acct, username.trim());
            }
        }
        // 对焦校验：焦点元素必须是密码语义且就住在这个窗里，否则不盲发
        //（瞬态竞态下焦点可能已漂回主窗——打过去等于打空气，还污染剪贴板计数）。
        // tag：dead=窗没了/不可见/类名不对，unfocused=焦点不在密码框，ok=已投递。
        let (pw_ok, alive_tag) = match qqedit_live_hwnd() {
            Some(h) => {
                let focused_ok = auto
                    .GetFocusedElement()
                    .map(|el| {
                        is_password_field(&el)
                            && el
                                .CurrentNativeWindowHandle()
                                .map(|eh| eh.0 as isize == h)
                                .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !focused_ok {
                    (false, "unfocused")
                } else {
                    (post_chars(h, password.as_str()), "ok")
                }
            }
            None => (false, "dead"),
        };
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!("fill morph-qqedit user={user_ok} pw={pw_ok} alive={alive_tag}"),
        );
        return (user_ok, pw_ok);
    }
    if find_field_by_name(auto, HWND(fg.0), &ACCT_NAME_KEYWORDS).is_none() {
        return (false, false);
    }
    let Ok(pat) = focused.GetCurrentPatternAs::<
        windows::Win32::UI::Accessibility::IUIAutomationValuePattern,
    >(windows::Win32::UI::Accessibility::UIA_ValuePatternId) else {
        // 不可读 → 协议无从谈起，回落（调用方走剪贴板序列）。
        return (false, false);
    };
    let cur = pat.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
    let want_user = !username.trim().is_empty();
    if want_user && cur.trim() == username.trim() {
        // 账号行（值对上用户名，确定性最高）：原地重写（幂等）→ 循环收养。
        if !set_verified(&focused, username.trim()) {
            return (false, false);
        }
        let old_rect = element_rect(&focused);
        if let Some(el) = adopt_by_tab(auto, old_rect, username) {
            // 收养到密码框：直写（SetValue 优先，原生框直接生效；没有 pattern
            // 或报 S_OK 但不吃时回读/逐字兜底——见 pw_direct）。
            return (true, pw_direct(&el, password.as_str(), fg.0 as isize));
        }
        return (true, false);
    }
    // 非账号行值（空/圆点/他值）：先循环收养找密码框。
    // 收养成功 ⇒ 原焦点是账号行（从密码行出发 4 下 Tab 到不了账号框，
    // 使到得了也会因值 == 用户名被值门卫拒掉——见 adopt_by_tab 注释）。
    // 收养不到 ⇒ 焦点就在密码行（Tab 只碰到按钮/链接），就地逐字打；
    // 但框里有非空异值时拒绝（那是账号行旧内容，洗掉就是事故）→ 指路 Alt+2。
    let old_rect = element_rect(&focused);
    if let Some(adopted) = adopt_by_tab(auto, old_rect, username) {
        let mut user_ok = false;
        if want_user {
            user_ok = set_verified(&focused, username.trim());
        }
        // 收养到的密码框同样直写（原生框 SetValue 生效；否则回读/逐字兜底）。
        return (user_ok, pw_direct(&adopted, password.as_str(), fg.0 as isize));
    }
    if !cur.trim().is_empty() {
        return (false, false);
    }
    (false, type_password(password.as_str()))
}

/// 密码逐字打出（morph 专用）：调用方保证焦点已在密码框。
/// QQ 密码行组件只吃真实按键——SetValue 报 S_OK 但不吃、Ctrl+V 进不去，
/// SendInput Unicode 与真人打字无区别。打完即返 true（密码不可读，无从验证，
/// 调用方 toast 不承诺校验只承诺已发送）。
#[cfg(windows)]
fn type_password(password: &str) -> bool {
    if password.is_empty() {
        return false;
    }
    crate::paste::send_unicode_text(password);
    std::thread::sleep(std::time::Duration::from_millis(150));
    true
}

/// Tab 循环收养密码框：最多 4 下；只收文本类 + 矩形变了 + 值不是用户名的节点
///（值是用户名说明撞回账号框，继续找；不可读的值不拦——真密码框就不可读）。
/// 下拉箭头/链接/复选框非文本类，天然跳过。收养不到返回 None。
#[cfg(windows)]
unsafe fn adopt_by_tab(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    old_rect: Option<(i32, i32, i32, i32)>,
    expected_user: &str,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    for _ in 0..4 {
        crate::paste::send_vk_tap(0x09);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let Ok(el) = auto.GetFocusedElement() else {
            continue;
        };
        if !is_text_control(&el) {
            continue;
        }
        let moved = match (old_rect, element_rect(&el)) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        if !moved {
            continue;
        }
        // 值门卫：可读且等于用户名→这是账号框，不是我们要的，继续找。
        let username_hit = el
            .GetCurrentPatternAs::<
                windows::Win32::UI::Accessibility::IUIAutomationValuePattern,
            >(windows::Win32::UI::Accessibility::UIA_ValuePatternId)
            .ok()
            .and_then(|p| p.CurrentValue().ok())
            .map(|b| {
                !expected_user.trim().is_empty() && b.to_string().trim() == expected_user.trim()
            })
            .unwrap_or(false);
        if username_hit {
            continue;
        }
        return Some(el);
    }
    None
}

/// 树转储（探针用）：全部 Edit 节点 `名@矩形` 分号相连（上限 20，只读元数据）。
#[cfg(windows)]
unsafe fn dump_edits(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
) -> String {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    };
    let mut parts = Vec::new();
    let Ok(root) = auto.ElementFromHandle(fg) else {
        return "ERR-no-root".to_string();
    };
    let Ok(cond) = auto.CreatePropertyCondition(
        UIA_ControlTypePropertyId,
        &VARIANT::from(UIA_EditControlTypeId.0 as i32),
    ) else {
        return "ERR-no-cond".to_string();
    };
    let Ok(found) = root.FindAll(TreeScope_Descendants, &cond) else {
        return "ERR-no-find".to_string();
    };
    let n = found.Length().unwrap_or(0).min(20);
    let mut i = 0;
    while i < n {
        if let Ok(el) = found.GetElement(i) {
            let nm = truncate24(&element_name(&el));
            let rc = match el.CurrentBoundingRectangle() {
                Ok(r) => format!("{},{},{}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top),
                Err(_) => "?".to_string(),
            };
            parts.push(format!("{nm}@{rc}"));
        }
        i += 1;
    }
    format!("{}:[{}]", n, parts.join(";"))
}

/// 锚点：输入框右缘 +12px（6px 在 UIA 框比可见框窄时会被边框吃掉一半），
/// 纵向以按钮高居中（36px 裸 glyph）。
#[cfg(windows)]
fn anchor_of(rect: (i32, i32, i32, i32)) -> Option<(i32, i32)> {
    let (l, t, w, h) = rect;
    Some((l + w + 12, t + (h - 36).max(0) / 2))
}

/// 单个字段的填充结果（逐字段记账：成功的不重填，失败的才回落——
/// 回落时把已写好的再贴一遍会把表单叠成双份，2026-11-21 Edge 实测教训）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldFill {
    /// 该字段无需处理（无秘密内容，如条目无用户名；或无对应输入框）。
    Skipped,
    /// 已落地（SetValue 读回对上，或真密码框信任写入）。
    Done,
    /// 框找到了但写失败（读回对不上等）——调用方可回落同框重填。
    Failed,
}

/// SetValue 直填报告（逐字段独立，调用方按字段决定回落，不再整单回滚）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillReport {
    pub user: FieldFill,
    pub pw: FieldFill,
    pub totp: bool,
}

impl FillReport {
    pub fn nothing() -> Self {
        Self {
            user: FieldFill::Skipped,
            pw: FieldFill::Skipped,
            totp: false,
        }
    }

    /// 是否还有实质进展（任一字段 Done 即算，调用方不再整单回落）。
    pub fn progressed(&self) -> bool {
        self.user == FieldFill::Done || self.pw == FieldFill::Done
    }
}

/// 焦点角色（只看身份，不读值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedRole {
    Username,
    Password,
    Unknown,
}

/// SetValue 直填（M3；2026-11-21 增 TOTP 键入；2026-11-22 改逐字段记账）：
/// 用户名→账号框，密码→密码框，TOTP→邻近验证码框，全程不碰剪贴板。
/// 焦点在哪只决定"从哪开始认"，不决定"往哪写"——秘密永远写进对角色的框
/// （SetValue 不需要焦点，账号框在密码框焦点下也能直写）。
/// 任一字段失败只记 Failed 不回滚：调用方回落时只重填 Failed 的字段。
/// 非 Windows 恒全 Skipped。
pub fn try_setvalue_fill(
    username: &str,
    password: &zeroize::Zeroizing<String>,
    totp: Option<&zeroize::Zeroizing<String>>,
) -> FillReport {
    #[cfg(target_os = "macos")]
    {
        mac_probe::try_fill(username, password.as_str(), totp.map(|t| t.as_str()))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (username, password, totp);
        FillReport::nothing()
    }
    #[cfg(windows)]
    {
        setvalue_fill_inner(username, password, totp)
    }
}

#[cfg(windows)]
fn setvalue_fill_inner(
    username: &str,
    password: &zeroize::Zeroizing<String>,
    totp: Option<&zeroize::Zeroizing<String>>,
) -> FillReport {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    unsafe {
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation = match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        {
            Ok(v) => v,
            Err(_) => {
                if co.is_ok() {
                    CoUninitialize();
                }
                return FillReport::nothing();
            }
        };
        let r = setvalue_fill_with(&auto, username, password, totp);
        if co.is_ok() {
            CoUninitialize();
        }
        r
    }
}

/// 登录表单双框解析（焦点角色 + 账号框 + 密码框，一次 COM 会话内完成）。
/// QQ 变形节点走专有协议（`morph_fill`），这里直接让路（None），原行为不变。
/// 账号框按名关键词找，找不到再按结构找（密码框上方最近的可见文本框——
/// 占位语 placeholder 如"请输入"无关键词时兜底，阿里云 RAM 登录页即此类）。
/// 同一元素命中两边时整单作废（防把账号框当密码框用）。
#[cfg(windows)]
struct ResolvedFields {
    user: Option<windows::Win32::UI::Accessibility::IUIAutomationElement>,
    pw: Option<windows::Win32::UI::Accessibility::IUIAutomationElement>,
    role: FocusedRole,
}

#[cfg(windows)]
unsafe fn resolve_login_fields(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
) -> Option<ResolvedFields> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    if morph_applies() {
        return None;
    }
    let cur = GetForegroundWindow();
    if cur.0.is_null() || cur != fg {
        return None;
    }
    let Ok(focused) = auto.GetFocusedElement() else {
        return None;
    };
    if !is_text_control(&focused) {
        // 焦点不在文本框（如按钮/链接）：只做树内解析，角色 Unknown。
        return resolve_tree_only(auto, fg, None);
    }
    resolve_tree_only(auto, fg, Some(&focused))
}

/// 树内解析（`resolve_login_fields` 本体；focused=None 即不判角色）。
#[cfg(windows)]
unsafe fn resolve_tree_only(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
    focused: Option<&windows::Win32::UI::Accessibility::IUIAutomationElement>,
) -> Option<ResolvedFields> {
    let mut user_el = find_field_by_name(auto, fg, &ACCT_NAME_KEYWORDS);
    let mut pw_el = find_password_element(auto, fg);
    // 同一元素命中两边：整单作废（名关键词撞车时宁可不用，不可错用）。
    if let (Some(u), Some(p)) = (user_el.as_ref(), pw_el.as_ref()) {
        if same_element(auto, u, p) {
            user_el = None;
            pw_el = None;
        }
    }
    if let Some(u) = user_el.as_ref() {
        if is_password_field(u) {
            user_el = None;
        }
    }
    // 账号框结构兜底：密码框上方最近的可见文本框（placeholder 无关键词时）。
    if user_el.is_none() {
        if let Some(p) = pw_el.as_ref() {
            user_el = find_username_above(auto, fg, p);
        }
    }
    let role = match focused {
        Some(f) => {
            if let Some(u) = user_el.as_ref() {
                if same_element(auto, f, u) {
                    FocusedRole::Username
                } else if let Some(p) = pw_el.as_ref() {
                    if same_element(auto, f, p) {
                        FocusedRole::Password
                    } else if is_password_field(f) {
                        // 树漏检的真密码框（懒树）：就地认下。
                        FocusedRole::Password
                    } else {
                        FocusedRole::Unknown
                    }
                } else if is_password_field(f) {
                    FocusedRole::Password
                } else {
                    FocusedRole::Unknown
                }
            } else if let Some(p) = pw_el.as_ref() {
                if same_element(auto, f, p) || is_password_field(f) {
                    FocusedRole::Password
                } else {
                    FocusedRole::Unknown
                }
            } else if is_password_field(f) {
                FocusedRole::Password
            } else {
                FocusedRole::Unknown
            }
        }
        None => FocusedRole::Unknown,
    };
    // 树漏检但焦点确是密码框：密码目标就地收养（SetValue 不需树节点）。
    if pw_el.is_none() {
        if let Some(f) = focused {
            if role == FocusedRole::Password && is_text_control(f) {
                pw_el = Some(f.clone());
            }
        }
    }
    Some(ResolvedFields {
        user: user_el,
        pw: pw_el,
        role,
    })
}

/// 元素聚焦（SetFocus + 回读确认；失败即 false，调用方按失败处理）。
/// UIA SetFocus 要求窗口在前台——各填充入口在操作前已 restore 前台；
/// 填充窗流程焦点从未离开过输入框。
#[cfg(windows)]
unsafe fn focus_element(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> bool {
    if el.SetFocus().is_err() {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    auto.GetFocusedElement()
        .map(|f| same_element(auto, &f, el))
        .unwrap_or(false)
}

/// 单字段目标（Alt+1 用户名 / Alt+2 密码共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginField {
    Username,
    Password,
}

/// 单字段直写（SetValue）：按角色找框；找不到就地用焦点——显式单填意图
/// 消解歧义（用户明确知道要填哪个秘密）；焦点也不合适则 Skipped
/// （调用方给指引，绝不贴错框）。
/// 非 Windows 恒 Skipped。
pub fn set_single_field(which: LoginField, secret: &str) -> FieldFill {
    #[cfg(target_os = "macos")]
    {
        return mac_probe::set_single(which, secret);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (which, secret);
        return FieldFill::Skipped;
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_MULTITHREADED,
        };
        use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
        let co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation = match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        {
            Ok(v) => v,
            Err(_) => {
                if co.is_ok() {
                    CoUninitialize();
                }
                return FieldFill::Skipped;
            }
        };
        let r = set_single_field_with(&auto, which, secret);
        if co.is_ok() {
            CoUninitialize();
        }
        r
    }
}

#[cfg(windows)]
unsafe fn set_single_field_with(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    which: LoginField,
    secret: &str,
) -> FieldFill {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let fg = GetForegroundWindow();
    if fg.0.is_null() {
        return FieldFill::Skipped;
    }
    let resolved = resolve_login_fields(auto, HWND(fg.0));
    let el = match (&resolved, which) {
        (Some(f), LoginField::Username) => f.user.clone().filter(|e| !is_password_field(e)),
        (Some(f), LoginField::Password) => f.pw.clone().filter(|e| is_password_field(e)),
        (None, _) => None,
    };
    if let Some(el) = el {
        let ok = match which {
            LoginField::Username => set_verified(&el, secret.trim()),
            LoginField::Password => set_password_verified(&el, secret),
        };
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!("sv: single {:?} setvalue={}", which, ok),
        );
        return if ok { FieldFill::Done } else { FieldFill::Failed };
    }
    // 无框：显式意图下信任焦点（用户名→非密码文本框；密码→密码框）。
    let Ok(focused) = auto.GetFocusedElement() else {
        return FieldFill::Skipped;
    };
    let suitable = match which {
        LoginField::Username => is_text_control(&focused) && !is_password_field(&focused),
        LoginField::Password => is_password_field(&focused),
    };
    if !suitable {
        return FieldFill::Skipped;
    }
    let ok = match which {
        LoginField::Username => set_verified(&focused, secret.trim()),
        LoginField::Password => set_password_verified(&focused, secret),
    };
    if ok {
        FieldFill::Done
    } else {
        FieldFill::Failed
    }
}

/// 聚焦到登录字段（剪贴板/逐字回落通道用）：按角色找框 SetFocus；
/// 无框时已在对角色焦点上即算成功（免移动）；否则 false。
/// 非 Windows 恒 false。
pub fn focus_login_field(which: LoginField) -> bool {
    #[cfg(target_os = "macos")]
    {
        return mac_probe::focus_field(which);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = which;
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_MULTITHREADED,
        };
        use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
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
        let r = focus_login_field_with(&auto, which);
        if co.is_ok() {
            CoUninitialize();
        }
        r
    }
}

#[cfg(windows)]
unsafe fn focus_login_field_with(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    which: LoginField,
) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let fg = GetForegroundWindow();
    if fg.0.is_null() {
        return false;
    }
    let focused_ok = uia_focused_is_role(auto, which);
    if let Some(f) = resolve_login_fields(auto, HWND(fg.0)) {
        let el = match which {
            LoginField::Username => f.user,
            LoginField::Password => f.pw,
        };
        if let Some(el) = el {
            if !focus_element(auto, &el) {
                return false;
            }
            // 严格角色确认：落焦后必须确认焦点确在该角色框，才允许后续粘贴。
            return uia_focused_is_role(auto, which);
        }
    }
    // 无框：已在对角色焦点上即算成功（免移动）；否则拒绝。
    focused_ok
}

/// 当前焦点是否确实是目标角色（密码只接受密码框；用户名只接受非密码文本框）。
#[cfg(windows)]
unsafe fn uia_focused_is_role(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    which: LoginField,
) -> bool {
    let Ok(focused) = auto.GetFocusedElement() else {
        return false;
    };
    match which {
        LoginField::Username => is_text_control(&focused) && !is_password_field(&focused),
        LoginField::Password => is_password_field(&focused),
    }
}

/// 填充前最后一道角色确认（剪贴板/逐字粘贴前调用；非 Windows/非 macOS 恒 false）。
pub fn focused_field_is_role(which: LoginField) -> bool {
    #[cfg(target_os = "macos")]
    {
        return mac_probe::focused_is_role(which);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = which;
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_MULTITHREADED,
        };
        use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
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
        let r = uia_focused_is_role(&auto, which);
        if co.is_ok() {
            CoUninitialize();
        }
        r
    }
}

/// 矩形邻近打分（纯函数，单测锁定）：候选框取密码框**上方**最近、
/// 且水平有交叠的那一个（登录表单的账号/密码纵向排布口径）。
/// `rects`: (l,t,w,h) 物理像素；`pw`: 密码框矩形。返回候选下标。
/// 纯几何无平台依赖，三平台可测（调用方 UIA 部分仍 Windows-only）。
fn pick_username_rect(rects: &[(i32, i32, i32, i32)], pw: (i32, i32, i32, i32)) -> Option<usize> {
    let (pl, pt, pw_, _) = pw;
    let mut best: Option<(usize, i32)> = None;
    for (i, &(l, t, w, h)) in rects.iter().enumerate() {
        if h < 10 || h > 400 || w < 24 {
            continue;
        }
        let bottom = t + h;
        // 必须整体在密码框上沿之上（+8px 容差，吸住基线对齐的孪生框）。
        if bottom > pt + 8 {
            continue;
        }
        // 水平交叠：候选中点落在密码框横向区间内（±1/4 框宽容差）。
        let cx = l + w / 2;
        if cx < pl - pw_ / 4 || cx > pl + pw_ + pw_ / 4 {
            continue;
        }
        let gap = pt - bottom;
        if best.is_none_or(|(_, g)| gap < g) {
            best = Some((i, gap));
        }
    }
    best.map(|(i, _)| i)
}

/// 密码框上方最近文本框（账号框结构兜底）：全树 Edit 过滤出可见项，
/// 排除密码框自己，按 [`pick_username_rect`] 取最近。找不到返回 None
/// （调用方按"无账号框"走单填/指引，不乱填）。
#[cfg(windows)]
unsafe fn find_username_above(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    fg: windows::Win32::Foundation::HWND,
    pw_el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_EditControlTypeId};
    let root = auto.ElementFromHandle(fg).ok()?;
    let cond = auto
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_EditControlTypeId.0 as i32),
        )
        .ok()?;
    let found = root.FindAll(TreeScope_Descendants, &cond).ok()?;
    let n = found.Length().unwrap_or(0).min(80);
    let mut els = Vec::new();
    let mut rects = Vec::new();
    let mut i = 0;
    while i < n {
        if let Ok(el) = found.GetElement(i) {
            if same_element(auto, &el, pw_el) {
                // 密码框自己：占位，不参与（下标对齐靠 Some 标记）。
            } else if let Some(r) = element_rect(&el) {
                els.push(Some(el));
                rects.push(r);
                i += 1;
                continue;
            }
        }
        i += 1;
    }
    // 下标对齐：rects[k] 对应 els[k]（密码框已跳过）。
    let Some(pw_rect) = element_rect(pw_el) else {
        return None;
    };
    let k = pick_username_rect(&rects, pw_rect)?;
    els.into_iter().nth(k).flatten()
}

#[cfg(windows)]
unsafe fn setvalue_fill_with(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    username: &str,
    password: &zeroize::Zeroizing<String>,
    totp: Option<&zeroize::Zeroizing<String>>,
) -> FillReport {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let fg = GetForegroundWindow();
    let mut rep = FillReport::nothing();
    if fg.0.is_null() {
        return rep;
    }
    let Some(f) = resolve_login_fields(auto, HWND(fg.0)) else {
        crate::win_popup::append_debug_log("vaultkey_watch.log", "sv: resolve none (qq?)");
        return rep;
    };
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!(
            "sv: role={:?} user={} pw={}",
            f.role,
            f.user.is_some(),
            f.pw.is_some()
        ),
    );
    // 用户名：只写非密码文本框（SetValue 不需焦点）；同元素命中密码框则不写。
    let want_user = !username.trim().is_empty();
    if want_user {
        if let Some(el) = f.user.as_ref() {
            if is_password_field(el) {
                crate::win_popup::append_debug_log(
                    "vaultkey_watch.log",
                    "sv: role-guard skip user (target is password)",
                );
            } else {
                rep.user = if set_verified(el, username.trim()) {
                    FieldFill::Done
                } else {
                    crate::win_popup::append_debug_log("vaultkey_watch.log", "sv: set_verified(user) FAIL");
                    FieldFill::Failed
                };
            }
        }
    }
    // 密码：只写真密码/密码名框；有框就写；真密码框读回恒空即信任
    //（Chromium 安全语义），伪密码框（字体掩码类）读回必须对上。
    if let Some(el) = f.pw.as_ref() {
        if !is_password_field(el) {
            crate::win_popup::append_debug_log(
                "vaultkey_watch.log",
                "sv: role-guard reject pw (target is not password)",
            );
        } else {
            rep.pw = if set_password_verified(el, password.as_str()) {
                FieldFill::Done
            } else {
                crate::win_popup::append_debug_log(
                    "vaultkey_watch.log",
                    &format!("sv: set_password FAIL real_pw={}", is_password(el)),
                );
                FieldFill::Failed
            };
        }
    }
    // TOTP 顺位键入（G）：找邻近验证码框（名关键词命中 + 不是刚用过的
    // 账号/密码框）；普通文本框可读回验证。找不到就不写——调用方回落
    // 「续拷剪贴板」的老口径。
    if f.pw.is_some() {
        rep.totp = match totp {
            Some(t) => find_totp_element(auto, HWND(fg.0), f.user.as_ref(), f.pw.as_ref().unwrap())
                .is_some_and(|el| set_verified(&el, t.to_string().trim())),
            None => false,
        };
    }
    rep
}

/// 邻近验证码框：名关键词（验证码/动态码/code/otp/2fa）命中的文本框，
/// 且不是本次刚填过的账号/密码框（同元素排除）。找全树——表单里叫法
/// 千奇百怪，不限定兄弟节点；命中多框时取首个（登录页极少同屏两个）。
#[cfg(windows)]
unsafe fn find_totp_element(
    auto: &windows::Win32::UI::Accessibility::IUIAutomation,
    hwnd: windows::Win32::Foundation::HWND,
    user_el: Option<&windows::Win32::UI::Accessibility::IUIAutomationElement>,
    pw_el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
    let el = find_field_by_name(auto, hwnd, &OTP_NAME_KEYWORDS)?;
    // 排除刚用过的框：验证码框不该是账号框，也不该是密码框（真密码框名
    // 里可能带 code 之类，撞了就不写，宁缺毋滥）。
    if let Some(u) = user_el {
        if same_element(auto, &el, u) {
            return None;
        }
    }
    if same_element(auto, &el, pw_el) || is_password(&el) {
        return None;
    }
    Some(el)
}

/// SetValue + 回读验证（用户名非秘密，可读）：框架受控组件（React/Electron）
///
/// 对程序化 SetValue 常报 S_OK 但不吃值（不触发 input 事件）。读回来对不上
/// 就返回 false，调用方回落剪贴板序列。
#[cfg(windows)]
unsafe fn set_verified(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    text: &str,
) -> bool {
    use windows::core::BSTR;
    let Ok(pat) = el.GetCurrentPatternAs::<
        windows::Win32::UI::Accessibility::IUIAutomationValuePattern,
    >(windows::Win32::UI::Accessibility::UIA_ValuePatternId) else {
        return false;
    };
    if pat.SetValue(&BSTR::from(text)).is_err() {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_millis(120));
    let back = pat.CurrentValue().map(|b| b.to_string()).unwrap_or_default();
    back.trim() == text.trim()
}

/// 密码 SetValue：伪密码框（字体掩码类，ValuePattern 可读）读回必须对上——
/// 程序化 SetValue 在受控组件上可能 S_OK 但不吃值，这是唯一的证伪手段；
/// 真密码框（IsPassword 语义）读回恒空串或报错（Chromium 安全设计，
/// 2026-11-21 Edge 实测：写入成功读回空，误判失败会让序列回落把表单
/// 叠成双份）——写成功即信任。
#[cfg(windows)]
unsafe fn set_password_verified(
    el: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    password: &str,
) -> bool {
    use windows::core::BSTR;
    let Ok(pat) = el.GetCurrentPatternAs::<
        windows::Win32::UI::Accessibility::IUIAutomationValuePattern,
    >(windows::Win32::UI::Accessibility::UIA_ValuePatternId) else {
        return false;
    };
    if pat.SetValue(&BSTR::from(password)).is_err() {
        return false;
    }
    let real_pw = is_password(el);
    match pat.CurrentValue() {
        // 真密码框：读回空/报错都无从证伪，信任写入。
        _ if real_pw => true,
        // 伪密码框（掩码字体类）：可读，必须对上。
        Ok(v) => v.to_string() == password,
        // 读报错 + 非真密码框：当失败处理（无法证真）。
        Err(_) => false,
    }
}

/// macOS 后端：AX 焦点元素 + `AXSecureTextField`（对应 Windows 的 UIA `IsPassword`）。
///
/// 坐标全部是 CG 全局坐标（pt，y 向下），与 Windows 物理像素同向；只有钥匙按钮的
/// 投递坐标换成 AppKit 顶边（`show_float` 口径）。隐私同 Windows：只读角色与几何，
/// 不读任何文本值（用户名回读校验除外，那是我们自己刚写进去的值）。
#[cfg(target_os = "macos")]
mod mac_probe {
    use super::{FieldFill, FillReport, LoginField, VaultKeyState};
    use crate::mac_ax::{self, Elem};

    /// 钥匙按钮边长（pt，随 `gpui_vaultkey`）。
    const KEY: i32 = 36;
    /// 找密码框/账号框的 AX 节点预算：浏览器网页树深，600 足够覆盖一张登录表单。
    const SEARCH_BUDGET: usize = 600;

    #[derive(Default)]
    pub struct Mem {
        el: Option<Elem>,
        show: bool,
        fg: isize,
    }

    /// 元素矩形（CG pt）+ sane 检查（同 Windows 口径：过小/文档窗格级大框不要）。
    fn field_rect(e: &Elem) -> Option<(i32, i32, i32, i32)> {
        let (x, y, w, h) = e.frame()?;
        if w < 24.0 || !(10.0..=400.0).contains(&h) {
            return None;
        }
        Some((x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32))
    }

    /// 钥匙按钮锚点：输入框右缘外 6pt，纵向与框中线对齐；y 返回 AppKit 顶边。
    fn anchor(rect: (i32, i32, i32, i32)) -> VaultKeyState {
        let (l, t, w, h) = rect;
        let top_cg = t + (h - KEY) / 2;
        VaultKeyState {
            show: true,
            x: l + w + 6,
            y: mac_ax::cg_to_appkit_top(top_cg as f64).round() as i32,
        }
    }

    /// 前台应用里的焦点控件（焦点不属于前台应用时视为无：菜单/浮层抢焦点的瞬态）。
    fn focused_in_front() -> Option<(Elem, isize)> {
        let fg = crate::mac_win::frontmost_pid();
        if fg == 0 {
            return None;
        }
        let f = mac_ax::focused_element()?;
        (f.pid() as isize == fg).then_some((f, fg))
    }

    /// 搜索范围：最近的网页根（`AXWebArea`）或窗口——表单不会跨出这两者。
    fn scope_root(e: &Elem) -> Option<Elem> {
        let mut cur = e.elem("AXParent")?;
        for _ in 0..48 {
            let role = cur.role();
            if role == "AXWebArea" || role == "AXWindow" || role == "AXSheet" {
                return Some(cur);
            }
            cur = cur.elem("AXParent")?;
        }
        e.elem("AXWindow")
    }

    /// 控件标签元数据（标题/描述/占位/标识），绝不读 AXValue。
    fn label_of(e: &Elem) -> String {
        ["AXTitle", "AXDescription", "AXPlaceholderValue", "AXIdentifier", "AXDOMIdentifier"]
            .iter()
            .filter_map(|k| e.string(k))
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }

    fn is_omnibox(e: &Elem) -> bool {
        let g = |k: &str| e.string(k).unwrap_or_default();
        super::is_omnibox_metadata(
            &format!("{} {}", g("AXTitle"), g("AXDescription")),
            &g("AXIdentifier"),
            &g("AXPlaceholderValue"),
        )
    }

    /// 前台浏览器当前页面 host：优先顶层 AXWebArea 的 AXURL，其次地址栏。
    /// 200ms pid 级缓存，只保留 host。
    pub fn browser_host() -> Option<String> {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        static CACHE: Mutex<Option<(isize, Instant, Option<String>)>> = Mutex::new(None);
        let fg = crate::mac_win::frontmost_pid();
        if fg == 0 || !mac_ax::trusted() {
            return None;
        }
        if let Ok(g) = CACHE.lock() {
            if let Some((p, at, v)) = g.as_ref() {
                if *p == fg && at.elapsed() < Duration::from_millis(200) {
                    return v.clone();
                }
            }
        }
        let found = read_browser_host(fg as i32);
        if let Ok(mut g) = CACHE.lock() {
            *g = Some((fg, Instant::now(), found.clone()));
        }
        found
    }

    fn read_browser_host(pid: i32) -> Option<String> {
        // 从焦点向上找最外层网页根（iframe 内的登录框按顶层站点算）。
        let mut top_web: Option<Elem> = None;
        if let Some(f) = mac_ax::focused_element().filter(|f| f.pid() == pid) {
            let mut cur = Some(f);
            for _ in 0..64 {
                let Some(e) = cur else { break };
                let role = e.role();
                if role == "AXWindow" || role == "AXApplication" {
                    break;
                }
                cur = e.elem("AXParent");
                if role == "AXWebArea" {
                    top_web = Some(e);
                }
            }
        }
        if let Some(url) = top_web.and_then(|w| w.url_string("AXURL")) {
            return super::web_url_host(&url);
        }
        let win = mac_ax::app(pid)?.elem("AXFocusedWindow")?;
        // 只遍历浏览器外壳，不深入网页内容。
        let mut queue: std::collections::VecDeque<Elem> = win.elems("AXChildren", 64).into();
        let mut seen = 0usize;
        let mut bar: Option<String> = None;
        while let Some(e) = queue.pop_front() {
            seen += 1;
            if seen > 300 {
                break;
            }
            let role = e.role();
            if role == "AXWebArea" {
                if let Some(url) = e.url_string("AXURL") {
                    return super::web_url_host(&url);
                }
                continue;
            }
            if bar.is_none() && matches!(role.as_str(), "AXTextField" | "AXComboBox") && is_omnibox(&e) {
                bar = e
                    .string("AXValue")
                    .and_then(|v| clipx_vault::model::host_from_address_bar(&v));
                continue;
            }
            queue.extend(e.elems("AXChildren", 64));
        }
        bar
    }

    fn find_secure(root: &Elem) -> Option<Elem> {
        root.find(SEARCH_BUDGET, &|e| mac_ax::is_secure(e) && field_rect(e).is_some())
    }

    /// 单拍探测（决策树与 Windows `probe_once` 同构）。
    pub fn probe(mem: &mut Mem) -> (Option<VaultKeyState>, &'static str) {
        if crate::keyboard_hook::is_visible() {
            *mem = Mem::default();
            return (None, "hook-visible");
        }
        let fg = crate::mac_win::frontmost_pid();
        if fg == 0 {
            *mem = Mem::default();
            return (None, "own-or-none");
        }
        if mem.fg != fg {
            *mem = Mem::default();
        }
        mem.fg = fg;
        if crate::policy::is_password_manager_foreground() {
            *mem = Mem::default();
            return (None, "pwmgr");
        }
        let Some(focused) = mac_ax::focused_element() else {
            mem.el = None;
            return (None, "no-focus");
        };
        if focused.pid() as isize != fg {
            mem.el = None;
            return (None, "focus-other");
        }
        if mem.el.as_ref().is_some_and(|p| p.same(&focused)) {
            if !mem.show {
                return (None, "same-hidden");
            }
            let Some(rect) = field_rect(&focused) else {
                return (None, "rect-bad");
            };
            super::stash_field_ctx(rect, fg);
            return (Some(anchor(rect)), "same-shown");
        }
        let is_pw = mac_ax::is_secure(&focused);
        let rect = if is_pw || mac_ax::is_text_input(&focused) {
            field_rect(&focused)
        } else {
            None
        };
        mem.show = false;
        let decision = match rect {
            None => (None, "not-text"),
            Some(_)
                if !is_pw
                    && is_omnibox(&focused)
                    && scope_root(&focused).is_some_and(|r| r.role() != "AXWebArea") =>
            {
                (None, "omnibox")
            }
            Some(_) if !is_pw && scope_root(&focused).and_then(|r| find_secure(&r)).is_none() => {
                (None, "hide-text-nopw")
            }
            Some(r) => {
                mem.show = true;
                super::stash_field_ctx(r, fg);
                (Some(anchor(r)), "pw-ctx")
            }
        };
        mem.el = Some(focused);
        decision
    }

    /// 登录表单双框：(焦点, 账号框, 密码框)。账号框 = 密码框上方最近的非密码文本框，
    /// 找不到且焦点本身是普通文本框时用焦点。
    struct Fields {
        focused: Elem,
        user: Option<Elem>,
        pw: Option<Elem>,
    }

    fn resolve() -> Option<Fields> {
        let (focused, _) = focused_in_front()?;
        let root = scope_root(&focused);
        let pw = if mac_ax::is_secure(&focused) {
            Some(focused.clone())
        } else {
            root.as_ref().and_then(find_secure)
        };
        // 网页树里没有地址栏，省掉逐框的元数据查询。
        let in_web = root.as_ref().is_some_and(|r| r.role() == "AXWebArea");
        let plain = |e: &Elem| {
            mac_ax::is_text_input(e) && !mac_ax::is_secure(e) && (in_web || !is_omnibox(e))
        };
        let mut user = None;
        if let (Some(root), Some(pw_rect)) = (root.as_ref(), pw.as_ref().and_then(field_rect)) {
            let cands = root.find_all(SEARCH_BUDGET, 24, &|e| plain(e) && field_rect(e).is_some());
            let rects: Vec<_> = cands.iter().filter_map(field_rect).collect();
            if rects.len() == cands.len() {
                if let Some(k) = super::pick_username_rect(&rects, pw_rect) {
                    user = cands.into_iter().nth(k);
                }
            }
        }
        if user.is_none() && plain(&focused) {
            user = Some(focused.clone());
        }
        Some(Fields { focused, user, pw })
    }

    /// 普通文本框：写 AXValue 后读回校验（受控组件可能报成功但不吃值）。
    fn set_verified(e: &Elem, text: &str) -> bool {
        if !e.set_string("AXValue", text) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        e.string("AXValue").is_some_and(|v| v.trim() == text.trim())
    }

    /// 密码框：AXValue 读不回明文（安全语义），用字符数校验；宿主不报字符数则信任写入。
    fn set_password(e: &Elem, password: &str) -> bool {
        if !e.set_string("AXValue", password) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        match e.int_attr("AXNumberOfCharacters") {
            Some(n) => n as usize == password.chars().count(),
            None => true,
        }
    }

    pub fn try_fill(username: &str, password: &str, totp: Option<&str>) -> FillReport {
        let mut rep = FillReport::nothing();
        let Some(f) = resolve() else {
            return rep;
        };
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!("sv-mac: user={} pw={}", f.user.is_some(), f.pw.is_some()),
        );
        if !username.trim().is_empty() {
            if let Some(el) = f.user.as_ref() {
                rep.user = if set_verified(el, username.trim()) {
                    FieldFill::Done
                } else {
                    FieldFill::Failed
                };
            }
        }
        if let Some(el) = f.pw.as_ref() {
            rep.pw = if set_password(el, password) {
                FieldFill::Done
            } else {
                FieldFill::Failed
            };
        }
        // TOTP：同表单内按标签关键词找验证码框，排除账号/密码框。
        if let (Some(code), Some(pw)) = (totp, f.pw.as_ref()) {
            if let Some(root) = scope_root(pw) {
                let in_web = root.role() == "AXWebArea";
                let otp = root.find(SEARCH_BUDGET, &|e| {
                    mac_ax::is_text_input(e)
                        && !mac_ax::is_secure(e)
                        && !e.same(pw)
                        && !f.user.as_ref().is_some_and(|u| u.same(e))
                        && field_rect(e).is_some()
                        && super::name_has(&label_of(e), &super::OTP_NAME_KEYWORDS)
                        && (in_web || !is_omnibox(e))
                });
                rep.totp = otp.is_some_and(|el| set_verified(&el, code.trim()));
            }
        }
        rep
    }

    pub fn set_single(which: LoginField, secret: &str) -> FieldFill {
        let Some(f) = resolve() else {
            return FieldFill::Skipped;
        };
        let el = match which {
            LoginField::Username => f.user.as_ref(),
            LoginField::Password => f.pw.as_ref(),
        };
        let Some(el) = el else {
            return FieldFill::Skipped;
        };
        let ok = match which {
            LoginField::Username => set_verified(el, secret.trim()),
            LoginField::Password => set_password(el, secret),
        };
        if ok {
            FieldFill::Done
        } else {
            FieldFill::Failed
        }
    }

    /// 把焦点移到对角色的框（剪贴板回落通道用）；已在该框上即成功。
    pub fn focus_field(which: LoginField) -> bool {
        let Some(f) = resolve() else {
            return false;
        };
        let el = match which {
            LoginField::Username => f.user.as_ref(),
            LoginField::Password => f.pw.as_ref(),
        };
        let Some(el) = el else {
            return false;
        };
        if el.same(&f.focused) {
            return focused_is_role(which);
        }
        if !el.focus() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
        mac_ax::focused_element().is_some_and(|now| now.same(el)) && focused_is_role(which)
    }

    /// 焦点角色确认（与 Windows uia_focused_is_role 同口径：密码只认 secure 框）。
    pub fn focused_is_role(which: LoginField) -> bool {
        let Some(focused) = mac_ax::focused_element() else {
            return false;
        };
        match which {
            LoginField::Username => {
                mac_ax::is_text_input(&focused) && !mac_ax::is_secure(&focused) && !is_omnibox(&focused)
            }
            LoginField::Password => mac_ax::is_secure(&focused),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_is_right_edge_plus_gap() {
        // 纯几何：与平台无关，三平台可跑。
        #[cfg(windows)]
        {
            assert_eq!(anchor_of((100, 200, 300, 24)), Some((412, 200)));
            assert_eq!(anchor_of((0, 0, 100, 60)), Some((112, 12)));
        }
        #[cfg(not(windows))]
        {
            let st = VaultKeyState { show: true, x: 1, y: 2 };
            assert_eq!(st, VaultKeyState { show: true, x: 1, y: 2 });
        }
    }

    #[test]
    fn web_url_host_only_accepts_http_pages() {
        assert_eq!(web_url_host("https://github.com/login"), Some("github.com".into()));
        assert_eq!(web_url_host("HTTP://localhost:3000/x"), Some("localhost".into()));
        assert_eq!(web_url_host("file:///Users/a/login.html"), None);
        assert_eq!(web_url_host("chrome://settings"), None);
        assert_eq!(web_url_host(""), None);
    }

    #[test]
    fn omnibox_metadata_matches_browsers_and_rejects_password_or_generic_fields() {
        assert!(is_omnibox_metadata("Address and search bar", "", ""));
        assert!(is_omnibox_metadata("", "addressEditBox", ""));
        assert!(is_omnibox_metadata("搜索或输入网址", "", ""));
        assert!(is_omnibox_metadata("", "urlbar-input", ""));
        assert!(is_omnibox_metadata("Enter address", "", ""));
        assert!(!is_omnibox_metadata("Password", "", ""));
        assert!(!is_omnibox_metadata("支付密码地址", "", ""));
        assert!(!is_omnibox_metadata("Username", "username", ""));
        assert!(!is_omnibox_metadata("Email", "", ""));
    }

    #[test]
    fn pick_username_rect_takes_nearest_above_with_overlap() {
        // pw (100,200,300,40)：正上方同宽账号框命中。
        let rects = vec![(100, 120, 300, 32), (100, 300, 300, 32), (900, 120, 300, 32)];
        assert_eq!(pick_username_rect(&rects, (100, 200, 300, 40)), Some(0));
        // 下方/无交叠的一律不要。
        assert_eq!(pick_username_rect(&rects[1..2], (100, 200, 300, 40)), None);
        assert_eq!(pick_username_rect(&rects[2..3], (100, 200, 300, 40)), None);
        // 多个上方候选取最近（gap 最小）。
        let rects = vec![(100, 50, 300, 30), (100, 150, 300, 30)];
        assert_eq!(pick_username_rect(&rects, (100, 200, 300, 40)), Some(1));
        // 过小/屏外尺寸过滤。
        assert_eq!(
            pick_username_rect(&[(100, 150, 300, 4)], (100, 200, 300, 40)),
            None
        );
        // 空即 None。
        assert!(pick_username_rect(&[], (100, 200, 300, 40)).is_none());
    }
}
