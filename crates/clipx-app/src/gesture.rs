//! 呼出 / 轮选 / 入队 的**纯决策层**（规范见 `docs/INTERACTIONS.md`）。
//!
//! 这一层不碰全局状态、不注入键、不写盘：输入是"此刻的事实"，输出是"该做什么"。
//! 钩子、逻辑层、GPUI 三处都必须把决策交给这里，禁止各写一套（2026-12 的返工源头）。
//!
//! 规则编号与文档一一对应：
//! - `hotkey_press`        → R2（按住功能键连点 = 轮选）/ R1（否则呼出-切换）
//! - `release_should_paste`→ R3（只有轮选过才松手粘贴）
//! - `click_action`        → R4/R5（功能键没按着 = 粘贴；按着 = 入队/出队）
//! - `switch_off_when_drained` → R5（队列清空自动回普通模式）

/// 按下呼出键（或收到等价的热键事件）时的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// 普通呼出/收起。
    Toggle,
    /// 功能键没松开过 → 选中下一条。
    Cycle,
}

/// R1/R2：功能键存在且自上次热键后没松开过 → 轮选；否则普通切换。
pub fn hotkey_press(has_modifier: bool, released_since_last: bool) -> Press {
    if has_modifier && !released_since_last {
        Press::Cycle
    } else {
        Press::Toggle
    }
}

/// R3：只有"轮选过"的会话，松开功能键才粘贴。
pub fn release_should_paste(visible: bool, cycled: bool) -> bool {
    visible && cycled
}

/// 一次行点击在当前键态下的语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickAction {
    /// 普通点击：粘贴该条（具体是"单击直接粘贴"还是"双击才粘贴"，由
    /// `paste_double_click` 决定，见 R4）。
    Paste,
    /// 功能键按着且该条不在队列 → 入队。
    Enqueue,
    /// 功能键按着且该条已在队列 → 出队。
    Dequeue,
}

/// R4/R5：功能键按着才谈入队/出队，否则一律是粘贴语义。
pub fn click_action(modifier_held: bool, in_queue: bool) -> ClickAction {
    match (modifier_held, in_queue) {
        (false, _) => ClickAction::Paste,
        (true, false) => ClickAction::Enqueue,
        (true, true) => ClickAction::Dequeue,
    }
}

/// R5：队列被清空且开了"贴完回普通模式" → 该切回去。
pub fn switch_off_when_drained(queue_len: usize, auto_off: bool, mode_is_batch: bool) -> bool {
    auto_off && mode_is_batch && queue_len == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_cycles_only_when_modifier_never_released() {
        assert_eq!(hotkey_press(true, false), Press::Cycle);
        assert_eq!(hotkey_press(true, true), Press::Toggle);
        // 无修饰热键（如单独的 `）没有可松的键 → 永远切换。
        assert_eq!(hotkey_press(false, false), Press::Toggle);
        assert_eq!(hotkey_press(false, true), Press::Toggle);
    }

    #[test]
    fn release_pastes_only_after_cycling() {
        assert!(release_should_paste(true, true));
        assert!(!release_should_paste(true, false));
        assert!(!release_should_paste(false, true));
    }

    #[test]
    fn click_without_modifier_is_always_paste() {
        assert_eq!(click_action(false, false), ClickAction::Paste);
        assert_eq!(click_action(false, true), ClickAction::Paste);
    }

    #[test]
    fn click_with_modifier_toggles_queue() {
        assert_eq!(click_action(true, false), ClickAction::Enqueue);
        assert_eq!(click_action(true, true), ClickAction::Dequeue);
    }

    #[test]
    fn drained_queue_switches_off_only_in_batch_mode() {
        assert!(switch_off_when_drained(0, true, true));
        assert!(!switch_off_when_drained(1, true, true));
        assert!(!switch_off_when_drained(0, false, true));
        assert!(!switch_off_when_drained(0, true, false));
    }
}
