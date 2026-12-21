//! 最小可运行示例：用 xdoc-gpui 打开一个 docx 并渲染。
//!
//! ```text
//! cargo run -p xdoc-gpui --example docx_view -- D:\docs\报告.docx
//! ```
//!
//! 只依赖 `xdoc-gpui` + `xdoc-model` + `gpui-kit`，**不依赖 FindX**。
//! 图片用 [`NoImages`]（全部显示占位）；要真正显示图片，实现 [`ImageProvider`] 即可，
//! 参考 FindX 的 `ui::rich_view` 薄壳（异步解码 + 缓存 + 图元栅格化）。

use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use xdoc_gpui::{render_docx, DocTheme, NoImages};
use xdoc_model::docx::DocxDoc;

struct DocView {
    doc: Arc<DocxDoc>,
    theme: DocTheme,
}

impl Render for DocView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // 空的命中区间 = 不高亮；FindX 会传搜索结果给出的字节区间。
        let elements = render_docx(&self.doc, &[], None, &self.theme, &NoImages);
        v_flex()
            .size_full()
            .p(px(24.))
            .gap(px(2.))
            .overflow_y_scrollbar()
            .children(elements)
    }
}

fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("用法: docx_view <file.docx>");
            std::process::exit(2);
        }
    };
    let doc = match xdoc_model::docx::parse(&path) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("解析失败: {e}");
            std::process::exit(1);
        }
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let view = cx.new(|_| DocView {
                doc: doc.clone(),
                theme: DocTheme::default(),
            });
            let bounds = Bounds::centered(None, size(px(900.), px(700.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(420.), px(320.))),
                ..gpui_kit::component::TitleBar::window_options()
            };
            match gpui_kit::open_window(options, cx, move |window, _cx| {
                window.set_window_title("xdoc-gpui · docx");
                view.clone()
            }) {
                Ok(_) => {}
                Err(e) => eprintln!("打开窗口失败: {e:?}"),
            }
            cx.activate(true);
        });
}
