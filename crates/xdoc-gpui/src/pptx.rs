//! PPT / PPTX 版式渲染：把 `xdoc_model::pptx::Slide.layout/objects`
//! 画成按预览宽度缩放的幻灯片卡片。
//!
//! 有 `layout` 的页走绝对坐标版式（背景/母版装饰/形状/图片/表格/组合/文本），
//! 没有版式的页（例如旧 `.ppt` 文本抽取）仍回退到按页分组的文字流。
//! 文本走 [`SelectableStyledText`]，支持窗口级拖选与复制。

use std::ops::Range;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use xdoc_model::docx::{Align, StyledParagraph, StyledRun, TableBlock};
use xdoc_model::pptx::{
    Deck, Fill, Frame, Geometry, Line, Slide, SlideObject, TextAnchor, pptx_total_slide_count,
    pptx_visible_slide_indices,
};

use crate::{DocTheme, ImageProvider, ImageState, SelectableStyledText};

fn rgb(c: u32) -> Rgba {
    gpui_kit::rgb(c & 0x00FF_FFFF)
}

fn hsla_rgb(c: u32) -> Hsla {
    gpui_kit::rgba(((c & 0x00FF_FFFF) << 8) | 0xFF).into()
}

fn fill_bg(f: Fill) -> Rgba {
    match f {
        Fill::Solid(c) => rgb(c),
        Fill::Gradient { from, .. } => rgb(from),
        Fill::None => rgb(0xFFFFFF),
    }
}

fn fill_luma(f: Fill) -> f32 {
    let c = match f {
        Fill::Solid(c) => c,
        Fill::Gradient { from, .. } => from,
        Fill::None => return 1.0,
    };
    let r = ((c >> 16) & 0xFF) as f32;
    let g = ((c >> 8) & 0xFF) as f32;
    let b = (c & 0xFF) as f32;
    (0.299 * r + 0.587 * g + 0.114 * b) / 255.0
}

/// 幻灯片默认文字色：由页面底色决定，避免宿主深色主题下白底幻灯片出现浅色字。
fn slide_text_color(fill: Fill) -> Hsla {
    if fill_luma(fill) < 0.45 {
        hsla_rgb(0xF8FAFC)
    } else {
        hsla_rgb(0x111827)
    }
}

fn next_order(ord: &mut u64) -> u64 {
    *ord = ord.saturating_add(1);
    *ord
}

fn slide_plain_context(deck: &Deck, slide_idx: usize) -> (usize, usize) {
    let para_idx: usize = deck.slides[..slide_idx]
        .iter()
        .map(|s| s.paragraphs.len())
        .sum();
    let text_cursor = deck.para_starts.get(para_idx).copied().unwrap_or(0);
    (para_idx, text_cursor)
}

/// 渲染整个演示文稿，按预览可用宽度 `width` 缩放每一页（px）。
pub fn render_pptx_deck(
    deck: &Deck,
    hits: &[Range<usize>],
    theme: &DocTheme,
    width: f32,
    images: &dyn ImageProvider,
) -> Vec<AnyElement> {
    let width = width.max(160.0);
    let total = pptx_total_slide_count(deck);
    let visible = pptx_visible_slide_indices(deck);
    let mut out: Vec<AnyElement> = Vec::with_capacity(visible.len());
    let mut ord = 0u64;

    for slide_idx in visible {
        let slide = &deck.slides[slide_idx];
        let (mut para_idx, mut text_cursor) = slide_plain_context(deck, slide_idx);
        if slide.layout.is_some() {
            out.push(render_layout_slide(
                deck,
                slide,
                hits,
                theme,
                width,
                total,
                &mut text_cursor,
                &mut ord,
                images,
            ));
        } else {
            out.push(render_text_slide(
                deck,
                slide,
                hits,
                theme,
                &mut para_idx,
                &mut ord,
            ));
        }
    }
    out
}

/// 渲染单张可见幻灯片（虚拟滚动用：只画当前视口附近的页，不一次铺全篇）。
///
/// `visible_idx` 是 [`xdoc_model::pptx::pptx_visible_slide_indices`] 中的下标。
/// 文本元素 id / 阅读序按页稳定偏移，滚动回收后重新渲染仍保持跨页选区顺序。
pub fn render_pptx_slide(
    deck: &Deck,
    visible_idx: usize,
    hits: &[Range<usize>],
    theme: &DocTheme,
    width: f32,
    images: &dyn ImageProvider,
) -> Option<AnyElement> {
    let width = width.max(160.0);
    let visible = pptx_visible_slide_indices(deck);
    let &slide_idx = visible.get(visible_idx)?;
    let slide = &deck.slides[slide_idx];
    let total = pptx_total_slide_count(deck);
    let (mut para_idx, mut text_cursor) = slide_plain_context(deck, slide_idx);
    let mut ord = ((visible_idx as u64) + 1) << 32;
    Some(if slide.layout.is_some() {
        render_layout_slide(
            deck,
            slide,
            hits,
            theme,
            width,
            total,
            &mut text_cursor,
            &mut ord,
            images,
        )
    } else {
        render_text_slide(
            deck,
            slide,
            hits,
            theme,
            &mut para_idx,
            &mut ord,
        )
    })
}

fn render_text_slide(
    deck: &Deck,
    slide: &Slide,
    hits: &[Range<usize>],
    theme: &DocTheme,
    para_idx: &mut usize,
    ord: &mut u64,
) -> AnyElement {
    let mut body = v_flex()
        .w_full()
        .pt(px(10.))
        .pb(px(4.))
        .gap(px(2.))
        .child(
            div()
                .w_full()
                .pb(px(4.))
                .border_b_1()
                .border_color(theme.border_soft)
                .text_xs()
                .text_color(theme.text_tertiary)
                .child(match slide.notes_of {
                    Some(n) => format!("备注（第 {n} 页）"),
                    None => format!("第 {} 页", slide.number),
                }),
        );
    for (k, para) in slide.paragraphs.iter().enumerate() {
        let start = deck.para_starts.get(*para_idx + k).copied().unwrap_or(0);
        let spans = local_hit_spans(para, start, hits, theme);
        let is_title = k == 0;
        let size = if is_title { 20.0 } else { 16.0 };
        let o = next_order(ord);
        body = body.child(
            div()
                .w_full()
                .py(px(2.))
                .text_size(px(size))
                .line_height(px(if is_title { 30.0 } else { 24.0 }))
                .when(is_title, |d| d.font_weight(FontWeight::BOLD))
                .text_color(theme.text_primary)
                .child(SelectableStyledText::new(
                    ("xdoc-pptx-t", o),
                    para.clone(),
                    spans,
                    o,
                )),
        );
    }
    *para_idx += slide.paragraphs.len();
    body.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_layout_slide(
    deck: &Deck,
    slide: &Slide,
    hits: &[Range<usize>],
    theme: &DocTheme,
    width: f32,
    total: usize,
    text_cursor: &mut usize,
    ord: &mut u64,
    images: &dyn ImageProvider,
) -> AnyElement {
    let Some(layout) = slide.layout.as_ref() else {
        return div().into_any_element();
    };
    let aspect = (deck.width_pt / deck.height_pt.max(1.0)).max(0.1);
    let h = width / aspect;
    let scale = width / deck.width_pt.max(1.0);
    let default_text = slide_text_color(layout.background);

    let mut card = div()
        .relative()
        .w(px(width))
        .h(px(h))
        .overflow_hidden()
        .rounded(px(4.))
        .border_1()
        .border_color(theme.border_soft)
        .bg(fill_bg(layout.background));

    for obj in &layout.objects {
        card = card.child(render_obj(
            obj,
            None,
            scale,
            hits,
            theme,
            &deck.plain,
            text_cursor,
            ord,
            images,
            default_text,
            0,
        ));
    }
    for obj in &slide.objects {
        card = card.child(render_obj(
            obj,
            None,
            scale,
            hits,
            theme,
            &deck.plain,
            text_cursor,
            ord,
            images,
            default_text,
            0,
        ));
    }

    let mut wrap = v_flex()
        .w_full()
        .pb(px(10.))
        .child(
            div()
                .w_full()
                .pb(px(4.))
                .text_xs()
                .text_color(theme.text_tertiary)
                .child(format!("第 {} 页 / 共 {} 页", slide.number, total)),
        )
        .child(card);
    if !slide.notes.trim().is_empty() {
        let note_ord = next_order(ord);
        wrap = wrap.child(
            div()
                .w_full()
                .mt(px(6.))
                .px(px(8.))
                .py(px(5.))
                .rounded_sm()
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.surface_raised)
                .child(
                    div()
                        .pb(px(2.))
                        .text_xs()
                        .text_color(theme.text_tertiary)
                        .child("备注"),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(theme.text_secondary)
                        .child(SelectableStyledText::new(
                            ("xdoc-pptx-notes", note_ord),
                            slide.notes.clone(),
                            Vec::new(),
                            note_ord,
                        )),
                ),
        );
    }
    wrap.into_any_element()
}

fn object_frame(o: &SlideObject) -> Frame {
    match o {
        SlideObject::Text { frame, .. }
        | SlideObject::Shape { frame, .. }
        | SlideObject::Picture { frame, .. }
        | SlideObject::Table { frame, .. }
        | SlideObject::Group { frame, .. }
        | SlideObject::Placeholder { frame, .. } => *frame,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_obj(
    o: &SlideObject,
    frame_override: Option<Frame>,
    scale: f32,
    hits: &[Range<usize>],
    theme: &DocTheme,
    plain: &str,
    text_cursor: &mut usize,
    ord: &mut u64,
    images: &dyn ImageProvider,
    default_text: Hsla,
    depth: usize,
) -> AnyElement {
    if depth > 32 {
        return div().into_any_element();
    }
    let f = frame_override.unwrap_or_else(|| object_frame(o));
    if !f.x.is_finite() || !f.y.is_finite() || !f.w.is_finite() || !f.h.is_finite() {
        return div().into_any_element();
    }
    let left = f.x * scale;
    let top = f.y * scale;
    let w = (f.w * scale).max(1.0);
    let h = (f.h * scale).max(1.0);
    let base = div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(w))
        .h(px(h));

    match o {
        SlideObject::Shape {
            geom, fill, line, ..
        } => shape(base, geom, *fill, *line, w, h),
        SlideObject::Text {
            paragraphs,
            anchor,
            inset,
            autofit,
            placeholder,
            ..
        } => {
            let default_pt = match placeholder.as_deref() {
                Some("title" | "ctrTitle") => 32.0,
                Some("body" | "obj" | "subTitle") => 18.0,
                _ => 18.0,
            };
            let body = text_box(
                paragraphs,
                *anchor,
                *inset,
                *autofit,
                scale,
                hits,
                theme,
                plain,
                text_cursor,
                ord,
                default_pt,
                default_text,
            );
            base.overflow_hidden().child(body).into_any_element()
        }
        SlideObject::Picture {
            key,
            data,
            crop,
            rot,
            flip_h,
            flip_v,
            ..
        } => {
            match images.image_box(*key, data, *crop, *rot, *flip_h, *flip_v) {
                ImageState::Ready(img_data) => base
                    .overflow_hidden()
                    .child(img(img_data).w(px(w)).h(px(h)).object_fit(ObjectFit::Fill))
                    .into_any_element(),
                ImageState::Pending => base
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.surface_raised)
                    .into_any_element(),
                ImageState::Failed => {
                    let label = if xdoc_model::image::is_metafile_bytes(data) {
                        "EMF/WMF 矢量图暂不支持预览"
                    } else {
                        "图片无法显示"
                    };
                    base.border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.surface_raised)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_tertiary)
                                .child(label),
                        )
                        .into_any_element()
                }
            }
        }
        SlideObject::Table { table, .. } => {
            table_box(base, table, scale, theme, default_text, ord)
        }
        SlideObject::Group {
            child, children, ..
        } => {
            let kx = if child.w.abs() > 0.01 {
                f.w / child.w
            } else {
                1.0
            };
            let ky = if child.h.abs() > 0.01 {
                f.h / child.h
            } else {
                1.0
            };
            let mut group = base;
            for c in children {
                let mut cf = object_frame(c);
                cf.x = f.x + (cf.x - child.x) * kx;
                cf.y = f.y + (cf.y - child.y) * ky;
                cf.w *= kx;
                cf.h *= ky;
                group = group.child(render_obj(
                    c,
                    Some(cf),
                    scale,
                    hits,
                    theme,
                    plain,
                    text_cursor,
                    ord,
                    images,
                    default_text,
                    depth + 1,
                ));
            }
            group.into_any_element()
        }
        SlideObject::Placeholder { label, .. } => base
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.surface_raised)
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(theme.text_tertiary)
            .child(label.clone())
            .into_any_element(),
    }
}

fn shape(base: Div, geom: &Geometry, fill: Fill, line: Option<Line>, w: f32, h: f32) -> AnyElement {
    if matches!(geom, Geometry::Line) {
        return base
            .h(px(line.map_or(1.5, |l| l.width.max(0.75))))
            .bg(rgb(line.map_or(0x808080, |l| l.color)))
            .into_any_element();
    }
    let mut d = base.bg(fill_bg(fill));
    match geom {
        Geometry::RoundRect => d = d.rounded(px((w.min(h) * 0.12).max(2.0))),
        Geometry::Ellipse => d = d.rounded(px(w.min(h) * 0.5)),
        _ => {}
    }
    if let Some(l) = line {
        d = d.border_1().border_color(rgb(l.color));
    }
    d.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn text_box(
    paragraphs: &[StyledParagraph],
    anchor: TextAnchor,
    inset: [f32; 4],
    autofit: Option<f32>,
    scale: f32,
    hits: &[Range<usize>],
    theme: &DocTheme,
    plain: &str,
    text_cursor: &mut usize,
    ord: &mut u64,
    default_pt: f32,
    default_text: Hsla,
) -> AnyElement {
    let k = autofit
        .filter(|v| v.is_finite() && *v > 0.05 && *v <= 1.0)
        .unwrap_or(1.0);
    let mut body = v_flex()
        .w_full()
        .h_full()
        .pl(px(inset[0].max(0.0) * scale))
        .pt(px(inset[1].max(0.0) * scale))
        .pr(px(inset[2].max(0.0) * scale))
        .pb(px(inset[3].max(0.0) * scale))
        .gap(px(2.0 * scale));
    body = match anchor {
        TextAnchor::Top => body.justify_start(),
        TextAnchor::Center => body.justify_center(),
        TextAnchor::Bottom => body.justify_end(),
    };
    for p in paragraphs {
        let text = p.text();
        if text.trim().is_empty() {
            body = body.child(div().h(px((8.0 * scale).max(2.0))));
            continue;
        }
        let from = (*text_cursor).min(plain.len());
        let key = text.trim();
        let lead = text.len().saturating_sub(text.trim_start().len());
        let start = plain[from..].find(key).map(|i| from + i).unwrap_or(from);
        let mut next = start.saturating_add(key.len()).min(plain.len());
        while next > 0 && !plain.is_char_boundary(next) {
            next -= 1;
        }
        *text_cursor = next;
        let hit_ranges: Vec<Range<usize>> = hits
            .iter()
            .filter_map(|h| {
                let a = h.start.checked_sub(start)?;
                let b = h.end.checked_sub(start)?;
                if b > a && b <= key.len() {
                    let a = a + lead;
                    let b = b + lead;
                    (a <= text.len()
                        && b <= text.len()
                        && text.is_char_boundary(a)
                        && text.is_char_boundary(b))
                    .then_some(a..b)
                } else {
                    None
                }
            })
            .collect();

        let max_pt = p
            .runs
            .iter()
            .map(|r| r.size_pt)
            .fold(0.0f32, f32::max);
        let size_pt = if max_pt > 0.0 { max_pt } else { default_pt };
        // 幻灯片坐标单位就是 pt，卡片宽 `width` 对应 `deck.width_pt`；
        // 字号（同样是 pt）随同一比例缩放，直接乘 scale 才能与形状框对齐。
        let px_size = (size_pt * k * scale).clamp(6.0, 400.0);
        let bold = p.runs.iter().any(|r| r.bold);
        let align = p.align;
        let line_spacing = if p.line_spacing > 0.0 {
            p.line_spacing
        } else {
            1.2
        };

        let mut spans = Vec::new();
        let mut cursor = 0usize;
        for r in &p.runs {
            let len = r.text.len();
            if len == 0 {
                continue;
            }
            let run_start = cursor;
            let run_end = cursor + len;
            cursor = run_end;
            let base_style = run_style(r);
            let mut cuts = vec![run_start, run_end];
            for h in &hit_ranges {
                let a = h.start.max(run_start);
                let b = h.end.min(run_end);
                if b > a {
                    cuts.push(a);
                    cuts.push(b);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                if b <= a {
                    continue;
                }
                let mut st = base_style.clone();
                if hit_ranges.iter().any(|h| h.start <= a && h.end >= b) {
                    st.background_color = Some(theme.hit_bg);
                    st.color = Some(theme.hit_fg);
                }
                let has_style = st.font_weight.is_some()
                    || st.font_style.is_some()
                    || st.underline.is_some()
                    || st.strikethrough.is_some()
                    || st.color.is_some()
                    || st.background_color.is_some();
                if has_style {
                    spans.push((a..b, st));
                }
            }
        }
        let o = next_order(ord);
        let mut line = div()
            .w_full()
            .text_size(px(px_size))
            .line_height(px(px_size * line_spacing))
            .text_color(default_text)
            .when(bold, |d| d.font_weight(FontWeight::BOLD))
            .when(p.space_before > 0.0, |d| d.pt(px(p.space_before * scale)))
            .child(SelectableStyledText::new(
                ("xdoc-pptx-p", o),
                text.clone(),
                spans,
                o,
            ));
        line = match align {
            Align::Center => line.flex().justify_center(),
            Align::Right => line.flex().justify_end(),
            _ => line,
        };
        body = body.child(line);
    }
    body.into_any_element()
}

fn run_style(r: &StyledRun) -> HighlightStyle {
    let mut s = HighlightStyle::default();
    if r.bold {
        s.font_weight = Some(FontWeight::BOLD);
    }
    if r.italic {
        s.font_style = Some(FontStyle::Italic);
    }
    if r.underline {
        s.underline = Some(UnderlineStyle {
            color: None,
            thickness: px(1.0),
            wavy: false,
        });
    }
    if r.strike {
        s.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.0),
            color: None,
        });
    }
    if let Some(c) = r.color {
        s.color = Some(hsla_rgb(c));
    }
    s
}

fn table_box(
    base: Div,
    table: &TableBlock,
    scale: f32,
    theme: &DocTheme,
    default_text: Hsla,
    ord: &mut u64,
) -> AnyElement {
    let mut body = v_flex().w_full().h_full();
    let px_size = (12.0 * scale).clamp(6.0, 40.0);
    for row in &table.rows {
        let mut line = h_flex().w_full().flex_1().min_h(px(0.));
        let mut col = 0usize;
        for cell in row {
            let span = cell.colspan.max(1);
            let grow = if table.col_weights.is_empty() {
                span as f32
            } else {
                (0..span)
                    .map(|k| table.col_weights.get(col + k).copied().unwrap_or(0.0))
                    .sum::<f32>()
                    .max(0.05)
            };
            let mut cell_el = div()
                .flex_grow(grow)
                .flex_basis(px(0.))
                .min_w_0()
                .h_full()
                .border_1()
                .border_color(theme.border_soft)
                .px(px(4.0 * scale))
                .py(px(2.0 * scale))
                .text_size(px(px_size))
                .line_height(px(px_size * 1.25))
                .text_color(default_text)
                .overflow_hidden();
            if let Some(shading) = cell.shading {
                cell_el = cell_el.bg(rgb(shading));
            }
            if cell.paragraphs.is_empty() {
                cell_el = cell_el.child(div().h(px(px_size)));
            } else {
                for p in &cell.paragraphs {
                    let text = p.text();
                    if text.is_empty() {
                        continue;
                    }
                    let o = next_order(ord);
                    cell_el = cell_el.child(SelectableStyledText::new(
                        ("xdoc-pptx-p", o),
                        text,
                        Vec::new(),
                        o,
                    ));
                }
            }
            line = line.child(cell_el);
            col += span;
        }
        body = body.child(line);
    }
    base.child(body).into_any_element()
}

fn local_hit_spans(
    text: &str,
    start: usize,
    hits: &[Range<usize>],
    theme: &DocTheme,
) -> Vec<(Range<usize>, HighlightStyle)> {
    hits.iter()
        .filter_map(|h| {
            let a = h.start.checked_sub(start)?;
            let b = h.end.checked_sub(start)?;
            if b > a
                && b <= text.len()
                && text.is_char_boundary(a)
                && text.is_char_boundary(b)
            {
                Some((
                    a..b,
                    HighlightStyle {
                        background_color: Some(theme.hit_bg),
                        color: Some(theme.hit_fg),
                        ..Default::default()
                    },
                ))
            } else {
                None
            }
        })
        .collect()
}