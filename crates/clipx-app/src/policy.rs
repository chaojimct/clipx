//! 全局策略：排除应用名单 + 面板主键（WPF `ExclusionApps` / `PanelModifierKey`）。
//!
//! - 热键线程每次触发前查 `is_foreground_excluded()`（前台属名单则吞掉）
//! - 处理器入库前再查一次（排除应用复制不落库）+ 暂停采集开关
//! - 键盘钩子读 `panel_vk()` 识别 `m+N / m+Tab`（主键可配 Ctrl/Alt/Win/CapsLock）

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static EXCLUSIONS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
static PANEL_VK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x11);
static CAPTURE_PAUSED: AtomicBool = AtomicBool::new(false);
static OCR_ENABLED: AtomicBool = AtomicBool::new(true);

fn exclusions() -> &'static Mutex<Vec<String>> {
    EXCLUSIONS.get_or_init(|| Mutex::new(Vec::new()))
}

/// 更新排除名单（设置保存/启动时调用；存小写无 `.exe` 形态）。
pub fn set_exclusions(apps: &[String]) {
    let norm: Vec<String> = apps
        .iter()
        .map(|a| {
            let t = a.trim().to_lowercase();
            t.strip_suffix(".exe").unwrap_or(&t).to_string()
        })
        .filter(|a| !a.is_empty())
        .collect();
    *exclusions().lock().unwrap() = norm;
}

/// 前台窗口是否属于排除名单。
pub fn is_foreground_excluded() -> bool {
    let list = exclusions().lock().unwrap();
    if list.is_empty() {
        return false;
    }
    let exe = foreground_exe_base();
    !exe.is_empty() && list.iter().any(|a| a == &exe)
}

/// 前台是否密码管理器（M1 安全网关）：从密码管理器窗口复制出来的内容
/// （主密码、条目、TOTP）**永不入库**——剪贴板管理器的头号安全红线
/// （Ditto 因缺这道门被长期诟病，CopyQ 用格式门 + 窗口门双保险）。
///
/// 与用户自配的 `exclusion_apps` 独立：内置表覆盖主流密码管理器，
/// 用户仍可用排除名单补漏。非 Windows 上 `foreground_exe_base()` 为空，
/// 本门恒返回 false（mac/Linux 的格式门随 M6/M7 落地）。
pub fn is_password_manager_foreground() -> bool {
    #[cfg(target_os = "macos")]
    {
        // mac 上同名可执行文件不可靠（如 "Keeper Password Manager"），bundle id 更稳：
        // 可执行名 + bundle id 前缀双保险。
        if let Some(app) = crate::mac_win::frontmost_app() {
            return is_password_manager_stem(&app.exe) || is_password_manager_bundle(&app.bundle_id);
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        let exe = foreground_exe_base();
        !exe.is_empty() && is_password_manager_stem(&exe)
    }
}

/// 纯逻辑：bundle id（小写）是否密码管理器（mac 用，覆盖 Apple 自带「密码」与主流第三方）。
pub fn is_password_manager_bundle(bundle_id: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "com.1password.",
        "com.agilebits.onepassword",
        "com.bitwarden.",
        "org.keepassxc.",
        "com.lastpass.",
        "com.dashlane.",
        "com.nordsec.nordpass",
        "in.sinew.enpass",
        "com.keepersecurity.",
        "me.proton.pass",
        "com.apple.passwords",
        "com.apple.keychainaccess",
        "com.apple.keychain-access",
        "com.apple.security.keychainaccess",
    ];
    let id = bundle_id.to_ascii_lowercase();
    !id.is_empty() && PREFIXES.iter().any(|p| id.starts_with(p))
}

/// 纯逻辑：exe stem（小写、无后缀）是否密码管理器。可单测。
pub fn is_password_manager_stem(stem: &str) -> bool {
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "bitwarden"
            | "1password"
            | "keepass"
            | "keepass2"
            | "keepassxc"
            | "keepassx"
            | "lastpass"
            | "dashlane"
            | "nordpass"
            | "enpass"
            | "roboform"
            | "keeper"
            | "protonpass"
            // mac 可执行名（带空格的显示名）
            | "proton pass"
            | "keeper password manager"
            | "keychain access"
            | "passwords"
    )
}

/// 不记录名单（§5.5 隐私规则）：标题关键词 + 内容关键词。
/// 与 `exclusion_apps`（按应用 stem 精确匹配）互补：这里是"标题含…"与"内容含…"，
/// 大小写不敏感子串；空表即无限制。设置保存/启动时经 `set_ignore_rules` 重建缓存。
static IGNORE_TITLES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
static IGNORE_CONTENTS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn ignore_cache() -> (&'static Mutex<Vec<String>>, &'static Mutex<Vec<String>>) {
    (
        IGNORE_TITLES.get_or_init(|| Mutex::new(Vec::new())),
        IGNORE_CONTENTS.get_or_init(|| Mutex::new(Vec::new())),
    )
}

fn norm_keywords(vs: &[String]) -> Vec<String> {
    // 与 `clipx_vault::split_match_words` 同口径：小写、丢单字节噪音
    //（单个 ASCII 字母做子串会误杀一切；中文单字多字节，不受影响）。
    vs.iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.len() > 1)
        .collect()
}

/// 更新不记录名单（即时生效；调用方落盘）。
pub fn set_ignore_rules(titles: &[String], contents: &[String]) {
    let (t, c) = ignore_cache();
    *t.lock().unwrap() = norm_keywords(titles);
    *c.lock().unwrap() = norm_keywords(contents);
}

fn contains_any(haystack_lower: &str, kws: &[String]) -> bool {
    kws.iter().any(|k| haystack_lower.contains(k.as_str()))
}

/// 是否配置了标题过滤词（没有时采集侧可省掉取标题的开销）。
#[cfg(target_os = "macos")]
pub fn has_ignored_titles() -> bool {
    let (t, _) = ignore_cache();
    t.lock().map(|l| !l.is_empty()).unwrap_or(false)
}

/// 前台窗口标题命中不记录名单（银行/支付/收银类窗口复制不入库）。
/// 传原始标题，内部归一；空表/空标题直接通过。
pub fn is_ignored_title(title: &str) -> bool {
    let (t, _) = ignore_cache();
    let list = t.lock().unwrap();
    !list.is_empty() && contains_any(&title.to_lowercase(), &list)
}

/// 剪贴板内容命中不记录名单（仅文本类调用；图片/文件不检查）。
pub fn is_ignored_content(text: &str) -> bool {
    let (_, c) = ignore_cache();
    let list = c.lock().unwrap();
    !list.is_empty() && contains_any(&text.to_lowercase(), &list)
}

/// 面板主键虚键码（WPF `PanelModifierKey`：Ctrl=0x11/Alt=0x12/Win=0x5B/Caps=0x14）。
pub fn set_panel_key(name: &str) {
    let vk = match name {
        "Alt" => 0x12,
        "Win" => 0x5B,
        "CapsLock" => 0x14,
        _ => 0x11,
    };
    PANEL_VK.store(vk, std::sync::atomic::Ordering::SeqCst);
}

pub fn panel_vk() -> u32 {
    PANEL_VK.load(Ordering::SeqCst)
}

/// 托盘「暂停采集」：处理器跳过入库，监听线程仍消费事件以免撑满通道。
pub fn set_capture_paused(paused: bool) {
    CAPTURE_PAUSED.store(paused, Ordering::SeqCst);
}

pub fn is_capture_paused() -> bool {
    CAPTURE_PAUSED.load(Ordering::SeqCst)
}

pub fn toggle_capture_paused() -> bool {
    let next = !is_capture_paused();
    set_capture_paused(next);
    next
}

/// OCR 热开关：队列常驻，仅门控入队（设置保存即时生效）。
pub fn set_ocr_enabled(enabled: bool) {
    OCR_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn is_ocr_enabled() -> bool {
    OCR_ENABLED.load(Ordering::SeqCst)
}

/// 替换 Win+V：只拦截热键（`keyboard_hook` 低级钩子吞掉按键），不动系统剪贴板历史开关。
/// 这里曾经写 `EnableClipboardHistory=0`、退出写回 1，导致三个问题不再这么做：
/// 1. 关历史 = Windows 按隐私语义**清空已存 Win+V 记录**（退出即空）；
/// 2. 注册表切换要 cbdhsvc 重载（体感“原生剪贴板要重启才回来”）；
/// 3. 与启动回补（读系统历史 `GetHistoryItemsAsync`）互斥：关了永远读空。
/// 系统历史保持开启，两边共存（剪贴板监听是广播链多家可并存），钩子照样吞键，
/// 原生面板不会弹出来所以没有冲突。
/// 开关「替换系统 Win+V」时，同步关闭/恢复 Windows 自带的剪贴板历史。
///
/// 旧版（`../clipboard` 的 Avalonia 版 `Services/SystemClipboardHelper.cs`）就是这么做的：
/// 写 `HKCU\Software\Microsoft\Clipboard\EnableClipboardHistory`，开=0、关=1；
/// 退出时在 `ReplaceSystemWinV` 为真时恢复为 1。不关掉的话系统那份历史和我们的面板
/// 会互相抢同一个 Win+V。
#[cfg(windows)]
pub fn apply_win_v_replace(replace: bool) {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_DWORD, REG_OPTION_NON_VOLATILE,
    };
    const PATH: &str = "Software\\Microsoft\\Clipboard";
    const NAME: &str = "EnableClipboardHistory";
    unsafe {
        let mut key = HKEY::default();
        let sub = HSTRING::from(PATH);
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &sub,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_err()
        {
            return;
        }
        let value: u32 = if replace { 0 } else { 1 };
        let data = value.to_le_bytes();
        let name = HSTRING::from(NAME);
        let _ = RegSetValueExW(key, &name, None, REG_DWORD, Some(&data));
        let _ = RegCloseKey(key);
    }
    // 再让 Explorer 让出 Win+V：DisabledHotkeys 里加 "V"（逗号分隔，保留已有的）。
    // 注意：这个键由 Explorer 在**登录/重启资源管理器**时读取，改完要重启一次
    // explorer.exe（或重新登录）才生效；生效后我们就能用 RegisterHotKey 接管。
    unsafe {
        use windows::core::HSTRING;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
            HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        };
        const ADV: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
        const NAME: &str = "DisabledHotkeys";
        let mut key = HKEY::default();
        let sub = HSTRING::from(ADV);
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &sub,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_err()
        {
            return;
        }
        let name = HSTRING::from(NAME);
        let mut buf = vec![0u8; 512];
        let mut len = buf.len() as u32;
        let mut ty = Default::default();
        let mut cur = String::new();
        if RegQueryValueExW(
            key,
            &name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
        .is_ok()
        {
            let n = (len as usize / 2).min(buf.len() / 2);
            let u16s: Vec<u16> = buf[..n * 2]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            cur = String::from_utf16_lossy(&u16s).trim_end_matches('\0').to_string();
        }
        let mut letters: Vec<String> = cur
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        letters.retain(|s| !s.eq_ignore_ascii_case("V"));
        if replace {
            letters.push("V".to_string());
        }
        let joined = letters.join(",");
        let wide: Vec<u16> = joined.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = RegSetValueExW(
            key,
            &name,
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * 2,
            )),
        );
        let _ = RegCloseKey(key);
    }
}

#[cfg(not(windows))]
pub fn apply_win_v_replace(_replace: bool) {}

/// 退出恢复：不再动注册表（无须恢复；旧版本写 0 的由 `system_history` 一次性治愈）。
pub fn restore_win_v_history() {}

/// 前台进程基名（小写、无 .exe）；非 Windows 或取失败为空串。
pub fn foreground_app() -> String {
    foreground_exe_base()
}

#[cfg(windows)]
fn foreground_exe_base() -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return String::new();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return String::new();
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if ok.is_err() {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or("");
        let base = base
            .strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".EXE"))
            .unwrap_or(base);
        base.to_lowercase()
    }
}

#[cfg(target_os = "macos")]
fn foreground_exe_base() -> String {
    crate::mac_win::frontmost_app().map(|a| a.exe).unwrap_or_default()
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn foreground_exe_base() -> String {
    String::new()
}

/// 顶层进程名（不带扩展名，小写去重排序，供排除应用添加器用）。
pub fn top_process_names() -> Vec<String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut out = std::collections::BTreeSet::new();
        let self_pid = std::process::id();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return Vec::new();
            };
            let mut pe = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    if pe.th32ProcessID != self_pid && pe.th32ProcessID > 4 {
                        let end = pe
                            .szExeFile
                            .iter()
                            .position(|c| *c == 0)
                            .unwrap_or(pe.szExeFile.len());
                        let name =
                            String::from_utf16_lossy(&pe.szExeFile[..end]).to_lowercase();
                        let base = name
                            .strip_suffix(".exe")
                            .unwrap_or(&name)
                            .to_string();
                        if !base.is_empty() {
                            out.insert(base);
                        }
                    }
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
            let _ = windows::Win32::Foundation::CloseHandle(snap);
        }
        out.into_iter().take(24).collect()
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac_win::running_app_names().into_iter().take(24).collect()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_rules_match_substring_case_insensitive() {
        set_ignore_rules(
            &["网上银行".to_string(), " 支付 ".to_string(), String::new()],
            &["验证码".to_string(), "password".to_string()],
        );
        // 标题：子串 + 大小写不敏感（ASCII 部分）。
        assert!(is_ignored_title("中国银行网上银行 - 转账"));
        assert!(is_ignored_title("支付宝支付页面"));
        assert!(!is_ignored_title("记事本"));
        assert!(!is_ignored_title(""));
        // 内容：同理。
        assert!(is_ignored_content("您的验证码是 123456"));
        assert!(is_ignored_content("My Password: abc"));
        assert!(!is_ignored_content("今晚吃什么"));
        // 单字节噪音（单个 ASCII 字母）直接丢弃，防误杀一切。
        set_ignore_rules(&["a".to_string()], &["b".to_string()]);
        assert!(!is_ignored_title("abc"));
        assert!(!is_ignored_content("abc"));
        // 空表即无限制（恢复默认，避免污染其他单测）。
        set_ignore_rules(&[], &[]);
        assert!(!is_ignored_title("网上银行"));
        assert!(!is_ignored_content("验证码"));
    }

    #[test]
    fn password_manager_stems() {
        for exe in [
            "bitwarden",
            "Bitwarden",
            "1password",
            "1Password.exe",
            "KeePassXC",
            "keepass2",
            "LastPass",
            "Dashlane",
            "NordPass",
            "Enpass",
            "RoboForm",
            "Keeper",
            "ProtonPass",
        ] {
            // 入参可能是各种形态：统一归一化后再判（与 set_exclusions 同归一）。
            let t = exe.trim().to_lowercase();
            let stem = t.strip_suffix(".exe").unwrap_or(&t);
            assert!(
                is_password_manager_stem(stem),
                "{exe} 应命中密码管理器表"
            );
        }
        for exe in ["", "chrome", "wechat", "explorer", "clipx", "notepad"] {
            assert!(
                !is_password_manager_stem(exe),
                "{exe} 不应命中密码管理器表"
            );
        }
    }

    #[test]
    fn password_manager_bundles() {
        for id in [
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "org.keepassxc.keepassxc",
            "in.sinew.Enpass-Desktop",
            "com.apple.Passwords",
        ] {
            assert!(is_password_manager_bundle(id), "{id} 应命中");
        }
        for id in ["", "com.google.chrome", "com.apple.safari", "com.tencent.xinwechat"] {
            assert!(!is_password_manager_bundle(id), "{id} 不应命中");
        }
    }
}
