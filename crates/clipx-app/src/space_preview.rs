//! 资源管理器空格快速预览 + 预览窗格桥接的状态与数据通道。
//!
//! - 钩子捕获资源管理器文件列表里的裸 Space / Esc → `KeyEvt::SpacePreviewOpen/Close`；
//! - 逻辑层读取当前资源管理器选中文件首个路径，调用这里 `open()`；
//! - 资源管理器 `IPreviewHandler` 预览窗格通过 `explorer_pane` 的隐藏窗口发来
//!   文件路径，调用这里 `open_pane()`，同样把内容送到 GPUI 的 `PreviewFloat`；
//! - 后台加载线程把文件解析成统一预览帧（图片 / 富文档 / PDF / 纯文本），
//!   通过 `SpacePreviewMsg` 发给 GPUI；空格预览自己算自适应落位，预览窗格按
//!   Explorer 子窗口实时矩形贴齐。
//! - 空格预览监听前台离开目标资源管理器/编辑框，窗格模式监听目标窗格是否
//!   仍然可见、所属 Explorer 是否在前台，不同步时自动隐藏浮窗。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use crate::logic::ImageData;

#[derive(Clone)]
pub struct SpaceStyle {
    pub dark: bool,
    pub glass: bool,
    pub opacity: f64,
    pub accent: u32,
    pub batch_mode: String,
}

impl Default for SpaceStyle {
    fn default() -> Self {
        Self {
            dark: true,
            glass: false,
            opacity: 1.0,
            accent: 0x139493,
            batch_mode: "Off".into(),
        }
    }
}

/// 资源管理器预览窗格定位信息（全部为物理像素，坐标是屏幕坐标）。
#[derive(Clone, Copy)]
pub struct PaneDock {
    pub child: isize,
    pub owner: isize,
    pub rect: (i32, i32, i32, i32),
    pub scale: f32,
    pub visible: bool,
}

/// 发给 GPUI `PreviewFloat` 的完整预览帧（全部数据跨线程安全）。
pub struct SpaceFrame {
    pub gen: u64,
    pub loading: bool,
    pub info: String,
    pub text: String,
    pub mono: bool,
    pub image: ImageData,
    pub doc: Option<clipx_doc::RichDoc>,
    pub doc_path: String,
    pub path: String,
    pub frame: isize,
    pub dark: bool,
    pub glass: bool,
    pub opacity: f64,
    pub accent: u32,
    pub batch_mode: String,
    /// 非空 = 资源管理器预览窗格模式，按该矩形贴齐且不做内容自适应尺寸。
    pub pane: Option<PaneDock>,
}

pub enum SpacePreviewMsg {
    Frame(Box<SpaceFrame>),
    /// 窗格当前可见性与矩形更新（仅对 `gen` 对应的窗格帧生效）。
    PanePlace {
        gen: u64,
        visible: bool,
        rect: (i32, i32, i32, i32),
        scale: f32,
    },
    /// 窗格被销毁/卸载：只隐藏对应窗格，避免误伤已切换的新预览。
    PaneHide { child: isize },
    Hide,
}

#[derive(Clone, Copy)]
enum LoadKind {
    Space { frame: isize },
    Pane { child: isize, owner: isize },
}

static GPUI_TX: Mutex<Option<mpsc::Sender<SpacePreviewMsg>>> = Mutex::new(None);
static CURRENT_GEN: AtomicU64 = AtomicU64::new(0);
static PANE_CHILD: AtomicIsize = AtomicIsize::new(0);
/// 当前是否由空格快速预览占用浮窗（与资源管理器预览窗格互斥，但窗格会话会保留）。
static SPACE_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOADER_TX: OnceLock<Mutex<mpsc::Sender<LoadReq>>> = OnceLock::new();
static DEFAULT_STYLE: Mutex<Option<SpaceStyle>> = Mutex::new(None);

/// 最近一次有效的资源管理器预览窗格会话：主弹窗/空格预览临时接管浮窗后，
/// 关闭时据此恢复右侧窗格预览（处理器不会再重发 SHOW）。
#[derive(Clone)]
struct PaneSession {
    child: isize,
    owner: isize,
    path: String,
}

static ACTIVE_PANE: Mutex<Option<PaneSession>> = Mutex::new(None);

struct LoadReq {
    gen: u64,
    path: String,
    kind: LoadKind,
    style: SpaceStyle,
}

pub fn install_gpui_sender(tx: mpsc::Sender<SpacePreviewMsg>) {
    *GPUI_TX.lock().unwrap() = Some(tx);
}

/// 主程序加载配置/应用设置时同步一份样式快照，供跨进程桥接的窗格预览复用。
pub fn set_default_style(style: SpaceStyle) {
    if let Ok(mut g) = DEFAULT_STYLE.lock() {
        *g = Some(style);
    }
}

/// 从当前配置生成一份预览样式（与空格预览同源，保证主题/材质/主色一致）。
pub fn style_from_settings(s: &crate::settings::Settings) -> SpaceStyle {
    SpaceStyle {
        dark: crate::logic::theme_dark(s),
        glass: crate::logic::theme_glass(s),
        opacity: s.popup_opacity,
        accent: crate::settings::parse_accent_hex(&s.ui_accent),
        batch_mode: s.batch_mode.clone(),
    }
}

pub fn current_style() -> SpaceStyle {
    DEFAULT_STYLE
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

fn send(msg: SpacePreviewMsg) {
    if let Some(tx) = GPUI_TX.lock().unwrap().as_ref() {
        let _ = tx.send(msg);
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_frame(
    gen: u64,
    path: String,
    frame: isize,
    pane: Option<PaneDock>,
    style: &SpaceStyle,
    loading: bool,
    info: String,
    text: String,
    mono: bool,
    image: ImageData,
    doc: Option<clipx_doc::RichDoc>,
    doc_path: String,
) -> SpacePreviewMsg {
    SpacePreviewMsg::Frame(Box::new(SpaceFrame {
        gen,
        loading,
        info,
        text,
        mono,
        image,
        doc,
        doc_path,
        path,
        frame,
        dark: style.dark,
        glass: style.glass,
        opacity: style.opacity,
        accent: style.accent,
        batch_mode: style.batch_mode.clone(),
        pane,
    }))
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn ensure_loader() -> &'static Mutex<mpsc::Sender<LoadReq>> {
    LOADER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<LoadReq>();
        let _ = std::thread::Builder::new()
            .name("clipx-space-preview".into())
            .spawn(move || {
                while let Ok(mut req) = rx.recv() {
                    // 排队期间来更新的请求：只处理最新一条，旧的直接跳过。
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    if req.gen != CURRENT_GEN.load(Ordering::SeqCst) {
                        continue;
                    }
                    let p = crate::logic::load_space_file_preview(&req.path, 900);
                    if req.gen != CURRENT_GEN.load(Ordering::SeqCst) {
                        continue;
                    }
                    let frame = match req.kind {
                        LoadKind::Space { frame } => frame,
                        LoadKind::Pane { .. } => 0,
                    };
                    let pane = match req.kind {
                        LoadKind::Space { .. } => None,
                        LoadKind::Pane { child, owner } => Some(pane_dock(child, owner)),
                    };
                    // 大 xlsx/pptx 首屏是截断快照：先发首屏秒开，再在独立线程补全，
                    // 同一 gen 原位替换工作簿（保留滚动位置），与主面板预览一致。
                    let needs_full = match p.doc.as_ref() {
                        Some(clipx_doc::RichDoc::Xlsx(wb)) => wb
                            .sheets
                            .iter()
                            .any(|s| s.header.is_none() && s.total_rows > s.rows.len()),
                        Some(clipx_doc::RichDoc::Pptx(deck)) => deck.truncated,
                        _ => false,
                    };
                    let info = p.info;
                    let text = p.text;
                    let mono = p.mono;
                    let doc_path = p.doc_path;
                    let image = p.image;
                    let doc = p.doc;
                    send(sync_frame(
                        req.gen,
                        req.path.clone(),
                        frame,
                        pane,
                        &req.style,
                        false,
                        info.clone(),
                        text.clone(),
                        mono,
                        image,
                        doc,
                        doc_path.clone(),
                    ));
                    if needs_full && !doc_path.is_empty() {
                        let gen = req.gen;
                        let path = req.path.clone();
                        let kind = req.kind;
                        let style = req.style.clone();
                        let _ = std::thread::Builder::new()
                            .name("clipx-preview-full".into())
                            .spawn(move || {
                                let ext = std::path::Path::new(&path)
                                    .extension()
                                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                                    .unwrap_or_default();
                                let full = if ext == "xlsx" || ext == "xlsm" {
                                    clipx_doc::xlsx_full_preview(&path)
                                } else if ext == "pptx" {
                                    clipx_doc::pptx_full_preview(&path)
                                } else {
                                    return;
                                };
                                let Ok(rp) = full else {
                                    return;
                                };
                                if gen != CURRENT_GEN.load(Ordering::SeqCst) {
                                    return;
                                }
                                let (frame, pane) = match kind {
                                    LoadKind::Space { frame } => (frame, None),
                                    LoadKind::Pane { child, owner } => {
                                        if PANE_CHILD.load(Ordering::SeqCst) != child {
                                            return;
                                        }
                                        (0, Some(pane_dock(child, owner)))
                                    }
                                };
                                send(sync_frame(
                                    gen,
                                    path,
                                    frame,
                                    pane,
                                    &style,
                                    false,
                                    info,
                                    text,
                                    mono,
                                    ImageData::default(),
                                    rp.doc,
                                    rp.path,
                                ));
                            });
                    }
                }
            });
        Mutex::new(tx)
    })
}

/// 打开（或切换到新文件）空格预览。`frame` 为资源管理器顶层窗口句柄。
pub fn open(path: String, frame: isize, style: SpaceStyle) {
    if path.trim().is_empty() {
        return;
    }
    // 空格预览接管后，旧窗格会话作废（后续旧处理器的 HIDE 不会误伤）。
    // 注意 ACTIVE_PANE 保留：空格预览关闭后恢复到资源管理器右侧窗格。
    PANE_CHILD.store(0, Ordering::SeqCst);
    SPACE_ACTIVE.store(true, Ordering::SeqCst);
    let gen = CURRENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    crate::keyboard_hook::set_space_preview_open(true);
    // 立即出一帧加载占位，浮窗先出现，避免大文档等待感。
    send(sync_frame(
        gen,
        path.clone(),
        frame,
        None,
        &style,
        true,
        format!("{} · 加载中…", file_name(&path)),
        String::new(),
        false,
        ImageData::default(),
        None,
        String::new(),
    ));
    if let Ok(guard) = ensure_loader().lock() {
        let _ = guard.send(LoadReq {
            gen,
            path,
            kind: LoadKind::Space { frame },
            style,
        });
    }
    spawn_watcher(gen, frame);
}

/// 打开资源管理器预览窗格内容：与空格预览共用同一加载链路和 GPUI `PreviewFloat`。
pub fn open_pane(path: String, child: isize, owner: isize, style: SpaceStyle) {
    if path.trim().is_empty() || child == 0 || owner == 0 {
        return;
    }
    if let Ok(mut g) = ACTIVE_PANE.lock() {
        *g = Some(PaneSession {
            child,
            owner,
            path: path.clone(),
        });
    }
    SPACE_ACTIVE.store(false, Ordering::SeqCst);
    PANE_CHILD.store(child, Ordering::SeqCst);
    let gen = CURRENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let dock = pane_dock(child, owner);
    send(sync_frame(
        gen,
        path.clone(),
        0,
        Some(dock),
        &style,
        true,
        format!("{} · 加载中…", file_name(&path)),
        String::new(),
        false,
        ImageData::default(),
        None,
        String::new(),
    ));
    if let Ok(guard) = ensure_loader().lock() {
        let _ = guard.send(LoadReq {
            gen,
            path,
            kind: LoadKind::Pane { child, owner },
            style,
        });
    }
    spawn_pane_watcher(gen, child, owner);
}

/// 关闭当前空格预览/预览窗格浮层（幂等）；保留窗格会话以便后续恢复。
pub fn disable() {
    SPACE_ACTIVE.store(false, Ordering::SeqCst);
    PANE_CHILD.store(0, Ordering::SeqCst);
    CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
    crate::keyboard_hook::set_space_preview_open(false);
    send(SpacePreviewMsg::Hide);
}

/// 只关闭空格快速预览，不打扰正在显示的资源管理器预览窗格。
pub fn disable_space_only() {
    if SPACE_ACTIVE.swap(false, Ordering::SeqCst) {
        PANE_CHILD.store(0, Ordering::SeqCst);
        CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
        crate::keyboard_hook::set_space_preview_open(false);
        send(SpacePreviewMsg::Hide);
        resume_pane_if_any();
    }
}

/// 在空格预览/主弹窗关闭后恢复资源管理器右侧窗格预览（如果之前有会话且仍有效）。
pub fn resume_pane_if_any() {
    let Some(sess) = ACTIVE_PANE.lock().ok().and_then(|g| g.clone()) else {
        return;
    };
    if PANE_CHILD.load(Ordering::SeqCst) == sess.child {
        return;
    }
    if !pane_still_valid(sess.child, sess.owner) {
        if let Ok(mut g) = ACTIVE_PANE.lock() {
            if g.as_ref().is_some_and(|s| s.child == sess.child) {
                *g = None;
            }
        }
        return;
    }
    open_pane(sess.path, sess.child, sess.owner, current_style());
}

/// 预览处理器被关闭/注销时彻底丢弃窗格会话与当前窗格浮窗。
pub fn clear_pane() {
    if let Ok(mut g) = ACTIVE_PANE.lock() {
        *g = None;
    }
    let child = PANE_CHILD.swap(0, Ordering::SeqCst);
    if child != 0 {
        CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
        send(SpacePreviewMsg::PaneHide { child });
    }
}

#[cfg(windows)]
fn pane_still_valid(child: isize, owner: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
    unsafe {
        let h = HWND(child as *mut std::ffi::c_void);
        let o = HWND(owner as *mut std::ffi::c_void);
        IsWindow(Some(h)).as_bool()
            && IsWindow(Some(o)).as_bool()
            && IsWindowVisible(h).as_bool()
    }
}

#[cfg(not(windows))]
fn pane_still_valid(_child: isize, _owner: isize) -> bool {
    false
}

/// 预览处理器卸载某个窗格：只清理匹配的当前窗格，不影响已切换的新预览。
pub fn hide_pane(child: isize) {
    if child == 0 {
        return;
    }
    if let Ok(mut g) = ACTIVE_PANE.lock() {
        if g.as_ref().is_some_and(|s| s.child == child) {
            *g = None;
        }
    }
    if PANE_CHILD
        .compare_exchange(child, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
        send(SpacePreviewMsg::PaneHide { child });
    }
}

#[cfg(windows)]
fn foreground_matches(owner: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GetWindow, GA_ROOT, GW_OWNER,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if fg.0 as isize == owner {
            return true;
        }
        let root = GetAncestor(fg, GA_ROOT);
        if root.0 as isize == owner {
            return true;
        }
        // 右键菜单等弹出窗的 owner 是目标 Explorer 顶层窗。
        matches!(GetWindow(fg, GW_OWNER), Ok(w) if w.0 as isize == owner)
    }
}

#[cfg(not(windows))]
fn foreground_matches(_owner: isize) -> bool {
    false
}

#[cfg(windows)]
fn pane_dock(child: isize, owner: isize) -> PaneDock {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    };
    let mut rect = (0, 0, 0, 0);
    let mut scale = 1.0f32;
    let mut visible = false;
    unsafe {
        let h = HWND(child as *mut std::ffi::c_void);
        let o = HWND(owner as *mut std::ffi::c_void);
        if IsWindow(Some(h)).as_bool() && IsWindow(Some(o)).as_bool() {
            let mut rc = RECT::default();
            if GetWindowRect(h, &mut rc).is_ok() {
                let (x, y) = (rc.left, rc.top);
                let (w, hh) = ((rc.right - rc.left).max(0), (rc.bottom - rc.top).max(0));
                if w >= 40 && hh >= 40 {
                    rect = (x, y, w, hh);
                }
                let dpi = GetDpiForWindow(h);
                if dpi > 0 {
                    scale = dpi as f32 / 96.0;
                }
                visible = IsWindowVisible(h).as_bool()
                    && !IsIconic(o).as_bool()
                    && foreground_matches(owner)
                    && w >= 40
                    && hh >= 40;
            }
        }
    }
    PaneDock {
        child,
        owner,
        rect,
        scale,
        visible,
    }
}

#[cfg(not(windows))]
fn pane_dock(child: isize, owner: isize) -> PaneDock {
    PaneDock {
        child,
        owner,
        rect: (100, 100, 400, 300),
        scale: 1.0,
        visible: true,
    }
}

fn close_if_current(gen: u64) {
    if CURRENT_GEN
        .compare_exchange(gen, gen + 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        SPACE_ACTIVE.store(false, Ordering::SeqCst);
        crate::keyboard_hook::set_space_preview_open(false);
        send(SpacePreviewMsg::Hide);
        resume_pane_if_any();
    }
}

fn spawn_watcher(gen: u64, frame: isize) {
    let _ = std::thread::Builder::new()
        .name("clipx-space-watch".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(90));
            if CURRENT_GEN.load(Ordering::SeqCst) != gen {
                break;
            }
            if !crate::keyboard_hook::is_space_preview_open() {
                break;
            }
            #[cfg(windows)]
            {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow,
                };
                unsafe {
                    let frame_h = HWND(frame as *mut std::ffi::c_void);
                    if !IsWindow(Some(frame_h)).as_bool() || IsIconic(frame_h).as_bool() {
                        close_if_current(gen);
                        break;
                    }
                    let fg = GetForegroundWindow();
                    if fg.0.is_null() {
                        close_if_current(gen);
                        break;
                    }
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(fg, Some(&mut pid));
                    if pid == std::process::id() {
                        // 自家浮窗理论上 NOACTIVATE 不抢前台；万一是自己则继续观察。
                        continue;
                    }
                    if crate::explorer_shell::find_cabinet_frame(fg.0 as isize) != Some(frame) {
                        close_if_current(gen);
                        break;
                    }
                    if crate::explorer_shell::focus_is_edit_box(frame) {
                        close_if_current(gen);
                        break;
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = frame;
                break;
            }
        });
}

/// 窗格跟随线程：25ms 检查子窗口是否仍存在/可见、所属 Explorer 是否在前台、
/// 屏幕矩形与 DPI 是否变化，只有变化时才通知 GPUI，避免无谓重绘。
fn spawn_pane_watcher(gen: u64, child: isize, owner: isize) {
    let _ = std::thread::Builder::new()
        .name("clipx-pane-watch".into())
        .spawn(move || {
            let mut last: Option<(bool, (i32, i32, i32, i32), f32)> = None;
            loop {
                if CURRENT_GEN.load(Ordering::SeqCst) != gen
                    || PANE_CHILD.load(Ordering::SeqCst) != child
                {
                    break;
                }
                #[cfg(windows)]
                {
                    use windows::Win32::Foundation::HWND;
                    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
                    let alive = unsafe {
                        let h = HWND(child as *mut std::ffi::c_void);
                        IsWindow(Some(h)).as_bool()
                    };
                    if !alive {
                        if PANE_CHILD
                            .compare_exchange(child, 0, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            send(SpacePreviewMsg::PaneHide { child });
                        }
                        break;
                    }
                    let dock = pane_dock(child, owner);
                    let cur = (dock.visible, dock.rect, dock.scale);
                    let changed = match last {
                        None => true,
                        Some((v, r, s)) => {
                            v != cur.0 || r != cur.1 || (s - cur.2).abs() > 0.001
                        }
                    };
                    if changed {
                        last = Some(cur);
                        send(SpacePreviewMsg::PanePlace {
                            gen,
                            visible: dock.visible,
                            rect: dock.rect,
                            scale: dock.scale,
                        });
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = (child, owner);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        });
}