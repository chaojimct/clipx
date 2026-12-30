//! 逻辑线程：唯一持有弹窗状态（查询/过滤/列表/选中项/预览/可见性），
//! 所有输入源（键盘钩子/鼠标钩子/热键/托盘/处理器/OCR）经 AppEvt 汇入此线程，
//! UI 更新统一经 invoke_from_event_loop 回主线程（channel 模式，全平台约定）。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use clipboard_rs::{Clipboard, ClipboardContext};
use clipx_core::pinyin::{
    canonical_query_variants, pinyin_hit_span, pinyin_hit_spans, text_matches_query_cached,
    to_pinyin_blob,
};
use clipx_host::model::ItemId;
use clipx_vault::{Vault, VaultItem};
use zeroize::Zeroizing;
use clipx_core::{now_ms, time::time_ago, ClipboardGate, EntryKind, EntryMeta, NewEntry};
use clipx_store::{InsertOutcome, Store};

use crate::keyboard_hook::{self, KeyEvt};
use crate::plugin::AppPlugin;
use crate::settings::{QuickPaste, Settings};
#[cfg(windows)]
use crate::mouse_hook;
use crate::{paste, win_popup};

/// 旧内嵌预览宽度；现已改为独立浮层 PREVIEW_FLOAT_W，保留常量以免外部脚本/注释失联。
#[allow(dead_code)]
const PREVIEW_W: f32 = 440.0;
const WIN_MIN_H: f32 = 200.0;
const HEADER_H: f32 = 44.0;
const SEARCH_H: f32 = 40.0;
/// 底栏实际渲染高度。GPUI 弹窗的 footer 直接用这个常量（`px(FOOTER_H)`），
/// 窗口高度公式也用它——以前渲染写 40、公式写 36，两处各一份，页码可见行数
/// 又按 `win_h - 44 - 40` 自己反推，于是数字漂 4px。
pub const FOOTER_H: f32 = 40.0;
/// 圆角卡片外圈留白（阴影），对齐 WPF MainBorder Margin=16。
const POPUP_CHROME: f32 = 16.0;
const ROW_H: f32 = 40.0;
const QUERY_MAX_CHARS: usize = 64;
/// 输入去抖：连打时两次全量刷新最小间隔。首字立即刷保证跟手，
/// 突发输入合并到 200ms pump 超时分支补刷（中文组词/长串粘贴成串进事件时最赚）。
const INPUT_DEBOUNCE_MS: u128 = 90;

/// 停用老版自启时，计划任务删不掉（提权任务）的补充指引。
/// 关键词「拒绝访问」在普通权限下必然出现——用户需要知道下一步怎么做。
const ELEVATION_HINT: &str = "。老版以管理员模式启动，其自启任务需要管理员权限才能删除——\
     请以管理员身份重新运行 clipx 后再点一次，或运行老版卸载程序";

/// 对齐 WPF `BitmapImage.DecodePixelWidth = 520`：首屏跟手。
/// 滚轮放大后再解 `PREVIEW_ZOOM_WIDTH`，不 bump preview-seq，缩放位置保持。
const PREVIEW_DECODE_WIDTH: u32 = 520;
/// 放大高清：JPEG 渲染图最多 1280，原图 PNG 解到此宽度。
const PREVIEW_ZOOM_WIDTH: u32 = 1600;
/// 开始请求高清的缩放阈值（略大于 1，避免误触）。
const PREVIEW_HIRES_ZOOM: f32 = 1.15;
/// 预览解码缓存：只存 520 首屏，高清不进缓存（单张 1600 RGBA ~6MB）。
const PREVIEW_CACHE_CAP: usize = 6;
/// 多图文件预览：按路径缓存当前+左右邻居（同样只存 520）。
const FILE_PREVIEW_CACHE_CAP: usize = 4;

/// 跨线程像素载荷：UI 图像类型非 Send，逻辑线程只产原始 RGBA，
/// SharedPixelBuffer/Image 在事件循环线程上组装。
#[derive(Clone, Debug)]
pub struct ImageData {
    rgba: std::sync::Arc<[u8]>,
    w: u32,
    h: u32,
}

impl Default for ImageData {
    fn default() -> Self {
        Self {
            rgba: std::sync::Arc::from([]),
            w: 0,
            h: 0,
        }
    }
}

impl ImageData {
    pub(crate) fn empty() -> Self {
        Self {
            w: 0,
            h: 0,
            rgba: Vec::new().into(),
        }
    }

    pub(crate) fn width(&self) -> u32 {
        self.w
    }

    pub(crate) fn height(&self) -> u32 {
        self.h
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.rgba
    }

    /// 从已解码的 RGBA 像素构造（文档内嵌图片等 UI 侧解码路径用）。
    pub(crate) fn from_rgba(w: u32, h: u32, rgba: Vec<u8>) -> Self {
        Self {
            rgba: rgba.into(),
            w,
            h,
        }
    }
}


#[derive(Debug, Clone)]
pub enum AppEvt {
    Key(KeyEvt),

    Toggle,
    /// 点击桌面悬浮球（携带球窗左上角，平台坐标口径见 `float_ball`）：同 Toggle，
    /// 但呼出时面板落在球旁边，不按呼出位置设置落位（否则会盖住球，再点收不起来）。
    FloatBallClick(i32, i32),
    /// 悬浮球拖动结束的新落点（平台坐标口径见 `float_ball`），落盘记住。
    FloatBallMoved(i32, i32),
    /// 双击桌面悬浮球：直接粘贴当前球心展示的条目（普通模式=最新一条；队列模式=队首并出队）。
    FloatBallDoubleClick,
    /// Vault 自动填充热键（默认 Ctrl+Alt+L）：开 vault 快选 + 武装序列填充。
    VaultShow,
    /// 钥匙按钮探针回投（M2）：UIA 焦点落在登录输入框即 show + 锚点，否则 hide。
    VaultKey { show: bool, x: i32, y: i32 },
    Hide,
    ListChanged,
    /// OCR 完成（或新图片入队后处理完）：刷新列表与预览中的 OCR 文本
    OcrDone,
    /// 行内补全接受结果（后台线程回投）：失败/高权限兜底/剪贴板恢复失败时提示。
    InlineAcceptResult { error: bool, message: String },
    /// 后台解码完成的预览图（gen 过期则丢弃；tier 2=磁盘渲染图先上，3=全解精化）
    PreviewReady {
        gen: u64,
        id: i64,
        tier: u8,
        has_image: bool,
        image: ImageData,
        text: String,
        info: String,
        mono: bool,
        file_paths: Vec<String>,
        file_idx: usize,
        ocr_lines: Vec<OcrLineView>,
        /// 图片二维码识别结果（无码为空）。
        qr: Vec<clipx_ocr::qr::QrCode>,
        /// 结构化文档富预览模型（docx/md/pptx/xlsx 等），None = 纯文本/图片/链接预览。
        doc: Option<clipx_doc::RichDoc>,
        /// 富预览对应的源文件路径（空 = 非富预览）。
        doc_path: String,
    },
    /// 历史文件条目补完的缩略图
    FileThumbsReady(Vec<(i64, ImageData)>),
    RowClicked(i32),
    /// 带修饰键的单击：GPUI 事件里直接带 Shift/Ctrl，不再依赖键盘钩子记账。
    RowClickMod {
        idx: i32,
        shift: bool,
        ctrl: bool,
    },
    /// 行点击的「入队/出队」手势：加入/移出粘贴队列（不粘贴、不隐藏窗口）。
    ///
    /// `held` 是**点击那一刻**由 `keyboard_hook::row_click_enqueues()`
    /// （= `modifier::held_in` 的唯一仲裁）算出的结论，随事件带过来，不在逻辑层
    /// 重新算一遍——那正是「同一件事两套判定」的来源。
    /// 语义见 docs/INTERACTIONS.md R5：功能键还按着（Alt+` 的 Alt / Win+V 的 Win，
    /// 或可见期间新按下的 Alt）点行 = 角标逐个加、Off 自动切 FIFO、选中跟随点击行。
    RowQueueGesture {
        idx: i32,
        held: bool,
    },
    /// 切换「只看队列」视图。
    QueueViewToggle,
    /// 清空队列。
    QueueClear,
    /// 队列 HUD 左键点击：打开面板并切到队列视图。
    QueueHudOpen,
    RowDoubleClicked(i32),
    FilterCycle,
    /// 类型菜单点选：all / text / image / files / phrase。
    FilterSet(String),
    /// 搜索框清空或整段替换。键盘仍走钩子，这里只接界面上的清除。
    SearchSet(String),
    /// 批量模式胶囊右键：打开「贴完全部队列」菜单
    BatchMenu,
    /// 右键某行 / Menu 键：打开上下文菜单
    MenuRequest(i32),
    /// 菜单动作执行
    MenuAction(MenuAction),
    /// 点击菜单外关闭
    MenuClose,
    // ===== 插件事件包络（Step 2b）=====
    /// 插件回投统一入口：`plugin` 为路由键（见各插件的 `ID`），`payload` 为载荷。
    /// QF 四事件（钩子按键/行点击/文件夹解析/查询结果）已收敛；FJ / inline 后续
    /// 照此加 `PluginPayload` 分支，不再加顶层变体。未知 id 只记日志不处理。
    PluginEvt {
        plugin: &'static str,
        payload: crate::plugin::PluginPayload,
    },
    // ===== 文件夹跳转（M5d；事件收敛见 PluginEvt）=====
    // FileJumpToggle/FjRowActivated/FjDragged + worker/watcher/follow 回投：
    // Step 3a/3b/3c 已收成 PluginEvt 包络（见 PluginPayload + fj_on_* helper），顶层变体删除。
    // ===== 统一设置窗口（旧设置窗已删，见 git 历史）=====
    /// 托盘：暂停 / 继续采集
    TrayPause,
    /// 托盘：清空历史（两段确认）
    TrayClear,
    /// 托盘：修复剪贴板（体检 + 结束卡死的剪贴板链，见 clip_repair）
    TrayRepairClipboard,
    /// 后台体检/修复完成回投
    ClipRepairDone(crate::clip_repair::RepairOutcome),
    /// 两段确认的第二段：强制结束指定的占用进程（后台执行，结果走 ClipRepairForced）
    ClipRepairForced(crate::clip_repair::RepairOutcome),
    /// 后台进程枚举完成（统一窗口排除区；旧窗分支已删除）
    SettingProcs(Vec<String>),
    ExclAdd,
    ExclDel(i32),
    RuleDel(i32),
    CustomDel(i32),
    /// 批量模式循环切换（Phase B 实现）
    BatchCycle,
    /// 底栏模式三段点选：Off / Fifo / Lifo
    BatchSet(String),
    /// 双击顶栏 FIFO/LIFO 分段：钉住 / 取消钉住该模式
    BatchPin(String),
    /// 标题栏图钉：钉住弹窗
    PinWindow,
    /// 弹窗外观偏好即时切换并落盘：theme / material / layout / density / accent。
    AppearancePref { key: String, value: String },
    /// 标题栏拖拽
    PopupDragged(f32, f32),
    /// 用户拖边缘改尺寸后的逻辑宽高（含 chrome）
    PopupResized { width: f32, height: f32 },
    TextEditChanged(String),
    PhraseEditChanged(String),
    /// 中键预览
    MiddlePreview(i32),
    /// 预览图双击：图片条目复制 OCR 全文
    PreviewDoubleClick,
    /// 预览正文 TextInput 焦点变化（聚焦时键盘走 Slint 原生）
    PreviewTextFocus(bool),
    /// 预览 OCR 图上点选：归一化图坐标，选中最小命中词/行（点空清选区）
    PreviewSelectOcrPoint(f32, f32),
    /// 预览 OCR 图上框选：归一化矩形，选中命中行/词（过小视为点选）
    PreviewSelectOcrRect(f32, f32, f32, f32),
    /// 复制当前图上选区（右键/复制条/Ctrl+C）：弹窗与选区都保留
    PreviewCopySelection,
    /// 预览文档正文选区复制完成：逻辑层写剪贴板并记入历史。
    PreviewDocCopied(String),
    /// 用当前图上选区文本打开系统默认浏览器搜索。
    PreviewSearchSelection,
    /// 阅读序词区间选中（含端点）；from/to 为扁平词下标。
    PreviewSelectOcrWords { from: usize, to: usize },
    /// 多图预览左右切图（delta = ±1）。
    PreviewStepImage(i32),
    /// 多图预览点选缩略图（绝对下标）。
    PreviewSelectImage(usize),
    /// 把一段纯文本写进系统剪贴板（颜色 HEX/RGB/HSL 等格式复制）。
    CopyPlain(String),
    /// 预览滚轮缩放：阈值以上补高清源图，不 bump preview_seq。
    PreviewZoom(f32),
    /// 链接元数据抓取中（先出占位卡）。
    LinkMetaLoading { url: String },
    /// 链接元数据就绪（缓存命中或网络返回）。
    LinkMetaReady { url: String, meta: crate::link_meta::LinkMeta },
    /// 滚轮自由滚动跟随：Slint 侧估算的首行（全局行号），越过切片边距时重切片。
    /// 不动选中项（序号/快贴编号随首行重算，与 WPF 一致）。
    ListScrolled(i32),
    /// 后台更新检查结果：发现新版本
    UpdateAvailable(String),
    /// 手动检查更新且已是最新（静默的后台检查不发这条，不打扰）
    UpdateLatest(String),
    /// 手动检查更新失败（网络不可达 / GitHub 拒绝）
    UpdateCheckFailed,
    /// UI 自检专用：把关于页「更新」区强行置成指定形态后拍快照
    /// （`--update-demo <state>`）。生产路径不会发这个事件。
    UpdateDemo(String),
    /// UI 自检专用：把批次模式摆成指定形态（含非空队列）后拍快照
    /// （`--batch-demo <off|fifo|lifo>`）。
    ///
    /// 批次模式的可见差异分散在三处（托盘图标 F/L、批量胶囊配色、列表选中行配色），
    /// 且都依赖「模式已切 + 队列非空」这个状态。不注入就只能靠连按热键手操，
    /// 拍不稳也无法回归。生产路径不会发这个事件。
    BatchDemo(String),
    /// 引导页队列试用：切到指定队列模式（"Fifo" / "Lifo"）并放入最多 3 条示例，
    /// 供用户当场体验 Enter 逐条贴 / Ctrl+Enter 整队贴；离开引导或点「结束试用」自动还原。
    OnbQueueTry(String),
    /// 结束引导页队列试用：恢复试用前的模式并清掉引导注入的示例条目。
    OnbQueueStop,
    /// UI 自检专用：打开引导页并落到指定步骤（`--onb-demo <first|upgrade|manual>[:step]`），
    /// 用于实拍各步骤（含中/英文界面）。生产路径不会发这个事件。
    OnbDemo(String),
    /// 更新流程进度（阶段文字 + 可选 0..1 进度条）。
    ///
    /// `done = true` 表示这是流程的**终态**（成功收尾 / 失败 / 交由用户手动完成），
    /// 此时「关于」组的状态行停止「更新中」形态、进度条收起、按钮恢复可点。
    /// 没有这个标记的话，终态文案也会顶着「更新中…」的禁用按钮，用户不知道还能不能操作。
    UpdateProgress {
        text: String,
        progress: Option<f32>,
        done: bool,
    },
    /// OCR / bw 拓展包下载结果提示（feature `ocr-rapid` 的 OCR 模型走这里）。
    ///
    /// 原先蹭 `UpdateProgress` 发，会把「OCR 模型下载中」显示成「正在更新」并
    /// 禁用关于页的更新按钮 —— 两件事无关，通道必须分开。
    ///
    /// `id`："ocr-models" | "bw"——bw 失败要顺手清掉密码库组的下载进度条。
    PackNotice {
        id: String,
        text: String,
        /// 失败提示走危险色
        warn: bool,
    },
    /// 拓展包下载进度 tick（curl 进度行解析；`pct` 0..1）。
    /// 只带进度数字不带文案——终态走 `PackNotice` / `BwReady`。
    PackProgress {
        id: String,
        pct: f32,
    },
    /// 提示条被点击关闭
    ToastDismiss,
    /// 用系统默认程序打开 URL（设置「关于」页里的链接）
    OpenUrl(String),
    // FjDialogMoved/FjDialogGone：Step 3b 已收成 PluginEvt 包络，顶层变体删除。
    /// 热键线程回投的注册结果：`failed` 非空 = 这些键没注册上（被占用/不支持），
    /// 设置窗口据此提示，别让用户对着「按了没反应」猜。
    HotkeyReport {
        ok: usize,
        failed: Vec<String>,
    },
    /// WPF 版历史首启自动导入完成（后台线程回投）
    WpfImported {
        inserted: usize,
        skipped_dup: usize,
        bad: usize,
        source: String,
        /// 同步抬高的 (max_items, max_image_items)
        raised: Option<(i64, i64)>,
    },
    /// WPF 版历史首启自动导入失败（只提示，不阻断启动）
    WpfImportFailed(String),
    /// 系统剪贴板历史回补完成（方案 B：后台线程回投；只在有新增时发送）
    #[cfg_attr(not(windows), allow(dead_code))]
    SysHistoryBackfilled {
        inserted: usize,
        skipped_dup: usize,
    },
    /// 检测到老版 WPF 程序仍在自启/运行（迁移收尾：该让老版退休了）。
    /// 由 `legacy_wpf::detect()` 的结果包装，供 UI 提示「可安全停用」。
    LegacyWpfFound {
        /// 老版安装目录里的主程序（提示卸载入口时展示）。
        exe: Option<std::path::PathBuf>,
        /// 是否仍有自启项（Run 值 / 计划任务）——决定是否显示「停用自启」按钮。
        has_autostart: bool,
        /// 老版进程当前是否在跑。
        running: bool,
    },
    /// 用户点了「停用老版自启」的结果（后台线程回投）。
    LegacyAutostartDisabled {
        removed: Vec<String>,
        tasks_removed: Vec<String>,
        tasks_failed: Vec<String>,
        errors: Vec<String>,
    },
    /// 请求停用老版 WPF 的开机自启（关于页按钮触发；实际动作在后台线程）。
    LegacyDisableAutostart,
    // InlineActivate/InlineDismissed：Step 1 已收成 PluginEvt 包络，顶层变体删除。
    /// 弹窗左下角 vault 快捷钮：锁定时进主密码态或 Hello解锁已解锁时锁定。
    VaultPopupBtn,
    /// 插件管理窗口：左侧导航选中（统一序号；插件行之后是设置组，只存不落盘）。
    PluginSelect(i32),
    /// 统一配置行：即时开关（key 见 section.rs 白名单；改 live 设置 + 落盘 + 全扇出）。
    CfgBool(String),
    /// 统一配置行：文本（每键尝试解析，合法即落盘；非法静默忽略，框留原文）。
    CfgText(String, String),
    /// 统一配置行：下拉选项（key, 选中的原始值；即时落盘，主题等走同一套扇出）。
    CfgChoice(String, String),
    /// 统一配置行：动作按钮（导出/导入/探测/更新…，复用现成臂）。
    CfgAction(String),
    /// 统一配置行：快捷键录制槽（slot 沿用 SLOT_*，后端复用 WinState）。
    CfgRecord(i32),
    /// 统一配置行：滑条（key, 值）。
    CfgSlider(String, f32),
    /// 统一配置录制键（只在统一窗口录制期发送）。
    PluginKey(String, u32, bool),
    /// 统一配置录制松键。
    PluginKeyRel(String),
    /// 短语编辑器（统一窗口侧，live 设置直写）。
    PhraseSel(i32),    PhraseAdd,
    PhraseDel,
    PhraseTrig(String),
    PhraseBody(String),
    PackDownload(String),
    /// bw 内建下载完成（值为 exe 完整路径）：vault_exe 落盘并重建会话。
    BwReady(String),
    /// 打开统一设置窗口（选中记忆保持；托盘「插件」与旧设置页入口走这条）。
    OpenPlugin,
    /// 打开统一窗口并落到指定组（组 id，如 "about"；找不到回落首行）。
    OpenPluginAt(String),
    /// 进程拾取选中（统一窗口排除区）。
    PluginProcSel(i32),
    /// 统一窗口重建完成：回传新实例 weak
    /// （窗口弱引用未实现 Debug，包一层手写，见 PluginWinReady）。
    /// 后台 vault 状态探活完成（开窗冷启动不同步等 `bw status`，见代际号注释）。
    /// `probe` 结构化：`Missing` 驱动阶段门控（没装 CLI 只显示下载），
    /// `Info` 三段给状态行。过代（开窗后又有同步刷新）直接丢，不覆盖新状态。
    VaultStatusReady {
        gen: u64,
        probe: crate::ux_status::VaultProbe,
    },
    /// 密码库只读自检完成（CLI 版本 / 状态 / serve 健康 / 最近错误，脱敏）。
    VaultSelfCheckDone(String),
    /// 后台 vault 建议拉取完成（无前缀融合 D）：过代丢弃由 fg 一致性门做
    ///（渲染时前台变了即弃）；存入缓存，弹窗开着就刷新置顶。
    VaultSuggestReady {
        ctx: VaultCtx,
        items: Vec<VaultItem>,
    },
    /// 账号填充下拉窗：打开（钥匙点击/热键字段上下文/自动出现/自检）。
    /// 拉取走后台（VaultSuggestReady 回填后开窗），绝不在逻辑线程 spawn。
    VaultFillOpen,
    /// 填充下拉窗：关闭（Esc/点外/焦点离开/主窗出现）。
    VaultFillHide,
    /// 填充下拉窗：选中行确认填充（鼠标点行 index / 回车当前行）。
    VaultFillPick(i32),
    /// 填充下拉窗：自检形态注入（fixture 行，不动业务 vault 状态）。
    VaultFillDemo(String),
    /// vault 后台操作完成（应用/登录/登出/同步/解锁/锁定全走后台线程，
    /// 结果回投；秘密只带新建会话 key，展示文案不含秘密。
    /// `needs_2fa = true` 表示登录被二次验证拦下，弹窗应进验证码步骤）。
    VaultOpDone(VaultOpResult),
    /// 登录/解锁弹窗：打开（0=登录 1=解锁；入口在统一窗密码库组动作行）。
    VaultDialogOpen(i32),
    /// 登录/解锁弹窗：关闭（X/Esc；主密码等暂存字段一并清零）。
    VaultDialogClose,
    /// 登录/解锁弹窗：字段键入（key: email/pw/server/code/method；value 只进内存）。
    VaultDialogField(String, String),
    /// 登录/解锁弹窗：动作（login/login2/send-email/back/unlock/hello/switch/server）。
    VaultDialogAction(String),
    /// 插件管理窗口关闭（叉号；无草稿可丢）。
    PluginClose,
    /// 新手引导：打开（启动自动引导 / 托盘「新手引导」/ 完成页打开设置后返回）。
    OnboardingOpen,
    /// 新手引导：步骤动作（next / back / skip / done / settings，见 onboarding::parse_nav）。
    OnboardingAction(String),
}

/// 右键上下文菜单动作
#[derive(Debug, Clone, Copy)]
pub enum MenuAction {
    Paste,
    Copy,
    Pin,
    Delete,
    /// 加成短语 / 编辑短语
    Phrase,
    Edit,
    OcrPaste,
    /// 只复制 OCR 文字到剪贴板（不模拟粘贴，对齐 PixPin「复制识别文字」）
    OcrCopy,
    /// 用系统默认应用打开文件（Files 条目，复用 clipx-jump）
    OpenFile,
    /// 在文件管理器中定位文件（Files 条目，复用 clipx-jump）
    RevealFile,
    /// 复制密码库条目的账号名（元数据无需取秘密；不进 15 秒清除）。
    CopyUser,
    PasteAsFile,
    PasteAsJson,
    SaveImage,
    CopyPath,
    FilterSource,
    BatchAll,
}

pub struct LogicDeps {
    pub store: Store,
    pub settings: Settings,
    pub gate: ClipboardGate,
    /// 事件回投通道（快速查找/文件跳转的后台线程经此发回结果）
    pub evt_tx: std::sync::mpsc::Sender<AppEvt>,
    /// 快速查找浮层
    /// 文件夹跳转浮层（M5d）
    /// 托盘图标（标签/tooltip 刷新；无托盘时为空）
    pub tray: Option<crate::tray::TrayHandle>,
    /// 右下角提示条：托盘动作/更新进度的唯一可见反馈通道（见 `toast()`）
    /// 热键热更新通道（设置保存后重注册）
    pub hotkey_tx: std::sync::mpsc::Sender<crate::HotkeySet>,
    /// 行内补全小窗（常驻实例，显隐复用）
    /// Vault 钥匙按钮小窗（常驻实例，显隐复用；UIA 探针定位显隐）
    /// 账号填充下拉窗（常驻实例，显隐复用；贴输入框下沿，独立于主弹窗）
    /// 统一设置窗口（按需重建；实例 weak 经 PluginWindowReady 回传后更新，
    /// 设置文件路径（FileJump 收藏/最近写回用）
    pub settings_path: std::path::PathBuf,
}

/// vault 可执行文件解析：用户显式配置优先；默认 `"bw"` 且内建包就绪时
/// 用内建路径（便携目录整体搬家/重装后自动跟随，不用改配置）。
fn resolve_vault_exe(settings: &Settings, settings_path: &std::path::Path) -> String {
    if settings.vault_exe != "bw" {
        return settings.vault_exe.clone();
    }
    if crate::bw_pack::is_ready(settings_path) {
        return crate::bw_pack::exe_path(settings_path)
            .to_string_lossy()
            .into_owned();
    }
    settings.vault_exe.clone()
}

/// 一次前台匹配上下文：进程/标题（非浏览器）+ 浏览器地址栏 host（严格模式）。
/// 浏览器场景只取地址栏 host（不落盘/不日志），不匹配标题/弱词；切前台、
/// 标题变化或 host 变化时上下文指纹随之变化，缓存与下拉排序即时失效重算。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct VaultCtx {
    exe: String,
    title: String,
    page_host: String,
    browser: bool,
}

impl VaultCtx {
    fn from_fg(exe: String, title: String) -> Self {
        let browser = clipx_host::quirks::is_browser_stem(&exe);
        let page_host = if browser {
            crate::vault_inline::foreground_browser_host().unwrap_or_default()
        } else {
            String::new()
        };
        Self {
            exe,
            title,
            page_host,
            browser,
        }
    }

    fn current() -> Self {
        let (exe, title) = vault_foreground_ctx();
        Self::from_fg(exe, title)
    }

    #[cfg(test)]
    fn for_test(exe: &str, title: &str, page_host: &str) -> Self {
        let browser = clipx_host::quirks::is_browser_stem(exe);
        Self {
            exe: exe.to_string(),
            title: title.to_string(),
            page_host: if browser { page_host.to_string() } else { String::new() },
            browser,
        }
    }

    fn score(&self, it: &VaultItem, words: &[String]) -> u8 {
        if self.browser {
            it.host_match_score(&self.page_host)
        } else {
            it.match_score_with(&self.exe, &self.title, words)
        }
    }
}

/// 密码库查询缓存：精确 query 命中 + TTL，避免每键 spawn `bw` 子进程。
/// `suggest*` 三字段是无前缀融合（D）的建议缓存——与查询缓存同生共死
///（解锁/锁定/同步等清缓存的点一并覆盖，不另设失效路径）。
#[derive(Debug, Default)]
struct VaultCache {
    query: String,
    items: Vec<VaultItem>,
    at: Option<std::time::Instant>,
    /// 空查询时按前台匹配挑出的置顶建议（全量列表拉取一次）。
    suggest: Vec<VaultItem>,
    /// 建议对应的前台上下文（exe/title/浏览器 host）：渲染时变了即弃用。
    suggest_ctx: VaultCtx,
    suggest_at: Option<std::time::Instant>,
}

/// 缓存有效期（打字过程中同串复用；换串即重新查）。
const VAULT_CACHE_TTL: Duration = Duration::from_secs(30);
/// 建议缓存有效期（同一前台 30s 内复用；前台变即弃）。
const VAULT_SUGGEST_TTL: Duration = Duration::from_secs(30);
/// 建议行最多插几条（多即噪音；匹配分降序取前 N）。
const VAULT_SUGGEST_MAX: usize = 2;

/// `bw ` 前缀剥离（大小写不敏感；`bw` 裸词不算，前缀后允许空查询）。
/// 首 3 字节必为 ASCII，`[3..]` 切片安全。
fn vault_prefix(query: &str) -> Option<&str> {
    let b = query.trim_start().as_bytes();
    if b.len() >= 3 && (b[0] == b'b' || b[0] == b'B') && (b[1] == b'w' || b[1] == b'W') && b[2] == b' ' {
        Some(query.trim_start()[3..].trim())
    } else {
        None
    }
}

/// 密码库提示行（不可填充，激活即指引）。
fn vault_hint(text: &str) -> ListItem {
    vault_ext_row("vault-hint", text)
}

/// 弹窗 vault 入口行（`bw unlock` / `bw login` 精确命中时各出一行，回车开弹窗）。
fn vault_action_row(op: VaultOp) -> ListItem {
    match op {
        VaultOp::Unlock => vault_ext_row("vault-unlock", "解锁 vault（回车开弹窗输主密码）"),
        VaultOp::Login => vault_ext_row("vault-login", "登录 vault（回车开登录弹窗，支持验证码）"),
        VaultOp::HelloUnlock => vault_ext_row("vault-hello", concat!("用 ", crate::hello::hello_name!(), " 解锁（回车）")),
        _ => vault_hint(""),
    }
}

fn vault_ext_row(kind: &'static str, text: &str) -> ListItem {
    ListItem {
        id: ItemId::Ext(kind, 0),
        meta: EntryMeta {
            id: 0,
            kind: EntryKind::Text,
            preview: text.to_string(),
            pinned: false,
            created_ms: 0,
            source_app: "vault".into(),
            use_count: 0,
            last_used_ms: 0,
        },
    }
}

fn vault_row(idx: usize, item: &VaultItem) -> ListItem {
    let sub = item.subtitle();
    let preview = if sub.is_empty() {
        item.name.clone()
    } else {
        format!("{} · {sub}", item.name)
    };
    ListItem {
        id: ItemId::Ext("vault", idx as u64),
        meta: EntryMeta {
            // meta.id 对 Ext 行无意义（永不进 store 管道），填 0 占位。
            id: 0,
            kind: EntryKind::Text,
            preview,
            pinned: false,
            created_ms: 0,
            source_app: "vault".into(),
            use_count: 0,
            last_used_ms: 0,
        },
    }
}

/// 无前缀融合的建议行（D）：显式带「填充」前缀与 🔑 标记，和剪贴板历史
/// 行一眼区分；选中即全填（autotype 通道）。
fn vault_suggest_row(idx: usize, item: &VaultItem) -> ListItem {
    let sub = item.subtitle();
    let preview = if sub.is_empty() {
        format!("🔑 填充 {}", item.name)
    } else {
        format!("🔑 填充 {} · {}", item.name, sub)
    };
    ListItem {
        id: ItemId::Ext("vault-suggest", idx as u64),
        meta: EntryMeta {
            id: 0,
            kind: EntryKind::Text,
            preview,
            pinned: false,
            created_ms: 0,
            source_app: "vault".into(),
            use_count: 0,
            last_used_ms: 0,
        },
    }
}

/// 建议排序（纯函数，单测锁定）：按前台匹配分降序取前 N、只留 ≥2 分
///（host 落标题 = 3，名字落标题/核心词命中 = 2；0 = 无信号不上）。
/// 浏览器上下文只认地址栏 host 精确/同站（`host_match_score`），空 host 不上。
fn suggest_rank(items: &[VaultItem], ctx: &VaultCtx, extra: &[String]) -> Vec<usize> {
    let mut scored: Vec<(usize, u8)> = items
        .iter()
        .enumerate()
        .map(|(i, it)| (i, ctx.score(it, extra)))
        .filter(|(_, s)| *s >= 2)
        .collect();
    scored.sort_by_key(|(_, s)| std::cmp::Reverse(*s));
    scored
        .into_iter()
        .take(VAULT_SUGGEST_MAX)
        .map(|(i, _)| i)
        .collect()
}

/// 密码库模式检索（`bw ` 前缀专属通道，与历史/短语互斥）。
/// 状态机：bw 缺失 → 锁定/未登录 → 空查询 → 缓存/现查 → 错误行。
/// 秘密永不进 preview（`VaultItem` 类型层面就没有密码字段）。
/// vault 缓存新鲜度（精确 query + 30s TTL；打字同串复用，不 spawn）。
fn vault_cache_fresh(state: &State, q: &str) -> bool {
    state.vault_cache.query == q
        && state
            .vault_cache
            .at
            .is_some_and(|t| t.elapsed() < VAULT_CACHE_TTL)
}

/// 缓存行渲染（查命中/刚回填后统一走这里）。
/// 前台应用匹配置顶（Quick Access 语义）：按 `VaultItem::match_score`
/// 稳定降序，无信号时（自家窗口/取不到前台）保持 `bw` 原序。
fn vault_rows_from_cache(state: &State) -> Vec<ListItem> {
    if state.vault_cache.items.is_empty() {
        return vec![vault_hint("vault 无匹配")];
    }
    let ctx = VaultCtx::current();
    let extra = clipx_vault::model::split_match_words(&state.settings.vault_match_words);
    let mut order: Vec<usize> = (0..state.vault_cache.items.len()).collect();
    if !ctx.exe.is_empty() || !ctx.title.is_empty() || ctx.browser {
        order.sort_by_key(|&i| {
            std::cmp::Reverse(ctx.score(&state.vault_cache.items[i], &extra))
        });
    }
    order
        .into_iter()
        .map(|i| vault_row(i, &state.vault_cache.items[i]))
        .collect()
}

/// 历史排序用的前台应用（小写 stem，无 `.exe`；自家弹窗在前台或无前台
/// 即空串 = 无加成）。与采集侧 `policy::foreground_app` 同一归一化，
/// 两边字符串相等即命中（`source_app == fg`）。
fn history_affinity_exe() -> String {
    #[cfg(windows)]
    {
        let fg = crate::win_popup::foreground_hwnd();
        if fg == 0 || crate::win_popup::window_is_own_process(fg) {
            return String::new();
        }
        crate::win_popup::foreground_exe_base()
    }
    #[cfg(target_os = "macos")]
    {
        crate::win_popup::foreground_exe_base()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        String::new()
    }
}

/// Vault 匹配置顶用的前台上下文（exe stem + 窗口标题）。
/// 前台是自家弹窗（无焦点窗偶尔会成为前台）时返回空——此时无匹配信号，
/// 调用方保持原序，不误顶。
fn vault_foreground_ctx() -> (String, String) {
    let fg = crate::win_popup::foreground_hwnd();
    if fg == 0 || crate::win_popup::window_is_own_process(fg) {
        return (String::new(), String::new());
    }
    (
        crate::win_popup::foreground_exe_base(),
        crate::win_popup::foreground_title(),
    )
}

fn vault_metas(state: &mut State, deps: &LogicDeps, q: &str) -> Vec<ListItem> {
    use clipx_vault::VaultState as VS;
    // 操作进行中（解锁/同步跑一半）：状态行已有"运行中…"，列表就别再拿半成品诊断了。
    if state.vault_busy {
        return vec![vault_hint("vault 操作进行中（解锁/同步中…），稍候再搜")];
    }
    // daemon 优先（毫秒级，会话由它持有）：活着且已解锁就走它；
    // daemon 锁着但本进程另有 CLI 会话（混用/切进程）时回落 CLI，不误报。
    if let Some(c) = clipx_vault::serve::try_client_fast() {
        let serve_unlocked =
            matches!(c.status_info(), Ok((_, _, status)) if status == "unlocked");
        if serve_unlocked {
            if q.is_empty() {
                // 空 `bw `（快捷呼出的浏览器形态）：建议行同场置顶——用户在
                // 登录页呼出就该直接看到「该填哪条」，不是一句干巴巴的提示；
                // 无匹配信号时退回提示行（老口径）。
                let mut out = Vec::new();
                vault_suggest_rows(state, deps, &mut out);
                out.push(vault_hint("输入关键词搜索 vault（`bw github`）"));
                return out;
            }
            if !vault_cache_fresh(state, q) {
                match c.list(q) {
                    Ok(items) => {
                        state.vault_cache = VaultCache {
                            query: q.to_string(),
                            items,
                            at: Some(std::time::Instant::now()),
                            ..Default::default()
                        };
                    }
                    Err(e) => {
                        return vec![vault_hint(&format!("vault 查询失败：{e}"))];
                    }
                }
            }
            return vault_rows_from_cache(state);
        }
        if !state.vault.has_session() {
            // 记住设备 + Hello 就绪：回车直接走 Hello 不输密码。
            if crate::hello::hello_usable(&data_dir_of(deps)) {
                return vec![vault_action_row(VaultOp::HelloUnlock)];
            }
            return vec![vault_hint(crate::ux_status::vault_boundary_hint(
                crate::ux_status::VaultBoundary::Locked,
            ))];
        }
        // daemon 锁着但 CLI 会话还在：往下走 CLI 老路。
    }
    if !state.vault.has_session() {
        // 无会话时先探活，区分"没装"与"锁定"两种提示。
        match state.vault.state() {
            VS::Missing => {
                return vec![vault_hint(crate::ux_status::vault_boundary_hint(
                    crate::ux_status::VaultBoundary::MissingCli,
                ))]
            }
            _ => {
                return vec![vault_hint(crate::ux_status::vault_boundary_hint(
                    crate::ux_status::VaultBoundary::Locked,
                ))]
            }
        }
    }
    if q.is_empty() {
        // 同 serve 分支：建议行置顶 + 提示行兜底（无匹配信号时只有提示）。
        let mut out = Vec::new();
        vault_suggest_rows(state, deps, &mut out);
        out.push(vault_hint("输入关键词搜索 vault（`bw github`）"));
        return out;
    }
    let fresh = vault_cache_fresh(state, q);
    if !fresh {
        match state.vault.search(q) {
            Ok(items) => {
                state.vault_cache = VaultCache {
                    query: q.to_string(),
                    items,
                    at: Some(std::time::Instant::now()),
                    ..Default::default()
                };
            }
            Err(e) => {
                // 失败即清会话痕迹？不——只显示错误行，会话保留（可能是瞬断）。
                return vec![vault_hint(&format!("vault 查询失败：{e}"))];
            }
        }
    }
    vault_rows_from_cache(state)
}

/// 密码库状态展示行：`已锁定 · https://vault.example.com · user@x.com`。
/// 无 bw 时回退缺二进制文案（`vault_dot` 按此前缀匹配）。
/// 生产路径已改走异步探活直拼；本函数留给单测守展示口径。
#[cfg_attr(not(test), allow(dead_code))]
fn vault_status_text(vault: &Vault) -> String {
    match vault.status_info() {
        Err(_) => {
            // status 跑不起来：沿用旧口径（缺二进制 vs 其他一律先看二进制）。
            use clipx_vault::VaultState as VS;
            match vault.state() {
                VS::Missing => "未检测到 bw（请先安装 Bitwarden CLI）".to_string(),
                // 二进制在但 status 失败（如输出坏了）：按锁定展示，不误导已解锁。
                VS::Locked => clipx_vault::format_vault_status("", "", "locked"),
                VS::Unlocked => clipx_vault::format_vault_status("", "", "unlocked"),
            }
        }
        Ok((server, email, status)) => {
            // 内存会话与服务端状态不一致（会话过期）时，以服务端为准报锁定。
            let st = if status == "unlocked" && !vault.has_session() {
                "locked"
            } else {
                status.as_str()
            };
            clipx_vault::format_vault_status(&server, &email, st)
        }
    }
}

/// vault 状态快照（不 spawn：只看二进制存在性与内存会话，开窗首帧用它；
/// 详情由后台探活补齐，不堵逻辑线程）。
fn vault_status_fast(vault: &Vault) -> String {
    use clipx_vault::VaultState as VS;
    match vault.state() {
        VS::Missing => "未检测到 bw（请先安装 Bitwarden CLI）".to_string(),
        VS::Locked => "已锁定".to_string(),
        VS::Unlocked => "已解锁".to_string(),
    }
}

/// 开窗 vault 状态：先上快照（不 spawn，首帧不卡），详情后台探活补齐。
/// 内建 `bw.exe` 128MB 冷启动一次 `status` 要 1~3 秒——同步等的话逻辑线程
/// 被堵，选中/快照全排队（2026-11-04 实测 `--plugin-demo 7` 拍成 0）。
/// 代际号：探活回投时若已有更新的状态（用户点了登录等），旧结果直接丢。
/// 快照与探活各自同时落状态行与阶段（阶段是密码库组的行门控）。
/// **已探活过的结论保留**：再次开窗不回闪几秒「已锁定/解锁」——CLI 冷启动
/// 的探活要 4 秒，期间显示旧结论比显示猜测友好；外部变化由探活秒级修正。
fn request_vault_status_async(state: &mut State, deps: &LogicDeps) {
    state.vault_status_gen += 1;
    let gen = state.vault_status_gen;
    let missing = !crate::plugin::bw_cli_available(&deps.settings_path, &state.settings.vault_exe);
    if matches!(
        state.settings_win.vault_stage(),
        crate::ux_status::VaultStage::Unknown | crate::ux_status::VaultStage::NoCli
    ) {
        state
            .settings_win
            .set_vault_stage(crate::ux_status::vault_fast_stage(missing));
        state
            .settings_win
            .set_vault_status(vault_status_fast(&state.vault));
    }
    let exe = state.vault.exe().to_path_buf();
    let data_dir = data_dir_of(deps);
    let tx = deps.evt_tx.clone();
    let _ = std::thread::Builder::new()
        .name("clipx-vault-status".into())
        .spawn(move || {
            // daemon 热着 46ms；没起就现起（后台线程首次约 4s）；都失败才 CLI。
            // 未登录态 serve 启动即退（见 serve.rs 头）：快速失败 + 记账，
            // 回落 CLI status（~4s 冷启动）。探活失败再核二进制在不在：
            // Missing 驱动阶段门控（只显示下载），其余按 Locked 兜底展示原文。
            let info = match clipx_vault::serve::ensure_client(&data_dir, &exe) {
                Ok(c) => c.status_info().map_err(|e| e.to_string()),
                Err(_) => Vault::new(exe)
                    .status_info()
                    .map_err(|e| e.to_string()),
            };
            let probe = match info {
                Ok((s, e, st)) => crate::ux_status::VaultProbe::Info(s, e, st),
                Err(msg) => {
                    if missing {
                        crate::ux_status::VaultProbe::Missing
                    } else {
                        crate::ux_status::VaultProbe::Err(msg)
                    }
                }
            };
            let _ = tx.send(AppEvt::VaultStatusReady { gen, probe });
        });
}

/// 密码库只读自检：后台运行（不堵逻辑线程），检查 CLI 版本、bw 状态、
/// `bw serve` 健康与最近错误；输出脱敏，绝不含任何密码/条目内容。
fn start_vault_selfcheck(state: &mut State, deps: &LogicDeps) {
    if state.vault_check_busy {
        return;
    }
    state.vault_check_busy = true;
    let tx = deps.evt_tx.clone();
    let exe = state.vault.exe().to_path_buf();
    let _ = std::thread::Builder::new()
        .name("clipx-vault-selfcheck".into())
        .spawn(move || {
            let msg = run_vault_selfcheck(&exe);
            let _ = tx.send(AppEvt::VaultSelfCheckDone(msg));
        });
    notify(state, deps, "开始运行密码库自检…");
    push_vault(state, deps);
}

/// 纯函数：拼装脱敏自检摘要（单测锁定，不含任何秘密）。
fn format_vault_selfcheck(
    cli_version: Option<&str>,
    status: &str,
    health: &clipx_vault::VaultHealth,
) -> String {
    let cli = match cli_version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => format!("CLI {v}"),
        None => "CLI 不可用".to_string(),
    };
    let serve = if health.running {
        let port = health
            .port
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".into());
        let pid = health
            .daemon_pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".into());
        let owner = if health.owned { "（本进程拉起）" } else { "（接管）" };
        let backoff = if health.restart_backoff_secs > 0 {
            format!("，{}s 后重试", health.restart_backoff_secs)
        } else {
            String::new()
        };
        format!("运行中 :{port} pid {pid}{owner}{backoff}")
    } else {
        let backoff = if health.restart_backoff_secs > 0 {
            format!("，{}s 后重试", health.restart_backoff_secs)
        } else {
            String::new()
        };
        format!("未运行{backoff}")
    };
    let err = {
        let e = health.last_error.trim();
        if e.is_empty() { "无" } else { e }
    };
    format!("{cli} · 状态 {status} · bw serve {serve} · 最近错误：{err}")
}

fn run_vault_selfcheck(exe: &std::path::Path) -> String {
    let cli_version = std::process::Command::new(exe)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .last()
                .map(str::to_string)
        });
    let status = match clipx_vault::serve::try_client_fast()
        .and_then(|c| c.status_info().ok())
    {
        Some((_, _, st)) => st,
        None => match clipx_vault::Vault::new(exe).status_info() {
            Ok((_, _, st)) => st,
            Err(e) => format!("不可用（{e}）"),
        },
    };
    let health = clipx_vault::serve::health();
    format_vault_selfcheck(cli_version.as_deref(), &status, &health)
}

/// 统一窗密码库动作完成后统一收尾：状态刷新 + 详情重推（状态/圆点都走这次 push）。
fn push_vault(state: &State, deps: &LogicDeps) {
    crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
}

/// vault 后台操作 kind（应用/登录/登出/同步/解锁/锁定全走后台线程：
/// `bw` 是 128MB node 二进制，冷启动一次就要 3 秒以上，同步跑会把逻辑线程
/// 连带整个应用冻住十几秒——这就是之前"点了之后整个应用没反应"的本体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultOp {
    Login,
    Logout,
    Sync,
    Unlock,
    Lock,
    /// Windows Hello 快速解锁（记住设备后，弹窗/设置入口都走它；主密码不参与）。
    HelloUnlock,
}

impl VaultOp {
    /// 忙时状态行文案（常驻显示在密码库组里，不只靠 4.5 秒 toast）。
    fn running_label(&self) -> &'static str {
        match self {
            VaultOp::Login => "正在登录…（冷启动 + 网络，约需数秒）",
            VaultOp::Logout => "正在登出…",
            VaultOp::Sync => "正在同步…",
            VaultOp::Unlock => "正在解锁…",
            VaultOp::Lock => "正在锁定…",
            VaultOp::HelloUnlock => concat!("正在等待 ", crate::hello::hello_name!(), " 确认…"),
        }
    }

    /// 弹窗页脚按钮忙时短文案（+ 小数点动画；跑完切回"解锁/已解锁"）。
    fn short_label(&self) -> &'static str {
        match self {
            VaultOp::Login => "登录中",
            VaultOp::Logout => "登出中",
            VaultOp::Sync => "同步中",
            VaultOp::Unlock => "解锁中",
            VaultOp::Lock => "锁定中",
            VaultOp::HelloUnlock => "等待确认",
        }
    }
}

/// vault 后台操作结果（`msg` 为展示文案，不含秘密；`session` 为新建会话 key，
/// 仅 unlock/login 成功时带回，逻辑线程收下即包 Zeroizing 存入 vault）。
/// `needs_2fa` 仅 Login 置位：账号开了二次验证，登录/解锁弹窗应停在
/// 验证码步骤等用户补码重试（主密码仍留在弹窗内存态，不重输）。
#[derive(Debug, Clone)]
pub struct VaultOpResult {
    pub op: VaultOp,
    pub ok: bool,
    pub msg: String,
    pub session: Option<String>,
    pub needs_2fa: bool,
}

/// 后台线程输入（owned；口令和会话包 Zeroizing，线程结束即清，永不落盘/日志）。
/// 字段全 Default：调用方用 `..Default::default()` 只填关心的字段，新增字段不再全点改。
#[derive(Default)]
struct VaultJob {
    exe: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    session: Option<Zeroizing<String>>,
    email: String,
    password: Zeroizing<String>,
    /// 目标服务器（`apply_server = true` 时先落 bw 配置再登录）。
    server: String,
    /// 登录前先换服（登录弹窗里改了服务器才置 true；2FA 重试不带，避免重复换服）。
    apply_server: bool,
    /// 二次验证方式（0=验证器App 1=邮箱；None = 无码首登）。
    method: Option<u8>,
    /// 二次验证码（None + method=Some(1) = 触发邮箱发送的尝试）。
    code: Option<String>,
    /// 记住设备（设置 vault_hello_remember）：解锁成功后把会话存 DPAPI。
    remember: bool,
}

/// Data 目录（settings.json 的父目录；放 bw_serve.json 锁文件）。
fn data_dir_of(deps: &LogicDeps) -> std::path::PathBuf {
    deps.settings_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| deps.settings_path.clone())
}

/// vault 操作单发门卫：窗口没开直接吞（旧语义）；已有操作在跑则明说。
/// 通过则置忙 + 状态行"运行中…" + 重推（按钮变灰防连点），调用方随后 spawn 线程。
fn begin_vault_op(
    state: &mut State,
    deps: &LogicDeps,
    op: VaultOp,
) -> bool {
    // 开窗检查已删：弹窗也能发起解锁/登录（toast 照常是反馈通道，push 关窗即空操作）。
    // 旧语义"窗口没开不处理"随旧窗双入口删除而作废，见 git 历史。
    if state.vault_busy {
        notify(state, deps, "vault 操作进行中，稍候再试");
        return false;
    }
    state.vault_busy = true;
    state.vault_msg = op.running_label().to_string();
    state.vault_busy_label = op.short_label().to_string();
    push_vault(state, deps);
    // 弹窗开着：页脚按钮立刻转"解锁中…"，用户不用猜点没点上。
    push_ui(state);
    true
}

fn spawn_vault_op(deps: &LogicDeps, op: VaultOp, job: VaultJob) {
    let tx = deps.evt_tx.clone();
    let _ = std::thread::Builder::new()
        .name("clipx-vault-op".into())
        .spawn(move || {
            let res = run_vault_job(op, job);
            let _ = tx.send(AppEvt::VaultOpDone(res));
        });
}

fn vault_ok(op: VaultOp, msg: String, session: Option<String>) -> VaultOpResult {
    VaultOpResult {
        op,
        ok: true,
        msg,
        session,
        needs_2fa: false,
    }
}

fn vault_err(op: VaultOp, msg: String) -> VaultOpResult {
    VaultOpResult {
        op,
        ok: false,
        msg,
        session: None,
        needs_2fa: false,
    }
}

/// 登录被二次验证拦下（弹窗停在验证码步骤；主密码留在弹窗内存态供重试）。
fn vault_err_2fa(op: VaultOp, msg: String) -> VaultOpResult {
    VaultOpResult {
        op,
        ok: false,
        msg,
        session: None,
        needs_2fa: true,
    }
}

/// 解锁成功后记住设备（设置开了才存；存的是会话 key 不是主密码）。
/// 存失败不报错（下次解锁再存），是否提示由调用方按场景定。
fn maybe_remember(job: &VaultJob, session: &str) -> bool {
    if !job.remember {
        return false;
    }
    crate::hello::store_session(&job.data_dir, session).is_ok()
}

/// bw 英文报错中文化（子串匹配，兜底原文；只动展示文案，不动错误类型）。
/// 登录/解锁/同步三处用户最高频，英文原样抛出来等于没说。
fn zh_bw_err(e: &clipx_vault::VaultError) -> String {
    let s = e.to_string();
    let low = s.to_lowercase();
    if low.contains("username or password is incorrect")
        || low.contains("invalid email")
        || low.contains("invalid username or password")
    {
        return "用户名或主密码错误".to_string();
    }
    if low.contains("two-step")
        || low.contains("two step")
        || low.contains("two-factor")
        || low.contains("2fa")
        || low.contains("authenticator")
    {
        return crate::ux_status::vault_boundary_hint(crate::ux_status::VaultBoundary::Needs2fa)
            .to_string();
    }
    if low.contains("captcha") {
        return crate::ux_status::vault_boundary_hint(crate::ux_status::VaultBoundary::NeedsCaptcha)
            .to_string();
    }
    if low.contains("failed to fetch")
        || low.contains("fetch failed")
        || low.contains("enotfound")
        || low.contains("econnrefused")
        || low.contains("econnreset")
        || low.contains("etimedout")
        || low.contains("network")
        || low.contains("dns")
    {
        return format!("连不上服务器：检查服务器地址与网络（{s}）");
    }
    if low.contains("timeout") || low.contains("超时") {
        return "bw 超时（15秒）：服务器太慢或网络差，重试点一次".to_string();
    }
    s
}

/// 后台线程本体：跑一次 `bw`（冷启动 + 网络都在这里，不堵逻辑线程）。
/// 返回展示文案（原文上浮，不含秘密）与新建会话（unlock/login 成功时）。
/// daemon 优先（毫秒级），没有 daemon（首次/起失败）走 CLI spawn 老路。
/// 注意：serve 没暴露 login/config server——这两个分支固定 CLI。
/// 调用方必须是后台线程（首次 ensure 约 4s）。
fn serve_for(job: &VaultJob) -> Option<clipx_vault::serve::ServeClient> {
    clipx_vault::serve::ensure_client(&job.data_dir, &job.exe).ok()
}

/// serve 错误文案中文化（daemon 回的是英文 message；只动展示）。
fn zh_serve_err(msg: &str) -> String {
    let low = msg.to_lowercase();
    if low.contains("decryption operation failed") || low.contains("cryptography error") {
        return "主密码错误".to_string();
    }
    if low.contains("vault is locked") || low.contains("not unlocked") {
        return "vault 已锁定".to_string();
    }
    if low.contains("not logged in") || low.contains("unauthenticated") {
        return "还没登录".to_string();
    }
    if msg.trim().is_empty() {
        return "serve 返回空错误".to_string();
    }
    msg.to_string()
}

/// 二次验证原文补一句指路（原文常含可用方式列表，弹窗原样展示）。
/// YubiKey（方式 3）需要交互式硬件提示，弹窗不做，指终端/网页。
fn two_step_hint(raw: &str) -> String {
    format!("{raw}\n在弹窗里选验证方式并输入验证码后点「继续」；YubiKey 请到终端或网页完成一次。")
}

/// bw 2026.10.1 登录尾部的加密迁移（user key id backfill）对未实现新版登记
/// 端点的服务端（Vaultwarden 等）报 404——CLI 非零退出但登录/同步已完成
///（实测 `bw status` = locked、lastSync 已更新）。判定为「可忽略警告」。
fn backfill_unsupported(e: &clipx_vault::VaultError) -> bool {
    let s = e.to_string().to_lowercase();
    s.contains("key_id_backfill") || s.contains("failed to post the user key id")
}

/// serve 解锁并验态：unlock 成功后立刻读回 status 确认真开了。
/// 防"解到了别的 daemon / 会话没落稳"这种脑裂——46ms 买个确定性。
fn serve_unlock_verified(
    c: &clipx_vault::serve::ServeClient,
    password: &str,
) -> Result<(), String> {
    c.unlock(password).map_err(|e| zh_serve_err(&e))?;
    match c.status_info() {
        Ok((_, _, st)) if st == "unlocked" => Ok(()),
        Ok((_, _, st)) => Err(format!("解锁没生效（daemon 状态：{st}）：重试或重启应用")),
        Err(e) => Err(format!("解锁后状态不可读：{e}")),
    }
}

/// CLI 全套 unlock（无 daemon 时；Ok 带回 Done 臂存入内存的会话 key）。
fn cli_unlock(job: &VaultJob) -> Result<Option<String>, String> {
    let mut v = Vault::new(&job.exe);
    match v.unlock(job.password.as_str()) {
        Ok(true) => Ok(v.clone_session().map(|s| s.to_string())),
        Ok(false) => Err("已登录但解锁建会话失败：主密码不对或 bw 异常".into()),
        Err(e) => Err(format!("解锁失败：{}", zh_bw_err(&e))),
    }
}

/// serve 解锁成功后的本进程会话获取（尽力而为）：serve 不交会话 key，而
/// TOTP 在 serve 没有端点（404）、必须靠 CLI 回落——回落要有会话才通。
/// 失败返回 None：主流程已成功不回滚，只是 TOTP 现取链路暂缺（后台多花
/// 一次 spawn，不冻 UI）。
fn cli_unlock_opt(job: &VaultJob) -> Option<String> {
    let mut v = Vault::new(&job.exe);
    match v.unlock(job.password.as_str()) {
        Ok(true) => v.clone_session().map(|s| s.to_string()),
        _ => None,
    }
}

/// CLI 全套 sync（无 daemon 时；要先有会话，无会话直接拒）。
fn cli_sync(job: &VaultJob) -> Result<(), String> {
    match Vault::with_session(&job.exe, job.session.clone()).sync() {
        Ok(()) => Ok(()),
        Err(clipx_vault::VaultError::Locked) => Err("先解锁再同步".into()),
        Err(e) => Err(format!("同步失败：{}", zh_bw_err(&e))),
    }
}


/// CLI 解锁 + 会话回收（serve 不可用 / serve 失败时的兜底）。
fn cli_unlock_verified(op: VaultOp, job: &VaultJob) -> VaultOpResult {
    let mut v = Vault::new(&job.exe);
    match v.unlock(job.password.as_str()) {
        Ok(true) => {
            // CLI 解锁成功 = 已登录态：serve 从此可用，清记账。
            clipx_vault::serve::mark_serve_ok();
            let session = v.clone_session().map(|s| s.to_string());
            if let Some(ref s) = session {
                maybe_remember(job, s);
            }
            vault_ok(op, "vault 已解锁".into(), session)
        }
        Ok(false) => vault_err(op, "解锁失败：主密码不对或 bw 返回空会话".into()),
        Err(clipx_vault::VaultError::Unauthenticated) => {
            vault_err(op, "还没登录：先点「登录」输入账号与主密码".into())
        }
        Err(e) => vault_err(op, format!("解锁失败：{}", zh_bw_err(&e))),
    }
}

fn run_vault_job(op: VaultOp, job: VaultJob) -> VaultOpResult {
    match op {
        VaultOp::Login => {
            // 0) 可选换服（登录弹窗里改了服务器）：先落 bw 配置再登录。
            //    换服即作废旧登录态/daemon 缓存（ApplyServer 同口径）。
            if job.apply_server {
                let target = {
                    let n = clipx_vault::normalize_server_url(&job.server);
                    if n.is_empty() {
                        clipx_vault::OFFICIAL_SERVER.to_string()
                    } else {
                        n
                    }
                };
                if let Err(e) = Vault::new(&job.exe).set_server(&target) {
                    return vault_err(op, format!("服务器切换失败：{e}"));
                }
                clipx_vault::serve::shutdown();
            }
            // 1) 状态：CLI 直查——未登录态 `bw serve` 启动即退（见 serve.rs 头），
            //    这里根本不该碰 daemon。冷启动 ~4s，后台线程里跑。
            let (_server, cur_email, status) = match Vault::new(&job.exe).status_info() {
                Ok(x) => x,
                Err(e) => return vault_err(op, format!("登录失败：{}", zh_bw_err(&e))),
            };
            if status != "unauthenticated" && !cur_email.eq_ignore_ascii_case(&job.email) {
                // 异号：CLI 先退旧号（登录态操作本就只能 CLI）。
                let _ = Vault::new(&job.exe).logout();
            }
            let need_login =
                status == "unauthenticated" || !cur_email.eq_ignore_ascii_case(&job.email);
            // bw 2026.10.1 登录尾部的加密迁移（user key id backfill）会 POST
            // 新版服务端才有的登记端点——Vaultwarden 未实现 → 404 → CLI 把
            // 这个「尽力而为」步骤当致命错非零退出，**但登录与同步都已完成**
            //（2026-11-21 实测：报错后 `bw status` = locked、lastSync 已更新）。
            // 判定为可忽略警告，继续走解锁；真失败留着下面的 match。
            let mut backfill_warn = "";
            if need_login {
                // login 端口 serve 没暴露，只能 CLI（后台跑不冻 UI）。
                // 二次验证三形态见 Vault::login 注释：无码首登被拦回 needs_2fa，
                // 弹窗补码后原密码重试；邮箱方式可先触发发送。
                // 「发送验证码尝试」= method 1 无码：bw 发码后在等输入处退出，
                // 失败口径要按「可能已发」给，不能当登录失败吓人。
                let send_attempt = job.method == Some(1) && job.code.is_none();
                let mut v = Vault::new(&job.exe);
                let r = v.login(
                    &job.email,
                    job.password.as_str(),
                    job.method,
                    job.code.as_deref(),
                );
                // bw 2026.10.1 登录尾部的加密迁移（user key id backfill）会 POST
                // 新版服务端才有的登记端点——Vaultwarden 未实现 → 404 → CLI 把
                // 这个「尽力而为」步骤当致命错非零退出，**但登录与同步都已完成**
                //（2026-11-21 实测：报错后 `bw status` = locked、lastSync 已更新）。
                // 判定为可忽略警告（backfill_warn 在 need_login 块外声明），
                // 继续走解锁；真失败留着下面的 match。
                let r = match r {
                    Err(e) if backfill_unsupported(&e) => {
                        backfill_warn = "（自建服务未实现新版 key id 登记端点，已忽略——不影响使用）";
                        Ok(())
                    }
                    other => other,
                };
                if let Err(e) = r {
                    return match e {
                        // 发码尝试收到 two-step 报错 = 码已发出、提示在等输入：
                        // 按已发送口径提示查收。
                        clipx_vault::VaultError::Needs2fa(_) if send_attempt => {
                            vault_err_2fa(
                                op,
                                "验证码已触发发送：查收邮箱后填入并点「继续」".into(),
                            )
                        }
                        clipx_vault::VaultError::Needs2fa(msg) => {
                            // 原文常含可用方式列表（authenticator/email），弹窗展示。
                            vault_err_2fa(op, two_step_hint(&msg))
                        }
                        clipx_vault::VaultError::EmailSent => vault_err_2fa(
                            op,
                            "验证码已发送到邮箱，查收后填入并点「继续」".into(),
                        ),
                        // 兜底网：`--nointeraction` 生效时不该有交互挂起；若个别
                        // 版本仍挂到超时，按「大概率二次验证」直接进步骤 2，
                        // 用户补码即通（否则对着「网络超时」干瞪眼）。
                        clipx_vault::VaultError::Timeout(_) if send_attempt => vault_err_2fa(
                            op,
                            "发送尝试超时：邮箱可能已收到——查收后填入重试；没有就改用「验证器 App」方式".into(),
                        ),
                        clipx_vault::VaultError::Timeout(_) => vault_err_2fa(
                            op,
                            "登录超时（15 秒）：多半是账号开了二次验证、bw 在等验证码——选好验证方式填码重试；若没开二次验证请稍后再试".into(),
                        ),
                        clipx_vault::VaultError::Unauthenticated => {
                            vault_err(op, "还没登录：先在弹窗完成登录再解锁".into())
                        }
                        e if send_attempt => vault_err(
                            op,
                            format!(
                                "邮箱验证码触发失败（{}）：可改用「验证器 App」方式，或到网页端触发一次发送",
                                zh_bw_err(&e)
                            ),
                        ),
                        e => vault_err(op, format!("登录失败：{}", zh_bw_err(&e))),
                    };
                }
                // 登录改了服务端登录态：旧 daemon（若有）缓存已作废，重启保平安。
                clipx_vault::serve::shutdown();
            }
            // 2) unlock：CLI 直取会话（本进程必须有会话——TOTP 无 serve 端点，
            //    CLI 回落靠它；这一步在登录前也跑得通：已登录未解锁的场景）。
            let session: Option<String> = match cli_unlock(&job) {
                Ok(s) => {
                    if let Some(ref s) = s {
                        maybe_remember(&job, s);
                    }
                    s
                }
                Err(e) => return vault_err(op, e),
            };
            // 3) 登录/解锁成功：serve 从此起得来了——清「启动即退」记账并拉起
            //    daemon（失败不影响主流程：后续操作自动回落 CLI，下次再试）。
            clipx_vault::serve::mark_serve_ok();
            let serve = serve_for(&job);
            // 4) 登录后顺手同步一次（远端新条目不进本地库就搜不到；失败只提示）。
            let sync_warn = match &serve {
                Some(c) => match c.sync() {
                    Ok(()) => String::new(),
                    Err(e) => format!(
                        "（但同步失败：{}，可点「同步」重试）",
                        zh_serve_err(&e)
                    ),
                },
                None => match cli_sync(&job) {
                    Ok(()) => String::new(),
                    Err(e) => format!("（但同步失败：{e}，可点「同步」重试）"),
                },
            };
            vault_ok(
                op,
                format!("已登录 {email}{backfill_warn}{sync_warn}", email = job.email),
                session,
            )
        }
        VaultOp::Logout => {
            // 内存会话逻辑线程启动时已清；这里只清服务端登录态（失败也如实说）。
            // serve 无 logout 端口走 CLI；完事重启 daemon（它手里的会话已作废）。
            let r = match Vault::with_session(&job.exe, job.session).logout() {
                Ok(()) => vault_ok(op, "已登出 bw（内存会话一并清除）".into(), None),
                Err(clipx_vault::VaultError::Unauthenticated) => {
                    vault_ok(op, "bw 当前未登录（内存会话已清）".into(), None)
                }
                Err(e) => vault_err(op, format!("登出失败：{}", zh_bw_err(&e))),
            };
            clipx_vault::serve::shutdown();
            r
        }
        VaultOp::Sync => match &serve_for(&job) {
            Some(c) => match c.sync() {
                Ok(()) => vault_ok(op, "已同步密码库".into(), None),
                Err(e) if e.to_lowercase().contains("lock") => {
                    vault_err(op, "先解锁再同步".into())
                }
                Err(e) => vault_err(op, format!("同步失败：{}", zh_serve_err(&e))),
            },
            None => match Vault::with_session(&job.exe, job.session).sync() {
                Ok(()) => vault_ok(op, "已同步密码库".into(), None),
                Err(clipx_vault::VaultError::Locked) => vault_err(op, "先解锁再同步".into()),
                Err(e) => vault_err(op, format!("同步失败：{}", zh_bw_err(&e))),
            },
        },
        VaultOp::Unlock => match &serve_for(&job) {
            Some(c) => match serve_unlock_verified(c, job.password.as_str()) {
                Ok(()) => {
                    // serve 不交会话 key：再跑一次 CLI unlock 把 key 拿回本进程
                    //（TOTP 无 serve 端点，CLI 回落必须有会话才能通；多花一次
                    // spawn 换回落链路完整，后台线程里跑不冻 UI）。失败不回滚：
                    // 主流程已成功，只是 TOTP 现取暂缺。
                    let session = cli_unlock_opt(&job);
                    if let Some(ref s) = session {
                        maybe_remember(&job, s);
                    }
                    vault_ok(op, "vault 已解锁".into(), session)
                }
                Err(e) if e.contains("还没登录") => vault_err(
                    op,
                    "还没登录：先点「登录」输入账号与主密码".into(),
                ),
                Err(e) => {
                    // daemon 可能是旧会话/旧服务配置遗留（现场：解锁报
                    // Unable to fetch ServerConfig）。别让一个坏 daemon 把用户
                    // 卡死：回落 CLI 再试一次，CLI 才是登录态的权威来源。
                    #[cfg(windows)]
                    crate::win_popup::append_debug_log(
                        "hotkey_debug.log",
                        &format!("vault-serve-unlock-fail fallback=cli err={e}"),
                    );
                    cli_unlock_verified(op, &job)
                }
            },
            None => cli_unlock_verified(op, &job),
        },
        VaultOp::HelloUnlock => {
            // Hello 手势（弹系统确认框，阻塞等用户，后台线程里等）→ 读 DPAPI 会话 → 验活。
            if let Err(e) = crate::hello::verify("解锁 clipx 密码库") {
                return vault_err(op, format!(concat!(crate::hello::hello_name!(), " 没通过：{}"), e));
            }
            let Some(sess) = crate::hello::load_session(&job.data_dir) else {
                return vault_err(op, "没记住过这台设备：先用主密码解锁一次并打开记住设备".into());
            };
            let v = Vault::with_session(&job.exe, Some(sess));
            match v.status_info() {
                Ok((_, _, st)) if st == "unlocked" => {
                    // 会话活着 = 已登录态：serve 从此可用，清「启动即退」记账。
                    clipx_vault::serve::mark_serve_ok();
                    let session = v.clone_session().map(|s| s.to_string());
                    vault_ok(op, concat!("已用 ", crate::hello::hello_name!(), " 解锁").into(), session)
                }
                _ => {
                    // 会话过期/被服务端作废：忘掉，下次走主密码。
                    crate::hello::clear_session(&job.data_dir);
                    vault_err(op, "记住的会话已失效：用主密码解锁一次即可续上".into())
                }
            }
        }
        VaultOp::Lock => {
            // 内存会话逻辑线程启动时已清；serve lock 掉 daemon 会话（幂等），
            // 无 daemon 就 CLI lock 一下（失败忽略，旧语义：本地清了就算锁了）。
            if let Some(c) = serve_for(&job) {
                let _ = c.lock();
            } else {
                Vault::new(&job.exe).lock();
            }
            vault_ok(op, "vault 已锁定".into(), None)
        }
    }
}

/// 解锁核心（密码版）：登录/解锁弹窗的提交通道；
/// 调用方负责判空（弹窗内存态不消费，失败重试无需重输）。
fn vault_unlock_with_pw(
    state: &mut State,
    deps: &LogicDeps,
    pw: Zeroizing<String>,
) {
    if !begin_vault_op(state, deps, VaultOp::Unlock) {
        // 忙位兜底：弹窗路径前置查忙，正常到不了这里。
        push_vault_dialog(state, deps);
        return;
    }
    spawn_vault_op(
        deps,
        VaultOp::Unlock,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            password: pw,
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
}

/// 登录 / 解锁弹窗的模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultDialogMode {
    /// 步骤 1 = 邮箱 + 主密码（可展开自建服务器）；2FA 被拦时进步骤 2。
    Login,
    /// 单步：主密码（记住设备开着时优先 Windows Hello）。
    Unlock,
}

/// 登录/解锁弹窗的全部会话态（只进内存：主密码/验证码关窗即清，
/// 永不落盘/日志/快照之外的任何持久化——接替旧 WinState.vault_pw 的纪律）。
#[derive(Debug, Clone)]
pub struct VaultDialogState {
    pub open: bool,
    pub mode: VaultDialogMode,
    /// 登录步骤：1 = 账密；2 = 二次验证码（解锁恒 1）。
    pub step: u8,
    /// 账号邮箱（提交时落设置，开窗预填）。
    pub email: String,
    /// 主密码（内存 only：克隆提交进 Zeroizing；关闭/成功即清）。
    pub pw: String,
    /// 自建服务器地址（空 = 官方；提交时校验并落 bw 配置）。
    pub server: String,
    /// 展开「自建服务器」输入。
    pub show_server: bool,
    /// 二次验证方式：0 = 验证器 App，1 = 邮箱（YubiKey 不支持，提示里指路）。
    pub method: u8,
    /// 二次验证码（内存 only）。
    pub code: String,
    /// 弹窗内状态行（含忙态/错误原文；toast 不再重复轰炸）。
    pub status: String,
    pub status_warn: bool,
    /// 解锁报「还没登录」后：显示「改为登录」按钮。
    pub suggest_login: bool,
}

impl Default for VaultDialogState {
    fn default() -> Self {
        Self {
            open: false,
            mode: VaultDialogMode::Login,
            step: 1,
            email: String::new(),
            pw: String::new(),
            server: String::new(),
            show_server: false,
            method: 0,
            code: String::new(),
            status: String::new(),
            status_warn: false,
            suggest_login: false,
        }
    }
}

/// 打开登录/解锁弹窗（统一窗密码库组动作行入口）。
/// 首开按设置预填邮箱/服务器；2FA 重试后重开保留已填字段（少打一遍字）。
fn open_vault_dialog(state: &mut State, deps: &LogicDeps, mode: VaultDialogMode) {
    // 落点：剪贴板所在屏（弹窗可能已被调用方收起，靠 last_popup_center 兜底）。
    let anchor = popup_anchor();
    let hello_available = mode == VaultDialogMode::Unlock
        && crate::hello::hello_usable(&data_dir_of(deps));
    let first_open = !state.vault_dialog.open;
    {
        let d = &mut state.vault_dialog;
        if first_open {
            d.email = state.settings.vault_email.trim().to_string();
            // 服务器预填：设置里配过用设置；没配过但 bw 指向自建服务
            //（终端 bw config 过）用探活看到的真实地址——别让自建用户
            // 对着「空=官方」误以为要改服务器。
            d.server = {
                let s = state.settings.vault_server.trim();
                if s.is_empty() {
                    state.settings_win.vault_server_seen().to_string()
                } else {
                    s.to_string()
                }
            };
            d.method = 0;
            d.step = 1;
            d.pw.clear();
            d.code.clear();
        }
        d.mode = mode;
        d.open = true;
        d.status.clear();
        d.status_warn = false;
        d.suggest_login = false;
    }
    crate::vault_dialog::open(
        crate::vault_dialog::DialogInit {
            mode: if mode == VaultDialogMode::Unlock {
                "unlock"
            } else {
                "login"
            },
            step: state.vault_dialog.step,
            email: state.vault_dialog.email.clone(),
            server: state.vault_dialog.server.clone(),
            show_server: state.vault_dialog.show_server,
            hello_available,
            anchor,
        },
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

/// 关闭登录/解锁弹窗：主密码/验证码即刻清零（内存无残留），下次重开重预填。
fn close_vault_dialog(state: &mut State, deps: &LogicDeps) {
    {
        let d = &mut state.vault_dialog;
        d.open = false;
        d.pw.clear();
        d.code.clear();
        d.status.clear();
        d.status_warn = false;
        d.suggest_login = false;
    }
    crate::vault_dialog::hide();
    let _ = deps;
}

/// 弹窗态下发（忙位/步骤/状态行；字段值只在 open 时给，键入不回推防光标跳）。
fn push_vault_dialog(state: &State, deps: &LogicDeps) {
    if !state.vault_dialog.open {
        return;
    }
    crate::vault_dialog::push(crate::vault_dialog::DialogSnapshot {
        mode: if state.vault_dialog.mode == VaultDialogMode::Unlock {
            "unlock"
        } else {
            "login"
        },
        step: state.vault_dialog.step,
        busy: state.vault_busy,
        status: state.vault_dialog.status.clone(),
        status_warn: state.vault_dialog.status_warn,
        suggest_login: state.vault_dialog.suggest_login,
        show_server: state.vault_dialog.show_server,
        method: state.vault_dialog.method,
        hello_available: crate::hello::hello_usable(&data_dir_of(deps)),
    });
}

/// 弹窗内状态行（弹窗自己就是反馈面，不走 toast）。
fn dialog_status(state: &mut State, deps: &LogicDeps, msg: impl Into<String>, warn: bool) {
    state.vault_dialog.status = msg.into();
    state.vault_dialog.status_warn = warn;
    push_vault_dialog(state, deps);
}

/// 登录弹窗步骤 1（邮箱 + 主密码 [+ 自建服务器]）：
/// 全部通过进后台 Login job；2FA 被拦回弹窗步骤 2（主密码留在内存态不重输）。
fn dialog_login_step1(
    state: &mut State,
    deps: &LogicDeps,
) {
    if state.vault_busy {
        dialog_status(state, deps, "vault 操作进行中，稍候再试", true);
        return;
    }
    let email = state.vault_dialog.email.trim().to_string();
    if email.is_empty() {
        dialog_status(state, deps, "先填账号邮箱（登录 Bitwarden 用的邮箱）", true);
        return;
    }
    if !clipx_vault::valid_vault_email(&email) {
        dialog_status(state, deps, "邮箱格式不对（含 @ 且无空白）", true);
        return;
    }
    if state.vault_dialog.pw.trim().is_empty() {
        dialog_status(state, deps, "先输入主密码（只进内存，不保存）", true);
        return;
    }
    let server_raw = state.vault_dialog.server.trim().to_string();
    if !server_raw.is_empty() && !clipx_vault::valid_server_url(&server_raw) {
        dialog_status(
            state,
            deps,
            "服务器地址要 http(s):// 开头（留空 = 官方）",
            true,
        );
        return;
    }
    // 与当前配置不同才换服（2FA 重试不带：换服一次到位）。
    let target = if server_raw.is_empty() {
        clipx_vault::OFFICIAL_SERVER.to_string()
    } else {
        clipx_vault::normalize_server_url(&server_raw)
    };
    let current = {
        let n = clipx_vault::normalize_server_url(&state.settings.vault_server);
        if n.is_empty() {
            clipx_vault::OFFICIAL_SERVER.to_string()
        } else {
            n
        }
    };
    let apply_server = target != current;
    // 邮箱/服务器随提交落设置：下次开窗预填，主弹窗登录兜底路径同源。
    state.settings.vault_email = email.clone();
    if !server_raw.is_empty() || !state.settings.vault_server.trim().is_empty() {
        state.settings.vault_server = server_raw.clone();
    }
    if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
        // 预填保存失败不拦登录（内存值照用），只提示。
        dialog_status(state, deps, "设置保存失败（不影响本次登录）", true);
    }
    let _ = begin_vault_op(state, deps, VaultOp::Login);
    spawn_vault_op(
        deps,
        VaultOp::Login,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            email,
            password: Zeroizing::new(state.vault_dialog.pw.clone()),
            server: target,
            apply_server,
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
    push_vault_dialog(state, deps);
}

/// 登录弹窗步骤 2（验证方式 + 验证码）：带码重试 `bw login --method --code`。
/// 主密码复用步骤 1 的内存态（ Needs2fa 结果不消费它，无需重输）。
fn dialog_login_step2(
    state: &mut State,
    deps: &LogicDeps,
) {
    if state.vault_busy {
        dialog_status(state, deps, "vault 操作进行中，稍候再试", true);
        return;
    }
    let code = state.vault_dialog.code.trim().to_string();
    if code.is_empty() {
        dialog_status(state, deps, "先输入验证码", true);
        return;
    }
    let email = state.vault_dialog.email.trim().to_string();
    if email.is_empty() || state.vault_dialog.pw.trim().is_empty() {
        // 步骤 2 正常拿不到密码（Done 臂清空过 = 异常态）：退回步骤 1 重来。
        state.vault_dialog.step = 1;
        dialog_status(state, deps, "会话已失效：重新输入主密码", true);
        return;
    }
    let _ = begin_vault_op(state, deps, VaultOp::Login);
    spawn_vault_op(
        deps,
        VaultOp::Login,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            email,
            password: Zeroizing::new(state.vault_dialog.pw.clone()),
            method: Some(state.vault_dialog.method),
            code: Some(code),
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
    push_vault_dialog(state, deps);
}

/// 步骤 2 邮箱方式「发送验证码」：codeless `--method 1` 尝试，bw 先发码
/// 再等 stdin（已关必然失败）——`EmailSent` 分类回弹窗提示查收。
fn dialog_send_email_code(
    state: &mut State,
    deps: &LogicDeps,
) {
    if state.vault_busy {
        dialog_status(state, deps, "vault 操作进行中，稍候再试", true);
        return;
    }
    let email = state.vault_dialog.email.trim().to_string();
    if email.is_empty() || state.vault_dialog.pw.trim().is_empty() {
        state.vault_dialog.step = 1;
        dialog_status(state, deps, "会话已失效：重新输入主密码", true);
        return;
    }
    let _ = begin_vault_op(state, deps, VaultOp::Login);
    spawn_vault_op(
        deps,
        VaultOp::Login,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            email,
            password: Zeroizing::new(state.vault_dialog.pw.clone()),
            method: Some(1),
            code: None,
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
    push_vault_dialog(state, deps);
}

/// 解锁弹窗提交：主密码（内存态克隆提交，失败重试无需重输）。
fn dialog_unlock(state: &mut State, deps: &LogicDeps) {
    if state.vault_busy {
        dialog_status(state, deps, "vault 操作进行中，稍候再试", true);
        return;
    }
    if state.vault_dialog.pw.trim().is_empty() {
        dialog_status(state, deps, "先输入主密码（只进内存，不保存）", true);
        return;
    }
    vault_unlock_with_pw(state, deps, Zeroizing::new(state.vault_dialog.pw.clone()));
    push_vault_dialog(state, deps);
}

/// Windows Hello 快速解锁（记住设备后可用；主密码不参与）。
/// 系统确认框是阻塞等的，后台线程里跑，逻辑线程不冻。
fn hello_unlock_flow(state: &mut State, deps: &LogicDeps,
    ) {
    if !begin_vault_op(state, deps, VaultOp::HelloUnlock) {
        return;
    }
    // 完成后顺手刷弹窗（和密码解锁同一待遇）。
    state.vault_refresh_popup = true;
    spawn_vault_op(
        deps,
        VaultOp::HelloUnlock,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            password: Zeroizing::new(String::new()),
            ..Default::default()
        },
    );
}

/// 「登出」：内存会话/缓存/密码框启动即清（旧语义：无论成败），服务端登出后台跑。
fn vault_logout_flow(state: &mut State, deps: &LogicDeps,
    ) {
    if !begin_vault_op(state, deps, VaultOp::Logout) {
        return;
    }
    let exe = state.vault.exe().to_path_buf();
    state.vault = Vault::new(&exe);
    state.vault_cache = VaultCache::default();
    // 登出=忘掉设备：记住的会话一并删（否则残留钥匙开不了门还占着坑）。
    // 登录/解锁弹窗若开着（理论上不会，防御）：字段一并清。
    if state.vault_dialog.open {
        close_vault_dialog(state, deps);
    }
    crate::hello::clear_session(&data_dir_of(deps));
    push_vault(state, deps);
    spawn_vault_op(
        deps,
        VaultOp::Logout,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe,
            password: Zeroizing::new(String::new()),
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
}

/// 「同步」：无会话直接说；有会话后台跑（单发，跑完前按钮置灰）。
fn vault_sync_flow(state: &mut State, deps: &LogicDeps,
    ) {
    let session = state.vault.clone_session();
    if session.is_none() {
        notify_error(state, deps, "先解锁再同步");
        return;
    }
    if !begin_vault_op(state, deps, VaultOp::Sync) {
        return;
    }
    spawn_vault_op(
        deps,
        VaultOp::Sync,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe: state.vault.exe().to_path_buf(),
            session,
            password: Zeroizing::new(String::new()),
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
}

/// 「锁定」：内存会话/缓存/密码框启动即清（旧语义：无论成败），`bw lock` 后台跑。
/// 弹窗左下角按钮的已解锁态也走这里（一键锁库）。
fn vault_lock_flow(state: &mut State, deps: &LogicDeps,
    ) {
    if !begin_vault_op(state, deps, VaultOp::Lock) {
        return;
    }
    // 锁定即隐私闭环：先关填充下拉窗与待开请求，再清会话/缓存。
    fill_hide(state, deps);
    let exe = state.vault.exe().to_path_buf();
    state.vault = Vault::new(&exe);
    state.vault_cache = VaultCache::default();
    // 解锁弹窗开着时锁定（防御组合）：关弹窗清字段。
    if state.vault_dialog.open {
        close_vault_dialog(state, deps);
    }
    push_vault(state, deps);
    spawn_vault_op(
        deps,
        VaultOp::Lock,
        VaultJob {
            data_dir: data_dir_of(deps),
            exe,
            password: Zeroizing::new(String::new()),
            remember: state.settings.vault_hello_remember,
            ..Default::default()
        },
    );
}

/// 列表行：路由 id + 载荷（Step 4）。
///
/// 路由一律看 `id`；`meta.id` 仅 Db 行有效（= 入库 id，供 store/thumb/
/// Preview 管道），Ext 行沿用 legacy 负值、永不进上述管道。Slint 行 id（i32）
/// 由 [`ui_legacy_id`] 换算，与历史值逐字节一致。
#[derive(Debug, Clone)]
pub(crate) struct ListItem {
    pub id: ItemId,
    pub meta: EntryMeta,
}

/// 快捷短语下标（`Ext("phrases", n)`）。其它命名空间返回 None（未来 vault 等）。
fn phrase_idx(id: ItemId) -> Option<usize> {
    match id {
        ItemId::Ext("phrases", n) => Some(n as usize),
        _ => None,
    }
}

/// Slint 行 id（i32）：Db 原值直转；短语沿用 legacy 负值；未知命名空间归 0。
/// 与 Step 4 之前的值逐字节一致（快照/录制无感）。
fn ui_legacy_id(item: &ListItem) -> i32 {
    match item.id {
        ItemId::Db(id) => id as i32,
        ItemId::Ext("phrases", n) => phrase_entry_id(n as usize) as i32,
        // 占位行：每槽一个互不相同的负数 id（GPUI 行元素 id 不能撞）。
        ItemId::Ext("ph", n) => -(1_500_000_000i64 + n as i64) as i32,
        ItemId::Ext(_, _) => 0,
    }
}

/// 浏览态单页条数：首屏、滚动补页、拖动跳页共用。200 条约 20+ 屏（视口 ~18 行），
/// 足以摊薄一次往返，又不会像旧版那样一呼出就把 max_items 全量读进来。
const BROWSE_PAGE_SIZE: i64 = 200;

/// 浏览态占位行：`state.items` 里「位置已知、内容还没取」的槽位。
/// `Ext("ph", slot)` 的 slot = 该槽位在历史段里的 0 基偏移（= DB 的 OFFSET）。
fn placeholder_item(slot: usize) -> ListItem {
    ListItem {
        id: ItemId::Ext("ph", slot as u64),
        meta: EntryMeta {
            id: -(slot as i64) - 1_000_000_000,
            kind: EntryKind::Text,
            preview: String::new(),
            pinned: false,
            created_ms: 0,
            source_app: String::new(),
            use_count: 0,
            last_used_ms: 0,
        },
    }
}

/// 占位行判定。
fn is_placeholder(it: &ListItem) -> bool {
    matches!(it.id, ItemId::Ext("ph", _))
}

/// 浏览态滑动窗口（仅「空查询 + 时间序」走 list_page / list_page_at）。
///
/// `state.items` 的长度恒等于**总行数**（vault 建议行 + 历史段总槽位 + 快捷短语行）：
/// 已取到的槽位放真实行，没取到的放占位行。这样列表总高度 = 真实总量，滚动条滑块、
/// `End` 键、Alt 轮选、`first_visible` 都是绝对坐标，下标语义与整取版完全一致。
/// 「拖动滚动条 / 滚到未取区间 / 键盘逼近」只负责把占位槽位填实（`fill_browse_range`）。
#[derive(Default)]
struct BrowsePaging {
    /// 当前 `state.items` 的历史段是否走窗口模型（false = 走旧的整取路径）。
    active: bool,
    /// 历史段在 `state.items` 里的起点（前面可能有 vault 建议行，插在 0）。
    db_start: usize,
    /// 历史段里已填充到的绝对终点（不含）：`db_start..loaded_end` 都是真实行。
    loaded_end: usize,
    /// 历史段总槽位数 = min(DB 总行数, max_items)，含未加载占位。
    total: usize,
    /// 过滤口径下的置顶数（页头展示用，只查一次不逐行扫）。
    pinned: usize,
}

impl BrowsePaging {
    fn loaded(&self) -> usize {
        self.loaded_end.saturating_sub(self.db_start).min(self.total)
    }
}

/// 通用 Windows「文本输入会话」：无真实 caret 的宿主（自绘/Flutter/Qt 等）用
/// 「最近左键落点 + 正在打字」决定浮窗位置与显隐，不再按应用布局估输入框。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy)]
struct TextInputSession {
    fg: isize,
    click_x: i32,
    click_y: i32,
    click_at: std::time::Instant,
    last_activity: std::time::Instant,
}

/// 键盘停止输入后会话的闲置上限：超过即视为离开输入状态（防止界面静止时
/// HUD 永久钉在旧位置）。
#[cfg(any(windows, target_os = "macos"))]
const TEXT_SESSION_IDLE: std::time::Duration = std::time::Duration::from_secs(120);

/// 只读宿主「选区会话」：鼠标拖选/双击选词后 Ctrl+C 复制了文本，队列 HUD
/// 以选区收笔点为锚点展示（没有输入框/caret 也能看到 HUD，并跟到下一次选区复制）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy)]
struct SelectionHudSession {
    fg: isize,
    /// 选区收笔点（物理像素）；HUD 与点击会话同口径，在锚点下方偏 8px 抬升。
    x: i32,
    y: i32,
    /// 最近一次确认「选区复制」的时刻（决定会话闲置上限）。
    at: std::time::Instant,
    /// 产生该选区的左键抬手时刻：与 `last_click_stamp` 对齐，之后点别处即失效。
    click_at: std::time::Instant,
}

/// 选区收笔到剪贴板文本变更之间允许的最大间隔：用户可能选好后读一会儿才 Ctrl+C。
#[cfg(any(windows, target_os = "macos"))]
const SELECTION_COPY_FRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// 选区 HUD 会话闲置上限：复制后停留多久；期间无新选区复制则视为离开。
#[cfg(any(windows, target_os = "macos"))]
const SELECTION_HUD_IDLE: std::time::Duration = std::time::Duration::from_secs(120);

struct State {
    query: String,
    /// 搜索框「整串选中」：`Ctrl+A` 置位，之后的输入/退格替换整串。
    /// 没有逐字符光标（`←/→` 是列表翻页），所以选区只能是「全选或不选」，
    /// 见 `docs/KEYMAP.md` §5 与 `edit.rs`。
    query_sel: bool,
    /// 搜索框撤销/重做栈（`Ctrl+Z` / `Ctrl+Y`）。
    history: crate::edit::History,
    filter: Option<EntryKind>,
    items: Vec<ListItem>,
    selected: usize,
    visible: bool,
    preview_open: bool,
    preview: Option<PreviewData>,
    /// 当前预览内容所属条目（meta.id）：只有同一文件条目重载才保留多文件下标，
    /// 鼠标切到另一条 Files 时绝不能沿用上一条目的 file_paths（否则会一直重载旧文件）。
    preview_item_id: Option<i64>,
    /// 预览正文 TextInput 聚焦中：键盘走 Slint 原生（选区/复制），钩子只留 Esc/Enter。
    preview_text_focused: bool,
    /// 图上 OCR 选区（归一化有序矩形）：松开不清，右键/复制条/Ctrl+C 才拷；
    /// 切条/关预览/隐藏时清。
    preview_sel: Option<[f32; 4]>,
    /// 阅读序选区文本（GPUI 拖选提交）；优先于矩形命中拼接。
    preview_sel_text: Option<String>,
    /// 链接预览元数据（按 URL 对齐当前预览正文）。
    link_meta: Option<crate::link_meta::LinkMeta>,
    link_meta_url: String,
    link_meta_loading: bool,
    /// 预览异步代际：方向键连按时丢弃过期解码。
    preview_gen: u64,
    /// 预览条目序号（Slint 重置缩放）。
    preview_seq: u32,
    /// 本条预览已向 worker 要过高清（切条/reload 清掉）。
    preview_hires_requested: bool,
    /// 预览图还在路上：选中已切走，UI 显示加载中。
    preview_loading: bool,
    /// entry_id → 行内缩略图像素（仅解码一次；图片条数受 max_image_items 上限约束）
    thumb_cache: HashMap<i64, ImageData>,
    /// 后台正在解的缩略图，避免滚轮重复 spawn。
    thumb_inflight: HashSet<i64>,
    /// 弹窗隐藏时刻（空闲 trim 的计时锚点）
    hidden_at: Option<std::time::Instant>,
    /// 最近一次显示时刻（失焦关闭宽限期，避免 TOPMOST 刚 show 就误关）
    shown_at: Option<std::time::Instant>,
    /// 右键上下文菜单：是否打开 / 作用于哪一行
    menu_open: bool,
    menu_index: i32,
    /// Alt 在 FIFO/LIFO 或队列非空时开批量菜单（对齐 WPF BatchMenuPopup）
    menu_batch: bool,
    /// 键盘高亮的菜单行
    menu_hl: usize,
    /// 打开菜单时冻结的条目（label, action, danger）
    menu_rows_cache: Vec<(String, String, bool)>,
    /// Menu 键路径：本次 push 需在 Slint 侧按索引计算菜单位置（右键路径不需要）
    menu_keyboard_pending: bool,
    last_click_idx: Option<usize>,
    last_click_at: Option<std::time::Instant>,
    last_paste_at: Option<std::time::Instant>,
    /// FIFO/LIFO 队列（entry id，队首在 [0]）
    batch_queue: Vec<ItemId>,
    /// 「只看队列」视图：列表只显示队列条目，按粘贴顺序排列。
    queue_view: bool,
    /// 队列 HUD 当前是否认为自己在显示（槽位状态；窗口实体另有一份）。
    queue_hud_shown: bool,
    /// 上次推送的 HUD 指纹：内容没变就不重复推帧（OCR 回填时事件很密）。
    queue_hud_sig: String,
    /// HUD 锚点缓存（插入点解析有成本，短时间内复用）。
    queue_hud_ax: i32,
    queue_hud_ay: i32,
    queue_hud_resolved_at: Option<std::time::Instant>,
    /// 隐藏态「试试能不能回来」的节流时刻（避免无焦点时每 200ms 跑一次锚点探测）。
    queue_hud_probe_at: Option<std::time::Instant>,
    /// 行内补全浮窗当前的实际窗口矩形（物理像素）：队列 HUD 贴到它左侧、上下居中。
    inline_rect: Option<(i32, i32, i32, i32)>,
    /// 本次 Alt 按下期间用过 Alt+点击入队：松开 Alt 时不要当成「Alt 轻点」去开菜单。
    alt_click_used: bool,
    /// 密码库会话（内存会话，解锁 UI 落地前靠启动环境 `BW_SESSION`）。
    vault: Vault,
    /// 密码库查询缓存（精确 query 命中 + TTL，避免每键 spawn）。
    vault_cache: VaultCache,
    /// 面板主键+Tab：只显示快捷短语
    phrase_only: bool,
    /// 内容型软过滤：code / link / color（在文本类结果上再筛）。
    soft_filter: Option<&'static str>,
    /// 加成/编辑短语浮层
    phrase_edit: Option<PhraseEdit>,
    /// 编辑文本侧栏
    text_edit: Option<TextEdit>,
    /// 弹窗钉住（粘贴/点外不关；与条目置顶分开）
    window_pinned: bool,
    /// 多选锚点（Shift+↑↓ / Shift+单击的固定端，含 selected）
    sel_anchor: usize,
    /// 实际选中下标（列表顺序）。空则视为仅 selected。
    sel_set: BTreeSet<usize>,
    /// 当前列表首个可见行（WPF `_firstVisibleIndex`；序号 1–9 相对此行）
    first_visible: usize,
    /// 推送给 Slint 的切片基址（窗口虚拟化：rows=[row_base,row_base+len)）
    row_base: usize,
    /// 切片右开区间（与 row_base 一起判断滚轮是否仍在当前窗口内）
    row_end: usize,
    /// 上次 Toggle 时刻：按住热键时 WM_HOTKEY 连发，200ms 内去抖，
    /// 否则开关乱闪、终态随机（"再按一次不隐藏"的主因之一）
    last_toggle_at: Option<std::time::Instant>,
    /// 下一次 show_popup 的指定锚点（悬浮球呼出用，用一次即清）。
    popup_anchor_once: Option<(i32, i32)>,
    /// 连打轮选中（issue #5）：至少轮过一次，修饰键松开即粘贴当前条并关窗。
    /// 会话态，随显隐切换清零（show/hide_popup 复位）。
    cycle_active: bool,
    /// 上次轮选时刻：压住键不松的 typematic 连发限速 120ms，手动连打不受影响
    last_cycle_at: Option<std::time::Instant>,
    /// Del 二次确认
    pending_delete: Option<ItemId>,
    /// 预览解码缓存（id → 完整 PreviewData）：来回切图不反复解码，命中零 DB 零解码
    preview_cache: HashMap<i64, PreviewData>,
    /// 多图文件：路径 → 已解码预览（左右切图命中则零 IO）
    file_preview_cache: HashMap<String, ImageData>,
    /// 多图预览底部缩略图条（按路径列表缓存，切图不重解）。
    preview_gallery: Vec<ImageData>,
    preview_gallery_key: Vec<String>,
    /// 单预览 worker 投递口（最新优先，替代每导航一起线程）
    preview_loader: PreviewLoader,
    /// 输入去抖：Some(t) 表示 query 已变但列表还没刷（t 为最后一次输入时刻）
    query_dirty_at: Option<std::time::Instant>,
    /// 上次全量刷新的时刻（去抖比较用）
    last_refresh_at: Option<std::time::Instant>,
    /// 来源应用筛选
    source_filter: Option<String>,
    /// 搜索会话缓存（增量复用）：query 扩展时内存过滤上轮完整结果集，
    /// 不再每键全量扫 DB（见 `session_reusable`）。
    search_session: SearchSession,
    /// 浏览态分页状态（见 `BrowsePaging`）。
    browse: BrowsePaging,
    /// 选区复制刚入库：一次性飞入动画令牌（id + 预览文案）。
    pending_list_insert: Option<(i64, String)>,
    /// 托盘清空两段确认的武装时刻
    clear_armed_at: Option<std::time::Instant>,
    /// 快速查找会话状态（M4）
    qf: crate::explorer_quickfind::QfPlugin,
    /// 文件夹跳转 Picker 状态（M5d）
    fj: crate::filejump::FjState,
    /// 生效中的设置（唯一真相源；设置窗口保存后更新此处）
    settings: Settings,
    /// 状态栏/托盘一次性提示（关于、导出、更新）
    notice: String,
    /// 提示条是否正在显示
    toast_visible: bool,
    /// 提示条自动收起时刻（None = 常驻，等流程自己收，如下载中）
    toast_hide_at: Option<std::time::Instant>,
    /// 「修复剪贴板」两段确认：上次报告的普通占用者（pid + 报告时刻）。
    /// 30 秒内再点一次同一占用者才强杀，避免一键误杀用户正在用的程序。
    clip_repair_armed: Option<(u32, std::time::Instant)>,
    /// 设置窗口草稿态（Phase A）
    settings_win: crate::settings_win::WinState,
    /// 老版 WPF 现状（迁移收尾：「设置 → 关于」页展示与停用入口）。
    /// None = 没检测到老版（或还没检完）。
    legacy_wpf: Option<LegacyWpfUi>,
    /// 呼出时的粘贴目标：Windows 为前台 HWND，macOS 为前台应用 pid，其余平台恒 0。
    foreground_at_show: isize,
    /// 通用文本输入会话（最近点击落点 + 最近文本活动）。
    #[cfg(any(windows, target_os = "macos"))]
    text_session: Option<TextInputSession>,
    /// 只读选区会话（鼠标选词复制 → HUD 跟随选区收笔点）。
    #[cfg(any(windows, target_os = "macos"))]
    selection_session: Option<SelectionHudSession>,
    /// 队列 HUD 的真实 caret 探测记账：同一个前台窗探测 miss 后短暂退避，
    /// 避免在无 caret 的原生宿主里每 200ms 都等满 UIA 超时。
    #[cfg(any(windows, target_os = "macos"))]
    caret_probe_fg: isize,
    #[cfg(any(windows, target_os = "macos"))]
    caret_probe_miss_until: Option<std::time::Instant>,
    /// 行内补全 buffer 与小窗态（实验性，默认关）
    inline_buffer: String,
    inline_items: Vec<crate::inline::InlineItem>,
    inline_selected: usize,
    /// 行内开窗切片起点（绝对下标；滚动跟随选中行，鼠标点击按此换算）。
    inline_offset: usize,
    inline_visible: bool,
    /// 光标右上角的单行补全提示卡（ghost 的新形态；↓ 展开成列表）。
    inline_preview_on: bool,
    inline_fg: isize,
    /// show 时算好的锚点：存量更新节流跟随，不再每键跑全量探测
    inline_ax: i32,
    inline_ay: i32,
    /// 上次锚点解析时刻：可见期间按探测耗时自适应节流跟随光标
    inline_resolved_at: std::time::Instant,
    /// 上次 inline 锚点探测耗时（ms）：用来决定跟随节流档位（快宿主跟得紧，慢宿主退避）。
    inline_anchor_cost_ms: u32,
    /// 插件管理窗口左侧导航选中（统一序号；只存不落盘，重开保持）。
    plugin_selected: usize,
    /// 统一设置窗口是否打开（Slint Weak::upgrade 有创建线程亲和性，
    /// 逻辑线程直接 upgrade 恒返回 None，故开/关状态用本位跟踪，
    /// 置位于 PluginWindowReady / PluginClose，见对应臂）。
    plugin_open: bool,
    /// 新手引导当前模式（None = 未打开）与步骤下标（会话态，不落盘）。
    onboarding_mode: Option<crate::onboarding::Mode>,
    onboarding_step: usize,
    /// 引导页队列「试用」会话态：空 = 未试用；"Fifo" / "Lifo" = 正在试用该模式。
    /// 离开引导、结束试用或切到另一个试用模式时自动还原，避免把试用态留给用户。
    onb_trial_mode: String,
    /// 试用前的批量队列模式（结束试用时还原）。
    onb_trial_prev: String,
    /// 试用示例条目是否由引导注入（结束时清空，不污染用户原有队列）。
    onb_trial_injected: bool,
    /// 短语编辑器选中行（统一窗口侧）。
    plugin_phrase_index: usize,
    /// 统一窗口清空历史两段确认武装位。
    plugin_clear_armed: bool,
    /// 统一窗口清理非固定历史两段确认武装位（与上面独立，issue #4）。
    plugin_clear_unpinned_armed: bool,
    /// 进程拾取列表（统一窗口排除应用区）。
    plugin_procs: Vec<String>,
    /// 进程拾取选中下标（统一窗口侧）。
    plugin_proc_index: usize,
    /// 进程拾取加载中（防重复枚举）。
    plugin_procs_loading: bool,
    /// 老版迁移停用动作进行中（统一窗口侧）。
    plugin_legacy_busy: bool,
    /// vault 状态代际号：开窗异步探活与同步刷新竞速时，旧结果不覆盖新状态。
    vault_status_gen: u64,
    /// vault 后台操作进行中（应用/登录/登出/同步/解锁/锁定单发；
    /// 进行中按钮置灰，状态行显示"运行中…"，用户不用对着 frozen 干等）。
    vault_busy: bool,
    /// 密码库只读自检进行中（与真实 vault 操作互斥，防连点）。
    vault_check_busy: bool,
    /// 忙时弹窗页脚短文案（`VaultOp::short_label`；空闲时清空）。
    vault_busy_label: String,
    /// vault 最近一次操作结果（成功/失败原文），常驻显示在密码库组行里，
    /// toast 4.5 秒就收，这个不收。
    vault_msg: String,
    /// Vault 自动填充武装（热键 `VaultShow` 呼出置 true，一次填充后清零；
    /// 经普通呼出（Toggle/WinV）打开恒为 false，走密码单填通道；
    /// Alt+回车可显式武装，底栏常显当前口径）。
    /// 放在 State 而不放钩子原子量：它是"本次会话"语义，随显隐切换清零
    /// （钩子 armed 跨会话残留的教训，见 keyboard_hook::set_visible 注释）。
    vault_autotype: bool,
    /// Vault 热键上次触发时刻（WM_HOTKEY 按住连发去抖，与 Toggle 的表分开记）。
    vault_show_at: Option<std::time::Instant>,
    /// 自动锁定最近一次触发时刻（失败/状态未刷新时 60s 内不重复触发）。
    vault_autolock_cooldown_at: Option<std::time::Instant>,
    /// 钥匙按钮当前态（show + 锚点；探针重复投递去重 + 跟随移动用）。
    vaultkey_state: (bool, i32, i32),
    /// 账号填充下拉窗会话态（独立于主弹窗；贴输入框下沿）。
    /// `items` 是本次会话的候选全量（VaultItem 克隆，只读元数据无秘密）；
    /// `filter` 是下拉窗可见期间镜像的键入串（键照常进输入框，这里只镜像）。
    fill_visible: bool,
    fill_items: Vec<VaultItem>,
    fill_selected: usize,
    fill_filter: String,
    /// 下拉窗打开时的输入框矩形（物理像素，探针侧来源）与前台上下文。
    fill_rect: Option<(i32, i32, i32, i32)>,
    fill_ctx: VaultCtx,
    /// 等待建议回填后开窗（VaultFillOpen/自动出现走后台拉取，不堵逻辑线程）。
    fill_pending_open: bool,
    /// pend 起源：true=探针自动出现（≥2 分门控），false=钥匙/热键手动（不设限）。
    fill_pending_auto: bool,
    /// pend 发起时刻（拉取静默失败即永无回填；超 10s 的回填不再开窗）。
    fill_pending_at: Option<std::time::Instant>,
    /// 焦点短暂离开输入框后的延迟隐藏时刻（350ms 去抖；回来即取消）。
    fill_hide_at: Option<std::time::Instant>,
    /// Esc 手动关窗时刻（5s 内不再自动弹出；误弹点 Esc 即藏一次）.
    fill_esc_at: Option<std::time::Instant>,
    /// 锁态直开（锁定时无需拉取，直接开窗；解锁成功后重拉）。
    fill_locked: bool,
    /// 弹窗发起的 vault 操作完成了且弹窗还开着：Done 臂里顺手刷一次列表。
    vault_refresh_popup: bool,
    /// 登录/解锁弹窗会话态（内存 only：主密码/验证码关窗即清，
    /// 永不落盘/日志；接替旧 WinState.vault_pw 的纪律）。
    vault_dialog: VaultDialogState,
}

/// 老版 WPF 的 UI 态（只放要显示给用户看的字段）。
#[derive(Debug, Clone, Default)]
pub struct LegacyWpfUi {
    /// 老版主程序路径（提示用户从哪儿卸载）。
    pub exe: Option<String>,
    /// 是否仍有自启项（决定「停用自启」按钮是否可用）。
    pub has_autostart: bool,
    /// 老版进程当前是否在跑。
    pub running: bool,
}

impl State {
    fn new(deps: &LogicDeps, preview_tx: std::sync::mpsc::Sender<PreviewReq>) -> Self {
        Self {
            query: String::new(),
            query_sel: false,
            history: crate::edit::History::default(),
            filter: None,
            items: Vec::new(),
            selected: 0,
            visible: false,
            preview_open: false,
            preview: None,
            preview_item_id: None,
            preview_text_focused: false,
            preview_sel: None,
            preview_sel_text: None,
            link_meta: None,
            link_meta_url: String::new(),
            link_meta_loading: false,
            preview_gen: 0,
            preview_seq: 0,
            preview_hires_requested: false,
            preview_loading: false,
            thumb_cache: HashMap::new(),
            thumb_inflight: HashSet::new(),
            // 启动即进入空闲计时：弹窗从未弹出的会话（迁移 OCR 回填突发后）
            // 也要周期性 trim，避免分配器滞留的工作集虚高
            hidden_at: Some(std::time::Instant::now()),
            shown_at: None,
            menu_open: false,
            menu_index: -1,
            menu_batch: false,
            menu_hl: 0,
            menu_rows_cache: Vec::new(),
            menu_keyboard_pending: false,
            last_click_idx: None,
            last_click_at: None,
            last_paste_at: None,
            batch_queue: Vec::new(),
            queue_view: false,
            queue_hud_shown: false,
            queue_hud_sig: String::new(),
            queue_hud_ax: 0,
            queue_hud_ay: 0,
            queue_hud_resolved_at: None,
            queue_hud_probe_at: None,
            inline_rect: None,
            alt_click_used: false,
            // 启动环境 BW_SESSION（终端 bw unlock --raw 后导出）优先，
            // 否则空会话（`bw ` 显示锁定提示行）。路径经内建包解析。
            vault: {
                let exe = resolve_vault_exe(&deps.settings, &deps.settings_path);
                Vault::open_env(exe.clone()).unwrap_or_else(|| Vault::new(exe))
            },
            vault_cache: VaultCache::default(),
            phrase_only: false,
            soft_filter: None,
            phrase_edit: None,
            text_edit: None,
            window_pinned: false,
            sel_anchor: 0,
            sel_set: BTreeSet::new(),
            first_visible: 0,
            row_base: 0,
            row_end: 0,
            last_toggle_at: None,
            popup_anchor_once: None,
            cycle_active: false,
            last_cycle_at: None,
            pending_delete: None,
            preview_cache: HashMap::new(),
            file_preview_cache: HashMap::new(),
            preview_gallery: Vec::new(),
            preview_gallery_key: Vec::new(),
            preview_loader: PreviewLoader { tx: preview_tx },
            query_dirty_at: None,
            last_refresh_at: None,
            source_filter: None,
            search_session: SearchSession::default(),
            browse: BrowsePaging::default(),
            pending_list_insert: None,
            notice: String::new(),
            toast_visible: false,
            toast_hide_at: None,
            clip_repair_armed: None,
            clear_armed_at: None,
            qf: crate::explorer_quickfind::QfPlugin::default(),
            fj: crate::filejump::FjState::default(),
            settings: deps.settings.clone(),
            settings_win: {
                let mut win = crate::settings_win::WinState::default();
                #[cfg(feature = "ocr-rapid")]
                {
                    let dir = crate::ocr_pack::models_dir(&deps.settings_path);
                    win.set_ocr_models_ready_at_boot(clipx_ocr::rapid::models_ready(&dir));
                }
                win
            },
            legacy_wpf: None,
            foreground_at_show: 0,
            #[cfg(any(windows, target_os = "macos"))]
            text_session: None,
            #[cfg(any(windows, target_os = "macos"))]
            selection_session: None,
            #[cfg(any(windows, target_os = "macos"))]
            caret_probe_fg: 0,
            #[cfg(any(windows, target_os = "macos"))]
            caret_probe_miss_until: None,
            inline_buffer: String::new(),
            inline_items: Vec::new(),
            inline_selected: 0,
            inline_offset: 0,
            inline_visible: false,
            inline_preview_on: false,
            inline_fg: 0,
            inline_ax: 0,
            inline_ay: 0,
            inline_resolved_at: std::time::Instant::now(),
            inline_anchor_cost_ms: 0,

            plugin_selected: 0,
            plugin_open: false,
            onboarding_mode: None,
            onboarding_step: 0,
            onb_trial_mode: String::new(),
            onb_trial_prev: String::new(),
            onb_trial_injected: false,
            plugin_phrase_index: 0,
            plugin_clear_armed: false,
            plugin_clear_unpinned_armed: false,
            plugin_procs: Vec::new(),
            plugin_proc_index: 0,
            plugin_procs_loading: false,
            plugin_legacy_busy: false,
            vault_status_gen: 0,
            vault_busy: false,
            vault_check_busy: false,
            vault_busy_label: String::new(),
            vault_msg: String::new(),
            vault_autotype: false,
            vault_show_at: None,
            vault_autolock_cooldown_at: None,
            vaultkey_state: (false, 0, 0),
            fill_visible: false,
            fill_items: Vec::new(),
            fill_selected: 0,
            fill_filter: String::new(),
            fill_rect: None,
            fill_ctx: VaultCtx::default(),
            fill_pending_open: false,
            fill_pending_auto: false,
            fill_pending_at: None,
            fill_hide_at: None,
            fill_locked: false,
            fill_esc_at: None,
            vault_refresh_popup: false,
            vault_dialog: VaultDialogState::default(),
        }
    }

}

#[derive(Clone, Debug)]
struct PreviewData {
    has_image: bool,
    image: ImageData,
    text: String,
    info: String,
    /// JSON 等结构化文本用等宽字体。
    mono: bool,
    /// 多文件条目当前预览的文件下标（文件条目专用；单条/图条为空）。
    file_paths: Vec<String>,
    file_idx: usize,
    /// OCR 行框（P1a：行列表单击复制；P1b 图上叠加层复用同一数据）。
    ocr_lines: Vec<OcrLineView>,
    /// 图片二维码识别结果（内容 + 归一化外接框；无码为空）。
    qr: Vec<clipx_ocr::qr::QrCode>,
    /// 结构化文档富预览模型（交给 xdoc-gpui 原生绘制）。
    preview_doc: Option<clipx_doc::RichDoc>,
    /// 富预览对应源文件路径。
    preview_doc_path: String,
}

/// OCR 行（预览链路内 transmitted；坐标归一化 0-1，相对原图）。
/// 词框存库也进视图（图上高亮/点选/框选的粒度）。
#[derive(Clone, Debug)]
pub struct OcrLineView {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub words: Vec<OcrWordView>,
}

/// OCR 词（中文 1-3 字约等于按字选；拉丁按词）。
#[derive(Clone, Debug)]
pub struct OcrWordView {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// OCR 引擎带框结果 → 预览行框视图（空格/窗格按需识别路径复用）。
pub(crate) fn ocr_view_lines_from_detailed(lines: &[clipx_ocr::OcrLine]) -> Vec<OcrLineView> {
    lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .map(|l| OcrLineView {
            text: l.text.clone(),
            x: l.x.clamp(0.0, 1.0),
            y: l.y.clamp(0.0, 1.0),
            w: l.w.clamp(0.0, 1.0 - l.x.clamp(0.0, 1.0)),
            h: l.h.clamp(0.0, 1.0 - l.y.clamp(0.0, 1.0)),
            words: l
                .words
                .iter()
                .filter(|w| !w.text.trim().is_empty())
                .map(|w| OcrWordView {
                    text: w.text.clone(),
                    x: w.x.clamp(0.0, 1.0),
                    y: w.y.clamp(0.0, 1.0),
                    w: w.w.clamp(0.0, 1.0 - w.x.clamp(0.0, 1.0)),
                    h: w.h.clamp(0.0, 1.0 - w.y.clamp(0.0, 1.0)),
                })
                .collect(),
        })
        .collect()
}

/// 从已解码预览图识别二维码（快速、无额外 IO；大图在预览解码时已按宽度缩放）。
pub(crate) fn qr_codes_for_image(image: &ImageData) -> Vec<clipx_ocr::qr::QrCode> {
    if image.w == 0 || image.h == 0 {
        return Vec::new();
    }
    clipx_ocr::qr::decode_rgba(image.w, image.h, image.bytes())
}

struct PhraseEdit {
    content: String,
    buffer: String,
}

struct TextEdit {
    id: i64,
    buffer: String,
}

pub fn spawn(
    deps: LogicDeps,
    evt_rx: Receiver<AppEvt>,
) -> anyhow::Result<()> {
    std::thread::Builder::new()
        .name("clipx-logic".into())
        .spawn(move || {
            // 单预览 worker：导航再快也只有一个解码在跑，新的顶掉旧的。
            // 无界 channel 只装小请求（meta+设置快照），收到后吸干只留最新。
            let (preview_tx, preview_rx) = std::sync::mpsc::channel::<PreviewReq>();
            // 大 xlsx 后台整表补全：单线程、最新优先，不阻塞首屏预览与文件切换。
            let (xlsx_full_tx, xlsx_full_rx) = std::sync::mpsc::channel::<FullPreviewReq>();
            {
                let evt_tx = deps.evt_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("clipx-xlsx-full".into())
                    .spawn(move || {
                        full_preview_worker(xlsx_full_rx, evt_tx, clipx_doc::xlsx_full_preview)
                    });
            }
            // 大 pptx 后台补全完整 Deck：首屏只解析前几页，剩余页在后台补齐后原位替换。
            let (pptx_full_tx, pptx_full_rx) = std::sync::mpsc::channel::<FullPreviewReq>();
            {
                let evt_tx = deps.evt_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("clipx-pptx-full".into())
                    .spawn(move || {
                        full_preview_worker(pptx_full_rx, evt_tx, clipx_doc::pptx_full_preview)
                    });
            }
            {
                let rx = preview_rx;
                let store = deps.store.clone();
                let evt_tx = deps.evt_tx.clone();
                let xlsx_full_tx = xlsx_full_tx.clone();
                let pptx_full_tx = pptx_full_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("clipx-preview".into())
                    .spawn(move || preview_worker(rx, store, evt_tx, xlsx_full_tx, pptx_full_tx));
            }
            // 引导判定要用「设置文件在启动前是否存在」区分全新安装 / 老用户升级：
            // State::new 之后各处保存可能落盘，所以先取快照。
            let onboarding_settings_existed = deps.settings_path.exists();
            let mut state = State::new(&deps, preview_tx);
            publish_float_ball(&state, &deps);
            startup_onboarding(&mut state, &deps, onboarding_settings_existed);
            let clipboard = ClipboardContext::new().ok();
            // 密码库开启时启动即探活一次（后台 ~4s）：用户首次打开设置窗时
            // 阶段已是探活结论（登录/解锁按钮直接就位），不用对着快速快照
            // 的「解锁」等探活落地再跳「登录」。关着不付这个 spawn。
            if state.settings.vault_enabled {
                request_vault_status_async(&mut state, &deps);
            }
            {
                let tx = deps.evt_tx.clone();
                crate::win_popup::set_resize_handler(move |w, h| {
                    let _ = tx.send(AppEvt::PopupResized {
                        width: w,
                        height: h,
                    });
                });
            }
            loop {
                match evt_rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(evt) => {
                        let motion = ball_motion_of(&evt);
                        let touch_ball = motion != crate::float_ball::BallMotion::None
                            || ball_event_relevant(&evt);
                        handle(evt, &mut state, &deps, clipboard.as_ref());
                        if touch_ball {
                            publish_float_ball_motion(&state, &deps, motion);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        flush_query_dirty_aged(&mut state, &deps);
                        check_foreground(&mut state, &deps);
                        // 队列 HUD：可见时跟随插入点；隐藏时按节流试探能否回来。
                        queue_hud_pump(&mut state);
                        // QF 会话位对账：钩子认为在会话中、逻辑侧却已结束（事件被
                        // 丢弃/线程重启），钩子会一直吞键且窗口不出现 —— 自愈。
                        if !state.qf.is_active() && crate::keyboard_hook::qf_active() {
                            crate::keyboard_hook::qf_clear_session();
                        }
                        // 提示条自动收起（200ms 粒度，肉眼无感）
                        if state
                            .toast_hide_at
                            .is_some_and(|t| std::time::Instant::now() >= t)
                        {
                            hide_toast(&mut state, &deps);
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .map(|_| ())
        .map_err(|e| anyhow::anyhow!("启动逻辑线程失败: {e}"))
}

/// 统一配置行开关（key 白名单见 section.rs 单测；未知键返回 false 不落盘）。
/// 插件详情开关已并入各组（qf/fj/inline/ocr 四键在此统一处理，全扇出）。
/// 只碰 Settings（可单测；落盘/扇出在调用臂）。
fn cfg_bool_apply(s: &mut crate::settings::Settings, key: &str) -> bool {
    use crate::settings::{MOD_ALT, MOD_CAPS, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
    match key {
        "dblclick" => s.paste_double_click ^= true,
        "touch" => s.paste_touch_top ^= true,
        "startup" => s.run_at_startup ^= true,
        "admin" => s.run_as_admin ^= true,
        "updates" => s.check_updates ^= true,
        "menubar" => s.show_menubar_icon ^= true,
        "floatball" => s.floating_ball_enabled ^= true,
        "ballpreview" => s.floating_ball_show_preview ^= true,
        // 强制自绘 = 关掉系统通知（同一个字段，两个入口说同一件事）。
        "force_app" => s.system_notify = !s.system_notify,
        "autoupdate" => s.auto_update ^= true,
        "winv" => s.replace_win_v ^= true,
        "merge" => s.batch_merge_text ^= true,
        "autooff" => s.batch_auto_off_when_empty ^= true,
        "qhud" => s.queue_hud_enabled ^= true,
        "followanim" => s.follow_anim_enabled ^= true,
        "clearexit" => s.clear_history_on_exit ^= true,
        "ocr" => s.image_ocr_enabled ^= true,
        "shellprev" => s.explorer_preview_handler_enabled ^= true,
        "spaceprev" => s.explorer_space_preview_enabled ^= true,
        "simulate" => s.paste_simulate ^= true,
        "filepaste" => s.paste_to_file_enabled ^= true,
        "fj" => s.filejump_enabled ^= true,
        "deep" => s.deep_search ^= true,
        "autopopup" => s.filejump_auto_popup ^= true,
        "autojump" => s.filejump_auto_jump ^= true,
        "autosync" => s.filejump_auto_sync ^= true,
        "inject" => s.filejump_shell_inject ^= true,
        "evsearch" => s.filejump_everything_search ^= true,
        "qf" => s.explorer_everything_quickfind_enabled ^= true,
        "vault" => s.vault_enabled ^= true,
        "mcp" => {
            s.mcp_enabled ^= true;
            // 首次开启自动生成访问令牌；之后一直沿用，保证已写入的客户端配置有效。
            if s.mcp_enabled && s.mcp_token.is_empty() {
                s.mcp_token = crate::mcp::generate_token();
            }
        }
        "hello" => s.vault_hello_remember ^= true,
        "typemode" => s.vault_type_mode ^= true,
        "vault-inline" => {
            s.vault_inline ^= true;
            // 关掉的一瞬间就要收回已经贴在输入框里的钥匙与候选窗：
            // 否则开关关了、屏幕上还留着按钮，点它又被门控拒收——又是个"点了没反应"。
            if !s.vault_inline {
                crate::vault_key::publish(crate::vault_key::VaultKeyMsg::Hide);
                crate::vault_fill::hide();
            }
        }
        "fillauto" => s.vault_fill_auto ^= true,
        "vaultsearch" => s.vault_search ^= true,
        "pt" => s.passthrough_enabled ^= true,
        "inline" => s.inline_enabled ^= true,
        "inlineterm" => s.inline_in_terminal ^= true,
        "keepkeys" => s.passthrough_keep_panel_keys ^= true,
        "mask-caps" => s.passthrough_mask ^= MOD_CAPS,
        "mask-shift" => s.passthrough_mask ^= MOD_SHIFT,
        "mask-ctrl" => s.passthrough_mask ^= MOD_CONTROL,
        "mask-alt" => s.passthrough_mask ^= MOD_ALT,
        "mask-win" => s.passthrough_mask ^= MOD_WIN,
        _ => return false,
    }
    true
}

/// 统一配置行文本（旧保存校验同口径：解析失败/越界即忽略，框留原文）。
/// 成功时已改 live 字段 + normalize/validate 通过；调用方负责落盘 + 扇出。
/// 只碰 Settings（custom-path 会话路径由调用臂直写 WinState）。
fn cfg_text_apply(settings: &mut crate::settings::Settings, key: &str, text: &str) -> bool {
    let old = settings.clone();
    let t = text.trim();
    let s = &mut *settings;
    let ok = match key {
        "max_items" => t.parse::<i64>().map(|v| s.max_items = v).is_ok(),
        "max_images" => t.parse::<i64>().map(|v| s.max_image_items = v).is_ok(),
        "preview" => t.parse::<i64>().map(|v| s.preview_max_lines = v).is_ok(),
        "pageitems" => t.parse::<i64>().map(|v| s.popup_page_items = v).is_ok(),
        "dblms" => t.parse::<i64>().map(|v| s.double_click_ms = v).is_ok(),
        "width" => t.parse::<f64>().map(|v| s.popup_width = v).is_ok(),
        "maxheight" => t.parse::<f64>().map(|v| s.popup_max_height = v).is_ok(),
        "delay" => match t.parse::<i64>() {
            Ok(v) if v >= 0 => {
                s.filejump_show_delay_ms = v as u64;
                true
            }
            _ => false,
        },
        "recentmax" => t.parse::<i64>().map(|v| s.filejump_recent_max = v.max(0) as usize).is_ok(),
        "addmin" => t.parse::<i64>().map(|v| s.filejump_auto_add_min = v).is_ok(),
        "imgbytes" => match t.parse::<i64>() {
            Ok(v) if v > 0 => {
                s.max_image_bytes = v as u64;
                true
            }
            _ => false,
        },
        "qfmax" => t.parse::<i64>().map(|v| s.explorer_everything_quickfind_max_results = v.max(0) as u32).is_ok(),
        "inlinemin" => t.parse::<i64>().map(|v| s.inline_min_len = v).is_ok(),
        "inlinemax" => t.parse::<i64>().map(|v| s.inline_max_items = v).is_ok(),
        "inlinelist" => {
            s.inline_blacklist = crate::inline::parse_app_list_platform(t);
            true
        }
        // 密码库：纯字符串，直收（trim）；validate 不碰这三个字段，normalize 回滚无影响。
        "vault-server" => {
            if !clipx_vault::valid_server_url(t) {
                false
            } else {
                s.vault_server = clipx_vault::normalize_server_url(t);
                true
            }
        }
        "vault-email" => {
            if !clipx_vault::valid_vault_email(t) {
                false
            } else {
                s.vault_email = t.to_string();
                true
            }
        }
        "vault-exe" => {
            if t.is_empty() {
                false
            } else {
                s.vault_exe = t.to_string();
                true
            }
        }
        // 自定义匹配词：纯字符串直收（空格/逗号分隔，切分时容错）。
        "vault-matchwords" => {
            s.vault_match_words = t.to_string();
            true
        }
        // 不记录名单：空格/逗号分隔（与 vault-matchwords 同切分：小写、丢单字节噪音）。
        "ignoretitle" => {
            s.ignore_title_keywords = clipx_vault::model::split_match_words(t);
            true
        }
        "ignorecontent" => {
            s.ignore_content_keywords = clipx_vault::model::split_match_words(t);
            true
        }
        "retention" => match t.parse::<i64>() {
            Ok(v) if (0..=3650).contains(&v) => {
                s.retention_days = v;
                true
            }
            _ => false,
        },
        // MCP 监听端口：只收 1024–65535；非法/特权端口拒收（界面保留原输入，live 不变）。
        "mcpport" => match t.parse::<u16>() {
            Ok(v) if (crate::mcp::MIN_PORT..=crate::mcp::MAX_PORT).contains(&v) => {
                s.mcp_port = v;
                true
            }
            _ => false,
        },
        _ => false,
    };
    if !ok {
        return false;
    }
    // 非法值回滚（旧 validate 口径；normalize 先收敛，validate 卡线）。
    let mut norm = s.clone();
    norm.normalize();
    if !norm.validate().is_empty() {
        *s = old;
        return false;
    }
    *s = norm;
    true
}

/// 按下拉选中的原始值写配置（带白名单校验，非法值一律拒收；主题等即时预览走同一扇出）。
fn cfg_choice_apply(s: &mut crate::settings::Settings, key: &str, value: &str) -> bool {
    fn one_of<'a>(value: &str, opts: &'a [&'a str]) -> Option<&'a str> {
        opts.iter().copied().find(|o| *o == value)
    }
    match key {
        // 主题的校验与写回只有一份：面板「外观」菜单和设置下拉都走 apply_appearance_pref，
        // 免得同样的白名单在两处各写一遍、日后一边加了值另一边不认。
        "theme" => {
            if !apply_appearance_pref(s, "theme", value) {
                return false;
            }
        }
        "ballsize" => {
            let keys = [
                crate::float_ball::BallSize::Small.key(),
                crate::float_ball::BallSize::Medium.key(),
                crate::float_ball::BallSize::Large.key(),
            ];
            match one_of(value, &keys) {
                Some(v) => s.floating_ball_size = v.to_string(),
                None => return false,
            }
        }
        "pos" => match one_of(value, &["Caret", "Mouse"]) {
            Some(v) => s.popup_position = v.to_string(),
            None => return false,
        },
        "hide" => match value {
            "true" => s.hide_on_click_outside = true,
            "false" => s.hide_on_click_outside = false,
            _ => return false,
        },
        "paste" => match one_of(value, &["CtrlV", "ShiftInsert"]) {
            Some(v) => s.paste_mode = v.to_string(),
            None => return false,
        },
        "panel" => match one_of(value, &["Ctrl", "Alt", "Win", "CapsLock"]) {
            Some(v) => s.panel_key = v.to_string(),
            None => return false,
        },
        "follow" => match one_of(value, &["Dialog", "Mouse"]) {
            Some(v) => s.filejump_follow_mode = v.to_string(),
            None => return false,
        },
        "engine" => match one_of(value, crate::settings::SEARCH_ENGINES) {
            Some(v) => s.filejump_search_engine = v.to_string(),
            None => return false,
        },
        "qfopen" => match one_of(value, &["Explorer", "DirectOpen"]) {
            Some(v) => s.explorer_quickfind_open_mode = v.to_string(),
            None => return false,
        },
        "qffollow" => match one_of(value, &["Mouse", "Explorer"]) {
            Some(v) => s.explorer_quickfind_follow_mode = v.to_string(),
            None => return false,
        },
        "ocrengine" => match one_of(value, crate::settings::ocr_engine_options()) {
            Some(v) => s.ocr_engine = v.to_string(),
            None => return false,
        },
        "inlinemode" => match one_of(value, &["smart", "prefix", "contains"]) {
            Some(v) => s.inline_match_mode = v.to_string(),
            None => return false,
        },
        "vault-autolock" => match one_of(value, &["0", "5", "10", "15", "30", "60"]) {
            Some(v) => s.vault_auto_lock_minutes = v.parse().unwrap_or(10),
            None => return false,
        },
        // 界面语言：即时生效（apply_live_settings 里同步 i18n 全局语言）。
        "language" => match one_of(value, &["system", "zh-CN", "zh-TW", "en-US"]) {
            Some(v) => s.language = v.to_string(),
            None => return false,
        },
        // 新手引导的队列模式：普通 / FIFO / LIFO（即时生效并刷新悬浮球、托盘与队列浮窗）。
        "batch" => match one_of(value, &["Off", "Fifo", "Lifo"]) {
            Some(v) => s.batch_mode = v.to_string(),
            None => return false,
        },
        // 新手引导的热键预设：Alt+` / Ctrl+`（只改主呼出键；其它热键不动）。
        "hotkey" => {
            let key = 0xC0u32; // VK_OEM_3（`~）
            match value {
                "Alt" => {
                    s.hotkey = crate::settings::Hotkey::new(crate::settings::MOD_ALT, key)
                }
                "Ctrl" => {
                    s.hotkey = crate::settings::Hotkey::new(crate::settings::MOD_CONTROL, key)
                }
                _ => return false,
            }
        }
        _ => return false,
    }
    true
}

/// 插件窗存量推送短写（开关/选项/动作后刷新行；text/slider 不走这里）。
fn push_plugin(state: &State, deps: &LogicDeps) {
    crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
}

/// 统一窗口清空历史（两段确认；反馈走 toast）。
fn plugin_clear_flow(state: &mut State, deps: &LogicDeps) {
    if !state.plugin_clear_armed {
        state.plugin_clear_armed = true;
        notify(state, deps, "再点一次确认清空历史（快捷短语保留）");
        push_plugin(state, deps);
        return;
    }
    state.plugin_clear_armed = false;
    let n = deps.store.clear_all();
    state.thumb_cache.clear();
    state.thumb_inflight.clear();
    state.preview_cache.clear();
    state.file_preview_cache.clear();
    state.batch_queue.clear();
    state.queue_view = false;
    sync_batch_watch(state);
    query_programmatic(state, None);
    notify(state, deps, crate::i18n::tf("已清空 {n} 条历史（快捷短语保留）").replace("{n}", &n.to_string()));
    push_plugin(state, deps);
}

/// 统一窗口清理非固定历史（两段确认；置顶保留；issue #4）。
fn plugin_clear_unpinned_flow(state: &mut State, deps: &LogicDeps) {
    if !state.plugin_clear_unpinned_armed {
        state.plugin_clear_unpinned_armed = true;
        notify(state, deps, "再点一次确认清理（已固定保留，快捷短语保留）");
        push_plugin(state, deps);
        return;
    }
    state.plugin_clear_unpinned_armed = false;
    let n = deps.store.clear_unpinned();
    state.thumb_cache.clear();
    state.thumb_inflight.clear();
    state.preview_cache.clear();
    state.file_preview_cache.clear();
    state.batch_queue.clear();
    sync_batch_watch(state);
    query_programmatic(state, None);
    notify(state, deps, crate::i18n::tf("已清理 {n} 条非固定历史（已固定保留，快捷短语保留）").replace("{n}", &n.to_string()));
    push_plugin(state, deps);
}

/// 录制完成同步：draft 热键 → live（旧窗录制走保存，此处即时落盘由调用方做）。
fn sync_recorded_hotkeys(state: &mut State, deps: &LogicDeps) {
    let d = state.settings_win.draft_settings().clone();
    state.settings.hotkey = d.hotkey;
    state.settings.batch_hotkey = d.batch_hotkey;
    state.settings.filejump_hotkey = d.filejump_hotkey;
    state.settings.page_up = d.page_up;
    state.settings.page_down = d.page_down;
    state.settings.vault_hotkey = d.vault_hotkey;
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
}

/// 更新安装启动（统一窗口「下载并安装」动作入口）。
fn start_update_install(state: &mut State, deps: &LogicDeps) {
    // 进度条以「不确定」起步（0），拿到 Content-Length 后逐块推进。
    toast(state, deps, crate::i18n::t("正在更新"), crate::i18n::t("准备下载…"), Some(0.0), false);
    push_update_state(
        state,
        deps,
        "正在获取版本信息…",
        true,
        -1.0,
        false,
        None,
    );
    crate::update::download_and_install(
        deps.evt_tx.clone(),
        state.settings.last_update_tag.clone(),
    );
}

/// BwReady 的落盘部分（抽出来可单测）：vault_exe 写回设置并保存。
/// 会话重建留 arm 里（要 spawn 进程，不进单测）。
fn apply_bw_ready_exe(
    settings: &mut Settings,
    settings_path: &std::path::Path,
    exe: String,
) -> Result<(), String> {
    settings.vault_exe = exe;
    crate::settings::save(settings_path, settings)
        .map_err(|e| format!("bw 下载完成，但设置保存失败（请手动填路径）：{e:?}"))
}

/// 统一窗口打开并落到指定组（组 id，如 "about"；找不到回落首行）。
fn open_unified_window_at(state: &mut State, deps: &LogicDeps, id: &str) {
    let secs = crate::section::sections(
        &state.settings,
        &state.settings_win,
        &deps.settings_path,
        state.plugin_clear_armed,
        &state.settings_win.vault_status_for_plugin(),
            state.vault_busy || state.vault_check_busy,
            &state.vault_msg,
    );
    state.plugin_selected = secs.iter().position(|s| s.id == id).unwrap_or(0);
    open_unified_window(state, deps);
}
/// 剪贴板弹窗中心（物理像素）：设置/密码库窗以它所在显示器为落点。
#[cfg(windows)]
fn popup_anchor() -> Option<(i32, i32)> {
    let raw = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
    if raw == 0 {
        return None;
    }
    if let Some((l, t, w, h)) = crate::win_popup::window_rect_of(raw) {
        return Some((l + w / 2, t + h / 2));
    }
    crate::win_popup::last_popup_center()
}

#[cfg(not(windows))]
fn popup_anchor() -> Option<(i32, i32)> {
    None
}

fn open_unified_window(state: &mut State, deps: &LogicDeps) {
    // 落点先取：设置窗要出现在剪贴板所在的那块屏上。
    let anchor = popup_anchor();
    // 剪贴板是置顶窗，不先收起来会把设置盖住、点都点不到。
    if state.visible {
        hide_popup(state);
    }
    // 打开即刷新 vault 状态（bw 可能在外部被 lock/logout）。
    // 快照先行 + 后台探活：同步等详情会堵逻辑线程（见 request_vault_status_async）。
    // 总开关关着不探活（不拉 `bw` 进程，状态行保持缺省）。
    if state.settings.vault_enabled {
        request_vault_status_async(state, deps);
    }
    // 自定义对话框无头后端就绪（旧窗 open() 同源逻辑，见 reload_custom）。
    state.settings_win.reload_custom(&deps.settings_path);
    // 进程拾取：空才枚举（旧窗按页访问触发，此处按打开触发一次）。
    if state.plugin_procs.is_empty() && !state.plugin_procs_loading {
        state.plugin_procs_loading = true;
        let tx = deps.evt_tx.clone();
        let _ = std::thread::Builder::new()
            .name("clipx-procs".into())
            .spawn(move || {
                let names = crate::policy::top_process_names();
                let _ = tx.send(AppEvt::SettingProcs(names));
            });
    }
    let snap = plugin_win_snapshot(state, deps);
    state.plugin_open = true;
    crate::plugin_win::open(snap, state.plugin_selected, anchor);
}

// ===== 新手引导（onboarding，见 onboarding.rs / gpui_onboarding.rs）=====

/// 构造引导页快照（与设置实时值同源；每次动作 / 配置变化都重算）。
fn onboarding_snapshot(state: &State) -> crate::onboarding::OnboardingSnapshot {
    let s = &state.settings;
    crate::onboarding::OnboardingSnapshot {
        mode: state
            .onboarding_mode
            .unwrap_or(crate::onboarding::Mode::Manual),
        step: state.onboarding_step,
        version: crate::onboarding::APP_VERSION.to_string(),
        language: s.language.clone(),
        hotkey_text: if cfg!(target_os = "macos") {
            s.hotkey
                .display()
                .split('+')
                .map(|p| match p {
                    "Ctrl" => "Control",
                    "Alt" => "Option",
                    "Win" => "Cmd",
                    other => other,
                })
                .collect::<Vec<_>>()
                .join("+")
        } else {
            s.hotkey.display()
        },
        hotkey_preset: crate::onboarding::hotkey_preset(
            s.hotkey.modifiers,
            s.hotkey.key,
            crate::settings::MOD_ALT,
            crate::settings::MOD_CONTROL,
        ),
        replace_win_v: s.replace_win_v,
        paste_mode: s.paste_mode.clone(),
        paste_double_click: s.paste_double_click,
        paste_simulate: s.paste_simulate,
        paste_touch_top: s.paste_touch_top,
        theme: s.theme.clone(),
        floating_ball: s.floating_ball_enabled,
        ball_size: s.floating_ball_size.clone(),
        ball_preview: s.floating_ball_show_preview,
        batch_mode: s.batch_mode.clone(),
        queue_trial: if !state.onb_trial_mode.is_empty() && state.settings.batch_mode == state.onb_trial_mode {
            state.onb_trial_mode.clone()
        } else {
            String::new()
        },
        batch_queue_len: state.batch_queue.len(),
        batch_auto_off: s.batch_auto_off_when_empty,
        batch_merge: s.batch_merge_text,
        queue_hud: s.queue_hud_enabled,
        run_at_startup: s.run_at_startup,
        check_updates: s.check_updates,
        filejump_enabled: s.filejump_enabled,
        quickfind_enabled: s.explorer_everything_quickfind_enabled,
        preview_pane_enabled: s.explorer_preview_handler_enabled,
        space_preview_enabled: s.explorer_space_preview_enabled,
        ocr_enabled: s.image_ocr_enabled,
        inline_enabled: s.inline_enabled,
        vault_enabled: s.vault_enabled,
        mcp_enabled: s.mcp_enabled,
        dark: theme_dark(&state.settings),
        glass: theme_glass(&state.settings),
    }
}

/// 引导开着时推一帧刷新；没开时什么也不做。
fn push_onboarding(state: &State) {
    if state.onboarding_mode.is_none() {
        return;
    }
    crate::onboarding::push(onboarding_snapshot(state));
}

/// 打开引导（启动自动引导 / 托盘「新手引导」）。
fn open_onboarding(state: &mut State, deps: &LogicDeps, mode: crate::onboarding::Mode) {
    let anchor = popup_anchor();
    if state.visible {
        hide_popup(state);
    }
    state.onboarding_mode = Some(mode);
    state.onboarding_step = 0;
    crate::onboarding::open(onboarding_snapshot(state), anchor);
    let _ = deps;
}

/// 启动时自动引导判定：全新安装 → 首次引导；老配置升到新版本 → 升级引导；
/// 本版本已完成过 → 不弹。
fn startup_onboarding(state: &mut State, deps: &LogicDeps, settings_existed: bool) {
    if let Some(mode) = crate::onboarding::entry_mode(
        &state.settings.onboarding_version,
        settings_existed,
        crate::onboarding::APP_VERSION,
    ) {
        open_onboarding(state, deps, mode);
    }
}

/// 引导页「试用一下」：真实切到该队列模式并放入最多 3 条示例。
/// 只切模式不覆盖用户已有队列；试用态在结束试用 / 离开引导时完整还原。
fn onb_queue_trial_start(state: &mut State, deps: &LogicDeps, which: &str) {
    let target = match which {
        "Fifo" | "FIFO" | "fifo" => Some("Fifo"),
        "Lifo" | "LIFO" | "lifo" => Some("Lifo"),
        _ => None,
    };
    let Some(mode) = target else { return };
    if !state.onb_trial_mode.is_empty() && state.onb_trial_mode != mode {
        // 从另一个试用模式切过来：先还原，再重新记录还原点。
        onb_queue_trial_stop(state, deps);
    }
    if state.onb_trial_mode.is_empty() {
        state.onb_trial_prev = state.settings.batch_mode.clone();
        state.onb_trial_mode = mode.to_string();
    }
    state.settings.batch_mode = mode.to_string();
    if state.batch_queue.is_empty() {
        let demo = demo_queue_for(mode, &state.items);
        if !demo.is_empty() {
            state.batch_queue = demo;
            state.onb_trial_injected = true;
        }
    }
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    crate::settings_win::set_last_mode(mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    refresh(state, deps, true);
    queue_hud_sync(state);
}

/// 结束引导页队列试用：恢复试用前的模式，清掉引导注入的示例条目，落盘并刷新界面。
/// 未在试用时是空操作，可安全地在离开引导 / 切换步骤 / 点「结束试用」时重复调用。
fn onb_queue_trial_stop(state: &mut State, deps: &LogicDeps) {
    if state.onb_trial_mode.is_empty() {
        return;
    }
    state.onb_trial_mode.clear();
    let prev = std::mem::take(&mut state.onb_trial_prev);
    state.settings.batch_mode = if prev.is_empty() {
        "Off".to_string()
    } else {
        prev
    };
    if std::mem::take(&mut state.onb_trial_injected) {
        state.batch_queue.clear();
    }
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    crate::settings_win::set_last_mode(&state.settings.batch_mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    if state.visible {
        push_ui(state);
    }
    queue_hud_sync(state);
}

/// 引导结束（完成 / 跳过 / 关窗）：把当前版本记进 `onboarding_version` 并落盘。
fn finish_onboarding(state: &mut State, deps: &LogicDeps) {
    // 带着队列试用离开引导：先还原普通模式并清掉示例，不把试用态留给用户。
    onb_queue_trial_stop(state, deps);
    state.onboarding_mode = None;
    state.onboarding_step = 0;
    if state.settings.onboarding_version != crate::onboarding::APP_VERSION {
        state.settings.onboarding_version = crate::onboarding::APP_VERSION.to_string();
        let _ = crate::settings::save(&deps.settings_path, &state.settings);
    }
    crate::onboarding::hide();
}

/// 引导步骤动作分发（next / back / skip / done / settings）。
fn onboarding_action(state: &mut State, deps: &LogicDeps, action: &str) {
    use crate::onboarding::Nav;
    let Some(mode) = state.onboarding_mode else {
        return;
    };
    // 离开「队列」步骤（下一步 / 上一步）时结束试用，回到进入前的模式。
    let on_queue_step = crate::onboarding::steps(mode).get(state.onboarding_step)
        == Some(&crate::onboarding::Step::Queue);
    match crate::onboarding::parse_nav(action) {
        Some(Nav::Next) => {
            if on_queue_step {
                onb_queue_trial_stop(state, deps);
            }
            let total = crate::onboarding::steps(mode).len();
            if state.onboarding_step + 1 >= total {
                finish_onboarding(state, deps);
            } else {
                state.onboarding_step += 1;
                crate::onboarding::push(onboarding_snapshot(state));
            }
        }
        Some(Nav::Back) => {
            if on_queue_step {
                onb_queue_trial_stop(state, deps);
            }
            state.onboarding_step = state.onboarding_step.saturating_sub(1);
            crate::onboarding::push(onboarding_snapshot(state));
        }
        Some(Nav::Skip) | Some(Nav::Done) => finish_onboarding(state, deps),
        Some(Nav::Settings) => {
            finish_onboarding(state, deps);
            open_unified_window_at(state, deps, "regular");
        }
        Some(Nav::VaultSettings) => {
            finish_onboarding(state, deps);
            open_unified_window_at(state, deps, "vault");
        }
        Some(Nav::McpSettings) => {
            finish_onboarding(state, deps);
            open_unified_window_at(state, deps, "mcp");
        }
        None => {}
    }
}

fn plugin_win_snapshot(
    state: &State,
    deps: &LogicDeps,
) -> crate::plugin_win::PluginSnapshot {
    let n = state.settings.phrases.len();
    let pi = state.plugin_phrase_index.min(n.saturating_sub(1));
    #[cfg(feature = "ocr-rapid")]
    let ocr_ready = clipx_ocr::rapid::models_ready(&crate::ocr_pack::models_dir(&deps.settings_path));
    #[cfg(not(feature = "ocr-rapid"))]
    let ocr_ready = false;
    let ocr_need_restart = ocr_ready && !state.settings_win.ocr_models_ready_at_boot();
    let sections = crate::section::sections(
        &state.settings,
        &state.settings_win,
        &deps.settings_path,
        state.plugin_clear_armed,
        &state.settings_win.vault_status_for_plugin(),
        state.vault_busy || state.vault_check_busy,
        &state.vault_msg,
    );
    let selected_id = sections
        .get(state.plugin_selected)
        .map(|s| s.id)
        .unwrap_or("");
    // 密码库「未装 CLI」阶段（详情只展示下载；拓展包卡隐藏防双按钮）。
    let vault_nocli = crate::section::vault_stage_effective(
        &state.settings,
        &state.settings_win,
        &deps.settings_path,
    ) == crate::ux_status::VaultStage::NoCli;
    crate::plugin_win::PluginSnapshot {
        packs: crate::plugin::packs_ex(&deps.settings_path, ocr_need_restart),
        sections,
        recording: state.settings_win.recording(),
        vault_busy: state.vault_busy,
        vault_nocli,
        phrase: crate::plugin_win::PhraseView {
            rows: state
                .settings
                .phrases
                .iter()
                .map(|p| crate::section::phrase_line(&p.phrase, &p.content))
                .collect(),
            index: pi,
            trig: state.settings.phrases.get(pi).map(|p| p.phrase.clone()).unwrap_or_default(),
            body: state.settings.phrases.get(pi).map(|p| p.content.clone()).unwrap_or_default(),
        },
        procs: state.plugin_procs.clone(),
        proc_index: state
            .plugin_proc_index
            .min(state.plugin_procs.len().saturating_sub(1)),
        custom_rows: state.settings_win.custom_display_rows(),
        rule_rows: state
            .settings
            .passthrough_rules
            .iter()
            .map(|r| r.display())
            .collect(),
        excl_rows: state.settings.exclusion_apps.clone(),
        legacy_visible: crate::ux_status::legacy_card_visible(
            selected_id,
            state.settings_win.legacy_visible(),
        ),
        legacy_status: state.settings_win.legacy_status().to_string(),
        legacy_has_autostart: state.settings_win.legacy_has_autostart(),
        legacy_busy: state.plugin_legacy_busy,
        dark: theme_dark(&state.settings),
        glass: theme_glass(&state.settings),
    }
}


/// 行单击：多选语义由调用方传入修饰键（GPUI 事件 / 键盘钩子两路来源）。
fn handle_row_click(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    i: i32,
    shift: bool,
    ctrl: bool,
) {

    #[cfg(windows)]
    crate::win_popup::append_debug_log(
        "hotkey_debug.log",
        &format!(
            "row-apply i={i} shift={shift} ctrl={ctrl} visible={} sel={} set={}",
            state.visible, state.selected, state.sel_set.len()
        ),
    );
    if state.visible {
        // i 为切片相对号，还原全局行号。
        let idx = (state.row_base + i.max(0) as usize).min(state.items.len().saturating_sub(1));
        // 点到占位槽位：先把那一槽取回来（换成真实行）再继续。
        if fill_browse_range(state, deps, idx, idx + 1) {
            push_ui(state);
        }
        let is_double = !shift
            && !ctrl
            && state.last_click_idx == Some(idx)
            && state
                .last_click_at
                .map(|t| {
                    t.elapsed()
                        <= Duration::from_millis(state.settings.double_click_interval_ms())
                })
                .unwrap_or(false);
        if shift {
            select_extend(state, idx);
        } else if ctrl {
            select_toggle(state, idx);
        } else {
            select_single(state, idx);
        }
        state.last_click_idx = Some(idx);
        state.last_click_at = Some(std::time::Instant::now());
        if shift || ctrl {
            reload_preview_if_open(state, deps);
            push_ui(state);
        } else if !state.settings.paste_double_click || is_double {
            // 双击（或关闭了双击开关时的单击）永远是「粘贴」，与批量模式无关。
            activate_item_paste(state, deps, clipboard, idx);
        } else {
            reload_preview_if_open(state, deps);
            push_ui(state);
        }
    }
}
fn handle(
    evt: AppEvt,
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    match evt {
        AppEvt::Toggle => {
            // 同一次物理按下会**两路投递**：钩子 `translate`（Toggle / CycleNext）
            // 和 RegisterHotKey 的 `WM_HOTKEY`（Toggle）。谁后到谁就是重复投递，
            // 必须丢掉。2026-12-15 现场：两路相隔 600ms，200ms 去抖完全罩不住，
            // 于是「呼出」被处理了两次 —— 第二次落在可见态，被下面那条
            // 「功能键还按着 = 轮选」判成轮选 → 选中下一条 + 武装松手粘贴，
            // 用户看到的就是「再按一次该隐藏，却轮选并粘贴了」。
            let now = std::time::Instant::now();
            let recent = |t: Option<std::time::Instant>| {
                t.map(|t| now.duration_since(t) < Duration::from_millis(200))
                    .unwrap_or(false)
            };
            // 轮选也算一次投递：钩子发 CycleNext、WM_HOTKEY 发 Toggle，是同一次按下。
            let debounced = recent(state.last_toggle_at) || recent(state.last_cycle_at);
            #[cfg(windows)]
            crate::win_popup::append_debug_log(
                "hotkey_debug.log",
                &format!(
                    "toggle visible={} debounced={} cycle_active={} {}",
                    state.visible,
                    debounced,
                    state.cycle_active,
                    keyboard_hook::modifier_debug()
                ),
            );
            if debounced {
                return;
            }
            state.last_toggle_at = Some(now);
            // 可见时这一下是「轮选」还是「收起」，输入侧已按 R2 判完，这里不许翻案：
            // 钩子 `translate` 用 `gesture::hotkey_press(has_mod, CYCLE_MOD_RELEASED)`
            // 读「功能键自上一次热键后松没松开」——没松发 `KeyEvt::CycleNext`（在
            // `handle_key_event` 里走 `cycle_advance`），松开过发 `KeyEvt::Toggle`。
            //
            // 旧实现在此用 `summon_modifier_held()`（功能键**此刻**按没按着）把 Toggle
            // 升级成轮选。但「完全松开后重新按 Alt+`」的新按压里 Alt 必然按着，于是
            // R1 的收起被误判成轮选 + 武装松手粘贴（2026-12-15 现场：呼出后完全松开，
            // 再按 Alt+` 变成选中下一条并在松 Alt 时粘贴）。「现在按着」回答不了
            // 「这是不是同一轮没中断的连打」，历史问题只能由 `CYCLE_MOD_RELEASED` 回答。
            //
            // WM_HOTKEY 在面板可见时已由 main.rs 直接吞掉（钩子吞键 + `is_visible()`
            // 双保险），到不了这里；tray 等非键盘来源也不会按着功能键。
            if state.fj.visible {
                fj_hide(state, deps);
            }
            if state.visible {
                hide_popup(state);
            } else {
                // 主弹窗弹出时终结快速查找会话（钩子键路由切回弹窗优先）
                state.qf.end_if_active();
                state.vault_autotype = false;
                // 必须在 show_popup 清掉记账位之前快照。否则呼出修饰键还按着也会被看成已松开，
                // 键盘自动重复的下一下就变成 Toggle，刚打开的窗口立刻关掉。
                let summon_held = keyboard_hook::clip_mod_satisfied();
                show_popup(state, deps);
                // 连打轮选会话起点（issue #5）：呼出瞬间修饰键按着 = 按住不放，
                // 后续重复热键走轮选；tray/鼠标呼出（没按着）保持正常 Toggle 语义。
                keyboard_hook::note_cycle_shown(summon_held);
            }
        }
        AppEvt::FloatBallClick(bx, by) => {
            if !state.visible {
                state.popup_anchor_once = Some(win_popup::popup_anchor_beside_ball(
                    bx,
                    by,
                    state.settings.popup_width as f32,
                    crate::float_ball::ball_diameter(&state.settings),
                ));
            }
            handle(AppEvt::Toggle, state, deps, clipboard);
            state.popup_anchor_once = None;
        }
        AppEvt::FloatBallMoved(x, y) => {
            state.settings.floating_ball_x = Some(x);
            state.settings.floating_ball_y = Some(y);
            if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                notify_error(state, deps, "悬浮球位置保存失败");
            }
            publish_float_ball(state, deps);
        }
        AppEvt::FloatBallDoubleClick => {
            paste_from_ball(state, deps, clipboard);
        }
        AppEvt::VaultShow => {
            // 总开关关着：全局热键/钥匙按钮都不该走到这里（钩子侧已拒收，
            // 热键注册也已跳过）；拒收兜底，免旧注册残留误呼出。
            if !state.settings.vault_enabled {
                return;
            }
            // 按住连发去抖（与 Toggle 同 200ms 口径，表分开记）。
            let now = std::time::Instant::now();
            if state
                .vault_show_at
                .map(|t| now.duration_since(t) < Duration::from_millis(200))
                .unwrap_or(false)
            {
                return;
            }
            state.vault_show_at = Some(now);
            if state.fj.visible {
                fj_hide(state, deps);
            }
            if state.visible {
                hide_popup(state);
                state.vault_autotype = false;
            } else if field_ctx_fresh() {
                // 输入框上下文：热键直达填充下拉窗（独立于主弹窗）。
                // 探针 3s 内见过密码上下文且前台没换，才算数；否则走大窗。
                if !fill_open_request(state, deps, false) {
                    // 无锚点/daemon 不热：回落大窗快选（旧行为，不丢功能）。
                    open_vault_quickpick(state, deps);
                }
            } else if state.settings.vault_search {
                open_vault_quickpick(state, deps);
            } else {
                // 主窗检索通道关着：非输入框里按热键不再开大窗（免空窗），
                // 输入框内仍可贴框填充（填充窗通道独立）。
                notify(
                    state,
                    deps,
                    "主窗检索已关（设置 → 密码库 → 主窗检索）：输入框内按热键仍可贴框填充",
                );
            }
        }
        AppEvt::VaultKey { show, x, y } => {
            // 总开关关着、或「输入框内填充」关着：探针本就不该发 show；收到也强制藏
            // （关开关后首拍兜底）。行内填充默认关——不介入输入框是默认姿态。
            if !state.settings.vault_enabled || !state.settings.vault_inline {
                if state.vaultkey_state.0 {
                    set_vaultkey_visible(state, deps, false, 0, 0);
                }
                return;
            }
            set_vaultkey_visible(state, deps, show, x, y);
            if show {
                // 焦点回来（含 350ms 内的短抖动）：取消待隐藏，已显示不重弹。
                state.fill_hide_at = None;
            }
            if show
                && !state.fill_visible
                && state.settings.vault_fill_auto
                && vault_is_unlocked(state)
                && state.fill_hide_at.is_none()
                && !state
                    .fill_esc_at
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
            {
                // 自动出现（默认开，可关）：探针刚报密码上下文，顺手拉候选；
                // 回填后 ≥2 分才弹（fill_open_from_cache 门控），不够分就只留钥匙按钮。
                // Esc 手动关窗后 5s 内不再自动弹（否则 500ms 后探针重发就顶回来）。
                fill_open_request(state, deps, true);
            }
            if !show && state.fill_hide_at.is_none() {
                // 焦点短暂抖动不立刻隐藏（350ms 去抖）；真正离开由周期 tick 收尾。
                state.fill_hide_at = Some(std::time::Instant::now());
            }
        }
        AppEvt::VaultFillOpen => {
            // 钥匙点击入口：总开关 + 输入框内填充双门控（与 VaultShow 同口径）。
            if !state.settings.vault_enabled || !state.settings.vault_inline {
                return;
            }
            let now = std::time::Instant::now();
            if state
                .vault_show_at
                .map(|t| now.duration_since(t) < Duration::from_millis(200))
                .unwrap_or(false)
            {
                return;
            }
            state.vault_show_at = Some(now);
            if !fill_open_request(state, deps, false) {
                open_vault_quickpick(state, deps);
            }
        }
        AppEvt::VaultFillHide => {
            fill_hide(state, deps);
        }
        AppEvt::VaultFillPick(i) => {
            // 鼠标点行：按点击行填充；-1 = 点了锁态/空态行或回车语义，
            // 走当前选中行（锁态行回车开解锁弹窗，空态行回车回落大窗搜索）。
            if i >= 0 {
                fill_pick(state, deps, clipboard, i as usize);
            } else if state.fill_visible {
                fill_pick(state, deps, clipboard, state.fill_selected);
            }
        }
        AppEvt::VaultFillDemo(kind) => {
            // 自检形态注入（fixture 行，不动业务 vault 状态）。
            use crate::vault_fill as vf;
            state.fill_visible = true;
            crate::keyboard_hook::set_fill_visible(true);
            let rows = vec![
                vf::FillRowData {
                    letter: "G".into(),
                    name: "GitHub".into(),
                    user: "dev01 · github.com".into(),
                },
                vf::FillRowData {
                    letter: "A".into(),
                    name: "阿里云".into(),
                    user: "dev01 · account.aliyun.com".into(),
                },
                vf::FillRowData {
                    letter: "邮".into(),
                    name: "邮箱".into(),
                    user: "dev01 · mail.example.com".into(),
                },
            ];
            let (mode, state_text, state_icon, state_btn) = match kind.as_str() {
                "locked" => (
                    "locked",
                    crate::i18n::t("密码库已锁定").to_string(),
                    crate::i18n::t("锁").to_string(),
                    crate::i18n::t("解锁").to_string(),
                ),
                "empty" => (
                    "empty",
                    crate::i18n::t("无匹配候选").to_string(),
                    crate::i18n::t("搜").to_string(),
                    crate::i18n::t("去搜索").to_string(),
                ),
                _ => ("list", String::new(), String::new(), String::new()),
            };
            // 非列表态不带行（与真实 fill_push 同口径：锁态 items 为空）。
            let rows = if mode == "list" { rows } else { Vec::new() };
            let n = if mode == "list" { rows.len() } else { 1 };
            let w = 340.0_f32;
            let h = 50.0 + n as f32 * if mode == "list" { 42.0 } else { 46.0 };
            let (work, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(400, 400);
            let (x, y) = vf::fill_anchor(
                (400, 300, 340, 30),
                (w as f64 * sx).round() as i32,
                (h as f64 * sy).round() as i32,
                work,
            );
            vf::show(vf::FillSnapshot {
                    rows,
                    selected: 0,
                    mode,
                    hint: crate::i18n::t("上下选择 · Enter 填充 · Esc 关闭").into(),
                    state_text,
                    state_icon,
                    state_btn,
                    x,
                    y,
                    w,
                    h,
                    dark: theme_dark(&state.settings),
                    glass: theme_glass(&state.settings),
                });
        }
        AppEvt::Hide => {
            // 点外关窗的诊断：外部点击经 mouse_hook → AppEvt::Hide 进来，
            // 这里再被设置/钉住门槛拦掉时用户只会看到「点了不关」。
            #[cfg(windows)]
            crate::win_popup::append_debug_log(
                "hotkey_debug.log",
                &format!(
                    "AppEvt::Hide visible={} setting={} pinned={}",
                    state.visible, state.settings.hide_on_click_outside, state.window_pinned
                ),
            );
            #[cfg(any(windows, target_os = "macos"))]
            {
                state.text_session = None;
                state.selection_session = None;
            }
            // 点外：行内小窗跟随关闭（鼠标点击即换上下文）。
            if state.inline_visible || state.inline_preview_on {
                hide_inline(state, deps);
                state.inline_buffer.clear();
            }
            // 点外：填充下拉窗跟随关闭（上下文已换）。
            if state.fill_visible {
                fill_hide(state, deps);
            }
            if state.visible && state.settings.hide_on_click_outside && !state.window_pinned {
                // mac：点外关窗时用户正把焦点交给被点的应用，别再把前台抢回呼出时的目标。
                #[cfg(target_os = "macos")]
                crate::mac_win::skip_next_yield();
                hide_popup(state);
            }
            if state.fj.visible {
                // 停靠模式粘性：点对话框/外部不关闭（对齐 WPF sticky：
                // “贴靠、不因点文件窗/失焦而关”），否则拖框起手的第一下
                // 鼠标按下就把窗关了，跟随永无机会跑。
                // 关闭途径：Esc / Ctrl+G / 托盘 / 对话框销毁。
                // 全局模式（无对话框）点外关闭。
                if state.fj.global_mode || state.fj.dialog == 0 {
                    fj_hide(state, deps);
                }
            }
        }
        AppEvt::ListChanged => {
            // 只读宿主：鼠标选中文字后 Ctrl+C 复制 → 记选区会话（HUD 锚定选区终点）。
            #[cfg(any(windows, target_os = "macos"))]
            note_selection_copy(state, deps);
            if state.settings.batch_mode != "Off" {
                batch_enqueue_latest(state, deps, clipboard);
            }
            if state.visible {
                ensure_window_thumbs(state, deps);
                refresh(state, deps, false);
            }
            // 新复制在 FIFO/LIFO 下会自动入队：数量/下一条要实时跟上（面板关着时走 HUD）。
            queue_hud_sync(state);
        }
        AppEvt::OcrDone => {
            // OCR 文本 baked 进预览缓存：整清，下次 reload 重解（低频事件，开销可忽略）。
            state.preview_cache.clear();
            if state.visible {
                reload_preview_if_open(state, deps);
                refresh(state, deps, false);
            }
        }
        AppEvt::PreviewReady {
            gen,
            id,
            tier,
            has_image,
            image,
            text,
            info,
            mono,
            file_paths,
            file_idx,
            ocr_lines,
            qr,
            doc,
            doc_path,
        } => {
            // 先按路径收下（含邻居预取 / 过期 gen），切文件才跟手。高清不进路径缓存。
            if !file_paths.is_empty() && tier < 4 {
                if let Some(path) = file_paths.get(file_idx) {
                    if clipx_core::path_looks_like_image(path) {
                        remember_file_preview(state, path.clone(), image.clone());
                    }
                }
            }
            if !state.visible || !state.preview_open || gen != state.preview_gen {
                return;
            }
            if state.items.get(state.selected).map(|m| m.meta.id) != Some(id) {
                return;
            }
            // 邻居预取：只进缓存，不把正在看的文件换掉。
            if !file_paths.is_empty() {
                let cur = state.preview.as_ref().and_then(|p| {
                    if p.file_paths == file_paths {
                        Some(p.file_idx)
                    } else {
                        None
                    }
                });
                if let Some(cur) = cur {
                    if cur != file_idx {
                        return;
                    }
                }
            }
            let preview = PreviewData {
                has_image,
                image,
                text,
                info,
                mono,
                file_paths,
                file_idx,
                ocr_lines,
                qr,
                preview_doc: doc,
                preview_doc_path: doc_path,
            };
            // 只缓存 520 首屏；高清（tier 4）不进缓存，避免常驻内存超标。
            if (2..4).contains(&tier)
                && state
                    .items
                    .iter()
                    .find(|m| m.meta.id == id)
                    .is_some_and(|m| m.meta.kind == EntryKind::Image)
            {
                if state.preview_cache.len() >= PREVIEW_CACHE_CAP {
                    state.preview_cache.clear();
                }
                state.preview_cache.insert(id, preview.clone());
            }
            state.preview = Some(preview);
            state.preview_item_id = Some(id);
            state.preview_loading = false;
            maybe_request_link_meta(state, deps);
            // 只换图，不再 set selected-index（避免和大图上传挤在同一帧）。
            push_preview_image(state, !state.preview_hires_requested && tier < 4);
        }
        AppEvt::FileThumbsReady(thumbs) => {
            let mut patches = Vec::new();
            for (id, img) in thumbs {
                state.thumb_inflight.remove(&id);
                if img.w == 0 {
                    continue;
                }
                if let Some(idx) = state.items.iter().position(|m| m.meta.id == id) {
                    patches.push((idx, id, img.clone()));
                }
                state.thumb_cache.entry(id).or_insert(img);
            }
            prune_thumb_cache(state);
            if state.visible && !patches.is_empty() {
                if popup_renderer_on() {
                    push_ui(state);
                } else {
                    patch_row_thumbs(patches);
                }
            }
        }
        AppEvt::QueueViewToggle => {
            if state.batch_queue.is_empty() && !state.queue_view {
                notify(state, deps, "队列是空的：Alt+点击 先加几条");
                return;
            }
            state.queue_view = !state.queue_view;
            refresh(state, deps, false);
            push_ui(state);
        }
        AppEvt::QueueClear => {
            let n = state.batch_queue.len();
            state.batch_queue.clear();
            state.queue_view = false;
            sync_batch_watch(state);
            refresh_tray(state, deps);
            refresh(state, deps, false);
            push_ui(state);
            notify(state, deps, crate::i18n::tf("已清空队列（{n} 项）").replace("{n}", &n.to_string()));
            queue_hud_sync(state);
        }
        AppEvt::QueueHudOpen => {
            // HUD 左键：打开面板并直接进「只看队列」视图。
            if state.settings.batch_mode == "Off" || state.batch_queue.is_empty() {
                return;
            }
            if !state.visible {
                show_popup(state, deps);
            }
            // show_popup 会把 queue_view 复位，必须在它之后置位。
            state.queue_view = true;
            refresh(state, deps, false);
            push_ui(state);
        }
        AppEvt::RowQueueGesture { idx: i, held } => {
            if !state.visible || state.items.is_empty() {
                return;
            }
            let idx = (state.row_base + i.max(0) as usize)
                .min(state.items.len().saturating_sub(1));
            // 占位槽位：先把这一槽取回来再判手势（拿不到真实行就当作普通点击/忽略）。
            fill_browse_range(state, deps, idx, idx + 1);
            if state.items.get(idx).is_some_and(is_placeholder) {
                return;
            }
            let Some(item) = state.items.get(idx).cloned() else {
                return;
            };
            let id = item.id;
            let in_queue = state.batch_queue.iter().any(|q| *q == id);
            // 语义由 `gesture` 的真值表定（docs/INTERACTIONS.md R4/R5），入参是
            // 点击那一刻算出的 `held`，不是常量。
            let action = crate::gesture::click_action(held, in_queue);
            if action == crate::gesture::ClickAction::Paste {
                // 判定的那一瞬到投递之间功能键松开了：按普通点击处理（粘贴语义），
                // 不悄悄变成入队。
                handle_row_click(state, deps, clipboard, i, false, false);
                return;
            }
            let t0 = std::time::Instant::now();
            #[cfg(windows)]
            crate::win_popup::write_data_log(
                "mode_debug.log",
                &format!(
                    "row-queue-gesture i={i} idx={idx} id={id:?} kind={:?} action={action:?} in_queue={in_queue} mode={} {}",
                    item.meta.kind.as_i64(),
                    state.settings.batch_mode,
                    keyboard_hook::modifier_debug()
                ),
            );
            // 标记「这次 Alt 是用来点选的」，松开 Alt 时不要再弹菜单。
            state.alt_click_used = true;
            // Off 模式下 Alt 点击自动切 FIFO：否则用户点半天没反应。
            let mut t_save = 0.0f64;
            if state.settings.batch_mode == "Off" {
                state.settings.batch_mode = "Fifo".to_string();
                let ts = std::time::Instant::now();
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
                t_save = ts.elapsed().as_secs_f64() * 1000.0;
            }
            let t_switch = t0.elapsed().as_secs_f64() * 1000.0;
            // 记录点击前的下一口（FIFO 队首 / LIFO 队尾）；点击入队/出队后若下一口变化，
            // 必须立即把新队首预写回剪贴板，否则隐藏态第一口 Ctrl+V 会贴到旧剪贴板
            // （典型现场：Alt+点选 A/B/C，剪贴板还停在 C，第一口直接贴出 C 并把 A 吞掉）。
            let head_before = queue_next(&state.settings.batch_mode, &state.batch_queue);
            // 入队/出队直接执行上面真值表算出的动作（R5）。
            match action {
                crate::gesture::ClickAction::Enqueue => {
                    // 统一走去重/移到队尾入口；即使未来手势真值表或事件重放发生变化，
                    // 也不能把同一个 ID 重复塞进队列造成 113/234 式重复粘贴。
                    push_batch_queue(&mut state.batch_queue, &state.settings.batch_mode, id);
                }
                crate::gesture::ClickAction::Dequeue => {
                    state.batch_queue.retain(|q| *q != id);
                }
                // 上面已经提前 return 过 Paste 分支。
                crate::gesture::ClickAction::Paste => {}
            }
            // R5：功能键按着把队列取消到 0（且开了"贴完回普通模式"）→ 自动切回 Off。
            if crate::gesture::switch_off_when_drained(
                state.batch_queue.len(),
                state.settings.batch_auto_off_when_empty,
                state.settings.batch_mode != "Off",
            ) {
                state.settings.batch_mode = "Off".to_string();
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
            }
            let head_after = queue_next(&state.settings.batch_mode, &state.batch_queue);
            if let Some(head) = queue_changed_head(
                &state.settings.batch_mode,
                head_before,
                &state.batch_queue,
            ) {
                stage_batch_head(state, deps, clipboard, head, "row-click");
            }
            sync_batch_watch(state);
            let t_watch = t0.elapsed().as_secs_f64() * 1000.0;
            refresh_tray(state, deps);
            let t_tray = t0.elapsed().as_secs_f64() * 1000.0;
            // **不要走 `refresh()`**：它会重新查库（本机 7000 条 / 115MB 库实测
            // merge 40ms 上下，首次最冷），角标要等这笔查询完才出现——第一下点选
            // 尤其明显。队列增减不改列表内容、也不改顺序，只重推一帧即可。
            push_after_queue_change(state, Some(id));
            queue_hud_sync(state);
            let t_refresh = t0.elapsed().as_secs_f64() * 1000.0;
            // 性能诊断：Alt 点选入队要「跟手」。>16ms（一帧）才落盘，
            // 分阶段一眼看出是哪段慢（settings 写盘 / 托盘图标重建 / 重排推帧）。
            #[cfg(windows)]
            if t0.elapsed().as_millis() > 16 {
                crate::win_popup::write_data_log(
                    "perf_click.log",
                    &format!(
                        "row-alt-toggle i={i} total={:.1}ms save={:.1} switch={:.1} watch={:.1} tray={:.1} redraw={:.1}",
                        t0.elapsed().as_secs_f64() * 1000.0,
                        t_save,
                        t_switch,
                        t_watch - t_switch,
                        t_tray - t_watch,
                        t_refresh - t_tray,
                    ),
                );
            }
        }
        AppEvt::RowClickMod { idx, shift, ctrl } => {
            handle_row_click(state, deps, clipboard, idx, shift, ctrl);
        }
        AppEvt::RowClicked(i) => {
            handle_row_click(
                state,
                deps,
                clipboard,
                i,
                keyboard_hook::click_shift(),
                keyboard_hook::click_ctrl(),
            );
        }
        AppEvt::RowDoubleClicked(i) => {
            #[cfg(windows)]
            crate::win_popup::append_debug_log(
                "hotkey_debug.log",
                &format!("row-dblclick i={i} visible={}", state.visible),
            );
            if state.visible {
                let idx = (state.row_base + i.max(0) as usize)
                    .min(state.items.len().saturating_sub(1));
                // 占位槽位双击：先取回真实行，取不回时不要拿占位行去粘贴。
                if fill_browse_range(state, deps, idx, idx + 1) && !is_placeholder(&state.items[idx]) {
                    activate_item_paste(state, deps, clipboard, idx);
                } else if !is_placeholder(&state.items[idx]) {
                    // 双击是「贴这一条」：批量模式开着也直接粘贴（入队只认 Alt+点击）。
                    activate_item_paste(state, deps, clipboard, idx);
                }
            }
        }
        AppEvt::FilterCycle => {
            if state.visible {
                if state.source_filter.take().is_some() {
                    refresh(state, deps, true);
                } else {
                    let next = next_filter_kind(&filter_kind(state));
                    apply_filter_set(state, next);
                    refresh(state, deps, true);
                }
            }
        }
        AppEvt::FilterSet(kind) => {
            if state.visible {
                apply_filter_set(state, &kind);
                refresh(state, deps, true);
            }
        }
        AppEvt::SearchSet(s) => {
            if state.visible && state.text_edit.is_none() && state.phrase_edit.is_none() {
                let s: String = s.chars().take(QUERY_MAX_CHARS).collect();
                if s != state.query {
                    query_programmatic(state, Some(&s));
                    refresh_input(state, deps);
                }
            }
        }
        AppEvt::MenuRequest(i) => {
            if state.visible {
                let idx =
                    (state.row_base + i.max(0) as usize).min(state.items.len().saturating_sub(1));
                select_single(state, idx);
                open_menu(state, deps, idx, false, false);
                reload_preview_if_open(state, deps);
                push_ui(state);
            }
        }
        AppEvt::MenuClose => {
            if state.menu_open {
                close_menu(state, "ui-menu-close");
                push_ui(state);
            }
        }
        AppEvt::MenuAction(action) => {
            if state.visible {
                // 预览底栏快捷钮也会发 MenuAction；菜单没开时 menu_index 是 -1，
                // 回落到当前选中行，避免误操作第 0 条。
                if state.menu_index < 0 {
                    state.menu_index = state.selected as i32;
                }
                menu_action(action, state, deps, clipboard);
            }
        }
        AppEvt::Key(k) => {
            if matches!(k, KeyEvt::WinV) {
                if state.fj.visible {
                    fj_hide(state, deps);
                }
                if state.visible {
                    hide_popup(state);
                } else {
                    state.qf.end_if_active();
                    state.vault_autotype = false;
                    show_popup(state, deps);
                }
                return;
            }
            if matches!(k, KeyEvt::BatchAdvance) {
                batch_advance(state, deps, clipboard);
                return;
            }
            if matches!(k, KeyEvt::TextActivity) {
                #[cfg(any(windows, target_os = "macos"))]
                note_text_activity(state);
                return;
            }
            // ===== 资源管理器空格快速预览（独立浮窗，不依赖主弹窗）=====
            if matches!(&k, KeyEvt::SpacePreviewClose) {
                crate::space_preview::disable();
                crate::space_preview::resume_pane_if_any();
                return;
            }
            if let KeyEvt::SpacePreviewOpen { frame } = &k {
                let frame = *frame;
                // explorer_shell 仅 Windows 编译；其他平台没有资源管理器选中采集，按「未选中」处理并收起预览。
                #[cfg(windows)]
                let files = crate::explorer_shell::selected_files_for_frame(frame);
                #[cfg(not(windows))]
                let files: Vec<String> = Vec::new();
                let path = files
                    .into_iter()
                    .find(|p| std::path::Path::new(p).is_file());
                if let Some(path) = path {
                    let style = crate::space_preview::SpaceStyle {
                        dark: theme_dark(&state.settings),
                        glass: theme_glass(&state.settings),
                        opacity: state.settings.popup_opacity,
                        accent: crate::settings::parse_accent_hex(&state.settings.ui_accent),
                        batch_mode: state.settings.batch_mode.clone(),
                        ocr_enabled: state.settings.image_ocr_enabled,
                        ocr_mode: state.settings.ocr_engine.clone(),
                    };
                    crate::space_preview::open(path, frame, style);
                } else {
                    crate::keyboard_hook::set_space_preview_open(false);
                    crate::space_preview::disable();
                }
                return;
            }
            // Ctrl+Shift+V：队列一次性批量粘贴。面板可见或队列监听中（全局隐藏态）都处理。
            if matches!(k, KeyEvt::PasteQueueAll) {
                if state.visible || !state.batch_queue.is_empty() {
                    paste_queue_all(state, deps, clipboard);
                }
                return;
            }
            // 面板可见时呼出热键由钩子翻成 KeyEvt，勿再当搜索字符。
            if matches!(k, KeyEvt::Toggle) {
                handle(AppEvt::Toggle, state, deps, clipboard);
                return;
            }
            // 面板可见时按 Vault 热键 = 关窗（隐藏时由全局热键走 VaultShow）。
            if matches!(k, KeyEvt::VaultHotkey) {
                crate::space_preview::disable_space_only();
                if state.visible {
                    hide_popup(state);
                    state.vault_autotype = false;
                }
                return;
            }
            if matches!(k, KeyEvt::FileJumpHotkey) {
                // 空格预览与文件搜索浮层互斥：别让两层叠着，也别把预览状态留到搜索面板里。
                crate::space_preview::disable_space_only();
                handle(
                    AppEvt::PluginEvt {
                        plugin: crate::plugin::FILEJUMP_ID,
                        payload: crate::plugin::PluginPayload::FjToggle,
                    },
                    state,
                    deps,
                    clipboard,
                );
                return;
            }
            if matches!(k, KeyEvt::BatchHotkey) {
                handle(AppEvt::BatchCycle, state, deps, clipboard);
                return;
            }
            // 快捷键录制（统一窗口；主弹窗此时必隐藏）。F 键等无文本键走钩子兜底。
            if let KeyEvt::RecordVk(vk, mods) = k {
                if state.plugin_open
                    && state.settings_win.recording() >= 0
                {
                    let slot = state.settings_win.recording();
                    crate::settings_win::handle_record_vk(&mut state.settings_win, vk, mods);
                    if state.settings_win.recording() < 0 {
                        sync_recorded_hotkeys(state, deps);
                        if slot == crate::settings_win::SLOT_RULE {
                            state.settings.passthrough_rules = state
                                .settings_win
                                .draft_settings()
                                .passthrough_rules
                                .clone();
                            let _ = crate::settings::save(&deps.settings_path, &state.settings);
                        }
                        if let Some(err) = apply_live_settings(state, deps) {
                            notify_error(state, deps, err);
                        }
                    }
                    push_plugin(state, deps);
                }
                return;
            }
            // FileJump 可见时键路由归 Picker（主弹窗此时必隐藏，互斥）
            if state.fj.visible {
                fj_key(k, state, deps);
                return;
            }
            if state.visible {
                // 主弹窗打开时行内小窗让路，避免双窗打架。
                if state.inline_visible || state.inline_preview_on {
                    hide_inline(state, deps);
                }
                handle_key(k, state, deps, clipboard);
                return;
            }
            // 主弹窗隐藏时：填充下拉窗键 + 行内补全键在此消费，其余键忽略。
            // 填充窗独立于主弹窗（handle_key 内按 fill_visible 守卫，可直接复用）。
            // 之前只转发行内键，填充键全被丢掉——窗看得见、上下/回车全没反应就是这么来的。
            if k.is_fill() {
                handle_key(k, state, deps, clipboard);
                return;
            }
            // 行内键转包络（与显式 handle(AppEvt::Toggle, …) 同 pattern，见上）。
            if k.is_inline() {
                return handle(
                    AppEvt::PluginEvt {
                        plugin: crate::plugin::INLINE_ID,
                        payload: crate::plugin::PluginPayload::InlineKey(k),
                    },
                    state,
                    deps,
                    clipboard,
                );
            }
        }
        // ===== 统一设置窗口（旧设置窗已删，见 git 历史）=====
        // 开机自启开关走统一窗「常规」组即时生效（落盘路径里 apply_live 会调 autostart::set）。
        AppEvt::TrayPause => {
            let paused = crate::policy::toggle_capture_paused();
            // 暂停不影响已打开的列表，只挡后续入库
            notify(
                state,
                deps,
                if paused {
                    "已暂停采集：之后的复制不再入库（再点托盘「继续采集」恢复）"
                } else {
                    "已恢复采集"
                },
            );
        }
        AppEvt::TrayClear => {
            tray_clear_flow(state, deps);
        }
        AppEvt::TrayRepairClipboard => {
            // 体检 + 修复放后台（最坏约 3 秒，含进程结束后的复检），先给个「在查」的反馈。
            toast(
                state,
                deps,
                "clipx",
                crate::i18n::t("正在检查剪贴板…"),
                None,
                false,
            );
            let tx = deps.evt_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(AppEvt::ClipRepairDone(crate::clip_repair::repair()));
            });
        }
        AppEvt::ClipRepairDone(outcome) => {
            use crate::clip_repair::RepairOutcome as R;
            match outcome {
                R::Healthy => {
                    state.clip_repair_armed = None;
                    notify_always(
                        state,
                        deps,
                        "剪贴板正常：复制 / 粘贴都能用，不需要修复",
                        false,
                    );
                }
                R::Repaired { name } => {
                    state.clip_repair_armed = None;
                    notify_always(
                        state,
                        deps,
                        crate::i18n::f1("已修复：结束卡死的 {} 后剪贴板恢复正常", name),
                        false,
                    );
                }
                R::Locked { name, pid } => {
                    // 普通应用占着剪贴板：第一次只报告 + 武装，30 秒内再点一次才强杀。
                    let armed = state
                        .clip_repair_armed
                        .map(|(p, at)| p == pid && at.elapsed() < std::time::Duration::from_secs(30))
                        .unwrap_or(false);
                    if armed {
                        state.clip_repair_armed = None;
                        let ending = crate::i18n::f1("正在结束占用的 {}…", &name);
                        toast(state, deps, "clipx", &ending, None, false);
                        let tx = deps.evt_tx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(AppEvt::ClipRepairForced(
                                crate::clip_repair::force_kill(pid),
                            ));
                        });
                    } else {
                        state.clip_repair_armed = Some((pid, std::time::Instant::now()));
                        notify_always(
                            state,
                            deps,
                            crate::i18n::f2(
                                "剪贴板被 {}（PID {}）占着，可能它卡住了：30 秒内再点一次托盘「修复剪贴板」，将强制结束它并修复",
                                name,
                                pid,
                            ),
                            true,
                        );
                    }
                }
                R::Failed { reason } => {
                    state.clip_repair_armed = None;
                    notify_always(state, deps, crate::i18n::f1("修复失败：{}", reason), true)
                }
                R::Unsupported => {
                    state.clip_repair_armed = None;
                    notify_always(
                        state,
                        deps,
                        "当前平台不需要剪贴板修复（独占问题只出现在 Windows）",
                        false,
                    )
                }
            }
        }
        AppEvt::ClipRepairForced(outcome) => {
            use crate::clip_repair::RepairOutcome as R;
            match outcome {
                R::Healthy => notify_always(
                    state,
                    deps,
                    "剪贴板已经恢复正常，不需要再结束任何程序",
                    false,
                ),
                R::Repaired { name } => notify_always(
                    state,
                    deps,
                    crate::i18n::f1("已修复：结束 {} 后剪贴板恢复正常", name),
                    false,
                ),
                R::Locked { name, pid } => notify_always(
                    state,
                    deps,
                    crate::i18n::f2(
                        "剪贴板仍被 {}（PID {}）占着；先关掉该程序再试一次",
                        name,
                        pid,
                    ),
                    true,
                ),
                R::Failed { reason } => {
                    notify_always(state, deps, crate::i18n::f1("强制修复失败：{}", reason), true)
                }
                R::Unsupported => notify_always(
                    state,
                    deps,
                    "当前平台不需要剪贴板修复（独占问题只出现在 Windows）",
                    false,
                ),
            }
        }
        AppEvt::SettingProcs(names) => {
            // 统一窗口排除区进程拾取（旧窗分支已随旧窗删除）。
            if state.plugin_open {
                state.plugin_procs = names;
                state.plugin_procs_loading = false;
                push_plugin(state, deps);
            }
        }
        AppEvt::OpenPlugin => {
            open_unified_window(state, deps);
        }
        // 托盘「关于」直达：按组 id 落位（找不到回落首行；顺序变了单测会挂）。
        AppEvt::OpenPluginAt(id) => {
            open_unified_window_at(state, deps, &id);
        }
        // 左侧导航选中：存序号 + 重推详情（窗口没开时 push 是空操作，只存）。
        AppEvt::PluginSelect(i) => {
            state.plugin_selected = i.max(0) as usize;
            crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
        }
        AppEvt::PluginClose => {
            // 关窗即清弹窗内存态（主密码/验证码不留）。
            if state.vault_dialog.open {
                close_vault_dialog(state, deps);
            }
            state.plugin_open = false;
            crate::plugin_win::hide();
        }
        // 托盘「新手引导」/ 启动自动引导：完整功能巡礼（Manual 形态）。
        AppEvt::OnboardingOpen => {
            open_onboarding(state, deps, crate::onboarding::Mode::Manual);
        }
        // 引导窗按钮：下一步 / 上一步 / 跳过 / 开始使用 / 打开设置。
        AppEvt::OnboardingAction(action) => {
            onboarding_action(state, deps, &action);
        }
        AppEvt::VaultPopupBtn => {
            // 底栏这颗三态：未启用 = 去启用（落位设置 → 密码库）；
            // 已启用未解锁 = 走解锁（Hello 优先，主密码兜底）；已解锁 = 锁定。
            if !state.settings.vault_enabled {
                // 旧版这里直接 return，于是按钮永远点不动；现在把点击变成
                // 唯一一条「去开启密码库」的路径，用户不用自己找设置分类。
                open_unified_window_at(state, deps, "vault");
                return;
            }
            if !state.visible {
                return;
            }
            if state.vault_busy {
                notify(state, deps, "vault 操作进行中，稍候再试");
                return;
            }
            if vault_is_unlocked(state) {
                state.vault_refresh_popup = true;
                vault_lock_flow(state, deps);
                return;
            }
            if crate::hello::hello_usable(&data_dir_of(deps)) {
                state.vault_refresh_popup = true;
                hello_unlock_flow(state, deps);
                return;
            }
            // 统一解锁入口：弹窗也走登录/解锁小窗（主密码框 + Hello 按钮），
            // 旧「搜索框里打密码」的隐藏流已退役——全应用只有一种解锁交互。
            open_vault_dialog(state, deps, VaultDialogMode::Unlock);
        }
        AppEvt::VaultDialogOpen(mode) => {
            // 统一窗密码库组动作行入口：0=登录 1=解锁。总开关关着时动作行
            // 不渲染，拒收兜底（防旧窗口实例残留回调）。
            if !state.settings.vault_enabled {
                return;
            }
            open_vault_dialog(state, deps, if mode == 1 {
                VaultDialogMode::Unlock
            } else {
                VaultDialogMode::Login
            });
        }
        AppEvt::VaultDialogClose => close_vault_dialog(state, deps),
        // 弹窗字段键入：只暂存不回推（UI 双向绑定已显示；回推光标会跳）。
        // 全部字段内存态：主密码/验证码关窗即清，永不落盘/日志。
        AppEvt::VaultDialogField(key, value) => {
            let d = &mut state.vault_dialog;
            match key.as_str() {
                "email" => d.email = value,
                "pw" => d.pw = value,
                "server" => d.server = value,
                "code" => d.code = value,
                "method" => {
                    // UiChip 点选：非法值防御性忽略。
                    if let Ok(m) = value.parse::<u8>() {
                        d.method = m;
                    }
                }
                _ => {}
            }
        }
        AppEvt::VaultDialogAction(act) => match act.as_str() {
            // 主按钮按 mode/step 分流（UI 只发动作名，状态在 logic 侧）。
            "submit" => {
                if state.vault_dialog.mode == VaultDialogMode::Unlock {
                    dialog_unlock(state, deps)
                } else if state.vault_dialog.step == 2 {
                    dialog_login_step2(state, deps)
                } else {
                    dialog_login_step1(state, deps)
                }
            }
            "send-email" => dialog_send_email_code(state, deps),
            "back" => {
                // 步骤 2 → 1：验证码清掉，密码保留（回步骤 1 可改邮箱/服务器）。
                let d = &mut state.vault_dialog;
                d.step = 1;
                d.code.clear();
                d.status.clear();
                d.status_warn = false;
                push_vault_dialog(state, deps);
            }
            "hello" => {
                if state.vault_busy {
                    push_vault_dialog(state, deps);
                    return;
                }
                state.vault_refresh_popup = state.visible;
                hello_unlock_flow(state, deps);
            }
            "switch" => {
                // 解锁报「还没登录」后的一键改向：字段保留（邮箱/密码可复用）。
                let d = &mut state.vault_dialog;
                d.mode = VaultDialogMode::Login;
                d.step = 1;
                d.suggest_login = false;
                d.status.clear();
                d.status_warn = false;
                push_vault_dialog(state, deps);
            }
            "server" => {
                state.vault_dialog.show_server = !state.vault_dialog.show_server;
                push_vault_dialog(state, deps);
            }
            _ => {}
        },
        // 无前缀融合建议回投：存缓存；弹窗开着刷一次（渲染门在
        // `vault_suggest_rows` 里：前台已变即弃，不会给错建议）。
        AppEvt::VaultSuggestReady { ctx, items } => {
            state.vault_cache.suggest = items;
            state.vault_cache.suggest_ctx = ctx;
            state.vault_cache.suggest_at = Some(std::time::Instant::now());
            // 填充窗等回填：自动出现（≥2 分门控）或钥匙/热键手动打开。
            if state.fill_pending_open
                && fill_open_from_cache(state, deps, state.fill_pending_auto)
            {
                return;
            }
            if state.visible {
                refresh(state, deps, false);
            }
        }
        // vault 后台操作完成：落会话/清缓存 → 常驻结果行 → 异步刷新状态 → push + toast。
        // 全程无同步 spawn，逻辑线程不冻。
        AppEvt::VaultOpDone(res) => {
            state.vault_busy = false;
            let exe = state.vault.exe().to_path_buf();
            if res.ok {
                match res.op {
                    VaultOp::Logout | VaultOp::Lock => {
                        // 换服/登出/锁定：旧会话作废（登出/锁定启动时已清，这里是补幂等）。
                        state.vault = Vault::new(&exe);
                        state.vault_cache = VaultCache::default();
                        // 下拉窗跟随关闭（锁态行已无意义）。
                        fill_hide(state, deps);
                    }
                    VaultOp::Login | VaultOp::Unlock | VaultOp::HelloUnlock => {
                        state.vault_autolock_cooldown_at = None;
                        if let Some(s) = res.session {
                            // 记住设备开着：会话顺手存 DPAPI（防后台线程存失败漏网）。
                            if state.settings.vault_hello_remember {
                                let _ = crate::hello::store_session(&data_dir_of(deps), &s);
                            }
                            state.vault =
                                Vault::with_session(&exe, Some(Zeroizing::new(s)));
                        }
                        state.vault_cache = VaultCache::default();
                        // 解锁弹窗里点的解锁（填充窗锁态行进来）：成功后回来继续填。
                        if state.fill_pending_open {
                            fill_open_request(state, deps, false);
                        }
                    }
                    VaultOp::Sync => {
                        state.vault_cache = VaultCache::default();
                    }
                }
            } else {
                // 失败只清易耗品（旧语义）：login/unlock 清缓存，会话保留不动，
                // apply/sync 什么都不动，logout/lock 启动时已清。
                if matches!(
                    res.op,
                    VaultOp::Login | VaultOp::Unlock | VaultOp::HelloUnlock
                ) {
                    state.vault_cache = VaultCache::default();
                }
            }
            // 登录/解锁弹窗开着：结果路由到弹窗（成功关窗清字段；2FA 进步骤 2；
            // 解锁报「还没登录」给一键改登录）。弹窗不开照旧 toast + 常驻行。
            if state.vault_dialog.open {
                let d = &mut state.vault_dialog;
                if res.ok {
                    // 成功即收场：清全部敏感字段（密码/验证码），关窗。
                    d.pw.clear();
                    d.code.clear();
                    d.status.clear();
                    d.status_warn = false;
                    d.suggest_login = false;
                    d.open = false;
                    crate::vault_dialog::hide();
                } else if res.needs_2fa && res.op == VaultOp::Login {
                    d.step = 2;
                    d.status = res.msg.clone();
                    d.status_warn = false;
                    d.suggest_login = false;
                } else {
                    d.status = res.msg.clone();
                    d.status_warn = true;
                    d.suggest_login =
                        res.op == VaultOp::Unlock && res.msg.contains("还没登录");
                }
                if !d.open {
                    crate::vault_dialog::hide();
                } else {
                    push_vault_dialog(state, deps);
                }
            }
            // 结果常驻显示在密码库组里（toast 4.5 秒就收，用户回来还能看见）。
            state.vault_msg = res.msg.clone();
            state.vault_busy_label.clear();
            // 状态刷新走异步探活（同步 spawn 要 3 秒，会再冻一次）。
            // 总开关在操作中途被关掉：不再探活，直接收尾。
            if state.settings.vault_enabled {
                request_vault_status_async(state, deps);
            }
            push_vault(state, deps);
            if res.ok {
                notify(state, deps, res.msg);
            } else if !state.vault_dialog.open {
                // 弹窗开着错误已在窗内展示，toast 不再重复轰炸。
                notify_error(state, deps, res.msg);
            }
            // 弹窗发起的操作（左下角按钮/主密码态回车）：弹窗还开着就地刷一次，
            // 搜 `bw xxx` 即见结果不用来回切窗口；其它来源的操作只软刷按钮态不断行。
            if state.visible {
                refresh(state, deps, state.vault_refresh_popup);
            }
            state.vault_refresh_popup = false;
        }
        // 后台 vault 探活回投：过代丢弃；结构与阶段同时落 WinState。
        AppEvt::VaultStatusReady { gen, probe } => {
            if gen != state.vault_status_gen {
                return;
            }
            let stage = crate::ux_status::vault_probe_stage(&probe);
            let mut status = crate::ux_status::vault_probe_status_text(&probe);
            if let crate::ux_status::VaultProbe::Info(server, email, st) = &probe {
                // bw 配置里实际指向的服务器记下来：登录弹窗预填用（用户在
                // 终端 bw config 过自建服务时，弹窗不该显示成「空=官方」）。
                state.settings_win.set_vault_server_seen(server.clone());
                // 内存会话与服务端状态不一致（会话过期）时以服务端为准报锁定；
                // daemon 持有会话时本进程无会话也算数（daemon 活着即有接管）。
                // 阶段按探活原文判定，不受这个展示口径影响。
                let shown = if st == "unlocked"
                    && !state.vault.has_session()
                    && clipx_vault::serve::try_client_fast().is_none()
                {
                    "locked"
                } else {
                    st.as_str()
                };
                status = clipx_vault::format_vault_status(server, email, shown);
            }
            state.settings_win.set_vault_stage(stage);
            state.settings_win.set_vault_status(status);
            push_plugin(state, deps);
        }
        AppEvt::VaultSelfCheckDone(msg) => {
            state.vault_check_busy = false;
            state.vault_msg = format!("自检：{msg}");
            let toast_msg = crate::i18n::fill(
                "密码库自检完成：{msg}",
                &[("{msg}", msg.as_str())],
            );
            notify(state, deps, toast_msg);
            push_vault(state, deps);
        }
        // ===== 统一配置行（全即时语义）=====
        // 每臂三步：改 live 设置 → 落盘 → apply_live_settings 全扇出。
        // toggle/choice/action 点后 push 刷新行；text/slider 不 push（光标/拖动会抖）。
        AppEvt::CfgBool(key) => {
            // 采集开关不是 Setting 项（运行时暂停位）：直调托盘同效路径，不落盘。
            if key == "capture" {
                let paused = crate::policy::toggle_capture_paused();
                notify(
                    state,
                    deps,
                    if paused {
                        "已暂停采集：之后的复制不再入库（再点即恢复）"
                    } else {
                        "已恢复采集"
                    },
                );
                refresh_tray(state, deps);
                push_plugin(state, deps);
                return;
            }
            if cfg_bool_apply(&mut state.settings, &key) {
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else {
                    // updates 刚从关切到开：补跑一次检查（旧 apply_settings 语义，见该函数）。
                    if key == "updates" && state.settings.check_updates {
                        crate::update::spawn_delayed(
                            deps.evt_tx.clone(),
                            state.settings.last_update_tag.clone(),
                            std::time::Duration::ZERO,
                            false,
                        );
                    }
                    // 只有「以管理员身份启动」这项设置变化才需要提权/降权重启。
                    // 以前写在 apply_live_settings 里：任何设置（含悬浮球「内容预览」）
                    // 一保存就把非提升实例拉 UAC 重启，配合互斥体探测句柄泄漏直接闪退。
                    match apply_live_settings(state, deps) {
                        Some(err) => notify_error(state, deps, err),
                        None if key == "admin" => reconcile_admin_elevation(state),
                        None => {}
                    }
                    // 图标藏起来后用户可能找不到入口：关掉那一刻就说清楚怎么呼出。
                    if key == "menubar" && !state.settings.show_menubar_icon {
                        notify(
                            state,
                            deps,
                            "菜单栏图标已隐藏：用热键呼出剪贴板，设置在窗口右上「更多」菜单里",
                        );
                    }
                    // 记住设备关掉=忘掉设备：删 DPAPI 会话文件（开只管开，存等下次解锁成功）。
                    if key == "hello" && !state.settings.vault_hello_remember {
                        crate::hello::clear_session(&data_dir_of(deps));
                    }
                    if key == "mcp" {
                        if !state.settings.mcp_enabled {
                            notify(state, deps, "MCP 服务已停用");
                        } else if let Some(err) = crate::mcp::status().error {
                            notify_error(
                                state,
                                deps,
                                crate::i18n::fill(
                                    "MCP 服务启动失败：{err}",
                                    &[("{err}", &err)],
                                ),
                            );
                        } else {
                            notify(
                                state,
                                deps,
                                crate::i18n::fill(
                                    "MCP 服务已启动：{url}（仅本机 127.0.0.1 可访问）",
                                    &[("{url}", &crate::mcp::http_url(state.settings.mcp_port))],
                                ),
                            );
                        }
                    }
                    crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
                    // 引导页可能正开着（如切语言/切主题/开关悬浮球）→ 顺带刷新一帧。
                    push_onboarding(state);
                }
            }
        }
        AppEvt::CfgText(key, text) => {
            // 会话级导入路径（旧 handle_text 同语义：只进 WinState，不落盘不扇出）。
            if key == "custom-path" {
                state.settings_win.set_import_path(&text);
                return;
            }
            // 每键尝试：合法即落盘+扇出；非法静默忽略（框里保留原文，旧保存校验同口径）。
            if cfg_text_apply(&mut state.settings, &key, &text) {
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else {
                    // trim/case 归一可能改写显示（如多余空格），失败才需要回推；
                    // 成功不 push（光标会跳）。
                    if let Some(err) = apply_live_settings(state, deps) {
                        notify_error(state, deps, err);
                    }
                    // MCP 端口变更需要刷新状态行（新端点 / 启动失败原因）；其余文本行不 push。
                    if key == "mcpport" {
                        let port = state.settings.mcp_port;
                        let st = crate::mcp::status();
                        if state.settings.mcp_enabled {
                            if let Some(err) = st.error {
                                notify_error(
                                    state,
                                    deps,
                                    crate::i18n::fill(
                                        "MCP 服务端口 {port} 启动失败：{err}",
                                        &[("{port}", &port.to_string()), ("{err}", &err)],
                                    ),
                                );
                            } else if st.running {
                                notify(
                                    state,
                                    deps,
                                    crate::i18n::fill(
                                        "MCP 服务已切换端口：{url}",
                                        &[("{url}", &crate::mcp::http_url(port))],
                                    ),
                                );
                            }
                        }
                        crate::plugin_win::push(
                            plugin_win_snapshot(state, deps),
                            state.plugin_selected,
                        );
                    }
                }
            }
        }
        AppEvt::CfgChoice(key, value) => {
            if cfg_choice_apply(&mut state.settings, &key, &value) {
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else {
                    if let Some(err) = apply_live_settings(state, deps) {
                        notify_error(state, deps, err);
                    }
                    crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
                    push_onboarding(state);
                }
            }
        }
        AppEvt::CfgSlider(key, v) => {
            if key == "opacity" {
                state.settings.popup_opacity = (v as f64).clamp(0.4, 1.0);
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else if let Some(err) = apply_live_settings(state, deps) {
                    notify_error(state, deps, err);
                } else {
                    if state.visible {
                        push_ui(state);
                    }
                }
            }
            // 其它滑杆拖动中不 push（重建会抖）；松手后的值已落盘，下次 push 即一致。
        }
        AppEvt::CfgAction(key) => match key.as_str() {
            "export" => export_history(state, deps),
            "import" => import_history(state, deps),
            "opendata" => {
                let dir = deps
                    .settings_path
                    .parent()
                    .unwrap_or(&deps.settings_path)
                    .to_string_lossy()
                    .into_owned();
                if !crate::update::open_url(&dir) {
                    notify_error(state, deps, crate::i18n::tf("打不开数据目录：{dir}").replace("{dir}", &dir.to_string()));
                }
            }
            "probe" => tray_probe_dialog(state, deps),
            "custom-import" => {
                let msg = state.settings_win.custom_import();
                notify(state, deps, msg);
                push_plugin(state, deps);
            }
            "custom-export" => {
                let msg = state.settings_win.custom_export();
                notify(state, deps, msg);
                push_plugin(state, deps);
            }
            "check" => check_updates_now(state, deps),
            "install" => start_update_install(state, deps),
            // ===== 密码库组（阶段门控行，见 section.rs）=====
            // 没装 CLI：唯一主按钮（下载内建包；进度走 PackProgress + toast）。
            "vault-dl-cli" => {
                if state.settings_win.bw_dl_progress() >= 0.0 {
                    return; // 下载已在跑（按钮行已换成进度条，防御性拒点）
                }
                state.settings_win.set_bw_dl_progress(0.0);
                crate::bw_pack::ensure_async(deps.settings_path.clone(), deps.evt_tx.clone());
                notify(state, deps, "Bitwarden CLI：开始下载（约 40MB，完成后自动启用）");
                push_vault(state, deps);
            }
            // 登录/解锁 → 独立弹窗（带 2FA 验证码支持；旧设置行流程已删）。
            "vault-login" => open_vault_dialog(state, deps, VaultDialogMode::Login),
            "vault-unlock" => open_vault_dialog(state, deps, VaultDialogMode::Unlock),
            "vault-lock" => {
                if !state.settings.vault_enabled {
                    return;
                }
                vault_lock_flow(state, deps)
            }
            "vault-selfcheck" => start_vault_selfcheck(state, deps),
            "vault-retry" => {
                if !state.settings.vault_enabled {
                    return;
                }
                request_vault_status_async(state, deps);
                notify(state, deps, "正在重新探活密码库状态…");
                push_vault(state, deps);
            }
            "vault-logout" => vault_logout_flow(state, deps),
            "vault-sync" => vault_sync_flow(state, deps),
            // 高级配置折叠（会话态不落盘）。
            "vault-adv" => {
                let v = !state.settings_win.vault_adv_open();
                state.settings_win.set_vault_adv_open(v);
                push_vault(state, deps);
            }
            "vault-clear-assoc" => {
                if state.settings.vault_assoc.is_empty() {
                    notify(state, deps, "应用关联记忆已是空的");
                } else {
                    state.settings.vault_assoc.clear();
                    let _ = crate::settings::save(&deps.settings_path, &state.settings);
                    notify(state, deps, "已清除应用关联记忆");
                }
                push_vault(state, deps);
            }
            "releases" => {
                if !crate::update::open_url(crate::settings_win::RELEASES_URL) {
                    notify_error(state, deps, "打不开下载页");
                }
            }
            "repo" => {
                if !crate::update::open_url(crate::settings_win::REPO_URL) {
                    notify_error(state, deps, "打不开项目主页");
                }
            }
            "clear" => plugin_clear_flow(state, deps),
            "clear_unpinned" => plugin_clear_unpinned_flow(state, deps),
            k if k.starts_with("mcp-") => mcp_action(state, deps, k),
            _ => {}
        },
        // 快捷键录制（后端复用 WinState，无头调用；overlay 显隐读 recording）。
        AppEvt::CfgRecord(slot) => {
            if state.plugin_open {
                crate::settings_win::handle_record(&mut state.settings_win, slot);
                push_plugin(state, deps);
            }
        }
        AppEvt::PluginKey(text, mods, repeat) => {
            if !state.plugin_open {
                return;
            }
            let slot = state.settings_win.recording();
            crate::settings_win::handle_slint_key(&mut state.settings_win, &text, mods, repeat);
            if state.settings_win.recording() < 0 && slot >= 0 {
                // 录制结束（捕获或 Esc 取消）：draft 热键同步到 live（无变化时内容相同，
                // 存一次+重注册一次，代价可忽略）；规则槽 100 捕获时规则一并同步。
                sync_recorded_hotkeys(state, deps);
                if slot == crate::settings_win::SLOT_RULE {
                    state.settings.passthrough_rules =
                        state.settings_win.draft_settings().passthrough_rules.clone();
                    let _ = crate::settings::save(&deps.settings_path, &state.settings);
                }
                if let Some(err) = apply_live_settings(state, deps) {
                    notify_error(state, deps, err);
                }
            }
            push_plugin(state, deps);
        }
        AppEvt::PluginKeyRel(text) => {
            if state.plugin_open {
                crate::settings_win::handle_slint_rel(&mut state.settings_win, &text);
            }
        }
        // 短语编辑器（live 直写；下标用插件侧独立位，与旧窗双轨）。
        AppEvt::PhraseSel(i) => {
            let n = state.settings.phrases.len();
            state.plugin_phrase_index = (i.max(0) as usize).min(n.saturating_sub(1));
            push_plugin(state, deps);
        }
        AppEvt::PhraseAdd => {
            state.settings.phrases.push(crate::settings::QuickPaste::default());
            state.plugin_phrase_index = state.settings.phrases.len().saturating_sub(1);
            if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                notify_error(state, deps, "设置保存失败");
            }
            push_plugin(state, deps);
        }
        AppEvt::PhraseDel => {
            let i = state.plugin_phrase_index.min(state.settings.phrases.len().saturating_sub(1));
            if i < state.settings.phrases.len() {
                state.settings.phrases.remove(i);
                state.plugin_phrase_index =
                    state.plugin_phrase_index.min(state.settings.phrases.len().saturating_sub(1));
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                }
            }
            push_plugin(state, deps);
        }
        AppEvt::PhraseTrig(t) => {
            let i = state.plugin_phrase_index;
            if let Some(p) = state.settings.phrases.get_mut(i) {
                p.phrase = t;
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
            }
            // 短语消费侧读 live，无副作用要扇；不 push（光标会跳）。
        }
        AppEvt::PhraseBody(t) => {
            let i = state.plugin_phrase_index;
            if let Some(p) = state.settings.phrases.get_mut(i) {
                p.content = t;
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
            }
        }
        // 拓展包下载（插件详情「关联拓展包」按钮）：ocr-models 复用拓展包通道，
        // bw 走内建下载；其它 id 忽略。
        // 精度引擎常开（默认 feature），`--no-default-features` 构建无按钮，到不了这里。
        AppEvt::PackDownload(id) => {
            if id == "ocr-models" {
                #[cfg(feature = "ocr-rapid")]
                {
                    let dir = crate::ocr_pack::models_dir(&deps.settings_path);
                    crate::ocr_pack::ensure_async(dir, deps.evt_tx.clone());
                    notify(state, deps, "OCR 精度引擎：开始下载（完成提示重启生效）");
                }
            } else if id == "bw" {
                state.settings_win.set_bw_dl_progress(0.0);
                crate::bw_pack::ensure_async(deps.settings_path.clone(), deps.evt_tx.clone());
                notify(state, deps, "Bitwarden CLI：开始下载（约 40MB，完成后自动启用）");
                push_vault(state, deps);
            }
        }
        // 拓展包下载进度 tick：toast 进度条 + 阶段 A 进度行（不蹭更新通道）。
        AppEvt::PackProgress { id, pct } => {
            if id == "bw" {
                state.settings_win.set_bw_dl_progress(pct);
                toast(
                    state,
                    deps,
                    "正在下载 Bitwarden CLI",
                    &format!("{}%", (pct.clamp(0.0, 1.0) * 100.0) as i32),
                    Some(pct.clamp(0.0, 1.0)),
                    false,
                );
                // 密码库组开着才重推（每次 tick 全量重算 sections，别白算；
                // 组序是单测锁定的常量，见 `VAULT_SECTION_INDEX`）。
                if state.plugin_open
                    && state.plugin_selected == crate::section::VAULT_SECTION_INDEX
                {
                    push_vault(state, deps);
                }
            }
        }
        // bw 内建下载完成：vault_exe 指向内建路径并落盘，会话重建，管理窗口刷新。
        AppEvt::BwReady(exe) => {
            // 进度条收尾（密码库组阶段 A 的下载行换成登录 CTA）。
            state.settings_win.set_bw_dl_progress(-1.0);
            if let Err(msg) = apply_bw_ready_exe(&mut state.settings, &deps.settings_path, exe) {
                notify_error(state, deps, msg);
            } else {
                state.vault = Vault::open_env(state.settings.vault_exe.clone())
                    .unwrap_or_else(|| Vault::new(state.settings.vault_exe.clone()));
                state.vault_cache = VaultCache::default();
                crate::plugin_win::push(plugin_win_snapshot(state, deps), state.plugin_selected);
                // 新 CLI 到位：探活刷新阶段（NoCli → LoggedOut/Locked）。
                if state.settings.vault_enabled {
                    request_vault_status_async(state, deps);
                }
                notify(state, deps, "Bitwarden CLI 就绪：点「登录」开始使用 `bw ` 搜索");
            }
            push_vault(state, deps);
        }
        AppEvt::ExclAdd => {
            // 统一窗口单入口（旧窗分支已随旧窗删除）：live 直写 + 落盘 + 扇出。
            match state.plugin_procs.get(state.plugin_proc_index).cloned() {
                None => notify_error(state, deps, "未选择进程"),
                Some(name)
                    if state
                        .settings
                        .exclusion_apps
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&name)) =>
                {
                    notify_error(state, deps, "已在名单中");
                }
                Some(name) => {
                    state.settings.exclusion_apps.push(name);
                    state.settings.exclusion_apps.sort();
                    if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                        notify_error(state, deps, "设置保存失败");
                    } else if let Some(err) = apply_live_settings(state, deps) {
                        notify_error(state, deps, err);
                    }
                    push_plugin(state, deps);
                }
            }
        }
        AppEvt::PluginProcSel(i) => {
            let n = state.plugin_procs.len();
            state.plugin_proc_index = (i.max(0) as usize).min(n.saturating_sub(1));
            push_plugin(state, deps);
        }
        AppEvt::ExclDel(i) => {
            // 统一窗口单入口（旧窗分支已随旧窗删除）：live 直写。
            let idx = i.max(0) as usize;
            if idx < state.settings.exclusion_apps.len() {
                state.settings.exclusion_apps.remove(idx);
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else if let Some(err) = apply_live_settings(state, deps) {
                    notify_error(state, deps, err);
                }
            }
            push_plugin(state, deps);
        }
        AppEvt::RuleDel(i) => {
            let idx = i.max(0) as usize;
            if idx < state.settings.passthrough_rules.len() {
                state.settings.passthrough_rules.remove(idx);
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else if let Some(err) = apply_live_settings(state, deps) {
                    notify_error(state, deps, err);
                }
            }
            push_plugin(state, deps);
        }
        AppEvt::CustomDel(i) => {
            if !state.settings_win.custom_remove(i.max(0) as usize) {
                notify_error(state, deps, "删除失败");
            }
            push_plugin(state, deps);
        }
        AppEvt::BatchCycle => {
            cycle_batch_mode(state, deps);
        }
        AppEvt::BatchSet(mode) => {
            apply_batch_set(state, deps, &mode);
        }
        AppEvt::BatchPin(mode) => {
            apply_batch_pin(state, deps, &mode);
        }
        AppEvt::BatchMenu => {
            if state.visible {
                let idx = if state.items.is_empty() {
                    0
                } else {
                    state.selected.min(state.items.len() - 1)
                };
                open_menu(state, deps, idx, false, true);
                push_ui(state);
            }
        }
        AppEvt::PinWindow => {
            state.window_pinned = !state.window_pinned;
            if state.visible {
                push_ui(state);
            }
        }
        AppEvt::AppearancePref { key, value } => {
            if apply_appearance_pref(&mut state.settings, &key, &value) {
                if crate::settings::save(&deps.settings_path, &state.settings).is_err() {
                    notify_error(state, deps, "设置保存失败");
                } else {
                    if let Some(err) = apply_live_settings(state, deps) {
                        notify_error(state, deps, err);
                    }
                    if state.visible {
                        push_ui(state);
                    }
                }
            }
        }
        AppEvt::PopupDragged(_dx, _dy) => {
            // GPUI 弹窗自己处理标题栏拖动。
        }
        AppEvt::PopupResized { width, height } => {
            let chrome = POPUP_CHROME * 2.0;
            // 预览是独立右侧浮层，主窗宽度不再含 PREVIEW_W。
            // 丢弃明显是 DPI/SetWindowPos 反馈的异常尺寸，避免写爆 settings。
            if width > 900.0 || height > 800.0 {
                return;
            }
            let next_w = (width - chrome).clamp(280.0, 720.0);
            let content_h = (height - chrome).clamp(200.0, 720.0);
            if (next_w as f64 - state.settings.popup_width).abs() < 1.0
                && (content_h as f64 - state.settings.popup_height).abs() < 1.0
            {
                return;
            }
            state.settings.popup_width = next_w as f64;
            state.settings.popup_height = content_h as f64;
            state.settings.popup_max_height =
                state.settings.popup_max_height.max(content_h as f64);
            let _ = crate::settings::save(&deps.settings_path, &state.settings);
        }
        AppEvt::TextEditChanged(s) => {
            if let Some(e) = state.text_edit.as_mut() {
                e.buffer = s;
            }
        }
        AppEvt::PhraseEditChanged(s) => {
            if let Some(e) = state.phrase_edit.as_mut() {
                e.buffer = s;
            }
        }
        AppEvt::PreviewZoom(z) => request_preview_hires(state, z),
        AppEvt::PreviewDoubleClick => {
            // GPUI 图上双击已在 PreviewFloat 内选整行；不再复制全文关窗。
        }
        AppEvt::PreviewTextFocus(focused) => {
            state.preview_text_focused = focused && state.preview_open;
            if !focused {
                crate::keyboard_hook::clear_preview_text_selection();
            }
        }
        AppEvt::PreviewDocCopied(text) => {
            if !state.visible || !state.preview_open || text.trim().is_empty() {
                return;
            }
            copy_text_and_record(state, deps, clipboard, &text, "已复制选区");
        }
        AppEvt::PreviewSelectOcrPoint(x, y) => {
            if !state.visible || !state.preview_open {
                return;
            }
            let Some(p) = state.preview.as_ref() else {
                return;
            };
            // 点中取框选中，点空清选区；一律不复制不关弹窗。
            match ocr_unit_at(&p.ocr_lines, x, y) {
                Some((text, r)) => {
                    let (xa, xb, ya, yb) = (r[0], r[1], r[2], r[3]);
                    state.preview_sel = Some([xa.min(xb), ya.min(yb), xa.max(xb), ya.max(yb)]);
                    state.preview_sel_text = Some(text);
                }
                None => {
                    state.preview_sel = None;
                    state.preview_sel_text = None;
                }
            }
            push_ui(state);
        }
        AppEvt::PreviewSelectOcrRect(x0, y0, x1, y1) => {
            if !state.visible || !state.preview_open {
                return;
            }
            let (xa, xb) = (
                x0.min(x1).clamp(0.0, 1.0),
                x0.max(x1).clamp(0.0, 1.0),
            );
            let (ya, yb) = (
                y0.min(y1).clamp(0.0, 1.0),
                y0.max(y1).clamp(0.0, 1.0),
            );
            if xb - xa < 0.005 && yb - ya < 0.005 {
                state.preview_sel = None;
                state.preview_sel_text = None;
            } else {
                state.preview_sel = Some([xa, ya, xb, yb]);
                let text = state
                    .preview
                    .as_ref()
                    .map(|p| ocr_lines_in_rect(&p.ocr_lines, xa, ya, xb, yb))
                    .unwrap_or_default();
                state.preview_sel_text = if text.trim().is_empty() {
                    None
                } else {
                    Some(text)
                };
            }
            push_ui(state);
        }
        AppEvt::PreviewSelectOcrWords { from, to } => {
            if !state.visible || !state.preview_open {
                return;
            }
            let Some(p) = state.preview.as_ref() else {
                return;
            };
            let words = flatten_ocr_words(&p.ocr_lines);
            if words.is_empty() {
                state.preview_sel = None;
                state.preview_sel_text = None;
                push_ui(state);
                return;
            }
            let last = words.len() - 1;
            let a = from.min(to).min(last);
            let b = from.max(to).min(last);
            let text = ocr_text_in_word_range(&words, a, b);
            let mut x0 = 1.0f32;
            let mut y0 = 1.0f32;
            let mut x1 = 0.0f32;
            let mut y1 = 0.0f32;
            for w in &words[a..=b] {
                x0 = x0.min(w.x);
                y0 = y0.min(w.y);
                x1 = x1.max(w.x + w.w);
                y1 = y1.max(w.y + w.h);
            }
            state.preview_sel = Some([x0, y0, x1.min(1.0), y1.min(1.0)]);
            state.preview_sel_text = if text.trim().is_empty() {
                None
            } else {
                Some(text)
            };
            push_ui(state);
        }
        AppEvt::PreviewCopySelection => {
            if !state.visible || !state.preview_open {
                return;
            }
            copy_preview_sel(state, deps, clipboard);
        }
        AppEvt::PreviewSearchSelection => {
            if !state.visible || !state.preview_open {
                return;
            }
            search_preview_sel(state, deps);
        }
        AppEvt::LinkMetaLoading { url } => {
            if !state.preview_open {
                return;
            }
            let cur = state
                .preview
                .as_ref()
                .map(|p| p.text.trim().to_string())
                .unwrap_or_default();
            let Some(norm) = crate::link_meta::normalize_url(&cur) else {
                return;
            };
            if norm != url {
                return;
            }
            state.link_meta_url = url;
            state.link_meta_loading = true;
            push_ui(state);
        }
        AppEvt::LinkMetaReady { url, meta } => {
            if !state.preview_open {
                return;
            }
            let cur = state
                .preview
                .as_ref()
                .map(|p| p.text.trim().to_string())
                .unwrap_or_default();
            let Some(norm) = crate::link_meta::normalize_url(&cur) else {
                return;
            };
            if norm != url {
                return;
            }
            state.link_meta_url = url;
            state.link_meta_loading = false;
            state.link_meta = Some(meta);
            push_ui(state);
        }
        AppEvt::PreviewStepImage(delta) => {
            if !state.visible || !state.preview_open {
                return;
            }
            let _ = preview_step_image(state, deps, delta);
        }
        AppEvt::PreviewSelectImage(idx) => {
            if !state.visible || !state.preview_open {
                return;
            }
            let Some(p) = state.preview.as_ref() else { return };
            if p.file_paths.is_empty() { return; }
            let target = idx.min(p.file_paths.len() - 1);
            if target != p.file_idx {
                let _ = preview_show_file_index(state, deps, target);
            }
        }
        AppEvt::CopyPlain(text) => {
            if text.is_empty() { return; }
            let Some(ctx) = clipboard else {
                notify_error(state, deps, "剪贴板不可用");
                return;
            };
            deps.gate.arm();
            if paste::write_text(ctx, &text).is_ok() {
                notify(state, deps, crate::i18n::tf("已复制 {text}").replace("{text}", &text.to_string()));
            } else {
                notify_error(state, deps, "复制失败");
            }
        }
        AppEvt::MiddlePreview(i) => {
            if i >= 0 {
                let idx = (state.row_base + i as usize).min(state.items.len().saturating_sub(1));
                fill_browse_range(state, deps, idx, idx + 1);
                select_single(state, idx);
                if !state.preview_open {
                    toggle_preview(state, deps);
                } else {
                    reload_preview_if_open(state, deps);
                    push_ui(state);
                }
            }
        }
        AppEvt::ListScrolled(approx) => {
            if !state.visible || state.items.is_empty() {
                return;
            }
            let approx = (approx.max(0) as usize).min(state.items.len().saturating_sub(1));
            if approx != state.first_visible {
                state.first_visible = approx;
                clamp_first_visible(state);
            }
            // 视口（含 overscan）落进未取区间（拖滚动条 / 甩动 / End）：把这一段槽位取实。
            let vis = visible_rows(state).max(1);
            if fill_browse_range(
                state,
                deps,
                state.first_visible,
                state.first_visible + vis + ROW_OVERSCAN,
            ) {
                push_ui(state);
            }
            request_window_thumbs(state, deps);
        }
        AppEvt::UpdateDemo(which) => {
            // 仅 UI 自检：把「更新」区摆成各形态，让快照覆盖到不靠真实网络才能出现的分支。
            let (status, busy, progress, warn, avail) = match which.as_str() {
                "checking" => ("正在检查更新（当前 0.10.7）…", true, -1.0, false, None),
                "downloading" => (
                    "正在下载 clipx-0.10.8-setup.exe · 3.2 MB / 9.6 MB",
                    true,
                    0.33,
                    false,
                    Some(true),
                ),
                "downloading-nolen" => ("正在下载 clipx-0.10.8-setup.exe", true, -1.0, false, Some(true)),
                "available" => (
                    "发现新版本 v0.10.8（当前 0.10.7），可点「下载并安装」立即更新",
                    false,
                    -1.0,
                    false,
                    Some(true),
                ),
                "failed" => (
                    "检查更新失败：连不上 GitHub（网络/代理问题）",
                    false,
                    -1.0,
                    true,
                    None,
                ),
                // idle 及其他：回到初始态
                _ => (
                    "当前版本 0.10.7。点「检查更新」获取最新版本。",
                    false,
                    -1.0,
                    false,
                    Some(false),
                ),
            };
            push_update_state(state, deps, status, busy, progress, warn, avail);
        }
        AppEvt::BatchDemo(which) => {
            // 仅 UI 自检：把模式摆好、队列灌 3 条（这样胶囊会显示计数、行内出「队列 n」角标），
            // 让快照一次覆盖托盘图标 / 胶囊颜色 / 列表选中行颜色三处。
            let mode = demo_mode_name(&which);
            state.settings.batch_mode = mode.to_string();
            state.batch_queue = demo_queue_for(mode, &state.items);
            crate::settings_win::set_last_mode(mode);
            sync_batch_watch(state);
            refresh_tray(state, deps);
            refresh(state, deps, true);
        }
        AppEvt::OnbQueueTry(which) => {
            // 引导页「试用一下」：真实切到该队列模式并放入最多 3 条示例；
            // 只切模式不覆盖用户已有队列；试用态在结束试用 / 离开引导时完整还原。
            onb_queue_trial_start(state, deps, &which);
            push_onboarding(state);
        }
        AppEvt::OnbQueueStop => {
            onb_queue_trial_stop(state, deps);
            refresh(state, deps, true);
            push_onboarding(state);
        }
        AppEvt::OnbDemo(spec) => {
            // 仅 UI 自检：直接打开引导页并跳到指定步骤（拍完即退）。
            // 可选 `@fifo` / `@lifo` 后缀先点一次「试用一下」（如 `first:2@fifo`），用于抓拍试用态。
            let mut parts = spec.splitn(2, ':');
            let mode = match parts.next().unwrap_or("upgrade") {
                "first" => crate::onboarding::Mode::FirstRun,
                "manual" => crate::onboarding::Mode::Manual,
                _ => crate::onboarding::Mode::Upgrade,
            };
            let seg = parts.next().unwrap_or("0");
            let (step, trial) = match seg.split_once('@') {
                Some((a, b)) => (a.parse().ok().unwrap_or(0), Some(b.to_string())),
                None => (seg.parse().ok().unwrap_or(0), None),
            };
            open_onboarding(state, deps, mode);
            state.onboarding_step = step;
            if let Some(which) = trial {
                refresh(state, deps, true);
                onb_queue_trial_start(state, deps, &which);
            }
            crate::onboarding::push(onboarding_snapshot(state));
        }
        AppEvt::UpdateProgress {
            text,
            progress,
            done,
        } => {
            state.notice = text.clone();
            // 关于组状态行与进度条同步推进：`None` → 不确定态（-1）；
            // 终态（done）时停止「更新中」形态，让按钮恢复可点，进度条收起。
            push_update_state(
                state,
                deps,
                text.clone(),
                !done,
                progress.unwrap_or(-1.0),
                false,
                None,
            );
            toast(state, deps, crate::i18n::t("正在更新"), &text, progress, false);
            refresh_tray(state, deps);
        }
        AppEvt::PackNotice { id, text, warn } => {
            // OCR / bw 拓展包自己的提示：只走提示条，**不碰**更新状态区。
            // bw 失败要收掉阶段 A 的下载进度（BwReady 成功路径收成功态）。
            if id == "bw" {
                if state.settings_win.bw_dl_progress() >= 0.0 {
                    state.settings_win.set_bw_dl_progress(-1.0);
                    push_vault(state, deps);
                }
            } else {
                // OCR 再留下一页内状态，避免 toast 收起后用户不知道要重启或重试。
                if warn {
                    state.settings_win.set_ocr_last_error(text.clone());
                } else {
                    state.settings_win.set_ocr_last_error("");
                }
            }
            if warn {
                notify_error(state, deps, text);
            } else {
                notify(state, deps, text);
            }
            if state.plugin_open {
                push_plugin(state, deps);
            }
        }
        AppEvt::UpdateLatest(current) => {
            push_update_state(
                state,
                deps,
                format!("已是最新版本 {current}"),
                false,
                -1.0,
                false,
                Some(false),
            );
            notify(state, deps, crate::i18n::tf("已是最新版本 {current}").replace("{current}", &current.to_string()));
        }
        AppEvt::UpdateCheckFailed => {
            push_update_state(
                state,
                deps,
                "检查更新失败：连不上 GitHub（网络/代理问题）",
                false,
                -1.0,
                true,
                None,
            );
            notify_error(
                state,
                deps,
                "检查更新失败：连不上 GitHub（网络/代理问题），稍后再试",
            );
        }
        AppEvt::ToastDismiss => hide_toast(state, deps),
        AppEvt::InlineAcceptResult { error, message } => {
            if error {
                notify_error(state, deps, message);
            } else {
                notify(state, deps, message);
            }
        }
        AppEvt::OpenUrl(url) => {
            // 交给系统默认浏览器；打不开就把链接留在提示条上，用户可手抄。
            if !crate::update::open_url(&url) {
                notify_error(state, deps, crate::i18n::tf("打不开链接：{url}").replace("{url}", &url.to_string()));
            }
        }
        // ===== 插件事件（Step 2b：按 id 路由，载荷分发进插件）=====
        AppEvt::PluginEvt { plugin, payload } => {
            use crate::plugin::PluginPayload as P;
            // 路由打点：只记插件名 + 载荷类型名（内容永不落盘，见 payload_name）。
            // 验证期定位"谁吃了事件/谁没收到事件"只看这一个文件。
            // 故意走无条件落盘（append_debug_log 受 CLIPX_DEBUG 门控，默认关闭）：
            // 单行短、量小（按键级），512KB 自动轮转。
            crate::win_popup::write_data_log(
                "plugin_evt.log",
                &format!(
                    "route plugin={plugin} payload={}",
                    crate::plugin::payload_name(&payload)
                ),
            );
            if plugin == state.qf.id() {
                let ctx = crate::plugin::PluginCtx {
                    settings: &state.settings,
                    evt_tx: &deps.evt_tx,
                    main_visible: state.visible,
                };
                state.qf.on_plugin_event(payload, &ctx);
            } else if plugin == crate::plugin::FILEJUMP_ID {
                match payload {
                    P::FjCollected { gen, items } => fj_on_collected(state, deps, gen, items),
                    P::FjEvResults { gen, items } => fj_on_ev_results(state, deps, gen, items),
                    P::FjFolder { dialog, folder } => fj_on_folder(state, deps, dialog, folder),
                    P::FjNavigated {
                        gen,
                        path,
                        ok,
                        is_file,
                    } => fj_on_navigated(state, deps, gen, path, ok, is_file),
                    P::FjAuto(d) => fj_on_auto(state, deps, d),
                    P::FjDialogMoved => fj_on_dialog_moved(state, deps),
                    P::FjDialogGone => fj_on_dialog_gone(state, deps),
                    P::FjToggle => fj_on_toggle(state, deps),
                    P::FjRowActivated(i) => fj_on_row(state, deps, i),
                    P::FjWheel(delta) => fj_on_wheel(state, deps, delta),
            P::FjClearQuery => fj_on_clear_query(state, deps),
            P::FjMenuOpen(i) => fj_on_menu_open(state, deps, i),
            P::FjMenuClose => fj_on_menu_close(state, deps),
            P::FjToggleFav => fj_on_menu_toggle_fav(state, deps),
            P::FjCopyPath => fj_on_copy_path(state, deps, clipboard),
                    P::FjDragged(dx, dy) => fj_on_drag(state, deps, dx, dy),
                    other => {
                        crate::win_popup::write_data_log(
                            "plugin_evt.log",
                            &format!(
                                "filejump 收到非 FJ 载荷（已忽略）: {}",
                                crate::plugin::payload_name(&other)
                            ),
                        );
                    }
                }
            } else if plugin == crate::plugin::INLINE_ID {
                match payload {
                    P::InlineKey(k) => handle_inline_key(k, state, deps, clipboard),
                    // Slint 行下标是开窗切片内的相对位置，还原成绝对下标。
                    P::InlineActivate(i) => {
                        inline_activate(state, deps, clipboard, state.inline_offset as i32 + i)
                    }
                    P::InlineDismissed => inline_on_dismissed(state, deps),
                    other => {
                        crate::win_popup::write_data_log(
                            "plugin_evt.log",
                            &format!(
                                "inline 收到非行内载荷（已忽略）: {}",
                                crate::plugin::payload_name(&other)
                            ),
                        );
                    }
                }
            } else {
                crate::win_popup::append_debug_log(
                    "plugin_evt.log",
                    &format!("未知插件事件 id={plugin}（已忽略）"),
                );
            }
        }
        // worker/watcher/follow/触发/行动作回投已收成 PluginEvt 包络，见上方分发 + fj_on_* helper。
        AppEvt::UpdateAvailable(tag) => {
            // 曾经这里是「同 tag 直接 return」：省掉了重复提示，但手动点「检查更新」
            // 时也会被吞掉——用户看到的就是「点了没反应」。改为一律给出反馈，
            // 只有「触发自动下载」才要求是首次发现（避免每次检查都重下一遍）。
            let first_time = state.settings.last_update_tag.as_deref() != Some(tag.as_str());
            if first_time {
                state.settings.last_update_tag = Some(tag.clone());
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
            }
            let cur = env!("CARGO_PKG_VERSION");
            if state.settings.auto_update && first_time {
                push_update_state(
                    state,
                    deps,
                    format!("发现新版本 {tag}（当前 {cur}），正在自动下载安装…"),
                    true,
                    0.0,
                    false,
                    Some(true),
                );
                notify(state, deps, crate::i18n::tf("发现新版本 {tag}（当前 {cur}），开始自动更新…").replace("{tag}", &tag.to_string()).replace("{cur}", &cur.to_string()));
                crate::update::download_and_install(deps.evt_tx.clone(), Some(tag));
            } else {
                // 按钮就在关于页「更新」区，不再是托盘（v0.10.6 瘦身后托盘已无此项）。
                push_update_state(
                    state,
                    deps,
                    format!("发现新版本 {tag}（当前 {cur}），可点「下载并安装」立即更新"),
                    false,
                    -1.0,
                    false,
                    Some(true),
                );
                notify(state, deps, crate::i18n::tf("发现新版本 {tag}（当前 {cur}）· 设置「关于」页 → 下载并安装").replace("{tag}", &tag.to_string()).replace("{cur}", &cur.to_string()));
            }
        }
        // 热键注册结果：失败必须说出来，否则用户只会看到「按了没反应」，
        // 只能靠重启猜（默认 Ctrl+` 被占用时就是这个坑）。
        AppEvt::HotkeyReport { ok, failed } => {
            crate::win_popup::append_debug_log(
                "hotkey_debug.log",
                &format!("report ok={ok} failed={failed:?}"),
            );
            if !failed.is_empty() {
                notify(state, deps, crate::i18n::f1("快捷键 {} 没能注册：多半已被其他程序占用，换一个再试", failed.join("、")));
            }
        }
        // WPF 版历史首启自动导入完成（后台线程回投）
        AppEvt::WpfImported {
            inserted,
            skipped_dup,
            bad,
            source,
            raised,
        } => {
            crate::win_popup::append_debug_log(
                "wpf_import.log",
                &format!("applied source={source} inserted={inserted} dup={skipped_dup} bad={bad}"),
            );
            if raised.is_some() {
                // 容量被抬到 WPF 档：重载设置，别让 state 与磁盘不一致。
                state.settings = crate::settings::load(&deps.settings_path);
                deps.store.set_limits(clipx_store::StoreLimits {
                    max_items: state.settings.max_items,
                    max_image_items: state.settings.max_image_items,
                });
            }
            if inserted > 0 || skipped_dup > 0 {
                let mut msg = format!("已从 WPF 版导入 {inserted} 条历史");
                if skipped_dup > 0 {
                    msg.push_str(&format!("，{skipped_dup} 条重复跳过"));
                }
                if bad > 0 {
                    msg.push_str(&format!("，{bad} 条坏行跳过"));
                }
                notify(state, deps, msg);
            }
            if state.visible {
                refresh(state, deps, true);
            }
        }
        AppEvt::WpfImportFailed(e) => {
            notify(state, deps, crate::i18n::tf("WPF 历史导入失败：{e}").replace("{e}", &e.to_string()));
        }
        AppEvt::SysHistoryBackfilled {
            inserted,
            skipped_dup,
        } => {
            crate::win_popup::append_debug_log(
                "syshistory.log",
                &format!("applied inserted={inserted} dup={skipped_dup}"),
            );
            if inserted > 0 {
                notify(state, deps, crate::i18n::tf("已从系统剪贴板历史补回 {inserted} 条").replace("{inserted}", &inserted.to_string()));
            }
            if state.visible {
                refresh(state, deps, true);
            }
        }
        // 检测到老版还活着（开机自启 / 进程在跑）——提示 + 让「关于」页能一键停用。
        AppEvt::LegacyWpfFound {
            exe,
            has_autostart,
            running,
        } => {
            state.legacy_wpf = Some(LegacyWpfUi {
                exe: exe.map(|p| p.display().to_string()),
                has_autostart,
                running,
            });
            crate::legacy_wpf::log(&format!(
                "legacy wpf detected running={running} autostart={has_autostart} exe={:?}",
                state.legacy_wpf.as_ref().and_then(|l| l.exe.clone())
            ));
            // 只在真的还是个负担时提示：装过（有自启）或正在跑。
            // 单纯只留下安装目录（用户已手动禁自启）不打扰。
            if running || has_autostart {
                let mut msg = String::from("检测到老版 ClipboardX 仍在运行");
                if has_autostart {
                    msg.push_str("（且开机自启）");
                }
                msg.push_str("——历史已导入，可在「设置 → 关于」停用它的自启。");
                notify(state, deps, msg);
            }
            // 回投字段无头维护（统一窗口读同一份）。
            if let Some(l) = state.legacy_wpf.clone() {
                state.settings_win.set_legacy_wpf(
                    true,
                    l.has_autostart,
                    l.running,
                    l.exe.as_deref(),
                );
            }
            push_plugin(state, deps);
        }
        // 停用老版自启：放到后台线程（写注册表 / 调 schtasks 都可能慢），
        // 期间把按钮置灰防重入，完成后回投结果。
        AppEvt::LegacyDisableAutostart => {
            state.plugin_legacy_busy = true;
            push_plugin(state, deps);
            let tx = deps.evt_tx.clone();
            let _ = std::thread::Builder::new()
                .name("clipx-legacy-disable".into())
                .spawn(move || {
                    let out = crate::legacy_wpf::disable_autostart();
                    let _ = tx.send(AppEvt::LegacyAutostartDisabled {
                        removed: out.run_removed,
                        tasks_removed: out.tasks_removed,
                        tasks_failed: out.tasks_failed,
                        errors: out.errors,
                    });
                });
        }
        // 停用老版自启的结果（如实报告每一项，别只说「已完成」）。
        AppEvt::LegacyAutostartDisabled {
            removed,
            tasks_removed,
            tasks_failed,
            errors,
        } => {
            crate::legacy_wpf::log(&format!(
                "legacy autostart disable run_removed={removed:?} tasks_removed={tasks_removed:?} tasks_failed={tasks_failed:?} errors={errors:?}"
            ));
            let changed = crate::legacy_wpf::DisableOutcome {
                run_removed: removed.clone(),
                tasks_removed: tasks_removed.clone(),
                tasks_failed: tasks_failed.clone(),
                errors: errors.clone(),
            }
            .changed();
            // 只有「一项都没剩」才算真的清干净。部分失败（如提权任务删不掉）
            // 仍然算待处理——否则卡片会收起按钮、用户以为已解决。
            let fully_cleared = changed && tasks_failed.is_empty() && errors.is_empty();
            let msg = if !changed {
                let mut m = if errors.is_empty() {
                    "老版未发现自启项，无需停用".to_string()
                } else {
                    format!("老版自启停用未生效：{}", errors.join("；"))
                };
                if !tasks_failed.is_empty() {
                    m.push_str(ELEVATION_HINT);
                }
                m
            } else {
                let mut parts: Vec<String> = Vec::new();
                if !removed.is_empty() {
                    parts.push(format!("已移除开机自启项 {}", removed.join("、")));
                }
                if !tasks_removed.is_empty() {
                    parts.push(format!("已移除登录计划任务 {}", tasks_removed.join("、")));
                }
                let mut m = parts.join("；");
                if !errors.is_empty() {
                    m.push_str(&format!("。{}", errors.join("；")));
                }
                if !tasks_failed.is_empty() {
                    m.push_str(ELEVATION_HINT);
                }
                m
            };
            // 结果走提示条（旧窗红字盒已随旧窗删除）。
            notify(state, deps, msg);
            state.plugin_legacy_busy = false;
            // 回读现状，让「关于」组卡片与磁盘一致。
            // **只有全清干净才收起按钮**；部分失败时保留按钮让用户提权重试。
            if let Some(l) = &mut state.legacy_wpf {
                l.has_autostart = !fully_cleared;
                state.settings_win.set_legacy_wpf(
                    true,
                    l.has_autostart,
                    l.running,
                    l.exe.as_deref(),
                );
            }
            push_plugin(state, deps);
        }
    }
}

/// 预览正文聚焦时仍走面板的键：Esc（关预览）与 Enter（粘贴，只读框无动作）。
/// 其余一律 Slint 原生（选区/复制/光标/搜索字符都不进面板）。
fn preview_focus_panel_key(k: &KeyEvt) -> bool {
    matches!(k, KeyEvt::Esc | KeyEvt::Enter)
}

fn handle_key(
    k: KeyEvt,
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {    if state.text_edit.is_some() {
        handle_text_edit_key(k, state, deps);
        return;
    }
    if state.phrase_edit.is_some() {
        handle_phrase_edit_key(k, state, deps);
        return;
    }
    // 菜单打开期间：↑↓ 高亮、Enter 执行、Esc 关闭。
    //
    // `AltTap` **不再关菜单**。它曾经和 Esc 并列，结果是：裸点 Alt 出菜单后，
    // 紧接着的第二次裸点（用户以为第一下没反应，习惯性再点一次）会在 ~240ms
    // 后把菜单关掉 —— 现场日志 `menu-open` → `frame menu=true` → `menu-close
    // why=menu-key-esc-alt`。Alt 的语义统一成「出上下文菜单」，关只能用 Esc
    // 或点别处（`AppEvt::MenuClose`）。
    if state.menu_open {
        match k {
            KeyEvt::Esc => {
                close_menu(state, "menu-key-esc");
                push_ui(state);
            }
            KeyEvt::AltTap => {
                // 已经开着：什么都不做，别抖。
            }
            KeyEvt::Up => {
                let n = state.menu_rows_cache.len();
                if n > 0 {
                    state.menu_hl = (state.menu_hl + n - 1) % n;
                }
                push_ui(state);
            }
            KeyEvt::Down => {
                let n = state.menu_rows_cache.len();
                if n > 0 {
                    state.menu_hl = (state.menu_hl + 1) % n;
                }
                push_ui(state);
            }
            KeyEvt::Enter => {
                if let Some(action) = menu_action_at(state, state.menu_hl) {
                    close_menu(state, "menu-key-enter-action");
                    menu_action(action, state, deps, clipboard);
                } else {
                    close_menu(state, "menu-key-enter-noop");
                    push_ui(state);
                }
            }
            _ => {}
        }
        return;
    }
    // Ctrl+C：预览文档正文（docx/md/pptx/xlsx/纯文本/代码）有选区时复制选区并入库；
    // 其余情况钩子只上报不吞，交给前台原生复制。永不进搜索。
    if matches!(k, KeyEvt::CtrlC) {
        if state.visible && state.preview_open {
            if let Some(text) = crate::keyboard_hook::preview_text_selection() {
                copy_text_and_record(state, deps, clipboard, &text, "已复制选区");
            }
        }
        return;
    }
    // 非输入键先把挂起的查询刷了，保证导航/粘贴看到最新列表。
    // 输入键（Char/Backspace/Digit 经 Char）走去抖，不在这里刷。
    if !matches!(k, KeyEvt::Char(_) | KeyEvt::Backspace | KeyEvt::Digit(_)) {
        flush_query_dirty(state, deps);
    }
    // 预览正文聚焦中：选区/复制/光标走 Slint 原生，钩子只留 Esc（关预览）
    // 与 Enter（粘贴；只读框内回车无动作，不冲突）。
    if state.preview_open && state.preview_text_focused && !preview_focus_panel_key(&k) {
        return;
    }
    match k {
        KeyEvt::Esc => {
            // 队列视图优先退出：第一次 Esc 只回到全部列表。
            if state.queue_view {
                state.queue_view = false;
                refresh(state, deps, false);
                push_ui(state);
                return;
            }
            if state.preview_open {
                state.preview_open = false;
                state.preview = None;
                state.preview_item_id = None;
                push_ui(state);
            } else if state.pending_delete.is_some() {
                state.pending_delete = None;
                push_ui(state);
            } else if !state.query.is_empty() {
                query_programmatic(state, None);
                refresh(state, deps, true);
            } else {
                hide_popup(state);
            }
        }
        KeyEvt::Enter => handle_enter_paste(state, deps, clipboard, false),
        KeyEvt::CtrlEnter => handle_enter_paste(state, deps, clipboard, true),
        KeyEvt::ShiftEnter => paste_ocr(state, deps, clipboard, state.selected),
        KeyEvt::AltTap => {
            // 裸点 Alt 的落地现场：有没有到、有没有被上一会话的点选标记吃掉。
            #[cfg(windows)]
            crate::win_popup::append_debug_log(
                "hotkey_debug.log",
                &format!(
                    "alt-tap visible={} used={} items={} menu={}",
                    state.visible,
                    state.alt_click_used,
                    state.items.len(),
                    state.menu_open
                ),
            );
            // Alt 用来点选入队了：这一次松开 Alt 不该再弹上下文菜单。
            if state.alt_click_used {
                state.alt_click_used = false;
                return;
            }
            if !state.items.is_empty() {
                open_menu(
                    state,
                    deps,
                    state.selected,
                    true,
                    prefer_batch_menu(state),
                );
                push_ui(state);
            }
        }
        KeyEvt::BatchAdvance => batch_advance(state, deps, clipboard),
        // Space：**检索态**把空格当分词符（WPF 版没有这个能力，是超越项），
        // 空查询时保持 WPF 语义（切换预览）——否则预览快捷键就没别处可放了。
        // 检索中还想预览：Ctrl+Space（见 KeyEvt::PreviewToggle）。
        KeyEvt::Space => {
            if state.query.is_empty() {
                toggle_preview(state, deps);
            } else if !state.query.ends_with(' ')
                && state.query.chars().count() < QUERY_MAX_CHARS
            {
                state.query.push(' ');
                refresh_input(state, deps);
            }
        }
        // Ctrl+Space：切换预览，**不受搜索态限制**（搜索中 Space 被当分词符）。
        KeyEvt::PreviewToggle => {
            toggle_preview(state, deps);
        }
        KeyEvt::PinToggle => {
            if let Some(item) = state.items.get(state.selected).cloned() {
                match item.id {
                    ItemId::Ext(..) => return,
                    ItemId::Db(db) => {
                        let _ = deps.store.toggle_pin(db);
                    }
                }
                // 置顶条目浮动到顶部：选中跟随原条目而非原索引
                refresh(state, deps, false);
                select_single(
                    state,
                    state
                        .items
                        .iter()
                        .position(|m| m.id == item.id)
                        .unwrap_or(state.selected),
                );
                ensure_selection_visible(state);
                reload_preview_if_open(state, deps);
                push_ui(state);
            }
        }
        KeyEvt::Menu => {
            if !state.items.is_empty() {
                open_menu(state, deps, state.selected, true, false);
                push_ui(state);
            }
        }
        KeyEvt::Char(c) => {
            if state.query_sel {
                // 整串选中后又打字 = 替换整串（标准编辑器语义）。
                state.history.record(&state.query);
                state.query.clear();
                state.query_sel = false;
            }
            if state.query.chars().count() < QUERY_MAX_CHARS {
                state.history.record(&state.query);
                state.query.push(c);
                refresh_input(state, deps);
            }
        }
        // ===== 搜索框编辑（键位与语义见 `docs/KEYMAP.md` §3.5 / `edit.rs`）=====
        KeyEvt::QuerySelectAll => {
            if !state.query.is_empty() {
                state.query_sel = true;
                // 选中态要立刻可见：不推帧屏幕上一个像素都不变，用户按了等于没按。
                push_ui(state);
            }
        }
        KeyEvt::QueryUndo => {
            if let Some(prev) = state.history.undo(&state.query) {
                state.query = prev;
                state.query_sel = false;
                refresh_input(state, deps);
            }
        }
        KeyEvt::QueryRedo => {
            if let Some(next) = state.history.redo(&state.query) {
                state.query = next;
                state.query_sel = false;
                refresh_input(state, deps);
            }
        }
        KeyEvt::QueryBackspaceWord => {
            let next = crate::edit::trim_last_word(&state.query).to_string();
            if next != state.query {
                state.history.record(&state.query);
                state.query = next;
                state.query_sel = false;
                refresh_input(state, deps);
            }
        }
        KeyEvt::QueryCut => {
            if !state.query.is_empty() {
                if let Some(ctx) = clipboard {
                    let _ = crate::paste::write_text(ctx, &state.query);
                }
                state.history.record(&state.query);
                state.query.clear();
                state.query_sel = false;
                refresh_input(state, deps);
            }
        }
        KeyEvt::QueryPaste => {
            // 剪贴板文本压成一行（多行粘贴只取折叠后的内容），替换整串。
            let text = clipboard
                .and_then(|ctx| ctx.get_text().ok())
                .map(|s| crate::edit::sanitize_query_input(&s, QUERY_MAX_CHARS))
                .unwrap_or_default();
            if !text.is_empty() && text != state.query {
                state.history.record(&state.query);
                state.query = text;
                state.query_sel = false;
                refresh_input(state, deps);
            }
        }
        KeyEvt::Digit(n) => {
            // WPF：裸数字进搜索；快贴只走主键+1..9（QuickNum）
            handle_key(
                KeyEvt::Char((b'0' + n) as char),
                state,
                deps,
                clipboard,
            );
        }
        // 面板主键+数字：按当前可见窗口的显示序号快贴（WPF PasteByIndex）
        KeyEvt::QuickNum(n) => {
            if let Some(idx) = index_of_display(n, state.first_visible, state.items.len()) {
                activate_item(state, deps, clipboard, idx);
            }
        }
        // Alt+1/2/3：vault 行分字段填充（用户名/密码/TOTP）；选中行非 vault
        // 条目时忽略（弹窗内 Alt+数字本无他用，不影响他处）。
        // 总开关关着时列表里不会有 vault 行，钩子侧也已拒收，双保险。
        KeyEvt::VaultField(n) => {
            if !state.settings.vault_enabled {
                return;
            }
            let idx = state.selected as usize;
            let is_vault = state
                .items
                .get(idx)
                .map(|it| matches!(it.id, ItemId::Ext("vault", _)))
                .unwrap_or(false);
            if is_vault {
                vault_fill_field(state, deps, clipboard, idx, n);
            }
        }
        // Alt+回车：vault 行显式全填——与快捷呼出的武装走同一条序列通道。
        // Enter 语义不再只由「怎么打开的」决定：底栏写明当前口径，
        // 这个键永远全填（非 vault 行选中时静默忽略，键已被钩子吞掉无副作用）。
        KeyEvt::VaultAuto => {
            if !state.settings.vault_enabled {
                return;
            }
            let idx = state.selected as usize;
            let is_vault = state
                .items
                .get(idx)
                .map(|it| matches!(it.id, ItemId::Ext("vault", _)))
                .unwrap_or(false);
            if is_vault {
                state.vault_autotype = true;
                do_paste(state, deps, clipboard, idx);
            }
        }
        // ===== 账号填充下拉窗按键（钩子只在下拉窗可见时上报）=====
        // 字符只观察不吞（键照常进输入框）：这里镜像一份做过滤。
        KeyEvt::FillChar(c) => {
            if !state.fill_visible {
                return;
            }
            if state.fill_filter.chars().count() < 48
                && (c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '/' | ':'))
            {
                state.fill_filter.push(c);
                state.fill_selected = 0;
                fill_push(state, deps);
            }
        }
        KeyEvt::FillBackspace => {
            if !state.fill_visible {
                return;
            }
            if state.fill_filter.pop().is_some() {
                state.fill_selected = 0;
                fill_push(state, deps);
            }
        }
        KeyEvt::FillNav(d) => {
            if !state.fill_visible {
                return;
            }
            let n = fill_view_rows(
                &state.fill_items,
                &state.fill_filter,
                &state.fill_ctx,
                &vault_words(state),
            )
            .len();
            if n == 0 {
                return;
            }
            let cur = state.fill_selected as i32;
            state.fill_selected =
                (cur + d).rem_euclid(n as i32) as usize;
            fill_push(state, deps);
        }
        KeyEvt::FillPick => {
            if !state.fill_visible {
                return;
            }
            crate::win_popup::append_debug_log(
                "vaultkey_watch.log",
                &format!("fill: pick sel={}", state.fill_selected),
            );
            fill_pick(state, deps, clipboard, state.fill_selected);
        }
        KeyEvt::FillEsc | KeyEvt::FillReset => {
            if state.fill_visible {
                // Esc 是显式关闭意图：5s 内不再自动弹出（探针 show 重发会顶回来）。
                state.fill_esc_at = Some(std::time::Instant::now());
                fill_hide(state, deps);
            }
        }
        KeyEvt::QuickTab => {
            state.phrase_only = !state.phrase_only;
            state.soft_filter = None;
            if state.phrase_only {
                state.filter = None;
            }
            refresh(state, deps, true);
        }
        KeyEvt::Tab => {
            // 有「只看此来源」在生效时，第一下先退出它（类型不动），
            // 第二下起才在八档里轮换——否则用户分不清「是换了类型还是换了来源」。
            if state.source_filter.take().is_some() {
                refresh(state, deps, true);
            } else {
                let next = next_filter_kind(&filter_kind(state));
                apply_filter_set(state, next);
                refresh(state, deps, true);
            }
        }
        KeyEvt::Backspace => {
            if state.query_sel {
                state.history.record(&state.query);
                query_programmatic(state, None);
                state.query_sel = false;
                refresh_input(state, deps);
            } else if !state.query.is_empty() {
                state.history.record(&state.query);
                state.query.pop();
                refresh_input(state, deps);
            }
        }
        KeyEvt::Delete => {
            if let Some(item) = state.items.get(state.selected).cloned() {
                if state.pending_delete == Some(item.id) {
                    delete_item(state, deps, item.id);
                    state.pending_delete = None;
                    refresh(state, deps, false);
                    reload_preview_if_open(state, deps);
                } else {
                    state.pending_delete = Some(item.id);
                    push_ui(state);
                }
            }
        }
        KeyEvt::Up => move_selection(state, deps, -1, false, false),
        KeyEvt::Down => move_selection(state, deps, 1, false, false),
        KeyEvt::ShiftUp => move_selection(state, deps, -1, true, false),
        KeyEvt::ShiftDown => move_selection(state, deps, 1, true, false),
        // 连打轮选（issue #5）：按住修饰键重复热键 = 下一条（循环），松手粘贴
        KeyEvt::CycleNext => cycle_advance(state, deps),
        KeyEvt::CycleRelease => cycle_release(state, deps, clipboard),
        // 按住功能键 + ↑/↓（R2 延伸）：轮选会话里上下选择（到头即停），松开功能键粘贴
        KeyEvt::CycleStep(delta) => cycle_step(state, deps, delta),
        // 按住功能键 + ←/→：轮选会话里左右翻页，松开功能键粘贴
        KeyEvt::CyclePage(delta) => cycle_page(state, deps, delta),
        KeyEvt::PgUp | KeyEvt::Left => {
            if !preview_step_image(state, deps, -1) {
                scroll_page(state, deps, -1);
            }
        }
        KeyEvt::PgDn | KeyEvt::Right => {
            if !preview_step_image(state, deps, 1) {
                scroll_page(state, deps, 1);
            }
        }
        KeyEvt::Home => {
            select_single(state, 0);
            state.first_visible = 0;
            state.pending_delete = None;
            reload_preview_if_open(state, deps);
            push_ui(state);
        }
        KeyEvt::End => {
            // 末条可能是未取槽位（窗口模型）：先取回来再选。
            let last = state.items.len().saturating_sub(1);
            fill_browse_range(state, deps, last, last + 1);
            select_single(state, state.items.len().saturating_sub(1));
            ensure_selection_visible(state);
            state.pending_delete = None;
            reload_preview_if_open(state, deps);
            push_ui(state);
        }
        // Qf 事件经 AppEvt::PluginEvt 独立路由（见 main.rs 转发器），不会进入此分支
        _ => {}
    }
}

fn move_selection(
    state: &mut State,
    deps: &LogicDeps,
    delta: i32,
    expand: bool,
    wrap: bool,
) {
    if state.items.is_empty() {
        return;
    }
    // 落点落在占位槽位（未取区间）：先把那一槽取回来再选，选中永远是真实行。
    // fill 会顺带把整页（200 条）填实，所以滚到尾部的预取也由它完成。
    let mut loaded_more = false;
    {
        let cur = state.selected as i64 + delta as i64;
        let target = if wrap {
            cur.rem_euclid(state.items.len() as i64) as usize
        } else {
            cur.clamp(0, state.items.len() as i64 - 1) as usize
        };
        loaded_more = fill_browse_range(state, deps, target, target + 1);
    }
    let len = state.items.len();
    if len == 0 {
        return;
    }
    let old_first = state.first_visible;
    let was_multi = state.sel_set.len() > 1;
    let cur = state.selected as i64;
    let next = if wrap {
        (cur + delta as i64).rem_euclid(len as i64) as usize
    } else {
        (cur + delta as i64).clamp(0, len as i64 - 1) as usize
    };
    if expand {
        select_extend(state, next);
    } else {
        select_single(state, next);
    }
    ensure_selection_visible(state);
    state.pending_delete = None;
    if state.preview_open {
        if let Some(item) = state.items.get(state.selected).cloned() {
            begin_preview_nav(state, &item);
            push_selection_only(state);
            dispatch_preview_load(state, deps, &item);
            if item.meta.kind != EntryKind::Image && item.meta.kind != EntryKind::Files {
                push_preview_image(state, true);
            }
        }
    }
    // 同一页内单选：选中已在上面推过，不再重复。
    // 多选 / 翻页 / 刚续过页（rows 变了）必须重建 rows.picked。
    if !expand && !was_multi && state.first_visible == old_first && !loaded_more {
        if !state.preview_open {
            push_preview_ui(state);
        }
    } else {
        push_ui(state);
    }
}

/// 连打轮选下一条（issue #5，Ditto 式）：呼出后修饰键没松开，
/// 重复热键 = 选中下一条（到尾循环），随后松开修饰键即粘贴当前条。
/// 120ms 去抖：压住键不松的 typematic 连发会被限速，手动连打不受影响。
/// 单按即松（点按式开关）不受影响：修饰键松开过，下一次热键仍是正常 Toggle。
fn cycle_advance(
    state: &mut State,
    deps: &LogicDeps,
) {
    // 隐藏态收到 CycleNext（热键被判成“按住连打”）→ **按呼出处理**。
    // 旧实现直接 return：用户按 Alt+` 没反应，只能以为程序坏了
    //（2026-12-14 现场「粘贴之后 Alt+` 呼不出来」就是这样）。
    if !state.visible {
        #[cfg(windows)]
        crate::win_popup::append_debug_log(
            "hotkey_debug.log",
            &format!(
                "cycle-as-toggle items={} {}",
                state.items.len(),
                keyboard_hook::modifier_debug()
            ),
        );
        let summon_held = keyboard_hook::clip_mod_satisfied();
        show_popup(state, deps);
        keyboard_hook::note_cycle_shown(summon_held);
        return;
    }
    if state.items.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    if state
        .last_cycle_at
        .map(|t| now.duration_since(t) < Duration::from_millis(120))
        .unwrap_or(false)
    {
        return;
    }
    state.last_cycle_at = Some(now);
    move_selection(state, deps, 1, false, true);
    state.cycle_active = true;
}

/// 按住功能键 + ↑/↓（R2 的延伸）：轮选会话里上下移动选中。
/// 与普通 ↑/↓ 同一移动语义（到头即停、不循环、跨页自动续取）；
/// 不做 120ms 去抖——按住方向键的自动重复按正常列表导航逐格走。
/// 导航一下即 `cycle_active = true`：松开功能键走 `cycle_release` 粘贴当前条。
fn cycle_step(state: &mut State, deps: &LogicDeps, delta: i32) {
    if !state.visible || state.items.is_empty() {
        return;
    }
    move_selection(state, deps, delta, false, false);
    state.cycle_active = true;
}

/// 按住功能键 + ←/→（R2 的延伸）：轮选会话里左右翻页。
/// 与 `PgUp/PgDn` / 普通 `←/→` 同一翻页语义（多文件预览时先逐文件切换，
/// 否则按一屏滚动）；同样 `cycle_active = true`，松开功能键粘贴当前条。
fn cycle_page(state: &mut State, deps: &LogicDeps, delta: i32) {
    if !state.visible {
        return;
    }
    if !preview_step_image(state, deps, delta) {
        scroll_page(state, deps, delta);
    }
    state.cycle_active = true;
}

/// 连打轮选松手（issue #5）：轮选中修饰键松开 → 粘贴当前选中并关窗。
/// 非轮选会话中到达（Esc/回车已结束会话等竞态）直接忽略。
fn cycle_release(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if !state.visible || !state.cycle_active {
        return;
    }
    state.cycle_active = false;
    if state.items.is_empty() {
        hide_popup(state);
        return;
    }
    paste_selection(state, deps, clipboard, false);
}

/// Space 切换预览（WPF 版行为）：打开时加载当前选中项，
/// 切换选中项后预览内容跟随。
fn toggle_preview(state: &mut State, deps: &LogicDeps) {
    if state.preview_open {
        state.preview_open = false;
        state.preview = None;
        state.preview_item_id = None;
        state.preview_loading = false;
        state.preview_text_focused = false;
        state.preview_sel = None;
        state.preview_sel_text = None;
        crate::keyboard_hook::clear_preview_text_selection();
    } else {
        // 用 get() 而非裸索引：selected 理论上被 clamp_selection 钳位，
        // 但任何漏钳路径都不应 panic 闪退（2026-10-22 用户实测闪退排查）。
        let Some(item) = state.items.get(state.selected).cloned() else {
            return;
        };
        state.preview = Some(preview_placeholder(&item.meta, &state.thumb_cache));
        state.preview_item_id = Some(item.meta.id);
        state.preview_open = true;
        reload_preview_if_open(state, deps);
    }
    // 重排可能把图片行换进可见窗口：补齐缩略图（未缓存的才查库，实测 ~1ms）。
    ensure_window_thumbs(state, deps);
    push_ui(state);
}

fn reload_preview_if_open(state: &mut State, deps: &LogicDeps) {
    if !state.preview_open {
        return;
    }
    let Some(item) = state.items.get(state.selected).cloned() else {
        state.preview = None;
        state.preview_item_id = None;
        state.preview_loading = false;
        return;
    };
    // 同一文件条目的重载（如 OCR 完成）保留当前文件下标，不跳回第一个。
    // 必须校验预览内容确实属于当前条目：鼠标从 A 切到 B（同为 Files）时
    // state.preview 里还是 A 的 file_paths，沿用会把 A 的文件路径套到 B 上，
    // 导致预览一直重载上一个文件、点别的条目切不过去。
    let same_item = state.preview_item_id == Some(item.meta.id);
    let keep_file = if item.meta.kind == EntryKind::Files && same_item {
        state
            .preview
            .as_ref()
            .filter(|p| !p.file_paths.is_empty())
            .map(|p| (p.file_idx, p.file_paths.clone()))
    } else {
        None
    };
    begin_preview_nav(state, &item);
    dispatch_preview_load_at(state, deps, &item, keep_file);
}

/// 切条：bump 代际、进入加载态（不阻塞 UI）。
fn begin_preview_nav(state: &mut State, item: &ListItem) {
    state.preview_gen = state.preview_gen.wrapping_add(1);
    state.preview_seq = state.preview_seq.wrapping_add(1);
    state.preview_hires_requested = false;
    state.preview_loading = true;
    // 切条清选区（选区属于旧条目）。
    state.preview_sel = None;
    state.preview_sel_text = None;
    state.link_meta = None;
    state.link_meta_url.clear();
    state.link_meta_loading = false;
    state.preview = Some(preview_placeholder(&item.meta, &state.thumb_cache));
    state.preview_item_id = Some(item.meta.id);
}

fn dispatch_preview_load(state: &mut State, deps: &LogicDeps, item: &ListItem) {
    dispatch_preview_load_at(state, deps, item, None);
}

fn dispatch_preview_load_at(
    state: &mut State,
    deps: &LogicDeps,
    item: &ListItem,
    keep_file: Option<(usize, Vec<String>)>,
) {
    let gen = state.preview_gen;
    let meta = &item.meta;
    match meta.kind {
        EntryKind::Image | EntryKind::Files => {
            if meta.kind == EntryKind::Image {
                if let Some(p) = state.preview_cache.get(&meta.id).cloned() {
                    emit_cached_preview(deps, gen, meta.id, p);
                    return;
                }
            }
            // 文件条目在 OCR 完成等重载场景保持当前文件下标，不跳回第 1 个。
            // 只认调用方显式校验过（同一条目）的 keep_file；不再隐式读取 state.preview，
            // 避免把上一条目的 file_paths 泄漏给新条目。
            let (file_idx, file_paths) = if meta.kind == EntryKind::Files {
                keep_file.unwrap_or((0, Vec::new()))
            } else {
                (0, Vec::new())
            };
            state.preview_loader.request(PreviewReq {
                gen,
                id: item.id,
                meta: meta.clone(),
                settings: state.settings.clone(),
                file_idx,
                file_paths,
                decode_width: PREVIEW_DECODE_WIDTH,
            });
        }
        _ => {
            state.preview_loading = false;
            state.preview = Some(load_preview(
                item,
                &deps.store,
                &state.settings,
                PREVIEW_DECODE_WIDTH,
            ));
            state.preview_item_id = Some(meta.id);
        }
    }
}

fn emit_cached_preview(deps: &LogicDeps, gen: u64, id: i64, p: PreviewData) {
    let _ = deps.evt_tx.send(AppEvt::PreviewReady {
        gen,
        id,
        tier: 2,
        has_image: p.has_image,
        image: p.image,
        text: p.text,
        info: p.info,
        mono: p.mono,
        file_paths: p.file_paths,
        file_idx: p.file_idx,
        ocr_lines: p.ocr_lines,
        qr: p.qr,
        doc: p.preview_doc,
        doc_path: p.preview_doc_path,
    });
}

/// 滚轮放大超过阈值后，用同一 preview_gen 再解一版高清（不 bump seq，zoom 保持）。
fn request_preview_hires(state: &mut State, zoom: f32) {
    if zoom < PREVIEW_HIRES_ZOOM || !state.preview_open || state.preview_hires_requested {
        return;
    }
    let Some(item) = state.items.get(state.selected).cloned() else {
        return;
    };
    if item.meta.kind != EntryKind::Image && item.meta.kind != EntryKind::Files {
        return;
    }
    let Some(p) = state.preview.as_ref() else {
        return;
    };
    if !p.has_image {
        return;
    }
    if p.image.w >= PREVIEW_ZOOM_WIDTH {
        state.preview_hires_requested = true;
        return;
    }
    state.preview_hires_requested = true;
    state.preview_loader.request(PreviewReq {
        gen: state.preview_gen,
        id: item.id,
        meta: item.meta,
        settings: state.settings.clone(),
        file_idx: p.file_idx,
        file_paths: p.file_paths.clone(),
        decode_width: PREVIEW_ZOOM_WIDTH,
    });
}

/// 预览请求（小结构，channel 里排队无压力）。
struct PreviewReq {
    gen: u64,
    id: ItemId,
    meta: EntryMeta,
    settings: Settings,
    /// 文件条目当前要预览的文件下标（全部文件中的下标，含非图片）。
    file_idx: usize,
    /// 非空则 worker 不再查 sqlite 文件列表（切文件/重载路径）。
    file_paths: Vec<String>,
    /// 解码目标宽度：首屏 520，滚轮放大 1600。
    decode_width: u32,
}

#[derive(Clone)]
struct PreviewLoader {
    tx: std::sync::mpsc::Sender<PreviewReq>,
}

impl PreviewLoader {
    fn request(&self, req: PreviewReq) {
        let _ = self.tx.send(req);
    }
}

/// 大文档后台补全请求（xlsx 整表 / pptx 完整页）：字段与原始首屏请求保持一致，
/// 回包沿用同一个 gen/id/file_idx，由 PreviewReady 处理臂做时效与当前文件校验，
/// 过期结果自然丢弃。
struct FullPreviewReq {
    gen: u64,
    id: i64,
    tier: u8,
    file_idx: usize,
    file_paths: Vec<String>,
    path: String,
}

/// 单线程大文档补全：首屏先落地，这里后台解析完整模型；
/// 队列里只保留最新一条（切走/切文件后旧结果被 gen/file_idx 校验拒收）。
/// 解析期间来了更新的请求，当前结果直接丢弃，避免旧模型覆盖新模型。
fn full_preview_worker(
    rx: std::sync::mpsc::Receiver<FullPreviewReq>,
    evt_tx: std::sync::mpsc::Sender<AppEvt>,
    load: fn(&str) -> Result<clipx_doc::RichFilePreview, String>,
) {
    while let Ok(mut req) = rx.recv() {
        loop {
            while let Ok(newer) = rx.try_recv() {
                req = newer;
            }
            let Ok(rp) = load(&req.path) else {
                break;
            };
            if let Ok(newer) = rx.try_recv() {
                req = newer;
                continue;
            }
            let n = req.file_paths.len();
            let info = if n > 1 {
                format!(
                    "文件 · {n} 项 · {}/{} · {}",
                    req.file_idx + 1,
                    n,
                    rp.view.info
                )
            } else {
                rp.view.info
            };
            let text = truncate_preview_text(&rp.view.text);
            let _ = evt_tx.send(AppEvt::PreviewReady {
                gen: req.gen,
                id: req.id,
                tier: req.tier,
                has_image: false,
                image: ImageData::default(),
                text,
                info,
                mono: rp.view.mono,
                file_paths: req.file_paths,
                file_idx: req.file_idx,
                ocr_lines: Vec::new(),
                qr: Vec::new(),
                doc: rp.doc,
                doc_path: rp.path,
            });
            break;
        }
    }
}

/// 单预览 worker：同一时刻只有一个解码在跑。
/// 首屏 520；放大请求 `decode_width=1600`。邻居预取始终 520。
fn preview_worker(
    rx: std::sync::mpsc::Receiver<PreviewReq>,
    store: Store,
    evt_tx: std::sync::mpsc::Sender<AppEvt>,
    xlsx_full_tx: std::sync::mpsc::Sender<FullPreviewReq>,
    pptx_full_tx: std::sync::mpsc::Sender<FullPreviewReq>,
) {
    loop {
        let mut req = match rx.recv() {
            Ok(r) => r,
            Err(_) => break,
        };
        'nav: loop {
            while let Ok(newer) = rx.try_recv() {
                req = newer;
            }
            let hires = req.decode_width > PREVIEW_DECODE_WIDTH;
            if req.meta.kind == EntryKind::Files {
                let Some(paths) =
                    preview_send_file(&req, &store, &evt_tx, &xlsx_full_tx, &pptx_full_tx)
                else {
                    break;
                };
                let idx = req.file_idx.min(paths.len().saturating_sub(1));
                let n = paths.len() as i32;
                // 高清只解当前图；邻居只预取相邻的图片文件（520），避免放大时内存/IO 爆炸。
                if !hires && n > 1 {
                    for delta in [1i32, -1] {
                        if let Ok(newer) = rx.try_recv() {
                            req = newer;
                            continue 'nav;
                        }
                        let nidx = (idx as i32 + delta).rem_euclid(n) as usize;
                        if nidx != idx
                            && clipx_core::path_looks_like_image(&paths[nidx])
                        {
                            preview_send_file_at(
                                &req,
                                &paths,
                                nidx,
                                PREVIEW_DECODE_WIDTH,
                                &evt_tx,
                            );
                        }
                    }
                }
                break;
            }
            // 直接从原图无损缩放到目标宽度（WIC，后台线程）。不再使用有损
            // JPEG 渲染缓存：截图里的文字/平涂色块经 q88 + 4:2:0 会渗色发虚。
            preview_tier3(&req, &store, &evt_tx);
            break;
        }
    }
}

/// 从原图解码出图（首屏目标宽 / 放大高清宽），结果进内存缓存。
fn preview_tier3(
    req: &PreviewReq,
    store: &Store,
    evt_tx: &std::sync::mpsc::Sender<AppEvt>,
) {
    let p = load_preview(
        &ListItem {
            id: req.id,
            meta: req.meta.clone(),
        },
        store,
        &req.settings,
        req.decode_width,
    );
    let _ = evt_tx.send(AppEvt::PreviewReady {
        gen: req.gen,
        id: req.meta.id,
        tier: preview_ready_tier(req.decode_width),
        has_image: p.has_image,
        image: p.image,
        text: p.text,
        info: p.info,
        mono: p.mono,
        file_paths: p.file_paths,
        file_idx: p.file_idx,
        ocr_lines: p.ocr_lines,
        qr: p.qr,
        doc: p.preview_doc,
        doc_path: p.preview_doc_path,
    });
}

fn preview_placeholder(_meta: &EntryMeta, _thumbs: &HashMap<i64, ImageData>) -> PreviewData {
    PreviewData {
        has_image: false,
        image: ImageData::default(),
        text: String::new(),
        info: "加载中…".into(),
        mono: false,
        file_paths: Vec::new(),
        file_idx: 0,
        ocr_lines: Vec::new(),
        qr: Vec::new(),
        preview_doc: None,
        preview_doc_path: String::new(),
    }
}

fn preview_ready_tier(decode_width: u32) -> u8 {
    if decode_width > PREVIEW_DECODE_WIDTH {
        4
    } else {
        2
    }
}

fn load_preview(
    item: &ListItem,
    store: &Store,
    settings: &Settings,
    decode_width: u32,
) -> PreviewData {
    let meta = &item.meta;
    // 密码库行（`bw ` 通道）与建议行（无前缀融合）：正文区只放名称行 + 操作
    // 提示，永不碰秘密。
    if matches!(item.id, ItemId::Ext("vault", _)) {
        return preview_text_only(
            meta.preview.clone(),
            "密码库条目 · Enter 填充密码（剪贴板事后恢复）".to_string(),
        );
    }
    if matches!(item.id, ItemId::Ext("vault-suggest", _)) {
        return preview_text_only(
            meta.preview.clone(),
            "密码库建议（按当前窗口匹配） · Enter 全填：账号+密码+验证码，UIA 直填优先".to_string(),
        );
    }
    if let Some(idx) = phrase_idx(item.id) {
        let content = settings
            .phrases
            .get(idx)
            .map(|p| p.content.clone())
            .unwrap_or_default();
        let n = content.chars().count();
        return preview_text_only(content, format!("快捷短语 · {n} 字"));
    }
    match meta.kind {
        EntryKind::Text => {
            let full = store.get_text(meta.id).unwrap_or_default();
            let n = full.chars().count();
            preview_text_only(full, format!("文本 · {n} 字"))
        }
        EntryKind::Image => {
            let (image, dims) = match store.get_image(meta.id) {
                Some(row) => {
                    let img = decode_image_limited(&row.blob, decode_width);
                    (img, format!("图片 {}×{}", row.w, row.h))
                }
                None => (ImageData::default(), "图片".to_string()),
            };
            image_preview_data(meta, store, image, dims)
        }
        EntryKind::Files => load_files_preview(meta, store, decode_width),
        EntryKind::RichText => {
            let full = store.get_text(meta.id).unwrap_or_default();
            let n = full.chars().count();
            let body = if full.trim().is_empty() {
                store.get_html(meta.id).unwrap_or_default()
            } else {
                full
            };
            preview_text_only(body, format!("富文本 · {n} 字 · 粘贴还原格式"))
        }
    }
}

fn image_preview_data(
    meta: &EntryMeta,
    store: &Store,
    image: ImageData,
    dims: String,
) -> PreviewData {
    let ocr = store.get_ocr(meta.id);
    let ocr_state = ocr.as_ref().map(|o| o.state).unwrap_or(0);
    let ocr_boxes = ocr.as_ref().and_then(|o| o.boxes.clone()).unwrap_or_default();
    let ocr_text = ocr.and_then(|o| o.text).unwrap_or_default();
    let ocr_lines = parse_ocr_lines(&ocr_boxes);
    // 展示文本按块合并（碎片单字行拼回可读；无框旧数据用原文）。
    // 存库 ocr_text 不动（搜索/导出一致），双击复制走展示文本。
    let (text, nblocks) = if ocr_lines.is_empty() {
        (ocr_text.clone(), 0)
    } else {
        grouped_ocr_text(&ocr_lines)
    };
    let info = match ocr_state {

        // 详情只报尺寸/状态；识别正文只在图上拖选，不在底栏/文本层展示。

        2 if ocr_text.trim().is_empty() => format!("{dims} · 无文字"),

        2 if ocr_lines.is_empty() => dims.clone(),

        2 => format!("{dims} · {nblocks} 行"),

        3 => format!("{dims} · 识别失败"),

        _ => format!("{dims} · 识别中…"),

    };

    let qr = qr_codes_for_image(&image);
    PreviewData {
        has_image: true,
        image,
        text,
        info,
        mono: false,
        file_paths: Vec::new(),
        file_idx: 0,
        ocr_lines,
        qr,
        preview_doc: None,
        preview_doc_path: String::new(),
    }
}

/// 解析行框 JSON（P1a）：失败/超限一律降级为空（= 全文模式），预览不崩。
/// 上限 200 行、1200 词（与引擎侧截断对齐）；单行文本超 500 字截断。
const OCR_LINES_CAP: usize = 200;
const OCR_WORDS_CAP: usize = 1200;

/// OCR 行组块文本（展示用）：按 y 相邻归组（行间距 < 1.2 倍行高），
/// 同视觉行拼回一行，真换行保留；返回（合并文本，块数）。
/// 卡片方案已删：块只用于展示文本合并与计数，几何不再上屏。
pub fn grouped_ocr_text(lines: &[OcrLineView]) -> (String, usize) {
    let mut groups: Vec<Vec<&OcrLineView>> = Vec::new();
    let mut cur: Vec<&OcrLineView> = Vec::new();
    for l in lines {
        if l.text.trim().is_empty() {
            continue;
        }
        if let Some(prev) = cur.last() {
            let gap = l.y - (prev.y + prev.h);
            let unit = l.h.max(prev.h).max(0.001);
            if gap >= 1.2 * unit {
                groups.push(std::mem::take(&mut cur));
            }
        }
        cur.push(l);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    let n = groups.len();
    let text = groups
        .into_iter()
        .map(|g| {
            // 组内按视觉行拼回
            let mut runs: Vec<String> = Vec::new();
            let mut run: Vec<&OcrLineView> = Vec::new();
            let mut run_prev: Option<&OcrLineView> = None;
            for l in g {
                if run_prev.is_some_and(|p| !same_visual_line(p, l)) {
                    if !run.is_empty() {
                        runs.push(join_visual_fragments(&run));
                        run.clear();
                    }
                }
                run.push(l);
                run_prev = Some(l);
            }
            if !run.is_empty() {
                runs.push(join_visual_fragments(&run));
            }
            runs.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, n)
}

/// 同一视觉行判定：y 区间重叠过半（碎片单字行与本行同高同 y）。
fn same_visual_line(a: &OcrLineView, b: &OcrLineView) -> bool {
    let top = a.y.max(b.y);
    let bot = (a.y + a.h).min(b.y + b.h);
    bot - top > 0.5 * a.h.min(b.h).max(0.001)
}

/// 同视觉行碎片拼接：按**几何间距**决定要不要空格。
///
/// 以前只看字符类型（两个字母/数字之间就补空格），遇到 OCR 一字一行的输出
/// 会把 `7465` 拼成 `7 4 6 5`、`geom=` 拼成 `g e o m=`。
/// 现在先看碎片之间有没有真实空隙：紧挨着就是同一个词，不补。
fn join_visual_fragments(frags: &[&OcrLineView]) -> String {
    let mut out = String::new();
    let mut prev: Option<&OcrLineView> = None;
    for f in frags {
        let text = f.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(p) = prev {
            // 归一化坐标下，字高约等于一个字符格；半格空隙才算空格。
            let unit = p.h.max(f.h).max(0.001);
            let gap = f.x - (p.x + p.w);
            let looks_separate = gap > 0.18 * unit;
            let both_alnum = out
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && text.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
            if both_alnum && looks_separate {
                out.push(' ');
            }
        }
        out.push_str(text);
        prev = Some(f);
    }
    out
}

/// 块内行拼接（同视觉行碎片用）：拉丁词间补空格，CJK 相接不补
/// （与 postprocess::join_words 同规则，按行粒度）。
#[allow(dead_code)]
fn join_block_lines(texts: &[&str]) -> String {
    let mut out = String::new();
    for t in texts {
        if out.is_empty() {
            out.push_str(t);
            continue;
        }
        let need_space = out
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && t.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
        if need_space {
            out.push(' ');
        }
        out.push_str(t);
    }
    out
}

/// 图上点选：取包含该点的最小框（词优先，无词回退行），
/// 返回（文本，有序归一化框），未命中返回 None。
fn ocr_unit_at(lines: &[OcrLineView], x: f32, y: f32) -> Option<(String, [f32; 4])> {
    let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
    // 含点则返回面积（面积越小越优先），否则 None。
    let hit = |bx: f32, by: f32, bw: f32, bh: f32| {
        (x >= bx && x <= bx + bw && y >= by && y <= by + bh)
            .then(|| bw.max(0.0) * bh.max(0.0))
    };
    let mut best: Option<(f32, String, [f32; 4])> = None;
    let take = |best: &Option<(f32, String, [f32; 4])>, area: f32, text: &str, r: [f32; 4]| {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        if best.as_ref().is_none_or(|(a, _, _)| area < *a) {
            Some((area, t.to_string(), r))
        } else {
            None
        }
    };
    for l in lines {
        for w in &l.words {
            if let Some(area) = hit(w.x, w.y, w.w, w.h) {
                if let Some(b) = take(
                    &best,
                    area,
                    &w.text,
                    [w.x, w.y, (w.x + w.w).min(1.0), (w.y + w.h).min(1.0)],
                ) {
                    best = Some(b);
                }
            }
        }
    }
    if best.is_none() {
        for l in lines {
            if let Some(area) = hit(l.x, l.y, l.w, l.h) {
                if let Some(b) = take(
                    &best,
                    area,
                    &l.text,
                    [l.x, l.y, (l.x + l.w).min(1.0), (l.y + l.h).min(1.0)],
                ) {
                    best = Some(b);
                }
            }
        }
    }
    best.map(|(_, t, r)| (t, r))
}

/// 扁平阅读序「字」表：多字词盒均分为单字命中，才能拖选句中局部。
/// 无 words 的整行也按字均分，避免整行一坨只能整选。
/// 产出后再按视觉 Y/X 重排并重聚类行号——OCR 原 line 序常与屏幕上下不一致，
/// 直接用原序做区间会「跳过」中间明明可单选的行。
pub(crate) fn flatten_ocr_words(lines: &[OcrLineView]) -> Vec<OcrFlatWord> {
    let mut out = Vec::new();
    let mut group = 0u32;
    for (li, l) in lines.iter().enumerate() {
        if l.words.is_empty() {
            push_char_cells(&mut out, &l.text, l.x, l.y, l.w, l.h, li, group);
            group = group.wrapping_add(1);
            continue;
        }
        for w in &l.words {
            push_char_cells(&mut out, &w.text, w.x, w.y, w.w, w.h, li, group);
            group = group.wrapping_add(1);
        }
    }
    // 保留 OCR 原始行号与字盒几何；不要按坐标重聚类，否则高亮框会错位/被撑歪。
    out
}

/// PDF 矢量文本层 → 预览 OCR 行模型（坐标同为页面归一化 0..1），
/// 让 PDF 页直接复用 OCR 的选区高亮（`ocr_selection_runs`）与阅读序拼文本。
pub(crate) fn pdf_text_to_ocr_lines(
    lines: &[xdoc_model::pdf::PdfTextLine],
) -> Vec<OcrLineView> {
    lines
        .iter()
        .map(|l| OcrLineView {
            text: l.text.clone(),
            x: l.x,
            y: l.y,
            w: l.w,
            h: l.h,
            words: l
                .words
                .iter()
                .map(|w| OcrWordView {
                    text: w.text.clone(),
                    x: w.x,
                    y: w.y,
                    w: w.w,
                    h: w.h,
                })
                .collect(),
        })
        .collect()
}

fn push_char_cells(
    out: &mut Vec<OcrFlatWord>,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    line: usize,
    group: u32,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() == 1 {
        out.push(OcrFlatWord {
            text: trimmed.to_string(),
            x,
            y,
            w: w.max(0.0005),
            h,
            line,
            group,
        });
        return;
    }
    // 一律按字切：拉丁长串（路径/文件名）若不拆，拖选只能整词，无法局部选。
    // 宽度按字符类别加权，别用等宽均分：
    //   中文/全角占满格，拉丁/数字约半格，空格更窄。
    // 等宽均分会把「geomet=(ox=8, ...)」这种中英混排行的字盒摊到空白处，
    // 表现就是「有的行很准、有的行整体飘」。
    let weight = |c: char| -> f32 {
        if c.is_whitespace() {
            0.5
        } else if (c as u32) < 0x2E80 {
            0.55
        } else {
            1.0
        }
    };
    let total: f32 = chars.iter().map(|c| weight(*c)).sum();
    let total = if total > 0.0 { total } else { 1.0 };
    let mut acc = 0.0f32;
    for ch in chars {
        let wk = weight(ch);
        let x0 = x + w * (acc / total);
        acc += wk;
        let x1 = x + w * (acc / total);
        if ch.is_whitespace() {
            continue;
        }
        out.push(OcrFlatWord {
            text: ch.to_string(),
            x: x0,
            y,
            w: (x1 - x0).max(0.0005),
            h,
            line,
            group,
        });
    }
}

#[derive(Clone, Debug)]

pub(crate) struct OcrFlatWord {

    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub line: usize,
    /// 同一个 OCR 词拆出来的字共用一个 group。拼文本时同组直接相连，
    /// 否则 7465 会被当成 4 个 Latin 词，拼成「7 4 6 5」。
    pub group: u32,

}

/// 选区高亮带：同行且水平相邻的字合成一段；大空隙（左右栏）拆开。
/// 框体严格贴合字盒几何（min/max），不做中位数重算，避免选区错位。
pub(crate) fn ocr_selection_runs(
    words: &[OcrFlatWord],
    from: usize,
    to: usize,
) -> Vec<[f32; 4]> {
    if words.is_empty() {
        return Vec::new();
    }
    let last = words.len() - 1;
    let a = from.min(to).min(last);
    let b = from.max(to).min(last);
    let slice = &words[a..=b];
    let mut runs = Vec::new();
    let mut i = 0usize;
    while i < slice.len() {
        let line = slice[i].line;
        let mut j = i + 1;
        while j < slice.len() && slice[j].line == line {
            let prev = &slice[j - 1];
            let cur = &slice[j];
            let gap = cur.x - (prev.x + prev.w);
            let limit = (prev.w.max(cur.w).max(0.004) * 2.2).max(0.012);
            if gap > limit {
                break;
            }
            j += 1;
        }
        let run = &slice[i..j];
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = 0.0f32;
        let mut y1 = 0.0f32;
        for w in run {
            x0 = x0.min(w.x);
            y0 = y0.min(w.y);
            x1 = x1.max(w.x + w.w);
            y1 = y1.max(w.y + w.h);
        }
        runs.push([x0, y0, x1, y1]);
        i = j;
    }
    runs
}

/// 给定字下标，返回其所在视觉行的 [first, last]。
pub(crate) fn ocr_line_range(words: &[OcrFlatWord], idx: usize) -> Option<(usize, usize)> {
    let w = words.get(idx)?;
    let line = w.line;
    let mut a = idx;
    let mut b = idx;
    while a > 0 && words[a - 1].line == line {
        a -= 1;
    }
    while b + 1 < words.len() && words[b + 1].line == line {
        b += 1;
    }
    Some((a, b))

}

/// 在归一化图坐标下找落点字：先命中盒内；否则按 Y 行带吸附，行内再按 X 投影。
/// 不必压在字盒上——落在同行上下空白也算命中；离所有行都太远则 None。
pub(crate) fn ocr_nearest_word(words: &[OcrFlatWord], x: f32, y: f32) -> Option<usize> {
    if words.is_empty() {
        return None;
    }
    // 1) 严格命中
    for (i, w) in words.iter().enumerate() {
        if x >= w.x && x <= w.x + w.w && y >= w.y && y <= w.y + w.h {
            return Some(i);
        }
    }
    // 2) 按行聚中心 Y / 行高，用 Y 行带命中（可超出字盒）
    let mut line_stats: Vec<(usize, f32, f32)> = Vec::new(); // (line, cy, h)
    for w in words {
        match line_stats.iter_mut().find(|(l, _, _)| *l == w.line) {
            Some((_, cy, h)) => {
                *cy = (*cy + w.y + w.h * 0.5) * 0.5;
                *h = h.max(w.h);
            }
            None => line_stats.push((w.line, w.y + w.h * 0.5, w.h.max(0.004))),
        }
    }
    let mut best_line = None;
    let mut best_line_d = f32::MAX;
    for (line, cy, h) in &line_stats {
        let d = (y - cy).abs();
        // 约一行高的 Y 容差：字上/字下空白可命中，但跨到更远行仍拒绝
        let thr = h.max(0.006) * 1.05;
        if d <= thr && d < best_line_d {
            best_line_d = d;
            best_line = Some(*line);
        }
    }
    let line = best_line?;
    // 3) 该行内按 X 投影（左/中/右夹到字）
    let mut best = None;
    let mut best_dx = f32::MAX;
    for (i, w) in words.iter().enumerate() {
        if w.line != line {
            continue;
        }
        let dx = if x < w.x {
            w.x - x
        } else if x > w.x + w.w {
            x - (w.x + w.w)
        } else {
            0.0
        };
        if dx < best_dx {
            best_dx = dx;
            best = Some(i);
            if dx == 0.0 {
                break;
            }
        }
    }
    best
}

/// 阅读序区间拼文本：换行按 line 下标，行内走 CJK 感知拼接。
pub(crate) fn ocr_text_in_word_range(words: &[OcrFlatWord], a: usize, b: usize) -> String {
    if words.is_empty() || a > b || b >= words.len() {
        return String::new();
    }
    let mut out = String::new();
    let mut cur_line = words[a].line;
    // 同一 group（同一个 OCR 词）先拼成一个 token，再交给 join_words：
    // 否则逐字条目会被当成多个 Latin 词，7465 变成「7 4 6 5」。
    let mut line_buf: Vec<String> = Vec::new();
    let mut cur_group = words[a].group;
    let mut cur_tok = String::new();
    let flush = |out: &mut String, buf: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let refs: Vec<&str> = buf.iter().map(String::as_str).collect();
        let joined = clipx_ocr::postprocess::join_words(&refs);
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&joined);
        buf.clear();
    };
    for w in &words[a..=b] {
        if w.line != cur_line {
            if !cur_tok.is_empty() {
                line_buf.push(std::mem::take(&mut cur_tok));
            }
            flush(&mut out, &mut line_buf);
            cur_line = w.line;
            cur_group = w.group;
        }
        if w.group != cur_group {
            if !cur_tok.is_empty() {
                line_buf.push(std::mem::take(&mut cur_tok));
            }
            cur_group = w.group;
        }
        cur_tok.push_str(w.text.trim());
    }
    if !cur_tok.is_empty() {
        line_buf.push(cur_tok);
    }
    flush(&mut out, &mut line_buf);
    out
}

/// 框选命中：有词用词，无词回退行。行中心/词中心落在归一化矩形内即选中，
/// 保持 OCR 阅读序，换行拼接。矩形过小返回空串。
fn ocr_lines_in_rect(
    lines: &[OcrLineView],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> String {
    let (xa, xb) = (x0.min(x1).clamp(0.0, 1.0), x0.max(x1).clamp(0.0, 1.0));
    let (ya, yb) = (y0.min(y1).clamp(0.0, 1.0), y0.max(y1).clamp(0.0, 1.0));
    if xb - xa < 0.005 && yb - ya < 0.005 {
        return String::new();
    }
    // 词命中：同行内按 CJK 感知空格拼接；行内词全中则直接用行文本。
    let has_words = lines.iter().any(|l| !l.words.is_empty());
    if has_words {
        let mut out = Vec::new();
        for l in lines {
            let hits: Vec<&str> = l
                .words
                .iter()
                .filter(|w| {
                    let cx = (w.x + w.w / 2.0).clamp(0.0, 1.0);
                    let cy = (w.y + w.h / 2.0).clamp(0.0, 1.0);
                    cx >= xa && cx <= xb && cy >= ya && cy <= yb
                })
                .map(|w| w.text.trim())
                .filter(|t| !t.is_empty())
                .collect();
            if hits.is_empty() {
                continue;
            }
            if hits.len() == l.words.iter().filter(|w| !w.text.trim().is_empty()).count() {
                out.push(l.text.trim().to_string());
            } else {
                out.push(clipx_ocr::postprocess::join_words(&hits));
            }
        }
        return out.join("\n");
    }
    lines
        .iter()
        .filter(|l| {
            let cx = (l.x + l.w / 2.0).clamp(0.0, 1.0);
            let cy = (l.y + l.h / 2.0).clamp(0.0, 1.0);
            cx >= xa && cx <= xb && cy >= ya && cy <= yb
        })
        .map(|l| l.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_ocr_lines(raw: &str) -> Vec<OcrLineView> {
    #[derive(serde::Deserialize)]
    struct StoredWord {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    }
    #[derive(serde::Deserialize)]
    struct Stored {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        words: Vec<StoredWord>,
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let parsed: Vec<Stored> = serde_json::from_str(raw).unwrap_or_default();
    let mut word_total = 0;
    parsed
        .into_iter()
        .take(OCR_LINES_CAP)
        .filter_map(|s| {
            let text = s.text.trim().to_string();
            if text.is_empty() {
                return None;
            }
            let text = text.chars().take(500).collect::<String>();
            let x = s.x.clamp(0.0, 1.0);
            let y = s.y.clamp(0.0, 1.0);
            let words = s
                .words
                .into_iter()
                .filter_map(|w| {
                    let t = w.text.trim().to_string();
                    if t.is_empty() || word_total >= OCR_WORDS_CAP {
                        return None;
                    }
                    word_total += 1;
                    let x = w.x.clamp(0.0, 1.0);
                    let y = w.y.clamp(0.0, 1.0);
                    Some(OcrWordView {
                        text: t.chars().take(200).collect(),
                        x,
                        y,
                        w: w.w.clamp(0.0, 1.0 - x),
                        h: w.h.clamp(0.0, 1.0 - y),
                    })
                })
                .collect();
            Some(OcrLineView {
                text,
                x,
                y,
                w: s.w.clamp(0.0, 1.0 - x),
                h: s.h.clamp(0.0, 1.0 - y),
                words,
            })
        })
        .collect()
}

fn preview_text_only(text: String, info: String) -> PreviewData {
    let (mut text, mono, extra) = format_preview_text(text);
    // 空文本条目：给一句占位，免得预览区只剩标题和底栏一片空白。
    if text.trim().is_empty() {
        text = "（空内容）".to_string();
    }
    let info = match extra {
        Some(s) => format!("{info} · {s}"),
        None => info,
    };
    PreviewData {
        has_image: false,
        image: ImageData::default(),
        text,
        info,
        mono,
        file_paths: Vec::new(),
        file_idx: 0,
        ocr_lines: Vec::new(),
        qr: Vec::new(),
        preview_doc: None,
        preview_doc_path: String::new(),
    }
}

/// 预览正文上限：避免超大 JSON pretty-print 撑爆 UI。
const PREVIEW_TEXT_MAX: usize = 48_000;

fn truncate_preview_text(s: &str) -> String {
    let mut it = s.chars();
    let taken: String = it.by_ref().take(PREVIEW_TEXT_MAX).collect();
    if it.next().is_some() {
        format!("{taken}\n…（已截断）")
    } else {
        taken
    }
}

fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Object(_) => "对象",
        serde_json::Value::Array(_) => "数组",
        serde_json::Value::String(_) => "字符串",
        serde_json::Value::Number(_) => "数字",
        serde_json::Value::Bool(_) => "布尔",
        serde_json::Value::Null => "null",
    }
}

fn json_shape_label(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Object(m) => {
            let mut keys: Vec<&str> = m.keys().map(|k| k.as_str()).take(8).collect();
            let extra = m.len().saturating_sub(keys.len());
            if extra > 0 {
                keys.push("…");
            }
            format!("JSON 对象 · {} 个键（{}）", m.len(), keys.join(", "))
        }
        serde_json::Value::Array(a) => {
            let inner = a.first().map(json_type_name).unwrap_or("空");
            format!("JSON 数组 · {} 项 · 元素: {inner}", a.len())
        }
        other => format!("JSON · {}", json_type_name(other)),
    }
}

/// 识别剪贴板色值：#RGB / #RRGGBB / RRGGBB / rgb(r,g,b)。
pub(crate) fn parse_clipboard_color(text: &str) -> Option<(u32, String)> {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let lower = first.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<_> = rest.split(',').map(str::trim).collect();
        if parts.len() == 3 {
            let r = parts[0].parse::<u32>().ok()?;
            let g = parts[1].parse::<u32>().ok()?;
            let b = parts[2].parse::<u32>().ok()?;
            if r <= 255 && g <= 255 && b <= 255 {
                let hex = format!("#{:02X}{:02X}{:02X}", r, g, b);
                return Some(((r << 16) | (g << 8) | b, hex));
            }
        }
        return None;
    }
    let h = first.trim().trim_start_matches('#');
    let h = if h.len() == 3 {
        let mut expanded = String::with_capacity(6);
        for c in h.chars() {
            expanded.push(c);
            expanded.push(c);
        }
        expanded
    } else {
        h.to_string()
    };
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    // 整段内容应几乎只有色值（最多再跟一两行说明），避免把长文里的 #abc 误判成颜色。
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 3 {
        return None;
    }
    let n = u32::from_str_radix(&h, 16).ok()?;
    Some((n, format!("#{}", h.to_ascii_uppercase())))
}

pub(crate) fn looks_like_link(text: &str) -> bool {
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > 2 {
        return false;
    }
    let first = lines[0];
    if first.len() > 2048 {
        return false;
    }
    let lower = first.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
}

fn maybe_request_link_meta(state: &mut State, deps: &LogicDeps) {
    let Some(p) = state.preview.as_ref() else {
        return;
    };
    if p.has_image {
        return;
    }
    if !looks_like_link(&p.text) {
        return;
    }
    let Some(url) = crate::link_meta::normalize_url(&p.text) else {
        return;
    };
    if state.link_meta_url == url && (state.link_meta.is_some() || state.link_meta_loading) {
        return;
    }
    state.link_meta = None;
    state.link_meta_url = url.clone();
    state.link_meta_loading = true;
    crate::link_meta::request(data_dir_of(deps), &url, deps.evt_tx.clone());
}

pub(crate) fn looks_like_code(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.len() < 24 {
        return false;
    }
    let lines = trimmed.lines().count();
    if lines < 2 {
        return false;
    }
    let has_brace = trimmed.contains('{') || trimmed.contains('}');
    let has_semi = trimmed.contains(';');
    let keywords = [
        "fn ", "def ", "function ", "const ", "let ", "var ", "import ", "export ",
        "class ", "struct ", "impl ", "public ", "private ", "return ", "#include",
    ];
    let hit = keywords.iter().any(|k| trimmed.contains(k));
    (has_brace && (has_semi || hit)) || (hit && lines >= 3)
}

fn code_shape_label(text: &str) -> String {
    let lines = text.lines().count();
    format!("代码 · {lines} 行")
}

/// 识别 JSON 则 pretty-print；色值 / 代码走专用展示。
fn format_preview_text(raw: String) -> (String, bool, Option<String>) {
    let trimmed = raw.trim();
    if let Some((_, hex)) = parse_clipboard_color(trimmed) {
        let mut body = hex;
        for line in trimmed.lines().skip(1) {
            let t = line.trim();
            if !t.is_empty() && parse_clipboard_color(t).is_none() {
                body.push('\n');
                body.push_str(t);
            }
        }
        return (body, false, Some("HEX 色值".into()));
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let extra = json_shape_label(&v);
            let pretty = serde_json::to_string_pretty(&v).unwrap_or_else(|_| raw.clone());
            return (truncate_preview_text(&pretty), true, Some(extra));
        }
    }
    if looks_like_code(trimmed) {
        return (
            truncate_preview_text(trimmed),
            true,
            Some(code_shape_label(trimmed)),
        );
    }
    (truncate_preview_text(&raw), false, None)
}

/// 空格快速预览：单文件加载结果（与剪贴板预览复用同一套内容模型/解码/富文档）。
pub(crate) struct SpaceFilePreview {
    pub image: ImageData,
    pub text: String,
    pub info: String,
    pub mono: bool,
    pub doc: Option<clipx_doc::RichDoc>,
    pub doc_path: String,
    pub qr: Vec<clipx_ocr::qr::QrCode>,
}

/// 资源管理器空格预览：从任意文件路径同步加载首屏（后台线程调用）。
pub(crate) fn load_space_file_preview(path: &str, decode_width: u32) -> SpaceFilePreview {
    match clipx_doc::load_file_preview(path, decode_width) {
        clipx_doc::LoadedFilePreview::Image(img) => {
            let image = img.map(decoded_image_to_data).unwrap_or_default();
            let info = if image.w > 0 && image.h > 0 {
                format!("图片 · {}×{}", image.w, image.h)
            } else {
                "图片 · 无法解码".to_string()
            };
            let qr = qr_codes_for_image(&image);
            SpaceFilePreview {
                image,
                text: String::new(),
                info,
                mono: false,
                doc: None,
                doc_path: String::new(),
                qr,
            }
        }
        clipx_doc::LoadedFilePreview::Rich(rp) => SpaceFilePreview {
            image: ImageData::default(),
            text: truncate_preview_text(&rp.view.text),
            info: rp.view.info,
            mono: rp.view.mono,
            doc: rp.doc,
            doc_path: rp.path,
            qr: Vec::new(),
        },
    }
}

fn load_files_preview(meta: &EntryMeta, store: &Store, decode_width: u32) -> PreviewData {
    load_files_preview_at(meta, store, 0, &[], decode_width)
}

/// OCR 行框/文本/底栏状态片段（剪贴板图片与文件图片共用）。
fn ocr_preview_parts(ocr: Option<clipx_store::OcrRow>) -> (Vec<OcrLineView>, String, String) {
    let state = ocr.as_ref().map(|o| o.state).unwrap_or(0);
    let ocr_boxes = ocr.as_ref().and_then(|o| o.boxes.clone()).unwrap_or_default();
    let ocr_text = ocr.and_then(|o| o.text).unwrap_or_default();
    let ocr_lines = parse_ocr_lines(&ocr_boxes);
    let (text, nblocks) = if ocr_lines.is_empty() {
        (ocr_text.clone(), 0)
    } else {
        grouped_ocr_text(&ocr_lines)
    };
    let suffix = match state {
        2 if ocr_text.trim().is_empty() => " · 无文字".to_string(),
        2 if ocr_lines.is_empty() => String::new(),
        2 => format!(" · {nblocks} 行"),
        3 => " · 识别失败".to_string(),
        _ => " · 识别中…".to_string(),
    };
    (ocr_lines, text, suffix)
}

/// 死链图片条目的正文提示（原图不在磁盘，正文里只剩历史 OCR 文字）。
///
/// 必须在正文最前面说清前提：这是文字，不是图片预览（2026-12-29 用户报
/// 「明明是图片，怎么展示成了 OCR 之后的文字」——条目指向输入法临时目录，
/// 文件被清理后就成了这样，旧实现直接把 OCR 文字当正文顶上，看着像预览坏了）。
fn stale_image_notice(path: &str) -> String {
    format!(
        "{}\n{}\n\n",
        crate::i18n::fill("原图片文件已不在磁盘：{path}", &[("{path}", path)]),
        crate::i18n::t("下面只是入库时识别出的文字，图片本身已无法预览或粘贴。"),
    )
}

/// 死链图片条目的底栏状态片段：说明原图不在，以及当前显示的是入库原图副本、
/// 入库缩略图还是历史文字（`from_thumb` 区分后两者）。
fn stale_image_info(
    image: &ImageData,
    lines: &[OcrLineView],
    text: &str,
    from_thumb: bool,
) -> String {
    let mut out = String::from(" · ");
    out.push_str(crate::i18n::t("原图已不在磁盘"));
    if image.w > 0 {
        out.push_str(" · ");
        out.push_str(if from_thumb {
            crate::i18n::t("显示入库缩略图")
        } else {
            crate::i18n::t("显示入库副本")
        });
        return out;
    }
    let n = if !lines.is_empty() {
        lines.len()
    } else {
        text.lines().filter(|l| !l.trim().is_empty()).count()
    };
    if n > 0 {
        out.push_str(&format!(" · {n} {}", crate::i18n::t("行文字")));
    }
    out
}

fn load_files_preview_at(
    meta: &EntryMeta,
    store: &Store,
    idx: usize,
    preloaded: &[String],
    decode_width: u32,
) -> PreviewData {
    let paths = if preloaded.is_empty() {
        store.get_files(meta.id).unwrap_or_default()
    } else {
        preloaded.to_vec()
    };
    let n = paths.len();
    if n == 0 {
        return PreviewData {
            has_image: false,
            image: ImageData::default(),
            text: String::new(),
            info: "文件 · 无路径".into(),
            mono: false,
            file_paths: paths,
            file_idx: 0,
            ocr_lines: Vec::new(),
            qr: Vec::new(),
            preview_doc: None,
            preview_doc_path: String::new(),
        };
    }
    let idx = idx.min(n - 1);
    let path = paths[idx].clone();
    match clipx_doc::load_file_preview(&path, decode_width) {
        clipx_doc::LoadedFilePreview::Image(img) => {
            let mut image = img.map(decoded_image_to_data).unwrap_or_default();
            let ocr = store.get_file_ocr(meta.id, &path);
            let (ocr_lines, ocr_text, ocr_suffix) = ocr_preview_parts(ocr);
            let seg = if n > 1 {
                format!(" · {}/{}", idx + 1, n)
            } else {
                String::new()
            };
            // 源图可能早就没了：典型是文件条目指向**别人的临时目录**
            //（输入法 `Tencent\WeType\ClipboardTmp`、`%TEMP%` 之类），被清理后就只剩路径 + OCR 文字。
            // 这种条目绝不能把 OCR 文字当成"图片预览"顶上（用户 2026-12-29 报「明明是图片，
            // 怎么展示成了 OCR 之后的文字」）：先拿入库时生成的缩略图顶住，实在没有就在正文
            // 第一行写清「原图已不在磁盘」，下面的文字只是历史识别结果。
            let stale = image.w == 0;
            let mut stale_info = String::new();
            if stale {
                // 先看入库留档的原图副本（新条目才有），再看入库缩略图。
                if let Some(row) = store.get_image(meta.id) {
                    if !row.blob.is_empty() {
                        let d = decode_image_limited(&row.blob, decode_width);
                        if d.w > 0 {
                            image = d;
                        }
                    }
                }
            }
            let restored = image.w > 0 && stale;
            let mut from_thumb = false;
            if stale && !restored {
                if let Some(t) = store.get_thumb(meta.id) {
                    if t.blob.len() > 0 {
                        let d = decode_image_limited(&t.blob, decode_width);
                        if d.w > 0 {
                            image = d;
                            from_thumb = true;
                        }
                    }
                }
            }
            let dims = if image.w == 0 {
                "无法解码".into()
            } else {
                format!("{}×{}", image.w, image.h)
            };
            if stale {
                stale_info = stale_image_info(&image, &ocr_lines, &ocr_text, from_thumb);
            }
            let (text, info) = if image.w == 0 {
                // 连缩略图都没有：正文只放历史文字，但必须先声明前提，不让它冒充图片。
                (
                    format!("{}{}", stale_image_notice(&path), ocr_text),
                    format!("文件 · {n} 项{seg} · {stale_info}"),
                )
            } else {
                (ocr_text, format!("文件 · {n} 项{seg} · {dims}{ocr_suffix}{stale_info}"))
            };
            let qr = qr_codes_for_image(&image);
            PreviewData {
                has_image: image.w > 0,
                image,
                text,
                info,
                mono: false,
                file_paths: paths,
                file_idx: idx,
                ocr_lines,
                qr,
                preview_doc: None,
                preview_doc_path: String::new(),
            }
        }
        // 非图片：统一走 clipx-doc 单文件加载器（结构化文档模型/文本摘录/目录清单/元数据卡）。
        clipx_doc::LoadedFilePreview::Rich(rp) => {
            let info = if n > 1 {
                format!("文件 · {n} 项 · {}/{} · {}", idx + 1, n, rp.view.info)
            } else {
                rp.view.info
            };
            PreviewData {
                has_image: false,
                image: ImageData::default(),
                text: truncate_preview_text(&rp.view.text),
                info,
                mono: rp.view.mono,
                file_paths: paths,
                file_idx: idx,
                ocr_lines: Vec::new(),
                qr: Vec::new(),
                preview_doc: rp.doc,
                preview_doc_path: rp.path,
            }
        }
    }
}

fn preview_send_file(
    req: &PreviewReq,
    store: &Store,
    evt_tx: &std::sync::mpsc::Sender<AppEvt>,
    xlsx_full_tx: &std::sync::mpsc::Sender<FullPreviewReq>,
    pptx_full_tx: &std::sync::mpsc::Sender<FullPreviewReq>,
) -> Option<Vec<String>> {
    let p = load_files_preview_at(
        &req.meta,
        store,
        req.file_idx,
        &req.file_paths,
        req.decode_width,
    );
    let paths = p.file_paths.clone();
    let tier = preview_ready_tier(req.decode_width);
    // 大 xlsx 首屏只带了前若干行：先投首屏结果让预览秒开，再排队后台整表补全。
    // CSV/TSV 也复用 Workbook 模型（total_rows 含表头行），不走 xlsx 补全。
    let is_xlsx = p
        .preview_doc_path
        .rsplit('.')
        .next()
        .is_some_and(|e| e.eq_ignore_ascii_case("xlsx") || e.eq_ignore_ascii_case("xlsm"));
    let needs_full = is_xlsx
        && matches!(
            p.preview_doc.as_ref(),
            Some(clipx_doc::RichDoc::Xlsx(wb))
                if wb.sheets.iter().any(|s| s.header.is_none() && s.total_rows > s.rows.len())
        );
    if needs_full && !p.preview_doc_path.is_empty() {
        let _ = xlsx_full_tx.send(FullPreviewReq {
            gen: req.gen,
            id: req.meta.id,
            tier,
            file_idx: p.file_idx,
            file_paths: paths.clone(),
            path: p.preview_doc_path.clone(),
        });
    }
    // 大 pptx 首屏只解析前几页（`Deck::truncated`）：先让预览秒开，后台补全完整页；
    // 回包沿用同 gen/file_idx，UI 侧原位替换并保留当前滚动页。
    let needs_pptx_full = matches!(
        p.preview_doc.as_ref(),
        Some(clipx_doc::RichDoc::Pptx(deck)) if deck.truncated
    );
    if needs_pptx_full && !p.preview_doc_path.is_empty() {
        let _ = pptx_full_tx.send(FullPreviewReq {
            gen: req.gen,
            id: req.meta.id,
            tier,
            file_idx: p.file_idx,
            file_paths: paths.clone(),
            path: p.preview_doc_path.clone(),
        });
    }
    send_preview_ready(req, evt_tx, tier, p);
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

fn preview_send_file_at(
    req: &PreviewReq,
    paths: &[String],
    idx: usize,
    decode_width: u32,
    evt_tx: &std::sync::mpsc::Sender<AppEvt>,
) {
    if paths.is_empty() {
        return;
    }
    let idx = idx.min(paths.len() - 1);
    let image = decode_image_limited_path(&paths[idx], decode_width);
    let _ = evt_tx.send(AppEvt::PreviewReady {
        gen: req.gen,
        id: req.meta.id,
        tier: preview_ready_tier(decode_width),
        has_image: image.w > 0,
        image,
        text: String::new(),
        info: String::new(),
        mono: false,
        file_paths: paths.to_vec(),
        file_idx: idx,
        ocr_lines: Vec::new(),
        qr: Vec::new(),
        doc: None,
        doc_path: String::new(),
    });
}

fn send_preview_ready(
    req: &PreviewReq,
    evt_tx: &std::sync::mpsc::Sender<AppEvt>,
    tier: u8,
    p: PreviewData,
) {
    let _ = evt_tx.send(AppEvt::PreviewReady {
        gen: req.gen,
        id: req.meta.id,
        tier,
        has_image: p.has_image,
        image: p.image,
        text: p.text,
        info: p.info,
        mono: p.mono,
        file_paths: p.file_paths,
        file_idx: p.file_idx,
        ocr_lines: p.ocr_lines,
        qr: p.qr,
        doc: p.preview_doc,
        doc_path: p.preview_doc_path,
    });
}

/// 预览打开且多文件条目：←→ 逐个文件切换。返回 true 表示已消费，不再翻页。
fn preview_step_image(
    state: &mut State,
    deps: &LogicDeps,
    delta: i32,
) -> bool {
    if !state.preview_open {
        return false;
    }
    let Some(p) = state.preview.as_ref() else {
        return false;
    };
    if p.file_paths.len() <= 1 {
        return false;
    }
    let len = p.file_paths.len() as i32;
    let next = (p.file_idx as i32 + delta).rem_euclid(len) as usize;
    preview_show_file_index(state, deps, next)
}

fn preview_show_file_index(state: &mut State, _deps: &LogicDeps, next: usize) -> bool {
    if !state.preview_open {
        return false;
    }
    let Some(p) = state.preview.as_ref() else {
        return false;
    };
    if next >= p.file_paths.len() {
        return false;
    }
    let path = p.file_paths[next].clone();
    let paths = p.file_paths.clone();
    let n = paths.len();
    let cached = state.file_preview_cache.get(&path).cloned();
    let decode_width = if state.preview_hires_requested {
        PREVIEW_ZOOM_WIDTH
    } else {
        PREVIEW_DECODE_WIDTH
    };
    {
        let p = state.preview.as_mut().unwrap();
        p.file_idx = next;
        p.info = format!("文件 · {n} 项 · {}/{}", next + 1, n);
        p.ocr_lines.clear();
        p.preview_doc = None;
        p.preview_doc_path.clear();
        p.text.clear();
        p.mono = false;
        p.image = ImageData::default();
        p.has_image = false;
        if let Some(img) = cached.as_ref() {
            if img.w > 0 {
                p.image = img.clone();
                p.has_image = true;
            }
        }
    }
    state.preview_sel = None;
    state.preview_sel_text = None;
    state.preview_loading = !state.preview.as_ref().is_some_and(|p| p.has_image);
    push_ui(state);
    if let Some(item) = state.items.get(state.selected).cloned() {
        state.preview_loader.request(PreviewReq {
            gen: state.preview_gen,
            id: item.id,
            meta: item.meta,
            settings: state.settings.clone(),
            file_idx: next,
            file_paths: paths,
            decode_width,
        });
    }
    true
}

fn remember_file_preview(state: &mut State, path: String, img: ImageData) {
    if img.w == 0 {
        return;
    }
    if state.file_preview_cache.len() >= FILE_PREVIEW_CACHE_CAP
        && !state.file_preview_cache.contains_key(&path)
    {
        state.file_preview_cache.clear();
    }
    state.file_preview_cache.insert(path, img);
}

fn decoded_image_to_data(d: clipx_doc::DecodedImage) -> ImageData {
    ImageData {
        rgba: d.rgba.into(),
        w: d.w,
        h: d.h,
    }
}

/// 字节 → RGBA（Windows 走 WIC 边解边缩，失败回 `image` crate；统一在 clipx-doc）。
fn decode_image_limited(bytes: &[u8], max_dim: u32) -> ImageData {
    clipx_doc::decode_bytes_limited(bytes, max_dim)
        .map(decoded_image_to_data)
        .unwrap_or_default()
}

/// 文件路径 → RGBA（WIC 从路径边解边缩，避免整文件读入内存；统一在 clipx-doc）。
fn decode_image_limited_path(path: &str, max_dim: u32) -> ImageData {
    clipx_doc::decode_path_limited(path, max_dim)
        .map(decoded_image_to_data)
        .unwrap_or_default()
}

/// 事件循环线程上调用：RGBA → UI 图像。

/// 呼出时同步解开当前窗缩略图，避免第一屏空白。
fn ensure_window_thumbs(state: &mut State, deps: &LogicDeps) {
    if state.items.is_empty() {
        return;
    }
    let vis = visible_rows(state).max(1);
    let (base, end) = row_window(state.first_visible, vis, state.items.len());
    for m in &state.items[base..end] {
        if state.thumb_cache.contains_key(&m.meta.id) {
            continue;
        }
        if let Some(t) = deps.store.get_thumb(m.meta.id) {
            if !t.blob.is_empty() {
                state.thumb_cache.insert(m.meta.id, decode_image_limited(&t.blob, 128));
            }
        }
    }
    prune_thumb_cache(state);
}

/// 解码缩略图缓存上限：滚完 2000 图历史会无界增长（约 70MB+，直接爆 30MB 预算），
/// 超限只保留当前窗口附近，其余丢弃（滚回时后台线程重解，不堵滚动）。
const THUMB_CACHE_CAP: usize = 320;

fn prune_thumb_cache(state: &mut State) {
    if state.thumb_cache.len() <= THUMB_CACHE_CAP {
        return;
    }
    let vis = visible_rows(state).max(1);
    let lo = state.first_visible.saturating_sub(128).min(state.items.len());
    let hi = state
        .first_visible
        .saturating_add(vis + 128)
        .min(state.items.len())
        .max(lo);
    let keep: std::collections::HashSet<i64> =
        state.items.get(lo..hi).map(|w| w.iter().map(|m| m.meta.id).collect()).unwrap_or_default();
    state.thumb_cache.retain(|id, _| keep.contains(id));
}

/// 滚轮换窗：缺的缩略图丢到后台，不堵惯性。
fn request_window_thumbs(state: &mut State, deps: &LogicDeps) {
    if state.items.is_empty() {
        return;
    }
    let vis = visible_rows(state).max(1);
    let (base, end) = row_window(state.first_visible, vis, state.items.len());
    let mut missing = Vec::new();
    for m in &state.items[base..end] {
        if !matches!(m.meta.kind, EntryKind::Image | EntryKind::Files) {
            continue;
        }
        if state.thumb_cache.contains_key(&m.meta.id) {
            continue;
        }
        if !state.thumb_inflight.insert(m.meta.id) {
            continue;
        }
        missing.push(m.meta.id);
    }
    if missing.is_empty() {
        return;
    }
    let store = deps.store.clone();
    let tx = deps.evt_tx.clone();
    let _ = std::thread::Builder::new()
        .name("clipx-thumbs".into())
        .spawn(move || {
            let mut thumbs = Vec::with_capacity(missing.len());
            for id in missing {
                let img = store
                    .get_thumb(id)
                    .filter(|t| !t.blob.is_empty())
                    .map(|t| decode_image_limited(&t.blob, 128))
                    .unwrap_or_default();
                thumbs.push((id, img));
            }
            let _ = tx.send(AppEvt::FileThumbsReady(thumbs));
        });
}

fn show_popup(state: &mut State, deps: &LogicDeps) {
    // 主弹窗呼出即收起空格预览浮窗（两者不同时出现）。
    crate::space_preview::disable();
    // 主弹窗呼出即结束上一段输入会话：隐藏期间不保留旧锚点，避免复活。
    #[cfg(any(windows, target_os = "macos"))]
    {
        state.text_session = None;
        state.selection_session = None;
    }
    // 先收 HUD 再关行内窗：hide_inline 会给槽位补一次判定，而此刻 visible 还是 false，
    // 直接判定会先把 HUD 亮出来再被下面的 show 收掉。
    queue_hud_hide_now(state);
    // 主窗与行内小窗/填充下拉窗互斥：开主窗先关它们。
    if state.inline_visible || state.inline_preview_on {
        hide_inline(state, deps);
    }
    if state.fill_visible {
        fill_hide(state, deps);
    }
    state.inline_buffer.clear();
    query_programmatic(state, None);
    state.query_dirty_at = None;
    state.last_refresh_at = Some(std::time::Instant::now());
    state.filter = None;
    state.phrase_only = false;
    state.soft_filter = None;
    state.phrase_edit = None;
    state.preview_open = false;
    state.preview = None;
    state.preview_item_id = None;
    state.menu_open = false;
    state.menu_index = -1;
    state.cycle_active = false;
    state.hidden_at = None;
    state.shown_at = Some(std::time::Instant::now());
    // 队列视图只属于上一次会话：呼出时回到全部列表。
    state.queue_view = false;
    state.items = merge_list_items(state, deps);
    select_single(state, 0);
    state.first_visible = 0;
    state.pending_delete = None;
    ensure_window_thumbs(state, deps);
    state.visible = true;
    // 必须先于 set_visible(true)。可见之后才武装的话，Alt 自动重复会把 keyup 吞掉，
    // 第二次呼出系统一直认为 Alt 按着。
    keyboard_hook::arm_show_modifiers();
    keyboard_hook::set_visible(true);
    keyboard_hook::arm_click_modifiers();
    // 活钩不换。换钩放在这里而不是等界面刷新：刷新回调来得晚，
    // 会把已经在吃键的钩子拆掉，表现就是第一次能打字、后面全部失效。
    keyboard_hook::revive();
    // 自愈上次会话遗留的「修饰键按下」假象（Alt↑ 被残留 armed 位吞掉 /
    // 显隐时 reinstall 的无钩间隙丢 keyup）：不修的话本次会话所有普通键
    // 都被判成修饰组合放行给前台应用 —— 用户看到「所有按键监听失效」。
    keyboard_hook::heal_stuck_modifiers();
    // 只清单击/组合的武装位与穿透闩锁；**不动修饰键记账** —— 记账只由真实
    // keydown/keyup 写，show 时清它会让「按住 Alt 连点 `」的第二次判定看不见 Alt
    // （物理态又被我们自己吞了），轮选退化成 Toggle、` 落进搜索框。
    keyboard_hook::release_hotkey_modifiers();
    // 同 hide_popup：上一会话残留的「Alt 已用于点选」不能跨会话，见 hide_popup 注释。
    state.alt_click_used = false;
    #[cfg(windows)]
    {
        state.foreground_at_show = win_popup::foreground_hwnd();
        crate::win_popup::append_debug_log(
            "hotkey_debug.log",
            &format!("show {}", keyboard_hook::modifier_debug()),
        );
        // 修饰键事件环：谁按下/放开、哪一下被吞、谁清了记账、` 是否落成字符。
        // 钩子里只能写原子，落盘在这里做。
        crate::win_popup::append_debug_log(
            "hotkey_debug.log",
            &format!("mod-ring(show) {}", keyboard_hook::drain_mod_ring()),
        );
    }
    // mac：目标是前台应用 pid。前台是自己（用户点过弹窗/设置窗）时得 0，保留上一次目标。
    #[cfg(target_os = "macos")]
    {
        let fg = win_popup::foreground_hwnd();
        if fg != 0 {
            state.foreground_at_show = fg;
        }
    }
    let mut bundle = ui_bundle(state);
    bundle.show = true;
    bundle.reposition = true;
    let anchor_once = state.popup_anchor_once.take();
    #[cfg(windows)]
    let (ax, ay, anchor_branch) = match anchor_once {
        Some((x, y)) => (x, y, "float-ball".to_string()),
        None => win_popup::resolve_popup_anchor(&state.settings.popup_position),
    };
    #[cfg(target_os = "macos")]
    let (ax, ay, anchor_branch) = match anchor_once {
        Some((x, y)) => (x, y, "float-ball".to_string()),
        None => win_popup::resolve_popup_anchor(&state.settings.popup_position),
    };
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let _ = anchor_once;
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let (ax, ay, anchor_branch) = (0, 0, "unsupported".to_string());
    bundle.anchor_x = ax;
    bundle.anchor_y = ay;
    #[cfg(windows)]
    win_popup::append_pos_log(&format!(
        "show mode={} {} branch={} {} {}",
        state.settings.popup_position,
        win_popup::fg_debug(),
        anchor_branch,
        win_popup::placement_debug(bundle.width, bundle.height, ax, ay),
        // Mouse 模式没跑定位链，不贴陈旧耗时。
        if state.settings.popup_position == "Caret" {
            format!(
                "{} uia[{}]",
                win_popup::last_measure_timings(),
                win_popup::last_uia_timings()
            )
        } else {
            String::new()
        },
    ));
    publish_popup(PopupMsg::Frame(frame_of(bundle)));
    // 主弹窗接管槽位：队列 HUD 让位（面板自带胶囊/队列视图）。
    queue_hud_sync(state);
    let store = deps.store.clone();
    let tx = deps.evt_tx.clone();
    let _ = std::thread::Builder::new()
        .name("clipx-file-thumbs".into())
        .spawn(move || {
            let rows = store.backfill_file_thumbs(40);
            let thumbs: Vec<(i64, ImageData)> = rows
                .into_iter()
                .map(|(id, t)| (id, decode_image_limited(&t.blob, 128)))
                .filter(|(_, img)| img.w > 0)
                .collect();
            if !thumbs.is_empty() {
                let _ = tx.send(AppEvt::FileThumbsReady(thumbs));
            }
        });
}

/// 钥匙按钮显隐 + 落位（M2；常驻实例复用，与行内小窗同 pattern）。
/// 探针 500ms 投递自带变化去重，这里再按当前态去重一次：
/// 显示中跟随只调位置（不重 show、不抖尺寸），首显才走主题+抖动全套。
/// 探针密码上下文是否新鲜可用（3s 内 + 前台没换）：热键直达填充窗的门。
/// 纯判断，不动状态。
fn field_ctx_fresh() -> bool {
    let Some((_rect, fg, at)) = crate::vault_inline::last_field_ctx() else {
        return false;
    };
    if at.elapsed() > std::time::Duration::from_secs(3) {
        return false;
    }
    fg == crate::win_popup::foreground_hwnd()
}

/// 大窗快选（原 VaultShow 体）：Toggle 语义 + 关联记忆预填 + 刷新推送。
/// 填充窗回落路径与其余非字段上下文共用。
fn open_vault_quickpick(
    state: &mut State,
    deps: &LogicDeps,
) {
    if state.fj.visible {
        fj_hide(state, deps);
    }
    if state.visible {
        hide_popup(state);
        state.vault_autotype = false;
    } else {
        state.qf.end_if_active();
        state.vault_autotype = true;
        // 钥匙按钮让路：快选打开期间不挡输入框（探针 500ms 内也会自己藏，
        // 这里立即藏一次，省半秒穿帮）。
        set_vaultkey_visible(state, deps, false, 0, 0);
        show_popup(state, deps);
        // 关联记忆预填：上次这个应用用的条目名，用户直接回车即填；
        // 没记忆就空 `bw `，靠 M0 的前台匹配置顶挑（浏览器防错位见
        // `vault_show_preset` 注释）。
        let exe = crate::win_popup::foreground_exe_base();
        let preset = vault_show_preset(&state.settings.vault_assoc, &exe);
        query_programmatic(state, Some(&preset));
        refresh(state, deps, true);
        push_ui(state);
    }
}

/// 账号填充下拉窗：视图行（过滤 + 按前台上下文排序，上限 6 行）。
/// 空过滤串 = suggest 排序：非浏览器只留 ≥1 分；浏览器只留 host 匹配
/// （≥2 分），地址栏 host 未知时手动浏览全量（自动弹出另行禁用）；
/// 有过滤串 = 子串命中（名/用户名/uri，不分大小写）再按分排序，保证
/// 浏览器地址栏读不到时手动仍可搜索。纯函数，单测锁定。
fn fill_view_rows(
    items: &[VaultItem],
    filter: &str,
    ctx: &VaultCtx,
    extra: &[String],
) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    let mut scored: Vec<(usize, u8)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let s = ctx.score(it, extra);
            if f.is_empty() {
                let show = if ctx.browser {
                    if ctx.page_host.is_empty() {
                        true
                    } else {
                        s >= 2
                    }
                } else {
                    s >= 1
                };
                show.then_some((i, s))
            } else {
                let hay = format!(
                    "{} {} {} {}",
                    it.name,
                    it.username,
                    it.uri,
                    it.uris.join(" ")
                )
                .to_lowercase();
                hay.contains(&f).then_some((i, s))
            }
        })
        .collect();
    scored.sort_by_key(|(_, s)| std::cmp::Reverse(*s));
    scored.into_iter().take(6).map(|(i, _)| i).collect()
}

/// 填充下拉窗打开请求（钥匙点击/热键字段上下文/自动出现共用入口）：
/// 锚点用探针侧最新密码上下文矩形；拿不到矩形回落大窗（无锚点不瞎弹）。
/// 锁态直开（无需拉取）；解锁态拉取走后台（VaultSuggestReady 回填后开窗），
/// 绝不在逻辑线程 spawn。`auto`：true=探针自动出现（回填后 ≥2 分门控），
/// false=手动（不设限）。返回 true = 已处理（直开或已挂起拉取）。
fn fill_open_request(state: &mut State, deps: &LogicDeps, auto: bool) -> bool {
    use crate::win_popup::append_debug_log as dlog;
    let Some((rect, fg, at)) = crate::vault_inline::last_field_ctx() else {
        dlog("vaultkey_watch.log", "fill: no-field-ctx>big");
        return false;
    };
    // mac：点钥匙按钮或解锁窗关闭后前台可能停在本应用，先还给输入框所在应用。
    #[cfg(target_os = "macos")]
    if !auto
        && fg > 0
        && crate::mac_win::frontmost_pid() == 0
        && crate::mac_win::paste_target_pid() == fg
        && at.elapsed() <= std::time::Duration::from_secs(3)
    {
        crate::win_popup::restore_foreground(fg);
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(20));
            if crate::mac_win::frontmost_pid() == fg {
                break;
            }
        }
    }
    // 前台已换（探针上下文过期）：不瞎弹，调用方回落大窗。
    if fg != crate::win_popup::foreground_hwnd() {
        dlog("vaultkey_watch.log", "fill: fg-moved>big");
        return false;
    }
    // 探针上下文超过 3s 不再新鲜：禁止拿旧输入框位置/旧上下文弹窗。
    if at.elapsed() > std::time::Duration::from_secs(3) {
        dlog("vaultkey_watch.log", "fill: ctx-stale>big");
        return false;
    }
    let (exe, title) = vault_foreground_ctx();
    let ctx = VaultCtx::from_fg(exe, title);
    // 浏览器地址栏读不到 host：自动弹出必须关闭（手动仍可搜）。
    if auto && ctx.browser && ctx.page_host.is_empty() {
        dlog("vaultkey_watch.log", "fill: auto browser-no-host>no");
        return false;
    }
    state.fill_rect = Some(rect);
    state.fill_ctx = ctx.clone();
    state.fill_filter.clear();
    state.fill_selected = 0;
    // 锁态判定（serve 热时 46ms 读状态；serve 不热走内存会话兜底）：
    // 锁了就直开锁态行——拉取必然失败，等回填只会静默无反应。
    let unlocked = match clipx_vault::serve::try_client_fast() {
        Some(c) => matches!(c.status_info(), Ok((_, _, st)) if st == "unlocked"),
        None => state.vault.has_session(),
    };
    dlog(
        "vaultkey_watch.log",
        &format!(
            "fill: req auto={auto} unlocked={unlocked} browser={} host_known={}",
            ctx.browser,
            !ctx.page_host.is_empty()
        ),
    );
    // 自动出现只针对已解锁且匹配判据足够的密码/账号上下文；锁态保留钥匙
    // 按钮手动点开，不自动顶出锁态行（陌生页/通用登录页不弹）。
    if auto && !unlocked {
        dlog("vaultkey_watch.log", "fill: auto locked>no");
        return false;
    }
    if !unlocked {
        state.fill_items.clear();
        state.fill_locked = true;
        fill_show(state, deps);
        return true;
    }
    state.fill_locked = false;
    // 去重：建议缓存新鲜（同前台上下文 30s 内）直接开窗，不再 spawn 全量拉取——
    // 探针 show/hide 翻转时会高频触发请求，不去重等于每拍全量 list（985 条
    // 级别），daemon + 主线程 JSON 解析双双被打满，"很慢很卡"的主因之一。
    let fresh_cache = state
        .vault_cache
        .suggest_at
        .is_some_and(|t| t.elapsed() < VAULT_SUGGEST_TTL)
        && state.vault_cache.suggest_ctx == ctx;
    if fresh_cache {
        state.fill_items = state.vault_cache.suggest.clone();
        state.fill_selected = 0;
        state.fill_filter.clear();
        if auto {
            let words = vault_words(state);
            let idx = suggest_rank(&state.fill_items, &ctx, &words);
            let ok = idx.first().is_some_and(|&i| {
                state
                    .fill_items
                    .get(i)
                    .is_some_and(|it| ctx.score(it, &words) >= 2)
            });
            dlog(
                "vaultkey_watch.log",
                &format!("fill: cache-hit auto={auto} pass={ok}"),
            );
            if !ok {
                return false;
            }
        }
        fill_show(state, deps);
        dlog(
            "vaultkey_watch.log",
            &format!("fill: opened-cache n={}", state.fill_items.len()),
        );
        return true;
    }
    // daemon 热才拉（46ms 级）；冷链路回落大窗（呼出路径不被 4s 卡）。
    if clipx_vault::serve::try_client_fast().is_some() {
        state.fill_pending_open = true;
        state.fill_pending_auto = auto;
        state.fill_pending_at = Some(std::time::Instant::now());
        let tx = deps.evt_tx.clone();
        let bg_ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("clipx-vault-fill".into())
            .spawn(move || {
                let r = clipx_vault::serve::try_client_fast().and_then(|c| c.list("").ok());
                dlog(
                    "vaultkey_watch.log",
                    &format!("fill: fetch done ok={}", r.is_some()),
                );
                if let Some(items) = r {
                    let _ = tx.send(AppEvt::VaultSuggestReady { ctx: bg_ctx, items });
                }
            });
        return true;
    }
    dlog("vaultkey_watch.log", "fill: serve-cold>big");
    false
}

/// 建议回填后开窗（fill_pending_open 置位时）：缓存已由 Done 臂落盘，
/// 这里只做前台一致性门 + 自动出现阈值（≥2 分才自动弹，手动点开不设限）。
/// 返回 true = 已开窗（调用方隐藏钥匙按钮）。
fn fill_open_from_cache(state: &mut State, deps: &LogicDeps, auto: bool) -> bool {
    if !state.fill_pending_open {
        return false;
    }
    // 焦点正在 350ms 去抖窗口里（刚离开输入框）：先不弹；若焦点回来再弹，
    // 真离开则由 fill_focus_tick 过期清 pending。
    if state.fill_hide_at.is_some() {
        return false;
    }
    // 拉取静默失败（无回填）后残留的 pend：超 10s 不再开窗，防误弹。
    let fresh_pend = state
        .fill_pending_at
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10));
    state.fill_pending_open = false;
    state.fill_pending_auto = false;
    state.fill_pending_at = None;
    if !fresh_pend {
        return false;
    }
    let ctx = VaultCtx::current();
    if ctx.exe.is_empty() && ctx.title.is_empty() && !ctx.browser {
        return false;
    }
    if ctx != state.fill_ctx {
        return false;
    }
    if auto && ctx.browser && ctx.page_host.is_empty() {
        return false;
    }
    let words = vault_words(state);
    let idx = suggest_rank(&state.vault_cache.suggest, &ctx, &words);
    let top = idx.first().copied().and_then(|i| {
        state.vault_cache.suggest.get(i).map(|it| {
            (
                it.name.clone(),
                ctx.score(it, &words),
            )
        })
    });
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!(
            "fill: gate auto={auto} n={} browser={} host_known={} top={:?}",
            state.vault_cache.suggest.len(),
            ctx.browser,
            !ctx.page_host.is_empty(),
            top.map(|(n, s)| format!("{n}:{s}")),
        ),
    );
    if auto && idx.first().is_none_or(|&i| {
        state
            .vault_cache
            .suggest
            .get(i)
            .is_none_or(|it| ctx.score(it, &words) < 2)
    }) {
        return false;
    }
    state.fill_items = state.vault_cache.suggest.clone();
    state.fill_selected = 0;
    state.fill_filter.clear();
    state.fill_locked = false;
    fill_show(state, deps);
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!("fill: opened auto={auto} n={}", state.fill_items.len()),
    );
    true
}

/// 下拉窗推送（无状态重算；选中钳制；隐藏态是空操作）。
fn fill_push(state: &mut State, deps: &LogicDeps) {
    use crate::vault_fill as vf;
    if !state.fill_visible {
        return;
    }
    let Some(rect) = state.fill_rect else {
        return;
    };
    // 标题/站点/前台变化后即时刷新排序（不长期缓存旧上下文）；
    // 地址栏 host 只放在内存上下文里，不写日志。
    let cur_ctx = VaultCtx::current();
    if cur_ctx != state.fill_ctx
        && (!cur_ctx.exe.is_empty() || !cur_ctx.title.is_empty() || cur_ctx.browser)
    {
        state.fill_ctx = cur_ctx;
    }
    let view = fill_view_rows(
        &state.fill_items,
        &state.fill_filter,
        &state.fill_ctx,
        &vault_words(state),
    );
    if state.fill_selected >= view.len().max(1) {
        state.fill_selected = 0;
    }
    let rows: Vec<vf::FillRowData> = view
        .iter()
        .map(|&i| {
            let it = &state.fill_items[i];
            vf::FillRowData {
                letter: vf::row_letter(&it.name),
                name: it.name.clone(),
                user: it.subtitle(),
            }
        })
        .collect();
    let n = rows.len();
    // 锁态优先（直开路径不拉取，vault_is_unlocked 看异步探活可能滞后，
    // 以本次打开的判定为准；解锁成功后重拉会清掉）。
    let mode = if state.fill_locked {
        "locked"
    } else if n == 0 {
        "empty"
    } else {
        "list"
    };
    #[cfg(not(target_os = "macos"))]
    let (work, (sx, sy)) =
        crate::win_popup::monitor_work_and_dpi(rect.0 + rect.2 / 2, rect.1 + rect.3);
    // macOS：探针矩形是 CG pt（scale 恒 1），工作区取锚点所在显示器（CG），顶部让出菜单栏 25pt。
    #[cfg(target_os = "macos")]
    let (work, (sx, sy)) = (
        crate::mac_ax::display_bounds_at(
            (rect.0 + rect.2 / 2) as f64,
            (rect.1 + rect.3) as f64,
        )
        .map(|(l, t, r, b)| (l as i32, t as i32 + 25, r as i32, b as i32))
        .unwrap_or((0, 0, 65535, 65535)),
        (1.0, 1.0),
    );
    // 逻辑宽跟输入框（物理→逻辑换算后再 clamp；Slint 布局与原生尺寸同源）。
    let w_log = vf::fill_width((rect.2 as f64 / sx).round() as i32) as f64;
    let h_log = 50.0
        + if mode == "list" {
            n.max(1) as f64 * 42.0
        } else {
            46.0
        };
    let w_phys = (w_log * sx).round() as i32;
    let h_phys = (h_log * sy).round() as i32;
    let (x, y) = vf::fill_anchor(rect, w_phys, h_phys, work);
    #[cfg(target_os = "macos")]
    let y = crate::mac_ax::cg_to_appkit_top(y as f64).round() as i32;
    let w = w_log as f32;
    let h = h_log as f32;
    let (hint, state_text, state_icon, state_btn) = match mode {
        "locked" => (
            crate::i18n::t("Enter 解锁 · Esc 关闭").to_string(),
            crate::i18n::t("密码库已锁定").to_string(),
            crate::i18n::t("锁").to_string(),
            crate::i18n::t("解锁").to_string(),
        ),
        "empty" => (
            crate::i18n::t("上下选择 · Enter 填充 · Esc 关闭").to_string(),
            crate::i18n::t("无匹配候选").to_string(),
            crate::i18n::t("搜").to_string(),
            crate::i18n::t("去搜索").to_string(),
        ),
        _ => (
            crate::i18n::t("上下选择 · Enter 填充 · Esc 关闭").to_string(),
            String::new(),
            String::new(),
            String::new(),
        ),
    };
    vf::show(vf::FillSnapshot {
            rows,
            selected: state.fill_selected.min(n.saturating_sub(1)),
            mode,
            hint,
            state_text,
            state_icon,
            state_btn,
            x,
            y,
            w,
            h,
            dark: theme_dark(&state.settings),
            glass: theme_glass(&state.settings),
        });
}

/// 下拉窗显示（开窗 + 钩子吞键策略同步 + 藏钥匙按钮防重叠）。
fn fill_show(state: &mut State, deps: &LogicDeps) {
    state.fill_hide_at = None;
    if state.fill_visible {
        fill_push(state, deps);
        return;
    }
    state.fill_visible = true;
    crate::keyboard_hook::set_fill_visible(true);
    // 填充窗开了钥匙按钮即让路（同一输入框只留一个入口）。
    set_vaultkey_visible(state, deps, false, 0, 0);
    fill_push(state, deps);
}

/// 下拉窗隐藏（清过滤串 + 钩子策略复位；探针记忆不动，下次焦点事件重发）。
fn fill_hide(state: &mut State, deps: &LogicDeps) {
    state.fill_hide_at = None;
    state.fill_pending_open = false;
    state.fill_pending_auto = false;
    state.fill_pending_at = None;
    if !state.fill_visible {
        return;
    }
    state.fill_visible = false;
    state.fill_filter.clear();
    state.fill_selected = 0;
    state.fill_locked = false;
    crate::keyboard_hook::set_fill_visible(false);
    crate::vault_fill::hide();
}

/// 焦点短抖动去抖窗口：350ms 内回来不隐藏、不重弹。
const FILL_HIDE_DEBOUNCE: Duration = Duration::from_millis(350);

/// 纯函数：去抖时刻是否已到（单测锁定）。
fn fill_hide_debounce_elapsed(at: Option<std::time::Instant>) -> bool {
    at.is_some_and(|t| t.elapsed() >= FILL_HIDE_DEBOUNCE)
}

/// 焦点离开输入框后的周期收尾（由 check_foreground 200ms tick 驱动）：
/// 超过去抖窗口才真正隐藏下拉窗并取消未完成的自动开窗。
fn fill_focus_tick(state: &mut State, deps: &LogicDeps) {
    let Some(at) = state.fill_hide_at else {
        return;
    };
    if !fill_hide_debounce_elapsed(Some(at)) {
        return;
    }
    if state.fill_visible {
        fill_hide(state, deps);
    } else {
        state.fill_hide_at = None;
        state.fill_pending_open = false;
        state.fill_pending_auto = false;
        state.fill_pending_at = None;
    }
}

/// 纯函数：自动锁定是否到点（minutes=0 关闭；仅已解锁且空闲/锁屏触发）。
/// `busy=true`（正在登录/解锁/同步等）时不抢锁，避免打断操作。
fn vault_autolock_due(
    minutes: i64,
    idle_secs: u64,
    session_locked: bool,
    unlocked: bool,
    busy: bool,
) -> bool {
    if minutes <= 0 || !unlocked || busy {
        return false;
    }
    session_locked || idle_secs >= (minutes as u64).saturating_mul(60)
}

/// 系统级空闲秒数（Windows GetLastInputInfo；非 Windows 返回 0，由平台能力扩展）。
#[cfg(windows)]
fn system_idle_secs() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut lii) };
    if ok.as_bool() {
        let now = unsafe { GetTickCount() };
        return (now.wrapping_sub(lii.dwTime) / 1000) as u64;
    }
    0
}

#[cfg(target_os = "macos")]
fn system_idle_secs() -> u64 {
    crate::mac_ax::system_idle_secs()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn system_idle_secs() -> u64 {
    0
}

/// 当前会话是否处于锁屏/切换状态（Windows WTS SessionFlags；无法判断返回 None）。
/// 直接链接 wtsapi32，避免为一个只读探测引入额外 windows feature。
#[cfg(windows)]
fn system_session_locked() -> Option<bool> {
    use std::ffi::c_void;
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQuerySessionInformationW(
            hserver: *mut c_void,
            sessionid: u32,
            wtsinfoclass: i32,
            ppbuffer: *mut *mut u16,
            pbytesreturned: *mut u32,
        ) -> i32;
        fn WTSFreeMemory(pmemory: *mut c_void);
    }
    const WTS_CURRENT_SERVER_HANDLE: *mut c_void = std::ptr::null_mut();
    const WTS_CURRENT_SESSION: u32 = 0xFFFF_FFFF;
    const WTS_SESSION_INFO_EX: i32 = 25;
    let mut buf: *mut u16 = std::ptr::null_mut();
    let mut bytes: u32 = 0;
    let ok = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTS_SESSION_INFO_EX,
            &mut buf,
            &mut bytes,
        )
    };
    if ok == 0 || buf.is_null() || bytes < 20 {
        return None;
    }
    // WTSINFOEXW：DWORD Level + 4 字节对齐填充，Data.Level1 的 SessionId 在
    // 偏移 8、SessionState 12、SessionFlags 16（实测本机解锁态=1）。
    let flags = unsafe { std::ptr::read_unaligned(buf.add(8) as *const i32) };
    unsafe { WTSFreeMemory(buf as *mut c_void) };
    match flags {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn system_session_locked() -> Option<bool> {
    crate::mac_ax::session_locked()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn system_session_locked() -> Option<bool> {
    None
}

/// 自动锁定周期检查（check_foreground 200ms tick 驱动）：
/// 空闲超时或系统锁屏 → 自动走 `vault_lock_flow`（清缓存/会话/隐藏填充窗）。
/// 60s 冷却防锁失败/状态刷新滞后导致每拍重入；日志只记原因与空闲秒数。
fn vault_autolock_tick(state: &mut State, deps: &LogicDeps) {
    if !state.settings.vault_enabled {
        return;
    }
    let minutes = state.settings.vault_auto_lock_minutes;
    if minutes <= 0 {
        return;
    }
    if state.vault_busy || state.vault_check_busy {
        return;
    }
    if !vault_is_unlocked(state) {
        state.vault_autolock_cooldown_at = None;
        return;
    }
    if state
        .vault_autolock_cooldown_at
        .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
    {
        return;
    }
    let locked = system_session_locked().unwrap_or(false);
    let idle = system_idle_secs();
    if vault_autolock_due(minutes, idle, locked, true, false) {
        state.vault_autolock_cooldown_at = Some(std::time::Instant::now());
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!(
                "autolock reason={} idle_secs={idle}",
                if locked { "session-lock" } else { "idle" }
            ),
        );
        vault_lock_flow(state, deps);
        notify(
            state,
            deps,
            crate::i18n::t(if locked {
                "密码库已自动锁定（系统锁屏）"
            } else {
                "密码库已自动锁定（空闲超时）"
            }),
        );
    }
}

/// 下拉窗确认填充（鼠标点行 / 回车当前行）：锁态走解锁弹窗，
/// 否则全填序列（UIA 直填优先，回落剪贴板；与 `bw ` 行同一条通道）。
fn fill_pick(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    view_idx: usize,
) {
    if state.fill_locked || !vault_is_unlocked(state) {
        fill_hide(state, deps);
        open_vault_dialog(state, deps, VaultDialogMode::Unlock);
        // 解锁成功后顺手回来继续填（Done 臂按此位重拉重开）。
        state.fill_pending_open = true;
        state.fill_pending_at = Some(std::time::Instant::now());
        return;
    }
    let view = fill_view_rows(
        &state.fill_items,
        &state.fill_filter,
        &state.fill_ctx,
        &vault_words(state),
    );
    let Some(&item_idx) = view.get(view_idx) else {
        // 空态回车：退回大窗搜索（过滤串带过去当查询词）。
        let q = state.fill_filter.clone();
        fill_hide(state, deps);
        open_vault_quickpick(state, deps);
        if !q.trim().is_empty() {
            let preset = format!("bw {q}");
            query_programmatic(state, Some(&preset));
            refresh(state, deps, true);
            push_ui(state);
        }
        return;
    };
    let Some(cached) = state.fill_items.get(item_idx).cloned() else {
        return;
    };
    // 前台即输入框所在窗（下拉窗 NOACTIVATE 从未抢过焦点），直接记为粘贴目标。
    #[cfg(windows)]
    {
        state.foreground_at_show = crate::win_popup::foreground_hwnd();
    }
    #[cfg(target_os = "macos")]
    {
        let fg = crate::vault_inline::last_field_ctx()
            .map(|(_, pid, _)| pid)
            .filter(|p| *p > 0)
            .unwrap_or_else(crate::mac_win::paste_target_pid);
        if fg != 0 {
            state.foreground_at_show = fg;
            // 鼠标点填充行可能把本应用激活：先把前台还给输入框所在应用。
            if crate::mac_win::frontmost_pid() != fg {
                crate::win_popup::restore_foreground(fg);
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    }
    fill_hide(state, deps);
    if let Err(msg) = autotype_fill_item(state, deps, clipboard, &cached) {
        notify_error(state, deps, msg);
    }
}

fn set_vaultkey_visible(state: &mut State, deps: &LogicDeps, show: bool, x: i32, y: i32) {
    let _ = deps;    // 裸 glyph 36px（随 vaultkey.slint）。
    const KEY_W: f32 = 36.0;
    const KEY_H: f32 = 36.0;
    // 定位走总入口（UIA/点击/钳制三路自裁决，见 resolve_key_anchor）。
    let ((x, y), src): ((i32, i32), &'static str) = if show {
        #[cfg(windows)]
        {
            crate::win_popup::resolve_key_anchor(x, y, KEY_W, KEY_H)
        }
        #[cfg(not(windows))]
        {
            let _ = (KEY_W, KEY_H);
            ((x, y), "uia")
        }
    } else {
        ((x, y), "hide")
    };
    // 注：钳制已在上面分支内完成（`clamp_to_work`），这里不再二次钳制。
    let (cur_show, cur_x, cur_y) = state.vaultkey_state;
    if cur_show == show && (!show || (cur_x == x && cur_y == y)) {
        return;
    }
    state.vaultkey_state = (show, x, y);
    let newly_shown = show && !cur_show;
    let _ = newly_shown;
    if !show && cur_show {
        // 主动藏（快选打开/焦点离开都走这里）：告诉探针丢弃"已发送"记忆，
        // 否则探针以为按钮还在、永不再发显示事件（双边状态不同步）。
        crate::vault_inline::request_resync();
    }
    // 诊断：事件到达即记（与探针侧发送日志对账）。
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!("evt {} {src} {x},{y}", if show { "show" } else { "hide" }),
    );
    crate::vault_key::publish(if show {
        crate::vault_key::VaultKeyMsg::Frame(Box::new(crate::vault_key::VaultKeyFrame {
            show: true,
            dark: theme_dark(&state.settings),
            glass: theme_glass(&state.settings),
            x,
            y,
        }))
    } else {
        crate::vault_key::VaultKeyMsg::Hide
    });
}

fn hide_popup(state: &mut State) {
    if popup_renderer_on() {
        publish_popup(PopupMsg::Hide);
    }
    state.visible = false;
    state.cycle_active = false;
    state.query_dirty_at = None;
    state.preview_open = false;
    state.preview = None;
    state.preview_item_id = None;
    state.preview_hires_requested = false;
    state.preview_loading = false;
    state.preview_text_focused = false;
    crate::keyboard_hook::clear_preview_text_selection();
    state.preview_sel = None;
    state.preview_sel_text = None;
    state.file_preview_cache.clear();
    state.menu_open = false;
    state.menu_index = -1;
    state.phrase_edit = None;
    state.text_edit = None;
    sync_edit_chrome(state);
    state.hidden_at = Some(std::time::Instant::now());
    state.shown_at = None;
    // 「这次 Alt 是拿来点选入队的」只对一次会话有效：会话结束必须清，
    // 否则它会活到下一次呼出，把那次裸点 Alt 的菜单吞掉一次
    // （2026-12-15 现场：呼出后第一次点 Alt 没反应、第二次才出菜单）。
    state.alt_click_used = false;
    keyboard_hook::set_visible(false);
    // mac：用户点过弹窗会把 clipx 激活；关窗后前台要交回目标，否则焦点落在隐形窗上。
    #[cfg(target_os = "macos")]
    crate::mac_win::yield_focus(state.foreground_at_show);
    #[cfg(windows)]
    {
        mouse_hook::POPUP_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
        crate::win_popup::append_debug_log(
            "hotkey_debug.log",
            &format!(
                "hide kbd_hits={} {}",
                keyboard_hook::hook_hits(),
                keyboard_hook::modifier_debug(),
            ),
        );
        // 会话结束前把修饰键事件环落盘（含 `` ` `` 是否落成字符）。
        crate::win_popup::append_debug_log(
            "hotkey_debug.log",
            &format!("mod-ring(hide) {}", keyboard_hook::drain_mod_ring()),
        );
    }
    crate::keyboard_hook::reinstall();
    crate::mouse_hook::reinstall();
    // 面板收起：队列非空且补全会话不在时，HUD 回到插入点槽位。
    queue_hud_sync(state);
    // 主弹窗占用预览浮层结束：若资源管理器右侧窗格预览此前被临时收起，这里恢复。
    crate::space_preview::resume_pane_if_any();
}

#[track_caller]
fn refresh(
    state: &mut State,
    deps: &LogicDeps,
    reset_selection: bool,
) {
    let t0 = std::time::Instant::now();
    // 本次刷新已覆盖最新 query，去抖标记同步清理。
    state.query_dirty_at = None;
    state.last_refresh_at = Some(std::time::Instant::now());
    // 非重置刷新（删除/置顶/粘贴计数等）：记住刷新前的深度与选中行，
    // 重建（只剩首页实、其余占位）后把那一屏重新取实——否则深页按一下 Del，
    // 整屏会变成占位行。重置刷新只看第一页。
    let keep_first = if reset_selection { 0 } else { state.first_visible };
    let keep_sel = if reset_selection { 0 } else { state.selected };
    state.items = merge_list_items(state, deps);
    if state.browse.active && !state.items.is_empty() {
        let vis = visible_rows(state).max(1);
        let lo = keep_first.min(keep_sel).saturating_sub(ROW_OVERSCAN);
        let hi = (keep_first.max(keep_sel) + vis + ROW_OVERSCAN).min(state.items.len());
        fill_browse_range(state, deps, lo, hi);
    }
    let t_merge = t0.elapsed().as_secs_f64() * 1000.0;
    // 去重/触顶可能删掉旧 id，队列里失效项对齐 WPF Deduplicate* 出队。
    // 分页窗口里未加载的深页只是占位槽，不能当成“已删除”；删除校验只在整取
    // （browse 未激活）时用完整 items 做。分页态的失效 Db 条目由实际粘贴/解析路径兜底。
    let paged = state.browse.active;
    state.batch_queue.retain(|id| {
        matches!(id, ItemId::Ext(..))
            || paged
            || state.items.iter().any(|m| m.id == *id)
    });
    if reset_selection {
        select_single(state, 0);
        state.first_visible = 0;
    } else {
        clamp_selection(state);
        ensure_selection_visible(state);
    }
    ensure_window_thumbs(state, deps);
    let t_thumbs = t0.elapsed().as_secs_f64() * 1000.0;
    push_ui(state);
    // 刷新是逻辑线程的热路径：>20ms 就要能看出是查库、缩略图还是推帧慢。
    #[cfg(windows)]
    if t0.elapsed().as_millis() >= 20 {
        crate::win_popup::write_data_log(
            "perf_click.log",
            &format!(
                "refresh total={:.1}ms merge={:.1} thumbs={:.1} push={:.1} at={}:{}",
                t0.elapsed().as_secs_f64() * 1000.0,
                t_merge,
                t_thumbs - t_merge,
                t0.elapsed().as_secs_f64() * 1000.0 - t_thumbs,
                std::panic::Location::caller().file(),
                std::panic::Location::caller().line(),
            ),
        );
    }
}

/// 输入去抖刷新：距上次全量刷新超过阈值则立即刷（首字跟手），否则挂 dirty，
/// 由 200ms pump 超时分支在输入停顿后补刷。连打/组词/粘贴长串时把 N 次重建并成 1 次。
/// 查询串被**程序**改写（清空、预置 `bw xxx`、模式切换）：撤销历史与选区一起清。
///
/// 为什么必须清：否则 `Ctrl+Z` 会把查询跳回上一个模式的串
///（比如从密码库回来按撤销，回到 `bw github`），用户看到的是「撤销撤销出了别的模式」。
fn query_programmatic(state: &mut State, new: Option<&str>) {
    state.history.reset();
    state.query_sel = false;
    match new {
        Some(s) => {
            state.query.clear();
            state.query.push_str(s);
        }
        None => state.query.clear(),
    }
}

fn refresh_input(state: &mut State, deps: &LogicDeps) {
    let now = std::time::Instant::now();
    let due = state
        .last_refresh_at
        .map(|t| now.duration_since(t).as_millis() >= INPUT_DEBOUNCE_MS)
        .unwrap_or(true);
    if due {
        refresh(state, deps, true);
    } else {
        state.query_dirty_at = Some(now);
    }
}

/// 非输入按键先把挂起的查询刷了，保证导航/粘贴看到的是最新列表。
fn flush_query_dirty(state: &mut State, deps: &LogicDeps) {
    if state.query_dirty_at.is_some() {
        refresh(state, deps, true);
    }
}

/// pump 超时分支：输入停顿超过阈值才补刷，打字中不打断。
fn flush_query_dirty_aged(state: &mut State, deps: &LogicDeps) {
    if let Some(t) = state.query_dirty_at {
        if state.visible && t.elapsed().as_millis() >= INPUT_DEBOUNCE_MS {
            refresh(state, deps, true);
        }
    }
}

/// 按类型回写剪贴板（Gate 防自采在 arm 后由 monitor 吸收）。
/// 返回 false = 条目数据缺失（图片/文件读库失败），调用方不应继续。
/// 粘贴落盘：无输入焦点的 Explorer 文件视图 / 桌面 + 文本图片内容时，
/// 按 `clipx-YYYYMMDD-HHMMSS` 落到暂存目录再走 CF_HDROP，让 Explorer 原生复制
/// （冲突框/Ctrl+Z 撤销都走系统，不用自己造对话框）。
/// 硬约束（逐条单测锁死）：
/// - 密码库行永不落盘（`vault*` Ext 直接拒收，秘密禁区）；
/// - Files 条目走原生 HDROP（保留移动/复制语义，不二次落盘）；
/// - Explorer 内文本框聚焦（重命名/地址栏/搜索框）时保持普通粘贴。
fn paste_as_files(
    item: &ListItem,
    deps: &LogicDeps,
    settings: &Settings,
    target: isize,
) -> Option<Vec<(String, Vec<u8>)>> {
    if !should_file_paste(
        settings.paste_to_file_enabled,
        matches!(item.id, ItemId::Ext(kind, _) if kind.starts_with("vault")),
        stage_kind_of(item, settings),
        is_file_manager_target(target),
        edit_focused_at(target),
    ) {
        return None;
    }
    // 内容已在判定里确认可落盘；这里只做取值（取不到即放弃，不报错）。
    let files: Vec<(String, Vec<u8>)> = match stage_kind_of(item, settings) {
        Some(StageKind::Text) => {
            let text = paste_text_of(item, deps, settings)?;
            if text.trim().is_empty() {
                return None;
            }
            vec![(unique_stage_name("txt"), text.into_bytes())]
        }
        Some(StageKind::Image) => {
            let blob = deps.store.get_image(item.meta.id)?.blob;
            if blob.is_empty() {
                return None;
            }
            vec![(unique_stage_name("png"), blob)]
        }
        None => return None,
    };
    prune_stage_dir(&crate::paste::stage_dir(), 50, 7 * 24 * 3600);
    Some(files)
}

/// 落盘内容分类（纯判定用，不碰 IO；vault 行在外层先拒）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StageKind {
    Text,
    Image,
}

fn stage_kind_of(item: &ListItem, settings: &Settings) -> Option<StageKind> {
    // 短语走设置原文（无 store 取值）。
    if let Some(idx) = phrase_idx(item.id) {
        let t = settings.phrases.get(idx)?.content.as_str();
        return if t.trim().is_empty() {
            None
        } else {
            Some(StageKind::Text)
        };
    }
    match item.meta.kind {
        EntryKind::Text | EntryKind::RichText => Some(StageKind::Text),
        EntryKind::Image => Some(StageKind::Image),
        // Files 走原生 HDROP；未知 Ext 行（vault 已在外层拒收）不落盘。
        EntryKind::Files => None,
    }
}

/// 落盘总开关（纯判定，可单测；落点语义见 `paste_as_files` 文档）。
fn should_file_paste(
    enabled: bool,
    vault_row: bool,
    stage: Option<StageKind>,
    fm_target: bool,
    edit_focused: bool,
) -> bool {
    enabled && !vault_row && stage.is_some() && fm_target && !edit_focused
}

/// 目标是否为"无输入框的文件管理器"：桌面，或资源管理器框架窗口。
/// 框内文本框聚焦另判（`edit_focused_at`），这里只看窗口归属。
#[cfg(windows)]
fn is_file_manager_target(target: isize) -> bool {
    if target == 0 {
        return false;
    }
    crate::explorer_shell::is_desktop_hwnd(target)
        || crate::explorer_shell::find_cabinet_frame(target).is_some()
}

#[cfg(target_os = "macos")]
fn is_file_manager_target(target: isize) -> bool {
    crate::mac_filejump::is_finder_pid(target)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn is_file_manager_target(_target: isize) -> bool {
    false
}

/// 目标窗的当前焦点是否落在文本框里（重命名/地址栏/搜索框等）。
/// 是则保持普通粘贴（往输入框里贴文本），不落盘。
#[cfg(windows)]
fn edit_focused_at(target: isize) -> bool {
    // 传 0 = 查前台线程：桌面无框架可查，靠前台线程 caret/焦点判。
    if crate::explorer_shell::is_desktop_hwnd(target) {
        return crate::explorer_shell::focus_is_edit_box(0);
    }
    match crate::explorer_shell::find_cabinet_frame(target) {
        Some(frame) => crate::explorer_shell::focus_is_edit_box(frame),
        None => false,
    }
}

/// mac：直接问目标 Finder 进程的焦点控件（前台此刻可能是被点过的弹窗）。
/// 未授权辅助功能时无法确认，保守按输入框处理，保持普通粘贴。
#[cfg(target_os = "macos")]
fn edit_focused_at(target: isize) -> bool {
    if !is_file_manager_target(target) {
        return false;
    }
    if !crate::mac_ax::trusted() {
        return true;
    }
    crate::mac_ax::app(target as i32)
        .and_then(|a| a.elem("AXFocusedUIElement"))
        .is_some_and(|e| crate::mac_ax::is_text_input(&e))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn edit_focused_at(_target: isize) -> bool {
    false
}

/// 短语/文本条目的全文（短语走设置原文，其余走 store；空即 None）。
fn paste_text_of(item: &ListItem, deps: &LogicDeps, settings: &Settings) -> Option<String> {
    if let Some(idx) = phrase_idx(item.id) {
        let t = settings.phrases.get(idx)?.content.clone();
        return if t.trim().is_empty() { None } else { Some(t) };
    }
    match item.meta.kind {
        EntryKind::Text | EntryKind::RichText => {
            let t = deps.store.get_text(item.meta.id)?;
            if t.trim().is_empty() {
                return None;
            }
            Some(t)
        }
        _ => None,
    }
}

/// 落盘文件名：`clipx-YYYYMMDD-HHMMSS[.txt|.png]`，同名加 `-2/-3…`。
/// 时间戳取本地时间（Windows）；非 Windows 取 UTC（行为一致，只差时区）。
fn unique_stage_name(ext: &str) -> String {
    let dir = crate::paste::stage_dir();
    let stem = format!("clipx-{}", paste_timestamp());
    let existing: std::collections::HashSet<String> = std::fs::read_dir(&dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    next_available_name(&existing, &stem, ext)
}

/// 已有文件名集合里挑不撞的（纯函数，可单测；`seq=0` 时不带后缀）。
fn next_available_name(existing: &std::collections::HashSet<String>, stem: &str, ext: &str) -> String {
    let mut cand = format!("{stem}.{ext}");
    let mut n = 2u32;
    while existing.contains(&cand) {
        cand = format!("{stem}-{n}.{ext}");
        n += 1;
    }
    cand
}

/// `YYYYMMDD-HHMMSS`（纯格式化，可单测）。
fn format_stamp(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> String {
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// 天数（unix 纪元起）→ 民用日期（Howard Hinnant days_to_civil，纯函数可单测）。
/// 只在非 Windows 构建 + 单测里用（Windows 直接拿本地 SYSTEMTIME）。
#[cfg(any(not(windows), test))]
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y } as i32, m, d)
}

/// unix 秒 → (年,月,日,时,分,秒)（UTC 基准；Windows 下调用方已换成本地分量）。
/// 只在非 Windows 构建 + 单测里用。
#[cfg(any(not(windows), test))]
fn unix_to_ymd_hms(secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let (y, mo, d) = civil_from_days((secs / 86400) as i64);
    let tod = (secs % 86400) as u32;
    (y, mo, d, tod / 3600, (tod % 3600) / 60, tod % 60)
}

#[cfg(windows)]
fn paste_timestamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    format_stamp(
        st.wYear as i32,
        st.wMonth as u32,
        st.wDay as u32,
        st.wHour as u32,
        st.wMinute as u32,
        st.wSecond as u32,
    )
}

#[cfg(target_os = "macos")]
fn paste_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = (secs as i64 + crate::mac_win::local_utc_offset_secs()).max(0) as u64;
    let (y, mo, d, h, mi, s) = unix_to_ymd_hms(local);
    format_stamp(y, mo, d, h, mi, s)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn paste_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = unix_to_ymd_hms(secs);
    format_stamp(y, mo, d, h, mi, s)
}

/// 暂存目录瘦身：只留最新的 `keep` 个，且只留 `max_age_secs` 内的（ best-effort，
/// 失败静默——落盘才是主路，清理不能挡路）。
fn prune_stage_dir(dir: &std::path::Path, keep: usize, max_age_secs: u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let entries: Vec<(String, u64)> = std::fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let m = e.metadata().ok()?;
                    let t = m
                        .modified()
                        .ok()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()?
                        .as_secs();
                    Some((e.file_name().to_string_lossy().into_owned(), t))
                })
                .collect()
        })
        .unwrap_or_default();
    for i in select_prune(&entries, keep, max_age_secs, now) {
        let _ = std::fs::remove_file(dir.join(&entries[i].0));
    }
}

/// 挑出该删的下标（纯函数，可单测）：超龄的删；剩下的按 (mtime, 文件名) 留最新的 keep 个。
fn select_prune(files: &[(String, u64)], keep: usize, max_age_secs: u64, now: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    // 新的在前（mtime 大者 + 字典序大者在前，保证确定性）。
    order.sort_by(|&a, &b| {
        files[b]
            .1
            .cmp(&files[a].1)
            .then_with(|| files[b].0.cmp(&files[a].0))
    });
    let mut drop = Vec::new();
    for (rank, &i) in order.iter().enumerate() {
        let age_ok = now.saturating_sub(files[i].1) <= max_age_secs;
        if !age_ok || rank >= keep {
            drop.push(i);
        }
    }
    drop.sort_unstable();
    drop
}

/// 回车/批量粘贴写剪贴板统一入口：先试落盘通道（Explorer 文件视图/桌面 +
/// 文本图片），不行走原 `write_entry_clipboard`。返回 (ok, 落盘文件名)，
/// 落盘非空时调用方 toast 告知（落盘是粘贴之外的副作用，不能静默）。
fn write_paste_clipboard(
    item: &ListItem,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    settings: &Settings,
    target: isize,
    for_console: bool,
) -> (bool, Vec<String>) {
    let Some(ctx) = clipboard else {
        return (false, Vec::new());
    };
    if let Some(files) = paste_as_files(item, deps, settings, target) {
        deps.gate.arm();
        return match crate::paste::write_temp_files(ctx, &files) {
            Ok(()) => {
                let names = files.into_iter().map(|(n, _)| n).collect();
                (true, names)
            }
            Err(_) => (false, Vec::new()),
        };
    }
    (
        write_entry_clipboard(item, deps, clipboard, settings, for_console),
        Vec::new(),
    )
}

fn write_entry_clipboard(
    item: &ListItem,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    settings: &Settings,
    for_console: bool,
) -> bool {
    let Some(ctx) = clipboard else { return false };
    let meta = &item.meta;
    if let Some(idx) = phrase_idx(item.id) {
        let Some(text) = settings.phrases.get(idx).map(|p| p.content.as_str()) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        deps.gate.arm();
        return paste::write_text_for_target(ctx, text, for_console).is_ok();
    }
    match meta.kind {
        EntryKind::Image => {
            let Some(img) = deps.store.get_image(meta.id) else {
                return false;
            };
            deps.gate.arm();
            paste::write_image(ctx, &img.blob).is_ok()
        }
        EntryKind::Files => {
            let Some(paths) = deps.store.get_files(meta.id) else {
                return false;
            };
            deps.gate.arm();
            paste::write_files(ctx, &paths).is_ok()
        }
        EntryKind::RichText => {
            let Some(text) = deps.store.get_text(meta.id) else {
                return false;
            };
            if for_console {
                deps.gate.arm();
                return paste::write_text_for_target(ctx, &text, true).is_ok();
            }
            // 投影 + HTML 同时写回；html 缺失时退化为纯文本
            if let Some(html) = deps.store.get_html(meta.id) {
                deps.gate.arm();
                return paste::write_rich_text(ctx, &text, &html).is_ok();
            }
            deps.gate.arm();
            paste::write_text(ctx, &text).is_ok()
        }
        EntryKind::Text => {
            let Some(text) = deps.store.get_text(meta.id) else {
                return false;
            };
            deps.gate.arm();
            paste::write_text_for_target(ctx, &text, for_console).is_ok()
        }
    }
}

fn activate_item(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    activate_item_ex(state, deps, clipboard, idx, false);
}

/// 双击/单击粘贴（用户明确的「贴这一条」手势）：**无视 batch_mode 直接粘贴**。
/// 旧实现把激活一律交给 `activate_item`，批处理模式开着时双击会变成入队——
/// 用户要粘贴却只看到「FIFO」角标（2026-12-11 现场）。入队手势只认 Alt+点击。
fn activate_item_paste(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    activate_item_ex(state, deps, clipboard, idx, true);
}

fn activate_item_ex(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
    force_paste: bool,
) {
    // vault 解锁/登录入口行 + 建议行：不进粘贴/批量通道。
    if let Some(item) = state.items.get(idx) {
        match item.id {
            ItemId::Ext("vault-suggest", n) => {
                // 建议即填充意图：直接全填序列（UIA 直填优先、回落剪贴板）。
                vault_suggest_fill(state, deps, clipboard, n);
                return;
            }
            ItemId::Ext("vault-unlock", _) => {
                open_vault_dialog(state, deps, VaultDialogMode::Unlock);
                return;
            }
            ItemId::Ext("vault-login", _) => {
                open_vault_dialog(state, deps, VaultDialogMode::Login);
                return;
            }
            ItemId::Ext("vault-hello", _) => {
                hello_unlock_flow(state, deps);
                return;
            }
            _ => {}
        }
    }
    if !force_paste && state.settings.batch_mode != "Off" {
        batch_enqueue(state, deps, clipboard, idx);
    } else {
        do_paste(state, deps, clipboard, idx);
    }
}

fn do_paste(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    if state
        .last_paste_at
        .map(|t| t.elapsed() < Duration::from_millis(350))
        .unwrap_or(false)
    {
        return;
    }
    let Some(item) = state.items.get(idx).cloned() else {
        return;
    };
    // 密码库行：走秘密填充通道（现取现贴、剪贴板事后恢复），不走通用写回。
    // fill 内已按失败原因给准确定位，这里只负责弹出来（之前是无脑通用文案）。
    if matches!(item.id, ItemId::Ext("vault", _)) {
        // 自动填充武装一次性的：无论成败本次清零（残留会让下次普通回车
        // 也跑序列，见 vault_autotype 字段注释）。
        let armed = state.vault_autotype;
        state.vault_autotype = false;
        let r = if armed {
            autotype_fill_sequence(state, deps, clipboard, item.id)
        } else {
            fill_vault_secret(state, deps, clipboard, item.id)
        };
        if let Err(msg) = r {
            notify_error(state, deps, msg);
        }
        return;
    }
    if matches!(item.id, ItemId::Ext("vault-hint", _)) {
        notify(
            state,
            deps,
            "vault 提示行不可填充：按行内说明先解锁/安装 bw",
        );
        return;
    }
    paste_list_item(state, deps, clipboard, &item);
}

/// 把指定条目写进剪贴板并模拟粘贴：普通列表回车 / 悬浮球双击共用同一套收尾
/// （短语计数、触顶、隐藏弹窗、目标权限保护、卡住修饰键自愈）。
/// 返回是否至少写剪贴板并尝试粘贴成功（失败时已给出可见提示）。
fn paste_list_item(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    item: &ListItem,
) -> bool {
    let target = {
        state.foreground_at_show
    };
    let for_console = paste::is_console_target(target);
    let (wrote, staged) =
        write_paste_clipboard(item, deps, clipboard, &state.settings, target, for_console);
    let item_id = item.id;
    if !staged.is_empty() {
        // 落盘是粘贴之外的副作用，必须可见（对齐"面向用户的动作必须落到可见反馈"）。
        notify(state, deps, crate::i18n::f1("已存为 {}，正在粘贴", staged.join("、")));
    }
    if !wrote {
        // 这里过去是静默 return：用户只看到「按了没反应」，无从判断是写剪贴板失败
        // 还是粘贴没打过去。留一条痕 + 一句可见提示。
        #[cfg(windows)]
        crate::win_popup::write_data_log(
            "paste.log",
            "单条粘贴写剪贴板失败（条目数据缺失，或剪贴板被前台应用占用）",
        );
        notify_error(state, deps, "粘贴失败：剪贴板没写进去，请再试一次");
        return false;
    }
    // 短语被选用即记一次（与库内条目的 MarkUsed 对等）。
    bump_phrase_use(state, deps, item_id);
    // 粘贴触顶（对齐 WPF TouchCopiedTime + TryUpdateCopiedAt）：快捷短语不在库中，跳过。
    touch_pasted(state, deps, item_id);

    state.last_paste_at = Some(std::time::Instant::now());
    let pinned = state.window_pinned;
    if !pinned {
        hide_popup(state);
    } else if state.settings.paste_touch_top && !matches!(item_id, ItemId::Ext(..)) {
        // 钉住不关：刷新使触顶可见，选中跟随被粘贴条目（按下次呼出 selected=0 等价）。
        refresh(state, deps, false);
        if let Some(pos) = state.items.iter().position(|m| m.id == item_id) {
            select_single(state, pos);
            ensure_selection_visible(state);
            push_ui(state);
        }
    }
    if state.settings.paste_simulate {
        // 呼出热键留下的 Alt/Ctrl 若还卡在系统侧，Ctrl+V 会变成组合键：
        // 窗口关了，内容却贴不进目标。先抬起再模拟粘贴。
        keyboard_hook::heal_stuck_modifiers();
        // hide 走 UI 线程，先让出一轮再抢回呼出时的目标窗，否则 Ctrl+V 打到空处
        std::thread::sleep(Duration::from_millis(80));
        win_popup::restore_foreground(target);
        std::thread::sleep(Duration::from_millis(30));
        // 高 IL 目标（管理员窗口）会吞掉合成键：内容已在剪贴板，
        // 不发空键，明确告诉用户手动 Ctrl+V（listary #8 第一步）。
        if crate::paste::target_blocks_synthetic_input(target) {
            notify(
                state,
                deps,
                "目标窗口权限更高：内容已在剪贴板，请在目标窗口按 Ctrl+V",
            );
            return true;
        }
        let mode = paste::paste_mode_for_target(target, &state.settings.paste_mode);
        paste::send_paste(mode);
    }
    true
}

/// 双击悬浮球直达粘贴：普通模式贴最新一条；FIFO/LIFO 贴队首并出队。
/// 双击不再由第一击呼出弹窗（浮窗侧把单击挂起等待双击窗口）；若弹窗此前已打开，
/// 这里捕获目标窗后再由 `paste_list_item` 收起弹窗粘贴（钉住状态保留）。
fn paste_from_ball(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if state
        .last_paste_at
        .map(|t| t.elapsed() < Duration::from_millis(350))
        .unwrap_or(false)
    {
        return;
    }
    let queue_mode = state.settings.batch_mode != "Off";
    let mut queued: Option<ItemId> = None;
    if queue_mode && !state.batch_queue.is_empty() {
        let mode = state.settings.batch_mode.clone();
        // 跳过队列中已经删掉的失效条目，找真正能贴的队首。
        for id in consumption_queue_ids(&mode, &state.batch_queue) {
            if item_by_id(state, deps, id).is_some() {
                queued = Some(id);
                break;
            }
        }
    }
    let item = if let Some(id) = queued {
        item_by_id(state, deps, id)
    } else {
        // 普通模式，或队列模式但队列为空：贴最新一条，双击永远有可感知的结果。
        deps.store
            .get_latest_meta()
            .map(|meta| ListItem {
                id: ItemId::Db(meta.id),
                meta,
            })
    };
    let Some(item) = item else {
        notify_error(state, deps, "没有可粘贴的内容");
        return;
    };
    if !state.visible {
        #[cfg(windows)]
        {
            state.foreground_at_show = crate::win_popup::foreground_hwnd();
        }
        #[cfg(target_os = "macos")]
        {
            let fg = crate::mac_win::paste_target_pid();
            if fg != 0 {
                state.foreground_at_show = fg;
            }
        }
    }
    // 弹窗此前若已打开：paste_list_item 会先收起再贴，避免列表与粘贴抢焦点。
    let was_queue_paste = queued.is_some();
    let pasted = paste_list_item(state, deps, clipboard, &item);
    if pasted && was_queue_paste {
        dequeue_pasted_ids(state, deps, &[item.id]);
    }
}

/// 现取秘密统一入口：daemon 优先（毫秒级，逻辑线程不冻），没有才 CLI spawn。
/// daemon 挂了走 CLI 老路（精确 VaultError 文案）；daemon 活着但锁着/没登录，
/// daemon 的英文短句直接上浮（已在 zh 覆盖常见项）。
fn vault_secret(state: &State, field: &str, id: &str) -> Result<Zeroizing<String>, String> {
    if let Some(c) = clipx_vault::serve::try_client_fast() {
        if let Ok(s) = c.get_raw(field, id) {
            return Ok(Zeroizing::new(s));
        }
    }
    let r = match field {
        "totp" => state.vault.totp(id),
        _ => state.vault.password(id),
    };
    r.map_err(|e| match &e {
        clipx_vault::VaultError::Parse(m) if m == &format!("{field} 为空") => {
            if field == "totp" {
                "该条目没有可用的验证码（TOTP）".to_string()
            } else {
                "该条目未保存密码，请先在密码库中补全".to_string()
            }
        }
        _ => e.to_string(),
    })
}

/// 密码库秘密填充（M2）：现取 → 备份剪贴板 → 写秘密 → 粘贴 → 恢复剪贴板 → 清零。
///
/// 全程秘密只在 `Zeroizing<String>` 里，函数返回即 drop；列表/预览/日志/库
/// 全程见不到秘密（`VaultItem` 类型层面就没有密码字段）。`touch` 跳过
/// （Ext 本来就不触顶），`last_paste_at` 照常打点（防双击连贴两发）。
fn fill_vault_secret(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    id: ItemId,
) -> Result<(), String> {
    let ItemId::Ext("vault", n) = id else {
        return Err("条目类型不对：这不是密码库行".into());
    };
    // 操作进行中（解锁/同步跑一半）：此时去取只会撞上"已锁定"，直接让用户等。
    // 放缓存检查前面：Done 臂会清缓存，先查缓存会误报"已过期"。
    if state.vault_busy {
        return Err("vault 操作进行中（解锁/同步中…），稍候再回车".into());
    }
    let Some(cached) = state.vault_cache.items.get(n as usize).cloned() else {
        // 搜完到回车之间缓存被清/被换（锁过期、又搜了一次）：按旧下标拿不到。
        return Err("条目已过期：重新搜一次再回车".into());
    };
    fill_vault_secret_item(state, deps, clipboard, &cached)
}

/// 秘密单填本体（`bw ` 行与建议行共用）。
fn fill_vault_secret_item(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    cached: &VaultItem,
) -> Result<(), String> {
    let Some(ctx) = clipboard else {
        return Err("剪贴板不可用：换个目标窗口再试".into());
    };
    let password = match vault_secret(state, "password", &cached.id) {
        Ok(p) => p,
        Err(e) => {
            // 锁过期等：清缓存，下次重查即显示锁定提示行。
            state.vault_cache.items.clear();
            state.vault_cache.at = None;
            return Err(crate::i18n::fill("vault 取密码失败：{e}", &[("{e}", &e.to_string())]));
        }
    };
    // 密码单填先走 SetValue 直写（不碰剪贴板；找不到框就地用焦点——
    // Alt+2 / 回车单填是显式意图，消解歧义）；都不行才走剪贴板，
    // 且先 SetFocus 到密码框——绝不在用户名框里贴密码。
    use crate::vault_inline::{FieldFill as FF2, LoginField as LF2};
    let assoc_exe = crate::win_popup::foreground_exe_base();
    match crate::vault_inline::set_single_field(LF2::Password, password.as_str()) {
        FF2::Done => {
            fill_log("single-pw", "setvalue-ok", &assoc_exe);
            drop(password);
            state.last_paste_at = Some(std::time::Instant::now());
            notify(state, deps, crate::i18n::f1("已填充 {} 的密码", &cached.name));
            if cached.has_totp {
                if let Ok(t) = vault_secret(state, "totp", &cached.id) {
                    deps.gate.arm();
                    if paste::write_text(ctx, t.as_str()).is_ok() {
                        notify(state, deps, "TOTP 已续拷（直接粘贴）");
                    }
                }
            }
            return Ok(());
        }
        FF2::Failed => {}
        FF2::Skipped => {
            fill_log("single-pw", "no-field", &assoc_exe);
            drop(password);
            return Err("没找到密码框：在密码框点一下再试".into());
        }
    }
    if !crate::vault_inline::focus_login_field(LF2::Password) {
        fill_log("single-pw", "focus-fail", &assoc_exe);
        drop(password);
        return Err(fill_failure_message(FillFailKind::NoPasswordField, false).into());
    }
    // 严格角色确认：焦点必须是密码框，否则不碰剪贴板、不粘贴。
    if !crate::vault_inline::focused_field_is_role(LF2::Password) {
        fill_log("single-pw", "role-mismatch", &assoc_exe);
        drop(password);
        return Err(fill_failure_message(FillFailKind::RoleMismatchPassword, false).into());
    }
    // 备份用户剪贴板（文本；其它格式尽力而为，恢复失败则提示）。
    let saved = ctx.get_text().ok();
    deps.gate.arm();
    if paste::write_text(ctx, password.as_str()).is_err() {
        fill_log("single-pw", "write-clipboard-fail", &assoc_exe);
        drop(password);
        let _ = restore_clipboard_text(deps, ctx, &saved);
        return Err("vault 填充失败：剪贴板没写进去".into());
    }
    drop(password);
    state.last_paste_at = Some(std::time::Instant::now());
    let target = {
        state.foreground_at_show
    };
    let pinned = state.window_pinned;
    if !pinned {
        hide_popup(state);
    }
    if state.settings.paste_simulate {
        std::thread::sleep(Duration::from_millis(80));
        win_popup::restore_foreground(target);
        std::thread::sleep(Duration::from_millis(30));
        let mode = paste::paste_mode_for_target(target, &state.settings.paste_mode);
        paste::send_paste(mode);
        // 给 Electron 类目标留出异步读剪贴板的时间，再恢复（太早恢复会粘出旧内容）。
        std::thread::sleep(Duration::from_millis(150));
    }
    let restored = restore_clipboard_text(deps, ctx, &saved);
    fill_log(
        "single-pw",
        if restored { "clipboard-ok" } else { "clipboard-restore-fail" },
        &assoc_exe,
    );
    if !restored {
        notify_error(state, deps, "vault 填充成功，但剪贴板恢复失败（请手动复制）");
    }
    // TOTP 续拷（Bitwarden 官方行为）：输完密码紧接着就是验证码，直接续进剪贴板。
    // 注意此时 Gate 仍在 600ms 窗口内，监听侧 suppressed，不会把 TOTP 记进历史。
    if cached.has_totp {
        if let Ok(t) = vault_secret(state, "totp", &cached.id) {
            deps.gate.arm();
            if paste::write_text(ctx, t.as_str()).is_ok() {
                notify(state, deps, "已填充密码，TOTP 已续拷（直接粘贴）");
            }
        }
    }
    Ok(())
}

/// Vault 热键预填（纯函数）：有该应用的关联记忆即 `bw <名>`，否则空 `bw `。
fn vault_preset_query(assoc: &std::collections::HashMap<String, String>, exe: &str) -> String {
    match assoc.get(exe) {
        Some(name) if !name.trim().is_empty() => format!("bw {}", name.trim()),
        _ => "bw ".to_string(),
    }
}

/// 快选呼出（热键/钥匙按钮共用）的预填 query：浏览器前台**留空**——
/// 全站共用一个 exe 级关联记忆必错位（在 GitHub 存过 = 任意网站都预填
/// GitHub，还会把列表收窄成错条目）；空 `bw ` 让 M0 按窗口标题匹配置顶
/// 该站条目。非浏览器照旧用关联记忆（exe 粒度对原生应用是准的）。
fn vault_show_preset(assoc: &std::collections::HashMap<String, String>, exe: &str) -> String {
    if clipx_host::quirks::is_browser_stem(exe) {
        "bw ".to_string()
    } else {
        vault_preset_query(assoc, exe)
    }
}

/// 自定义匹配词表（设置 `vault_match_words` 切分后；匹配不到任何东西时
/// 为空 vec，各调用方退化为默认口径）。
fn vault_words(state: &State) -> Vec<String> {
    clipx_vault::model::split_match_words(&state.settings.vault_match_words)
}

/// 剪贴板恢复（填充通道共用）：有原文写回，无原文清零。返回是否成功，
/// 调用方按场景提示（恢复失败不算填充失败，但必须让用户知道）。
fn restore_clipboard_text(
    deps: &LogicDeps,
    ctx: &ClipboardContext,
    saved: &Option<String>,
) -> bool {
    deps.gate.arm();
    let ok = match saved {
        Some(t) => paste::write_text(ctx, t).is_ok(),
        // 之前没有文本：清掉秘密，不留密码在剪贴板里。
        None => paste::write_text(ctx, "").is_ok(),
    };
    if !ok {
        // 恢复失败兜底：至少把秘密清掉，避免残留在系统剪贴板里。
        deps.gate.arm();
        let _ = paste::write_text(ctx, "");
    }
    ok
}

/// 填充失败原因（纯分类；提示文案统一由 [`fill_failure_message`] 给出动作）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FillFailKind {
    NoPasswordField,
    NoUsernameField,
    RoleMismatchPassword,
    RoleMismatchUsername,
}

/// 兜底提示按原因给出可执行下一步（has_username 时对分步登录页补「先下一步再试」指引）。
fn fill_failure_message(kind: FillFailKind, has_username: bool) -> &'static str {
    match kind {
        FillFailKind::NoPasswordField if has_username => {
            "没找到密码框：若是分步登录，先点下一步/回车，再按一次热键；否则在密码框点一下再回车（或 Alt+2 单填）"
        }
        FillFailKind::NoPasswordField => "没找到密码框：在密码框点一下再回车（或 Alt+2 单填）",
        FillFailKind::NoUsernameField => "没找到用户名框：在用户名框点一下再回车（或 Alt+1 单填）",
        FillFailKind::RoleMismatchPassword => {
            "已中止填充：焦点不在密码框（密码未写入，剪贴板已恢复）；请在密码框点一下再试"
        }
        FillFailKind::RoleMismatchUsername => {
            "已中止填充：焦点不在用户名框（剪贴板已恢复）；请在用户名框点一下再试"
        }
    }
}

/// 结构化日志行（纯函数，单测锁定格式）：只含分支/结果/应用名 basename；
/// 应用名做字符白名单与长度截断，防换行注入或意外拼入其它字段。
fn fill_log_line(branch: &str, result: &str, app: &str) -> String {
    let app: String = app
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(48)
        .collect();
    format!("fill branch={branch} result={result} app={app}")
}

/// 结构化填充日志：只记分支/结果/应用名（basename），绝不记用户名/密码/TOTP/host。
fn fill_log(branch: &str, result: &str, app: &str) {
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &fill_log_line(branch, result, app),
    );
}

/// Vault 自动填充序列（M1 Auto-Type）：用户名 → Tab → 密码 →（TOTP 续拷）。
///
/// 调用方保证：vault 行 + autotype 已武装（`do_paste` 分流）。用户名虽非秘密，
/// 但同样走备份恢复通道：经剪贴板会污染用户剪贴板 + 被 monitor 入库。
/// 用户名为空的条目跳过前两步，只填密码。结尾**不自动回车提交**：
/// 误提交的风险大于省一次按键（默认关，另议）。
/// 成功后记关联（exe→条目名）并落盘：下次同应用热键预填直达。
fn autotype_fill_sequence(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    id: ItemId,
) -> Result<(), String> {
    let Some(ctx) = clipboard else {
        return Err("剪贴板不可用：换个目标窗口再试".into());
    };
    let _ = ctx;
    let ItemId::Ext("vault", n) = id else {
        return Err("条目类型不对：这不是密码库行".into());
    };
    if state.vault_busy {
        return Err("vault 操作进行中（解锁/同步中…），稍候再回车".into());
    }
    let Some(cached) = state.vault_cache.items.get(n as usize).cloned() else {
        return Err("条目已过期：重新搜一次再回车".into());
    };
    autotype_fill_item(state, deps, clipboard, &cached)
}

/// 建议行（无前缀融合 D）的填充入口：直接按「填充意图」跑全填序列
/// （用户在登录页上呼出、建议即所见即所填）。与 `bw ` 行同一通道。
fn vault_suggest_fill(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    n: u64,
) {
    if state.vault_busy {
        notify_error(state, deps, "vault 操作进行中（解锁/同步中…），稍候再试");
        return;
    }
    let Some(cached) = state.vault_cache.suggest.get(n as usize).cloned() else {
        notify_error(state, deps, "建议已过期：重新呼出再回车");
        return;
    };
    if let Err(msg) = autotype_fill_item(state, deps, clipboard, &cached) {
        notify_error(state, deps, msg);
    }
}

/// 全填序列本体（`bw ` 行与建议行共用）。
fn autotype_fill_item(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    cached: &VaultItem,
) -> Result<(), String> {
    let Some(ctx) = clipboard else {
        return Err("剪贴板不可用：换个目标窗口再试".into());
    };
    if !state.settings.paste_simulate {
        // 纯复制模式：序列无意义，退回密码单填（与普通通道一致）。
        // 建议行没有 `bw ` 缓存下标——就地走秘密单填（现取现贴）。
        return fill_vault_secret_item(state, deps, clipboard, cached);
    }
    let password = match vault_secret(state, "password", &cached.id) {
        Ok(p) => p,
        Err(e) => {
            state.vault_cache.items.clear();
            state.vault_cache.at = None;
            return Err(crate::i18n::fill("vault 取密码失败：{e}", &[("{e}", &e.to_string())]));
        }
    };
    let username = cached.username.trim().to_string();
    let target = {
        state.foreground_at_show
    };
    let assoc_exe = crate::win_popup::foreground_exe_base();
    let pinned = state.window_pinned;
    if !pinned {
        hide_popup(state);
    }
    std::thread::sleep(Duration::from_millis(80));
    win_popup::restore_foreground(target);
    std::thread::sleep(Duration::from_millis(30));
    // TOTP 预取：直填路径可能把它键入验证码框（G）；无 TOTP/取失败即 None，
    // 走老口径「续拷剪贴板」。
    let totp = if cached.has_totp {
        vault_secret(state, "totp", &cached.id).ok()
    } else {
        None
    };
    // M3 直填快路（UIA SetValue 全程不碰剪贴板；标准 Edit/密码框直接生效，
    // 微信/Chromium 已实测 `ValuePattern` 可写）：按字段记账，成功的不重填。
    // 焦点在哪只决定"认哪两框"，秘密永远写进对角色的框（SetValue 不需焦点，
    // 账号框在密码框焦点下也能直写）——从密码框触发也不会把用户名怼进密码框。
    use crate::vault_inline::FieldFill;
    let rep = crate::vault_inline::try_setvalue_fill(&username, &password, totp.as_ref());
    crate::win_popup::append_debug_log(
        "vaultkey_watch.log",
        &format!(
            "fill setvalue user={:?} pw={:?} totp={}",
            rep.user, rep.pw, rep.totp
        ),
    );
    fill_log(
        "setvalue",
        &format!("user={:?} pw={:?}", rep.user, rep.pw),
        &assoc_exe,
    );
    // 多步登录页（先账号后密码）：账号直填成功后页面可能异步露出密码框，
    // 补一次重新探测（只重试一次，不循环；SetValue 不改焦点）。
    let mut rep = rep;
    if rep.user == FieldFill::Done && rep.pw != FieldFill::Done {
        std::thread::sleep(Duration::from_millis(180));
        let retry = crate::vault_inline::try_setvalue_fill("", &password, totp.as_ref());
        fill_log(
            "reprobe",
            if retry.pw == FieldFill::Done { "ok" } else { "none" },
            &assoc_exe,
        );
        if retry.pw == FieldFill::Done {
            rep.pw = FieldFill::Done;
            rep.totp = rep.totp || retry.totp;
        }
    }
    if rep.pw == FieldFill::Done
        && (rep.user == FieldFill::Done || rep.user == FieldFill::Skipped)
    {
        drop(password);
        state.last_paste_at = Some(std::time::Instant::now());
        fill_log("setvalue", "ok", &assoc_exe);
        // 给目标一点时间吃值（部分框架校验是异步的）。
        std::thread::sleep(Duration::from_millis(150));
        autotype_tail(state, deps, ctx, &cached, &assoc_exe, true, None, rep.totp);
        return Ok(());
    }
    // 变形单节点（QQ 登录 quirk）：读当前值 + 矩形跟踪协议，自带双重门
    //（登录窗标题 + 树里有账号框；聊天窗进不来）。任一字段落地即成功；
    // 门内全败直接指路 Alt+1/2——门内走剪贴板轮盘只会乱填，不走。
    // 只在直填毫无进展时跑：SetValue 已落过的字段 morph 再填一遍会叠字
    //（QQ 走专有协议，resolve 侧对它直接让路，rep 恒为 nothing）。
    if !rep.progressed() {
        let (user_ok, pw_ok) = crate::vault_inline::morph_fill(&username, &password);
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!("fill morph user={user_ok} pw={pw_ok}"),
        );
        let decision = crate::ux_status::decide_morph_fill(
            user_ok,
            pw_ok,
            crate::vault_inline::morph_applies(),
        );
        match decision {
            crate::ux_status::MorphFillDecision::Complete => {
                fill_log("morph", "ok", &assoc_exe);
                drop(password);
                state.last_paste_at = Some(std::time::Instant::now());
                std::thread::sleep(Duration::from_millis(150));
                autotype_tail(state, deps, ctx, &cached, &assoc_exe, false, None, false);
                return Ok(());
            }
            crate::ux_status::MorphFillDecision::PasswordOnly => {
                fill_log("morph", "password-only", &assoc_exe);
                drop(password);
                state.last_paste_at = Some(std::time::Instant::now());
                std::thread::sleep(Duration::from_millis(150));
                autotype_tail(
                    state,
                    deps,
                    ctx,
                    &cached,
                    &assoc_exe,
                    false,
                    crate::ux_status::morph_fill_message(decision, &cached.name),
                    false,
                );
                return Ok(());
            }
            crate::ux_status::MorphFillDecision::UsernameOnlyStop => {
                // 半填：不走剪贴板回落，避免密码贴进未知焦点。
                fill_log("morph", "username-only-stop", &assoc_exe);
                remember_assoc(state, deps, &cached.name, &assoc_exe);
                drop(password);
                return Err(crate::ux_status::morph_fill_message(decision, &cached.name)
                    .expect("UsernameOnlyStop 必有提示"));
            }
            crate::ux_status::MorphFillDecision::UnrecognizedStop => {
                fill_log("morph", "unrecognized-stop", &assoc_exe);
                drop(password);
                return Err(crate::ux_status::morph_fill_message(decision, &cached.name)
                    .expect("UnrecognizedStop 必有提示"));
            }
            crate::ux_status::MorphFillDecision::Fallthrough => {}
        }
    }
    // 受约束回落（剪贴板/逐字）：只重填 Failed 的字段，每个字段先 SetFocus
    // 到对角色的框再写——焦点在密码框也不会把用户名怼进去（旧盲打序列
    // "用户名→Tab→密码"的病根：Tab 落点全靠猜）。Done 的字段不动；
    // 密码字段未 Done 即继续（Skipped 可能是多步登录页暂未露出密码框）。
    // 逐字模式（RDP/禁粘贴框/剪贴板被劫持）同样走聚焦路由，只是不经剪贴板。
    use crate::vault_inline::{FieldFill as FF, LoginField};
    let type_mode = state.settings.vault_type_mode;
    let need_user = rep.user == FF::Failed;
    let mut pw_pending = rep.pw != FF::Done;
    let saved = ctx.get_text().ok();
    let mut used_clipboard = false;
    let mode = paste::paste_mode_for_target(target, &state.settings.paste_mode);
    let mut user_filled = rep.user == FF::Done;
    if need_user {
        if !crate::vault_inline::focus_login_field(LoginField::Username) {
            fill_log("fallback", "focus-user-fail", &assoc_exe);
            drop(password);
            return Err(fill_failure_message(FillFailKind::NoUsernameField, false).into());
        }
        // 严格角色确认：焦点必须确在非密码文本框，否则绝不打字/粘贴。
        if !crate::vault_inline::focused_field_is_role(LoginField::Username) {
            fill_log("fallback", "role-user-mismatch", &assoc_exe);
            drop(password);
            return Err(fill_failure_message(FillFailKind::RoleMismatchUsername, false).into());
        }
        if type_mode {
            paste::send_unicode_text(username.trim());
        } else {
            deps.gate.arm();
            used_clipboard = true;
            if paste::write_text(ctx, &username).is_err() {
                fill_log("fallback", "write-clipboard-user-fail", &assoc_exe);
                drop(password);
                let _ = restore_clipboard_text(deps, ctx, &saved);
                return Err("自动填充失败：用户名没写进剪贴板".into());
            }
            paste::send_paste(mode);
        }
        user_filled = true;
        std::thread::sleep(Duration::from_millis(150));
    }
    // 多步登录页（先账号后密码）：账号已落地后补一次重新探测（只一次），
    // 若密码框此时才露出，直接 SetValue 落密码，不再走焦点/剪贴板。
    if pw_pending && user_filled {
        let retry = crate::vault_inline::try_setvalue_fill("", &password, totp.as_ref());
        fill_log(
            "reprobe-after-user",
            if retry.pw == FieldFill::Done { "ok" } else { "none" },
            &assoc_exe,
        );
        if retry.pw == FieldFill::Done {
            rep.pw = FieldFill::Done;
            rep.totp = rep.totp || retry.totp;
            pw_pending = false;
            drop(password);
            state.last_paste_at = Some(std::time::Instant::now());
            if used_clipboard && !restore_clipboard_text(deps, ctx, &saved) {
                notify_error(state, deps, "自动填充成功，但剪贴板恢复失败（请手动复制）");
            }
            std::thread::sleep(Duration::from_millis(150));
            autotype_tail(state, deps, ctx, &cached, &assoc_exe, false, None, rep.totp);
            return Ok(());
        }
    }
    if pw_pending {
        if !crate::vault_inline::focus_login_field(LoginField::Password) {
            fill_log("fallback", "focus-pw-fail", &assoc_exe);
            drop(password);
            if used_clipboard {
                let _ = restore_clipboard_text(deps, ctx, &saved);
            }
            return Err(fill_failure_message(FillFailKind::NoPasswordField, user_filled).into());
        }
        // 严格角色确认：密码只允许进入密码框；不满足立即中断（不碰剪贴板）。
        if !crate::vault_inline::focused_field_is_role(LoginField::Password) {
            fill_log("fallback", "role-pw-mismatch", &assoc_exe);
            drop(password);
            if used_clipboard {
                let _ = restore_clipboard_text(deps, ctx, &saved);
            }
            return Err(fill_failure_message(FillFailKind::RoleMismatchPassword, user_filled).into());
        }
        if type_mode {
            paste::send_unicode_text(password.as_str());
        } else {
            deps.gate.arm();
            used_clipboard = true;
            if paste::write_text(ctx, password.as_str()).is_err() {
                fill_log("fallback", "write-clipboard-pw-fail", &assoc_exe);
                drop(password);
                let _ = restore_clipboard_text(deps, ctx, &saved);
                return Err("自动填充失败：密码没写进剪贴板".into());
            }
            paste::send_paste(mode);
        }
        // 给 Electron 类目标留出异步读剪贴板的时间，再恢复（太早恢复会粘出旧内容）。
        std::thread::sleep(Duration::from_millis(150));
    }
    drop(password);
    // 剪贴板恢复一次（备份在写入之前，恢复点在所有字段之后）。
    state.last_paste_at = Some(std::time::Instant::now());
    fill_log(
        "fallback",
        if type_mode { "typed" } else { "clipboard" },
        &assoc_exe,
    );
    if used_clipboard && !restore_clipboard_text(deps, ctx, &saved) {
        notify_error(state, deps, "自动填充成功，但剪贴板恢复失败（请手动复制）");
    }
    autotype_tail(state, deps, ctx, &cached, &assoc_exe, false, None, rep.totp);
    Ok(())
}

/// 序列收尾（填充路共用）：TOTP 续拷 + 成功提示 + 关联记忆落盘。
/// `direct` 为 true 时提示注明"未经过剪贴板"（SetValue 直填路）；
/// `done_override` 非空时直接用它（morph 部分成功等需要精确措辞的场景）。
#[allow(clippy::too_many_arguments)]
fn autotype_tail(
    state: &mut State,
    deps: &LogicDeps,
    ctx: &ClipboardContext,
    cached: &VaultItem,
    assoc_exe: &str,
    direct: bool,
    done_override: Option<String>,
    totp_done: bool,
) {
    // TOTP 续拷（与单填通道同语义：Gate 窗口内不进历史）。
    // `totp_done`：验证码已由直填键入到目标框（G 路径），不再续拷剪贴板——
    // 已进表单的码再进剪贴板是双份暴露面。
    let done_word = done_override.unwrap_or_else(|| {
        if direct {
            crate::i18n::f1("已为 {} 直填（未经过剪贴板）", &cached.name)
        } else {
            crate::i18n::f1("已为 {} 自动填充", &cached.name)
        }
    });
    if cached.has_totp && !totp_done {
        if let Ok(t) = vault_secret(state, "totp", &cached.id) {
            deps.gate.arm();
            if paste::write_text(ctx, t.as_str()).is_ok() {
                notify(state, deps, crate::i18n::tf("{done_word}，TOTP 已续拷（直接粘贴）").replace("{done_word}", &done_word.to_string()));
            } else {
                notify(state, deps, done_word);
            }
        } else {
            notify(state, deps, done_word);
        }
    } else if totp_done {
        notify(state, deps, crate::i18n::tf("{done_word}，TOTP 已直接键入目标框").replace("{done_word}", &done_word.to_string()));
    } else {
        notify(state, deps, done_word);
    }
    // 关联记忆：下次同应用热键预填直达（落盘失败不报错，下次重记）。
    remember_assoc(state, deps, &cached.name, assoc_exe);
}

/// 关联记忆：exe→条目名落盘（热键预填直达用；失败静默，下次重记）。
fn remember_assoc(state: &mut State, deps: &LogicDeps, name: &str, exe: &str) {
    if exe.is_empty() {
        return;
    }
    state
        .settings
        .vault_assoc
        .insert(exe.to_string(), name.to_string());
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
}

/// 剪贴板延时清除（秘密复制/TOTP 共用）：N 秒后仍是我们的值才清零，
/// 用户中途复制了别的不动。秘密进线程即 move，线程结束即 drop 清零。
fn spawn_clipboard_clear(gate: ClipboardGate, secret: Zeroizing<String>, secs: u64) {
    std::thread::Builder::new()
        .name("clipx-vault-clear".into())
        .spawn(move || {
            use clipboard_rs::ClipboardContext;
            std::thread::sleep(Duration::from_secs(secs));
            let Ok(ctx2) = ClipboardContext::new() else {
                return;
            };
            // 仍是我们的值才清： Constant-time 比较防时序侧信道（偏执但便宜）。
            let same = ctx2
                .get_text()
                .map(|cur| {
                    let a = cur.as_bytes();
                    let b = secret.as_bytes();
                    a.len() == b.len()
                        && a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
                })
                .unwrap_or(false);
            if same {
                gate.arm();
                let _ = paste::write_text(&ctx2, "");
                let _ = secret;
            }
        })
        .ok();
}

/// 密码库复制（菜单 Copy）：写密码 + 15 秒后自动清除（剪贴板仍是该值才清，
/// 用户中途复制了别的不动）。秘密进线程即 move，线程结束即 drop 清零。
fn copy_vault_password(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    id: ItemId,
) {
    let Some(ctx) = clipboard else { return };
    let ItemId::Ext("vault", n) = id else { return };
    let Some(cached) = state.vault_cache.items.get(n as usize).cloned() else {
        return;
    };
    let password = match vault_secret(state, "password", &cached.id) {
        Ok(p) => p,
        Err(e) => {
            notify_error(state, deps, crate::i18n::fill("vault 取密码失败：{e}", &[("{e}", &e.to_string())]));
            return;
        }
    };
    deps.gate.arm();
    if paste::write_text(ctx, password.as_str()).is_err() {
        notify_error(state, deps, "复制失败：剪贴板没写进去");
        return;
    }
    hide_popup(state);
    notify(state, deps, "密码已复制，15 秒后自动清除");
    spawn_clipboard_clear(deps.gate.clone(), password, 15);
}

/// Vault 分字段填充（Alt+1/2/3）：1=用户名单填 2=密码单填（同回车通道）
/// 3=TOTP 写剪贴板 + 15 秒自动清除。调用方保证选中行为 vault 条目行。
/// 用户名单填同样走备份恢复通道：经剪贴板会污染用户剪贴板 + 被 monitor 入库。
fn vault_fill_field(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
    field: u8,
) {
    let Some(item) = state.items.get(idx) else {
        return;
    };
    let ItemId::Ext("vault", n) = item.id else {
        return;
    };
    if state.vault_busy {
        notify_error(state, deps, "vault 操作进行中（解锁/同步中…），稍候再试");
        return;
    }
    let Some(cached) = state.vault_cache.items.get(n as usize).cloned() else {
        notify_error(state, deps, "条目已过期：重新搜一次再试");
        return;
    };
    let Some(ctx) = clipboard else {
        notify_error(state, deps, "剪贴板不可用：换个目标窗口再试");
        return;
    };
    match field {
        // 密码单填 = 回车通道（含 TOTP 续拷；武装位不动——分字段不算一次序列）。
        2 => {
            if let Err(msg) = fill_vault_secret(state, deps, clipboard, item.id) {
                notify_error(state, deps, msg);
            }
        }
        1 => {
            let username = cached.username.trim().to_string();
            if username.is_empty() {
                notify_error(state, deps, "该条目没有用户名（只填密码用 Alt+2）");
                return;
            }
            // 单字段直写优先（SetValue，不碰剪贴板）：找不到框就地用焦点
            // （Alt+1 是显式意图，消解歧义）；都不行才走剪贴板，且先 SetFocus
            // 到用户名框——绝不在密码框里贴用户名。
            use crate::vault_inline::{FieldFill as FF1, LoginField as LF1};
            match crate::vault_inline::set_single_field(LF1::Username, &username) {
                FF1::Done => {
                    state.last_paste_at = Some(std::time::Instant::now());
                    notify(state, deps, crate::i18n::f1("已填充 {} 的用户名", &cached.name));
                    return;
                }
                FF1::Failed => {}
                FF1::Skipped => {
                    notify_error(
                        state,
                        deps,
                        "没找到用户名框：在用户名框点一下再按 Alt+1",
                    );
                    return;
                }
            }
            if !crate::vault_inline::focus_login_field(LF1::Username) {
                notify_error(
                    state,
                    deps,
                    "没找到用户名框：在用户名框点一下再按 Alt+1",
                );
                return;
            }
            // 严格角色确认：用户名绝不进密码框。
            if !crate::vault_inline::focused_field_is_role(LF1::Username) {
                fill_log("alt1-user", "role-mismatch", &crate::win_popup::foreground_exe_base());
                notify_error(state, deps, fill_failure_message(FillFailKind::RoleMismatchUsername, false));
                return;
            }
            // 逐字模式：直打用户名，不碰剪贴板（焦点已在用户名框）。
            if state.settings.vault_type_mode {
                let target = {
                    state.foreground_at_show
                };
                let pinned = state.window_pinned;
                if !pinned {
                    hide_popup(state);
                }
                std::thread::sleep(Duration::from_millis(80));
                win_popup::restore_foreground(target);
                std::thread::sleep(Duration::from_millis(30));
                if !crate::vault_inline::focused_field_is_role(LF1::Username) {
                    notify_error(state, deps, fill_failure_message(FillFailKind::RoleMismatchUsername, false));
                    return;
                }
                state.last_paste_at = Some(std::time::Instant::now());
                paste::send_unicode_text(&username);
                notify(state, deps, crate::i18n::f1("已逐字填充 {} 的用户名", &cached.name));
                return;
            }
            let saved = ctx.get_text().ok();
            let target = {
                state.foreground_at_show
            };
            let pinned = state.window_pinned;
            if !pinned {
                hide_popup(state);
            }
            if !state.settings.paste_simulate {
                notify_error(state, deps, "当前是纯复制模式：用户名没有可粘的目标");
                return;
            }
            state.last_paste_at = Some(std::time::Instant::now());
            std::thread::sleep(Duration::from_millis(80));
            win_popup::restore_foreground(target);
            std::thread::sleep(Duration::from_millis(30));
            // 藏窗/还原前台后再确认一次角色，避免焦点漂移后贴错框。
            if !crate::vault_inline::focused_field_is_role(LF1::Username) {
                fill_log("alt1-user", "role-mismatch-after-restore", &crate::win_popup::foreground_exe_base());
                notify_error(state, deps, fill_failure_message(FillFailKind::RoleMismatchUsername, false));
                return;
            }
            deps.gate.arm();
            if paste::write_text(ctx, &username).is_err() {
                restore_clipboard_text(deps, ctx, &saved);
                notify_error(state, deps, "填充失败：用户名没写进剪贴板");
                return;
            }
            paste::send_paste(paste::paste_mode_for_target(target, &state.settings.paste_mode));
            std::thread::sleep(Duration::from_millis(150));
            if !restore_clipboard_text(deps, ctx, &saved) {
                notify_error(state, deps, "用户名已填充，但剪贴板恢复失败（请手动复制）");
                return;
            }
            notify(state, deps, crate::i18n::f1("已填充 {} 的用户名", &cached.name));
        }
        3 => {
            if !cached.has_totp {
                notify_error(state, deps, "该条目没有 TOTP");
                return;
            }
            match vault_secret(state, "totp", &cached.id) {
                Ok(t) => {
                    deps.gate.arm();
                    if paste::write_text(ctx, t.as_str()).is_err() {
                        notify_error(state, deps, "复制失败：剪贴板没写进去");
                        return;
                    }
                    let pinned = state.window_pinned;
                    if !pinned {
                        hide_popup(state);
                    }
                    notify(state, deps, "TOTP 已复制，15 秒后自动清除（直接粘贴）");
                    spawn_clipboard_clear(deps.gate.clone(), t, 15);
                }
                Err(e) => notify_error(state, deps, crate::i18n::fill("vault 取 TOTP 失败：{e}", &[("{e}", &e.to_string())])),
            }
        }
        _ => {}
    }
}

/// 批次模式三态循环：普通 → LIFO → FIFO → 普通。
///
/// **注意方向**：WPF 老版就是这个顺序（先 LIFO 后 FIFO），改它等于改用户肌肉记忆。
/// 想把 FIFO 排前面，那是「默认值」的问题，不是循环顺序的问题。
fn next_batch_mode(mode: &str) -> &'static str {
    match mode {
        "Off" => "Lifo",
        "Lifo" => "Fifo",
        _ => "Off",
    }
}

/// 入队：先摘掉同 id 的旧位置（重复入队 = 移到队尾），然后**永远 append**。
///
/// FIFO / LIFO 只在「消费端」体现：FIFO 从队首取，LIFO 从队尾取。
/// 以前 LIFO 用头插，导致队列顺序与点击顺序相反，再叠加列表重排就完全对不上；
/// 现在队列只表示「加入顺序」，语义唯一。
fn push_batch_queue(queue: &mut Vec<ItemId>, _mode: &str, id: ItemId) {
    queue.retain(|qid| *qid != id);
    queue.push(id);
}

/// 下一条要粘贴的条目：FIFO 取队首，LIFO 取队尾。
fn queue_next(mode: &str, queue: &[ItemId]) -> Option<ItemId> {
    if mode == "Lifo" {
        queue.last().copied()
    } else {
        queue.first().copied()
    }
}

/// 按模式从队列取出下一条（会真正移除）。
fn queue_pop(queue: &mut Vec<ItemId>, mode: &str) -> Option<ItemId> {
    if queue.is_empty() {
        return None;
    }
    if mode == "Lifo" {
        queue.pop()
    } else {
        Some(queue.remove(0))
    }
}

/// `--batch-demo` 的模式名归一化（脏值退化为普通，与 CLI 契约一致）。
fn demo_mode_name(which: &str) -> &'static str {
    match which {
        "fifo" => "Fifo",
        "lifo" => "Lifo",
        _ => "Off",
    }
}

/// `--batch-demo` 的队列构造：把列表前 3 条按真实入队语义灌进去。
///
/// 关键是**按列表正序依次入队**，让 `push_batch_queue` 自己决定位置——
/// FIFO 尾插 → 队首 = 列表第 1 条；LIFO 头插 → 队首 = 列表第 3 条。
/// 别手动倒序：LIFO 的倒序入队会被头插再翻一次，等于没倒。
fn demo_queue_for(mode: &str, items: &[ListItem]) -> Vec<ItemId> {
    if mode == "Off" {
        return Vec::new();
    }
    let n = items.len().min(DEMO_QUEUE_LEN);
    let mut q = Vec::with_capacity(n);
    for m in &items[..n] {
        push_batch_queue(&mut q, mode, m.id);
    }
    q
}

/// `--batch-demo` 灌进队列的条数。
const DEMO_QUEUE_LEN: usize = 3;

fn cycle_batch_mode(state: &mut State, deps: &LogicDeps) {
    let before = state.settings.batch_mode.clone();
    state.settings.batch_mode = next_batch_mode(&state.settings.batch_mode).to_string();
    // 循环切换模式 = 放弃钉住。
    state.settings.batch_pinned = false;
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "mode_debug.log",
        &format!("batch-cycle {before} -> {}", state.settings.batch_mode),
    );
    if state.settings.batch_mode == "Off" {
        state.batch_queue.clear();
    }
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    // 列表 hover/selected 跟着模式主色走（WPF ApplyBatchModeChromeResources）。
    crate::settings_win::set_last_mode(&state.settings.batch_mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    if state.visible {
        push_ui(state);
    }
    queue_hud_sync(state);
}

/// 把当前队列下一口（FIFO 队首 / LIFO 队尾）预写回系统剪贴板。
/// 隐藏态原生 Ctrl+V 会先读取系统剪贴板、KeyUp 的 BatchAdvance 才轮到下一条，
/// 所以队列下一口变化后必须马上同步剪贴板，否则第一口会贴到旧剪贴板内容。
fn stage_batch_head(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    head: ItemId,
    reason: &str,
) {
    if !batch_head_still(state, head) {
        return;
    }
    let Some(item) = item_by_id(state, deps, head) else {
        return;
    };
    let mode = state.settings.batch_mode.clone();
    let target = crate::win_popup::foreground_hwnd();
    let (ok, staged) = write_paste_clipboard(
        &item,
        deps,
        clipboard,
        &state.settings,
        target,
        false,
    );
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "batch_paste.log",
        &format!(
            "stage-head reason={reason} mode={mode} head={head:?} queued={} ok={ok}",
            state.batch_queue.len()
        ),
    );
    if !staged.is_empty() {
        notify(state, deps, crate::i18n::f1("已存为 {}，正在粘贴", staged.join("、")));
    }
}

fn batch_enqueue(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    let Some(item) = state.items.get(idx).cloned() else {
        return;
    };
    let id = item.id;
    // 对齐 WPF SchedulePushBatchQueueHeadIfChanged：记下队首，队首不变不写剪贴板。
    let mode = state.settings.batch_mode.clone();
    let head_before = queue_next(&mode, &state.batch_queue);
    push_batch_queue(&mut state.batch_queue, &mode, id);
    let head_after = queue_next(&mode, &state.batch_queue);
    if head_after != head_before {
        if let Some(head) = head_after {
            stage_batch_head(state, deps, clipboard, head, "manual-enqueue");
        }
    }
    sync_batch_watch(state);
    // 入队即刷新：队列置顶重排 + 角标（对齐 WPF ReorderAllItemsQueueFirst），选中跟随入队条目。
    refresh(state, deps, false);
    if let Some(pos) = state.items.iter().position(|m| m.id == id) {
        select_single(state, pos);
        ensure_selection_visible(state);
        push_ui(state);
    }
    queue_hud_sync(state);
}

/// Ctrl+Shift+V：把队列按消费顺序交给通用多选粘贴链路；成功写入/发送后这些条目出队。
fn paste_queue_all(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if state.batch_queue.is_empty() {
        notify(state, deps, "队列是空的：Alt+点击 先加几条");
        return;
    }
    // 隐藏态全局触发时，foreground_at_show 可能还是上一次弹窗的目标；
    // LL 钩子不会激活 clipx 窗口，此时当前前台就是粘贴目标。
    if !state.visible {
        #[cfg(windows)]
        {
            state.foreground_at_show = crate::win_popup::foreground_hwnd();
        }
        #[cfg(target_os = "macos")]
        {
            let fg = crate::win_popup::foreground_hwnd();
            if fg != 0 {
                state.foreground_at_show = fg;
            }
        }
    }
    let mode = state.settings.batch_mode.clone();
    let ordered_ids = consumption_queue_ids(&mode, &state.batch_queue);
    let entries = entries_by_ids(state, deps, &ordered_ids);
    if entries.is_empty() {
        notify(state, deps, "队列条目暂时无法读取，请重试");
        return;
    }
    let count = entries.len();
    let pasted_ids: Vec<ItemId> = entries.iter().map(|(id, _)| *id).collect();
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "batch_paste.log",
        &format!(
            "manual-all start mode={mode} queued={} resolved={count} visible={} target={}",
            state.batch_queue.len(),
            state.visible,
            state.foreground_at_show
        ),
    );
    if paste_ordered(state, deps, clipboard, &entries, count > 1) {
        dequeue_pasted_ids(state, deps, &pasted_ids);
        notify(state, deps, crate::i18n::tf("已按顺序粘贴并出队 {count} 条").replace("{count}", &count.to_string()));
    } else {
        #[cfg(windows)]
        crate::win_popup::write_data_log(
            "batch_paste.log",
            &format!("manual-all failed mode={mode} count={count}，队列保留"),
        );
        notify_error(state, deps, "批量粘贴失败，队列已保留");
    }
}

fn batch_advance(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if state.settings.batch_mode == "Off" || state.batch_queue.is_empty() {
        return;
    }
    let mode = state.settings.batch_mode.clone();
    let Some(done) = queue_pop(&mut state.batch_queue, &mode) else {
        return;
    };
    touch_pasted(state, deps, done);
    // 面板隐藏时 refresh 不跑，队列可能含已删条目：先剪掉失效的「下一条」。
    while let Some(next) = queue_next(&mode, &state.batch_queue) {
        if item_by_id(state, deps, next).is_none() {
            queue_pop(&mut state.batch_queue, &mode);
        } else {
            break;
        }
    }
    if state.batch_queue.is_empty() {
        if state.settings.batch_auto_off_when_empty && !state.settings.batch_pinned {
            state.settings.batch_mode = "Off".to_string();
            let _ = crate::settings::save(&deps.settings_path, &state.settings);
        }
        sync_batch_watch(state);
        refresh_tray(state, deps);
        if state.visible {
            refresh(state, deps, false);
        }
        // 队列空了（或自动回 Off）：HUD 立即消失。
        queue_hud_sync(state);
        return;
    }
    let Some(head) = queue_next(&mode, &state.batch_queue) else {
        queue_hud_sync(state);
        return;
    };
    let mut wrote = false;
    if batch_head_still(state, head) {
        if let Some(item) = item_by_id(state, deps, head) {
            // 推进发生在目标应用里（弹窗已隐藏）：前台即粘贴目标。
            let target = crate::win_popup::foreground_hwnd();
            let (ok, staged) =
                write_paste_clipboard(&item, deps, clipboard, &state.settings, target, false);
            wrote = ok;
            if ok {
                // 短语推进成功即记一次（与单条粘贴对等）。
                bump_phrase_use(state, deps, head);
            }
            if !staged.is_empty() {
                notify(state, deps, crate::i18n::f1("已存为 {}，正在粘贴", staged.join("、")));
            }
        }
    }
    if !wrote {
        // 对齐 WPF PasteBatchQueueHeadAsync 失败恢复：下一队首写失败则把刚出队项插回队首。
        if mode == "Lifo" {
            state.batch_queue.push(done);
        } else {
            state.batch_queue.insert(0, done);
        }
        // 静默回滚是「批量粘贴时好时坏」最难查的地方：用户以为功能坏了，日志里却什么都没有。
        // 留痕（下次再有人报这个问题，先看 Data/batch_paste.log）。
        #[cfg(windows)]
        crate::win_popup::write_data_log(
            "batch_paste.log",
            &format!("批量推进：写队首 id={head:?} 到剪贴板失败，已回滚队列"),
        );
        sync_batch_watch(state);
        if state.visible {
            refresh(state, deps, false);
        }
        queue_hud_sync(state);
        return;
    }
    sync_batch_watch(state);
    if state.visible {
        refresh(state, deps, false);
    }
    queue_hud_sync(state);
}

/// 对齐 WPF `BatchQueueHeadStillThisEntry`：写队首前校验模式仍在、队列非空、队首仍是预期条目，
/// 避免写回盖住用户刚复制的内容。
fn batch_head_still(state: &State, expect: ItemId) -> bool {
    batch_head_ok(&state.settings.batch_mode, &state.batch_queue, expect)
}

/// `batch_head_still` 的纯核心（可单测）。
fn batch_head_ok(mode: &str, queue: &[ItemId], expect: ItemId) -> bool {
    mode != "Off" && queue_next(mode, queue) == Some(expect)
}

/// 旧的「队列置顶重排」：已停用（列表位置保持稳定），仅保留给单测。
#[allow(dead_code)]
fn reorder_queue_first(state: &State, out: &mut Vec<ListItem>) {
    let filtered = !state.query.trim().is_empty()
        || state.filter.is_some()
        || state.source_filter.is_some()
        || state.phrase_only;
    reorder_queue_first_by(&state.settings.batch_mode, &state.batch_queue, filtered, out);
}

/// 队列增减后的重绘：**不改列表顺序**，只让角标/选中跟上。
///
/// 两点约束：
/// 1. 入队/出队只改「哪些行在队列里」，列表顺序必须保持原样（用户明确要求：
///    「不要改变列表的顺序，只是加角标」）。所以这里**不做**任何 reorder。
/// 2. 不重跑 `merge_list_items`：那是完整一次查库（本机 7000 条 / 115MB 库实测
///    40ms 上下，首次尤其冷）。角标/队列序号/选中都在推帧时从 `batch_queue` /
///    `sel_set` 现算，点一下只要重推一帧。
fn push_after_queue_change(state: &mut State, focus: Option<ItemId>) {
    // 去重/触顶可能删掉旧 id：队列里的失效项对齐 WPF Deduplicate* 出队。
    // 分页窗口里未加载槽位不是删除证据，不能按当前已加载 items 清掉深页队列。
    let paged = state.browse.active;
    state.batch_queue.retain(|id| {
        matches!(id, ItemId::Ext(..))
            || paged
            || state.items.iter().any(|m| m.id == *id)
    });
    // 选中跟到这次点击的条目（顺序没动，按 id 找与旧下标等价，但更稳）。
    match focus.and_then(|id| state.items.iter().position(|m| m.id == id)) {
        Some(pos) => {
            select_single(state, pos);
            ensure_selection_visible(state);
        }
        None => {
            clamp_selection(state);
            ensure_selection_visible(state);
        }
    }
    push_ui(state);
}

/// 队列 HUD 的唯一写入点：算槽位/内容，变了才推帧。
///
/// 可见性见 `queue_hud::should_show`：弹窗可见 / 队列空 / 模式 Off 都不显示；
/// 行内补全**不再互斥** —— 卡片显示时贴到它左侧、上下居中。
/// 处理一次文本输入活动：把最近左键落点记成通用输入会话锚点。
#[cfg(any(windows, target_os = "macos"))]
fn note_text_activity(state: &mut State) {
    let now = std::time::Instant::now();
    let Some((fg, click_x, click_y, click_at)) = crate::win_popup::last_click_in_foreground() else {
        state.text_session = None;
        state.selection_session = None;
        queue_hud_sync(state);
        return;
    };
    // 进入打字输入会话后选区上下文结束（两者锚点互斥，真插入点/caret 优先）。
    state.selection_session = None;
    state.text_session = Some(TextInputSession {
        fg,
        click_x,
        click_y,
        click_at,
        last_activity: now,
    });
    // 注意：这里绝不触发 TSF 注入/GetTextExt —— 打字期对原生宿主做 TSF 测量
    // 会搅坏输入法/光标；TSF 只允许在主弹窗链路（用户明确呼出时）使用。
    queue_hud_sync(state);
}

/// 当前输入会话仍有效则返回通用锚点（最近点击点 + 8，与既有 caret 语义一致）。
/// 同一前台窗、未发生新点击、未超时才可以继续用。
#[cfg(any(windows, target_os = "macos"))]
fn session_anchor_from(
    sess: Option<TextInputSession>,
    now: std::time::Instant,
    cur_fg: isize,
    cur_own: bool,
    click: Option<(isize, i32, i32, std::time::Instant)>,
) -> Option<(i32, i32)> {
    let sess = sess?;
    if now.saturating_duration_since(sess.last_activity) > TEXT_SESSION_IDLE {
        return None;
    }
    if cur_fg == 0 || cur_own || cur_fg != sess.fg {
        return None;
    }
    let (click_fg, cx, cy, click_at) = click?;
    if click_fg != sess.fg
        || cx != sess.click_x
        || cy != sess.click_y
        || click_at != sess.click_at
    {
        return None;
    }
    Some((sess.click_x, sess.click_y + 8))
}

#[cfg(any(windows, target_os = "macos"))]
fn live_text_session_anchor(state: &mut State) -> Option<(i32, i32)> {
    let now = std::time::Instant::now();
    let cur_fg = crate::win_popup::foreground_hwnd();
    let cur_own = crate::win_popup::window_is_own_process(cur_fg);
    let click = crate::win_popup::last_click_in_foreground();
    let anchor = session_anchor_from(state.text_session, now, cur_fg, cur_own, click);
    if let Some((sx, sy)) = anchor {
        // 微信/企业微信主聊天窗是自绘输入框：只有点击落在输入框区域内才认会话，
        // 点消息区/侧栏后打字不能让 HUD 钉在无光标位置。
        if !crate::win_popup::session_click_in_estimated_input(sx, sy - 8) {
            return None;
        }
        return Some((sx, sy));
    }
    state.text_session = None;
    None
}

/// 只读选区会话仍有效则返回 HUD 锚点（选区收笔点 + 8，与点击会话同口径）。
/// 同一前台窗、之后没再点过别处（`LAST_CLICK` 仍是该选区收笔）、未超时才有效。
#[cfg(any(windows, target_os = "macos"))]
fn selection_anchor_from(
    sess: Option<SelectionHudSession>,
    now: std::time::Instant,
    cur_fg: isize,
    cur_own: bool,
    click: Option<(isize, i32, i32, std::time::Instant)>,
) -> Option<(i32, i32)> {
    let sess = sess?;
    if now.saturating_duration_since(sess.at) > SELECTION_HUD_IDLE {
        return None;
    }
    if cur_fg == 0 || cur_own || cur_fg != sess.fg {
        return None;
    }
    let (click_fg, cx, cy, click_at) = click?;
    if click_fg != sess.fg || cx != sess.x || cy != sess.y || click_at != sess.click_at {
        return None;
    }
    Some((sess.x, sess.y + 8))
}

#[cfg(any(windows, target_os = "macos"))]
fn live_selection_anchor(state: &mut State) -> Option<(i32, i32)> {
    if crate::win_popup::is_shell_foreground() {
        return None;
    }
    let now = std::time::Instant::now();
    let cur_fg = crate::win_popup::foreground_hwnd();
    let cur_own = crate::win_popup::window_is_own_process(cur_fg);
    let click = crate::mouse_hook::last_click_stamp();
    let anchor = selection_anchor_from(state.selection_session, now, cur_fg, cur_own, click);
    if anchor.is_none() {
        state.selection_session = None;
    }
    anchor
}

/// 只读/无插入点场景：剪贴板新增文本（Ctrl+C）且刚有鼠标选区手势（拖选/双击选词），
/// 记一段选区会话供队列 HUD 跟随选区收笔点。
#[cfg(any(windows, target_os = "macos"))]
fn note_selection_copy(state: &mut State, deps: &LogicDeps) {
    // 只认文本类剪贴板变更（富文本也带纯文本投影；图片/文件不算选区文字）。
    let Some(latest) = deps.store.list_recent(1).into_iter().next() else {
        return;
    };
    if !matches!(latest.kind, EntryKind::Text | EntryKind::RichText) {
        return;
    }
    let Some((fg, x, y, at)) = crate::win_popup::last_selection_gesture_in_foreground() else {
        return;
    };
    let now = std::time::Instant::now();
    if now.saturating_duration_since(at) > SELECTION_COPY_FRESH {
        return;
    }
    // 选区收笔之后必须没再点过别处（同一时刻、同一落点）：选区还在，上下文未换。
    let Some((click_fg, cx, cy, click_at)) = crate::mouse_hook::last_click_stamp() else {
        return;
    };
    if click_fg != fg || cx != x || cy != y || click_at != at {
        return;
    }
    state.selection_session = Some(SelectionHudSession {
        fg,
        x,
        y,
        at: now,
        click_at: at,
    });
}

fn inline_rect_if_shown(state: &State) -> Option<(i32, i32, i32, i32)> {
    // 只认「此刻真的在显示」的补全卡片；否则用上一会话残留的矩形会把 HUD
    // 钉在早已消失的旧位置（2026-12-14 现场：胶囊跑到屏幕左上角）。
    if state.inline_visible || state.inline_preview_on {
        state.inline_rect
    } else {
        None
    }
}

/// 行内补全卡片出现时，队列 HUD 仍按自己的独立锚点落位；这里算出 HUD 的
/// 矩形（与 `gpui_queue_hud::hud_xy` 同一条 `queue_hud_rect` 公式和同一锚点），
/// 供行内卡片贴在它右侧，避免补全卡片出现/消失把 HUD 挤得横跳。
#[cfg(any(windows, target_os = "macos"))]
fn inline_beside_hud_rect(state: &State, ax: i32, ay: i32) -> Option<(i32, i32, i32, i32)> {
    let count = state.batch_queue.len();
    if !crate::queue_hud::should_show(
        state.settings.queue_hud_enabled,
        &state.settings.batch_mode,
        count,
        state.visible,
        state.settings.batch_pinned,
    ) {
        return None;
    }
    Some(crate::win_popup::queue_hud_rect(
        crate::queue_hud::hud_width(count),
        crate::queue_hud::QUEUE_HUD_H,
        ax,
        ay,
    ))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn inline_beside_hud_rect(
    _state: &State,
    _ax: i32,
    _ay: i32,
) -> Option<(i32, i32, i32, i32)> {
    None
}

/// 记录一次通用 caret 探测结果：命中真 caret 清零退避；落到鼠标/窗口兜底则短暂退避。
#[cfg(any(windows, target_os = "macos"))]
fn note_caret_probe_branch(state: &mut State, branch: &str) {
    let fg = crate::win_popup::foreground_hwnd();
    state.caret_probe_fg = fg;
    if branch.starts_with("inline:caret:") {
        state.caret_probe_miss_until = None;
    } else if branch.starts_with("inline:unfocused:wework:") {
        // 企业微信主聊天窗只走 TSF 信标（不跑 UIA/IMM 超时链），失焦/预热都是
        // 毫秒级返回：给短退避，让点进输入框或预热完成后下一拍就能出 HUD，
        // 不套用通用链的 2.5s 长退避（否则队列浮窗看起来「不触发/很慢」）。
        let ms = if branch.ends_with(":warming") { 150 } else { 450 };
        state.caret_probe_miss_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(ms));
    } else {
        state.caret_probe_miss_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(2500));
    }
}

/// 队列 HUD 用真实插入点：走通用探测链（不碰 TSF，不阻塞输入）。
/// 同一前台窗 miss 后 2.5s 内不再重复等 UIA 超时，直接交给输入会话点击落点。
#[cfg(any(windows, target_os = "macos"))]
fn probe_hud_real_caret(state: &mut State) -> Option<(i32, i32)> {
    let fg = crate::win_popup::foreground_hwnd();
    if fg == 0 || crate::win_popup::window_is_own_process(fg) {
        return None;
    }
    let now = std::time::Instant::now();
    if state.caret_probe_fg != fg {
        state.caret_probe_fg = fg;
        state.caret_probe_miss_until = None;
    }
    if state
        .caret_probe_miss_until
        .map(|t| now < t)
        .unwrap_or(false)
    {
        return None;
    }
    let (ax, ay, branch) = crate::win_popup::resolve_inline_anchor();
    if branch.starts_with("inline:caret:") {
        state.caret_probe_miss_until = None;
        Some((ax, ay))
    } else {
        note_caret_probe_branch(state, &branch);
        None
    }
}

/// 当前可用的 HUD 锚点：真实插入点优先；没有时退回输入会话的最近点击落点。
#[cfg(any(windows, target_os = "macos"))]
fn current_hud_anchor(state: &mut State) -> Option<(i32, i32)> {
    // 桌面/任务栏/开始菜单不是文本输入宿主：既不用真实 caret，也不用鼠标会话兜底。
    if crate::win_popup::is_shell_foreground() {
        return None;
    }
    // 只读宿主无插入点：鼠标选中文字并 Ctrl+C 复制过 → 以选区收笔点为锚点。
    // 放在真 caret 之前：刚做过选区复制时用户明确的落点就是鼠标收笔处。
    if let Some(p) = live_selection_anchor(state) {
        return Some(p);
    }
    if let Some(p) = probe_hud_real_caret(state) {
        return Some(p);
    }
    live_text_session_anchor(state)
}

/// 队列 HUD 独立锚点的复用窗口：探测一次后这段时间内直接复用，避免每键都跑
/// 一遍 UIA（Edge/Chromium 单次探测几十到几百毫秒，逐键探测会让逻辑线程被
/// 事件积压拖慢好几秒）。
const QUEUE_HUD_ANCHOR_TTL_MS: u64 = 250;

fn queue_hud_sync(state: &mut State) {
    // 只看「补全卡片此刻是否占着槽位」：**不要**把 buffer 非空也算进来。
    let count = state.batch_queue.len();
    let pinned = state.settings.batch_pinned;
    let show = crate::queue_hud::should_show(
        state.settings.queue_hud_enabled,
        &state.settings.batch_mode,
        count,
        state.visible,
        pinned,
    );
    if !show {
        queue_hud_hide_now(state);
        return;
    }
    let dark = theme_dark(&state.settings);
    let glass = theme_glass(&state.settings);
    let newly = !state.queue_hud_shown;
    // 行内补全卡片开着时贴到它左侧（位置由卡片驱动）；否则「真实插入点优先，
    // 拿不到再用通用输入会话的最近左键落点」。
    let right_of = inline_rect_if_shown(state);
    if right_of.is_some() {
        // HUD 不跟着卡片挪位，但仍要用当前插入点锚点；卡片显示期间的锚点由
        // 行内补全链路更新，这里同步给 HUD。卡片消失后重新探测。
        state.queue_hud_ax = state.inline_ax;
        state.queue_hud_ay = state.inline_ay;
        state.queue_hud_resolved_at = None;
    }
    let mut probed_hud_anchor = false;
    let anchor = if right_of.is_none() {
        #[cfg(any(windows, target_os = "macos"))]
        {
            // 同窗口且上次探测仍在复用窗口内就直接复用：连续打字时避免每个键
            // 都跑一遍 UIA。Edge 里逐键探测会积压事件，HUD 晚好几秒才出来。
            let fg = crate::win_popup::foreground_hwnd();
            let reuse = !newly
                && state.caret_probe_fg == fg
                && state
                    .queue_hud_resolved_at
                    .map(|t| t.elapsed() < std::time::Duration::from_millis(QUEUE_HUD_ANCHOR_TTL_MS))
                    .unwrap_or(false);
            if reuse {
                Some((state.queue_hud_ax, state.queue_hud_ay))
            } else {
                probed_hud_anchor = true;
                current_hud_anchor(state)
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            None
        }
    } else {
        None
    };
    if probed_hud_anchor && anchor.is_some() {
        // 探测已经拿到新鲜锚点：即使队列/坐标没变（sig 相同）也要刷新时刻，
        // 否则后续每个按键都会再探测一次，逻辑线程被拖住数秒。
        state.queue_hud_resolved_at = Some(std::time::Instant::now());
    }
    if right_of.is_none() && anchor.is_none() {
        // 既没有真实插入点，也没有活跃输入会话：不显示，杜绝幽灵 HUD。
        queue_hud_hide_now(state);
        return;
    }
    let sig = format!(
        "{}|{}|{}|{}|{}|{:?}|{:?}",
        state.settings.batch_mode, pinned, count, dark, glass, right_of, anchor
    );
    if !newly && state.queue_hud_sig == sig {
        // 队列/锚点没变，但输入法候选窗可能刚弹出/收起：补推一帧让 GPUI
        // 按当前外来阻挡窗重算抬升位置；坐标未变时 GPUI 侧会去重不挪窗。
        publish_queue_hud_frame(state, false);
        return;
    }
    let now = std::time::Instant::now();
    if right_of.is_none() {
        if let Some((ax, ay)) = anchor {
            state.queue_hud_ax = ax;
            state.queue_hud_ay = ay;
            state.queue_hud_resolved_at = Some(now);
        }
    }
    state.queue_hud_shown = true;
    state.queue_hud_sig = sig;
    publish_queue_hud_frame(state, newly);
}

/// 强制收起 HUD（不重新判定槽位）。
/// 主弹窗呼出时要在「关行内窗」之前先收掉 HUD：那一刻 `state.visible` 还是 false，
/// 让 `queue_hud_sync` 去判会先 show 一下再被 Hide 掉（闪一帧）。
fn queue_hud_hide_now(state: &mut State) {
    if state.queue_hud_shown {
        state.queue_hud_shown = false;
        state.queue_hud_sig.clear();
        crate::queue_hud::publish_queue_hud(crate::queue_hud::QueueHudMsg::Hide);
    }
}

/// 按当前状态产一帧（内容不变也可以推，用于「只移动」的跟随）。
fn publish_queue_hud_frame(state: &State, newly: bool) {
    let count = state.batch_queue.len();
    let right_of = inline_rect_if_shown(state);
    crate::queue_hud::publish_queue_hud(crate::queue_hud::QueueHudMsg::Frame(Box::new(
        crate::queue_hud::QueueHudFrame {
            show: true,
            dark: theme_dark(&state.settings),
            glass: theme_glass(&state.settings),
            accent: crate::settings::parse_accent_hex(&state.settings.ui_accent),
            mode: state.settings.batch_mode.clone(),
            letter: crate::queue_hud::mode_letter(&state.settings.batch_mode).to_string(),
            count,
            w: crate::queue_hud::hud_width(count),
            h: crate::queue_hud::QUEUE_HUD_H,
            ax: state.queue_hud_ax,
            ay: state.queue_hud_ay,
            right_of,
            newly_shown: newly,
            follow_anim: state.settings.follow_anim_enabled,
        },
    )));
}

/// HUD 跟随插入点：可见期间按泵周期（200ms）重测锚点，位置变了就挪窗。
///
/// 只在有队列、面板隐藏、补全会话不在时 HUD 才是可见的，所以这里的重测频率与
/// 「用户正在目标应用里打字/换行」同量级；锚点链路本身是 `allow_tsf=false` 快链。
fn queue_hud_follow(state: &mut State) {
    if !state.queue_hud_shown {
        return;
    }
    // 贴在行内卡片左侧时位置由卡片驱动（卡片每次发布帧都会重推 HUD），不跟插入点。
    if inline_rect_if_shown(state).is_some() {
        return;
    }
    let now = std::time::Instant::now();
    if state
        .queue_hud_resolved_at
        .map(|t| now.saturating_duration_since(t) < std::time::Duration::from_millis(QUEUE_HUD_ANCHOR_TTL_MS))
        .unwrap_or(false)
    {
        return;
    }
    state.queue_hud_resolved_at = Some(now);
    #[cfg(any(windows, target_os = "macos"))]
    let anchor = current_hud_anchor(state);
    #[cfg(not(any(windows, target_os = "macos")))]
    let anchor: Option<(i32, i32)> = None;
    let Some((ax, ay)) = anchor else {
        // 真实插入点与会话都失效（点了别处 / 切窗 / 空闲超时）：立刻收起。
        queue_hud_hide_now(state);
        return;
    };
    if (ax - state.queue_hud_ax).abs() < 2 && (ay - state.queue_hud_ay).abs() < 2 {
        // 锚点没动不代表落位不变：输入法候选窗随时可能弹出/收起（不改变光标）。
        // 补推一帧让 GPUI 重跑避让；坐标未变时 GPUI 侧去重，不会重复挪窗。
        publish_queue_hud_frame(state, false);
        return;
    }
    state.queue_hud_ax = ax;
    state.queue_hud_ay = ay;
    state.queue_hud_sig.clear();
    publish_queue_hud_frame(state, false);
    state.queue_hud_sig = format!(
        "{}|{}|{}|{}|{}|None|Some(({},{}))",
        state.settings.batch_mode,
        state.settings.batch_pinned,
        state.batch_queue.len(),
        theme_dark(&state.settings),
        theme_glass(&state.settings),
        ax,
        ay,
    );
}

/// 泵周期调度：可见时跟随插入点；不可见时重新判定槽位（焦点回到输入框就请出来）。
fn queue_hud_pump(state: &mut State) {
    if state.queue_hud_shown {
        queue_hud_follow(state);
        return;
    }
    // 隐藏态：队列/输入会话变化本来就会即时触发 sync，这里只做低频兜底。
    let now = std::time::Instant::now();
    if state
        .queue_hud_probe_at
        .map(|t| now.duration_since(t).as_millis() < 600)
        .unwrap_or(false)
    {
        return;
    }
    state.queue_hud_probe_at = Some(now);
    queue_hud_sync(state);
}

/// `reorder_queue_first` 的纯核心：只要模式、队列、是否处于过滤态，不碰 State。
#[allow(dead_code)]
fn reorder_queue_first_by(
    mode: &str,
    queue: &[ItemId],
    filtered: bool,
    out: &mut Vec<ListItem>,
) {
    if mode == "Off" || queue.is_empty() || filtered {
        return;
    }
    let mut queued = Vec::with_capacity(queue.len());
    let mut rest = Vec::with_capacity(out.len());
    for m in out.drain(..) {
        if queue.contains(&m.id) {
            queued.push(m);
        } else {
            rest.push(m);
        }
    }
    queued.sort_by_key(|m| queue.iter().position(|id| *id == m.id).unwrap_or(usize::MAX));
    queued.extend(rest);
    *out = queued;
}

fn sync_batch_watch(state: &State) {
    crate::keyboard_hook::set_batch_watch(
        state.settings.batch_mode != "Off" && !state.batch_queue.is_empty(),
    );
}

/// 手动回车 / Ctrl+Shift+V / 菜单全贴成功后，把已粘贴 ID 从队列移除。
///
/// 只按 ID 精确移除；Ctrl 多选里混入的非队列普通条目不会影响队列。空队列后的
/// 自动退出、托盘、HUD 和列表刷新口径与自动 `BatchAdvance` 保持一致。
fn dequeue_pasted_ids(state: &mut State, deps: &LogicDeps, pasted: &[ItemId]) {
    if pasted.is_empty() {
        return;
    }
    let before = state.batch_queue.len();
    remove_queue_ids(&mut state.batch_queue, pasted);
    let removed = before.saturating_sub(state.batch_queue.len());
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "batch_paste.log",
        &format!(
            "dequeue requested={} removed={removed} remain={} ids={}",
            pasted.len(),
            state.batch_queue.len(),
            ids_brief(pasted)
        ),
    );

    if state.batch_queue.is_empty() {
        if state.settings.batch_auto_off_when_empty && !state.settings.batch_pinned {
            state.settings.batch_mode = "Off".to_string();
            let _ = crate::settings::save(&deps.settings_path, &state.settings);
        }
        refresh_tray(state, deps);
    }

    sync_batch_watch(state);
    if state.visible {
        refresh(state, deps, false);
    }
    queue_hud_sync(state);
}

fn remove_queue_ids(queue: &mut Vec<ItemId>, removed: &[ItemId]) {
    if removed.is_empty() {
        return;
    }
    queue.retain(|id| !removed.contains(id));
}

fn item_by_id(state: &State, deps: &LogicDeps, id: ItemId) -> Option<ListItem> {
    if let Some(it) = state.items.iter().find(|m| m.id == id) {
        return Some(it.clone());
    }
    match id {
        ItemId::Db(db) => deps
            .store
            .search("", None, list_limit(&state.settings))
            .into_iter()
            .find(|m| m.id == db)
            .map(|meta| ListItem { id, meta }),
        ItemId::Ext("phrases", n) => phrase_item_at(&state.settings, n as usize),
        // vault 行走查询缓存（batch/回填等二次解析用；提示行不可解析）。
        ItemId::Ext("vault", n) => state
            .vault_cache
            .items
            .get(n as usize)
            .map(|it| vault_row(n as usize, it)),
        // 建议行走建议缓存（同口径）。
        ItemId::Ext("vault-suggest", n) => state
            .vault_cache
            .suggest
            .get(n as usize)
            .map(|it| vault_suggest_row(n as usize, it)),
        ItemId::Ext(_, _) => None,
    }
}

fn list_limit(s: &Settings) -> i64 {
    // 必须与 Settings::normalize/validate 的硬顶一致；此前这里误钳到 2000，
    // 导致用户把 max_items 调大后，面板与搜索仍只取前 2000 条。
    s.max_items
        .clamp(10, crate::settings::MAX_ITEMS_HARD_CAP)
}

fn popup_w(s: &Settings) -> f32 {
    s.popup_width as f32
}

fn page_step(s: &State) -> i32 {
    s.settings.popup_page_items.clamp(1, 50) as i32
}

/// 缩略图预取窗口：ListView 自己懒实例化行，这里只决定解哪段 PNG。
const ROW_OVERSCAN: usize = 16;

fn row_window(first_visible: usize, vis: usize, len: usize) -> (usize, usize) {
    if len == 0 {
        return (0, 0);
    }
    let base = first_visible.min(len.saturating_sub(1)).saturating_sub(ROW_OVERSCAN);
    let end = (first_visible + vis + ROW_OVERSCAN)
        .min(len)
        .max((base + 1).min(len));
    (base, end)
}

/// 是否走浏览态分页（纯函数便于单测）。
///
/// 只有「空查询 + 时间序浏览」这一条路分页：
/// - 非空查询（搜索）走融合排序 + 会话增量，语义完全不同，不套时间序游标；
/// - 软过滤（code/link/color）是在已取结果上再筛，分页取一页再筛会漏行；
/// - 队列视图按 `batch_queue` 的顺序组装，需要完整结果集做 id→行映射，仍走旧整取路径。
///
/// 注意：仅队列**非空**但用户仍在普通浏览列表时不禁分页。队列成员是 ID 集合，
/// 行内角标/入队手势都按 ID 现算；深页队列条目的内容解析走 `item_by_id`，
/// 不能因为队列里可能有深页就把整个浏览列表退回全量。
fn browse_paging_wanted(query: &str, soft_filter: Option<&str>, queue_view: bool) -> bool {
    query.trim().is_empty() && soft_filter.is_none() && !queue_view
}

/// 确保历史段槽位 `[from_slot, to_slot)` 落在已加载区间内（滚动 / 翻页 / 键盘 / 点击共用）。
///
/// 只填占位槽位（已加载的真实行不覆盖），按绝对偏移随机取页
/// （`Store::list_page_at`，10 万行 offset 5e4 实测约 12ms）。总槽位数由
/// `BrowsePaging::total`（= min(DB 行数, max_items)）决定，补到上限自然停。
/// 返回 true = 至少有一个槽位从占位变成真实行（调用方需要重推 rows）。
fn fill_browse_range(state: &mut State, deps: &LogicDeps, from_slot: usize, to_slot: usize) -> bool {
    if !state.browse.active || state.browse.total == 0 {
        return false;
    }
    let bs = state.browse.db_start;
    let total = state.browse.total;
    if bs >= state.items.len() {
        return false;
    }
    let lo = from_slot.saturating_sub(bs).min(total);
    let hi = to_slot.saturating_sub(bs).min(total);
    if hi <= lo {
        return false;
    }
    // 区间内全是真实行：零查询直接返回（滚动热路径上最常见）。
    let any_placeholder = |items: &Vec<ListItem>, a: usize, b: usize| -> bool {
        (a..b).any(|s| items.get(bs + s).is_some_and(is_placeholder))
    };
    if !any_placeholder(&state.items, lo, hi) {
        return false;
    }
    let mut changed = false;
    let mut at = lo;
    let mut short_at: Option<usize> = None;
    while at < hi && at < total {
        let chunk_end = (at + BROWSE_PAGE_SIZE as usize).min(hi).min(total);
        if !any_placeholder(&state.items, at, chunk_end) {
            at = chunk_end;
            continue;
        }
        let want = (hi - at).max(BROWSE_PAGE_SIZE as usize).min(total - at).min(500) as i64;
        let page = deps.store.list_page_at(
            at as i64,
            want,
            state.filter,
            state.source_filter.as_deref(),
        );
        let got = page.items.len();
        for (k, meta) in page.items.into_iter().enumerate() {
            let idx = bs + at + k;
            if idx >= state.items.len() || !is_placeholder(&state.items[idx]) {
                continue;
            }
            state.items[idx] = ListItem {
                id: ItemId::Db(meta.id),
                meta,
            };
            changed = true;
        }
        if got == 0 {
            short_at = Some(at);
            break;
        }
        at += got;
        if got < want as usize {
            // 库里实际行数比总槽位少（并发删除）：记下真实末尾，稍后收窄。
            short_at = Some(at);
            break;
        }
    }
    if let Some(real_end) = short_at {
        if real_end < state.browse.total {
            // 把多出来的空槽位从 items 里摘掉，让总高与真实总数一致。
            let excess = state.browse.total - real_end;
            let from = bs + real_end;
            let to = (from + excess).min(state.items.len());
            let all_placeholder =
                from < to && (from..to).all(|i| state.items.get(i).is_some_and(is_placeholder));
            if all_placeholder {
                state.items.drain(from..to);
                state.browse.total = real_end;
            }
        }
    }
    // 高水位：从 db_start 起的连续真实行数。
    let mut contiguous = 0usize;
    while contiguous < state.browse.total {
        match state.items.get(bs + contiguous) {
            Some(it) if !is_placeholder(it) => contiguous += 1,
            _ => break,
        }
    }
    state.browse.loaded_end = bs + contiguous;
    changed
}

/// 当前列表可视行数（用于翻页夹紧首行）。
fn visible_rows(s: &State) -> usize {
    let rh = row_h(&s.settings);
    if popup_renderer_on() {
        let desired = if s.settings.popup_height > 0.0 {
            (s.settings.popup_height as f32 + POPUP_CHROME * 2.0)
                .clamp(WIN_MIN_H, 900.0 + POPUP_CHROME * 2.0)
        } else {
            window_height(
                s.items.len(),
                true,
                s.settings.popup_max_height as f32,
                rh,
            ) + POPUP_CHROME * 2.0
        };
        let list = (desired - HEADER_H - SEARCH_H - FOOTER_H).max(rh);
        let cap = (s.items.len().max(1) as f32 * rh).max(rh);
        return ((list.min(cap)) / rh).floor().max(1.0) as usize;
    }
    let search = search_takes_row(!s.query.is_empty());
    let max_h = s.settings.popup_max_height as f32;
    let chrome = HEADER_H + FOOTER_H + if search { SEARCH_H } else { 0.0 };
    let list_h = (max_h - chrome)
        .min(s.items.len() as f32 * rh)
        .max(0.0);
    (list_h / rh).floor().max(1.0) as usize
}

fn clamp_first_visible(state: &mut State) {
    let vis = visible_rows(state);
    let max_first = state.items.len().saturating_sub(vis);
    if state.first_visible > max_first {
        state.first_visible = max_first;
    }
}

fn ensure_selection_visible(state: &mut State) {
    if state.items.is_empty() {
        state.first_visible = 0;
        return;
    }
    let vis = visible_rows(state).max(1);
    if state.selected < state.first_visible {
        state.first_visible = state.selected;
    } else if state.selected >= state.first_visible + vis {
        state.first_visible = state.selected + 1 - vis;
    }
    clamp_first_visible(state);
}

/// WPF ScrollPage：滚动窗口并保持选中项在窗口内的相对位置，序号随首行重算。
fn scroll_page(
    state: &mut State,
    deps: &LogicDeps,
    direction: i32,
) {
    if state.items.is_empty() {
        return;
    }
    if direction > 0 {
        // PageDown 落点可能直接落进未取区间（占位槽位）：先把落点那一屏取实。
        let vis = visible_rows(state).max(1);
        let len = state.items.len();
        let tentative = (state.first_visible as i32 + direction * page_step(state))
            .clamp(0, len.saturating_sub(vis) as i32) as usize;
        fill_browse_range(state, deps, tentative, tentative + vis + ROW_OVERSCAN);
    }
    let n = state.items.len();
    if n == 0 {
        return;
    }
    let vis = visible_rows(state).max(1);
    let rel = state.selected.saturating_sub(state.first_visible);
    let max_first = n.saturating_sub(vis);
    let new_first = (state.first_visible as i32 + direction * page_step(state))
        .clamp(0, max_first as i32) as usize;
    state.first_visible = new_first;
    select_single(state, (new_first + rel).min(n - 1));
    state.pending_delete = None;
    reload_preview_if_open(state, deps);
    push_ui(state);
}

/// 可见窗口内第 1–9 项的显示序号（相对 `first_visible`）。
fn visible_index_label(i: usize, first_visible: usize) -> String {
    let rel = i as i32 - first_visible as i32 + 1;
    if (1..=9).contains(&rel) {
        rel.to_string()
    } else {
        String::new()
    }
}

fn index_of_display(n: u8, first_visible: usize, len: usize) -> Option<usize> {
    if n < 1 || n > 9 || len == 0 {
        return None;
    }
    let idx = first_visible + (n as usize - 1);
    (idx < len).then_some(idx)
}

fn prefer_batch_menu(state: &State) -> bool {
    state.settings.batch_mode != "Off" || !state.batch_queue.is_empty()
}

fn open_menu(state: &mut State, deps: &LogicDeps, idx: usize, keyboard: bool, batch: bool) {
    state.menu_open = true;
    state.menu_index = idx as i32;
    state.menu_batch = batch;
    state.menu_hl = 0;
    state.menu_keyboard_pending = keyboard;
    state.menu_rows_cache = build_menu_rows(state, deps);
    // 菜单的落地现场：开是开了，但 GPUI 那边画不画得出来要对着帧日志核。
    #[cfg(windows)]
    crate::win_popup::append_debug_log(
        "hotkey_debug.log",
        &format!(
            "menu-open idx={idx} keyboard={keyboard} batch={batch} rows={} items={}",
            state.menu_rows_cache.len(),
            state.items.len()
        ),
    );
}

fn is_well_formed_json(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && serde_json::from_str::<serde_json::Value>(t).is_ok()
}

fn build_menu_rows(state: &State, deps: &LogicDeps) -> Vec<(String, String, bool)> {
    if state.menu_batch {
        return vec![(
            "📋 批量粘贴（依次贴完全部队列）".into(),
            "batchall".into(),
            false,
        )];
    }
    let Some(item) = state.items.get(state.menu_index.max(0) as usize).cloned() else {
        return Vec::new();
    };
    let meta = &item.meta;
    let mut rows = Vec::new();
    rows.push(("📋 粘贴".into(), "paste".into(), false));
    rows.push(("复制到剪贴板".into(), "copy".into(), false));
    // 密码库行：账号名是元数据（列表里已有），复制它不用取秘密也不用解锁后现取。
    if matches!(item.id, ItemId::Ext("vault", _)) {
        rows.push(("👤 复制账号".into(), "copyuser".into(), false));
    }

    let ocr_ok = matches!(meta.kind, EntryKind::Image | EntryKind::Files)
        && deps
            .store
            .get_ocr_text(meta.id)
            .is_some_and(|t| !t.trim().is_empty());
    if ocr_ok {
        rows.push(("📝 粘贴文字（OCR）".into(), "ocr".into(), false));
        rows.push(("📋 复制文字（OCR）".into(), "ocrcopy".into(), false));
    }

    let text_kind = matches!(meta.kind, EntryKind::Text | EntryKind::RichText);
    let text = if text_kind {
        deps.store.get_text(meta.id).unwrap_or_default()
    } else {
        String::new()
    };
    let json = text_kind && is_well_formed_json(&text);
    if meta.kind == EntryKind::Image || (text_kind && !text.is_empty() && !json) {
        rows.push(("📁 作为文件粘贴（资源管理器）".into(), "file".into(), false));
    }
    if json {
        rows.push(("📄 粘贴为 JSON 文件（资源管理器）".into(), "json".into(), false));
    }
    if text_kind {
        rows.push(("✏️ 编辑文本".into(), "edit".into(), false));
    }
    if !matches!(item.id, ItemId::Ext(..)) {
        rows.push((
            if meta.pinned {
                "取消置顶".into()
            } else {
                "置顶".into()
            },
            "pin".into(),
            false,
        ));
    }
    if meta.kind == EntryKind::Image {
        rows.push(("图片另存为".into(), "saveimg".into(), false));
    }
    if meta.kind == EntryKind::Files {
        rows.push(("复制路径".into(), "copypath".into(), false));
        rows.push(("📂 打开文件".into(), "openfile".into(), false));
        rows.push(("🔍 在文件管理器中定位".into(), "revealfile".into(), false));
    }
    if !meta.source_app.is_empty() {
        rows.push((
            format!("只看来自 {}", meta.source_app),
            "source".into(),
            false,
        ));
    }
    rows.push((
        if matches!(item.id, ItemId::Ext(..)) {
            "⚡ 修改快捷短语"
        } else {
            "⚡ 设为快捷短语"
        }
        .into(),
        "phrase".into(),
        false,
    ));
    rows.push(("🗑 删除".into(), "delete".into(), true));
    rows
}

fn menu_entries(state: &State) -> Vec<MenuEntry> {
    if !state.menu_open {
        return Vec::new();
    }
    state
        .menu_rows_cache
        .iter()
        .enumerate()
        .map(|(i, (label, action, danger))| MenuEntry {
            label: label.clone(),
            action: action.clone(),
            danger: *danger,
            hot: i == state.menu_hl,
        })
        .collect()
}


fn menu_action_at(state: &State, hl: usize) -> Option<MenuAction> {
    parse_menu_action(state.menu_rows_cache.get(hl)?.1.as_str())
}

pub(crate) fn parse_menu_action(s: &str) -> Option<MenuAction> {
    Some(match s {
        "paste" => MenuAction::Paste,
        "copy" => MenuAction::Copy,
        "pin" => MenuAction::Pin,
        "delete" => MenuAction::Delete,
        "phrase" => MenuAction::Phrase,
        "edit" => MenuAction::Edit,
        "ocr" => MenuAction::OcrPaste,
        "ocrcopy" => MenuAction::OcrCopy,
        "file" => MenuAction::PasteAsFile,
        "json" => MenuAction::PasteAsJson,
        "saveimg" => MenuAction::SaveImage,
        "copypath" => MenuAction::CopyPath,
        "openfile" => MenuAction::OpenFile,
        "revealfile" => MenuAction::RevealFile,
        "copyuser" => MenuAction::CopyUser,
        "source" => MenuAction::FilterSource,
        "batchall" => MenuAction::BatchAll,
        _ => return None,
    })
}

/// 菜单关闭的**唯一出口**。`why` 只用于诊断（谁关的、是不是被重复投递的
/// AltTap 关掉的），行为上等价于 `menu_open = false`。
///
/// 之前 `menu_open = false` 散在 5 处，菜单「开了又自己没了」时无从判断；
/// 尤其菜单打开期间到达的 `AltTap` 会走菜单分支直接关掉，那条路径在
/// `KeyEvt::AltTap` 的落地日志之前就 `return` 了 —— 日志里看着像凭空消失。
fn close_menu(state: &mut State, why: &str) {
    if !state.menu_open {
        return;
    }
    state.menu_open = false;
    #[cfg(windows)]
    crate::win_popup::append_debug_log("hotkey_debug.log", &format!("menu-close why={why}"));
}

/// 右键菜单动作（menu_index 行；菜单已在 UI 侧关闭，这里只管状态与数据）
fn menu_action(
    action: MenuAction,
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    let idx = state.menu_index.max(0) as usize;
    close_menu(state, "menu-action-fired");
    if matches!(action, MenuAction::BatchAll) {
        batch_flush_all(state, deps, clipboard);
        return;
    }
    let Some(item) = state.items.get(idx).cloned() else {
        push_ui(state);
        return;
    };
    let meta = &item.meta;
    match action {
        MenuAction::Paste => {
            select_single(state, idx);
            activate_item(state, deps, clipboard, idx);
        }
        // 复制：只写剪贴板（不模拟 Ctrl+V），写完收起弹窗。
        // 密码库行走复制+15 秒自动清除通道。
        MenuAction::Copy => {
            if matches!(item.id, ItemId::Ext("vault", _)) {
                copy_vault_password(state, deps, clipboard, item.id);
            } else if write_entry_clipboard(&item, deps, clipboard, &state.settings, false) {
                hide_popup(state);
            } else {
                push_ui(state);
            }
        }
        // 复制账号：只写元数据里的用户名（不碰秘密不进 15 秒清除；空账号直接说）。
        MenuAction::CopyUser => {
            let username = match item.id {
                ItemId::Ext("vault", n) => state
                    .vault_cache
                    .items
                    .get(n as usize)
                    .map(|c| c.username.clone())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            if username.trim().is_empty() {
                notify_error(state, deps, "该条目没有账号名");
                return;
            }
            let Some(ctx) = clipboard else {
                notify_error(state, deps, "剪贴板不可用");
                return;
            };
            deps.gate.arm();
            if paste::write_text(ctx, &username).is_ok() {
                hide_popup(state);
                notify(state, deps, "账号已复制");
            } else {
                notify_error(state, deps, "复制失败：剪贴板没写进去");
            }
        }
        MenuAction::Pin => {
            match item.id {
                ItemId::Ext(..) => {
                    push_ui(state);
                    return;
                }
                ItemId::Db(db) => {
                    let _ = deps.store.toggle_pin(db);
                }
            }
            refresh(state, deps, false);
            // 置顶浮动后选中跟随原条目
            select_single(
                state,
                state
                    .items
                    .iter()
                    .position(|m| m.id == item.id)
                    .unwrap_or(state.selected),
            );
            ensure_selection_visible(state);
            reload_preview_if_open(state, deps);
            push_ui(state);
        }
        MenuAction::Delete => {
            delete_item(state, deps, item.id);
            refresh(state, deps, false);
            reload_preview_if_open(state, deps);
        }
        MenuAction::Phrase => {
            begin_phrase_edit(state, deps, &item);
            push_ui(state);
        }
        MenuAction::Edit => begin_text_edit(state, deps, &item),
        MenuAction::OcrPaste => paste_ocr(state, deps, clipboard, idx),
        MenuAction::OcrCopy => copy_ocr(state, deps, clipboard, idx),
        MenuAction::PasteAsFile => paste_as_file(state, deps, clipboard, idx, false),
        MenuAction::PasteAsJson => paste_as_file(state, deps, clipboard, idx, true),
        MenuAction::SaveImage => save_image_to_temp(state, deps, &item.meta, clipboard),
        MenuAction::CopyPath => copy_entry_path(state, deps, &item.meta, clipboard),
        MenuAction::OpenFile => open_files(state, deps, &item.meta, false),
        MenuAction::RevealFile => open_files(state, deps, &item.meta, true),
        MenuAction::FilterSource => {
            if !meta.source_app.is_empty() {
                state.source_filter = Some(meta.source_app.clone());
                refresh(state, deps, true);
            } else {
                push_ui(state);
            }
        }
        MenuAction::BatchAll => {}
    }
}

fn check_foreground(
    state: &mut State,
    deps: &LogicDeps,
) {
    // 空闲 trim：隐藏满 5 秒归还一次工作集，之后每满 5 秒重复
    // （burst/预览等峰值操作后 WS 不虚高；trim 后 soft fault 廉价拉回）
    if !state.visible {
        let idle_5s = state
            .hidden_at
            .map(|t| t.elapsed() >= Duration::from_secs(5))
            .unwrap_or(false);
        if idle_5s {
            win_popup::trim_working_set();
            state.hidden_at = Some(std::time::Instant::now());
        }
    }
    // FileJump 贴框随动：对话框移动/缩放时 Picker 平移相同差量；
    // 对话框已销毁则 Picker 跟着关闭（200ms 粒度，与 trim 同 tick）。
    fj_follow_tick(state, deps);
    // 密码库填充窗：焦点短抖动 350ms 去抖后的隐藏收尾。
    fill_focus_tick(state, deps);
    // 密码库自动锁定：空闲超时或系统锁屏/会话切换（200ms tick 轮询）。
    vault_autolock_tick(state, deps);
}

/// Picker 跟随兜底 tick（WPF 500ms timer 的轻量版，200ms 粒度）：
/// WinEvent 是实时主力；个别不发 LOCATIONCHANGE 的宿主靠这里补。
/// 对话框已死则关闭 Picker。
fn fj_follow_tick(state: &mut State, deps: &LogicDeps) {
    if !state.fj.visible || state.fj.dialog == 0 {
        return;
    }
    if !crate::win_popup::dialog_alive(state.fj.dialog) {
        fj_hide(state, deps);
        return;
    }
    let Some(rect) = crate::win_popup::dialog_rect(state.fj.dialog) else {
        return;
    };
    if state.fj.last_dlg_rect != Some(rect) {
        state.fj.last_dlg_rect = Some(rect);
        if crate::win_popup::redock_picker(state.fj.dialog) {
        } else {
            fj_hide(state, deps);
            return;
        }
    }
    if state.settings.filejump_auto_sync && state.fj.dialog != 0 {
        let fg = crate::win_popup::foreground_hwnd();
        // 自己进程的窗口（Picker 本身 / 设置窗 / 隐藏的托盘宿主）不算「离开」。
        // 不排除就会：点一下列表 → 判定离开（left_to=列表 HWND）→ 关掉列表回对话框
        // → 立刻"同步"，拿列表 HWND 读不到路径 → Z 序兜底 → 把用户刚点的那条覆盖掉。
        let own = fg != 0 && crate::win_popup::window_is_own_process(fg);
        if fg != state.fj.dialog && !own {
            // 每次都刷新 left_to：中途可能点过两扇资源管理器，只记第一扇就会跳回旧的那扇。
            if fg != 0 && fg != state.fj.left_to {
                state.fj.left_to = fg;
                crate::filejump::fj_log(&format!("sync: left dialog → fg={fg}"));
            }
            state.fj.left_dialog = true;
        } else if fg == state.fj.dialog && state.fj.left_dialog {
            state.fj.left_dialog = false;
            let from = state.fj.left_to;
            state.fj.left_to = 0;
            // 用户刚手动跳过（点列表 / Enter）：让位，别把选好的目录拉回去。
            let manual = state
                .fj
                .last_manual_at
                .map(|t| t.elapsed() < Duration::from_millis(1500))
                .unwrap_or(false);
            // ① 用户刚才待的那扇窗自己的路径；② 回退 Z 序联动（仅当没记住窗口时）。
            let mut path = if from != 0 {
                clipx_filejump::collectors::path_of_window(from, Some(&deps.gate))
            } else {
                None
            };
            let mut via = "window";
            if path.is_none() && !manual {
                path = clipx_filejump::collectors::zorder_linked_folder(
                    state.fj.dialog,
                    Some(&deps.gate),
                    2,
                );
                via = "zorder";
            }
            if manual {
                crate::filejump::fj_log(&format!(
                    "sync: skip (manual {:.0}ms ago) from={from}",
                    state
                        .fj
                        .last_manual_at
                        .map(|t| t.elapsed().as_millis() as f64)
                        .unwrap_or(0.0)
                ));
            } else if let Some(path) = path {
                let same = state
                    .fj
                    .current_folder
                    .as_deref()
                    .map(|c| clipx_filejump::inject::paths_equal(c, &path))
                    .unwrap_or(false);
                crate::filejump::fj_log(&format!(
                    "sync: return-from={from} via={via} path={path} same={same}"
                ));
                if false && !same {
                    // 2026-12：关闭「回到对话框自动同步管理器目录」——会自己挪对话框。
                    let kind = state.fj.kind.unwrap_or(clipx_filejump::DialogKind::System);
                    state.fj.gen += 1;
                    let gen = state.fj.gen;
                    state.fj.navigating = true;
                    crate::filejump::spawn_navigate(
                        deps.evt_tx.clone(),
                        state.fj.dialog,
                        kind,
                        path,
                        state.settings.filejump_shell_inject,
                        gen,
                        false, // 管理器联动永远是文件夹
                    );
                }
            }
            // 切回已开对话框：刷新候选
            let include_files = matches!(state.fj.intent, clipx_filejump::DialogIntent::Files);
            let file_exts = if include_files {
                clipx_filejump::inject::read_file_type_filter(state.fj.dialog)
            } else {
                Vec::new()
            };
            let req = crate::filejump::CollectReq {
                gen: {
                    state.fj.gen += 1;
                    state.fj.gen
                },
                query: state.fj.query.clone(),
                favorites: state.settings.filejump_favorites.clone(),
                recent: state.settings.filejump_recent.clone(),
                everything_enabled: state.settings.filejump_everything_search,
                engine: clipx_everything::Engine::parse(&state.settings.filejump_search_engine),
                dialog: state.fj.dialog,
                include_files,
                last_folder: state.settings.filejump_last.clone(),
                folder_settled: state.fj.folder_settled,
                file_exts,
            };
            crate::filejump::spawn_collect(deps.evt_tx.clone(), deps.gate.clone(), req);
        }
    }
    // 目录低频回读（700ms）：打字路径不再每键注入宿主进程（会把它打断），
    // 改用这里补齐「用户切了目录但没触发离开/回来」的情况。
    if state.fj.dialog != 0
        && !state.fj.navigating
        && state
            .fj
            .folder_read_at
            .map(|t| t.elapsed() > Duration::from_millis(700))
            .unwrap_or(true)
    {
        state.fj.folder_read_at = Some(std::time::Instant::now());
        crate::filejump::spawn_folder_read(deps.evt_tx.clone(), state.fj.dialog);
    }
}
// 注意：弹窗是 WS_EX_NOACTIVATE，本来就不抢前台；不用前台变化关窗，
// 否则 show() 引起的任务栏/IME 抢焦会被当成失焦。外部点击由 mouse_hook 关，Esc 由键盘钩子关。

/// 逻辑线程产出的行数据（纯数据，Send）；RowData（含 UI 图像）
/// 在事件循环线程上组装。
struct RowSource {
    id: i32,
    kind: i32,
    icon: &'static str,
    index_label: String,
    preview: String,
    hit_pre: String,
    hit: String,
    hit_post: String,
    sub: String,
    time_ago: String,
    thumb: ImageData,
    has_thumb: bool,
    idx: i32,
    picked: bool,
    /// 队列序号（1 起，入队顺序）；0 = 不在队列。
    queue_pos: i32,
    current: bool,
    pending_delete: bool,
}

/// 右键菜单一行。动作串仍是 paste / copy / ocr 这套，界面回 MenuAction。
#[derive(Clone, Debug)]
pub(crate) struct MenuEntry {
    pub label: String,
    pub action: String,
    pub danger: bool,
    pub hot: bool,
}

/// 列表一行，给界面画。不含 Slint 类型。
#[derive(Clone, Debug)]
pub(crate) struct PopupRow {
    /// 条目 id。列表用全局行号画，这个留给后续定位。
    #[allow(dead_code)]
    pub id: i32,
    pub kind: i32,
    /// 逻辑侧算好的快贴序号。滚动中界面按视口重算，这里保留原值。
    #[allow(dead_code)]
    pub index_label: String,
    pub preview: String,
    pub hit_pre: String,
    pub hit: String,
    pub hit_post: String,
    pub sub: String,
    pub time_ago: String,
    /// 全局行号（快贴序号按视口首行现算）。
    pub idx: i32,
    pub thumb: ImageData,
    pub has_thumb: bool,
    pub picked: bool,
    /// 队列序号（1 起）；0 = 不在队列。
    pub queue_pos: i32,
    /// 逻辑侧的选中标记。界面用全局行号和 `selected` 比，避免只改选中时整表重画。
    #[allow(dead_code)]
    pub current: bool,
    pub pending_delete: bool,
}

/// 一帧主弹窗。逻辑线程产出，GPUI 或 Slint 只负责画和回事件。
#[derive(Clone, Debug)]
pub(crate) struct PopupFrame {
    pub show: bool,
    pub reposition: bool,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub width: f32,
    pub height: f32,
    pub rows: Vec<PopupRow>,
    pub selected: i32,
    pub search_active: bool,
    pub search_text: String,
    /// 搜索框「整串选中」：`Ctrl+A` 之后整条搜索框画成选中态。
    pub query_sel: bool,
    /// 结果条数。界面改到标题栏的计数后，这栏先留着，避免帧结构再改一圈。
    #[allow(dead_code)]
    pub search_count: String,
    pub vault_label: String,
    pub vault_unlocked: bool,
    pub vault_busy: bool,
    pub vault_busy_label: String,
    pub filter_label: String,
    /// 密码库总开关。关着时底栏不画密码库入口——原来它照样画一个「解锁」，
    /// 而关着时点它会被逻辑层直接拒收，等于一个永远点不动的按钮。
    pub vault_enabled: bool,
    pub item_count: String,
    pub preview_active: bool,
    pub preview_has_image: bool,
    pub preview_image: ImageData,
    pub preview_text: String,
    pub preview_info: String,
    pub preview_mono: bool,
    pub preview_loading: bool,
    pub preview_ocr_lines: Vec<OcrLineView>,
    pub preview_qr: Vec<clipx_ocr::qr::QrCode>,
    pub preview_img_w: f32,
    pub preview_img_h: f32,
    pub preview_sel: [f32; 4],
    pub preview_sel_active: bool,
    /// 多图文件预览：路径列表 / 当前下标 / 缩略图条。
    pub preview_file_paths: Vec<String>,
    pub preview_file_idx: usize,
    pub preview_gallery: Vec<ImageData>,
    /// 结构化文档富预览模型与源文件路径（None = 纯文本/图片/链接预览）。
    pub preview_doc: Option<clipx_doc::RichDoc>,
    pub preview_doc_path: String,
    pub link_active: bool,
    pub link_loading: bool,
    pub link_title: String,
    pub link_description: String,
    pub link_url: String,
    pub link_image: ImageData,
    pub link_favicon: ImageData,
    pub menu_visible: bool,
    /// 菜单锚在哪一行。界面右键时记鼠标位置，键盘菜单再用这个行号。
    #[allow(dead_code)]
    pub menu_index: i32,
    pub menu_rows: Vec<MenuEntry>,
    /// 旧内嵌分栏用；独立预览后主窗不再读它，字段先留着以免帧协议再改一圈。
    #[allow(dead_code)]
    pub list_width: f32,
    /// 旧底栏胶囊文案；GPUI 改用三段 mode pill 后暂不读，字段先留着以免帧协议再改。
    #[allow(dead_code)]
    pub batch_label: String,
    /// 队列视图是否开启（底栏胶囊高亮）。
    pub queue_view: bool,
    /// 队列条目数。
    pub queue_count: i32,
    /// 通知方式："System"（系统通知）| "App"（应用内提示条）。
    pub notify_style: String,
    /// 批次模式原值（Off/Fifo/Lifo）。界面按它上色，不能从带计数的文案里猜。
    pub batch_mode: String,
    /// 顶栏 FIFO/LIFO 分段被双击钉住（常驻模式 + HUD 常显）。
    pub batch_pinned: bool,
    /// 当前生效的是深色还是浅色（System 已在逻辑层判定完）。GPUI 不再写死深色。
    pub dark: bool,
    /// 设置里的主题原值：System / Dark / Light（外观菜单回显用）。
    pub ui_theme: String,
    /// Acrylic / Glass。
    pub ui_material: String,
    /// List / Tile。
    pub ui_layout: String,
    /// Compact / Standard / Relaxed。
    pub ui_density: String,
    /// 主题色 RGB（不含 alpha），默认 0x139493。
    pub ui_accent: u32,
    /// 旧底栏提示文案；GPUI 改用 kbd 胶囊后暂不读。
    #[allow(dead_code)]
    pub footer_hint: String,
    pub opacity: f64,
    pub phrase_edit_open: bool,
    pub phrase_edit_preview: String,
    pub phrase_edit_buffer: String,
    pub text_edit_open: bool,
    pub text_edit_buffer: String,
    pub row_height_px: f32,
    /// 列表可视行数（`visible_rows()` 的结果，逻辑层唯一计算源）。
    /// 底栏页码直接用它，不再自己按窗口高减固定值反推——两处各算一遍必然漂。
    pub visible_rows: i32,
    pub window_pinned: bool,
    pub first_visible: i32,
    pub row_base: i32,
    /// 全局总行数。标题栏用 `item_count` 文案，这个数字留给滚动条。
    #[allow(dead_code)]
    pub total_count: i32,
    /// 一次性：刚插入历史的行 id（0=无）；GPUI 用来播飞入/顶开动画。
    pub list_insert_id: i32,
    pub list_insert_text: String,
}

impl PopupFrame {
    pub(crate) fn blank() -> Self {
        Self {
            show: false,
            reposition: false,
            anchor_x: 0,
            anchor_y: 0,
            width: 416.0,
            height: 528.0,
            rows: Vec::new(),
            selected: 0,
            search_active: false,
            search_text: String::new(),
            query_sel: false,
            search_count: String::new(),
            vault_label: String::new(),
            vault_unlocked: false,
            vault_busy: false,
            vault_busy_label: String::new(),
            filter_label: String::new(),
            vault_enabled: false,
            item_count: String::new(),
            preview_active: false,
            preview_has_image: false,
            preview_image: ImageData::default(),
            preview_text: String::new(),
            preview_info: String::new(),
            preview_mono: false,
            preview_loading: false,
            preview_ocr_lines: Vec::new(),
            preview_qr: Vec::new(),
            preview_img_w: 1.0,
            preview_img_h: 1.0,
            preview_sel: [0.0; 4],
            preview_sel_active: false,
            preview_file_paths: Vec::new(),
            preview_file_idx: 0,
            preview_gallery: Vec::new(),
            preview_doc: None,
            preview_doc_path: String::new(),
            link_active: false,
            link_loading: false,
            link_title: String::new(),
            link_description: String::new(),
            link_url: String::new(),
            link_image: ImageData::empty(),
            link_favicon: ImageData::empty(),
            menu_visible: false,
            menu_index: -1,
            menu_rows: Vec::new(),
            list_width: 404.0,
            batch_label: String::new(),
            batch_mode: "Off".into(),
            batch_pinned: false,
            queue_view: false,
            queue_count: 0,
            notify_style: "System".into(),
            dark: true,
            ui_theme: "System".into(),
            ui_material: "Acrylic".into(),
            ui_layout: "List".into(),
            ui_density: "Standard".into(),
            ui_accent: 0x139493,
            footer_hint: String::new(),
            opacity: 1.0,
            phrase_edit_open: false,
            phrase_edit_preview: String::new(),
            phrase_edit_buffer: String::new(),
            text_edit_open: false,
            text_edit_buffer: String::new(),
            row_height_px: 40.0,
            visible_rows: 1,
            window_pinned: false,
            first_visible: 0,
            row_base: 0,
            total_count: 0,
            list_insert_id: 0,
            list_insert_text: String::new(),
        }
    }
}

/// GPUI 主弹窗的增量消息。全量帧走 Frame，方向键只改选中。
pub(crate) enum PopupMsg {
    Frame(PopupFrame),
    Hide,
    Selection {
        selected: i32,
        first_visible: i32,
        preview_active: bool,
        preview_loading: bool,
        preview_info: String,
    },
}

static POPUP_TX: std::sync::OnceLock<std::sync::mpsc::Sender<PopupMsg>> = std::sync::OnceLock::new();

pub(crate) fn install_popup_sender(tx: std::sync::mpsc::Sender<PopupMsg>) -> bool {
    POPUP_TX.set(tx).is_ok()
}

/// 一条应用内提示（GPUI 提示条绘制）。
pub(crate) struct ToastReq {
    pub title: String,
    pub body: String,
    pub progress: Option<f32>,
    pub is_error: bool,
    pub dark: bool,
    /// 与主弹窗同一套全局材质（Acrylic / Glass）。
    pub glass: bool,
    pub accent: u32,
}

pub(crate) enum ToastMsg {
    Show(ToastReq),
    Hide,
}

static TOAST_TX: std::sync::OnceLock<std::sync::mpsc::Sender<ToastMsg>> = std::sync::OnceLock::new();

pub(crate) fn install_toast_sender(tx: std::sync::mpsc::Sender<ToastMsg>) -> bool {
    TOAST_TX.set(tx).is_ok()
}

fn toast_renderer_on() -> bool {
    TOAST_TX.get().is_some()
}

/// 自检：不依赖业务动作，直接弹一条 GPUI 提示条。
pub(crate) fn toast_demo_gpui(error: bool, progress: Option<f32>, dark: bool) {
    let _ = publish_toast(ToastMsg::Show(ToastReq {
        title: if error { "操作失败".to_string() } else { "提示条自检".to_string() },
        body: if error {
            "写剪贴板失败：目标应用占用中（示例）".to_string()
        } else {
            "这是一条应用内通知，跟随光标所在屏".to_string()
        },
        progress,
        is_error: error,
        dark,
        glass: false,
        accent: 0x139493,
    }));
}
fn publish_toast(msg: ToastMsg) -> bool {
    match TOAST_TX.get() {
        Some(tx) => tx.send(msg).is_ok(),
        None => false,
    }
}

pub(crate) fn popup_renderer_on() -> bool {
    POPUP_TX.get().is_some()
}

fn publish_popup(msg: PopupMsg) {
    if let Some(tx) = POPUP_TX.get() {
        let _ = tx.send(msg);
    }
}

fn frame_of(bundle: UiBundle) -> PopupFrame {
    PopupFrame {
        show: bundle.show,
        reposition: bundle.reposition,
        anchor_x: bundle.anchor_x,
        anchor_y: bundle.anchor_y,
        width: bundle.width,
        height: bundle.height,
        rows: bundle
            .rows
            .into_iter()
            .map(|row| PopupRow {
                id: row.id,
                kind: row.kind,
                index_label: row.index_label,
                preview: row.preview,
                hit_pre: row.hit_pre,
                hit: row.hit,
                hit_post: row.hit_post,
                sub: row.sub,
                time_ago: row.time_ago,
                idx: row.idx,
                thumb: row.thumb,
                has_thumb: row.has_thumb,
                picked: row.picked,
                queue_pos: row.queue_pos,
                current: row.current,
                pending_delete: row.pending_delete,
            })
            .collect(),
        selected: bundle.selected,
        search_active: bundle.search_active,
        search_text: bundle.search_text,
        query_sel: bundle.query_sel,
        search_count: bundle.search_count,
        vault_label: bundle.vault_label,
        vault_unlocked: bundle.vault_unlocked,
        vault_busy: bundle.vault_busy,
        vault_busy_label: bundle.vault_busy_label,
        filter_label: bundle.filter_label,
        vault_enabled: bundle.vault_enabled,
        item_count: bundle.item_count,
        preview_active: bundle.preview_active,
        preview_has_image: bundle.preview_has_image,
        preview_image: bundle.preview_image,
        preview_text: bundle.preview_text,
        preview_info: bundle.preview_info,
        preview_mono: bundle.preview_mono,
        preview_loading: bundle.preview_loading,
        preview_ocr_lines: bundle.preview_ocr_lines,
        preview_qr: bundle.preview_qr,
        preview_img_w: bundle.preview_img_w,
        preview_img_h: bundle.preview_img_h,
        preview_sel: bundle.preview_sel,
        preview_sel_active: bundle.preview_sel_active,
        preview_file_paths: bundle.preview_file_paths,
        preview_file_idx: bundle.preview_file_idx,
        preview_gallery: bundle.preview_gallery,
        preview_doc: bundle.preview_doc,
        preview_doc_path: bundle.preview_doc_path,
        link_active: bundle.link_active,
        link_loading: bundle.link_loading,
        link_title: bundle.link_title,
        link_description: bundle.link_description,
        link_url: bundle.link_url,
        link_image: bundle.link_image,
        link_favicon: bundle.link_favicon,
        menu_visible: bundle.menu_visible,
        menu_index: bundle.menu_index,
        menu_rows: bundle.menu_rows,
        list_width: bundle.list_width,
        batch_label: bundle.batch_label,
        queue_view: bundle.queue_view,
        queue_count: bundle.queue_count,
        notify_style: bundle.notify_style,
        batch_mode: bundle.batch_mode,
        batch_pinned: bundle.batch_pinned,
        dark: bundle.dark,
        ui_theme: bundle.ui_theme,
        ui_material: bundle.ui_material,
        ui_layout: bundle.ui_layout,
        ui_density: bundle.ui_density,
        ui_accent: bundle.ui_accent,
        footer_hint: bundle.footer_hint,
        opacity: bundle.opacity,
        phrase_edit_open: bundle.phrase_edit_open,
        phrase_edit_preview: bundle.phrase_edit_preview,
        phrase_edit_buffer: bundle.phrase_edit_buffer,
        text_edit_open: bundle.text_edit_open,
        text_edit_buffer: bundle.text_edit_buffer,
        row_height_px: bundle.row_height_px,
        visible_rows: bundle.visible_rows,
        window_pinned: bundle.window_pinned,
        first_visible: bundle.first_visible,
        row_base: bundle.row_base,
        total_count: bundle.total_count,
        list_insert_id: bundle.list_insert_id,
        list_insert_text: bundle.list_insert_text,
    }
}

struct UiBundle {
    rows: Vec<RowSource>,
    selected: i32,
    search_active: bool,
    search_text: String,
    /// 搜索框「整串选中」（Ctrl+A）：界面上要把整条搜索框画成选中态。
    query_sel: bool,
    search_count: String,
    vault_label: String,
    vault_unlocked: bool,
    vault_busy: bool,
    vault_busy_label: String,
    filter_label: String,
    /// 密码库总开关（关着时主窗底栏不画密码库入口）。
    vault_enabled: bool,
    item_count: String,
    width: f32,
    height: f32,
    show: bool,
    preview_active: bool,
    preview_has_image: bool,
    preview_image: ImageData,
    preview_text: String,
    preview_info: String,
    preview_mono: bool,
    preview_seq: u32,
    preview_loading: bool,
    preview_ocr_lines: Vec<OcrLineView>,
    preview_qr: Vec<clipx_ocr::qr::QrCode>,
    preview_img_w: f32,
    preview_img_h: f32,
    preview_sel: [f32; 4],
    preview_sel_active: bool,
    preview_file_paths: Vec<String>,
    preview_file_idx: usize,
    preview_gallery: Vec<ImageData>,
    preview_doc: Option<clipx_doc::RichDoc>,
    preview_doc_path: String,
    link_active: bool,
    link_loading: bool,
    link_title: String,
    link_description: String,
    link_url: String,
    link_image: ImageData,
    link_favicon: ImageData,
    menu_visible: bool,
    menu_index: i32,
    menu_rows: Vec<MenuEntry>,
    menu_position_keyboard: bool,
    list_width: f32,
    batch_label: String,
    batch_mode: String,
    /// 顶栏 FIFO/LIFO 分段被双击钉住。
    batch_pinned: bool,
    /// 队列视图开关 + 条目数（底栏胶囊用）。
    queue_view: bool,
    queue_count: i32,
    /// 通知方式："System" | "App"。
    notify_style: String,
    dark: bool,
    ui_theme: String,
    ui_material: String,
    ui_layout: String,
    ui_density: String,
    ui_accent: u32,
    footer_hint: String,
    /// 仅首次 show 时定位；后续刷新只 clamp，避免每次重算贴到鼠标。
    reposition: bool,
    anchor_x: i32,
    anchor_y: i32,
    opacity: f64,
    phrase_edit_open: bool,
    phrase_edit_preview: String,
    phrase_edit_buffer: String,
    text_edit_open: bool,
    text_edit_buffer: String,
    row_height_px: f32,
    /// 列表可视行数（`visible_rows()` 的同一份结果，底栏页码直接消费）。
    visible_rows: i32,
    window_pinned: bool,
    first_visible: i32,
    /// 切片基址（rows[k] 对应全局行 row_base+k）与全局总行数（滚动条用）。
    row_base: i32,
    total_count: i32,
    list_insert_id: i32,
    list_insert_text: String,
}

/// 弹窗 vault 状态（左下角按钮展示用；读存量不 spawn，与 VaultStatusReady 同源）。
fn vault_is_unlocked(state: &State) -> bool {
    state
        .settings_win
        .vault_status_for_plugin()
        .starts_with("已解锁")
}

fn ensure_preview_gallery(state: &mut State) -> Vec<ImageData> {
    const THUMB: u32 = 56;
    const CAP: usize = 32;
    let Some(p) = state.preview.as_ref() else {
        state.preview_gallery.clear();
        state.preview_gallery_key.clear();
        return Vec::new();
    };
    if p.file_paths.len() <= 1 {
        state.preview_gallery.clear();
        state.preview_gallery_key.clear();
        return Vec::new();
    }
    if state.preview_gallery_key == p.file_paths && !state.preview_gallery.is_empty() {
        return state.preview_gallery.clone();
    }
    // 与 file_paths 一一对齐：图片给缩略图，非图片/超出上限给空占位（UI 画扩展名角标）。
    let thumbs: Vec<ImageData> = p
        .file_paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            if i < CAP && clipx_core::path_looks_like_image(path) {
                decode_image_limited_path(path, THUMB)
            } else {
                ImageData::default()
            }
        })
        .collect();
    state.preview_gallery_key = p.file_paths.clone();
    state.preview_gallery = thumbs.clone();
    thumbs
}

fn ui_bundle(state: &mut State) -> UiBundle {
    clamp_first_visible(state);
    let preview_gallery = ensure_preview_gallery(state);
    let mut link_active = false;
    let mut link_title = String::new();
    let mut link_description = String::new();
    let mut link_url = String::new();
    let mut link_image = ImageData::empty();
    let mut link_favicon = ImageData::empty();
    if let Some(p) = state.preview.as_ref() {
        if !p.has_image && looks_like_link(&p.text) {
            link_active = true;
            if let Some(u) = crate::link_meta::normalize_url(&p.text) {
                link_url = u;
            }
            if let Some(m) = state.link_meta.as_ref() {
                link_title = m.title.clone();
                link_description = m.description.clone();
                if link_url.is_empty() {
                    link_url = m.url.clone();
                }
                if !m.image_path.is_empty() {
                    link_image = decode_image_limited_path(&m.image_path, 720);
                }
                if !m.favicon_path.is_empty() {
                    link_favicon = decode_image_limited_path(&m.favicon_path, 64);
                }
            }
        }
    }

    let (
        preview_active,
        preview_has_image,
        preview_image,
        preview_text,
        preview_info,
        preview_mono,
        preview_ocr_lines,
        preview_qr,
        preview_img_w,
        preview_img_h,
        preview_file_paths,
        preview_file_idx,
        preview_doc,
        preview_doc_path,
    ) = match state.preview.as_ref() {
        Some(p) => (
            state.preview_open,
            p.has_image,
            p.image.clone(),
            p.text.clone(),
            p.info.clone(),
            p.mono,
            p.ocr_lines.clone(),
            p.qr.clone(),
            p.image.w.max(1) as f32,
            p.image.h.max(1) as f32,
            p.file_paths.clone(),
            p.file_idx,
            p.preview_doc.clone(),
            p.preview_doc_path.clone(),
        ),
        None => (
            false,
            false,
            ImageData::default(),
            String::new(),
            String::new(),
            false,
            Vec::new(),
            Vec::new(),
            1.0,
            1.0,
            Vec::new(),
            0,
            None,
            String::new(),
        ),
    };
    let menu_index = if state.menu_open {
        state.menu_index
    } else {
        -1
    };
    let (phrase_preview, phrase_buf) = match state.phrase_edit.as_ref() {
        Some(e) => (truncate_preview(&e.content, 2), e.buffer.clone()),
        None => (String::new(), String::new()),
    };
    let (list_insert_id, list_insert_text) = match state.pending_list_insert.take() {
        Some((id, text)) => (id as i32, text),
        None => (0, String::new()),
    };
    let bundle = UiBundle {
        rows: {
            state.row_base = 0;
            state.row_end = state.items.len();
            build_rows(
                &state.items,
                &state.thumb_cache,
                &state.batch_queue,
                &state.settings,
                &state.query,
                state.selected,
                &state.sel_set,
                state.pending_delete,
                state.first_visible,
                0,
                state.queue_view,
            )
        },
        total_count: state.items.len() as i32,
        row_base: state.row_base as i32,
        selected: state.selected as i32,
        search_active: !state.query.is_empty(),
        search_text: state.query.clone(),
        query_sel: state.query_sel,
        search_count: crate::i18n::f1("{} 条结果", state.items.len()),
        vault_label: if !state.settings.vault_enabled {
            // 未启用时这颗不写「解锁」：它不是解锁动作，而是去启用的入口。
            crate::i18n::t("密码库").to_string()
        } else if vault_is_unlocked(state) {
            crate::i18n::t("已解锁").to_string()
        } else {
            crate::i18n::t("解锁").to_string()
        },
        vault_unlocked: vault_is_unlocked(state),
        vault_busy: state.vault_busy,
        vault_busy_label: state.vault_busy_label.clone(),
        filter_label: filter_label(state),
        vault_enabled: state.settings.vault_enabled,
        item_count: {
            let n = state.items.len();
            if n == 0 {
                String::new()
            } else {
                // 窗口模型下 items.len() 就是总行数（含未取槽位），页头直接报真实总数。
                let pinned = if state.browse.active {
                    state.browse.pinned
                } else {
                    state.items.iter().filter(|it| it.meta.pinned).count()
                };
                if pinned > 0 {
                    crate::i18n::f2("共 {} 项 · 固定 {} 项", n, pinned)
                } else {
                    crate::i18n::f1("共 {} 项", n)
                }
            }
        },
        // 主列表窗固定原宽；预览走 GPUI 独立浮层，不再把主窗撑开。
        // 平铺双列需要更宽的卡片面，对齐设计稿 ~604。
        width: {
            let base = popup_w(&state.settings);
            let w = if state.settings.ui_layout == "Tile" {
                base.max(580.0)
            } else {
                base
            };
            w + POPUP_CHROME * 2.0
        },
        height: {
            let auto = window_height(
                state.items.len(),
                search_takes_row(!state.query.is_empty()),
                state.settings.popup_max_height as f32,
                row_h(&state.settings),
            ) + POPUP_CHROME * 2.0;
            let raw = if state.settings.popup_height > 0.0 {
                (state.settings.popup_height as f32 + POPUP_CHROME * 2.0)
                    .clamp(WIN_MIN_H, 900.0 + POPUP_CHROME * 2.0)
            } else {
                auto
            };
            raw
        },
        show: false,
        preview_active,
        preview_has_image,
        preview_image,
        preview_text,
        preview_info,
        preview_mono,
        preview_seq: state.preview_seq,
        preview_loading: state.preview_loading,
        preview_ocr_lines,
        preview_qr,
        preview_sel: state.preview_sel.unwrap_or([0.0, 0.0, 0.0, 0.0]),
        preview_sel_active: state.preview_sel.is_some(),
        preview_img_w,
        preview_img_h,
        preview_file_paths,
        preview_file_idx,
        preview_gallery,
        preview_doc,
        preview_doc_path,
        link_active,
        link_loading: state.link_meta_loading,
        link_title,
        link_description,
        link_url,
        link_image,
        link_favicon,
        menu_visible: state.menu_open,
        menu_index,
        menu_rows: menu_entries(state),
        menu_position_keyboard: state.menu_keyboard_pending,
        list_width: popup_w(&state.settings).max(260.0),
        batch_label: batch_label(state),
        queue_view: state.queue_view,
        queue_count: state.batch_queue.len() as i32,
        notify_style: if state.settings.system_notify {
            "System".to_string()
        } else {
            "App".to_string()
        },
        batch_mode: state.settings.batch_mode.clone(),
        batch_pinned: state.settings.batch_pinned,
        dark: match state.settings.theme.as_str() {
            "Light" => false,
            "Dark" => true,
            _ => !crate::settings_win::system_uses_light(),
        },
        ui_theme: state.settings.theme.clone(),
        ui_material: state.settings.ui_material.clone(),
        ui_layout: state.settings.ui_layout.clone(),
        ui_density: state.settings.ui_density.clone(),
        ui_accent: crate::settings::parse_accent_hex(&state.settings.ui_accent),
        footer_hint: footer_hint(state),
        reposition: false,
        anchor_x: 0,
        anchor_y: 0,
        opacity: state.settings.popup_opacity,
        phrase_edit_open: state.phrase_edit.is_some(),
        phrase_edit_preview: phrase_preview,
        phrase_edit_buffer: phrase_buf,
        text_edit_open: state.text_edit.is_some(),
        text_edit_buffer: state
            .text_edit
            .as_ref()
            .map(|e| e.buffer.clone())
            .unwrap_or_default(),
        row_height_px: row_h(&state.settings),
        visible_rows: visible_rows(state) as i32,
        window_pinned: state.window_pinned,
        first_visible: state.first_visible as i32,
        list_insert_id,
        list_insert_text,
    };
    state.menu_keyboard_pending = false;
    bundle
}

fn push_ui(state: &mut State) {
    publish_popup(PopupMsg::Frame(frame_of(ui_bundle(state))));
}

/// 只推列表选中 + 预览加载壳（零像素上传，选中必须跟手）。
fn push_selection_only(state: &State) {
    let info = state
        .preview
        .as_ref()
        .map(|p| p.info.clone())
        .unwrap_or_else(|| "加载中…".into());
    publish_popup(PopupMsg::Selection {
        selected: state.selected as i32,
        first_visible: state.first_visible as i32,
        preview_active: state.preview_open,
        preview_loading: state.preview_loading,
        preview_info: info,
    });
}

/// 方向键同页：预览开着时走 push_selection_only；否则全量推。
fn push_preview_ui(state: &mut State) {
    if state.preview_open {
        push_selection_only(state);
    } else {
        push_ui(state);
    }
}

/// 只刷新预览区加载壳（多图切图等，不改列表选中）。
fn push_preview_loading_shell(state: &State) {
    let info = state
        .preview
        .as_ref()
        .map(|p| p.info.clone())
        .unwrap_or_else(|| "加载中…".into());
    publish_popup(PopupMsg::Selection {
        selected: state.selected as i32,
        first_visible: state.first_visible as i32,
        preview_active: true,
        preview_loading: state.preview_loading,
        preview_info: info,
    });
}

/// 预览像素就绪：GPUI 帧里已经带图，重推一帧即可。
fn push_preview_image(state: &mut State, _reset_zoom: bool) {
    push_ui(state);
}

/// 缩略图增量更新：GPUI 每帧自带缩略图，无需单独打补丁。
fn patch_row_thumbs(_patches: Vec<(usize, i64, ImageData)>) {}

fn build_rows(
    items: &[ListItem],
    thumbs: &HashMap<i64, ImageData>,
    queue: &[ItemId],
    settings: &Settings,
    query: &str,
    current: usize,
    sel_set: &BTreeSet<usize>,
    pending: Option<ItemId>,
    first_visible: usize,
    // 切片基址：items[j] 的全局行号 = base+j（序号/选中/高亮全按全局算）。
    base: usize,
    // 队列视图：角标改按「粘贴顺序」，FIFO/LIFO 切换时反显。
    queue_view: bool,
) -> Vec<RowSource> {
    let now = now_ms();
    // 查询小写串每刷新只算一次（split_hit 每行复用）。
    let ql = query.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .map(|(j, m)| {
            let i = base + j;
            if is_placeholder(m) {
                // 尚未取到的槽位：占位行（占高度、占序号，粘贴路径走不到它）。
                return RowSource {
                    id: ui_legacy_id(m),
                    kind: 5,
                    icon: "",
                    index_label: visible_index_label(i, first_visible),
                    preview: "…".to_string(),
                    hit_pre: String::new(),
                    hit: String::new(),
                    hit_post: String::new(),
                    sub: String::new(),
                    time_ago: String::new(),
                    thumb: ImageData::default(),
                    has_thumb: false,
                    idx: i as i32,
                    picked: row_picked(current, sel_set, i),
                    queue_pos: 0,
                    current: false,
                    pending_delete: false,
                };
            }
            let meta = &m.meta;
            // 角标一律表示「粘贴顺序」：
            // FIFO = 入队号；LIFO = 反显（最后追加的显示 1，它是下一条要贴的）。
            // 主列表与队列视图保持一致，避免两个视图数字含义不同。
            let _ = queue_view;
            let qpos: Option<usize> = queue.iter().position(|id| *id == m.id).map(|p| {
                if settings.batch_mode == "Lifo" {
                    queue.len() - p
                } else {
                    p + 1
                }
            });
            let index_label = visible_index_label(i, first_visible);
            let mut sub = kind_sub(m, settings);
            let mut preview_src = meta.preview.clone();
            if meta.kind == EntryKind::Files {
                let (names, n) = clipx_core::files_list_parts(&meta.preview);
                preview_src = names;
                if n > 1 {
                    let tag = crate::i18n::f1("{} 个文件", n);
                    sub = if sub.is_empty() {
                        tag
                    } else {
                        format!("{tag} · {sub}")
                    };
                }
            }
            // 队列序号改由行内圆形角标展示（见 PopupRow.queue_pos），不再塞进副标题。
            let preview = truncate_preview(&preview_src, settings.preview_max_lines);
            let (hit_pre, hit, hit_post) = split_hit(&preview, &ql);
            // 有查询、这行却一处都高亮不出来 ⇒ 命中的是正文/OCR（DB 侧 pinyin_blob
            // 与 FTS 覆盖全文，preview 只截了开头）。不说明的话这行看着就像误报。
            if !ql.is_empty() && hit.is_empty() {
                if !sub.is_empty() {
                    sub.push_str(" · ");
                }
                sub.push_str("正文命中");
            }
            let near = i.abs_diff(first_visible) <= ROW_OVERSCAN + 32;
            let thumb = if near {
                thumbs.get(&meta.id).cloned().unwrap_or_default()
            } else {
                ImageData::default()
            };
            let has_thumb = near && thumbs.get(&meta.id).is_some_and(|t| t.w > 0);
            let is_phrase = matches!(m.id, ItemId::Ext(..));
            RowSource {
                id: ui_legacy_id(m),
                kind: if is_phrase {
                    4
                } else {
                    meta.kind.as_i64() as i32
                },
                icon: if is_phrase {
                    "⚡"
                } else {
                    kind_icon(meta.kind)
                },
                index_label,
                preview,
                hit_pre,
                hit,
                hit_post,
                sub,
                time_ago: if is_phrase {
                    String::new()
                } else {
                    time_ago(meta.created_ms, now)
                },
                thumb,
                has_thumb,
                idx: i as i32,
                picked: row_picked(current, sel_set, i),
                queue_pos: qpos.map(|p| p as i32).unwrap_or(0),
                current: i == current,
                pending_delete: pending == Some(m.id),
            }
        })
        .collect()
}

fn kind_icon(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Text => "📝",
        EntryKind::Image => "🖼️",
        EntryKind::Files => "📁",
        EntryKind::RichText => "📝",
    }
}

fn kind_sub(item: &ListItem, settings: &Settings) -> String {
    let meta = &item.meta;
    if let Some(idx) = phrase_idx(item.id) {
        return settings
            .phrases
            .get(idx)
            .map(|p| format!("短语 · {}", p.phrase))
            .unwrap_or_else(|| "短语".to_string());
    }
    let mut parts = Vec::new();
    if meta.pinned {
        parts.push("已置顶".into());
    }
    if !meta.source_app.is_empty() {
        parts.push(meta.source_app.clone());
    }
    parts.join(" · ")
}

/// 当前类型键：与 `apply_filter_set` 的入参同一套取值（all/text/code/image/link/color/files/phrase）。
/// Tab 轮换与顶栏筛选文案都从它出，确保「按 Tab 走到的档」和「菜单点到的档」是同一套。
fn filter_kind(state: &State) -> String {
    if state.phrase_only {
        return "phrase".into();
    }
    if let Some(k) = state.soft_filter {
        return k.into();
    }
    match state.filter {
        None => "all".into(),
        Some(EntryKind::Text | EntryKind::RichText) => "text".into(),
        Some(EntryKind::Image) => "image".into(),
        Some(EntryKind::Files) => "files".into(),
    }
}

fn filter_label(state: &State) -> String {
    if state.phrase_only {
        return "短语".into();
    }
    if let Some(src) = state.source_filter.as_deref() {
        return format!("来源 · {src}");
    }
    match state.soft_filter {
        Some("code") => return "代码".into(),
        Some("link") => return "链接".into(),
        Some("color") => return "颜色".into(),
        _ => {}
    }
    match state.filter {
        None => "全部".into(),
        Some(EntryKind::Text | EntryKind::RichText) => "文本".into(),
        Some(EntryKind::Image) => "图片".into(),
        Some(EntryKind::Files) => "文件".into(),
    }
}

/// 类型筛选的轮换顺序：与类型菜单里的八项完全同序。
///
/// 以前 Tab 只走四档（全部 → 文本 → 图片 → 文件），代码/链接/颜色/短语
/// 必须点开底栏类型菜单才到得了——同一条「换一种类型看」的动作被劈成两种入口，
/// 文案还得解释"另外四项请去菜单点"。现在 Tab 一次走完八档。
const FILTER_CYCLE: &[&str] = &[
    "all", "text", "code", "image", "link", "color", "files", "phrase",
];

/// Tab 的下一个类型（未知键按「全部」起算，保证第一下一定从全部开始）。
fn next_filter_kind(cur: &str) -> &'static str {
    let i = FILTER_CYCLE.iter().position(|k| *k == cur).unwrap_or(0);
    FILTER_CYCLE[(i + 1) % FILTER_CYCLE.len()]
}

/// GPUI 搜索条一直占 40px；Slint 只在有查询时画出来。
/// 口径不一致时，空查询和打字会差整整一条，窗口高度跟着跳。
fn search_takes_row(query_active: bool) -> bool {
    query_active || popup_renderer_on()
}

fn window_height(rows: usize, search: bool, max_h: f32, row_h: f32) -> f32 {
    let max_h = max_h.clamp(WIN_MIN_H, 900.0);
    let chrome = HEADER_H + FOOTER_H + if search { SEARCH_H } else { 0.0 };
    let content = (rows as f32 * row_h).min(max_h - chrome).max(0.0);
    (chrome + content).clamp(WIN_MIN_H, max_h)
}

fn row_h(s: &Settings) -> f32 {
    let n = s.preview_max_lines.clamp(1, 10);
    let base = (ROW_H + (n as f32 - 1.0) * 16.0).min(92.0);
    match s.ui_density.as_str() {
        "Compact" => (base * 0.88).max(36.0),
        "Relaxed" => (base * 1.18).min(110.0),
        _ => base,
    }
}

/// 弹窗右上角外观菜单写回 settings；非法值返回 false。
fn apply_appearance_pref(s: &mut Settings, key: &str, value: &str) -> bool {
    match key {
        "theme" => {
            if !["Light", "Dark", "System"].contains(&value) {
                return false;
            }
            s.theme = value.to_string();
            true
        }
        "material" => {
            if !["Acrylic", "Glass"].contains(&value) {
                return false;
            }
            s.ui_material = value.to_string();
            true
        }
        "layout" => {
            if !["List", "Tile"].contains(&value) {
                return false;
            }
            s.ui_layout = value.to_string();
            true
        }
        "density" => {
            if !["Compact", "Standard", "Relaxed"].contains(&value) {
                return false;
            }
            s.ui_density = value.to_string();
            true
        }
        "notify_style" => {
            if !["System", "App"].contains(&value) {
                return false;
            }
            s.system_notify = value == "System";
            true
        }
        "accent" => {
            let hex = crate::settings::parse_accent_hex(value);
            s.ui_accent = format!("#{hex:06X}");
            true
        }
        "opacity" => {
            let Ok(v) = value.parse::<f64>() else {
                return false;
            };
            s.popup_opacity = v.clamp(0.4, 1.0);
            true
        }
        _ => false,
    }
}

/// 类型菜单点选：all / text / code / image / link / color / files / phrase。
fn apply_filter_set(state: &mut State, kind: &str) {
    state.source_filter = None;
    // 软过滤条件变了，会话缓存作废，避免旧 kind 结果被复用。
    state.search_session = SearchSession::default();
    match kind {
        "text" => {
            state.phrase_only = false;
            state.soft_filter = None;
            state.filter = Some(EntryKind::Text);
        }
        "code" => {
            state.phrase_only = false;
            state.soft_filter = Some("code");
            state.filter = Some(EntryKind::Text);
        }
        "link" => {
            state.phrase_only = false;
            state.soft_filter = Some("link");
            state.filter = Some(EntryKind::Text);
        }
        "color" => {
            state.phrase_only = false;
            state.soft_filter = Some("color");
            state.filter = Some(EntryKind::Text);
        }
        "image" => {
            state.phrase_only = false;
            state.soft_filter = None;
            state.filter = Some(EntryKind::Image);
        }
        "files" => {
            state.phrase_only = false;
            state.soft_filter = None;
            state.filter = Some(EntryKind::Files);
        }
        "phrase" => {
            state.phrase_only = true;
            state.soft_filter = None;
            state.filter = None;
        }
        _ => {
            // all / 未知值 → 全部
            state.phrase_only = false;
            state.soft_filter = None;
            state.filter = None;
        }
    }
}

/// 底栏三段点选：Off / Fifo / Lifo（也接受中文别名）。
fn apply_batch_set(
    state: &mut State,
    deps: &LogicDeps,
    mode: &str,
) {
    let next = match mode {
        "Fifo" | "FIFO" | "fifo" => "Fifo",
        "Lifo" | "LIFO" | "lifo" => "Lifo",
        _ => "Off",
    };
    if state.settings.batch_mode == next {
        return;
    }
    let before = state.settings.batch_mode.clone();
    state.settings.batch_mode = next.to_string();
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "mode_debug.log",
        &format!("batch-set {before} -> {next} (request={mode})"),
    );
    if next == "Off" {
        state.batch_queue.clear();
    }
    // 单击改模式 = 放弃钉住（钉住只属于双击选定的那个模式）。
    state.settings.batch_pinned = false;
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    crate::settings_win::set_last_mode(&state.settings.batch_mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    if state.visible {
        push_ui(state);
    }
    queue_hud_sync(state);
}

/// 双击分段的目标状态（纯函数便于单测）：返回 (模式, 是否钉住)；None = 非法请求（Off 不能钉）。
/// 再双击当前已钉住的那一段 = 取消钉住（模式不变）。
fn batch_pin_target(pinned: bool, current: &str, req: &str) -> Option<(&'static str, bool)> {
    let next = match req {
        "Fifo" | "FIFO" | "fifo" => "Fifo",
        "Lifo" | "LIFO" | "lifo" => "Lifo",
        _ => return None,
    };
    let unpin = pinned && current == next;
    Some((next, !unpin))
}

/// 双击顶栏 FIFO/LIFO 分段：钉住该模式（模式常驻、HUD 0 条也常显）；再双击同一段取消。
fn apply_batch_pin(state: &mut State, deps: &LogicDeps, req: &str) {
    let Some((next, pinned)) =
        batch_pin_target(state.settings.batch_pinned, &state.settings.batch_mode, req)
    else {
        return;
    };
    let before = format!(
        "{} pinned={}",
        state.settings.batch_mode, state.settings.batch_pinned
    );
    state.settings.batch_mode = next.to_string();
    state.settings.batch_pinned = pinned;
    #[cfg(windows)]
    crate::win_popup::write_data_log(
        "mode_debug.log",
        &format!(
            "batch-pin {before} -> {} pinned={} (request={req})",
            state.settings.batch_mode, state.settings.batch_pinned
        ),
    );
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    crate::settings_win::set_last_mode(&state.settings.batch_mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    if state.visible {
        push_ui(state);
    }
    queue_hud_sync(state);
}

/// 底栏胶囊文案：空队只显模式，有队带计数；非批量模式显「普通」。
/// 抽成纯函数（只吃 mode + 队长），便于单测，避免为文案去搭整个 State。
fn batch_label_for(mode: &str, queue_len: usize) -> String {
    match mode {
        "Fifo" | "Lifo" => {
            let name = if mode == "Fifo" { "FIFO" } else { "LIFO" };
            if queue_len == 0 {
                name.into()
            } else {
                format!("{name} · {queue_len}")
            }
        }
        _ => "普通".into(),
    }
}

fn batch_label(state: &State) -> String {
    batch_label_for(&state.settings.batch_mode, state.batch_queue.len())
}

fn footer_hint(state: &State) -> String {
    if !state.notice.is_empty() {
        return state.notice.clone();
    }
    // 密码库通道：显式写明当前 Enter 口径（语义随打开路径，靠这里对齐预期）
    // + Alt+回车永远全填 + 分字段键。任一开关关着时 `bw ` 走普通检索，不提示。
    if state.settings.vault_enabled
        && state.settings.vault_search
        && vault_prefix(&state.query).is_some()
    {
        return if state.vault_autotype {
            "Enter全填(账号+密码) · Alt+Enter同 · Alt+1/2/3分字段".into()
        } else {
            "Enter填密码+验证码 · Alt+Enter全填 · Alt+1/2/3分字段".into()
        };
    }
    if state.window_pinned {
        return "已钉住 · 粘贴不关 · 点图钉取消".into();
    }
    if state.pending_delete.is_some() {
        return "再按 Del 确认删除 · Esc 取消".into();
    }
    let nsel = selected_count(state);
    if nsel > 1 {
        return format!("{nsel} 项已选 · Enter连贴");
    }
    let m = match state.settings.panel_key.as_str() {
        "Alt" => "Alt",
        "Win" => "Win",
        "CapsLock" => "Caps",
        _ => "Ctrl",
    };
    // Space 是双义的（空查询=预览，检索中=分词），底栏跟着当前状态说清楚。
    // 检索态下预览走 Ctrl+Space（Space 被分词符吃了）。
    let space = if state.query.is_empty() {
        "Space预览"
    } else {
        "Ctrl+Space预览"
    };
    format!("{m}+N快贴 · ↑↓选择 · ←→翻页 · Enter粘贴 · {space} · Del×2 · Alt菜单")
}

// ================= FileJump Picker (M5d) =================

fn fj_show(state: &mut State, deps: &LogicDeps, found: Option<isize>, auto_jump: bool) {
    // 新一次打开：首次读数视为对话框记忆目录，需等用户移动后才算「当前」。
    state.fj.folder_settled = false;
    state.fj.current_folder = None;
    let gen = {
        let fj = &mut state.fj;
        fj.gen += 1;
        fj.visible = true;
        fj.dialog = found.unwrap_or(0);
        fj.global_mode = found.is_none();
    fj.query.clear();
    fj.items.clear();
    fj.filtered.clear();
    fj.current_folder = None;
    fj.selected = 0;
    fj.pending_auto_jump = auto_jump && !fj.global_mode;
    fj.nav_auto = false;
    fj.navigating = false;
    fj.hint = "正在采集路径…".to_string();
    fj.shown_at = Some(std::time::Instant::now());
    fj.last_dlg_rect = found.and_then(crate::win_popup::dialog_rect);
    #[cfg(any(windows, target_os = "macos"))]
    {
        fj.follow_kill = crate::filejump::follow_spawn(deps.evt_tx.clone(), fj.dialog);
    }
    fj.gen
    };
    state.fj.kind = found.and_then(|d| {
        #[cfg(windows)]
        {
            clipx_filejump::dialog::win::classify_hwnd(d).ok()
        }
        // mac 只有系统 NSOpenPanel/NSSavePanel 一种（跳转统一走「前往文件夹」）。
        #[cfg(target_os = "macos")]
        {
            let _ = d;
            Some(clipx_filejump::DialogKind::System)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = d;
            None
        }
    });
    // 意图分流（挑文件 vs 挑文件夹）：决定检索是否收文件、确认时定位文件还是跳目录。
    state.fj.intent = found
        .map(|d| {
            #[cfg(windows)]
            {
                clipx_filejump::dialog::win::intent_of_hwnd(d)
            }
            #[cfg(target_os = "macos")]
            {
                crate::mac_filejump::intent_of(d)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = d;
                clipx_filejump::DialogIntent::Folders
            }
        })
        .unwrap_or_default();
    keyboard_hook::set_visible(true);
    crate::keyboard_hook::set_fj_picker(true);
    crate::keyboard_hook::set_fj_dialog(state.fj.dialog);
    crate::filejump::push_fj(
        &state.fj,
        true,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    let include_files = matches!(state.fj.intent, clipx_filejump::DialogIntent::Files);
    let file_exts = if include_files {
        clipx_filejump::inject::read_file_type_filter(state.fj.dialog)
    } else {
        Vec::new()
    };
    let req = crate::filejump::CollectReq {
        gen,
        query: String::new(),
        favorites: state.settings.filejump_favorites.clone(),
        recent: state.settings.filejump_recent.clone(),
        everything_enabled: false, // empty query: no Everything supplement yet
        engine: clipx_everything::Engine::parse(&state.settings.filejump_search_engine),
        dialog: state.fj.dialog,
        include_files,
        last_folder: state.settings.filejump_last.clone(),
        folder_settled: state.fj.folder_settled,
        file_exts,
    };
    crate::filejump::spawn_collect(deps.evt_tx.clone(), deps.gate.clone(), req);
    // 刚采集过目录，别让 poll tick 立刻再来一发注入。
    state.fj.folder_read_at = Some(std::time::Instant::now());
}

fn fj_hide(state: &mut State, deps: &LogicDeps) {
    state.fj.visible = false;
    state.fj.gen += 1; // drop in-flight background results
    state.fj.navigating = false;
    state.fj.pending_auto_jump = false;
    state.fj.nav_auto = false;
    state.fj.last_dlg_rect = None;
    #[cfg(any(windows, target_os = "macos"))]
    {
        crate::filejump::follow_stop(state.fj.follow_kill);
        state.fj.follow_kill = 0;
    }
    if !state.visible {
        keyboard_hook::set_visible(false);
    }
    crate::keyboard_hook::set_fj_picker(false);
    crate::keyboard_hook::set_fj_dialog(0);
    crate::filejump::hide_fj();
}

fn fj_apply_filter_inner(fj: &mut crate::filejump::FjState) {
    fj.filtered = crate::filejump::filter_items(&fj.items, &fj.query);
    if fj.fav_only {
        fj.filtered.retain(|&i| {
            fj.items
                .get(i)
                .map(|c| c.source == clipx_filejump::CandidateSource::Favorite)
                .unwrap_or(false)
        });
    }
    if fj.selected >= fj.filtered.len() {
        fj.selected = fj.filtered.len().saturating_sub(1);
    }
}

fn fj_apply_filter(state: &mut State) {
    fj_apply_filter_inner(&mut state.fj);
}

/// worker 回投：后台采集完成（Step 3a：原 `AppEvt::FjCollected` arm 整体搬家）。
fn fj_on_collected(
    state: &mut State,
    deps: &LogicDeps,
    gen: u64,
    items: Vec<clipx_filejump::Candidate>,
) {
    if !state.fj.visible || state.fj.gen != gen {
        return;
    }
    // 目录跟踪用对话框读数（Last 候选）；「当前」可能被提升成了管理器目录。
    state.fj.current_folder = items
        .iter()
        .find(|c| c.source == clipx_filejump::CandidateSource::Last)
        .map(|c| c.path.clone())
        .or_else(|| {
            items
                .iter()
                .find(|c| c.source == clipx_filejump::CandidateSource::Current)
                .map(|c| c.path.clone())
        });
    state.fj.base_items = items.clone();
    state.fj.items = items;
    fj_apply_filter(state);
    state.fj.selected = 0;
    state.fj.hint.clear();
    // 自动跳转：只跳「当前」这一行（管理器/用户明确目录），且不记为手动选择。
    if state.fj.pending_auto_jump {
        state.fj.pending_auto_jump = false;
        let target = state
            .fj
            .filtered
            .first()
            .and_then(|&i| state.fj.items.get(i))
            .filter(|c| c.source == clipx_filejump::CandidateSource::Current)
            .cloned();
        if target.is_none() {
            crate::filejump::fj_log("auto_jump: 首行不是「当前」，跳过");
        }
        if let Some(c) = target {
            if !state.fj.global_mode && state.fj.dialog != 0 {
                crate::filejump::fj_log(&format!("auto_jump: → {}", c.path));
                let kind = state.fj.kind.unwrap_or(clipx_filejump::DialogKind::System);
                state.fj.nav_auto = true;
                state.fj.navigating = true;
                state.fj.gen += 1;
                let gen = state.fj.gen;
                crate::filejump::spawn_navigate(
                    deps.evt_tx.clone(),
                    state.fj.dialog,
                    kind,
                    c.path,
                    state.settings.filejump_shell_inject,
                    gen,
                    c.is_file,
                );
                return;
            }
        }
    }
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

/// worker 回投：打字查询分阶段结果（Step 3a：原 `AppEvt::FjEvResults` arm 整体搬家）。
fn fj_on_ev_results(
    state: &mut State,
    deps: &LogicDeps,
    gen: u64,
    items: Vec<clipx_filejump::Candidate>,
) {
    if !state.fj.visible || state.fj.gen != gen {
        return;
    }
    let sel_path = state
        .fj
        .filtered
        .get(state.fj.selected)
        .and_then(|&i| state.fj.items.get(i))
        .map(|c| c.path.clone());
    let keep = state.fj.current_folder.as_deref();
    // 全盘结果整体替换；**本地子项必须留下**。
    //
    // 旧实现在这里把 `Current` 来源除「当前目录本身」外全删了，
    // 但 `list_child_items` 产出的当前目录命中也是 `Current` ——
    // 于是全盘结果一到，刚上屏的本地命中就被清空，
    // 用户看到的只剩全盘结果（「当前路径排前面」消失，2026-10-23）。
    state.fj.items.retain(|c| {
        !matches!(
            c.source,
            clipx_filejump::CandidateSource::Everything | clipx_filejump::CandidateSource::Local
        )
    });
    let mut seen: std::collections::HashSet<String> = state
        .fj
        .items
        .iter()
        .map(|c| c.path.to_lowercase())
        .collect();
    let mut children = Vec::new();
    let mut ev = Vec::new();
    for c in items {
        if !seen.insert(c.path.to_lowercase()) {
            continue;
        }
        match c.source {
            clipx_filejump::CandidateSource::Current => children.push(c),
            clipx_filejump::CandidateSource::Everything | clipx_filejump::CandidateSource::Local => {
                ev.push(c)
            }
            _ => {}
        }
    }
    let insert_at = state
        .fj
        .items
        .iter()
        .position(|c| {
            c.source == clipx_filejump::CandidateSource::Current
                && keep.map(|k| k.eq_ignore_ascii_case(&c.path)).unwrap_or(false)
        })
        .map(|i| i + 1)
        .unwrap_or(0);
    state.fj.items.splice(insert_at..insert_at, children);
    // 全盘补充结果按跳转确认次数排（常去的排前，稳定排序保原序）。
    // 当前目录子项保持位置语义，收藏手动序、最近时间序都不动。
    if !ev.is_empty() {
        let counts = &state.settings.filejump_confirm_counts;
        let lowered: std::collections::HashMap<String, i64> = counts
            .iter()
            .map(|(k, v)| (k.to_lowercase(), *v))
            .collect();
        let count_of = |c: &clipx_filejump::Candidate| -> i64 {
            let key = if c.is_file {
                std::path::Path::new(&c.path)
                    .parent()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default()
            } else {
                c.path.to_lowercase()
            };
            lowered.get(&key).copied().unwrap_or(0)
        };
        ev.sort_by_key(|c| std::cmp::Reverse(count_of(c)));
    }
    state.fj.items.extend(ev);
    fj_apply_filter(state);
    // 选中跟随原条目。
    if let Some(p) = sel_path {
        if let Some(pos) = state
            .fj
            .filtered
            .iter()
            .position(|&i| state.fj.items.get(i).map(|c| c.path == p).unwrap_or(false))
        {
            state.fj.selected = pos;
        } else {
            state.fj.selected = 0;
        }
    }
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

/// worker 回投：后台回读对话框当前目录（Step 3a：原 `AppEvt::FjFolder` arm 整体搬家）。
fn fj_on_folder(
    state: &mut State,
    deps: &LogicDeps,
    dialog: isize,
    folder: Option<String>,
) {
    if !state.fj.visible || dialog == 0 || dialog != state.fj.dialog {
        return;
    }
    state.fj.folder_read_at = Some(std::time::Instant::now());
    let old_folder = state.fj.current_folder.clone();
    let changed = match (&folder, &state.fj.current_folder) {
        (Some(a), Some(b)) => !clipx_filejump::inject::paths_equal(a, b),
        (Some(_), None) => true,
        _ => false,
    };
    if changed {
        crate::filejump::fj_log(&format!(
            "folder: {} → {:?}",
            state.fj.current_folder.as_deref().unwrap_or("-"),
            folder
        ));
    }
    state.fj.current_folder = folder.clone();
    // 目录变了：只有用户手动移动过（settled）才把「当前」改到新目录；
    // 首次打开阶段的读数抖动不得改写「当前」（否则 .ai_completion 会被改成 perfect）。
    if changed && state.fj.folder_settled {
        if let Some(newp) = folder.as_deref() {
            let old_l = old_folder.as_deref().map(|s| s.to_lowercase());
            let mut fix = |v: &mut Vec<clipx_filejump::Candidate>| {
                if let Some(o) = &old_l {
                    v.retain(|c| {
                        c.source != clipx_filejump::CandidateSource::Current
                            || c.path.eq_ignore_ascii_case(o)
                    });
                }
                if let Some(c) = v
                    .iter_mut()
                    .find(|c| c.source == clipx_filejump::CandidateSource::Current)
                {
                    c.path = newp.to_string();
                } else if !newp.is_empty() {
                    v.push(clipx_filejump::Candidate {
                        path: newp.to_string(),
                        alias: None,
                        source: clipx_filejump::CandidateSource::Current,
                        is_file: false,
                        name_hl: Vec::new(),
                    });
                }
            };
            fix(&mut state.fj.items);
            fix(&mut state.fj.base_items);
            fj_apply_filter(state);
            crate::filejump::push_fj(
                &state.fj,
                false,
                state.fj.dialog,
                theme_dark(&state.settings),
                theme_glass(&state.settings),
            );
        }
    }
    // 目录变了：如果已经在打字，立刻用新目录重跑一次补充查询；
    // 没在打字就只更新缓存（下次输入自然用新目录）。
    if changed && !state.fj.query.trim().is_empty() {
        state.fj.gen += 1;
        let gen = state.fj.gen;
        crate::filejump::spawn_ev_query(
            deps.evt_tx.clone(),
            gen,
            state.fj.query.clone(),
            state.fj.dialog,
            state.settings.filejump_everything_search,
            matches!(state.fj.intent, clipx_filejump::DialogIntent::Files),
            {
                let include_files =
                    matches!(state.fj.intent, clipx_filejump::DialogIntent::Files);
                if include_files {
                    clipx_filejump::inject::read_file_type_filter(state.fj.dialog)
                } else {
                    Vec::new()
                }
            },
            clipx_everything::Engine::parse(&state.settings.filejump_search_engine),
            folder,
        );
    }
}

/// worker 回投：后台导航完成（Step 3a：原 `AppEvt::FjNavigated` arm 整体搬家）。
fn fj_on_navigated(
    state: &mut State,
    deps: &LogicDeps,
    gen: u64,
    path: String,
    ok: bool,
    is_file: bool,
) {
    // 无条件复位 navigating：即使 gen 已过期（用户已继续打字），
    // 导航线程确实结束了，不能把「正在跳转…」卡在 UI 上。
    state.fj.navigating = false;
    let was_auto = state.fj.nav_auto;
    state.fj.nav_auto = false;
    if !state.fj.visible || state.fj.gen != gen {
        return;
    }
    if ok {
        // 跳转成功保留弹窗（对齐 WPF“单击条目只导航不关闭”），可继续跳。
        // 文件定位：最近/收藏按父目录记（它们是文件夹列表）。
        let folder = if is_file {
            std::path::Path::new(&path)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone())
        } else {
            path.clone()
        };
        if !was_auto {
        let mut recent: Vec<String> = state.settings.filejump_recent.clone();
        crate::filejump::push_recent(
            &deps.settings_path,
            &mut recent,
            &folder,
            state.settings.filejump_recent_max,
        );
        let n = state
            .settings
            .filejump_confirm_counts
            .entry(folder.clone())
            .or_insert(0);
        *n += 1;
        let cnt = *n;
        if cnt >= state.settings.filejump_auto_add_min {
            let already = state
                .settings
                .filejump_favorites
                .iter()
                .any(|f| f.path().eq_ignore_ascii_case(&folder));
            if !already {
                state
                    .settings
                    .filejump_favorites
                    .push(crate::settings::FolderFavorite::full(String::new(), folder.clone()));
            }
        }
        let _ = crate::settings::save(&deps.settings_path, &state.settings);
        }
        state.fj.hint = if is_file {
            // 只报文件名：全路径在窄底栏里必被截断，反而看不清定位到了什么。
            let name = std::path::Path::new(&path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            format!("已定位并选中：{name}")
        } else {
            format!("已跳转：{path}")
        };
        crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
        if was_auto {
            // 自动跳转后列表还停在旧目录：重采集一次，让列表跟着对话框走。
            state.fj.gen += 1;
            let gen = state.fj.gen;
            let include_files =
                matches!(state.fj.intent, clipx_filejump::DialogIntent::Files);
            let file_exts = if include_files {
                clipx_filejump::inject::read_file_type_filter(state.fj.dialog)
            } else {
                Vec::new()
            };
            let req = crate::filejump::CollectReq {
                gen,
                query: String::new(),
                favorites: state.settings.filejump_favorites.clone(),
                recent: state.settings.filejump_recent.clone(),
                everything_enabled: false,
                engine: clipx_everything::Engine::parse(
                    &state.settings.filejump_search_engine,
                ),
                dialog: state.fj.dialog,
                include_files,
                last_folder: state.settings.filejump_last.clone(),
                folder_settled: state.fj.folder_settled,
                file_exts,
            };
            crate::filejump::spawn_collect(deps.evt_tx.clone(), deps.gate.clone(), req);
            state.fj.folder_read_at = Some(std::time::Instant::now());
        }
    } else {
        state.fj.hint = "跳转失败（注入与键盘回退均未命中），换一条试试".to_string();
        crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    }
}

/// watcher 回投：对话框前台自动弹出（Step 3b：原 `AppEvt::FileJumpAuto` arm 整体搬家）。
fn fj_on_auto(state: &mut State, deps: &LogicDeps, d: isize) {
    if !state.settings.filejump_enabled || state.fj.visible || state.visible {
        return;
    }
    state.qf.end_if_active();
    // 自动弹出也自动跳「当前」（用户要求：打开就跳到资源管理器目录）。
    fj_show(state, deps, Some(d), true);
}

/// follow 回投：WinEvent 实时跟随重算 dock（Step 3b：原 `AppEvt::FjDialogMoved` arm 整体搬家）。
fn fj_on_dialog_moved(state: &mut State, deps: &LogicDeps) {
    // WinEvent 实时跟随：重算 dock（位置不变内部跳过）。
    // 对齐 WPF：手动拖拽的偏移在下一次 owner 移动时被 dock 重算覆盖。
    if state.fj.visible && state.fj.dialog != 0 {
        state.fj.last_dlg_rect = crate::win_popup::dialog_rect(state.fj.dialog);
        if !crate::win_popup::redock_picker(state.fj.dialog) {
            fj_hide(state, deps);
        }
    }
}

/// follow 回投：对话框销毁（Step 3b：原 `AppEvt::FjDialogGone` arm 整体搬家）。
fn fj_on_dialog_gone(state: &mut State, deps: &LogicDeps) {
    if state.fj.visible {
        fj_hide(state, deps);
    }
}

/// 用户触发：全局 Ctrl+G / 托盘 / 热键表切换 Picker（Step 3c：原 `AppEvt::FileJumpToggle` arm 整体搬家）。
fn fj_on_toggle(
    state: &mut State,
    deps: &LogicDeps,
) {
    if !state.settings.filejump_enabled {
        // 以前这里是裸 return：功能没开时点托盘「文件夹跳转」什么都不会发生，
        // 用户只会以为菜单坏了。至少要告诉他去哪儿开。
        notify_error(
            state,
            deps,
            "文件夹跳转未启用：设置 → 文件夹跳转 → 打开「启用文件夹跳转」",
        );
        return;
    }
    if state.fj.visible {
        let within = state
            .fj
            .last_hotkey_at
            .map(|t| t.elapsed() < Duration::from_millis(state.settings.filejump_show_delay_ms.max(400)))
            .unwrap_or(false);
        if within && !state.fj.filtered.is_empty() {
            fj_activate(state, deps);
        } else {
            fj_hide(state, deps);
        }
        return;
    }
    if state.visible {
        hide_popup(state);
    }
    state.qf.end_if_active();
    #[cfg(windows)]
    let found = clipx_filejump::dialog::win::resolve_from_foreground();
    #[cfg(target_os = "macos")]
    let found = crate::mac_filejump::resolve_from_foreground();
    #[cfg(not(any(windows, target_os = "macos")))]
    let found: Option<isize> = None;
    // 打开即跳「当前」（资源管理器目录）；只跳 Current，上次/收藏不动。
    fj_show(state, deps, found, true);
    state.fj.last_hotkey_at = Some(std::time::Instant::now());
}

/// 行动作：Picker 列表点击选中并跳转（Step 3c：原 `AppEvt::FjRowActivated` arm 整体搬家）。
fn fj_on_row(state: &mut State, deps: &LogicDeps, i: i32) {
    if state.fj.visible {
        let idx = i.max(0) as usize;
        if idx < state.fj.filtered.len() {
            state.fj.selected = idx;
            fj_activate(state, deps);
        }
    }
}

/// 行动作：搜索框 × → 清空查询并隐藏搜索行。
/// 行右键：记录作用行并打开菜单。
fn fj_on_menu_open(state: &mut State, deps: &LogicDeps, i: i32) {
    let idx = i.max(0) as usize;
    if idx >= state.fj.filtered.len() {
        return;
    }
    state.fj.menu_open = true;
    state.fj.menu_index = idx;
    state.fj.selected = idx;
    state.fj.menu_is_fav = state
        .fj
        .filtered
        .get(idx)
        .and_then(|&k| state.fj.items.get(k))
        .map(|c| c.source == clipx_filejump::CandidateSource::Favorite)
        .unwrap_or(false);
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

fn fj_on_menu_close(state: &mut State, deps: &LogicDeps) {
    if !state.fj.menu_open {
        return;
    }
    state.fj.menu_open = false;
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

fn fj_on_menu_toggle_fav(state: &mut State, deps: &LogicDeps) {
    state.fj.menu_open = false;
    fj_toggle_favorite(state, deps);
}

fn fj_on_copy_path(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    state.fj.menu_open = false;
    let Some(&idx) = state.fj.filtered.get(state.fj.menu_index) else {
        return;
    };
    let Some(path) = state.fj.items.get(idx).map(|c| c.path.clone()) else {
        return;
    };
    let Some(ctx) = clipboard else {
        notify_error(state, deps, "剪贴板不可用");
        return;
    };
    deps.gate.arm();
    if paste::write_text(ctx, &path).is_ok() {
        notify(state, deps, "已复制路径");
    } else {
        notify_error(state, deps, "复制失败");
    }
}

fn fj_on_clear_query(state: &mut State, deps: &LogicDeps) {
    if state.fj.query.is_empty() {
        return;
    }
    state.fj.query.clear();
    fj_refilter(state, deps, false);
}

fn fj_on_wheel(state: &mut State, deps: &LogicDeps, delta: i32) {
    if !state.fj.visible || delta == 0 {
        return;
    }
    let n = state.fj.filtered.len();
    if n == 0 {
        return;
    }
    let vis = n.min(crate::filejump::PAGE).max(1);
    let max_first = n.saturating_sub(vis);
    let new_first = (state.fj.first_visible as i32 + delta).clamp(0, max_first as i32) as usize;
    if new_first == state.fj.first_visible {
        return;
    }
    state.fj.first_visible = new_first;
    if state.fj.selected < new_first {
        state.fj.selected = new_first;
    } else if state.fj.selected >= new_first + vis {
        state.fj.selected = new_first + vis - 1;
    }
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    let _ = deps;
}

/// 行动作：Picker header 手动拖拽（Step 3c：原 `AppEvt::FjDragged` arm 整体搬家）。
fn fj_on_drag(state: &mut State, _deps: &LogicDeps, dx: f32, dy: f32) {
    if state.fj.visible {
        crate::filejump::drag_by(dx, dy);
    }
}

fn fj_refilter(state: &mut State, deps: &LogicDeps, ev_requery: bool) {
    let gen = {
        let fj = &mut state.fj;
        fj.gen += 1;
        // 清空查询 → 回到最初采集的列表（否则会残留上一次全盘搜索结果）。
        if fj.query.trim().is_empty() && !fj.base_items.is_empty() {
            fj.items = fj.base_items.clone();
        }
        fj_apply_filter_inner(fj);
        fj.selected = 0;
        fj.first_visible = 0;
        fj.hint.clear();
        fj.gen
    };
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    if ev_requery && !state.fj.query.trim().is_empty() {
        crate::filejump::spawn_ev_query(
            deps.evt_tx.clone(),
            gen,
            state.fj.query.clone(),
            state.fj.dialog,
            state.settings.filejump_everything_search,
            matches!(state.fj.intent, clipx_filejump::DialogIntent::Files),
            {
                let include_files =
                    matches!(state.fj.intent, clipx_filejump::DialogIntent::Files);
                if include_files {
                    clipx_filejump::inject::read_file_type_filter(state.fj.dialog)
                } else {
                    Vec::new()
                }
            },
            clipx_everything::Engine::parse(&state.settings.filejump_search_engine),
            state.fj.current_folder.clone(),
        );
    }
}

fn fj_activate(state: &mut State, deps: &LogicDeps) {
    let Some(&idx) = state.fj.filtered.get(state.fj.selected) else {
        return;
    };
    let Some(c) = state.fj.items.get(idx).cloned() else {
        return;
    };
    // 手动跳转打点：auto_sync 见到这个时间戳会退让 1.5s，别把用户刚选的目录覆盖掉。
    state.fj.last_manual_at = Some(std::time::Instant::now());
    if state.fj.global_mode || state.fj.dialog == 0 {
        // No dialog: open in Explorer + learn as recent.
        #[cfg(windows)]
        clipx_filejump::inject::win::open_in_explorer(&c.path);
        #[cfg(target_os = "macos")]
        if !crate::mac_filejump::open_in_finder(&c.path) {
            notify_error(state, deps, &format!("无法在 Finder 中打开：{}", c.path));
        }
        let mut recent = state.settings.filejump_recent.clone();
        crate::filejump::push_recent(
            &deps.settings_path,
            &mut recent,
            &c.path,
            state.settings.filejump_recent_max,
        );
        fj_hide(state, deps);
        return;
    }
    // 手动跳转：此后读数才算「当前」。
    state.fj.folder_settled = true;
    // 手动选择才算「上次保存目录」（自动同步/自动跳不写）。
    {
        let mut recent = state.settings.filejump_recent.clone();
        crate::filejump::push_recent(
            &deps.settings_path,
            &mut recent,
            &c.path,
            state.settings.filejump_recent_max,
        );
        state.settings.filejump_recent = recent.clone();
        state.settings.filejump_last = c.path.clone();
    }
    let kind = state.fj.kind.unwrap_or(clipx_filejump::DialogKind::System);
    state.fj.nav_auto = false;
    state.fj.navigating = true;
    state.fj.gen += 1;
    let gen = state.fj.gen;
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    crate::filejump::spawn_navigate(
        deps.evt_tx.clone(),
        state.fj.dialog,
        kind,
        c.path,
        state.settings.filejump_shell_inject,
        gen,
        c.is_file,
    );
}

fn fj_toggle_favorite(state: &mut State, deps: &LogicDeps) {
    use clipx_filejump::CandidateSource;
    let Some(&idx) = state.fj.filtered.get(state.fj.selected) else {
        return;
    };
    let Some(path) = state.fj.items.get(idx).map(|c| c.path.clone()) else {
        return;
    };
    let mut favs = state.settings.filejump_favorites.clone();
    let removed = favs
        .iter()
        .any(|f| f.path().to_lowercase() == path.to_lowercase());
    if removed {
        favs.retain(|f| f.path().to_lowercase() != path.to_lowercase());
        state.fj.hint = "已从收藏移除".to_string();
    } else {
        favs.push(crate::settings::FolderFavorite::full(String::new(), path.clone()));
        state.fj.hint = "已加入收藏".to_string();
    }
    // 关键：内存里的 settings 也要更新，否则下次采集又把旧列表读回来。
    state.settings.filejump_favorites = favs.clone();
    crate::filejump::persist_lists(
        &deps.settings_path,
        &favs,
        &state.settings.filejump_recent,
        state.settings.filejump_recent_max,
    );
    // 就地更新候选，让标签/顺序立刻反映（不等下次重新采集）。
    let same = |c: &clipx_filejump::Candidate| c.path.eq_ignore_ascii_case(&path);
    if removed {
        state
            .fj
            .items
            .retain(|c| !(c.source == CandidateSource::Favorite && same(c)));
        state
            .fj
            .base_items
            .retain(|c| !(c.source == CandidateSource::Favorite && same(c)));
    } else if !state
        .fj
        .items
        .iter()
        .any(|c| c.source == CandidateSource::Favorite && same(c))
    {
        let mut c = clipx_filejump::Candidate {
            path: path.clone(),
            alias: None,
            source: CandidateSource::Favorite,
            is_file: false,
            name_hl: Vec::new(),
        };
        // 已有同路径候选（当前目录子项/最近）→ 只改来源；否则插到最前。
        if let Some(existing) = state.fj.items.iter_mut().find(|c| same(c)) {
            existing.source = CandidateSource::Favorite;
        } else {
            state.fj.items.insert(0, c.clone());
        }
        if let Some(existing) = state.fj.base_items.iter_mut().find(|c| same(c)) {
            existing.source = CandidateSource::Favorite;
        } else {
            state.fj.base_items.insert(0, c);
        }
    }
    let f = crate::filejump::filter_items(&state.fj.items, &state.fj.query);
    state.fj.filtered = f;
    if state.fj.selected >= state.fj.filtered.len() {
        state.fj.selected = state.fj.filtered.len().saturating_sub(1);
    }
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

fn fj_remove_selected(state: &mut State, deps: &LogicDeps) {
    use clipx_filejump::CandidateSource;
    let Some(&idx) = state.fj.filtered.get(state.fj.selected) else {
        return;
    };
    let Some(c) = state.fj.items.get(idx).cloned() else {
        return;
    };
    let removed = match c.source {
        CandidateSource::Favorite => {
            let mut favs = state.settings.filejump_favorites.clone();
            favs.retain(|f| f.path().to_lowercase() != c.path.to_lowercase());
            crate::filejump::persist_lists(
                &deps.settings_path,
                &favs,
                &state.settings.filejump_recent,
                state.settings.filejump_recent_max,
            );
            state.fj.hint = "已从收藏移除".to_string();
            true
        }
        CandidateSource::Recent => {
            let mut recent = state.settings.filejump_recent.clone();
            recent.retain(|f| f.to_lowercase() != c.path.to_lowercase());
            crate::filejump::persist_lists(
                &deps.settings_path,
                &state.settings.filejump_favorites,
                &recent,
                state.settings.filejump_recent_max,
            );
            state.fj.hint = "已从最近移除".to_string();
            true
        }
        _ => false,
    };
    if removed {
        state.fj.items.remove(idx);
        state.fj.base_items.retain(|b| !b.path.eq_ignore_ascii_case(&c.path));
        state.fj.filtered = crate::filejump::filter_items(&state.fj.items, &state.fj.query);
        state.fj.selected = state
            .fj
            .selected
            .min(state.fj.filtered.len().saturating_sub(1));
        crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
    }
}

fn fj_scroll_page(state: &mut State, deps: &LogicDeps, direction: i32) {
    let n = state.fj.filtered.len();
    if n == 0 {
        return;
    }
    let vis = n.min(8).max(1);
    let rel = state.fj.selected.saturating_sub(state.fj.first_visible);
    let max_first = n.saturating_sub(vis);
    let new_first = (state.fj.first_visible as i32 + direction * 8).clamp(0, max_first as i32) as usize;
    state.fj.first_visible = new_first;
    state.fj.selected = (new_first + rel).min(n - 1);
    crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
}

fn fj_ensure_visible(fj: &mut crate::filejump::FjState) {
    let n = fj.filtered.len();
    if n == 0 {
        fj.first_visible = 0;
        return;
    }
    let vis = n.min(8).max(1);
    if fj.selected < fj.first_visible {
        fj.first_visible = fj.selected;
    } else if fj.selected >= fj.first_visible + vis {
        fj.first_visible = fj.selected + 1 - vis;
    }
    let max_first = n.saturating_sub(vis);
    if fj.first_visible > max_first {
        fj.first_visible = max_first;
    }
}

fn fj_key(k: KeyEvt, state: &mut State, deps: &LogicDeps) {
    let n = state.fj.filtered.len();
    match k {
        KeyEvt::Esc => {
            if state.fj.menu_open {
                state.fj.menu_open = false;
                crate::filejump::push_fj(
                    &state.fj,
                    false,
                    state.fj.dialog,
                    theme_dark(&state.settings),
                    theme_glass(&state.settings),
                );
                return;
            }
            if !state.fj.query.is_empty() {
                state.fj.query.clear();
                fj_refilter(state, deps, false);
            } else {
                fj_hide(state, deps);
            }
        }
        KeyEvt::Enter => fj_activate(state, deps),
        KeyEvt::Up => {
            if n > 0 {
                state.fj.selected = state.fj.selected.saturating_sub(1);
                fj_ensure_visible(&mut state.fj);
                crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
            }
        }
        KeyEvt::Down => {
            if n > 0 {
                state.fj.selected = (state.fj.selected + 1).min(n - 1);
                fj_ensure_visible(&mut state.fj);
                crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
            }
        }
        KeyEvt::PgUp | KeyEvt::Left => {
            if n > 0 {
                fj_scroll_page(state, deps, -1);
            }
        }
        KeyEvt::PgDn | KeyEvt::Right => {
            if n > 0 {
                fj_scroll_page(state, deps, 1);
            }
        }
        KeyEvt::QuickNum(d) => {
            if let Some(sel) = index_of_display(d, state.fj.first_visible, n) {
                state.fj.selected = sel;
                fj_activate(state, deps);
            }
        }
        KeyEvt::Home => {
            state.fj.selected = 0;
            state.fj.first_visible = 0;
            crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
        }
        KeyEvt::End => {
            if n > 0 {
                state.fj.selected = n - 1;
                fj_ensure_visible(&mut state.fj);
                crate::filejump::push_fj(
        &state.fj,
        false,
        state.fj.dialog,
        theme_dark(&state.settings),
        theme_glass(&state.settings),
    );
            }
        }
        KeyEvt::Backspace => {
            if state.fj.query.pop().is_some() {
                fj_refilter(state, deps, true);
            }
        }
        KeyEvt::Delete => fj_remove_selected(state, deps),
        KeyEvt::Menu | KeyEvt::PinToggle => fj_toggle_favorite(state, deps),
        KeyEvt::QuickTab => {
            state.fj.fav_only = !state.fj.fav_only;
            fj_refilter(state, deps, false);
        }
        KeyEvt::Char(c) => {
            if state.fj.query.chars().count() < 64 {
                state.fj.query.push(c);
                fj_refilter(state, deps, true);
            }
        }
        KeyEvt::Digit(d) => {
            if state.fj.query.chars().count() < 64 {
                state.fj.query.push((b'0' + d) as char);
                fj_refilter(state, deps, true);
            }
        }
        KeyEvt::Space => {
            if state.fj.query.chars().count() < 64 {
                state.fj.query.push(' ');
                fj_refilter(state, deps, true);
            }
        }
        _ => {}
    }
}

// ================= 设置应用（Phase A）=================

/// 保存成功后生效：写盘已在 handle_save 前完成（settings::save），
/// 此处更新真相源 + 全部副作用（热键重注册/自启/钩子开关/策略/watcher/托盘）。
/// 即时生效扇出（全即时语义的另一半：改 live 设置 + 落盘后调这里）。
/// 原 `apply_settings`（草稿保存路径）已随旧窗删除；副作用部分原样保留，
/// 调用方只需先改字段再落盘。
/// `vault_exe` 对照的是会话现用路径（UI 不改它，恒相等，分支留作保险）。
/// 返回 Some(err) = 开机自启注册失败（调用方 toast 提示）。
/// MCP 设置页动作：重启服务 / 一键写入或复制各 Agent 客户端配置。
fn mcp_action(state: &mut State, deps: &LogicDeps, key: &str) {
    if key == "mcp-retry" {
        if !state.settings.mcp_enabled {
            return;
        }
        let err = crate::mcp::restart_settings(
            deps.store.clone(),
            true,
            state.settings.mcp_port,
            &state.settings.mcp_token,
        );
        match err {
            None => {
                let url = crate::mcp::http_url(state.settings.mcp_port);
                notify(
                    state,
                    deps,
                    crate::i18n::fill(
                        "MCP 服务已重启：{url}（仅本机可访问）",
                        &[("{url}", &url)],
                    ),
                );
            }
            Some(e) => notify_error(
                state,
                deps,
                crate::i18n::fill("MCP 服务重启失败：{err}", &[("{err}", &e)]),
            ),
        }
        push_plugin(state, deps);
        return;
    }
    let Some(client) = crate::mcp::ClientId::from_action_key(key) else {
        return;
    };
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let es = e.to_string();
            notify_error(
                state,
                deps,
                crate::i18n::fill(
                    "无法定位当前 clipx 程序路径：{err}",
                    &[("{err}", &es)],
                ),
            );
            return;
        }
    };
    let outcome = crate::mcp::apply_client(
        client,
        &exe,
        state.settings.mcp_port,
        &state.settings.mcp_token,
    );
    let label = crate::i18n::tf(client.label());
    match outcome {
        Ok(crate::mcp::ApplyOutcome::Written { path, created }) => {
            let path_s = path.to_string_lossy().into_owned();
            let template = if created {
                "已创建 {client} 配置：{path}。重启 {client} 后即可使用。"
            } else {
                "已更新 {client} 配置：{path}。重启 {client} 后即可使用。"
            };
            let msg = crate::i18n::fill(
                template,
                &[("{client}", label.as_str()), ("{path}", &path_s)],
            );
            notify(state, deps, msg);
        }
        Ok(crate::mcp::ApplyOutcome::Copied { text, reason }) => {
            // 写入系统剪贴板前先武装门控：配置片段含访问令牌，不进入剪贴板历史。
            deps.gate.arm();
            let copied = clipboard_rs::ClipboardContext::new()
                .ok()
                .map(|ctx| crate::paste::write_text(&ctx, &text).is_ok())
                .unwrap_or(false);
            if !copied {
                notify_error(
                    state,
                    deps,
                    "复制到剪贴板失败，请检查剪贴板是否被占用后重试",
                );
            } else {
                let msg = match reason {
                    crate::mcp::CopyReason::CopyOnly => {
                        if matches!(client, crate::mcp::ClientId::ClaudeCode) {
                            crate::i18n::fill(
                                "已将 {client} 接入命令复制到剪贴板，粘贴到终端执行即可。",
                                &[("{client}", label.as_str())],
                            )
                        } else {
                            crate::i18n::fill(
                                "已将 {client} 复制到剪贴板。",
                                &[("{client}", label.as_str())],
                            )
                        }
                    }
                    crate::mcp::CopyReason::ClientDirMissing(dir) => {
                        let d = dir.to_string_lossy().into_owned();
                        crate::i18n::fill(
                            "未检测到 {client} 配置目录（{path}），已将配置片段复制到剪贴板；安装后粘贴到对应配置文件即可。",
                            &[("{client}", label.as_str()), ("{path}", &d)],
                        )
                    }
                    crate::mcp::CopyReason::ConfigInvalid(path) => {
                        let p = path.to_string_lossy().into_owned();
                        crate::i18n::fill(
                            "{client} 现有配置无法安全合并（{path}），已改为复制配置片段到剪贴板，原文件未改动。",
                            &[("{client}", label.as_str()), ("{path}", &p)],
                        )
                    }
                    crate::mcp::CopyReason::NoHome => crate::i18n::fill(
                        "无法定位用户配置目录，已将 {client} 复制到剪贴板。",
                        &[("{client}", label.as_str())],
                    ),
                };
                notify(state, deps, msg);
            }
        }
        Err(e) => {
            let msg = crate::i18n::fill(
                "写入 {client} 配置失败：{err}",
                &[("{client}", label.as_str()), ("{err}", &e)],
            );
            notify_error(state, deps, msg);
        }
    }
    push_plugin(state, deps);
}

fn apply_live_settings(
    state: &mut State,
    deps: &LogicDeps,
) -> Option<String> {
    let want_shell_preview = state.settings.explorer_preview_handler_enabled;
    let want_space_preview = state.settings.explorer_space_preview_enabled;
    let mcp_enabled = state.settings.mcp_enabled;
    let mcp_port = state.settings.mcp_port;
    let mcp_token = state.settings.mcp_token.clone();
    let s = &state.settings;
    // 界面语言：每次保存设置都重算一次（切语言 / 跟随系统都走这里），
    // 之后的 refresh_tray 与下次 push 的 sections() 即按新语言出文案。
    crate::i18n::set_from_setting(&s.language);
    crate::space_preview::set_default_style(crate::space_preview::style_from_settings(s));
    // vault 可执行路径变了 → 重建会话（旧会话丢弃）并清查询缓存。
    // 按解析后路径比（默认 "bw" 且内建包就绪时跟随内建绝对路径，不用改配置）。
    let want_exe = resolve_vault_exe(s, &deps.settings_path);
    if want_exe != state.vault.exe().to_string_lossy().as_ref() {
        state.vault = Vault::open_env(want_exe.clone()).unwrap_or_else(|| Vault::new(want_exe));
        state.vault_cache = VaultCache::default();
    }
    deps.store.set_limits(clipx_store::StoreLimits {
        max_items: s.max_items,
        max_image_items: s.max_image_items,
    });
    // 热键重注册（含 Win+V 替换）。
    let _ = deps.hotkey_tx.send(crate::hotkeys_from_settings(s));
    // 开机自启（含管理员）。托盘那条即时开关撤掉后，这里是唯一入口，失败必须说出来：
    // 注册被拒（杀软 / 组策略）时静默返回，用户会以为开了、实际开机不启动。
    #[cfg(windows)]
    {
        // 以「调用后 registry 状态是否等于期望」判定，而不是看返回值：
        // 取消自启时 schtasks /Delete 在「本来就没注册」的情况下也返回失败，那不算错。
        let want = s.run_at_startup;
        crate::autostart::set(want, s.run_as_admin);
        if crate::autostart::is_enabled() != want {
            return Some(format!(
                "开机自启{}失败：计划任务写入被拒（可能被杀软 / 组策略拦下）。其余设置已保存。",
                if want { "注册" } else { "取消" }
            ));
        }
    }
    // 非 Windows：autostart::set 在 Linux 上恒定返回 false（尚未实现），
    // 不能拿返回值当失败判据，否则保存设置永远失败。
    #[cfg(not(windows))]
    let _ = crate::autostart::set(s.run_at_startup, s.run_as_admin);
    // macOS 菜单栏图标显隐。
    #[cfg(target_os = "macos")]
    crate::mac_win::set_status_item_visible(s.show_menubar_icon);
    // 桌面悬浮队列环：随设置/主题立即重发完整帧（含真实队列与环心内容）。
    publish_float_ball(state, deps);
    // 钩子与策略。
    crate::keyboard_hook::set_qf_enabled(s.explorer_everything_quickfind_enabled);
    crate::keyboard_hook::set_inline_enabled(s.inline_enabled);
    crate::keyboard_hook::set_inline_in_terminal(s.inline_in_terminal);
    crate::keyboard_hook::set_page_hotkeys(s.page_up, s.page_down);
    crate::keyboard_hook::set_app_hotkeys(s.hotkey, s.batch_hotkey, s.filejump_hotkey);
    crate::keyboard_hook::set_vault_hotkey(s.vault_hotkey);
    crate::keyboard_hook::set_vault_enabled(s.vault_enabled);
    // 行内探针只在「密码库启用 + 输入框内填充开」时轮询：默认关，
    // 关着时连 500ms 一轮的轮询都不跑，不做任何无用的前台窗口打探。
    let vault_field_inline = s.vault_enabled && s.vault_inline;
    crate::vault_inline::set_poller_enabled(vault_field_inline);
    crate::keyboard_hook::set_passthrough(
        s.passthrough_enabled,
        s.passthrough_mask,
        s.passthrough_keep_panel_keys,
        &s.passthrough_rules,
    );
    crate::filejump::set_follow_mouse(s.filejump_follow_mode == "Mouse");
    crate::policy::set_exclusions(&s.exclusion_apps);
    crate::policy::set_ignore_rules(&s.ignore_title_keywords, &s.ignore_content_keywords);
    crate::policy::set_panel_key(&s.panel_key);
    crate::policy::set_ocr_enabled(s.image_ocr_enabled);
    // 拓展包：保存时若指向 rapid/auto 且模型不齐，后台下载（完成提示重启生效）。
    #[cfg(feature = "ocr-rapid")]
    {
        use clipx_ocr::OcrEngineMode::{Auto, Rapid};
        if matches!(clipx_ocr::OcrEngineMode::parse(&s.ocr_engine), Auto | Rapid) {
            let dir = crate::ocr_pack::models_dir(&deps.settings_path);
            if !clipx_ocr::rapid::models_ready(&dir) {
                crate::ocr_pack::ensure_async(dir, deps.evt_tx.clone());
            }
        }
    }
    crate::policy::apply_win_v_replace(s.replace_win_v);
    crate::keyboard_hook::set_replace_win_v(s.replace_win_v);
    clipx_monitor::set_max_image_bytes(s.max_image_bytes);
    clipx_filejump::custom::set_runtime_rules(
        clipx_filejump::custom::CustomStore::load(&custom_dialogs_path(&deps.settings_path)).rules,
    );
    crate::filejump::watch_set(
        s.filejump_enabled,
        s.filejump_auto_popup,
        s.filejump_show_delay_ms,
    );
    crate::settings_win::set_last_mode(&s.batch_mode);
    sync_batch_watch(state);
    refresh_tray(state, deps);
    // 关密码库开关 / 关「输入框内填充」即时收尾（`s` 已无后续使用，免借用冲突）：
    // 钥匙按钮立即藏（探针下拍也会发隐藏，双保险），武装位清零
    // （免下次开窗误带自动填充），探针记忆丢弃（免残留 show 重发）。
    if !vault_field_inline {
        set_vaultkey_visible(state, deps, false, 0, 0);
        state.vault_autotype = false;
        if state.fill_visible {
            fill_hide(state, deps);
        }
    }
    // 系统预览插件：预览处理器注册/反注册 + 空格预览钩子开关。
    // 注册失败（DLL 缺失/注册表被拒）时把开关回滚为关并存盘，避免界面显示「已开」但实际未生效。
    if let Err(err) = crate::preview_plugins::set_handler_enabled(want_shell_preview) {
        if want_shell_preview {
            state.settings.explorer_preview_handler_enabled = false;
            let _ = crate::settings::save(&deps.settings_path, &state.settings);
            notify_error(state, deps, err);
        }
    }
    crate::keyboard_hook::set_space_preview_enabled(want_space_preview);
    if !want_space_preview {
        // 只关空格预览，不影响已开启的资源管理器预览窗格。
        crate::space_preview::disable_space_only();
    }
    if !want_shell_preview {
        crate::space_preview::clear_pane();
    }
    // MCP 对外服务：随设置即时启停/换端口；启动失败原因写入运行态，由设置页状态行展示。
    let _ = crate::mcp::apply_settings(
        deps.store.clone(),
        mcp_enabled,
        mcp_port,
        &mcp_token,
    );
    // 开关/主题/队列相关的设置变化即时反映到 HUD（关掉就消失，换材质就换肤）。
    queue_hud_sync(state);
    None
}

/// 仅响应用户显式切换「以管理员身份启动」：把当前进程换成匹配权限的实例。
/// 其他设置保存不触发 UAC，避免改个悬浮球预览也弹提权并重启。
fn reconcile_admin_elevation(state: &State) {
    let want = state.settings.run_as_admin;
    let have = crate::autostart::is_elevated();
    if !crate::autostart::should_auto_elevate() {
        return;
    }
    if want && !have {
        if crate::autostart::restart_elevated() {
            request_quit();
        }
    } else if !want && have && crate::autostart::restart_unelevated() {
        request_quit();
    }
}

fn request_quit() {
    std::process::exit(0);
}

fn sync_edit_chrome(state: &State) {
    let mode = if state.text_edit.is_some() {
        1
    } else if state.phrase_edit.is_some() {
        2
    } else {
        0
    };
    crate::keyboard_hook::set_edit_mode(mode);
}

/// 当前生效的是深色还是浅色（System 在这里就判定完，UI 不再各判一遍）。
/// 按当前设置 + 真实历史/队列数据拼一帧悬浮队列环。
fn float_ball_frame_now(state: &State, deps: &LogicDeps) -> crate::float_ball::FloatBallFrame {
    let mut f = crate::float_ball::frame_of(&state.settings, theme_dark(&state.settings));
    f.popup_open = state.visible;
    match f.mode {
        crate::float_ball::BallMode::Normal => {
            f.count = deps.store.list_count(None, None).total.max(0) as usize;
            f.head = deps
                .store
                .get_latest_meta()
                .map(|m| crate::float_ball::head_from_meta(&m, &deps.store));
        }
        crate::float_ball::BallMode::Fifo | crate::float_ball::BallMode::Lifo => {
            f.count = state.batch_queue.len();
            let head = queue_next(&state.settings.batch_mode, &state.batch_queue);
            f.head = match head {
                Some(ItemId::Db(id)) => deps
                    .store
                    .get_meta(id)
                    .map(|m| crate::float_ball::head_from_meta(&m, &deps.store)),
                _ => None,
            };
        }
    }
    f
}

/// 按当前设置 + 数据重发一帧悬浮队列环（内容未变时通道侧去重）。
fn publish_float_ball(state: &State, deps: &LogicDeps) {
    publish_float_ball_motion(state, deps, crate::float_ball::BallMotion::None);
}

fn publish_float_ball_motion(
    state: &State,
    deps: &LogicDeps,
    motion: crate::float_ball::BallMotion,
) {
    let prev = crate::float_ball::last_frame();
    let next =
        crate::float_ball::compose(float_ball_frame_now(state, deps), motion, prev.as_ref());
    crate::float_ball::publish(next);
}

/// 哪些事件可能改变悬浮环的数据/可见态（其余事件不查库，避免打字路径多付往返）。
fn ball_event_relevant(evt: &AppEvt) -> bool {
    let paste_key = matches!(
        evt,
        AppEvt::Key(
            KeyEvt::Enter
                | KeyEvt::CtrlEnter
                | KeyEvt::ShiftEnter
                | KeyEvt::PasteQueueAll
                | KeyEvt::BatchAdvance
                | KeyEvt::CycleRelease
                | KeyEvt::QuickNum(_)
                // 键盘钩子接管路径（弹窗可见 / 全局热键注册冲突）发的是 Key(BatchHotkey)，
                // 它在 handle 里递归转成 BatchCycle；外层事件同样必须触发悬浮球重发帧，
                // 否则「快捷键切粘贴模式后悬浮按钮不同步」。
                | KeyEvt::BatchHotkey
                // 钩子路径的 Win+V / Toggle 直接开关弹窗，弹窗开合态也要同步给悬浮球。
                | KeyEvt::WinV
                | KeyEvt::Toggle
        )
    );
    paste_key
        || matches!(
            evt,
            AppEvt::ListChanged
            | AppEvt::BatchCycle
            | AppEvt::BatchSet(_)
            | AppEvt::BatchPin(_)
            | AppEvt::BatchDemo(_)
            | AppEvt::QueueClear
            | AppEvt::QueueViewToggle
            | AppEvt::RowQueueGesture { .. }
            | AppEvt::RowClickMod { .. }
            | AppEvt::RowClicked(_)
            | AppEvt::RowDoubleClicked(_)
            | AppEvt::MiddlePreview(_)
            | AppEvt::MenuAction(_)
            | AppEvt::Toggle
            | AppEvt::Hide
            | AppEvt::FloatBallClick(..)
            | AppEvt::FloatBallMoved(..)
            | AppEvt::FloatBallDoubleClick
            | AppEvt::TrayClear
            | AppEvt::CfgBool(_)
            | AppEvt::CfgChoice(..)
            | AppEvt::AppearancePref { .. }
            | AppEvt::WpfImported { .. }
            | AppEvt::SysHistoryBackfilled { .. }
            | AppEvt::PreviewDocCopied(_)
        )
}

/// 事件语义 → 悬浮环动画动作。
fn ball_motion_of(evt: &AppEvt) -> crate::float_ball::BallMotion {
    use crate::float_ball::BallMotion;
    match evt {
        AppEvt::ListChanged => BallMotion::Copy,
        AppEvt::QueueClear | AppEvt::TrayClear => BallMotion::Clear,
        AppEvt::RowClicked(_)
        | AppEvt::RowDoubleClicked(_)
        | AppEvt::MiddlePreview(_)
        | AppEvt::FloatBallDoubleClick
        | AppEvt::Key(
            KeyEvt::Enter
            | KeyEvt::CtrlEnter
            | KeyEvt::ShiftEnter
            | KeyEvt::PasteQueueAll
            | KeyEvt::BatchAdvance
            | KeyEvt::CycleRelease
            | KeyEvt::QuickNum(_),
        ) => BallMotion::Paste,
        _ => BallMotion::None,
    }
}

pub(crate) fn theme_dark(s: &crate::settings::Settings) -> bool {
    match s.theme.as_str() {
        "Light" => false,
        "Dark" => true,
        _ => !crate::settings_win::system_uses_light(),
    }
}

pub(crate) fn theme_glass(s: &crate::settings::Settings) -> bool {
    s.ui_material.eq_ignore_ascii_case("Glass")
}

fn notify(state: &mut State, deps: &LogicDeps, msg: impl Into<String>) {
    let raw: String = msg.into();
    let msg = crate::i18n::tf(&raw);
    state.notice = msg.clone();
    toast(state, deps, "clipx", &msg, None, false);
    refresh_tray(state, deps);
}

/// 失败提示：走**错误展示位**（红框）+ 危险色提示条 —— 用户不该把「导出失败」当成功。
fn notify_error(state: &mut State, deps: &LogicDeps, msg: impl Into<String>) {
    let raw: String = msg.into();
    let msg = crate::i18n::tf(&raw);
    state.notice = msg.clone();
    toast(state, deps, crate::i18n::t("操作失败"), &msg, None, true);
    refresh_tray(state, deps);
}

/// 托盘动作的「一定有反馈」提示：跳过系统通知，直接落到自绘提示条。
///
/// 托盘点完没有任何可见反应是最糟的体验，而系统通知可能被系统设置关掉、
/// 或被「专注助手」折进通知中心，所以这类结果一律自绘。
fn notify_always(state: &mut State, deps: &LogicDeps, msg: impl Into<String>, is_error: bool) {
    let raw: String = msg.into();
    let msg = crate::i18n::tf(&raw);
    state.notice = msg.clone();
    let title = if is_error {
        crate::i18n::t("操作失败")
    } else {
        "clipx"
    };
    toast(state, deps, title, &msg, None, is_error);
    refresh_tray(state, deps);
}

/// 弹右下角提示条。
///
/// 这是所有「托盘点了没反应」的统一解法：动作本身早就在跑（导出真写了文件、
/// 清空真删了库），但反馈只落在 `state.notice` 和托盘 tooltip 上——用户不开设置窗、
/// 不把鼠标悬到托盘图标上就一个字都看不到。
///
/// `progress = Some(p)`：显示进度条且**不自动收起**（长任务由流程自己续推/收尾）；
/// `None`：普通提示，4.5s 后自动关。
fn toast(
    state: &mut State,
    deps: &LogicDeps,
    title: &str,
    msg: &str,
    progress: Option<f32>,
    is_error: bool,
) {
    // 普通提示优先走系统通知（进通知中心）；失败或被策略禁用时回退自绘。
    // 带进度的（更新下载）必须自绘：系统通知不支持实时更新进度条。
    if progress.is_none() && state.settings.system_notify && crate::sys_notify::show(title, msg) {
        return;
    }
    // 提示条统一走 GPUI（高刷、和主界面同一套渲染）。
    let dark = match state.settings.theme.as_str() {
        "Light" => false,
        "Dark" => true,
        _ => !crate::settings_win::system_uses_light(),
    };
    let req = ToastReq {
        title: title.to_string(),
        body: msg.to_string(),
        progress,
        is_error,
        dark,
        glass: theme_glass(&state.settings),
        accent: crate::settings::parse_accent_hex(&state.settings.ui_accent),
    };
    if publish_toast(ToastMsg::Show(req)) {
        state.toast_visible = true;
        state.toast_hide_at = if progress.is_some() {
            None
        } else {
            Some(std::time::Instant::now() + Duration::from_millis(4500))
        };
    }
}
fn hide_toast(state: &mut State, deps: &LogicDeps) {
    let _ = deps;
    if !state.toast_visible {
        return;
    }
    let _ = publish_toast(ToastMsg::Hide);
    state.toast_visible = false;
    state.toast_hide_at = None;
}

fn refresh_tray(state: &State, deps: &LogicDeps) {
    let Some(tray) = deps.tray.as_ref() else {
        return;
    };
    let paused = crate::policy::is_capture_paused();
    let pause_label = if paused {
        crate::i18n::t("继续采集")
    } else {
        crate::i18n::t("暂停采集")
    };
    let armed = state
        .clear_armed_at
        .map(|t| t.elapsed() < Duration::from_secs(5))
        .unwrap_or(false);
    let clear_label = if armed {
        crate::i18n::t("再点一次确认清空")
    } else {
        crate::i18n::t("清空历史")
    };
    let tip = {
        let batch = match state.settings.batch_mode.as_str() {
            "Fifo" => " · FIFO",
            "Lifo" => " · LIFO",
            _ => "",
        };
        if !state.notice.is_empty() {
            format!("clipx{batch} · {}", state.notice)
        } else if paused {
            format!("clipx · 已暂停采集{batch} ({})", state.settings.hotkey.display())
        } else if let Some(tag) = state.settings.last_update_tag.as_ref() {
            format!("clipx{batch} · 新版本 {tag} ({})", state.settings.hotkey.display())
        } else {
            format!("clipx{batch} ({})", state.settings.hotkey.display())
        }
    };
    let (icon, icon_w, icon_h) = tray_icon_rgba(&state.settings.batch_mode);
    tray.set_state(crate::tray::TrayState {
        tip,
        pause_label: pause_label.into(),
        clear_label: clear_label.into(),
        about_label: crate::i18n::t("关于 clipx").into(),
        icon,
        icon_w,
        icon_h,
    });
}

/// 托盘图标主色/浅条色 + 字母标记（对齐 WPF `TrayIconSvg.CreateIcon`）。
///
/// **字母是关键**：WPF 在 FIFO 图标上叠一个 "F"、LIFO 叠 "L"，普通模式不叠。
/// 光靠主色区分（青/蓝/琥珀）在 16px 托盘尺寸下并不可靠——尤其浅色任务栏上
/// 蓝与青几乎分不开。clipx 此前只换了色、丢了字母，等于把最有效的那一档区分丢了。
fn tray_mode_palette(mode: &str) -> ((u8, u8, u8), (u8, u8, u8), Option<char>) {
    match mode {
        "Fifo" => ((37, 99, 235), (191, 219, 254), Some('F')),
        "Lifo" => ((202, 138, 4), (254, 240, 138), Some('L')),
        _ => ((19, 148, 147), (181, 232, 231), None),
    }
}

/// 托盘图标：按模式重上色 + 叠 F/L 字母。
pub(crate) fn tray_icon_rgba(mode: &str) -> (Vec<u8>, u32, u32) {
    let bytes = include_bytes!("../assets/tray.png");
    let img = image::load_from_memory(bytes)
        .unwrap_or_else(|_| image::DynamicImage::new_rgba8(TRAY_ICON_SIZE, TRAY_ICON_SIZE));
    let rgba = colorize_tray(img.to_rgba8(), mode);
    let (w, h) = rgba.dimensions();
    (rgba.into_raw(), w, h)
}

/// 启动首帧的托盘状态（**带图标**）。
///
/// 托盘线程 `NIM_ADD` 那一刻就必须拿到图标：空 HICON 会「注册成功但托盘不画」，
/// 之后只能等某次 `refresh_tray` 才补上，而启动路径一次都没调过（2026-12-13
/// 用户报的「托盘没有图标、右键却正常」）。文案/配色/字母与 `refresh_tray` 同源，
/// 所以首帧就是当前批量模式的颜色（FIFO 蓝 + F / LIFO 琥珀 + L / 普通青）。
pub(crate) fn initial_tray_state(settings: &crate::settings::Settings) -> crate::tray::TrayState {
    let paused = crate::policy::is_capture_paused();
    let batch = match settings.batch_mode.as_str() {
        "Fifo" => " · FIFO",
        "Lifo" => " · LIFO",
        _ => "",
    };
    let tip = if paused {
        format!(
            "clipx · 已暂停采集{batch} ({})",
            settings.hotkey.display()
        )
    } else if let Some(tag) = settings.last_update_tag.as_ref() {
        format!("clipx{batch} · 新版本 {tag} ({})", settings.hotkey.display())
    } else {
        format!("clipx{batch} ({})", settings.hotkey.display())
    };
    let (icon, icon_w, icon_h) = tray_icon_rgba(&settings.batch_mode);
    crate::tray::TrayState {
        tip,
        pause_label: crate::i18n::t(if paused { "继续采集" } else { "暂停采集" }).into(),
        clear_label: crate::i18n::t("清空历史").into(),
        about_label: crate::i18n::t("关于 clipx").into(),
        icon,
        icon_w,
        icon_h,
    }
}

/// 图标上色 + 叠字（纯计算，无 Slint 依赖；生产与落盘自检共用同一条路径，
/// 免得自检图与实际托盘图悄悄分叉）。
fn colorize_tray(mut rgba: image::RgbaImage, mode: &str) -> image::RgbaImage {
    let (main, bar, letter) = tray_mode_palette(mode);
    // 主体主色 + 中间横条浅色，按亮度分档保留层次。
    for p in rgba.pixels_mut() {
        if p[3] == 0 {
            continue;
        }
        let lum = (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
        let (r, g, b) = if lum > 170 { bar } else { main };
        p[0] = r;
        p[1] = g;
        p[2] = b;
    }
    if let Some(ch) = letter {
        draw_icon_letter(&mut rgba, ch, main);
    }
    rgba
}

/// 图标画布边长（资产 tray.png 的分辨率）。
const TRAY_ICON_SIZE: u32 = 64;

/// 5×7 点阵字形：托盘图标只有 16px 可视尺寸，矢量字体渲染出来会糊成一团，
/// 点阵反而更锐利。只备 F / L 两个字母（WPF 也只画这两个）。
fn icon_glyph(ch: char) -> [u8; 7] {
    match ch {
        // F
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        // L
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        _ => [0; 7],
    }
}

/// 把 F/L 字母叠到图标中心偏右（对齐 WPF 的落点）。
///
/// WPF 用 `DrawString` 在 `RectangleF(size*0.083, size*0.077, size, size)` 里居中对齐，
/// 换算成归一化坐标 = 文字中心落在 **(0.583, 0.577)**，即画布正中央略偏右下。
/// 字号 `size*0.5`（占画布半高），字母叠在前板上、与那条浅色横条错开。
fn draw_icon_letter(rgba: &mut image::RgbaImage, ch: char, color: (u8, u8, u8)) {
    const GLYPH_W: i32 = 5;
    const GLYPH_H: i32 = 7;
    let size = TRAY_ICON_SIZE as i32;
    // 点阵放大倍数：字号 size*0.5 = 32px 高 → 7 行点阵每行 4px（28px 实际字高，留余量）。
    let scale = 4i32;
    let w = GLYPH_W * scale;
    let h = GLYPH_H * scale;
    // 文字中心对齐 (0.583, 0.577)：由 WPF 的 ox/oy 公式换算而来。
    let cx = (size as f32 * 0.583) as i32;
    let cy = (size as f32 * 0.577) as i32;
    let ox = cx - w / 2;
    let oy = cy - h / 2;
    let rows = icon_glyph(ch);
    for (ry, bits) in rows.iter().enumerate() {
        for rx in 0..GLYPH_W {
            // 高位在左。
            if bits & (1 << (GLYPH_W - 1 - rx)) == 0 {
                continue;
            }
            for dy in 0..scale {
                for dx in 0..scale {
                    let x = ox + rx * scale + dx;
                    let y = oy + ry as i32 * scale + dy;
                    if !(0..size).contains(&x) || !(0..size).contains(&y) {
                        continue;
                    }
                    let p = rgba.get_pixel_mut(x as u32, y as u32);
                    p[0] = color.0;
                    p[1] = color.1;
                    p[2] = color.2;
                    p[3] = 0xFF;
                }
            }
        }
    }
}

/// 清空历史两段确认（WPF 二次确认语义；快捷短语存 JSON 不受影响）。
fn tray_clear_flow(
    state: &mut State,
    deps: &LogicDeps,
) {
    let armed = state
        .clear_armed_at
        .map(|t| t.elapsed() < Duration::from_secs(5))
        .unwrap_or(false);
    if !armed {
        state.clear_armed_at = Some(std::time::Instant::now());
        // 光把菜单项改成「再点一次确认清空」不够——菜单只在右键时可见，
        // 用户点完就以为已经清了。提示条必须说出来。
        notify(
            state,
            deps,
            "再点一次托盘「清空历史」确认（5 秒内有效，之后自动取消）",
        );
        return;
    }
    state.clear_armed_at = None;
    let n = deps.store.clear_all();
    state.thumb_cache.clear();
    state.thumb_inflight.clear();
    state.preview_cache.clear();
    state.file_preview_cache.clear();
    state.batch_queue.clear();
    sync_batch_watch(state);
    query_programmatic(state, None);
    state.items = merge_list_items(state, deps);
    select_single(state, 0);
    if state.visible {
        push_ui(state);
    }
    notify(state, deps, crate::i18n::tf("已清空 {n} 条历史记录").replace("{n}", &n.to_string()));
}

/// 短语被选用：使用计数 +1 并落盘（短语组内排序 + 融合排序的 freq 段都读它）。
/// idx 越界静默跳过（行删了但列表还指着旧下标时）。
fn bump_phrase_use(state: &mut State, deps: &LogicDeps, id: ItemId) {
    let ItemId::Ext("phrases", n) = id else {
        return;
    };
    if bump_phrase_count(&mut state.settings.phrases, n as usize)
        && crate::settings::save(&deps.settings_path, &state.settings).is_err()
    {
        notify_error(state, deps, "设置保存失败");
    }
}

/// `bump_phrase_use` 的纯核心（可单测）：计数 +1，越界返回 false。
fn bump_phrase_count(phrases: &mut [crate::settings::QuickPaste], idx: usize) -> bool {
    match phrases.get_mut(idx) {
        Some(p) => {
            p.use_count = p.use_count.saturating_add(1);
            true
        }
        None => false,
    }
}

/// 粘贴触顶（WPF `TouchCopiedTime`）。设置关则保持原序；快捷短语不在库中。
/// 使用计数与触顶解耦：`MarkUsed`（use_count +1、last_used_ms = now）永远记，
/// `Touch`（created_ms = now 重排）只在开关开时追加 —— 关开关的用户 freq 照样累积。
fn touch_pasted(state: &State, deps: &LogicDeps, id: ItemId) {
    match id {
        ItemId::Ext(..) => {}
        ItemId::Db(db) => {
            deps.store.mark_used(db);
            if state.settings.paste_touch_top {
                deps.store.touch(db);
            }
        }
    }
}

// ===== 行内补全（Inline Suggest）=====

/// 行内补全守卫：返回不触发原因（None = 允许）。日志只写原因，不写键入内容。
fn inline_guard_reason(state: &State) -> Option<&'static str> {
    if !crate::inline::is_allowed(&state.settings) {
        return Some("disabled");
    }
    #[cfg(windows)]
    {
        if crate::win_popup::window_is_own_process(crate::win_popup::foreground_hwnd()) {
            return Some("own-window");
        }
        // 终端/TUI 兜底（钩子侧已拦，这里防竞态：按键与处理之间切了窗口）。
        // 开关在设置里（inline_in_terminal，默认开）。
        if !state.settings.inline_in_terminal
            && crate::paste::is_console_target(crate::win_popup::foreground_hwnd())
        {
            return Some("terminal");
        }
        // 组字不在这里拦（Imm 开关在中文模式下恒为真，会把拼音输入一刀切掉；
        // 用户明确要求拼音时照常触发）。真正的活跃组字由下面的 UIA 判定
        // 在 show/补全决策点压制。
        if crate::win_popup::focus_is_password() {
            return Some("password");
        }
        let exe = crate::win_popup::foreground_exe_base();
        if crate::inline::app_suppressed(&exe, &state.settings) {
            return Some("excluded-app");
        }
    }
    #[cfg(target_os = "macos")]
    {
        // 前台是自己（frontmost_pid 对自身返回 0）/ 密码框 / 黑名单应用：不补全。
        if crate::win_popup::foreground_hwnd() == 0 {
            return Some("own-window");
        }
        if crate::win_popup::focus_is_password() {
            return Some("password");
        }
        if !state.settings.inline_in_terminal && crate::mac_win::frontmost_is_terminal() {
            return Some("terminal");
        }
        let exe = crate::win_popup::foreground_exe_base();
        if crate::inline::app_suppressed(&exe, &state.settings) {
            return Some("excluded-app");
        }
    }
    None
}


/// 输入法组字判定：只认 UIA 活跃组字区间（候选窗确实打开了）。
/// 只用在「钩子已吞键」的分支（导航/补全/Esc）：命中则把键原样重放回去，
/// 再清场——组字期的键一个都不能吃。show 路径不压制（拼音时照常触发，
/// 重叠走几何避让解决）。
#[cfg(windows)]
fn inline_ime_active() -> bool {
    if crate::win_popup::uia_composing() {
        crate::win_popup::write_data_log("inline_focus.log", "ime composing (uia), suppress");
        return true;
    }
    false
}

#[cfg(target_os = "macos")]
fn inline_ime_active() -> bool {
    if crate::mac_ax::focused_element().is_some_and(|e| e.is_composing()) {
        crate::win_popup::write_data_log("inline_focus.log", "ime composing (ax), suppress");
        return true;
    }
    false
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn inline_ime_active() -> bool {
    false
}

fn handle_inline_key(
    k: KeyEvt,
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if !crate::inline::is_allowed(&state.settings) {
        return;
    }
    match k {
        // ↓ 展开列表（ghost 状态下的「更多」入口）。
        KeyEvt::InlineExpand => {
            if !state.inline_visible && !state.inline_items.is_empty() {
                show_inline(state, deps);
            }
        }
        KeyEvt::InlineReset => {
            if state.inline_visible
                || state.inline_preview_on
                || !state.inline_buffer.is_empty()
            {
                hide_inline(state, deps);
                state.inline_buffer.clear();
                // buffer 清掉后补一次槽位判定：否则 HUD 会因为「会话已结束但 buffer 还非空」
                // 一直藏着，直到下一个队列事件才回来。
                queue_hud_sync(state);
            }
        }
        KeyEvt::InlineChar(c) => {
            if !crate::inline::push_char(&mut state.inline_buffer, c) {
                hide_inline(state, deps);
                state.inline_buffer.clear();
                queue_hud_sync(state);
                return;
            }
            #[cfg(any(windows, target_os = "macos"))]
            {
                let fg = crate::win_popup::foreground_hwnd();
                if state.inline_fg != 0 && state.inline_fg != fg {
                    state.inline_buffer = c.to_string();
                }
                state.inline_fg = fg;
            }
            inline_refresh(state, deps, false);
        }
        KeyEvt::InlineBackspace => {
            if state.inline_buffer.pop().is_none()
                && !state.inline_visible
                && !state.inline_preview_on
            {
                return;
            }
            inline_refresh(state, deps, false);
        }
        KeyEvt::InlineNav(d) => {
            if !state.inline_visible || state.inline_items.is_empty() {
                return;
            }
            // 组字中导航键必须还给输入法选词：重放后清场，不移动选中。
            if inline_ime_active() {
                crate::paste::send_vk_tap(if d < 0 { 0x26 } else { 0x28 });
                hide_inline(state, deps);
                state.inline_buffer.clear();
                return;
            }
            #[cfg(any(windows, target_os = "macos"))]
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "nav {d} sel={} {}",
                    state.inline_selected,
                    crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                ),
            );
            let n = state.inline_items.len();
            let cur = state.inline_selected;
            let next = if d < 0 {
                cur.saturating_sub(1)
            } else {
                (cur + 1).min(n - 1)
            };
            state.inline_selected = next;
            // 导航只换选中行：不 show、不 apply_style（都会抢焦点）。
            push_inline_ui(state, deps, false);
        }
        KeyEvt::InlineAccept => {
            if (!state.inline_visible && !state.inline_preview_on)
                || state.inline_items.is_empty()
            {
                return;
            }
            #[cfg(any(windows, target_os = "macos"))]
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    // 隐私：只记长度不记原文（击键原文曾明文落盘，见 runtime-design §6.3）。
                    "accept sel={} buflen={} {}",
                    state.inline_selected,
                    state.inline_buffer.chars().count(),
                    crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                ),
            );
            let idx = state.inline_selected as i32;
            inline_activate(state, deps, clipboard, idx);
        }
        KeyEvt::InlineEnter => {
            // 列表展开时的回车：选中粘贴，钩子已吞键，不穿透原程序。
            if !state.inline_visible || state.inline_items.is_empty() {
                return;
            }
            // 组字中回车属于输入法选词/上屏：重放一次回车，列表留着，
            // 不抢候选确认（与 Tab 的组字处理同纪律，但不发退格/不粘完整串）。
            if inline_ime_active() {
                crate::paste::send_vk_tap(0x0D);
                return;
            }
            let idx = state.inline_selected as i32;
            #[cfg(any(windows, target_os = "macos"))]
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "accept-enter sel={} buflen={} {}",
                    state.inline_selected,
                    state.inline_buffer.chars().count(),
                    crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                ),
            );
            inline_activate(state, deps, clipboard, idx);
        }
        KeyEvt::InlineDismiss => {
            // 收起态的回车：钩子已放行给原程序，这里只关窗清 buffer；
            // 列表展开的回车在 InlineEnter 分支里吞键粘贴。
            // 组字中回车本就直达输入法，无需重放。
            #[cfg(any(windows, target_os = "macos"))]
            if state.inline_visible || state.inline_preview_on {
                crate::win_popup::write_data_log(
                    "inline_focus.log",
                    &format!(
                        "dismiss buflen={} {}",
                        state.inline_buffer.chars().count(),
                        crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                    ),
                );
            }
            hide_inline(state, deps);
            state.inline_buffer.clear();
        }
        KeyEvt::InlineEsc => {
            // 只关我们的行内窗，**不重放 Esc**：与输入法候选窗共存时，
            // 第一次 Esc 先退我们的；窗已隐藏后下一次 Esc 自然放行，
            // 由输入法取消组字 / 原程序处理（分层消费，2026-12-11 用户要求）。
            hide_inline(state, deps);
            state.inline_buffer.clear();
        }
        _ => {}
    }
}

/// 行内小窗关闭（Step 1：原 `AppEvt::InlineDismissed` arm 整体搬家）。
fn inline_on_dismissed(state: &mut State, deps: &LogicDeps) {
    hide_inline(state, deps);
    state.inline_buffer.clear();
}

fn inline_refresh(state: &mut State, deps: &LogicDeps, keep_selection: bool) {
    if let Some(reason) = inline_guard_reason(state) {
        #[cfg(any(windows, target_os = "macos"))]
        crate::win_popup::write_data_log(
            "inline_focus.log",
            &format!(
                "guard-off reason={reason} buflen={} {}",
                state.inline_buffer.chars().count(),
                crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
            ),
        );
        hide_inline(state, deps);
        state.inline_buffer.clear();
        return;
    }
    // 当前前台进程基名：行内排序做来源亲和（采集时同应用的内容排前）。
    let fg_exe = {
        #[cfg(any(windows, target_os = "macos"))]
        {
            crate::win_popup::foreground_exe_base()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            String::new()
        }
    };
    let items = crate::inline::query_items(
        &deps.store,
        &state.settings,
        &state.inline_buffer,
        &fg_exe,
    );
    #[cfg(any(windows, target_os = "macos"))]
    if items.is_empty()
        && (state.inline_buffer.chars().count() as i64) >= state.settings.inline_min_len
    {
        crate::win_popup::write_data_log(
            "inline_focus.log",
            &format!(
                "refresh buflen={} matches=0 mode={}",
                state.inline_buffer.chars().count(),
                state.settings.inline_match_mode,
            ),
        );
    }
    if items.is_empty() {
        hide_inline(state, deps);
        // buffer 保留：继续打字可能重新命中；删到 min_len 以下才算结束。
        if (state.inline_buffer.chars().count() as i64) < state.settings.inline_min_len {
            // 保持隐藏即可
        }
        return;
    }
    // 注意：组字中也不压制 show（用户明确要求拼音时照常触发，
    // 重叠问题走几何避让解决）。组字期的按键保护只在下面的
    // 导航/补全/Esc 分支里做（被吞掉的键原样重放回去）。
    state.inline_items = items;
    if !keep_selection {
        state.inline_selected = 0;
        state.inline_offset = 0;
    } else {
        state.inline_selected = state
            .inline_selected
            .min(state.inline_items.len().saturating_sub(1));
    }
    if state.inline_visible {
        // 列表已展开：只换内容 + 跟位置。
        push_inline_ui(state, deps, false);
    } else {
        // 默认只出光标右上角的单行提示卡，列表等 ↓ 展开。
        show_inline_preview(state, deps);
    }
}

fn inline_activate(
    state: &mut State,
    deps: &LogicDeps,
    _clipboard: Option<&ClipboardContext>,
    idx: i32,
) {
    if (!state.inline_visible && !state.inline_preview_on) || state.inline_items.is_empty() {
        return;
    }
    let i = (idx.max(0) as usize).min(state.inline_items.len() - 1);
    let item = state.inline_items[i].clone();
    let nchars = state.inline_buffer.chars().count();
    let text = if crate::inline::is_inline_phrase(item.id) {
        crate::inline::inline_phrase_idx(item.id)
            .and_then(|p| state.settings.phrases.get(p).map(|e| e.content.clone()))
            .unwrap_or(item.preview.clone())
    } else {
        deps.store.get_text(item.id).unwrap_or(item.preview.clone())
    };
    if text.is_empty() {
        hide_inline(state, deps);
        state.inline_buffer.clear();
        return;
    }
    // 组字态（候选窗开着 / UIA 组字）与已提交文本要分开处理：
    // - 组字态：正文里没有真实字符，**不能发合成退格**（会搅坏输入法）；
    //   直接粘贴完整命中，剪贴板粘贴会把未上屏的组字串替换掉。
    // - 已提交：保持原来的“前缀命中只补后缀”，其余整段替换。
    #[cfg(windows)]
    let composing = inline_ime_active()
        || crate::win_popup::ime_overlay_near(state.inline_ax, state.inline_ay);
    #[cfg(not(windows))]
    let composing = inline_ime_active();
    let suffix_only = !composing
        && !text.contains('\n')
        && text.chars().count() <= 220
        && crate::inline::starts_with_ci(&text, &state.inline_buffer);
    let backspaces = if composing || suffix_only { 0 } else { nchars };
    let full_text = text;
    let send_text: String = if suffix_only {
        full_text.chars().skip(nchars).collect()
    } else {
        full_text.clone()
    };
    #[cfg(any(windows, target_os = "macos"))]
    crate::win_popup::write_data_log(
        "inline_focus.log",
        &format!(
            "accept-mode composing={composing} suffix={suffix_only} backspaces={backspaces} buflen={nchars}"
        ),
    );
    let target = {
        #[cfg(any(windows, target_os = "macos"))]
        {
            state.inline_fg
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            0
        }
    };
    // 高 IL 目标：合成键（退格+粘贴）到不了，只写剪贴板 + 明确提示手动完成。
    // 判定在逻辑线程做；结果由后台线程经 evt_tx 回投（写成功/失败都可见）。
    let synthetic_blocked = crate::paste::target_blocks_synthetic_input(target);
    // 先关窗再动手：删词 + 写剪贴板 + 模拟粘贴都在后台线程做，
    // 逻辑线程只清态，避免 80ms+ 的 sleep 卡住后续键。
    // 注意 clipboard 引用不能进后台线程（生命周期），线程内新建 ctx。
    // 短语补全即记一次（后台写成功率极高，乐观记；与单条/批量对等）。
    if let Some(pidx) = crate::inline::inline_phrase_idx(item.id) {
        bump_phrase_use(state, deps, ItemId::Ext("phrases", pidx as u64));
    }
    hide_inline(state, deps);
    state.inline_buffer.clear();
    let gate = deps.gate.clone();
    let store = deps.store.clone();
    let evt_tx = deps.evt_tx.clone();
    let paste_mode = state.settings.paste_mode.clone();
    std::thread::Builder::new()
        .name("clipx-inline-accept".into())
        .spawn(move || {
            use clipboard_rs::ClipboardContext;
            #[cfg(windows)]
            {
                // 给目标窗口留一帧处理 Tab/Enter keyup，避免删词吞掉应用自己的收尾。
                std::thread::sleep(std::time::Duration::from_millis(30));
                crate::win_popup::restore_foreground(target);
                // 组字态：先用 TSF 结束 composition（清空未上屏拼音、收拢 selection），
                // 再粘贴完整命中；否则候选窗会一直挂着，后续按键继续进组字。
                if composing {
                    // TSF 结束 composition 在 Electron/WeType 上实测会把 selection
                    // 搞乱（乱粘/输入法消失），主路径禁用；退回合成 Esc 让 IME
                    // 自己取消组字，再粘贴完整命中。
                    crate::win_popup::write_data_log(
                        "inline_focus.log",
                        "cancel-composition via Esc (TSF cancel disabled for inline)",
                    );
                    crate::paste::send_vk_tap(0x1B);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                // 高 IL 目标吞合成键：退格也不发（发了也到不了），只写剪贴板。
                if !synthetic_blocked {
                    crate::paste::send_backspaces(backspaces);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // mac：Tab/Enter 的 keyup 先落地，再删词（已提交文本整段替换时才有退格）。
            #[cfg(target_os = "macos")]
            {
                let _ = synthetic_blocked;
                std::thread::sleep(std::time::Duration::from_millis(30));
                // 鼠标点选候选可能把本应用激活：先把前台还给目标应用。
                if target > 0 && crate::mac_win::frontmost_pid() == 0 {
                    crate::win_popup::restore_foreground(target);
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                if composing {
                    crate::paste::send_vk_tap(0x1B);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                crate::paste::send_backspaces(backspaces);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let Ok(ctx) = ClipboardContext::new() else {
                let _ = evt_tx.send(AppEvt::InlineAcceptResult {
                    error: true,
                    message: "补全失败：剪贴板不可用".into(),
                });
                return;
            };
            // 备份原剪贴板文本：补全粘贴完成后恢复，避免把候选留在剪贴板里
            // 污染用户剪贴板或二次进历史（隐私/一致性，与密码库 ephemeral 同思路）。
            let saved_text = ctx.get_text().ok();
            let for_console = crate::paste::is_console_target(target);
            gate.arm();
            // 高 IL 窗口不能发合成键：直接给完整候选到剪贴板，让用户手动替换。
            let payload: &str = if synthetic_blocked { &full_text } else { &send_text };
            let ok = if for_console {
                crate::paste::write_text_for_target(&ctx, payload, true).is_ok()
            } else {
                crate::paste::write_text(&ctx, payload).is_ok()
            };
            if !ok {
                #[cfg(any(windows, target_os = "macos"))]
                crate::win_popup::write_data_log(
                    "inline_focus.log",
                    "accept-result ok=false reason=clipboard-write",
                );
                let _ = evt_tx.send(AppEvt::InlineAcceptResult {
                    error: true,
                    message: "补全失败：没写进剪贴板，请手动输入".into(),
                });
                return;
            }
            if item.id >= 0 {
                store.touch(item.id);
            }
            #[cfg(windows)]
            {
                if synthetic_blocked {
                    crate::win_popup::write_data_log(
                        "inline_focus.log",
                        "accept-result ok=true branch=elevated-clipboard-only",
                    );
                    let _ = evt_tx.send(AppEvt::InlineAcceptResult {
                        error: false,
                        message: "目标窗口权限更高：完整候选已入剪贴板，请手动替换后 Ctrl+V"
                            .into(),
                    });
                    return;
                }
                // Electron 系（opencode Desktop / VS Code / Cursor）读剪贴板走
                // 异步 IPC，写完立刻 Ctrl+V 会撞上旧内容/空内容；多等一帧。
                // 原生应用这 60ms 无感，补全场景更不敏感。
                std::thread::sleep(std::time::Duration::from_millis(
                    clipx_host::quirks::ELECTRON_PASTE_SETTLE_MS,
                ));
                std::thread::sleep(std::time::Duration::from_millis(30));
                let mode = crate::paste::paste_mode_for_target(target, &paste_mode);
                crate::paste::send_paste(mode);
            }
            #[cfg(target_os = "macos")]
            {
                // Electron 宿主读剪贴板走异步 IPC：写完多等一帧再 Cmd+V（与 Windows 同口径）。
                std::thread::sleep(std::time::Duration::from_millis(60));
                crate::paste::send_paste("");
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = &paste_mode;
                crate::paste::send_paste("");
            }
            // 等目标宿主读完剪贴板（Electron 异步 IPC / 慢应用），再恢复原内容。
            std::thread::sleep(std::time::Duration::from_millis(180));
            gate.arm();
            let restored = match &saved_text {
                Some(t) => crate::paste::write_text(&ctx, t).is_ok(),
                None => crate::paste::write_text(&ctx, "").is_ok(),
            };
            #[cfg(any(windows, target_os = "macos"))]
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "accept-result ok=true branch=paste restored={restored} backspaces={backspaces}"
                ),
            );
            if !restored {
                let _ = evt_tx.send(AppEvt::InlineAcceptResult {
                    error: true,
                    message: "补全已粘贴，但剪贴板恢复失败（请手动复制）".into(),
                });
            }
        })
        .ok();
}

/// 行内锚点跟随节流（按上次探测耗时自适应）：
/// - 快宿主（≤25ms）：120ms，打字节拍内跟得上；
/// - 中等（≤80ms）：280ms；
/// - 慢宿主（Electron/Chromium 等 UIA 慢路径）：650ms，避免每键全量探测把宿主 UI 线程拖死。
fn inline_follow_interval_ms(last_cost_ms: u32) -> u64 {
    if last_cost_ms <= 25 {
        120
    } else if last_cost_ms <= 80 {
        280
    } else {
        650
    }
}

/// 光标右上角的单行补全提示卡（替代贴字 ghost）。
/// 只展示第一条建议 + ↓ 展开；定位只要求「在光标附近」，统一走跨应用锚点。
fn show_inline_preview(state: &mut State, deps: &LogicDeps) {
    let _ = deps;
    #[cfg(any(windows, target_os = "macos"))]
    {
        if state.inline_items.is_empty() {
            hide_inline(state, deps);
            return;
        }
        if !state.inline_preview_on
            || state.inline_resolved_at.elapsed()
                >= std::time::Duration::from_millis(inline_follow_interval_ms(
                    state.inline_anchor_cost_ms,
                ))
        {
            let t0 = std::time::Instant::now();
            #[cfg_attr(not(windows), allow(unused_mut))]
            let (mut ax, mut ay, mut branch) = crate::win_popup::resolve_inline_anchor();
            #[cfg(any(windows, target_os = "macos"))]
            note_caret_probe_branch(state, &branch);
            if branch.starts_with("inline:unfocused") {
                state.inline_items.clear();
                hide_inline(state, deps);
                return;
            }
            // 拿不到真 caret 时，统一用当前输入会话的最近左键落点（不再按应用布局估算）。
            #[cfg(windows)]
            if !branch.starts_with("inline:caret:") && branch != "inline:shell-workarea" {
                if let Some((sx, sy)) = live_text_session_anchor(state) {
                    ax = sx;
                    ay = sy;
                    branch = "inline:session".to_string();
                }
            }
            state.inline_ax = ax;
            state.inline_ay = ay;
            state.inline_anchor_cost_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            state.inline_resolved_at = std::time::Instant::now();
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "preview-anchor {} branch={branch} cost={}ms",
                    crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                    t0.elapsed().as_millis()
                ),
            );
        }
        let q = state.inline_buffer.clone();
        let n = state.inline_items.len();
        let top = &state.inline_items[0];
        // 收起态默认只给「前缀命中」画补全；拼音/子串命中只给「↓N」计数入口。
        // 否则打 xiao 会看到一条毫不相干的长文本（pinyin blob 子串恰好命中）。
        // 匹配方式设为「包含」时放宽：首条非前缀也直接展示（接受时整段替换）。
        let prefix_top =
            top.is_prefix || state.settings.inline_match_mode == "contains";
        let (rows, hint, label) = if prefix_top {
            let hi = clipx_core::pinyin::pinyin_hit_span(&top.preview, &q);
            let hint = if n > 1 {
                format!("Tab · ↓{n}")
            } else {
                "Tab".to_string()
            };
            (
                vec![(top.preview.clone(), top.badge.to_string(), top.pinned, hi)],
                hint,
                top.preview.clone(),
            )
        } else {
            let label = format!("↓ {n} 项");
            (
                vec![(label.clone(), String::new(), false, None)],
                String::new(),
                label,
            )
        };
        // 收起态：提示并进同一行，按内容估宽（尽量小）。
        let preview_w: f32 = label
            .chars()
            .take(48)
            .map(|c| if c.is_ascii() { 7.0 } else { 12.5 })
            .sum();
        let hint_w = hint.chars().count() as f32 * 6.0 + 6.0;
        let win_w = (18.0 + preview_w + hint_w + 30.0)
            .clamp(if prefix_top { 120.0 } else { 92.0 }, 340.0);
        let newly = !state.inline_preview_on;
        // HUD 此刻占位时，把 HUD 的独立落位矩形带进帧里：补全卡片贴在 HUD 右侧。
        let beside_hud = inline_beside_hud_rect(state, state.inline_ax, state.inline_ay);
        let frame = crate::inline::InlineFrame {
            show: true,
            dark: theme_dark(&state.settings),
            glass: theme_glass(&state.settings),
            rows,
            selected: 0,
            hint,
            opacity: state.settings.popup_opacity.clamp(0.4, 1.0) as f32,
            win_w,
            win_h: 32.0,
            ax: state.inline_ax,
            ay: state.inline_ay,
            newly_shown: newly,
            compact: true,
            beside_hud,
            follow_anim: state.settings.follow_anim_enabled,
        };
        state.inline_preview_on = true;
        crate::keyboard_hook::set_inline_ghost(true);
        crate::keyboard_hook::set_inline_acceptable(prefix_top);
        crate::inline::publish_inline(crate::inline::InlineMsg::Frame(Box::new(frame)));
        // 记录收起态提示卡的矩形（HUD 帧 sig 同源使用；实际坐标由同一规则算出）。
        #[cfg(any(windows, target_os = "macos"))]
        {
            state.inline_rect = Some(match beside_hud {
                Some(hud) => crate::win_popup::inline_rect_beside_hud(hud, win_w, 32.0),
                None => crate::win_popup::inline_preview_rect(
                    win_w,
                    32.0,
                    state.inline_ax,
                    state.inline_ay,
                ),
            });
        }
        queue_hud_sync(state);
    }
}

fn show_inline(state: &mut State, deps: &LogicDeps) {
    let had_preview = state.inline_preview_on;
    state.inline_visible = true;
    state.inline_preview_on = false;
    crate::keyboard_hook::set_inline_ghost(false);
    crate::keyboard_hook::set_inline_acceptable(false);
    crate::keyboard_hook::set_inline_visible(true);
    #[cfg(any(windows, target_os = "macos"))]
    {
        state.inline_fg = crate::win_popup::foreground_hwnd();
        // 从提示卡展开时沿用同一锚点，只换尺寸（避免窗口跳一下）。
        if !had_preview {
            let t0 = std::time::Instant::now();
            #[cfg_attr(not(windows), allow(unused_mut))]
            let (mut ax, mut ay, mut branch) = crate::win_popup::resolve_inline_anchor();
            #[cfg(any(windows, target_os = "macos"))]
            note_caret_probe_branch(state, &branch);
            if branch.starts_with("inline:unfocused") {
                hide_inline(state, deps);
                return;
            }
            #[cfg(windows)]
            if !branch.starts_with("inline:caret:") && branch != "inline:shell-workarea" {
                if let Some((sx, sy)) = live_text_session_anchor(state) {
                    ax = sx;
                    ay = sy;
                    branch = "inline:session".to_string();
                }
            }
            state.inline_ax = ax;
            state.inline_ay = ay;
            state.inline_anchor_cost_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            state.inline_resolved_at = std::time::Instant::now();
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "anchor {} branch={branch} cost={}ms",
                    crate::win_popup::fg_info_line(state.inline_fg),
                    t0.elapsed().as_millis(),
                ),
            );
        }
    }
    push_inline_ui(state, deps, !had_preview);
    // 同一槽位互斥：补全卡片出现，队列 HUD 让位。
    queue_hud_sync(state);
}

fn hide_inline(state: &mut State, deps: &LogicDeps) {
    let _ = deps;
    let had = state.inline_visible || state.inline_preview_on;
    state.inline_visible = false;
    state.inline_preview_on = false;
    // 先清矩形：下面 `if !had { return; }` 是早退路径（补全本来就不可见），
    // 不清的话队列 HUD 会一直贴着上一次补全卡片的旧位置（2026-12-14 现场：
    // 胶囊被钉在屏幕左上角/旧卡片旁）。
    state.inline_rect = None;
    crate::keyboard_hook::set_inline_ghost(false);
    crate::keyboard_hook::set_inline_acceptable(false);
    crate::keyboard_hook::set_inline_visible(false);
    if !had {
        return;
    }
    state.inline_items.clear();
    state.inline_selected = 0;
    state.inline_offset = 0;
    #[cfg(windows)]
    {
        // 取证：小窗隐藏前后谁是前台（历史上出过「关窗抢焦点」）。
        let pre = crate::win_popup::foreground_hwnd();
        crate::win_popup::write_data_log(
            "inline_focus.log",
            &format!("hide pre={}", crate::win_popup::fg_info_line(pre)),
        );
    }
    crate::inline::publish_inline(crate::inline::InlineMsg::Hide);
    // 补全会话结束：队列非空且面板隐藏时，HUD 回到插入点槽位。
    queue_hud_sync(state);
}

/// newly_shown=true 时才 show + 落位；存量更新只换内容 + 700ms 节流跟随。
/// show/apply_style/全量探测都会抢资源，每键全量曾把 Electron 宿主的
/// UI 线程卡死。
fn push_inline_ui(state: &mut State, deps: &LogicDeps, newly_shown: bool) {
    let _ = deps;
    // 开窗切片（滚动）：最多显示 INLINE_VIEW 行，选中行永远可见；
    // 切片起点存 state（鼠标点击的相对下标按此换算回绝对下标）。
    const INLINE_VIEW: usize = 8;
    let total = state.inline_items.len();
    let sel = state.inline_selected.min(total.saturating_sub(1));
    state.inline_selected = sel;
    let mut start = sel.saturating_sub(INLINE_VIEW - 1);
    start = start.min(total.saturating_sub(INLINE_VIEW.min(total).max(1)));
    state.inline_offset = start;
    // 高亮与检索同构：pinyin_hit_span 与 store 的 LIKE 判定共用一套规则
    //（原文子串 / 拼音 blob 子串），否则会出现「搜得到、行内一个字都不亮」。
    let q = state.inline_buffer.clone();
    let rows: Vec<(String, String, bool, Option<(usize, usize)>)> = state
        .inline_items
        .iter()
        .skip(start)
        .take(INLINE_VIEW)
        .map(|it| {
            let hi = clipx_core::pinyin::pinyin_hit_span(&it.preview, &q);
            (it.preview.clone(), it.badge.to_string(), it.pinned, hi)
        })
        .collect();
    let selected = sel - start;
    let hint = if total > rows.len() {
        format!(
            "Tab/Enter 粘贴 · ↑↓ 选择 · Esc（{}/{}）",
            sel + 1,
            total
        )
    } else {
        "Tab/Enter 粘贴 · ↑↓ 选择 · Esc".to_string()
    };
    let opacity = state.settings.popup_opacity.clamp(0.4, 1.0) as f32;
    // 行内窗只有 row + footer，32 是旧表头/搜索框的残留（底部会多出一条空白）。
    let h = rows.len() as f32 * 30.0 + 30.0 + 2.0;
    #[cfg(any(windows, target_os = "macos"))]
    {
        // 存量更新按探测耗时自适应节流跟随光标（快宿主 120ms / 慢宿主退避到 650ms）。
        let follow_ms = inline_follow_interval_ms(state.inline_anchor_cost_ms);
        if !newly_shown
            && state.inline_resolved_at.elapsed() >= std::time::Duration::from_millis(follow_ms)
        {
            let t0 = std::time::Instant::now();
            let (ax, ay, branch) = crate::win_popup::resolve_inline_anchor();
            // mac：焦点瞬时丢失（AX 超时 / 切到菜单）时别把卡片甩到屏幕原点。
            let keep_old = cfg!(target_os = "macos") && branch.starts_with("inline:unfocused");
            if !keep_old {
                state.inline_ax = ax;
                state.inline_ay = ay;
            }
            state.inline_anchor_cost_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            state.inline_resolved_at = std::time::Instant::now();
            crate::win_popup::write_data_log(
                "inline_focus.log",
                &format!(
                    "anchor-follow {} branch={branch} cost={}ms next={}ms",
                    crate::win_popup::fg_info_line(crate::win_popup::foreground_hwnd()),
                    t0.elapsed().as_millis(),
                    inline_follow_interval_ms(state.inline_anchor_cost_ms),
                ),
            );
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    let (ax, ay) = (state.inline_ax, state.inline_ay);
    #[cfg(not(any(windows, target_os = "macos")))]
    let (ax, ay) = (0, 0);
    let beside_hud = inline_beside_hud_rect(state, ax, ay);
    let frame = crate::inline::InlineFrame {
        show: true,
        dark: theme_dark(&state.settings),
        glass: theme_glass(&state.settings),
        rows,
        selected,
        hint,
        opacity,
        win_w: 340.0,
        win_h: h,
        ax,
        ay,
        newly_shown,
        compact: false,
        beside_hud,
        follow_anim: state.settings.follow_anim_enabled,
    };
    crate::inline::publish_inline(crate::inline::InlineMsg::Frame(Box::new(frame)));
    // 记录行内卡片实际窗口矩形（HUD 帧 sig 同源使用）：HUD 在左侧固定，
    // 卡片贴在 HUD 右侧；无 HUD 时才按老规则贴光标。
    #[cfg(any(windows, target_os = "macos"))]
    {
        state.inline_rect = Some(match beside_hud {
            Some(hud) => crate::win_popup::inline_rect_beside_hud(hud, 340.0, h),
            None => crate::win_popup::inline_rect(340.0, h, ax, ay),
        });
    }
    queue_hud_sync(state);
}

fn phrase_entry_id(index: usize) -> i64 {
    -(index as i64 + 1)
}

fn phrase_matches(qp: &QuickPaste, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let ql = q.to_lowercase();
    if qp.phrase.to_lowercase().contains(&ql) || qp.content.to_lowercase().contains(&ql) {
        return true;
    }
    let blob = to_pinyin_blob(&format!("{}{}", qp.phrase, qp.content));
    !blob.is_empty()
        && canonical_query_variants(&ql)
            .iter()
            .any(|cq| blob.contains(cq.as_str()))
}

fn truncate_preview(text: &str, max_lines: i64) -> String {
    let max_lines = max_lines.clamp(1, 10) as usize;
    const MAX_CHARS: usize = 200;
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let taken: Vec<&str> = lines.iter().take(max_lines).copied().collect();
    let mut result = taken.join("\n");
    if result.chars().count() > MAX_CHARS {
        let end = result
            .char_indices()
            .nth(MAX_CHARS)
            .map(|(i, _)| i)
            .unwrap_or(result.len());
        result.truncate(end);
        result.push('…');
    } else if lines.len() > max_lines {
        result.push_str(" …");
    }
    result
}

fn phrase_item_at(settings: &Settings, idx: usize) -> Option<ListItem> {
    let p = settings.phrases.get(idx)?;
    if p.content.is_empty() {
        return None;
    }
    Some(ListItem {
        id: ItemId::Ext("phrases", idx as u64),
        meta: EntryMeta {
            id: phrase_entry_id(idx),
            kind: EntryKind::Text,
            preview: truncate_preview(&p.content, settings.preview_max_lines),
            pinned: false,
            created_ms: 0,
            source_app: String::new(),
            // 短语的使用计数进融合排序（同档按常用排；见 rank_score）。
            use_count: p.use_count,
            last_used_ms: 0,
        },
    })
}

fn phrase_metas(settings: &Settings, query: &str) -> Vec<ListItem> {
    let mut out: Vec<ListItem> = settings
        .phrases
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.content.is_empty() && phrase_matches(p, query))
        .filter_map(|(i, _)| phrase_item_at(settings, i))
        .collect();
    // 短语组内按使用次数排（稳定排序；融合排序里同档再按它 tiebreak）。
    out.sort_by_key(|m| std::cmp::Reverse(m.meta.use_count));
    out
}

fn merge_list_items(state: &mut State, deps: &LogicDeps) -> Vec<ListItem> {
    // 每次重建列表先归零分页态：下面的早退分支（密码库前缀/短语视图/搜索）都不分页，
    // 留着上一次的 active 会让续页把历史行追加进完全不相关的列表里。
    state.browse = BrowsePaging::default();
    // 密码库前缀通道：`bw ` 开头即 vault 专属，不混历史/短语（心智清晰）。
    // （旧「主密码输入态」已随统一解锁弹窗退役：解锁/登录一律开独立小窗。）
    // 先 owned 拷出查询词（vault_metas 要 &mut 写缓存）。
    // 密码库总开关关着，或主窗检索通道关着：`bw ` 走普通检索
    //（当纯文本查，不出 vault 通道）。主窗检索是独立开关（vault_search），
    // 与填充窗/行内联想互不影响，可单独开关。
    let vault_q = if state.settings.vault_enabled && state.settings.vault_search {
        vault_prefix(&state.query).map(|s| s.to_string())
    } else {
        None
    };
    if let Some(q) = vault_q {
        // 解锁/登录显式入口（精确命中才进；`bw unlock xxx` 照旧走搜索）。
        let exact = q.trim();
        if exact.eq_ignore_ascii_case("unlock") {
            return vec![vault_action_row(VaultOp::Unlock)];
        }
        if exact.eq_ignore_ascii_case("login") {
            if state.settings.vault_email.trim().is_empty() {
                return vec![vault_hint(
                    "账号邮箱没配：设置 → 密码库点「登录」，弹窗里一步配好",
                )];
            }
            return vec![vault_action_row(VaultOp::Login)];
        }
        return vault_metas(state, deps, &q);
    }
    let phrases = if state.filter.is_none()
        || matches!(state.filter, Some(EntryKind::Text | EntryKind::RichText))
        || state.phrase_only
    {
        phrase_metas(&state.settings, &state.query)
    } else {
        Vec::new()
    };
    if state.phrase_only {
        return phrases;
    }
    // 会话式增量：query 扩展时复用上轮完整结果集做内存过滤，
    // 只有收缩/换词/换过滤条件/深搜才回 DB 全查（见 `session_reusable`）。
    let limit = list_limit(&state.settings);
    let q = state.query.clone();
    let reuse = {
        let s = &state.search_session;
        session_reusable(
            &s.query,
            s.kind,
            s.source.as_deref(),
            s.deep,
            s.complete,
            &q,
            state.filter,
            state.source_filter.as_deref(),
            state.settings.deep_search,
        )
    };
    let mut hist: Vec<ListItem>;
    let mut rows: Vec<SessionRow>;
    // 浏览态分页：只有「空查询 + 无软过滤/非队列视图」这种纯时间序浏览才走 list_page；
    // 搜索、软过滤、队列视图保持旧的一次性整取（语义不同，改动面最小）。
    // 普通浏览时 batch_queue 非空不影响分页：角标只按 ID 匹配，队列内容按需解析。
    let paged = browse_paging_wanted(&state.query, state.soft_filter, state.queue_view);
    if paged {
        // 窗口模型：总槽位 = min(DB 总行数, max_items)。首屏只把前 200 个槽位取实，
        // 其余先放占位行——列表总高/滚动条/End/Alt 轮选全按总量走，滚到哪填到哪。
        let limit_n = list_limit(&state.settings).max(0) as usize;
        let counts = deps.store.list_count(state.filter, state.source_filter.as_deref());
        let total_db = (counts.total.max(0) as usize).min(limit_n);
        let first_n = total_db.min(BROWSE_PAGE_SIZE as usize);
        let page_items: Vec<EntryMeta> = if first_n > 0 {
            deps.store
                .list_page_at(
                    0,
                    first_n as i64,
                    state.filter,
                    state.source_filter.as_deref(),
                )
                .items
        } else {
            Vec::new()
        };
        let mut first: Vec<ListItem> = page_items
            .into_iter()
            .map(|meta| ListItem {
                id: ItemId::Db(meta.id),
                meta,
            })
            .collect();
        let loaded = first.len().min(total_db);
        first.truncate(loaded);
        for slot in loaded..total_db {
            first.push(placeholder_item(slot));
        }
        state.browse = BrowsePaging {
            active: true,
            db_start: 0,
            loaded_end: loaded,
            total: total_db,
            pinned: counts.pinned.max(0) as usize,
        };
        hist = first;
        // 会话增量复用对空查询本就不成立（`session_reusable` 见空串直接 false）；
        // 这里也不为「只加载了前 200 行」伪造 complete，rows 留空即可。
        rows = Vec::new();
    } else if reuse {
        // 复用：旧缓存行直接过滤，lower/blob 零重算（listary #6 的全部意义）。
        rows = state
            .search_session
            .rows
            .iter()
            .filter(|r| text_matches_query_cached(&r.lower, &r.blob, &q))
            .cloned()
            .collect();
        hist = rows
            .iter()
            .map(|r| ListItem {
                id: ItemId::Db(r.meta.id),
                meta: r.meta.clone(),
            })
            .collect();
    } else {
        hist = deps
            .store
            .search_ex(
                &q,
                state.filter,
                state.source_filter.as_deref(),
                state.settings.deep_search,
                limit,
            )
            .into_iter()
            .map(|meta| ListItem {
                id: ItemId::Db(meta.id),
                meta,
            })
            .collect();
        // 新会话：lower/blob 按行算一次存起来，扩展键只扫子串。
        rows = hist
            .iter()
            .map(|it| SessionRow {
                lower: it.meta.preview.to_lowercase(),
                blob: to_pinyin_blob(&it.meta.preview),
                meta: it.meta.clone(),
            })
            .collect();
    }
    // 会话只记历史行（短语每次现算）；结果数 < limit 即完备，可供下轮过滤。
    // 复用分支的 rows 已是旧缓存过滤结果，直接存（零重算）；新查分支刚算好。
    if let Some(sf) = state.soft_filter {
        let keep = |preview: &str| match sf {
            "code" => looks_like_code(preview),
            "link" => looks_like_link(preview),
            "color" => parse_clipboard_color(preview).is_some(),
            _ => true,
        };
        hist.retain(|it| keep(&it.meta.preview));
        rows.retain(|r| keep(&r.meta.preview));
    }
    state.search_session = SearchSession {
        query: q,
        kind: state.filter,
        source: state.source_filter.clone(),
        deep: state.settings.deep_search,
        // 分页浏览时 hist 只是已加载的一页，绝不能标 complete（否则可能被当成完整集复用）。
        complete: !paged && hist.len() < limit.max(1) as usize,
        rows,
    };
    // 融合排序的前台加成（§5.3 app 亲和）：查一次前台，两分支共用。
    // 「只看队列」：只显示队列条目，按粘贴顺序排列（FIFO 正序 / LIFO 倒序）。
    if state.queue_view && state.batch_queue.is_empty() {
        // 清空队列 / 队列被消费完：自动退回全部列表，别停在空白页。
        state.queue_view = false;
    }
    if state.queue_view {
        // 队列视图固定按入队顺序（先进在上）——
        // LIFO 的「先后」只体现在角标号上，不改行序。
        let ids: Vec<ItemId> = state.batch_queue.clone();
        let mut out: Vec<ListItem> = Vec::new();
        for id in ids {
            if let Some(it) = hist.iter().chain(phrases.iter()).find(|m| m.id == id) {
                out.push(it.clone());
            }
        }
        return out;
    }
    let affinity = history_affinity_exe();
    if state.query.trim().is_empty() {
        // 空查询 = 默认列表：纯时间序（pinned → created_ms，SQL 已排好，对齐 WPF）。
        // 融合排序只用在"有明确意图"处：非空搜索、短语、filejump 跳转。
        let _n_hist = hist.len();
        let mut out = hist;
        out.extend(phrases);
        // 不再把队列条目置顶重排：位置稳定，靠行内角标 + 队列视图看全局。
        // 无前缀融合（D）：空查询 + 前台有匹配信号 → vault 建议行置顶
        //（不需要知道 `bw ` 前缀；触发拉取在函数内，只走 daemon 热路径）。
        let before = out.len();
        vault_suggest_rows(state, deps, &mut out);
        // vault 建议行插在列表最前面，历史段随之后移；续页要插在历史段末尾，
        // 得把真实区间记下来（否则会插到建议行/短语行中间）。
        if state.browse.active {
            let suggest = out.len().saturating_sub(before);
            let loaded = state.browse.loaded();
            state.browse.db_start = suggest;
            state.browse.loaded_end = suggest + loaded;
        }
        out
    } else {
        let mut out = phrases;
        out.extend(hist);
        rank_results(&mut out, &state.query, &affinity);
        out
    }
}

/// 无前缀融合（D）的实现：
/// - 拉取条件：总开关开、前台上下文非空、建议过期/换前台、daemon 热
///   （`try_client_fast`——冷链路绝不在此 spawn，呼出路径不能被 4s 卡）。
/// - 渲染条件：建议新鲜且**前台与拉取时一致**（换窗即弃，绝不给错的建议）。
/// - 命中条件：`match_score ≥ 2`，降序取前 `VAULT_SUGGEST_MAX` 条。
fn vault_suggest_rows(state: &mut State, deps: &LogicDeps, out: &mut Vec<ListItem>) {
    if !state.settings.vault_enabled {
        return;
    }
    let ctx = VaultCtx::current();
    if ctx.exe.is_empty() && ctx.title.is_empty() && !ctx.browser {
        return;
    }
    let fresh = state
        .vault_cache
        .suggest_at
        .is_some_and(|t| t.elapsed() < VAULT_SUGGEST_TTL)
        && state.vault_cache.suggest_ctx == ctx;
    if !fresh {
        // 只在 daemon 热时拉（46ms 级）：冷启动 4s 不该挡在呼出路径上。
        if clipx_vault::serve::try_client_fast().is_some() {
            let tx = deps.evt_tx.clone();
            let bg_ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("clipx-vault-suggest".into())
                .spawn(move || {
                    // 空查询 = 全量列表（与 `bw ` 通道同源同口径，秘密永不进列表）。
                    let r = clipx_vault::serve::try_client_fast().and_then(|c| c.list("").ok());
                    if let Some(items) = r {
                        let _ = tx.send(AppEvt::VaultSuggestReady { ctx: bg_ctx, items });
                    }
                });
        }
        return;
    }
    let words = vault_words(state);
    let ranked = suggest_rank(&state.vault_cache.suggest, &ctx, &words);
    #[cfg(windows)]
    {
        // 诊断：为什么这些条目会出现在列表顶部（前台 exe/title + 每条得分）。
        // 只在 CLIPX_DEBUG=1 时落盘；name/username 非秘密（Bitwarden UI 同展示）；
        // 浏览器地址栏 host 不落盘，只记 browser/host_known 标志。
        let detail: Vec<String> = ranked
            .iter()
            .map(|&i| {
                let it = &state.vault_cache.suggest[i];
                format!(
                    "{:?}/{:?} score={}",
                    it.name,
                    it.username,
                    ctx.score(it, &words)
                )
            })
            .collect();
        crate::win_popup::append_debug_log(
            "vaultkey_watch.log",
            &format!(
                "suggest fg=({:?},{:?}) browser={} host_known={} n={} [{}]",
                ctx.exe,
                ctx.title,
                ctx.browser,
                !ctx.page_host.is_empty(),
                ranked.len(),
                detail.join("; ")
            ),
        );
    }
    for idx in ranked {
        let it = &state.vault_cache.suggest[idx];
        let row = vault_suggest_row(idx, it);
        out.insert(0, row);
    }
}

fn delete_item(state: &mut State, deps: &LogicDeps, id: ItemId) {
    // 预览缓存按入库 id（i64）键控——只有 Db 行会进缓存，短语走文本直显不缓存；
    // 磁盘渲染图同理只存在 Db 行。
    match id {
        ItemId::Db(db) => {
            state.preview_cache.remove(&db);
            deps.store.delete(db);
        }
        ItemId::Ext("phrases", n) => {
            let idx = n as usize;
            if idx < state.settings.phrases.len() {
                state.settings.phrases.remove(idx);
                let _ = crate::settings::save(&deps.settings_path, &state.settings);
            }
        }
        ItemId::Ext(_, _) => {}
    }
}

fn begin_phrase_edit(
    state: &mut State,
    deps: &LogicDeps,
    item: &ListItem,
) {
    let meta = &item.meta;
    if let Some(idx) = phrase_idx(item.id) {
        if let Some(p) = state.settings.phrases.get(idx).cloned() {
            state.phrase_edit = Some(PhraseEdit {
                content: p.content,
                buffer: p.phrase,
            });
        }
        sync_edit_chrome(state);
        return;
    }
    if !matches!(meta.kind, EntryKind::Text | EntryKind::RichText) {
        return;
    }
    let content = deps.store.get_text(meta.id).unwrap_or_default();
    if content.is_empty() {
        return;
    }
    state.phrase_edit = Some(PhraseEdit {
        content,
        buffer: String::new(),
    });
    sync_edit_chrome(state);
}

fn handle_phrase_edit_key(
    k: KeyEvt,
    state: &mut State,
    deps: &LogicDeps,
) {
    match k {
        KeyEvt::Esc => {
            state.phrase_edit = None;
            sync_edit_chrome(state);
            push_ui(state);
        }
        KeyEvt::Enter => commit_phrase_edit(state, deps),
        _ => {}
    }
}

fn commit_phrase_edit(
    state: &mut State,
    deps: &LogicDeps,
) {
    let Some(edit) = state.phrase_edit.take() else {
        push_ui(state);
        return;
    };
    let phrase = edit.buffer.trim().to_string();
    if phrase.is_empty() {
        push_ui(state);
        return;
    }
    state
        .settings
        .phrases
        .retain(|p| p.content != edit.content);
    state.settings.phrases.push(QuickPaste {
        phrase,
        content: edit.content,
        use_count: 0,
    });
    let _ = crate::settings::save(&deps.settings_path, &state.settings);
    sync_edit_chrome(state);
    refresh(state, deps, false);
}

fn row_picked(_current: usize, sel_set: &BTreeSet<usize>, i: usize) -> bool {
    // 单选不高亮靠 picked：方向键只更新 selected-index，baked picked 会把首行钉死。
    sel_set.len() > 1 && sel_set.contains(&i)
}

fn selected_indices(state: &State) -> Vec<usize> {
    let n = state.items.len();
    if n == 0 {
        return Vec::new();
    }
    if state.sel_set.len() > 1 {
        state
            .sel_set
            .iter()
            .copied()
            .filter(|&i| i < n)
            .collect()
    } else {
        vec![state.selected.min(n - 1)]
    }
}

fn selected_count(state: &State) -> usize {
    selected_indices(state).len()
}

fn fill_inclusive(set: &mut BTreeSet<usize>, a: usize, b: usize) {
    set.clear();
    let (lo, hi) = (a.min(b), a.max(b));
    for i in lo..=hi {
        set.insert(i);
    }
}

/// 单击 / 右键 / 中键 / 方向键：只留当前行。
fn select_single(state: &mut State, idx: usize) {
    if state.items.is_empty() {
        state.selected = 0;
        state.sel_anchor = 0;
        state.sel_set.clear();
        return;
    }
    let idx = idx.min(state.items.len() - 1);
    state.selected = idx;
    state.sel_anchor = idx;
    state.sel_set.clear();
    state.sel_set.insert(idx);
}

/// Shift+↑↓ / Shift+单击：锚点到当前行的闭区间。
fn select_extend(state: &mut State, idx: usize) {
    if state.items.is_empty() {
        return;
    }
    let idx = idx.min(state.items.len() - 1);
    state.selected = idx;
    fill_inclusive(&mut state.sel_set, state.sel_anchor, idx);
}

/// Ctrl+单击：加减条目（至少保留一行）。
fn select_toggle(state: &mut State, idx: usize) {
    if state.items.is_empty() {
        return;
    }
    let idx = idx.min(state.items.len() - 1);
    if state.sel_set.is_empty() {
        state.sel_set.insert(state.selected.min(state.items.len() - 1));
    }
    if state.sel_set.contains(&idx) {
        if state.sel_set.len() > 1 {
            state.sel_set.remove(&idx);
        }
    } else {
        state.sel_set.insert(idx);
    }
    state.selected = if state.sel_set.contains(&idx) {
        idx
    } else {
        *state.sel_set.iter().next().unwrap_or(&0)
    };
    state.sel_anchor = idx;
}

fn clamp_selection(state: &mut State) {
    let n = state.items.len();
    if n == 0 {
        state.selected = 0;
        state.sel_anchor = 0;
        state.sel_set.clear();
        return;
    }
    state.selected = state.selected.min(n - 1);
    state.sel_anchor = state.sel_anchor.min(n - 1);
    state.sel_set.retain(|&i| i < n);
    if state.sel_set.is_empty() {
        state.sel_set.insert(state.selected);
    } else if !state.sel_set.contains(&state.selected) {
        state.selected = *state.sel_set.iter().next().unwrap_or(&0);
    }
}

/// 把 `preview` 切成 (命中前, 命中, 命中后) 三段。
///
/// `ql` 为调用方预计算的小写查询（每刷新一次只算一次，不要每行重复算）。
///
/// 命中优先级：
/// 1. **整串字面**——查询带空格且原文真的含这个串时最精确；
/// 2. **逐 token**——与检索侧 `text_matches_query` 的 AND 分词同构：每段
///    先试字面、再试拼音/首字母，最后取各段区间的包络；
/// 3. 全不中 → 返回三个空串（调用方整段显示、不高亮）。
///
/// 第 2 步是「输入 pingjie / pingj / pin，『萍姐』也亮起来」的关键：DB 侧按
/// 拼音 blob（连写串）的子串命中，只按字面找高亮会让整批拼音结果
/// "搜到了却一行都不亮"。区间计算在 `clipx_core::pinyin` 里，与检索判定同一份实现。
pub(crate) fn split_hit(preview: &str, ql: &str) -> (String, String, String) {
    let empty = || (String::new(), String::new(), String::new());
    if ql.is_empty() {
        return empty();
    }
    if let Some(hit) = split_hit_literal(preview, ql) {
        return hit;
    }
    let spans = pinyin_hit_spans(preview, ql);
    if spans.is_empty() {
        return empty();
    }
    let start = spans.iter().map(|s| s.0).min().unwrap_or(0);
    let end = spans.iter().map(|s| s.1).max().unwrap_or(0);
    chars_split(preview, start, end)
}

/// 整串字面命中。用 `get` 安全切片：小写化可能改变字节长度，直接按下标切会 panic。
fn split_hit_literal(preview: &str, ql: &str) -> Option<(String, String, String)> {
    let pl = preview.to_lowercase();
    let byte = pl.find(ql)?;
    let end = byte + ql.len();
    Some((
        preview.get(..byte)?.to_string(),
        preview.get(byte..end)?.to_string(),
        preview.get(end..)?.to_string(),
    ))
}

/// 按 **字符**（非字节）下标切三段，越界自动收敛。
fn chars_split(text: &str, start: usize, end: usize) -> (String, String, String) {
    let t: Vec<char> = text.chars().collect();
    let s = start.min(t.len());
    let e = end.min(t.len()).max(s);
    (
        t[..s].iter().collect(),
        t[s..e].iter().collect(),
        t[e..].iter().collect(),
    )
}

/// 搜索会话缓存：上轮查询的条件 + 完整结果集（仅历史 Db 行）。
/// query 扩展（打字）时，若结果集完备（未被 limit 截断）则内存过滤复用，
/// 不再每键全量扫 DB——连续输入总耗时 ≈ 首查 + 每次 O(上轮行数)。
/// `lower`/`blob` 按行缓存一次（listary #6）：扩展键只做子串扫描，
/// 不再每键重算 `to_lowercase` + blob（200 行约省 2~4ms）。
#[derive(Clone)]
struct SessionRow {
    meta: EntryMeta,
    lower: String,
    blob: String,
}

/// 搜索会话缓存：上轮查询的条件 + 完整结果集（仅历史 Db 行）。
/// query 扩展（打字）时，若结果集完备（未被 limit 截断）则内存过滤复用，
/// 不再每键全量扫 DB——连续输入总耗时 ≈ 首查 + 每次 O(上轮行数)。
#[derive(Default)]
struct SearchSession {
    query: String,
    kind: Option<EntryKind>,
    source: Option<String>,
    deep: bool,
    complete: bool,
    rows: Vec<SessionRow>,
}

/// 会话复用判定（纯函数）：新查询相对旧查询只允许"加 token"或"token 前缀扩展"；
/// 收缩/换 token/换过滤条件一律回 DB 全查。
/// 扩展对需过变体覆盖检查：新 token 的每个归一变体都含旧 token 的任一变体作子串，
/// 否则新匹配可能是旧集之外的行（如分词歧义），回 DB 保正确。
/// 深搜永不复用（full_text/OCR 不在内存侧）。
fn session_reusable(
    old_q: &str,
    old_kind: Option<EntryKind>,
    old_src: Option<&str>,
    old_deep: bool,
    old_complete: bool,
    new_q: &str,
    new_kind: Option<EntryKind>,
    new_src: Option<&str>,
    new_deep: bool,
) -> bool {
    if !old_complete || old_deep || new_deep {
        return false;
    }
    if old_kind != new_kind || old_src != new_src {
        return false;
    }
    let old: Vec<&str> = old_q.split_whitespace().collect();
    let new: Vec<&str> = new_q.split_whitespace().collect();
    if old.is_empty() || new.is_empty() {
        return false;
    }
    let mut used = vec![false; new.len()];
    for o in &old {
        let mut ok = false;
        for (j, n) in new.iter().enumerate() {
            if used[j] || !n.starts_with(o) {
                continue;
            }
            // 扩展对：新变体逐个含旧变体之一（子串），否则回 DB。
            let o_vars = canonical_query_variants(&o.to_lowercase());
            if canonical_query_variants(&n.to_lowercase())
                .iter()
                .all(|v| o_vars.iter().any(|ov| v.contains(ov.as_str())))
            {
                used[j] = true;
                ok = true;
                break;
            }
        }
        if !ok {
            return false;
        }
    }
    true
}

/// 融合排序（位布局见 docs/search-scoring.md）：u64 分段分，高位优先 —
/// ext ‖ pinned ‖ match(3bit) ‖ affinity ‖ freq(20bit) ‖ recency(38bit，秒)。
/// 空查询 tier 全 0，退化为 pinned ‖ affinity ‖ freq ‖ recency。
fn rank_results(items: &mut [ListItem], query: &str, affinity_exe: &str) {
    let q = query.trim().to_lowercase();
    // Schwartzian：每行的小写预览与分只算一次。原来 sort_by 的每次比较都调
    // 两次 to_lowercase，2000 行约 2 万次全行小写化，是有查询时组行的主开销。
    let mut lowered = Vec::with_capacity(items.len());
    let mut scores = Vec::with_capacity(items.len());
    for m in items.iter() {
        let pl = m.meta.preview.to_lowercase();
        scores.push(rank_score(m, &pl, &q, affinity_exe));
        lowered.push(pl);
    }
    let mut idx: Vec<usize> = (0..items.len()).collect();
    idx.sort_by(|&a, &b| scores[b].cmp(&scores[a]));
    let mut tmp = Vec::with_capacity(items.len());
    for i in idx {
        tmp.push(items[i].clone());
    }
    items.clone_from_slice(&tmp);
}

fn rank_score(m: &ListItem, preview_lower: &str, q: &str, affinity_exe: &str) -> u64 {
    let ext = matches!(m.id, ItemId::Ext(..)) as u64;
    let pinned = m.meta.pinned as u64;
    // match：5 精确相等 / 4 字面前缀 / 3 拼音起始 / 2 字面包含 / 1 其他命中 / 0 无信号。
    // 相对顺序沿用旧 f64 分（拼音起始 18 > 字面包含 10），只把"时间衰减"换成显式段。
    let tier: u64 = if q.is_empty() {
        0
    } else if *preview_lower == *q {
        5
    } else if preview_lower.starts_with(q) {
        4
    } else if pinyin_starts_at_zero(&m.meta.preview, q) {
        3
    } else if preview_lower.contains(q) {
        2
    } else {
        1
    };
    let affinity = (!affinity_exe.is_empty() && m.meta.source_app == affinity_exe) as u64;
    let freq = (m.meta.use_count.max(0) as u64).min((1 << 20) - 1);
    let recency = ((m.meta.last_used_ms.max(0) as u64) / 1000).min((1u64 << 38) - 1);
    (ext << 63) | (pinned << 62) | (tier << 59) | (affinity << 58) | (freq << 38) | recency
}

/// 拼音命中是否从 0 起始（起始命中 > 中间命中，旧 `pinyin_rank_bonus` 语义）。
/// 只对字面未命中的行调用，代价是每行一次逐字扫描，
/// 文本已被 `truncate_preview`/blob 上限约束在百字量级，可忽略。
fn pinyin_starts_at_zero(preview: &str, q: &str) -> bool {
    match pinyin_hit_span(preview, q) {
        Some((0, _)) => true,
        _ => false,
    }
}

fn handle_enter_paste(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    with_newlines: bool,
) {
    // 队列模式的键盘口径不能依赖普通列表的 Ctrl/Shift 多选标记：用户用 Alt+点击
    // 排好的是 batch_queue，sel_set 可能只有最后点击的一行。
    if state.settings.batch_mode != "Off" {
        let multi_selected = state.sel_set.len() > 1;
        let selected_ids: Vec<ItemId> = selected_indices(state)
            .iter()
            .filter_map(|&i| state.items.get(i).map(|m| m.id))
            .collect();

        let plan = queue_enter_plan(
            &state.settings.batch_mode,
            &state.batch_queue,
            &selected_ids,
            multi_selected,
            with_newlines,
        );

        #[cfg(windows)]
        crate::win_popup::write_data_log(
            "batch_paste.log",
            &format!(
                "enter newline={with_newlines} mode={} queued={} selected={} multi={multi_selected} plan={}",
                state.settings.batch_mode,
                state.batch_queue.len(),
                ids_brief(&selected_ids),
                match &plan {
                    QueueEnterPlan::Paste(ids) => format!("paste {}", ids_brief(ids)),
                    QueueEnterPlan::Fallback => "fallback".to_string(),
                }
            ),
        );

        match plan {
            QueueEnterPlan::Paste(ids) => {
                let entries = entries_by_ids(state, deps, &ids);
                if entries.is_empty() {
                    // 队列指令解析失败时不能退回普通单选：否则用户看到的就是
                    // “明明排的是 1/2/3，却贴了最后高亮行”。保留队列并提示。
                    notify_error(state, deps, "队列条目暂时无法读取，请重试；队列已保留");
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "batch_paste.log",
                        &format!("enter abort: no resolved entries for {}", ids_brief(&ids)),
                    );
                    return;
                }

                let pasted_ids: Vec<ItemId> = entries.iter().map(|(id, _)| *id).collect();
                // 单条不额外追加换行，保持与普通单条 Enter/Ctrl+Enter 一致。
                let append_separators = with_newlines && entries.len() > 1;
                if paste_ordered(
                    state,
                    deps,
                    clipboard,
                    &entries,
                    append_separators,
                ) {
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "batch_paste.log",
                        &format!("enter pasted {}", ids_brief(&pasted_ids)),
                    );
                    dequeue_pasted_ids(state, deps, &pasted_ids);
                } else {
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "batch_paste.log",
                        &format!("enter paste failed; queue retained: {}", ids_brief(&ids)),
                    );
                }
                return;
            }
            QueueEnterPlan::Fallback => {
                // 合成粘贴期间阻塞过逻辑线程，Enter 自动重复/同键双路事件可能在
                // 整队出队后才到达。此时旧单选兜底会把最后点击项再入队/再贴一次，
                // 表现为 113、234 或“总是多贴最后一项”。短窗口内直接吞掉尾随事件。
                let now = std::time::Instant::now();
                if enter_repeat_guard(state.last_paste_at, now) {
                    #[cfg(windows)]
                    crate::win_popup::write_data_log(
                        "batch_paste.log",
                        "enter fallback suppressed by recent-paste guard",
                    );
                    return;
                }
            }
        }
    }

    paste_selection(state, deps, clipboard, with_newlines);
}

fn ids_brief(ids: &[ItemId]) -> String {
    const LIMIT: usize = 32;
    let shown: Vec<String> = ids
        .iter()
        .take(LIMIT)
        .map(|id| format!("{id:?}"))
        .collect();
    if ids.len() > LIMIT {
        format!("[{} ... +{}]", shown.join(","), ids.len() - LIMIT)
    } else {
        format!("[{}]", shown.join(","))
    }
}

fn enter_repeat_guard(last_paste_at: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    // 与单条粘贴既有 350ms 防连贴窗口对齐，并覆盖粘贴函数尾部固定等待。
    last_paste_at
        .map(|t| now.duration_since(t) < Duration::from_millis(500))
        .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueueEnterPlan {
    Paste(Vec<ItemId>),
    Fallback,
}

/// 队列模式 Enter / Ctrl+Enter 的纯决策核心。
///
/// - 显式多选时只贴选中子集，但顺序按队列消费序；
/// - 没有多选标记时，Ctrl+Enter 贴整个队列，Enter 贴当前队首；
/// - 队列空且不是多选时交回旧逻辑（单选 Enter = 入队/推进）。
fn queue_enter_plan(
    mode: &str,
    queue: &[ItemId],
    selected_ids: &[ItemId],
    multi_selected: bool,
    with_newlines: bool,
) -> QueueEnterPlan {
    if multi_selected && !selected_ids.is_empty() {
        let ordered = order_ids_by_queue(selected_ids, queue, mode);
        if with_newlines {
            return QueueEnterPlan::Paste(ordered);
        }
        return ordered
            .first()
            .copied()
            .map(|id| QueueEnterPlan::Paste(vec![id]))
            .unwrap_or(QueueEnterPlan::Fallback);
    }

    if with_newlines {
        if queue.is_empty() {
            QueueEnterPlan::Fallback
        } else {
            QueueEnterPlan::Paste(consumption_queue_ids(mode, queue))
        }
    } else {
        queue_next(mode, queue)
            .map(|id| QueueEnterPlan::Paste(vec![id]))
            .unwrap_or(QueueEnterPlan::Fallback)
    }
}

fn consumption_queue_ids(mode: &str, queue: &[ItemId]) -> Vec<ItemId> {
    if mode == "Lifo" {
        queue.iter().rev().copied().collect()
    } else {
        queue.to_vec()
    }
}

fn entries_by_ids(
    state: &State,
    deps: &LogicDeps,
    ids: &[ItemId],
) -> Vec<(ItemId, EntryKind)> {
    ids.iter()
        .filter_map(|id| item_by_id(state, deps, *id).map(|item| (item.id, item.meta.kind)))
        .collect()
}

/// 多选粘贴时按队列消费顺序排序。
///
/// 队列内部始终保存入队顺序；FIFO 从队首消费，LIFO 从队尾消费。选中集合里
/// 不属于当前队列的条目保留原列表顺序，并稳定排在队列条目之后，避免漏贴。
fn order_ids_by_queue(ids: &[ItemId], queue: &[ItemId], mode: &str) -> Vec<ItemId> {
    let consumption = consumption_queue_ids(mode, queue);
    let mut ranked: Vec<(usize, usize, ItemId)> = ids
        .iter()
        .enumerate()
        .map(|(original_index, id)| {
            let queue_rank = consumption
                .iter()
                .position(|qid| qid == id)
                .unwrap_or(usize::MAX);
            (queue_rank, original_index, *id)
        })
        .collect();

    ranked.sort_by_key(|(queue_rank, original_index, _)| (*queue_rank, *original_index));
    ranked.into_iter().map(|(_, _, id)| id).collect()
}

fn order_entries_by_queue(
    entries: Vec<(ItemId, EntryKind)>,
    queue: &[ItemId],
    mode: &str,
) -> Vec<(ItemId, EntryKind)> {
    let ids: Vec<ItemId> = entries.iter().map(|(id, _)| *id).collect();
    let ordered_ids = order_ids_by_queue(&ids, queue, mode);
    ordered_ids
        .into_iter()
        .filter_map(|id| {
            entries
                .iter()
                .find(|(entry_id, _)| *entry_id == id)
                .copied()
        })
        .collect()
}

fn paste_selection(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    with_newlines: bool,
) {
    if state.settings.batch_mode != "Off" {
        activate_item(state, deps, clipboard, state.selected);
        return;
    }
    let idxs = selected_indices(state);
    if idxs.len() <= 1 {
        activate_item(
            state,
            deps,
            clipboard,
            idxs.first().copied().unwrap_or(state.selected),
        );
        return;
    }
    let ids: Vec<(ItemId, EntryKind)> = idxs
        .iter()
        .filter_map(|&i| state.items.get(i).map(|m| (m.id, m.meta.kind)))
        .collect();
    paste_ordered(state, deps, clipboard, &ids, with_newlines);
}

fn is_text_seg(id: ItemId, kind: EntryKind) -> bool {
    matches!(id, ItemId::Ext(..)) || matches!(kind, EntryKind::Text | EntryKind::RichText)
}

#[derive(Debug, Clone, PartialEq)]
enum PasteSeg {
    Single(ItemId, EntryKind),
    MergeText(Vec<(ItemId, EntryKind)>),
    MergeFiles(Vec<(ItemId, EntryKind)>),
}

/// 对齐 WPF `BuildAdjacentRuns`：文本 vs 非文本分段；段内 ≥2 条再合并。
fn adjacent_paste_segs(ids: &[(ItemId, EntryKind)]) -> Vec<PasteSeg> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let anchor_text = is_text_seg(ids[i].0, ids[i].1);
        let mut run = vec![ids[i]];
        i += 1;
        while i < ids.len() && is_text_seg(ids[i].0, ids[i].1) == anchor_text {
            run.push(ids[i]);
            i += 1;
        }
        if run.len() >= 2 && anchor_text {
            out.push(PasteSeg::MergeText(run));
        } else if run.len() >= 2 {
            out.push(PasteSeg::MergeFiles(run));
        } else {
            for (id, kind) in run {
                out.push(PasteSeg::Single(id, kind));
            }
        }
    }
    out
}

fn paste_nl() -> &'static str {
    if cfg!(windows) {
        "\r\n"
    } else {
        "\n"
    }
}

fn paste_ordered(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    ids: &[(ItemId, EntryKind)],
    with_newlines: bool,
) -> bool {
    if ids.is_empty() {
        return false;
    }
    let merge = state.settings.batch_merge_text;
    let for_console = {
        #[cfg(windows)]
        {
            paste::is_console_target(state.foreground_at_show)
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    if merge && ids.iter().all(|(id, k)| is_text_seg(*id, *k)) {
        let Some(merged) = write_merged_clipboard(
            ids,
            deps,
            clipboard,
            &state.settings,
            with_newlines,
            for_console,
        ) else {
            return false;
        };
        apply_merged_write(state, deps, merged, ids);
        finish_paste(state);
        if state.window_pinned {
            refresh(state, deps, true);
        }
        return true;
    }
    let segs = if merge {
        adjacent_paste_segs(ids)
    } else {
        ids.iter()
            .copied()
            .map(|(id, k)| PasteSeg::Single(id, k))
            .collect()
    };
    run_paste_segments(state, deps, clipboard, &segs, ids, with_newlines)
}

fn run_paste_segments(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    segs: &[PasteSeg],
    orig: &[(ItemId, EntryKind)],
    with_newlines: bool,
) -> bool {
    if segs.is_empty() {
        return false;
    }
    let target = {
        state.foreground_at_show
    };
    let pinned = state.window_pinned;
    if !pinned {
        hide_popup(state);
    }
    let own = crate::mouse_hook::POPUP_HWND.load(std::sync::atomic::Ordering::SeqCst);
    let mut any_merged = false;
    let mut ok_any = false;
    for (i, seg) in segs.iter().enumerate() {
        let after_image = match seg {
            PasteSeg::Single(_, kind) => matches!(kind, EntryKind::Image | EntryKind::Files),
            PasteSeg::MergeFiles(_) => true,
            PasteSeg::MergeText(_) => false,
        };
        let ok = match seg {
            PasteSeg::Single(id, kind) => paste_one_id(
                state,
                deps,
                clipboard,
                *id,
                *kind,
                with_newlines && is_text_seg(*id, *kind),
                i == 0,
                target,
            ),
            PasteSeg::MergeText(group) => {
                any_merged = true;
                if let Some(m) = write_merged_clipboard(
                    group,
                    deps,
                    clipboard,
                    &state.settings,
                    with_newlines,
                    paste::is_console_target(target),
                ) {
                    apply_merged_write(state, deps, m, group);
                    send_segment_paste(state, target, i == 0);
                    true
                } else {
                    false
                }
            }
            PasteSeg::MergeFiles(group) => {
                any_merged = true;
                if let Some(m) = write_merged_clipboard(
                    group,
                    deps,
                    clipboard,
                    &state.settings,
                    false,
                    paste::is_console_target(target),
                ) {
                    apply_merged_write(state, deps, m, group);
                    send_segment_paste(state, target, i == 0);
                    true
                } else {
                    false
                }
            }
        };
        ok_any |= ok;
        if i + 1 < segs.len() {
            paste::wait_clipboard_consumed(own, after_image);
            std::thread::sleep(Duration::from_millis(22));
        }
    }
    if !any_merged {
        for (id, _) in orig.iter().rev() {
            touch_pasted(state, deps, *id);
        }
    }
    state.last_paste_at = Some(std::time::Instant::now());
    if pinned {
        refresh(state, deps, true);
    }
    std::thread::sleep(Duration::from_millis(85));
    ok_any
}

fn send_segment_paste(state: &State, target: isize, first: bool) {
    if !state.settings.paste_simulate {
        return;
    }
    if first {
        std::thread::sleep(Duration::from_millis(80));
        win_popup::restore_foreground(target);
        std::thread::sleep(Duration::from_millis(30));
    } else {
        win_popup::restore_foreground(target);
        std::thread::sleep(Duration::from_millis(15));
    }
    paste::send_paste(paste::paste_mode_for_target(
        target,
        &state.settings.paste_mode,
    ));
}

fn paste_one_id(
    state: &State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    id: ItemId,
    kind: EntryKind,
    append_nl: bool,
    first: bool,
    target: isize,
) -> bool {
    let Some(item) = item_by_id(state, deps, id) else {
        return false;
    };
    let for_console = paste::is_console_target(target);
    let wrote = if append_nl {
        write_entry_text_nl(&item, deps, clipboard, &state.settings, for_console)
    } else {
        write_entry_clipboard(&item, deps, clipboard, &state.settings, for_console)
    };
    if !wrote {
        return false;
    }
    let _ = kind;
    send_segment_paste(state, target, first);
    true
}

fn write_entry_text_nl(
    item: &ListItem,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    settings: &Settings,
    for_console: bool,
) -> bool {
    let Some(ctx) = clipboard else {
        return false;
    };
    let meta = &item.meta;
    let mut text = if let Some(idx) = phrase_idx(item.id) {
        settings
            .phrases
            .get(idx)
            .map(|p| p.content.clone())
            .unwrap_or_default()
    } else {
        deps.store.get_text(meta.id).unwrap_or_default()
    };
    if text.is_empty() {
        return false;
    }
    if for_console {
        text = paste::normalize_console_text(&text);
        text.push('\n');
    } else {
        text.push_str(paste_nl());
    }
    deps.gate.arm();
    paste::write_text(ctx, &text).is_ok()
}

fn apply_merged_write(
    state: &State,
    deps: &LogicDeps,
    merged: MergedWrite,
    ids: &[(ItemId, EntryKind)],
) {
    match merged {
        MergedWrite::Text(text) => {
            // 对齐 WPF InsertBatchMergedEntry：合并产物入库（门已 arm，不会自采）。
            if let Err(e) = deps.store.insert(NewEntry::from_text(text)) {
                eprintln!("合并粘贴入库失败: {e}");
            }
        }
        MergedWrite::Files(paths) => {
            if let Err(e) = deps.store.insert(NewEntry::from_files(paths)) {
                eprintln!("合并文件入库失败: {e}");
            }
        }
        MergedWrite::Plain => {
            for (id, _) in ids.iter().rev() {
                touch_pasted(state, deps, *id);
            }
        }
    }
}

enum MergedWrite {
    /// 多段文本拼成一段（WPF 合并粘贴产物）。
    Text(String),
    /// 多文件/图落成一组 FileDrop。
    Files(Vec<String>),
    /// 写了剪贴板但没有新历史行（关合并时的一次写出）。
    Plain,
}

fn write_merged_clipboard(
    ids: &[(ItemId, EntryKind)],
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    settings: &Settings,
    with_newlines: bool,
    for_console: bool,
) -> Option<MergedWrite> {
    let ctx = clipboard?;
    let mut texts = Vec::new();
    let mut images = Vec::new();
    let mut files = Vec::new();
    for &(id, kind) in ids {
        if let Some(idx) = phrase_idx(id) {
            if let Some(p) = settings.phrases.get(idx) {
                texts.push(p.content.clone());
            }
            continue;
        }
        let ItemId::Db(db) = id else {
            continue;
        };
        match kind {
            EntryKind::Text | EntryKind::RichText => {
                if let Some(t) = deps.store.get_text(db) {
                    texts.push(t);
                }
            }
            EntryKind::Image => {
                if let Some(img) = deps.store.get_image(db) {
                    images.push(img);
                }
            }
            EntryKind::Files => {
                if let Some(p) = deps.store.get_files(db) {
                    files.extend(p);
                }
            }
        }
    }
    deps.gate.arm();
    if !files.is_empty() || !images.is_empty() {
        let mut drop_files = files;
        let dir = std::env::temp_dir().join("clipx-paste");
        if std::fs::create_dir_all(&dir).is_ok() {
            for (i, img) in images.iter().enumerate() {
                let p = dir.join(format!("clipx-img-{i}.png"));
                if std::fs::write(&p, &img.blob).is_ok() {
                    drop_files.push(p.to_string_lossy().into_owned());
                }
            }
        }
        if paste::write_files(ctx, &drop_files).is_ok() {
            return Some(if drop_files.len() >= 2 {
                MergedWrite::Files(drop_files)
            } else {
                MergedWrite::Plain
            });
        }
        return None;
    }
    if texts.is_empty() {
        return None;
    }
    let joined = if with_newlines {
        let sep = if for_console { "\n" } else { paste_nl() };
        texts.join(sep)
    } else {
        texts.concat()
    };
    if paste::write_text_for_target(ctx, &joined, for_console).is_ok() {
        return Some(if texts.len() >= 2 {
            MergedWrite::Text(joined)
        } else {
            MergedWrite::Plain
        });
    }
    None
}

fn finish_paste(state: &mut State) {
    state.last_paste_at = Some(std::time::Instant::now());
    let target = {
        state.foreground_at_show
    };
    if !state.window_pinned {
        hide_popup(state);
    }
    if state.settings.paste_simulate {
        std::thread::sleep(Duration::from_millis(80));
        win_popup::restore_foreground(target);
        std::thread::sleep(Duration::from_millis(30));
        paste::send_paste(paste::paste_mode_for_target(
            target,
            &state.settings.paste_mode,
        ));
    }
}

fn paste_ocr(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    let Some(item) = state.items.get(idx).cloned() else {
        return;
    };
    let meta = &item.meta;
    let Some(ctx) = clipboard else {
        return;
    };
    let preview_image = state.preview_open
        && state.items.get(state.selected).map(|m| m.meta.id) == Some(meta.id)
        && state.preview.as_ref().is_some_and(|p| p.has_image);
    let text = if meta.kind == EntryKind::Image
        || (meta.kind == EntryKind::Files && preview_image)
    {
        // 预览开着且同条目：用展示合并文本（所见即所得），否则库原文。
        preview_image_text(state, meta.id)
            .or_else(|| deps.store.get_ocr_text(meta.id))
            .unwrap_or_default()
    } else if meta.kind == EntryKind::Files {
        deps.store.get_ocr_text(meta.id).unwrap_or_default()
    } else {
        deps.store.get_text(meta.id).unwrap_or_default()
    };
    if text.trim().is_empty() {
        return;
    }
    deps.gate.arm();
    if paste::write_text(ctx, &text).is_err() {
        return;
    }
    finish_paste(state);
}

/// 预览开着且正看该条目时，取展示文本（块合并后）；否则 None 走库。
fn preview_image_text(state: &State, id: i64) -> Option<String> {
    if !state.preview_open {
        return None;
    }
    let cur = state.items.get(state.selected).map(|m| m.meta.id)?;
    if cur != id {
        return None;
    }
    state
        .preview
        .as_ref()
        .map(|p| p.text.clone())
        .filter(|t| !t.trim().is_empty())
}

/// 只复制 OCR 文字（不模拟 Ctrl+V），写完收起弹窗。
/// 图片条目取 OCR 文本；文本条目取正文（菜单只在 OCR 非空的图片行显示，文本行走不到这里）。
fn copy_ocr(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
) {
    let Some(item) = state.items.get(idx).cloned() else {
        return;
    };
    let meta = &item.meta;
    let Some(ctx) = clipboard else {
        return;
    };
    let preview_image = state.preview_open
        && state.items.get(state.selected).map(|m| m.meta.id) == Some(meta.id)
        && state.preview.as_ref().is_some_and(|p| p.has_image);
    let text = if meta.kind == EntryKind::Image {
        // 预览开着且同条目：用展示合并文本（所见即所得），否则库原文。
        preview_image_text(state, meta.id).unwrap_or_else(|| {
            deps.store
                .get_ocr(meta.id)
                .and_then(|o| o.text)
                .unwrap_or_default()
        })
    } else if meta.kind == EntryKind::Files {
        if preview_image {
            preview_image_text(state, meta.id).unwrap_or_default()
        } else {
            deps.store.get_ocr_text(meta.id).unwrap_or_default()
        }
    } else {
        deps.store.get_text(meta.id).unwrap_or_default()
    };
    if text.trim().is_empty() {
        return;
    }
    deps.gate.arm();
    if paste::write_text(ctx, &text).is_ok() {
        hide_popup(state);
    }
}

/// 复制当前图上选区：写剪贴板（gate 武装，监控会收进左侧列表），
/// 成功后清选区 + toast，给一点「复制完成」的交互反馈。
fn copy_preview_sel(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    let text = preview_sel_text_now(state);
    if text.trim().is_empty() {
        return;
    }
    copy_text_and_record(state, deps, clipboard, &text, "已复制选区");
}

fn copy_text_and_record(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    text: &str,
    toast: &str,
) {
    if text.trim().is_empty() {
        return;
    }
    let Some(ctx) = clipboard else {
        return;
    };
    // 门挡监控自采；选区复制是用户主动「拷进历史」，这里显式入库。
    deps.gate.arm();
    if paste::write_text(ctx, text).is_err() {
        notify_error(state, deps, "复制失败");
        return;
    }
    let inserted_id = match deps.store.insert(NewEntry::from_text(text.to_string())) {
        Ok(InsertOutcome::Inserted(id) | InsertOutcome::Bumped(id)) => Some(id),
        Err(e) => {
            eprintln!("选区复制入库失败: {e}");
            notify_error(state, deps, "已复制，但写入历史失败");
            return;
        }
    };
    state.preview_sel = None;
    state.preview_sel_text = None;
    // 废掉会话缓存，否则空查询以外的复用路径可能看不到刚插入的行。
    state.search_session = SearchSession::default();
    if let Some(id) = inserted_id {
        let snip: String = text.chars().take(48).collect();
        state.pending_list_insert = Some((id, snip));
    }
    // 保住当前预览条目（多半是正在 OCR 的那张图 / 正在看的文档），只让列表顶上冒出新行。
    let stay = state.items.get(state.selected).map(|it| it.id);
    state.first_visible = 0;
    if state.visible {
        refresh(state, deps, false);
        if let Some(id) = stay {
            if let Some(idx) = state.items.iter().position(|it| it.id == id) {
                if idx != state.selected {
                    select_single(state, idx);
                    // 不要 ensure_selection_visible：会把 first_visible 拉离顶部，新行滚出视口像「没刷」。
                    state.first_visible = 0;
                    push_ui(state);
                }
            }
        }
    } else {
        push_ui(state);
    }
    notify(state, deps, toast);
}
fn preview_sel_text_now(state: &State) -> String {
    if let Some(t) = state.preview_sel_text.as_ref() {
        if !t.trim().is_empty() {
            return t.clone();
        }
    }
    let Some(p) = state.preview.as_ref() else {
        return String::new();
    };
    let Some(r) = state.preview_sel else {
        return String::new();
    };
    ocr_lines_in_rect(&p.ocr_lines, r[0], r[1], r[2], r[3])
}

fn search_preview_sel(state: &mut State, deps: &LogicDeps) {
    let text = preview_sel_text_now(state);
    let q = text.trim();
    if q.is_empty() {
        notify(state, deps, "先选中一段文字再搜索");
        return;
    }
    let enc = urlencoding_minimal(q);
    let url = format!("https://www.bing.com/search?q={enc}");
    if crate::update::open_url(&url) {
        notify(state, deps, "已打开搜索");
    } else {
        notify_error(state, deps, "打开搜索失败");
    }
}

pub(crate) fn urlencoding_minimal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn paste_as_file(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
    idx: usize,
    as_json: bool,
) {
    let Some(item) = state.items.get(idx).cloned() else {
        return;
    };
    let meta = &item.meta;
    let Some(ctx) = clipboard else {
        return;
    };
    let stamp = now_ms();
    let files = if as_json {
        let payload = serde_json::json!({
            "kind": meta.kind.as_i64(),
            "preview": meta.preview,
            "source_app": meta.source_app,
            "text": deps.store.get_text(meta.id),
            "files": deps.store.get_files(meta.id),
            "ocr": deps.store.get_ocr(meta.id).and_then(|o| o.text),
        });
        let bytes = serde_json::to_vec_pretty(&payload).unwrap_or_default();
        vec![(format!("clipx-{stamp}.json"), bytes)]
    } else {
        match meta.kind {
            EntryKind::Image => {
                let Some(img) = deps.store.get_image(meta.id) else {
                    return;
                };
                vec![(format!("clipx-{stamp}.png"), img.blob)]
            }
            EntryKind::Files => {
                if let Some(paths) = deps.store.get_files(meta.id) {
                    deps.gate.arm();
                    if paste::write_files(ctx, &paths).is_ok() {
                        finish_paste(state);
                    }
                }
                return;
            }
            _ => {
                let text = deps.store.get_text(meta.id).unwrap_or(meta.preview.clone());
                vec![(format!("clipx-{stamp}.txt"), text.into_bytes())]
            }
        }
    };
    deps.gate.arm();
    if paste::write_temp_files(ctx, &files).is_ok() {
        finish_paste(state);
    }
}

fn save_image_to_temp(
    state: &mut State,
    deps: &LogicDeps,
    meta: &EntryMeta,
    clipboard: Option<&ClipboardContext>,
) {
    if meta.kind != EntryKind::Image {
        return;
    }
    let Some(img) = deps.store.get_image(meta.id) else {
        return;
    };
    let dir = std::env::temp_dir().join("clipx-save");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("clipx-{}.png", now_ms()));
    if std::fs::write(&path, &img.blob).is_ok() {
        if let Some(ctx) = clipboard {
            deps.gate.arm();
            let _ = paste::write_text(ctx, &path.to_string_lossy());
        }
        notify(state, deps, crate::i18n::f1("已保存：{}", path.display()));
    }
}

fn copy_entry_path(
    state: &mut State,
    deps: &LogicDeps,
    meta: &EntryMeta,
    clipboard: Option<&ClipboardContext>,
) {
    let Some(ctx) = clipboard else {
        return;
    };
    let text = if meta.kind == EntryKind::Files {
        deps.store
            .get_files(meta.id)
            .map(|p| p.join("\n"))
            .unwrap_or_default()
    } else if meta.kind == EntryKind::Image {
        format!("clipx-image-{}", meta.id)
    } else {
        deps.store.get_text(meta.id).unwrap_or(meta.preview.clone())
    };
    if text.is_empty() {
        return;
    }
    deps.gate.arm();
    if paste::write_text(ctx, &text).is_ok() {
        hide_popup(state);
    }
}

/// 打开 / 定位文件（Files 条目，复用 clipx-jump 跨平台实现）。
/// 任一成功即收起弹窗；全部失败则提示（文件多半已移动或删除）。
fn open_files(
    state: &mut State,
    deps: &LogicDeps,
    meta: &EntryMeta,
    reveal: bool,
) {
    if meta.kind != EntryKind::Files {
        return;
    }
    let paths = deps.store.get_files(meta.id).unwrap_or_default();
    if paths.is_empty() {
        return;
    }
    let mut ok = 0;
    // 误触多文件全开会炸出十几个窗口，上限 10 个。
    for p in paths.iter().take(10) {
        let r = if reveal {
            clipx_jump::reveal(p)
        } else {
            clipx_jump::open_path(p)
        };
        if r.is_ok_and(|v| v) {
            ok += 1;
        }
    }
    if ok > 0 {
        hide_popup(state);
    } else {
        notify(state, deps, "打开失败：文件可能已移动或删除");
        push_ui(state);
    }
}

fn begin_text_edit(
    state: &mut State,
    deps: &LogicDeps,
    item: &ListItem,
) {
    let meta = &item.meta;
    if matches!(item.id, ItemId::Ext(..))
        || !matches!(meta.kind, EntryKind::Text | EntryKind::RichText)
    {
        push_ui(state);
        return;
    }
    let text = deps.store.get_text(meta.id).unwrap_or_default();
    state.text_edit = Some(TextEdit {
        id: meta.id,
        buffer: text,
    });
    sync_edit_chrome(state);
    push_ui(state);
}

fn handle_text_edit_key(
    k: KeyEvt,
    state: &mut State,
    deps: &LogicDeps,
) {
    match k {
        KeyEvt::Esc => {
            state.text_edit = None;
            sync_edit_chrome(state);
            push_ui(state);
        }
        KeyEvt::CtrlEnter => commit_text_edit(state, deps),
        _ => {}
    }
}

fn commit_text_edit(
    state: &mut State,
    deps: &LogicDeps,
) {
    let Some(edit) = state.text_edit.take() else {
        return;
    };
    if edit.buffer.trim().is_empty() {
        state.text_edit = Some(edit);
        return;
    }
    let _ = deps.store.update_text(edit.id, edit.buffer);
    sync_edit_chrome(state);
    refresh(state, deps, false);
}

fn batch_flush_all(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if state.batch_queue.is_empty() {
        return;
    }
    let mode = state.settings.batch_mode.clone();
    let ordered_ids = consumption_queue_ids(&mode, &state.batch_queue);
    let ids = entries_by_ids(state, deps, &ordered_ids);
    if !paste_ordered(state, deps, clipboard, &ids, false) {
        return;
    }
    let pasted_ids: Vec<ItemId> = ids.iter().map(|(id, _)| *id).collect();
    dequeue_pasted_ids(state, deps, &pasted_ids);
}

fn batch_enqueue_latest(
    state: &mut State,
    deps: &LogicDeps,
    clipboard: Option<&ClipboardContext>,
) {
    if state.settings.batch_mode == "Off" {
        return;
    }
    let Some(latest) = deps.store.list_recent(1).into_iter().next() else {
        return;
    };
    let latest_id = ItemId::Db(latest.id);
    let mode = state.settings.batch_mode.clone();
    if !state.batch_queue.contains(&latest_id) {
        push_batch_queue(&mut state.batch_queue, &mode, latest_id);
    }
    // 用户刚完成的复制把系统剪贴板覆盖成了 latest。FIFO 自动入队时 latest 进队尾，
    // 但下一口仍应贴旧队首：若不把队首重新预写回剪贴板，目标应用里的原生 Ctrl+V
    // 会先贴出 latest（表现为“第一口总是最后一个入队的”），keyup 的 BatchAdvance
    // 才换成下一条，整队顺序因此错位。LIFO / FIFO 首条入队时队首就是 latest，
    // 剪贴板已经正确，无需多余写入。
    let restage_head = auto_copy_head_needs_restage(&mode, &state.batch_queue, latest_id);
    if let Some(head) = restage_head {
        stage_batch_head(state, deps, clipboard, head, "auto-copy");
    }
    sync_batch_watch(state);
}

/// 新复制自动入队后，剪贴板里是 `copied`，但队列下一口若仍是别的条目（FIFO 的旧队首），
/// 必须把队首重新预写回剪贴板，否则目标应用原生 Ctrl+V 会贴出 `copied`。
fn auto_copy_head_needs_restage(mode: &str, queue: &[ItemId], copied: ItemId) -> Option<ItemId> {
    if mode == "Off" {
        return None;
    }
    let head = queue_next(mode, queue)?;
    (head != copied).then_some(head)
}

/// 点击入队/出队后，队列下一口发生变化时返回需要重新预写回剪贴板的条目。
fn queue_changed_head(mode: &str, before: Option<ItemId>, queue: &[ItemId]) -> Option<ItemId> {
    if mode == "Off" {
        return None;
    }
    let after = queue_next(mode, queue)?;
    (Some(after) != before).then_some(after)
}

fn tray_probe_dialog(state: &mut State, deps: &LogicDeps) {
    #[cfg(windows)]
    {
        let hwnd = crate::win_popup::foreground_hwnd();
        if hwnd == 0 {
            notify_error(
                state,
                deps,
                "探测失败：当前没有前台窗口（先把目标文件对话框点成前台再试）",
            );
            return;
        }
        let class = clipx_filejump::dialog::win::class_of_pub(hwnd).unwrap_or_default();
        let proc = crate::policy::foreground_app();
        let title = clipx_filejump::dialog::win::title_of_pub(hwnd).unwrap_or_default();
        let path = custom_dialogs_path(&deps.settings_path);
        let mut store = clipx_filejump::custom::CustomStore::load(&path);
        store.rules.push(clipx_filejump::custom::CustomRule {
            class: class.clone(),
            process: proc.clone(),
            title_contains: String::new(),
            strategy: "alt_d".into(),
        });
        let _ = store.save(&path);
        clipx_filejump::custom::set_runtime_rules(store.rules);
        notify(state, deps, crate::i18n::tf("已添加规则：{class} + {proc} 「{title}」").replace("{class}", &class.to_string()).replace("{proc}", &proc.to_string()).replace("{title}", &title.to_string()));
    }
    #[cfg(not(windows))]
    {
        let _ = (state, deps);
    }
}

fn custom_dialogs_path(settings_path: &std::path::Path) -> std::path::PathBuf {
    settings_path
        .parent()
        .unwrap_or(settings_path)
        .join("custom_file_dialogs.json")
}

fn export_history(state: &mut State, deps: &LogicDeps) {
    let path = deps
        .settings_path
        .parent()
        .unwrap_or(&deps.settings_path)
        .join("clipx-export.json");
    match deps.store.export_json(&path) {
        Ok(n) => {
            notify(state, deps, crate::i18n::tf("已导出 {n} 条 → {}").replace("{n}", &n.to_string()));
        }
        Err(e) => {
            notify_error(state, deps, crate::i18n::tf("导出失败：{e}").replace("{e}", &e.to_string()));
        }
    }
}

fn import_history(
    state: &mut State,
    deps: &LogicDeps,
) {
    let path = deps
        .settings_path
        .parent()
        .unwrap_or(&deps.settings_path)
        .join("clipx-export.json");
    match deps.store.import_json(&path) {
        Ok(st) => {
            notify(state, deps, crate::i18n::f2("导入完成：新增 {}，跳过 {}", st.inserted, st.skipped_dup));
            if state.visible {
                refresh(state, deps, true);
            }
        }
        Err(e) => {
            notify_error(state, deps, crate::i18n::tf("导入失败：{e}").replace("{e}", &e.to_string()));
        }
    }
}

fn check_updates_now(state: &mut State, deps: &LogicDeps) {
    let cur = env!("CARGO_PKG_VERSION");
    // `manual = true`：只有手动检查才回投「已是最新 / 检查失败」。
    // 后台静默检查（启动 45s 后那一次）不该拿这些打扰用户。
    crate::update::spawn_delayed(
        deps.evt_tx.clone(),
        state.settings.last_update_tag.clone(),
        std::time::Duration::ZERO,
        true,
    );
    // 「检查中」也要落进「关于」组的状态行：否则用户点完只能看右下角那条会自己
    // 消失的提示条，统一窗里毫无动静（这正是「点了没反应」的观感来源）。
    push_update_state(
        state,
        deps,
        format!("正在检查更新（当前 {cur}）…"),
        true,
        -1.0,
        false,
        None,
    );
    notify(state, deps, crate::i18n::tf("正在检查更新（当前 {cur}）…").replace("{cur}", &cur.to_string()));
}

/// 把更新状态推进「关于」组「更新」区，并在统一窗打开时立即重绘。
///
/// 所有更新相关的状态变化都从这里走 —— 状态行 / 进度条 / 按钮显隐是同一份状态
/// 的三个投影，分散写会不同步。
fn push_update_state(
    state: &mut State,
    deps: &LogicDeps,
    status: impl Into<String>,
    busy: bool,
    progress: f32,
    warn: bool,
    available: Option<bool>,
) {
    state
        .settings_win
        .set_update(status, busy, progress, warn);
    if let Some(a) = available {
        state.settings_win.set_update_available(a);
    }
    // 统一窗口「关于」组读同一份回投状态，开着就同步刷新（旧窗推送已随旧窗删除）。
    if state.plugin_open {
        push_plugin(state, deps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文件型图片条目原图丢失时，正文必须先声明「原图不在磁盘」，不能只剩 OCR 文字。
    #[test]
    fn stale_image_notice_states_the_truth() {
        let path = r"C:\Users\x\AppData\LocalLow\Tencent\WeType\ClipboardTmp\1798308018079_d.jpg";
        let notice = stale_image_notice(path);
        assert!(notice.contains("已不在磁盘"), "notice={notice}");
        assert!(notice.contains(path), "必须写明原路径：{notice}");
        assert!(notice.contains("文字"), "必须说清下面是文字：{notice}");
        assert!(notice.ends_with("\n\n"), "提示与正文之间要留空行");
    }

    /// 有原图副本/缩略图 → 底栏明确说明是入库副本还是缩略图；都没有 → 报剩余行数，不谎称能看图。
    #[test]
    fn stale_image_info_prefers_thumbnail_then_text() {
        let mut image = ImageData::default();
        let info = stale_image_info(&image, &[], "第一行\n第二行\n", false);
        assert!(info.contains("原图已不在磁盘"), "info={info}");
        assert!(info.contains("2 行文字"), "info={info}");
        assert!(!info.contains("缩略图"), "没有图就不能提缩略图：{info}");

        image.w = 320;
        image.h = 200;
        let info2 = stale_image_info(&image, &[], "第一行", true);
        assert!(info2.contains("显示入库缩略图"), "info2={info2}");
        assert!(!info2.contains("行文字"), "有图时不该再报文字行数：{info2}");

        let info3 = stale_image_info(&image, &[], "第一行", false);
        assert!(info3.contains("显示入库副本"), "info3={info3}");
        assert!(!info3.contains("显示入库缩略图"), "info3={info3}");
    }

    /// 造一条最小 EntryMeta（批次排序测试只关心 id）。
    fn meta(id: i64) -> EntryMeta {
        EntryMeta {
            id,
            kind: EntryKind::Text,
            preview: format!("entry-{id}"),
            pinned: false,
            created_ms: id,
            source_app: String::new(),
            use_count: 0,
            last_used_ms: 0,
        }
    }

    /// 造一行 Db 行（路由 id = 入库 id）。
    fn item(id: i64) -> ListItem {
        ListItem {
            id: ItemId::Db(id),
            meta: meta(id),
        }
    }

    /// 造一行短语行（路由 id = Ext，meta.id 沿用 legacy 负值）。
    fn pitem(idx: usize) -> ListItem {
        ListItem {
            id: ItemId::Ext("phrases", idx as u64),
            meta: EntryMeta {
                id: phrase_entry_id(idx),
                kind: EntryKind::Text,
                preview: format!("phrase-{idx}"),
                pinned: false,
                created_ms: 0,
                source_app: String::new(),
                use_count: 0,
                last_used_ms: 0,
            },
        }
    }

    #[test]
    fn row_window_covers_visible_with_overscan() {
        // 2000 行，首行 100，可视 18：上下各 16 预留。
        assert_eq!(row_window(100, 18, 2000), (84, 134));
    }

    #[test]
    fn row_window_clamps_head_and_tail() {
        assert_eq!(row_window(0, 18, 2000), (0, 34));
        // 尾部：end 顶满 len，base 正常前伸。
        assert_eq!(row_window(1990, 18, 2000), (1974, 2000));
        // 短列表：全包。
        assert_eq!(row_window(0, 18, 10), (0, 10));
        assert_eq!(row_window(0, 18, 0), (0, 0));
    }

    #[test]
    fn row_window_first_visible_beyond_end_clamps() {
        // 越界首行（滚轮估算抖动）：base 收到 len-1 以内，不 panic。
        let (b, e) = row_window(5000, 18, 2000);
        assert!(b < 2000 && e == 2000 && b < e);
    }

    #[test]
    fn browse_paging_only_for_plain_time_order() {
        // 空查询 + 无软过滤 + 非队列视图 → 分页；普通浏览时队列非空也不退回全量。
        assert!(browse_paging_wanted("", None, false));
        assert!(browse_paging_wanted("   ", None, false));
        // 有查询词：走搜索/融合排序，不套时间序游标。
        assert!(!browse_paging_wanted("abc", None, false));
        // 软过滤是在已取结果上再筛：只取一页会把命中行漏在后面的页里。
        assert!(!browse_paging_wanted("", Some("code"), false));
        // 队列视图要按队列顺序组装，仍需完整结果映射。
        assert!(!browse_paging_wanted("", None, true));
    }

    #[test]
    fn browse_window_total_height_includes_placeholders() {
        // 450 条库：刷新后 items.len() 就是总行数（列表总高 / 滚动条按总量算），
        // 只有前 200 槽是真实行，其余是占位行。
        let (dir, deps, mut state, _keep) = paging_fixture("layout", 2000, 450);
        refresh(&mut state, &deps, true);
        assert!(state.browse.active);
        assert_eq!(state.items.len(), 450, "总槽位 = 库总行数，不是已加载数");
        assert_eq!(state.browse.total, 450);
        assert_eq!(state.browse.loaded(), 200, "首屏只填 200 槽");
        assert!(state.items[..200].iter().all(|it| !is_placeholder(it)));
        assert!(state.items[200..].iter().all(is_placeholder));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fill_browse_range_only_touches_placeholders() {
        let (dir, deps, mut state, _keep) = paging_fixture("fill", 2000, 450);
        refresh(&mut state, &deps, true);
        // 跳到中段（模拟拖滚动条）：只把落点那一槽取实，且顺带填满整页。
        assert!(fill_browse_range(&mut state, &deps, 300, 301));
        assert!(!is_placeholder(&state.items[300]), "落点槽位应变成真实行");
        assert!(state.items[300..450].iter().all(|it| !is_placeholder(it)), "整页应一起填实");
        // 已加载区间再来一次：零变化（滚动热路径上大量走这条早退）。
        assert!(!fill_browse_range(&mut state, &deps, 300, 301));
        // 重跑刷新回到「只有首页」：占位区重来、不重复不丢。
        refresh(&mut state, &deps, true);
        assert_eq!(state.browse.loaded(), 200);
        assert!(state.items[200..].iter().all(is_placeholder));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 端到端：真 Store（临时目录里的独立库）→ 首屏 200 槽实 → 滚到哪填到哪 → 填满收尾，
    /// 再验证非重置刷新保深度、重置刷新回首页。不起 UI、不碰真实 `Data/clipx.db`。
    #[test]
    fn browse_paging_end_to_end_with_real_store() {
        let (dir, deps, mut state, _keep) = paging_fixture("e2e", 2000, 450);
        refresh(&mut state, &deps, true);
        assert_eq!(state.items.len(), 450);
        assert_eq!(state.browse.loaded(), 200);

        state.visible = true; // 逻辑线程里由 show_popup 置位；测试直接给事件入口补上
        // 滚到本轮末尾附近：走 UI 同一个入口 AppEvt::ListScrolled。
        handle(AppEvt::ListScrolled(190), &mut state, &deps, None);
        assert_eq!(state.browse.loaded(), 390, "视口贴到未取区间应接着填下一页");
        // 再滚到底：剩余 60 槽填满。
        handle(AppEvt::ListScrolled(390), &mut state, &deps, None);
        assert_eq!(state.browse.loaded(), 450, "末页补齐剩余条目");
        assert!(state.items.iter().all(|it| !is_placeholder(it)), "全部槽位已成真实行");

        // 不重复不丢：id 集合恰好是 450 个。
        let mut ids: Vec<i64> = state.items.iter().map(|m| m.meta.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 450, "填页出现重复或漏行");

        // 非重置刷新（删除/置顶后的那条路径）要保住当前浏览深度，那块不能变回占位行。
        select_single(&mut state, 380);
        state.first_visible = 380;
        refresh(&mut state, &deps, false);
        assert_eq!(state.items.len(), 450, "刷新后总行数不变");
        assert_eq!(state.selected, 380, "刷新不应改掉选中下标");
        assert!(!is_placeholder(&state.items[380]), "刷新后选中的那一槽要重新取实");
        assert!(!is_placeholder(&state.items[0]), "首页仍在");

        // 重置刷新（改查询/呼出）则回到单页可见。
        refresh(&mut state, &deps, true);
        assert_eq!(state.browse.loaded(), 200);
        assert!(!is_placeholder(&state.items[0]));
        assert!(state.items[300..].iter().all(is_placeholder), "重置后深处回到占位");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// max_items 是「最多显示」而不是「每页能拿多少」：总槽位钳到上限即停。
    #[test]
    fn browse_paging_stops_at_max_items_cap() {
        let (dir, deps, mut state, _keep) = paging_fixture("cap", 250, 450);
        refresh(&mut state, &deps, true);
        assert_eq!(state.items.len(), 250, "总槽位钳到 max_items，不再往后取");
        assert_eq!(state.browse.total, 250);
        assert_eq!(state.browse.loaded(), 200);
        state.visible = true;
        handle(AppEvt::ListScrolled(190), &mut state, &deps, None);
        assert_eq!(state.browse.loaded(), 250, "第二页只补到 max_items 上限");
        assert!(state.items.iter().all(|it| !is_placeholder(it)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 造一个独立临时库 + LogicDeps + State（不起 UI、不碰真实 Data 目录）；
    /// 末尾元组是通道接收端，测试里绑住不放，模拟真实运行期一直有人收。
    #[allow(clippy::type_complexity)]
    fn paging_fixture(
        tag: &str,
        max_items: i64,
        n: usize,
    ) -> (
        std::path::PathBuf,
        LogicDeps,
        State,
        (
            std::sync::mpsc::Receiver<AppEvt>,
            std::sync::mpsc::Receiver<crate::HotkeySet>,
            std::sync::mpsc::Receiver<PreviewReq>,
        ),
    ) {
        use clipx_store::StoreLimits;
        let dir = std::env::temp_dir().join(format!("clipx-paging-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(
            &dir.join("clipx.db"),
            StoreLimits {
                max_items: 2000,
                max_image_items: 150,
            },
        )
        .unwrap();
        for i in 0..n {
            let _ = store.insert(NewEntry::from_text(format!("paging-{tag}-{i}")));
        }
        let mut s = crate::settings::Settings::default();
        s.max_items = max_items;
        let (evt_tx, evt_rx) = std::sync::mpsc::channel();
        let (hotkey_tx, hotkey_rx) = std::sync::mpsc::channel();
        let deps = LogicDeps {
            store,
            settings: s,
            gate: ClipboardGate::new(),
            evt_tx,
            tray: None,
            hotkey_tx,
            settings_path: dir.join("settings.json"),
        };
        let (ptx, prx) = std::sync::mpsc::channel();
        let state = State::new(&deps, ptx);
        (dir, deps, state, (evt_rx, hotkey_rx, prx))
    }

    #[test]
    fn keyboard_crosses_page_boundary_and_page_down_prefetches() {
        let (dir, deps, mut state, _keep) = paging_fixture("keys", 2000, 450);
        refresh(&mut state, &deps, true);
        state.visible = true;
        assert_eq!(state.browse.loaded(), 200);

        // 选中停在首屏最后一条，按 ↓：落点是占位槽位 → 先取实再落点。
        select_single(&mut state, 199);
        move_selection(&mut state, &deps, 1, false, false);
        assert_eq!(state.browse.loaded(), 400, "落进未取区间应把那一页填实");
        assert_eq!(state.selected, 200, "选中应落到下一条（现在是真实行）");
        assert!(!is_placeholder(&state.items[200]));

        // PageDown 落点也在未取区间：翻页后窗口里的行必须都是真实行，不能停在占位上。
        select_single(&mut state, 398);
        state.first_visible = 388;
        scroll_page(&mut state, &deps, 1);
        let vis = visible_rows(&state).max(1);
        let end = (state.first_visible + vis + ROW_OVERSCAN).min(state.items.len());
        assert!(
            state.items[state.first_visible..end].iter().all(|it| !is_placeholder(it)),
            "PageDown 后视口窗口内不应留占位行"
        );
        assert!(!is_placeholder(&state.items[state.selected]), "选中项必须是真实行");

        // End 键：末条是占位槽位 → 先取实再选（现在语义是「库末条」）。
        handle_key(KeyEvt::End, &mut state, &deps, None);
        assert!(!is_placeholder(&state.items[state.selected]), "End 后选中项必须是真实行");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paged_browse_keeps_deep_batch_queue_ids() {
        // FIFO/LIFO 队列里可以有尚未加载的深页条目；分页刷新不能把占位槽当成删除，
        // 也不能因为队列非空就退回一次性整取。
        let (dir, deps, mut state, _keep) = paging_fixture("batch-deep", 2000, 450);
        let deep_id = deps
            .store
            .list_page_at(400, 1, None, None)
            .items
            .first()
            .map(|m| m.id)
            .expect("deep row");
        state.settings.batch_mode = "Fifo".to_string();
        state.batch_queue = vec![ItemId::Db(deep_id)];

        refresh(&mut state, &deps, true);

        assert!(state.browse.active, "普通浏览（非队列视图）应继续走分页");
        assert_eq!(state.browse.total, 450);
        assert_eq!(state.browse.loaded(), 200);
        assert_eq!(state.batch_queue, vec![ItemId::Db(deep_id)]);

        // 入队后的局部清理路径同样不能按“当前未加载”误删。
        push_after_queue_change(&mut state, None);
        assert_eq!(state.batch_queue, vec![ItemId::Db(deep_id)]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_advance_crosses_page_and_wraps_full_window() {
        let (dir, deps, mut state, _keep) = paging_fixture("cycle", 2000, 450);
        refresh(&mut state, &deps, true);
        state.visible = true;

        select_single(&mut state, 199);
        state.last_cycle_at = None;
        cycle_advance(&mut state, &deps);
        assert_eq!(state.selected, 200, "Alt 连打应跨进下一页");
        assert_eq!(state.browse.loaded(), 400);
        assert!(!is_placeholder(&state.items[200]));

        // 到全库末条后再轮选：按总量窗口回到第 0 槽，而不是已加载高水位。
        fill_browse_range(&mut state, &deps, 449, 450);
        select_single(&mut state, 449);
        state.last_cycle_at = None;
        cycle_advance(&mut state, &deps);
        assert_eq!(state.selected, 0);
        assert!(!is_placeholder(&state.items[0]));
        assert!(state.cycle_active);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_step_moves_selection_clamps_and_arms_release() {
        let (dir, deps, mut state, _keep) = paging_fixture("cstep", 2000, 300);
        refresh(&mut state, &deps, true);
        state.visible = true;

        select_single(&mut state, 5);
        assert!(!state.cycle_active);
        handle_key(KeyEvt::CycleStep(1), &mut state, &deps, None);
        assert_eq!(state.selected, 6, "按住功能键 + ↓ 应下移一条");
        assert!(state.cycle_active, "方向键导航即算轮选过：松开功能键要粘贴");

        handle_key(KeyEvt::CycleStep(-1), &mut state, &deps, None);
        assert_eq!(state.selected, 5, "按住功能键 + ↑ 应上移一条");

        // 跨页：落点在未取区间 → 先取实再选（与普通 ↓ 同一续页语义）。
        select_single(&mut state, 199);
        handle_key(KeyEvt::CycleStep(1), &mut state, &deps, None);
        assert_eq!(state.selected, 200, "按住功能键 + ↓ 应跨进下一页");
        assert!(!is_placeholder(&state.items[200]));

        // 到头即停（不循环）：首条再 ↑、末条再 ↓ 都不动。
        select_single(&mut state, 0);
        handle_key(KeyEvt::CycleStep(-3), &mut state, &deps, None);
        assert_eq!(state.selected, 0, "首条再往上应停住");
        fill_browse_range(&mut state, &deps, 295, 300);
        select_single(&mut state, 299);
        state.cycle_active = false;
        handle_key(KeyEvt::CycleStep(3), &mut state, &deps, None);
        assert_eq!(state.selected, 299, "末条再往下应停住（不循环回绕）");
        assert!(state.cycle_active);

        // 隐藏态（非会话）：绝不移动选中，也不能把 cycle_active 弄脏。
        state.visible = false;
        state.cycle_active = false;
        handle_key(KeyEvt::CycleStep(1), &mut state, &deps, None);
        assert_eq!(state.selected, 299);
        assert!(!state.cycle_active);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_page_scrolls_a_screen_and_arms_release() {
        let (dir, deps, mut state, _keep) = paging_fixture("cpage", 2000, 300);
        refresh(&mut state, &deps, true);
        state.visible = true;
        select_single(&mut state, 0);
        state.first_visible = 0;
        let rel = state.selected - state.first_visible;

        handle_key(KeyEvt::CyclePage(1), &mut state, &deps, None);
        assert!(state.first_visible > 0, "按住功能键 + → 应往下翻一屏");
        assert_eq!(
            state.selected,
            state.first_visible + rel,
            "翻页保持选中项在屏内的相对位置"
        );
        assert!(state.cycle_active, "翻页即算轮选过：松开功能键要粘贴");

        handle_key(KeyEvt::CyclePage(-1), &mut state, &deps, None);
        assert_eq!(state.first_visible, 0, "按住功能键 + ← 应翻回上一屏");

        // 隐藏态（非会话）：不翻页也不武装。
        state.visible = false;
        state.cycle_active = false;
        let before = state.first_visible;
        handle_key(KeyEvt::CyclePage(1), &mut state, &deps, None);
        assert_eq!(state.first_visible, before);
        assert!(!state.cycle_active);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rank_results_phrases_first_then_literal_order() {
        // 短语 ext 位：一 Rod 打不过短语；字面同分靠稳定排序保原序。
        let mut out = vec![item(10), pitem(0), item(20)];
        rank_results(&mut out, "entry", "");
        let ids: Vec<ItemId> = out.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                ItemId::Ext("phrases", 0),
                ItemId::Db(10),
                ItemId::Db(20)
            ],
            "短语置顶，其余按原序"
        );
        // 空查询 tier 全 0：同分靠稳定排序保原序（SQL 已按 pinned/use/created 预排）。
        let mut out = vec![item(20), item(10)];
        rank_results(&mut out, "   ", "");
        let ids: Vec<ItemId> = out.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![ItemId::Db(20), ItemId::Db(10)]);
    }

    /// 造一行可配分段的 Db 行。
    fn sitem(
        id: i64,
        preview: &str,
        pinned: bool,
        use_count: i64,
        last_used_ms: i64,
        source_app: &str,
    ) -> ListItem {
        ListItem {
            id: ItemId::Db(id),
            meta: EntryMeta {
                id,
                kind: EntryKind::Text,
                preview: preview.to_string(),
                pinned,
                created_ms: last_used_ms,
                source_app: source_app.to_string(),
                use_count,
                last_used_ms,
            },
        }
    }

    fn db_ids(out: &[ListItem]) -> Vec<i64> {
        out.iter()
            .map(|m| match m.id {
                ItemId::Db(id) => id,
                ItemId::Ext(..) => -1,
            })
            .collect()
    }

    #[test]
    fn rank_fusion_freq_beats_recency_within_tier() {
        // 同为包含档：常用（5 次，老）排在新但没用过的前面。
        let mut out = vec![
            sitem(1, "xx entry yy", false, 0, 2_000_000_000_000, ""),
            sitem(2, "zz entry ww", false, 5, 1_000_000_000_000, ""),
        ];
        rank_results(&mut out, "entry", "");
        assert_eq!(db_ids(&out), vec![2, 1]);
    }

    #[test]
    fn rank_fusion_recency_breaks_freq_tie() {
        // 同档同频：新用的排前。
        let mut out = vec![
            sitem(1, "aa entry bb", false, 3, 1_000_000_000_000, ""),
            sitem(2, "cc entry dd", false, 3, 2_000_000_000_000, ""),
        ];
        rank_results(&mut out, "entry", "");
        assert_eq!(db_ids(&out), vec![2, 1]);
    }

    #[test]
    fn rank_fusion_match_tier_beats_freq() {
        // 前缀档（0 次）打赢包含档（100 次）：match 永远在 freq 上面。
        let mut out = vec![
            sitem(1, "xx entry yy", false, 100, 2_000_000_000_000, ""),
            sitem(2, "entry zz", false, 0, 1_000_000_000_000, ""),
        ];
        rank_results(&mut out, "entry", "");
        assert_eq!(db_ids(&out), vec![2, 1]);
    }

    #[test]
    fn rank_fusion_pinned_beats_freq() {
        // 置顶（0 次）打赢未置顶（100 次）。
        let mut out = vec![
            sitem(1, "aa entry bb", false, 100, 2_000_000_000_000, ""),
            sitem(2, "cc entry dd", true, 0, 1_000_000_000_000, ""),
        ];
        rank_results(&mut out, "entry", "");
        assert_eq!(db_ids(&out), vec![2, 1]);
    }

    #[test]
    fn rank_fusion_affinity_boosts_same_tier() {
        // 同档同频：当前应用（notepad）复制过的排前；无信号时保原序。
        let mut out = vec![
            sitem(1, "aa entry bb", false, 2, 1_000_000_000_000, "msedge"),
            sitem(2, "cc entry dd", false, 2, 1_000_000_000_000, "notepad"),
        ];
        rank_results(&mut out, "entry", "notepad");
        assert_eq!(db_ids(&out), vec![2, 1]);
        let mut out = vec![
            sitem(1, "aa entry bb", false, 2, 1_000_000_000_000, "msedge"),
            sitem(2, "cc entry dd", false, 2, 1_000_000_000_000, "notepad"),
        ];
        rank_results(&mut out, "entry", "");
        assert_eq!(db_ids(&out), vec![1, 2]);
    }

    #[test]
    fn session_reuse_accepts_extend_and_new_tokens() {
        let k = None;
        // 单 token 前缀扩展（含模糊变体覆盖）。
        assert!(session_reusable("zhang", k, None, false, true, "zhangsan", k, None, false));
        assert!(session_reusable("zan", k, None, false, true, "zang", k, None, false));
        assert!(session_reusable("san", k, None, false, true, "sange", k, None, false));
        // 加 token（交集语义，内存过滤精确）。
        assert!(session_reusable("ai", k, None, false, true, "ai edu", k, None, false));
        // 收缩/换词/空串一律回 DB。
        assert!(!session_reusable("zhangsan", k, None, false, true, "zhang", k, None, false));
        assert!(!session_reusable("ai", k, None, false, true, "edu", k, None, false));
        assert!(!session_reusable("", k, None, false, true, "a", k, None, false));
        assert!(!session_reusable("a", k, None, false, true, "", k, None, false));
        // 过滤条件/深搜/非完备一律回 DB。
        assert!(!session_reusable("a", k, None, false, true, "ab", k, None, true));
        assert!(!session_reusable("a", k, None, true, true, "ab", k, None, true));
        assert!(!session_reusable("a", k, None, false, false, "ab", k, None, false));
        assert!(!session_reusable(
            "a", k, Some("notepad"), false, true, "ab", k, Some("msedge"), false
        ));
        assert!(session_reusable(
            "a", k, Some("notepad"), false, true, "ab", k, Some("notepad"), false
        ));
    }

    #[test]
    fn rank_fusion_tier_zero_orders_by_affinity_then_freq() {
        // 注：空查询的默认列表不再走融合（纯时间序，对齐 WPF）；
        // 这里只锁定 rank_results 本身的 tier-0 回退语义。
        let mut out = vec![
            sitem(1, "new stuff", false, 0, 2_000_000_000_000, ""),
            sitem(2, "old favorite", false, 9, 1_000_000_000_000, ""),
        ];
        rank_results(&mut out, "", "");
        assert_eq!(db_ids(&out), vec![2, 1]);
    }

    #[test]
    fn phrase_metas_order_by_use_count_stable() {
        let mut s = crate::settings::Settings::default();
        s.phrases.push(crate::settings::QuickPaste {
            phrase: "a".into(),
            content: "aardvark".into(),
            use_count: 1,
        });
        s.phrases.push(crate::settings::QuickPaste {
            phrase: "b".into(),
            content: "aardwolf".into(),
            use_count: 5,
        });
        s.phrases.push(crate::settings::QuickPaste {
            phrase: "c".into(),
            content: "aardvark den".into(),
            use_count: 5,
        });
        // 同分段（都是包含档）按 use_count 降序，同计数保设置原序。
        let v = phrase_metas(&s, "aard");
        let ids: Vec<ItemId> = v.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            vec![
                ItemId::Ext("phrases", 1),
                ItemId::Ext("phrases", 2),
                ItemId::Ext("phrases", 0)
            ]
        );
    }

    #[test]
    fn bump_phrase_count_saturates_and_bounds() {
        let mut ps = vec![
            crate::settings::QuickPaste {
                phrase: "a".into(),
                content: "b".into(),
                use_count: 0,
            },
            crate::settings::QuickPaste {
                phrase: "c".into(),
                content: "d".into(),
                use_count: i64::MAX,
            },
        ];
        assert!(bump_phrase_count(&mut ps, 0));
        assert_eq!(ps[0].use_count, 1);
        assert!(bump_phrase_count(&mut ps, 1));
        assert_eq!(ps[1].use_count, i64::MAX);
        assert!(!bump_phrase_count(&mut ps, 2));
        assert!(!bump_phrase_count(&mut Vec::new(), 0));
    }

    #[test]
    fn phrase_metas_emit_ext_ids() {
        let mut s = Settings::default();
        s.phrases.push(QuickPaste {
            phrase: "邮箱".into(),
            content: "hello@example.com".into(),
            use_count: 0,
        });
        s.phrases.push(QuickPaste {
            phrase: "".into(),
            content: String::new(),
            use_count: 0,
        });
        // 空 content 的短语永不出现。
        let v = phrase_metas(&s, "youxiang");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, ItemId::Ext("phrases", 0));
        assert_eq!(v[0].meta.kind, EntryKind::Text);
        // 空查询全量返回（仍跳过空 content）。
        let v = phrase_metas(&s, "");
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn vault_prefix_strips_case_insensitively() {
        assert_eq!(vault_prefix("bw github"), Some("github"));
        assert_eq!(vault_prefix("BW github"), Some("github"));
        assert_eq!(vault_prefix("  Bw   git  "), Some("git"));
        assert_eq!(vault_prefix("bw "), Some(""));
        assert_eq!(vault_prefix("bw"), None);
        assert_eq!(vault_prefix("b"), None);
        assert_eq!(vault_prefix("github"), None);
        assert_eq!(vault_prefix(""), None);
        // 非 ASCII 开头不 panic（字节切片只切 ASCII 前缀）。
        assert_eq!(vault_prefix("邮箱 bw x"), None);
    }

    #[test]
    fn file_paste_gate_needs_all_conditions() {
        use super::{should_file_paste, StageKind};
        // 全开 = 落盘。
        assert!(should_file_paste(true, false, Some(StageKind::Text), true, false));
        assert!(should_file_paste(true, false, Some(StageKind::Image), true, false));
        // 开关关 / 密码库行 / 无内容 / 非文件管理器目标 / 框内有文本框，任一即否。
        assert!(!should_file_paste(false, false, Some(StageKind::Text), true, false));
        assert!(!should_file_paste(true, true, Some(StageKind::Text), true, false));
        assert!(!should_file_paste(true, false, None, true, false));
        assert!(!should_file_paste(true, false, Some(StageKind::Text), false, false));
        assert!(!should_file_paste(true, false, Some(StageKind::Image), true, true));
    }

    #[test]
    fn file_paste_names_are_timestamped_and_unique() {
        use super::next_available_name;
        use std::collections::HashSet;
        let empty = HashSet::new();
        assert_eq!(
            next_available_name(&empty, "clipx-20261120-173005", "txt"),
            "clipx-20261120-173005.txt"
        );
        let mut taken = HashSet::new();
        taken.insert("clipx-20261120-173005.txt".to_string());
        assert_eq!(
            next_available_name(&taken, "clipx-20261120-173005", "txt"),
            "clipx-20261120-173005-2.txt"
        );
        taken.insert("clipx-20261120-173005-2.txt".to_string());
        assert_eq!(
            next_available_name(&taken, "clipx-20261120-173005", "png"),
            "clipx-20261120-173005.png"
        );
    }

    #[test]
    fn civil_date_math_matches_known_dates() {
        use super::{civil_from_days, format_stamp, unix_to_ymd_hms};
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20412), (2025, 11, 20));
        assert_eq!(unix_to_ymd_hms(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(format_stamp(2026, 11, 20, 17, 30, 5), "20261120-173005");
    }

    #[test]
    fn stage_prune_keeps_newest_and_drops_stale() {
        use super::select_prune;
        // (名, mtime)：超 7 天的删；50 个上限外最旧的删；其余留。
        let files: Vec<(String, u64)> = (0..55)
            .map(|i| (format!("clipx-{i:03}.txt"), 1_000_000 + i as u64))
            .collect();
        let drop = select_prune(&files, 50, 7 * 24 * 3600, 1_000_100);
        assert_eq!(drop.len(), 5);
        // 删的是最旧的 5 个（mtime 最小）。
        assert!(drop.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(files[drop[0]].0, "clipx-000.txt");
        // 全新鲜 + 未超限 → 一个不删。
        let fresh: Vec<(String, u64)> =
            (0..10).map(|i| (format!("f{i}.txt"), 1_000_050 + i as u64)).collect();
        assert!(select_prune(&fresh, 50, 7 * 24 * 3600, 1_000_100).is_empty());
        // 超龄（8 天前）即使名额够也删。
        let old = vec![("old.txt".to_string(), 1_000_100 - 8 * 24 * 3600)];
        assert_eq!(select_prune(&old, 50, 7 * 24 * 3600, 1_000_100), vec![0]);
    }

    #[test]
    fn vault_rows_never_carry_secrets() {
        let it = VaultItem {
            id: "uuid-1".into(),
            name: "github".into(),
            username: "alice".into(),
            has_totp: true,
            uri: "https://github.com".into(),
            uris: vec!["https://github.com".into()],
            favorite: false,
            folder_id: String::new(),
            revision_date: String::new(),
        };
        let row = vault_row(3, &it);
        assert_eq!(row.id, ItemId::Ext("vault", 3));
        assert_eq!(row.meta.kind, EntryKind::Text);
        // 列表行只含名称行；密码/totp 无处可放（类型层面）。
        assert!(row.meta.preview.contains("github"));
        assert!(row.meta.preview.contains("alice"));
        let hint = vault_hint("vault 已锁定");
        assert_eq!(hint.id, ItemId::Ext("vault-hint", 0));
        assert_eq!(hint.meta.preview, "vault 已锁定");
    }

    #[test]
    fn vault_status_text_without_binary_is_missing() {
        // 二进制名瞎编：state() 探活失败即 Missing（不 spawn 读管道，不 panic）。
        let v = Vault::new("definitely-not-bw-xyz-123");
        assert_eq!(
            vault_status_text(&v),
            "未检测到 bw（请先安装 Bitwarden CLI）"
        );
    }

    #[test]
    fn vault_preset_query_uses_assoc_or_blank() {
        use std::collections::HashMap;
        let mut assoc = HashMap::new();
        assoc.insert("weixin".to_string(), "微信支付".to_string());
        // 有记忆：预填直达；前后空白容忍。
        assert_eq!(vault_preset_query(&assoc, "weixin"), "bw 微信支付");
        // 无记忆/空名/空表：空 `bw `，靠前台匹配置顶。
        assert_eq!(vault_preset_query(&assoc, "qq"), "bw ");
        assert_eq!(vault_preset_query(&HashMap::new(), "weixin"), "bw ");
        assoc.insert("qq".to_string(), "   ".to_string());
        assert_eq!(vault_preset_query(&assoc, "qq"), "bw ");
    }

    #[test]
    fn vault_show_preset_never_prefills_for_browsers() {
        use std::collections::HashMap;
        let mut assoc = HashMap::new();
        // 浏览器全站共存的 exe 级记忆必错位：哪怕有记忆也留空，
        // 让 M0 按窗口标题匹配置顶该站条目（大小写与 stem 归一化口径同 quirks）。
        assoc.insert("chrome".to_string(), "GitHub".to_string());
        for stem in ["chrome", "msedge", "Firefox", "brave", "arc"] {
            assert_eq!(vault_show_preset(&assoc, stem), "bw ", "{stem} 应留空");
        }
        // 非浏览器照旧用关联记忆：exe 粒度对原生应用是准的。
        assoc.insert("weixin".to_string(), "微信支付".to_string());
        assert_eq!(vault_show_preset(&assoc, "weixin"), "bw 微信支付");
        assert_eq!(vault_show_preset(&assoc, "qq"), "bw ");
    }

    #[test]
    fn fill_view_rows_filters_and_ranks() {
        use clipx_vault::VaultItem;
        let mk = |name: &str, uri: &str, user: &str| VaultItem {
            id: name.into(),
            name: name.into(),
            username: user.into(),
            has_totp: false,
            uri: uri.into(),
            uris: if uri.is_empty() {
                Vec::new()
            } else {
                vec![uri.into()]
            },
            favorite: false,
            folder_id: String::new(),
            revision_date: String::new(),
        };
        let items = vec![
            mk("GitHub", "https://github.com", "dev01"),
            mk("阿里云", "https://account.aliyun.com", "dev02"),
            mk("邮箱", "https://mail.example.com", "dev01"),
        ];
        // 非浏览器：空过滤按分排序（标题命中 → GitHub 首位）。
        let native = VaultCtx::for_test("notepad", "GitHub — Notepad", "");
        let r = fill_view_rows(&items, "", &native, &[]);
        assert_eq!(r[0], 0);
        assert!(r.len() <= 6);
        // 过滤：子串命中（用户名/uri 维度也算），任意上下文可搜。
        let neutral = VaultCtx::for_test("", "", "");
        assert_eq!(fill_view_rows(&items, "dev01", &neutral, &[]), vec![0, 2]);
        assert_eq!(fill_view_rows(&items, "aliyun", &neutral, &[]), vec![1]);
        assert_eq!(fill_view_rows(&items, "GITHUB", &neutral, &[]), vec![0]);
        // 无命中：空（调用方渲染 empty 态）。
        assert!(fill_view_rows(&items, "zzz", &neutral, &[]).is_empty());
        // 大小写/首尾空白容忍。
        assert_eq!(fill_view_rows(&items, "  Dev01 ", &neutral, &[]), vec![0, 2]);
        // 自定义匹配词：默认 0 分的条目被抬成强匹配（中文名 vs 英文标题）。
        let words = clipx_vault::model::split_match_words("aliyun");
        let editor = VaultCtx::for_test("notepad", "RAM 登录", "");
        let r = fill_view_rows(&items, "", &editor, &words);
        assert!(r.contains(&1), "自定义词应把阿里云抬上来：{r:?}");
        // 浏览器严格模式：只按地址栏 host 匹配，标题/自定义词一律不看。
        let gh_ctx = VaultCtx::for_test("chrome", "GitHub — Chrome", "github.com");
        assert_eq!(fill_view_rows(&items, "", &gh_ctx, &[]), vec![0]);
        let unknown_ctx = VaultCtx::for_test("chrome", "GitHub — Chrome", "");
        // 地址栏读不到 host：空过滤手动可浏览全量，但标题不参与匹配/自动弹出。
        assert_eq!(fill_view_rows(&items, "", &unknown_ctx, &[]), vec![0, 1, 2]);
        assert_eq!(fill_view_rows(&items, "dev01", &unknown_ctx, &[]), vec![0, 2]);
        // 同可注册域条目也算同站（aliyun.com 的 account 子域命中 aliyun.com 条目）。
        let ali_ctx = VaultCtx::for_test("chrome", "登录", "aliyun.com");
        assert_eq!(fill_view_rows(&items, "", &ali_ctx, &[]), vec![1]);
        // 浏览器内自定义词不能把无关站点抬进来。
        let words_ali = clipx_vault::model::split_match_words("aliyun");
        let evil_ctx = VaultCtx::for_test("chrome", "RAM 登录", "evil.example");
        assert!(fill_view_rows(&items, "", &evil_ctx, &words_ali).is_empty());
    }

    #[test]
    fn suggest_rank_filters_orders_and_caps() {
        use clipx_vault::VaultItem;
        let mk = |name: &str, uri: &str| VaultItem {
            id: name.into(),
            name: name.into(),
            username: String::new(),
            has_totp: false,
            uri: uri.into(),
            uris: if uri.is_empty() {
                Vec::new()
            } else {
                vec![uri.into()]
            },
            favorite: false,
            folder_id: String::new(),
            revision_date: String::new(),
        };
        // 浏览器严格按地址栏 host 匹配，标题不参与：
        let items = vec![
            mk("无关条目", "https://example.com"),      // 0 分，不上
            mk("GitHub", "https://github.com"),          // 精确 host → 3
            mk("GitHub 备用", "https://github.com/u"),   // 精确 host → 3（同分取原序）
            mk("Git笔记", "https://gitlab.com"),          // 不同站点 → 0
        ];
        let gh = VaultCtx::for_test("chrome", "GitHub · Build — Google Chrome", "github.com");
        let r = suggest_rank(&items, &gh, &[]);
        assert!(r.contains(&1) && r.contains(&2), "两个强匹配都该上：{r:?}");
        assert!(!r.contains(&0) && !r.contains(&3), "无信号不上：{r:?}");
        assert!(r.len() <= VAULT_SUGGEST_MAX, "最多两条：{r:?}");
        // 浏览器地址栏读不到 host：禁止用标题兜底，一条不上。
        let no_host = VaultCtx::for_test("chrome", "GitHub · Build — Google Chrome", "");
        assert!(suggest_rank(&items, &no_host, &[]).is_empty());
        // 非浏览器：标题仍可匹配（保持原能力）。
        let native = VaultCtx::for_test("notepad", "GitHub · Build", "");
        assert!(suggest_rank(&items, &native, &[]).contains(&1));
        // 空上下文：全部 0 分，一条不上。
        assert!(suggest_rank(&items, &VaultCtx::default(), &[]).is_empty());
        // 强匹配超过上限时只留分最高的前 N。
        let many: Vec<VaultItem> = (0..5)
            .map(|i| mk(&format!("gh{i}"), "https://github.com"))
            .collect();
        let r = suggest_rank(&many, &gh, &[]);
        assert_eq!(r.len(), VAULT_SUGGEST_MAX);
        // 非浏览器自定义词抬升：默认 0 分的条目，有词即上榜。
        let words = clipx_vault::model::split_match_words("Git笔记");
        let editor = VaultCtx::for_test("notepad", "某编辑器", "");
        let r = suggest_rank(&items, &editor, &words);
        assert!(r.contains(&3), "自定义词命中条目名应上榜：{r:?}");
        // 浏览器内自定义词也不能救不匹配站点的条目。
        let r = suggest_rank(&items, &gh, &words);
        assert!(!r.contains(&3), "浏览器严格模式忽略自定义弱词：{r:?}");
        // 上下文指纹包含 host/标题/前台：任一变即缓存失效重排。
        let a = VaultCtx::for_test("chrome", "GitHub", "github.com");
        let b = VaultCtx::for_test("chrome", "GitHub", "gitlab.com");
        let c = VaultCtx::for_test("chrome", "GitHub - 2", "github.com");
        let d = VaultCtx::for_test("notepad", "GitHub", "");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }

    #[test]
    fn vault_selfcheck_summary_is_complete_and_redacted() {
        let h = clipx_vault::VaultHealth {
            running: true,
            base: "http://127.0.0.1:8087".into(),
            port: Some(8087),
            daemon_pid: Some(4242),
            owned: true,
            restart_backoff_secs: 0,
            last_error: String::new(),
        };
        let s = format_vault_selfcheck(Some("2026.1.0"), "unlocked", &h);
        assert!(s.contains("CLI 2026.1.0"));
        assert!(s.contains("状态 unlocked"));
        assert!(s.contains("bw serve 运行中 :8087 pid 4242"));
        assert!(s.contains("最近错误：无"));
        let h2 = clipx_vault::VaultHealth {
            running: false,
            base: String::new(),
            port: None,
            daemon_pid: None,
            owned: false,
            restart_backoff_secs: 15,
            last_error: "bw serve 已退出（15s 后自动重试）".into(),
        };
        let s2 = format_vault_selfcheck(None, "不可用（timeout）", &h2);
        assert!(s2.contains("CLI 不可用"));
        assert!(s2.contains("bw serve 未运行，15s 后重试"));
        assert!(s2.contains("最近错误：bw serve 已退出"));
    }

    #[test]
    fn fill_hide_debounce_window_350ms() {
        assert!(!fill_hide_debounce_elapsed(None));
        assert!(!fill_hide_debounce_elapsed(Some(std::time::Instant::now())));
        let past = std::time::Instant::now() - FILL_HIDE_DEBOUNCE - Duration::from_millis(10);
        assert!(fill_hide_debounce_elapsed(Some(past)));
    }

    #[test]
    fn vault_hotkey_default_is_ctrl_alt_l() {
        // Ctrl+Alt+V 已被呼出兼容键恒注册（main.rs），撞车会导致注册失败上报。
        let hk = crate::settings::Hotkey::new(
            crate::settings::MOD_CONTROL | crate::settings::MOD_ALT,
            0x4C,
        );
        assert!(hk.matches(
            crate::settings::MOD_CONTROL | crate::settings::MOD_ALT,
            0x4C
        ));
        assert!(!hk.matches(crate::settings::MOD_CONTROL, 0x4C));
        assert!(!hk.matches(
            crate::settings::MOD_CONTROL | crate::settings::MOD_ALT,
            0x56
        ));
    }

    /// 内建包测试床：bin/bw(.exe) + 合法标记（sha 经 `current_sha` seam 取）。
    fn bw_ready_bed(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipx-bwlogic-{tag}-{}",
            std::process::id()
        ));
        let settings = dir.join("settings.json");
        std::fs::create_dir_all(crate::bw_pack::bin_dir(&settings)).unwrap();
        std::fs::write(crate::bw_pack::exe_path(&settings), b"fake").unwrap();
        std::fs::write(
            crate::bw_pack::bin_dir(&settings).join("bw.version"),
            format!(
                "{}\n{}\n",
                crate::bw_pack::BW_VERSION,
                crate::bw_pack::current_sha().unwrap_or("")
            ),
        )
        .unwrap();
        settings
    }

    #[test]
    fn resolve_vault_exe_custom_passthrough() {
        // 用户显式配过路径：内建包再齐也不碰（用户说了算）。
        let mut settings = crate::settings::Settings::default();
        settings.vault_exe = "C:\\tools\\bw.exe".to_string();
        assert_eq!(
            resolve_vault_exe(&settings, std::path::Path::new("C:\\nope\\settings.json")),
            "C:\\tools\\bw.exe"
        );
    }

    #[test]
    fn resolve_vault_exe_default_follows_builtin() {
        // 默认 "bw" + 内建就绪 → 内建完整路径（搬家自动跟随，不用改配置）。
        let settings_path = bw_ready_bed("follow");
        let settings = crate::settings::Settings::default();
        assert_eq!(settings.vault_exe, "bw");
        let got = resolve_vault_exe(&settings, &settings_path);
        assert_eq!(
            got,
            crate::bw_pack::exe_path(&settings_path)
                .to_string_lossy()
                .into_owned()
        );
        let _ = std::fs::remove_dir_all(settings_path.parent().unwrap());
    }

    #[test]
    fn resolve_vault_exe_default_without_builtin_stays_bw() {
        // 默认 "bw" + 内建未就绪 → 原样 "bw"（走 PATH 探测，缺失即降级提示）。
        let dir = std::env::temp_dir().join(format!("clipx-bwlogic-naked-{}", std::process::id()));
        let settings_path = dir.join("settings.json");
        let settings = crate::settings::Settings::default();
        assert_eq!(resolve_vault_exe(&settings, &settings_path), "bw");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_bw_ready_exe_persists_and_reloads() {        // BwReady 落盘：写回 + 保存 + 重载一致（会话重建在 arm 里，不进单测）。
        let settings_path = bw_ready_bed("persist");
        let mut settings = crate::settings::Settings::default();
        let exe = crate::bw_pack::exe_path(&settings_path)
            .to_string_lossy()
            .into_owned();
        apply_bw_ready_exe(&mut settings, &settings_path, exe.clone()).expect("保存应成功");
        assert_eq!(settings.vault_exe, exe);
        let reloaded = crate::settings::load(&settings_path);
        assert_eq!(reloaded.vault_exe, exe);
        let _ = std::fs::remove_dir_all(settings_path.parent().unwrap());
    }

    // 注：主密码 take/clear 纪律由 WinState.vault_pw_is_ephemeral 单测锁定；
    // 统一窗口复用同一份存储（旧窗已删，唯一写者是插件窗），三处 clear 不再需要复述。

    #[test]
    fn cfg_text_dblms_parses_clamps_and_rejects_garbage() {
        let mut s = crate::settings::Settings::default();
        assert!(cfg_text_apply(&mut s, "dblms", "800"));
        assert_eq!(s.double_click_ms, 800);
        assert_eq!(s.double_click_interval_ms(), 800);
        // 越界由 normalize 收敛到 150~1000。
        assert!(cfg_text_apply(&mut s, "dblms", "20"));
        assert_eq!(s.double_click_ms, 150);
        assert!(cfg_text_apply(&mut s, "dblms", "9999"));
        assert_eq!(s.double_click_ms, 1000);
        // 非法文本不改动原值。
        assert!(!cfg_text_apply(&mut s, "dblms", "abc"));
        assert_eq!(s.double_click_ms, 1000);
    }

    #[test]
    fn cfg_bool_flips_every_registered_key() {
        // 注册侧（section.rs）每个 toggle 键，臂侧必须翻转对应字段；未知键 false。
        // 两边有一边改名/漏键，这里挂（与 row_keys 单测成对，UI→臂双向锁死）。
        let mut s = crate::settings::Settings::default();
        let probes: &[(&str, fn(&crate::settings::Settings) -> bool)] = &[
            ("dblclick", |s| s.paste_double_click),
            ("touch", |s| s.paste_touch_top),
            ("startup", |s| s.run_at_startup),
            ("admin", |s| s.run_as_admin),
            ("updates", |s| s.check_updates),
            ("menubar", |s| s.show_menubar_icon),
            ("floatball", |s| s.floating_ball_enabled),
            ("ballpreview", |s| s.floating_ball_show_preview),
            ("force_app", |s| !s.system_notify),
            ("autoupdate", |s| s.auto_update),
            ("winv", |s| s.replace_win_v),
            ("merge", |s| s.batch_merge_text),
            ("autooff", |s| s.batch_auto_off_when_empty),
            ("qhud", |s| s.queue_hud_enabled),
            ("followanim", |s| s.follow_anim_enabled),
            ("clearexit", |s| s.clear_history_on_exit),
            ("ocr", |s| s.image_ocr_enabled),
            ("shellprev", |s| s.explorer_preview_handler_enabled),
            ("spaceprev", |s| s.explorer_space_preview_enabled),
            ("simulate", |s| s.paste_simulate),
            ("filepaste", |s| s.paste_to_file_enabled),
            ("fj", |s| s.filejump_enabled),
            ("deep", |s| s.deep_search),
            ("autopopup", |s| s.filejump_auto_popup),
            ("autojump", |s| s.filejump_auto_jump),
            ("autosync", |s| s.filejump_auto_sync),
            ("inject", |s| s.filejump_shell_inject),
            ("evsearch", |s| s.filejump_everything_search),
            ("qf", |s| s.explorer_everything_quickfind_enabled),
            ("vault", |s| s.vault_enabled),
            ("mcp", |s| s.mcp_enabled),
            ("pt", |s| s.passthrough_enabled),
            ("inline", |s| s.inline_enabled),
            ("inlineterm", |s| s.inline_in_terminal),
            ("keepkeys", |s| s.passthrough_keep_panel_keys),
            ("typemode", |s| s.vault_type_mode),
            ("fillauto", |s| s.vault_fill_auto),
            ("vaultsearch", |s| s.vault_search),
        ];
        for (key, read) in probes {
            let before = read(&s);
            assert!(cfg_bool_apply(&mut s, key), "未知键：{key}");
            assert_eq!(read(&s), !before, "{key} 没翻转");
            assert!(cfg_bool_apply(&mut s, key));
            assert_eq!(read(&s), before, "{key} 没翻回来");
        }
        // MCP 首次开启生成 32 位令牌；关掉再开必须沿用同一令牌（否则已配客户端全部失效）。
        let mut m = crate::settings::Settings::default();
        assert!(m.mcp_token.is_empty());
        assert!(cfg_bool_apply(&mut m, "mcp"));
        let tok = m.mcp_token.clone();
        assert_eq!(tok.len(), 32);
        assert!(cfg_bool_apply(&mut m, "mcp"));
        assert!(cfg_bool_apply(&mut m, "mcp"));
        assert_eq!(m.mcp_token, tok);
        // mask 位各自独立。
        let m0 = s.passthrough_mask;
        for key in ["mask-caps", "mask-shift", "mask-ctrl", "mask-alt", "mask-win"] {
            assert!(cfg_bool_apply(&mut s, key));
        }
        assert_ne!(s.passthrough_mask, m0);
        for key in ["mask-caps", "mask-shift", "mask-ctrl", "mask-alt", "mask-win"] {
            assert!(cfg_bool_apply(&mut s, key));
        }
        assert_eq!(s.passthrough_mask, m0);
        assert!(!cfg_bool_apply(&mut s, "nope"));
        // "capture" 不是 Setting 项（暂停位），由臂直调托盘路径——helper 必须拒收。
        assert!(!cfg_bool_apply(&mut s, "capture"));
    }

    #[test]
    fn list_limit_honors_configured_cap_without_legacy_2000_ceiling() {
        // 回归：list_limit 曾硬钳到 2000，导致用户把 max_items 调到 20000 后
        // 列表/搜索仍只取前 2000 条。现在必须透传设置，仅在共享硬顶/下限处收敛。
        let mut s = crate::settings::Settings::default();
        s.max_items = 20_000;
        assert_eq!(list_limit(&s), 20_000);

        s.max_items = crate::settings::MAX_ITEMS_HARD_CAP + 1;
        assert_eq!(list_limit(&s), crate::settings::MAX_ITEMS_HARD_CAP);

        s.max_items = 1;
        assert_eq!(list_limit(&s), 10);
    }

    #[test]
    fn inline_follow_interval_adaptive() {
        assert_eq!(inline_follow_interval_ms(0), 120);
        assert_eq!(inline_follow_interval_ms(25), 120);
        assert_eq!(inline_follow_interval_ms(26), 280);
        assert_eq!(inline_follow_interval_ms(80), 280);
        assert_eq!(inline_follow_interval_ms(81), 650);
        assert_eq!(inline_follow_interval_ms(500), 650);
    }

    #[test]
    fn cfg_text_parses_and_rejects_like_save() {        // 合法即收，非法/越界原值不动（旧保存校验同口径）。
        let mut s = crate::settings::Settings::default();
        assert!(cfg_text_apply(&mut s, "max_items", "123"));
        assert_eq!(s.max_items, 123);
        assert!(!cfg_text_apply(&mut s, "max_items", "abc"));
        assert_eq!(s.max_items, 123);
        assert!(!cfg_text_apply(&mut s, "max_items", ""));
        assert_eq!(s.max_items, 123);
        assert!(cfg_text_apply(&mut s, "width", "500.5"));
        assert!((s.popup_width - 500.5).abs() < 1e-9);
        assert!(!cfg_text_apply(&mut s, "delay", "-1"));
        assert!(cfg_text_apply(&mut s, "delay", "0"));
        assert_eq!(s.filejump_show_delay_ms, 0);
        assert!(!cfg_text_apply(&mut s, "imgbytes", "0"));
        assert!(cfg_text_apply(&mut s, "qfmax", "7"));
        assert_eq!(s.explorer_everything_quickfind_max_results, 7);
        // 行内补全排除应用：多分隔符、大小写、.exe、去重、空清空。
        assert!(cfg_text_apply(&mut s, "inlinelist", " WeChat.exe, chrome.exe  WeChat；Code; "));
        if cfg!(target_os = "macos") {
            assert_eq!(s.inline_blacklist, vec!["wechat", "chrome.exe  wechat", "code"]);
        } else {
            assert_eq!(s.inline_blacklist, vec!["wechat", "chrome", "code"]);
        }
        assert!(cfg_text_apply(&mut s, "inlinelist", "   "));
        assert!(s.inline_blacklist.is_empty());
        assert!(!cfg_text_apply(&mut s, "nope", "1"));
        // 密码库三键：合法即收（归一），非法原值不动。
        assert!(cfg_text_apply(&mut s, "vault-server", "https://vault.example.com/"));
        assert_eq!(s.vault_server, "https://vault.example.com");
        assert!(cfg_text_apply(&mut s, "vault-server", ""));
        assert_eq!(s.vault_server, "");
        assert!(!cfg_text_apply(&mut s, "vault-server", "vault.example.com"));
        assert_eq!(s.vault_server, "");
        assert!(cfg_text_apply(&mut s, "vault-email", "user@example.com"));
        assert_eq!(s.vault_email, "user@example.com");
        assert!(!cfg_text_apply(&mut s, "vault-email", "not-an-email"));
        assert_eq!(s.vault_email, "user@example.com");
        assert!(cfg_text_apply(&mut s, "vault-exe", "C:\\tools\\bw.exe"));
        assert_eq!(s.vault_exe, "C:\\tools\\bw.exe");
        assert!(!cfg_text_apply(&mut s, "vault-exe", "   "));
        assert_eq!(s.vault_exe, "C:\\tools\\bw.exe");
        // 不记录名单：多词切分（vault-matchwords 同口径，丢单字节噪音）。
        assert!(cfg_text_apply(&mut s, "ignoretitle", "网上银行, 支付  a "));
        assert_eq!(s.ignore_title_keywords, vec!["网上银行", "支付"]);
        assert!(cfg_text_apply(&mut s, "ignorecontent", "验证码 password"));
        assert_eq!(s.ignore_content_keywords, vec!["验证码", "password"]);
        assert!(cfg_text_apply(&mut s, "ignoretitle", "   "));
        assert!(s.ignore_title_keywords.is_empty());
        // 保留天数：0~3650，越界拒收原值不动。
        assert!(cfg_text_apply(&mut s, "retention", "90"));
        assert_eq!(s.retention_days, 90);
        assert!(!cfg_text_apply(&mut s, "retention", "-1"));
        assert_eq!(s.retention_days, 90);
        assert!(!cfg_text_apply(&mut s, "retention", "99999"));
        assert_eq!(s.retention_days, 90);
        // MCP 端口只接受 1024–65535；非法/特权端口不落盘也不改 live。
        assert!(cfg_text_apply(&mut s, "mcpport", "52999"));
        assert_eq!(s.mcp_port, 52999);
        assert!(!cfg_text_apply(&mut s, "mcpport", "80"));
        assert!(!cfg_text_apply(&mut s, "mcpport", "65536"));
        assert!(!cfg_text_apply(&mut s, "mcpport", "abc"));
        assert_eq!(s.mcp_port, 52999);
    }

    #[test]
    fn cfg_choice_sets_known_values_and_rejects_unknown() {
        let mut s = crate::settings::Settings::default();
        // 下拉按原始值写入（不再点击循环）。
        assert!(cfg_choice_apply(&mut s, "theme", "Dark"));
        assert_eq!(s.theme, "Dark");
        assert!(cfg_choice_apply(&mut s, "theme", "Light"));
        assert_eq!(s.theme, "Light");
        assert!(cfg_choice_apply(&mut s, "theme", "System"));
        assert_eq!(s.theme, "System");
        // 白名单之外的值拒收，原值不动。
        assert!(!cfg_choice_apply(&mut s, "theme", "Blue"));
        assert_eq!(s.theme, "System");
        assert!(cfg_choice_apply(&mut s, "hide", "true"));
        assert!(s.hide_on_click_outside);
        assert!(cfg_choice_apply(&mut s, "hide", "false"));
        assert!(!s.hide_on_click_outside);
        assert!(!cfg_choice_apply(&mut s, "hide", "maybe"));
        assert!(!s.hide_on_click_outside);
        assert!(cfg_choice_apply(&mut s, "ballsize", "Large"));
        assert_eq!(s.floating_ball_size, "Large");
        assert!(!cfg_choice_apply(&mut s, "ballsize", "Huge"));
        assert!(cfg_choice_apply(&mut s, "ocrengine", "media"));
        assert_eq!(s.ocr_engine, "media");
        assert!(!cfg_choice_apply(&mut s, "ocrengine", "???"));
        assert_eq!(s.ocr_engine, "media");
        assert!(cfg_choice_apply(&mut s, "inlinemode", "prefix"));
        assert_eq!(s.inline_match_mode, "prefix");
        assert!(!cfg_choice_apply(&mut s, "inlinemode", "fuzzy"));
        assert_eq!(s.inline_match_mode, "prefix");
        assert!(cfg_choice_apply(&mut s, "inlinemode", "contains"));
        assert_eq!(s.inline_match_mode, "contains");
        // 密码库自动锁定：仅接受预设分钟档位，非法值拒收。
        assert_eq!(s.vault_auto_lock_minutes, 10);
        assert!(cfg_choice_apply(&mut s, "vault-autolock", "30"));
        assert_eq!(s.vault_auto_lock_minutes, 30);
        assert!(cfg_choice_apply(&mut s, "vault-autolock", "0"));
        assert_eq!(s.vault_auto_lock_minutes, 0);
        assert!(!cfg_choice_apply(&mut s, "vault-autolock", "7"));
        assert!(!cfg_choice_apply(&mut s, "vault-autolock", "-1"));
        assert_eq!(s.vault_auto_lock_minutes, 0);
        assert!(!cfg_choice_apply(&mut s, "nope", "x"));
    }

    #[test]
    fn vault_autolock_due_rules() {
        // 0 = 关闭，即使锁屏也不触发。
        assert!(!vault_autolock_due(0, 99999, true, true, false));
        // 未解锁/忙碌中不抢锁。
        assert!(!vault_autolock_due(10, 99999, false, false, false));
        assert!(!vault_autolock_due(10, 99999, true, true, true));
        // 空闲不到阈值不锁；到点即锁。
        assert!(!vault_autolock_due(10, 599, false, true, false));
        assert!(vault_autolock_due(10, 600, false, true, false));
        // 系统锁屏无视空闲时长直接触发。
        assert!(vault_autolock_due(10, 0, true, true, false));
    }

    #[test]
    fn vault_fill_failure_messages_are_actionable_by_reason() {
        // 分步登录页：账号已填但没看到密码框 → 指引先下一步/回车再按热键。
        let staged = fill_failure_message(FillFailKind::NoPasswordField, true);
        assert!(staged.contains("分步登录") && staged.contains("下一步"));
        assert!(staged.contains("Alt+2"));
        let plain = fill_failure_message(FillFailKind::NoPasswordField, false);
        assert!(!plain.contains("分步登录") && plain.contains("Alt+2"));
        assert!(fill_failure_message(FillFailKind::NoUsernameField, false).contains("Alt+1"));
        assert!(fill_failure_message(FillFailKind::RoleMismatchPassword, true).contains("密码框"));
        assert!(fill_failure_message(FillFailKind::RoleMismatchUsername, true).contains("用户名框"));
    }

    #[test]
    fn vault_fill_log_line_is_structured_and_sanitized() {
        let line = fill_log_line("fallback", "role-pw-mismatch", "Chrome.EXE");
        assert_eq!(line, "fill branch=fallback result=role-pw-mismatch app=Chrome.EXE");
        // 换行/等号/空格等不允许进入 app 字段，避免日志注入或伪装成其它字段。
        let dirty = fill_log_line("setvalue", "ok", "evil.exe\nresult=password=hunter2");
        assert!(!dirty.contains('\n'));
        assert_eq!(dirty.matches(" result=").count(), 1);
        assert_eq!(dirty.matches(" branch=").count(), 1);
    }

    #[test]
    fn itemid_routing_replaces_negative_id_hack() {
        // 路由一律看 ItemId：Db 走库，Ext("phrases") 走设置；未知命名空间两边都不走。
        assert_eq!(phrase_idx(ItemId::Ext("phrases", 0)), Some(0));
        assert_eq!(phrase_idx(ItemId::Ext("phrases", 2)), Some(2));
        assert_eq!(phrase_idx(ItemId::Db(12)), None);
        assert_eq!(phrase_idx(ItemId::Ext("vault", 0)), None);
        // UI 兼容：Slint 行 id 与历史值逐字节一致（Db 原值 / 短语 legacy 负值）。
        assert_eq!(ui_legacy_id(&item(7)).to_string(), "7");
        assert_eq!(ui_legacy_id(&pitem(0)).to_string(), phrase_entry_id(0).to_string());
        assert_eq!(ui_legacy_id(&pitem(2)).to_string(), phrase_entry_id(2).to_string());
        assert_eq!(phrase_entry_id(0), -1);
        assert_eq!(phrase_entry_id(2), -3);
        // 短语永远判文本段（合并粘贴可含短语），图片永远不是。
        assert!(is_text_seg(ItemId::Ext("phrases", 0), EntryKind::Text));
        assert!(!is_text_seg(ItemId::Db(3), EntryKind::Image));
        assert!(is_text_seg(ItemId::Db(5), EntryKind::Text));
    }

    #[test]
    fn phrase_matches_text_and_pinyin() {
        let qp = QuickPaste {
            phrase: "邮箱".into(),
            content: "hello@example.com".into(),
            use_count: 0,
        };
        assert!(phrase_matches(&qp, ""));
        assert!(phrase_matches(&qp, "hello"));
        assert!(phrase_matches(&qp, "邮箱"));
        assert!(phrase_matches(&qp, "yx"));
        assert!(!phrase_matches(&qp, "zzzz"));
    }

    #[test]
    fn truncate_preview_respects_lines() {
        let t = "one\ntwo\nthree";
        assert_eq!(truncate_preview(t, 1), "one …");
        assert_eq!(truncate_preview(t, 2), "one\ntwo …");
        assert_eq!(truncate_preview(t, 3), "one\ntwo\nthree");
    }

    #[test]
    fn split_hit_keeps_surrounding_text() {
        assert_eq!(
            split_hit("time1", "ti"),
            (String::new(), "ti".into(), "me1".into())
        );
        assert_eq!(
            split_hit("timeout 5 bash", "ti"),
            (String::new(), "ti".into(), "meout 5 bash".into())
        );
        // 调用方传入已小写查询；大小写不敏感由调用方保证。
        assert_eq!(
            split_hit("notice title", "ti"),
            ("no".into(), "ti".into(), "ce title".into())
        );
        assert_eq!(
            split_hit("你好世界", "ti"),
            (String::new(), String::new(), String::new())
        );
        assert_eq!(
            split_hit("hello", ""),
            (String::new(), String::new(), String::new())
        );
        // 小写化改变字节长度时不 panic，只是不高亮。
        assert_eq!(
            split_hit("TİTLE", "ti"),
            (String::new(), String::new(), String::new())
        );
    }

    #[test]
    fn split_hit_falls_back_to_pinyin() {
        // 拼音全拼：DB 侧 blob 命中「pingjie」，高亮必须落在「萍姐」上
        assert_eq!(
            split_hit("萍姐，我是", "pingjie"),
            (String::new(), "萍姐".into(), "，我是".into())
        );
        // 首字母
        assert_eq!(
            split_hit("萍姐，我是", "pj"),
            (String::new(), "萍姐".into(), "，我是".into())
        );
        // 命中不在开头
        assert_eq!(
            split_hit("回复萍姐的消息", "pingjie"),
            ("回复".into(), "萍姐".into(), "的消息".into())
        );
        // 空格分词：两段各自命中，包络覆盖中间
        assert_eq!(
            split_hit("萍姐，我是", "ping jie"),
            (String::new(), "萍姐".into(), "，我是".into())
        );
        // 字面仍是第一优先级（不会被拼音抢走）
        assert_eq!(
            split_hit("pingjie 是拼音", "pingjie"),
            (String::new(), "pingjie".into(), " 是拼音".into())
        );
        // 完全未命中 → 整段显示
        assert_eq!(
            split_hit("萍姐，我是", "zzz"),
            (String::new(), String::new(), String::new())
        );
    }

    #[test]
    fn visible_index_follows_first_row() {
        assert_eq!(visible_index_label(0, 0), "1");
        assert_eq!(visible_index_label(8, 0), "9");
        assert_eq!(visible_index_label(9, 0), "");
        assert_eq!(visible_index_label(8, 8), "1");
        assert_eq!(visible_index_label(16, 8), "9");
        assert_eq!(visible_index_label(17, 8), "");
        assert_eq!(index_of_display(1, 8, 20), Some(8));
        assert_eq!(index_of_display(9, 8, 20), Some(16));
        assert_eq!(index_of_display(1, 0, 0), None);
    }

    #[test]
    fn hotkey_matches_exact() {
        let hk = crate::settings::Hotkey::new(crate::settings::MOD_CONTROL, 0xBD);
        assert!(hk.matches(crate::settings::MOD_CONTROL, 0xBD));
        assert!(!hk.matches(crate::settings::MOD_CONTROL | crate::settings::MOD_SHIFT, 0xBD));
        assert!(!hk.matches(crate::settings::MOD_CONTROL, 0xBB));
    }

    #[test]
    fn json_preview_pretty_prints_structure() {
        let (text, mono, extra) = format_preview_text(r#"{"a":1,"b":[true]}"#.into());
        assert!(mono);
        assert!(text.contains('\n'));
        assert!(text.contains("\"a\": 1"));
        let extra = extra.expect("json shape");
        assert!(extra.contains("对象"));
        assert!(extra.contains("2 个键"));
    }

    #[test]
    fn json_array_preview_summarizes_len() {
        let (text, mono, extra) = format_preview_text("[1,2,3]".into());
        assert!(mono);
        assert!(text.contains('\n'));
        let extra = extra.expect("array shape");
        assert!(extra.contains("数组"));
        assert!(extra.contains("3 项"));
    }

    #[test]
    fn color_preview_normalizes_hex() {
        let (text, mono, extra) = format_preview_text("#0b1220\n深海墨".into());
        assert!(!mono);
        assert!(text.starts_with("#0B1220"));
        assert!(text.contains("深海墨"));
        assert_eq!(extra.as_deref(), Some("HEX 色值"));
        let (rgb, hex) = parse_clipboard_color("#8fe9c9").expect("color");
        assert_eq!(hex, "#8FE9C9");
        assert_eq!(rgb, 0x8FE9C9);
    }

    #[test]
    fn code_preview_uses_mono() {
        let src = "export function apply() {\n  return 1;\n}\n";
        let (text, mono, extra) = format_preview_text(src.into());
        assert!(mono);
        assert!(text.contains("export function"));
        let extra = extra.expect("code shape");
        assert!(extra.contains("代码"));
    }

    #[test]
    fn plain_text_preview_keeps_content() {
        let (text, mono, extra) = format_preview_text("hello world".into());
        assert!(!mono);
        assert_eq!(text, "hello world");
        assert!(extra.is_none());
    }

    #[test]
    fn fill_inclusive_keeps_both_ends() {
        let mut set = BTreeSet::new();
        fill_inclusive(&mut set, 0, 4);
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
        fill_inclusive(&mut set, 3, 1);
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn row_picked_only_marks_multi() {
        let empty = BTreeSet::new();
        assert!(!row_picked(4, &empty, 4), "单选不写 picked");
        let single = BTreeSet::from([4]);
        assert!(!row_picked(4, &single, 4));
        assert!(!row_picked(4, &single, 0));
        let mut set = BTreeSet::new();
        fill_inclusive(&mut set, 0, 4);
        assert!(row_picked(4, &set, 0), "区间含起始行");
        assert!(row_picked(4, &set, 4), "区间含当前行");
        assert!(!row_picked(4, &set, 5));
    }

    #[test]
    fn well_formed_json_matches_strict_parse() {
        assert!(!is_well_formed_json(""));
        assert!(!is_well_formed_json("   "));
        assert!(!is_well_formed_json("not json"));
        assert!(!is_well_formed_json("{a:1}"));
        assert!(is_well_formed_json("{\"a\":1}"));
        assert!(is_well_formed_json(" [1, 2] "));
        assert!(is_well_formed_json("\"hi\""));
    }

    #[test]
    fn parse_menu_action_covers_wpf_and_extras() {
        assert!(matches!(parse_menu_action("paste"), Some(MenuAction::Paste)));
        assert!(matches!(parse_menu_action("batchall"), Some(MenuAction::BatchAll)));
        assert!(matches!(parse_menu_action("ocr"), Some(MenuAction::OcrPaste)));
        assert!(matches!(parse_menu_action("ocrcopy"), Some(MenuAction::OcrCopy)));
        assert!(matches!(parse_menu_action("openfile"), Some(MenuAction::OpenFile)));
        assert!(matches!(parse_menu_action("revealfile"), Some(MenuAction::RevealFile)));
        assert!(matches!(parse_menu_action("file"), Some(MenuAction::PasteAsFile)));
        assert!(matches!(parse_menu_action("json"), Some(MenuAction::PasteAsJson)));
        assert!(matches!(parse_menu_action("delete"), Some(MenuAction::Delete)));
        assert!(matches!(parse_menu_action("copyuser"), Some(MenuAction::CopyUser)));
        assert!(parse_menu_action("unknown").is_none());
    }

    #[test]
    fn parse_ocr_lines_roundtrip_clamp_and_degrade() {
        assert!(parse_ocr_lines("").is_empty());
        assert!(parse_ocr_lines("not json").is_empty());
        assert!(parse_ocr_lines("[]").is_empty());
        let lines = parse_ocr_lines(
            r#"[{"text":"第一行","x":0.1,"y":0.2,"w":0.5,"h":0.1},{"text":"  ","x":0,"y":0,"w":0.1,"h":0.1},{"text":"second line","x":-0.5,"y":0.9,"w":9.0,"h":9.0}]"#,
        );
        assert_eq!(lines.len(), 2, "空行丢弃，越界钳制");
        assert_eq!(lines[0].text, "第一行");
        assert!((lines[0].x - 0.1).abs() < 1e-6);
        assert_eq!(lines[1].text, "second line");
        assert!(lines[1].x >= 0.0 && lines[1].y >= 0.0);
        assert!(lines[1].x + lines[1].w <= 1.0 + 1e-6);
        assert!(lines[1].y + lines[1].h <= 1.0 + 1e-6);
    }

    fn ocr_block_line(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLineView {
        OcrLineView {
            text: text.into(),
            x,
            y,
            w,
            h,
            words: Vec::new(),
        }
    }

    #[test]
    fn grouped_ocr_text_by_vertical_gap() {
        let lines = vec![
            ocr_block_line("第一行内容", 0.1, 0.10, 0.5, 0.06),
            ocr_block_line("第二行内容", 0.12, 0.17, 0.5, 0.06),
            ocr_block_line("   ", 0.1, 0.30, 0.5, 0.06),
            ocr_block_line("第三行很远", 0.1, 0.50, 0.4, 0.06),
        ];
        // 紧贴两行同块换行，空行不拆块，远行另起块
        assert_eq!(
            grouped_ocr_text(&lines),
            ("第一行内容\n第二行内容\n第三行很远".to_string(), 2)
        );
        // 同视觉行碎片拼回一行（y 重叠）
        let frags = vec![
            ocr_block_line("生", 0.1, 0.1, 0.05, 0.06),
            ocr_block_line("态", 0.15, 0.1, 0.05, 0.06),
            ocr_block_line("绿证", 0.2, 0.1, 0.1, 0.06),
        ];
        assert_eq!(
            grouped_ocr_text(&frags),
            ("生态绿证".to_string(), 1)
        );
        // 空输入
        assert_eq!(grouped_ocr_text(&[]), (String::new(), 0));
    }

    #[test]
    fn join_block_lines_merges_fragments() {
        // 碎片单字行拼回：CJK 不补空格
        assert_eq!(join_block_lines(&["A", "WHERE", "id"]), "A WHERE id");
        assert_eq!(join_block_lines(&["生态", "绿证", "核销期"]), "生态绿证核销期");
        assert_eq!(join_block_lines(&["MA.", "1002"]), "MA.1002");
        assert_eq!(join_block_lines(&[]), "");
        assert_eq!(join_block_lines(&["单行"]), "单行");
    }

    #[test]
    fn ocr_rect_and_point_hit_helpers() {
        let w = |text: &str, x: f32, y: f32| OcrWordView {
            text: text.into(),
            x,
            y,
            w: 0.1,
            h: 0.1,
        };
        let lines = vec![OcrLineView {
            text: "你好世界".into(),
            x: 0.0,
            y: 0.1,
            w: 0.4,
            h: 0.1,
            words: vec![w("你", 0.0, 0.1), w("好", 0.1, 0.1)],
        }];
        // 点选最小框
        let (t, r) = ocr_unit_at(&lines, 0.15, 0.15).expect("hit");
        assert_eq!(t, "好");
        assert!((r[0] - 0.1).abs() < 1e-6);
        assert_eq!(ocr_unit_at(&lines, 0.9, 0.9), None);
        // 框选拼接（行内全中用行文本）
        assert_eq!(ocr_lines_in_rect(&lines, 0.0, 0.05, 0.5, 0.25), "你好世界");
        assert_eq!(ocr_lines_in_rect(&lines, 0.0, 0.05, 0.12, 0.25), "你");
    }

    #[test]
    fn pdf_text_layer_reuses_ocr_selection() {
        let lines = vec![xdoc_model::pdf::PdfTextLine {
            text: "Clipx 跨平台".into(),
            x: 0.1,
            y: 0.1,
            w: 0.5,
            h: 0.05,
            words: vec![
                xdoc_model::pdf::PdfTextWord {
                    text: "Clipx".into(),
                    x: 0.1,
                    y: 0.1,
                    w: 0.15,
                    h: 0.05,
                },
                xdoc_model::pdf::PdfTextWord {
                    text: "跨".into(),
                    x: 0.3,
                    y: 0.1,
                    w: 0.05,
                    h: 0.05,
                },
                xdoc_model::pdf::PdfTextWord {
                    text: "平".into(),
                    x: 0.35,
                    y: 0.1,
                    w: 0.05,
                    h: 0.05,
                },
                xdoc_model::pdf::PdfTextWord {
                    text: "台".into(),
                    x: 0.4,
                    y: 0.1,
                    w: 0.05,
                    h: 0.05,
                },
            ],
        }];
        let views = pdf_text_to_ocr_lines(&lines);
        let flat = flatten_ocr_words(&views);
        // Latin 词按字拆成 5 格，CJK 每字 1 格。
        assert_eq!(flat.len(), 8);
        assert_eq!(flat[0].text, "C");
        assert_eq!(flat[5].text, "跨");
        assert_eq!(ocr_text_in_word_range(&flat, 5, 7), "跨平台");
        assert_eq!(ocr_text_in_word_range(&flat, 0, 4), "Clipx");
        let runs = ocr_selection_runs(&flat, 5, 7);
        assert_eq!(runs.len(), 1);
        let idx = ocr_nearest_word(&flat, 0.22, 0.12).expect("hit PDF word");
        assert!((0..=4).contains(&idx));
    }

    #[test]
    fn preview_focus_only_keeps_esc_and_enter() {
        use crate::keyboard_hook::KeyEvt;
        assert!(preview_focus_panel_key(&KeyEvt::Esc));
        assert!(preview_focus_panel_key(&KeyEvt::Enter));
        assert!(!preview_focus_panel_key(&KeyEvt::Up));
        assert!(!preview_focus_panel_key(&KeyEvt::Down));
        assert!(!preview_focus_panel_key(&KeyEvt::Left));
        assert!(!preview_focus_panel_key(&KeyEvt::Space));
        assert!(!preview_focus_panel_key(&KeyEvt::Char('c')));
        assert!(!preview_focus_panel_key(&KeyEvt::Backspace));
        assert!(!preview_focus_panel_key(&KeyEvt::Tab));
        assert!(!preview_focus_panel_key(&KeyEvt::Delete));
    }

    #[test]
    fn parse_ocr_lines_ignores_word_payload() {
        // 词框只存库：含 words 的旧 JSON 照样解析出行（词丢弃）。
        let v = parse_ocr_lines(
            r#"[{"text":"ab","x":0,"y":0,"w":1,"h":0.5,"words":[{"text":"a","x":0,"y":0,"w":0.5,"h":0.5}]}]"#,
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].text, "ab");
        assert!(parse_ocr_lines("not json").is_empty());
    }

    // ===== 批次模式（FIFO / LIFO）：三态循环、入队顺序、去重移位、出队 =====

    #[test]
    fn batch_pin_target_toggles_only_the_pinned_mode() {
        // 未钉住双击 FIFO/LIFO = 切到该模式并钉住；大小写宽容。
        assert_eq!(batch_pin_target(false, "Off", "Fifo"), Some(("Fifo", true)));
        assert_eq!(batch_pin_target(false, "Off", "LIFO"), Some(("Lifo", true)));
        assert_eq!(batch_pin_target(true, "Fifo", "Lifo"), Some(("Lifo", true)));
        // 再双击当前已钉住的同一段 = 取消钉住（模式保持）。
        assert_eq!(batch_pin_target(true, "Fifo", "Fifo"), Some(("Fifo", false)));
        assert_eq!(batch_pin_target(true, "Lifo", "lifo"), Some(("Lifo", false)));
        // 已钉住 FIFO 但请求的是另一段：切过去并钉住新段，不是取消。
        assert_eq!(batch_pin_target(true, "Fifo", "Lifo"), Some(("Lifo", true)));
        // Off 不能钉。
        assert_eq!(batch_pin_target(false, "Off", "Off"), None);
        assert_eq!(batch_pin_target(true, "Fifo", "Off"), None);
    }

    #[test]
    fn batch_mode_cycles_off_lifo_fifo() {
        // 方向对齐 WPF：普通 → LIFO → FIFO → 普通。
        assert_eq!(next_batch_mode("Off"), "Lifo");
        assert_eq!(next_batch_mode("Lifo"), "Fifo");
        assert_eq!(next_batch_mode("Fifo"), "Off");
        // 三轮回到原点（循环闭合）。
        let mut m = "Off";
        for _ in 0..3 {
            m = next_batch_mode(m);
        }
        assert_eq!(m, "Off");
        // 脏值（手改 settings.json）不 panic，归到 Off，不断链。
        assert_eq!(next_batch_mode("WTF"), "Off");
    }

    #[test]
        fn batch_enqueue_fifo_appends_and_lifo_prepends() {
        use ItemId::Db;
        // 入队一律「追加到尾」：顺序稳定，FIFO/LIFO 的差别只在**消费端**。
        let mut q = Vec::new();
        push_batch_queue(&mut q, "Fifo", Db(1));
        push_batch_queue(&mut q, "Fifo", Db(2));
        push_batch_queue(&mut q, "Fifo", Db(3));
        assert_eq!(q, vec![Db(1), Db(2), Db(3)]);
        assert_eq!(queue_next("Fifo", &q), Some(Db(1)), "FIFO 先贴队首");

        let mut q = Vec::new();
        push_batch_queue(&mut q, "Lifo", Db(1));
        push_batch_queue(&mut q, "Lifo", Db(2));
        push_batch_queue(&mut q, "Lifo", Db(3));
        assert_eq!(q, vec![Db(1), Db(2), Db(3)], "LIFO 也按入队顺序存");
        assert_eq!(queue_next("Lifo", &q), Some(Db(3)), "LIFO 先贴队尾（最后入队）");
    }
    #[test]
        fn batch_enqueue_dedups_by_moving_not_ignoring() {
        use ItemId::Db;
        // 重复入队 = 移到队尾（两种模式同一实现），不是忽略。
        let mut q = vec![Db(1), Db(2), Db(3)];
        push_batch_queue(&mut q, "Fifo", Db(1));
        assert_eq!(q, vec![Db(2), Db(3), Db(1)], "重复入队应移到队尾");
        assert_eq!(q.len(), 3, "去重后长度不变");

        let mut q = vec![Db(1), Db(2), Db(3)];
        push_batch_queue(&mut q, "Lifo", Db(2));
        assert_eq!(q, vec![Db(1), Db(3), Db(2)], "LIFO 同样是移到队尾");
        assert_eq!(q.len(), 3);
    }
    #[test]
        fn batch_enqueue_head_invariant_holds_for_fifo_tail_push() {
        use ItemId::Db;
        // 「下一条要贴的变了才写剪贴板」依赖 queue_next：
        // FIFO 队首不动；LIFO 队尾就是新条目，必然变。
        let mut q = vec![Db(1)];
        let head = queue_next("Fifo", &q);
        push_batch_queue(&mut q, "Fifo", Db(2));
        assert_eq!(queue_next("Fifo", &q), head, "FIFO 追加不得改变下一条");

        let mut q = vec![Db(1)];
        let head = queue_next("Lifo", &q);
        push_batch_queue(&mut q, "Lifo", Db(2));
        assert_ne!(queue_next("Lifo", &q), head, "LIFO 追加必须换成新条目");
    }
    #[test]
    fn batch_label_shows_mode_and_queue_len() {
        // 底栏胶囊文案：空队只显模式，有队带计数；非批量模式显「普通」。
        assert_eq!(batch_label_for("Off", 0), "普通");
        assert_eq!(batch_label_for("Off", 3), "普通", "关闭时忽略队列长度");
        assert_eq!(batch_label_for("Fifo", 0), "FIFO");
        assert_eq!(batch_label_for("Fifo", 2), "FIFO · 2");
        assert_eq!(batch_label_for("Lifo", 0), "LIFO");
        assert_eq!(batch_label_for("Lifo", 5), "LIFO · 5");
    }

    #[test]
    fn batch_head_still_requires_mode_on_and_matching_head() {
        use ItemId::Db;
        // 写队首前的三重校验：模式仍在、队列非空、队首仍是预期条目。
        assert!(batch_head_ok("Fifo", &[Db(7), Db(8)], Db(7)));
        assert!(!batch_head_ok("Fifo", &[Db(7), Db(8)], Db(8)), "非队首不算");
        assert!(!batch_head_ok("Fifo", &[Db(7), Db(8)], Db(99)));
        // 模式已关：即使队首没变也不能写（否则会盖住用户刚复制的内容）。
        assert!(!batch_head_ok("Off", &[Db(7), Db(8)], Db(7)), "模式关闭后不得写队首");
        // 空队。
        assert!(!batch_head_ok("Fifo", &[], Db(7)));
        assert!(batch_head_ok("Lifo", &[Db(7)], Db(7)), "两种批量模式判定一致");
    }

    #[test]
    fn auto_copy_restages_fifo_head_after_tail_enqueue() {
        use ItemId::Db;
        // FIFO 已经有队首 A，复制 B 入队尾后剪贴板里是 B；下一口仍应是 A，
        // 必须把 A 重新预写回剪贴板（v0.10.29 现场：第一口总贴最后入队的 B）。
        assert_eq!(
            auto_copy_head_needs_restage("Fifo", &[Db(1), Db(2)], Db(2)),
            Some(Db(1))
        );
        assert_eq!(
            auto_copy_head_needs_restage("Fifo", &[Db(1), Db(2), Db(3)], Db(3)),
            Some(Db(1))
        );
        // FIFO 空队首条入队 / 复制的是队首：剪贴板天然就是队首，无需多写一次。
        assert_eq!(auto_copy_head_needs_restage("Fifo", &[Db(1)], Db(1)), None);
        // LIFO 新复制的就是队尾=下一口，剪贴板已正确；重复复制旧条目才需恢复队尾。
        assert_eq!(
            auto_copy_head_needs_restage("Lifo", &[Db(1), Db(2)], Db(2)),
            None
        );
        assert_eq!(
            auto_copy_head_needs_restage("Lifo", &[Db(1), Db(2)], Db(1)),
            Some(Db(2))
        );
        // Off / 空队不写。
        assert_eq!(auto_copy_head_needs_restage("Off", &[Db(1)], Db(2)), None);
        assert_eq!(auto_copy_head_needs_restage("Fifo", &[], Db(2)), None);
    }

    #[test]
    fn row_click_enqueue_restages_head_when_next_changes() {
        use ItemId::Db;
        // Alt+点选入队：首次入队必须把队首预写回剪贴板，否则隐藏态第一口 Ctrl+V
        // 会贴到旧剪贴板（现场：点选 A/B/C，第一口贴出 C，A 被顶掉）。
        let mut q = vec![];
        let before = queue_next("Fifo", &q);
        push_batch_queue(&mut q, "Fifo", Db(1));
        assert_eq!(
            queue_changed_head("Fifo", before, &q),
            Some(Db(1)),
            "首次点选入队必须预写队首"
        );

        // 追加到队尾不改 FIFO 队首：剪贴板已经是 A，无需重复写。
        let before = queue_next("Fifo", &q);
        push_batch_queue(&mut q, "Fifo", Db(2));
        assert_eq!(queue_changed_head("Fifo", before, &q), None);

        // 再点队首把它出队：下一口变成 B，必须同步剪贴板。
        let before = queue_next("Fifo", &q);
        q.retain(|x| *x != Db(1));
        assert_eq!(
            queue_changed_head("Fifo", before, &q),
            Some(Db(2)),
            "队首出队后必须把新队首写回剪贴板"
        );

        // LIFO 新点选一条：队尾变了，下一口也变了，同样要预写。
        let mut q = vec![Db(1)];
        let before = queue_next("Lifo", &q);
        push_batch_queue(&mut q, "Lifo", Db(2));
        assert_eq!(queue_changed_head("Lifo", before, &q), Some(Db(2)));

        // Off 模式不写。
        assert_eq!(queue_changed_head("Off", None, &[Db(1)]), None);
    }

    #[test]
    fn reorder_queue_first_puts_queue_on_top_in_queue_order() {
        use ItemId::Db;
        // 无搜索/筛选时队列条目置顶，且按队列顺序排；非队列条目保持原序跟在后面。
        let mut out = vec![item(10), item(20), item(30), item(40)];
        reorder_queue_first_by("Fifo", &[Db(30), Db(10)], false, &mut out);
        assert_eq!(
            out.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![Db(30), Db(10), Db(20), Db(40)],
            "队列条目按队列序置顶，其余原序跟随"
        );
    }

    #[test]
    fn reorder_queue_first_skips_when_searching_or_off() {
        use ItemId::Db;
        // 检索态 / 类型筛选态不重排（用户想按相关度看），批量模式关闭也不重排。
        let mut out = vec![item(10), item(30)];
        reorder_queue_first_by("Fifo", &[Db(30)], true, &mut out);
        assert_eq!(out.iter().map(|m| m.id).collect::<Vec<_>>(), vec![Db(10), Db(30)]);

        let mut out = vec![item(10), item(30)];
        reorder_queue_first_by("Off", &[Db(30)], false, &mut out);
        assert_eq!(out.iter().map(|m| m.id).collect::<Vec<_>>(), vec![Db(10), Db(30)]);

        // 队列为空（等价于没开批量）：即使模式是 Fifo 也不动。
        let mut out = vec![item(10), item(30)];
        reorder_queue_first_by("Fifo", &[], false, &mut out);
        assert_eq!(out.iter().map(|m| m.id).collect::<Vec<_>>(), vec![Db(10), Db(30)]);
    }

    #[test]
    fn reorder_queue_first_handles_all_queued_and_unknown_ids() {
        use ItemId::Db;
        // 全部在队列里：纯按队列序。
        let mut out = vec![item(1), item(2)];
        reorder_queue_first_by("Lifo", &[Db(2), Db(1)], false, &mut out);
        assert_eq!(out.iter().map(|m| m.id).collect::<Vec<_>>(), vec![Db(2), Db(1)]);

        // 队列里含列表中已不存在的 id（面板隐藏期删掉的）：不 panic，也不会凭空造行。
        let mut out = vec![item(1)];
        reorder_queue_first_by("Fifo", &[Db(99), Db(1)], false, &mut out);
        assert_eq!(out.iter().map(|m| m.id).collect::<Vec<_>>(), vec![Db(1)]);
    }

    #[test]
    fn adjacent_runs_group_text_vs_files() {
        use EntryKind::*;
        use ItemId::Db;
        let ids = [
            (Db(1), Text),
            (Db(2), RichText),
            (Db(3), Image),
            (Db(4), Files),
            (Db(5), Text),
        ];
        let segs = adjacent_paste_segs(&ids);
        assert_eq!(
            segs,
            vec![
                PasteSeg::MergeText(vec![(Db(1), Text), (Db(2), RichText)]),
                PasteSeg::MergeFiles(vec![(Db(3), Image), (Db(4), Files)]),
                PasteSeg::Single(Db(5), Text),
            ]
        );
        let singles = adjacent_paste_segs(&[(Db(9), Image)]);
        assert_eq!(singles, vec![PasteSeg::Single(Db(9), Image)]);
    }

    #[test]
    fn queue_multi_paste_uses_fifo_lifo_consumption_order() {
        use EntryKind::Text;
        use ItemId::Db;

        let selected = vec![
            (Db(1), Text),
            (Db(2), Text),
            (Db(4), Text),
        ];
        // 队列只表示入队顺序；FIFO 从头消费，LIFO 从尾消费。
        let queue = vec![Db(2), Db(4), Db(1)];

        let fifo = order_entries_by_queue(selected.clone(), &queue, "Fifo");
        assert_eq!(
            fifo.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
            vec![Db(2), Db(4), Db(1)]
        );

        let lifo = order_entries_by_queue(selected, &queue, "Lifo");
        assert_eq!(
            lifo.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
            vec![Db(1), Db(4), Db(2)]
        );

        // 多选里混入未入队条目时，已入队部分按消费序，其余稳定保留列表顺序。
        let mixed = vec![(Db(1), Text), (Db(2), Text), (Db(3), Text)];
        let mixed_order = order_entries_by_queue(mixed, &[Db(2)], "Fifo");
        assert_eq!(
            mixed_order
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![Db(2), Db(1), Db(3)]
        );
    }

    #[test]
    fn queue_enter_without_multi_markers_uses_whole_queue_or_head() {
        use ItemId::Db;
        let queue = vec![Db(2), Db(4), Db(1)];

        // 排好队后没有 sel_set 多选标记：Ctrl+Enter 仍应贴整个队列。
        assert_eq!(
            queue_enter_plan("Fifo", &queue, &[Db(4)], false, true),
            QueueEnterPlan::Paste(vec![Db(2), Db(4), Db(1)])
        );
        assert_eq!(
            queue_enter_plan("Lifo", &queue, &[Db(4)], false, true),
            QueueEnterPlan::Paste(vec![Db(1), Db(4), Db(2)])
        );

        // 直接 Enter 只贴当前消费顺序的第一条。
        assert_eq!(
            queue_enter_plan("Fifo", &queue, &[Db(4)], false, false),
            QueueEnterPlan::Paste(vec![Db(2)])
        );
        assert_eq!(
            queue_enter_plan("Lifo", &queue, &[Db(4)], false, false),
            QueueEnterPlan::Paste(vec![Db(1)])
        );

        // 显式多选子集优先于整队；Enter 只取排序后的首项。
        assert_eq!(
            queue_enter_plan("Lifo", &queue, &[Db(2), Db(4)], true, true),
            QueueEnterPlan::Paste(vec![Db(4), Db(2)])
        );
        assert_eq!(
            queue_enter_plan("Lifo", &queue, &[Db(2), Db(4)], true, false),
            QueueEnterPlan::Paste(vec![Db(4)])
        );

        // 空队列单选交回旧的入队逻辑，不能伪造粘贴。
        assert_eq!(
            queue_enter_plan("Fifo", &[], &[Db(9)], false, false),
            QueueEnterPlan::Fallback
        );
        assert_eq!(
            queue_enter_plan("Fifo", &[], &[Db(9)], false, true),
            QueueEnterPlan::Fallback
        );

        let pasted_at = std::time::Instant::now();
        assert!(enter_repeat_guard(
            Some(pasted_at),
            pasted_at + Duration::from_millis(499)
        ));
        assert!(!enter_repeat_guard(
            Some(pasted_at),
            pasted_at + Duration::from_millis(501)
        ));
        assert!(!enter_repeat_guard(None, pasted_at));
    }

    #[test]
    fn manual_queue_paste_removes_only_pasted_ids() {
        use ItemId::Db;
        let mut queue = vec![Db(2), Db(4), Db(1), Db(8)];
        remove_queue_ids(&mut queue, &[Db(4), Db(1)]);
        assert_eq!(queue, vec![Db(2), Db(8)]);

        // 普通多选里的非队列 ID 不影响队列。
        remove_queue_ids(&mut queue, &[Db(99), Db(2)]);
        assert_eq!(queue, vec![Db(8)]);

        remove_queue_ids(&mut queue, &[Db(8)]);
        assert!(queue.is_empty());
    }

    // ===== 托盘图标：模式配色 + F/L 字母 =====

    #[test]
    fn tray_palette_matches_wpf_mode_colors() {
        // 与 WPF TrayIconSvg 常量逐字节对齐，改色必须同步老版规格。
        assert_eq!(tray_mode_palette("Fifo").0, (37, 99, 235), "FIFO 主色 #2563EB");
        assert_eq!(tray_mode_palette("Fifo").1, (191, 219, 254), "FIFO 浅条 #BFDBFE");
        assert_eq!(tray_mode_palette("Lifo").0, (202, 138, 4), "LIFO 主色 #CA8A04");
        assert_eq!(tray_mode_palette("Lifo").1, (254, 240, 138), "LIFO 浅条 #FEF08A");
        assert_eq!(tray_mode_palette("Off").0, (19, 148, 147), "普通主色 #139493");
        assert_eq!(tray_mode_palette("Off").1, (181, 232, 231), "普通浅条 #B5E8E7");
    }

    #[test]
    fn tray_letter_only_for_batch_modes() {
        // 字母是最有效的区分手段（16px 下蓝/青几乎分不开），必须只在批量模式出现。
        assert_eq!(tray_mode_palette("Fifo").2, Some('F'));
        assert_eq!(tray_mode_palette("Lifo").2, Some('L'));
        assert_eq!(tray_mode_palette("Off").2, None, "普通模式不叠字母");
        assert_eq!(tray_mode_palette("garbage").2, None, "脏值退化为普通");
    }

    #[test]
    fn tray_glyph_renders_with_letter_pixels() {
        // 生成三种模式的图标不 panic；RGBA 尺寸与资产一致。
        for mode in ["Off", "Fifo", "Lifo"] {
            let (rgba, w, h) = tray_icon_rgba(mode);
            assert_eq!(w, TRAY_ICON_SIZE, "{mode} 宽度");
            assert_eq!(h, TRAY_ICON_SIZE, "{mode} 高度");
            assert_eq!(rgba.len(), (w * h * 4) as usize, "{mode} 像素数");
        }
    }

    #[test]
    fn icon_glyph_shapes_are_5x7_and_distinct() {
        // 点阵必须 5 位宽（高 3 位为 0），F 与 L 不能画成同一个。
        let f = icon_glyph('F');
        let l = icon_glyph('L');
        assert_ne!(f, l, "F 与 L 字形必须可区分");
        for bits in f.iter().chain(l.iter()) {
            assert_eq!(*bits >> 5, 0, "超出 5 位列宽：{bits:#07b}");
        }
        assert_eq!(icon_glyph('Z'), [0; 7], "未备字形返回全空");
        // 首行有笔画（不是空字形）。
        assert!(f[0] != 0 && l[0] != 0);
    }

    #[test]
    fn draw_icon_letter_stays_inside_canvas() {
        // 贴边绘制不得越界 panic（ox/oy 由边距推得，改边距时先在这里炸）。
        let mut img = image::RgbaImage::new(TRAY_ICON_SIZE, TRAY_ICON_SIZE);
        draw_icon_letter(&mut img, 'F', (1, 2, 3));
        draw_icon_letter(&mut img, 'L', (4, 5, 6));
        // 至少有一个像素被写成不透明（说明真的画进去了）。
        let painted = img.pixels().filter(|p| p[3] == 0xFF).count();
        assert!(painted > 0, "字母应落下像素");
    }

    // ===== --batch-demo 注入 =====

    #[test]
    fn demo_mode_name_normalizes() {
        assert_eq!(demo_mode_name("fifo"), "Fifo");
        assert_eq!(demo_mode_name("lifo"), "Lifo");
        assert_eq!(demo_mode_name("off"), "Off");
        assert_eq!(demo_mode_name("garbage"), "Off", "脏值退化为普通");
    }

    #[test]
        fn demo_queue_orders_head_per_mode() {
        use ItemId::Db;
        let items: Vec<ListItem> = (1..=5).map(item).collect();

        // 两种模式都按列表正序入队；差别只在「下一条」。
        let q = demo_queue_for("Fifo", &items);
        assert_eq!(q, vec![Db(1), Db(2), Db(3)], "取前 3 条、按列表正序");
        assert_eq!(queue_next("Fifo", &q), Some(Db(1)), "FIFO 先贴第 1 条");

        let q = demo_queue_for("Lifo", &items);
        assert_eq!(q, vec![Db(1), Db(2), Db(3)], "LIFO 存储顺序相同");
        assert_eq!(queue_next("Lifo", &q), Some(Db(3)), "LIFO 先贴第 3 条");

        assert!(demo_queue_for("Off", &items).is_empty());
    }
    #[test]
        fn demo_queue_handles_short_and_empty_lists() {
        use ItemId::Db;
        // 列表不足 3 条：取到多少算多少，不 panic；两种模式存储顺序一致。
        let items: Vec<ListItem> = (1..=2).map(item).collect();
        assert_eq!(demo_queue_for("Fifo", &items), vec![Db(1), Db(2)]);
        assert_eq!(demo_queue_for("Lifo", &items), vec![Db(1), Db(2)]);
        assert!(demo_queue_for("Fifo", &[]).is_empty());
    }
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn text_session_anchor_requires_same_fg_same_click_and_fresh_activity() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let sess = Some(TextInputSession {
            fg: 100,
            click_x: 400,
            click_y: 300,
            click_at: t0,
            last_activity: t0,
        });
        // 正常：同一前台窗 + 同一次点击 + 2 分钟内仍在输入 -> 点击点下移 8px。
        assert_eq!(
            session_anchor_from(sess, t0 + Duration::from_secs(5), 100, false, Some((100, 400, 300, t0))),
            Some((400, 308))
        );
        // 切了前台窗口 -> 会话立即失效。
        assert_eq!(
            session_anchor_from(sess, t0 + Duration::from_secs(5), 200, false, Some((100, 400, 300, t0))),
            None
        );
        // 同一窗口内点了别处（新点击时刻）-> 旧会话失效，等下一次文本活动再建。
        assert_eq!(
            session_anchor_from(
                sess,
                t0 + Duration::from_secs(5),
                100,
                false,
                Some((100, 520, 420, t0 + Duration::from_secs(1)))
            ),
            None
        );
        // 焦点落到自家窗口 / 无点击记录 / 闲置超时 -> 都不显示。
        assert_eq!(
            session_anchor_from(sess, t0 + Duration::from_secs(5), 100, true, Some((100, 400, 300, t0))),
            None
        );
        assert_eq!(
            session_anchor_from(sess, t0 + Duration::from_secs(5), 100, false, None),
            None
        );
        assert_eq!(
            session_anchor_from(
                sess,
                t0 + TEXT_SESSION_IDLE + Duration::from_secs(1),
                100,
                false,
                Some((100, 400, 300, t0))
            ),
            None
        );
        // 从未建立会话 -> None。
        assert_eq!(
            session_anchor_from(None, t0, 100, false, Some((100, 400, 300, t0))),
            None
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn selection_anchor_requires_same_fg_same_gesture_click_and_freshness() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let sess = Some(SelectionHudSession {
            fg: 100,
            x: 640,
            y: 420,
            at: t0,
            click_at: t0,
        });
        // 正常：同一前台窗 + 选区收笔后再没点过别处 + 2 分钟内 -> 收笔点下移 8px。
        assert_eq!(
            selection_anchor_from(sess, t0 + Duration::from_secs(5), 100, false, Some((100, 640, 420, t0))),
            Some((640, 428))
        );
        // 切了前台窗口 / 焦点落到自家窗口 -> 选区会话失效。
        assert_eq!(
            selection_anchor_from(sess, t0 + Duration::from_secs(5), 200, false, Some((100, 640, 420, t0))),
            None
        );
        assert_eq!(
            selection_anchor_from(sess, t0 + Duration::from_secs(5), 100, true, Some((100, 640, 420, t0))),
            None
        );
        // 选区之后又点过别处（新点击时刻或新落点）-> 选区已消失，HUD 应收起。
        assert_eq!(
            selection_anchor_from(
                sess,
                t0 + Duration::from_secs(5),
                100,
                false,
                Some((100, 640, 420, t0 + Duration::from_secs(1)))
            ),
            None
        );
        assert_eq!(
            selection_anchor_from(
                sess,
                t0 + Duration::from_secs(5),
                100,
                false,
                Some((100, 900, 700, t0))
            ),
            None
        );
        assert_eq!(
            selection_anchor_from(sess, t0 + Duration::from_secs(5), 100, false, None),
            None
        );
        // 闲置超过上限 -> 隐藏。
        assert_eq!(
            selection_anchor_from(
                sess,
                t0 + SELECTION_HUD_IDLE + Duration::from_secs(1),
                100,
                false,
                Some((100, 640, 420, t0))
            ),
            None
        );
        // 从未建立选区会话 -> None。
        assert_eq!(
            selection_anchor_from(None, t0, 100, false, Some((100, 640, 420, t0))),
            None
        );
    }

    /// 回归：文件筛选下鼠标切到另一条 Files 条目时，不能把上一条目的 file_paths
    /// 套到新条目上（否则 worker 一直重载旧文件，预览像卡在上一条反复刷新）。
    #[test]
    fn files_preview_switch_resets_paths_but_same_item_reload_keeps_file() {
        let (dir, deps, mut state, (_evt_rx, _hotkey_rx, prx)) =
            paging_fixture("preview-switch", 2000, 0);
        let a_path = r"C:\old\item_a.pdf".to_string();
        let b_paths = vec![
            r"C:\new\b1.docx".to_string(),
            r"C:\new\b2.png".to_string(),
        ];
        let a = match deps
            .store
            .insert(NewEntry::from_files(vec![a_path.clone()]))
            .unwrap()
        {
            InsertOutcome::Inserted(id) | InsertOutcome::Bumped(id) => id,
        };
        let b = match deps
            .store
            .insert(NewEntry::from_files(b_paths.clone()))
            .unwrap()
        {
            InsertOutcome::Inserted(id) | InsertOutcome::Bumped(id) => id,
        };
        state.filter = Some(EntryKind::Files);
        refresh(&mut state, &deps, true);
        state.visible = true;
        assert_eq!(state.items.len(), 2);
        let pos_a = state.items.iter().position(|it| it.meta.id == a).unwrap();
        let pos_b = state.items.iter().position(|it| it.meta.id == b).unwrap();

        // 打开 A：首次请求不带旧路径，由 worker 解析 A 自己的文件。
        select_single(&mut state, pos_a);
        state.preview_open = true;
        state.preview = Some(preview_placeholder(
            &state.items[pos_a].meta,
            &state.thumb_cache,
        ));
        state.preview_item_id = Some(a);
        reload_preview_if_open(&mut state, &deps);
        let req_a = prx.try_recv().expect("打开 A 应发起预览请求");
        assert_eq!(req_a.meta.id, a);
        assert!(req_a.file_paths.is_empty());

        // 模拟 A 的 PreviewReady 已落地：当前预览是 A，且带 A 的路径。
        state.preview = Some(PreviewData {
            info: "PDF · item_a.pdf".into(),
            file_paths: vec![a_path.clone()],
            file_idx: 0,
            ..preview_placeholder(&state.items[pos_a].meta, &state.thumb_cache)
        });
        state.preview_item_id = Some(a);
        while prx.try_recv().is_ok() {}

        // 鼠标点选另一条 Files B（handle_row_click 的核心链路：select_single + reload）。
        select_single(&mut state, pos_b);
        reload_preview_if_open(&mut state, &deps);
        let req_b = prx.try_recv().expect("切到 B 应发起新的预览请求");
        assert_eq!(req_b.meta.id, b, "请求必须是新选中的 B");
        assert_eq!(req_b.file_idx, 0);
        assert!(
            req_b.file_paths.is_empty(),
            "切到另一条目绝不能沿用 A 的 file_paths，否则会一直重载旧文件"
        );
        assert_eq!(state.preview_item_id, Some(b));

        // 同一条目重载（OCR 完成等）：仍保留当前文件下标和路径。
        state.preview = Some(PreviewData {
            info: "文件 · 2 项 · 2/2".into(),
            file_paths: b_paths.clone(),
            file_idx: 1,
            ..preview_placeholder(&state.items[pos_b].meta, &state.thumb_cache)
        });
        state.preview_item_id = Some(b);
        reload_preview_if_open(&mut state, &deps);
        let req_b2 = prx.try_recv().expect("同条目重载应发起请求");
        assert_eq!(req_b2.meta.id, b);
        assert_eq!(req_b2.file_idx, 1);
        assert_eq!(req_b2.file_paths, b_paths, "同一条目保留当前文件");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 把三种模式的托盘图标落盘，供人眼核对配色/字母（GUI 快照需要真实窗口站，
    /// 工具宿主里跑不了；这条走纯计算路径，无 GUI 依赖）。
    ///
    /// `cargo test -p clipx-app dump_tray_icons -- --ignored --nocapture`
    /// 产物：`target/tray-icon-{off,fifo,lifo}.png`（路径取 CARGO_MANIFEST_DIR，
    /// 与测试运行时的工作目录无关）。
    #[test]
    #[ignore = "手动跑：把三种模式图标落盘核对"]
    fn dump_tray_icons() {
        // CARGO_MANIFEST_DIR = crates/clipx-app，上跳两级即 workspace 根。
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace 根");
        let out_dir = root.join("target");
        let bytes = include_bytes!("../assets/tray.png");
        for (mode, name) in [("Off", "off"), ("Fifo", "fifo"), ("Lifo", "lifo")] {
            let img = image::load_from_memory(bytes).unwrap().to_rgba8();
            let rgba = colorize_tray(img, mode);
            let path = out_dir.join(format!("tray-icon-{name}.png"));
            rgba.save(&path).unwrap();
            println!("wrote {}", path.display());
        }
    }

    #[test]
    fn space_image_preview_carries_qr_result() {
        let bytes: &[u8] = include_bytes!("../../clipx-ocr/src/test_data/qr_url.png");
        let path = std::env::temp_dir().join(format!(
            "clipx-qr-test-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, bytes).unwrap();
        let path_str = path.to_string_lossy().to_string();
        let preview = load_space_file_preview(&path_str, 600);
        let _ = std::fs::remove_file(&path);
        assert!(preview.image.width() > 0, "图片应正常解码");
        assert_eq!(preview.qr.len(), 1, "空格预览应携带二维码识别结果");
        assert_eq!(preview.qr[0].text, "https://example.com/clipx?q=1");
        assert!(preview.text.is_empty(), "纯二维码图片不应被当成富文档文本");
    }

    #[test]
    fn float_ball_refreshes_on_hook_hotkeys_and_double_click() {
        use crate::float_ball::BallMotion;
        use crate::keyboard_hook::KeyEvt;
        // 钩子路径发的是 Key(..)，必须触发悬浮球重发帧，否则快捷键切模式后球不同步。
        for evt in [
            AppEvt::Key(KeyEvt::BatchHotkey),
            AppEvt::Key(KeyEvt::WinV),
            AppEvt::Key(KeyEvt::Toggle),
            AppEvt::FloatBallDoubleClick,
        ] {
            assert!(ball_event_relevant(&evt));
        }
        assert_eq!(
            ball_motion_of(&AppEvt::FloatBallDoubleClick),
            BallMotion::Paste
        );
    }
}
 
