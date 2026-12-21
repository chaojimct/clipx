//! 仅剩两条**不可替代**的抽取路径：RTF 文本摘录、PDF 页面光栅。
//!
//! 为什么只留这两个（而不是继续做 Office 文本抽取）：
//! - `docx/xlsx/pptx` 已有结构化模型（`crate::docx/xlsx/pptx`），再做一套 zip+XML
//!   文本抽取就是**第二实现**：两套解析器对同一文件可能给出不同文本，
//!   于是出现「预览看得到、搜索搜不到」这类事故（与拼音 ü/v 事故同类）。
//! - `doc/xls/ppt`（旧二进制）本层从来不支持（预览侧直接提示用系统预览）。
//! - `pdf` 的**文本**由内容索引管线（`findx2-content`）负责；这里只做页面光栅，
//!   因为版面渲染必须靠 PDF 引擎，结构化层没有、也不该有 PDF 版面模型。
//!
//! 另外：本层在 FindX 里跑在**独立子进程**（`preview_worker`）中，解析卡死不会冻 UI；
//! 子进程壳是宿主的选择，不属于本库。

use std::{
    fs::File,
    io::Read,
    path::Path,
};

// 防炸上限（不按“预览窗口”截断：正常文档要整篇出文本）。
const MAX_FILE: u64 = 512 * 1024 * 1024;
const MAX_PART: u64 = 256 * 1024 * 1024;

/// 本层支持文本摘录/光栅的扩展名。
///
/// 注意：Office 三件套**不在这里**——它们走 [`crate::parse_structured`]；
/// 若把 docx/xlsx/pptx 也算进来，调用方会误以为这里能做文本抽取。
pub fn supported(ext: &str) -> bool {
    matches!(ext, "rtf" | "pdf")
}

/// 文本摘录。目前只有 RTF 一条路；其它格式请走结构化模型或内容索引。
pub fn load_text(path: &Path, ext: &str) -> Result<String, String> {
    if ext != "rtf" {
        return Err(format!(
            "{ext}: 本模块只做 RTF 文本摘录；Office 走结构化解析，PDF 走光栅页"
        ));
    }
    let f = File::open(path).map_err(|e| e.to_string())?;
    if f.metadata().map_err(|e| e.to_string())?.len() > MAX_FILE {
        return Err("文档超过 512 MiB 预览上限".into());
    }
    let mut bytes = Vec::new();
    f.take(MAX_PART + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_PART {
        return Err("RTF 超过 256 MiB 预览上限".into());
    }
    rtf_text(&bytes)
}

/// 文本输出上限（RTF 解压后可能比原文大很多）。
const MAX_OUTPUT: usize = 256 * 1024 * 1024;

/// 按字符边界截到 `MAX_OUTPUT`（避免截断多字节字符）。
fn capped(mut s: String) -> String {
    if s.len() > MAX_OUTPUT {
        let mut n = MAX_OUTPUT;
        while n > 0 && !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
    s
}

fn rtf_text(bytes: &[u8]) -> Result<String, String> {
    if !bytes.starts_with(b"{\\rtf") {
        return Err("不是有效的 RTF 文档".into());
    }
    let mut out = String::new();
    let mut stack = vec![(false, 1usize)];
    let mut i = 0;
    let mut fallback = 0usize;
    while i < bytes.len() && out.len() < MAX_OUTPUT {
        let b = bytes[i];
        i += 1;
        match b {
            b'{' => {
                if stack.len() >= 256 {
                    return Err("RTF 嵌套过深".into());
                }
                stack.push(*stack.last().unwrap());
            }
            b'}' => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            b'\\' => {
                if i >= bytes.len() {
                    break;
                }
                let c = bytes[i];
                i += 1;
                if matches!(c, b'\\' | b'{' | b'}') {
                    if fallback > 0 {
                        fallback -= 1;
                    } else if !stack.last().unwrap().0 {
                        out.push(c as char);
                    }
                    continue;
                }
                if c == b'*' {
                    stack.last_mut().unwrap().0 = true;
                    continue;
                }
                if c == b'\'' {
                    if i + 2 <= bytes.len() {
                        let h = std::str::from_utf8(&bytes[i..i + 2])
                            .ok()
                            .and_then(|s| u8::from_str_radix(s, 16).ok());
                        i += 2;
                        if fallback > 0 {
                            fallback -= 1;
                        } else if !stack.last().unwrap().0 {
                            if let Some(h) = h {
                                let a = [h];
                                let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&a);
                                out.push_str(&s);
                            }
                        }
                    }
                    continue;
                }
                if !c.is_ascii_alphabetic() {
                    continue;
                }
                let start = i - 1;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = &bytes[start..i];
                let nstart = i;
                if i < bytes.len() && bytes[i] == b'-' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let n = std::str::from_utf8(&bytes[nstart..i])
                    .ok()
                    .and_then(|s| s.parse::<i32>().ok());
                if i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }
                match word {
                    b"fonttbl" | b"colortbl" | b"stylesheet" | b"info" | b"pict" | b"object"
                    | b"fldinst" => stack.last_mut().unwrap().0 = true,
                    b"bin" => {
                        let n = n.unwrap_or(0).max(0) as usize;
                        i = i.saturating_add(n).min(bytes.len());
                    }
                    b"uc" => stack.last_mut().unwrap().1 = n.unwrap_or(1).clamp(0, 16) as usize,
                    b"u" if !stack.last().unwrap().0 => {
                        if let Some(n) = n {
                            if let Some(c) = char::from_u32((n as i16 as u16) as u32) {
                                out.push(c);
                            }
                            fallback = stack.last().unwrap().1;
                        }
                    }
                    b"par" | b"line" if !stack.last().unwrap().0 => out.push('\n'),
                    b"tab" if !stack.last().unwrap().0 => out.push('\t'),
                    _ => {}
                }
            }
            b'\r' | b'\n' => {}
            _ => {
                if fallback > 0 {
                    fallback -= 1;
                } else if !stack.last().unwrap().0 {
                    if b < 128 {
                        out.push(b as char);
                    } else {
                        let a = [b];
                        let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&a);
                        out.push_str(&s);
                    }
                }
            }
        }
    }
    Ok(capped(out))
}

#[cfg(all(windows, feature = "pdf"))]
pub fn pdf_page(
    path: &Path,
    page_index: u32,
    max_edge: u32,
) -> Result<(Vec<u8>, u32, f32, f32), String> {
    // pdfium 渲染（与命中框 boxes 同引擎，保证光栅与字符坐标同源）。
    // 独立预览 worker 进程内串行使用，规避 pdfium 多线程挂起问题。
    let file_len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if file_len > MAX_FILE {
        return Err("PDF 超过 32 MiB 预览上限".into());
    }
    let pdfium = bind_pdfium().ok_or_else(|| {
        "PDF 引擎不可用（pdfium.dll 缺失）；请确认安装目录完整。".to_string()
    })?;
    let document = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|e| format!("PDF 解析失败：{e}"))?;
    let count = document.pages().len() as u32;
    if count == 0 {
        return Err("此 PDF 没有可显示的页面".into());
    }
    let idx = page_index.min(count.saturating_sub(1)) as i32;
    let page = document
        .pages()
        .get(idx)
        .map_err(|e| format!("PDF 取页失败：{e}"))?;
    let (page_w, page_h) = (page.width().value, page.height().value);
    if !(page_w > 0.0 && page_h > 0.0) {
        return Err("PDF 页面尺寸无效".into());
    }
    let edge = max_edge.clamp(400, 3072) as f32;
    let scale = (edge / page_w.max(1.0)).min(edge / page_h.max(1.0)).max(0.1);
    let target_w = (page_w * scale).round().clamp(1.0, 3072.0) as i32;
    let config = pdfium_render::prelude::PdfRenderConfig::new().set_target_width(target_w);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|e| format!("PDF 渲染失败：{e}"))?;
    let img = bitmap
        .as_image()
        .map_err(|e| format!("PDF 位图转换失败：{e}"))?;
    let mut png = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut png);
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .map_err(|e| format!("PDF 编码失败：{e}"))?;
    }
    if png.is_empty() || png.len() > 24 * 1024 * 1024 {
        return Err("PDF 渲染输出异常".into());
    }
    Ok((png, count, page_w, page_h))
}

#[cfg(all(windows, feature = "pdf"))]
fn bind_pdfium() -> Option<pdfium_render::prelude::Pdfium> {
    use pdfium_render::prelude::Pdfium;
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let dll = dir.join("pdfium.dll");
            if dll.is_file() {
                if let Ok(b) = Pdfium::bind_to_library(&dll) {
                    return Some(Pdfium::new(b));
                }
            }
        }
    }
    Pdfium::bind_to_system_library().ok().map(Pdfium::new)
}

#[cfg(all(windows, feature = "pdf"))]
pub fn pdf_first_page(path: &Path) -> Result<(Vec<u8>, u32), String> {
    pdf_page(path, 0, 1600).map(|(bytes, count, _, _)| (bytes, count))
}

#[cfg(test)]

mod tests {
    use super::*;

    /// 只有 rtf/pdf 有本层路径；Office 交给结构化模型（防止双实现再次漂移）。
    #[test]
    fn supported_is_rtf_and_pdf_only() {
        assert!(supported("rtf"));
        assert!(supported("pdf"));
        for ext in ["docx", "xlsx", "pptx", "doc", "xls", "ppt", "md", "csv"] {
            assert!(!supported(ext), "{ext} 不应再由 extract 层处理");
        }
    }

    /// 非 RTF 调用必须给出明确错误，而不是静默返回空串。
    #[test]
    fn load_text_rejects_non_rtf() {
        let err = load_text(std::path::Path::new("x.docx"), "docx").unwrap_err();
        assert!(err.contains("结构化解析"), "错误信息应指出正确路径：{err}");
    }

    #[test]
    fn rtf_skips_objects_and_supports_unicode() {
        assert_eq!(
            rtf_text(br"{\rtf1\ansi Hello {\pict SECRET}world\par \u20013?}").unwrap(),
            "Hello world\n中"
        );
    }
}
