//! macOS 全盘检索：Spotlight（`mdfind`）充当 Everything。
//!
//! 上层统一拼 Everything 语法（见 `search.rs`），这里翻译成 Spotlight 查询：
//! - `folder:"q"`        → 只要文件夹，文件名含 q
//! - `parent:X kw`       → `-onlyin X`，再过滤「父目录 == X」（一层子项）
//! - `path:X kw`         → `-onlyin X`（树下任意深度）
//! - 裸词（空格分词）    → 文件名同时含每个词（与 Everything 的 AND 语义一致）
//!
//! 文件名匹配用 `kMDItemFSName == "*词*"cd`（c 忽略大小写、d 忽略变音符）。
//! `mdfind` 是一次性进程：读够条数或超时就杀掉，不让慢查询拖住打字。

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{QueryError, QueryResults, ResultItem};

const MDFIND: &str = "/usr/bin/mdfind";
/// 先多读一些再排序截断：mdfind 的输出顺序没有相关性，只取前 N 条会丢掉最像的。
const READ_CAP: usize = 600;
/// Spotlight 单查实测 200–400ms（Everything 是 5–50ms）：调用方按 Everything 定的
/// 400ms 预算会让大半查询判超时、再触发上层熔断。这里给一个下限。
const MIN_BUDGET: Duration = Duration::from_millis(1500);

#[derive(Debug, Default, PartialEq, Eq)]
struct Parsed {
    folders_only: bool,
    only_in: Option<String>,
    parent_eq: bool,
    words: Vec<String>,
}

pub fn available() -> bool {
    Path::new(MDFIND).exists()
}

/// 取下一个 token：支持 `"带 空格"` 与 `key:"带 空格"`。
fn next_token(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut in_q = false;
    let mut end = s.len();
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if in_q => {
                if let Some(&(_, n)) = chars.peek() {
                    if n == '"' {
                        out.push('"');
                        chars.next();
                        continue;
                    }
                }
                out.push(c);
            }
            '"' => in_q = !in_q,
            c if c.is_whitespace() && !in_q => {
                end = i;
                break;
            }
            c => out.push(c),
        }
    }
    Some((out, &s[end.min(s.len())..]))
}

fn parse(search: &str) -> Parsed {
    let mut p = Parsed::default();
    let mut rest = search;
    while let Some((tok, r)) = next_token(rest) {
        rest = r;
        if let Some(v) = tok.strip_prefix("folder:") {
            p.folders_only = true;
            p.words.extend(v.split_whitespace().map(str::to_string));
        } else if let Some(v) = tok.strip_prefix("parent:") {
            p.only_in = Some(v.trim_end_matches('/').to_string());
            p.parent_eq = true;
        } else if let Some(v) = tok.strip_prefix("path:") {
            p.only_in = Some(v.trim_end_matches('/').to_string());
        } else if !tok.is_empty() {
            p.words.push(tok);
        }
    }
    if let Some(d) = p.only_in.as_mut() {
        if d.is_empty() {
            *d = "/".to_string();
        }
    }
    p
}

/// Spotlight 查询串里的字符串字面量转义。
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn build_query(p: &Parsed) -> String {
    let mut parts: Vec<String> = p
        .words
        .iter()
        .map(|w| format!("kMDItemFSName == \"*{}*\"cd", esc(w)))
        .collect();
    if p.folders_only {
        parts.push("kMDItemContentType == \"public.folder\"".to_string());
    }
    if parts.is_empty() {
        // 只有范围没有关键词（`parent:X`）：列出全部再按父目录过滤。
        parts.push("kMDItemFSName == \"*\"".to_string());
    }
    parts.join(" && ")
}

/// 用户几乎不会想跳进的位置：隐藏目录、缓存、系统私有区。
fn noisy(path: &str) -> bool {
    path.split('/').any(|seg| seg.starts_with('.') && seg.len() > 1)
        || path.contains("/Library/Caches/")
        || path.contains("/Library/Containers/")
        || path.starts_with("/System/")
        || path.starts_with("/private/")
}

/// 依赖/应用数据目录：能搜到但该沉底（用户跳转的目标几乎总在文稿/项目里）。
fn buried(path: &str) -> bool {
    path.contains("/Library/")
        || path.contains("/node_modules/")
        || path.contains("/site-packages/")
        || path.contains("/target/")
}

/// 排序：普通位置 > 依赖/应用数据；文件名等于关键词 > 前缀 > 包含；同档路径短的优先。
fn rank(name: &str, path: &str, words: &[String]) -> (bool, u8, usize) {
    let n = name.to_lowercase();
    let first = words.first().map(|w| w.to_lowercase()).unwrap_or_default();
    let tier = if first.is_empty() {
        2
    } else if n == first {
        0
    } else if n.starts_with(&first) {
        1
    } else {
        2
    };
    (buried(path), tier, path.chars().count())
}

/// `parent:X`：一层子项直接读目录，比 Spotlight 快且不受索引范围影响。
fn list_parent(dir: &str, words: &[String], folders_only: bool) -> Vec<ResultItem> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let lw: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let ln = name.to_lowercase();
        if !lw.iter().all(|w| ln.contains(w.as_str())) {
            continue;
        }
        let is_folder = std::fs::metadata(ent.path()).map(|m| m.is_dir()).unwrap_or(false);
        if folders_only && !is_folder {
            continue;
        }
        out.push(ResultItem {
            full_path: ent.path().to_string_lossy().into_owned(),
            file_name: name,
            is_folder,
            is_drive: false,
            name_hl: Vec::new(),
        });
    }
    out
}

fn finish(mut items: Vec<ResultItem>, words: &[String], max: usize) -> QueryResults {
    items.sort_by_key(|it| rank(&it.file_name, &it.full_path, words));
    let total_folders = items.iter().filter(|i| i.is_folder).count() as u32;
    let total = items.len() as u32;
    items.truncate(max);
    QueryResults {
        total_items: total,
        total_folders,
        total_files: total - total_folders,
        items,
    }
}

pub fn query(search: &str, max_results: u32, timeout: Duration) -> Result<QueryResults, QueryError> {
    if !available() {
        return Err(QueryError::NotRunning);
    }
    let p = parse(search);
    if p.words.is_empty() && p.only_in.is_none() {
        return Ok(QueryResults::default());
    }
    let max = max_results.clamp(1, 10_000) as usize;
    if p.parent_eq {
        if let Some(d) = &p.only_in {
            return Ok(finish(list_parent(d, &p.words, p.folders_only), &p.words, max));
        }
    }
    let timeout = timeout.max(MIN_BUDGET);
    let mut cmd = Command::new(MDFIND);
    if let Some(d) = &p.only_in {
        cmd.arg("-onlyin").arg(d);
    }
    cmd.arg(build_query(&p))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| QueryError::NotRunning)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(QueryError::SendFailed);
    };
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::Builder::new()
        .name("clipx-mdfind".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| QueryError::ReplyWindowFailed)?;
    let t0 = Instant::now();
    let mut lines: Vec<String> = Vec::new();
    let mut finished = false;
    while lines.len() < READ_CAP {
        let left = timeout.saturating_sub(t0.elapsed());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(l) => lines.push(l),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                finished = true;
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    drop(rx);
    let _ = reader.join();
    if !finished && lines.is_empty() {
        return Err(QueryError::Timeout);
    }
    let mut items: Vec<ResultItem> = Vec::new();
    for path in lines {
        if path.is_empty() || noisy(&path) {
            continue;
        }
        let pp = Path::new(&path);
        // Spotlight 不索引网络卷，本地 stat 不会卡在 SMB 超时上。
        let is_folder = std::fs::metadata(pp).map(|m| m.is_dir()).unwrap_or(false);
        if p.folders_only && !is_folder {
            continue;
        }
        let file_name = pp
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        items.push(ResultItem {
            full_path: path,
            file_name,
            is_folder,
            is_drive: false,
            name_hl: Vec::new(),
        });
    }
    Ok(finish(items, &p.words, max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_everything_syntax() {
        let p = parse("folder:\"my docs\"");
        assert!(p.folders_only);
        assert_eq!(p.words, vec!["my", "docs"]);

        let p = parse("parent:\"/Users/a b/\" txt");
        assert_eq!(p.only_in.as_deref(), Some("/Users/a b"));
        assert!(p.parent_eq);
        assert_eq!(p.words, vec!["txt"]);

        let p = parse("path:/tmp a b");
        assert_eq!(p.only_in.as_deref(), Some("/tmp"));
        assert!(!p.parent_eq);
        assert_eq!(p.words, vec!["a", "b"]);

        let p = parse("parent:/");
        assert_eq!(p.only_in.as_deref(), Some("/"));
    }

    #[test]
    fn builds_and_escapes() {
        let p = Parsed {
            folders_only: true,
            words: vec!["a\"b".into(), "c".into()],
            ..Default::default()
        };
        assert_eq!(
            build_query(&p),
            "kMDItemFSName == \"*a\\\"b*\"cd && kMDItemFSName == \"*c*\"cd && kMDItemContentType == \"public.folder\""
        );
    }

    #[test]
    fn ranks_exact_then_prefix() {
        let w = vec!["doc".to_string()];
        assert!(rank("doc", "/a/doc", &w) < rank("docs", "/a/docs", &w));
        assert!(rank("docs", "/a/docs", &w) < rank("mydoc", "/a/mydoc", &w));
        assert!(rank("x", "/a/x", &w) > rank("doc", "/very/long/path/doc", &w));
        assert!(rank("doc", "/u/Library/x/doc", &w) > rank("mydoc", "/u/p/mydoc", &w));
    }

    #[test]
    fn filters_noisy_paths() {
        assert!(noisy("/Users/a/.git/x"));
        assert!(noisy("/Users/a/Library/Caches/x"));
        assert!(!noisy("/Users/a/Documents/x"));
    }
}
