//! WPF 版对齐：弹窗不取焦点，键盘输入经 WH_KEYBOARD_LL 低级钩子拦截。
//! 弹窗可见期间吞掉普通按键（防止漏给前台应用），翻译后转发给逻辑线程；
//! 修饰键组合（Ctrl/Alt/Win）放行，保证热键与系统快捷键可用。
//!
//! 快速查找（M4）：弹窗隐藏时，Explorer/桌面上下文中的普通字符键触发
//! Everything 快速查找会话；会话期间全面接管键盘（对齐 WPF
//! ExplorerQuickFindController 的钩子快路径，仅 Win32 调用，<1ms）。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// 预览文档正文（docx/md/pptx/xlsx/纯文本/代码）的当前文字选区。
/// GPUI 侧在鼠标松开时写入；钩子据此决定 Ctrl+C 是吞掉（交给预览复制）
/// 还是放行给前台应用原生复制。
static PREVIEW_TEXT_SEL: Mutex<Option<String>> = Mutex::new(None);
static PREVIEW_HAS_TEXT_SEL: AtomicBool = AtomicBool::new(false);

pub fn set_preview_text_selection(text: Option<String>) {
    let text = text.filter(|t| !t.trim().is_empty());
    PREVIEW_HAS_TEXT_SEL.store(text.is_some(), Ordering::Release);
    if let Ok(mut g) = PREVIEW_TEXT_SEL.lock() {
        *g = text;
    }
}

pub fn clear_preview_text_selection() {
    set_preview_text_selection(None);
}

pub fn preview_text_selection() -> Option<String> {
    if !PREVIEW_HAS_TEXT_SEL.load(Ordering::Acquire) {
        return None;
    }
    PREVIEW_TEXT_SEL.lock().ok().and_then(|g| g.clone())
}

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
    /// 资源管理器空格快速预览：打开/切换（frame 为资源管理器顶层 HWND）
    SpacePreviewOpen { frame: isize },
    /// 资源管理器空格快速预览：关闭
    SpacePreviewClose,
    /// Ctrl+Space：切换预览（**不受搜索态限制**，解决"搜了就没法预览"）
    PreviewToggle,
    /// Ctrl+P：切换选中条目置顶/收藏
    PinToggle,
    // ===== 搜索框编辑（不需要光标位置的那部分，见 `docs/KEYMAP.md` §5）=====
    /// Ctrl+A：整串选中（之后的输入/退格替换整串）
    QuerySelectAll,
    /// Ctrl+Z：撤销上一次查询改动
    QueryUndo,
    /// Ctrl+Y：重做
    QueryRedo,
    /// Ctrl+X：复制整串并清空
    QueryCut,
    /// Ctrl+V：把剪贴板文本压成一行塞进搜索框（替换整串）
    QueryPaste,
    /// Ctrl+Backspace：删掉尾部一个词
    QueryBackspaceWord,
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
    /// 按住功能键 + ↑/↓（R2 的延伸）：轮选会话里上下移动选中（-1 上一条 / +1 下一条；
    /// 到头即停，不循环）。发出即算「轮选过」——松开功能键走 CycleRelease 粘贴当前条。
    /// 钩子侧同时吞掉原键（带功能键的方向键绝不穿透：Win+方向键 = 贴靠/最大化）。
    CycleStep(i32),
    /// 按住功能键 + ←/→（R2 的延伸）：轮选会话里左右翻页（-1 上一页 / +1 下一页；
    /// 多文件预览时同样逐文件切换）。同样武装松手粘贴。
    CyclePage(i32),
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
    /// 全局文本输入活动（可打印键/退格/IME 组字键）：驱动无真实 caret 宿主的「输入会话」，
    /// 与行内补全开关无关，也不吞键。
    TextActivity,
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

// ===== 资源管理器空格快速预览（设置页插件）=====
/// 插件总开关（设置页同步；默认为关）。
static SPACE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(false);
/// 预览当前是否打开（钩子/逻辑/watcher 共享）。
static SPACE_PREVIEW_OPEN: AtomicBool = AtomicBool::new(false);
/// 本次空格预览所属的资源管理器顶层窗口：关预览/拦截按键时把误入本进程的前台还回去。
static SPACE_TARGET_FRAME: AtomicIsize = AtomicIsize::new(0);
/// Space 是否处于按下状态（用于忽略按住不放的自动重复，避免反复开关）。
static SPACE_VK_DOWN: AtomicBool = AtomicBool::new(false);
/// 上一次观察到 Space 按下/重复的毫秒时间：漏了 keyup 时用时间判定重复位已陈旧。
static SPACE_VK_DOWN_MS: AtomicU64 = AtomicU64::new(0);
/// 已被空格预览吞掉按下的键位集合（vk & 63）：抬起时配对吞掉，防漏给 Explorer。
static SPACE_SWALLOW_KEYS: AtomicU64 = AtomicU64::new(0);

pub fn set_space_preview_enabled(v: bool) {
    SPACE_PREVIEW_ENABLED.store(v, Ordering::SeqCst);
    if !v {
        SPACE_PREVIEW_OPEN.store(false, Ordering::SeqCst);
    }
}

pub fn set_space_preview_open(v: bool) {
    SPACE_PREVIEW_OPEN.store(v, Ordering::SeqCst);
    if !v {
        SPACE_TARGET_FRAME.store(0, Ordering::SeqCst);
    }
}

pub fn is_space_preview_open() -> bool {
    SPACE_PREVIEW_OPEN.load(Ordering::SeqCst)
}

fn space_swallow_mark(vk: u32) {
    SPACE_SWALLOW_KEYS.fetch_or(1u64 << (vk & 63), Ordering::SeqCst);
}

fn space_swallow_clear(vk: u32) {
    SPACE_SWALLOW_KEYS.fetch_and(!(1u64 << (vk & 63)), Ordering::SeqCst);
}

fn space_swallow_take(vk: u32) -> bool {
    let bit = 1u64 << (vk & 63);
    let mut cur = SPACE_SWALLOW_KEYS.load(Ordering::SeqCst);
    loop {
        if cur & bit == 0 {
            return false;
        }
        match SPACE_SWALLOW_KEYS.compare_exchange(
            cur,
            cur & !bit,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
}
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
/// Win 键接管闩：我们**吞掉了真实 Win↓**，系统从未收到这次按下（Win+V 专用路径）。
///
/// 老实现只吞 V 和 Win↑，再补一发合成 Win↑ 收尾 —— 但 Shell 判「Win 单按」
/// 看的是它自己的输入队列，注入的 Ctrl/F24 到底算不算「组合里的别的键」并不稳定，
/// 于是「第一次能切、第二次松 Win 直接弹开始菜单」（2026-12-15 用户现场）。
/// 改成从 Win↓ 就开始接管：Win+V 场景下系统**什么也没收到**，无从弹菜单；
/// 不是 Win+V（单按 Win / Win+别的键）时再把 Win↓ 补回去交还系统。
static WIN_TAKEN: AtomicBool = AtomicBool::new(false);
/// 本次接管期间是否已经处理过 V（老 `WIN_V_INTERCEPTED` 的语义：同轮重复 V = 轮选）。
static WIN_USED: AtomicBool = AtomicBool::new(false);
/// 接管开始时刻（ms）。钩子漏掉 Win↑ 时用它兜底，避免 Win 键永久失联。
static WIN_TAKEN_AT: AtomicU64 = AtomicU64::new(0);
/// 接管期间真实 Win↓ 的键位信息：合成 Win+其它键完整组合时还原同一颗 Win 键。
static WIN_TAKEN_VK: AtomicU32 = AtomicU32::new(0);
static WIN_TAKEN_SCAN: AtomicU32 = AtomicU32::new(0);
static WIN_TAKEN_EXT: AtomicBool = AtomicBool::new(false);
/// 接管期间 keydown 被我们吞掉、已用合成完整组合替代的物理键。
/// 对应 keyup 必须继续吞掉，直到物理键真正抬起（含 Win 先松开、键后松开的顺序），
/// 否则系统会收到孤立的 keyup，或者残留到下一次接管误吞别人的抬起。
static WIN_CONSUMED_KEYS: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
/// 本轮 Win 接管期间，方向键归面板导航（轮选会话的上下选择 / 左右翻页），
/// **不**合成 `Win+方向键` 交给系统（Win+↑/↓/←/→ 是贴靠/最大化/最小化，会「穿透」）。
///
/// 置位：① `Win+V` 送 `KeyEvt::WinV` 呼出那一发（此时逻辑线程可能还没把面板标成
/// 可见——必须当场置位，否则紧随其后的方向键会走 `SwallowAsChord` 合成 Win 贴靠）；
/// ② 面板已可见时新按下 Win 开始接管（与 Alt 呼出后重新按住 Alt 同效）。
/// 清除：Win↑ 结束接管、单按 Win 归还、接管过期/关闭替换、面板隐藏（会话结束）。
static WIN_CYCLE_NAV: AtomicBool = AtomicBool::new(false);
/// 串行化「会改全局会话态（VISIBLE / WIN_TAKEN / WIN_CYCLE_NAV / 修饰键账本）」的单测。
/// 这类用例的状态机断言依赖「当前确实处于隐藏 / 接管中」这类全局前提，并行跑会互相踩
/// （2026-12-26：`win_v_show_then_...` 在过滤跑通过、全量并行跑时被 alt 可见性用例
/// 并发 `set_visible(true)` 顶掉了「隐藏态」前提）。
#[cfg(test)]
pub(crate) static GLOBAL_SESSION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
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
static WIN_HELD: AtomicBool = AtomicBool::new(false);
/// Alt 的 keydown 是**我们吞掉的**（系统从没见过这次按下）。
///
/// 这个窗口里 `GetAsyncKeyState` 对 Alt 恒报 up，任何「拿物理态去纠正记账」的逻辑
/// （`heal_stuck_modifiers` / 旧的 `drop_latches_physically_up`）都会把真相抹掉，
/// 于是 `` ` `` 被当成裸字符打进搜索框、裸点 Alt 也武装不起来。
/// Win 早就有同款闩（`WIN_TAKEN`），Alt 一直缺。
static ALT_TAKEN: AtomicBool = AtomicBool::new(false);

/// Alt 是否处于「我们接管着」的状态。
pub fn alt_taken() -> bool {
    ALT_TAKEN.load(Ordering::SeqCst)
}

// ── 修饰键事件环（诊断） ─────────────────────────────────────────────
//
// 钩子回调里只许写原子：磁盘 IO 超时会被系统静默摘钩。所以这里用定长环存最近
// 64 条修饰键事件，由逻辑线程在 show/hide 时 drain 成文本落盘。
// 为什么需要它：Alt 被吞之后物理态说谎，「记账怎么没了」光看现场快照永远解释不清，
// 必须看到事件序列（谁按下、谁放开、谁清了记账、那次 `` ` `` 走的是哪条路）。

const MOD_RING_LEN: usize = 64;
static MOD_RING: [AtomicU64; MOD_RING_LEN] = [const { AtomicU64::new(0) }; MOD_RING_LEN];
static MOD_RING_SEQ: AtomicU64 = AtomicU64::new(0);

const RING_DOWN: u64 = 1;
const RING_UP: u64 = 2;
/// 这一下被吞了（系统没收到）。
const RING_SWALLOW: u64 = 3;
/// 有人清了 Alt 记账。
const RING_LATCH_CLEAR: u64 = 4;
/// 呼出键落进了 Fallback（→ 字符进搜索框）。
const RING_FALLBACK: u64 = 5;

fn ring_push(kind: u64, vk: u32, latch: bool, phys: bool, injected: bool) {
    let seq = MOD_RING_SEQ.fetch_add(1, Ordering::SeqCst);
    let slot = (seq as usize) % MOD_RING_LEN;
    let v = ((seq & 0xFFFF) << 32)
        | (((vk & 0xFF) as u64) << 24)
        | (kind << 16)
        | ((injected as u64) << 3)
        | ((phys as u64) << 2)
        | ((latch as u64) << 1);
    // Slot 可能与读者竞争：seq 高位能识别「槽已被覆盖」。
    MOD_RING[slot].store(v, Ordering::SeqCst);
}

/// 逻辑线程调用：把环里的事件格式化成一行（钩子绝不写盘）。
pub fn drain_mod_ring() -> String {
    let head = MOD_RING_SEQ.load(Ordering::SeqCst);
    let start = head.saturating_sub(MOD_RING_LEN as u64);
    let mut out = String::new();
    for seq in start..head {
        let v = MOD_RING[(seq as usize) % MOD_RING_LEN].load(Ordering::SeqCst);
        if (v >> 32) & 0xFFFF != seq & 0xFFFF {
            continue;
        }
        let vk = (v >> 24) & 0xFF;
        let kind = (v >> 16) & 0xFF;
        let inj = (v >> 3) & 1;
        let phys = (v >> 2) & 1;
        let latch = (v >> 1) & 1;
        let name = match kind {
            RING_DOWN => match vk {
                0x12 | 0xA4 | 0xA5 => "alt↓",
                0x5B | 0x5C => "win↓",
                0x10 | 0xA0 | 0xA1 => "shift↓",
                0x11 | 0xA2 | 0xA3 => "ctrl↓",
                _ => "?↓",
            },
            RING_UP => match vk {
                0x12 | 0xA4 | 0xA5 => "alt↑",
                0x5B | 0x5C => "win↑",
                0x10 | 0xA0 | 0xA1 => "shift↑",
                0x11 | 0xA2 | 0xA3 => "ctrl↑",
                _ => "?↑",
            },
            RING_SWALLOW => "吞",
            RING_LATCH_CLEAR => "清记账",
            RING_FALLBACK => "fallback",
            _ => "?",
        };
        out.push_str(&format!(
            "{}:vk={:02X} lat={} phy={}{}{}; ",
            name,
            vk,
            latch,
            phys,
            if inj == 1 { " inj" } else { "" },
            ""
        ));
    }
    out
}
/// 呼出时若修饰键仍按着，必须先松开再按下，鼠标多选才生效。
static SHIFT_CLICK_OK: AtomicBool = AtomicBool::new(true);
static CTRL_CLICK_OK: AtomicBool = AtomicBool::new(true);
/// mac：呼出时已按着的 Cmd 要先松开，之后的 Cmd+单击才算多选。
#[cfg(target_os = "macos")]
static CMD_CLICK_OK: AtomicBool = AtomicBool::new(true);
// 这里曾经有一个 `IGNORE_PHYS_MOD`（「呼出修饰键在 keyup 前忽略其物理态」）。
// 2026-12-15 整块删除，原因是它把同一份真相用到了两个相反方向：
//   - `hotkey_modifiers()` 把忽略位**并进**修饰键（"呼出键还没真松，轮选得认出 Alt"）；
//   - `ctrl_or_alt_or_win_down()` 又把忽略位**减掉**（"忽略期间不算按着"）。
// 于是同一次按键，路由说「带 Alt 的 Summon」，落字判定说「没有 Alt」——
// 后者成立就把 `` ` `` 直接翻译成字符塞进搜索框（用户现场：按住 Alt 连点
// `` ` `` 不切换而是打出一个反引号）。它想补救的「吞键让 GetAsyncKeyState 说谎」
// 本来就由自记账位（`*_HELD`，只在真实 keydown/keyup 上写）覆盖，再叠一层窗口
// 只会多出第三套真相。**不要再加回来**。
/// 真实按住功能键的次数（每次非注入的 Alt/Win keydown +1）。
///
/// 用来判断「吞掉抬起之后，用户有没有再按一次」：
/// **不能**用 `GetAsyncKeyState` —— LL 钩子在系统更新键态之前回调，吞掉的 keyup
/// 会让物理态一直是 down，按物理态判会把正常断链的补发也跳过，导致功能键永远卡住
/// （2026-12-14 现场：Win/Alt 被“模拟按住”，之后每个键都变成组合键）。
static MOD_DOWN_SEQ: AtomicU64 = AtomicU64::new(0);
/// 主呼出热键（Clip）是否已由 RegisterHotKey 注册成功（诊断/状态用）。
///
/// 注意实际路由：隐藏态 `rung_hidden_hotkey` 仍会先匹配并吞掉呼出组合
///（LL 钩子吞键后 WM_HOTKEY 不会再到达），所以无论注册成功与否，呼出修饰键
/// 的断链都必须照常执行——不能用这个标志跳过 `chord_cleanup`，否则宿主会收到
/// 孤立的 Alt↓/Alt↑，触发菜单并丢掉前台焦点（2026-12-22 现场）。
static CLIP_HOTKEY_REGISTERED: AtomicBool = AtomicBool::new(false);

pub fn set_clip_hotkey_registered(v: bool) {
    CLIP_HOTKEY_REGISTERED.store(v, Ordering::SeqCst);
}

pub fn clip_hotkey_registered() -> bool {
    CLIP_HOTKEY_REGISTERED.load(Ordering::SeqCst)
}

/// 诊断快照：最近一次呼出键（CLIP_VK）按下时的判定现场。
/// bit0 可见 / bit1 已按下 / bit2 drop / bit3 被吞 / bit4-7 mods /
/// bit8-11 ignore / bit12-15 记账位 / bit16 命中热键 / bit17 轮选。
/// 钩子回调里只写原子量，不写盘（由逻辑线程经 `modifier_debug` 落日志）。
static CLIPVK_TRACE: AtomicU32 = AtomicU32::new(0);
pub fn arm_click_modifiers() {
    SHIFT_CLICK_OK.store(!SHIFT_HELD.load(Ordering::SeqCst), Ordering::SeqCst);
    CTRL_CLICK_OK.store(!CTRL_HELD.load(Ordering::SeqCst), Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    CMD_CLICK_OK.store(phys_mask() & crate::settings::MOD_WIN == 0, Ordering::SeqCst);
}

pub fn click_shift() -> bool {
    SHIFT_HELD.load(Ordering::SeqCst) && SHIFT_CLICK_OK.load(Ordering::SeqCst)
}

pub fn click_ctrl() -> bool {
    #[cfg(all(target_os = "macos", not(test)))]
    if CMD_CLICK_OK.load(Ordering::SeqCst)
        && crate::modifier::held_any(crate::settings::MOD_WIN, 0, phys_mask())
    {
        return true;
    }
    CTRL_HELD.load(Ordering::SeqCst) && CTRL_CLICK_OK.load(Ordering::SeqCst)
}

/// 记账位拼成掩码（`settings::MOD_*` 位）。
pub fn latch_mask() -> u32 {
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
    // Win 有第三种真相：接管期间真实 Win↓ 被我们吞掉了，系统/物理态都是「抬起」，
    // 但手指确实按着（`docs/INTERACTIONS.md` §4 的「被吞掉的 down」）。
    if WIN_HELD.load(Ordering::SeqCst) || win_taken() {
        m |= crate::settings::MOD_WIN;
    }
    m
}

/// Win 键此刻是否处于「我们接管着」的状态（真实 Win↓ 已吞、Win↑ 还没来）。
pub fn win_taken() -> bool {
    WIN_TAKEN.load(Ordering::SeqCst)
}

/// 物理态拼成掩码（`settings::MOD_*` 位）。非 Windows 恒 0。
#[cfg(windows)]
pub fn phys_mask() -> u32 {
    platform::phys_mask()
}

#[cfg(target_os = "macos")]
pub fn phys_mask() -> u32 {
    mac::phys_mask()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn phys_mask() -> u32 {
    0
}

/// macOS 自家注入事件的 `kCGEventSourceUserData` 标记（"clipx"）：钩子见到即放行。
#[cfg(target_os = "macos")]
pub const MAC_INJECT_MAGIC: i64 = 0x63_6C_69_70_78;

#[cfg(target_os = "macos")]
#[path = "keyboard_hook_mac.rs"]
mod mac;

#[cfg(target_os = "macos")]
pub use mac::tap_hotkey_recent;

/// macOS 虚拟按键码（kVK_*，物理位置）→ Windows 虚键码（US 布局同位置）。
/// 绑定表 `keymap` 与热键配置都按 Windows 虚键码存，mac 钩子先换算再路由。
/// 纯函数，跨平台单测。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mac_keycode_to_vk(kc: u16) -> Option<u32> {
    Some(match kc {
        0x00 => 0x41, // A
        0x01 => 0x53, // S
        0x02 => 0x44, // D
        0x03 => 0x46, // F
        0x04 => 0x48, // H
        0x05 => 0x47, // G
        0x06 => 0x5A, // Z
        0x07 => 0x58, // X
        0x08 => 0x43, // C
        0x09 => 0x56, // V
        0x0A => 0xE2, // ISO §（OEM_102）
        0x0B => 0x42, // B
        0x0C => 0x51, // Q
        0x0D => 0x57, // W
        0x0E => 0x45, // E
        0x0F => 0x52, // R
        0x10 => 0x59, // Y
        0x11 => 0x54, // T
        0x12 => 0x31, // 1
        0x13 => 0x32, // 2
        0x14 => 0x33, // 3
        0x15 => 0x34, // 4
        0x16 => 0x36, // 6
        0x17 => 0x35, // 5
        0x18 => 0xBB, // =
        0x19 => 0x39, // 9
        0x1A => 0x37, // 7
        0x1B => 0xBD, // -
        0x1C => 0x38, // 8
        0x1D => 0x30, // 0
        0x1E => 0xDD, // ]
        0x1F => 0x4F, // O
        0x20 => 0x55, // U
        0x21 => 0xDB, // [
        0x22 => 0x49, // I
        0x23 => 0x50, // P
        0x24 => 0x0D, // Return
        0x25 => 0x4C, // L
        0x26 => 0x4A, // J
        0x27 => 0xDE, // '
        0x28 => 0x4B, // K
        0x29 => 0xBA, // ;
        0x2A => 0xDC, // \
        0x2B => 0xBC, // ,
        0x2C => 0xBF, // /
        0x2D => 0x4E, // N
        0x2E => 0x4D, // M
        0x2F => 0xBE, // .
        0x30 => 0x09, // Tab
        0x31 => 0x20, // Space
        0x32 => 0xC0, // `
        0x33 => 0x08, // Delete（退格）
        0x35 => 0x1B, // Escape
        0x41 => 0x6E, // 小键盘 .
        0x43 => 0x6A, // 小键盘 *
        0x45 => 0x6B, // 小键盘 +
        0x4B => 0x6F, // 小键盘 /
        0x4C => 0x0D, // 小键盘 Enter
        0x4E => 0x6D, // 小键盘 -
        0x52..=0x59 => 0x60 + (kc as u32 - 0x52), // 小键盘 0-7
        0x5B => 0x68, // 小键盘 8
        0x5C => 0x69, // 小键盘 9
        0x60 => 0x74, // F5
        0x61 => 0x75, // F6
        0x62 => 0x76, // F7
        0x63 => 0x72, // F3
        0x64 => 0x77, // F8
        0x65 => 0x78, // F9
        0x67 => 0x7A, // F11
        0x6D => 0x79, // F10
        0x6F => 0x7B, // F12
        0x73 => 0x24, // Home
        0x74 => 0x21, // PageUp
        0x75 => 0x2E, // 向前删除
        0x76 => 0x73, // F4
        0x77 => 0x23, // End
        0x78 => 0x71, // F2
        0x79 => 0x22, // PageDown
        0x7A => 0x70, // F1
        0x7B => 0x25, // ←
        0x7C => 0x27, // →
        0x7D => 0x28, // ↓
        0x7E => 0x26, // ↑
        _ => return None,
    })
}

#[cfg(test)]
mod mac_keycode_tests {
    use super::mac_keycode_to_vk;

    #[test]
    fn default_hotkey_keys_map_to_windows_vk() {
        // 默认热键：Ctrl+` / Ctrl+G / Alt+/ / Ctrl+- / Ctrl+= / Ctrl+Alt+V / Ctrl+Alt+L
        assert_eq!(mac_keycode_to_vk(0x32), Some(0xC0));
        assert_eq!(mac_keycode_to_vk(0x05), Some(0x47));
        assert_eq!(mac_keycode_to_vk(0x2C), Some(0xBF));
        assert_eq!(mac_keycode_to_vk(0x1B), Some(0xBD));
        assert_eq!(mac_keycode_to_vk(0x18), Some(0xBB));
        assert_eq!(mac_keycode_to_vk(0x09), Some(0x56));
        assert_eq!(mac_keycode_to_vk(0x25), Some(0x4C));
    }

    #[test]
    fn digits_and_navigation_keys() {
        // 数字行在 mac 上不是连续码：1..9,0 = 12 13 14 15 17 16 1A 1C 19 1D
        let row = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D];
        for (i, kc) in row.iter().enumerate() {
            let want = if i == 9 { 0x30 } else { 0x31 + i as u32 };
            assert_eq!(mac_keycode_to_vk(*kc), Some(want), "kc={kc:#x}");
        }
        assert_eq!(mac_keycode_to_vk(0x7E), Some(0x26));
        assert_eq!(mac_keycode_to_vk(0x7D), Some(0x28));
        assert_eq!(mac_keycode_to_vk(0x24), Some(0x0D));
        assert_eq!(mac_keycode_to_vk(0x35), Some(0x1B));
        assert_eq!(mac_keycode_to_vk(0x33), Some(0x08));
        assert_eq!(mac_keycode_to_vk(0x52), Some(0x60));
        assert_eq!(mac_keycode_to_vk(0x5C), Some(0x69));
        // 修饰键与 Fn 不归这张表（走 flagsChanged）
        assert_eq!(mac_keycode_to_vk(0x37), None);
        assert_eq!(mac_keycode_to_vk(0x3F), None);
    }
}

/// 呼出用的修饰键（Alt / Win）此刻是否**还按在手里**：按住它点行 = 入队。
///
/// 唯一判定在 `modifier::held_in`（docs/INTERACTIONS.md §4）：
///
/// ```text
/// 可见会话 && 本次会话没见过它抬起 && (记账按着 || 物理按着)
/// ```
///
/// 为什么三条都要：
/// - Alt+` 呼出时手指还按着 Alt —— 那一发 Alt↓ 发生在 show 之前，show 路径
///   （`release_hotkey_modifiers`）会清记账，只剩物理态；只查记账就永远不入队
///   （2026-12-14 现场）；
/// - 面板可见时 Alt↓ 会被钩子吞掉 → 物理态读成 up，只剩记账；只查物理态同样漏；
/// - 真实 Alt↑ 被吞掉 / 注入失败时物理态会永远粘在 down，只有「见过真实抬起」
///   能把结论拉回「已松开」，否则每次点击都变入队（2026-12-11「双击变入队」）。
///
/// 隐藏态（`modifier` 会话未开）恒 false，所以只有「弹窗可见 + 点行」有意义。
pub fn summon_modifier_held() -> bool {
    // macOS：Option+单击入队；Cmd+单击留给多选（Control+单击在 mac 上是右键）。
    let bits = if cfg!(target_os = "macos") {
        crate::settings::MOD_ALT
    } else {
        crate::settings::MOD_ALT | crate::settings::MOD_WIN
    };
    crate::modifier::held_any(bits, latch_mask(), phys_mask())
}

/// 行点击是否走「入队 / 出队」手势（R5）：功能键还按着。
///
/// 用户的肌肉记忆是 `Alt+`` 呼出后不松 Alt、连点几行直接进 FIFO 队列
/// （角标逐个加）；`Win+V` 呼出后不松 Win 同款。判定只走
/// `summon_modifier_held`（= `modifier` 的唯一仲裁）；**不要**用 GPUI 的
/// `event.modifiers.alt` —— 那是宿主线程 `GetKeyState`，不激活的弹窗会把它粘住
/// （2026-12-11 现场）。
pub fn row_click_enqueues() -> bool {
    summon_modifier_held()
}

fn note_modifier(vk: u32, down: bool, injected: bool) {
    // 「功能键是否按着」的会话账本（见过真实抬起）交给唯一仲裁者维护。
    // 必须放在各个 match 臂之前：它不看吞键与否，吞掉的键也照记。
    crate::modifier::note_key(mod_bit_for_vk(vk), down, injected);
    // **注入的 keydown 不写记账**。系统在我们注入 Alt↑ 而手指还按着时，会回弹一发
    // 「注入 Alt↓」（环里就是 `alt↓ inj`）；把它当真按键会留下幽灵 latch ——
    // 下一次真实 Alt↓ 命中「already」分支、吞掉却不武装，抬起就不发 AltTap：
    // 用户看到「裸点 Alt 第一下没反应，第二下才出菜单」（2026-12-15 现场）。
    // 抬起照清（注入抬起往往正是我们为了让系统态归位而补的那一发）。
    match vk {
        0x10 | 0xA0 | 0xA1 => {
            if down {
                if !injected {
                    SHIFT_HELD.store(true, Ordering::SeqCst);
                }
            } else {
                SHIFT_HELD.store(false, Ordering::SeqCst);
                SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
            }
        }
        0x11 | 0xA2 | 0xA3 => {
            if down {
                if !injected {
                    CTRL_HELD.store(true, Ordering::SeqCst);
                }
            } else if !injected {
                // 注入的 Ctrl↑ 只可能是我们自己（断链清理 / 自愈）合成的。真实 Ctrl↑
                // 从不被吞（`handle_keyup` 对修饰键一律放行），所以拿注入抬起改记账
                // 只会把「用户仍按着 Ctrl」记成松开 → 下一次组合判定看不见 Ctrl
                // （2026-12-30「吞 Ctrl」的另一半）。真实抬起一定会来，那时再清。
                CTRL_HELD.store(false, Ordering::SeqCst);
                CTRL_CLICK_OK.store(true, Ordering::SeqCst);
            }
        }
        0x12 | 0xA4 | 0xA5 => {
            if down {
                if !injected {
                    ALT_HELD.store(true, Ordering::SeqCst);
                    MOD_DOWN_SEQ.fetch_add(1, Ordering::SeqCst);
                }
            } else {
                ALT_HELD.store(false, Ordering::SeqCst);
                if !injected {
                    // 真实抬起 → 我们不再「接管」Alt，物理态重新可信。
                    ALT_TAKEN.store(false, Ordering::SeqCst);
                }
            }
        }
        0x5B | 0x5C => {
            if down {
                if !injected {
                    WIN_HELD.store(true, Ordering::SeqCst);
                    MOD_DOWN_SEQ.fetch_add(1, Ordering::SeqCst);
                }
            } else {
                WIN_HELD.store(false, Ordering::SeqCst);
                #[cfg(target_os = "macos")]
                CMD_CLICK_OK.store(true, Ordering::SeqCst);
            }
        }
        _ => {}
    }
}
fn clear_all_mod_latches() {
    CTRL_HELD.store(false, Ordering::SeqCst);
    ALT_HELD.store(false, Ordering::SeqCst);
    SHIFT_HELD.store(false, Ordering::SeqCst);
    WIN_HELD.store(false, Ordering::SeqCst);
    CTRL_CLICK_OK.store(true, Ordering::SeqCst);
    SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    CMD_CLICK_OK.store(true, Ordering::SeqCst);
}

/// 弹窗标成可见之前调用。
///
/// 这里**不再动修饰键记账**。曾经的做法是「show 时清掉呼出修饰键的记账 + 武装
/// 忽略窗口」，理由是「呼出后手指已经松了，记账要是粘住，后面的字全被当组合键吞掉」。
/// 但记账只由真实 keydown/keyup 写，keyup 从来不会被吞（`note_modifier` 在判定
/// 吞不吞之前就跑了），所以它不会凭空空转；真丢了 keyup 还有
/// `heal_stuck_modifiers` 兜。反而在 show 时清记账会让「按住 Alt 连点 `` ` ``」
/// 的第二次判定看不见 Alt（记账没了、物理态又被自己吞了），轮选退化成 Toggle，
/// 面板一开一关 —— 2026-12-15 的现场。
pub fn arm_show_modifiers() {
    clear_alt_tap_state();
    // 会话起点：「见过功能键抬起」清零（呼出前就按着的情况交给物理态）。
    // 账本在 modifier 里，与 set_visible(true) 的 begin_session 幂等。
    crate::modifier::begin_session();
    arm_summon_chord_cleanup();
}

/// 武装「呼出修饰键抬起断链」。只在呼出热键带 Alt/Win 时有意义。
///
/// 每次 show 重新计时：面板可见期间松手、以及「呼出后马上再按 Alt+` 关闭、
/// 松开发生在隐藏之后」都能覆盖（WPF 在 show 与 hide 两处都武装，同款时限）。
#[cfg(windows)]
pub fn arm_summon_chord_cleanup() {
    platform::arm_summon_chord_cleanup();
}

#[cfg(not(windows))]
pub fn arm_summon_chord_cleanup() {}

/// 物理态与记账位合并成「此刻按着的修饰键」。
pub fn masked_mods(phys: u32, latch: u32) -> u32 {
    phys | latch
}

/// 批量推进的触发键本身（不含修饰键）：V / Insert。
fn is_paste_key(vk: u32) -> bool {
    vk == 0x56 || vk == 0x2D
}

/// 该键**按下**时是否应武装一次批量推进：裸 Ctrl+V（无 Alt/Shift）或
/// Shift+Insert（无 Ctrl，避免和 Ctrl+Shift+Insert 冲突）。
///
/// Ctrl+Shift+V 是显式「整队粘贴」手势，不能在松 V 时再触发一次队首推进，
/// 否则整队粘贴后会额外写/贴下一条，表现为批量粘贴被最后一项覆盖。
///
/// 为什么必须放在 KEYDOWN 判：旧实现在 KEYUP 时现读修饰键。用户把 Ctrl 比 V 先松开
/// （连着快按时很常见，两次松键的先后由硬件顺序决定）→ 那一瞬间读到「Ctrl 未按」→
/// 这一次推进被丢掉：队列不动、剪贴板还是上一条，用户看到的就是「批量粘贴时好时坏」。
/// 改成按下时武装、松开时只看武装位，松键顺序就无关了。
fn paste_advance_arms(vk: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
    match vk {
        0x56 => ctrl && !alt && !shift,
        0x2D => shift && !ctrl,
        _ => false,
    }
}

/// 面板隐藏时只放行全局呼出键；队列监听中额外允许 Ctrl+Shift+V 整队粘贴。
fn hidden_global_event_allowed(evt: &KeyEvt, batch_watch: bool) -> bool {
    matches!(
        evt,
        KeyEvt::Toggle
            | KeyEvt::CycleNext
            | KeyEvt::FileJumpHotkey
            | KeyEvt::BatchHotkey
            | KeyEvt::VaultHotkey
    ) || (batch_watch && matches!(evt, KeyEvt::PasteQueueAll))
}

pub fn set_replace_win_v(v: bool) {
    REPLACE_WIN_V.store(v, Ordering::SeqCst);
    if !v {
        // 关掉替换时立刻放手：否则接管闩会把之后的 Win 键全吞掉（Win 键失联）。
        WIN_TAKEN.store(false, Ordering::SeqCst);
        WIN_USED.store(false, Ordering::SeqCst);
        WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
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
/// 同一轮 Win 按住期间重复按 V（repeat，`WIN_USED` 闩着）且面板可见
/// → 轮选下一条；首次 V（新 Win 会话）或面板不可见 → 保持原 WinV 语义。
pub fn winv_cycle_advance(repeat: bool, visible: bool) -> bool {
    repeat && visible
}

/// 方向键 → 轮选导航事件（`gesture::cycle_nav` 的 KeyEvt 翻译；非方向键 None）。
/// `keymap::route` 与 Windows 的 Win 接管段（`intercept_win_v`）共用同一映射。
pub fn cycle_nav_evt(vk: u32) -> Option<KeyEvt> {
    match crate::gesture::cycle_nav(vk)? {
        crate::gesture::CycleNav::Step(d) => Some(KeyEvt::CycleStep(d)),
        crate::gesture::CycleNav::Page(d) => Some(KeyEvt::CyclePage(d)),
    }
}

/// 是否处于「按住功能键 + 方向键」导航会话：呼出功能键（`CLIP_MOD`：Alt+` 的 Alt、
/// 默认 Ctrl+` 的 Ctrl）或 Win+V 的 Win 此刻还按在手里，且属于本次可见会话。
///
/// 唯一裁决是 `modifier::held_any`（会话 && 没见过真实抬起 && 记账||物理）——
/// 面板隐藏（`set_visible(false)` 结束会话）恒 false，不会在隐藏态截走方向键；
/// 重新按下功能键（up_seen 位被真实 keydown 清掉）即刻恢复，与 R5「面板打开期间
/// 重新按下也立即生效」同口径。
pub fn cycle_nav_mod_held() -> bool {
    let clip_mod = CLIP_MOD.load(Ordering::SeqCst);
    // macOS 没有 Win+V 接管，MOD_WIN 即 Cmd：只认呼出热键自己的修饰键。
    let bits = if cfg!(target_os = "macos") {
        clip_mod
    } else {
        clip_mod | crate::settings::MOD_WIN
    };
    bits != 0 && crate::modifier::held_any(bits, latch_mask(), phys_mask())
}

/// 本轮方向键导航的「组合修饰位」：呼出热键的修饰键还按着就记它（Alt+` 的 Alt、
/// Ctrl+` 的 Ctrl），否则记 Win（Win+V 会话）。松手判定 `cycle_release_should_fire`
/// 只认这个位——记错会把正常松键误判成「组合已破」而提前粘贴。
fn cycle_nav_combo_mod() -> u32 {
    let clip_mod = CLIP_MOD.load(Ordering::SeqCst);
    if clip_mod != 0 && crate::modifier::session_active() {
        let cur = (latch_mask() | phys_mask()) & !crate::modifier::up_seen_mask();
        if (cur & clip_mod) == clip_mod {
            return clip_mod;
        }
    }
    if cfg!(target_os = "macos") {
        return clip_mod;
    }
    crate::settings::MOD_WIN
}

/// 方向键导航发出时武装「松开功能键即粘贴」（R3）：与连点轮选共用
/// `CYCLE_ARMED` / `CYCLE_COMBO_MOD` 会话位，之后松开功能键走各自既有路径
/// （Alt/`Ctrl` 断链 `take_phases` 第 4 段 / `handle_keyup`；Win↑ 在 `intercept_win_v`）。
pub fn note_cycle_nav_armed() {
    CYCLE_ARMED.store(true, Ordering::SeqCst);
    CYCLE_COMBO_MOD.store(cycle_nav_combo_mod(), Ordering::SeqCst);
}

/// Win 键接管的一次处置（对齐 `docs/INTERACTIONS.md` §8 的「从 Win↓ 开始接管」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinTake {
    /// 不归我们管，原样交给系统。
    Pass,
    /// 吞掉，不注入（系统始终不知道 Win 按过）。
    Swallow,
    /// 吞掉并补一对 Win↓/Win↑ 交还系统：用户单按 Win，开始菜单照常弹。
    SwallowInjectTap,
    /// 吞掉当前键并合成一份**完整有序**的 Win 组合（Win↓ + 修饰键已在系统 +
    /// 当前键↓/↑ + Win↑），替代「先放行物理键、异步补 Win↓」的竞态写法。
    SwallowAsChord,
    /// 吞掉，并且这是我们要处理的 Win+V（调用方继续判轮选/呼出）。
    SwallowAsHotkey,
}

/// 接管期间要原样放行的非 Win 修饰键（Shift/Ctrl/Alt）。
///
/// 它们不能触发组合重放：系统必须自己看见这些键按着，`Win+Shift+S`、
/// `Win+Ctrl+D` 这类组合才能成立。Win 键本身不在此列。
fn win_takeover_passthrough_modifier(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5)
}

fn is_win_vk(vk: u32) -> bool {
    vk == 0x5B || vk == 0x5C
}

/// 接管状态机的唯一判定（纯函数，单测覆盖）。
///
/// 输入：当前键、事件方向、是否已在接管、接管期间是否已消费过（V 或其它组合）、
/// 接管是否已过期。修饰键和「被吞 keydown 对应的 keyup」由调用方先行分流。
/// 不变量：
/// - 只有真实 Win↓ 能开启接管；
/// - 接管期间的非 V 键一律吞掉并由调用方合成完整有序的 Win 组合，
///   绝不放行物理键去和异步补发的 Win↓ 抢时序（Win+E/Win+I 失灵的根因）；
/// - 已消费过任意 Win 动作后，Win↑ 一律吞掉且不注入 —— 松 Win 不弹开始菜单；
/// - 单按 Win（什么都没消费）补一对 Win↓+Win↑，菜单行为不变。
pub fn win_take_action(
    vk: u32,
    down: bool,
    up: bool,
    taken: bool,
    used: bool,
    stale: bool,
) -> WinTake {
    let is_win = is_win_vk(vk);
    let is_v = vk == 0x56;
    // 接管过期（钩子漏了 Win↑）：当作没在接管，并把这次 Win↓ 重新接管一遍，
    // 这样「Win 卡死」最多卡一次、下一次按键就自愈。
    let taken = taken && !stale;
    if !taken {
        return if down && is_win {
            WinTake::Swallow
        } else {
            WinTake::Pass
        };
    }
    if is_win {
        if up {
            return if used {
                WinTake::Swallow
            } else {
                WinTake::SwallowInjectTap
            };
        }
        // 按住不放的自动重复：已经接管着，继续吞，不重复注入。
        return WinTake::Swallow;
    }
    if is_v {
        // **每一次** V 的按下都要交给热键处理：首次 = 呼出/隐藏，重复 = 轮选下一条。
        // `used` 只决定语义，不决定吞不吞 —— 这里如果写成「用过了就只吞」，
        // 连点轮选整条会静默失效（2026-12-15 用户现场：呼出后按 V 不动）。
        return if down {
            WinTake::SwallowAsHotkey
        } else {
            WinTake::Swallow
        };
    }
    // 非 V 非 Win：按下吞掉并合成完整组合；抬起由调用方按 consumed 位吞掉。
    if up {
        WinTake::Swallow
    } else {
        WinTake::SwallowAsChord
    }
}

/// 呼出热键的修饰键当前是否按着（自记账位；呼出瞬间快照用）。
/// 无修饰热键返回 false（= 视为“已松开”，走正常语义）。
pub fn clip_mod_satisfied() -> bool {
    let clip_mod = CLIP_MOD.load(Ordering::SeqCst);
    if clip_mod == 0 {
        return false;
    }
    // 记账 **和** 物理态取并集：show 路径会清记账（`release_hotkey_modifiers`），
    // 呼出时手指按着的修饰键只剩物理态能证明；被钩子吞掉 keydown 的又只剩记账。
    // 只看记账时，「Alt 一直没松、隐藏后再 Alt+` 呼出」会被判成「已松开」，
    // 连点轮选整条失效（R2）。
    ((latch_mask() | phys_mask()) & clip_mod) == clip_mod
}

/// 呼出键的自动重复要丢掉：记账位仍认为按着 = 同一轮按住，不能再当一次新热键。
pub fn summon_repeat_should_drop() -> bool {
    if CLIP_MOD.load(Ordering::SeqCst) == 0 {
        return false;
    }
    clip_mod_satisfied()
}

/// 隐藏时丢掉呼出键的自动重复，避免窗口还没标成可见，下一发又被当成 Toggle 关掉。
/// 已经可见时不能丢：按住 Alt 再按呼出键是轮选下一条（v0.10.25 / issue #5），不是重复呼出。
pub fn summon_repeat_should_swallow(visible: bool, already_down: bool, drop: bool) -> bool {
    !visible && already_down && drop
}

/// 打字是否该被 Ctrl/Alt/Win 挡住：此刻真按着就挡（含被我们吞掉的 keydown，
/// 那由记账位补上）。**必须与 `hotkey_modifiers()` 同一口径** —— 两边对同一组
/// 修饰键给出相反结论，就会出现「路由认这是热键、落字又说没有修饰键」，
/// 字符直接钻进搜索框（2026-12-15 现场）。
pub fn modifier_blocks_typing(phys: u32, latch: u32) -> bool {
    use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_WIN};
    let block = MOD_CONTROL | MOD_ALT | MOD_WIN;
    masked_mods(phys, latch) & block != 0
}

/// 隐藏日志用：钩子回调里不写盘，逻辑线程读这个快照。
pub fn modifier_debug() -> String {
    format!(
        "mods={:X} alt={} ctrl={} sh={} win={} cyc={} vkdown={} clipvk=0x{:X} {} held={}",
        masked_mods(phys_mask(), latch_mask()),
        ALT_HELD.load(Ordering::SeqCst) as u8,
        CTRL_HELD.load(Ordering::SeqCst) as u8,
        SHIFT_HELD.load(Ordering::SeqCst) as u8,
        WIN_HELD.load(Ordering::SeqCst) as u8,
        CYCLE_MOD_RELEASED.load(Ordering::SeqCst) as u8,
        CLIP_VK_DOWN.load(Ordering::SeqCst) as u8,
        CLIPVK_TRACE.load(Ordering::SeqCst),
        // 唯一仲裁的账本快照（会话 / 本次会话见过真实抬起的族）+ 当前结论
        crate::modifier::debug(),
        summon_modifier_held() as u8,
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
    // 键态会话开/关（`modifier::held` 的第一道门：隐藏态一律不算按着）。
    if v {
        crate::modifier::begin_session();
    } else {
        crate::modifier::end_session();
    }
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
        // 卡住的记账不能留给下一次呼出（丢了 keyup 的兜底；一般由 heal 负责）。
        ring_push(RING_LATCH_CLEAR, 0, ALT_HELD.load(Ordering::SeqCst), false, false);
        ALT_TAKEN.store(false, Ordering::SeqCst);
        clear_all_mod_latches();
        set_edit_mode(0);
        // Win 接管的「方向键归面板导航」会话位：**只在隐藏（会话结束）时**作废。
        // 绝不能在显示时清：Win+V 呼出那一发 V 在钩子里刚把这位置起来，逻辑线程
        // 紧接着的 `show_popup → set_visible(true)` 若把它清掉，之后的
        // `Win+↑/↓/←/→` 就会落回 `win_take_action` 的 `SwallowAsChord`，合成出真的
        // `Win+方向键` 注入系统 → 贴靠 / 最大化 / 最小化穿透（2026-12-26 现场）。
        WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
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
        WIN_HELD, WIN_TAKEN, WIN_TAKEN_AT, WIN_USED, WIN_TAKEN_VK, WIN_TAKEN_SCAN, WIN_TAKEN_EXT,
        WIN_CONSUMED_KEYS, win_take_action, WinTake, is_win_vk, win_takeover_passthrough_modifier,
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
    /// 刚关闭的空格预览所属资源管理器窗口与时刻：给紧随其后的第一个字符启动快查兜底，
    /// 避免 SetForegroundWindow 尚未生效时前台还是本进程而被 qf_handle 拒绝。
    static SPACE_LAST_FRAME: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    static SPACE_LAST_FRAME_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
    /// 「呼出热键的修饰键抬起要断链」的截止时刻（ms，进程单调钟）。
    ///
    /// 隐藏态按 Alt+` / Win+`：修饰键↓ 已放行给宿主（Hook 不知道这是热键前缀），
    /// 主键↓ 被吞并呼出面板。此时若把真实修饰键↑ 也放过去，宿主只见过
    /// **Alt↓ + Alt↑** 这一对 —— 与「用户单按 Alt」不可区分，DefWindowProc
    /// 会发 `WM_SYSCOMMAND/SC_KEYMENU` 进入窗口菜单模式，聚焦离开输入框；
    /// Win 同理会弹开始菜单（用户原话「修饰键穿透过去，导致焦点丢失」）。
    ///
    /// 修法对齐 WPF `InjectSyntheticHotkeyAltChordCleanup`：吞掉真实修饰键↑，
    /// 先合成一对 Ctrl↓/Ctrl↑（宿主判定为组合，不再走单按语义），
    /// 再合成修饰键↑ 复位系统键态。
    static SUMMON_CHORD_CLEANUP_UNTIL_MS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    /// 粘贴键按下时武装，松开时消费。跨 KEYDOWN/KEYUP 记状态，见 `paste_advance_arms`。
    static PASTE_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn now_ms() -> u64 {
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }

    // ================= 键路由：一次快照 → 一条优先级链 → 一处落地 =================
    //
    // `hook_proc` 里发生的是两类事，别再混着看：
    //
    //   1. **接管**（`take_phases`）：这个键归谁。呼出键自动重复、Win+V 接管、
    //      呼出修饰键断链、批量推进武装 —— 它们要改账本，必须早于路由，成立即 return。
    //   2. **路由**（`decide_down` / `handle_keyup`）：归我们的键做什么。
    //      输入 = 一份 `Snap`，输出 = 一个 `Act`，落地只有 `apply` 一处。
    //
    // 为什么要有 `Snap`：以前每个阶段各 `load` 一次 `is_visible()` / `edit_mode()` /
    // 各开关原子，同一次按键里前后半段可能看到不同的世界（逻辑线程恰在这一下改了
    // 可见性）。「读两次」本身就是一类顺序 bug，而且让这段逻辑永远无法脱离钩子测试。
    // 现在只取一次，判定全部吃 `&Snap`。

    /// 一次按键的现场快照。全是原子读/纯判定的结果，不含句柄，可手工构造来测。
    #[derive(Clone, Copy, Debug)]
    struct Snap {
        /// WM_KEYDOWN 或 WM_SYSKEYDOWN
        down: bool,
        /// WM_KEYUP 或 WM_SYSKEYUP
        up: bool,
        /// 恰好是 WM_KEYDOWN（不含 SYSKEYDOWN）
        plain_down: bool,
        /// 恰好是 WM_SYSKEYDOWN（Alt 组合走这条）
        sys_down: bool,
        /// SendInput 注入（自家模拟粘贴、输入法合成键、热键软件）
        injected: bool,
        vk: u32,
        /// `note_modifier` 记账**之前**的 Alt 位：用来分清「用户新按下」和
        /// 「自动重复 / 系统补来的 keydown」。
        alt_before: bool,
        // ---- 面板与浮层 ----
        vis: bool,
        vault_dialog: bool,
        edit: u8,
        fj_picker: bool,
        fj_type_passthrough: bool,
        recording: i32,
        // ---- 隐藏态的观察者开关 ----
        vault_enabled: bool,
        qf_enabled: bool,
        qf_active: bool,
        inline_enabled: bool,
        fill_visible: bool,
        space_enabled: bool,
        space_open: bool,
        /// 本次 Space 是按住不放的自动重复（按下前 SPACE_VK_DOWN 已为 true）。
        space_repeat: bool,
        // ---- 桌面/Explorer（有窗口枚举开销，只在够得到时才算）----
        explorer_fg: bool,
        clicked_outside: bool,
    }

    impl Default for Snap {
        /// `Default` 必须等于「什么状态都没有」：`recording` 的「没在录制」是 **-1**，
        /// 不是 0。用 `#[derive(Default)]` 会把它写成 0（= 正在录第 0 个槽位），
        /// 那样任何一次 `default()` 都会悄悄进入录制分支。
        fn default() -> Self {
            Self {
                down: false,
                up: false,
                plain_down: false,
                sys_down: false,
                injected: false,
                vk: 0,
                alt_before: false,
                vis: false,
                vault_dialog: false,
                edit: 0,
                fj_picker: false,
                fj_type_passthrough: false,
                recording: -1,
                vault_enabled: false,
                qf_enabled: false,
                qf_active: false,
                inline_enabled: false,
                fill_visible: false,
                space_enabled: false,
                space_open: false,
                space_repeat: false,
                explorer_fg: false,
                clicked_outside: false,
            }
        }
    }

    impl Snap {
        fn capture(kb: &KBDLLHOOKSTRUCT, wparam: WPARAM, alt_before: bool) -> Self {
            let vis = is_visible();
            let vault_dialog = super::VAULT_DIALOG_OPEN.load(Ordering::SeqCst);
            let fj_picker = FJ_PICKER.load(Ordering::SeqCst);
            // 这两个判定只有可见分支里那条 else-if 够得到；别为不可达的路径付枚举开销。
            let reachable_explorer = vis && !vault_dialog && !fj_picker;
            let explorer_fg = reachable_explorer && explorer_fg_passthrough();
            Self {
                down: wparam.0 == WM_KEYDOWN || wparam.0 == WM_SYSKEYDOWN,
                up: wparam.0 == WM_KEYUP || wparam.0 == WM_SYSKEYUP,
                plain_down: wparam.0 == WM_KEYDOWN,
                sys_down: wparam.0 == WM_SYSKEYDOWN,
                injected: kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0),
                vk: kb.vkCode,
                alt_before,
                vis,
                vault_dialog,
                edit: super::edit_mode(),
                fj_picker,
                fj_type_passthrough: FJ_TYPE_PASSTHROUGH.load(Ordering::SeqCst),
                recording: super::recording_slot(),
                vault_enabled: super::VAULT_ENABLED.load(Ordering::SeqCst),
                qf_enabled: QF_ENABLED.load(Ordering::SeqCst),
                qf_active: QF_ACTIVE.load(Ordering::SeqCst),
                inline_enabled: super::INLINE_ENABLED.load(Ordering::SeqCst),
                fill_visible: super::FILL_VISIBLE.load(Ordering::SeqCst),
                space_enabled: super::SPACE_PREVIEW_ENABLED.load(Ordering::SeqCst),
                space_open: super::SPACE_PREVIEW_OPEN.load(Ordering::SeqCst),
                space_repeat: false,
                explorer_fg,
                clicked_outside: explorer_fg && clicked_outside_after_show(),
            }
        }
    }

    /// 路由结论。吞不吞由变体表达，**不由调用点决定**——这是把「观测」和
    /// 「干预」分开的唯一办法：观察者只产出 `Act`，要不要吃掉这个键由这里说了算。
    #[derive(Debug, Clone, PartialEq)]
    enum Act {
        /// 放行给前台应用/系统
        Pass,
        /// 吞掉，什么都不做
        Swallow,
        /// 投递给逻辑线程并吞键（常规按键路径；顺带标记「Alt 组合已用过」）
        Emit(KeyEvt),
        /// 投递但放行（Ctrl+C：宿主原生复制继续生效）
        EmitNoSwallow(KeyEvt),
        /// 只投递、不吞、不标记（重置/记账类事件）
        Notify(KeyEvt),
    }

    /// `Act` 的唯一落地处。返回 true = 吞键。
    fn apply(act: Act) -> bool {
        match act {
            Act::Pass => false,
            Act::Swallow => true,
            Act::Emit(evt) => {
                mark_alt_combo();
                send(evt);
                true
            }
            Act::EmitNoSwallow(evt) => {
                mark_alt_combo();
                send(evt);
                false
            }
            Act::Notify(evt) => {
                send(evt);
                false
            }
        }
    }

    /// 只要往逻辑层投递过按键，Alt↑ 就不能再当「单击菜单」。
    /// 这条规则原来在三个调用点上各写了一遍。
    fn mark_alt_combo() {
        if ALT_ARMED.load(Ordering::SeqCst) {
            ALT_COMBO.store(true, Ordering::SeqCst);
        }
    }

    /// 一条 rung：吃快照，给结论；`None` = 不是我管的，交给下一条。
    type Rung = fn(&Snap, &KBDLLHOOKSTRUCT) -> Option<Act>;

    /// 面板可见时的优先级（**顺序即优先级**，第一条返回 `Some` 的胜出）。
    ///
    /// 顺序是规格，不是实现细节：把「编辑浮层放行」放到「编辑键吞」前面，
    /// Esc 就再也关不掉浮层。所以它是数组而不是 if 链——数组可以断言。
    static VISIBLE_RUNGS: &[Rung] = &[
        rung_fj_type_passthrough,
        rung_fj_picker,
        rung_explorer_passthrough,
        rung_live_passthrough,
        rung_edit_key_swallow,
        rung_edit_overlay_passthrough,
        rung_alt_down,
        rung_keymap_emit,
        rung_unknown_visible_key,
    ];

    /// 面板收起时的优先级。
    static HIDDEN_RUNGS: &[Rung] = &[
        rung_hidden_hotkey,
        rung_hidden_space_preview,
        rung_hidden_channels,
        rung_hidden_inline_reset,
    ];

    // ---- 可见态各 rung ----

    /// 文件对话框里用户已点进输入框：全部放行，方便改文件名。
    fn rung_fj_type_passthrough(s: &Snap, _kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        (s.fj_picker && s.fj_type_passthrough).then_some(Act::Pass)
    }

    /// 文件跳转面板：绑定键走我们的路由，其余吞掉（焦点在弹出面板里）。
    fn rung_fj_picker(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        if !s.fj_picker {
            return None;
        }
        if handle_alt_down(kb.vkCode, s.alt_before) {
            return Some(Act::Swallow);
        }
        if let Some(evt) = translate(kb.vkCode, kb.scanCode) {
            // 文件对话框内 Ctrl+C 留给对话框自己：不上报、不吞。
            if matches!(evt, KeyEvt::CtrlC) {
                return Some(Act::Pass);
            }
            return Some(Act::Emit(evt));
        }
        if !super::is_passthrough_mod_vk(kb.vkCode) && !ctrl_or_alt_or_win_down() {
            return Some(Act::Swallow);
        }
        Some(Act::Pass)
    }

    /// 前台是桌面/Explorer：只在「快查会话已接管」或「呼出后又点回外部」时让路。
    ///
    /// 这是一条**终结** rung：条件成立就不再往后走（哪怕快查没吃掉这个键），
    /// 否则会串到后面的绑定表里，变成「呼出后键盘全无效」那个老毛病。
    fn rung_explorer_passthrough(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        if !(s.explorer_fg && (s.qf_active || s.clicked_outside)) {
            return None;
        }
        if s.qf_enabled && unsafe { qf_handle(kb) } {
            return Some(Act::Swallow);
        }
        Some(Act::Pass)
    }

    /// 前台要自己处理这个键（WPF KeyPassthroughHelper 的等价物）。
    fn rung_live_passthrough(_s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        super::live_should_passthrough(kb.vkCode).then_some(Act::Pass)
    }

    /// 编辑浮层自己在用的键（Esc / Ctrl+Enter 等）：吞。
    fn rung_edit_key_swallow(_s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        swallow_edit_key(kb.vkCode).then_some(Act::Swallow)
    }

    /// 条目/短语编辑浮层：其余键放行给 TextInput / IME。
    fn rung_edit_overlay_passthrough(s: &Snap, _kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        (s.edit != 0).then_some(Act::Pass)
    }

    /// 裸 Alt 的单击/菜单语义（有副作用：armed 记账 + 交给系统弹菜单）。
    fn rung_alt_down(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        handle_alt_down(kb.vkCode, s.alt_before).then_some(Act::Swallow)
    }

    /// 绑定表（`keymap.rs`）没命中就给下一条 rung。
    fn rung_keymap_emit(_s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        let evt = translate(kb.vkCode, kb.scanCode)?;
        // Ctrl+C 上报但不吞：聚焦的 TextInput 原生复制继续生效；
        // 但预览文档正文有文字选区时必须吞掉，交给逻辑层复制预览选区，
        // 否则前台应用会把剪贴板又改回去。
        if matches!(evt, KeyEvt::CtrlC) {
            if super::preview_text_selection().is_some() {
                return Some(Act::Emit(evt));
            }
            return Some(Act::EmitNoSwallow(evt));
        }
        Some(Act::Emit(evt))
    }

    /// 最后一条：绑定表也不认识的键。
    ///
    /// - 修饰键：放行，好让 keyup 更新记账（`note_modifier`）。
    /// - 系统截图键、系统级组合（`Alt+Tab` / `Win+*` 等）：放行给系统。
    /// - **未绑定的 Ctrl/Win 组合：放行**（v0.16.4）。用户按住 Ctrl 再按一个我们
    ///   不认识的键，意图基本必然是系统或第三方的全局快捷键（Ctrl+Shift+S 截图、
    ///   Win+Shift+S、Ctrl+Alt+… 等），面板把它吃掉的表现就是「Ctrl 被吞了」——
    ///   2026-12-30 用户报的正是这个。修饰键本身早已放行，这里放行字母键，
    ///   前台才收得到完整组合。
    /// - 其余一律吞（含幽灵修饰导致 `translate` 返回 None 的情形）：
    ///   漏给前台会出现「Electron 宿主收到半个组合再出一次字符」这类怪事。
    fn rung_unknown_visible_key(_s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        if is_modifier_vk(kb.vkCode) {
            return Some(Act::Pass);
        }
        if super::is_system_screenshot_key(kb.vkCode)
            || crate::keymap::pass_through_combo(hotkey_modifiers(), kb.vkCode)
        {
            return Some(Act::Pass);
        }
        if ctrl_or_win_down() {
            return Some(Act::Pass);
        }
        Some(Act::Swallow)
    }

    // ---- 隐藏态各 rung ----

    /// 隐藏态也要认出呼出热键：`RegisterHotKey` 被输入法占用时（搜狗默认 Ctrl+`），
    /// 就只有这条路径还能呼出。不是热键就给下一条，让观察者拿到这个键。
    fn rung_hidden_hotkey(_s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        let evt = translate(kb.vkCode, kb.scanCode)?;
        let allowed = super::hidden_global_event_allowed(
            &evt,
            super::BATCH_WATCH.load(Ordering::SeqCst),
        );
        if allowed && matches!(evt, KeyEvt::Toggle | KeyEvt::CycleNext) {
            // 只给主呼出热键（Alt/Win 修饰，见 `arm_summon_chord_cleanup`）武装断链，
            // 其它全局热键（快查/密码库）修饰键不同，不能误伤普通 Alt 菜单。
            // 在钩子里当场武装，不赌逻辑线程先跑完 show：Alt+` 快按时 Alt↑ 可能
            // 先于 show 的 `arm_show_modifiers` 到达，那一发就会漏给宿主触发菜单并
            // 抢走焦点（2026-12-22）。
            super::arm_summon_chord_cleanup();
        }
        allowed.then_some(Act::Emit(evt))
    }

    /// 资源管理器空格快速预览（Quick Look 式）：隐藏态下裸 Space 打开，Space/Esc 关闭。
    ///
    /// 必须在 `rung_hidden_channels` 之前：否则 Space 会先被行内补全/文本活动观察者吃掉。
    /// 打开后其它按键先关预览再继续走正常路由（不吞该键，避免用户按方向键/打字没反应）。
    /// 若当前前台落到了本进程窗口（焦点被浮窗抢走/系统误激活），立刻还给资源管理器。
    /// 必须发生在后续 qf_handle / 快查启动之前，否则「文件搜索」会因为前台是自己而拒绝启动。
    fn restore_space_target_fg() {
        let frame = super::SPACE_TARGET_FRAME.swap(0, Ordering::SeqCst);
        if frame == 0 {
            return;
        }
        SPACE_LAST_FRAME.store(frame, Ordering::SeqCst);
        SPACE_LAST_FRAME_MS.store(now_ms(), Ordering::SeqCst);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
            };
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() {
                let target = HWND(frame as *mut std::ffi::c_void);
                if IsWindow(Some(target)).as_bool() {
                    let _ = SetForegroundWindow(target);
                }
            }
        }
    }

    fn rung_hidden_space_preview(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        if !s.space_enabled && !s.space_open {
            return None;
        }
        let vk = kb.vkCode;
        if s.space_open {
            // 修饰键与系统截图组合不能把预览关掉：
            // - Shift/Ctrl/Alt/Win 只是组合前缀（Shift+滚轮横向滚动、Ctrl+C 复制选区、
            //   Win+Shift+S 截图），放行给系统但不关闭预览，避免按键穿透后框消失；
            // - 截图触发键（PrtSc / Win+Shift+S）同样放行且保持预览可见。
            if is_modifier_vk(vk) || super::is_system_screenshot_key(vk) {
                return Some(Act::Pass);
            }
            if !s.down {
                return None;
            }
            // 按住 Space 不放的自动重复：只在预览确实开着时吞掉，避免反复开关。
            // 不能放在 space_open 分支外：否则别的应用里长按空格也会被吞，
            // 且 SPACE_VK_DOWN 若因钩子瞬时重装漏掉 keyup 而卡住，Space 会永久失效。
            if vk == 0x20 && s.space_repeat {
                return Some(Act::Swallow);
            }
            if vk == 0x20 || vk == 0x1B {
                super::space_swallow_mark(vk);
                super::SPACE_PREVIEW_OPEN.store(false, Ordering::SeqCst);
                restore_space_target_fg();
                return Some(Act::Emit(KeyEvt::SpacePreviewClose));
            }
            // 其它键：先关预览，再把按键放回正常隐藏态路由（快查/行内/前台）。
            super::SPACE_PREVIEW_OPEN.store(false, Ordering::SeqCst);
            // 先还前台再投递 Close：逻辑线程可能立刻清掉 TARGET_FRAME。
            restore_space_target_fg();
            send(KeyEvt::SpacePreviewClose);
            return None;
        }
        if !s.space_enabled || !s.plain_down || vk != 0x20 {
            return None;
        }
        // 上一次按下状态可能因钩子重装漏了 keyup：不看重复位，Space 必须还能打开。
        if s.space_repeat {
            return None;
        }
        if ctrl_or_alt_or_win_down() || shift_down() {
            return None;
        }
        if QF_ACTIVE.load(Ordering::SeqCst) || s.fill_visible {
            return None;
        }
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId,
            };
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() {
                return None;
            }
            let Some(frame) = crate::explorer_shell::find_cabinet_frame(fg.0 as isize) else {
                return None;
            };
            if crate::explorer_shell::focus_is_edit_box(frame) {
                return None;
            }
            super::SPACE_PREVIEW_OPEN.store(true, Ordering::SeqCst);
            super::SPACE_TARGET_FRAME.store(frame, Ordering::SeqCst);
            super::space_swallow_mark(0x20);
            Some(Act::Emit(KeyEvt::SpacePreviewOpen { frame }))
        }
    }

    /// 三个常驻观察者：填充（密码库）→ 快查 → 行内补全。
    ///
    /// **独立 if 顺序执行，不是 else-if**：早期写成 else-if 时，「vault 开着就
    /// 命中填充分支」，导致快查/行内整个够不着（开 vault 即废两个功能）。
    /// 只认 WM_KEYDOWN：SYSKEYDOWN 是 Alt 组合，交下一条只做重置。
    fn rung_hidden_channels(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        if !s.plain_down {
            return None;
        }
        // 输入会话观察者：先于其它通道记一笔文本活动（不吞键，与 inline 开关无关）。
        if unsafe { text_activity_handle(kb) } {
            send(KeyEvt::TextActivity);
        }
        if s.vault_enabled && unsafe { fill_handle(kb) } {
            return Some(Act::Swallow);
        }
        if s.qf_enabled && unsafe { qf_handle(kb) } {
            return Some(Act::Swallow);
        }
        if s.inline_enabled && unsafe { inline_handle(kb) } {
            return Some(Act::Swallow);
        }
        None
    }

    /// 隐藏态的 Alt 组合：行内 buffer 直接作废（组合键不是搜索词），不吞。
    fn rung_hidden_inline_reset(s: &Snap, _kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        (s.sys_down && s.inline_enabled).then_some(Act::Notify(KeyEvt::InlineReset))
    }

    /// 顺序链执行器。
    fn first_of(chain: &[Rung], s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Option<Act> {
        chain.iter().find_map(|rung| rung(s, kb))
    }

    /// 按下：唯一入口。
    fn decide_down(s: &Snap, kb: &KBDLLHOOKSTRUCT) -> Act {
        // 注入键（自家模拟粘贴、输入法合成、热键软件）：一律放行。
        // 不放行会把模拟粘贴吃掉，钩子也永远不该和 IME 抢合成键。
        if s.injected {
            return Act::Pass;
        }
        if s.vis && !s.vault_dialog {
            // ⚠ 这里原先会对「物理已松开的修饰键」清记账（`drop_latches_physically_up`）。
            // 那个判断对**被我们吞掉的**修饰键恒为真：面板可见期间 Alt↓ 被
            // `rung_alt_down` 吞掉，系统没收到 → `GetAsyncKeyState` 报 up，
            // 于是每次按非修饰键都顺手把 Alt 记账抹掉。抹掉之后 `` ` `` 匹配不到
            // Alt+`，落进 Fallback 变成字符打进搜索框（2026-12-15 现场实测）。
            // 卡住的记账由 `heal_stuck_modifiers`（只在 show 时、且仅在没接管该键时）
            // 负责，别在这里做逐键纠正。
            return first_of(VISIBLE_RUNGS, s, kb).unwrap_or(Act::Pass);
        }
        if s.recording >= 0 {
            // 设置窗口热键录制：KEYDOWN + SYSKEYDOWN 全吞并上报原始码 + 修饰快照
            // （Alt 组合走 SYSKEYDOWN，只认 KEYDOWN 会永远采不到 Ctrl+Alt+V）。
            // 纯修饰由逻辑层忽略；注入事件到不了这里（上面已放行）。
            if is_modifier_vk(s.vk) {
                return Act::Swallow;
            }
            return Act::Notify(KeyEvt::RecordVk(s.vk, current_modifiers()));
        }
        if !s.vis {
            return first_of(HIDDEN_RUNGS, s, kb).unwrap_or(Act::Pass);
        }
        Act::Pass
    }

    /// 松开：三件事，顺序固定。
    ///
    /// 1) 连打轮选的修饰键松手 → 上报 `CycleRelease`（逻辑层粘贴当前选中并关窗）；
    /// 2) Alt↑ 的单击语义（`handle_alt_up` 认领就结束）；
    /// 3) 可见时非修饰键的 keyup 也吞 —— 只吞 keydown 的话，Electron 宿主仍会
    ///    据 keyup 再出一次字符。修饰键与系统截图键的 keyup 必须放行，
    ///    否则系统收不到配对（截图会一直按着）。
    fn handle_keyup(s: &Snap) -> bool {
        if s.injected || !s.vis || s.vault_dialog {
            return false;
        }
        // 必须用 hotkey_modifiers：current_modifiers 会把仍按着的呼出修饰键抹掉，
        // 连点 ` 的抬起会被看成组合已破，第二次按下马上就粘贴。
        if crate::gesture::release_should_paste(s.vis, super::CYCLE_ARMED.load(Ordering::SeqCst))
            && super::cycle_release_should_fire(
                super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
                hotkey_modifiers(),
                s.vk,
            )
        {
            super::CYCLE_ARMED.store(false, Ordering::SeqCst);
            send(KeyEvt::CycleRelease);
        }
        if handle_alt_up(s.vk) {
            return true;
        }
        !is_modifier_vk(s.vk) && !super::is_system_screenshot_key(s.vk)
    }

    /// 呼出键判定现场打包成一个 u32：钩子回调里只许写原子、不许写盘（写盘超时会被
    /// 系统静默摘钩），真正的日志由逻辑线程读这个原子落盘。
    ///
    /// 位布局：0 可见 / 1 已按下 / 2 丢弃 / 3 吞 / 4..8 物理 / 8..12 保留 / 12..16 记账。
    fn clipvk_trace_bits(
        vis: bool,
        already_down: bool,
        drop: bool,
        swallow: bool,
        phys: u32,
        latch: u32,
    ) -> u32 {
        let mut bits = 0u32;
        if vis {
            bits |= 1;
        }
        if already_down {
            bits |= 2;
        }
        if drop {
            bits |= 4;
        }
        if swallow {
            bits |= 8;
        }
        (bits | (phys & 0xF) << 4 | (latch & 0xF) << 12) as u32
    }

    /// **接管阶段**：这个键归谁。改账本、必要时投递事件；成立即吞键结束。
    ///
    /// 五段的先后是硬的（就是旧 `hook_proc` 里的顺序），别随手调换：
    /// 自动重复 → 轮选记账 → Win+V 接管 → 呼出修饰键断链 → 批量推进。
    unsafe fn take_phases(kb: &KBDLLHOOKSTRUCT, snap: &Snap) -> bool {
        let (down, up, injected) = (snap.down, snap.up, snap.injected);
        // 1) 同一轮呼出键的自动重复直接丢掉，不重新呼出/隐藏。
        if kb.vkCode == super::CLIP_VK.load(Ordering::SeqCst) {
            if up {
                super::CLIP_VK_DOWN.store(false, Ordering::SeqCst);
            } else {
                let vis = snap.vis;
                let already = super::CLIP_VK_DOWN.swap(true, Ordering::SeqCst);
                let drop = super::summon_repeat_should_drop();
                let swallow =
                    !injected && super::summon_repeat_should_swallow(vis, already, drop);
                {
                    // 只写原子快照，供逻辑线程落日志（钩子里不写盘）。
                    let latch = (if ALT_HELD.load(Ordering::SeqCst) { 1u32 } else { 0 })
                        | (if super::WIN_HELD.load(Ordering::SeqCst) { 2 } else { 0 })
                        | (if super::CTRL_HELD.load(Ordering::SeqCst) { 4 } else { 0 })
                        | (if super::SHIFT_HELD.load(Ordering::SeqCst) { 8 } else { 0 });
                    super::CLIPVK_TRACE.store(
                        clipvk_trace_bits(vis, already, drop, swallow, hotkey_modifiers(), latch),
                        Ordering::SeqCst,
                    );
                }
                if swallow {
                    return true;
                }
            }
        }
        // 2) 连打轮选记账（issue #5）：呼出热键的修饰键一松，组合即破 → 记「已松开」，
        //    下一次热键走正常 Toggle；松开前重复热键则走 CycleNext（见 translate）。
        //    只看修饰键抬起；弹窗隐藏时记的值无害（show/hide 路径都会复位）。
        //    合成抬起（release_hotkey_modifiers 的 SendInput）不能把轮选记成已松开。
        if up
            && !injected
            && is_modifier_vk(kb.vkCode)
            && (super::clip_combo_broken(
                super::CLIP_MOD.load(Ordering::SeqCst),
                hotkey_modifiers(),
            )
                // 抬起的键本身就是组合成员 → 必破（物理键态在钩子回调里可能过期，
                // 以被抬起的键为准，不赌 GetAsyncKeyState）。
                || (super::CLIP_MOD.load(Ordering::SeqCst) & super::mod_bit_for_vk(kb.vkCode)) != 0)
        {
            super::CYCLE_MOD_RELEASED.store(true, Ordering::SeqCst);
        }
        // 3) Win+V 接管（详见 docs/INTERACTIONS.md §8.2）。
        if intercept_win_v(kb, down, up) {
            return true;
        }
        // 4) 呼出热键的修饰键（Alt/Win）↑：吞掉并「断链」。
        //    为什么要合成 Ctrl 见 `SUMMON_CHORD_CLEANUP_UNTIL_MS` 的长注释。
        //    放在可见性门之外：松手晚于面板隐藏时同样要收尾；也必须早于
        //    `handle_alt_up`（呼出时的 Alt 从没武装过单击菜单，交给那边只会放行给宿主）。
        if up {
            let mods = super::CLIP_MOD.load(Ordering::SeqCst);
            // 不按 `LLKHF_INJECTED` 一律跳过：输入法/热键软件常把热键合成后再投递，
            // 那种路径同样会「宿主只收到修饰键↓/↑」。只认自家清理键的标记位防自触发。
            let summon_mod = (matches!(kb.vkCode, 0x12 | 0xA4 | 0xA5)
                && mods & crate::settings::MOD_ALT != 0)
                || (matches!(kb.vkCode, 0x5B | 0x5C) && mods & crate::settings::MOD_WIN != 0);
            if summon_mod && kb.dwExtraInfo != CHORD_CLEANUP_MAGIC {
                if chord_cleanup_should_fire(
                    chord_cleanup_pending(),
                    ALT_ARMED.load(Ordering::SeqCst),
                ) {
                    // 连打轮选 + 松手粘贴必须赶在断链之前：断链会吞掉这一发真实
                    // Alt/Win↑ 并补发合成抬起，下面的「可见态 keyup」分支就再也
                    // 看不到它了 —— 症状正是「切到下一个之后松手不粘贴」（2026-12-14）。
                    if snap.vis
                        && !injected
                        && crate::gesture::release_should_paste(
                            true,
                            super::CYCLE_ARMED.load(Ordering::SeqCst),
                        )
                        && super::cycle_release_should_fire(
                            super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
                            hotkey_modifiers(),
                            kb.vkCode,
                        )
                    {
                        super::CYCLE_ARMED.store(false, Ordering::SeqCst);
                        send(KeyEvt::CycleRelease);
                    }
                    clear_chord_cleanup();
                    // LLKHF_EXTENDED(0x01)：右 Alt 区别于左 Alt 的扩展位。
                    inject_chord_cleanup(
                        kb.vkCode,
                        kb.flags.0 & 0x01 != 0,
                        super::MOD_DOWN_SEQ.load(Ordering::SeqCst),
                    );
                    return true;
                }
                // 用户重新按过 Alt（单击菜单）或已超时：陈旧标志清掉，别留给下一次。
                if chord_cleanup_pending() {
                    clear_chord_cleanup();
                }
            }
        }
        // 5) 批量推进：**按下**时武装（此刻修饰键状态还能读到），**松开**时只看武装位。
        //    旧实现把两件事都放在 KEYUP 现读物理键态，Ctrl 比 V 先松开那一次就丢推进
        //    （队列不动、剪贴板仍是上一条 → 用户感知「时好时坏」）。
        if super::is_paste_key(kb.vkCode) {
            if down {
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
            } else if up {
                // 无论本次是否推进都清掉武装位，避免留到下一次无关的松键。
                let armed = PASTE_ARMED.swap(false, Ordering::SeqCst);
                if armed && !injected && !snap.vis && super::BATCH_WATCH.load(Ordering::SeqCst) {
                    send(KeyEvt::BatchAdvance);
                }
            }
        }
        false
    }

    /// 回到钩子链的下一家。`nCode < 0` 必须原样交还，否则系统会把这个钩子
    /// 从链上拿掉，之后按键全部穿透。
    fn call_next(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let hhk = HOOK.load(Ordering::SeqCst);
        let handle = if hhk == 0 {
            None
        } else {
            Some(HHOOK(hhk as *mut _))
        };
        unsafe { CallNextHookEx(handle, code, wparam, lparam) }
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // 存活计数只留在原子里。这里曾经每 500 次写 hotkey_debug.log：
        // LL 钩子回调里写盘一旦超过系统超时（约 300ms），Windows 会静默摘钩
        // 且不清我们的句柄。消息泵还在跳，只看 pump_fresh 的重装会跳过，
        // 死钩留到进程退出——RegisterHotKey 仍能呼出，普通键全部穿透。
        HOOK_HITS.fetch_add(1, Ordering::Relaxed);
        LAST_HIT_MS.store(now_ms(), Ordering::Relaxed);
        if code != 0 {
            return call_next(code, wparam, lparam);
        }
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let down = wparam.0 == WM_KEYDOWN || wparam.0 == WM_SYSKEYDOWN;
        let up = wparam.0 == WM_KEYUP || wparam.0 == WM_SYSKEYUP;
        if !down && !up {
            return call_next(code, wparam, lparam);
        }
        // note_modifier 会在这一下里把 Alt 记账写成按下，武装判定要看写之前的值，
        // 才能分清「用户新按下」和「自动重复 / 系统补来的 keydown」。
        let alt_before = ALT_HELD.load(Ordering::SeqCst);
        let phys_now = super::phys_mask();
        // 诊断环：记录真实的修饰键事件序列（含吞/清了记账），由逻辑线程落盘。
        if is_modifier_vk(kb.vkCode) {
            super::ring_push(
                if down { super::RING_DOWN } else { super::RING_UP },
                kb.vkCode,
                alt_before,
                phys_now & crate::settings::MOD_ALT != 0,
                kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0),
            );
        }
        update_pt_latch(kb.vkCode, down);
        super::note_modifier(
            kb.vkCode,
            down,
            kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0),
        );
        // 现场只取一次，之后所有判定吃这一份。
        let mut snap = Snap::capture(kb, wparam, alt_before);
        // Space 自动重复追踪：必须在 repeat 判定前更新；松开时清位。
        if kb.vkCode == 0x20 {
            if down {
                let now = now_ms();
                let prev = super::SPACE_VK_DOWN.swap(true, Ordering::SeqCst);
                let last = super::SPACE_VK_DOWN_MS.swap(now, Ordering::SeqCst);
                // 钩子瞬时重装可能漏掉 keyup，陈旧超过 1.2s 的按下位不再算重复。
                let stale = prev && now.saturating_sub(last) > 1_200;
                snap.space_repeat = prev && !stale;
                if stale {
                    // 同时清掉漏掉的 keyup 留下的「抬起也吞」配对位，
                    // 否则下一次 Space 抬起会被误吞，宿主只收到 keydown。
                    super::space_swallow_clear(0x20);
                }
            } else if up {
                super::SPACE_VK_DOWN.store(false, Ordering::SeqCst);
                super::SPACE_VK_DOWN_MS.store(0, Ordering::SeqCst);
            }
        }
        // 空格预览吞掉的按下（Space/Esc）对应抬起也吞掉，避免漏给 Explorer/宿主。
        if up
            && kb.flags & LLKHF_INJECTED == KBDLLHOOKSTRUCT_FLAGS(0)
            && super::space_swallow_take(kb.vkCode)
        {
            return LRESULT(1);
        }
        // 第一段：接管（这个键归谁）。
        if take_phases(kb, &snap) {
            return LRESULT(1);
        }
        // 第二段：路由（归我们的键做什么）。
        if snap.down {
            if apply(decide_down(&snap, kb)) {
                return LRESULT(1);
            }
            // 隐藏态的 Alt 组合（SYSKEYDOWN）＝ 会话作废：填充下拉窗跟着关。
            // 只在没被吞时执行（被吞的键提前 return 了，与旧结构一致）。
            if snap.sys_down && !snap.vis && snap.vault_enabled && snap.fill_visible {
                send(KeyEvt::FillReset);
            }
        } else if handle_keyup(&snap) {
            return LRESULT(1);
        }
        call_next(code, wparam, lparam)
    }

    #[cfg(test)]
    mod route_tests {
        use super::*;

        fn kb(vk: u32) -> KBDLLHOOKSTRUCT {
            let mut k: KBDLLHOOKSTRUCT = unsafe { std::mem::zeroed() };
            k.vkCode = vk;
            k
        }

        fn snap(vk: u32) -> Snap {
            Snap {
                down: true,
                plain_down: true,
                vk,
                ..Default::default()
            }
        }

        /// Shift：`is_modifier_vk` 为真，因此不会触发 latch 清理，测试无副作用。
        const VK_SHIFT: u32 = 0x10;
        const VK_PRTSC: u32 = 0x2C;

        #[test]
        fn injected_keys_are_never_touched() {
            let mut s = snap(VK_SHIFT);
            s.injected = true;
            s.vis = true;
            assert!(matches!(decide_down(&s, &kb(VK_SHIFT)), Act::Pass));
        }

        #[test]
        fn visible_with_vault_dialog_is_pass() {
            let mut s = snap(VK_SHIFT);
            s.vis = true;
            s.vault_dialog = true;
            assert!(matches!(decide_down(&s, &kb(VK_SHIFT)), Act::Pass));
        }

        #[test]
        fn recording_swallows_and_reports_raw_code() {
            let mut s = snap(0x41);
            s.recording = 0;
            match decide_down(&s, &kb(0x41)) {
                Act::Notify(KeyEvt::RecordVk(vk, _)) => assert_eq!(vk, 0x41),
                other => panic!("录制态应上报 RecordVk，实得 {other:?}"),
            }
            // 纯修饰键一样吞，但不上报（逻辑层忽略纯修饰）。
            let mut m = snap(VK_SHIFT);
            m.recording = 0;
            assert!(matches!(decide_down(&m, &kb(VK_SHIFT)), Act::Swallow));
        }

        #[test]
        fn modifier_key_passes_in_visible_panel() {
            let mut s = snap(VK_SHIFT);
            s.vis = true;
            assert!(matches!(decide_down(&s, &kb(VK_SHIFT)), Act::Pass));
        }

        #[test]
        fn screenshot_key_passes_in_visible_panel() {
            let mut s = snap(VK_PRTSC);
            s.vis = true;
            assert!(matches!(decide_down(&s, &kb(VK_PRTSC)), Act::Pass));
        }

        #[test]
        fn explorer_rung_is_terminal_even_when_qf_does_not_swallow() {
            let mut s = snap(VK_SHIFT);
            s.vis = true;
            s.explorer_fg = true;
            s.qf_active = true;
            s.qf_enabled = false; // 快查没接管 → 也应停在「放行」，不许串到后面的绑定表
            assert!(matches!(decide_down(&s, &kb(VK_SHIFT)), Act::Pass));
        }

        #[test]
        fn hidden_channels_only_take_plain_keydown() {
            let kb = kb(0x41);
            let mut s = snap(0x41);
            s.sys_down = true;
            s.plain_down = false;
            assert!(rung_hidden_channels(&s, &kb).is_none());
            s.sys_down = false;
            s.plain_down = true;
            // 三个观察者都关着：没人认领。
            assert!(rung_hidden_channels(&s, &kb).is_none());
        }

        #[test]
        fn hidden_syskey_resets_inline_without_swallowing() {
            let mut s = snap(0x12);
            s.sys_down = true;
            s.plain_down = false;
            s.inline_enabled = true;
            match rung_hidden_inline_reset(&s, &kb(0x12)) {
                Some(Act::Notify(KeyEvt::InlineReset)) => {}
                other => panic!("应为 Notify(InlineReset)，实得 {other:?}"),
            }
            s.inline_enabled = false;
            assert!(rung_hidden_inline_reset(&s, &kb(0x12)).is_none());
        }

        #[test]
        fn fj_passthrough_wins_over_everything() {
            let mut s = snap(0x41);
            s.vis = true;
            s.fj_picker = true;
            s.fj_type_passthrough = true;
            s.edit = 1; // 编辑浮层也开着，但 FJ 输入框优先
            assert!(matches!(decide_down(&s, &kb(0x41)), Act::Pass));
        }

        #[test]
        fn visible_rung_order_is_the_spec() {
            let order: Vec<usize> = VISIBLE_RUNGS.iter().map(|f| *f as usize).collect();
            let idx = |f: Rung| order.iter().position(|x| *x == f as usize).unwrap();
            assert!(idx(rung_fj_type_passthrough) < idx(rung_fj_picker));
            assert!(idx(rung_fj_picker) < idx(rung_explorer_passthrough));
            assert!(idx(rung_explorer_passthrough) < idx(rung_edit_key_swallow));
            assert!(idx(rung_edit_overlay_passthrough) < idx(rung_keymap_emit));
            assert!(idx(rung_keymap_emit) < idx(rung_unknown_visible_key));
        }

        #[test]
        fn hidden_rung_order_is_the_spec() {
            let order: Vec<usize> = HIDDEN_RUNGS.iter().map(|f| *f as usize).collect();
            let idx = |f: Rung| order.iter().position(|x| *x == f as usize).unwrap();
            // 热键必须最先：隐藏态的呼出不能被观察者抢走；空格预览要早于观察者，
            // 否则裸 Space 会被行内补全/文本活动观察者先处理。
            assert!(idx(rung_hidden_hotkey) < idx(rung_hidden_space_preview));
            assert!(idx(rung_hidden_space_preview) < idx(rung_hidden_channels));
            assert!(idx(rung_hidden_channels) < idx(rung_hidden_inline_reset));
        }

        #[test]
        fn space_preview_closes_on_space_or_esc_and_ignores_repeat() {
            let mut s = snap(0x20);
            s.space_enabled = true;
            s.space_open = true;
            match rung_hidden_space_preview(&s, &kb(0x20)) {
                Some(Act::Emit(KeyEvt::SpacePreviewClose)) => {}
                other => panic!("Space 应关闭空格预览，实得 {other:?}"),
            }
            let mut e = s;
            e.vk = 0x1B;
            match rung_hidden_space_preview(&e, &kb(0x1B)) {
                Some(Act::Emit(KeyEvt::SpacePreviewClose)) => {}
                other => panic!("Esc 应关闭空格预览，实得 {other:?}"),
            }
            let mut r = s;
            r.space_repeat = true;
            assert!(matches!(
                rung_hidden_space_preview(&r, &kb(0x20)),
                Some(Act::Swallow)
            ));
        }

        #[test]
        fn held_space_repeat_without_preview_is_not_swallowed() {
            // 旧实现只要插件开着就吞所有重复 Space，别的应用/输入框里长按空格失效。
            let mut s = snap(0x20);
            s.space_enabled = true;
            s.space_repeat = true;
            assert!(rung_hidden_space_preview(&s, &kb(0x20)).is_none());
        }

        #[test]
        fn clipvk_trace_bit_layout() {
            assert_eq!(clipvk_trace_bits(false, false, false, false, 0, 0), 0);
            // 0x3F = 可见|已按下|丢弃|吞；phys 1 → bit4；latch 3 → bit12..13
            assert_eq!(clipvk_trace_bits(true, true, true, true, 1, 3), 0x301F);
        }

        /// 面板热闹期间「按着的修饰键必须挡打字」——挡住才不会把 `` ` `` 当成字符
        /// 塞进搜索框。这是 `hotkey_modifiers()` 与 `ctrl_or_alt_or_win_down()`
        /// 同口径的唯一锁：任一边单独加例外就会重现 2026-12-15 那个洞。
        #[test]
        fn held_modifier_blocks_typing_consistently() {
            use crate::keyboard_hook::{masked_mods, modifier_blocks_typing};
            use crate::settings::{MOD_ALT, MOD_CONTROL};
            assert!(!modifier_blocks_typing(0, 0));
            // 物理按着（Alt↓ 没被吞）
            assert!(modifier_blocks_typing(MOD_ALT, 0));
            // 只剩记账（Alt↓ 被我们吞了，物理态读成 up）
            assert!(modifier_blocks_typing(0, MOD_ALT));
            // 合成掩码就是并集
            assert_eq!(masked_mods(MOD_ALT, MOD_CONTROL), MOD_ALT | MOD_CONTROL);
        }

        /// R2 延伸（Win 接管段）：Win 会话里 `Win+方向键` 必须变成面板导航事件
        /// （`CycleStep/CyclePage`）并吞掉按下/抬起，绝不能被 `win_take_action`
        /// 当成 Win 组合去合成 `Win+↑/↓/←/→`（那会在系统里触发贴靠/最大化/最小化）。
        /// 注意：本用例改多处全局静态量，结尾恢复原值（并装一个临时事件通道收事件）。
        #[test]
        fn win_cycle_nav_arrows_become_panel_nav_not_win_chord() {
            use crate::keyboard_hook::{evt_channel, CYCLE_ARMED, REPLACE_WIN_V, WIN_CYCLE_NAV};
            let _g = crate::keyboard_hook::GLOBAL_SESSION_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rx = evt_channel();
            REPLACE_WIN_V.store(true, Ordering::SeqCst);
            WIN_TAKEN.store(true, Ordering::SeqCst);
            WIN_USED.store(false, Ordering::SeqCst);
            WIN_TAKEN_AT.store(now_ms(), Ordering::SeqCst);
            WIN_CYCLE_NAV.store(true, Ordering::SeqCst);
            CYCLE_ARMED.store(false, Ordering::SeqCst);

            // Win+↓ 按下：吞键 + 发 CycleStep(1) + 武装松手粘贴。
            let down = kb(0x28);
            assert!(
                unsafe { super::intercept_win_v(&down, true, false) },
                "Win+↓ 必须被吞掉，不得放行/合成给系统"
            );
            assert!(
                WIN_CONSUMED_KEYS[0x28].load(Ordering::SeqCst),
                "按下被吞 → 抬起要由 WIN_CONSUMED_KEYS 成对吞掉"
            );
            assert!(CYCLE_ARMED.load(Ordering::SeqCst), "导航即算轮选过：要武装松手粘贴");
            assert_eq!(rx.try_recv().ok(), Some(KeyEvt::CycleStep(1)));

            // 抬起：成对吞掉并清 consumed，不再发事件。
            assert!(
                unsafe { super::intercept_win_v(&down, false, true) },
                "Win+↓ 抬起必须吞掉"
            );
            assert!(!WIN_CONSUMED_KEYS[0x28].load(Ordering::SeqCst));
            assert!(rx.try_recv().is_err(), "抬起不再发导航事件");

            // Win+←/→ 同理翻页（← 上一页 / → 下一页），一轮一个事件。
            CYCLE_ARMED.store(false, Ordering::SeqCst);
            for (vk, want) in [(0x25u32, KeyEvt::CyclePage(-1)), (0x27, KeyEvt::CyclePage(1))] {
                let k = kb(vk);
                assert!(unsafe { super::intercept_win_v(&k, true, false) });
                assert_eq!(rx.try_recv().ok(), Some(want));
                assert!(unsafe { super::intercept_win_v(&k, false, true) });
            }

            // 恢复全局状态，避免污染并行测试。
            WIN_TAKEN.store(false, Ordering::SeqCst);
            WIN_USED.store(false, Ordering::SeqCst);
            WIN_TAKEN_AT.store(0, Ordering::SeqCst);
            WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
            CYCLE_ARMED.store(false, Ordering::SeqCst);
            REPLACE_WIN_V.store(false, Ordering::SeqCst);
        }

        /// 端到端状态机回归（2026-12-26 现场「Win 按住 ↑/↓ 仍穿透」）：
        /// 按真实时序走一遍 `Win↓ → V↓ → V↑ → (逻辑线程) set_visible(true) → ↓↓ → Win↑`，
        /// 全程只经过真实入口 `intercept_win_v` 与 `set_visible`。
        /// 旧实现把 `WIN_CYCLE_NAV` 清零写在 `set_visible` 的公共段里，显示面板那一步
        /// 就把钩子在 V↓ 现场刚置的位清掉了，`↓` 于是落回 `SwallowAsChord` → 合成真
        /// `Win+↓` 注入系统（贴靠/最大化/最小化）。本用例锁死这条时序。
        #[test]
        fn win_v_show_then_arrows_navigate_and_win_release_pastes() {
            use crate::keyboard_hook::{
                evt_channel, is_visible, set_visible, CYCLE_ARMED, REPLACE_WIN_V, WIN_CYCLE_NAV,
            };
            let _g = crate::keyboard_hook::GLOBAL_SESSION_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rx = evt_channel();
            let prev_vis = is_visible();
            set_visible(false); // 基线：面板隐藏（真实手势起点）
            REPLACE_WIN_V.store(true, Ordering::SeqCst);
            WIN_TAKEN.store(false, Ordering::SeqCst);
            WIN_USED.store(false, Ordering::SeqCst);
            WIN_TAKEN_AT.store(0, Ordering::SeqCst);
            WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
            CYCLE_ARMED.store(false, Ordering::SeqCst);

            // ① Win↓：开启接管（隐藏态 → 方向键导航位先不置）。
            assert!(unsafe { super::intercept_win_v(&kb(0x5B), true, false) });
            assert!(WIN_TAKEN.load(Ordering::SeqCst));
            assert!(!WIN_CYCLE_NAV.load(Ordering::SeqCst), "隐藏态 Win↓ 不置导航位");

            // ② V↓：本轮 Win+V 呼出面板 → 方向键导航位当场置位，投递 WinV。
            assert!(unsafe { super::intercept_win_v(&kb(0x56), true, false) });
            assert!(
                WIN_CYCLE_NAV.load(Ordering::SeqCst),
                "Win+V 呼出那一发 V 必须置位方向键导航会话"
            );
            assert_eq!(rx.try_recv().ok(), Some(KeyEvt::WinV));

            // ③ V↑：成对吞掉（不再投递）。
            assert!(unsafe { super::intercept_win_v(&kb(0x56), false, true) });
            assert!(rx.try_recv().is_err());

            // ④ 逻辑线程收到 WinV → show_popup → set_visible(true)：
            //    不得清掉刚置位的 WIN_CYCLE_NAV（旧实现就是在这里丢的）。
            set_visible(true);
            assert!(
                WIN_CYCLE_NAV.load(Ordering::SeqCst),
                "set_visible(true) 不能清掉 WIN_CYCLE_NAV"
            );
            assert!(WIN_TAKEN.load(Ordering::SeqCst), "显示面板不得动 Win 接管闩");

            // ⑤ Win 还按着，连按 ↓↓：每次都被吞 + 发 CycleStep(1)，并武装松手粘贴。
            for _ in 0..2 {
                let k = kb(0x28);
                assert!(unsafe { super::intercept_win_v(&k, true, false) });
                assert!(WIN_CONSUMED_KEYS[0x28].load(Ordering::SeqCst));
                assert!(unsafe { super::intercept_win_v(&k, false, true) });
                assert_eq!(rx.try_recv().ok(), Some(KeyEvt::CycleStep(1)));
            }
            assert!(CYCLE_ARMED.load(Ordering::SeqCst), "导航即武装松手粘贴");

            // ⑥ Win↑：清零接管/导航位，发 CycleRelease（逻辑层据此粘贴并关窗）。
            assert!(unsafe { super::intercept_win_v(&kb(0x5B), false, true) });
            assert!(!WIN_TAKEN.load(Ordering::SeqCst));
            assert!(!WIN_CYCLE_NAV.load(Ordering::SeqCst), "Win↑ 结束导航会话");
            assert_eq!(rx.try_recv().ok(), Some(KeyEvt::CycleRelease));

            // 恢复全局状态，避免污染并行测试。
            set_visible(false);
            set_visible(prev_vis);
            WIN_TAKEN.store(false, Ordering::SeqCst);
            WIN_USED.store(false, Ordering::SeqCst);
            WIN_TAKEN_AT.store(0, Ordering::SeqCst);
            WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
            CYCLE_ARMED.store(false, Ordering::SeqCst);
            REPLACE_WIN_V.store(false, Ordering::SeqCst);
            for k in [0x28u32, 0x56, 0x5B] {
                WIN_CONSUMED_KEYS[k as usize].store(false, Ordering::SeqCst);
            }
        }
    }

    /// Win 键接管的唯一入口（`docs/INTERACTIONS.md` §8 第 4 条「从 Win↓ 就开始接管」）。
    ///
    /// 为什么不是老写法（只吞 V + Win↑，再用合成 Win↑ 收尾）：Shell 判「Win 单按」
    /// 看的是它自己的输入队列，注入的 Ctrl / F24 到底算不算「组合里的那个别的键」
    /// 不稳定 —— 用户现场就是「第一次 Win+V 连点正常，第二次松 Win 直接弹开始菜单」
    /// （2026-12-15）。现在真实 Win↓ 也吞掉，Win+V 场景系统**根本没有这次按下**，
    /// 不存在「按下期间没有别的键」这个判定，也就弹不出菜单，更不会留下卡住的 Win。
    ///
    /// 代价与补偿：接管期间非 V 的键要能用（Win+E / Win+Tab / Win+L），
    /// 但**不能**采用「放行物理键 + 独立线程异步补 Win↓」：物理键会先于补发的
    /// Win↓ 到达系统，系统看到的是孤立 E/I，全部 Win 组合因此失效（2026-12-22 现场）。
    /// 现在改为吞掉该键并合成完整有序组合：`Win↓ + 当前键↓/↑ + Win↑`（Shift/Ctrl/Alt
    /// 已由系统自行接收），单按 Win 仍补一对 Win↓+Win↑ 交还系统（开始菜单照常）。
    /// 判定全在 [`win_take_action`] 里，有单测。
    unsafe fn intercept_win_v(kb: &KBDLLHOOKSTRUCT, down: bool, up: bool) -> bool {
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            // 我们自己补的 Win↓/Win↑、别的工具注入的键都不参与接管。
            return false;
        }
        let vk = kb.vkCode;
        let idx = (vk & 0xFF) as usize;
        // 被吞过 keydown 的物理键，它的 keyup 必须成对吞掉；即使 Win 先松开、
        // 接管已经结束，也要把这一发迟到的抬起吞掉（合成组合里已经有按键抬起）。
        if up && !is_win_vk(vk) && WIN_CONSUMED_KEYS[idx].swap(false, Ordering::SeqCst) {
            return true;
        }
        if !REPLACE_WIN_V.load(Ordering::SeqCst) {
            return false;
        }
        let had_taken = WIN_TAKEN.load(Ordering::SeqCst);
        let used = WIN_USED.load(Ordering::SeqCst);
        let stale = had_taken && now_ms().saturating_sub(WIN_TAKEN_AT.load(Ordering::SeqCst)) > 8_000;
        if stale {
            // 钩子漏掉了真实 Win↑（线程卡过、钩子被重装）。接管超时后必须**当作
            // 没在接管**，否则用户下一次普通按键会凭空合成幽灵 Win 组合。
            WIN_TAKEN.store(false, Ordering::SeqCst);
            WIN_USED.store(false, Ordering::SeqCst);
            WIN_HELD.store(false, Ordering::SeqCst);
            super::WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
            clear_win_consumed();
            crate::win_popup::append_debug_log(
                "winv_debug.log",
                &format!("take-stale vk=0x{vk:X} -> 放弃接管（漏了 Win↑）"),
            );
        }
        let taken = had_taken && !stale;
        // Shift/Ctrl/Alt 放行给系统：Win+Shift+S / Win+Ctrl+D 需要系统自己看见它们。
        if taken && win_takeover_passthrough_modifier(vk) {
            return false;
        }
        // R2 延伸：Win+V 呼出的面板会话（或面板已可见时开始接管）里 Win 还按着时，
        // ↑/↓ 上下选择、←/→ 左右翻页，松开 Win 直接粘贴；**不合成 Win+方向键**——
        // 否则 Win+↑/↓/←/→ 会触发系统的贴靠/最大化/最小化（快捷键穿透）。
        // 必须在 win_take_action 之前：它会把非 V 键一律判成 SwallowAsChord。
        if taken && down && super::WIN_CYCLE_NAV.load(Ordering::SeqCst) {
            if let Some(evt) = super::cycle_nav_evt(vk) {
                // 吞掉按下；抬起由本函数开头的 WIN_CONSUMED_KEYS 成对吞掉。
                WIN_CONSUMED_KEYS[idx].store(true, Ordering::SeqCst);
                WIN_USED.store(true, Ordering::SeqCst);
                // 导航期间给接管续命：Win+V 呼出后停顿几秒再按方向键，不能因为
                // 距 Win↓ 已超过 8s 被判过期而把方向键掉回系统（Win+↓ 变贴靠/滚动）。
                WIN_TAKEN_AT.store(now_ms(), Ordering::SeqCst);
                super::note_cycle_nav_armed();
                crate::win_popup::append_debug_log(
                    "winv_debug.log",
                    &format!("take vk=0x{vk:X} -> cycle-nav {evt:?}"),
                );
                send(evt);
                return true;
            }
        }
        let action = win_take_action(vk, down, up, taken, used, false);
        if action == WinTake::Pass {
            return false;
        }
        let ext = kb.flags.0 & 0x01 != 0; // LLKHF_EXTENDED
        crate::win_popup::append_debug_log(
            "winv_debug.log",
            &format!(
                "take vk=0x{vk:X} down={down} up={up} taken={taken} used={used} -> {action:?}",
            ),
        );
        match action {
            WinTake::Pass => false,
            WinTake::Swallow => {
                if is_win_vk(vk) && down {
                    // 开启接管：记账时间戳，本轮还没消费任何动作，清掉上一轮残留的
                    // consumed 位（上一轮若漏了 keyup，不能影响这一轮键抬起判定）。
                    if !taken {
                        WIN_USED.store(false, Ordering::SeqCst);
                        clear_win_consumed();
                        // 面板已经开着时重新按下 Win（新接管）立即生效：方向键归面板导航。
                        // 面板隐藏时先不置位——等这轮真的按了 V 呼出（SwallowAsHotkey
                        // 那一发）或面板由别的途径可见时再说。
                        super::WIN_CYCLE_NAV.store(is_visible(), Ordering::SeqCst);
                    }
                    WIN_TAKEN_VK.store(vk, Ordering::SeqCst);
                    WIN_TAKEN_SCAN.store(kb.scanCode, Ordering::SeqCst);
                    WIN_TAKEN_EXT.store(ext, Ordering::SeqCst);
                    WIN_TAKEN.store(true, Ordering::SeqCst);
                    WIN_TAKEN_AT.store(now_ms(), Ordering::SeqCst);
                } else if is_win_vk(vk) && up {
                    // 已消费过（V 或其它 Win 组合）：吞掉 Win↑ 且**什么都不注入**——
                    // 系统看到的是已经收尾的完整组合，不会弹出开始菜单。
                    WIN_TAKEN.store(false, Ordering::SeqCst);
                    WIN_USED.store(false, Ordering::SeqCst);
                    // 方向键导航会话随 Win↑ 结束（松手粘贴走下面的 CycleRelease）。
                    super::WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
                    clear_chord_cleanup();
                    // 连打轮选松手粘贴（issue #5）：Win 抬起 = 松手，逻辑层粘贴当前
                    // 选中并关窗。必须在本函数返回前发——这个 keyup 被吞了，走不到
                    // 下面通用的抬起块。
                    if super::CYCLE_ARMED.load(Ordering::SeqCst)
                        && super::cycle_release_should_fire(
                            super::CYCLE_COMBO_MOD.load(Ordering::SeqCst),
                            hotkey_modifiers(),
                            vk,
                        )
                    {
                        super::CYCLE_ARMED.store(false, Ordering::SeqCst);
                        send(KeyEvt::CycleRelease);
                    }
                }
                true
            }
            WinTake::SwallowInjectTap => {
                // 单按 Win：把这对 Win↓/Win↑ 补回去，开始菜单/系统行为保持原样。
                let win_vk = WIN_TAKEN_VK.load(Ordering::SeqCst);
                let win_vk = if is_win_vk(win_vk) { win_vk } else { vk };
                WIN_TAKEN.store(false, Ordering::SeqCst);
                WIN_USED.store(false, Ordering::SeqCst);
                super::WIN_CYCLE_NAV.store(false, Ordering::SeqCst);
                clear_chord_cleanup();
                enqueue_win_injection(WinInjectJob::Tap {
                    vk: win_vk,
                    scan: WIN_TAKEN_SCAN.load(Ordering::SeqCst),
                    ext: WIN_TAKEN_EXT.load(Ordering::SeqCst),
                });
                true
            }
            WinTake::SwallowAsChord => {
                // 非 V 的 Win 组合：吞掉物理按键，由串行注入线程按顺序合成一份完整
                // `Win↓ + 按键↓ + 按键↑ + Win↑`。物理按键不再放行，彻底消除「按键先到、
                // Win↓ 后到」的竞态；用户按着 Win 连按多个组合也能逐个成立。
                let repeated = WIN_CONSUMED_KEYS[idx].swap(true, Ordering::SeqCst);
                WIN_USED.store(true, Ordering::SeqCst);
                if !repeated {
                    let win_vk = WIN_TAKEN_VK.load(Ordering::SeqCst);
                    enqueue_win_injection(WinInjectJob::Chord {
                        win_vk: if is_win_vk(win_vk) { win_vk } else { 0x5B },
                        win_scan: WIN_TAKEN_SCAN.load(Ordering::SeqCst),
                        win_ext: WIN_TAKEN_EXT.load(Ordering::SeqCst),
                        key_vk: vk,
                        key_scan: kb.scanCode,
                        key_ext: ext,
                    });
                }
                true
            }
            WinTake::SwallowAsHotkey => {
                // 这轮第一个 V：真正的 Win+V 动作。重复 V 且面板可见 = 轮选。
                WIN_CONSUMED_KEYS[idx].store(true, Ordering::SeqCst);
                WIN_USED.store(true, Ordering::SeqCst);
                let repeat = used;
                // 这一发 V 会呼出面板 → 本轮 Win 会话的方向键归面板导航（当场置位：
                // 逻辑线程可能还没把面板标成可见，紧随其后的 ↑/↓ 不能掉进 Win 贴靠）；
                // 这一发 V 是收起（面板已开）→ 不置位，交给 set_visible(false) 收尾。
                if !repeat {
                    super::WIN_CYCLE_NAV.store(!is_visible(), Ordering::SeqCst);
                }
                let win = true; // 走的是接管路径 ⇒ Win 名义上按着（物理态被吞，不可读）
                let ctrl = key_down(VK_CONTROL);
                crate::win_popup::append_debug_log(
                    "winv_debug.log",
                    &format!(
                        "down vk=V win={win} ctrl={ctrl} phys_win={} latch_win={} alt={} -> INTERCEPT",
                        key_down(VK_LWIN) || key_down(VK_RWIN),
                        WIN_HELD.load(Ordering::SeqCst),
                        key_down(VK_MENU) || ALT_HELD.load(Ordering::SeqCst),
                    ),
                );
                if super::winv_cycle_advance(repeat, is_visible()) {
                    super::CYCLE_ARMED.store(true, Ordering::SeqCst);
                    super::CYCLE_COMBO_MOD.store(crate::settings::MOD_WIN, Ordering::SeqCst);
                    send(KeyEvt::CycleNext);
                } else {
                    send(KeyEvt::WinV);
                }
                true
            }
        }
    }

    fn clear_win_consumed() {
        for k in super::WIN_CONSUMED_KEYS.iter() {
            k.store(false, Ordering::SeqCst);
        }
    }

    /// 串行 Win 注入任务：Tap = 单按 Win；Chord = Win+一个非 V 键的完整点按。
    /// 单线程 + 无界 channel 保证用户快速连按多个 Win 组合时注入顺序不乱。
    #[derive(Clone, Copy)]
    enum WinInjectJob {
        Tap {
            vk: u32,
            scan: u32,
            ext: bool,
        },
        Chord {
            win_vk: u32,
            win_scan: u32,
            win_ext: bool,
            key_vk: u32,
            key_scan: u32,
            key_ext: bool,
        },
    }

    static WIN_INJ_TX: std::sync::OnceLock<std::sync::mpsc::Sender<WinInjectJob>> =
        std::sync::OnceLock::new();

    fn enqueue_win_injection(job: WinInjectJob) {
        let tx = WIN_INJ_TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<WinInjectJob>();
            let _ = std::thread::Builder::new()
                .name("clipx-win-inject".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        send_win_injection(job);
                    }
                });
            tx
        });
        let _ = tx.send(job);
    }

    /// 独立线程做 SendInput：钩子回调里 SendInput/sleep 会卡整个系统键盘（`18924c5` 的教训）。
    fn send_win_injection(job: WinInjectJob) {
        use windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS;
        let ext_flag = |e: bool| -> KEYBD_EVENT_FLAGS {
            if e {
                KEYEVENTF_EXTENDEDKEY
            } else {
                KEYBD_EVENT_FLAGS(0)
            }
        };
        unsafe {
            match job {
                WinInjectJob::Tap { vk, scan, ext } => {
                    let x = ext_flag(ext);
                    let inputs = [
                        win_key(vk, scan, x),
                        win_key(vk, scan, KEYEVENTF_KEYUP | x),
                    ];
                    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                }
                WinInjectJob::Chord {
                    win_vk,
                    win_scan,
                    win_ext,
                    key_vk,
                    key_scan,
                    key_ext,
                } => {
                    let wx = ext_flag(win_ext);
                    let kx = ext_flag(key_ext);
                    // 一次 SendInput 投递整个顺序，系统输入队列严格按此顺序处理，
                    // 不存在物理键抢在 Win↓ 前面的窗口。
                    let inputs = [
                        win_key(win_vk, win_scan, wx),
                        win_key(key_vk, key_scan, kx),
                        win_key(key_vk, key_scan, KEYEVENTF_KEYUP | kx),
                        win_key(win_vk, win_scan, KEYEVENTF_KEYUP | wx),
                    ];
                    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                }
            }
        }
    }

    fn win_key(
        vk: u32,
        scan: u32,
        flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS,
    ) -> INPUT {
        let ki = KEYBDINPUT {
            wVk: VIRTUAL_KEY(vk as u16),
            wScan: scan as u16,
            dwFlags: flags,
            ..Default::default()
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        }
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

    fn handle_alt_down(vk: u32, _already: bool) -> bool {
        if vk != 0x12 && vk != 0xA4 && vk != 0xA5 {
            return false;
        }
        // 「上一次按下还没等到抬起」= 自动重复 / 系统补来的 keydown：吞掉但不再武装。
        //
        // 这里**不能**用「记账里 Alt 是否按着」判（旧写法）：记账可能被别处留下的
        // 幽灵位污染（注入 keydown 回弹、跨会话残留），一旦判成 already 就吞掉不武装，
        // 紧接着的 Alt↑ 没有 armed 位 → 不发 AltTap → 裸点 Alt 第一下没反应。
        // `ALT_ARMED` 只由本函数置位、只由 `handle_alt_up`/`clear_alt_tap_state` 清零，
        // 语义正好是「这一下之后还没见过抬起」。
        if ALT_ARMED.load(Ordering::SeqCst) {
            super::ring_push(
                super::RING_SWALLOW,
                vk,
                true,
                super::phys_mask() & crate::settings::MOD_ALT != 0,
                false,
            );
            super::ALT_TAKEN.store(true, Ordering::SeqCst);
            return true;
        }
        unsafe {
            if key_down(VK_CONTROL) || key_down(VK_LWIN) || key_down(VK_RWIN) {
                return false;
            }
        }
        ALT_ARMED.store(true, Ordering::SeqCst);
        ALT_COMBO.store(false, Ordering::SeqCst);
        super::ALT_TAKEN.store(true, Ordering::SeqCst);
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
        super::ring_push(
            super::RING_SWALLOW,
            vk,
            true,
            super::phys_mask() & crate::settings::MOD_ALT != 0,
            false,
        );
        if !combo {
            send(KeyEvt::AltTap);
        }
        true
    }

    /// 呼出修饰键断链的时限：覆盖「呼出后手指才松开」的正常节奏。
    ///
    /// 正常路径下这个标志只活到「呼出那一下修饰键抬起」；5s 只是兜底上限
    ///（钩子换链/丢 keyup 时别让它永远留着）。
    /// 别学 WPF 的 750ms：按住 Alt 读完列表再松手很常见，短窗口会让断链漏掉。
    const SUMMON_CHORD_CLEANUP_MS: u64 = 5_000;
    /// 断链注入事件的标记（`dwExtraInfo`）。用于区分「自己补的修饰键↑」和真实/
    /// 第三方注入的 keyup，避免自触发；用字符串常量便于日志里认。
    const CHORD_CLEANUP_MAGIC: usize = 0x434C_5058_414C_5431; // "CLPXALT1"

    /// 呼出热键带 Alt/Win 时武装断链（`arm_show_modifiers` 每次 show 都调）。
    pub fn arm_summon_chord_cleanup() {
        let mods = super::CLIP_MOD.load(Ordering::SeqCst);
        if mods & (crate::settings::MOD_ALT | crate::settings::MOD_WIN) == 0 {
            return;
        }
        SUMMON_CHORD_CLEANUP_UNTIL_MS.store(
            now_ms().saturating_add(SUMMON_CHORD_CLEANUP_MS),
            Ordering::SeqCst,
        );
    }

    fn chord_cleanup_pending() -> bool {
        let until = SUMMON_CHORD_CLEANUP_UNTIL_MS.load(Ordering::SeqCst);
        until != 0 && now_ms() <= until
    }

    fn clear_chord_cleanup() {
        SUMMON_CHORD_CLEANUP_UNTIL_MS.store(0, Ordering::SeqCst);
    }

    /// 这一次真实修饰键↑ 要不要走「断链」：呼出前的修饰键从没武装过单击语义。
    /// `ALT_ARMED` 只可能在面板可见期间被 `handle_alt_down` 置位（用户重新按下
    /// Alt 想开菜单），那种抬起必须交给 `handle_alt_up`，不能被断链抢走。
    ///
    /// 不能因为 `CLIP_HOTKEY_REGISTERED` 为真就跳过：隐藏态钩子仍是实际匹配并吞掉
    /// 呼出组合的那条路径（吞键后系统不会再发 WM_HOTKEY），而修饰键↓早已放行给宿主。
    /// 跳过断链会让宿主收到一次孤立 Alt↓/Alt↑ → 触发菜单、焦点丢失（2026-12-22 现场）。
pub(crate) fn chord_cleanup_should_fire(pending: bool, alt_armed: bool) -> bool {
    pending && !alt_armed
}

    /// 吞掉真实修饰键↑ 之后的收尾：合成 Ctrl↓/Ctrl↑ + 修饰键↑。
    ///
    /// 不在钩子回调里 `SendInput`：LL 钩子有 ~300ms 硬超时，超时会被系统静默摘钩
    /// （`18924c5` 的教训）。开独立线程，真实 keyup 已被吞，顺序可控。
    ///
    /// v0.16.4（2026-12-30「试几次就吞 Ctrl」）：注入前先看**用户手上是不是按着 Ctrl**。
    /// 旧实现无条件发 `Ctrl↓ Ctrl↑`，还在 12ms 后补一发尾巴 `Ctrl↑` —— 呼出后立刻
    /// 按 Ctrl+C / Ctrl+Tab 的正常节奏里，那一发会把系统 Ctrl 打成松开，应用只收到
    /// 孤立的字符。现在按着 Ctrl 就一个 Ctrl 事件都不发（`ChordPlan::ModifierUpOnly`
    /// / `Nothing`），宿主看到 Ctrl 仍是按下态，(Alt|Win)↑ 本来就不会弹菜单。
    fn inject_chord_cleanup(vk: u32, extended: bool, down_seq: u64) {
        let _ = std::thread::Builder::new()
            .name("clipx-alt-chord".into())
            .spawn(move || {
                fn key(
                    vk: u16,
                    flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS,
                ) -> INPUT {
                    let ki = KEYBDINPUT {
                        wVk: VIRTUAL_KEY(vk),
                        dwFlags: flags,
                        dwExtraInfo: CHORD_CLEANUP_MAGIC,
                        ..Default::default()
                    };
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 { ki },
                    }
                }
                /// 用户此刻是否真的按着 Ctrl（左右任一）。物理态是唯一可信的判据：
                /// 记账可能被我们自己的注入 evento 抹过，不能用来决定要不要注入。
                fn phys_ctrl_down() -> bool {
                    unsafe {
                        (GetAsyncKeyState(0x11) as u16) & 0x8000 != 0
                            || (GetAsyncKeyState(0xA2) as u16) & 0x8000 != 0
                            || (GetAsyncKeyState(0xA3) as u16) & 0x8000 != 0
                    }
                }
                use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_EXTENDEDKEY;
                let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { Default::default() };
                // 真实 keyup 已被吞掉，这里只需保证「Ctrl 在一对修饰键事件之间」。
                std::thread::sleep(std::time::Duration::from_millis(2));
                let up_flags = windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP | ext;
                // 用户可能已经**重新按下**同一个修饰键（连点 Alt+` 的常见节奏）。
                // 判据必须是「吞掉之后有没有新的真实 keydown」，不能读物理态：
                // 钩子回调发生在系统更新键态之前，被吞掉的 keyup 会让物理态一直是 down。
                let pressed_again = super::MOD_DOWN_SEQ.load(Ordering::SeqCst) != down_seq;
                let ctrl_phys = phys_ctrl_down();
                let plan = crate::modifier::chord_plan(ctrl_phys, pressed_again);
                let (send_ctrl_pair, send_mod_up) = crate::modifier::chord_actions(plan);
                let mut buf: Vec<INPUT> = Vec::with_capacity(3);
                // 只有「系统需要看到一对 Ctrl」时才发 —— 用户按着就不发（见函数注释）。
                if send_ctrl_pair {
                    buf.push(key(0x11, Default::default()));
                    buf.push(key(
                        0x11,
                        windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP,
                    ));
                }
                if send_mod_up {
                    buf.push(key(vk as u16, up_flags));
                }
                crate::win_popup::append_debug_log(
                    "hotkey_debug.log",
                    &format!(
                        "chord cleanup vk=0x{vk:X} ctrl_phys={ctrl_phys} re_pressed={pressed_again} plan={plan:?} n={}",
                        buf.len()
                    ),
                );
                if !buf.is_empty() {
                    unsafe {
                        let _ = SendInput(&buf, std::mem::size_of::<INPUT>() as i32);
                    }
                }
                // 尾巴再补一发 Ctrl↑：注入的按键偶尔会被第三方钩子/键盘软件吃掉一发，
                // 结果就是用户看到「Ctrl 卡住、Ctrl+A 不生效」（2026-12-14 现场）。
                // 但**只在本次真的发过 Ctrl↑、且用户此刻没按着 Ctrl** 时才补：
                // 用户按着 Ctrl 时补这一发，正是「吞掉用户 Ctrl」的直接原因。
                if !send_ctrl_pair {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(12));
                if !crate::modifier::chord_tail_allowed(true, phys_ctrl_down()) {
                    crate::win_popup::append_debug_log(
                        "hotkey_debug.log",
                        "chord cleanup tail skipped (ctrl held by user)",
                    );
                    return;
                }
                let tail = [key(
                    0x11,
                    windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP,
                )];
                unsafe {
                    let _ = SendInput(&tail, std::mem::size_of::<INPUT>() as i32);
                }
            });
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
        /// Win 的扩展位按左右分：0x5C 是右 Win（EXT），0x5B 是左 Win（无 EXT）。
        /// 统一带/不带 EXT 都会让另一只在系统里停在按下态。
        fn release_win() {
            let ups: Vec<INPUT> = [0x5Bu16, 0x5C]
                .iter()
                .copied()
                .filter(|&vk| phys_down(vk))
                .map(|vk| keyup(vk, vk == 0x5C))
                .collect();
            if ups.is_empty() {
                return;
            }
            unsafe {
                let _ = SendInput(&ups, std::mem::size_of::<INPUT>() as i32);
            }
        }
        let shell_fg = crate::win_popup::is_shell_foreground();
        // Ctrl：物理按着、记账松开 → **补记账**，永不注入 Ctrl↑（v0.16.4）。
        // 旧实现在这里发 `HealAction::InjectUp`：一旦记账被断链注入抹过，
        // 物理按着的就是用户真实按着的 Ctrl，补一发抬起等于替用户松手，
        // 后续 Ctrl+C / Ctrl+Tab 全变成孤立字符（2026-12-30「试几次就吞 Ctrl」）。
        let ctrl_phys = phys_down(0x11) || phys_down(0xA2) || phys_down(0xA3);
        if crate::modifier::ctrl_heal(ctrl_phys, super::CTRL_HELD.load(Ordering::SeqCst))
            == crate::modifier::CtrlHeal::LatchOn
        {
            super::CTRL_HELD.store(true, Ordering::SeqCst);
            super::ring_push(super::RING_LATCH_CLEAR, 0x11, true, ctrl_phys, false);
        }
        // Alt：**接管期间整体跳过**，理由同 Win（见下方注释）：Alt↓ 被
        // `rung_alt_down` 吞掉时物理态报 up，heal 会以为「记账说按下、系统说抬起」
        // → 清掉 ALT_HELD。那之后 `` ` `` 就匹配不到 Alt+`，字符直接进搜索框；
        // 裸点 Alt 也武装不起来（第一次不出菜单）。接管状态由 `handle_alt_up` 收尾。
        if !super::alt_taken() {
            let alt_phys = phys_down(0x12) || phys_down(0xA4) || phys_down(0xA5);
            match crate::modifier::heal_action(alt_phys, super::ALT_HELD.load(Ordering::SeqCst), true)
            {
                crate::modifier::HealAction::InjectUp => release(&[0x12, 0xA4, 0xA5], false),
                crate::modifier::HealAction::ClearLatch => {
                    super::ALT_HELD.store(false, Ordering::SeqCst);
                    super::ring_push(
                        super::RING_LATCH_CLEAR,
                        0x12,
                        true,
                        alt_phys,
                        false,
                    );
                }
                crate::modifier::HealAction::None => {}
            }
        }
        // Win：Shell 前台不注入（会切开始菜单）；记账位方向照清。
        //
        // 接管期间（`WIN_TAKEN`，真实 Win↓ 被我们吞掉）这里**必须整体跳过**：
        // 物理态读不到按下的 Win，heal 会以为「记账说按下、系统说抬起」→ 清掉
        // `WIN_HELD`（于是 Win 按住的手势失效），甚至注入一发 Win↑ —— 那正是
        // 「松 Win 弹开始菜单」的老病根。接管状态由 `intercept_win_v` 自己收尾。
        if !super::win_taken() {
            let win_phys = phys_down(0x5B) || phys_down(0x5C);
            match crate::modifier::heal_action(
                win_phys,
                super::WIN_HELD.load(Ordering::SeqCst),
                !shell_fg,
            ) {
                crate::modifier::HealAction::InjectUp => release_win(),
                crate::modifier::HealAction::ClearLatch => {
                    super::WIN_HELD.store(false, Ordering::SeqCst);
                }
                crate::modifier::HealAction::None => {}
            }
        }
        // Shift：物理按下 + 记账松开 → 注入 keyup（否则字符翻译全变大写、
        // Enter 被 ShiftEnter 抢走）；反向 → 清位 + CLICK_OK 复位。
        let shift_phys = phys_down(0x10) || phys_down(0xA0) || phys_down(0xA1);
        match crate::modifier::heal_action(
            shift_phys,
            super::SHIFT_HELD.load(Ordering::SeqCst),
            true,
        ) {
            crate::modifier::HealAction::InjectUp => release(&[0x10, 0xA0, 0xA1], false),
            crate::modifier::HealAction::ClearLatch => {
                super::SHIFT_HELD.store(false, Ordering::SeqCst);
                super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
            }
            crate::modifier::HealAction::None => {}
        }
        // 按键穿透闩锁同步收敛到物理态（启用穿透时卡位会静默漏键给前台应用）。
        for vk in [0x11u32, 0x12, 0x10, 0x5B] {
            update_pt_latch(vk, false);
        }
    }

    /// 呼出后、钩子 reinstall 之后调用。
    ///
    /// **只做两件事**：清掉单击/组合的武装位、收敛穿透闩锁。**不再动修饰键记账**。
    ///
    /// 历史（别改回去）：这里原先会「清空四个记账位 + 武装忽略窗口」，用来治
    /// 「reinstall 的无钩间隙里丢了 keyup，系统态和记账同时卡在 down」。代价是
    /// 记账一清，面板可见期间按住 Alt 的第二次判定就只剩物理态，而可见期间
    /// Alt↓ 又被我们自己吞掉（系统读成 up）—— 两边都说「没按着」：
    /// 轮选退化成 Toggle（面板一开一关）、`` ` `` 被翻译成字符塞进搜索框。
    /// 丢 keyup 的正确兜底是 `heal_stuck_modifiers`（物理抬起 + 记账按着 →
    /// 清记账），不需要在 show 路径上无差别清空。
    pub fn release_hotkey_modifiers() {
        clear_alt_tap_state();
        super::CTRL_CLICK_OK.store(true, Ordering::SeqCst);
        super::SHIFT_CLICK_OK.store(true, Ordering::SeqCst);
        for vk in [0x11u32, 0x12, 0x10, 0x5B] {
            update_pt_latch(vk, false);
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

    /// 是否属于「文本输入」按键：字母/数字/标点/小键盘/空格/退格，或输入法组字
    /// 期间的 `VK_PROCESSKEY`。
    ///
    /// **故意不调用 `ToUnicodeEx`**：键盘钩子回调里多次查询字符翻译会在死键/输入法
    /// 布局上改写翻译状态，也可能和 IME 抢状态；这里只按虚拟键码分类，不吞键。
    unsafe fn text_activity_handle(kb: &KBDLLHOOKSTRUCT) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        if kb.flags & LLKHF_INJECTED != KBDLLHOOKSTRUCT_FLAGS(0) {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        {
            let mut pid = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == std::process::id() {
                return false;
            }
        }
        if ctrl_or_alt_or_win_down() || is_modifier_vk(kb.vkCode) {
            return false;
        }
        let vk = kb.vkCode;
        matches!(
            vk,
            // 空格 / 退格 / 输入法组字键（WM_KEYDOWN 里的 VK_PROCESSKEY）
            0x08 | 0x20 | 0xE5
            // 数字、字母
            | 0x30..=0x39 | 0x41..=0x5A
            // 小键盘运算符/数字
            | 0x60..=0x6F
            // 符号键：; = , - . / ` [ \ ] '
            | 0xBA..=0xC0 | 0xDB..=0xDF
            // 非 US 布局的 OEM 键
            | 0xE2
        )
    }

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
            if QF_ACTIVE.load(Ordering::SeqCst) {
                if kb.vkCode == VK_ESCAPE.0 as u32 {
                    send(KeyEvt::QfEnd);
                    return true;
                }
                return false;
            }
            // 刚从空格预览收回的按键：前台切换可能还没落地，用预览所属 Explorer 窗口直接起快查。
            let frame = SPACE_LAST_FRAME.load(Ordering::SeqCst);
            let ts = SPACE_LAST_FRAME_MS.load(Ordering::SeqCst);
            if frame != 0 && now_ms().saturating_sub(ts) < 800 {
                let target = HWND(frame as *mut std::ffi::c_void);
                if windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(target)).as_bool() {
                    return qf_try_start(target, kb);
                }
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

    /// 修饰键物理按下态 → `settings::MOD_*` 掩码。
    ///
    /// 左右键都要查（0xA4/0xA5 是左右 Alt，0x5B/0x5C 是左右 Win）：
    /// `GetAsyncKeyState` 对通配码（0x12/0x5B）在部分键盘布局/注入场景下不更新，
    /// 只查通配码会把「右 Alt 按着」读成没按。
    pub fn phys_mask() -> u32 {
        use crate::settings::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
        let mut m = 0u32;
        unsafe {
            if key_down(VK_CONTROL)
                || (GetAsyncKeyState(0xA2) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA3) as u16) & 0x8000 != 0
            {
                m |= MOD_CONTROL;
            }
            if key_down(VK_MENU)
                || (GetAsyncKeyState(0xA4) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA5) as u16) & 0x8000 != 0
            {
                m |= MOD_ALT;
            }
            if key_down(VK_SHIFT)
                || (GetAsyncKeyState(0xA0) as u16) & 0x8000 != 0
                || (GetAsyncKeyState(0xA1) as u16) & 0x8000 != 0
            {
                m |= MOD_SHIFT;
            }
            if key_down(VK_LWIN) || key_down(VK_RWIN) {
                m |= MOD_WIN;
            }
        }
        m
    }

    unsafe fn key_down(vk: VIRTUAL_KEY) -> bool {
        (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0
    }

    fn shift_down() -> bool {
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

    /// 此刻是否按着 Ctrl 或 Win（物理态与自记账取并集，左右分键都算）。
    ///
    /// 只给「未绑定组合键放行」用：面板可见时用户按 Ctrl+Shift+S 这类系统/第三方
    /// 全局快捷键，若我们把字母键吞掉，前台只收到 Ctrl（2026-12-30「吞 Ctrl」）。
    /// 吞键会让 `GetAsyncKeyState` 失真，所以物理读数必须并上 `note_modifier` 的记账。
    fn ctrl_or_win_down() -> bool {
        unsafe {
            let mut bits = 0u32;
            for vk in [VK_CONTROL.0 as i32, 0xA2, 0xA3] {
                if (GetAsyncKeyState(vk) as u16) & 0x8000 != 0 {
                    bits |= crate::settings::MOD_CONTROL;
                    break;
                }
            }
            for vk in [VK_LWIN.0 as i32, VK_RWIN.0 as i32] {
                if (GetAsyncKeyState(vk) as u16) & 0x8000 != 0 {
                    bits |= crate::settings::MOD_WIN;
                    break;
                }
            }
            if super::CTRL_HELD.load(Ordering::SeqCst) {
                bits |= crate::settings::MOD_CONTROL;
            }
            if super::WIN_HELD.load(Ordering::SeqCst) {
                bits |= crate::settings::MOD_WIN;
            }
            bits != 0
        }
    }

    fn ctrl_or_alt_or_win_down() -> bool {
        unsafe {
            // 吞键会让 GetAsyncKeyState 失真，补自记账位（Alt/Win 尤甚）。
            // 记账只由真实 keydown/keyup 写，与 `hotkey_modifiers()` 同口径。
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
            super::modifier_blocks_typing(phys, latch)
        }
    }

    /// 当前修饰键状态（WPF RegisterHotKey 原值；CapsLock 读物理按下）。
    /// 与自记账位取并集：面板可见时 Alt 的 keydown 被吞会让物理状态读不到。
    pub fn current_modifiers() -> u32 {
        unsafe {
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
            let mut m = super::masked_mods(phys, latch);
            if (GetAsyncKeyState(0x14 as i32) as u16) & 0x8000 != 0 {
                m |= crate::settings::MOD_CAPS;
            }
            m
        }
    }

    /// 热键匹配用的修饰键：物理态 ∪ 自记账位（吞掉的 keydown 由记账补上）。
    /// **与 `ctrl_or_alt_or_win_down()` 同一口径**，不许再加第三个真相。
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
            // 接管期间真实 Win↓ 被吞了，`key_down(VK_LWIN)` 读不到 → 补上 `win_taken()`，
            // 否则「Win 按着」在面板路由/轮选判定里会突然变假。
            if key_down(VK_LWIN)
                || key_down(VK_RWIN)
                || super::WIN_HELD.load(Ordering::SeqCst)
                || super::win_taken()
            {
                m |= MOD_WIN;
            }
            m
        }
    }

    /// 面板键路由用的「面板功能键是否按着」——**不是**手势判定，二者问题不同：
    /// 这里要按单键语义走（呼出后 Alt 还按着时，箭头/回车仍是面板导航）
    /// 靠的是 `keymap` 里的绑定顺序，判定本身与笔记账一致即可。
    /// 手势判定只允许 `super::summon_modifier_held`。
    fn panel_down() -> bool {
        let vk = crate::policy::panel_vk();
        if vk == 0x14 {
            // CapsLock 没有「按着」语义，只看物理态。
            return unsafe { (GetAsyncKeyState(0x14 as i32) as u16) & 0x8000 != 0 };
        }
        let bit = match super::mod_bit_for_vk(vk) {
            0 => crate::settings::MOD_CONTROL,
            b => b,
        };
        super::masked_mods(super::phys_mask(), super::latch_mask()) & bit != 0
    }

    /// 返回 None = 不拦截（修饰键本身 / 修饰键组合 / 不支持的键）。
    /// 上一次记录过的「无绑定组合」，用于去重（见 [`note_unhandled_combo`]）。
static LAST_UNHANDLED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 记一条「带修饰键但没有绑定」的组合。
///
/// 为什么需要它：面板可见时这类键**会被吞掉**（不能漏给前台，否则字打进别人窗口），
/// 于是用户感知就是「按了没反应」，而日志里一片空白——没法定位到底按了什么。
/// 去重后每个组合一生只写一行，不会把钩子拖进磁盘 IO（LL 钩子有 ~300ms 硬超时）。
fn note_unhandled_combo(mods: u32, vk: u32) {
    // 修饰键自己的按下/抬起必然落在这里（记账先于路由更新，看起来就是「Alt+Alt」），
    // 它们是放行的、不是被吞的，记进来只会把真正的信号淹掉。
    if matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
        return;
    }
    let key = ((mods & 0xFFFF) << 16) | (vk & 0xFFFF);
    if LAST_UNHANDLED.swap(key, Ordering::Relaxed) == key {
        return;
    }
    crate::win_popup::append_debug_log(
        "mode_debug.log",
        &format!("unhandled-combo mods=0x{mods:X} vk=0x{vk:X}（无绑定 → 面板可见时被吞）"),
    );
}

fn translate(vk: u32, scan: u32) -> Option<KeyEvt> {
        // 绑定表在 `keymap.rs`：顺序即优先级，纯函数可单测。
        // 这里只做三件事：拼快照、落地呼出热键的副作用、跑尾巴（导航键/字符翻译）。
        let mods = hotkey_modifiers();
        // CapsLock 物理按下会进修饰键快照，RegisterHotKey 不认它，匹配时去掉：
        // 两条口径各试一次，抹掉 CapsLock 的那次作为兜底。
        let mods_hot = mods & !crate::settings::MOD_CAPS;
        let keys = crate::keymap::Keys {
            clip: crate::settings::Hotkey::new(
                super::CLIP_MOD.load(Ordering::SeqCst),
                super::CLIP_VK.load(Ordering::SeqCst),
            ),
            file_jump: crate::settings::Hotkey::new(
                super::FJ_MOD.load(Ordering::SeqCst),
                super::FJ_VK.load(Ordering::SeqCst),
            ),
            batch: crate::settings::Hotkey::new(
                super::BATCH_MOD.load(Ordering::SeqCst),
                super::BATCH_VK.load(Ordering::SeqCst),
            ),
            vault: crate::settings::Hotkey::new(
                super::VAULT_MOD.load(Ordering::SeqCst),
                super::VAULT_VK.load(Ordering::SeqCst),
            ),
            page_up: crate::settings::Hotkey::new(
                super::PAGE_UP_MOD.load(Ordering::SeqCst),
                super::PAGE_UP_VK.load(Ordering::SeqCst),
            ),
            page_down: crate::settings::Hotkey::new(
                super::PAGE_DN_MOD.load(Ordering::SeqCst),
                super::PAGE_DN_VK.load(Ordering::SeqCst),
            ),
        };
        let flags = crate::keymap::Flags {
            vault_enabled: super::VAULT_ENABLED.load(Ordering::SeqCst),
            alt_only: alt_only_down(),
            ctrl_only: ctrl_only_down(),
            shift: shift_down(),
            shift_only: shift_down() && !ctrl_or_alt_or_win_down(),
            panel_down: panel_down(),
            // 搜索框真的在吃键：不是文件跳转面板、不是条目/短语编辑浮层。
            //（密码库对话框在调用方就分流了，到不了这里。）
            input_active: !FJ_PICKER.load(Ordering::SeqCst) && super::edit_mode() == 0,
            // R2 延伸：呼出功能键（Alt+`/Ctrl+` 的修饰键、Win+V 的 Win）还按着
            // → ↑/↓ 上下选择、←/→ 左右翻页（结果必吞键，绝不漏给系统/前台）。
            summon_mod_held: super::cycle_nav_mod_held(),
        };
        let mut decision = crate::keymap::route(&keys, mods, vk, &flags);
        if matches!(decision, crate::keymap::Decision::Fallback) && mods_hot != mods {
            decision = crate::keymap::route(&keys, mods_hot, vk, &flags);
        }
        match decision {
            crate::keymap::Decision::Summon => {
                super::CLIPVK_TRACE.fetch_or(1 << 16, Ordering::SeqCst);
                // 连打轮选（issue #5）：修饰键自上次热键按下/呼出后没松过 →
                // 重复热键 = 选中下一条（不隐藏）；松开过 → 沿用老语义 Toggle（隐藏）。
                // 无修饰热键没有可松的键，一律走 Toggle（见 clip_combo_broken 注释）。
                let held = crate::gesture::hotkey_press(
                    super::CLIP_MOD.load(Ordering::SeqCst) != 0,
                    super::CYCLE_MOD_RELEASED.load(Ordering::SeqCst),
                ) == crate::gesture::Press::Cycle;
                // 本次按下即消费（下一次之前松没松开，由 keyup 记账决定）。
                super::CYCLE_MOD_RELEASED.store(false, Ordering::SeqCst);
                if held {
                    super::CLIPVK_TRACE.fetch_or(1 << 17, Ordering::SeqCst);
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
            crate::keymap::Decision::Emit(evt) | crate::keymap::Decision::EmitPass(evt) => {
                // 按住功能键 + 方向键（R2 延伸）：导航即「本轮轮选过」——
                // 武装松手粘贴（R3），松开功能键（Alt/Ctrl 断链或 Win↑）即粘贴当前条。
                if matches!(evt, KeyEvt::CycleStep(_) | KeyEvt::CyclePage(_)) {
                    super::note_cycle_nav_armed();
                }
                Some(evt)
            }
            crate::keymap::Decision::Fallback => {
                // 带 Ctrl/Alt/Win 又没有绑定：不认（调用方决定吞不吞）。
                if ctrl_or_alt_or_win_down() {
                    note_unhandled_combo(mods, vk);
                    return None;
                }
                // 诊断：这一下要变成字符了。`` ` `` 出现在这里就说明 Alt 判定丢了。
                super::ring_push(
                    super::RING_FALLBACK,
                    vk,
                    super::ALT_HELD.load(Ordering::SeqCst),
                    super::phys_mask() & crate::settings::MOD_ALT != 0,
                    false,
                );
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
        }
    }

    fn ctrl_only_down() -> bool {
        unsafe {
            let ctrl = key_down(VK_CONTROL);
            let alt = key_down(VK_MENU);
            let win = key_down(VK_LWIN) || key_down(VK_RWIN);
            ctrl && !alt && !win
        }
    }

    /// 裸 Alt（Alt 按着，Ctrl/Shift/Win 全松）：VaultField 与 AltTap 的前置判定。
    fn alt_only_down() -> bool {
        unsafe {
            key_down(VK_MENU)
                && !key_down(VK_CONTROL)
                && !key_down(VK_SHIFT)
                && !(key_down(VK_LWIN) || key_down(VK_RWIN))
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
            let _g = crate::keyboard_hook::GLOBAL_SESSION_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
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

        /// 呼出 Alt 断链只处理「呼出时按着的那个 Alt」。
        ///
        /// 可见期间用户重新按下 Alt（`handle_alt_down` 置 `ALT_ARMED`）是明确的
        /// 「单击 Alt 开菜单」，抬起必须交给 `handle_alt_up`，不能被断链吞掉改发 Ctrl；
        /// 标志过期（没在 750ms 内松手）也不能再吞，否则之后每次 Alt 都会被断链。
        #[test]
        fn chord_cleanup_only_fires_for_summon_modifier() {
            assert!(chord_cleanup_should_fire(true, false));
            assert!(!chord_cleanup_should_fire(true, true));
            assert!(!chord_cleanup_should_fire(false, false));
            // 回归（2026-12-22）：RegisterHotKey 注册成功也不能跳过断链。
            // 隐藏态钩子仍会吞掉呼出组合，宿主只收到孤立的 Alt↓/Alt↑ → 失焦。
            super::super::set_clip_hotkey_registered(true);
            assert!(chord_cleanup_should_fire(true, false));
            super::super::set_clip_hotkey_registered(false);
        }
    }
}

#[cfg(windows)]
pub use platform::{
    clear_alt_tap_state, current_modifiers, heal_stuck_modifiers, install, release_hotkey_modifiers,
    uninstall,
};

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

#[cfg(target_os = "macos")]
pub use mac::{
    clear_alt_tap_state, current_modifiers, heal_stuck_modifiers, install, release_hotkey_modifiers,
    uninstall,
};

#[cfg(all(not(windows), not(target_os = "macos")))]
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

#[cfg(all(not(windows), not(target_os = "macos")))]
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
    fn queue_gesture_has_a_single_entry_point() {
        // 手势判定的真值表在 `modifier::tests`（那边是纯函数，逐条锁）。
        // 这里只锁「只有一个入口」：逻辑层与 GPUI 都不许自己拼条件 —— 历史上
        // 就是 `ALT_CLICK_OK` 那类补丁位把同一件事判成两半。
        //
        // 注意别写成 `row_click_enqueues() == summon_modifier_held()`：两者都读
        // 全局原子，全套并发跑时别的测试会改会话态，这条断言会随机挂（单跑通、
        // 全跑挂）。所以这里读源码，确定性。
        let popup = include_str!("gpui_popup.rs");
        assert!(
            popup.matches("crate::keyboard_hook::row_click_enqueues()").count() >= 2,
            "主列表与队列列表都必须走同一个入口"
        );
        for (name, src) in [
            ("logic.rs", include_str!("logic.rs")),
            ("gpui_popup.rs", popup),
            ("mouse_hook.rs", include_str!("mouse_hook.rs")),
        ] {
            assert!(!src.contains("held_any("), "{name} 不许自己判修饰键状态");
            assert!(
                !src.contains("fn row_click_enqueues"),
                "{name} 不许另立手势入口"
            );
        }
    }

    #[test]
    fn cycle_decision_is_not_second_guessed_by_held_in_logic() {
        // R2 的唯一裁决在钩子 `translate` 的 `gesture::hotkey_press`
        // （输入是「自上次热键后松没松开」的历史位 CYCLE_MOD_RELEASED）。
        // logic 层不许再用「功能键此刻按着」把 Toggle 升级成轮选：
        // 完全松开后的一次新按压里 Alt 也按着，那会把 R1 的收起误判成
        // 轮选 + 松手粘贴（2026-12-15 现场，分支删了又被加回过一次）。
        let logic = include_str!("logic.rs");
        assert!(
            !logic.contains("toggle-as-cycle"),
            "logic 不得保留「可见 + held 就把 Toggle 升级为 cycle」的第二套判定"
        );
        assert!(
            !logic.contains("arm_cycle_from_hotkey"),
            "WM 兜底武装已移除：可见时 WM_HOTKEY 在 main.rs 被吞，轮选只走 CycleNext"
        );
        // 按住不松的连打主路径必须仍在：钩子发 CycleNext，logic 推进选中。
        assert!(
            logic.contains("KeyEvt::CycleNext => cycle_advance"),
            "CycleNext 必须接到 cycle_advance（R2 连打轮选）"
        );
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

    const WIN_L: u32 = 0x5B;
    const V: u32 = 0x56;

    #[test]
    fn win_take_only_starts_on_real_win_down() {
        // 没在接管：Win↓ 才开启接管，别的键一律放行。
        assert_eq!(win_take_action(WIN_L, true, false, false, false, false), WinTake::Swallow);
        assert_eq!(win_take_action(V, true, false, false, false, false), WinTake::Pass);
        assert_eq!(win_take_action(0x45, true, false, false, false, false), WinTake::Pass);
        // Win↑ 没接管过 → 放行（正常 Win 抬起不该被我们碰）。
        assert_eq!(win_take_action(WIN_L, false, true, false, false, false), WinTake::Pass);
    }

    #[test]
    fn win_v_then_release_swallows_everything() {
        // 接管 + 用过 V：Win↑ 吞掉、**不注入**（不弹开始菜单），V 的 up 也吞。
        assert_eq!(win_take_action(V, true, false, true, false, false), WinTake::SwallowAsHotkey);
        assert_eq!(win_take_action(V, false, true, true, true, false), WinTake::Swallow);
        assert_eq!(win_take_action(WIN_L, false, true, true, true, false), WinTake::Swallow);
    }

    #[test]
    fn every_v_down_reaches_the_hotkey_handler() {
        // 连点轮选：第二次、第三次 V 的按下**也必须**进热键处理（`used` 只改语义，
        // 不改「要不要处理」）。写成「用过了就只吞」会让轮选静默失效。
        assert_eq!(win_take_action(V, true, false, true, true, false), WinTake::SwallowAsHotkey);
        assert_eq!(win_take_action(V, true, false, true, true, false), WinTake::SwallowAsHotkey);
        // 只有 V 的抬起是纯吞。
        assert_eq!(win_take_action(V, false, true, true, true, false), WinTake::Swallow);
    }

    #[test]
    fn plain_win_tap_is_handed_back() {
        // 接管但没用过 V = 单按 Win：补一对 Win↓/Win↑，开始菜单照常。
        assert_eq!(win_take_action(WIN_L, false, true, true, false, false), WinTake::SwallowInjectTap);
        // 按住不放的自动重复：继续吞，不重复注入。
        assert_eq!(win_take_action(WIN_L, true, false, true, false, false), WinTake::Swallow);
    }

    #[test]
    fn win_plus_other_key_swallows_as_full_chord() {
        // Win+E / Win+Tab / Win+L：物理键必须吞掉并交给串行注入线程合成完整组合，
        // 不能再放行物理键与异步 Win↓ 抢时序（Win+E/Win+I 全部失效的根因）。
        assert_eq!(
            win_take_action(0x45, true, false, true, false, false),
            WinTake::SwallowAsChord
        );
        assert_eq!(
            win_take_action(0x09, true, false, true, true, false),
            WinTake::SwallowAsChord
        );
        // 已被吞过 down 的键，抬起成对吞掉；即使窗口状态已 used 也不放行。
        assert_eq!(
            win_take_action(0x45, false, true, true, true, false),
            WinTake::Swallow
        );
        // Shift/Ctrl/Alt 不参与组合重放，必须原样放行让系统自己组 Win+Shift+S 等。
        for vk in [0x10u32, 0x11, 0x12, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
            assert!(win_takeover_passthrough_modifier(vk), "vk=0x{vk:X}");
        }
        assert!(!win_takeover_passthrough_modifier(0x45));
        assert!(!win_takeover_passthrough_modifier(WIN_L));
    }

    #[test]
    fn stale_takeover_never_traps_the_win_key() {
        // 钩子漏掉 Win↑（接管过期）：再按 Win 重新接管，不会把 Win 键永久吞掉。
        assert_eq!(win_take_action(WIN_L, true, false, true, true, true), WinTake::Swallow);
        // 过期期间的其它键也不该被我们吞。
        assert_eq!(win_take_action(0x45, true, false, true, true, true), WinTake::Pass);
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
        // Ctrl+Shift+V：整队粘贴快捷键，不武装单次 Ctrl+V 出队。
        assert!(!paste_advance_arms(0x56, true, false, true));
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
    fn hidden_ctrl_shift_v_requires_active_queue_watch() {
        assert!(hidden_global_event_allowed(&KeyEvt::Toggle, false));
        assert!(!hidden_global_event_allowed(
            &KeyEvt::PasteQueueAll,
            false
        ));
        assert!(hidden_global_event_allowed(&KeyEvt::PasteQueueAll, true));
        assert!(!hidden_global_event_allowed(&KeyEvt::Enter, true));
    }

    #[test]
    fn click_ctrl_ignores_held_key_until_release_after_arm() {
        let _g = GLOBAL_SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    fn show_keeps_modifier_latch_so_held_alt_still_counts() {
        use crate::settings::MOD_ALT;
        let _g = GLOBAL_SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = CLIP_MOD.swap(MOD_ALT, Ordering::SeqCst);
        set_visible(false);
        // 按住 Alt 呼出：Alt↓ 已经记进账，show 不许把它抹掉。
        note_modifier(0x12, true, false);
        assert!(ALT_HELD.load(Ordering::SeqCst));
        arm_show_modifiers();
        assert!(
            ALT_HELD.load(Ordering::SeqCst),
            "show 清掉记账 → 面板可见期间只有物理态可查，而这一发 Alt↓ 被我们自己吞了，\
             两边都说没按着：轮选退化、` 漏进搜索框（2026-12-15 现场）"
        );
        // 真实抬起才清。
        note_modifier(0x12, false, false);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        set_visible(false);
        CLIP_MOD.store(prev, Ordering::SeqCst);
    }

    #[test]
    fn injected_alt_up_still_clears_latch_without_relatch() {
        use crate::settings::MOD_ALT;
        let _g = GLOBAL_SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = CLIP_MOD.swap(MOD_ALT, Ordering::SeqCst);
        ALT_HELD.store(false, Ordering::SeqCst);
        note_modifier(0x12, true, false);
        assert!(ALT_HELD.load(Ordering::SeqCst));
        // 合成抬起也算抬起（没有任何「忽略窗口」需要保护了）。
        note_modifier(0x12, false, true);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        // 之后的真实 keydown 正常记账，不会被卡掉。
        note_modifier(0x12, true, false);
        assert!(ALT_HELD.load(Ordering::SeqCst));
        note_modifier(0x12, false, false);
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        CLIP_MOD.store(prev, Ordering::SeqCst);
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
    fn visible_backtick_repeat_is_cycle_not_swallowed() {
        // 还没显示：自动重复丢掉，避免 Toggle 连发把刚打开的窗口关掉。
        assert!(summon_repeat_should_swallow(false, true, true));
        assert!(!summon_repeat_should_swallow(false, false, true));
        // 已经显示：按住 Alt 再按呼出键必须送到 translate，走 CycleNext。
        assert!(!summon_repeat_should_swallow(true, true, true));
        assert!(!summon_repeat_should_swallow(true, true, false));
    }

    #[test]
    fn hide_drops_latches_for_next_session() {
        use crate::settings::MOD_ALT;
        let _g = GLOBAL_SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = CLIP_MOD.swap(MOD_ALT, Ordering::SeqCst);
        set_visible(true);
        ALT_HELD.store(true, Ordering::SeqCst);
        // 隐藏 = 会话结束：丢 keyup 的兜底在这里清账，下次呼出从零起算。
        set_visible(false);
        assert!(!is_visible());
        assert!(!ALT_HELD.load(Ordering::SeqCst));
        CLIP_MOD.store(prev, Ordering::SeqCst);
    }
}