//! 统一配置窗的设置组注册表（全即时语义的数据层）。
//!
//! - 6 组：剪贴板 / 记录与检索 / 常规 / 文件夹跳转 / 高级 / 关于（旧设置窗已删，
//!   唯一配置面；左侧导航序号见单测锁定）。
//! - 每行即时生效：toggle/choice/action/slider 点了就落盘；text 每键尝试解析
//!   （合法即落盘，非法静默忽略、框里保留原文——与旧保存校验同口径，见 `CfgText` 表）。
//! - 开关在插件详情与本组双入口的（qf/fj/inline/ocr），走同一条 instant 路径，
//!   语义天然一致（旧草稿/即时双语义随旧窗删除而消失）。
//! - 全部能力已收敛到本窗：排除应用名单+进程拾取、穿透规则列表（含规则录制槽 100）、
//!   自定义对话框列表+删除、老版迁移卡片、短语编辑器（专用块）。
//! - 录制后端复用 `WinState`（无头调用，见 logic 注释）；更新状态读 `WinState`
//!   回投字段（同一份，不另建通道）。

use crate::settings::Settings;
use crate::settings_win::WinState;

/// 迁移清单（旧设置窗已删，此处清零锁死；单测数长度防回潮）。
#[allow(dead_code)]
pub const DEFERRED: &[&str] = &[];

/// 通用配置行（GPUI 设置窗按 kind 分支渲染）。
pub struct CfgRow {
    pub label: &'static str,
    pub help: &'static str,
    /// 详情页内的子分组标题（同一标题的连续行收进同一张卡片；空串表示沿用上一组）。
    pub group: &'static str,
    pub kind: CfgKind,
}

#[derive(Debug)]
pub enum CfgKind {
    Toggle { key: &'static str, on: bool },
    Text { key: &'static str, value: String, width: i32 },
    /// 下拉选择：`value` 是原始配置值，`label` 是当前值展示文案，`options` 是全部候选 (值, 文案)。
    /// 点开必须能看清所有候选（旧版点击循环切换不知道下一档是什么，已废弃）。
    Choice {
        key: &'static str,
        value: String,
        label: String,
        options: Vec<(String, String)>,
    },
    Action {
        key: &'static str,
        label: String,
        danger: bool,
        enabled: bool,
    },
    Info { text: String, warn: bool },
    /// 快捷键录制槽（slot 沿用 settings_win::SLOT_*，后端同一套）。
    Record { slot: i32, label: String, recording: bool },
    Slider { key: &'static str, value: f32 },
    /// 更新下载进度条（busy 时才出现；value<0 走不确定态，口径与旧窗一致）。
    Progress { value: f32 },
}

/// 导航分组（左栏三个 UiSection 的顺序；vec 顺序即全序号顺序）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavGroup {
    Settings,
    Plugins,
    Other,
}

pub struct SectionInfo {
    /// 组 id（导航/快照测试用；生产渲染只用 name/note/rows）。
    #[allow(dead_code)]
    pub id: &'static str,
    pub name: &'static str,
    /// 详情头注（右侧用，可长）。
    pub note: &'static str,
    /// 所属导航分组。
    pub group: NavGroup,
    /// 左侧圆点（插件行：ok/off/warn；设置组：""=不画）。
    pub dot: &'static str,
    /// 名下关联拓展包（PackDownload id；详情「关联拓展包」区渲染）。
    pub pack: Option<&'static str>,
    pub rows: Vec<CfgRow>,
    /// 短语编辑器专用块（仅 search 组；列表类通用行装不下选中+双字段）。
    pub phrases: bool,
}

/// 全部导航项（顺序即左栏顺序：设置 4 + 插件 5 + 其他 1）。
/// 增删改行同步改快照单测（顺序/分组/认领三锁）。
/// 全部导航项（顺序即左栏顺序：设置 4 + 插件 5 + 其他 1；分组只是展示切分）。
/// 增删改行同步改快照单测（顺序/分组/认领三锁）。
pub fn sections(
    s: &Settings,
    win: &WinState,
    settings_path: &std::path::Path,
    clear_armed: bool,
    vault_status: &str,
    vault_busy: bool,
    vault_msg: &str,
) -> Vec<SectionInfo> {
    let mut secs = vec![
        regular_section(s, clear_armed),
        clipboard_section(s, win),
        search_section(s),
        advanced_section(s, win),
        fj_plugin(s, win),
        qf_plugin(s),
        inline_plugin(s),
        vault_plugin(s, win, settings_path, vault_status, vault_busy, vault_msg),
        ocr_plugin(s, win, settings_path),
        shell_preview_plugin(s),
        space_preview_plugin(s),
        mcp_plugin(s),
        about_section(s, win, settings_path),
    ];
    #[cfg(target_os = "macos")]
    adapt_sections_mac(&mut secs);
    localize_sections(&mut secs);
    secs
}

/// macOS 设置树适配：去掉 Windows 专属开关，改用 mac 键名，标注仅 Windows 的插件。
#[cfg(target_os = "macos")]
fn adapt_sections_mac(secs: &mut [SectionInfo]) {
    for sec in secs.iter_mut() {
        sec.rows
            .retain(|r| !matches!(r.kind, CfgKind::Toggle { key: "winv" | "admin", .. }));
        for r in sec.rows.iter_mut() {
            if let CfgKind::Choice { key, options, .. } = &mut r.kind {
                match *key {
                    "panel" => {
                        for (_, l) in options.iter_mut() {
                            *l = match l.as_str() {
                                "Ctrl" => "Control".into(),
                                "Alt" => "Option".into(),
                                "Win" => "Cmd".into(),
                                _ => continue,
                            };
                        }
                    }
                    "paste" => {
                        r.help = "macOS 统一使用 Cmd+V 粘贴";
                        for (v, l) in options.iter_mut() {
                            *l = if v == "CtrlV" {
                                "Cmd+V".into()
                            } else {
                                "Shift+Insert（macOS 同 Cmd+V）".into()
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
        if matches!(sec.id, "shellpreview" | "spacepreview") {
            let group = sec.rows.first().map(|r| r.group).unwrap_or("");
            let mut note = info_warn("此插件仅支持 Windows 资源管理器，macOS 上开启不会生效。".to_string());
            note.group = group;
            sec.rows.insert(1.min(sec.rows.len()), note);
        }
    }
}

/// 按当前界面语言（`crate::i18n::current()`）就地翻译整棵设置树。
///
/// 所有 `&'static str` 字段走 `t`（简中原样返回、英文查表、繁中转换缓存）；
/// 动态 `String`（下拉当前文案 / 按钮 / 提示条 / 录制占位）走 `tf`。
/// 下拉当前文案从翻译后的候选表反查，保证「当前值文案 == 对应候选项」单测恒成立。
fn localize_sections(secs: &mut [SectionInfo]) {
    use crate::i18n::{t, tf};
    for sec in secs.iter_mut() {
        sec.name = t(sec.name);
        sec.note = t(sec.note);
        for r in sec.rows.iter_mut() {
            r.label = t(r.label);
            r.help = t(r.help);
            r.group = t(r.group);
            match &mut r.kind {
                CfgKind::Choice {
                    value,
                    label,
                    options,
                    ..
                } => {
                    for (_, l) in options.iter_mut() {
                        *l = tf(l);
                    }
                    if let Some((_, l)) = options.iter().find(|(v, _)| v == value) {
                        *label = l.clone();
                    } else {
                        *label = tf(label);
                    }
                }
                CfgKind::Action { label, .. } => *label = tf(label),
                CfgKind::Info { text, .. } => *text = tf(text),
                CfgKind::Record { label, .. } => *label = tf(label),
                CfgKind::Toggle { .. }
                | CfgKind::Text { .. }
                | CfgKind::Slider { .. }
                | CfgKind::Progress { .. } => {}
            }
        }
    }
}

/// 给一组连续行打上子分组标题（渲染为小标题 + 卡片；同组行连续）。
fn with_group(group: &'static str, mut rows: Vec<CfgRow>) -> Vec<CfgRow> {
    for r in &mut rows {
        r.group = group;
    }
    rows
}

fn tg(label: &'static str, help: &'static str, key: &'static str, on: bool) -> CfgRow {
    CfgRow {
        label,
        help,
        group: "",
        kind: CfgKind::Toggle { key, on },
    }
}

fn tx(
    label: &'static str,
    help: &'static str,
    key: &'static str,
    value: String,
    width: i32,
) -> CfgRow {
    CfgRow {
        label,
        help,
        group: "",
        kind: CfgKind::Text { key, value, width },
    }
}

/// 下拉选择行：`value` 当前原始值，`options` 为全部候选 (值, 展示文案)；当前文案由候选表反查。
fn ch(
    label: &'static str,
    help: &'static str,
    key: &'static str,
    value: &str,
    options: &[(&str, &str)],
) -> CfgRow {
    let opts: Vec<(String, String)> = options
        .iter()
        .map(|(v, l)| (v.to_string(), l.to_string()))
        .collect();
    let label_text = opts
        .iter()
        .find(|(v, _)| v == value)
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| value.to_string());
    CfgRow {
        label,
        help,
        group: "",
        kind: CfgKind::Choice {
            key,
            value: value.to_string(),
            label: label_text,
            options: opts,
        },
    }
}

fn act(label: &'static str, help: &'static str, key: &'static str, btn: String) -> CfgRow {
    act_en(label, help, key, btn, true)
}

/// 忙时禁用版动作行（vault 后台操作跑完前按钮置灰，防"点了没反应"式连点）。
fn act_en(
    label: &'static str,
    help: &'static str,
    key: &'static str,
    btn: String,
    enabled: bool,
) -> CfgRow {
    CfgRow {
        label,
        help,
        group: "",
        kind: CfgKind::Action {
            key,
            label: btn,
            danger: false,
            enabled,
        },
    }
}

fn info(text: String) -> CfgRow {
    CfgRow {
        label: "",
        help: "",
        group: "",
        kind: CfgKind::Info { text, warn: false },
    }
}

fn info_warn(text: String) -> CfgRow {
    CfgRow {
        label: "",
        help: "",
        group: "",
        kind: CfgKind::Info {
            text,
            warn: true,
        },
    }
}

fn rec(label: &'static str, slot: i32, s: &Settings, win: &WinState) -> CfgRow {
    let label_text = match slot {
        crate::settings_win::SLOT_MAIN => s.hotkey.display(),
        crate::settings_win::SLOT_BATCH => s.batch_hotkey.display(),
        crate::settings_win::SLOT_FJ => s.filejump_hotkey.display(),
        crate::settings_win::SLOT_VAULT => s.vault_hotkey.display(),
        crate::settings_win::SLOT_PGUP => s.page_up.display(),
        crate::settings_win::SLOT_PGDN => s.page_down.display(),
        crate::settings_win::SLOT_RULE => "录制组合键…".to_string(),
        _ => String::new(),
    };
    CfgRow {
        label,
        help: "",
        group: "",
        kind: CfgKind::Record {
            slot,
            label: label_text,
            recording: win.recording() == slot,
        },
    }
}

const O_THEME: &[(&str, &str)] = &[("System", "跟随系统"), ("Dark", "暗色"), ("Light", "亮色")];
const O_PANEL: &[(&str, &str)] = &[("Ctrl", "Ctrl"), ("Alt", "Alt"), ("Win", "Win"), ("CapsLock", "CapsLock")];
const O_POS: &[(&str, &str)] = &[("Caret", "光标处"), ("Mouse", "鼠标处")];
const O_HIDE: &[(&str, &str)] = &[("true", "任意点击隐藏"), ("false", "仅切换应用隐藏")];
const O_PASTE: &[(&str, &str)] = &[("CtrlV", "Ctrl+V"), ("ShiftInsert", "Shift+Insert")];
const O_BALLSIZE: &[(&str, &str)] = &[("Small", "小"), ("Medium", "标准"), ("Large", "大")];
const O_FOLLOW: &[(&str, &str)] = &[("Dialog", "跟随对话框"), ("Mouse", "跟随鼠标")];
const O_QF_OPEN: &[(&str, &str)] = &[("Explorer", "从资源管理器打开"), ("DirectOpen", "直接打开")];
const O_QF_FOLLOW: &[(&str, &str)] = &[("Mouse", "跟随鼠标"), ("Explorer", "跟随资源管理器")];
const O_ENGINE: &[(&str, &str)] = &[("Everything", "Everything"), ("FindX", "FindX")];

fn clipboard_section(s: &Settings, win: &WinState) -> SectionInfo {
    let mut rows: Vec<CfgRow> = Vec::new();
    rows.extend(with_group(
        "采集与呼出",
        vec![
            info("主面板：Ctrl+` 呼出 · ↑↓ 选择 · Enter 粘贴 · Space 预览 / 检索态分词 · Del 删除 · Ctrl+P 置顶 · Tab 切换模式。托盘图标左键单击 = 显示 / 隐藏。".to_string()),
            tg("剪贴板历史采集", "关则停新入库（托盘暂停/继续同效）", "capture", !crate::policy::is_capture_paused()),
            rec("呼出快捷键", crate::settings_win::SLOT_MAIN, s, win),
            rec("批量模式切换", crate::settings_win::SLOT_BATCH, s, win),
            rec("向上翻页", crate::settings_win::SLOT_PGUP, s, win),
            rec("向下翻页", crate::settings_win::SLOT_PGDN, s, win),
            ch("面板主键", "数字快贴 / 短语过滤", "panel", &s.panel_key, O_PANEL),
            tx("每次翻页条数", "1 ~ 50", "pageitems", s.popup_page_items.to_string(), 140),
        ],
    ));
    rows.extend(with_group(
        "外观",
        vec![
            info("面板右上角「外观」可当场改主题、窗口材质、布局、密度、主题色，并拖动即时预览透明度；这里只放尺寸与持久项，避免同一件事两套入口各改各的。".to_string()),
            ch("外观主题", "", "theme", &s.theme, O_THEME),
            CfgRow {
                label: "不透明度",
                help: "",
                group: "",
                kind: CfgKind::Slider {
                    key: "opacity",
                    value: s.popup_opacity as f32,
                },
            },
            tx("面板宽度", "280 ~ 1200", "width", num_f(s.popup_width), 140),
            tx("面板最大高度", "200 ~ 900", "maxheight", num_f(s.popup_max_height), 140),
            tx("预览行数", "1 ~ 10", "preview", s.preview_max_lines.to_string(), 140),
            ch("弹出位置", "", "pos", &s.popup_position, O_POS),
        ],
    ));
    rows.extend(with_group(
        "粘贴行为",
        vec![
            ch(
                "点击外部隐藏",
                "",
                "hide",
                if s.hide_on_click_outside { "true" } else { "false" },
                O_HIDE,
            ),
            ch("粘贴模式", "终端目标自动改用 Shift+Insert", "paste", &s.paste_mode, O_PASTE),
            tg("双击才粘贴", "开 = 单击仅选中", "dblclick", s.paste_double_click),
            tx(
                "双击间隔阈值",
                "毫秒（150 ~ 1000）；列表与悬浮球判定双击的最大间隔",
                "dblms",
                s.double_click_ms.to_string(),
                140,
            ),
            tg("粘贴后置顶", "开 = 贴过的条目排到最上（对齐老版）", "touch", s.paste_touch_top),
            tg("模拟粘贴", "写回后向目标窗发送粘贴键", "simulate", s.paste_simulate),
            tg("粘贴到文件", "桌面/资源管理器无输入框时，文本图片落成时间戳文件再粘", "filepaste", s.paste_to_file_enabled),
            tg("替换系统 Win+V", "", "winv", s.replace_win_v),
        ],
    ));
    rows.extend(with_group(
        "批量队列",
        vec![
            tg("文本批量合并粘贴", "相邻纯文本合一段；关则逐条", "merge", s.batch_merge_text),
            tg("队列贴完后回普通模式", "", "autooff", s.batch_auto_off_when_empty),
            tg(
                "队列状态浮窗",
                "FIFO/LIFO 时在插入点旁显示剩余条数与下一条（与行内补全互斥）",
                "qhud",
                s.queue_hud_enabled,
            ),
            tg(
                "浮窗跟随平滑动画",
                "插入点/选区变化时行内补全与队列浮窗平滑滑动；关则直接跳位",
                "followanim",
                s.follow_anim_enabled,
            ),
        ],
    ));
    SectionInfo {
        id: "clipboard",
        name: "剪贴板",
        note: "呼出、外观与粘贴行为。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Settings,
        dot: "",
    }
}

fn search_section(s: &Settings) -> SectionInfo {
    let mut rows: Vec<CfgRow> = Vec::new();
    rows.extend(with_group(
        "记录容量与保留",
        vec![
            tx("最大记录数", "10 ~ 100000", "max_items", s.max_items.to_string(), 140),
            tx("最大图片条数", "0 = 不限制，上限 5000", "max_images", s.max_image_items.to_string(), 140),
            tx("单图体积上限", "字节", "imgbytes", s.max_image_bytes.to_string(), 160),
            tx("历史保留天数", "0 = 不限制；超期条目下次启动清理", "retention", s.retention_days.to_string(), 140),
        ],
    ));
    rows.extend(with_group(
        "不记录过滤",
        vec![
            tx("不记录标题含", "空格/逗号分隔多词；命中即整条丢弃", "ignoretitle", s.ignore_title_keywords.join(" "), 200),
            tx("不记录内容含", "仅文本；空格/逗号分隔多词", "ignorecontent", s.ignore_content_keywords.join(" "), 200),
        ],
    ));
    rows.extend(with_group(
        "搜索",
        vec![tg("全文深搜", "开则扫正文与 OCR", "deep", s.deep_search)],
    ));
    SectionInfo {
        id: "search",
        name: "记录与检索",
        note: "存多少、怎么找、快捷短语。",
        pack: None,
        rows,
        phrases: true,
        group: NavGroup::Settings,
        dot: "",
    }
}

fn regular_section(s: &Settings, clear_armed: bool) -> SectionInfo {
    let mut startup = vec![
        tg("开机自启动", "", "startup", s.run_at_startup),
        tg("显示悬浮球", "桌面常驻队列环，可拖到任意位置，点一下呼出剪贴板", "floatball", s.floating_ball_enabled),
        ch(
            "悬浮环尺寸",
            "小 / 标准 / 大，对应设计 42 / 64 / 96 基准",
            "ballsize",
            crate::float_ball::BallSize::from_setting(&s.floating_ball_size).key(),
            O_BALLSIZE,
        ),
        tg(
            "环心显示内容预览",
            "开 = 环心展示图片缩略图、文本摘要、域名、色块等内容预览；关（默认）只展示粘贴类型（图片/文本/代码/链接/颜色/文件扩展名）",
            "ballpreview",
            s.floating_ball_show_preview,
        ),
        tg(
            "强制自绘通知",
            "忽略系统通知，始终用应用内提示条（右下角、跟随所在屏）",
            "force_app",
            !s.system_notify,
        ),
        tg("以管理员身份启动", "每次启动弹 UAC", "admin", s.run_as_admin),
    ];
    // macOS 菜单栏图标显隐（Windows 托盘不提供此开关）。
    #[cfg(target_os = "macos")]
    startup.insert(
        1,
        tg(
            "显示菜单栏图标",
            "关闭后图标隐藏，用热键呼出剪贴板，设置在窗口右上「更多」菜单里",
            "menubar",
            s.show_menubar_icon,
        ),
    );
    let mut rows: Vec<CfgRow> = Vec::new();
    rows.extend(with_group(
        "界面",
        vec![ch(
            "界面语言",
            "立即生效，也决定新手引导与托盘菜单的语言",
            "language",
            &s.language,
            crate::i18n::LANG_OPTIONS,
        )],
    ));
    rows.extend(with_group("启动与悬浮球", startup));
    rows.extend(with_group(
        "数据与维护",
        vec![
            info("导出文件是历史库的完整副本，可在另一台机器上用「导入历史」合并回来（按内容去重）。".to_string()),
            act("导出历史", "", "export", "导出历史…".to_string()),
            act("导入历史", "", "import", "导入历史…".to_string()),
            act("数据目录", "", "opendata", "打开数据目录".to_string()),
            tg("退出时清空历史", "仅清历史，短语保留", "clearexit", s.clear_history_on_exit),
        ],
    ));
    rows.extend(with_group(
        "危险操作",
        vec![
            info("下面的操作不可撤销。清空只影响历史记录，快捷短语会保留。只清未固定的那一项在面板「更多」菜单里（同一个动作只留一处入口）。".to_string()),
            CfgRow {
                label: "历史记录",
                help: "两段确认，防误触",
                group: "",
                kind: CfgKind::Action {
                    key: "clear",
                    label: if clear_armed {
                        "再次点击确认清空".to_string()
                    } else {
                        "清空历史".to_string()
                    },
                    danger: clear_armed,
                    enabled: true,
                },
            },
        ],
    ));
    SectionInfo {
        id: "regular",
        name: "常规",
        note: "启动、数据维护、危险操作。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Settings,
        dot: "",
    }
}

fn fj_plugin(s: &Settings, win: &WinState) -> SectionInfo {
    let mut rows: Vec<CfgRow> = Vec::new();
    let mut base = vec![
        tg("启用跳转", "关则不检测对话框", "fj", s.filejump_enabled),
        rec("跳转快捷键", crate::settings_win::SLOT_FJ, s, win),
        tx("列表延时", "0~10000 ms，延时内再按直跳预选项", "delay", s.filejump_show_delay_ms.to_string(), 140),
        tg("对话框打开时自动弹出", "", "autopopup", s.filejump_auto_popup),
        tg("自动跳转到最佳路径", "直跳首条，同框只跳一次", "autojump", s.filejump_auto_jump),
        tg("切回时自动同步路径", "", "autosync", s.filejump_auto_sync),
    ];
    if !s.filejump_auto_popup {
        base.push(ch(
            "跳转列表跟随",
            "",
            "follow",
            &s.filejump_follow_mode,
            O_FOLLOW,
        ));
    }
    rows.extend(with_group("基础", base));
    rows.extend(with_group(
        "跳转与搜索",
        vec![
            tg("Shell 注入跳转", "关则只模拟地址栏；WPS 恒不注入", "inject", s.filejump_shell_inject),
            tg("全盘搜索补充", "当前目录优先，再补全盘命中", "evsearch", s.filejump_everything_search),
            ch(
                "全盘搜索索引",
                "都没运行则用内置目录递归（深度 3）",
                "engine",
                &s.filejump_search_engine,
                O_ENGINE,
            ),
            CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: crate::settings_win::engine_status(&s.filejump_search_engine),
                    warn: false,
                },
            },
        ],
    ));
    rows.extend(with_group(
        "常用路径",
        vec![
            tx("常用路径最大数量", "1 ~ 10", "recentmax", s.filejump_recent_max.to_string(), 140),
            tx("自动加入常用阈值", "确认 N 次后入库", "addmin", s.filejump_auto_add_min.to_string(), 140),
        ],
    ));
    rows.extend(with_group(
        "自定义对话框",
        vec![
            info("内置识别不到的「打开 / 保存」窗口，按类名 + 进程名匹配。点「探测文件对话框」抓当前前台窗口，再把结果填进来。".to_string()),
            act("探测文件对话框", "", "probe", "探测文件对话框".to_string()),
            act("导入合并", "", "custom-import", "导入（合并）".to_string()),
            act("导出全部", "", "custom-export", "导出全部".to_string()),
            tx(
                "导入文件路径",
                "",
                "custom-path",
                win.custom_import_path().to_string(),
                200,
            ),
            info(format!("存储文件：{}", win.custom_store_path().display())),
            CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: "窗口列表（删完即时生效）：".to_string(),
                    warn: false,
                },
            },
        ],
    ));
    SectionInfo {
        id: "filejump",
        name: "文件夹跳转",
        note: "打开/保存框直跳目录；全部选项都在这里。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Plugins,
        dot: if s.filejump_enabled { "ok" } else { "off" },
    }
}

fn qf_plugin(s: &Settings) -> SectionInfo {
    let rows = with_group(
        "快速查找",
        vec![
            tg("启用快速查找", "关则资源管理器内打字无反应", "qf", s.explorer_everything_quickfind_enabled),
            ch("弹窗跟随", "", "qffollow", &s.explorer_quickfind_follow_mode, O_QF_FOLLOW),
            ch("选中操作", "", "qfopen", &s.explorer_quickfind_open_mode, O_QF_OPEN),
            tx("筛选最大条数", "1 ~ 2000", "qfmax", s.explorer_everything_quickfind_max_results.to_string(), 140),
        ],
    );
    SectionInfo {
        id: "qf",
        name: "资源管理器快速查找",
        note: "资源管理器内键入即搜（Everything / FindX）。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Plugins,
        dot: if s.explorer_everything_quickfind_enabled { "ok" } else { "off" },
    }
}

fn inline_plugin(s: &Settings) -> SectionInfo {
    let rows = with_group(
        "行内补全",
        vec![
            tg("启用行内补全", "收藏优先，其次常用；默认关", "inline", s.inline_enabled),
            tx("触发长度", "2 ~ 8 个字符", "inlinemin", s.inline_min_len.to_string(), 140),
            tx("候选条数", "1 ~ 20（超过 8 条开窗滚动）", "inlinemax", s.inline_max_items.to_string(), 140),
            ch(
                "匹配方式",
                "智能=前缀优先+拼音辅助；仅前缀=更少打扰；包含=更积极",
                "inlinemode",
                &s.inline_match_mode,
                &[("smart", "智能"), ("prefix", "仅原文前缀"), ("contains", "包含")],
            ),
            tg("终端里也启用", "默认开；TUI 全屏程序里捣乱就关", "inlineterm", s.inline_in_terminal),
            tx(
                "排除应用",
                "逗号或空格分隔，命中进程名时不弹出（如 WeChat, code）",
                "inlinelist",
                s.inline_blacklist.join(", "),
                260,
            ),
            CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: "排查：Data/inline_focus.log 记录守卫原因/锚点耗时/接受结果（需 CLIPX_DEBUG=1，不含键入原文）。".into(),
                    warn: false,
                },
            },
        ],
    );
    SectionInfo {
        id: "inline",
        name: "行内补全",
        note: "默认关；任意应用打字时跟随补全，前缀优先，拼音/子串命中只显示计数入口。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Plugins,
        dot: if s.inline_enabled { "ok" } else { "off" },
    }
}

fn ocr_plugin(s: &Settings, win: &WinState, settings_path: &std::path::Path) -> SectionInfo {
    // 候选随构建能力收敛（未编入 ocr-rapid 时不给一个切了必回退的「高精度拓展包」）。
    let ocr_opts: Vec<(&str, &str)> = crate::settings::ocr_engine_options()
        .iter()
        .map(|k| match *k {
            "media" => ("media", "系统引擎"),
            "rapid" => ("rapid", "高精度拓展包"),
            _ => ("auto", "自动"),
        })
        .collect();
    let mut rows = vec![
        tg("图片文字识别", "关后停新图 OCR，旧结果保留", "ocr", s.image_ocr_enabled),
        ch(
            "OCR 引擎",
            "自动=有精度引擎用精度引擎；切换需重启",
            "ocrengine",
            &s.ocr_engine,
            &ocr_opts,
        ),
    ];
    #[cfg(feature = "ocr-rapid")]
    let models_ready = clipx_ocr::rapid::models_ready(&crate::ocr_pack::models_dir(settings_path));
    #[cfg(not(feature = "ocr-rapid"))]
    let models_ready = {
        let _ = settings_path;
        false
    };
    let need_restart = models_ready && !win.ocr_models_ready_at_boot();
    if let Some((text, warn)) = crate::ux_status::ocr_pack_status_line(
        cfg!(feature = "ocr-rapid"),
        models_ready,
        need_restart,
        win.ocr_last_error(),
    ) {
        rows.push(CfgRow {
            label: "",
            help: "",
            group: "",
            kind: CfgKind::Info { text, warn },
        });
    }
    SectionInfo {
        id: "ocr",
        name: "OCR 拓展",
        note: "截图图中文字可搜；精度引擎模型随标准构建，下载后需重启生效。",
        pack: Some("ocr-models"),
        rows: with_group("图片文字识别", rows),
        phrases: false,
        group: NavGroup::Plugins,
        dot: if s.image_ocr_enabled { "ok" } else { "off" },
    }
}

/// 资源管理器预览窗格插件（IPreviewHandler）：开关 + 当前状态与原预览器占用说明。
fn shell_preview_plugin(s: &Settings) -> SectionInfo {
    let st = crate::preview_plugins::status(s);
    let mut rows = vec![tg(
        "资源管理器预览窗格",
        "注册为当前用户的系统预览处理器：在资源管理器预览窗格中直接预览图片、文档与纯文本",
        "shellprev",
        st.handler_enabled,
    )];
    if st.handler_enabled {
        if !st.handler_dll {
            rows.push(CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: "缺少 clipx_preview_handler.dll，插件未生效；请重新安装完整版本。".into(),
                    warn: true,
                },
            });
        } else if !st.handler_registered {
            rows.push(CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: "尚未完成注册：请尝试关闭后重新开启此插件。".into(),
                    warn: true,
                },
            });
        } else {
            rows.push(info(format!(
                "已注册为当前用户预览处理器 · 支持 {} 种格式（图片 / 文档 / 文本代码）",
                crate::preview_plugins::SUPPORTED_EXTS.len()
            )));
        }
    } else {
        rows.push(info(
            "未启用。开启后 Clipx 将接管所支持格式的资源管理器预览窗格；关闭时自动恢复原预览器映射。"
                .into(),
        ));
    }
    if let Some(sum) = st.handler_summary {
        rows.push(info(sum));
    }
    let dot = if !st.handler_enabled {
        "off"
    } else if !st.handler_dll || !st.handler_registered {
        "warn"
    } else {
        "ok"
    };
    SectionInfo {
        id: "shellpreview",
        name: "预览窗格",
        note: "把 Clipx 的文档/图片预览能力注册为系统 IPreviewHandler，资源管理器预览窗格与预览按钮直接生效。",
        pack: None,
        rows: with_group("预览窗格", rows),
        phrases: false,
        group: NavGroup::Plugins,
        dot,
    }
}

/// 资源管理器空格快速预览插件：开关 + 冲突软件检测提醒。
fn space_preview_plugin(s: &Settings) -> SectionInfo {
    let st = crate::preview_plugins::status(s);
    let mut rows = vec![tg(
        "空格快速预览",
        "在资源管理器选中文件后按空格弹出预览浮窗；再按空格或 Esc 关闭，点击/切换窗口自动收起",
        "spaceprev",
        st.space_enabled,
    )];
    if st.space_enabled {
        if let Some(ref conflict) = st.space_active_conflict {
            rows.push(CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: format!(
                        "检测到冲突：{conflict}。空格键可能被双方同时响应，建议在对方设置中关闭空格预览或关闭本插件。"
                    ),
                    warn: true,
                },
            });
        } else if let Some(ref potential) = st.space_potential_conflict {
            rows.push(CfgRow {
                label: "",
                help: "",
                group: "",
                kind: CfgKind::Info {
                    text: format!(
                        "潜在冲突：{potential}。若两者同时响应空格，请在对方设置里关闭空格预览。"
                    ),
                    warn: false,
                },
            });
        } else {
            rows.push(info(
                "未检测到正在运行的空格预览冲突软件。".into(),
            ));
        }
        rows.push(info(
            "支持资源管理器文件列表：图片、PDF、Office/Markdown/文本代码等；预览同时沿用剪贴板外观主题。"
                .into(),
        ));
    } else {
        rows.push(info(
            "未启用。开启后在资源管理器文件列表选中任意支持格式的文件按空格即可弹出预览。".into(),
        ));
    }
    let dot = if !st.space_enabled {
        "off"
    } else if st.space_active_conflict.is_some() {
        "warn"
    } else {
        "ok"
    };
    SectionInfo {
        id: "spacepreview",
        name: "空格预览",
        note: "Quick Look 式资源管理器空格浮窗预览；可检测 PowerToys Peek / QuickLook / Seer 等空格预览冲突软件并提醒。",
        pack: None,
        rows: with_group("空格预览", rows),
        phrases: false,
        group: NavGroup::Plugins,
        dot,
    }
}

/// 密码库圆点：缺 bw/未知 → 待处理；已锁定 → 中性闲置；已解锁 → 正常。
/// 按展示文案前缀匹配（`vault_status_text` 的输出带 `· 服务器 · 账号` 后缀，空即未知）。
/// `pub(crate)`：密码库行已并入统一导航，plugin.rs 残留行复用同一份。
pub(crate) fn vault_dot(status: &str) -> &'static str {
    if status.is_empty() || status.starts_with("未检测") {
        "warn"
    } else if status.starts_with("已解锁") {
        "ok"
    } else if status.starts_with("已锁定") {
        "off"
    } else {
        "warn"
    }
}

/// 密码库组扁平序号（左栏顺序单测锁定；PackProgress tick 按需重推判断用，
/// 不为此全量重算 sections）。
pub const VAULT_SECTION_INDEX: usize = 7;

/// 密码库组的生效阶段：探活已回用它的值；`Unknown`（探活未回的开窗首帧）
/// 按 CLI 可用性回退 NoCli / Locked——首帧不空窗，探活秒级修正。
/// `pub(crate)`：logic 侧 `plugin_win_snapshot` 同口径取 nocli 门控。
pub(crate) fn vault_stage_effective(
    s: &Settings,
    win: &WinState,
    settings_path: &std::path::Path,
) -> crate::ux_status::VaultStage {
    match win.vault_stage() {
        crate::ux_status::VaultStage::Unknown => {
            if !crate::plugin::bw_cli_available(settings_path, &s.vault_exe) {
                crate::ux_status::VaultStage::NoCli
            } else {
                // 有 CLI 但登录与否未知：按 Locked 展示（主 CTA 解锁，
                // 探活马上修正成 LoggedOut；点早了弹窗会提示先登录）。
                crate::ux_status::VaultStage::Locked
            }
        }
        st => st,
    }
}

/// 进度条行（拓展包下载等；value<0 走不确定态，口径同更新区）。
fn progress_row(v: f32) -> CfgRow {
    CfgRow {
        label: "",
        help: "",
        group: "",
        kind: CfgKind::Progress { value: v },
    }
}

/// 忙时按钮文案（后台跑 bw 冷启动要数秒，防「点了没反应」式连点）。
fn busy_label(busy: bool, idle: &str) -> String {
    if busy {
        "执行中…".to_string()
    } else {
        idle.to_string()
    }
}

fn vault_plugin(
    s: &Settings,
    win: &WinState,
    settings_path: &std::path::Path,
    vault_status: &str,
    busy: bool,
    msg: &str,
) -> SectionInfo {
    // 行按就绪阶段门控（用户旅程：装 CLI → 登录 → 解锁 → 用）：
    // 每阶段只显示该阶段有意义的东西，主 CTA 永远在状态行下面。
    use crate::ux_status::VaultStage as VS;
    let mut rows: Vec<CfgRow> = with_group(
        "密码库",
        vec![tg(
            "启用密码库",
            "关则热键/钥匙按钮/`bw ` 搜索与后台探活全停",
            "vault",
            s.vault_enabled,
        )],
    );
    let mut play: Vec<CfgRow> = Vec::new();
    if !s.vault_enabled {
        play.push(info("已关闭：开启后此处按状态展示登录 / 解锁入口。".into()));
    } else {
        match vault_stage_effective(s, win, settings_path) {
            VS::NoCli => {
                play.push(info(
                    "未安装 Bitwarden CLI——下载后即可登录使用（官方 OSS 包，SHA256 校验）。".into(),
                ));
                let p = win.bw_dl_progress();
                if p >= 0.0 {
                    play.push(progress_row(p));
                    play.push(info(format!(
                        "正在下载… {}%",
                        (p.clamp(0.0, 1.0) * 100.0) as i32
                    )));
                } else {
                    play.push(progress_row(-1.0));
                    play.push(act_en(
                        "下载 Bitwarden CLI",
                        "约 40MB；进度见右下角提示条与本页，完成后自动启用",
                        "vault-dl-cli",
                        "下载".to_string(),
                        true,
                    ));
                }
                play.push(info(
                    "已自行安装？把 bw 所在目录加进 PATH，或展开高级配置填 CLI 路径。".into(),
                ));
            }
            VS::LoggedOut => {
                play.push(info(format!("当前：{vault_status}")));
                play.push(info(crate::i18n::t("下一步：点「登录」输入邮箱与主密码完成一次登录。").to_string()));
                play.push(act_en(
                    "登录",
                    "弹窗输入邮箱与主密码，支持二次验证码；自建服务器在弹窗里配",
                    "vault-login",
                    busy_label(busy, "登录"),
                    !busy,
                ));
            }
            VS::Locked => {
                play.push(info(format!("当前：{vault_status}")));
                play.push(info(crate::i18n::t("下一步：点「解锁」输入主密码（记住设备开着可用系统快捷解锁）。").to_string()));
                play.push(act_en(
                    "解锁",
                    concat!("弹窗输主密码；「记住此设备」开着可用 ", crate::hello::hello_name!()),
                    "vault-unlock",
                    busy_label(busy, "解锁"),
                    !busy,
                ));
                play.push(act_en(
                    "同步",
                    "手动拉取远端更新（登录成功会自动同步一次）",
                    "vault-sync",
                    busy_label(busy, "同步"),
                    !busy,
                ));
                play.push(act_en(
                    "登出",
                    "清除 bw 登录态与内存会话",
                    "vault-logout",
                    busy_label(busy, "登出"),
                    !busy,
                ));
            }
            VS::Unlocked => {
                play.push(info(format!("当前：{vault_status}")));
                play.push(info(crate::i18n::t("已解锁：在登录框按热键或贴框填充；离开电脑前可点「锁定」。").to_string()));
                play.push(act_en(
                    "锁定",
                    "丢弃内存会话并锁库（daemon 一并锁）",
                    "vault-lock",
                    busy_label(busy, "锁定"),
                    !busy,
                ));
                play.push(act_en(
                    "同步",
                    "手动拉取远端更新",
                    "vault-sync",
                    busy_label(busy, "同步"),
                    !busy,
                ));
                play.push(act_en(
                    "登出",
                    "清除 bw 登录态与内存会话",
                    "vault-logout",
                    busy_label(busy, "登出"),
                    !busy,
                ));
            }
            VS::Error => {
                play.push(info(format!("当前：{vault_status}")));
                play.push(info(crate::i18n::t(
                    "自动探活失败：请检查网络、服务器地址或 CLI 路径后重试；可先运行自检查看 CLI 版本、状态与 bw serve 健康。",
                ).to_string()));
                play.push(act_en(
                    "重试",
                    "重新探活密码库状态（不改登录态，不泄露任何秘密）",
                    "vault-retry",
                    busy_label(busy, "重试"),
                    !busy,
                ));
            }
            VS::Unknown => unreachable!("vault_stage_effective 已回退 Unknown"),
        }
        // 各阶段通用只读自检：CLI 版本 / 状态 / bw serve 健康 / 最近错误。
        play.push(act_en(
            "运行自检",
            "检查 CLI 版本、状态、bw serve 健康与最近错误（只读，不泄露任何密码/条目）",
            "vault-selfcheck",
            busy_label(busy, "运行自检"),
            !busy,
        ));
        // 常驻结果行：失败原文/成功播报，不只靠 4.5 秒 toast。
        if !msg.is_empty() {
            play.push(info(format!("上次操作：{msg}")));
        }
    }
    rows.extend(with_group("状态与操作", play));
    if s.vault_enabled {
        // 输入框辅助：**默认关闭**。行内探针在各类站点上误报、贴框错位偏多，
        // 与其半成品地打扰每一次输入，不如默认不介入，把力气放在主窗检索
        // （`Ctrl+Alt+L` / `bw ` 前缀）——那也是用户实际在用的那条路。
        // 想用行内填充的人在这里一次打开，两个开关形成明确的父子关系：
        // 父开关关着时，「贴框自动弹出」根本不出现（调了也没效果的开关不该出现）。
        let mut inline = vec![tg(
            "输入框内填充",
            "在任意应用的账号/密码框旁显示钥匙按钮，按需弹出匹配登录项；关闭时完全不介入输入框，只用主窗检索（Ctrl+Alt+L）",
            "vault-inline",
            s.vault_inline,
        )];
        if s.vault_inline {
            inline.push(tg(
                "贴框自动弹出",
                "焦点落在账号/密码框时自动贴框弹出候选；关则只留钥匙按钮手动入口",
                "fillauto",
                s.vault_fill_auto,
            ));
        }
        rows.extend(with_group("输入框辅助", inline));
    }
    if s.vault_enabled {
        // 高级配置（低频：服务器/账号/CLI 路径/热键/记住设备/逐字）默认折叠。
        let mut adv = vec![act(
            "高级配置",
            "服务器 / 账号邮箱 / CLI 路径 / 自动填充热键 / 记住设备 / 逐字模式",
            "vault-adv",
            if win.vault_adv_open() {
                "收起".to_string()
            } else {
                "展开".to_string()
            },
        )];
        if win.vault_adv_open() {
            adv.push(tx(
                "服务器地址",
                "空=官方；自建 Vaultwarden 填 URL（登录弹窗里也可改）",
                "vault-server",
                s.vault_server.clone(),
                240,
            ));
            adv.push(tx(
                "账号邮箱",
                "登录弹窗预填用；主密码永不保存",
                "vault-email",
                s.vault_email.clone(),
                200,
            ));
            adv.push(tx(
                "CLI 路径",
                "默认 bw（内建包就绪自动跟随）；改完即时重建会话",
                "vault-exe",
                s.vault_exe.clone(),
                240,
            ));
            adv.push(tg(
                "记住此设备",
                concat!("解锁成功后记会话（", crate::hello::hello_store!(), "）；之后解锁可走 ", crate::hello::hello_name!()),
                "hello",
                s.vault_hello_remember,
            ));
            adv.push(ch(
                "自动锁定",
                "空闲达到该时长或系统锁屏后自动锁定密码库并清空缓存/关闭填充窗；0=关闭",
                "vault-autolock",
                &s.vault_auto_lock_minutes.to_string(),
                &[
                    ("0", "关闭"),
                    ("5", "5 分钟"),
                    ("10", "10 分钟"),
                    ("15", "15 分钟"),
                    ("30", "30 分钟"),
                    ("60", "60 分钟"),
                ],
            ));
            adv.push(tg(
                "主窗检索",
                "`bw ` 前缀 + 非输入框热键的大窗快选；关掉后只走填充窗与行内",
                "vaultsearch",
                s.vault_search,
            ));
            adv.push(tx(
                "自定义匹配词",
                "空格分隔；命中标题/进程/条目/URI 即强匹配（中文名遇英文页时填一次）",
                "vault-matchwords",
                s.vault_match_words.clone(),
                240,
            ));
            adv.push(rec("自动填充热键", crate::settings_win::SLOT_VAULT, s, win));
            adv.push(tg(
                "逐字打出",
                "序列不用剪贴板（RDP/禁粘贴框开；TOTP 续拷仍走剪贴板）",
                "typemode",
                s.vault_type_mode,
            ));
            // 应用关联记忆（vault_assoc）：可查看、可清除（不展示任何秘密字段）。
            let assoc_info = if s.vault_assoc.is_empty() {
                crate::i18n::t("应用关联记忆：暂无（填充成功一次后自动记住应用→条目）").to_string()
            } else {
                let mut pairs: Vec<(&String, &String)> = s.vault_assoc.iter().collect();
                pairs.sort_by(|a, b| a.0.cmp(b.0));
                let total = pairs.len();
                let shown: Vec<String> = pairs
                    .iter()
                    .take(6)
                    .map(|(app, item)| format!("{app} → {item}"))
                    .collect();
                let more = if total > 6 {
                    format!(
                        " {}",
                        crate::i18n::tf("等 {n} 项").replace("{n}", &total.to_string())
                    )
                } else {
                    String::new()
                };
                crate::i18n::tf("应用关联记忆：{items}{more}")
                    .replace("{items}", &shown.join("；"))
                    .replace("{more}", &more)
            };
            adv.push(info(assoc_info));
            adv.push(act_en(
                "清除关联记忆",
                "清空已记住的应用→条目关系，下次填充会重新记录",
                "vault-clear-assoc",
                "清除".to_string(),
                !s.vault_assoc.is_empty(),
            ));
        }
        rows.extend(with_group("高级配置", adv));
    }
    SectionInfo {
        id: "vault",
        name: "密码库",
        note: "Bitwarden / Vaultwarden 只读填充；按当前状态展示入口（登录/解锁走独立弹窗，支持二次验证码）。",
        pack: Some("bw"),
        rows,
        phrases: false,
        group: NavGroup::Plugins,
        dot: if !s.vault_enabled {
            "off"
        } else {
            vault_dot(vault_status)
        },
    }
}

fn advanced_section(s: &Settings, win: &WinState) -> SectionInfo {
    let mut rows: Vec<CfgRow> = Vec::new();
    rows.extend(with_group(
        "按键穿透",
        vec![tg("按键穿透", "面板开时把键交给外部钩子", "pt", s.passthrough_enabled)],
    ));
    rows.extend(with_group(
        "穿透哪些修饰键",
        vec![
            tg("穿透 Caps", "", "mask-caps", s.passthrough_mask & crate::settings::MOD_CAPS != 0),
            tg("穿透 Shift", "", "mask-shift", s.passthrough_mask & crate::settings::MOD_SHIFT != 0),
            tg("穿透 Ctrl", "", "mask-ctrl", s.passthrough_mask & crate::settings::MOD_CONTROL != 0),
            tg("穿透 Alt", "", "mask-alt", s.passthrough_mask & crate::settings::MOD_ALT != 0),
            tg("穿透 Win", "", "mask-win", s.passthrough_mask & crate::settings::MOD_WIN != 0),
        ],
    ));
    rows.extend(with_group(
        "面板内按键与规则录制",
        vec![
            tg("保留面板导航键", "", "keepkeys", s.passthrough_keep_panel_keys),
            rec("穿透规则录制", crate::settings_win::SLOT_RULE, s, win),
        ],
    ));
    SectionInfo {
        id: "advanced",
        name: "高级",
        note: "按键穿透与掩码（含排除名单与规则列表）。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Settings,
        dot: "",
    }
}

fn mcp_plugin(s: &Settings) -> SectionInfo {
    let st = crate::mcp::status();
    let port = if st.running { st.port } else { s.mcp_port };
    let url = crate::mcp::http_url(port);
    let enabled = s.mcp_enabled;
    let mut rows: Vec<CfgRow> = Vec::new();

    let mut status_rows = vec![
        tg(
            "启用 MCP 服务",
            "开启本机只读 MCP HTTP 端点（Streamable HTTP + Bearer 令牌）；仅监听 127.0.0.1，不写剪贴板与数据库。",
            "mcp",
            enabled,
        ),
        tx(
            "监听端口",
            "1024–65535，默认 52888；保存后立即按新端口重启 HTTP 服务。",
            "mcpport",
            s.mcp_port.to_string(),
            96,
        ),
    ];
    if !enabled {
        status_rows.push(info(crate::i18n::fill(
            "当前未启用。开启后在本机 127.0.0.1:{port} 启动只读 MCP 端点（/mcp），自动生成访问令牌。",
            &[("{port}", &s.mcp_port.to_string())],
        )));
    } else if let Some(err) = st.error.as_deref() {
        status_rows.push(info_warn(crate::i18n::fill(
            "启动失败：{err}。HTTP 服务未运行；请检查端口是否被占用，或更换端口 / 点击下方「重启服务」。",
            &[("{err}", err)],
        )));
    } else if st.running {
        status_rows.push(info(crate::i18n::fill(
            "运行中 · {url} · 仅本机回环 · Bearer 令牌认证",
            &[("{url}", &url)],
        )));
        status_rows.push(info(crate::i18n::fill(
            "本进程 HTTP 服务统计：请求 {requests} 次 · 工具调用 {calls} 次 · 会话 {sessions} 个",
            &[
                ("{requests}", &st.requests.to_string()),
                ("{calls}", &st.tool_calls.to_string()),
                ("{sessions}", &st.sessions.to_string()),
            ],
        )));
    } else {
        status_rows.push(info_warn(crate::i18n::fill(
            "服务尚未运行：点击「重启服务」重试（端点 {url}）。",
            &[("{url}", &url)],
        )));
    }
    if enabled {
        status_rows.push(act(
            "重启服务",
            "立即重启 MCP HTTP 服务（不改变端口与令牌）。",
            "mcp-retry",
            "重启服务".to_string(),
        ));
    }
    status_rows.push(info(
        "安全说明：只监听 127.0.0.1，不对局域网开放；访问令牌自动生成并保存在本机设置中，仅在写入客户端配置或复制配置时出现，不在界面明文展示。".to_string(),
    ));
    rows.extend(with_group("服务状态", status_rows));

    rows.extend(with_group(
        "工具一览",
        vec![
            info("list_recent_clipboard — 最近条目（limit / kind / pinned_only / cursor）".to_string()),
            info("search_clipboard — 全文与 OCR 检索（query / kind / limit / pinned_only / source_app）".to_string()),
            info("get_clipboard_item — 条目详情：全文/富文本、文件列表、图片尺寸与 OCR 文本（id / max_chars）".to_string()),
            info("get_clipboard_stats — 总数、置顶数、各类型数量与来源数".to_string()),
            info("list_clipboard_sources — 历史中出现过的来源应用".to_string()),
            info(
                "全部工具只读：不修改剪贴板、不写入或删除历史；正文默认截断到 8000 字符（max_chars 可调，上限 50000），图片只返回尺寸/类型/字节数与 OCR 文本。".to_string(),
            ),
        ],
    ));

    if enabled {
        rows.extend(with_group(
            "一键添加",
            vec![
                info(
                    "已安装对应客户端时直接写入或合并配置（保留其他 MCP 服务）；配置目录不存在或现有 JSON 无法安全合并时，自动改为复制配置片段，不改动原文件。写入后请重启客户端。".to_string(),
                ),
                act(
                    "Claude Desktop",
                    "一键写入 claude_desktop_config.json：通过 stdio 启动 clipx.exe --mcp-stdio，无需令牌。",
                    "mcp-claude",
                    "写入配置".to_string(),
                ),
                act(
                    "Cursor",
                    "一键写入 ~/.cursor/mcp.json：Streamable HTTP + Authorization 请求头。",
                    "mcp-cursor",
                    "写入配置".to_string(),
                ),
                act(
                    "VS Code",
                    "一键写入当前用户 mcp.json（servers.clipx）：Streamable HTTP + Authorization 请求头。",
                    "mcp-vscode",
                    "写入配置".to_string(),
                ),
                act(
                    "Windsurf",
                    "一键写入 ~/.codeium/windsurf/mcp_config.json：serverUrl + Authorization 请求头。",
                    "mcp-windsurf",
                    "写入配置".to_string(),
                ),
                act(
                    "Claude Code",
                    "复制 claude mcp add 命令到剪贴板；粘贴到终端执行即可接入。",
                    "mcp-claude-code",
                    "复制命令".to_string(),
                ),
                act(
                    "复制 HTTP 配置",
                    "复制通用 Streamable HTTP JSON 配置（url + Authorization 请求头）。",
                    "mcp-copy-http",
                    "复制".to_string(),
                ),
                act(
                    "复制 stdio 配置",
                    "复制通用 stdio JSON 配置（command 为当前 clipx.exe，args 为 --mcp-stdio）。",
                    "mcp-copy-stdio",
                    "复制".to_string(),
                ),
            ],
        ));
    }

    SectionInfo {
        id: "mcp",
        name: "MCP 服务",
        note: "把本机剪贴板历史以只读 MCP 工具提供给 Claude Desktop、Cursor、VS Code、Windsurf 等 Agent；支持本机 HTTP 与 stdio，并可一键写入客户端配置。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Plugins,
        dot: if !enabled {
            "off"
        } else if st.running {
            "ok"
        } else {
            "warn"
        },
    }
}

fn about_section(
    s: &Settings,
    win: &WinState,
    settings_path: &std::path::Path,
) -> SectionInfo {
    let data_dir = settings_path
        .parent()
        .unwrap_or(settings_path)
        .to_string_lossy()
        .into_owned();
    let busy = win.update_busy();
    let mut rows: Vec<CfgRow> = Vec::new();
    rows.extend(with_group(
        "版本信息",
        vec![
            info("Rust + GPUI 写成的 Windows 剪贴板管理器，支持文本/图片/文件历史、批量队列、行内补全与 OCR；老数据可在首次启动时自动导入。".to_string()),
            info(format!("当前版本：{}", crate::ux_status::version_label(env!("CARGO_PKG_VERSION")))),
            info(format!("构建：{}", crate::settings_win::build_label())),
            info(format!("数据目录：{data_dir}")),
        ],
    ));
    let mut update: Vec<CfgRow> = vec![
        CfgRow {
            label: "",
            help: "",
            group: "",
            kind: CfgKind::Info {
                text: if win.update_status().is_empty() {
                    "更新：尚未检查".to_string()
                } else {
                    win.update_status().to_string()
                },
                warn: win.update_warn(),
            },
        },
    ];
    if busy {
        update.push(CfgRow {
            label: "",
            help: "",
            group: "",
            kind: CfgKind::Progress {
                value: win.update_progress(),
            },
        });
    }
    update.push(CfgRow {
        label: "检查更新",
        help: "",
        group: "",
        kind: CfgKind::Action {
            key: "check",
            label: if busy { "更新中…".to_string() } else { "检查更新".to_string() },
            danger: false,
            enabled: !busy,
        },
    });
    if win.update_available() && !busy {
        update.push(act("下载并安装", "", "install", "下载并安装".to_string()));
    }
    update.push(CfgRow {
        label: "下载页",
        help: "",
        group: "",
        kind: CfgKind::Action {
            key: "releases",
            label: "下载页".to_string(),
            danger: false,
            enabled: !busy,
        },
    });
    update.push(act("项目主页", "", "repo", "项目主页".to_string()));
    update.push(tg("启动时自动检查更新", "", "updates", s.check_updates));
    update.push(tg(
        "发现新版本时自动下载并安装",
        "",
        "autoupdate",
        s.auto_update,
    ));
    update.push(info("关闭自动安装时，发现新版本会提示你，点上方「下载并安装」才执行。".to_string()));
    rows.extend(with_group("更新与下载", update));
    SectionInfo {
        id: "about",
        name: "关于",
        note: "版本、更新、数据目录（含老版迁移卡片）。",
        pack: None,
        rows,
        phrases: false,
        group: NavGroup::Other,
        dot: "",
    }
}

/// f64 设置值转输入框文本（整数不带小数点，与旧窗 `g()` 口径一致）。
fn num_f(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// 短语列表行文案（与旧窗快照同格式，见 settings_win）。
pub fn phrase_line(phrase: &str, content: &str) -> String {
    if phrase.is_empty() {
        format!("(空) → {}", crate::settings_win::truncate_p(content))
    } else {
        format!("{} → {}", phrase, crate::settings_win::truncate_p(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings::default()
    }

    fn win() -> WinState {
        WinState::default()
    }

    fn secs() -> Vec<SectionInfo> {
        let dir = std::env::temp_dir();
        sections(&settings(), &win(), &dir.join("settings.json"), false, "已锁定", false, "")
    }

    #[test]
    fn ten_items_in_stable_order_and_groups() {
        let secs = secs();
        let ids: Vec<_> = secs.iter().map(|s| s.id).collect();
        assert_eq!(
            ids,
            vec![
                "regular",
                "clipboard",
                "search",
                "advanced",
                "filejump",
                "qf",
                "inline",
                "vault",
                "ocr",
                "shellpreview",
                "spacepreview",
                "mcp",
                "about"
            ],
            "顺序即导航顺序：设置4 + 插件8 + 其他1，改了同步改快照"
        );
        let groups: Vec<_> = secs.iter().map(|s| s.group).collect();
        assert_eq!(
            groups,
            vec![
                NavGroup::Settings,
                NavGroup::Settings,
                NavGroup::Settings,
                NavGroup::Settings,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Plugins,
                NavGroup::Other,
            ]
        );
        for s in &secs {
            assert!(!s.name.is_empty() && !s.note.is_empty(), "{} 文案", s.id);
            assert!(!s.dot.is_empty() || s.group != NavGroup::Plugins, "{} 插件行缺圆点", s.id);
            assert!(
                matches!(s.dot, "" | "ok" | "off" | "warn"),
                "{} dot 非法：{}",
                s.id,
                s.dot
            );
            for r in &s.rows {
                assert!(!r.label.is_empty() || matches!(r.kind, CfgKind::Info { .. } | CfgKind::Progress { .. }), "{} 有无名非展示行", s.id);
            }
        }
        // 组序常量与实际位置一致（PackProgress 等按需重推靠它省全量重算）。
        assert_eq!(secs[VAULT_SECTION_INDEX].id, "vault");
    }

    /// 指定阶段下的密码库组行（vault_enabled 开；stage 显式设定，
    /// 不吃 Unknown 的 CLI 可用性回退——测试不依赖宿主 PATH 上有没有 bw）。
    fn vault_secs_at(stage: crate::ux_status::VaultStage) -> Vec<SectionInfo> {
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.vault_enabled = true;
        let mut w = win();
        w.set_vault_stage(stage);
        sections(&s, &w, &dir.join("settings.json"), false, "已锁定", false, "")
    }

    /// 行 key 序列（只 Text/Action；不含 toggle/info/record）。
    fn row_keys(sec: &SectionInfo) -> Vec<&'static str> {
        sec.rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Text { key, .. } | CfgKind::Action { key, .. } => Some(*key),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn vault_disabled_shows_only_toggle_and_hint() {
        // 关：只有开关 + 提示，无任何动作（别给关着的插件留死按钮）。
        let v = secs()
            .into_iter()
            .find(|s| s.id == "vault")
            .expect("缺 vault 组");
        assert_eq!(v.rows.len(), 2, "关着的密码库组应只有开关+提示两行");
        assert!(matches!(v.rows[0].kind, CfgKind::Toggle { key: "vault", .. }));
    }

    #[test]
    fn vault_inline_parents_fillauto() {
        use crate::ux_status::VaultStage as VS;
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.vault_enabled = true;
        let mut w = win();
        w.set_vault_stage(VS::Unlocked);
        // 父开关关（默认）：只留「输入框内填充」一行，子开关不出现。
        let toggle_keys = |sec: &SectionInfo| -> Vec<&'static str> {
            sec.rows
                .iter()
                .filter_map(|r| match &r.kind {
                    CfgKind::Toggle { key, .. } => Some(*key),
                    _ => None,
                })
                .collect()
        };
        let rows = sections(&s, &w, &dir.join("settings.json"), false, "", false, "")
            .into_iter()
            .find(|x| x.id == "vault")
            .unwrap();
        let tks = toggle_keys(&rows);
        assert!(tks.contains(&"vault-inline"), "应常驻「输入框内填充」开关");
        assert!(!tks.contains(&"fillauto"), "父开关关着时不该出现子开关");
        // 父开关开：子开关随之出现。
        s.vault_inline = true;
        let rows = sections(&s, &w, &dir.join("settings.json"), false, "", false, "")
            .into_iter()
            .find(|x| x.id == "vault")
            .unwrap();
        let tks = toggle_keys(&rows);
        assert!(tks.contains(&"vault-inline"));
        assert!(tks.contains(&"fillauto"), "父开关开了，子开关应出现");
    }

    #[test]
    fn vault_rows_are_stage_gated() {
        use crate::ux_status::VaultStage as VS;
        // 阶段 A（没装 CLI）：唯一动作是下载；绝不出现登录/解锁。
        let v = vault_secs_at(VS::NoCli)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert_eq!(row_keys(&v), vec!["vault-dl-cli", "vault-selfcheck", "vault-adv"]);
        assert!(v.rows.iter().any(|r| matches!(r.kind, CfgKind::Progress { .. })), "NoCli 应带不确定进度行占位");
        // 下载中：进度行带数值 + 百分比文案，下载按钮消失。
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.vault_enabled = true;
        let mut w = win();
        w.set_vault_stage(VS::NoCli);
        w.set_bw_dl_progress(0.4);
        let secs = sections(&s, &w, &dir.join("settings.json"), false, "", false, "");
        let v = secs.into_iter().find(|x| x.id == "vault").unwrap();
        assert_eq!(row_keys(&v), vec!["vault-selfcheck", "vault-adv"]);
        assert!(v
            .rows
            .iter()
            .any(|r| matches!(r.kind, CfgKind::Progress { value } if (value - 0.4).abs() < 1e-6)));
        assert!(v.rows.iter().any(|r| matches!(&r.kind, CfgKind::Info { text, .. } if text.contains("40%"))));

        // 阶段 B（未登录）：只有登录 CTA（解锁/登出无意义不出现）。
        let v = vault_secs_at(VS::LoggedOut)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert_eq!(row_keys(&v), vec!["vault-login", "vault-selfcheck", "vault-adv"]);
        // 阶段 C（已登录未解锁）：解锁 + 同步 + 登出。
        let v = vault_secs_at(VS::Locked)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert_eq!(row_keys(&v), vec!["vault-unlock", "vault-sync", "vault-logout", "vault-selfcheck", "vault-adv"]);
        // 阶段 D（已解锁）：锁定 + 同步 + 登出（登录/解锁消失）。
        let v = vault_secs_at(VS::Unlocked)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert_eq!(row_keys(&v), vec!["vault-lock", "vault-sync", "vault-logout", "vault-selfcheck", "vault-adv"]);
        // 阶段 E（探活失败）：摘要 + 下一步 + 重试/自检，不再伪装成待解锁。
        let v = vault_secs_at(VS::Error)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert_eq!(row_keys(&v), vec!["vault-retry", "vault-selfcheck", "vault-adv"]);
        assert!(v.rows.iter().any(|r| matches!(&r.kind, CfgKind::Info { text, .. } if text.contains("自动探活失败") && text.contains("下一步") || text.contains("自检"))));
    }

    #[test]
    fn vault_advanced_fold_gates_low_frequency_rows() {
        use crate::ux_status::VaultStage as VS;
        // 折叠（默认）：服务器/账号/CLI/热键/记住设备/逐字全部不出现。
        let v = vault_secs_at(VS::Unlocked)
            .into_iter()
            .find(|s| s.id == "vault")
            .unwrap();
        assert!(row_keys(&v).iter().all(|k| !k.starts_with("vault-server")
            && *k != "vault-email" && *k != "vault-exe" && *k != "vault-matchwords"
            && *k != "vaultsearch"), "折叠时低频行不得出现");
        assert!(!v.rows.iter().any(|r| matches!(r.kind, CfgKind::Record { .. })));
        // 展开：六行低频配置就位。
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.vault_enabled = true;
        // 「输入框内填充」是父开关（默认关）：打开后子开关「贴框自动弹出」才出现。
        s.vault_inline = true;
        let mut w = win();
        w.set_vault_stage(VS::Unlocked);
        w.set_vault_adv_open(true);
        let secs = sections(&s, &w, &dir.join("settings.json"), false, "", false, "");
        let v = secs.into_iter().find(|x| x.id == "vault").unwrap();
        let keys = row_keys(&v);
        for k in ["vault-server", "vault-email", "vault-exe", "vault-matchwords"] {
            assert!(keys.contains(&k), "展开后缺 {k}");
        }
        assert!(v.rows.iter().any(|r| matches!(r.kind, CfgKind::Record { slot, .. } if slot == crate::settings_win::SLOT_VAULT)));
        let toggles: Vec<&'static str> = v
            .rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Toggle { key, .. } => Some(*key),
                _ => None,
            })
            .collect();
        for k in ["vault", "hello", "fillauto", "vaultsearch", "typemode"] {
            assert!(toggles.contains(&k), "展开后缺开关 {k}");
        }
    }

    #[test]
    fn vault_assoc_memory_visible_and_clearable_in_advanced() {
        use crate::ux_status::VaultStage as VS;
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.vault_enabled = true;
        s.vault_assoc.insert("weixin".into(), "微信支付".into());
        s.vault_assoc.insert("qq".into(), "QQ".into());
        let mut w = win();
        w.set_vault_stage(VS::Unlocked);
        w.set_vault_adv_open(true);
        let secs = sections(&s, &w, &dir.join("settings.json"), false, "", false, "");
        let v = secs.into_iter().find(|x| x.id == "vault").unwrap();
        let keys = row_keys(&v);
        assert!(keys.contains(&"vault-clear-assoc"), "展开后应有清除关联记忆动作");
        assert!(v.rows.iter().any(|r| matches!(
            &r.kind,
            CfgKind::Action { key: "vault-clear-assoc", enabled: true, .. }
        )));
        assert!(v
            .rows
            .iter()
            .any(|r| matches!(&r.kind, CfgKind::Info { text, .. } if text.contains("weixin → 微信支付") && text.contains("qq → QQ"))));
        // 空记忆时动作禁用（不留可点死按钮），并有空态说明。
        let mut empty = settings();
        empty.vault_enabled = true;
        let secs = sections(&empty, &w, &dir.join("settings.json"), false, "", false, "");
        let v = secs.into_iter().find(|x| x.id == "vault").unwrap();
        assert!(v.rows.iter().any(|r| matches!(
            &r.kind,
            CfgKind::Action { key: "vault-clear-assoc", enabled: false, .. }
        )));
    }

    #[test]
    fn plugin_rows_start_with_toggle() {
        // 开关位置统一：插件行第一行必须是启用开关。
        for id in ["filejump", "qf", "inline", "vault", "ocr", "shellpreview", "spacepreview", "mcp"] {
            let sec = secs().into_iter().find(|s| s.id == id).unwrap();
            assert!(
                matches!(sec.rows.first(), Some(CfgRow { kind: CfgKind::Toggle { .. }, .. })),
                "{id} 首行不是开关"
            );
        }
    }

    #[test]
    fn packs_claimed_by_single_owner() {
        // ocr-models 归 OCR 行，bw 归密码库行（各一个认领者，打错/漏认领即挂）。
        let secs = secs();
        let ocr_owners: Vec<_> = secs.iter().filter(|s| s.pack == Some("ocr-models")).collect();
        assert_eq!(ocr_owners.len(), 1);
        assert_eq!(ocr_owners[0].id, "ocr");
        let bw_owners: Vec<_> = secs.iter().filter(|s| s.pack == Some("bw")).collect();
        assert_eq!(bw_owners.len(), 1);
        assert_eq!(bw_owners[0].id, "vault");
        let dir = std::env::temp_dir();
        let packs = crate::plugin::packs(&dir);
        for id in ["ocr-models", "bw"] {
            assert!(packs.iter().any(|p| p.id == id), "packs() 缺 id={id}");
        }
    }

    #[test]
    fn vault_dot_maps_display_states() {
        assert_eq!(vault_dot(""), "warn");
        assert_eq!(vault_dot("未检测到 bw（请先安装 Bitwarden CLI）"), "warn");
        assert_eq!(vault_dot("已锁定"), "off");
        assert_eq!(vault_dot("已解锁"), "ok");
        // 状态行带 `· 服务器 · 账号` 后缀（vault_status_text 新口径），前缀照样命中。
        assert_eq!(vault_dot("已锁定 · https://vault.example.com · u@x.com"), "off");
        assert_eq!(vault_dot("已解锁 · https://vault.bitwarden.com"), "ok");
        assert_eq!(vault_dot("未登录 · https://vault.example.com"), "warn");
        assert_eq!(vault_dot("未来新状态"), "warn");
    }

    #[test]
    fn row_keys_are_known_actions() {
        // key 即 Cfg* arm 的匹配键；打错字点了没反应，用白名单锁死。
        // 形态并集：follow 行（autopopup 关时）+ 密码库各阶段（解锁态基础键 +
        // 展开高级的文本键）——阶段门控后不是一次 sections() 能全看到的。
        let dir = std::env::temp_dir();
        let mut keys = std::collections::HashSet::<String>::new();
        for autopopup in [true, false] {
            let mut st = settings();
            st.filejump_auto_popup = autopopup;
            let mut w = win();
            // install 行只在有可用更新时出现（与 UI 同条件）。
            w.set_update_available(true);
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "已锁定", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // 密码库展开高级（Locked 阶段 + vault_adv_open）：服务器/账号/CLI 才出现。
        {
            let mut st = settings();
            st.vault_enabled = true;
            let mut w = win();
            w.set_vault_stage(crate::ux_status::VaultStage::Locked);
            w.set_vault_adv_open(true);
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "已锁定", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // NoCli 阶段独有键（下载入口）。
        {
            let mut st = settings();
            st.vault_enabled = true;
            let mut w = win();
            w.set_vault_stage(crate::ux_status::VaultStage::NoCli);
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // LoggedOut 阶段独有键（登录按钮）。
        {
            let mut st = settings();
            st.vault_enabled = true;
            let mut w = win();
            w.set_vault_stage(crate::ux_status::VaultStage::LoggedOut);
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // Unlocked 阶段独有键（锁定按钮）。
        {
            let mut st = settings();
            st.vault_enabled = true;
            let mut w = win();
            w.set_vault_stage(crate::ux_status::VaultStage::Unlocked);
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // MCP 开启态独有键（端口 + 重启 + 七个一键接入/复制动作；关闭态只有开关和端口）。
        {
            let mut st = settings();
            st.mcp_enabled = true;
            let w = win();
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "已锁定", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // 行内填充打开态独有键（父开关默认关，「贴框自动弹出」只在开后渲染）。
        {
            let mut st = settings();
            st.vault_enabled = true;
            st.vault_inline = true;
            let w = win();
            let secs = sections(&st, &w, &dir.join("settings.json"), false, "已锁定", false, "");
            let mut once = std::collections::HashSet::<String>::new();
            collect_keys(&secs, &mut once);
            keys.extend(once);
        }
        // spot check：关键键必须存在。
        for k in ["capture", "dblclick", "dblms", "theme", "opacity", "ocrengine", "startup", "clear", "vault", "fj", "follow", "inline", "qf", "pt", "check", "install", "updates", "qfmax", "shellprev", "spaceprev", "mcp", "mcpport", "mcp-retry", "mcp-claude", "mcp-cursor", "mcp-vscode", "mcp-windsurf", "mcp-claude-code", "mcp-copy-http", "mcp-copy-stdio", "custom-path", "probe", "panel", "pos", "hide", "paste", "filepaste", "engine", "qfopen", "qffollow", "vault-server", "vault-email", "vault-exe", "vault-matchwords", "vault-dl-cli", "vault-login", "vault-unlock", "vault-lock", "vault-logout", "vault-sync", "vault-adv", "hello", "vault-inline", "fillauto", "vaultsearch", "typemode"] {
            assert!(keys.contains(k), "缺键：{k}");
        }
    }

    fn collect_keys(secs: &[SectionInfo], keys: &mut std::collections::HashSet<String>) {
        for s in secs {
            for r in &s.rows {
                match &r.kind {
                    CfgKind::Toggle { key, .. }
                    | CfgKind::Text { key, .. }
                    | CfgKind::Choice { key, .. }
                    | CfgKind::Slider { key, .. } => {
                        assert!(keys.insert(key.to_string()), "重复键：{key}");
                    }
                    CfgKind::Action { key, .. } => {
                        assert!(keys.insert(key.to_string()), "重复键：{key}");
                    }
                    CfgKind::Record { slot, .. } => {
                        assert!(
                            matches!(*slot, 0 | 1 | 2 | 3 | 4 | 5 | 100),
                            "录制槽非法：{slot}"
                        );
                    }
                    CfgKind::Info { .. } | CfgKind::Progress { .. } => {}
                }
            }
        }
    }

    /// 「清除未固定」只留面板「更多」菜单一处：设置页再放一颗同样的动作按钮，
    /// 就是同一动作两套入口 + 两份 armed 状态，属于典型的功能堆叠。
    #[test]
    fn clear_unpinned_action_lives_only_in_panel_menu() {
        let s = settings();
        let w = win();
        let dir = std::env::temp_dir();
        let secs = sections(&s, &w, &dir.join("settings.json"), false, "已锁定", false, "");
        let mut keys = std::collections::HashSet::<String>::new();
        collect_keys(&secs, &mut keys);
        assert!(!keys.contains("clear_unpinned"), "设置页不该再有 clear_unpinned");
        assert!(keys.contains("clear"), "「清空历史」仍留在设置页");
        // 面板菜单里的那颗仍在（否则动作彻底没入口）。
        let menu = include_str!("gpui_popup.rs");
        assert!(menu.contains("CfgAction(\"clear_unpinned\".into())"));
    }

    #[test]
    fn ocr_section_explains_model_state_and_about_marks_prerelease() {        let secs = secs();
        let ocr = secs.iter().find(|s| s.id == "ocr").expect("缺 ocr 组");
        let infos: Vec<_> = ocr
            .rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Info { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            infos.iter().any(|t| t.contains("系统 OCR")
                || t.contains("未含精度引擎")
                || t.contains("请重启")),
            "OCR 组应说明模型/重启状态，实际：{infos:?}"
        );
        let about = secs.iter().find(|s| s.id == "about").expect("缺 about 组");
        let ver = about
            .rows
            .iter()
            .find_map(|r| match &r.kind {
                CfgKind::Info { text, .. } if text.starts_with("当前版本：") => Some(text.clone()),
                _ => None,
            })
            .expect("关于页缺版本行");
        let v = env!("CARGO_PKG_VERSION");
        assert!(ver.contains(v), "关于页版本应含 cargo 版本：{ver} / {v}");
        if v.contains('-') {
            assert!(ver.contains("开发版") && ver.contains("非正式发版"), "{ver}");
        }
    }

    #[test]
    fn mcp_section_exposes_status_tools_and_one_click_clients() {
        let secs = secs();
        let m = secs.iter().find(|s| s.id == "mcp").expect("缺 mcp 组");
        assert_eq!(m.group, NavGroup::Plugins);
        assert_eq!(m.dot, "off");
        assert!(matches!(
            m.rows.first(),
            Some(CfgRow { kind: CfgKind::Toggle { key: "mcp", on: false }, .. })
        ));
        // 关闭态：只有开关 + 端口/状态/工具展示，不留一键接入按钮。
        assert!(!m.rows.iter().any(|r| matches!(r.kind, CfgKind::Action { .. })));
        let infos: Vec<&str> = m
            .rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Info { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(infos.iter().any(|t| t.contains("未启用")));
        for tool in crate::mcp::TOOL_NAMES {
            assert!(
                infos.iter().any(|t| t.contains(tool)),
                "工具一览缺 {tool}"
            );
        }
        for info in infos {
            assert!(
                !info.chars().any(|c| matches!(c, '\u{0}'..='\u{1f}')),
                "Info 文案含控制字符：{info:?}"
            );
        }

        // 开启态：出现重启 + 7 个一键接入/复制动作，覆盖全部 ClientId。
        let dir = std::env::temp_dir();
        let mut s = settings();
        s.mcp_enabled = true;
        s.mcp_port = 52999;
        let secs = sections(&s, &win(), &dir.join("settings.json"), false, "已锁定", false, "");
        let m = secs.into_iter().find(|x| x.id == "mcp").unwrap();
        let keys: Vec<&str> = m
            .rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Action { key, enabled, .. } => {
                    assert!(*enabled, "开启后动作 {key} 应可点");
                    Some(*key)
                }
                _ => None,
            })
            .collect();
        for k in [
            "mcp-retry",
            "mcp-claude",
            "mcp-cursor",
            "mcp-vscode",
            "mcp-windsurf",
            "mcp-claude-code",
            "mcp-copy-http",
            "mcp-copy-stdio",
        ] {
            assert!(keys.contains(&k), "开启态缺动作 {k}");
        }
        let infos: Vec<&str> = m
            .rows
            .iter()
            .filter_map(|r| match &r.kind {
                CfgKind::Info { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(infos.iter().any(|t| t.contains("127.0.0.1:52999")));
        // 端口是 Text 行，回显当前设置值。
        assert!(m.rows.iter().any(|r| matches!(
            &r.kind,
            CfgKind::Text { key: "mcpport", value, .. } if value == "52999"
        )));
    }

    #[test]
    fn choice_rows_expose_all_candidates_and_groups_are_contiguous() {
        // 设置页下拉改造回归锁：每行都有子分组标题、同组连续；每个 Choice 至少两档候选，
        // 且当前 label 必须能在候选表里查到（下拉里当前项高亮/勾选靠它）。
        for sec in secs() {
            let mut seen = std::collections::HashSet::<&'static str>::new();
            let mut prev = "";
            for r in &sec.rows {
                assert!(!r.group.is_empty(), "{} 存在未分组行：{}", sec.id, r.label);
                if r.group != prev {
                    assert!(
                        seen.insert(r.group),
                        "{} 的子分组 {} 不连续",
                        sec.id,
                        r.group
                    );
                    prev = r.group;
                }
                if let CfgKind::Choice {
                    key,
                    value,
                    label,
                    options,
                } = &r.kind
                {
                    assert!(options.len() >= 2, "{key} 候选少于两档");
                    assert!(
                        options.iter().any(|(v, l)| v == value && l == label),
                        "{key} 当前值 {value:?}/{label:?} 不在候选表"
                    );
                }
            }
        }
    }

    #[test]
    fn deferred_list_is_honest() {
        // 旧窗已删：迁移清单必须保持清零，加回任何项都算回潮。
        assert!(DEFERRED.is_empty());
    }

    #[test]
    fn phrase_line_matches_legacy_format() {
        assert_eq!(phrase_line("", "abcdef"), "(空) → abcdef");
        assert_eq!(phrase_line("w", "abcdef"), "w → abcdef");
    }
}
