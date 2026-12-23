//! 流式富文本渲染器：docx / md / pptx 共用（块模型 → GPUI 元素树）。
//!
//! 设计要点：
//! - 段落级样式：对齐、左缩进、首行缩进、段前后距、行距、标题字号。
//! - run 级样式：粗体/斜体/下划线/颜色/命中底色（GPUI `HighlightStyle` 全支持）。
//! - 命中高亮：调用方给 `plain` 的字节区间，这里按块映射到段内偏移。
//! - 表格：行×列网格，边框 + 单元格内段落。
//!
//! 不支持：per-run 字号（GPUI HighlightStyle 无 font_size）、分页。
//! 浮动图：按 anchor + offset_px 做近似偏移（非完整 Word 环绕排版）。

use std::ops::Range;

use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use xdoc_model::docx::{Align, DocxBlock, DocxDoc, StyledParagraph, StyledRun, TableBlock};
use crate::{DocTheme, ImageProvider, ImageState, SelectableStyledText};

/// 文档内可选中文本的阅读序分配器。块级渲染按块号播种（高位），块内递增，
/// 保证跨块顺序稳定且不同虚拟列表块不会撞车。
#[derive(Default)]
struct OrderCounter(u64);

impl OrderCounter {
    fn seeded(n: u64) -> Self {
        Self(n.saturating_mul(1_000_000))
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.saturating_add(1);
        self.0
    }
}

/// 正文基准字号（px）。Word 默认 12pt ≈ 16px（96 DPI 逻辑像素）。
const BASE_PX: f32 = 16.0;
/// 标题字号（px），按级别 1..=6。
fn heading_px(level: u8) -> f32 {
    match level {
        1 => BASE_PX * 1.9,
        2 => BASE_PX * 1.55,
        3 => BASE_PX * 1.3,
        4 => BASE_PX * 1.15,
        5 => BASE_PX * 1.05,
        _ => BASE_PX,
    }
}

/// 渲染 docx 的单个块（虚拟列表用：ListState 按需调用，不一次铺全文）。
pub fn render_docx_block(
    doc: &DocxDoc,
    index: usize,
    hit_ranges: &[Range<usize>],
    theme: &DocTheme,
    images: &dyn ImageProvider,
) -> AnyElement {
    let Some(block) = doc.blocks.get(index) else {
        return div().into_any_element();
    };
    let start = doc.block_starts.get(index).copied().unwrap_or(0);
    let mut ord = OrderCounter::seeded(index as u64);
    match block {
        DocxBlock::Paragraph(p) => render_paragraph(p, start, hit_ranges, theme, &mut ord),
        DocxBlock::Table(t) => render_table(t, start, hit_ranges, theme, &mut ord),
        DocxBlock::Image(ib) => render_docx_image(ib, theme, images),
        DocxBlock::Section(label) => div()
            .w_full()
            .pt(px(14.))
            .pb(px(4.))
            .border_t_1()
            .border_color(theme.border_soft)
            .text_xs()
            .text_color(theme.text_tertiary)
            .child(label.clone())
            .into_any_element(),
    }
}

// ---------------------------------------------------------------------------
// docx 内嵌图片（块级渲染 + 后台解码）
// ---------------------------------------------------------------------------
//
// 解码由 `crate::ui::async_image` 在后台线程完成：可见块每帧重渲染时只查
// 一次缓存，没解码好就画同尺寸占位，滚动不会被 JPEG/PNG 卡住。

/// 图片无法显示时的占位块（解码失败 / 超像素预算）。
fn image_placeholder(alt: Option<&str>, theme: &DocTheme) -> AnyElement {
    let label = match alt.map(str::trim).filter(|a| !a.is_empty()) {
        Some(alt) => format!("图片无法显示（{alt}）"),
        None => "图片无法显示".to_string(),
    };
    div()
        .w_full()
        .my(px(4.))
        .py(px(10.))
        .px(px(12.))
        .rounded_sm()
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.surface_raised)
        .text_xs()
        .text_color(theme.text_tertiary)
        .child(label)
        .into_any_element()
}

/// 图片正在后台解码时的占位：尺寸与最终图片一致，解码完成后不跳版式。
fn image_pending(w: f32, h: f32, theme: &DocTheme) -> AnyElement {
    div()
        .w(px(w))
        .h(px(h))
        .max_w_full()
        .rounded_sm()
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.surface_raised)
        .into_any_element()
}

/// 渲染 docx 内嵌图片：按版面尺寸（正文宽内等比收敛），带图注（替代文字）。
/// 浮动锚定图用 offset_px 做近似左右/上下偏移，并加左边框区分 inline。
fn render_docx_image(block: &xdoc_model::docx::ImageBlock, theme: &DocTheme, images: &dyn ImageProvider) -> AnyElement {
    // data 为空 = 解析侧判超像素预算，直接占位，不做解码。
    if block.data.is_empty() {
        return image_placeholder(block.alt.as_deref(), theme);
    }

    // 版面尺寸 → 显示尺寸：宽度压到正文宽（≈720px），高度上限 640px，
    // 全程等比，避免一页只有半张图。占位与真图共用这套尺寸。
    const MAX_W: f32 = 720.0;
    const MAX_H: f32 = 640.0;
    let mut w = block.width_px.max(1) as f32;
    let mut h = block.height_px.max(1) as f32;
    if w > MAX_W {
        h *= MAX_W / w;
        w = MAX_W;
    }
    if h > MAX_H {
        w *= MAX_H / h;
        h = MAX_H;
    }

    let mut body = v_flex().w_full().py(px(4.)).gap(px(2.));
    match images.image(block.key, &block.data) {
        ImageState::Ready(decoded) => {
            body = body.child(
                img(decoded)
                    .w(px(w))
                    .h(px(h))
                    .max_w_full()
                    .object_fit(ObjectFit::Contain),
            );
        }
        ImageState::Pending => {
            body = body.child(image_pending(w, h, theme));
        }
        ImageState::Failed => {
            return image_placeholder(block.alt.as_deref(), theme);
        }
    }
    let caption = match (
        block.alt.as_deref().map(str::trim).filter(|a| !a.is_empty()),
        block.anchor,
    ) {
        (Some(alt), true) => Some(format!("浮动 · {alt}")),
        (Some(alt), false) => Some(alt.to_string()),
        (None, true) => Some("浮动图".into()),
        (None, false) => None,
    };
    if let Some(caption) = caption {
        body = body.child(
            div()
                .text_xs()
                .text_color(theme.text_tertiary)
                .child(caption),
        );
    }
    // 浮动图：用 margin 近似 positionH/V（夹紧到合理范围，避免飞出视口）。
    if block.anchor {
        let (dx, dy) = block.offset_px.unwrap_or((0, 0));
        let ml = (dx as f32 / 4.0).clamp(0.0, 240.0);
        let mt = (dy as f32 / 4.0).clamp(0.0, 160.0);
        return div()
            .w_full()
            .ml(px(ml))
            .mt(px(mt))
            .pl(px(8.))
            .border_l_2()
            .border_color(theme.border)
            .child(body)
            .into_any_element();
    }
    body.into_any_element()
}

/// 渲染整篇文档（不做窗口裁剪、不截断）。
/// 正文虚拟列表走 `render_docx_block`；这个函数用于一次性铺全文的路径
/// （例如系统版式开关回退）。`focus_block` 仍保留在签名里以兼容调用方，
/// 但不再据此裁剪内容。
pub fn render_docx(
    doc: &DocxDoc,
    hit_ranges: &[Range<usize>],
    _focus_block: Option<usize>,
    theme: &DocTheme,
    images: &dyn ImageProvider,
) -> Vec<AnyElement> {
    let mut out: Vec<AnyElement> = Vec::with_capacity(doc.blocks.len());
    for i in 0..doc.blocks.len() {
        out.push(render_docx_block(doc, i, hit_ranges, theme, images));
    }
    out
}

// ---------------------------------------------------------------------------
// pptx 幻灯片渲染（按页分组 + 段落 + 命中高亮）
// ---------------------------------------------------------------------------

/// 渲染 pptx：每页一个标题条 + 段落流。命中按 para_starts 映射到段内。
pub fn render_pptx(
    deck: &xdoc_model::pptx::Deck,
    hits: &[Range<usize>],
    theme: &DocTheme,
) -> Vec<AnyElement> {
    let mut out: Vec<AnyElement> = Vec::with_capacity(deck.slides.len() * 4);
    let mut para_idx = 0usize;
    let mut ord = OrderCounter::default();
    for slide in &deck.slides {
        out.push(
            div()
                .w_full()
                .pt(px(10.))
                .pb(px(4.))
                .border_b_1()
                .border_color(theme.border_soft)
                .text_xs()
                .text_color(theme.text_tertiary)
                .child(match slide.notes_of {
                    Some(n) => format!("备注（第 {n} 页）"),
                    None => format!("第 {} 页", slide.number),
                })
                .into_any_element(),
        );
        for para in &slide.paragraphs {
            let start = deck.para_starts.get(para_idx).copied().unwrap_or(0);
            para_idx += 1;
            let spans = simple_spans(para, start, hits, theme);
            // 首段当作标题（PowerPoint 习惯），字号略大。
            let is_title = para_idx == 1
                || slide
                    .paragraphs
                    .first()
                    .is_some_and(|f| std::ptr::eq(f, para));
            let size = if is_title { BASE_PX * 1.25 } else { BASE_PX };
            let o = ord.next();
            out.push(
                div()
                    .w_full()
                    .py(px(2.))
                    .text_size(px(size))
                    .line_height(px(size * 1.55))
                    .when(is_title, |d| d.font_weight(FontWeight::BOLD))
                    .text_color(theme.text_primary)
                    .child(SelectableStyledText::new(
                        ("xdoc-pptx-t", o),
                        para.clone(),
                        spans,
                        o,
                    ))
                    .into_any_element(),
            );
        }
    }
    out
}

// ---------------------------------------------------------------------------
// xlsx 表格网格渲染（对标 AnyTXT：行列标 + 命中格高亮）
// ---------------------------------------------------------------------------

/// 单元格宽度 / 行号列宽度（px）。
pub const SHEET_CELL_W: f32 = 112.0;
pub const SHEET_GUTTER_W: f32 = 46.0;
const CELL_W: f32 = SHEET_CELL_W;
const GUTTER_W: f32 = SHEET_GUTTER_W;
/// 表格单元格正文字号（px，与 `text_xs` 的 0.75rem 对应），用于截断估算。
const SHEET_FONT_PX: f32 = 12.0;

fn sheet_char_width(ch: char, font_px: f32) -> f32 {
    if ch.is_ascii() {
        font_px * 0.62
    } else {
        font_px
    }
}

/// 单元格显示文本：放不下时按估算宽度截断并加省略号。
///
/// 不依赖 `overflow_hidden` + `text_overflow` 的原因：
/// - `overflow_hidden` 会把文字选区的 `content_mask` 缩成 22px 高的小格，
///   GPUI 拖选时 `update_auto_scroll` 误判贴边而自动纵向滚动；
/// - `text_overflow(Truncate)` 截断的是内部 layout，元素文本仍是原文，选区偏移
///   与截断后的字形索引不一致，高亮丢失、复制也可能截错。
/// 直接把可见文本截好再交给选区元素，命中/高亮/复制都一致。
fn fit_sheet_cell_text(text: &str, max_w: f32) -> Option<String> {
    fn text_width(s: &str) -> f32 {
        s.chars().map(|c| sheet_char_width(c, SHEET_FONT_PX)).sum()
    }
    if text_width(text) <= max_w {
        return None;
    }
    let ellipsis_w = sheet_char_width('…', SHEET_FONT_PX);
    let mut out = String::new();
    let mut w = 0.0;
    for ch in text.chars() {
        let cw = sheet_char_width(ch, SHEET_FONT_PX);
        if w + cw + ellipsis_w > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    Some(out)
}

/// 渲染当前 sheet 网格：列标行（固定）+ 虚拟滚动数据区。
/// 数据区用 `uniform_list`，只渲染可见行——上万行 sheet 也不卡。
/// `cx` 用于构造行渲染闭包（闭包只捕获 `Arc<Sheet>`，无逐帧深拷贝）。
/// `hit_words`：当前查询的命中词，用于给命中单元格做**文字级**高亮。
///
/// 滚动范围只覆盖已加载的 `sheet.rows`（兼容既有宿主）。
pub fn render_sheet(
    book: &xdoc_model::xlsx::Workbook,
    theme: &DocTheme,
    selected: Option<(usize, usize)>,
    scroll: &gpui_kit::UniformListScrollHandle,
    hscroll: &gpui_kit::ScrollHandle,
    hit_words: &[String],
    popup_close: Option<std::rc::Rc<dyn Fn(&mut gpui_kit::App)>>,
    popup_max_h: f32,
    on_select_cell: Option<std::rc::Rc<dyn Fn(usize, usize, &mut gpui_kit::Window, &mut gpui_kit::App)>>,
) -> AnyElement {
    render_sheet_inner(
        book,
        theme,
        selected,
        scroll,
        hscroll,
        hit_words,
        popup_close,
        popup_max_h,
        on_select_cell,
        false,
    )
}

/// 渐进式预览用：滚动范围按真实 `total_rows` 展开，首屏未加载的行显示
/// 「…（未加载行）」占位；后台补全整表后由宿主重建 Workbook，同一滚动位置
/// 会直接替换为真实数据。CSV/TSV 的 `total_rows` 含被拆成表头的首行，
/// 仍按 `rows.len()` 计算，避免多出一行占位。
#[allow(clippy::too_many_arguments)]
pub fn render_sheet_progressive(
    book: &xdoc_model::xlsx::Workbook,
    theme: &DocTheme,
    selected: Option<(usize, usize)>,
    scroll: &gpui_kit::UniformListScrollHandle,
    hscroll: &gpui_kit::ScrollHandle,
    hit_words: &[String],
    popup_close: Option<std::rc::Rc<dyn Fn(&mut gpui_kit::App)>>,
    popup_max_h: f32,
    on_select_cell: Option<std::rc::Rc<dyn Fn(usize, usize, &mut gpui_kit::Window, &mut gpui_kit::App)>>,
) -> AnyElement {
    render_sheet_inner(
        book,
        theme,
        selected,
        scroll,
        hscroll,
        hit_words,
        popup_close,
        popup_max_h,
        on_select_cell,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_sheet_inner(
    book: &xdoc_model::xlsx::Workbook,
    theme: &DocTheme,
    selected: Option<(usize, usize)>,
    scroll: &gpui_kit::UniformListScrollHandle,
    hscroll: &gpui_kit::ScrollHandle,
    hit_words: &[String],
    popup_close: Option<std::rc::Rc<dyn Fn(&mut gpui_kit::App)>>,
    popup_max_h: f32,
    on_select_cell: Option<std::rc::Rc<dyn Fn(usize, usize, &mut gpui_kit::Window, &mut gpui_kit::App)>>,
    extend_to_total: bool,
) -> AnyElement {
    let Some(sheet) = book.sheets.get(book.focus_sheet) else {
        return div().into_any_element();
    };
    let cols = sheet.cols().max(1);
    let row_h = 22.0;
    // 横向偏移：行号列用 -hx 反向补偿，视觉上固定在最左侧。
    // 必须夹紧到 [−max, 0]：滚到最右继续滚时会有越界/回弹，直接用原始
    // offset 会把行号列拖着来回闪。
    let hx = {
        let raw = hscroll.offset().x.as_f32();
        let max = hscroll.max_offset().x.as_f32();
        raw.clamp(-max.max(0.0), 0.0)
    };

    // 列标行（固定不滚动）
    let mut head = h_flex()
        .relative()
        .w(px(GUTTER_W + CELL_W * cols as f32))
        .flex_shrink_0();
    head = head.child(div().w(px(GUTTER_W)).h(px(24.)).flex_shrink_0());
    for c in 0..cols {
        // CSV/TSV 第一行作表头：列头显示真实字段名；xlsx 仍显示列字母。
        let label = sheet
            .header
            .as_ref()
            .and_then(|h| h.get(c))
            .filter(|h| !h.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| xdoc_model::xlsx::col_label(c));
        head = head.child(
            div()
                .w(px(CELL_W))
                .h(px(24.))
                .flex_shrink_0()
                .px_1()
                .flex()
                .items_center()
                .border_r_1()
                .border_b_1()
                .border_color(theme.border_soft)
                .bg(theme.surface_raised)
                .text_xs()
                .text_color(theme.text_tertiary)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        );
    }
    // 左上角：固定在视口最左侧（横向滚动时补偿 hx）。
    head = head.child(
        div()
            .absolute()
            .left(px(-hx))
            .top(px(0.))
            .w(px(GUTTER_W))
            .h(px(24.))
            .border_r_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.surface_raised),
    );

    // 渐进式预览按真实总行数展开滚动范围，未加载行由处理器显示
    // 「…（未加载行）」占位；普通模式维持只按已加载行数滚动。
    let row_count = if extend_to_total && sheet.header.is_none() {
        sheet.total_rows.max(sheet.rows.len())
    } else {
        sheet.rows.len()
    };
    // Sheet 内部 rows/hits 都是 Arc，clone 只加引用计数（每帧不复制大表）。
    let sheet_arc = std::sync::Arc::new(sheet.clone());
    let words: std::sync::Arc<Vec<String>> = std::sync::Arc::new(hit_words.to_vec());
    // 合并单元格：锚点 (r,c) → 横向跨列数；被覆盖格 → 空白占位。
    let mut merge_anchor: std::collections::HashMap<(usize, usize), usize> =
        std::collections::HashMap::new();
    let mut merge_covered: std::collections::HashSet<(usize, usize)> =
        std::collections::HashSet::new();
    for &(r1, c1, r2, c2) in sheet.merges.iter() {
        if c2 > c1 {
            merge_anchor.insert((r1, c1), c2 - c1 + 1);
        }
        for rr in r1..=r2 {
            for cc in c1..=c2 {
                if (rr, cc) != (r1, c1) {
                    merge_covered.insert((rr, cc));
                }
            }
        }
    }
    let merge_anchor = std::sync::Arc::new(merge_anchor);
    let merge_covered = std::sync::Arc::new(merge_covered);
    let tokens_copy = *theme;
    let processor = move |range: std::ops::Range<usize>,
                          _window: &mut gpui_kit::Window,
                          _cx: &mut gpui_kit::App|
          -> Vec<AnyElement> {
        let merge_anchor = merge_anchor.clone();
        let merge_covered = merge_covered.clone();
        let mut out: Vec<AnyElement> = Vec::with_capacity(range.len());
        for r in range {
            let row = sheet_arc.rows.get(r);
            let mut row_el = h_flex()
                .relative()
                .w(px(GUTTER_W + CELL_W * cols as f32))
                .h(px(row_h))
                .flex_shrink_0();
            row_el = row_el.child(div().w(px(GUTTER_W)).h(px(row_h)).flex_shrink_0());
            for c in 0..cols {
                // 合并区域的非锚点格：画空白，保持总宽度不变。
                if merge_covered.contains(&(r, c)) {
                    row_el = row_el.child(
                        div()
                            .w(px(CELL_W))
                            .h(px(row_h))
                            .flex_shrink_0()
                            .border_r_1()
                            .border_b_1()
                            .border_color(tokens_copy.border_soft),
                    );
                    continue;
                }
                let span = merge_anchor.get(&(r, c)).copied().unwrap_or(1).max(1);
                // 只有超出已加载行数（rows 里根本没有这一行）才是真正的未加载；
                // 已加载范围内的空行/样式空行必须正常渲染为空白，不能误标占位。
                let unloaded = r >= sheet_arc.rows.len() && r < sheet_arc.total_rows;
                let text = if unloaded && c == 0 {
                    "…（未加载行）"
                } else {
                    row.and_then(|x| x.get(c)).map(|s| s.as_str()).unwrap_or("")
                };
                // 单元格可见文本：超宽时预先截断并加省略号（详见 fit_sheet_cell_text），
                // 既不使用 overflow_hidden（避免选区 auto-scroll 误触发），也不依赖
                // text_overflow（避免截断 layout 与原文索引错位）。
                let fitted = fit_sheet_cell_text(text, CELL_W * span as f32 - 8.0);
                let text = fitted.as_deref().unwrap_or(text);
                // hits 行主序 → 二分查找（O(log n)，无每帧 HashSet 分配）。
                let is_hit = sheet_arc.hits.binary_search(&(r, c)).is_ok();
                let is_sel = selected == Some((r, c));
                let mut cell = div()
                    .id(SharedString::from(format!("sheet-cell-{r}-{c}")))
                    .w(px(CELL_W * span as f32))
                    .h(px(row_h))
                    .flex_shrink_0()
                    .px_1()
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .border_r_1()
                    .border_b_1()
                    .border_color(tokens_copy.border_soft)
                    .text_xs()
                    .text_color(tokens_copy.text_primary);
                // 直接点单元格也能选中（显示高亮 + 展开浮层）。
                // 点击选中单元格；但如果刚才是在单元格内拖选文字，保留文字选区，不弹格浮层。
                if let Some(cb) = on_select_cell.as_ref() {
                    let cb = cb.clone();
                    cell = cell
                        .cursor_pointer()
                        .on_click(move |_, window, cx| cb(r, c, window, cx));
                }
                if is_sel {
                    // 选中格：主题强调色描边 + 淡底（AnyTXT 的蓝框效果）
                    cell = cell
                        .border_2()
                        .border_color(tokens_copy.accent)
                        .bg(tokens_copy.row_selected);
                }
                // 命中：只高亮**单元格内匹配到的文字**（不再是整格铺底色）；
                // 非空文本都接入窗口选区，支持跨单元格拖选复制。
                let content: AnyElement = if text.is_empty() {
                    text.to_string().into_any_element()
                } else {
                    let spans: Vec<(Range<usize>, HighlightStyle)> = if is_hit {
                        xdoc_model::docx::match_hits_multi(text, &words)
                            .into_iter()
                            .map(|range| {
                                (
                                    range,
                                    HighlightStyle {
                                        color: Some(tokens_copy.hit_fg),
                                        background_color: Some(tokens_copy.hit_bg),
                                        ..Default::default()
                                    },
                                )
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            SelectableStyledText::new(
                                SharedString::from(format!("xdoc-xlsx-t-{r}-{c}")),
                                text.to_string(),
                                spans,
                                (r as u64)
                                    .saturating_mul(1_000_000)
                                    .saturating_add(c as u64 + 1),
                            ),
                        )
                        .into_any_element()
                };
                row_el = row_el.child(cell.child(content));
            }
            // 行号列固定在左侧：横向滚动时用 -hx 抵消（覆盖在单元格之上）。
            row_el = row_el.child(
                div()
                    .absolute()
                    .left(px(-hx))
                    .top(px(0.))
                    .w(px(GUTTER_W))
                    .h(px(row_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_b_1()
                    .border_color(tokens_copy.border_soft)
                    .bg(tokens_copy.surface_raised)
                    .text_xs()
                    .text_color(tokens_copy.text_tertiary)
                    .child(format!("{}", r + 1)),
            );
            // 选中格的展开浮层：挂在行内 → 位置/列宽天然对齐；
            // deferred 让它最后绘制（覆盖下面的行），并盖住原单元格。
            if let Some((sr, sc)) = selected {
                if sr == r {
                    if let Some(cell_text) = row
                        .and_then(|x| x.get(sc))
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        let ranges = xdoc_model::docx::match_hits_multi(cell_text, &words);
                        let addr = format!("{}{}", xdoc_model::xlsx::col_label(sc), r + 1);
                        let cb = popup_close.clone();
                        // 浮层正文同样接入窗口选区：可以按住拖选、双击选词并走
                        // 现有「复制选区 / Ctrl+C」链路。文档序放在独立高段位，
                        // 避免与底层网格同坐标单元格的选区参与者冲突。
                        let popup_order = (1u64 << 62)
                            .saturating_add((r as u64).saturating_mul(1_000_000))
                            .saturating_add(sc as u64 + 1);
                        let body = SelectableStyledText::new(
                            SharedString::from(format!("xdoc-xlsx-popup-t-{r}-{sc}")),
                            cell_text.to_string(),
                            ranges
                                .into_iter()
                                .map(|range| {
                                    (
                                        range,
                                        HighlightStyle {
                                            color: Some(gpui_kit::rgb(0x111827).into()),
                                            background_color: Some(gpui_kit::rgb(0xFFE58A).into()),
                                            ..Default::default()
                                        },
                                    )
                                })
                                .collect(),
                            popup_order,
                        );
                        let panel = div()
                            .w(px(CELL_W))
                            .max_h(px(popup_max_h.max(row_h * 3.0)))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .occlude()
                            .rounded_sm()
                            .border_2()
                            .border_color(tokens_copy.accent)
                            .bg(gpui_kit::rgb(0xFFFFFF))
                            .text_xs()
                            .text_color(gpui_kit::rgb(0x1F2937))
                            .child(
                                h_flex()
                                    .h(px(row_h))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(4.))
                                    .px_1()
                                    .bg(gpui_kit::rgb(0xF3F4F6))
                                    .border_b_1()
                                    .border_color(gpui_kit::rgb(0xD1D5DB))
                                    .text_color(gpui_kit::rgb(0x374151))
                                    .child(div().flex_1().min_w_0().child(addr))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "sheet-popup-close-{r}-{sc}"
                                            )))
                                            .px_1()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .hover(|d| d.bg(gpui_kit::rgb(0xE5E7EB)))
                                            .child("×")
                                            .on_click(move |_, _, cx| {
                                                if let Some(cb) = &cb {
                                                    cb(cx);
                                                }
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("sheet-popup-body-{r}-{sc}")))
                                    .flex_shrink_0()
                                    .max_h(px((popup_max_h - row_h).max(row_h)))
                                    .overflow_y_scroll()
                                    // 同表格列表：浮层只响应纵向滚动，不把横向滚轮
                                    // 手势转成纵向滚动，避免与底层横向滚动叠加。
                                    .restrict_scroll_to_axis()
                                    .px_1()
                                    .py(px(2.))
                                    .child(body),
                            )
                            .into_any_element();
                        row_el = row_el.child(
                            div()
                                .absolute()
                                .left(px(GUTTER_W + CELL_W * sc as f32))
                                .top(px(0.))
                                .w(px(CELL_W))
                                .child(gpui_kit::deferred(panel)),
                        );
                    }
                }
            }
            out.push(row_el.into_any_element());
        }
        out
    };

    let total_w = GUTTER_W + CELL_W * cols as f32;
    let mut list = uniform_list("sheet-rows", row_count, processor);
    // 表格的纵向行列表嵌在横向滚动容器里：必须锁轴，否则 Shift+滚轮产生的
    // 横向 delta 会在纵向列表里回退成纵向滚动（GPUI 对单轴纵向容器会把
    // x delta 映射为 y delta），导致横向滚动的同时表格也上下跟着滚。
    // UniformList 没有 StatefulInteractiveElement 的便捷方法，直接改基础样式。
    list.style().restrict_scroll_to_axis = Some(true);
    let list = list
        .track_scroll(scroll)
        .w(px(total_w))
        .flex_1()
        .min_h_0();

    // 表格区：同一块 host 里叠三层（都相对 host 定位）：
    //   1) 横向滚动容器（表头 + 数据行一起左右滚）
    //   2) 横向滚动条（必须在滚动容器之外，否则会随内容一起滚走）
    //   3) 纵向滚动条（同样在滚动容器之外；top(24) 与表头同高，
    //      这样 Scrollbar::viewport_from_layout 拿到的视口正好是数据区）
    div()
        .relative()
        .w_full()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(
            div()
                .id("sheet-hscroll")
                .size_full()
                .track_scroll(hscroll)
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(
                    v_flex()
                        .w(px(total_w))
                        .h_full()
                        .min_h_0()
                        .child(head)
                        .child(list),
                ),
        )
        .child(
            div()
                .absolute()
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.))
                .h(px(12.))
                .child(
                    // 用 Scrollbar 组件 + viewport_from_layout：与文本预览同一套，
                    // 内置 .horizontal_scrollbar() 在嵌套虚拟列表里拿不到真实视口。
                    Scrollbar::horizontal(hscroll)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always)
                        .styles(|styles| {
                            styles
                                .track(|style| style.bg(theme.border_soft))
                                .thumb(|style| style.bg(theme.text_tertiary))
                                .thumb_hover(|style| style.bg(theme.text_secondary))
                                .thumb_active(|style| style.bg(theme.accent))
                        }),
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(24.))
                .right(px(0.))
                .bottom(px(12.))
                .w(px(12.))
                .child(
                    Scrollbar::vertical(scroll)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always)
                        .styles(|styles| {
                            styles
                                .track(|style| style.bg(theme.border_soft))
                                .thumb(|style| style.bg(theme.text_tertiary))
                                .thumb_hover(|style| style.bg(theme.text_secondary))
                                .thumb_active(|style| style.bg(theme.accent))
                        }),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// md 渲染（与 docx 共用版式与命中映射）
// ---------------------------------------------------------------------------

/// 渲染 md 块模型。命中区间是 `doc.plain` 的字节坐标，按块映射到段内。
pub fn render_md(
    doc: &xdoc_model::markdown::MdDoc,
    hit_ranges: &[Range<usize>],
    theme: &DocTheme,
) -> Vec<AnyElement> {
    (0..doc.blocks.len())
        .map(|i| render_md_block(doc, i, hit_ranges, theme))
        .collect()
}

/// 单个 md 块（虚拟列表按块渲染用；命中区间是 plain 字节坐标）。
pub fn render_md_block(
    doc: &xdoc_model::markdown::MdDoc,
    ix: usize,
    hit_ranges: &[Range<usize>],
    theme: &DocTheme,
) -> AnyElement {
    use xdoc_model::markdown::MdBlock;
    let block = &doc.blocks[ix];
    let start = doc.block_starts.get(ix).copied().unwrap_or(0);
    let mut ord = OrderCounter::seeded(ix as u64);
    let el: AnyElement = match block {
            MdBlock::Heading { level, text } => {
                let px_size = heading_px(*level);
                let spans = simple_spans(text, start, hit_ranges, theme);
                let o = ord.next();
                div()
                    .w_full()
                    .pt(px(10.))
                    .pb(px(4.))
                    .text_size(px(px_size))
                    .line_height(px(px_size * 1.45))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.text_primary)
                    .child(SelectableStyledText::new(
                        ("xdoc-md-t", o),
                        text.clone(),
                        spans,
                        o,
                    ))
                    .into_any_element()
            }
            MdBlock::Paragraph { text } => {
                let spans = simple_spans(text, start, hit_ranges, theme);
                let o = ord.next();
                div()
                    .w_full()
                    .py(px(3.))
                    .text_size(px(BASE_PX))
                    .line_height(px(BASE_PX * 1.6))
                    .text_color(theme.text_primary)
                    .child(SelectableStyledText::new(
                        ("xdoc-md-t", o),
                        text.clone(),
                        spans,
                        o,
                    ))
                    .into_any_element()
            }
            MdBlock::Code { lang, text } => {
                let spans = simple_spans(text, start, hit_ranges, theme);
                let o = ord.next();
                let mut body = v_flex()
                    .w_full()
                    .my(px(4.))
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border_soft);
                if !lang.is_empty() {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_color(theme.text_tertiary)
                            .pb(px(2.))
                            .child(lang.clone()),
                    );
                }
                body.child(
                    div()
                        .text_size(px(BASE_PX * 0.9))
                        .line_height(px(BASE_PX * 1.45))
                        .font_family("Consolas")
                        .text_color(theme.text_primary)
                        .child(SelectableStyledText::new(
                            ("xdoc-md-t", o),
                            text.clone(),
                            spans,
                            o,
                        )),
                )
                .into_any_element()
            }
            MdBlock::List { ordered, items } => {
                let mut list = v_flex().w_full().py(px(2.)).gap(px(2.));
                let mut off = start;
                let mut num = 0usize;
                for item in items.iter() {
                    // `\u{1}` 前缀表示嵌套深度（解析器为保持顺序与父编号连续而压平）。
                    let depth = item.bytes().take_while(|&b| b == 1).count();
                    let text = &item[depth..];
                    let marker = if depth > 0 {
                        "•".to_string()
                    } else if *ordered {
                        num += 1;
                        format!("{num}.")
                    } else {
                        "•".to_string()
                    };
                    let spans = simple_spans(text, off, hit_ranges, theme);
                    let o = ord.next();
                    let indent = 8.0 + depth as f32 * 16.0;
                    list = list.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(6.))
                            .pl(px(indent))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(18.))
                                    .text_size(px(BASE_PX))
                                    .text_color(theme.text_tertiary)
                                    .child(marker),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(BASE_PX))
                                    .line_height(px(BASE_PX * 1.55))
                                    .text_color(theme.text_primary)
                                    .child(SelectableStyledText::new(
                                        ("xdoc-md-t", o),
                                        text.to_string(),
                                        spans,
                                        o,
                                    )),
                            ),
                    );
                    off += text.len() + 1;
                }
                list.into_any_element()
            }
            MdBlock::Table { headers, rows } => {
                let mut table = v_flex()
                    .w_full()
                    .my(px(6.))
                    .border_1()
                    .border_color(theme.border);
                let mut off = start;
                let mut head = h_flex().w_full();
                for hcell in headers {
                    let spans = simple_spans(hcell, off, hit_ranges, theme);
                    head = head.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .border_r_1()
                            .border_b_1()
                            .border_color(theme.border_soft)
                            .bg(theme.surface_raised)
                            .text_size(px(BASE_PX * 0.92))
                            .font_weight(FontWeight::BOLD)
                            .child({
                                let o = ord.next();
                                SelectableStyledText::new(
                                    ("xdoc-md-t", o),
                                    hcell.clone(),
                                    spans,
                                    o,
                                )
                            }),
                    );
                    off += hcell.len() + 1;
                }
                table = table.child(head);
                for row in rows {
                    let mut r = h_flex().w_full();
                    for cell in row {
                        let spans = simple_spans(cell, off, hit_ranges, theme);
                        r = r.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .border_r_1()
                                .border_b_1()
                                .border_color(theme.border_soft)
                                .text_size(px(BASE_PX * 0.92))
                                .child({
                                    let o = ord.next();
                                    SelectableStyledText::new(
                                        ("xdoc-md-t", o),
                                        cell.clone(),
                                        spans,
                                        o,
                                    )
                                }),
                        );
                        off += cell.len() + 1;
                    }
                    table = table.child(r);
                }
                table.into_any_element()
            }
            MdBlock::Rule => div()
                .w_full()
                .my(px(8.))
                .h(px(1.))
                .bg(theme.border_soft)
                .into_any_element(),
    };
    el
}

/// 单段纯文本 + 命中高亮（md 没有 run 级样式，只需命中覆盖）。
fn simple_spans(
    text: &str,
    plain_start: usize,
    hits: &[Range<usize>],
    theme: &DocTheme,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut spans = Vec::new();
    for h in hits {
        let a = h.start.saturating_sub(plain_start);
        let b = h.end.saturating_sub(plain_start);
        if b > a && b <= text.len() && text.is_char_boundary(a) && text.is_char_boundary(b) {
            spans.push((
                a..b,
                HighlightStyle {
                    background_color: Some(theme.hit_bg),
                    color: Some(theme.hit_fg),
                    ..Default::default()
                },
            ));
        }
    }
    spans
}

/// 段落列表标记前缀（"1. " / "• "），无标记返回 None。
fn list_prefix(p: &StyledParagraph) -> Option<String> {
    p.list_level?;
    let label = p.list_label.as_deref().unwrap_or("").trim();
    if label.is_empty() {
        if p.list_ordered {
            None
        } else {
            Some("• ".to_string())
        }
    } else {
        Some(format!("{label} "))
    }
}

fn render_paragraph(
    p: &StyledParagraph,
    plain_start: usize,
    hits: &[Range<usize>],
    theme: &DocTheme,
    ord: &mut OrderCounter,
) -> AnyElement {
    let body = p.text();
    if body.trim().is_empty() {
        // 空段保留一点垂直间距（Word 里的空行）。
        let h = (BASE_PX * 0.6).max(4.0);
        return div().h(px(h)).w_full().into_any_element();
    }

    let is_heading = p.heading.is_some();
    let font_px = match p.heading {
        Some(lv) => heading_px(lv),
        None => {
            // 段内最大字号（pt→px），用于正文里的大字强调。
            let max_pt = p.runs.iter().map(|r| r.size_pt).fold(0.0f32, f32::max);
            if max_pt > 0.0 {
                (max_pt * 4.0 / 3.0).clamp(BASE_PX * 0.75, BASE_PX * 2.2)
            } else {
                BASE_PX
            }
        }
    };

    // 列表标记（Word 自动编号 / 项目符号）：渲染时作为前缀，命中区间整体右移。
    let prefix = list_prefix(p);
    let shift = prefix.as_deref().map(|s| s.len()).unwrap_or(0);
    let text = match &prefix {
        Some(pf) => format!("{pf}{body}"),
        None => body.clone(),
    };

    // 命中区间转到段内坐标（只保留落在本段、边界合法的）。
    let hit_ranges: Vec<Range<usize>> = hits
        .iter()
        .filter_map(|h| {
            let a = h.start.saturating_sub(plain_start);
            let b = h.end.saturating_sub(plain_start);
            if b > a && b <= body.len() && body.is_char_boundary(a) && body.is_char_boundary(b) {
                Some((a + shift)..(b + shift))
            } else {
                None
            }
        })
        .collect();

    // 关键：GPUI 的 compute_runs 按顺序消费 highlights，**假设严格有序且不重叠**。
    // 若把「run 整段样式」和「命中局部样式」直接堆在一起，区间重叠会让它把
    // ix 回退、总长度算错（文字重复、高亮丢失）。这里按 run 边界切分，
    // 命中样式覆盖 run 样式，保证输出有序不重叠。
    let mut spans: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    if shift > 0 {
        spans.push((
            0..shift,
            HighlightStyle {
                color: Some(theme.text_secondary),
                ..Default::default()
            },
        ));
    }
    let mut cursor = shift;
    for run in &p.runs {
        let len = run.text.len();
        if len == 0 {
            continue;
        }
        let run_start = cursor;
        let run_end = cursor + len;
        cursor = run_end;
        let base = run_highlight_style(run, theme);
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
            let mut st = base.clone();
            if hit_ranges.iter().any(|h| h.start <= a && h.end >= b) {
                st.background_color = Some(theme.hit_bg);
                st.color = Some(theme.hit_fg);
            }
            if st.font_weight.is_some()
                || st.font_style.is_some()
                || st.underline.is_some()
                || st.color.is_some()
                || st.background_color.is_some()
            {
                spans.push((a..b, st));
            }
        }
    }

    let o = ord.next();
    let styled = SelectableStyledText::new(("xdoc-docx-t", o), text, spans, o);
    let mut el = div()
        .w_full()
        .text_size(px(font_px))
        .line_height(px(font_px * p.line_spacing.max(1.0) * 1.5))
        .text_color(theme.text_primary)
        .child(styled);

    if is_heading {
        el = el.font_weight(FontWeight::BOLD);
    }
    if p.indent_left > 0.0 {
        el = el.pl(px(p.indent_left * 4.0 / 3.0));
    }
    if p.indent_first.abs() > 0.01 {
        // 首行缩进：GPUI 无 text-indent，用左侧 padding 近似（悬挂缩进不处理）。
        let v = p.indent_first * 4.0 / 3.0;
        if v > 0.0 {
            el = el.pl(px(p.indent_left * 4.0 / 3.0 + v));
        }
    }
    if p.space_before > 0.0 {
        el = el.pt(px(p.space_before * 4.0 / 3.0));
    }
    if p.space_after > 0.0 {
        el = el.pb(px(p.space_after * 4.0 / 3.0));
    }
    if let Some(level) = p.list_level {
        el = el.pl(px(16.0 + level as f32 * 18.0));
    }
    match p.align {
        Align::Center => el = el.text_center(),
        Align::Right => el = el.text_right(),
        Align::Both | Align::Left => {}
    }
    el.into_any_element()
}

fn run_highlight_style(run: &StyledRun, theme: &DocTheme) -> HighlightStyle {
    let mut style = HighlightStyle::default();
    if run.bold {
        style.font_weight = Some(FontWeight::BOLD);
    }
    if run.italic {
        style.font_style = Some(FontStyle::Italic);
    }
    if run.underline {
        style.underline = Some(UnderlineStyle {
            color: None,
            thickness: px(1.0),
            wavy: false,
        });
    }
    if run.strike {
        style.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.0),
            color: None,
        });
    }
    if let Some(rgb) = run.color {
        let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
        let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
        let b = (rgb & 0xFF) as f32 / 255.0;
        style.color = Some(gpui_kit::hsla(r, g, b, 1.0));
    }
    let _ = theme;
    style
}

fn render_table(
    t: &TableBlock,
    plain_start: usize,
    hits: &[Range<usize>],
    theme: &DocTheme,
    ord: &mut OrderCounter,
) -> AnyElement {
    let mut table = v_flex().w_full().border_1().border_color(theme.border);
    let mut off = plain_start;
    for row in &t.rows {
        let mut row_el = h_flex().w_full();
        let mut col = 0usize;
        for cell in row {
            // 跨列：flex_grow 按网格列权重求和；无权重时按 colspan 均分。
            let span = cell.colspan.max(1);
            let grow = if t.col_weights.is_empty() {
                span as f32
            } else {
                (0..span)
                    .map(|k| t.col_weights.get(col + k).copied().unwrap_or(0.0))
                    .sum::<f32>()
                    .max(0.05)
            };
            let mut cell_el = div()
                .flex_grow(grow)
                .flex_basis(px(0.))
                .min_w_0()
                .px_2()
                .py_1()
                .border_r_1()
                .border_b_1()
                .border_color(theme.border_soft);
            if let Some(rgb) = cell.shading {
                let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
                let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
                let b = (rgb & 0xFF) as f32 / 255.0;
                cell_el = cell_el.bg(gpui_kit::hsla(r, g, b, 1.0));
            }
            if cell.paragraphs.is_empty() {
                cell_el = cell_el.child(div().h(px(BASE_PX)));
            } else {
                for p in &cell.paragraphs {
                    let el = render_paragraph(p, off, hits, theme, ord);
                    off += p.text().len() + 1;
                    cell_el = cell_el.child(el);
                }
            }
            row_el = row_el.child(cell_el);
            col += span;
        }
        table = table.child(row_el);
        off += 1;
    }
    table.into_any_element()
}

#[cfg(test)]
mod sheet_fit_tests {
    use super::{fit_sheet_cell_text, sheet_char_width, SHEET_FONT_PX};

    fn est_w(s: &str) -> f32 {
        s.chars().map(|c| sheet_char_width(c, SHEET_FONT_PX)).sum()
    }

    #[test]
    fn short_text_is_not_truncated() {
        assert_eq!(fit_sheet_cell_text("试卷ID", 104.0), None);
        assert_eq!(fit_sheet_cell_text("", 104.0), None);
        assert_eq!(fit_sheet_cell_text("800001", 104.0), None);
    }

    #[test]
    fn long_cjk_text_fits_width_with_ellipsis() {
        let fitted = fit_sheet_cell_text("高二物理同步练习001", 104.0).expect("超宽应截断");
        assert_eq!(fitted, "高二物理同步练…");
        assert!(est_w(&fitted) <= 104.0);
    }

    #[test]
    fn ascii_uses_narrow_advance() {
        // ASCII 按 0.62em 估算：12 个 ASCII 字符约 74.4px，小于 104px 不截断；
        // 18 个约 111.6px 超宽，应截断并满足宽度上限。
        assert_eq!(fit_sheet_cell_text("123456789012", 104.0), None);
        let fitted = fit_sheet_cell_text("123456789012345678", 104.0).expect("超宽应截断");
        assert!(fitted.ends_with('…'));
        assert!(est_w(&fitted) <= 104.0);
    }

    #[test]
    fn exactly_at_limit_is_untouched() {
        // 8 个 CJK = 96px <= 96px，刚好放下不截断。
        assert_eq!(fit_sheet_cell_text("高二物理同步练习", 96.0), None);
        // 上限 95px 时 7 字+省略号=96px 超限，只能放 6 字+省略号=84px。
        let fitted = fit_sheet_cell_text("高二物理同步练习", 95.0).expect("应截断");
        assert_eq!(fitted, "高二物理同步…");
        assert!(est_w(&fitted) <= 95.0);
    }
}
