//! 键路由表：**输入层的唯一决策点**。
//!
//! 为什么需要这个模块：面板是 `WS_EX_NOACTIVATE` 常驻置顶窗，永远拿不到键盘焦点
//! （见 `gpui_float` 的窗口样式），所以「按了什么键 → 做什么」这件事只能由
//! WH_KEYBOARD_LL 钩子回答。钩子因此不是「事件监听器」，而是这个程序的输入系统本身：
//! 它要同时负责全局热键、面板键、文本输入、以及「哪些键还给前台应用」。
//!
//! 以前这套判断散在两处：
//!
//! 1. `hook_proc` 里 9 个并列的 `if code == 0` 阶段，每个阶段各自重算
//!    `down / up / injected / is_visible() / modifiers`，吞/放的决定分散在 20 多个
//!    `return LRESULT(1)`；
//! 2. `translate()` 里 174 行的 if 链，顺序本身就是隐式优先级，加一条绑定只能靠
//!    「插在谁前面」「凭什么插这儿」来推理。
//!
//! 这里把「有哪几条绑定、谁先谁后、命中后是吞还是放」变成一张**顺序表**，
//! 且路由函数是纯函数（输入只有热键配置、修饰键快照、虚键码、上下文标志），
//! 可以直接单测，不需要装钩子、不需要起窗口。
//!
//! 三条纪律：
//!
//! - **表即优先级**：从上到下第一个命中的说了算，任何顺序调整都必须在这里改并补测试；
//! - **纯函数**：不允许读全局原子（配置由调用方拼成 [`Keys`] / [`Flags`] 传进来），
//!   否则测试之间会互相污染、线上和单测跑出的结论还会不一致；
//! - **副作用留在调用方**：轮选记账（`CYCLE_ARMED` / `CYCLE_COMBO_MOD`）要写全局，
//!   路由只回 [`Decision::Summon`]，由钩子落地。
//!
//! 本模块只覆盖「绑定」；尾巴上的「导航键 → 字符键 → 修饰键放行」需要
//! `ToUnicodeEx` 与 ScanCode，只能在钩子线程里做，仍留在
//! `keyboard_hook::translate` 的 tail（路由返回 [`Decision::Fallback`]）。

use crate::settings::Hotkey;

/// 一次按键事件里参与路由的**全部**配置输入。
#[derive(Debug, Clone, Copy)]
pub struct Keys {
    pub clip: Hotkey,
    pub file_jump: Hotkey,
    pub batch: Hotkey,
    pub vault: Hotkey,
    pub page_up: Hotkey,
    pub page_down: Hotkey,
}

/// 上下文标志（同样由调用方快照，不让路由自己去读原子）。
///
/// `*_only` 这几个沿用历史口径：**不把 Shift 算进「别的修饰键」**
/// （Shift 是「组合的加料」，Ctrl+Shift+P 之类仍然归 Ctrl 家族）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Flags {
    /// 密码库功能是否开启（关着时 Alt+1/2/3 必须还给前台）。
    pub vault_enabled: bool,
    /// 此刻只有 Alt 一个修饰键按着（Ctrl/Shift/Win 都没按）。
    pub alt_only: bool,
    /// 此刻按着 Ctrl 且没有 Alt / Win。
    pub ctrl_only: bool,
    /// 此刻 Shift 按着（不论还有没有别的修饰键）。
    pub shift: bool,
    /// 此刻 Shift 按着，且没有 Ctrl / Alt（`Shift+Enter`、`Shift+↑/↓` 系列）。
    pub shift_only: bool,
    /// 面板主键按着（Ctrl+数字快贴、主键+Tab 短语过滤）。
    pub panel_down: bool,
    /// 搜索框真的在吃键（面板可见、焦点不在条目编辑/短语编辑/文件跳转/密码库对话框）。
    ///
    /// 编辑类组合（`Ctrl+A/Z/Y/X/V/Backspace`）只有这时才认：文件跳转面板里
    /// `Ctrl+A` 之类的键另有归属，不能被搜索框语义抢走。
    pub input_active: bool,
    /// 呼出功能键此刻按在手里（Alt+` 的 Alt、Ctrl+` 的 Ctrl、Win+V 的 Win），
    /// 且属于本次可见会话。由调用方用 `modifier::held_any` 结算
    /// （`keyboard_hook::cycle_nav_mod_held`），路由不自己读键态。
    /// 只给「按住功能键 + 方向键」一条绑定用：轮选会话里的上下选择 / 左右翻页。
    pub summon_mod_held: bool,
}

/// 路由结论。
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// 命中呼出热键：首次按下 = 呼出/隐藏切换，重复按下 = 轮选，
    /// 由调用方按 `gesture::hotkey_press` 判（路由不读记账）。
    Summon,
    /// 产生一个事件：吞掉原键，事件转给逻辑线程。
    Emit(crate::keyboard_hook::KeyEvt),
    /// 产生事件但**不吞**原键：Ctrl+C 的图上选区复制与 TextInput 原生复制互斥，
    /// 让原生那份继续生效，逻辑层再按选区决定要不要额外拷。
    EmitPass(crate::keyboard_hook::KeyEvt),
    /// 不是绑定：交给调用方的尾巴（导航键 → 字符翻译 → 修饰键放行判定）。
    Fallback,
}

const VK_RETURN: u32 = 0x0D;

/// 面板可见时**必须还给系统**的组合。
///
/// 为什么需要单独列：面板是置顶浮窗，用户在里面打字时仍会按系统组合——
/// 切窗口（`Alt+Tab`）、开窗口菜单（`Alt+Space`）、关窗口（`Alt+F4`）、
/// 任何 `Win+*`。这些不在绑定表里，旧逻辑一律吞掉，等于「面板一开，系统热键全废」。
/// 2026-12-15 的 `unhandled-combo` 日志实证了 `Alt+Tab`、`Alt+Space` 被吞。
///
/// 判据只认「按键 + 修饰键」，不看上下文：这些组合在任何面板状态下都该归系统。
///
/// 边界刻意收窄到**窗口/系统级**：像 `Alt+←/→`（浏览器前进后退）、
/// `Ctrl+Delete`（编辑器删词）这类会作用在**前台应用**上的组合不放行——
/// 面板开着时把它们漏给前台，等于用户打字的副产品在别人窗口里执行了动作。
pub fn pass_through_combo(mods: u32, vk: u32) -> bool {
    use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};
    // 任何 Win 组合：Win 键域整个归系统。我们唯一的 Win 绑定（Win+V）
    // 在进入路由之前就被接管状态机吃掉了，到不了这里。
    if mods & MOD_WIN != 0 {
        return true;
    }
    if mods & MOD_ALT != 0 {
        match vk {
            0x09 => return true, // Alt+Tab 切窗口
            0x1B => return true, // Alt+Esc 轮换窗口
            0x73 => return true, // Alt+F4 关窗口
            0x20 => return true, // Alt+Space 窗口菜单
            _ => {}
        }
    }
    if mods & MOD_CONTROL != 0 && vk == 0x1B {
        return true; // Ctrl+Esc 开始菜单
    }
    false
}

/// 路由：表顺序即优先级。
///
/// `mods` 用「呼出修饰键**没有被忽略窗口抹掉**」的口径（`hotkey_modifiers`），
/// 因为呼出键必须能在手指还没松开时被认出来（轮选、松手粘贴都靠它）。
pub fn route(keys: &Keys, mods: u32, vk: u32, flags: &Flags) -> Decision {
    use crate::keyboard_hook::KeyEvt;

    // ---- 1. 三主热键：永远最优先，任何上下文都不能被吃 ----
    // 呼出热键先于「Ctrl 组合放行」：否则带 Ctrl 的呼出键会进搜索框。
    if keys.clip.matches(mods, vk) {
        return Decision::Summon;
    }
    if keys.file_jump.matches(mods, vk) {
        return Decision::Emit(KeyEvt::FileJumpHotkey);
    }
    if keys.batch.matches(mods, vk) {
        return Decision::Emit(KeyEvt::BatchHotkey);
    }

    // ---- 2. 密码库 ----
    // Alt+1/2/3 行分字段填充、Alt+回车显式全填。只认裸 Alt：
    // Ctrl/Shift/Win 组合走各自语义（如 Alt+Shift 切换输入法）。
    if flags.vault_enabled && flags.alt_only {
        match vk {
            0x31 => return Decision::Emit(KeyEvt::VaultField(1)),
            0x32 => return Decision::Emit(KeyEvt::VaultField(2)),
            0x33 => return Decision::Emit(KeyEvt::VaultField(3)),
            VK_RETURN => return Decision::Emit(KeyEvt::VaultAuto),
            _ => {}
        }
    }
    // vault 自动填充热键（默认 Ctrl+Alt+L）：只管识别上报，可见性由逻辑层判。
    if flags.vault_enabled && keys.vault.matches(mods, vk) {
        return Decision::Emit(KeyEvt::VaultHotkey);
    }

    // ---- 3. Ctrl 家族（面板功能键）----
    if flags.ctrl_only {
        match vk {
            // Ctrl+P 置顶（Ctrl+Shift+P 同归，历史口径，见 `Flags::ctrl_only`）。
            0x50 => return Decision::Emit(KeyEvt::PinToggle),
            // Ctrl+Space 预览：不受搜索态限制（搜了也能预览）。
            0x20 => return Decision::Emit(KeyEvt::PreviewToggle),
            // Ctrl+C：上报但不吞（见 `Decision::EmitPass`）。
            0x43 if !flags.shift => return Decision::EmitPass(KeyEvt::CtrlC),
            VK_RETURN => return Decision::Emit(KeyEvt::CtrlEnter),
            // Ctrl+Shift+V：队列一次性合并粘贴。
            0x56 if flags.shift => return Decision::Emit(KeyEvt::PasteQueueAll),
            _ => {}
        }
    }
    // 面板主键 + 数字 / Tab：命中面板主键即算，不要求「只有它一个」。
    if flags.panel_down {
        match vk {
            0x30..=0x39 => return Decision::Emit(KeyEvt::QuickNum((vk - 0x30) as u8)),
            0x60..=0x69 => return Decision::Emit(KeyEvt::QuickNum((vk - 0x60) as u8)),
            0x09 => return Decision::Emit(KeyEvt::QuickTab),
            _ => {}
        }
    }

    // ---- 3.5 搜索框编辑（Ctrl 家族，仅搜索框吃键时）----
    // 这些语义的实现在 `edit.rs`：不依赖光标位置，所以现在就能给。
    // 逐字符光标/选区（Ctrl+←/→、Shift+←/→）还需要把 caret 回写给 GPUI，
    // 属于下一阶段，见 `docs/KEYMAP.md` §5。
    if flags.input_active && flags.ctrl_only {
        match vk {
            0x41 => return Decision::Emit(KeyEvt::QuerySelectAll),      // Ctrl+A
            0x5A => return Decision::Emit(KeyEvt::QueryUndo),           // Ctrl+Z
            0x59 => return Decision::Emit(KeyEvt::QueryRedo),           // Ctrl+Y
            0x58 => return Decision::Emit(KeyEvt::QueryCut),            // Ctrl+X
            0x56 if !flags.shift => return Decision::Emit(KeyEvt::QueryPaste), // Ctrl+V
            0x08 => return Decision::Emit(KeyEvt::QueryBackspaceWord),  // Ctrl+Backspace
            _ => {}
        }
    }

    // ---- 4. 自定义翻页（默认 Ctrl+- / Ctrl+=）----
    if keys.page_up.matches(mods, vk) {
        return Decision::Emit(KeyEvt::PgUp);
    }
    if keys.page_down.matches(mods, vk) {
        return Decision::Emit(KeyEvt::PgDn);
    }

    // ---- 5. 裸 Shift 系列 ----
    // 只认「Shift + 这一个键」，且没有 Ctrl/Alt：Shift+↑/↓ 扩选、
    // Shift+Enter 粘贴 OCR 文字。Ctrl+Shift+X 一律不归这里。
    if flags.shift_only {
        match vk {
            0x10 | 0xA0 | 0xA1 => {}
            VK_RETURN => return Decision::Emit(KeyEvt::ShiftEnter),
            0x26 => return Decision::Emit(KeyEvt::ShiftUp),
            0x28 => return Decision::Emit(KeyEvt::ShiftDown),
            _ => {}
        }
    }

    // ---- 6. 按住功能键 + 方向键：轮选会话里上下选择 / 左右翻页 ----
    // R2 的延伸：呼出后手指还按着功能键（Alt+` 的 Alt、Ctrl+` 的 Ctrl、Win+V 的 Win，
    // 或面板开着期间重新按住），↑/↓ 上下选、←/→ 翻页；导航一下即算「轮选过」，
    // 松开功能键走 R3 松手粘贴当前条。
    // 放在「裸 Shift」之后：Shift 被设成呼出功能键时 Shift+↑/↓ 仍按扩选算；
    // Ctrl/Alt/Win 功能键下 `shift_only` 不成立，能落到这里。
    // 必须命中 Emit（吞键）：带功能键的方向键不能掉进 Fallback 漏给系统
    // （Win+↑/↓/←/→ 是贴靠/最大化/最小化，Alt+←/→ 是浏览器前进后退）。
    if flags.summon_mod_held {
        if let Some(nav) = crate::gesture::cycle_nav(vk) {
            return Decision::Emit(match nav {
                crate::gesture::CycleNav::Step(d) => KeyEvt::CycleStep(d),
                crate::gesture::CycleNav::Page(d) => KeyEvt::CyclePage(d),
            });
        }
    }

    Decision::Fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard_hook::KeyEvt;
    use crate::settings::{MOD_ALT, MOD_CAPS, MOD_CONTROL, MOD_SHIFT, MOD_WIN};

    fn keys() -> Keys {
        Keys {
            clip: Hotkey::new(MOD_ALT, 0xC0),                // Alt+`
            file_jump: Hotkey::new(MOD_CONTROL, 0x47),       // Ctrl+G
            batch: Hotkey::new(MOD_ALT, 0xBF),               // Alt+/
            vault: Hotkey::new(MOD_CONTROL | MOD_ALT, 0x4C), // Ctrl+Alt+L
            page_up: Hotkey::new(MOD_CONTROL, 0xBD),         // Ctrl+-
            page_down: Hotkey::new(MOD_CONTROL, 0xBB),       // Ctrl+=
        }
    }

    fn ctrl() -> Flags {
        Flags {
            ctrl_only: true,
            ..Default::default()
        }
    }

    #[test]
    fn summon_hotkey_beats_everything() {
        assert_eq!(route(&keys(), MOD_ALT, 0xC0, &Flags::default()), Decision::Summon);
        // 呼出键带 Ctrl 也得认：呼出热键排第一，先于任何 Ctrl 组合。
        let k = Keys {
            clip: Hotkey::new(MOD_CONTROL, 0xC0),
            ..keys()
        };
        assert_eq!(route(&k, MOD_CONTROL, 0xC0, &ctrl()), Decision::Summon);
    }

    #[test]
    fn three_main_hotkeys_are_distinct_and_vault_needs_enable() {
        let k = keys();
        assert_eq!(
            route(&k, MOD_CONTROL, 0x47, &ctrl()),
            Decision::Emit(KeyEvt::FileJumpHotkey)
        );
        assert_eq!(
            route(&k, MOD_ALT, 0xBF, &Flags::default()),
            Decision::Emit(KeyEvt::BatchHotkey)
        );
        // 密码库关着时 Ctrl+Alt+L 不许被抢。
        assert_eq!(route(&k, MOD_CONTROL | MOD_ALT, 0x4C, &ctrl()), Decision::Fallback);
        let vault_on = Flags {
            vault_enabled: true,
            ..Default::default()
        };
        assert_eq!(
            route(&k, MOD_CONTROL | MOD_ALT, 0x4C, &vault_on),
            Decision::Emit(KeyEvt::VaultHotkey)
        );
    }

    #[test]
    fn vault_field_keys_need_bare_alt_and_enabled_vault() {
        let k = keys();
        let on = Flags {
            vault_enabled: true,
            alt_only: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_ALT, 0x31, &on), Decision::Emit(KeyEvt::VaultField(1)));
        assert_eq!(route(&k, MOD_ALT, 0x33, &on), Decision::Emit(KeyEvt::VaultField(3)));
        assert_eq!(route(&k, MOD_ALT, VK_RETURN, &on), Decision::Emit(KeyEvt::VaultAuto));
        // 密码库关着 → 不能抢 Alt+1（浏览器切标签页要用）。
        assert_eq!(route(&k, MOD_ALT, 0x31, &Flags::default()), Decision::Fallback);
        // Ctrl+Alt+1 不算（只认裸 Alt）。
        let both = Flags {
            vault_enabled: true,
            alt_only: false,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_ALT | MOD_CONTROL, 0x31, &both), Decision::Fallback);
    }

    #[test]
    fn ctrl_family_bindings() {
        let k = keys();
        let c = ctrl();
        assert_eq!(route(&k, MOD_CONTROL, 0x50, &c), Decision::Emit(KeyEvt::PinToggle));
        assert_eq!(route(&k, MOD_CONTROL, 0x20, &c), Decision::Emit(KeyEvt::PreviewToggle));
        assert_eq!(route(&k, MOD_CONTROL, VK_RETURN, &c), Decision::Emit(KeyEvt::CtrlEnter));
        // Ctrl+C 上报但不吞：原生复制还要生效。
        assert_eq!(route(&k, MOD_CONTROL, 0x43, &c), Decision::EmitPass(KeyEvt::CtrlC));
        // Ctrl+Shift+V 才是队列合并粘贴，Ctrl+V 不是。
        let cs = Flags {
            ctrl_only: true,
            shift: false,
            ..Default::default()
        };
        assert_eq!(
            route(&k, MOD_CONTROL, 0x56, &cs),
            Decision::Fallback,
            "Ctrl+V 不能被当成合并粘贴"
        );
        let c_shift = Flags {
            ctrl_only: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            route(&k, MOD_CONTROL | MOD_SHIFT, 0x56, &c_shift),
            Decision::Emit(KeyEvt::PasteQueueAll)
        );
    }

    #[test]
    fn panel_digits_need_panel_modifier() {
        let k = keys();
        assert_eq!(route(&k, 0, 0x31, &Flags::default()), Decision::Fallback);
        let p = Flags {
            panel_down: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_CONTROL, 0x31, &p), Decision::Emit(KeyEvt::QuickNum(1)));
        assert_eq!(route(&k, MOD_CONTROL, 0x61, &p), Decision::Emit(KeyEvt::QuickNum(1)));
        assert_eq!(route(&k, MOD_CONTROL, 0x09, &p), Decision::Emit(KeyEvt::QuickTab));
    }

    #[test]
    fn page_keys_and_shift_family() {
        let k = keys();
        assert_eq!(route(&k, MOD_CONTROL, 0xBD, &ctrl()), Decision::Emit(KeyEvt::PgUp));
        assert_eq!(route(&k, MOD_CONTROL, 0xBB, &ctrl()), Decision::Emit(KeyEvt::PgDn));
        let s = Flags {
            shift_only: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_SHIFT, VK_RETURN, &s), Decision::Emit(KeyEvt::ShiftEnter));
        assert_eq!(route(&k, MOD_SHIFT, 0x26, &s), Decision::Emit(KeyEvt::ShiftUp));
        assert_eq!(route(&k, MOD_SHIFT, 0x28, &s), Decision::Emit(KeyEvt::ShiftDown));
        // 纯 Shift 修饰键本身不产生事件（要放行，好让系统收配对 keyup）。
        assert_eq!(route(&k, MOD_SHIFT, 0x10, &s), Decision::Fallback);
        // Ctrl+Shift+↑ 不是扩选。
        assert_eq!(route(&k, MOD_CONTROL | MOD_SHIFT, 0x26, &ctrl()), Decision::Fallback);
    }

    #[test]
    fn summon_modifier_plus_arrows_steps_and_pages() {
        // R2 延伸：呼出功能键还按着时，↑/↓ 上下选择、←/→ 左右翻页；
        // 必须命中 Emit（吞掉原键），绝不能落 Fallback 漏给系统。
        let k = keys();
        let held = Flags {
            summon_mod_held: true,
            input_active: true,
            panel_down: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_ALT, 0x26, &held), Decision::Emit(KeyEvt::CycleStep(-1)));
        assert_eq!(route(&k, MOD_ALT, 0x28, &held), Decision::Emit(KeyEvt::CycleStep(1)));
        assert_eq!(route(&k, MOD_ALT, 0x25, &held), Decision::Emit(KeyEvt::CyclePage(-1)));
        assert_eq!(route(&k, MOD_ALT, 0x27, &held), Decision::Emit(KeyEvt::CyclePage(1)));
        // Win+V 的 Win 也按着同样导航（Win+方向键不得交给系统做贴靠/最大化）。
        assert_eq!(route(&k, MOD_WIN, 0x28, &held), Decision::Emit(KeyEvt::CycleStep(1)));
        assert_eq!(route(&k, MOD_WIN, 0x27, &held), Decision::Emit(KeyEvt::CyclePage(1)));
        // Ctrl+` 默认热键的 Ctrl 同理（ctrl_only 下方向键没有别的归属）。
        assert_eq!(
            route(&k, MOD_CONTROL, 0x26, &Flags { ctrl_only: true, summon_mod_held: true, ..Default::default() }),
            Decision::Emit(KeyEvt::CycleStep(-1))
        );
        // 功能键没按着（Shown·Idle）：原来语义不变（Fallback → 尾巴给普通 ↑↓←→）。
        assert_eq!(route(&k, MOD_ALT, 0x28, &Flags::default()), Decision::Fallback);
        assert_eq!(route(&k, MOD_ALT, 0x25, &Flags::default()), Decision::Fallback);
        // 只认方向键：功能键按着时的其它未绑定键不受影响。
        for vk in [0x0D, 0x21, 0x22, 0x41] {
            assert_eq!(
                route(&k, MOD_ALT, vk, &held),
                Decision::Fallback,
                "vk={vk:#x} 不该被方向键规则吃掉"
            );
        }
        // Shift 被设成呼出功能键时：裸 Shift 的扩选仍优先（shift_only 在前）。
        let shift_held = Flags {
            summon_mod_held: true,
            shift_only: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_SHIFT, 0x26, &shift_held), Decision::Emit(KeyEvt::ShiftUp));
        // Shift 只是加料（Alt 功能键 + Shift 同按）：shift_only 不成立，方向键仍归导航。
        let alt_shift = Flags {
            summon_mod_held: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            route(&k, MOD_ALT | MOD_SHIFT, 0x28, &alt_shift),
            Decision::Emit(KeyEvt::CycleStep(1))
        );
    }

    #[test]
    fn search_editing_combos_need_a_live_input() {
        let k = keys();
        let typing = Flags {
            ctrl_only: true,
            input_active: true,
            ..Default::default()
        };
        assert_eq!(route(&k, MOD_CONTROL, 0x41, &typing), Decision::Emit(KeyEvt::QuerySelectAll));
        assert_eq!(route(&k, MOD_CONTROL, 0x5A, &typing), Decision::Emit(KeyEvt::QueryUndo));
        assert_eq!(route(&k, MOD_CONTROL, 0x59, &typing), Decision::Emit(KeyEvt::QueryRedo));
        assert_eq!(route(&k, MOD_CONTROL, 0x58, &typing), Decision::Emit(KeyEvt::QueryCut));
        assert_eq!(route(&k, MOD_CONTROL, 0x56, &typing), Decision::Emit(KeyEvt::QueryPaste));
        assert_eq!(
            route(&k, MOD_CONTROL, 0x08, &typing),
            Decision::Emit(KeyEvt::QueryBackspaceWord)
        );
        // 搜索框不吃键（文件跳转面板/条目编辑浮层）：这些组合不归搜索框。
        let no_input = Flags {
            ctrl_only: true,
            input_active: false,
            ..Default::default()
        };
        for vk in [0x41u32, 0x5A, 0x59, 0x58, 0x56, 0x08] {
            assert_eq!(
                route(&k, MOD_CONTROL, vk, &no_input),
                Decision::Fallback,
                "vk={vk:#x} 没有搜索框时不该被抢"
            );
        }
    }

    #[test]
    fn queue_paste_wins_over_query_paste() {
        // Ctrl+Shift+V 是队列合并粘贴，必须在 Ctrl+V（粘贴进搜索框）之前命中。
        let k = keys();
        let f = Flags {
            ctrl_only: true,
            shift: true,
            input_active: true,
            ..Default::default()
        };
        assert_eq!(
            route(&k, MOD_CONTROL | MOD_SHIFT, 0x56, &f),
            Decision::Emit(KeyEvt::PasteQueueAll)
        );
    }

    #[test]
    fn system_combos_are_handed_back_to_the_os() {
        // 面板可见时这些组合必须放行，否则「面板一开，系统热键全废」。
        for (mods, vk) in [
            (MOD_ALT, 0x09),         // Alt+Tab
            (MOD_ALT, 0x20),         // Alt+Space
            (MOD_ALT, 0x73),         // Alt+F4
            (MOD_WIN, 0x44),         // Win+D
            (MOD_WIN | MOD_SHIFT, 0x53), // Win+Shift+S
            (MOD_CONTROL, 0x1B),     // Ctrl+Esc
        ] {
            assert!(pass_through_combo(mods, vk), "mods={mods:#x} vk={vk:#x} 应放行");
        }
        // 会作用在前台应用上的组合不放行：面板开着时它们不该在别人窗口里执行动作。
        for (mods, vk) in [
            (MOD_ALT, 0x25),           // Alt+←（浏览器后退）
            (MOD_CONTROL, 0x2E),       // Ctrl+Delete（编辑器删词）
            (MOD_CONTROL, 0x41),       // Ctrl+A（搜索框自己用）
            (0, 0x09),                 // 裸 Tab
        ] {
            assert!(!pass_through_combo(mods, vk), "mods={mods:#x} vk={vk:#x} 不该放行");
        }
    }

    #[test]
    fn unbound_combos_fall_back_for_the_caller_to_decide() {
        // Ctrl+Z / Win+D / Alt+Tab 这类没有绑定：路由一律回 Fallback，
        // 由调用方按上下文决定吞不吞（面板可见时吞、隐藏时放）。
        // 这条测试把「未绑定 ≠ 路由私自吞掉」写进契约。
        let k = keys();
        for (mods, vk) in [
            (MOD_CONTROL, 0x5A),            // Ctrl+Z
            (MOD_WIN, 0x44),                // Win+D
            (MOD_ALT, 0x09),                // Alt+Tab
            (MOD_CONTROL | MOD_ALT, 0x56),  // Ctrl+Alt+V
        ] {
            assert_eq!(
                route(&k, mods, vk, &Flags::default()),
                Decision::Fallback,
                "mods={mods:#x} vk={vk:#x} 不该被路由私自吞掉"
            );
        }
    }

    #[test]
    fn caps_lock_bit_breaks_exact_match_so_caller_must_strip_it() {
        // CapsLock 物理按下会进修饰键快照，但 RegisterHotKey 不认它：
        // 调用方必须先抹掉 MOD_CAPS 再进来（见 translate）。
        let k = keys();
        let with_caps = MOD_ALT | MOD_CAPS;
        assert_eq!(route(&k, with_caps, 0xC0, &Flags::default()), Decision::Fallback);
        assert_eq!(
            route(&k, with_caps & !MOD_CAPS, 0xC0, &Flags::default()),
            Decision::Summon
        );
    }
}