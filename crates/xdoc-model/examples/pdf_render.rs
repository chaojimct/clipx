//! 命令行验证工具：把 PDF 指定页渲染成 PNG。
//!
//! 用法：
//! ```text
//! cargo run -p xdoc-model --example pdf_render -- input.pdf out.png [page_index] [max_edge]
//! ```
//!
//! `page_index` 从 0 开始，默认 0；`max_edge` 默认 1600。

use std::path::PathBuf;
use std::time::Instant;

use xdoc_model::pdf::{render_page, DEFAULT_MAX_EDGE};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        eprintln!("用法: pdf_render <input.pdf> <out.png> [page_index=0] [max_edge=1600]");
        std::process::exit(2);
    };
    let Some(output) = args.next() else {
        eprintln!("缺少输出 PNG 路径");
        std::process::exit(2);
    };
    let page_index = args
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let max_edge = args
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(DEFAULT_MAX_EDGE);

    let input = PathBuf::from(input);
    let output = PathBuf::from(output);
    let t0 = Instant::now();
    match render_page(&input, page_index, max_edge) {
        Ok(page) => {
            let elapsed = t0.elapsed();
            match page.to_png() {
                Ok(png) => {
                    if let Err(e) = std::fs::write(&output, &png) {
                        eprintln!("写入失败: {e}");
                        std::process::exit(1);
                    }
                    println!(
                        "已渲染第 {}/{} 页 -> {}x{}，PNG {} 字节，耗时 {} ms",
                        page.page_index + 1,
                        page.page_count,
                        page.width,
                        page.height,
                        png.len(),
                        elapsed.as_millis()
                    );
                }
                Err(e) => {
                    eprintln!("PNG 编码失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("PDF 渲染失败: {e}");
            std::process::exit(1);
        }
    }
}