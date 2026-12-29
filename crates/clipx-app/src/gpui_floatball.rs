//! 桌面悬浮队列环（GPUI）——按 OpenDesign「桌面悬浮图标 · 队列环」1:1 还原。
//!
//! 承载窗 300×236 透明无激活窗：球本体在窗内靠右下（`BALLOON_*`），上方留悬停胶囊、
//! 右下留数字徽标、四周留阴影。Windows 用子类化 WndProc 做圆圆命中：圆内响应，
//! 圆外透明区 `HTTRANSPARENT` 穿透到桌面/下层窗口。
//!
//! 不抢焦点：拖动不依赖抬起事件能否投递到本窗（mac 交给窗口服务器原生拖动后，GPUI 未必
//! 收得到 mouseUp）：按下后起 16ms 轮询，直到全局左键松开，再按窗口位移判「点击」还是
//! 「拖动结束」。动画全部用单调时钟 + 16ms tick（非激活窗上 `with_animation` 会冻住）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::float_ball::{
    BallHead, BallKind, BallMode, BallSize, FloatBallFrame, CAPSULE_GAP, CAPSULE_MAX_W,
};
use crate::gpui_popup::{hwnd_raw, paint, rgba_hex};
use crate::logic::AppEvt;
use crate::i18n::{f1, f2, t};

enum BallOp {
    Show {
        dark: bool,
        ball_x: i32,
        ball_y: i32,
        size: BallSize,
    },
    Hide,
}

#[derive(Clone, Copy)]
struct SwapAnim {
    start: Instant,
    from_bottom: bool,
}

/// 设计稿全局缓动 `cubic-bezier(.2, .8, .2, 1)`。
fn ease_design(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    // x(t) = 3(1-t)^2 t * .2 + 3(1-t)t^2 * .2 + t^3  (x1 == x2 == .2)
    // 化简：x(t) = .6 t (1 - t) + t^3
    let mut t = x;
    for _ in 0..6 {
        let xt = 0.6 * t * (1.0 - t) + t * t * t;
        let dx = 0.6 - 1.2 * t + 3.0 * t * t;
        if dx.abs() < 1e-4 {
            break;
        }
        t = (t - (xt - x) / dx).clamp(0.0, 1.0);
    }
    // y(t): y1 = .8, y2 = 1.0
    let mt = 1.0 - t;
    let y = 3.0 * mt * mt * t * 0.8 + 3.0 * mt * t * t + t * t * t;
    y.clamp(0.0, 1.0)
}

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    /// 毫秒；0 表示立即态。
    dur: f32,
}

impl Tween {
    fn at(v: f32) -> Self {
        Self {
            from: v,
            to: v,
            start: Instant::now(),
            dur: 0.0,
        }
    }

    fn new(from: f32, to: f32, start: Instant, dur_ms: f32) -> Self {
        Self {
            from,
            to,
            start,
            dur: dur_ms,
        }
    }

    fn value(&self, now: Instant) -> f32 {
        if self.dur <= 0.0 {
            return self.to;
        }
        let u = (now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 / self.dur)
            .clamp(0.0, 1.0);
        self.from + (self.to - self.from) * ease_design(u)
    }

    fn done(&self, now: Instant) -> bool {
        self.dur <= 0.0
            || now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 >= self.dur
    }

    fn retarget(&self, now: Instant, to: f32, dur_ms: f32) -> Self {
        if (self.to - to).abs() < 1e-4 {
            return *self;
        }
        Self {
            from: self.value(now),
            to,
            start: now,
            dur: dur_ms,
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix_hex(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

fn anim_elapsed_ms(start: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(start).as_secs_f32() * 1000.0
}

fn col(hex: u32, a: f32) -> Hsla {
    rgba_hex(hex, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

// ---------------------------------------------------------------------------
// 主题 token（对齐设计稿 :root / [data-theme="dark"]）
// ---------------------------------------------------------------------------

fn fg(dark: bool) -> u32 {
    if dark {
        0xeef2f6
    } else {
        0x14171b
    }
}
fn fg2(dark: bool) -> u32 {
    if dark {
        0xb7c1cb
    } else {
        0x49525c
    }
}
fn fg3(dark: bool) -> u32 {
    if dark {
        0x98a3ae
    } else {
        0x636d78
    }
}
fn bubble_ring(dark: bool) -> u32 {
    if dark {
        0x1a1f27
    } else {
        0xffffff
    }
}
fn ink_on_mode(_dark: bool) -> u32 {
    // 徽标底色是实心模式主色（蓝 / 琥珀），白字对比最清楚，也与主面板队列角标一致。
    0xffffff
}
fn mock_bg(dark: bool) -> u32 {
    if dark {
        0x151920
    } else {
        0xfcfdff
    }
}
fn widget_edge(dark: bool) -> (u32, f32) {
    if dark {
        (0xffffff, 0.15)
    } else {
        (0xffffff, 0.88)
    }
}
fn hair2(dark: bool) -> (u32, f32) {
    if dark {
        (0xffffff, 0.16)
    } else {
        (0x0f1928, 0.17)
    }
}
fn tile_bg(dark: bool) -> (u32, f32) {
    if dark {
        (0xffffff, 0.06)
    } else {
        (0x132030, 0.06)
    }
}
fn ring_track(dark: bool) -> (u32, f32) {
    if dark {
        (0xffffff, 0.12)
    } else {
        (0x0f1928, 0.10)
    }
}
fn mode_soft_a(dark: bool, m: BallMode) -> f32 {
    match (dark, m) {
        (true, _) => 0.14,
        (false, BallMode::Fifo) => 0.13,
        (false, _) => 0.12,
    }
}
fn mode_line_a(dark: bool, m: BallMode) -> f32 {
    match (dark, m) {
        (true, BallMode::Normal) => 0.30,
        (true, _) => 0.34,
        (false, BallMode::Normal) => 0.30,
        (false, _) => 0.32,
    }
}

fn font_ui() -> &'static str {
    if cfg!(target_os = "macos") {
        return ".SystemUIFont";
    }
    "Segoe UI"
}
fn font_mono() -> &'static str {
    if cfg!(target_os = "macos") {
        return "Menlo";
    }
    "Cascadia Mono"
}

// ---------------------------------------------------------------------------
// 图标（对齐 design assets/icons.js）
// ---------------------------------------------------------------------------

fn icon_body(name: &str) -> &'static str {
    match name {
        "clipboard" => r##"<rect x="8.2" y="4.2" width="7.6" height="3.4" rx="1"/><path d="M8.2 6.2H6.4A1.8 1.8 0 0 0 4.6 8v10.2A1.8 1.8 0 0 0 6.4 20h11.2a1.8 1.8 0 0 0 1.8-1.8V8a1.8 1.8 0 0 0-1.8-1.8H15.8"/><path d="M8.4 12.2h7.2M8.4 15.6h4.6"/>"##,
        "text" => r##"<path d="M5 6.5h14M5 11.5h10M5 16.5h7"/>"##,
        "image" => r##"<rect x="3.5" y="5" width="17" height="14" rx="2.4"/><circle cx="9" cy="10" r="1.6"/><path d="M4.6 17.6 9.8 12l3.1 3 2.4-2.2 4.1 4.3"/>"##,
        "link" => r##"<path d="M10.4 13.6a3.6 3.6 0 0 0 5.1 0l2.4-2.4a3.6 3.6 0 0 0-5.1-5.1L11.5 7.4"/><path d="M13.6 10.4a3.6 3.6 0 0 0-5.1 0L6.1 12.8a3.6 3.6 0 0 0 5.1 5.1l1.3-1.3"/>"##,
        "code" => r##"<path d="M9.2 8 5.2 12l4 4M14.8 8l4 4-4 4"/>"##,
        "swatch" => r##"<path d="M12 3.6a8.4 8.4 0 1 0 0 16.8c1.3 0 1.9-1 1.9-1.9 0-1.4-1.4-1.4-1.4-2.7 0-1 .8-1.7 1.8-1.7h1.4A4.4 4.4 0 0 0 20.4 9.7C20.4 6.2 16.6 3.6 12 3.6z"/><circle cx="8.4" cy="10.2" r="1.05" fill="currentColor" stroke="none"/><circle cx="12.2" cy="7.9" r="1.05" fill="currentColor" stroke="none"/><circle cx="8.2" cy="14.2" r="1.05" fill="currentColor" stroke="none"/>"##,
        "check" => r##"<path d="M5 12.5 9.5 17 19 7.5"/>"##,
        "file" => r##"<path d="M13.4 3.6H7.2A1.8 1.8 0 0 0 5.4 5.4v13.2a1.8 1.8 0 0 0 1.8 1.8h9.6a1.8 1.8 0 0 0 1.8-1.8V8.6z"/><path d="M13.4 3.6v5h5"/>"##,
        _ => "",
    }
}

fn icon_svg(name: &str, color: u32, alpha: f32) -> String {
    let hex = format!("#{color:06x}");
    let body = icon_body(name).replace("currentColor", &hex);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="{hex}" stroke-opacity="{alpha:.3}" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"##
    )
}

fn icon_el(name: &str, color: u32, alpha: f32, size_px: f32) -> AnyElement {
    // GPUI 的 svg().data(...) 是单色 alpha 蒙版：必须显式设置 text_color，否则根本不绘制。
    let data = icon_svg(name, color, 1.0);
    svg()
        .data(data.as_bytes())
        .w(px(size_px))
        .h(px(size_px))
        .text_color(col(color, alpha))
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 环体与胶囊绘制
// ---------------------------------------------------------------------------

// 静态球底（渐变 + 模式色柔光 + 描边 + 顶部内高光）与动态圆环全部由 GPUI canvas 矢量绘制。
// 不再光栅 PNG：GPUI 图片走线性采样，直通 alpha 的透明像素 RGB=0 会在球缘混出 1px 深灰毛边；
// 矢量路径由 GPU 直接抗锯齿，任意 DPI 下圆周都干净平滑、没有贴图采样抖动。

/// 整颗悬浮环的矢量绘制参数（球底 + 轨道/进度弧/外圈细轨/光点）。
#[derive(Clone, Copy)]
struct RingDraw {
    dark: bool,
    soft_a: f32,
    track_rgb: u32,
    track_a: f32,
    track_w: f32,
    arc_rgb: u32,
    arc_r: f32,
    arc_a: f32,
    extra_r: f32,
    extra_a: f32,
    head_deg: f32,
    head_a: f32,
    bubble_rgb: u32,
}

/// 悬浮环几何采用 64 单位圆坐标系（与球底 viewBox 内容一致）：1 单位 = 球直径 / 64。
fn circle_fill_path(cx: f32, cy: f32, r: f32) -> Option<Path<Pixels>> {
    if r <= 0.01 {
        return None;
    }
    let mut b = PathBuilder::fill();
    b.move_to(point(px(cx + r), px(cy)));
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        false,
        true,
        point(px(cx - r), px(cy)),
    );
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        false,
        true,
        point(px(cx + r), px(cy)),
    );
    b.close();
    b.build().ok()
}

fn ring_stroke_path(cx: f32, cy: f32, r: f32, width: f32) -> Option<Path<Pixels>> {
    if r <= 0.01 || width <= 0.01 {
        return None;
    }
    let mut b = PathBuilder::stroke(px(width));
    b.move_to(point(px(cx + r), px(cy)));
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        false,
        true,
        point(px(cx - r), px(cy)),
    );
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        false,
        true,
        point(px(cx + r), px(cy)),
    );
    b.close();
    b.build().ok()
}

/// 从正上方（12 点）顺时针走 `frac` 圈后的端点；`frac = 0` 为顶部。
fn arc_point(cx: f32, cy: f32, r: f32, frac: f32) -> (f32, f32) {
    let a = -std::f32::consts::FRAC_PI_2 + frac * std::f32::consts::TAU;
    (cx + r * a.cos(), cy + r * a.sin())
}

fn arc_stroke_path(cx: f32, cy: f32, r: f32, width: f32, frac: f32) -> Option<Path<Pixels>> {
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.001 || r <= 0.01 || width <= 0.01 {
        return None;
    }
    if frac >= 0.999 {
        return ring_stroke_path(cx, cy, r, width);
    }
    let (sx, sy) = arc_point(cx, cy, r, 0.0);
    let (ex, ey) = arc_point(cx, cy, r, frac);
    let mut b = PathBuilder::stroke(px(width));
    b.move_to(point(px(sx), px(sy)));
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        frac > 0.5,
        true,
        point(px(ex), px(ey)),
    );
    b.build().ok()
}

/// 画一段进度弧：默认 butt 端帽，再用同色圆点补齐两端圆帽（与 SVG `stroke-linecap=round` 一致）。
fn draw_arc(
    window: &mut Window,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    frac: f32,
    rgb: u32,
    alpha: f32,
) {
    if alpha <= 0.002 || frac <= 0.001 {
        return;
    }
    let color = col(rgb, alpha);
    if frac >= 0.999 {
        if let Some(p) = ring_stroke_path(cx, cy, r, width) {
            window.paint_path(p, color);
        }
        return;
    }
    if let Some(p) = arc_stroke_path(cx, cy, r, width, frac) {
        window.paint_path(p, color);
    }
    let cap_r = width * 0.5;
    for f in [0.0, frac] {
        let (px_, py_) = arc_point(cx, cy, r, f);
        if let Some(p) = circle_fill_path(px_, py_, cap_r) {
            window.paint_path(p, color);
        }
    }
}

fn arc_span_path(
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    a0_deg: f32,
    a1_deg: f32,
) -> Option<Path<Pixels>> {
    if r <= 0.01 || width <= 0.01 || (a1_deg - a0_deg).abs() <= 0.01 {
        return None;
    }
    let a0 = a0_deg.to_radians();
    let a1 = a1_deg.to_radians();
    let (sx, sy) = (cx + r * a0.cos(), cy + r * a0.sin());
    let (ex, ey) = (cx + r * a1.cos(), cy + r * a1.sin());
    let mut b = PathBuilder::stroke(px(width));
    b.move_to(point(px(sx), px(sy)));
    b.arc_to(
        point(px(r), px(r)),
        px(0.0),
        (a1_deg - a0_deg).abs() > 180.0,
        true,
        point(px(ex), px(ey)),
    );
    b.build().ok()
}

/// 画一段带圆帽的指定角度弧（用于球顶内高光）。角度约定：0° 正右、90° 正下（顺时针）。
fn draw_arc_span(
    window: &mut Window,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    a0_deg: f32,
    a1_deg: f32,
    rgb: u32,
    alpha: f32,
) {
    if alpha <= 0.002 {
        return;
    }
    let color = col(rgb, alpha);
    if let Some(p) = arc_span_path(cx, cy, r, width, a0_deg, a1_deg) {
        window.paint_path(p, color);
    }
    for a in [a0_deg, a1_deg] {
        let rad = a.to_radians();
        if let Some(p) = circle_fill_path(
            cx + r * rad.cos(),
            cy + r * rad.sin(),
            width * 0.5,
        ) {
            window.paint_path(p, color);
        }
    }
}

/// 玻璃球底：竖向渐变 + 左上模式色柔光 + 1px 内描边 + 顶部内高光，全部矢量路径绘制。
fn paint_ball_base(
    window: &mut Window,
    cx: f32,
    cy: f32,
    r: f32,
    dark: bool,
    mode_rgb: u32,
    soft_a: f32,
) {
    let (wa, wb) = if dark {
        (0x20252e, 0x0d1016)
    } else {
        (0xffffff, 0xf1f5f9)
    };
    let (wa_a, wb_a) = if dark { (0.94, 0.92) } else { (0.95, 0.86) };
    let Some(circle) = circle_fill_path(cx, cy, r) else {
        return;
    };
    window.paint_path(
        circle.clone(),
        linear_gradient(
            180.0,
            linear_color_stop(col(wa, wa_a), 0.0),
            linear_color_stop(col(wb, wb_a), 1.0),
        ),
    );
    // 近似原 SVG 径向柔光：左上角模式色淡入、向右下收敛到透明。
    window.paint_path(
        circle,
        linear_gradient(
            135.0,
            linear_color_stop(col(mode_rgb, soft_a), 0.0),
            linear_color_stop(col(mode_rgb, 0.0), 0.62),
        ),
    );
    let (edge_rgb, edge_a) = widget_edge(dark);
    if let Some(p) = ring_stroke_path(cx, cy, r - 0.5, 1.0) {
        window.paint_path(p, col(edge_rgb, edge_a));
    }
    let hi_a = if dark { 0.12 } else { 0.92 };
    draw_arc_span(
        window,
        cx,
        cy,
        r - 1.8,
        0.9,
        205.0,
        335.0,
        0xffffff,
        hi_a,
    );
}

fn paint_ring_layer(bounds: Bounds<Pixels>, ring: RingDraw, window: &mut Window) {
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let d = w.min(h);
    if d <= 1.0 {
        return;
    }
    let cx = bounds.origin.x.as_f32() + w * 0.5;
    let cy = bounds.origin.y.as_f32() + h * 0.5;
    paint_ball_base(
        window,
        cx,
        cy,
        d * 0.5,
        ring.dark,
        ring.arc_rgb,
        ring.soft_a,
    );
    let u = d / 64.0;
    let r_inner = 26.0 * u;
    if ring.track_a > 0.002 {
        if let Some(p) = ring_stroke_path(cx, cy, r_inner, ring.track_w * u) {
            window.paint_path(p, col(ring.track_rgb, ring.track_a));
        }
    }
    // 外圈细轨（>20 项）：仅在队列模式淡入，半径严格在球内（30.2u < 球半径 32u）。
    draw_arc(
        window,
        cx,
        cy,
        30.2 * u,
        1.6 * u,
        ring.extra_r,
        ring.arc_rgb,
        ring.extra_a,
    );
    // 主进度弧（20 项满量程）。
    draw_arc(
        window,
        cx,
        cy,
        r_inner,
        3.4 * u,
        ring.arc_r,
        ring.arc_rgb,
        ring.arc_a,
    );
    // 光点：白描边圆点（FIFO 跟弧走、LIFO 固定顶部）。
    if ring.head_a > 0.002 {
        let theta = (ring.head_deg - 90.0).to_radians();
        let hx = cx + r_inner * theta.cos();
        let hy = cy + r_inner * theta.sin();
        if let Some(p) = circle_fill_path(hx, hy, 3.3 * u) {
            window.paint_path(p, col(ring.bubble_rgb, ring.head_a));
        }
        if let Some(p) = circle_fill_path(hx, hy, 2.6 * u) {
            window.paint_path(p, col(ring.arc_rgb, ring.head_a));
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
    format!("{}…", &s[..end])
}

/// 悬停摘要的语义前缀：普通态提示「即将粘贴」，队列态提示「下一个」。
fn capsule_prefix(f: &FloatBallFrame) -> &'static str {
    if f.mode == BallMode::Normal {
        t("即将粘贴")
    } else {
        t("下一个")
    }
}

/// 图片条目的标题本来就是「图片 1752×965」，展示时去掉重复的类型词，只留尺寸。
fn image_caption(title: &str) -> String {
    let raw = title.trim();
    let rest = raw.strip_prefix("图片").map(str::trim).unwrap_or(raw);
    if rest.is_empty() {
        t("图片").to_string()
    } else {
        rest.to_string()
    }
}

/// 拆出多文件标题里的文件名列表与真实总数（`a.pptx, b.xlsx (+2)`）。
fn file_names(title: &str) -> (Vec<String>, usize) {
    let mut parts: Vec<String> = title
        .split(", ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let mut extra = 0usize;
    if let Some(last) = parts.last_mut() {
        if let Some(pos) = last.rfind(" (+") {
            if let Some(num) = last[pos + 2..]
                .strip_suffix(')')
                .and_then(|s| s.trim().parse::<usize>().ok())
            {
                extra = num;
                *last = last[..pos].trim().to_string();
            }
        }
    }
    let total = parts.len() + extra;
    (parts, total.max(1))
}

/// 近似字宽估算（只为定胶囊宽度；CJK 按 1em，西文按 0.56em，空格 0.32em）。
fn text_w(s: &str, font_px: f32) -> f32 {
    let mut units = 0.0f32;
    for c in s.chars() {
        if c.is_whitespace() {
            units += 0.32;
        } else if (c as u32) < 0x2e80 {
            if c == '·' || c == '…' {
                units += 0.42;
            } else if c.is_ascii_punctuation() {
                units += 0.42;
            } else {
                units += 0.56;
            }
        } else {
            units += 1.0;
        }
    }
    units * font_px
}

fn header_width(mode_name: &str, count: &str) -> f32 {
    6.0 + 6.0 + text_w(mode_name, 11.0) + 10.0 + text_w(count, 10.0)
}

/// 环心类型展示文案：文件取大写扩展名（最多 5 字符，无扩展名 = FILE），其余取类型名（图片/文本/…）。
fn center_type_label(head: &BallHead) -> String {
    if head.kind == BallKind::File {
        let ext: String = head
            .ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_uppercase()
            .chars()
            .take(5)
            .collect();
        if ext.is_empty() {
            "FILE".to_string()
        } else {
            ext
        }
    } else {
        head.kind.label().to_string()
    }
}

/// 环心类型文字的像素大小：文件扩展名用等宽粗体并按字符数收敛，避免长扩展名顶出球心。
fn center_type_fs(head: &BallHead, em_v: f32, normal_mix: f32, cs: f32) -> f32 {
    if head.kind == BallKind::File {
        let len = center_type_label(head).chars().count() as f32;
        let shrink = 1.0 + 0.10 * (len - 4.0).max(0.0);
        lerp(0.60, 0.68, normal_mix) * em_v * cs / shrink
    } else {
        lerp(0.54, 0.60, normal_mix) * em_v * cs
    }
}

/// 默认环心：只展示「即将粘贴的类型」——线性图标 + 类型名（图片/文本/代码/链接/颜色），
/// 文件展示扩展名（DOCX/PDF/…）。开启「环心显示内容预览」后才展示缩略图/摘要等具体内容。
fn center_type_content(
    head: &BallHead,
    em_v: f32,
    normal_mix: f32,
    cs: f32,
    dark: bool,
) -> AnyElement {
    let fg_c = fg(dark);
    let fg2_c = fg2(dark);
    if head.kind == BallKind::Empty {
        let sz = lerp(1.7, 2.0, normal_mix) * em_v * cs;
        return icon_el("clipboard", fg2_c, 1.0, sz);
    }
    let is_file = head.kind == BallKind::File;
    let label = center_type_label(head);
    let icon_sz = lerp(1.12, 1.52, normal_mix) * em_v * cs;
    let fs = center_type_fs(head, em_v, normal_mix, cs).max(7.0 * cs);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(0.14 * em_v * cs))
        .child(icon_el(head.kind.icon(), fg2_c, 0.95, icon_sz))
        .child(
            div()
                .font_family(if is_file { font_mono() } else { font_ui() })
                .text_size(px(fs))
                .font_weight(FontWeight(if is_file { 700.0 } else { 650.0 }))
                .line_height(px(fs))
                .text_color(paint(fg_c))
                .whitespace_nowrap()
                .child(label),
        )
        .into_any_element()
}

/// 环心图片缩略图直径（含换头/点头缩放 cs）。
fn center_image_diameter(em_v: f32, normal_mix: f32, cs: f32) -> f32 {
    lerp(1.8, 3.0, normal_mix) * em_v * cs
}

/// 环心预览容器尺寸。图片圆在普通态会放大到 3.0em，容器必须同步撑到至少同等边长，
/// 否则 flex 行会把子项按默认 flex-shrink 压成 2.55em×2.4em 的椭圆/直边；
/// 队列态仍保留原 2.3em×2.2em 槽位，避免模式标签位置跟着图片大小漂移。
fn center_preview_box(em_v: f32, normal_mix: f32, image: bool) -> (f32, f32) {
    let base_w = lerp(2.3, 2.55, normal_mix) * em_v;
    let base_h = lerp(2.2, 2.4, normal_mix) * em_v;
    if image {
        let sz = center_image_diameter(em_v, normal_mix, 1.0);
        (base_w.max(sz), base_h.max(sz))
    } else {
        (base_w, base_h)
    }
}

fn center_content(
    f: &FloatBallFrame,
    em_v: f32,
    pw: f32,
    cs: f32,
    normal_mix: f32,
    dark: bool,
    thumb: &Option<Arc<Image>>,
) -> AnyElement {
    let fg_c = fg(dark);
    let fg2_c = fg2(dark);
    let Some(head) = f.head.as_ref() else {
        let sz = lerp(1.78, 2.0, normal_mix) * em_v * cs;
        return icon_el("clipboard", fg2_c, 1.0, sz);
    };
    let icon_sz = lerp(1.78, 2.0, normal_mix) * em_v * cs;
    if !f.show_preview {
        return center_type_content(head, em_v, normal_mix, cs, dark);
    }
    let small = f.size == BallSize::Small;
    match head.kind {
        BallKind::Image => {
            if let Some(thumb_img) = thumb {
                // 普通态没有模式标签占位，图片圆撑满内圈（3.0em ≈ 44.6u，距环内沿约 2.8u），
                // 不再沿用旧的 2.2em 小圆浪费球心空间；队列态仍给下方模式标签留位。
                let sz = center_image_diameter(em_v, normal_mix, cs);
                let (tile_c, tile_a) = tile_bg(dark);
                return div()
                    .relative()
                    .w(px(sz))
                    .h(px(sz))
                    .flex_shrink_0()
                    .rounded(px(sz / 2.0))
                    .overflow_hidden()
                    .bg(col(tile_c, tile_a))
                    .child(
                        img(thumb_img.clone())
                            .w(px(sz))
                            .h(px(sz))
                            .rounded(px(sz / 2.0))
                            .object_fit(ObjectFit::Cover),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.0))
                            .top(px(0.0))
                            .w(px(sz))
                            .h(px(sz))
                            .rounded(px(sz / 2.0))
                            .border_1()
                            .border_color(col(0xffffff, 0.32)),
                    )
                    .into_any_element();
            }
            icon_el("image", fg2_c, 1.0, icon_sz)
        }
        BallKind::Color => {
            let sz = lerp(1.8, 2.2, normal_mix) * em_v * cs;
            let (h2_c, h2_a) = hair2(dark);
            div()
                .w(px(sz))
                .h(px(sz))
                .rounded(px(sz / 2.0))
                .bg(paint(head.color))
                .shadow(vec![
                    BoxShadow::new(px(0.0), px(0.0), col(0xffffff, 0.24))
                        .spread_radius(px(1.0))
                        .inset(),
                    BoxShadow::new(px(0.0), px(-0.2 * em_v * cs), col(0x000000, 0.10))
                        .blur_radius(px(0.45 * em_v * cs))
                        .inset(),
                    BoxShadow::new(px(0.0), px(0.0), col(h2_c, h2_a)).spread_radius(px(1.0)),
                    BoxShadow::new(px(0.0), px(0.22 * em_v * cs), col(0x000000, 0.16))
                        .blur_radius(px(0.5 * em_v * cs)),
                ])
                .into_any_element()
        }
        BallKind::Code => icon_el("code", fg2_c, 1.0, icon_sz),
        BallKind::Link => {
            if small {
                return icon_el("link", fg2_c, 1.0, icon_sz);
            }
            let fs = 0.58 * em_v * cs;
            div()
                .w(px(pw * cs))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .font_family(font_mono())
                        .text_size(px(fs))
                        .font_weight(FontWeight(650.0))
                        .line_height(px(fs * 1.2))
                        .text_color(paint(fg_c))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(head.domain.clone()),
                )
                .into_any_element()
        }
        BallKind::File => {
            if small {
                return icon_el("file", fg2_c, 1.0, icon_sz);
            }
            let fs = 0.6 * em_v * cs;
            let (tile_c, tile_a) = tile_bg(dark);
            let (h2_c, h2_a) = hair2(dark);
            div()
                .pt(px(0.34 * em_v * cs))
                .pb(px(0.3 * em_v * cs))
                .px(px(0.6 * em_v * cs))
                .rounded(px(0.52 * em_v * cs))
                .bg(col(tile_c, tile_a))
                .border_1()
                .border_color(col(h2_c, h2_a))
                .child(
                    div()
                        .font_family(font_mono())
                        .text_size(px(fs))
                        .font_weight(FontWeight(700.0))
                        .line_height(px(fs))
                        .text_color(paint(fg_c))
                        .whitespace_nowrap()
                        .child(head.ext.clone()),
                )
                .into_any_element()
        }
        BallKind::Text | BallKind::Empty => {
            if small {
                return icon_el(head.kind.icon(), fg2_c, 1.0, icon_sz);
            }
            let fs = 0.58 * em_v * cs;
            let text = if head.snippet.is_empty() {
                head.title.clone()
            } else {
                head.snippet.clone()
            };
            div()
                .w(px(pw * cs))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .font_family(font_ui())
                        .text_size(px(fs))
                        .font_weight(FontWeight(600.0))
                        .line_height(px(fs * 1.32))
                        .text_color(paint(fg_c))
                        .overflow_hidden()
                        .line_clamp(2)
                        .child(text),
                )
                .into_any_element()
        }
    }
}

fn badge_text_for(count: usize) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

fn badge_fs_px(em: f32) -> f32 {
    (0.56 * em).max(7.0)
}

/// 徽标宽度（em 单位）：小号胶囊，仅包住数字；三位数（99+）略加宽。
fn badge_width_em(text: &str, em: f32) -> f32 {
    let is_wide = text.chars().count() >= 3;
    let fs = badge_fs_px(em);
    let padx = 0.30 * em;
    let min_w = if is_wide { 1.56 * em } else { 1.30 * em };
    (text_w(text, fs) + 2.0 * padx).max(min_w) / em
}

fn badge_width_em_for_count(count: usize, em: f32) -> f32 {
    badge_width_em(&badge_text_for(count), em)
}

fn badge_el(
    em_v: f32,
    mode_rgb: u32,
    dark: bool,
    bump_scale: f32,
    badge_in: f32,
    text: &str,
    bw_em: f32,
) -> AnyElement {
    let is_wide = text.chars().count() >= 3;
    let fs = badge_fs_px(em_v);
    // 宽度由 tween 平滑形变；若滚动过程中出现更长的数字，至少保证文字不被裁切。
    let bw = (bw_em * em_v).max(badge_width_em(text, em_v) * em_v * 0.96);
    let h = 1.18 * em_v;
    let bs = bump_scale * (0.80 + 0.20 * badge_in);
    let bw_v = bw * bs;
    let h_v = h * bs;
    let fs_v = fs * bs;
    // 缩小并外移到球体右下角外侧，锚定右下角做心跳缩放，避免盖住环与模式标签。
    let right = if is_wide { -0.66 * em_v } else { -0.52 * em_v };
    let bottom = -0.34 * em_v;
    div()
        .absolute()
        .right(px(right))
        .bottom(px(bottom))
        .w(px(bw_v))
        .h(px(h_v))
        .rounded(px(h_v / 2.0))
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .opacity(badge_in)
        .bg(paint(mode_rgb))
        // 仅保留一圈干净的白色描边（无外阴影）。
        .shadow(vec![
            BoxShadow::new(px(0.0), px(0.0), paint(bubble_ring(dark)))
                .spread_radius(px(0.10 * em_v * bs)),
        ])
        .child(
            div()
                .font_family(font_mono())
                .text_size(px(fs_v))
                .font_weight(FontWeight(700.0))
                .line_height(px(fs_v))
                .text_color(paint(ink_on_mode(dark)))
                .whitespace_nowrap()
                .child(text.to_string()),
        )
        .into_any_element()
}

/// 胶囊当前显示的滚动数字文本：数字随 tween 逐帧变化，>99 稳定显示 99+。
fn rollout_badge_text(f: &FloatBallFrame, val: f32, done: bool) -> String {
    let shown = val.round().max(0.0) as usize;
    if f.count > 99 {
        if shown >= 99 || done {
            "99+".to_string()
        } else {
            shown.to_string()
        }
    } else if shown > 99 {
        "99+".to_string()
    } else {
        shown.to_string()
    }
}

fn capsule_el(
    f: &FloatBallFrame,
    _em_v: f32,
    d_v: f32,
    vs: f32,
    cap_t: f32,
    mode_rgb: u32,
    dark: bool,
    thumb: &Option<Arc<Image>>,
) -> Option<AnyElement> {
    if cap_t <= 0.002 {
        return None;
    }
    let scale = 0.97 + 0.03 * cap_t;
    let s = vs * scale;
    let px_s = |v: f32| px(v * s);

    let mode_name = f.mode.label().to_string();
    let count = match f.mode {
        BallMode::Normal => f1("共 {} 条", f.count),
        _ => f1("{} 项待粘贴", f.count),
    };
    let prefix = capsule_prefix(f);
    let header_w = header_width(&mode_name, &count);
    let fg_c = fg(dark);
    let fg3_c = fg3(dark);
    let (tile_c, tile_a) = tile_bg(dark);
    let (hair_c, hair_a) = hair2(dark);
    let eyebrow_fs = 9.5;
    let eyebrow_lh = eyebrow_fs * 1.3;
    let simple_fs = 10.5;
    let simple_lh = simple_fs * 1.35;

    let simple_line = || match &f.head {
        None => {
            if f.mode == BallMode::Normal {
                t("暂无记录").to_string()
            } else {
                t("队列为空").to_string()
            }
        }
        Some(h) => format!("{} · {}", prefix, h.kind.label()),
    };

    let (body, body_w, body_h, gap) = if let Some(h) = f.head.as_ref() {
        match h.kind {
            BallKind::Image => {
                let eyebrow = format!("{} · {}", prefix, t("图片"));
                let caption = truncate_chars(&image_caption(&h.title), 14);
                let info_w = text_w(&eyebrow, eyebrow_fs)
                    .max(text_w(&caption, 11.0))
                    .clamp(70.0, CAPSULE_MAX_W - 22.0 - 68.0 - 10.0);
                // 68×46 预览框内按缩略图真实比例 contain，避免裁掉截图内容、也不放大过头。
                let preview = if let Some(t) = thumb {
                    let (bw, bh) = if h.thumb_w > 0 && h.thumb_h > 0 {
                        let iw = h.thumb_w as f32;
                        let ih = h.thumb_h as f32;
                        let k = (68.0 / iw).min(46.0 / ih);
                        ((iw * k).max(1.0), (ih * k).max(1.0))
                    } else {
                        (68.0, 46.0)
                    };
                    div()
                        .flex_shrink_0()
                        .w(px_s(68.0))
                        .h(px_s(46.0))
                        .rounded(px_s(7.0))
                        .overflow_hidden()
                        .bg(col(tile_c, tile_a))
                        .border_1()
                        .border_color(col(hair_c, hair_a))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(t.clone())
                                .w(px_s(bw))
                                .h(px_s(bh))
                                .object_fit(ObjectFit::Contain),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .w(px_s(68.0))
                        .h(px_s(46.0))
                        .rounded(px_s(7.0))
                        .bg(col(tile_c, tile_a))
                        .border_1()
                        .border_color(col(hair_c, hair_a))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon_el("image", fg2(dark), 1.0, 24.0 * s))
                        .into_any_element()
                };
                let body = div()
                    .w_full()
                    .h(px_s(46.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px_s(10.0))
                    .child(preview)
                    .child(
                        div()
                            .w(px_s(info_w))
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px_s(2.0))
                            .child(
                                div()
                                    .w_full()
                                    .font_family(font_ui())
                                    .text_size(px_s(eyebrow_fs))
                                    .font_weight(FontWeight(600.0))
                                    .line_height(px_s(eyebrow_lh))
                                    .text_color(paint(fg3_c))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(eyebrow),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .font_family(font_ui())
                                    .text_size(px_s(11.0))
                                    .font_weight(FontWeight(600.0))
                                    .line_height(px_s(11.0 * 1.3))
                                    .text_color(paint(fg_c))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(caption),
                            ),
                    )
                    .into_any_element();
                (body, 68.0 + 10.0 + info_w, 46.0, 5.0)
            }
            BallKind::File => {
                let eyebrow = format!("{} · {}", prefix, t("文件"));
                let (names, n) = file_names(&h.title);
                let first = truncate_chars(
                    names.first().map(String::as_str).unwrap_or(t("文件")),
                    18,
                );
                let second = if names.len() >= 2 {
                    if n == 2 {
                        truncate_chars(&names[1], 18)
                    } else {
                        f2("{} 等 {} 个文件", truncate_chars(&names[1], 12), n)
                    }
                } else if n > 1 {
                    f1("共 {} 个文件", n)
                } else {
                    String::new()
                };
                let info_w = text_w(&eyebrow, eyebrow_fs)
                    .max(text_w(&first, 11.0))
                    .max(text_w(&second, 10.5))
                    .clamp(70.0, CAPSULE_MAX_W - 22.0 - 46.0 - 10.0);
                let ext = h.ext.trim().trim_start_matches('.').to_uppercase();
                let ext = truncate_chars(&ext, 5);
                let badge = if ext.is_empty() || ext == "FILE" {
                    icon_el("file", fg2(dark), 1.0, 22.0 * s)
                } else {
                    div()
                        .font_family(font_mono())
                        .text_size(px_s(10.0))
                        .font_weight(FontWeight(700.0))
                        .line_height(px_s(12.0))
                        .text_color(paint(fg_c))
                        .whitespace_nowrap()
                        .child(ext)
                        .into_any_element()
                };
                let mut info_col = div()
                    .w(px_s(info_w))
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px_s(2.0))
                    .child(
                        div()
                            .w_full()
                            .font_family(font_ui())
                            .text_size(px_s(eyebrow_fs))
                            .font_weight(FontWeight(600.0))
                            .line_height(px_s(eyebrow_lh))
                            .text_color(paint(fg3_c))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(eyebrow),
                    )
                    .child(
                        div()
                            .w_full()
                            .font_family(font_ui())
                            .text_size(px_s(11.0))
                            .font_weight(FontWeight(600.0))
                            .line_height(px_s(11.0 * 1.3))
                            .text_color(paint(fg_c))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(first),
                    );
                if !second.is_empty() {
                    info_col = info_col.child(
                        div()
                            .w_full()
                            .font_family(font_ui())
                            .text_size(px_s(10.5))
                            .font_weight(FontWeight(500.0))
                            .line_height(px_s(10.5 * 1.35))
                            .text_color(paint(fg3_c))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(second),
                    );
                }
                let body = div()
                    .w_full()
                    .h(px_s(48.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px_s(10.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px_s(46.0))
                            .h(px_s(48.0))
                            .rounded(px_s(7.0))
                            .bg(col(tile_c, tile_a))
                            .border_1()
                            .border_color(col(hair_c, hair_a))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(badge),
                    )
                    .child(info_col)
                    .into_any_element();
                (body, 46.0 + 10.0 + info_w, 48.0, 5.0)
            }
            BallKind::Color => {
                let eyebrow = format!("{} · {}", prefix, t("颜色"));
                let main = truncate_chars(&h.title, 16);
                let main_w = text_w(&main, 11.0) + 14.0 + 6.0;
                let info_w = text_w(&eyebrow, eyebrow_fs).max(main_w).clamp(70.0, 204.0);
                let body_h = eyebrow_lh + 2.0 + 11.0 * 1.35;
                let body = div()
                    .w_full()
                    .h(px_s(body_h))
                    .flex()
                    .flex_col()
                    .gap(px_s(2.0))
                    .child(
                        div()
                            .w_full()
                            .font_family(font_ui())
                            .text_size(px_s(eyebrow_fs))
                            .font_weight(FontWeight(600.0))
                            .line_height(px_s(eyebrow_lh))
                            .text_color(paint(fg3_c))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(eyebrow),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px_s(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px_s(14.0))
                                    .h(px_s(14.0))
                                    .rounded(px_s(7.0))
                                    .bg(paint(h.color))
                                    .border_1()
                                    .border_color(col(hair_c, hair_a)),
                            )
                            .child(
                                div()
                                    .font_family(font_mono())
                                    .text_size(px_s(11.0))
                                    .font_weight(FontWeight(650.0))
                                    .line_height(px_s(11.0 * 1.35))
                                    .text_color(paint(fg_c))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(main),
                            ),
                    )
                    .into_any_element();
                (body, info_w, body_h, 5.0)
            }
            _ => {
                let eyebrow = format!("{} · {}", prefix, h.kind.label());
                let raw = match h.kind {
                    BallKind::Text => {
                        if h.snippet.trim().is_empty() {
                            h.title.as_str()
                        } else {
                            h.snippet.as_str()
                        }
                    }
                    _ => h.title.as_str(),
                };
                let flat: String = raw
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
                    .collect();
                let main = truncate_chars(flat.trim(), 64);
                let max_inner = CAPSULE_MAX_W - 22.0;
                let main_w = text_w(&main, 10.5);
                let body_w = main_w.min(max_inner).max(text_w(&eyebrow, eyebrow_fs));
                let lines = ((main_w / max_inner).ceil() as usize).clamp(1, 2);
                let main_fs = 10.5;
                let main_lh = main_fs * 1.4;
                let body_h = eyebrow_lh + 2.0 + lines as f32 * main_lh;
                let mono = matches!(h.kind, BallKind::Code | BallKind::Link);
                let body = div()
                    .w_full()
                    .h(px_s(body_h))
                    .flex()
                    .flex_col()
                    .gap(px_s(2.0))
                    .child(
                        div()
                            .w_full()
                            .font_family(font_ui())
                            .text_size(px_s(eyebrow_fs))
                            .font_weight(FontWeight(600.0))
                            .line_height(px_s(eyebrow_lh))
                            .text_color(paint(fg3_c))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(eyebrow),
                    )
                    .child(
                        div()
                            .w_full()
                            .font_family(if mono { font_mono() } else { font_ui() })
                            .text_size(px_s(main_fs))
                            .font_weight(FontWeight(500.0))
                            .line_height(px_s(main_lh))
                            .text_color(paint(fg_c))
                            .line_clamp(lines)
                            .child(main),
                    )
                    .into_any_element();
                (body, body_w, body_h, 5.0)
            }
        }
    } else {
        let line = simple_line();
        let line_w = text_w(&line, simple_fs);
        let body = div()
            .w_full()
            .h(px_s(simple_lh))
            .font_family(font_ui())
            .text_size(px_s(simple_fs))
            .line_height(px_s(simple_lh))
            .text_color(paint(fg3_c))
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(line)
            .into_any_element();
        (body, line_w, simple_lh, 3.0)
    };

    let w = (header_w.max(body_w) + 20.0 + 2.0).clamp(150.0, CAPSULE_MAX_W);
    let h = 8.0 + 11.0 * 1.35 + gap + body_h + 9.0;
    let cap_w = w * s;
    let cap_h = h * s;
    let right = -2.0 * vs;
    let bottom = d_v + CAPSULE_GAP * vs - (1.0 - cap_t) * 4.0 * vs;
    let (edge_c, edge_a) = widget_edge(dark);
    let pad_x = 10.0 * s;
    let pad_t = 8.0 * s;
    let pad_b = 9.0 * s;
    let f1 = 11.0 * s;
    let f2 = 10.0 * s;
    let dot = 6.0 * s;
    let el = div()
        .absolute()
        .right(px(right))
        .bottom(px(bottom))
        .w(px(cap_w))
        .h(px(cap_h))
        .pt(px(pad_t))
        .pb(px(pad_b))
        .px(px(pad_x))
        .rounded(px(11.0 * s))
        .bg(col(mock_bg(dark), 0.97))
        .border_1()
        .border_color(col(edge_c, edge_a))
        .opacity(cap_t)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px_s(6.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(dot))
                        .h(px(dot))
                        .rounded(px(dot / 2.0))
                        .bg(paint(mode_rgb)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(font_ui())
                        .text_size(px(f1))
                        .font_weight(FontWeight(650.0))
                        .line_height(px(f1 * 1.35))
                        .text_color(paint(fg_c))
                        .whitespace_nowrap()
                        .child(mode_name),
                )
                .child(div().flex_1().min_w(px(0.0)))
                .child(
                    div()
                        .flex_shrink_0()
                        .pl(px_s(10.0))
                        .font_family(font_mono())
                        .text_size(px(f2))
                        .font_weight(FontWeight(600.0))
                        .line_height(px(f2 * 1.35))
                        .text_color(paint(mode_rgb))
                        .whitespace_nowrap()
                        .child(count),
                ),
        )
        .child(
            div()
                .mt(px_s(gap))
                .w_full()
                .child(body),
        );
    Some(el.into_any_element())
}

// ---------------------------------------------------------------------------
// Entity
// ---------------------------------------------------------------------------

/// 待确认的单击：抬起后先不呼出剪贴板，等双击窗口内没有第二击才结算为单击。
/// 期间第二击到来则直接走双击粘贴，剪贴板弹窗全程不出现、不闪烁。
struct PendingClick {
    ball: (i32, i32),
    /// 这次单击按下的时刻；与第二次按下的间隔按 `double_click_ms` 判定（沿用双击节奏口径）。
    at: Instant,
}

pub struct FloatBall {
    frame: FloatBallFrame,
    visible: bool,
    /// 当前落位（承载窗左上角，物理像素）：同位置的重复帧不再挪窗。
    /// 已落位记录 `(窗口左上角 x, y, 目标 DPI)`：位置或 DPI 任一不匹配都重新落位。
    placed: Option<(i32, i32, u32)>,
    /// 一次按下-松开会话进行中（防重复起轮询）。
    pressing: bool,
    /// 待确认的单击（延迟到双击窗口结束才呼出剪贴板）。
    pending_click: Option<PendingClick>,
    /// 当前这次按压的起点信息：抬起（`on_mouse_up` 或轮询兜底）时据此结算点击/双击/拖动。
    press_started_at: Option<Instant>,
    press_double: bool,
    press_cursor: (i32, i32),
    press_scale: f32,
    press_size: BallSize,
    press_win_origin: (i32, i32),
    /// mac：本次拖动的弹窗跟随基准，松手时补最后一帧。
    #[cfg(target_os = "macos")]
    press_popup_base: Option<((i32, i32), (i32, i32))>,
    /// 本次按压是否已越过点击容差（由拖动轮询写入；拖动又拖回原处也算拖动）。
    press_moved: Option<Arc<AtomicBool>>,
    /// 本次按压会话是否仍有效：抬起结算或隐藏/菜单打开后置 false，旧轮询不得再结算。
    press_alive: Option<Arc<AtomicBool>>,
    hovered: bool,
    /// 右键菜单打开中（绘制在球左侧透明承载区内）。
    menu_open: bool,
    /// 光标最近一次在球/菜单上的时间，用来判断离开后自动收起菜单。
    menu_seen_at: Instant,
    raw: isize,
    evt_tx: mpsc::Sender<AppEvt>,
    thumb_image: Option<Arc<Image>>,
    born: Instant,
    mode_mix: Tween,
    arc_op: Tween,
    extra_op: Tween,
    arc_ratio: Tween,
    extra_ratio: Tween,
    head_angle: Tween,
    color_from: u32,
    color_to: u32,
    color_mix: Tween,
    hover_t: Tween,
    press_t: Tween,
    capsule_t: Tween,
    /// 徽标数字滚动（真实计数值的平滑插值）与徽标宽度形变（em 单位）。
    count_val: Tween,
    badge_w: Tween,
    /// 进入队列模式时徽标从底部右下角弹入的透明度/缩放进度。
    badge_in: Tween,
    swap: Option<SwapAnim>,
    nod: Option<Instant>,
    bump: Option<Instant>,
}

/// 队列环进度目标 `(arc_ratio, extra_ratio, head_angle, arc_op)`。
///
/// 普通模式里 `frame.count` 是历史总条数（可能上万），绝不能拿它算队列进度；
/// 否则切进队列的瞬间进度会从 100% 往回缩，看起来像「先清空再重填」。
fn queue_ring_targets(mode: BallMode, count: usize) -> (f32, f32, f32, f32) {
    if mode == BallMode::Normal {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let r = (count as f32 / 20.0).clamp(0.0, 1.0);
    let er = ((count.saturating_sub(20)) as f32 / 80.0).clamp(0.0, 1.0);
    let angle = if mode == BallMode::Fifo {
        r * 360.0
    } else {
        0.0
    };
    let arc_op = if count == 0 { 0.0 } else { 1.0 };
    (r, er, angle, arc_op)
}

impl FloatBall {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<FloatBallFrame>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        crate::mouse_hook::BALL_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
        #[cfg(windows)]
        {
            crate::gpui_float::install_ball_hit_subclass(raw);
            crate::gpui_float::set_ball_hit_size(BallSize::Medium);
            // 先默认整窗穿透：显示时 `show_balloon_at_ball` 会按光标位置立即重新同步。
            crate::gpui_float::set_ball_click_through(raw, true);
        }
        #[cfg(target_os = "macos")]
        {
            crate::gpui_float::set_ball_hit_size(BallSize::Medium);
            crate::gpui_float::set_ball_click_through(raw, true);
        }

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
                let Some(frame) = msg else { break };
                let mut ops: Vec<BallOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| ui.apply(frame, &mut ops, cx))
                });
                for op in ops {
                    match op {
                        BallOp::Show { dark, ball_x, ball_y, size } => {
                            crate::gpui_float::show_balloon_at_ball(raw, dark, ball_x, ball_y, size);
                        }
                        BallOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        // 每 16ms 轮询全局光标：透明区命中测试放行后 GPUI 收不到 mouse-leave，只能靠光标位置判定悬停/离开。
        // 动画帧由 `Render::render` 里的 `window.request_animation_frame()` 按显示器 vsync 连续驱动，
        // 不再用固定 16ms 定时 notify 硬推帧，避免帧间隔抖动。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let cont = this
                    .update(cx, |ui, cx| {
                        if !ui.visible {
                            crate::gpui_float::set_ball_click_through(raw, true);
                            return true;
                        }
                        // 16ms 轮询顺带结算到期的单击：双击窗口内无第二击才呼出剪贴板。
                        ui.flush_pending_click(Instant::now());
                        if let Some(hovered) = crate::gpui_float::cursor_over_ball(raw) {
                            // 透明承载窗只有叠加 LAYERED|TRANSPARENT 才能跨进程放行点击；该样式会让整窗穿透，
                            // 所以按光标是否在球圆内（或右键菜单矩形内、或正在按压拖拽）动态切换，
                            // 其余透明区全部放行。
                            let menu_inside =
                                ui.menu_open && crate::gpui_float::cursor_in_ball_menu(raw);
                            let interactive = hovered || menu_inside;
                            crate::gpui_float::set_ball_click_through(raw, !interactive && !ui.pressing);
                            if ui.menu_open {
                                let now = Instant::now();
                                if interactive {
                                    ui.menu_seen_at = now;
                                } else if now.duration_since(ui.menu_seen_at)
                                    > Duration::from_millis(450)
                                {
                                    ui.close_menu(cx);
                                }
                                ui.set_hover(false, cx);
                            } else {
                                ui.set_hover(hovered, cx);
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        })
        .detach();

        let now = Instant::now();
        let dark = true;
        let mode = BallMode::Normal;
        let c = mode.color(0x139493);
        Self {
            frame: FloatBallFrame {
                dark,
                accent: 0x139493,
                ..Default::default()
            },
            visible: false,
            placed: None,
            pressing: false,
            pending_click: None,
            press_started_at: None,
            press_double: false,
            press_cursor: (0, 0),
            press_scale: 1.0,
            press_size: BallSize::Medium,
            press_win_origin: (0, 0),
            #[cfg(target_os = "macos")]
            press_popup_base: None,
            press_moved: None,
            press_alive: None,
            hovered: false,
            menu_open: false,
            menu_seen_at: Instant::now(),
            raw,
            evt_tx,
            thumb_image: None,
            born: now,
            mode_mix: Tween::at(1.0),
            arc_op: Tween::at(0.0),
            extra_op: Tween::at(0.0),
            arc_ratio: Tween::at(0.0),
            extra_ratio: Tween::at(0.0),
            head_angle: Tween::at(0.0),
            color_from: c,
            color_to: c,
            color_mix: Tween::at(1.0),
            hover_t: Tween::at(0.0),
            press_t: Tween::at(0.0),
            capsule_t: Tween::at(0.0),
            count_val: Tween::at(0.0),
            badge_w: Tween::at(badge_width_em_for_count(0, BallSize::Medium.em())),
            badge_in: Tween::at(0.0),
            swap: None,
            nod: None,
            bump: None,
        }
    }

    fn current_color(&self, now: Instant) -> u32 {
        let t = self.color_mix.value(now);
        mix_hex(self.color_from, self.color_to, t)
    }

    fn reset_anim(&mut self, frame: &FloatBallFrame, _now: Instant) {
        self.mode_mix = Tween::at(if frame.mode == BallMode::Normal {
            1.0
        } else {
            0.0
        });
        let (r, er, angle, arc_op) = queue_ring_targets(frame.mode, frame.count);
        self.arc_ratio = Tween::at(r);
        self.extra_ratio = Tween::at(er);
        self.head_angle = Tween::at(angle);
        self.arc_op = Tween::at(arc_op);
        self.extra_op = Tween::at(if frame.mode != BallMode::Normal && frame.count > 20 {
            0.56
        } else {
            0.0
        });
        let c = frame.mode.color(frame.accent);
        self.color_from = c;
        self.color_to = c;
        self.color_mix = Tween::at(1.0);
        self.count_val = Tween::at(frame.count as f32);
        self.badge_w = Tween::at(badge_width_em_for_count(frame.count, frame.size.em()));
        self.badge_in = Tween::at(if frame.mode == BallMode::Normal { 0.0 } else { 1.0 });
        self.swap = None;
        self.nod = None;
        self.bump = None;
    }

    fn advance_anim(&mut self, prev: &FloatBallFrame, frame: &FloatBallFrame, now: Instant) {
        let normal_target = if frame.mode == BallMode::Normal { 1.0 } else { 0.0 };
        self.mode_mix = self.mode_mix.retarget(now, normal_target, 300.0);

        let c = frame.mode.color(frame.accent);
        if c != self.color_to || prev.dark != frame.dark {
            let cur = self.current_color(now);
            self.color_from = cur;
            self.color_to = c;
            self.color_mix = Tween::new(0.0, 1.0, now, 260.0);
        }

        let count_changed = frame.count != prev.count;
        let mode_changed = frame.mode != prev.mode;
        let head_changed = prev.head.as_ref().map(|h| h.token.as_str())
            != frame.head.as_ref().map(|h| h.token.as_str());
        let entering_queue =
            mode_changed && prev.mode == BallMode::Normal && frame.mode != BallMode::Normal;

        let (r, er, angle, arc_target) = queue_ring_targets(frame.mode, frame.count);
        let extra_target = if frame.mode != BallMode::Normal && frame.count > 20 {
            0.56
        } else {
            0.0
        };
        if entering_queue {
            // 从普通态切进队列：进度从 0 开始顺滑填到真实长度，绝不沿用普通态的历史总数。
            self.arc_ratio = Tween::new(0.0, r, now, 460.0);
            self.extra_ratio = Tween::new(0.0, er, now, 460.0);
            self.head_angle = Tween::new(0.0, angle, now, 460.0);
        } else {
            // 队列内增减：从当前显示值接续，连续 Alt+点击入队也不会跳回起点。
            self.arc_ratio = self.arc_ratio.retarget(now, r, 460.0);
            self.extra_ratio = self.extra_ratio.retarget(now, er, 460.0);
            self.head_angle = self.head_angle.retarget(now, angle, 460.0);
        }
        self.arc_op = self.arc_op.retarget(now, arc_target, 280.0);
        self.extra_op = self.extra_op.retarget(now, extra_target, 280.0);

        // 数字滚动 + 徽标宽度形变（每次计数变化都从当前显示值接续，连续入队也顺滑）。
        // 普通态 → 队列态时徽标刚出现，从 0 滚到真实队列数，比从历史总数（如 9053）倒着跳下来自然。
        if entering_queue {
            self.count_val = Tween::new(0.0, frame.count as f32, now, 460.0);
            self.badge_in = Tween::new(0.0, 1.0, now, 300.0);
        } else {
            self.count_val = self.count_val.retarget(now, frame.count as f32, 520.0);
            if mode_changed && frame.mode == BallMode::Normal {
                self.badge_in = Tween::at(0.0);
            }
        }
        self.badge_w = self
            .badge_w
            .retarget(now, badge_width_em_for_count(frame.count, frame.size.em()), 360.0);

        if frame.swap_seq != prev.swap_seq {
            self.swap = Some(SwapAnim {
                start: now,
                from_bottom: frame.swap_from_bottom,
            });
            self.nod = None;
        } else if head_changed {
            self.swap = Some(SwapAnim {
                start: now,
                from_bottom: prev.mode != BallMode::Normal && frame.mode == prev.mode,
            });
            self.nod = None;
        }
        if frame.nod_seq != prev.nod_seq {
            self.nod = Some(now);
            self.swap = None;
        }
        if frame.bump_seq != prev.bump_seq || count_changed || mode_changed {
            self.bump = Some(now);
        }
    }

    fn update_capsule_target(&mut self, now: Instant) {
        let target = if self.hovered && !self.frame.popup_open && !self.menu_open {
            1.0
        } else {
            0.0
        };
        let dur = if target > 0.5 { 180.0 } else { 150.0 };
        self.capsule_t = self.capsule_t.retarget(now, target, dur);
    }

    fn apply(&mut self, frame: FloatBallFrame, ops: &mut Vec<BallOp>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let was_visible = self.visible;
        let show = frame.show;
        let prev = self.frame.clone();

        let old_thumb = prev.head.as_ref().and_then(|h| h.thumb.clone());
        let new_thumb = frame.head.as_ref().and_then(|h| h.thumb.clone());
        if old_thumb != new_thumb {
            self.thumb_image = new_thumb.map(|b| {
                Arc::new(Image::from_bytes(ImageFormat::Png, b.to_vec()))
            });
        }
        self.frame = frame.clone();
        // 弹窗开合发生变化（例如期间被热键/托盘切换）：丢弃尚未结算的单击，避免延迟事件反向开关弹窗。
        if prev.popup_open != frame.popup_open {
            self.pending_click = None;
        }
        #[cfg(any(windows, target_os = "macos"))]
        crate::gpui_float::set_ball_hit_size(frame.size);

        if !show {
            self.visible = false;
            self.placed = None;
            self.pressing = false;
            self.pending_click = None;
            self.cancel_press_session();
            self.hovered = false;
            self.menu_open = false;
            crate::gpui_float::set_ball_menu_rect(None);
            self.hover_t = Tween::at(0.0);
            self.press_t = Tween::at(0.0);
            self.capsule_t = Tween::at(0.0);
            self.reset_anim(&frame, now);
            if was_visible {
                ops.push(BallOp::Hide);
            }
            cx.notify();
            return;
        }

        let animate = was_visible;
        if animate {
            self.advance_anim(&prev, &frame, now);
            if self.menu_open && prev.size != frame.size {
                let (mx, my, mw, mh) =
                    crate::float_ball::ball_menu_rect_in_window(frame.size);
                crate::gpui_float::set_ball_menu_rect(Some((mx, my, mw, mh)));
            }
        } else {
            self.reset_anim(&frame, now);
            self.hovered = false;
            self.hover_t = Tween::at(0.0);
            self.press_t = Tween::at(0.0);
            self.capsule_t = Tween::at(0.0);
        }
        self.update_capsule_target(now);

        // 拖动中逻辑层回发的落点帧不打断手势。
        if self.pressing {
            self.visible = true;
            self.kick_animation(cx);
            cx.notify();
            return;
        }

        let d = frame.size.diameter();
        let (bx, by) = match frame.pos {
            Some((x, y)) => crate::gpui_float::clamp_ball_pos(x, y, frame.size),
            None => crate::gpui_float::default_ball_pos(d),
        };
        let (wx, wy) = crate::gpui_float::ball_window_pos(bx, by, frame.size);
        let target_dpi = crate::gpui_float::ball_target_dpi(bx, by, frame.size);
        let key = (wx, wy, target_dpi);
        // 窗口当前 DPI 与球所在屏不一致时（例如跨屏拖完后系统滞后/旧状态）也要重新落位修正。
        let dpi_mismatch = target_dpi != 0 && crate::gpui_float::window_dpi(self.raw) != target_dpi;
        let size_changed = prev.size != frame.size;
        if !was_visible || self.placed != Some(key) || size_changed || dpi_mismatch {
            self.visible = true;
            self.placed = Some(key);
            ops.push(BallOp::Show {
                dark: frame.dark,
                ball_x: bx,
                ball_y: by,
                size: frame.size,
            });
        } else {
            self.visible = true;
        }
        self.kick_animation(cx);
        cx.notify();
    }

    fn set_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        // 右键菜单打开期间不弹悬停胶囊，避免和菜单抢位置。
        let hovered = hovered && !self.menu_open;
        if self.hovered == hovered {
            return;
        }
        self.hovered = hovered;
        let now = Instant::now();
        self.hover_t = self.hover_t.retarget(now, if hovered { 1.0 } else { 0.0 }, 200.0);
        self.update_capsule_target(now);
        self.kick_animation(cx);
        cx.notify();
    }

    fn kick_animation(&mut self, cx: &mut Context<Self>) {
        // 常驻 16ms 帧循环已在可见时持续 notify；这里只负责让事件处理后的画面立即刷新。
        cx.notify();
    }

    fn open_menu(&mut self, cx: &mut Context<Self>) {
        if self.pressing || !self.visible {
            return;
        }
        let now = Instant::now();
        self.pending_click = None;
        self.menu_open = true;
        self.menu_seen_at = now;
        let (mx, my, mw, mh) = crate::float_ball::ball_menu_rect_in_window(self.frame.size);
        crate::gpui_float::set_ball_menu_rect(Some((mx, my, mw, mh)));
        // 菜单要在无焦点承载窗里接住点击：立即关掉整窗穿透（后续轮询按光标在菜单内维持）。
        crate::gpui_float::set_ball_click_through(self.raw, false);
        self.hovered = false;
        self.hover_t = Tween::at(0.0);
        self.update_capsule_target(now);
        self.kick_animation(cx);
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if !self.menu_open {
            return;
        }
        self.menu_open = false;
        crate::gpui_float::set_ball_menu_rect(None);
        let now = Instant::now();
        self.update_capsule_target(now);
        self.kick_animation(cx);
        cx.notify();
    }

    fn menu_pick_mode(&mut self, key: &'static str, cx: &mut Context<Self>) {
        self.close_menu(cx);
        let _ = self.evt_tx.send(AppEvt::BatchSet(key.to_string()));
    }

    fn menu_toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.close_menu(cx);
        let _ = self.evt_tx.send(AppEvt::CfgBool("ballpreview".to_string()));
    }

    fn menu_toggle_popup(&mut self, cx: &mut Context<Self>) {
        self.close_menu(cx);
        let size = self.frame.size;
        let (ox, oy) = crate::gpui_float::window_origin(self.raw);
        let (bx, by) = crate::gpui_float::ball_origin_from_window(self.raw, ox, oy, size);
        let _ = self.evt_tx.send(AppEvt::FloatBallClick(bx, by));
    }

    fn menu_open_settings(&mut self, cx: &mut Context<Self>) {
        self.close_menu(cx);
        let _ = self.evt_tx.send(AppEvt::OpenPlugin);
    }

    /// 结束一次未完成的按压会话（隐藏/开菜单/新按压顶掉旧按压时调用），旧轮询不会再结算。
    fn cancel_press_session(&mut self) {
        if let Some(alive) = self.press_alive.take() {
            alive.store(false, Ordering::SeqCst);
        }
        self.press_moved = None;
        self.press_started_at = None;
        self.press_double = false;
    }

    /// 双击窗口到期仍没有第二击：把挂起的单击结算为 `FloatBallClick`（呼出/收起剪贴板）。
    /// 在 16ms 轮询里调用；`begin_press` 会兜底处理已过期但尚未轮询到的挂起单击。
    fn flush_pending_click(&mut self, now: Instant) {
        let ms = self.frame.double_click_ms;
        let due = self
            .pending_click
            .as_ref()
            .map(|p| !crate::float_ball::double_click_within(now.duration_since(p.at), ms))
            .unwrap_or(false);
        if due {
            if let Some(p) = self.pending_click.take() {
                let _ = self.evt_tx.send(AppEvt::FloatBallClick(p.ball.0, p.ball.1));
            }
        }
    }

    /// 结算一次按压：点击 / 双击 / 拖动。
    ///
    /// 这是**唯一**发送悬浮球手势事件的地方：`on_mouse_up`（主路径，抬起立即结算，不依赖轮询
    /// 是否恰好采样到两击之间的松开）与拖动轮询的兜底（拖到别处松开、UP 送不到本窗）都走这里。
    /// 单击抬起先挂起 `pending_click` 不呼出剪贴板；双击窗口内第二次按下在 `begin_press` 消费挂起项
    /// 改判为双击，抬起直接发 `FloatBallDoubleClick` 直达粘贴，弹窗全程不出现；窗口到期仍无第二击
    /// 才由 `flush_pending_click` 结算为 `FloatBallClick`。
    fn finish_press(&mut self, cx: &mut Context<Self>) {
        if !self.pressing {
            return;
        }
        let now = Instant::now();
        let started = self.press_started_at.take().unwrap_or(now);
        let double_click = self.press_double;
        let size = self.press_size;
        let scale = self.press_scale;
        let (sx, sy) = self.press_cursor;
        let (_pox, _poy) = self.press_win_origin;
        let moved = self
            .press_moved
            .take()
            .map(|m| m.load(Ordering::SeqCst))
            .unwrap_or(false);
        if let Some(alive) = self.press_alive.take() {
            alive.store(false, Ordering::SeqCst);
        }
        self.pressing = false;
        self.press_double = false;
        let raw = self.raw;
        let (wox, woy) = crate::gpui_float::window_origin(raw);
        let (cur_x, cur_y) = crate::gpui_float::cursor_pos();
        let click_ball = crate::gpui_float::ball_origin_from_window(raw, wox, woy, size);
        // 抬起时再兜底看一次位移/窗口位移：即使拖动轮询没写入 press_moved，也按拖动处理。
        let mut dragged = moved || !crate::float_ball::is_click_scaled(cur_x - sx, cur_y - sy, scale);
        #[cfg(target_os = "macos")]
        {
            dragged = dragged
                || !crate::float_ball::is_click_scaled(wox - _pox, woy - _poy, scale);
        }
        if dragged {
            // 清掉落位缓存，让逻辑层回发的最终落点帧走一次完整 Show：
            // 统一完成跨屏 DPI 同步、尺寸校正与最终落位。
            self.placed = None;
            self.pending_click = None;
        } else if double_click {
            // 双击已消费，挂起项在 begin_press 已取走。
            self.pending_click = None;
        } else {
            // 单击先挂起：等待 `double_click_ms` 看是否还有第二击；期间第二击则改判双击，
            // 弹窗永远不会因第一下先出现再收起。
            self.pending_click = Some(PendingClick { ball: click_ball, at: started });
        }
        self.press_t = self.press_t.retarget(now, 0.0, 200.0);
        self.kick_animation(cx);
        cx.notify();
        #[cfg(target_os = "macos")]
        if let Some((base_ball, base_popup)) = self.press_popup_base.take() {
            if dragged && click_ball != base_ball {
                let (px_, py_) =
                    crate::float_ball::popup_follow_pos(base_ball, base_popup, click_ball);
                crate::gpui_popup::queue_popup_follow_move(px_, py_);
            }
        }
        if dragged {
            let _ = self.evt_tx.send(AppEvt::FloatBallMoved(click_ball.0, click_ball.1));
        } else if double_click {
            let _ = self.evt_tx.send(AppEvt::FloatBallDoubleClick);
        }
        // 单击不在这里发送：等 `flush_pending_click` 在双击窗口到期后结算。
    }

    fn begin_press(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.raw == 0 {
            return;
        }
        // 上一次按压的抬起事件没送到时（极快双击/丢 UP）：先把旧按压按当前状态结掉，
        // 绝不能直接 return 把这次按下吞掉——否则第一下呼出的弹窗会被合并后的单次结算收起。
        if self.pressing {
            self.finish_press(cx);
        }
        self.pressing = true;
        let now = Instant::now();
        // 双击阈值走用户可配置的 `double_click_ms`：消费挂起的上一击。
        // 窗口内 = 双击（直接粘贴，第一击从未呼出弹窗）；已过期但轮询未结算则先补发那次单击。
        let double_click = match self.pending_click.take() {
            Some(p)
                if crate::float_ball::double_click_within(
                    now.duration_since(p.at),
                    self.frame.double_click_ms,
                ) =>
            {
                true
            }
            Some(p) => {
                let _ = self.evt_tx.send(AppEvt::FloatBallClick(p.ball.0, p.ball.1));
                false
            }
            None => false,
        };
        let raw = self.raw;
        let size = self.frame.size;
        let (sx, sy) = crate::gpui_float::cursor_pos();
        let (ox, oy) = crate::gpui_float::window_origin(raw);
        // 按下时以窗口实际 DPI 还原球在窗内的像素位置，记录「光标在球上的相对抓取点」
        // （相对球径的比例）。跨 DPI 屏拖动时球物理直径会变，按比例抓取才不会跳球。
        let (scale_x, scale_y) = crate::gpui_float::window_scale(raw);
        let press_scale = scale_x as f32;
        let (ball_x0, ball_y0) =
            crate::gpui_float::ball_origin_from_window(raw, ox, oy, size);
        // 拖动时若剪贴板弹窗可见，记下球与弹窗的起点，后续每帧按相同位移一起挪。
        let popup_base = crate::gpui_popup::popup_follow_base(ball_x0, ball_y0);
        let (grab_fx, grab_fy) = crate::float_ball::grab_fraction(
            ball_x0,
            ball_y0,
            sx,
            sy,
            size,
            scale_x as f32,
            scale_y as f32,
        );
        self.press_started_at = Some(now);
        self.press_double = double_click;
        self.press_cursor = (sx, sy);
        self.press_scale = press_scale;
        self.press_size = size;
        self.press_win_origin = (ox, oy);
        #[cfg(target_os = "macos")]
        {
            self.press_popup_base = popup_base;
        }
        let moved_flag = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        self.press_moved = Some(moved_flag.clone());
        self.press_alive = Some(alive.clone());
        self.press_t = self.press_t.retarget(now, 1.0, 200.0);
        self.kick_animation(cx);
        cx.notify();
        // mac：窗口服务器原生拖动（跟手）；其余平台下面的轮询里逐帧挪窗 + 兜底结算。
        #[cfg(target_os = "macos")]
        crate::mac_win::begin_native_drag(raw, 0);
        let _ = window;
        let evt_tx = self.evt_tx.clone();
        cx.spawn(async move |this, cx| {
            let mut last_queued: Option<crate::gpui_float::DragBallTarget> = None;
            #[cfg(target_os = "macos")]
            let mut last_follow: Option<(i32, i32)> = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                if !alive.load(Ordering::SeqCst) {
                    return;
                }
                let (cx_, cy_) = crate::gpui_float::cursor_pos();
                let (dx, dy) = (cx_ - sx, cy_ - sy);
                // 点击容差是逻辑像素，按按下时所在屏 DPI 换算，避免高 DPI 屏上轻微手抖被判拖动。
                if !crate::float_ball::is_click_scaled(dx, dy, press_scale) {
                    moved_flag.store(true, Ordering::SeqCst);
                }
                if !cfg!(target_os = "macos") && moved_flag.load(Ordering::SeqCst) {
                    let target = crate::gpui_float::drag_ball_target_at_cursor(
                        cx_, cy_, grab_fx, grab_fy, size,
                    );
                    if last_queued != Some(target) {
                        last_queued = Some(target);
                        let popup_target = popup_base.map(|(base_ball, base_popup)| {
                            crate::float_ball::popup_follow_pos(
                                base_ball,
                                base_popup,
                                (target.bx, target.by),
                            )
                        });
                        crate::gpui_float::queue_ball_drag_move(raw, target, size, popup_target);
                    }
                }
                // mac：球窗由窗口服务器原生拖动，这里按球窗实际位移带动剪贴板弹窗。
                #[cfg(target_os = "macos")]
                if let Some((base_ball, base_popup)) = popup_base {
                    let (wx, wy) = crate::gpui_float::window_origin(raw);
                    if (wx, wy) != (ox, oy) && last_follow != Some((wx, wy)) {
                        last_follow = Some((wx, wy));
                        let ball = crate::gpui_float::ball_origin_from_window(raw, wx, wy, size);
                        let (px_, py_) =
                            crate::float_ball::popup_follow_pos(base_ball, base_popup, ball);
                        crate::gpui_popup::queue_popup_follow_move(px_, py_);
                    }
                }
                if !crate::gpui_float::left_button_down() {
                    break;
                }
            }
            if !alive.load(Ordering::SeqCst) {
                return;
            }
            // 兜底：抬起送不到本窗（例如拖到别的窗口上松手）时，轮询发现左键已松开后结算。
            let _ = evt_tx;
            let _ = this.update(cx, |ui, cx| {
                if ui.pressing && alive.load(Ordering::SeqCst) {
                    ui.finish_press(cx);
                }
            });
        })
        .detach();
    }

    /// 右键菜单：画在悬浮球承载窗左侧的透明区（不新开窗口），风格与悬停胶囊一致。
    fn context_menu(
        &self,
        f: &FloatBallFrame,
        mode_rgb: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = f.dark;
        let (mx, my, mw, mh) = crate::float_ball::ball_menu_rect_in_window(f.size);
        let entity = cx.entity();
        let bg = mock_bg(dark);
        let (edge, edge_a) = widget_edge(dark);
        let (hair, hair_a) = hair2(dark);
        let hover_bg = if dark {
            col(0xffffff, 0.07)
        } else {
            col(0x132030, 0.055)
        };
        let modes: [(&'static str, &'static str, BallMode); 3] = [
            ("Off", t("普通模式"), BallMode::Normal),
            ("Fifo", t("FIFO 队列"), BallMode::Fifo),
            ("Lifo", t("LIFO 队列"), BallMode::Lifo),
        ];

        let mode_rows = modes.iter().enumerate().map(|(i, (key, label, mode))| {
            let key = *key;
            let mode = *mode;
            let label = *label;
            let active = f.mode == mode;
            let mc = mode.color(f.accent);
            let entity = entity.clone();
            let mut row = div()
                .id(("clipx-ball-mode", i))
                .w_full()
                .h(px(25.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(col(fg(dark), 0.92))
                .hover(move |style| style.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    entity.update(cx, |this, cx| this.menu_pick_mode(key, cx));
                    cx.stop_propagation();
                });
            if active {
                row = row
                    .bg(col(mc, if dark { 0.20 } else { 0.11 }))
                    .text_color(col(mc, 1.0))
                    .font_weight(FontWeight(600.0));
            }
            let mut row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(col(mc, if active { 1.0 } else { 0.72 })),
                    )
                    .child(label),
            );
            if active {
                row = row.child(icon_el("check", mc, 1.0, 13.0));
            }
            row
        });

        let preview_on = f.show_preview;
        let popup_open = f.popup_open;
        let mut menu = div()
            .id("clipx-ball-menu")
            .absolute()
            .left(px(mx))
            .top(px(my))
            .w(px(mw))
            .h(px(mh))
            .p(px(6.0))
            .rounded(px(12.0))
            .bg(col(bg, 0.97))
            .border_1()
            .border_color(col(hair, hair_a))
            .flex()
            .flex_col()
            .font_family(font_ui())
            .line_height(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(18.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight(600.0))
                    .text_color(col(fg3(dark), 0.88))
                    .child(t("粘贴模式")),
            )
            .children(mode_rows)
            .child(
                div()
                    .h(px(1.0))
                    .mx(px(4.0))
                    .my(px(5.0))
                    .bg(col(hair, hair_a)),
            );

        // 操作区：[内容预览] [打开/关闭剪贴板] [设置…]
        let action_specs: [(&'static str, &'static str, bool); 3] = [
            ("preview", t("内容预览"), preview_on),
            (
                "popup",
                if popup_open { t("关闭剪贴板") } else { t("打开剪贴板") },
                false,
            ),
            ("settings", t("设置…"), false),
        ];
        for (ai, (key, label, checked)) in action_specs.into_iter().enumerate() {
            let entity = entity.clone();
            let mut row = div()
                .id(("clipx-ball-action", ai))
                .w_full()
                .h(px(25.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(col(fg(dark), 0.92))
                .hover(move |style| style.bg(hover_bg))
                .child(label)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    entity.update(cx, |this, cx| match key {
                        "preview" => this.menu_toggle_preview(cx),
                        "popup" => this.menu_toggle_popup(cx),
                        _ => this.menu_open_settings(cx),
                    });
                    cx.stop_propagation();
                });
            if checked {
                row = row.child(icon_el("check", mode_rgb, 0.95, 13.0));
            }
            menu = menu.child(row);
        }
        menu.child(
            div()
                .h(px(18.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .text_color(col(fg3(dark), 0.78))
                .child(t("双击悬浮球直接粘贴")),
        )
        .into_any_element()
    }

    fn render_inner(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.visible {
            return div().size_full().into_any_element();
        }
        let now = Instant::now();
        let f = self.frame.clone();
        let dark = f.dark;
        let size = f.size;
        let em = size.em();
        let d = size.diameter();
        let hover = self.hover_t.value(now);
        let press = self.press_t.value(now);
        let press_scale = 1.0 - 0.035 * press;
        let vs = press_scale;
        let em_v = em * vs;
        let d_v = d * vs;
        let lift = -0.12 * em * hover * (1.0 - press);
        let (rx, ry, _, _) = crate::float_ball::ball_rect_in_window(size);
        let cx0 = rx + d / 2.0;
        let cy0 = ry + d / 2.0;
        let wx0 = cx0 - d_v / 2.0;
        let wy0 = cy0 - d_v / 2.0 + lift;

        let mode_rgb = self.current_color(now);
        let normal_mix = self.mode_mix.value(now);
        let queue_mix = 1.0 - normal_mix;
        let arc_r = self.arc_ratio.value(now);
        let extra_r = self.extra_ratio.value(now);
        let head_deg = self.head_angle.value(now);
        let arc_op = self.arc_op.value(now);
        let extra_op = self.extra_op.value(now);

        // 换头 / 点头
        let (swap_op, swap_dy_em, swap_scale) = match self.swap {
            Some(s) if anim_elapsed_ms(s.start, now) < 280.0 => {
                let u = (anim_elapsed_ms(s.start, now) / 280.0).clamp(0.0, 1.0);
                let e = ease_design(u);
                let dy = if s.from_bottom { 0.26 } else { -0.26 } * (1.0 - e);
                (e, dy, 0.9 + 0.1 * e)
            }
            _ => (1.0, 0.0, 1.0),
        };
        let nod_scale = match self.nod {
            Some(s) if anim_elapsed_ms(s, now) < 320.0 => {
                let u = (anim_elapsed_ms(s, now) / 320.0).clamp(0.0, 1.0);
                if u < 0.45 {
                    let e = ease_design(u / 0.45);
                    1.0 - 0.08 * e
                } else {
                    let e = ease_design((u - 0.45) / 0.55);
                    0.92 + 0.08 * e
                }
            }
            _ => 1.0,
        };
        let bump_scale = match self.bump {
            Some(s) if anim_elapsed_ms(s, now) < 360.0 => {
                let u = (anim_elapsed_ms(s, now) / 360.0).clamp(0.0, 1.0);
                if u < 0.36 {
                    1.0 + 0.085 * ease_design(u / 0.36)
                } else {
                    1.085 - 0.085 * ease_design((u - 0.36) / 0.64)
                }
            }
            _ => 1.0,
        };
        let content_scale = swap_scale * nod_scale;

        // 球底与圆环全部逐帧矢量绘制（无贴图缩放，圆周始终平滑干净）
        let breathe_phase = (anim_elapsed_ms(self.born, now) / 4400.0) % 1.0;
        let breathe = 0.75 - 0.25 * (2.0 * std::f32::consts::PI * breathe_phase).cos();
        let (rt_c, rt_a) = ring_track(dark);
        let track_rgb = mix_hex(rt_c, mode_rgb, normal_mix);
        let track_a = lerp(rt_a, mode_line_a(dark, f.mode), normal_mix);
        let track_w = 3.4 - 1.2 * normal_mix;
        let track_op = lerp(1.0, breathe, normal_mix);
        let ring = RingDraw {
            dark,
            soft_a: mode_soft_a(dark, f.mode),
            track_rgb,
            track_a: track_a * track_op,
            track_w,
            arc_rgb: mode_rgb,
            arc_r,
            arc_a: arc_op * queue_mix,
            extra_r,
            extra_a: extra_op * queue_mix,
            head_deg,
            head_a: arc_op * queue_mix,
            bubble_rgb: bubble_ring(dark),
        };

        // 环心
        let center_image = f.show_preview
            && f.size != BallSize::Small
            && self.thumb_image.is_some()
            && f.head.as_ref().is_some_and(|h| h.kind == BallKind::Image);
        let (pw, ph) = center_preview_box(em_v, normal_mix, center_image);
        let dy_px = swap_dy_em * em_v;
        let center_el = center_content(
            &f,
            em_v,
            pw,
            content_scale,
            normal_mix,
            dark,
            &self.thumb_image,
        );
        let preview = div()
            .relative()
            .top(px(dy_px))
            .w(px(pw))
            .h(px(ph))
            .flex()
            .items_center()
            .justify_center()
            .opacity(swap_op)
            .child(center_el);
        let mut center_col = div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w(px(d_v))
            .h(px(d_v))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(0.05 * em_v))
            .line_height(px(1.0))
            .child(preview);
        if queue_mix > 0.001 {
            center_col = center_col.child(
                div()
                    .mt(px(0.14 * em_v))
                    .font_family(font_ui())
                    .text_size(px(0.52 * em_v))
                    .font_weight(FontWeight(700.0))
                    .line_height(px(0.52 * em_v))
                    .text_color(col(mode_rgb, queue_mix))
                    .child(f.mode.label()),
            );
        }

        let mut wrapper = div()
            .id("clipx-float-ring")
            .absolute()
            .left(px(wx0))
            .top(px(wy0))
            .w(px(d_v))
            .h(px(d_v))
            .cursor_pointer()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.set_hover(*hovered, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if this.menu_open {
                        // 菜单开着时点球只收起菜单，不当成单击/拖拽起点。
                        this.close_menu(cx);
                        this.pending_click = None;
                        return;
                    }
                    this.begin_press(window, cx);
                }),
            )
            // 抬起立即结算：不依赖 16ms 轮询是否恰好采样到两击之间的松开。
            // （轮询只负责拖动挪窗与「拖到别处松手」的兜底，见 begin_press/finish_press。）
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_press(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.pending_click = None;
                    if this.menu_open {
                        this.close_menu(cx);
                    } else {
                        this.open_menu(cx);
                    }
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| paint_ring_layer(bounds, ring, window),
                )
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(px(d_v))
                .h(px(d_v)),
            )
            .child(center_col);

        if f.mode != BallMode::Normal {
            let badge_text = rollout_badge_text(&f, self.count_val.value(now), self.count_val.done(now));
            let bw_em = self.badge_w.value(now);
            let badge_in = self.badge_in.value(now);
            wrapper = wrapper.child(badge_el(
                em_v,
                mode_rgb,
                dark,
                bump_scale,
                badge_in,
                &badge_text,
                bw_em,
            ));
        }
        let cap_t = self.capsule_t.value(now);
        if let Some(cap) = capsule_el(
            &f,
            em_v,
            d_v,
            vs,
            cap_t,
            mode_rgb,
            dark,
            &self.thumb_image,
        ) {
            wrapper = wrapper.child(cap);
        }

        let mut root = div().size_full().child(wrapper);
        if self.menu_open {
            root = root.child(self.context_menu(&f, mode_rgb, cx));
        }
        root.into_any_element()
    }
}

impl Render for FloatBall {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.visible {
            // 按显示器 vsync 连续出帧：呼吸、数字滚动、进度弧、悬停胶囊全部走 GPU 帧循环。
            window.request_animation_frame();
        }
        self.render_inner(cx)
    }
}

#[cfg(test)]
mod floatball_tests {
    use super::{
        arc_point, badge_text_for, badge_width_em_for_count, center_image_diameter,
        center_preview_box, center_type_fs, center_type_label, file_names, image_caption,
        queue_ring_targets, rollout_badge_text, BallHead, BallKind, BallMode, BallSize,
        FloatBallFrame,
    };

    #[test]
    fn badge_is_compact_and_rolls_smoothly() {
        let em = BallSize::Medium.em();
        let w = badge_width_em_for_count(48, em);
        assert!((1.29..=1.34).contains(&w), "两位数徽标应紧凑: {w}em");
        assert!(badge_width_em_for_count(120, em) > w, "99+ 徽标应略加宽");
        assert_eq!(badge_text_for(120), "99+");
        let f = FloatBallFrame {
            count: 48,
            ..Default::default()
        };
        assert_eq!(rollout_badge_text(&f, 47.6, false), "48");
        let f2 = FloatBallFrame {
            count: 120,
            ..Default::default()
        };
        assert_eq!(rollout_badge_text(&f2, 60.0, false), "60");
        assert_eq!(rollout_badge_text(&f2, 99.0, false), "99+");
        assert_eq!(rollout_badge_text(&f2, 50.0, true), "99+");
    }

    #[test]
    fn queue_progress_ignores_normal_total_and_starts_from_zero() {
        // 普通态 count 是历史总条数，不能污染队列进度（否则切进队列会先满圈再往回缩）。
        assert_eq!(queue_ring_targets(BallMode::Normal, 9054), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(queue_ring_targets(BallMode::Fifo, 0), (0.0, 0.0, 0.0, 0.0));
        // 第一项入队：5% 弧长 + 光点 18°，opacity 从 0 淡入。
        let (r, er, angle, op) = queue_ring_targets(BallMode::Fifo, 1);
        assert!((r - 0.05).abs() < 1e-6);
        assert_eq!(er, 0.0);
        assert!((angle - 18.0).abs() < 1e-4);
        assert_eq!(op, 1.0);
        // 超过 20 项：内圈满量程，外圈按 (count-20)/80 增长；LIFO 光点固定顶部。
        let (r, er, angle, op) = queue_ring_targets(BallMode::Fifo, 48);
        assert_eq!(r, 1.0);
        assert!((er - 0.35).abs() < 1e-6);
        assert_eq!(angle, 360.0);
        assert_eq!(op, 1.0);
        let (_, _, angle, _) = queue_ring_targets(BallMode::Lifo, 5);
        assert_eq!(angle, 0.0);
    }

    #[test]
    fn hover_capsule_preview_helpers_strip_duplicate_and_split_files() {
        // 图片标题「图片 1752×965」在胶囊里只展示尺寸，避免「图片 · 图片 1752×965」。
        assert_eq!(image_caption("图片 1752×965"), "1752×965");
        assert_eq!(image_caption("图片"), "图片");
        assert_eq!(image_caption("1752×965"), "1752×965");
        // 多文件标题拆出文件名与真实总数（超过 3 个时 core 追加 (+N)）。
        let (names, n) = file_names("a.pptx, b.xlsx, c.docx (+2)");
        assert_eq!(names, vec!["a.pptx", "b.xlsx", "c.docx"]);
        assert_eq!(n, 5);
        let (names, n) = file_names("单文件.pdf");
        assert_eq!(names, vec!["单文件.pdf"]);
        assert_eq!(n, 1);
        let (names, n) = file_names("");
        assert!(names.is_empty());
        assert_eq!(n, 1);
    }

    #[test]
    fn center_type_shows_kind_name_or_file_extension() {
        // 与 i18n 动态语言切换用例互斥，避免并行测试看到英文词典。
        let _g = crate::i18n::test_lang_lock();
        let file = |ext: &str| BallHead {
            kind: BallKind::File,
            ext: ext.to_string(),
            ..Default::default()
        };
        assert_eq!(center_type_label(&file("docx")), "DOCX");
        assert_eq!(center_type_label(&file(".pdf")), "PDF");
        assert_eq!(center_type_label(&file("  ")), "FILE");
        assert_eq!(center_type_label(&file("abcdefg")), "ABCDE", "扩展名最多保留 5 字符");
        assert_eq!(
            center_type_label(&BallHead {
                kind: BallKind::Image,
                ..Default::default()
            }),
            "图片"
        );
        assert_eq!(
            center_type_label(&BallHead {
                kind: BallKind::Text,
                ..Default::default()
            }),
            "文本"
        );
        // 长扩展名自动收字号，避免顶出球心。
        let em = BallSize::Medium.em();
        let fs4 = center_type_fs(&file("docx"), em, 1.0, 1.0);
        let fs5 = center_type_fs(&file("xhtml"), em, 1.0, 1.0);
        assert!(fs4 > fs5 && fs4 > 9.0 && fs5 > 8.0);
    }

    #[test]
    fn center_image_preview_box_never_shrinks_circular_thumbnail() {
        // 普通态图片圆直径 3.0em，预览容器至少要撑到同直径，防止 flex 默认 shrink 把圆压成椭圆/直边。
        for size in [BallSize::Small, BallSize::Medium, BallSize::Large] {
            let em = size.em();
            for step in 0..=100 {
                let mix = step as f32 / 100.0;
                for cs in [0.9, 0.95, 1.0] {
                    let (w, h) = center_preview_box(em, mix, true);
                    let d = center_image_diameter(em, mix, cs);
                    assert!(
                        w + 1e-4 >= d && h + 1e-4 >= d,
                        "预览容器 {w}×{h} 不得小于图片圆直径 {d}（size={size:?}, mix={mix}, cs={cs}）"
                    );
                }
            }
            // 普通态：容器为 3.0em 正方形（图片圆撑满内圈且居中）。
            let (w, h) = center_preview_box(em, 1.0, true);
            assert!((w - 3.0 * em).abs() < 1e-4 && (h - 3.0 * em).abs() < 1e-4);
            // 队列态：保留原 2.3em×2.2em 槽位，模式标签位置不变。
            let (qw, qh) = center_preview_box(em, 0.0, true);
            assert!((qw - 2.3 * em).abs() < 1e-4 && (qh - 2.2 * em).abs() < 1e-4);
            // 非图片内容保持原有文本排版宽度，不因图片分支被撑宽。
            let (tw, th) = center_preview_box(em, 1.0, false);
            assert!((tw - 2.55 * em).abs() < 1e-4 && (th - 2.4 * em).abs() < 1e-4);
        }
    }

    #[test]
    fn arc_starts_at_top_and_sweeps_clockwise() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let (x, y) = arc_point(0.0, 0.0, 10.0, 0.0);
        assert!(near(x, 0.0) && near(y, -10.0), "0% 应在正上方");
        let (x, y) = arc_point(0.0, 0.0, 10.0, 0.25);
        assert!(near(x, 10.0) && near(y, 0.0), "25% 应在正右方（顺时针）");
        let (x, y) = arc_point(0.0, 0.0, 10.0, 0.5);
        assert!(near(x, 0.0) && near(y, 10.0), "50% 应在正下方");
        let (x, y) = arc_point(0.0, 0.0, 10.0, 0.75);
        assert!(near(x, -10.0) && near(y, 0.0), "75% 应在正左方");
    }
}