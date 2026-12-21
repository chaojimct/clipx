//! CSV/TSV preview: delimiter sniffing, quoted fields, first-row header and a
//! bounded (chunked) parse feeding the existing sheet renderer.
//!
//! Parsing is pure Rust and side-effect free; the file read and encoding
//! detection reuse `preview::decode_text_bytes`, the same path as plain text.
use crate::xlsx::{Sheet, Workbook};
use std::sync::Arc;

/// 单个单元格上限（字符）：超长单元格截断，避免畸形 CSV 撑爆预览。
pub const MAX_CELL_CHARS: usize = 8192;
/// 预览最多保留的数据行（不含表头行）与最大字节数。
pub const MAX_ROWS: usize = 200_000;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CsvTable {
    pub delimiter: char,
    /// 第一行（表头）。空表时为空。
    pub headers: Vec<String>,
    /// 表头之后的数据行。
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
    pub encoding: String,
}

impl CsvTable {
    pub fn label(&self) -> String {
        let d = match self.delimiter {
            ',' => "逗号".to_string(),
            ';' => "分号".to_string(),
            '\t' => "制表符".to_string(),
            other => other.to_string(),
        };
        if self.truncated {
            format!("CSV/TSV · {d}分隔 · 仅显示前部分")
        } else {
            format!("CSV/TSV · {d}分隔")
        }
    }

    /// 供现有网格渲染器使用的单页工作簿：第一行变成了列头，不再是数据行。
    pub fn into_workbook(self) -> Workbook {
        let label = self.label();
        let rows = self.rows;
        let cols = rows
            .iter()
            .map(|r| r.len())
            .chain(std::iter::once(self.headers.len()))
            .max()
            .unwrap_or(0);
        let total_rows = rows.len() + 1;
        Workbook {
            sheets: vec![Sheet {
                name: label,
                rows: Arc::new(rows),
                hits: Arc::new(Vec::new()),
                total_rows,
                merges: Arc::new(Vec::new()),
                cols,
                header: Some(self.headers),
            }],
            focus_sheet: 0,
        }
    }
}

/// 嗅探分隔符：忽略引号内字符，按「非空列数的一致性」给候选打分。
/// 平局按 `,` → `;` → tab 的顺序（越常见越优先）。
pub fn sniff_delimiter(text: &str) -> char {
    const CANDIDATES: [char; 3] = [',', ';', '\t'];
    let sample: String = text.chars().take(64 * 1024).collect();
    let mut best = (0usize, 0usize, ',');
    for (pri, delim) in CANDIDATES.iter().enumerate() {
        let mut counts: Vec<usize> = Vec::new();
        let mut count = 0usize;
        let mut in_quotes = false;
        let mut chars = sample.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            } else if c == '\n' && !in_quotes {
                counts.push(count);
                count = 0;
            } else if c == *delim && !in_quotes {
                count += 1;
            }
        }
        if count > 0 {
            counts.push(count);
        }
        let usable: Vec<usize> = counts.into_iter().filter(|n| *n > 0).collect();
        if usable.is_empty() {
            continue;
        }
        // 一致性优先：大多数行拥有相同列分隔数，且列数不太少。
        let mode = *usable
            .iter()
            .max_by_key(|n| usable.iter().filter(|m| m == n).count())
            .unwrap_or(&0);
        let consistent = usable.iter().filter(|n| **n == mode).count();
        let score = consistent * 8 + mode * 2 + pri.min(1);
        if score > best.0 || (score == best.0 && pri < best.1) {
            best = (score, pri, *delim);
        }
    }
    best.2
}

/// 解析 CSV/TSV（RFC 4180 引号语义）：`""` 转义、引号内可含分隔符/换行。
/// 返回 (记录, 是否因行数/单元格上限截断)。
pub fn parse_records(text: &str, delimiter: char, max_rows: usize) -> (Vec<Vec<String>>, bool) {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut truncated = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    if cell.chars().count() < MAX_CELL_CHARS {
                        cell.push('"');
                    }
                } else {
                    in_quotes = false;
                }
            } else if cell.chars().count() < MAX_CELL_CHARS {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() => in_quotes = true,
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                record.push(std::mem::take(&mut cell));
                records.push(std::mem::take(&mut record));
                if records.len() >= max_rows {
                    truncated = true;
                    break;
                }
            }
            '\n' => {
                record.push(std::mem::take(&mut cell));
                records.push(std::mem::take(&mut record));
                if records.len() >= max_rows {
                    truncated = true;
                    break;
                }
            }
            c if c == delimiter => record.push(std::mem::take(&mut cell)),
            _ => {
                if cell.chars().count() < MAX_CELL_CHARS {
                    cell.push(c);
                }
            }
        }
    }
    if !truncated && (!cell.is_empty() || !record.is_empty()) {
        record.push(cell);
        records.push(record);
    }
    // 去掉完全空白的尾行。
    while records
        .last()
        .is_some_and(|r| r.iter().all(|c| c.trim().is_empty()))
    {
        records.pop();
    }
    (records, truncated)
}

/// 完整装载：读取字节 → 复用文本编码检测 → 嗅探分隔符 → 第一行作表头。
pub fn load(path: &str) -> Result<CsvTable, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let len = meta.len();
    if len as usize > MAX_BYTES {
        return Err(format!(
            "文件过大（{:.1} MB），已跳过表格预览",
            len as f64 / (1024.0 * 1024.0)
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let (text, encoding) = crate::text::decode_bytes(&bytes);
    let delimiter = sniff_delimiter(&text);
    let (mut records, truncated) = parse_records(&text, delimiter, MAX_ROWS + 1);
    let data_truncated = truncated || records.len() > MAX_ROWS;
    let headers = if records.is_empty() {
        Vec::new()
    } else {
        records.remove(0)
    };
    if records.len() > MAX_ROWS {
        records.truncate(MAX_ROWS);
    }
    Ok(CsvTable {
        delimiter,
        headers,
        rows: records,
        truncated: data_truncated,
        encoding: encoding.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_common_delimiters_and_ignores_quoted_ones() {
        assert_eq!(sniff_delimiter("a,b,c\n1,2,3\n"), ',');
        assert_eq!(sniff_delimiter("a;b;c\n1;2;3\n"), ';');
        assert_eq!(sniff_delimiter("a\tb\tc\n1\t2\t3\n"), '\t');
        // 引号里的逗号不参与嗅探。
        assert_eq!(sniff_delimiter("name;note\na;\"x,y,z\"\nb;\"1,2,3\"\n"), ';');
        // 没有分隔符时退化为逗号。
        assert_eq!(sniff_delimiter("single column\nvalue\n"), ',');
    }

    #[test]
    fn quoted_fields_keep_delimiters_quotes_and_newlines() {
        let (rows, truncated) = parse_records(
            "a,\"b,1\",c\r\n1,\"say \"\"hi\"\"\",\"line1\nline2\"\r\n",
            ',',
            100,
        );
        assert!(!truncated);
        assert_eq!(rows[0], vec!["a", "b,1", "c"]);
        assert_eq!(rows[1], vec!["1", "say \"hi\"", "line1\nline2"]);
    }

    #[test]
    fn first_row_is_header_and_not_a_data_row() {
        let dir = std::env::temp_dir().join(format!("findx-csv-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.csv");
        std::fs::write(&path, "name,size\na.txt,10\nb.txt,20\n").unwrap();
        let table = load(&path.to_string_lossy()).unwrap();
        assert_eq!(table.delimiter, ',');
        assert_eq!(table.headers, vec!["name", "size"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1], vec!["b.txt", "20"]);
        let wb = table.into_workbook();
        assert_eq!(wb.sheets[0].header.as_deref().unwrap(), ["name", "size"]);
        assert_eq!(wb.sheets[0].rows.len(), 2);
        assert_eq!(wb.sheets[0].cols(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunk_limit_truncates_without_partial_record() {
        let mut text = String::from("h\n");
        for i in 0..50 {
            text.push_str(&format!("{i}\n"));
        }
        let (rows, truncated) = parse_records(&text, ',', 10);
        assert!(truncated);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[9], vec!["8"]);
    }

    #[test]
    fn gbk_bytes_are_decoded_by_the_shared_detector() {
        let dir = std::env::temp_dir().join(format!("findx-csv-gbk-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("gbk.csv");
        let bytes = encoding_rs::GBK.encode("姓名,备注\n张三,中文\n").0;
        std::fs::write(&path, &bytes).unwrap();
        let table = load(&path.to_string_lossy()).unwrap();
        assert_eq!(table.encoding, "GBK");
        assert_eq!(table.headers, vec!["姓名", "备注"]);
        assert_eq!(table.rows[0], vec!["张三", "中文"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
