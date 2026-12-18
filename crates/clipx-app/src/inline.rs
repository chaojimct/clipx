//! 行内补全（Inline Suggest，实验性）：任意应用键入时跟随小窗。
//!
//! - buffer 只收 `[a-zA-Z0-9@._/:-]`，空格/标点/切焦点即重置（调用方经 `InlineReset`）。
//! - 检索：收藏前缀优先，其次常用+最近（store.search_inline），短语前缀放最前。
//! - 密码框/黑名单/自家窗口永不触发（调用方在 handle 前过滤）。

use clipx_core::EntryMeta;
use clipx_store::Store;

use crate::settings::Settings;

#[derive(Debug, Clone)]
pub struct InlineItem {
    pub id: i64,
    pub preview: String,
    pub pinned: bool,
    pub badge: &'static str,
    /// 原文前缀命中（ghost 只给这一档画后缀；排序也靠它排前面）。
    pub is_prefix: bool,
}

/// GPUI 一帧。
#[derive(Clone, Debug, Default)]
pub struct InlineFrame {
    pub show: bool,
    pub dark: bool,
    pub glass: bool,
    /// (preview, badge, pinned, 命中区间[字符下标])
    pub rows: Vec<(String, String, bool, Option<(usize, usize)>)>,
    pub selected: usize,
    pub hint: String,
    pub opacity: f32,
    pub win_w: f32,
    pub win_h: f32,
    pub ax: i32,
    pub ay: i32,
    /// 首次显示：需要 show + 重新落位；存量更新只换内容/移动。
    pub newly_shown: bool,
    /// 单行提示卡（光标右上角的补全预览），false = 展开的候选列表。
    pub compact: bool,
    /// 队列 HUD 此刻的独立落位矩形（物理像素）：`Some` 时补全卡片贴在它右侧
    /// 出现，HUD 本身保持不动（避免补全卡片出现/消失导致 HUD 横跳闪烁）。
    pub beside_hud: Option<(i32, i32, i32, i32)>,
    /// 跟随动画开关（设置「浮窗跟随平滑动画」，默认开）。
    pub follow_anim: bool,
}

pub enum InlineMsg {
    Frame(Box<InlineFrame>),
    Hide,
}

static INLINE_TX: std::sync::OnceLock<std::sync::mpsc::Sender<InlineMsg>> =
    std::sync::OnceLock::new();

pub fn install_inline_sender(tx: std::sync::mpsc::Sender<InlineMsg>) -> bool {
    INLINE_TX.set(tx).is_ok()
}

pub fn publish_inline(msg: InlineMsg) {
    if let Some(tx) = INLINE_TX.get() {
        let _ = tx.send(msg);
    }
}

/// 行内条目 id 约定（与主列表 `ItemId` 独立，Step 1 迁移 inline 时再统一）：
/// 短语行为 `-((i)+1)`（见 `phrase_prefix_items`），库行即入库 id。
pub(crate) fn is_inline_phrase(id: i64) -> bool {
    id < 0
}

/// 负 id 还原短语下标（`is_inline_phrase` 为真时调用）。
pub(crate) fn inline_phrase_idx(id: i64) -> Option<usize> {
    if id < 0 {
        Some(((-id) as usize).saturating_sub(1))
    } else {
        None
    }
}

pub fn is_allowed(settings: &Settings) -> bool {
    settings.inline_enabled
}

/// 忽略大小写的前缀判定（按字符，不按字节）。
pub fn starts_with_ci(hay: &str, needle: &str) -> bool {
    let mut h = hay.chars();
    for n in needle.chars() {
        match h.next() {
            Some(c) if c.eq_ignore_ascii_case(&n) => {}
            _ => return false,
        }
    }
    true
}

pub fn normalize_query(buf: &str) -> String {
    buf.trim().to_string()
}

/// 单字符是否进入 buffer。
pub fn push_char(buf: &mut String, c: char) -> bool {
    if buf.len() >= 48 {
        return false;
    }
    if c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '/' | ':') {
        buf.push(c);
        true
    } else {
        false
    }
}

fn phrase_prefix_items(settings: &Settings, q: &str) -> Vec<InlineItem> {
    let ql = q.to_lowercase();
    let mut out = Vec::new();
    for (i, p) in settings.phrases.iter().enumerate() {
        if p.content.is_empty() {
            continue;
        }
        let cl = p.content.to_lowercase();
        let pl = p.phrase.to_lowercase();
        if cl.starts_with(&ql) || (!pl.is_empty() && pl.starts_with(&ql)) {
            let mut preview = p.content.lines().next().unwrap_or("").trim().to_string();
            if preview.chars().count() > 60 {
                let end = preview
                    .char_indices()
                    .nth(60)
                    .map(|(i, _)| i)
                    .unwrap_or(preview.len());
                preview.truncate(end);
                preview.push('…');
            }
            let is_prefix = starts_with_ci(&preview, &ql);
            out.push(InlineItem {
                is_prefix,
                id: -((i as i64) + 1),
                preview,
                pinned: true,
                badge: "短语",
            });
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

pub fn query_items(store: &Store, settings: &Settings, query: &str) -> Vec<InlineItem> {
    let q = normalize_query(query);
    if (q.chars().count() as i64) < settings.inline_min_len.max(2) {
        return Vec::new();
    }
    let mut out = phrase_prefix_items(settings, &q);
    // 开窗渲染只取前 INLINE_VIEW 行（滚动跟随选中，见 push_inline_ui），
    // 这里多取一些做滚动池；上限走设置（默认 5，最大 20）。
    let limit = settings.inline_max_items.clamp(1, 20) as i64;
    let rows: Vec<EntryMeta> = store.search_inline(&q, limit);
    for m in rows {
        if out.len() >= limit as usize {
            break;
        }
        // 短语已覆盖同文时去重（preview 相同即跳过）。
        if out.iter().any(|it| it.preview == m.preview) {
            continue;
        }
        let mut preview = m.preview.lines().next().unwrap_or("").to_string();
        if preview.chars().count() > 60 {
            let end = preview
                .char_indices()
                .nth(60)
                .map(|(i, _)| i)
                .unwrap_or(preview.len());
            preview.truncate(end);
            preview.push('…');
        }
        let badge = if m.pinned { "★" } else { "🕘" };
        out.push(InlineItem {
            is_prefix: starts_with_ci(&preview, &q) && !preview.contains('\n') && preview.chars().count() <= 60,
            id: m.id,
            preview,
            pinned: m.pinned,
            badge,
        });
    }
    // 前缀命中排前面（ghost/Tab 补后缀只认这一档）；同档里越短越前。
    out.sort_by(|a, b| {
        b.is_prefix
            .cmp(&a.is_prefix)
            .then(a.preview.chars().count().cmp(&b.preview.chars().count()))
    });
    out
}

/// 前台应用是否命中黑名单（小写比对，支持 `wechat` 匹配 `WeChat.exe`）。
pub fn app_suppressed(exe_base_lower: &str, settings: &Settings) -> bool {
    if exe_base_lower.is_empty() {
        return false;
    }
    let hit = |list: &[String]| {
        list.iter().any(|a| {
            let t = a.trim().to_lowercase();
            if t.is_empty() {
                return false;
            }
            let t = t.strip_suffix(".exe").unwrap_or(&t).to_string();
            exe_base_lower == t || exe_base_lower.contains(&t) || t.contains(exe_base_lower)
        })
    };
    hit(&settings.inline_blacklist) || hit(&settings.exclusion_apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_char_filters() {
        let mut s = String::new();
        assert!(push_char(&mut s, 'a'));
        assert!(push_char(&mut s, '@'));
        assert!(!push_char(&mut s, ' '));
        assert!(!push_char(&mut s, '，'));
    }

    #[test]
    fn app_suppressed_matches() {
        let mut st = Settings::default();
        st.inline_blacklist = vec!["WeChat".into()];
        assert!(app_suppressed("wechat", &st));
        assert!(!app_suppressed("chrome", &st));
    }

    #[test]
    fn inline_phrase_id_roundtrip() {
        // 行内 id 约定独立于主列表 ItemId（Step 1 只收包络，约定不动）。
        assert!(is_inline_phrase(-1));
        assert!(is_inline_phrase(-3));
        assert!(!is_inline_phrase(0));
        assert!(!is_inline_phrase(12));
        assert_eq!(inline_phrase_idx(-1), Some(0));
        assert_eq!(inline_phrase_idx(-3), Some(2));
        assert_eq!(inline_phrase_idx(12), None);
    }
}
