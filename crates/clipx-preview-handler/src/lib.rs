//! Clipx Windows Shell 预览处理器（IPreviewHandler，进程内 COM DLL）。
//!
//! 资源管理器在预览窗格里加载本 DLL。界面默认委托主进程的 GPUI
//! `PreviewFloat`（经 `pane_bridge` 把文件与窗格子窗口句柄发给 Clipx 的隐藏桥
//! `ClipxExplorerPaneBridge`），与空格预览、剪贴板预览共用同一渲染引擎和画面；
//! 仅当主进程未运行或桥不可用时回退内置 GDI 渲染兜底（详见 `render.rs`）。
//! 注册只写 HKCU（当前用户），关闭插件时恢复原状；详见 `register` / `unregister`。
//!
//! 产物 `clipx_preview_handler.dll` 与 `clipx.exe` 同目录分发。

#![allow(non_snake_case)]

mod content;

// `pane_bridge` / `render` 直接使用 `windows` crate（只在 `cfg(windows)` 下声明为依赖），
// 且预览处理器本身就是 Windows Shell 的进程内 COM DLL。必须按 `cfg(windows)` 门控，
// 否则 CI 的 `cargo test --workspace` 在 macOS / Linux 上会编译它们并报
// `cannot find module or crate 'windows'`（与 clipx-tsf 的非 Windows 存根同一处理，
// 2026-12-26 v0.10.49 CI 实测）。`content` 是纯数据解析、不碰窗口/GDI，保持全平台编译可测。
#[cfg(windows)]
mod pane_bridge;
#[cfg(windows)]
mod render;

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use windows::core::{
        implement, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, PCWSTR,
        w,
    };
    use windows::Win32::Foundation::{
        BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_INVALIDARG,
        E_NOTIMPL, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, HWND, RECT, S_FALSE,
        S_OK, WIN32_ERROR,
    };
    use windows::Win32::Graphics::Gdi::LOGFONTW;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
        KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IInitializeWithFile, IInitializeWithFile_Impl,
    };
    use windows::Win32::UI::Shell::{
        IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerVisuals, IPreviewHandlerVisuals_Impl,
    };
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, MSG, SetParent, WM_KEYDOWN, WM_SYSKEYDOWN};

    use crate::content::{FALLBACK_EXTS, SUPPORTED_EXTS};
    use crate::render::{create_ui, Ui};

    /// Clipx 预览处理器的固定 CLSID（与 clipx-app `preview_plugins.rs` 共用）。
    pub const CLSID_HANDLER: GUID = GUID::from_u128(0xc11f_9a63_5d2e_4f8b_a7c1_9e6b_3d5a_7f21);
    pub const CLSID_HANDLER_STR: &str = "{C11F9A63-5D2E-4F8B-A7C1-9E6B3D5A7F21}";
    const SHELL_HANDLER_KEY: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
    const DISPLAY_NAME: &str = "Clipx 预览处理器";
    /// 系统「预览处理器代理宿主」AppID：Explorer 通过 prevhost.exe 加载本处理器。
    /// 不写这一项时 COM 会把 DLL 直接装进 explorer.exe UI 线程——预览窗格不显示，
    /// 选中大文件时还会因同步读流/绘制卡死资源管理器（热键与搜索都像失灵）。
    const PREVIEW_HOST_APPID: &str = "{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}";
    const CLSID_KEY_PATH: &str = "Software\\Classes\\CLSID\\{C11F9A63-5D2E-4F8B-A7C1-9E6B3D5A7F21}";
    const PREVIEW_HANDLERS_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\PreviewHandlers";

    // ------------------------------------------------------------ COM 对象

    /// 只实现 `IInitializeWithFile`、不实现 `IInitializeWithStream`：
    /// Explorer 在低完整性 prevhost 中运行预览处理器，无法写入临时目录；
    /// 走流初始化只能把 Office Zip 落盘再解析，真实 docx/xlsx/pptx 会失败。
    /// 只给文件路径时 `prevhost` 直接调用 `IInitializeWithFile`，解析与主面板一致。
    #[derive(Default)]
    #[implement(
        IPreviewHandler,
        IInitializeWithFile,
        IObjectWithSite,
        IOleWindow,
        IPreviewHandlerVisuals
    )]
    struct Handler {
        ui: RefCell<Option<Box<Ui>>>,
        path: RefCell<Option<String>>,
        site: RefCell<Option<IUnknown>>,
        /// Shell 可能先给空的 SetWindow(0 尺寸)、随后再 SetRect；甚至先给一个
        /// 尚未就绪的父窗口句柄。把父/矩形先记下来，等宿主就绪或 DoPreview
        /// 时再建子窗口，避免直接 E_FAIL 导致预览窗格空白。
        pending: RefCell<Option<(HWND, RECT)>>,
    }

    impl Handler {
        fn new() -> Self {
            Self::default()
        }
    }

    impl Handler_Impl {
        fn with_ui(&self, f: impl FnOnce(&mut Ui)) {
            let _ = self.with_ui_opt(f);
        }

        fn with_ui_opt(&self, f: impl FnOnce(&mut Ui)) -> bool {
            let mut guard = self.ui.borrow_mut();
            if let Some(ui) = guard.as_mut() {
                if ui.hwnd.0.is_null() || unsafe { !IsWindow(Some(ui.hwnd)).as_bool() } {
                    // 窗口被宿主销毁了（例如预览窗被关掉）：释放旧对象。
                    *guard = None;
                } else {
                    f(ui);
                    return true;
                }
            }
            false
        }

        /// 依据已记录的父窗口/矩形尝试建出子窗口；父窗口尚未就绪时暂缓，
        /// 由后续 SetWindow / SetRect / DoPreview 再触发。
        fn try_create_pending(&self) -> std::result::Result<bool, String> {
            let Some((parent, rc)) = *self.pending.borrow() else {
                return Ok(false);
            };
            if !unsafe { IsWindow(Some(parent)).as_bool() } {
                return Ok(false);
            }
            // 真实 Explorer 只调用 SetWindow(父窗口, 0 尺寸矩形) 后立刻 DoPreview，
            // 不会在首次预览前 SetRect；这里必须允许 0 尺寸先建出子窗口（内部按
            // 1×1 兜底），等后续 SetWindow/SetRect 带真实矩形时再调整大小。
            match create_ui(parent, &rc) {
                Ok(ui) => {
                    *self.ui.borrow_mut() = Some(ui);
                    Ok(true)
                }
                Err(e) => Err(e),
            }
        }
    }

    impl IPreviewHandler_Impl for Handler_Impl {
        fn SetWindow(&self, hwnd: HWND, prc: *const RECT) -> Result<()> {
            if prc.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let rc = unsafe { *prc };
            {
                let mut guard = self.ui.borrow_mut();
                if let Some(ui) = guard.as_mut() {
                    if !ui.hwnd.0.is_null() && unsafe { IsWindow(Some(ui.hwnd)).as_bool() } {
                        if ui.parent != hwnd {
                            unsafe {
                                let _ = SetParent(ui.hwnd, Some(hwnd));
                            }
                            // 必须同步记下新父窗口：`set_rect` 归一化坐标时要按**当前**
                            // 父窗口的屏幕矩形判断 `prc` 是客户区坐标还是屏幕坐标，
                            // 用旧父窗口（Shell 的临时 Windows.UI.Core 宿主）会判错。
                            ui.parent = hwnd;
                        }
                        crate::render::handler_trace(&format!(
                            "[setwindow] hwnd=0x{:X} parent=0x{:X} rc={},{} {}x{}",
                            hwnd.0 as isize,
                            ui.parent.0 as isize,
                            rc.left,
                            rc.top,
                            rc.right - rc.left,
                            rc.bottom - rc.top
                        ));
                        ui.set_rect(&rc);
                        *self.pending.borrow_mut() = Some((hwnd, rc));
                        return Ok(());
                    }
                    *guard = None;
                }
            }
            *self.pending.borrow_mut() = Some((hwnd, rc));
            match self.try_create_pending() {
                Ok(true) => Ok(()),
                // Shell 常见顺序：先 SetWindow(空矩形) 再 SetRect(真实矩形)。
                // 此时不等于失败，先返回成功等 SetRect/DoPreview 补建。
                Ok(false) => Ok(()),
                Err(_) => Err(E_FAIL.into()),
            }
        }

        fn SetRect(&self, prc: *const RECT) -> Result<()> {
            if prc.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let rc = unsafe { *prc };
            {
                let mut p = self.pending.borrow_mut();
                match p.as_mut() {
                    Some((_, r)) => *r = rc,
                    None => *p = Some((HWND::default(), rc)),
                }
            }
            if !self.with_ui_opt(|ui| ui.set_rect(&rc)) {
                let _ = self.try_create_pending();
            }
            Ok(())
        }

        fn DoPreview(&self) -> Result<()> {
            let source = self.path.borrow().clone();
            if self.ui.borrow().is_none() {
                let _ = self.try_create_pending();
            }
            let mut guard = self.ui.borrow_mut();
            if let Some(ui) = guard.as_mut() {
                if !ui.hwnd.0.is_null() && unsafe { IsWindow(Some(ui.hwnd)).as_bool() } {
                    match source {
                        Some(path) => ui.start_load_path(path),
                        None => ui.fail("未指定要预览的文件"),
                    }
                    return Ok(());
                }
                *guard = None;
            }
            Err(E_FAIL.into())
        }

        fn Unload(&self) -> Result<()> {
            if let Some(mut ui) = self.ui.borrow_mut().take() {
                ui.unload();
                drop(ui);
            }
            self.path.borrow_mut().take();
            self.site.borrow_mut().take();
            self.pending.borrow_mut().take();
            Ok(())
        }

        fn SetFocus(&self) -> Result<()> {
            self.with_ui(|ui| ui.focus());
            Ok(())
        }

        fn QueryFocus(&self) -> Result<HWND> {
            let guard = self.ui.borrow();
            if let Some(ui) = guard.as_ref() {
                if !ui.hwnd.0.is_null() && unsafe { IsWindow(Some(ui.hwnd)).as_bool() } {
                    return Ok(ui.hwnd);
                }
            }
            Err(E_FAIL.into())
        }

        fn TranslateAccelerator(&self, pmsg: *const MSG) -> Result<()> {
            if pmsg.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let msg = unsafe { &*pmsg };
            if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
                let vk = (msg.wParam.0 & 0xFFFF) as u16;
                let mut handled = false;
                self.with_ui(|ui| {
                    handled = ui.key_scroll(vk);
                });
                if handled {
                    return Ok(());
                }
            }
            Err(Error::from_hresult(S_FALSE))
        }
    }

    impl IInitializeWithFile_Impl for Handler_Impl {
        fn Initialize(&self, pszfilepath: &PCWSTR, _grfmode: u32) -> Result<()> {
            let path = unsafe { pszfilepath.to_string() }.map_err(|_| Error::from_hresult(E_INVALIDARG))?;
            if path.is_empty() {
                return Err(E_INVALIDARG.into());
            }
            *self.path.borrow_mut() = Some(path);
            *self.site.borrow_mut() = None;
            Ok(())
        }
    }

    impl IObjectWithSite_Impl for Handler_Impl {
        fn SetSite(&self, punksite: Ref<'_, IUnknown>) -> Result<()> {
            *self.site.borrow_mut() = punksite.ok().ok().cloned();
            Ok(())
        }

        fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> Result<()> {
            let guard = self.site.borrow();
            let Some(site) = guard.as_ref() else {
                return Err(E_FAIL.into());
            };
            unsafe {
                site.query(riid, ppvsite).ok()?;
            }
            Ok(())
        }
    }

    impl IOleWindow_Impl for Handler_Impl {
        fn GetWindow(&self) -> Result<HWND> {
            self.QueryFocus()
        }

        fn ContextSensitiveHelp(&self, _fentermode: BOOL) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IPreviewHandlerVisuals_Impl for Handler_Impl {
        fn SetBackgroundColor(&self, color: COLORREF) -> Result<()> {
            self.with_ui(|ui| ui.set_visuals(Some(color), None));
            Ok(())
        }

        fn SetFont(&self, plf: *const LOGFONTW) -> Result<()> {
            if plf.is_null() {
                return Ok(());
            }
            let lf = unsafe { &*plf };
            let end = lf
                .lfFaceName
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(lf.lfFaceName.len());
            if end > 0 {
                let face = lf.lfFaceName[..end].to_vec();
                self.with_ui(|ui| ui.set_font_face(&face));
            }
            Ok(())
        }

        fn SetTextColor(&self, color: COLORREF) -> Result<()> {
            self.with_ui(|ui| ui.set_visuals(None, Some(color)));
            Ok(())
        }
    }

    #[implement(windows::Win32::System::Com::IClassFactory)]
    struct Factory;

    impl windows::Win32::System::Com::IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(
            &self,
            punkouter: Ref<IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut c_void,
        ) -> Result<()> {
            if punkouter.ok().is_ok() {
                return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
            }
            let obj: IPreviewHandler = Handler::new().into();
            unsafe {
                obj.cast::<IUnknown>()?.query(riid, ppvobject).ok()?;
            }
            Ok(())
        }

        fn LockServer(&self, _flock: BOOL) -> Result<()> {
            Ok(())
        }
    }

    // ------------------------------------------------------------ 注册（仅 HKCU）

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn wide_z(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn err_str(op: &str, e: WIN32_ERROR) -> String {
        format!("{op} 失败（Win32 错误 {}）", e.0)
    }

    fn reg_create(hkey: HKEY, sub: &str) -> std::result::Result<RegKey, String> {
        let sub_w = wide_z(sub);
        let mut out = HKEY::default();
        let e = unsafe {
            RegCreateKeyExW(
                hkey,
                PCWSTR(sub_w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                REG_SAM_FLAGS(KEY_READ.0 | KEY_WRITE.0),
                None,
                &mut out,
                None,
            )
        };
        if e == ERROR_SUCCESS {
            Ok(RegKey(out))
        } else {
            Err(err_str("创建注册表项", e))
        }
    }

    fn reg_open(hkey: HKEY, sub: &str, write: bool) -> std::result::Result<Option<RegKey>, String> {
        let sub_w = wide_z(sub);
        let mut out = HKEY::default();
        let sam = if write {
            REG_SAM_FLAGS(KEY_READ.0 | KEY_WRITE.0)
        } else {
            KEY_READ
        };
        let e = unsafe { RegOpenKeyExW(hkey, PCWSTR(sub_w.as_ptr()), None, sam, &mut out) };
        if e == ERROR_SUCCESS {
            Ok(Some(RegKey(out)))
        } else if e == ERROR_FILE_NOT_FOUND {
            Ok(None)
        } else {
            Err(err_str("打开注册表项", e))
        }
    }

    fn reg_set_sz(key: &RegKey, name: PCWSTR, value: &str) -> std::result::Result<(), String> {
        let data = wide_z(value);
        let bytes = unsafe {
            std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * std::mem::size_of::<u16>())
        };
        let e = unsafe { RegSetValueExW(key.0, name, None, REG_SZ, Some(bytes)) };
        if e == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(err_str("写入注册表值", e))
        }
    }

    fn reg_set_dword(key: &RegKey, name: PCWSTR, value: u32) -> std::result::Result<(), String> {
        let bytes = value.to_le_bytes();
        let e = unsafe { RegSetValueExW(key.0, name, None, REG_DWORD, Some(&bytes)) };
        if e == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(err_str("写入注册表 DWORD", e))
        }
    }

    fn reg_get_sz(key: &RegKey, name: PCWSTR) -> std::result::Result<Option<String>, String> {
        let mut ty = REG_VALUE_TYPE::default();
        let mut cb: u32 = 0;
        let e = unsafe { RegQueryValueExW(key.0, name, None, Some(&mut ty), None, Some(&mut cb)) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if e != ERROR_SUCCESS && e != ERROR_MORE_DATA {
            return Err(err_str("读取注册表值", e));
        }
        if cb == 0 {
            return Ok(Some(String::new()));
        }
        let mut buf = vec![0u8; cb as usize + 2];
        let mut cb2 = buf.len() as u32;
        let e = unsafe {
            RegQueryValueExW(
                key.0,
                name,
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut cb2),
            )
        };
        if e != ERROR_SUCCESS {
            return Err(err_str("读取注册表值", e));
        }
        if ty != REG_SZ {
            return Ok(None);
        }
        let n = (cb2 as usize / 2).min(buf.len() / 2);
        let mut units = Vec::with_capacity(n);
        for i in 0..n {
            let u = u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
            if u == 0 {
                break;
            }
            units.push(u);
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    fn reg_delete_value(key: &RegKey, name: PCWSTR) {
        unsafe {
            let _ = RegDeleteValueW(key.0, name);
        }
    }

    fn module_path() -> std::result::Result<String, String> {
        #[inline(never)]
        fn anchor() {}
        let addr = anchor as *const () as usize as *const u16;
        let mut hmod = windows::Win32::Foundation::HMODULE::default();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(addr),
                &mut hmod,
            )
            .map_err(|e| format!("定位预览处理器模块失败：{e}"))?;
        }
        let mut buf = vec![0u16; 2048];
        let n = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
        if n == 0 || n >= buf.len() {
            return Err("读取预览处理器模块路径失败".into());
        }
        Ok(String::from_utf16_lossy(&buf[..n]))
    }

    fn backup_name(ext: &str, suffix: &str) -> Vec<u16> {
        wide_z(&format!("{ext}{suffix}"))
    }

    fn progid_backup_name(progid: &str, suffix: &str) -> Vec<u16> {
        wide_z(&format!("progid:{progid}{suffix}"))
    }

    fn read_hive_sz(hive: HKEY, sub: &str, name: &str) -> Option<String> {
        let key = reg_open(hive, sub, false).ok().flatten()?;
        let val = if name.is_empty() {
            reg_get_sz(&key, w!("")).ok().flatten()
        } else {
            let name_w = wide_z(name);
            reg_get_sz(&key, PCWSTR(name_w.as_ptr())).ok().flatten()
        }?;
        let trimmed = val.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    fn push_progid(out: &mut Vec<String>, progid: String) {
        let p = progid.trim().to_string();
        if p.is_empty() {
            return;
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
            out.push(p);
        }
    }

    fn read_effective_handler(ext: &str) -> Option<String> {
        let ext_sub = format!("Software\\Classes\\.{ext}\\shellex\\{SHELL_HANDLER_KEY}");
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(v) = read_hive_sz(hive, &ext_sub, "") {
                return Some(v);
            }
        }
        for progid in progids_for_ext(ext) {
            let sub = format!("Software\\Classes\\{progid}\\ShellEx\\{SHELL_HANDLER_KEY}");
            for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                if let Some(v) = read_hive_sz(hive, &sub, "") {
                    return Some(v);
                }
            }
        }
        None
    }

    /// 兜底扩展名只在没有第三方预览器时接入；已有真实预览器（如压缩包/字体预览）
    /// 保持原样，避免元数据卡顶掉原本可用的预览。
    fn has_foreign_handler(ext: &str) -> bool {
        read_effective_handler(ext)
            .is_some_and(|v| !v.eq_ignore_ascii_case(CLSID_HANDLER_STR))
    }

    /// 某个扩展名可能解析到的 ProgID：Classes\.ext 默认值（HKCU 优先、HKLM 兜底）
    /// 以及资源管理器 UserChoice\ProgId。Explorer 对 Office/WPS 等类型会优先使用
    /// ProgID 下 `ShellEx\{8895…}` 的预览处理器，仅改扩展名映射会被它们抢走。
    fn progids_for_ext(ext: &str) -> Vec<String> {
        let mut out = Vec::new();
        let ext_sub = format!("Software\\Classes\\.{ext}");
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(p) = read_hive_sz(hive, &ext_sub, "") {
                push_progid(&mut out, p);
            }
        }
        let uc_sub = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.{ext}\\UserChoice"
        );
        if let Some(p) = read_hive_sz(HKEY_CURRENT_USER, &uc_sub, "ProgId") {
            push_progid(&mut out, p);
        }
        out
    }

    fn restore_progid_override(backup: Option<&RegKey>, progid: &str) {
        let sub = format!("Software\\Classes\\{progid}\\ShellEx\\{SHELL_HANDLER_KEY}");
        let mut deleted_our_value = false;
        if let Ok(Some(key)) = reg_open(HKEY_CURRENT_USER, &sub, true) {
            let current = reg_get_sz(&key, w!("")).ok().flatten();
            if current
                .as_deref()
                .map(|s| s.trim().eq_ignore_ascii_case(CLSID_HANDLER_STR))
                .unwrap_or(false)
            {
                let had_name = progid_backup_name(progid, "#had");
                let had = backup.and_then(|b| {
                    reg_get_sz(b, PCWSTR(had_name.as_ptr())).ok().flatten()
                });
                if had.as_deref() == Some("1") {
                    let name = progid_backup_name(progid, "");
                    let prev = backup
                        .and_then(|b| reg_get_sz(b, PCWSTR(name.as_ptr())).ok().flatten())
                        .unwrap_or_default();
                    let _ = reg_set_sz(&key, w!(""), &prev);
                } else {
                    reg_delete_value(&key, w!(""));
                    deleted_our_value = true;
                }
            }
        }
        drop(reg_open(HKEY_CURRENT_USER, &sub, false));
        // 仅删除删空后只剩空壳的键；恢复过原值或还有其他值的键保留。
        if deleted_our_value {
            let sub_w = wide_z(&sub);
            unsafe {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
            }
        }
    }

    /// 注册预览处理器到当前用户（HKCU）：
    /// - `CLSID\{…}` / `InprocServer32` 指向 DLL；
    /// - `PreviewHandlers` 列出处理器；
    /// - 为每个支持扩展名写 `HKCU\Software\Classes\.ext\shellex\{8895…}` 映射；
    /// - 对带有既有预览处理器的 ProgID（WPS/Office 等）同时写
    ///   `HKCU\Software\Classes\<ProgID>\ShellEx\{8895…}` 覆盖，否则 Explorer 会
    ///   优先走 ProgID 的处理器而绕开扩展名映射；
    /// - 原 HKCU 映射备份到 `CLSID\{…}\ClipxBackup`，关闭时恢复。
    pub fn register() -> std::result::Result<(), String> {
        let dll = module_path()?;
        let _clsid = reg_create(HKEY_CURRENT_USER, CLSID_KEY_PATH)?;
        reg_set_sz(&_clsid, w!(""), DISPLAY_NAME)?;
        reg_set_sz(&_clsid, w!("DisplayName"), DISPLAY_NAME)?;
        reg_set_sz(&_clsid, w!("AppID"), PREVIEW_HOST_APPID)?;
        // 资源管理器在低完整性 prevhost 中加载预览处理器时，无法访问属于 Explorer
        // （中完整性）的父窗口句柄：IsWindow 为 false，CreateWindowEx 报
        // ERROR_INVALID_WINDOW_HANDLE，SetWindow 收到的还是 0 尺寸矩形，最终窗格
        // 一片空白。按官方推荐显式退出低完整性隔离，让 prevhost 与 Explorer 同 IL。
        // 关键：Explorer 只读取 HKLM 下的该值（HKCU 镜像不生效，实测仍以低 IL 启动），
        // 因此主进程以管理员身份运行时同时写 HKLM；非管理员时仅写 HKCU 不阻塞注册。
        let _ = reg_set_dword(&_clsid, w!("DisableLowILProcessIsolation"), 1);
        if let Ok(hklm_clsid) = reg_create(HKEY_LOCAL_MACHINE, CLSID_KEY_PATH) {
            let _ = reg_set_dword(&hklm_clsid, w!("DisableLowILProcessIsolation"), 1);
        }
        let inproc = reg_create(
            HKEY_CURRENT_USER,
            &format!("{CLSID_KEY_PATH}\\InprocServer32"),
        )?;
        reg_set_sz(&inproc, w!(""), &dll)?;
        reg_set_sz(&inproc, w!("ThreadingModel"), "Apartment")?;
        drop(inproc);
        let backup = reg_create(HKEY_CURRENT_USER, &format!("{CLSID_KEY_PATH}\\ClipxBackup"))?;

        for ext in SUPPORTED_EXTS.iter().chain(FALLBACK_EXTS.iter()) {
            // 兜底类型不抢第三方预览器；已有真实预览器就保持原映射。
            if FALLBACK_EXTS.contains(ext) && has_foreign_handler(ext) {
                continue;
            }
            let sub = format!("Software\\Classes\\.{ext}\\shellex\\{SHELL_HANDLER_KEY}");
            let key = reg_create(HKEY_CURRENT_USER, &sub)?;
            let current = reg_get_sz(&key, w!(""))?;
            if current.as_deref() != Some(CLSID_HANDLER_STR) {
                let had = current.is_some();
                let name = backup_name(ext, "");
                let had_name = backup_name(ext, "#had");
                reg_set_sz(&backup, PCWSTR(name.as_ptr()), current.as_deref().unwrap_or(""))?;
                reg_set_sz(&backup, PCWSTR(had_name.as_ptr()), if had { "1" } else { "0" })?;
            }
            reg_set_sz(&key, w!(""), CLSID_HANDLER_STR)?;
        }

        // ProgID 级覆盖：只压过“确实已有第三方预览处理器”的 ProgID，避免无意义写注册表。
        // 记得记录被覆盖列表，关闭插件时按备份恢复或删除（露出 HKLM 原处理器）。
        let mut all_progids: Vec<String> = Vec::new();
        for ext in SUPPORTED_EXTS {
            for progid in progids_for_ext(ext) {
                push_progid(&mut all_progids, progid);
            }
        }
        let mut overridden: Vec<String> = reg_get_sz(&backup, w!("progids"))
            .ok()
            .flatten()
            .unwrap_or_default()
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for progid in &all_progids {
            let sub = format!("Software\\Classes\\{progid}\\ShellEx\\{SHELL_HANDLER_KEY}");
            let hkcu_val = read_hive_sz(HKEY_CURRENT_USER, &sub, "");
            let hklm_val = read_hive_sz(HKEY_LOCAL_MACHINE, &sub, "");
            let effective = hkcu_val.clone().or(hklm_val).unwrap_or_default();
            if effective.is_empty() {
                continue; // 该 ProgID 本来没有预览器，扩展名映射已经生效。
            }
            let already_ours = effective.eq_ignore_ascii_case(CLSID_HANDLER_STR);
            if !already_ours {
                let key = reg_create(HKEY_CURRENT_USER, &sub)?;
                let name = progid_backup_name(progid, "");
                let had_name = progid_backup_name(progid, "#had");
                let had = hkcu_val.is_some();
                reg_set_sz(
                    &backup,
                    PCWSTR(name.as_ptr()),
                    hkcu_val.as_deref().unwrap_or(""),
                )?;
                reg_set_sz(
                    &backup,
                    PCWSTR(had_name.as_ptr()),
                    if had { "1" } else { "0" },
                )?;
                reg_set_sz(&key, w!(""), CLSID_HANDLER_STR)?;
            }
            push_progid(&mut overridden, progid.clone());
        }
        reg_set_sz(&backup, w!("progids"), &overridden.join("\n"))?;

        let ph = reg_create(HKEY_CURRENT_USER, PREVIEW_HANDLERS_PATH)?;
        let guid_name = wide_z(CLSID_HANDLER_STR);
        reg_set_sz(&ph, PCWSTR(guid_name.as_ptr()), DISPLAY_NAME)?;
        Ok(())
    }

    /// 反注册：只撤销仍指向本处理器的扩展名映射，恢复备份的原有 HKCU 映射，
    /// 不覆盖其他软件后来写入的值。
    pub fn unregister() -> std::result::Result<(), String> {
        let backup_path = format!("{CLSID_KEY_PATH}\\ClipxBackup");
        let backup = reg_open(HKEY_CURRENT_USER, &backup_path, false).ok().flatten();

        for ext in SUPPORTED_EXTS.iter().chain(FALLBACK_EXTS.iter()) {
            let sub = format!("Software\\Classes\\.{ext}\\shellex\\{SHELL_HANDLER_KEY}");
            let mut delete_empty_key = false;
            if let Ok(Some(key)) = reg_open(HKEY_CURRENT_USER, &sub, true) {
                let current = reg_get_sz(&key, w!("")).ok().flatten();
                if current.as_deref() == Some(CLSID_HANDLER_STR) {
                    let had_name = backup_name(ext, "#had");
                    let had = backup.as_ref().and_then(|b| {
                        reg_get_sz(b, PCWSTR(had_name.as_ptr())).ok().flatten()
                    });
                    if had.as_deref() == Some("1") {
                        let name = backup_name(ext, "");
                        let prev = backup
                            .as_ref()
                            .and_then(|b| reg_get_sz(b, PCWSTR(name.as_ptr())).ok().flatten())
                            .unwrap_or_default();
                        let _ = reg_set_sz(&key, w!(""), &prev);
                    } else {
                        reg_delete_value(&key, w!(""));
                        delete_empty_key = true;
                    }
                }
            }
            drop(reg_open(HKEY_CURRENT_USER, &sub, false));
            if delete_empty_key {
                let sub_w = wide_z(&sub);
                unsafe {
                    // 仅清理原本没有映射、由本处理器新建的空键；恢复过原映射的键必须保留。
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
                }
            }
        }

        let saved_progids: Vec<String> = backup
            .as_ref()
            .and_then(|b| reg_get_sz(b, w!("progids")).ok().flatten())
            .unwrap_or_default()
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for progid in &saved_progids {
            restore_progid_override(backup.as_ref(), progid);
        }

        if let Ok(Some(ph)) = reg_open(HKEY_CURRENT_USER, PREVIEW_HANDLERS_PATH, true) {
            let guid_name = wide_z(CLSID_HANDLER_STR);
            reg_delete_value(&ph, PCWSTR(guid_name.as_ptr()));
        }

        let cls_w = wide_z(CLSID_KEY_PATH);
        unsafe {
            // 清理 CLSID 子树（含 InprocServer32 / ClipxBackup），不存在也不算失败。
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(cls_w.as_ptr()));
        }
        // HKLM 只放行低完整性隔离策略值；仅删除本处理器写入的值，并在空键时顺手清理。
        if let Ok(Some(hklm_clsid)) = reg_open(HKEY_LOCAL_MACHINE, CLSID_KEY_PATH, true) {
            reg_delete_value(&hklm_clsid, w!("DisableLowILProcessIsolation"));
        }
        unsafe {
            let _ = RegDeleteKeyW(HKEY_LOCAL_MACHINE, PCWSTR(cls_w.as_ptr()));
        }
        Ok(())
    }

    // ------------------------------------------------------------ COM DLL 导出

    #[no_mangle]
    pub extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            if rclsid.is_null() || *rclsid != CLSID_HANDLER {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory: windows::Win32::System::Com::IClassFactory = Factory.into();
            factory.query(riid, ppv)
        }
    }

    #[no_mangle]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }

    #[no_mangle]
    pub extern "system" fn DllRegisterServer() -> HRESULT {
        if register().is_ok() {
            S_OK
        } else {
            E_FAIL
        }
    }

    #[no_mangle]
    pub extern "system" fn DllUnregisterServer() -> HRESULT {
        if unregister().is_ok() {
            S_OK
        } else {
            E_FAIL
        }
    }

    /// clipx.exe 通过 LoadLibrary 调用：0 成功，-1 失败。
    #[no_mangle]
    pub extern "system" fn ClipxPreviewRegister() -> i32 {
        if register().is_ok() {
            0
        } else {
            -1
        }
    }

    #[no_mangle]
    pub extern "system" fn ClipxPreviewUnregister() -> i32 {
        if unregister().is_ok() {
            0
        } else {
            -1
        }
    }

    /// 供诊断/测试用：返回注册表里记录的 DLL 路径（不依赖 COM 加载）。
    #[no_mangle]
    pub extern "system" fn ClipxPreviewDllPath(buf: *mut u16, len: u32) -> i32 {
        let Ok(p) = module_path() else {
            return -1;
        };
        let units: Vec<u16> = p.encode_utf16().collect();
        if buf.is_null() || len == 0 {
            return units.len() as i32;
        }
        let n = units.len().min(len as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(units.as_ptr(), buf, n);
        }
        n as i32
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reg_sz_roundtrip_reads_default_and_named_values() {
            let sub = format!("Software\\ClipxPreviewHandlerTest\\{}", std::process::id());
            let key = reg_create(HKEY_CURRENT_USER, &sub).expect("create test key");
            reg_set_sz(&key, w!(""), "{3A84F9C2-6164-485C-A7D9-4B27F8AC009E}").unwrap();
            reg_set_sz(&key, w!("pdf"), "{0C7FEF07-DCD9-4120-9647-D1CE32F289CD}").unwrap();
            reg_set_sz(&key, w!("pdf#had"), "1").unwrap();
            assert_eq!(
                reg_get_sz(&key, w!("")).unwrap().as_deref(),
                Some("{3A84F9C2-6164-485C-A7D9-4B27F8AC009E}")
            );
            assert_eq!(
                reg_get_sz(&key, w!("pdf")).unwrap().as_deref(),
                Some("{0C7FEF07-DCD9-4120-9647-D1CE32F289CD}")
            );
            assert_eq!(reg_get_sz(&key, w!("pdf#had")).unwrap().as_deref(), Some("1"));
            drop(key);
            let sub_w = wide_z(&sub);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
            }
        }
    }
}

#[cfg(not(windows))]
mod stub {
    #[no_mangle]
    pub extern "system" fn DllGetClassObject() -> i32 {
        -1
    }
    #[no_mangle]
    pub extern "system" fn DllCanUnloadNow() -> i32 {
        1
    }
    #[no_mangle]
    pub extern "system" fn DllRegisterServer() -> i32 {
        -1
    }
    #[no_mangle]
    pub extern "system" fn DllUnregisterServer() -> i32 {
        -1
    }
    #[no_mangle]
    pub extern "system" fn ClipxPreviewRegister() -> i32 {
        -1
    }
    #[no_mangle]
    pub extern "system" fn ClipxPreviewUnregister() -> i32 {
        -1
    }
    #[no_mangle]
    pub extern "system" fn ClipxPreviewDllPath() -> i32 {
        -1
    }
}

#[cfg(windows)]
pub use win::{register, unregister};