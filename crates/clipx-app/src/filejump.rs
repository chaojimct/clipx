//! 文件夹跳转 Picker（M5d）：对齐 WPF `FileDialogJumpPickerWindow` + `FileJumpHotkey`。
//!
//! - 全局 `Ctrl+G`：有对话框 → 采集候选并弹列表；无对话框 → 收藏/最近/管理器列表，Enter 在资源管理器打开
//! - 对话框前台自动弹出（`filejump_auto_popup`，前台事件主链 + 400ms 轮询兜底）
//! - 自动跳转最佳路径（`filejump_auto_jump`，默认关）
//! - 采集与导航全在后台线程（TC 剪贴板借道 + dopusrt + 注入都阻塞），gen 丢弃过期结果
//! - 键盘复用主弹窗钩子通道（VISIBLE 共享位）：↑↓←→/PgUp/PgDn/Home/End 移动，
//!   Enter 跳转，Esc 清搜索/关闭，Del 移除收藏/最近，Menu/Ctrl+P 收藏切换

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

static FOLLOW_MOUSE: AtomicBool = AtomicBool::new(false);

pub fn set_follow_mouse(v: bool) {
    FOLLOW_MOUSE.store(v, Ordering::SeqCst);
}

use clipx_filejump::{Candidate, CandidateSource, DialogIntent, DialogKind};

use crate::logic::AppEvt;
use crate::settings::{self, Settings};

/// 卡片/窗口宽（GPUI 卡片铺满窗口，阴影在 DWM 外面；不再预留 Slint 那圈 16px 假阴影边）。
pub const FJ_W: f32 = 368.0;
const FJ_ROW_H: f32 = 44.0;
const FJ_HEADER_H: f32 = 40.0;
pub(crate) const FJ_SEARCH_H: f32 = 40.0;
const FJ_FOOTER_H: f32 = 32.0;
/// 空查询不画搜索条时的窗框高度；有字时再加 FJ_SEARCH_H。
const FJ_UI_CHROME_BASE: f32 = FJ_HEADER_H + FJ_FOOTER_H;
const FJ_MIN_H: f32 = 140.0;
const FJ_MAX_H: f32 = 500.0;
pub(crate) const PAGE: usize = 8;

fn fj_chrome(query: &str) -> f32 {
    if query.trim().is_empty() {
        FJ_UI_CHROME_BASE
    } else {
        FJ_UI_CHROME_BASE + FJ_SEARCH_H
    }
}

#[derive(Default)]
pub struct FjState {
    pub visible: bool,
    pub dialog: isize,
    pub kind: Option<DialogKind>,
    /// 对话框意图（挑文件还是挑文件夹）：决定检索是否收文件、确认时定位文件还是跳文件夹。
    pub intent: DialogIntent,
    /// 无对话框时的全局模式：Enter 在资源管理器打开而非导航。
    pub global_mode: bool,
    pub query: String,
    /// 行右键菜单是否打开、作用行（filtered 下标）。
    pub menu_open: bool,
    pub menu_index: usize,
    pub menu_is_fav: bool,
    pub items: Vec<Candidate>,
    /// 初始采集结果（未混入全盘索引），清空查询时恢复。
    pub base_items: Vec<Candidate>,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub first_visible: usize,
    pub gen: u64,
    pub pending_auto_jump: bool,
    /// 本次导航由「打开即自动跳」发起（不写 recent/收藏/上次保存目录）。
    pub nav_auto: bool,
    pub navigating: bool,
    pub hint: String,
    pub shown_at: Option<Instant>,
    /// 跟随线程 kill event（HANDLE 存 isize，0=无）；hide 时 signal，线程负责 unhook + 关闭。
    pub follow_kill: isize,
    /// 兜底 tick 比较基准：对话框上次矩形（物理像素）。
    /// WinEvent 是实时主力；个别不发 LOCATIONCHANGE 的宿主靠 200ms tick 补。
    pub last_dlg_rect: Option<(i32, i32, i32, i32)>,
    /// Tab 仅收藏
    pub fav_only: bool,
    /// 二次 Ctrl+G 直跳
    pub last_hotkey_at: Option<Instant>,
    /// auto_sync：曾离开对话框
    pub left_dialog: bool,
    /// 离开对话框时去往的顶层窗口（回来时按它自己的路径联动，多个资源管理器更准）
    pub left_to: isize,
    /// 用户最近一次**手动**跳转（点列表 / Enter）的时刻。auto_sync 在此后
    /// 1.5s 内不得再自动跳一次——否则刚选的目录会被"切回同步"覆盖
    /// （实证 bug：点列表时焦点短暂算离开，回来立刻触发同步跳回旧路径）。
    pub last_manual_at: Option<Instant>,
    /// 对话框当前文件夹（采集线程回读，查询时把子文件夹插到其后面）。
    pub current_folder: Option<String>,
    /// 打开后用户是否已经在对话框里移动过（首次读数视为「上次记忆」）。
    pub folder_settled: bool,
    /// 上次回读对话框当前目录的时刻。打字不再每键注入探测——注入要
    /// CreateRemoteThread 到宿主进程里（会打断它），改由 poll tick 低频刷新。
    pub folder_read_at: Option<Instant>,
}

pub fn source_label(s: CandidateSource) -> &'static str {
    match s {
        CandidateSource::Manager => "管理器",
        CandidateSource::Favorite => "收藏",
        CandidateSource::Recent => "常用",
        CandidateSource::Last => "上次",
        CandidateSource::Everything => "findx",
        CandidateSource::Local => "本地",
        CandidateSource::Current => "当前",
    }
}

fn source_kind(s: CandidateSource) -> i32 {
    match s {
        CandidateSource::Manager => 0,
        CandidateSource::Favorite => 1,
        CandidateSource::Recent => 2,
        CandidateSource::Last => 3,
        CandidateSource::Everything => 4,
        CandidateSource::Current => 5,
        CandidateSource::Local => 6,
    }
}

/// 子串 / 拼音 / 空格分词 AND（路径或别名任一命中即可）。
/// 过滤上限：防止列表爆炸拖慢 UI 推送。
const MAX_FILTERED: usize = 200;
pub fn filter_items(items: &[Candidate], query: &str) -> Vec<usize> {
    let q = query.trim();
    if q.is_empty() {
        return (0..items.len().min(MAX_FILTERED)).collect();
    }
    let mut out = Vec::new();
    for (i, c) in items.iter().enumerate() {
        if out.len() >= MAX_FILTERED {
            break;
        }
        // Everything/FindX 已按当前 query 召回（FindX IPC 带 pinyin:true，
        // 支持 mact→马春天 这种全拼+首字母混输）。本地 blob 子串盖不住，
        // 再筛一遍会把索引命中误杀。
        let matched = match c.source {
            CandidateSource::Everything => true,
            _ => q.split_whitespace().all(|tok| {
                clipx_core::pinyin::text_matches_query(&c.path, tok)
                    || c.alias
                        .as_deref()
                        .is_some_and(|a| clipx_core::pinyin::text_matches_query(a, tok))
            }),
        };
        if matched {
            out.push(i);
        }
    }
    out
}

fn fav_candidates(favs: &[crate::settings::FolderFavorite]) -> Vec<Candidate> {
    favs.iter()
        .filter_map(|f| {
            let norm = clipx_filejump::collectors::normalize_path(f.path())?;
            if !std::path::Path::new(&norm).is_dir() {
                return None;
            }
            let alias = if f.phrase().is_empty() {
                None
            } else {
                Some(f.phrase().to_string())
            };
            Some(Candidate { path: norm, alias, source: CandidateSource::Favorite, is_file: false, name_hl: Vec::new() })
        })
        .collect()
}

fn recent_candidates(recent: &[String]) -> Vec<Candidate> {
    recent.iter()
        .filter_map(|p| {
            let norm = clipx_filejump::collectors::normalize_path(p)?;
            if !std::path::Path::new(&norm).is_dir() {
                return None;
            }
            Some(Candidate { path: norm, alias: None, source: CandidateSource::Recent, is_file: false, name_hl: Vec::new() })
        })
        .collect()
}

pub(crate) fn fj_log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("clipx_inject.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let ts = clipx_core::time::hms_now();
        let _ = writeln!(f, "[fj {ts}] {msg}");
    }
}

/// 路径拆成「名称 + 父目录」（尾部分隔符先归一）。
fn split_display_name(path: &str) -> (String, String) {
    let s = path.trim().trim_end_matches(['\\', '/']);
    if s.is_empty() {
        return (path.trim().to_string(), String::new());
    }
    // 盘符根（C: / C:\）不拆。
    if s.len() <= 2 && s.ends_with(':') {
        return (path.trim().to_string(), String::new());
    }
    match s.rfind(['\\', '/']) {
        Some(i) if i >= 2 => {
            // C:\Users → 父目录补回盘符反斜杠（C:\Users 的 rfind 在 2，前缀只剩 "C:"）。
            let parent = if i == 2 && s.as_bytes()[1] == b':' {
                format!("{}:\\", &s[..2])
            } else {
                s[..i].to_string()
            };
            (s[i + 1..].to_string(), parent)
        }
        Some(_) => (path.trim().to_string(), String::new()),
        None => (s.to_string(), String::new()),
    }
}

/// 保留尾部 `keep` 个字符，前面补省略号（用于命中段之前的上下文）。
fn tail_ellipsis(s: &str, keep: usize) -> String {
    let n = s.chars().count();
    if n <= keep {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n - keep).collect();
    format!("…{tail}")
}

/// 保留头部 `keep` 个字符，后面补省略号（用于命中段之后的上下文）。
fn head_ellipsis(s: &str, keep: usize) -> String {
    let n = s.chars().count();
    if n <= keep {
        return s.to_string();
    }
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}
/// 中间压缩：头尾保留，中间用 …（路径副行用）。
fn middle_ellipsis(s: &str, max_chars: usize) -> String {
    let n = s.chars().count();
    if n <= max_chars || max_chars < 8 {
        return s.to_string();
    }
    // 偏尾：末段（文件名/末级目录）更有辨识度。
    let keep_tail = (max_chars * 3 / 5).max(10);
    let keep_head = max_chars.saturating_sub(keep_tail + 1);
    if keep_head < 3 {
        return head_ellipsis(s, max_chars);
    }
    let head: String = s.chars().take(keep_head).collect();
    let tail: String = s.chars().skip(n - keep_tail).collect();
    format!("{head}…{tail}")
}

/// 近似显示宽度：CJK/全角按 13px，ASCII 按 7.2px（13px 字号下的经验值）。
fn display_w(s: &str) -> f32 {
    s.chars()
        .map(|c| if (c as u32) > 0x2E80 { 13.0 } else { 7.2 })
        .sum()
}

/// 按可用像素裁剪名称：优先保留命中段，尾部省略；实在放不下再从头部收。
fn name_fit(pre: &str, hit: &str, post: &str, budget: f32) -> (String, String, String) {
    if display_w(pre) + display_w(hit) + display_w(post) <= budget {
        return (pre.to_string(), hit.to_string(), post.to_string());
    }
    const ELL: f32 = 7.2;
    // 1) 先收尾部，给命中段 + 头留空间。
    let mut room = budget - display_w(pre) - display_w(hit) - ELL;
    let mut post2 = String::new();
    for c in post.chars() {
        let w = if (c as u32) > 0x2E80 { 13.0 } else { 7.2 };
        if w > room {
            break;
        }
        room -= w;
        post2.push(c);
    }
    let post_out = if post2.chars().count() < post.chars().count() {
        format!("{post2}…")
    } else {
        post2
    };
    // 2) 头仍然超出 → 从头部收（保留尾，命中段继续保留）。
    let mut pre2 = pre.to_string();
    if display_w(&pre2) + display_w(hit) + display_w(&post_out) > budget {
        let room_head = (budget - display_w(hit) - display_w(&post_out)).max(0.0);
        pre2 = tail_ellipsis_fit(pre, room_head);
    }
    (pre2, hit.to_string(), post_out)
}

fn tail_ellipsis_fit(s: &str, room: f32) -> String {
    let budget = (room - 7.2).max(0.0);
    let mut acc = 0.0;
    let mut out: Vec<char> = Vec::new();
    for c in s.chars().rev() {
        let w = if (c as u32) > 0x2E80 { 13.0 } else { 7.2 };
        if acc + w > budget {
            break;
        }
        acc += w;
        out.push(c);
    }
    out.reverse();
    if out.len() < s.chars().count() {
        format!("…{}", out.into_iter().collect::<String>())
    } else {
        out.into_iter().collect()
    }
}

fn covering_name_hl(hl: &[(u32, u32)], text: &str) -> Option<(usize, usize)> {
    let n = text.chars().count();
    let mut start = u32::MAX;
    let mut end = 0u32;
    let mut any = false;
    for &(a, b) in hl {
        if b > a && (a as usize) < n {
            any = true;
            start = start.min(a);
            end = end.max(b);
        }
    }
    if any {
        Some((start as usize, (end as usize).min(n)))
    } else {
        None
    }
}

fn chars_split_name(text: &str, start: usize, end: usize) -> (String, String, String) {
    let mut pre = String::new();
    let mut hit = String::new();
    let mut post = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i < start {
            pre.push(ch);
        } else if i < end {
            hit.push(ch);
        } else {
            post.push(ch);
        }
    }
    (pre, hit, post)
}


/// 目录遍历得到的路径转成平台原生写法（Windows 统一反斜杠；Unix 原样）。
fn native_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        s.replace('/', "\\")
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

fn current_folder_candidate(dialog: isize) -> Option<Candidate> {
    if dialog == 0 {
        return None;
    }
    // 注入优先（最可靠），失败走 UIA ValuePattern 回退（对齐 WPF TryReadCurrentFolder）。
    #[cfg(not(target_os = "macos"))]
    let raw = clipx_filejump::inject::read_current_folder(dialog)
        .ok()
        .or_else(|| {
            fj_log("current_folder: inject failed, trying UIA");
            crate::win_popup::uia_dialog_folder(dialog)
        });
    // mac：dialog 是宿主 pid，面板目录走 AX（AXDocument / 「位置」弹出菜单）。
    #[cfg(target_os = "macos")]
    let raw = crate::mac_filejump::read_current_folder(dialog);
    match &raw {
        Some(r) => fj_log(&format!("current_folder: got {r}")),
        None => fj_log("current_folder: both inject+UIA failed"),
    }
    let raw = raw?;
    let norm = clipx_filejump::collectors::normalize_path(&raw)?;
    if !Path::new(&norm).is_dir() {
        return None;
    }
    Some(Candidate {
        path: norm,
        alias: None,
        source: CandidateSource::Current,
        is_file: false,
    name_hl: Vec::new(),
    })
}

/// 对话框刚弹出的瞬间，地址栏可能仍是「上次保存目录」；短延迟复读一次，取稳定的那个。
fn current_folder_candidate_settled(dialog: isize) -> Option<Candidate> {
    let first = current_folder_candidate(dialog);
    std::thread::sleep(Duration::from_millis(90));
    let second = current_folder_candidate(dialog);
    let same = match (&first, &second) {
        (Some(a), Some(b)) => clipx_filejump::inject::paths_equal(&a.path, &b.path),
        _ => false,
    };
    if same {
        first
    } else {
        second.or(first)
    }
}

/// 当前文件夹下一层子项（查询时插在「当前」后面、全盘 everything 前面）。
///
/// `include_files`：对话框意图是**选文件**时连文件一起搜；选文件夹时只搜子目录。
fn ext_allowed(path: &str, is_file: bool, file_exts: &[String]) -> bool {
    if !is_file || file_exts.is_empty() {
        return true;
    }
    let Some(ext) = std::path::Path::new(path).extension() else {
        return false;
    };
    let ext = ext.to_string_lossy().to_ascii_lowercase();
    file_exts.iter().any(|e| e == &ext)
}

fn list_child_items(
    folder: &str,
    query: &str,
    max: usize,
    include_files: bool,
    file_exts: &[String],
) -> Vec<Candidate> {
    let q = query.trim();
    if q.is_empty() || max == 0 {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir && !include_files {
            continue;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        if !clipx_core::pinyin::text_matches_query(&name, q) {
            continue;
        }
        let path = native_path(&ent.path());
        if !ext_allowed(&path, !is_dir, file_exts) {
            continue;
        }
        if out.len() >= max {
            break;
        }
        out.push(Candidate {
            path,
            alias: None,
            source: CandidateSource::Current,
            is_file: !is_dir,
        name_hl: Vec::new(),
        });
    }
    // 文件夹优先，再按路径字典序（对齐原 list_child_folders 排序习惯）。
    out.sort_by(|a, b| {
        b.is_folder()
            .cmp(&a.is_folder())
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    out.truncate(max);
    out
}

/// Everything 熔断：探测/查询失败后这段时间内直接跳过（毫秒 epoch）。
/// Everything IPC 不回复时，单次查询要白等 探测(250+180+180) + 800ms ≈ 1.4s，
/// 每个键都来一遍就是「打字卡好几秒」；熔断后恢复即时。
static EV_BREAKER_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// 超时是「慢」不是「死」：30s 熔断会让用户以为全盘检索消失。5s 足够躲连击。
const EV_BREAKER_MS: u64 = 5_000;

fn ev_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn ev_tripped() -> bool {
    ev_now_ms() < EV_BREAKER_UNTIL.load(std::sync::atomic::Ordering::Relaxed)
}

/// 查询是否走 findx 优先通道（纯函数，单测锁定）。
/// Everything 原生不支持拼音："mct" 这类纯 ASCII 拼音串在它那永远 0 召回；
/// 含 CJK 的串走 findx 也更稳（拼音+高亮一体）。路径/glob/`folder:` 表达式串
/// （含 `\ / : * ? "`）保持原引擎——那是 Everything 的语法主场。
fn needs_pinyin_first(q: &str) -> bool {
    let t = q.trim();
    if t.is_empty() {
        return false;
    }
    // 路径/glob/表达式串优先排除——那是 Everything 的语法主场
    //（含 `folder:` 这类前缀；中文标题里冒号常见，不能让 CJK 分支抢先）。
    if t.chars().any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"')) {
        return false;
    }
    if t.chars().any(|c| !c.is_ascii()) {
        return true;
    }
    t.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
}

/// 外部索引查询。返回 `(命中, 引擎是否可用)`。
///
/// `engine_ok == false` 表示**没有任何索引结果可信**（服务没跑 / 熔断中）：
/// 调用方据此决定是否退到 [`deep_local_items`]。
///
/// 中文/拼音召回（listary #10）：FindX 私有协议带 `pinyin:true`，
/// Everything 原生不支持拼音（"mct" 搜不到「马春天」）。
/// `needs_pinyin_first` 为真且引擎是 Everything 时改走 findx 优先通道
/// （`clipx_everything::query`：findx 先答，缺席/失败 0 延迟回 Everything IPC），
/// 中文跳转召回率看齐 findx；其余查询保持用户所选引擎不变。
fn index_items(
    query: &str,
    max: usize,
    include_files: bool,
    file_exts: &[String],
    engine: clipx_everything::Engine,
) -> (Vec<Candidate>, bool) {
    let q = query.trim();
    if q.is_empty() || max == 0 {
        return (Vec::new(), false);
    }
    if ev_tripped() {
        return (Vec::new(), false);
    }
    // Everything IPC 实测单查 40-55ms（probe 独立进程 + 进程内一致）。
    // 400ms = 8 倍余量：足够吞掉偶发的大结果集抖动，又不会在真的挂掉时
    // 让用户多等一截。超时即熔断 5s，最坏每 5s 只赔 400ms。
    let timeout = Duration::from_millis(400);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let push_from = |res: clipx_everything::QueryResults,
                     seen: &mut std::collections::HashSet<String>,
                     out: &mut Vec<Candidate>| {
        for it in res.items {
            let is_dir = it.is_folder;
            if !include_files && !is_dir {
                continue;
            }
            if !ext_allowed(&it.full_path, !is_dir, file_exts) {
                continue;
            }
            // 注意：这里**禁止**做 Path::is_dir()/is_file() 文件系统校验——
            // Everything 结果含网络盘/已断开映射盘路径时，is_dir() 会阻塞到
            // SMB 超时（单条数秒），几十条 = 打字卡几十秒（2026-10-23 实证）。
            // 直接信任 it.is_folder；索引过期的代价只是点击后跳转失败（有回退）。
            if !seen.insert(it.full_path.to_lowercase()) {
                continue;
            }
            out.push(Candidate {
                path: it.full_path,
                alias: None,
                source: CandidateSource::Everything,
                is_file: !is_dir,
            name_hl: it.name_hl,
            });
            if out.len() >= max {
                break;
            }
        }
    };
    // 表达式按意图选，**一次查询搞定**（旧实现先 `folder:"q"` 再补一枪裸词，
    // 两次 500ms 超时叠加就是 1s+）：
    // - 选文件夹 + Everything → `folder:"q"`（folder: 只回文件夹，files=0）
    // - 选文件   → 裸词（文件+文件夹都回，`include_files` 决定要不要丢文件）
    // - FindX    → 恒裸词：它的私有协议只认关键词，`folder:` 会被当普通文本。
    let expr = if include_files || engine == clipx_everything::Engine::FindX {
        q.to_string()
    } else {
        clipx_everything::search::build_folder_search(q)
    };
    // 裸词 + 需拼音 → findx 优先（缺席 0 延迟回 Everything，见函数头注释）。
    // folder: 表达式（Everything 专属语法）与路径/glob 串保持原引擎。
    let bare_word = include_files || engine == clipx_everything::Engine::FindX;
    let res = if bare_word
        && engine == clipx_everything::Engine::Everything
        && needs_pinyin_first(q)
    {
        fj_log(&format!("ev: pinyin-shaped {q:?} → findx-first"));
        clipx_everything::query(&expr, 50, timeout)
    } else {
        // 保持所选引擎；FindX 引擎本来就是 findx 优先。
        clipx_everything::query_engine(engine, &expr, 50, timeout)
    };
    match res {
        Ok(res) => {
            push_from(res, &mut seen, &mut out);
            (out, true)
        }
        Err(e) => {
            // 服务不通就别再补第二枪（每枪 1s+），直接熔断。
            EV_BREAKER_UNTIL.store(
                ev_now_ms() + EV_BREAKER_MS,
                std::sync::atomic::Ordering::Relaxed,
            );
            fj_log(&format!(
                "ev: engine={} err={e:?} → breaker {EV_BREAKER_MS}ms",
                engine.as_setting()
            ));
            (out, false)
        }
    }
}

/// 内置目录递归：**没有任何索引服务可用时的退路**。
///
/// 从对话框当前目录向下 BFS，深度上限 3、访问节点上限 4000、耗时预算 600ms，
/// 命中即收（最多 `max` 条）。跳过符号链接与几个必然巨大的目录，避免一次
/// 搜索把 IO 占满。命中判定复用 `clipx_core::pinyin::text_matches_query`，
/// 所以 `mct` 也能匹配「马春天」——和当前目录一层检索口径一致。
fn deep_local_items(
    folder: &str,
    query: &str,
    max: usize,
    include_files: bool,
    file_exts: &[String],
) -> Vec<Candidate> {
    use std::time::Instant;
    const MAX_DEPTH: usize = 3;
    const MAX_VISIT: usize = 4000;
    const BUDGET: Duration = Duration::from_millis(300);
    /// 这些目录进去只会拖时间：版本库内部、依赖树、回收站、系统卷影。
    const SKIP: &[&str] = &[
        ".git",
        ".svn",
        ".hg",
        "node_modules",
        "target",
        "$recycle.bin",
        "system volume information",
    ];
    let q = query.trim();
    if q.is_empty() || max == 0 {
        return Vec::new();
    }
    let t0 = Instant::now();
    let mut out = Vec::new();
    let mut visited = 0usize;
    let mut queue: std::collections::VecDeque<(String, usize)> =
        std::collections::VecDeque::new();
    queue.push_back((folder.to_string(), 0));
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        if out.len() >= max || visited >= MAX_VISIT || t0.elapsed() > BUDGET {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            visited += 1;
            if visited > MAX_VISIT || t0.elapsed() > BUDGET {
                break 'walk;
            }
            let Ok(ft) = ent.file_type() else { continue };
            // 符号链接/联接点不追：防环，也防跨盘。
            if ft.is_symlink() {
                continue;
            }
            let is_dir = ft.is_dir();
            let name = ent.file_name().to_string_lossy().into_owned();
            if is_dir && depth < MAX_DEPTH && !SKIP.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                queue.push_back((ent.path().to_string_lossy().into_owned(), depth + 1));
            }
            if !is_dir && !include_files {
                continue;
            }
            if !clipx_core::pinyin::text_matches_query(&name, q) {
                continue;
            }
            let path = native_path(&ent.path());
            if !ext_allowed(&path, !is_dir, file_exts) {
                continue;
            }
            out.push(Candidate {
                path,
                alias: None,
                source: CandidateSource::Local,
                is_file: !is_dir,
            name_hl: Vec::new(),
            });
            if out.len() >= max {
                break 'walk;
            }
        }
    }
    out
}

// ================= 后台采集 =================

pub struct CollectReq {
    pub gen: u64,
    pub query: String,
    pub favorites: Vec<crate::settings::FolderFavorite>,
    pub recent: Vec<String>,
    pub everything_enabled: bool,
    /// 全盘检索用哪个索引引擎（Everything / FindX）。
    pub engine: clipx_everything::Engine,
    pub dialog: isize,
    /// 选文件对话框 → true（子项/Everything 连文件一起收）。
    pub include_files: bool,
    /// 上次对话框目录（settings.filejump_last）：与之相同的读数降级为「上次」，不冒充「当前」。
    pub last_folder: String,
    /// 用户是否已在对话框内移动过（false = 首次读数，视为记忆目录）。
    pub folder_settled: bool,
    /// 对话框「文件类型」下拉解析出的扩展名（小写、无点）。空 = 不过滤。
    pub file_exts: Vec<String>,
}

pub fn spawn_collect(
    tx: Sender<AppEvt>,
    gate: clipx_core::ClipboardGate,
    req: CollectReq,
) {
    std::thread::Builder::new()
        .name("clipx-fj-collect".into())
        .spawn(move || {
            let t0 = std::time::Instant::now();
            // 规则（最终版）：
            //   未手动跳转前：对话框读数 = 宿主记忆目录 → 只算「上次」；
            //                 「当前」用唯一那台资源管理器的目录（管理器）。
            //   手动跳转后：读数就是「当前」。
            // 读数原样保留（source=Current），「当前/上次」的判定放到 merge 之后：
            // 读数 == 资源管理器目录，或用户手动移动过，才认「当前」。
            let read = current_folder_candidate_settled(req.dialog);
            let current = read;
            let last_ok = !req.last_folder.is_empty()
                && std::path::Path::new(&req.last_folder).is_dir();
            let t_dir = t0.elapsed();
            let children = current
                .as_ref()
                .map(|c| list_child_items(&c.path, &req.query, 20, req.include_files, &req.file_exts))
                .unwrap_or_default();
            let t_children = t0.elapsed();
            #[cfg(not(target_os = "macos"))]
            let collected = clipx_filejump::collectors::collect(Some(&gate));
            // mac：「管理器」= Finder 各窗口当前目录（AXDocument）。
            #[cfg(target_os = "macos")]
            let collected: Vec<Candidate> = {
                let _ = &gate;
                crate::mac_filejump::finder_folders()
                    .iter()
                    .map(|p| Candidate::manager(p))
                    .collect()
            };
            let t_collect = t0.elapsed();
            let cur_path = current.as_ref().map(|c| c.path.clone());
            let mut groups = vec![
                current.into_iter().collect::<Vec<_>>(),
                children,
                collected,
                fav_candidates(&req.favorites),
                recent_candidates(&req.recent),
            ];
            if req.everything_enabled && !req.query.trim().is_empty() {
                let (ev, engine_ok) = index_items(&req.query, 20, req.include_files, &req.file_exts, req.engine);
                groups.push(ev);
                // 索引服务不可用 → 内置递归兜底（否则「都没装」时全盘一片空白）。
                if !engine_ok {
                    if let Some(f) = cur_path.as_deref() {
                        let deep = deep_local_items(f, &req.query, 20, req.include_files, &req.file_exts);
                        fj_log(&format!(
                            "collect: engine={} unavailable → local deep n={}",
                            req.engine.as_setting(),
                            deep.len()
                        ));
                        groups.push(deep);
                    }
                }
            }
            let n_children = groups.get(1).map(|g| g.len()).unwrap_or(0);
            // 管理器（资源管理器）候选：合并去重会挤掉同路径的，先记下来。
            let manager_paths: Vec<String> = groups
                .get(2)
                .map(|g| {
                    g.iter()
                        .filter(|c| c.source == CandidateSource::Manager)
                        .map(|c| c.path.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut items = clipx_filejump::collectors::merge_candidates(groups);
            // 读数可信 = 用户手动移动过，或读数就是某台资源管理器目录；
            // 否则（首次打开、宿主记忆目录）只算「上次」。
            let read_path = items
                .iter()
                .find(|c| c.source == CandidateSource::Current)
                .map(|c| c.path.clone());
            let read_trusted = req.folder_settled
                || read_path
                    .as_ref()
                    .map(|p| {
                        // 就是资源管理器目录，或就是我们记录的「上次保存目录」：可信。
                        manager_paths
                            .iter()
                            .any(|m| clipx_filejump::inject::paths_equal(m, p))
                            || (last_ok
                                && clipx_filejump::inject::paths_equal(&req.last_folder, p))
                    })
                    .unwrap_or(false);
            if !read_trusted {
                for c in items.iter_mut() {
                    if c.source == CandidateSource::Current {
                        c.source = CandidateSource::Last;
                    }
                }
            }
            if items
                .iter()
                .any(|c| c.source == CandidateSource::Current)
            {
                // 「当前」已定：同路径的管理器行去重（否则一行当前 + 一行管理器）。
                let cur_path = items
                    .iter()
                    .find(|c| c.source == CandidateSource::Current)
                    .map(|c| c.path.clone())
                    .unwrap_or_default();
                items.retain(|c| {
                    c.source != CandidateSource::Manager
                        || !clipx_filejump::inject::paths_equal(&c.path, &cur_path)
                });
            } else if let Some(mpos) = items
                .iter()
                .position(|c| c.source == CandidateSource::Manager)
            {
                // 没有可信「当前」：管理器目录顶上，置顶。
                let mut m = items.remove(mpos);
                m.source = CandidateSource::Current;
                items.insert(0, m);
            } else if last_ok
                && !items
                    .iter()
                    .any(|c| clipx_filejump::inject::paths_equal(&c.path, &req.last_folder))
            {
                // 既没有读数也没有管理器：上次保存目录兜底当「当前」（用户认可的目录）。
                items.push(Candidate {
                    path: req.last_folder.clone(),
                    alias: None,
                    source: CandidateSource::Current,
                    is_file: false,
                    name_hl: Vec::new(),
                });
            }
            fj_log(&format!(
                "collect: dir={:?} children={:?}({}) collectors={:?} total={:?} n={}",
                t_dir,
                t_children,
                n_children,
                t_collect,
                t0.elapsed(),
                items.len()
            ));
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::FILEJUMP_ID,
                payload: crate::plugin::PluginPayload::FjCollected { gen: req.gen, items },
            });
        })
        .ok();
}

/// 已派发的查询代际。每次派发即自增，worker 拿它判断手上的活是否已被顶掉。
static EV_QUERY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 一次待执行的打字查询。
struct PendingEv {
    tx: Sender<AppEvt>,
    gen: u64,
    query: String,
    dialog: isize,
    everything_enabled: bool,
    include_files: bool,
    file_exts: Vec<String>,
    engine: clipx_everything::Engine,
    folder: Option<String>,
}

/// 打字查询的常驻工作线程槽位（只存**最新**一份请求）。
///
/// 旧实现是「每次按键 spawn 一个线程，进去先 `sleep(150ms)` 防抖」：
/// 150ms 是**白等**，实测日志里每个字符的 `dir_read` 恰好都是 150.0ms —
/// 真正的读目录只花 0.2ms。连打十个字 = 十个线程各自睡 150ms，
/// Everything 单查才 40-55ms，却被这段睡眠拖成「打字一顿一顿」。
///
/// 现在只有一个 worker：派发方把最新请求覆盖进槽位并唤醒，worker 干完手上
/// 的活立刻取走最新那份；被覆盖掉的中间态请求根本不会执行。既没有固定
/// 延迟，又天然合并连击，也不会堆线程。
static EV_SLOT: std::sync::Mutex<Option<PendingEv>> = std::sync::Mutex::new(None);
static EV_WAKE: std::sync::Condvar = std::sync::Condvar::new();
static EV_WORKER: std::sync::Once = std::sync::Once::new();

/// worker 主循环：取最新请求 → 执行 → 再取。
fn ev_worker_loop() {
    loop {
        let req = {
            let mut slot = match EV_SLOT.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if let Some(r) = slot.take() {
                    break r;
                }
                slot = match EV_WAKE.wait(slot) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };
        run_ev_query(req);
    }
}

/// 执行一次打字查询：本地子项先上屏，再补全盘索引。
fn run_ev_query(req: PendingEv) {
    let PendingEv {
        tx,
        gen,
        query,
        dialog,
        everything_enabled,
        include_files,
        file_exts,
        engine,
        folder,
    } = req;
    let stale = || EV_QUERY_GEN.load(Ordering::SeqCst) != gen;

    // 排队期间已经被更新的按键顶掉 → 直接放弃，一个字节都不读。
    if stale() || query.trim().is_empty() {
        return;
    }
    let t0 = Instant::now();
    // 目录用缓存值；没有缓存（首次）才现读。
    let current_folder = match folder {
        Some(f) => Some(f),
        None => current_folder_candidate(dialog).map(|c| c.path),
    };
    let items = current_folder
        .as_deref()
        .map(|f| list_child_items(f, &query, 20, include_files, &file_exts))
        .unwrap_or_default();
    fj_log(&format!(
        "ev: q={query:?} local={:?} n_local={} folder={:?}",
        t0.elapsed(),
        items.len(),
        current_folder
    ));
    // ① 本地结果先上屏（当前目录命中立刻可见）。
    let _ = tx.send(AppEvt::PluginEvt {
        plugin: crate::plugin::FILEJUMP_ID,
        payload: crate::plugin::PluginPayload::FjEvResults { gen, items },
    });
    if !everything_enabled || stale() {
        return;
    }
    // ② 全盘索引是补充，慢/挂都不该拖住本地结果。
    let ev = index_items(&query, 20, include_files, &file_exts, engine);
    fj_log(&format!(
        "ev: engine={} avail={} n_ev={} total={:?}",
        engine.as_setting(),
        ev.1,
        ev.0.len(),
        t0.elapsed()
    ));
    if ev.1 && !ev.0.is_empty() && !stale() {
        let _ = tx.send(AppEvt::PluginEvt {
            plugin: crate::plugin::FILEJUMP_ID,
            payload: crate::plugin::PluginPayload::FjEvResults {
                gen,
                items: ev.0,
            },
        });
        return;
    }
    // ②b 没有索引服务（Everything/FindX 都没跑）→ 内置递归兜底。
    if !ev.1 {
        if let Some(f) = current_folder.as_deref() {
            let deep = deep_local_items(f, &query, 20, include_files, &file_exts);
            fj_log(&format!("ev: local-deep n={} total={:?}", deep.len(), t0.elapsed()));
            if !deep.is_empty() && !stale() {
                let _ = tx.send(AppEvt::PluginEvt {
                    plugin: crate::plugin::FILEJUMP_ID,
                    payload: crate::plugin::PluginPayload::FjEvResults {
                        gen,
                        items: deep,
                    },
                });
            }
        }
    }
}

/// 打字后：当前文件夹子项 +（可选）Everything 全盘补充。
/// `include_files`：选文件对话框连文件一起搜。
pub fn spawn_ev_query(
    tx: Sender<AppEvt>,
    gen: u64,
    query: String,
    dialog: isize,
    everything_enabled: bool,
    include_files: bool,
    file_exts: Vec<String>,
    engine: clipx_everything::Engine,
    // 已知的对话框当前目录（poll tick 维护）。`None` 时才现读一次。
    // 为什么不在查询线程里每键都读：读目录要往宿主进程 CreateRemoteThread
    // 注入 DLL（会挂起目标线程），每敲一个字符注入一次会让文件对话框
    // 本身一顿一顿的（用户报「经常很卡顿」）。
    folder: Option<String>,
) {
    EV_QUERY_GEN.store(gen, Ordering::SeqCst);
    // 首次派发时拉起常驻 worker；之后只投递，不再创建线程。
    EV_WORKER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("clipx-fj-ev".into())
            .spawn(ev_worker_loop);
    });
    let mut slot = match EV_SLOT.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    // 覆盖式投递：上一份没开工就被这份顶掉（连击天然合并）。
    *slot = Some(PendingEv {
        tx,
        gen,
        query,
        dialog,
        everything_enabled,
        include_files,
        file_exts,
        engine,
        folder,
    });
    drop(slot);
    EV_WAKE.notify_one();
}

/// 后台回读对话框当前目录（poll tick 调用，~700ms 一次），结果发
/// `PluginEvt/FjFolder`。绝不放在按键路径上。
pub fn spawn_folder_read(tx: Sender<AppEvt>, dialog: isize) {
    std::thread::Builder::new()
        .name("clipx-fj-folder".into())
        .spawn(move || {
            let folder = current_folder_candidate(dialog).map(|c| c.path);
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::FILEJUMP_ID,
                payload: crate::plugin::PluginPayload::FjFolder { dialog, folder },
            });
        })
        .ok();
}

// ================= 后台导航 =================

pub fn spawn_navigate(
    tx: Sender<AppEvt>,
    dialog: isize,
    kind: DialogKind,
    path: String,
    allow_inject: bool,
    gen: u64,
    is_file: bool,
) {
    std::thread::Builder::new()
        .name("clipx-fj-nav".into())
        .spawn(move || {
            let ok = if is_file {
                // 选文件对话框：跳父目录 → UIA 在列表里真选中 → 兜底填文件名框。
                locate_file(dialog, kind, &path, allow_inject)
            } else {
                #[cfg(target_os = "macos")]
                {
                    let _ = (kind, allow_inject);
                    crate::mac_filejump::navigate(dialog, &path)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    clipx_filejump::inject::navigate_to_folder(dialog, kind, &path, allow_inject)
                        .unwrap_or(false)
                }
            };
            let _ = tx.send(AppEvt::PluginEvt {
                plugin: crate::plugin::FILEJUMP_ID,
                payload: crate::plugin::PluginPayload::FjNavigated {
                    gen,
                    path,
                    ok,
                    is_file,
                },
            });
        })
        .ok();
}

/// 定位文件：父目录跳转 + 列表选中（UIA）/ 文件名框写入（兜底）。
/// mac：「前往文件夹」填文件路径时，面板会进入父目录并选中该文件，一步到位。
#[cfg(target_os = "macos")]
fn locate_file(dialog: isize, _kind: DialogKind, path: &str, _allow_inject: bool) -> bool {
    let ok = crate::mac_filejump::navigate(dialog, path);
    fj_log(&format!("locate(mac): ok={ok} path={path}"));
    ok
}

#[cfg(not(target_os = "macos"))]
fn locate_file(dialog: isize, kind: DialogKind, path: &str, allow_inject: bool) -> bool {
    let p = std::path::Path::new(path);
    let Some(parent) = p.parent() else {
        return false;
    };
    let parent_s = parent.to_string_lossy().to_string();
    let nav = clipx_filejump::inject::navigate_to_folder(dialog, kind, &parent_s, allow_inject)
        .unwrap_or(false);
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        return nav;
    }
    let t0 = std::time::Instant::now();
    let uia = crate::win_popup::uia_select_file(dialog, &name);
    // 文件名框也写上：列表选中 + 文件名一致，「打开」按钮必定可用。
    let set = clipx_filejump::inject::set_filename_in_dialog(dialog, &name);
    fj_log(&format!(
        "locate: nav={nav} uia={uia} set_filename={set} took={:?} path={path}",
        t0.elapsed()
    ));
    nav && (uia || set)
}

// ================= 前台轮询（自动弹出） =================

/// watcher 配置快照（设置保存时更新，轮询线程每轮读取）。
static WATCH_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static WATCH_AUTOPOPUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static WATCH_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn watch_set(enabled: bool, auto_popup: bool, delay_ms: u64) {
    use std::sync::atomic::Ordering;
    WATCH_ENABLED.store(enabled, Ordering::SeqCst);
    WATCH_AUTOPOPUP.store(auto_popup, Ordering::SeqCst);
    WATCH_DELAY_MS.store(delay_ms, Ordering::SeqCst);
}

/// 对话框前台轮询：400ms 一次；同一 hwnd 只触发一次，切走后重置。
/// 主弹窗/QF 可见时（VISIBLE 共享位）跳过，避免抢键路由。
/// 事件驱动（`fgwatch`）是主链，本函数是兜底（钩子漏事件/被摘时才靠它）。
pub fn spawn_watcher(tx: Sender<AppEvt>) {
    std::thread::Builder::new()
        .name("clipx-fj-watch".into())
        .spawn(move || {
            use std::sync::atomic::Ordering;
            let mut last_fired: isize = 0;
            loop {
                std::thread::sleep(Duration::from_millis(400));
                if !WATCH_ENABLED.load(Ordering::SeqCst)
                    || !WATCH_AUTOPOPUP.load(Ordering::SeqCst)
                {
                    continue;
                }
                if crate::keyboard_hook::is_visible() {
                    continue;
                }
                #[cfg(windows)]
                let found = clipx_filejump::dialog::win::resolve_from_foreground();
                #[cfg(target_os = "macos")]
                let found = crate::mac_filejump::resolve_from_foreground();
                #[cfg(not(any(windows, target_os = "macos")))]
                let found: Option<isize> = None;
                match found {
                    Some(d) if d != last_fired => {
                        last_fired = d;
                        // 延时内再确认一次前台仍是同一对话框（WPF ShowDelay 语义）。
                        let delay = WATCH_DELAY_MS.load(Ordering::SeqCst).max(80);
                        std::thread::sleep(Duration::from_millis(delay));
                        #[cfg(windows)]
                        let still = clipx_filejump::dialog::win::resolve_from_foreground() == Some(d);
                        #[cfg(target_os = "macos")]
                        let still = crate::mac_filejump::resolve_from_foreground() == Some(d);
                        #[cfg(not(any(windows, target_os = "macos")))]
                        let still = false;
                        if still && !crate::keyboard_hook::is_visible() {
                            let _ = tx.send(AppEvt::PluginEvt {
                                plugin: crate::plugin::FILEJUMP_ID,
                                payload: crate::plugin::PluginPayload::FjAuto(d),
                            });
                        }
                    }
                    None => {
                        last_fired = 0;
                    }
                    _ => {}
                }
            }
        })
        .ok();
}

// ================= WinEvent 实时跟随（对齐 WPF dock follow hooks） =================
//
// WPF 方案：全局 WinEvent 钩子（OUTOFCONTEXT|SKIPOWNPROCESS，pid/tid=0）
// 监听 MOVESIZE 范围 + LOCATIONCHANGE，按 DockEventBelongsToOwner 过滤
// （事件窗与 owner 同 root 且是 root 本体或 owner 本体），命中即重算 dock；
// 另有 OWNER DESTROY 钩子关窗 + 500ms timer 兜底。
// Rust 侧：独立线程泵消息（OUTOFCONTEXT 回调落在本线程），kill event 退出。
// 我们钩 LOCATIONCHANGE + DESTROY（MOVE/SIZE 由 LOCATIONCHANGE 覆盖；
// 焦点窃取抑制不需要——我们从不抢焦点），200ms tick 保留作兜底。
#[cfg(windows)]
mod follow {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::Mutex;

    use windows::Win32::Foundation::{HANDLE, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
    use windows::Win32::UI::Accessibility::{
        SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetAncestor, IsWindow, MsgWaitForMultipleObjects, PeekMessageW,
        TranslateMessage, GA_ROOT, MSG, PM_REMOVE, QS_ALLINPUT, EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_LOCATIONCHANGE,
    };

    use crate::logic::AppEvt;

    // WINEVENT_OUTOFCONTEXT=0x0000 | WINEVENT_SKIPOWNPROCESS=0x0002
    //（windows 0.59 未导出具名常量，此处按 SDK 原值定义）。
    const FLAGS: u32 = 0x0000 | 0x0002;

    static TX: Mutex<Option<std::sync::mpsc::Sender<AppEvt>>> = Mutex::new(None);
    static DLG: AtomicIsize = AtomicIsize::new(0);

    fn belongs(hwnd: HWND, dlg: HWND) -> bool {
        unsafe {
            if !IsWindow(Some(dlg)).as_bool() {
                return false;
            }
            let owner_root = GetAncestor(dlg, GA_ROOT);
            if owner_root.0.is_null() {
                return false;
            }
            let event_root = GetAncestor(hwnd, GA_ROOT);
            if event_root.0.is_null() || event_root != owner_root {
                return false;
            }
            hwnd == owner_root || hwnd == dlg
        }
    }

    unsafe extern "system" fn callback(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_obj: i32,
        _id_child: i32,
        _tid: u32,
        _time: u32,
    ) {
        let dlg_isize = DLG.load(Ordering::SeqCst);
        if dlg_isize == 0 || hwnd.0.is_null() {
            return;
        }
        let dlg = HWND(dlg_isize as *mut _);
        if event == EVENT_OBJECT_DESTROY {
            if hwnd == dlg {
                if let Some(tx) = TX.lock().unwrap().as_ref() {
                    let _ = tx.send(AppEvt::PluginEvt {
                        plugin: crate::plugin::FILEJUMP_ID,
                        payload: crate::plugin::PluginPayload::FjDialogGone,
                    });
                }
            }
            return;
        }
        if event == EVENT_OBJECT_LOCATIONCHANGE && belongs(hwnd, dlg) {
            if let Some(tx) = TX.lock().unwrap().as_ref() {
                let _ = tx.send(AppEvt::PluginEvt {
                    plugin: crate::plugin::FILEJUMP_ID,
                    payload: crate::plugin::PluginPayload::FjDialogMoved,
                });
            }
        }
    }

    /// 启动跟随线程，返回 kill event 句柄（存 isize）；hide 时 `stop`。
    pub fn spawn(tx: std::sync::mpsc::Sender<AppEvt>, dialog: isize) -> isize {
        let kill = unsafe {
            match CreateEventW(None, true, false, None) {
                Ok(h) => h,
                Err(_) => return 0,
            }
        };
        // HANDLE（*mut c_void）不是 Send：传原始值，线程内重建。
        let kill_val = kill.0 as isize;
        *TX.lock().unwrap() = Some(tx);
        DLG.store(dialog, Ordering::SeqCst);
        std::thread::Builder::new()
            .name("clipx-fj-follow".into())
            .spawn(move || unsafe {
                let kill = HANDLE(kill_val as *mut _);
                let h1 = SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(callback),
                    0,
                    0,
                    FLAGS,
                );
                let h2 = SetWinEventHook(
                    EVENT_OBJECT_DESTROY,
                    EVENT_OBJECT_DESTROY,
                    None,
                    Some(callback),
                    0,
                    0,
                    FLAGS,
                );
                loop {
                    let ret =
                        MsgWaitForMultipleObjects(Some(&[kill]), false, INFINITE, QS_ALLINPUT);
                    if ret == WAIT_OBJECT_0 {
                        break;
                    }
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if !h1.0.is_null() {
                    let _ = UnhookWinEvent(h1);
                }
                if !h2.0.is_null() {
                    let _ = UnhookWinEvent(h2);
                }
                let _ = windows::Win32::Foundation::CloseHandle(kill);
            })
            .ok();
        kill_val
    }

    pub fn stop(kill_isize: isize) {
        if kill_isize == 0 {
            return;
        }
        unsafe {
            let _ = SetEvent(HANDLE(kill_isize as *mut _));
        }
    }
}

// ================= 前台事件主链（listary §5.2：事件驱动代替轮询） =================
//
// 400ms 轮询（`spawn_watcher`）降级为兜底：WinEvent 漏事件/钩子被摘时才靠它。
// 主链：EVENT_SYSTEM_FOREGROUND（OUTOFCONTEXT，SKIPOWNPROCESS，自家弹窗不扰）
// → 前景是对话框 → 延时复核（WPF ShowDelay 语义）→ 仍是同一框 → FjAuto。
// EVENT_OBJECT_CREATE 不同步（ tooltip/menu 高频创建，逐个查类名太贵；
// 漏网的非前台框由轮询兜底）。
// 回调里直接做延时复核（前台切换是低频事件，80ms+ 阻塞无妨）；
// `fj_on_auto` 幂等（已可见直接吞），事件与轮询双发也不会弹两次。
#[cfg(windows)]
mod fgwatch {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::Mutex;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::INFINITE;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_SYSTEM_FOREGROUND, MsgWaitForMultipleObjects, PeekMessageW,
        TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
    };

    // WINEVENT_OUTOFCONTEXT=0x0000 | WINEVENT_SKIPOWNPROCESS=0x0002
    //（windows 0.59 未导出具名常量，此处按 SDK 原值定义，与 follow 同口径）。
    const FLAGS: u32 = 0x0000 | 0x0002;

    static TX: Mutex<Option<std::sync::mpsc::Sender<crate::logic::AppEvt>>> =
        Mutex::new(None);
    static LAST: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn callback(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_obj: i32,
        _id_child: i32,
        _tid: u32,
        _time: u32,
    ) {
        if event != EVENT_SYSTEM_FOREGROUND || hwnd.0.is_null() {
            return;
        }
        if crate::keyboard_hook::is_visible() {
            return;
        }
        let found = clipx_filejump::dialog::win::resolve_from_foreground();
        match found {
            Some(d) if d != LAST.load(Ordering::SeqCst) => {
                LAST.store(d, Ordering::SeqCst);
                // 延时内再确认一次前台仍是同一对话框（WPF ShowDelay 语义）。
                let delay = super::WATCH_DELAY_MS.load(Ordering::SeqCst).max(80);
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let still =
                    clipx_filejump::dialog::win::resolve_from_foreground() == Some(d);
                if still && !crate::keyboard_hook::is_visible() {
                    if let Some(tx) = TX.lock().unwrap().as_ref() {
                        let _ = tx.send(crate::logic::AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjAuto(d),
                        });
                    }
                }
            }
            None => {
                LAST.store(0, Ordering::SeqCst);
            }
            _ => {}
        }
    }

    /// 启动前台事件线程（常驻，进程退出即止）。非 Windows 由调用方守门。
    pub fn spawn(tx: std::sync::mpsc::Sender<crate::logic::AppEvt>) {
        *TX.lock().unwrap() = Some(tx);
        std::thread::Builder::new()
            .name("clipx-fj-fgwatch".into())
            .spawn(move || unsafe {
                let _hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(callback),
                    0,
                    0,
                    FLAGS,
                );
                // 常驻泵：进程退出即止（钩子随线程销毁自动摘）。
                loop {
                    // 无句柄版：消息到达即返回，只泵不退。
                    let _ =
                        MsgWaitForMultipleObjects(None, false, INFINITE, QS_ALLINPUT);
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .ok();
    }
}

/// 启动前台事件主链（常驻线程；非 Windows 直接返回）。
pub fn fgwatch_spawn(tx: Sender<AppEvt>) {
    #[cfg(windows)]
    {
        fgwatch::spawn(tx);
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
    }
}

/// mac 跟随：没有 WinEvent，按 120ms 轮询面板矩形；变了发 Moved，面板没了发 Gone。
/// kill 句柄是代际号：`follow_stop` 换代后旧线程下一轮自行退出。
#[cfg(target_os = "macos")]
mod follow_mac {
    use std::sync::atomic::{AtomicIsize, Ordering};

    use crate::logic::AppEvt;

    static GEN: AtomicIsize = AtomicIsize::new(0);

    pub fn spawn(tx: std::sync::mpsc::Sender<AppEvt>, dialog: isize) -> isize {
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        std::thread::Builder::new()
            .name("clipx-fj-follow".into())
            .spawn(move || {
                let mut last = crate::mac_filejump::panel_rect(dialog);
                let mut misses = 0u32;
                while GEN.load(Ordering::SeqCst) == gen {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    if GEN.load(Ordering::SeqCst) != gen {
                        break;
                    }
                    if !crate::mac_filejump::panel_alive(dialog) {
                        // 连续两轮不在才算关闭：AX 偶发超时不该把浮层收掉。
                        misses += 1;
                        if misses >= 2 {
                            let _ = tx.send(AppEvt::PluginEvt {
                                plugin: crate::plugin::FILEJUMP_ID,
                                payload: crate::plugin::PluginPayload::FjDialogGone,
                            });
                            break;
                        }
                        continue;
                    }
                    misses = 0;
                    let now = crate::mac_filejump::panel_rect(dialog);
                    if now.is_some() && now != last {
                        last = now;
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjDialogMoved,
                        });
                    }
                }
            })
            .ok();
        gen
    }

    pub fn stop(kill: isize) {
        let _ = GEN.compare_exchange(kill, kill + 1, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// 启动 WinEvent 跟随线程（dialog=0 时不启动）；返回 kill 句柄。
pub fn follow_spawn(tx: Sender<AppEvt>, dialog: isize) -> isize {
    #[cfg(windows)]
    {
        if dialog == 0 {
            return 0;
        }
        follow::spawn(tx, dialog)
    }
    #[cfg(target_os = "macos")]
    {
        if dialog == 0 {
            return 0;
        }
        follow_mac::spawn(tx, dialog)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (tx, dialog);
        0
    }
}

/// 停止跟随线程（hide 时调用；线程负责 unhook + 关闭句柄）。
pub fn follow_stop(kill: isize) {
    #[cfg(windows)]
    {
        follow::stop(kill);
    }
    #[cfg(target_os = "macos")]
    {
        if kill != 0 {
            follow_mac::stop(kill);
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = kill;
    }
}

// ================= 设置持久化（收藏/最近） =================

pub fn persist_lists(
    path: &Path,
    favs: &[crate::settings::FolderFavorite],
    recent: &[String],
    recent_max: usize,
) {
    let mut s: Settings = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    s.filejump_favorites = favs.to_vec();
    let mut r = recent.to_vec();
    r.truncate(recent_max.max(1));
    s.filejump_recent = r;
    let _ = settings::save(path, &s);
}

pub fn push_recent(path: &Path, recent: &mut Vec<String>, dir: &str, recent_max: usize) {
    recent.retain(|p| p.to_lowercase() != dir.to_lowercase());
    recent.insert(0, dir.to_string());
    recent.truncate(recent_max.max(1));
    let favs: Vec<crate::settings::FolderFavorite> = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .map(|s| s.filejump_favorites)
        .unwrap_or_default();
    persist_lists(path, &favs, recent, recent_max);
}

// ================= UI 推送 =================

#[allow(clippy::too_many_arguments)]
/// GPUI 浮层的一行（三段式高亮已经切好）。
pub struct FjRowVm {
    pub index_label: String,
    pub name_pre: String,
    pub name_hit: String,
    pub name_post: String,
    /// 来源标签（右端两端对齐）。
    pub label: String,
    pub sub_pre: String,
    pub sub_hit: String,
    pub sub_post: String,
    #[allow(dead_code)]
    pub source_kind: i32,
}

pub struct FjFrame {
    pub show: bool,
    pub dialog: isize,
    pub dark: bool,
    /// 与主弹窗同一套全局材质（settings.ui_material == Glass）。
    pub glass: bool,
    pub rows: Vec<FjRowVm>,
    pub selected: i32,
    pub first_visible: i32,
    pub title: String,
    pub search: String,
    /// 行右键菜单。
    pub menu_open: bool,
    pub menu_index: i32,
    pub menu_is_fav: bool,
    pub count: String,
    pub hint: String,
    pub win_w: f32,
    pub win_h: f32,
}

pub enum FjMsg {
    Frame(Box<FjFrame>),
    Hide,
}

static FJ_TX: std::sync::OnceLock<std::sync::mpsc::Sender<FjMsg>> = std::sync::OnceLock::new();

pub fn install_fj_sender(tx: std::sync::mpsc::Sender<FjMsg>) -> bool {
    FJ_TX.set(tx).is_ok()
}

fn publish_fj(msg: FjMsg) -> bool {
    match FJ_TX.get() {
        Some(tx) => tx.send(msg).is_ok(),
        None => false,
    }
}

pub fn follow_mouse() -> bool {
    FOLLOW_MOUSE.load(Ordering::SeqCst)
}

/// 推一帧给 GPUI 浮层。`show=false` 只更新数据（尺寸/内容），不动显隐。
pub fn push_fj(st: &FjState, show: bool, anchor_dialog: isize, dark: bool, glass: bool) {
    // 只对可视窗口算高亮：滚动时还会重推，不会丢。
    let vis_lo = st.first_visible;
    let vis_hi = st.first_visible + PAGE + 1;
    let ql = st.query.to_lowercase();
    let rows: Vec<FjRowVm> = st
        .filtered
        .iter()
        .enumerate()
        .map(|(i, &idx)| {
            let c = &st.items[idx];
            let (name, parent) = split_display_name(&c.path);
            let label = source_label(c.source);
            let visible = i >= vis_lo && i < vis_hi;
            // 文件名高亮：FindX 带回的 name_highlight 优先（混拼 mctian 本地算不出），
            // 否则回退 split_hit（字面 / 本地拼音 blob）。
            let (mut name_pre, name_hit, mut name_post) = if visible {
                let (pre, hit, post) = if let Some((s, e)) =
                    covering_name_hl(&c.name_hl, &name)
                {
                    chars_split_name(&name, s, e)
                } else {
                    crate::logic::split_hit(&name, &ql)
                };
                // 可用宽度：窗宽 - 列表内边距 - 行内边距 - 序号 - gap。
                name_fit(&pre, &hit, &post, 282.0)
            } else {
                (String::new(), String::new(), name.clone())
            };
            if name_pre.is_empty() && name_hit.is_empty() && name_post.is_empty() {
                name_post = name.clone();
            }
            // 路径副行：中间压缩 + 来源标签；高亮留给文件名，路径不再二次切。
            let path_shown = if parent.is_empty() {
                middle_ellipsis(&c.path, 40)
            } else {
                middle_ellipsis(&parent, 40)
            };
            // 副行：路径（左）+ 标签（右），UI 两端对齐。
            let (sub_pre, sub_hit, sub_post) = if visible {
                (path_shown, String::new(), String::new())
            } else {
                (String::new(), String::new(), path_shown)
            };
            FjRowVm {
                index_label: {
                    let rel = i as i32 - st.first_visible as i32 + 1;
                    if (1..=9).contains(&rel) {
                        rel.to_string()
                    } else {
                        String::new()
                    }
                },
                name_pre,
                name_hit,
                name_post,
                label: label.to_string(),
                sub_pre,
                sub_hit,
                sub_post,
                source_kind: source_kind(c.source),
            }
        })
        .collect();
    #[cfg(debug_assertions)]
    if st.query.trim().is_empty() {
        let dump: Vec<String> = rows
            .iter()
            .take(9)
            .enumerate()
            .map(|(i, r)| {
                format!(
                    "{}[{}]{}{}{} | {}",
                    i + 1,
                    r.label,
                    r.name_pre,
                    r.name_hit,
                    r.name_post,
                    r.sub_pre
                )
            })
            .collect();
        let line = format!("frame: q={:?} {}", st.query, dump.join(" ; "));
        static LAST_FRAME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        let changed = {
            let mut g = LAST_FRAME.lock().unwrap_or_else(|p| p.into_inner());
            if g.as_deref() == Some(line.as_str()) {
                false
            } else {
                *g = Some(line.clone());
                true
            }
        };
        if changed {
            fj_log(&line);
        }
    }
    let n = st.filtered.len();
    let title = if st.global_mode {
        "跳转到文件夹（全局）"
    } else if matches!(st.intent, DialogIntent::Files) {
        "跳转 / 定位文件"
    } else {
        "跳转到文件夹"
    };
    let shown = n.min(PAGE).max(1) as f32;
    let h = (fj_chrome(&st.query) + shown * FJ_ROW_H).clamp(FJ_MIN_H, FJ_MAX_H);
    let hint = if st.navigating {
        "正在跳转…".to_string()
    } else if st.hint.is_empty() {
        "↑↓ 选择 · ←→ 翻页 · Enter 跳转 · Ctrl+P 收藏 · Del 移除 · Esc 关闭"
            .to_string()
    } else {
        st.hint.clone()
    };
    let frame = FjFrame {
        show,
        dialog: anchor_dialog,
        dark,
        glass,
        rows,
        selected: st.selected as i32,
        first_visible: st.first_visible as i32,
        title: title.to_string(),
        search: st.query.clone(),
        menu_open: st.menu_open,
        menu_index: st.menu_index as i32,
        menu_is_fav: st.menu_is_fav,
        count: format!("{n} 个"),
        hint,
        win_w: FJ_W,
        win_h: h,
    };
    let _ = publish_fj(FjMsg::Frame(Box::new(frame)));
}

pub fn hide_fj() {
    #[cfg(any(windows, target_os = "macos"))]
    crate::mouse_hook::FJ_HWND.store(0, std::sync::atomic::Ordering::SeqCst);
    let _ = publish_fj(FjMsg::Hide);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinyin_shaped_queries_prefer_findx() {
        // 拼音串/中文串 → findx 优先（Everything 原生无拼音）。
        assert!(needs_pinyin_first("mct"));
        assert!(needs_pinyin_first("zhangsan"));
        assert!(needs_pinyin_first("马春天"));
        assert!(needs_pinyin_first("ai edu"));
        // 路径/glob/表达式串 → 保持原引擎（Everything 语法主场）。
        assert!(!needs_pinyin_first(""));
        assert!(!needs_pinyin_first("   "));
        assert!(!needs_pinyin_first(r"C:\Windows"));
        assert!(!needs_pinyin_first("*.pdf"));
        assert!(!needs_pinyin_first("folder:报告"));
        assert!(!needs_pinyin_first("a:b"));
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        // 每个测试独立目录：并行跑时共用同一路径会互相删除（曾经 flaky）。
        let dir = std::env::temp_dir().join(format!("clipx-fj-child-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dept-data")).unwrap();
        std::fs::create_dir_all(dir.join("readme")).unwrap();
        std::fs::write(dir.join("01_题库试题数据.xlsx"), b"x").unwrap();
        std::fs::write(dir.join("dept-notes.txt"), b"x").unwrap();
        dir
    }

    /// 无索引服务时的退路：能下钻到第 3 层，但不越过预算继续深挖。
    #[test]
    fn deep_local_walks_subdirs_up_to_depth_three() {
        let dir = scratch_dir("deep");
        let lvl3 = dir.join("a").join("b").join("c");
        std::fs::create_dir_all(&lvl3).unwrap();
        std::fs::write(lvl3.join("deep-target.txt"), b"x").unwrap();
        let lvl4 = lvl3.join("d");
        std::fs::create_dir_all(&lvl4).unwrap();
        std::fs::write(lvl4.join("too-deep-target.txt"), b"x").unwrap();

        let hits = deep_local_items(dir.to_str().unwrap(), "deep-target", 20, true, &[]);
        assert!(
            hits.iter().any(|c| c.path.ends_with("deep-target.txt")),
            "第 3 层应命中，got {:?}",
            hits.iter().map(|c| &c.path).collect::<Vec<_>>()
        );
        assert!(
            !hits.iter().any(|c| c.path.contains("too-deep-target")),
            "第 4 层不该被遍历"
        );
        assert!(hits.iter().all(|c| c.source == CandidateSource::Local));
    }

    /// 选文件夹框（include_files=false）递归时只回目录，不回文件。
    #[test]
    fn deep_local_honours_folder_only_intent() {
        let dir = scratch_dir("deepfolders");
        let sub = dir.join("nested").join("目标目录");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("目标文件.txt"), b"x").unwrap();

        let hits = deep_local_items(dir.to_str().unwrap(), "目标", 20, false, &[]);
        assert!(hits.iter().all(|c| !c.is_file), "不应出现文件");
        assert!(
            hits.iter().any(|c| c.path.ends_with("目标目录")),
            "应命中子目录"
        );
    }

    #[test]
    fn display_name_splits_last_segment() {        assert_eq!(
            split_display_name(r"C:\Users\chaoj\Documents\wechat_files\machuntian\001_6626.mm"),
            (
                "001_6626.mm".to_string(),
                r"C:\Users\chaoj\Documents\wechat_files\machuntian".to_string()
            )
        );
        assert_eq!(
            split_display_name(r"C:\Users\chaoj\Desktop\新建文件夹\"),
            ("新建文件夹".to_string(), r"C:\Users\chaoj\Desktop".to_string())
        );
        // 盘符根不拆。
        assert_eq!(split_display_name(r"C:\"), (r"C:\".to_string(), String::new()));
    }

    #[test]
    fn middle_ellipsis_keeps_ends() {
        let p = "C:/users/chaoj/documents/xwechat_files/machuntian001/msg/a.pdf";
        let out = middle_ellipsis(p, 36);
        assert!(out.contains('…'), "{out}");
        assert!(out.starts_with("C:/users"), "{out}");
        assert!(out.ends_with("a.pdf"), "{out}");
        assert!(out.chars().count() <= 36, "{out}");
    }

    #[test]
    fn covering_name_hl_union() {
        let hl = vec![(3u32, 6u32)];
        assert_eq!(covering_name_hl(&hl, "xxx马春天yy"), Some((3, 6)));
        assert_eq!(covering_name_hl(&[], "abc"), None);
    }

    #[test]
    fn ellipsis_keeps_hit_context() {
        assert_eq!(tail_ellipsis("abcdefghij", 3), "…hij");
        assert_eq!(head_ellipsis("abcdefghij", 3), "abc…");
        assert_eq!(tail_ellipsis("ab", 3), "ab");
    }

    #[test]
    fn folders_intent_skips_files_and_matches_name() {
        let dir = scratch_dir("folders");
        let hits = list_child_items(&dir.to_string_lossy(), "dept", 10, false, &[]);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.to_lowercase().replace('/', "\\").ends_with("dept-data"));
        assert_eq!(hits[0].source, CandidateSource::Current);
        assert!(!hits[0].is_file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_intent_includes_files() {
        let dir = scratch_dir("files");
        let hits = list_child_items(&dir.to_string_lossy(), "dept", 10, true, &[]);
        // dept-data（目录）+ dept-notes.txt（文件）。
        assert_eq!(hits.len(), 2);
        assert!(hits[0].is_folder()); // 目录排前面
        assert!(hits[1].is_file);
        let xlsx = list_child_items(&dir.to_string_lossy(), "01", 10, true, &[]);
        assert_eq!(xlsx.len(), 1);
        assert!(xlsx[0].is_file);
        assert!(xlsx[0].path.ends_with("01_题库试题数据.xlsx"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
/// 拖动浮层（header 拖拽）：按 dx/dy 逻辑像素挪当前 HWND，不改尺寸/层级。
#[cfg(windows)]
pub fn drag_by(dx: f32, dy: f32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let raw = crate::mouse_hook::FJ_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as *mut std::ffi::c_void);
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let (_, (sx, sy)) = crate::win_popup::monitor_work_and_dpi(rc.left, rc.top);
        let x = rc.left + (dx as f64 * sx).round() as i32;
        let y = rc.top + (dy as f64 * sy).round() as i32;
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

#[cfg(not(windows))]
pub fn drag_by(_dx: f32, _dy: f32) {}
/// 自检：直接推一帧假数据（不依赖资源管理器对话框/热键）。
pub fn demo_show() {
    let mk = |label: &str, name: &str, sub: &str, hit: &str, idx: &str| {
        let (pre, h, post) = match name.find(hit) {
            Some(b) => (
                name[..b].to_string(),
                hit.to_string(),
                name[b + hit.len()..].to_string(),
            ),
            None => (String::new(), name.to_string(), String::new()),
        };
        FjRowVm {
            index_label: idx.to_string(),
            name_pre: pre,
            name_hit: h,
            name_post: post,
            label: label.to_string(),
            sub_pre: sub.to_string(),
            sub_hit: String::new(),
            sub_post: String::new(),
            source_kind: 1,
        }
    };
    let rows = vec![
        mk("收藏", "dev", "C:\\Users\\chaoj", "de", "1"),
        mk("收藏", "tools", "C:\\Users\\chaoj\\dev", "to", "2"),
        mk("最近", "Downloads", "C:\\Users\\chaoj", "Do", "3"),
        mk("管理器", "perfect", "C:\\Users\\chaoj\\OneDrive", "pe", "4"),
        mk("最近", "clipboardx-rs", "C:\\Users\\chaoj\\dev\\tools", "cl", "5"),
        mk("收藏", "Documents", "C:\\Users\\chaoj", "Do", "6"),
        mk("最近", "Desktop", "C:\\Users\\chaoj", "De", "7"),
        mk("管理器", "Pictures", "C:\\Users\\chaoj", "Pi", "8"),
    ];
    let n = rows.len();
    let frame = FjFrame {
        show: true,
        dialog: 0,
        dark: false,
        glass: false,
        rows,
        selected: 1,
        first_visible: 0,
        title: "跳转到文件夹".to_string(),
        search: "to".to_string(),
        menu_open: false,
        menu_index: 0,
        menu_is_fav: false,
        count: format!("{n} 个"),
        hint: "↑↓ 选择 · ←→ 翻页 · Enter 跳转 · Ctrl+P 收藏 · Del 移除 · Esc 关闭"
            .to_string(),
        win_w: FJ_W,
        win_h: fj_chrome("to") + FJ_ROW_H * n.min(PAGE) as f32,
    };
    let _ = publish_fj(FjMsg::Frame(Box::new(frame)));
}

/// 自检：收起（模拟 Esc / 选中后关闭）。
pub fn demo_hide() {
    hide_fj();
}
