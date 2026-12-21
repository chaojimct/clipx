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

use hayro::hayro_interpret::font::{FontQuery, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::kurbo::{BezPath, Rect};
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, TransformExt,
};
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

/// PDF 文本层里的一个词（坐标均为相对页面的 0..1 归一化值，原点左上）。
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextWord {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// PDF 文本层的一行（归一化页面坐标）。
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextLine {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub words: Vec<PdfTextWord>,
}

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

    /// 抽取指定页的文本层（按行 + 词，坐标为相对页面的 0..1 归一化值，原点左上，
    /// 与 [`PdfDocument::render_page`] 的位图坐标一致）。
    ///
    /// 不需要字体嵌入或系统 OCR：直接解释 PDF 文本绘制指令，拿到每个字形的
    /// `to_unicode` 与设备空间位置；扫描版 PDF（整页只有图片）返回空列表。
    pub fn extract_text_lines(&self, page_index: u32) -> Result<Vec<PdfTextLine>, String> {
        catch_unwind(AssertUnwindSafe(|| self.extract_text_lines_inner(page_index)))
            .map_err(|_| "PDF 文本抽取失败：文件内容异常".to_string())?
    }

    fn extract_text_lines_inner(&self, page_index: u32) -> Result<Vec<PdfTextLine>, String> {
        let pages = self.pdf.pages();
        if pages.is_empty() {
            return Err("此 PDF 没有可显示的页面".into());
        }
        let idx = (page_index as usize).min(pages.len() - 1);
        let page = &pages[idx];
        let (page_w, page_h) = page.render_dimensions();
        if !(page_w.is_finite() && page_h.is_finite() && page_w > 0.0 && page_h > 0.0) {
            return Err("PDF 页面尺寸无效".into());
        }
        let initial = page.initial_transform(true).to_kurbo();
        let cache = InterpreterCache::new();
        let settings = interpreter_settings();
        let target = Rect::new(0.0, 0.0, page_w as f64, page_h as f64);
        let mut ctx = Context::new(initial, target, &cache, page.xref(), settings);
        let mut dev = TextDevice::default();
        interpret_page(page, &mut ctx, &mut dev);
        Ok(build_text_lines(dev.glyphs, page_w, page_h))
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

#[derive(Clone, Debug)]
struct RawGlyphBox {
    text: String,
    x0: f32,
    x1: f32,
    cy: f32,
    top: f32,
    bottom: f32,
    size: f32,
}

#[derive(Default)]
struct TextDevice {
    glyphs: Vec<RawGlyphBox>,
}

impl<'a> Device<'a> for TextDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<hayro::hayro_interpret::SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        _draw_mode: &DrawMode,
    ) {
        let glyphs = glyph_run.glyphs();
        for (i, g) in glyphs.iter().enumerate() {
            let text = match g.as_unicode() {
                Some(BfString::Char(c)) => {
                    if c.is_control() {
                        continue;
                    }
                    c.to_string()
                }
                Some(BfString::String(s)) => {
                    if s.is_empty() || s.chars().any(|c| c == '\0') {
                        continue;
                    }
                    s
                }
                None => continue,
            };
            // 空格只用来断词：不建字盒，靠相邻字形 x 间距就能断。
            if text.chars().all(|c| c.is_whitespace()) {
                continue;
            }
            let t = props.transform * g.transform();
            let c = t.as_coeffs();
            let ox = c[4] as f32;
            let oy = c[5] as f32;
            if !(ox.is_finite() && oy.is_finite()) {
                continue;
            }
            // hayro 的字形轮廓单位是 1/1000 em（见 hayro::glyph::fill_outline 的
            // ppem = d.abs() * 1000），所以缩放系数乘以 1000 就是设备空间字号。
            let mut size = ((c[2] as f32).powi(2) + (c[3] as f32).powi(2)).sqrt() * 1000.0;
            if !size.is_finite() || size <= 0.5 {
                size = 10.0;
            }
            let mut adv = -1.0f32;
            if let Some(next) = glyphs.get(i + 1) {
                let nt = props.transform * next.transform();
                let nx = nt.as_coeffs()[4] as f32;
                let d = nx - ox;
                if d.is_finite() && d > 0.0 && d <= size * 2.4 {
                    adv = d;
                }
            }
            if adv <= 0.0 {
                let wide = text.chars().any(is_wide_pdf_char);
                adv = size * if wide { 0.95 } else { 0.52 };
            }
            // 基线在 oy：上伸 0.86em、下伸 0.20em，覆盖常见拉丁与 CJK 字面。
            self.glyphs.push(RawGlyphBox {
                text,
                x0: ox,
                x1: ox + adv,
                cy: oy - size * 0.32,
                top: oy - size * 0.86,
                bottom: oy + size * 0.20,
                size,
            });
        }
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

fn is_wide_pdf_char(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFD
    )
}

#[derive(Default)]
struct RawWordBox {
    text: String,
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
    size: f32,
}

struct RawLineBox {
    cy: f32,
    size: f32,
    glyphs: Vec<RawGlyphBox>,
}

fn build_text_lines(mut glyphs: Vec<RawGlyphBox>, page_w: f32, page_h: f32) -> Vec<PdfTextLine> {
    // 只保留落在页面范围内的字形（裁掉的页外内容不该被选中）。
    glyphs.retain(|g| {
        let cx = (g.x0 + g.x1) * 0.5;
        cx >= -g.size && cx <= page_w + g.size && g.cy >= -g.size && g.cy <= page_h + g.size
    });
    if glyphs.is_empty() {
        return Vec::new();
    }
    glyphs.sort_by(|a, b| {
        a.cy
            .partial_cmp(&b.cy)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                a.x0
                    .partial_cmp(&b.x0)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    // 按基线/字高聚类成行。
    let mut lines: Vec<RawLineBox> = Vec::new();
    for g in glyphs {
        let mut best: Option<(usize, f32)> = None;
        for (i, l) in lines.iter().enumerate() {
            let d = (g.cy - l.cy).abs();
            let tol = l.size.max(g.size) * 0.55;
            if d <= tol && best.map_or(true, |(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        if let Some((i, _)) = best {
            let l = &mut lines[i];
            let n = l.glyphs.len() as f32;
            l.cy = (l.cy * n + g.cy) / (n + 1.0);
            l.size = l.size.max(g.size);
            l.glyphs.push(g);
        } else {
            lines.push(RawLineBox {
                cy: g.cy,
                size: g.size,
                glyphs: vec![g],
            });
        }
    }
    let mut out = Vec::new();
    for mut line in lines {
        line.glyphs.sort_by(|a, b| {
            a.x0
                .partial_cmp(&b.x0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        // 同一行内按字距并词：中日韩一字一词（保证逐字盒精确），拉丁连续字符合并成词。
        let mut words: Vec<RawWordBox> = Vec::new();
        for g in line.glyphs {
            let g_wide = g.text.chars().any(is_wide_pdf_char);
            let mut joined = false;
            if let Some(w) = words.last_mut() {
                let prev_wide = w
                    .text
                    .chars()
                    .last()
                    .map(is_wide_pdf_char)
                    .unwrap_or(false);
                let gap = g.x0 - w.x1;
                let tol = g.size.max(w.size) * 0.18;
                if !prev_wide && !g_wide && gap >= -g.size * 0.35 && gap <= tol {
                    w.text.push_str(&g.text);
                    w.x1 = w.x1.max(g.x1);
                    w.top = w.top.min(g.top);
                    w.bottom = w.bottom.max(g.bottom);
                    joined = true;
                }
            }
            if !joined {
                words.push(RawWordBox {
                    x0: g.x0,
                    x1: g.x1,
                    top: g.top,
                    bottom: g.bottom,
                    size: g.size,
                    text: g.text,
                });
            }
        }
        if words.is_empty() {
            continue;
        }
        let mut text = String::new();
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                let prev = &words[i - 1];
                let gap = w.x0 - prev.x1;
                let prev_last = prev.text.chars().last().unwrap_or(' ');
                let next_first = w.text.chars().next().unwrap_or(' ');
                if gap > w.size * 0.18
                    && !is_wide_pdf_char(prev_last)
                    && !is_wide_pdf_char(next_first)
                {
                    text.push(' ');
                }
            }
            text.push_str(&w.text);
        }
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let x0 = words.iter().map(|w| w.x0).fold(f32::INFINITY, f32::min);
        let x1 = words.iter().map(|w| w.x1).fold(f32::NEG_INFINITY, f32::max);
        let top = words.iter().map(|w| w.top).fold(f32::INFINITY, f32::min);
        let bottom = words
            .iter()
            .map(|w| w.bottom)
            .fold(f32::NEG_INFINITY, f32::max);
        let nx = (x0 / page_w).clamp(0.0, 1.0);
        let ny = (top / page_h).clamp(0.0, 1.0);
        let nx1 = (x1 / page_w).clamp(0.0, 1.0);
        let ny1 = (bottom / page_h).clamp(0.0, 1.0);
        if nx1 - nx < 0.0005 || ny1 - ny < 0.0005 {
            continue;
        }
        let norm_words: Vec<PdfTextWord> = words
            .iter()
            .filter_map(|w| {
                let wx0 = (w.x0 / page_w).clamp(0.0, 1.0);
                let wx1 = (w.x1 / page_w).clamp(0.0, 1.0);
                let wy0 = (w.top / page_h).clamp(0.0, 1.0);
                let wy1 = (w.bottom / page_h).clamp(0.0, 1.0);
                if wx1 - wx0 < 0.0005 || wy1 - wy0 < 0.0005 {
                    return None;
                }
                Some(PdfTextWord {
                    text: w.text.clone(),
                    x: wx0,
                    y: wy0,
                    w: wx1 - wx0,
                    h: wy1 - wy0,
                })
            })
            .collect();
        out.push(PdfTextLine {
            text,
            x: nx,
            y: ny,
            w: nx1 - nx,
            h: ny1 - ny,
            words: norm_words,
        });
    }
    out.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    out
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

    #[test]
    fn extracts_text_lines_with_normalized_boxes() {
        let doc = PdfDocument::from_bytes(minimal_pdf()).expect("parse minimal pdf");
        let lines = doc.extract_text_lines(0).expect("extract text");
        let joined = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Hello PDF"), "got {joined:?}");
        assert!(joined.contains("Second Line"), "got {joined:?}");
        // 标题两行应分属不同行、按从上到下排序，且框落在页面内。
        let first = lines.iter().find(|l| l.text.contains("Hello PDF")).unwrap();
        let second = lines.iter().find(|l| l.text.contains("Second Line")).unwrap();
        assert!(first.y < second.y, "lines should be top-down");
        for l in &lines {
            assert!(l.x >= 0.0 && l.x <= 1.0 && l.y >= 0.0 && l.y <= 1.0);
            assert!(l.w > 0.0 && l.h > 0.0);
            assert!(!l.words.is_empty());
            for w in &l.words {
                assert!(w.x >= 0.0 && w.x + w.w <= 1.0001);
                assert!(w.y >= 0.0 && w.y + w.h <= 1.0001);
            }
        }
        // 越界页夹紧到最后一页，仍能抽到文本。
        let clamped = doc.extract_text_lines(99).expect("clamped text");
        assert!(clamped.iter().any(|l| l.text.contains("Hello PDF")));
    }
}