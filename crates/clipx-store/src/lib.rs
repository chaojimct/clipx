use anyhow::{anyhow, bail, Result};
use clipx_core::{now_ms, EntryKind, EntryMeta, NewEntry, Payload};
use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension, Transaction};
use std::path::Path;
use std::sync::mpsc;
use std::thread;

pub mod wpf;

const SCHEMA_VERSION: i64 = 13;

const SCHEMA_SQL: &str = r#"
CREATE TABLE entries (
    id           INTEGER PRIMARY KEY,
    kind         INTEGER NOT NULL,
    preview      TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    pinned       INTEGER NOT NULL DEFAULT 0,
    ocr_state    INTEGER NOT NULL DEFAULT 0,
    created_ms   INTEGER NOT NULL,
    source_app   TEXT NOT NULL DEFAULT '',
    use_count    INTEGER NOT NULL DEFAULT 0,
    last_used_ms INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX idx_entries_hash ON entries(content_hash);
CREATE INDEX idx_entries_order ON entries(pinned DESC, created_ms DESC);
-- 融合排序预排（v10）：pinned/use/created，与 handle_search 的 ORDER BY 对齐，
-- 使规划器走索引顺序扫描 + LIMIT 早停，避免全量 filesort。
CREATE INDEX idx_entries_fusion ON entries(pinned DESC, use_count DESC, created_ms DESC);
-- 时间序 keyset 翻页（v12）：把 id 补进索引尾部，使
-- `pinned DESC, created_ms DESC, id DESC` 的游标查找与排序完全走索引顺序，
-- 深页不再靠扫描+临时排序（idx_entries_order 缺 id，同毫秒多行时会退化）。
CREATE INDEX idx_entries_time_id ON entries(pinned DESC, created_ms DESC, id DESC);

CREATE TABLE payloads (
    entry_id        INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    full_text       TEXT,
    html            TEXT,
    image_blob      BLOB,
    image_w         INTEGER,
    image_h         INTEGER,
    image_mime      TEXT,
    thumb_blob      BLOB,
    thumb_w         INTEGER,
    thumb_h         INTEGER,
    file_paths_json TEXT,
    pinyin_blob     TEXT,
    ocr_text        TEXT,
    ocr_boxes       TEXT
);

-- 拼音走 payloads.pinyin_blob + LIKE 子串（对齐 WPF Contains 语义），
-- FTS 仅承担英文/数字词前缀匹配
CREATE VIRTUAL TABLE entries_fts USING fts5(
    entry_id UNINDEXED,
    text,
    ocr
);

-- v13：文件条目内的图片逐文件 OCR（一个 Files 条目可含多张图，各自独立状态/行框）。
CREATE TABLE file_ocr (
    entry_id   INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    state      INTEGER NOT NULL DEFAULT 0,
    text       TEXT,
    boxes      TEXT,
    updated_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (entry_id, path)
);
CREATE INDEX idx_file_ocr_state ON file_ocr(state, entry_id);
"#;

/// 检索窄表（v8）：只放 entry_id + pinyin_blob。
///
/// 为什么不直接 `payloads.pinyin_blob LIKE`：payloads 与 image_blob 同表
/// （本机实测 63MB / 7228 条），`LIKE '%词%'` 是全表扫 —— 每行都要跨溢出页取记录，
/// 实测 73~95ms，且随图片条目增多线性劣化。把同一份字符串放进只含两列的窄表后，
/// 同样的扫描只要 2~3ms（同机同数据实测）。
///
/// 写入方**不需要改**：payloads 上挂了三个触发器自动同步，迁移回填与后续新写入都覆盖。
const SEARCH_TABLE_SQL: &str = r#"
CREATE TABLE payload_search (
    entry_id    INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    pinyin_blob TEXT
);
CREATE TRIGGER payloads_search_ai AFTER INSERT ON payloads BEGIN
    INSERT OR REPLACE INTO payload_search (entry_id, pinyin_blob)
        VALUES (new.entry_id, new.pinyin_blob);
END;
CREATE TRIGGER payloads_search_au AFTER UPDATE OF pinyin_blob ON payloads BEGIN
    INSERT OR REPLACE INTO payload_search (entry_id, pinyin_blob)
        VALUES (new.entry_id, new.pinyin_blob);
END;
CREATE TRIGGER payloads_search_ad AFTER DELETE ON payloads BEGIN
    DELETE FROM payload_search WHERE entry_id = old.entry_id;
END;
"#;

/// 库容上限：总条数与图片条数各自独立（WPF 版 MaxItems / MaxImageItems 语义）
#[derive(Debug, Clone, Copy)]
pub struct StoreLimits {
    pub max_items: i64,
    pub max_image_items: i64,
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self {
            max_items: 2000,
            max_image_items: 150,
        }
    }
}

/// 图片条目缩略图（列表展示用，原图 blob 不出库）
#[derive(Debug, Clone)]
pub struct ThumbRow {
    pub blob: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// 图片条目原图（粘贴/预览按需加载，用完即弃）
#[derive(Debug, Clone)]
pub struct ImageRow {
    pub blob: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub mime: String,
}

/// OCR 状态、文本与行框（预览展示用；boxes 为行框 JSON，PreviewData 解析）
#[derive(Debug, Clone)]
pub struct OcrRow {
    pub state: i64,
    pub text: Option<String>,
    pub boxes: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted(i64),
    Bumped(i64),
}

enum Cmd {
    Insert {
        entry: NewEntry,
        reply: mpsc::Sender<Result<InsertOutcome>>,
    },
    ListRecent {
        limit: i64,
        reply: mpsc::Sender<Vec<EntryMeta>>,
    },
    ListPage {
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<String>,
        cursor: Option<String>,
        reply: mpsc::Sender<ListPage>,
    },
    /// 时间序分页，但按绝对行号随机取（滚动条拖动跳转）。
    ListPageAt {
        offset: i64,
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<String>,
        reply: mpsc::Sender<ListPage>,
    },
    /// 向上补页：取严格排在游标**之前**（DESC 序更靠前）的一页。
    ListPageBefore {
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<String>,
        cursor: Option<String>,
        reply: mpsc::Sender<ListPage>,
    },
    /// 满足过滤条件的总行数 / 置顶数（滚动条总高度、页头计数）。
    ListCount {
        kind: Option<EntryKind>,
        source: Option<String>,
        reply: mpsc::Sender<ListCounts>,
    },
    ListThumbs {
        limit: i64,
        reply: mpsc::Sender<Vec<(i64, ThumbRow)>>,
    },
    BackfillFileThumbs {
        limit: i64,
        reply: mpsc::Sender<Vec<(i64, ThumbRow)>>,
    },
    Search {
        query: String,
        kind: Option<EntryKind>,
        source: Option<String>,
        deep: bool,
        limit: i64,
        reply: mpsc::Sender<Vec<EntryMeta>>,
    },
    SearchInline {
        query: String,
        limit: i64,
        mode: String,
        reply: mpsc::Sender<Vec<EntryMeta>>,
    },
    UpdateText {
        id: i64,
        text: String,
        reply: mpsc::Sender<Result<bool>>,
    },
    ListSources {
        reply: mpsc::Sender<Vec<String>>,
    },
    ExportJson {
        path: String,
        reply: mpsc::Sender<Result<usize>>,
    },
    ImportJson {
        path: String,
        reply: mpsc::Sender<Result<ImportStats>>,
    },
    GetText {
        id: i64,
        reply: mpsc::Sender<Option<String>>,
    },
    GetHtml {
        id: i64,
        reply: mpsc::Sender<Option<String>>,
    },
    GetFiles {
        id: i64,
        reply: mpsc::Sender<Option<Vec<String>>>,
    },
    GetThumb {
        id: i64,
        reply: mpsc::Sender<Option<ThumbRow>>,
    },
    GetMeta {
        id: i64,
        reply: mpsc::Sender<Option<EntryMeta>>,
    },
    GetLatestMeta {
        reply: mpsc::Sender<Option<EntryMeta>>,
    },
    GetImage {
        id: i64,
        reply: mpsc::Sender<Option<ImageRow>>,
    },
    GetOcr {
        id: i64,
        reply: mpsc::Sender<Option<OcrRow>>,
    },
    GetOcrText {
        id: i64,
        reply: mpsc::Sender<Option<String>>,
    },
    MarkOcrPending {
        id: i64,
    },
    MarkOcrFailed {
        id: i64,
    },
    SetOcrText {
        id: i64,
        text: String,
    },
    SetOcrResult {
        id: i64,
        text: String,
        boxes: String,
    },
    ListOcrBackfill {
        limit: i64,
        reply: mpsc::Sender<Vec<i64>>,
    },
    GetFileOcr {
        entry_id: i64,
        path: String,
        reply: mpsc::Sender<Option<OcrRow>>,
    },
    MarkFileOcrPending {
        entry_id: i64,
        path: String,
    },
    MarkFileOcrFailed {
        entry_id: i64,
        path: String,
    },
    SetFileOcrResult {
        entry_id: i64,
        path: String,
        text: String,
        boxes: String,
    },
    ListFileOcrBackfill {
        limit: i64,
        reply: mpsc::Sender<Vec<(i64, String)>>,
    },
    Delete {
        id: i64,
        reply: mpsc::Sender<bool>,
    },
    /// 清空全部历史（WPF 设置页“清空所有历史记录”；快捷短语存 JSON 不受影响）。
    ClearAll {
        reply: mpsc::Sender<usize>,
    },
    /// 清理非固定历史（issue #4：置顶保留；快捷短语存 JSON 不受影响）。
    ClearUnpinned {
        reply: mpsc::Sender<usize>,
    },
    TogglePin {
        id: i64,
        reply: mpsc::Sender<Option<bool>>,
    },
    /// 粘贴触顶（对齐 WPF TouchCopiedTime）：成功粘贴后把条目时间刷新到现在，
    /// 下次列表按序即置顶。快捷短语不在库中，调用方自行跳过。
    /// 附带使用计数（use_count +1、last_used_ms = now），见 `MarkUsed`。
    Touch {
        id: i64,
        reply: mpsc::Sender<bool>,
    },
    /// 仅使用计数（置顶开关关掉时用）：use_count +1、last_used_ms = now，
    /// 不动 created_ms（列表顺序保持原样，freq 照样累积）。
    MarkUsed {
        id: i64,
        reply: mpsc::Sender<bool>,
    },
    ImportBatch {
        rows: Vec<MigrationRow>,
        reply: mpsc::Sender<Result<ImportStats>>,
    },
    Seed {
        count: usize,
        reply: mpsc::Sender<Result<usize>>,
    },
    /// 历史保留期限：清掉 cutoff 之前的条目（含伴生行），返回删除条数。
    EnforceRetention {
        cutoff_ms: i64,
        reply: mpsc::Sender<usize>,
    },
    SetLimits {
        limits: StoreLimits,
    },
}

/// WPF 版迁移源行：条目 + 保留的原时间戳 + 原始 OCR 文本
#[derive(Debug, Clone)]
pub struct MigrationRow {
    pub entry: NewEntry,
    pub created_ms: i64,
    pub ocr_text: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ImportStats {
    pub inserted: usize,
    pub skipped_dup: usize,
}

#[derive(Clone)]
pub struct Store {
    tx: mpsc::Sender<Cmd>,
}

impl Store {
    pub fn open(path: &Path, limits: StoreLimits) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut conn = Connection::open(path)?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL; \
             PRAGMA foreign_keys = ON; \
             PRAGMA temp_store = MEMORY; \
             PRAGMA cache_size = -8000; \
             PRAGMA busy_timeout = 5000;",
        )?;
        migrate(&mut conn)?;

        let (tx, rx) = mpsc::channel::<Cmd>();
        thread::Builder::new()
            .name("clipx-store".into())
            .spawn(move || {
                let mut limits = limits;
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        Cmd::Insert { entry, reply } => {
                            let _ = reply.send(handle_insert(&mut conn, entry, limits));
                        }
                        Cmd::ListRecent { limit, reply } => {
                            let _ = reply.send(handle_list(&conn, limit));
                        }
                        Cmd::ListPage {
                            page_size,
                            kind,
                            source,
                            cursor,
                            reply,
                        } => {
                            let _ = reply.send(handle_list_page(
                                &conn,
                                page_size,
                                kind,
                                source.as_deref(),
                                cursor.as_deref(),
                            ));
                        }
                        Cmd::ListPageAt {
                            offset,
                            page_size,
                            kind,
                            source,
                            reply,
                        } => {
                            let _ = reply.send(handle_list_page_at(
                                &conn,
                                offset,
                                page_size,
                                kind,
                                source.as_deref(),
                            ));
                        }
                        Cmd::ListPageBefore {
                            page_size,
                            kind,
                            source,
                            cursor,
                            reply,
                        } => {
                            let _ = reply.send(handle_list_page_before(
                                &conn,
                                page_size,
                                kind,
                                source.as_deref(),
                                cursor.as_deref(),
                            ));
                        }
                        Cmd::ListCount { kind, source, reply } => {
                            let _ = reply.send(handle_list_count(&conn, kind, source.as_deref()));
                        }
                        Cmd::ListThumbs { limit, reply } => {
                            let _ = reply.send(handle_list_thumbs(&conn, limit));
                        }
                        Cmd::BackfillFileThumbs { limit, reply } => {
                            let _ = reply.send(handle_backfill_file_thumbs(&conn, limit));
                        }
                        Cmd::Search {
                            query,
                            kind,
                            source,
                            deep,
                            limit,
                            reply,
                        } => {
                            let _ = reply.send(handle_search(
                                &conn,
                                &query,
                                kind,
                                source.as_deref(),
                                deep,
                                limit,
                            ));
                        }
                        Cmd::UpdateText { id, text, reply } => {
                            let _ = reply.send(handle_update_text(&mut conn, id, &text));
                        }
                        Cmd::SearchInline {
                            query,
                            limit,
                            mode,
                            reply,
                        } => {
                            let _ = reply.send(handle_search_inline(&conn, &query, limit, &mode));
                        }
                        Cmd::ListSources { reply } => {
                            let _ = reply.send(handle_list_sources(&conn));
                        }
                        Cmd::ExportJson { path, reply } => {
                            let _ = reply.send(handle_export_json(&conn, &path));
                        }
                        Cmd::ImportJson { path, reply } => {
                            let _ = reply.send(handle_import_json(&mut conn, &path, limits));
                        }
                        Cmd::GetText { id, reply } => {
                            let _ = reply.send(handle_get_text(&conn, id));
                        }
                        Cmd::GetHtml { id, reply } => {
                            let _ = reply.send(handle_get_html(&conn, id));
                        }
                        Cmd::GetFiles { id, reply } => {
                            let _ = reply.send(handle_get_files(&conn, id));
                        }
                        Cmd::GetThumb { id, reply } => {
                            let _ = reply.send(handle_get_thumb(&conn, id));
                        }
                        Cmd::GetMeta { id, reply } => {
                            let _ = reply.send(handle_get_meta(&conn, id));
                        }
                        Cmd::GetLatestMeta { reply } => {
                            let _ = reply.send(handle_get_latest_meta(&conn));
                        }
                        Cmd::GetImage { id, reply } => {
                            let _ = reply.send(handle_get_image(&conn, id));
                        }
                        Cmd::GetOcr { id, reply } => {
                            let _ = reply.send(handle_get_ocr(&conn, id));
                        }
                        Cmd::GetOcrText { id, reply } => {
                            let _ = reply.send(handle_get_ocr_text(&conn, id));
                        }
                        Cmd::MarkOcrPending { id } => {
                            let _ = conn.execute(
                                "UPDATE entries SET ocr_state = 1 WHERE id = ?1 AND kind = 1",
                                params![id],
                            );
                        }
                        Cmd::MarkOcrFailed { id } => {
                            // 终态：引擎报错/负载缺失。回填查询只取 (0,1)，避免 worker 自驱循环死转
                            let _ = conn.execute(
                                "UPDATE entries SET ocr_state = 3 WHERE id = ?1 AND kind = 1",
                                params![id],
                            );
                        }
                        Cmd::SetOcrText { id, text } => {
                            let _ = handle_set_ocr_text(&mut conn, id, &text);
                        }
                        Cmd::SetOcrResult { id, text, boxes } => {
                            let _ = handle_set_ocr_result(&mut conn, id, &text, &boxes);
                        }
                        Cmd::ListOcrBackfill { limit, reply } => {
                            let _ = reply.send(handle_ocr_backfill(&conn, limit));
                        }
                        Cmd::GetFileOcr {
                            entry_id,
                            path,
                            reply,
                        } => {
                            let _ = reply.send(handle_get_file_ocr(&conn, entry_id, &path));
                        }
                        Cmd::MarkFileOcrPending { entry_id, path } => {
                            let _ = conn.execute(
                                "UPDATE file_ocr SET state = 1, updated_ms = ?3
                                 WHERE entry_id = ?1 AND path = ?2",
                                params![entry_id, path, clipx_core::now_ms()],
                            );
                        }
                        Cmd::MarkFileOcrFailed { entry_id, path } => {
                            let _ = conn.execute(
                                "UPDATE file_ocr SET state = 3, updated_ms = ?3
                                 WHERE entry_id = ?1 AND path = ?2",
                                params![entry_id, path, clipx_core::now_ms()],
                            );
                        }
                        Cmd::SetFileOcrResult {
                            entry_id,
                            path,
                            text,
                            boxes,
                        } => {
                            let _ =
                                handle_set_file_ocr_result(&mut conn, entry_id, &path, &text, &boxes);
                        }
                        Cmd::ListFileOcrBackfill { limit, reply } => {
                            let _ = reply.send(handle_file_ocr_backfill(&conn, limit));
                        }
                        Cmd::Delete { id, reply } => {
                            let _ = reply.send(handle_delete(&mut conn, id));
                        }
                        Cmd::ClearAll { reply } => {
                            let _ = reply.send(handle_clear_all(&mut conn));
                        }
                        Cmd::ClearUnpinned { reply } => {
                            let _ = reply.send(handle_clear_unpinned(&mut conn));
                        }
                        Cmd::TogglePin { id, reply } => {
                            let _ = reply.send(handle_toggle_pin(&conn, id));
                        }
                        Cmd::Touch { id, reply } => {
                            let _ = reply.send(handle_touch(&conn, id, true));
                        }
                        Cmd::MarkUsed { id, reply } => {
                            let _ = reply.send(handle_touch(&conn, id, false));
                        }
                        Cmd::ImportBatch { rows, reply } => {
                            let _ = reply.send(handle_import_batch(&mut conn, rows, limits));
                        }
                        Cmd::Seed { count, reply } => {
                            let _ = reply.send(handle_seed(&mut conn, count, limits));
                        }
                        Cmd::EnforceRetention { cutoff_ms, reply } => {
                            let _ = reply.send(handle_enforce_retention(&conn, cutoff_ms));
                        }
                        Cmd::SetLimits { limits: next } => {
                            limits = next;
                        }
                    }
                }
            })?;
        Ok(Store { tx })
    }

    /// 历史保留期限：清掉 `cutoff_ms` 之前的条目（含 FTS/payload 伴生行；
    /// payload_search 走外键级联）。days <= 0 即不限制，直接返回 0。
    /// 只在启动时调一次（`main.rs`），行为可预期，不搞后台定时。
    pub fn enforce_retention(&self, days: i64) -> usize {
        if days <= 0 {
            return 0;
        }
        let cutoff_ms = now_ms().saturating_sub((days as u64).saturating_mul(86_400_000) as i64);
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::EnforceRetention { cutoff_ms, reply })
            .is_err()
        {
            return 0;
        }
        rx.recv().unwrap_or(0)
    }

    pub fn set_limits(&self, limits: StoreLimits) {
        let _ = self.tx.send(Cmd::SetLimits { limits });
    }

    pub fn insert(&self, entry: NewEntry) -> Result<InsertOutcome> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::Insert { entry, reply })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }

    pub fn list_recent(&self, limit: i64) -> Vec<EntryMeta> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ListRecent { limit, reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// 时间序 keyset 分页：首页传 `cursor=None`，之后回传上一页的 `next_cursor`。
    /// 过滤口径与空查询搜索一致；供无限滚动/增量加载使用，避免一次性载入全部历史。
    pub fn list_page(
        &self,
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<&str>,
        cursor: Option<&str>,
    ) -> ListPage {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::ListPage {
                page_size,
                kind,
                source: source.map(String::from),
                cursor: cursor.map(String::from),
                reply,
            })
            .is_err()
        {
            return ListPage::default();
        }
        rx.recv().unwrap_or_default()
    }

    /// 按绝对行号随机取一页（滚动条拖动跳转用）。
    ///
    /// 走 `LIMIT ? OFFSET ?`，代价随 offset 线性增长但只扫索引：10 万行实测
    /// offset 1e4 ≈ 1.9ms / 5e4 ≈ 11.7ms / 9.9e4 ≈ 22ms；数千行量级 < 1ms。
    /// 只用于「跳到某处」，连续翻页仍走 [`Store::list_page`] 的 keyset。
    pub fn list_page_at(
        &self,
        offset: i64,
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<&str>,
    ) -> ListPage {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::ListPageAt {
                offset,
                page_size,
                kind,
                source: source.map(String::from),
                reply,
            })
            .is_err()
        {
            return ListPage::default();
        }
        rx.recv().unwrap_or_default()
    }

    /// 向上补页：取严格排在 `cursor` 前面的一页（返回顺序仍是 DESC，可直接插到
    /// 已加载窗口头部）。`has_more` 表示上面还有更早的行。
    pub fn list_page_before(
        &self,
        page_size: i64,
        kind: Option<EntryKind>,
        source: Option<&str>,
        cursor: Option<&str>,
    ) -> ListPage {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::ListPageBefore {
                page_size,
                kind,
                source: source.map(String::from),
                cursor: cursor.map(String::from),
                reply,
            })
            .is_err()
        {
            return ListPage::default();
        }
        rx.recv().unwrap_or_default()
    }

    /// 满足同一过滤口径的行数 + 置顶数（`kind`/`source` 语义与 [`Store::list_page`] 相同）。
    pub fn list_count(&self, kind: Option<EntryKind>, source: Option<&str>) -> ListCounts {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::ListCount {
                kind,
                source: source.map(String::from),
                reply,
            })
            .is_err()
        {
            return ListCounts::default();
        }
        rx.recv().unwrap_or_default()
    }

    /// 批量取缩略图（(entry_id, ThumbRow)）：列表刷新一次往返，
    /// 避免逐条 get_thumb 的 N 次 channel roundtrip。
    pub fn list_thumbs(&self, limit: i64) -> Vec<(i64, ThumbRow)> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ListThumbs { limit, reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// 给历史里还没缩略图的文件条目补 64px 图（一次最多 `limit` 条）。
    pub fn backfill_file_thumbs(&self, limit: i64) -> Vec<(i64, ThumbRow)> {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::BackfillFileThumbs { limit, reply })
            .is_err()
        {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// 空查询等价于按 kind 过滤的最近列表；非空查询 = LIKE 包含 + FTS 拼音前缀。
    pub fn search(&self, query: &str, kind: Option<EntryKind>, limit: i64) -> Vec<EntryMeta> {
        self.search_ex(query, kind, None, false, limit)
    }

    /// 深搜扫 full_text/OCR；`source` 非空则只看来自该进程。
    pub fn search_ex(
        &self,
        query: &str,
        kind: Option<EntryKind>,
        source: Option<&str>,
        deep: bool,
        limit: i64,
    ) -> Vec<EntryMeta> {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::Search {
                query: query.to_string(),
                kind,
                source: source.map(|s| s.to_string()),
                deep,
                limit,
                reply,
            })
            .is_err()
        {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// 编辑文本条目：改 preview / hash / FTS，保留 id。非文本或哈希冲突返回 Ok(false)。
    pub fn update_text(&self, id: i64, text: String) -> Result<bool> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::UpdateText { id, text, reply })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }

    /// Inline 补全检索：只看文本/富文本。`mode`：`prefix` 仅原文前缀；
/// `smart` / `contains` 走原文 + 拼音 + 全文宽召回（返回上限放大，交由调用方排序）。
pub fn search_inline(&self, query: &str, limit: i64, mode: &str) -> Vec<EntryMeta> {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::SearchInline {
                query: query.to_string(),
                limit,
                mode: mode.to_string(),
                reply,
            })
            .is_err()
        {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    pub fn list_sources(&self) -> Vec<String> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ListSources { reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    pub fn export_json(&self, path: &Path) -> Result<usize> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::ExportJson {
                path: path.to_string_lossy().into_owned(),
                reply,
            })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }

    pub fn import_json(&self, path: &Path) -> Result<ImportStats> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::ImportJson {
                path: path.to_string_lossy().into_owned(),
                reply,
            })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }

    pub fn get_text(&self, id: i64) -> Option<String> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetText { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn get_html(&self, id: i64) -> Option<String> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetHtml { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn get_files(&self, id: i64) -> Option<Vec<String>> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetFiles { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    /// 置顶/取消置顶：返回翻转后的新状态（条目不存在 → None）
    pub fn toggle_pin(&self, id: i64) -> Option<bool> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::TogglePin { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    /// 粘贴触顶：刷新条目时间为现在（不存在 → false）。
    pub fn touch(&self, id: i64) -> bool {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::Touch { id, reply }).is_err() {
            return false;
        }
        rx.recv().unwrap_or(false)
    }

    /// 仅记一次使用（置顶开关关掉时的粘贴/确认也走这里）：
    /// use_count +1、last_used_ms = now，不动 created_ms。
    pub fn mark_used(&self, id: i64) -> bool {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::MarkUsed { id, reply }).is_err() {
            return false;
        }
        rx.recv().unwrap_or(false)
    }

    /// WPF 版历史批量导入：单事务去重插入（已存在的 content_hash 跳过），
    /// 图片直接写缩略图与 OCR 文本，最后统一裁剪容量。老库时间戳保留。
    pub fn import_batch(&self, rows: Vec<MigrationRow>) -> Result<ImportStats> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::ImportBatch { rows, reply })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }

    pub fn get_thumb(&self, id: i64) -> Option<ThumbRow> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetThumb { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    /// 按主键取单条元数据（悬浮队列环、外部 ID 定位用），避免为一条记录再扫全表。
    pub fn get_meta(&self, id: i64) -> Option<EntryMeta> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetMeta { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    /// 最新创建的一条（不受置顶排序影响；悬浮环普通模式「最新一条」用）。
    pub fn get_latest_meta(&self) -> Option<EntryMeta> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetLatestMeta { reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn get_image(&self, id: i64) -> Option<ImageRow> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetImage { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn get_ocr(&self, id: i64) -> Option<OcrRow> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetOcr { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    /// 条目已聚合的 OCR 文本（图片条目 = 原图 OCR；文件条目 = 各图片 OCR 聚合）。
    pub fn get_ocr_text(&self, id: i64) -> Option<String> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::GetOcrText { id, reply }).is_err() {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn mark_ocr_pending(&self, id: i64) {
        let _ = self.tx.send(Cmd::MarkOcrPending { id });
    }

    pub fn mark_ocr_failed(&self, id: i64) {
        let _ = self.tx.send(Cmd::MarkOcrFailed { id });
    }

    pub fn set_ocr_text(&self, id: i64, text: String) {
        let _ = self.tx.send(Cmd::SetOcrText { id, text });
    }

    /// OCR 完成（含行框 JSON；空串表示无框，不占空间）。
    pub fn set_ocr_result(&self, id: i64, text: String, boxes: String) {
        let _ = self.tx.send(Cmd::SetOcrResult { id, text, boxes });
    }

    /// 待 OCR 回填的图片条目（未处理或上次中断在队列中的）
    pub fn list_ocr_backfill(&self, limit: i64) -> Vec<i64> {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ListOcrBackfill { limit, reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// 文件条目内指定图片的 OCR 状态/文本/行框。
    pub fn get_file_ocr(&self, entry_id: i64, path: &str) -> Option<OcrRow> {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::GetFileOcr {
                entry_id,
                path: path.to_string(),
                reply,
            })
            .is_err()
        {
            return None;
        }
        rx.recv().unwrap_or(None)
    }

    pub fn mark_file_ocr_pending(&self, entry_id: i64, path: &str) {
        let _ = self.tx.send(Cmd::MarkFileOcrPending {
            entry_id,
            path: path.to_string(),
        });
    }

    pub fn mark_file_ocr_failed(&self, entry_id: i64, path: &str) {
        let _ = self.tx.send(Cmd::MarkFileOcrFailed {
            entry_id,
            path: path.to_string(),
        });
    }

    pub fn set_file_ocr_result(&self, entry_id: i64, path: &str, text: String, boxes: String) {
        let _ = self.tx.send(Cmd::SetFileOcrResult {
            entry_id,
            path: path.to_string(),
            text,
            boxes,
        });
    }

    /// 待 OCR 回填的文件图片（未处理或上次中断在队列中的）。
    pub fn list_file_ocr_backfill(&self, limit: i64) -> Vec<(i64, String)> {
        let (reply, rx) = mpsc::channel();
        if self
            .tx
            .send(Cmd::ListFileOcrBackfill { limit, reply })
            .is_err()
        {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    pub fn delete(&self, id: i64) -> bool {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::Delete { id, reply }).is_err() {
            return false;
        }
        rx.recv().unwrap_or(false)
    }

    /// 清空全部历史（含置顶），返回删除条数。
    pub fn clear_all(&self) -> usize {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ClearAll { reply }).is_err() {
            return 0;
        }
        rx.recv().unwrap_or(0)
    }

    /// 清理非固定历史（置顶保留），返回删除条数。
    pub fn clear_unpinned(&self) -> usize {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Cmd::ClearUnpinned { reply }).is_err() {
            return 0;
        }
        rx.recv().unwrap_or(0)
    }

    pub fn seed(&self, count: usize) -> Result<usize> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::Seed { count, reply })
            .map_err(|_| anyhow!("store 线程已退出"))?;
        rx.recv().map_err(|_| anyhow!("store 线程已退出"))?
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    if version > SCHEMA_VERSION {
        bail!("数据库 schema 版本 {version} 高于本程序支持的 {SCHEMA_VERSION}");
    }
    if version == 0 {
        conn.execute_batch(SCHEMA_SQL)?;
        conn.execute_batch(SEARCH_TABLE_SQL)?;
    } else {
        // v1/v2 → v3：补 pinyin_blob 列并重建 FTS（结构变更），再从 full_text 回填
        let has_blob: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'pinyin_blob'",
            [],
            |r| r.get(0),
        )?;
        if has_blob == 0 {
            conn.execute("ALTER TABLE payloads ADD COLUMN pinyin_blob TEXT", [])?;
        }
        // v3 → v4：补 ocr_text 列
        let has_ocr: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'ocr_text'",
            [],
            |r| r.get(0),
        )?;
        if has_ocr == 0 {
            conn.execute("ALTER TABLE payloads ADD COLUMN ocr_text TEXT", [])?;
        }
        // v4 → v5：补 html 列（富文本格式，M3）
        let has_html: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'html'",
            [],
            |r| r.get(0),
        )?;
        if has_html == 0 {
            conn.execute("ALTER TABLE payloads ADD COLUMN html TEXT", [])?;
        }
        // v5 → v6：来源应用
        let has_src: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'source_app'",
            [],
            |r| r.get(0),
        )?;
        if has_src == 0 {
            conn.execute(
                "ALTER TABLE entries ADD COLUMN source_app TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        // v6 → v7：OCR 行框 JSON（P1a；旧行保持 NULL，预览降级为全文）
        let has_boxes: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'ocr_boxes'",
            [],
            |r| r.get(0),
        )?;
        if has_boxes == 0 {
            conn.execute("ALTER TABLE payloads ADD COLUMN ocr_boxes TEXT", [])?;
        }
        // v7 → v8：检索窄表。先建表与触发器，再一次性回填 —— 回填写的是
        // payload_search 自身，不会反过来触发 payloads 上的触发器，故不会写两遍。
        let has_search: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'payload_search'",
            [],
            |r| r.get(0),
        )?;
        if has_search == 0 {
            conn.execute_batch(SEARCH_TABLE_SQL)?;
            conn.execute(
                "INSERT INTO payload_search (entry_id, pinyin_blob)
                 SELECT entry_id, pinyin_blob FROM payloads",
                [],
            )?;
        }
        // v8 → v9：常用计数（Inline 补全排序用）。触顶时 +1，默认 0。
        let has_use: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'use_count'",
            [],
            |r| r.get(0),
        )?;
        if has_use == 0 {
            conn.execute(
                "ALTER TABLE entries ADD COLUMN use_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        // v9 → v10：上次使用时间（融合排序的 recency 段）。
        // 回填 = created_ms：旧语义下每次 Touch 都重写 created_ms，所以它
        // 恰好就是"上次被打开"的时间；从未被打开的行创建即最后使用，同样成立。
        let has_used: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'last_used_ms'",
            [],
            |r| r.get(0),
        )?;
        if has_used == 0 {
            conn.execute(
                "ALTER TABLE entries ADD COLUMN last_used_ms INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
            conn.execute(
                "UPDATE entries SET last_used_ms = created_ms WHERE last_used_ms = 0",
                [],
            )?;
        }
        // v10 融合预排索引（与 ORDER BY 对齐，保 LIMIT 早停；见上）。
        let has_fusion: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_entries_fusion'",
            [],
            |r| r.get(0),
        )?;
        if has_fusion == 0 {
            conn.execute(
                "CREATE INDEX idx_entries_fusion ON entries(pinned DESC, use_count DESC, created_ms DESC)",
                [],
            )?;
        }
        // v11 → v12 时间序 keyset 翻页索引（见 SCHEMA_SQL 同名索引注释）。
        // 纯加索引，不动数据；大库上是一次性 O(n) 建索引，之后每次翻页受益。
        let has_time_id: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_entries_time_id'",
            [],
            |r| r.get(0),
        )?;
        if has_time_id == 0 {
            conn.execute(
                "CREATE INDEX idx_entries_time_id ON entries(pinned DESC, created_ms DESC, id DESC)",
                [],
            )?;
        }
        // v12 → v13：文件条目内图片逐文件 OCR 表。旧库按 file_paths_json 回填图片行
        // （state=0，worker 启动后自动按需识别；非图片路径不建行）。
        let has_file_ocr: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'file_ocr'",
            [],
            |r| r.get(0),
        )?;
        if has_file_ocr == 0 {
            conn.execute_batch(
                "CREATE TABLE file_ocr (
                    entry_id   INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
                    path       TEXT NOT NULL,
                    state      INTEGER NOT NULL DEFAULT 0,
                    text       TEXT,
                    boxes      TEXT,
                    updated_ms INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (entry_id, path)
                );
                CREATE INDEX idx_file_ocr_state ON file_ocr(state, entry_id);",
            )?;
            backfill_file_ocr_rows(conn)?;
        }
        // FTS 重建 + 全量拼音重算只在 v1/v2 → v3 那次结构变更时需要（pinyin_blob 是那次加的）。
        // 后续各版都不再触碰 FTS：避免每次升级都付「重建 7000 行 + 逐行重算拼音」的代价 ——
        // 对 111MB 的生产库是秒级，而且这段跑在 `Store::open` 的同步路径上 = 启动卡住。
        if has_blob == 0 {
            conn.execute("DROP TABLE entries_fts", [])?;
            conn.execute(
                "CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, ocr)",
                [],
            )?;
            backfill_search_columns(conn)?;
        }
        // v10 → v11：拼音 blob 格式升级（次读音 + 模糊归一）。
        // 只重算 payloads.pinyin_blob（触发器自动同步 payload_search），FTS 不动。
        // v1/v2 → v3 全量路径调的已是新 to_pinyin_blob，无需重复，故只覆盖 3..=10。
        if (3..=10).contains(&version) {
            let rows: Vec<(i64, String)> = {
                let mut stmt = conn.prepare(
                    "SELECT entry_id, full_text FROM payloads WHERE full_text IS NOT NULL",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
                mapped.filter_map(|r| r.ok()).collect()
            };
            for (id, text) in rows {
                conn.execute(
                    "UPDATE payloads SET pinyin_blob = ?2 WHERE entry_id = ?1",
                    params![id, clipx_core::pinyin::to_pinyin_blob(&text)],
                )?;
            }
        }
    }
    conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
    Ok(())
}

fn backfill_file_ocr_rows(conn: &Connection) -> Result<()> {
    let has_paths: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'file_paths_json'",
        [],
        |r| r.get(0),
    )?;
    if has_paths == 0 {
        return Ok(());
    }
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT e.id, p.file_paths_json
             FROM entries e JOIN payloads p ON p.entry_id = e.id
             WHERE e.kind = 2 AND p.file_paths_json IS NOT NULL",
        )?;
        let mapped = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        mapped.filter_map(|r| r.ok()).collect()
    };
    for (entry_id, json) in rows {
        let Ok(paths) = serde_json::from_str::<Vec<String>>(&json) else {
            continue;
        };
        for path in paths {
            if clipx_core::path_looks_like_image(&path) {
                conn.execute(
                    "INSERT OR IGNORE INTO file_ocr (entry_id, path, state, updated_ms)
                     VALUES (?1, ?2, 0, 0)",
                    params![entry_id, path],
                )?;
            }
        }
    }
    Ok(())
}

fn backfill_search_columns(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String)> = {
        let mut stmt =
            conn.prepare("SELECT entry_id, full_text FROM payloads WHERE full_text IS NOT NULL")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .collect();
        rows
    };
    for (id, text) in rows {
        conn.execute(
            "INSERT INTO entries_fts (entry_id, text) VALUES (?1, ?2)",
            params![id, text],
        )?;
        conn.execute(
            "UPDATE payloads SET pinyin_blob = ?2 WHERE entry_id = ?1",
            params![id, clipx_core::pinyin::to_pinyin_blob(&text)],
        )?;
    }
    Ok(())
}

fn handle_insert(
    conn: &mut Connection,
    entry: NewEntry,
    limits: StoreLimits,
) -> Result<InsertOutcome> {
    let tx = conn.transaction()?;
    let outcome = upsert_entry(&tx, &entry, now_ms())?;
    trim_to_max(&tx, limits)?;
    tx.commit()?;
    Ok(outcome)
}

fn trim_to_max(tx: &Transaction, limits: StoreLimits) -> Result<()> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?;
    if count > limits.max_items {
        tx.execute(
            "DELETE FROM entries_fts WHERE entry_id IN (
                SELECT id FROM entries WHERE id NOT IN (
                    SELECT id FROM entries ORDER BY pinned DESC, created_ms DESC LIMIT ?1
                )
            )",
            params![limits.max_items],
        )?;
        tx.execute(
            "DELETE FROM entries WHERE id NOT IN (
                SELECT id FROM entries ORDER BY pinned DESC, created_ms DESC LIMIT ?1
            )",
            params![limits.max_items],
        )?;
    }
    // 图片单独限量（WPF 版 PruneExcessImages：按时间保留最新 N 张）
    let image_count: i64 =
        tx.query_row("SELECT COUNT(*) FROM entries WHERE kind = 1", [], |r| {
            r.get(0)
        })?;
    if image_count > limits.max_image_items {
        tx.execute(
            "DELETE FROM entries_fts WHERE entry_id IN (
                SELECT id FROM entries WHERE kind = 1 AND id NOT IN (
                    SELECT id FROM entries WHERE kind = 1
                    ORDER BY created_ms DESC LIMIT ?1
                )
            )",
            params![limits.max_image_items],
        )?;
        tx.execute(
            "DELETE FROM entries WHERE kind = 1 AND id NOT IN (
                SELECT id FROM entries WHERE kind = 1
                ORDER BY created_ms DESC LIMIT ?1
            )",
            params![limits.max_image_items],
        )?;
    }
    Ok(())
}

fn handle_seed(conn: &mut Connection, count: usize, limits: StoreLimits) -> Result<usize> {
    let tx = conn.transaction()?;
    let base = now_ms();
    for i in 0..count {
        let text = format!(
            "Seed 条目 #{i} — The quick brown fox jumps over the lazy dog 剪贴板压测数据 {i}"
        );
        let entry = NewEntry::from_text(text);
        upsert_entry(&tx, &entry, base + i as i64)?;
    }
    trim_to_max(&tx, limits)?;
    tx.commit()?;
    Ok(count)
}

fn upsert_entry(tx: &Transaction, entry: &NewEntry, now_ms: i64) -> Result<InsertOutcome> {
    // 文本类跨 kind 去重（对齐 WPF DeduplicateText；clipx 多了 RichText 种）：
    // 同正文的 Text/RichText 旧行全部删除后再按新 kind 插入（pin 继承），
    // 否则同文换源（终端纯文本 vs 浏览器富文本）各存一行，旧行永远 bump 不到，
    // 同源重抄（HTML 包装微差）则无限堆重复行。
    // 同 kind 同哈希仍走经典 bump（id 稳定，批量队列/缩略图缓存不受影响）。
    let full_text: Option<&str> = match &entry.payload {
        Payload::Text { full } | Payload::RichText { full, .. } => Some(full),
        _ => None,
    };
    if let Some(text) = full_text {
        let mut stmt = tx.prepare(
            "SELECT e.id, e.pinned, e.content_hash FROM entries e
             JOIN payloads p ON p.entry_id = e.id
             WHERE e.kind IN (0, 3) AND p.full_text = ?1",
        )?;
        let dups: Vec<(i64, i64, String)> = stmt
            .query_map([text], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        if !dups.is_empty() {
            if dups.len() == 1 && dups[0].2 == entry.content_hash {
                // 完全相同（含 HTML）：经典 bump，id 不变。
                tx.execute(
                    "UPDATE entries SET created_ms = ?1, source_app = ?3 WHERE id = ?2",
                    params![now_ms, dups[0].0, entry.source_app],
                )?;
                return Ok(InsertOutcome::Bumped(dups[0].0));
            }
            let pinned = dups.iter().any(|(_, p, _)| *p != 0);
            for (id, _, _) in &dups {
                tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![id])?;
                tx.execute("DELETE FROM payloads WHERE entry_id = ?1", params![id])?;
                tx.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
            }
            tx.execute(
                "INSERT INTO entries (kind, preview, content_hash, pinned, ocr_state, created_ms, source_app)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
                params![
                    entry.kind.as_i64(),
                    entry.preview,
                    entry.content_hash,
                    if pinned { 1 } else { 0 },
                    now_ms,
                    entry.source_app
                ],
            )?;
            let id = tx.last_insert_rowid();
            insert_payload(tx, id, &entry.payload)?;
            return Ok(InsertOutcome::Inserted(id));
        }
    }
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM entries WHERE content_hash = ?1",
            [&entry.content_hash],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        tx.execute(
            "UPDATE entries SET created_ms = ?1, source_app = ?3 WHERE id = ?2",
            params![now_ms, id, entry.source_app],
        )?;
        return Ok(InsertOutcome::Bumped(id));
    }

    tx.execute(
        "INSERT INTO entries (kind, preview, content_hash, pinned, ocr_state, created_ms, source_app)
         VALUES (?1, ?2, ?3, 0, 0, ?4, ?5)",
        params![
            entry.kind.as_i64(),
            entry.preview,
            entry.content_hash,
            now_ms,
            entry.source_app
        ],
    )?;
    let id = tx.last_insert_rowid();
    insert_payload(tx, id, &entry.payload)?;
    Ok(InsertOutcome::Inserted(id))
}

const META_COLS: &str = "id, kind, preview, pinned, created_ms, COALESCE(source_app, ''), COALESCE(use_count, 0), COALESCE(last_used_ms, 0)";

fn handle_list(conn: &Connection, limit: i64) -> Vec<EntryMeta> {
    select_metas(
        conn,
        &format!(
            "SELECT {META_COLS}
             FROM entries ORDER BY pinned DESC, created_ms DESC LIMIT ?1"
        ),
        params![limit],
    )
}

/// 时间序分页游标：定位“上一页最后一条”，按 `(pinned, created_ms, id)` 字典序续取。
///
/// 排序固定为 `pinned DESC, created_ms DESC, id DESC`；`id` 是同毫秒批量写入时的
/// 唯一收尾键，避免仅用时间戳导致翻页重复/跳行。对前端是不透明字符串（`p:t:id`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCursor {
    pub pinned: bool,
    pub created_ms: i64,
    pub id: i64,
}

impl ListCursor {
    fn encode(&self) -> String {
        format!("{}:{}:{}", self.pinned as i64, self.created_ms, self.id)
    }

    fn decode(s: &str) -> Option<Self> {
        let mut it = s.split(':');
        let p = it.next()?.parse::<i64>().ok()?;
        let t = it.next()?.parse::<i64>().ok()?;
        let id = it.next()?.parse::<i64>().ok()?;
        if it.next().is_some() {
            return None;
        }
        Some(Self {
            pinned: p != 0,
            created_ms: t,
            id,
        })
    }

    fn from_meta(m: &EntryMeta) -> Self {
        Self {
            pinned: m.pinned,
            created_ms: m.created_ms,
            id: m.id,
        }
    }
}

/// 一页元数据；`next_cursor` 仅在后面还有行时存在，可直接回传给下一次查询。
#[derive(Debug, Clone, Default)]
pub struct ListPage {
    pub items: Vec<EntryMeta>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// 时间序 keyset 分页查询（浏览主列表）。
///
/// 过滤口径与 [`handle_search`] 的空查询分支一致：`kind=None` 不过滤；
/// `kind=Some(Text)` 时按既有约定同时包含普通文本(0)与富文本(3)。
/// `cursor=None` 表示首页。每页内部多取 1 条判断是否还有下一页。
fn handle_list_page(
    conn: &Connection,
    page_size: i64,
    kind: Option<EntryKind>,
    source: Option<&str>,
    cursor: Option<&str>,
) -> ListPage {
    let page_size = page_size.clamp(1, 500);
    let cursor = cursor.and_then(ListCursor::decode);

    let mut sql = format!("SELECT {META_COLS} FROM entries WHERE 1=1");
    let mut args: Vec<Value> = Vec::new();

    if let Some(k) = kind {
        let k = k.as_i64();
        sql.push_str(" AND (? = 0 AND kind IN (0, 3) OR kind = ?)");
        args.push(Value::Integer(k));
        args.push(Value::Integer(k));
    }
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND COALESCE(source_app, '') = ?");
        args.push(Value::Text(src.to_string()));
    }
    if let Some(c) = cursor {
        // DESC 字典序里“严格排在游标之后”的行 = 三元组字典序更小。
        //
        // 必须写成行值比较 `(pinned, created_ms, id) < (?,?,?)`，不能展开成等价的
        // `pinned < ? OR (pinned = ? AND (...))`：后者 SQLite 无法转成索引 seek，
        // 只会 `SCAN ... USING INDEX` 从索引头部逐行过滤，代价随深度线性上升
        //（10 万行实测：OR 形式深页 6.3ms，行值形式 0.023ms，差 271 倍）。
        sql.push_str(" AND (pinned, created_ms, id) < (?, ?, ?)");
        args.extend([
            Value::Integer(c.pinned as i64),
            Value::Integer(c.created_ms),
            Value::Integer(c.id),
        ]);
    }

    sql.push_str(
        " ORDER BY pinned DESC, created_ms DESC, id DESC LIMIT ?",
    );
    args.push(Value::Integer(page_size + 1));

    let mut rows = select_metas(conn, &sql, params_from_iter(args));
    let has_more = rows.len() as i64 > page_size;
    if has_more {
        rows.truncate(page_size as usize);
    }
    let next_cursor = if has_more {
        rows.last().map(|m| ListCursor::from_meta(m).encode())
    } else {
        None
    };

    ListPage {
        items: rows,
        next_cursor,
        has_more,
    }
}

/// `kind`/`source` 过滤片段，口径与 [`handle_list_page`] 完全一致（文本类含 0 与 3）。
fn list_filter_sql(
    kind: Option<EntryKind>,
    source: Option<&str>,
    args: &mut Vec<Value>,
) -> String {
    let mut sql = String::new();
    if let Some(k) = kind {
        let k = k.as_i64();
        sql.push_str(" AND (? = 0 AND kind IN (0, 3) OR kind = ?)");
        args.push(Value::Integer(k));
        args.push(Value::Integer(k));
    }
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND COALESCE(source_app, '') = ?");
        args.push(Value::Text(src.to_string()));
    }
    sql
}

/// 过滤口径内的总行数与其中置顶的行数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListCounts {
    pub total: i64,
    pub pinned: i64,
}

fn handle_list_count(conn: &Connection, kind: Option<EntryKind>, source: Option<&str>) -> ListCounts {
    let mut args: Vec<Value> = Vec::new();
    let filter = list_filter_sql(kind, source, &mut args);
    conn.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN pinned <> 0 THEN 1 ELSE 0 END), 0)
             FROM entries WHERE 1=1{filter}"
        ),
        params_from_iter(args),
        |r| {
            Ok(ListCounts {
                total: r.get(0)?,
                pinned: r.get(1)?,
            })
        },
    )
    .unwrap_or_default()
}

/// 绝对行号随机取页。`SELECT ... LIMIT ? OFFSET ?`，负 offset 当 0。
fn handle_list_page_at(
    conn: &Connection,
    offset: i64,
    page_size: i64,
    kind: Option<EntryKind>,
    source: Option<&str>,
) -> ListPage {
    let page_size = page_size.clamp(1, 500);
    let mut args: Vec<Value> = Vec::new();
    let filter = list_filter_sql(kind, source, &mut args);
    args.push(Value::Integer(page_size + 1));
    args.push(Value::Integer(offset.max(0)));
    let sql = format!(
        "SELECT {META_COLS} FROM entries WHERE 1=1{filter}
         ORDER BY pinned DESC, created_ms DESC, id DESC LIMIT ? OFFSET ?"
    );
    let mut rows = select_metas(conn, &sql, params_from_iter(args));
    let has_more = rows.len() as i64 > page_size;
    if has_more {
        rows.truncate(page_size as usize);
    }
    // 这里同样给 next_cursor：调用方可以拿页尾继续 keyset 往下滑。
    let next_cursor = if has_more {
        rows.last().map(|m| ListCursor::from_meta(m).encode())
    } else {
        None
    };
    ListPage {
        items: rows,
        next_cursor,
        has_more,
    }
}

/// 向上补页：取 DESC 序里严格在游标之前的 `page_size` 行，仍按 DESC 返回。
fn handle_list_page_before(
    conn: &Connection,
    page_size: i64,
    kind: Option<EntryKind>,
    source: Option<&str>,
    cursor: Option<&str>,
) -> ListPage {
    let page_size = page_size.clamp(1, 500);
    let Some(c) = cursor.and_then(ListCursor::decode) else {
        // 没有游标就没有「上面」——返回空页且 has_more=false，避免调用方死循环。
        return ListPage::default();
    };
    let mut args: Vec<Value> = Vec::new();
    let filter = list_filter_sql(kind, source, &mut args);
    args.extend([
        Value::Integer(c.pinned as i64),
        Value::Integer(c.created_ms),
        Value::Integer(c.id),
    ]);
    args.push(Value::Integer(page_size + 1));
    let sql = format!(
        "SELECT {META_COLS} FROM entries WHERE 1=1{filter}
           AND (pinned, created_ms, id) > (?, ?, ?)
         ORDER BY pinned ASC, created_ms ASC, id ASC LIMIT ?"
    );
    let mut rows = select_metas(conn, &sql, params_from_iter(args));
    let has_more = rows.len() as i64 > page_size;
    if has_more {
        rows.truncate(page_size as usize);
    }
    // 查询按 ASC 取「离游标最近的那批」，翻回 DESC 才是列表顺序（顶 → 底）。
    rows.reverse();
    // next_cursor 指本页第一行（即更靠上的边界），继续往上翻时回传它。
    let next_cursor = if has_more {
        rows.first().map(|m| ListCursor::from_meta(m).encode())
    } else {
        None
    };
    ListPage {
        items: rows,
        next_cursor,
        has_more,
    }
}

#[cfg(test)]
mod keyset_paging_tests {
    use super::*;

    fn mem_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE entries (
                id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, preview TEXT NOT NULL,
                content_hash TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
                ocr_state INTEGER NOT NULL DEFAULT 0, created_ms INTEGER NOT NULL,
                source_app TEXT NOT NULL DEFAULT '', use_count INTEGER NOT NULL DEFAULT 0,
                last_used_ms INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
        c
    }

    fn insert(c: &Connection, id: i64, pinned: i64, ms: i64, src: &str) {
        c.execute(
            "INSERT INTO entries (id,kind,preview,content_hash,pinned,created_ms,source_app)
             VALUES (?1,0,'p',?2,?3,?4,?5)",
            params![id, format!("h{id}"), pinned, ms, src],
        )
        .unwrap();
    }

    fn walk(c: &Connection, size: i64, source: Option<&str>) -> Vec<i64> {
        let mut ids = Vec::new();
        let mut cursor = None;
        for _ in 0..1000 {
            let page = handle_list_page(c, size, None, source, cursor.as_deref());
            ids.extend(page.items.iter().map(|m| m.id));
            if !page.has_more {
                assert!(page.next_cursor.is_none(), "末页不应给游标");
                break;
            }
            let next = page.next_cursor.expect("has_more 时必须有游标");
            cursor = Some(next);
        }
        ids
    }

    #[test]
    fn time_id_index_exists_for_new_and_migrated_dbs() {
        // 新建库：SCHEMA_SQL 必须自带 v12 索引。
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA_SQL).unwrap();
        let count = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_entries_time_id'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(count(&c), 1, "新建库缺 idx_entries_time_id");

        // 老库（v11 形态、无该索引）：重开必须由 migrate 补建，且不误碰数据。
        c.execute_batch("DROP INDEX idx_entries_time_id; PRAGMA user_version = 11;")
            .unwrap();
        migrate(&mut c).unwrap();
        assert_eq!(count(&c), 1, "v11 → v12 未补建时间序索引");
        let version: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn list_count_respects_kind_and_source_filters() {
        let c = mem_db();
        for i in 1..=10i64 {
            insert(&c, i, 0, i * 10, if i % 2 == 0 { "a" } else { "b" });
        }
        c.execute(
            "INSERT INTO entries (id,kind,preview,content_hash,pinned,created_ms,source_app)
             VALUES (11,1,'img','h11',0,110,'a')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO entries (id,kind,preview,content_hash,pinned,created_ms,source_app)
             VALUES (12,3,'rich','h12',0,120,'a')",
            [],
        )
        .unwrap();
        assert_eq!(handle_list_count(&c, None, None).total, 12);
        // 文本口径含普通文本(0)与富文本(3)，与 handle_list_page 一致
        assert_eq!(handle_list_count(&c, Some(EntryKind::Text), None).total, 11);
        assert_eq!(handle_list_count(&c, Some(EntryKind::Image), None).total, 1);
        let a_all = handle_list_count(&c, None, Some("a")); assert_eq!(a_all.total, 7); assert_eq!(a_all.pinned, 0);
        assert_eq!(handle_list_count(&c, Some(EntryKind::Text), Some("a")).total, 6);
        // 空/空白 source 视作不过滤
        assert_eq!(handle_list_count(&c, None, Some("  ")).total, 12);
        // 置顶数随同一过滤口径统计（页头「固定 N 项」用）
        insert(&c, 20, 1, 200, "a");
        insert(&c, 21, 1, 210, "b");
        let all = handle_list_count(&c, None, None);
        assert_eq!((all.total, all.pinned), (14, 2));
        let a = handle_list_count(&c, None, Some("a"));
        assert_eq!((a.total, a.pinned), (8, 1));
    }

    #[test]
    fn page_at_matches_keyset_walk_and_clamps_edges() {
        let c = mem_db();
        for i in 1..=95i64 {
            insert(&c, i, if i % 17 == 0 { 1 } else { 0 }, (i % 7) * 100, "s");
        }
        let full = walk(&c, 20, None);
        assert_eq!(full.len(), 95);
        // 按 offset 逐页走：与 keyset 走出来的全序逐条相同
        let mut got = Vec::new();
        let mut off = 0i64;
        loop {
            let p = handle_list_page_at(&c, off, 20, None, None);
            got.extend(p.items.iter().map(|m| m.id));
            if !p.has_more {
                assert!(p.next_cursor.is_none(), "末页不应给游标");
                break;
            }
            assert!(p.next_cursor.is_some(), "has_more 时必须能给续页游标");
            off += 20;
        }
        assert_eq!(got, full);
        // 负 offset 当 0
        let neg = handle_list_page_at(&c, -5, 20, None, None);
        assert_eq!(
            neg.items.iter().map(|m| m.id).collect::<Vec<_>>(),
            full[..20].to_vec()
        );
        // 越界：空页 + has_more=false，不解引用空 vec
        let tail = handle_list_page_at(&c, 500, 20, None, None);
        assert!(tail.items.is_empty() && !tail.has_more && tail.next_cursor.is_none());
        // 尾页不足一页
        let last = handle_list_page_at(&c, 80, 20, None, None);
        assert_eq!(last.items.len(), 15);
        assert!(!last.has_more);
    }

    #[test]
    fn page_before_walks_back_to_top_without_overlap() {
        let c = mem_db();
        for i in 1..=95i64 {
            insert(&c, i, if i % 17 == 0 { 1 } else { 0 }, (i % 7) * 100, "s");
        }
        let full = walk(&c, 20, None);
        // 从第 60 行开始向上翻：拼回去必须正好是 full[..60]，不重不漏
        let start = handle_list_page_at(&c, 60, 20, None, None);
        let mut top_cursor = ListCursor::from_meta(&start.items[0]).encode();
        let mut pre: Vec<i64> = Vec::new();
        let mut guard = 0;
        loop {
            guard += 1;
            assert!(guard < 50, "向上翻页未收敛");
            let p = handle_list_page_before(&c, 20, None, None, Some(&top_cursor));
            assert!(!p.items.is_empty(), "还有更早的行时不应返回空页");
            pre.splice(0..0, p.items.iter().map(|m| m.id));
            if !p.has_more {
                break;
            }
            top_cursor = p.next_cursor.expect("has_more 时必须给向上的游标");
        }
        assert_eq!(pre, full[..60].to_vec());
        // 无游标 / 非法游标：空页且不发散
        let none = handle_list_page_before(&c, 20, None, None, None);
        assert!(none.items.is_empty() && !none.has_more);
        let bad = handle_list_page_before(&c, 20, None, None, Some("garbage"));
        assert!(bad.items.is_empty() && !bad.has_more);
        // 反向页同样吃 kind/source 过滤
        let filtered = handle_list_page_before(&c, 20, None, Some("nope"), Some(&top_cursor));
        assert!(filtered.items.is_empty() && !filtered.has_more);
    }

    #[test]
    fn deep_page_sql_seeks_instead_of_scanning() {
        // 深页翻页的正确性由 walk / 等价性测试兜底；这里钉住“别退化”：
        // 游标谓词必须是索引 seek（SEARCH），一旦有人改回 OR 展开式就会变成
        // 从索引头开始的 SCAN，代价随翻页深度线性上升。
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA_SQL).unwrap();
        for i in 1..=50i64 {
            c.execute(
                "INSERT INTO entries (id,kind,preview,content_hash,pinned,created_ms,source_app)
                 VALUES (?1,0,'p',?2,0,?3,'')",
                params![i, format!("h{i}"), i * 100],
            )
            .unwrap();
        }
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT {META_COLS} FROM entries WHERE 1=1 \
             AND (pinned, created_ms, id) < (0, 9000000, 9000000) \
             ORDER BY pinned DESC, created_ms DESC, id DESC LIMIT 201"
        );
        let plan: Vec<String> = {
            let mut stmt = c.prepare(&sql).unwrap();
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect();
            rows
        };
        let joined = plan.join(" | ");
        let upper = joined.to_uppercase();
        assert!(
            upper.contains("SEARCH"),
            "深页游标未走索引 seek，实际计划: {joined}"
        );
        assert!(
            joined.contains("idx_entries_time_id"),
            "深页游标未使用 v12 时间序索引，实际计划: {joined}"
        );
        assert!(
            !upper.contains("TEMP B-TREE"),
            "深页翻页出现临时排序: {joined}"
        );
    }

    #[test]
    fn row_value_cursor_matches_legacy_or_predicate() {
        // 行值谓词是为了性能才替换掉 OR 展开式的，语义必须逐页完全一致。
        // 这里同一份数据分别用两种谓词翻页，比对每一页的 id 序列。
        // 确定性 LCG：测试要可复现，不为这个引入 rand 依赖。
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |lo: i64, hi: i64| -> i64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let span = (hi - lo + 1).max(1) as u64;
            lo + ((seed >> 33) % span) as i64
        };
        let c = mem_db();
        // 制造同毫秒组 + 置顶混杂，覆盖 tiebreak 与分区边界。
        let mut ms = 1_000i64;
        for i in 1..=120i64 {
            if i % 3 != 0 {
                ms += 1;
            }
            let pinned = if i % 17 == 0 { 1 } else { 0 };
            insert(&c, i, pinned, ms, if i % 2 == 0 { "a" } else { "b" });
        }

        let or_sql = format!(
            "SELECT {META_COLS} FROM entries WHERE 1=1 AND (pinned < ? OR (pinned = ? AND \
             (created_ms < ? OR (created_ms = ? AND id < ?)))) \
             ORDER BY pinned DESC, created_ms DESC, id DESC LIMIT ?"
        );
        let rv_sql = format!(
            "SELECT {META_COLS} FROM entries WHERE 1=1 AND (pinned, created_ms, id) < (?, ?, ?) \
             ORDER BY pinned DESC, created_ms DESC, id DESC LIMIT ?"
        );

        for _ in 0..60 {
            let size = next(1, 9);
            let p = next(0, 1);
            let t = next(1_000, 1_060);
            let i = next(0, 125);
            let a = select_metas(
                &c,
                &or_sql,
                params![p, p, t, t, i, size + 1],
            );
            let b = select_metas(&c, &rv_sql, params![p, t, i, size + 1]);
            assert_eq!(
                a.iter().map(|m| m.id).collect::<Vec<_>>(),
                b.iter().map(|m| m.id).collect::<Vec<_>>(),
                "游标 (pinned={p}, created_ms={t}, id={i}) size={size} 下两条语句结果不同"
            );
        }
    }

    #[test]
    #[ignore = "手动冒烟：需 CLIPX_PROBE_DB 指向真实库副本"]
    fn probe_real_db_migration() {
        // 目的：在**生产形态**的库副本上跑一遍真实迁移 + 真实翻页，而不是只靠内存单元测试。
        // 用法（务必指向副本，别指向 Data/clipx.db 本体）：
        //   $env:CLIPX_PROBE_DB='C:\tmp\clipx_copy.db'
        //   cargo test -p clipx-store -- --ignored probe_real_db_migration --nocapture
        let Ok(raw) = std::env::var("CLIPX_PROBE_DB") else {
            eprintln!("未设置 CLIPX_PROBE_DB，跳过真实库冒烟");
            return;
        };
        let path = std::path::PathBuf::from(raw);
        let (n_before, v_before) = {
            let c = Connection::open(&path).expect("打不开副本");
            let n: i64 = c
                .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
                .unwrap();
            let v: i64 = c
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            (n, v)
        };
        eprintln!("迁移前: version={v_before} entries={n_before}");

        let store = Store::open(&path, StoreLimits::default()).expect("Store::open + 迁移失败");

        // 翻页能连续走完，且不重复不丢行。
        let mut seen = Vec::new();
        let mut cursor = None;
        for _ in 0..1000 {
            let page = store.list_page(200, None, None, cursor.as_deref());
            seen.extend(page.items.iter().map(|m| m.id));
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }
        let mut uniq = seen.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), seen.len(), "翻页返回了重复条目");

        let (n_after, v_after) = {
            let c = Connection::open(&path).expect("迁移后打不开副本");
            let n: i64 = c
                .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
                .unwrap();
            let v: i64 = c
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            let idx: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_entries_time_id'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(idx, 1, "迁移后缺 idx_entries_time_id");
            (n, v)
        };
        eprintln!(
            "迁移后: version={v_after} entries={n_after} 翻页拿到={} 条",
            seen.len()
        );
        assert_eq!(v_after, SCHEMA_VERSION);
        assert_eq!(n_before, n_after, "迁移改动了条目数");
        assert!(
            seen.len() <= n_after as usize,
            "翻页条数超过库内条数（含短语/过滤退化？）"
        );
    }

    #[test]
    #[ignore = "能力探针：仅用于阶段三方案选型时手动运行"]
    fn probe_fts5_trigram_support() {
        // 方案 §8 前置：bundled SQLite 的 FTS5 是否带 trigram 分词器（需 >= 3.34）。
        // 不支持就只能走「拼音音节切分 FTS 列」的备用方案。
        let c = Connection::open_in_memory().unwrap();
        let ver: String = c
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))
            .unwrap();
        let has_fts5: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM pragma_compile_options WHERE compile_options LIKE '%FTS5%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let trigram = c.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(body, tokenize='trigram');",
        );
        eprintln!(
            "sqlite={ver} fts5_compile_opts={has_fts5} trigram={}",
            if trigram.is_ok() { "ok" } else { "unavailable" }
        );
        // 若 trigram 可用，再量一次中文子串命中是否真的走索引（< 3 字符会失效）。
        if trigram.is_ok() {
            c.execute_batch(
                "INSERT INTO t(rowid, body) VALUES (1, '你好世界 剪贴板管理器 中文检索测试'),
                 (2, '普通文本 hello world'), (3, '另一个包含剪贴板的关键词');",
            )
            .unwrap();
            let hit: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM t WHERE t MATCH '剪贴板'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(-1);
            let two_chars: i64 = c
                .query_row("SELECT COUNT(*) FROM t WHERE t MATCH '贴板'", [], |r| r.get(0))
                .unwrap_or(-1);
            eprintln!("trigram match 剪贴板={hit} 两字词贴板={two_chars}");
        }
    }

    #[test]
    fn cursor_codec_roundtrip() {
        let c = ListCursor {
            pinned: true,
            created_ms: 123,
            id: 456,
        };
        let s = c.encode();
        assert_eq!(ListCursor::decode(&s), Some(c));
        assert_eq!(ListCursor::decode("bad"), None);
        assert_eq!(ListCursor::decode("1:2"), None);
    }

    #[test]
    fn pages_are_stable_and_match_full_order() {
        let c = mem_db();
        // 20 条普通行；其中刻意制造同毫秒组，验证 id 收尾 tiebreak。
        for i in 1..=20i64 {
            let ms = if i >= 10 && i <= 12 { 9000 } else { 1000 + i };
            insert(&c, i, 0, ms, "");
        }
        // 置顶行：pinned 优先于时间，置顶内部仍按时间/id 倒序。
        insert(&c, 100, 1, 5000, "");
        insert(&c, 101, 1, 1000, "");

        let full = handle_list_page(&c, 500, None, None, None);
        assert!(!full.has_more);
        let expected: Vec<i64> = full.items.iter().map(|m| m.id).collect();
        assert_eq!(expected.len(), 22);
        // 置顶两条按 created DESC：100(5000) 然后 101(1000)。
        assert_eq!(&expected[..2], &[100, 101]);

        let paged = walk(&c, 5, None);
        assert_eq!(paged, expected, "逐页拼接必须与单次全量顺序一致");
        assert_eq!(paged.iter().collect::<std::collections::HashSet<_>>().len(), 22);
    }

    #[test]
    fn source_filter_paginates_without_leak() {
        let c = mem_db();
        for i in 0..12i64 {
            let src = if i < 7 { "x.exe" } else { "y.exe" };
            insert(&c, i + 1, 0, 1000 + i, src);
        }
        let ids = walk(&c, 3, Some("x.exe"));
        assert_eq!(ids.len(), 7);
        let all = handle_list_page(&c, 500, None, Some("x.exe"), None);
        assert!(all.items.iter().all(|m| m.source_app == "x.exe"));
        let expected: Vec<i64> = all.items.iter().map(|m| m.id).collect();
        assert_eq!(ids, expected);
    }
}

fn handle_list_thumbs(conn: &Connection, limit: i64) -> Vec<(i64, ThumbRow)> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT p.entry_id, p.thumb_blob, p.thumb_w, p.thumb_h
         FROM payloads p
         JOIN entries e ON e.id = p.entry_id
         WHERE p.thumb_blob IS NOT NULL AND length(p.thumb_blob) > 0
         ORDER BY e.created_ms DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![limit], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            ThumbRow {
                blob: r.get(1)?,
                w: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u32,
                h: r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u32,
            },
        ))
    }) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

fn handle_backfill_file_thumbs(conn: &Connection, limit: i64) -> Vec<(i64, ThumbRow)> {
    let rows: Vec<(i64, String)> = {
        let Ok(mut stmt) = conn.prepare(
            "SELECT e.id, p.file_paths_json
             FROM entries e
             JOIN payloads p ON p.entry_id = e.id
             WHERE e.kind = 2
               AND p.thumb_blob IS NULL
               AND p.file_paths_json IS NOT NULL
             ORDER BY e.created_ms DESC
             LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let Ok(mapped) = stmt.query_map(params![limit.max(0)], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        }) else {
            return Vec::new();
        };
        mapped.filter_map(|r| r.ok()).collect()
    };
    let mut out = Vec::new();
    for (id, json) in rows {
        let paths: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
        let (blob, w, h) = clipx_core::make_file_list_thumbnail(&paths);
        let _ = conn.execute(
            "UPDATE payloads SET thumb_blob = ?1, thumb_w = ?2, thumb_h = ?3 WHERE entry_id = ?4",
            params![blob.as_slice(), w as i64, h as i64, id],
        );
        if !blob.is_empty() {
            out.push((id, ThumbRow { blob, w, h }));
        }
    }
    out
}

fn handle_search(
    conn: &Connection,
    query: &str,
    kind: Option<EntryKind>,
    source: Option<&str>,
    deep: bool,
    limit: i64,
) -> Vec<EntryMeta> {
    let query = query.trim();
    let kind_i64 = kind.map(|k| k.as_i64());
    let src = source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if query.is_empty() {
        let sql = format!(
            "SELECT {META_COLS} FROM entries e
             WHERE (?1 IS NULL OR (?1 = 0 AND e.kind IN (0, 3)) OR e.kind = ?1)
             {src_empty}
             ORDER BY e.pinned DESC, e.created_ms DESC LIMIT ?2",
            src_empty = if src.is_some() {
                "AND COALESCE(e.source_app, '') = ?3"
            } else {
                ""
            }
        );
        return if let Some(s) = src {
            select_metas(conn, &sql, params![kind_i64, limit, s])
        } else {
            select_metas(conn, &sql, params![kind_i64, limit])
        };
    }

    // 空格分词 = 交集：每个 token 都必须命中。此前把整串塞进一个 LIKE '%a b%'，
    // 带空格的查询必然 0 结果——「检索态支持空格」这件事在 DB 这层就断了。
    // 语义与 `clipx_core::pinyin::text_matches_query`（内存侧）逐条对齐：
    // 原文子串 OR 拼音 blob 子串（深搜再叠全文/OCR）。
    let tokens: Vec<&str> = query.split_whitespace().collect();
    let kind_cond = "(?1 IS NULL OR (?1 = 0 AND e.kind IN (0, 3)) OR e.kind = ?1)";
    let cols = "e.id, e.kind, e.preview, e.pinned, e.created_ms, COALESCE(e.source_app, ''), COALESCE(e.use_count, 0), COALESCE(e.last_used_ms, 0)";

    // 拼音列优先走窄表 payload_search（v8）：与 image_blob 同居的 payloads 分开后，
    // 同样的 LIKE 全扫从 73~95ms 降到 2~3ms（本机 7228 条实测）。
    // 只有深搜才需要回到 payloads 取 full_text / ocr_text。
    let (join_sql, pinyin_col) = if deep {
        ("LEFT JOIN payloads p ON p.entry_id = e.id", "p.pinyin_blob")
    } else {
        (
            "LEFT JOIN payload_search ps ON ps.entry_id = e.id",
            "ps.pinyin_blob",
        )
    };
    let mut binds: Vec<Value> = vec![match kind_i64 {
        Some(k) => Value::Integer(k),
        None => Value::Null,
    }];
    let mut next = 2usize;
    let mut per_token: Vec<String> = Vec::with_capacity(tokens.len());
    // 原文 LIKE 走原 token；拼音 LIKE 走模糊归一变体（与入库 blob 同归一，
    // 见 `clipx_core::pinyin::canonical_query_variants`）。深搜的 full_text/OCR
    // 是原文，走原 token。变体 OR 在同一 token 内（交集语义不变）。
    for t in &tokens {
        let mut pinyin_or = vec![format!(
            "{pinyin_col} LIKE ?{next} ESCAPE '\\'"
        )];
        binds.push(Value::Text(like_pattern(
            &clipx_core::pinyin::canonical_query_variants(&t.to_lowercase())[0],
        )));
        next += 1;
        for v in clipx_core::pinyin::canonical_query_variants(&t.to_lowercase())
            .into_iter()
            .skip(1)
        {
            pinyin_or.push(format!("{pinyin_col} LIKE ?{next} ESCAPE '\\'"));
            binds.push(Value::Text(like_pattern(&v)));
            next += 1;
        }
        let mut cond = format!(
            "(e.preview LIKE ?{next} ESCAPE '\\' OR {}",
            pinyin_or.join(" OR ")
        );
        binds.push(Value::Text(like_pattern(t)));
        next += 1;
        if deep {
            cond.push_str(&format!(
                " OR p.full_text LIKE ?{next} ESCAPE '\\' OR p.ocr_text LIKE ?{next} ESCAPE '\\'"
            ));
            binds.push(Value::Text(like_pattern(t)));
            next += 1;
        }
        cond.push(')');
        per_token.push(cond);
    }
    // FTS 作为并集的另一条召回通道：build_fts_query 已把 token 连成 AND 前缀查询，
    // 交集语义一致，只是前缀比 LIKE 子串更贴合英文词。
    let mut cond = per_token.join(" AND ");
    if let Some(fts) = build_fts_query(query) {
        cond = format!(
            "({cond} OR e.id IN (SELECT entry_id FROM entries_fts WHERE entries_fts MATCH ?{next}))"
        );
        binds.push(Value::Text(fts));
        next += 1;
    }
    if let Some(s) = src {
        cond = format!("COALESCE(e.source_app, '') = ?{next} AND {cond}");
        binds.push(Value::Text(s));
        next += 1;
    }
    binds.push(Value::Integer(limit));
    let sql = format!(
        "SELECT {cols} FROM entries e {join_sql}
         WHERE {kind_cond} AND {cond}
         ORDER BY e.pinned DESC, e.use_count DESC, e.created_ms DESC LIMIT ?{next}"
    );
    select_metas(conn, &sql, params_from_iter(binds))
}

/// Inline 补全专用检索：只取文本/富文本。
///
/// - `mode == "prefix"`：只返回 preview 以查询开头（忽略大小写）的条目；
/// - `smart` / `contains`：原文、拼音、全文宽召回并放大返回量（最多 160 条），
///   由 `clipx-app::inline` 按当前应用/使用频次/最近使用做最终排序与截断。
/// - 排序：原文前缀优先，其次收藏、常用、最近使用、创建时间。
fn handle_search_inline(conn: &Connection, query: &str, limit: i64, mode: &str) -> Vec<EntryMeta> {
    let q = query.trim();
    if q.is_empty() || q.chars().count() < 2 || limit <= 0 {
        return Vec::new();
    }
    // 只取文本类；图片/文件不参与行内补全。
    let cols = "e.id, e.kind, e.preview, e.pinned, e.created_ms, COALESCE(e.source_app, ''), COALESCE(e.use_count, 0), COALESCE(e.last_used_ms, 0)";
    let ql = q.to_lowercase();
    // 前缀模式（含 LIKE 通配符转义）：`_` 是行内允许字符，必须按字面量处理。
    let mut prefix_pat = String::new();
    for c in ql.chars() {
        match c {
            '\\' | '%' | '_' => {
                prefix_pat.push('\\');
                prefix_pat.push(c);
            }
            _ => prefix_pat.push(c),
        }
    }
    prefix_pat.push('%');
    if mode == "prefix" {
        return select_metas(
            conn,
            &format!(
                "SELECT {cols} FROM entries e
                 WHERE e.kind IN (0, 3)
                   AND lower(e.preview) LIKE ?1 ESCAPE '\\'
                 ORDER BY e.pinned DESC, e.use_count DESC, e.last_used_ms DESC,
                          e.created_ms DESC, length(e.preview) ASC
                 LIMIT ?2"
            ),
            params![Value::Text(prefix_pat), Value::Integer(limit)],
        );
    }
    // 宽召回：取 limit 的 8 倍供调用方重排（上限 160），避免 SQL 截断前缀候选。
    let fetch_limit = limit.saturating_mul(8).clamp(limit, 160);
    let like_sub = like_pattern(q);
    // 拼音 LIKE 走归一变体（与入库 blob 同归一），原文/全文走原 token。
    let variants = clipx_core::pinyin::canonical_query_variants(&ql);
    let mut pinyin_or = Vec::with_capacity(variants.len());
    let mut binds: Vec<Value> = vec![Value::Text(like_sub)];
    let mut next = 2usize;
    for v in &variants {
        pinyin_or.push(format!("ps.pinyin_blob LIKE ?{next} ESCAPE '\\'"));
        binds.push(Value::Text(like_pattern(v)));
        next += 1;
    }
    let full_n = next;
    binds.push(Value::Text(like_pattern(q)));
    next += 1;
    let prefix_n = next;
    binds.push(Value::Text(prefix_pat));
    next += 1;
    let limit_n = next;
    binds.push(Value::Integer(fetch_limit));
    select_metas(
        conn,
        &format!(
            "SELECT {cols} FROM entries e
             LEFT JOIN payload_search ps ON ps.entry_id = e.id
             LEFT JOIN payloads p ON p.entry_id = e.id
             WHERE e.kind IN (0, 3)
               AND (e.preview LIKE ?1 ESCAPE '\\' OR {}
                    OR p.full_text LIKE ?{full_n} ESCAPE '\\')
             ORDER BY CASE WHEN lower(e.preview) LIKE ?{prefix_n} ESCAPE '\\' THEN 0 ELSE 1 END,
                      e.pinned DESC, e.use_count DESC, e.last_used_ms DESC, e.created_ms DESC
             LIMIT ?{limit_n}",
            pinyin_or.join(" OR ")
        ),
        params_from_iter(binds),
    )
}

fn handle_get_text(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT full_text FROM payloads WHERE entry_id = ?1",
        params![id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
}

fn handle_get_html(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT html FROM payloads WHERE entry_id = ?1",
        params![id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
}

fn handle_get_files(conn: &Connection, id: i64) -> Option<Vec<String>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT file_paths_json FROM payloads WHERE entry_id = ?1",
            params![id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten();
    json.and_then(|j| serde_json::from_str(&j).ok())
}

fn handle_update_text(conn: &mut Connection, id: i64, text: &str) -> Result<bool> {
    let kind: Option<i64> = conn
        .query_row("SELECT kind FROM entries WHERE id = ?1", params![id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(kind) = kind else {
        return Ok(false);
    };
    if kind != 0 && kind != 3 {
        return Ok(false);
    }
    let rebuilt = NewEntry::from_text(text.to_string());
    let other: Option<i64> = conn
        .query_row(
            "SELECT id FROM entries WHERE content_hash = ?1 AND id != ?2",
            params![rebuilt.content_hash, id],
            |r| r.get(0),
        )
        .optional()?;
    if other.is_some() {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE entries SET preview = ?2, content_hash = ?3 WHERE id = ?1",
        params![id, rebuilt.preview, rebuilt.content_hash],
    )?;
    tx.execute(
        "UPDATE payloads SET full_text = ?2, pinyin_blob = ?3 WHERE entry_id = ?1",
        params![id, text, clipx_core::pinyin::to_pinyin_blob(text)],
    )?;
    tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![id])?;
    tx.execute(
        "INSERT INTO entries_fts (entry_id, text) VALUES (?1, ?2)",
        params![id, text],
    )?;
    tx.commit()?;
    Ok(true)
}

fn handle_list_sources(conn: &Connection) -> Vec<String> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT source_app FROM entries
         WHERE source_app IS NOT NULL AND source_app != ''
         ORDER BY source_app COLLATE NOCASE",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistoryDump {
    version: u32,
    entries: Vec<HistoryDumpEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistoryDumpEntry {
    kind: i64,
    preview: String,
    pinned: bool,
    created_ms: i64,
    #[serde(default)]
    source_app: String,
    text: Option<String>,
    html: Option<String>,
    files: Option<Vec<String>>,
    ocr_text: Option<String>,
    #[serde(default)]
    image_png_b64: Option<String>,
}

fn handle_export_json(conn: &Connection, path: &str) -> Result<usize> {
    let metas = handle_list(conn, 100_000);
    let mut entries = Vec::with_capacity(metas.len());
    for m in &metas {
        let mut row = HistoryDumpEntry {
            kind: m.kind.as_i64(),
            preview: m.preview.clone(),
            pinned: m.pinned,
            created_ms: m.created_ms,
            source_app: m.source_app.clone(),
            text: None,
            html: None,
            files: None,
            ocr_text: None,
            image_png_b64: None,
        };
        match m.kind {
            EntryKind::Text | EntryKind::RichText => {
                row.text = handle_get_text(conn, m.id);
                row.html = handle_get_html(conn, m.id);
            }
            EntryKind::Files => {
                row.files = handle_get_files(conn, m.id);
            }
            EntryKind::Image => {
                row.ocr_text = handle_get_ocr(conn, m.id).and_then(|o| o.text);
                if let Some(img) = handle_get_image(conn, m.id) {
                    row.image_png_b64 = Some(b64_encode(&img.blob));
                }
            }
        }
        entries.push(row);
    }
    let n = entries.len();
    let dump = HistoryDump {
        version: 1,
        entries,
    };
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&dump)?)?;
    Ok(n)
}

fn handle_import_json(
    conn: &mut Connection,
    path: &str,
    limits: StoreLimits,
) -> Result<ImportStats> {
    let raw = std::fs::read_to_string(path)?;
    let dump: HistoryDump = serde_json::from_str(&raw)?;
    let mut rows = Vec::new();
    for e in dump.entries {
        let mut entry = match e.kind {
            1 => {
                let Some(b64) = e.image_png_b64.as_deref() else {
                    continue;
                };
                let Ok(blob) = b64_decode(b64) else {
                    continue;
                };
                NewEntry::from_image(blob, 0, 0, "image/png".into())
            }
            2 => NewEntry::from_files(e.files.unwrap_or_default()),
            3 => NewEntry::from_rich_text(e.text.unwrap_or_default(), e.html.unwrap_or_default()),
            _ => NewEntry::from_text(e.text.unwrap_or_else(|| e.preview.clone())),
        };
        entry.source_app = e.source_app;
        rows.push(MigrationRow {
            entry,
            created_ms: e.created_ms,
            ocr_text: e.ocr_text,
        });
    }
    handle_import_batch(conn, rows, limits)
}

fn b64_encode(bytes: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_decode(s: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let a = val(bytes[i]).ok_or_else(|| anyhow!("invalid b64"))?;
        let b = val(bytes[i + 1]).ok_or_else(|| anyhow!("invalid b64"))?;
        let c = if bytes[i + 2] == b'=' {
            0
        } else {
            val(bytes[i + 2]).ok_or_else(|| anyhow!("invalid b64"))?
        };
        let d = if bytes[i + 3] == b'=' {
            0
        } else {
            val(bytes[i + 3]).ok_or_else(|| anyhow!("invalid b64"))?
        };
        out.push((a << 2) | (b >> 4));
        if bytes[i + 2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if bytes[i + 3] != b'=' {
            out.push((c << 6) | d);
        }
        i += 4;
    }
    Ok(out)
}

fn handle_toggle_pin(conn: &Connection, id: i64) -> Option<bool> {
    let pinned: Option<i64> = conn
        .query_row(
            "SELECT pinned FROM entries WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let pinned = pinned?;
    let next = if pinned == 0 { 1 } else { 0 };
    match conn.execute(
        "UPDATE entries SET pinned = ?2 WHERE id = ?1",
        params![id, next],
    ) {
        Ok(_) => Some(next == 1),
        Err(_) => None,
    }
}

fn handle_touch(conn: &Connection, id: i64, reorder: bool) -> bool {
    let now = now_ms();
    // 列是 NOT NULL（schema + 迁移保证），裸列即可；ORDER BY 同理忌 COALESCE
    //（规划器认不出索引列，会退化成 filesort——已实测踩坑）。
    let sql = if reorder {
        "UPDATE entries SET created_ms = ?2, use_count = use_count + 1, last_used_ms = ?2 WHERE id = ?1"
    } else {
        "UPDATE entries SET use_count = use_count + 1, last_used_ms = ?2 WHERE id = ?1"
    };
    conn.execute(sql, params![id, now])
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// 历史保留期限：清掉 cutoff_ms 之前的条目，返回删除条数。
/// 伴生行同步清理：FTS 与 payloads 显式删（FTS 不是 CASCADE 表），
/// payload_search 走 entries 外键级联（open 时 FOREIGN_KEYS=ON）。
fn handle_enforce_retention(conn: &Connection, cutoff_ms: i64) -> usize {
    let _ = conn.execute(
        "DELETE FROM entries_fts WHERE entry_id IN (SELECT id FROM entries WHERE created_ms < ?1)",
        params![cutoff_ms],
    );
    let _ = conn.execute(
        "DELETE FROM payloads WHERE entry_id IN (SELECT id FROM entries WHERE created_ms < ?1)",
        params![cutoff_ms],
    );
    conn.execute("DELETE FROM entries WHERE created_ms < ?1", params![cutoff_ms])
        .unwrap_or(0) as usize
}

/// WPF 迁移批量导入：老库按时间升序送入（同 hash 保留更新的），
/// 已存在（含 clipx 自身历史）的 content_hash 直接跳过不覆盖。
fn handle_import_batch(
    conn: &mut Connection,
    rows: Vec<MigrationRow>,
    _limits: StoreLimits,
) -> Result<ImportStats> {
    let tx = conn.transaction()?;
    let mut stats = ImportStats::default();
    for row in rows {
        let exists: Option<i64> = tx
            .query_row(
                "SELECT id FROM entries WHERE content_hash = ?1",
                [&row.entry.content_hash],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            stats.skipped_dup += 1;
            continue;
        }
        insert_entry_at(&tx, &row.entry, row.created_ms)?;
        if let Some(ocr) = row.ocr_text.as_deref().filter(|t| !t.trim().is_empty()) {
            if row.entry.kind == EntryKind::Image {
                tx.execute(
                    "UPDATE entries SET ocr_state = 2 WHERE id = (SELECT id FROM entries WHERE content_hash = ?1)",
                    [&row.entry.content_hash],
                )?;
                tx.execute(
                    "UPDATE payloads SET ocr_text = ?2, pinyin_blob = ?3
                     WHERE entry_id = (SELECT id FROM entries WHERE content_hash = ?1)",
                    params![
                        row.entry.content_hash,
                        ocr,
                        clipx_core::pinyin::to_pinyin_blob(ocr)
                    ],
                )?;
                tx.execute(
                    "INSERT INTO entries_fts (entry_id, ocr) VALUES (
                        (SELECT id FROM entries WHERE content_hash = ?1), ?2)",
                    params![row.entry.content_hash, ocr],
                )?;
            }
        }
        stats.inserted += 1;
    }
    // 迁移不裁剪（验收：WPF 历史无丢失）；容量上限在后续新条目插入时自然滚动淘汰
    tx.commit()?;
    Ok(stats)
}

/// 指定 created_ms 的插入（迁移路径）；正常采集走 upsert_entry（now + bump 语义）。
fn insert_entry_at(tx: &Transaction, entry: &NewEntry, created_ms: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO entries (kind, preview, content_hash, pinned, ocr_state, created_ms, source_app)
         VALUES (?1, ?2, ?3, 0, 0, ?4, ?5)",
        params![
            entry.kind.as_i64(),
            entry.preview,
            entry.content_hash,
            created_ms,
            entry.source_app
        ],
    )?;
    let id = tx.last_insert_rowid();
    insert_payload(tx, id, &entry.payload)?;
    Ok(())
}

/// 载荷写入（insert_entry_at / upsert_entry 共用）
fn insert_payload(tx: &Transaction, id: i64, payload: &Payload) -> Result<()> {
    match payload {
        Payload::Text { full } => {
            tx.execute(
                "INSERT INTO payloads (entry_id, full_text, pinyin_blob) VALUES (?1, ?2, ?3)",
                params![id, full, clipx_core::pinyin::to_pinyin_blob(full)],
            )?;
            tx.execute(
                "INSERT INTO entries_fts (entry_id, text) VALUES (?1, ?2)",
                params![id, full],
            )?;
        }
        Payload::RichText { full, html } => {
            tx.execute(
                "INSERT INTO payloads (entry_id, full_text, html, pinyin_blob) VALUES (?1, ?2, ?3, ?4)",
                params![id, full, html, clipx_core::pinyin::to_pinyin_blob(full)],
            )?;
            tx.execute(
                "INSERT INTO entries_fts (entry_id, text) VALUES (?1, ?2)",
                params![id, full],
            )?;
        }
        Payload::Image {
            blob,
            width,
            height,
            mime,
            thumb,
            thumb_w,
            thumb_h,
        } => {
            tx.execute(
                "INSERT INTO payloads (entry_id, image_blob, image_w, image_h, image_mime,
                                       thumb_blob, thumb_w, thumb_h)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, blob, width, height, mime, thumb, thumb_w, thumb_h],
            )?;
        }
        Payload::Files { paths } => {
            let joined = paths.join("\n");
            let json = serde_json::to_string(paths)?;
            let (thumb, thumb_w, thumb_h) = clipx_core::make_file_list_thumbnail(paths);
            // 图片型文件留一份原图（≤4MiB）：采集源往往是别人的临时目录，文件很快被清掉，
            // 只存路径会导致条目永久退化成 OCR 文字（用户 2026-12-29 报障）。
            let kept = clipx_core::first_image_file_copy(paths);
            let (img_blob, img_w, img_h, img_mime) = match kept {
                Some((blob, w, h, mime)) => (blob, w as i64, h as i64, mime),
                None => (Vec::new(), 0i64, 0i64, String::new()),
            };
            tx.execute(
                "INSERT INTO payloads (entry_id, full_text, file_paths_json, pinyin_blob,
                                       thumb_blob, thumb_w, thumb_h,
                                       image_blob, image_w, image_h, image_mime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    joined,
                    json,
                    clipx_core::pinyin::to_pinyin_blob(&joined),
                    thumb,
                    thumb_w as i64,
                    thumb_h as i64,
                    img_blob,
                    img_w,
                    img_h,
                    img_mime,
                ],
            )?;
            tx.execute(
                "INSERT INTO entries_fts (entry_id, text) VALUES (?1, ?2)",
                params![id, joined],
            )?;
            // 文件条目中的图片自动进入 OCR 队列（逐路径记录，独立状态/行框）。
            for path in paths {
                if clipx_core::path_looks_like_image(path) {
                    tx.execute(
                        "INSERT OR IGNORE INTO file_ocr (entry_id, path, state, updated_ms)
                         VALUES (?1, ?2, 0, 0)",
                        params![id, path],
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn handle_get_meta(conn: &Connection, id: i64) -> Option<EntryMeta> {
    select_metas(
        conn,
        &format!("SELECT {META_COLS} FROM entries WHERE id = ?1"),
        params![id],
    )
    .into_iter()
    .next()
}

fn handle_get_latest_meta(conn: &Connection) -> Option<EntryMeta> {
    select_metas(
        conn,
        &format!("SELECT {META_COLS} FROM entries ORDER BY created_ms DESC, id DESC LIMIT 1"),
        [],
    )
    .into_iter()
    .next()
}

fn handle_get_thumb(conn: &Connection, id: i64) -> Option<ThumbRow> {
    conn.query_row(
        "SELECT thumb_blob, thumb_w, thumb_h FROM payloads
         WHERE entry_id = ?1 AND thumb_blob IS NOT NULL AND length(thumb_blob) > 0",
        params![id],
        |r| {
            Ok(ThumbRow {
                blob: r.get(0)?,
                w: r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u32,
                h: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u32,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

fn handle_get_image(conn: &Connection, id: i64) -> Option<ImageRow> {
    conn.query_row(
        "SELECT image_blob, image_w, image_h, image_mime FROM payloads
         WHERE entry_id = ?1 AND image_blob IS NOT NULL",
        params![id],
        |r| {
            Ok(ImageRow {
                blob: r.get(0)?,
                w: r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u32,
                h: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u32,
                mime: r
                    .get::<_, Option<String>>(3)?
                    .unwrap_or_else(|| "image/png".into()),
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

fn handle_get_ocr_text(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT p.ocr_text FROM payloads p JOIN entries e ON e.id = p.entry_id
         WHERE e.id = ?1 AND e.kind IN (1, 2)",
        params![id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
}

fn handle_get_ocr(conn: &Connection, id: i64) -> Option<OcrRow> {
    // ocr_boxes 列在 v7 加入； defenses：旧库迁移失败时仍按无框返回（列缺失则整体 None 会吞行，
    // 故先查列存在性，缺失走降级查询）。
    let has_boxes: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('payloads') WHERE name = 'ocr_boxes'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false);
    if !has_boxes {
        return conn
            .query_row(
                "SELECT ocr_state, ocr_text FROM entries e
                 LEFT JOIN payloads p ON p.entry_id = e.id
                 WHERE e.id = ?1 AND e.kind = 1",
                params![id],
                |r| {
                    Ok(OcrRow {
                        state: r.get(0)?,
                        text: r.get::<_, Option<String>>(1)?,
                        boxes: None,
                    })
                },
            )
            .optional()
            .ok()
            .flatten();
    }
    conn.query_row(
        "SELECT ocr_state, ocr_text, ocr_boxes FROM entries e
         LEFT JOIN payloads p ON p.entry_id = e.id
         WHERE e.id = ?1 AND e.kind = 1",
        params![id],
        |r| {
            Ok(OcrRow {
                state: r.get(0)?,
                text: r.get::<_, Option<String>>(1)?,
                boxes: r.get::<_, Option<String>>(2)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// OCR 完成：写 ocr_text、置 state=2、重建该条 FTS（含 ocr 列）、拼音 blob 纳入 OCR 文本。
/// 纯文本路径不碰 ocr_boxes（框由 set_ocr_result 专管，避免文本更新清掉已框）。
fn handle_set_ocr_text(conn: &mut Connection, id: i64, text: &str) -> Result<()> {
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE entries SET ocr_state = 2 WHERE id = ?1 AND kind = 1",
        params![id],
    )?;
    if changed == 0 {
        tx.commit()?;
        return Ok(());
    }
    tx.execute(
        "UPDATE payloads SET ocr_text = ?2, pinyin_blob = ?3 WHERE entry_id = ?1",
        params![id, text, clipx_core::pinyin::to_pinyin_blob(text)],
    )?;
    if !text.trim().is_empty() {
        tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![id])?;
        tx.execute(
            "INSERT INTO entries_fts (entry_id, ocr) VALUES (?1, ?2)",
            params![id, text],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// OCR 完成（含行框）：boxes 原样落库（"[]"=已处理无框，NULL 仅属于 v7 前旧行）。
/// text 为空时 FTS 跳过（沿用旧语义），但 boxes 照写（回填收敛标记）。
fn handle_set_ocr_result(conn: &mut Connection, id: i64, text: &str, boxes: &str) -> Result<()> {
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE entries SET ocr_state = 2 WHERE id = ?1 AND kind = 1",
        params![id],
    )?;
    if changed == 0 {
        tx.commit()?;
        return Ok(());
    }
    tx.execute(
        "UPDATE payloads SET ocr_text = ?2, ocr_boxes = ?3, pinyin_blob = ?4 WHERE entry_id = ?1",
        params![
            id,
            text,
            // 原样落库："[]"=已处理无框；NULL 只属于 v7 前旧行（回填收敛标记）。
            Some(boxes.to_string()),
            clipx_core::pinyin::to_pinyin_blob(text)
        ],
    )?;
    if !text.trim().is_empty() {
        tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![id])?;
        tx.execute(
            "INSERT INTO entries_fts (entry_id, ocr) VALUES (?1, ?2)",
            params![id, text],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn handle_get_file_ocr(conn: &Connection, entry_id: i64, path: &str) -> Option<OcrRow> {
    conn.query_row(
        "SELECT state, text, boxes FROM file_ocr WHERE entry_id = ?1 AND path = ?2",
        params![entry_id, path],
        |r| {
            Ok(OcrRow {
                state: r.get(0)?,
                text: r.get::<_, Option<String>>(1)?,
                boxes: r.get::<_, Option<String>>(2)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// 文件图片 OCR 完成：更新该路径行，并把该条目所有完成图片的文本聚合进
/// payloads.ocr_text / pinyin_blob / FTS（搜索与预览/OCR 粘贴共用）。
fn handle_set_file_ocr_result(
    conn: &mut Connection,
    entry_id: i64,
    path: &str,
    text: &str,
    boxes: &str,
) -> Result<()> {
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "UPDATE file_ocr SET state = 2, text = ?3, boxes = ?4, updated_ms = ?5
         WHERE entry_id = ?1 AND path = ?2",
        params![entry_id, path, text, boxes, clipx_core::now_ms()],
    )?;
    if changed > 0 {
        rebuild_file_ocr_aggregate(&tx, entry_id)?;
    }
    tx.commit()?;
    Ok(())
}

fn rebuild_file_ocr_aggregate(tx: &Transaction, entry_id: i64) -> Result<()> {
    let payload: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT full_text, file_paths_json FROM payloads WHERE entry_id = ?1",
            params![entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((full_text, paths_json)) = payload else {
        return Ok(());
    };
    let paths: Vec<String> = paths_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default();
    let mut stmt = tx.prepare(
        "SELECT path, text FROM file_ocr
         WHERE entry_id = ?1 AND state = 2 AND text IS NOT NULL AND trim(text) <> ''",
    )?;
    let mut by_path: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let rows = stmt.query_map(params![entry_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows.flatten() {
        by_path.insert(row.0, row.1);
    }
    drop(stmt);
    let mut parts: Vec<String> = Vec::new();
    for p in &paths {
        if let Some(t) = by_path.get(p) {
            if !t.trim().is_empty() {
                parts.push(t.clone());
            }
        }
    }
    let aggregated = parts.join("\n");
    let paths_text = full_text.unwrap_or_default();
    let pinyin_blob = if aggregated.trim().is_empty() {
        clipx_core::pinyin::to_pinyin_blob(&paths_text)
    } else if paths_text.trim().is_empty() {
        clipx_core::pinyin::to_pinyin_blob(&aggregated)
    } else {
        clipx_core::pinyin::to_pinyin_blob(&format!("{paths_text}\n{aggregated}"))
    };
    tx.execute(
        "UPDATE payloads SET ocr_text = ?2, pinyin_blob = ?3 WHERE entry_id = ?1",
        params![entry_id, aggregated.clone(), pinyin_blob],
    )?;
    tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![entry_id])?;
    tx.execute(
        "INSERT INTO entries_fts (entry_id, text, ocr) VALUES (?1, ?2, ?3)",
        params![entry_id, paths_text, aggregated],
    )?;
    Ok(())
}

fn handle_file_ocr_backfill(conn: &Connection, limit: i64) -> Vec<(i64, String)> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT f.entry_id, f.path FROM file_ocr f
         JOIN entries e ON e.id = f.entry_id
         WHERE f.state IN (0, 1)
         ORDER BY e.created_ms DESC, f.path ASC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![limit], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    }) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

fn handle_ocr_backfill(conn: &Connection, limit: i64) -> Vec<i64> {
    // v7 前旧行（state=2 但框为 NULL）一次性补框，之后收敛（worker 落 "[]" 标记）。
    let Ok(mut stmt) = conn.prepare(
        "SELECT e.id FROM entries e
         LEFT JOIN payloads p ON p.entry_id = e.id
         WHERE e.kind = 1 AND (e.ocr_state IN (0, 1)
            OR (e.ocr_state = 2 AND p.ocr_boxes IS NULL))
         ORDER BY e.created_ms DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![limit], |r| r.get::<_, i64>(0)) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

fn handle_clear_all(conn: &mut Connection) -> usize {
    let Ok(tx) = conn.transaction() else {
        return 0;
    };
    let _ = tx.execute("DELETE FROM entries_fts", []);
    let _ = tx.execute("DELETE FROM payloads", []);
    let n = tx.execute("DELETE FROM entries", []).unwrap_or(0);
    if tx.commit().is_err() {
        return 0;
    }
    n as usize
}

/// 只删非固定行（pinned=0）：FTS/载荷与窄表（触发器跟随 payloads）同步清理，置顶保留。
fn handle_clear_unpinned(conn: &mut Connection) -> usize {
    let Ok(tx) = conn.transaction() else {
        return 0;
    };
    let _ = tx.execute(
        "DELETE FROM entries_fts WHERE entry_id IN (SELECT id FROM entries WHERE pinned = 0)",
        [],
    );
    let _ = tx.execute(
        "DELETE FROM payloads WHERE entry_id IN (SELECT id FROM entries WHERE pinned = 0)",
        [],
    );
    let n = tx
        .execute("DELETE FROM entries WHERE pinned = 0", [])
        .unwrap_or(0);
    if tx.commit().is_err() {
        return 0;
    }
    n as usize
}

fn handle_delete(conn: &mut Connection, id: i64) -> bool {
    let Ok(tx) = conn.transaction() else {
        return false;
    };
    let _ = tx.execute("DELETE FROM entries_fts WHERE entry_id = ?1", params![id]);
    let n = tx
        .execute("DELETE FROM entries WHERE id = ?1", params![id])
        .unwrap_or(0);
    tx.commit().is_ok() && n > 0
}

fn select_metas(conn: &Connection, sql: &str, p: impl rusqlite::Params) -> Vec<EntryMeta> {
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(p, |r| {
        let kind: i64 = r.get(1)?;
        Ok(EntryMeta {
            id: r.get(0)?,
            kind: EntryKind::from_i64(kind).unwrap_or(EntryKind::Text),
            preview: r.get(2)?,
            pinned: r.get(3)?,
            created_ms: r.get(4)?,
            source_app: r.get::<_, String>(5).unwrap_or_default(),
            use_count: r.get::<_, i64>(6).unwrap_or(0),
            last_used_ms: r.get::<_, i64>(7).unwrap_or(0),
        })
    }) else {
        return Vec::new();
    };
    rows.filter_map(|r| r.ok()).collect()
}

/// 仅 ASCII 字母数字走 FTS 前缀匹配（英文词/数字）；中文与拼音走 LIKE 子串。
fn build_fts_query(query: &str) -> Option<String> {
    if !query.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
        return None;
    }
    let tokens: Vec<String> = query
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn like_pattern(q: &str) -> String {
    let mut s = String::from("%");
    for c in q.chars() {
        match c {
            '\\' | '%' | '_' => {
                s.push('\\');
                s.push(c);
            }
            _ => s.push(c),
        }
    }
    s.push('%');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("clipx.db"), StoreLimits::default()).unwrap();
        (store, dir)
    }

    fn temp_store_with_limits(limits: StoreLimits) -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("clipx.db"), limits).unwrap();
        (store, dir)
    }

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::new(w, h);
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    /// 文件型条目里的图片要留一份原图：源文件（输入法临时目录）被清理后，
    /// 预览还能显示真图，而不是退化成 OCR 文字（2026-12-29 用户报障）。
    #[test]
    fn files_payload_keeps_image_copy_for_later_preview() {
        let (store, keep) = temp_store();
        let dir = keep.path().join("WeTypeClipboardTmp");
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("1798308018079_d.png");
        let bytes = tiny_png(120, 60);
        std::fs::write(&png, &bytes).unwrap();
        let path = png.to_string_lossy().to_string();

        let outcome = store
            .insert(NewEntry::from_files(vec![path.clone()]))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!("首次复制文件必须插入");
        };
        let row = store.get_image(id).expect("文件图片条目要留档原图");
        assert_eq!(row.blob, bytes, "留档应是原图字节");
        assert_eq!((row.w, row.h), (120, 60));
        assert_eq!(row.mime, "image/png");
        assert!(store.get_thumb(id).map(|t| !t.blob.is_empty()).unwrap_or(false));

        // 源文件被清理后，留档依然在（预览兜底的事实基础）。
        std::fs::remove_file(&png).unwrap();
        let again = store.get_image(id).expect("源文件没了也要能从库里取原图");
        assert_eq!((again.w, again.h), (120, 60));

        // 纯文本型文件不留图，别白占空间（行仍在，但没有图数据）。
        let txt = dir.join("note.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let InsertOutcome::Inserted(tid) = store
            .insert(NewEntry::from_files(vec![txt.to_string_lossy().to_string()]))
            .unwrap()
        else {
            panic!("必须插入");
        };
        let empty = store
            .get_image(tid)
            .map(|r| r.blob.is_empty() && r.w == 0)
            .unwrap_or(true);
        assert!(empty, "非图片文件不该留原图");
    }

    #[test]
    fn insert_and_list_roundtrip() {        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_text("第一条记录".into()))
            .unwrap();
        assert!(matches!(outcome, InsertOutcome::Inserted(_)));

        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].preview, "第一条记录");
        assert!(!rows[0].pinned);
    }

    #[test]
    fn search_inline_modes_filter_and_escape_wildcards() {
        let (store, _keep) = temp_store();
        for text in [
            "github.com/foo",
            "visit github.com/foo",
            "my_github",
            "myxgithub",
        ] {
            store.insert(NewEntry::from_text(text.into())).unwrap();
        }
        let prefix = store.search_inline("github", 10, "prefix");
        assert_eq!(prefix.len(), 1, "prefix 模式只返回 preview 开头命中");
        assert!(prefix[0].preview.starts_with("github"));
        let smart = store.search_inline("github.com", 10, "smart");
        assert_eq!(smart.len(), 2, "宽召回保留包含命中，前缀排前");
        assert!(smart[0].preview.starts_with("github.com"));
        // `_` 是行内允许字符，必须按字面量匹配而不是 LIKE 通配符。
        let under = store.search_inline("my_", 10, "prefix");
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].preview, "my_github");
    }

    #[test]
    fn duplicate_content_bumps_to_top() {
        let (store, _keep) = temp_store();
        store.insert(NewEntry::from_text("same".into())).unwrap();
        store.insert(NewEntry::from_text("other".into())).unwrap();
        thread::sleep(Duration::from_millis(5));

        let outcome = store.insert(NewEntry::from_text("same".into())).unwrap();
        assert!(matches!(outcome, InsertOutcome::Bumped(_)));

        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].preview, "same");
    }

    #[test]
    fn same_text_across_kinds_collapses_to_newest() {
        // 终端纯文本 vs 浏览器富文本同文：旧行删除、新行置顶，不堆重复。
        let (store, _keep) = temp_store();
        let InsertOutcome::Inserted(text_id) =
            store.insert(NewEntry::from_text("root".into())).unwrap()
        else {
            panic!()
        };
        store.insert(NewEntry::from_text("other".into())).unwrap();
        thread::sleep(Duration::from_millis(5));

        let outcome = store
            .insert(NewEntry::from_rich_text("root".into(), "<b>root</b>".into()))
            .unwrap();
        let InsertOutcome::Inserted(new_id) = outcome else {
            panic!("跨 kind 应删除旧行重新插入，got {outcome:?}")
        };
        assert_ne!(new_id, text_id);
        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, new_id);
        assert_eq!(rows[0].kind, EntryKind::RichText);
        // HTML 载荷随新行走。
        assert_eq!(
            store.get_html(new_id).as_deref(),
            Some("<b>root</b>")
        );
        assert!(store.get_text(text_id).is_none());
    }

    #[test]
    fn recopy_rich_text_with_different_html_replaces() {
        // 同源重抄（HTML 包装微差）：不堆行，旧行删除、新行置顶。
        let (store, _keep) = temp_store();
        store
            .insert(NewEntry::from_rich_text("x".into(), "<b>x</b>".into()))
            .unwrap();
        thread::sleep(Duration::from_millis(5));
        let outcome = store
            .insert(NewEntry::from_rich_text("x".into(), "<i>x</i>".into()))
            .unwrap();
        assert!(matches!(outcome, InsertOutcome::Inserted(_)));
        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 1);
        assert_eq!(store.get_html(rows[0].id).as_deref(), Some("<i>x</i>"));
    }

    #[test]
    fn dedup_collapse_keeps_pin() {
        // 被折叠的旧行若置顶，新行继承置顶（重抄不掉钉）。
        let (store, _keep) = temp_store();
        let InsertOutcome::Inserted(id) = store.insert(NewEntry::from_text("pin".into())).unwrap()
        else {
            panic!()
        };
        assert_eq!(store.toggle_pin(id), Some(true));
        store
            .insert(NewEntry::from_rich_text("pin".into(), "<b>pin</b>".into()))
            .unwrap();
        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].pinned);
    }

    #[test]
    fn clear_unpinned_keeps_pinned() {
        // issue #4：一键清理非固定项，置顶保留、可检索侧无残留。
        let (store, _keep) = temp_store();
        let InsertOutcome::Inserted(pinned_id) =
            store.insert(NewEntry::from_text("keep".into())).unwrap()
        else {
            panic!()
        };
        store.insert(NewEntry::from_text("drop1".into())).unwrap();
        store.insert(NewEntry::from_text("drop2".into())).unwrap();
        assert_eq!(store.toggle_pin(pinned_id), Some(true));
        let n = store.clear_unpinned();
        assert_eq!(n, 2);
        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, pinned_id);
        assert!(rows[0].pinned);
        assert!(store.search("drop1", None, 10).is_empty());
    }

    #[test]
    fn touch_moves_entry_to_top() {
        // 粘贴触顶（对齐 WPF TouchCopiedTime）：id 不变，时间刷新即置顶。
        let (store, _keep) = temp_store();
        let InsertOutcome::Inserted(a) = store.insert(NewEntry::from_text("a".into())).unwrap()
        else {
            panic!()
        };
        store.insert(NewEntry::from_text("b".into())).unwrap();
        thread::sleep(Duration::from_millis(5));
        assert!(store.touch(a));
        let rows = store.list_recent(100);
        assert_eq!(rows[0].id, a);
        assert!(!store.touch(999_999));
    }

    #[test]
    fn seed_fts_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clipx.db");

        {
            let store = Store::open(&path, StoreLimits::default()).unwrap();
            store.seed(300).unwrap();
            assert_eq!(store.list_recent(500).len(), 300);
        }

        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM entries_fts WHERE entries_fts MATCH 'fox'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 300);
        drop(conn);

        let store = Store::open(&path, StoreLimits::default()).unwrap();
        assert_eq!(store.list_recent(500).len(), 300);
    }

    #[test]
    fn list_thumbs_returns_only_images_ordered_by_recency() {
        let (store, _keep) = temp_store();
        let text = store
            .insert(NewEntry::from_text("文本无缩略图".into()))
            .unwrap();
        assert!(matches!(text, InsertOutcome::Inserted(_)));

        let mut image_ids = Vec::new();
        for i in 0..3 {
            let png = tiny_png(100 + i, 40);
            let outcome = store
                .insert(NewEntry::from_image(png, 100 + i, 40, "image/png".into()))
                .unwrap();
            let InsertOutcome::Inserted(id) = outcome else {
                panic!()
            };
            image_ids.push(id);
            thread::sleep(Duration::from_millis(5));
        }

        let thumbs = store.list_thumbs(100);
        assert_eq!(thumbs.len(), 3);
        let ids: Vec<i64> = thumbs.iter().map(|(id, _)| *id).collect();
        // 最新优先
        assert_eq!(ids, image_ids.iter().rev().copied().collect::<Vec<_>>());
        assert!(thumbs.iter().all(|(_, t)| !t.blob.is_empty()));
    }

    #[test]
    fn search_by_substring_and_pinyin() {
        let (store, _keep) = temp_store();
        store
            .insert(NewEntry::from_text("你好世界".into()))
            .unwrap();
        store
            .insert(NewEntry::from_text("部署 dev 环境".into()))
            .unwrap();
        store
            .insert(NewEntry::from_text("hello world".into()))
            .unwrap();

        // 中文包含
        assert_eq!(store.search("世界", None, 10).len(), 1);
        assert_eq!(store.search("环境", None, 10).len(), 1);
        // 拼音全拼前缀
        assert_eq!(store.search("niha", None, 10).len(), 1);
        assert_eq!(store.search("shijie", None, 10).len(), 1);
        // 拼音首字母
        assert_eq!(store.search("nh", None, 10).len(), 1);
        assert_eq!(store.search("bushu", None, 10).len(), 1);
        assert_eq!(store.search("bs", None, 10).len(), 1);
        // 英文前缀（FTS text 列）
        assert_eq!(store.search("hell", None, 10).len(), 1);
        // 短查询不得误伤无关条目（「ti」不是 hello / 你好 的子串或拼音）
        assert!(store.search("ti", None, 10).is_empty());
        // 无命中
        assert!(store.search("不存在的词条", None, 10).is_empty());
        // like 转义：% 字面量不爆炸
        assert!(store.search("%", None, 10).is_empty());
    }

    #[test]
    fn search_spaces_are_and_tokens() {
        let (store, _keep) = temp_store();
        for t in [
            "ai-edu-dataset",
            "青松AI教育数字化平台.pdf",
            "马春天.pdf",
            "萍姐的会议纪要",
        ] {
            store.insert(NewEntry::from_text(t.into())).unwrap();
        }

        // 空格分词 = 交集：两段都命中才有结果，且顺序无关。
        assert_eq!(store.search("ai edu", None, 10).len(), 1);
        assert_eq!(store.search("edu ai", None, 10).len(), 1);
        assert_eq!(store.search("青松 平台", None, 10).len(), 1);
        // 一段拼音一段字面混搭，同样按交集算。
        assert_eq!(store.search("qingsong 平台", None, 10).len(), 1);
        // 不完全音节：blob 是连写串，任意子串都算命中（"chuntia" 跨「春天」的音节边界）
        assert_eq!(store.search("chuntia", None, 10).len(), 1);
        assert_eq!(store.search("pingj", None, 10).len(), 1);
        // 交集为空 ⇒ 无结果。此前整串进一个 LIKE，带空格必然 0 结果，
        // 分不出「真的没交集」和「整串没出现」；现在两个反例都要走通。
        assert!(store.search("ai zzz", None, 10).is_empty());
        assert!(store.search("qingsong 不存在", None, 10).is_empty());
        // 前后多余空白不影响
        assert_eq!(store.search("  ai   edu  ", None, 10).len(), 1);
    }

    #[test]
    fn search_keeps_deep_and_source_filters() {
        let (store, _keep) = temp_store();
        store
            .insert(NewEntry::from_text("开头 尾部关键词".into()))
            .unwrap();
        // preview 只留首行前 120 字，命中落在 full_text 深处 ⇒ 只有深搜能捞到
        let mut long = "前".repeat(400);
        long.push_str("中间藏着深水区");
        store.insert(NewEntry::from_text(long)).unwrap();

        assert_eq!(store.search_ex("深水区", None, None, true, 10).len(), 1);
        // 深搜 + 分词：两个 token 都得命中
        assert_eq!(store.search_ex("深水 深水区", None, None, true, 10).len(), 1);
        assert!(store.search_ex("深水区 不存在", None, None, true, 10).is_empty());
        // 浅搜确认 deep 开关仍生效（preview 被截断，捞不到深处）
        assert!(store.search_ex("深水区", None, None, false, 10).is_empty());
        // 来源过滤与分词条件并存
        assert_eq!(store.search_ex("开头 尾部", None, None, false, 10).len(), 1);
        assert_eq!(
            store
                .search_ex("开头 尾部", None, Some("不存在的来源"), false, 10)
                .len(),
            0
        );
    }

    #[test]
    fn search_with_kind_filter() {
        let (store, _keep) = temp_store();
        store
            .insert(NewEntry::from_text("text item".into()))
            .unwrap();

        assert_eq!(store.search("", Some(EntryKind::Text), 10).len(), 1);
        assert_eq!(store.search("", Some(EntryKind::Image), 10).len(), 0);
        assert_eq!(store.search("text", Some(EntryKind::Image), 10).len(), 0);
    }

    #[test]
    fn get_text_and_delete() {
        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_text("完整正文内容".into()))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        assert_eq!(store.get_text(id).as_deref(), Some("完整正文内容"));
        assert!(store
            .update_text(id, "改后的正文".into())
            .unwrap());
        assert_eq!(store.get_text(id).as_deref(), Some("改后的正文"));
        assert_eq!(store.list_recent(10)[0].preview, "改后的正文");
        assert!(store.delete(id));
        assert_eq!(store.get_text(id), None);
        assert!(store.list_recent(10).is_empty());
        assert!(!store.delete(id));
    }

    #[test]
    fn v1_migration_backfills_pinyin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clipx.db");

        {
            // 手工构造 v1 库（无拼音）
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE entries (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, preview TEXT NOT NULL,
                    content_hash TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
                    ocr_state INTEGER NOT NULL DEFAULT 0, created_ms INTEGER NOT NULL);
                CREATE UNIQUE INDEX idx_entries_hash ON entries(content_hash);
                CREATE INDEX idx_entries_order ON entries(pinned DESC, created_ms DESC);
                CREATE TABLE payloads (entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                    full_text TEXT, image_blob BLOB, image_w INTEGER, image_h INTEGER, image_mime TEXT,
                    thumb_blob BLOB, thumb_w INTEGER, thumb_h INTEGER, file_paths_json TEXT);
                CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, pinyin, ocr);
                INSERT INTO entries (kind, preview, content_hash, created_ms) VALUES (0, '你好世界', 'h1', 1000);
                INSERT INTO payloads (entry_id, full_text) VALUES (1, '你好世界');
                INSERT INTO entries_fts (entry_id, text) VALUES (1, '你好世界');
                PRAGMA user_version = 1;
                "#,
            )
            .unwrap();
        }

        let store = Store::open(&path, StoreLimits::default()).unwrap();
        // 迁移后拼音可查
        assert_eq!(store.search("nihaoshijie", None, 10).len(), 1);
        assert_eq!(store.search("nh", None, 10).len(), 1);
        // 旧数据仍在
        assert_eq!(store.list_recent(10).len(), 1);
    }

    #[test]
    fn v7_to_v8_migration_builds_search_table_and_keeps_triggers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clipx.db");

        {
            // 手工构造 v7 库：结构齐全，唯独没有 payload_search（v8 才引入）
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE entries (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, preview TEXT NOT NULL,
                    content_hash TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
                    ocr_state INTEGER NOT NULL DEFAULT 2, created_ms INTEGER NOT NULL,
                    source_app TEXT NOT NULL DEFAULT '');
                CREATE UNIQUE INDEX idx_entries_hash ON entries(content_hash);
                CREATE INDEX idx_entries_order ON entries(pinned DESC, created_ms DESC);
                CREATE TABLE payloads (entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                    full_text TEXT, html TEXT, image_blob BLOB, image_w INTEGER, image_h INTEGER, image_mime TEXT,
                    thumb_blob BLOB, thumb_w INTEGER, thumb_h INTEGER, file_paths_json TEXT,
                    pinyin_blob TEXT, ocr_text TEXT, ocr_boxes TEXT);
                CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, ocr);
                INSERT INTO entries (id, kind, preview, content_hash, created_ms)
                    VALUES (1, 0, '部署说明', 'h1', 1000);
                INSERT INTO payloads (entry_id, full_text, pinyin_blob) VALUES (1, '部署说明', 'bushuosh bs');
                PRAGMA user_version = 7;
                "#,
            )
            .unwrap();
        }

        let store = Store::open(&path, StoreLimits::default()).unwrap();

        // 先确认窄表本身建起来了（表没建的话下面必然全空）
        let conn = Connection::open(&path).unwrap();
        let has: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'payload_search'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has, 1, "payload_search 未建立");
        let n0: i64 = conn
            .query_row("SELECT COUNT(*) FROM payload_search", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n0, 1, "迁移回填条数不对");

        // 迁移回填后，旧行的拼音走新窄表也能命中。
        // 选词注意：blob 是 bushu**shu**oming（pinyin 把多音字「说」取成 shu），
        // 所以取 "bushu" 这一段；用 "bushuo" 是测例选词问题，不是检索语义问题。
        assert_eq!(store.search("bushu", None, 10).len(), 1);
        // 深搜仍回到 payloads（full_text）取
        assert_eq!(store.search_ex("部署", None, None, true, 10).len(), 1);
        // 触发器同步：迁移之后新写入的条目必须立刻可搜（漏了这条，新条目会永远搜不到）
        store
            .insert(NewEntry::from_text("增量触发器校验".into()))
            .unwrap();
        assert_eq!(store.search("zengliang", None, 10).len(), 1);

        // 窄表确实建起来了，条数与可见条目一致
        let conn = Connection::open(&path).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM payload_search", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, store.list_recent(10).len() as i64);
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, SCHEMA_VERSION);
    }

    /// 真实库上的迁移 + 检索计时（手动跑，需要指向一份**未迁移**的库副本）：
    ///
    /// ```text
    /// CLIPX_MIGRATE_PROBE=<副本路径> cargo test -p clipx-store migration_on_real_db -- --ignored --nocapture
    /// ```
    ///
    /// 用途：确认升级迁移的耗时（迁移跑在 `Store::open` 的同步路径上 = 启动卡住多久），
    /// 以及窄表在真实数据上的检索收益。
    #[test]
    #[ignore]
    fn migration_on_real_db() {
        let Ok(path) = std::env::var("CLIPX_MIGRATE_PROBE") else {
            eprintln!("未设置 CLIPX_MIGRATE_PROBE，跳过");
            return;
        };
        let t = std::time::Instant::now();
        let store = Store::open(Path::new(&path), StoreLimits::default()).unwrap();
        println!("== 迁移 + 打开耗时 {:?}", t.elapsed());

        let t = std::time::Instant::now();
        let n = store.search("测试", None, 200).len();
        println!("== 首次搜索：{n} 命中，耗时 {:?}", t.elapsed());

        let t = std::time::Instant::now();
        let n = store.search("测试", None, 200).len();
        println!("== 二次搜索：{n} 命中，耗时 {:?}", t.elapsed());
    }

    #[test]
    fn v6_to_v7_migration_adds_ocr_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clipx.db");

        {
            // 手工构造 v6 库（有 source_app/ocr_text，无 ocr_boxes）
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE entries (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, preview TEXT NOT NULL,
                    content_hash TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
                    ocr_state INTEGER NOT NULL DEFAULT 2, created_ms INTEGER NOT NULL,
                    source_app TEXT NOT NULL DEFAULT '');
                CREATE UNIQUE INDEX idx_entries_hash ON entries(content_hash);
                CREATE INDEX idx_entries_order ON entries(pinned DESC, created_ms DESC);
                CREATE TABLE payloads (entry_id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                    full_text TEXT, html TEXT, image_blob BLOB, image_w INTEGER, image_h INTEGER, image_mime TEXT,
                    thumb_blob BLOB, thumb_w INTEGER, thumb_h INTEGER, file_paths_json TEXT,
                    pinyin_blob TEXT, ocr_text TEXT);
                CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, ocr);
                INSERT INTO entries (kind, preview, content_hash, created_ms) VALUES (1, 'img', 'img1', 1000);
                INSERT INTO payloads (entry_id, ocr_text, pinyin_blob) VALUES (1, '老图文字', 'laotuwenzi ltwz');
                INSERT INTO entries_fts (entry_id, ocr) VALUES (1, '老图文字');
                PRAGMA user_version = 6;
                "#,
            )
            .unwrap();
        }

        let store = Store::open(&path, StoreLimits::default()).unwrap();
        // 旧 OCR 文本仍可查，框为 NULL（= 未处理，回填会捞到补框）
        let ocr = store.get_ocr(1).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.text.as_deref(), Some("老图文字"));
        assert!(ocr.boxes.is_none());
        assert_eq!(store.list_ocr_backfill(100), vec![1]);
        assert_eq!(store.search_ex("老图", None, None, true, 10).len(), 1);
        // 新框可写回
        store.set_ocr_result(
            1,
            "老图文字".into(),
            r#"[{"text":"老图文字","x":0.0,"y":0.0,"w":1.0,"h":0.2}]"#.into(),
        );
        assert!(store
            .get_ocr(1)
            .unwrap()
            .boxes
            .as_deref()
            .unwrap_or_default()
            .contains("老图文字"));
    }

    #[test]
    fn trim_keeps_recent_within_max() {
        // max_items=2000：seed 2050 条应裁剪到 2000
        let (store, _keep) = temp_store_with_limits(StoreLimits {
            max_items: 2000,
            max_image_items: 150,
        });
        store.seed(2050).unwrap();
        assert_eq!(store.list_recent(3000).len(), 2000);
    }

    #[test]
    fn image_roundtrip_thumb_and_lazy_load() {
        let (store, _keep) = temp_store();
        let png = tiny_png(320, 120);
        let outcome = store
            .insert(NewEntry::from_image(
                png.clone(),
                320,
                120,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        let thumb = store.get_thumb(id).unwrap();
        assert!(!thumb.blob.is_empty());
        assert_eq!((thumb.w, thumb.h), (64, 24));

        let img = store.get_image(id).unwrap();
        assert_eq!(img.blob, png);
        assert_eq!((img.w, img.h), (320, 120));
        assert_eq!(img.mime, "image/png");

        // 文本条目没有图片负载
        let t = store.insert(NewEntry::from_text("纯文本".into())).unwrap();
        let InsertOutcome::Inserted(tid) = t else {
            panic!()
        };
        assert!(store.get_thumb(tid).is_none());
        assert!(store.get_image(tid).is_none());
    }

    #[test]
    fn file_image_entry_stores_thumbnail() {
        let (store, _keep) = temp_store();
        let dir = std::env::temp_dir().join("clipx-store-file-thumb");
        let _ = std::fs::create_dir_all(&dir);
        let png_path = dir.join("a.png");
        std::fs::write(&png_path, tiny_png(80, 40)).unwrap();
        let outcome = store
            .insert(NewEntry::from_files(vec![png_path.to_string_lossy().into()]))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };
        let thumb = store.get_thumb(id).expect("file image thumb");
        assert!(!thumb.blob.is_empty());
        assert_eq!((thumb.w, thumb.h), (64, 32));
        let thumbs = store.list_thumbs(10);
        assert!(thumbs.iter().any(|(i, _)| *i == id));
        let _ = std::fs::remove_file(&png_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn ocr_text_flow_and_search() {
        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_image(
                tiny_png(100, 40),
                100,
                40,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        // 初始：未处理 → 进入回填列表
        assert_eq!(store.list_ocr_backfill(100), vec![id]);
        store.mark_ocr_pending(id);
        assert_eq!(store.get_ocr(id).unwrap().state, 1);
        // pending（中断态）也应回填
        assert_eq!(store.list_ocr_backfill(100), vec![id]);

        store.set_ocr_result(id, "你好世界 hello".into(), "[]".into());
        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.text.as_deref(), Some("你好世界 hello"));
        assert_eq!(ocr.boxes.as_deref(), Some("[]"));
        // 完成后不再回填
        assert!(store.list_ocr_backfill(100).is_empty());

        // 默认浅搜只扫 preview/拼音；OCR 需深搜开关
        assert_eq!(store.search("世界", None, 10).len(), 0);
        assert_eq!(store.search_ex("世界", None, None, true, 10).len(), 1);
        assert_eq!(store.search_ex("shijie", None, None, true, 10).len(), 1);
        assert_eq!(store.search_ex("hello", None, None, true, 10).len(), 1);
        // 图片 kind 过滤仍生效
        assert_eq!(
            store.search_ex("世界", Some(EntryKind::Image), None, true, 10).len(),
            1
        );
        assert_eq!(
            store.search_ex("世界", Some(EntryKind::Text), None, true, 10).len(),
            0
        );
    }

    #[test]
    fn ocr_empty_text_marks_done_without_fts() {
        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_image(
                tiny_png(10, 10),
                10,
                10,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        store.set_ocr_result(id, String::new(), "[]".into());
        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.boxes.as_deref(), Some("[]"));
        assert!(store.list_ocr_backfill(100).is_empty());
    }

    #[test]
    fn ocr_boxes_roundtrip_and_text_path_keeps_boxes() {
        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_image(
                tiny_png(100, 40),
                100,
                40,
                "image/png".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        // 纯文本路径不碰框列：boxes 保持 NULL（= 未处理，回填仍会捞到）
        store.set_ocr_text(id, "第一行 hello".into());
        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert!(ocr.boxes.is_none());
        assert_eq!(store.list_ocr_backfill(100), vec![id]);

        // 新路径：文本 + 行框 JSON 一起落库，回填收敛
        let boxes = r#"[{"text":"第一行","x":0.1,"y":0.1,"w":0.5,"h":0.2}]"#;
        store.set_ocr_result(id, "第一行 hello".into(), boxes.into());
        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.boxes.as_deref(), Some(boxes));
        assert!(store.list_ocr_backfill(100).is_empty());

        // 空文本也照写框标记（不进 FTS），回填照样收敛
        store.set_ocr_result(id, String::new(), "[]".into());
        let ocr = store.get_ocr(id).unwrap();
        assert_eq!(ocr.state, 2);
        assert_eq!(ocr.boxes.as_deref(), Some("[]"));
        assert!(store.list_ocr_backfill(100).is_empty());
    }

    #[test]
    fn image_prune_keeps_recent_images_only() {
        let (store, _keep) = temp_store_with_limits(StoreLimits {
            max_items: 2000,
            max_image_items: 3,
        });
        let mut ids = Vec::new();
        for i in 0..5 {
            // 每张内容不同（尺寸递增）→ 不同 hash
            let png = tiny_png(100 + i, 40);
            let outcome = store
                .insert(NewEntry::from_image(png, 100 + i, 40, "image/png".into()))
                .unwrap();
            let InsertOutcome::Inserted(id) = outcome else {
                panic!()
            };
            ids.push(id);
            thread::sleep(Duration::from_millis(5));
        }
        let rows = store.list_recent(100);
        assert_eq!(rows.len(), 3);
        // 最旧的 2 张被裁掉
        let remaining: Vec<i64> = rows.iter().map(|r| r.id).collect();
        assert!(!remaining.contains(&ids[0]));
        assert!(!remaining.contains(&ids[1]));
        assert!(remaining.contains(&ids[4]));
    }

    #[test]
    fn richtext_roundtrip_search_and_paste_payload() {
        let (store, _keep) = temp_store();
        let outcome = store
            .insert(NewEntry::from_rich_text(
                "格式化标题 hello".into(),
                "<b>格式化标题 hello</b>".into(),
            ))
            .unwrap();
        let InsertOutcome::Inserted(id) = outcome else {
            panic!()
        };

        let meta = &store.list_recent(10)[0];
        assert_eq!(meta.kind, EntryKind::RichText);
        // 文本与 HTML 均可取回
        assert_eq!(store.get_text(id).as_deref(), Some("格式化标题 hello"));
        assert_eq!(
            store.get_html(id).as_deref(),
            Some("<b>格式化标题 hello</b>")
        );
        // 搜索走文本投影（子串 + 拼音）
        assert_eq!(store.search("标题", None, 10).len(), 1);
        assert_eq!(store.search("geshi", None, 10).len(), 1);
        // 「文本」筛选涵盖富文本
        assert_eq!(store.search("", Some(EntryKind::Text), 10).len(), 1);
        assert_eq!(store.search("", Some(EntryKind::Files), 10).len(), 0);
    }

    #[test]
    fn toggle_pin_sorts_first_and_survives_trim() {
        let (store, _keep) = temp_store_with_limits(StoreLimits {
            max_items: 3,
            max_image_items: 150,
        });
        for i in 0..4 {
            store
                .insert(NewEntry::from_text(format!("条目{i}")))
                .unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        // 最旧的条目 0 置顶
        let oldest = store.list_recent(10).last().unwrap().clone();
        assert!(store.toggle_pin(oldest.id).unwrap());
        // 再插一条触发裁剪到 3 条
        store.insert(NewEntry::from_text("新条目".into())).unwrap();

        let rows = store.list_recent(10);
        assert_eq!(rows.len(), 3);
        // 置顶条目在首位且未被裁剪
        assert_eq!(rows[0].id, oldest.id);
        assert!(rows[0].pinned);
        // 取消置顶
        assert!(!store.toggle_pin(oldest.id).unwrap());
        assert!(store.toggle_pin(99999).is_none());
    }

    #[test]
    fn import_batch_dedups_and_preserves_ocr_and_time() {
        let (store, _keep) = temp_store();
        // clipx 已有的内容（应被视为重复跳过）
        store.insert(NewEntry::from_text("已存在".into())).unwrap();

        let png = tiny_png(120, 60);
        let rows = vec![
            MigrationRow {
                entry: NewEntry::from_text("已存在".into()),
                created_ms: 1000,
                ocr_text: None,
            },
            MigrationRow {
                entry: NewEntry::from_text("老库文本".into()),
                created_ms: 2000,
                ocr_text: None,
            },
            MigrationRow {
                entry: NewEntry::from_image(png, 120, 60, "image/png".into()),
                created_ms: 3000,
                ocr_text: Some("老图 OCR 结果".into()),
            },
        ];
        let stats = store.import_batch(rows).unwrap();
        assert_eq!(stats.inserted, 2);
        assert_eq!(stats.skipped_dup, 1);

        // 原时间戳保留：老库文本（2000）比已存在（now）老 → 排在其后
        let metas = store.list_recent(10);
        let old_text = metas.iter().find(|m| m.preview == "老库文本").unwrap();
        assert_eq!(old_text.created_ms, 2000);

        // 老图 OCR 直达完成态且可搜
        let img_meta = metas.iter().find(|m| m.kind == EntryKind::Image).unwrap();
        assert_eq!(store.get_ocr(img_meta.id).unwrap().state, 2);
        assert_eq!(
            store.get_ocr(img_meta.id).unwrap().text.as_deref(),
            Some("老图 OCR 结果")
        );
        assert_eq!(store.search_ex("老图", None, None, true, 10).len(), 1);
    }

    #[test]
    fn source_app_filter_and_json_roundtrip() {
        let (store, dir) = temp_store();
        store
            .insert(NewEntry::from_text("来自记事本".into()).with_source("notepad"))
            .unwrap();
        store
            .insert(NewEntry::from_text("来自浏览器".into()).with_source("msedge"))
            .unwrap();
        assert_eq!(store.list_sources(), vec!["msedge", "notepad"]);
        assert_eq!(
            store
                .search_ex("", None, Some("notepad"), false, 10)
                .len(),
            1
        );
        assert_eq!(
            store.search_ex("浏览器", None, Some("msedge"), false, 10).len(),
            1
        );
        let path = dir.path().join("roundtrip.json");
        assert_eq!(store.export_json(&path).unwrap(), 2);
        let (store2, _keep) = temp_store();
        let st = store2.import_json(&path).unwrap();
        assert_eq!(st.inserted, 2);
        assert_eq!(store2.list_sources(), vec!["msedge", "notepad"]);
    }

    #[test]
    fn touch_bumps_count_and_last_used_and_mark_used_keeps_order() {
        let (store, _keep) = temp_store();
        let a = match store.insert(NewEntry::from_text("常用".into())).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Bumped(id) => id,
        };
        let b = match store.insert(NewEntry::from_text("偶尔".into())).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Bumped(id) => id,
        };
        let before_a = store
            .list_recent(10)
            .into_iter()
            .find(|m| m.id == a)
            .unwrap();
        assert_eq!(before_a.use_count, 0);

        // Touch：计数 +1、last_used 推进、created 重写（触顶）。
        assert!(store.touch(a));
        let after_a = store
            .list_recent(10)
            .into_iter()
            .find(|m| m.id == a)
            .unwrap();
        assert_eq!(after_a.use_count, 1);
        assert!(after_a.last_used_ms > 0);
        assert!(after_a.created_ms >= before_a.created_ms);

        // MarkUsed：计数 +1、last_used 推进，created 不动（原序保持）。
        let before_b = store
            .list_recent(10)
            .into_iter()
            .find(|m| m.id == b)
            .unwrap();
        assert!(store.mark_used(b));
        let after_b = store
            .list_recent(10)
            .into_iter()
            .find(|m| m.id == b)
            .unwrap();
        assert_eq!(after_b.use_count, before_b.use_count + 1);
        assert!(after_b.last_used_ms >= before_b.last_used_ms);
        assert_eq!(after_b.created_ms, before_b.created_ms);
        // 不存在的 id 返回 false，不 panic。
        assert!(!store.touch(999999));
        assert!(!store.mark_used(999999));
    }

    #[test]
    fn migrate_v9_to_v10_backfills_last_used_ms() {
        // 手工造 v9 形库（无 last_used_ms 列，user_version=9），走真实 migrate。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v9.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE entries (
                    id           INTEGER PRIMARY KEY,
                    kind         INTEGER NOT NULL,
                    preview      TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    pinned       INTEGER NOT NULL DEFAULT 0,
                    ocr_state    INTEGER NOT NULL DEFAULT 0,
                    created_ms   INTEGER NOT NULL,
                    source_app   TEXT NOT NULL DEFAULT '',
                    use_count    INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE payloads (
                    entry_id    INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                    full_text   TEXT,
                    pinyin_blob TEXT,
                    ocr_text    TEXT
                );
                CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, text, ocr);
                CREATE TABLE payload_search (entry_id INTEGER PRIMARY KEY, pinyin_blob TEXT);
                PRAGMA user_version = 9;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO entries (kind, preview, content_hash, created_ms) VALUES (0, '老行', 'h1', 1234567890000)",
                [],
            )
            .unwrap();
        }
        let _store = Store::open(&path, StoreLimits::default()).unwrap();
        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let last_used: i64 = conn
            .query_row("SELECT last_used_ms FROM entries WHERE content_hash = 'h1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        // 回填 = created_ms（旧语义下它就是上次使用时间）。
        assert_eq!(last_used, 1234567890000);
        // 融合预排索引随 v10 一起建好。
        let has_fusion: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_entries_fusion'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_fusion, 1);
    }

    #[test]
    fn fuzzy_and_secondary_readings_searchable_in_db() {
        // 次读音 + 模糊归一走 DB LIKE 通道（与内存侧同语义）。
        let (store, _keep) = temp_store();
        store.insert(NewEntry::from_text("长江大桥".into())).unwrap();
        store.insert(NewEntry::from_text("银行转账".into())).unwrap();
        // 长 secondary chang（单字）；行 secondary hang。
        assert_eq!(store.search("can", None, 10).len(), 1);
        assert_eq!(store.search("hang", None, 10).len(), 1);
        // 模糊：zan↔zhang（两行都有 zhang 音：长江/转账）。
        assert_eq!(store.search("zan", None, 10).len(), 2);
        assert_eq!(store.search("zhang", None, 10).len(), 2);
        // 原读音仍可召回（主读音全拼走归一后形态）。
        assert_eq!(store.search("changjiang", None, 10).len(), 0); // 跨节组合是已知边界
        assert_eq!(store.search("yinxin", None, 10).len(), 1);
    }

    #[test]
    fn migrate_v10_to_v11_recomputes_pinyin_blob() {
        // 新格式入库 → 手工写回旧串 + 降 user_version → 重开触发 v11 回填。
        let (store, dir) = temp_store();
        store.insert(NewEntry::from_text("重庆火锅".into())).unwrap();
        let path = dir.path().join("clipx.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute("UPDATE payloads SET pinyin_blob = 'stale'", [])
                .unwrap();
            conn.execute("PRAGMA user_version = 10", []).unwrap();
        }
        drop(store);
        let _store = Store::open(&path, StoreLimits::default()).unwrap();
        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let blob: String = conn
            .query_row("SELECT pinyin_blob FROM payloads", [], |r| r.get(0))
            .unwrap();
        // 重庆：主 zongqin（ong 不归一，只有 ang/eng/ing）+ 次 cong（chong 归一）。
        assert!(blob.contains("zongqin"), "blob={blob}");
        assert!(blob.contains("cong"), "blob={blob}");
        assert!(!blob.contains("stale"));
    }

    #[test]
    fn enforce_retention_deletes_old_and_companions() {
        let (store, dir) = temp_store();
        assert_eq!(store.enforce_retention(0), 0);
        assert_eq!(store.enforce_retention(-5), 0);
        let old = match store.insert(NewEntry::from_text("很久以前".into())).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Bumped(id) => id,
        };
        let fresh = match store.insert(NewEntry::from_text("昨天".into())).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Bumped(id) => id,
        };
        // 把"很久以前"直接改成 400 天前（touch 只会写 now，测回填不了过去）。
        // 注意：改 created_ms 的同时也要改 last_used_ms，否则新语义下它算"刚用过"。
        // （保留期限只看 created_ms——入库时间；last_used 只管排序。）
        let conn = Connection::open(dir.path().join("clipx.db")).unwrap();
        let ancient = clipx_core::now_ms() - 400 * 86_400_000;
        conn.execute(
            "UPDATE entries SET created_ms = ?1, last_used_ms = ?1 WHERE preview = '很久以前'",
            rusqlite::params![ancient],
        )
        .unwrap();
        drop(conn);
        assert_eq!(store.enforce_retention(30), 1);
        let metas = store.list_recent(10);
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, fresh);
        assert!(metas.iter().all(|m| m.id != old));
        // 伴生行同步消失：FTS 搜不到，payload 取不到。
        assert_eq!(store.search_ex("很久以前", None, None, true, 10).len(), 0);
        assert!(store.get_text(old).is_none());
    }

    #[test]
    fn file_image_ocr_roundtrip_and_aggregate_search() {
        let (store, dir) = temp_store();
        let img_path = dir.path().join("scan img.png");
        let fake_png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        std::fs::write(&img_path, fake_png).unwrap();
        let txt_path = dir.path().join("note.txt");
        std::fs::write(&txt_path, b"hi").unwrap();
        let entry = NewEntry::from_files(vec![
            img_path.to_string_lossy().to_string(),
            txt_path.to_string_lossy().to_string(),
        ]);
        let id = match store.insert(entry).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Bumped(id) => id,
        };
        let p = img_path.to_string_lossy().to_string();
        assert_eq!(store.list_file_ocr_backfill(10), vec![(id, p.clone())]);
        let o = store.get_file_ocr(id, &p).unwrap();
        assert_eq!(o.state, 0);
        store.mark_file_ocr_pending(id, &p);
        assert_eq!(store.get_file_ocr(id, &p).unwrap().state, 1);
        store.set_file_ocr_result(
            id,
            &p,
            "扫描文档 关键词 Zebra".into(),
            r#"[{"text":"扫描文档 关键词 Zebra","x":0.0,"y":0.0,"w":1.0,"h":0.2}]"#.into(),
        );
        let o = store.get_file_ocr(id, &p).unwrap();
        assert_eq!(o.state, 2);
        assert!(o.boxes.as_deref().unwrap_or_default().contains("扫描文档"));
        assert!(store.list_file_ocr_backfill(10).is_empty());
        // 聚合进 payloads.ocr_text / pinyin_blob / FTS：可被搜索命中
        assert_eq!(store.search_ex("关键词", None, None, true, 10).len(), 1);
        assert_eq!(store.search_ex("Zebra", None, None, true, 10).len(), 1);
        // 删除条目级联清理 file_ocr
        assert!(store.delete(id));
        assert!(store.get_file_ocr(id, &p).is_none());
    }
}
