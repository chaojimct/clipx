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
    /// 全局悬浮球：桌面常驻队列环，启用开关 + 尺寸 + 环心预览 + 触发/操作/试用说明。
    FloatingBall,
    /// 批量队列：普通 / FIFO / LIFO 两种特殊队列模式，当场切换 + 用法与试用说明。
    Queue,
    /// 呼出热键预设 + 是否接管 Win+V。
    Hotkey,
    /// 粘贴方式：粘贴键 / 双击才粘贴 / 模拟粘贴 / 粘贴后置顶。
    Paste,
    /// 主面板效率巡礼（只读卡片）：数字快贴与多选、快捷短语、筛选与识别、
    /// 右键转换与粘贴为文件、隐私与数据、外观与可选增强；首次与升级引导均包含。
    Features,
    /// 输入增强五件套：文件夹快速跳转 / 文件快搜 / 预览窗格替代 / 空格预览 / OCR。
    /// 逐项说明如何触发、如何操作、如何快速试用，并带启用开关（即时落盘生效）。
    Enhancers,
    /// 可选插件：行内补全 + 密码库只读填充（默认关闭；介绍触发/操作/试用与开关）。
    Plugins,
    /// 外观与启动：主题 + 悬浮球 + 开机自启 + 自动更新。
    Appearance,
    /// 完成：配置摘要 + 开始使用 / 打开设置。
    Done,
}

const FIRST_RUN_STEPS: &[Step] = &[
    Step::Welcome,
    Step::FloatingBall,
    Step::Queue,
    Step::Hotkey,
    Step::Paste,
    Step::Features,
    Step::Enhancers,
    Step::Plugins,
    Step::Appearance,
    Step::Done,
];

const UPGRADE_STEPS: &[Step] = &[
    Step::WhatsNew,
    Step::FloatingBall,
    Step::Queue,
    Step::Hotkey,
    Step::Paste,
    Step::Features,
    Step::Enhancers,
    Step::Plugins,
    Step::Appearance,
    Step::Done,
];

/// 输入增强五件套的项数（完成页摘要分母用）。
pub const ENHANCER_TOTAL: usize = 5;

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
    /// 插件步骤「去密码库设置」：关引导并直达 设置 → 密码库（启用/下载/登录入口）。
    VaultSettings,
    /// 插件步骤「去 MCP 服务」：关引导并直达 设置 → MCP 服务（端点、令牌、一键添加）。
    McpSettings,
}

pub fn parse_nav(s: &str) -> Option<Nav> {
    match s {
        "next" => Some(Nav::Next),
        "back" => Some(Nav::Back),
        "skip" => Some(Nav::Skip),
        "done" => Some(Nav::Done),
        "settings" => Some(Nav::Settings),
        "vault-settings" => Some(Nav::VaultSettings),
        "mcp-settings" => Some(Nav::McpSettings),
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
    /// 悬浮球尺寸键：Small / Medium / Large。
    pub ball_size: String,
    /// 悬浮球环心是否显示内容预览。
    pub ball_preview: bool,
    /// 当前批量队列模式：Off / Fifo / Lifo。
    pub batch_mode: String,
    /// 队列试用状态：空 = 未在试用；"Fifo" / "Lifo" = 引导页内正在试用该模式。
    pub queue_trial: String,
    /// 当前批量队列剩余条数（试用提示展示用）。
    pub batch_queue_len: usize,
    /// 队列清空后是否自动回普通模式。
    pub batch_auto_off: bool,
    /// 相邻纯文本是否合并为一段批量粘贴。
    pub batch_merge: bool,
    /// 是否显示插入点旁的队列状态浮窗。
    pub queue_hud: bool,
    pub run_at_startup: bool,
    pub check_updates: bool,
    // ---- 输入增强五件套实时开关（与 `Settings` 同源；引导内直接切换）----
    /// 文件夹快速跳转（`filejump_enabled`，默认开）。
    pub filejump_enabled: bool,
    /// 资源管理器文件快搜（`explorer_everything_quickfind_enabled`，默认开）。
    pub quickfind_enabled: bool,
    /// 资源管理器预览窗格替代（`explorer_preview_handler_enabled`，默认关）。
    pub preview_pane_enabled: bool,
    /// 资源管理器空格预览（`explorer_space_preview_enabled`，默认关）。
    pub space_preview_enabled: bool,
    /// 图片 OCR 识别（`image_ocr_enabled`，默认开）。
    pub ocr_enabled: bool,
    // ---- 可选插件开关（默认关；引导内介绍并允许即时开启）----
    /// 行内补全（`inline_enabled`）。
    pub inline_enabled: bool,
    /// 密码库只读填充（`vault_enabled`）。
    pub vault_enabled: bool,
    /// 对外 MCP 只读服务（`mcp_enabled`）。
    pub mcp_enabled: bool,
    // ---- 窗口外观 ----
    pub dark: bool,
    pub glass: bool,
}

impl OnboardingSnapshot {
    pub fn total(&self) -> usize {
        steps(self.mode).len()
    }

    /// 当前平台可展示的输入增强计数 `(已启用, 总数)`：mac 不含两项 Windows 资源管理器预览。
    pub fn platform_enhancers(&self) -> (usize, usize) {
        if cfg!(target_os = "macos") {
            let n = [self.filejump_enabled, self.quickfind_enabled, self.ocr_enabled]
                .iter()
                .filter(|v| **v)
                .count();
            return (n, 3);
        }
        (self.enhancers_enabled(), ENHANCER_TOTAL)
    }

    /// 已启用的输入增强项数（完成页摘要用）。
    pub fn enhancers_enabled(&self) -> usize {
        [
            self.filejump_enabled,
            self.quickfind_enabled,
            self.preview_pane_enabled,
            self.space_preview_enabled,
            self.ocr_enabled,
        ]
        .iter()
        .filter(|v| **v)
        .count()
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
        assert_eq!(first.len(), 10);
        assert_eq!(first[0], Step::Welcome);
        // 全局悬浮球 + 队列模式紧跟欢迎页，放在非常靠前的位置。
        assert_eq!(first[1], Step::FloatingBall);
        assert_eq!(first[2], Step::Queue);
        assert_eq!(*first.last().unwrap(), Step::Done);
        assert_eq!(steps(Mode::Manual), first);
        assert!(first.contains(&Step::Enhancers));
        // 输入增强页排在核心功能巡礼之后、外观与启动之前。
        assert!(first.iter().position(|s| *s == Step::Enhancers).unwrap()
            > first.iter().position(|s| *s == Step::Features).unwrap());
        assert!(first.iter().position(|s| *s == Step::Enhancers).unwrap()
            < first.iter().position(|s| *s == Step::Appearance).unwrap());
        assert!(first.iter().position(|s| *s == Step::FloatingBall).unwrap()
            < first.iter().position(|s| *s == Step::Hotkey).unwrap());
        assert!(first.iter().position(|s| *s == Step::Queue).unwrap()
            < first.iter().position(|s| *s == Step::Hotkey).unwrap());

        let up = steps(Mode::Upgrade);
        assert_eq!(up.len(), 10);
        assert_eq!(up[0], Step::WhatsNew);
        // 升级引导同样把悬浮球、队列模式排在最前（紧跟版本亮点）。
        assert_eq!(up[1], Step::FloatingBall);
        assert_eq!(up[2], Step::Queue);
        assert_eq!(*up.last().unwrap(), Step::Done);
        assert!(up.contains(&Step::Hotkey) && up.contains(&Step::Paste) && up.contains(&Step::Appearance));
        assert!(up.contains(&Step::Enhancers));
        // 可选插件（行内补全 / 密码库）紧跟输入增强，在 Appearance 之前。
        assert!(up.contains(&Step::Plugins));
        assert!(first.contains(&Step::Plugins));
        assert!(first.iter().position(|s| *s == Step::Plugins).unwrap()
            > first.iter().position(|s| *s == Step::Enhancers).unwrap());
        assert!(first.iter().position(|s| *s == Step::Plugins).unwrap()
            < first.iter().position(|s| *s == Step::Appearance).unwrap());
        // 升级引导也带精简版主面板效率巡礼（与首次引导同一页）。
        assert!(up.contains(&Step::Features));
        assert_eq!(
            up.iter().position(|s| *s == Step::Features),
            first.iter().position(|s| *s == Step::Features)
        );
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
            ball_size: "Medium".into(),
            ball_preview: true,
            batch_mode: "Off".into(),
            queue_trial: String::new(),
            batch_queue_len: 0,
            batch_auto_off: true,
            batch_merge: false,
            queue_hud: true,
            run_at_startup: false,
            check_updates: true,
            filejump_enabled: true,
            quickfind_enabled: true,
            preview_pane_enabled: false,
            space_preview_enabled: false,
            ocr_enabled: true,
            inline_enabled: false,
            vault_enabled: false,
            mcp_enabled: false,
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
    fn enhancers_enabled_counts_the_five_toggles() {
        assert_eq!(ENHANCER_TOTAL, 5);
        let mut snap = OnboardingSnapshot {
            mode: Mode::FirstRun,
            step: 0,
            version: "0.12.0".into(),
            language: "system".into(),
            hotkey_text: "Alt+`".into(),
            hotkey_preset: "Alt",
            replace_win_v: false,
            paste_mode: "CtrlV".into(),
            paste_double_click: false,
            paste_simulate: true,
            paste_touch_top: false,
            theme: "System".into(),
            floating_ball: false,
            ball_size: "Medium".into(),
            ball_preview: true,
            batch_mode: "Off".into(),
            queue_trial: String::new(),
            batch_queue_len: 0,
            batch_auto_off: true,
            batch_merge: false,
            queue_hud: true,
            run_at_startup: false,
            check_updates: true,
            filejump_enabled: true,
            quickfind_enabled: true,
            preview_pane_enabled: false,
            space_preview_enabled: false,
            ocr_enabled: true,
            inline_enabled: false,
            vault_enabled: false,
            mcp_enabled: false,
            dark: true,
            glass: false,
        };
        assert_eq!(snap.enhancers_enabled(), 3);
        snap.preview_pane_enabled = true;
        snap.space_preview_enabled = true;
        snap.ocr_enabled = false;
        snap.filejump_enabled = false;
        snap.quickfind_enabled = false;
        assert_eq!(snap.enhancers_enabled(), 2);
        assert!(snap.enhancers_enabled() <= ENHANCER_TOTAL);
    }

    #[test]
    fn parse_nav_accepts_known_actions_only() {
        assert_eq!(parse_nav("next"), Some(Nav::Next));
        assert_eq!(parse_nav("back"), Some(Nav::Back));
        assert_eq!(parse_nav("skip"), Some(Nav::Skip));
        assert_eq!(parse_nav("done"), Some(Nav::Done));
        assert_eq!(parse_nav("settings"), Some(Nav::Settings));
        assert_eq!(parse_nav("vault-settings"), Some(Nav::VaultSettings));
        assert_eq!(parse_nav("mcp-settings"), Some(Nav::McpSettings));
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