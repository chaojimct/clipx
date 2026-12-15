//! 只读本机 clipx 历史。列表只拿 entries 的预览字段。
//! 正文在打开预览时按一条读，并截断。不读 image_blob / thumb_blob。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};

pub struct LoadedRow {
    pub id: i64,
    pub kind: i64,
    pub pinned: bool,
    pub preview: String,
    pub source: String,
    pub created_ms: i64,
}

pub struct Load {
    pub path: Option<PathBuf>,
    pub summary: String,
    pub rows: Vec<LoadedRow>,
}

pub enum BodyKind {
    Text,
    Image,
    File,
}

pub fn load() -> Load {
    let Some(path) = find_db() else {
        return Load {
            path: None,
            summary: "没找到 clipx.db，用的是样本数据".into(),
            rows: Vec::new(),
        };
    };
    match read_list(&path) {
        Ok(rows) => {
            eprintln!("clipx-gpui-spike: 只读 {} 条 {}", rows.len(), path.display());
            let summary = format!("已读 {} 条 · {}", rows.len(), path.display());
            Load {
                path: Some(path),
                summary,
                rows,
            }
        }
        Err(err) => Load {
            path: None,
            summary: format!("历史库打开失败，用的是样本数据：{err}"),
            rows: Vec::new(),
        },
    }
}

pub fn read_body(path: &Path, id: i64, kind: BodyKind) -> String {
    let conn = match open_ro(path) {
        Ok(conn) => conn,
        Err(err) => return format!("读正文失败：{err}"),
    };
    match kind {
        BodyKind::Image => read_image(&conn, id),
        BodyKind::File => read_files(&conn, id),
        BodyKind::Text => read_text(&conn, id),
    }
}

pub fn time_ago(created_ms: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(created_ms);
    let secs = (now - created_ms).max(0) / 1000;
    if secs < 60 {
        "刚刚".into()
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时前", secs / 3600)
    } else if secs < 86_400 * 2 {
        "昨天".into()
    } else {
        format!("{} 天前", secs / 86_400)
    }
}

fn find_db() -> Option<PathBuf> {
    let mut seen = Vec::new();
    for path in candidates() {
        if seen.iter().any(|old: &PathBuf| old == &path) {
            continue;
        }
        seen.push(path.clone());
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(given) = std::env::var("CLIPX_DB") {
        if !given.is_empty() {
            out.push(PathBuf::from(given));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..6 {
            let Some(current) = dir.clone() else {
                break;
            };
            out.push(current.join("Data").join("clipx.db"));
            out.push(
                current
                    .join("target")
                    .join("debug")
                    .join("Data")
                    .join("clipx.db"),
            );
            dir = current.parent().map(Path::to_path_buf);
        }
    }
    out
}

fn open_ro(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_millis(300))?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(conn)
}

fn read_list(path: &Path) -> rusqlite::Result<Vec<LoadedRow>> {
    let conn = open_ro(path)?;
    let mut stmt = conn.prepare(
        "SELECT id, kind, IFNULL(preview, ''), IFNULL(source_app, ''), pinned, created_ms\n         FROM entries\n         ORDER BY pinned DESC, created_ms DESC\n         LIMIT 2000",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(LoadedRow {
            id: row.get(0)?,
            kind: row.get(1)?,
            preview: row.get(2)?,
            source: row.get(3)?,
            pinned: row.get::<_, i64>(4)? != 0,
            created_ms: row.get(5)?,
        })
    })?;
    rows.collect()
}

fn read_text(conn: &Connection, id: i64) -> String {
    let queried = conn.query_row(
        "SELECT substr(COALESCE(full_text, ''), 1, 8000),\n                length(COALESCE(full_text, ''))\n         FROM payloads WHERE entry_id = ?1",
        [id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    );
    match queried {
        Ok((text, _)) if text.trim().is_empty() => "这条没有正文。".into(),
        Ok((text, len)) if len > text.chars().count() as i64 => {
            format!("{text}\n\n…只显示前 8000 字")
        }
        Ok((text, _)) => text,
        Err(rusqlite::Error::QueryReturnedNoRows) => "这条没有正文。".into(),
        Err(err) => format!("读正文失败：{err}"),
    }
}

fn read_image(conn: &Connection, id: i64) -> String {
    let queried = conn.query_row(
        "SELECT IFNULL(image_w, 0), IFNULL(image_h, 0)\n         FROM payloads WHERE entry_id = ?1",
        [id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    );
    match queried {
        Ok((w, h)) => format!("图片 {w}×{h}\n\n这版不把图片读进内存。列表上的字来自预览字段。"),
        Err(rusqlite::Error::QueryReturnedNoRows) => "图片没有尺寸记录。".into(),
        Err(err) => format!("读图片信息失败：{err}"),
    }
}

fn read_files(conn: &Connection, id: i64) -> String {
    let queried = conn.query_row(
        "SELECT substr(COALESCE(file_paths_json, ''), 1, 4000)\n         FROM payloads WHERE entry_id = ?1",
        [id],
        |row| row.get::<_, String>(0),
    );
    match queried {
        Ok(json) if json.trim().is_empty() => "没有文件路径。".into(),
        Ok(json) => json
            .replace("\",\"", "\n")
            .replace(['[', ']', '"'], ""),
        Err(rusqlite::Error::QueryReturnedNoRows) => "没有文件路径。".into(),
        Err(err) => format!("读文件路径失败：{err}"),
    }
}

pub enum Payload {
    Text { text: String, truncated: bool },
    Files(Vec<String>),
    Image(Vec<u8>),
}

/// 复制时才读载荷。文本最多 20 万字，图片读完交给剪贴板后就丢掉。
pub fn take_clip(path: &Path, id: i64, kind: BodyKind) -> Result<Payload, String> {
    let conn = open_ro(path).map_err(|err| format!("打开历史库失败：{err}"))?;
    match kind {
        BodyKind::Text => take_text(&conn, id),
        BodyKind::File => take_files(&conn, id),
        BodyKind::Image => take_image(&conn, id),
    }
}

fn take_text(conn: &Connection, id: i64) -> Result<Payload, String> {
    let queried = conn.query_row(
        "SELECT substr(COALESCE(full_text, ''), 1, 200000), length(COALESCE(full_text, ''))
         FROM payloads WHERE entry_id = ?1",
        [id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    );
    match queried {
        Ok((text, _)) if text.trim().is_empty() => Err("没有可复制的文本".into()),
        Ok((text, len)) => Ok(Payload::Text {
            truncated: len > text.chars().count() as i64,
            text,
        }),
        Err(err) => Err(format!("读正文失败：{err}")),
    }
}

fn take_files(conn: &Connection, id: i64) -> Result<Payload, String> {
    let queried = conn.query_row(
        "SELECT COALESCE(file_paths_json, '') FROM payloads WHERE entry_id = ?1",
        [id],
        |row| row.get::<_, String>(0),
    );
    match queried {
        Ok(json) => {
            let paths = json_strings(&json);
            if paths.is_empty() {
                Err("没有文件路径".into())
            } else {
                Ok(Payload::Files(paths))
            }
        }
        Err(err) => Err(format!("读文件路径失败：{err}")),
    }
}

fn take_image(conn: &Connection, id: i64) -> Result<Payload, String> {
    let queried = conn.query_row(
        "SELECT image_blob FROM payloads WHERE entry_id = ?1",
        [id],
        |row| row.get::<_, Option<Vec<u8>>>(0),
    );
    match queried {
        Ok(Some(bytes)) if !bytes.is_empty() => Ok(Payload::Image(bytes)),
        Ok(_) => Err("没有图片数据".into()),
        Err(err) => Err(format!("读图片失败：{err}")),
    }
}

fn json_strings(json: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = json.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut text = String::new();
        while let Some(next) = chars.next() {
            if next == '\\' {
                match chars.next() {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('"') => text.push('"'),
                    Some('\\') => text.push('\\'),
                    Some(other) => text.push(other),
                    None => break,
                }
            } else if next == '"' {
                break;
            } else {
                text.push(next);
            }
        }
        if !text.is_empty() {
            out.push(text);
        }
    }
    out
}
