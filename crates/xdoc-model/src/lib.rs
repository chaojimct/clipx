//! # xdoc-model
//!
//! 文档格式解析与版式模型（**零 UI 依赖**，可独立复用）。
//!
//! 这一层只回答两个问题：
//!   1. 这个文件里有什么？（结构 + 样式 + 文本 + 内嵌图片字节）
//!   2. 某个查询词落在文档的哪些字节区间？（字面 / 拼音对齐）
//!
//! 渲染由调用方决定：FindX 自己用 GPUI 画，其他项目可以画成 HTML、转文本、
//! 做索引、做检索高亮——都不需要把 GUI 拖进来。
//!
//! ## 支持格式
//!
//! | 格式 | 结构化模型 | 文本抽取 |
//! |------|-----------|---------|
//! | docx / doc | ✅ 富文本块（标题/run 样式/表格/列表/图片） | ✅ |
//! | xlsx / xlsm / xls | ✅ 工作表（单元格/公式文本/合并区） | ✅ |
//! | pptx / ppt | ✅ 幻灯片（master/layout 继承、绝对坐标） | ✅ |
//! | md / markdown | ✅ 块模型 | — |
//! | csv / tsv | ✅ 表格（→ Workbook） | — |
//! | rtf | — | ✅ |
//! | pdf | — | ✅（文本抽取 + hayro 页面光栅，feature `pdf`，跨平台） |
//!
//! 明确不支持：分页/文本绕排、图表/SmartArt/公式/动画、epub、邮件、
//! 压缩包内嵌（另有独立 archive 模块处理）。
//!
//! ## feature 开关
//!
//! 每个格式一个 feature，可在依赖侧裁剪：
//! ```toml
//! xdoc-model = { version = "*", default-features = false, features = ["docx", "pinyin"] }
//! ```
//! `image` / `text` / `hits` 这类基础能力不占重量级依赖，默认常开。

#[cfg(feature = "csv")]
pub mod csv;
#[cfg(feature = "docx")]
pub mod docx;
#[cfg(feature = "text")]
pub mod extract;
pub mod image;
#[cfg(feature = "markdown")]
pub mod markdown;
#[cfg(feature = "msg")]
pub mod msg;
#[cfg(feature = "odf")]
pub mod odf;
#[cfg(feature = "pdf")]
pub mod pdf;
#[cfg(feature = "pptx")]
pub mod pptx;
pub mod text;
#[cfg(feature = "xlsx")]
pub mod xlsx;

pub use image::{image_key, is_metafile_bytes};

/// 统一入口：按扩展名解析成结构化模型。
///
/// 返回 `None` = 该扩展名没有结构化模型（或解析失败），调用方可退回
/// [`extract::load_text`] 拿纯文本；FindX 就是这样降级到「文字摘录」的。
///
/// 注意：`markdown` 的解析器收的是**文本**而不是路径，这里统一按路径读文件
/// 并走 [`text::decode_bytes`]（与预览/索引同一套编码判定）。
#[cfg(any(
    feature = "docx",
    feature = "xlsx",
    feature = "pptx",
    feature = "markdown",
    feature = "csv",
    feature = "odf"
))]
pub fn parse_structured(path: &std::path::Path) -> Option<ParsedDoc> {
    let p = path.to_str()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        #[cfg(feature = "docx")]
        "docx" => docx::parse(p).ok().map(|d| ParsedDoc::Docx(std::sync::Arc::new(d))),
        #[cfg(feature = "docx")]
        "doc" => docx::parse_legacy_doc(p)
            .ok()
            .map(|d| ParsedDoc::Docx(std::sync::Arc::new(d))),
        #[cfg(feature = "markdown")]
        "md" | "markdown" => {
            let bytes = std::fs::read(path).ok()?;
            let (body, _) = text::decode_bytes(&bytes);
            Some(ParsedDoc::Markdown(markdown::parse(&body)))
        }
        #[cfg(feature = "pptx")]
        "pptx" => pptx::parse(p)
            .ok()
            .map(|d| ParsedDoc::Pptx(std::sync::Arc::new(d))),
        #[cfg(feature = "pptx")]
        "ppt" => pptx::parse_ppt(p)
            .ok()
            .map(|d| ParsedDoc::Pptx(std::sync::Arc::new(d))),
        #[cfg(feature = "xlsx")]
        "xlsx" | "xlsm" => xlsx::parse_full(p).ok().map(ParsedDoc::Xlsx),
        #[cfg(feature = "xlsx")]
        "xls" => xlsx::parse_xls(p).ok().map(ParsedDoc::Xlsx),
        #[cfg(feature = "csv")]
        "csv" | "tsv" => csv::load(p).ok().map(|t| ParsedDoc::Xlsx(t.into_workbook())),
        // ODF 复用既有三套模型：odt→Docx、ods→Xlsx、odp→Pptx。
        // 这样调用方的渲染/命中逻辑与 Office 完全共用，不必为 ODF 再写一套 UI。
        #[cfg(feature = "odf")]
        "odt" | "ott" | "ods" | "ots" | "odp" | "otp" => match odf::parse(path).ok()? {
            odf::ParsedOdf::Text(d) => Some(ParsedDoc::Docx(std::sync::Arc::new(d))),
            odf::ParsedOdf::Sheet(w) => Some(ParsedDoc::Xlsx(w)),
            odf::ParsedOdf::Deck(d) => Some(ParsedDoc::Pptx(std::sync::Arc::new(d))),
        },
        _ => None,
    }
}

/// 「块文档」类格式，统一解析成 [`docx::DocxDoc`]：
/// `docx` / `doc`（legacy）/ `odt` / `ott` / `msg`（邮件转段落）。
///
/// 预览侧只需要这一类入口：拿到块模型就能复用同一套渲染与命中逻辑，
/// 不必在每个调用点枚举格式。
#[cfg(feature = "docx")]
pub fn parse_docx_any(path: &std::path::Path) -> Result<docx::DocxDoc, String> {
    let p = path.to_str().ok_or("路径不是有效 UTF-8")?;
    let ext = ext_of(path);
    match ext.as_str() {
        "doc" => docx::parse_legacy_doc(p),
        #[cfg(feature = "odf")]
        "odt" | "ott" => odf::parse_odt(path),
        #[cfg(feature = "msg")]
        "msg" => msg::parse(path).map(|m| m.to_docx()),
        _ => docx::parse(p),
    }
}

/// 「表格」类格式 → [`xlsx::Workbook`]：`xlsx` / `xlsm` / `xls` / `ods` / `ots` / `csv` / `tsv`。
#[cfg(feature = "xlsx")]
pub fn parse_sheet_any(path: &std::path::Path) -> Result<xlsx::Workbook, String> {
    let p = path.to_str().ok_or("路径不是有效 UTF-8")?;
    let ext = ext_of(path);
    match ext.as_str() {
        "xls" => xlsx::parse_xls(p),
        #[cfg(feature = "odf")]
        "ods" | "ots" => odf::parse_ods(path),
        #[cfg(feature = "csv")]
        "csv" | "tsv" => crate::csv::load(p).map(|t| t.into_workbook()),
        _ => xlsx::parse_full(p),
    }
}

/// 「幻灯片」类格式 → [`pptx::Deck`]：`pptx` / `ppt` / `odp` / `otp`。
#[cfg(feature = "pptx")]
pub fn parse_deck_any(path: &std::path::Path) -> Result<pptx::Deck, String> {
    let p = path.to_str().ok_or("路径不是有效 UTF-8")?;
    let ext = ext_of(path);
    match ext.as_str() {
        "ppt" => pptx::parse_ppt(p),
        #[cfg(feature = "odf")]
        "odp" | "otp" => odf::parse_odp(path),
        _ => pptx::parse(p),
    }
}

/// 幻灯片快速首屏：`.pptx` 只解析前 `max_slides` 页（`Deck::truncated` 标记待补全），
/// 其余格式（传统 `.ppt` / ODP）仍完整解析。
#[cfg(feature = "pptx")]
pub fn parse_deck_any_fast(path: &std::path::Path, max_slides: usize) -> Result<pptx::Deck, String> {
    let p = path.to_str().ok_or("路径不是有效 UTF-8")?;
    let ext = ext_of(path);
    match ext.as_str() {
        "pptx" => pptx::parse_fast(p, max_slides),
        _ => parse_deck_any(path),
    }
}

fn ext_of(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// 按扩展名分派的结构化文档。
///
/// 各变体保留自己的专用模型（docx 的块、xlsx 的工作表、pptx 的幻灯片），
/// 因为它们的能力差异很大；调用方按需匹配即可，不必强行统一成「万能块」。
#[derive(Debug, Clone)]
pub enum ParsedDoc {
    #[cfg(feature = "docx")]
    Docx(std::sync::Arc<docx::DocxDoc>),
    #[cfg(feature = "markdown")]
    Markdown(markdown::MdDoc),
    #[cfg(feature = "pptx")]
    Pptx(std::sync::Arc<pptx::Deck>),
    #[cfg(feature = "xlsx")]
    Xlsx(xlsx::Workbook),
}

/// 本库能解析成结构化模型的扩展名（不含仅支持文本抽取的格式）。
#[cfg(any(
    feature = "docx",
    feature = "xlsx",
    feature = "pptx",
    feature = "markdown",
    feature = "csv",
    feature = "odf"
))]
pub fn structured_extensions() -> &'static [&'static str] {
    &[
        #[cfg(feature = "docx")]
        "docx",
        #[cfg(feature = "docx")]
        "doc",
        #[cfg(feature = "xlsx")]
        "xlsx",
        #[cfg(feature = "xlsx")]
        "xlsm",
        #[cfg(feature = "xlsx")]
        "xls",
        #[cfg(feature = "pptx")]
        "pptx",
        #[cfg(feature = "pptx")]
        "ppt",
        #[cfg(feature = "markdown")]
        "md",
        #[cfg(feature = "markdown")]
        "markdown",
        #[cfg(feature = "csv")]
        "csv",
        #[cfg(feature = "csv")]
        "tsv",
        #[cfg(feature = "odf")]
        "odt",
        #[cfg(feature = "odf")]
        "ott",
        #[cfg(feature = "odf")]
        "ods",
        #[cfg(feature = "odf")]
        "ots",
        #[cfg(feature = "odf")]
        "odp",
        #[cfg(feature = "odf")]
        "otp",
    ]
}
