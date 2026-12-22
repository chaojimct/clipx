//! 预览内容加载与跨格式统一模型（纯数据，Send，不碰 GDI/窗口）。
//!
//! `load_from_path` / `load_from_bytes` 在后台线程运行，产出 [`PreviewContent`]；
//! UI 线程拿到后转成 GDI 位图并按当前客户区尺寸做流式排版。

use std::path::Path;
use std::sync::Arc;

use clipx_doc::RichDoc;
use xdoc_model::docx::{DocxBlock, DocxDoc};
use xdoc_model::markdown::{MdBlock, MdDoc};
use xdoc_model::pdf::{PdfDocument, PdfPage};
use xdoc_model::pptx::{Deck, SlideObject};
use xdoc_model::xlsx::Workbook;

/// 单文件解析上限（与主面板预览同口径：64 MiB）。
const MAX_DOC_BYTES: u64 = 64 * 1024 * 1024;
/// 嵌入图片解码后长边上限：避免整本图册把预览窗吃爆。
const MAX_EMBED_EDGE: u32 = 1600;
/// 表格预览上限（行 × 列）。
const MAX_TABLE_ROWS: usize = 300;
const MAX_TABLE_COLS: usize = 30;
/// 段落块上限：超长文档只画前若干块，保证解析/首帧可控。
const MAX_FLOW_BLOCKS: usize = 4000;

#[derive(Clone)]
pub struct RgbaImage {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for RgbaImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RgbaImage({}x{})", self.w, self.h)
    }
}

impl RgbaImage {
    pub fn new(w: u32, h: u32, rgba: Vec<u8>) -> Self {
        Self { w, h, rgba }
    }

    pub fn from_rgb(img: image::RgbaImage) -> Self {
        Self {
            w: img.width(),
            h: img.height(),
            rgba: img.into_raw(),
        }
    }

    fn shrink_to_fit(mut self, max_edge: u32) -> Self {
        let edge = self.w.max(self.h);
        if edge <= max_edge || edge == 0 {
            return self;
        }
        let scale = max_edge as f32 / edge as f32;
        let nw = ((self.w as f32) * scale).round().max(1.0) as u32;
        let nh = ((self.h as f32) * scale).round().max(1.0) as u32;
        let Some(buf) = image::RgbaImage::from_raw(self.w, self.h, std::mem::take(&mut self.rgba))
        else {
            return self;
        };
        let small = image::imageops::thumbnail(&buf, nw, nh);
        self.w = small.width();
        self.h = small.height();
        self.rgba = small.into_raw();
        self
    }
}

pub fn page_to_rgba(page: &PdfPage) -> RgbaImage {
    RgbaImage::new(page.width, page.height, page.rgba.clone())
}

pub struct PdfPreviewState {
    pub doc: Arc<PdfDocument>,
    pub page_count: u32,
    pub first_page: RgbaImage,
}

#[derive(Default)]
pub struct FlowBlockImage {
    pub img_idx: usize,
    /// 版面建议宽高（96 DPI px；0 = 未给，按内容宽自适应）。
    pub hint_w: u32,
    pub hint_h: u32,
}

pub enum FlowBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String, mono: bool, code: bool },
    Table { col_weights: Vec<f32>, rows: Vec<Vec<String>> },
    Image(FlowBlockImage),
    Rule,
}

pub struct FlowDoc {
    pub blocks: Vec<FlowBlock>,
    pub images: Vec<RgbaImage>,
}

pub enum PreviewContent {
    Image(RgbaImage),
    Pdf(PdfPreviewState),
    Flow(FlowDoc),
}

fn clean_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\0' => {}
            '\r' => {}
            '\n' | '\t' => out.push(if ch == '\t' { ' ' } else { '\n' }),
            c => out.push(c),
        }
    }
    out
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

fn ext_of(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "jfif"
    )
}

fn flow_from_plain(info: &str, text: &str, mono: bool) -> PreviewContent {
    let mut blocks = Vec::new();
    // 元信息卡/纯文本：把 info 作为小号段落（若与正文重复则省略），正文按块入模型。
    let body = clean_text(text);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        let fallback = if info.trim().is_empty() {
            "（无内容）".to_string()
        } else {
            clean_text(info)
        };
        blocks.push(FlowBlock::Paragraph {
            text: fallback,
            mono: false,
            code: false,
        });
    } else if mono {
        blocks.push(FlowBlock::Paragraph {
            text: clip_chars(trimmed, 160_000),
            mono: true,
            code: true,
        });
    } else {
        // 拆成段落块，空行只留一个段落间距，便于滚动时按项跳过。
        let mut para = String::new();
        for line in body.lines() {
            if line.trim().is_empty() {
                if !para.trim().is_empty() {
                    blocks.push(FlowBlock::Paragraph {
                        text: std::mem::take(&mut para),
                        mono: false,
                        code: false,
                    });
                }
            } else {
                if !para.is_empty() {
                    para.push('\n');
                }
                para.push_str(line);
                if blocks.len() >= MAX_FLOW_BLOCKS {
                    break;
                }
            }
        }
        if !para.trim().is_empty() && blocks.len() < MAX_FLOW_BLOCKS {
            blocks.push(FlowBlock::Paragraph {
                text: para,
                mono: false,
                code: false,
            });
        }
    }
    PreviewContent::Flow(FlowDoc {
        blocks,
        images: Vec::new(),
    })
}

fn decode_embedded(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    Some(RgbaImage::from_rgb(img.to_rgba8()).shrink_to_fit(MAX_EMBED_EDGE))
}

fn decode_image_path(path: &str) -> Result<RgbaImage, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("无法读取文件：{e}"))?;
    if meta.len() > MAX_DOC_BYTES {
        return Err("图片超过 64 MiB 预览上限".into());
    }
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("无法打开图片：{e}"))?
        .with_guessed_format()
        .map_err(|e| format!("无法识别图片格式：{e}"))?;
    let img = reader.decode().map_err(|e| format!("图片解码失败：{e}"))?;
    Ok(RgbaImage::from_rgb(img.to_rgba8()).shrink_to_fit(2400))
}

fn flow_from_docx(doc: &DocxDoc) -> FlowDoc {
    let mut blocks = Vec::new();
    let mut images = Vec::new();
    for block in &doc.blocks {
        if blocks.len() >= MAX_FLOW_BLOCKS {
            break;
        }
        match block {
            DocxBlock::Paragraph(p) => {
                let raw = p.text();
                if raw.trim().is_empty() {
                    continue;
                }
                let mut text = raw.trim().to_string();
                if let Some(label) = p.list_label.as_deref() {
                    let label = label.trim();
                    if !label.is_empty() {
                        text = format!("{} {text}", label);
                    }
                } else if p.list_level.is_some() {
                    text = format!("• {text}");
                }
                if let Some(level) = p.heading {
                    blocks.push(FlowBlock::Heading {
                        level: level.clamp(1, 6),
                        text: clip_chars(&text, 2000),
                    });
                } else {
                    blocks.push(FlowBlock::Paragraph {
                        text: clip_chars(&text, 20_000),
                        mono: false,
                        code: false,
                    });
                }
            }
            DocxBlock::Table(t) => {
                if let Some(tb) = convert_table(
                    &t.col_weights,
                    t.rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|cell| {
                                    cell.paragraphs
                                        .iter()
                                        .map(|p| p.text())
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .collect::<Vec<_>>()
                        })
                        .collect(),
                ) {
                    blocks.push(tb);
                }
            }
            DocxBlock::Image(img) => {
                if let Some(rgba) = decode_embedded(&img.data) {
                    let idx = images.len();
                    images.push(rgba);
                    blocks.push(FlowBlock::Image(FlowBlockImage {
                        img_idx: idx,
                        hint_w: img.width_px,
                        hint_h: img.height_px,
                    }));
                }
            }
            DocxBlock::Section(title) => {
                let t = title.trim();
                if !t.is_empty() {
                    blocks.push(FlowBlock::Heading {
                        level: 4,
                        text: clip_chars(t, 300),
                    });
                }
            }
        }
    }
    FlowDoc { blocks, images }
}

fn convert_table(col_weights: &[f32], rows: Vec<Vec<String>>) -> Option<FlowBlock> {
    if rows.is_empty() {
        return None;
    }
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if ncols == 0 {
        return None;
    }
    let ncols = ncols.min(MAX_TABLE_COLS);
    let mut out: Vec<Vec<String>> = Vec::new();
    for row in rows.into_iter().take(MAX_TABLE_ROWS) {
        let mut r: Vec<String> = row
            .into_iter()
            .take(ncols)
            .map(|c| clip_chars(&clean_text(&c), 500))
            .collect();
        while r.len() < ncols {
            r.push(String::new());
        }
        out.push(r);
    }
    if out.is_empty() {
        return None;
    }
    let weights = if col_weights.len() == ncols && col_weights.iter().all(|w| *w > 0.0) {
        col_weights.to_vec()
    } else {
        vec![1.0; ncols]
    };
    Some(FlowBlock::Table {
        col_weights: weights,
        rows: out,
    })
}

fn flow_from_markdown(doc: &MdDoc) -> FlowDoc {
    let mut blocks = Vec::new();
    for block in &doc.blocks {
        if blocks.len() >= MAX_FLOW_BLOCKS {
            break;
        }
        match block {
            MdBlock::Heading { level, text } => {
                if !text.trim().is_empty() {
                    blocks.push(FlowBlock::Heading {
                        level: (*level).clamp(1, 6),
                        text: clip_chars(text.trim(), 2000),
                    });
                }
            }
            MdBlock::Paragraph { text } => {
                if !text.trim().is_empty() {
                    blocks.push(FlowBlock::Paragraph {
                        text: clip_chars(text.trim(), 20_000),
                        mono: false,
                        code: false,
                    });
                }
            }
            MdBlock::Code { text, .. } => {
                blocks.push(FlowBlock::Paragraph {
                    text: clip_chars(text.trim_end(), 60_000),
                    mono: true,
                    code: true,
                });
            }
            MdBlock::List { ordered, items } => {
                for (i, item) in items.iter().enumerate() {
                    let marker = if *ordered {
                        format!("{}. ", i + 1)
                    } else {
                        "• ".to_string()
                    };
                    let t = item.trim_start_matches('\u{1}').trim();
                    if !t.is_empty() {
                        blocks.push(FlowBlock::Paragraph {
                            text: clip_chars(&format!("{marker}{t}"), 5000),
                            mono: false,
                            code: false,
                        });
                    }
                }
            }
            MdBlock::Table { headers, rows } => {
                let mut all: Vec<Vec<String>> = Vec::new();
                if !headers.is_empty() {
                    all.push(headers.clone());
                }
                all.extend(rows.iter().cloned());
                if let Some(tb) = convert_table(&[], all) {
                    blocks.push(tb);
                }
            }
            MdBlock::Rule => blocks.push(FlowBlock::Rule),
        }
    }
    FlowDoc {
        blocks,
        images: Vec::new(),
    }
}

fn flow_from_workbook(wb: &Workbook) -> FlowDoc {
    let mut blocks = Vec::new();
    for sheet in wb.sheets.iter().take(4) {
        if blocks.len() >= MAX_FLOW_BLOCKS {
            break;
        }
        if sheet.name.trim().is_empty() {
            blocks.push(FlowBlock::Heading {
                level: 2,
                text: format!("工作表 · 第 {} 页", blocks.len()),
            });
        } else {
            blocks.push(FlowBlock::Heading {
                level: 2,
                text: clip_chars(&sheet.name, 200),
            });
        }
        let mut rows: Vec<Vec<String>> = Vec::new();
        if let Some(header) = &sheet.header {
            rows.push(header.clone());
        }
        for row in sheet.rows.iter().take(MAX_TABLE_ROWS) {
            rows.push(row.clone());
        }
        if let Some(tb) = convert_table(&[], rows) {
            blocks.push(tb);
        }
        let total = sheet.total_rows.max(sheet.rows.len());
        let shown = sheet.rows.len().min(MAX_TABLE_ROWS);
        if total > shown {
            blocks.push(FlowBlock::Paragraph {
                text: format!("（仅显示前 {shown} 行，共 {total} 行）"),
                mono: false,
                code: false,
            });
        }
    }
    FlowDoc {
        blocks,
        images: Vec::new(),
    }
}

fn flow_from_deck(deck: &Deck) -> FlowDoc {
    let mut blocks = Vec::new();
    let mut images = Vec::new();
    for slide in &deck.slides {
        if slide.notes_of.is_some() {
            continue;
        }
        if blocks.len() >= MAX_FLOW_BLOCKS {
            break;
        }
        let num = if slide.number > 0 {
            format!("第 {} 页", slide.number)
        } else {
            format!("第 {} 页", blocks.len() + 1)
        };
        blocks.push(FlowBlock::Heading { level: 2, text: num });
        let mut emitted = 0usize;
        for para in &slide.paragraphs {
            let t = para.trim();
            if t.is_empty() {
                continue;
            }
            blocks.push(FlowBlock::Paragraph {
                text: clip_chars(t, 5000),
                mono: false,
                code: false,
            });
            emitted += 1;
            if emitted >= 80 || blocks.len() >= MAX_FLOW_BLOCKS {
                break;
            }
        }
        // 版式里的图片/表格按顺序补充（文本段落已覆盖文本对象，避免重复）。
        let mut obj_count = 0usize;
        for obj in &slide.objects {
            obj_count += 1;
            if obj_count > 60 || blocks.len() >= MAX_FLOW_BLOCKS {
                break;
            }
            match obj {
                SlideObject::Table { table, .. } => {
                    if let Some(tb) = convert_table(
                        &table.col_weights,
                        table
                            .rows
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .map(|cell| {
                                        cell.paragraphs
                                            .iter()
                                            .map(|p| p.text())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .collect(),
                    ) {
                        blocks.push(tb);
                    }
                }
                SlideObject::Picture { data, .. } => {
                    if emitted == 0 || slide.paragraphs.iter().all(|p| p.trim().is_empty()) {
                        if let Some(rgba) = decode_embedded(data) {
                            let idx = images.len();
                            images.push(rgba);
                            blocks.push(FlowBlock::Image(FlowBlockImage {
                                img_idx: idx,
                                hint_w: 0,
                                hint_h: 0,
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if deck.truncated {
        blocks.push(FlowBlock::Paragraph {
            text: "（演示文稿较大，仅快速预览前几页；完整内容可在 Clipx 主面板查看）".into(),
            mono: false,
            code: false,
        });
    }
    FlowDoc { blocks, images }
}

fn content_from_rich(doc: RichDoc) -> PreviewContent {
    match doc {
        RichDoc::Docx(d) => PreviewContent::Flow(flow_from_docx(&d)),
        RichDoc::Markdown(m) => PreviewContent::Flow(flow_from_markdown(&m)),
        RichDoc::Pptx(d) => PreviewContent::Flow(flow_from_deck(&d)),
        RichDoc::Xlsx(w) => PreviewContent::Flow(flow_from_workbook(&w)),
        RichDoc::Pdf(p) => {
            let count = p.doc.page_count().max(1);
            PreviewContent::Pdf(PdfPreviewState {
                doc: p.doc.clone(),
                page_count: count,
                first_page: page_to_rgba(&p.first_page),
            })
        }
    }
}

pub fn load_from_path(path: &str) -> Result<PreviewContent, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("无法读取文件：{e}"))?;
    if meta.is_dir() {
        let rp = clipx_doc::preview_rich(&[path.to_string()]);
        return Ok(flow_from_plain(&rp.view.info, &rp.view.text, rp.view.mono));
    }
    if meta.len() > MAX_DOC_BYTES {
        return Err(format!(
            "文件过大（{:.1} MB），超过预览上限 64 MB",
            meta.len() as f64 / 1024.0 / 1024.0
        ));
    }
    let ext = ext_of(path);
    if is_image_ext(&ext) {
        return decode_image_path(path).map(PreviewContent::Image);
    }
    let rp = clipx_doc::preview_rich(&[path.to_string()]);
    if let Some(doc) = rp.doc {
        return Ok(content_from_rich(doc));
    }
    Ok(flow_from_plain(&rp.view.info, &rp.view.text, rp.view.mono))
}

/// IInitializeWithStream 的兜底：流里没有路径，按魔数识别图片/PDF/Office Zip 或文本。
pub fn load_from_bytes(bytes: Vec<u8>) -> Result<PreviewContent, String> {
    if bytes.is_empty() {
        return Err("空文件".into());
    }
    if bytes.len() as u64 > MAX_DOC_BYTES {
        return Err("流内容超过 64 MiB 预览上限".into());
    }
    if bytes.starts_with(b"%PDF") {
        let doc = PdfDocument::from_bytes(bytes)?;
        let count = doc.page_count().max(1);
        let first = doc.render_page(0, 1800)?;
        return Ok(PreviewContent::Pdf(PdfPreviewState {
            doc: Arc::new(doc),
            page_count: count,
            first_page: page_to_rgba(&first),
        }));
    }
    if let Ok(img) = image::load_from_memory(&bytes) {
        return Ok(PreviewContent::Image(
            RgbaImage::from_rgb(img.to_rgba8()).shrink_to_fit(2400),
        ));
    }
    // Zip 包（docx/xlsx/pptx）：写临时文件后走统一解析器。
    if bytes.starts_with(b"PK\x03\x04") {
        if let Some(ext) = sniff_zip_ext(&bytes) {
            let tmp = std::env::temp_dir().join(format!(
                "clipx-preview-{}-{}.{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
                ext
            ));
            if std::fs::write(&tmp, &bytes).is_ok() {
                let res = load_from_path(&tmp.to_string_lossy());
                let _ = std::fs::remove_file(&tmp);
                if res.is_ok() {
                    return res;
                }
            }
        }
    }
    // 纯文本兜底（UTF-8 有损；大文本只保留头部）。
    let head = &bytes[..bytes.len().min(64 * 1024)];
    if head.iter().take(8192).all(|&b| b != 0) {
        let text = String::from_utf8_lossy(head).to_string();
        return Ok(flow_from_plain("", &text, false));
    }
    Err("不支持的二进制格式".into())
}

fn sniff_zip_ext(bytes: &[u8]) -> Option<&'static str> {
    let cur = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cur).ok()?;
    if zip.by_name("word/document.xml").is_ok() {
        return Some("docx");
    }
    if zip.by_name("xl/workbook.xml").is_ok() {
        return Some("xlsx");
    }
    if zip.by_name("ppt/presentation.xml").is_ok() {
        return Some("pptx");
    }
    None
}

pub fn render_pdf_page(doc: &PdfDocument, idx: u32, max_edge: u32) -> Result<RgbaImage, String> {
    let page = doc.render_page(idx, max_edge)?;
    Ok(page_to_rgba(&page))
}

/// 支持的扩展名（给注册/冲突检测与文档共用口径）。
pub const SUPPORTED_EXTS: &[&str] = &[
    // 图片
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "ico", // 文档
    "pdf", "docx", "doc", "odt", "ott", "msg", "xlsx", "xlsm", "xls", "ods", "ots", "csv", "tsv",
    "pptx", "ppt", "odp", "otp", "md", "markdown", "mdown", "rtf", // 文本/代码
    "txt", "log", "json", "jsonc", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "rs",
    "py", "js", "ts", "tsx", "jsx", "java", "c", "h", "hpp", "cpp", "cc", "cs", "go", "rb", "php",
    "swift", "kt", "kts", "sql", "sh", "ps1", "psm1", "bat", "cmd", "css", "scss", "less", "vue",
    "html", "htm", "svg", "srt", "vtt",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_split_into_paragraphs() {
        let c = flow_from_plain("文本", "第一段\n\n第二段", false);
        match c {
            PreviewContent::Flow(f) => {
                assert_eq!(f.blocks.len(), 2);
                assert!(f.images.is_empty());
            }
            _ => panic!("expected flow"),
        }
    }

    #[test]
    fn supported_exts_are_unique_and_cover_core() {
        let mut set = std::collections::HashSet::new();
        for e in SUPPORTED_EXTS {
            assert!(set.insert(*e), "duplicate ext {e}");
        }
        for e in ["png", "pdf", "docx", "xlsx", "pptx", "md", "txt"] {
            assert!(set.contains(e), "missing {e}");
        }
    }
}