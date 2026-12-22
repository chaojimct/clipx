//! xlsx 表格模型：**流式解析 + 虚拟滚动**。
//!
//! 关键设计（性能）：
//! - 不把整表读进内存：用 quick-xml 流式读 `<row>`，读够 MAX_ROWS 立即停，
//!   即使 sheet 有 3.8 万行 / 27MB，也只解析前若干行（毫秒级）。
//! - sharedStrings 流式读成索引数组（顺序读取，比 calamine 建表快一个量级）。
//! - 渲染走 GPUI `uniform_list`（虚拟滚动），只渲染可见行，行数再多也不卡。
//!
//! 不再有"超大 sheet 跳过"——大表也能看（看到多少行由 MAX_ROWS 决定）。

use quick_xml::events::Event;
use quick_xml::Reader;
use std::io::{BufReader, Read};
use std::sync::Arc;

/// `&entity;`（quick-xml 0.42 的 `Event::GeneralRef`）解析成字符串。
fn general_ref(r: quick_xml::events::BytesRef<'_>) -> String {
    let name = r.into_inner();
    let raw = format!("&{};", name.as_ref());
    quick_xml::escape::unescape(&raw)
        .map(|c| c.into_owned())
        .unwrap_or_default()
}


/// 单页表格。
#[derive(Debug, Clone, Default)]
pub struct Sheet {
    pub name: String,
    /// 行优先的单元格文本（Arc：虚拟滚动闭包可廉价捕获）。
    pub rows: Arc<Vec<Vec<String>>>,
    /// 命中格坐标 (row, col)：Arc 共享，渲染每帧克隆 Sheet 不复制命中表。
    /// 行主序（recompute_hits 按行推入），渲染用二分查找。
    pub hits: Arc<Vec<(usize, usize)>>,
    /// 该 sheet 真实总行数（来自 XML 的 row 数，用于提示"仅显示前 N 行"）。
    pub total_rows: usize,
    /// 合并单元格区域 (r1, c1, r2, c2)，0 基。
    pub merges: Arc<Vec<(usize, usize, usize, usize)>>,
    /// 最大列数（解析时算一次；渲染每帧调用 cols() 时不能重扫全表）。
    pub cols: usize,
    /// 可选列头（CSV/TSV 第一行作表头；xlsx 为 None，仍显示列字母）。
    pub header: Option<Vec<String>>,
}

impl Sheet {
    pub fn cols(&self) -> usize {
        if self.cols > 0 {
            self.cols
        } else {
            self.rows.iter().map(|r| r.len()).max().unwrap_or(0)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Workbook {
    pub sheets: Vec<Sheet>,
    pub focus_sheet: usize,
}

/// 首屏快照：每页只解析前 1200 行；剩余 XML 不再逐格解析，只做字节级扫描
/// 统计总行数与尾部合并单元格，大表也能百毫秒级返回（预览秒开）。
/// 需要整表数据时调用 `parse_full`（索引/搜索等场景）。
pub fn parse_fast(path: &str) -> Result<Workbook, String> {
    parse_inner(path, Some(1200))
}

/// 全扫：整张表所有行/列都读进来（虚拟滚动负责渲染）。
/// 大表（3 万行/70MB）需要十几秒，必须放后台线程，不能阻塞首屏。
pub fn parse_full(path: &str) -> Result<Workbook, String> {
    parse_inner(path, None)
}

/// 解析工作簿（流式）。`first_screen = None` 表示全量（不截断）。
pub fn parse_inner(path: &str, first_screen: Option<usize>) -> Result<Workbook, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > 128 * 1024 * 1024 {
        return Err("xlsx 超过 128 MiB 上限".into());
    }
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("xlsx 打开失败: {e}"))?;

    // 1) sheet 名（按 workbook.xml 顺序）
    let names = sheet_names(&mut zip)?;
    if names.is_empty() {
        return Err("工作簿没有工作表".into());
    }

    // 2) sharedStrings（流式，索引顺序）
    let shared = read_shared_strings(&mut zip);
    // 2b) 数字/日期格式（cellXfs）
    let styles = parse_styles(&mut zip);

    // 3) 逐 sheet 流式读（行数按 sheet 体量自适应：超大表少读几行，
    //    虚拟滚动只渲染可见区，够滚一屏即可，避免「原始数据」巨表拖慢首屏）。
    let mut out = Workbook::default();
    for (i, name) in names.iter().enumerate() {
        let part = format!("xl/worksheets/sheet{}.xml", i + 1);
        let sz = zip.by_name(&part).map(|f| f.size() as usize).unwrap_or(0);
        // 首屏行数：小表多读（一次给全），大表少读（快出内容）；
        // 全量阶段（None）读所有行。
        let max_rows = match first_screen {
            None => usize::MAX,
            Some(base_rows) => {
                if sz > 8 * 1024 * 1024 {
                    base_rows
                } else if sz > 2 * 1024 * 1024 {
                    base_rows.max(3000)
                } else {
                    5000
                }
            }
        };
        let (rows, total_rows, merges) =
            match read_sheet_rows(&mut zip, &part, &shared, &styles, max_rows) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if rows.is_empty() {
            continue;
        }
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        out.sheets.push(Sheet {
            name: name.clone(),
            rows: Arc::new(rows),
            hits: Arc::new(Vec::new()),
            total_rows,
            merges: Arc::new(merges),
            cols,
            header: None,
        });
    }
    // 批注工作表：索引收批注文本，这里让它们可见、可跳转。
    let comments = read_comments(&mut zip, &names);
    if !comments.is_empty() {
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(comments.len());
        for (sheet, addr, text) in comments {
            rows.push(vec![format!("{sheet}!{addr}"), text]);
        }
        if !rows.is_empty() {
            let total_rows = rows.len();
            out.sheets.push(Sheet {
                name: "批注".into(),
                rows: Arc::new(rows),
                hits: Arc::new(Vec::new()),
                total_rows,
                merges: Arc::new(Vec::new()),
                cols: 2,
                header: None,
            });
        }
    }

    if out.sheets.is_empty() {
        return Err("工作簿没有可显示的单元格".into());
    }
    Ok(out)
}


/// 单元格批注（xl/comments*.xml 与 xl/threadedComments/）：索引里已包含，
/// 预览用一张「批注」工作表显示，保证「搜得到也点得到」。
fn read_comments(
    zip: &mut zip::ZipArchive<std::fs::File>,
    sheet_names: &[String],
) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut parts: Vec<(String, usize)> = zip
        .file_names()
        .filter_map(|n| n.ok())
        .filter_map(|n| {
            let idx = if let Some(rest) = n.strip_prefix("xl/comments") {
                rest.strip_suffix(".xml")?.parse::<usize>().ok()?
            } else if let Some(rest) = n.strip_prefix("xl/threadedComments/threadedComment") {
                rest.strip_suffix(".xml")?.parse::<usize>().ok()?
            } else {
                return None;
            };
            Some((n.to_string(), idx.saturating_sub(1)))
        })
        .collect();
    parts.sort();
    for (name, si) in parts {
        let Ok(mut f) = zip.by_name(&name) else { continue };
        if f.size() > 64 * 1024 * 1024 {
            continue;
        }
        let mut xml = String::new();
        if f.read_to_string(&mut xml).is_err() {
            continue;
        }
        drop(f);
        let sheet = sheet_names
            .get(si)
            .cloned()
            .unwrap_or_else(|| format!("Sheet{}", si + 1));
        let mut reader = Reader::from_str(&xml);
        reader.config_mut().trim_text(false);
        let mut buf = Vec::new();
        let mut cur_ref: Option<String> = None;
        let mut cur_text = String::new();
        let mut in_t = false;
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => match e.local_name().as_ref() {
                    "comment" => {
                        cur_ref = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.local_name().as_ref() == "ref")
                            .map(|a| a.value.to_string());
                        cur_text.clear();
                    }
                    "t" => in_t = true,
                    _ => {}
                },
                Ok(Event::End(e)) => match e.local_name().as_ref() {
                    "t" => in_t = false,
                    "comment" => {
                        if let Some(r) = cur_ref.take() {
                            let t = cur_text.trim().to_string();
                            if !t.is_empty() {
                                out.push((sheet.clone(), r, t));
                            }
                        }
                        cur_text.clear();
                    }
                    _ => {}
                },
                Ok(Event::Text(e)) if in_t => {
                    let raw = e.into_inner();
                    if let Ok(v) = quick_xml::escape::unescape(raw.as_ref()) {
                        cur_text.push_str(&v);
                    }
                }
                Ok(Event::GeneralRef(r)) if in_t => {
                    let raw = format!("&{};", r.into_inner());
                    if let Ok(v) = quick_xml::escape::unescape(&raw) {
                        cur_text.push_str(&v);
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    out
}


// ---------------------------------------------------------------------------
// 数字/日期格式（xl/styles.xml）
//
// 之前预览直接显示 `<v>` 原始值：日期是 44866 这样的序列号，百分比显示 0.123。
// 这里解析 cellXfs → numFmtId（+ 自定义 numFmt 格式串），按类型格式化。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct CellStyles {
    /// cellXfs 顺序：style 索引 → numFmtId
    xf_numfmt: Vec<u32>,
    /// numFmtId → 自定义格式串（`numFmts`）
    custom: std::collections::HashMap<u32, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct FmtKind {
    date: bool,
    time: bool,
    percent: bool,
    thousands: bool,
}

impl CellStyles {
    fn numfmt_of(&self, style: usize) -> Option<u32> {
        self.xf_numfmt.get(style).copied()
    }
    fn code_of(&self, id: u32) -> Option<&str> {
        self.custom.get(&id).map(|s| s.as_str())
    }
}

/// 解析 xl/styles.xml（缺省/损坏时返回空表，全部按普通数字显示）。
fn parse_styles(zip: &mut zip::ZipArchive<std::fs::File>) -> CellStyles {
    let Ok(mut f) = zip.by_name("xl/styles.xml") else {
        return CellStyles::default();
    };
    if f.size() > 64 * 1024 * 1024 {
        return CellStyles::default();
    }
    let mut xml = String::new();
    if f.read_to_string(&mut xml).is_err() {
        return CellStyles::default();
    }
    drop(f);
    let mut out = CellStyles::default();
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_cell_xfs = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "cellXfs" => in_cell_xfs = true,
                "numFmt" => {
                    let mut id = None;
                    let mut code = None;
                    for a in e.attributes().flatten() {
                        match a.key.local_name().as_ref() {
                            "numFmtId" => id = a.value.parse::<u32>().ok(),
                            "formatCode" => {
                                let raw = a.value.to_string();
                                code = Some(
                                    quick_xml::escape::unescape(&raw)
                                        .map(|c| c.into_owned())
                                        .unwrap_or(raw),
                                );
                            }
                            _ => {}
                        }
                    }
                    if let (Some(id), Some(code)) = (id, code) {
                        out.custom.insert(id, code);
                    }
                }
                "xf" if in_cell_xfs => {
                    let id = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.local_name().as_ref() == "numFmtId")
                        .and_then(|a| a.value.parse::<u32>().ok())
                        .unwrap_or(0);
                    out.xf_numfmt.push(id);
                }
                _ => {}
            },
            Ok(Event::End(e)) => {
                if e.local_name().as_ref() == "cellXfs" {
                    in_cell_xfs = false;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

/// 格式串里判断日期/时间/百分比/千分位（先去掉引号字面量、颜色/条件块、转义）。
fn classify_format(id: u32, code: Option<&str>) -> FmtKind {
    let mut k = FmtKind::default();
    match id {
        9 | 10 => k.percent = true,
        14..=17 => k.date = true,
        18..=21 | 45..=47 => k.time = true,
        22 => {
            k.date = true;
            k.time = true;
        }
        3 | 4 | 37..=40 => k.thousands = true,
        _ => {}
    }
    let Some(code) = code else { return k };
    let mut clean = String::with_capacity(code.len());
    let mut in_quote = false;
    let mut in_bracket = false;
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => in_quote = !in_quote,
            '[' if !in_quote => in_bracket = true,
            ']' if !in_quote => in_bracket = false,
            '\\' if !in_quote => {
                let _ = chars.next();
            }
            _ if in_quote || in_bracket => {}
            _ => clean.push(c.to_ascii_lowercase()),
        }
    }
    let has = |c: char| clean.contains(c);
    if clean.contains('%') {
        k.percent = true;
    }
    if clean.contains("#,##") {
        k.thousands = true;
    }
    if has('y') || has('d') {
        k.date = true;
    }
    if has('h') || has('s') {
        k.time = true;
    }
    if has('m') && !k.date && !k.time {
        // `mm` 单独出现：多数是月份（日期）或分钟（时间），这里按日期处理。
        k.date = true;
    }
    k
}

/// Excel 序列号（1900 日期系统）→ "YYYY-MM-DD" 或 "HH:MM" / "YYYY-MM-DD HH:MM"。
fn excel_serial_to_text(serial: f64) -> String {
    if !serial.is_finite() || serial < 0.0 {
        return trim_number(serial);
    }
    let days = serial.floor() as i64;
    let frac = serial - days as f64;
    let secs = (frac * 86400.0).round() as i64;
    let whole_secs = secs % 86400;
    // 1900 系统：序列 1 = 1900-01-01，且 Excel 把 1900 当闰年（>59 要回退一天）。
    let mut day_index = days;
    if day_index > 59 {
        day_index -= 1;
    }
    let (y, m, d) = civil_from_days(day_index + days_from_civil(1899, 12, 31));
    if days == 0 {
        // 纯时间
        return format!("{:02}:{:02}", whole_secs / 3600, (whole_secs % 3600) / 60);
    }
    let mut out = format!("{y:04}-{m:02}-{d:02}");
    if secs > 0 {
        out.push_str(&format!(
            " {:02}:{:02}",
            whole_secs / 3600,
            (whole_secs % 3600) / 60
        ));
    }
    out
}

/// Howard Hinnant 的 civil-date 算法（1900 以前的日期也用得到）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 数字显示：整数不带小数点，小数最多 4 位并去尾零；千分位可选。
fn trim_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if (v - v.round()).abs() < 1e-9 {
        return format!("{}", v.round() as i64);
    }
    let mut s = format!("{v:.4}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

fn group_thousands(s: &str) -> String {
    let (sign, body) = match s.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", s),
    };
    let (int_part, frac) = match body.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    let mut out = String::new();
    let digits: Vec<char> = int_part.chars().collect();
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    format!("{sign}{out}")
}

/// 按单元格样式把原始 `<v>` 文本变成显示文本。
fn format_cell_value(raw: &str, styles: &CellStyles, style: Option<usize>) -> String {
    let Ok(v) = raw.trim().parse::<f64>() else {
        return raw.to_string();
    };
    let Some(nf) = style.and_then(|s| styles.numfmt_of(s)) else {
        return trim_number(v);
    };
    let kind = classify_format(nf, styles.code_of(nf));
    if kind.date || kind.time {
        return excel_serial_to_text(v);
    }
    if kind.percent {
        return format!("{}%", trim_number(v * 100.0));
    }
    let s = trim_number(v);
    if kind.thousands {
        group_thousands(&s)
    } else {
        s
    }
}

/// 读 sheet 名列表（xl/workbook.xml 的 `<sheet name="...">`）。
fn sheet_names(zip: &mut zip::ZipArchive<std::fs::File>) -> Result<Vec<String>, String> {
    let f = zip
        .by_name("xl/workbook.xml")
        .map_err(|e| format!("缺少 workbook.xml: {e}"))?;
    let mut xml = String::new();
    let mut limited = f.take(4 * 1024 * 1024);
    limited
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    drop(limited);
    let mut reader = Reader::from_str(&xml);
    let mut names = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.local_name().as_ref() == "sheet" {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == "name" {
                            if let Ok(v) = a.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                names.push(v.into_owned());
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    Ok(names)
}

/// 读 sharedStrings → Vec<String>（按索引顺序）。
///
/// 用**字节级扫描**而不是 quick-xml 逐 event：6MB / 619 万字符的字符串表
/// 在 debug 构建下逐 event 解析要十几秒，字节扫描快一个数量级。
fn read_shared_strings(zip: &mut zip::ZipArchive<std::fs::File>) -> Vec<String> {
    let Ok(mut f) = zip.by_name("xl/sharedStrings.xml") else {
        return Vec::new();
    };
    let mut data = Vec::new();
    if f.read_to_end(&mut data).is_err() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::with_capacity(1024);
    let mut pos = 0usize;
    while let Some(si) = find_bytes(&data, pos, b"<si") {
        let si_end = find_bytes(&data, si, b"</si>").unwrap_or(data.len());
        // <si> 内可能有多段 <t>（富文本 run），全部拼接。
        let mut text = String::new();
        let mut p = si;
        while let Some(t0) = find_bytes(&data, p, b"<t") {
            if t0 >= si_end {
                break;
            }
            let Some(gt) = find_bytes(&data, t0, b">") else {
                break;
            };
            if data.get(gt.wrapping_sub(1)) == Some(&b'/') {
                p = gt + 1;
                continue;
            }
            let te = find_bytes(&data, gt + 1, b"</t>").unwrap_or(si_end);
            if let Ok(s) = std::str::from_utf8(&data[gt + 1..te.min(data.len())]) {
                text.push_str(&unescape_xml(s));
            }
            p = te + 4;
            if te >= si_end {
                break;
            }
        }
        out.push(text);
        pos = si_end + 5;
        if out.len() > 500_000 {
            break;
        }
    }
    out
}

fn find_bytes(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= hay.len() || needle.is_empty() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// 最小 XML 反转义（覆盖 sharedStrings 常见实体）。
fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(semi) = tail.find(';') {
            let ent = &tail[1..semi];
            let rep = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            match rep {
                Some(c) => {
                    out.push(c);
                    rest = &tail[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}


/// "A1:B2" → ((0,0,1,1))，0 基；非法返回 None。
fn parse_merge_ref(r: &str) -> Option<(usize, usize, usize, usize)> {
    let (a, b) = r.split_once(':')?;
    let (r1, c1) = parse_cell_ref(a)?;
    let (r2, c2) = parse_cell_ref(b)?;
    Some((r1, c1, r2.max(r1), c2.max(c1)))
}

fn parse_cell_ref(s: &str) -> Option<(usize, usize)> {
    let mut col = 0usize;
    let mut idx = 0usize;
    for (i, ch) in s.char_indices() {
        if ch.is_ascii_alphabetic() {
            col = col * 26 + (ch.to_ascii_uppercase() as usize - 'A' as usize + 1);
            idx = i + ch.len_utf8();
        } else {
            break;
        }
    }
    if col == 0 {
        return None;
    }
    let row = s[idx..].parse::<usize>().ok()?;
    if row == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

/// 流式读 sheet 行（`max_rows` 为加载阶段上限，全量阶段传 usize::MAX）。
/// 返回 (rows, total_rows_seen)。
fn read_sheet_rows(
    zip: &mut zip::ZipArchive<std::fs::File>,
    part: &str,
    shared: &[String],
    styles: &CellStyles,
    max_rows: usize,
) -> Result<(Vec<Vec<String>>, usize, Vec<(usize, usize, usize, usize)>), String> {
    let f = zip.by_name(part).map_err(|e| format!("缺少 {part}: {e}"))?;
    let mut merges = Vec::new();
    let (rows, total) = parse_rows(BufReader::new(f), shared, styles, max_rows, &mut merges);
    Ok((rows, total, merges))
}

/// 老式 .xls（BIFF8）：calamine 原生支持，转成与 xlsx 同一套 Workbook 模型。
/// 全量转换（calamine 本来就把 range 读在内存里），不做行列截断。
pub fn parse_xls(path: &str) -> Result<Workbook, String> {
    use calamine::{open_workbook_auto, Data, Reader};
    let mut book = open_workbook_auto(path).map_err(|e| format!("xls 打开失败: {e}"))?;
    let names: Vec<String> = book.sheet_names().to_owned();
    let mut out = Workbook::default();
    for name in names {
        let Ok(range) = book.worksheet_range(&name) else {
            continue;
        };
        let total_rows = range.height();
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(total_rows);
        for row in range.rows() {
            let mut cells: Vec<String> = Vec::with_capacity(row.len());
            for cell in row.iter() {
                cells.push(match cell {
                    Data::Empty => String::new(),
                    other => other.to_string(),
                });
            }
            while cells.last().is_some_and(|s| s.is_empty()) {
                cells.pop();
            }
            rows.push(cells);
        }
        if rows.is_empty() {
            continue;
        }
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        out.sheets.push(Sheet {
            name,
            rows: Arc::new(rows),
            hits: Arc::new(Vec::new()),
            total_rows,
            merges: Arc::new(Vec::new()),
            cols,
            header: None,
        });
    }
    if out.sheets.is_empty() {
        return Err("工作簿没有可显示的单元格".into());
    }
    Ok(out)
}

/// 首屏阶段提前停止逐行 XML 解析后，对剩余 sheet XML 做轻量字节扫描：
/// 只统计后续 `<row>` 数量（补全 `total_rows`）并抓取尾部 `<mergeCell ref="...">`。
/// 不构造任何单元格字符串，避免为统计行数把 74MB 大表全部解析一遍。
fn scan_sheet_tail<R: Read>(
    mut src: R,
    extra_rows: &mut usize,
    merges: &mut Vec<(usize, usize, usize, usize)>,
) {
    const CHUNK: usize = 64 * 1024;
    let mut buf = vec![0u8; CHUNK * 2];
    let mut carry = 0usize;
    loop {
        let n = src.read(&mut buf[carry..]).unwrap_or(0);
        let eof = n == 0;
        let total = carry + n;
        let mut i = 0usize;
        let mut pending_from: Option<usize> = None;
        while let Some(off) = buf[i..total].iter().position(|&b| b == b'<') {
            let start = i + off;
            let Some(rel_end) = buf[start..total].iter().position(|&b| b == b'>') else {
                if !eof {
                    pending_from = Some(start);
                }
                break;
            };
            let tag = &buf[start..=start + rel_end];
            scan_sheet_tag(tag, extra_rows, merges);
            i = start + rel_end + 1;
        }
        if eof {
            break;
        }
        match pending_from {
            Some(start) if total - start < buf.len() => {
                if start > 0 {
                    buf.copy_within(start..total, 0);
                }
                carry = total - start;
            }
            Some(_) => {
                // 单个标签超过缓冲上限（异常 XML）：不保留，避免无限增长。
                carry = 0;
            }
            None => carry = 0,
        }
    }
}

/// 判断轻量扫描到的完整标签：`<row ...>` 计一行，`<mergeCell ref="..."/>` 收合并区。
fn scan_sheet_tag(
    tag: &[u8],
    extra_rows: &mut usize,
    merges: &mut Vec<(usize, usize, usize, usize)>,
) {
    if tag.len() < 3 || tag[0] != b'<' || tag[1] == b'/' || tag[1] == b'!' || tag[1] == b'?' {
        return;
    }
    let mut name_end = 1usize;
    while name_end < tag.len()
        && !matches!(
            tag[name_end],
            b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'
        )
    {
        name_end += 1;
    }
    let qname = &tag[1..name_end];
    let local = match qname.iter().rposition(|&b| b == b':') {
        Some(colon) => &qname[colon + 1..],
        None => qname,
    };
    if local == b"row" {
        *extra_rows += 1;
        return;
    }
    if local != b"mergeCell" {
        return;
    }
    // 找 `ref="..."` / `ref='...'`。
    let mut j = name_end;
    while j + 4 <= tag.len() {
        if &tag[j..j + 4] == b"ref=" {
            let quote = tag[j + 4];
            if quote == b'"' || quote == b'\'' {
                let vstart = j + 5;
                if let Some(q) = tag[vstart..].iter().position(|&b| b == quote) {
                    if let Ok(s) = std::str::from_utf8(&tag[vstart..vstart + q]) {
                        if let Some(m) = parse_merge_ref(s) {
                            merges.push(m);
                        }
                    }
                }
            }
            break;
        }
        j += 1;
    }
}

/// 通用流式行解析（正式路径与单测共用，避免两套逻辑不一致）。
///
/// 行保留：前 `max_rows` 行；全量阶段传 `usize::MAX`，整表（所有列）都保留。
fn parse_rows<R: std::io::BufRead>(
    src: R,
    shared: &[String],
    styles: &CellStyles,
    max_rows: usize,
    merges: &mut Vec<(usize, usize, usize, usize)>,
) -> (Vec<Vec<String>>, usize) {
    let mut reader = Reader::from_reader(src);
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(max_rows.min(256));
    let mut total_rows = 0usize;
    let mut cur_row: Vec<String> = Vec::new();
    let mut ctype: u8 = 0; // b's' = 共享串
    let mut is_inline = false;
    let mut style_idx: Option<usize> = None;
    let mut in_v = false;
    let mut in_is_t = false;
    let mut cell_text = String::new();
    let mut buf = Vec::new();
    let mut tail_scan = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "row" => cur_row.clear(),
                "mergeCell" => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == "ref" {
                            if let Some(m) = parse_merge_ref(&a.value) {
                                merges.push(m);
                            }
                        }
                    }
                }
                "c" => {
                    ctype = 0;
                    is_inline = false;
                    style_idx = None;
                    for a in e.attributes().flatten() {
                        match a.key.local_name().as_ref() {
                            "t" => match a.value.as_ref() {
                                "s" => ctype = b's',
                                "inlineStr" => is_inline = true,
                                _ => {}
                            },
                            "s" => style_idx = a.value.parse::<usize>().ok(),
                            _ => {}
                        }
                    }
                    cell_text.clear();
                }
                "v" => in_v = true,
                "t" if is_inline => in_is_t = true,
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if e.local_name().as_ref() == "mergeCell" {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == "ref" {
                            if let Some(m) = parse_merge_ref(&a.value) {
                                merges.push(m);
                            }
                        }
                    }
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "c" => {
                    let text = if ctype == b's' {
                        cell_text
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i))
                            .cloned()
                            .unwrap_or_default()
                    } else if is_inline {
                        cell_text.clone()
                    } else {
                        format_cell_value(&cell_text, styles, style_idx)
                    };
                    cur_row.push(text.trim().to_string());
                    ctype = 0;
                    is_inline = false;
                    in_v = false;
                    in_is_t = false;
                    cell_text.clear();
                }
                "row" => {
                    let r = total_rows;
                    total_rows += 1;
                    let mut row = std::mem::take(&mut cur_row);
                    while row.last().is_some_and(|s| s.is_empty()) {
                        row.pop();
                    }
                    let keep = r < max_rows;
                    if keep {
                        // 稀疏填充到行号 r
                        while rows.len() < r {
                            rows.push(Vec::new());
                        }
                        if rows.len() == r {
                            rows.push(row);
                        } else {
                            rows[r] = row;
                        }
                    }
                    // 首屏行已读满：后面的行不再逐格解析，交给字节级扫描只统计
                    // 总行数并补抓尾部合并区（大表从秒级降到百毫秒级）。
                    if max_rows != usize::MAX && total_rows >= max_rows {
                        tail_scan = true;
                        break;
                    }
                }
                "v" => in_v = false,
                "t" => in_is_t = false,
                _ => {}
            },
            Ok(Event::Text(t)) => {
                if in_v || in_is_t {
                    let raw = t.into_inner();
                    if let Ok(s) = quick_xml::escape::unescape(raw.as_ref()) {
                        cell_text.push_str(&s);
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_v || in_is_t {
                    cell_text.push_str(&general_ref(r));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    if tail_scan {
        let rest = reader.into_inner();
        let mut extra_rows = 0usize;
        scan_sheet_tail(rest, &mut extra_rows, merges);
        total_rows += extra_rows;
    }
    (rows, total_rows)
}

/// 命中重算：给定实际命中词（来自 service 摘要 `<b>`），逐格 contains。
pub fn recompute_hits(wb: &mut Workbook, words: &[String]) {
    let words: Vec<String> = words
        .iter()
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty() && w.len() <= 64)
        .collect();
    if words.is_empty() {
        return;
    }
    for sheet in &mut wb.sheets {
        let mut hits: Vec<(usize, usize)> = Vec::new();
        for (r, row) in sheet.rows.iter().enumerate() {
            if row.is_empty() {
                continue;
            }
            // 行级一次小写，再逐格判断（格内用原串 contains，中文无大小写问题；
            // 英文按小写后的行判断，漏判极少，换来 10 倍速度）。
            let joined: String = {
                let mut j = String::new();
                for c in row {
                    j.push_str(c);
                    j.push('\u{1}');
                }
                j.to_ascii_lowercase()
            };
            if !words.iter().any(|w| joined.contains(w.as_str())) {
                continue;
            }
            for (c, cell) in row.iter().enumerate() {
                if cell.is_empty() {
                    continue;
                }
                let low = cell.to_ascii_lowercase();
                if words.iter().any(|w| low.contains(w.as_str())) {
                    hits.push((r, c));
                }
            }
        }
        sheet.hits = Arc::new(hits);
    }
    if let Some(i) = wb.sheets.iter().position(|s| !s.hits.is_empty()) {
        wb.focus_sheet = i;
    }
}

/// 列号 → Excel 列标（0 → A, 25 → Z, 26 → AA）。
pub fn col_label(mut c: usize) -> String {
    let mut s = String::new();
    loop {
        s.insert(0, (b'A' + (c % 26) as u8) as char);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_labels() {
        assert_eq!(col_label(0), "A");
        assert_eq!(col_label(25), "Z");
        assert_eq!(col_label(26), "AA");
        assert_eq!(col_label(27), "AB");
    }

    #[test]
    fn parse_xls_smoke_env() {
        let Ok(path) = std::env::var("FINDX_XLS_SMOKE") else {
            return;
        };
        let wb = parse_xls(&path).expect("parse_xls");
        assert!(!wb.sheets.is_empty());
        assert!(wb
            .sheets
            .iter()
            .any(|s| s.rows.iter().any(|r| r.iter().any(|c| !c.is_empty()))));
    }

    #[test]
    fn row_parse_with_shared_and_number() {
        let xml = r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
            <row r="2"><c r="A2"><v>42</v></c><c r="B2" t="inlineStr"><is><t>内联</t></is></c></row>
        </sheetData></worksheet>"#;
        // 直接测 XML 解析核心（不经 zip）
        let shared = vec!["甲乙".to_string(), "丙丁".to_string()];
        let mut merges = Vec::new();
        let (rows, total) = parse_rows(
            std::io::Cursor::new(xml.as_bytes()),
            &shared,
            &CellStyles::default(),
            usize::MAX,
            &mut merges,
        );
        assert_eq!(total, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec!["甲乙".to_string(), "丙丁".to_string()]);
        assert_eq!(rows[1], vec!["42".to_string(), "内联".to_string()]);
    }


    /// 批注（xl/comments1.xml）要出现在「批注」工作表里（索引已含，预览可见）。
    #[test]
    fn comments_sheet_from_xlsx_parts() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.xlsx");
        let f = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        let parts = [
            ("[Content_Types].xml", r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#),
            ("_rels/.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#),
            ("xl/workbook.xml", r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="表一" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
            ("xl/worksheets/sheet1.xml", r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#),
            ("xl/comments1.xml", r#"<?xml version="1.0"?><comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><commentList><comment ref="A1"><text><r><t>批注文字</t></r></text></comment></commentList></comments>"#),
        ];
        for (n, body) in parts {
            zip.start_file(n, opt).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let wb = parse_inner(path.to_str().unwrap(), None).unwrap();
        let notes = wb
            .sheets
            .iter()
            .find(|s| s.name == "批注")
            .expect("comments sheet");
        assert_eq!(notes.rows.len(), 1);
        assert_eq!(notes.rows[0][0], "表一!A1");
        assert_eq!(notes.rows[0][1], "批注文字");
    }

    /// 日期序列号换算（1900 系统）：44866 = 2022-10-01，0.5 = 12:00。
    #[test]
    fn excel_serial_dates() {
        assert_eq!(excel_serial_to_text(44866.0), "2022-11-01");
        assert_eq!(excel_serial_to_text(1.0), "1900-01-01");
        assert_eq!(excel_serial_to_text(0.5), "12:00");
        assert_eq!(excel_serial_to_text(44866.5), "2022-11-01 12:00");
        // 2024-02-29（闰年）
        assert_eq!(excel_serial_to_text(45351.0), "2024-02-29");
    }

    /// 百分比 / 千分位 / 普通小数。
    #[test]
    fn cell_number_formats() {
        let mut styles = CellStyles::default();
        styles.xf_numfmt = vec![0, 10, 4, 2];
        styles.custom.insert(4, "#,##0".into());
        assert_eq!(format_cell_value("0.123", &styles, Some(1)), "12.3%");
        assert_eq!(format_cell_value("1234567", &styles, Some(2)), "1,234,567");
        assert_eq!(format_cell_value("42", &styles, Some(0)), "42");
        assert_eq!(format_cell_value("3.14000", &styles, Some(3)), "3.14");
        // 无样式：仍按普通数字去尾零
        assert_eq!(format_cell_value("2.5000", &styles, None), "2.5");
    }

    /// styles.xml → cellXfs/numFmts 解析 + 单元格按样式格式化。
    #[test]
    fn styles_drive_cell_formatting() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fmt.xlsx");
        let f = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        let parts = [
            ("[Content_Types].xml", r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#),
            ("_rels/.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#),
            ("xl/workbook.xml", r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="表" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
            ("xl/styles.xml", r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="1"><numFmt numFmtId="164" formatCode="yyyy&quot;年&quot;m&quot;月&quot;d&quot;日&quot;"/></numFmts><cellXfs count="3"><xf numFmtId="164"/><xf numFmtId="10"/><xf numFmtId="0"/></cellXfs></styleSheet>"#),
            ("xl/worksheets/sheet1.xml", r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" s="0"><v>44866</v></c><c r="B1" s="1"><v>0.125</v></c><c r="C1" s="2"><v>42</v></c></row></sheetData></worksheet>"#),
        ];
        for (n, body) in parts {
            zip.start_file(n, opt).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let wb = parse_inner(path.to_str().unwrap(), None).unwrap();
        let rows = &wb.sheets[0].rows;
        assert_eq!(rows[0][0], "2022-11-01");
        assert_eq!(rows[0][1], "12.5%");
        assert_eq!(rows[0][2], "42");
    }

    /// mergeCells 区域解析 + 渲染所需锚点数据。
    #[test]
    fn merge_cells_are_captured() {
        let xml = r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c></row>
        </sheetData><mergeCells count="2">
            <mergeCell ref="A1:C1"/>
            <mergeCell ref="B2:D3"/>
        </mergeCells></worksheet>"#;
        let shared = vec!["合并头".to_string()];
        let mut merges = Vec::new();
        let (rows, total) = parse_rows(
            std::io::Cursor::new(xml.as_bytes()),
            &shared,
            &CellStyles::default(),
            usize::MAX,
            &mut merges,
        );
        assert_eq!(total, 1);
        assert_eq!(rows[0][0], "合并头");
        assert_eq!(merges, vec![(0, 0, 0, 2), (1, 1, 2, 3)]);
    }

    /// 首屏只保留前 max_rows 行，但总行数与尾部合并单元格仍必须准确。
    #[test]
    fn fast_row_limit_counts_rest_and_keeps_tail_merges() {
        let mut xml = String::from(r#"<worksheet><sheetData>"#);
        for r in 1..=6 {
            xml.push_str(&format!(
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c></row>"#
            ));
        }
        xml.push_str(
            r#"</sheetData><mergeCells count="2"><mergeCell ref="A1:B2"/><mergeCell ref="D5:E6"/></mergeCells></worksheet>"#,
        );
        let mut merges = Vec::new();
        let (rows, total) = parse_rows(
            std::io::Cursor::new(xml.as_bytes()),
            &[],
            &CellStyles::default(),
            2,
            &mut merges,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0], "1");
        assert_eq!(rows[1][0], "2");
        assert_eq!(total, 6, "提前停止后仍应统计剩余行数");
        assert_eq!(
            merges,
            vec![(0, 0, 1, 1), (4, 3, 5, 4)],
            "尾部 mergeCells 必须保留"
        );
    }

    /// 字节扫描跨缓冲边界：标签被切成多块也要正确识别行数与合并区。
    #[test]
    fn tail_scan_handles_chunk_boundaries() {
        struct TinyChunks<'a>(&'a [u8]);
        impl std::io::Read for TinyChunks<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() || buf.is_empty() {
                    return Ok(0);
                }
                let n = self.0.len().min(buf.len()).min(3);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let xml = br#"<rowBreaks><brk id="1"/></rowBreaks><row r="7"/><row r="8"></row><mergeCells count="2"><mergeCell ref="A1:B2"/><mergeCell ref="C3:D4"/></mergeCells>"#;
        let mut extra = 0usize;
        let mut merges = Vec::new();
        scan_sheet_tail(TinyChunks(xml), &mut extra, &mut merges);
        assert_eq!(extra, 2, "只统计 row 标签，不把 rowBreaks 算进去");
        assert_eq!(merges, vec![(0, 0, 1, 1), (2, 2, 3, 3)]);
    }

    #[test]
    fn cell_ref_parsing() {
        assert_eq!(parse_cell_ref("A1"), Some((0, 0)));
        assert_eq!(parse_cell_ref("B3"), Some((2, 1)));
        assert_eq!(parse_cell_ref("AA10"), Some((9, 26)));
        assert_eq!(parse_merge_ref("A1:C1"), Some((0, 0, 0, 2)));
        assert_eq!(parse_merge_ref("bogus"), None);
    }
}
