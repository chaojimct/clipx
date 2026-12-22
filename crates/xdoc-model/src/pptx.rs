//! pptx 幻灯片模型：quick-xml 解析 slide XML → 每页段落 → GPUI 自绘。
//!
//! P0：在「按页分组的文本段落 + 命中高亮」之外，增加纯数据的版式模型：
//! presentation 尺寸/顺序 → master → layout → slide 的继承解析，形状/图片/
//! 表格/组合的绝对坐标（pt）。本文件不依赖 GPUI，渲染由 `rich_view` 负责。
//!
//! 还原度边界：背景/几何/填充/线/占位符继承/图片裁切/表格文本 ✓；
//! 图表、SmartArt、公式、动画、艺术字 ✗（图表/图示降级为 Placeholder）。

use crate::docx::{Align, StyledParagraph, StyledRun, TableBlock, TableCell};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 公开版式模型（单位：pt；图片字节共享 Arc）
// ---------------------------------------------------------------------------

/// 绝对坐标框（pt）。`rot` 单位为度，`flip_*` 为镜像。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub rot: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Frame {
    /// 清洗不可信数值：NaN/Inf → 0，坐标夹到 ±100_000，w/h 非负，rot 归一化。
    pub fn sanitize(mut self) -> Self {
        self.x = clamp_coord(self.x);
        self.y = clamp_coord(self.y);
        self.w = clamp_coord(self.w).max(0.0);
        self.h = clamp_coord(self.h).max(0.0);
        self.rot = normalize_rot(self.rot);
        self
    }
}

fn clamp_coord(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-100_000.0, 100_000.0)
    } else {
        0.0
    }
}

fn normalize_rot(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = v % 360.0;
    if r < 0.0 { r + 360.0 } else { r }
}

/// 填充。P0 只需要纯色；渐变保留模型（渲染可暂用 from）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Fill {
    #[default]
    None,
    Solid(u32),
    Gradient {
        from: u32,
        to: u32,
        angle: f32,
    },
}

/// 描边。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub color: u32,
    pub width: f32,
    pub dash: bool,
}

impl Default for Line {
    fn default() -> Self {
        Self {
            color: 0x000000,
            width: 0.75,
            dash: false,
        }
    }
}

/// 预设几何。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Geometry {
    Rect,
    RoundRect,
    Ellipse,
    Line,
    Other(String),
}

/// 文本垂直锚点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAnchor {
    #[default]
    Top,
    Center,
    Bottom,
}

/// 幻灯片对象（绝对坐标，pt）。
#[derive(Debug, Clone)]
pub enum SlideObject {
    Text {
        frame: Frame,
        paragraphs: Vec<StyledParagraph>,
        anchor: TextAnchor,
        /// [左, 上, 右, 下]，pt。
        inset: [f32; 4],
        /// `a:normAutofit@fontScale` 换算出的缩放系数（1.0 = 不缩放）。
        autofit: Option<f32>,
        /// 占位符类型（title/body/…）；None = 普通文本框。
        placeholder: Option<String>,
    },
    Shape {
        frame: Frame,
        geom: Geometry,
        fill: Fill,
        line: Option<Line>,
    },
    Picture {
        frame: Frame,
        /// 解析期算好的内容指纹，渲染帧用它查后台解码缓存。
        key: u64,
        data: Arc<[u8]>,
        /// [l, t, r, b]，0..1 归一化（srcRect）。
        crop: [f32; 4],
        rot: f32,
        flip_h: bool,
        flip_v: bool,
    },
    Table {
        frame: Frame,
        table: TableBlock,
    },
    Group {
        frame: Frame,
        /// 子坐标系（chOff/chExt）。
        child: Frame,
        children: Vec<SlideObject>,
    },
    /// 图表/图示/无法解码的图片等：保留位置，渲染可忽略或画占位。
    Placeholder {
        frame: Frame,
        label: String,
    },
}

/// 版式/母版装饰层：背景 + 非占位符对象（渲染顺序：背景 → objects → 幻灯片 objects）。
#[derive(Debug, Clone, Default)]
pub struct SlideLayout {
    pub background: Fill,
    pub objects: Vec<SlideObject>,
}

#[derive(Debug, Clone, Default)]
pub struct Slide {
    /// 1-based 页码（与 PowerPoint 显示一致）；备注页为 0。
    pub number: usize,
    /// 段落文本（按文档顺序）。
    pub paragraphs: Vec<String>,
    /// Some(n) = 这是第 n 页的备注页（索引里已收，预览要能看到）。
    pub notes_of: Option<usize>,
    /// 关联的备注文本（从 notesSlide rel 读取；备注页本身仍会作为尾部页保留）。
    pub notes: String,
    /// 解析成功时的版式装饰层（背景 + master/layout 非占位符对象）。
    pub layout: Option<SlideLayout>,
    /// 本页对象（已解析占位符继承）。
    pub objects: Vec<SlideObject>,
}

#[derive(Debug, Clone)]
pub struct Deck {
    pub slides: Vec<Slide>,
    /// 全文纯文本（页之间 `\n`），供命中映射。
    pub plain: String,
    /// 每段在 plain 中的字节起点（与 (slide, para) 展开顺序一致）。
    pub para_starts: Vec<usize>,
    /// 幻灯片宽度（pt），来自 `p:sldSz@cx`，默认 960。
    pub width_pt: f32,
    /// 幻灯片高度（pt），来自 `p:sldSz@cy`，默认 540。
    pub height_pt: f32,
    /// 全局段落下标 → `slides` 下标。
    pub para_slide: Vec<usize>,
    /// 演示文稿总页数（快速预览时用于先占位完整页数/滚动条）。
    pub total_slides: usize,
    /// 是否为快速首屏预览：只解析了前若干页，后台线程继续补全完整版。
    pub truncated: bool,
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            slides: Vec::new(),
            plain: String::new(),
            para_starts: Vec::new(),
            width_pt: 960.0,
            height_pt: 540.0,
            para_slide: Vec::new(),
            total_slides: 0,
            truncated: false,
        }
    }
}

impl Deck {
    /// 命中偏移 → (slides 下标, 段落下标)，用于跳转与页签定位。
    pub fn locate(&self, off: usize) -> Option<(usize, usize)> {
        if self.para_starts.is_empty() {
            return None;
        }
        let i = match self.para_starts.binary_search(&off) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        Some((self.para_slide.get(i).copied().unwrap_or(0), i))
    }
}

/// 预览中可见幻灯片的 `slides` 下标（跳过已经附着在正文页 `notes` 字段里的备注页）。
pub fn pptx_visible_slide_indices(deck: &Deck) -> Vec<usize> {
    let attached_notes: HashSet<usize> = deck
        .slides
        .iter()
        .filter(|s| s.notes_of.is_none() && !s.notes.trim().is_empty())
        .map(|s| s.number)
        .collect();
    deck.slides
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match s.notes_of {
            Some(n) if attached_notes.contains(&n) => None,
            _ => Some(i),
        })
        .collect()
}

/// 当前已解析到、可渲染的幻灯片数（不含已附着备注页）。
pub fn pptx_visible_slide_count(deck: &Deck) -> usize {
    let attached_notes: HashSet<usize> = deck
        .slides
        .iter()
        .filter(|s| s.notes_of.is_none() && !s.notes.trim().is_empty())
        .map(|s| s.number)
        .collect();
    deck.slides
        .iter()
        .filter(|s| !matches!(s.notes_of, Some(n) if attached_notes.contains(&n)))
        .count()
}

/// 演示文稿总页数（快速预览时包含尚未解析的占位页）。
pub fn pptx_total_slide_count(deck: &Deck) -> usize {
    deck.total_slides
        .max(pptx_visible_slide_count(deck))
        .max(1)
}

// ---------------------------------------------------------------------------
// 预算/上限
// ---------------------------------------------------------------------------

const MAX_PART_XML: usize = 16 * 1024 * 1024;
const MAX_PRES_XML: usize = 8 * 1024 * 1024;
const MAX_RELS_XML: usize = 4 * 1024 * 1024;
const MAX_OBJECTS_PER_SLIDE: usize = 2_000;
const MAX_GROUP_DEPTH: usize = 32;
const MAX_TEXT_CHARS: usize = 200_000;
const MAX_IMAGES_PER_SLIDE: usize = 50;
const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 50_000_000;
const MAX_XML_NODES: usize = 400_000;
const MAX_XML_DEPTH: usize = 256;

/// `&entity;`（quick-xml 0.42 的 `Event::GeneralRef`）解析成字符串。
fn general_ref(r: quick_xml::events::BytesRef<'_>) -> String {
    let name = r.into_inner();
    let raw = format!("&{};", name.as_ref());
    quick_xml::escape::unescape(&raw)
        .map(|c| c.into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 老式 .ppt（PowerPoint 97-2003）
// ---------------------------------------------------------------------------

/// 老式 .ppt：从 OLE 的 "PowerPoint Document" 流里递归扫描
/// TextCharsAtom(0x0FA0) / TextBytesAtom(0x0FA8)，取出文本；
/// 按段落组成一页，复用 pptx 的幻灯片视图（没有形状/版式）。
pub fn parse_ppt(path: &str) -> Result<Deck, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > 128 * 1024 * 1024 {
        return Err("ppt 超过 128 MiB 上限".into());
    }
    let mut comp = cfb::CompoundFile::open(file).map_err(|e| format!("ppt 打开失败: {e}"))?;
    let mut stream = comp
        .open_stream("PowerPoint Document")
        .map_err(|e| format!("缺少 PowerPoint Document 流: {e}"))?;
    let mut data = Vec::new();
    stream
        .read_to_end(&mut data)
        .map_err(|e| format!("读取 ppt 流失败: {e}"))?;

    // 先按 SlideListWithText 分组（每张幻灯片一组文本）；老文件没有该结构时
    // 退回整篇扫描（原来的一页展示）。
    let mut groups: Vec<Vec<String>> = Vec::new();
    collect_slide_groups(&data, &mut groups);
    if groups.is_empty() {
        let mut raw: Vec<String> = Vec::new();
        walk_ppt_records(&data, &mut raw);
        groups.push(raw);
    }

    let mut deck = Deck {
        width_pt: 720.0,
        height_pt: 540.0,
        ..Deck::default()
    };
    let mut plain = String::new();
    for (i, group) in groups.into_iter().enumerate() {
        let mut paragraphs: Vec<String> = Vec::new();
        for p in group {
            for line in p.split(['\r', '\u{0b}']) {
                let t = line.trim();
                if !t.is_empty() {
                    paragraphs.push(t.to_string());
                }
            }
        }
        if paragraphs.is_empty() {
            continue;
        }
        let mut slide = Slide {
            number: i + 1,
            paragraphs: Vec::new(),
            ..Slide::default()
        };
        for p in paragraphs {
            deck.para_starts.push(plain.len());
            deck.para_slide.push(deck.slides.len());
            plain.push_str(&p);
            plain.push('\n');
            slide.paragraphs.push(p);
        }
        deck.slides.push(slide);
    }
    if deck.slides.is_empty() {
        return Err("ppt 没有可显示的文本".into());
    }
    // 编号按实际有文本的页重排
    for (i, s) in deck.slides.iter_mut().enumerate() {
        s.number = i + 1;
    }
    deck.total_slides = deck.slides.len();
    deck.plain = plain;
    Ok(deck)
}

/// 从 `PowerPoint Document` 流里按 `SlideListWithText` 分组提取文本。
fn collect_slide_groups(data: &[u8], out: &mut Vec<Vec<String>>) {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let ver_inst = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let rtype = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
        let len = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        pos += 8;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        if ver_inst & 0x000F == 0x000F {
            if rtype == 0x0FF0 {
                // SlideListWithText：SlidePersistAtom 开始一组，文本原子跟随。
                let mut cur: Vec<String> = Vec::new();
                let mut p2 = 0usize;
                while p2 + 8 <= payload.len() {
                    let rt = u16::from_le_bytes([payload[p2 + 2], payload[p2 + 3]]);
                    let l = u32::from_le_bytes([
                        payload[p2 + 4],
                        payload[p2 + 5],
                        payload[p2 + 6],
                        payload[p2 + 7],
                    ]) as usize;
                    p2 += 8;
                    if p2 + l > payload.len() {
                        break;
                    }
                    let body = &payload[p2..p2 + l];
                    match rt {
                        0x03F3 => {
                            // SlidePersistAtom：上一组结束
                            if !cur.is_empty() {
                                out.push(std::mem::take(&mut cur));
                            }
                        }
                        0x0FA0 => cur.push(decode_utf16(body)),
                        0x0FA8 => cur.push(decode_ansi(body)),
                        _ => {}
                    }
                    p2 += l;
                }
                if !cur.is_empty() {
                    out.push(cur);
                }
            } else {
                collect_slide_groups(payload, out);
            }
        }
        pos += len;
    }
}

fn walk_ppt_records(data: &[u8], out: &mut Vec<String>) {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let ver_inst = u16::from_le_bytes([data[pos], data[pos + 1]]);
        let rtype = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
        let len = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        pos += 8;
        if pos + len > data.len() {
            break;
        }
        let payload = &data[pos..pos + len];
        if ver_inst & 0x000F == 0x000F {
            walk_ppt_records(payload, out);
        } else if rtype == 0x0FA0 {
            out.push(decode_utf16(payload));
        } else if rtype == 0x0FA8 {
            out.push(decode_ansi(payload));
        }
        pos += len;
    }
}

fn decode_utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_ansi(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GBK.decode(bytes).0.into_owned(),
    }
}

// ---------------------------------------------------------------------------
// pptx 入口
// ---------------------------------------------------------------------------

/// 快速预览默认解析的幻灯片页数：先把前几页画出来，剩余页由后台补全。
pub const FAST_PREVIEW_SLIDES: usize = 3;

/// 解析 pptx。失败返回 Err（调用方降级文字摘录）。
pub fn parse(path: &str) -> Result<Deck, String> {
    parse_with_limit(path, None)
}

/// 解析 pptx 的前 `max_slides` 页（大文件首屏秒开）。结果 `Deck::truncated` 为 true 时，
/// 调用方应排队后台 `parse` 补全完整版；`Deck::total_slides` 始终是整份演示文稿页数。
pub fn parse_fast(path: &str, max_slides: usize) -> Result<Deck, String> {
    parse_with_limit(path, Some(max_slides.max(1)))
}

fn parse_with_limit(path: &str, max_slides: Option<usize>) -> Result<Deck, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > 64 * 1024 * 1024 {
        return Err("pptx 超过 64 MiB 上限".into());
    }
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("pptx 打开失败: {e}"))?;

    let mut deck = Deck::default();
    let (w, h) = presentation_size(&mut zip);
    deck.width_pt = w;
    deck.height_pt = h;

    let names = slide_order(&mut zip);
    if names.is_empty() {
        return Err("pptx 没有幻灯片".into());
    }
    deck.total_slides = names.len();
    let parse_count = max_slides.map_or(names.len(), |m| m.min(names.len()));
    let truncated = parse_count < names.len();
    deck.truncated = truncated;

    let mut cache = PkgCache::default();
    let mut plain = String::new();

    for (i, name) in names.iter().take(parse_count).enumerate() {
        let Some(xml) = read_xml(&mut zip, name, MAX_PART_XML) else {
            continue;
        };
        let rels = load_rels(&mut zip, name);
        let layout_path = rels
            .values()
            .find(|r| r.ty.ends_with("/slideLayout"))
            .map(|r| r.target.clone());
        let layout_data = layout_path.and_then(|p| load_layout(&mut zip, &p, &mut cache));

        let mut slide = Slide {
            number: i + 1,
            ..Slide::default()
        };

        let paragraph_texts: Vec<String> = if let Some(layout) = &layout_data {
            let theme = layout.theme.clone();
            let mut background = layout.background;
            let mut objects = Vec::new();
            if let Some(root) = parse_xml_dom(&xml) {
                if let Some(c_sld) = root.find("cSld") {
                    if let Some(bg) = parse_bg(c_sld, &theme) {
                        background = bg;
                    }
                    if let Some(tree) = c_sld.child("spTree") {
                        let mut budget = Budget::default();
                        objects = parse_slide_sp_tree(
                            tree,
                            &theme,
                            &layout.phs,
                            &rels,
                            &mut zip,
                            &mut budget,
                        );
                    }
                }
            }
            slide.layout = Some(SlideLayout {
                background,
                objects: layout.objects.clone(),
            });
            slide.objects = objects;
            // 对象层没抽到文本时回退到原始 XML 段落扫描（兼容异常结构/半截 XML）。
            let object_text = collect_slide_paragraphs(&slide.objects);
            if object_text.is_empty() {
                parse_slide_paragraphs(&xml)
            } else {
                object_text
            }
        } else {
            // 版式缺失/解析失败：保持旧的纯文本行为。
            parse_slide_paragraphs(&xml)
        };

        // 备注文本（rel 指向 notesSlide）。备注页本身稍后仍作为尾部页保留。
        if let Some(npath) = rels
            .values()
            .find(|r| r.ty.ends_with("/notesSlide"))
            .map(|r| r.target.clone())
        {
            if let Some(nxml) = read_xml(&mut zip, &npath, MAX_PART_XML) {
                slide.notes = parse_notes_paragraphs(&nxml).join("\n");
            }
        }

        for t in paragraph_texts {
            if t.trim().is_empty() {
                continue;
            }
            deck.para_starts.push(plain.len());
            deck.para_slide.push(deck.slides.len());
            plain.push_str(&t);
            plain.push('\n');
            slide.paragraphs.push(t);
        }
        // 图文页：有版式对象就保留，即使没有文本。
        if slide.paragraphs.is_empty() && slide.objects.is_empty() {
            continue;
        }
        deck.slides.push(slide);
    }
    if deck.slides.is_empty() {
        return Err("pptx 没有可显示的文本".into());
    }

    // 备注页（notesSlide）：索引侧已收，预览也作为「备注」块显示。
    // 快速首屏只取前几页时不扫描全部备注页，已解析页的 `slide.notes` 会直接挂在卡片下方。
    if !truncated {
        let mut notes: Vec<String> = zip
            .file_names()
            .filter_map(|n| n.ok())
            .filter(|n| {
                n.starts_with("ppt/notesSlides/notesSlide")
                    && n.ends_with(".xml")
                    && !n.contains("/_rels/")
            })
            .map(|s| s.into_owned())
            .collect();
        notes.sort_by_key(|s| {
            s.trim_start_matches("ppt/notesSlides/notesSlide")
                .trim_end_matches(".xml")
                .parse::<u32>()
                .unwrap_or(0)
        });
        for name in notes {
            let num = name
                .trim_start_matches("ppt/notesSlides/notesSlide")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .unwrap_or(0);
            let Some(xml) = read_xml(&mut zip, &name, MAX_PART_XML) else {
                continue;
            };
            let paragraphs = parse_notes_paragraphs(&xml);
            let mut slide = Slide {
                number: 0,
                notes_of: Some(num),
                ..Slide::default()
            };
            for t in paragraphs {
                if t.trim().is_empty() {
                    continue;
                }
                deck.para_starts.push(plain.len());
                deck.para_slide.push(deck.slides.len());
                plain.push_str(&t);
                plain.push('\n');
                slide.paragraphs.push(t);
            }
            if !slide.paragraphs.is_empty() {
                deck.slides.push(slide);
            }
        }
    }

    deck.total_slides = deck
        .total_slides
        .max(deck.slides.iter().filter(|s| s.notes_of.is_none()).count());
    deck.plain = plain;
    Ok(deck)
}

/// 从 slide XML 提取段落文本（`<a:p>` 内所有 `<a:t>` 拼接）。
fn parse_slide_paragraphs(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut depth_p = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                if name == "p" {
                    in_p = true;
                    depth_p += 1;
                    cur.clear();
                } else if name == "t" && in_p {
                    in_t = true;
                }
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                match local.as_ref() {
                    "p" => {
                        depth_p = depth_p.saturating_sub(1);
                        if depth_p == 0 {
                            in_p = false;
                            let t = cur.trim().to_string();
                            if !t.is_empty() {
                                out.push(t);
                            }
                            cur.clear();
                        }
                    }
                    "t" => in_t = false,
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if in_t {
                    let raw = t.into_inner();
                    if let Ok(s) = quick_xml::escape::unescape(raw.as_ref()) {
                        cur.push_str(&s);
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_t {
                    cur.push_str(&general_ref(r));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// 从 notesSlide XML 提取备注正文段落。
///
/// 跳过页眉/日期/页脚/页码/幻灯片缩略图等占位符（`p:ph type="hdr|dt|ftr|sldNum|sldImg"`），
/// 避免把「1.7.2013」「‹#›」这类模板字段混进备注和预览。
fn parse_notes_paragraphs(xml: &str) -> Vec<String> {
    let Some(root) = parse_xml_dom(xml) else {
        return parse_slide_paragraphs(xml);
    };
    fn has_meta_placeholder(n: &Node) -> bool {
        if n.name == "ph" {
            matches!(
                n.attr("type").unwrap_or(""),
                "hdr" | "dt" | "ftr" | "sldNum" | "sldImg"
            )
        } else {
            n.children.iter().any(has_meta_placeholder)
        }
    }
    fn collect_text(n: &Node, out: &mut String) {
        for c in &n.children {
            if c.name == "t" {
                out.push_str(&c.text);
            }
            collect_text(c, out);
        }
    }
    fn visit(n: &Node, out: &mut Vec<String>, skip: bool) {
        for c in &n.children {
            if c.name == "sp" {
                let skip_sp = skip || has_meta_placeholder(c);
                visit(c, out, skip_sp);
            } else if c.name == "p" {
                if !skip {
                    let mut s = String::new();
                    collect_text(c, &mut s);
                    let t = s.trim();
                    if !t.is_empty() {
                        out.push(t.to_string());
                    }
                }
            } else {
                visit(c, out, skip);
            }
        }
    }
    let mut out = Vec::new();
    visit(&root, &mut out, false);
    out
}

// ---------------------------------------------------------------------------
// 轻量 DOM（local-name + 属性，无命名空间前缀）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    /// 先按完整名（含前缀）匹配，再按 local-name 匹配。
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .or_else(|| {
                self.attrs
                    .iter()
                    .find(|(k, _)| k.rsplit(':').next() == Some(name))
            })
            .map(|(_, v)| v.as_str())
    }

    /// 仅匹配带命名空间前缀的属性（如 `r:id` / `r:embed`），避免与同名
    /// 无前缀属性（`p:sldId@id`）混淆。
    fn attr_prefixed(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.contains(':') && k.rsplit(':').next() == Some(local))
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    fn find(&self, name: &str) -> Option<&Node> {
        if self.name == name {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(name))
    }
}

fn node_from_start(e: &BytesStart<'_>) -> Node {
    let name = e.local_name().as_ref().to_string();
    let mut attrs = Vec::new();
    for a in e.attributes().flatten() {
        if attrs.len() >= 64 {
            break;
        }
        let key = a.key.as_ref().to_string();
        let val = match a.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            Ok(v) => v.into_owned(),
            Err(_) => a.value.to_string(),
        };
        let val: String = val.chars().take(4096).collect();
        attrs.push((key, val));
    }
    Node {
        name,
        attrs,
        children: Vec::new(),
        text: String::new(),
    }
}

fn attach_node(stack: &mut Vec<Node>, root: &mut Option<Node>, n: Node) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(n),
        None => {
            if root.is_none() {
                *root = Some(n);
            }
        }
    }
}

/// 宽松解析：畸形 XML 不 panic，返回已构建的根（可能为 None）。
fn parse_xml_dom(xml: &str) -> Option<Node> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut nodes = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if stack.len() >= MAX_XML_DEPTH {
                    break;
                }
                nodes += 1;
                if nodes > MAX_XML_NODES {
                    break;
                }
                stack.push(node_from_start(&e));
            }
            Ok(Event::Empty(e)) => {
                nodes += 1;
                if nodes > MAX_XML_NODES {
                    break;
                }
                let n = node_from_start(&e);
                attach_node(&mut stack, &mut root, n);
            }
            Ok(Event::End(_)) => {
                if let Some(n) = stack.pop() {
                    attach_node(&mut stack, &mut root, n);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(top) = stack.last_mut() {
                    let raw = t.into_inner();
                    match quick_xml::escape::unescape(raw.as_ref()) {
                        Ok(s) => top.text.push_str(&s),
                        Err(_) => top.text.push_str(raw.as_ref()),
                    }
                }
            }
            Ok(Event::CData(c)) => {
                if let Some(top) = stack.last_mut() {
                    let raw = c.into_inner();
                    top.text.push_str(raw.as_ref());
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&general_ref(r));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    root
}

fn node_text(n: &Node) -> String {
    let mut out = String::new();
    collect_node_text(n, &mut out);
    out
}

fn collect_node_text(n: &Node, out: &mut String) {
    out.push_str(&n.text);
    for c in &n.children {
        collect_node_text(c, out);
    }
}

// ---------------------------------------------------------------------------
// zip 包 / rels
// ---------------------------------------------------------------------------

fn read_part(zip: &mut zip::ZipArchive<File>, name: &str, cap: usize) -> Option<Vec<u8>> {
    let f = zip.by_name(name).ok()?;
    if f.size() > cap as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity(f.size().min(cap as u64) as usize);
    f.take(cap as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_xml(zip: &mut zip::ZipArchive<File>, name: &str, cap: usize) -> Option<String> {
    read_part(zip, name, cap).map(|b| String::from_utf8_lossy(&b).into_owned())
}

#[derive(Debug, Clone)]
struct Rel {
    ty: String,
    target: String,
}

fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn part_dir(part: &str) -> &str {
    part.rfind('/').map(|i| &part[..i]).unwrap_or("")
}

fn normalize_zip_path(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(hex) = s.get(i + 1..i + 3) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_target(part: &str, target: &str) -> String {
    let target = percent_decode(target.trim());
    if target.starts_with('/') {
        return normalize_zip_path(target.trim_start_matches('/'));
    }
    let base = part_dir(part);
    if base.is_empty() {
        normalize_zip_path(&target)
    } else {
        normalize_zip_path(&format!("{base}/{target}"))
    }
}

fn load_rels(zip: &mut zip::ZipArchive<File>, part: &str) -> HashMap<String, Rel> {
    let mut map = HashMap::new();
    let rp = rels_path(part);
    let Some(xml) = read_xml(zip, &rp, MAX_RELS_XML) else {
        return map;
    };
    let Some(root) = parse_xml_dom(&xml) else {
        return map;
    };
    for rel in root.children_named("Relationship") {
        let Some(id) = rel.attr("Id") else { continue };
        if rel.attr("TargetMode") == Some("External") {
            continue;
        }
        let Some(target) = rel.attr("Target") else {
            continue;
        };
        if target.trim().is_empty() {
            continue;
        }
        map.insert(
            id.to_string(),
            Rel {
                ty: rel.attr("Type").unwrap_or("").to_string(),
                target: resolve_target(part, target),
            },
        );
    }
    map
}

// ---------------------------------------------------------------------------
// presentation：尺寸 / 真实顺序
// ---------------------------------------------------------------------------

fn clamp_size(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(72.0, 4000.0)
    } else {
        default
    }
}

fn presentation_size(zip: &mut zip::ZipArchive<File>) -> (f32, f32) {
    let mut w = 960.0;
    let mut h = 540.0;
    let Some(xml) = read_xml(zip, "ppt/presentation.xml", MAX_PRES_XML) else {
        return (w, h);
    };
    let Some(root) = parse_xml_dom(&xml) else {
        return (w, h);
    };
    if let Some(sz) = root.find("sldSz") {
        if let Some(cx) = attr_f32(sz, "cx") {
            w = clamp_size(cx / 12700.0, 960.0);
        }
        if let Some(cy) = attr_f32(sz, "cy") {
            h = clamp_size(cy / 12700.0, 540.0);
        }
    }
    (w, h)
}

fn all_slide_names(zip: &mut zip::ZipArchive<File>) -> Vec<String> {
    let mut names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok())
        .filter(|n| {
            n.starts_with("ppt/slides/slide") && n.ends_with(".xml") && !n.contains("/_rels/")
        })
        .map(|s| s.into_owned())
        .collect();
    names.sort_by_key(|s| slide_num(s));
    names
}

fn slide_num(name: &str) -> u32 {
    name.trim_start_matches("ppt/slides/slide")
        .trim_end_matches(".xml")
        .parse::<u32>()
        .unwrap_or(0)
}

/// `p:sldIdLst` + `presentation.xml.rels` 得真实顺序；缺失时按文件名数字排序。
fn slide_order(zip: &mut zip::ZipArchive<File>) -> Vec<String> {
    let all = all_slide_names(zip);
    let Some(xml) = read_xml(zip, "ppt/presentation.xml", MAX_PRES_XML) else {
        return all;
    };
    let Some(root) = parse_xml_dom(&xml) else {
        return all;
    };
    let rels = load_rels(zip, "ppt/presentation.xml");
    let mut ordered: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(list) = root.find("sldIdLst") {
        for id in list.children_named("sldId") {
            let Some(rid) = id.attr_prefixed("id") else {
                continue;
            };
            let Some(rel) = rels.get(rid) else { continue };
            if seen.insert(rel.target.clone()) {
                ordered.push(rel.target.clone());
            }
        }
    }
    for n in all {
        if seen.insert(n.clone()) {
            ordered.push(n);
        }
    }
    ordered
}

// ---------------------------------------------------------------------------
// theme / 颜色
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct Theme {
    dk1: u32,
    lt1: u32,
    dk2: u32,
    lt2: u32,
    accent: [u32; 6],
    hlink: u32,
    fol_hlink: u32,
    major_font: String,
    minor_font: String,
    major_ea: String,
    minor_ea: String,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            dk1: 0x000000,
            lt1: 0xFFFFFF,
            dk2: 0x44546A,
            lt2: 0xE7E6E6,
            accent: [0x4472C4, 0xED7D31, 0xA5A5A5, 0xFFC000, 0x5B9BD5, 0x70AD47],
            hlink: 0x0563C1,
            fol_hlink: 0x954F72,
            major_font: "Calibri Light".to_string(),
            minor_font: "Calibri".to_string(),
            major_ea: String::new(),
            minor_ea: String::new(),
        }
    }
}

fn parse_theme(xml: &str) -> Theme {
    let mut theme = Theme::default();
    let Some(root) = parse_xml_dom(xml) else {
        return theme;
    };
    let Some(elements) = root.find("themeElements") else {
        return theme;
    };
    if let Some(cs) = elements.child("clrScheme") {
        if let Some(c) = scheme_child(cs, "dk1") {
            theme.dk1 = c;
        }
        if let Some(c) = scheme_child(cs, "lt1") {
            theme.lt1 = c;
        }
        if let Some(c) = scheme_child(cs, "dk2") {
            theme.dk2 = c;
        }
        if let Some(c) = scheme_child(cs, "lt2") {
            theme.lt2 = c;
        }
        for (i, key) in [
            "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
        ]
        .iter()
        .enumerate()
        {
            if let Some(c) = scheme_child(cs, key) {
                theme.accent[i] = c;
            }
        }
        if let Some(c) = scheme_child(cs, "hlink") {
            theme.hlink = c;
        }
        if let Some(c) = scheme_child(cs, "folHlink") {
            theme.fol_hlink = c;
        }
    }
    if let Some(fs) = elements.child("fontScheme") {
        if let Some(major) = fs.child("majorFont") {
            if let Some(v) = major.child("latin").and_then(|n| n.attr("typeface")) {
                theme.major_font = v.to_string();
            }
            if let Some(v) = major.child("ea").and_then(|n| n.attr("typeface")) {
                theme.major_ea = v.to_string();
            }
        }
        if let Some(minor) = fs.child("minorFont") {
            if let Some(v) = minor.child("latin").and_then(|n| n.attr("typeface")) {
                theme.minor_font = v.to_string();
            }
            if let Some(v) = minor.child("ea").and_then(|n| n.attr("typeface")) {
                theme.minor_ea = v.to_string();
            }
        }
    }
    theme
}

fn scheme_child(cs: &Node, name: &str) -> Option<u32> {
    let n = cs.child(name)?;
    n.children.iter().find_map(raw_hex_color)
}

fn raw_hex_color(n: &Node) -> Option<u32> {
    match n.name.as_str() {
        "srgbClr" => n.attr("val").and_then(hex_rgb),
        "sysClr" => n.attr("lastClr").and_then(hex_rgb),
        _ => None,
    }
}

fn hex_rgb(s: &str) -> Option<u32> {
    let s = s.trim();
    if !s.is_ascii() || (s.len() != 6 && s.len() != 8) {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(|v| v & 0xFFFFFF)
}

fn sys_color(val: &str) -> Option<u32> {
    match val {
        "windowText" | "windowFrame" | "black" => Some(0x000000),
        "window" | "white" => Some(0xFFFFFF),
        _ => None,
    }
}

fn scheme_color(val: &str, theme: &Theme) -> Option<u32> {
    Some(match val {
        "bg1" | "lt1" => theme.lt1,
        "tx1" | "dk1" => theme.dk1,
        "bg2" | "lt2" => theme.lt2,
        "tx2" | "dk2" => theme.dk2,
        "accent1" => theme.accent[0],
        "accent2" => theme.accent[1],
        "accent3" => theme.accent[2],
        "accent4" => theme.accent[3],
        "accent5" => theme.accent[4],
        "accent6" => theme.accent[5],
        "hlink" => theme.hlink,
        "folHlink" => theme.fol_hlink,
        _ => return None,
    })
}

fn preset_color(val: &str) -> Option<u32> {
    Some(match val.to_ascii_lowercase().as_str() {
        "black" => 0x000000,
        "white" => 0xFFFFFF,
        "red" => 0xFF0000,
        "green" => 0x00FF00,
        "blue" => 0x0000FF,
        "yellow" => 0xFFFF00,
        "cyan" => 0x00FFFF,
        "magenta" | "fuchsia" => 0xFF00FF,
        "gray" | "grey" => 0x808080,
        "darkgray" | "darkgrey" => 0xA9A9A9,
        "lightgray" | "lightgrey" => 0xD3D3D3,
        "orange" => 0xFFA500,
        "purple" => 0x800080,
        "brown" => 0xA52A2A,
        "pink" => 0xFFC0CB,
        "silver" => 0xC0C0C0,
        _ => return None,
    })
}

fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mix = |shift: u32| {
        let ca = ((a >> shift) & 0xFF) as f32;
        let cb = ((b >> shift) & 0xFF) as f32;
        ((ca + (cb - ca) * t).round() as u32).min(255) << shift
    };
    (mix(16) | mix(8) | mix(0)) & 0xFFFFFF
}

fn apply_mods(node: &Node, base: u32) -> u32 {
    let mut rgb = base;
    for m in &node.children {
        let Some(v) = m.attr("val").and_then(|s| s.trim().parse::<f32>().ok()) else {
            continue;
        };
        if !v.is_finite() {
            continue;
        }
        let v = v / 100000.0;
        match m.name.as_str() {
            "tint" => rgb = lerp_rgb(rgb, 0xFFFFFF, 1.0 - v),
            "shade" => rgb = lerp_rgb(rgb, 0x000000, v),
            "lumMod" => rgb = lerp_rgb(rgb, 0x000000, 1.0 - v),
            "lumOff" => {
                let d = (v * 255.0).round() as i32;
                let ch = |shift: u32| {
                    ((((rgb >> shift) & 0xFF) as i32 + d).clamp(0, 255) as u32) << shift
                };
                rgb = (ch(16) | ch(8) | ch(0)) & 0xFFFFFF;
            }
            _ => {}
        }
    }
    rgb & 0xFFFFFF
}

fn color_of(node: &Node, theme: &Theme) -> Option<u32> {
    let base = match node.name.as_str() {
        "srgbClr" => node.attr("val").and_then(hex_rgb)?,
        "sysClr" => node
            .attr("lastClr")
            .and_then(hex_rgb)
            .or_else(|| node.attr("val").and_then(sys_color))?,
        "schemeClr" => scheme_color(node.attr("val")?, theme)?,
        "prstClr" => preset_color(node.attr("val")?)?,
        _ => return None,
    };
    Some(apply_mods(node, base))
}

fn parse_fill(container: &Node, theme: &Theme) -> Option<Fill> {
    for c in &container.children {
        match c.name.as_str() {
            "noFill" => return Some(Fill::None),
            "solidFill" => {
                let rgb = c
                    .children
                    .iter()
                    .find_map(|n| color_of(n, theme))
                    .unwrap_or(0x000000);
                return Some(Fill::Solid(rgb));
            }
            "gradFill" => {
                let colors: Vec<u32> = c
                    .child("gsLst")
                    .map(|gs| {
                        gs.children_named("gs")
                            .filter_map(|s| s.children.iter().find_map(|n| color_of(n, theme)))
                            .collect()
                    })
                    .unwrap_or_default();
                if colors.len() >= 2 {
                    let angle = c
                        .child("lin")
                        .and_then(|l| attr_f32(l, "ang"))
                        .map(|a| normalize_rot(a / 60000.0))
                        .unwrap_or(0.0);
                    return Some(Fill::Gradient {
                        from: colors[0],
                        to: *colors.last().unwrap_or(&colors[0]),
                        angle,
                    });
                }
                if let Some(c0) = colors.first() {
                    return Some(Fill::Solid(*c0));
                }
                return Some(Fill::None);
            }
            "blipFill" | "pattFill" | "grpFill" => return Some(Fill::None),
            _ => {}
        }
    }
    None
}

fn parse_line(sp_pr: &Node, theme: &Theme) -> Option<Line> {
    let ln = sp_pr.child("ln")?;
    if ln.child("noFill").is_some() {
        return None;
    }
    let color = ln
        .child("solidFill")
        .and_then(|f| f.children.iter().find_map(|n| color_of(n, theme)))
        .unwrap_or(0x000000);
    let width = attr_f32(ln, "w")
        .map(|v| v / 12700.0)
        .map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1000.0)
            } else {
                0.75
            }
        })
        .unwrap_or(0.75);
    let dash = ln
        .child("prstDash")
        .map(|d| d.attr("val").unwrap_or("solid") != "solid")
        .unwrap_or(false);
    Some(Line { color, width, dash })
}

fn parse_geom(sp_pr: &Node) -> Option<Geometry> {
    if let Some(p) = sp_pr.child("prstGeom") {
        let val = p.attr("prst").unwrap_or("rect");
        return Some(match val {
            "rect" => Geometry::Rect,
            "roundRect" => Geometry::RoundRect,
            "ellipse" => Geometry::Ellipse,
            "line" | "straightConnector1" => Geometry::Line,
            other => Geometry::Other(other.to_string()),
        });
    }
    if sp_pr.child("custGeom").is_some() {
        return Some(Geometry::Other("custom".to_string()));
    }
    None
}

// ---------------------------------------------------------------------------
// 属性 / 坐标工具
// ---------------------------------------------------------------------------

fn attr_f32(n: &Node, name: &str) -> Option<f32> {
    n.attr(name)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

fn attr_u32(n: &Node, name: &str) -> Option<u32> {
    n.attr(name).and_then(|s| s.trim().parse::<u32>().ok())
}

fn attr_bool(n: &Node, name: &str) -> bool {
    n.attr(name)
        .map(|v| matches!(v.trim(), "1" | "true" | "on"))
        .unwrap_or(false)
}

fn emu_to_pt(v: f32) -> f32 {
    v / 12700.0
}

fn finite_nonneg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn frame_from_xfrm(x: &Node) -> Option<Frame> {
    let off = x.child("off");
    let ext = x.child("ext");
    if off.is_none() && ext.is_none() {
        return None;
    }
    Some(
        Frame {
            x: emu_to_pt(off.and_then(|o| attr_f32(o, "x")).unwrap_or(0.0)),
            y: emu_to_pt(off.and_then(|o| attr_f32(o, "y")).unwrap_or(0.0)),
            w: emu_to_pt(ext.and_then(|e| attr_f32(e, "cx")).unwrap_or(0.0)),
            h: emu_to_pt(ext.and_then(|e| attr_f32(e, "cy")).unwrap_or(0.0)),
            rot: attr_f32(x, "rot").map(|r| r / 60000.0).unwrap_or(0.0),
            flip_h: attr_bool(x, "flipH"),
            flip_v: attr_bool(x, "flipV"),
        }
        .sanitize(),
    )
}

fn child_frame_from_xfrm(x: &Node) -> Option<Frame> {
    let off = x.child("chOff");
    let ext = x.child("chExt");
    if off.is_none() && ext.is_none() {
        return None;
    }
    Some(
        Frame {
            x: emu_to_pt(off.and_then(|o| attr_f32(o, "x")).unwrap_or(0.0)),
            y: emu_to_pt(off.and_then(|o| attr_f32(o, "y")).unwrap_or(0.0)),
            w: emu_to_pt(ext.and_then(|e| attr_f32(e, "cx")).unwrap_or(0.0)),
            h: emu_to_pt(ext.and_then(|e| attr_f32(e, "cy")).unwrap_or(0.0)),
            rot: 0.0,
            flip_h: false,
            flip_v: false,
        }
        .sanitize(),
    )
}

// ---------------------------------------------------------------------------
// 文本（复用 docx_blocks 的段落/run/表格模型）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct TextInfo {
    paragraphs: Vec<StyledParagraph>,
    anchor: Option<TextAnchor>,
    inset: Option<[f32; 4]>,
    autofit: Option<f32>,
}

fn normalize_ph_type(s: &str) -> String {
    match s {
        "ctrTitle" => "title".to_string(),
        "subTitle" => "subtitle".to_string(),
        "obj" => "body".to_string(),
        other => other.to_string(),
    }
}

fn auto_num_label(kind: &str, n: u32) -> String {
    let n = n.max(1);
    match kind {
        "arabicPlain" => n.to_string(),
        "arabicPeriod" => format!("{n}."),
        "arabicParenR" => format!("{n})"),
        "romanLcPeriod" => format!("{}.", roman(n).to_lowercase()),
        "romanUcPeriod" => format!("{}.", roman(n)),
        "alphaLcPeriod" => {
            let ch = (b'a' + ((n - 1) % 26) as u8) as char;
            format!("{ch}.")
        }
        "alphaUcPeriod" => {
            let ch = (b'A' + ((n - 1) % 26) as u8) as char;
            format!("{ch}.")
        }
        _ => format!("{n}."),
    }
}

fn roman(mut n: u32) -> String {
    const TABLE: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut s = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            s.push_str(sym);
            n -= v;
        }
    }
    if s.is_empty() { "I".to_string() } else { s }
}

fn parse_text_body(tx: &Node, theme: &Theme, budget: &mut Budget) -> TextInfo {
    let mut info = TextInfo::default();
    if let Some(bp) = tx.child("bodyPr") {
        info.anchor = match bp.attr("anchor") {
            Some("ctr") => Some(TextAnchor::Center),
            Some("b") => Some(TextAnchor::Bottom),
            Some("t") => Some(TextAnchor::Top),
            _ => None,
        };
        let get = |name: &str, default: f32| {
            attr_f32(bp, name)
                .map(emu_to_pt)
                .map(finite_nonneg)
                .unwrap_or(default)
        };
        let has_inset = ["lIns", "tIns", "rIns", "bIns"]
            .iter()
            .any(|n| bp.attr(n).is_some());
        if has_inset {
            info.inset = Some([
                get("lIns", 91440.0),
                get("tIns", 45720.0),
                get("rIns", 91440.0),
                get("bIns", 45720.0),
            ]);
        }
        if let Some(norm) = bp.child("normAutofit") {
            if let Some(scale) = attr_f32(norm, "fontScale") {
                let s = scale / 100000.0;
                if s.is_finite() {
                    info.autofit = Some(s.clamp(0.05, 1.0));
                }
            }
        }
    }
    info.paragraphs = parse_paragraphs(tx, theme, budget);
    info
}

fn parse_paragraphs(tx: &Node, theme: &Theme, budget: &mut Budget) -> Vec<StyledParagraph> {
    let mut out = Vec::new();
    for p in tx.children_named("p") {
        if budget.text == 0 {
            break;
        }
        let mut para = StyledParagraph::default();
        if let Some(ppr) = p.child("pPr") {
            para.align = match ppr.attr("algn") {
                Some("ctr") => Align::Center,
                Some("r") => Align::Right,
                Some("just") | Some("dist") => Align::Both,
                _ => Align::Left,
            };
            para.indent_left = attr_f32(ppr, "marL")
                .map(emu_to_pt)
                .map(finite_nonneg)
                .unwrap_or(0.0);
            para.indent_first = attr_f32(ppr, "indent").map(emu_to_pt).unwrap_or(0.0);
            para.list_level = attr_f32(ppr, "lvl").map(|v| v.clamp(0.0, 8.0) as u8);
            if let Some(bu) = ppr.child("buChar") {
                para.list_label = bu.attr("char").map(|s| s.to_string());
            } else if let Some(bu) = ppr.child("buAutoNum") {
                let n = para.list_level.unwrap_or(0) as u32 + 1;
                para.list_label =
                    Some(auto_num_label(bu.attr("type").unwrap_or("arabicPeriod"), n));
                para.list_ordered = true;
            }
            if ppr.child("buNone").is_some() {
                para.list_label = None;
                para.list_ordered = false;
            }
            if let Some(v) = ppr
                .child("spcBef")
                .and_then(|s| s.child("spcPts"))
                .and_then(|s| attr_f32(s, "val"))
            {
                para.space_before = v / 100.0;
            }
            if let Some(v) = ppr
                .child("spcAft")
                .and_then(|s| s.child("spcPts"))
                .and_then(|s| attr_f32(s, "val"))
            {
                para.space_after = v / 100.0;
            }
            if let Some(v) = ppr
                .child("lnSpc")
                .and_then(|l| l.child("spcPct"))
                .and_then(|l| attr_f32(l, "val"))
            {
                if v.is_finite() {
                    para.line_spacing = (v / 100000.0).clamp(0.0, 10.0);
                }
            }
        }
        for child in &p.children {
            let is_run = matches!(child.name.as_str(), "r" | "fld");
            if !is_run {
                continue;
            }
            let text = node_text(child);
            if text.is_empty() {
                continue;
            }
            let mut run = StyledRun::plain(text);
            if let Some(rp) = child.child("rPr") {
                run.size_pt = attr_f32(rp, "sz").map(|v| v / 100.0).unwrap_or(0.0);
                run.bold = attr_bool(rp, "b");
                run.italic = attr_bool(rp, "i");
                run.underline = rp.attr("u").is_some_and(|u| u != "none");
                run.strike =
                    attr_bool(rp, "strike") || rp.attr("strike").is_some_and(|s| s != "noStrike");
                run.color = rp
                    .child("solidFill")
                    .and_then(|f| f.children.iter().find_map(|n| color_of(n, theme)));
            }
            let n = run.text.chars().count();
            if n > budget.text {
                run.text = run.text.chars().take(budget.text).collect();
                budget.text = 0;
                if !run.text.is_empty() {
                    para.runs.push(run);
                }
                break;
            }
            budget.text -= n;
            para.runs.push(run);
        }
        out.push(para);
    }
    out
}

// ---------------------------------------------------------------------------
// 形状 / 占位符继承
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct SpRaw {
    has_ph: bool,
    ph_idx: Option<u32>,
    ph_kind: Option<String>,
    frame: Option<Frame>,
    geom: Option<Geometry>,
    fill: Option<Fill>,
    line: Option<Line>,
    own_fill: bool,
    own_line: bool,
    text: TextInfo,
}

#[derive(Debug, Clone, Default)]
struct PhDef {
    idx: Option<u32>,
    kind: Option<String>,
    frame: Option<Frame>,
    geom: Option<Geometry>,
    fill: Option<Fill>,
    line: Option<Line>,
    anchor: Option<TextAnchor>,
    inset: Option<[f32; 4]>,
    autofit: Option<f32>,
}

fn parse_sp_raw(node: &Node, theme: &Theme, budget: &mut Budget) -> SpRaw {
    let mut raw = SpRaw::default();
    let nv = node
        .child("nvSpPr")
        .or_else(|| node.child("nvCxnSpPr"))
        .or_else(|| node.child("nvPicPr"));
    if let Some(ph) = nv.and_then(|n| n.child("nvPr")).and_then(|n| n.child("ph")) {
        raw.has_ph = true;
        raw.ph_idx = attr_u32(ph, "idx");
        raw.ph_kind = ph.attr("type").map(normalize_ph_type);
    }
    if let Some(sp_pr) = node.child("spPr") {
        raw.frame = sp_pr.child("xfrm").and_then(frame_from_xfrm);
        raw.geom = parse_geom(sp_pr);
        raw.fill = parse_fill(sp_pr, theme);
        raw.own_fill = raw.fill.is_some();
        raw.line = parse_line(sp_pr, theme);
        raw.own_line = sp_pr.child("ln").is_some();
    }
    if let Some(tx) = node.child("txBody") {
        raw.text = parse_text_body(tx, theme, budget);
    }
    raw
}

fn ph_def_from_raw(raw: &SpRaw) -> PhDef {
    PhDef {
        idx: raw.ph_idx,
        kind: raw.ph_kind.clone(),
        frame: raw.frame,
        geom: raw.geom.clone(),
        fill: raw.fill,
        line: raw.line,
        anchor: raw.text.anchor,
        inset: raw.text.inset,
        autofit: raw.text.autofit,
    }
}

fn lookup_ph<'a>(defs: &'a [PhDef], idx: Option<u32>, kind: Option<&str>) -> Option<&'a PhDef> {
    if let Some(i) = idx {
        if let Some(k) = kind {
            if let Some(d) = defs
                .iter()
                .find(|d| d.idx == Some(i) && d.kind.as_deref() == Some(k))
            {
                return Some(d);
            }
        }
        if let Some(d) = defs.iter().find(|d| {
            d.idx == Some(i)
                && (kind.is_none()
                    || d.kind.is_none()
                    || d.kind.as_deref() == kind)
        }) {
            return Some(d);
        }
    }
    if let Some(k) = kind {
        if let Some(d) = defs.iter().find(|d| d.kind.as_deref() == Some(k)) {
            return Some(d);
        }
    }
    if kind.is_none() || matches!(kind, Some("title" | "ctrTitle")) {
        defs.iter()
            .find(|d| matches!(d.kind.as_deref(), Some("title")))
    } else {
        None
    }
}

fn merge_ph_def(def: &mut PhDef, src: &PhDef) {
    if def.frame.is_none() {
        def.frame = src.frame;
    }
    if def.geom.is_none() {
        def.geom = src.geom.clone();
    }
    if def.fill.is_none() {
        def.fill = src.fill;
    }
    if def.line.is_none() {
        def.line = src.line;
    }
    if def.anchor.is_none() {
        def.anchor = src.anchor;
    }
    if def.inset.is_none() {
        def.inset = src.inset;
    }
    if def.autofit.is_none() {
        def.autofit = src.autofit;
    }
}

fn inherit_ph(raw: &mut SpRaw, defs: &[PhDef]) {
    let Some(def) = lookup_ph(defs, raw.ph_idx, raw.ph_kind.as_deref()) else {
        return;
    };
    if raw.frame.is_none() {
        raw.frame = def.frame;
    }
    if raw.geom.is_none() {
        raw.geom = def.geom.clone();
    }
    if raw.fill.is_none() {
        raw.fill = def.fill;
    }
    if raw.line.is_none() {
        raw.line = def.line;
    }
    if raw.text.anchor.is_none() {
        raw.text.anchor = def.anchor;
    }
    if raw.text.inset.is_none() {
        raw.text.inset = def.inset;
    }
    if raw.text.autofit.is_none() {
        raw.text.autofit = def.autofit;
    }
}

fn fallback_text_frame(kind: Option<&str>) -> Frame {
    // A placeholder whose layout/master frame could not be resolved must not
    // collapse to (0, 0, 0, 0): every text box would then paint on top of the
    // title. Use a conservative 16:9 title/body box instead.
    let (x, y, w, h) = if matches!(kind, Some("title" | "ctrTitle")) {
        (48.0, 36.0, 864.0, 96.0)
    } else if matches!(kind, Some("body" | "obj" | "subTitle")) {
        (48.0, 150.0, 864.0, 320.0)
    } else {
        (48.0, 48.0, 480.0, 96.0)
    };
    Frame {
        x,
        y,
        w,
        h,
        ..Default::default()
    }
}

fn raw_to_object(raw: SpRaw) -> Option<SlideObject> {
    let mut frame = raw.frame.unwrap_or_default();
    let has_text = raw.text.paragraphs.iter().any(|p| !p.is_empty());
    if has_text && (frame.w <= 0.5 || frame.h <= 0.5) {
        frame = fallback_text_frame(raw.ph_kind.as_deref());
    }
    if has_text {
        let placeholder = if raw.has_ph {
            Some(raw.ph_kind.clone().unwrap_or_else(|| "body".to_string()))
        } else {
            None
        };
        return Some(SlideObject::Text {
            frame,
            paragraphs: raw.text.paragraphs,
            anchor: raw.text.anchor.unwrap_or_default(),
            inset: raw.text.inset.unwrap_or([7.2, 3.6, 7.2, 3.6]),
            autofit: raw.text.autofit,
            placeholder,
        });
    }
    if raw.has_ph {
        // 空占位符默认不画；只有幻灯片显式给了填充/描边才保留形状。
        if raw.own_fill || raw.own_line {
            return Some(SlideObject::Shape {
                frame,
                geom: raw.geom.unwrap_or(Geometry::Rect),
                fill: raw.fill.unwrap_or(Fill::None),
                line: raw.line,
            });
        }
        return None;
    }
    if raw.geom.is_some() || raw.fill.is_some() || raw.line.is_some() {
        return Some(SlideObject::Shape {
            frame,
            geom: raw.geom.unwrap_or(Geometry::Rect),
            fill: raw.fill.unwrap_or(Fill::None),
            line: raw.line,
        });
    }
    None
}

// ---------------------------------------------------------------------------
// 对象解析（图片/表格/组合/图表占位）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Budget {
    objects: usize,
    images: usize,
    text: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            objects: 0,
            images: 0,
            text: MAX_TEXT_CHARS,
        }
    }
}

impl Budget {
    fn take_image(&mut self) -> bool {
        if self.images >= MAX_IMAGES_PER_SLIDE {
            false
        } else {
            self.images += 1;
            true
        }
    }
}

fn read_picture(zip: &mut zip::ZipArchive<File>, path: &str) -> Option<Arc<[u8]>> {
    let bytes = read_part(zip, path, MAX_IMAGE_BYTES)?;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .ok();
    if let Some(reader) = reader {
        if let Ok((w, h)) = reader.into_dimensions() {
            if (w as u64).saturating_mul(h as u64) > MAX_IMAGE_PIXELS {
                return None;
            }
        }
    }
    Some(Arc::from(bytes))
}

fn parse_crop(node: &Node) -> [f32; 4] {
    let get = |name: &str| {
        attr_f32(node, name)
            .map(|v| (v / 100000.0).clamp(0.0, 1.0))
            .unwrap_or(0.0)
    };
    [get("l"), get("t"), get("r"), get("b")]
}

fn parse_pic(
    node: &Node,
    rels: &HashMap<String, Rel>,
    zip: &mut zip::ZipArchive<File>,
    budget: &mut Budget,
) -> Option<SlideObject> {
    let sp_pr = node.child("spPr");
    let frame = sp_pr
        .and_then(|p| p.child("xfrm"))
        .and_then(frame_from_xfrm)
        .unwrap_or_default();
    let blip_fill = node.child("blipFill");
    let embed = blip_fill
        .and_then(|b| b.child("blip"))
        .and_then(|b| b.attr_prefixed("embed"));
    let crop = blip_fill
        .and_then(|b| b.child("srcRect"))
        .map(parse_crop)
        .unwrap_or([0.0; 4]);
    let data = embed.and_then(|id| rels.get(id)).and_then(|rel| {
        if !budget.take_image() {
            return None;
        }
        read_picture(zip, &rel.target)
    });
    match data {
        Some(data) => Some(SlideObject::Picture {
            frame,
            key: crate::image::image_key(&data),
            data,
            crop,
            rot: frame.rot,
            flip_h: frame.flip_h,
            flip_v: frame.flip_v,
        }),
        None => Some(SlideObject::Placeholder {
            frame,
            label: "picture".to_string(),
        }),
    }
}

fn parse_table(tbl: &Node, theme: &Theme, budget: &mut Budget) -> TableBlock {
    let mut block = TableBlock::default();
    if let Some(grid) = tbl.child("tblGrid") {
        let widths: Vec<f32> = grid
            .children_named("gridCol")
            .filter_map(|c| attr_f32(c, "w").map(emu_to_pt).map(finite_nonneg))
            .collect();
        let total: f32 = widths.iter().sum();
        if total > 0.0 {
            block.col_weights = widths.iter().map(|w| w / total).collect();
        }
    }
    for tr in tbl.children_named("tr") {
        let mut row: Vec<TableCell> = Vec::new();
        for tc in tr.children_named("tc") {
            let mut cell = TableCell::default();
            cell.colspan = attr_u32(tc, "gridSpan").unwrap_or(1).clamp(1, 100) as usize;
            if let Some(tx) = tc.child("txBody") {
                cell.paragraphs = parse_paragraphs(tx, theme, budget);
            }
            cell.shading = tc.child("tcPr").and_then(|pr| match parse_fill(pr, theme) {
                Some(Fill::Solid(c)) => Some(c),
                _ => None,
            });
            row.push(cell);
        }
        if !row.is_empty() {
            block.rows.push(row);
        }
    }
    block
}

fn parse_graphic_frame(node: &Node, theme: &Theme, budget: &mut Budget) -> Option<SlideObject> {
    let frame = node
        .child("xfrm")
        .and_then(frame_from_xfrm)
        .unwrap_or_default();
    let graphic_data = node.child("graphic").and_then(|g| g.child("graphicData"));
    if let Some(tbl) = graphic_data.and_then(|d| d.child("tbl")) {
        return Some(SlideObject::Table {
            frame,
            table: parse_table(tbl, theme, budget),
        });
    }
    let uri = graphic_data.and_then(|d| d.attr("uri")).unwrap_or("");
    let label = if uri.contains("chart") || node.find("chart").is_some() {
        "chart"
    } else if uri.contains("diagram") || node.find("relIds").is_some() {
        "diagram"
    } else {
        "graphic"
    };
    Some(SlideObject::Placeholder {
        frame,
        label: label.to_string(),
    })
}

fn parse_group(
    node: &Node,
    theme: &Theme,
    layout_phs: &[PhDef],
    master_phs: &[PhDef],
    rels: &HashMap<String, Rel>,
    zip: &mut zip::ZipArchive<File>,
    budget: &mut Budget,
    depth: usize,
) -> Option<SlideObject> {
    if depth > MAX_GROUP_DEPTH {
        return None;
    }
    let xfrm = node.child("spPr").and_then(|p| p.child("xfrm"));
    let frame = xfrm.and_then(frame_from_xfrm).unwrap_or_default();
    let child = xfrm.and_then(child_frame_from_xfrm).unwrap_or(frame);
    let mut children = Vec::new();
    for c in &node.children {
        if !matches!(
            c.name.as_str(),
            "sp" | "cxnSp" | "pic" | "grpSp" | "graphicFrame"
        ) {
            continue;
        }
        if let Some(obj) = parse_one(
            c,
            theme,
            layout_phs,
            master_phs,
            rels,
            zip,
            budget,
            depth + 1,
        ) {
            children.push(obj);
        }
    }
    Some(SlideObject::Group {
        frame,
        child,
        children,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_one(
    node: &Node,
    theme: &Theme,
    layout_phs: &[PhDef],
    master_phs: &[PhDef],
    rels: &HashMap<String, Rel>,
    zip: &mut zip::ZipArchive<File>,
    budget: &mut Budget,
    depth: usize,
) -> Option<SlideObject> {
    if budget.objects >= MAX_OBJECTS_PER_SLIDE {
        return None;
    }
    let obj = match node.name.as_str() {
        "sp" | "cxnSp" => {
            let mut raw = parse_sp_raw(node, theme, budget);
            if node.name == "cxnSp" && raw.geom.is_none() {
                raw.geom = Some(Geometry::Line);
            }
            if raw.has_ph {
                inherit_ph(&mut raw, layout_phs);
                inherit_ph(&mut raw, master_phs);
            }
            raw_to_object(raw)
        }
        "pic" => parse_pic(node, rels, zip, budget),
        "grpSp" => parse_group(
            node,
            theme,
            layout_phs,
            master_phs,
            rels,
            zip,
            budget,
            depth + 1,
        ),
        "graphicFrame" => parse_graphic_frame(node, theme, budget),
        _ => None,
    };
    if obj.is_some() {
        budget.objects += 1;
    }
    obj
}

fn parse_slide_sp_tree(
    tree: &Node,
    theme: &Theme,
    layout_phs: &[PhDef],
    rels: &HashMap<String, Rel>,
    zip: &mut zip::ZipArchive<File>,
    budget: &mut Budget,
) -> Vec<SlideObject> {
    let mut out = Vec::new();
    for c in &tree.children {
        if let Some(obj) = parse_one(c, theme, layout_phs, &[], rels, zip, budget, 0) {
            out.push(obj);
        }
    }
    out
}

/// master/layout 的装饰层：占位符只收集为 PhDef，不绘制提示文字。
fn parse_decoration_tree(
    tree: &Node,
    theme: &Theme,
    rels: &HashMap<String, Rel>,
    zip: &mut zip::ZipArchive<File>,
    objects: &mut Vec<SlideObject>,
    phs: &mut Vec<PhDef>,
    budget: &mut Budget,
    depth: usize,
) {
    for c in &tree.children {
        if c.name == "sp" || c.name == "cxnSp" {
            let mut raw = parse_sp_raw(c, theme, budget);
            if c.name == "cxnSp" && raw.geom.is_none() {
                raw.geom = Some(Geometry::Line);
            }
            if raw.has_ph {
                phs.push(ph_def_from_raw(&raw));
            } else if let Some(obj) = raw_to_object(raw) {
                if budget.objects < MAX_OBJECTS_PER_SLIDE {
                    budget.objects += 1;
                    objects.push(obj);
                }
            }
        } else if matches!(c.name.as_str(), "pic" | "grpSp" | "graphicFrame") {
            if let Some(obj) = parse_one(c, theme, &[], &[], rels, zip, budget, depth) {
                objects.push(obj);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 背景 / master / layout
// ---------------------------------------------------------------------------

fn parse_bg(c_sld: &Node, theme: &Theme) -> Option<Fill> {
    let bg = c_sld.child("bg")?;
    if let Some(pr) = bg.child("bgPr") {
        return parse_fill(pr, theme);
    }
    if let Some(r) = bg.child("bgRef") {
        if let Some(c) = r.children.iter().find_map(|n| color_of(n, theme)) {
            return Some(Fill::Solid(c));
        }
    }
    None
}

#[derive(Debug, Clone)]
struct MasterData {
    background: Fill,
    decorations: Vec<SlideObject>,
    phs: Vec<PhDef>,
    theme: Theme,
}

#[derive(Debug, Clone)]
struct LayoutData {
    background: Fill,
    objects: Vec<SlideObject>,
    phs: Vec<PhDef>,
    theme: Theme,
}

#[derive(Default)]
struct PkgCache {
    themes: HashMap<String, Theme>,
    masters: HashMap<String, Option<MasterData>>,
    layouts: HashMap<String, Option<LayoutData>>,
}

fn load_theme(zip: &mut zip::ZipArchive<File>, part: &str, cache: &mut PkgCache) -> Option<Theme> {
    if let Some(t) = cache.themes.get(part) {
        return Some(t.clone());
    }
    let xml = read_xml(zip, part, MAX_RELS_XML)?;
    let theme = parse_theme(&xml);
    cache.themes.insert(part.to_string(), theme.clone());
    Some(theme)
}

fn load_theme_for(zip: &mut zip::ZipArchive<File>, part: &str, cache: &mut PkgCache) -> Theme {
    let rels = load_rels(zip, part);
    if let Some(rel) = rels.values().find(|r| r.ty.ends_with("/theme")) {
        if let Some(t) = load_theme(zip, &rel.target, cache) {
            return t;
        }
    }
    Theme::default()
}

fn parse_master(
    zip: &mut zip::ZipArchive<File>,
    part: &str,
    cache: &mut PkgCache,
) -> Option<MasterData> {
    let xml = read_xml(zip, part, MAX_PART_XML)?;
    let root = parse_xml_dom(&xml)?;
    let theme = load_theme_for(zip, part, cache);
    let c_sld = root.find("cSld")?;
    let background = parse_bg(c_sld, &theme).unwrap_or(Fill::Solid(0xFFFFFF));
    let mut decorations = Vec::new();
    let mut phs = Vec::new();
    if let Some(tree) = c_sld.child("spTree") {
        let rels = load_rels(zip, part);
        let mut budget = Budget::default();
        parse_decoration_tree(
            tree,
            &theme,
            &rels,
            zip,
            &mut decorations,
            &mut phs,
            &mut budget,
            0,
        );
    }
    Some(MasterData {
        background,
        decorations,
        phs,
        theme,
    })
}

fn load_master(
    zip: &mut zip::ZipArchive<File>,
    part: &str,
    cache: &mut PkgCache,
) -> Option<MasterData> {
    if let Some(v) = cache.masters.get(part) {
        return v.clone();
    }
    let v = parse_master(zip, part, cache);
    cache.masters.insert(part.to_string(), v.clone());
    v
}

fn parse_layout(
    zip: &mut zip::ZipArchive<File>,
    part: &str,
    cache: &mut PkgCache,
) -> Option<LayoutData> {
    let xml = read_xml(zip, part, MAX_PART_XML)?;
    let root = parse_xml_dom(&xml)?;
    let rels = load_rels(zip, part);
    let master_path = rels
        .values()
        .find(|r| r.ty.ends_with("/slideMaster"))
        .map(|r| r.target.clone());
    let master = master_path.and_then(|p| load_master(zip, &p, cache));
    let theme = master
        .as_ref()
        .map(|m| m.theme.clone())
        .unwrap_or_else(|| load_theme_for(zip, part, cache));
    let c_sld = root.find("cSld")?;

    let background = parse_bg(c_sld, &theme)
        .or_else(|| master.as_ref().map(|m| m.background))
        .unwrap_or(Fill::Solid(0xFFFFFF));

    let mut objects: Vec<SlideObject> = master
        .as_ref()
        .map(|m| m.decorations.clone())
        .unwrap_or_default();
    let master_phs: Vec<PhDef> = master.as_ref().map(|m| m.phs.clone()).unwrap_or_default();

    let mut own_phs = Vec::new();
    let mut own_decor = Vec::new();
    if let Some(tree) = c_sld.child("spTree") {
        let mut budget = Budget::default();
        parse_decoration_tree(
            tree,
            &theme,
            &rels,
            zip,
            &mut own_decor,
            &mut own_phs,
            &mut budget,
            0,
        );
    }
    let mut merged_phs: Vec<PhDef> = Vec::with_capacity(own_phs.len() + master_phs.len());
    for mut ph in own_phs {
        if let Some(src) = lookup_ph(&master_phs, ph.idx, ph.kind.as_deref()) {
            merge_ph_def(&mut ph, src);
        }
        merged_phs.push(ph);
    }
    // 本版式自己的占位符优先；master 的补在后面仍可被 idx/kind 查到。
    merged_phs.extend(master_phs);
    objects.extend(own_decor);

    Some(LayoutData {
        background,
        objects,
        phs: merged_phs,
        theme,
    })
}

fn load_layout(
    zip: &mut zip::ZipArchive<File>,
    part: &str,
    cache: &mut PkgCache,
) -> Option<LayoutData> {
    if let Some(v) = cache.layouts.get(part) {
        return v.clone();
    }
    let v = parse_layout(zip, part, cache);
    cache.layouts.insert(part.to_string(), v.clone());
    v
}

// ---------------------------------------------------------------------------
// 文本抽取（对象树 → 段落；供 plain/para_starts 命中映射）
// ---------------------------------------------------------------------------

fn collect_slide_paragraphs(objects: &[SlideObject]) -> Vec<String> {
    let mut out = Vec::new();
    for obj in objects {
        collect_object_text(obj, &mut out);
    }
    out
}

fn collect_object_text(obj: &SlideObject, out: &mut Vec<String>) {
    match obj {
        SlideObject::Text { paragraphs, .. } => {
            for p in paragraphs {
                let t = p.text();
                let t = t.trim();
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
        }
        SlideObject::Table { table, .. } => {
            for row in &table.rows {
                for cell in row {
                    for p in &cell.paragraphs {
                        let t = p.text();
                        let t = t.trim();
                        if !t.is_empty() {
                            out.push(t.to_string());
                        }
                    }
                }
            }
        }
        SlideObject::Group { children, .. } => {
            for c in children {
                collect_object_text(c, out);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ppt_smoke_env() {
        let Ok(path) = std::env::var("FINDX_PPT_SMOKE") else {
            return;
        };
        let deck = parse_ppt(&path).expect("parse_ppt");
        assert!(!deck.slides.is_empty());
        assert!(!deck.plain.trim().is_empty());
    }

    #[test]
    fn extracts_paragraphs_in_order() {
        let xml = r#"<p:sld xmlns:a="a" xmlns:p="p"><p:cSld><p:spTree>
            <p:sp><p:txBody>
              <a:p><a:r><a:t>标题一</a:t></a:r></a:p>
              <a:p><a:r><a:t>正文</a:t></a:r><a:r><a:t>续</a:t></a:r></a:p>
            </p:txBody></p:sp>
        </p:spTree></p:cSld></p:sld>"#;
        let ps = parse_slide_paragraphs(xml);
        assert_eq!(ps, vec!["标题一".to_string(), "正文续".to_string()]);
    }

    #[test]
    fn skips_empty_paragraphs() {
        let xml = r#"<a:p><a:t>  </a:t></a:p><a:p><a:t>x</a:t></a:p>"#;
        assert_eq!(parse_slide_paragraphs(xml), vec!["x".to_string()]);
    }

    #[test]
    fn slide_groups_from_slide_list_with_text() {
        fn rec(ver_inst: u16, ty: u16, payload: &[u8]) -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&ver_inst.to_le_bytes());
            v.extend_from_slice(&ty.to_le_bytes());
            v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            v.extend_from_slice(payload);
            v
        }
        let text = |s: &str| -> Vec<u8> {
            let mut v = Vec::new();
            for u in s.encode_utf16() {
                v.extend_from_slice(&u.to_le_bytes());
            }
            v
        };
        // SlideListWithText: atom + 文本 + atom + 文本
        let mut payload = Vec::new();
        payload.extend(rec(0x0000, 0x03F3, &[0u8; 20])); // SlidePersistAtom
        payload.extend(rec(0x0000, 0x0FA0, &text("第一页文本")));
        payload.extend(rec(0x0000, 0x03F3, &[0u8; 20]));
        payload.extend(rec(0x0000, 0x0FA0, &text("第二页文本")));
        let data = rec(0x000F, 0x0FF0, &payload);

        let mut groups = Vec::new();
        collect_slide_groups(&data, &mut groups);
        assert_eq!(groups.len(), 2, "{groups:?}");
        assert!(groups[0][0].contains("第一页文本"));
        assert!(groups[1][0].contains("第二页文本"));
    }

    #[test]
    fn parse_pptx_smoke_env() {
        let Ok(path) = std::env::var("FINDX_PPTX_SMOKE") else {
            return;
        };
        let started = std::time::Instant::now();
        let deck = parse(&path).expect("parse pptx smoke");
        let elapsed = started.elapsed();
        let layouts = deck.slides.iter().filter(|s| s.layout.is_some()).count();
        eprintln!(
            "pptx smoke: {:.1}x{:.1}pt, {} slides ({} with layout), {} paragraphs, plain={} bytes, parse={:?}",
            deck.width_pt,
            deck.height_pt,
            deck.slides.len(),
            layouts,
            deck.para_starts.len(),
            deck.plain.len(),
            elapsed
        );
        let objects: usize = deck.slides.iter().map(|s| s.objects.len()).sum();
        let pictures: usize = deck
            .slides
            .iter()
            .flat_map(|s| s.objects.iter())
            .filter(|o| matches!(o, SlideObject::Picture { .. }))
            .count();
        eprintln!("pptx smoke: {objects} objects, {pictures} pictures");
        assert!(!deck.slides.is_empty());
        assert!(deck.width_pt > 100.0 && deck.height_pt > 100.0);
        assert!(objects > 0);
        assert!(pictures >= 1);
    }

    // ------------------------------------------------------------------
    // 合成 pptx 夹具
    // ------------------------------------------------------------------

    use std::io::Write as _;

    fn pkg(parts: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            for (name, data) in parts {
                let opt = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                zw.start_file(*name, opt).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&buf.into_inner()).unwrap();
        f.flush().unwrap();
        f
    }

    fn parse_pkg(parts: &[(&str, &[u8])]) -> Result<Deck, String> {
        let f = pkg(parts);
        let path = f.path().to_str().unwrap().to_string();
        parse(&path)
    }

    fn rels_xml(items: &[(&str, &str, &str)]) -> String {
        let mut s = String::from(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        for (id, ty, target) in items {
            s.push_str(&format!(
                r#"<Relationship Id="{id}" Type="{ty}" Target="{target}"/>"#
            ));
        }
        s.push_str("</Relationships>");
        s
    }

    const SLIDE_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
    const LAYOUT_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
    const MASTER_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
    const THEME_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
    const NOTES_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide";
    const IMAGE_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";

    const THEME_XML: &str = r#"<?xml version="1.0"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <a:themeElements>
    <a:clrScheme name="t">
      <a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1>
      <a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="44546A"/></a:dk2>
      <a:lt2><a:srgbClr val="E7E6E6"/></a:lt2>
      <a:accent1><a:srgbClr val="4472C4"/></a:accent1>
      <a:accent2><a:srgbClr val="ED7D31"/></a:accent2>
      <a:accent3><a:srgbClr val="A5A5A5"/></a:accent3>
      <a:accent4><a:srgbClr val="FFC000"/></a:accent4>
      <a:accent5><a:srgbClr val="5B9BD5"/></a:accent5>
      <a:accent6><a:srgbClr val="70AD47"/></a:accent6>
      <a:hlink><a:srgbClr val="0563C1"/></a:hlink>
      <a:folHlink><a:srgbClr val="954F72"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="t">
      <a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/></a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#;

    fn master_xml(bg_fill: &str, logo: bool) -> String {
        let logo_xml = if logo {
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="logo"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
              <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="635000"/></a:xfrm>
                <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
                <a:solidFill><a:srgbClr val="00FF00"/></a:solidFill></p:spPr>
              <p:txBody><a:bodyPr/><a:p><a:r><a:t>LOGO</a:t></a:r></a:p></p:txBody></p:sp>"#
        } else {
            ""
        };
        format!(
            r#"<?xml version="1.0"?><p:sldMaster xmlns:p="p" xmlns:a="a" xmlns:r="r">
              <p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="{bg_fill}"/></a:solidFill></p:bgPr></p:bg>
              <p:spTree>{logo_xml}</p:spTree></p:cSld></p:sldMaster>"#
        )
    }

    fn layout_xml(extra: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><p:sldLayout xmlns:p="p" xmlns:a="a" xmlns:r="r">
              <p:cSld><p:spTree>{extra}</p:spTree></p:cSld></p:sldLayout>"#
        )
    }

    fn title_placeholder_layout() -> String {
        layout_xml(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/>
              <p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
              <p:spPr><a:xfrm><a:off x="635000" y="508000"/><a:ext cx="7620000" cy="1143000"/></a:xfrm>
                <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
                <a:solidFill><a:schemeClr val="accent1"/></a:solidFill></p:spPr>
              <p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/>
                <a:p><a:r><a:t>Click to add title</a:t></a:r></a:p></p:txBody></p:sp>"#,
        )
    }

    fn slide_xml(sp_tree: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><p:sld xmlns:p="p" xmlns:a="a" xmlns:r="r">
              <p:cSld><p:spTree>{sp_tree}</p:spTree></p:cSld></p:sld>"#
        )
    }

    fn title_slide_xml(text: &str) -> String {
        slide_xml(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="t"/><p:cNvSpPr/>
              <p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
              <p:spPr/><p:txBody><a:bodyPr/>
                <a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp>"#
        ))
    }

    /// 标准三件套：presentation 1 页 + layout + master + theme。
    fn standard_pkg(slide: &str, layout_extra: &str) -> Vec<(String, Vec<u8>)> {
        vec![
            (
                "ppt/presentation.xml".to_string(),
                format!(
                    r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
                      <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
                      <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#
                )
                .into_bytes(),
            ),
            (
                "ppt/_rels/presentation.xml.rels".to_string(),
                rels_xml(&[("rId1", SLIDE_REL, "slides/slide1.xml")]).into_bytes(),
            ),
            (
                "ppt/slides/slide1.xml".to_string(),
                slide.as_bytes().to_vec(),
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels".to_string(),
                rels_xml(&[("rId1", LAYOUT_REL, "../slideLayouts/slideLayout1.xml")]).into_bytes(),
            ),
            (
                "ppt/slideLayouts/slideLayout1.xml".to_string(),
                layout_xml(layout_extra).into_bytes(),
            ),
            (
                "ppt/slideLayouts/_rels/slideLayout1.xml.rels".to_string(),
                rels_xml(&[("rId1", MASTER_REL, "../slideMasters/slideMaster1.xml")]).into_bytes(),
            ),
            (
                "ppt/slideMasters/slideMaster1.xml".to_string(),
                master_xml("FFFFFF", false).into_bytes(),
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(),
                rels_xml(&[("rId1", THEME_REL, "../theme/theme1.xml")]).into_bytes(),
            ),
            (
                "ppt/theme/theme1.xml".to_string(),
                THEME_XML.as_bytes().to_vec(),
            ),
        ]
    }

    fn parse_owned(parts: Vec<(String, Vec<u8>)>) -> Result<Deck, String> {
        let refs: Vec<(&str, &[u8])> = parts
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        parse_pkg(&refs)
    }

    // ------------------------------------------------------------------
    // 测试
    // ------------------------------------------------------------------

    #[test]
    fn frame_sanitize_clamps_invalid_numbers() {
        let f = Frame {
            x: f32::NAN,
            y: 1e12,
            w: -5.0,
            h: f32::INFINITY,
            rot: -450.0,
            flip_h: false,
            flip_v: true,
        }
        .sanitize();
        assert_eq!(f.x, 0.0);
        assert_eq!(f.y, 100_000.0);
        assert_eq!(f.w, 0.0);
        assert_eq!(f.h, 0.0);
        assert!((0.0..360.0).contains(&f.rot));
        assert!((f.rot - 270.0).abs() < 0.01, "rot={}", f.rot);
    }

    #[test]
    fn parses_16_9_size_and_sld_id_order() {
        let pres = r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:sldIdLst><p:sldId id="257" r:id="rId2"/><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
          <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let pres_rels = rels_xml(&[
            ("rId1", SLIDE_REL, "slides/slide1.xml"),
            ("rId2", SLIDE_REL, "slides/slide2.xml"),
        ]);
        let slide = |t: &str| {
            format!(
                r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let deck = parse_pkg(&[
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
            ("ppt/slides/slide1.xml", slide("第一页").as_bytes()),
            ("ppt/slides/slide2.xml", slide("第二页").as_bytes()),
        ])
        .expect("parse");
        assert!((deck.width_pt - 960.0).abs() < 0.01);
        assert!((deck.height_pt - 540.0).abs() < 0.01);
        assert_eq!(deck.slides.len(), 2);
        // 真实顺序：slide2 在前
        assert_eq!(deck.slides[0].paragraphs, vec!["第二页".to_string()]);
        assert_eq!(deck.slides[0].number, 1);
        assert_eq!(deck.slides[1].paragraphs, vec!["第一页".to_string()]);
        assert_eq!(deck.para_slide, vec![0, 1]);
        assert_eq!(deck.para_starts.len(), 2);
    }

    #[test]
    fn master_background_and_logo_decoration() {
        let mut parts = standard_pkg(&title_slide_xml("Hi"), "");
        // 替换 master：红底 + logo
        for (name, data) in parts.iter_mut() {
            if name == "ppt/slideMasters/slideMaster1.xml" {
                *data = master_xml("FF0000", true).into_bytes();
            }
        }
        let deck = parse_owned(parts).expect("parse");
        let slide = &deck.slides[0];
        let layout = slide.layout.as_ref().expect("layout");
        assert_eq!(layout.background, Fill::Solid(0xFF0000));
        assert!(
            layout.objects.iter().any(|o| match o {
                SlideObject::Text { paragraphs, .. } => {
                    paragraphs.iter().any(|p| p.text().contains("LOGO"))
                }
                _ => false,
            }),
            "logo missing: {:?}",
            layout.objects
        );
        // 装饰层在幻灯片对象之前：由 Slide.layout.objects + slide.objects 两个层次表达。
        assert_eq!(slide.objects.len(), 1);
    }

    #[test]
    fn layout_title_placeholder_is_inherited() {
        let parts = standard_pkg(&title_slide_xml("标题"), &{
            let full = title_placeholder_layout();
            // 只取 spTree 内容
            let start = full.find("<p:sp>").unwrap();
            let end = full.rfind("</p:sp>").unwrap() + "</p:sp>".len();
            full[start..end].to_string()
        });
        let deck = parse_owned(parts).expect("parse");
        let slide = &deck.slides[0];
        assert_eq!(slide.objects.len(), 1);
        match &slide.objects[0] {
            SlideObject::Text {
                frame,
                anchor,
                placeholder,
                paragraphs,
                ..
            } => {
                assert!((frame.x - 50.0).abs() < 0.1, "x={}", frame.x);
                assert!((frame.y - 40.0).abs() < 0.1, "y={}", frame.y);
                assert!((frame.w - 600.0).abs() < 0.1, "w={}", frame.w);
                assert!((frame.h - 90.0).abs() < 0.1, "h={}", frame.h);
                assert_eq!(*anchor, TextAnchor::Center);
                assert_eq!(placeholder.as_deref(), Some("title"));
                assert!(paragraphs.iter().any(|p| p.text() == "标题"));
            }
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn theme_scheme_color_maps_to_rgb() {
        let master = r#"<?xml version="1.0"?><p:sldMaster xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:cSld><p:bg><p:bgRef idx="1001"><a:schemeClr val="accent1"/></p:bgRef></p:bg>
          <p:spTree/></p:cSld></p:sldMaster>"#;
        let mut parts = standard_pkg(&title_slide_xml("x"), "");
        for (name, data) in parts.iter_mut() {
            if name == "ppt/slideMasters/slideMaster1.xml" {
                *data = master.as_bytes().to_vec();
            }
        }
        let deck = parse_owned(parts).expect("parse");
        assert_eq!(
            deck.slides[0].layout.as_ref().unwrap().background,
            Fill::Solid(0x4472C4)
        );
    }

    #[test]
    fn picture_rel_reads_media_bytes_and_transform() {
        let pic = r#"<p:pic><p:nvPicPr><p:cNvPr id="4" name="p"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
          <p:blipFill><a:blip r:embed="rId2"/><a:srcRect l="10000" t="20000" r="0" b="0"/></p:blipFill>
          <p:spPr><a:xfrm rot="5400000" flipH="1"><a:off x="1270000" y="254000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm>
            <a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#;
        let mut parts = standard_pkg(&slide_xml(pic), "");
        let rels = rels_xml(&[
            ("rId1", LAYOUT_REL, "../slideLayouts/slideLayout1.xml"),
            ("rId2", IMAGE_REL, "../media/image1.png"),
        ]);
        let bytes: &[u8] = b"\x89PNG\r\n\x1a\nnot-a-real-png";
        for (name, data) in parts.iter_mut() {
            if name == "ppt/slides/_rels/slide1.xml.rels" {
                *data = rels.as_bytes().to_vec();
            }
        }
        parts.push(("ppt/media/image1.png".to_string(), bytes.to_vec()));
        let deck = parse_owned(parts).expect("parse");
        assert_eq!(deck.slides.len(), 1);
        match &deck.slides[0].objects[0] {
            SlideObject::Picture {
                frame,
                data,
                crop,
                rot,
                flip_h,
                ..
            } => {
                assert_eq!(&**data, bytes);
                assert!((frame.x - 100.0).abs() < 0.1, "x={}", frame.x);
                assert!((frame.w - 200.0).abs() < 0.1, "w={}", frame.w);
                assert!((crop[0] - 0.1).abs() < 1e-4);
                assert!((crop[1] - 0.2).abs() < 1e-4);
                assert!((*rot - 90.0).abs() < 0.01, "rot={rot}");
                assert!(*flip_h);
            }
            other => panic!("expected picture, got {other:?}"),
        }
        // 图片页没有文本也必须保留
        assert!(deck.slides[0].paragraphs.is_empty());
    }

    #[test]
    fn table_is_parsed_with_grid_and_text() {
        let frame = r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="5" name="tbl"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="5080000" cy="2540000"/></p:xfrm>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">
            <a:tbl><a:tblGrid><a:gridCol w="2540000"/><a:gridCol w="2540000"/></a:tblGrid>
              <a:tr>
                <a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>A1</a:t></a:r></a:p></a:txBody></a:tc>
                <a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>B1</a:t></a:r></a:p></a:txBody></a:tc>
              </a:tr>
            </a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#;
        let deck = parse_owned(standard_pkg(&slide_xml(frame), "")).expect("parse");
        assert_eq!(
            deck.slides[0].paragraphs,
            vec!["A1".to_string(), "B1".to_string()]
        );
        match &deck.slides[0].objects[0] {
            SlideObject::Table { frame, table } => {
                assert!((frame.x - 100.0).abs() < 0.1);
                assert_eq!(table.col_weights.len(), 2);
                assert!((table.col_weights[0] - 0.5).abs() < 1e-4);
                assert_eq!(table.rows.len(), 1);
                assert_eq!(table.rows[0][0].paragraphs[0].text(), "A1");
                assert_eq!(table.rows[0][1].paragraphs[0].text(), "B1");
            }
            other => panic!("expected table, got {other:?}"),
        }
    }

    #[test]
    fn chart_becomes_placeholder_not_error() {
        let frame = r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="6" name="chart"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="1270000"/></p:xfrm>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart">
            <c:chart xmlns:c="c" r:id="rId9"/></a:graphicData></a:graphic></p:graphicFrame>"#;
        let deck = parse_owned(standard_pkg(&slide_xml(frame), "")).expect("parse");
        assert!(matches!(
            &deck.slides[0].objects[0],
            SlideObject::Placeholder { label, .. } if label == "chart"
        ));
        assert!(deck.slides[0].paragraphs.is_empty());
    }

    #[test]
    fn malformed_slide_xml_does_not_panic() {
        let broken = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>oops"#;
        let good = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>ok</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
        let mut parts = standard_pkg(broken, "");
        parts[2] = (
            "ppt/slides/slide1.xml".to_string(),
            broken.as_bytes().to_vec(),
        );
        // 第二页（无 layout → 文本回退）
        let pres = r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst>
          <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let pres_rels = rels_xml(&[
            ("rId1", SLIDE_REL, "slides/slide1.xml"),
            ("rId2", SLIDE_REL, "slides/slide2.xml"),
        ]);
        for (name, data) in parts.iter_mut() {
            if name == "ppt/presentation.xml" {
                *data = pres.as_bytes().to_vec();
            }
            if name == "ppt/_rels/presentation.xml.rels" {
                *data = pres_rels.as_bytes().to_vec();
            }
        }
        parts.push((
            "ppt/slides/slide2.xml".to_string(),
            good.as_bytes().to_vec(),
        ));
        let deck = parse_owned(parts).expect("partial layout survives");
        assert_eq!(deck.slides.len(), 1);
        assert_eq!(deck.slides[0].paragraphs, vec!["ok".to_string()]);
    }

    #[test]
    fn parse_fast_limits_slides_and_reports_truncation() {
        let first = title_slide_xml("第一页");
        let mut parts = standard_pkg(&first, "");
        let pres = r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/>
          <p:sldId id="258" r:id="rId3"/><p:sldId id="259" r:id="rId4"/></p:sldIdLst>
          <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let pres_rels = rels_xml(&[
            ("rId1", SLIDE_REL, "slides/slide1.xml"),
            ("rId2", SLIDE_REL, "slides/slide2.xml"),
            ("rId3", SLIDE_REL, "slides/slide3.xml"),
            ("rId4", SLIDE_REL, "slides/slide4.xml"),
        ]);
        for (name, data) in parts.iter_mut() {
            if name == "ppt/presentation.xml" {
                *data = pres.as_bytes().to_vec();
            }
            if name == "ppt/_rels/presentation.xml.rels" {
                *data = pres_rels.as_bytes().to_vec();
            }
        }
        for (i, label) in [(2, "第二页"), (3, "第三页"), (4, "第四页")] {
            parts.push((
                format!("ppt/slides/slide{i}.xml"),
                slide_xml(&format!(
                    r#"<p:sp><p:txBody><a:p><a:r><a:t>{label}</a:t></a:r></a:p></p:txBody></p:sp>"#
                ))
                .into_bytes(),
            ));
        }
        let refs: Vec<(&str, &[u8])> = parts
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        let f = pkg(&refs);
        let path = f.path().to_str().unwrap().to_string();

        let fast = parse_fast(&path, 2).expect("fast parse");
        assert!(fast.truncated);
        assert_eq!(fast.slides.len(), 2);
        assert_eq!(fast.total_slides, 4);
        assert_eq!(pptx_visible_slide_indices(&fast), vec![0, 1]);
        assert_eq!(pptx_visible_slide_count(&fast), 2);
        assert_eq!(pptx_total_slide_count(&fast), 4);

        let full = parse(&path).expect("full parse");
        assert!(!full.truncated);
        assert_eq!(full.slides.len(), 4);
        assert_eq!(full.total_slides, 4);
        assert_eq!(pptx_visible_slide_indices(&full), vec![0, 1, 2, 3]);
        assert_eq!(pptx_total_slide_count(&full), 4);

        // 首屏常量 3 页：4 页文档仍截断，解析前 3 页。
        let three = parse_fast(&path, FAST_PREVIEW_SLIDES).expect("three-slide fast parse");
        assert!(three.truncated);
        assert_eq!(three.slides.len(), 3);
        assert_eq!(pptx_total_slide_count(&three), 4);

        // max_slides 不小于总页数时与完整解析等价，不应标记截断。
        let all_fast = parse_fast(&path, 10).expect("all fast parse");
        assert!(!all_fast.truncated);
        assert_eq!(all_fast.slides.len(), 4);
    }

    #[test]
    fn text_notes_and_hits_still_map() {
        let pres = r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
          <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let pres_rels = rels_xml(&[("rId1", SLIDE_REL, "slides/slide1.xml")]);
        let slide = slide_xml(
            r#"<p:sp><p:txBody><a:p><a:r><a:t>正文命中词</a:t></a:r></a:p></p:txBody></p:sp>"#,
        );
        let slide_rels = rels_xml(&[("rId1", NOTES_REL, "../notesSlides/notesSlide1.xml")]);
        let notes = r#"<p:notes xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody>
          <a:p><a:r><a:t>备注内容</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#;
        let deck = parse_pkg(&[
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
            ("ppt/slides/slide1.xml", slide.as_bytes()),
            ("ppt/slides/_rels/slide1.xml.rels", slide_rels.as_bytes()),
            ("ppt/notesSlides/notesSlide1.xml", notes.as_bytes()),
        ])
        .expect("parse");
        assert_eq!(deck.slides.len(), 2, "content slide + notes slide");
        assert_eq!(deck.slides[0].notes, "备注内容");
        assert_eq!(deck.slides[1].notes_of, Some(1));
        assert_eq!(deck.slides[1].paragraphs, vec!["备注内容".to_string()]);
        assert_eq!(deck.para_starts.len(), 2);
        assert_eq!(deck.para_slide, vec![0, 1]);
        let off = deck.plain.find("命中词").expect("hit text");
        assert_eq!(deck.locate(off), Some((0, 0)));
        assert_eq!(deck.slides[0].paragraphs, vec!["正文命中词".to_string()]);
    }

    #[test]
    fn notes_skip_date_footer_and_slide_number_placeholders() {
        let pres = r#"<?xml version="1.0"?><p:presentation xmlns:p="p" xmlns:a="a" xmlns:r="r">
          <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
          <p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let pres_rels = rels_xml(&[("rId1", SLIDE_REL, "slides/slide1.xml")]);
        let slide = slide_xml(
            r#"<p:sp><p:txBody><a:p><a:r><a:t>正文</a:t></a:r></a:p></p:txBody></p:sp>"#,
        );
        let slide_rels = rels_xml(&[("rId1", NOTES_REL, "../notesSlides/notesSlide1.xml")]);
        let notes = r#"<p:notes xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
          <p:sp><p:nvSpPr><p:cNvPr id="2" name="Date"/><p:cNvSpPr/><p:nvPr><p:ph type="dt"/></p:nvPr></p:nvSpPr>
            <p:txBody><a:p><a:r><a:t>1.7.2013</a:t></a:r></a:p></p:txBody></p:sp>
          <p:sp><p:nvSpPr><p:cNvPr id="3" name="Num"/><p:cNvSpPr/><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr>
            <p:txBody><a:p><a:r><a:t>‹#›</a:t></a:r></a:p></p:txBody></p:sp>
          <p:sp><p:nvSpPr><p:cNvPr id="4" name="Body"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr>
            <p:txBody><a:p><a:r><a:t>真正的备注</a:t></a:r></a:p></p:txBody></p:sp>
        </p:spTree></p:cSld></p:notes>"#;
        let deck = parse_pkg(&[
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
            ("ppt/slides/slide1.xml", slide.as_bytes()),
            ("ppt/slides/_rels/slide1.xml.rels", slide_rels.as_bytes()),
            ("ppt/notesSlides/notesSlide1.xml", notes.as_bytes()),
        ])
        .expect("parse");
        assert_eq!(deck.slides[0].notes, "真正的备注");
        assert_eq!(deck.slides[1].paragraphs, vec!["真正的备注".to_string()]);
        assert!(!deck.plain.contains("1.7.2013"));
        assert!(!deck.plain.contains("‹#›"));
    }
}
