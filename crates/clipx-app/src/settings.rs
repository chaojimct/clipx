//! 设置体系（对齐 WPF `AppSettings`，字段 1:1，JSON 兼容）。
//!
//! - 缺字段补默认、非法值 `normalize()` 归一（旧 JSON 可读）
//! - `validate()` 按 WPF `Save_Click` 顺序返回错误（设置窗口拒存用）
//! - 别名兼容 WPF PascalCase 字段（`MaxItems` 等），[`Settings::load`] 统一入口
//! - `FolderFavorite` 兼容旧 `Vec<String>` 形态（path only）

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// RegisterHotKey 修饰键（Win32 原值）+ 批量切换 Caps 扩展位（WPF `MOD_CAPS`）。
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_CAPS: u32 = 0x10000;

/// 可录制热键（修饰键 + 虚键码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    #[serde(default)]
    pub modifiers: u32,
    #[serde(default)]
    pub key: u32,
}

impl Hotkey {
    pub fn new(modifiers: u32, key: u32) -> Self {
        Self { modifiers, key }
    }

    /// 显示名（WPF `FormatHotkey`：Ctrl+Shift+Alt+Win+CapsLock+Key）。
    pub fn display(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.modifiers & MOD_CONTROL != 0 {
            parts.push("Ctrl");
        }
        if self.modifiers & MOD_SHIFT != 0 {
            parts.push("Shift");
        }
        if self.modifiers & MOD_ALT != 0 {
            parts.push("Alt");
        }
        if self.modifiers & MOD_WIN != 0 {
            parts.push("Win");
        }
        if self.modifiers & MOD_CAPS != 0 {
            parts.push("CapsLock");
        }
        let key_name = vk_name(self.key);
        if key_name.is_empty() {
            return parts.join("+");
        }
        if parts.is_empty() {
            return key_name.to_string();
        }
        format!("{}+{}", parts.join("+"), key_name)
    }

    /// 当前修饰 + 虚键是否命中本热键（精确匹配，含 Caps 物理按下位）。
    pub fn matches(self, modifiers: u32, vk: u32) -> bool {
        self.key == vk && self.modifiers == modifiers
    }
}

/// 虚键码显示名（常用全集；未知返回空）。
pub fn vk_name(vk: u32) -> &'static str {
    match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "PrintScreen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x30..=0x39 => match vk {
            0x30 => "0",
            0x31 => "1",
            0x32 => "2",
            0x33 => "3",
            0x34 => "4",
            0x35 => "5",
            0x36 => "6",
            0x37 => "7",
            0x38 => "8",
            _ => "9",
        },
        0x41..=0x5A => match vk {
            0x41 => "A",
            0x42 => "B",
            0x43 => "C",
            0x44 => "D",
            0x45 => "E",
            0x46 => "F",
            0x47 => "G",
            0x48 => "H",
            0x49 => "I",
            0x4A => "J",
            0x4B => "K",
            0x4C => "L",
            0x4D => "M",
            0x4E => "N",
            0x4F => "O",
            0x50 => "P",
            0x51 => "Q",
            0x52 => "R",
            0x53 => "S",
            0x54 => "T",
            0x55 => "U",
            0x56 => "V",
            0x57 => "W",
            0x58 => "X",
            0x59 => "Y",
            _ => "Z",
        },
        0x60..=0x69 => "Num",
        0x70..=0x87 => match vk {
            0x70 => "F1",
            0x71 => "F2",
            0x72 => "F3",
            0x73 => "F4",
            0x74 => "F5",
            0x75 => "F6",
            0x76 => "F7",
            0x77 => "F8",
            0x78 => "F9",
            0x79 => "F10",
            0x7A => "F11",
            0x7B => "F12",
            _ => "F",
        },
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => "",
    }
}

/// 快捷短语（WPF `QuickPasteEntry`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickPaste {
    #[serde(default)]
    pub phrase: String,
    #[serde(default)]
    pub content: String,
    /// 被选用的累计次数（短语内排序用；旧数据缺字段即 0）。
    #[serde(default)]
    pub use_count: i64,
}

/// 文件夹收藏（WPF `FolderFavoriteEntry`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FolderFavorite {
    Full {
        #[serde(default)]
        phrase: String,
        #[serde(default)]
        path: String,
    },
    /// 旧形态：纯路径字符串。
    PathOnly(String),
}

impl Default for FolderFavorite {
    fn default() -> Self {
        FolderFavorite::PathOnly(String::new())
    }
}

impl FolderFavorite {
    pub fn path(&self) -> &str {
        match self {
            FolderFavorite::Full { path, .. } => path,
            FolderFavorite::PathOnly(p) => p,
        }
    }

    pub fn phrase(&self) -> &str {
        match self {
            FolderFavorite::Full { phrase, .. } => phrase,
            FolderFavorite::PathOnly(_) => "",
        }
    }

    pub fn full(phrase: String, path: String) -> Self {
        FolderFavorite::Full { phrase, path }
    }
}

/// 按键穿透规则（WPF `KeyPassthroughRule`；key=0 表该修饰下任意键）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassthroughRule {
    #[serde(default)]
    pub modifiers: u32,
    #[serde(default)]
    pub key: u32,
}

impl PassthroughRule {
    pub fn display(&self) -> String {
        let hk = Hotkey::new(self.modifiers, self.key);
        if self.key == 0 {
            let base = hk.display();
            if base.is_empty() {
                return String::new();
            }
            return format!("{base}+*");
        }
        hk.display()
    }
}

fn default_true() -> bool {
    true
}
fn default_ball_size() -> String {
    "Medium".to_string()
}
/// OCR 引擎默认：自动（有拓展包用拓展包，否则系统引擎）。
fn default_auto() -> String {
    "auto".to_string()
}
/// 拓展包构建上的引擎选项；无 feature 构建只有前两项。
pub fn ocr_engine_options() -> &'static [&'static str] {
    if cfg!(feature = "ocr-rapid") {
        &["auto", "media", "rapid"]
    } else {
        &["auto", "media"]
    }
}
/// 总记录数的统一硬顶（设置归一化、保存校验、列表/搜索取数共用）。
/// 实际保留与加载条数由用户的 `max_items` 决定；图片大 blob 另有独立上限。
/// 取 100_000 是为了在「近乎不限」与全量会话搜索/内存组行的线性开销之间留保护。
pub const MAX_ITEMS_HARD_CAP: i64 = 100_000;

fn default_max_items() -> i64 {
    2000
}
fn default_max_image_items() -> i64 {
    150
}
fn default_qf_max_results() -> u32 {
    150
}
fn default_recent_max() -> usize {
    5
}
fn default_preview_lines() -> i64 {
    2
}
fn default_page_items() -> i64 {
    8
}
fn default_opacity() -> f64 {
    1.0
}
fn default_popup_w() -> f64 {
    420.0
}
fn default_popup_h() -> f64 {
    560.0
}
fn default_hotkey() -> Hotkey {
    Hotkey::new(MOD_CONTROL, 0xC0)
}
fn default_fj_hotkey() -> Hotkey {
    Hotkey::new(MOD_CONTROL, 0x47)
}
fn default_batch_hotkey() -> Hotkey {
    Hotkey::new(MOD_ALT, 0xBF)
}
fn default_vault_hotkey() -> Hotkey {
    // Ctrl+Alt+L（Login）：Ctrl+Alt+V 已被呼出兼容键占用（main.rs 恒注册），不可撞。
    Hotkey::new(MOD_CONTROL | MOD_ALT, 0x4C)
}
fn default_page_up() -> Hotkey {
    Hotkey::new(MOD_CONTROL, 0xBD)
}
fn default_page_down() -> Hotkey {
    Hotkey::new(MOD_CONTROL, 0xBB)
}

/// 全量设置（字段对齐 WPF `AppSettings`；别名兼容 WPF JSON 名）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    // ===== 剪贴板页 =====
    #[serde(default = "default_max_items", alias = "MaxItems")]
    pub max_items: i64,
    #[serde(default = "default_max_image_items", alias = "MaxImageItems")]
    pub max_image_items: i64,
    /// 隐藏项：单图上限（WPF `MaxImageSizeBytes`）。
    #[serde(default = "default_image_bytes", alias = "MaxImageSizeBytes")]
    pub max_image_bytes: u64,
    #[serde(default = "default_hotkey")]
    pub hotkey: Hotkey,
    #[serde(default = "default_batch_hotkey")]
    pub batch_hotkey: Hotkey,
    #[serde(default = "default_theme", alias = "Theme")]
    pub theme: String,
    /// 弹窗窗口材质：Acrylic=亚克力 / Glass=液态玻璃（视觉层；Win32 仍走 legacy Accent）。
    #[serde(default = "default_ui_material")]
    pub ui_material: String,
    /// 列表布局：List=列表 / Tile=平铺。
    #[serde(default = "default_ui_layout")]
    pub ui_layout: String,
    /// 行密度：Compact / Standard / Relaxed。
    #[serde(default = "default_ui_density")]
    pub ui_density: String,
    /// 主题色（普通模式强调色），如 `#139493`。
    #[serde(default = "default_ui_accent")]
    pub ui_accent: String,
    #[serde(default = "default_caret", alias = "PopupPosition")]
    pub popup_position: String,
    #[serde(default = "default_true", alias = "HideOnSameAppClick")]
    pub hide_on_click_outside: bool,
    #[serde(default = "default_opacity", alias = "PopupOpacity")]
    pub popup_opacity: f64,
    #[serde(default = "default_preview_lines", alias = "PreviewMaxLines")]
    pub preview_max_lines: i64,
    /// WPF `PasteSimulationMode`；另保留 `paste_simulate` 总开关（Rust 扩展）。
    #[serde(default = "default_ctrlv", alias = "PasteSimulationMode")]
    pub paste_mode: String,
    #[serde(default = "default_true")]
    pub paste_simulate: bool,
    /// 用系统通知（WinRT Toast / 通知中心）。
    /// false = 全部走应用内提示条（跟随剪贴板所在屏）。
    /// 带进度的提示无论开关都走应用内（系统通知不支持实时进度）。
    #[serde(default = "default_true")]
    pub system_notify: bool,
    /// 资源管理器/桌面无输入焦点时，文本图片落成时间戳文件再粘（默认开）：
    /// 无输入焦点的 Explorer 文件视图/桌面 + 文本/图片内容 → `%TEMP%\clipx-paste\`
    /// 下按 `clipx-YYYYMMDD-HHMMSS` 落盘，再走 CF_HDROP 让 Explorer 原生复制
    /// （冲突框/Ctrl+Z 撤销都走系统）。密码库行永不落盘；框内有文本框聚焦
    /// （重命名/地址栏/搜索框）时保持普通粘贴。
    #[serde(default = "default_true")]
    pub paste_to_file_enabled: bool,
    #[serde(default = "default_ctrl", alias = "PanelModifierKey")]
    pub panel_key: String,
    #[serde(default = "default_page_up")]
    pub page_up: Hotkey,
    #[serde(default = "default_page_down")]
    pub page_down: Hotkey,
    #[serde(default = "default_popup_w", alias = "PopupPanelWidth")]
    pub popup_width: f64,
    #[serde(default = "default_popup_h", alias = "PopupPanelMaxHeight")]
    pub popup_max_height: f64,
    /// 用户拖边缘后锁定的窗口高度（0=按内容自适应）。对齐 WPF `PopupPanelHeight`。
    #[serde(default, alias = "PopupPanelHeight")]
    pub popup_height: f64,
    #[serde(default = "default_page_items", alias = "PopupPageItems")]
    pub popup_page_items: i64,
    #[serde(default = "default_true", alias = "RunAtStartup")]
    pub run_at_startup: bool,
    #[serde(default = "default_true", alias = "RunAsAdministrator")]
    pub run_as_admin: bool,
    #[serde(default = "default_true", alias = "CheckUpdatesOnStartup")]
    pub check_updates: bool,
    /// macOS 菜单栏图标显隐（默认显示）。关闭后只剩热键呼出；Windows 托盘不读此项。
    #[serde(default = "default_true")]
    pub show_menubar_icon: bool,
    /// 桌面悬浮球（可拖动，点击呼出剪贴板面板；默认关）。
    #[serde(default)]
    pub floating_ball_enabled: bool,
    /// 悬浮球上次拖动落点（Windows 物理像素左上角 / macOS AppKit 顶边左角）；None = 默认位置。
    #[serde(default)]
    pub floating_ball_x: Option<i32>,
    #[serde(default)]
    pub floating_ball_y: Option<i32>,
    /// 悬浮队列环尺寸档：Small / Medium / Large（对应设计 42 / 64 / 96 基准）。
    #[serde(default = "default_ball_size")]
    pub floating_ball_size: String,
    /// 环心显示内容预览（图片缩略图/文本摘要/域名/色块等）；默认关，只展示粘贴类型（图片/文本/扩展名等）。
    #[serde(default)]
    pub floating_ball_show_preview: bool,
    /// 自动更新：发现新版本即自动下载安装并重启（托盘菜单开关；默认关）。
    #[serde(default, alias = "AutoUpdate")]
    pub auto_update: bool,
    #[serde(default, alias = "ReplaceSystemWinV")]
    pub replace_win_v: bool,
    #[serde(default = "default_true", alias = "BatchPasteMergeText")]
    pub batch_merge_text: bool,
    #[serde(
        default = "default_true",
        alias = "BatchQueueAutoSwitchToNormalAfterQueueDone"
    )]
    pub batch_auto_off_when_empty: bool,
    /// 双击顶栏 FIFO/LIFO 分段「钉住」该模式：模式常驻（队列清空也不自动回普通），
    /// 队列浮窗常显（0 条也显示当前模式）。
    #[serde(default, alias = "BatchQueuePinned")]
    pub batch_pinned: bool,
    /// 队列 HUD：FIFO/LIFO 下在插入点右上角显示「剩余条数 + 下一条」小窗
    /// （与行内补全同槽位、互斥；面板可见时不显示）。
    #[serde(default = "default_true", alias = "BatchQueueHudEnabled")]
    pub queue_hud_enabled: bool,
    /// 浮窗跟随动画：行内补全卡片 / 队列 HUD 跟随插入点或选区移动时平滑滑动；
    /// 关则直接跳到新位置。默认开。
    #[serde(default = "default_true", alias = "FollowAnimEnabled")]
    pub follow_anim_enabled: bool,
    /// clipx 默认双击才粘贴（用户明确要求单击只选中）；WPF 默认是单击粘贴。
    #[serde(default = "default_true", alias = "PasteRequiresDoubleClick")]
    pub paste_double_click: bool,
    /// 双击判定阈值（毫秒，150~1000）：列表行双击粘贴与悬浮球双击粘贴共用。
    #[serde(default = "default_double_click_ms", alias = "DoubleClickIntervalMs")]
    pub double_click_ms: i64,
    /// 粘贴后把该条时间刷新到现在（列表置顶）。WPF `TouchCopiedTime` 始终开启；
    /// clipx 做成开关，默认开以对齐老版，关掉则粘贴不改历史顺序。
    #[serde(default = "default_true", alias = "PasteMovesToTop")]
    pub paste_touch_top: bool,
    #[serde(default, alias = "ClearHistoryOnExit")]
    pub clear_history_on_exit: bool,
    #[serde(default = "default_true", alias = "ImageOcrEnabled")]
    pub image_ocr_enabled: bool,
    /// OCR 引擎选择（OCR 拓展包方案）：auto=有包用包否则系统，media=只系统，rapid=只拓展包。
    /// 无 rapid feature 的构建上 rapid 回退为 media。切换引擎需重启（引擎在队列线程持有）。
    #[serde(default = "default_auto")]
    pub ocr_engine: String,
    /// 全文深搜：默认只扫 preview/拼音，开则扫 full_text/OCR。
    #[serde(default, alias = "DeepSearchEnabled")]
    pub deep_search: bool,
    /// 隐藏项：已提示的更新 tag（WPF `LastStartupUpdateNotifiedTag`）。
    #[serde(default, alias = "LastStartupUpdateNotifiedTag")]
    pub last_update_tag: Option<String>,
    /// 运行时批量模式（WPF `BatchPasteMode`；设置窗无控件，持久化用）。
    #[serde(default = "default_off", alias = "BatchPasteMode")]
    pub batch_mode: String,
    /// 快捷短语（WPF `QuickPastes`）。
    #[serde(default, alias = "QuickPastes")]
    pub phrases: Vec<QuickPaste>,

    // ===== 跳转页 =====
    #[serde(default = "default_fj_hotkey")]
    pub filejump_hotkey: Hotkey,
    #[serde(default, alias = "FileJumpPickerShowDelayMs")]
    pub filejump_show_delay_ms: u64,
    #[serde(default = "default_dialog", alias = "FileJumpPickerFollowMode")]
    pub filejump_follow_mode: String,
    #[serde(default = "default_true", alias = "FileJumpPickerOpenWhenDialogForeground")]
    pub filejump_auto_popup: bool,
    #[serde(default, alias = "FileJumpAutoOnFirstClick")]
    pub filejump_auto_jump: bool,
    #[serde(default = "default_true", alias = "FileJumpAutoSyncOnReturn")]
    pub filejump_auto_sync: bool,
    #[serde(default = "default_true", alias = "EnableShellNavigateInject")]
    pub filejump_shell_inject: bool,
    #[serde(default = "default_true", alias = "FileJumpPickerEverythingFolderSearch")]
    pub filejump_everything_search: bool,
    /// 全盘检索用的索引引擎：`Everything`（默认）或 `FindX`。
    ///
    /// 两者都是**外部索引服务**：Everything 走 `WM_COPYDATA`，FindX 走
    /// `\\.\pipe\findx2` 的 JSON 行协议（带拼音/高亮）。用户的 Everything
    /// 已装拼音插件时没必要上 FindX；反过来只装 FindX 的人也能选它。
    /// 两个都没跑时上层自动降级为内置目录递归（见 `filejump::deep_local_items`），
    /// 不需要用户改任何设置。
    #[serde(default = "default_engine")]
    pub filejump_search_engine: String,
    #[serde(default = "default_recent_max", alias = "RecentFolderMaxCount")]
    pub filejump_recent_max: usize,
    #[serde(default = "default_min1", alias = "RecentFolderAutoAddMinCount")]
    pub filejump_auto_add_min: i64,
    /// 收藏（WPF `FolderFavorites`；兼容旧纯路径形态）。
    #[serde(default, alias = "FolderFavorites")]
    pub filejump_favorites: Vec<FolderFavorite>,
    /// 最近（WPF `RecentFileDialogFolders`，新在前）。
    #[serde(default, alias = "RecentFileDialogFolders")]
    pub filejump_recent: Vec<String>,
    /// 上次文件夹（WPF `LastFileDialogFolder`，与 recent[0] 同步）。
    #[serde(default, alias = "LastFileDialogFolder")]
    pub filejump_last: String,
    /// 确认计数（WPF `FolderConfirmCounts`）。
    #[serde(default, alias = "FolderConfirmCounts")]
    pub filejump_confirm_counts: HashMap<String, i64>,
    /// 总开关（Rust 门控；关则 Ctrl+G 与自动弹出全停）。
    #[serde(default = "default_true")]
    pub filejump_enabled: bool,

    // ===== 实验页 =====
    #[serde(default = "default_true", alias = "ExplorerEverythingQuickFindEnabled")]
    pub explorer_everything_quickfind_enabled: bool,
    #[serde(default = "default_explorer", alias = "ExplorerQuickFindOpenMode")]
    pub explorer_quickfind_open_mode: String,
    /// 快速查找弹窗跟随：`Mouse`（默认，跟鼠标）或 `Explorer`（当前行为，贴资源管理器）。
    #[serde(default = "default_mouse", alias = "ExplorerQuickFindFollowMode")]
    pub explorer_quickfind_follow_mode: String,
    #[serde(
        default = "default_qf_max_results",
        alias = "ExplorerEverythingQuickFindMaxResults"
    )]
    pub explorer_everything_quickfind_max_results: u32,
    #[serde(default, alias = "KeyPassthroughEnabled")]
    pub passthrough_enabled: bool,
    #[serde(default = "default_caps", alias = "KeyPassthroughModifierMask")]
    pub passthrough_mask: u32,
    #[serde(default = "default_true", alias = "KeyPassthroughKeepPanelKeys")]
    pub passthrough_keep_panel_keys: bool,
    #[serde(default, alias = "KeyPassthroughRules")]
    pub passthrough_rules: Vec<PassthroughRule>,
    #[serde(default, alias = "ExclusionApps")]
    pub exclusion_apps: Vec<String>,
    /// 不记录：标题关键词（前台窗口标题大小写不敏感子串；多词空格/逗号分隔亦可）。
    #[serde(default)]
    pub ignore_title_keywords: Vec<String>,
    /// 不记录：内容关键词（仅文本/富文本；大小写不敏感子串）。
    #[serde(default)]
    pub ignore_content_keywords: Vec<String>,
    /// 历史保留天数（0 = 不限制；>0 则启动时清掉更早的条目）。
    #[serde(default)]
    pub retention_days: i64,
    // ===== 行内补全（Inline Suggest，实验性，默认关）=====
    #[serde(default)]
    pub inline_enabled: bool,
    #[serde(default = "default_inline_min")]
    pub inline_min_len: i64,
    /// 行内补全匹配模式：smart（默认：前缀优先 + 拼音/包含辅助）/
    /// prefix（仅原文前缀，少打扰）/ contains（原文+拼音包含，更积极）。
    #[serde(default = "default_inline_mode")]
    pub inline_match_mode: String,
    #[serde(default = "default_inline_max")]
    pub inline_max_items: i64,
    #[serde(default = "default_inline_blacklist")]
    pub inline_blacklist: Vec<String>,
    /// 终端/控制台里也启用行内补全（默认开；TUI 全屏程序里捣乱就关）。
    #[serde(default = "default_true")]
    pub inline_in_terminal: bool,
    // ===== 密码库只读填充（M2，实验性，默认关闭）=====
    /// 总开关（默认关）：关则热键/钥匙按钮/`bw ` 搜索/后台探活全停，
    /// 设置页只留配置入口。开后才会有任何 `bw` 进程被拉起。
    #[serde(default)]
    pub vault_enabled: bool,
    /// `bw` 可执行文件路径（默认裸名走 PATH；内建包就绪自动跟随）。
    /// 未检测到则 `bw ` 前缀只显示提示行。统一窗密码库组可改。
    #[serde(default = "default_bw")]
    pub vault_exe: String,
    /// 密码库服务地址（空 = 官方 `vault.bitwarden.com`；自建 Vaultwarden 填自己的 URL）。
    /// 只存地址，`bw config server` 实际写入走统一窗「应用服务器地址」按钮（显式动作，不自动碰 `bw` 配置）。
    #[serde(default)]
    pub vault_server: String,
    /// 密码库账号邮箱（登录用；主密码永不存，只进内存解锁）。
    #[serde(default)]
    pub vault_email: String,
    /// 记住此设备并允许 Windows Hello 快速解锁（默认关）。
    /// 开启后：解锁/Login 成功记一条 DPAPI 会话到 Data/vault_hello.bin；
    /// 弹窗搜 `bw ` 锁定时回车直接弹 Hello 确认框不输主密码。
    /// 关掉/登出即删文件。非 Windows 下该开关无效果。
    #[serde(default)]
    pub vault_hello_remember: bool,
    /// 全局自动填充热键（默认 Ctrl+Alt+L）：任意应用里按下即呼出 vault
    /// 快选（前台应用匹配置顶），回车执行用户名→Tab→密码序列。
    #[serde(default = "default_vault_hotkey")]
    pub vault_hotkey: Hotkey,
    /// 自动填充用逐字打出代替剪贴板（RDP/部分游戏剪贴板被劫持时开；默认关）。
    /// 开后序列走 SendInput Unicode（TOTP 续拷仍走剪贴板）。
    #[serde(default)]
    pub vault_type_mode: bool,
    /// 自动填充关联记忆：exe stem（小写无后缀）→ 上次该应用用的条目名。
    /// 热键呼出时预填 `bw <名>`，用户直接回车；换条目即覆盖。
    #[serde(default)]
    pub vault_assoc: HashMap<String, String>,
    /// 自定义匹配词（空格/逗号分隔）：命中前台标题、进程名、条目名、
    /// 条目 URI 任一即算强匹配（3 分）。解决特定页面总匹配不上的问题，
    /// 例如条目名是中文而页面标题是英文（或反之）时，填一次关键词即可。
    /// 示例：`mockplus 阿里云 RAM`。
    #[serde(default)]
    pub vault_match_words: String,
    /// 输入框内填充总开关（默认关）：打开后才会在任意应用的账号/密码框旁
    /// 出现钥匙按钮，并（按 `vault_fill_auto`）自动贴框弹出候选。
    /// 关着时行内探针完全停摆、不介入任何输入框，只用主窗检索（Ctrl+Alt+L）——
    /// 行内填充在各类站点上误报与错位偏多，默认不打扰输入。
    #[serde(default)]
    pub vault_inline: bool,
    /// 账号填充下拉窗（独立于剪贴板弹窗）：焦点落在账号/密码框时自动贴框
    /// 弹出候选（对标 Bitwarden 浏览器插件形态）。仅在 `vault_inline` 开启时有效；
    /// 关则只剩钥匙按钮手动入口。误弹在对应框点 Esc 即藏一次（会话级，不改设置）。
    #[serde(default = "default_true")]
    pub vault_fill_auto: bool,
    /// 主窗检索通道（`bw ` 前缀 + 热键大窗快选；默认开）。
    /// 关掉后 `bw ` 走普通文本检索、非输入框热键不再开大窗；
    /// 与「贴框自动弹出」（填充窗）、行内联想各自独立，可单独开关。
    #[serde(default = "default_true")]
    pub vault_search: bool,
    /// 密码库自动锁定（分钟；0=关闭，默认 10；normalize clamp 0..=1440）。
    /// 空闲达到该时长或系统锁屏/会话切换后自动 `bw lock` 并清缓存/关闭填充窗。
    #[serde(default = "default_vault_auto_lock_minutes")]
    pub vault_auto_lock_minutes: i64,

    // ===== 系统预览插件（默认关；设置页可启停）=====
    /// 注册为 Windows Shell 预览处理器（`IPreviewHandler`），接管资源管理器预览窗格。
    #[serde(default)]
    pub explorer_preview_handler_enabled: bool,
    /// 资源管理器选中文件按空格弹出 Quick Look 式预览浮窗。
    #[serde(default)]
    pub explorer_space_preview_enabled: bool,

    // ===== 界面语言与新手引导 =====
    /// 界面语言：`system`（默认，跟随系统）/ `zh-CN` / `zh-TW` / `en-US`。
    #[serde(default = "default_language")]
    pub language: String,
    /// 新手引导已完成到的应用版本号（空 = 从未走过；不等于当前版本 → 启动时展示升级引导）。
    #[serde(default)]
    pub onboarding_version: String,

    // ===== MCP 对外服务（默认关；仅本机回环 HTTP + stdio 只读工具）=====
    /// 是否启用本机 HTTP MCP 服务（`POST /mcp`，Streamable HTTP + Bearer 令牌）。
    #[serde(default)]
    pub mcp_enabled: bool,
    /// MCP HTTP 监听端口（仅绑定 127.0.0.1；1024–65535，默认 52888）。
    #[serde(default = "default_mcp_port")]
    pub mcp_port: u16,
    /// MCP 访问令牌（首次开启自动生成；仅写入客户端配置/复制片段，不在界面明文展示）。
    #[serde(default)]
    pub mcp_token: String,
}

fn default_mcp_port() -> u16 {
    crate::mcp::DEFAULT_PORT
}

fn default_language() -> String {
    "system".into()
}

fn default_bw() -> String {
    "bw".into()
}

fn default_vault_auto_lock_minutes() -> i64 {
    10
}

fn default_inline_min() -> i64 {
    3
}
fn default_inline_mode() -> String {
    "smart".into()
}
fn default_inline_max() -> i64 {
    5
}
fn default_inline_blacklist() -> Vec<String> {
    Vec::new()
}

fn default_image_bytes() -> u64 {
    15 * 1024 * 1024
}
fn default_theme() -> String {
    "System".into()
}
fn default_ui_material() -> String {
    "Acrylic".into()
}
fn default_ui_layout() -> String {
    "List".into()
}
fn default_ui_density() -> String {
    "Standard".into()
}
fn default_ui_accent() -> String {
    "#139493".into()
}

/// 解析 `#RRGGBB` / `RRGGBB`；非法回落到青绿品牌色。
pub fn parse_accent_hex(s: &str) -> u32 {
    let t = s.trim().trim_start_matches('#');
    if t.len() == 6 {
        if let Ok(v) = u32::from_str_radix(t, 16) {
            return v & 0x00FF_FFFF;
        }
    }
    0x139493
}
fn default_caret() -> String {
    "Caret".into()
}
fn default_ctrlv() -> String {
    "CtrlV".into()
}
fn default_ctrl() -> String {
    "Ctrl".into()
}
pub const DOUBLE_CLICK_MS_MIN: i64 = 150;
pub const DOUBLE_CLICK_MS_MAX: i64 = 1000;
pub const DEFAULT_DOUBLE_CLICK_MS: i64 = 500;
fn default_double_click_ms() -> i64 {
    DEFAULT_DOUBLE_CLICK_MS
}
fn default_off() -> String {
    "Off".into()
}
fn default_dialog() -> String {
    "Dialog".into()
}
fn default_explorer() -> String {
    "Explorer".into()
}
fn default_mouse() -> String {
    "Mouse".into()
}
/// 全盘检索引擎默认 Everything：装拼音插件即可覆盖中文场景，
/// 不必额外拉起 FindX 服务。
fn default_engine() -> String {
    "Everything".into()
}
/// 引擎可选项（设置页循环切换用）。
pub const SEARCH_ENGINES: &[&str] = &["Everything", "FindX"];
fn default_caps() -> u32 {
    MOD_CAPS
}
fn default_min1() -> i64 {
    1
}

impl Default for Settings {
    fn default() -> Self {
        serde_json::from_value(serde_json::Value::Object(Default::default()))
            .unwrap_or_else(|_| Self::fallback())
    }
}

impl Settings {
    fn fallback() -> Self {
        Self {
            max_items: default_max_items(),
            max_image_items: default_max_image_items(),
            max_image_bytes: default_image_bytes(),
            hotkey: default_hotkey(),
            batch_hotkey: default_batch_hotkey(),
            theme: default_theme(),
            ui_material: default_ui_material(),
            ui_layout: default_ui_layout(),
            ui_density: default_ui_density(),
            ui_accent: default_ui_accent(),
            popup_position: default_caret(),
            hide_on_click_outside: true,
            popup_opacity: default_opacity(),
            preview_max_lines: default_preview_lines(),
            paste_mode: default_ctrlv(),
            paste_simulate: true,
            paste_to_file_enabled: true,
            panel_key: default_ctrl(),
            page_up: default_page_up(),
            page_down: default_page_down(),
            popup_width: default_popup_w(),
            popup_max_height: default_popup_h(),
            popup_height: 0.0,
            popup_page_items: default_page_items(),
            run_at_startup: true,
            run_as_admin: true,
            check_updates: true,
            show_menubar_icon: true,
            floating_ball_enabled: false,
            floating_ball_x: None,
            floating_ball_y: None,
            floating_ball_size: default_ball_size(),
            floating_ball_show_preview: false,
            auto_update: false,
            system_notify: true,
            replace_win_v: false,
            batch_merge_text: true,
            batch_auto_off_when_empty: true,
            batch_pinned: false,
            queue_hud_enabled: true,
            follow_anim_enabled: true,
            paste_double_click: true,
            double_click_ms: default_double_click_ms(),
            paste_touch_top: true,
            clear_history_on_exit: false,
            image_ocr_enabled: true,
            ocr_engine: default_auto(),
            deep_search: false,
            last_update_tag: None,
            batch_mode: default_off(),
            phrases: Vec::new(),
            filejump_hotkey: default_fj_hotkey(),
            filejump_show_delay_ms: 0,
            filejump_follow_mode: default_dialog(),
            filejump_auto_popup: true,
            filejump_auto_jump: false,
            filejump_auto_sync: true,
            filejump_shell_inject: true,
            filejump_everything_search: true,
            filejump_search_engine: default_engine(),
            filejump_recent_max: default_recent_max(),
            filejump_auto_add_min: 1,
            filejump_favorites: Vec::new(),
            filejump_recent: Vec::new(),
            filejump_last: String::new(),
            filejump_confirm_counts: HashMap::new(),
            filejump_enabled: true,
            explorer_everything_quickfind_enabled: true,
            explorer_quickfind_open_mode: default_explorer(),
            explorer_quickfind_follow_mode: default_mouse(),
            explorer_everything_quickfind_max_results: default_qf_max_results(),
            passthrough_enabled: false,
            passthrough_mask: default_caps(),
            passthrough_keep_panel_keys: true,
            passthrough_rules: Vec::new(),
            exclusion_apps: Vec::new(),
            ignore_title_keywords: Vec::new(),
            ignore_content_keywords: Vec::new(),
            retention_days: 0,
            inline_enabled: false,
            inline_min_len: default_inline_min(),
            inline_match_mode: default_inline_mode(),
            inline_max_items: default_inline_max(),
            inline_blacklist: Vec::new(),
            inline_in_terminal: true,
            vault_enabled: false,
            vault_exe: default_bw(),
            vault_server: String::new(),
            vault_email: String::new(),
            vault_hello_remember: false,
            vault_hotkey: default_vault_hotkey(),
            vault_type_mode: false,
            vault_assoc: HashMap::new(),
            vault_match_words: String::new(),
            vault_inline: false,
            vault_fill_auto: true,
            vault_search: true,
            vault_auto_lock_minutes: default_vault_auto_lock_minutes(),
            explorer_preview_handler_enabled: false,
            explorer_space_preview_enabled: false,
            language: default_language(),
            onboarding_version: String::new(),
            mcp_enabled: false,
            mcp_port: default_mcp_port(),
            mcp_token: String::new(),
        }
    }

    /// 加载：缺字段补默认 → 旧字段迁移 → `normalize()`。
    pub fn load(path: &Path) -> Settings {
        // PowerShell Set-Content -Encoding UTF8 会写 BOM；serde_json 遇 BOM 直接失败，
        // 整份配置回落到 Default（热键变回 Ctrl+Backquote），表现为「改了热键不生效 / 呼不出」。
        let mut s: Settings = std::fs::read_to_string(path)
            .ok()
            .map(|t| t.trim_start_matches('\u{feff}').to_string())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        s.migrate_legacy();
        s.normalize();
        s
    }

    /// 旧 JSON 迁移（WPF `Load` 兼容语义）。
    fn migrate_legacy(&mut self) {
        // 旧纯路径收藏 current Settings 已由 untagged enum 兼容，无需动作。
        // LastFileDialogFolder 为空但 recent 非空 → 同步（WPF 反向迁移）。
        if self.filejump_last.is_empty() {
            if let Some(first) = self.filejump_recent.first().cloned() {
                self.filejump_last = first;
            }
        }
    }

    /// 双击判定阈值（毫秒），已按允许范围钳制。
    pub fn double_click_interval_ms(&self) -> u64 {
        self.double_click_ms
            .clamp(DOUBLE_CLICK_MS_MIN, DOUBLE_CLICK_MS_MAX) as u64
    }

    /// 非法值归一（WPF `Normalize` 语义；保存前也会调）。
    pub fn normalize(&mut self) {
        self.max_items = self.max_items.clamp(10, MAX_ITEMS_HARD_CAP);
        self.max_image_items = self.max_image_items.clamp(0, 5000);
        self.preview_max_lines = self.preview_max_lines.clamp(1, 10);
        self.popup_width = finite_or(self.popup_width, default_popup_w()).clamp(280.0, 1200.0);
        self.popup_max_height =
            finite_or(self.popup_max_height, default_popup_h()).clamp(200.0, 900.0);
        if self.popup_height > 0.0 {
            self.popup_height = finite_or(self.popup_height, 0.0).clamp(200.0, 900.0);
        }
        self.popup_page_items = self.popup_page_items.clamp(1, 50);
        self.double_click_ms = self.double_click_ms.clamp(DOUBLE_CLICK_MS_MIN, DOUBLE_CLICK_MS_MAX);
        self.popup_opacity = finite_or(self.popup_opacity, 1.0).clamp(0.4, 1.0);
        self.filejump_show_delay_ms = self.filejump_show_delay_ms.min(10_000);
        self.filejump_recent_max = self.filejump_recent_max.clamp(1, 10);
        self.filejump_auto_add_min = self.filejump_auto_add_min.clamp(1, 100);
        self.inline_min_len = self.inline_min_len.clamp(2, 8);
        if !["smart", "prefix", "contains"].contains(&self.inline_match_mode.as_str()) {
            self.inline_match_mode = default_inline_mode();
        }
        self.inline_max_items = self.inline_max_items.clamp(1, 20);
        // 排除应用旧配置可能含大小写/后缀/重复项：加载时统一归一到小写进程名。
        self.inline_blacklist = crate::inline::normalize_app_list_platform(&self.inline_blacklist);
        self.explorer_everything_quickfind_max_results =
            self.explorer_everything_quickfind_max_results.clamp(1, 2000);
        if !["System", "Dark", "Light"].contains(&self.theme.as_str()) {
            self.theme = default_theme();
        }
        if !["Acrylic", "Glass"].contains(&self.ui_material.as_str()) {
            self.ui_material = default_ui_material();
        }
        if !["List", "Tile"].contains(&self.ui_layout.as_str()) {
            self.ui_layout = default_ui_layout();
        }
        if !["Compact", "Standard", "Relaxed"].contains(&self.ui_density.as_str()) {
            self.ui_density = default_ui_density();
        }
        // 非法色值统一回写标准 `#RRGGBB`，避免脏配置反复污染 UI。
        let accent = parse_accent_hex(&self.ui_accent);
        self.ui_accent = format!("#{accent:06X}");
        if !["Caret", "Mouse"].contains(&self.popup_position.as_str()) {
            self.popup_position = default_caret();
        }
        // 界面语言：只认四个合法值，非法/旧值回「跟随系统」。
        if !["system", "zh-CN", "zh-TW", "en-US"].contains(&self.language.as_str()) {
            self.language = default_language();
        }
        if !["CtrlV", "ShiftInsert"].contains(&self.paste_mode.as_str()) {
            self.paste_mode = default_ctrlv();
        }
        if !["Ctrl", "Alt", "Win", "CapsLock"].contains(&self.panel_key.as_str()) {
            self.panel_key = default_ctrl();
        }
        if !["Off", "Fifo", "Lifo"].contains(&self.batch_mode.as_str()) {
            self.batch_mode = default_off();
        }
        // 钉住只对两种队列模式有意义：普通模式下钉住标志自动失效。
        if !matches!(self.batch_mode.as_str(), "Fifo" | "Lifo") {
            self.batch_pinned = false;
        }
        // OCR 引擎：非法值回自动（与 OcrEngineMode::parse 口径一致）。
        if !["auto", "media", "rapid"].contains(&self.ocr_engine.as_str()) {
            self.ocr_engine = default_auto();
        }
        if self.filejump_follow_mode != "Mouse" {
            self.filejump_follow_mode = default_dialog();
        }
        if !["Explorer", "DirectOpen"].contains(&self.explorer_quickfind_open_mode.as_str()) {
            self.explorer_quickfind_open_mode = default_explorer();
        }
        if !["Mouse", "Explorer"].contains(&self.explorer_quickfind_follow_mode.as_str()) {
            self.explorer_quickfind_follow_mode = default_mouse();
        }
        // 引擎：非法值（手改配置/旧版本写的空串）回 Everything。
        if !SEARCH_ENGINES.contains(&self.filejump_search_engine.as_str()) {
            self.filejump_search_engine = default_engine();
        }
        // recent 去空去重（大小写不敏感保序），last 与 recent[0] 同步。
        let mut seen = std::collections::HashSet::new();
        self.filejump_recent.retain(|p| {
            let t = p.trim();
            !t.is_empty() && seen.insert(t.to_lowercase())
        });
        self.filejump_recent.truncate(self.filejump_recent_max);
        if let Some(first) = self.filejump_recent.first().cloned() {
            self.filejump_last = first;
        }
        // 收藏去空。
        self.filejump_favorites
            .retain(|f| !f.path().trim().is_empty());
        self.exclusion_apps.retain(|a| !a.trim().is_empty());
        // 不记录名单：去空（大小写归一在使用侧做，保留原文供展示）。
        self.ignore_title_keywords.retain(|a| !a.trim().is_empty());
        self.ignore_content_keywords.retain(|a| !a.trim().is_empty());
        self.retention_days = self.retention_days.clamp(0, 3650);
        // 定时类：非负且封顶 24h；旧配置缺字段由 serde default 补 10。
        self.vault_auto_lock_minutes = self.vault_auto_lock_minutes.clamp(0, 1440);
        // MCP：端口越界（0/特权端口）回落默认；令牌去空白并限长（生成值为 32 位 hex）。
        if self.mcp_port < crate::mcp::MIN_PORT {
            self.mcp_port = default_mcp_port();
        }
        self.mcp_token = self.mcp_token.trim().chars().take(128).collect();
        // 上下翻页键相同 → 下翻回退默认（WPF 回退语义）。
        if self.page_up == self.page_down {
            self.page_down = default_page_down();
        }
    }

    /// 保存校验（WPF `Save_Click` 顺序；返回首个错误，空表通过）。
    /// 调用方展示全部错误并拒存。
    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if !(10..=MAX_ITEMS_HARD_CAP).contains(&self.max_items) {
            errs.push(format!("最大记录数须在 10~{MAX_ITEMS_HARD_CAP}"));
        }
        if !(0..=5000).contains(&self.max_image_items) {
            errs.push("最大图片条数须在 0~5000（0=不限制）".to_string());
        }
        if !(1..=10).contains(&self.preview_max_lines) {
            errs.push("预览行数须在 1~10".to_string());
        }
        if !(280.0..=1200.0).contains(&self.popup_width) {
            errs.push("面板宽度须在 280~1200".to_string());
        }
        if !(200.0..=900.0).contains(&self.popup_max_height) {
            errs.push("面板最大高度须在 200~900".to_string());
        }
        if !(1..=50).contains(&self.popup_page_items) {
            errs.push("每次翻页条数须在 1~50".to_string());
        }
        if !(DOUBLE_CLICK_MS_MIN..=DOUBLE_CLICK_MS_MAX).contains(&self.double_click_ms) {
            errs.push(format!(
                "双击间隔阈值须在 {DOUBLE_CLICK_MS_MIN}~{DOUBLE_CLICK_MS_MAX}"
            ));
        }
        if self.page_up == self.page_down {
            errs.push("向上/向下翻页快捷键不能完全相同".to_string());
        }
        if self.filejump_show_delay_ms > 10_000 {
            errs.push("跳转列表延时须在 0~10000".to_string());
        }
        if self.hotkey == self.filejump_hotkey {
            errs.push("呼出快捷键与跳转键不能相同".to_string());
        }
        if self.hotkey == self.batch_hotkey {
            errs.push("呼出快捷键与批量切换键不能相同".to_string());
        }
        if self.filejump_hotkey == self.batch_hotkey {
            errs.push("跳转键与批量切换键不能相同".to_string());
        }
        if !(1..=2000).contains(&self.explorer_everything_quickfind_max_results) {
            errs.push("筛选最大条数须在 1~2000".to_string());
        }
        if !(1..=10).contains(&(self.filejump_recent_max as i64)) {
            errs.push("常用路径最大数量须在 1~10".to_string());
        }
        if !(1..=100).contains(&self.filejump_auto_add_min) {
            errs.push("自动加入阈值须在 1~100".to_string());
        }
        if !(0..=3650).contains(&self.retention_days) {
            errs.push("历史保留天数须在 0~3650（0=不限制）".to_string());
        }
        if !(0..=1440).contains(&self.vault_auto_lock_minutes) {
            errs.push("密码库自动锁定须在 0~1440 分钟（0=关闭）".to_string());
        }
        if self.mcp_port < crate::mcp::MIN_PORT {
            errs.push("MCP 服务端口须在 1024~65535".to_string());
        }
        errs
    }
}

fn finite_or(v: f64, d: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        d
    }
}

pub fn load(path: &Path) -> Settings {
    Settings::load(path)
}

pub fn save(path: &Path, settings: &Settings) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut s = settings.clone();
    s.normalize();
    let json = serde_json::to_string_pretty(&s)?;
    std::fs::write(path, json)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_wpf() {
        let s = Settings::default();
        assert_eq!(s.max_items, 2000);
        assert_eq!(s.max_image_items, 150);
        assert_eq!(s.hotkey, Hotkey::new(MOD_CONTROL, 0xC0));
        assert_eq!(s.filejump_hotkey, Hotkey::new(MOD_CONTROL, 0x47));
        assert_eq!(s.batch_hotkey, Hotkey::new(MOD_ALT, 0xBF));
        assert_eq!(s.theme, "System");
        assert!(s.hide_on_click_outside);
        assert!(s.batch_merge_text);
        assert!(s.batch_auto_off_when_empty);
        assert!(!s.batch_pinned, "钉住默认关闭");
        assert!(s.paste_touch_top);
        assert_eq!(s.explorer_quickfind_follow_mode, "Mouse");
        assert_eq!(s.double_click_ms, DEFAULT_DOUBLE_CLICK_MS);
        assert_eq!(s.double_click_interval_ms(), 500);
    }

    #[test]
    fn normalize_clamps_and_sanitizes() {
        let mut s = Settings::default();
        s.max_items = 5;
        s.theme = "Neon".into();
        s.popup_opacity = 2.0;
        s.page_down = s.page_up;
        s.explorer_quickfind_follow_mode = "Bogus".into();
        s.double_click_ms = 10;
        s.normalize();
        assert_eq!(s.max_items, 10);
        assert_eq!(s.double_click_ms, 150);
        s.double_click_ms = 9999;
        s.normalize();
        assert_eq!(s.double_click_ms, 1000);
        assert_eq!(s.theme, "System");
        assert_eq!(s.popup_opacity, 1.0);
        assert_ne!(s.page_down, s.page_up);
        assert_eq!(s.explorer_quickfind_follow_mode, "Mouse");
    }

    #[test]
    fn mcp_defaults_clamp_and_legacy_compat() {
        let mut s = Settings::default();
        assert!(!s.mcp_enabled);
        assert_eq!(s.mcp_port, crate::mcp::DEFAULT_PORT);
        assert!(s.mcp_token.is_empty());
        // 旧版 settings.json 没有 MCP 字段 → 回落默认，不整份重置。
        let mut v = serde_json::to_value(&Settings::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("mcp_enabled");
        obj.remove("mcp_port");
        obj.remove("mcp_token");
        let legacy: Settings = serde_json::from_value(v).expect("旧配置必须兼容");
        assert!(!legacy.mcp_enabled);
        assert_eq!(legacy.mcp_port, 52888);
        assert!(legacy.mcp_token.is_empty());
        // 越界端口加载时回落默认；令牌去空白+限长。
        s.mcp_port = 80;
        s.mcp_token = format!("  {}  ", "a".repeat(200));
        s.normalize();
        assert_eq!(s.mcp_port, 52888);
        assert_eq!(s.mcp_token.len(), 128);
        s.mcp_port = 52999;
        assert!(s.validate().is_empty());
    }

    #[test]
    fn validate_catches_conflicts() {
        let mut s = Settings::default();
        s.filejump_hotkey = s.hotkey;
        let errs = s.validate();
        assert!(errs.iter().any(|e| e.contains("跳转键")));
        s.double_click_ms = 50;
        assert!(s
            .validate()
            .iter()
            .any(|e| e.contains("双击间隔阈值")));
    }

    #[test]
    fn legacy_favorites_migrate() {
        let v: Vec<FolderFavorite> =
            serde_json::from_str(r#"["C:\\a", {"phrase":"w","path":"C:\\b"}]"#).unwrap();
        assert_eq!(v[0].path(), "C:\\a");
        assert_eq!(v[1].phrase(), "w");
    }

    #[test]
    fn vault_auto_lock_defaults_clamps_and_legacy_compat() {
        let mut s = Settings::default();
        assert_eq!(s.vault_auto_lock_minutes, 10);
        // 旧版 settings.json 没有该字段：serde default 补 10，不能回落整份默认。
        let mut v = serde_json::to_value(Settings::default()).unwrap();
        v.as_object_mut().unwrap().remove("vault_auto_lock_minutes");
        let legacy: Settings = serde_json::from_value(v).expect("旧配置必须兼容");
        assert_eq!(legacy.vault_auto_lock_minutes, 10);
        s.vault_auto_lock_minutes = -5;
        s.normalize();
        assert_eq!(s.vault_auto_lock_minutes, 0);
        s.vault_auto_lock_minutes = 1441;
        assert!(s.validate().iter().any(|e| e.contains("自动锁定")));
        s.vault_auto_lock_minutes = 99999;
        s.normalize();
        assert_eq!(s.vault_auto_lock_minutes, 1440);
        assert!(!s.validate().iter().any(|e| e.contains("自动锁定")));
        s.vault_auto_lock_minutes = 15;
        assert!(!s.validate().iter().any(|e| e.contains("自动锁定")));
    }

    #[test]
    fn legacy_inline_ghost_fields_are_ignored() {
        // v0.14 及更早的 settings.json 可能带已删除的 ghost 偏移字段：
        // serde 忽略未知字段，不能让整份配置回落默认值。
        let mut v = serde_json::to_value(Settings::default()).unwrap();
        v["inline_ghost_dx"] = serde_json::json!(12);
        v["inline_ghost_dy"] = serde_json::json!(-8);
        v["inline_ghost_offsets"] = serde_json::json!({"chrome": [1, 2]});
        v["inline_enabled"] = serde_json::json!(true);
        let s: Settings = serde_json::from_value(v).expect("旧字段必须兼容");
        assert!(s.inline_enabled);
        assert_eq!(s.inline_min_len, default_inline_min());
    }

    #[test]
    fn normalize_inline_blacklist() {
        let mut s = Settings::default();
        s.inline_blacklist = vec!["WeChat.exe".into(), "  ".into(), "wechat".into(), "Code".into()];
        s.inline_match_mode = "Bogus".into();
        s.normalize();
        assert_eq!(s.inline_blacklist, vec!["wechat", "code"]);
        assert_eq!(s.inline_match_mode, "smart");
    }

    #[test]
    fn hotkey_display_names() {
        assert_eq!(Hotkey::new(MOD_CONTROL, 0xC0).display(), "Ctrl+`");
        assert_eq!(Hotkey::new(MOD_ALT, 0xBF).display(), "Alt+/");
        assert_eq!(Hotkey::new(MOD_CONTROL, 0xBD).display(), "Ctrl+-");
    }
}
