//! macOS 剪贴板采集：无系统事件 API，clipboard-rs watcher 内部轮询
//! `NSPasteboard.changeCount`（500ms，ADR-002；Maccy/PasteBar 同法）。
//!
//! 采集次序对齐 Windows 版：文件 > 富文本 > 纯文本 > 图片。
//! mac 无 CF_HDROP 概念，文件列表走 `public.file-url`（clipboard-rs get_files）。

use std::sync::mpsc::Sender;
use std::time::Duration;

use clipboard_rs::common::RustImage;
use clipboard_rs::{
    Clipboard, ClipboardHandler, ClipboardContext, ClipboardWatcher, ClipboardWatcherContext,
    ContentFormat,
};
use clipx_core::event::ClipEvent;
use clipx_core::{now_ms, ClipboardGate};

/// 单图 PNG 体积上限（顶层原子量热更新）。
fn max_image_bytes() -> usize {
    super::MAX_IMAGE_BYTES.load(std::sync::atomic::Ordering::SeqCst)
}

pub struct Forwarder {
    reader: ClipboardContext,
    tx: Sender<ClipEvent>,
    gate: ClipboardGate,
}

/// 剪贴板格式里带「敏感 / 瞬态」标记（nspasteboard.org 约定）：密码管理器复制密码时
/// 会附带 `org.nspasteboard.ConcealedType`，1Password 另有私有类型；这些内容永不入库，
/// 与 Windows 的 `ExcludeClipboardContentFromMonitorProcessing` 格式门同义。
/// `TransientType`（临时内容，如验证码填充）同样跳过。纯逻辑，便于单测。
pub fn formats_mark_sensitive(formats: &[String]) -> bool {
    formats.iter().any(|f| {
        let f = f.to_ascii_lowercase();
        f == "org.nspasteboard.concealedtype"
            || f == "org.nspasteboard.transienttype"
            || f == "com.agilebits.onepassword"
            || f.starts_with("com.agilebits.onepassword.")
    })
}

impl ClipboardHandler for Forwarder {
    fn on_clipboard_change(&mut self) {
        if self.gate.should_suppress(now_ms()) {
            return;
        }
        // 格式门：被来源应用标记为敏感/瞬态的内容直接丢弃（取不到格式则放行，不影响采集）。
        if let Ok(formats) = self.reader.available_formats() {
            if formats_mark_sensitive(&formats) {
                return;
            }
        }
        // 文件：Finder 拷贝文件产生 public.file-url
        if let Ok(files) = self.reader.get_files() {
            if !files.is_empty() {
                // 截图工具（PixPin 等）会同时放「临时图片文件 + 位图数据」。这类按图片采集，
                // 才会自动 OCR、粘贴出来也是图片（对齐 Windows 的截图行为）。
                // Finder 拷贝的图片文件没有同尺寸位图数据，仍按文件采集。
                if self.is_screenshot_file(&files) {
                    self.read_image();
                    return;
                }
                let _ = self.tx.send(ClipEvent::Files(files));
                return;
            }
        }
        // 富文本：mac 剪贴板 HTML 直接是 text/html（无 Windows 注册格式）
        let text = self.reader.get_text().unwrap_or_default();
        let html = self.reader.get_html().unwrap_or_default();
        if !html.is_empty() && !text.is_empty() {
            let _ = self.tx.send(ClipEvent::RichText { text, html });
            return;
        }
        if !text.is_empty() {
            let _ = self.tx.send(ClipEvent::Text(text));
            return;
        }
        if self.reader.has(ContentFormat::Image) {
            self.read_image();
        }
    }
}

impl Forwarder {
    /// 单个图片文件，且剪贴板里的位图与文件同尺寸 → 视为截图（而不是用户拷贝的文件）。
    fn is_screenshot_file(&self, files: &[String]) -> bool {
        let [path] = files else {
            return false;
        };
        if !clipx_core::path_looks_like_image(path) || !self.reader.has(ContentFormat::Image) {
            return false;
        }
        let Some((fw, fh)) = clipx_core::image_file_dimensions(path) else {
            return false;
        };
        let Ok(img) = self.reader.get_image() else {
            return false;
        };
        if img.is_empty() {
            return false;
        }
        let (w, h) = img.get_size();
        w == fw && h == fh
    }

    /// 图片解码走 clipboard-rs（NSPasteboard TIFF/PNG 多格式），
    /// 缩略图 + 预览 JPEG 从已解码位图压出（与 Windows 相同管线）。
    fn read_image(&self) {
        let Ok(img) = self.reader.get_image() else {
            return;
        };
        if img.is_empty() {
            return;
        }
        let (w, h) = img.get_size();
        let Ok(png) = img.to_png() else {
            return;
        };
        let bytes = png.get_bytes().to_vec();
        drop(img);
        if bytes.is_empty() || bytes.len() > max_image_bytes() {
            return;
        }
        // 列表小缩略图用无损 PNG；大图预览回源缩放，不预压有损 JPEG。
        let (thumb, thumb_w, thumb_h) = clipx_core::make_thumbnail(&bytes);
        let _ = self.tx.send(ClipEvent::Image {
            blob: bytes,
            width: w,
            height: h,
            mime: "image/png".into(),
            thumb,
            thumb_w,
            thumb_h,
        });
    }
}

pub fn spawn(tx: Sender<ClipEvent>, gate: ClipboardGate) -> anyhow::Result<()> {
    let reader = ClipboardContext::new().map_err(|e| anyhow::anyhow!("ClipboardContext: {e}"))?;
    let mut watcher = ClipboardWatcherContext::new()
        .map_err(|e| anyhow::anyhow!("ClipboardWatcherContext: {e}"))?;
    watcher.add_handler(Forwarder { reader, tx, gate });
    std::thread::Builder::new()
        .name("clipx-monitor".into())
        .spawn(move || {
            watcher.start_watch();
        })
        .map_err(|e| anyhow::anyhow!("启动监听线程: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::formats_mark_sensitive;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn concealed_and_transient_are_sensitive() {
        assert!(formats_mark_sensitive(&v(&[
            "public.utf8-plain-text",
            "org.nspasteboard.ConcealedType"
        ])));
        assert!(formats_mark_sensitive(&v(&["org.nspasteboard.TransientType"])));
        assert!(formats_mark_sensitive(&v(&["com.agilebits.onepassword"])));
    }

    #[test]
    fn ordinary_formats_pass() {
        assert!(!formats_mark_sensitive(&v(&[])));
        assert!(!formats_mark_sensitive(&v(&[
            "public.utf8-plain-text",
            "public.html",
            "org.nspasteboard.AutoGeneratedType",
            "org.nspasteboard.source"
        ])));
    }
}
