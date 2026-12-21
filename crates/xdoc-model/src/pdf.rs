//! PDF 页面光栅化（纯 Rust，`hayro` 后端，跨平台）。
//!
//! 模型层不绑定任何 GUI：这里只负责把 PDF 页渲染成 RGBA 像素（以及按需编码 PNG），
//! GPUI / Web / 命令行调用方都可以直接复用。与旧的 `pdfium` 方案相比，不再需要
//! 随包分发 `pdfium.dll` / `.dylib` / `.so`，Windows / macOS / Linux 走同一份代码。
//!
//! 典型用法：
//! - 需要连续翻页时缓存 [`PdfDocument`]（只读一次文件、只解析一次页树），再逐页
//!   调用 [`PdfDocument::render_page`]；
//! - 只需要单页（FindX 预览 worker 等）时用 [`render_page`] / [`render_first_page`]；
//! - 旧的 PNG 接口仍保留在 [`crate::extract::pdf_page`] / [`crate::extract::pdf_first_page`]。
//!
//! 字体回退：PDF 内嵌字体由 `hayro` 直接解析；未内嵌的 CJK 字体（如
//! `STSong-Light`）会按需从系统字体里挑一个回退字体（可用环境变量
//! `XDOC_PDF_FALLBACK_FONT` 指定字体文件覆盖）。找不到时退回标准 14 字体，
//! 不会阻塞页面其余内容的渲染。

use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use hayro::hayro_interpret::font::FontQuery;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;

/// 文件读取上限（与 `extract::MAX_FILE` 一致）。
pub const MAX_PDF_BYTES: u64 = 512 * 1024 * 1024;
/// 默认渲染长边像素。
pub const DEFAULT_MAX_EDGE: u32 = 1600;
/// 渲染长边下限，避免缩略图过小导致文字糊成一片。
pub const MIN_MAX_EDGE: u32 = 200;
/// 渲染长边上限，限制单页内存（3072² × 4 ≈ 36 MiB）。
pub const MAX_MAX_EDGE: u32 = 3072;

/// 单页光栅结果。像素为行主序、非预乘 RGBA8，页面背景已填充白色。
#[derive(Clone)]
pub struct PdfPage {
    /// 渲染后的像素宽。
    pub width: u32,
    /// 渲染后的像素高。
    pub height: u32,
    /// 行主序 RGBA8 像素（`width * height * 4` 字节）。
    pub rgba: Vec<u8>,
    /// 从 0 开始的页索引（请求越界时会被夹紧到最后一页）。
    pub page_index: u32,
    /// 文档总页数。
    pub page_count: u32,
    /// 页面在 PDF 中的宽度（pt，已计入页面旋转）。
    pub page_width_pt: f32,
    /// 页面在 PDF 中的高度（pt，已计入页面旋转）。
    pub page_height_pt: f32,
}

impl PdfPage {
    /// 宽高比（宽 / 高）。
    pub fn aspect_ratio(&self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// 编码为 PNG。像素已是不透明白底 RGBA，适合作为 worker / IPC 输出。
    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        if self.width == 0
            || self.height == 0
            || self.rgba.len() != self.width as usize * self.height as usize * 4
        {
            return Err("PDF 位图数据无效".into());
        }
        let img = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .ok_or_else(|| "PDF 位图数据无效".to_string())?;
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| format!("PDF 编码失败：{e}"))?;
        if png.is_empty() || png.len() > 24 * 1024 * 1024 {
            return Err("PDF 渲染输出异常".into());
        }
        Ok(png)
    }
}

impl fmt::Debug for PdfPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdfPage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .field("page_index", &self.page_index)
            .field("page_count", &self.page_count)
            .field("page_width_pt", &self.page_width_pt)
            .field("page_height_pt", &self.page_height_pt)
            .finish()
    }
}

/// 已加载的 PDF 文档，可跨线程复用、连续渲染多页。
pub struct PdfDocument {
    pdf: Pdf,
}

// `Pdf` 内部全部是不可变页树 + `Arc`/锁，可安全在预览线程之间共享。
// 这里显式断言一次，避免依赖升级后悄悄丢失 Send/Sync。
#[allow(dead_code)]
fn assert_pdf_types_send_sync() {
    fn assert<T: Send + Sync>() {}
    assert::<PdfDocument>();
    assert::<PdfPage>();
}

impl fmt::Debug for PdfDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdfDocument")
            .field("page_count", &self.page_count())
            .finish()
    }
}

impl PdfDocument {
    /// 从路径加载 PDF（限制文件大小）。
    pub fn load(path: &Path) -> Result<Self, String> {
        let len = std::fs::metadata(path)
            .map_err(|e| format!("读取 PDF 失败：{e}"))?
            .len();
        if len > MAX_PDF_BYTES {
            return Err("PDF 超过 512 MiB 预览上限".into());
        }
        let bytes = std::fs::read(path).map_err(|e| format!("读取 PDF 失败：{e}"))?;
        Self::from_bytes(bytes)
    }

    /// 从内存字节加载 PDF。
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.len() as u64 > MAX_PDF_BYTES {
            return Err("PDF 超过 512 MiB 预览上限".into());
        }
        let parsed = catch_unwind(AssertUnwindSafe(|| Pdf::new(bytes)))
            .map_err(|_| "PDF 解析失败：文件结构损坏".to_string())?;
        let pdf = parsed.map_err(|e| match e {
            LoadPdfError::Decryption(_) => "PDF 已加密，无法预览".to_string(),
            LoadPdfError::Invalid => "PDF 解析失败：文件结构无效".to_string(),
        })?;
        if pdf.pages().is_empty() {
            return Err("此 PDF 没有可显示的页面".into());
        }
        Ok(Self { pdf })
    }

    /// 文档页数（加载时已保证 ≥ 1）。
    pub fn page_count(&self) -> u32 {
        self.pdf.pages().len() as u32
    }

    /// 页面在 PDF 中的尺寸（pt，已计入页面旋转）。
    pub fn page_size_pt(&self, page_index: u32) -> Result<(f32, f32), String> {
        let pages = self.pdf.pages();
        if pages.is_empty() {
            return Err("此 PDF 没有可显示的页面".into());
        }
        let idx = (page_index as usize).min(pages.len() - 1);
        let (w, h) = pages[idx].render_dimensions();
        if !(w > 0.0 && h > 0.0) {
            return Err("PDF 页面尺寸无效".into());
        }
        Ok((w, h))
    }

    /// 渲染指定页（从 0 开始，越界夹紧到最后一页），长边不超过 `max_edge`。
    pub fn render_page(&self, page_index: u32, max_edge: u32) -> Result<PdfPage, String> {
        catch_unwind(AssertUnwindSafe(|| self.render_page_inner(page_index, max_edge)))
            .map_err(|_| "PDF 页面渲染失败：文件内容异常".to_string())?
    }

    fn render_page_inner(&self, page_index: u32, max_edge: u32) -> Result<PdfPage, String> {
        let pages = self.pdf.pages();
        let count = pages.len();
        if count == 0 {
            return Err("此 PDF 没有可显示的页面".into());
        }
        let idx = (page_index as usize).min(count - 1);
        let page = &pages[idx];
        let (page_w, page_h) = page.render_dimensions();
        if !(page_w.is_finite() && page_h.is_finite() && page_w > 0.0 && page_h > 0.0) {
            return Err("PDF 页面尺寸无效".into());
        }

        let edge = max_edge.clamp(MIN_MAX_EDGE, MAX_MAX_EDGE);
        let scale = (edge as f32 / page_w).min(edge as f32 / page_h);
        let target_w = (page_w * scale).round().max(1.0);
        let target_h = (page_h * scale).round().max(1.0);
        // 极端长宽比页面兜底：避免 0 像素或单页输出超过内存上限。
        if target_w > 8192.0 || target_h > 8192.0 || target_w * target_h > 12_000_000.0 {
            return Err("PDF 页面尺寸异常，无法预览".into());
        }

        let pixmap_settings = PixmapSettings {
            x_scale: target_w / page_w,
            y_scale: target_h / page_h,
            bg_color: WHITE,
        };
        let render_cache = RenderCache::new();
        let interpreter = interpreter_settings();
        let pixmap = hayro::render(
            page,
            &render_cache,
            &interpreter,
            &RenderSettings::default(),
            &pixmap_settings,
        );
        let width = pixmap.width() as u32;
        let height = pixmap.height() as u32;
        if width == 0 || height == 0 {
            return Err("PDF 页面尺寸无效".into());
        }
        let rgba = pixmap.take_rgba8(ImageAlphaType::Alpha);
        if rgba.len() != width as usize * height as usize * 4 {
            return Err("PDF 位图数据无效".into());
        }
        Ok(PdfPage {
            width,
            height,
            rgba,
            page_index: idx as u32,
            page_count: count as u32,
            page_width_pt: page_w,
            page_height_pt: page_h,
        })
    }

    /// 编码指定页为 PNG（保留给 worker / IPC 场景）。
    pub fn render_page_png(&self, page_index: u32, max_edge: u32) -> Result<(Vec<u8>, PdfPage), String> {
        let page = self.render_page(page_index, max_edge)?;
        let png = page.to_png()?;
        Ok((png, page))
    }
}

/// 单页便捷入口：加载并渲染指定页。需要连续翻页时请改用 [`PdfDocument`]。
pub fn render_page(path: &Path, page_index: u32, max_edge: u32) -> Result<PdfPage, String> {
    PdfDocument::load(path)?.render_page(page_index, max_edge)
}

/// 渲染首页，长边默认 [`DEFAULT_MAX_EDGE`]。
pub fn render_first_page(path: &Path) -> Result<PdfPage, String> {
    render_page(path, 0, DEFAULT_MAX_EDGE)
}

/// 读取 PDF 页数。
pub fn page_count(path: &Path) -> Result<u32, String> {
    Ok(PdfDocument::load(path)?.page_count())
}

fn interpreter_settings() -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: Arc::new(|query| match query {
            FontQuery::Standard(font) => Some(font.get_font_data()),
            FontQuery::Fallback(fallback) => {
                if fallback.character_collection.is_some() {
                    if let Some((data, index)) = fallback_cjk_font() {
                        return Some((data.clone(), *index));
                    }
                }
                Some(fallback.pick_standard_font().get_font_data())
            }
        }),
        ..InterpreterSettings::default()
    }
}

/// 系统 CJK 回退字体（进程内只读一次；未触发回退时不会加载）。
fn fallback_cjk_font() -> Option<&'static (hayro::hayro_interpret::font::FontData, u32)> {
    static FONT: OnceLock<Option<(hayro::hayro_interpret::font::FontData, u32)>> = OnceLock::new();
    FONT.get_or_init(load_fallback_cjk_font).as_ref()
}

fn load_fallback_cjk_font() -> Option<(hayro::hayro_interpret::font::FontData, u32)> {
    if let Ok(spec) = std::env::var("XDOC_PDF_FALLBACK_FONT") {
        let spec = spec.trim();
        if !spec.is_empty() {
            let (path, index) = match spec.rsplit_once('#') {
                Some((p, idx)) if idx.parse::<u32>().is_ok() => (p, idx.parse().unwrap_or(0)),
                _ => (spec, 0),
            };
            if let Some(font) = read_font_file(Path::new(path), index) {
                return Some(font);
            }
        }
    }

    for (path, index) in system_cjk_candidates() {
        if let Some(font) = read_font_file(Path::new(&path), index) {
            return Some(font);
        }
    }
    None
}

fn read_font_file(path: &Path, index: u32) -> Option<(hayro::hayro_interpret::font::FontData, u32)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 64 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some((Arc::new(bytes), index))
}

#[cfg(target_os = "windows")]
fn system_cjk_candidates() -> Vec<(String, u32)> {
    // Windows 字体目录可能被重定向到用户目录，优先用 %WINDIR% 拼接常见字体名，
    // 同时保留固定盘符路径兜底。
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    let dir = format!("{windir}\\Fonts");
    vec![
        (format!("{dir}\\msyh.ttc"), 0),
        (format!("{dir}\\msyh.ttf"), 0),
        (format!("{dir}\\simhei.ttf"), 0),
        (format!("{dir}\\simsun.ttc"), 0),
        ("C:\\Windows\\Fonts\\msyh.ttc".into(), 0),
        ("C:\\Windows\\Fonts\\simhei.ttf".into(), 0),
    ]
}

#[cfg(target_os = "macos")]
fn system_cjk_candidates() -> Vec<(String, u32)> {
    vec![
        ("/System/Library/Fonts/PingFang.ttc".into(), 0),
        ("/System/Library/Fonts/Hiragino Sans GB.ttc".into(), 0),
        ("/System/Library/Fonts/STHeiti Medium.ttc".into(), 0),
        ("/System/Library/Fonts/Supplemental/Songti.ttc".into(), 0),
        ("/Library/Fonts/Arial Unicode.ttf".into(), 0),
    ]
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn system_cjk_candidates() -> Vec<(String, u32)> {
    vec![
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(), 0),
        ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc".into(), 0),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc".into(), 0),
        ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc".into(), 0),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc".into(), 0),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(), 0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf() -> Vec<u8> {
        let content = b"BT /F1 24 Tf 100 700 Td (Hello PDF) Tj ET\nBT /F1 24 Tf 100 660 Td (Second Line) Tj ET\n";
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
    fn renders_first_page_to_rgba_and_png() {
        let doc = PdfDocument::from_bytes(minimal_pdf()).expect("parse minimal pdf");
        assert_eq!(doc.page_count(), 1);
        let page = doc.render_page(0, 600).expect("render page");
        assert_eq!(page.page_index, 0);
        assert_eq!(page.page_count, 1);
        assert!(page.width > 0 && page.height > 0);
        assert!(page.width.max(page.height) <= 601);
        assert_eq!(page.rgba.len(), page.width as usize * page.height as usize * 4);
        assert!(page.rgba.chunks_exact(4).any(|px| px[0] < 128 && px[1] < 128 && px[2] < 128));
        assert!(page.page_width_pt > 600.0 && page.page_height_pt > 780.0);
        let png = page.to_png().expect("encode png");
        assert!(png.starts_with(b"\x89PNG"));
        assert!(png.len() > 100);
    }

    #[test]
    fn page_index_is_clamped_and_bad_input_degrades() {
        let doc = PdfDocument::from_bytes(minimal_pdf()).expect("parse minimal pdf");
        let page = doc.render_page(99, 300).expect("clamped render");
        assert_eq!(page.page_index, 0);

        assert!(PdfDocument::from_bytes(b"not a pdf".to_vec()).is_err());
        assert!(PdfDocument::from_bytes(Vec::new()).is_err());
    }
}