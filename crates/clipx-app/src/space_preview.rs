//! 资源管理器空格快速预览 + 预览窗格桥接的状态与数据通道。
//!
//! - 钩子捕获资源管理器文件列表里的裸 Space / Esc → `KeyEvt::SpacePreviewOpen/Close`；
//! - 逻辑层读取当前资源管理器选中文件首个路径，调用这里 `open()`；
//! - 资源管理器 `IPreviewHandler` 预览窗格通过 `explorer_pane` 的隐藏窗口发来
//!   文件路径，调用这里 `open_pane()`，送到独立的窗格 `PreviewFloat` 窗口；
//! - 空格预览与窗格预览各有独立的 GPUI 窗口、消息通道与代际，互不取消，
//!   因此空格预览居中打开时右侧窗格预览仍可继续显示，两者可同时存在；
//! - 后台加载线程把文件解析成统一预览帧（图片 / 富文档 / PDF / 纯文本），
//!   按 `LoadKind` 路由到对应消息通道；空格预览自己算自适应落位，预览窗格按
//!   Explorer 子窗口实时矩形贴齐。
//! - 空格预览监听前台离开目标资源管理器/编辑框自动收起；资源管理器窗格预览
//!   不再随前台切换隐藏，而是以普通（非置顶）窗口插在所属 Explorer 正上方，
//!   由 Explorer 最小化/关闭或切换其他窗口的自然遮挡决定可见性，避免失焦后
//!   露出底层留白或「正在加载预览…」。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use crate::logic::{ImageData, OcrLineView};

#[derive(Clone)]
pub struct SpaceStyle {
    pub dark: bool,
    pub glass: bool,
    pub opacity: f64,
    pub accent: u32,
    pub batch_mode: String,
    /// 图片预览是否自动 OCR（跟随设置页「图片 OCR」开关）。
    pub ocr_enabled: bool,
    /// OCR 引擎选择（"auto" / "media" / "rapid"）。
    pub ocr_mode: String,
}

impl Default for SpaceStyle {
    fn default() -> Self {
        Self {
            dark: true,
            glass: false,
            opacity: 1.0,
            accent: 0x139493,
            batch_mode: "Off".into(),
            ocr_enabled: false,
            ocr_mode: "auto".into(),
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
    /// 图片二维码识别结果（无码为空）。
    pub qr: Vec<clipx_ocr::qr::QrCode>,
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
    /// 所属 Explorer 重新回到前台：把非置顶窗格重新插回 Explorer 正上方。
    PaneRaise { gen: u64 },
    /// 图片 OCR 异步结果（仅当 gen + path 仍匹配当前帧时应用）。
    Ocr {
        gen: u64,
        path: String,
        lines: Vec<OcrLineView>,
        text: String,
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
/// 资源管理器预览窗格专用 GPUI 窗口通道：与空格预览/主弹窗的 PreviewFloat 分开，
/// 两边可以同时显示（空格预览居中浮在 Explorer 上，右侧窗格继续贴齐显示）。
static PANE_TX: Mutex<Option<mpsc::Sender<SpacePreviewMsg>>> = Mutex::new(None);
static SPACE_GEN: AtomicU64 = AtomicU64::new(0);
static PANE_GEN: AtomicU64 = AtomicU64::new(0);
static PANE_CHILD: AtomicIsize = AtomicIsize::new(0);
/// 当前是否由空格快速预览占用空格浮窗（Ctrl/Alt/Shift 或其它浮层仍按原逻辑收起它）。
static SPACE_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOADER_TX: OnceLock<Mutex<mpsc::Sender<LoadReq>>> = OnceLock::new();
static DEFAULT_STYLE: Mutex<Option<SpaceStyle>> = Mutex::new(None);
static OCR_MODEL_DIR: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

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

struct OcrReq {
    gen: u64,
    path: String,
    kind: LoadKind,
    mode: String,
}

struct OcrCacheEntry {
    mtime_ms: u64,
    len: u64,
    lines: Vec<OcrLineView>,
    text: String,
}

static OCR_REQ_TX: OnceLock<Mutex<mpsc::Sender<OcrReq>>> = OnceLock::new();
/// 按 (路径 + 修改时间 + 大小) 缓存识别结果：重复开关/切换回同一图片无需重跑引擎。
static OCR_CACHE: Mutex<Option<HashMap<String, OcrCacheEntry>>> = Mutex::new(None);

/// 同步 OCR 模型目录（`ocr-rapid` 拓展包解压位置）。
pub fn set_ocr_model_dir(dir: std::path::PathBuf) {
    if let Ok(mut g) = OCR_MODEL_DIR.lock() {
        *g = Some(dir);
    }
}

fn file_stamp(path: &str) -> Option<(u64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime_ms = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some((mtime_ms, md.len()))
}

fn cache_lookup(path: &str, stamp: (u64, u64)) -> Option<(Vec<OcrLineView>, String)> {
    let g = OCR_CACHE.lock().ok()?;
    let map = g.as_ref()?;
    let e = map.get(path)?;
    (e.mtime_ms == stamp.0 && e.len == stamp.1).then(|| (e.lines.clone(), e.text.clone()))
}

fn cache_store(path: &str, stamp: (u64, u64), lines: &[OcrLineView], text: &str) {
    if let Ok(mut g) = OCR_CACHE.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(
            path.to_string(),
            OcrCacheEntry {
                mtime_ms: stamp.0,
                len: stamp.1,
                lines: lines.to_vec(),
                text: text.to_string(),
            },
        );
    }
}

fn dispatch_ocr_msg(kind: LoadKind, msg: SpacePreviewMsg) {
    match kind {
        LoadKind::Space { .. } => send(msg),
        LoadKind::Pane { .. } => send_pane(msg),
    }
}

fn enqueue_ocr(req: OcrReq) {
    let tx = OCR_REQ_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<OcrReq>();
        let _ = std::thread::Builder::new()
            .name("clipx-space-ocr".into())
            .spawn(move || {
                // 引擎必须在本线程创建（Windows Media OCR 与线程绑定）。
                let mut engine: Option<(clipx_ocr::OcrEngineMode, std::path::PathBuf, clipx_ocr::AutoOcrEngine)> = None;
                while let Ok(mut req) = rx.recv() {
                    // 仅保留最新请求：被跳过代的旧图无需浪费一次识别。
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    if !gen_current(req.kind, req.gen) || !crate::policy::is_ocr_enabled() {
                        continue;
                    }
                    let Some(stamp) = file_stamp(&req.path) else {
                        continue;
                    };
                    if let Some((lines, text)) = cache_lookup(&req.path, stamp) {
                        if gen_current(req.kind, req.gen) {
                            dispatch_ocr_msg(
                                req.kind,
                                SpacePreviewMsg::Ocr {
                                    gen: req.gen,
                                    path: req.path,
                                    lines,
                                    text,
                                },
                            );
                        }
                        continue;
                    }
                    let bytes = match std::fs::metadata(&req.path) {
                        Ok(md) if md.len() <= 96 * 1024 * 1024 => std::fs::read(&req.path).ok(),
                        _ => None,
                    };
                    let Some(bytes) = bytes else {
                        continue;
                    };
                    if !gen_current(req.kind, req.gen) {
                        continue;
                    }
                    let mode = clipx_ocr::OcrEngineMode::parse(&req.mode);
                    let model_dir = OCR_MODEL_DIR
                        .lock()
                        .ok()
                        .and_then(|g| g.clone())
                        .unwrap_or_default();
                    let need_new = engine
                        .as_ref()
                        .is_none_or(|(m, d, _)| *m != mode || *d != model_dir);
                    if need_new {
                        engine = Some((
                            mode,
                            model_dir.clone(),
                            clipx_ocr::AutoOcrEngine::new(mode, model_dir),
                        ));
                    }
                    let Some((_, _, eng)) = engine.as_mut() else {
                        continue;
                    };
                    let Ok(detailed) = clipx_ocr::OcrEngine::recognize_lines(eng, &bytes) else {
                        continue;
                    };
                    if !gen_current(req.kind, req.gen) {
                        continue;
                    }
                    let lines = crate::logic::ocr_view_lines_from_detailed(&detailed.lines);
                    let text = detailed.text;
                    cache_store(&req.path, stamp, &lines, &text);
                    dispatch_ocr_msg(
                        req.kind,
                        SpacePreviewMsg::Ocr {
                            gen: req.gen,
                            path: req.path,
                            lines,
                            text,
                        },
                    );
                }
            });
        Mutex::new(tx)
    });
    if let Ok(guard) = tx.lock() {
        let _ = guard.send(req);
    }
}

pub fn install_gpui_sender(tx: mpsc::Sender<SpacePreviewMsg>) {
    *GPUI_TX.lock().unwrap() = Some(tx);
}

pub fn install_pane_gpui_sender(tx: mpsc::Sender<SpacePreviewMsg>) {
    *PANE_TX.lock().unwrap() = Some(tx);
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
        ocr_enabled: s.image_ocr_enabled,
        ocr_mode: s.ocr_engine.clone(),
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

fn send_pane(msg: SpacePreviewMsg) {
    if let Some(tx) = PANE_TX.lock().unwrap().as_ref() {
        let _ = tx.send(msg);
    }
}

/// 加载请求归属校验：空格预览与资源管理器窗格各自独立代际，互不取消对方。
fn gen_current(kind: LoadKind, gen: u64) -> bool {
    match kind {
        LoadKind::Space { .. } => gen == SPACE_GEN.load(Ordering::SeqCst),
        LoadKind::Pane { child, .. } => {
            gen == PANE_GEN.load(Ordering::SeqCst) && PANE_CHILD.load(Ordering::SeqCst) == child
        }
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
    qr: Vec<clipx_ocr::qr::QrCode>,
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
        qr,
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
                    if !gen_current(req.kind, req.gen) {
                        continue;
                    }
                    let p = crate::logic::load_space_file_preview(&req.path, 900);
                    if !gen_current(req.kind, req.gen) {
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
                    let image_ready = p.doc.is_none() && p.image.width() > 0;
                    let info = p.info;
                    let text = p.text;
                    let mono = p.mono;
                    let doc_path = p.doc_path;
                    let image = p.image;
                    let qr = p.qr;
                    let doc = p.doc;
                    let msg = sync_frame(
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
                        qr,
                        doc,
                        doc_path.clone(),
                    );
                    match req.kind {
                        LoadKind::Space { .. } => send(msg),
                        LoadKind::Pane { .. } => send_pane(msg),
                    }
                    // 首帧先出图，OCR 独立线程异步补行框，不阻塞图片秒开。
                    if image_ready && req.style.ocr_enabled && crate::policy::is_ocr_enabled() {
                        enqueue_ocr(OcrReq {
                            gen: req.gen,
                            path: req.path.clone(),
                            kind: req.kind,
                            mode: req.style.ocr_mode.clone(),
                        });
                    }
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
                                if !gen_current(kind, gen) {
                                    return;
                                }
                                let (frame, pane) = match kind {
                                    LoadKind::Space { frame } => (frame, None),
                                    LoadKind::Pane { child, owner } => {
                                        (0, Some(pane_dock(child, owner)))
                                    }
                                };
                                let msg = sync_frame(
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
                                    Vec::new(),
                                    rp.doc,
                                    rp.path,
                                );
                                match kind {
                                    LoadKind::Space { .. } => send(msg),
                                    LoadKind::Pane { .. } => send_pane(msg),
                                }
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
    // 空格预览走独立窗口与独立代际，不影响资源管理器右侧窗格预览：
    // 空格浮窗居中显示时，右侧窗格继续贴齐显示，两者可同时存在。
    SPACE_ACTIVE.store(true, Ordering::SeqCst);
    let gen = SPACE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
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
        Vec::new(),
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

/// `--space-demo WxH` 指定的固定矩形（物理像素）：跳过内容自适应布局，
/// 用来复现 Explorer 预览窗格那类窄小窗口下的渲染表现。
static PROBE_RECT: std::sync::OnceLock<std::sync::Mutex<Option<(i32, i32, i32, i32)>>> =
    std::sync::OnceLock::new();

pub fn probe_rect() -> Option<(i32, i32, i32, i32)> {
    PROBE_RECT.get().and_then(|m| m.lock().ok().and_then(|g| *g))
}

/// `--pane-demo x,y,WxH` 指定的资源管理器预览窗格矩形（物理像素）。
/// 与空格预览的 `PROBE_RECT` 分开：两条链路的窗口/代际不同，混用会让
/// 空格自检把窗格钉到奇怪的位置。
static PROBE_PANE_RECT: std::sync::OnceLock<std::sync::Mutex<Option<(i32, i32, i32, i32)>>> =
    std::sync::OnceLock::new();

pub fn probe_pane_rect() -> Option<(i32, i32, i32, i32)> {
    PROBE_PANE_RECT
        .get()
        .and_then(|m| m.lock().ok().and_then(|g| *g))
}

pub fn set_probe_pane_rect(rect: Option<(i32, i32, i32, i32)>) {
    let m = PROBE_PANE_RECT.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut g) = m.lock() {
        *g = rect;
    }
}

/// 诊断用（`--space-demo`）：直接渲染空格预览，**不挂前台 watcher**。
///
/// 真实链路要求前台是目标资源管理器，自检时没有 Explorer 窗口上下文，
/// 所以这里跳过 watcher 与落位依赖（frame=0 走工作区居中分支），
/// 只验证「加载 → 渲染 → 窗口尺寸/DPI」这一段的视觉回归。
/// `sized` 给出 (物理 x, y, w, h) 时跳过内容自适应布局，直接按该矩形渲染
/// （用来复现 Explorer 预览窗格那类窄小窗口下的空白/挤压）。
pub fn open_probe(path: String, style: SpaceStyle, sized: Option<(i32, i32, i32, i32)>) {
    if path.trim().is_empty() {
        return;
    }
    if let Some(rect) = sized {
        let m = PROBE_RECT.get_or_init(|| std::sync::Mutex::new(None));
        if let Ok(mut g) = m.lock() {
            *g = Some(rect);
        }
    }
    SPACE_ACTIVE.store(true, Ordering::SeqCst);
    let gen = SPACE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    crate::keyboard_hook::set_space_preview_open(true);
    send(sync_frame(
        gen,
        path.clone(),
        0,
        None,
        &style,
        true,
        format!("{} · 加载中…", file_name(&path)),
        String::new(),
        false,
        ImageData::default(),
        Vec::new(),
        None,
        String::new(),
    ));
    if let Ok(guard) = ensure_loader().lock() {
        let _ = guard.send(LoadReq {
            gen,
            path,
            kind: LoadKind::Space { frame: 0 },
            style,
        });
    }
}

/// 打开资源管理器预览窗格内容：独立 GPUI 窗口，与空格预览共用加载链路与
/// `PreviewFloat` 渲染引擎，但两者窗口/代际分开，空格预览打开时窗格不消失。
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
    PANE_CHILD.store(child, Ordering::SeqCst);
    let gen = PANE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    // 初始帧不要求前台匹配/子窗口可见：Explorer 已经明确发来 SHOW 与有效矩形，
    // 先把同引擎窗格亮出来，避免前台过渡或隐藏式预览宿主造成「一片空白」。
    let dock = pane_dock_impl(child, owner);
    send_pane(sync_frame(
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
        Vec::new(),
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

/// 关闭空格预览浮层（幂等）；右侧资源管理器预览窗格由独立窗口独立驱动，不受影响。
pub fn disable() {
    SPACE_ACTIVE.store(false, Ordering::SeqCst);
    SPACE_GEN.fetch_add(1, Ordering::SeqCst);
    crate::keyboard_hook::set_space_preview_open(false);
    send(SpacePreviewMsg::Hide);
}

/// 只关闭空格快速预览，不打扰正在显示的资源管理器预览窗格。
pub fn disable_space_only() {
    if SPACE_ACTIVE.swap(false, Ordering::SeqCst) {
        SPACE_GEN.fetch_add(1, Ordering::SeqCst);
        crate::keyboard_hook::set_space_preview_open(false);
        send(SpacePreviewMsg::Hide);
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
        PANE_GEN.fetch_add(1, Ordering::SeqCst);
        send_pane(SpacePreviewMsg::PaneHide { child });
    }
}

#[cfg(windows)]
fn pane_still_valid(child: isize, owner: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    unsafe {
        let h = HWND(child as *mut std::ffi::c_void);
        let o = HWND(owner as *mut std::ffi::c_void);
        // 不能要求 IsWindowVisible(child)：现代 Explorer 会先通过隐藏的
        // "Shell Preview Extension Host" 托管预览处理器，父链不可见会让子窗口
        // 的 IsWindowVisible 长期为 false；处理器发来的 SHOW 且句柄仍存活即可恢复。
        IsWindow(Some(h)).as_bool() && IsWindow(Some(o)).as_bool()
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
        PANE_GEN.fetch_add(1, Ordering::SeqCst);
        send_pane(SpacePreviewMsg::PaneHide { child });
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

/// 前台是否属于任意资源管理器窗口。处理器给的 owner 在某些 Shell 预览宿主
/// 版本上可能不是最终顶层窗；只要用户正在看的是资源管理器，窗格就应保持可见，
/// 切到其他程序后再由 watcher 隐藏。
#[cfg(windows)]
fn foreground_is_explorer() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        crate::explorer_shell::find_cabinet_frame(fg.0 as isize).is_some()
    }
}

#[cfg(not(windows))]
fn foreground_is_explorer() -> bool {
    false
}

/// 前台是否属于当前 Explorer（顶层窗、其弹出菜单，或任意资源管理器窗口）。
/// 仅用于决定是否把非置顶窗格重新插到 Explorer 正上方，不再作为隐藏条件。
#[cfg(windows)]
fn pane_front_ok(owner: isize) -> bool {
    foreground_matches(owner) || foreground_is_explorer()
}

#[cfg(not(windows))]
fn pane_front_ok(_owner: isize) -> bool {
    false
}

#[cfg(windows)]
fn pane_dock_impl(child: isize, owner: isize) -> PaneDock {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsWindow,
    };
    let mut rect = (0, 0, 0, 0);
    let mut scale = 1.0f32;
    let mut visible = false;
    // `--pane-demo x,y,WxH`：直接把窗格矩形钉到指定物理位置，
    // 用来在副屏（不同 DPI）复现资源管理器预览窗格的真实渲染。
    if let Some(fixed) = probe_pane_rect() {
        return PaneDock {
            child,
            owner,
            rect: fixed,
            scale: 1.0,
            visible: true,
        };
    }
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
                // 不把 IsWindowVisible(child) 当硬条件：Explorer 的托管宿主常
                // 是隐藏窗，子窗口 IsWindowVisible 会随父链恒为 false；也不要求
                // owner 前台匹配：窗格非置顶、插在 Explorer 正上方，失焦时会被
                // 其他窗口自然遮挡，而不是隐藏后露出底层留白。
                visible = !IsIconic(o).as_bool() && w >= 40 && hh >= 40;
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

#[cfg(windows)]
fn pane_dock(child: isize, owner: isize) -> PaneDock {
    pane_dock_impl(child, owner)
}

#[cfg(not(windows))]
fn pane_dock_impl(child: isize, owner: isize) -> PaneDock {
    PaneDock {
        child,
        owner,
        rect: (100, 100, 400, 300),
        scale: 1.0,
        visible: true,
    }
}

#[cfg(not(windows))]
fn pane_dock(child: isize, owner: isize) -> PaneDock {
    pane_dock_impl(child, owner)
}

fn close_if_current(gen: u64) {
    if SPACE_GEN
        .compare_exchange(gen, gen + 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        SPACE_ACTIVE.store(false, Ordering::SeqCst);
        crate::keyboard_hook::set_space_preview_open(false);
        send(SpacePreviewMsg::Hide);
    }
}

fn spawn_watcher(gen: u64, frame: isize) {
    let _ = std::thread::Builder::new()
        .name("clipx-space-watch".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(90));
            if SPACE_GEN.load(Ordering::SeqCst) != gen {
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

/// 窗格跟随线程：25ms 检查子窗口是否仍存在/所属 Explorer 是否最小化、
/// 屏幕矩形与 DPI 是否变化，变化时立即通知 GPUI；另外每 2 拍（≈50ms）心跳
/// 复报一次几何，让 GPUI 侧比对窗口实际矩形与 z-order 做自愈
/// （跨屏 DPI 切换时系统会用 DPICHANGED 建议矩形把窗口改小，心跳负责尽快钉回）。
/// Explorer 重新回到前台时额外通知 GPUI 把非置顶窗格插回 Explorer 正上方。
fn spawn_pane_watcher(gen: u64, child: isize, owner: isize) {
    let _ = std::thread::Builder::new()
        .name("clipx-pane-watch".into())
        .spawn(move || {
            let mut last: Option<(bool, (i32, i32, i32, i32), f32)> = None;
            // 心跳复报计数：每 2 拍（≈50ms）即使几何没变也重发一次 PanePlace，
            // GPUI 侧据此比对窗口实际矩形 / z-order 并自愈（落位被钳制、被顶掉时重新贴齐）。
            let mut beat: u32 = 0;
            #[cfg(windows)]
            let mut last_front = true;
            loop {
                if PANE_GEN.load(Ordering::SeqCst) != gen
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
                            PANE_GEN.fetch_add(1, Ordering::SeqCst);
                            send_pane(SpacePreviewMsg::PaneHide { child });
                        }
                        break;
                    }
                    let dock = pane_dock_impl(child, owner);
                    let cur = (dock.visible, dock.rect, dock.scale);
                    let changed = match last {
                        None => true,
                        Some((v, r, s)) => {
                            v != cur.0 || r != cur.1 || (s - cur.2).abs() > 0.001
                        }
                    };
                    let heartbeat = last.is_some() && beat % 2 == 0;
                    beat = beat.wrapping_add(1);
                    if changed || heartbeat {
                        last = Some(cur);
                        send_pane(SpacePreviewMsg::PanePlace {
                            gen,
                            visible: dock.visible,
                            rect: dock.rect,
                            scale: dock.scale,
                        });
                    }
                    let front = pane_front_ok(owner);
                    if front && !last_front {
                        send_pane(SpacePreviewMsg::PaneRaise { gen });
                    }
                    last_front = front;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn dummy_hwnd() -> isize {
        #[cfg(windows)]
        {
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow().0 as isize }
        }
        #[cfg(not(windows))]
        {
            111
        }
    }

    fn recv_until<F: Fn(&SpacePreviewMsg) -> bool>(
        rx: &mpsc::Receiver<SpacePreviewMsg>,
        pred: F,
    ) -> Option<SpacePreviewMsg> {
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(msg) => {
                    if pred(&msg) {
                        return Some(msg);
                    }
                }
                Err(_) => continue,
            }
        }
        None
    }

    /// 空格预览与资源管理器窗格预览必须走独立通道、独立代际：
    /// 打开空格预览/关闭空格预览都不能清掉或取消右侧窗格。
    #[test]
    fn space_and_pane_preview_use_independent_channels() {
        let (stx, srx) = mpsc::channel();
        let (ptx, prx) = mpsc::channel();
        install_gpui_sender(stx);
        install_pane_gpui_sender(ptx);
        SPACE_ACTIVE.store(false, Ordering::SeqCst);
        PANE_CHILD.store(0, Ordering::SeqCst);
        if let Ok(mut g) = ACTIVE_PANE.lock() {
            *g = None;
        }

        let child = dummy_hwnd();
        let owner = child;
        open_pane("C:\\fake\\pane.xlsx".into(), child, owner, SpaceStyle::default());
        let pane_frame = recv_until(&prx, |m| matches!(m, SpacePreviewMsg::Frame(_)));
        let pane_gen = match pane_frame {
            Some(SpacePreviewMsg::Frame(f)) => {
                assert!(f.pane.is_some(), "窗格帧必须携带 PaneDock");
                f.gen
            }
            _ => panic!("窗格通道未收到 Frame"),
        };
        assert!(srx.try_recv().is_err(), "窗格帧不应进入空格通道");
        assert_eq!(PANE_CHILD.load(Ordering::SeqCst), child);

        // 打开空格预览：只走空格通道，不得改窗格代际或清掉窗格 child。
        open("C:\\fake\\space.xlsx".into(), 333, SpaceStyle::default());
        let space_frame = recv_until(&srx, |m| matches!(m, SpacePreviewMsg::Frame(_)));
        match space_frame {
            Some(SpacePreviewMsg::Frame(f)) => {
                assert!(f.pane.is_none(), "空格帧不应带 PaneDock");
                assert_eq!(f.frame, 333);
            }
            _ => panic!("空格通道未收到 Frame"),
        }
        assert_eq!(PANE_CHILD.load(Ordering::SeqCst), child);
        assert_eq!(PANE_GEN.load(Ordering::SeqCst), pane_gen);
        // 窗格通道仍会收到自身加载完成帧（Frame + PaneDock，同一 pane_gen）与定位心跳；
        // 但绝不能收到空格帧、Hide 或 PaneHide。
        let pane_owned_or_place = |msg: &SpacePreviewMsg| match msg {
            SpacePreviewMsg::PanePlace { .. } | SpacePreviewMsg::PaneRaise { .. } => true,
            SpacePreviewMsg::Frame(f) => f.pane.is_some() && f.gen == pane_gen,
            _ => false,
        };
        while let Ok(msg) = prx.try_recv() {
            assert!(
                pane_owned_or_place(&msg),
                "空格预览打开时窗格通道收到意外消息"
            );
        }

        // 关闭空格预览：只发空格 Hide，窗格状态与通道不受影响。
        disable();
        let space_hide = recv_until(&srx, |m| matches!(m, SpacePreviewMsg::Hide));
        assert!(space_hide.is_some(), "关闭空格预览应发送空格通道 Hide");
        assert_eq!(PANE_CHILD.load(Ordering::SeqCst), child);
        assert_eq!(PANE_GEN.load(Ordering::SeqCst), pane_gen);
        while let Ok(msg) = prx.try_recv() {
            assert!(
                pane_owned_or_place(&msg),
                "关闭空格预览不应隐藏窗格"
            );
        }

        // 只有窗格自身被卸载/关闭时才隐藏窗格窗口。
        hide_pane(child);
        let pane_hide = recv_until(&prx, |m| matches!(m, SpacePreviewMsg::PaneHide { .. }));
        assert!(matches!(pane_hide, Some(SpacePreviewMsg::PaneHide { child: c }) if c == child));
        assert_eq!(PANE_CHILD.load(Ordering::SeqCst), 0);

        // 清理全局状态，避免影响同进程其它测试。
        SPACE_GEN.fetch_add(1, Ordering::SeqCst);
        PANE_GEN.fetch_add(1, Ordering::SeqCst);
        SPACE_ACTIVE.store(false, Ordering::SeqCst);
        if let Ok(mut g) = ACTIVE_PANE.lock() {
            *g = None;
        }
        *GPUI_TX.lock().unwrap() = None;
        *PANE_TX.lock().unwrap() = None;
    }
}