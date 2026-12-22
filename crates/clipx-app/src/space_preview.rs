//! 资源管理器空格快速预览（Quick Look 式独立浮窗）的状态与数据通道。
//!
//! - 钩子捕获资源管理器文件列表里的裸 Space / Esc → `KeyEvt::SpacePreviewOpen/Close`；
//! - 逻辑层读取当前资源管理器选中文件首个路径，调用这里 `open()`；
//! - 后台加载线程把文件解析成统一预览帧（图片 / 富文档 / PDF / 纯文本），
//!   通过独立 channel 发给 GPUI 的 `PreviewFloat`（space 模式）；
//! - 监听线程在前台离开目标资源管理器、焦点落入编辑框或窗口最小化时自动关闭。

use std::sync::atomic::{AtomicU64, Ordering};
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
}

pub enum SpacePreviewMsg {
    Frame(Box<SpaceFrame>),
    Hide,
}

static GPUI_TX: Mutex<Option<mpsc::Sender<SpacePreviewMsg>>> = Mutex::new(None);
static CURRENT_GEN: AtomicU64 = AtomicU64::new(0);
static LOADER_TX: OnceLock<Mutex<mpsc::Sender<LoadReq>>> = OnceLock::new();

struct LoadReq {
    gen: u64,
    path: String,
    frame: isize,
    style: SpaceStyle,
}

pub fn install_gpui_sender(tx: mpsc::Sender<SpacePreviewMsg>) {
    *GPUI_TX.lock().unwrap() = Some(tx);
}

fn send(msg: SpacePreviewMsg) {
    if let Some(tx) = GPUI_TX.lock().unwrap().as_ref() {
        let _ = tx.send(msg);
    }
}

fn sync_frame(
    gen: u64,
    path: String,
    frame: isize,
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
                    send(sync_frame(
                        req.gen,
                        req.path,
                        req.frame,
                        &req.style,
                        false,
                        p.info,
                        p.text,
                        p.mono,
                        p.image,
                        p.doc,
                        p.doc_path,
                    ));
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
    let gen = CURRENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    crate::keyboard_hook::set_space_preview_open(true);
    // 立即出一帧加载占位，浮窗先出现，避免大文档等待感。
    send(sync_frame(
        gen,
        path.clone(),
        frame,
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
            frame,
            style,
        });
    }
    spawn_watcher(gen, frame);
}

/// 关闭当前空格预览（幂等）。
pub fn disable() {
    CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
    crate::keyboard_hook::set_space_preview_open(false);
    send(SpacePreviewMsg::Hide);
}

fn close_if_current(gen: u64) {
    if CURRENT_GEN
        .compare_exchange(gen, gen + 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        crate::keyboard_hook::set_space_preview_open(false);
        send(SpacePreviewMsg::Hide);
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