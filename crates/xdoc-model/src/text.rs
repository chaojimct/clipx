//! 字节 → 文本 + 编码判定（CSV / 日志 / 无 BOM 的纯文本预览用）。
//!
//! 判定顺序：BOM（UTF-8 / UTF-16 LE / BE）→ 严格 UTF-8 → GBK → 兜底 UTF-8 替换。
//! 这是**格式无关的文本解码**，所以放库里而不是 GUI：任何做文本预览的项目都要用，
//! 且判定口径必须与索引侧一致，否则「预览能看、搜索搜不到」这类问题会反复出现。

/// 解码字节为文本，返回 `(文本, 编码名)`。编码名仅用于 UI 展示。
pub fn decode_bytes(bytes: &[u8]) -> (String, &'static str) {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(&bytes[3..]).into_owned(), "UTF-8");
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return (cow.into_owned(), "UTF-16 LE");
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return (cow.into_owned(), "UTF-16 BE");
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return (s.to_string(), "UTF-8");
    }
    let (cow, _, had_errors) = encoding_rs::GBK.decode(bytes);
    if !had_errors {
        return (cow.into_owned(), "GBK");
    }
    (String::from_utf8_lossy(bytes).into_owned(), "UTF-8（替换）")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_and_bom_variants() {
        assert_eq!(decode_bytes("你好".as_bytes()).0, "你好");
        assert_eq!(decode_bytes("\u{FEFF}hello".as_bytes()).0, "hello");
        let utf16le = [0xFF, 0xFE, 0x60, 0x4F, 0x7D, 0x59];
        assert_eq!(decode_bytes(&utf16le).1, "UTF-16 LE");
    }

    #[test]
    fn falls_back_to_gbk_for_chinese_ansi() {
        // "中文" 的 GBK 编码
        let gbk = [0xD6, 0xD0, 0xCE, 0xC4];
        let (text, enc) = decode_bytes(&gbk);
        assert_eq!(enc, "GBK");
        assert_eq!(text, "中文");
    }
}