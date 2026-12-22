//! 单文件预览统一加载入口：图片解码 + 文档富预览。
//!
//! 主面板剪贴板预览、资源管理器空格预览、资源管理器预览窗格（`IPreviewHandler`）
//! 三端共用本模块，避免各自维护扩展名嗅探、图片解码与文档解析分派。
//! 差异只留在展示层（GPUI vs GDI）。

use crate::{RichFilePreview, preview_rich};

/// 解码后的 RGBA 位图（非预乘）。
pub struct DecodedImage {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// 单文件预览加载结果。
pub enum LoadedFilePreview {
    /// 图片路径：解码失败为 `None`（调用方决定展示「无法解码」或报错）。
    Image(Option<DecodedImage>),
    /// 非图片路径：`clipx_doc::preview_rich` 的富文档/文本/目录/元数据卡结果。
    Rich(RichFilePreview),
}

/// 字节 → RGBA，宽度限制到 ≤ `max_width`（只缩不放）。
/// Windows 优先走 WIC 边解边缩，失败或不支持时回退 `image` crate。
pub fn decode_bytes_limited(bytes: &[u8], max_width: u32) -> Option<DecodedImage> {
    if bytes.is_empty() || max_width == 0 {
        return None;
    }
    #[cfg(windows)]
    if let Some(d) = crate::wic::decode_limited(bytes, max_width) {
        if d.w > 0 && d.h > 0 {
            return Some(d);
        }
    }
    decode_bytes_fallback(bytes, max_width)
}

fn decode_bytes_fallback(bytes: &[u8], max_width: u32) -> Option<DecodedImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > max_width {
        img.thumbnail(max_width, u32::MAX)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(DecodedImage {
        rgba: rgba.into_raw(),
        w,
        h,
    })
}

/// 文件路径 → RGBA，宽度限制到 ≤ `max_width`（只缩不放）。
/// Windows 优先走 WIC 从路径边解边缩（不整文件读入内存），失败再回退 `image` crate。
pub fn decode_path_limited(path: &str, max_width: u32) -> Option<DecodedImage> {
    if path.is_empty() || max_width == 0 {
        return None;
    }
    #[cfg(windows)]
    if let Some(d) = crate::wic::decode_limited_path(path, max_width) {
        if d.w > 0 && d.h > 0 {
            return Some(d);
        }
    }
    let bytes = std::fs::read(path).ok()?;
    decode_bytes_fallback(&bytes, max_width)
}

/// 单文件路径 → 统一预览内容。
///
/// 图片（扩展名或文件头魔数）走 `decode_path_limited`；其余一律走 `preview_rich`，
/// 与主面板预览/空格预览共用同一套格式判定与解析。
pub fn load_file_preview(path: &str, max_image_width: u32) -> LoadedFilePreview {
    if clipx_core::path_looks_like_image(path) {
        LoadedFilePreview::Image(decode_path_limited(path, max_image_width))
    } else {
        LoadedFilePreview::Rich(preview_rich(&[path.to_string()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([10, 20, 30]));
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn decode_bytes_limits_width() {
        let png = tiny_png(400, 100);
        let full = decode_bytes_limited(&png, 1000).expect("decode");
        assert_eq!((full.w, full.h), (400, 100));
        let small = decode_bytes_limited(&png, 40).expect("scale");
        assert_eq!((small.w, small.h), (40, 10));
    }

    #[test]
    fn load_file_preview_dispatches_image_and_text() {
        let dir = std::env::temp_dir().join("clipx-doc-load-file-preview-test");
        let _ = std::fs::create_dir_all(&dir);
        let img_path = dir.join("tiny.png");
        std::fs::write(&img_path, tiny_png(120, 60)).unwrap();
        match load_file_preview(&img_path.to_string_lossy(), 60) {
            LoadedFilePreview::Image(Some(img)) => assert_eq!((img.w, img.h), (60, 30)),
            _ => panic!("expected image"),
        }
        let txt_path = dir.join("note.txt");
        std::fs::write(&txt_path, "hello preview").unwrap();
        match load_file_preview(&txt_path.to_string_lossy(), 60) {
            LoadedFilePreview::Rich(rp) => {
                assert!(rp.doc.is_none());
                assert!(rp.view.text.contains("hello preview"));
            }
            _ => panic!("expected rich preview"),
        }
        let _ = std::fs::remove_file(&img_path);
        let _ = std::fs::remove_file(&txt_path);
        let _ = std::fs::remove_dir(&dir);
    }
}