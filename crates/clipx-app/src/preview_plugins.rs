//! 系统预览插件公共层（仅 Windows；非 Windows 为无副作用桩）。
//!
//! 两个插件：
//! 1. 资源管理器预览窗格（`IPreviewHandler`）：动态加载 `clipx_preview_handler.dll`
//!    并调用其导出完成 HKCU 注册/反注册；DLL 缺失时反注册有纯 Rust 兜底。
//! 2. 资源管理器空格快速预览：供钩子与设置页查询冲突软件（PowerToys Peek /
//!    QuickLook / Seer），只提醒、不自动关闭对方。
//!
//! 两插件共用同一份支持格式矩阵 `SUPPORTED_EXTS`（必须与 DLL 侧
//! `crates/clipx-preview-handler/src/content.rs` 保持一致，单测锁唯一与核心扩展）。

/// 与 DLL 保持同步的预览处理器 CLSID。
pub const CLSID_HANDLER_STR: &str = "{C11F9A63-5D2E-4F8B-A7C1-9E6B3D5A7F21}";
/// `.ext\\shellex` 下预览处理器入口键。
pub const SHELL_HANDLER_KEY: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// Clipx 预览处理器支持的格式（与 DLL `SUPPORTED_EXTS` 保持一致）。
pub const SUPPORTED_EXTS: &[&str] = &[
    // 图片
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "ico",
    // 文档
    "pdf", "docx", "doc", "odt", "ott", "msg", "xlsx", "xlsm", "xls", "ods", "ots", "csv", "tsv",
    "pptx", "ppt", "odp", "otp", "md", "markdown", "mdown", "rtf",
    // 文本 / 代码
    "txt", "log", "json", "jsonc", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "rs",
    "py", "js", "ts", "tsx", "jsx", "java", "c", "h", "hpp", "cpp", "cc", "cs", "go", "rb",
    "php", "swift", "kt", "kts", "sql", "sh", "ps1", "psm1", "bat", "cmd", "css", "scss", "less",
    "vue", "html", "htm", "svg", "srt", "vtt",
];

/// 空格预览冲突检测结果（PowerToys Peek / QuickLook / Seer）。
#[derive(Debug, Clone)]
pub struct SpaceConflict {
    pub name: String,
    pub detail: String,
    pub active: bool,
}

/// 设置页状态行（给 `section.rs` 用，文案含当前真实状态）。
pub struct PreviewPluginStatus {
    pub handler_enabled: bool,
    pub handler_dll: bool,
    pub handler_registered: bool,
    pub handler_summary: Option<String>,
    pub space_enabled: bool,
    pub space_active_conflict: Option<String>,
    pub space_potential_conflict: Option<String>,
}

pub fn status(s: &crate::settings::Settings) -> PreviewPluginStatus {
    let handler_enabled = s.explorer_preview_handler_enabled;
    let handler_dll = handler_dll_available();
    let handler_registered = is_handler_registered();
    let handler_summary = handler_conflict_summary();
    let conflicts = space_conflicts();
    let active = conflicts
        .iter()
        .find(|c| c.active)
        .map(|c| format!("{} {}", c.name, c.detail));
    let potential = conflicts
        .iter()
        .find(|c| !c.active)
        .map(|c| format!("{} {}", c.name, c.detail));
    PreviewPluginStatus {
        handler_enabled,
        handler_dll,
        handler_registered,
        handler_summary,
        space_enabled: s.explorer_space_preview_enabled,
        space_active_conflict: active,
        space_potential_conflict: potential,
    }
}

/// 设置页里两个插件的「启用」动作调用：开启要求 DLL 存在且注册成功；关闭永远成功。
pub fn set_handler_enabled(enable: bool) -> Result<(), String> {
    if enable {
        register_handler()
    } else {
        unregister_handler()
    }
}

/// 启动时按设置同步一次（开启则刷新 DLL 路径并确保注册；关闭则清理残留）。
pub fn sync_handler_on_startup(enable: bool) -> Result<(), String> {
    if enable {
        register_handler()
    } else if is_handler_registered() {
        unregister_handler()
    } else {
        Ok(())
    }
}

pub fn dll_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join("clipx_preview_handler.dll"))
}

pub fn handler_dll_available() -> bool {
    dll_path().is_some_and(|p| p.is_file())
}

#[cfg(windows)]
mod imp {
    use super::*;

    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{FreeLibrary, ERROR_SUCCESS, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    struct RegKey(HKEY);
    impl Drop for RegKey {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open_key(root: HKEY, sub: &str, write: bool) -> Option<RegKey> {
        let w = wide(sub);
        let sam = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
        let mut h = HKEY::default();
        let rc = unsafe { RegOpenKeyExW(root, PCWSTR(w.as_ptr()), Some(0), sam, &mut h) };
        (rc == ERROR_SUCCESS).then_some(RegKey(h))
    }

    fn create_key(root: HKEY, sub: &str) -> Option<RegKey> {
        let w = wide(sub);
        let mut h = HKEY::default();
        let rc = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR(w.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut h,
                None,
            )
        };
        (rc == ERROR_SUCCESS).then_some(RegKey(h))
    }

    fn query_sz(key: &RegKey, name: Option<&str>) -> Option<String> {
        let wn = name.map(wide);
        let pname = match &wn {
            Some(v) => PCWSTR(v.as_ptr()),
            None => PCWSTR::null(),
        };
        let mut ty = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
        let mut cb: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(key.0, pname, None, Some(&mut ty), None, Some(&mut cb))
        };
        if rc != ERROR_SUCCESS || cb == 0 || cb > 1_048_576 {
            return None;
        }
        let mut buf = vec![0u8; cb as usize + 2];
        let mut cb2 = cb;
        let rc = unsafe {
            RegQueryValueExW(
                key.0,
                pname,
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut cb2),
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let u16s: Vec<u16> = buf[..cb2 as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..end]))
    }

    fn set_sz(key: &RegKey, name: Option<&str>, val: &str) {
        let wn = name.map(wide);
        let pname = match &wn {
            Some(v) => PCWSTR(v.as_ptr()),
            None => PCWSTR::null(),
        };
        let data: Vec<u16> = wide(val);
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2)
        };
        unsafe {
            let _ = RegSetValueExW(key.0, pname, Some(0), REG_SZ, Some(bytes));
        }
    }

    fn delete_value(key: &RegKey, name: &str) {
        let w = wide(name);
        unsafe {
            let _ = RegDeleteValueW(key.0, PCWSTR(w.as_ptr()));
        }
    }

    fn delete_default(key: &RegKey) {
        unsafe {
            let _ = RegDeleteValueW(key.0, PCWSTR::null());
        }
    }

    /// 读取某个根键下的字符串值（不存在返回 None）。
    fn read_reg_sz(root: HKEY, sub: &str, name: Option<&str>) -> Option<String> {
        let k = open_key(root, sub, false)?;
        query_sz(&k, name)
    }

    fn write_reg_sz(root: HKEY, sub: &str, name: Option<&str>, val: &str) -> bool {
        let Some(k) = create_key(root, sub) else {
            return false;
        };
        set_sz(&k, name, val);
        true
    }

    fn clsid_key_sub() -> String {
        format!("Software\\Classes\\CLSID\\{CLSID_HANDLER_STR}")
    }

    fn preview_handlers_sub() -> &'static str {
        "Software\\Microsoft\\Windows\\CurrentVersion\\PreviewHandlers"
    }

    pub(super) fn is_handler_registered() -> bool {
        let listed = read_reg_sz(
            HKEY_CURRENT_USER,
            preview_handlers_sub(),
            Some(CLSID_HANDLER_STR),
        )
        .is_some();
        let inproc = read_reg_sz(
            HKEY_CURRENT_USER,
            &format!("{}\\InprocServer32", clsid_key_sub()),
            None,
        )
        .is_some_and(|s| !s.trim().is_empty());
        listed && inproc
    }

    fn call_export(name: &str) -> Option<i32> {
        let path = dll_path()?;
        let wpath = wide(&path.to_string_lossy());
        unsafe {
            let h = LoadLibraryW(PCWSTR(wpath.as_ptr())).ok()?;
            let fn_name = match name {
                "register" => windows::core::s!("ClipxPreviewRegister"),
                "unregister" => windows::core::s!("ClipxPreviewUnregister"),
                _ => {
                    let _ = FreeLibrary(h);
                    return None;
                }
            };
            let p = GetProcAddress(h, fn_name);
            let result = p.map(|f| {
                let func: extern "system" fn() -> i32 = std::mem::transmute(f);
                func()
            });
            let _ = FreeLibrary(h);
            result
        }
    }

    pub(super) fn register_handler() -> Result<(), String> {
        if !handler_dll_available() {
            return Err("缺少 clipx_preview_handler.dll（请重新安装完整版本）".into());
        }
        match call_export("register") {
            Some(0) => Ok(()),
            Some(_) => Err("注册预览处理器失败（写入当前用户注册表被拒绝）".into()),
            None => Err("加载 clipx_preview_handler.dll 失败".into()),
        }
    }

    pub(super) fn unregister_handler() -> Result<(), String> {
        if handler_dll_available() {
            if let Some(0) = call_export("unregister") {
                return Ok(());
            }
        }
        // DLL 缺失或调用失败：纯 Rust 兜底，只删仍指向本 GUID 的映射。
        unsafe {
            let backup_sub = format!("{}\\ClipxBackup", clsid_key_sub());
            let backup = open_key(HKEY_CURRENT_USER, &backup_sub, false);
            for ext in SUPPORTED_EXTS {
                let sub = format!(
                    "Software\\Classes\\.{ext}\\shellex\\{SHELL_HANDLER_KEY}"
                );
                let Some(k) = open_key(HKEY_CURRENT_USER, &sub, true) else {
                    continue;
                };
                let cur = query_sz(&k, None).unwrap_or_default();
                if !cur.trim().eq_ignore_ascii_case(CLSID_HANDLER_STR) {
                    continue;
                }
                let had = backup
                    .as_ref()
                    .and_then(|b| query_sz(b, Some(&format!("{ext}#had"))))
                    .unwrap_or_default();
                if had == "1" {
                    if let Some(old) = backup
                        .as_ref()
                        .and_then(|b| query_sz(b, Some(ext)))
                    {
                        set_sz(&k, None, &old);
                    } else {
                        delete_default(&k);
                    }
                } else {
                    delete_default(&k);
                }
            }
            // ProgID 级覆盖同样恢复（与 DLL 侧 unregister 保持同一套备份格式）。
            let saved_progids: Vec<String> = backup
                .as_ref()
                .and_then(|b| query_sz(b, Some("progids")))
                .unwrap_or_default()
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            for progid in &saved_progids {
                let sub =
                    format!("Software\\Classes\\{progid}\\ShellEx\\{SHELL_HANDLER_KEY}");
                let Some(k) = open_key(HKEY_CURRENT_USER, &sub, true) else {
                    continue;
                };
                let cur = query_sz(&k, None).unwrap_or_default();
                if !cur.trim().eq_ignore_ascii_case(CLSID_HANDLER_STR) {
                    continue;
                }
                let had = backup
                    .as_ref()
                    .and_then(|b| {
                        query_sz(b, Some(&format!("progid:{progid}#had")))
                    })
                    .unwrap_or_default();
                let mut deleted = false;
                if had == "1" {
                    if let Some(old) = backup
                        .as_ref()
                        .and_then(|b| query_sz(b, Some(&format!("progid:{progid}"))))
                    {
                        set_sz(&k, None, &old);
                    } else {
                        delete_default(&k);
                        deleted = true;
                    }
                } else {
                    delete_default(&k);
                    deleted = true;
                }
                drop(k);
                if deleted {
                    let wsub = wide(&sub);
                    let _ = RegDeleteKeyW(
                        HKEY_CURRENT_USER,
                        PCWSTR(wsub.as_ptr()),
                    );
                }
            }
            if let Some(k) = open_key(HKEY_CURRENT_USER, preview_handlers_sub(), true) {
                delete_value(&k, CLSID_HANDLER_STR);
            }
            let wsub = wide(&clsid_key_sub());
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wsub.as_ptr()));
        }
        Ok(())
    }

    fn ext_handler_guid(ext: &str) -> Option<(String, bool)> {
        let sub = format!("Software\\Classes\\.{ext}\\shellex\\{SHELL_HANDLER_KEY}");
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(v) = read_reg_sz(root, &sub, None) {
                let t = v.trim().to_string();
                if !t.is_empty() {
                    return Some((t, root == HKEY_CURRENT_USER));
                }
            }
        }
        // 扩展名本身没有映射时，Explorer 会走默认 ProgID（或 UserChoice）下的预览器，
        // 例如 WPS/Office 接管 .docx/.xlsx/.csv/.pptx。
        let ext_sub = format!("Software\\Classes\\.{ext}");
        let mut progids: Vec<String> = Vec::new();
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(v) = read_reg_sz(root, &ext_sub, None) {
                let t = v.trim().to_string();
                if !t.is_empty() && !progids.iter().any(|p| p.eq_ignore_ascii_case(&t)) {
                    progids.push(t);
                }
            }
        }
        let uc_sub = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.{ext}\\UserChoice"
        );
        if let Some(v) = read_reg_sz(HKEY_CURRENT_USER, &uc_sub, Some("ProgId")) {
            let t = v.trim().to_string();
            if !t.is_empty() && !progids.iter().any(|p| p.eq_ignore_ascii_case(&t)) {
                progids.push(t);
            }
        }
        for progid in progids {
            let ps = format!("Software\\Classes\\{progid}\\ShellEx\\{SHELL_HANDLER_KEY}");
            for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                if let Some(v) = read_reg_sz(root, &ps, None) {
                    let t = v.trim().to_string();
                    if !t.is_empty() {
                        return Some((t, root == HKEY_CURRENT_USER));
                    }
                }
            }
        }
        None
    }

    fn handler_label(guid: &str) -> String {
        if guid.trim().eq_ignore_ascii_case(CLSID_HANDLER_STR) {
            return "Clipx 预览器".into();
        }
        let g = guid.trim().trim_matches('{').trim_matches('}');
        let clsid = format!("Software\\Classes\\CLSID\\{{{g}}}");
        let mut name = read_reg_sz(HKEY_CURRENT_USER, &clsid, None)
            .or_else(|| read_reg_sz(HKEY_LOCAL_MACHINE, &clsid, None))
            .unwrap_or_default();
        let dll = read_reg_sz(
            HKEY_CURRENT_USER,
            &format!("{clsid}\\InprocServer32"),
            None,
        )
        .or_else(|| {
            read_reg_sz(
                HKEY_LOCAL_MACHINE,
                &format!("{clsid}\\InprocServer32"),
                None,
            )
        })
        .unwrap_or_default();
        let lower = format!("{} {}", name.to_ascii_lowercase(), dll.to_ascii_lowercase());
        if g.eq_ignore_ascii_case("3A84F9C2-6164-485C-A7D9-4B27F8AC009E") {
            return "Windows PDF 预览器".into();
        }
        if lower.contains("powertoys") {
            return "PowerToys 预览器".into();
        }
        if lower.contains("wps") || lower.contains("pdfwspv") {
            return "WPS 预览器".into();
        }
        if lower.contains("office")
            || lower.contains("microsoft office")
            || lower.contains("mso")
            || lower.contains("word")
            || lower.contains("excel")
            || lower.contains("powerpnt")
        {
            return "Microsoft Office 预览器".into();
        }
        if name.trim().is_empty() || name.eq_ignore_ascii_case("Preview Handler Class") {
            if !dll.trim().is_empty() {
                let base = Path::new(dll.trim())
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("第三方预览器");
                name = base.to_string();
            } else {
                name = "第三方预览器".into();
            }
        }
        name.trim().to_string()
    }

    pub(super) fn handler_conflict_summary() -> Option<String> {
        use std::collections::BTreeMap;
        let mut groups: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        for ext in SUPPORTED_EXTS {
            let Some((guid, _)) = ext_handler_guid(ext) else {
                continue;
            };
            let label = handler_label(&guid);
            if label == "Clipx 预览器" {
                continue;
            }
            groups.entry(label).or_default().push(ext);
        }
        if groups.is_empty() {
            return None;
        }
        let mut total = 0usize;
        let parts: Vec<String> = groups
            .into_iter()
            .map(|(label, exts)| {
                total += exts.len();
                let mut ex = exts.iter().take(4).copied().collect::<Vec<_>>().join("、");
                if exts.len() > 4 {
                    ex.push_str("…");
                }
                format!("{label}（{ex}）")
            })
            .collect();
        Some(format!(
            "当前系统已有预览器占用（共 {total} 种格式）：{}；开启后这些格式由 Clipx 接管，关闭时恢复原映射。",
            parts.join("；")
        ))
    }

    fn running_process_names() -> Vec<String> {
        let mut names = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return names;
            };
            let _guard = SnapGuard(snap);
            let mut pe = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut pe).is_ok() {
                loop {
                    let end = pe
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(pe.szExeFile.len());
                    let n = String::from_utf16_lossy(&pe.szExeFile[..end])
                        .to_ascii_lowercase();
                    if !n.is_empty() {
                        names.push(n);
                    }
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
        }
        names
    }

    struct SnapGuard(HANDLE);
    impl Drop for SnapGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }

    fn has_proc(procs: &[String], names: &[&str]) -> bool {
        procs.iter().any(|p| names.contains(&p.as_str()))
    }

    fn json_find_bool(v: &serde_json::Value, key: &str) -> Option<bool> {
        match v {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Bool(b)) = map.get(key) {
                    return Some(*b);
                }
                for (_, child) in map {
                    if let Some(b) = json_find_bool(child, key) {
                        return Some(b);
                    }
                }
                None
            }
            serde_json::Value::Array(arr) => {
                arr.iter().find_map(|child| json_find_bool(child, key))
            }
            _ => None,
        }
    }

    pub(super) fn space_conflicts() -> Vec<super::SpaceConflict> {
        let procs = running_process_names();
        let mut out: Vec<super::SpaceConflict> = Vec::new();

        // PowerToys Peek：配置里 "Peek": true 且进程在跑 = 正在占用空格。
        let pt_settings = std::env::var_os("LOCALAPPDATA")
            .map(|p| Path::new(&p).join("Microsoft\\PowerToys\\settings.json"));
        let peek_enabled = pt_settings
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| json_find_bool(&v, "Peek"))
            .unwrap_or(false);
        let pt_running = has_proc(&procs, &["powertoys.peek.ui.exe", "powertoys.exe"]);
        if peek_enabled || pt_running {
            let active = peek_enabled && pt_running;
            out.push(super::SpaceConflict {
                name: "PowerToys Peek".into(),
                detail: if active {
                    "正在运行，会与 Clipx 同时响应空格键".into()
                } else if peek_enabled {
                    "已启用，启动 PowerToys 后可能冲突".into()
                } else {
                    "正在运行，可能占用空格预览".into()
                },
                active,
            });
        }
        if has_proc(&procs, &["quicklook.exe"]) {
            out.push(super::SpaceConflict {
                name: "QuickLook".into(),
                detail: "正在运行，会与 Clipx 同时响应空格键".into(),
                active: true,
            });
        }
        if has_proc(&procs, &["seer.exe", "seer64.exe"]) {
            out.push(super::SpaceConflict {
                name: "Seer".into(),
                detail: "正在运行，会与 Clipx 同时响应空格键".into(),
                active: true,
            });
        }
        out.sort_by_key(|c| !c.active);
        out
    }

    // 保持 OsStrExt 引用避免未使用警告（wide 已使用）。
    #[allow(dead_code)]
    fn _os(s: &OsStr) -> Vec<u16> {
        s.encode_wide().collect()
    }

    #[allow(dead_code)]
    fn _pw(s: &str) -> PWSTR {
        PWSTR::null()
    }

    #[allow(dead_code)]
    fn _void(_p: *mut c_void) {}
}

#[cfg(windows)]
mod stub_placeholder {}

#[cfg(not(windows))]
mod stub {
    use super::*;

    pub(super) fn is_handler_registered() -> bool {
        false
    }
    pub(super) fn register_handler() -> Result<(), String> {
        Ok(())
    }
    pub(super) fn unregister_handler() -> Result<(), String> {
        Ok(())
    }
    pub(super) fn handler_conflict_summary() -> Option<String> {
        None
    }
    pub(super) fn space_conflicts() -> Vec<super::SpaceConflict> {
        Vec::new()
    }
}

#[cfg(not(windows))]
use stub::*;

#[cfg(not(windows))]
mod dispatch {
    use super::stub as imp;
    pub fn is_handler_registered() -> bool {
        imp::is_handler_registered()
    }
    pub fn register_handler() -> Result<(), String> {
        imp::register_handler()
    }
    pub fn unregister_handler() -> Result<(), String> {
        imp::unregister_handler()
    }
    pub fn handler_conflict_summary() -> Option<String> {
        imp::handler_conflict_summary()
    }
    pub fn space_conflicts() -> Vec<super::SpaceConflict> {
        imp::space_conflicts()
    }
}

#[cfg(windows)]
mod dispatch {
    use super::imp;
    pub fn is_handler_registered() -> bool {
        imp::is_handler_registered()
    }
    pub fn register_handler() -> Result<(), String> {
        imp::register_handler()
    }
    pub fn unregister_handler() -> Result<(), String> {
        imp::unregister_handler()
    }
    pub fn handler_conflict_summary() -> Option<String> {
        imp::handler_conflict_summary()
    }
    pub fn space_conflicts() -> Vec<super::SpaceConflict> {
        imp::space_conflicts()
    }
}

pub fn is_handler_registered() -> bool {
    dispatch::is_handler_registered()
}

pub fn register_handler() -> Result<(), String> {
    dispatch::register_handler()
}

pub fn unregister_handler() -> Result<(), String> {
    dispatch::unregister_handler()
}

pub fn handler_conflict_summary() -> Option<String> {
    dispatch::handler_conflict_summary()
}

pub fn space_conflicts() -> Vec<SpaceConflict> {
    dispatch::space_conflicts()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_exts_unique_and_cover_core() {
        let mut seen = std::collections::HashSet::new();
        for e in SUPPORTED_EXTS {
            assert!(*e == e.to_ascii_lowercase(), "扩展名必须小写：{e}");
            assert!(seen.insert(*e), "重复扩展名：{e}");
        }
        for core in ["png", "jpg", "pdf", "docx", "xlsx", "pptx", "md", "txt", "svg"] {
            assert!(seen.contains(core), "缺少核心格式：{core}");
        }
    }

    #[test]
    fn handler_guid_constants_match_dll() {
        assert_eq!(
            CLSID_HANDLER_STR,
            "{C11F9A63-5D2E-4F8B-A7C1-9E6B3D5A7F21}"
        );
        assert_eq!(SHELL_HANDLER_KEY, "{8895b1c6-b41f-4c1c-a562-0d564250836f}");
    }
}