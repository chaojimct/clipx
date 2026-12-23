//! 文档型文件预览：类型判定 + 结构化解析（xdoc-model）+ 文本摘录 + 元数据卡。
//!
//! 纯库，无 UI 依赖。文件内容现读现放，读后即释，不缓存、不索引。
//! - 统一单文件入口 [`load_file_preview`]：图片（WIC/`image` 边解边缩）或富文档/文本；
//!   主面板剪贴板预览、资源管理器空格预览、`IPreviewHandler` 预览窗格三端共用。
//! - 结构化文档：docx/doc/odt/ott/msg → `DocxDoc`；xlsx/xlsm/xls/ods/ots/csv/tsv → `Workbook`；
//!   pptx/ppt/odp/otp → `Deck`；md/markdown → `MdDoc`。模型交给展示层（`xdoc-gpui` / GDI）。
//! - RTF：`xdoc-model` 文本摘录。
//! - PDF：`xdoc-model::pdf`（hayro 纯 Rust 后端，跨平台）加载页树并光栅渲染页面；
//!   文本摘录仍由 `pdf-extract` 提供，用于信息栏字数与纯文本降级；渲染失败自动回退文本/元数据卡。
//! - 纯文本/代码：头部 64KB 摘录（UTF-8/BOM/UTF-16LE/GBK 回退）。
//! - 解析上限 64MB，超限与失败一律降级为元数据卡，预览永不 panic。

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

pub mod image_decode;
#[cfg(windows)]
mod wic;

pub use image_decode::{
    decode_bytes_limited, decode_path_limited, load_file_preview, DecodedImage, LoadedFilePreview,
};

/// 预览支持的扩展名（注册表插件、冲突检测、空格预览/预览窗格共用唯一矩阵）。
pub const SUPPORTED_EXTS: &[&str] = &[
    // 图片
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "ico",
    // 文档
    "pdf", "docx", "doc", "odt", "ott", "msg", "xlsx", "xlsm", "xls", "ods", "ots", "csv", "tsv",
    "pptx", "ppt", "odp", "otp", "md", "markdown", "mdown", "rtf",
    // 文本 / 代码
    "txt", "log", "json", "jsonc", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "rs",
    "py", "js", "ts", "tsx", "jsx", "java", "c", "h", "hpp", "cpp", "cc", "cs", "go", "rb",
    "php", "swift", "kt", "kts", "sql", "sh", "ps1", "psm1", "bat", "cmd", "css", "scss", "less",
    "vue", "html", "htm", "svg", "srt", "vtt",
];

/// 仅提供元数据卡兜底的扩展名：无法提取正文的二进制/安装包/压缩包/字体等。
/// 预览窗格注册时只在该类型尚无第三方预览器时启用，绝不覆盖已有的真实预览能力；
/// 命中后走同一 `load_file_preview` 管线展示文件名、类型、大小、修改时间与路径。
pub const FALLBACK_EXTS: &[&str] = &[
    "exe", "com", "msi", "dll", "sys", "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz",
    "iso", "img", "apk", "jar", "bin", "dat", "db", "sqlite", "woff", "woff2", "eot", "lnk",
    "url", "reg", "cer", "crt", "p12", "pfx",
];

/// 单文件头部读取上限：摘录只看头部，超限标"已截断"。
const HEAD_MAX_BYTES: u64 = 64 * 1024;
/// 结构化文档/PDF 全量解析上限（内存纪律：超限走元数据卡，不读内容）。
const DOC_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Markdown 富解析上限；超过退回头部纯文本摘录。
const MD_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// 表格纯文本降级摘要上限（行/列）。
const TABLE_MAX_ROWS: usize = 30;
const TABLE_MAX_COLS: usize = 20;
/// 富文档模型已携带完整内容，信息栏/降级用的 `text` 只保留头部，
/// 避免超大文档在预览帧里重复拷贝整篇正文。
const RICH_TEXT_MAX_CHARS: usize = 16_384;
/// 二进制嗅探窗口。
const SNIFF_LEN: usize = 8192;
/// 文件夹子项列出上限。
const DIR_LIST_MAX: usize = 30;

/// 等宽字体展示的扩展名（代码/数据文件）；其余文本用比例字体。
const MONO_EXTS: &[&str] = &[
    "json", "jsonc", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "csv", "tsv", "rs",
    "py", "js", "ts", "tsx", "jsx", "java", "c", "h", "hpp", "cpp", "cc", "cs", "go", "rb",
    "php", "swift", "kt", "kts", "sql", "sh", "ps1", "psm1", "bat", "cmd", "css", "scss",
    "less", "vue", "html", "htm", "svg", "srt", "vtt",
];
/// 比例字体展示的扩展名（文档/日志类）。
const TEXT_EXTS: &[&str] = &["txt", "md", "markdown", "mdown", "log"];

#[derive(Clone, Debug)]
pub struct FileView {
    pub text: String,
    pub info: String,
    pub mono: bool,
}

/// 结构化文档模型（由 `xdoc-model` 解析，跨线程 `Send + Sync`，UI 只需只读渲染）。
#[derive(Clone, Debug)]
pub enum RichDoc {
    Docx(Arc<xdoc_model::docx::DocxDoc>),
    Markdown(Arc<xdoc_model::markdown::MdDoc>),
    Pdf(Arc<PdfPreview>),
    Pptx(Arc<xdoc_model::pptx::Deck>),
    Xlsx(Arc<xdoc_model::xlsx::Workbook>),
}

/// PDF 富预览：已加载的页树 + 首页光栅。
///
/// 首页在后台解析线程里就渲染好，UI 首次展示不用等 CPU 光栅；翻页时 UI 再调用
/// `doc.render_page(idx, DEFAULT_MAX_EDGE)` 按需渲染其它页。
#[derive(Clone, Debug)]
pub struct PdfPreview {
    pub doc: Arc<xdoc_model::pdf::PdfDocument>,
    pub first_page: Arc<xdoc_model::pdf::PdfPage>,
}

/// 单文件富预览结果：`view` 是信息栏/纯文本降级数据，`doc` 非空时由 `xdoc-gpui` 原生绘制。
#[derive(Clone, Debug)]
pub struct RichFilePreview {
    pub view: FileView,
    pub doc: Option<RichDoc>,
    /// 富预览对应的源文件路径（空 = 不是富预览；用于 UI 判断是否切换了文档）。
    pub path: String,
}

impl Default for RichFilePreview {
    fn default() -> Self {
        Self {
            view: FileView {
                text: String::new(),
                info: String::new(),
                mono: false,
            },
            doc: None,
            path: String::new(),
        }
    }
}

/// 文件条目预览（纯文本视图）。
/// - 0 路径：空占位；多路径：保持路径清单；
/// - 单路径：富预览降级文本 / 文本摘录 / 文件夹清单 / 元数据卡 / 不存在提示。
pub fn preview(paths: &[String]) -> FileView {
    preview_rich(paths).view
}

/// 文件条目预览（含结构化富模型）。
pub fn preview_rich(paths: &[String]) -> RichFilePreview {
    if paths.is_empty() {
        return RichFilePreview {
            view: FileView {
                text: "（空内容）".to_string(),
                info: "文件 · 0 项".to_string(),
                mono: false,
            },
            doc: None,
            path: String::new(),
        };
    }
    if paths.len() > 1 {
        return RichFilePreview {
            view: FileView {
                text: paths.join("\n"),
                info: format!("文件 · {} 项", paths.len()),
                mono: false,
            },
            doc: None,
            path: String::new(),
        };
    }
    preview_single(&paths[0])
}

fn plain_preview(view: FileView) -> RichFilePreview {
    RichFilePreview {
        view,
        doc: None,
        path: String::new(),
    }
}

/// 大 xlsx/xlsm 后台整表补全：`preview_rich` 首屏走 `parse_fast`，只带前若干行；
/// 首屏落地后后台线程调用本函数做 `parse_full`，返回完整行数据（无「仅前 N 行」提示）。
/// 非 xlsx/xlsm、文件已不存在或超过预览上限返回 Err，由调用方保留首屏结果。
pub fn xlsx_full_preview(path: &str) -> Result<RichFilePreview, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("不是文件".into());
    }
    let size = meta.len();
    let ext = extension(path);
    if !matches!(ext.as_str(), "xlsx" | "xlsm") {
        return Err(format!("不是 xlsx/xlsm：{ext}"));
    }
    if size > DOC_MAX_BYTES {
        return Err("xlsx 超过预览上限".into());
    }
    let name = file_name(path);
    let wb = xdoc_model::xlsx::parse_full(path)?;
    sheet_preview(path, name, size, &meta, wb)
}

/// 大 pptx 后台整份补全：`preview_rich` 首屏先解析前几页，后台线程调用本函数解析完整 Deck。
/// 非 pptx/odp/otp/ppt、文件不存在或超过预览上限返回 Err，由调用方保留首屏结果。
pub fn pptx_full_preview(path: &str) -> Result<RichFilePreview, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("不是文件".into());
    }
    let size = meta.len();
    let ext = extension(path);
    if !matches!(ext.as_str(), "pptx" | "ppt" | "odp" | "otp") {
        return Err(format!("不是演示文稿：{ext}"));
    }
    if size > DOC_MAX_BYTES {
        return Err("pptx 超过预览上限".into());
    }
    let name = file_name(path);
    let deck = xdoc_model::parse_deck_any(Path::new(path))?;
    Ok(deck_preview(path, name, size, deck))
}

fn deck_preview(
    path: &str,
    name: String,
    size: u64,
    deck: xdoc_model::pptx::Deck,
) -> RichFilePreview {
    let chars = deck.plain.chars().filter(|c| !c.is_whitespace()).count();
    let pages = xdoc_model::pptx::pptx_visible_slide_count(&deck);
    let total = xdoc_model::pptx::pptx_total_slide_count(&deck);
    let info = if deck.truncated {
        format!(
            "演示文稿 · {name} · 共 {total} 页（快速预览中…）· {}",
            fmt_size(size)
        )
    } else {
        format!(
            "演示文稿 · {name} · {pages}页 · {} · {chars}字",
            fmt_size(size)
        )
    };
    RichFilePreview {
        view: FileView {
            text: text_head(&deck.plain),
            info,
            mono: false,
        },
        doc: Some(RichDoc::Pptx(Arc::new(deck))),
        path: path.to_string(),
    }
}

fn preview_single(path: &str) -> RichFilePreview {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            return plain_preview(FileView {
                text: format!("（文件不存在，可能已移动或删除）\n{path}"),
                info: "文件 · 不存在".to_string(),
                mono: false,
            })
        }
    };
    if meta.is_dir() {
        return plain_preview(preview_dir(path));
    }
    let size = meta.len();
    let ext = extension(path);
    // 结构化文档优先走 xdoc-model（失败降级为元数据卡）。
    if is_rich_ext(&ext) {
        if size > DOC_MAX_BYTES {
            let mut card = binary_card(path, &ext, size, &meta, "文件过大，仅显示信息");
            card.info = card.info.replace("过大", "过大（超过 64 MB 预览上限）");
            return plain_preview(card);
        }
        return match rich_parse(path, &ext, size, &meta) {
            Ok(rp) => rp,
            Err(_) => plain_preview(binary_card(
                path,
                &ext,
                size,
                &meta,
                "文件解析失败，仅显示信息",
            )),
        };
    }
    if ext == "rtf" {
        if size > DOC_MAX_BYTES {
            return plain_preview(binary_card(path, &ext, size, &meta, "文件过大，仅显示信息"));
        }
        return match xdoc_model::extract::load_text(Path::new(path), "rtf") {
            Ok(t) => {
                let text = collapse_blank_lines(&t).trim().to_string();
                let text = if text.is_empty() {
                    "（未提取到正文）".to_string()
                } else {
                    text
                };
                let n = text.chars().count();
                plain_preview(FileView {
                    text,
                    info: format!("RTF · {} · {} · {n}字", file_name(path), fmt_size(size)),
                    mono: false,
                })
            }
            Err(_) => plain_preview(binary_card(
                path,
                &ext,
                size,
                &meta,
                "RTF 解析失败，仅显示信息",
            )),
        };
    }
    if ext == "pdf" {
        if size > DOC_MAX_BYTES {
            return plain_preview(binary_card(path, &ext, size, &meta, "PDF 过大，仅显示信息"));
        }
        return match preview_pdf_rich(path, size) {
            Ok(rp) => rp,
            Err(_) => plain_preview(preview_pdf(path, size, &meta)),
        };
    }
    let head = read_head(path);
    if ext_hit(&ext) || sniff_text(&head) {
        return plain_preview(preview_text(path, &ext, size, &head));
    }
    // 二进制：元数据卡（大小/类型/修改时间），内容不读。
    plain_preview(binary_card(
        path,
        &ext,
        size,
        &meta,
        "二进制文件，暂不支持内容预览",
    ))
}

fn is_rich_ext(ext: &str) -> bool {
    matches!(
        ext,
        "docx"
            | "doc"
            | "odt"
            | "ott"
            | "msg"
            | "xlsx"
            | "xlsm"
            | "xls"
            | "ods"
            | "ots"
            | "csv"
            | "tsv"
            | "pptx"
            | "ppt"
            | "odp"
            | "otp"
            | "md"
            | "markdown"
            | "mdown"
    )
}

fn text_head(s: &str) -> String {
    s.chars().take(RICH_TEXT_MAX_CHARS).collect()
}

/// 解析结构化文档。失败返回 Err，由调用方降级元数据卡。
fn rich_parse(
    path: &str,
    ext: &str,
    size: u64,
    meta: &std::fs::Metadata,
) -> Result<RichFilePreview, String> {
    let p = Path::new(path);
    let name = file_name(path);
    match ext {
        "docx" | "doc" | "odt" | "ott" | "msg" => {
            let d = xdoc_model::parse_docx_any(p)?;
            let chars = d.plain.chars().filter(|c| !c.is_whitespace()).count();
            let tables = d
                .blocks
                .iter()
                .filter(|b| matches!(b, xdoc_model::docx::DocxBlock::Table(_)))
                .count();
            let images = d
                .blocks
                .iter()
                .filter(|b| matches!(b, xdoc_model::docx::DocxBlock::Image(_)))
                .count();
            let mut info = format!("文档 · {name} · {}段 · {chars}字 · {}", d.blocks.len(), fmt_size(size));
            if tables > 0 {
                info.push_str(&format!(" · {tables}表"));
            }
            if images > 0 {
                info.push_str(&format!(" · {images}图"));
            }
            Ok(RichFilePreview {
                view: FileView {
                    text: text_head(&d.plain),
                    info,
                    mono: false,
                },
                doc: Some(RichDoc::Docx(Arc::new(d))),
                path: path.to_string(),
            })
        }
        "xlsx" | "xlsm" => {
            // 首屏解析：大表先给前几千行（虚拟滚动足够），不阻塞预览切换。
            let wb = xdoc_model::xlsx::parse_fast(path)?;
            sheet_preview(path, name, size, meta, wb)
        }
        "xls" | "ods" | "ots" | "csv" | "tsv" => {
            let wb = xdoc_model::parse_sheet_any(p)?;
            sheet_preview(path, name, size, meta, wb)
        }
        "pptx" | "ppt" | "odp" | "otp" => {
            // 大 pptx 首屏只解析前几页立即秒开，剩余页由后台 `pptx_full_preview` 补全。
            let deck = if ext == "pptx" {
                xdoc_model::parse_deck_any_fast(
                    p,
                    xdoc_model::pptx::FAST_PREVIEW_SLIDES,
                )?
            } else {
                xdoc_model::parse_deck_any(p)?
            };
            Ok(deck_preview(path, name, size, deck))
        }
        "md" | "markdown" | "mdown" => {
            if size > MD_MAX_BYTES {
                return Err("markdown 超过富预览上限".into());
            }
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let (body, _) = xdoc_model::text::decode_bytes(&bytes);
            let doc = xdoc_model::markdown::parse(&body);
            let chars = doc.plain.chars().filter(|c| !c.is_whitespace()).count();
            Ok(RichFilePreview {
                view: FileView {
                    text: text_head(&body),
                    info: format!(
                        "Markdown · {name} · {}块 · {chars}字 · {}",
                        doc.blocks.len(),
                        fmt_size(size)
                    ),
                    mono: false,
                },
                doc: Some(RichDoc::Markdown(Arc::new(doc))),
                path: path.to_string(),
            })
        }
        _ => Err(format!("不支持的富预览类型：{ext}")),
    }
}

fn sheet_preview(
    path: &str,
    name: String,
    size: u64,
    _meta: &std::fs::Metadata,
    wb: xdoc_model::xlsx::Workbook,
) -> Result<RichFilePreview, String> {
    let Some(sheet) = wb.sheets.get(wb.focus_sheet).or_else(|| wb.sheets.first()) else {
        return Err("工作簿没有工作表".into());
    };
    let cols = sheet.cols().max(1);
    let rows = sheet.rows.len();
    let total = sheet.total_rows.max(rows);
    // 纯文本降级摘录（预览辅助/测试用）：首表前 30 行 TSV。
    let mut lines = Vec::new();
    for row in sheet.rows.iter().take(TABLE_MAX_ROWS) {
        let mut cells: Vec<String> = row.iter().take(TABLE_MAX_COLS).cloned().collect();
        while cells.last().is_some_and(|c| c.is_empty()) {
            cells.pop();
        }
        lines.push(cells.join("\t"));
    }
    let text = if lines.is_empty() {
        "（空表格）".to_string()
    } else {
        lines.join("\n")
    };
    let mut info = format!(
        "表格 · {name} · {} · {total}行×{cols}列 · {}",
        sheet.name,
        fmt_size(size)
    );
    if total > rows {
        info.push_str(&format!("（仅前{rows}行）"));
    }
    if wb.sheets.len() > 1 {
        info.push_str(&format!("（共{}表）", wb.sheets.len()));
    }
    let _ = _meta;
    Ok(RichFilePreview {
        view: FileView {
            text,
            info,
            mono: true,
        },
        doc: Some(RichDoc::Xlsx(Arc::new(wb))),
        path: path.to_string(),
    })
}

/// 元数据卡：大小/类型/修改时间/路径 + 一句备注，内容不读。
fn binary_card(
    path: &str,
    ext: &str,
    size: u64,
    meta: &std::fs::Metadata,
    note: &str,
) -> FileView {
    let kind = if ext.is_empty() {
        "未知类型文件".to_string()
    } else {
        format!("{} 文件", ext.to_uppercase())
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| clipx_core::time::format_datetime(d.as_millis() as i64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未知".to_string());
    let name = file_name(path);
    let text = format!(
        "（{note}）\n\n文件名：{name}\n类型：{kind}\n大小：{}（{size} 字节）\n修改时间：{modified}\n位置：{path}",
        fmt_size(size),
    );
    FileView {
        text,
        info: format!("文件 · {name} · {kind} · {} · {}", fmt_size(size), modified_ago(meta)),
        mono: false,
    }
}

/// 文件夹：子项清单（目录优先按名排序，超限截断）。
fn preview_dir(path: &str) -> FileView {
    let mut entries: Vec<(String, bool, u64)> = Vec::new();
    let mut total = 0usize;
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            total += 1;
            let ft = e.file_type().ok();
            let is_dir = ft.map(|t| t.is_dir()).unwrap_or(false);
            let size = if is_dir {
                0
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            };
            entries.push((e.file_name().to_string_lossy().to_string(), is_dir, size));
        }
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    let shown = entries.len().min(DIR_LIST_MAX);
    let mut lines = Vec::with_capacity(shown);
    for (name, is_dir, size) in entries.iter().take(shown) {
        if *is_dir {
            lines.push(format!("📁 {name}/"));
        } else {
            lines.push(format!("📄 {name} · {}", fmt_size(*size)));
        }
    }
    if lines.is_empty() {
        lines.push("（空文件夹）".to_string());
    }
    let mut info = format!("文件夹 · {total} 项");
    if total > shown {
        info.push_str(&format!("（仅列前 {shown} 项）"));
    }
    FileView {
        text: lines.join("\n"),
        info,
        mono: false,
    }
}

/// 文本摘录：BOM/UTF-16LE 解码，其余按 UTF-8（失败则 lossy，保证永不 panic）。
fn preview_text(path: &str, ext: &str, size: u64, head: &[u8]) -> FileView {
    let truncated = size > head.len() as u64;
    let mut text = decode_text(head);
    if text.trim().is_empty() {
        text = "（空文件）".to_string();
    }
    let name = file_name(path);
    let mut info = format!(
        "文件 · {name} · {} · {} 行",
        fmt_size(size),
        text.lines().count()
    );
    if truncated {
        info.push_str("（仅头部预览）");
    }
    FileView {
        text,
        info,
        mono: MONO_EXTS.contains(&ext),
    }
}

/// 连续 3+ 换行压成两个（空段落/页分隔会产生多余空行，保留一段间距）。
fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut nl = 0;
    for c in s.chars() {
        if c == '\n' {
            nl += 1;
            if nl <= 2 {
                out.push(c);
            }
        } else {
            nl = 0;
            out.push(c);
        }
    }
    out
}

/// PDF 富预览：`xdoc-model::pdf` 解析页树（供 UI 光栅翻页），再用 `pdf-extract` 提文本做信息栏与降级。
/// 渲染模型失败返回 Err，由调用方回退到旧文本/元数据卡路径。
fn preview_pdf_rich(path: &str, size: u64) -> Result<RichFilePreview, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let doc = xdoc_model::pdf::PdfDocument::from_bytes(bytes.clone())?;
    let pages = doc.page_count();
    let first_page = doc.render_page(0, xdoc_model::pdf::DEFAULT_MAX_EDGE)?;
    let name = file_name(path);
    let text = pdf_extract::extract_text_from_mem(&bytes)
        .unwrap_or_default()
        .trim()
        .to_string();
    let chars = text.chars().filter(|c| !c.is_whitespace()).count();
    let mut info = format!("PDF · {name} · {pages}页 · {}", fmt_size(size));
    if chars > 0 {
        info.push_str(&format!(" · {chars}字"));
    } else {
        info.push_str(" · 无文本层");
    }
    let text = if text.is_empty() {
        "（未提取到文本，可能是扫描图片型 PDF；页面渲染仍可用）".to_string()
    } else {
        text
    };
    Ok(RichFilePreview {
        view: FileView {
            text: text_head(&text),
            info,
            mono: false,
        },
        doc: Some(RichDoc::Pdf(Arc::new(PdfPreview {
            doc: Arc::new(doc),
            first_page: Arc::new(first_page),
        }))),
        path: path.to_string(),
    })
}

/// PDF 文本提取（只提文本不渲染；扫描件无文本属正常）。失败降级元数据卡。
fn preview_pdf(path: &str, size: u64, meta: &std::fs::Metadata) -> FileView {
    let ext = extension(path);
    let name = file_name(path);
    if size > DOC_MAX_BYTES {
        return binary_card(path, &ext, size, meta, "PDF 过大，仅显示信息");
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return binary_card(path, &ext, size, meta, "PDF 读取失败，仅显示信息"),
    };
    match pdf_extract::extract_text_from_mem(&bytes) {
        Ok(t) => {
            let text = t.trim().to_string();
            if text.is_empty() {
                return FileView {
                    text: "（未提取到文本，可能是扫描图片型 PDF）".to_string(),
                    info: format!("PDF · {name} · {}", fmt_size(size)),
                    mono: false,
                };
            }
            let n = text.chars().count();
            FileView {
                text,
                info: format!("PDF · {name} · {} · {n}字", fmt_size(size)),
                mono: false,
            }
        }
        Err(_) => binary_card(path, &ext, size, meta, "PDF 解析失败，仅显示信息"),
    }
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_lowercase()
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

fn ext_hit(ext: &str) -> bool {
    !ext.is_empty() && (TEXT_EXTS.contains(&ext) || MONO_EXTS.contains(&ext))
}

/// 无 NUL 即当文本（覆盖无扩展名的脚本/日志；空文件也当文本）。
fn sniff_text(head: &[u8]) -> bool {
    head.iter().take(SNIFF_LEN).all(|&b| b != 0)
}

fn read_head(path: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(HEAD_MAX_BYTES).read_to_end(&mut buf);
    }
    buf
}

fn decode_text(head: &[u8]) -> String {
    // UTF-8 BOM
    if let Some(rest) = head.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    // UTF-16LE BOM（Windows 记事本常见）
    if let Some(rest) = head.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(s) = std::str::from_utf8(head) {
        return s.to_owned();
    }
    // 非 UTF-8：中文 Windows 记事本默认存 GBK；解出来含 CJK 则采用，
    // 否则回落 lossy（保证永不 panic、不吐乱码占位）。
    let (gbk, _, _) = encoding_rs::GBK.decode(head);
    if gbk.chars().any(is_cjk) {
        return gbk.into_owned();
    }
    String::from_utf8_lossy(head).into_owned()
}

fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{4E00}'..='\u{9FFF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{3040}'..='\u{30FF}'
        | '\u{AC00}'..='\u{D7AF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}')
}

fn fmt_size(n: u64) -> String {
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

fn modified_ago(meta: &std::fs::Metadata) -> String {
    let now = clipx_core::now_ms();
    match meta.modified().ok().and_then(|t| t.elapsed().ok()) {
        Some(d) => {
            let ms = now.saturating_sub(d.as_millis() as i64);
            format!("{}修改", clipx_core::time::time_ago(ms, now))
        }
        None => "时间未知".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_file(name: &str, bytes: &[u8]) -> String {
        let dir = std::env::temp_dir().join("clipx-doc-test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().to_string()
    }

    #[test]
    fn empty_and_missing() {
        let v = preview(&[]);
        assert_eq!(v.text, "（空内容）");
        let v = preview(&["C:\\surely\\not\\exist\\x.txt".to_string()]);
        assert!(v.text.contains("文件不存在"), "{}", v.text);
        assert_eq!(v.info, "文件 · 不存在");
    }

    #[test]
    fn multi_paths_keep_list() {
        let v = preview(&["a".to_string(), "b".to_string()]);
        assert_eq!(v.text, "a\nb");
        assert_eq!(v.info, "文件 · 2 项");
    }

    #[test]
    fn text_excerpt_with_info() {
        let p = tmp_file("a.txt", "hello\n世界\n".as_bytes());
        let v = preview(&[p]);
        assert_eq!(v.text, "hello\n世界\n");
        assert!(!v.mono);
        assert!(v.info.contains("2 行"), "{}", v.info);
        assert!(v.info.contains("B"), "{}", v.info);
    }

    #[test]
    fn code_is_mono_and_binary_is_card() {
        let p = tmp_file("a.json", br#"{"a": 1}"#);
        let v = preview(&[p]);
        assert!(v.mono);
        let p = tmp_file("a.bin", &[0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]);
        let v = preview(&[p]);
        assert!(!v.mono);
        assert!(v.text.contains("二进制"), "{}", v.text);
        assert!(v.text.contains("文件名：a.bin"), "{}", v.text);
        assert!(v.text.contains("修改时间："), "{}", v.text);
        assert!(v.text.contains("位置："), "{}", v.text);
        assert!(v.info.contains("BIN 文件"), "{}", v.info);
    }

    #[test]
    fn bom_and_utf16le_decoded() {
        let mut utf8bom = vec![0xEF, 0xBB, 0xBF];
        utf8bom.extend_from_slice("中文".as_bytes());
        let p = tmp_file("bom.txt", &utf8bom);
        assert_eq!(preview(&[p]).text, "中文");

        let mut u16: Vec<u8> = vec![0xFF, 0xFE];
        for u in "中文".encode_utf16() {
            u16.extend_from_slice(&u.to_le_bytes());
        }
        let p = tmp_file("u16.txt", &u16);
        assert_eq!(preview(&[p]).text, "中文");
    }

    #[test]
    fn dir_lists_children() {
        let dir = std::env::temp_dir().join("clipx-doc-test-dir");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("b.txt"), b"x").unwrap();
        let v = preview(&[dir.to_string_lossy().to_string()]);
        assert!(v.info.contains("2 项"), "{}", v.info);
        assert!(v.text.contains("sub/"), "{}", v.text);
        assert!(v.text.contains("b.txt"), "{}", v.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gbk_fallback_decoded() {
        // "中文测试" 的 GBK 字节（中文 Windows 记事本默认编码）
        let p = tmp_file(
            "gbk.txt",
            &[0xD6, 0xD0, 0xCE, 0xC4, 0xB2, 0xE2, 0xCA, 0xD4],
        );
        assert_eq!(preview(&[p]).text, "中文测试");
    }

    fn tmp_zip_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("clipx-doc-test");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(name)
    }

    /// 测试用 zip（Stored 不压缩，不依赖压缩特性）。
    fn write_zip(path: &std::path::Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let f = std::fs::File::create(path).unwrap();
        let mut w = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn docx_rich_model_parsed() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:t xml:space="preserve"> 世界</w:t></w:r></w:p><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>标题</w:t></w:r></w:p><w:p><w:r><w:t>第二段&amp;more</w:t></w:r></w:p></w:body></w:document>"#;
        let p = tmp_zip_path("t.docx");
        write_zip(
            &p,
            &[
                (
                    "[Content_Types].xml",
                    br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
                ),
                ("word/document.xml", doc.as_bytes()),
            ],
        );
        let p = p.to_string_lossy().to_string();
        let rp = preview_rich(&[p.clone()]);
        assert!(matches!(rp.doc, Some(RichDoc::Docx(_))), "docx 应产出富模型");
        assert_eq!(rp.path, p);
        assert!(rp.view.text.contains("Hello 世界"), "{}", rp.view.text);
        assert!(rp.view.text.contains("第二段&more"), "{}", rp.view.text);
        assert!(rp.view.info.contains("文档"), "{}", rp.view.info);
    }

    #[test]
    fn docx_missing_part_degrades_to_card() {
        let p = tmp_zip_path("bad.docx");
        write_zip(&p, &[("random.txt", b"nope")]);
        let rp = preview_rich(&[p.to_string_lossy().to_string()]);
        assert!(rp.doc.is_none());
        assert!(rp.view.text.contains("解析失败"), "{}", rp.view.text);
    }

    #[test]
    fn markdown_rich_model_parsed() {
        let p = tmp_file("a.md", b"# Title\n\n- one\n- two\n\n| A | B |\n|---|---|\n| 1 | 2 |\n");
        let rp = preview_rich(&[p]);
        match &rp.doc {
            Some(RichDoc::Markdown(d)) => {
                assert!(d.blocks.len() >= 3);
                assert!(d.plain.contains("Title"));
            }
            other => panic!("expected markdown doc, got {other:?}"),
        }
        assert!(rp.view.info.contains("Markdown"));
    }

    const XLSX_CT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/></Types>"#;
    const XLSX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    const XLSX_WB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    const XLSX_WBRELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#;
    const XLSX_SHEET: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2"><v>42</v></c><c r="B2"><v>3.5</v></c></row></sheetData></worksheet>"#;
    const XLSX_SST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2"><si><t>姓名</t></si><si><t>分数</t></si></sst>"#;

    #[test]
    fn xlsx_rich_workbook_parsed() {
        let p = tmp_zip_path("t.xlsx");
        write_zip(
            &p,
            &[
                ("[Content_Types].xml", XLSX_CT.as_bytes()),
                ("_rels/.rels", XLSX_RELS.as_bytes()),
                ("xl/workbook.xml", XLSX_WB.as_bytes()),
                ("xl/_rels/workbook.xml.rels", XLSX_WBRELS.as_bytes()),
                ("xl/worksheets/sheet1.xml", XLSX_SHEET.as_bytes()),
                ("xl/sharedStrings.xml", XLSX_SST.as_bytes()),
            ],
        );
        let rp = preview_rich(&[p.to_string_lossy().to_string()]);
        match &rp.doc {
            Some(RichDoc::Xlsx(wb)) => {
                let sh = &wb.sheets[0];
                assert!(sh.rows[0].iter().any(|c| c == "姓名"));
                assert!(sh.rows[1].iter().any(|c| c == "42"));
            }
            other => panic!("expected workbook, got {other:?}"),
        }
        assert!(rp.view.text.contains("姓名"), "{}", rp.view.text);
        assert!(rp.view.info.contains("Sheet1"), "{}", rp.view.info);
        assert!(rp.view.info.contains("2行"), "{}", rp.view.info);
    }

    /// 首屏超出行数上限的 xlsx：`preview_rich` 走快照并标注「仅前 N 行」，
    /// 后台 `xlsx_full_preview` 必须补齐剩余行且去掉截断提示（滚动条按全表展开）。
    #[test]
    fn xlsx_full_preview_fills_rows_beyond_fast_screen() {
        let mut sheet = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        for r in 1..=5001 {
            sheet.push_str(&format!(
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c></row>"#
            ));
        }
        sheet.push_str("</sheetData></worksheet>");
        let p = tmp_zip_path("big.xlsx");
        write_zip(
            &p,
            &[
                ("[Content_Types].xml", XLSX_CT.as_bytes()),
                ("_rels/.rels", XLSX_RELS.as_bytes()),
                ("xl/workbook.xml", XLSX_WB.as_bytes()),
                ("xl/_rels/workbook.xml.rels", XLSX_WBRELS.as_bytes()),
                ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
                ("xl/sharedStrings.xml", XLSX_SST.as_bytes()),
            ],
        );
        let path = p.to_string_lossy().to_string();
        let fast = preview_rich(std::slice::from_ref(&path));
        let (fast_rows, fast_total) = match &fast.doc {
            Some(RichDoc::Xlsx(wb)) => (wb.sheets[0].rows.len(), wb.sheets[0].total_rows),
            other => panic!("expected workbook, got {other:?}; info={}", fast.view.info),
        };
        assert_eq!((fast_rows, fast_total), (5000, 5001));
        assert!(fast.view.info.contains("仅前5000行"), "{}", fast.view.info);

        let full = xlsx_full_preview(&path).expect("full xlsx preview");
        let (full_rows, full_total, last_cell) = match &full.doc {
            Some(RichDoc::Xlsx(wb)) => (
                wb.sheets[0].rows.len(),
                wb.sheets[0].total_rows,
                wb.sheets[0].rows[5000].first().cloned(),
            ),
            other => panic!("expected workbook, got {other:?}"),
        };
        assert_eq!((full_rows, full_total), (5001, 5001));
        assert_eq!(last_cell.as_deref(), Some("5001"));
        assert!(!full.view.info.contains("仅前"), "{}", full.view.info);
    }

    #[test]
    fn csv_becomes_rich_sheet() {
        let p = tmp_file("t.csv", "姓名,分数\n张三,42\n".as_bytes());
        let rp = preview_rich(&[p]);
        match &rp.doc {
            Some(RichDoc::Xlsx(wb)) => {
                let sh = &wb.sheets[0];
                // CSV 首行作为表头单独存放，rows 只含数据行。
                assert_eq!(sh.header.as_ref().unwrap()[0], "姓名");
                assert_eq!(sh.rows.len(), 1);
                assert_eq!(sh.rows[0][0], "张三");
                assert_eq!(sh.rows[0][1], "42");
            }
            other => panic!("expected workbook from csv, got {other:?}"),
        }
    }

    #[test]
    fn pptx_rich_deck_parsed() {
        let slide = |t: &str| {
            format!(
                r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let p = tmp_zip_path("t.pptx");
        let s1 = slide("页1");
        let s2 = slide("页2");
        let s10 = slide("页10");
        write_zip(
            &p,
            &[
                (
                    "[Content_Types].xml",
                    br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#,
                ),
                (
                    "ppt/presentation.xml",
                    br#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId3"/></p:sldIdLst><p:sldSz cx="960" cy="540"/></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide10.xml"/></Relationships>"#,
                ),
                ("ppt/slides/slide10.xml", s10.as_bytes()),
                ("ppt/slides/slide2.xml", s2.as_bytes()),
                ("ppt/slides/slide1.xml", s1.as_bytes()),
            ],
        );
        let rp = preview_rich(&[p.to_string_lossy().to_string()]);
        assert!(matches!(rp.doc, Some(RichDoc::Pptx(_))), "pptx 应产出富模型");
        let (i1, i2, i10) = (
            rp.view.text.find("页1").unwrap_or(usize::MAX),
            rp.view.text.find("页2").unwrap_or(usize::MAX),
            rp.view.text.find("页10").unwrap_or(usize::MAX),
        );
        assert!(i1 < i2 && i2 < i10, "{}", rp.view.text);
        assert!(rp.view.info.contains("3页"), "{}", rp.view.info);
    }

    /// 手工最小 PDF（xref 偏移程序计算，保证合法）。
    fn minimal_pdf() -> Vec<u8> {
        let content =
            b"BT /F1 24 Tf 100 700 Td (Hello PDF) Tj ET\nBT /F1 24 Tf 100 660 Td (Second Line) Tj ET\n";
        let mut objs: Vec<Vec<u8>> = Vec::new();
        objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objs.push(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
        objs.push(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_vec(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"endstream");
        objs.push(stream);
        objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(o);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
                objs.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn pdf_text_extracted() {
        let dir = std::env::temp_dir().join("clipx-doc-test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("t.pdf");
        std::fs::write(&p, minimal_pdf()).unwrap();
        let v = preview(&[p.to_string_lossy().to_string()]);
        assert!(v.text.contains("Hello PDF"), "{}", v.text);
        assert!(v.text.contains("Second Line"), "{}", v.text);
        assert!(v.info.contains("PDF"), "{}", v.info);
    }

    #[test]
    fn pdf_rich_preview_provides_renderable_document() {
        let p = tmp_file("rich.pdf", &minimal_pdf());
        let rp = preview_rich(&[p.clone()]);
        assert!(rp.view.info.contains("PDF"), "{}", rp.view.info);
        assert!(rp.view.info.contains("1页"), "{}", rp.view.info);
        let Some(RichDoc::Pdf(p)) = rp.doc else {
            panic!("PDF 应产出 RichDoc::Pdf");
        };
        assert_eq!(p.doc.page_count(), 1);
        assert!(p.first_page.width > 0 && p.first_page.height > 0);
        let page = p.doc.render_page(0, 600).expect("render pdf page");
        assert!(page.width > 0 && page.height > 0);
        assert_eq!(page.rgba.len(), page.width as usize * page.height as usize * 4);
        assert!(rp.path.ends_with("rich.pdf"));
    }

    #[test]
    fn pdf_garbage_degrades_to_card() {
        let p = tmp_file("bad.pdf", b"%PDF-1.4\nnot really a pdf");
        let v = preview(&[p]);
        assert!(
            v.text.contains("解析失败") || v.text.contains("未提取到文本"),
            "{}",
            v.text
        );
    }

    #[test]
    fn oversize_table_degrades_to_card() {
        let p = tmp_file("big.xlsx", b"PK\x03\x04");
        let m = std::fs::metadata(&p).unwrap();
        let v = binary_card(&p, "xlsx", DOC_MAX_BYTES + 1, &m, "文件过大，仅显示信息");
        assert!(v.text.contains("过大"), "{}", v.text);
        assert!(v.info.contains("XLSX 文件"), "{}", v.info);
    }
}