//! 桌面悬浮队列环：逻辑层 → GPUI 悬浮窗的消息通道（不依赖 UI 框架）。
//!
//! 设计基线：OpenDesign「桌面悬浮图标 · 队列环」。三种模式：
//! - Normal：普通总览，环心显示最新一条、细环呼吸、无数字徽标；
//! - FIFO / LIFO：队列环，环心显示下一个待粘贴条目、进度弧 + 数字徽标。
//!
//! 位置由 GPUI 侧拖动结束后回投 `AppEvt::FloatBallMoved` 落盘；坐标口径随平台：
//! Windows 为物理像素（球本体左上角），macOS 为 AppKit 顶边左角。

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};

use clipx_core::{EntryKind, EntryMeta};
use clipx_store::Store;

use crate::i18n::t;

/// 设计稿基准：`--sz`（42/64/96）÷ 4 得 em，widget 直径 4.3em。
pub const BALL_SIZE_SM: f32 = 45.15;
pub const BALL_SIZE_MD: f32 = 68.8;
pub const BALL_SIZE_LG: f32 = 103.2;

/// 透明承载窗逻辑尺寸：给上方悬停胶囊、阴影、右下徽标留足绘制空间。
/// 球在窗内固定靠右、距顶 88；透明区由 Windows 命中测试放行。
pub const BALLOON_W: f32 = 300.0;
pub const BALLOON_H: f32 = 236.0;
pub const BALLOON_RIGHT_INSET: f32 = 28.0;
/// 球顶到窗口顶的逻辑留白：需容纳悬停预览卡（图片缩略图/多文件约 83 高 + 12 间隙）。
pub const BALLOON_TOP_INSET: f32 = 104.0;
/// 悬停胶囊宽/高（设计：min 150 / max 226，实测一行摘要时约 50 高）。
pub const CAPSULE_MAX_W: f32 = 226.0;
pub const CAPSULE_GAP: f32 = 12.0;
/// 悬浮球右键菜单（绘制在 300×236 承载窗左侧透明区；打开时命中测试把它纳入响应区）。
pub const BALL_MENU_W: f32 = 158.0;
pub const BALL_MENU_H: f32 = 219.0;
/// 菜单与球体之间的逻辑间隙。
pub const BALL_MENU_GAP: f32 = 6.0;

/// 按下到抬起允许的手抖位移（逻辑像素，按所在屏 DPI 换算成物理像素）。
/// 旧版固定 3 物理像素：在 200% 屏上只有 1.5 逻辑像素，正常单击轻微抖动就会被判成拖动，
/// 表现为「点不出剪贴板、每次都在移动」。
pub const CLICK_SLOP_DIP: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BallMode {
    #[default]
    Normal,
    Fifo,
    Lifo,
}

impl BallMode {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "Fifo" => Self::Fifo,
            "Lifo" => Self::Lifo,
            _ => Self::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => t("普通"),
            Self::Fifo => "FIFO",
            Self::Lifo => "LIFO",
        }
    }

    /// 模式主色：与主面板底栏粘贴模式严格同源——普通取主题 accent、
    /// FIFO 蓝 `#2563EB`、LIFO 琥珀 `#CA8A04`（见 `gpui_popup::Pal::new`）。
    pub fn color(self, accent: u32) -> u32 {
        match self {
            Self::Normal => accent & 0x00FF_FFFF,
            Self::Fifo => 0x2563eb,
            Self::Lifo => 0xca8a04,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BallSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl BallSize {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "Small" => Self::Small,
            "Large" => Self::Large,
            _ => Self::Medium,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => t("小"),
            Self::Medium => t("标准"),
            Self::Large => t("大"),
        }
    }

    /// 球逻辑直径（= 4.3em）。设计稿：sm 42/4*4.3、md 64/4*4.3、lg 96/4*4.3。
    pub fn diameter(self) -> f32 {
        match self {
            Self::Small => BALL_SIZE_SM,
            Self::Medium => BALL_SIZE_MD,
            Self::Large => BALL_SIZE_LG,
        }
    }

    /// em 基准字号（总设计里 1em = sz/4 px，尺寸档决定环内所有比例）。
    pub fn em(self) -> f32 {
        self.diameter() / 4.3
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BallKind {
    #[default]
    Empty,
    Text,
    Code,
    Image,
    Link,
    Color,
    File,
}

impl BallKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => t("内容"),
            Self::Text => t("文本"),
            Self::Code => t("代码"),
            Self::Image => t("图片"),
            Self::Link => t("链接"),
            Self::Color => t("颜色"),
            Self::File => t("文件"),
        }
    }

    /// OpenDesign 线性图标名（`icons.js` 同名）。
    pub fn icon(self) -> &'static str {
        match self {
            Self::Empty => "clipboard",
            Self::Text => "text",
            Self::Code => "code",
            Self::Image => "image",
            Self::Link => "link",
            Self::Color => "swatch",
            Self::File => "file",
        }
    }
}

/// 环心当前条目（已按展示语义提炼，避免 UI 侧再碰库）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BallHead {
    /// 稳定身份：同一条目不重复触发换头动画。
    pub token: String,
    pub kind: BallKind,
    /// 清理后的标题/摘要（悬停预览卡展示图片尺寸、文件名或最多两行摘要）。
    pub title: String,
    /// 文本条目的环心两行片段（已清理、限长）。
    pub snippet: String,
    /// 链接条目的主域名（设计 `domainOf`：去掉 www 后取首段）。
    pub domain: String,
    /// 文件条目的扩展名徽章（大写；无扩展名 = FILE）。
    pub ext: String,
    /// 颜色条目的 RGB（0xRRGGBB）。
    pub color: u32,
    /// 图片缩略图 PNG 字节；缺失时退回类型图标。
    pub thumb: Option<Arc<[u8]>>,
    /// 缩略图像素尺寸（保持原图宽高比），供悬停预览按比例展示。
    pub thumb_w: u32,
    pub thumb_h: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FloatBallFrame {
    pub show: bool,
    pub dark: bool,
    /// 主题强调色（保留旧字段；队列环按模式色绘制）。
    pub accent: u32,
    /// 球本体左上角（物理像素；macOS 为顶边左角）。
    pub pos: Option<(i32, i32)>,
    pub size: BallSize,
    pub mode: BallMode,
    /// Normal = 历史总条数；FIFO/LIFO = 待粘贴队列条数。
    pub count: usize,
    pub head: Option<BallHead>,
    /// 设置：环心显示内容预览（默认 false = 只展示粘贴类型；悬停胶囊始终展示当前内容预览）。
    pub show_preview: bool,
    /// 剪贴板主面板是否展开（对应设计 `.is-live` 外圈强调环）。
    pub popup_open: bool,
    /// 双击判定阈值（毫秒；列表与悬浮球共用同一配置）。
    pub double_click_ms: u64,
    /// 动画触发序号：变化即重播；内容重复帧不会因 PartialEq 被吞掉。
    pub pulse_seq: u64,
    pub pulse_in: bool,
    pub swap_seq: u64,
    pub swap_from_bottom: bool,
    pub nod_seq: u64,
    pub bump_seq: u64,
}

impl Default for FloatBallFrame {
    fn default() -> Self {
        Self {
            show: false,
            dark: true,
            accent: 0x139493,
            pos: None,
            size: BallSize::Medium,
            mode: BallMode::Normal,
            count: 0,
            head: None,
            show_preview: false,
            popup_open: false,
            double_click_ms: crate::settings::DEFAULT_DOUBLE_CLICK_MS as u64,
            pulse_seq: 0,
            pulse_in: false,
            swap_seq: 0,
            swap_from_bottom: false,
            nod_seq: 0,
            bump_seq: 0,
        }
    }
}

/// 触发悬浮环动画的语义动作（其余刷新走 None，仅按头/模式变化自动补换头）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BallMotion {
    #[default]
    None,
    /// 新复制：外扩涟漪 + 徽标弹跳；头变化时自上换头。
    Copy,
    /// 粘贴：内收涟漪；普通模式点头，队列模式自下换头 + 徽标变化。
    Paste,
    /// 清空历史 / 清空队列：内收涟漪 + 徽标弹跳。
    Clear,
}

static TX: OnceLock<Sender<FloatBallFrame>> = OnceLock::new();
/// 最近一帧：GPUI 窗还没建好时逻辑层就可能发布（启动初始态），装上通道后补发。
static LAST: Mutex<Option<FloatBallFrame>> = Mutex::new(None);

pub fn install_sender(tx: Sender<FloatBallFrame>) -> bool {
    let ok = TX.set(tx).is_ok();
    let last = LAST.lock().ok().and_then(|g| g.clone());
    if let (Some(frame), Some(tx)) = (last, TX.get()) {
        if tx.send(frame).is_err() {
            eprintln!("悬浮球：补发初始帧失败（窗口通道已关闭）");
        }
    }
    ok
}

pub fn last_frame() -> Option<FloatBallFrame> {
    LAST.lock().ok().and_then(|g| g.clone())
}

pub fn publish(frame: FloatBallFrame) {
    match LAST.lock() {
        Ok(mut g) => {
            if g.as_ref() == Some(&frame) {
                return;
            }
            *g = Some(frame.clone());
        }
        Err(_) => eprintln!("悬浮球：状态锁中毒，仍尝试直接发送"),
    }
    if let Some(tx) = TX.get() {
        if tx.send(frame).is_err() {
            eprintln!("悬浮球：发送失败（窗口通道已关闭）");
        }
    }
}

/// 由设置算出基础一帧（尚不含真实条目/队列数据；逻辑层随后补齐）。
pub fn frame_of(s: &crate::settings::Settings, dark: bool) -> FloatBallFrame {
    FloatBallFrame {
        show: s.floating_ball_enabled,
        dark,
        accent: crate::settings::parse_accent_hex(&s.ui_accent),
        pos: s.floating_ball_x.zip(s.floating_ball_y),
        size: BallSize::from_setting(&s.floating_ball_size),
        mode: BallMode::from_setting(&s.batch_mode),
        show_preview: s.floating_ball_show_preview,
        double_click_ms: s.double_click_interval_ms(),
        ..Default::default()
    }
}

pub fn ball_diameter(s: &crate::settings::Settings) -> f32 {
    BallSize::from_setting(&s.floating_ball_size).diameter()
}

/// 两次点击间隔是否落在配置的双击阈值内（毫秒）。
pub fn double_click_within(elapsed: std::time::Duration, threshold_ms: u64) -> bool {
    elapsed <= std::time::Duration::from_millis(threshold_ms.max(1))
}

/// 悬浮球拖动时，剪贴板主弹窗保持与球的相对位置一起平移。
pub fn popup_follow_pos(
    base_ball: (i32, i32),
    base_popup: (i32, i32),
    ball: (i32, i32),
) -> (i32, i32) {
    (
        base_popup.0 + (ball.0 - base_ball.0),
        base_popup.1 + (ball.1 - base_ball.1),
    )
}

/// 跟随时把弹窗左上角钳在工作区内，避免拖到屏幕边缘后弹窗跑出可见范围。
pub fn clamp_popup_follow_pos(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    work: (i32, i32, i32, i32),
) -> (i32, i32) {
    let max_x = (work.2 - w).max(work.0);
    let max_y = (work.3 - h).max(work.1);
    (x.clamp(work.0, max_x), y.clamp(work.1, max_y))
}

/// 球在承载窗内的逻辑矩形 `(x, y, w, h)`。
pub fn ball_rect_in_window(size: BallSize) -> (f32, f32, f32, f32) {
    let d = size.diameter();
    (
        BALLOON_W - BALLOON_RIGHT_INSET - d,
        BALLOON_TOP_INSET,
        d,
        d,
    )
}

/// 右键菜单在承载窗内的逻辑矩形 `(x, y, w, h)`：始终在球左侧、垂直居中并钳在窗内。
/// 三种球尺寸下都不得与球体重叠，也不得超出 300×236 承载窗。
pub fn ball_menu_rect_in_window(size: BallSize) -> (f32, f32, f32, f32) {
    let (bx, by, d, _) = ball_rect_in_window(size);
    let x = (bx - BALL_MENU_GAP - BALL_MENU_W).max(4.0);
    let centered = by + d / 2.0 - BALL_MENU_H / 2.0;
    let y = centered.clamp(4.0, (BALLOON_H - BALL_MENU_H - 4.0).max(4.0));
    (x, y, BALL_MENU_W, BALL_MENU_H)
}

/// 像素内缩（物理像素）：给拖拽/点击/窗口落位换算。
pub fn logical_ball_inset(size: BallSize, sx: f64, sy: f64) -> (i32, i32) {
    let (x, y, _, _) = ball_rect_in_window(size);
    (
        (x as f64 * sx).round() as i32,
        (y as f64 * sy).round() as i32,
    )
}

/// 球与面板之间的留白（逻辑像素）。
pub const POPUP_GAP: f32 = 8.0;

/// 面板贴球落位的横坐标：球心在屏幕中线右侧 → 面板放球左边，否则放右边。
/// 全部入参同一坐标口径（物理像素或 pt），纵向由调用方对齐球顶并交给落位钳屏。
pub fn popup_x_beside_ball(ball_x: i32, ball_w: i32, popup_w: i32, mid_x: i32, gap: i32) -> i32 {
    if ball_x + ball_w / 2 > mid_x {
        ball_x - gap - popup_w
    } else {
        ball_x + ball_w + gap
    }
}

/// 点击容差（物理像素）：按所在屏缩放把 `CLICK_SLOP_DIP` 换算成物理像素，最小 3px。
pub fn click_slop_px(scale: f32) -> i32 {
    (CLICK_SLOP_DIP * scale.max(0.5)).round().max(3.0) as i32
}

/// 按下 → 抬起的位移是否仍算点击（缩放感知，点击判定必须用它）。
pub fn is_click_scaled(dx: i32, dy: i32, scale: f32) -> bool {
    let slop = click_slop_px(scale);
    dx.abs() <= slop && dy.abs() <= slop
}


/// 按下点相对球心的归一化抓取位置：`(cursor - ball_center) / 球物理直径`。
///
/// 跨不同 DPI 屏拖动时球物理直径会变（如 100% ↔ 200%），用比例而不是像素记录抓取点，
/// 球缩放后光标仍钉在球的同一点，不会突然跳半个球身。
pub fn grab_fraction(
    ball_x: i32,
    ball_y: i32,
    cursor_x: i32,
    cursor_y: i32,
    size: BallSize,
    scale_x: f32,
    scale_y: f32,
) -> (f32, f32) {
    let d = size.diameter();
    let dw = d * scale_x.max(0.1);
    let dh = d * scale_y.max(0.1);
    let cx = ball_x as f32 + dw * 0.5;
    let cy = ball_y as f32 + dh * 0.5;
    (
        (cursor_x as f32 - cx) / dw,
        (cursor_y as f32 - cy) / dh,
    )
}

/// 由光标位置 + 抓取比例反推球左上角（物理像素）。`scale_x/scale_y` 为光标所在屏 DPI 缩放。
pub fn drag_ball_origin(
    cursor_x: i32,
    cursor_y: i32,
    fx: f32,
    fy: f32,
    size: BallSize,
    scale_x: f32,
    scale_y: f32,
) -> (i32, i32) {
    let d = size.diameter();
    let dw = d * scale_x.max(0.1);
    let dh = d * scale_y.max(0.1);
    // 球心 = 光标 - 抓取偏移；左上角 = 球心 - 半径。
    let bx = cursor_x as f32 - fx * dw - dw * 0.5;
    let by = cursor_y as f32 - fy * dh - dh * 0.5;
    (bx.round() as i32, by.round() as i32)
}

// ---------------------------------------------------------------------------
// 条目 → 环心内容
// ---------------------------------------------------------------------------

fn chars_limited(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
    format!("{}…", &s[..end])
}

/// 对齐设计 `cleanText`：去零宽、压缩空白、剥掉行首编号/项目符号。
pub fn clean_ball_text(value: &str) -> String {
    let mut s: String = value
        .chars()
        .filter(|c| !matches!(*c, '\u{200B}'..='\u{200D}' | '\u{FEFF}'))
        .collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = s.trim_start();
    let mut cut = 0usize;
    let mut chars = trimmed.char_indices().peekable();
    // 开头的数字 + `.` / `、` / `)` 或项目符号：剥一轮（对齐 JS 单次 replace）。
    if let Some((_, c0)) = chars.peek().copied() {
        if c0.is_ascii_digit() {
            let mut idx = 0usize;
            let mut end_num = 0usize;
            while let Some((i, c)) = chars.peek().copied() {
                if c.is_ascii_digit() {
                    end_num = i + c.len_utf8();
                    chars.next();
                } else {
                    idx = i;
                    break;
                }
            }
            if chars.peek().is_some() {
                let (i, c) = chars.peek().copied().unwrap();
                if matches!(c, '.' | '、' | ')') {
                    let after = trimmed[i + c.len_utf8()..].trim_start();
                    cut = trimmed.len() - after.len();
                } else {
                    let _ = (idx, end_num);
                }
            }
        } else if matches!(c0, '•' | '·' | '-' | '–' | '—') {
            let after = trimmed[c0.len_utf8()..].trim_start();
            cut = trimmed.len() - after.len();
        }
    }
    let s = trimmed[cut..].trim();
    s.to_string()
}

fn strip_scheme(raw: &str) -> &str {
    if let Some(pos) = raw.find("://") {
        let prefix = &raw[..pos];
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_alphabetic()) {
            return &raw[pos + 3..];
        }
    }
    raw
}

/// 对齐设计 `domainOf`：去掉协议、路径、userinfo、www 与端口，取主机名首段。
pub fn domain_of(raw: &str) -> String {
    let s = raw.trim();
    let after_scheme = strip_scheme(s);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("");
    let host_port = authority;
    let host = if host_port.starts_with('[') {
        host_port
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = if host.len() >= 4 && host[..4].eq_ignore_ascii_case("www.") {
        &host[4..]
    } else {
        host
    };
    let host = host.trim_end_matches('.');
    let first = host.split('.').next().unwrap_or("").trim();
    if first.is_empty() {
        t("链接").to_string()
    } else {
        first.to_string()
    }
}

/// 从 `preview`/标题里抽扩展名（设计 `extOf`，兼容多文件 `a.pptx, b.pdf`）。
pub fn ext_of(text: &str) -> String {
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b != b'.' {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && j - (i + 1) < 6 && bytes[j].is_ascii_alphanumeric() {
            j += 1;
        }
        let len = j - (i + 1);
        if len == 0 {
            continue;
        }
        let boundary = j >= bytes.len()
            || matches!(
                bytes[j],
                b'?' | b'#' | b',' | b';' | b')' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'
            );
        if boundary {
            let ext: String = text[i + 1..j].to_ascii_uppercase();
            if !ext.is_empty() {
                return ext;
            }
        }
    }
    "FILE".to_string()
}

/// 由历史条目生成环心展示内容；图片顺带取 64px 缩略图。
pub fn head_from_meta(meta: &EntryMeta, store: &Store) -> BallHead {
    let mut head = BallHead {
        token: format!("db:{}", meta.id),
        ..Default::default()
    };
    let raw_preview = chars_limited(&meta.preview, 400);
    match meta.kind {
        EntryKind::Image => {
            head.kind = BallKind::Image;
            head.title = chars_limited(&clean_ball_text(&raw_preview), 80);
            if head.title.is_empty() {
                head.title = t("图片").to_string();
            }
            if let Some(t) = store.get_thumb(meta.id) {
                if !t.blob.is_empty() {
                    head.thumb = Some(Arc::<[u8]>::from(t.blob));
                    head.thumb_w = t.w;
                    head.thumb_h = t.h;
                }
            }
        }
        EntryKind::Files => {
            head.kind = BallKind::File;
            let names = clipx_core::files_list_parts(&raw_preview).0;
            let clean = clean_ball_text(&names);
            head.title = chars_limited(&clean, 80);
            head.ext = ext_of(&clean);
        }
        EntryKind::Text | EntryKind::RichText => {
            let clean = clean_ball_text(&raw_preview);
            head.title = chars_limited(&clean, 80);
            if let Some((rgb, hex)) = crate::logic::parse_clipboard_color(&raw_preview) {
                head.kind = BallKind::Color;
                head.color = rgb;
                head.title = hex;
            } else if crate::logic::looks_like_link(&raw_preview) {
                head.kind = BallKind::Link;
                head.domain = domain_of(&raw_preview);
            } else if crate::logic::looks_like_code(&raw_preview) {
                head.kind = BallKind::Code;
            } else {
                head.kind = BallKind::Text;
                head.snippet = if clean.is_empty() {
                    t("（空文本）").to_string()
                } else {
                    chars_limited(&clean, 120)
                };
            }
        }
    }
    head
}

/// 把当前数据与上一帧合成最终帧：保留动画序号，并按动作推进脉冲/换头/徽标。
pub fn compose(
    mut next: FloatBallFrame,
    motion: BallMotion,
    prev: Option<&FloatBallFrame>,
) -> FloatBallFrame {
    let Some(p) = prev else {
        return next;
    };
    next.pulse_seq = p.pulse_seq;
    next.pulse_in = p.pulse_in;
    next.swap_seq = p.swap_seq;
    next.swap_from_bottom = p.swap_from_bottom;
    next.nod_seq = p.nod_seq;
    next.bump_seq = p.bump_seq;

    let was_shown = p.show && p.head.is_some();
    let now_shown = next.show;
    let head_changed = p.head.as_ref().map(|h| &h.token) != next.head.as_ref().map(|h| &h.token);
    if !was_shown || !now_shown {
        // 首次出现/从隐藏恢复：直接呈现终态，不放入场动画。
        return next;
    }
    match motion {
        BallMotion::Copy => {
            next.pulse_seq = p.pulse_seq.wrapping_add(1);
            next.pulse_in = false;
            next.bump_seq = p.bump_seq.wrapping_add(1);
            if head_changed {
                next.swap_seq = p.swap_seq.wrapping_add(1);
                next.swap_from_bottom = false;
            }
        }
        BallMotion::Paste => {
            next.pulse_seq = p.pulse_seq.wrapping_add(1);
            next.pulse_in = true;
            // 以粘贴前的模式判定：普通列表直接粘贴是点头；队列出队才是徽标跳动 + 换头。
            if p.mode == BallMode::Normal {
                next.nod_seq = p.nod_seq.wrapping_add(1);
            } else {
                next.bump_seq = p.bump_seq.wrapping_add(1);
                next.swap_seq = p.swap_seq.wrapping_add(1);
                next.swap_from_bottom = true;
            }
        }
        BallMotion::Clear => {
            next.pulse_seq = p.pulse_seq.wrapping_add(1);
            next.pulse_in = true;
            next.bump_seq = p.bump_seq.wrapping_add(1);
        }
        BallMotion::None => {
            if head_changed {
                next.swap_seq = p.swap_seq.wrapping_add(1);
                next.swap_from_bottom = false;
            }
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_vs_drag_threshold_scales_with_dpi() {
        // 100% 屏：4 物理像素容差。
        assert!(is_click_scaled(0, 0, 1.0));
        assert!(is_click_scaled(4, -4, 1.0));
        assert!(!is_click_scaled(5, 0, 1.0));
        // 200% 屏：容差 8 物理像素（仍是 4 逻辑像素），轻微手抖不再误判拖动。
        assert!(is_click_scaled(6, -6, 2.0));
        assert!(is_click_scaled(8, 0, 2.0));
        assert!(!is_click_scaled(9, 0, 2.0));
        assert!(!is_click_scaled(0, -20, 2.0));
    }

    #[test]
    fn drag_keeps_cursor_on_same_ball_point_across_dpi() {
        let size = BallSize::Medium;
        let d = size.diameter();
        let (bx0, by0) = (100, 200);
        // 在 100% 屏按下距球心右下 0.25 球径的位置。
        let (cx0, cy0) = (
            (bx0 as f32 + d * 0.75).round() as i32,
            (by0 as f32 + d * 0.25).round() as i32,
        );
        let (fx, fy) = grab_fraction(bx0, by0, cx0, cy0, size, 1.0, 1.0);
        assert!((fx - 0.25).abs() < 0.01);
        assert!((fy + 0.25).abs() < 0.01);
        // 回到原屏原位置应还原球左上角。
        let (bx, by) = drag_ball_origin(cx0, cy0, fx, fy, size, 1.0, 1.0);
        assert_eq!((bx, by), (bx0, by0));
        // 拖到 200% 屏（球物理直径翻倍）：同一光标像素仍钉在球的同一相对点。
        let (cx1, cy1) = (1000, 800);
        let (bx1, by1) = drag_ball_origin(cx1, cy1, fx, fy, size, 2.0, 2.0);
        let d2 = d * 2.0;
        let center = (bx1 as f32 + d2 / 2.0, by1 as f32 + d2 / 2.0);
        assert!((cx1 as f32 - center.0 - fx * d2).abs() < 1.0);
        assert!((cy1 as f32 - center.1 - fy * d2).abs() < 1.0);
    }

    #[test]
    fn popup_goes_to_the_roomier_side_of_ball() {
        // 屏宽 1600、中线 800；面板 420、球 44、留白 8。
        assert_eq!(popup_x_beside_ball(1500, 44, 420, 800, 8), 1500 - 8 - 420);
        assert_eq!(popup_x_beside_ball(100, 44, 420, 800, 8), 100 + 44 + 8);
    }

    #[test]
    fn popup_follows_ball_keeping_relative_offset_and_clamps_to_work_area() {
        let base_ball = (1000, 500);
        let base_popup = (500, 520);
        // 球右下拖 (120, -30)，弹窗同步平移，保持原相对位置。
        assert_eq!(
            popup_follow_pos(base_ball, base_popup, (1120, 470)),
            (620, 490)
        );
        // 拖到工作区边缘时，弹窗留在屏内。
        let work = (0, 0, 1920, 1080);
        assert_eq!(clamp_popup_follow_pos(-80, 1100, 420, 520, work), (0, 560));
        assert_eq!(clamp_popup_follow_pos(1800, 900, 420, 520, work), (1500, 560));
        // 弹窗比工作区还大时不 panic，贴左上角。
        assert_eq!(clamp_popup_follow_pos(10, 10, 3000, 2000, work), (0, 0));
    }

    #[test]
    fn double_click_threshold_accepts_boundary_and_rejects_beyond() {
        let d = std::time::Duration::from_millis;
        assert!(double_click_within(d(0), 500));
        assert!(double_click_within(d(500), 500));
        assert!(!double_click_within(d(501), 500));
        assert!(double_click_within(d(120), 150));
        assert!(!double_click_within(d(151), 150));
    }

    #[test]
    fn frame_follows_settings() {
        let mut s = crate::settings::Settings::default();
        let f = frame_of(&s, true);
        assert!(!f.show, "默认不显示悬浮球");
        assert_eq!(f.pos, None);
        assert_eq!(f.size, BallSize::Medium);
        assert_eq!(f.mode, BallMode::Normal);
        assert!(!f.show_preview, "默认环心展示粘贴类型，不开内容预览");
        s.floating_ball_enabled = true;
        s.floating_ball_x = Some(100);
        s.floating_ball_y = Some(200);
        s.floating_ball_size = "Large".to_string();
        s.batch_mode = "Fifo".to_string();
        s.floating_ball_show_preview = true;
        s.double_click_ms = 800;
        let f = frame_of(&s, false);
        assert!(f.show);
        assert_eq!(f.pos, Some((100, 200)));
        assert_eq!(f.size, BallSize::Large);
        assert_eq!(f.mode, BallMode::Fifo);
        assert!(f.show_preview);
        assert_eq!(f.double_click_ms, 800);
        // 只记了一个坐标（手改配置）：视为未记录，走默认位置。
        s.floating_ball_y = None;
        assert_eq!(frame_of(&s, false).pos, None);
    }

    #[test]
    fn mode_colors_match_paste_mode_palette() {
        assert_eq!(BallMode::Normal.color(0x139493), 0x139493);
        assert_eq!(BallMode::Fifo.color(0x139493), 0x2563eb);
        assert_eq!(BallMode::Lifo.color(0x139493), 0xca8a04);
    }

    #[test]
    fn clean_text_matches_design_rules() {
        assert_eq!(clean_ball_text("  1. hello\t world \u{200B}"), "hello world");
        assert_eq!(clean_ball_text("2、你好\n世界"), "你好 世界");
        assert_eq!(clean_ball_text("• 项目"), "项目");
        assert_eq!(clean_ball_text("— 无编号"), "无编号");
        assert_eq!(clean_ball_text("42 不加标点"), "42 不加标点");
    }

    #[test]
    fn domain_and_ext_follow_design() {
        assert_eq!(domain_of("https://www.fluent2.microsoft.design/x"), "fluent2");
        assert_eq!(domain_of("learn.microsoft.com/zh-cn"), "learn");
        assert_eq!(domain_of("http://user:pw@www.example.com:8080/a"), "example");
        assert_eq!(domain_of(""), "链接");
        assert_eq!(ext_of("2 个文件 · 报告.pptx, 附表.xlsx"), "PPTX");
        assert_eq!(ext_of("archive.tar.gz"), "GZ");
        assert_eq!(ext_of("无扩展名"), "FILE");
    }

    #[test]
    fn compose_advances_motion_sequences() {
        let mut a = FloatBallFrame {
            show: true,
            count: 1,
            head: Some(BallHead {
                token: "db:1".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut b = a.clone();
        b.head = Some(BallHead {
            token: "db:2".into(),
            ..Default::default()
        });
        b.count = 2;
        let c = compose(b.clone(), BallMotion::Copy, Some(&a));
        assert_eq!(c.pulse_seq, 1);
        assert!(!c.pulse_in);
        assert_eq!(c.bump_seq, 1);
        assert_eq!(c.swap_seq, 1);
        assert!(!c.swap_from_bottom);

        a.mode = BallMode::Fifo;
        b.mode = BallMode::Fifo;
        let c2 = compose(b.clone(), BallMotion::Paste, Some(&a));
        assert_eq!(c2.pulse_seq, 1);
        assert!(c2.pulse_in);
        assert_eq!(c2.swap_seq, 1);
        assert!(c2.swap_from_bottom);
        assert_eq!(c2.bump_seq, 1);

        let mut normal = a.clone();
        normal.mode = BallMode::Normal;
        let n = compose(b.clone(), BallMotion::Paste, Some(&normal));
        assert_eq!(n.nod_seq, 1);
        assert_eq!(n.swap_seq, 0);
    }

    #[test]
    fn ball_menu_rect_fits_and_never_covers_ball() {
        for size in [BallSize::Small, BallSize::Medium, BallSize::Large] {
            let (mx, my, mw, mh) = ball_menu_rect_in_window(size);
            let (bx, by, d, _) = ball_rect_in_window(size);
            assert!(mx >= 0.0 && my >= 0.0, "{size:?} menu out of window");
            assert!(mx + mw <= BALLOON_W && my + mh <= BALLOON_H, "{size:?} menu out of window");
            assert!(mx + mw <= bx - 4.0, "{size:?} menu overlaps ball");
            assert!(mx + mw >= bx - 8.0, "{size:?} menu too far from ball");
            let _ = (by, d);
        }
    }
}