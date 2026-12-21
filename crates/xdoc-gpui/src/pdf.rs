//! PDF 页面 GPUI 渲染组件（配合 `xdoc-model` 的 `pdf` 模块使用）。
//!
//! 宿主可以二选一：
//! - 自己管理翻页/缩放/缓存，只调用 [`pdf_page_image`] 把 [`PdfPage`] 转成
//!   GPUI `RenderImage`，再按自己的布局贴图；
//! - 直接调用 [`render_pdf_page`]（一次性编码+渲染）或 [`render_pdf_image`]
//!   （复用已缓存的 `RenderImage`，避免每帧重复搬像素）得到标准纸张样式的单页。

use std::sync::Arc;

use gpui_kit::*;
use xdoc_model::pdf::PdfPage;

use crate::DocTheme;

/// 把 [`PdfPage`] 的 RGBA 像素转换为 GPUI `RenderImage`。
///
/// 无效尺寸/像素长度返回 `None`，宿主可据此显示降级占位。
/// 像素转换遵循 GPUI 的 BGRA 内存约定（RGBA→BGRA 交换 R/B，alpha 不变）。
pub fn pdf_page_image(page: &PdfPage) -> Option<Arc<RenderImage>> {
    let (w, h) = (page.width, page.height);
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if w == 0 || h == 0 || page.rgba.len() != expected {
        return None;
    }
    let mut bgra = page.rgba.clone();
    to_gpui_bgra(&mut bgra);
    let buf = image::RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buf)])))
}

/// 原地把 RGBA8 转成 GPUI `RenderImage` 内部约定的 BGRA8。
fn to_gpui_bgra(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// 无效页面的占位块。
fn pdf_placeholder(theme: &DocTheme) -> AnyElement {
    div()
        .w_full()
        .py(px(24.))
        .rounded_sm()
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.surface_raised)
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(theme.text_tertiary)
        .child("PDF 页面无法显示")
        .into_any_element()
}

/// 用已缓存的 `RenderImage` 渲染单页 PDF：按 `max_w` 等比缩放到页面宽度，
/// 白底纸张 + 细边框，适合直接放进可滚动容器。
///
/// `page_w` / `page_h` 是光栅像素尺寸；返回元素高度按宽高比确定，因此父容器
/// 只需负责纵向滚动（页面很高时不会被压扁）。
pub fn render_pdf_image(
    image: Arc<RenderImage>,
    page_w: u32,
    page_h: u32,
    max_w: f32,
    theme: &DocTheme,
) -> AnyElement {
    if page_w == 0 || page_h == 0 || !max_w.is_finite() || max_w <= 1.0 {
        return pdf_placeholder(theme);
    }
    let w = max_w.clamp(120.0, 4096.0);
    let h = (w * page_h as f32 / page_w as f32).max(1.0);
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .w(px(w))
                .h(px(h))
                .rounded(px(3.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.surface_raised)
                .overflow_hidden()
                .child(
                    img(ImageSource::Render(image))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
        )
        .into_any_element()
}

/// 渲染单页 PDF（内部调用 [`pdf_page_image`] + [`render_pdf_image`]）。
///
/// 该便捷入口每次调用都会做一次 RGBA→BGRA 拷贝与 `RenderImage` 构造；虚拟列表
/// 或逐帧重绘的宿主应缓存 `pdf_page_image` 的结果，再调用 [`render_pdf_image`]。
pub fn render_pdf_page(page: &PdfPage, max_w: f32, theme: &DocTheme) -> AnyElement {
    match pdf_page_image(page) {
        Some(image) => render_pdf_image(image, page.width, page.height, max_w, theme),
        None => pdf_placeholder(theme),
    }
}

#[cfg(test)]
mod tests {
    use super::{pdf_page_image, to_gpui_bgra};
    use xdoc_model::pdf::PdfPage;

    fn tiny_page() -> PdfPage {
        PdfPage {
            width: 2,
            height: 1,
            rgba: vec![200, 10, 30, 255, 1, 2, 3, 255],
            page_index: 0,
            page_count: 1,
            page_width_pt: 200.0,
            page_height_pt: 100.0,
        }
    }

    #[test]
    fn converts_rgba_to_bgra_and_builds_render_image() {
        let mut px = vec![200, 10, 30, 255, 1, 2, 3, 0];
        to_gpui_bgra(&mut px);
        assert_eq!(px, vec![30, 10, 200, 255, 3, 2, 1, 0]);
        assert!(pdf_page_image(&tiny_page()).is_some());
    }

    #[test]
    fn rejects_bad_pixel_buffer() {
        let mut page = tiny_page();
        page.rgba.truncate(4);
        assert!(pdf_page_image(&page).is_none());
        page.width = 0;
        assert!(pdf_page_image(&page).is_none());
    }
}