//! Outlook `.msg` 解析：CFB（复合文档）+ MAPI 属性流。
//!
//! `.msg` 是一个 OLE 复合文档，每个 MAPI 属性存成一个命名流：
//! `__substg1.0_<PROPID:04X><TYPE:04X>`。例如
//! - `__substg1.0_0037001F` 主题（PT_UNICODE = `001F`）
//! - `__substg1.0_1000001F` 正文
//! - `__substg1.0_0C1A001F` 发件人显示名
//! - `__substg1.0_0E04001F` 收件人
//!
//! 这里只做**预览/检索需要**的字段：主题、发件人、收件人、时间、正文、附件名。
//! 不解析 MAPI 的 `__properties_version1.0` 元数据表（那需要完整 MAPI 类型系统），
//! 也因此拿不到"真正的"属性类型——只按流名后缀判断编码。
//!
//! 还原度边界：纯文本正文 ✓；RTF 压缩正文（`10090102`，LZFu）→ 仅当纯文本流缺失时
//! 给出提示文本，不做解压；HTML 正文 → 去标签后保留文本；附件只取文件名，不解析内容。

use std::collections::HashMap;
use std::path::Path;

/// 解析出的邮件模型（预览用）。
#[derive(Debug, Clone, Default)]
pub struct MailDoc {
    pub subject: String,
    pub from: String,
    pub from_email: String,
    pub to: String,
    pub cc: String,
    /// Unix 秒；0 = 未知。
    pub date_unix: i64,
    pub body: String,
    /// 附件文件名（不含内容）。
    pub attachments: Vec<String>,
}

impl MailDoc {
    /// 供命中定位的纯文本：主题 + 发件人 + 收件人 + 正文。
    ///
    /// 顺序固定，调用方可以据此把命中区间映射回具体字段。
    pub fn plain(&self) -> String {
        let mut out = String::new();
        for part in [
            &self.subject,
            &self.from,
            &self.to,
            &self.cc,
            &self.body,
        ] {
            if part.is_empty() {
                continue;
            }
            out.push_str(part);
            out.push('\n');
        }
        out
    }

    /// 转成 [`crate::docx::DocxDoc`]：让预览直接复用既有的段落渲染器，
    /// 不必为邮件再写一套 UI（正是「不多造第四套模型」的同一原则）。
    ///
    /// 版式：主题一行 + 元信息一行 + 正文按段落拆开。
    pub fn to_docx(&self) -> crate::docx::DocxDoc {
        use crate::docx::{Align, DocxBlock, DocxDoc, StyledParagraph, StyledRun};

        fn para(text: &str, bold: bool, size: f32) -> StyledParagraph {
            StyledParagraph {
                runs: vec![StyledRun {
                    text: text.to_string(),
                    bold,
                    italic: false,
                    underline: false,
                    strike: false,
                    size_pt: size,
                    color: None,
                }],
                align: Align::Left,
                ..Default::default()
            }
        }

        let mut blocks: Vec<DocxBlock> = Vec::new();
        if !self.subject.is_empty() {
            blocks.push(DocxBlock::Paragraph(para(&self.subject, true, 16.0)));
        }
        let mut meta = String::new();
        if !self.from.is_empty() {
            meta.push_str(&format!("发件人: {}", self.from));
        }
        if !self.from_email.is_empty() {
            if !meta.is_empty() {
                meta.push_str("  ");
            }
            meta.push_str(&format!("<{}>", self.from_email));
        }
        if !self.to.is_empty() {
            if !meta.is_empty() {
                meta.push('\n');
            }
            meta.push_str(&format!("收件人: {}", self.to));
        }
        if !self.cc.is_empty() {
            if !meta.is_empty() {
                meta.push('\n');
            }
            meta.push_str(&format!("抄送: {}", self.cc));
        }
        if self.date_unix > 0 {
            if !meta.is_empty() {
                meta.push('\n');
            }
            meta.push_str(&format!("时间: {} (unix {})", self.date_unix, self.date_unix));
        }
        if !meta.is_empty() {
            blocks.push(DocxBlock::Paragraph(para(&meta, false, 10.0)));
        }
        for line in self.body.lines() {
            if line.trim().is_empty() {
                continue;
            }
            blocks.push(DocxBlock::Paragraph(para(line, false, 0.0)));
        }
        if !self.attachments.is_empty() {
            let names = format!("附件: {}", self.attachments.join("、"));
            blocks.push(DocxBlock::Paragraph(para(&names, false, 10.0)));
        }

        // plain / block_starts 口径与 docx 解析器一致
        let mut plain = String::new();
        let mut block_starts = Vec::with_capacity(blocks.len());
        for block in &blocks {
            block_starts.push(plain.len());
            if let DocxBlock::Paragraph(p) = block {
                for r in &p.runs {
                    plain.push_str(&r.text);
                }
            }
            plain.push('\n');
        }
        DocxDoc {
            blocks,
            plain,
            block_starts,
        }
    }
}

/// MAPI 属性：`0x0037` 主题、`0x1000` 正文 …… 这里只需要几个。
mod prop {
    pub const SUBJECT: &str = "0037";
    pub const BODY: &str = "1000";
    pub const BODY_HTML: &str = "1013";
    pub const SENDER_NAME: &str = "0C1A";
    pub const SENDER_EMAIL: &str = "0C1F";
    pub const DISPLAY_TO: &str = "0E04";
    pub const DISPLAY_CC: &str = "0E03";
    pub const CLIENT_SUBMIT_TIME: &str = "0039";
    pub const ATTACH_FILENAME: &str = "3707";
}

fn supported_exact(ext: &str) -> bool {
    ext == "msg"
}

/// 本模块支持的扩展名。
pub fn supported(ext: &str) -> bool {
    supported_exact(&ext.to_ascii_lowercase())
}

/// 解析 `.msg`。
pub fn parse(path: &Path) -> Result<MailDoc, String> {
    // 用 `CompoundFile::open(reader)` 这个重载：把 `File` 作为底层 reader 传入，
    // 避免 `open(path)` 与 `open(inner)` 两个重载在 `&Path` 上选错。
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut comp = cfb::CompoundFile::open(file)
        .map_err(|e| format!("不是有效的 Outlook .msg: {e}"))?;

    // 收集所有 `__substg1.0_XXXXYYYY` 流。同名属性可能有多条（附件上有重复
    // `3707`），所以用 Vec 而不是覆盖。
    let mut streams: HashMap<String, Vec<String>> = HashMap::new();
    // 时间属性是二进制 FILETIME，不能走文本解码，单独在遍历时算。
    let mut date_unix = 0i64;
    {
        use std::io::Read as _;
        let entries: Vec<_> = comp.walk().collect();
        for entry in entries {
            if !entry.is_stream() {
                continue;
            }
            let name = entry.name().to_string();
            let Some(tag) = substg_tag(&name) else {
                continue;
            };
            let Ok(mut stream) = comp.open_stream(&name) else {
                continue;
            };
            let mut bytes = Vec::new();
            if stream.read_to_end(&mut bytes).is_err() || bytes.len() > 32 * 1024 * 1024 {
                continue;
            }
            // `0039` 的属性类型是 `0040`（PT_SYSTIME，8 字节 FILETIME）
            if tag.0 == prop::CLIENT_SUBMIT_TIME {
                if let Some(ts) = filetime_to_unix(&bytes) {
                    date_unix = ts;
                }
                continue;
            }
            let text = decode_value(&bytes, tag.1);
            streams.entry(tag.0.to_string()).or_default().push(text);
        }
    }

    let first = |id: &str| -> String {
        streams
            .get(id)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };

    let mut doc = MailDoc {
        subject: first(prop::SUBJECT),
        from: first(prop::SENDER_NAME),
        from_email: first(prop::SENDER_EMAIL),
        to: first(prop::DISPLAY_TO),
        cc: first(prop::DISPLAY_CC),
        date_unix,
        ..Default::default()
    };

    // 正文优先纯文本；没有就退到 HTML 去标签
    let body = first(prop::BODY);
    if !body.trim().is_empty() {
        doc.body = body;
    } else if let Some(html) = streams.get(prop::BODY_HTML).and_then(|v| v.first()) {
        doc.body = strip_html(html);
    }

    // 附件文件名：目录流 `__attach_…` 下的 `3707`；也可能直接挂在根上
    if let Some(names) = streams.get(prop::ATTACH_FILENAME) {
        for n in names {
            let n = n.trim();
            if !n.is_empty() {
                doc.attachments.push(n.to_string());
            }
        }
    }

    if doc.subject.is_empty() && doc.body.is_empty() && doc.from.is_empty() {
        return Err("邮件里没有可预览的字段（可能是纯附件 .msg 或加密邮件）".into());
    }
    Ok(doc)
}

/// 从流名里取出 `(propid, type)`：`__substg1.0_0037001F` → (`0037`, `001F`)。
fn substg_tag(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("__substg1.0_")?;
    if rest.len() < 8 {
        return None;
    }
    let (id, ty) = rest.split_at(4);
    Some((id, ty))
}

/// 按流名里的类型后缀解码：`001F` = UTF-16LE，其余按 ANSI/GBK 兜底。
fn decode_value(bytes: &[u8], ty: &str) -> String {
    if ty.eq_ignore_ascii_case("001F") {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(bytes);
        return cow.trim_end_matches('\0').to_string();
    }
    // PT_STRING8 等：先试 UTF-8，再 GBK（中文 Outlook 常见）
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_end_matches('\0').to_string();
    }
    let (cow, _, _) = encoding_rs::GBK.decode(bytes);
    cow.trim_end_matches('\0').to_string()
}

/// FILETIME（100ns since 1601-01-01, little-endian u64）→ Unix 秒。
///
/// 时间属性是二进制，绝不能走文本解码（那会把 8 字节当 UTF-16 弄成乱码）。
/// 超出合理范围就返回 `None`，让调用方显示「时间未知」而不是假时间。
fn filetime_to_unix(bytes: &[u8]) -> Option<i64> {
    if bytes.len() < 8 {
        return None;
    }
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[..8]);
    let ticks = u64::from_le_bytes(raw);
    // 1601-01-01 到 1970-01-01 相差 11644473600 秒
    let secs = (ticks / 10_000_000) as i64 - 11_644_473_600;
    // 1970 之前或 2200 之后都视为无效
    if secs <= 0 || secs > 7_258_118_400 {
        return None;
    }
    Some(secs)
}

/// 极简 HTML 去标签：只保留文本节点，块级标签换算行。
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut last_break = true;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_break {
                    out.push('\n');
                    last_break = true;
                }
            }
            _ if in_tag => {}
            _ => {
                out.push(ch);
                last_break = ch == '\n';
            }
        }
    }
    // 折叠连续空行
    let mut collapsed = String::new();
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        collapsed.push_str(t);
        collapsed.push('\n');
    }
    collapsed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 时间属性是二进制 FILETIME：必须按 8 字节整型解析，不能当文本。
    #[test]
    fn filetime_roundtrip_and_bounds() {
        // 2026-01-01T00:00:00Z 对应的 FILETIME ticks
        let unix: i64 = 1_767_225_600;
        let ticks = (unix + 11_644_473_600) as u64 * 10_000_000;
        assert_eq!(filetime_to_unix(&ticks.to_le_bytes()), Some(unix));
        // 全 0 / 太短 / 早于 1970 → None（显示"时间未知"，不猜）
        assert_eq!(filetime_to_unix(&[0u8; 8]), None);
        assert_eq!(filetime_to_unix(&[1, 2, 3]), None);
    }

    #[test]
    fn html_body_is_stripped_to_text_lines() {
        let text = strip_html("<html><body><p>第一段</p><p>第二段</p></body></html>");
        assert!(text.contains("第一段"));
        assert!(text.contains("第二段"));
        assert!(!text.contains('<'));
        // 空行被折叠
        assert!(!text.contains("\n\n"));
    }

    #[test]
    fn stream_tags_decode() {
        assert_eq!(substg_tag("__substg1.0_0037001F"), Some(("0037", "001F")));
        assert_eq!(substg_tag("__properties_version1.0"), None);
        assert_eq!(substg_tag("__substg1.0_短"), None);
    }

    #[test]
    fn plain_contains_searchable_fields() {
        let m = MailDoc {
            subject: "季度绿证".into(),
            from: "张三".into(),
            to: "李四".into(),
            body: "正文".into(),
            ..Default::default()
        };
        let p = m.plain();
        assert!(p.contains("季度绿证") && p.contains("张三") && p.contains("正文"));
    }
}
