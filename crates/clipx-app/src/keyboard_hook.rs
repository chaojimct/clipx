//! WPF 版对齐：弹窗不取焦点，键盘输入经 WH_KEYBOARD_LL 低级钩子拦截。
//! 弹窗可见期间吞掉普通按键（防止漏给前台应用），翻译后转发给逻辑线程；
//! 修饰键组合（Ctrl/Alt/Win）放行，保证热键与系统快捷键可用。
//!
//! 快速查找（M4）：弹窗隐藏时，Explorer/桌面上下文中的普通字符键触发
//! Everything 快速查找会话；会话期间全面接管键盘（对齐 WPF
//! ExplorerQuickFindController 的钩子快路径，仅 Win32 调用，<1ms）。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub enum KeyEvt {
    Char(char),
    Digit(u8),
    Up,
    Down,
    Enter,
    Esc,
    Backspace,
    Delete,
    Home,
    End,
    PgUp,
    PgDn,
    /// Space：切换选中条目预览（对齐 WPF 版），不作为搜索字符
    Space,
    /// Ctrl+Space：切换预览（**不受搜索态限制**，解决"搜了就没法预览"）
    PreviewToggle,
    /// Ctrl+P：切换选中条目置顶/收藏
    PinToggle,
    /// Menu 键（VK_APPS）：打开选中条目的上下文菜单
    Menu,
    /// 设置窗口热键录制：原始虚键码 + 按下瞬间的修饰键快照
    ///（Esc=0x1B 由逻辑层判取消；逻辑层不再现读 GetAsyncKeyState，避免快按快松读到空）
    RecordVk(u32, u32),
    /// 面板主键+数字（m+N，WPF DisplayIndex 快贴）
    QuickNum(u8),
    /// 面板主键+Tab（WPF 快捷短语过滤开关）
    QuickTab,
    /// 批量队列：目标应用 Ctrl+V / Shift+Insert 松键后推进队首
    BatchAdvance,
    /// Ctrl+Shift+V：把当前队列一次性按顺序拼成多行粘贴
    PasteQueueAll,
    /// Shift+↑ / Shift+↓：扩选
    ShiftUp,
    ShiftDown,
    /// ← / →：列表翻页（对齐 WPF ScrollPage，不是上下移动）
    Left,
    Right,
    /// Tab：循环类型筛选
    Tab,
    /// Ctrl+Enter：多选连贴（文本之间加换行）
    CtrlEnter,
    /// Ctrl+C：复制图上 OCR 选区（逻辑层按焦点/选区决策；钩子只上报不吞键，
    /// Slint 原生复制继续生效）
    CtrlC,
    /// Shift+Enter：粘贴 OCR 文字
    ShiftEnter,
    /// 单击 Alt 松开：开右键菜单；批量模式下一次贴完队列
    AltTap,
    /// 钩子拦截 Win+V（并注入 Win KeyUp，避免闪开始菜单）
    WinV,
    /// 面板可见时命中呼出热键：隐藏（勿把主键打进搜索）
    Toggle,
    /// 连打轮选（issue #5）：面板可见 + 呼出热键修饰键自上次按下后没松过，
    /// 重复热键 = 选中下一条（循环），不隐藏；随后松开修饰键即粘贴当前条
    CycleNext,
    /// 连打轮选中修饰键松开：逻辑层粘贴当前选中并关窗（非轮选会话中到达则忽略）
    CycleRelease,
    /// 面板可见时命中 FileJump 热键
    FileJumpHotkey,
    /// 面板可见时命中批量模式热键
    BatchHotkey,
    /// 面板隐藏时命中 Vault 自动填充热键（逻辑层开 vault 快选）
    VaultHotkey,
    /// 面板可见时 Alt+1/2/3：vault 行分字段填充（1=用户名 2=密码 3=TOTP；
    /// 逻辑层非 vault 行直接忽略，不吞他用）。
    VaultField(u8),
    /// 面板可见时 Alt+回车：vault 行显式全填（账号→Tab→密码→TOTP续拷），
    /// 与快捷呼出的武装序列同一条通道。Enter 语义不再只由打开路径决定，
    /// 底栏常显当前口径。
    VaultAuto,
    // ===== 快速查找会话事件（M4，仅 Explorer 上下文）=====
    /// 字符键触发新会话（hook 侧已置位会话；逻辑线程做文件夹解析）
    QfStart {
        frame: isize,
        desktop: bool,
        ch: char,
    },
    /// 会话结束（前台离开/焦点入编辑框/修饰键组合），按键放行
    QfEnd,
    QfChar(char),
    QfEnter,
    QfEsc,
    QfBackspace,
    QfUp,
    QfDown,
    /// ←→/PgUp/PgDn 翻页（方向 ±1）
    QfPage(i32),
    QfHome,
    QfEndKey,
    /// Ctrl+1..9 快选
    QfQuickSelect(u8),
    // ===== 行内补全（Inline Suggest，实验性）=====
    /// 任意应用键入的可补全字符（钩子只观察不吞，逻辑层维护 buffer）
    InlineChar(char),
    /// 退格（缩 buffer）
    InlineBackspace,
    /// 上/下导航（仅小窗可见时吞键）
    InlineNav(i32),
    /// Tab 补全选中（回车永不补全：聊天框回车=发送、IME 回车=确认候选，都不能吞）
    InlineAccept,
    /// 列表展开时按回车：选中粘贴（收起态回车仍放行，见钩子注释）。
    InlineEnter,
    /// Esc 关闭小窗（被吞掉的那个；回车走下面的 InlineDismiss，不吞）
    InlineEsc,
    /// 回车：永远原生放行，只顺手关窗清 buffer
    InlineDismiss,
    /// 焦点/应用切换、鼠标点击、修饰组合：清空 buffer 关窗
    InlineReset,
    /// ghost 状态下按 ↓：展开候选列表
    InlineExpand,
    // ===== 账号填充下拉窗（独立于主弹窗）=====
    /// 上/下导航（仅下拉窗可见时吞键）
    FillNav(i32),
    /// 回车填充选中（吞键：防表单提前提交；与行内 InlineDismiss 语义相反，
    /// 下拉窗的 Enter 就是填充确认键）。
    FillPick,
    /// Esc 关闭下拉窗（吞键；焦点本来就在输入框，无需恢复）。
    FillEsc,
    /// 下拉窗可见时键入的字符（钩子只观察不吞，逻辑层维护过滤串；
    /// 与 InlineChar 同纪律：键照常进输入框）。
    FillChar(char),
    /// 下拉窗可见时退格（只观察不吞，缩过滤串）
    FillBackspace,
    /// 焦点/应用切换、鼠标点击、主窗出现：关下拉窗清过滤
    FillReset,
}

impl KeyEvt {
    pub fn is_qf(&self) -> bool {
        matches!(
            self,
            Self::QfStart { .. }
                | Self::QfEnd
                | Self::QfChar(_)
                | Self::QfEnter
                | Self::QfEsc
                | Self::QfBackspace
                | Self::QfUp
                | Self::QfDown
                | Self::QfPage(_)
                | Self::QfHome
                | Self::QfEndKey
                | Self::QfQuickSelect(_)
        )
    }

    pub fn is_inline(&self) -> bool {
        matches!(
            self,
            Self::InlineChar(_)
                | Self::InlineBackspace
                | Self::InlineNav(_)
                | Self::InlineAccept
                | Self::InlineEnter
                | Self::InlineEsc
                | Self::InlineDismiss
                | Self::InlineReset
                | Self::InlineExpand
        )
    }

    /// 填充下拉窗事件归类（与 is_qf/is_inline 同款；路由守卫用）。
    #[allow(dead_code)]
    pub fn is_fill(&self) -> bool {        matches!(
            self,
            Self::FillNav(_)
                | Self::FillPick
                | Self::FillEsc
                | Self::FillChar(_)
                | Self::FillBackspace
                | Self::FillReset
        )
    }
}

static VISIBLE: AtomicBool = AtomicBool::new(false);
/// 弹窗本次可见的起始时刻（毫秒，UNIX 纪元；`set_visible(true)` 时写入）。
/// 钩子据此判定"呼出后又点回外部"：见 `clicked_outside_after_show`。
static VISIBLE_AT_MS: AtomicU64 = AtomicU64::new(0);

/// 单调毫秒时间戳（UNIX 纪元；跨平台，无 windows 依赖，钩子/鼠标两边对账用）。
fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
/// 行内小窗可见（导航/补全键需吞；普通字符只观察不吞）
static INLINE_VISIBLE: AtomicBool = AtomicBool::new(false);
/// ghost 浮层是否可见（逻辑线程写，钩子读：↓ 展开列表用）。
static INLINE_GHOST: AtomicBool = AtomicBool::new(false);
/// 收起态是否真的有可补全的前缀命中（只有这时 Tab 才该吞键补全）。
/// 拼音/子串命中只给「↓N」计数，不提供补全，Tab 必须放行给应用。
static INLINE_ACCEPTABLE: AtomicBool = AtomicBool::new(false);
/// 账号填充下拉窗可见（导航/回车/Esc 需吞；普通字符只观察不吞——键照常进
/// 输入框，逻辑层只镜像一份做过滤）
static FILL_VISIBLE: AtomicBool = AtomicBool::new(false);
/// 行内补全总开关（设置页实验项，默认关）
static INLINE_ENABLED: AtomicBool = AtomicBool::new(false);
/// 行内补全是否在终端/控制台里也生效（默认开，可关）。
static INLINE_IN_TERMINAL: AtomicBool = AtomicBool::new(true);

/// 热键录制槽（设置窗口用）：-1=关闭，否则为槽位 id；
/// 开启时所有按键被吞并以 RecordVk 上报，由逻辑层组修饰键。
static RECORDING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// 批量队列非空且弹窗隐藏时，监听目标应用的粘贴键松键。
static BATCH_WATCH: AtomicBool = AtomicBool::new(false);

/// 弹窗内自定义翻页热键（WPF PanelPageScrollUp/Down，默认 Ctrl+- / Ctrl+=）。
static PAGE_UP_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0002);
static PAGE_UP_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xBD);
static PAGE_DN_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0002);
static PAGE_DN_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xBB);

/// 替换系统 Win+V：钩子拦截并注入 Win KeyUp。
static REPLACE_WIN_V: AtomicBool = AtomicBool::new(false);
static WIN_V_INTERCEPTED: AtomicBool = AtomicBool::new(false);
/// 弹窗钉住或点外不关时，Explorer 前台按键放行。
#[allow(dead_code)]
static EXPLORER_PASSTHROUGH: AtomicBool = AtomicBool::new(false);
/// FileJump Picker 可见：默认吞键进过滤；用户点击对话框输入框后放行。
static FJ_PICKER: AtomicBool = AtomicBool::new(false);
/// 密码库登录/解锁弹窗可见：它是独立顶层窗、有真正的 GPUI 输入框。
///
/// 主弹窗此时仍在背后（截图里可见），但**不能再吃键**——否则输入主密码的
/// 每个字符都被 translate 成 KeyEvt::Char 写进搜索框（2026-12-11 现场）。
/// 弹窗开着时键盘全部放行给系统/GPUI，主弹窗的键路由暂停。
static VAULT_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);
static FJ_DIALOG: AtomicIsize = AtomicIsize::new(0);
static FJ_TYPE_PASSTHROUGH: AtomicBool = AtomicBool::new(false);

/// 钩子自己记账的 Shift/Ctrl：不信 GetAsyncKeyState / Slint modifiers（热键呼出后会粘住）。
static SHIFT_HELD: AtomicBool = AtomicBool::new(false);
static CTRL_HELD: AtomicBool = AtomicBool::new(false);
/// Alt/Win 同样自记账：面板可见时 Alt 的 keydown 会被钩子吞掉（handle_alt_down），
/// 被吞的事件不进系统输入队列 → GetAsyncKeyState 状态不更新 → 后续键读到"Alt 未按"，
/// 呼出热键 Alt+` 匹配失败、` 落进搜索框（实测 bug）。
static ALT_HELD: AtomicBool = AtomicBool::new(false);
/// 会话内「可见后重新按下过 Alt」：Alt+点击入队的唯一有效来源。
///
/// 呼出热键就是 Alt+`：即使记账位被清干净，只要系统侧 keyup 丢过一次，
/// 旧会话的 Alt 按下仍可能残留在记账/物理态里 —— 那是「呼出修饰键」，
/// 不是用户想入队的 Alt。每次 show 清零，只有可见期间新按下的 Alt 才置位。
static ALT_CLICK_OK: AtomicBool = AtomicBool::new(false);
static WIN_HELD: AtomicBool = AtomicBool::new(false);
/// 呼出时若修饰键仍按着，必须先松开再按下，鼠标多选才生效。
static SHIFT_CLICK_OK: AtomicBool = AtomicBool::new(true);
static CTRL_CLICK_OK: AtomicBool = AtomicBool::new(true);
/// 呼出热键的修饰键：在收到对应 keyup 前忽略其物理态。
/// Alt+` / Ctrl+` 呼出后手指还按着修饰键时，GetAsyncKeyState 仍报 down，
/// ctrl_or_alt_or_win_down 恒真 → translate 全 None → 可见分支又不吞 → 键穿透前台。
static IGNORE_PHYS_MOD: AtomicU32 = AtomicU32::new(0);

pub fn arm_click_modifiers() {
    SHIFT_CLICK_OK.store(!SHIFT_HELD.load(Ordering::SeqCst), Ordering::SeqCst);
    CTRL_CLICK_OK.store(!CTRL_HELD.load(Ordering::SeqCst), Ordering::SeqCst);
    // 呼出会话开始：只认「可见后新按下」的 Alt 作为入队修饰键。
    ALT_CLICK_OK.store(false, Ordering::SeqCst);
}

pub fn click_shift() -> bool {
    SHIFT_HELD.load(Ordering::SeqCst) && SHIFT_CLICK_OK.load(Ordering::SeqCst)
}

pub fn click_ctrl() -> bool {
    CTRL_HELD.load(Ordering::SeqCst) && CTRL_CLICK_OK.load(Ordering::SeqCst)
}

/// Alt 是否处于按下（只读自记账位；鼠标点击时判断 Alt+点击入队）。
pub fn alt_down() -> bool {
    ALT_HELD.load(Ordering::SeqCst)
}

/// Alt+点击入队是否成立：**按住 Alt** 且 **本次可见会话里新按下过 Alt**。
///
/// 后者排除「呼出热键的 Alt」残留（Alt+` 呼出后即使 keyup 被丢，
/// 调用方也不会把每一次普通点击误判成入队）。
pub fn alt_click_active() -> bool {
    ALT_HELD.load(Ordering::SeqCst) && ALT_CLICK_OK.load(Ordering::SeqCst)
}

/// 诊断用：Alt 的**物理**按下态（GetAsyncKeyState）。
/// 弹窗可见时 Alt↓ 可能被钩子吞掉，物理态不一定可靠；只用于日志对照。
#[cfg(windows)]
pub fn alt_physically_down() -> bool {
    platform::alt_physically_down()
}

#[cfg(not(windows))]
pub fn alt_physically_down() -> bool {
    false
}

fn note_modifier(vk: u32, down: bool, injected: bool) {
    // 忽略位武装期间，补发的 keydown 不能再把记账位卡死。
    // 合成 keyup（release_hotkey_modifiers 的 SendInput）也不能清掉忽略位，
    // 否则它一清，紧随的真实 keydown 就把 Alt 卡在按下，后面的字全部失效。
    let ignore = IGNORE_PHYS_MOD.load(Ordering::SeqCst);
    match vk {
        0x10 | 0xA0 | 0xA1 => {
            if down {
                if ignore & crate::settings::MOD_SHIFT == 0 {
                    SHIFT_HELD.store(true, Ordering::SeqCst);
                }
            } else {
                SHIFT_HELD.store(false, Ordering::SeqCst);
                SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
                if !injected {
                    IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_SHIFT, Ordering::SeqCst);
                }
            }
        }
        0x11 | 0xA2 | 0xA3 => {
            if down {
                if ignore & crate::settings::MOD_CONTROL == 0 {
                    CTRL_HELD.store(true, Ordering::SeqCst);
                }
            } else {
                CTRL_HELD.store(false, Ordering::SeqCst);
                CTRL_CLICK_OK.store(true, Ordering::SeqCst);
                if !injected {
                    IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_CONTROL, Ordering::SeqCst);
                }
            }
        }
        0x12 | 0xA4 | 0xA5 => {
            if down {
                if ignore & crate::settings::MOD_ALT == 0 {
                    ALT_HELD.store(true, Ordering::SeqCst);
                    // 只有弹窗可见期间新按下的 Alt 才算点击修饰键；
                    // 呼出热键那次 Alt↓ 发生在隐藏态，不能污染本次会话。
                    if !injected && VISIBLE.load(Ordering::SeqCst) {
                        ALT_CLICK_OK.store(true, Ordering::SeqCst);
                    }
                }
            } else {
                ALT_HELD.store(false, Ordering::SeqCst);
                ALT_CLICK_OK.store(false, Ordering::SeqCst);
                if !injected {
                    IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_ALT, Ordering::SeqCst);
                }
            }
        }
        0x5B | 0x5C => {
            if down {
                if ignore & crate::settings::MOD_WIN == 0 {
                    WIN_HELD.store(true, Ordering::SeqCst);
                }
            } else {
                WIN_HELD.store(false, Ordering::SeqCst);
                if !injected {
                    IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_WIN, Ordering::SeqCst);
                }
            }
        }
        _ => {}
    }
}
/// 呼出后：在热键修饰键真正抬起前，忽略它们的物理按下态。
pub fn ignore_clip_mods_until_release() {
    let mods = CLIP_MOD.load(Ordering::SeqCst);
    IGNORE_PHYS_MOD.store(mods, Ordering::SeqCst);
}

fn release_ignored_latches() {
    let ignore = IGNORE_PHYS_MOD.load(Ordering::SeqCst);
    if ignore & crate::settings::MOD_CONTROL != 0 {
        CTRL_HELD.store(false, Ordering::SeqCst);
        CTRL_CLICK_OK.store(true, Ordering::SeqCst);
    }
    if ignore & crate::settings::MOD_ALT != 0 {
        ALT_HELD.store(false, Ordering::SeqCst);
        ALT_CLICK_OK.store(false, Ordering::SeqCst);
    }
    if ignore & crate::settings::MOD_SHIFT != 0 {
        SHIFT_HELD.store(false, Ordering::SeqCst);
        SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
    }
    if ignore & crate::settings::MOD_WIN != 0 {
        WIN_HELD.store(false, Ordering::SeqCst);
    }
}

fn clear_all_mod_latches() {
    CTRL_HELD.store(false, Ordering::SeqCst);
    ALT_HELD.store(false, Ordering::SeqCst);
    ALT_CLICK_OK.store(false, Ordering::SeqCst);
    SHIFT_HELD.store(false, Ordering::SeqCst);
    WIN_HELD.store(false, Ordering::SeqCst);
    CTRL_CLICK_OK.store(true, Ordering::SeqCst);
    SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
}

/// 弹窗标成可见之前调用。先武装忽略位、清掉呼出修饰键的记账，
/// 再让钩子看到「可见」。顺序反了的话，Alt 自动重复会在忽略位立住之前被当成
/// 菜单单击吞掉，随后的 keyup 也一起被吞：系统侧 Alt 一直按着。
/// 第一次呼出这段窗口很短，赶上了；第二次呼出常常撞上，表现就是打字全部穿透、
/// 双击只关窗不粘贴（模拟的 Ctrl+V 变成了 Alt+Ctrl+V）。
pub fn arm_show_modifiers() {
    ignore_clip_mods_until_release();
    release_ignored_latches();
    clear_alt_tap_state();
}

/// 物理态与记账位合并后，去掉仍在忽略窗口里的修饰键。
pub fn masked_mods(ignore: u32, phys: u32, latch: u32) -> u32 {
    (phys | latch) & !ignore
}

/// 系统认为按着、记账认为松着，才补一次 keyup。
/// 忽略窗口里的呼出修饰键不能补：手指还按着，补抬起会让系统再补一发 keydown。
/// 第二次呼出往往比这发补键更快松手，补键落在真正的 keyup 之后，
/// 记账位就停在按下，后面的字全部被当成组合键丢掉，要再按一次 Alt 才恢复。
pub fn should_inject_stuck_modifier(ignore: u32, bit: u32, phys_down: bool, latch: bool) -> bool {
    phys_down && !latch && ignore & bit == 0
}

/// 批量推进的触发键本身（不含修饰键）：V / Insert。
fn is_paste_key(vk: u32) -> bool {
    vk == 0x56 || vk == 0x2D
}

/// 该键**按下**时是否应武装一次批量推进：Ctrl+V（无 Alt）或 Shift+Insert（无 Ctrl，
/// 避免和 Ctrl+Shift+Insert 冲突）。
///
/// 为什么必须放在 KEYDOWN 判：旧实现在 KEYUP 时现读修饰键。用户把 Ctrl 比 V 先松开
/// （连着快按时很常见，两次松键的先后由硬件顺序决定）→ 那一瞬间读到「Ctrl 未按」→
/// 这一次推进被丢掉：队列不动、剪贴板还是上一条，用户看到的就是「批量粘贴时好时坏」。
/// 改成按下时武装、松开时只看武装位，松键顺序就无关了。
fn paste_advance_arms(vk: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
    match vk {
        0x56 => ctrl && !alt,
        0x2D => shift && !ctrl,
        _ => false,
    }
}

pub fn set_replace_win_v(v: bool) {
    REPLACE_WIN_V.store(v, Ordering::SeqCst);
    if !v {
        WIN_V_INTERCEPTED.store(false, Ordering::SeqCst);
    }
}

#[allow(dead_code)]
pub fn set_explorer_passthrough(v: bool) {
    EXPLORER_PASSTHROUGH.store(v, Ordering::SeqCst);
}

pub fn set_vault_dialog_open(v: bool) {
    VAULT_DIALOG_OPEN.store(v, Ordering::SeqCst);
}

pub fn set_fj_picker(v: bool) {
    FJ_PICKER.store(v, Ordering::SeqCst);
    if v {
        FJ_TYPE_PASSTHROUGH.store(false, Ordering::SeqCst);
    }
}

pub fn set_fj_dialog(hwnd: isize) {
    FJ_DIALOG.store(hwnd, Ordering::SeqCst);
}

/// 鼠标按下：点 Picker 恢复过滤；点对话框文件名/编辑框则放行键入。
pub fn fj_note_click(inside_picker: bool) {
    if !FJ_PICKER.load(Ordering::SeqCst) {
        return;
    }
    // 显式双向赋值：旧实现只在"命中编辑框"时置 true、别处不置位，
    // 于是点过一次文件名框后 passthrough 会一直留着 → 再点回列表打字
    // 全被放行给对话框，用户看到的就是"列表里按键不搜索"。
    #[cfg(windows)]
    {
        let d = FJ_DIALOG.load(Ordering::SeqCst);
        let pass = !inside_picker && d != 0 && crate::explorer_shell::cursor_hits_dialog_edit(d);
        FJ_TYPE_PASSTHROUGH.store(pass, Ordering::SeqCst);
        crate::filejump::fj_log(&format!(
            "click: inside_picker={inside_picker} type_pass={pass}"
        ));
    }
    #[cfg(not(windows))]
    {
        let _ = inside_picker;
        FJ_TYPE_PASSTHROUGH.store(false, Ordering::SeqCst);
    }
}

pub fn set_batch_watch(v: bool) {
    BATCH_WATCH.store(v, Ordering::SeqCst);
}

pub fn set_inline_enabled(v: bool) {
    INLINE_ENABLED.store(v, Ordering::SeqCst);
    if !v {
        INLINE_VISIBLE.store(false, Ordering::SeqCst);
    }
}

/// 行内补全是否在终端/控制台里也生效（默认开；TUI 全屏程序里觉得捣乱就关）。
pub fn set_inline_in_terminal(v: bool) {
    INLINE_IN_TERMINAL.store(v, Ordering::SeqCst);
}

pub fn set_inline_ghost(v: bool) {
    INLINE_GHOST.store(v, Ordering::SeqCst);
    if !v {
        INLINE_ACCEPTABLE.store(false, Ordering::SeqCst);
    }
}

/// 收起态是否有可补全的前缀命中（Tab 是否该吞）。
pub fn set_inline_acceptable(v: bool) {
    INLINE_ACCEPTABLE.store(v, Ordering::SeqCst);
}

pub fn set_inline_visible(v: bool) {
    INLINE_VISIBLE.store(v, Ordering::SeqCst);
}

/// 账号填充下拉窗显隐（逻辑层 show/hide 时同步；钩子据此决定吞键策略）。
pub fn set_fill_visible(v: bool) {
    FILL_VISIBLE.store(v, Ordering::SeqCst);
}

#[allow(dead_code)]
pub fn is_fill_visible() -> bool {
    FILL_VISIBLE.load(Ordering::SeqCst)
}

#[allow(dead_code)]
pub fn is_inline_visible() -> bool {
    INLINE_VISIBLE.load(Ordering::SeqCst)
}

pub fn set_page_hotkeys(up: crate::settings::Hotkey, down: crate::settings::Hotkey) {
    PAGE_UP_MOD.store(up.modifiers, Ordering::SeqCst);
    PAGE_UP_VK.store(up.key, Ordering::SeqCst);
    PAGE_DN_MOD.store(down.modifiers, Ordering::SeqCst);
    PAGE_DN_VK.store(down.key, Ordering::SeqCst);
}

static CLIP_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0002);
static CLIP_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xC0);
/// 呼出键是否还按着。键盘自动重复不算新的一次热键，
/// 否则按住 Alt+` 不放，刚打开的弹窗会被下一下重复立刻关掉。
static CLIP_VK_DOWN: AtomicBool = AtomicBool::new(false);
/// 连打轮选（issue #5，Ditto 式“按住修饰键连打热键轮选、松手粘贴”）：
/// 呼出热键的修饰键自上次热键按下/呼出后是否松开过。
/// true（初值/隐藏后复位）= 松开过 → 下一次热键走正常 Toggle（隐藏）；
/// false = 一直按着 → 轮选下一条（`KeyEvt::CycleNext`），不隐藏。
/// 会话态，随显隐切换清零（#15 教训：armed 类状态绝不跨会话）。
static CYCLE_MOD_RELEASED: AtomicBool = AtomicBool::new(true);
/// 已至少轮过一次：修饰键松开即上报 `KeyEvt::CycleRelease`（松手粘贴），随后自清。
static CYCLE_ARMED: AtomicBool = AtomicBool::new(false);
/// 当前轮选会话的组合修饰位：热键路径 = CLIP_MOD；Win+V 路径 = MOD_WIN。
/// 松手判定只认这个（不是 CLIP_MOD）：Win+V 轮选中 V 的 keyup 若按 CLIP_MOD（如
/// Alt+`）判会误判"组合已破"而提前粘贴——组合是谁就按谁判。
/// 会话态：置 armed 时同步写入，显隐切换复位为 0（armed=false 时不读）。
static CYCLE_COMBO_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 呼出热键组合是否已破（修饰键松开）：纯函数，单测覆盖。
/// 无修饰热键（clip_mod == 0）永远判“未破”之外——它没有可松的修饰键，
/// 轮选/松手粘贴都不适用，调用方一律走正常 Toggle（见 translate）。
pub fn clip_combo_broken(clip_mod: u32, mods: u32) -> bool {
    clip_mod != 0 && (mods & clip_mod) != clip_mod
}

/// 虚键 → 修饰位（与 `note_modifier` 同映射；非修饰返回 0）。
/// 抬起判定用：被抬起的键本身就是组合成员 → 组合必破，不必问键态
/// （LL 钩子回调里 `GetAsyncKeyState` 可能仍报旧值，物理键态不可信）。
pub fn mod_bit_for_vk(vk: u32) -> u32 {
    use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
    match vk {
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x11 | 0xA2 | 0xA3 => MOD_CONTROL,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

/// 轮选松手判定（纯函数，单测覆盖）：armed 会话里这次抬起是否该触发松手粘贴。
/// 两条臂缺一不可：
/// - 组合已破（mods 里组合位不齐）→ 正常松手；
/// - 抬起的键本身就是组合成员 → 必破（物理键态在钩子回调里可能过期，
///   见 `mod_bit_for_vk` 注释）。
/// V 的 keyup 在 Win+V 轮选中：combo=MOD_WIN、Win 仍按着 → 两臂都 false，不误触发。
pub fn cycle_release_should_fire(combo_mod: u32, mods: u32, vk: u32) -> bool {
    clip_combo_broken(combo_mod, mods) || (combo_mod & mod_bit_for_vk(vk)) != 0
}

/// Win+V 路径的连打推进判定（纯函数，单测覆盖）：
/// 同一轮 Win 按住期间重复按 V（repeat，`WIN_V_INTERCEPTED` 闩着）且面板可见
/// → 轮选下一条；首次 V（新 Win 会话）或面板不可见 → 保持原 WinV 语义。
pub fn winv_cycle_advance(repeat: bool, visible: bool) -> bool {
    repeat && visible
}

/// 呼出热键的修饰键当前是否按着（自记账位；呼出瞬间快照用）。
/// 无修饰热键返回 false（= 视为“已松开”，走正常语义）。
pub fn clip_mod_satisfied() -> bool {
    let clip_mod = CLIP_MOD.load(Ordering::SeqCst);
    if clip_mod == 0 {
        return false;
    }
    let mut m = 0u32;
    if CTRL_HELD.load(Ordering::SeqCst) {
        m |= crate::settings::MOD_CONTROL;
    }
    if ALT_HELD.load(Ordering::SeqCst) {
        m |= crate::settings::MOD_ALT;
    }
    if SHIFT_HELD.load(Ordering::SeqCst) {
        m |= crate::settings::MOD_SHIFT;
    }
    if WIN_HELD.load(Ordering::SeqCst) {
        m |= crate::settings::MOD_WIN;
    }
    (m & clip_mod) == clip_mod
}

/// 呼出键的自动重复要丢掉。忽略位还在（手指没松开呼出修饰键）
/// 或记账位仍认为按着，都算同一轮按住，不能再当一次新热键。
pub fn summon_repeat_should_drop() -> bool {
    let clip = CLIP_MOD.load(Ordering::SeqCst);
    if clip == 0 {
        return false;
    }
    let ignore = IGNORE_PHYS_MOD.load(Ordering::SeqCst);
    if ignore & clip == clip {
        return true;
    }
    clip_mod_satisfied()
}

/// 隐藏时丢掉呼出键的自动重复，避免窗口还没标成可见，下一发又被当成 Toggle 关掉。
/// 已经可见时不能丢：按住 Alt 再按呼出键是轮选下一条（v0.10.25 / issue #5），不是重复呼出。
pub fn summon_repeat_should_swallow(visible: bool, already_down: bool, drop: bool) -> bool {
    !visible && already_down && drop
}

/// 打字是否该被 Ctrl/Alt/Win 挡住。忽略位里的修饰键，物理态和记账位都不算。
/// 呼出后 Alt 还按着（或合成 keyup 之前的自动重复又把记账位写上）时，
/// 若仍并进判定，普通字母会被当成组合键丢掉：弹窗开着却打不了字。
pub fn modifier_blocks_typing(ignore: u32, phys: u32, latch: u32) -> bool {
    use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};
    let block = MOD_CONTROL | MOD_ALT | MOD_WIN;
    masked_mods(ignore, phys, latch) & block != 0
}

/// 隐藏日志用：钩子回调里不写盘，逻辑线程读这个快照。
pub fn modifier_debug() -> String {
    format!(
        "ign={:X} alt={} ctrl={} sh={} win={} cyc={} vkdown={}",
        IGNORE_PHYS_MOD.load(Ordering::SeqCst),
        ALT_HELD.load(Ordering::SeqCst) as u8,
        CTRL_HELD.load(Ordering::SeqCst) as u8,
        SHIFT_HELD.load(Ordering::SeqCst) as u8,
        WIN_HELD.load(Ordering::SeqCst) as u8,
        CYCLE_MOD_RELEASED.load(Ordering::SeqCst) as u8,
        CLIP_VK_DOWN.load(Ordering::SeqCst) as u8,
    )
}

/// 弹窗因 Toggle 显示后调用：呼出瞬间修饰键按着 = 新一轮连打会话起点
/// （RELEASED=false），否则保持“已松开”（tray/鼠标呼出，正常语义）。
pub fn note_cycle_shown(mod_held: bool) {
    CYCLE_MOD_RELEASED.store(!mod_held, Ordering::SeqCst);
    CYCLE_ARMED.store(false, Ordering::SeqCst);
}
static BATCH_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0001);
static BATCH_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0xBF);
static FJ_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0002);
static FJ_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x47);
static VAULT_MOD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x0003);
static VAULT_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x4C);
/// 密码库总开关（默认关）：关则钩子不认 Vault 热键与 Alt+1/2/3 分字段键，
/// 与 `Settings::vault_enabled` 同语义（设置保存/启动时同步）。
static VAULT_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_app_hotkeys(
    clip: crate::settings::Hotkey,
    batch: crate::settings::Hotkey,
    fj: crate::settings::Hotkey,
) {
    CLIP_MOD.store(clip.modifiers, Ordering::SeqCst);
    CLIP_VK.store(clip.key, Ordering::SeqCst);
    BATCH_MOD.store(batch.modifiers, Ordering::SeqCst);
    BATCH_VK.store(batch.key, Ordering::SeqCst);
    FJ_MOD.store(fj.modifiers, Ordering::SeqCst);
    FJ_VK.store(fj.key, Ordering::SeqCst);
}

/// Vault 自动填充热键（独立入口：`set_app_hotkeys` 签名冻结，不再加参）。
pub fn set_vault_hotkey(vault: crate::settings::Hotkey) {
    VAULT_MOD.store(vault.modifiers, Ordering::SeqCst);
    VAULT_VK.store(vault.key, Ordering::SeqCst);
}

/// 密码库总开关（设置保存/启动时同步；关则钩子侧直接不认 Vault 相关键）。
pub fn set_vault_enabled(v: bool) {
    VAULT_ENABLED.store(v, Ordering::SeqCst);
}

/// 按键穿透快照（设置保存热更新；钩子只读）。
#[derive(Clone, Default)]
struct PassthroughCfg {
    enabled: bool,
    mask: u32,
    keep_panel: bool,
    rules: Vec<crate::settings::PassthroughRule>,
}

static PT_CFG: Mutex<PassthroughCfg> = Mutex::new(PassthroughCfg {
    enabled: false,
    mask: 0,
    keep_panel: true,
    rules: Vec::new(),
});
static PT_LATCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_passthrough(
    enabled: bool,
    mask: u32,
    keep_panel: bool,
    rules: &[crate::settings::PassthroughRule],
) {
    *PT_CFG.lock().unwrap() = PassthroughCfg {
        enabled,
        mask,
        keep_panel,
        rules: rules.to_vec(),
    };
    if !enabled {
        PT_LATCH.store(0, Ordering::SeqCst);
    }
}

pub fn set_recording(slot: i32) {
    RECORDING.store(slot, Ordering::SeqCst);
}

pub fn recording_slot() -> i32 {
    RECORDING.load(Ordering::SeqCst)
}

pub fn set_visible(v: bool) {
    // 先清单击残留再公布可见，避免可见后、清位前挤进来的 Alt↑ 被吞掉。
    if v {
        clear_alt_tap_state();
    }
    VISIBLE.store(v, Ordering::SeqCst);
    if v {
        // 本次可见会话的起点（epoch 毫秒）：钩子据此判定"呼出后又点回外部"。
        // 只有呼出之后才点的外部点击，才算"用户回到了外部应用"（Explorer 分支才让路）；
        // 呼出之前的点击（调出前先点桌面聚焦是常规操作）不算，弹窗照常吃键。
        VISIBLE_AT_MS.store(epoch_ms(), Ordering::SeqCst);
    }
    // Alt 单击菜单的 armed/combo 只在**同一次可见会话**内有效，切换必须清：
    // 上一次会话「吞 Alt↓ 置 armed → 隐藏（Alt↑ 因可见性门没被消费）」留下的
    // 残留 armed，会让下一次会话吞掉一个**系统见过 keydown** 的 Alt↑ ——
    // 系统从此认为 Alt 按着，`ctrl_or_alt_or_win_down` 恒真，所有普通键全被
    // 当成修饰组合放行给前台应用；只有精确热键组合（Alt+` 等）仍匹配。
    // 用户看到的就是：弹窗开着，打字不检索、回车不粘贴、Esc 不关窗，
    // 而 Alt+` 呼出/隐藏一切照旧（pos_debug.log 留下反复 show 的打转记录）。
    clear_alt_tap_state();
    // 连打轮选会话态清零（与 Alt armed 同理，绝不跨会话）：
    // 隐藏 = 会话结束，修饰键记账复位到“已松开”（下次呼出从新会话起算）。
    CYCLE_ARMED.store(false, Ordering::SeqCst);
    CYCLE_COMBO_MOD.store(0, Ordering::SeqCst);
    if !v {
        CYCLE_MOD_RELEASED.store(true, Ordering::SeqCst);
        IGNORE_PHYS_MOD.store(0, Ordering::SeqCst);
        // 卡住的记账不能留给下一次呼出。隐藏后热键匹配改看物理态。
        clear_all_mod_latches();
        set_edit_mode(0);
    }
}

/// 0=关 1=编辑文本（Esc / Ctrl+Enter 仍拦截）2=短语（Esc / Enter 拦截）
static EDIT_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_edit_mode(mode: u8) {
    EDIT_MODE.store(mode, Ordering::SeqCst);
}

pub fn edit_mode() -> u8 {
    EDIT_MODE.load(Ordering::SeqCst)
}

pub fn is_visible() -> bool {
    VISIBLE.load(Ordering::SeqCst)
}

// ===== 快速查找会话的钩线程快速状态（跨线程原子读写）=====
static QF_ENABLED: AtomicBool = AtomicBool::new(false);
static QF_ACTIVE: AtomicBool = AtomicBool::new(false);
static QF_FRAME: AtomicIsize = AtomicIsize::new(0);

/// 启动时由主线程按设置写入。
pub fn set_qf_enabled(v: bool) {
    QF_ENABLED.store(v, Ordering::SeqCst);
}

/// hook 侧检测到启动条件时置位（对齐 WPF _sessionActive）。
pub fn qf_set_session(frame: isize) {
    QF_FRAME.store(frame, Ordering::SeqCst);
    QF_ACTIVE.store(true, Ordering::SeqCst);
}

/// 逻辑线程结束会话时清位。
pub fn qf_clear_session() {
    QF_ACTIVE.store(false, Ordering::SeqCst);
    QF_FRAME.store(0, Ordering::SeqCst);
}

/// 钩子侧是否仍认为 QF 会话在进行（逻辑线程用来对账，见 logic 的 200ms 看门狗）。
pub fn qf_active() -> bool {
    QF_ACTIVE.load(Ordering::SeqCst)
}

type EvtSender = std::sync::mpsc::Sender<KeyEvt>;
static SENDER: Mutex<Option<EvtSender>> = Mutex::new(None);

pub fn evt_channel() -> std::sync::mpsc::Receiver<KeyEvt> {
    let (tx, rx) = std::sync::mpsc::channel();
    *SENDER.lock().unwrap() = Some(tx);
    rx
}

fn send(evt: KeyEvt) {
    if let Some(tx) = SENDER.lock().unwrap().as_ref() {
        let _ = tx.send(evt);
    }
}

/// 行内补全的 Tab 职责（纯函数，跨平台可测，钩子与逻辑层共用同一语义）。
/// - 列表已展开 → 补全选中项；
/// - 收起态前缀命中 → 直接补全；
/// - 收起态前缀匹配不到（卡片只有 `↓N 项`，拼音/子串命中）→ 与 ↓ 一致展开列表；
/// - 没有行内卡片 → None（放行给前台，由逻辑层 reset）。
#[cfg_attr(not(windows), allow(dead_code))]
fn inline_tab_evt(visible: bool, ghost: bool, acceptable: bool) -> Option<KeyEvt> {
    if visible {
        return Some(KeyEvt::InlineAccept);
    }
    if ghost {
        return Some(if acceptable {
            KeyEvt::InlineAccept
        } else {
            KeyEvt::InlineExpand
        });
    }
    None
}

#[cfg(windows)]
mod platform {
    use super::{
        inline_tab_evt, is_visible, qf_set_session, send, KeyEvt, ALT_HELD, QF_ACTIVE, QF_ENABLED,
        QF_FRAME, INLINE_ACCEPTABLE, INLINE_GHOST, FJ_PICKER, FJ_TYPE_PASSTHROUGH, REPLACE_WIN_V,
        WIN_HELD, WIN_V_INTERCEPTED,
    };

    use std::sync::atomic::Ordering;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyboardLayout, SendInput, ToUnicodeEx, INPUT, INPUT_0,
        INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_BACK,
        VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT,
        VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_LWIN, VK_SHIFT, VK_TAB, VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetMessageW, KillTimer, PostThreadMessageW, RegisterClassW, SetTimer, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT,
        KBDLLHOOKSTRUCT_FLAGS, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WINDOW_EX_STYLE,
        WINDOW_STYLE, WNDCLASSW, WM_QUIT,
    };

    const WM_KEYDOWN: usize = 0x0100;
    const WM_KEYUP: usize = 0x0101;
    const WM_SYSKEYDOWN: usize = 0x0104;
    const WM_SYSKEYUP: usize = 0x0105;
    /// F2（重命名）：记录按下时刻，短时间内抑制会话启动
    const VK_F2: u32 = 0x71;

    static HOOK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// 钩子回调次数。只在回调里加一，逻辑线程读。用来区分「钩子活着」和「句柄还在但系统已经摘掉」。
    static HOOK_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// 最近一次钩子回调的时刻。呼出热键刚打进来过，说明钩子还在链上，不要为了「保险」再换一条。
    static LAST_HIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub fn hook_hits() -> u64 {
        HOOK_HITS.load(Ordering::Relaxed)
    }

    pub fn hook_recent(window_ms: u64) -> bool {
        let t = LAST_HIT_MS.load(Ordering::Relaxed);
        t != 0 && now_ms().saturating_sub(t) <= window_ms
    }
    /// 串行化 install / swap：看门狗和呼出会同时进来，两边交错读到对方刚写上的线程 id，
    /// WM_QUIT 就会投进刚装好的新线程，钩子马上没了。
    static SWAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 钩子**专用线程**的线程 id（供 uninstall 投 WM_QUIT）。
    /// 2026-09-22：钩子从 Slint 事件循环线程搬到这里——WH_KEYBOARD_LL 回调
    /// 超时会被系统静默摘钩，而 Slint 线程跑软件渲染/缩略图等重活，一卡
    /// 键盘就死（呼出后键盘全无、Esc 无效，热键走 RegisterHotKey 仍可用，
    /// 正是当时"呼出正常但键盘失灵"的完整解释）。专用线程只跑消息循环，
    /// 回调微秒级返回，永不超时。
    static HOOK_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    /// 消息循环最近一次抽到消息的时刻（now_ms）。停涨 = 线程没在 GetMessage，系统会把 LL 钩子静默摘掉。
    static PUMP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// F2 抑制窗口（对齐 WPF：重命名编辑框迟到就绪期间不吞字符）。
    /// ms 计时锚点 = 进程启动时刻（单调，无 TickCount 回绕问题）。
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST_F2_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static LAST_F2_FG: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    static ALT_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static ALT_COMBO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// 粘贴键按下时武装，松开时消费。跨 KEYDOWN/KEYUP 记状态，见 `paste_advance_arms`。
    static PASTE_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn now_ms() -> u64 {
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // 存活计数只留在原子里。这里曾经每 500 次写 hotkey_debug.log：
        // LL 钩子回调里写盘一旦超过系统超时（约 300ms），Windows 会静默摘钩
        // 且不清我们的句柄。消息泵还在跳，只看 pump_fresh 的重装会跳过，
        // 死钩留到进程退出——RegisterHotKey 仍能呼出，普通键全部穿透。
        HOOK_HITS.fetch_add(1, Ordering::Relaxed);
        LAST_HIT_MS.store(now_ms(), Ordering::Relaxed);
        // nCode < 0 必须原样交还，否则系统会把这个钩子从链上拿掉，之后按键全部穿透。
        if code < 0 {
            let hhk = HOOK.load(Ordering::SeqCst);
            let handle = if hhk == 0 {
                None
            } else {
                Some(HHOOK(hhk as *mut _))
            };
            return CallNextHookEx(handle, code, wparam, lparam);
        }
        // note_modifier 会在这一下里把 Alt 记账写成按下，武装判定要看写之前的值，
        // 才能分清「用户新按下」和「自动重复 / 系统补来的 keydown」。
        let mut alt_before = false;
        if code == 0 {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let down = wparam.0 == WM_KEYDOWN || wparam.0 == WM_SYSKEYDOWN;
            let up = wparam.0 == WM_KEYUP || wparam.0 == WM_SYSKEYUP;
            let injected = kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0);
            if down || up {
                alt_before = super::ALT_HELD.load(Ordering::SeqCst);
                update_pt_latch(kb.vkCode, down);
                super::note_modifier(kb.vkCode, down, injected);
                // 同一轮呼出键的自动重复直接丢掉，不重新呼出/隐藏。
                if kb.vkCode == super::CLIP_VK.load(Ordering::SeqCst) {
                    if up {
                        super::CLIP_VK_DOWN.store(false, Ordering::SeqCst);
                    } else if !injected
                        && super::summon_repeat_should_swallow(
                            is_visible(),
                            super::CLIP_VK_DOWN.swap(true, Ordering::SeqCst),
                            super::summon_repeat_should_drop(),
                        )
                    {
                        return LRESULT(1);
                    }
                }
            }
            // 连打轮选记账（issue #5）：呼出热键的修饰键一松，组合即破 → 记“已松开”，
            // 下一次热键走正常 Toggle；松开前重复热键则走 CycleNext（见 translate）。
            // 只看修饰键抬起；弹窗隐藏时记的值无害（show/hide 路径都会复位）。
            // 合成抬起（release_hotkey_modifiers 的 SendInput）不能把轮选记成已松开。
            if up && !injected && is_modifier_vk(kb.vkCode)
                && (super::clip_combo_broken(
                    super::CLIP_MOD.load(Ordering::SeqCst),
                    hotkey_modifiers(),
                )
                // 抬起的键本身就是组合成员 → 必破（物理键态在钩子回调里可能过期，
                // 以被抬起的键为准，不赌 GetAsyncKeyState）。
                || (super::CLIP_MOD.load(Ordering::SeqCst)
                    & super::mod_bit_for_vk(kb.vkCode))
                    != 0)
            {
                super::CYCLE_MOD_RELEASED.store(true, Ordering::SeqCst);
            }
            if intercept_win_v(kb, down, up) {
                return LRESULT(1);
            }
        }
        // 批量推进：**按下**时武装（此刻修饰键状态还能读到），**松开**时只看武装位。
        // 旧实现把两件事都放在 KEYUP 现读物理键态，Ctrl 比 V 先松开那一次就丢推进
        //（队列不动、剪贴板仍是上一条 → 用户感知「时好时坏」）。
        if code == 0 {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let injected = kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0);
            if super::is_paste_key(kb.vkCode) {
                if wparam.0 == WM_KEYDOWN || wparam.0 == WM_SYSKEYDOWN {
                    // 这里**不**要求面板已隐藏：旧实现只在 KEYUP 判可见性，
                    // 相当于「按下时面板还在、松开前已隐藏」也算数。武装也照此放宽 ——
                    // 少一次推进（用户报的正是"不生效"）比多一次推进严重得多。
                    if !injected && super::BATCH_WATCH.load(Ordering::SeqCst) {
                        PASTE_ARMED.store(
                            super::paste_advance_arms(
                                kb.vkCode,
                                ctrl_latch(),
                                alt_latch(),
                                shift_latch(),
                            ),
                            Ordering::SeqCst,
                        );
                    }
                } else if wparam.0 == WM_KEYUP || wparam.0 == WM_SYSKEYUP {
                    // 无论本次是否推进都清掉武装位，避免留到下一次无关的松键。
                    let armed = PASTE_ARMED.swap(false, Ordering::SeqCst);
                    if armed
                        && !injected
                        && !is_visible()
                        && super::BATCH_WATCH.load(Ordering::SeqCst)
                    {
                        send(KeyEvt::BatchAdvance);
                    }
                }
            }
        }
        if code == 0 && (wparam.0 == WM_KEYDOWN || wparam.0 == WM_SYSKEYDOWN) {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            // SendInput 注入的键必须放行（粘贴前抬 Ctrl、随后 Shift+Insert）。
            // 钉住面板时钩子仍在，不放行会把模拟粘贴吃掉。
            if kb.flags & LLKHF_INJECTED == KBDLLHOOKSTRUCT_FLAGS(0) {
            if is_visible() && !super::VAULT_DIALOG_OPEN.load(Ordering::SeqCst) {
                // 普通键到来时，物理已经松开的修饰键把记账清掉。
                // 合成 keyup 之后系统补来的 Alt↓ 没有配对的抬起，会把 ALT_HELD 停在按下，
                // 下一个字母才看得到物理态是松的。放在 translate 之前，这一下字就能进搜索框。
                // 呼出键本身不清记账：这一下要拿来轮选，清掉忽略位就匹配不到 Alt。
                if !is_modifier_vk(kb.vkCode)
                    && kb.vkCode != super::CLIP_VK.load(Ordering::SeqCst)
                {
                    drop_latches_physically_up();
                }
                if FJ_PICKER.load(Ordering::SeqCst) {
                    if FJ_TYPE_PASSTHROUGH.load(Ordering::SeqCst) {
                        // 用户已点对话框输入框：放行，方便改文件名
                    } else if handle_alt_down(kb.vkCode, alt_before) {
                        return LRESULT(1);
                    } else if let Some(evt) = translate(kb.vkCode, kb.scanCode) {
                        if matches!(evt, KeyEvt::CtrlC) {
                            // 文件对话框内：Ctrl+C 留给对话框自己，不上报不吞
                        } else {
                            if ALT_ARMED.load(Ordering::SeqCst) {
                                ALT_COMBO.store(true, Ordering::SeqCst);
                            }
                            send(evt);
                            return LRESULT(1);
                        }
                    } else if !super::is_passthrough_mod_vk(kb.vkCode) && !ctrl_or_alt_or_win_down()
                    {
                        return LRESULT(1);
                    }
                } else if explorer_fg_passthrough()
                    && (QF_ACTIVE.load(Ordering::SeqCst) || clicked_outside_after_show())
                {
                    // 弹窗可见 + 焦点在 Explorer/桌面：只在两种情况下让路——
                    // QF 会话已激活（快查接管中），或呼出后又点回了外部（用户回到了
                    // 外部应用，见 clicked_outside_after_show）。
                    // 显式热键呼出的弹窗优先吃键：桌面/Explorer 内呼出后直接打字，
                    // 必须走弹窗检索，而不是被这条分支漏给前台（否则"呼出后键盘全无效"）。
                    if super::QF_ENABLED.load(Ordering::SeqCst) && qf_handle(kb) {
                        return LRESULT(1);
                    }
                } else if super::live_should_passthrough(kb.vkCode) {
                    // 放行给前台应用（WPF KeyPassthroughHelper）
                } else if swallow_edit_key(kb.vkCode) {
                    return LRESULT(1);
                } else if super::edit_mode() != 0 {
                    // 编辑浮层：其余键放行给 TextInput / IME
                } else if handle_alt_down(kb.vkCode, alt_before) {
                    return LRESULT(1);
                } else if let Some(evt) = translate(kb.vkCode, kb.scanCode) {
                    if matches!(evt, KeyEvt::CtrlC) {
                        // 上报但不吞：聚焦的 TextInput 原生复制继续生效，
                        // 逻辑层按图上选区决定是否再拷一份（两者互斥，见 handle_key）。
                        send(evt);
                    } else {
                        if ALT_ARMED.load(Ordering::SeqCst) {
                            ALT_COMBO.store(true, Ordering::SeqCst);
                        }
                        send(evt);
                        // 吞掉，避免漏给前台应用
                        return LRESULT(1);
                    }
                } else if !is_modifier_vk(kb.vkCode) {
                    // 系统截图键放行给系统：PrtSc / Win+Shift+S / Win+PrtSc。
                    // 弹窗可见时这些键 translate 不认识，旧逻辑一律吞，导致无法截图。
                    if super::is_system_screenshot_key(kb.vkCode) {
                        // fall through 到 CallNextHookEx
                    } else {
                        // translate 拒收（含幽灵修饰导致 None）也要吞，否则穿透前台。
                        // 修饰键本身放行，好让 keyup 更新记账 / 清 IGNORE_PHYS_MOD。
                        return LRESULT(1);
                    }
                }
            } else if super::recording_slot() >= 0 {
                // 设置窗口热键录制：KEYDOWN + SYSKEYDOWN 全吞（Alt 组合走 SYSKEYDOWN，
                // 旧代码只认 KEYDOWN 导致 Ctrl+Alt+V 这类永远采不到），原始码 + 修饰快照上报
                //（含 Esc=取消，纯修饰由逻辑层忽略）。
                // 注入事件（LLKHF_INJECTED）不采集：IME/热键软件（如搜狗 Ctrl+`）
                // 对 Alt+` 这类组合会在内部注入带 Ctrl 状态的合成键，混进来就是幽灵修饰。
                if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
                    return LRESULT(1);
                }
                if !is_modifier_vk(kb.vkCode) {
                    send(KeyEvt::RecordVk(kb.vkCode, current_modifiers()));
                }
                return LRESULT(1);
            } else if !is_visible() {
                // RegisterHotKey 被 IME/其它程序占用时（例如搜狗默认 Ctrl+`），
                // 隐藏态也必须靠 LL 钩子识别呼出热键；否则表现为「完全呼不出」。
                // KEYDOWN + SYSKEYDOWN 都认（Alt 组合走 SYSKEYDOWN）。
                // 若 RegisterHotKey 也成功，会与 WM_HOTKEY 双发，逻辑层 Toggle 有 200ms 去抖。
                if let Some(evt) = translate(kb.vkCode, kb.scanCode) {
                    if matches!(
                        evt,
                        KeyEvt::Toggle
                            | KeyEvt::CycleNext
                            | KeyEvt::FileJumpHotkey
                            | KeyEvt::BatchHotkey
                            | KeyEvt::VaultHotkey
                    ) {
                        if ALT_ARMED.load(Ordering::SeqCst) {
                            ALT_COMBO.store(true, Ordering::SeqCst);
                        }
                        send(evt);
                        return LRESULT(1);
                    }
                }
                if wparam.0 == WM_KEYDOWN {
                    // 填充/QF/行内三通道顺序处理（独立 if，不互斥）：
                    // 填充优先（可见时导航/回车/Esc 吞），没吞再给 QF，最后行内。
                    // 旧 else-if 链里 vault 分支一旦命中（vault 开着就命中），
                    // QF/行内分支整个够不着——开 vault 即废快查/行内。
                    if super::VAULT_ENABLED.load(Ordering::SeqCst) && fill_handle(kb) {
                        return LRESULT(1);
                    }
                    // 快速查找：仅 WM_KEYDOWN（对齐 WPF；Alt 组合走 SYSKEYDOWN 天然放行）
                    if QF_ENABLED.load(Ordering::SeqCst) && qf_handle(kb) {
                        return LRESULT(1);
                    }
                    // 行内补全观察（常驻，不抢焦点）：字符只上报不吞，
                    // 小窗可见时的导航/补全/Esc 才吞。
                    if super::INLINE_ENABLED.load(Ordering::SeqCst) && inline_handle(kb) {
                        return LRESULT(1);
                    }
                } else if wparam.0 == WM_SYSKEYDOWN
                    && super::INLINE_ENABLED.load(Ordering::SeqCst)
                {
                    // SYSKEYDOWN（Alt 组合）直接重置行内 buffer，不吞。
                    send(KeyEvt::InlineReset);
                }
            }
            // SYSKEYDOWN 到 Alt 修饰：填充下拉窗可见即关（焦点语义已变），不吞。
            if wparam.0 == WM_SYSKEYDOWN
                && !is_visible()
                && super::VAULT_ENABLED.load(Ordering::SeqCst)
                && super::FILL_VISIBLE.load(Ordering::SeqCst)
            {
                send(KeyEvt::FillReset);
            }
        }
    }
        if code == 0
            && (wparam.0 == WM_KEYUP || wparam.0 == WM_SYSKEYUP)
            && is_visible()
            && !super::VAULT_DIALOG_OPEN.load(Ordering::SeqCst)
        {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            if kb.flags & LLKHF_INJECTED == KBDLLHOOKSTRUCT_FLAGS(0) {
                // 连打轮选松手粘贴（issue #5）：轮选中修饰键一松且组合已破 →
                // 上报 CycleRelease（逻辑层粘贴当前选中并关窗），随后自清。
                // 修饰键抬起本身不吞，继续往下走（Alt↑ 仍由 handle_alt_up 认领）。
                // 必须用 hotkey_modifiers：current_modifiers 会把仍按着的呼出 Alt 抹掉，
                // 连点 ` 的抬起会被看成组合已破，第二次按下马上粘贴。
                if super::CYCLE_ARMED.load(Ordering::SeqCst)
                    && super::cycle_release_should_fire(
                        super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
                        hotkey_modifiers(),
                        kb.vkCode,
                    )
                {
                    super::CYCLE_ARMED.store(false, Ordering::SeqCst);
                    send(KeyEvt::CycleRelease);
                }
                if handle_alt_up(kb.vkCode) {
                    return LRESULT(1);
                }
                // 可见时非修饰键的 keyup 也吞：只吞 keydown 时，keyup 仍进前台，
                // Electron 宿主会据此再出一次字符。修饰键抬起放行，系统才收得到配对的 keyup。
                // 系统截图键的 keyup 同样要放行，否则系统收不到配对、截图持续按下。
                if !is_modifier_vk(kb.vkCode) && !super::is_system_screenshot_key(kb.vkCode) {
                    return LRESULT(1);
                }
            }
        }
        let hhk = HOOK.load(Ordering::SeqCst);
        let handle = if hhk == 0 {
            None
        } else {
            Some(HHOOK(hhk as *mut _))
        };
        CallNextHookEx(handle, code, wparam, lparam)
    }

    unsafe fn intercept_win_v(kb: &KBDLLHOOKSTRUCT, down: bool, up: bool) -> bool {
        if !REPLACE_WIN_V.load(Ordering::SeqCst) {
            return false;
        }
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            return false;
        }
        if down && kb.vkCode == 0x56 {
            let win = key_down(VK_LWIN) || key_down(VK_RWIN);
            let ctrl = key_down(VK_CONTROL);
            crate::win_popup::append_debug_log(
                "winv_debug.log",
                &format!(
                    "down vk=V win={win} ctrl={ctrl} phys_win={} latch_win={} alt={} -> {}",
                    key_down(VK_LWIN) || key_down(VK_RWIN),
                    WIN_HELD.load(Ordering::SeqCst),
                    key_down(VK_MENU) || ALT_HELD.load(Ordering::SeqCst),
                    if win && !ctrl { "INTERCEPT" } else { "passthru" },
                ),
            );
            if win && !ctrl {
                // swap 取旧值 = 这轮 Win 按下后是否已按过 V（Win 抬起才清零）。
                let repeat = WIN_V_INTERCEPTED.swap(true, Ordering::SeqCst);
                // 连打轮选（issue #5，对齐 translate 的热键路径）：
                // 同一轮 Win 按住期间重复 V 且面板可见 = 轮选下一条，不隐藏；
                // 首次 V 保持原 WinV 语义（呼出/隐藏切换）。
                if super::winv_cycle_advance(repeat, is_visible()) {
                    super::CYCLE_ARMED.store(true, Ordering::SeqCst);
                    super::CYCLE_COMBO_MOD.store(
                        crate::settings::MOD_WIN,
                        Ordering::SeqCst,
                    );
                    send(KeyEvt::CycleNext);
                } else {
                    send(KeyEvt::WinV);
                }
                return true;
            }
        }
        if up && WIN_V_INTERCEPTED.load(Ordering::SeqCst) && (kb.vkCode == 0x5B || kb.vkCode == 0x5C)
        {
            WIN_V_INTERCEPTED.store(false, Ordering::SeqCst);
            // 连打轮选松手粘贴（issue #5）：Win+V 轮选中 Win 抬起 = 松手，
            // 上报 CycleRelease（逻辑层粘贴当前选中并关窗）。必须在吞键/注入
            // 决策之前发——这个 keyup 不会走到下面的通用抬起块（本函数提前返回）。
            if super::CYCLE_ARMED.load(Ordering::SeqCst)
                && super::cycle_release_should_fire(
                    super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
                    hotkey_modifiers(),
                    kb.vkCode,
                )
            {
                super::CYCLE_ARMED.store(false, Ordering::SeqCst);
                send(KeyEvt::CycleRelease);
            }
            // 开始菜单/搜索正开着（Shell 前台）——见 `inject_win_keyup_reset` 的长注释：
            // **任何** Win keyup 到达系统都会被判「Win 单按」而切换开始菜单（把开着的关掉）。
            // 所以这里唯一能保住菜单的办法是**让系统收不到 Win keyup**：吞掉它、也不注入
            // 合成键。代价是系统认为 Win 仍按着（下次按 Win 可能需要按两下），已知并登记。
            let shell_open = crate::win_popup::is_shell_foreground();
            crate::win_popup::append_debug_log(
                "winv_debug.log",
                &format!(
                    "up win vk=0x{:X} shell_open={shell_open} -> {}",
                    kb.vkCode,
                    if shell_open {
                        "swallow-no-inject (keep start menu)"
                    } else {
                        "swallow+inject"
                    },
                ),
            );
            if shell_open {
                return true;
            }
            inject_win_keyup_reset(kb.vkCode);
            return true;
        }
        false
    }

    /// Win+V 拦截收尾（**仅非 Shell 前台调用**）：合成一次 Win KeyUp 重置系统 Win 键状态。
    ///
    /// 2026-09-22 复盘：**任何** Win keyup 到达系统（无论放行真实事件、还是注入合成事件）
    /// 都会被 Shell 判为「Win 单按」→ **切换开始菜单**。这就是用户报的
    /// 「开始菜单开着时按 Win+V、松 Win 就把菜单收起来」的根因。
    ///
    /// - 开始菜单**开着**（Shell 前台，调用方已分流）：调用方**吞掉 Win up 且不注入**，
    ///   系统收不到 → 菜单不动。代价：系统认为 Win 仍按着，下次按 Win 可能需按两下
    ///   （已知登记，见 ROADMAP 遗留 #20）。
    /// - 开始菜单**关着**：本函数注入一次合成 Win KeyUp，重置「Win 卡住」状态。
    ///   此时若系统把它判成单按而弹出开始菜单，属预期内的边角（用户没开菜单，弹一下
    ///   也能接受；此前用 Escape 顺手关掉它，但 Escape 会误伤目标应用，已移除）。
    ///
    /// **必须在独立线程做**：本函数在低级键盘钩子回调里，钩子有 ~300ms 硬超时，
    /// 期间 sleep / SendInput 会卡住整个系统键盘（对齐 `18924c5` 把钩子搬专用线程的教训）。
    fn inject_win_keyup_reset(vk: u32) {
        let _ = std::thread::Builder::new()
            .name("clipx-winv-reset".into())
            .spawn(move || {
                fn key(vk: VIRTUAL_KEY, flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS) -> INPUT {
                    let ki = KEYBDINPUT {
                        wVk: vk,
                        dwFlags: flags,
                        ..Default::default()
                    };
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 { ki },
                    }
                }
                // 等一小会儿让系统处理完 V 抬起，再补 Win 抬起。
                std::thread::sleep(std::time::Duration::from_millis(30));
                let win = VIRTUAL_KEY(vk as u16);
                let inputs = [key(win, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY)];
                crate::win_popup::append_debug_log(
                    "winv_debug.log",
                    &format!("inject_reset vk=0x{vk:X} seq=winU-only"),
                );
                unsafe {
                    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                }
            });
    }

    fn swallow_edit_key(vk: u32) -> bool {
        let mode = super::edit_mode();
        if mode == 0 {
            return false;
        }
        if vk == 0x1B {
            send(KeyEvt::Esc);
            return true;
        }
        if vk == 0x0D {
            let ctrl = unsafe { key_down(VK_CONTROL) };
            if mode == 2 {
                send(KeyEvt::Enter);
                return true;
            }
            if mode == 1 && ctrl {
                send(KeyEvt::CtrlEnter);
                return true;
            }
        }
        false
    }

    /// 物理已松开的修饰键，记账和单击武装一并清掉。不注入 keyup。
    fn drop_latches_physically_up() {
        unsafe {
            let alt = (GetAsyncKeyState(0x12) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA4) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA5) as u16) & 0x8000 != 0;
            if !alt {
                super::ALT_HELD.store(false, Ordering::SeqCst);
                super::ALT_CLICK_OK.store(false, Ordering::SeqCst);
                ALT_ARMED.store(false, Ordering::SeqCst);
                ALT_COMBO.store(false, Ordering::SeqCst);
                super::IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_ALT, Ordering::SeqCst);
            }
            let ctrl = (GetAsyncKeyState(0x11) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA2) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA3) as u16) & 0x8000 != 0;
            if !ctrl {
                super::CTRL_HELD.store(false, Ordering::SeqCst);
                super::CTRL_CLICK_OK.store(true, Ordering::SeqCst);
                super::IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_CONTROL, Ordering::SeqCst);
            }
            let shift = (GetAsyncKeyState(0x10) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA0) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA1) as u16) & 0x8000 != 0;
            if !shift {
                super::SHIFT_HELD.store(false, Ordering::SeqCst);
                super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
                super::IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_SHIFT, Ordering::SeqCst);
            }
            let win = (GetAsyncKeyState(0x5B) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0x5C) as u16) & 0x8000 != 0;
            if !win {
                super::WIN_HELD.store(false, Ordering::SeqCst);
                super::IGNORE_PHYS_MOD.fetch_and(!crate::settings::MOD_WIN, Ordering::SeqCst);
            }
        }
    }

    fn handle_alt_down(vk: u32, already: bool) -> bool {
        if vk != 0x12 && vk != 0xA4 && vk != 0xA5 {
            return false;
        }
        // 呼出组合的 Alt 系统已经收过 keydown。忽略窗口里的自动重复若再吞，
        // 后面的 keyup 会被 handle_alt_up 吃掉，系统侧一直认为 Alt 按着，字就全部失效。
        if super::IGNORE_PHYS_MOD.load(Ordering::SeqCst) & crate::settings::MOD_ALT != 0 {
            return false;
        }
        // 这一下之前就已经记着按下：自动重复，或合成抬起之后系统补来的 keydown。
        // 再武装会把下一次真正的抬起当成单击菜单吞掉。重复本身仍然吞，免得系统菜单弹出。
        if already {
            return true;
        }
        unsafe {
            if key_down(VK_CONTROL) || key_down(VK_LWIN) || key_down(VK_RWIN) {
                return false;
            }
        }
        ALT_ARMED.store(true, Ordering::SeqCst);
        ALT_COMBO.store(false, Ordering::SeqCst);
        true
    }

    fn handle_alt_up(vk: u32) -> bool {
        if vk != 0x12 && vk != 0xA4 && vk != 0xA5 {
            return false;
        }
        if !ALT_ARMED.swap(false, Ordering::SeqCst) {
            return false;
        }
        let combo = ALT_COMBO.swap(false, Ordering::SeqCst);
        if !combo {
            send(KeyEvt::AltTap);
        }
        true
    }

    /// 清 Alt 单击菜单的会话内状态（`set_visible` 在显隐切换时调用）。
    ///
    /// 吞键的不变量是「吞了 keydown 就必须吞对应的 keyup」，否则系统键位状态
    /// 会单边残缺。`ALT_ARMED` 跨会话残留时，`handle_alt_up` 会吞掉一个
    /// keydown 已放行给系统的 Alt↑ —— 不变量被打破，详见 `set_visible` 注释。
    pub fn clear_alt_tap_state() {
        ALT_ARMED.store(false, Ordering::SeqCst);
        ALT_COMBO.store(false, Ordering::SeqCst);
    }

    /// 自愈修饰键状态：系统物理态与钩子记账位**任一方向**不一致都纠正。
    ///
    /// - 系统认为按着、记账认为松着（Alt↑ 被残留 armed 位吞掉 / 隐藏显示时
    ///   `reinstall` 的毫秒级无钩间隙丢了一次 keyup）→ 注入一次 keyup 冲掉。
    ///   **Win 例外**：Shell 前台时注入 keyup 会切换开始菜单（见
    ///   `inject_win_keyup_reset` 长注释），本轮跳过，等非 Shell 时机再自愈。
    /// - 记账认为按着、系统认为松着（间隙反向丢了 keydown 的对称面）→
    ///   直接清记账位（对齐 `note_modifier` 的 keyup 路径，含 CLICK_OK 复位）。
    ///
    /// 症状为什么是「所有按键监听失效」：`translate` 把每个键先过
    /// `ctrl_or_alt_or_win_down()`（物理态 + 记账位取并集），任一卡在按下 →
    /// 普通键全部返回 None 放行给前台应用，弹窗等于没监听；而精确热键组合
    /// （Alt+` 等）在放行判定**之前**匹配，一切照旧 —— 所以用户能看到
    /// 「热键能呼出能隐藏，但打字不检索、回车不粘贴、Esc 关不掉」。
    ///
    /// 只在逻辑线程（`show_popup`）与 30s 看门狗（UI 线程）里调用；
    /// **绝不在钩子回调里跑**（SendInput 会顶 LL 钩子 300ms 硬超时）。
    pub fn heal_stuck_modifiers() {
        fn phys_down(vk: u16) -> bool {
            unsafe { (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 }
        }
        fn keyup(vk: u16, extended: bool) -> INPUT {
            let mut flags = KEYEVENTF_KEYUP;
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let ki = KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                dwFlags: flags,
                ..Default::default()
            };
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki },
            }
        }
        fn release(vks: &[u16], extended: bool) {
            let ups: Vec<INPUT> = vks
                .iter()
                .copied()
                .filter(|&vk| phys_down(vk))
                .map(|vk| keyup(vk, extended))
                .collect();
            if ups.is_empty() {
                return;
            }
            unsafe {
                let _ = SendInput(&ups, std::mem::size_of::<INPUT>() as i32);
            }
        }
        let shell_fg = crate::win_popup::is_shell_foreground();
        let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
        // Ctrl：物理按下 + 记账松开 → 注入 keyup；反向 → 清位。
        // 忽略窗口内不注入，见 should_inject_stuck_modifier。
        let ctrl_phys = phys_down(0x11) || phys_down(0xA2) || phys_down(0xA3);
        if super::should_inject_stuck_modifier(
            ignore,
            crate::settings::MOD_CONTROL,
            ctrl_phys,
            super::CTRL_HELD.load(Ordering::SeqCst),
        ) {
            release(&[0x11, 0xA2, 0xA3], false);
        } else if !ctrl_phys && super::CTRL_HELD.swap(false, Ordering::SeqCst) {
            super::CTRL_CLICK_OK.store(true, Ordering::SeqCst);
        }
        // Alt：同上（Alt↑ 被吞是 v0.10.10 前的实测路径，见 `set_visible` 注释）。
        let alt_phys = phys_down(0x12) || phys_down(0xA4) || phys_down(0xA5);
        if super::should_inject_stuck_modifier(
            ignore,
            crate::settings::MOD_ALT,
            alt_phys,
            super::ALT_HELD.load(Ordering::SeqCst),
        ) {
            release(&[0x12, 0xA4, 0xA5], false);
        } else if !alt_phys && super::ALT_HELD.swap(false, Ordering::SeqCst) {
            // ALT_HELD 卡在按下时 Alt+` 呼出仍能匹配（修饰位并集反而凑齐），
            // 症状比 Ctrl/Win 轻，但其余热键匹配（Ctrl+G 等）会被幽灵 Alt 破坏。
        }
        // Win：Shell 前台不注入（会切开始菜单）；记账位方向照清。
        let win_phys = phys_down(0x5B) || phys_down(0x5C);
        if !shell_fg
            && super::should_inject_stuck_modifier(
                ignore,
                crate::settings::MOD_WIN,
                win_phys,
                super::WIN_HELD.load(Ordering::SeqCst),
            )
        {
            release(&[0x5B, 0x5C], true);
        } else if !win_phys && super::WIN_HELD.swap(false, Ordering::SeqCst) {
            // 清位即可；PT 闩锁见下，一并按物理态收敛。
        }
        // Shift：物理按下 + 记账松开 → 注入 keyup（否则字符翻译全变大写、
        // Enter 被 ShiftEnter 抢走）；反向 → 清位 + CLICK_OK 复位。
        let shift_phys = phys_down(0x10) || phys_down(0xA0) || phys_down(0xA1);
        if super::should_inject_stuck_modifier(
            ignore,
            crate::settings::MOD_SHIFT,
            shift_phys,
            super::SHIFT_HELD.load(Ordering::SeqCst),
        ) {
            release(&[0x10, 0xA0, 0xA1], false);
        } else if !shift_phys && super::SHIFT_HELD.swap(false, Ordering::SeqCst) {
            super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
        }
        // 按键穿透闩锁同步收敛到物理态（启用穿透时卡位会静默漏键给前台应用）。
        for vk in [0x11u32, 0x12, 0x10, 0x5B] {
            update_pt_latch(vk, false);
        }
    }

    /// 呼出后、钩子 reinstall 之后调用。
    ///
    /// 与 heal_stuck_modifiers 的差别：热键（如 Alt+Oem3）抬起常在 reinstall
    /// 无钩间隙里丢失，此时系统态与记账位会同时卡在 down，普通 heal 认为
    /// 「两边一致」而放行 —— 于是 ctrl_or_alt_or_win_down 恒真，弹窗开着
    /// 所有普通键穿透到前台。这里清空记账，并用忽略位盖住仍按着的呼出修饰键。
    ///
    /// 不再 SendInput 抬起。手指还按着时注入 keyup，系统会补一发真实 keydown；
    /// 第二次呼出用户松手往往更早，这发补键落在真正的 keyup 之后，ALT_HELD 停在按下，
    /// 要再按一次 Alt（单击菜单把记账清掉）别的键才有效。
    pub fn release_hotkey_modifiers() {
        clear_alt_tap_state();
        // 先清记账、先武装忽略。
        // 曾经在这之后发合成 keyup：若忽略位还没立上，钩子会把它当成真实抬起，
        // 忽略位被清掉，紧随其后的重复 keydown 又把 Alt 记成按下，后面的字全部失效。
        // 合成 keyup 本身还会引出系统补键，所以这里只清记账、不注入。
        super::CTRL_HELD.store(false, Ordering::SeqCst);
        super::ALT_HELD.store(false, Ordering::SeqCst);
        super::SHIFT_HELD.store(false, Ordering::SeqCst);
        super::WIN_HELD.store(false, Ordering::SeqCst);
        super::CTRL_CLICK_OK.store(true, Ordering::SeqCst);
        super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
        for vk in [0x11u32, 0x12, 0x10, 0x5B] {
            update_pt_latch(vk, false);
        }
        // 手指还按着呼出修饰键时，物理态会立刻又读成 down；忽略到真正 keyup。
        super::ignore_clip_mods_until_release();
        // 自动重复可能在忽略位立住之前已经把记账位再写上。忽略位立住之后再清一次。
        let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
        if ignore & crate::settings::MOD_CONTROL != 0 {
            super::CTRL_HELD.store(false, Ordering::SeqCst);
            super::CTRL_CLICK_OK.store(true, Ordering::SeqCst);
        }
        if ignore & crate::settings::MOD_ALT != 0 {
            super::ALT_HELD.store(false, Ordering::SeqCst);
            super::ALT_CLICK_OK.store(false, Ordering::SeqCst);
        }
        if ignore & crate::settings::MOD_SHIFT != 0 {
            super::SHIFT_HELD.store(false, Ordering::SeqCst);
            super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
        }
        if ignore & crate::settings::MOD_WIN != 0 {
            super::WIN_HELD.store(false, Ordering::SeqCst);
        }
    }

    fn explorer_fg_passthrough() -> bool {
        unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            crate::explorer_shell::find_cabinet_frame(fg.0 as isize).is_some()
                || crate::explorer_shell::is_desktop_hwnd(fg.0 as isize)
        }
    }

    /// 呼出后又点回了外部窗口（非自家进程）→ 用户回到了外部应用，键盘让路。
    /// 呼出前点的（调出前先点桌面/窗口聚焦是常规操作）不算，弹窗照常吃键。
    /// 背景：桌面/Explorer 内按热键呼出后，`explorer_fg_passthrough` 分支把所有键
    /// 直接漏给前台，translate 一次都走不到 —— 用户看到"呼出后键盘全无效，
    /// 打字/回车/Esc/方向键全进了前台应用"（2026-11-20 报障；与 Alt armed 残留
    /// 症状相同但根因不同，那次是修饰键卡死，这次是分支短路）。
    fn clicked_outside_after_show() -> bool {
        let Some((fg, _, _, age)) = crate::mouse_hook::last_click_anchor() else {
            return false;
        };
        if fg == 0 || crate::win_popup::window_is_own_process(fg) {
            return false;
        }
        let click_ms = super::epoch_ms().saturating_sub(age.as_millis() as u64);
        click_ms >= super::VISIBLE_AT_MS.load(Ordering::SeqCst)
    }

    /// 行内补全观察：常驻但永远不抢正常打字。
    /// 返回 true = 吞键（仅小窗可见时的 Tab/Enter/Up/Down/Esc）。
    static LAST_INLINE_FG: std::sync::atomic::AtomicIsize =
        std::sync::atomic::AtomicIsize::new(0);

    unsafe fn inline_handle(kb: &KBDLLHOOKSTRUCT) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        // 自己家窗口不参与（主弹窗/设置/小窗自身）。
        {
            let mut pid = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() {
                return false;
            }
        }
        let fg_isize = fg.0 as isize;
        // 终端里是否玩行内补全，听设置的（inline_in_terminal，默认开）：
        // TUI 全屏程序自己管补全与光标，我们的 caret 锚点在控制台上不准，
        // Tab 补全的删词+粘贴会搅烂其输入。只观察不吞是不够的——小窗一旦
        // 可见，导航/补全键就会被吞，所以关掉时连 buffer 都不让它建。
        if !super::INLINE_IN_TERMINAL.load(Ordering::SeqCst)
            && crate::paste::is_console_target(fg_isize)
        {
            send(KeyEvt::InlineReset);
            return false;
        }
        // 注：组字压制不在钩子层做（Imm 开关在中文模式下恒为真，
        // 会把拼音输入也一刀切掉——用户明确不要这个行为）。
        // 真正的组字（候选窗已打开）由逻辑层的 UIA 判定负责压制。
        let last = LAST_INLINE_FG.load(Ordering::SeqCst);
        if last != fg_isize {
            LAST_INLINE_FG.store(fg_isize, Ordering::SeqCst);
            if last != 0 {
                crate::win_popup::write_data_log(
                    "inline_focus.log",
                    &format!("fg change 0x{last:X} -> 0x{fg_isize:X} (reset)"),
                );
                send(KeyEvt::InlineReset);
            }
        }
        // 修饰组合（Ctrl/Alt/Win）：快捷键语义，重置 buffer，不吞。
        if ctrl_or_alt_or_win_down() {
            // 纯 Shift 放行给字符翻译（大小写），其余修饰直接重置。
            if kb.vkCode != 0x10 && kb.vkCode != 0xA0 && kb.vkCode != 0xA1 {
                send(KeyEvt::InlineReset);
            }
            return false;
        }
        if is_modifier_vk(kb.vkCode) {
            return false;
        }
        let visible = super::INLINE_VISIBLE.load(Ordering::SeqCst);
        match kb.vkCode {
            0x1B => {
                // 行内窗（列表或收起卡片）显示时，Esc **只关我们的并吞键**：
                // 与输入法候选窗共存时先退我们的，下一次 Esc 再去关候选/退原程序。
                if visible || INLINE_GHOST.load(Ordering::SeqCst) {
                    send(KeyEvt::InlineEsc);
                    return true;
                }
                send(KeyEvt::InlineReset);
                return false;
            }
            0x26 => {
                if visible {
                    send(KeyEvt::InlineNav(-1));
                    return true;
                }
                send(KeyEvt::InlineReset);
                return false;
            }
            0x28 => {
                if visible {
                    send(KeyEvt::InlineNav(1));
                    return true;
                }
                // ghost 在：这一下 ↓ 当作「展开列表」，吞掉。
                if INLINE_GHOST.load(Ordering::SeqCst) {
                    send(KeyEvt::InlineExpand);
                    return true;
                }
                send(KeyEvt::InlineReset);
                return false;
            }
            // Tab 补全。回车分两态：**列表展开**时回车 = 选中粘贴并吞键
            //（用户明确要求，别穿透原程序）；收起态回车仍放行——聊天框里
            // 回车=发送、IME 里回车=确认候选，不能劫持。
            0x09 => {
                // 列表已展开：Tab 补全选中项；收起态前缀命中：直接补全；
                // 前缀匹配不到（卡片只有「↓N 项」）：与 ↓ 一致展开列表并吞键。
                if let Some(evt) = inline_tab_evt(
                    visible,
                    INLINE_GHOST.load(Ordering::SeqCst),
                    INLINE_ACCEPTABLE.load(Ordering::SeqCst),
                ) {
                    send(evt);
                    return true;
                }
                send(KeyEvt::InlineReset);
                return false;
            }
            0x0D => {
                if visible {
                    send(KeyEvt::InlineEnter);
                    return true;
                }
                send(KeyEvt::InlineDismiss);
                return false;
            }
            0x08 => {
                send(KeyEvt::InlineBackspace);
                return false;
            }
            0x25 | 0x27 | 0x24 | 0x23 | 0x21 | 0x22 | 0x2E | 0x20 => {
                // 方向/翻页/删除/空格：单词边界，重置。
                send(KeyEvt::InlineReset);
                return false;
            }
            _ => {}
        }
        if (0x70..=0x87).contains(&kb.vkCode) {
            send(KeyEvt::InlineReset);
            return false;
        }
        match char_from_vk(kb.vkCode as u16, kb.scanCode as u16, shift_down()) {
            Some(KeyEvt::Char(c)) => {
                if is_inline_char(c) {
                    send(KeyEvt::InlineChar(c));
                } else {
                    send(KeyEvt::InlineReset);
                }
                false
            }
            Some(KeyEvt::Digit(n)) => {
                send(KeyEvt::InlineChar((b'0' + n) as char));
                false
            }
            _ => false,
        }
    }

    fn is_inline_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '/' | ':')
    }

    /// 账号填充下拉窗按键路由（返回 true = 吞键；false = 放行）。
    /// 与 `inline_handle` 同纪律：普通字符只观察不上报吞（键照常进输入框，
    /// 逻辑层镜像一份做过滤）；导航/回车/Esc 下拉窗可见时吞掉。
    /// 差异有二（都是下拉窗语义决定的）：
    /// - 回车吞（= 填充确认，防表单提前提交；行内是放行的）。
    /// - Tab 放行 + 顺手关窗（跳到下一字段是原生语义，下拉窗跟过去没意义）。
    unsafe fn fill_handle(kb: &KBDLLHOOKSTRUCT) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        // 自己家窗口不参与（填充下拉窗自身点击/按键）。
        {
            let mut pid = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() {
                return false;
            }
        }
        if !super::FILL_VISIBLE.load(Ordering::SeqCst) {
            return false;
        }
        // 诊断：可见期所有按键都记一笔（关窗即停，不长期刷）。
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!("fill: key vk=0x{:X}", kb.vkCode),
        );
        // 修饰组合：快捷键语义，关窗不清过滤（过滤串由 FillReset 清；这里只关窗）。
        if ctrl_or_alt_or_win_down() {
            if kb.vkCode != 0x10 && kb.vkCode != 0xA0 && kb.vkCode != 0xA1 {
                send(KeyEvt::FillReset);
            }
            return false;
        }
        if is_modifier_vk(kb.vkCode) {
            return false;
        }
        match kb.vkCode {
            0x1B => {
                send(KeyEvt::FillEsc);
                return true;
            }
            0x26 => {
                send(KeyEvt::FillNav(-1));
                return true;
            }
            0x28 => {
                send(KeyEvt::FillNav(1));
                return true;
            }
            // Tab：顺手关窗但放行（跳下一字段是原生语义）。
            0x09 => {
                send(KeyEvt::FillReset);
                return false;
            }
            // 回车：填充确认，必须吞（否则表单提前提交）。
            0x0D => {
                send(KeyEvt::FillPick);
                return true;
            }
            0x08 => {
                send(KeyEvt::FillBackspace);
                return false;
            }
            // 方向/翻页/删除/空格：单词边界，关窗不清过滤串（语义见 FillReset 臂）。
            0x25 | 0x27 | 0x24 | 0x23 | 0x21 | 0x22 | 0x2E | 0x20 => {
                send(KeyEvt::FillReset);
                return false;
            }
            _ => {}
        }
        if (0x70..=0x87).contains(&kb.vkCode) {
            send(KeyEvt::FillReset);
            return false;
        }
        match char_from_vk(kb.vkCode as u16, kb.scanCode as u16, shift_down()) {
            Some(KeyEvt::Char(c)) => {
                send(KeyEvt::FillChar(c));
                false
            }
            Some(KeyEvt::Digit(n)) => {
                send(KeyEvt::FillChar((b'0' + n) as char));
                false
            }
            _ => false,
        }
    }

    // ===================== 快速查找钩子快路径（<1ms，仅 Win32） =====================

    /// 返回 true = 吞键；false = 放行。事件直接投递逻辑线程。
    unsafe fn qf_handle(kb: &KBDLLHOOKSTRUCT) -> bool {
        // 注入键放行（密码管理器/自身 SendInput 等）
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            return false;
        }
        let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut fg_pid: u32 = 0;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        if fg_pid == std::process::id() {
            // 自己的窗口前台：会话中仅 Esc 结束（对齐 WPF）
            if QF_ACTIVE.load(Ordering::SeqCst) && kb.vkCode == VK_ESCAPE.0 as u32 {
                send(KeyEvt::QfEnd);
                return true;
            }
            return false;
        }

        // F2 重命名追踪（Explorer 焦点移到重命名框有延迟）
        if kb.vkCode == VK_F2 {
            LAST_F2_MS.store(now_ms(), Ordering::SeqCst);
            LAST_F2_FG.store(fg.0 as isize, Ordering::SeqCst);
        }

        if QF_ACTIVE.load(Ordering::SeqCst) {
            qf_session_key(fg, kb)
        } else {
            qf_try_start(fg, kb)
        }
    }

    /// 会话中：全面接管键盘，防止 Explorer 处理任何按键。
    unsafe fn qf_session_key(fg: HWND, kb: &KBDLLHOOKSTRUCT) -> bool {
        let frame = QF_FRAME.load(Ordering::SeqCst);
        // 前台已离开目标资源管理器 → 结束会话并放行
        if !still_target_explorer(frame, fg) {
            send(KeyEvt::QfEnd);
            return false;
        }
        // 焦点落入可编辑控件（F2 迟到/地址栏/搜索框）→ 结束并放行
        if crate::explorer_shell::focus_is_edit_box(frame) {
            send(KeyEvt::QfEnd);
            return false;
        }
        // 修饰键本身吞掉（会话期间修饰键状态仍可被 GetAsyncKeyState 观测）
        if is_modifier_vk(kb.vkCode) {
            return true;
        }

        let ctrl = key_down(VK_CONTROL);
        let alt = key_down(VK_MENU);
        let win = key_down(VK_LWIN) || key_down(VK_RWIN);

        // Ctrl+1..9：快选对应行
        if ctrl && !alt && !win && (0x31..=0x39).contains(&kb.vkCode) {
            send(KeyEvt::QfQuickSelect((kb.vkCode - 0x31) as u8));
            return true;
        }
        // 其它修饰键组合：结束会话并放行（热键/系统快捷键可用）
        if ctrl || alt || win {
            send(KeyEvt::QfEnd);
            return false;
        }

        match kb.vkCode as u16 {
            v if v == VK_ESCAPE.0 => send(KeyEvt::QfEsc),
            v if v == VK_RETURN.0 => send(KeyEvt::QfEnter),
            v if v == VK_UP.0 => send(KeyEvt::QfUp),
            v if v == VK_DOWN.0 => send(KeyEvt::QfDown),
            v if v == VK_LEFT.0 => send(KeyEvt::QfPage(-1)),
            v if v == VK_RIGHT.0 => send(KeyEvt::QfPage(1)),
            v if v == VK_BACK.0 => send(KeyEvt::QfBackspace),
            0x21 => send(KeyEvt::QfPage(-1)), // Page Up
            0x22 => send(KeyEvt::QfPage(1)),  // Page Down
            v if v == VK_HOME.0 => send(KeyEvt::QfHome),
            v if v == VK_END.0 => send(KeyEvt::QfEndKey),
            v if v == VK_DELETE.0 => return true, // Delete：忽略（对齐 WPF）
            _ => {
                // 可打印字符入检索词，其余键吞掉
                if let Some(c) = char_for_qf(kb.vkCode, kb.scanCode) {
                    if c >= ' ' {
                        send(KeyEvt::QfChar(c));
                    }
                }
                return true;
            }
        }
        true
    }

    /// 空闲：判断是否在 Explorer/桌面文件列表上下文打字，是则吞键并启动会话。
    unsafe fn qf_try_start(fg: HWND, kb: &KBDLLHOOKSTRUCT) -> bool {
        let vk = kb.vkCode;
        // 导航/功能键等不触发会话（对齐 WPF TryStartSessionInHook 排除表）
        if matches!(
            vk,
            0x1B | 0x0D | 0x08 | 0x25 | 0x26 | 0x27 | 0x28 | 0x2E | 0x09 | 0x91 | 0x90 | 0x2C | 0x20
        ) || (0x70..=0x87).contains(&vk)
        {
            return false;
        }
        if is_modifier_vk(vk) {
            return false;
        }
        if ctrl_or_alt_or_win_down() {
            return false;
        }

        let is_desktop = crate::explorer_shell::is_desktop_hwnd(fg.0 as isize);
        let frame = if is_desktop {
            fg
        } else {
            match crate::explorer_shell::find_cabinet_frame(fg.0 as isize) {
                Some(f) => HWND(f as *mut _),
                None => return false,
            }
        };
        // 焦点在编辑框（地址栏/搜索框/重命名）→ 不启动
        if crate::explorer_shell::focus_is_edit_box(frame.0 as isize) {
            return false;
        }

        // F2 刚在同一窗口按下：字符留给重命名编辑框
        let last_ms = LAST_F2_MS.load(Ordering::SeqCst);
        if last_ms != 0 {
            let since = now_ms().saturating_sub(last_ms);
            let last_fg = LAST_F2_FG.load(Ordering::SeqCst);
            if since < 1500 && (last_fg == fg.0 as isize || last_fg == frame.0 as isize) {
                return false;
            }
        }

        let Some(ch) = char_for_qf(vk, kb.scanCode) else {
            return false;
        };
        if ch <= ' ' {
            return false;
        }

        // 吞键并启动会话（hook 侧先置位，逻辑线程异步解析文件夹）
        qf_set_session(frame.0 as isize);
        send(KeyEvt::QfStart {
            frame: frame.0 as isize,
            desktop: is_desktop,
            ch,
        });
        true
    }

    /// 会话中快速判断前台是否仍是目标资源管理器（对齐 WPF IsStillTargetExplorer）。
    unsafe fn still_target_explorer(frame: isize, fg: HWND) -> bool {
        if frame == 0 {
            return false;
        }
        if fg.0 as isize == frame {
            return true;
        }
        crate::explorer_shell::find_cabinet_frame(fg.0 as isize) == Some(frame)
    }

    /// WPF IsModifierKey：Shift/Ctrl/Alt/CapsLock/左右修饰/Win。
    fn is_modifier_vk(vk: u32) -> bool {
        matches!(vk, 0x10 | 0x11 | 0x12 | 0x14 | 0xA0..=0xA5 | 0x5B | 0x5C)
    }

    /// 快速查找字符：复用弹窗 VK→char 表（数字作为字符）。
    /// 空格不作为会话首字符（桌面/资源管理器空格是选中，不是打字）。
    fn char_for_qf(vk: u32, scan: u32) -> Option<char> {
        if vk == 0x20 {
            return Some(' ');
        }
        match char_from_vk(vk as u16, scan as u16, shift_down()) {
            Some(KeyEvt::Char(c)) => Some(c),
            Some(KeyEvt::Digit(n)) => Some((b'0' + n) as char),
            _ => None,
        }
    }

    pub fn alt_physically_down() -> bool {
        unsafe { key_down(VK_MENU) }
    }

    unsafe fn key_down(vk: VIRTUAL_KEY) -> bool {
        (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0
    }

    fn shift_down() -> bool {
        if super::IGNORE_PHYS_MOD.load(Ordering::SeqCst) & crate::settings::MOD_SHIFT != 0 {
            return false;
        }
        unsafe {
            ((GetAsyncKeyState(VK_SHIFT.0 as i32) as u16) & 0x8000 != 0)
                || super::SHIFT_HELD.load(Ordering::SeqCst)
        }
    }

    /// 批量推进判定用的修饰键：**只信自记账位**（`SHIFT_HELD`/`CTRL_HELD`/`ALT_HELD`）。
    ///
    /// 为何不读 `key_down`（`GetAsyncKeyState`）：被钩子吞掉的键不进系统输入队列 →
    /// 物理键态会停在过期值。文件头 134-140 行记着同源的实测 bug（Alt 呼出热键匹配失败
    /// 就是这么来的）。这里尤其不能写成「物理态 OR 自记账」：一旦物理态卡在 down，
    /// 用户在输入框里打一个 `v` 就会被当成 Ctrl+V 推进队列。
    fn ctrl_latch() -> bool {
        super::CTRL_HELD.load(Ordering::SeqCst)
    }
    fn alt_latch() -> bool {
        super::ALT_HELD.load(Ordering::SeqCst)
    }
    fn shift_latch() -> bool {
        super::SHIFT_HELD.load(Ordering::SeqCst)
    }

    fn ctrl_or_alt_or_win_down() -> bool {
        unsafe {
            // 吞键会让 GetAsyncKeyState 失真，补自记账位（Alt/Win 尤甚）。
            // IGNORE_PHYS_MOD：呼出热键的修饰键在 keyup 前不认物理态，
            // 记账位也不认——否则合成 keyup 前的自动重复把 Alt 记上之后，
            // 普通字母全部被当成组合键丢掉（第二次呼出打不了字）。
            let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
            let mut phys = 0u32;
            if (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16) & 0x8000 != 0 {
                phys |= crate::settings::MOD_CONTROL;
            }
            if (GetAsyncKeyState(VK_MENU.0 as i32) as u16) & 0x8000 != 0 {
                phys |= crate::settings::MOD_ALT;
            }
            if (GetAsyncKeyState(VK_LWIN.0 as i32) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16) & 0x8000 != 0
            {
                phys |= crate::settings::MOD_WIN;
            }
            let mut latch = 0u32;
            if super::CTRL_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_CONTROL;
            }
            if super::ALT_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_ALT;
            }
            if super::WIN_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_WIN;
            }
            super::modifier_blocks_typing(ignore, phys, latch)
        }
    }

    /// 当前修饰键状态（WPF RegisterHotKey 原值；CapsLock 读物理按下）。
    /// 与自记账位取并集：面板可见时 Alt 的 keydown 被吞会让物理状态读不到。
    pub fn current_modifiers() -> u32 {
        unsafe {
            // 忽略位同时盖住物理态和记账位。只盖物理态时，卡住的 ALT_HELD
            // 仍会让 Alt+` 再次匹配，第二次呼出刚打开就被关掉，穿透规则也会漏键。
            let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
            let mut phys = 0u32;
            let mut latch = 0u32;
            if key_down(VK_CONTROL) {
                phys |= crate::settings::MOD_CONTROL;
            }
            if super::CTRL_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_CONTROL;
            }
            if key_down(VK_MENU) {
                phys |= crate::settings::MOD_ALT;
            }
            if super::ALT_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_ALT;
            }
            if key_down(VK_SHIFT) {
                phys |= crate::settings::MOD_SHIFT;
            }
            if super::SHIFT_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_SHIFT;
            }
            if key_down(VK_LWIN) || key_down(VK_RWIN) {
                phys |= crate::settings::MOD_WIN;
            }
            if super::WIN_HELD.load(Ordering::SeqCst) {
                latch |= crate::settings::MOD_WIN;
            }
            let mut m = super::masked_mods(ignore, phys, latch);
            if (GetAsyncKeyState(0x14 as i32) as u16) & 0x8000 != 0 {
                m |= crate::settings::MOD_CAPS;
            }
            m
        }
    }

    /// 热键匹配用的修饰键。不吃忽略位：忽略位表示呼出键还没真正松开，
    /// 轮选必须还能认出 Alt+呼出键。普通打字仍走 current_modifiers / modifier_blocks_typing。
    fn hotkey_modifiers() -> u32 {
        use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
        unsafe {
            let mut m = 0u32;
            if key_down(VK_CONTROL)
                || (GetAsyncKeyState(0xA2) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA3) as u16) & 0x8000 != 0
                || super::CTRL_HELD.load(Ordering::SeqCst)
            {
                m |= MOD_CONTROL;
            }
            if key_down(VK_MENU)
                || (GetAsyncKeyState(0xA4) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA5) as u16) & 0x8000 != 0
                || super::ALT_HELD.load(Ordering::SeqCst)
            {
                m |= MOD_ALT;
            }
            if key_down(VK_SHIFT)
                || (GetAsyncKeyState(0xA0) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA1) as u16) & 0x8000 != 0
                || super::SHIFT_HELD.load(Ordering::SeqCst)
            {
                m |= MOD_SHIFT;
            }
            if key_down(VK_LWIN) || key_down(VK_RWIN) || super::WIN_HELD.load(Ordering::SeqCst)
            {
                m |= MOD_WIN;
            }
            m |= super::IGNORE_PHYS_MOD.load(Ordering::SeqCst) & (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN);
            m
        }
    }

    fn panel_down() -> bool {
        unsafe {
            let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
            match crate::policy::panel_vk() {
                0x12 => {
                    ignore & crate::settings::MOD_ALT == 0
                        && (key_down(VK_MENU) || super::ALT_HELD.load(Ordering::SeqCst))
                }
                0x5B => {
                    ignore & crate::settings::MOD_WIN == 0
                        && (key_down(VK_LWIN)
                            || key_down(VK_RWIN)
                            || super::WIN_HELD.load(Ordering::SeqCst))
                }
                0x14 => (GetAsyncKeyState(0x14 as i32) as u16) & 0x8000 != 0,
                _ => {
                    ignore & crate::settings::MOD_CONTROL == 0
                        && (key_down(VK_CONTROL) || super::CTRL_HELD.load(Ordering::SeqCst))
                }
            }
        }
    }

    /// 返回 None = 不拦截（修饰键本身 / 修饰键组合 / 不支持的键）。
    fn translate(vk: u32, scan: u32) -> Option<KeyEvt> {
        // 呼出热键必须先于「Ctrl 组合放行」：否则带 Ctrl 的呼出键会进搜索框。
        // 用 hotkey_modifiers 而不是 current_modifiers：后者会把仍按着的呼出 Alt 抹掉，
        // 按住 Alt 再按呼出键就匹配不到，轮选和松手粘贴全断（v0.10.25）。
        let mods = hotkey_modifiers();
        let clip = crate::settings::Hotkey::new(
            super::CLIP_MOD.load(Ordering::SeqCst),
            super::CLIP_VK.load(Ordering::SeqCst),
        );
        let fj = crate::settings::Hotkey::new(
            super::FJ_MOD.load(Ordering::SeqCst),
            super::FJ_VK.load(Ordering::SeqCst),
        );
        let batch = crate::settings::Hotkey::new(
            super::BATCH_MOD.load(Ordering::SeqCst),
            super::BATCH_VK.load(Ordering::SeqCst),
        );
        // CapsLock 物理按下会进 current_modifiers，RegisterHotKey 不认它，匹配时去掉。
        let mods_hot = mods & !crate::settings::MOD_CAPS;
        if clip.matches(mods, vk) || clip.matches(mods_hot, vk) {
            // 连打轮选（issue #5）：修饰键自上次热键按下/呼出后没松过 →
            // 重复热键 = 选中下一条（不隐藏）；松开过 → 沿用老语义 Toggle（隐藏）。
            // 无修饰热键没有可松的键，一律走 Toggle（见 clip_combo_broken 注释）。
            let held = super::CLIP_MOD.load(Ordering::SeqCst) != 0
                && !super::CYCLE_MOD_RELEASED.load(Ordering::SeqCst);
            // 本次按下即消费（下一次之前松没松开，由 keyup 记账决定）。
            super::CYCLE_MOD_RELEASED.store(false, Ordering::SeqCst);
            if held {
                super::CYCLE_ARMED.store(true, Ordering::SeqCst);
                super::CYCLE_COMBO_MOD.store(
                    super::CLIP_MOD.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                if ALT_ARMED.load(Ordering::SeqCst) {
                    ALT_COMBO.store(true, Ordering::SeqCst);
                }
                return Some(KeyEvt::CycleNext);
            }
            return Some(KeyEvt::Toggle);
        }
        if fj.matches(mods, vk) || fj.matches(mods_hot, vk) {
            return Some(KeyEvt::FileJumpHotkey);
        }
        if batch.matches(mods, vk) || batch.matches(mods_hot, vk) {
            return Some(KeyEvt::BatchHotkey);
        }
        // Alt+1/2/3：vault 行分字段填充（用户名/密码/TOTP）。
        // Alt+回车：vault 行显式全填（Enter 语义随打开路径，这个不随）。
        // 只认裸 Alt（Ctrl/Shift/Win 组合走各自语义，如 Alt+Shift 切换输入法）。
        // translate 只在面板可见时被咨询（隐藏时走全局热键/观察通道），
        // 所以这里天然只在快选打开时生效，不影响日常 Alt+数字 / 浏览器全屏。
        // 密码库关着时不认（列表里也不会有 vault 行）。
        if super::VAULT_ENABLED.load(Ordering::SeqCst) && alt_only_down() {
            match vk {
                0x31 => return Some(KeyEvt::VaultField(1)),
                0x32 => return Some(KeyEvt::VaultField(2)),
                0x33 => return Some(KeyEvt::VaultField(3)),
                0x0D => return Some(KeyEvt::VaultAuto),
                _ => {}
            }
        }
        // Vault 自动填充（默认 Ctrl+Alt+L）：放三主热键之后、单键语义之前。
        // 注意与上面的 Toggle 语义不同：面板可见时按它 = 关窗（见逻辑层），
        // 这里只管识别上报，不管可见性（与 FJ/Batch 同 pattern）。
        // 密码库关着时不认（逻辑层 VaultShow 同样会拒收，双保险）。
        if super::VAULT_ENABLED.load(Ordering::SeqCst)
            && (crate::settings::Hotkey::new(
                super::VAULT_MOD.load(Ordering::SeqCst),
                super::VAULT_VK.load(Ordering::SeqCst),
            )
            .matches(mods, vk)
                || crate::settings::Hotkey::new(
                    super::VAULT_MOD.load(Ordering::SeqCst),
                    super::VAULT_VK.load(Ordering::SeqCst),
                )
                .matches(mods_hot, vk))
        {
            return Some(KeyEvt::VaultHotkey);
        }
        // Ctrl+P：切换选中条目置顶（仅 Ctrl，无 Alt/Win，避免吞掉系统组合）
        if ctrl_only_down() && vk == 0x50 {
            return Some(KeyEvt::PinToggle);
        }
        // Ctrl+Space：切换预览（不受搜索态限制——搜索中 Space 被当分词符，
        // 预览只能靠这个组合触发）
        if ctrl_only_down() && vk == 0x20 {
            return Some(KeyEvt::PreviewToggle);
        }
        // 面板主键组合（WPF PanelModifierKey）：m+N 快贴、m+Tab 短语过滤。
        // 注意：主键=Ctrl 时 Ctrl+P 上已优先；此处处理数字与 Tab。
        if panel_down() {
            match vk {
                0x30..=0x39 => return Some(KeyEvt::QuickNum((vk - 0x30) as u8)),
                0x60..=0x69 => return Some(KeyEvt::QuickNum((vk - 0x60) as u8)),
                0x09 => return Some(KeyEvt::QuickTab),
                _ => {}
            }
        }
        // 自定义翻页（默认同 WPF：Ctrl+- / Ctrl+=），须在修饰键放行之前匹配。
        if crate::settings::Hotkey::new(
            super::PAGE_UP_MOD.load(Ordering::SeqCst),
            super::PAGE_UP_VK.load(Ordering::SeqCst),
        )
        .matches(mods, vk)
        {
            return Some(KeyEvt::PgUp);
        }
        if crate::settings::Hotkey::new(
            super::PAGE_DN_MOD.load(Ordering::SeqCst),
            super::PAGE_DN_VK.load(Ordering::SeqCst),
        )
        .matches(mods, vk)
        {
            return Some(KeyEvt::PgDn);
        }
        if vk == VK_RETURN.0 as u32 && ctrl_only_down() {
            return Some(KeyEvt::CtrlEnter);
        }
        // Ctrl+C：裸 Ctrl 才认（Shift/Alt 组合走各自语义）；上报但不吞，
        // 调用方按上下文决定吞/放（预览选区复制 vs TextInput 原生复制）。
        if vk == 0x43 && ctrl_only_down() && !shift_down() {
            return Some(KeyEvt::CtrlC);
        }
        unsafe {
            if vk == VK_RETURN.0 as u32
                && shift_down()
                && !key_down(VK_CONTROL)
                && !key_down(VK_MENU)
            {
                return Some(KeyEvt::ShiftEnter);
            }
            if shift_down() && !key_down(VK_CONTROL) && !key_down(VK_MENU) {
                if vk == VK_UP.0 as u32 {
                    return Some(KeyEvt::ShiftUp);
                }
                if vk == VK_DOWN.0 as u32 {
                    return Some(KeyEvt::ShiftDown);
                }
            }
        }
        // Ctrl+Shift+V：队列一次性合并粘贴（必须在「修饰键一律放行」之前判）。
        if vk == 0x56 && shift_down() && ctrl_only_down() {
            return Some(KeyEvt::PasteQueueAll);
        }
        if ctrl_or_alt_or_win_down() {
            return None;
        }
        let shifted = shift_down();
        let vk = VIRTUAL_KEY(vk as u16);
        match vk {
            VK_BACK => Some(KeyEvt::Backspace),
            VK_RETURN => Some(KeyEvt::Enter),
            VK_ESCAPE => Some(KeyEvt::Esc),
            VK_DELETE => Some(KeyEvt::Delete),
            VK_HOME => Some(KeyEvt::Home),
            VK_END => Some(KeyEvt::End),
            VK_PRIOR => Some(KeyEvt::PgUp),
            VK_NEXT => Some(KeyEvt::PgDn),
            VK_UP => Some(KeyEvt::Up),
            VK_DOWN => Some(KeyEvt::Down),
            VK_LEFT => Some(KeyEvt::Left),
            VK_RIGHT => Some(KeyEvt::Right),
            VK_TAB => Some(KeyEvt::Tab),
            _ if vk.0 == 0x20 => Some(KeyEvt::Space),
            // Menu 键（VK_APPS）：对选中条目打开上下文菜单
            _ if vk.0 == 0x5D => Some(KeyEvt::Menu),
            _ => char_from_vk(vk.0, scan as u16, shifted),
        }
    }

    fn ctrl_only_down() -> bool {
        unsafe {
            let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
            let ctrl = ignore & crate::settings::MOD_CONTROL == 0 && key_down(VK_CONTROL);
            let alt = ignore & crate::settings::MOD_ALT == 0 && key_down(VK_MENU);
            let win = ignore & crate::settings::MOD_WIN == 0
                && (key_down(VK_LWIN) || key_down(VK_RWIN));
            ctrl && !alt && !win
        }
    }

    /// 裸 Alt（Alt 按着，Ctrl/Shift/Win 全松）：VaultField 与 AltTap 的前置判定。
    fn alt_only_down() -> bool {
        unsafe {
            let ignore = super::IGNORE_PHYS_MOD.load(Ordering::SeqCst);
            if ignore & crate::settings::MOD_ALT != 0 {
                return false;
            }
            key_down(VK_MENU)
                && (ignore & crate::settings::MOD_CONTROL != 0 || !key_down(VK_CONTROL))
                && (ignore & crate::settings::MOD_SHIFT != 0 || !key_down(VK_SHIFT))
                && (ignore & crate::settings::MOD_WIN != 0
                    || !(key_down(VK_LWIN) || key_down(VK_RWIN)))
        }
    }

    /// VK → 字符：交给 `ToUnicodeEx` 按**当前键盘布局**翻译（对齐 WPF
    /// `LowLevelKeyboardText.VkToChar`）。
    ///
    /// 这里原先是手写的 US 布局表，数字行上档写成 `"!@#$%^&*()"[(vk - 0x30)]`
    /// ——索引整体右移一位：Shift+1 出 `@`、Shift+2 出 `#`，每个键都拿到**右邻**
    /// 键的字符；非 US 布局更会整片错乱。真正要的是「用户按了什么，就按他自己的
    /// 布局翻译成什么」，这件事只有 `ToUnicodeEx` 做得到。
    ///
    /// 数字仍走 `KeyEvt::Digit`（快贴/筛选取值依赖它），只有上档符号走翻译。
    fn char_from_vk(vk: u16, scan: u16, shifted: bool) -> Option<KeyEvt> {
        match vk {
            0x30..=0x39 if !shifted => return Some(KeyEvt::Digit((vk - 0x30) as u8)),
            // 小键盘数字：NumLock 开启时按键码落到这一段，同样作为数字输入
            0x60..=0x69 => return Some(KeyEvt::Digit((vk - 0x60) as u8)),
            _ => {}
        }
        Some(KeyEvt::Char(unsafe { vk_to_char(vk, scan) }?))
    }

    /// 按键码 + 扫描码 → 字符（布局感知）。
    unsafe fn vk_to_char(vk: u16, scan: u16) -> Option<char> {
        let mut state = [0u8; 256];
        if shift_down() {
            // 左右 Shift 都要置位，否则右 Shift 打字会在翻译层被当成没按
            state[0x10] = 0x80;
            state[0xA0] = 0x80;
        }
        // CapsLock 是切换键：钩子线程里 GetKeyState 只反映本线程队列的陈旧状态，
        // 用 GetAsyncKeyState 的全局低位（切换态）。纵有偏差也只影响回显大小写，
        // 检索本身大小写不敏感。
        if (GetAsyncKeyState(0x14) as u16) & 0x0001 != 0 {
            state[0x14] = 0x01;
        }
        let layout = GetKeyboardLayout(0);
        let mut buf = [0u16; 8];
        let n = ToUnicodeEx(
            vk as u32,
            scan as u32,
            &state,
            &mut buf,
            0,
            Some(layout),
        );
        if n < 0 {
            // 死键（带音标的布局）：必须再调一次把它从布局状态里冲掉，
            // 否则下一个键会被粘上变音符；本次不产字符。
            let mut flush = [0u16; 8];
            ToUnicodeEx(vk as u32, scan as u32, &state, &mut flush, 0, Some(layout));
            return None;
        }
        if n != 1 {
            return None;
        }
        char::from_u32(buf[0] as u32).filter(|c| !c.is_control())
    }

    fn vk_to_mod_bit(vk: u32) -> u32 {
        match vk {
            0x14 => crate::settings::MOD_CAPS,
            0x10 | 0xA0 | 0xA1 => crate::settings::MOD_SHIFT,
            0x11 | 0xA2 | 0xA3 => crate::settings::MOD_CONTROL,
            0x12 | 0xA4 | 0xA5 => crate::settings::MOD_ALT,
            0x5B | 0x5C => crate::settings::MOD_WIN,
            _ => 0,
        }
    }

    fn family_physically_down(bit: u32) -> bool {
        unsafe {
            match bit {
                crate::settings::MOD_CONTROL => {
                    key_down(VK_CONTROL)
                        || (GetAsyncKeyState(0xA2) as u16) & 0x8000 != 0
                        || (GetAsyncKeyState(0xA3) as u16) & 0x8000 != 0
                }
                crate::settings::MOD_SHIFT => {
                    key_down(VK_SHIFT)
                        || (GetAsyncKeyState(0xA0) as u16) & 0x8000 != 0
                        || (GetAsyncKeyState(0xA1) as u16) & 0x8000 != 0
                }
                crate::settings::MOD_ALT => {
                    key_down(VK_MENU)
                        || (GetAsyncKeyState(0xA4) as u16) & 0x8000 != 0
                        || (GetAsyncKeyState(0xA5) as u16) & 0x8000 != 0
                }
                crate::settings::MOD_WIN => key_down(VK_LWIN) || key_down(VK_RWIN),
                crate::settings::MOD_CAPS => (GetAsyncKeyState(0x14) as u16) & 0x8000 != 0,
                _ => false,
            }
        }
    }

    fn update_pt_latch(vk: u32, down: bool) {
        let bit = vk_to_mod_bit(vk);
        if bit == 0 {
            return;
        }
        let mut latch = super::PT_LATCH.load(Ordering::SeqCst);
        if down {
            if super::PT_CFG.lock().unwrap().enabled {
                latch |= bit;
            }
        } else {
            latch &= !bit;
            if family_physically_down(bit) {
                latch |= bit;
            }
        }
        super::PT_LATCH.store(latch, Ordering::SeqCst);
    }

    /// 钩子句柄与安装线程都还在。只剩陈旧句柄（线程已被 WM_QUIT 抽走）算死。
    // swap_hook 不再拿它做门闩：句柄还在不代表系统没把钩子摘掉。
    #[allow(dead_code)]
    pub fn hook_alive() -> bool {
        HOOK.load(Ordering::SeqCst) != 0 && HOOK_TID.load(Ordering::SeqCst) != 0
    }

    /// 消息循环近 5 秒内还在抽消息。句柄还在但循环停了，系统已经把键盘钩子摘掉。
    /// 反过来不成立：循环还在，钩子也可能已经被静默摘掉。
    #[allow(dead_code)]
    pub fn pump_fresh() -> bool {
        let pump = PUMP_MS.load(Ordering::SeqCst);
        pump != 0 && now_ms().saturating_sub(pump) < 5000
    }

    /// 钩子线程上的 message-only 窗口过程。只用来让该线程持有桌面关联，
    /// 否则 WH_KEYBOARD_LL 装上也不会被调用（鼠标钩子没有这个限制）。
    unsafe extern "system" fn kbd_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == 0x0113 {
            PUMP_MS.store(now_ms(), Ordering::Relaxed);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// 在**专用线程**安装 LL 键盘钩子并跑消息循环（LL 钩子要求安装线程
    /// 取消息，且回调超时会被系统静默摘钩——故不能装在 Slint UI 线程，
    /// 详见 HOOK_TID 注释）。同步等待安装结果，失败返回 false。
    pub fn install() -> bool {
        let _guard = SWAP_LOCK.lock().unwrap();
        // 句柄还在、线程也还在才算活着。只剩陈旧句柄（线程已被 WM_QUIT 抽走）
        // 会让后面的 install 直接 return，钩子其实已卸 —— 表现就是呼出后按键全穿透。
        if HOOK.load(Ordering::SeqCst) != 0 && HOOK_TID.load(Ordering::SeqCst) != 0 {
            return true;
        }
        spawn_hook()
    }

    /// 先装新钩，再卸旧钩。系统静默摘钩后句柄和消息泵都还在，必须靠这次换钩复活。
    pub fn swap_hook() {
        let _guard = SWAP_LOCK.lock().unwrap();
        let old_hook = HOOK.load(Ordering::SeqCst);
        let old_tid = HOOK_TID.load(Ordering::SeqCst);
        if !spawn_hook() {
            return;
        }
        let new_hook = HOOK.load(Ordering::SeqCst);
        let new_tid = HOOK_TID.load(Ordering::SeqCst);
        if old_hook != 0 && old_hook != new_hook {
            unsafe {
                let _ = UnhookWindowsHookEx(HHOOK(old_hook as *mut _));
            }
        }
        if old_tid != 0 && old_tid != new_tid {
            unsafe {
                let _ = PostThreadMessageW(old_tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn spawn_hook() -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("clipx-kbd-hook".into())
            .spawn(move || unsafe {
                // 先建 message-only 窗口再装钩子。只 Peek/GetMessage、没有窗口的线程
                // 能收到 WH_MOUSE_LL，但 WH_KEYBOARD_LL 会装上却永不回调，按键全部穿透。
                // 窗口同时把消息队列建好，uninstall 的 WM_QUIT 才不会丢。
                use windows::Win32::Foundation::HINSTANCE;
                use windows::Win32::System::LibraryLoader::GetModuleHandleW;
                let hinstance = HINSTANCE(
                    GetModuleHandleW(None)
                        .map(|m| m.0)
                        .unwrap_or(std::ptr::null_mut()),
                );
                let class_name = windows::core::w!("clipx_kbd_hook");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(kbd_wndproc),
                    hInstance: hinstance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    windows::core::w!("clipx-kbd-hook"),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinstance),
                    None,
                )
                .unwrap_or(HWND(std::ptr::null_mut()));
                let tid = GetCurrentThreadId();
                // 成功之前不要写 HOOK_TID。重叠换钩时旧线程还活着，提前覆盖会让
                // 随后的 WM_QUIT 投到这条新线程上。
                match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) {
                    Ok(handle) => {
                        let raw = handle.0 as isize;
                        HOOK.store(raw, Ordering::SeqCst);
                        HOOK_TID.store(tid, Ordering::SeqCst);
                        if hwnd.0 as isize != 0 {
                            let _ = SetTimer(Some(hwnd), 1, 1000, None);
                        }
                        PUMP_MS.store(now_ms(), Ordering::SeqCst);
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("kbd hook installed h=0x{:X} hwnd=0x{:X}", raw, hwnd.0 as isize),
                        );
                        // 消息循环：只为让 LL 钩子回调得以投递；收到 WM_QUIT
                        // （uninstall 投递）即退出。卸钩用局部句柄，避免与
                        // 并发的 reinstall 竞态时误卸新钩子。
                        // 先进循环再回执。还没 GetMessage 就把旧钩摘掉，这一下按键会把新钩拖超时被系统摘掉。
                        let my_hook = handle;
                        let _ = PostThreadMessageW(tid, 0x8000, WPARAM(0), LPARAM(0));
                        let mut msg = MSG::default();
                        let mut ready = false;
                        loop {
                            let r = GetMessageW(&mut msg, None, 0, 0);
                            if !ready {
                                ready = true;
                                let _ = tx.send(true);
                            }
                            if r.0 <= 0 {
                                break;
                            }
                            PUMP_MS.store(now_ms(), Ordering::Relaxed);
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        if hwnd.0 as isize != 0 {
                            let _ = KillTimer(Some(hwnd), 1);
                            let _ = DestroyWindow(hwnd);
                        }
                        let _ = UnhookWindowsHookEx(my_hook);
                        // 只有自己仍是当前钩子时才清心跳。重叠换钩后这里是旧线程退出，
                        // 无条件清零会把新钩的 PUMP_MS 抹掉。
                        if HOOK.compare_exchange(raw, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                            PUMP_MS.store(0, Ordering::SeqCst);
                        }
                        let _ = HOOK_TID.compare_exchange(tid, 0, Ordering::SeqCst, Ordering::SeqCst);
                    }
                    Err(e) => {
                        if hwnd.0 as isize != 0 {
                            let _ = DestroyWindow(hwnd);
                        }
                        crate::win_popup::append_debug_log(
                            "hotkey_debug.log",
                            &format!("kbd hook install FAILED: {e}"),
                        );
                        let _ = tx.send(false);
                    }
                }
            });
        match spawned {
            Err(_) => false,
            Ok(_) => rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false),
        }
    }

    pub fn uninstall() {
        let hhk = HOOK.swap(0, Ordering::SeqCst);
        if hhk != 0 {
            unsafe {
                // 跨线程卸钩是合法的（句柄全局有效）；线程随后收到 WM_QUIT
                // 退出，其内部的兜底 Unhook 对已卸句柄只是无害的失败调用。
                let _ = UnhookWindowsHookEx(HHOOK(hhk as *mut _));
            }
        }
        let tid = HOOK_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    #[cfg(test)]
    mod alt_tap_tests {
        use super::*;

        /// 回归：Alt 单击菜单的 armed 位**不得跨可见会话存活**。
        ///
        /// 旧实现：可见会话吞下 Alt↓（armed 置位）→ Alt+` 隐藏（Alt↑ 因
        /// `handle_alt_up` 的可见性门未被消费、armed 残留）→ 下次 Alt+` 呼出，
        /// Alt↓ 放行给系统、Alt↑ 却被残留 armed 吞掉 → 系统从此认为 Alt 按着，
        /// `ctrl_or_alt_or_win_down` 恒真，所有普通键放行给前台应用 ——
        /// 弹窗开着但打字不检索、回车不粘贴、Esc 关不掉，只有精确热键组合
        /// （Alt+` 等）仍匹配（用户实测路径，2026-10-09）。
        #[test]
        fn alt_armed_does_not_survive_visibility_transition() {
            crate::keyboard_hook::set_visible(true);
            // 弹窗可见时的裸 Alt↓：吞 + 置 armed（Ctrl/Win 未按，测试环境恒真）。
            assert!(handle_alt_down(0x12, false));
            assert!(ALT_ARMED.load(Ordering::SeqCst));
            // Alt+` 隐藏（可见性切换）：armed 必须随会话清掉。
            crate::keyboard_hook::set_visible(false);
            assert!(!ALT_ARMED.load(Ordering::SeqCst));
            assert!(!ALT_COMBO.load(Ordering::SeqCst));
            // 再次呼出：armed 仍为空 → 下一次 Alt↑ 不再被吞（放行给系统，
            // 系统见过的 keydown 有着落，键位状态不再单边残缺）。
            crate::keyboard_hook::set_visible(true);
            assert!(!handle_alt_up(0x12));
            crate::keyboard_hook::set_visible(false);
        }
    }
}

#[cfg(windows)]
pub use platform::{
    clear_alt_tap_state, current_modifiers, heal_stuck_modifiers, install, release_hotkey_modifiers,
    uninstall,
};
// ignore_clip_mods_until_release 定义在本模块顶层（非 platform）

/// 重装钩子（看门狗/显隐时调用）：Slint 主线程偶发长阻塞（全量推行）会被系统
/// 静默摘钩且不报错；重装存活钩只是走一遍链（微秒级），摘掉的则复活。
/// 2026-09-22 钩子已搬专用线程（见 HOOK_TID 注释），被摘概率趋零；本函数
/// 保留为看门狗兜底，uninstall+install 的毫秒级无钩间隙在呼出时刻可接受。
/// 钩子线程仍在时不再先卸后装：30s 看门狗与每次显隐都走这里，对活钩 uninstall
/// 会留下无钩间隙，迟到的 WM_QUIT 还可能抽死刚装上的新线程，按键全部穿透。
/// 静默摘钩后句柄和泵都还在，pump_fresh 看不出来。所以每次都先装新钩再卸旧钩。
/// 2026-12-07：看门狗每 30 秒都进来。活钩也换，会把正在吃键的钩子拆掉，
/// 呼出后按键又穿透。看门狗只在句柄或线程没了才换；呼出走 `revive`。
#[cfg(windows)]
pub fn reinstall() {
    if platform::hook_alive() {
        return;
    }
    platform::swap_hook();
}

/// 呼出时换一条新钩。系统静默摘钩后句柄和消息泵都还在，`reinstall` 会当成活的跳过。
/// 钩子刚收过热键就不换：每次呼出都换，新线程还没进消息循环就把旧钩摘掉，
/// 第一次赶在换钩前打完，后面的键全部穿透。
#[cfg(windows)]
pub fn revive() {
    if platform::hook_alive() && platform::pump_fresh() && platform::hook_recent(2_000) {
        return;
    }
    platform::swap_hook();
}

#[cfg(windows)]
pub fn hook_hits() -> u64 {
    platform::hook_hits()
}

#[cfg(not(windows))]
pub fn reinstall() {}

#[cfg(not(windows))]
pub fn revive() {}

#[cfg(not(windows))]
pub fn hook_hits() -> u64 {
    0
}

#[cfg(not(windows))]
mod fallback {
    pub fn install() -> bool {
        true
    }
    pub fn uninstall() {}

    pub fn current_modifiers() -> u32 {
        0
    }
    /// 见 Windows 版 `platform::clear_alt_tap_state`：非 Windows 无 Alt 吞键路径。
    pub fn clear_alt_tap_state() {}
    /// 见 Windows 版 platform::heal_stuck_modifiers：非 Windows 无 SendInput/物理键态。
    pub fn heal_stuck_modifiers() {}
    pub fn release_hotkey_modifiers() {}
}

#[cfg(not(windows))]
pub use fallback::{
    clear_alt_tap_state, current_modifiers, heal_stuck_modifiers, install, release_hotkey_modifiers,
    uninstall,
};

fn live_should_passthrough(vk: u32) -> bool {
    let cfg = PT_CFG.lock().unwrap().clone();
    let latch = PT_LATCH.load(Ordering::SeqCst) | current_modifiers();
    should_passthrough(&cfg, latch, vk)
}

fn is_essential_panel_key(vk: u32) -> bool {
    matches!(
        vk,
        0x1B | 0x0D | 0x08 | 0x2E | 0x25 | 0x26 | 0x27 | 0x28 | 0x24 | 0x23 | 0x21 | 0x22
    )
}

fn is_passthrough_mod_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x14 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// 系统截图键：弹窗可见时必须放行给系统，否则 PrtSc / Win+Shift+S / Win+PrtSc 全部失效。
/// 只认这几组，其余未识别键照旧吞，避免回到「按键穿透到前台」的老问题。
/// 这里读物理修饰态（GetAsyncKeyState），因为截图组合要在系统层生效，
/// 不能用钩子的自记账位（被我们吞掉的键不在系统输入队列里）。
fn is_system_screenshot_key(vk: u32) -> bool {
    // PrtSc 单独按 + Win+PrtSc：都是直接给系统的。
    if vk == 0x2C {
        return true;
    }
    // Win+Shift+S（Win11 自带框选截图）。
    if vk == 0x53 {
        #[cfg(windows)]
        {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LSHIFT, VK_LWIN, VK_RSHIFT, VK_RWIN};
            unsafe {
                let win = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16) & 0x8000 != 0
                    || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16) & 0x8000 != 0;
                let shift = (GetAsyncKeyState(VK_LSHIFT.0 as i32) as u16) & 0x8000 != 0
                    || (GetAsyncKeyState(VK_RSHIFT.0 as i32) as u16) & 0x8000 != 0;
                return win && shift;
            }
        }
    }
    false
}

fn family_held(mods: u32, bit: u32) -> bool {
    mods & bit != 0
}

fn mask_matches_exact(required: u32, held: u32) -> bool {
    use crate::settings::{MOD_ALT, MOD_CAPS, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
    family_held(held, MOD_CONTROL) == family_held(required, MOD_CONTROL)
        && family_held(held, MOD_SHIFT) == family_held(required, MOD_SHIFT)
        && family_held(held, MOD_ALT) == family_held(required, MOD_ALT)
        && family_held(held, MOD_WIN) == family_held(required, MOD_WIN)
        && family_held(held, MOD_CAPS) == family_held(required, MOD_CAPS)
}

fn any_mask_held(mask: u32, held: u32) -> bool {
    mask != 0 && (mask & held) != 0
}

fn should_passthrough(cfg: &PassthroughCfg, held: u32, vk: u32) -> bool {
    if !cfg.enabled || is_passthrough_mod_vk(vk) {
        return false;
    }
    if cfg.keep_panel && is_essential_panel_key(vk) {
        return false;
    }
    if !cfg.rules.is_empty() {
        for r in &cfg.rules {
            if mask_matches_exact(r.modifiers, held) && (r.key == 0 || r.key == vk) {
                return true;
            }
        }
    }
    any_mask_held(cfg.mask, held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{PassthroughRule, MOD_CAPS, MOD_CONTROL};

    fn cfg(enabled: bool, mask: u32, keep: bool, rules: Vec<PassthroughRule>) -> PassthroughCfg {
        PassthroughCfg {
            enabled,
            mask,
            keep_panel: keep,
            rules,
        }
    }

    #[test]
    fn passthrough_off_never_leaks() {
        let c = cfg(false, MOD_CAPS, true, vec![]);
        assert!(!should_passthrough(&c, MOD_CAPS, 0x41));
    }

    #[test]
    fn clip_combo_broken_marks_modifier_release() {
        use crate::settings::{MOD_ALT, MOD_SHIFT, MOD_WIN};
        // 按着 = 未破；松开 = 破；多余修饰键不影响判定
        assert!(!clip_combo_broken(MOD_CONTROL, MOD_CONTROL));
        assert!(!clip_combo_broken(
            MOD_CONTROL,
            MOD_CONTROL | MOD_SHIFT
        ));
        assert!(clip_combo_broken(MOD_CONTROL, 0));
        assert!(clip_combo_broken(MOD_CONTROL | MOD_SHIFT, MOD_CONTROL));
        assert!(clip_combo_broken(MOD_ALT, MOD_CONTROL));
        // 无修饰热键：没有可松的键，永远判未破（调用方走正常 Toggle）
        assert!(!clip_combo_broken(0, 0));
        assert!(!clip_combo_broken(0, MOD_WIN));
    }

    #[test]
    fn mod_bit_for_vk_maps_release_to_combo_member() {
        use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
        // 抬起的键本身就是组合成员 → 调用方判必破（不依赖物理键态）
        assert_eq!(mod_bit_for_vk(0x12), MOD_ALT);
        assert_eq!(mod_bit_for_vk(0xA4), MOD_ALT);
        assert_eq!(mod_bit_for_vk(0xA5), MOD_ALT);
        assert_eq!(mod_bit_for_vk(0x11), MOD_CONTROL);
        assert_eq!(mod_bit_for_vk(0xA2), MOD_CONTROL);
        assert_eq!(mod_bit_for_vk(0x10), MOD_SHIFT);
        assert_eq!(mod_bit_for_vk(0x5B), MOD_WIN);
        assert_eq!(mod_bit_for_vk(0xC0), 0);
        // Alt 抬起必破 Alt+` 组合；Ctrl 抬起不破它
        assert!((MOD_ALT & mod_bit_for_vk(0x12)) != 0);
        assert!((MOD_ALT & mod_bit_for_vk(0x11)) == 0);
    }

    #[test]
    fn cycle_release_should_fire_only_on_combo_member_release() {
        use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};
        // Alt+` 轮选：Alt 抬起（记账已清、物理仍报按着的两种现场都覆盖）→ 松手
        assert!(cycle_release_should_fire(MOD_ALT, 0, 0x12));
        assert!(cycle_release_should_fire(MOD_ALT, MOD_ALT, 0x12));
        // Alt+` 轮选：` 抬起、Alt 仍按着 → 不是松手
        assert!(!cycle_release_should_fire(MOD_ALT, MOD_ALT, 0xC0));
        // Win+V 轮选：V 抬起、Win 仍按着 → 不是松手（勿按 CLIP_MOD 误判成破）
        assert!(!cycle_release_should_fire(MOD_WIN, MOD_WIN, 0x56));
        // Win+V 轮选：Win 抬起 → 松手
        assert!(cycle_release_should_fire(MOD_WIN, MOD_WIN, 0x5B));
        assert!(cycle_release_should_fire(MOD_WIN, 0, 0x5C));
        // 串台守卫：Alt 会话 armed 时 Win 抬起（Alt 仍按着）→ 不是松手
        assert!(!cycle_release_should_fire(MOD_ALT, MOD_ALT, 0x5B));
        // 组合缺失/未知键：永不触发
        assert!(!cycle_release_should_fire(0, MOD_WIN, 0x5B));
        assert!(!cycle_release_should_fire(MOD_CONTROL, MOD_CONTROL, 0x56));
    }

    #[test]
    fn winv_cycle_advance_requires_repeat_and_visible() {
        // 同一轮 Win 的重复 V + 面板可见 → 轮选
        assert!(winv_cycle_advance(true, true));
        // 首次 V（新 Win 会话）→ 原生 WinV 语义
        assert!(!winv_cycle_advance(false, true));
        // 面板已隐藏（如松手粘贴后残按）→ 不轮选
        assert!(!winv_cycle_advance(true, false));
        assert!(!winv_cycle_advance(false, false));
    }

    #[test]
    fn inline_tab_matches_down_expand_when_no_prefix() {
        // 列表已展开：Tab 补全选中项
        assert_eq!(inline_tab_evt(true, false, false), Some(KeyEvt::InlineAccept));
        // 收起态前缀命中：直接补全
        assert_eq!(inline_tab_evt(false, true, true), Some(KeyEvt::InlineAccept));
        // 收起态前缀匹配不到（卡片只有 ↓N 项）：与 ↓ 一致展开
        assert_eq!(inline_tab_evt(false, true, false), Some(KeyEvt::InlineExpand));
        // 没有任何行内卡片：放行（不进行内会话）
        assert_eq!(inline_tab_evt(false, false, false), None);
    }

    #[test]
    fn passthrough_caps_letter_but_keeps_esc() {
        let c = cfg(true, MOD_CAPS, true, vec![]);
        assert!(should_passthrough(&c, MOD_CAPS, 0x41));
        assert!(!should_passthrough(&c, MOD_CAPS, 0x1B));
        assert!(!should_passthrough(&c, 0, 0x41));
    }

    #[test]
    fn passthrough_rule_exact_and_wildcard() {
        let exact = cfg(
            true,
            0,
            true,
            vec![PassthroughRule {
                modifiers: MOD_CONTROL,
                key: 0x43,
            }],
        );
        assert!(should_passthrough(&exact, MOD_CONTROL, 0x43));
        assert!(!should_passthrough(&exact, MOD_CONTROL, 0x56));
        let wild = cfg(
            true,
            0,
            true,
            vec![PassthroughRule {
                modifiers: MOD_CONTROL,
                key: 0,
            }],
        );
        assert!(should_passthrough(&wild, MOD_CONTROL, 0x56));
        assert!(!should_passthrough(&wild, 0, 0x56));
    }

    #[test]
    fn paste_advance_arms_only_for_bare_paste_combos() {
        // Ctrl+V：武装
        assert!(paste_advance_arms(0x56, true, false, false));
        // Ctrl+Alt+V（AltGr 之类）：不武装
        assert!(!paste_advance_arms(0x56, true, true, false));
        // 裸 V / Shift+V：不武装 —— 在目标输入框里打一个 `v` 绝不能推进队列
        assert!(!paste_advance_arms(0x56, false, false, false));
        assert!(!paste_advance_arms(0x56, false, false, true));
        // Shift+Insert：武装；Ctrl+Shift+Insert 留给系统
        assert!(paste_advance_arms(0x2D, false, false, true));
        assert!(!paste_advance_arms(0x2D, true, false, true));
        assert!(!paste_advance_arms(0x2D, false, false, false));
        // 其它键不参与
        assert!(!paste_advance_arms(0x43, true, false, false));
        assert!(is_paste_key(0x56));
        assert!(is_paste_key(0x2D));
        assert!(!is_paste_key(0x43));
    }

    #[test]
    fn click_ctrl_ignores_held_key_until_release_after_arm() {
        note_modifier(0x11, true, false);
        arm_click_modifiers();
        assert!(!click_ctrl());
        note_modifier(0x11, false, false);
        assert!(!click_ctrl());
        note_modifier(0x11, true, false);
        assert!(click_ctrl());
        note_modifier(0x11, false, false);
        assert!(!click_ctrl());
        note_modifier(0x10, true, false);
        arm_click_modifiers();
        assert!(!click_shift());
        note_modifier(0x10, false, false);
        note_modifier(0x10, true, false);
        assert!(click_shift());
        note_modifier(0x10, false, false);
    }

    #[test]
    fn injected_hotkey_up_does_not_release_ignore_or_relatch() {
        use crate::settings::MOD_ALT;
        let prev = CLIP_MOD.swap(MOD_ALT, Ordering::SeqCst);
        IGNORE_PHYS_MOD.store(0, Ordering::SeqCst);
        ALT_HELD.store(false, Ordering::SeqCst);
        note_modifier(0x12, true, false);
        assert!(ALT_HELD.load(Ordering::SeqCst));
        ignore_clip_mods_until_release();
        // 合成抬起不能清掉忽略位，否则紧随其后的重复 keydown 会把 Alt 再次记成按下。
        note_modifier(0x12, false, true);
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst) & MOD_ALT, MOD_ALT);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        note_modifier(0x12, true, false);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst) & MOD_ALT, MOD_ALT);
        note_modifier(0x12, false, false);
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst) & MOD_ALT, 0);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        CLIP_MOD.store(prev, Ordering::SeqCst);
        IGNORE_PHYS_MOD.store(0, Ordering::SeqCst);
    }

    #[test]
    fn fill_variants_all_route_to_fill() {
        // 主弹窗隐藏时只转发 is_fill()==true 的键（logic.rs 隐藏分支）：
        // 这里锁死全部 Fill* 变体，将来加新变体漏进 is_fill 就会挂，
        // 不会再出现“窗看得见、上下/回车全没反应”。
        assert!(KeyEvt::FillNav(-1).is_fill());
        assert!(KeyEvt::FillNav(1).is_fill());
        assert!(KeyEvt::FillPick.is_fill());
        assert!(KeyEvt::FillEsc.is_fill());
        assert!(KeyEvt::FillChar('a').is_fill());
        assert!(KeyEvt::FillBackspace.is_fill());
        assert!(KeyEvt::FillReset.is_fill());
        // 非填充键不得混入（误转发会污染输入框过滤串）。
        assert!(!KeyEvt::Up.is_fill());
        assert!(!KeyEvt::Down.is_fill());
        assert!(!KeyEvt::Enter.is_fill());
        assert!(!KeyEvt::Esc.is_fill());
    }

    #[test]
    fn ignored_hotkey_modifier_does_not_block_typing() {
        use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};
        // 物理和记账都报 Alt，但呼出忽略位已武装：不挡打字。
        assert!(!modifier_blocks_typing(MOD_ALT, MOD_ALT, MOD_ALT));
        // 忽略没立：记账 Alt 仍挡。
        assert!(modifier_blocks_typing(0, 0, MOD_ALT));
        assert!(modifier_blocks_typing(0, MOD_ALT, 0));
        // 忽略的是 Alt，Ctrl 仍挡。
        assert!(modifier_blocks_typing(MOD_ALT, MOD_CONTROL, 0));
        assert!(modifier_blocks_typing(MOD_ALT, 0, MOD_CONTROL));
        assert!(modifier_blocks_typing(MOD_ALT, MOD_WIN, MOD_ALT));
        assert!(!modifier_blocks_typing(MOD_ALT | MOD_CONTROL | MOD_WIN, MOD_WIN, MOD_CONTROL));
        // 热键匹配用的修饰位同样要盖住记账，不能只盖物理态。
        assert_eq!(masked_mods(MOD_ALT, MOD_ALT, MOD_ALT), 0);
        assert_eq!(masked_mods(MOD_ALT, MOD_CONTROL, MOD_ALT), MOD_CONTROL);
    }

    #[test]
    fn summon_ignore_does_not_inject_alt_keyup() {
        use crate::settings::{MOD_ALT, MOD_CONTROL};
        // 呼出忽略窗口里 Alt 还按着：不能注入 keyup，否则系统补键把记账卡死。
        assert!(!should_inject_stuck_modifier(MOD_ALT, MOD_ALT, true, false));
        // 忽略的是 Alt，Ctrl 卡在系统侧仍要补。
        assert!(should_inject_stuck_modifier(MOD_ALT, MOD_CONTROL, true, false));
        // 记账已经认为按着：两边一致，不注入。
        assert!(!should_inject_stuck_modifier(0, MOD_ALT, true, true));
        // 物理已松开：不注入，清记账即可。
        assert!(!should_inject_stuck_modifier(0, MOD_ALT, false, true));
        // 忽略窗口之外，系统按着、记账松着：这是丢了 keyup，要补。
        assert!(should_inject_stuck_modifier(0, MOD_ALT, true, false));
    }

    #[test]
    fn visible_backtick_repeat_is_cycle_not_swallowed() {
        // 还没显示：自动重复丢掉，避免 Toggle 连发把刚打开的窗口关掉。
        assert!(summon_repeat_should_swallow(false, true, true));
        assert!(!summon_repeat_should_swallow(false, false, true));
        // 已经显示：按住 Alt 再按呼出键必须送到 translate，走 CycleNext。
        assert!(!summon_repeat_should_swallow(true, true, true));
        assert!(!summon_repeat_should_swallow(true, true, false));
    }

    #[test]
    fn second_show_arms_ignore_before_visible_and_hide_drops_latch() {
        use crate::settings::MOD_ALT;
        let prev = CLIP_MOD.swap(MOD_ALT, Ordering::SeqCst);
        set_visible(false);
        ALT_HELD.store(true, Ordering::SeqCst);
        IGNORE_PHYS_MOD.store(0, Ordering::SeqCst);
        arm_show_modifiers();
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst) & MOD_ALT, MOD_ALT);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        assert!(!is_visible());
        assert!(!modifier_blocks_typing(
            IGNORE_PHYS_MOD.load(Ordering::SeqCst),
            MOD_ALT,
            ALT_HELD.load(Ordering::SeqCst) as u32 * MOD_ALT,
        ));
        set_visible(true);
        assert!(is_visible());
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst) & MOD_ALT, MOD_ALT);
        set_visible(false);
        assert!(!is_visible());
        assert_eq!(IGNORE_PHYS_MOD.load(Ordering::SeqCst), 0);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        CLIP_MOD.store(prev, Ordering::SeqCst);
    }
}
