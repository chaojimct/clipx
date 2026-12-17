//! 队列 HUD：FIFO/LIFO 批处理进行中的迷你状态窗。
//!
//! 展示：**一枚「F 8」样式的小胶囊**（极简，2026-12-14 用户两轮改版：
//! 先砍掉「数量行 + 下一条预览」，再砍掉独立角标圆圈 —— 现在只有
//! 模式字母 + 数量，一个模式色胶囊，白字）。
//!
//! 两条硬约束（2026-12-14）：
//! - **锚点与行内补全完全一致**：`win_popup::resolve_inline_anchor()` 取的是
//!   前台窗口的**插入点**（不是鼠标），落位复用 `inline_preview_rect`，所以它和
//!   补全卡片出现在同一个位置。
//! - **同槽位互斥**：行内补全会话活着时 HUD 一律不显示（见 `should_show`），
//!   反过来 inline 要显示时逻辑层先隐藏 HUD。两个窗各自独立（不共用窗口实例），
//!   避免一条会话把另一条 `Hide` 掉。
//!
//! 结构照搬 `inline.rs`：逻辑线程产帧 → channel → GPUI 实体画 + 收点击。

/// 胶囊高度。
pub const QUEUE_HUD_H: f32 = 22.0;
/// 相对插入点的上抬量（逻辑 px）：抬到**输入框上方**那片空白里，而不是贴着文字行。
/// 20 只够离开文字行（仍压在输入框内），44 才能落到输入框上沿之外（2026-12-14 现场）。
pub const HUD_LIFT: f32 = 44.0;
/// 初始宽度（真实宽度随数字位数变，见 `hud_width`）。
pub const QUEUE_HUD_W: f32 = 34.0;

/// 胶囊宽度：左右内边距 + `F` + 空格 + 数字（按位数估宽，11px 字号）。
pub fn hud_width(count: usize) -> f32 {
    let digits = if count > 99 {
        3
    } else if count > 9 {
        2
    } else {
        1
    };
    25.0 + digits as f32 * 6.5
}

#[derive(Clone, Debug, Default)]
pub struct QueueHudFrame {
    pub show: bool,
    pub dark: bool,
    pub glass: bool,
    /// "Fifo" / "Lifo"（配色与托盘、胶囊、行角标同源）。
    pub mode: String,
    /// 主题强调色（非 FIFO/LIFO 时卡片配色用不到，但 Pal 需要）。
    pub accent: u32,
    /// "F" / "L"（模式块里的字母）。
    pub letter: String,
    /// 剩余条数（已剪掉失效 id）。
    pub count: usize,
    pub w: f32,
    pub h: f32,
    /// 插入点锚点（物理像素）。
    pub ax: i32,
    pub ay: i32,
    /// 行内补全浮窗的窗口矩形（物理像素）：给到就贴到它右侧、上下居中。
    pub right_of: Option<(i32, i32, i32, i32)>,
    /// 首次显示：需要 show + 落位；存量更新只换内容/位置。
    pub newly_shown: bool,
}

#[derive(Clone, Debug)]
pub enum QueueHudMsg {
    Frame(Box<QueueHudFrame>),
    Hide,
}

static QUEUE_HUD_TX: std::sync::OnceLock<std::sync::mpsc::Sender<QueueHudMsg>> =
    std::sync::OnceLock::new();

/// 行内补全浮窗**真实**的窗口矩形（物理像素），由 `gpui_inline` 在每次
/// Show/Move 时写入、Hide 时清空。
///
/// 为什么不用逻辑层记的矩形：那张卡片的位置由 GPUI 侧落位函数决定，
/// 逻辑层重算容易和真实窗错位（或用到上一会话的旧值，2026-12-14 现场
/// 「行内卡片位置对、队列胶囊跑到屏幕左上角」）。这里直接共享最终坐标。
static INLINE_RECT: std::sync::Mutex<Option<(i32, i32, i32, i32)>> =
    std::sync::Mutex::new(None);

pub fn set_inline_rect(rect: (i32, i32, i32, i32)) {
    if let Ok(mut g) = INLINE_RECT.lock() {
        *g = Some(rect);
    }
}

pub fn clear_inline_rect() {
    if let Ok(mut g) = INLINE_RECT.lock() {
        *g = None;
    }
}

pub fn inline_rect_now() -> Option<(i32, i32, i32, i32)> {
    INLINE_RECT.lock().ok().and_then(|g| *g)
}

pub fn install_queue_hud_sender(tx: std::sync::mpsc::Sender<QueueHudMsg>) -> bool {
    QUEUE_HUD_TX.set(tx).is_ok()
}

pub fn publish_queue_hud(msg: QueueHudMsg) {
    if let Some(tx) = QUEUE_HUD_TX.get() {
        let _ = tx.send(msg);
    }
}

/// 模式块字母：只有批处理的两种队列模式才有。
pub fn mode_letter(mode: &str) -> &'static str {
    match mode {
        "Fifo" => "F",
        "Lifo" => "L",
        _ => "",
    }
}

/// 槽位仲裁（纯函数，单测覆盖）：什么时候该显示 HUD。
///
/// 互斥关系：
/// - 主弹窗可见 → 面板自带批量胶囊和队列视图，HUD 不重复；
/// - 行内补全会话活着（可见 / 收起态预览 / buffer 未清）→ 槽位让给补全卡片；
/// - 队列空 / 模式 Off / 设置关 → 不显示。
/// `popup_visible`：主弹窗可见时面板自带胶囊，HUD 不重复。
/// `pinned`：双击分段钉住的模式——队列空（0 条）也常显，用来标示当前模式。
/// 行内补全**不再互斥**（2026-12-14 用户要求：HUD 贴在补全卡片右侧、上下居中）。
pub fn should_show(
    enabled: bool,
    mode: &str,
    count: usize,
    popup_visible: bool,
    pinned: bool,
) -> bool {
    enabled && mode != "Off" && !popup_visible && (count > 0 || pinned)
}

/// 锚点分支是否「可信」：来自插入点或稳定的输入框位置，而不是鼠标兜底。
///
/// `resolve_inline_anchor` 在拿不到插入点时会退到「点框落点 / 前台窗内鼠标 /
/// 前台窗 / 工作区中心」，这些位置会随鼠标漂；队列 HUD 在**没有输入焦点**时
/// 不该跟着鼠标跑（2026-12-14 用户要求），所以只认下面这几种：
/// - `inline:caret:*`（真插入点）
/// - `inline:wechat-input-box` / `inline:box-text` / `inline:click-text`（输入框/文本行标定，稳定）
///   （`inline:click-text` 是企业微信聊天输入框内的点击锚点：y 固定在首行，x 跟框内点击，
///   不会随鼠标乱漂；缺了它队列 HUD 会只剩和补全卡片一起出现的半截状态。）
///
/// **不认 `inline:shell-workarea`**：那是「桌面前台」的工作区角（屏幕左上角），
/// 会把胶囊钉在屏幕角落不动（2026-12-14 现场「这什么玩意」）。
pub fn branch_is_caret(branch: &str) -> bool {
    branch.starts_with("inline:caret:")
        || branch == "inline:wechat-input-box"
        || branch == "inline:box-text"
        || branch == "inline:click-text"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_show_requires_queue_and_free_slot() {
        // 正常：开着、队列非空、面板隐藏、inline 不在。
        assert!(should_show(true, "Fifo", 3, false, false));
        assert!(should_show(true, "Lifo", 1, false, false));
        // 设置关 / 模式 Off / 空队列（未钉住）：都不显示。
        assert!(!should_show(false, "Fifo", 3, false, false));
        assert!(!should_show(true, "Off", 3, false, false));
        assert!(!should_show(true, "Fifo", 0, false, false));
        // 主弹窗可见：让位给面板里的胶囊。
        assert!(!should_show(true, "Fifo", 3, true, false));
        // 钉住：0 条也常显；但弹窗可见 / 设置关时仍不显示。
        assert!(should_show(true, "Fifo", 0, false, true));
        assert!(should_show(true, "Lifo", 5, false, true));
        assert!(!should_show(true, "Fifo", 0, true, true));
        assert!(!should_show(false, "Fifo", 0, false, true));
    }

    #[test]
    fn mode_letter_matches_batch_modes() {
        assert_eq!(mode_letter("Fifo"), "F");
        assert_eq!(mode_letter("Lifo"), "L");
        assert_eq!(mode_letter("Off"), "");
    }

    #[test]
    fn width_grows_with_digits() {
        assert_eq!(hud_width(5), 31.5);
        assert_eq!(hud_width(42), 38.0);
        assert_eq!(hud_width(120), 44.5);
    }

    #[test]
    fn only_caret_like_anchors_are_trusted() {
        // 真插入点 / 稳定输入框位置：跟随。
        assert!(branch_is_caret("inline:caret:imm"));
        assert!(branch_is_caret("inline:caret:gui+uia"));
        assert!(branch_is_caret("inline:wechat-input-box"));
        assert!(branch_is_caret("inline:box-text"));
        assert!(branch_is_caret("inline:click-text"));
        // 桌面前台的工作区角不是插入点：不认（否则胶囊钉在屏幕左上角）。
        assert!(!branch_is_caret("inline:shell-workarea"));
        // 鼠标/窗口兜底：不跟随（否则 HUD 会追着鼠标跑）。
        assert!(!branch_is_caret("inline:caret-miss(imm)>cursor-in-fg"));
        assert!(!branch_is_caret("inline:caret-trap(gui)>click-point"));
        assert!(!branch_is_caret("inline:caret-miss(x)>work-center"));
        assert!(!branch_is_caret("inline:wechat-click-text"));
    }
}
