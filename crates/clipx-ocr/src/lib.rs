//! Clipx 侧 OCR 封装：共享引擎（`xdoc-ocr` re-export）+ 单工作线程有界队列。
//!
//! 线程约定（ARCHITECTURE §3）：OCR 工作线程从队列取条目 id → store 懒加载原图
//! → 引擎识别（图片 bytes 用完即弃）→ ocr_text 回填 store → 通知 UI 刷新。
//! 队列有界（64），满则丢弃未入队项（下次启动 backfill 补做），不允许堆积。
//!
//! 引擎（Windows Media OCR / macOS Vision / RapidOCR）、后处理与二维码识别都已抽到
//! 共享库 `xdoc-ocr`；这里保留 `clipx_ocr::*` 的对外路径（re-export）与 Clipx 的
//! 队列/落库状态机。

pub use xdoc_ocr::{
    postprocess, qr, AutoOcrEngine, MediaOcrEngine, OcrDetailed, OcrEngine, OcrEngineMode,
    OcrError, OcrLine, OcrResult, OcrWord,
};
#[cfg(feature = "rapid")]
pub use xdoc_ocr::rapid;

use std::sync::mpsc::{Receiver, SyncSender};

use clipx_store::Store;

/// 队列容量：入队与启动回填共用该上限
pub const QUEUE_BOUND: usize = 64;

/// OCR 队列任务：剪贴板图片条目（原图在库里）或文件条目内的磁盘图片。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OcrJob {
    Entry(i64),
    FileImage { entry_id: i64, path: String },
}

#[derive(Clone)]
pub struct OcrQueue {
    tx: SyncSender<OcrJob>,
}

impl OcrQueue {
    /// 启动 OCR 工作线程。engine_factory 在工作线程上调用一次（WinRT 引擎
    /// 需与线程绑定）；返回 None 表示引擎不可用（如缺语言包），线程空转排空队列。
    pub fn spawn<F, G>(store: Store, engine_factory: F, on_event: G) -> anyhow::Result<OcrQueue>
    where
        F: FnOnce() -> Option<Box<dyn OcrEngine>> + Send + 'static,
        G: Fn() + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::sync_channel::<OcrJob>(QUEUE_BOUND);
        std::thread::Builder::new()
            .name("clipx-ocr".into())
            .spawn(move || worker(rx, store, engine_factory, on_event))
            .map_err(|e| anyhow::anyhow!("启动 OCR 工作线程失败: {e}"))?;
        Ok(OcrQueue { tx })
    }

    /// 入队一个剪贴板图片条目；队列满时丢弃（该条保持未处理状态，下次启动回填）。
    pub fn enqueue(&self, id: i64) {
        let _ = self.tx.try_send(OcrJob::Entry(id));
    }

    pub fn enqueue_many(&self, ids: &[i64]) {
        for id in ids {
            self.enqueue(*id);
        }
    }

    /// 入队文件条目内的一张图片（磁盘路径，worker 处理时再读取）。
    pub fn enqueue_file_image(&self, entry_id: i64, path: &str) {
        let _ = self.tx.try_send(OcrJob::FileImage {
            entry_id,
            path: path.to_string(),
        });
    }

    pub fn enqueue_file_images(&self, entry_id: i64, paths: &[String]) {
        for path in paths {
            self.enqueue_file_image(entry_id, path);
        }
    }
}

fn worker<F, G>(rx: Receiver<OcrJob>, store: Store, engine_factory: F, on_event: G)
where
    F: FnOnce() -> Option<Box<dyn OcrEngine>>,
    G: Fn(),
{
    let Some(mut engine) = engine_factory() else {
        eprintln!("OCR 引擎不可用（缺少语言包？），本次会话跳过 OCR");
        // 排空队列，避免 sender 阻塞；条目保持未处理状态
        while rx.try_recv().is_ok() {}
        return;
    };
    let mut process = |job: OcrJob| {
        match job {
            OcrJob::Entry(id) => {
                // 已完成的跳过（启动回填与新采集可能重复入队）。
                // P1a：state=2 但框为 NULL 的是 v7 前旧行，需补框（一次，回填后收敛）。
                if let Some(o) = store.get_ocr(id) {
                    if o.state == 2 && o.boxes.is_some() {
                        return;
                    }
                }
                store.mark_ocr_pending(id);
                let Some(image) = store.get_image(id) else {
                    // 负载缺失：标记终态，否则自驱回填循环会反复拉到同一批
                    store.mark_ocr_failed(id);
                    return;
                };
                match engine.recognize_lines(&image.blob) {
                    Ok(detailed) => {
                        // 空行存 "[]"（已处理标记，与 NULL=未处理区分）。
                        let boxes_json = serde_json::to_string(&detailed.lines)
                            .unwrap_or_else(|_| "[]".into());
                        store.set_ocr_result(id, detailed.text, boxes_json);
                    }
                    Err(e) => {
                        eprintln!("OCR 识别失败 (id={id}): {e}");
                        store.mark_ocr_failed(id);
                    }
                }
            }
            OcrJob::FileImage { entry_id, path } => {
                if let Some(o) = store.get_file_ocr(entry_id, &path) {
                    if o.state == 2 && o.boxes.is_some() {
                        return;
                    }
                }
                store.mark_file_ocr_pending(entry_id, &path);
                let bytes = match std::fs::metadata(&path) {
                    Ok(meta) if meta.is_file() && meta.len() > 0 && meta.len() <= 96 * 1024 * 1024 => {
                        std::fs::read(&path)
                    }
                    _ => {
                        store.mark_file_ocr_failed(entry_id, &path);
                        return;
                    }
                };
                let Ok(bytes) = bytes else {
                    store.mark_file_ocr_failed(entry_id, &path);
                    return;
                };
                match engine.recognize_lines(&bytes) {
                    Ok(detailed) => {
                        let boxes_json = serde_json::to_string(&detailed.lines)
                            .unwrap_or_else(|_| "[]".into());
                        store.set_file_ocr_result(entry_id, &path, detailed.text, boxes_json);
                    }
                    Err(e) => {
                        eprintln!("文件图片 OCR 失败 (entry={entry_id}, {path}): {e}");
                        store.mark_file_ocr_failed(entry_id, &path);
                    }
                }
            }
        }
        // 即用即释：image（原图 bytes）在循环体作用域结束即释放
        on_event();
    };
    // 启动回填（迁移图片/文件图片的 OCR 补做）：worker 自己批量拉取直到清空。
    // 通道同步排空，避免与新采集条目互相饿死；每条处理后即落终态（2/3），
    // 下一批查询自然收敛，不会重复。
    loop {
        let mut did_any = false;
        while let Ok(job) = rx.try_recv() {
            process(job);
            did_any = true;
        }
        let batch = store.list_ocr_backfill(QUEUE_BOUND as i64);
        for id in batch {
            process(OcrJob::Entry(id));
            did_any = true;
        }
        let file_batch = store.list_file_ocr_backfill(QUEUE_BOUND as i64);
        for (entry_id, path) in file_batch {
            process(OcrJob::FileImage { entry_id, path });
            did_any = true;
        }
        if !did_any {
            break;
        }
    }
    while let Ok(job) = rx.recv() {
        process(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipx_core::NewEntry;
    use clipx_store::{InsertOutcome, StoreLimits};

    struct MockEngine {
        reply: String,
    }

    impl OcrEngine for MockEngine {
        fn recognize_png(&mut self, _png: &[u8]) -> OcrResult<String> {
            Ok(self.reply.clone())
        }
    }

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::new(w, h);
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn queue_runs_ocr_and_stores_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("clipx.db"), StoreLimits::default()).unwrap();
        let outcome = store
            .insert(NewEntry::from_image(
                tiny_png(20, 20),
                20,
                20,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let queue = OcrQueue::spawn(
            store.clone(),
            || {
                Some(Box::new(MockEngine {
                    reply: "你好 世界".into(),
                }))
            },
            move || {
                let _ = done_tx.send(());
            },
        )
        .unwrap();

        queue.enqueue(id);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("OCR 未在限时内完成");

        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.text.as_deref(), Some("你好 世界"));
        // Mock 只实现 recognize_png：默认 recognize_lines 给空行，落 "[]" 标记
        assert_eq!(ocr.boxes.as_deref(), Some("[]"));
        assert!(store.list_ocr_backfill(100).is_empty());

        // 重复入队已完成条目：worker 直接跳过，不再回调
        let (done_tx2, done_rx2) = std::sync::mpsc::channel::<()>();
        let _ = done_tx2;
        drop(done_rx2);
        queue.enqueue(id);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(store.get_ocr(id).unwrap().state, 2);
    }

    #[test]
    fn queue_runs_ocr_for_file_image_paths() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("photo.png");
        std::fs::write(&img, tiny_png(8, 8)).unwrap();
        let path = img.to_string_lossy().to_string();
        let store = Store::open(&dir.path().join("clipx.db"), StoreLimits::default()).unwrap();
        let outcome = store.insert(NewEntry::from_files(vec![path.clone()])).unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let queue = OcrQueue::spawn(
            store.clone(),
            || {
                Some(Box::new(MockEngine {
                    reply: "文件图片 OCR".into(),
                }))
            },
            move || {
                let _ = done_tx.send(());
            },
        )
        .unwrap();
        queue.enqueue_file_image(id, &path);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("文件图片 OCR 未在限时内完成");
        let ocr = store.get_file_ocr(id, &path).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.text.as_deref(), Some("文件图片 OCR"));
        assert_eq!(ocr.boxes.as_deref(), Some("[]"));
        assert!(store.list_file_ocr_backfill(100).is_empty());
    }

    /// 带框引擎：worker 把行框 JSON 落库（P1a 链路）。
    struct MockLinesEngine;

    impl OcrEngine for MockLinesEngine {
        fn recognize_png(&mut self, _png: &[u8]) -> OcrResult<String> {
            Ok("ab".into())
        }

        fn recognize_lines(&mut self, _png: &[u8]) -> OcrResult<OcrDetailed> {
            Ok(OcrDetailed {
                text: "ab".into(),
                lines: vec![OcrLine {
                    text: "ab".into(),
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 0.5,
                    words: vec![
                        OcrWord {
                            text: "a".into(),
                            x: 0.0,
                            y: 0.0,
                            w: 0.5,
                            h: 0.5,
                        },
                        OcrWord {
                            text: "b".into(),
                            x: 0.5,
                            y: 0.0,
                            w: 0.5,
                            h: 0.5,
                        },
                    ],
                }],
            })
        }
    }

    #[test]
    fn queue_stores_ocr_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("clipx.db"), StoreLimits::default()).unwrap();
        let outcome = store
            .insert(NewEntry::from_image(
                tiny_png(20, 20),
                20,
                20,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let queue = OcrQueue::spawn(store.clone(), || Some(Box::new(MockLinesEngine)), move || {
            let _ = done_tx.send(());
        })
        .unwrap();

        queue.enqueue(id);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("OCR 未在限时内完成");

        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.text.as_deref(), Some("ab"));
        let boxes = ocr.boxes.unwrap_or_default();
        assert!(boxes.contains("\"text\":\"ab\""), "{boxes}");
        assert!(boxes.contains("\"words\""), "{boxes}");
        assert!(store.list_ocr_backfill(100).is_empty());
    }
}
