//! Explorer / Shell 交互（仅 Windows）：资源管理器窗口检测、路径采集、
//! 就地导航与选中。移植自 WPF FileManagerPathCollector（Explorer 部分）与
//! ExplorerQuickFindController.NavigateAndSelect。
//!
//! COM 调用要求所在线程已 CoInitializeEx；调用方自行保证。

#![cfg(windows)]

use windows::core::{BSTR, Interface};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VariantClear, VARIANT};
use windows::Win32::UI::Shell::{
    Folder, Folder2, FolderItem, FolderItems, IShellFolderViewDual, IShellWindows, IWebBrowser2,
    ShellWindows, ILCreateFromPathW, ILFree, SHGetKnownFolderPath, SHOpenFolderAndSelectItems,
    FOLDERID_Desktop,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IDispatch, CLSCTX_ALL,
};

/// SelectItem 标志（WPF：SELECT|DESELECTOTHERS|ENSUREVISIBLE|FOCUSED）。
const SVSI_SELECT_FLAGS: i32 = 0x1 | 0x4 | 0x8 | 0x10;

// ===================== 窗口检测（纯 Win32，钩子线程安全调用） =====================

pub fn class_name(hwnd: isize) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    unsafe {
        let h = HWND(hwnd as *mut _);
        if h.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let n = GetClassNameW(h, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// 沿 GetParent 父链向上找资源管理器框架（CabinetWClass / ExploreWClass）。
/// 对齐 WPF TryFindExplorerCabinetFrame（EnumWindows 兜底未移植：前台窗口
/// 属 Explorer 进程时父链必命中，未命中即安全放行）。
pub fn find_cabinet_frame(hwnd: isize) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetParent, GA_ROOT, IsWindow};
    unsafe {
        let mut w = HWND(hwnd as *mut _);
        if w.0.is_null() || !IsWindow(Some(w)).as_bool() {
            return None;
        }
        for _ in 0..64 {
            let cls = class_name(w.0 as isize);
            if cls == "CabinetWClass" || cls == "ExploreWClass" {
                return Some(w.0 as isize);
            }
            let Ok(parent) = GetParent(w) else {
                break;
            };
            if parent.0.is_null() {
                break;
            }
            w = parent;
        }
        // Win11 XAML 岛等场景父链断开：退回 GA_ROOT 判一次
        let root = GetAncestor(w, GA_ROOT);
        let cls = class_name(root.0 as isize);
        if cls == "CabinetWClass" || cls == "ExploreWClass" {
            Some(root.0 as isize)
        } else {
            None
        }
    }
}

/// 前台是否桌面（Progman / WorkerW）。
pub fn is_desktop_hwnd(hwnd: isize) -> bool {
    let cls = class_name(hwnd);
    cls == "Progman" || cls == "WorkerW"
}

/// Win32 文本框（地址栏 Edit、重命名框、旧搜索框）。
fn is_win32_text_class(cls: &str) -> bool {
    cls == "Edit" || cls.contains("ComboBox") || cls.to_ascii_lowercase().contains("richedit")
}

/// Win10 搜索带 / Win11 命令栏 XAML 岛：点进原生搜索后焦点在这类窗口上，不是 `Edit`。
fn is_explorer_search_or_xaml_input(cls: &str) -> bool {
    let c = cls.to_ascii_lowercase();
    c.contains("searchbox")
        || c.contains("universalsearchband")
        || c.contains("searcheditbox")
        || c.contains("inputsite")
        || c.contains("desktopchildsitebridge")
        || cls == "Address Band Root"
        || cls.eq_ignore_ascii_case("NetUIHWND")
}

fn is_shell_file_view(cls: &str) -> bool {
    cls == "SHELLDLL_DefView"
}

fn is_explorer_frame_class(cls: &str) -> bool {
    cls == "CabinetWClass" || cls == "ExploreWClass" || cls == "Progman" || cls == "WorkerW"
}

/// 焦点在文件列表（DefView）里才允许快查；搜索框/地址栏/导航树/命令栏都放行给 Explorer。
fn focus_outside_file_list(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetParent;
    unsafe {
        let mut w = hwnd;
        for _ in 0..32 {
            if w.0.is_null() {
                break;
            }
            let cls = class_name(w.0 as isize);
            if is_win32_text_class(&cls) || is_explorer_search_or_xaml_input(&cls) {
                return true;
            }
            if is_shell_file_view(&cls) {
                return false;
            }
            if is_explorer_frame_class(&cls) {
                return true;
            }
            match GetParent(w) {
                Ok(p) if !p.0.is_null() => w = p,
                _ => break,
            }
        }
        true
    }
}

/// 焦点是否在可编辑控件上（地址栏/原生搜索框/重命名框）。仅 Win32 API，<0.1ms。
/// Win11 搜索在命令栏 XAML 岛上，hwndFocus 不是 `Edit`，必须按父链判断。
pub fn focus_is_edit_box(frame: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    // 0 = 前台线程：点进 XAML 搜索后输入可能不在 Cabinet 线程上。
    if gui_thread_is_editing(0) {
        return true;
    }
    unsafe {
        let tid = GetWindowThreadProcessId(HWND(frame as *mut _), None);
        if tid != 0 {
            return gui_thread_is_editing(tid);
        }
    }
    false
}

fn gui_thread_is_editing(tid: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetGUIThreadInfo, GUITHREADINFO, GUI_CARETBLINKING,
    };
    unsafe {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gti).is_err() {
            return false;
        }
        let null = |h: &HWND| h.0.is_null();
        if null(&gti.hwndFocus) {
            return !null(&gti.hwndCaret)
                || (gti.rcCaret.right > gti.rcCaret.left && gti.rcCaret.bottom > gti.rcCaret.top)
                || gti.flags.contains(GUI_CARETBLINKING);
        }
        if focus_outside_file_list(gti.hwndFocus) {
            return true;
        }
        !null(&gti.hwndCaret) && focus_outside_file_list(gti.hwndCaret)
    }
}

/// 光标是否点在对话框内的可编辑控件上（另存为文件名框等）。
pub fn cursor_hits_dialog_edit(dialog: isize) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetCursorPos, GetParent, WindowFromPoint, GA_ROOT,
    };
    if dialog == 0 {
        return false;
    }
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return false;
        }
        let hwnd = WindowFromPoint(pt);
        if hwnd.0.is_null() {
            return false;
        }
        let mut w = hwnd;
        let mut under = false;
        for _ in 0..64 {
            if w.0 as isize == dialog {
                under = true;
                break;
            }
            match GetParent(w) {
                Ok(p) if !p.0.is_null() => w = p,
                _ => break,
            }
        }
        if !under && GetAncestor(hwnd, GA_ROOT).0 as isize != dialog {
            return false;
        }
        let cls = class_name(hwnd.0 as isize);
        cls == "Edit" || cls.contains("ComboBox") || cls.to_lowercase().contains("richedit")
    }
}

// ===================== 路径采集（Shell COM，须在 CoInit 线程） =====================

/// 桌面目录（桌面打字场景的检索根）。
pub fn desktop_dir() -> Option<String> {
    unsafe {
        let pw = SHGetKnownFolderPath(&FOLDERID_Desktop, Default::default(), None).ok()?;
        let s = pw.to_string().ok()?;
        CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

/// 匹配资源管理器框架窗口，读其当前文件夹路径。
/// 直接走 FileJump 同一套采集（STA + LocationURL + 地址栏），不要另起一套 COM。
pub fn explorer_folder_path(frame: isize) -> Option<String> {
    clipx_filejump::collectors::win::explorer_path_for_frame(frame)
}

fn read_browser_path(browser: &IWebBrowser2) -> Option<String> {
    unsafe {
        if let Ok(url) = browser.LocationURL() {
            if let Some(p) = clipx_filejump::collectors::win::url_to_path(&url.to_string()) {
                if std::path::Path::new(&p).is_dir() {
                    return Some(p);
                }
            }
        }
        let doc = browser.Document().ok()?;
        let view: IShellFolderViewDual = doc.cast().ok()?;
        let folder: Folder = view.Folder().ok()?;
        let folder2: Folder2 = folder.cast().ok()?;
        let item = folder2.Self_().ok()?;
        let path = item.Path().ok()?;
        let s = path.to_string();
        if s.is_empty() || !std::path::Path::new(&s).is_dir() {
            None
        } else {
            Some(s)
        }
    }
}

/// 对齐 WPF ExplorerFrameMatches：相等 / 子窗口 / GA_ROOT / 父链包含。
fn frame_matches(frame: isize, hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetParent, IsChild, GA_ROOT,
    };
    if frame == 0 || hwnd == 0 {
        return false;
    }
    unsafe {
        let f = HWND(frame as *mut _);
        let h = HWND(hwnd as *mut _);
        if frame == hwnd {
            return true;
        }
        if IsChild(f, h).as_bool() {
            return true;
        }
        if GetAncestor(h, GA_ROOT).0 as isize == frame {
            return true;
        }
        let mut w = h;
        loop {
            let Ok(p) = GetParent(w) else {
                return false;
            };
            if p.0.is_null() {
                return false;
            }
            if p.0 as isize == frame {
                return true;
            }
            w = p;
        }
    }
}

// ===================== 就地导航 + 选中（M4-c） =====================

/// 在资源管理器中就地导航到目标所在文件夹并选中目标。
/// Shell COM 优先 → 失败回退 SHOpenFolderAndSelectItems。
pub fn navigate_and_select(frame: isize, target_full_path: &str) -> bool {
    let Some((dir, name)) = split_parent(target_full_path) else {
        return false;
    };
    if try_com_navigate_select(frame, &dir, &name) {
        return true;
    }
    reveal_in_explorer(target_full_path)
}

/// 读取指定资源管理器窗口当前选中文件的完整路径（按选中顺序，仅文件项）。
/// 空格快速预览用：COM 失败或未选中返回空 Vec。
pub fn selected_files_for_frame(frame: isize) -> Vec<String> {
    let mut out = Vec::new();
    if frame == 0 {
        return out;
    }
    unsafe {
        let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL)
        else {
            return out;
        };
        let Ok(count) = windows.Count() else {
            return out;
        };
        for i in 0..count {
            let idx = variant_i4(i);
            let Ok(dispatch) = windows.Item(&idx) else { continue };
            let Ok(browser) = dispatch.cast::<IWebBrowser2>() else { continue };
            let Ok(h) = browser.HWND() else { continue };
            if !frame_matches(frame, h.0) {
                continue;
            }
            let Ok(doc) = browser.Document() else { continue };
            let Ok(view) = doc.cast::<IShellFolderViewDual>() else { continue };
            let items: FolderItems = match view.SelectedItems() {
                Ok(v) => v,
                Err(_) => {
                    // 某些视图 SelectedItems 偶发失败：退回焦点项。
                    let Ok(focused) = view.FocusedItem() else { continue };
                    let mut one = Vec::new();
                    if let Ok(p) = focused.Path() {
                        let s = p.to_string();
                        if !s.is_empty() {
                            one.push(s);
                        }
                    }
                    return one;
                }
            };
            let Ok(n) = items.Count() else { continue };
            for j in 0..n {
                let ji = variant_i4(j);
                if let Ok(item) = items.Item(&ji) {
                    let fi: &FolderItem = &item;
                    if let Ok(p) = fi.Path() {
                        let s = p.to_string();
                        if !s.is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    out
}

fn split_parent(path: &str) -> Option<(String, String)> {
    let p = path.trim_end_matches(['\\', '/']);
    let pos = p.rfind(['\\', '/'])?;
    let dir = &p[..pos];
    let name = &p[pos + 1..];
    if dir.is_empty() || name.is_empty() {
        return None;
    }
    Some((dir.to_string(), name.to_string()))
}

fn try_com_navigate_select(frame: isize, target_dir: &str, target_name: &str) -> bool {
    unsafe {
        // 与采集侧同一 CLSID（windows-rs 生成的 ShellWindows 类，
        // 手写 GUID 会 REGDB_E_CLASSNOTREG 导致就地选中恒失败）。
        let Ok(windows) =
            CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL)
        else {
            return false;
        };
        let Ok(count) = windows.Count() else {
            return false;
        };
        for i in 0..count {
            let idx = variant_i4(i);
            let Ok(dispatch) = windows.Item(&idx) else { continue };
            let Ok(browser) = dispatch.cast::<IWebBrowser2>() else { continue };
            let Ok(h) = browser.HWND() else { continue };
            if !frame_matches(frame, h.0) {
                continue;
            }

            // 当前路径不同则就地导航，轮询等导航完成（SSD 通常 <100ms）
            let cur = read_browser_path(&browser).unwrap_or_default();
            if !path_eq(&cur, target_dir) {
                if browser
                    .Navigate(&BSTR::from(target_dir), None, None, None, None)
                    .is_err()
                {
                    continue;
                }
                let mut nav_ok = false;
                for _ in 0..10 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    if let Some(after) = read_browser_path(&browser) {
                        if path_eq(&after, target_dir) {
                            nav_ok = true;
                            break;
                        }
                    } else {
                        break;
                    }
                }
                if !nav_ok {
                    continue;
                }
            }

            // 选中目标（ParseName → SelectItem，SVSI 组合标志）
            let Ok(doc) = browser.Document() else { continue };
            let Ok(view) = doc.cast::<IShellFolderViewDual>() else { continue };
            if select_in_view(&view, target_name) {
                return true;
            }
        }
        false
    }
}

fn path_eq(a: &str, b: &str) -> bool {
    let na = normalize_path_for_cmp(a);
    let nb = normalize_path_for_cmp(b);
    na == nb
}

/// 比较用规范化：/ → \、去尾分隔符、小写（Windows 路径大小写不敏感）。
fn normalize_path_for_cmp(p: &str) -> String {
    p.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// 回退/全盘：复用已开窗口或新开资源管理器窗口并选中目标。
/// 当前窗口不动——全盘命中不应劫持用户正在看的文件夹。
pub fn reveal_in_explorer(full_path: &str) -> bool {
    unsafe {
        let pidl = ILCreateFromPathW(&windows::core::HSTRING::from(full_path));
        if pidl.is_null() {
            return false;
        }
        let ok = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
        ILFree(Some(pidl as *const _));
        ok
    }
}

// ===================== 桌面就地选中 =====================

/// 桌面检索根的就地选中：桌面不在 IShellWindows 枚举里（frame 永远
/// 匹配不上，之前恒走新窗口兜底），只能走 DefView 的 OBJID_NATIVEOM
/// 拿 IShellFolderViewDual 再 SelectItem。全程 COM，无跨进程内存。
/// 任一步失败回 false，调用方回退 reveal（行为与之前一致，不退化）。
pub fn select_on_desktop(target_full_path: &str) -> bool {
    let mut stage = "split";
    let mut hr_last = 0i32;
    let mut n_candidates = 0usize;
    let ok = loop {
        let Some((dir, name)) = split_parent(target_full_path) else {
            break false;
        };
        stage = "desktop_dir";
        let Some(desktop) = desktop_dir() else {
            break false;
        };
        stage = "parent_check";
        // 仅直属子项；桌面树下深层暂走 reveal（与之前一致）
        if !path_eq(&dir, &desktop) {
            break false;
        }
        stage = "defview";
        // Progman 优先、WorkerW 依次试：Win11 下可能有多个带 DefView 的
        // 隐藏窗口，首个未必是当前桌面，逐个试到选中为止。
        let defviews = desktop_defview_hwnds();
        n_candidates = defviews.len();
        if defviews.is_empty() {
            break false;
        }
        stage = "view";
        let mut selected = false;
        for dv in &defviews {
            match try_view_of_defview(*dv) {
                Ok(view) => {
                    stage = "select";
                    if select_in_view(&view, &name) {
                        selected = true;
                    }
                    // 有视图：选中成败都落定，不再换窗（避免误选别的 DefView）
                    break;
                }
                Err(hr) => {
                    hr_last = hr;
                }
            }
        }
        break selected;
    };
    crate::win_popup::write_data_log(
        "qf_desk.log",
        &format!(
            "desk stage={stage} ok={ok} hr={hr_last:#x} candidates={n_candidates} target={target_full_path}"
        ),
    );
    ok
}

/// 选中复用：try_com 与桌面共用（ParseName → SelectItem）。
fn select_in_view(view: &IShellFolderViewDual, target_name: &str) -> bool {
    unsafe {
        let Ok(folder) = view.Folder() else { return false };
        let Ok(item) = folder.ParseName(&BSTR::from(target_name)) else { return false };
        let Ok(disp) = item.cast::<IDispatch>() else { return false };
        let mut v = variant_dispatch(disp);
        let selected = view.SelectItem(&v, SVSI_SELECT_FLAGS).is_ok();
        let _ = VariantClear(&mut v);
        selected
    }
}

/// DefView 的原生视图（OBJID_NATIVEOM），失败回 HRESULT。
fn try_view_of_defview(defview: isize) -> Result<IShellFolderViewDual, i32> {
    use windows::Win32::UI::Accessibility::AccessibleObjectFromWindow;
    unsafe {
        let mut pv = std::ptr::null_mut();
        match AccessibleObjectFromWindow(
            HWND(defview as *mut _),
            0xFFFFFFF0, // OBJID_NATIVEOM
            &IShellFolderViewDual::IID,
            &mut pv,
        ) {
            Ok(()) if !pv.is_null() => Ok(IShellFolderViewDual::from_raw(pv)),
            Ok(()) => Err(0),
            Err(e) => Err(e.code().0),
        }
    }
}

/// 桌面 DefView 候选：Progman 的在前，Win10+ 各 WorkerW 下的按枚举序跟后。
fn desktop_defview_hwnds() -> Vec<isize> {
    use windows::Win32::Foundation::{BOOL, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, FindWindowExW};
    use windows::core::w;

    struct Ctx {
        progman: Option<isize>,
        workers: Vec<isize>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        let cls = class_name(hwnd.0 as isize);
        if cls != "Progman" && cls != "WorkerW" {
            return BOOL(1);
        }
        let Ok(def) = FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), w!("")) else {
            return BOOL(1);
        };
        if def.0.is_null() {
            return BOOL(1);
        }
        if cls == "Progman" {
            ctx.progman = Some(def.0 as isize);
        } else if !ctx.workers.iter().any(|x| *x == def.0 as isize) {
            ctx.workers.push(def.0 as isize);
        }
        BOOL(1)
    }

    unsafe {
        let mut ctx = Ctx {
            progman: None,
            workers: Vec::new(),
        };
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        ctx.progman.into_iter().chain(ctx.workers).collect()
    }
}

// ===================== VARIANT 构造（windows 0.59 无高层封装） =====================

fn variant_i4(v: i32) -> VARIANT {
    use windows::Win32::System::Variant::VT_I4;
    let mut var = VARIANT::default();
    unsafe {
        // VARIANT_0.Anonymous 是 ManuallyDrop<VARIANT_0_0>，写入需显式解引用
        (*var.Anonymous.Anonymous).vt = VT_I4;
        (*var.Anonymous.Anonymous).Anonymous.lVal = v;
    }
    var
}

fn variant_dispatch(d: IDispatch) -> VARIANT {
    use windows::Win32::System::Variant::VT_DISPATCH;
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_DISPATCH;
        (*var.Anonymous.Anonymous).Anonymous.pdispVal =
            core::mem::ManuallyDrop::new(Some(d));
    }
    var
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_parent_paths() {
        assert_eq!(
            split_parent(r"C:\foo\bar.txt"),
            Some((r"C:\foo".into(), "bar.txt".into()))
        );
        assert_eq!(split_parent(r"C:\bar.txt"), Some(("C:".into(), "bar.txt".into())));
        assert_eq!(split_parent(r"C:\"), None);
        assert_eq!(split_parent("bar.txt"), None);
    }

    #[test]
    fn path_cmp_ignores_case_and_slashes() {
        assert!(path_eq(r"C:\Foo\Bar", "c:/foo/bar/"));
        assert!(!path_eq(r"C:\Foo", r"C:\Foo2"));
    }

    #[test]
    fn desktop_select_rejects_non_desktop_paths() {
        // 纯路径判定、无窗口副作用：盘外路径必回 false（桌面 COM 碰不到）。
        assert!(!select_on_desktop(r"C:\definitely-not-desktop\xyz.txt"));
        assert!(!select_on_desktop("not-a-path"));
    }

    #[test]
    fn explorer_chrome_classes_are_detected() {
        assert!(is_win32_text_class("Edit"));
        assert!(is_win32_text_class("ComboBox"));
        assert!(is_explorer_search_or_xaml_input(
            "Windows.UI.Input.InputSite.WindowClass"
        ));
        assert!(is_explorer_search_or_xaml_input(
            "Microsoft.UI.Content.DesktopChildSiteBridge"
        ));
        assert!(is_explorer_search_or_xaml_input("UniversalSearchBand"));
        assert!(is_explorer_search_or_xaml_input("SearchBox"));
        assert!(is_explorer_search_or_xaml_input("Address Band Root"));
        assert!(!is_explorer_search_or_xaml_input("DirectUIHWND"));
        assert!(is_shell_file_view("SHELLDLL_DefView"));
        assert!(!is_shell_file_view("DirectUIHWND"));
    }
}
