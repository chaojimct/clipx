//! 新手引导（onboarding）：首次安装 / 升级后的分步功能巡礼 + 关键配置选择。
//!
//! 分三层（与设置窗同一套路）：
//! 1. 本文件：状态机（模式 / 步骤 / 版本判定）+ 快照结构 + 消息通道（`OnboardingMsg`）。
//! 2. `logic.rs`：启动时决定是否自动展示（`entry_mode`）、响应步骤动作、落盘
//!    `onboarding_version`；引导内的配置改动复用现有 `CfgBool / CfgChoice` 事件。
//! 3. `gpui_onboarding.rs`：GPUI 常驻窗，按快照渲染，关闭时发 `OnboardingAction("skip")`。

use std::sync::mpsc::Sender;
use std::sync::OnceLock;

/// 当前应用版本（引导完成标记写的就是它）。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 引导入口形态。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// 全新安装（此前连设置文件都没有）：完整欢迎流程。
    FirstRun,
    /// 已有配置下的升级：先讲本次更新，再顺带确认关键配置。
    Upgrade,
    /// 用户从托盘手动重开：完整功能巡礼。
    Manual,
}

/// 引导步骤（每种模式是它的有序子序列）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// 欢迎 + 界面语言（立即生效）。
    Welcome,
    /// 更新亮点（仅升级模式）。
    WhatsNew,
    /// 呼出热键预设 + 是否接管 Win+V。
    Hotkey,
    /// 粘贴方式：粘贴键 / 双击才粘贴 / 模拟粘贴 / 粘贴后置顶。
    Paste,
    /// 核心功能巡礼（只读卡片）。
    Features,
    /// 外观与启动：主题 + 悬浮球 + 开机自启 + 自动更新。
    Appearance,
    /// 完成：配置摘要 + 开始使用 / 打开设置。
    Done,
}

const FIRST_RUN_STEPS: &[Step] = &[
    Step::Welcome,
    Step::Hotkey,
    Step::Paste,
    Step::Features,
    Step::Appearance,
    Step::Done,
];

const UPGRADE_STEPS: &[Step] = &[
    Step::WhatsNew,
    Step::Hotkey,
    Step::Paste,
    Step::Appearance,
    Step::Done,
];

pub fn steps(mode: Mode) -> &'static [Step] {
    match mode {
        Mode::Upgrade => UPGRADE_STEPS,
        Mode::FirstRun | Mode::Manual => FIRST_RUN_STEPS,
    }
}

/// 启动时是否展示引导：
/// - 已完成过当前版本（`onboarding_version == 当前版本`）→ 不展示；
/// - 从未完成过且设置文件不存在（全新安装）→ `FirstRun`；
/// - 其余（老用户升级到带引导的版本 / 版本号又变了）→ `Upgrade`。
pub fn entry_mode(onboarding_version: &str, settings_existed: bool, current: &str) -> Option<Mode> {
    if onboarding_version == current {
        return None;
    }
    if !settings_existed {
        return Some(Mode::FirstRun);
    }
    Some(Mode::Upgrade)
}

/// 引导步骤动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Nav {
    Next,
    Back,
    /// 跳过 / 关闭：记住已看过本版本，不再重复弹。
    Skip,
    /// 最后一步「开始使用」。
    Done,
    /// 完成页「打开设置」：关引导并打开设置窗。
    Settings,
}

pub fn parse_nav(s: &str) -> Option<Nav> {
    match s {
        "next" => Some(Nav::Next),
        "back" => Some(Nav::Back),
        "skip" => Some(Nav::Skip),
        "done" => Some(Nav::Done),
        "settings" => Some(Nav::Settings),
        _ => None,
    }
}

/// 引导页一帧快照（逻辑层按实时设置重算；窗口无状态渲染）。
#[derive(Clone, Debug, PartialEq)]
pub struct OnboardingSnapshot {
    pub mode: Mode,
    /// 当前步骤下标（`0..total()`）。
    pub step: usize,
    /// 应用版本号（不含 v 前缀）。
    pub version: String,
    // ---- 关键配置实时值（引导页按钮高亮 / 摘要用）----
    pub language: String,
    /// 当前主呼出键展示串（`s.hotkey.display()`）。
    pub hotkey_text: String,
    /// 当前主呼出键是否就是某个预设（"Alt" / "Ctrl" / ""）。
    pub hotkey_preset: &'static str,
    pub replace_win_v: bool,
    pub paste_mode: String,
    pub paste_double_click: bool,
    pub paste_simulate: bool,
    pub paste_touch_top: bool,
    pub theme: String,
    pub floating_ball: bool,
    pub run_at_startup: bool,
    pub check_updates: bool,
    // ---- 窗口外观 ----
    pub dark: bool,
    pub glass: bool,
}

impl OnboardingSnapshot {
    pub fn total(&self) -> usize {
        steps(self.mode).len()
    }

    pub fn step_clamped(&self) -> usize {
        self.step.min(self.total().saturating_sub(1))
    }

    pub fn step_id(&self) -> Step {
        steps(self.mode)[self.step_clamped()]
    }

    pub fn is_last(&self) -> bool {
        self.step_clamped() + 1 >= self.total()
    }

    pub fn can_back(&self) -> bool {
        self.step > 0
    }

    /// 进度（0.0~1.0）：给顶部进度条用。
    pub fn progress(&self) -> f32 {
        let total = self.total().max(1) as f32;
        (self.step_clamped() + 1) as f32 / total
    }
}

/// 主呼出键是哪个预设（与引导页两个热键按钮对应）。
pub fn hotkey_preset(modifiers: u32, key: u32, mod_alt: u32, mod_ctrl: u32) -> &'static str {
    // 0xC0 = VK_OEM_3（反引号 `~ 键）。
    if key != 0xC0 {
        return "";
    }
    if modifiers == mod_alt {
        "Alt"
    } else if modifiers == mod_ctrl {
        "Ctrl"
    } else {
        ""
    }
}

// ===== 窗口消息通道（GPUI 设置窗同款）=====

/// GPUI 引导窗消息。
pub enum OnboardingMsg {
    Open(Box<OnboardingSnapshot>, Option<(i32, i32)>),
    /// 仅更新数据（开关/选项变化后的即时刷新；未打开时由 GPUI 侧缓存或忽略）。
    Patch(Box<OnboardingSnapshot>),
    Hide,
}

static TX: OnceLock<Sender<OnboardingMsg>> = OnceLock::new();

pub fn install_sender(tx: Sender<OnboardingMsg>) -> bool {
    TX.set(tx).is_ok()
}

fn publish(msg: OnboardingMsg) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(msg);
    }
}

/// 打开并显示引导窗。
pub fn open(snap: OnboardingSnapshot, anchor: Option<(i32, i32)>) {
    publish(OnboardingMsg::Open(Box::new(snap), anchor));
}

/// 刷新引导窗内容（不改变显隐）。
pub fn push(snap: OnboardingSnapshot) {
    publish(OnboardingMsg::Patch(Box::new(snap)));
}

/// 关闭引导窗。
pub fn hide() {
    publish(OnboardingMsg::Hide);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_mode_matrix() {
        // 全新安装：没有设置文件，也没走过引导 → 首次引导。
        assert_eq!(entry_mode("", false, "0.11.0"), Some(Mode::FirstRun));
        // 老用户升级：设置文件在、引导版本空 → 升级引导。
        assert_eq!(entry_mode("", true, "0.11.0"), Some(Mode::Upgrade));
        // 老版本已走过引导，再升级 → 升级引导。
        assert_eq!(entry_mode("0.11.0", true, "0.12.0"), Some(Mode::Upgrade));
        // 本版本已完成 → 不再展示。
        assert_eq!(entry_mode("0.11.0", true, "0.11.0"), None);
        assert_eq!(entry_mode("0.11.0", false, "0.11.0"), None);
    }

    #[test]
    fn steps_and_navigation() {
        let first = steps(Mode::FirstRun);
        assert_eq!(first.len(), 6);
        assert_eq!(first[0], Step::Welcome);
        assert_eq!(*first.last().unwrap(), Step::Done);
        assert_eq!(steps(Mode::Manual), first);

        let up = steps(Mode::Upgrade);
        assert_eq!(up[0], Step::WhatsNew);
        assert_eq!(*up.last().unwrap(), Step::Done);
        assert!(up.contains(&Step::Hotkey) && up.contains(&Step::Paste) && up.contains(&Step::Appearance));
        assert!(!up.contains(&Step::Welcome));
    }

    #[test]
    fn snapshot_step_bounds_and_progress() {
        let snap = OnboardingSnapshot {
            mode: Mode::FirstRun,
            step: 99,
            version: "0.11.0".into(),
            language: "system".into(),
            hotkey_text: "Alt+`".into(),
            hotkey_preset: "Alt",
            replace_win_v: false,
            paste_mode: "CtrlV".into(),
            paste_double_click: true,
            paste_simulate: true,
            paste_touch_top: true,
            theme: "System".into(),
            floating_ball: false,
            run_at_startup: false,
            check_updates: true,
            dark: true,
            glass: false,
        };
        // 越界步骤钳到最后一页，不 panic。
        assert_eq!(snap.step_id(), Step::Done);
        assert!(snap.is_last());
        assert!(snap.can_back());
        assert!((snap.progress() - 1.0).abs() < f32::EPSILON);

        let mut s0 = snap.clone();
        s0.step = 0;
        assert_eq!(s0.step_id(), Step::Welcome);
        assert!(!s0.can_back());
        assert!(!s0.is_last());
        assert!(s0.progress() > 0.0 && s0.progress() < 0.2);
    }

    #[test]
    fn parse_nav_accepts_known_actions_only() {
        assert_eq!(parse_nav("next"), Some(Nav::Next));
        assert_eq!(parse_nav("back"), Some(Nav::Back));
        assert_eq!(parse_nav("skip"), Some(Nav::Skip));
        assert_eq!(parse_nav("done"), Some(Nav::Done));
        assert_eq!(parse_nav("settings"), Some(Nav::Settings));
        assert_eq!(parse_nav("bogus"), None);
        assert_eq!(parse_nav(""), None);
    }

    #[test]
    fn hotkey_presets() {
        assert_eq!(hotkey_preset(0x0001, 0xC0, 0x0001, 0x0002), "Alt");
        assert_eq!(hotkey_preset(0x0002, 0xC0, 0x0001, 0x0002), "Ctrl");
        // 带额外修饰键 / 其它键 → 不算任何预设。
        assert_eq!(hotkey_preset(0x0003, 0xC0, 0x0001, 0x0002), "");
        assert_eq!(hotkey_preset(0x0001, 0x41, 0x0001, 0x0002), "");
    }
}