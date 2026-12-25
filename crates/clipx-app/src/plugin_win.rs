//! 统一配置窗口（原插件管理窗口；设置组并入后改名，见 section.rs）。
//!
//! - 全即时语义：任何改动点下即落盘（旧设置页草稿+保存已废，删窗时清）。
//! - 模型照抄 `settings_win`（按需重建实例 + 事件循环线程强引用 + 无状态渲染），
//!   但**无草稿**：每次 push 按 live 设置重算快照。
//! - 事件：导航选中/下载/链接/配置行全是现成 AppEvt（插件开关已并入各组，
//!   专用 PluginToggle 通道已删，见 git 历史）。

use crate::logic::AppEvt;
use crate::plugin::PackInfo;
use crate::section::NavGroup;

/// 管理窗口快照（无状态，每次 push 重算）。
/// 选中序号不进快照：存在逻辑层 State（`plugin_selected`），随快照一起下发。
/// 导航只有一种行（`sections` 按左栏顺序排好；分组只是展示切分，序号扁平）。
pub fn nav_count(snap: &PluginSnapshot) -> usize {
    snap.sections.len()
}

/// 选中钳制（行数变化/旧值越界时兜底 0；空表也返回 0）。
pub fn clamp_selected(snap: &PluginSnapshot, selected: usize) -> usize {
    let n = nav_count(snap);
    if n == 0 || selected >= n {
        0
    } else {
        selected
    }
}

pub struct PackView {
    pub name: String,
    pub desc: String,
    pub state: String,
    pub has_btn: bool,
    pub btn_label: String,
    pub btn_is_url: bool,
    pub btn_target: String,
    pub note: String,
}

/// 名下拓展包回查（`PackInfo.id` 精确匹配；认领了不存在的键返回 None）。
pub fn pack_view(packs: &[PackInfo], key: &str) -> Option<PackView> {    let pk = packs.iter().find(|p| p.id == key)?;
    let (is_url, target) = match pk.btn_cmd {
        Some(c) if c.starts_with("url:") => (true, c[4..].to_string()),
        Some(c) if c.starts_with("pack:") => (false, c[5..].to_string()),
        _ => (false, String::new()),
    };
    Some(PackView {
        name: pk.name.to_string(),
        desc: pk.desc.to_string(),
        state: pk.state.clone(),
        has_btn: pk.btn_label.is_some(),
        btn_label: pk.btn_label.unwrap_or("").to_string(),
        btn_is_url: is_url,
        btn_target: target,
        note: pk.config_note.to_string(),
    })
}

pub struct PluginSnapshot {
    pub packs: Vec<PackInfo>,
    /// 全部导航项（左栏顺序：设置组 + 插件行 + 其他；序号即下标，分组只是展示切分）。
    /// 无状态：每次 push 按 live 设置重算。
    pub sections: Vec<crate::section::SectionInfo>,
    /// 录制槽（overlay 显隐；后端复用 WinState，见 section.rs）。
    pub recording: i32,
    /// vault 后台操作进行中（按钮置灰用；结果行走 sections 行内）。
    pub vault_busy: bool,
    /// 密码库组处于「未装 CLI」阶段（详情只展示下载；拓展包卡隐藏防双按钮）。
    pub vault_nocli: bool,
    /// 短语编辑器视图（live 短语 + 插件侧独立下标；旧窗双轨）。
    pub phrase: PhraseView,
    /// 进程拾取（统一窗口排除区）。
    pub procs: Vec<String>,
    pub proc_index: usize,
    /// 自定义对话框列表展示行（WinState 无头后端，打开时重载）。
    pub custom_rows: Vec<String>,
    /// 穿透规则列表展示行（live 设置直读）。
    pub rule_rows: Vec<String>,
    /// 排除应用名单（live 设置直读）。
    pub excl_rows: Vec<String>,
    /// 老版迁移卡片（回投状态读 WinState，忙位读 State）。
    pub legacy_visible: bool,
    pub legacy_status: String,
    pub legacy_has_autostart: bool,
    pub legacy_busy: bool,
    /// 主题（GPUI 帧着色）。
    pub dark: bool,
    pub glass: bool,
}

/// 短语编辑器一帧（纯展示；写走 Phrase* 事件，live 直写）。
pub struct PhraseView {
    pub rows: Vec<String>,
    pub index: usize,
    pub trig: String,
    pub body: String,
}

/// GPUI 设置窗消息。
pub enum SettingsMsg {
    Open(Box<PluginSnapshot>, usize, Option<(i32, i32)>),
    Patch(Box<PluginSnapshot>, usize),
    Hide,
}

static TX: std::sync::OnceLock<std::sync::mpsc::Sender<SettingsMsg>> = std::sync::OnceLock::new();

pub fn install_sender(tx: std::sync::mpsc::Sender<SettingsMsg>) -> bool {
    TX.set(tx).is_ok()
}

fn publish(msg: SettingsMsg) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(msg);
    }
}

/// 打开（GPUI 侧显示常驻窗并应用首帧）。
pub fn open(snap: PluginSnapshot, selected: usize, anchor: Option<(i32, i32)>) {
    publish(SettingsMsg::Open(Box::new(snap), selected, anchor));
}

/// 存量推送（开关拨动/下载状态变化后刷新内容，不重建窗口）。
pub fn push(snap: PluginSnapshot, selected: usize) {
    publish(SettingsMsg::Patch(Box::new(snap), selected));
}

/// 关闭（只隐藏；无草稿可丢）。
pub fn hide() {
    publish(SettingsMsg::Hide);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::PackInfo;
    use crate::section::{CfgKind, CfgRow, NavGroup, SectionInfo};

    fn section(
        id: &'static str,
        name: &'static str,
        group: NavGroup,
        dot: &'static str,
        pack: Option<&'static str>,
        rows: Vec<CfgRow>,
    ) -> SectionInfo {
        SectionInfo {
            id,
            name,
            note: "n",
            group,
            dot,
            pack,
            rows,
            phrases: false,
        }
    }

    fn row_toggle(key: &'static str) -> CfgRow {
        CfgRow {
            label: "L",
            help: "H",
            group: "",
            kind: CfgKind::Toggle { key, on: true },
        }
    }

    fn snap() -> PluginSnapshot {
        PluginSnapshot {
            packs: vec![PackInfo {
                id: "bw",
                name: "包",
                desc: "d",
                state: "未安装".to_string(),
                btn_label: Some("下载"),
                btn_cmd: Some("pack:bw"),
                config_note: "n3",
            }],
            sections: vec![
                section("a", "甲", NavGroup::Settings, "", None, vec![]),
                section(
                    "b",
                    "乙",
                    NavGroup::Plugins,
                    "warn",
                    Some("bw"),
                    vec![row_toggle("dblclick")],
                ),
            ],
            recording: -1,
            vault_busy: false,
            vault_nocli: false,
            phrase: PhraseView {
                rows: vec![],
                index: 0,
                trig: String::new(),
                body: String::new(),
            },
            procs: vec![],
            proc_index: 0,
            custom_rows: vec![],
            rule_rows: vec![],
            excl_rows: vec![],
            legacy_visible: false,
            legacy_status: String::new(),
            legacy_has_autostart: false,
            legacy_busy: false,
            dark: true,
            glass: false,
        }
    }

    #[test]
    fn nav_count_is_flat_sections_len() {
        // 导航只有一种行；序号即 sections 下标，分组只是展示切分。
        assert_eq!(nav_count(&snap()), 2);
        let empty = PluginSnapshot {
            packs: vec![],
            sections: vec![],
            recording: -1,
            vault_busy: false,
            vault_nocli: false,
            phrase: PhraseView {
                rows: vec![],
                index: 0,
                trig: String::new(),
                body: String::new(),
            },
            procs: vec![],
            proc_index: 0,
            custom_rows: vec![],
            rule_rows: vec![],
            excl_rows: vec![],
            legacy_visible: false,
            legacy_status: String::new(),
            legacy_has_autostart: false,
            legacy_busy: false,
            dark: true,
            glass: false,
        };
        assert_eq!(nav_count(&empty), 0);
        assert_eq!(clamp_selected(&empty, 5), 0);
    }

    #[test]
    fn pack_view_resolves_and_parses_actions() {
        let s = snap();
        // bw 归属：状态 + 下载动作（键即 PackDownload id）。
        let v = pack_view(&s.packs, "bw").expect("bw 应在");
        assert_eq!(v.state, "未安装");
        assert!(v.has_btn && !v.btn_is_url);
        assert_eq!(v.btn_target, "bw");
        assert_eq!(v.note, "n3");
        // 认领了不存在的键 → None（不显示坏按钮）。
        assert!(pack_view(&s.packs, "ghost").is_none());
        // url 动作解析。
        let mut s2 = snap();
        s2.packs[0].btn_cmd = Some("url:https://example.com");
        s2.packs[0].btn_label = Some("看看");
        let v = pack_view(&s2.packs, "bw").expect("bw 应在");
        assert!(v.btn_is_url);
        assert_eq!(v.btn_target, "https://example.com");
    }

    }
