//! 桌面悬浮队列环（GPUI）——按 OpenDesign「桌面悬浮图标 · 队列环」1:1 还原。
//!
//! 承载窗 300×236 透明无激活窗：球本体在窗内靠右下（`BALLOON_*`），上方留悬停胶囊、
//! 右下留数字徽标、四周留阴影。Windows 用子类化 WndProc 做圆圆命中：圆内响应，
//! 圆外透明区 `HTTRANSPARENT` 穿透到桌面/下层窗口。
//!
//! 不抢焦点：拖动不依赖抬起事件能否投递到本窗（mac 交给窗口服务器原生拖动后，GPUI 未必
//! 收得到 mouseUp）：按下后起 16ms 轮询，直到全局左键松开，再按窗口位移判「点击」还是
//! 「拖动结束」。动画全部用单调时钟 + 16ms tick（非激活窗上 `with_animation` 会冻住）。

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::float_ball::{
    BallHead, BallKind, BallMode, BallSize, FloatBallFrame, BALLOON_H, BALLOON_W, CAPSULE_GAP,
    CAPSULE_MAX_W,
};
use crate::gpui_popup::{hwnd_raw, paint, rgba_hex};
use crate::logic::AppEvt;

enum BallOp {
    Show { dark: bool, x: i32, y: i32 },
    Hide,
}

#[derive(Clone, Copy)]
struct PulseAnim {
    start: Instant,
    in_: bool,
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

    fn active(&self, now: Instant) -> bool {
        !self.done(now) && (self.to - self.from).abs() > 1e-4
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
fn ink_on_mode(dark: bool) -> u32 {
    if dark {
        0x0e131a
    } else {
        0xffffff
    }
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
    "Segoe UI"
}
fn font_mono() -> &'static str {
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
    let data = icon_svg(name, color, alpha);
    svg()
        .data(data.as_bytes())
        .w(px(size_px))
        .h(px(size_px))
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 环体与胶囊绘制
// ---------------------------------------------------------------------------

struct RingPaint {
    track_rgb: u32,
    track_a: f32,
    track_w: f32,
    track_op: f32,
    arc_r: f32,
    arc_a: f32,
    extra_r: f32,
    extra_a: f32,
    head_deg: f32,
    head_a: f32,
    ripple: Option<(f32, f32)>,
}

/// 整颗队列环（渐变球体 + 多色环弧）的 SVG。
///
/// 注意：GPUI 的 `svg()` 是单色 alpha 蒙版（所有颜色都会被 text_color 统一染色），
/// 没法表达设计里的双渐变底、轨道色 + 模式色弧线、白描边光点、涟漪等多色叠加；
/// 这里改为用 resvg 真彩光栅成 PNG，再由 `img()` 上屏。
fn ball_svg(d: f32, dark: bool, mode_rgb: u32, soft_a: f32, p: &RingPaint) -> String {
    let (wa, wb) = if dark {
        (0x20252e, 0x0d1016)
    } else {
        (0xffffff, 0xf1f5f9)
    };
    let (wa_a, wb_a) = if dark { (0.94, 0.92) } else { (0.95, 0.86) };
    let (edge_rgb, edge_a) = widget_edge(dark);
    let border_w = 64.0 / d.max(1.0); // 1 CSS 像素在 64 单位 viewBox 里的宽度
    let hi_a = if dark { 0.12 } else { 0.92 };
    let mode = format!("#{mode_rgb:06x}");
    let track = format!("#{:06x}", p.track_rgb);
    let bubble = format!("#{:06x}", bubble_ring(dark));
    let c1 = 2.0 * std::f32::consts::PI * 26.0;
    let c2 = 2.0 * std::f32::consts::PI * 30.2;
    let off1 = c1 * (1.0 - p.arc_r.clamp(0.0, 1.0));
    let off2 = c2 * (1.0 - p.extra_r.clamp(0.0, 1.0));
    let mut s = String::with_capacity(2200);
    s.push_str(&format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="-1.92 -1.92 67.84 67.84"><defs><linearGradient id="w" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="64"><stop offset="0" stop-color="#{wa:06x}" stop-opacity="{wa_a:.3}"/><stop offset="1" stop-color="#{wb:06x}" stop-opacity="{wb_a:.3}"/></linearGradient><radialGradient id="m" gradientUnits="userSpaceOnUse" cx="0" cy="0" r="1" gradientTransform="scale(83.2 70.4)"><stop offset="0" stop-color="#{mode}" stop-opacity="{soft_a:.3}"/><stop offset=".58" stop-color="#{mode}" stop-opacity="0"/></radialGradient><clipPath id="c"><circle cx="32" cy="32" r="32"/></clipPath></defs>"##,
        px = (67.84 / 64.0 * d.max(1.0) * BALL_SS).ceil() as u32,
        wa = wa,
        wb = wb,
        wa_a = wa_a,
        wb_a = wb_a,
        soft_a = soft_a,
    ));
    // 球体底：线性渐变 + 左上次模式色径向柔光 + 边框 + 顶部内高光。
    s.push_str(r##"<circle cx="32" cy="32" r="32" fill="url(#w)"/><circle cx="32" cy="32" r="32" fill="url(#m)"/>"##);
    s.push_str(&format!(
        r##"<g clip-path="url(#c)"><circle cx="32" cy="33" r="32" fill="none" stroke="#ffffff" stroke-opacity="{hi_a:.3}" stroke-width="{bw:.4}"/></g><circle cx="32" cy="32" r="{br:.3}" fill="none" stroke="#{edge:06x}" stroke-opacity="{edge_a:.3}" stroke-width="{bw:.4}"/>"##,
        bw = border_w,
        br = 32.0 - border_w / 2.0,
        edge = edge_rgb,
        edge_a = edge_a,
    ));
    if p.track_op > 0.002 {
        s.push_str(&format!(
            r##"<circle cx="32" cy="32" r="26" fill="none" stroke="{track}" stroke-opacity="{:.3}" stroke-width="{:.3}"/>"##,
            p.track_a * p.track_op,
            p.track_w
        ));
    }
    if p.extra_a > 0.002 {
        s.push_str(&format!(
            r##"<circle cx="32" cy="32" r="30.2" fill="none" stroke="{mode}" stroke-opacity="{:.3}" stroke-width="1.6" stroke-linecap="round" stroke-dasharray="{c2:.2}" stroke-dashoffset="{off2:.2}" transform="rotate(-90 32 32)"/>"##,
            p.extra_a
        ));
    }
    if p.arc_a > 0.002 {
        s.push_str(&format!(
            r##"<circle cx="32" cy="32" r="26" fill="none" stroke="{mode}" stroke-opacity="{:.3}" stroke-width="3.4" stroke-linecap="round" stroke-dasharray="{c1:.2}" stroke-dashoffset="{off1:.2}" transform="rotate(-90 32 32)"/>"##,
            p.arc_a
        ));
    }
    if p.head_a > 0.002 {
        s.push_str(&format!(
            r##"<g opacity="{:.3}" transform="rotate({:.2} 32 32)"><circle cx="32" cy="6" r="2.6" fill="{mode}" stroke="{bubble}" stroke-width="1.4"/></g>"##,
            p.head_a, p.head_deg
        ));
    }
    if let Some((scale, op)) = p.ripple {
        if op > 0.002 {
            let tx = 32.0 * (1.0 - scale);
            s.push_str(&format!(
                r##"<circle cx="32" cy="32" r="24" fill="none" stroke="{mode}" stroke-opacity="{op:.3}" stroke-width="1.3" transform="translate({tx:.2} {tx:.2}) scale({scale:.4})"/>"##
            ));
        }
    }
    s.push_str("</svg>");
    s
}

/// 光栅倍率：2~3 倍超采样保证半透明边、细弧和 1px 描边锐利。
const BALL_SS: f32 = 3.0;

fn rasterize_ball_png(svg: &str) -> Option<Vec<u8>> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(svg, &opt).ok()?;
    let sz = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(sz.width().max(1), sz.height().max(1))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

fn ball_png_key(d: f32, dark: bool, mode_rgb: u32, soft_a: f32, p: &RingPaint) -> String {
    let q = |v: f32, step: f32| (v / step).round() as i32;
    let (rs, ro) = p.ripple.unwrap_or((0.0, 0.0));
    format!(
        "d={d:.2}|dark={}|mode={mode_rgb:06x}|soft={}|track={:06x}|ta={}|tw={}|top={}|ar={}|aa={}|er={}|ea={}|hd={}|ha={}|rs={}|ro={}",
        dark as u8,
        q(soft_a, 0.01),
        p.track_rgb,
        q(p.track_a, 0.005),
        q(p.track_w, 0.05),
        q(p.track_op, 0.02),
        q(p.arc_r, 0.004),
        q(p.arc_a, 0.01),
        q(p.extra_r, 0.004),
        q(p.extra_a, 0.01),
        q(p.head_deg, 0.5),
        q(p.head_a, 0.01),
        q(rs, 0.008),
        q(ro, 0.008),
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
    format!("{}…", &s[..end])
}

fn capsule_texts(f: &FloatBallFrame) -> (String, String, String) {
    let mode_name = f.mode.label().to_string();
    let count = match f.mode {
        BallMode::Normal => format!("共 {} 条", f.count),
        _ => format!("{} 项待粘贴", f.count),
    };
    let line = match &f.head {
        None => {
            if f.mode == BallMode::Normal {
                "暂无记录".to_string()
            } else {
                "队列为空".to_string()
            }
        }
        Some(h) => {
            let prefix = if f.mode == BallMode::Normal {
                "最新"
            } else {
                "下一个"
            };
            let mut s = format!("{} · {}", prefix, h.kind.label());
            if !f.show_type {
                s.push_str(" · ");
                s.push_str(&truncate_chars(&h.title, 13));
            }
            s
        }
    };
    (mode_name, count, line)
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

fn capsule_width(mode_name: &str, count: &str, line: &str) -> f32 {
    let row1 = 6.0 + 6.0 + text_w(mode_name, 11.0) + 6.0 + 10.0 + text_w(count, 10.0);
    let row2 = text_w(line, 10.5);
    (row1.max(row2) + 20.0 + 2.0).clamp(150.0, CAPSULE_MAX_W)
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
    if f.show_type {
        return icon_el(head.kind.icon(), fg2_c, 1.0, icon_sz);
    }
    let small = f.size == BallSize::Small;
    match head.kind {
        BallKind::Image => {
            if let Some(thumb_img) = thumb {
                let sz = lerp(1.8, 2.2, normal_mix) * em_v * cs;
                let (tile_c, tile_a) = tile_bg(dark);
                let (h2_c, h2_a) = hair2(dark);
                return div()
                    .relative()
                    .w(px(sz))
                    .h(px(sz))
                    .rounded(px(sz / 2.0))
                    .overflow_hidden()
                    .bg(col(tile_c, tile_a))
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(0.0), col(h2_c, h2_a)).spread_radius(px(1.0)),
                        BoxShadow::new(px(0.0), px(0.22 * em_v * cs), col(0x000000, 0.16))
                            .blur_radius(px(0.5 * em_v * cs)),
                    ])
                    .child(
                        img(thumb_img.clone())
                            .w(px(sz))
                            .h(px(sz))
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
                            .shadow(vec![
                                BoxShadow::new(px(0.0), px(0.0), col(0xffffff, 0.26))
                                    .spread_radius(px(1.0))
                                    .inset(),
                                BoxShadow::new(px(0.0), px(0.25 * em_v * cs), col(0x000000, 0.12))
                                    .blur_radius(px(0.5 * em_v * cs))
                                    .inset(),
                            ]),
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

fn badge_el(
    f: &FloatBallFrame,
    em_v: f32,
    mode_rgb: u32,
    dark: bool,
    bump_scale: f32,
) -> AnyElement {
    let text = if f.count > 99 {
        "99+".to_string()
    } else {
        f.count.to_string()
    };
    let is_wide = text.len() >= 3;
    let fs = (0.74 * em_v).max(10.0 * (em_v / f.size.em()));
    let padx = if is_wide { 0.42 * em_v } else { 0.46 * em_v };
    let min_w = 1.72 * em_v;
    let h = 1.62 * em_v;
    let bw = (text_w(&text, fs) + 2.0 * padx).max(min_w);
    let bs = bump_scale;
    let bw_v = bw * bs;
    let h_v = h * bs;
    let fs_v = fs * bs;
    let right_off = if is_wide { -5.0 } else { -3.0 } * (em_v / f.size.em());
    let bottom_off = -2.0 * (em_v / f.size.em());
    let right = right_off + (bw_v - bw) / 2.0;
    let bottom = bottom_off + (h_v - h) / 2.0;
    let (edge_c, edge_a) = widget_edge(dark);
    let _ = (edge_c, edge_a);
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
        .bg(paint(mode_rgb))
        .shadow(vec![
            BoxShadow::new(px(0.0), px(0.0), paint(bubble_ring(dark)))
                .spread_radius(px(0.17 * em_v * bs)),
            BoxShadow::new(px(0.0), px(0.32 * em_v * bs), col(0x08101e, 0.30))
                .blur_radius(px(0.7 * em_v * bs)),
        ])
        .child(
            div()
                .font_family(font_mono())
                .text_size(px(fs_v))
                .font_weight(FontWeight(700.0))
                .line_height(px(fs_v))
                .text_color(paint(ink_on_mode(dark)))
                .whitespace_nowrap()
                .child(text),
        )
        .into_any_element()
}

fn capsule_el(
    f: &FloatBallFrame,
    em_v: f32,
    d_v: f32,
    vs: f32,
    cap_t: f32,
    mode_rgb: u32,
    dark: bool,
) -> Option<AnyElement> {
    if cap_t <= 0.002 {
        return None;
    }
    let (mode_name, count, line) = capsule_texts(f);
    let w = capsule_width(&mode_name, &count, &line);
    let scale = 0.97 + 0.03 * cap_t;
    let cap_w = w * vs * scale;
    let cap_h = 49.05 * vs * scale;
    let right = -2.0 * vs;
    let bottom = d_v + CAPSULE_GAP * vs - (1.0 - cap_t) * 4.0 * vs;
    let (edge_c, edge_a) = widget_edge(dark);
    let pad_x = 10.0 * vs * scale;
    let pad_t = 8.0 * vs * scale;
    let pad_b = 9.0 * vs * scale;
    let f1 = 11.0 * vs * scale;
    let f2 = 10.0 * vs * scale;
    let f3 = 10.5 * vs * scale;
    let dot = 6.0 * vs * scale;
    let (msoft_hex, msoft_a) = (mode_rgb, mode_soft_a(dark, f.mode));
    let el = div()
        .absolute()
        .right(px(right))
        .bottom(px(bottom))
        .w(px(cap_w))
        .h(px(cap_h))
        .pt(px(pad_t))
        .pb(px(pad_b))
        .px(px(pad_x))
        .rounded(px(11.0 * vs * scale))
        .bg(col(mock_bg(dark), 0.97))
        .border_1()
        .border_color(col(edge_c, edge_a))
        .shadow(vec![
            BoxShadow::new(px(0.0), px(14.0 * vs * scale), col(0x040c18, 0.30))
                .blur_radius(px(30.0 * vs * scale)),
            BoxShadow::new(px(0.0), px(2.0 * vs * scale), col(0x040c18, 0.14))
                .blur_radius(px(6.0 * vs * scale)),
        ])
        .opacity(cap_t)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0 * vs * scale))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(dot))
                        .h(px(dot))
                        .rounded(px(dot / 2.0))
                        .bg(paint(mode_rgb))
                        .shadow(vec![BoxShadow::new(px(0.0), px(0.0), col(msoft_hex, msoft_a))
                            .spread_radius(px(2.5 * vs * scale))]),
                )
                .child(
                    div()
                        .font_family(font_ui())
                        .text_size(px(f1))
                        .font_weight(FontWeight(650.0))
                        .line_height(px(f1 * 1.35))
                        .text_color(paint(fg(dark)))
                        .whitespace_nowrap()
                        .child(mode_name),
                )
                .child(div().flex_1().min_w(px(0.0)))
                .child(
                    div()
                        .pl(px(10.0 * vs * scale))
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
                .mt(px(3.0 * vs * scale))
                .w_full()
                .font_family(font_ui())
                .text_size(px(f3))
                .line_height(px(f3 * 1.35))
                .text_color(paint(fg3(dark)))
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(line),
        );
    Some(el.into_any_element())
}

// ---------------------------------------------------------------------------
// Entity
// ---------------------------------------------------------------------------

pub struct FloatBall {
    frame: FloatBallFrame,
    visible: bool,
    /// 当前落位（承载窗左上角，物理像素）：同位置的重复帧不再挪窗。
    placed: Option<(i32, i32)>,
    /// 一次按下-松开会话进行中（防重复起轮询）。
    pressing: bool,
    hovered: bool,
    raw: isize,
    evt_tx: mpsc::Sender<AppEvt>,
    thumb_image: Option<Arc<Image>>,
    /// 整颗球体（底+环）真彩 PNG 的缓存键与位图；参数量化不变就复用，避免每帧光栅。
    ball_key: String,
    ball_image: Option<Arc<Image>>,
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
    pulse: Option<PulseAnim>,
    swap: Option<SwapAnim>,
    nod: Option<Instant>,
    bump: Option<Instant>,
    animating: bool,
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
                        BallOp::Show { dark, x, y } => {
                            crate::gpui_float::show_balloon(raw, dark, x, y, BALLOON_W, BALLOON_H);
                        }
                        BallOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        // 常驻低频轮询：① 透明区命中测试放行后 GPUI 收不到 mouse-leave，靠全局光标位置判定悬停/离开；
        // ② 普通模式 4.4s 呼吸与实时数据驱动的环形刷新需要一个时基。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let cont = this
                    .update(cx, |ui, cx| {
                        if !ui.visible {
                            return true;
                        }
                        if let Some(hovered) = crate::gpui_float::cursor_over_ball(raw) {
                            ui.set_hover(hovered, cx);
                        }
                        cx.notify();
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
        let c = mode.color(dark);
        Self {
            frame: FloatBallFrame {
                dark,
                accent: 0x139493,
                ..Default::default()
            },
            visible: false,
            placed: None,
            pressing: false,
            hovered: false,
            raw,
            evt_tx,
            thumb_image: None,
            ball_key: String::new(),
            ball_image: None,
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
            pulse: None,
            swap: None,
            nod: None,
            bump: None,
            animating: false,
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
        let arc_target = if frame.count == 0 { 0.0 } else { 1.0 };
        self.arc_op = Tween::at(arc_target);
        let r = (frame.count as f32 / 20.0).clamp(0.0, 1.0);
        let er = ((frame.count.saturating_sub(20)) as f32 / 80.0).clamp(0.0, 1.0);
        self.arc_ratio = Tween::at(r);
        self.extra_ratio = Tween::at(er);
        self.extra_op = Tween::at(if frame.count > 20 { 0.56 } else { 0.0 });
        self.head_angle = Tween::at(if frame.mode == BallMode::Fifo {
            r * 360.0
        } else {
            0.0
        });
        let c = frame.mode.color(frame.dark);
        self.color_from = c;
        self.color_to = c;
        self.color_mix = Tween::at(1.0);
        self.pulse = None;
        self.swap = None;
        self.nod = None;
        self.bump = None;
    }

    fn advance_anim(&mut self, prev: &FloatBallFrame, frame: &FloatBallFrame, now: Instant) {
        let normal_target = if frame.mode == BallMode::Normal { 1.0 } else { 0.0 };
        self.mode_mix = self.mode_mix.retarget(now, normal_target, 220.0);

        let c = frame.mode.color(frame.dark);
        if c != self.color_to || prev.dark != frame.dark {
            let cur = self.current_color(now);
            self.color_from = cur;
            self.color_to = c;
            self.color_mix = Tween::new(0.0, 1.0, now, 200.0);
        }

        let arc_target = if frame.count == 0 { 0.0 } else { 1.0 };
        self.arc_op = self.arc_op.retarget(now, arc_target, 220.0);
        let r = (frame.count as f32 / 20.0).clamp(0.0, 1.0);
        let er = ((frame.count.saturating_sub(20)) as f32 / 80.0).clamp(0.0, 1.0);
        self.arc_ratio = self.arc_ratio.retarget(now, r, 380.0);
        self.extra_ratio = self.extra_ratio.retarget(now, er, 380.0);
        let extra_target = if frame.count > 20 { 0.56 } else { 0.0 };
        self.extra_op = self.extra_op.retarget(now, extra_target, 220.0);
        let angle = if frame.mode == BallMode::Fifo {
            r * 360.0
        } else {
            0.0
        };
        self.head_angle = self.head_angle.retarget(now, angle, 380.0);

        if frame.pulse_seq != prev.pulse_seq {
            self.pulse = Some(PulseAnim {
                start: now,
                in_: frame.pulse_in,
            });
        }
        if frame.swap_seq != prev.swap_seq {
            self.swap = Some(SwapAnim {
                start: now,
                from_bottom: frame.swap_from_bottom,
            });
            self.nod = None;
        }
        if frame.nod_seq != prev.nod_seq {
            self.nod = Some(now);
            self.swap = None;
        }
        if frame.bump_seq != prev.bump_seq {
            self.bump = Some(now);
        }
    }

    fn update_capsule_target(&mut self, now: Instant) {
        let target = if self.hovered && !self.frame.popup_open {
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
        #[cfg(windows)]
        crate::gpui_float::set_ball_hit_size(frame.size);

        if !show {
            self.visible = false;
            self.placed = None;
            self.pressing = false;
            self.hovered = false;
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
        let size_changed = prev.size != frame.size;
        if !was_visible || self.placed != Some((wx, wy)) || size_changed {
            self.visible = true;
            self.placed = Some((wx, wy));
            ops.push(BallOp::Show {
                dark: frame.dark,
                x: wx,
                y: wy,
            });
        } else {
            self.visible = true;
        }
        self.kick_animation(cx);
        cx.notify();
    }

    fn set_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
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

    fn has_active_anim(&self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        let running = |start: Instant, dur: f32| anim_elapsed_ms(start, now) < dur;
        self.mode_mix.active(now)
            || self.arc_op.active(now)
            || self.extra_op.active(now)
            || self.arc_ratio.active(now)
            || self.extra_ratio.active(now)
            || self.head_angle.active(now)
            || self.color_mix.active(now)
            || self.hover_t.active(now)
            || self.press_t.active(now)
            || self.capsule_t.active(now)
            || self
                .pulse
                .map(|p| running(p.start, if p.in_ { 480.0 } else { 580.0 }))
                .unwrap_or(false)
            || self
                .swap
                .map(|s| running(s.start, 280.0))
                .unwrap_or(false)
            || self.nod.map(|s| running(s, 320.0)).unwrap_or(false)
            || self.bump.map(|s| running(s, 280.0)).unwrap_or(false)
    }

    fn kick_animation(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.animating || !self.has_active_anim(now) {
            return;
        }
        self.animating = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let cont = this
                    .update(cx, |ui, cx| {
                        let now = Instant::now();
                        if ui.has_active_anim(now) {
                            cx.notify();
                            true
                        } else {
                            ui.animating = false;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !cont {
                    break;
                }
            }
        })
        .detach();
    }

    fn begin_press(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.pressing || self.raw == 0 {
            return;
        }
        self.pressing = true;
        let now = Instant::now();
        self.press_t = self.press_t.retarget(now, 1.0, 200.0);
        self.kick_animation(cx);
        cx.notify();

        let raw = self.raw;
        let size = self.frame.size;
        let (sx, sy) = crate::gpui_float::cursor_pos();
        let (ox, oy) = crate::gpui_float::window_origin(raw);
        // mac：窗口服务器原生拖动（跟手）；其余平台下面的轮询里逐帧挪窗。
        #[cfg(target_os = "macos")]
        crate::mac_win::begin_native_drag(raw, 0);
        let _ = window;
        let evt_tx = self.evt_tx.clone();
        cx.spawn(async move |this, cx| {
            let mut last = (ox, oy);
            let mut dragged = false;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let (cx_, cy_) = crate::gpui_float::cursor_pos();
                let (dx, dy) = (cx_ - sx, cy_ - sy);
                if !crate::float_ball::is_click(dx, dy) {
                    dragged = true;
                }
                if !cfg!(target_os = "macos") && dragged && (ox + dx, oy + dy) != last {
                    last = (ox + dx, oy + dy);
                    crate::gpui_float::queue_window_move(raw, last.0, last.1);
                }
                if !crate::gpui_float::left_button_down() {
                    break;
                }
            }
            if cfg!(target_os = "macos") {
                last = crate::gpui_float::window_origin(raw);
                dragged = dragged || !crate::float_ball::is_click(last.0 - ox, last.1 - oy);
            }
            let _ = this.update(cx, |ui, cx| {
                let now = Instant::now();
                ui.pressing = false;
                ui.press_t = ui.press_t.retarget(now, 0.0, 200.0);
                if dragged {
                    ui.placed = Some(last);
                }
                ui.kick_animation(cx);
                cx.notify();
            });
            let evt = if dragged {
                let (bx, by) = crate::gpui_float::ball_origin_from_window(last.0, last.1, size);
                AppEvt::FloatBallMoved(bx, by)
            } else {
                let (bx, by) = crate::gpui_float::ball_origin_from_window(ox, oy, size);
                AppEvt::FloatBallClick(bx, by)
            };
            if evt_tx.send(evt).is_err() {
                eprintln!("悬浮球：事件发送失败（逻辑线程已退出）");
            }
        })
        .detach();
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

        // 脉冲涟漪
        let ripple = self.pulse.and_then(|p| {
            let dur = if p.in_ { 480.0 } else { 580.0 };
            let u = (anim_elapsed_ms(p.start, now) / dur).clamp(0.0, 1.0);
            if anim_elapsed_ms(p.start, now) >= dur {
                return None;
            }
            let e = ease_design(u);
            if p.in_ {
                Some((1.36 - 0.52 * e, 0.5 * (1.0 - e)))
            } else {
                Some((0.84 + 0.5 * e, 0.62 * (1.0 - e)))
            }
        });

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
            Some(s) if anim_elapsed_ms(s, now) < 280.0 => {
                let u = (anim_elapsed_ms(s, now) / 280.0).clamp(0.0, 1.0);
                if u < 0.4 {
                    1.0 + 0.16 * ease_design(u / 0.4)
                } else {
                    1.16 - 0.16 * ease_design((u - 0.4) / 0.6)
                }
            }
            _ => 1.0,
        };
        let content_scale = swap_scale * nod_scale;

        // 外环
        let breathe_phase = (anim_elapsed_ms(self.born, now) / 4400.0) % 1.0;
        let breathe = 0.75 - 0.25 * (2.0 * std::f32::consts::PI * breathe_phase).cos();
        let (rt_c, rt_a) = ring_track(dark);
        let track_rgb = mix_hex(rt_c, mode_rgb, normal_mix);
        let track_a = lerp(rt_a, mode_line_a(dark, f.mode), normal_mix);
        let track_w = 3.4 - 1.2 * normal_mix;
        let track_op = lerp(1.0, breathe, normal_mix);
        let ring_paint = RingPaint {
            track_rgb,
            track_a,
            track_w,
            track_op,
            arc_r,
            arc_a: arc_op * queue_mix,
            extra_r,
            extra_a: extra_op * queue_mix,
            head_deg,
            head_a: arc_op * queue_mix,
            ripple,
        };
        let ring_sz = d_v * 1.06;
        let soft_a = mode_soft_a(dark, f.mode);
        let png_key = ball_png_key(d, dark, mode_rgb, soft_a, &ring_paint);
        if png_key != self.ball_key {
            let svg = ball_svg(d, dark, mode_rgb, soft_a, &ring_paint);
            if let Some(bytes) = rasterize_ball_png(&svg) {
                self.ball_image = Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
                self.ball_key = png_key;
            }
        }

        // 阴影（内高光已画进 PNG，这里只负责球体外投影与展开态 2px 模式描边）
        let mut shadows: Vec<BoxShadow> = if dark {
            vec![
                BoxShadow::new(px(0.0), px(18.0 * vs), col(0x000000, 0.55))
                    .blur_radius(px(36.0 * vs)),
                BoxShadow::new(px(0.0), px(2.0 * vs), col(0x000000, 0.40))
                    .blur_radius(px(6.0 * vs)),
            ]
        } else {
            vec![
                BoxShadow::new(px(0.0), px(14.0 * vs), col(0x091424, 0.24))
                    .blur_radius(px(30.0 * vs)),
                BoxShadow::new(px(0.0), px(2.0 * vs), col(0x091424, 0.13))
                    .blur_radius(px(6.0 * vs)),
            ]
        };
        if f.popup_open {
            shadows.push(
                BoxShadow::new(px(0.0), px(0.0), col(mode_rgb, mode_line_a(dark, f.mode)))
                    .spread_radius(px(2.0 * vs)),
            );
        }

        // 环心
        let pw = lerp(2.3, 2.55, normal_mix) * em_v;
        let ph = lerp(2.2, 2.4, normal_mix) * em_v;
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
                cx.listener(|this, _, window, cx| {
                    this.begin_press(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .w(px(d_v))
                    .h(px(d_v))
                    .rounded(px(d_v / 2.0))
                    .shadow(shadows)
                    .children(self.ball_image.clone().map(|bitmap| {
                        img(bitmap)
                            .absolute()
                            .left(px((d_v - ring_sz) / 2.0))
                            .top(px((d_v - ring_sz) / 2.0))
                            .w(px(ring_sz))
                            .h(px(ring_sz))
                            .object_fit(ObjectFit::Contain)
                    })),
            )
            .child(center_col);

        if f.mode != BallMode::Normal {
            wrapper = wrapper.child(badge_el(&f, em_v, mode_rgb, dark, bump_scale));
        }
        let cap_t = self.capsule_t.value(now);
        if let Some(cap) = capsule_el(&f, em_v, d_v, vs, cap_t, mode_rgb, dark) {
            wrapper = wrapper.child(cap);
        }

        div().size_full().child(wrapper).into_any_element()
    }
}

impl Render for FloatBall {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_inner(cx)
    }
}

#[cfg(test)]
mod ball_png_tests {
    use super::{ball_svg, rasterize_ball_png, BallSize, RingPaint};

    fn preview_one(
        name: &str,
        dark: bool,
        mode_rgb: u32,
        soft_a: f32,
        p: RingPaint,
    ) {
        let d = BallSize::Medium.diameter();
        let svg = ball_svg(d, dark, mode_rgb, soft_a, &p);
        let png = rasterize_ball_png(&svg).expect("悬浮环 PNG 光栅应成功");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "应为合法 PNG");
        assert!(png.len() > 1000, "PNG 不应为空壳");
        if let Ok(dir) = std::env::var("CLIPX_BALL_PREVIEW_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                std::path::Path::new(&dir).join(format!("ball_preview_{name}.png")),
                &png,
            );
        }
    }

    #[test]
    fn ball_png_preview() {
        preview_one(
            "normal_light",
            false,
            0x56606c,
            0.12,
            RingPaint {
                track_rgb: 0x56606c,
                track_a: 0.30,
                track_w: 2.2,
                track_op: 1.0,
                arc_r: 0.0,
                arc_a: 0.0,
                extra_r: 0.0,
                extra_a: 0.0,
                head_deg: 0.0,
                head_a: 0.0,
                ripple: None,
            },
        );
        preview_one(
            "fifo_light",
            false,
            0xa35c12,
            0.13,
            RingPaint {
                track_rgb: 0x0f1928,
                track_a: 0.10,
                track_w: 3.4,
                track_op: 1.0,
                arc_r: 0.7,
                arc_a: 1.0,
                extra_r: 0.3,
                extra_a: 0.56,
                head_deg: 252.0,
                head_a: 1.0,
                ripple: None,
            },
        );
        preview_one(
            "lifo_light",
            false,
            0x1f63bc,
            0.12,
            RingPaint {
                track_rgb: 0x0f1928,
                track_a: 0.10,
                track_w: 3.4,
                track_op: 1.0,
                arc_r: 0.7,
                arc_a: 1.0,
                extra_r: 0.0,
                extra_a: 0.0,
                head_deg: 0.0,
                head_a: 1.0,
                ripple: Some((1.2, 0.3)),
            },
        );
    }
}