//! 行内补全（Inline Suggest，实验性）：任意应用键入时跟随小窗。
//!
//! - buffer 只收 `[a-zA-Z0-9@._/:-]`，空格/标点/切焦点即重置（调用方经 `InlineReset`）。
//! - 检索：收藏前缀优先，其次常用+最近（store.search_inline），短语前缀放最前。
//! - 密码框/黑名单/自家窗口永不触发（调用方在 handle 前过滤）。

use clipx_core::EntryMeta;
use clipx_store::Store;

use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// 默认：前缀优先 + 拼音/包含辅助；收起态只给前缀命中画补全。
    Smart,
    /// 只认原文前缀：最安静。
    Prefix,
    /// 原文+拼音包含：最积极，收起态也展示首条候选。
    Contains,
}

impl MatchMode {
    pub fn from_setting(s: &str) -> Self {
        match s {
            "prefix" => Self::Prefix,
            "contains" => Self::Contains,
            _ => Self::Smart,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Prefix => "prefix",
            Self::Contains => "contains",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InlineItem {
    pub id: i64,
    pub preview: String,
    pub pinned: bool,
    pub badge: &'static str,
    /// 原文前缀命中（ghost 只给这一档画后缀；排序也靠它排前面）。
    pub is_prefix: bool,
    /// 采集时的前台进程基名（小写无 .exe；空串未知）。
    pub source_app: String,
    pub use_count: i64,
    pub last_used_ms: i64,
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

fn phrase_prefix_items(settings: &Settings, q: &str, mode: MatchMode) -> Vec<InlineItem> {
    let ql = q.to_lowercase();
    let mut out = Vec::new();
    for (i, p) in settings.phrases.iter().enumerate() {
        if p.content.is_empty() {
            continue;
        }
        let cl = p.content.to_lowercase();
        let pl = p.phrase.to_lowercase();
        let matched = if mode == MatchMode::Contains {
            cl.contains(&ql) || (!pl.is_empty() && pl.contains(&ql))
        } else {
            cl.starts_with(&ql) || (!pl.is_empty() && pl.starts_with(&ql))
        };
        if matched {
            let raw_first = p.content.lines().next().unwrap_or("").trim();
            if raw_first.is_empty() || raw_first.chars().count() > 120 {
                continue;
            }
            let truncated = raw_first.chars().count() > 60;
            let mut preview = if truncated {
                let end = raw_first
                    .char_indices()
                    .nth(60)
                    .map(|(i, _)| i)
                    .unwrap_or(raw_first.len());
                format!("{}…", &raw_first[..end])
            } else {
                raw_first.to_string()
            };
            if preview.is_empty() {
                preview = "(空)".to_string();
            }
            let is_prefix =
                starts_with_ci(raw_first, q) && !raw_first.contains('\n') && !truncated;
            out.push(InlineItem {
                is_prefix,
                id: -((i as i64) + 1),
                preview,
                pinned: true,
                badge: "短语",
                source_app: String::new(),
                // 短语的使用频次不参与这里的排序；前缀档已经放在最前。
                use_count: 0,
                last_used_ms: 0,
            });
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

/// 单条库候选 → InlineItem：过滤多行/超长/空内容，截断首行；前缀模式兜底校验。
fn inline_item_from_meta(m: EntryMeta, q: &str, mode: MatchMode) -> Option<InlineItem> {
    let raw = m.preview.trim();
    if raw.is_empty() || raw.contains('\n') || raw.chars().count() > 120 {
        return None;
    }
    let first = raw.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return None;
    }
    if mode == MatchMode::Prefix && !starts_with_ci(first, q) {
        return None;
    }
    let truncated = first.chars().count() > 60;
    let preview = if truncated {
        let end = first
            .char_indices()
            .nth(60)
            .map(|(i, _)| i)
            .unwrap_or(first.len());
        format!("{}…", &first[..end])
    } else {
        first.to_string()
    };
    let is_prefix = !truncated && starts_with_ci(first, q);
    let badge = if m.pinned { "★" } else { "🕘" };
    Some(InlineItem {
        is_prefix,
        id: m.id,
        preview,
        pinned: m.pinned,
        badge,
        source_app: m.source_app.trim().to_lowercase(),
        use_count: m.use_count,
        last_used_ms: m.last_used_ms,
    })
}

/// 行内候选排序（稳定）：
/// 短语前缀 > 原文前缀 > 非前缀短语 > 拼音/包含命中；同档内当前应用来源优先，
/// 其次收藏、使用次数、最近使用，最后更短/字典序稳定。
pub fn rank_inline_items(items: &mut [InlineItem], foreground_exe: &str) {
    let exe_lower = foreground_exe.trim().to_lowercase();
    let exe = exe_lower.strip_suffix(".exe").unwrap_or(&exe_lower).to_string();
    let tier = |it: &InlineItem| -> u8 {
        match (is_inline_phrase(it.id), it.is_prefix) {
            (true, true) => 4,
            (false, true) => 3,
            (true, false) => 2,
            (false, false) => 1,
        }
    };
    let affinity = |it: &InlineItem| -> u8 {
        if !exe.is_empty() && !it.source_app.is_empty() && it.source_app == exe {
            1
        } else {
            0
        }
    };
    items.sort_by(|a, b| {
        tier(b)
            .cmp(&tier(a))
            .then(affinity(b).cmp(&affinity(a)))
            .then(b.pinned.cmp(&a.pinned))
            .then(b.use_count.cmp(&a.use_count))
            .then(b.last_used_ms.cmp(&a.last_used_ms))
            .then(a.preview.chars().count().cmp(&b.preview.chars().count()))
            .then(a.preview.cmp(&b.preview))
    });
}

pub fn query_items(
    store: &Store,
    settings: &Settings,
    query: &str,
    foreground_exe: &str,
) -> Vec<InlineItem> {
    let q = normalize_query(query);
    if (q.chars().count() as i64) < settings.inline_min_len.max(2) {
        return Vec::new();
    }
    let mode = MatchMode::from_setting(&settings.inline_match_mode);
    let mut out = phrase_prefix_items(settings, &q, mode);
    // 开窗渲染只取前 INLINE_VIEW 行（滚动跟随选中，见 push_inline_ui），
    // 这里多取一些做滚动池；上限走设置（默认 5，最大 20）。
    let limit = settings.inline_max_items.clamp(1, 20) as usize;
    let rows = store.search_inline(&q, limit as i64, mode.key());
    let mut seen: std::collections::HashSet<String> =
        out.iter().map(|it| it.preview.to_lowercase()).collect();
    for m in rows {
        let Some(item) = inline_item_from_meta(m, &q, mode) else {
            continue;
        };
        if !seen.insert(item.preview.to_lowercase()) {
            continue;
        }
        out.push(item);
    }
    rank_inline_items(&mut out, foreground_exe);
    out.truncate(limit);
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

/// 把设置页/旧配置里的应用排除列表归一为小写进程基名（去 `.exe`、去空、去重）。
/// 分隔符兼容逗号（中英文）、分号与任意空白，顺序保留。
pub fn parse_app_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split(|c: char| {
        matches!(c, ',' | '，' | ';' | '；') || c.is_whitespace()
    }) {
        let lower = raw.trim().to_lowercase();
        let name = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
        if name.is_empty() {
            continue;
        }
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// macOS 应用名常含空格（`google chrome`）：只按逗号/分号/换行切分，去掉 `.app` 后缀。
pub fn parse_app_list_spaced(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split([',', '，', ';', '；', '\n']) {
        let lower = raw.trim().to_lowercase();
        let name = lower
            .strip_suffix(".app")
            .or_else(|| lower.strip_suffix(".exe"))
            .unwrap_or(&lower)
            .trim();
        if !name.is_empty() && !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// 按当前平台解析设置页输入的排除应用。
pub fn parse_app_list_platform(text: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        parse_app_list_spaced(text)
    } else {
        parse_app_list(text)
    }
}

/// 按当前平台归一已保存的排除应用。
pub fn normalize_app_list_platform(list: &[String]) -> Vec<String> {
    if cfg!(target_os = "macos") {
        parse_app_list_spaced(&list.join(","))
    } else {
        normalize_app_list(list)
    }
}

/// 归一 `Settings::inline_blacklist`（可含多词项，逐个展开）。
pub fn normalize_app_list(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        for name in parse_app_list(item) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_app_list_splits_and_dedups() {
        let v = parse_app_list(" WeChat.exe, chrome.exe  WeChat；Code;  ");
        assert_eq!(v, vec!["wechat", "chrome", "code"]);
        assert!(parse_app_list("   ").is_empty());
    }

    #[test]
    fn parse_app_list_spaced_keeps_inner_spaces() {
        let v = parse_app_list_spaced(" Google Chrome.app, WeChat；google chrome, ");
        assert_eq!(v, vec!["google chrome", "wechat"]);
    }

    #[test]
    fn normalize_app_list_expands_multiword_items() {
        let v = normalize_app_list(&["WeChat.exe".into(), "Chrome Code".into(), "wechat".into()]);
        assert_eq!(v, vec!["wechat", "chrome", "code"]);
    }

    #[test]
    fn push_char_filters() {
        let mut s = String::new();
        assert!(push_char(&mut s, 'a'));
        assert!(push_char(&mut s, '@'));
        assert!(!push_char(&mut s, ' '));
        assert!(!push_char(&mut s, '，'));
    }

    #[test]
    fn match_mode_roundtrip_and_fallback() {
        assert_eq!(MatchMode::from_setting("soft"), MatchMode::Smart);
        assert_eq!(MatchMode::from_setting("smart"), MatchMode::Smart);
        assert_eq!(MatchMode::from_setting("prefix"), MatchMode::Prefix);
        assert_eq!(MatchMode::from_setting("contains"), MatchMode::Contains);
        assert_eq!(MatchMode::Prefix.key(), "prefix");
    }

    fn item(
        id: i64,
        preview: &str,
        is_prefix: bool,
        pinned: bool,
        source_app: &str,
        use_count: i64,
        last_used_ms: i64,
    ) -> InlineItem {
        InlineItem {
            id,
            preview: preview.into(),
            pinned,
            badge: "🕘",
            is_prefix,
            source_app: source_app.into(),
            use_count,
            last_used_ms,
        }
    }

    #[test]
    fn rank_prefers_phrase_prefix_then_prefix_app_affinity() {
        let mut items = vec![
            item(10, "contains-only", false, true, "code", 99, 999),
            item(11, "github.com/login", true, false, "chrome", 1, 10),
            item(12, "github.com/user", true, true, "code", 5, 100),
            item(-1, "github", true, true, "", 0, 0),
        ];
        rank_inline_items(&mut items, "Code.exe");
        let order: Vec<&str> = items.iter().map(|i| i.preview.as_str()).collect();
        assert_eq!(
            order,
            vec!["github", "github.com/user", "github.com/login", "contains-only"]
        );
    }

    #[test]
    fn inline_item_filters_long_and_multiline() {
        let meta = |preview: &str| EntryMeta {
            id: 1,
            kind: clipx_core::EntryKind::Text,
            preview: preview.into(),
            pinned: false,
            created_ms: 1,
            source_app: "Chrome".into(),
            use_count: 2,
            last_used_ms: 3,
        };
        assert!(inline_item_from_meta(meta("a\nb"), "a", MatchMode::Smart).is_none());
        assert!(inline_item_from_meta(meta(&"x".repeat(121)), "x", MatchMode::Smart).is_none());
        assert!(inline_item_from_meta(meta("abc"), "x", MatchMode::Prefix).is_none());
        let it = inline_item_from_meta(meta("github.com/login"), "git", MatchMode::Smart).unwrap();
        assert!(it.is_prefix);
        assert_eq!(it.source_app, "chrome");
        // 超过 60 字符截断后不再标记为可补后缀的前缀（避免只补半截）。
        let long = format!("github{}", "x".repeat(80));
        let it = inline_item_from_meta(meta(&long), "git", MatchMode::Smart).unwrap();
        assert!(it.preview.ends_with('…'));
        assert!(!it.is_prefix);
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
