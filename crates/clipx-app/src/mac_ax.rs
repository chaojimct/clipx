//! macOS 辅助功能（AX）公共层：对应 Windows 的 UIA / GetGUIThreadInfo / GetWindowRect。
//!
//! 文件夹跳转（识别打开/存储面板、读 Finder 目录）、行内补全（光标位置、输入框角色）、
//! 密码库（安全输入框识别）都靠它。所有坐标都是 **CG 全局坐标**（原点在主屏左上、y 向下），
//! 与 Windows 屏幕坐标同向；落到 AppKit 窗口前用 [`cg_to_appkit_top`] 换算。
//!
//! 需要「辅助功能」授权（与键盘钩子同一份授权）；未授权时所有查询返回 None。
//! AX 调用可能被卡住的宿主拖慢，统一设了消息超时（[`MESSAGE_TIMEOUT_S`]）。

#![cfg(target_os = "macos")]

use std::ffi::c_void;

type CFTypeRef = *const c_void;
type AXUIElementRef = *const c_void;
type CFStringRef = *const c_void;
type AXError = i32;

const AX_OK: AXError = 0;
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
// AXValueType
const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;
const AX_VALUE_CGRECT: u32 = 3;
const AX_VALUE_CFRANGE: u32 = 4;
/// `kCFNumberSInt64Type`。
const CF_NUMBER_SINT64: isize = 4;
/// 单次 AX 消息超时（秒）。卡死的宿主最多拖慢这么久。
const MESSAGE_TIMEOUT_S: f32 = 0.25;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CFRange {
    location: isize,
    length: isize,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        e: AXUIElementRef,
        attr: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyParameterizedAttributeValue(
        e: AXUIElementRef,
        attr: CFStringRef,
        param: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(e: AXUIElementRef, attr: CFStringRef, value: CFTypeRef)
        -> AXError;
    fn AXUIElementPerformAction(e: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementGetPid(e: AXUIElementRef, pid: *mut i32) -> AXError;
    fn AXUIElementSetMessagingTimeout(e: AXUIElementRef, secs: f32) -> AXError;
    fn AXUIElementGetTypeID() -> usize;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    fn AXValueCreate(kind: u32, ptr: *const c_void) -> CFTypeRef;
    fn AXValueGetTypeID() -> usize;
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFURLGetTypeID() -> usize;
    fn CFBooleanGetValue(b: CFTypeRef) -> bool;
    fn CFStringCreateWithBytes(
        alloc: CFTypeRef,
        bytes: *const u8,
        len: isize,
        enc: u32,
        external: bool,
    ) -> CFStringRef;
    fn CFStringGetLength(s: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
    fn CFStringGetCString(s: CFStringRef, buf: *mut u8, size: isize, enc: u32) -> bool;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFURLGetString(u: CFTypeRef) -> CFStringRef;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> bool;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(n: CFTypeRef, kind: isize, out: *mut c_void) -> bool;
    static kCFBooleanTrue: CFTypeRef;
}

/// 拥有一份 CF 引用（Create/Copy 规则），drop 时 CFRelease。
struct Owned(CFTypeRef);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 只包装 Create/Copy 得到或已 CFRetain 的引用。
            unsafe { CFRelease(self.0) };
        }
    }
}

// SAFETY: AXUIElement / CF 不可变对象可跨线程使用（AX API 线程安全）。
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

fn cfstr(s: &str) -> Owned {
    // SAFETY: bytes 指向有效 UTF-8；返回的 CFString 由 Owned 释放。
    Owned(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            CF_STRING_ENCODING_UTF8,
            false,
        )
    })
}

fn cf_to_string(s: CFTypeRef) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: 先核对类型再按 CFString 读取；缓冲区按最大编码长度分配。
    unsafe {
        if CFGetTypeID(s) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(s);
        let cap = CFStringGetMaximumSizeForEncoding(len, CF_STRING_ENCODING_UTF8) + 1;
        let mut buf = vec![0u8; cap.max(1) as usize];
        if !CFStringGetCString(s, buf.as_mut_ptr(), cap, CF_STRING_ENCODING_UTF8) {
            return None;
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        buf.truncate(end);
        String::from_utf8(buf).ok()
    }
}

/// 一个 AX 元素（自持引用）。
pub struct Elem(Owned);

impl Clone for Elem {
    fn clone(&self) -> Self {
        // SAFETY: self 持有有效引用，Retain 一份交给新的 Owned。
        Elem(Owned(unsafe { CFRetain(self.raw()) }))
    }
}

impl Elem {
    fn from_create(r: AXUIElementRef) -> Option<Elem> {
        if r.is_null() {
            return None;
        }
        // SAFETY: r 为新创建的 AX 元素。
        unsafe { AXUIElementSetMessagingTimeout(r, MESSAGE_TIMEOUT_S) };
        Some(Elem(Owned(r)))
    }

    /// 借用的元素（数组成员等）：Retain 一份变成自持。
    fn from_borrowed(r: CFTypeRef) -> Option<Elem> {
        if r.is_null() {
            return None;
        }
        // SAFETY: 核对类型后 Retain，所有权交给 Owned。
        unsafe {
            if CFGetTypeID(r) != AXUIElementGetTypeID() {
                return None;
            }
            Some(Elem(Owned(CFRetain(r))))
        }
    }

    fn raw(&self) -> AXUIElementRef {
        self.0 .0
    }

    fn copy_attr(&self, name: &str) -> Option<Owned> {
        let key = cfstr(name);
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: key/self 有效；成功时 out 为 Copy 规则引用。
        let err = unsafe { AXUIElementCopyAttributeValue(self.raw(), key.0, &mut out) };
        if err != AX_OK || out.is_null() {
            return None;
        }
        Some(Owned(out))
    }

    /// 字符串属性（AXRole / AXSubrole / AXTitle / AXValue / AXIdentifier …）。
    pub fn string(&self, name: &str) -> Option<String> {
        let v = self.copy_attr(name)?;
        cf_to_string(v.0)
    }

    pub fn bool_attr(&self, name: &str) -> Option<bool> {
        let v = self.copy_attr(name)?;
        // SAFETY: 核对类型后读取。
        unsafe {
            if CFGetTypeID(v.0) != CFBooleanGetTypeID() {
                return None;
            }
            Some(CFBooleanGetValue(v.0))
        }
    }

    /// 元素属性（AXFocusedWindow / AXParent / AXFocusedUIElement …）。
    pub fn elem(&self, name: &str) -> Option<Elem> {
        let v = self.copy_attr(name)?;
        // SAFETY: 核对类型；把 Copy 得到的所有权直接转交。
        unsafe {
            if CFGetTypeID(v.0) != AXUIElementGetTypeID() {
                return None;
            }
        }
        let r = v.0;
        std::mem::forget(v);
        // SAFETY: r 为 AX 元素且已持有一份引用。
        unsafe { AXUIElementSetMessagingTimeout(r, MESSAGE_TIMEOUT_S) };
        Some(Elem(Owned(r)))
    }

    /// 元素数组属性（AXChildren / AXWindows / AXSheets …），最多取 `max` 个。
    pub fn elems(&self, name: &str, max: usize) -> Vec<Elem> {
        let Some(v) = self.copy_attr(name) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // SAFETY: 核对数组类型；成员为借用，from_borrowed 会 Retain。
        unsafe {
            if CFGetTypeID(v.0) != CFArrayGetTypeID() {
                return out;
            }
            let n = CFArrayGetCount(v.0).max(0) as usize;
            for i in 0..n.min(max) {
                if let Some(e) = Elem::from_borrowed(CFArrayGetValueAtIndex(v.0, i as isize)) {
                    out.push(e);
                }
            }
        }
        out
    }

    /// URL 属性（AXDocument / AXURL）转字符串；AXDocument 有的宿主给 CFString。
    pub fn url_string(&self, name: &str) -> Option<String> {
        let v = self.copy_attr(name)?;
        // SAFETY: 按类型分别读取。
        unsafe {
            let t = CFGetTypeID(v.0);
            if t == CFStringGetTypeID() {
                return cf_to_string(v.0);
            }
            if t == CFURLGetTypeID() {
                return cf_to_string(CFURLGetString(v.0));
            }
        }
        None
    }

    fn value_struct<T: Default>(&self, name: &str, kind: u32) -> Option<T> {
        let v = self.copy_attr(name)?;
        let mut out = T::default();
        // SAFETY: 核对 AXValue 类型；out 尺寸与 kind 对应。
        unsafe {
            if CFGetTypeID(v.0) != AXValueGetTypeID() {
                return None;
            }
            if !AXValueGetValue(v.0, kind, &mut out as *mut T as *mut c_void) {
                return None;
            }
        }
        Some(out)
    }

    /// 元素矩形（CG 全局坐标）：`(x, y, w, h)`。
    pub fn frame(&self) -> Option<(f64, f64, f64, f64)> {
        let p: CGPoint = self.value_struct("AXPosition", AX_VALUE_CGPOINT)?;
        let s: CGSize = self.value_struct("AXSize", AX_VALUE_CGSIZE)?;
        Some((p.x, p.y, s.width, s.height))
    }

    pub fn role(&self) -> String {
        self.string("AXRole").unwrap_or_default()
    }

    pub fn subrole(&self) -> String {
        self.string("AXSubrole").unwrap_or_default()
    }

    pub fn pid(&self) -> i32 {
        let mut pid = 0;
        // SAFETY: self 有效。
        unsafe { AXUIElementGetPid(self.raw(), &mut pid) };
        pid
    }

    /// 选区（光标）范围：`(起点, 长度)`，按 UTF-16 计。
    pub fn selected_range(&self) -> Option<(isize, isize)> {
        let r: CFRange = self.value_struct("AXSelectedTextRange", AX_VALUE_CFRANGE)?;
        Some((r.location, r.length))
    }

    /// 输入法是否正在组字（存在非空的标记文本区间；宿主不暴露该属性时为 false）。
    pub fn is_composing(&self) -> bool {
        self.value_struct::<CFRange>("AXTextInputMarkedRange", AX_VALUE_CFRANGE)
            .is_some_and(|r| r.length > 0)
    }

    /// 文本区间的屏幕矩形（`AXBoundsForRange`）。
    pub fn bounds_for_range(&self, loc: isize, len: isize) -> Option<(f64, f64, f64, f64)> {
        let range = CFRange {
            location: loc.max(0),
            length: len.max(0),
        };
        // SAFETY: range 为有效 CFRange；AXValueCreate 结果由 Owned 释放。
        let param = Owned(unsafe {
            AXValueCreate(AX_VALUE_CFRANGE, &range as *const CFRange as *const c_void)
        });
        if param.0.is_null() {
            return None;
        }
        let key = cfstr("AXBoundsForRange");
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: 参数均有效；成功时 out 为 Copy 规则引用。
        let err = unsafe {
            AXUIElementCopyParameterizedAttributeValue(self.raw(), key.0, param.0, &mut out)
        };
        if err != AX_OK || out.is_null() {
            return None;
        }
        let out = Owned(out);
        let mut rect = CGRect::default();
        // SAFETY: 核对类型后读取 CGRect。
        unsafe {
            if CFGetTypeID(out.0) != AXValueGetTypeID()
                || !AXValueGetValue(out.0, AX_VALUE_CGRECT, &mut rect as *mut CGRect as *mut c_void)
            {
                return None;
            }
        }
        Some((rect.origin.x, rect.origin.y, rect.size.width, rect.size.height))
    }

    /// 写字符串属性（如把「前往文件夹」输入框的 AXValue 设为路径）。
    pub fn set_string(&self, name: &str, value: &str) -> bool {
        let key = cfstr(name);
        let v = cfstr(value);
        // SAFETY: 参数均有效。
        unsafe { AXUIElementSetAttributeValue(self.raw(), key.0, v.0) == AX_OK }
    }

    /// 把元素设为焦点（`AXFocused = true`）。
    pub fn focus(&self) -> bool {
        let key = cfstr("AXFocused");
        // SAFETY: kCFBooleanTrue 为系统常量。
        unsafe { AXUIElementSetAttributeValue(self.raw(), key.0, kCFBooleanTrue) == AX_OK }
    }

    /// 执行动作（AXPress / AXRaise / AXConfirm …）。
    pub fn perform(&self, action: &str) -> bool {
        let a = cfstr(action);
        // SAFETY: 参数均有效。
        unsafe { AXUIElementPerformAction(self.raw(), a.0) == AX_OK }
    }

    /// 广度优先找第一个满足 `pred` 的后代（含自身），最多访问 `budget` 个节点。
    pub fn find(&self, budget: usize, pred: &dyn Fn(&Elem) -> bool) -> Option<Elem> {
        let mut queue: std::collections::VecDeque<Elem> = std::collections::VecDeque::new();
        let mut seen = 0usize;
        if pred(self) {
            return Elem::from_borrowed(self.raw());
        }
        queue.extend(self.elems("AXChildren", 64));
        while let Some(e) = queue.pop_front() {
            seen += 1;
            if seen > budget {
                break;
            }
            if pred(&e) {
                return Some(e);
            }
            queue.extend(e.elems("AXChildren", 64));
        }
        None
    }

    /// 广度优先收集满足 `pred` 的后代（不含自身），最多访问 `budget` 个节点、收 `max` 个。
    pub fn find_all(&self, budget: usize, max: usize, pred: &dyn Fn(&Elem) -> bool) -> Vec<Elem> {
        let mut out = Vec::new();
        let mut queue: std::collections::VecDeque<Elem> = self.elems("AXChildren", 64).into();
        let mut seen = 0usize;
        while let Some(e) = queue.pop_front() {
            seen += 1;
            if seen > budget || out.len() >= max {
                break;
            }
            queue.extend(e.elems("AXChildren", 64));
            if pred(&e) {
                out.push(e);
            }
        }
        out
    }

    /// 是否同一个 AX 元素（`CFEqual`；同一控件每次查询拿到的引用不同）。
    pub fn same(&self, other: &Elem) -> bool {
        // SAFETY: 两个引用均有效。
        unsafe { CFEqual(self.raw(), other.raw()) }
    }

    /// 整数属性（`AXNumberOfCharacters` 等）。
    pub fn int_attr(&self, name: &str) -> Option<i64> {
        let v = self.copy_attr(name)?;
        let mut out: i64 = 0;
        // SAFETY: 核对 CFNumber 类型后按 SInt64 读取。
        unsafe {
            if CFGetTypeID(v.0) != CFNumberGetTypeID() {
                return None;
            }
            if !CFNumberGetValue(v.0, CF_NUMBER_SINT64, &mut out as *mut i64 as *mut c_void) {
                return None;
            }
        }
        Some(out)
    }
}

/// 是否已获辅助功能授权。
pub fn trusted() -> bool {
    // SAFETY: 无参数系统调用。
    unsafe { AXIsProcessTrusted() }
}

/// 某应用的根 AX 元素。
pub fn app(pid: i32) -> Option<Elem> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: 任意 pid 都安全（不存在时后续查询失败）。
    Elem::from_create(unsafe { AXUIElementCreateApplication(pid) })
}

/// 系统级焦点元素（任意应用里当前持有键盘焦点的控件）。
pub fn focused_element() -> Option<Elem> {
    if !trusted() {
        return None;
    }
    // SAFETY: 无参数系统调用。
    let sys = Elem::from_create(unsafe { AXUIElementCreateSystemWide() })?;
    sys.elem("AXFocusedUIElement")
}

/// 某应用当前焦点窗口（含 sheet 时取 sheet：打开/存储面板常以 sheet 形式挂在文档窗上）。
pub fn focused_window(pid: i32) -> Option<Elem> {
    let a = app(pid)?;
    let w = a.elem("AXFocusedWindow")?;
    if let Some(sheet) = w.elems("AXSheets", 4).into_iter().next() {
        return Some(sheet);
    }
    if let Some(sheet) = w
        .elems("AXChildren", 64)
        .into_iter()
        .find(|c| c.role() == "AXSheet")
    {
        return Some(sheet);
    }
    Some(w)
}

/// 某应用的全部窗口（不含 sheet）。
pub fn windows(pid: i32) -> Vec<Elem> {
    app(pid).map(|a| a.elems("AXWindows", 32)).unwrap_or_default()
}

/// 焦点控件的光标矩形（CG 全局坐标）。拿不到真实光标时返回 None。
///
/// 选区长度为 0 时，`AXBoundsForRange(loc, 0)` 在不少宿主（Chrome、Electron）里返回零尺寸；
/// 先试 `(loc, 1)` 取下一个字符、再退回前一个字符的右缘，最后才用零宽矩形。
pub fn caret_rect(e: &Elem) -> Option<(f64, f64, f64, f64)> {
    let (loc, len) = e.selected_range()?;
    let usable = |r: (f64, f64, f64, f64)| r.3 > 1.0 && !(r.0 == 0.0 && r.1 == 0.0);
    if len > 0 {
        if let Some(r) = e.bounds_for_range(loc, len).filter(|r| usable(*r)) {
            return Some((r.0, r.1, 1.0, r.3));
        }
    }
    if loc > 0 {
        if let Some(r) = e.bounds_for_range(loc - 1, 1).filter(|r| usable(*r)) {
            return Some((r.0 + r.2, r.1, 1.0, r.3));
        }
    }
    if let Some(r) = e.bounds_for_range(loc, 1).filter(|r| usable(*r)) {
        return Some((r.0, r.1, 1.0, r.3));
    }
    e.bounds_for_range(loc, 0).filter(|r| usable(*r))
}

/// 是否文本输入控件（行内补全 / 填充锚点只在这些控件上工作）。
pub fn is_text_input(e: &Elem) -> bool {
    matches!(
        e.role().as_str(),
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
    ) || e.bool_attr("AXEditable") == Some(true)
}

/// 是否密码框（`AXSecureTextField`）。
pub fn is_secure(e: &Elem) -> bool {
    e.subrole() == "AXSecureTextField" || e.role() == "AXSecureTextField"
}

/// 主屏高度（pt）：CG ↔ AppKit 纵坐标换算用。非主线程也可调（CGDisplay）。
pub fn main_screen_height() -> f64 {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(id: u32) -> CGRect;
    }
    // SAFETY: 无副作用的显示器查询。
    unsafe { CGDisplayBounds(CGMainDisplayID()).size.height }
}

/// 点 `(x, y)`（CG）所在显示器的边界（CG：`l, t, r, b`），非主线程可调。
/// 不扣菜单栏/Dock（那需要主线程 NSScreen）；落窗时 `mac_win::place` 会再夹一次可见区。
pub fn display_bounds_at(x: f64, y: f64) -> Option<(f64, f64, f64, f64)> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetDisplaysWithPoint(p: CGPoint, max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayBounds(id: u32) -> CGRect;
    }
    let mut id = 0u32;
    let mut n = 0u32;
    // SAFETY: 输出缓冲为 1 个元素，与 max 一致。
    let err = unsafe { CGGetDisplaysWithPoint(CGPoint { x, y }, 1, &mut id, &mut n) };
    if err != 0 || n == 0 {
        return None;
    }
    // SAFETY: id 来自上面的系统查询。
    let r = unsafe { CGDisplayBounds(id) };
    Some((r.origin.x, r.origin.y, r.origin.x + r.size.width, r.origin.y + r.size.height))
}

/// 系统首选语言标签（如 `zh-Hans-CN`）。
pub fn preferred_language() -> Option<String> {
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFTypeRef;
    }
    // SAFETY: 数组按 Copy 规则持有，Owned 负责释放；元素为借用。
    unsafe {
        let arr = CFLocaleCopyPreferredLanguages();
        if arr.is_null() {
            return None;
        }
        let arr = Owned(arr);
        if CFArrayGetCount(arr.0) <= 0 {
            return None;
        }
        cf_to_string(CFArrayGetValueAtIndex(arr.0, 0))
    }
}

/// 距最近一次键鼠输入的秒数。
pub fn system_idle_secs() -> u64 {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    // kCGEventSourceStateCombinedSessionState = 0；kCGAnyInputEventType = !0
    // SAFETY: 纯查询。
    let s = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
    if s.is_finite() && s > 0.0 {
        s as u64
    } else {
        0
    }
}

/// 会话是否锁屏或已切到其他用户。
pub fn session_locked() -> Option<bool> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGSessionCopyCurrentDictionary() -> CFTypeRef;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    }
    // SAFETY: 字典按 Copy 规则持有；值为借用并核对类型。
    unsafe {
        let d = CGSessionCopyCurrentDictionary();
        if d.is_null() {
            return None;
        }
        let d = Owned(d);
        let flag = |key: &str| -> Option<bool> {
            let k = cfstr(key);
            let v = CFDictionaryGetValue(d.0, k.0);
            if v.is_null() {
                return None;
            }
            let t = CFGetTypeID(v);
            if t == CFBooleanGetTypeID() {
                return Some(CFBooleanGetValue(v));
            }
            if t == CFNumberGetTypeID() {
                let mut n: i64 = 0;
                if CFNumberGetValue(v, CF_NUMBER_SINT64, &mut n as *mut i64 as *mut c_void) {
                    return Some(n != 0);
                }
            }
            None
        };
        let locked = flag("CGSSessionScreenIsLocked").unwrap_or(false);
        let on_console = flag("kCGSSessionOnConsoleKey").unwrap_or(true);
        Some(locked || !on_console)
    }
}

/// CG 纵坐标（顶边，y 向下）→ AppKit 纵坐标（顶边，y 向上）。
pub fn cg_to_appkit_top(cg_top: f64) -> f64 {
    main_screen_height() - cg_top
}

/// 诊断：打印元素子树（`--ax-probe`）。
pub fn dump(e: &Elem, depth: usize, max_depth: usize, out: &mut String, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let pad = "  ".repeat(depth);
    let f = e
        .frame()
        .map(|f| format!(" [{:.0},{:.0} {:.0}x{:.0}]", f.0, f.1, f.2, f.3))
        .unwrap_or_default();
    out.push_str(&format!(
        "{pad}{} sub={} id={:?} title={:?} value={:?} doc={:?}{f}\n",
        e.role(),
        e.subrole(),
        e.string("AXIdentifier").unwrap_or_default(),
        e.string("AXTitle").unwrap_or_default(),
        e.string("AXValue")
            .map(|v| v.chars().take(60).collect::<String>())
            .unwrap_or_default(),
        e.url_string("AXDocument").unwrap_or_default(),
    ));
    if depth >= max_depth {
        return;
    }
    for c in e.elems("AXChildren", 48) {
        dump(&c, depth + 1, max_depth, out, budget);
    }
}
