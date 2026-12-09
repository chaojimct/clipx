//! FolderJump 浮层（GPUI）。
//!
//! 纯展示 + 鼠标：键盘（↑↓/Enter/Esc/分页）一直由全局钩子 → logic 处理，
//! 这里只画帧、收点击。窗口常驻隐藏，跟随光标或停靠在资源管理器对话框旁。

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::filejump::{FjFrame, FjMsg};
use crate::gpui_popup::{apply_toast_acrylic, hwnd_raw, ink, ink_muted, paint, rgba_hex, Pal};
use crate::logic::AppEvt;

const CARD_INSET: f32 = 16.0;
const CARD_RADIUS: f32 = 12.0;
const ROW_H: f32 = 36.0;
const PAGE: usize = 8;
const INTRO_SECS: f32 = 0.14;

enum FjOp {
    Show {
        dark: bool,
        w: f32,
        h: f32,
        dialog: isize,
    },
    Hide,
    Resize { w: f32, h: f32 },
}

pub struct FileJumpFloat {
    frame: FjFrame,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
    intro: f32,
    intro_started: std::time::Instant,
    intro_gen: u64,
    last_w: f32,
    last_h: f32,
}

impl FileJumpFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<FjMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        // 停靠跟随 / 鼠标命中判定都靠这个全局句柄。
        #[cfg(windows)]
        crate::mouse_hook::FJ_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);

        cx.spawn(async move |this, cx| {
            loop {
                let wait_rx = rx.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let guard = wait_rx.lock().ok()?;
                        guard.recv().ok()
                    })
                    .await;
                let Some(msg) = msg else { break };
                let mut ops: Vec<FjOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |fj, cx| match msg {
                        FjMsg::Frame(frame) => fj.apply(*frame, &mut ops, cx),
                        FjMsg::Hide => fj.apply_hide(&mut ops, cx),
                    })
                });
                // Win32 一律在 GPUI borrow 外跑。
                for op in ops {
                    match op {
                        FjOp::Show { dark, w, h, dialog } => {
                            let (x, y, _, _) = crate::win_popup::fj_rect(
                                crate::filejump::follow_mouse(),
                                dialog,
                                w,
                                h,
                            );
                            show_floating(raw, dark, x, y, w, h);
                            crate::win_popup::clamp_floating(raw);
                        }
                        FjOp::Hide => hide_floating(raw),
                        FjOp::Resize { w, h } => {
                            crate::win_popup::resize_hwnd(raw, w, h);
                            // 高度变化后可能顶出工作区（贴底停靠时最常见），再夹一次。
                            crate::win_popup::clamp_floating(raw);
                        }
                    }
                }
            }
        })
        .detach();

        Self {
            frame: FjFrame {
                show: false,
                dialog: 0,
                dark: true,
                rows: Vec::new(),
                selected: 0,
                first_visible: 0,
                title: String::new(),
                search: String::new(),
                count: String::new(),
                hint: String::new(),
                win_w: 400.0,
                win_h: 300.0,
            },
            visible: false,
            evt_tx,
            intro: 0.0,
            intro_started: std::time::Instant::now(),
            intro_gen: 0,
            last_w: 0.0,
            last_h: 0.0,
        }
    }

    fn apply(&mut self, frame: FjFrame, ops: &mut Vec<FjOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let was = self.visible;
        let (w, h) = (frame.win_w, frame.win_h);
        let dialog = frame.dialog;
        let dark = frame.dark;
        self.frame = frame;
        if show {
            self.visible = true;
        }
        if self.visible {
            if show && !was {
                // 首次显示才重新定位：用户拖过的窗口不能因为打字被拽回去。
                self.intro_gen = self.intro_gen.wrapping_add(1);
                self.intro = 0.0;
                self.intro_started = std::time::Instant::now();
                ops.push(FjOp::Show { dark, w, h, dialog });
            } else if (w - self.last_w).abs() > 0.5 || (h - self.last_h).abs() > 0.5 {
                // 结果条数变化只改高度，位置保持不动；show=false 的增量帧也会走到这里。
                ops.push(FjOp::Resize { w, h });
            }
            self.last_w = w;
            self.last_h = h;
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<FjOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(FjOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, false)
    }
}

impl Render for FileJumpFloat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        // 入场：淡入 + 上浮 6px（和主弹窗同一套观感）。
        {
            let el = self.intro_started.elapsed().as_secs_f32() / INTRO_SECS;
            let p = el.clamp(0.0, 1.0);
            self.intro = 1.0 - (1.0 - p).powi(3);
            if el < 1.0 {
                window.request_animation_frame();
            }
        }
        let pal = self.pal();
        let alpha: u8 = if pal.dark { 0xF2 } else { 0xF8 };
        let card = rgba_hex(pal.card, alpha);
        let lift = (1.0 - self.intro) * 6.0;
        let fv = self.frame.first_visible.max(0) as usize;
        let selected = self.frame.selected.max(0) as usize;
        let hint = self.frame.hint.clone();
        let title = self.frame.title.clone();
        let search = self.frame.search.clone();
        let count = self.frame.count.clone();
        let empty = self.frame.rows.is_empty();

        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .skip(fv)
            .take(PAGE + 1)
            .map(|(i, row)| {
                let is_sel = i == selected;
                let tx = self.evt_tx.clone();
                let idx = i as i32;
                let hit_c = paint(pal.mode);
                let name_c = paint(pal.text);
                let sub_c = ink_muted(pal);
                let idx_c = if is_sel {
                    paint(pal.accent_ink)
                } else {
                    ink_muted(pal)
                };
                let name_pre = row.name_pre.clone();
                let name_hit = row.name_hit.clone();
                let name_post = row.name_post.clone();
                let sub_pre = row.sub_pre.clone();
                let sub_hit = row.sub_hit.clone();
                let sub_post = row.sub_post.clone();
                let index_label = row.index_label.clone();

                div()
                    .relative()
                    .flex_shrink_0()
                    .h(px(ROW_H))
                    .w_full()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .when(is_sel, |this| this.bg(rgba_hex(pal.mode, 0x1E)))
                    .when(is_sel, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(6.))
                                .bottom(px(6.))
                                .w(px(2.))
                                .rounded(px(1.))
                                .bg(paint(pal.mode)),
                        )
                    })
                    .child(
                        div()
                            .w(px(12.))
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .text_color(idx_c)
                            .child(index_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .text_color(name_c)
                                    .child(name_pre)
                                    .child(
                                        div()
                                            .text_color(hit_c)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name_hit),
                                    )
                                    .child(name_post),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.))
                                    .text_color(sub_c)
                                    .child(sub_pre)
                                    .child(div().text_color(hit_c).child(sub_hit))
                                    .child(sub_post),
                            ),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjRowActivated(idx),
                        });
                        cx.stop_propagation();
                    })
            })
            .collect();

        div()
            .size_full()
            .relative()
            .child(
                div()
                    .absolute()
                    .left(px(CARD_INSET))
                    .top(px(CARD_INSET + lift))
                    .right(px(CARD_INSET))
                    .bottom(px(CARD_INSET))
                    .rounded(px(CARD_RADIUS))
                    .bg(card)
                    .border_1()
                    .border_color(rgba_hex(pal.border, if pal.dark { 0xE0 } else { 0xFF }))
                    .overflow_hidden()
                    .opacity(self.intro)
                    .flex()
                    .flex_col()
                    // header：标题 + 计数
                    .child(
                        div()
                            .h(px(40.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ink(pal))
                                    .child(title),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ink_muted(pal))
                                    .child(count),
                            ),
                    )
                    // 检索行
                    .child(
                        div()
                            .h(px(36.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_color(rgba_hex(pal.separator, 0xB0))
                            .child(if search.is_empty() {
                                div()
                                    .text_size(px(12.))
                                    .text_color(ink_muted(pal))
                                    .child("输入以过滤文件夹…")
                            } else {
                                div()
                                    .text_size(px(12.))
                                    .text_color(ink(pal))
                                    .child(search)
                            }),
                    )
                    // 列表
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .when(empty, |this| {
                                this.child(
                                    div()
                                        .h(px(ROW_H))
                                        .px(px(12.))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.))
                                        .text_color(ink_muted(pal))
                                        .child("没有匹配的文件夹"),
                                )
                            })
                            .children(rows),
                    )
                    // footer
                    .child(
                        div()
                            .h(px(32.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_color(rgba_hex(pal.separator, 0xB0))
                            .text_size(px(10.))
                            .text_color(ink_muted(pal))
                            .child(hint),
                    ),
            )
    }
}

#[cfg(windows)]
fn show_floating(raw: isize, dark: bool, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOSIZE, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32)
            | (0x0004_0000i32)
            | (0x0008_0000i32)
            | (0x0002_0000i32)
            | (0x0001_0000i32);
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
    apply_toast_acrylic(raw, dark);
    crate::win_popup::resize_hwnd(raw, w, h);
    // hide 时清过 0：每次显示都恢复，停靠跟随/拖动才知道往哪挪。
    crate::mouse_hook::FJ_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    // 停靠跟随用物理矩形自检一次（部分宿主改窗口后 DWM 延迟刷新）。
    #[cfg(windows)]
    {
        let mut rc = RECT::default();
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc) };
        let _ = (rc.left, rc.top);
    }
}

#[cfg(not(windows))]
fn show_floating(_raw: isize, _dark: bool, _x: i32, _y: i32, _w: f32, _h: f32) {}

#[cfg(windows)]
fn hide_floating(raw: isize) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut std::ffi::c_void), SW_HIDE);
    }
}

#[cfg(not(windows))]
fn hide_floating(_raw: isize) {}