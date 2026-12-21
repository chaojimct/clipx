//! 内嵌图片的两个纯数据工具：内容指纹、图元（WMF/EMF）判定。
//!
//! 这两个都只依赖字节，属于**格式知识**而不是渲染细节，所以和解析模型一起
//! 放在库里：任何复用本库的项目都需要「同一张图只解码一次」的键，以及
//! 「这段字节浏览器/解码器画不出来」的判定。

/// 64 位内容指纹：同一段字节序列总是得到同一个键。
///
/// 图片字节在解析阶段哈希一次并随模型一起保存（`ImageBlock::key`、
/// `SlideObject::Picture { key, .. }`），渲染帧只读取这个 `u64`。
/// 可见块每帧都会重渲染，若在渲染路径里对几 MB 的 JPEG 重新哈希，
/// 哈希本身就会变成滚动卡顿的来源。
pub fn image_key(bytes: &[u8]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // 先混入长度，避免极少数前缀相同、长度不同的碰撞。
    h.write_usize(bytes.len());
    bytes.hash(&mut h);
    h.finish()
}

/// 是否是 WMF/EMF 图元（这类字节不能直接交给常规图片解码器，需要先栅格化）。
///
/// 判定只做头部签名，O(1)，可在解析热路径上安全调用。
pub fn is_metafile_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // Placeable WMF
    if bytes.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        return true;
    }
    // 标准 WMF（memory metafile）
    if bytes.starts_with(&[0x01, 0x00, 0x09, 0x00]) || bytes.starts_with(&[0x02, 0x00, 0x09, 0x00])
    {
        return true;
    }
    // EMF：record type 1 + " EMF" 签名在偏移 40
    if bytes.starts_with(&[0x01, 0x00, 0x00, 0x00])
        && bytes.len() >= 44
        && &bytes[40..44] == b" EMF"
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_key_is_stable_and_length_sensitive() {
        let a = image_key(b"same bytes");
        assert_eq!(a, image_key(b"same bytes"));
        assert_ne!(a, image_key(b"same byte"));
        assert_ne!(image_key(b"ab"), image_key(b"ba"));
    }

    #[test]
    fn metafile_signatures_detected() {
        assert!(is_metafile_bytes(&[0xD7, 0xCD, 0xC6, 0x9A, 0x00]));
        assert!(is_metafile_bytes(&[0x01, 0x00, 0x09, 0x00]));
        assert!(is_metafile_bytes(&[0x02, 0x00, 0x09, 0x00]));
        let mut emf = vec![0x01, 0x00, 0x00, 0x00];
        emf.resize(40, 0);
        emf.extend_from_slice(b" EMF");
        assert!(is_metafile_bytes(&emf));
        assert!(!is_metafile_bytes(b"\xFF\xD8\xFF\xE0")); // JPEG
        assert!(!is_metafile_bytes(b"\x89PNG"));
        assert!(!is_metafile_bytes(b""));
    }
}