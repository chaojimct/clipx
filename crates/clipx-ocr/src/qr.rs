//! 图片二维码识别（rqrr）：输入 RGBA 像素，返回解码文本与归一化外接框。
//!
//! 预览里只需知道「图里有几个码、内容是什么、大概在哪儿」；解码在主图/空格
//! 预览的后台加载线程执行，不进入 UI 线程。

use rqrr::PreparedImage;

/// 单个二维码命中：文本 + 归一化坐标（相对整图，0-1；由四角外接矩形得出）。
#[derive(Clone, Debug, PartialEq)]
pub struct QrCode {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 从已解码 RGBA 像素识别二维码。空图/无码/解码失败一律返回空 Vec。
pub fn decode_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<QrCode> {
    if w < 8 || h < 8 || rgba.len() < (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return Vec::new();
    }
    // 压到灰度：透明区域按白底合成，避免透明截图里二维码变黑底识别不到。
    let mut luma = Vec::with_capacity((w as usize) * (h as usize));
    for px in rgba.chunks_exact(4).take((w as usize) * (h as usize)) {
        let a = px[3] as u32;
        let r = (px[0] as u32 * a + 255 * (255 - a)) / 255;
        let g = (px[1] as u32 * a + 255 * (255 - a)) / 255;
        let b = (px[2] as u32 * a + 255 * (255 - a)) / 255;
        luma.push(((r * 299 + g * 587 + b * 114) / 1000) as u8);
    }
    decode_luma(w, h, &luma)
}

fn decode_luma(w: u32, h: u32, luma: &[u8]) -> Vec<QrCode> {
    let ww = w as usize;
    let hh = h as usize;
    let mut prepared =
        PreparedImage::prepare_from_greyscale(ww, hh, |x, y| luma[y * ww + x]);
    let grids = prepared.detect_grids();
    let mut out: Vec<QrCode> = Vec::new();
    for grid in grids {
        let Ok((_meta, text)) = grid.decode() else {
            continue;
        };
        let text = text.trim().to_string();
        if text.is_empty() || out.iter().any(|q| q.text == text) {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for p in grid.bounds {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        let x = (x0.max(0) as f32 / w.max(1) as f32).clamp(0.0, 1.0);
        let y = (y0.max(0) as f32 / h.max(1) as f32).clamp(0.0, 1.0);
        let xmax = (x1.max(0) as f32 / w.max(1) as f32).clamp(0.0, 1.0);
        let ymax = (y1.max(0) as f32 / h.max(1) as f32).clamp(0.0, 1.0);
        if xmax <= x || ymax <= y {
            continue;
        }
        out.push(QrCode {
            text,
            x,
            y,
            w: xmax - x,
            h: ymax - y,
        });
    }
    out
}

/// 从 PNG 等已启用格式字节识别（测试/离线路径）。
pub fn decode_bytes(bytes: &[u8]) -> Vec<QrCode> {
    let Ok(img) = image::load_from_memory(bytes) else {
        return Vec::new();
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    decode_rgba(w, h, rgba.as_raw())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_url_qr_with_normalized_box() {
        let codes = decode_bytes(include_bytes!("test_data/qr_url.png"));
        assert_eq!(codes.len(), 1, "应识别出一个二维码");
        assert_eq!(codes[0].text, "https://example.com/clipx?q=1");
        assert!(codes[0].w > 0.5 && codes[0].w <= 1.0, "二维码宽度应占图幅大半: {}", codes[0].w);
        assert!(codes[0].x >= 0.0 && codes[0].x + codes[0].w <= 1.01);
    }

    #[test]
    fn empty_or_tiny_image_returns_empty() {
        assert!(decode_rgba(0, 0, &[]).is_empty());
        assert!(decode_rgba(7, 7, &[255; 7 * 7 * 4]).is_empty());
        assert!(decode_luma(64, 64, &[255; 64 * 64]).is_empty());
    }
}

#[cfg(test)]
mod canvas_tests {
    use super::*;

    #[test]
    fn locates_qr_inside_large_canvas() {
        let t0 = std::time::Instant::now();
        let codes = decode_bytes(include_bytes!("test_data/qr_canvas.png"));
        eprintln!("decode_canvas elapsed {:?}", t0.elapsed());
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text, "https://example.com/clipx?q=1");
        // 600 画布中 396px 码居中：预期 x≈0.17、w≈0.66（容差覆盖外接框/静区差异）。
        assert!(codes[0].x > 0.05 && codes[0].x < 0.30, "x={}", codes[0].x);
        assert!(codes[0].w > 0.50 && codes[0].w < 0.85, "w={}", codes[0].w);
        assert!(codes[0].y > 0.05 && codes[0].y < 0.30, "y={}", codes[0].y);
    }
}
