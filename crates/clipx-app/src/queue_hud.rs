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
    /// 跟随动画开关（设置「浮窗跟随平滑动画」，默认开）。
    pub follow_anim: bool,
}

#[derive(Clone, Debug)]
pub enum QueueHudMsg {
    Frame(Box<QueueHudFrame>),
    Hide,
}

static QUEUE_HUD_TX: std::sync::OnceLock<std::sync::mpsc::Sender<QueueHudMsg>> =
    std::sync::OnceLock::new();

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
/// - 主弹窗可见 → 面板自带批量胶囊和队列视图，HUD 不重复；
/// - 模式 Off / 设置关 → 不显示；
/// - 队列模式开启（Fifo/Lifo）即显示，队列为空也展示 `F 0` / `L 0`，
///   这样全局 Alt+/ 切到队列模式时浮窗实时出现，不依赖先入队。
/// `popup_visible`：主弹窗可见时面板自带胶囊，HUD 不重复。
/// `_count` / `_pinned` 保留签名兼容：0 条已不再隐藏（钉住仅管自动回 Off）。
/// 行内补全**不再互斥**（HUD 在左固定、补全卡片在右）。
pub fn should_show(
    enabled: bool,
    mode: &str,
    _count: usize,
    popup_visible: bool,
    _pinned: bool,
) -> bool {
    enabled && mode != "Off" && !popup_visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_show_when_queue_mode_active_and_slot_free() {
        // 队列模式开启、面板隐藏：无论条数都显示（切模式即刻可见 F0/L0）。
        assert!(should_show(true, "Fifo", 3, false, false));
        assert!(should_show(true, "Lifo", 1, false, false));
        assert!(should_show(true, "Fifo", 0, false, false));
        assert!(should_show(true, "Lifo", 0, false, false));
        // 设置关 / 模式 Off：不显示。
        assert!(!should_show(false, "Fifo", 3, false, false));
        assert!(!should_show(true, "Off", 3, false, false));
        assert!(!should_show(false, "Fifo", 0, false, true));
        // 主弹窗可见：让位给面板里的胶囊。
        assert!(!should_show(true, "Fifo", 3, true, false));
        assert!(!should_show(true, "Fifo", 0, true, true));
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
}
