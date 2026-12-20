//! macOS 系统 OCR：Vision `VNRecognizeTextRequest`（Windows Media OCR 的对位实现）。
//!
//! Vision 按行返回（`VNRecognizedTextObservation`），词框用 `boundingBoxForRange:` 逐词取：
//! CJK 每字一词、拉丁按空白切词——与 Media OCR 的「中文词多为 1-3 字」口径一致，
//! 预览里按字/按词框选照常可用。坐标原点在左下，归一化后翻成左上原点。

use anyhow::{anyhow, Context, Result};
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSRange, NSRect, NSString};

use crate::postprocess;
use crate::{OcrDetailed, OcrEngine, OcrLine, OcrWord};

/// 单图词框上限（同 Media OCR）。
const WORD_CAP: usize = 1200;
/// 单图行框上限（同 Media OCR）。
const LINE_CAP: usize = 200;
/// 送入 Vision 的最大边长：超限先等比缩小，压住解码内存峰值。
const MAX_DIM: u32 = 4096;
/// `VNRequestTextRecognitionLevelAccurate`。
const LEVEL_ACCURATE: isize = 0;

#[link(name = "Vision", kind = "framework")]
extern "C" {}

pub struct VisionOcrEngine {
    _priv: (),
}

impl VisionOcrEngine {
    /// 系统没有 Vision 文字识别（macOS < 10.15）时返回 None。
    pub fn new() -> Option<VisionOcrEngine> {
        AnyClass::get(c"VNRecognizeTextRequest").map(|_| VisionOcrEngine { _priv: () })
    }
}

impl OcrEngine for VisionOcrEngine {
    fn recognize_png(&mut self, png: &[u8]) -> Result<String> {
        Ok(self.recognize_lines(png)?.text)
    }

    fn recognize_lines(&mut self, png: &[u8]) -> Result<OcrDetailed> {
        let img = image::load_from_memory(png).context("OCR 图片解码失败")?;
        let img = if img.width().max(img.height()) > MAX_DIM {
            img.thumbnail(MAX_DIM, MAX_DIM)
        } else {
            img
        };
        let mut scaled = Vec::new();
        img.to_rgba8()
            .write_to(&mut std::io::Cursor::new(&mut scaled), image::ImageFormat::Png)
            .context("OCR 图片重编码失败")?;
        drop(img);
        let raw = autoreleasepool(|_| recognize_raw(&scaled))?;
        Ok(build_detailed(raw))
    }
}

/// Vision 原始行：文本 + 行框 + 词（文本, 框），框为左上原点归一化坐标。
struct RawLine {
    text: String,
    rect: (f32, f32, f32, f32),
    words: Vec<(String, (f32, f32, f32, f32))>,
}

/// 文本直接用 Vision 的整行串（空格已由引擎给对）：Media OCR 按词返回才需要
/// `format_result` 拼词，这里再按词拼会在「订单号：」这类全角标点前误插空格。
fn build_detailed(raw: Vec<RawLine>) -> OcrDetailed {
    let joined = raw.iter().map(|l| space_cjk_latin(&l.text)).collect::<Vec<_>>().join("\n");
    let text = postprocess::normalize(&joined);
    let mut lines = Vec::with_capacity(raw.len().min(LINE_CAP));
    let mut word_total = 0;
    for l in raw.into_iter().take(LINE_CAP) {
        let line_text = postprocess::normalize(&space_cjk_latin(&l.text));
        if line_text.trim().is_empty() {
            continue;
        }
        let mut words = Vec::with_capacity(l.words.len());
        for (t, (x, y, w, h)) in l.words {
            if word_total >= WORD_CAP {
                break;
            }
            word_total += 1;
            words.push(OcrWord { text: t, x, y, w, h }.clamped());
        }
        let (x, y, w, h) = l.rect;
        lines.push(OcrLine { text: line_text, x, y, w, h, words }.clamped());
    }
    OcrDetailed { text, lines }
}

/// CJK 与 ASCII 字母数字直接相邻处补一个空格（与 Media OCR 拼词口径一致）；
/// 标点两侧不动（「订单号：A1」不变）。
fn space_cjk_latin(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if let Some(p) = prev {
            let boundary = (postprocess::is_cjk_char(p) && c.is_ascii_alphanumeric())
                || (p.is_ascii_alphanumeric() && postprocess::is_cjk_char(c));
            if boundary {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// Vision 归一化框（左下原点）→ 左上原点。
fn flip(r: NSRect) -> (f32, f32, f32, f32) {
    let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
    (x as f32, (1.0 - y - h) as f32, w as f32, h as f32)
}

/// 行内切词：CJK 每字一词，其余按空白切；返回（词文本, UTF-16 起点, UTF-16 长度）。
fn split_words(line: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_start = 0usize;
    let mut pos = 0usize;
    let flush = |cur: &mut String, start: usize, out: &mut Vec<(String, usize, usize)>| {
        if !cur.is_empty() {
            let len = cur.encode_utf16().count();
            out.push((std::mem::take(cur), start, len));
        }
    };
    for c in line.chars() {
        let n = c.len_utf16();
        if c.is_whitespace() {
            flush(&mut cur, cur_start, &mut out);
        } else if postprocess::is_cjk_char(c) {
            flush(&mut cur, cur_start, &mut out);
            out.push((c.to_string(), pos, n));
        } else {
            if cur.is_empty() {
                cur_start = pos;
            }
            cur.push(c);
        }
        pos += n;
    }
    flush(&mut cur, cur_start, &mut out);
    out
}

fn recognize_raw(png: &[u8]) -> Result<Vec<RawLine>> {
    // SAFETY: 以下均为 Vision/Foundation 公开 API 的标准调用，参数类型与方法签名一一对应；
    // 返回的对象由 Retained 持有，autorelease 对象在外层 autoreleasepool 内有效。
    unsafe {
        let data: Option<Retained<AnyObject>> = msg_send![
            class!(NSData),
            dataWithBytes: png.as_ptr() as *const std::ffi::c_void,
            length: png.len()
        ];
        let data = data.ok_or_else(|| anyhow!("NSData 创建失败"))?;
        let opts: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionary];
        let alloc: Allocated<AnyObject> = msg_send![class!(VNImageRequestHandler), alloc];
        let handler: Option<Retained<AnyObject>> =
            msg_send![alloc, initWithData: &*data, options: &*opts];
        let handler = handler.ok_or_else(|| anyhow!("VNImageRequestHandler 创建失败"))?;

        let request: Retained<AnyObject> = msg_send![class!(VNRecognizeTextRequest), new];
        let _: () = msg_send![&*request, setRecognitionLevel: LEVEL_ACCURATE];
        let _: () = msg_send![&*request, setUsesLanguageCorrection: Bool::YES];
        let langs = NSArray::from_retained_slice(&[
            NSString::from_str("zh-Hans"),
            NSString::from_str("zh-Hant"),
            NSString::from_str("en-US"),
        ]);
        let _: () = msg_send![&*request, setRecognitionLanguages: &*langs];
        let reqs: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: &*request];

        let mut err: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![&*handler, performRequests: &*reqs, error: &mut err];
        if !ok.as_bool() {
            // 老系统不认中文识别语言：退回默认语言再试一次。
            let en = NSArray::from_retained_slice(&[NSString::from_str("en-US")]);
            let _: () = msg_send![&*request, setRecognitionLanguages: &*en];
            let mut err2: *mut AnyObject = std::ptr::null_mut();
            let ok2: Bool = msg_send![&*handler, performRequests: &*reqs, error: &mut err2];
            if !ok2.as_bool() {
                return Err(anyhow!("Vision 识别失败"));
            }
        }

        let results: Option<Retained<AnyObject>> = msg_send![&*request, results];
        let Some(results) = results else {
            return Ok(Vec::new());
        };
        let n: usize = msg_send![&*results, count];
        let mut lines = Vec::with_capacity(n.min(LINE_CAP));
        let mut word_total = 0usize;
        for i in 0..n.min(LINE_CAP) {
            let obs: Retained<AnyObject> = msg_send![&*results, objectAtIndex: i];
            let cands: Option<Retained<AnyObject>> = msg_send![&*obs, topCandidates: 1usize];
            let Some(cands) = cands else { continue };
            let cand: Option<Retained<AnyObject>> = msg_send![&*cands, firstObject];
            let Some(cand) = cand else { continue };
            let s: Option<Retained<NSString>> = msg_send![&*cand, string];
            let Some(s) = s else { continue };
            let text = s.to_string();
            if text.trim().is_empty() {
                continue;
            }
            let line_box: NSRect = msg_send![&*obs, boundingBox];
            let mut words = Vec::new();
            for (w, loc, len) in split_words(&text) {
                let rect = if word_total < WORD_CAP {
                    let mut e: *mut AnyObject = std::ptr::null_mut();
                    let r: Option<Retained<AnyObject>> = msg_send![
                        &*cand,
                        boundingBoxForRange: NSRange::new(loc, len),
                        error: &mut e
                    ];
                    r.map(|r| {
                        let b: NSRect = msg_send![&*r, boundingBox];
                        flip(b)
                    })
                } else {
                    None
                };
                word_total += 1;
                words.push((w, rect.unwrap_or_else(|| flip(line_box))));
            }
            lines.push(RawLine { text, rect: flip(line_box), words });
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_words_cjk_per_char_latin_by_space() {
        let w = split_words("你好 hello world中文");
        let t: Vec<&str> = w.iter().map(|(s, _, _)| s.as_str()).collect();
        assert_eq!(t, ["你", "好", "hello", "world", "中", "文"]);
        // UTF-16 偏移：你0 好1 空格2 hello3..8 空格8 world9..14 中14 文15
        assert_eq!((w[2].1, w[2].2), (3, 5));
        assert_eq!((w[4].1, w[4].2), (14, 1));
    }

    #[test]
    fn space_only_between_cjk_and_ascii_alnum() {
        assert_eq!(space_cjk_latin("0088金额¥1"), "0088 金额¥1");
        assert_eq!(space_cjk_latin("订单号：A1"), "订单号：A1");
        assert_eq!(space_cjk_latin("用clipX测试"), "用 clipX 测试");
        assert_eq!(space_cjk_latin("hello world"), "hello world");
    }

    #[test]
    fn flip_moves_origin_to_top() {
        let r = NSRect::new(
            objc2_foundation::NSPoint::new(0.1, 0.7),
            objc2_foundation::NSSize::new(0.5, 0.2),
        );
        let (x, y, w, h) = flip(r);
        assert!((x - 0.1).abs() < 1e-6 && (y - 0.1).abs() < 1e-6);
        assert!((w - 0.5).abs() < 1e-6 && (h - 0.2).abs() < 1e-6);
    }

    /// 真机冒烟：`CLIPX_OCR_TEST_PNG=t.png cargo test -p clipx-ocr vision_e2e -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn vision_e2e() {
        let path = std::env::var("CLIPX_OCR_TEST_PNG").expect("set CLIPX_OCR_TEST_PNG");
        let png = std::fs::read(&path).expect("read png");
        let mut e = VisionOcrEngine::new().expect("Vision unavailable");
        let d = e.recognize_lines(&png).expect("recognize");
        eprintln!("text={:?} lines={}", d.text, d.lines.len());
        assert!(!d.text.trim().is_empty());
    }
}
