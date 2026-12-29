//! macOS 文件夹跳转后端：对应 Windows 的 #32770 检测 + Explorer COM 采集 + 注入跳转。
//!
//! - **识别打开/存储面板**：前台应用焦点窗口（或挂在它上面的 sheet）的 AX 结构。
//!   `NSOpenPanel` / `NSSavePanel` 的 `AXIdentifier` 为 `open-panel` / `save-panel`；
//!   老应用或自绘面板没有标识时，按「文件浏览控件 + 确认按钮」结构兜底。
//! - **对话框句柄**：mac 没有独立的对话框 HWND，句柄用**宿主应用 pid**。
//!   面板只会挂在宿主的焦点窗口上，需要矩形/状态时按 pid 现查即可。
//! - **跳转**：激活宿主 → `Cmd+Shift+G`（系统「前往文件夹」）→ 写入路径 → 回车。
//!   这是 Apple 官方提供给所有打开/存储面板的入口，不依赖私有 API，也不注入宿主。
//!   文件路径同样可用：面板会跳到父目录并选中该文件（对应 Windows 的「定位文件」）。
//! - **Finder 目录采集**：Finder 每个窗口的 `AXDocument` 就是它当前目录的 file URL。

#![cfg(target_os = "macos")]

use std::time::{Duration, Instant};

use clipx_filejump::DialogIntent;

use crate::mac_ax::{self, Elem};

/// kVK_ANSI_G / kVK_Return / kVK_ANSI_A（HIToolbox Events.h）。
const KC_G: u16 = 0x05;
const KC_RETURN: u16 = 0x24;
const KC_A: u16 = 0x00;
const F_CMD: u64 = 0x0010_0000;
const F_SHIFT: u64 = 0x0002_0000;

const FINDER_BUNDLE: &str = "com.apple.finder";

/// 面板确认按钮的常见标题（中英）：结构兜底时用来区分「真文件面板」与普通带列表的窗口。
const CONFIRM_TITLES: &[&str] = &[
    "打开", "存储", "保存", "选取", "选择", "导出", "上传", "好", "移动", "拷贝", "添加",
    "open", "save", "choose", "select", "export", "upload", "ok", "move", "copy", "add",
    "import", "导入",
];

fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// 面板身份：标识 / 标题 / 确认按钮标题。
struct PanelInfo {
    intent: DialogIntent,
}

/// 判定窗口（或 sheet）是不是打开/存储面板。
fn classify(win: &Elem) -> Option<PanelInfo> {
    let id = lower(&win.string("AXIdentifier").unwrap_or_default());
    if id.contains("save-panel") || id.contains("savepanel") {
        return Some(PanelInfo {
            intent: DialogIntent::Folders,
        });
    }
    if id.contains("open-panel") || id.contains("openpanel") {
        return Some(PanelInfo {
            intent: open_intent(win),
        });
    }
    // 结构兜底：有文件浏览控件（分栏/大纲/列表），且有确认按钮。
    // 只对 sheet / 对话框做：前台轮询 400ms 一次，普通大窗口（浏览器、IDE）逐个遍历太贵。
    let role = win.role();
    let sub = win.subrole();
    if role != "AXSheet" && sub != "AXDialog" && sub != "AXSystemDialog" {
        return None;
    }
    let browser = win.find(260, &|e| {
        let r = e.role();
        r == "AXBrowser" || r == "AXOutline"
    });
    browser.as_ref()?;
    let confirm = win.find(320, &|e| {
        e.role() == "AXButton"
            && e
                .string("AXTitle")
                .map(|t| {
                    let t = lower(t.trim());
                    CONFIRM_TITLES.iter().any(|c| t == *c)
                })
                .unwrap_or(false)
    })?;
    let title = lower(&confirm.string("AXTitle").unwrap_or_default());
    let save_like = ["存储", "保存", "save", "导出", "export", "移动", "move", "拷贝", "copy"]
        .iter()
        .any(|w| title == *w);
    Some(PanelInfo {
        intent: if save_like {
            DialogIntent::Folders
        } else {
            open_intent(win)
        },
    })
}

/// 打开面板：确认按钮是「选取/Choose/选择」多半是选文件夹，否则选文件。
fn open_intent(win: &Elem) -> DialogIntent {
    let folder_pick = win
        .find(320, &|e| {
            e.role() == "AXButton"
                && e
                    .string("AXTitle")
                    .map(|t| {
                        let t = lower(t.trim());
                        t == "选取" || t == "choose" || t == "选择文件夹" || t == "select folder"
                    })
                    .unwrap_or(false)
        })
        .is_some();
    if folder_pick {
        DialogIntent::Folders
    } else {
        DialogIntent::Files
    }
}

/// 前台应用正开着打开/存储面板 → 返回宿主 pid 作为对话框句柄。
pub fn resolve_from_foreground() -> Option<isize> {
    if !mac_ax::trusted() {
        return None;
    }
    let pid = crate::mac_win::frontmost_pid() as i32;
    if pid <= 0 {
        return None;
    }
    let win = mac_ax::focused_window(pid)?;
    classify(&win)?;
    Some(pid as isize)
}

/// 句柄对应的面板是否还在（宿主焦点窗口仍是文件面板）。
pub fn panel_alive(dialog: isize) -> bool {
    dialog > 0
        && mac_ax::focused_window(dialog as i32)
            .map(|w| classify(&w).is_some())
            .unwrap_or(false)
}

/// 面板意图（挑文件 / 挑文件夹）。取不到时按挑文件夹处理（与 Windows 默认一致）。
pub fn intent_of(dialog: isize) -> DialogIntent {
    mac_ax::focused_window(dialog as i32)
        .and_then(|w| classify(&w))
        .map(|p| p.intent)
        .unwrap_or_default()
}

/// 面板矩形 `(左, 上, 右, 下)`，CG 全局坐标（y 向下），与 `dock_position` 同口径。
pub fn panel_rect(dialog: isize) -> Option<(i32, i32, i32, i32)> {
    if dialog <= 0 {
        return None;
    }
    let (x, y, w, h) = mac_ax::focused_window(dialog as i32)?.frame()?;
    Some((x as i32, y as i32, (x + w) as i32, (y + h) as i32))
}

/// 面板当前所在目录。系统面板不暴露当前路径（只有目录名弹出菜单），取不到返回 None，
/// 调用方回退到 Finder 目录 / 上次目录（与 Windows 注入失败时同一条降级链）。
pub fn read_current_folder(dialog: isize) -> Option<String> {
    let win = mac_ax::focused_window(dialog as i32)?;
    // 少数宿主（自绘面板、部分 Electron）会在面板上挂 AXDocument / AXURL。
    for attr in ["AXDocument", "AXURL"] {
        if let Some(p) = win.url_string(attr).and_then(|u| file_url_to_path(&u)) {
            if std::path::Path::new(&p).is_dir() {
                return Some(p);
            }
        }
    }
    where_popup_folder(&win)
}

/// 系统面板的「位置」弹出按钮：菜单项是「当前目录 → 父目录 → … → 卷」的名字链，
/// 菜单未展开也能从 AX 读到。按名字链从根往下拼，每一级都校验真实存在。
fn where_popup_folder(win: &Elem) -> Option<String> {
    let popup = win.find(400, &|e| {
        e.role() == "AXPopUpButton"
            && e
                .string("AXIdentifier")
                .map(|i| i == "where popup")
                .unwrap_or(false)
    })?;
    let mut names: Vec<String> = Vec::new();
    for menu in popup.elems("AXChildren", 4) {
        for item in menu.elems("AXChildren", 64) {
            let t = item.string("AXTitle").unwrap_or_default();
            if t.trim().is_empty() {
                // 分隔线之后是「最近使用的位置」，不属于路径链。
                if !names.is_empty() {
                    break;
                }
                continue;
            }
            names.push(t);
        }
    }
    if std::env::var_os("CLIPX_DEBUG").is_some() {
        eprintln!("[mac_fj] where popup chain={names:?}");
    }
    resolve_name_chain(&names).or_else(|| {
        // 菜单读不到时只剩当前目录名：在家目录常见位置里找同名目录。
        let cur = popup.string("AXValue")?;
        resolve_single_name(&cur)
    })
}

/// 名字链（当前 → 根）拼成路径：从链尾往前找第一个能落地的锚点（卷名 / 家目录名），
/// 再逐级拼接并校验存在。
fn resolve_name_chain(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
    let home_name = home.file_name().map(|n| n.to_string_lossy().into_owned());
    for anchor in (0..names.len()).rev() {
        let base = if Some(&names[anchor]) == home_name.as_ref() {
            home.clone()
        } else {
            let vol = std::path::Path::new("/Volumes").join(&names[anchor]);
            if vol.is_dir() {
                // 启动盘在 /Volumes 下是指向 / 的链接。
                std::fs::canonicalize(&vol).unwrap_or(vol)
            } else {
                continue;
            }
        };
        let mut p = base;
        let mut ok = true;
        for n in names[..anchor].iter().rev() {
            let next = p.join(n);
            if next.is_dir() {
                p = next;
            } else if let Some(real) = localized_child(&p, n) {
                p = real;
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

/// 系统目录在面板里显示的是本地化名（「文稿」「下载」「桌面」…）。
fn localized_child(parent: &std::path::Path, shown: &str) -> Option<std::path::PathBuf> {
    let real = match shown {
        "桌面" => "Desktop",
        "文稿" => "Documents",
        "下载" => "Downloads",
        "图片" => "Pictures",
        "影片" => "Movies",
        "音乐" => "Music",
        "应用程序" => "Applications",
        "公共" => "Public",
        "资源库" => "Library",
        "用户" => "Users",
        "系统" => "System",
        _ => return None,
    };
    let p = parent.join(real);
    p.is_dir().then_some(p)
}

fn resolve_single_name(name: &str) -> Option<String> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    if home.file_name().map(|n| n.to_string_lossy() == name).unwrap_or(false) {
        return Some(home.to_string_lossy().into_owned());
    }
    let p = localized_child(&home, name).or_else(|| {
        let p = home.join(name);
        p.is_dir().then_some(p)
    })?;
    Some(p.to_string_lossy().into_owned())
}

/// 等到 `pred` 成立或超时。
fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    pred()
}

/// 「前往文件夹」输入框：宿主当前焦点控件，且是文本输入框。
fn goto_field(pid: i32) -> Option<Elem> {
    let f = mac_ax::focused_element()?;
    if f.pid() != pid {
        return None;
    }
    matches!(f.role().as_str(), "AXTextField" | "AXComboBox").then_some(f)
}

/// 在面板里跳到 `path`（目录即进入；文件即跳到父目录并选中）。
pub fn navigate(dialog: isize, path: &str) -> bool {
    let pid = dialog as i32;
    if pid <= 0 || path.trim().is_empty() {
        return false;
    }
    // 1) 把前台交回宿主（Picker 不抢激活，但用户可能点过它）。
    crate::mac_win::activate_pid(dialog);
    if !wait_until(Duration::from_millis(600), || {
        crate::mac_win::frontmost_pid() as i32 == pid
    }) {
        crate::filejump::fj_log("mac nav: 宿主未回到前台");
        return false;
    }
    // 记下按 Cmd+Shift+G 之前的焦点控件：前往框出来后焦点一定换了。
    let before = mac_ax::focused_element().map(|e| e.frame());
    // 2) Cmd+Shift+G 打开「前往文件夹」。
    crate::paste::mac_send_chord(KC_G, F_CMD | F_SHIFT);
    let mut field = None;
    let opened = wait_until(Duration::from_millis(900), || {
        field = goto_field(pid).filter(|f| Some(f.frame()) != before);
        field.is_some()
    });
    if !opened {
        crate::filejump::fj_log("mac nav: 前往文件夹框未出现");
        return false;
    }
    let Some(field) = field else {
        return false;
    };
    // 3) 写入路径：AX 直写最稳（不受输入法影响）；失败就全选后逐字打。
    let written = field.set_string("AXValue", path)
        && wait_until(Duration::from_millis(200), || {
            field.string("AXValue").map(|v| v == path).unwrap_or(false)
        });
    if !written {
        crate::paste::mac_send_chord(KC_A, F_CMD);
        std::thread::sleep(Duration::from_millis(40));
        crate::paste::send_unicode_text(path);
        std::thread::sleep(Duration::from_millis(120));
    }
    // 4) 回车确认。路径补全弹层出现时第一下回车只确认补全，框还在就再按一次。
    std::thread::sleep(Duration::from_millis(80));
    crate::paste::mac_send_chord(KC_RETURN, 0);
    let closed = wait_until(Duration::from_millis(700), || goto_field(pid).is_none());
    if !closed {
        crate::paste::mac_send_chord(KC_RETURN, 0);
        let _ = wait_until(Duration::from_millis(500), || goto_field(pid).is_none());
    }
    crate::filejump::fj_log(&format!(
        "mac nav: path={path} ax_write={written} closed={closed}"
    ));
    true
}

/// `file:///Users/a%20b/` → `/Users/a b`。不是 file URL 返回 None。
pub fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    // file://localhost/… 也合法。
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    let trimmed = decoded.trim_end_matches('/');
    Some(if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &s[i + 1..i + 3];
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn finder_pid() -> Option<i32> {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        FINDER_BUNDLE,
    ));
    apps.iter().map(|a| a.processIdentifier()).find(|p| *p > 0)
}

/// Finder 各窗口当前目录（前→后，去重）。对应 Windows 的「资源管理器窗口路径」采集。
pub fn finder_folders() -> Vec<String> {
    let Some(pid) = finder_pid() else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for w in mac_ax::windows(pid) {
        // 桌面也是 Finder 的一个「窗口」，但它没有 AXDocument，自然被跳过。
        let Some(p) = w.url_string("AXDocument").and_then(|u| file_url_to_path(&u)) else {
            continue;
        };
        if std::path::Path::new(&p).is_dir() && !out.iter().any(|o| o == &p) {
            out.push(p);
        }
    }
    if out.is_empty() {
        // 部分系统上 Finder 窗口不出现在 AXWindows 里（只剩桌面），改问 Finder 脚本接口。
        let script = "tell application \"Finder\"\n\
            set out to \"\"\n\
            repeat with w in (get every Finder window)\n\
            try\n\
            set t to (get target of w)\n\
            set out to out & POSIX path of (t as alias) & linefeed\n\
            end try\n\
            end repeat\n\
            out\n\
            end tell";
        for line in finder_script(script).unwrap_or_default().lines() {
            let p = normalize_dir(line);
            if !p.is_empty() && std::path::Path::new(&p).is_dir() && !out.iter().any(|o| o == &p) {
                out.push(p);
            }
        }
    }
    out
}

/// 去掉尾部 `/`（根目录保留）。
fn normalize_dir(p: &str) -> String {
    let p = p.trim();
    let t = p.trim_end_matches('/');
    if t.is_empty() && p.starts_with('/') {
        "/".to_string()
    } else {
        t.to_string()
    }
}

/// 跑一段 Finder AppleScript（Apple Events；首次会弹「自动化」授权）。
/// 带超时：授权框未处理或 Finder 卡住时不能把调用线程挂死。
fn finder_script(script: &str) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut child = match Command::new("osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("clipx: osascript 启动失败: {e}");
            return None;
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                eprintln!("clipx: Finder 脚本超时（可能在等待「自动化」授权）");
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(e) => {
                eprintln!("clipx: osascript 等待失败: {e}");
                return None;
            }
        }
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("clipx: osascript 读取输出失败: {e}");
            return None;
        }
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            eprintln!("clipx: Finder 脚本失败: {}", err.trim());
        }
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 前台 Finder 窗口目录（脚本接口）；没有 Finder 窗口时返回 None。
fn finder_front_folder_script() -> Option<String> {
    let script = "tell application \"Finder\"\n\
        if (count of Finder windows) is 0 then return \"\"\n\
        POSIX path of (target of front Finder window as alias)\n\
        end tell";
    let p = normalize_dir(&finder_script(script)?);
    (!p.is_empty() && std::path::Path::new(&p).is_dir()).then_some(p)
}

/// Finder 的「新建文件夹会落在哪」：前台窗口的目录，桌面激活时就是桌面。
fn finder_insertion_folder_script() -> Option<String> {
    let script = "tell application \"Finder\" to POSIX path of (insertion location as alias)";
    let p = normalize_dir(&finder_script(script)?);
    (!p.is_empty() && std::path::Path::new(&p).is_dir()).then_some(p)
}

/// 指定 pid 是不是 Finder。
pub fn is_finder_pid(pid: isize) -> bool {
    crate::mac_win::app_of_pid(pid).is_some_and(|a| a.bundle_id == FINDER_BUNDLE)
}

/// 前台是不是 Finder（快速查找只在 Finder 里接管键盘）。
pub fn finder_is_frontmost() -> bool {
    crate::mac_win::frontmost_app()
        .map(|a| a.bundle_id == FINDER_BUNDLE)
        .unwrap_or(false)
}

/// Finder 前台窗口目录（快速查找的检索范围）；前台是桌面时为 `~/Desktop`。
pub fn finder_front_folder() -> Option<String> {
    let pid = finder_pid()?;
    let desktop = || {
        std::env::var_os("HOME")
            .map(|h| std::path::Path::new(&h).join("Desktop").to_string_lossy().into_owned())
    };
    let w = mac_ax::app(pid).and_then(|a| a.elem("AXFocusedWindow"));
    match w {
        Some(w) => {
            let ax = w
                .url_string("AXDocument")
                .and_then(|u| file_url_to_path(&u))
                .filter(|p| std::path::Path::new(p).is_dir());
            if ax.is_some() {
                return ax;
            }
            // AXDocument 缺失（部分系统 Finder 窗口不暴露）→ 脚本接口；
            // 焦点本身不是窗口（桌面那块 AXScrollArea）且脚本也拿不到时按桌面处理。
            if w.role() == "AXWindow" {
                finder_front_folder_script()
            } else {
                finder_insertion_folder_script().or_else(desktop)
            }
        }
        None => desktop(),
    }
}

/// Finder 焦点是否在输入框里（重命名 / 搜索栏）：此时快速查找必须让路。
pub fn finder_focus_is_edit() -> bool {
    mac_ax::focused_element()
        .map(|e| mac_ax::is_text_input(&e))
        .unwrap_or(false)
}

/// 在 Finder 里定位（选中）某路径。
pub fn reveal_in_finder(path: &str) -> bool {
    clipx_jump::reveal(path).unwrap_or(false)
}

/// 用 Finder 打开目录（全局模式 Enter）。
pub fn open_in_finder(path: &str) -> bool {
    clipx_jump::open_path(path).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_decodes_to_path() {
        assert_eq!(
            file_url_to_path("file:///Users/me/a%20b/").as_deref(),
            Some("/Users/me/a b")
        );
        assert_eq!(
            file_url_to_path("file:///Users/me/%E4%B8%AD%E6%96%87").as_deref(),
            Some("/Users/me/中文")
        );
        assert_eq!(file_url_to_path("file:///").as_deref(), Some("/"));
        assert_eq!(file_url_to_path("file://localhost/tmp/").as_deref(), Some("/tmp"));
        assert_eq!(file_url_to_path("https://x/y"), None);
    }

    #[test]
    fn percent_decode_keeps_trailing_percent() {
        assert_eq!(percent_decode("a%"), "a%");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("a%41"), "aA");
    }
}
