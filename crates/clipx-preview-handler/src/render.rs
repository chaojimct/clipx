//! 资源管理器预览窗格内的绘制层：子窗口 + GDI 双缓冲。
//!
//! 设计取舍：
//! - 预览处理器是进程内 COM，Explorer 在 UI 线程调用我们，任何阻塞都会卡整
//!   个资源管理器。所以解析/解码/PDF 光栅全部在后台线程，UI 线程只做 GDI
//!   绘制；结果通过 `PostMessageW(WM_APP+…)` 回投，代际（generation）防止
//!   快速切换文件时旧结果覆盖新文件。
//! - 文字流式排版在 UI 线程完成一次并缓存；滚动只做偏移绘制，不重排。
//! - PDF 按可见页懒渲染（首屏第一页随加载立即给出），滚动到哪页渲染哪页，
//!   与主面板“秒开首屏 + 滚动按需光栅”的策略一致。

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, SelectObject, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchBlt,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_EDITCONTROL,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FONT_CHARSET, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FONT_QUALITY, HALFTONE, HBRUSH, HBITMAP, HDC, HFONT, HGDIOBJ,
    PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    LoadCursorW, PostMessageW, RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOW, WM_APP, WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_CHILD, WS_VISIBLE,
};

use crate::content::{
    load_preview_content, render_pdf_page, FlowBlock, FlowBlockImage, FlowDoc,
    PdfPreviewState, PreviewContent, RgbaImage,
};

const WM_APP_LOAD_DONE: u32 = WM_APP + 1;
const CLASS_NAME: PCWSTR = w!("ClipxPreviewHandlerWindow");

enum LoadResult {
    Content {
        gen: u64,
        result: Result<PreviewContent, String>,
    },
    PdfPage {
        gen: u64,
        idx: u32,
        result: Result<RgbaImage, String>,
    },
}

struct GdiBitmap {
    hbm: HBITMAP,
    w: u32,
    h: u32,
}

impl GdiBitmap {
    fn from_rgba(img: &RgbaImage) -> Option<Self> {
        if img.w == 0 || img.h == 0 || img.rgba.len() < (img.w as usize * img.h as usize * 4) {
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img.w as i32,
            biHeight: -(img.h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbm = unsafe {
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?
        };
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbm.0));
            }
            return None;
        }
        let n = img.w as usize * img.h as usize;
        let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, n * 4) };
        let src = &img.rgba;
        for i in 0..n {
            let s = i * 4;
            let d = i * 4;
            dst[d] = src[s + 2];
            dst[d + 1] = src[s + 1];
            dst[d + 2] = src[s];
            dst[d + 3] = 255;
        }
        Some(Self {
            hbm,
            w: img.w,
            h: img.h,
        })
    }
}

impl Drop for GdiBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.hbm.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_helpers_are_stable() {
        assert_eq!(blend(rgb(0, 0, 0), rgb(255, 255, 255), 0.5), rgb(128, 128, 128));
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn channel(c: COLORREF, shift: u32) -> i32 {
    ((c.0 >> shift) & 0xFF) as i32
}

fn blend(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let mix = |s: u32| -> u8 {
        (channel(a, s) as f32 * (1.0 - t) + channel(b, s) as f32 * t).round() as u8
    };
    rgb(mix(0), mix(8), mix(16))
}

fn luma(c: COLORREF) -> f32 {
    0.299 * channel(c, 0) as f32 + 0.587 * channel(c, 8) as f32 + 0.114 * channel(c, 16) as f32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn scale(px: f32, dpi: i32) -> i32 {
    (px * dpi as f32 / 96.0).round().max(1.0) as i32
}

struct Fonts {
    normal: HFONT,
    bold: HFONT,
    h1: HFONT,
    h2: HFONT,
    h3: HFONT,
    mono: HFONT,
    small: HFONT,
}

impl Fonts {
    fn new(dpi: i32, face: &[u16]) -> Self {
        let face_ptr = PCWSTR(face.as_ptr());
        unsafe {
            Self {
                normal: make_font(scale(15.0, dpi), 400, face_ptr),
                bold: make_font(scale(15.0, dpi), 700, face_ptr),
                h1: make_font(scale(26.0, dpi), 700, face_ptr),
                h2: make_font(scale(21.0, dpi), 700, face_ptr),
                h3: make_font(scale(17.0, dpi), 700, face_ptr),
                mono: make_font(scale(13.5, dpi), 400, w!("Consolas")),
                small: make_font(scale(12.0, dpi), 400, face_ptr),
            }
        }
    }

    fn heading(&self, level: u8) -> HFONT {
        match level {
            1 => self.h1,
            2 => self.h2,
            _ => self.h3,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.normal, self.bold, self.h1, self.h2, self.h3, self.mono, self.small,
            ] {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}

unsafe fn make_font(px: i32, weight: i32, face: PCWSTR) -> HFONT {
    CreateFontW(
        -px,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        FONT_CHARSET(1),
        FONT_OUTPUT_PRECISION(0),
        FONT_CLIP_PRECISION(0),
        FONT_QUALITY(5),
        0,
        face,
    )
}

unsafe fn fill(hdc: HDC, x: i32, y: i32, w: i32, h: i32, color: COLORREF) {
    if w <= 0 || h <= 0 {
        return;
    }
    let brush: HBRUSH = CreateSolidBrush(color);
    if !brush.0.is_null() {
        let rc = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

unsafe fn measure(hdc: HDC, font: HFONT, text: &str, width: i32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut u = wide(text);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: width.max(16),
        bottom: 0,
    };
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    DrawTextW(
        hdc,
        &mut u,
        &mut rc,
        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
    );
    SelectObject(hdc, old);
    (rc.bottom - rc.top).max(1)
}

unsafe fn draw_text_block(
    hdc: HDC,
    font: HFONT,
    text: &mut [u16],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: COLORREF,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    if text.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    SetTextColor(hdc, color);
    let mut rc = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h.max(1),
    };
    DrawTextW(hdc, text, &mut rc, flags | DT_NOPREFIX | DT_WORDBREAK | DT_EDITCONTROL);
    SelectObject(hdc, old);
}

unsafe fn draw_bitmap(hdc: HDC, bmp: &GdiBitmap, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 || bmp.w == 0 || bmp.h == 0 {
        return;
    }
    let mem = CreateCompatibleDC(Some(hdc));
    if mem.0.is_null() {
        return;
    }
    let old = SelectObject(mem, HGDIOBJ(bmp.hbm.0));
    let _ = SetStretchBltMode(hdc, HALFTONE);
    let _ = SetBrushOrgEx(hdc, 0, 0, None);
    let _ = StretchBlt(
        hdc,
        x,
        y,
        w,
        h,
        Some(mem),
        0,
        0,
        bmp.w as i32,
        bmp.h as i32,
        SRCCOPY,
    );
    SelectObject(mem, old);
    let _ = DeleteDC(mem);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentState {
    Loading,
    Image,
    Flow,
    Pdf,
    Error,
}

struct FlowStore {
    blocks: Vec<FlowBlock>,
    bitmaps: Vec<Option<GdiBitmap>>,
}

enum LaidItem {
    Heading {
        y: i32,
        h: i32,
        level: u8,
        text: Vec<u16>,
    },
    Paragraph {
        y: i32,
        h: i32,
        mono: bool,
        code: bool,
        text: Vec<u16>,
    },
    Table {
        y: i32,
        h: i32,
        cols: Vec<(i32, i32)>,
        rows: Vec<LaidRow>,
    },
    Image {
        y: i32,
        h: i32,
        x: i32,
        w: i32,
        img_idx: usize,
    },
    Rule {
        y: i32,
    },
}

struct LaidRow {
    h: i32,
    cells: Vec<(Vec<u16>, i32)>,
}

struct FlowLayout {
    width: i32,
    dpi: i32,
    items: Vec<LaidItem>,
    content_h: i32,
    pad_x: i32,
}

struct PdfPages {
    doc: Arc<xdoc_model::pdf::PdfDocument>,
    page_count: u32,
    sizes: Vec<Option<(u32, u32)>>,
    bitmaps: HashMap<u32, GdiBitmap>,
    rendering: HashSet<u32>,
    errors: HashMap<u32, String>,
    rects: Vec<(i32, i32, i32, i32)>, // (x, y, w, h) 内容坐标
    content_h: i32,
}

/// 临时把当前线程切到 PerMonitorV2 坐标系。
///
/// 预览宿主进程（prevhost / Shell Preview Extension Host）的线程可能是 DPI 虚拟化
/// 上下文（system-aware）：这时读到的父窗口矩形、`SetWindowPos` 的像素都是「虚拟
/// 像素」，在「主屏 200% + 副屏 100%」混合 DPI 下，子窗口会被摆到父窗口之外或缩成
/// 一半（实测 prevhost 里父窗口 4166,273 读成 8332,546，给 309x583 实得 155x292）。
/// 在窗口几何操作期间把线程切到 PMv2，保证与 Explorer（PMv2）处于同一物理坐标系。
#[cfg(windows)]
struct DpiPm2Scope {
    prev: windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT,
    changed: bool,
}

#[cfg(windows)]
impl DpiPm2Scope {
    fn enter() -> Self {
        use windows::Win32::UI::HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let prev =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let changed = !prev.0.is_null() && prev != DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        DpiPm2Scope { prev, changed }
    }
}

#[cfg(windows)]
impl Drop for DpiPm2Scope {
    fn drop(&mut self) {
        if self.changed {
            unsafe {
                let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(self.prev);
            }
        }
    }
}

#[cfg(not(windows))]
struct DpiPm2Scope;
#[cfg(not(windows))]
impl DpiPm2Scope {
    fn enter() -> Self {
        DpiPm2Scope
    }
}

pub struct Ui {
    pub hwnd: HWND,
    pub parent: HWND,
    bg: COLORREF,
    fg: COLORREF,
    face: Vec<u16>,
    dpi: i32,
    view: (i32, i32),
    gen: u64,
    state: ContentState,
    error: String,
    slot: Option<Arc<Mutex<Option<LoadResult>>>>,
    scroll: i32,
    max_scroll: i32,
    image: Option<GdiBitmap>,
    flow: Option<FlowStore>,
    layout: Option<FlowLayout>,
    pdf: Option<PdfPages>,
    /// 已把预览委托给主进程 GPUI 浮窗（同一渲染引擎），本子窗口只做定位锚点。
    delegated: bool,
}

impl Ui {
    fn new(parent: HWND) -> Self {
        Self {
            hwnd: HWND::default(),
            parent,
            bg: rgb(255, 255, 255),
            fg: rgb(28, 28, 30),
            face: {
                let mut f = wide("Microsoft YaHei UI");
                f.push(0);
                f
            },
            dpi: 96,
            view: (0, 0),
            gen: 0,
            state: ContentState::Loading,
            error: String::new(),
            slot: None,
            scroll: 0,
            max_scroll: 0,
            image: None,
            flow: None,
            layout: None,
            pdf: None,
            delegated: false,
        }
    }

    fn current_dpi(&self, hwnd: HWND) -> i32 {
        let d = unsafe { GetDpiForWindow(hwnd) };
        if d == 0 {
            96
        } else {
            d as i32
        }
    }

    /// 把 Shell 传进来的矩形折算成「父窗口客户区坐标」。
    ///
    /// Explorer 的现代预览宿主（Shell Preview Extension Host / Previewer）有两套
    /// 传参习惯：普通窗口走客户区坐标 `0,0 宽x高`；经过预览扩展宿主时会把父宿主
    /// 的**屏幕矩形**原样传进来（在宿主/prevhost 的逻辑坐标里）。后者若被当成客户区
    /// 坐标应用，子窗口会偏移到宿主窗口之外（等于再加一次宿主原点），预览窗格就只剩
    /// 一片空白。这里识别并归一，同时夹取到父客户区内，保证子窗口始终落在宿主可见范围。
    fn client_rect_for(&self, rc: &RECT) -> RECT {
        client_rect_for(self.parent, rc)
    }

    pub fn set_rect(&mut self, rc: &RECT) {
        let _dpi_scope = DpiPm2Scope::enter();
        let rc = &client_rect_for(self.parent, rc);
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);
        handler_trace(&format!(
            "[setrect] hwnd=0x{:X} rc={},{} {}x{}",
            self.hwnd.0 as isize,
            rc.left,
            rc.top,
            w,
            h
        ));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                rc.left,
                rc.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn set_visuals(&mut self, bg: Option<COLORREF>, fg: Option<COLORREF>) {
        if let Some(c) = bg {
            self.bg = c;
        }
        if let Some(c) = fg {
            self.fg = c;
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn set_font_face(&mut self, face_utf16: &[u16]) {
        if face_utf16.is_empty() {
            return;
        }
        let mut v = face_utf16.to_vec();
        v.push(0);
        self.face = v;
        self.layout = None;
        self.max_scroll = 0;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn start_load_path(&mut self, path: String) {
        self.gen = self.gen.wrapping_add(1);
        let gen = self.gen;
        self.state = ContentState::Loading;
        self.error.clear();
        self.scroll = 0;
        self.max_scroll = 0;
        self.image = None;
        self.flow = None;
        self.layout = None;
        self.pdf = None;
        self.slot = None;
        // 首选：委托主进程 GPUI 预览浮窗（和空格预览/剪贴板预览同一套渲染）。
        // 桥不可用（主进程没开/旧版本）才回退本 DLL 的 GDI 渲染。
        let child = self.hwnd.0 as isize;
        let bridged = !self.hwnd.0.is_null() && crate::pane_bridge::show(child, &path);
        handler_trace(&format!(
            "[load] child=0x{:X} bridged={bridged} path={path}",
            child
        ));
        if bridged {
            self.delegated = true;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            return;
        }
        if self.delegated {
            crate::pane_bridge::hide(child);
            self.delegated = false;
        }
        let slot = Arc::new(Mutex::new(None));
        self.slot = Some(slot.clone());
        let hwnd_raw = self.hwnd.0 as usize;
        std::thread::spawn(move || {
            let result = load_preview_content(&path);
            if let Ok(mut g) = slot.lock() {
                *g = Some(LoadResult::Content { gen, result });
            }
            let hwnd = HWND(hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_LOAD_DONE, WPARAM(0), LPARAM(0));
            }
        });
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn fail(&mut self, msg: &str) {
        self.gen = self.gen.wrapping_add(1);
        self.state = ContentState::Error;
        self.error = msg.to_string();
        self.image = None;
        self.flow = None;
        self.layout = None;
        self.pdf = None;
        self.slot = None;
        self.scroll = 0;
        self.max_scroll = 0;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn unload(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        handler_trace(&format!("[unload] hwnd=0x{:X}", self.hwnd.0 as isize));
        self.slot = None;
        self.image = None;
        self.flow = None;
        self.layout = None;
        self.pdf = None;
        if self.delegated {
            crate::pane_bridge::hide(self.hwnd.0 as isize);
            self.delegated = false;
        }
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
        self.hwnd = HWND::default();
    }

    pub fn hide_delegated_if_any(&mut self) {
        if self.delegated {
            crate::pane_bridge::hide(self.hwnd.0 as isize);
            self.delegated = false;
        }
    }

    pub fn focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    fn apply_pending(&mut self) {
        let Some(slot) = self.slot.clone() else {
            return;
        };
        let Some(item) = slot.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        match item {
            LoadResult::Content { gen, result } => {
                if gen != self.gen {
                    return;
                }
                match result {
                    Ok(PreviewContent::Image(img)) => {
                        self.image = GdiBitmap::from_rgba(&img);
                        self.kick_pdf_or_clear();
                        self.state = ContentState::Image;
                        self.scroll = 0;
                        self.max_scroll = 0;
                    }
                    Ok(PreviewContent::Flow(doc)) => {
                        let FlowDoc { blocks, images } = doc;
                        let bitmaps = images.iter().map(GdiBitmap::from_rgba).collect();
                        self.flow = Some(FlowStore { blocks, bitmaps });
                        self.layout = None;
                        self.kick_pdf_or_clear();
                        self.state = ContentState::Flow;
                        self.scroll = 0;
                        self.max_scroll = 0;
                    }
                    Ok(PreviewContent::Pdf(p)) => {
                        self.set_pdf(p);
                    }
                    Err(e) => {
                        self.state = ContentState::Error;
                        self.error = e;
                    }
                }
            }
            LoadResult::PdfPage { gen, idx, result } => {
                if gen != self.gen {
                    return;
                }
                if let Some(pdf) = self.pdf.as_mut() {
                    pdf.rendering.remove(&idx);
                    match result {
                        Ok(img) => {
                            pdf.errors.remove(&idx);
                            pdf.sizes[idx as usize] = Some((img.w, img.h));
                            if let Some(bmp) = GdiBitmap::from_rgba(&img) {
                                pdf.bitmaps.insert(idx, bmp);
                            }
                        }
                        Err(e) => {
                            pdf.errors.insert(idx, e);
                        }
                    }
                }
            }
        }
        self.layout = None;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn kick_pdf_or_clear(&mut self) {
        self.pdf = None;
    }

    fn set_pdf(&mut self, p: PdfPreviewState) {
        let PdfPreviewState {
            doc,
            page_count,
            first_page,
        } = p;
        let count = page_count.max(1) as usize;
        let mut sizes = vec![None; count];
        let mut bitmaps = HashMap::new();
        sizes[0] = Some((first_page.w, first_page.h));
        if let Some(bmp) = GdiBitmap::from_rgba(&first_page) {
            bitmaps.insert(0, bmp);
        }
        self.image = None;
        self.flow = None;
        self.layout = None;
        self.pdf = Some(PdfPages {
            doc,
            page_count: count as u32,
            sizes,
            bitmaps,
            rendering: HashSet::new(),
            errors: HashMap::new(),
            rects: Vec::new(),
            content_h: 0,
        });
        self.state = ContentState::Pdf;
        self.scroll = 0;
        self.max_scroll = 0;
    }

    fn wheel(&mut self, delta: i32) {
        if self.state != ContentState::Flow && self.state != ContentState::Pdf {
            return;
        }
        let step = (delta as f32 / 120.0 * 84.0 * (self.dpi as f32 / 96.0)).round() as i32;
        self.scroll_by(-step);
    }

    pub fn key_scroll(&mut self, vk: u16) -> bool {
        if self.state != ContentState::Flow && self.state != ContentState::Pdf {
            return false;
        }
        let line = scale(56.0, self.dpi);
        let page = ((self.view.1 as f32 * 0.85) as i32).max(line);
        match vk {
            0x26 => self.scroll_by(-line),        // VK_UP
            0x28 => self.scroll_by(line),         // VK_DOWN
            0x21 => self.scroll_by(-page),        // VK_PRIOR
            0x22 => self.scroll_by(page),         // VK_NEXT
            0x24 => self.scroll_to(0),            // VK_HOME
            0x23 => self.scroll_to(i32::MAX),     // VK_END
            _ => return false,
        }
        true
    }

    fn scroll_by(&mut self, dy: i32) {
        let next = (self.scroll as i64 + dy as i64).clamp(0, self.max_scroll.max(0) as i64) as i32;
        if next != self.scroll {
            self.scroll = next;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn scroll_to(&mut self, y: i32) {
        let next = y.clamp(0, self.max_scroll.max(0));
        if next != self.scroll {
            self.scroll = next;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn update_view(&mut self, hwnd: HWND) {
        let mut rc = RECT::default();
        let ok = unsafe { GetClientRect(hwnd, &mut rc).is_ok() };
        if ok {
            self.view = ((rc.right - rc.left).max(0), (rc.bottom - rc.top).max(0));
        }
        let dpi = self.current_dpi(hwnd);
        if dpi != self.dpi {
            self.dpi = dpi;
            self.layout = None;
        }
    }

    fn ensure_flow_layout(&mut self, hdc: HDC, width: i32) {
        let need = match &self.layout {
            Some(l) => l.width != width || l.dpi != self.dpi,
            None => true,
        };
        if !need {
            return;
        }
        let flow_store = self.flow.as_ref().unwrap();
        let layout = build_flow_layout(
            hdc,
            &flow_store.blocks,
            &flow_store.bitmaps,
            width,
            self.dpi,
            &self.face,
        );
        self.layout = Some(layout);
    }

    fn ensure_pdf_layout(&mut self, width: i32, height: i32) {
        let dpi = self.dpi;
        let Some(pdf) = self.pdf.as_mut() else {
            return;
        };
        let pad_x = scale(14.0, dpi);
        let gap = scale(12.0, dpi);
        let page_w = (width - pad_x * 2).max(120);
        let mut y = scale(10.0, dpi);
        pdf.rects.clear();
        for i in 0..pdf.page_count as usize {
            let (pw, ph) = pdf.sizes.get(i).and_then(|s| *s).unwrap_or((595, 842));
            let page_h = ((page_w as f32 * ph as f32 / pw.max(1) as f32).round() as i32).max(60);
            pdf.rects.push((pad_x, y, page_w, page_h));
            y += page_h + gap;
        }
        pdf.content_h = y + scale(6.0, dpi);
        self.max_scroll = (pdf.content_h - height).max(0);
        if self.scroll > self.max_scroll {
            self.scroll = self.max_scroll;
        }
    }

    fn spawn_visible_pdf_renders(&mut self, height: i32) {
        let scroll = self.scroll;
        let dpi = self.dpi;
        let gen = self.gen;
        let hwnd_raw = self.hwnd.0 as usize;
        let Some(pdf) = self.pdf.as_mut() else {
            return;
        };
        // 同一时刻只渲染一页，避免滚动时多页同时抢 CPU 卡住资源管理器。
        if !pdf.rendering.is_empty() {
            return;
        }
        let top = scroll - scale(240.0, dpi);
        let bottom = scroll + height + scale(240.0, dpi);
        let mut next: Option<(u32, u32)> = None;
        for (i, &(_x, y, w, _h)) in pdf.rects.iter().enumerate() {
            let idx = i as u32;
            if idx == 0
                || pdf.bitmaps.contains_key(&idx)
                || pdf.errors.contains_key(&idx)
                || pdf.rendering.contains(&idx)
            {
                continue;
            }
            if y + 10 >= top && y <= bottom {
                let max_edge =
                    ((w as f32 * dpi as f32 / 96.0 * 1.35).round() as u32).clamp(800, 2400);
                next = Some((idx, max_edge));
                break;
            }
        }
        let Some((idx, max_edge)) = next else {
            return;
        };
        pdf.rendering.insert(idx);
        let doc = pdf.doc.clone();
        let slot = self.slot.clone();
        std::thread::spawn(move || {
            let result = render_pdf_page(&doc, idx, max_edge);
            let Some(slot) = slot.as_ref() else { return };
            if let Ok(mut g) = slot.lock() {
                *g = Some(LoadResult::PdfPage { gen, idx, result });
            }
            let hwnd = HWND(hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_LOAD_DONE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn paint(&mut self, hdc: HDC) {
        let (w, h) = self.view;
        if w <= 0 || h <= 0 {
            return;
        }
        unsafe {
            fill(hdc, 0, 0, w, h, self.bg);
        }
        // 已委托主进程 GPUI 浮窗时，本子窗口只做定位锚点：Explorer 失焦/最小化时
        // 主进程会收起置顶浮窗，这里必须保持空白，不能露出「正在加载预览…」，
        // 否则失焦瞬间预览窗格会变成一句误导性的加载提示。
        if self.delegated {
            return;
        }
        let fonts = Fonts::new(self.dpi, &self.face);
        match self.state {
            ContentState::Loading => {
                self.paint_centered(hdc, &fonts, "正在加载预览…", self.fg_dim());
            }
            ContentState::Error => {
                let msg = self.error.clone();
                self.paint_centered(hdc, &fonts, &msg, self.fg);
            }
            ContentState::Image => self.paint_image(hdc),
            ContentState::Flow => self.paint_flow(hdc, &fonts),
            ContentState::Pdf => self.paint_pdf(hdc, &fonts),
        }
    }

    fn fg_dim(&self) -> COLORREF {
        blend(self.bg, self.fg, 0.55)
    }

    fn line_color(&self) -> COLORREF {
        blend(self.bg, self.fg, 0.22)
    }

    fn paint_centered(&self, hdc: HDC, fonts: &Fonts, text: &str, color: COLORREF) {
        let (w, h) = self.view;
        let pad = scale(24.0, self.dpi);
        let mut u = wide(text);
        let mut rc = RECT {
            left: pad,
            top: 0,
            right: (w - pad).max(pad + 10),
            bottom: 0,
        };
        unsafe {
            let old = SelectObject(hdc, HGDIOBJ(fonts.normal.0));
            DrawTextW(
                hdc,
                &mut u,
                &mut rc,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_CENTER,
            );
            let th = (rc.bottom - rc.top).max(1);
            let top = ((h - th) / 2).max(pad);
            let mut rc2 = RECT {
                left: pad,
                top,
                right: (w - pad).max(pad + 10),
                bottom: top + th + 4,
            };
            SetTextColor(hdc, color);
            DrawTextW(
                hdc,
                &mut u,
                &mut rc2,
                DT_WORDBREAK | DT_NOPREFIX | DT_CENTER,
            );
            SelectObject(hdc, old);
        }
    }

    fn paint_image(&self, hdc: HDC) {
        let Some(bmp) = self.image.as_ref() else {
            return;
        };
        let (w, h) = self.view;
        let m = scale(14.0, self.dpi);
        let avail_w = (w - m * 2).max(10);
        let avail_h = (h - m * 2).max(10);
        let fit = (avail_w as f32 / bmp.w as f32).min(avail_h as f32 / bmp.h as f32);
        if fit <= 0.0 {
            return;
        }
        let dw = ((bmp.w as f32 * fit).round().max(1.0)) as i32;
        let dh = ((bmp.h as f32 * fit).round().max(1.0)) as i32;
        let x = (w - dw) / 2;
        let y = (h - dh) / 2;
        unsafe {
            draw_bitmap(hdc, bmp, x, y, dw, dh);
        }
    }

    fn paint_flow(&mut self, hdc: HDC, fonts: &Fonts) {
        let (w, h) = self.view;
        self.ensure_flow_layout(hdc, w);
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        self.max_scroll = (layout.content_h - h).max(0);
        if self.scroll > self.max_scroll {
            self.scroll = self.max_scroll;
        }
        let scroll = self.scroll;
        let fg = self.fg;
        let bg = self.bg;
        let line = self.line_color();
        let dim = self.fg_dim();
        let code_bg = if luma(bg) < 128.0 {
            blend(bg, rgb(255, 255, 255), 0.10)
        } else {
            blend(bg, rgb(0, 0, 0), 0.045)
        };
        let table_head_bg = if luma(bg) < 128.0 {
            blend(bg, rgb(255, 255, 255), 0.07)
        } else {
            blend(bg, rgb(0, 0, 0), 0.035)
        };
        let pad_x = layout.pad_x;
        let content_w = (w - pad_x * 2).max(40);
        let view_top = scroll;
        let view_bottom = scroll + h;

        for item in &layout.items {
            unsafe {
                match item {
                    LaidItem::Heading { y, h: ih, level, text } => {
                        if *y + *ih < view_top || *y > view_bottom {
                            continue;
                        }
                        let mut t = text.clone();
                        draw_text_block(
                            hdc,
                            fonts.heading(*level),
                            &mut t,
                            pad_x,
                            *y - scroll,
                            content_w,
                            *ih + 4,
                            fg,
                            DT_WORDBREAK | DT_EDITCONTROL,
                        );
                    }
                    LaidItem::Paragraph { y, h: ih, mono, code, text } => {
                        if *y + *ih < view_top || *y > view_bottom {
                            continue;
                        }
                        let mut t = text.clone();
                        if *code {
                            let bp = scale(9.0, self.dpi);
                            fill(hdc, pad_x, *y - scroll, content_w, *ih + bp * 2, code_bg);
                            draw_text_block(
                                hdc,
                                fonts.mono,
                                &mut t,
                                pad_x + bp,
                                *y - scroll + bp,
                                content_w - bp * 2,
                                *ih + 4,
                                fg,
                                DT_WORDBREAK | DT_EDITCONTROL,
                            );
                        } else {
                            draw_text_block(
                                hdc,
                                if *mono { fonts.mono } else { fonts.normal },
                                &mut t,
                                pad_x,
                                *y - scroll,
                                content_w,
                                *ih + 4,
                                fg,
                                DT_WORDBREAK | DT_EDITCONTROL,
                            );
                        }
                    }
                    LaidItem::Table { y, h: ih, cols, rows } => {
                        if *y + *ih < view_top || *y > view_bottom {
                            continue;
                        }
                        let cell_pad = scale(6.0, self.dpi);
                        let mut ry = *y - scroll;
                        for (ri, row) in rows.iter().enumerate() {
                            if ry + row.h < 0 || ry > h {
                                ry += row.h;
                                continue;
                            }
                            if ri == 0 {
                                fill(hdc, pad_x, ry, content_w, row.h, table_head_bg);
                            }
                            for (ci, (text, ch)) in row.cells.iter().enumerate() {
                                let Some(&(cx, cw)) = cols.get(ci) else {
                                    continue;
                                };
                                let mut t = text.clone();
                                draw_text_block(
                                    hdc,
                                    if ri == 0 { fonts.bold } else { fonts.normal },
                                    &mut t,
                                    cx + cell_pad,
                                    ry + cell_pad,
                                    cw - cell_pad * 2,
                                    (*ch).max(1) + 4,
                                    fg,
                                    DT_WORDBREAK | DT_EDITCONTROL,
                                );
                            }
                            ry += row.h;
                            fill(hdc, pad_x, ry - 1, content_w, 1, line);
                        }
                        // 列分隔线
                        for (cx, _cw) in cols.iter().skip(1) {
                            fill(hdc, *cx - 1, *y - scroll, 1, *ih, line);
                        }
                        fill(hdc, pad_x, *y - scroll, 1, *ih, line);
                        fill(hdc, pad_x + content_w - 1, *y - scroll, 1, *ih, line);
                    }
                    LaidItem::Image { y, h: ih, x, w: iw, img_idx } => {
                        if *y + *ih < view_top || *y > view_bottom {
                            continue;
                        }
                        if let Some(Some(bmp)) = self.flow.as_ref().and_then(|f| f.bitmaps.get(*img_idx)) {
                            draw_bitmap(hdc, bmp, *x, *y - scroll, *iw, *ih);
                        }
                    }
                    LaidItem::Rule { y } => {
                        if *y + 2 < view_top || *y > view_bottom {
                            continue;
                        }
                        fill(hdc, pad_x, *y - scroll, content_w, 1, line);
                    }
                }
            }
        }
        unsafe {
            self.draw_scrollbar(hdc, layout.content_h, h, scroll, w);
        }
        let _ = dim;
    }

    fn paint_pdf(&mut self, hdc: HDC, fonts: &Fonts) {
        let (w, h) = self.view;
        self.ensure_pdf_layout(w, h);
        self.spawn_visible_pdf_renders(h);
        let (Some(pdf), scroll) = (self.pdf.as_ref(), self.scroll) else {
            return;
        };
        let dim = self.fg_dim();
        let line = self.line_color();
        let white = rgb(255, 255, 255);
        let dark_text = rgb(96, 96, 102);
        let dpi = self.dpi;
        let content_h = pdf.content_h;
        for (i, &(x, y, pw, ph)) in pdf.rects.iter().enumerate() {
            let idx = i as u32;
            let sy = y - scroll;
            if sy + ph < 0 || sy > h {
                continue;
            }
            unsafe {
                // 纸张底色固定白色（PDF 页面本身是白纸），暗色主题下也保证可读。
                fill(hdc, x, sy, pw, ph, white);
                if let Some(bmp) = pdf.bitmaps.get(&idx) {
                    // 按真实页面宽高比适配到占位矩形内。
                    let scale_f = (pw as f32 / bmp.w as f32).min(ph as f32 / bmp.h as f32);
                    let dw = ((bmp.w as f32 * scale_f).round().max(1.0)) as i32;
                    let dh = ((bmp.h as f32 * scale_f).round().max(1.0)) as i32;
                    let dx = x + (pw - dw) / 2;
                    let dy = sy + (ph - dh) / 2;
                    draw_bitmap(hdc, bmp, dx, dy, dw, dh);
                } else if let Some(err) = pdf.errors.get(&idx) {
                    let mut t = wide(&format!("第 {} 页渲染失败：{}", idx + 1, err));
                    let mut rc = RECT {
                        left: x + scale(16.0, dpi),
                        top: sy + scale(16.0, dpi),
                        right: x + pw - scale(16.0, dpi),
                        bottom: sy + ph - scale(16.0, dpi),
                    };
                    let old = SelectObject(hdc, HGDIOBJ(fonts.small.0));
                    SetTextColor(hdc, dark_text);
                    DrawTextW(hdc, &mut t, &mut rc, DT_WORDBREAK | DT_NOPREFIX);
                    SelectObject(hdc, old);
                } else {
                    let mut t = wide(&format!("正在渲染第 {} 页…", idx + 1));
                    let mut rc = RECT {
                        left: x,
                        top: sy + ph / 2 - scale(12.0, dpi),
                        right: x + pw,
                        bottom: sy + ph / 2 + scale(24.0, dpi),
                    };
                    let old = SelectObject(hdc, HGDIOBJ(fonts.small.0));
                    SetTextColor(hdc, dark_text);
                    DrawTextW(
                        hdc,
                        &mut t,
                        &mut rc,
                        DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                    );
                    SelectObject(hdc, old);
                }
                // 页面细边框
                fill(hdc, x, sy, pw, 1, line);
                fill(hdc, x, sy + ph - 1, pw, 1, line);
                fill(hdc, x, sy, 1, ph, line);
                fill(hdc, x + pw - 1, sy, 1, ph, line);
            }
        }
        let _ = dim;
        unsafe {
            self.draw_scrollbar(hdc, content_h, h, scroll, w);
        }
    }

    unsafe fn draw_scrollbar(&self, hdc: HDC, content_h: i32, h: i32, scroll: i32, w: i32) {
        if self.max_scroll <= 0 || content_h <= h || h <= 0 {
            return;
        }
        let sb_w = scale(6.0, self.dpi);
        let margin = scale(2.0, self.dpi);
        let x = w - sb_w - margin;
        let track = (h - margin * 2).max(8);
        let thumb = ((h as f32 / content_h as f32) * track as f32).round().max(scale(24.0, self.dpi) as f32) as i32;
        let thumb = thumb.min(track);
        let travel = (track - thumb).max(0);
        let pos = if self.max_scroll > 0 {
            ((scroll as f32 / self.max_scroll as f32) * travel as f32).round() as i32
        } else {
            0
        };
        let track_c = blend(self.bg, self.fg, 0.10);
        let thumb_c = blend(self.bg, self.fg, 0.38);
        fill(hdc, x, margin, sb_w, track, track_c);
        fill(hdc, x, margin + pos, sb_w, thumb, thumb_c);
    }
}

fn build_flow_layout(
    _hdc_measure: HDC,
    blocks: &[FlowBlock],
    bitmaps: &[Option<GdiBitmap>],
    width: i32,
    dpi: i32,
    face: &[u16],
) -> FlowLayout {
    let fonts = Fonts::new(dpi, face);
    let pad_x = scale(18.0, dpi);
    let content_w = (width - pad_x * 2).max(60);
    let pad_y = scale(14.0, dpi);
    let mut y = pad_y;
    let mut items = Vec::new();
    let mut hdc = _hdc_measure;
    if hdc.0.is_null() {
        hdc = unsafe { windows::Win32::Graphics::Gdi::GetDC(None) };
    }
    let owned_dc = _hdc_measure.0.is_null();

    unsafe {
        for b in blocks {
            match b {
                FlowBlock::Heading { level, text } => {
                    let before = scale(if *level <= 2 { 14.0 } else { 10.0 }, dpi);
                    y += before;
                    let font = fonts.heading(*level);
                    let h = measure(hdc, font, text, content_w);
                    items.push(LaidItem::Heading {
                        y,
                        h,
                        level: *level,
                        text: wide(text),
                    });
                    y += h + scale(6.0, dpi);
                }
                FlowBlock::Paragraph { text, mono, code } => {
                    if *code {
                        let bp = scale(9.0, dpi);
                        let h = measure(hdc, fonts.mono, text, (content_w - bp * 2).max(40));
                        items.push(LaidItem::Paragraph {
                            y,
                            h: h + bp * 2,
                            mono: true,
                            code: true,
                            text: wide(text),
                        });
                        y += h + bp * 2 + scale(12.0, dpi);
                    } else {
                        let font = if *mono { fonts.mono } else { fonts.normal };
                        let h = measure(hdc, font, text, content_w);
                        items.push(LaidItem::Paragraph {
                            y,
                            h,
                            mono: *mono,
                            code: false,
                            text: wide(text),
                        });
                        y += h + scale(9.0, dpi);
                    }
                }
                FlowBlock::Table { col_weights, rows } => {
                    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
                    if ncols == 0 {
                        continue;
                    }
                    // 预览窗很窄：按最小可读列宽（56px）限制显示列数，避免几十列被平分后变成竖排。
                    let cell_pad = scale(6.0, dpi);
                    let min_col = scale(56.0, dpi).min(content_w.max(40));
                    let fit_cols = ((content_w as f32 / min_col as f32).floor() as usize).max(1);
                    let ncols = ncols.min(cur_max_cols(rows)).min(fit_cols);
                    let sum_w: f32 = col_weights.iter().filter(|w| **w > 0.0).sum::<f32>();
                    let weights: Vec<f32> = (0..ncols)
                        .map(|i| {
                            col_weights
                                .get(i)
                                .copied()
                                .filter(|w| *w > 0.0)
                                .unwrap_or(1.0)
                        })
                        .collect();
                    let total_weight = if sum_w > 0.0 && col_weights.len() == ncols {
                        sum_w
                    } else {
                        weights.iter().sum::<f32>().max(1.0)
                    };
                    let remaining = (content_w - min_col * ncols as i32).max(0);
                    let mut cols: Vec<(i32, i32)> = Vec::with_capacity(ncols);
                    let mut cx = pad_x;
                    let mut used = 0i32;
                    for (ci, w) in weights.iter().enumerate() {
                        let extra = if ci + 1 == ncols {
                            (content_w - used - min_col).max(0)
                        } else {
                            ((*w / total_weight) * remaining as f32).round() as i32
                        };
                        let cw = min_col + extra;
                        cols.push((cx, cw));
                        cx += cw;
                        used += cw;
                    }
                    let min_row = scale(26.0, dpi);
                    let mut laid_rows: Vec<LaidRow> = Vec::new();
                    let mut table_h = 0i32;
                    for row in rows {
                        let mut cells = Vec::new();
                        let mut max_h = 0i32;
                        for ci in 0..ncols {
                            let text = row.get(ci).map(|s| s.as_str()).unwrap_or("");
                            let inner_w = (cols[ci].1 - cell_pad * 2).max(16);
                            let h = measure(hdc, fonts.normal, text, inner_w);
                            max_h = max_h.max(h);
                            cells.push((wide(text), h));
                        }
                        let rh = (max_h + cell_pad * 2).max(min_row);
                        table_h += rh;
                        laid_rows.push(LaidRow { h: rh, cells });
                    }
                    items.push(LaidItem::Table {
                        y,
                        h: table_h,
                        cols,
                        rows: laid_rows,
                    });
                    y += table_h + scale(12.0, dpi);
                }
                FlowBlock::Image(FlowBlockImage { img_idx, hint_w, hint_h }) => {
                    // 优先用解码后的真实宽高算比例，保证不拉伸变形。
                    let (iw, ih) = match bitmaps.get(*img_idx).and_then(|b| b.as_ref()) {
                        Some(b) => (b.w, b.h),
                        None => (*hint_w, *hint_h),
                    };
                    let aspect = return_hint_aspect(iw, ih);
                    let mut disp_w = if *hint_w > 0 && bitmaps.get(*img_idx).and_then(|b| b.as_ref()).is_none() {
                        scale(*hint_w as f32, dpi).min(content_w)
                    } else if iw > 0 {
                        // 文档内图片常以 pt/px 混排；上限取内容宽度，保持居中阅读。
                        scale(iw as f32, dpi).min(content_w)
                    } else {
                        content_w
                    };
                    disp_w = disp_w.max(40);
                    let mut disp_h = ((disp_w as f32 * aspect).round() as i32).max(24);
                    let max_h = scale(620.0, dpi);
                    if disp_h > max_h {
                        disp_h = max_h;
                        disp_w = ((disp_h as f32 / aspect.max(0.01)).round() as i32)
                            .min(content_w)
                            .max(40);
                    }
                    let x = pad_x + (content_w - disp_w) / 2;
                    items.push(LaidItem::Image {
                        y,
                        h: disp_h,
                        x,
                        w: disp_w,
                        img_idx: *img_idx,
                    });
                    y += disp_h + scale(12.0, dpi);
                }
                FlowBlock::Rule => {
                    y += scale(4.0, dpi);
                    items.push(LaidItem::Rule { y });
                    y += 1 + scale(10.0, dpi);
                }
            }
        }
    }
    if owned_dc {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, hdc);
        }
    }
    FlowLayout {
        width,
        dpi,
        items,
        content_h: y + scale(12.0, dpi),
        pad_x,
    }
}

fn cur_max_cols(rows: &[Vec<String>]) -> usize {
    rows.iter().map(|r| r.len()).max().unwrap_or(0).min(30)
}

fn return_hint_aspect(w: u32, h: u32) -> f32 {
    if w > 0 && h > 0 {
        h as f32 / w as f32
    } else {
        0.5625
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                let ptr = (*cs).lpCreateParams as isize;
                if ptr != 0 {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
                    (*(ptr as *mut Ui)).hwnd = hwnd;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
            if !ptr.is_null() {
                (*ptr).hide_delegated_if_any();
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let ui = &mut *ptr;
            match msg {
                WM_ERASEBKGND => LRESULT(1),
                WM_SIZE => {
                    ui.update_view(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    LRESULT(0)
                }
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    ui.update_view(hwnd);
                    let (w, h) = ui.view;
                    if w > 0 && h > 0 {
                        let mem = CreateCompatibleDC(Some(hdc));
                        let bmp = CreateCompatibleBitmap(hdc, w, h);
                        if !mem.0.is_null() && !bmp.0.is_null() {
                            let old = SelectObject(mem, HGDIOBJ(bmp.0));
                            ui.paint(mem);
                            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                            SelectObject(mem, old);
                        }
                        if !bmp.0.is_null() {
                            let _ = DeleteObject(HGDIOBJ(bmp.0));
                        }
                        if !mem.0.is_null() {
                            let _ = DeleteDC(mem);
                        }
                    }
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => {
                    let delta = (((wparam.0 as u64) >> 16) as u16) as i16 as i32;
                    ui.wheel(delta);
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    let vk = (wparam.0 & 0xFFFF) as u16;
                    if ui.key_scroll(vk) {
                        LRESULT(0)
                    } else {
                        DefWindowProcW(hwnd, msg, wparam, lparam)
                    }
                }
                WM_LBUTTONDOWN => {
                    let _ = SetFocus(Some(hwnd));
                    LRESULT(0)
                }
                WM_GETDLGCODE => LRESULT(0x0001 | 0x0080), // DLGC_WANTARROWS | DLGC_WANTCHARS
                WM_APP_LOAD_DONE => {
                    ui.apply_pending();
                    // 一页 PDF 到位后，继续安排下一张可见页。
                    if ui.state == ContentState::Pdf {
                        let h = ui.view.1;
                        ui.ensure_pdf_layout(ui.view.0, h);
                        ui.spawn_visible_pdf_renders(h);
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }
}

fn ensure_class_registered() -> HINSTANCE {
    let hinst = unsafe {
        GetModuleHandleW(None)
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default()
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: Default::default(),
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: CLASS_NAME,
            hIconSm: Default::default(),
        };
        let _ = RegisterClassExW(&wc);
    });
    hinst
}

/// 把 Shell 传入的矩形归一到「父窗口客户区坐标」（见 `Ui::client_rect_for` 说明）。
/// - 已是客户区坐标（从 (0,0) 起、尺寸不超过父客户区）→ 原样使用；
/// - 落在父窗口屏幕矩形内、却不像客户区坐标 → 按屏幕基准经 `MapWindowPoints`
///   换算到父客户区；
/// - 其余异常值（父窗口尚未布局等）→ 退回 (0,0) + 原尺寸；
/// - 最后夹取到父客户区范围，避免子窗口跑出宿主导致预览空白。
pub(crate) fn client_rect_for(parent: HWND, rc: &RECT) -> RECT {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::MapWindowPoints;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if parent.0.is_null() {
        return *rc;
    }
    unsafe {
        let mut pr = RECT::default();
        if GetWindowRect(parent, &mut pr).is_err() {
            return *rc;
        }
        let pw = (pr.right - pr.left).max(0);
        let ph = (pr.bottom - pr.top).max(0);
        if pw == 0 || ph == 0 {
            return RECT {
                left: 0,
                top: 0,
                right: (rc.right - rc.left).max(1),
                bottom: (rc.bottom - rc.top).max(1),
            };
        }
        let looks_client = rc.left >= 0
            && rc.top >= 0
            && rc.left <= pw + 8
            && rc.top <= ph + 8
            && rc.right <= pw + 64
            && rc.bottom <= ph + 64;
        let within_parent_screen = rc.left >= pr.left - 64
            && rc.top >= pr.top - 64
            && rc.right <= pr.right + 64
            && rc.bottom <= pr.bottom + 64;
        let mut out = *rc;
        if !looks_client {
            if within_parent_screen {
                let mut pts = [
                    POINT { x: rc.left, y: rc.top },
                    POINT { x: rc.right, y: rc.bottom },
                ];
                MapWindowPoints(Some(HWND::default()), Some(parent), &mut pts);
                out = RECT {
                    left: pts[0].x,
                    top: pts[0].y,
                    right: pts[1].x,
                    bottom: pts[1].y,
                };
            } else {
                out = RECT {
                    left: 0,
                    top: 0,
                    right: (rc.right - rc.left).max(1),
                    bottom: (rc.bottom - rc.top).max(1),
                };
            }
        }
        let w = (out.right - out.left).clamp(1, pw.max(1));
        let h = (out.bottom - out.top).clamp(1, ph.max(1));
        let l = out.left.clamp(0, (pw - w).max(0));
        let t = out.top.clamp(0, (ph - h).max(0));
        RECT {
            left: l,
            top: t,
            right: l + w,
            bottom: t + h,
        }
    }
}

/// 处理器侧落盘诊断（`%LOCALAPPDATA%\clipx\pane-handler.log`）。
/// 只记录参数，不改变任何行为。上限 600 行。
/// 仅在设置环境变量 `CLIPX_PANE_TRACE=1` 时开启（默认关闭，避免常驻磁盘写入）。
pub(crate) fn handler_trace(msg: &str) {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        std::env::var_os("CLIPX_PANE_TRACE").is_some_and(|v| !v.is_empty() && v != "0")
    });
    if !on {
        return;
    }
    static N: AtomicUsize = AtomicUsize::new(0);
    if N.fetch_add(1, Ordering::Relaxed) >= 600 {
        return;
    }
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::PathBuf::from(base).join("clipx");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("pane-handler.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

/// 在 Explorer 提供的父窗口里创建子窗，返回带窗口句柄的 Ui（Box 地址稳定，
/// 窗口过程通过 GWLP_USERDATA 持有裸指针；Ui 必须在 DestroyWindow 之后才 drop）。
pub fn create_ui(parent: HWND, rect: &RECT) -> Result<Box<Ui>, String> {
    let _dpi_scope = DpiPm2Scope::enter();
    let hinst = ensure_class_registered();
    let mut ui = Box::new(Ui::new(parent));
    let ptr = &*ui as *const Ui as *const c_void;
    let rect = client_rect_for(parent, rect);
    let x = rect.left;
    let y = rect.top;
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    handler_trace(&format!(
        "[create-in] parent=0x{:X} rc={},{} {}x{}",
        parent.0 as isize,
        x,
        y,
        w,
        h
    ));
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            CLASS_NAME,
            w!("Clipx Preview"),
            WS_CHILD | WS_VISIBLE,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(hinst),
            Some(ptr),
        )
    }
    .map_err(|e| format!("创建预览子窗口失败：{e}"))?;
    ui.hwnd = hwnd;
    ui.dpi = ui.current_dpi(hwnd);
    handler_trace(&format!(
        "[create-ok] hwnd=0x{:X} dpi={}",
        hwnd.0 as isize,
        ui.dpi
    ));
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        use windows::Win32::UI::HiDpi::{
            GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext,
        };
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let mut cr = RECT::default();
        let mut pr = RECT::default();
        let mut cpt = POINT::default();
        let mut ppt = POINT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut cr);
            let _ = GetWindowRect(parent, &mut pr);
            let _ = ClientToScreen(hwnd, &mut cpt);
            let _ = ClientToScreen(parent, &mut ppt);
        }
        let th = unsafe { GetThreadDpiAwarenessContext() };
        let pa = unsafe { GetWindowDpiAwarenessContext(hwnd) };
        let mp = unsafe { GetWindowDpiAwarenessContext(parent) };
        let th_aw = unsafe {
            windows::Win32::UI::HiDpi::GetAwarenessFromDpiAwarenessContext(th)
        };
        handler_trace(&format!(
            "[create-geo] child={:?} parent={:?} c2s_child={:?} c2s_parent={:?} th={:p} th_aw={:?} child_ctx={:p} parent_ctx={:p} dpi_child={} dpi_parent={}",
            (cr.left, cr.top, cr.right - cr.left, cr.bottom - cr.top),
            (pr.left, pr.top, pr.right - pr.left, pr.bottom - pr.top),
            (cpt.x, cpt.y),
            (ppt.x, ppt.y),
            th.0,
            th_aw,
            pa.0,
            mp.0,
            unsafe { GetDpiForWindow(hwnd) },
            unsafe { GetDpiForWindow(parent) },
        ));
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    Ok(ui)
}