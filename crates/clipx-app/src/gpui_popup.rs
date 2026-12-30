//! GPUI 主弹窗。
//!
//! 逻辑线程照旧产出 [logic::PopupMsg]。这边只负责画，把点击和滚动变回 [logic::AppEvt]。
//! 键盘仍走全局钩子：搜索框是显示，不是第二个输入源。
//! 编辑文本 / 短语时钩子放行，窗口去掉不激活样式后由 GPUI 输入框接 IME。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::i18n::{f1, f2, t, tf};

/// 窗口滑入动画的代次。每次 Show / Hide 都 +1，后台动画线程发现代次变了就退出，
/// 避免快速连按 Alt+` 时上一轮动画还在挪已经隐藏的窗口。
static SLIDE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 最近一次弹窗主题；legacy 亚克力着色用。
static ACRYLIC_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 液态玻璃材质：略抬透明、加大圆角观感（Accent tint 更薄）。
static ACRYLIC_GLASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 资源管理器预览窗格的材质状态：与主弹窗/空格预览分开记账，避免两个窗口
/// 同时存在时互相覆盖对方的 tint；窗格同样跟随全局 Acrylic/Glass 设置。
static PANE_ACRYLIC_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PANE_ACRYLIC_GLASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 呼出时整窗从目标位置下方滑入的距离（逻辑像素，再按锚点屏 DPI 换算），
/// 对齐 Win11 剪贴板那种「从下滑出」的观感。
const SLIDE_IN_PX: f32 = 48.0;
const SLIDE_IN_MS: f32 = 220.0;
/// 复制飞入动画时长（秒）。跟随 vsync 排帧，60Hz 约 11 帧、144Hz 约 26 帧。
const INSERT_FLY_SECS: f32 = 0.18;
/// 呼出入场时长（秒）。内容淡入 + 微升，不再逐帧移动窗口。
const INTRO_SECS: f32 = 0.16;
/// 入场时卡片下移的起点距离（逻辑像素），随后上浮到位。
/// 别调太大：偏移期间会在上沿露出一条底色带。
const INTRO_RISE: f32 = 6.0;
/// 滚轮/触控板停顿这么久（ms）后，把列表吸附到最近的整条目。
const LIST_SNAP_SETTLE_MS: u64 = 90;
/// 吸附补间时长（ms）。距离通常不到一行，太快像跳、太慢肉。
const LIST_SNAP_ANIM_MS: u64 = 150;
/// 鼠标点选后这么久（ms）内不做键盘式 reveal 对齐；选中一旦被键盘改走会立即解除。
const POINTER_FOLLOW_MS: u64 = 700;
/// 鼠标滚轮事件间隔超过该值视为一次新的滚动手势，重新以当前位置建立整行基准。
const NOTCH_FRESH_MS: u64 = 220;

/// 列表整行吸附补间：offset.y 从 from_y 缓动到 to_y（均为负值）。
#[derive(Clone, Copy)]
struct ListSnapTween {
    from_y: f32,
    to_y: f32,
    started: std::time::Instant,
}

/// 鼠标刻度滚轮的「按条目」量化状态。
/// GPUI 按系统文本行高换算滚轮（本机 3 行/格 ≈ 78px），与列表条目高（56px）
/// 不成整数倍，直接像素滚动会停在半行并在吸附时反向修正。这里自行累积条目余量、
/// 只在凑整时推进目标，并在同一事件帧撤销内置像素位移，保证滚动方向单调、不回拉。
#[derive(Clone, Copy)]
struct NotchWheel {
    /// 量化目标滚动距离（正值，pitch 整数倍；到达列表两端时可为边界值）。
    target_y: f32,
    /// 最近一帧由我们写入的 offset.y（负值），用于撤销 GPUI 内置像素滚动。
    rendered_y: f32,
    /// 尚未凑整的条目余量（带符号，跨刻度累积以保留系统滚轮速度）。
    rem_items: f32,
    last_at: std::time::Instant,
}

/// 滚动手感诊断：仅 CLIPX_DEBUG 时写 Data/scroll_debug.log。
fn scroll_trace(msg: &str) {
    if std::env::var("CLIPX_DEBUG").is_ok() {
        crate::win_popup::append_debug_log("scroll_debug.log", msg);
    }
}

use anyhow::Context as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::logic::{self, AppEvt, PopupFrame, PopupMsg, PopupRow};
use xdoc_gpui::{
    render_docx_block, render_md_block, render_pptx_slide, render_sheet_progressive, DocTheme,
    ImageProvider, ImageState, SelectableStyledText,
};

/// 一帧的配色。和 settings_win::palette 同源：基色对齐 WPF，选中/悬停按
/// 「模式主色 × 窗口底色」混出来（浅 5:20 / 10:15，深 7:18 / 12:13）。
/// 以前这里写死深色，浅色主题下文字会直接隐形，模式色也跟不上。
#[derive(Clone, Copy)]
pub(crate) struct Pal {
    pub(crate) dark: bool,
    /// 液态玻璃：更大圆角 + 更强高光。全局材质轴，各浮层共用。
    pub(crate) glass: bool,
    /// 模式主色：普通用可配置主题色 / FIFO 蓝 / LIFO 琥珀（与托盘图标同源）。
    pub(crate) mode: u32,
    mode_hover: u32,
    /// 选中条、序号这类落在主色上的亮色。浅色下用主色本身，深色用托盘浅条色。
    pub(crate) accent_ink: u32,
    pub(crate) card: u32,
    pub(crate) surface: u32,
    pub(crate) text: u32,
    pub(crate) secondary: u32,
    pub(crate) muted: u32,
    pub(crate) border: u32,
    pub(crate) separator: u32,
    hover: u32,
    pub(crate) selected: u32,
    pub(crate) highlight: u32,
    highlight_on_fill: u32,
    pub(crate) danger: u32,
    preview_bg: u32,
}

fn mix_hex(fg: u32, bg: u32, w_fg: u32, w_bg: u32) -> u32 {
    let d = (w_fg + w_bg) as u32;
    let ch = |shift: u32| {
        let f = (fg >> shift) & 0xFF;
        let b = (bg >> shift) & 0xFF;
        ((f * w_fg + b * w_bg) / d) << shift
    };
    ch(16) | ch(8) | ch(0)
}

fn darken_hex(hex: u32, pct: u32) -> u32 {
    let ch = |shift: u32| (((hex >> shift) & 0xFF) * pct / 100) << shift;
    ch(16) | ch(8) | ch(0)
}

impl Pal {
    pub(crate) fn new(dark: bool, mode: &str, accent: u32, glass: bool) -> Self {
        // 对齐 OpenDesign：浅色 #14171B/#49525C，深色 #EEF2F6/#B7C1CB；
        // 选中不再整行灌满主色，而是近白/近深卡面 + 左侧 accent 条。
        let accent = accent & 0x00FF_FFFF;
        let (mode_main, mode_bar) = match mode {
            "Fifo" => (0x2563EB, 0xBFDBFE),
            "Lifo" => (0xCA8A04, 0xFEF08A),
            _ => (accent, mix_hex(0xFFFFFF, accent, 14, 6)),
        };
        let (card, hover, selected) = if dark {
            (
                0x1A1D22,
                mix_hex(mode_main, 0x1A1D22, 5, 20),
                mix_hex(0xFFFFFF, 0x1A1D22, 4, 22),
            )
        } else {
            (
                0xFCFDFE,
                mix_hex(mode_main, 0xFCFDFE, 3, 22),
                mix_hex(0xFFFFFF, 0xF0F4F8, 18, 6),
            )
        };
        Self {
            dark,
            glass,
            mode: mode_main,
            mode_hover: darken_hex(mode_main, 82),
            accent_ink: if dark { mode_bar } else { mode_main },
            card,
            surface: if dark { 0x22262C } else { 0xF0F4F8 },
            text: if dark { 0xEEF2F6 } else { 0x14171B },
            secondary: if dark { 0xB7C1CB } else { 0x49525C },
            // 比原先略提对比，透底时时间/序号不至于洗掉。
            muted: if dark { 0xA8B2BC } else { 0x55606B },
            border: if dark { 0x3A414A } else { 0xD5DCE4 },
            separator: if dark { 0x2E343C } else { 0xE3E8EE },
            hover,
            selected,
            highlight: if dark { 0xFFD866 } else { 0x8A5A00 },
            highlight_on_fill: if dark { 0xFFE9A8 } else { 0x5C3A00 },
            danger: if dark { 0xF48771 } else { 0xD20F39 },
            preview_bg: if dark { 0x12151A } else { 0xFFFFFF },
        }
    }

    fn radius_panel(&self) -> f32 {
        // 必须和 DWM 的窗口圆角一致（DWMWCP_ROUND 在 100% 缩放下是 8px）。
        // 卡片圆角更大时，外层的系统圆弧和内层的卡片弧会同时露出来，
        // 视觉上就是「边缘有两层圆角」。
        8.0
    }

    fn radius_row(&self) -> f32 {
        if self.glass { 12.0 } else { 10.0 }
    }
}

struct ClearRoot;

impl Render for ClearRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl gpui_kit::base::RootPlugin for ClearRoot {
    // 注意：prepare 在 Root 每次渲染都会跑。这里不能调 `clear_window_fill`——
    // 它走 `Theme::update`，内部无条件 `cx.refresh_windows()`，会把窗口标脏，
    // 下一帧 Root 再跑 prepare → 无限重绘（窗口可见时整条 UI 线程被 65fps 画帧占满，
    // 第一次点击要排在消息队列后面等几百毫秒）。主题底色只在启动与 Theme::change
    // 之后清一次即可，见 run_loop 与 apply() 的 Frame 分支。
    fn prepare(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, cx: &mut App) {
        use gpui_kit::{Refineable as _, Styled as _};
        // 必须盖过 WindowState 的 tokens.background。它在我们前面注册，
        // 后注册的插件后 refine，这一下才是最终根底。
        let _ = cx;
        surface
            .style()
            .refine(&StyleRefinement::default().bg(transparent_black()));
    }
}

/// 右侧独立预览浮层逻辑宽，对齐设计稿 ~344，略放宽一点给代码行号。
const PREVIEW_FLOAT_W: f32 = 360.0;
const PREVIEW_FLOAT_W_MIN: f32 = 280.0;
const PREVIEW_FLOAT_W_MAX: f32 = 720.0;
/// 主窗拖动时读这个，跟预览当前逻辑宽同步（用户拖宽/内容自适应都会写）。
static PREVIEW_LOGICAL_W: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(PREVIEW_FLOAT_W.to_bits());
/// 主窗与预览之间的物理像素缝（再按 DPI 也差不多这个量级，肉眼是一条空气缝）。
const PREVIEW_GAP_PX: i32 = 10;
/// 预览宽度补间时长（毫秒）。对齐 OD 稿预览滑入 190ms 一档。
const PREVIEW_WIDTH_ANIM_MS: u64 = 190;

/// 延后到 GPUI update 之外执行的 Win32 窗操作。
#[derive(Clone)]
enum HwndOp {
    Place {
        raw: isize,
        w: f32,
        h: f32,
        x: i32,
        y: i32,
    },
    Resize {
        raw: isize,
        w: f32,
        h: f32,
    },
    Show {
        raw: isize,
    },
    /// 资源管理器预览窗格浮窗：显示时不置顶、不激活，插入所属 Explorer 正上方。
    ShowPane {
        raw: isize,
        owner: isize,
    },
    /// Explorer 回到前台：把非置顶窗格重新插回所属 Explorer 正上方。
    RaisePane {
        raw: isize,
        owner: isize,
    },
    /// 呼出：先落到目标下方一截、显示，再逐帧上滑到位。整窗连亚克力一起动。
    #[allow(dead_code)]
    SlideIn {
        raw: isize,
    },
    Hide {
        raw: isize,
    },
    /// 主窗未激活时（焦点在预览浮层）也强制 present 列表脏区。
    Invalidate {
        raw: isize,
    },
    PlacePreview {
        main: isize,
        preview: isize,
        w: f32,
        h: f32,
    },
    /// 空格预览浮窗：按物理像素矩形直接置顶落位（不依赖主弹窗，不抢焦点）。
    PlaceSpace {
        raw: isize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    /// 预览窗格浮窗落位：仅移动/缩放，并把普通（非置顶）窗格插到 owner 正上方。
    PlacePane {
        raw: isize,
        owner: isize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
}

// ---------------- 帧率探针 ----------------
// CLIPX_FPS=1 时每秒往 Data/fps.log 写一行真实帧间隔统计。
// 用来看「上限是不是刷新率」以及哪一段在掉帧；默认零开销（一次 OnceLock 后只读 bool）。
static FPS_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static FPS_ACC: std::sync::Mutex<Option<FpsAcc>> = std::sync::Mutex::new(None);

struct FpsAcc {
    last: std::time::Instant,
    since: std::time::Instant,
    frames: u32,
    sum_ms: f64,
    max_ms: f64,
    slow: u32,
    tags: String,
}

fn fps_tick(tag: &str) {
    let on = *FPS_ENABLED
        .get_or_init(|| std::env::var("CLIPX_FPS").ok().as_deref() == Some("1"));
    if !on {
        return;
    }
    let now = std::time::Instant::now();
    let mut guard = match FPS_ACC.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    match guard.as_mut() {
        Some(acc) => {
            let dt = now.duration_since(acc.last).as_secs_f64() * 1000.0;
            acc.last = now;
            acc.frames += 1;
            acc.sum_ms += dt;
            if dt > acc.max_ms {
                acc.max_ms = dt;
            }
            if dt > 20.0 {
                acc.slow += 1;
            }
            if !acc.tags.contains(tag) {
                acc.tags.push_str(tag);
                acc.tags.push(',');
            }
            let span = now.duration_since(acc.since).as_secs_f64();
            // 0.5s 一档：呼出/预览这类短会话常常不到 1 秒，按 1 秒汇总会什么都不落。
            if span >= 0.5 {
                let avg = acc.sum_ms / acc.frames.max(1) as f64;
                crate::win_popup::write_data_log(
                    "fps.log",
                    &format!(
                        "fps={:.1} frames={} avg={:.1}ms max={:.1}ms slow>20ms={} tags={}",
                        acc.frames as f64 / span,
                        acc.frames,
                        avg,
                        acc.max_ms,
                        acc.slow,
                        acc.tags.trim_end_matches(',')
                    ),
                );
                *acc = FpsAcc {
                    last: now,
                    since: now,
                    frames: 0,
                    sum_ms: 0.0,
                    max_ms: 0.0,
                    slow: 0,
                    tags: String::new(),
                };
            }
        }
        None => {
            *guard = Some(FpsAcc {
                last: now,
                since: now,
                frames: 0,
                sum_ms: 0.0,
                max_ms: 0.0,
                slow: 0,
                tags: String::new(),
            });
        }
    }
}

/// OCR 拖选诊断：把窗口坐标→归一化坐标的换算、命中的字、最终高亮带都记下来。
/// 只在 CLIPX_FPS=1 时写 Data/fps.log，生产路径零开销。
fn note_hit(
    phase: &str,
    mouse: (f32, f32, f32, f32, f32, f32, f32, f32),
    geom: (f32, f32, f32, f32),
    words: &[logic::OcrFlatWord],
    idx: Option<usize>,
    range: Option<(usize, Vec<[f32; 4]>)>,
) {
    let on = *FPS_ENABLED
        .get_or_init(|| std::env::var("CLIPX_FPS").ok().as_deref() == Some("1"));
    if !on {
        return;
    }
    let (mx, my, nx, ny, vx, vy, vw, vh) = mouse;
    let (ox, oy, cw, ch) = geom;
    let mut line = format!(
        "hit {phase} mouse=({mx:.1},{my:.1}) n=({nx:.4},{ny:.4}) view=({vx:.1},{vy:.1},{vw:.1}x{vh:.1}) geom=({ox:.1},{oy:.1},{cw:.1},{ch:.1})"
    );
    if let Some(i) = idx {
        if let Some(w) = words.get(i) {
            line.push_str(&format!(
                " idx={i} text={:?} box=({:.4},{:.4},{:.4},{:.4}) line={}",
                w.text, w.x, w.y, w.w, w.h, w.line
            ));
        }
    }
    if let Some((b, runs)) = range {
        line.push_str(&format!(" range=..{b}"));
        for r in runs.iter().take(4) {
            line.push_str(&format!(
                " run=({:.4},{:.4},{:.4},{:.4})",
                r[0], r[1], r[2], r[3]
            ));
        }
    }
    crate::win_popup::write_data_log("fps.log", &line);
}

/// 关键生命周期事件（显示/隐藏/尺寸变更），CLIPX_FPS=1 时落盘。
fn note_event(label: &str) {
    let on = *FPS_ENABLED
        .get_or_init(|| std::env::var("CLIPX_FPS").ok().as_deref() == Some("1"));
    if on {
        crate::win_popup::write_data_log("fps.log", &format!("event {label}"));
    }
}

/// 记录一段可能卡 UI 的同步工作（>20ms 才写日志）。CLIPX_FPS=1 时开启。
fn slow_span(label: &str, started: std::time::Instant) {
    let on = *FPS_ENABLED
        .get_or_init(|| std::env::var("CLIPX_FPS").ok().as_deref() == Some("1"));
    if !on {
        return;
    }
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    if ms >= 20.0 {
        crate::win_popup::write_data_log("fps.log", &format!("slow {label} {ms:.1}ms"));
    }
}

/// 当前可见的空格预览窗口句柄（仅空格模式，不含窗格窗口）：窗格更新置顶时
/// 用它把空格浮窗重新抬回最上层，避免空格预览被右侧窗格遮住。
static SPACE_PREVIEW_HWND: std::sync::atomic::AtomicIsize =
    std::sync::atomic::AtomicIsize::new(0);

/// 诊断用：当前空格浮窗的 HWND（`--space-demo` 打印，外部据此精确抓图）。
pub fn space_preview_hwnd() -> isize {
    SPACE_PREVIEW_HWND.load(std::sync::atomic::Ordering::SeqCst)
}

/// 空格浮窗逻辑尺寸诊断日志的限流计数（只在 CLIPX_DEBUG 下用）。
static HEAL_LOG_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 窗格落位诊断日志的限流计数（只在 CLIPX_DEBUG 下用）。
static PRESENT_LOG_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn raise_space_preview_above_pane() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        };
        let raw = SPACE_PREVIEW_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if raw != 0 {
            let h = HWND(raw as *mut std::ffi::c_void);
            if IsWindowVisible(h).as_bool() {
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn run_hwnd_ops(ops: Vec<HwndOp>) {
    for op in ops {
        let started = std::time::Instant::now();
        let label = match &op {
            HwndOp::Place { .. } => "hwnd.place",
            HwndOp::Resize { .. } => "hwnd.resize",
            HwndOp::Show { .. } => "hwnd.show",
            HwndOp::SlideIn { .. } => "hwnd.slide",
            HwndOp::Hide { .. } => "hwnd.hide",
            HwndOp::Invalidate { .. } => "hwnd.invalidate",
            HwndOp::PlacePreview { .. } => "hwnd.place_preview",
            HwndOp::PlaceSpace { .. } => "hwnd.place_space",
            HwndOp::PlacePane { .. } => "hwnd.place_pane",
            HwndOp::ShowPane { .. } => "hwnd.show_pane",
            HwndOp::RaisePane { .. } => "hwnd.raise_pane",
        };
        // 显隐类操作留诊断（只在 CLIPX_DEBUG 下写盘）：句柄对不上/隐藏无效时,
        // 「点外部不关窗」只能从这里看出到底动了哪个 HWND。
        let raw_of = |op: &HwndOp| match op {
            HwndOp::Show { raw }
            | HwndOp::ShowPane { raw, .. }
            | HwndOp::RaisePane { raw, .. }
            | HwndOp::SlideIn { raw }
            | HwndOp::Hide { raw } => Some(*raw),
            _ => None,
        };
        let op_raw = raw_of(&op);
        if let Some(raw) = op_raw {
            crate::win_popup::append_debug_log(
                "hwnd_ops.log",
                &format!("{label} before {}", crate::win_popup::hwnd_summary(raw)),
            );
        }
        match op {
            HwndOp::Place { raw, w, h, x, y } => {
                crate::win_popup::place_hwnd(raw, w, h, x, y);
            }
            HwndOp::Resize { raw, w, h } => {
                crate::win_popup::resize_hwnd(raw, w, h);
            }
            HwndOp::Show { raw } => show_hwnd_raw(raw),
            HwndOp::ShowPane { raw, owner } => show_pane_hwnd_raw(raw, owner),
            HwndOp::RaisePane { raw, owner } => raise_pane_hwnd(raw, owner),
            HwndOp::SlideIn { raw } => slide_in_hwnd(raw),
            HwndOp::Hide { raw } => hide_hwnd_raw(raw),
            HwndOp::Invalidate { raw } => invalidate_hwnd_raw(raw),
            HwndOp::PlacePreview {
                main,
                preview,
                w,
                h,
            } => place_preview_beside(main, preview, w, h),
            HwndOp::PlaceSpace { raw, x, y, w, h } => place_space_hwnd(raw, x, y, w, h),
            HwndOp::PlacePane {
                raw,
                owner,
                x,
                y,
                w,
                h,
            } => place_pane_hwnd(raw, owner, x, y, w, h),
        }
        if let Some(raw) = op_raw {
            crate::win_popup::append_debug_log(
                "hwnd_ops.log",
                &format!("{label} after {}", crate::win_popup::hwnd_summary(raw)),
            );
        }
        slow_span(label, started);
    }
}

/// macOS：AppKit/GPUI 必须在主线程创建平台；`start` 只装通道，
/// 真正的事件循环由 [`run_on_main`] 在 main 完成其它启动后再阻塞跑。
#[cfg(target_os = "macos")]
struct PendingGpui {
    rx: mpsc::Receiver<PopupMsg>,
    trx: mpsc::Receiver<logic::ToastMsg>,
    frx: mpsc::Receiver<crate::filejump::FjMsg>,
    qrx: mpsc::Receiver<crate::explorer_quickfind::QfMsg>,
    irx: mpsc::Receiver<crate::inline::InlineMsg>,
    krx: mpsc::Receiver<crate::vault_key::VaultKeyMsg>,
    vrx: mpsc::Receiver<crate::vault_fill::FillMsg>,
    hrx: mpsc::Receiver<crate::queue_hud::QueueHudMsg>,
    sprx: mpsc::Receiver<crate::space_preview::SpacePreviewMsg>,
    /// 资源管理器预览窗格专用 PreviewFloat 通道（与空格预览分开，可同时显示）。
    pprx: mpsc::Receiver<crate::space_preview::SpacePreviewMsg>,
    srx: mpsc::Receiver<crate::plugin_win::SettingsMsg>,
    drx: mpsc::Receiver<crate::vault_dialog::DialogMsg>,
    /// 新手引导窗通道（首次安装 / 升级后的分步导览）。
    orx: mpsc::Receiver<crate::onboarding::OnboardingMsg>,
    evt_tx: mpsc::Sender<AppEvt>,
}

#[cfg(target_os = "macos")]
static PENDING_GPUI: std::sync::OnceLock<std::sync::Mutex<Option<PendingGpui>>> =
    std::sync::OnceLock::new();

pub fn start(evt_tx: mpsc::Sender<AppEvt>) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel();
    // 提示条走独立通道：它和主弹窗的显隐完全解耦，互不阻塞。
    let (ttx, trx) = mpsc::channel();
    let _ = logic::install_toast_sender(ttx);
    // FileJump 浮层：独立通道（切换/过滤/重排与主弹窗完全解耦）。
    let (ftx, frx) = mpsc::channel();
    let _ = crate::filejump::install_fj_sender(ftx);
    // 快速查找浮层：独立通道（会话/查询/高度变化不影响主弹窗）。
    let (qtx, qrx) = mpsc::channel();
    let _ = crate::explorer_quickfind::install_qf_sender(qtx);
    // 行内补全小窗：独立通道。
    let (itx, irx) = mpsc::channel();
    let _ = crate::inline::install_inline_sender(itx);
    // 密码库行内钥匙：独立通道。
    let (ktx, krx) = mpsc::channel();
    let _ = crate::vault_key::install_sender(ktx);
    // 账号填充下拉：独立通道。
    let (vtx, vrx) = mpsc::channel();
    let _ = crate::vault_fill::install_sender(vtx);
    // 队列 HUD：独立通道（与行内补全同槽位、互斥，但窗口各开一个）。
    let (htx, hrx) = mpsc::channel();
    let _ = crate::queue_hud::install_queue_hud_sender(htx);
    // 空格快速预览：独立通道（资源管理器 Quick Look 浮窗，复用 PreviewFloat）。
    let (sptx, sprx) = mpsc::channel();
    crate::space_preview::install_gpui_sender(sptx);
    // 资源管理器预览窗格：独立通道 + 独立 PreviewFloat 窗口，与空格预览可同时存在。
    let (pptx, pprx) = mpsc::channel();
    crate::space_preview::install_pane_gpui_sender(pptx);
    // 统一设置窗：独立通道。
    let (stx, srx) = mpsc::channel();
    let _ = crate::plugin_win::install_sender(stx);
    // 登录/解锁弹窗：独立通道。
    let (dtx, drx) = mpsc::channel();
    let _ = crate::vault_dialog::install_sender(dtx);
    // 新手引导窗：独立通道（首次安装 / 升级后的分步引导）。
    let (otx, orx) = mpsc::channel();
    let _ = crate::onboarding::install_sender(otx);
    if !logic::install_popup_sender(tx) {
        anyhow::bail!("弹窗通道已经装过");
    }
    #[cfg(target_os = "macos")]
    {
        let slot = PENDING_GPUI.get_or_init(|| std::sync::Mutex::new(None));
        *slot.lock().expect("PENDING_GPUI lock") = Some(PendingGpui {
            rx,
            trx,
            frx,
            qrx,
            irx,
            krx,
            vrx,
            hrx,
            sprx,
            pprx,
            srx,
            drx,
            orx,
            evt_tx,
        });
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::thread::Builder::new()
            .name("clipx-gpui".into())
            .spawn(move || {
                run_loop(
                    rx, trx, frx, qrx, irx, krx, vrx, hrx, sprx, pprx, srx, drx, orx, evt_tx,
                )
            })
            .context("GPUI 线程启动失败")?;
        Ok(())
    }
}

/// macOS：在主线程阻塞跑 GPUI 事件循环（须在 `start` 之后、其它启动步骤完成之后调用）。
#[cfg(target_os = "macos")]
pub fn run_on_main() {
    let pending = PENDING_GPUI
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|mut g| g.take());
    if let Some(p) = pending {
        run_loop(
            p.rx, p.trx, p.frx, p.qrx, p.irx, p.krx, p.vrx, p.hrx, p.sprx, p.pprx, p.srx,
            p.drx, p.orx, p.evt_tx,
        );
    }
}

fn run_loop(
    rx: mpsc::Receiver<PopupMsg>,
    trx: mpsc::Receiver<logic::ToastMsg>,
    frx: mpsc::Receiver<crate::filejump::FjMsg>,
    qrx: mpsc::Receiver<crate::explorer_quickfind::QfMsg>,
    irx: mpsc::Receiver<crate::inline::InlineMsg>,
    krx: mpsc::Receiver<crate::vault_key::VaultKeyMsg>,
    vrx: mpsc::Receiver<crate::vault_fill::FillMsg>,
    hrx: mpsc::Receiver<crate::queue_hud::QueueHudMsg>,
    sprx: mpsc::Receiver<crate::space_preview::SpacePreviewMsg>,
    pprx: mpsc::Receiver<crate::space_preview::SpacePreviewMsg>,
    srx: mpsc::Receiver<crate::plugin_win::SettingsMsg>,
    drx: mpsc::Receiver<crate::vault_dialog::DialogMsg>,
    orx: mpsc::Receiver<crate::onboarding::OnboardingMsg>,
    evt_tx: mpsc::Sender<AppEvt>,
) {
    let incoming = Arc::new(Mutex::new(rx));
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // macOS：菜单栏状态项（无 Win 托盘）；须在 NSApp 起来后主线程安装。
            #[cfg(target_os = "macos")]
            crate::mac_win::install_status_item(evt_tx.clone());
            gpui_kit::component::Theme::change(
                gpui_kit::component::ThemeMode::Dark,
                None,
                cx,
            );
            // WindowState 每帧把 tokens.background 铺满整窗。那层是不透明的，
            // 卡片再淡也只是叠在实心底上，亚克力永远透不出来。
            clear_window_fill(cx);
            gpui_kit::base::Root::register_plugin::<ClearRoot>(cx, |_, _| ClearRoot);
            let preview_bounds = WindowBounds::centered(size(px(420.), px(560.)), cx);
            // 不用 WindowKind::PopUp：GPUI 会建成 style=0 的工具窗，DWM 的
            // SYSTEMBACKDROP 在这种 HWND 上只刷实心奶灰、不采样桌面（空窗探针已证实）。
            // 对齐 FindX：普通顶层窗 + 透明标题栏，再在 apply_popup_style 里收成无边框。
            let preview_options = WindowOptions {
                window_bounds: Some(preview_bounds),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                window_min_size: Some(size(px(280.), px(200.))),
                // 浮层是 NOACTIVATE 显示的，永远算「非激活」；GPUI 默认给非激活窗
                // 33.3ms 帧间隔（30fps），动画会明显发涩。这里放行到刷新率。
                inactive_frame_interval: None,
                ..Default::default()
            };
            let preview_tx = evt_tx.clone();
            let preview_opened = gpui_kit::open_window(preview_options, cx, move |window, cx| {
                cx.new(|cx| PreviewFloat::new(window, cx, preview_tx, sprx))
            });
            let (preview_win, preview_entity) = match preview_opened {
                Ok(pair) => pair,
                Err(err) => {
                    eprintln!("clipx: GPUI 预览浮层打开失败: {err}");
                    return;
                }
            };
            // 资源管理器预览窗格用独立 PreviewFloat 窗口：与空格预览窗口分离，
            // 空格预览居中打开时右侧窗格仍可继续显示，两者可同时存在。
            let pane_preview_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(420.), px(560.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                // 不能设 window_min_size：GPUI 会把它折成 WM_GETMINMAXINFO 的
                // ptMinTrackSize，而 DefWindowProc 对 SetWindowPos 也会按它钳制。
                // Explorer 预览窗格常窄于 280 逻辑像素（125% 缩放下实测约 274
                // 逻辑 px / 342 物理 px），一旦被钳制窗格就比窗格子窗口宽、
                // 溢出 Explorer 右边界。
                window_min_size: None,
                inactive_frame_interval: None,
                ..Default::default()
            };
            let pane_preview_tx = evt_tx.clone();
            let pane_opened =
                gpui_kit::open_window(pane_preview_options, cx, move |window, cx| {
                    cx.new(|cx| PreviewFloat::new(window, cx, pane_preview_tx, pprx))
                });
            let _pane_preview = match pane_opened {
                Ok(pair) => Some(pair),
                Err(err) => {
                    eprintln!("clipx: 资源管理器预览窗格浮层打开失败: {err}");
                    None
                }
            };
            // ---- 应用内提示条：独立顶层窗，不抢焦点 ----
            let toast_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(TOAST_W), px(TOAST_H)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                // 提示条永远是非激活窗，必须解除 30fps 节流，否则进出动画发涩。
                inactive_frame_interval: None,
                ..Default::default()
            };
            // ---- FileJump 浮层：常驻隐藏，跟随光标 / 停靠对话框 ----
            let fj_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(400.), px(300.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                inactive_frame_interval: None,
                ..Default::default()
            };
            let fj_rx = Arc::new(Mutex::new(frx));
            let fj_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(fj_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_filejump::FileJumpFloat::new(window, cx, fj_rx, fj_evt)
                })
            }) {
                eprintln!("clipx: GPUI FileJump 打开失败: {err}");
            }
            // ---- 快速查找浮层：常驻隐藏，跟光标 / 贴 Explorer ----
            let qf_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(440.), px(240.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                inactive_frame_interval: None,
                ..Default::default()
            };
            let qf_rx = Arc::new(Mutex::new(qrx));
            let qf_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(qf_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_quickfind::QuickFindFloat::new(window, cx, qf_rx, qf_evt)
                })
            }) {
                eprintln!("clipx: GPUI 快速查找打开失败: {err}");
            }
            // ---- 行内补全小窗：常驻隐藏，跟随输入光标 ----
            let inline_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(340.), px(92.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                inactive_frame_interval: None,
                ..Default::default()
            };
            let inline_rx = Arc::new(Mutex::new(irx));
            let inline_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(inline_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_inline::InlineFloat::new(window, cx, inline_rx, inline_evt)
                })
            }) {
                eprintln!("clipx: GPUI 行内补全打开失败: {err}");
            }
            // ---- 队列 HUD：常驻隐藏，与行内补全共用插入点槽位（互斥） ----
            let hud_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(
                        px(crate::queue_hud::QUEUE_HUD_W),
                        px(crate::queue_hud::QUEUE_HUD_H),
                    ),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                inactive_frame_interval: None,
                ..Default::default()
            };
            let hud_rx = Arc::new(Mutex::new(hrx));
            let hud_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(hud_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_queue_hud::QueueHudFloat::new(window, cx, hud_rx, hud_evt)
                })
            }) {
                eprintln!("clipx: GPUI 队列 HUD 打开失败: {err}");
            }
            // ---- 密码库行内钥匙：常驻隐藏 ----
            let key_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(36.), px(36.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                inactive_frame_interval: None,
                ..Default::default()
            };
            let key_rx = Arc::new(Mutex::new(krx));
            let key_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(key_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_vaultkey::VaultKeyFloat::new(window, cx, key_rx, key_evt)
                })
            }) {
                eprintln!("clipx: GPUI 行内钥匙打开失败: {err}");
            }
            // ---- 桌面悬浮球：常驻，按设置显隐 ----
            // 通道在这里才装：逻辑层更早发布的初始态由 float_ball 补发，不会丢。
            let (btx, brx) = mpsc::channel();
            let ball_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(
                        px(crate::float_ball::BALLOON_W),
                        px(crate::float_ball::BALLOON_H),
                    ),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                inactive_frame_interval: None,
                ..Default::default()
            };
            let ball_rx = Arc::new(Mutex::new(brx));
            let ball_evt = evt_tx.clone();
            match gpui_kit::open_window(ball_options, cx, move |window, cx| {
                cx.new(|cx| crate::gpui_floatball::FloatBall::new(window, cx, ball_rx, ball_evt))
            }) {
                Ok(_) => {
                    let _ = crate::float_ball::install_sender(btx);
                }
                Err(err) => eprintln!("clipx: GPUI 悬浮球打开失败: {err}"),
            }
            // ---- 账号填充下拉：常驻隐藏 ----
            let vf_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(340.), px(92.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                inactive_frame_interval: None,
                ..Default::default()
            };
            let vf_rx = Arc::new(Mutex::new(vrx));
            let vf_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(vf_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_vaultfill::VaultFillFloat::new(window, cx, vf_rx, vf_evt)
                })
            }) {
                eprintln!("clipx: GPUI 填充下拉打开失败: {err}");
            }
            // ---- 统一设置窗：常驻隐藏，按需显示 ----
            let settings_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(860.), px(640.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some(crate::i18n::t("Clipx 设置").into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: true,
                show: false,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                ..Default::default()
            };
            let settings_rx = Arc::new(Mutex::new(srx));
            let settings_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(settings_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_settings::SettingsWindow::new(window, cx, settings_rx, settings_evt)
                })
            }) {
                eprintln!("clipx: GPUI 设置窗打开失败: {err}");
            }
            // ---- 登录/解锁弹窗：常驻隐藏 ----
            let dialog_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(430.), px(420.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some(crate::i18n::t("Clipx 密码库").into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: true,
                show: false,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                ..Default::default()
            };
            let dialog_rx = Arc::new(Mutex::new(drx));
            let dialog_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(dialog_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_vault_dialog::VaultDialogFloat::new(
                        window,
                        cx,
                        dialog_rx,
                        dialog_evt,
                    )
                })
            }) {
                eprintln!("clipx: GPUI 密码库弹窗打开失败: {err}");
            }
            // ---- 新手引导窗：常驻隐藏，首次安装 / 升级后按需显示 ----
            let onboarding_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    size(px(760.), px(580.)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some(crate::i18n::t("Clipx 引导").into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: true,
                show: false,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                window_background: panel_background(),
                ..Default::default()
            };
            let onboarding_rx = Arc::new(Mutex::new(orx));
            let onboarding_evt = evt_tx.clone();
            if let Err(err) = gpui_kit::open_window(onboarding_options, cx, move |window, cx| {
                cx.new(|cx| {
                    crate::gpui_onboarding::OnboardingWindow::new(
                        window,
                        cx,
                        onboarding_rx,
                        onboarding_evt,
                    )
                })
            }) {
                eprintln!("clipx: GPUI 引导窗打开失败: {err}");
            }
            let toast_rx = Arc::new(Mutex::new(trx));
            if let Err(err) = gpui_kit::open_window(toast_options, cx, move |window, cx| {
                cx.new(|cx| Toast::new(window, cx, toast_rx))
            }) {
                eprintln!("clipx: GPUI 提示条打开失败: {err}");
            }
            // 创建尺寸必须就是卡片宽高。之前是 380×500，跨 DPI 时系统按这个旧宽度回写窗口，右侧「全部」和行号被裁掉。
            let bounds = WindowBounds::centered(size(px(420.), px(592.)), cx);
            let options = WindowOptions {
                window_bounds: Some(bounds),
                titlebar: Some(TitlebarOptions {
                    title: None,
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                kind: WindowKind::Normal,
                focus: false,
                show: false,
                is_movable: false,
                // 双屏 DPI 下可 resize 会把 SetWindowPos 反馈当成用户拖拽，尺寸被写爆。
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                window_min_size: Some(size(px(300.), px(240.))),
                // 同上：主弹窗不抢焦点，必须自己解除 30fps 的非激活节流。
                inactive_frame_interval: None,
                ..Default::default()
            };
            let incoming = incoming.clone();
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    Popup::new(window, cx, incoming.clone(), evt_tx, preview_entity, preview_win)
                })
            });
            if let Err(err) = opened {
                eprintln!("clipx: GPUI 弹窗打开失败: {err}");
            }
        });
}

struct Popup {
    frame: PopupFrame,
    rows: Arc<Vec<PopupRow>>,
    thumbs: Arc<Vec<Option<Arc<RenderImage>>>>,
    images: HashMap<usize, Arc<RenderImage>>,
    preview: Option<Arc<RenderImage>>,
    preview_key: usize,
    /// 预览图已经要过一版高清。GPUI 在高 DPI 上首屏 520 会糊，开预览就拉一次。
    preview_hires_asked: bool,
    scroll: UniformListScrollHandle,
    seen_top: Rc<Cell<i32>>,
    /// 呼出后第一帧列表还停在上次的滚动位置。这一帧不要把它回传成逻辑层的首行。
    hold_scroll: Rc<Cell<bool>>,
    /// 滚轮停顿后的整行吸附补间；None 表示当前没有吸附动画。
    list_snap: Option<ListSnapTween>,
    /// 吸附调度代际：每次真实滚轮事件 +1，作废旧的停顿等待与在跑补间。
    list_snap_gen: u64,
    /// 鼠标刻度滚轮按条目量化的累积状态；触控板/滚动条/键盘不使用。
    notch: Option<NotchWheel>,
    /// 鼠标点选抑制 reveal：(被点中的全局条目 idx, 按下时刻)。
    pointer_pick: Option<(i32, std::time::Instant)>,
    /// 顶栏模式分段最近一次单击（同段 400ms 内第二次 = 双击 → 钉住/取消钉住）。
    mode_click: Option<(u8, std::time::Instant)>,
    evt_tx: mpsc::Sender<AppEvt>,
    search: Entity<InputState>,
    /// 与逻辑层查询串对齐过的文本。用来区分「钩子推过来的」和「搜索框自己清掉的」。
    search_seen: String,
    search_focused: bool,
    /// None = 下次显示要重打窗口样式。打字刷新不再碰 DWM。
    chrome_editing: Option<bool>,
    phrase: Entity<InputState>,
    text: Entity<TextareaState>,
    phrase_was_open: bool,
    text_was_open: bool,
    phrase_open: Rc<Cell<bool>>,
    text_open: Rc<Cell<bool>>,
    menu_pos: Point<Pixels>,
    help_open: bool,
    /// 右上角外观菜单（主题/材质/布局/密度/主题色）。
    appearance_open: bool,
    /// 类型筛选下拉。
    filter_menu_open: bool,
    /// 更多菜单（设置 / 关于 / 清空 / 快捷键）。
    more_menu_open: bool,
    /// 底栏模式 switch 滑块动画：从 → 到，gen 变了才重跑。
    mode_anim_from: u8,
    mode_anim_to: u8,
    mode_anim_gen: u64,
    /// 选区复制飞入列表：gen 变了重跑动画；id/text 来自逻辑帧一次性令牌。
    /// t 由定时器推进（0→1），不依赖 with_animation——主窗未激活时 GPUI 动画帧会冻住。
    insert_anim_gen: u64,
    insert_anim_id: i32,
    insert_anim_text: String,
    insert_anim_t: f32,
    /// 飞入动画起点：t 由单调时钟算，帧靠 request_animation_frame 跟 vsync。
    insert_anim_started: std::time::Instant,
    /// 呼出入场：窗口直接落在终点，卡片内容自己淡入 + 微升。
    /// 不走「逐帧移动 HWND」——那会让 DWM 每帧重新合成一次，远程桌面下只有 6 步。
    intro_gen: u64,
    intro_started: std::time::Instant,
    intro_t: f32,
    /// uniform_list 世代：行内容变了就 +1，避免未激活窗复用脏槽。
    list_gen: u64,
    /// 列表视口的窗口坐标，右键菜单据此换算「点到的是哪一行」。
    list_bounds: Option<(f32, f32, f32, f32)>,
    /// 多选集合的指纹：只有它变了也要重建行，否则 Shift/Ctrl 多选在界面上不显示。
    picked_sig: u64,
    /// 外观菜单拖透明度时本地预览（未落盘前也即时变 tint）。
    opacity_drag: Option<f64>,
    /// 外观菜单透明度滑杆（0.4..=1.0）。
    opacity_slider: Entity<SliderState>,
    /// 已下发给 gpui-component 的明暗。变了才切主题，免得每帧重切。
    themed_dark: Option<bool>,
    /// 标题栏拖动起点：按下时的屏幕光标 + 窗口左上角（物理像素）。
    drag_origin: Option<(i32, i32, i32, i32)>,
    /// 右侧独立预览浮层。
    preview_entity: Entity<PreviewFloat>,
    preview_window: AnyWindowHandle,
    visible: bool,
    placed: bool,
    /// 样式/定位都做完后，等首帧把内容画进树再 ShowWindow，避免空白亚克力闪一下。
    pending_show: bool,
    suppress_resize: u8,
    last_resize: (f32, f32),
    /// Win32 SetWindowPos/ShowWindow 不能在 GPUI update 里同步做：
    /// 会立刻派发 WM_MOVE，再进 AsyncApp::update → RefCell 重入崩。
    hwnd_ops: Vec<HwndOp>,
    /// HWND 已按锚点屏 DPI 落位后，再 sync 一次 GPUI 逻辑尺寸（对齐 Slint）。
    pending_logical_sync: Option<(f32, f32)>,
}

impl Popup {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        incoming: Arc<Mutex<mpsc::Receiver<PopupMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
        preview_entity: Entity<PreviewFloat>,
        preview_window: AnyWindowHandle,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("搜索")));
        cx.subscribe(&search, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = this.search.read(cx).value().to_string();
                if value != this.search_seen {
                    this.search_seen = value.clone();
                    this.send(AppEvt::SearchSet(value));
                }
            }
        })
        .detach();
        let phrase = cx.new(|cx| InputState::new(window, cx).placeholder(t("短语")));
        let text = cx.new(|cx| TextareaState::new(window, cx));
        let phrase_open = Rc::new(Cell::new(false));
        let text_open = Rc::new(Cell::new(false));
        let phrase_flag = phrase_open.clone();
        cx.subscribe(&phrase, move |this, _, event: &InputEvent, cx| {
            if phrase_flag.get() && matches!(event, InputEvent::Change) {
                let value = this.phrase.read(cx).value().to_string();
                this.send(AppEvt::PhraseEditChanged(value));
            }
        })
        .detach();
        let text_flag = text_open.clone();
        cx.subscribe(&text, move |this, _, event: &InputEvent, cx| {
            if text_flag.get() && matches!(event, InputEvent::Change) {
                let value = this.text.read(cx).value().to_string();
                this.send(AppEvt::TextEditChanged(value));
            }
        })
        .detach();

        // 透明度：拖动时本地预览，松手再 AppearancePref 落盘。
        let opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.4)
                .max(1.0)
                .step(0.01)
                .default_value(1.0)
        });
        cx.subscribe(&opacity_slider, move |this, _, event: &SliderEvent, cx| {
            let value = match event {
                SliderEvent::Change(v) | SliderEvent::Release(v) => match *v {
                    SliderValue::Single(n) => n as f64,
                    SliderValue::Range(_, end) => end as f64,
                },
            }
            .clamp(0.4, 1.0);
            match event {
                SliderEvent::Change(_) => {
                    this.opacity_drag = Some(value);
                    cx.notify();
                }
                SliderEvent::Release(_) => {
                    this.opacity_drag = Some(value);
                    this.send(AppEvt::AppearancePref {
                        key: "opacity".into(),
                        value: format!("{value:.2}"),
                    });
                    cx.notify();
                }
            }
        })
        .detach();

        let handle = window.window_handle();
        let pump_rx = incoming.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let wait_rx = pump_rx.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let guard = wait_rx.lock().ok()?;
                        guard.recv().ok()
                    })
                    .await;
                let Some(first) = msg else {
                    break;
                };
                let mut batch = vec![first];
                if let Ok(guard) = pump_rx.lock() {
                    while batch.len() < 64 {
                        match guard.try_recv() {
                            Ok(extra) => batch.push(extra),
                            Err(_) => break,
                        }
                    }
                }
                // 主窗消息 → 预览快照 → 各自独立 update_window；
                // Win32 SetWindowPos/ShowWindow 一律在 update 外跑，
                // 否则 WM_MOVE 同步重入 AsyncApp::update 直接崩。
                let mut ops = Vec::new();
                let mut logical_sync = None;
                let preview_job = cx
                    .update_window(handle, |_, window, cx| {
                        this.update(cx, |popup, cx| {
                            for msg in batch {
                                popup.apply(msg, window, cx);
                            }
                            cx.notify();
                            ops.extend(popup.take_hwnd_ops());
                            logical_sync = popup.take_logical_sync();
                            popup.preview_job(window)
                        })
                        .ok()
                        .flatten()
                    })
                    .ok()
                    .flatten();
                // 宽度只走 Place/Resize。window.resize 是异步 SetWindowPos，
                // 用创建屏的 scale 再写一遍，会盖掉按锚点屏 DPI 钉好的宽度：
                // 右侧被裁，然后又弹回来。
                // SlideIn 和 Show 同组：必须等 Place 定好最终位置后、只在最后执行一次。
                // 归进 place_ops 的话 revealed 分支会重复执行，动画被触发两遍。
                let (show_ops, place_ops): (Vec<_>, Vec<_>) = ops
                    .into_iter()
                    .partition(|op| matches!(op, HwndOp::Show { .. } | HwndOp::SlideIn { .. }));
                let revealed = !show_ops.is_empty();
                run_hwnd_ops(place_ops.clone());
                if let Some((w, h)) = logical_sync {
                    let size_changed = cx
                        .update_window(handle, |_, window, _cx| {
                            let bounds = window.bounds().size;
                            (bounds.width.as_f32() - w).abs() >= 1.0
                                || (bounds.height.as_f32() - h).abs() >= 1.0
                        })
                        .unwrap_or(true);
                    // WM_DPICHANGED 会在第一次 SetWindowPos 里把宽度改成系统建议值（旧宽度）。
                    // 再钉一次才是真正的卡片宽。尺寸没变就别再写，否则每帧都闪。
                    if revealed || size_changed {
                        run_hwnd_ops(place_ops);
                    }
                }
                run_hwnd_ops(show_ops);
                if let Some((entity, preview_handle, snap)) = preview_job {
                    let mut preview_ops = Vec::new();
                    let mut preview_sync = None;
                    let _ = cx.update_window(preview_handle, |_, window, cx| {
                        entity.update(cx, |preview, cx| {
                            preview.apply(snap, window, cx);
                            cx.notify();
                            preview_ops.extend(preview.take_hwnd_ops());
                            preview_sync = preview.take_logical_sync();
                        });
                    });
                    let (preview_show, preview_place): (Vec<_>, Vec<_>) = preview_ops
                        .into_iter()
                        .partition(|op| matches!(op, HwndOp::Show { .. }));
                    run_hwnd_ops(preview_place.clone());
                    if preview_sync.is_some() {
                        run_hwnd_ops(preview_place);
                    }
                    run_hwnd_ops(preview_show);
                }
            }
        })
        .detach();


        Self {
            frame: PopupFrame::blank(),
            rows: Arc::new(Vec::new()),
            thumbs: Arc::new(Vec::new()),
            images: HashMap::new(),
            preview: None,
            preview_key: 0,
            preview_hires_asked: false,
            scroll: UniformListScrollHandle::default(),
            seen_top: Rc::new(Cell::new(0)),
            hold_scroll: Rc::new(Cell::new(false)),
            list_snap: None,
            list_snap_gen: 0,
            notch: None,
            pointer_pick: None,
            mode_click: None,
            evt_tx,
            search,
            search_seen: String::new(),
            search_focused: false,
            chrome_editing: None,
            phrase,
            text,
            phrase_was_open: false,
            text_was_open: false,
            phrase_open,
            text_open,
            menu_pos: point(px(24.), px(72.)),
            help_open: false,
            appearance_open: false,
            filter_menu_open: false,
            more_menu_open: false,
            mode_anim_from: 0,
            mode_anim_to: 0,
            mode_anim_gen: 0,
            insert_anim_gen: 0,
            insert_anim_id: 0,
            insert_anim_text: String::new(),
            insert_anim_t: 1.0,
            insert_anim_started: std::time::Instant::now(),
            intro_gen: 0,
            intro_started: std::time::Instant::now(),
            intro_t: 1.0,
            list_gen: 0,
            list_bounds: None,
            picked_sig: 0,
            opacity_drag: None,
            opacity_slider,
            themed_dark: None,
            drag_origin: None,
            preview_entity,
            preview_window,
            visible: false,
            placed: false,
            pending_show: false,
            suppress_resize: 0,
            last_resize: (0.0, 0.0),
            hwnd_ops: Vec::new(),
            pending_logical_sync: None,
        }
    }

    fn take_hwnd_ops(&mut self) -> Vec<HwndOp> {
        std::mem::take(&mut self.hwnd_ops)
    }

    fn take_logical_sync(&mut self) -> Option<(f32, f32)> {
        self.pending_logical_sync.take()
    }

    /// 只打包预览快照，真正 update 预览窗在消息泵里单独做。
    fn effective_opacity(&self) -> f64 {
        self.opacity_drag
            .unwrap_or(self.frame.opacity)
            .clamp(0.4, 1.0)
    }

    fn preview_job(&self, main: &Window) -> Option<(Entity<PreviewFloat>, AnyWindowHandle, PreviewSnap)> {
        let main_hwnd = hwnd_raw(main).unwrap_or(0);
        let (mut kind_label, meta_source, meta_time, pinned, kind) = preview_meta_from_rows(
            &self.rows,
            self.frame.selected,
        );
        if logic::parse_clipboard_color(&self.frame.preview_text).is_some() {
            kind_label = t("颜色").to_string();
        } else if self.frame.link_active {
            kind_label = t("链接").to_string();
        } else if self.frame.preview_mono && kind == 0 {
            kind_label = t("代码").to_string();
        }
        let has_ocr = !self.frame.preview_ocr_lines.is_empty();
        let actions = preview_actions_for(kind, pinned, has_ocr);
        let file_paths = self.frame.preview_file_paths.clone();
        let file_idx = self
            .frame
            .preview_file_idx
            .min(file_paths.len().saturating_sub(1));
        let gallery: Vec<Option<Arc<RenderImage>>> = if file_paths.len() > 1
            && !self.frame.preview_gallery.is_empty()
        {
            file_paths
                .iter()
                .enumerate()
                .map(|(i, _)| self.frame.preview_gallery.get(i).and_then(raster))
                .collect()
        } else {
            file_paths.iter().map(|_| None).collect()
        };
        let snap = PreviewSnap {
            active: self.visible && self.frame.preview_active,
            loading: self.frame.preview_loading,
            info: self.frame.preview_info.clone(),
            text: self.frame.preview_text.clone(),
            mono: self.frame.preview_mono,
            image: self.preview.clone(),
            img_w: self.frame.preview_img_w,
            img_h: self.frame.preview_img_h,
            ocr: self.frame.preview_ocr_lines.clone(),
            qr: self.frame.preview_qr.clone(),
            sel: self.frame.preview_sel,
            sel_on: self.frame.preview_sel_active,
            dark: self.frame.dark,
            batch_mode: self.frame.batch_mode.clone(),
            ui_accent: self.frame.ui_accent,
            glass: self.frame.ui_material.eq_ignore_ascii_case("Glass"),
            opacity: self.effective_opacity(),
            kind_label,
            meta_source,
            meta_time,
            meta_detail: self.frame.preview_info.clone(),
            actions,
            file_paths,
            file_idx,
            gallery,
            doc: self.frame.preview_doc.clone(),
            doc_path: self.frame.preview_doc_path.clone(),
            link_active: self.frame.link_active,
            link_loading: self.frame.link_loading,
            link_title: self.frame.link_title.clone(),
            link_description: self.frame.link_description.clone(),
            link_url: self.frame.link_url.clone(),
            link_image: raster(&self.frame.link_image),
            link_favicon: raster(&self.frame.link_favicon),
            main_h: self.frame.height.max(240.0),
            follow_main: true,
            main_hwnd,
        };
        Some((self.preview_entity.clone(), self.preview_window, snap))
    }

    fn send(&self, evt: AppEvt) {
        let _ = self.evt_tx.send(evt);
    }

    fn pal(&self) -> Pal {
        Pal::new(
            self.frame.dark,
            &self.frame.batch_mode,
            self.frame.ui_accent,
            self.frame.ui_material.eq_ignore_ascii_case("Glass"),
        )
    }

    /// 标题栏拖动：Windows 上 GPUI 的 start_window_move 是空实现，
    /// 这里自己记起点，后续 mousemove 里按屏幕光标位移挪 HWND。
    fn begin_drag(&mut self) {
        let raw = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if raw == 0 {
            return;
        }
        // mac：交给窗口服务器原生拖动（跟手、不经事件循环逐帧挪窗）；预览窗挂成子窗随动。
        #[cfg(target_os = "macos")]
        {
            let preview = if self.frame.preview_active {
                crate::mouse_hook::PREVIEW_HWND.load(std::sync::atomic::Ordering::SeqCst)
            } else {
                0
            };
            crate::mac_win::begin_native_drag(raw, preview);
            self.placed = true;
            return;
        }
        #[allow(unreachable_code)]
        let (cx, cy) = cursor_screen();
        let (ox, oy) = hwnd_origin(raw);
        self.drag_origin = Some((cx, cy, ox, oy));
    }

    fn drag_move(&mut self, window: &Window) {
        let Some((sx, sy, ox, oy)) = self.drag_origin else {
            return;
        };
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        let (cx, cy) = cursor_screen();
        let nx = ox + (cx - sx);
        let ny = oy + (cy - sy);
        let preview_raw =
            crate::mouse_hook::PREVIEW_HWND.load(std::sync::atomic::Ordering::SeqCst);
        let (preview, pw, ph) = if preview_raw != 0 && self.frame.preview_active {
            (
                preview_raw,
                f32::from_bits(PREVIEW_LOGICAL_W.load(std::sync::atomic::Ordering::SeqCst)),
                self.frame.height.max(240.0),
            )
        } else {
            (0, 0.0, 0.0)
        };
        // 不能在这次鼠标事件里直接 SetWindowPos。跨屏时 WM_MOVE 会同步进
        // set_display → AsyncApp::update，而这次事件还占着 App，直接崩。
        queue_drag_move(raw, nx, ny, preview, pw, ph);
        self.placed = true;
    }

    fn apply(&mut self, msg: PopupMsg, window: &mut Window, cx: &mut Context<Self>) {
        let _apply_span = std::time::Instant::now();
        let _apply_label = match &msg {
            PopupMsg::Frame(_) => "popup.apply.frame",
            PopupMsg::Hide => "popup.apply.hide",
            PopupMsg::Selection { .. } => "popup.apply.selection",
        };
        match msg {
            PopupMsg::Hide => {
                self.visible = false;
                self.placed = false;
                self.pending_show = false;
                self.help_open = false;
                self.appearance_open = false;
                self.filter_menu_open = false;
                self.more_menu_open = false;
                self.drag_origin = None;
                // 隐藏会重新定位。排队中的拖动位置不能再落下去。
                cancel_queued_drag();
                self.search_focused = false;
                self.chrome_editing = None;
                if let Some(raw) = hwnd_raw(window) {
                    self.hwnd_ops.push(HwndOp::Hide { raw });
                }
                // 取消可能还在跑的滑入线程，别让它继续挪已经隐藏的窗口。
                SLIDE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                crate::mouse_hook::POPUP_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
            }
            PopupMsg::Selection {
                selected,
                first_visible,
                preview_active,
                preview_loading,
                preview_info,
            } => {
                let sel_changed = selected != self.frame.selected;
                let first_changed = first_visible != self.frame.first_visible;
                self.frame.selected = selected;
                self.frame.first_visible = first_visible;
                self.frame.preview_active = preview_active;
                self.frame.preview_loading = preview_loading;
                self.frame.preview_info = preview_info;
                if preview_loading {
                    self.frame.preview_has_image = false;
                    self.preview = None;
                }
                self.follow_selection(sel_changed, first_changed);
            }
            PopupMsg::Frame(mut frame) => {
                let glass = frame.ui_material.eq_ignore_ascii_case("Glass");
                let glass_changed = ACRYLIC_GLASS.swap(glass, std::sync::atomic::Ordering::Relaxed) != glass;
                // 明暗变了要同步三处：gpui-component 主题（输入框）、DWM 暗角、自己的调色板。
                if self.themed_dark != Some(frame.dark) {
                    self.themed_dark = Some(frame.dark);
                    gpui_kit::component::Theme::change(
                        if frame.dark {
                            gpui_kit::component::ThemeMode::Dark
                        } else {
                            gpui_kit::component::ThemeMode::Light
                        },
                        None,
                        cx,
                    );
                    // change 会把主题底色重新装回不透明，得再清一次。
                    clear_window_fill(cx);
                    self.chrome_editing = None;
                }
                let show = frame.show;
                let reposition = frame.reposition;
                let revealing = show && !self.visible;
                let sel_changed = frame.selected != self.frame.selected || revealing;
                // 多选（Shift/Ctrl）只改选中集合，不改行数/首行：
                // 不 bump 世代的话 uniform_list 会继续复用旧行，
                // 表现就是「Shift 点了一下，界面没反应」（逻辑层其实已经选中了）。
                let picked_sig: u64 = frame
                    .rows
                    .iter()
                    .enumerate()
                    .fold(0u64, |acc, (i, r)| {
                        let bit = if r.picked || r.queue_pos > 0 {
                            1u64 << (i % 63)
                        } else {
                            0
                        };
                        acc.wrapping_add(bit + (r.queue_pos as u64).wrapping_mul(7))
                    });
                let picked_changed = picked_sig != self.picked_sig;
                self.picked_sig = picked_sig;
                #[cfg(windows)]
                crate::win_popup::append_debug_log(
                    "hotkey_debug.log",
                    &format!(
                        "frame picked_rows={} sig>0={} changed={picked_changed} sel={} menu={} mrows={} queue={}",
                        frame.rows.iter().filter(|r| r.picked).count(),
                        picked_sig != 0,
                        frame.selected,
                        frame.menu_visible,
                        frame.menu_rows.len(),
                        frame.rows.iter().filter(|r| r.queue_pos > 0).count()
                    ),
                );
                // 每次呼出都把视口钉回 first_visible。只比上一帧的话，上次会话留下的滚动位置会把首行顶出去。
                let first_changed = frame.first_visible != self.frame.first_visible || revealing;
                if revealing {
                    self.hold_scroll.set(true);
                    self.seen_top.set(frame.first_visible);
                    // 呼出是全新定位，不能被上一次鼠标点选的 reveal 抑制挡住。
                    self.pointer_pick = None;
                    self.list_snap = None;
                    self.notch = None;
                }
                let old_top = self.rows.first().map(|r| (r.id, r.time_ago.clone(), r.preview.clone()));
                let old_len = self.rows.len();
                self.rows = Arc::new(std::mem::take(&mut frame.rows));
                // 列表内容变了但选中下标没变时，也要逼视口重贴一行，
                // 否则 uniform_list 常驻槽位会继续画旧行，表现成「要点一下才刷」。
                let rows_changed = old_len != self.rows.len()
                    || old_top
                        != self
                            .rows
                            .first()
                            .map(|r| (r.id, r.time_ago.clone(), r.preview.clone()));
                if rows_changed || sel_changed || picked_changed {
                    self.list_gen = self.list_gen.wrapping_add(1);
                    // 焦点在预览浮层时主窗可能不 present；强制 Invalidate。
                    if let Some(raw) = hwnd_raw(window) {
                        self.hwnd_ops.push(HwndOp::Invalidate { raw });
                    }
                }
                let thumbs_span = std::time::Instant::now();
                self.rebuild_thumbs();
                slow_span("popup.rebuild_thumbs", thumbs_span);
                if frame.list_insert_id != 0 {
                    self.insert_anim_gen = self.insert_anim_gen.wrapping_add(1);
                    self.insert_anim_id = frame.list_insert_id;
                    self.insert_anim_text = frame.list_insert_text.clone();
                    self.insert_anim_t = 0.0;
                    self.insert_anim_started = std::time::Instant::now();
                    // 帧由 render 里的 request_animation_frame 排（跟 vsync），不用定时器：
                    // Win32 定时器默认只有 15.6ms 精度，16ms 步长会抖成 30fps 还不可控。
                }
                self.sync_preview(&frame);
                let old_mode = mode_idx(&self.frame.batch_mode);
                let new_mode = mode_idx(&frame.batch_mode);
                if old_mode != new_mode {
                    self.mode_anim_from = old_mode;
                    self.mode_anim_to = new_mode;
                    self.mode_anim_gen = self.mode_anim_gen.wrapping_add(1);
                } else {
                    self.mode_anim_to = new_mode;
                }
                // 落盘透明度回来后才清本地拖动预览；拖动中别的 Frame 别冲掉。
                if let Some(drag) = self.opacity_drag {
                    if (frame.opacity - drag).abs() < 0.001 {
                        self.opacity_drag = None;
                    }
                }
                if self.opacity_drag.is_none() {
                    let v = frame.opacity.clamp(0.4, 1.0) as f32;
                    self.opacity_slider.update(cx, |state, cx| {
                        if (state.value().end() - v).abs() > 0.001 {
                            state.set_value(v, window, cx);
                        }
                    });
                }
                self.frame = frame;
                self.frame.rows.clear();
                if show {
                    let was = self.visible;
                    self.visible = true;
                    self.present(window, reposition || !was, !was);
                    if !was {
                        // 入场兜底：万一 request_animation_frame 没排上（远程桌面/未激活窗
                        // 偶发），这里强制收尾，卡片不会停在「上浮一半」的位置露出底色带。
                        let gen = self.intro_gen;
                        let handle = window.window_handle();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(
                                    (INTRO_SECS * 1000.0) as u64 + 140,
                                ))
                                .await;
                            let ops = cx
                                .update_window(handle, |_, window, cx| {
                                    this.update(cx, |popup, cx| {
                                        if popup.intro_gen == gen && popup.intro_t < 1.0 {
                                            popup.intro_t = 1.0;
                                            cx.notify();
                                            if let Some(raw) = hwnd_raw(window) {
                                                popup.hwnd_ops.push(HwndOp::Invalidate { raw });
                                            }
                                        }
                                        popup.take_hwnd_ops()
                                    })
                                    .ok()
                                })
                                .ok()
                                .flatten();
                            if let Some(ops) = ops {
                                run_hwnd_ops(ops);
                            }
                        })
                        .detach();
                    }
                } else if self.visible {
                    // 后续刷新的 show 是 false：那是「别重新定位」，不是「关掉」。
                    // 打字、点选都会再推一帧，这里若当隐藏，窗口会在第一下交互时消失。
                    self.fit(window);
                    if glass_changed {
                        refresh_acrylic(window);
                    }
                }
                if self.visible {
                    self.sync_edits(window, cx);
                    self.sync_search(window, cx);
                    // 内容变了即使选中下标不变，也按 first_changed 重钉视口，逼列表重画。
                    self.follow_selection(sel_changed, first_changed || rows_changed);
                }
            }
        }
        slow_span(_apply_label, _apply_span);
    }

    fn follow_selection(&mut self, sel_changed: bool, first_changed: bool) {
        // 鼠标点选不做键盘式 reveal：能点到的行本就在视口内。滚轮是像素滚动、
        // 会停在条目中间，点击后逻辑层回推的 first_visible 与 UI 缓存不一致，
        // 若这里再 strict Top / Nearest，就会把半行偏移瞬间掰正——表现为点击闪烁、
        // 列表跳一下。选中一旦被键盘改走（idx 不匹配）立即恢复正常跟随。
        if let Some((idx, at)) = self.pointer_pick {
            let expired = at.elapsed() > Duration::from_millis(POINTER_FOLLOW_MS);
            if expired {
                self.pointer_pick = None;
            } else if self.frame.selected == idx {
                // 仅同步虚拟化首行记账，避免 range 闭包把旧首行回传；不移动 offset。
                self.seen_top.set(self.frame.first_visible);
                return;
            } else {
                self.pointer_pick = None;
            }
        }
        // 键盘/翻页/呼出等程序化定位会直接改 offset，鼠标刻度量化基准随之失效；
        // 下一次滚轮会按当前位置重新建立基准。
        self.notch = None;
        let base = self.frame.row_base;
        if first_changed {
            let pos = (self.frame.first_visible - base).max(0) as usize;
            self.scroll
                .scroll_to_item_strict(pos, ScrollStrategy::Top);
            self.seen_top.set(self.frame.first_visible);
        } else if sel_changed {
            let pos = (self.frame.selected - base).max(0) as usize;
            let n = self.rows.len();
            if n > 0 {
                self.scroll
                    .scroll_to_item(pos.min(n - 1), ScrollStrategy::Nearest);
            }
        }
    }

    fn row_px(&self) -> f32 {
        if self.frame.row_height_px > 8.0 {
            self.frame.row_height_px
        } else {
            40.0
        }
    }

    /// 鼠标按下某一行（显示位置）时记账，供 follow_selection 跳过 reveal。
    fn note_pointer_pick(&mut self, display_pos: i32) {
        let global = self.frame.row_base + display_pos.max(0);
        self.pointer_pick = Some((global, std::time::Instant::now()));
    }

    /// 真实滚轮/触控板事件：取消在跑的吸附，停顿 SETTLE 后吸到最近整条目。
    /// 不拦截 GPUI 原生像素滚动，只在停手后做一次短补间，保留原有滚动手感。
    fn schedule_list_snap(&mut self, cx: &mut Context<Popup>) {
        self.list_snap = None;
        self.list_snap_gen = self.list_snap_gen.wrapping_add(1);
        let gen = self.list_snap_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(LIST_SNAP_SETTLE_MS))
                .await;
            let _ = this.update(cx, |popup, cx| {
                if popup.list_snap_gen != gen || !popup.visible || popup.hold_scroll.get() {
                    return;
                }
                if popup.begin_list_snap() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 鼠标刻度滚轮（非精确触控板）按条目行走。
    ///
    /// GPUI 已在同一事件的 Bubble 阶段按系统文本行高写过一次像素 offset；这里在父视口
    /// 回调里用「我们上一帧写入的位置」覆盖它（事件处理完才布局绘制，超调不会上屏），
    /// 再按真实像素速度把条目余量凑整、启动短补间。目标只沿滚动方向单调推进，
    /// 因此不会出现「滚过一条又被最近邻吸附拽回一点」的回弹。
    fn handle_notch_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Popup>,
    ) {
        use gpui_kit::base::ScrollbarHandle;
        let (pitch, max_y) = self.list_geometry();
        if pitch <= 0.0 {
            return;
        }
        // 作废旧的触控板停顿吸附，避免它和条目补间抢 offset。
        self.list_snap_gen = self.list_snap_gen.wrapping_add(1);

        // 与 div.rs 内置滚动完全相同的换算：Lines 用 window 文本行高，Pixels 原样。
        let native_px = -ev.delta.pixel_delta(window.line_height()).y.as_f32();
        if !native_px.is_finite() || native_px.abs() < 0.01 {
            return;
        }
        let now = std::time::Instant::now();
        let off = ScrollbarHandle::offset(&self.scroll);
        let cur_y = off.y.as_f32();

        let mut notch = match self.notch.take() {
            Some(n)
                if now.duration_since(n.last_at)
                    <= Duration::from_millis(NOTCH_FRESH_MS) =>
            {
                n
            }
            _ => {
                // 新手势（或键盘/滚动条刚改过位置）：扣除本格原生位移还原手势前位置，
                // 对齐到最近整条目作为基准，避免把旧的半行偏移带进量化。
                let before = (-cur_y - native_px) / pitch;
                let base = (before.round() * pitch).clamp(0.0, max_y);
                NotchWheel {
                    target_y: base,
                    rendered_y: -base,
                    rem_items: 0.0,
                    last_at: now,
                }
            }
        };
        notch.last_at = now;

        // 撤销内置像素滚动，回到我们动画的当前位置（同帧覆盖，不可见）。
        let start_y = notch.rendered_y;
        ScrollbarHandle::set_offset(&self.scroll, point(off.x, px(start_y)));

        // 保留系统滚轮速度：按条目累积，凑整才推进，余数结转到下一格。
        notch.rem_items += native_px / pitch;
        let steps = notch.rem_items.trunc() as i32;
        notch.rem_items -= steps as f32;
        if steps != 0 {
            notch.target_y =
                (notch.target_y + steps as f32 * pitch).clamp(0.0, max_y);
        }
        if notch.target_y <= 0.5 || notch.target_y >= max_y - 0.5 {
            // 到两端清掉余量，避免反向滚动时被旧余数延迟。
            notch.rem_items = 0.0;
        }

        let to_y = -notch.target_y;
        self.notch = Some(notch);
        if (to_y - start_y).abs() > 0.5 {
            self.list_snap = Some(ListSnapTween {
                from_y: start_y,
                to_y,
                started: now,
            });
            // 不能在输入事件里直接 request_animation_frame（仅布局/绘制期合法）；
            // notify 触发一次 render，由其中的补间帧循环自行 request 续帧。
            cx.notify();
        } else {
            self.list_snap = None;
            ScrollbarHandle::set_offset(&self.scroll, point(off.x, px(to_y)));
            if let Some(n) = self.notch.as_mut() {
                n.rendered_y = to_y;
            }
        }
    }

    /// 列表纵向几何：(实测槽高, 最大可滚距离)。
    /// 内容总高 = 最大滚动距离 + 视口高；uniform_list 等高槽位，除以槽数即真实槽高
    /// （含 padding，rows/tiles 通用），不依赖 box-sizing 假设。
    fn list_geometry(&self) -> (f32, f32) {
        use gpui_kit::base::ScrollbarHandle;
        let content_h = ScrollbarHandle::content_size(&self.scroll)
            .height
            .as_f32();
        let viewport_h = ScrollbarHandle::viewport_bounds(&self.scroll)
            .size
            .height
            .as_f32();
        let max_y = (content_h - viewport_h).max(0.0);
        let total = self.rows.len();
        let slots = if self.frame.ui_layout.eq_ignore_ascii_case("Tile") {
            total.div_ceil(2)
        } else {
            total
        };
        let pitch = if slots > 0 {
            content_h / slots as f32
        } else {
            0.0
        };
        let pitch = if pitch > 4.0 {
            pitch
        } else {
            self.fallback_item_pitch()
        };
        (pitch, max_y)
    }

    /// 按当前 offset 与实测槽高计算整行吸附终点并启动补间；已对齐则返回 false。
    fn begin_list_snap(&mut self) -> bool {
        use gpui_kit::base::ScrollbarHandle;
        let offset = ScrollbarHandle::offset(&self.scroll);
        let cur = -offset.y.as_f32();
        let (pitch, max_y) = self.list_geometry();
        if !cur.is_finite() || cur <= 0.5 || pitch <= 0.0 {
            scroll_trace(&format!(
                "snap skip cur={cur:.1} pitch={pitch:.1} max={max_y:.1}"
            ));
            return false;
        }
        let target = ((cur / pitch).round() * pitch).clamp(0.0, max_y);
        let to_y = -target;
        let delta = to_y - offset.y.as_f32();
        scroll_trace(&format!(
            "snap cur={cur:.1} pitch={pitch:.1} max={max_y:.1} target={target:.1} adjust={delta:.1}"
        ));
        if delta.abs() < 0.5 {
            return false;
        }
        self.list_snap = Some(ListSnapTween {
            from_y: offset.y.as_f32(),
            to_y,
            started: std::time::Instant::now(),
        });
        true
    }

    fn fallback_item_pitch(&self) -> f32 {
        let row_h = self.row_px();
        if self.frame.ui_layout.eq_ignore_ascii_case("Tile") {
            (row_h * 1.85).max(96.0)
        } else {
            row_h
        }
    }

    /// 滚动手感诊断：仅 CLIPX_DEBUG 时写 Data/scroll_debug.log。
    fn trace_wheel(&self, ev: &ScrollEvent) {
        if std::env::var("CLIPX_DEBUG").is_err() {
            return;
        }
        use gpui_kit::base::ScrollbarHandle;
        let (pitch, _) = self.list_geometry();
        let off_y = ScrollbarHandle::offset(&self.scroll).y.as_f32();
        let lines_y = ev.delta.pixel_delta(px(pitch.max(1.0))).y.as_f32() / pitch.max(1.0);
        crate::win_popup::append_debug_log(
            "scroll_debug.log",
            &format!(
                "wheel precise={} src={:?} phase={:?} raw={:?} as_rows={lines_y:.3} pitch={pitch:.1} off_y={off_y:.1}",
                ev.delta.precise(),
                ev.source,
                ev.touch_phase,
                ev.delta,
            ),
        );
    }

    /// 窗口宽是卡片宽，不是 Slint 那圈阴影。
    /// frame.width 含左右各 16px 阴影边。GPUI 卡片铺满窗口，阴影在 DWM 外面，
    /// 再带上这 32px，卡片就比原来宽一圈，右侧「全部」和行号会顶到边外。
    fn outer_size(&self) -> (f32, f32) {
        let w = (self.frame.width - 32.0).max(300.0);
        let h = self.frame.height.max(240.0);
        (w, h)
    }

    fn present(&mut self, window: &mut Window, reposition: bool, reveal: bool) {
        if reveal {
            note_event(if reposition { "popup.show.move" } else { "popup.show" });
        }
        let editing = self.frame.text_edit_open || self.frame.phrase_edit_open;
        if self.chrome_editing != Some(editing) {
            // 先打 DWM/扩展样式，但绝不在这里 Show——空白玻璃会早于内容露出来。
            apply_popup_style(window, editing, self.frame.dark, false, false);
            self.chrome_editing = Some(editing);
        } else if reveal {
            // 扩展样式没变时也要重铺亚克力。隐藏/Show 会冲掉 SYSTEMBACKDROP，
            // 只在第一次铺的话，后面呼出又变成一块实心灰。
            refresh_acrylic(window);
        }
        let (w, h) = self.outer_size();
        self.suppress_resize = 4;
        // 只按锚点所在屏 DPI 写物理宽高。不要再 window.resize：
        // 那次异步 SetWindowPos 用的是创建屏 scale，会把宽度改窄，右侧被裁。
        let raw = hwnd_raw(window).unwrap_or(0);
        if raw != 0 {
            if reposition || !self.placed {
                self.hwnd_ops.push(HwndOp::Place {
                    raw,
                    w,
                    h,
                    x: self.frame.anchor_x,
                    y: self.frame.anchor_y,
                });
                self.placed = true;
            } else {
                self.hwnd_ops.push(HwndOp::Resize { raw, w, h });
            }
            self.pending_logical_sync = Some((w, h));
            if reveal {
                self.pending_show = false;
                // 鼠标钩子靠这个句柄区分「点在弹窗上」和「点回外部」。
                // 留 0 的话，点列表会被记成外部点击，Explorer/桌面分支随后把键盘放行。
                crate::mouse_hook::POPUP_HWND
                    .store(raw, std::sync::atomic::Ordering::SeqCst);
                // 直接在终点显示。入场位移已关闭：
                // request_animation_frame 偶尔不再来帧，卡片会永远停在偏移位置，
                // 顶部露出一条窗口底色（还和外层 DWM 圆角叠成「两层圆角」）。
                self.hwnd_ops.push(HwndOp::Show { raw });
                self.intro_gen = self.intro_gen.wrapping_add(1);
                self.intro_started = std::time::Instant::now();
                self.intro_t = 0.0;
            }
        }
        self.last_resize = (w, h);
        let _ = window;
    }

    /// 已经显示时只跟尺寸（预览展开会变宽变高），不撤销用户拖过的位置。
    fn fit(&mut self, window: &mut Window) {
        let (w, h) = self.outer_size();
        let bounds = window.bounds().size;
        if (bounds.width.as_f32() - w).abs() < 1.0 && (bounds.height.as_f32() - h).abs() < 1.0 {
            return;
        }
        self.present(window, false, false);
    }

    /// 搜索框跟逻辑层的查询串。键盘仍由钩子吃掉，这里只把字填进真正的 Input，并给它内部焦点，光标才画得出来。
    fn sync_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.frame.text_edit_open || self.frame.phrase_edit_open {
            self.search_focused = false;
            return;
        }
        let next = self.frame.search_text.clone();
        if next != self.search_seen {
            self.search_seen = next.clone();
            self.search
                .update(cx, |state, cx| state.set_value(next.clone(), window, cx));
        }
        // 空查询时搜索条没画出来，别把焦点设到不在元素树里的 Input 上。
        if next.is_empty() {
            self.search_focused = false;
            return;
        }
        if !self.search_focused {
            let handle = self.search.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            self.search_focused = true;
        }
    }

    fn sync_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text_open = self.frame.text_edit_open;
        let phrase_open = self.frame.phrase_edit_open;
        if text_open && !self.text_was_open {
            let buf = self.frame.text_edit_buffer.clone();
            self.text
                .update(cx, |state, cx| state.set_value(buf, window, cx));
            allow_activate(window, self.frame.dark);
            let handle = self.text.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        if phrase_open && !self.phrase_was_open {
            let buf = self.frame.phrase_edit_buffer.clone();
            self.phrase
                .update(cx, |state, cx| state.set_value(buf, window, cx));
            allow_activate(window, self.frame.dark);
            let handle = self.phrase.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        if !text_open && !phrase_open && (self.text_was_open || self.phrase_was_open) {
            apply_popup_style(window, false, self.frame.dark, true, false);
        }
        self.text_was_open = text_open;
        self.phrase_was_open = phrase_open;
        self.text_open.set(text_open);
        self.phrase_open.set(phrase_open);
    }

    fn rebuild_thumbs(&mut self) {
        let sources: Vec<_> = self
            .rows
            .iter()
            .map(|row| (row.thumb.clone(), row.has_thumb))
            .collect();
        let mut thumbs = Vec::with_capacity(sources.len());
        for (thumb, present) in sources {
            thumbs.push(self.cached_image(&thumb, present));
        }
        self.thumbs = Arc::new(thumbs);
    }

    fn sync_preview(&mut self, frame: &PopupFrame) {
        if !frame.preview_has_image || frame.preview_loading {
            self.preview = None;
            self.preview_key = 0;
            self.preview_hires_asked = false;
            return;
        }
        let key = image_key(&frame.preview_image);
        if key == 0 {
            self.preview = None;
            return;
        }
        if key != self.preview_key {
            self.preview = raster(&frame.preview_image);
            self.preview_key = key;
            // 新图：首屏解码偏窄，高 DPI 下糊。立刻要一版高清（逻辑层按 zoom 阈值触发）。
            self.preview_hires_asked = false;
        }
        if !self.preview_hires_asked && frame.preview_img_w > 0.0 && frame.preview_img_w < 1200.0 {
            self.preview_hires_asked = true;
            self.send(AppEvt::PreviewZoom(1.2));
        }
    }

    fn cached_image(&mut self, data: &logic::ImageData, present: bool) -> Option<Arc<RenderImage>> {
        if !present {
            return None;
        }
        let key = image_key(data);
        if key == 0 {
            return None;
        }
        if let Some(img) = self.images.get(&key) {
            return Some(img.clone());
        }
        let img = raster(data)?;
        if self.images.len() >= 256 {
            self.images.clear();
        }
        self.images.insert(key, img.clone());
        Some(img)
    }

    fn note_resize(&mut self, window: &Window) {
        if !self.visible {
            return;
        }
        if self.suppress_resize > 0 {
            self.suppress_resize -= 1;
            return;
        }
        let bounds = window.bounds().size;
        let w = bounds.width.as_f32();
        let h = bounds.height.as_f32();
        if (w - self.frame.width).abs() < 16.0 && (h - self.frame.height).abs() < 16.0 {
            return;
        }
        if (w - self.last_resize.0).abs() < 1.0 && (h - self.last_resize.1).abs() < 1.0 {
            return;
        }
        self.last_resize = (w, h);
        // 主弹窗目前没有用户拖拽改尺寸；这里若把 SetWindowPos/DPI 反馈写回
        // settings，会很快膨胀到 1200×900，下一次呼出再乘 DPI 铺满整屏。
        // 真要支持改尺寸时再开 PopupResized，并且只认「用户手势」触发的变化。
        let _ = window;
    }
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        fps_tick("popup");
        self.note_resize(window);
        if !self.visible {
            return div().size_full();
        }
        // 飞入动画：t 用单调时钟算，帧由 request_animation_frame 跟随 vsync 排。
        // 不再用 16ms 定时器——Win32 定时器默认 15.6ms 精度，步进会抖成 30fps。
        if self.intro_gen != 0 && self.intro_t < 1.0 {
            let el = self.intro_started.elapsed().as_secs_f32() / INTRO_SECS;
            self.intro_t = el.clamp(0.0, 1.0);
            if el < 1.0 {
                window.request_animation_frame();
            }
        }
        // 列表整行吸附：跟 vsync 逐帧 set_offset，easeOutQuint，与预览宽度补间同一手感。
        if let Some(tw) = self.list_snap {
            let dur = LIST_SNAP_ANIM_MS as f32 / 1000.0;
            let t = (tw.started.elapsed().as_secs_f32() / dur).clamp(0.0, 1.0);
            let e = 1.0 - (1.0 - t).powi(5);
            let y = tw.from_y + (tw.to_y - tw.from_y) * e;
            let off = gpui_kit::base::ScrollbarHandle::offset(&self.scroll);
            gpui_kit::base::ScrollbarHandle::set_offset(
                &self.scroll,
                point(off.x, px(y)),
            );
            if let Some(n) = self.notch.as_mut() {
                n.rendered_y = y;
            }
            if t >= 1.0 {
                self.list_snap = None;
            } else {
                window.request_animation_frame();
            }
        }
        if self.insert_anim_id != 0 && !self.insert_anim_text.is_empty() {
            let el = self.insert_anim_started.elapsed().as_secs_f32() / INSERT_FLY_SECS;
            self.insert_anim_t = el.clamp(0.0, 1.0);
            if el >= 1.0 {
                self.insert_anim_id = 0;
                self.insert_anim_text.clear();
                self.insert_anim_t = 1.0;
            } else {
                window.request_animation_frame();
            }
        }
        // 诊断探针（环境变量 CLIPX_ACRYLIC_PROBE）：
        // 1 = 空窗 + legacy 亚克力；2 = 空窗 + 关掉 backdrop/accent。
        if let Ok(mode) = std::env::var("CLIPX_ACRYLIC_PROBE") {
            let msg = if mode == "2" {
                "probe2: 无亚克力。若见清晰桌面=swapchain透明OK；若仍实心=别处在填色"
            } else {
                "probe1: legacy亚克力。若见模糊桌面=通了；实心灰=Accent被DComp盖住"
            };
            return div()
                .size_full()
                .bg(transparent_black())
                .border_1()
                .border_color(rgba_hex(0x139493, 0xAA))
                .child(
                    div()
                        .p(px(16.))
                        .text_size(px(13.))
                        .text_color(rgba_hex(0x139493, 0xFF))
                        .child(msg),
                );
        }
        let pal = self.pal();
        let rows = self.rows.clone();
        let thumbs = self.thumbs.clone();
        let total = rows.len();
        let selected = self.frame.selected;
        let base = self.frame.row_base;
        let row_h = self.row_px();
        let tile = self.frame.ui_layout.eq_ignore_ascii_case("Tile");
        let seen = self.seen_top.clone();
        let hold = self.hold_scroll.clone();
        let tx = self.evt_tx.clone();
        let entity = cx.entity();
        let insert_anim_gen = self.insert_anim_gen;
        let insert_anim_id = self.insert_anim_id;
        let insert_anim_text = self.insert_anim_text.clone();
        let insert_anim_t = self.insert_anim_t.clamp(0.0, 1.0);
        let list_gen = self.list_gen;
        // list 的闭包会消费 entity，这里单独留一份给列表视口 canvas。
        let list_bounds_entity = entity.clone();
        let list = if total == 0 {
            div()
                .p(px(16.))
                .text_size(px(13.))
                .text_color(ink_muted(pal))
                .child(if self.frame.search_active {
                    t("没有匹配")
                } else {
                    t("剪贴板还是空的")
                })
                .into_any_element()
        } else if tile {
            // 平铺：每行 uniform_list 槽位塞两张卡，对齐设计稿 2 列 grid。
            let slots = total.div_ceil(2);
            let tile_h = (row_h * 1.85).max(96.0);
            uniform_list(("clipx-tiles", list_gen), slots, move |range, _, _| {
                let mut first = seen.get();
                if range.end.saturating_sub(range.start) > 0 {
                    let start = base + (range.start as i32) * 2;
                    if hold.get() {
                        if start == seen.get() {
                            hold.set(false);
                        }
                    } else if seen.get() != start {
                        seen.set(start);
                        let _ = tx.send(AppEvt::ListScrolled(start));
                    }
                    first = seen.get();
                }
                let mut items = Vec::with_capacity(range.len());
                for slot in range {
                    let left = slot * 2;
                    let right = left + 1;
                    let mut row = div()
                        .id(("clipx-tile-row", slot))
                        .h(px(tile_h))
                        .px(px(10.))
                        .pb(px(8.))
                        .flex()
                        .gap(px(8.));
                    if left < rows.len() {
                        let thumb = thumbs.get(left).and_then(|item| item.clone());
                        row = row.child(
                            div().flex_1().min_w(px(0.)).child(tile_view(
                                &rows[left],
                                left,
                                thumb,
                                rows[left].idx == selected,
                                first,
                                tile_h - 8.0,
                                pal,
                                entity.clone(),
                            )),
                        );
                    }
                    if right < rows.len() {
                        let thumb = thumbs.get(right).and_then(|item| item.clone());
                        row = row.child(
                            div().flex_1().min_w(px(0.)).child(tile_view(
                                &rows[right],
                                right,
                                thumb,
                                rows[right].idx == selected,
                                first,
                                tile_h - 8.0,
                                pal,
                                entity.clone(),
                            )),
                        );
                    } else {
                        row = row.child(div().flex_1().min_w(px(0.)));
                    }
                    items.push(row);
                }
                items
            })
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        } else {
            uniform_list(("clipx-rows", list_gen), total, move |range, _, _| {
                let mut first = seen.get();
                if range.end.saturating_sub(range.start) > 1 {
                    let start = base + range.start as i32;
                    if hold.get() {
                        // 视口跟上逻辑层要的首行一致之后才恢复回传，避免呼出第一帧把旧滚动位写回去。
                        if start == seen.get() {
                            hold.set(false);
                        }
                    } else if seen.get() != start {
                        seen.set(start);
                        let _ = tx.send(AppEvt::ListScrolled(start));
                    }
                    first = seen.get();
                }
                let mut items = Vec::with_capacity(range.len());
                for pos in range {
                    let row = &rows[pos];
                    let thumb = thumbs.get(pos).and_then(|item| item.clone());
                    items.push(row_view(
                        row,
                        pos,
                        thumb,
                        row.idx == selected,
                        first,
                        row_h,
                        pal,
                        entity.clone(),
                        insert_anim_gen,
                        insert_anim_id,
                        insert_anim_t,
                    ));
                }
                items
            })
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };

        // 对照原生 Win+V：桌面仍要透一点，但列表时间/序号必须可读。
        // 着色层与 overflow 拆开（同 spike）：overflow_hidden 不跟半透明 bg 绑在同一节点上。
        // 以前 tint 过薄（浅色 0x08~0x10），亮壁纸下右侧 muted 文字直接洗白。
        let base_a: u8 = if pal.glass {
            if pal.dark { 0x5A } else { 0x48 }
        } else if pal.dark {
            0x78
        } else {
            0x62
        };
        let a = (self.effective_opacity().clamp(0.45, 1.0) * f64::from(base_a)) as u8;
        let a = backdrop_alpha(a, pal);
        let tint = if pal.dark {
            rgba_hex(0x1A1D22, a)
        } else {
            rgba_hex(0xFCFDFE, a)
        };
        let radius = pal.radius_panel();
        let body = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .rounded(px(radius))
            .overflow_hidden()
            .child(card_sheen(pal))
            .child(self.header(cx))
            .child(self.search_line())
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .relative()
                    // 滚轮停手后把半行偏移平滑吸附到整条目；不拦截原生滚动。
                    .on_scroll(cx.listener(
                        |this, event: &ScrollEvent, window, cx| {
                            this.trace_wheel(event);
                            if event.delta.precise() {
                                // 触控板/精密像素设备：保留原生惯性，停手后再吸附整行。
                                this.schedule_list_snap(cx);
                            } else {
                                // 鼠标刻度滚轮：按条目量化行走，避免半行与反向回弹。
                                this.handle_notch_wheel(event, window, cx);
                            }
                        },
                    ))
                    // 记录列表视口的窗口坐标：右键菜单靠它把点击位置换算成行号。
                    .child(
                        canvas(
                            {
                                let entity = list_bounds_entity.clone();
                                move |bounds, _, cx| {
                                    let b = (
                                        bounds.origin.x.as_f32(),
                                        bounds.origin.y.as_f32(),
                                        bounds.size.width.as_f32(),
                                        bounds.size.height.as_f32(),
                                    );
                                    entity.update(cx, |this, _| {
                                        if this.list_bounds != Some(b) {
                                            this.list_bounds = Some(b);
                                        }
                                    });
                                }
                            },
                            |_bounds, (), _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(list)
                    .when(total > 0, |this| {
                        // OD 细滚动条：9px 命中轨道全透明，5px thumb 右/上下留 3px，
                        // 全圆角；滚动/悬停时由 gpui-base 自动淡入，idle 淡出。
                        // rows 与 tiles 共用同一个 UniformListScrollHandle，一处挂载即可。
                        let thumb_rgb = if pal.dark { 0x9FB0C0 } else { 0x788492 };
                        let (a, a_hover, a_active) = if pal.dark {
                            (0x66u8, 0x8Cu8, 0xA6u8)
                        } else {
                            (0x73u8, 0x99u8, 0xB8u8)
                        };
                        let thumb = |alpha: u8| {
                            move |t: gpui_kit::base::ScrollbarThumbStyle| {
                                t.bg(rgba_hex(thumb_rgb, alpha))
                                    .width(px(5.))
                                    .inset(px(3.))
                                    .radius(px(999.))
                                    .min_length(px(32.))
                            }
                        };
                        let track = |t: gpui_kit::base::ScrollbarTrackStyle| {
                            t.bg(transparent_black()).width(px(9.))
                        };
                        this.child(
                            gpui_kit::base::Scrollbar::vertical(&self.scroll)
                                .mode(gpui_kit::base::ScrollbarMode::Scrolling)
                                .styles(|s| {
                                    s.track(track)
                                        .track_hover(track)
                                        .track_active(track)
                                        .thumb(thumb(a))
                                        .thumb_hover(thumb(a_hover))
                                        .thumb_active(thumb(a_active))
                                }),
                        )
                    })
                    .when(
                        insert_anim_gen != 0 && !insert_anim_text.is_empty(),
                        |this| {
                            let text = insert_anim_text.clone();
                            let gen = insert_anim_gen;
                            // ease_out_quint 近似：1 - (1-t)^5
                            let u = 1.0 - (1.0 - insert_anim_t).powi(5);
                            let x = 160.0 * (1.0 - u);
                            let op = if insert_anim_t >= 0.98 {
                                0.0
                            } else if insert_anim_t < 0.7 {
                                1.0
                            } else {
                                ((1.0 - insert_anim_t) / 0.3).clamp(0.0, 1.0)
                            };
                            this.child(
                                div()
                                    .id(("clipx-insert-fly", gen))
                                    .absolute()
                                    .top(px(6.))
                                    .left(px(12.0 + x))
                                    .h(px(28.))
                                    .max_w(px(220.))
                                    .px(px(10.))
                                    .rounded(px(8.))
                                    .bg(rgba_hex(pal.mode, 0xEE))
                                    .border_1()
                                    .border_color(rgba_hex(0xFFFFFF, 0x22))
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .opacity(op)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(paint(0xFFFFFF))
                                    .child(text),
                            )
                        },
                    ),
            )
            .child(self.footer(cx));
        let mut card = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            // 半径交给 DWM；这里对齐视觉，不在着色层上 overflow。
            .rounded(px(radius))
            .bg(tint)
            .border_1()
            // 浅色卡面用深色发丝线；以前用浅白边框，深色壁纸下整圈会发光，
            // 圆角处只露出一段弧，看着像「多余的 L 形白边」。
            .border_color(if pal.dark {
                rgba_hex(0xFFFFFF, 0x1C)
            } else {
                rgba_hex(0x0F172A, 0x22)
            })
            .when(
                std::env::var("CLIPX_DEBUG_ROOT").ok().as_deref() == Some("1"),
                |d| d.border_2().border_color(rgba_hex(0xFF0000, 0xFF)),
            )
            .on_mouse_move(cx.listener(|this, _event: &MouseMoveEvent, window, _cx| {
                this.drag_move(window);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag_origin = None),
            )
            .child(body);

        // 入场：淡入 + 上浮 6px。t 走单调时钟，帧由 request_animation_frame 排，
        // 另有一个兜底定时器保证一定收尾（见 apply 里的 intro 收尾任务）。
        if self.intro_t < 1.0 {
            let e = 1.0 - (1.0 - self.intro_t).powi(3);
            card = card
                .relative()
                .top(px((1.0 - e) * INTRO_RISE))
                .opacity(0.55 + 0.45 * e);
        }

        if self.frame.text_edit_open {
            card = card.child(self.text_editor(cx));
        } else if self.frame.phrase_edit_open {
            card = card.child(self.phrase_editor(cx));
        }
        if self.filter_menu_open {
            card = card.child(self.type_menu(cx));
        }
        if self.appearance_open {
            card = card.child(self.appearance_menu(cx));
        }
        if self.more_menu_open {
            card = card.child(self.more_menu(cx));
        }
        if self.help_open {
            card = card.child(self.help_sheet(cx));
        }
        if self.frame.menu_visible {
            card = card.child(self.menu(cx));
        }
        self.pending_show = false;
        card
    }
}

impl Popup {
    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let count = self.frame.item_count.clone();
        let pal = self.pal();
        let mode = self.frame.batch_mode.clone();
        let filter = self.frame.filter_label.clone();
        let filter_on = !matches!(filter.as_str(), "全部" | "");
        div()
            .h(px(44.))
            .flex_shrink_0()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(5.))
            .child(
                div()
                    .id("clipx-drag")
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .min_w(px(0.))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, {
                        let entity = entity.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, _| this.begin_drag());
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink(pal))
                            .child(t("剪贴板")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(header_ink(pal, false))
                            .child(count),
                    ),
            )
            .child(div().flex_1().min_w(px(8.)))
            // 模式放到顶栏，底栏腾给快捷键 / 页码 / 解锁。
            .child(mode_switch(
                &mode,
                pal,
                entity.clone(),
                self.mode_anim_from,
                self.mode_anim_to,
                self.mode_anim_gen,
                self.frame.batch_pinned,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    // 顶栏新增钉住按钮后更紧凑：图标 24×24 与筛选/模式控件同高，
                    // 组内间距 4px，给队列胶囊留出位置（默认 422 宽也不会挤掉项）。
                    .gap(px(4.))
                    .when(self.frame.queue_count > 0 || self.frame.queue_view, |this| {
                        let entity_t = entity.clone();
                        let entity_c = entity.clone();
                        let active = self.frame.queue_view;
                        let n = self.frame.queue_count;
                        this.child(
                            div()
                                .id("clipx-queue-pill")
                                // 与分段控件同一套「主色淡底 + 同色细边 + 主色字」语言；
                                // 不再是白底蓝圈（像孤立的单选按钮）。两位数自动撑宽。
                                .min_w(px(22.))
                                .h(px(20.))
                                .px(px(6.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .bg(if active {
                                    paint(pal.mode)
                                } else {
                                    rgba_hex(pal.mode, if pal.dark { 0x30 } else { 0x1F })
                                })
                                .border_1()
                                .border_color(if active {
                                    rgba_hex(0xFFFFFF, 0x33)
                                } else {
                                    rgba_hex(pal.mode, if pal.dark { 0x66 } else { 0x47 })
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if active {
                                    paint(0xFFFFFF)
                                } else {
                                    paint(mode_ink(pal.mode, pal.dark))
                                })
                                .child(format!("{n}"))
                                .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                                    // 双击 = 清空队列；单击 = 进入/退出队列视图。
                                    let dbl = event.click_count >= 2;
                                    entity_t.update(cx, |this, _| {
                                        this.send(if dbl {
                                            AppEvt::QueueClear
                                        } else {
                                            AppEvt::QueueViewToggle
                                        })
                                    });
                                    cx.stop_propagation();
                                })
                                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                                    entity_c.update(cx, |this, _| this.send(AppEvt::QueueClear));
                                    cx.stop_propagation();
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("clipx-filter-btn")
                            .h(px(24.))
                            .px(px(6.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(if filter_on {
                                paint(pal.accent_ink)
                            } else {
                                ink_secondary(pal)
                            })
                            .bg(if filter_on || self.filter_menu_open {
                                rgba_hex(pal.mode, 0x33)
                            } else {
                                rgba_hex(pal.surface, 0xAA)
                            })
                            .border_1()
                            .border_color(if filter_on {
                                rgba_hex(pal.accent_ink, 0x55)
                            } else {
                                rgba_hex(pal.border, if pal.dark { 0x40 } else { 0x66 })
                            })
                            .hover(|style| style.bg(paint(pal.hover)))
                            .child(localize_filter_label(&filter))
                            .child(
                                div()
                                    .text_size(px(9.))
                                    .text_color(ink_muted(pal))
                                    .child("▾"),
                            )
                            .on_mouse_down(MouseButton::Left, {
                                let entity = entity.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.filter_menu_open = !this.filter_menu_open;
                                        if this.filter_menu_open {
                                            this.appearance_open = false;
                                            this.more_menu_open = false;
                                            this.help_open = false;
                                        }
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                }
                            }),
                    )
                    .child(icon_button(
                        "clipx-appearance",
                        mark(IconName::Palette, header_ink(pal, true), 14.5),
                        self.appearance_open,
                        pal,
                        {
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.appearance_open = !this.appearance_open;
                                    if this.appearance_open {
                                        this.filter_menu_open = false;
                                        this.more_menu_open = false;
                                        this.help_open = false;
                                    }
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child({
                        let pinned = self.frame.window_pinned;
                        icon_button(
                            "clipx-pin-btn",
                            mark(
                                if pinned { IconName::Pin } else { IconName::PinOff },
                                if pinned {
                                    paint(pal.accent_ink)
                                } else {
                                    header_ink(pal, true)
                                },
                                14.5,
                            ),
                            pinned,
                            pal,
                            {
                                let entity = entity.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, _| this.send(AppEvt::PinWindow));
                                    cx.stop_propagation();
                                }
                            },
                        )
                    })
                    .child(icon_button(
                        "clipx-more-btn",
                        mark(IconName::EllipsisVertical, header_ink(pal, true), 14.5),
                        self.more_menu_open,
                        pal,
                        {
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.more_menu_open = !this.more_menu_open;
                                    if this.more_menu_open {
                                        this.filter_menu_open = false;
                                        this.appearance_open = false;
                                        this.help_open = false;
                                    }
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                        },
                    )),
            )
    }

    fn search_line(&self) -> impl IntoElement {
        let pal = self.pal();
        // 对齐 Slint：空查询不画搜索条，列表自动占满这一段，窗口才清爽。
        // 打字后 search_active 变 true，再画出占满整行的搜索框。
        if self.frame.search_text.is_empty() {
            return div().h(px(0.)).flex_shrink_0().into_any_element();
        }
        // `Ctrl+A` 的整串选中没有逐字符光标模型（见 docs/KEYMAP.md §5），
        // 所以选中态只能画成「整条搜索框变成选中色 + 主色描边」：
        // 不做这个反馈，用户按了 Ctrl+A 屏幕上一个像素都不变，只能靠「接着打字被替换」
        // 去猜自己选没选中——那就是本次要修的体验问题本身。
        let picked = self.frame.query_sel;
        let focused = self.search_focused;
        // OD 聚焦规格：聚焦时字段抬到卡片白底 + accent 细边，外圈再套 2px 软环。
        // 不依赖 box-shadow（本 gpui 版本未使用、合成行为不确定）：用恒为 2px 的
        // padding 环容器铺低 alpha accent 等价外扩环。padding 恒定，聚焦/失焦切换
        // 不会让输入框尺寸或文字位置跳动，只是环色与字段底色变化。
        let ring_a: u8 = if picked {
            if pal.dark { 0x33 } else { 0x29 }
        } else if focused {
            if pal.dark { 0x2E } else { 0x1F }
        } else {
            0x00
        };
        let field_bg = if picked {
            rgba_hex(pal.mode, if pal.dark { 0x38 } else { 0x24 })
        } else if focused {
            paint(pal.card)
        } else {
            paint(pal.surface)
        };
        let field_border = if picked {
            rgba_hex(pal.mode, 0xCC)
        } else if focused {
            rgba_hex(pal.mode, if pal.dark { 0x80 } else { 0x66 })
        } else {
            rgba_hex(pal.border, if pal.dark { 0x40 } else { 0x66 })
        };
        div()
            .h(px(40.))
            .px(px(10.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .rounded(px(10.))
                    .p(px(2.))
                    .bg(rgba_hex(pal.mode, ring_a))
                    .child(
                        div()
                            .w_full()
                            .rounded(px(8.))
                            .bg(field_bg)
                            .border_1()
                            .border_color(field_border)
                            .px(px(2.))
                            .child(
                                Input::new(&self.search)
                                    .appearance(false)
                                    .cleanable(true)
                                    .h(px(30.))
                                    .w_full(),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let page = footer_page_label(
            self.frame.selected,
            self.frame.first_visible,
            self.frame.total_count,
            self.frame.row_height_px,
            self.frame.height,
        );
        div()
            .h(px(40.))
            .flex_shrink_0()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            // 分隔线用深色发丝线：浅色 separator 铺在半透明卡片上会变成一条亮白线。
            .border_t_1()
            .border_color(if pal.dark {
                rgba_hex(0xFFFFFF, 0x12)
            } else {
                rgba_hex(0x0F172A, 0x18)
            })
            .child(
                div()
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xB8 }))
                    .child(kbd_chip("↑", pal))
                    .child(kbd_chip("↓", pal))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child(t("选择")),
                    )
                    .child(kbd_chip("↵", pal))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child(t("粘贴")),
                    )
                    .child(kbd_chip(t("空格"), pal))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child(t("预览")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(ink_muted(pal))
                            .child(page),
                    ),
            )
            // 解锁挪到右下角，解锁态实心显示「已解锁」。
            .child(vault_chip(
                &self.frame.vault_label,
                self.frame.vault_unlocked,
                self.frame.vault_busy,
                &self.frame.vault_busy_label,
                pal,
                entity,
            ))
    }

    fn type_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let current = self.frame.filter_label.clone();
        let rows: &[(&str, &str, IconName)] = &[
            ("all", "全部", IconName::Clipboard),
            ("text", "文本", IconName::Type),
            ("code", "代码", IconName::Code),
            ("image", "图片", IconName::Image),
            ("link", "链接", IconName::Link),
            ("color", "颜色", IconName::Pipette),
            ("files", "文件", IconName::Folder),
            ("phrase", "短语", IconName::Zap),
        ];
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(MouseButton::Left, {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.filter_menu_open = false;
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .absolute()
                    .top(px(44.))
                    .right(px(78.))
                    .w(px(188.))
                    .rounded(px(12.))
                    .bg(rgba_hex(pal.card, if pal.dark { 0xF2 } else { 0xF8 }))
                    .border_1()
                    .border_color(rgba_hex(pal.border, 0xAA))
                    .py(px(6.))
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px(px(12.))
                            .pb(px(4.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink(pal))
                                    .child(t("类型")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(ink_muted(pal))
                                    .child(t("筛选")),
                            ),
                    )
                    .children(rows.iter().enumerate().map(|(i, (key, label, icon))| {
                        // 「来源 · xx」只精确匹配当前文案，不高亮「全部」。
                        let on = current == *label;
                        let key = (*key).to_string();
                        let entity = entity.clone();
                        div()
                            .id(("clipx-type", i))
                            .mx(px(6.))
                            .px(px(8.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .bg(if on {
                                rgba_hex(pal.mode, 0x33)
                            } else {
                                transparent_black()
                            })
                            .hover(|style| style.bg(paint(pal.hover)))
                            .child(mark(
                                *icon,
                                if on {
                                    paint(pal.accent_ink)
                                } else {
                                    ink_secondary(pal)
                                },
                                14.,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.))
                                    .text_color(if on {
                                        paint(pal.accent_ink)
                                    } else {
                                        ink(pal)
                                    })
                                    .child(t(*label)),
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.filter_menu_open = false;
                                    this.send(AppEvt::FilterSet(key.clone()));
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            })
                    })),
            )
    }

    fn more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let items: &[(&str, &str, bool)] = &[
            ("settings", t("设置"), false),
            ("about", t("关于剪贴板"), false),
            ("help", t("快捷键"), false),
            ("clear", t("清除未固定"), true),
        ];
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(MouseButton::Left, {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.more_menu_open = false;
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .absolute()
                    .top(px(44.))
                    .right(px(12.))
                    .w(px(188.))
                    .rounded(px(12.))
                    .bg(rgba_hex(pal.card, if pal.dark { 0xF2 } else { 0xF8 }))
                    .border_1()
                    .border_color(rgba_hex(pal.border, 0xAA))
                    .py(px(6.))
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(items.iter().enumerate().map(|(i, (key, label, danger))| {
                        let key = (*key).to_string();
                        let danger = *danger;
                        let entity = entity.clone();
                        let mut row = div()
                            .id(("clipx-more", i))
                            .mx(px(6.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if danger {
                                paint(pal.danger)
                            } else {
                                ink(pal)
                            })
                            .hover(|style| style.bg(paint(pal.hover)))
                            .child(*label)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.more_menu_open = false;
                                    match key.as_str() {
                                        "settings" => this.send(AppEvt::OpenPlugin),
                                        "about" => {
                                            this.send(AppEvt::OpenPluginAt("about".into()))
                                        }
                                        "help" => {
                                            this.help_open = true;
                                            this.appearance_open = false;
                                            this.filter_menu_open = false;
                                        }
                                        "clear" => {
                                            this.send(AppEvt::CfgAction("clear_unpinned".into()))
                                        }
                                        _ => {}
                                    }
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            });
                        if i == 3 {
                            // 快捷键与清除之间加分隔：用外层包一层不够直观，这里靠间距区分。
                            row = row.mt(px(2.));
                        }
                        row
                    })),
            )
    }

    fn appearance_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let theme_key = self.frame.ui_theme.clone();
        let material = self.frame.ui_material.clone();
        let layout = self.frame.ui_layout.clone();
        let density = self.frame.ui_density.clone();
        let accent = self.frame.ui_accent;
        let accents: &[(u32, &str)] = &[
            (0x139493, t("青绿")),
            (0x0F6CBD, t("雾蓝")),
            (0x7C5CFC, t("靛紫")),
            (0xE11D48, t("玫红")),
            (0xD97706, t("琥珀")),
            (0x059669, t("翠绿")),
        ];
        div()
            .absolute()
            .inset_0()
            .on_mouse_down(MouseButton::Left, {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.appearance_open = false;
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .absolute()
                    .top(px(44.))
                    .right(px(12.))
                    .w(px(268.))
                    .rounded(px(14.))
                    .bg(rgba_hex(pal.card, if pal.dark { 0xF2 } else { 0xF8 }))
                    .border_1()
                    .border_color(rgba_hex(pal.border, 0xAA))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink(pal))
                                    .child(t("外观")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(ink_muted(pal))
                                    .child(t("本机")),
                            ),
                    )

                    .child(pref_group(
                        "主题",
                        &[("Light", "浅色"), ("Dark", "深色"), ("System", "跟随")],
                        &theme_key,
                        "theme",
                        pal,
                        entity.clone(),
                    ))
                    .child(pref_group(
                        "窗口材质",
                        &[("Acrylic", "亚克力"), ("Glass", "液态玻璃")],
                        &material,
                        "material",
                        pal,
                        entity.clone(),
                    ))
                    .child(pref_group(
                        "布局",
                        &[("List", "列表"), ("Tile", "平铺")],
                        &layout,
                        "layout",
                        pal,
                        entity.clone(),
                    ))
                    .child(pref_group(
                        "密度",
                        &[
                            ("Compact", "紧凑"),
                            ("Standard", "适中"),
                            ("Relaxed", "宽松"),
                        ],
                        &density,
                        "density",
                        pal,
                        entity.clone(),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(ink_muted(pal))
                                    .child(t("主题色")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .children(accents.iter().enumerate().map(|(i, (color, _label))| {
                                        let on = *color == accent;
                                        let color = *color;
                                        let entity = entity.clone();
                                        div()
                                            .id(("clipx-accent", i))
                                            .w(px(22.))
                                            .h(px(22.))
                                            .rounded(px(11.))
                                            .bg(paint(color))
                                            .border_2()
                                            .border_color(if on {
                                                paint(0xFFFFFF)
                                            } else {
                                                rgba_hex(color, 0x40)
                                            })
                                            .when(on, |this| {
                                                this.border_color(paint(pal.accent_ink))
                                            })
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                entity.update(cx, |this, _| {
                                                    this.send(AppEvt::AppearancePref {
                                                        key: "accent".into(),
                                                        value: format!("#{color:06X}"),
                                                    });
                                                });
                                                cx.stop_propagation();
                                            })
                                    })),
                            ),
                    )
                    .child({
                        let opacity = self.effective_opacity();
                        let pct = ((opacity - 0.4) / 0.6 * 100.0).round() as i32;
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(ink_muted(pal))
                                            .child(t("透明度")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ink(pal))
                                            .child(format!("{pct}%")),
                                    ),
                            )
                            .child(
                                Slider::new(&self.opacity_slider)
                                    .horizontal()
                                    .accessibility_label(t("弹窗透明度"))
                                    .w_full()
                                    .h(px(22.)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(ink_muted(pal))
                                    .child(t("40% – 100%，拖动即时预览")),
                            )
                    })
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .whitespace_normal()
                            .child(t("主题、材质、布局和密度互相独立，可自由组合；主题色默认青绿 #139493。")),
                    ),
            )
    }

    fn help_sheet(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(32.))
            .flex()
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .on_mouse_down(MouseButton::Left, {
                        let entity = entity.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.help_open = false;
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                    }),
            )
            .child(
                div()
                    .w(px(292.))
                    .h_full()
                    .flex_shrink_0()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .bg(paint(pal.surface))
                    .border_l_1()
                    .border_color(paint(pal.separator))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(ink(pal))
                            .child(t("快捷键")),
                    )
                    .children(HELP_LINES.iter().map(|line| {
                        div()
                            .text_size(px(12.))
                            .text_color(ink_secondary(pal))
                            .whitespace_normal()
                            .child(t(*line))
                    })),
            )
            .with_animation(
                "clipx-help",
                Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                |this, t| this.opacity(t).relative().left(px((1.0 - t) * 14.)),
            )
    }

    fn text_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        overlay_card(
            pal,
            t("编辑文本"),
            t("Ctrl+Enter 保存"),
            div().flex_1().min_h(px(0.)).child(
                Textarea::new(&self.text).h(px(220.)).appearance(true),
            ),
            {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, _| {
                        this.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::CtrlEnter))
                    });
                }
            },
            move |_, _, cx| {
                entity.update(cx, |this, _| {
                    this.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Esc))
                });
            },
        )
    }

    fn phrase_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let preview = self.frame.phrase_edit_preview.clone();
        overlay_card(
            pal,
            t("设为短语"),
            t("Enter 保存"),
            div().flex().flex_col().gap(px(8.)).child(
                div()
                    .text_size(px(12.))
                    .text_color(ink_muted(pal))
                    .child(preview),
            ).child(Input::new(&self.phrase).appearance(true).h(px(32.))),
            {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, _| {
                        this.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Enter))
                    });
                }
            },
            move |_, _, cx| {
                entity.update(cx, |this, _| {
                    this.send(AppEvt::Key(crate::keyboard_hook::KeyEvt::Esc))
                });
            },
        )
    }

    fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal();
        let entity = cx.entity();
        let rows = self.frame.menu_rows.clone();
        let panel_w = 228.0f32;
        // 菜单高度按行数算：原来只 clamp 到「40px」，贴底右键时面板下半截会被窗口裁掉。
        let panel_h = rows.len() as f32 * 34.0 + 12.0;
        // frame.width 含两侧各 16px 阴影，实际卡片宽是 outer_size().0；
        // 用 frame.width 会把菜单右缘顶出窗口，贴右边右键就被裁掉。
        let win_w = self.outer_size().0;
        let x = self
            .menu_pos
            .x
            .as_f32()
            .clamp(8.0, (win_w - panel_w - 8.0).max(8.0));
        let y = self
            .menu_pos
            .y
            .as_f32()
            .clamp(8.0, (self.frame.height - panel_h - 8.0).max(8.0));
        div()
            .id("clipx-menu-layer")
            .absolute()
            .inset_0()
            // 挡住列表 hover：不 occlude 的话命中会穿到后面那一行。
            .occlude()
            .on_mouse_down(MouseButton::Left, {
                let entity = entity.clone();
                move |_, _, cx| {
                    entity.update(cx, |this, _| this.send(AppEvt::MenuClose));
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let entity = entity.clone();
                move |event, _, cx| {
                    // 菜单开着时右击另一行：直接在该行重开菜单，不用先左键关掉再右键。
                    let mx = event.position.x.as_f32();
                    let my = event.position.y.as_f32();
                    entity.update(cx, |this, _| {
                        // 位置必须跟着这一次点击走，否则菜单会留在上一行的位置。
                        this.menu_pos = event.position;
                        let mut target = None;
                        if let Some((bx, by, bw, bh)) = this.list_bounds {
                            if mx >= bx && mx <= bx + bw && my >= by && my <= by + bh {
                                if !this.frame.ui_layout.eq_ignore_ascii_case("Tile") {
                                    let row_h = this.row_px();
                                    let pos = ((my - by) / row_h).floor() as i32;
                                    target = Some(this.frame.row_base + pos.max(0));
                                }
                            }
                        }
                        match target {
                            Some(i) => this.send(AppEvt::MenuRequest(i)),
                            None => this.send(AppEvt::MenuClose),
                        }
                    });
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .id("clipx-menu-panel")
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(panel_w))
                    .py(px(6.))
                    .rounded(px(10.))
                    // 跟上窗口材质：半透明卡面，不要一块死白。
                    .bg(rgba_hex(
                        if pal.dark { 0x1B2027 } else { 0xFFFFFF },
                        if pal.dark { 0xE8 } else { 0xEA },
                    ))
                    .border_1()
                    .border_color(if pal.dark {
                        rgba_hex(0xFFFFFF, 0x1C)
                    } else {
                        rgba_hex(0x0F172A, 0x22)
                    })
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        let entity = entity.clone();
                        let action = row.action.clone();
                        let danger = row.danger;
                        let hot = row.hot;
                        let caption = menu_caption(&row.action, &row.label);
                        let icon = menu_icon(&row.action);
                        let icon_color = if danger {
                            paint(pal.danger)
                        } else if hot {
                            paint(pal.accent_ink)
                        } else {
                            ink_secondary(pal)
                        };
                        let text_color = if danger {
                            paint(pal.danger)
                        } else {
                            ink(pal)
                        };
                        div()
                            .id(("clipx-menu", index))
                            .mx(px(4.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .bg(if hot {
                                paint(pal.selected)
                            } else {
                                transparent_black()
                            })
                            .hover(|style| {
                                if hot {
                                    style.bg(paint(pal.selected))
                                } else {
                                    style.bg(paint(pal.hover))
                                }
                            })
                            .child(mark(icon, icon_color, 14.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(12.))
                                    .text_color(text_color)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(caption),
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                entity.update(cx, |this, _| {
                                    if let Some(action) = logic::parse_menu_action(&action) {
                                        this.send(AppEvt::MenuAction(action));
                                    } else {
                                        this.send(AppEvt::MenuClose);
                                    }
                                });
                                cx.stop_propagation();
                            })
                    })),
            )
    }
}

fn row_view(
    row: &PopupRow,
    pos: usize,
    thumb: Option<Arc<RenderImage>>,
    selected: bool,
    first: i32,
    row_h: f32,
    pal: Pal,
    entity: Entity<Popup>,
    insert_anim_gen: u64,
    insert_anim_id: i32,
    insert_anim_t: f32,
) -> impl IntoElement {
    let rel = row.idx - first + 1;
    let badge = if (1..=9).contains(&rel) {
        rel.to_string()
    } else {
        String::new()
    };
    let title = paint(pal.text);
    let sub_color = paint(pal.secondary);
    let pending = row.pending_delete;
    let insert_flash = insert_anim_gen != 0
        && insert_anim_id != 0
        && row.id == insert_anim_id
        && insert_anim_t < 0.98;
    let row_el = div()
        // 带上条目 id：顶行被新插入顶替时槽位必须换元素，不能只靠 pos 复用旧行。
        .id(("clipx-row", row.id as u64))
        .h(px(row_h))
        .px(px(8.))
        .py(px(2.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, {
            let entity = entity.clone();
            move |event, _, cx| {
                let index = pos as i32;
                // Shift/Ctrl：GPUI 事件（激活时准） + 键盘钩子记账位（不抢焦点时准）。
                // **Alt 只信键盘钩子记账位**：GPUI 的 `event.modifiers.alt` 来自宿主
                // 线程的 `GetKeyState`，不激活的弹窗收不到键盘消息，Alt+` 呼出时按着的
                // Alt 会一直粘在鼠标事件里 —— 之后每次点击都被当成 Alt+点击，双击粘贴
                // 变成入队、还把 batch_mode 自动切成 FIFO（现场 2026-12-11）。
                //
                // 入队手势（R5）：「功能键还按着」= Alt+左键，或呼出键（Alt/Win）没松。
                // 判定只走 `keyboard_hook::row_click_enqueues` → `modifier::held_in`
                // （docs/INTERACTIONS.md §4 的唯一仲裁），这里不再自己拼条件。
                let enqueue_gesture = crate::keyboard_hook::row_click_enqueues();
                if enqueue_gesture {
                    let t0 = std::time::Instant::now();
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "mode_debug.log",
                        &format!(
                            "row-gesture i={pos} ev_alt={} click={} {}",
                            event.modifiers.alt,
                            event.click_count,
                            crate::keyboard_hook::modifier_debug()
                        ),
                    );
                    entity.update(cx, |this, _| {
                        this.send(AppEvt::RowQueueGesture {
                            idx: pos as i32,
                            held: enqueue_gesture,
                        });
                    });
                    #[cfg(windows)]
                    if t0.elapsed().as_millis() > 5 {
                        crate::win_popup::write_data_log(
                            "perf_click.log",
                            &format!(
                                "gpui row-alt i={pos} handler={:.1}ms",
                                t0.elapsed().as_secs_f64() * 1000.0
                            ),
                        );
                    }
                    cx.stop_propagation();
                    return;
                }
                let shift = event.modifiers.shift || crate::keyboard_hook::click_shift();
                let ctrl = event.modifiers.control || crate::keyboard_hook::click_ctrl();
                #[cfg(windows)]
                crate::win_popup::append_debug_log(
                    "hotkey_debug.log",
                    &format!(
                        "row-ev evmods(sh={},ct={}) hook(sh={},ct={}) -> sh={shift} ct={ctrl} click={}",
                        event.modifiers.shift,
                        event.modifiers.control,
                        crate::keyboard_hook::click_shift(),
                        crate::keyboard_hook::click_ctrl(),
                        event.click_count
                    ),
                );
                entity.update(cx, |this, _| {
                    // 鼠标点选：后续 Selection/Frame 不做 reveal 对齐，避免半行点击跳变。
                    this.note_pointer_pick(index);
                    this.send(AppEvt::PreviewTextFocus(false));
                    // 单击/双击统一交给逻辑层按配置的「双击间隔阈值」判定，避免系统
                    // GetDoubleClickTime 固定阈值盖过用户设置。
                    this.send(AppEvt::RowClickMod { idx: index, shift, ctrl });
                });
                // 吃掉这一下。玻璃窗命中测试若落到标题区，不拦的话 DefWindowProc 会开始拖窗，第二次按下到不了行。
                cx.stop_propagation();
            }
        })
        .on_mouse_down(MouseButton::Right, {
            let entity = entity.clone();
            move |event, _, cx| {
                entity.update(cx, |this, _| {
                    this.menu_pos = event.position;
                    this.note_pointer_pick(pos as i32);
                    this.send(AppEvt::MenuRequest(pos as i32));
                });
            }
        })
        .on_mouse_down(MouseButton::Middle, {
            let entity = entity.clone();
            move |_, _, cx| {
                entity.update(cx, |this, _| this.send(AppEvt::MiddlePreview(pos as i32)));
            }
        })
        .child(
            div()
                .size_full()
                .rounded(px(pal.radius_row()))
                .relative()
                .overflow_hidden()
                .when(selected && !pending, |this| {
                    // OD 定稿：选中是近白（深色为 white 8%）浮卡 + 一圈 accent
                    // 细内描边，而不是整行灌满模式色；模式色只留给左条/序号/分组点。
                    this.bg(if pal.dark {
                        rgba_hex(0xFFFFFF, 0x14)
                    } else {
                        rgba_hex(0xFFFFFF, 0xF2)
                    })
                    .border_1()
                    .border_color(rgba_hex(
                        pal.accent_ink,
                        if pal.dark { 0x55 } else { 0x4D },
                    ))
                })
                .when(pending, |this| {
                    this.bg(if pal.dark {
                        rgba_hex(0x6E3030, 0xCC)
                    } else {
                        rgba_hex(pal.danger, 0x38)
                    })
                })
                // 多选行：底色必须在「中性行底」之后仍然可见，
                // 所以下面那条 neutral bg 要排除 picked —— 否则刚刷上就被盖掉。
                .when(!selected && row.picked, |this| {
                    this.bg(rgba_hex(pal.mode, if pal.dark { 0x4C } else { 0x3C }))
                        .border_1()
                        .border_color(rgba_hex(pal.accent_ink, 0x4A))
                })
                .when(!selected && !pending && !row.picked, |this| {
                    // 行底薄铺一层，避免时间/序号直接坐在亚克力透底上。
                    this.bg(rgba_hex(pal.surface, if pal.dark { 0x4A } else { 0x5A }))
                        .hover(|style| style.bg(rgba_hex(pal.hover, 0xAA)))
                })
                .when(selected, |this| {
                    // 左条距左 3、2.5 宽、2 圆角；行卡片实际高 = row_h - 4（上下各 2 内边距），
                    // 条高 row_h - 20，要上下居中就得 top = 8（旧值 10 会变成上 10 下 6）。
                    this.child(
                        div()
                            .absolute()
                            .left(px(3.))
                            .top(px(8.))
                            .w(px(2.5))
                            .h(px((row_h - 20.).max(8.)))
                            .rounded(px(2.))
                            .bg(paint(pal.accent_ink)),
                    )
                })
                .child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                                                .child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .child(row_icon(row.kind, thumb, selected, pal, &row.preview))
                                // 队列序号角标：统一由 queue_badge 画（小一号、细一档，
                                // 外圈缺口随选中态换色）。
                                .when(row.queue_pos > 0, |this| {
                                    this.child(queue_badge(row.queue_pos, pal))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w(px(0.))
                                        .child(hit_line(
                                            &row.hit_pre,
                                            &row.hit,
                                            &row.hit_post,
                                            &localize_preview(row.kind, &row.preview),
                                            13.,
                                            title,
                                            pal,
                                            selected,
                                        ))
                                        .when(row.sub.contains("已置顶"), |this| {
                                            this.child(mark(IconName::Pin, paint(pal.accent_ink), 11.))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w(px(0.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.))
                                                .text_color(sub_color)
                                                .child(localize_sub(&row.sub)),
                                        )
                                        .when(!row.time_ago.is_empty(), |this| {
                                            this.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(10.))
                                                    // secondary 比 muted 深一档，透底时仍可读。
                                                    .text_color(ink_secondary(pal))
                                                    .child(localize_time_ago(&row.time_ago)),
                                            )
                                        }),
                                ),
                        )
                        .child(hotkey_badge(&badge, selected, pal)),
                ),
        );
    if insert_flash {
        // 与飞入芯片同用 insert_anim_t，避免未激活窗 with_animation 冻住。
        let u = 1.0 - (1.0 - insert_anim_t.clamp(0.0, 1.0)).powi(5);
        row_el
            .opacity(0.25 + 0.75 * u)
            .relative()
            .top(px((1.0 - u) * -(row_h * 0.75)))
            .into_any_element()
    } else {
        row_el.into_any_element()
    }
}

fn hit_line(
    pre: &str,
    hit: &str,
    post: &str,
    fallback: &str,
    size: f32,
    color: Hsla,
    pal: Pal,
    selected: bool,
) -> impl IntoElement {
    // 必须显式 flex 横排：Div 默认块级，pre/hit/post 直接 child 会各占一行
    //（现场：过滤结果先单独一行显示搜索词，正文再换行，行高不够还裁掉 sub）。
    let line = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(size))
        .text_color(color);
    if hit.is_empty() {
        line.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(fallback.to_string()),
        )
    } else {
        line.child(
            div()
                .flex_shrink_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(pre.to_string()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(paint(if selected {
                    pal.highlight_on_fill
                } else {
                    pal.highlight
                }))
                .child(hit.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(post.to_string()),
        )
    }
}

fn hotkey_badge(badge: &str, selected: bool, pal: Pal) -> impl IntoElement {
    div()
        .w(px(16.))
        .flex_shrink_0()
        .flex()
        .justify_end()
        .text_size(px(11.))
        .text_color(if selected {
            paint(pal.accent_ink)
        } else {
            ink_secondary(pal)
        })
        .child(badge.to_string())
}


#[derive(Clone)]
struct PreviewAction {
    action: &'static str,
    label: &'static str,
    /// 只显示图标（copy / pin / delete）。
    icon_only: bool,
    danger: bool,
    primary: bool,
}

fn preview_actions_for(kind: i32, pinned: bool, has_ocr: bool) -> Vec<PreviewAction> {
    // 大「粘贴到前台」按钮没必要；回车/双击列表项已能粘贴。底栏留给类型操作 + 复制/置顶/删除。
    let mut out = Vec::new();
    match kind {
        1 => {
            if has_ocr {
                out.push(PreviewAction {
                    action: "ocr",
                    label: "OCR",
                    icon_only: false,
                    danger: false,
                    primary: false,
                });
            }
            out.push(PreviewAction {
                action: "saveimg",
                label: t("另存"),
                icon_only: false,
                danger: false,
                primary: false,
            });
        }
        2 => {
            if has_ocr {
                out.push(PreviewAction {
                    action: "ocr",
                    label: "OCR",
                    icon_only: false,
                    danger: false,
                    primary: false,
                });
            }
            out.push(PreviewAction {
                action: "openfile",
                label: t("打开"),
                icon_only: false,
                danger: false,
                primary: false,
            });
            out.push(PreviewAction {
                action: "copypath",
                label: t("路径"),
                icon_only: false,
                danger: false,
                primary: false,
            });
        }
        4 => {
            out.push(PreviewAction {
                action: "phrase",
                label: t("改短语"),
                icon_only: false,
                danger: false,
                primary: false,
            });
        }
        _ => {
            out.push(PreviewAction {
                action: "edit",
                label: t("编辑"),
                icon_only: false,
                danger: false,
                primary: false,
            });
        }
    }
    out.push(PreviewAction {
        action: "copy",
        label: t("复制"),
        icon_only: true,
        danger: false,
        primary: false,
    });
    if kind != 4 {
        out.push(PreviewAction {
            action: "pin",
            label: if pinned { t("取消") } else { t("置顶") },
            icon_only: true,
            danger: false,
            primary: false,
        });
    }
    out.push(PreviewAction {
        action: "delete",
        label: t("删除"),
        icon_only: true,
        danger: true,
        primary: false,
    });
    out
}

#[derive(Clone, Copy, Debug)]
enum OcrDragKind {
    /// 拖选：用按下时的鼠标位移换算图坐标（与 window 原点无关），再按 Y 行带命中。
    Select {
        anchor: usize,
        origin_mx: f32,
        origin_my: f32,
        origin_nx: f32,
        origin_ny: f32,
    },
    Pan,
}

struct PreviewSnap {
    active: bool,
    loading: bool,
    info: String,
    text: String,
    mono: bool,
    image: Option<Arc<RenderImage>>,
    img_w: f32,
    img_h: f32,
    ocr: Vec<logic::OcrLineView>,
    /// 图片二维码识别结果（归一化框 + 内容）。
    qr: Vec<clipx_ocr::qr::QrCode>,
    sel: [f32; 4],
    sel_on: bool,
    dark: bool,
    batch_mode: String,
    ui_accent: u32,
    glass: bool,
    opacity: f64,
    kind_label: String,
    meta_source: String,
    meta_time: String,
    meta_detail: String,
    actions: Vec<PreviewAction>,
    file_paths: Vec<String>,
    file_idx: usize,
    gallery: Vec<Option<Arc<RenderImage>>>,
    /// 结构化文档富预览模型（docx/md/pptx/xlsx）与源路径。
    doc: Option<clipx_doc::RichDoc>,
    doc_path: String,
    link_active: bool,
    link_loading: bool,
    link_title: String,
    link_description: String,
    link_url: String,
    link_image: Option<Arc<RenderImage>>,
    link_favicon: Option<Arc<RenderImage>>,
    main_h: f32,
    follow_main: bool,
    main_hwnd: isize,
}

/// 文档内嵌图片解码缓存（实现 xdoc-gpui 的 ImageProvider）。
/// 按 `xdoc_model::image_key` 缓存，同一张图只解码一次；解码失败返回 Failed 走占位。
#[derive(Clone, Default)]
struct DocImageCache {
    cache: Rc<RefCell<HashMap<u64, Option<Arc<RenderImage>>>>>,
}

impl DocImageCache {
    fn decode_cached(&self, cache_key: u64, bytes: &[u8], xform: Option<([f32; 4], f32, bool, bool)>) -> ImageState {
        if bytes.is_empty() {
            return ImageState::Failed;
        }
        if let Some(hit) = self.cache.borrow().get(&cache_key) {
            return match hit {
                Some(img) => ImageState::Ready(img.clone()),
                None => ImageState::Failed,
            };
        }
        let decoded = decode_doc_image(bytes, xform);
        self.cache.borrow_mut().insert(cache_key, decoded.clone());
        match decoded {
            Some(img) => ImageState::Ready(img),
            None => ImageState::Failed,
        }
    }
}

fn decode_doc_image(
    bytes: &[u8],
    xform: Option<([f32; 4], f32, bool, bool)>,
) -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory(bytes).ok().and_then(|mut img| {
        if let Some((crop, rot_deg, flip_h, flip_v)) = xform {
            use image::GenericImageView as _;
            let (w, h) = img.dimensions();
            let [l, t, r, b] = crop;
            let crop_amount =
                l.clamp(0.0, 1.0) + t.clamp(0.0, 1.0) + r.clamp(0.0, 1.0) + b.clamp(0.0, 1.0);
            if crop_amount > 1e-4 && w > 1 && h > 1 {
                let x0 = ((l.clamp(0.0, 1.0) * w as f32).round() as u32)
                    .min(w.saturating_sub(1));
                let y0 = ((t.clamp(0.0, 1.0) * h as f32).round() as u32)
                    .min(h.saturating_sub(1));
                let x1 = w
                    .saturating_sub((r.clamp(0.0, 1.0) * w as f32).round() as u32)
                    .max(x0 + 1);
                let y1 = h
                    .saturating_sub((b.clamp(0.0, 1.0) * h as f32).round() as u32)
                    .max(y0 + 1);
                img = img.crop_imm(x0, y0, x1 - x0, y1 - y0);
            }
            if flip_h {
                img = img.fliph();
            }
            if flip_v {
                img = img.flipv();
            }
            // PP 旋转常为 90° 整数倍；细角度按最近 90° 近似（与 FindX 预览一致）。
            let rot = ((rot_deg % 360.0) + 360.0) % 360.0;
            match ((rot / 90.0).round() as i32).rem_euclid(4) {
                1 => img = img.rotate90(),
                2 => img = img.rotate180(),
                3 => img = img.rotate270(),
                _ => {}
            }
        }
        let (w, h) = (img.width(), img.height());
        let img = if w > 1600 || h > 1600 {
            img.thumbnail(1600, 1600)
        } else {
            img
        };
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let data = logic::ImageData::from_rgba(w, h, rgba.into_raw());
        raster(&data)
    });
    decoded
}

impl ImageProvider for DocImageCache {
    fn image(&self, key: u64, bytes: &[u8]) -> ImageState {
        self.decode_cached(key, bytes, None)
    }

    fn image_box(
        &self,
        key: u64,
        bytes: &[u8],
        crop: [f32; 4],
        rot_deg: f32,
        flip_h: bool,
        flip_v: bool,
    ) -> ImageState {
        use std::hash::{Hash as _, Hasher as _};
        let identity = crop.iter().all(|v| v.abs() < 1e-4)
            && ((rot_deg % 360.0 + 360.0) % 360.0).min(360.0 - ((rot_deg % 360.0 + 360.0) % 360.0)) < 0.5
            && !flip_h
            && !flip_v;
        if identity {
            return self.image(key, bytes);
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut h);
        for v in crop {
            ((v.clamp(0.0, 1.0) * 1000.0).round() as i32).hash(&mut h);
        }
        ((((rot_deg % 360.0) + 360.0) % 360.0 * 10.0).round() as i32).hash(&mut h);
        flip_h.hash(&mut h);
        flip_v.hash(&mut h);
        self.decode_cached(
            h.finish(),
            bytes,
            Some((crop, rot_deg, flip_h, flip_v)),
        )
    }
}

/// 把 clipx 的 Pal 映射成 xdoc-gpui 的 DocTheme（文字/边框/强调/选中/命中）。
fn doc_theme(pal: Pal) -> DocTheme {
    DocTheme {
        surface_raised: rgba_hex(pal.surface, 0xFF),
        border: rgba_hex(pal.border, 0xFF),
        border_soft: rgba_hex(pal.separator, 0xFF),
        text_primary: ink(pal),
        text_secondary: ink_secondary(pal),
        text_tertiary: ink_muted(pal),
        accent: paint(pal.accent_ink),
        row_selected: rgba_hex(pal.mode, 0x24),
        hit_bg: rgba_hex(pal.highlight, 0x88),
        hit_fg: paint(pal.highlight),
    }
}

/// PPTX 快速预览期间的未解析页占位：保持与真实幻灯片相同的宽高比与页眉。
fn pptx_placeholder_slide(
    deck: &xdoc_model::pptx::Deck,
    idx: usize,
    total: usize,
    theme: &DocTheme,
    width: f32,
) -> AnyElement {
    let aspect = (deck.width_pt / deck.height_pt.max(1.0)).max(0.1);
    let h = width / aspect;
    div()
        .flex()
        .flex_col()
        .w_full()
        .pb(px(10.))
        .child(
            div()
                .w_full()
                .pb(px(4.))
                .text_xs()
                .text_color(theme.text_tertiary)
                .child(f2("第 {} 页 / 共 {} 页", idx + 1, total)),
        )
        .child(
            div()
                .w(px(width))
                .h(px(h))
                .rounded(px(4.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.surface_raised)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text_secondary)
                        .child(f1("第 {} 页", idx + 1)),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.text_tertiary)
                        .child(t("正在后台加载…")),
                ),
        )
        .into_any_element()
}

/// PDF 单页渲染缓存：同一文档同一页只做一次 RGBA 光栅与 GPUI 贴图转换。
/// 矢量文本层（归一化坐标）在预览浮层里另存 `pdf_flat`，翻页时一并抽取。
struct PdfRendered {
    image: Arc<RenderImage>,
    page_w: u32,
    page_h: u32,
}

struct PdfRenderCache {
    src: usize,
    page: u32,
    result: Result<PdfRendered, String>,
}

struct PreviewFloat {
    active: bool,
    loading: bool,
    info: String,
    text: String,
    mono: bool,
    image: Option<Arc<RenderImage>>,
    img_w: f32,
    img_h: f32,
    ocr: Vec<logic::OcrLineView>,
    /// 扁平行表缓存：拖选每帧用，禁止在 render 里反复 flatten。
    ocr_flat: Arc<Vec<logic::OcrFlatWord>>,
    /// 图片二维码识别结果（归一化框 + 内容）。
    qr: Vec<clipx_ocr::qr::QrCode>,
    sel: [f32; 4],
    sel_on: bool,
    dark: bool,
    batch_mode: String,
    ui_accent: u32,
    glass: bool,
    opacity: f64,
    kind_label: String,
    meta_source: String,
    meta_time: String,
    meta_detail: String,
    /// 当前预览文件的大小（独立于 `meta_detail`，避免被长文件名/列信息截断）。
    size_text: String,
    /// 上一帧窗口文字选区快照：点击「复制选区」时 capture 阶段会先清空
    /// GPUI 选区，按钮处理时已读不到 selected_text，用它兜底复制。
    window_sel_text: String,
    actions: Vec<PreviewAction>,
    file_paths: Vec<String>,
    file_idx: usize,
    gallery: Vec<Option<Arc<RenderImage>>>,
    /// 结构化文档富预览模型（docx/md/pptx/xlsx）与源路径。
    doc: Option<clipx_doc::RichDoc>,
    doc_path: String,
    link_active: bool,
    link_loading: bool,
    link_title: String,
    link_description: String,
    link_url: String,
    link_image: Option<Arc<RenderImage>>,
    link_favicon: Option<Arc<RenderImage>>,
    main_h: f32,
    main_hwnd: isize,
    /// 富文档（docx/md/pptx）滚动句柄 / 表格纵横滚动与选中单元格。
    doc_scroll: ScrollHandle,
    doc_list: gpui_kit::ListState,
    doc_avg_h: f32,
    doc_hint_restored: bool,
    /// PPTX 虚拟列表：当前 Deck 指针与上次渲染宽；换 Deck（首屏→完整）或宽度变化时重建并保留顶部页。
    doc_pptx_src: usize,
    doc_pptx_w: f32,
    doc_sheet_scroll: UniformListScrollHandle,
    doc_sheet_hscroll: ScrollHandle,
    doc_sheet_idx: usize,
    doc_sheet_sel: Option<(usize, usize)>,
    /// 当前工作表的单表缓存：避免每次渲染克隆整个工作簿；换表/换文件/文档对象刷新置 None。
    doc_sheet_book: Option<xdoc_model::xlsx::Workbook>,
    doc_sheet_book_src: usize,
    doc_images: DocImageCache,
    /// PDF 翻页状态：当前文档指针、页码、单页光栅缓存与滚动句柄。
    doc_pdf_src: usize,
    doc_pdf_page: u32,
    doc_pdf_cache: Option<PdfRenderCache>,
    doc_pdf_scroll: ScrollHandle,
    /// 当前 PDF 页的文本层扁平字表（归一化页面坐标），与 OCR 选区机制共用。
    pdf_flat: Arc<Vec<logic::OcrFlatWord>>,
    /// PDF 文本选区（锚点..当前字下标）与拖选锚点。
    pdf_sel: Option<(usize, usize)>,
    pdf_drag: Option<usize>,
    /// PDF 页面在窗口坐标下的 bounds，用于把鼠标位置换算成 0..1 页面坐标。
    pdf_bounds: Option<(f32, f32, f32, f32)>,
    /// 用户拖左缘定下的宽；None 则按内容比例自适应。
    user_w: Option<f32>,
    /// 当前已提交的逻辑宽（跟 HWND / PREVIEW_LOGICAL_W 对齐）。
    /// 宽度补间期间它是插值中的显示宽，而不是最终目标宽。
    cur_w: f32,
    /// 宽度补间：from→to、起点、时长、代数。换代/拖拽/隐藏即作废旧动画任务。
    anim_from: f32,
    anim_to: f32,
    anim_started: std::time::Instant,
    width_anim_gen: u64,
    width_animating: bool,
    /// 预览自身 HWND（首次 present 拿到后缓存），动画帧在 GPUI update 外直接 Place。
    hwnd_raw: isize,
    /// 左缘拖宽：(起点屏幕 X, 起点宽度)。
    resize_drag: Option<(i32, f32)>,
    /// 主窗旁可用宽度上限：屏幕放不下时收窄，绝不压到主弹窗上。
    /// 每次 present 重新算，用户拖宽仍然优先。
    width_cap: Option<f32>,
    /// 预览图缩放/平移（条目切换时重置）。
    img_zoom: f32,
    img_pan_x: f32,
    img_pan_y: f32,
    img_token: u64,
    /// 图片视口在窗口坐标下的 bounds，滚轮缩放绕鼠标用。
    img_view_bounds: Option<(f32, f32, f32, f32)>,
    ocr_drag: Option<OcrDragKind>,
    ocr_range: Option<(usize, usize)>,
    pan_last: Option<(f32, f32)>,
    evt_tx: mpsc::Sender<AppEvt>,
    chrome_dark: Option<bool>,
    visible: bool,
    pending_show: bool,
    hwnd_ops: Vec<HwndOp>,
    pending_logical_sync: Option<(f32, f32)>,
    /// 空格快速预览（资源管理器 Quick Look）：复用本浮窗渲染，但独立通道、
    /// 不依赖主弹窗定位，也不参与宽度补间/左缘拖宽。
    space_mode: bool,
    space_active: bool,
    space_gen: u64,
    space_frame: isize,
    space_w: f32,
    space_h: f32,
    space_rect: Option<(i32, i32, i32, i32)>,
    space_placed: Option<(i32, i32, i32, i32)>,
    space_shown: bool,
    /// 资源管理器预览窗格模式：复用空格预览的 GPUI 渲染，但按 Explorer
    /// 预览窗格子窗口的屏幕矩形贴齐，不按内容自适应尺寸。
    pane_mode: bool,
    pane_child: isize,
    pane_owner: isize,
    chrome_pane: Option<bool>,
    chrome_glass: Option<bool>,
}

impl PreviewFloat {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        evt_tx: mpsc::Sender<AppEvt>,
        sprx: mpsc::Receiver<crate::space_preview::SpacePreviewMsg>,
    ) -> Self {
        let handle = window.window_handle();
        let rx = Arc::new(Mutex::new(sprx));
        cx.spawn(async move |this, cx| {
            loop {
                let wait_rx = rx.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let g = wait_rx.lock().ok()?;
                        g.recv().ok()
                    })
                    .await;
                let Some(msg) = msg else {
                    break;
                };
                let mut ops: Vec<HwndOp> = Vec::new();
                let mut slot = Some(msg);
                let _ = cx.update_window(handle, |_, window, cx| {
                    if let Some(msg) = slot.take() {
                        let _ = this.update(cx, |ui, cx| {
                            ui.apply_space_msg(msg, window, cx, &mut ops);
                        });
                    }
                });
                if !ops.is_empty() {
                    run_hwnd_ops(ops);
                }
            }
        })
        .detach();
        // 空格浮窗尺寸自愈心跳：跨屏 / 混合 DPI 切换时系统会把窗口改小，
        // 而 space 通道只在 rect 变化时 Place，自己不会恢复。250ms 比对一次。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let mut ops: Vec<HwndOp> = Vec::new();
                let res = cx.update_window(handle, |_, window, cx| {
                    let _ = this.update(cx, |ui, cx| {
                        if let Some(raw) = hwnd_raw(window) {
                            ui.hwnd_raw = raw;
                        }
                        let dirty = ui.heal_space_place(window, &mut ops);
                        if !ops.is_empty() || dirty {
                            cx.notify();
                        }
                    });
                });
                if res.is_err() {
                    break;
                }
                if !ops.is_empty() {
                    run_hwnd_ops(ops);
                }
            }
        })
        .detach();
        Self {
            active: false,
            loading: false,
            info: String::new(),
            text: String::new(),
            mono: false,
            image: None,
            img_w: 1.0,
            img_h: 1.0,
            ocr: Vec::new(),
            ocr_flat: Arc::new(Vec::new()),
            qr: Vec::new(),
            sel: [0.0; 4],
            sel_on: false,
            dark: true,
            batch_mode: "Off".into(),
            ui_accent: 0x139493,
            glass: false,
            opacity: 1.0,
            kind_label: String::new(),
            meta_source: String::new(),
            meta_time: String::new(),
            meta_detail: String::new(),
            size_text: String::new(),
            window_sel_text: String::new(),
            actions: Vec::new(),
            file_paths: Vec::new(),
            file_idx: 0,
            gallery: Vec::new(),
            doc: None,
            doc_path: String::new(),
            doc_pdf_src: 0,
            doc_pdf_page: 0,
            doc_pdf_cache: None,
            doc_pdf_scroll: ScrollHandle::new(),
            pdf_flat: Arc::new(Vec::new()),
            pdf_sel: None,
            pdf_drag: None,
            pdf_bounds: None,
            doc_scroll: ScrollHandle::new(),
            doc_list: gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(600.)),
            doc_avg_h: 40.0,
            doc_hint_restored: false,
            doc_pptx_src: 0,
            doc_pptx_w: 0.0,
            doc_sheet_scroll: UniformListScrollHandle::default(),
            doc_sheet_hscroll: ScrollHandle::new(),
            doc_sheet_idx: 0,
            doc_sheet_sel: None,
            doc_sheet_book: None,
            doc_sheet_book_src: 0,
            doc_images: DocImageCache::default(),
            link_active: false,
            link_loading: false,
            link_title: String::new(),
            link_description: String::new(),
            link_url: String::new(),
            link_image: None,
            link_favicon: None,
            main_h: 480.0,
            main_hwnd: 0,
            user_w: None,
            cur_w: PREVIEW_FLOAT_W,
            anim_from: PREVIEW_FLOAT_W,
            anim_to: PREVIEW_FLOAT_W,
            anim_started: std::time::Instant::now(),
            width_anim_gen: 0,
            width_animating: false,
            hwnd_raw: 0,
            resize_drag: None,
            width_cap: None,
            img_zoom: 1.0,
            img_pan_x: 0.0,
            img_pan_y: 0.0,
            img_token: 0,
            img_view_bounds: None,
            ocr_drag: None,
            ocr_range: None,
            pan_last: None,
            evt_tx,
            chrome_dark: None,
            visible: false,
            pending_show: false,
            hwnd_ops: Vec::new(),
            pending_logical_sync: None,
            space_mode: false,
            space_active: false,
            space_gen: 0,
            space_frame: 0,
            space_w: 640.0,
            space_h: 480.0,
            space_rect: None,
            space_placed: None,
            space_shown: false,
            pane_mode: false,
            pane_child: 0,
            pane_owner: 0,
            chrome_pane: None,
            chrome_glass: None,
        }
    }

    fn take_hwnd_ops(&mut self) -> Vec<HwndOp> {
        std::mem::take(&mut self.hwnd_ops)
    }

    fn take_logical_sync(&mut self) -> Option<(f32, f32)> {
        self.pending_logical_sync.take()
    }

    /// 空格浮窗尺寸自愈（每 250ms 心跳调用）。
    ///
    /// 跨屏 / DPI 切换时系统会用 `WM_DPICHANGED` 的建议矩形把窗口改小
    /// （实测 1525x940 → 763x470，正好被除了一次 scale）。空格浮窗只在
    /// `space_rect` 变化时才发 `PlaceSpace`，所以一旦被系统改小就再也不会恢复：
    /// GPUI 仍按逻辑 763x470 排版，而窗口只有 381x235 逻辑宽 —— 内容被挤成
    /// 「每行 2~3 个字、标题折三行」，虚拟列表还会算错高度整片空白。
    /// 资源管理器窗格的 rect 来自 Explorer 子窗口（不会自己变），所以它有
    /// 200ms 心跳；空格浮窗没有外部驱动，必须由这里自己比对并重钉。
    fn heal_space_place(&mut self, window: &Window, ops: &mut Vec<HwndOp>) -> bool {
        if !self.space_mode || !self.space_active || self.pane_mode || !self.space_shown {
            return false;
        }
        let Some((x, y, w, h)) = self.space_placed else {
            return false;
        };
        let raw = self.hwnd_raw;
        if raw == 0 || w < 40 || h < 40 {
            return false;
        }
        let b = window.bounds().size;
        let bw = b.width.as_f32();
        let bh = b.height.as_f32();
        let rect_now = pane_window_rect(raw);
        if (bw - self.space_w).abs() > 2.0
            || (bh - self.space_h).abs() > 2.0
            || rect_now != Some((x, y, w, h))
        {
            if HEAL_LOG_N.load(std::sync::atomic::Ordering::Relaxed) < 6 {
                HEAL_LOG_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                eprintln!(
                    "[space-heal] bounds={bw:.0}x{bh:.0} want={:.0}x{:.0} rect_now={:?} rect_want=({x},{y}) {w}x{h} scale={:.2}",
                    self.space_w, self.space_h, rect_now, window.scale_factor()
                );
            }
        }
        // A) 物理矩形被系统改掉（跨屏 DPICHANGED 的建议矩形）→ 重钉回期望尺寸。
        //    这一拍负责「窗口突然变小」。
        if rect_now != Some((x, y, w, h)) {
            ops.push(HwndOp::PlaceSpace { raw, x, y, w, h });
            return false;
        }
        // B) 物理对、但 GPUI 的排版逻辑尺寸与窗口对不上（bounds 落后/超前一档）：
        //    此时内容会按错误宽度绘制 —— 太宽就被窗口裁掉（看起来「字号巨大、
        //    每行只剩几个字」），太高就把正文排到窗口外（整片空白）。
        //    以真实 bounds 为准修正排版尺寸，并让 GPUI 重画一帧。
        let scale = window.scale_factor().max(0.1);
        let real_lw = w as f32 / scale;
        let real_lh = h as f32 / scale;
        let mut changed = false;
        if (self.space_w - bw).abs() > 2.0 && (bw - real_lw).abs() <= 2.0 {
            self.space_w = bw;
            changed = true;
        }
        if (self.space_h - bh).abs() > 2.0 && (bh - real_lh).abs() <= 2.0 {
            self.space_h = bh;
            self.main_h = bh;
            changed = true;
        }
        changed
    }

    fn pal(&self) -> Pal {
        Pal::new(self.dark, &self.batch_mode, self.ui_accent, self.glass)
    }

    /// 复制预览文档里的文字选区；没有选区时回退为整份预览文本。
    fn copy_doc_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = self.pdf_selected_text().unwrap_or_default();
        if text.trim().is_empty() {
            text = gpui_kit::base::TextSelection::selected_text(window, cx);
        }
        if text.trim().is_empty() {
            // 文本选区的 capture 阶段会在鼠标按下时先清空选区，再轮到按钮的
            // on_mouse_down 复制；这里回退到上一帧缓存的窗口选区（单元格高亮
            // 浮层带 .occlude()，不会冒泡到根部 mouse_up），避免「复制选区」
            // 误退化成复制整份文档。
            text = self.window_sel_text.clone();
        }
        if text.trim().is_empty() {
            // PDF 的 `text` 可能只是“未提取到文本”的占位说明，别把它当正文复制。
            let t = self.text.trim();
            if !(t.starts_with("（未提取到文本") && t.ends_with('）')) {
                text = self.text.clone();
            }
        }
        if text.trim().is_empty() {
            return;
        }
        let _ = self.evt_tx.send(AppEvt::PreviewDocCopied(text));
    }

    /// PDF 文本层的本地选区文本（按锚点..当前字下标拼阅读序文本）。
    fn pdf_selected_text(&self) -> Option<String> {
        let (a, b) = self.pdf_sel?;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let text = logic::ocr_text_in_word_range(&self.pdf_flat, lo, hi);
        (!text.trim().is_empty()).then_some(text)
    }

    /// 按图片比例推宽；无图时用默认宽。去掉元信息行后 chrome 更矮。
    fn content_width(&self) -> f32 {
        let show_gallery = self.gallery.len() > 1 || self.file_paths.len() > 1;
        let chrome = if show_gallery { 170.0 } else { 100.0 };
        let content_h = (self.main_h - chrome).clamp(100.0, 620.0);
        if self.image.is_some() && self.img_w > 1.0 && self.img_h > 1.0 {
            let body = content_h * (self.img_w / self.img_h);
            return (body + 36.0).clamp(PREVIEW_FLOAT_W_MIN, PREVIEW_FLOAT_W_MAX);
        }
        if self.link_active {
            return 420.0_f32.clamp(PREVIEW_FLOAT_W_MIN, PREVIEW_FLOAT_W_MAX);
        }
        if self.doc.is_some() {
            // 结构化文档（docx/md/pptx/xlsx）在独立预览浮层里给一个更舒适的正文宽度。
            return 520.0_f32.clamp(PREVIEW_FLOAT_W_MIN, PREVIEW_FLOAT_W_MAX);
        }
        PREVIEW_FLOAT_W
    }

    fn desired_width(&self) -> f32 {
        if self.space_mode {
            return self.space_w.max(1.0);
        }
        let base = self
            .user_w
            .unwrap_or_else(|| self.content_width())
            .clamp(PREVIEW_FLOAT_W_MIN, PREVIEW_FLOAT_W_MAX);
        match self.width_cap {
            // 可用宽度比下限还小时也要听上限：宁可窄，也不压住主弹窗。
            Some(cap) => base.min(cap.max(160.0)),
            None => base,
        }
    }

    fn apply(&mut self, snap: PreviewSnap, window: &mut Window, cx: &mut Context<Self>) {
        // 空格预览占用同一浮窗时，主弹窗残留的快照不得覆盖它。
        if self.space_active {
            return;
        }
        let _span = std::time::Instant::now();
        let was = self.active && self.visible;
        let content_changed = self.doc_path != snap.doc_path || self.text != snap.text;
        self.active = snap.active;
        self.loading = snap.loading;
        self.info = snap.info;
        self.text = snap.text;
        self.mono = snap.mono;
        self.image = snap.image;
        self.img_w = snap.img_w.max(1.0);
        self.img_h = snap.img_h.max(1.0);
        // flatten 本身很轻；贵的是「每字一个 div」。这里只缓存给 render 复用。
        self.ocr_flat = Arc::new(logic::flatten_ocr_words(&snap.ocr));
        self.ocr = snap.ocr;
        self.qr = snap.qr;
        self.sel = snap.sel;
        self.sel_on = snap.sel_on;
        self.dark = snap.dark;
        self.batch_mode = snap.batch_mode;
        self.ui_accent = snap.ui_accent;
        self.glass = snap.glass;
        self.opacity = snap.opacity;
        self.kind_label = snap.kind_label;
        self.meta_source = snap.meta_source;
        self.meta_time = snap.meta_time;
        self.meta_detail = snap.meta_detail;
        self.actions = snap.actions;
        self.file_paths = snap.file_paths;
        self.file_idx = snap.file_idx;
        self.gallery = snap.gallery;
        let doc_changed = self.doc_path != snap.doc_path;
        self.doc = snap.doc;
        self.doc_path = snap.doc_path;
        self.size_text = preview_size_text(&self.file_paths, self.file_idx, &self.doc_path);
        if content_changed || (!was && self.active) || !self.active {
            gpui_kit::base::TextSelection::clear(window, cx);
            crate::keyboard_hook::clear_preview_text_selection();
            self.pdf_sel = None;
            self.pdf_drag = None;
        }
        if doc_changed {
            self.doc_scroll = ScrollHandle::new();
            self.doc_pdf_src = 0;
            self.doc_pdf_page = 0;
            self.doc_pdf_cache = None;
            self.doc_pdf_scroll = ScrollHandle::new();
            self.pdf_flat = Arc::new(Vec::new());
            self.pdf_sel = None;
            self.pdf_drag = None;
            self.pdf_bounds = None;
            self.doc_list = gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(600.));
            self.doc_avg_h = 40.0;
            self.doc_hint_restored = false;
            self.doc_pptx_src = 0;
            self.doc_pptx_w = 0.0;
            self.doc_sheet_scroll = UniformListScrollHandle::default();
            self.doc_sheet_hscroll = ScrollHandle::new();
            self.doc_sheet_idx = 0;
            self.doc_sheet_sel = None;
            self.doc_sheet_book = None;
            self.doc_images = DocImageCache::default();
            self.user_w = None;
        }
        self.link_active = snap.link_active;
        self.link_loading = snap.link_loading;
        self.link_title = snap.link_title;
        self.link_description = snap.link_description;
        self.link_url = snap.link_url;
        self.link_image = snap.link_image;
        self.link_favicon = snap.link_favicon;
        self.main_h = snap.main_h;
        self.main_hwnd = snap.main_hwnd;
        let token = preview_image_token(&self.image, &self.ocr, &self.text);
        if token != self.img_token {
            self.img_token = token;
            self.img_zoom = 1.0;
            self.img_pan_x = 0.0;
            self.img_pan_y = 0.0;
            self.img_view_bounds = None;
            self.ocr_drag = None;
            self.ocr_range = None;
            self.pan_last = None;
            // 换内容后重新按比例；用户拖宽不跨条目残留。
            self.user_w = None;
        }
        // 逻辑层提交的选区：用矩形覆盖词刷新本地 range（Ctrl+C 等路径）。
        if !self.sel_on {
            self.ocr_range = None;
        }
        let present_span = std::time::Instant::now();
        let now_visible = snap.active;
        if now_visible != was {
            note_event(if now_visible { "preview.on" } else { "preview.off" });
        }
        self.present(
            window,
            cx,
            snap.main_hwnd,
            snap.follow_main,
            !was && snap.active,
        );
        slow_span("preview.present", present_span);
        slow_span("preview.apply", _span);
    }

    /// 切换 PDF 当前页（越界夹紧）；清掉单页缓存让 render 重新光栅。
    fn set_pdf_page(&mut self, page: u32, cx: &mut Context<Self>) {
        let count = match self.doc.as_ref() {
            Some(clipx_doc::RichDoc::Pdf(p)) => p.doc.page_count(),
            _ => return,
        };
        let next = page.min(count.saturating_sub(1));
        let already_ok = self.doc_pdf_page == next
            && self
                .doc_pdf_cache
                .as_ref()
                .is_some_and(|c| c.page == next && c.result.is_ok());
        if already_ok {
            return;
        }
        self.doc_pdf_page = next;
        self.doc_pdf_cache = None;
        self.doc_pdf_scroll = ScrollHandle::new();
        self.pdf_flat = Arc::new(Vec::new());
        self.pdf_sel = None;
        self.pdf_drag = None;
        self.pdf_bounds = None;
        crate::keyboard_hook::clear_preview_text_selection();
        cx.notify();
    }

    /// 结构化文档富预览正文：xdoc-gpui 原生绘制 docx / markdown / pdf / pptx / xlsx。
    fn render_rich_body(&mut self, doc: &clipx_doc::RichDoc, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.pal();
        let theme = doc_theme(pal);
        match doc {
            clipx_doc::RichDoc::Docx(d) => {
                // 长文档按块虚拟滚动：只渲染可见块，避免几千段每帧全量重建。
                let n = d.blocks.len();
                if self.doc_list.item_count() != n {
                    // 平均块高为 0 / NaN 时，按 uniform 高度初始化的虚拟列表会整体
                    // 塌成 0 高 —— 表现就是「窗口开着、正文一片空白」。兜一层下限：
                    // 宁可高度估大一点，也不要空白。
                    let avg = d.avg_block_height();
                    self.doc_avg_h = if avg.is_finite() && avg >= 8.0 { avg } else { 40.0 };
                    self.doc_hint_restored = false;
                    self.doc_list.reset_with_uniform_height(n, px(self.doc_avg_h));
                }
                if !self.doc_hint_restored && n > 24 {
                    let expected = n as f32 * self.doc_avg_h * 0.5;
                    if self.doc_list.max_offset_for_scrollbar().y < px(expected) {
                        self.doc_list
                            .clone()
                            .with_uniform_item_height(px(self.doc_avg_h));
                        self.doc_hint_restored = true;
                        cx.notify();
                    }
                }
                let doc = d.clone();
                let images = self.doc_images.clone();
                let list_state = self.doc_list.clone();
                let list_el = gpui_kit::list(list_state, move |ix, _, _| {
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .child(render_docx_block(doc.as_ref(), ix, &[], &theme, &images))
                        .into_any_element()
                })
                .size_full()
                .min_h(px(0.));
                let scrollbar = Scrollbar::vertical(&self.doc_list)
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Always)
                    .styles(|s| {
                        s.track(|st| st.bg(theme.border_soft))
                            .thumb(|st| st.bg(theme.text_tertiary))
                            .thumb_hover(|st| st.bg(theme.text_secondary))
                            .thumb_active(|st| st.bg(theme.accent))
                    });
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(14.))
                            .bottom(px(2.))
                            .right(px(16.))
                            .child(list_el),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(2.))
                            .bottom(px(4.))
                            .w(px(10.))
                            .child(scrollbar),
                    )
                    .into_any_element()
            }
            clipx_doc::RichDoc::Markdown(d) => {
                let n = d.blocks.len();
                if self.doc_list.item_count() != n {
                    self.doc_avg_h = 42.0;
                    self.doc_hint_restored = false;
                    self.doc_list.reset_with_uniform_height(n, px(self.doc_avg_h));
                }
                if !self.doc_hint_restored && n > 24 {
                    let expected = n as f32 * self.doc_avg_h * 0.5;
                    if self.doc_list.max_offset_for_scrollbar().y < px(expected) {
                        self.doc_list
                            .clone()
                            .with_uniform_item_height(px(self.doc_avg_h));
                        self.doc_hint_restored = true;
                        cx.notify();
                    }
                }
                let doc = d.clone();
                let list_state = self.doc_list.clone();
                let list_el = gpui_kit::list(list_state, move |ix, _, _| {
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .child(render_md_block(doc.as_ref(), ix, &[], &theme))
                        .into_any_element()
                })
                .size_full()
                .min_h(px(0.));
                let scrollbar = Scrollbar::vertical(&self.doc_list)
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Always)
                    .styles(|s| {
                        s.track(|st| st.bg(theme.border_soft))
                            .thumb(|st| st.bg(theme.text_tertiary))
                            .thumb_hover(|st| st.bg(theme.text_secondary))
                            .thumb_active(|st| st.bg(theme.accent))
                    });
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(14.))
                            .bottom(px(2.))
                            .right(px(16.))
                            .child(list_el),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(2.))
                            .bottom(px(4.))
                            .w(px(10.))
                            .child(scrollbar),
                    )
                    .into_any_element()
            }
            clipx_doc::RichDoc::Pdf(p) => {
                let src = Arc::as_ptr(&p.doc) as usize;
                if self.doc_pdf_src != src {
                    self.doc_pdf_src = src;
                    self.doc_pdf_page = 0;
                    self.doc_pdf_cache = None;
                    self.doc_pdf_scroll = ScrollHandle::new();
                    self.pdf_flat = Arc::new(Vec::new());
                    self.pdf_sel = None;
                    self.pdf_drag = None;
                    self.pdf_bounds = None;
                }
                let count = p.doc.page_count().max(1);
                let page = self.doc_pdf_page.min(count.saturating_sub(1));
                self.doc_pdf_page = page;
                let need = self
                    .doc_pdf_cache
                    .as_ref()
                    .map_or(true, |c| c.src != src || c.page != page);
                if need {
                    let result = if page == 0 {
                        // 首页已在解析线程里预热，这里只做 RGBA→GPUI 位图转换。
                        let raster = p.first_page.as_ref();
                        xdoc_gpui::pdf_page_image(raster)
                            .map(|image| PdfRendered {
                                image,
                                page_w: raster.width,
                                page_h: raster.height,
                            })
                            .ok_or_else(|| t("PDF 位图数据无效").to_string())
                    } else {
                        p.doc
                            .render_page(page, xdoc_model::pdf::DEFAULT_MAX_EDGE)
                            .and_then(|raster| {
                                let (page_w, page_h) = (raster.width, raster.height);
                                xdoc_gpui::pdf_page_image(&raster)
                                    .map(|image| PdfRendered {
                                        image,
                                        page_w,
                                        page_h,
                                    })
                                    .ok_or_else(|| t("PDF 位图数据无效").to_string())
                            })
                    };
                    self.doc_pdf_cache = Some(PdfRenderCache { src, page, result });
                    // 同一页的矢量文本层：翻页/换文档才重抽，给选区高亮与复制用。
                    let lines = p.doc.extract_text_lines(page).unwrap_or_default();
                    let views = logic::pdf_text_to_ocr_lines(&lines);
                    self.pdf_flat = Arc::new(logic::flatten_ocr_words(&views));
                    self.pdf_sel = None;
                    self.pdf_drag = None;
                }
                let entity = cx.entity();
                let mut root = div().w_full().flex_1().min_h(px(0.)).flex().flex_col();
                if count > 1 {
                    let nav_btn =
                        |id: &'static str, label: &'static str, enabled: bool, target: u32| -> AnyElement {
                            let base = div()
                                .id(id)
                                .flex_shrink_0()
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if enabled {
                                    rgba_hex(pal.accent_ink, 0x55)
                                } else {
                                    rgba_hex(pal.border, 0x33)
                                })
                                .bg(if enabled {
                                    rgba_hex(pal.mode, 0x26)
                                } else {
                                    transparent_black()
                                })
                                .text_size(px(11.))
                                .text_color(if enabled {
                                    paint(pal.accent_ink)
                                } else {
                                    ink_muted(pal)
                                });
                            let el = if enabled {
                                let ent = entity.clone();
                                base.cursor_pointer()
                                    .hover(|s| s.bg(rgba_hex(pal.mode, 0x3A)))
                                    .on_click(move |_, _, cx| {
                                        ent.update(cx, |this, cx| this.set_pdf_page(target, cx));
                                    })
                            } else {
                                base.opacity(0.55)
                            };
                            el.child(label).into_any_element()
                        };
                    let prev = nav_btn(
                        "clipx-pdf-prev",
                        t("‹ 上一页"),
                        page > 0,
                        page.saturating_sub(1),
                    );
                    let next = nav_btn("clipx-pdf-next", t("下一页 ›"), page + 1 < count, page + 1);
                    root = root.child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(12.))
                            .pt(px(8.))
                            .pb(px(2.))
                            .child(prev)
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(ink_secondary(pal))
                                    .child(f2("第 {} / {} 页", page + 1, count)),
                            )
                            .child(next),
                    );
                }
                let avail_w = (self.layout_width() - 48.0).max(160.0);
                let body = div()
                    .id("clipx-pdf-scroll")
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&self.doc_pdf_scroll)
                    .px(px(12.))
                    .py(px(10.));
                let body = match self.doc_pdf_cache.as_ref().map(|c| &c.result) {
                    Some(Ok(r)) => {
                        let page_w_px = avail_w.clamp(120.0, 4096.0);
                        let page_h_px =
                            (page_w_px * r.page_h as f32 / r.page_w as f32).max(1.0);
                        let flat_pdf = self.pdf_flat.clone();
                        let sel_runs = self
                            .pdf_sel
                            .map(|(a, b)| logic::ocr_selection_runs(&flat_pdf, a, b))
                            .unwrap_or_default();
                        let ent_canvas = entity.clone();
                        let ent_down = entity.clone();
                        let ent_move = entity.clone();
                        let ent_up = entity.clone();
                        let page_el = div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .id("clipx-pdf-page")
                                    .relative()
                                    .w(px(page_w_px))
                                    .h(px(page_h_px))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(theme.border_soft)
                                    .bg(theme.surface_raised)
                                    .overflow_hidden()
                                    .child(
                                        img(ImageSource::Render(r.image.clone()))
                                            .size_full()
                                            .object_fit(ObjectFit::Contain),
                                    )
                                    .child(
                                        canvas(
                                            move |bounds, _, cx| {
                                                let b = (
                                                    bounds.origin.x.as_f32(),
                                                    bounds.origin.y.as_f32(),
                                                    bounds.size.width.as_f32(),
                                                    bounds.size.height.as_f32(),
                                                );
                                                ent_canvas.update(cx, |this, _| {
                                                    if this.pdf_bounds != Some(b) {
                                                        this.pdf_bounds = Some(b);
                                                    }
                                                });
                                            },
                                            |_, (), _, _| {},
                                        )
                                        .absolute()
                                        .inset_0()
                                        .size_full(),
                                    )
                                    .children(sel_runs.into_iter().enumerate().map(
                                        |(ri, run)| {
                                            let x = run[0] * page_w_px;
                                            let y = run[1] * page_h_px;
                                            let ww = ((run[2] - run[0]) * page_w_px).max(2.0);
                                            let hh = ((run[3] - run[1]) * page_h_px).max(4.0);
                                            div()
                                                .id(("clipx-pdf-run", ri as u64))
                                                .absolute()
                                                .left(px(x))
                                                .top(px(y))
                                                .w(px(ww))
                                                .h(px(hh))
                                                .rounded(px(2.))
                                                .bg(rgba_hex(0x3B82F6, 0x55))
                                                .border_1()
                                                .border_color(rgba_hex(0x60A5FA, 0x88))
                                        },
                                    ))
                                    .child(
                                        div()
                                            .id("clipx-pdf-hit")
                                            .absolute()
                                            .inset_0()
                                            .size_full()
                                            .cursor_text()
                                            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                                                let mx = event.position.x.as_f32();
                                                let my = event.position.y.as_f32();
                                                let click_count = event.click_count;
                                                ent_down.update(cx, |this, cx| {
                                                    let Some((bx, by, bw, bh)) = this.pdf_bounds
                                                    else {
                                                        return;
                                                    };
                                                    if bw <= 1.0 || bh <= 1.0 {
                                                        return;
                                                    }
                                                    let nx = ((mx - bx) / bw).clamp(0.0, 1.0);
                                                    let ny = ((my - by) / bh).clamp(0.0, 1.0);
                                                    if let Some(idx) = logic::ocr_nearest_word(
                                                        &this.pdf_flat,
                                                        nx,
                                                        ny,
                                                    ) {
                                                        if click_count >= 2 {
                                                            if let Some((a, b)) =
                                                                logic::ocr_line_range(
                                                                    &this.pdf_flat,
                                                                    idx,
                                                                )
                                                            {
                                                                this.pdf_sel = Some((a, b));
                                                                this.pdf_drag = None;
                                                            }
                                                        } else {
                                                            this.pdf_drag = Some(idx);
                                                            this.pdf_sel = Some((idx, idx));
                                                        }
                                                        let text = this
                                                            .pdf_selected_text()
                                                            .unwrap_or_default();
                                                        crate::keyboard_hook::set_preview_text_selection(
                                                            (!text.trim().is_empty())
                                                                .then_some(text),
                                                        );
                                                    } else {
                                                        this.pdf_sel = None;
                                                        this.pdf_drag = None;
                                                        crate::keyboard_hook::clear_preview_text_selection();
                                                    }
                                                    cx.notify();
                                                });
                                                cx.stop_propagation();
                                            })
                                            .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                                                let mx = event.position.x.as_f32();
                                                let my = event.position.y.as_f32();
                                                ent_move.update(cx, |this, cx| {
                                                    let Some(anchor) = this.pdf_drag else {
                                                        return;
                                                    };
                                                    let Some((bx, by, bw, bh)) = this.pdf_bounds
                                                    else {
                                                        return;
                                                    };
                                                    if bw <= 1.0 || bh <= 1.0 {
                                                        return;
                                                    }
                                                    let nx = ((mx - bx) / bw).clamp(0.0, 1.0);
                                                    let ny = ((my - by) / bh).clamp(0.0, 1.0);
                                                    if let Some(idx) = logic::ocr_nearest_word(
                                                        &this.pdf_flat,
                                                        nx,
                                                        ny,
                                                    ) {
                                                        let next = Some((anchor, idx));
                                                        if this.pdf_sel != next {
                                                            this.pdf_sel = next;
                                                            cx.notify();
                                                        }
                                                    }
                                                });
                                            })
                                            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                                                ent_up.update(cx, |this, cx| {
                                                    this.pdf_drag = None;
                                                    let text = this
                                                        .pdf_selected_text()
                                                        .unwrap_or_default();
                                                    crate::keyboard_hook::set_preview_text_selection(
                                                        (!text.trim().is_empty())
                                                            .then_some(text),
                                                    );
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            );
                        body.child(page_el)
                    }
                    Some(Err(msg)) => {
                        let msg = msg.clone();
                        let ent = entity.clone();
                        let retry = div()
                            .id("clipx-pdf-retry")
                            .mt(px(10.))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgba_hex(pal.accent_ink, 0x55))
                            .bg(rgba_hex(pal.mode, 0x26))
                            .text_size(px(11.))
                            .text_color(paint(pal.accent_ink))
                            .hover(|s| s.bg(rgba_hex(pal.mode, 0x3A)))
                            .child(t("重试"))
                            .on_click(move |_, _, cx| {
                                ent.update(cx, |this, cx| {
                                    this.doc_pdf_cache = None;
                                    this.pdf_flat = Arc::new(Vec::new());
                                    this.pdf_sel = None;
                                    this.pdf_drag = None;
                                    cx.notify();
                                });
                            });
                        body.child(
                            div()
                                .w_full()
                                .py(px(22.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(2.))
                                .text_size(px(12.))
                                .text_color(ink_secondary(pal))
                                .child(t("PDF 页面渲染失败"))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(ink_muted(pal))
                                        .child(msg),
                                )
                                .child(retry),
                        )
                    }
                    None => body.child(t("PDF 页面不可用")),
                };
                root.child(body).into_any_element()
            }
            clipx_doc::RichDoc::Pptx(d) => {
                // 幻灯片用虚拟列表按页渲染：只画视口附近的页，几十/上百页大 PPT 也不全量重建；
                // 首屏只解析前几页时，其余页先显示占位卡片，后台完整 Deck 到达后原位替换并保持滚动位置。
                let deck_w = (self.layout_width() - 30.0).max(160.0);
                let real = xdoc_model::pptx::pptx_visible_slide_count(d.as_ref());
                let total = xdoc_model::pptx::pptx_total_slide_count(d.as_ref());
                let item_count = total.max(real).max(1);
                let src = Arc::as_ptr(d) as usize;
                let width_changed =
                    self.doc_pptx_w > 0.0 && (self.doc_pptx_w - deck_w).abs() > 0.5;
                if self.doc_pptx_src != src
                    || self.doc_list.item_count() != item_count
                    || width_changed
                {
                    let old_top = (self.doc_pptx_src != 0).then(|| self.doc_list.logical_scroll_top());
                    let aspect = (d.width_pt / d.height_pt.max(1.0)).max(0.1);
                    let slide_h = deck_w / aspect;
                    self.doc_list
                        .reset_with_uniform_height(item_count, px(slide_h + 34.0));
                    if let Some(top) = old_top {
                        self.doc_list.scroll_to(top);
                    }
                    self.doc_pptx_src = src;
                    self.doc_pptx_w = deck_w;
                }
                let deck = d.clone();
                let images = self.doc_images.clone();
                let list_state = self.doc_list.clone();
                let list_el = gpui_kit::list(list_state, move |ix, _, _| {
                    if ix < real {
                        render_pptx_slide(deck.as_ref(), ix, &[], &theme, deck_w, &images)
                            .unwrap_or_else(|| div().into_any_element())
                    } else {
                        pptx_placeholder_slide(deck.as_ref(), ix, item_count, &theme, deck_w)
                    }
                })
                .size_full()
                .min_h(px(0.));
                let scrollbar = Scrollbar::vertical(&self.doc_list)
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Always)
                    .styles(|s| {
                        s.track(|st| st.bg(theme.border_soft))
                            .thumb(|st| st.bg(theme.text_tertiary))
                            .thumb_hover(|st| st.bg(theme.text_secondary))
                            .thumb_active(|st| st.bg(theme.accent))
                    });
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(14.))
                            .bottom(px(2.))
                            .right(px(16.))
                            .child(list_el),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(2.))
                            .bottom(px(4.))
                            .w(px(10.))
                            .child(scrollbar),
                    )
                    .into_any_element()
            }
            clipx_doc::RichDoc::Xlsx(wb) => {
                if wb.sheets.is_empty() {
                    return div()
                        .flex_1()
                        .p(px(14.))
                        .text_size(px(13.))
                        .text_color(ink_muted(pal))
                        .child(t("工作簿没有可显示的工作表"))
                        .into_any_element();
                }
                let idx = self.doc_sheet_idx.min(wb.sheets.len() - 1);
                if idx != self.doc_sheet_idx {
                    self.doc_sheet_idx = idx;
                    self.doc_sheet_sel = None;
                    self.doc_sheet_book = None;
                }
                // 只为当前表建一个单表视图，不克隆整个工作簿；滚动/选中重绘直接复用。
                let src = Arc::as_ptr(wb) as usize;
                if self.doc_sheet_book.is_none() || self.doc_sheet_book_src != src {
                    self.doc_sheet_book = Some(xdoc_model::xlsx::Workbook {
                        sheets: vec![wb.sheets[idx].clone()],
                        focus_sheet: 0,
                    });
                    self.doc_sheet_book_src = src;
                }
                let entity = cx.entity();
                let entity_close = entity.clone();
                let popup_close: Option<Rc<dyn Fn(&mut App)>> = Some(Rc::new(move |app| {
                    entity_close.update(app, |this, cx| {
                        if this.doc_sheet_sel.is_some() {
                            this.doc_sheet_sel = None;
                            cx.notify();
                        }
                    });
                }));
                let entity_sel = entity.clone();
                let on_select: Option<Rc<dyn Fn(usize, usize, &mut Window, &mut App)>> =
                    Some(Rc::new(move |r, c, window, app| {
                        // 正在拖选单元格文字时不弹格浮层，让选区保持可见、可复制。
                        if gpui_kit::base::TextSelection::has_selection(window, app) {
                            return;
                        }
                        entity_sel.update(app, |this, cx| {
                            this.doc_sheet_sel = if this.doc_sheet_sel == Some((r, c)) {
                                None
                            } else {
                                Some((r, c))
                            };
                            cx.notify();
                        });
                    }));
                let grid = {
                    let Some(book) = self.doc_sheet_book.as_ref() else {
                        return div().into_any_element();
                    };
                    render_sheet_progressive(
                        book,
                        &theme,
                        self.doc_sheet_sel,
                        &self.doc_sheet_scroll,
                        &self.doc_sheet_hscroll,
                        &[],
                        popup_close,
                        260.0,
                        on_select,
                    )
                };
                let mut body = div().w_full().flex_1().min_h(px(0.)).flex().flex_col();
                if wb.sheets.len() > 1 {
                    let mut tabs = div()
                        .id("clipx-sheet-tabs")
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .px(px(10.))
                        .pt(px(8.))
                        .pb(px(4.))
                        .overflow_x_scroll();
                    for (i, sh) in wb.sheets.iter().enumerate() {
                        let active = i == idx;
                        let ent = entity.clone();
                        tabs = tabs.child(
                            div()
                                .id(SharedString::from(format!("clipx-sheet-tab-{i}")))
                                .flex_shrink_0()
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .border_1()
                                .border_color(if active {
                                    rgba_hex(pal.mode, 0x66)
                                } else {
                                    rgba_hex(pal.border, 0x44)
                                })
                                .bg(if active {
                                    rgba_hex(pal.mode, 0x26)
                                } else {
                                    transparent_black()
                                })
                                .text_size(px(11.))
                                .text_color(if active {
                                    paint(pal.accent_ink)
                                } else {
                                    ink_secondary(pal)
                                })
                                .child(sh.name.clone())
                                .on_click(move |_, _, cx| {
                                    ent.update(cx, |this, cx| {
                                        if this.doc_sheet_idx != i {
                                            this.doc_sheet_idx = i;
                                            this.doc_sheet_sel = None;
                                            this.doc_sheet_book = None;
                                            this.doc_sheet_scroll = UniformListScrollHandle::default();
                                            this.doc_sheet_hscroll = ScrollHandle::new();
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    body = body.child(tabs);
                }
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .px(px(6.))
                        .pb(px(6.))
                        .child(grid),
                )
                .into_any_element()
            }
        }
    }

    /// 处理空格快速预览消息：独立通道驱动同一 PreviewFloat，但走 space 定位与显隐。
    fn apply_space_msg(
        &mut self,
        msg: crate::space_preview::SpacePreviewMsg,
        window: &mut Window,
        cx: &mut Context<Self>,
        ops: &mut Vec<HwndOp>,
    ) {
        use crate::space_preview::SpacePreviewMsg;
        match msg {
            SpacePreviewMsg::Hide => {
                SPACE_PREVIEW_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
                if self.space_active || self.space_shown {
                    if let Some(raw) = hwnd_raw(window) {
                        ops.push(HwndOp::Hide { raw });
                    }
                    self.space_active = false;
                    self.space_mode = false;
                    self.pane_mode = false;
                    self.pane_child = 0;
                    self.pane_owner = 0;
                    self.space_shown = false;
                    self.space_rect = None;
                    self.space_placed = None;
                    self.active = false;
                    self.visible = false;
                    self.chrome_dark = None;
                    self.chrome_pane = None;
                    self.chrome_glass = None;
                    cx.notify();
                }
            }
            SpacePreviewMsg::PanePlace {
                gen,
                visible,
                rect,
                scale,
            } => {
                // 只处理当前窗格帧自己的定位更新；旧处理器/旧文件的消息忽略。
                if !self.pane_mode || gen != self.space_gen {
                    return;
                }
                if !visible {
                    if self.space_shown {
                        if let Some(raw) = hwnd_raw(window) {
                            ops.push(HwndOp::Hide { raw });
                        }
                        self.space_shown = false;
                        self.space_placed = None;
                        self.visible = false;
                        cx.notify();
                    }
                    return;
                }
                let (_, _, pw, ph) = rect;
                if pw < 40 || ph < 40 {
                    return;
                }
                // 自愈：GPUI 记录的 space_placed 只代表「发过 PlacePane」，不代表系统
                // 真的照做了（被钳制/被别的 z-order 操作顶掉时窗口实际矩形会对不上）。
                // 对不上就当作几何变化，强制重新落位。z-order 被顶掉（例如点了一下
                // Explorer 使其升到窗格之上）同样要自愈，否则窗格被预览宿主窗盖住。
                let placed_wrong = hwnd_raw(window).is_some_and(|raw| pane_window_rect(raw) != Some(rect));
                let z_wrong = hwnd_raw(window).is_some_and(|raw| !pane_is_above_owner(raw, self.pane_owner));
                // 逻辑尺寸与首帧（`SpacePreviewMsg::Frame`）走同一个口径函数。
                // 比例用**目标屏** DPI（`rect_target_scale`），不用 GPUI 当前
                // `scale_factor`：浮窗刚被挪到副屏时 GPUI 还停在主屏那档，
                // 按它会算出「物理/2」的逻辑宽，窗口随即被缩成一条。
                // 跨屏 DPI 由 `place_pane_hwnd` 补发 `WM_DPICHANGED` 校正。
                let (lw, lh) = pane_logical_size(rect, rect_target_scale(rect));;
                pane_trace(format!(
                    "[pane-place] rect={rect:?} child_scale={scale:.2} gpui={:.2} target={:.2} lw={lw:.0}x{lh:.0} shown={} placed={:?} win={:?}",
                    window.scale_factor(),
                    rect_target_scale(rect),
                    self.space_shown,
                    self.space_placed,
                    hwnd_raw(window).and_then(pane_window_rect),
                ));
                if std::env::var_os("CLIPX_DEBUG").is_some()
                    && (scale - window.scale_factor()).abs() > 0.01
                {
                    eprintln!(
                        "[pane-dpi] child_scale={scale:.2} gpui_scale={:.2} rect={pw}x{ph} logical={lw:.0}x{lh:.0}",
                        window.scale_factor()
                    );
                }
                let changed = placed_wrong
                    || z_wrong
                    || self.space_rect != Some(rect)
                    || (self.space_w - lw).abs() > 0.5
                    || (self.space_h - lh).abs() > 0.5
                    || !self.space_shown;
                if changed {
                    self.space_rect = Some(rect);
                    self.space_w = lw;
                    self.space_h = lh;
                    self.main_h = lh;
                    self.space_placed = None;
                    self.present_space(window, ops);
                    cx.notify();
                }
            }
            SpacePreviewMsg::PaneRaise { gen } => {
                // Explorer 回到前台：窗格非置顶，需重新插到 Explorer 正上方，
                // 否则会压在 Explorer 后面、露出底层 GDI 留白。
                if !self.pane_mode || gen != self.space_gen || !self.space_shown {
                    return;
                }
                if let Some(raw) = hwnd_raw(window) {
                    ops.push(HwndOp::RaisePane {
                        raw,
                        owner: self.pane_owner,
                    });
                }
            }
            SpacePreviewMsg::PaneHide { child } => {
                if !self.pane_mode || self.pane_child != child {
                    return;
                }
                if self.space_shown {
                    if let Some(raw) = hwnd_raw(window) {
                        ops.push(HwndOp::Hide { raw });
                    }
                }
                self.space_active = false;
                self.space_mode = false;
                self.pane_mode = false;
                self.pane_child = 0;
                self.pane_owner = 0;
                self.space_shown = false;
                self.space_rect = None;
                self.space_placed = None;
                self.active = false;
                self.visible = false;
                self.chrome_dark = None;
                self.chrome_pane = None;
                self.chrome_glass = None;
                cx.notify();
            }
            SpacePreviewMsg::Ocr {
                gen,
                path,
                lines,
                text,
            } => {
                // 仅接收当前空格/窗格帧、当前文件的 OCR 结果，旧代际/旧文件直接丢弃。
                if !self.space_active || !self.space_mode || gen != self.space_gen {
                    return;
                }
                if self.file_paths.first().map(String::as_str) != Some(path.as_str()) {
                    return;
                }
                self.ocr_flat = Arc::new(logic::flatten_ocr_words(&lines));
                self.ocr = lines;
                if !text.trim().is_empty() {
                    // 二维码/OCR 有结果时在底栏信息补一个轻量标记，不改变窗口尺寸。
                    if !self.info.contains("OCR") {
                        self.info.push_str(" · OCR");
                    }
                }
                cx.notify();
            }
            SpacePreviewMsg::Frame(f) => {
                if self.space_active && f.gen < self.space_gen {
                    return;
                }
                let gen_changed =
                    !self.space_active || self.space_gen != f.gen || self.space_frame != f.frame;
                let old_path = self.file_paths.first().cloned().unwrap_or_default();
                let dock = f.pane;
                let content_changed =
                    self.doc_path != f.doc_path || self.text != f.text || old_path != f.path;
                self.space_mode = true;
                self.space_active = true;
                self.pane_mode = dock.is_some();
                match dock {
                    Some(d) => {
                        self.pane_child = d.child;
                        self.pane_owner = d.owner;
                    }
                    None => {
                        self.pane_child = 0;
                        self.pane_owner = 0;
                    }
                }
                self.space_gen = f.gen;
                self.space_frame = f.frame;
                self.active = true;
                self.loading = f.loading;
                self.info = f.info.clone();
                self.text = f.text;
                self.mono = f.mono;
                let img = raster(&f.image);
                let iw = f.image.width();
                let ih = f.image.height();
                self.image = img;
                self.img_w = iw.max(1) as f32;
                self.img_h = ih.max(1) as f32;
                self.ocr = Vec::new();
                self.ocr_flat = Arc::new(Vec::new());
                self.qr = f.qr;
                self.sel = [0.0; 4];
                self.sel_on = false;
                self.dark = f.dark;
                // 预览窗格与空格预览同源使用全局材质（Acrylic / Glass）；窗格面板
                // 的半透明底色在 render 里控制，窗口本身仍为直角无阴影的原生轮廓。
                self.glass = f.glass;
                self.opacity = if dock.is_some() { 1.0 } else { f.opacity };
                self.ui_accent = f.accent;
                self.batch_mode = f.batch_mode;
                self.kind_label = space_kind_label(&f.path, f.doc.as_ref(), iw > 0 && ih > 0);
                let name = std::path::Path::new(&f.path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| f.path.clone());
                self.meta_source = name;
                self.meta_time = if dock.is_some() {
                    t("资源管理器预览").to_string()
                } else {
                    t("空格快速预览 · Esc 关闭").to_string()
                };
                self.meta_detail = f.info.clone();
                self.actions = Vec::new();
                self.file_paths = vec![f.path.clone()];
                self.file_idx = 0;
                self.gallery = Vec::new();
                let doc_changed = self.doc_path != f.doc_path;
                self.doc = f.doc;
                self.doc_path = f.doc_path;
                self.size_text = preview_size_text(&self.file_paths, 0, &self.doc_path);
                // 窗格模式：直接贴齐 Explorer 预览窗格子窗口的屏幕矩形（物理像素 → 逻辑像素），
                // 不做内容自适应；空格预览仍按内容计算理想尺寸。
                let mut pane_show = false;
                if let Some(d) = dock {
                    let (x, y, pw, ph) = d.rect;
                    // 逻辑尺寸走统一口径 `pane_logical_size`（与后续每 100ms 的
                    // `PanePlace` 完全一致）：只用 GPUI 自己的 `scale_factor`，
                    // 绝不用 Explorer 子窗口的 DPI（`d.scale`）——那在混合 DPI
                    // 双屏下会差一倍，表现为窗格里「字号巨大、每行只剩两三个字」。
                    if pw >= 40 && ph >= 40 {
                        // 口径同上：按目标屏 DPI 折算，跨屏时 GPUI 的 scale 由
                        // `place_pane_hwnd` 补发 `WM_DPICHANGED` 跟上。
                        let (lw, lh) = pane_logical_size((x, y, pw, ph), rect_target_scale((x, y, pw, ph)));
                        let geom_changed = self.space_rect != Some((x, y, pw, ph))
                            || (self.space_w - lw).abs() > 0.5
                            || (self.space_h - lh).abs() > 0.5;
                        if gen_changed || geom_changed {
                            self.space_rect = Some((x, y, pw, ph));
                            self.space_w = lw;
                            self.space_h = lh;
                            self.main_h = lh;
                            self.space_placed = None;
                        }
                        pane_show = d.visible;
                    } else {
                        self.space_rect = None;
                        self.space_placed = None;
                    }
                } else {
                    let (want_w, want_h) = space_ideal_size(
                        &f.path,
                        &self.text,
                        self.mono,
                        iw,
                        ih,
                        self.doc.as_ref(),
                        f.loading,
                    );
                    let scale_now = window.scale_factor();
                    let frame = f.frame;
                    // `--space-demo x,y,WxH` / `WxH`：固定矩形，跳过内容自适应
                    // （复现窄小窗口 / 指定落在哪块屏）。
                    let geom = match crate::space_preview::probe_rect() {
                        Some((x, y, pw, ph)) => {
                            let s = if scale_now > 0.1 { scale_now } else { 1.0 };
                            (x, y, pw, ph, pw as f32 / s, ph as f32 / s)
                        }
                        None => space_layout_for_content(frame, want_w, want_h, scale_now),
                    };
                    let (x, y, pw, ph, lw, lh) = geom;
                    // 跨屏 DPI 诊断：窗口物理矩形与 GPUI 认为的逻辑尺寸必须满足
                    // bounds == 物理 / scale；两者不一致就会出现「字号巨大/标题折行」
                    // 或「正文空白」（内容排到窗口外）。仅 CLIPX_DEBUG 时打印。
                    if std::env::var_os("CLIPX_DEBUG").is_some() {
                        let b = window.bounds();
                        eprintln!(
                            "[space-geom] want={:.0}x{:.0} rect=({},{}) {}x{} lw={:.0} lh={:.0} gpui_bounds={:.0}x{:.0} scale={:.2}",
                            want_w,
                            want_h,
                            x,
                            y,
                            pw,
                            ph,
                            lw,
                            lh,
                            b.size.width.as_f32(),
                            b.size.height.as_f32(),
                            window.scale_factor()
                        );
                    }
                    let geom_changed = self.space_rect != Some((x, y, pw, ph))
                        || (self.space_w - lw).abs() > 0.5
                        || (self.space_h - lh).abs() > 0.5;
                    if gen_changed || geom_changed {
                        self.space_rect = Some((x, y, pw, ph));
                        self.space_w = lw;
                        self.space_h = lh;
                        self.main_h = lh;
                        self.space_placed = None;
                    }
                }
                if gen_changed {
                    self.cancel_width_anim();
                    self.width_cap = None;
                    self.resize_drag = None;
                    self.user_w = None;
                }
                self.link_active = false;
                self.link_loading = false;
                self.link_title.clear();
                self.link_description.clear();
                self.link_url.clear();
                self.link_image = None;
                self.link_favicon = None;
                if content_changed {
                    gpui_kit::base::TextSelection::clear(window, cx);
                    crate::keyboard_hook::clear_preview_text_selection();
                    self.window_sel_text.clear();
                    self.pdf_sel = None;
                    self.pdf_drag = None;
                    self.ocr_range = None;
                    self.ocr_drag = None;
                    self.img_zoom = 1.0;
                    self.img_pan_x = 0.0;
                    self.img_pan_y = 0.0;
                    self.img_view_bounds = None;
                }
                if doc_changed || gen_changed {
                    self.doc_scroll = ScrollHandle::new();
                    self.doc_pdf_src = 0;
                    self.doc_pdf_page = 0;
                    self.doc_pdf_cache = None;
                    self.doc_pdf_scroll = ScrollHandle::new();
                    self.pdf_flat = Arc::new(Vec::new());
                    self.pdf_bounds = None;
                    self.doc_list = gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(600.));
                    self.doc_avg_h = 40.0;
                    self.doc_hint_restored = false;
                    self.doc_pptx_src = 0;
                    self.doc_pptx_w = 0.0;
                    self.doc_sheet_scroll = UniformListScrollHandle::default();
                    self.doc_sheet_hscroll = ScrollHandle::new();
                    self.doc_sheet_idx = 0;
                    self.doc_sheet_sel = None;
                    self.doc_sheet_book = None;
                    self.doc_sheet_book_src = 0;
                    self.doc_images = DocImageCache::default();
                }
                if dock.is_some() {
                    if pane_show {
                        self.present_space(window, ops);
                    } else {
                        self.visible = false;
                        if self.space_shown {
                            if let Some(raw) = hwnd_raw(window) {
                                ops.push(HwndOp::Hide { raw });
                            }
                            self.space_shown = false;
                        }
                        self.space_placed = None;
                    }
                } else {
                    self.present_space(window, ops);
                }
                cx.notify();
            }
        }
    }

    fn present_space(&mut self, window: &mut Window, ops: &mut Vec<HwndOp>) {
        let chrome_changed = self.chrome_dark != Some(self.dark)
            || self.chrome_pane != Some(self.pane_mode)
            || self.chrome_glass != Some(self.glass);
        if chrome_changed {
            PANE_ACRYLIC_DARK.store(self.dark, std::sync::atomic::Ordering::Relaxed);
            PANE_ACRYLIC_GLASS.store(self.glass, std::sync::atomic::Ordering::Relaxed);
            ACRYLIC_DARK.store(self.dark, std::sync::atomic::Ordering::Relaxed);
            ACRYLIC_GLASS.store(self.glass, std::sync::atomic::Ordering::Relaxed);
            apply_popup_style(window, false, self.dark, false, self.pane_mode);
            self.chrome_dark = Some(self.dark);
            self.chrome_pane = Some(self.pane_mode);
            self.chrome_glass = Some(self.glass);
            if self.pane_mode {
                // 样式切换（含置顶标志变更）后重新按 owner 插入 z-order。
                self.space_placed = None;
            }
        }
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        self.hwnd_raw = raw;
        let Some((x, y, pw, ph)) = self.space_rect else {
            return;
        };
        {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static N: AtomicUsize = AtomicUsize::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 200 {
                #[cfg(windows)]
                let win_dpi = unsafe {
                    windows::Win32::UI::HiDpi::GetDpiForWindow(
                        windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void),
                    )
                };
                #[cfg(not(windows))]
                let win_dpi = 0;
                pane_trace(format!(
                    "[present] rect={pw}x{ph}@{x},{y} space={:.0}x{:.0} gpui={:.2} win_dpi={win_dpi} target={:.2} win={:?} pane={} shown={}",
                    self.space_w,
                    self.space_h,
                    window.scale_factor(),
                    rect_target_scale((x, y, pw, ph)),
                    pane_window_rect(raw),
                    self.pane_mode,
                    self.space_shown,
                ));
            }
        }
        if std::env::var_os("CLIPX_DEBUG").is_some()
            && PRESENT_LOG_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24
        {
            eprintln!(
                "[pane-out] rect={pw}x{ph} space={:.0}x{:.0} gpui_scale={:.2} win_dpi={} target={:.2}",
                self.space_w,
                self.space_h,
                window.scale_factor(),
                {
                    #[cfg(windows)]
                    {
                        use windows::Win32::UI::HiDpi::GetDpiForWindow;
                        unsafe { GetDpiForWindow(windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void)) }
                    }
                    #[cfg(not(windows))]
                    {
                        0
                    }
                },
                rect_target_scale((x, y, pw, ph))
            );
        }
        // 窗格模式必须先「亮窗」再「落位」：Windows 只在**可见**窗口跨显示器
        // 移动时补发 `WM_DPICHANGED`，而隐藏窗口被 `SetWindowPos` 直接挪到副屏
        // 是静默的 —— 那样 GPUI 的 `scale_factor` 会一直停在主屏那档（200%），
        // 副屏上就出现「内容放大一倍、每行只剩两三个字」。先 Show 再 Place，
        // 让系统按真实路径发 DPI 消息，scale 才会跟着屏走。
        if self.pane_mode && !self.space_shown {
            ops.push(HwndOp::ShowPane {
                raw,
                owner: self.pane_owner,
            });
            // 窗格浮窗的 HWND 也记到同一处：`--pane-demo` 抓图与真机排查都靠它。
            SPACE_PREVIEW_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
            self.space_shown = true;
        }
        if self.space_placed != Some((x, y, pw, ph)) {
            ops.push(if self.pane_mode {
                HwndOp::PlacePane {
                    raw,
                    owner: self.pane_owner,
                    x,
                    y,
                    w: pw,
                    h: ph,
                }
            } else {
                HwndOp::PlaceSpace {
                    raw,
                    x,
                    y,
                    w: pw,
                    h: ph,
                }
            });
            self.space_placed = Some((x, y, pw, ph));
        }
        self.pending_show = false;
        self.visible = true;
        if !self.space_shown {
            if self.pane_mode {
                ops.push(HwndOp::ShowPane {
                    raw,
                    owner: self.pane_owner,
                });
            } else {
                SPACE_PREVIEW_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
                ops.push(HwndOp::Show { raw });
            }
            self.space_shown = true;
        }
    }

    fn present(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        main_hwnd: isize,
        follow: bool,
        reveal: bool,
    ) {
        if !self.active {
            self.pending_show = false;
            self.cancel_width_anim();
            if self.visible {
                if let Some(raw) = hwnd_raw(window) {
                    self.hwnd_ops.push(HwndOp::Hide { raw });
                }
                crate::mouse_hook::PREVIEW_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
                self.visible = false;
                self.chrome_dark = None;
                self.chrome_pane = None;
                self.chrome_glass = None;
            }
            return;
        }
        if self.chrome_dark != Some(self.dark)
            || self.chrome_pane != Some(false)
            || self.chrome_glass != Some(self.glass)
        {
            ACRYLIC_GLASS.store(self.glass, std::sync::atomic::Ordering::Relaxed);
            apply_popup_style(window, false, self.dark, false, false);
            self.chrome_dark = Some(self.dark);
            self.chrome_pane = Some(false);
            self.chrome_glass = Some(self.glass);
        }
        // 首次出现必须一次到位：宽度依赖主窗位置和图片比例，
        // 任一还没就绪就先别亮窗，否则会「先窄后宽」闪一下。
        if reveal && (main_hwnd == 0 || self.loading) {
            self.pending_show = true;
            self.visible = false;
            return;
        }
        // 先量主窗两侧还有多少地方：放不下就收窄预览，别让它盖到列表上。
        self.width_cap = preview_width_cap(main_hwnd);
        let target = self.desired_width();
        // 与主弹窗同高；物理高度在 place_preview_beside 里按主 HWND 再钉一次。
        let h = self.main_h.max(240.0);
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        self.hwnd_raw = raw;

        // 宽度补间只在「已可见、非首次揭示、非用户拖左缘」时进行：
        // 首次揭示必须一次到位（避免先窄后宽），拖拽跟手不能有插值滞后。
        let dragging = self.resize_drag.is_some();
        let animate_ok = self.visible && !reveal && !dragging && main_hwnd != 0;
        let target_changed = (target - self.anim_to).abs() >= 0.5;
        if !animate_ok {
            self.cancel_width_anim();
            self.anim_to = target;
            self.cur_w = target;
        } else if target_changed || (!self.width_animating && (target - self.cur_w).abs() >= 1.0) {
            if (target - self.cur_w).abs() >= 1.0 {
                // 切换条目导致理想宽度变化（图片比例 / 链接卡 / 文本）：平滑补到新宽。
                self.start_width_anim(target, cx);
            } else {
                self.cancel_width_anim();
                self.anim_to = target;
                self.cur_w = target;
            }
        }

        // follow 目前恒为 true（预览始终贴主窗），位置/宽度每帧钉一次；
        // 补间期间 cur_w 是插值宽，动画任务也会在帧间逐帧 PlacePreview。
        let w = self.cur_w;
        self.hwnd_ops.push(HwndOp::PlacePreview {
            main: main_hwnd,
            preview: raw,
            w,
            h,
        });
        PREVIEW_LOGICAL_W.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
        self.pending_logical_sync = Some((w, h));
        self.visible = true;
        if reveal {
            self.pending_show = false;
            self.hwnd_ops.push(HwndOp::Show { raw });
        }
    }

    /// 作废旧的宽度补间任务（代数 +1）。拖拽、隐藏、首次揭示时调用。
    fn cancel_width_anim(&mut self) {
        self.width_anim_gen = self.width_anim_gen.wrapping_add(1);
        self.width_animating = false;
    }

    /// 从当前显示宽补间到 `to`。动画在后台执行器上按 ~vsync 节奏推进，
    /// 每帧只产出一个 PlacePreview；Win32 调用一律在 GPUI update 外执行，
    /// 避免 WM_MOVE/WM_SIZE 同步重入 AsyncApp（与主消息泵同一约束）。
    fn start_width_anim(&mut self, to: f32, cx: &mut Context<Self>) {
        self.anim_from = self.cur_w;
        self.anim_to = to;
        self.anim_started = std::time::Instant::now();
        self.width_animating = (to - self.cur_w).abs() >= 1.0;
        self.width_anim_gen = self.width_anim_gen.wrapping_add(1);
        if !self.width_animating {
            self.cur_w = to;
            return;
        }
        let gen = self.width_anim_gen;
        let entity = cx.entity();
        cx.spawn(async move |_this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let mut op: Option<HwndOp> = None;
                let alive = entity.update(cx, |p, cx| {
                    if p.width_anim_gen != gen || !p.width_animating {
                        return false;
                    }
                    op = p.advance_width(std::time::Instant::now());
                    // 让 GPUI 内容按插值宽度重新布局（文本换行/图片视口）。
                    cx.notify();
                    true
                });
                if let Some(op) = op {
                    run_hwnd_ops(vec![op]);
                }
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// 推进一帧宽度补间，返回这一帧要落到预览 HWND 的 Place 操作。
    fn advance_width(&mut self, now: std::time::Instant) -> Option<HwndOp> {
        let t = ((now.duration_since(self.anim_started).as_secs_f64() * 1000.0)
            / PREVIEW_WIDTH_ANIM_MS as f64)
            .clamp(0.0, 1.0);
        // easeOutQuint：起步快、收尾柔，宽度跟随选中切换时不拖泥带水。
        let e = 1.0 - (1.0 - t).powi(5);
        self.cur_w = if t >= 1.0 {
            self.anim_to
        } else {
            self.anim_from + (self.anim_to - self.anim_from) * e as f32
        };
        PREVIEW_LOGICAL_W
            .store(self.cur_w.to_bits(), std::sync::atomic::Ordering::SeqCst);
        if t >= 1.0 {
            self.width_animating = false;
        }
        let raw = self.hwnd_raw;
        let main = self.main_hwnd;
        if raw == 0 || main == 0 {
            return None;
        }
        Some(HwndOp::PlacePreview {
            main,
            preview: raw,
            w: self.cur_w,
            h: self.main_h.max(240.0),
        })
    }

    /// 内容布局宽度：补间中跟随插值宽（实时 reflow），否则直接用目标宽，
    /// 避免首次出现时按旧宽换行再跳。
    fn layout_width(&self) -> f32 {
        if self.width_animating {
            self.cur_w
        } else {
            self.desired_width()
        }
    }
}

impl Render for PreviewFloat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        fps_tick("preview");
        if !self.active || !self.visible {
            self.pending_show = false;
            return div().size_full();
        }
        let pal = self.pal();
        let pane = self.pane_mode;
        // 预览卡面要比主列表略实一点，避免正文/路径透底看不清。
        // 资源管理器预览窗格模式直接不透明，避免与底层 Explorer 子窗口叠影。
        let alpha = if pane {
            // 窗格材质：面板底色留出约二到三成透感，让 Acrylic 模糊与主题 tint
            // 透出来；仍保持较高不透明度，保证正文/表格可读。
            match (pal.dark, pal.glass) {
                (true, true) => 0xA8,
                (true, false) => 0xB0,
                (false, true) => 0xA0,
                (false, false) => 0xAA,
            }
        } else {
            let a = (self.opacity.clamp(0.45, 1.0) * 0xB8 as f64) as u8;
            backdrop_alpha(a, self.pal())
        };
        // 资源管理器预览窗格是原生窗格的替身：直角、无边框、无高光、贴满窗格；
        // 底色半透明叠在窗口材质（Acrylic/Glass）上，看起来更轻盈高级。
        let panel_radius = if pane { 0.0 } else { pal.radius_panel() };
        let panel_bg = if pane { pal.preview_bg } else { pal.card };
        let loading = self.loading;
        let space = self.space_mode;
        let text = clip_preview(&self.text);
        let mono = self.mono;
        let image = self.image.clone();
        let lines = self.ocr.clone();
        let _sel = self.sel;
        let sel_on = self.sel_on;
        let img_w = self.img_w;
        let img_h = self.img_h;
        let kind_label = if self.kind_label.is_empty() {
            t("条目").to_string()
        } else {
            self.kind_label.clone()
        };
        let actions = self.actions.clone();
        let color_hit = logic::parse_clipboard_color(&self.text).is_some();
        let gallery = self.gallery.clone();
        let file_paths = self.file_paths.clone();
        let file_idx = self.file_idx;
        let show_gallery = file_paths.len() > 1;
        // 宽度补间期间按插值宽布局，文本/图片视口才会随窗口平滑 reflow。
        let preview_w = self.layout_width();
        // 空格快速预览只有一条精简标题栏 + 正文，不预留底部元信息栏。
        let (max_w, max_h) = if space {
            (
                (preview_w - 20.0).max(160.0),
                if pane {
                    // 窗格预览吃满整个右侧窗格高度，不再按 760px 截断。
                    (self.main_h - 46.0).max(90.0)
                } else {
                    (self.main_h - 46.0).clamp(90.0, 760.0)
                },
            )
        } else {
            (
                (preview_w - 36.0).max(160.0),
                (self.main_h - if show_gallery { 190.0 } else { 120.0 }).clamp(100.0, 620.0),
            )
        };
        // 视口吃满可用舞台：宽图上下空白留给滚轮放大，而不是把容器缩成图片高。
        // 图片本身仍由 contain_geom 在视口内居中 letterbox。
        //
        // 关键：这里的尺寸必须等于「真正布局出来的视口」。外层舞台还有 p(8px)，
        // 不减它的话图层会比视口大一圈：图片右/下被裁，overlay 越往边越偏，
        // 而且偏多少随图片长宽比变化（表现为「有时准有时不准」）。
        let box_w = (max_w - 16.0).max(120.0);
        let box_h = (max_h - 16.0).max(90.0);
        let tx = self.evt_tx.clone();
        let entity = cx.entity();
        let img_zoom = self.img_zoom.clamp(1.0, 6.0);
        let img_pan_x = self.img_pan_x;
        let img_pan_y = self.img_pan_y;
        let ocr_range = self.ocr_range;
        let flat_words = self.ocr_flat.clone();
        let qr_codes = self.qr.clone();
        let link_active = self.link_active;
        let link_loading = self.link_loading;
        let link_title = self.link_title.clone();
        let link_description = self.link_description.clone();
        let link_url = self.link_url.clone();
        let link_image = self.link_image.clone();
        let link_favicon = self.link_favicon.clone();
        let meta_source = self.meta_source.clone();
        let meta_time = self.meta_time.clone();
        let meta_detail = self.meta_detail.clone();
        let size_text = self.size_text.clone();
        // 结构化文档富预览：docx / markdown / pptx / xlsx 由 xdoc-gpui 原生绘制。
        let rich_body = self
            .doc
            .clone()
            .map(|d| self.render_rich_body(&d, cx));
        let has_rich_doc = rich_body.is_some();
        let pdf_active = matches!(self.doc, Some(clipx_doc::RichDoc::Pdf(_)));
        // PDF 文字是叠加在光栅页上的文本层（本地选区），不参与 GPUI 窗口选区。
        let doc_selectable = has_rich_doc && !pdf_active;
        let doc_copyable = has_rich_doc;
        let pdf_has_sel = pdf_active && self.pdf_sel.is_some() && !self.pdf_flat.is_empty();
        // 非 PDF 文档 / 纯文本 / 代码走 GPUI 窗口选区，选中后按钮文案同步切成「复制选区」。
        // 每帧顺手刷新选区文本快照：选区变化会触发重绘，而点击复制按钮时
        // capture 阶段会先清空选区，按钮回调里只能依赖上一帧快照。
        let window_has_sel = if !pdf_active {
            let has = gpui_kit::base::TextSelection::has_selection(window, cx);
            if has {
                let sel = gpui_kit::base::TextSelection::selected_text(window, cx);
                if sel.trim().is_empty() {
                    if !self.window_sel_text.is_empty() {
                        self.window_sel_text.clear();
                        crate::keyboard_hook::clear_preview_text_selection();
                    }
                } else if self.window_sel_text != sel {
                    self.window_sel_text = sel.clone();
                    // 同步给全局键盘钩子：格浮层带 .occlude()，鼠标释放不会冒泡
                    // 到根部 on_mouse_up，Ctrl+C 需靠这里缓存的选中文本接管。
                    crate::keyboard_hook::set_preview_text_selection(Some(sel));
                }
            } else if !self.window_sel_text.is_empty() {
                self.window_sel_text.clear();
                crate::keyboard_hook::clear_preview_text_selection();
            }
            has
        } else {
            self.window_sel_text.clear();
            false
        };
        let text_selectable = !has_rich_doc
            && image.is_none()
            && !loading
            && !color_hit
            && !link_active;

        let ui = div()
            .size_full()
            .relative()
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, window, cx| {
                // PDF 本地选区优先：GPUI 窗口选区里没有 PDF 文本层。
                let sel = this.pdf_selected_text().or_else(|| {
                    let sel = gpui_kit::base::TextSelection::selected_text(window, cx);
                    (!sel.trim().is_empty()).then_some(sel)
                });
                crate::keyboard_hook::set_preview_text_selection(sel);
            }))
            .on_mouse_move(cx.listener(|this, _event: &MouseMoveEvent, window, cx| {
                let Some((sx0, w0)) = this.resize_drag else {
                    return;
                };
                let (sx, _) = cursor_screen();
                // 左缘外推加宽、内收变窄（贴主窗那一侧不动）。
                let nw = (w0 + (sx0 - sx) as f32).clamp(PREVIEW_FLOAT_W_MIN, PREVIEW_FLOAT_W_MAX);
                if (nw - this.desired_width()).abs() < 0.5 {
                    return;
                }
                this.user_w = Some(nw);
                let main = this.main_hwnd;
                this.present(window, cx, main, true, false);
                // 拖拽中立刻落 HWND，不等下一轮 PopupMsg。
                let ops = this.take_hwnd_ops();
                let _ = this.take_logical_sync();
                run_hwnd_ops(ops);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.resize_drag = None;
                }),
            )
            .child(
                div()
                    .size_full()
                    .rounded(px(panel_radius))
                    .bg(rgba_hex(panel_bg, alpha))
                    .when(!pane, |this| {
                        this.border_1()
                            // 和主卡片同一条规则：浅色底用深色发丝线，别让圆角在深壁纸上发光。
                            .border_color(if pal.dark {
                                rgba_hex(0xFFFFFF, 0x1C)
                            } else {
                                rgba_hex(0x0F172A, 0x22)
                            })
                    })
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .relative()
                            .rounded(px(panel_radius))
                            .overflow_hidden()
                            .when(!pane, |this| this.child(card_sheen(pal)))
                            .child(
                                div()
                                    .h(px(if space { 34. } else { 36. }))
                                    .px(px(if space { 12. } else { 14. }))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .when(space, |this| {
                                        // 空格预览精简标题：文件名 + 类型/大小 + Esc 提示，一行搞定。
                                        let right = if size_text.is_empty() {
                                            kind_label.clone()
                                        } else {
                                            format!("{kind_label} · {}", localize_size(&size_text))
                                        };
                                        this.child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .overflow_hidden()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ink(pal))
                                                .text_ellipsis()
                                                .child(meta_source.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .whitespace_nowrap()
                                                .text_size(px(10.5))
                                                .text_color(ink_muted(pal))
                                                .child(right),
                                        )
                                        .when(!pane, |this| {
                                            this.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_size(px(10.))
                                                    .text_color(ink_muted(pal))
                                                    .child(t("Esc 关闭")),
                                            )
                                        })
                                    })
                                    .when(!space, |this| {
                                        this.child(
                                            div()
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ink_muted(pal))
                                                .child(t("预览")),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.))
                                                .py(px(2.))
                                                .rounded(px(5.))
                                                .border_1()
                                                .border_color(rgba_hex(pal.accent_ink, 0x55))
                                                .bg(rgba_hex(pal.mode, 0x28))
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(paint(pal.accent_ink))
                                                .child(kind_label),
                                        )
                                        .child(div().flex_1())
                                    })
                                    .when(!space && (sel_on || doc_copyable || text_selectable), |this| {
                                        let tx = tx.clone();
                                        let entity = entity.clone();
                                        let ocr_copy = sel_on;
                                        let copy_label = if ocr_copy || (pdf_active && pdf_has_sel) || window_has_sel {
                                            t("复制选区")
                                        } else {
                                            t("复制文字")
                                        };
                                        this.child(
                                            div()
                                                .id("clipx-preview-copy")
                                                .px(px(8.))
                                                .py(px(3.))
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .bg(rgba_hex(pal.mode, 0x33))
                                                .text_size(px(11.))
                                                .text_color(paint(pal.accent_ink))
                                                .child(copy_label)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    move |_, window, cx| {
                                                        if ocr_copy {
                                                            let _ = tx.send(AppEvt::PreviewCopySelection);
                                                        } else {
                                                            entity.update(cx, |this, cx| {
                                                                this.copy_doc_text(window, cx);
                                                            });
                                                        }
                                                        cx.stop_propagation();
                                                    },
                                                ),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .m(px(if pane {
                                        0.
                                    } else if space {
                                        8.
                                    } else {
                                        12.
                                    }))
                                    .mt(px(if pane || space { 0. } else { 2. }))
                                    .rounded(px(if pane {
                                        0.
                                    } else if space {
                                        10.
                                    } else {
                                        12.
                                    }))
                                    .bg(rgba_hex(
                                        pal.preview_bg,
                                        if pane {
                                            // 第二层只轻铺底色，避免把窗口材质完全盖死。
                                            if pal.dark { 0x3C } else { 0x30 }
                                        } else if pal.dark {
                                            0xAA
                                        } else {
                                            0xEE
                                        },
                                    ))
                                    .when(!pane, |this| {
                                        this.border_1().border_color(rgba_hex(
                                            pal.border,
                                            if pal.dark { 0x40 } else { 0x70 },
                                        ))
                                    })
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .on_scroll({
                                        let entity = entity.clone();
                                        let tx = tx.clone();
                                        move |event: &ScrollEvent, _, cx| {
                                            if has_rich_doc {
                                                return;
                                            }
                                            let up = scroll_up(event);
                                            let mx = event.position.x.as_f32();
                                            let my = event.position.y.as_f32();
                                            entity.update(cx, |this, cx| {
                                                let z0 = this.img_zoom.clamp(1.0, 6.0);
                                                let z1 = (z0 * if up { 1.12 } else { 1.0 / 1.12 })
                                                    .clamp(1.0, 6.0);
                                                if (z1 - z0).abs() > 0.0001 {
                                                    // 绕鼠标缩放：保持指针下的图内容不动。
                                                    if let Some((vx, vy, _, _)) = this.img_view_bounds
                                                    {
                                                        let lx = mx - vx;
                                                        let ly = my - vy;
                                                        let f = z1 / z0;
                                                        this.img_pan_x =
                                                            lx - (lx - this.img_pan_x) * f;
                                                        this.img_pan_y =
                                                            ly - (ly - this.img_pan_y) * f;
                                                    }
                                                }
                                                this.img_zoom = z1;
                                                if this.img_zoom <= 1.01 {
                                                    this.img_pan_x = 0.0;
                                                    this.img_pan_y = 0.0;
                                                }
                                                let _ = tx.send(AppEvt::PreviewZoom(this.img_zoom));
                                                cx.notify();
                                            });
                                            cx.stop_propagation();
                                        }
                                    })
                                    .when(image.is_some() && !loading, |this| {
                                        this.child(preview_image_ocr_viewport(
                                            image.clone().unwrap(),
                                            box_w,
                                            box_h,
                                            img_w,
                                            img_h,
                                            img_zoom,
                                            img_pan_x,
                                            img_pan_y,
                                            flat_words,
                                            ocr_range,
                                            sel_on,
                                            qr_codes.clone(),
                                            pal,
                                            entity.clone(),
                                            tx.clone(),
                                        ))
                                    })
                                    .when_some(rich_body, |this, body| {
                                        let mut wrap = div().flex_1().min_h(px(0.)).flex().flex_col();
                                        if doc_selectable {
                                            let tx = tx.clone();
                                            wrap = wrap.on_mouse_down(
                                                MouseButton::Left,
                                                move |_, _, _| {
                                                    let _ = tx.send(AppEvt::PreviewTextFocus(true));
                                                },
                                            );
                                        }
                                        this.child(wrap.child(body))
                                    })
                                    .when(link_active && image.is_none() && !loading && !has_rich_doc, |this| {
                                        this.child(preview_link_body(
                                            link_loading,
                                            link_title.clone(),
                                            link_description.clone(),
                                            link_url.clone(),
                                            link_image.clone(),
                                            link_favicon.clone(),
                                            text.clone(),
                                            pal,
                                            tx.clone(),
                                        ))
                                    })
                                    .when(color_hit && image.is_none() && !has_rich_doc, |this| {
                                        this.child(preview_color_body(&text, pal, tx.clone()))
                                    })
                                    .when(!color_hit && mono && image.is_none() && lines.is_empty() && !has_rich_doc, |this| {
                                        this.child(preview_code_body(text.clone(), pal, tx.clone()))
                                    })
                                    .when(image.is_none() && !color_hit && !link_active && !(mono && lines.is_empty()) && !has_rich_doc, |this| {
                                        this.child(
                                            div()
                                                .id("clipx-preview-text")
                                                .flex_1()
                                                .min_h(px(0.))
                                                .px(px(14.))
                                                .py(px(12.))
                                                .overflow_y_scroll()
                                                .text_size(px(13.))
                                                .text_color(ink(pal))
                                                .when(mono, |style| style.font_family("Consolas"))
                                                .cursor_text()
                                                .child(SelectableStyledText::new(
                                                    ("clipx-preview-plain-text", 0u64),
                                                    SharedString::from(text.clone()),
                                                    Vec::new(),
                                                    0,
                                                ))
                                                .on_mouse_down(MouseButton::Left, {
                                                    let tx = tx.clone();
                                                    move |_, _, _| {
                                                        let _ = tx.send(AppEvt::PreviewTextFocus(true));
                                                    }
                                                }),
                                        )
                                    }),
                            )
                            // 缩略图条放在预览内容区外，避免大图把轮播裁掉。
                            .when(show_gallery, |this| {
                                this.child(preview_file_strip(
                                    gallery.clone(),
                                    file_idx,
                                    file_paths.clone(),
                                    preview_w,
                                    pal,
                                    tx.clone(),
                                ))
                            })
                            // 左侧三行纯内容（无标题）+ 右侧操作；空格预览是精简模式，不画底栏。
                            .when(!space, |this| {
                                this.child(
                                div()
                                    .mx(px(14.))
                                    .mb(px(10.))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .flex()
                                            .flex_col()
                                                                                        .gap(px(2.))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w(px(0.))
                                                    .flex()
                                                    .items_baseline()
                                                    .gap(px(8.))
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .max_w(px(140.))
                                                            .child(preview_meta_line(meta_source, pal)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.))
                                                            .child(preview_meta_line(meta_detail, pal)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w(px(0.))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.))
                                                            .child(preview_meta_line(meta_time, pal)),
                                                    )
                                                    .when(!loading && !size_text.is_empty(), |this| {
                                                        this.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px(px(6.))
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .border_1()
                                                                .border_color(rgba_hex(
                                                                    pal.border,
                                                                    if pal.dark { 0x55 } else { 0x77 },
                                                                ))
                                                                .bg(rgba_hex(
                                                                    pal.surface,
                                                                    if pal.dark { 0x66 } else { 0xCC },
                                                                ))
                                                                .whitespace_nowrap()
                                                                .text_size(px(10.))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(ink_secondary(pal))
                                                                .child(localize_size(&size_text)),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .flex_shrink_0()
                                            .children(actions.into_iter().enumerate().map(|(i, act)| {
                                                preview_action_btn(i as u64, act, pal, tx.clone())
                                            })),
                                    ),
                                )
                            })
                    ),
            )
            // 左缘拖宽热区。
            .child(
                div()
                    .id("clipx-preview-resize")
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .h_full()
                    .w(px(6.))
                    .cursor_ew_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.space_mode {
                                return;
                            }
                            let (sx, _) = cursor_screen();
                            let w = this.desired_width();
                            this.resize_drag = Some((sx, w));
                            cx.stop_propagation();
                        }),
                    ),
            );
        self.pending_show = false;
        ui
    }
}

fn preview_action_btn(
    id: u64,
    act: PreviewAction,
    pal: Pal,
    tx: mpsc::Sender<AppEvt>,
) -> AnyElement {
    let action = act.action;
    let on_click = move |_: &MouseDownEvent, _: &mut Window, _: &mut App| {
        if let Some(parsed) = logic::parse_menu_action(action) {
            let _ = tx.send(AppEvt::MenuAction(parsed));
        }
    };
    if act.primary {
        return div()
            .id(("clipx-pv-act", id))
            .flex_1()
            .h(px(34.))
            .rounded(px(9.))
            .cursor_pointer()
            .bg(paint(pal.mode))
            .hover(|style| style.bg(paint(pal.mode_hover)))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(paint(0xFFFFFF))
            .child(mark(menu_icon(action), paint(0xFFFFFF), 14.))
            .child(act.label)
            .on_mouse_down(MouseButton::Left, on_click)
            .into_any_element();
    }
    if act.icon_only {
        let icon_color = if act.danger {
            paint(pal.danger)
        } else {
            ink_secondary(pal)
        };
        return div()
            .id(("clipx-pv-act", id))
            .w(px(34.))
            .h(px(34.))
            .rounded(px(9.))
            .cursor_pointer()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgba_hex(
                if act.danger { pal.danger } else { pal.border },
                if pal.dark { 0x66 } else { 0x88 },
            ))
            .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xCC }))
            .hover(|style| style.bg(paint(pal.hover)))
            .child(mark(menu_icon(action), icon_color, 14.))
            .on_mouse_down(MouseButton::Left, on_click)
            .into_any_element();
    }
    div()
        .id(("clipx-pv-act", id))
        .h(px(34.))
        .px(px(10.))
        .rounded(px(9.))
        .cursor_pointer()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(rgba_hex(pal.border, if pal.dark { 0x66 } else { 0x88 }))
        .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xCC }))
        .hover(|style| style.bg(paint(pal.hover)))
        .text_size(px(11.))
        .text_color(ink_secondary(pal))
        .child(act.label)
        .on_mouse_down(MouseButton::Left, on_click)
        .into_any_element()
}

/// 当前预览文件的大小文案：优先取文件列表里正在预览的那一项，其次取富文档源路径。
/// 只对真实存在的普通文件返回，剪贴板纯文本/链接等没有源文件的预览为空。
fn preview_size_text(file_paths: &[String], file_idx: usize, doc_path: &str) -> String {
    let path = file_paths
        .get(file_idx)
        .or_else(|| file_paths.first())
        .map(String::as_str)
        .filter(|p| !p.is_empty())
        .or_else(|| (!doc_path.is_empty()).then_some(doc_path));
    let Some(path) = path else {
        return String::new();
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    if !meta.is_file() {
        return String::new();
    }
    format_file_size(meta.len())
}

fn format_file_size(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if n < KB {
        format!("{n} B")
    } else if n < MB {
        format!("{:.1} KB", n as f64 / KB as f64)
    } else {
        format!("{:.1} MB", n as f64 / MB as f64)
    }
}

fn preview_meta_line(value: String, pal: Pal) -> impl IntoElement {
    let text = if value.trim().is_empty() {
        "—".to_string()
    } else {
        value
    };
    div()
        .w_full()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(11.))
        .text_color(ink_secondary(pal))
        .child(text)
}

#[allow(dead_code)]
fn preview_meta_cell(label: &str, value: String, pal: Pal, with_divider: bool) -> impl IntoElement {
    let _ = (label, with_divider);
    preview_meta_line(value, pal)
}

fn preview_meta_from_rows(
    rows: &[PopupRow],
    selected: i32,
) -> (String, String, String, bool, i32) {
    let Some(row) = rows.iter().find(|r| r.idx == selected) else {
        return (t("条目").to_string(), String::new(), String::new(), false, 0);
    };
    let kind_label = match row.kind {
        1 => t("图片"),
        2 => t("文件"),
        3 => t("富文本"),
        4 => t("短语"),
        _ => t("文本"),
    }
    .to_string();
    let pinned = row.sub.contains("已置顶");
    let source = row
        .sub
        .split(" · ")
        .map(str::trim)
        .find(|part| {
            !part.is_empty()
                && *part != "已置顶"
                && *part != "正文命中"
                && !part.starts_with("队列 ")
                && !part.ends_with("个文件")
                && !part.starts_with("短语")
        })
        .unwrap_or("")
        .to_string();
    (kind_label, source, row.time_ago.clone(), pinned, row.kind)
}

fn color_to_rgb(hex: u32) -> (u8, u8, u8) {
    (((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8)
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u32, u32, u32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    if (max - min).abs() < f32::EPSILON {
        return (0, 0, (l * 100.0).round() as u32);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if (max - rf).abs() < f32::EPSILON {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() < f32::EPSILON {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    } / 6.0;
    (
        (h * 360.0).round() as u32,
        (s * 100.0).round() as u32,
        (l * 100.0).round() as u32,
    )
}

fn preview_color_body(text: &str, pal: Pal, tx: mpsc::Sender<AppEvt>) -> AnyElement {
    let Some((rgb, hex)) = logic::parse_clipboard_color(text) else {
        return div().into_any_element();
    };
    let (r, g, b) = color_to_rgb(rgb);
    let (h, s, l) = rgb_to_hsl(r, g, b);
    let desc = text
        .lines()
        .skip(1)
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string();
    let rows = [
        ("HEX", hex.clone()),
        ("RGB", format!("{r}, {g}, {b}")),
        ("HSL", format!("{h}°, {s}%, {l}%")),
    ];
    div()
        .id("clipx-preview-color")
        .flex_1()
        .min_h(px(0.))
        .px(px(14.))
        .py(px(12.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .h(px(118.))
                .rounded(px(11.))
                .border_1()
                .border_color(rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x77 }))
                .bg(paint(rgb)),
        )
        .child(
            div()
                .mt(px(12.))
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .font_family("Consolas")
                .text_color(ink(pal))
                .child(hex),
        )
        .when(!desc.is_empty(), |this| {
            this.child(
                div()
                    .mt(px(4.))
                    .text_size(px(12.))
                    .text_color(ink_secondary(pal))
                    .child(desc),
            )
        })
        .child(
            div()
                .mt(px(12.))
                .rounded(px(8.))
                .overflow_hidden()
                .border_1()
                .border_color(rgba_hex(pal.border, if pal.dark { 0x44 } else { 0x66 }))
                .flex()
                .flex_col()
                .children(rows.into_iter().enumerate().map(|(i, (k, v))| {
                    let tx = tx.clone();
                    let copy_v = v.clone();
                    div()
                        .id(("clipx-color-row", i as u64))
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .bg(rgba_hex(pal.surface, if pal.dark { 0x88 } else { 0xCC }))
                        .when(i + 1 < 3, |this| {
                            this.border_b_1().border_color(rgba_hex(
                                pal.border,
                                if pal.dark { 0x33 } else { 0x55 },
                            ))
                        })
                        .child(
                            div()
                                .w(px(32.))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ink_muted(pal))
                                .child(k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .font_family("Consolas")
                                .text_size(px(11.))
                                .text_color(ink(pal))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(v),
                        )
                        .child(
                            div()
                                .id(("clipx-color-copy", i as u64))
                                .h(px(22.))
                                .px(px(8.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x77 }))
                                .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xAA }))
                                .hover(|style| style.border_color(paint(pal.accent_ink)))
                                .text_size(px(10.))
                                .text_color(ink_secondary(pal))
                                .child(t("复制"))
                                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                    let _ = tx.send(AppEvt::CopyPlain(copy_v.clone()));
                                }),
                        )
                })),
        )
        .into_any_element()
}

fn preview_code_body(text: String, pal: Pal, tx: mpsc::Sender<AppEvt>) -> AnyElement {
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    let mut col = div()
        .id("clipx-preview-code")
        .flex_1()
        .min_h(px(0.))
        .px(px(10.))
        .py(px(10.))
        .overflow_y_scroll()
        .font_family("Consolas")
        .flex()
        .flex_col()
        .gap(px(1.))
        .on_mouse_down(MouseButton::Left, move |_, _, _| {
            let _ = tx.send(AppEvt::PreviewTextFocus(true));
        });
    for (i, line) in lines.into_iter().take(400).enumerate() {
        col = col.child(
            div()
                .id(("clipx-code-line", i as u64))
                .flex()
                .gap(px(10.))
                .child(
                    div()
                        .w(px(28.))
                        .text_size(px(10.))
                        .text_color(ink_muted(pal))
                        .child(format!("{}", i + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(12.))
                        .text_color(ink(pal))
                        .child(SelectableStyledText::new(
                            ("clipx-code-line-text", i as u64),
                            SharedString::from(if line.is_empty() {
                                " ".to_string()
                            } else {
                                line
                            }),
                            Vec::new(),
                            i as u64,
                        )),
                ),
        );
    }
    col.into_any_element()
}

const FILE_STRIP_CHIP_W: f32 = 114.0;
/// 窄预览（多图片条目按图片比例收窄）下改窄 chip，保证 2 个文件 + 省略号仍能同屏。
const FILE_STRIP_CHIP_W_NARROW: f32 = 104.0;
/// 可见 chip 较少时在剩余宽内适度加宽（上限防止单个文件 chip 过长），
/// 让三文件这类常见场景能用满切换条宽度、显示更多文件名。
const FILE_STRIP_CHIP_W_MAX: f32 = 168.0;
const FILE_STRIP_GAP: f32 = 6.0;
const FILE_STRIP_ARROW_W: f32 = 26.0;
const FILE_STRIP_PAD_X: f32 = 12.0;
const FILE_STRIP_ELLIPSIS_W: f32 = 10.0;

fn file_strip_chip_w(preview_w: f32) -> f32 {
    if preview_w < 420.0 {
        FILE_STRIP_CHIP_W_NARROW
    } else {
        FILE_STRIP_CHIP_W
    }
}

/// 当前可见窗口内实际使用的 chip 宽：在能放下的前提下用满剩余横向空间。
fn file_strip_visible_chip_w(preview_w: f32, visible: usize, left: bool, right: bool) -> f32 {
    let base = file_strip_chip_w(preview_w);
    if visible == 0 {
        return base;
    }
    let ind = usize::from(left) + usize::from(right);
    let children = visible + ind;
    let usable = (preview_w
        - 2.0 * FILE_STRIP_PAD_X
        - 2.0 * FILE_STRIP_ARROW_W
        - 3.0 * FILE_STRIP_GAP
        - 0.5)
        .max(0.0);
    let fixed = ind as f32 * FILE_STRIP_ELLIPSIS_W
        + children.saturating_sub(1) as f32 * FILE_STRIP_GAP;
    let fit = ((usable - fixed) / visible as f32).floor();
    base.max(fit).min(FILE_STRIP_CHIP_W_MAX)
}

/// 多文件缩略条在给定预览宽度下显示的下标窗口 `[start, end)`。
/// 始终包含当前下标；优先居中，放不下再贴边收拢省略号，最后才减少可见 chip 数。
fn preview_file_strip_range(n: usize, idx: usize, preview_w: f32) -> (usize, usize) {
    const MAX_VISIBLE: usize = 8;
    if n == 0 {
        return (0, 0);
    }
    let idx = idx.min(n - 1);
    let chip_w = file_strip_chip_w(preview_w);
    // 两端箭头、外边距和各子项 gap 之外的可用宽。
    let usable = (preview_w
        - 2.0 * FILE_STRIP_PAD_X
        - 2.0 * FILE_STRIP_ARROW_W
        - 3.0 * FILE_STRIP_GAP
        - 0.5)
        .max(0.0);
    let width_for = |k: usize, left: bool, right: bool| -> f32 {
        let ind = usize::from(left) + usize::from(right);
        let children = k + ind;
        k as f32 * chip_w
            + ind as f32 * FILE_STRIP_ELLIPSIS_W
            + children.saturating_sub(1) as f32 * FILE_STRIP_GAP
    };
    let max_vis = n.min(MAX_VISIBLE);
    for vis in (1..=max_vis).rev() {
        let max_start = n - vis;
        let mut cands: Vec<usize> = Vec::new();
        let mut push = |s: usize| {
            if s <= max_start && !cands.contains(&s) {
                cands.push(s);
            }
        };
        push(idx.saturating_sub(vis / 2).min(max_start));
        push(idx.min(max_start));
        push((idx + 1).saturating_sub(vis).min(max_start));
        for start in cands {
            let end = start + vis;
            if width_for(vis, start > 0, end < n) <= usable {
                return (start, end);
            }
        }
    }
    (idx, idx + 1)
}

fn preview_file_strip(
    gallery: Vec<Option<Arc<RenderImage>>>,
    idx: usize,
    paths: Vec<String>,
    preview_w: f32,
    pal: Pal,
    tx: mpsc::Sender<AppEvt>,
) -> AnyElement {
    let n = paths.len();
    if n == 0 {
        return div().into_any_element();
    }
    let idx = idx.min(n - 1);
    let (start, end) = preview_file_strip_range(n, idx, preview_w);
    let chip_w = file_strip_visible_chip_w(
        preview_w,
        end - start,
        start > 0,
        end < n,
    );
    div()
        .id("clipx-file-strip")
        .w_full()
        .flex_shrink_0()
        .px(px(FILE_STRIP_PAD_X))
        .pb(px(10.))
        .pt(px(2.))
        .flex()
        .items_center()
        .gap(px(FILE_STRIP_GAP))
        .child({
            let tx = tx.clone();
            div()
                .id("clipx-file-prev")
                .w(px(FILE_STRIP_ARROW_W))
                .h(px(46.))
                .rounded(px(7.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x77 }))
                .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xCC }))
                .hover(|style| style.bg(paint(pal.hover)))
                .child(mark(IconName::ChevronLeft, ink_secondary(pal), 14.))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let _ = tx.send(AppEvt::PreviewStepImage(-1));
                    // 吃掉按下：否则会冒泡到预览根节点的文本选区逻辑，把正文误选蓝。
                    cx.stop_propagation();
                })
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(6.))
                .when(start > 0, |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child("…"),
                    )
                })
                .children((start..end).map(|i| {
                    let on = i == idx;
                    let tx = tx.clone();
                    let thumb = gallery.get(i).and_then(|t| t.clone());
                    let path = &paths[i];
                    let name = std::path::Path::new(path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path)
                        .to_string();
                    let ext = std::path::Path::new(path)
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_uppercase())
                        .unwrap_or_default();
                    let short_name = name;
                    let ext_badge: String = ext.chars().take(4).collect();
                    div()
                        .id(("clipx-file-chip", i as u64))
                        .w(px(chip_w))
                        .h(px(46.))
                        .px(px(5.))
                        .rounded(px(8.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(if on {
                            paint(pal.accent_ink)
                        } else {
                            rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x77 })
                        })
                        .bg(if on {
                            rgba_hex(pal.surface, 0xDD)
                        } else {
                            rgba_hex(pal.surface, 0x88)
                        })
                        .when(on, |this| this.border_2())
                        .child(match thumb {
                            Some(image) => div()
                                .w(px(30.))
                                .h(px(30.))
                                .rounded(px(5.))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(
                                    img(ImageSource::Render(image))
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                )
                                .into_any_element(),
                            None => div()
                                .w(px(30.))
                                .h(px(30.))
                                .rounded(px(5.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(rgba_hex(pal.surface, 0xEE))
                                .border_1()
                                .border_color(rgba_hex(pal.border, 0x55))
                                .text_size(px(9.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if on { paint(pal.accent_ink) } else { ink_secondary(pal) })
                                .child(if ext_badge.is_empty() {
                                    "FILE".to_string()
                                } else {
                                    ext_badge
                                })
                                .into_any_element(),
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.))
                                        .line_height(px(14.))
                                        .text_color(ink(pal))
                                        .child(short_name),
                                )
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_size(px(9.))
                                        .line_height(px(11.))
                                        .text_color(ink_muted(pal))
                                        .child(format!("{}/{}", i + 1, n)),
                                ),
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx.send(AppEvt::PreviewSelectImage(i));
                            // 同上：切文件按钮不能触发窗口级 TextSelection。
                            cx.stop_propagation();
                        })
                }))
                .when(end < n, |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child("…"),
                    )
                }),
        )
        .child({
            let tx = tx.clone();
            div()
                .id("clipx-file-next")
                .w(px(FILE_STRIP_ARROW_W))
                .h(px(46.))
                .rounded(px(7.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x77 }))
                .bg(rgba_hex(pal.surface, if pal.dark { 0x66 } else { 0xCC }))
                .hover(|style| style.bg(paint(pal.hover)))
                .child(mark(IconName::ChevronRight, ink_secondary(pal), 14.))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let _ = tx.send(AppEvt::PreviewStepImage(1));
                    cx.stop_propagation();
                })
        })
        .into_any_element()
}

/// 主窗两侧可用宽度的较大者（逻辑像素）。放不下时用它收窄预览。
#[cfg(windows)]
fn preview_width_cap(main: isize) -> Option<f32> {
    if main == 0 {
        return None;
    }
    unsafe {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let mut rc = RECT::default();
        if GetWindowRect(HWND(main as *mut std::ffi::c_void), &mut rc).is_err() {
            return None;
        }
        let (work, (sx, _sy)) = crate::win_popup::monitor_work_and_dpi(rc.left, rc.top);
        let gap = PREVIEW_GAP_PX;
        let right = work.2 - (rc.right + gap);
        let left = (rc.left - gap) - work.0;
        let avail_px = right.max(left).max(0);
        Some(avail_px as f32 / sx as f32)
    }
}

#[cfg(target_os = "macos")]
fn preview_width_cap(main: isize) -> Option<f32> {
    if main == 0 {
        return None;
    }
    crate::mac_win::preview_width_cap(main)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn preview_width_cap(_main: isize) -> Option<f32> {
    None
}

fn place_preview_beside(main: isize, preview: isize, logical_w: f32, logical_h: f32) {
    if main == 0 || preview == 0 {
        return;
    }
    #[cfg(windows)]
    {
        unsafe {
            use windows::Win32::Foundation::{HWND, RECT};
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowRect, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE,
            };
            let main_hwnd = HWND(main as *mut std::ffi::c_void);
            let preview_hwnd = HWND(preview as *mut std::ffi::c_void);
            let mut rc = RECT::default();
            if GetWindowRect(main_hwnd, &mut rc).is_err() {
                return;
            }
            let (work, (sx, _sy)) = crate::win_popup::monitor_work_and_dpi(rc.left, rc.top);
            let pw = ((logical_w as f64 * sx).round() as i32).max(1);
            // 高度直接跟主弹窗物理像素对齐，避免逻辑高 × DPI 与 HWND 实际高度差一截。
            let ph = (rc.bottom - rc.top).max(1);
            let _ = logical_h;
            let gap = PREVIEW_GAP_PX;
            let mut x = rc.right + gap;
            let mut y = rc.top;
            // 右侧放不下就翻到左侧。
            if x + pw > work.2 {
                x = rc.left - gap - pw;
            }
            if x < work.0 {
                x = work.0;
            }
            if y + ph > work.3 {
                y = (work.3 - ph).max(work.1);
            }
            if y < work.1 {
                y = work.1;
            }
            let _ = SetWindowPos(
                preview_hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                pw,
                ph,
                SWP_NOACTIVATE,
            );
            crate::mouse_hook::PREVIEW_HWND
                .store(preview, std::sync::atomic::Ordering::SeqCst);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // 高度跟主窗 frame 对齐，逻辑高仅用于 Windows 的 DPI 换算。
        let _ = logical_h;
        crate::mac_win::place_beside(main, preview, logical_w);
        // 拖动主窗时靠它找到预览窗一起挪（与 Windows 分支同一份登记）。
        crate::mouse_hook::PREVIEW_HWND.store(preview, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (main, preview, logical_w, logical_h);
    }
}

/// 空格预览：按内容估算理想窗口逻辑尺寸（宽、高）。
/// 图片按长宽比（最长边约 720 逻辑像素）；文本按行数/最长行；富文档按类型给舒适尺寸。
fn space_ideal_size(
    path: &str,
    text: &str,
    mono: bool,
    iw: u32,
    ih: u32,
    doc: Option<&clipx_doc::RichDoc>,
    loading: bool,
) -> (f32, f32) {
    const HEADER_H: f32 = 34.0;
    // 卡片外边距 8*2 + 内容内边距 8*2 左右与上下合计。
    const CHROME_W: f32 = 48.0;
    const CHROME_H: f32 = 62.0;
    if loading {
        let ext = std::path::Path::new(path)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let is_img = matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "ico" | "svg"
        );
        return if is_img { (440.0, 320.0) } else { (460.0, 210.0) };
    }
    if iw > 0 && ih > 0 {
        let scale = (720.0 / iw.max(ih) as f32).min(1.0);
        let mut cw = iw as f32 * scale;
        let mut ch = ih as f32 * scale;
        if cw < 280.0 && cw > 0.0 {
            let f = 280.0 / cw;
            cw = 280.0;
            ch *= f;
        }
        if ch < 130.0 && ch > 0.0 {
            let f = 130.0 / ch;
            ch = 130.0;
            cw *= f;
        }
        if cw > 760.0 {
            ch *= 760.0 / cw;
            cw = 760.0;
        }
        if ch > 620.0 {
            cw *= 620.0 / ch;
            ch = 620.0;
        }
        return (cw + CHROME_W, HEADER_H + ch + 28.0);
    }
    match doc {
        Some(clipx_doc::RichDoc::Pdf(_)) => (620.0, 640.0),
        Some(clipx_doc::RichDoc::Pptx(_)) => (760.0, 500.0),
        Some(clipx_doc::RichDoc::Xlsx(_)) => (800.0, 540.0),
        Some(clipx_doc::RichDoc::Docx(_)) => {
            let (cw, ch) = space_text_content_size(text, false, 560.0, 300.0, 640.0);
            (cw + CHROME_W, HEADER_H + ch + 28.0)
        }
        Some(clipx_doc::RichDoc::Markdown(_)) => {
            let (cw, ch) = space_text_content_size(text, false, 560.0, 260.0, 620.0);
            (cw + CHROME_W, HEADER_H + ch + 28.0)
        }
        None => {
            let (cw, ch) = space_text_content_size(text, mono, 340.0, 96.0, 560.0);
            (cw + CHROME_W, HEADER_H + ch + 28.0)
        }
    }
}

/// 文本内容区估算：最长行决定宽度，换行后的总行数决定高度。
fn space_text_content_size(
    text: &str,
    mono: bool,
    min_w: f32,
    min_h: f32,
    max_h: f32,
) -> (f32, f32) {
    let char_w = if mono { 7.9 } else { 7.4 };
    let line_h = if mono { 20.0 } else { 21.0 };
    let mut longest = 0usize;
    let mut count = 0usize;
    for line in text.lines().take(600) {
        longest = longest.max(line.chars().count());
        count += 1;
    }
    let raw_w = longest as f32 * char_w + 56.0;
    let cw = raw_w.clamp(min_w, 720.0);
    let per_line = (((cw - 56.0) / char_w).floor() as usize).max(16);
    let mut wrapped = 0usize;
    for line in text.lines().take(600) {
        let n = line.chars().count();
        wrapped += if n == 0 { 1 } else { (n + per_line - 1) / per_line };
    }
    wrapped = wrapped.max(count).max(1);
    let ch = (wrapped.min(90) as f32 * line_h + 30.0).clamp(min_h, max_h);
    (cw, ch)
}

/// 空格预览浮窗落位：围绕资源管理器窗口居中，尺寸由内容决定并收进工作区/目标窗口内。
#[cfg(windows)]
fn space_layout_for_content(
    frame: isize,
    want_lw: f32,
    want_lh: f32,
    gpui_scale: f32,
) -> (i32, i32, i32, i32, f32, f32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut rc = RECT::default();
    let ok = frame != 0
        && unsafe {
            GetWindowRect(HWND(frame as *mut std::ffi::c_void), &mut rc).is_ok()
                && rc.right > rc.left
                && rc.bottom > rc.top
        };
    if !ok {
        let (work, _) = crate::win_popup::monitor_work_and_dpi(0, 0);
        rc = RECT {
            left: work.0,
            top: work.1,
            right: work.2,
            bottom: work.3,
        };
    }
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    let (work, (msx, msy)) = crate::win_popup::monitor_work_and_dpi(cx, cy);
    // 唯一的口径是 GPUI 自己渲染用的 scale：窗口物理尺寸必须等于「逻辑 × scale」，
    // 否则 GPUI 会按另一套尺寸排版。跨屏 / 混合 DPI 时 monitor 的 effective dpi
    // 与窗口的 scale 可能短暂不同步（实测窗口被系统改成 763x470 而逻辑仍是 763），
    // 表现就是「标题折三行、字号巨大」甚至整片空白。monitor dpi 只做兜底。
    let sx = if gpui_scale > 0.1 {
        gpui_scale as f64
    } else {
        msx.max(0.5)
    };
    let sy = if gpui_scale > 0.1 {
        gpui_scale as f64
    } else {
        msy.max(0.5)
    };
    let frame_lw = (rc.right - rc.left) as f32 / sx as f32;
    let frame_lh = (rc.bottom - rc.top) as f32 / sy as f32;
    let avail_lw = (work.2 - work.0) as f32 / sx as f32;
    let avail_lh = (work.3 - work.1) as f32 / sy as f32;
    let cap_lw = (frame_lw - 28.0).min(avail_lw - 28.0).max(280.0);
    let cap_lh = (frame_lh - 28.0).min(avail_lh - 28.0).max(170.0);
    let lw = want_lw.clamp(280.0, cap_lw);
    let lh = want_lh.clamp(170.0, cap_lh);
    let pw = (lw as f64 * sx).round().max(300.0) as i32;
    let ph = (lh as f64 * sy).round().max(180.0) as i32;
    let mut x = cx - pw / 2;
    let mut y = cy - ph / 2;
    x = x.clamp(work.0, (work.2 - pw).max(work.0));
    y = y.clamp(work.1, (work.3 - ph).max(work.1));
    (x, y, pw, ph, lw, lh)
}

#[cfg(not(windows))]
fn space_layout_for_content(
    _frame: isize,
    want_lw: f32,
    want_lh: f32,
    gpui_scale: f32,
) -> (i32, i32, i32, i32, f32, f32) {
    let sc = if gpui_scale > 0.1 { gpui_scale } else { 1.0 };
    let lw = want_lw.clamp(280.0, 760.0);
    let lh = want_lh.clamp(170.0, 640.0);
    (
        100,
        100,
        (lw * sc).round() as i32,
        (lh * sc).round() as i32,
        lw,
        lh,
    )
}

fn place_space_hwnd(raw: isize, x: i32, y: i32, w: i32, h: i32) {
    // 空格浮窗在「资源管理器位于副屏」时同样需要先把 DPI 校正到目标屏，
    // 否则 GPUI 用主屏 scale 排版、按副屏物理像素落位，内容被放大裁掉。
    sync_hwnd_dpi_to_rect(raw, (x, y, w, h));
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE};
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            Some(HWND_TOPMOST),
            x,
            y,
            w.max(1),
            h.max(1),
            SWP_NOACTIVATE,
        );
    }
    #[cfg(not(windows))]
    let _ = (raw, x, y, w, h);
}

fn space_kind_label(
    path: &str,
    doc: Option<&clipx_doc::RichDoc>,
    has_image: bool,
) -> String {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if has_image {
        return t("图片").to_string();
    }
    match doc {
        Some(clipx_doc::RichDoc::Docx(_)) => t("Word 文档").to_string(),
        Some(clipx_doc::RichDoc::Markdown(_)) => "Markdown".into(),
        Some(clipx_doc::RichDoc::Pdf(_)) => t("PDF 文档").to_string(),
        Some(clipx_doc::RichDoc::Pptx(_)) => "PowerPoint".into(),
        Some(clipx_doc::RichDoc::Xlsx(_)) => t("Excel 表格").to_string(),
        None => match ext.as_str() {
            "txt" | "log" | "json" | "xml" | "toml" | "yaml" | "yml" | "ini" | "rs" | "py"
            | "js" | "ts" | "tsx" | "jsx" | "css" | "html" | "md" | "csv" | "tsv" => t("文本").to_string(),
            _ => t("文件").to_string(),
        },
    }
}

fn menu_icon(action: &str) -> IconName {
    match action {
        "paste" | "batchall" => IconName::ClipboardPaste,
        "copy" | "copypath" => IconName::Copy,
        "copyuser" => IconName::User,
        "ocr" => IconName::FileText,
        "ocrcopy" => IconName::ClipboardCopy,
        "file" | "json" => IconName::FolderOpen,
        "edit" => IconName::SquarePen,
        "pin" => IconName::Pin,
        "saveimg" => IconName::Download,
        "openfile" => IconName::ExternalLink,
        "revealfile" => IconName::FolderSearch,
        "source" => IconName::ListFilter,
        "phrase" => IconName::Zap,
        "delete" => IconName::Trash,
        _ => IconName::Clipboard,
    }
}

/// 逻辑层标签带 emoji，GPUI 软件渲染下又糊又歪；这里剥掉前缀只留文案。
fn menu_caption(action: &str, label: &str) -> String {
    let stripped = strip_leading_symbols(label);
    match action {
        "paste" => t("粘贴").to_string(),
        "copy" => t("复制到剪贴板").to_string(),
        "copyuser" => t("复制账号").to_string(),
        "ocr" => t("粘贴文字（OCR）").to_string(),
        "ocrcopy" => t("复制文字（OCR）").to_string(),
        "file" => t("作为文件粘贴").to_string(),
        "json" => t("粘贴为 JSON 文件").to_string(),
        "edit" => t("编辑文本").to_string(),
        "pin" => {
            if stripped.contains("取消") {
                t("取消置顶").to_string()
            } else {
                t("置顶").to_string()
            }
        }
        "saveimg" => t("图片另存为").to_string(),
        "copypath" => t("复制路径").to_string(),
        "openfile" => t("打开文件").to_string(),
        "revealfile" => t("在文件管理器中定位").to_string(),
        "phrase" => {
            if stripped.contains("修改") {
                t("修改快捷短语").to_string()
            } else {
                t("设为快捷短语").to_string()
            }
        }
        "delete" => t("删除").to_string(),
        "batchall" => t("批量粘贴").to_string(),
        "source" => { if let Some(rest) = stripped.strip_prefix("只看来自 ") { format!("{} {}", t("只看来自"), rest) } else { stripped } }
        _ => stripped,
    }
}

fn strip_leading_symbols(label: &str) -> String {
    let mut start = 0;
    for (idx, ch) in label.char_indices() {
        let code = ch as u32;
        let emoji = (0x1F300..=0x1FAFF).contains(&code)
            || (0x2600..=0x27BF).contains(&code)
            || matches!(code, 0xFE0F | 0x200D | 0x20E3);
        let keep = ch.is_ascii_alphanumeric()
            || ('一'..='鿿').contains(&ch)
            || matches!(ch, '（' | '）' | '(' | ')');
        if keep && !emoji {
            start = idx;
            break;
        }
        start = idx + ch.len_utf8();
    }
    label[start..].trim().to_string()
}

fn row_icon(
    kind: i32,
    thumb: Option<Arc<RenderImage>>,
    selected: bool,
    pal: Pal,
    preview: &str,
) -> AnyElement {
    // 对齐设计稿左侧 38px 圆角 glyph / 缩略图槽。
    let slot = div()
        .w(px(38.))
        .h(px(38.))
        .rounded(px(10.))
        .overflow_hidden()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba_hex(
            if selected { pal.mode } else { pal.surface },
            if selected {
                0x33
            } else if pal.dark {
                0x99
            } else {
                0xCC
            },
        ));
    if kind == 0 {
        if let Some((rgb, _)) = logic::parse_clipboard_color(preview) {
            return slot
                .child(
                    div()
                        .w(px(22.))
                        .h(px(22.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgba_hex(0xFFFFFF, if pal.dark { 0x33 } else { 0x66 }))
                        .bg(paint(rgb)),
                )
                .into_any_element();
        }
    }
    // 剪贴板位图，或 Files 里带缩略图的图片文件，一律出缩略图（别再只认 kind==Image）。
    if let Some(image) = thumb {
        return slot
            .child(
                img(ImageSource::Render(image))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    let color = if selected {
        paint(pal.accent_ink)
    } else {
        ink_secondary(pal)
    };
    // 无缩略图时：纯图片条目仍用图片框，其它按 kind。
    let icon = if kind == 1 {
        IconName::Image
    } else {
        icon_for(kind)
    };
    slot.child(mark(icon, color, 16.)).into_any_element()
}

fn icon_for(kind: i32) -> IconName {
    match kind {
        1 => IconName::Image,
        2 => IconName::Folder,
        3 => IconName::FileText,
        4 => IconName::Zap,
        _ => IconName::Type,
    }
}

fn mark(name: IconName, color: Hsla, size_px: f32) -> Icon {
    Icon::new(name).size(px(size_px)).text_color(color)
}

/// 顶部高光条：**不要画**。
/// 玻璃材质下这是一条 1px 白线，正好压在卡片上沿，看起来就是「窗口顶上有一根白线」；
/// 普通材质下它还会和卡片边框叠成双白边。层次感交给卡片自身的着色与边框。
fn card_sheen(_pal: Pal) -> impl IntoElement {
    div()
}

const HELP_LINES: &[&str] = &[
    "Ctrl+1…9 快贴前 9 条（主键默认 Ctrl，可在设置改）",
    "↑↓ 选择 · ←→ / PgUp/Dn 翻页 · Home/End 首尾",
    "Enter 粘贴（多选连贴；队列模式贴队首） · Ctrl+Enter 换行连贴/队列全贴",
    "Shift+Enter 粘贴图片 OCR 文字",
    "Tab 循环 全部 → 文本 → 图片 → 文件 · 主键+Tab 仅看短语",
    "a-z 拼音搜索 · Space/中键 预览",
    "Shift+↑↓ / Shift+单击 连选 · Ctrl+单击 加减",
    "Del×2 删除 · Alt/按住呼出键+单击 入队",
    "Esc 关菜单/预览/搜索/面板",
];

#[allow(dead_code)]
fn batch_pill(label: String, pal: Pal, entity: Entity<Popup>) -> impl IntoElement {
    div()
        .id("clipx-batch")
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(paint(0xFFFFFF))
        .bg(paint(pal.mode))
        .hover(|style| style.bg(paint(pal.mode_hover)))
        .child(label)
        .on_mouse_down(MouseButton::Left, {
            let entity = entity.clone();
            move |_, _, cx| {
                entity.update(cx, |this, _| this.send(AppEvt::BatchCycle));
                cx.stop_propagation();
            }
        })
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            entity.update(cx, |this, _| this.send(AppEvt::BatchMenu));
            cx.stop_propagation();
        })
}

fn pref_group(
    label: &'static str,
    options: &[(&'static str, &'static str)],
    current: &str,
    key: &'static str,
    pal: Pal,
    entity: Entity<Popup>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(11.))
                .text_color(ink_muted(pal))
                .child(t(label)),
        )
        .child(
            div()
                .flex()
                .gap(px(4.))
                .children(options.iter().enumerate().map(|(i, (value, text))| {
                    let on = current.eq_ignore_ascii_case(value);
                    let value = (*value).to_string();
                    let entity = entity.clone();
                    div()
                        .id((key, i))
                        .flex_1()
                        .px(px(6.))
                        .py(px(5.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(if on {
                            paint(0xFFFFFF)
                        } else {
                            ink_secondary(pal)
                        })
                        .bg(if on {
                            paint(pal.mode)
                        } else {
                            rgba_hex(pal.surface, 0xCC)
                        })
                        .hover(|style| {
                            if on {
                                style.bg(paint(pal.mode_hover))
                            } else {
                                style.bg(paint(pal.hover))
                            }
                        })
                        .child(t(*text))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            entity.update(cx, |this, _| {
                                this.send(AppEvt::AppearancePref {
                                    key: key.into(),
                                    value: value.clone(),
                                });
                            });
                            cx.stop_propagation();
                        })
                })),
        )
}

fn tile_view(
    row: &PopupRow,
    pos: usize,
    thumb: Option<Arc<RenderImage>>,
    selected: bool,
    first: i32,
    row_h: f32,
    pal: Pal,
    entity: Entity<Popup>,
) -> impl IntoElement {
    let rel = row.idx - first + 1;
    let badge = if (1..=9).contains(&rel) {
        rel.to_string()
    } else {
        String::new()
    };
    let pending = row.pending_delete;
    div()
        .id(("clipx-tile", pos))
        .h(px(row_h))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, {
            let entity = entity.clone();
            move |event, _, cx| {
                let index = pos as i32;
                // Shift/Ctrl：GPUI 事件（激活时准） + 键盘钩子记账位（不抢焦点时准）。
                // **Alt 只信键盘钩子记账位**：GPUI 的 `event.modifiers.alt` 来自宿主
                // 线程的 `GetKeyState`，不激活的弹窗收不到键盘消息，Alt+` 呼出时按着的
                // Alt 会一直粘在鼠标事件里 —— 之后每次点击都被当成 Alt+点击，双击粘贴
                // 变成入队、还把 batch_mode 自动切成 FIFO（现场 2026-12-11）。
                //
                // 入队手势同主列表：判定只走 `keyboard_hook::row_click_enqueues`
                // → `modifier::held_in`（docs/INTERACTIONS.md §4 的唯一仲裁）。
                let enqueue_gesture = crate::keyboard_hook::row_click_enqueues();
                if enqueue_gesture {
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "mode_debug.log",
                        &format!(
                            "row-gesture tile i={pos} ev_alt={} click={} {}",
                            event.modifiers.alt,
                            event.click_count,
                            crate::keyboard_hook::modifier_debug()
                        ),
                    );
                    entity.update(cx, |this, _| {
                        this.send(AppEvt::RowQueueGesture {
                            idx: pos as i32,
                            held: enqueue_gesture,
                        });
                    });
                    cx.stop_propagation();
                    return;
                }
                let shift = event.modifiers.shift || crate::keyboard_hook::click_shift();
                let ctrl = event.modifiers.control || crate::keyboard_hook::click_ctrl();
                #[cfg(windows)]
                crate::win_popup::append_debug_log(
                    "hotkey_debug.log",
                    &format!(
                        "row-ev evmods(sh={},ct={}) hook(sh={},ct={}) -> sh={shift} ct={ctrl} click={}",
                        event.modifiers.shift,
                        event.modifiers.control,
                        crate::keyboard_hook::click_shift(),
                        crate::keyboard_hook::click_ctrl(),
                        event.click_count
                    ),
                );
                entity.update(cx, |this, _| {
                    // 鼠标点选：后续 Selection/Frame 不做 reveal 对齐，避免半行点击跳变。
                    this.note_pointer_pick(index);
                    this.send(AppEvt::PreviewTextFocus(false));
                    // 单击/双击统一交给逻辑层按配置的「双击间隔阈值」判定，避免系统
                    // GetDoubleClickTime 固定阈值盖过用户设置。
                    this.send(AppEvt::RowClickMod { idx: index, shift, ctrl });
                });
                cx.stop_propagation();
            }
        })
        .on_mouse_down(MouseButton::Right, {
            let entity = entity.clone();
            move |event, _, cx| {
                entity.update(cx, |this, _| {
                    this.menu_pos = event.position;
                    this.note_pointer_pick(pos as i32);
                    this.send(AppEvt::MenuRequest(pos as i32));
                });
            }
        })
        .child(
            div()
                .size_full()
                .rounded(px(if pal.glass { 16.0 } else { 12.0 }))
                .relative()
                .overflow_hidden()
                .px(px(10.))
                .py(px(8.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .border_1()
                .border_color(rgba_hex(
                    if selected { pal.accent_ink } else { pal.border },
                    if selected {
                        0x88
                    } else if pal.dark {
                        0x55
                    } else {
                        0x70
                    },
                ))
                .when(selected && !pending, |this| this.bg(rgba_hex(pal.selected, 0xEE)))
                .when(pending, |this| {
                    this.bg(if pal.dark {
                        rgba_hex(0x6E3030, 0xCC)
                    } else {
                        rgba_hex(pal.danger, 0x38)
                    })
                })
                .when(!selected && !pending, |this| {
                    this.bg(rgba_hex(pal.surface, if pal.dark { 0x88 } else { 0xB8 }))
                        .hover(|style| style.bg(rgba_hex(pal.hover, 0xAA)))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                                                .child(
                            div()
                                .relative()
                                .flex_shrink_0()
                                .child(row_icon(row.kind, thumb, selected, pal, &row.preview))
                                // 队列序号角标：统一由 queue_badge 画（小一号、细一档，
                                // 外圈缺口随选中态换色）。
                                .when(row.queue_pos > 0, |this| {
                                    this.child(queue_badge(row.queue_pos, pal))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.))
                                .text_color(paint(pal.text))
                                .child(localize_preview(row.kind, &row.preview)),
                        )
                        .child(hotkey_badge(&badge, selected, pal)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_hidden()
                        .text_size(px(11.))
                        .text_color(paint(pal.secondary))
                        .child(localize_sub(&row.sub)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(ink_secondary(pal))
                                .child(localize_time_ago(&row.time_ago)),
                        )
                        .when(row.sub.contains("已置顶"), |this| {
                            this.child(mark(IconName::Pin, paint(pal.accent_ink), 11.))
                        }),
                ),
        )
}

/// 列表行副标题本地化：逻辑层用中文规范标记（已置顶 / 正文命中 / N 个文件），展示前按当前语言翻译。
fn localize_sub(sub: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw in sub.split(" · ") {
        let part = raw.trim();
        if part.is_empty() { continue; }
        let loc = if part == "已置顶" {
            t("已置顶").to_string()
        } else if part == "正文命中" {
            t("正文命中").to_string()
        } else if part == "短语" {
            t("短语").to_string()
        } else if let Some(n) = part.strip_suffix(" 个文件").and_then(|s| s.parse::<usize>().ok()) {
            f1("{} 个文件", n)
        } else {
            part.to_string()
        };
        out.push(loc);
    }
    out.join(" · ")
}

/// 相对时间本地化：clipx-core 返回的中文（刚刚 / N分钟前 / N小时前）在展示层翻译。
fn localize_time_ago(s: &str) -> String {
    if s.is_empty() { return String::new(); }
    if s == "刚刚" { return t("刚刚").to_string(); }
    if let Some(n) = s.strip_suffix("分钟前") { return f1("{} 分钟前", n); }
    if let Some(n) = s.strip_suffix("小时前") { return f1("{} 小时前", n); }
    s.to_string()
}

/// 图片条目 preview 由核心层写成「图片 W×H」或「图片」，展示前按当前语言替换前缀。
fn localize_preview(kind: i32, preview: &str) -> String {
    if kind == 1 {
        if preview == "图片" {
            return t("图片").to_string();
        }
        if let Some(dims) = preview.strip_prefix("图片 ") {
            return tf("图片 {dims}").replace("{dims}", dims);
        }
    }
    preview.to_string()
}

/// 顶栏筛选按钮文案：logic 层 filter_label 用中文规范值（全部 / 短语 / 来源 · xx …），展示层翻译。
fn localize_filter_label(s: &str) -> String {
    if s.is_empty() { return String::new(); }
    if let Some(rest) = s.strip_prefix("来源 · ") {
        return format!("{} · {}", t("来源"), rest);
    }
    tf(s)
}

/// 预览标题的「大小 xx」片段本地化。
fn localize_size(size_text: &str) -> String {
    tf("大小 {size_text}").replace("{size_text}", size_text)
}

fn footer_page_label(
    selected: i32,
    first_visible: i32,
    total: i32,
    row_h: f32,
    win_h: f32,
) -> String {
    if total <= 0 {
        return String::new();
    }
    let vis = ((win_h - 44.0 - 40.0) / row_h.max(1.0)).floor().max(1.0) as i32;
    let page_items = vis.max(1);
    let page = (first_visible.max(0) / page_items) + 1;
    let pages = ((total + page_items - 1) / page_items).max(1);
    let sel = (selected + 1).clamp(1, total);
    tf("第 {page}/{pages} 页 · {sel}/{total}").replace("{page}", &page.to_string()).replace("{pages}", &pages.to_string()).replace("{sel}", &sel.to_string()).replace("{total}", &total.to_string())
}

/// 底栏密码库快捷钮。锁定空心「解锁」、已解锁实心「已解锁」；忙时换 busy 文案。
fn vault_chip(
    label: &str,
    unlocked: bool,
    busy: bool,
    busy_label: &str,
    pal: Pal,
    entity: Entity<Popup>,
) -> impl IntoElement {
    let text = if busy {
        if busy_label.is_empty() {
            t("处理中…").to_string()
        } else {
            format!("{busy_label}…")
        }
    } else if label.is_empty() {
        if unlocked {
            t("已解锁").to_string()
        } else {
            t("解锁").to_string()
        }
    } else {
        label.to_string()
    };
    let filled = unlocked && !busy;
    div()
        .id("clipx-vault")
        .h(px(28.))
        .px(px(10.))
        // 与同高的搜索/操作按钮一致用 8；14 是胶囊值（=高度一半），
        // 放在一排 5~8 圆角的控件里会显得过圆、违和（2026-12-15 标注）。
        .rounded(px(8.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(5.))
        .cursor_pointer()
        .border_1()
        .border_color(if filled {
            paint(pal.mode)
        } else {
            rgba_hex(pal.border, if pal.dark { 0x66 } else { 0x99 })
        })
        .bg(if filled {
            paint(pal.mode)
        } else {
            rgba_hex(pal.surface, if pal.dark { 0x88 } else { 0xD0 })
        })
        .hover(|style| {
            if filled {
                style.bg(paint(pal.mode_hover))
            } else {
                style.bg(rgba_hex(pal.hover, 0xAA))
            }
        })
        .child(
            div()
                .w(px(6.))
                .h(px(6.))
                .rounded(px(3.))
                .bg(if filled {
                    paint(0xFFFFFF)
                } else if unlocked {
                    paint(pal.accent_ink)
                } else {
                    rgba_hex(pal.muted, 0xCC)
                }),
        )
        .child(
            div()
                .text_size(px(11.))
                .font_weight(if filled {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if filled {
                    paint(0xFFFFFF)
                } else {
                    ink_secondary(pal)
                })
                .child(text),
        )
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            entity.update(cx, |this, _| this.send(AppEvt::VaultPopupBtn));
            cx.stop_propagation();
        })
}

fn kbd_chip(label: &'static str, pal: Pal) -> impl IntoElement {
    div()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(5.))
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.))
        .text_color(ink_secondary(pal))
        .bg(rgba_hex(if pal.dark { 0xFFFFFF } else { 0xFFFFFF }, if pal.dark { 0x12 } else { 0xD1 }))
        .border_1()
        .border_color(rgba_hex(pal.border, if pal.dark { 0x40 } else { 0x88 }))
        .child(label)
}

fn mode_idx(mode: &str) -> u8 {
    match mode {
        "Fifo" | "FIFO" | "fifo" => 1,
        "Lifo" | "LIFO" | "lifo" => 2,
        _ => 0,
    }
}

/// 模式主色落在浅/深底上的「文字 / 前景」色：浅色压暗一档保证小字对比，
/// 深色与白混亮（与 Pal::new 的 accent_ink 同一路数）。
fn mode_ink(main: u32, dark: bool) -> u32 {
    if dark {
        mix_hex(0xFFFFFF, main, 62, 38)
    } else {
        darken_hex(main, 80)
    }
}

/// 行左上角「队列序号」角标：主色实心圆角块（15×15、圆角 5）+ 白字，不带外圈描边/
/// 白色缺口环（用户要干净的直接贴标）。两位数拉宽成 21×15 的圆角小胶囊。
fn queue_badge(qn: i32, pal: Pal) -> impl IntoElement {
    let two = qn >= 10;
    let iw = if two { 21.0 } else { 15.0 };
    div()
        .absolute()
        .left(px(-3.))
        .top(px(-3.))
        .w(px(iw))
        .h(px(15.))
        .rounded(px(5.))
        .bg(paint(pal.mode))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(if two { 8.0 } else { 9.0 }))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(paint(0xFFFFFF))
        .line_height(px(15.))
        .child(qn.to_string())
}

/// 一体 segmented switch：滑块在三段之间 ease 滑动。
fn mode_switch(
    current: &str,
    pal: Pal,
    entity: Entity<Popup>,
    from: u8,
    to: u8,
    gen: u64,
    pinned: bool,
) -> impl IntoElement {
    // 顶栏空间紧：段宽/高度压紧，避免挡住「全部」与右侧图标组。
    const SEG: f32 = 36.0;
    // 轨道外框固定 24 高并带 1px 边框（border 算在宽高内）：
    // 内区实际只有 w-2 × 22，滑块 20 高 + 上下各 1px、三段 114 宽 + 左右各 1px
    // 刚好铺满；外宽多算这 2px 边框，否则滑块会被挤偏/裁掉半像素。
    const PAD: f32 = 1.0;
    let idx = mode_idx(current);
    // 统一取色（对齐 Pal::new 的模式主色）：分段、队列胶囊、行角标三处同色。
    let main = match to.max(idx) {
        1 => 0x2563EB,
        2 => 0xCA8A04,
        _ => pal.mode,
    };
    let ink = mode_ink(main, pal.dark);
    let soft_a: u8 = if pal.dark { 0x30 } else { 0x1F };
    let line_a: u8 = if pal.dark { 0x66 } else { 0x47 };
    let labels: &[(&str, &str)] = &[(t("普通"), "Off"), ("FIFO", "Fifo"), ("LIFO", "Lifo")];
    div()
        .id("clipx-mode-switch")
        .relative()
        .h(px(24.))
        .w(px(PAD * 2.0 + SEG * 3.0 + 2.0))
        // 与同高的筛选按钮（h24 / r7）对齐，不用 12 的全胶囊。
        .rounded(px(7.))
        .flex_shrink_0()
        .bg(rgba_hex(pal.surface, if pal.dark { 0x88 } else { 0xD0 }))
        .border_1()
        .border_color(rgba_hex(pal.border, if pal.dark { 0x44 } else { 0x77 }))
        .overflow_hidden()
        .child(
            div()
                .id(("clipx-mode-thumb", gen))
                .absolute()
                .top(px(PAD))
                .h(px(20.))
                .w(px(SEG))
                // 内半径 = 外圆角 7 - 边框 1 - 内缩 PAD 1 = 5。
                .rounded(px(5.))
                // 柔光选中：不再整块灌饱和主色，改成主色淡底 + 同色细描边
                // （对齐 VISUAL_SPEC 的 accent-soft 软底 + accent-line 描边语言）。
                .bg(rgba_hex(main, soft_a))
                .border_1()
                .border_color(rgba_hex(main, line_a))
                .with_animation(
                    ("clipx-mode-slide", gen),
                    Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                    move |this, t| {
                        let x = PAD + from as f32 * SEG + (to as f32 - from as f32) * SEG * t;
                        this.left(px(x))
                    },
                ),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                // 三段共 114 宽，内区 116 宽：居中后每段与滑块坐标严格重合。
                .justify_center()
                .children(labels.iter().enumerate().map(|(i, (label, value))| {
                    let on = i as u8 == idx;
                    let value = (*value).to_string();
                    let entity = entity.clone();
                    let pinned_here = pinned && on && i > 0;
                    div()
                        .id(("clipx-mode-seg", i as u64))
                        .relative()
                        .w(px(SEG))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(10.5))
                        .font_weight(if on {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if on {
                            paint(ink)
                        } else {
                            ink_secondary(pal)
                        })
                        .child(
                            // 字体墨迹重心比 line box 中心高 1px（中文/大写字母实测
                            // 都偏上），下移 1px 做视觉居中，和滑块/轨道同心。
                            div().relative().top(px(1.)).child(*label),
                        )
                        .when(pinned_here, |this| {
                            // 钉住标识：文字正下方一条 10×2 的主色短横（像刻意画的
                            // 下划线，而不是白底上误落的一粒像素）。
                            this.child(
                                div()
                                    .absolute()
                                    .bottom(px(2.5))
                                    .left(px(SEG / 2.0 - 5.))
                                    .w(px(10.))
                                    .h(px(2.))
                                    .rounded(px(1.))
                                    .bg(paint(ink)),
                            )
                        })
                        .on_mouse_down(MouseButton::Left, {
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, _| {
                                    let now = std::time::Instant::now();
                                    let dbl = matches!(
                                        this.mode_click,
                                        Some((last_i, t))
                                            if last_i == i as u8
                                                && now.duration_since(t)
                                                    < std::time::Duration::from_millis(400)
                                    );
                                    this.mode_click = Some((i as u8, now));
                                    if dbl && i > 0 {
                                        // 双击 FIFO/LIFO：钉住 / 取消钉住（普通段不参与）。
                                        this.mode_click = None;
                                        this.send(AppEvt::BatchPin(value.clone()));
                                    } else {
                                        this.send(AppEvt::BatchSet(value.clone()));
                                    }
                                });
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                            if i > 0 {
                                entity.update(cx, |this, _| this.send(AppEvt::BatchMenu));
                            }
                            cx.stop_propagation();
                        })
                })),
        )
}

fn chip(
    id: &'static str,
    label: String,
    on: bool,
    pal: Pal,
    click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(if on { paint(0xFFFFFF) } else { ink_secondary(pal) })
        .bg(if on { paint(pal.mode) } else { paint(pal.surface) })
        .hover(|style| style.bg(paint(pal.hover)))
        .child(label)
        .on_mouse_down(MouseButton::Left, click)
}

fn icon_button(
    id: &'static str,
    label: impl IntoElement,
    on: bool,
    pal: Pal,
    click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(24.))
        .h(px(24.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(14.))
        .text_color(if on { paint(pal.accent_ink) } else { ink_muted(pal) })
        .when(on, |this| this.bg(rgba_hex(pal.mode, 0x44)))
        .hover(|style| style.bg(paint(pal.hover)).text_color(ink(pal)))
        .child(label)
        .on_mouse_down(MouseButton::Left, click)
}

fn overlay_card<E: IntoElement>(
    pal: Pal,
    title: &'static str,
    save_label: &'static str,
    body: E,
    save: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    cancel: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba_hex(0x000000, 0x55))
        .child(
            div()
                .w(px(320.))
                .max_h(px(360.))
                .p(px(12.))
                .rounded(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .bg(paint(pal.surface))
                .border_1()
                .border_color(paint(pal.separator))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(ink(pal))
                        .child(title),
                )
                .child(body)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(chip("clipx-edit-cancel", t("取消").to_string(), false, pal, cancel))
                        .child(chip("clipx-edit-save", save_label.into(), true, pal, save)),
                ),
        )
}

fn clip_preview(text: &str) -> String {
    const CAP: usize = 12_000;
    if text.len() <= CAP {
        return text.to_string();
    }
    let mut end = CAP;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end])
}


fn preview_image_token(
    image: &Option<Arc<RenderImage>>,
    ocr: &[logic::OcrLineView],
    text: &str,
) -> u64 {
    let mut h: u64 = image.as_ref().map(|i| Arc::as_ptr(i) as u64).unwrap_or(0);
    h ^= (ocr.len() as u64).wrapping_mul(0x9E3779B97F4A7C15);
    h ^= text.len() as u64;
    h
}

fn contain_geom(box_w: f32, box_h: f32, img_w: f32, img_h: f32) -> (f32, f32, f32, f32) {
    let scale = (box_w / img_w.max(1.0)).min(box_h / img_h.max(1.0));
    let cw = (img_w * scale).max(1.0);
    let ch = (img_h * scale).max(1.0);
    let ox = (box_w - cw) * 0.5;
    let oy = (box_h - ch) * 0.5;
    (ox, oy, cw, ch)
}


fn preview_image_ocr_viewport(
    image: Arc<RenderImage>,
    box_w: f32,
    box_h: f32,
    img_w: f32,
    img_h: f32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    words: Arc<Vec<logic::OcrFlatWord>>,
    range: Option<(usize, usize)>,
    _sel_on: bool,
    qr_codes: Vec<clipx_ocr::qr::QrCode>,
    pal: Pal,
    entity: Entity<PreviewFloat>,
    tx: mpsc::Sender<AppEvt>,
) -> AnyElement {
    let zoom = zoom.clamp(1.0, 6.0);
    let view_w = box_w;
    let view_h = box_h;
    let disp_w = box_w * zoom;
    let disp_h = box_h * zoom;
    let (ox, oy, cw, ch) = contain_geom(disp_w, disp_h, img_w, img_h);

    // CLIPX_OCR_BOXES=1：把每个字盒描出来。用来分辨「字盒本身和字没对齐」
    // 还是「拖动区间跨行把别处的字圈进来了」——两种问题的修法完全不同。
    let mut overlays = div().absolute().inset_0();
    let debug_boxes = std::env::var("CLIPX_OCR_BOXES").ok().as_deref() == Some("1");
    if debug_boxes {
        // 程序认为的图片范围：红框 + 中心十字。
        // 红框贴着图片边 = 叠加坐标系对；红框和图片错开 = 几何算错。
        overlays = overlays
            .child(
                div()
                    .id("clipx-ocr-img-rect")
                    .absolute()
                    .left(px(ox))
                    .top(px(oy))
                    .w(px(cw))
                    .h(px(ch))
                    .border_1()
                    .border_color(rgba_hex(0xFF0000, 0xEE)),
            )
            .child(
                div()
                    .id("clipx-ocr-img-center")
                    .absolute()
                    .left(px(ox + cw * 0.5 - 6.0))
                    .top(px(oy + ch * 0.5 - 1.0))
                    .w(px(12.0))
                    .h(px(2.0))
                    .bg(rgba_hex(0xFF00FF, 0xFF)),
            );
    }
    if debug_boxes {
        for (i, w) in words.iter().enumerate() {
            overlays = overlays.child(
                div()
                    .id(("clipx-ocr-box", i as u64))
                    .absolute()
                    .left(px(ox + w.x * cw))
                    .top(px(oy + w.y * ch))
                    .w(px((w.w * cw).max(1.0)))
                    .h(px((w.h * ch).max(1.0)))
                    .border_1()
                    .border_color(rgba_hex(0x22C55E, 0x99)),
            );
        }
    }
    // 二维码定位框：随图片缩放/平移一起走（在图片平移层坐标系内）。
    for (i, q) in qr_codes.iter().enumerate() {
        overlays = overlays.child(
            div()
                .id(("clipx-qr-box", i as u64))
                .absolute()
                .left(px(ox + q.x * cw))
                .top(px(oy + q.y * ch))
                .w(px((q.w * cw).max(2.0)))
                .h(px((q.h * ch).max(2.0)))
                .rounded(px(4.))
                .border_2()
                .border_color(rgba_hex(0x22C55E, 0xEE)),
        );
    }
    // 选区高亮：按行合并成连续条，填字缝（编辑器划选观感）。
    if let Some((a, b)) = range {
        for (ri, run) in logic::ocr_selection_runs(&words, a, b).into_iter().enumerate() {
            let x = ox + run[0] * cw;
            let y = oy + run[1] * ch;
            let ww = ((run[2] - run[0]) * cw).max(2.0);
            let hh = ((run[3] - run[1]) * ch).max(4.0);
            overlays = overlays.child(
                div()
                    .id(("clipx-ocr-run", ri as u64))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(ww))
                    .h(px(hh))
                    .rounded(px(3.))
                    .bg(rgba_hex(0x3B82F6, 0x55))
                    .border_1()
                    .border_color(rgba_hex(0x60A5FA, 0x88)),
            );
        }
    }

    // 命中不再为每个字建 div（OCR 几百~上千字时拖选会卡死）。
    // 选区条只负责绘制；交互统一走视口上的一层透明 hit layer。

    // 浮条挂在视口层（不是平移层）：用 pan + 字盒换算到视口坐标，
    // 放大/平移后仍贴着选区；clamp 也用 view_*，避免被 disp 坐标夹飞。
    let toolbar = if let Some((a, b)) = range {
        let lo = a.min(b);
        let hi = a.max(b);
        if hi < words.len() {
            let mut min_y = f32::MAX;
            let mut max_y = 0.0f32;
            let mut min_x = f32::MAX;
            for w in &words[lo..=hi] {
                let top = pan_y + oy + w.y * ch;
                min_y = min_y.min(top);
                max_y = max_y.max(top + w.h * ch);
                min_x = min_x.min(pan_x + ox + w.x * cw);
            }
            // 上方放不下就翻到选区下方：选区贴着图片顶部时，浮层会被 clamp 到 4px，
            // 正好压住刚选中的那一行，看起来像「选中没了」。
            let above = min_y - 34.0;
            let bar_y = if above >= 4.0 {
                above
            } else {
                (max_y + 6.0).clamp(4.0, (view_h - 34.0).max(4.0))
            };
            let bar_x = min_x.clamp(4.0, (view_w - 120.0).max(4.0));
            let tx_c = tx.clone();
            let tx_s = tx.clone();
            Some(
                div()
                    .absolute()
                    .occlude()
                    .left(px(bar_x))
                    .top(px(bar_y))
                    .h(px(30.))
                    .px(px(6.))
                    .rounded(px(8.))
                    .bg(rgba_hex(if pal.dark { 0x1F2937 } else { 0x111827 }, 0xF2))
                    .border_1()
                    .border_color(rgba_hex(0xFFFFFF, 0x22))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("clipx-ocr-copy")
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(paint(0xF9FAFB))
                            .child(t("复制"))
                            .on_mouse_down(MouseButton::Left, {
                                let entity = entity.clone();
                                let words_c = words.clone();
                                move |_, _, cx| {
                                    // 空格/窗格预览下逻辑层 preview_open=false，选区复制改走 CopyPlain 直达剪贴板。
                                    let evt = entity.update(cx, |this, cx| {
                                        let text = this
                                            .ocr_range
                                            .map(|(a, b)| {
                                                logic::ocr_text_in_word_range(
                                                    &words_c,
                                                    a.min(b),
                                                    a.max(b),
                                                )
                                            })
                                            .unwrap_or_default();
                                        this.ocr_range = None;
                                        this.ocr_drag = None;
                                        cx.notify();
                                        if this.space_active {
                                            AppEvt::CopyPlain(text)
                                        } else {
                                            AppEvt::PreviewCopySelection
                                        }
                                    });
                                    let _ = tx_c.send(evt);
                                    cx.stop_propagation();
                                }
                            }),
                    )
                    .child(
                        div()
                            .id("clipx-ocr-search")
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(paint(0xF9FAFB))
                            .child(t("搜索"))
                            .on_mouse_down(MouseButton::Left, {
                                let entity = entity.clone();
                                let words_s = words.clone();
                                move |_, _, cx| {
                                    let evt = entity.update(cx, |this, _| {
                                        if this.space_active {
                                            let q = this
                                                .ocr_range
                                                .map(|(a, b)| {
                                                    logic::ocr_text_in_word_range(
                                                        &words_s,
                                                        a.min(b),
                                                        a.max(b),
                                                    )
                                                })
                                                .unwrap_or_default();
                                            let q = q.trim();
                                            (!q.is_empty()).then(|| {
                                                AppEvt::OpenUrl(format!(
                                                    "https://www.bing.com/search?q={}",
                                                    logic::urlencoding_minimal(q)
                                                ))
                                            })
                                        } else {
                                            Some(AppEvt::PreviewSearchSelection)
                                        }
                                    });
                                    if let Some(evt) = evt {
                                        let _ = tx_s.send(evt);
                                    }
                                    cx.stop_propagation();
                                }
                            }),
                    ),
            )
        } else {
            None
        }
    } else {
        None
    };

    // 二维码结果面板：图片视口底部紧凑叠加，展示内容 + 复制 / 打开链接；
    // 不改变浮窗尺寸，也不阻塞首帧图片显示（二维码随预览帧一起到达）。
    let qr_banner = if qr_codes.is_empty() {
        None
    } else {
        let fg = if pal.dark { paint(0xF9FAFB) } else { paint(0x0F172A) };
        let mut panel = div()
            .id("clipx-qr-panel")
            .absolute()
            .occlude()
            .left(px(8.))
            .right(px(8.))
            .bottom(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(rgba_hex(if pal.dark { 0x111827 } else { 0xF8FAFC }, 0xEB))
            .border_1()
            .border_color(rgba_hex(
                if pal.dark { 0xFFFFFF } else { 0x0F172A },
                0x22,
            ));
        for (i, q) in qr_codes.iter().take(4).enumerate() {
            let text = q.text.trim().to_string();
            let preview: String = if text.chars().count() > 56 {
                format!("{}…", text.chars().take(56).collect::<String>())
            } else {
                text.clone()
            };
            let text_copy = text.clone();
            let tx_copy = tx.clone();
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .px(px(5.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(rgba_hex(0x22C55E, 0x33))
                        .text_size(px(10.))
                        .text_color(rgba_hex(0x22C55E, 0xFF))
                        .child(t("二维码")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5))
                        .text_color(fg)
                        .child(preview),
                )
                .child(
                    div()
                        .id(("clipx-qr-copy", i as u64))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(fg)
                        .hover(|s| s.bg(rgba_hex(0xFFFFFF, 0x18)))
                        .child(t("复制"))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx_copy.send(AppEvt::CopyPlain(text_copy.clone()));
                            cx.stop_propagation();
                        }),
                );
            if let Some(url) = qr_url_target(&text) {
                let tx_open = tx.clone();
                row = row.child(
                    div()
                        .id(("clipx-qr-open", i as u64))
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(rgba_hex(0x60A5FA, 0xFF))
                        .hover(|s| s.bg(rgba_hex(0xFFFFFF, 0x18)))
                        .child(t("打开"))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx_open.send(AppEvt::OpenUrl(url.clone()));
                            cx.stop_propagation();
                        }),
                );
            }
            panel = panel.child(row);
        }
        if qr_codes.len() > 4 {
            panel = panel.child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgba_hex(0x94A3B8, 0xFF))
                    .child(f1("另有 {} 个二维码", qr_codes.len() - 4)),
            );
        }
        Some(panel)
    };

    let words_hit = words.clone();
    let ox_h = ox;
    let oy_h = oy;
    let cw_h = cw;
    let ch_h = ch;

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .p(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("clipx-preview-image-view")
                .relative()
                // 不许 flex 再压：overlay 的 contain 几何就是按 view_w×view_h 算的，
                // 一旦被压缩两者就对不上。
                .flex_shrink_0()
                .w(px(view_w))
                .h(px(view_h))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(rgba_hex(pal.surface, 0x66))
                .child(
                    canvas(
                        {
                            let entity = entity.clone();
                            move |bounds, _, cx| {
                                let b = (
                                    bounds.origin.x.as_f32(),
                                    bounds.origin.y.as_f32(),
                                    bounds.size.width.as_f32(),
                                    bounds.size.height.as_f32(),
                                );
                                entity.update(cx, |this, _| {
                                    if this.img_view_bounds != Some(b) {
                                        this.img_view_bounds = Some(b);
                                    }
                                });
                            }
                        },
                        |_bounds, (), _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(pan_x))
                        .top(px(pan_y))
                        .w(px(disp_w))
                        .h(px(disp_h))
                        .child(
                            div()
                                .id("clipx-preview-image")
                                .relative()
                                .size_full()
                                // 不用 object_fit：Contain 由 GPUI 自己算矩形，和我们的
                                // contain_geom 只要有一丁点差异，叠加层就会从上往下累积偏移。
                                // 这里按算出来的矩形硬画，图片和高亮共用同一套坐标。
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(ox))
                                        .top(px(oy))
                                        .w(px(cw))
                                        .h(px(ch))
                                        .child(img(ImageSource::Render(image)).size_full()),
                                )
                                .child(overlays),
                        ),
                )
                // 单层 hit：点选/拖选/平移都在这里算归一化坐标，不再铺字盒节点。
                .child(
                    div()
                        .id("clipx-ocr-hit")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .cursor_text()
                        .on_mouse_down(MouseButton::Left, {
                            let entity = entity.clone();
                            let words_dn = words_hit.clone();
                            move |event, _, cx| {
                                let mx = event.position.x.as_f32();
                                let my = event.position.y.as_f32();
                                entity.update(cx, |this, cx| {
                                    let zoomed = this.img_zoom > 1.01;
                                    let (vx, vy, vw, vh) = this
                                        .img_view_bounds
                                        .unwrap_or((0.0, 0.0, 0.0, 0.0));
                                    let nx = if cw_h > 1.0 {
                                        ((mx - vx - this.img_pan_x - ox_h) / cw_h).clamp(0.0, 1.0)
                                    } else {
                                        0.5
                                    };
                                    let ny = if ch_h > 1.0 {
                                        ((my - vy - this.img_pan_y - oy_h) / ch_h).clamp(0.0, 1.0)
                                    } else {
                                        0.5
                                    };
                                    if event.click_count >= 2 {
                                        if let Some(idx) =
                                            logic::ocr_nearest_word(&words_dn, nx, ny)
                                        {
                                            if let Some((a, b)) =
                                                logic::ocr_line_range(&words_dn, idx)
                                            {
                                                this.ocr_drag = None;
                                                this.ocr_range = Some((a, b));
                                                let _ = this.evt_tx.send(
                                                    AppEvt::PreviewSelectOcrWords {
                                                        from: a,
                                                        to: b,
                                                    },
                                                );
                                                cx.notify();
                                            }
                                        }
                                        return;
                                    }
                                    if let Some(idx) = logic::ocr_nearest_word(&words_dn, nx, ny) {
                                        // 诊断：拖选命中靠坐标换算，错位时先看这几个数。
                                        note_hit(
                                            "down",
                                            (mx, my, nx, ny, vx, vy, vw, vh),
                                            (ox_h, oy_h, cw_h, ch_h),
                                            &words_dn,
                                            Some(idx),
                                            None,
                                        );
                                        this.ocr_drag = Some(OcrDragKind::Select {
                                            anchor: idx,
                                            origin_mx: mx,
                                            origin_my: my,
                                            origin_nx: nx,
                                            origin_ny: ny,
                                        });
                                        this.ocr_range = Some((idx, idx));
                                        this.pan_last = None;
                                    } else if zoomed {
                                        this.ocr_drag = Some(OcrDragKind::Pan);
                                        this.pan_last = Some((mx, my));
                                    } else {
                                        this.ocr_range = None;
                                        this.ocr_drag = None;
                                        let _ = this
                                            .evt_tx
                                            .send(AppEvt::PreviewSelectOcrPoint(-1.0, -1.0));
                                    }
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down(MouseButton::Middle, {
                            let entity = entity.clone();
                            move |event, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.ocr_drag = Some(OcrDragKind::Pan);
                                    this.pan_last = Some((
                                        event.position.x.as_f32(),
                                        event.position.y.as_f32(),
                                    ));
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down(MouseButton::Right, {
                            let entity = entity.clone();
                            let words_bg = words.clone();
                            let tx_bg = tx.clone();
                            move |_, _, cx| {
                                let evt = entity.update(cx, |this, _| {
                                    if this.space_active {
                                        this.ocr_range
                                            .filter(|(a, b)| (a.max(b) - a.min(b)) < words_bg.len())
                                            .map(|(a, b)| {
                                                AppEvt::CopyPlain(logic::ocr_text_in_word_range(
                                                    &words_bg,
                                                    a.min(b),
                                                    a.max(b),
                                                ))
                                            })
                                    } else {
                                        Some(AppEvt::PreviewCopySelection)
                                    }
                                });
                                if let Some(evt) = evt {
                                    let _ = tx_bg.send(evt);
                                }
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_up(MouseButton::Left, {
                            let entity = entity.clone();
                            let words_up = words.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    if let Some(OcrDragKind::Select { .. }) = this.ocr_drag.take()
                                    {
                                        if let Some((a, b)) = this.ocr_range {
                                            let runs = logic::ocr_selection_runs(&words_up, a, b);
                                            note_hit(
                                                "up",
                                                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
                                                (0.0, 0.0, 0.0, 0.0),
                                                &words_up,
                                                Some(a),
                                                Some((b, runs)),
                                            );
                                            let _ = this.evt_tx.send(
                                                AppEvt::PreviewSelectOcrWords { from: a, to: b },
                                            );
                                        }
                                    }
                                    this.pan_last = None;
                                    this.ocr_drag = None;
                                    cx.notify();
                                });
                            }
                        })
                        .on_mouse_up(MouseButton::Middle, {
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.ocr_drag = None;
                                    this.pan_last = None;
                                    cx.notify();
                                });
                            }
                        })
                        .on_mouse_move({
                            let entity = entity.clone();
                            let words_mv = words_hit;
                            move |event: &MouseMoveEvent, _, cx| {
                                entity.update(cx, |this, cx| {
                                    if matches!(this.ocr_drag, Some(OcrDragKind::Pan)) {
                                        if let Some((lx, ly)) = this.pan_last {
                                            let x = event.position.x.as_f32();
                                            let y = event.position.y.as_f32();
                                            this.img_pan_x += x - lx;
                                            this.img_pan_y += y - ly;
                                            this.pan_last = Some((x, y));
                                            cx.notify();
                                        }
                                        return;
                                    }
                                    if let Some(OcrDragKind::Select {
                                        anchor,
                                        origin_mx,
                                        origin_my,
                                        origin_nx,
                                        origin_ny,
                                    }) = this.ocr_drag
                                    {
                                        if cw_h > 1.0 && ch_h > 1.0 {
                                            let mx = event.position.x.as_f32();
                                            let my = event.position.y.as_f32();
                                            let nx = (origin_nx + (mx - origin_mx) / cw_h)
                                                .clamp(0.0, 1.0);
                                            let ny = (origin_ny + (my - origin_my) / ch_h)
                                                .clamp(0.0, 1.0);
                                            if let Some(idx) =
                                                logic::ocr_nearest_word(&words_mv, nx, ny)
                                            {
                                                let next = Some((anchor, idx));
                                                if this.ocr_range != next {
                                                    this.ocr_range = next;
                                                    cx.notify();
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                        }),
                )
                .children(toolbar)
                .children(qr_banner),
        )
        .into_any_element()
}

/// 二维码文本若是网址则给出可打开目标（仅放行 http/https 与 www. 前缀）。
fn qr_url_target(text: &str) -> Option<String> {
    let t = text.trim();
    if t.starts_with("https://") || t.starts_with("http://") {
        Some(t.to_string())
    } else if t.starts_with("www.") {
        Some(format!("https://{t}"))
    } else {
        None
    }
}

fn preview_link_body(
    loading: bool,
    title: String,
    description: String,
    url: String,
    image: Option<Arc<RenderImage>>,
    favicon: Option<Arc<RenderImage>>,
    fallback_text: String,
    pal: Pal,
    tx: mpsc::Sender<AppEvt>,
) -> AnyElement {
    let display_url = if url.is_empty() {
        fallback_text.clone()
    } else {
        url.clone()
    };
    let heading = if !title.is_empty() {
        title
    } else if loading {
        t("正在获取网页概述…").to_string()
    } else {
        display_url.clone()
    };

    let mut card = div()
        .id("clipx-link-preview")
        .flex_1()
        .min_h(px(0.))
        .p(px(14.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.));

    card = card.child(
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child({
                let mut icon = div()
                    .w(px(28.))
                    .h(px(28.))
                    .rounded(px(7.))
                    .bg(rgba_hex(pal.mode, 0x33))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center();
                if let Some(fav) = favicon {
                    icon = icon.child(
                        img(ImageSource::Render(fav))
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    );
                } else {
                    icon = icon.child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(pal.accent_ink))
                            .child("🔗"),
                    );
                }
                icon
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink(pal))
                            .child(heading),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(paint(pal.accent_ink))
                            .child(display_url.clone()),
                    ),
            ),
    );

    if let Some(og) = image {
        card = card.child(
            div()
                .w_full()
                .rounded(px(10.))
                .overflow_hidden()
                .bg(rgba_hex(pal.surface, 0x66))
                .child(
                    img(ImageSource::Render(og))
                        .w_full()
                        .h(px(160.))
                        .object_fit(ObjectFit::Cover),
                ),
        );
    }

    if !description.is_empty() {
        card = card.child(
            div()
                .text_size(px(12.5))
                .text_color(ink_muted(pal))
                .child(description),
        );
    } else if loading {
        card = card.child(
            div()
                .text_size(px(12.))
                .text_color(ink_muted(pal))
                .child(t("拉取标题与概述中…")),
        );
    }

    let copy_url = display_url.clone();
    card = card.child(
        div()
            .flex()
            .gap(px(8.))
            .child(
                div()
                    .id("clipx-link-copy")
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(rgba_hex(pal.mode, 0x33))
                    .text_size(px(11.))
                    .text_color(paint(pal.accent_ink))
                    .child(t("复制链接"))
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        let _ = tx.send(AppEvt::CopyPlain(copy_url.clone()));
                    }),
            ),
    );

    card.into_any_element()
}

#[allow(dead_code)]
fn boxes_overlap(x: f32, y: f32, w: f32, h: f32, sel: [f32; 4]) -> bool {
    x < sel[2] && x + w > sel[0] && y < sel[3] && y + h > sel[1]
}

fn scroll_up(event: &ScrollEvent) -> bool {
    match event.delta {
        ScrollDelta::Pixels(delta) => delta.y.as_f32() > 0.0,
        ScrollDelta::Lines(delta) => delta.y > 0.0,
    }
}

fn image_key(data: &logic::ImageData) -> usize {
    let bytes = data.bytes();
    if bytes.is_empty() || data.width() == 0 {
        0
    } else {
        bytes.as_ptr() as usize
    }
}

pub(crate) fn raster(data: &logic::ImageData) -> Option<Arc<RenderImage>> {
    let w = data.width();
    let h = data.height();
    if w == 0 || h == 0 {
        return None;
    }
    let bytes = data.bytes();
    let need = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if bytes.len() < need {
        return None;
    }
    // GPUI 的 `RenderImage` 字节契约是 BGRA（其内置图片解码统一 R/B 交换，
    // wgpu atlas 也按 BGRA 上传/回退交换）；而 `ImageData` 全链路是直色 RGBA。
    // 这是进入 GPUI 的唯一构造边界，必须交换 R/B，否则红蓝图反相（青蓝显金黄）。
    let mut raw = bytes[..need].to_vec();
    rgba_to_bgra(&mut raw);
    let buf = image::RgbaImage::from_raw(w, h, raw)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buf)])))
}

/// 原地把每像素 RGBA 交换为 GPUI `RenderImage` 要求的 BGRA，alpha 不变。
pub(crate) fn rgba_to_bgra(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

#[cfg(test)]
mod raster_color_tests {
    use super::{format_file_size, preview_size_text, rgba_to_bgra};

    #[test]
    fn swaps_red_blue_keeps_green_and_alpha() {
        let mut px = vec![200, 10, 30, 255, 1, 2, 3, 0];
        rgba_to_bgra(&mut px);
        assert_eq!(px, vec![30, 10, 200, 255, 3, 2, 1, 0]);
    }

    /// 窗格浮窗的逻辑尺寸必须按 GPUI 自己的 `scale_factor` 折算，不得用 Explorer
    /// 预览宿主子窗口的 DPI：混合 DPI 双屏下子窗口常停在旧屏 DPI，整窗拖到另一块
    /// 屏后逻辑宽被放大 1.5~2 倍，预览就「缩成中间一条」。
    #[test]
    fn pane_float_logical_size_uses_gpui_scale() {
        use super::pane_logical_size;
        let close = |a: (f32, f32), b: (f32, f32)| {
            (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01
        };
        // 100% 屏：物理 300x400 → 逻辑 300x400。
        assert!(close(pane_logical_size((0, 0, 300, 400), 1.0), (300.0, 400.0)));
        // 200% 屏：同一块物理矩形 → 逻辑 150x200（不能用子窗口的 96dpi 算成 300x400）。
        assert!(close(pane_logical_size((0, 0, 300, 400), 2.0), (150.0, 200.0)));
        // 125% / 150% 常见档位。
        assert!(close(pane_logical_size((0, 0, 300, 250), 1.25), (240.0, 200.0)));
        assert!(close(pane_logical_size((0, 0, 300, 300), 1.5), (200.0, 200.0)));
        // 退化 scale 兜底 1.0，绝不产生 0 或 inf。
        assert!(close(pane_logical_size((0, 0, 300, 400), 0.0), (300.0, 400.0)));
        assert!(close(pane_logical_size((0, 0, 300, 400), f32::NAN), (300.0, 400.0)));

        // 回归锁：源码里再出现「拿 PaneDock 的子窗口 DPI 折算逻辑尺寸」就失败。
        let src = include_str!("gpui_popup.rs");
        let banned = ["scale", ".max(0.5)"].concat();
        assert!(
            !src.contains(&banned),
            "窗格逻辑尺寸必须走 pane_logical_size（按目标屏 DPI），不得用 Explorer 子窗口 DPI"
        );
        // 回归锁：折算比例必须来自**目标屏**（`rect_target_scale`），不能取
        // `window.scale_factor()` —— 浮窗刚被挪到副屏那几拍 GPUI 还停在主屏
        // 那档，按它折算会把逻辑宽算成「物理/2」，窗口随即被缩成一条。
        // 字符串拼接是为了避免断言文字本身被 `include_str!` 扫到（自匹配）。
        let sf = "window.scale_factor()";
        assert!(
            !src.contains(&format!("pane_logical_size(rect, {sf})")),
            "PanePlace 折算不得使用 window.scale_factor()"
        );
        assert!(
            !src.contains(&format!("pane_logical_size((x, y, pw, ph), {sf})")),
            "Frame dock 折算不得使用 window.scale_factor()"
        );
        // 回归锁：跨屏 DPI 必须靠补发 WM_DPICHANGED 校正，且要先把物理尺寸
        // 错开 1px 让 GPUI 收到 WM_SIZE 重算 bounds，否则窗口会在副屏被拉小。
        // 要素断言只在整份源码上做；表达式用拼接避免断言文字自匹配。
        assert!(
            src.contains(&["WM_", "DPICHANGED"].concat()) && src.contains("SendMessageW"),
            "跨屏 DPI 校正必须同步补发 WM_DPICHANGED"
        );
        let nudge = ["(w ", "- 1).max(1)"].concat();
        assert!(
            src.contains(&nudge),
            "跨屏 DPI 校正必须先错开 1px 触发 WM_SIZE，让 GPUI 重算 bounds"
        );
    }

    #[test]
    fn notch_wheel_does_not_request_frame_outside_paint_phase() {
        // 回归 2026-12-15 panic：滚轮事件里直接 request_animation_frame 会触发
        // “method can only be called during request_layout, prepaint, or paint”。
        // 输入事件只能 cx.notify()，由渲染帧内的补间循环续帧。
        let src = include_str!("gpui_popup.rs");
        let start = src.find("fn handle_notch_wheel").expect("handler exists");
        let rest = &src[start..];
        let end = rest
            .find("\n    fn ")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            !body.contains(".request_animation_frame("),
            "wheel input handler must not request animation frames directly"
        );
        assert!(body.contains("cx.notify()"));
    }

    #[test]
    fn file_strip_range_fits_preview_width_and_keeps_current_visible() {
        use super::preview_file_strip_range;
        // 文档预览 520 宽：6 个文件时最多 3 个 chip + 省略号。
        assert_eq!(preview_file_strip_range(6, 0, 520.0), (0, 3));
        assert_eq!(preview_file_strip_range(6, 1, 520.0), (0, 3));
        assert_eq!(preview_file_strip_range(6, 3, 520.0), (2, 5));
        assert_eq!(preview_file_strip_range(6, 5, 520.0), (3, 6));
        // 窄图片预览 352 宽：2 个 chip 也要完整显示；切到中间下标时不越界。
        assert_eq!(preview_file_strip_range(2, 0, 352.5), (0, 2));
        assert_eq!(preview_file_strip_range(2, 1, 352.5), (0, 2));
        assert_eq!(preview_file_strip_range(6, 2, 352.5), (1, 3));
        assert_eq!(preview_file_strip_range(6, 5, 352.5), (4, 6));
        // 任意数量/宽度下窗口始终包含当前项且非空。
        for preview_w in [280.0f32, 352.5, 520.0, 720.0] {
            for n in 1..=10usize {
                for idx in 0..n {
                    let (start, end) = preview_file_strip_range(n, idx, preview_w);
                    assert!(start <= idx && idx < end && end <= n, "n={n} idx={idx} w={preview_w} => {start}..{end}");
                }
            }
        }
    // 剩余横向空间用于加宽可见 chip，文件名能多显示几个字；但有上限。
        use super::file_strip_visible_chip_w;
        assert_eq!(file_strip_visible_chip_w(520.0, 3, false, false), 137.0);
        assert_eq!(file_strip_visible_chip_w(520.0, 6, true, true), 114.0);
        assert_eq!(file_strip_visible_chip_w(352.5, 2, false, false), 126.0);
        assert_eq!(file_strip_visible_chip_w(900.0, 1, false, false), 168.0);
    }

    #[test]
    fn preview_file_size_uses_current_file_and_stays_independent() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(1023), "1023 B");
        assert_eq!(format_file_size(1024), "1.0 KB");
        assert_eq!(format_file_size(6_227_067), "5.9 MB");
        // 无源文件路径（剪贴板文本/链接）不显示大小。
        assert_eq!(preview_size_text(&[], 0, ""), "");
        assert_eq!(
            preview_size_text(&["Z:\\definitely-missing\\a.xlsx".into()], 0, ""),
            ""
        );
        let dir = std::env::temp_dir();
        let p1 = dir.join(format!("clipx-size-a-{}.bin", std::process::id()));
        let p2 = dir.join(format!("clipx-size-b-{}.bin", std::process::id()));
        std::fs::write(&p1, vec![0u8; 1536]).unwrap();
        std::fs::write(&p2, vec![0u8; 2 * 1024 * 1024]).unwrap();
        let paths = vec![
            p1.to_string_lossy().into_owned(),
            p2.to_string_lossy().into_owned(),
        ];
        assert_eq!(preview_size_text(&paths, 0, ""), "1.5 KB");
        assert_eq!(preview_size_text(&paths, 1, ""), "2.0 MB");
        let _ = std::fs::remove_file(p1);
        let _ = std::fs::remove_file(p2);
    }
}

pub(crate) fn paint(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// 浮层/文档窗统一卡片色：与主弹窗同一套 alpha（玻璃更透）。
pub(crate) fn card_bg(pal: Pal) -> Hsla {
    let a = if pal.glass {
        if pal.dark { 0x5A } else { 0x48 }
    } else if pal.dark {
        0x78
    } else {
        0x62
    };
    let a = backdrop_alpha(a, pal);
    if pal.dark {
        rgba_hex(0x1A1D22, a)
    } else {
        rgba_hex(0xFCFDFE, a)
    }
}

/// 卡片着色的最终 alpha。Windows 的 legacy 亚克力自带一层系统着色（见
/// `apply_acrylic_hwnd` 的 tint），卡片 alpha 叠在它上面；mac 的 Blurred 只模糊不着色，
/// 这里把同一层着色按 alpha 合成进来，否则暗壁纸下浅色卡面发灰、灰字看不清。
#[cfg(target_os = "macos")]
pub(crate) fn backdrop_alpha(a: u8, pal: Pal) -> u8 {
    let base: u32 = match (pal.dark, pal.glass) {
        (true, true) => 0x99,
        (true, false) => 0xA8,
        (false, true) => 0x66,
        (false, false) => 0x80,
    };
    (255 - (255 - base) * (255 - u32::from(a)) / 255) as u8
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn backdrop_alpha(a: u8, _pal: Pal) -> u8 {
    a
}

/// 顶栏计数 / 图标按钮的墨色。mac 的模糊层比 Windows 亚克力更透，暗壁纸下
/// muted 灰会和卡面糊成一片，图标提到正文色、计数提到次级色。
fn header_ink(pal: Pal, icon: bool) -> Hsla {
    if cfg!(target_os = "macos") {
        if icon {
            ink(pal)
        } else {
            ink_secondary(pal)
        }
    } else {
        ink_muted(pal)
    }
}

pub(crate) fn ink(pal: Pal) -> Hsla {
    paint(pal.text)
}
pub(crate) fn ink_secondary(pal: Pal) -> Hsla {
    paint(pal.secondary)
}
pub(crate) fn ink_muted(pal: Pal) -> Hsla {
    paint(pal.muted)
}

pub(crate) fn rgba_hex(hex: u32, a: u8) -> Hsla {
    let mixed = (hex << 8) | a as u32;
    rgba(mixed).into()
}

pub(crate) fn hwnd_raw(window: &Window) -> Option<isize> {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(raw) => {
                let raw_hwnd = raw.hwnd.get() as isize;
                // 这里是全库窗口句柄的唯一出口：顺手把标题栏/Alt-Tab/任务栏要的
                // 图标挂上（每个 hwnd 只做一次，内部有缓存）。否则窗口没有图标，
                // 任务栏和 Alt-Tab 里都是一张白纸。
                crate::win_icon::apply_once(raw_hwnd);
                Some(raw_hwnd)
            }
            _ => None,
        }
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_win::ns_window_raw(window)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = window;
        None
    }
}

#[allow(dead_code)]
fn hide_hwnd(window: &Window) {
    if let Some(raw) = hwnd_raw(window) {
        hide_hwnd_raw(raw);
    }
}

fn hide_hwnd_raw(raw: isize) {
    #[cfg(windows)]
    {
        if raw == 0 {
            return;
        }
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
            let _ = ShowWindow(HWND(raw as *mut std::ffi::c_void), SW_HIDE);
        }
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_win::hide(raw);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = raw;
    }
}
fn invalidate_hwnd_raw(raw: isize) {
    #[cfg(windows)]
    {
        if raw == 0 {
            return;
        }
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Gdi::{
                RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW,
            };
            use windows::Win32::Graphics::Gdi::InvalidateRect;
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = raw;
    }
}


fn allow_activate(window: &Window, dark: bool) {
    apply_popup_style(window, true, dark, true, false);
    #[cfg(windows)]
    {
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
            let _ = SetForegroundWindow(HWND(raw as *mut std::ffi::c_void));
        }
    }
}

fn apply_popup_style(window: &Window, editing: bool, dark: bool, show: bool, pane: bool) {
    #[cfg(windows)]
    {
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
                ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_FRAMECHANGED,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            };
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            // 不要挂到 message-only owner 上。那种 owner 不在桌面合成树里，
            // DWMWA_SYSTEMBACKDROP_TYPE 会设上却画不出来，窗口只剩自己的实心底。
            // PopUp 出生就带 TOOLWINDOW，任务栏按钮不会出现。
            // 普通顶层窗：只剥 CAPTION/SIZEBOX/SYSMENU，保留重叠窗身份。
            // 再强行 OR WS_POPUP 会回到「style 从 0 长出来的工具弹窗」，
            // 空窗探针已证明那种 HWND 上 SYSTEMBACKDROP 只刷实心奶灰。
            let style = GetWindowLongW(hwnd, GWL_STYLE);
            let drop = (0x00C0_0000i32) // WS_CAPTION
                | (0x0004_0000i32) // WS_SIZEBOX / THICKFRAME
                | (0x0008_0000i32) // WS_SYSMENU
                | (0x0002_0000i32) // WS_MINIMIZEBOX
                | (0x0001_0000i32); // WS_MAXIMIZEBOX
            let keep = 0x0400_0000i32; // WS_CLIPSIBLINGS
            let _ = SetWindowLongW(hwnd, GWL_STYLE, (style | keep) & !drop);
            let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            // 保住直接合成位。掉了它，交换链 alpha 被丢弃，亚克力永远被实心像素盖住。
            let mut add = (WS_EX_TOOLWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0) as isize;
            if !pane {
                add |= WS_EX_TOPMOST.0 as isize;
            }
            // 窗格浮窗保持普通（非置顶）顶层窗，展示时由 PlacePane/ShowPane
            // 插到所属 Explorer 正上方：Explorer 在前台时压住它，切到别的应用时
            // 被那个应用自然盖住，不需要前台 watcher 隐藏窗格（隐藏会露出
            // 底层 GDI 留白或加载占位）。
            // 诊断探针需要可激活：部分机子上 NOACTIVATE 会让 TransientWindow
            // 亚克力退化成实心奶灰。日常路径仍保持不抢前台。
            let probe = std::env::var_os("CLIPX_ACRYLIC_PROBE").is_some();
            if !editing && !probe {
                add |= WS_EX_NOACTIVATE.0 as isize;
            }
            let remove = WS_EX_APPWINDOW.0 as isize;
            // 呼出路径把 show=false：先定位/画内容，再由 show_hwnd 亮窗，避免空玻璃闪帧。
            let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED;
            if show {
                flags |= SWP_SHOWWINDOW;
            }
            if !editing {
                flags |= SWP_NOACTIVATE;
            }
            let was_topmost = (current & WS_EX_TOPMOST.0 as isize) != 0;
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (current | add) & !remove);
            if pane && !was_topmost {
                // 已是普通 z-order（后续由 PlacePane/ShowPane 按 owner 精确插入），
                // 样式刷新时不要改动它当前的层叠位置。
                flags |= SWP_NOZORDER;
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            } else {
                let _ = SetWindowPos(
                    hwnd,
                    Some(if pane { HWND_NOTOPMOST } else { HWND_TOPMOST }),
                    0,
                    0,
                    0,
                    0,
                    flags,
                );
            }
            if show && !editing && !pane {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            let dark_attr: u32 = if dark { 1 } else { 0 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(20),
                &dark_attr as *const _ as *const _,
                std::mem::size_of_val(&dark_attr) as u32,
            );
            // 窗格模式贴合 Windows 原生窗格：直角、关闭非客户区渲染（去掉系统阴影/边框），
            // 退出窗格后恢复系统圆角和默认非客户区策略，不影响空格预览/主弹窗造型。
            if pane {
                apply_pane_dwm_attrs(raw);
            } else {
                // 交给系统圆角。自定义 SetWindowRgn 是硬裁，缩放下会出锯齿；
                // DWM 的圆角带抗锯齿，和亚克力一起才顺。卡片半径对齐系统约 8px。
                let round: u32 = 2;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(33),
                    &round as *const _ as *const _,
                    std::mem::size_of_val(&round) as u32,
                );
                let ncr: u32 = 0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(2),
                    &ncr as *const _ as *const _,
                    std::mem::size_of_val(&ncr) as u32,
                );
                let border: u32 = 0xFFFF_FFFE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(34),
                    &border as *const _ as *const _,
                    std::mem::size_of_val(&border) as u32,
                );
            }
            clear_round_region(hwnd);
            install_click_subclass(raw);
            // 亚克力着色跟主题走；apply_acrylic_hwnd 在别的线程/路径也会调。
            ACRYLIC_DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
            if pane {
                // 预览窗格接入全局窗口材质：透明清屏 + legacy 亚克力（tint 跟主题与
                // Acrylic/Glass 设置），再压回直角/无边框/关系统阴影，保持原生轮廓。
                window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                apply_pane_acrylic_hwnd(raw);
            } else {
                // 亚克力放在扩展样式之后重铺。见 refresh_acrylic。
                refresh_acrylic(window);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (editing, dark, show, pane);
        refresh_acrylic(window);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (window, editing, dark, show, pane);
    }
}

/// GPUI 的窗口过程对 WM_MOUSEACTIVATE 固定回 MA_ACTIVATE。
/// 弹窗同时又是 WS_EX_NOACTIVATE，激活被系统拒绝，按下的那下鼠标常常直接丢弃，
/// 列表点了没反应。这里抢在 GPUI 前面：不激活，但把点击交回去。
/// 双击在 Win32 上是 WM_*BUTTONDBLCLK，GPUI 不处理，第二次按下到不了行，
/// 「双击才粘贴」永远等不到第二下。转成再一次 BUTTONDOWN 交给原来的过程。
#[cfg(windows)]
fn install_click_subclass(raw: isize) {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE,
        GWLP_WNDPROC, HTCLIENT, HTNOWHERE, HTTRANSPARENT, MA_NOACTIVATE, WM_LBUTTONDBLCLK,
        WM_LBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCHITTEST,
        WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WS_EX_NOACTIVATE,
    };

    static HWNDS: [AtomicIsize; 16] = [const { AtomicIsize::new(0) }; 16];
    static ORIGS: [AtomicIsize; 16] = [const { AtomicIsize::new(0) }; 16];

    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let current = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        let mine = wndproc as *const () as usize as isize;
        if current == mine {
            return;
        }
        let mut slot = 0usize;
        let mut found = false;
        for i in 0..HWNDS.len() {
            let h = HWNDS[i].load(Ordering::SeqCst);
            if h == raw || h == 0 {
                slot = i;
                found = true;
                break;
            }
        }
        if !found {
            slot = 0;
        }
        ORIGS[slot].store(current, Ordering::SeqCst);
        HWNDS[slot].store(raw, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, mine);
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let raw = hwnd.0 as isize;
        let mut orig = 0isize;
        for i in 0..HWNDS.len() {
            if HWNDS[i].load(Ordering::SeqCst) == raw {
                orig = ORIGS[i].load(Ordering::SeqCst);
                break;
            }
        }
        if orig == 0 {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let forward = |message: u32| {
            CallWindowProcW(Some(std::mem::transmute(orig)), hwnd, message, wparam, lparam)
        };
        match msg {
            WM_MOUSEACTIVATE => {
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                if ex & (WS_EX_NOACTIVATE.0 as isize) != 0 {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
            }
            // 整窗玻璃时命中测试会落到 HTTRANSPARENT，点击直接穿到后面的程序。
            WM_NCHITTEST => {
                let hit = forward(msg);
                if hit.0 == HTTRANSPARENT as isize || hit.0 == HTNOWHERE as isize {
                    return LRESULT(HTCLIENT as isize);
                }
                return hit;
            }
            WM_LBUTTONDBLCLK => return forward(WM_LBUTTONDOWN),
            WM_RBUTTONDBLCLK => return forward(WM_RBUTTONDOWN),
            WM_MBUTTONDBLCLK => return forward(WM_MBUTTONDOWN),
            // 拖动挪窗。等鼠标消息把 App 还回去再 SetWindowPos，
            // 否则跨显示器时 WM_MOVE 重入 update 会崩。
            WM_CLIPX_APPLY_DRAG => {
                apply_queued_drag();
                return LRESULT(0);
            }
            _ => {}
        }
        forward(msg)
    }
}

#[allow(dead_code)]
fn show_hwnd(window: &Window) {
    if let Some(raw) = hwnd_raw(window) {
        show_hwnd_raw(raw);
    }
}

/// 呼出的整窗滑入：对齐 Win11 剪贴板「从下滑出」的观感。
/// 调用时 Place 已经把窗口钉在最终位置、且仍是隐藏态。这里读回最终位置，
/// 先把它挪到下方一截再 Show，然后后台线程用 ease-out 逐帧滑回原位。
/// 代次变化时（连按呼出 / 隐藏）立即停手，避免旧动画继续挪新窗口。
#[cfg(windows)]
fn slide_in_hwnd(raw: isize) {
    // 入场已经改成「内容自己动」：窗口直接出现在终点，卡片在 render 里淡入 + 微升。
    // 保留这个入口给旧调用点，避免再有人误用逐帧 SetWindowPos（远程桌面下只有 ~6 步）。
    show_hwnd_raw(raw);
}

#[allow(dead_code)]
#[cfg(windows)]
fn slide_in_hwnd_legacy(raw: isize) {
    if raw == 0 {
        return;
    }
    let (x, to_y) = hwnd_origin(raw);
    let (_, (sx, _)) = crate::win_popup::monitor_work_and_dpi(x, to_y);
    let dist = (SLIDE_IN_PX as f64 * sx).round() as i32;
    let from_y = to_y + dist;
    let gen = SLIDE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;

    // 先落到下方、再显示，避免目标位置先闪一帧。
    move_hwnd_to(raw, x, from_y);
    show_hwnd_raw(raw);

    std::thread::Builder::new()
        .name("clipx-slide".into())
        .spawn(move || {
            let start = std::time::Instant::now();
            let mut last_y = i32::MIN;
            let mut steps = 0u32;
            loop {
                if SLIDE_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen {
                    break;
                }
                let t = (start.elapsed().as_secs_f32() * 1000.0 / SLIDE_IN_MS).min(1.0);
                // ease-out：先快后慢，落地更自然。
                let eased = 1.0 - (1.0 - t).powi(3);
                let y = from_y - (dist as f32 * eased).round() as i32;
                // 同一像素不重复 SetWindowPos（重复打会让 DWM 每帧重合成）。
                if y != last_y {
                    move_hwnd_to(raw, x, y);
                    last_y = y;
                    steps += 1;
                }
                if t >= 1.0 {
                    break;
                }
                // 跟合成帧走：60/120/144Hz 都是一个刷新周期一帧。
                // sleep(12ms) 在默认 15.6ms 定时器精度下会抖成 30~60fps 不匀。
                if !flush_composition() {
                    std::thread::sleep(std::time::Duration::from_millis(4));
                }
            }
            // 滑入期间的 SetWindowPos 会把刚铺上的系统背景冲掉。落地后再铺一次。
            apply_acrylic_hwnd(raw, true);
            note_event(&format!(
                "slide done={}ms steps={} target={}ms",
                start.elapsed().as_millis(),
                steps,
                SLIDE_IN_MS as u32
            ));
        })
        .ok();
}

#[cfg(not(windows))]
fn slide_in_hwnd(raw: isize) {
    let _ = raw;
}

/// 重铺亚克力（legacy Accent state=4）。
/// 本机 SYSTEMBACKDROP=3 只刷实心奶灰；改为 ExtendFrame + backdrop=NONE + Accent=4。
/// Transparent 清屏（会写 Accent state=2），apply_acrylic_hwnd 随后覆盖成 4。
/// 每次呼出都做；隐藏/Show 会冲掉合成属性。
fn refresh_acrylic(window: &Window) {
    #[cfg(windows)]
    {
        window.set_background_appearance(WindowBackgroundAppearance::Transparent);
        let Some(raw) = hwnd_raw(window) else {
            return;
        };
        let probe2 = std::env::var("CLIPX_ACRYLIC_PROBE").ok().as_deref() == Some("2");
        if probe2 {
            clear_backdrop_hwnd(raw);
        } else {
            apply_acrylic_hwnd(raw, true);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // GPUI 的 Blurred 在 contentView 最底层垫一块去着色的 NSVisualEffectView；
        // 它是直角矩形，要裁成卡片圆角，否则四角露出方形模糊。
        window.set_background_appearance(WindowBackgroundAppearance::Blurred);
        if let Some(raw) = hwnd_raw(window) {
            crate::mac_win::round_blur_views(raw, 8.0);
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = window;
    }
}

/// 面板类浮窗（预览 / 跳转 / 快查 / 行内卡片 / 设置 / 登录弹窗）的窗口底：mac 与剪贴板面板
/// 同一套系统模糊层（显示时 `mac_win::show` 裁成 8px 圆角），卡面着色走 `card_bg` /
/// `backdrop_alpha`；Windows 仍是透明清屏 + DWM 亚克力。
fn panel_background() -> WindowBackgroundAppearance {
    if cfg!(target_os = "macos") {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// 拿掉 gpui-component 铺在根表面上的不透明 tokens.background。
/// Theme::change 会把这个颜色装回来，所以每次切主题之后都要再调。
fn clear_window_fill(cx: &mut gpui_kit::App) {
    gpui_kit::component::Theme::update(cx, |theme| {
        // 主题根底保持全透明。它再铺一层半透明，会把上面的色圈叠实。
        let plate = transparent_black();
        theme.colors.background = plate;
        theme.tokens.background = plate.into();
        // gpui-component 的 WindowBorder 还会沿整窗画一圈 1px 的 window_border，
        // 不清掉就是卡片外那圈白线 + 四角的亮弧（深壁纸下看得很清楚）。
        theme.colors.window_border = plate;
    });
}

/// 浮层窗口统一亚克力入口（剪贴板 / 跳转 / 提示条共用）。
/// dark + glass 来自全局设置：Acrylic / Glass 是材质轴，不是某个窗的私货。
/// 密度以后若要可调，也加在全局设置上，禁止再给单个窗开特例 tint。
#[cfg(windows)]
pub(crate) fn apply_window_acrylic(raw: isize, dark: bool, glass: bool) {
    if raw == 0 {
        return;
    }
    ACRYLIC_DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
    ACRYLIC_GLASS.store(glass, std::sync::atomic::Ordering::Relaxed);
    apply_acrylic_hwnd(raw, false);
}

#[cfg(not(windows))]
pub(crate) fn apply_window_acrylic(_raw: isize, _dark: bool, _glass: bool) {}

/// 诊断用：关掉 SYSTEMBACKDROP，只留透明清屏。
#[cfg(windows)]
fn clear_backdrop_hwnd(raw: isize) {
    if raw == 0 {
        return;
    }
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let none: u32 = 1; // DWMSBT_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &none as *const _ as *const _,
            std::mem::size_of_val(&none) as u32,
        );
        let _ = clear_accent(hwnd);
        note_acrylic(hwnd, None, Some("probe2-cleared".into()), true);
    }
}

/// Legacy 亚克力（Accent state=4）。
/// 圆角 / 去描边 → ExtendFrame(-1) → SYSTEMBACKDROP=NONE → Accent acrylic。
/// SYSTEMBACKDROP=3 在本机只刷实心奶灰，必须显式关掉。
#[cfg(windows)]
fn apply_acrylic_hwnd(raw: isize, log_diag: bool) {
    if raw == 0 {
        return;
    }
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
        };
        use windows::Win32::UI::Controls::MARGINS;
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let round: u32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &round as *const _ as *const _,
            std::mem::size_of_val(&round) as u32,
        );
        let border: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );
        // legacy 亚克力要整窗进框，否则客户区仍是实心。
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let frame = DwmExtendFrameIntoClientArea(hwnd, &margins);
        // 关掉 SYSTEMBACKDROP：本机设成 3 只会得到不采样的奶灰刷。
        let backdrop: u32 = 1; // DWMSBT_NONE
        let set = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        );
        let dark = ACRYLIC_DARK.load(std::sync::atomic::Ordering::Relaxed);
        let glass = ACRYLIC_GLASS.load(std::sync::atomic::Ordering::Relaxed);
        // gradient 是 0xAABBGGRR。仍留一点桌面透感，但 alpha 抬高保证正文可读。
        // 液态玻璃比亚克力略透；浅色尤其不能再薄到海滩壁纸洗掉灰色时间戳。
        // 比正文可读的底线再薄一档：卡片自己还有一层 alpha，两层叠加才是最终观感。
        // 之前 0xC4/0xA8 把模糊整块盖死，设置窗看着就是实心灰。
        let tint: u32 = match (dark, glass) {
            (true, true) => 0x992D_2D2D,
            (true, false) => 0xA82D_2D2D,
            (false, true) => 0x66F2_F2F2,
            (false, false) => 0x80F2_F2F2,
        };
        let accent_ok = set_accent(hwnd, 4, tint);
        let set_err = set.err().map(|err| err.to_string());
        let frame_err = frame.err().map(|err| err.to_string());
        if log_diag {
            note_acrylic(hwnd, set_err, frame_err, accent_ok);
        } else {
            let _ = (set_err, frame_err, accent_ok);
        }
    }
}

/// 呼出时记一行：系统背景是否真的留在 3（TransientWindow），
/// 以及窗口是不是还带直接合成位。亚克力不出来时先看 Data/acrylic.log。
#[cfg(windows)]
fn note_acrylic(
    hwnd: windows::Win32::Foundation::HWND,
    set_err: Option<String>,
    frame_err: Option<String>,
    accent_cleared: bool,
) {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowLongPtrW, GetWindowLongW, GWL_EXSTYLE, GWL_STYLE, GW_OWNER,
    };
    unsafe {
        let mut got: u32 = 0xFFFF_FFFF;
        let read = DwmGetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &mut got as *mut _ as *mut _,
            std::mem::size_of_val(&got) as u32,
        );
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let owner = GetWindow(hwnd, GW_OWNER).map(|h| h.0 as isize).unwrap_or(0);
        crate::win_popup::write_data_log(
            "acrylic.log",
            &format!(
                "set={:?} frame={:?} read={:?} backdrop={got} accent_ok={accent_cleared} style={style:#x} ex={ex:#x} noredirect={} owner={owner}",
                set_err,
                frame_err,
                read.err().map(|err| err.to_string()),
                ex & 0x0020_0000 != 0,
            ),
        );
    }
}

/// `SetWindowCompositionAttribute` Accent Policy。
/// state 0=关 / 3=普通模糊 / 4=亚克力。gradient 为 0xAABBGGRR。
/// Transparent 会先写 state=2，必须在其后覆盖成 4，否则只剩实心混色。
#[cfg(windows)]
fn set_accent(hwnd: windows::Win32::Foundation::HWND, state: u32, gradient: u32) -> bool {
    use windows::core::{BOOL, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }
    #[repr(C)]
    struct CompositionData {
        attrib: u32,
        data: *mut std::ffi::c_void,
        count: usize,
    }

    unsafe {
        type FnTy = unsafe extern "system" fn(
            windows::Win32::Foundation::HWND,
            *mut CompositionData,
        ) -> BOOL;
        let Ok(user32) = GetModuleHandleA(PCSTR::from_raw(c"user32.dll".as_ptr() as *const u8))
        else {
            return false;
        };
        if user32.is_invalid() {
            return false;
        }
        let Some(proc) = GetProcAddress(
            user32,
            PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr() as *const u8),
        ) else {
            return false;
        };
        let set: FnTy = std::mem::transmute(proc);
        // 与 gpui-pre-windows / FindX 一致：亚克力 alpha=0 时抬到 1，否则什么都不画。
        let mut gradient = gradient;
        if state == 4 && gradient >> 24 == 0 {
            gradient |= 0x0100_0000;
        }
        let mut policy = AccentPolicy {
            state,
            flags: if state == 4 { 0 } else { 2 },
            gradient,
            animation: 0,
        };
        let mut data = CompositionData {
            attrib: 19,
            data: &mut policy as *mut _ as *mut _,
            count: std::mem::size_of::<AccentPolicy>(),
        };
        set(hwnd, &mut data).as_bool()
    }
}

#[cfg(windows)]
fn clear_accent(hwnd: windows::Win32::Foundation::HWND) -> bool {
    set_accent(hwnd, 0, 0)
}

/// `sync_hwnd_dpi_to_rect` 的重试许可：(hwnd, 目标 DPI) → 已尝试次数。
///
/// 每个组合最多 3 次，避免「消息没被接受」时每拍都挪 1px 把窗口越缩越小；
/// 目标 DPI 一变（换屏 / 用户改缩放）就重新计数。
static DPI_SYNC_TRIES: std::sync::OnceLock<
    std::sync::Mutex<Vec<(isize, i32, u8)>>,
> = std::sync::OnceLock::new();

fn dpi_sync_take_budget(raw: isize, target_dpi: i32) -> bool {
    let m = DPI_SYNC_TRIES.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let Ok(mut g) = m.lock() else {
        return false;
    };
    // 表很小（每个窗口每个目标 DPI 一条），超过 32 条时清掉已用尽额度的。
    if g.len() > 32 {
        g.retain(|(_, _, n)| *n < 3);
    }
    if let Some(e) = g.iter_mut().find(|(h, d, _)| *h == raw && *d == target_dpi) {
        if e.2 >= 3 {
            return false;
        }
        e.2 += 1;
        return true;
    }
    g.push((raw, target_dpi, 1));
    true
}

/// 把浮窗窗口的 DPI 同步到目标物理矩形所在显示器。
///
/// 浮窗都在主屏创建，之后常在**隐藏状态下**被 `SetWindowPos` 直接挪到副屏；
/// Windows 不给隐藏窗口发 `WM_DPICHANGED`，GPUI 的 `scale_factor` 就一直停在
/// 主屏那档（200%）。它随后按 2.0 把逻辑尺寸换成物理像素，内容整体放大一倍、
/// 被窗口裁掉 —— 副屏上看到的就是「预览只剩中间两三个字」，而且**不用拖，
/// 只要资源管理器在副屏就必然出现**。
/// 这里按目标矩形中心查目标屏 DPI，主动补一条 `WM_DPICHANGED`（建议矩形就是
/// 我们要的矩形）：GPUI 收到后更新 `scale_factor` 并按建议矩形落位，排版与
/// 渲染重新同口径。
///
/// 用 `GetDpiForWindow` 取「窗口当前 DPI」（与 GPUI 的 scale 同源），所以可以在
/// 不持 GPUI 借用的 HWND ops 阶段调用；消息用 `PostMessageW` 投递，避免在
/// `cx.update_window` 里同步重入窗口过程造成 `RefCell already borrowed`。
///
/// 返回 `true` 表示确实补发了消息。
#[cfg(windows)]
fn sync_hwnd_dpi_to_rect(raw: isize, rect: (i32, i32, i32, i32)) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    if raw == 0 {
        return false;
    }
    let (x, y, w, h) = rect;
    if w < 40 || h < 40 {
        return false;
    }
    let cur_dpi = unsafe { GetDpiForWindow(HWND(raw as *mut std::ffi::c_void)) };
    if cur_dpi == 0 {
        return false;
    }
    let (_, (sx, _sy)) = crate::win_popup::monitor_work_and_dpi(x + w / 2, y + h / 2);
    if !(sx.is_finite() && sx > 0.1) {
        return false;
    }
    let target_dpi = (sx * 96.0).round().clamp(48.0, 480.0) as i32;
    if (cur_dpi as i32 - target_dpi).abs() < 2 {
        return false;
    }
    // 同一窗口对同一目标 DPI 只尝试有限次：万一系统/GPUI 没接受（例如窗口还没
    // 显示），也不能每 50ms 重复「错开 1px + 补发消息」，否则窗口会一拍缩 1px
    // 地慢慢变小。换屏/换目标 DPI 时计数重新开始。
    if !dpi_sync_take_budget(raw, target_dpi) {
        return false;
    }
    if std::env::var_os("CLIPX_DEBUG").is_some() {
        eprintln!("[dpi-sync] hwnd={raw:#x} cur_dpi={cur_dpi} target_dpi={target_dpi} rect={rect:?}");
    }
    pane_trace(format!(
        "[dpi-sync] hwnd={raw:#x} cur={cur_dpi} target={target_dpi} rect={rect:?} win={:?}",
        pane_window_rect(raw)
    ));
    use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, WM_DPICHANGED,
    };
    let dpi = target_dpi as usize;
    // 先把窗口「错开 1px」：`WM_DPICHANGED` 的建议矩形如果和当前物理尺寸完全
    // 相同，系统不会发 `WM_SIZE`，GPUI 的 `bounds`（逻辑尺寸）就仍停在旧 DPI
    // 下算出的值（物理/2），它会每帧把窗口拉回那个小尺寸 —— 表现就是「窗口
    // 在副屏被缩小、内容放大裁掉」，而且和我们的 Place 反复拉扯。
    // 差 1px 肉眼不可见，却能让随后的建议矩形产生真实尺寸变化 → `WM_SIZE`
    // → GPUI 按新 scale 重算 bounds。
    unsafe {
        let _ = SetWindowPos(
            HWND(raw as *mut std::ffi::c_void),
            None,
            x,
            y,
            (w - 1).max(1),
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    // 建议矩形要活到消息被处理那一刻（PostMessage 是异步的），所以放堆上：
    // 一次 DPI 切换泄漏 16 字节，换取 lParam 不悬垂。
    let sug = Box::into_raw(Box::new(RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }));
    unsafe {
        // 必须用 `PostMessageW`（异步入队）：调用点都在 `cx.update_window` /
        // `this.update` 内部，此时 GPUI 的 App 已被可变借用；同步的
        // `SendMessageW` 会立刻重入窗口过程，GPUI 处理 `WM_DPICHANGED` 时再借一次
        // App，直接 `RefCell already borrowed` panic。投递后在下一次消息循环里
        // 处理，scale_factor 更新完，随后的几何心跳按新比例把尺寸对齐。
        let ret = SendMessageW(
            HWND(raw as *mut std::ffi::c_void),
            WM_DPICHANGED,
            Some(WPARAM((dpi & 0xFFFF) | ((dpi & 0xFFFF) << 16))),
            Some(LPARAM(sug as isize)),
        );
        if std::env::var_os("CLIPX_DEBUG").is_some() {
            eprintln!(
                "[dpi-sync] send ret={} err={:?}",
                ret.0,
                std::io::Error::last_os_error()
            );
        }
    }
    true
}

#[cfg(not(windows))]
fn sync_hwnd_dpi_to_rect(_raw: isize, _rect: (i32, i32, i32, i32)) -> bool {
    false
}

/// 窗格链路落盘诊断（`%LOCALAPPDATA%\clipx\pane-trace.log`）。
///
/// 本程序是 GUI 子系统，没有可见 stderr；而「副屏预览窗格」这类偏差只在真实
/// Explorer 场景出现（预览内容由 `prevhost.exe` 里的子窗口承载，与自检里
/// 自己建的窗口不是一回事）。所以把关键几何/DPI 数据落到文件，真实场景出问题时
/// 可以直接取证，不必再靠猜。每次启动重置，累计上限 3000 行。
fn pane_trace(line: String) {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    if n >= 3000 {
        return;
    }
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::PathBuf::from(base).join("clipx");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true);
    if n == 0 {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    if let Ok(mut f) = opts.open(dir.join("pane-trace.log")) {
        let _ = writeln!(f, "{line}");
    }
}

/// 窗格浮窗的逻辑尺寸：物理矩形 ÷ **GPUI 自己的** `scale_factor`。
///
/// GPUI 渲染时就是拿 `scale_factor` 把逻辑尺寸换成物理像素，所以窗格里排版用的
/// 逻辑宽高只能按它折算。Explorer 预览宿主子窗口的 DPI（`PaneDock::scale`）不能
/// 用来折算：混合 DPI 双屏下那个子窗口常停在旧屏的 DPI，整窗拖到另一块屏后
/// 逻辑宽会被算成 1.5~2 倍，内容按更大的宽度排版，而窗口只有原来那么宽 →
/// 只剩中间一列字（用户看到的就是「预览缩得很小」）。
fn pane_logical_size(rect: (i32, i32, i32, i32), gpui_scale: f32) -> (f32, f32) {
    let (_, _, pw, ph) = rect;
    let sc = if gpui_scale.is_finite() && gpui_scale > 0.1 {
        gpui_scale
    } else {
        1.0
    };
    (pw as f32 / sc, ph as f32 / sc)
}

/// 目标矩形**所在显示器**的 DPI 比例（1.0 = 100%，2.0 = 200%）。
///
/// 排版逻辑尺寸必须按「目标屏」折算，而不是按 `window.scale_factor()`：
/// 浮窗通常在主屏创建，被挪到副屏那一刻 GPUI 还不知道新 DPI（`WM_DPICHANGED`
/// 由 `place_pane_hwnd` 补发，要下一拍才生效）。若这里用旧的 2.00 折算，
/// 逻辑宽会算成物理的一半，GPUI 随即按那个更小的尺寸设窗口 → 副屏上内容被
/// 放大一倍、整窗缩成一条。按目标屏算，等 DPI 消息生效后两者恰好一致。
fn rect_target_scale(rect: (i32, i32, i32, i32)) -> f32 {
    let (x, y, w, h) = rect;
    let (_, (sx, _sy)) = crate::win_popup::monitor_work_and_dpi(x + w / 2, y + h / 2);
    if sx.is_finite() && sx > 0.1 {
        sx as f32
    } else {
        1.0
    }
}

/// 读取窗口当前屏幕矩形（物理像素）。窗格落位自愈比对用。
#[cfg(windows)]
fn pane_window_rect(raw: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(HWND(raw as *mut std::ffi::c_void), &mut rc).is_ok() {
            Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn pane_window_rect(_raw: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

/// 窗格是否紧贴在所属 Explorer（owner）正上方（z-order 稳态）。
/// 用户点一下 Explorer（窗口被提到最上层）后窗格会落到它后面、被预览宿主窗
/// 盖住，需要靠自愈逻辑重新插回。
#[cfg(windows)]
fn pane_is_above_owner(raw: isize, owner: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDPREV};
    if raw == 0 || owner == 0 {
        return true;
    }
    unsafe {
        let owner_h = HWND(owner as *mut std::ffi::c_void);
        matches!(GetWindow(owner_h, GW_HWNDPREV), Ok(prev) if prev.0 as isize == raw)
    }
}

#[cfg(not(windows))]
fn pane_is_above_owner(_raw: isize, _owner: isize) -> bool {
    true
}

/// 资源管理器预览窗格落位：非置顶、不抢激活，直接插到所属 Explorer（owner）
/// 正上方。Explorer 在前台时压在它上面；切到其他程序时由那个程序自然盖住，
/// 不再隐藏窗格，因此失焦不会露出底层 GDI 留白或加载占位。
#[cfg(windows)]
fn set_pane_z_above_owner(hwnd: isize, owner: isize, x: i32, y: i32, w: i32, h: i32, move_resize: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GW_HWNDPREV, HWND_TOP,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_TOPMOST,
    };
    // SetWindowPos 的 hWndInsertAfter 语义是「插到这个窗口之后（下方）」，
    // 传 owner 会把窗格压到 Explorer 下面。要压在 owner 正上方，应传 owner
    // 当前的前一个同层窗口；若 owner 已经位于普通窗最顶层（或前一个窗口是
    // 置顶窗），则用 HWND_TOP 放到普通窗带最上方，绝不能把窗格带进置顶层。
    let self_h = HWND(hwnd as *mut std::ffi::c_void);
    let mut after: Option<HWND> = None;
    let mut already_above = false;
    if owner != 0 {
        unsafe {
            let owner_h = HWND(owner as *mut std::ffi::c_void);
            if let Ok(prev) = GetWindow(owner_h, GW_HWNDPREV) {
                if !prev.0.is_null() {
                    if prev == self_h {
                        // 已经紧贴在 owner 正上方（稳态）。不能再把 owner 的
                        // GW_HWNDPREV（就是窗格自己）当 hWndInsertAfter 传回去：
                        // SetWindowPos 遇到 hInsertAfter == hwnd 是静默 no-op，
                        // 连 move/resize 一起丢掉 → 窗格冻在首次落位的矩形上，
                        // 拖 Explorer 不跟随、窗格宽度变化也不更新。
                        already_above = true;
                    } else {
                        let ex = GetWindowLongPtrW(prev, GWL_EXSTYLE);
                        if (ex & WS_EX_TOPMOST.0 as isize) == 0 {
                            after = Some(prev);
                        }
                    }
                }
            }
        }
    }
    if !already_above && after.is_none() {
        after = Some(HWND_TOP);
    }
    let mut flags = SWP_NOACTIVATE;
    if already_above {
        // 保持 z-order，只做移动/缩放。
        flags |= SWP_NOZORDER;
    }
    if !move_resize {
        flags |= SWP_NOMOVE | SWP_NOSIZE;
    }
    unsafe {
        let ok = SetWindowPos(self_h, after, x, y, w.max(1), h.max(1), flags).is_ok();
        if move_resize {
            let mut rc = windows::Win32::Foundation::RECT::default();
            let got = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self_h, &mut rc).is_ok();
            crate::win_popup::append_debug_log(
                "pane.log",
                &format!(
                    "set_pane_z hwnd={hwnd:#x} owner={owner:#x} req=({x},{y},{w},{h}) above={already_above} ok={ok} now={:?}",
                    if got {
                        Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top))
                    } else {
                        None
                    }
                ),
            );
        }
    }
}

#[cfg(not(windows))]
fn set_pane_z_above_owner(_hwnd: isize, _owner: isize, _x: i32, _y: i32, _w: i32, _h: i32, _move_resize: bool) {}

fn place_pane_hwnd(raw: isize, owner: isize, x: i32, y: i32, w: i32, h: i32) {
    let before = pane_window_rect(raw);
    // 先把窗口 DPI 校正到窗格所在屏：浮窗通常在主屏创建、在隐藏状态下被直接
    // 挪到副屏，系统不会补 `WM_DPICHANGED`，GPUI 的 scale 会一直停在主屏那档
    // （副屏上「内容放大一倍、每行只剩两三个字」就是这么来的）。
    let synced = sync_hwnd_dpi_to_rect(raw, (x, y, w, h));
    #[cfg(windows)]
    {
        set_pane_z_above_owner(raw, owner, x, y, w, h, true);
        raise_space_preview_above_pane();
    }
    #[cfg(not(windows))]
    let _ = (raw, owner, x, y, w, h);
    pane_trace(format!(
        "[place-pane] want={x},{y},{w}x{h} sync={synced} before={before:?} after={:?}",
        pane_window_rect(raw)
    ));
}

fn raise_pane_hwnd(raw: isize, owner: isize) {
    #[cfg(windows)]
    {
        if raw == 0 {
            return;
        }
        set_pane_z_above_owner(raw, owner, 0, 0, 0, 0, false);
        raise_space_preview_above_pane();
    }
    #[cfg(not(windows))]
    let _ = (raw, owner);
}

fn show_pane_hwnd_raw(raw: isize, owner: isize) {
    #[cfg(windows)]
    {
        if raw == 0 {
            return;
        }
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                ShowWindow, SW_SHOWNOACTIVATE,
            };
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            install_click_subclass(raw);
            cloak_window(raw, true);
            // 非置顶：插到所属 Explorer 正上方后再亮窗，不压其他前台程序。
            set_pane_z_above_owner(raw, owner, 0, 0, 0, 0, false);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // ShowWindow 可能改变 z-order，亮窗后再压回 owner 正上方。
            set_pane_z_above_owner(raw, owner, 0, 0, 0, 0, false);
            apply_pane_dwm_attrs(raw);
            invalidate_hwnd_raw(raw);
            let _ = flush_composition();
            invalidate_hwnd_raw(raw);
            let _ = flush_composition();
            cloak_window(raw, false);
            // 隐藏/Show 会冲掉合成属性，亮窗后再铺一次窗格材质（直角无阴影同步压回）。
            apply_pane_acrylic_hwnd(raw);
            invalidate_hwnd_raw(raw);
            raise_space_preview_above_pane();
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = owner;
        crate::mac_win::show(raw);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (raw, owner);
    }
}

fn show_hwnd_raw(raw: isize) {
    #[cfg(windows)]
    {
        if raw == 0 {
            return;
        }
        // 让本进程的鼠标钩子排在 LL 钩子链头：浮窗可见期间钩子会跳过链中其它
        // 全局钩子（链里有第三方钩子会把呼出后的第一下点击阻塞约 300ms）。
        crate::mouse_hook::promote();
        unsafe {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
            };
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            install_click_subclass(raw);
            // 跨屏（两屏 DPI 不同）首次呼出：Place 已经把 HWND 改到目标屏的物理尺寸，
            // 但交换链要等 GPUI 在新 DPI 上真正 present 一帧才会重建；
            // 在那之前 DComp 会把旧尺寸的缓冲**拉伸**显示 —— 就是那一帧「整体放大」。
            //
            // 隐藏态的重画不算数（不可见窗口 GPUI 不 present），所以这里用 DWM cloak：
            // 先隐形，再显示并逼出一帧，用户全程看不到旧的拉伸帧，最后才解开 cloak。
            cloak_window(raw, true);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // 让 GPUI 在「可见但在 cloak 下」的状态里按新 DPI 画一帧。
            invalidate_hwnd_raw(raw);
            let _ = flush_composition();
            invalidate_hwnd_raw(raw);
            let _ = flush_composition();
            cloak_window(raw, false);
            // 隐藏期间设的 backdrop 会被这次 Show 丢掉，亮窗之后再铺。
            apply_acrylic_hwnd(raw, true);
        }
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_win::show(raw);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = raw;
    }
}

/// DWM cloak：窗口不显示给用户，但仍在合成树里、仍会走 present。
/// 跨 DPI 首帧要靠它把「旧缓冲拉伸」那一帧藏起来。
#[cfg(windows)]
fn cloak_window(raw: isize, on: bool) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    let v: i32 = if on { 1 } else { 0 };
    // DWMWA_CLOAK = 13
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(13),
            &v as *const _ as *const _,
            std::mem::size_of_val(&v) as u32,
        );
    }
}

#[cfg(not(windows))]
fn cloak_window(_raw: isize, _on: bool) {}

/// 资源管理器预览窗格的窗口材质：ExtendFrame + Accent=4（legacy 亚克力），
/// 跟随全局主题与 Acrylic/Glass 设置；最后再压回直角/无边框/关系统阴影，
/// 避免系统圆角与阴影破坏「原生窗格」轮廓。
#[cfg(windows)]
fn apply_pane_acrylic_hwnd(raw: isize) {
    if raw == 0 {
        return;
    }
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
        };
        use windows::Win32::UI::Controls::MARGINS;
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let dark = PANE_ACRYLIC_DARK.load(std::sync::atomic::Ordering::Relaxed);
        let glass = PANE_ACRYLIC_GLASS.load(std::sync::atomic::Ordering::Relaxed);
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        // SYSTEMBACKDROP=3 在本机只刷实心奶灰；显式关掉，交给 Accent=4。
        let backdrop: u32 = 1; // DWMSBT_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        );
        let tint: u32 = match (dark, glass) {
            (true, true) => 0x992A_2E36,
            (true, false) => 0xA02A_2E36,
            (false, true) => 0x60F4_F6F9,
            (false, false) => 0x70F4_F6F9,
        };
        let _ = set_accent(hwnd, 4, tint);
        apply_pane_dwm_attrs(raw);
    }
}

#[cfg(not(windows))]
fn apply_pane_acrylic_hwnd(_raw: isize) {}

/// 资源管理器预览窗格模式：直角、无系统阴影/边框，视觉上当作 Explorer 原生窗格的一部分。
#[cfg(windows)]
fn apply_pane_dwm_attrs(raw: isize) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        // DWMWA_WINDOW_CORNER_PREFERENCE = 33；DWMWCP_DONOTROUND = 1
        let corner: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        // DWMWA_NCRENDERING_POLICY = 2；DWMNCRP_DISABLED = 1：关掉系统阴影与非客户区边框。
        let ncr: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(2),
            &ncr as *const _ as *const _,
            std::mem::size_of_val(&ncr) as u32,
        );
        // DWMWA_BORDER_COLOR = 34；DWMWA_COLOR_NONE = 0xFFFFFFFE
        let border: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );
    }
}

#[cfg(not(windows))]
fn apply_pane_dwm_attrs(_raw: isize) {}

/// 清掉旧版自定义 region。硬裁会盖住 DWM 抗锯齿圆角，毛边就是这么来的。
#[cfg(windows)]
fn clear_round_region(hwnd: windows::Win32::Foundation::HWND) {
    unsafe {
        use windows::Win32::Graphics::Gdi::SetWindowRgn;
        let _ = SetWindowRgn(hwnd, None, true);
    }
}

#[cfg(windows)]
fn cursor_screen() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    (point.x, point.y)
}

/// mac：AppKit 坐标（y 向上）；拖动只做差值平移，与 `hwnd_origin` 同坐标系即可。
#[cfg(target_os = "macos")]
fn cursor_screen() -> (i32, i32) {
    crate::mac_win::cursor_pos()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn cursor_screen() -> (i32, i32) {
    (0, 0)
}

#[cfg(windows)]
fn hwnd_origin(raw: isize) -> (i32, i32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut rect = RECT::default();
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return (0, 0);
        }
    }
    (rect.left, rect.top)
}

/// mac：窗口顶边左角（AppKit 坐标）。
#[cfg(target_os = "macos")]
fn hwnd_origin(raw: isize) -> (i32, i32) {
    crate::mac_win::window_origin(raw)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn hwnd_origin(_raw: isize) -> (i32, i32) {
    (0, 0)
}

/// 拖动挪窗的自定义消息。WM_USER 段被 GPUI 占用，这里用 WM_APP。
#[cfg(windows)]
const WM_CLIPX_APPLY_DRAG: u32 = 0x8000 + 0x21;

#[cfg(windows)]
struct DragPost {
    posted: std::sync::atomic::AtomicBool,
    gen: std::sync::atomic::AtomicU64,
    raw: std::sync::atomic::AtomicIsize,
    x: std::sync::atomic::AtomicI32,
    y: std::sync::atomic::AtomicI32,
    preview: std::sync::atomic::AtomicIsize,
    pw: std::sync::atomic::AtomicU32,
    ph: std::sync::atomic::AtomicU32,
    queued_gen: std::sync::atomic::AtomicU64,
}

#[cfg(windows)]
static DRAG_POST: DragPost = DragPost {
    posted: std::sync::atomic::AtomicBool::new(false),
    gen: std::sync::atomic::AtomicU64::new(0),
    raw: std::sync::atomic::AtomicIsize::new(0),
    x: std::sync::atomic::AtomicI32::new(0),
    y: std::sync::atomic::AtomicI32::new(0),
    preview: std::sync::atomic::AtomicIsize::new(0),
    pw: std::sync::atomic::AtomicU32::new(0),
    ph: std::sync::atomic::AtomicU32::new(0),
    queued_gen: std::sync::atomic::AtomicU64::new(0),
};

/// 把挪窗排到当前消息处理完之后。同一时刻只保留最后一个位置。
fn queue_drag_move(raw: isize, x: i32, y: i32, preview: isize, pw: f32, ph: f32) {
    #[cfg(windows)]
    {
        use std::sync::atomic::Ordering;
        let gen = DRAG_POST.gen.load(Ordering::SeqCst);
        DRAG_POST.raw.store(raw, Ordering::SeqCst);
        DRAG_POST.x.store(x, Ordering::SeqCst);
        DRAG_POST.y.store(y, Ordering::SeqCst);
        DRAG_POST.preview.store(preview, Ordering::SeqCst);
        DRAG_POST.pw.store(pw.to_bits(), Ordering::SeqCst);
        DRAG_POST.ph.store(ph.to_bits(), Ordering::SeqCst);
        DRAG_POST.queued_gen.store(gen, Ordering::SeqCst);
        if DRAG_POST.posted.swap(true, Ordering::SeqCst) {
            return;
        }
        unsafe {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            let posted = PostMessageW(
                Some(HWND(raw as *mut std::ffi::c_void)),
                WM_CLIPX_APPLY_DRAG,
                WPARAM(0),
                LPARAM(0),
            );
            if posted.is_err() {
                DRAG_POST.posted.store(false, Ordering::SeqCst);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // 排到当前鼠标事件之后由主队列执行（同步 setFrame 会重入 GPUI 的 App 借用）。
        let _ = ph;
        crate::mac_win::queue_move(raw, x, y, preview, pw);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        move_hwnd_to(raw, x, y);
        if preview != 0 {
            place_preview_beside(raw, preview, pw, ph);
        }
    }
}

/// 悬浮球开始拖动时，如果剪贴板主弹窗可见，返回 (球起点, 弹窗左上角)
/// 作为跟随基准；弹窗不可见则 None。
pub(crate) fn popup_follow_base(
    ball_x: i32,
    ball_y: i32,
) -> Option<((i32, i32), (i32, i32))> {
    #[cfg(windows)]
    unsafe {
        use std::sync::atomic::Ordering;
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, IsWindow, IsWindowVisible,
        };
        let raw = crate::mouse_hook::POPUP_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return None;
        }
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return None;
        }
        Some(((ball_x, ball_y), (rc.left, rc.top)))
    }
    #[cfg(target_os = "macos")]
    {
        let raw = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
        if !crate::mac_win::is_visible(raw) {
            return None;
        }
        Some(((ball_x, ball_y), crate::mac_win::window_origin(raw)))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (ball_x, ball_y);
        None
    }
}

/// 悬浮球拖动 worker 调用的弹窗跟随：把主弹窗（及可见预览）同步挪到跟随目标。
pub(crate) fn queue_popup_follow_move(x: i32, y: i32) {
    #[cfg(windows)]
    unsafe {
        use std::sync::atomic::Ordering;
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, IsWindow, IsWindowVisible,
        };
        let raw = crate::mouse_hook::POPUP_HWND.load(Ordering::SeqCst);
        if raw == 0 {
            return;
        }
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        let (work, _) = crate::win_popup::monitor_work_and_dpi(x + w / 2, y + h / 2);
        let (cx, cy) = crate::float_ball::clamp_popup_follow_pos(x, y, w, h, work);
        let preview_raw = crate::mouse_hook::PREVIEW_HWND.load(Ordering::SeqCst);
        let (preview, pw) = if preview_raw != 0 {
            let ph = HWND(preview_raw as *mut std::ffi::c_void);
            if IsWindow(Some(ph)).as_bool() && IsWindowVisible(ph).as_bool() {
                (
                    preview_raw,
                    f32::from_bits(PREVIEW_LOGICAL_W.load(Ordering::SeqCst)),
                )
            } else {
                (0, 0.0)
            }
        } else {
            (0, 0.0)
        };
        queue_drag_move(raw, cx, cy, preview, pw, 0.0);
    }
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        let raw = crate::mouse_hook::POPUP_HWND.load(Ordering::SeqCst);
        if !crate::mac_win::is_visible(raw) {
            return;
        }
        let (cx, cy) = crate::mac_win::clamp_follow(raw, x, y);
        let preview_raw = crate::mouse_hook::PREVIEW_HWND.load(Ordering::SeqCst);
        let (preview, pw) = if crate::mac_win::is_visible(preview_raw) {
            (preview_raw, f32::from_bits(PREVIEW_LOGICAL_W.load(Ordering::SeqCst)))
        } else {
            (0, 0.0)
        };
        queue_drag_move(raw, cx, cy, preview, pw, 0.0);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (x, y);
    }
}

#[cfg(windows)]
fn apply_queued_drag() {
    use std::sync::atomic::Ordering;
    DRAG_POST.posted.store(false, Ordering::SeqCst);
    let gen = DRAG_POST.queued_gen.load(Ordering::SeqCst);
    if gen != DRAG_POST.gen.load(Ordering::SeqCst) {
        return;
    }
    let raw = DRAG_POST.raw.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let x = DRAG_POST.x.load(Ordering::SeqCst);
    let y = DRAG_POST.y.load(Ordering::SeqCst);
    move_hwnd_to(raw, x, y);
    let preview = DRAG_POST.preview.load(Ordering::SeqCst);
    if preview != 0 {
        let pw = f32::from_bits(DRAG_POST.pw.load(Ordering::SeqCst));
        let ph = f32::from_bits(DRAG_POST.ph.load(Ordering::SeqCst));
        place_preview_beside(raw, preview, pw, ph);
    }
}

fn cancel_queued_drag() {
    #[cfg(windows)]
    {
        DRAG_POST
            .gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(target_os = "macos")]
    crate::mac_win::cancel_queued_move();
}

#[cfg(windows)]
/// 阻塞到下一个 DWM 合成帧（约等于 vsync）。失败返回 false，调用方退回短睡眠。
#[cfg(windows)]
fn flush_composition() -> bool {
    use windows::Win32::Graphics::Dwm::DwmFlush;
    unsafe { DwmFlush().is_ok() }
}

#[cfg(not(windows))]
fn flush_composition() -> bool {
    false
}

#[cfg(windows)]
fn move_hwnd_to(raw: isize, x: i32, y: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

#[cfg(not(windows))]
fn move_hwnd_to(_raw: isize, _x: i32, _y: i32) {}

// ===== 应用内提示条（GPUI） =====
//
// 对齐 Windows 11 通知卡：右下角、跟随光标所在屏、不抢焦点、进/出带位移 + 淡入。
// Slint 那份（ui/toast.slint）只留作 --toast-demo 的快照自检，正式路径不走它 ——
// 软件渲染器 + set_position 那一套在跨屏/高刷下都不如 GPUI 直接合成。

const TOAST_W: f32 = 360.0;
const TOAST_H: f32 = 96.0;
// 对齐 Win11 通知：约 220ms，ease-out 曲线。
const TOAST_ANIM: f32 = 0.22;
const TOAST_INNER_W: f32 = TOAST_W - 24.0;

/// 一条新的提示消息进来后，窗口该怎么处理。
///
/// 拆成纯函数是为了能单测：更新下载每 tick 都会发一条 `Show`，如果每条都
/// 「重置入场动画 + 重铺窗口」，用户看到的就是提示条在右下角反复弹起 / 一直闪
/// （2026-12-28 用户报的第二个问题）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToastPlan {
    /// 从没显示过（或正在退场）：播入场动画 + 重铺窗口
    Enter,
    /// 同一个进度提示续推：只换文字/进度，不动位置和动画
    InPlace,
    /// 已显示时被新内容替换：只换内容，不重播动画、不重铺
    Replace,
    /// 已显示但要换明暗/材质：换内容 + 重铺窗口（不重播动画）
    ReplaceAndRestyle,
}

/// 决定提示条窗口的处理方式（纯判定，逐组合单测）。
pub(crate) fn plan_toast(was_shown: bool, same_progress: bool, theme_changed: bool) -> ToastPlan {
    if !was_shown {
        ToastPlan::Enter
    } else if same_progress {
        if theme_changed {
            ToastPlan::ReplaceAndRestyle
        } else {
            ToastPlan::InPlace
        }
    } else if theme_changed {
        ToastPlan::ReplaceAndRestyle
    } else {
        ToastPlan::Replace
    }
}

struct Toast {
    title: String,
    body: String,
    progress: Option<f32>,
    is_error: bool,
    dark: bool,
    glass: bool,
    accent: u32,
    t: f32,
    started: std::time::Instant,
    leaving: bool,
    visible: bool,
    gen: u64,
    raw: isize,
    /// 自己那个窗的句柄：定时收起时拿不到 &Window，只能提前存。
    wh: AnyWindowHandle,
}

impl Toast {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<logic::ToastMsg>>>,
    ) -> Self {
        let handle = window.window_handle();
        // HWND 只在创建时拿一次：定位/藏窗是 Win32 调用，**必须在 GPUI 的
        // mutable App borrow 之外跑**，否则 SetWindowPos 同步重入 wndproc，
        // 直接 "RefCell already borrowed" 崩掉（主弹窗踩过同一个坑）。
        let raw = hwnd_raw(window).unwrap_or(0);
        cx.spawn(async move |this, cx| {
            loop {
                let wait_rx = rx.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let guard = wait_rx.lock().ok()?;
                        guard.recv().ok()
                    })
                    .await;
                let Some(msg) = msg else { break };
                let mut ops: Vec<ToastOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |toast, cx| match msg {
                        logic::ToastMsg::Show(req) => toast.apply(req, cx, &mut ops),
                        logic::ToastMsg::Hide => toast.begin_leave(cx),
                    })
                });
                // borrow 已释放：这时才碰 HWND。
                for op in ops {
                    match op {
                        ToastOp::Place { dark, glass } => place_toast(raw, dark, glass),
                    }
                }
            }
        })
        .detach();
        Self {
            title: String::new(),
            body: String::new(),
            progress: None,
            is_error: false,
            dark: true,
            glass: false,
            accent: 0x139493,
            t: 0.0,
            started: std::time::Instant::now(),
            leaving: false,
            visible: false,
            gen: 0,
            raw,
            wh: handle,
        }
    }

    fn apply(&mut self, req: logic::ToastReq, cx: &mut Context<Self>, ops: &mut Vec<ToastOp>) {
        // 先把「这一条属于什么情况」判断出来，再改自身字段。
        // - `was_shown`：提示条正稳定显示（既没隐藏也没在退场）
        // - `same_progress`：同一个带进度的提示在续推（更新下载每 tick 来一条）
        // - `theme_changed`：明暗/材质变了，窗口必须重铺亚克力
        let was_shown = self.visible && !self.leaving;
        let same_progress = was_shown && self.progress.is_some() && req.progress.is_some();
        let theme_changed = self.dark != req.dark || self.glass != req.glass;
        let plan = plan_toast(was_shown, same_progress, theme_changed);

        self.title = req.title;
        self.body = req.body;
        self.progress = req.progress;
        self.is_error = req.is_error;
        self.dark = req.dark;
        self.glass = req.glass;
        self.accent = req.accent;
        self.gen = self.gen.wrapping_add(1);
        self.leaving = false;
        self.visible = true;

        if same_progress {
            // 原地续推：不动 `t` / `started`（否则入场动画每 tick 从头播一遍，
            // 视觉上就是提示条在右下角一直闪），也不重铺窗口（每次重铺都会
            // SetWindowPos + ShowWindow + 重设亚克力，看起来像反复弹起）。
            match plan {
                ToastPlan::ReplaceAndRestyle => ops.push(ToastOp::Place {
                    dark: self.dark,
                    glass: self.glass,
                }),
                _ => {}
            }
            cx.notify();
            return;
        }

        // 新提示：只有窗口本来没显示（或正在退场）才重播入场动画并重铺窗口；
        // 已稳定显示时替换内容即可，避免同一个位置反复「弹」。
        match plan {
            ToastPlan::Enter => {
                self.t = 0.0;
                self.started = std::time::Instant::now();
                ops.push(ToastOp::Place {
                    dark: self.dark,
                    glass: self.glass,
                });
            }
            ToastPlan::ReplaceAndRestyle => ops.push(ToastOp::Place {
                dark: self.dark,
                glass: self.glass,
            }),
            ToastPlan::InPlace | ToastPlan::Replace => {}
        }
        cx.notify();

        // 普通提示 4.2s 自动收起；带进度的由逻辑层显式 Hide。
        if self.progress.is_none() {
            let gen = self.gen;
            let raw = self.raw;
            let handle = self.wh;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(4200))
                    .await;
                let won = cx
                    .update_window(handle, |_, _window, cx| {
                        this.update(cx, |toast, cx| {
                            if toast.gen != gen {
                                return false;
                            }
                            toast.begin_leave(cx);
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if won {
                    // 逻辑层的 Hide 会立刻藏窗；自动收起没有那一步，这里补。
                    // 等退场动画走完再藏，避免最后一帧生硬消失。
                    cx.background_executor()
                        .timer(Duration::from_millis((TOAST_ANIM * 1000.0) as u64 + 20))
                        .await;
                    hide_toast(raw);
                }
            })
            .detach();
            let _ = handle;
        }
    }

    fn begin_leave(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.leaving {
            return;
        }
        self.leaving = true;
        self.t = 1.0;
        self.started = std::time::Instant::now();
        cx.notify();
        // 退场动画结束后由调用方藏窗；Hide 消息这条路径同理。
        let gen = self.gen;
        let raw = self.raw;
        let handle = self.wh;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis((TOAST_ANIM * 1000.0) as u64 + 20))
                .await;
            let hide = cx
                .update_window(handle, |_, _window, cx| {
                    this.update(cx, |toast, cx| {
                        if toast.gen == gen && toast.leaving {
                            toast.visible = false;
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                })
                .unwrap_or(false);
            if hide {
                hide_toast(raw);
            }
        })
        .detach();
    }
}

enum ToastOp {
    Place { dark: bool, glass: bool },
}impl Render for Toast {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        {
            let el = self.started.elapsed().as_secs_f32() / TOAST_ANIM;
            let p = el.clamp(0.0, 1.0);
            // ease-out cubic：系统通知就是「快起慢收」，线性会显得生硬。
            let eased = 1.0 - (1.0 - p).powi(3);
            self.t = if self.leaving { 1.0 - eased } else { eased };
            if el < 1.0 {
                window.request_animation_frame();
            }
        }
        let pal = Pal::new(self.dark, "Off", self.accent, self.glass);
        let dot = if self.is_error { 0xE11D48 } else { pal.mode };
        // 半透明卡面跟主弹窗同一套密度：底下是统一窗口亚克力，别再给提示条加厚罩一层。
        let card_a: u8 = if pal.glass {
            if pal.dark { 0x5A } else { 0x48 }
        } else if pal.dark {
            0x78
        } else {
            0x62
        };
        let card = if self.dark { 0x1A1D22 } else { 0xFCFDFE };
        let edge = if self.dark { 0x3C4046 } else { 0xE2E6EA };
        // 入场：从下方 10px 升上来 + 淡入；出场反过来。
        let lift = (1.0 - self.t) * 16.0;
        let body = self.body.clone();
        let title = self.title.clone();
        let progress = self.progress;
        let this = cx.entity();
        div()
            .size_full()
            .flex()
            .items_end()
            .justify_end()
            // 点一下即收起（对齐系统通知：点卡片就消失，不等超时）。
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                this.update(cx, |toast, cx| toast.begin_leave(cx));
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(TOAST_W))
                    .h(px(TOAST_H))
                    .mb(px(lift))
                    .opacity(self.t)
                    .rounded(px(8.))
                    .bg(rgba_hex(card, card_a))
                    .border_1()
                    .border_color(paint(edge))
                    .overflow_hidden()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded(px(4.))
                                    .bg(paint(dot)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(paint(pal.muted))
                                    .child("clipx"),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(paint(pal.muted))
                                    .child(t("现在")),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(paint(if self.is_error { 0xE11D48 } else { pal.text }))
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(paint(pal.secondary))
                            .max_h(px(32.))
                            .overflow_hidden()
                            .child(body),
                    )
                    .when(progress.is_some(), |this| {
                        let p = progress.unwrap_or(0.0).clamp(0.0, 1.0);
                        this.child(
                            div()
                                .mt(px(8.))
                                .w_full()
                                .h(px(3.))
                                .rounded(px(1.5))
                                .bg(rgba_hex(dot, 0x33))
                                .child(
                                    div()
                                        .h_full()
                                        .w(px(TOAST_INNER_W * p))
                                        .rounded(px(1.5))
                                        .bg(paint(dot)),
                                ),
                        )
                    }),
            )
    }
}

#[cfg(windows)]
fn place_toast(raw: isize, dark: bool, glass: bool) {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW,
        SetWindowPos, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOSIZE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    // 跟随光标所在屏（= 用户刚呼出剪贴板的那块屏）。
    let ((l, t, r, b), (sx, sy)) = crate::win_popup::monitor_work_and_dpi(pt.x, pt.y);
    let pw = (TOAST_W as f64 * sx).round() as i32;
    let ph = (TOAST_H as f64 * sy).round() as i32;
    const MARGIN: i32 = 16;
    let x = (r - pw - MARGIN).max(l);
    let y = (b - ph - MARGIN).max(t);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32) // WS_CAPTION
            | (0x0004_0000i32) // WS_THICKFRAME
            | (0x0008_0000i32) // WS_SYSMENU
            | (0x0002_0000i32) // WS_MINIMIZEBOX
            | (0x0001_0000i32); // WS_MAXIMIZEBOX
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
        // 只挪位置：尺寸必须交给 resize_hwnd（它按目标屏 DPI 换算物理尺寸）。
        // 自己带尺寸调 SetWindowPos 会被 GPUI 的 wndproc 按旧 scale 改掉（实测 360→180）。
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOSIZE,
        );
    }
    crate::win_popup::resize_hwnd(raw, TOAST_W, TOAST_H);
    // 亚克力：全局统一入口。隐藏/Show 会冲掉合成属性，每次弹出都重铺。
    apply_window_acrylic(raw, dark, glass);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
    }
}

#[cfg(windows)]
fn hide_toast(raw: isize) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut std::ffi::c_void), SW_HIDE);
    }
}

#[cfg(target_os = "macos")]
fn place_toast(raw: isize, _dark: bool, _glass: bool) {
    crate::mac_win::place_toast(raw, TOAST_W, TOAST_H);
}

#[cfg(target_os = "macos")]
fn hide_toast(raw: isize) {
    crate::mac_win::hide(raw);
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn place_toast(_raw: isize, _dark: bool, _glass: bool) {}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn hide_toast(_raw: isize) {}

#[cfg(test)]
mod toast_plan_tests {
    // 不用 `use super::*`：本模块的父级 `use gpui::*` 会把 gpui 的 `test`
    // 属性宏带进作用域，`#[test]` 会解析成它并无限展开（recursion limit）。
    use super::{plan_toast, ToastPlan};

    /// 更新下载每 tick 一条 `Show`：真机上是「提示条一直闪 / 反复弹起」，
    /// 这里把这几种组合固化成契约。
    #[test]
    fn toast_plan_keeps_progress_updates_in_place() {
        // 从没显示 → 入场（只有这一次播动画 + 重铺窗口）
        assert_eq!(plan_toast(false, false, false), ToastPlan::Enter);
        assert_eq!(plan_toast(false, false, true), ToastPlan::Enter);
        // 正在显示的进度条续推 → 原地改文字，不动动画、不重铺
        assert_eq!(plan_toast(true, true, false), ToastPlan::InPlace);
        // 明暗/材质变了才重铺（亚克力必须重设），但**不**重播入场
        assert_eq!(plan_toast(true, true, true), ToastPlan::ReplaceAndRestyle);
        // 已显示时换成别的提示 → 只换内容，不重播
        assert_eq!(plan_toast(true, false, false), ToastPlan::Replace);
    }

    /// 退场中来的新提示要重新入场（`was_shown` 为 false 的那一支）。
    #[test]
    fn leaving_toast_reenters() {
        assert_eq!(plan_toast(false, false, false), ToastPlan::Enter);
    }
}
