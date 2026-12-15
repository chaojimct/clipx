//! 键态仲裁的唯一实现（规范见 `docs/INTERACTIONS.md` §4）。
//!
//! **只允许这一个模块回答「功能键现在是否按着」。** 输入三个事实：
//!
//! 1. `latch`：钩子记账——见过这个键的真实按下、之后没见过抬起。吞键时
//!    `GetAsyncKeyState` 会失真（被吞的键不进系统输入队列），只能靠它；
//! 2. `physical`：`GetAsyncKeyState` 读到的物理态。覆盖「呼出前就按下、show
//!    路径把记账清了」的正常手势（Alt+` 呼出时手指还按着 Alt）；
//! 3. `up_seen`：**本次可见会话内**见过这个键的真实抬起。它是否定项，优先级
//!    最高——物理态被系统卡住（真实抬起被我们吞掉 / 注入失败）时，这是唯一能
//!    证明「键已经松了」的证据。
//!
//! 判定（`held_in`，纯函数，单测锁定）：
//!
//! ```text
//! held = session && !up_seen && (latch || physical)
//! ```
//!
//! - 面板隐藏（`!session`）→ 一律不算按着；
//! - 见过真实抬起（`up_seen`）→ 一定不算按着，哪怕物理态还粘在 down；
//! - 记账或物理任一按着、且没见过抬起 → 算按着。
//!
//! 为什么不能只看物理态：吞掉的 keyup 让系统永远认为 Alt 按着，于是每次点击都
//! 变成入队、每次打字都被当组合键（2026-12-11「双击变入队」/ 12-14「全键失效」）。
//! 为什么不能只看记录位：`show` 路径曾经会清记账（手指却还按着），
//! 2026-12-14 现场表现为「Alt+点击永远不入队」。现在 `show` **不再清记账**
//! （2026-12-15 收敛），记账只由真实 keydown/keyup 写，两边口径一致。
//!
//! 注意这与「打字/热键匹配」用的是同一份掩码 `masked_mods`（物理 ∪ 记账）：
//! 曾经那里多一层「呼出忽略窗口」，与手势判定方向相反，制造了整串互相打补丁的
//! bug（详见 `keyboard_hook` 顶部注释）。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// ───────────────────────── 纯逻辑（单测直接打这里） ─────────────────────────

/// 唯一判定（§4 的四个事实）。
pub fn held_in(session: bool, up_seen: bool, latch: bool, physical: bool) -> bool {
    session && !up_seen && (latch || physical)
}

/// 抬起账本的唯一状态转移：真实按下清掉「见过抬起」，真实抬起写上。
pub fn next_up_seen(cur: u32, bit: u32, down: bool) -> u32 {
    if bit == 0 {
        return cur;
    }
    if down {
        cur & !bit
    } else {
        cur | bit
    }
}

/// 多族判定：「这些族里有任意一个按着」。
pub fn held_any_in(
    bits: u32,
    session: bool,
    up_seen: u32,
    latch_mask: u32,
    phys_mask: u32,
) -> bool {
    let mut rest = bits;
    while rest != 0 {
        let bit = rest & rest.wrapping_neg();
        rest &= !bit;
        if held_in(
            session,
            up_seen & bit != 0,
            latch_mask & bit != 0,
            phys_mask & bit != 0,
        ) {
            return true;
        }
    }
    false
}

/// 断链（呼出修饰键抬起）时要注入什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordInjection {
    /// 补 `Ctrl↓ Ctrl↑` 之后再补修饰键抬起（常规路径）。
    CtrlPairThenUp,
    /// **只**补 `Ctrl↓ Ctrl↑`：用户已经重新按下了同一个修饰键，
    /// 这时候再补一发合成抬起会把系统侧状态打成“已松开”——
    /// 之后热键不响应、Alt+点击不入队，必须松手重按才恢复（2026-12-14 现场）。
    CtrlPairOnly,
}

/// 断链注入计划（纯函数）。`re_pressed` = 注入前查到的物理态。
pub fn chord_injection(re_pressed: bool) -> ChordInjection {
    if re_pressed {
        ChordInjection::CtrlPairOnly
    } else {
        ChordInjection::CtrlPairThenUp
    }
}

/// 自愈动作（系统物理态 vs 钩子记账不一致时）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealAction {
    /// 什么都不做：两边一致。
    None,
    /// 物理按着、记账松开 → 注入一次抬起。
    InjectUp,
    /// 物理松开、记账按着 → 清记账位。
    ClearLatch,
}

/// 双向核对（纯函数）。`inject_allowed` 用来排除忽略窗口 / Win+Shell 等不该注入的场景。
pub fn heal_action(physical: bool, latch: bool, inject_allowed: bool) -> HealAction {
    match (physical, latch) {
        (true, false) if inject_allowed => HealAction::InjectUp,
        // `(false, true) → ClearLatch` 这一条已经删掉（2026-12-15）。
        //
        // 它的依据是「物理态说松开、记账说按着 → 记账卡住了」。但物理态对
        // **我们吞掉的**键、以及**钩子回调刚结束时**（`GetAsyncKeyState` 还没更新）
        // 都报 up —— 于是它每次都在真实 Alt↓ 之后紧跟着把记账抹掉。
        // 环记录的原样（`mod_r7`）：
        //     alt↓ lat=0 phy=0; 清记账 lat=1 phy=0; ... `落字符`
        // 抹掉之后 `` ` `` 匹配不到 Alt+` 就变成了字符打进搜索框。
        //
        // 记账只由真实 keydown/keyup 写，抬起一定会来（`note_modifier` 在判定吞不吞
        // 之前跑）；真丢了 keyup，会话结束时 `set_visible(false)` 会整体清零。
        // 宁可在极少数情况下留一个「按着」的假象，也不能逐次抹掉真相。
        _ => HealAction::None,
    }
}

// ───────────────────────── 运行时账本（原子量，钩子回调无锁） ─────────────────────────

/// 一次「面板可见」会话是否活着。由 `keyboard_hook::set_visible` 开关。
static SESSION: AtomicBool = AtomicBool::new(false);
/// 本次会话内见过真实抬起的修饰键族（位与 `settings::MOD_*` 对齐）。
///
/// 只由**真实**（非注入）事件写入：合成抬起（断链补的那一对、自愈补的 keyup）
/// 是拿去复位系统态的，不是用户真的松手，写进来会让手势提前判成「已松开」。
static UP_SEEN: AtomicU32 = AtomicU32::new(0);

/// 会话开始（面板显示）。清 `up_seen`：上一次会话的抬起与本次无关。
pub fn begin_session() {
    UP_SEEN.store(0, Ordering::SeqCst);
    SESSION.store(true, Ordering::SeqCst);
}

/// 会话结束（面板隐藏）。
pub fn end_session() {
    SESSION.store(false, Ordering::SeqCst);
    UP_SEEN.store(0, Ordering::SeqCst);
}

pub fn session_active() -> bool {
    SESSION.load(Ordering::SeqCst)
}

pub fn up_seen_mask() -> u32 {
    UP_SEEN.load(Ordering::SeqCst)
}

/// 记账入口：**只允许键盘钩子调用**（`keyboard_hook::note_modifier`）。
///
/// `bit` 是这次事件所属的修饰键族（`mod_bit_for_vk`），非修饰键传 0。
/// 注入事件不写账本：见 `UP_SEEN` 的注释。
pub fn note_key(bit: u32, down: bool, injected: bool) {
    if bit == 0 || injected {
        return;
    }
    let cur = UP_SEEN.load(Ordering::SeqCst);
    UP_SEEN.store(next_up_seen(cur, bit, down), Ordering::SeqCst);
}

/// 多族判定：「这些族里有任意一个按着」——手势判定唯一入口。
pub fn held_any(bits: u32, latch_mask: u32, phys_mask: u32) -> bool {
    held_any_in(bits, session_active(), up_seen_mask(), latch_mask, phys_mask)
}

/// 诊断用：一条能一眼看懂的账本快照。
pub fn debug() -> String {
    format!("sess={} upseen={:X}", session_active() as u8, up_seen_mask())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};

    #[test]
    fn hidden_session_never_holds() {
        // R10 / §4：面板隐藏时一律不算按着，哪怕物理态和记账都说按着。
        assert!(!held_in(false, false, true, true));
        assert!(!held_in(false, false, false, true));
        assert!(!held_in(false, true, true, true));
    }

    #[test]
    fn real_up_beats_stuck_physical() {
        // 真实抬起被我们吞掉 ⇒ 系统物理态永远停在 down。up_seen 必须压住它，
        // 否则就是「每次点击都入队 / 打字全被当组合键」。
        assert!(!held_in(true, true, false, true));
        assert!(!held_in(true, true, true, true));
    }

    #[test]
    fn swallowed_down_is_covered_by_latch() {
        // 钩子吞了 keydown ⇒ GetAsyncKeyState 读成 up，只有记账知道它还按着。
        assert!(held_in(true, false, true, false));
        assert!(held_in(true, false, true, true));
    }

    #[test]
    fn summon_before_show_is_covered_by_physical() {
        // Alt+` 呼出：Alt↓ 发生在 show 之前、show 路径把记账清了，只剩物理态。
        assert!(held_in(true, false, false, true));
        assert!(!held_in(true, false, false, false));
    }

    #[test]
    fn up_seen_transitions() {
        // 真实按下 → 清掉「见过抬起」；真实抬起 → 写上。
        let mut s = 0;
        s = next_up_seen(s, MOD_ALT, false);
        assert_eq!(s, MOD_ALT);
        s = next_up_seen(s, MOD_ALT, true);
        assert_eq!(s, 0);
        // 只影响自己那一族
        s = next_up_seen(MOD_WIN, MOD_ALT, false);
        assert_eq!(s, MOD_WIN | MOD_ALT);
        // 非修饰键不碰账本
        assert_eq!(next_up_seen(MOD_ALT, 0, true), MOD_ALT);
    }

    #[test]
    fn any_family_held_is_enough() {
        let l = MOD_ALT | MOD_WIN;
        assert!(!held_any_in(l, false, 0, MOD_ALT, MOD_WIN), "会话外不算");
        assert!(held_any_in(l, true, 0, MOD_ALT, 0), "记账里 Alt");
        assert!(held_any_in(l, true, 0, 0, MOD_WIN), "物理态 Win");
        assert!(
            !held_any_in(l, true, 0, MOD_CONTROL, MOD_CONTROL),
            "Ctrl 不是功能键"
        );
        assert!(
            !held_any_in(l, true, MOD_ALT, MOD_ALT, MOD_ALT),
            "见过真实抬起 → 一定不算按着"
        );
    }

    #[test]
    fn chord_skips_synthetic_up_when_re_pressed() {
        assert_eq!(chord_injection(true), ChordInjection::CtrlPairOnly);
        assert_eq!(chord_injection(false), ChordInjection::CtrlPairThenUp);
    }

    #[test]
    fn heal_both_directions() {
        assert_eq!(heal_action(true, false, true), HealAction::InjectUp);
        assert_eq!(heal_action(true, false, false), HealAction::None);
        // 物理说松开、记账说按着 → **什么都不做**：物理态对被吞掉/刚回调的键说谎，
        // 照它清账会把「按住 Alt 点 `」的真相抹掉（2026-12-15 现场）。
        assert_eq!(heal_action(false, true, true), HealAction::None);
        assert_eq!(heal_action(true, true, true), HealAction::None);
        assert_eq!(heal_action(false, false, true), HealAction::None);
    }
}