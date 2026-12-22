//! ODF（OpenDocument）结构化解析：`odt` / `ods` / `odp`。
//!
//! ODF 是 ZIP + XML：`content.xml` 的 `office:body` 下分别是
//! `office:text` / `office:spreadsheet` / `office:presentation`。
//!
//! **刻意复用既有模型**，不再造第四套：
//! - `odt` → [`crate::docx::DocxDoc`]（段落 / 表格 / 列表，样式用 run 表达）
//! - `ods` → [`crate::xlsx::Workbook`]（工作表 / 行 / 单元格 / 合并区）
//! - `odp` → [`crate::pptx::Deck`]（幻灯片 + 绝对坐标文本框）
//!
//! 这样调用方对 ODF 的渲染和命中逻辑与 Office 完全共用，不需要为每种格式写一套 UI，
//! 也不会出现「同一段文字两种口径」——那正是历史上拼音 ü/v 事故的同类隐患。
//!
//! 还原度边界（实测口径）：段落 / 标题层级 / 列表层级 / 表格 / 合并区 / 基本行内样式
//! （粗体、斜体、下划线、字号、颜色）✓；分页、页眉页脚、脚注、文本绕排、
//! 图表 / SmartArt / 公式 / 动画 ✗（降级为文本或忽略）。

use crate::docx::{
    Align, DocxBlock, DocxDoc, StyledParagraph, StyledRun, TableBlock, TableCell,
};
use crate::pptx::{Deck, Frame, Slide, SlideObject, TextAnchor};
use crate::xlsx::{Sheet, Workbook};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// 单个 XML 部件上限（解压后）：防病态文档吃光内存。
const MAX_PART: u64 = 256 * 1024 * 1024;
const MAX_PARTS: usize = 10_000;
/// 行列上限：ODF 里常见 `number-*-repeated="1048576"` 的空尾，必须夹住。
const MAX_ROWS: usize = 200_000;
const MAX_COLS: usize = 4096;

/// 解析结果（按扩展名分派）。
#[derive(Debug, Clone)]
pub enum ParsedOdf {
    Text(DocxDoc),
    Sheet(Workbook),
    Deck(Deck),
}

/// 本模块支持的扩展名。
pub fn supported(ext: &str) -> bool {
    matches!(
        ext,
        "odt" | "ott" | "ods" | "ots" | "odp" | "otp"
    )
}

/// 按扩展名解析 ODF 文档。
pub fn parse(path: &Path) -> Result<ParsedOdf, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "odt" | "ott" => parse_odt(path).map(ParsedOdf::Text),
        "ods" | "ots" => parse_ods(path).map(ParsedOdf::Sheet),
        "odp" | "otp" => parse_odp(path).map(ParsedOdf::Deck),
        other => Err(format!("不是 ODF 扩展名: {other}")),
    }
}

// ─────────────────────── 共用：ZIP 读取 / 属性 / 长度 ───────────────────────

fn read_part(path: &Path, name: &str) -> Result<String, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|e| format!("不是有效的 ODF（ZIP）文件: {e}"))?;
    if zip.len() > MAX_PARTS {
        return Err("ODF 部件数量超过安全上限".into());
    }
    let mut f = zip
        .by_name(name)
        .map_err(|e| format!("缺少 ODF 部件 {name}: {e}"))?;
    if f.size() > MAX_PART {
        return Err(format!("ODF 部件 {name} 超过大小上限"));
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// 取属性值，按**本地名**匹配（ODF 前缀可能变化，不能写死 `text:`/`table:`）。
fn attr(e: &BytesStart<'_>, local: &str) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        if a.key.local_name().as_ref() == local {
            quick_xml::escape::unescape(a.value.as_ref()).ok().map(|v| v.into_owned())
        } else {
            None
        }
    })
}

fn attr_usize(e: &BytesStart<'_>, local: &str) -> Option<usize> {
    attr(e, local).and_then(|v| v.trim().parse().ok())
}

/// ODF 长度 → pt。支持 cm/mm/m/in/pt/pi/pc/px；无单位按 pt。
fn len_pt(v: &str) -> Option<f32> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let (num, unit) = match v.find(|c: char| c.is_alphabetic()) {
        Some(i) => (&v[..i], &v[i..]),
        None => (v, ""),
    };
    let n: f32 = num.trim().parse().ok()?;
    let k = match unit.trim() {
        "cm" => 28.3465,
        "mm" => 2.83465,
        "in" => 72.0,
        "pt" => 1.0,
        "pi" => 12.0,
        "pc" => 16.0,
        "px" => 0.75,
        "" => 1.0,
        _ => return None,
    };
    Some(n * k)
}

fn text_of(t: &quick_xml::events::BytesText<'_>) -> String {
    quick_xml::escape::unescape(t.as_ref()).map(|v| v.into_owned()).unwrap_or_default()
}

fn color_of(v: &str) -> Option<u32> {
    let v = v.trim().trim_start_matches('#');
    if v.len() == 6 {
        u32::from_str_radix(v, 16).ok()
    } else {
        None
    }
}

fn run(text: &str) -> StyledRun {
    StyledRun::plain(text.to_string())
}

// ───────────────────────────── ODT → DocxDoc ─────────────────────────────

#[derive(Default, Clone, Copy)]
struct RunStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    size_pt: Option<f32>,
    color: Option<u32>,
}

/// ODF `text:h` 的 `text:outline-level` → 字号/加粗。
///
/// 模型里没有「标题」概念（docx 也是靠 run 样式表达），所以标题必须落成
/// 加粗 + 相应字号，否则渲染侧会画成普通段落。
fn heading_size(level: usize) -> f32 {
    match level {
        1 => 24.0,
        2 => 20.0,
        3 => 18.0,
        4 => 16.0,
        5 => 14.0,
        _ => 13.0,
    }
}

struct ParaCtx {
    runs: Vec<StyledRun>,
    style: RunStyle,
    style_stack: Vec<RunStyle>,
    align: Align,
    list_level: Option<u8>,
}

impl ParaCtx {
    fn new() -> Self {
        Self {
            runs: Vec::new(),
            style: RunStyle::default(),
            style_stack: Vec::new(),
            align: Align::Left,
            list_level: None,
        }
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.runs.push(StyledRun {
            text: text.to_string(),
            bold: self.style.bold,
            italic: self.style.italic,
            underline: self.style.underline,
            strike: false,
            size_pt: self.style.size_pt.unwrap_or(0.0),
            color: self.style.color,
        });
    }

    fn finish(mut self, heading: usize) -> Option<StyledParagraph> {
        if heading > 0 {
            let size = heading_size(heading);
            let runs = std::mem::take(&mut self.runs);
            for mut r in runs {
                r.bold = true;
                if r.size_pt == 0.0 {
                    r.size_pt = size;
                }
                self.runs.push(r);
            }
        }
        if self.runs.iter().all(|r| r.text.trim().is_empty()) && self.list_level.is_none() {
            return None;
        }
        Some(StyledParagraph {
            runs: self.runs,
            align: self.align,
            list_level: self.list_level,
            ..Default::default()
        })
    }
}

struct TableCtx {
    rows: Vec<Vec<TableCell>>,
    row: Vec<TableCell>,
    cell: Option<Vec<StyledParagraph>>,
    span: usize,
}

/// 收集 `style:text-properties`（可能出现在 `style:style` 里）。
///
/// 单独成函数是因为它既可能写成 `<style:text-properties .../>`（`Event::Empty`），
/// 也可能写成带子节点的形式（`Event::Start`），两条路径必须同一套解析，
/// 否则「粗体在自闭合写法里丢了」这种 bug 会只在部分文档上出现。
fn capture_text_props(e: &BytesStart<'_>, style_def: &mut Option<(String, RunStyle, Option<Align>)>) {
    if let Some((_, st, _)) = style_def.as_mut() {
        if let Some(w) = attr(e, "font-weight") {
            st.bold = matches!(w.as_str(), "bold" | "600" | "700" | "800" | "900");
        }
        if let Some(v) = attr(e, "font-style") {
            st.italic = v == "italic" || v == "oblique";
        }
        if let Some(v) = attr(e, "text-underline-style") {
            st.underline = !v.is_empty() && v != "none";
        }
        if let Some(v) = attr(e, "font-size") {
            st.size_pt = len_pt(&v);
        }
        if let Some(v) = attr(e, "color") {
            st.color = color_of(&v);
        }
    }
}

fn capture_para_props(e: &BytesStart<'_>, style_def: &mut Option<(String, RunStyle, Option<Align>)>) {
    if let Some((_, _, slot)) = style_def.as_mut() {
        if let Some(v) = attr(e, "text-align") {
            *slot = Some(match v.as_str() {
                "center" => Align::Center,
                "end" | "right" => Align::Right,
                "justify" => Align::Both,
                _ => Align::Left,
            });
        }
    }
}

/// 行内叶子元素：空格 / 制表 / 换行。自闭合写法同样要走这里。
fn insert_inline(e: &BytesStart<'_>, local: &str, para: &mut Option<ParaCtx>) {
    let Some(p) = para.as_mut() else { return };
    match local {
        "s" => {
            let n = attr_usize(e, "c").unwrap_or(1).clamp(1, 200);
            p.push_text(&" ".repeat(n));
        }
        "tab" => p.push_text("\t"),
        "line-break" => p.push_text("\n"),
        _ => {}
    }
}

/// 解析 `.odt` / `.ott`。
pub fn parse_odt(path: &Path) -> Result<DocxDoc, String> {
    let xml = read_part(path, "content.xml")?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);

    // 自动样式：ODF 把格式写成具名样式，正文只引用 style-name。
    // `office:automatic-styles` 在 `office:body` 之前，所以单遍即可收集后使用。
    let mut auto_run: HashMap<String, RunStyle> = HashMap::new();
    let mut auto_align: HashMap<String, Align> = HashMap::new();
    let mut style_def: Option<(String, RunStyle, Option<Align>)> = None;

    let mut blocks: Vec<DocxBlock> = Vec::new();
    let mut tables: Vec<TableCtx> = Vec::new();
    let mut para: Option<ParaCtx> = None;
    let mut heading: usize = 0;
    let mut list_depth: u8 = 0;
    let mut path_stack: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Err(e) => return Err(format!("ODF XML 解析失败: {e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                let in_auto = path_stack.iter().any(|p| p == "automatic-styles");
                if local == "style" && in_auto {
                    if let Some(name) = attr(&e, "name") {
                        style_def = Some((name, RunStyle::default(), None));
                    }
                } else if local == "text-properties" {
                    capture_text_props(&e, &mut style_def);
                } else if local == "paragraph-properties" {
                    capture_para_props(&e, &mut style_def);
                } else {
                    match local.as_str() {
                        "h" | "p" => {
                            let mut ctx = ParaCtx::new();
                            if let Some(name) = attr(&e, "style-name") {
                                if let Some(a) = auto_align.get(&name) {
                                    ctx.align = *a;
                                }
                            }
                            heading = if local == "h" {
                                attr_usize(&e, "outline-level").unwrap_or(1).clamp(1, 6)
                            } else {
                                0
                            };
                            if list_depth > 0 {
                                ctx.list_level = Some(list_depth - 1);
                            }
                            para = Some(ctx);
                        }
                        "span" => {
                            if let Some(p) = para.as_mut() {
                                p.style_stack.push(p.style);
                                if let Some(name) = attr(&e, "style-name") {
                                    if let Some(st) = auto_run.get(&name) {
                                        let base = p.style;
                                        p.style = RunStyle {
                                            bold: st.bold || base.bold,
                                            italic: st.italic || base.italic,
                                            underline: st.underline || base.underline,
                                            size_pt: st.size_pt.or(base.size_pt),
                                            color: st.color.or(base.color),
                                        };
                                    }
                                }
                            }
                        }
                        "s" | "tab" | "line-break" => insert_inline(&e, &local, &mut para),
                        "list" => list_depth = list_depth.saturating_add(1),
                        "table" => tables.push(TableCtx {
                            rows: Vec::new(),
                            row: Vec::new(),
                            cell: None,
                            span: 1,
                        }),
                        "table-row" => {
                            if let Some(t) = tables.last_mut() {
                                t.row = Vec::new();
                            }
                        }
                        "table-cell" => {
                            if let Some(t) = tables.last_mut() {
                                t.cell = Some(Vec::new());
                                t.span = attr_usize(&e, "number-columns-spanned")
                                    .unwrap_or(1)
                                    .max(1);
                            }
                        }
                        _ => {}
                    }
                }
                path_stack.push(local);
            }
            Ok(Event::End(e)) => {
                let local = end_name(&e);
                match local.as_str() {
                    "h" | "p" => {
                        if let Some(ctx) = para.take() {
                            let h = heading;
                            heading = 0;
                            if let Some(p) = ctx.finish(h) {
                                // 单元格内的段落归单元格，否则进文档块
                                let in_cell = tables
                                    .last_mut()
                                    .and_then(|t| t.cell.as_mut());
                                if let Some(cell) = in_cell {
                                    cell.push(p);
                                } else {
                                    blocks.push(DocxBlock::Paragraph(p));
                                }
                            }
                        }
                    }
                    "span" => {
                        if let Some(p) = para.as_mut() {
                            if let Some(prev) = p.style_stack.pop() {
                                p.style = prev;
                            }
                        }
                    }
                    "list" => list_depth = list_depth.saturating_sub(1),
                    "table-cell" => {
                        if let Some(t) = tables.last_mut() {
                            if let Some(paras) = t.cell.take() {
                                let cell = TableCell {
                                    colspan: t.span.max(1),
                                    shading: None,
                                    paragraphs: paras,
                                };
                                t.row.push(cell);
                            }
                        }
                    }
                    "table-row" => {
                        if let Some(t) = tables.last_mut() {
                            if !t.row.is_empty() {
                                let row = std::mem::take(&mut t.row);
                                t.rows.push(row);
                            }
                        }
                    }
                    "table" => {
                        if let Some(t) = tables.pop() {
                            let mut rows = t.rows;
                            if !t.row.is_empty() {
                                rows.push(t.row);
                            }
                            if !rows.is_empty() {
                                blocks.push(DocxBlock::Table(TableBlock {
                                    rows,
                                    col_weights: Vec::new(),
                                }));
                            }
                        }
                    }
                    "style" => {
                        if let Some((name, st, align)) = style_def.take() {
                            if st.bold
                                || st.italic
                                || st.underline
                                || st.size_pt.is_some()
                                || st.color.is_some()
                            {
                                auto_run.insert(name.clone(), st);
                            }
                            if let Some(a) = align {
                                auto_align.insert(name, a);
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(pos) = path_stack.iter().rposition(|p| p == &local) {
                    path_stack.truncate(pos);
                }
            }
            Ok(Event::Empty(e)) => {
                // 自闭合元素：ODF 里样式属性、空格、制表、空单元格都常写成
                // `<xxx/>`，走的是 `Empty` 而不是 `Start`/`End`。
                let local = local_name(&e);
                match local.as_str() {
                    "text-properties" => capture_text_props(&e, &mut style_def),
                    "paragraph-properties" => capture_para_props(&e, &mut style_def),
                    "s" | "tab" | "line-break" => insert_inline(&e, &local, &mut para),
                    "table-cell" => {
                        if let Some(t) = tables.last_mut() {
                            let span = attr_usize(&e, "number-columns-spanned")
                                .unwrap_or(1)
                                .max(1);
                            t.row.push(TableCell {
                                colspan: span,
                                shading: None,
                                paragraphs: Vec::new(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(p) = para.as_mut() {
                    p.push_text(&text_of(&t));
                }
            }
            _ => {}
        }
    }

    let (plain, block_starts) = build_plain(&blocks);
    Ok(DocxDoc {
        blocks,
        plain,
        block_starts,
    })
}

/// 生成 `plain` 与 `block_starts`：口径与 docx 解析器一致（块之间 `\n`，
/// 表格行内单元格用 `\t` 分隔），这样命中区间能直接映射到块。
fn build_plain(blocks: &[DocxBlock]) -> (String, Vec<usize>) {
    let mut plain = String::new();
    let mut starts = Vec::with_capacity(blocks.len());
    for block in blocks {
        starts.push(plain.len());
        match block {
            DocxBlock::Paragraph(p) => {
                for r in &p.runs {
                    plain.push_str(&r.text);
                }
                plain.push('\n');
            }
            DocxBlock::Table(t) => {
                for row in &t.rows {
                    for (i, cell) in row.iter().enumerate() {
                        if i > 0 {
                            plain.push('\t');
                        }
                        for p in &cell.paragraphs {
                            for r in &p.runs {
                                plain.push_str(&r.text);
                            }
                        }
                    }
                    plain.push('\n');
                }
            }
            _ => {}
        }
    }
    (plain, starts)
}

// ───────────────────────────── ODS → Workbook ─────────────────────────────

struct SheetCtx {
    name: String,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Option<String>,
    col: usize,
    span_cols: usize,
    span_rows: usize,
    row_repeat: usize,
    col_repeat: usize,
    merges: Vec<(usize, usize, usize, usize)>,
    cols: usize,
}

impl SheetCtx {
    fn new(name: String) -> Self {
        Self {
            name,
            rows: Vec::new(),
            row: Vec::new(),
            cell: None,
            col: 0,
            span_cols: 1,
            span_rows: 1,
            row_repeat: 1,
            col_repeat: 1,
            merges: Vec::new(),
            cols: 0,
        }
    }

    fn finish(self) -> Sheet {
        let mut rows = self.rows;
        if !self.row.is_empty() {
            rows.push(self.row);
        }
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(self.cols);
        Sheet {
            name: self.name,
            total_rows: rows.len(),
            cols,
            rows: Arc::new(rows),
            hits: Arc::new(Vec::new()),
            merges: Arc::new(self.merges),
            header: None,
        }
    }
}

/// 收尾一个单元格：合并区、空值兜底、尾部海量重复夹取。
///
/// `End`（有内容）和 `Empty`（`<table:table-cell/>` 自闭合）两条路径共用，
/// 否则空单元格会漏掉，列数就会算错。
fn ods_finish_cell(s: &mut SheetCtx, value_fallback: &mut Option<String>) {
    let mut text = s.cell.take().unwrap_or_default();
    if text.trim().is_empty() {
        text = value_fallback.take().unwrap_or_default();
    } else {
        *value_fallback = None;
    }
    if s.span_cols > 1 || s.span_rows > 1 {
        let r = s.rows.len();
        let c = s.col;
        s.merges
            .push((r, c, r + s.span_rows - 1, c + s.span_cols - 1));
    }
    // 尾部海量重复的**空**单元格：只保留 1 个，
    // 否则 `number-columns-repeated="1048576"` 会直接撑爆内存。
    let repeat = if text.trim().is_empty() && s.col_repeat > 64 {
        1
    } else {
        s.col_repeat
    };
    for _ in 0..repeat {
        s.row.push(text.clone());
        s.col += 1;
    }
}

/// 收尾一行：空行重复同样要夹住。
fn ods_finish_row(s: &mut SheetCtx) {
    let row = std::mem::take(&mut s.row);
    let empty = row.iter().all(|c| c.trim().is_empty());
    let repeat = if empty && s.row_repeat > 64 {
        1
    } else {
        s.row_repeat
    };
    s.cols = s.cols.max(row.len());
    for _ in 0..repeat {
        if s.rows.len() >= MAX_ROWS {
            break;
        }
        s.rows.push(row.clone());
    }
}

/// 解析 `.ods` / `.ots`。
pub fn parse_ods(path: &Path) -> Result<Workbook, String> {
    let xml = read_part(path, "content.xml")?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);

    let mut finished: Vec<Sheet> = Vec::new();
    let mut cur: Option<SheetCtx> = None;
    let mut path_stack: Vec<String> = Vec::new();
    // 单元格的显示值可能来自 office:value（无 text:p 时兜底）
    let mut value_fallback: Option<String> = None;

    loop {
        match reader.read_event() {
            Err(e) => return Err(format!("ODF XML 解析失败: {e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                match local.as_str() {
                    "table" => {
                        if path_stack.iter().any(|p| p == "spreadsheet") && cur.is_none() {
                            cur = Some(SheetCtx::new(
                                attr(&e, "name").unwrap_or_else(|| "Sheet1".into()),
                            ));
                        }
                    }
                    "table-row" => {
                        if let Some(s) = cur.as_mut() {
                            s.row = Vec::new();
                            s.col = 0;
                            s.row_repeat = attr_usize(&e, "number-rows-repeated")
                                .unwrap_or(1)
                                .clamp(1, 10_000);
                        }
                    }
                    "table-cell" => {
                        if let Some(s) = cur.as_mut() {
                            s.cell = Some(String::new());
                            s.span_cols = attr_usize(&e, "number-columns-spanned")
                                .unwrap_or(1)
                                .max(1);
                            s.span_rows = attr_usize(&e, "number-rows-spanned")
                                .unwrap_or(1)
                                .max(1);
                            s.col_repeat = attr_usize(&e, "number-columns-repeated")
                                .unwrap_or(1)
                                .clamp(1, MAX_COLS);
                        }
                        value_fallback = attr(&e, "value")
                            .or_else(|| attr(&e, "date-value"))
                            .or_else(|| attr(&e, "time-value"))
                            .or_else(|| attr(&e, "boolean-value"));
                    }
                    "p" => {
                        // 同一单元格里的多个 text:p 用换行分隔
                        if let Some(s) = cur.as_mut() {
                            if let Some(c) = s.cell.as_mut() {
                                if !c.is_empty() {
                                    c.push('\n');
                                }
                            }
                        }
                    }
                    _ => {}
                }
                path_stack.push(local);
            }
            Ok(Event::End(e)) => {
                let local = end_name(&e);
                match local.as_str() {
                    "table-cell" => {
                        if let Some(s) = cur.as_mut() {
                            ods_finish_cell(s, &mut value_fallback);
                        }
                    }
                    "table-row" => {
                        if let Some(s) = cur.as_mut() {
                            ods_finish_row(s);
                        }
                    }
                    "table" => {
                        if let Some(s) = cur.take() {
                            let sheet = s.finish();
                            finished.push(sheet);
                        }
                    }
                    _ => {}
                }
                if let Some(pos) = path_stack.iter().rposition(|p| p == &local) {
                    path_stack.truncate(pos);
                }
            }
            Ok(Event::Empty(e)) => {
                // 自闭合单元格/空行：`<table:table-cell/>`、`<table:table-row/>`
                let local = local_name(&e);
                match local.as_str() {
                    "table-cell" => {
                        if let Some(s) = cur.as_mut() {
                            s.cell = Some(String::new());
                            s.span_cols = attr_usize(&e, "number-columns-spanned")
                                .unwrap_or(1)
                                .max(1);
                            s.span_rows = attr_usize(&e, "number-rows-spanned")
                                .unwrap_or(1)
                                .max(1);
                            s.col_repeat = attr_usize(&e, "number-columns-repeated")
                                .unwrap_or(1)
                                .clamp(1, MAX_COLS);
                            value_fallback = attr(&e, "value")
                                .or_else(|| attr(&e, "date-value"))
                                .or_else(|| attr(&e, "time-value"))
                                .or_else(|| attr(&e, "boolean-value"));
                            ods_finish_cell(s, &mut value_fallback);
                        }
                    }
                    "table-row" => {
                        if let Some(s) = cur.as_mut() {
                            s.row = Vec::new();
                            s.col = 0;
                            s.row_repeat = attr_usize(&e, "number-rows-repeated")
                                .unwrap_or(1)
                                .clamp(1, 10_000);
                            ods_finish_row(s);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(s) = cur.as_mut() {
                    if let Some(c) = s.cell.as_mut() {
                        c.push_str(&text_of(&t));
                    }
                }
            }
            _ => {}
        }
    }

    Ok(Workbook {
        sheets: finished,
        focus_sheet: 0,
    })
}

// ───────────────────────────── ODP → Deck ─────────────────────────────

struct SlideCtx {
    paragraphs: Vec<String>,
    frame_paras: Vec<String>,
    objects: Vec<SlideObject>,
    para: Option<String>,
    frame: Frame,
    in_frame: bool,
}

impl SlideCtx {
    fn new() -> Self {
        Self {
            paragraphs: Vec::new(),
            frame_paras: Vec::new(),
            objects: Vec::new(),
            para: None,
            frame: Frame::default(),
            in_frame: false,
        }
    }
}

/// 解析 `.odp` / `.otp`。
pub fn parse_odp(path: &Path) -> Result<Deck, String> {
    let xml = read_part(path, "content.xml")?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);

    let mut finished: Vec<Slide> = Vec::new();
    let mut cur: Option<SlideCtx> = None;
    let mut path_stack: Vec<String> = Vec::new();
    // 页面尺寸：ODF 写在 `style:page-layout-properties` 的 fo:page-width/height
    let mut width_pt = 960.0f32;
    let mut height_pt = 540.0f32;

    loop {
        match reader.read_event() {
            Err(e) => return Err(format!("ODF XML 解析失败: {e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                if local == "page-layout-properties" {
                    if let Some(v) = attr(&e, "page-width").and_then(|v| len_pt(&v)) {
                        width_pt = v;
                    }
                    if let Some(v) = attr(&e, "page-height").and_then(|v| len_pt(&v)) {
                        height_pt = v;
                    }
                }
                match local.as_str() {
                    "page" => cur = Some(SlideCtx::new()),
                    "frame" => {
                        if let Some(s) = cur.as_mut() {
                            s.frame = Frame {
                                x: attr(&e, "x").and_then(|v| len_pt(&v)).unwrap_or(0.0),
                                y: attr(&e, "y").and_then(|v| len_pt(&v)).unwrap_or(0.0),
                                w: attr(&e, "width").and_then(|v| len_pt(&v)).unwrap_or(0.0),
                                h: attr(&e, "height").and_then(|v| len_pt(&v)).unwrap_or(0.0),
                                rot: 0.0,
                                flip_h: false,
                                flip_v: false,
                            };
                            s.in_frame = true;
                            s.frame_paras.clear();
                        }
                    }
                    "p" => {
                        if let Some(s) = cur.as_mut() {
                            s.para = Some(String::new());
                        }
                    }
                    _ => {}
                }
                path_stack.push(local);
            }
            Ok(Event::End(e)) => {
                let local = end_name(&e);
                match local.as_str() {
                    "p" => {
                        if let Some(s) = cur.as_mut() {
                            if let Some(text) = s.para.take() {
                                if !text.trim().is_empty() {
                                    s.paragraphs.push(text.clone());
                                    if s.in_frame {
                                        s.frame_paras.push(text);
                                    }
                                }
                            }
                        }
                    }
                    "frame" => {
                        if let Some(s) = cur.as_mut() {
                            if s.in_frame {
                                s.in_frame = false;
                                let paras: Vec<StyledParagraph> = std::mem::take(&mut s.frame_paras)
                                    .into_iter()
                                    .map(|t| StyledParagraph {
                                        runs: vec![run(&t)],
                                        ..Default::default()
                                    })
                                    .collect();
                                if !paras.is_empty() {
                                    let f = s.frame;
                                    if f.w > 0.0 && f.h > 0.0 {
                                        s.objects.push(SlideObject::Text {
                                            frame: f,
                                            paragraphs: paras,
                                            anchor: TextAnchor::default(),
                                            inset: [0.0; 4],
                                            autofit: None,
                                            placeholder: None,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    "page" => {
                        if let Some(s) = cur.take() {
                            let mut objects = s.objects;
                            // 没有 frame 的纯段落也要能看到：落成一个全宽文本框
                            if objects.is_empty() && !s.paragraphs.is_empty() {
                                let paras: Vec<StyledParagraph> = s
                                    .paragraphs
                                    .iter()
                                    .map(|t| StyledParagraph {
                                        runs: vec![run(t)],
                                        ..Default::default()
                                    })
                                    .collect();
                                objects.push(SlideObject::Text {
                                    frame: Frame {
                                        x: 40.0,
                                        y: 40.0,
                                        w: (width_pt - 80.0).max(1.0),
                                        h: (height_pt - 80.0).max(1.0),
                                        ..Default::default()
                                    },
                                    paragraphs: paras,
                                    anchor: TextAnchor::default(),
                                    inset: [0.0; 4],
                                    autofit: None,
                                    placeholder: None,
                                });
                            }
                            finished.push(Slide {
                                number: finished.len() + 1,
                                paragraphs: s.paragraphs,
                                notes_of: None,
                                notes: String::new(),
                                layout: None,
                                objects,
                            });
                        }
                    }
                    _ => {}
                }
                if let Some(pos) = path_stack.iter().rposition(|p| p == &local) {
                    path_stack.truncate(pos);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(s) = cur.as_mut() {
                    if let Some(p) = s.para.as_mut() {
                        p.push_str(&text_of(&t));
                    }
                }
            }
            _ => {}
        }
    }

    // 命中映射：plain / para_starts / para_slide 必须与 slides.paragraphs 顺序一致
    let mut plain = String::new();
    let mut para_starts = Vec::new();
    let mut para_slide = Vec::new();
    for (si, slide) in finished.iter().enumerate() {
        for p in &slide.paragraphs {
            para_starts.push(plain.len());
            para_slide.push(si);
            plain.push_str(p);
            plain.push('\n');
        }
    }
    let total_slides = finished.len();
    Ok(Deck {
        slides: finished,
        plain,
        para_starts,
        para_slide,
        width_pt,
        height_pt,
        total_slides,
        truncated: false,
    })
}

fn local_name(e: &BytesStart<'_>) -> String {
    e.local_name().as_ref().to_string()
}

fn end_name(e: &quick_xml::events::BytesEnd<'_>) -> String {
    e.local_name().as_ref().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in parts {
            z.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn write_tmp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("xdoc-odf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn odt_xml(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<office:document-content
 xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
 xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"
 xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0">
<office:automatic-styles>
<style:style style:name="Strong"><style:text-properties fo:font-weight="bold"/></style:style>
</office:automatic-styles>
<office:body><office:text>{body}</office:text></office:body>
</office:document-content>"#
        )
    }

    #[test]
    fn odt_paragraph_heading_and_inline_bold() {
        let body = r#"<text:h text:outline-level="2">季度报告</text:h>
<text:p>本期<text:span text:style-name="Strong">绿证</text:span>核算完成。</text:p>"#;
        let p = write_tmp("a.odt", &zip_of(&[("content.xml", &odt_xml(body))]));
        let doc = parse_odt(&p).unwrap();
        // 标题 + 正文两个块
        assert_eq!(doc.blocks.len(), 2);
        // plain 里必须能搜到命中词（命中定位依赖它）
        assert!(doc.plain.contains("绿证"));
        // 标题必须加粗且字号大于正文
        match &doc.blocks[0] {
            DocxBlock::Paragraph(p) => {
                assert!(p.runs.iter().all(|r| r.bold));
                assert!(p.runs[0].size_pt >= 20.0);
            }
            other => panic!("首块应为段落: {other:?}"),
        }
        // 行内 span 的加粗只作用于被包住的那一段
        match &doc.blocks[1] {
            DocxBlock::Paragraph(p) => {
                let bold: Vec<&str> = p
                    .runs
                    .iter()
                    .filter(|r| r.bold)
                    .map(|r| r.text.as_str())
                    .collect();
                assert_eq!(bold, vec!["绿证"]);
            }
            other => panic!("次块应为段落: {other:?}"),
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn odt_table_becomes_table_block() {
        let body = r#"<table:table table:name="T1">
<table:table-row><table:table-cell><text:p>A1</text:p></table:table-cell><table:table-cell><text:p>B1</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell><text:p>A2</text:p></table:table-cell><table:table-cell><text:p>B2</text:p></table:table-cell></table:table-row>
</table:table>"#;
        let p = write_tmp("b.odt", &zip_of(&[("content.xml", &odt_xml(body))]));
        let doc = parse_odt(&p).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        match &doc.blocks[0] {
            DocxBlock::Table(t) => {
                assert_eq!(t.rows.len(), 2);
                assert_eq!(t.rows[0].len(), 2);
            }
            other => panic!("应为表格: {other:?}"),
        }
        // 表格文本也要进 plain（否则命中搜不到表格内容）
        assert!(doc.plain.contains("A2"));
        let _ = std::fs::remove_file(&p);
    }

    fn ods_xml(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<office:document-content
 xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0">
<office:body><office:spreadsheet>{body}</office:spreadsheet></office:body>
</office:document-content>"#
        )
    }

    #[test]
    fn ods_cells_repeats_and_merges() {
        let body = r#"<table:table table:name="数据">
<table:table-row>
 <table:table-cell office:value-type="string"><text:p>名称</text:p></table:table-cell>
 <table:table-cell office:value-type="float" office:value="42"><text:p>42</text:p></table:table-cell>
 <table:table-cell table:number-columns-repeated="1048570"/>
</table:table-row>
<table:table-row>
 <table:table-cell office:value-type="string" table:number-columns-spanned="2"><text:p>合并</text:p></table:table-cell>
 <table:table-cell/>
</table:table-row>
</table:table>"#;
        let p = write_tmp("a.ods", &zip_of(&[("content.xml", &ods_xml(body))]));
        let wb = parse_ods(&p).unwrap();
        assert_eq!(wb.sheets.len(), 1);
        let sh = &wb.sheets[0];
        assert_eq!(sh.name, "数据");
        assert_eq!(sh.rows[0][0], "名称");
        assert_eq!(sh.rows[0][1], "42");
        // 尾部百万级空单元格必须被夹成 1 个（否则内存爆炸）
        assert!(
            sh.rows[0].len() <= 8,
            "重复空列未被夹住: {}",
            sh.rows[0].len()
        );
        // 合并区必须记录
        assert_eq!(sh.merges.len(), 1);
        assert_eq!(sh.merges[0].3, sh.merges[0].1 + 1);
        let _ = std::fs::remove_file(&p);
    }

    fn odp_xml(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<office:document-content
 xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
 xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0">
<office:body><office:presentation>{body}</office:presentation></office:body>
</office:document-content>"#
        )
    }

    #[test]
    fn odp_slides_carry_text_for_hits() {
        let body = r#"<draw:page draw:name="p1">
<draw:frame svg:x="2cm" svg:y="3cm" svg:width="10cm" svg:height="4cm">
<draw:text-box><text:p>第一页绿证</text:p></draw:text-box>
</draw:frame>
</draw:page>
<draw:page draw:name="p2"><draw:text-box><text:p>第二页</text:p></draw:text-box></draw:page>"#;
        let p = write_tmp("a.odp", &zip_of(&[("content.xml", &odp_xml(body))]));
        let deck = parse_odp(&p).unwrap();
        assert_eq!(deck.slides.len(), 2);
        // 命中映射：plain 与 para_starts/para_slide 必须对得上
        assert!(deck.plain.contains("绿证"));
        assert_eq!(deck.para_starts.len(), deck.para_slide.len());
        assert!(deck.para_slide.iter().all(|&s| s < deck.slides.len()));
        // cm → pt 换算（2cm ≈ 56.7pt）
        let text_obj = deck.slides[0]
            .objects
            .iter()
            .find_map(|o| match o {
                SlideObject::Text { frame, .. } => Some(*frame),
                _ => None,
            })
            .expect("应有文本框");
        assert!((text_obj.x - 56.69).abs() < 0.5, "x={}", text_obj.x);
        let _ = std::fs::remove_file(&p);
    }
}
