//! 搜索框的编辑语义（纯函数 + 历史栈）。
//!
//! 为什么单独一个模块：面板是 `WS_EX_NOACTIVATE`，搜索框自己收不到键
//! （见 `docs/KEYMAP.md` §0/§5），所以「按 Ctrl+A 该全选、Ctrl+Z 该撤销」这类
//! 编辑语义只能由我们在逻辑层实现。物理键 → `KeyEvt` → 这里 → `State::query`。
//!
//! 当前阶段：**没有光标与逐字符选区**（`←/→` 是列表翻页、`Home/End` 是列表首尾，
//! 对齐 WPF，见 `docs/INTERACTIONS.md`）。因此这里只提供不依赖光标位置的语义：
//!
//! - 整串选中（`Ctrl+A`）后输入/退格替换整串；
//! - 删尾部一个词（`Ctrl+Backspace`）；
//! - 撤销/重做（`Ctrl+Z` / `Ctrl+Y`）；
//! - 粘贴文本进搜索框（`Ctrl+V`）。
//!
//! 逐字符光标与选区（`Ctrl+←/→`、`Shift+←/→`、`Ctrl+Home/End`）是下一阶段，
//! 需要同时把 caret 回写给 GPUI 的 `Input` 才画得出光标。

/// 删掉尾部一个「词」：先吃掉结尾空白，再吃掉连续非空白。
///
/// 词边界按 `char::is_whitespace` 判（中文没有空格，整段算一个词——
/// 这是刻意的：中文用户按 `Ctrl+Backspace` 想要的一直是「删掉整个查询」）。
pub fn trim_last_word(s: &str) -> &str {
    let mut end = s.len();
    // 结尾空白
    while end > 0 {
        let Some(ch) = s[..end].chars().next_back() else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        end -= ch.len_utf8();
    }
    // 尾部这个词
    while end > 0 {
        let Some(ch) = s[..end].chars().next_back() else {
            break;
        };
        if ch.is_whitespace() {
            break;
        }
        end -= ch.len_utf8();
    }
    &s[..end]
}

/// 把任意文本压成「能塞进单行搜索框」的一行：
/// 换行/制表变空格、连续空白折叠、去首尾空白、按字符数截断。
pub fn sanitize_query_input(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = false;
    let mut n = 0usize;
    for ch in text.chars() {
        if n >= max_chars {
            break;
        }
        let c = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if c == ' ' {
            if last_space || out.is_empty() {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        out.push(c);
        n += 1;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// 搜索框的撤销/重做栈。
///
/// 只存字符串快照（一条查询最多 64 字符，栈深 64 → 上限 4KB），
/// 不做 diff：编辑操作频率低，简单可靠比省内存重要。
#[derive(Debug, Default, Clone)]
pub struct History {
    undo: Vec<String>,
    redo: Vec<String>,
}

const HISTORY_MAX: usize = 64;

impl History {
    /// 改动**之前**调用：把当前值存进撤销栈，并清空重做栈（标准编辑器语义）。
    pub fn record(&mut self, before: &str) {
        if self.undo.last().map(|s| s.as_str()) == Some(before) {
            return;
        }
        self.undo.push(before.to_string());
        if self.undo.len() > HISTORY_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// 撤销：返回应该恢复成的值（`None` = 没有可撤销的）。
    pub fn undo(&mut self, current: &str) -> Option<String> {
        let prev = self.undo.pop()?;
        self.redo.push(current.to_string());
        if self.redo.len() > HISTORY_MAX {
            self.redo.remove(0);
        }
        Some(prev)
    }

    /// 重做：返回应该恢复成的值（`None` = 没有可重做的）。
    pub fn redo(&mut self, current: &str) -> Option<String> {
        let next = self.redo.pop()?;
        self.undo.push(current.to_string());
        if self.undo.len() > HISTORY_MAX {
            self.undo.remove(0);
        }
        Some(next)
    }

    /// 查询被程序化重置（换模式、清空、预置 `bw xxx`）时调用：
    /// 历史必须跟着清，否则撤销会跳回上一个模式的查询串。
    pub fn reset(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_word_drops_trailing_word_and_spaces() {
        assert_eq!(trim_last_word("foo bar"), "foo ");
        assert_eq!(trim_last_word("foo bar   "), "foo ");
        assert_eq!(trim_last_word("foo"), "");
        assert_eq!(trim_last_word(""), "");
        assert_eq!(trim_last_word("   "), "");
        // 中文没有空格：整段一个词（用户预期是「整串删掉」）。
        assert_eq!(trim_last_word("剪贴板"), "");
        assert_eq!(trim_last_word("报告 剪贴板"), "报告 ");
    }

    #[test]
    fn sanitize_collapses_to_one_line() {
        assert_eq!(sanitize_query_input("a\nb", 64), "a b");
        assert_eq!(sanitize_query_input("  a   b  ", 64), "a b");
        assert_eq!(sanitize_query_input("a\t\tb", 64), "a b");
        assert_eq!(sanitize_query_input("", 64), "");
        // 多行粘贴只取第一行的内容量（折叠后截断）。
        assert_eq!(sanitize_query_input("abc\ndef", 3), "abc");
    }

    #[test]
    fn history_undo_redo_round_trip() {
        let mut h = History::default();
        h.record("a");
        h.record("ab");
        assert_eq!(h.undo("abc").as_deref(), Some("ab"));
        assert_eq!(h.undo("ab").as_deref(), Some("a"));
        assert_eq!(h.undo("a"), None);
        assert_eq!(h.redo("a").as_deref(), Some("ab"));
        assert_eq!(h.redo("ab").as_deref(), Some("abc"));
        assert_eq!(h.redo("abc"), None);
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut h = History::default();
        h.record("a");
        assert_eq!(h.undo("ab").as_deref(), Some("a"));
        // 撤销之后又打字：重做栈必须失效（否则能「重做」出被覆盖的内容）。
        h.record("a");
        assert_eq!(h.redo("ab"), None);
    }

    #[test]
    fn duplicate_record_is_ignored_and_reset_clears_all() {
        let mut h = History::default();
        h.record("a");
        h.record("a");
        assert_eq!(h.undo("a").as_deref(), Some("a"));
        assert_eq!(h.undo("a"), None, "同值不该压两次栈");

        let mut h = History::default();
        h.record("x");
        h.reset();
        assert!(!h.can_undo());
        assert_eq!(h.undo("x"), None);
    }
}