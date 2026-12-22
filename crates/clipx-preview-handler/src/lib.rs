//! Clipx Windows Shell 预览处理器（IPreviewHandler，进程内 COM DLL）。
//!
//! 资源管理器在预览窗格里加载本 DLL，按扩展名把文件交给 `clipx-doc` 解析，
//! 再用 GDI 画到 Explorer 提供的子窗口里（解析与绘制的细节见 `content.rs`
//! 与 `render.rs`）。注册只写 HKCU（当前用户），关闭插件时恢复原状；
//! 详见 `register` / `unregister`。
//!
//! 产物 `clipx_preview_handler.dll` 与 `clipx.exe` 同目录分发。

#![allow(non_snake_case)]

mod content;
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
    use windows::Win32::System::Com::IStream;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IInitializeWithFile, IInitializeWithFile_Impl, IInitializeWithStream, IInitializeWithStream_Impl,
    };
    use windows::Win32::UI::Shell::{
        IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerVisuals, IPreviewHandlerVisuals_Impl,
    };
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, MSG, SetParent, WM_KEYDOWN, WM_SYSKEYDOWN};

    use crate::content::SUPPORTED_EXTS;
    use crate::render::{create_ui, LoadSource, Ui};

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
    const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

    // ------------------------------------------------------------ COM 对象

    #[derive(Default)]
    #[implement(
        IPreviewHandler,
        IInitializeWithFile,
        IInitializeWithStream,
        IObjectWithSite,
        IOleWindow,
        IPreviewHandlerVisuals
    )]
    struct Handler {
        ui: RefCell<Option<Box<Ui>>>,
        path: RefCell<Option<String>>,
        bytes: RefCell<Option<Vec<u8>>>,
        site: RefCell<Option<IUnknown>>,
    }

    impl Handler {
        fn new() -> Self {
            Self::default()
        }
    }

    impl Handler_Impl {
        fn with_ui(&self, f: impl FnOnce(&mut Ui)) {
            let mut guard = self.ui.borrow_mut();
            if let Some(ui) = guard.as_mut() {
                if ui.hwnd.0.is_null() || unsafe { !IsWindow(Some(ui.hwnd)).as_bool() } {
                    // 窗口被宿主销毁了（例如预览窗被关掉）：释放旧对象。
                    *guard = None;
                } else {
                    f(ui);
                    return;
                }
            }
        }
    }

    impl IPreviewHandler_Impl for Handler_Impl {
        fn SetWindow(&self, hwnd: HWND, prc: *const RECT) -> Result<()> {
            if prc.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let rc = unsafe { *prc };
            let mut guard = self.ui.borrow_mut();
            if let Some(ui) = guard.as_mut() {
                if !ui.hwnd.0.is_null() && unsafe { IsWindow(Some(ui.hwnd)).as_bool() } {
                    if ui.parent != hwnd {
                        unsafe {
                            let _ = SetParent(ui.hwnd, Some(hwnd));
                        }
                    }
                    ui.set_rect(&rc);
                    return Ok(());
                }
                *guard = None;
            }
            match create_ui(hwnd, &rc) {
                Ok(ui) => {
                    *guard = Some(ui);
                    Ok(())
                }
                Err(_) => Err(E_FAIL.into()),
            }
        }

        fn SetRect(&self, prc: *const RECT) -> Result<()> {
            if prc.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let rc = unsafe { *prc };
            self.with_ui(|ui| ui.set_rect(&rc));
            Ok(())
        }

        fn DoPreview(&self) -> Result<()> {
            let source = if let Some(p) = self.path.borrow().clone() {
                Some(LoadSource::Path(p))
            } else {
                self.bytes.borrow().clone().map(LoadSource::Bytes)
            };
            let mut guard = self.ui.borrow_mut();
            if let Some(ui) = guard.as_mut() {
                if !ui.hwnd.0.is_null() && unsafe { IsWindow(Some(ui.hwnd)).as_bool() } {
                    match source {
                        Some(src) => ui.start_load(src),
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
            self.bytes.borrow_mut().take();
            self.site.borrow_mut().take();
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
            self.bytes.borrow_mut().take();
            *self.site.borrow_mut() = None;
            Ok(())
        }
    }

    impl IInitializeWithStream_Impl for Handler_Impl {
        fn Initialize(&self, pstream: Ref<'_, IStream>, _grfmode: u32) -> Result<()> {
            let stream = pstream.ok()?;
            let mut data: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut read: u32 = 0;
                let hr = unsafe {
                    stream.Read(
                        buf.as_mut_ptr() as *mut c_void,
                        buf.len() as u32,
                        Some(&mut read),
                    )
                };
                hr.ok()?;
                if read == 0 {
                    break;
                }
                if data.len() + read as usize > MAX_STREAM_BYTES {
                    return Err(E_FAIL.into());
                }
                data.extend_from_slice(&buf[..read as usize]);
            }
            *self.bytes.borrow_mut() = Some(data);
            self.path.borrow_mut().take();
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

    /// 注册预览处理器到当前用户（HKCU）：
    /// - `CLSID\{…}` / `InprocServer32` 指向 DLL；
    /// - `PreviewHandlers` 列出处理器；
    /// - 为每个支持扩展名写 `HKCU\Software\Classes\.ext\shellex\{8895…}` 映射；
    /// - 原 HKCU 映射备份到 `CLSID\{…}\ClipxBackup`，关闭时恢复。
    pub fn register() -> std::result::Result<(), String> {
        let dll = module_path()?;
        let _clsid = reg_create(HKEY_CURRENT_USER, CLSID_KEY_PATH)?;
        reg_set_sz(&_clsid, w!(""), DISPLAY_NAME)?;
        reg_set_sz(&_clsid, w!("DisplayName"), DISPLAY_NAME)?;
        reg_set_sz(&_clsid, w!("AppID"), PREVIEW_HOST_APPID)?;
        let inproc = reg_create(
            HKEY_CURRENT_USER,
            &format!("{CLSID_KEY_PATH}\\InprocServer32"),
        )?;
        reg_set_sz(&inproc, w!(""), &dll)?;
        reg_set_sz(&inproc, w!("ThreadingModel"), "Apartment")?;
        drop(inproc);
        let backup = reg_create(HKEY_CURRENT_USER, &format!("{CLSID_KEY_PATH}\\ClipxBackup"))?;

        for ext in SUPPORTED_EXTS {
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

        for ext in SUPPORTED_EXTS {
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

        if let Ok(Some(ph)) = reg_open(HKEY_CURRENT_USER, PREVIEW_HANDLERS_PATH, true) {
            let guid_name = wide_z(CLSID_HANDLER_STR);
            reg_delete_value(&ph, PCWSTR(guid_name.as_ptr()));
        }

        let cls_w = wide_z(CLSID_KEY_PATH);
        unsafe {
            // 清理 CLSID 子树（含 InprocServer32 / ClipxBackup），不存在也不算失败。
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(cls_w.as_ptr()));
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