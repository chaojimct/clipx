//! Explorer 快速查找浮层（GPUI）。
//!
//! 纯展示 + 鼠标：键盘（输入/↑↓/Enter/Esc/分页）一直由全局钩子 → logic 处理，
//! 这里只画帧、收点击。窗口常驻隐藏，跟随光标或贴资源管理器窗口。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer_quickfind::{QfFrame, QfMsg};
use crate::gpui_popup::{hwnd_raw, ink, ink_muted, ink_secondary, paint, rgba_hex, Pal};
use crate::logic::AppEvt;

const CARD_RADIUS: f32 = 8.0;
const ROW_H: f32 = 28.0;
const HEADER_H: f32 = 32.0;
const SEARCH_H: f32 = 56.0;
const FOOTER_H: f32 = 32.0;
const INTRO_SECS: f32 = 0.14;

enum QfOp {
    Show { dark: bool, glass: bool, w: f32, h: f32, frame: isize, follow_mouse: bool },
    Hide,
    Resize { w: f32, h: f32 },
}

pub struct QuickFindFloat {
    frame: QfFrame,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
    intro: f32,
    intro_started: std::time::Instant,
    intro_gen: u64,
    last_w: f32,
    last_h: f32,
}

impl QuickFindFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<QfMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);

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
                let mut ops: Vec<QfOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |qf, cx| match msg {
                        QfMsg::Frame(frame) => qf.apply(*frame, &mut ops, cx),
                        QfMsg::Hide => qf.apply_hide(&mut ops, cx),
                    })
                });
                // Win32 一律在 GPUI borrow 外跑。
                for op in ops {
                    match op {
                        QfOp::Show { dark, glass, w, h, frame, follow_mouse } => {
                            let (x, y, _, _) =
                                crate::win_popup::fj_rect(follow_mouse, frame, w, h);
                            crate::gpui_float::show_float(raw, dark, glass, x, y, w, h);
                            crate::win_popup::clamp_floating(raw);
                        }
                        QfOp::Hide => crate::gpui_float::hide_float(raw),
                        QfOp::Resize { w, h } => {
                            crate::win_popup::resize_hwnd(raw, w, h);
                            crate::win_popup::clamp_floating(raw);
                        }
                    }
                }
            }
        })
        .detach();

        Self {
            frame: QfFrame {
                win_w: 440.0,
                win_h: 240.0,
                dark: true,
                ..Default::default()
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

    fn apply(&mut self, frame: QfFrame, ops: &mut Vec<QfOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let was = self.visible;
        let (w, h) = (frame.win_w, frame.win_h);
        let anchor = frame.frame;
        let follow_mouse = frame.follow_mouse;
        let dark = frame.dark;
        let glass = frame.glass;
        self.frame = frame;
        if show {
            self.visible = true;
        }
        if self.visible {
            if show && !was {
                self.intro_gen = self.intro_gen.wrapping_add(1);
                self.intro = 0.0;
                self.intro_started = std::time::Instant::now();
                ops.push(QfOp::Show { dark, glass, w, h, frame: anchor, follow_mouse });
            } else if (w - self.last_w).abs() > 0.5 || (h - self.last_h).abs() > 0.5 {
                ops.push(QfOp::Resize { w, h });
            }
            self.last_w = w;
            self.last_h = h;
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<QfOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(QfOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

impl Render for QuickFindFloat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        {
            let el = self.intro_started.elapsed().as_secs_f32() / INTRO_SECS;
            let p = el.clamp(0.0, 1.0);
            self.intro = 1.0 - (1.0 - p).powi(3);
            if el < 1.0 {
                window.request_animation_frame();
            }
        }
        let pal = self.pal();
        let alpha: u8 = if pal.glass {
            if pal.dark { 0x5A } else { 0x48 }
        } else if pal.dark {
            0x78
        } else {
            0x62
        };
        let card = if pal.dark {
            rgba_hex(0x1A1D22, alpha)
        } else {
            rgba_hex(0xFCFDFE, alpha)
        };
        let selected = self.frame.selected;
        let folder = self.frame.folder_label.clone();
        let typing = self.frame.typing.clone();
        let count = self.frame.count_label.clone();
        let hint = self.frame.hint_label.clone();

        // 可见行数由窗口高度决定；选中超出一屏时把视口滚到能看见它的位置。
        let list_h = (self.frame.win_h - HEADER_H - SEARCH_H - FOOTER_H - 2.0).max(ROW_H);
        let visible_rows = ((list_h / ROW_H).floor() as usize).max(1);
        let total = self.frame.rows.len();
        let start = if selected >= visible_rows && total > visible_rows {
            selected + 1 - visible_rows
        } else {
            0
        };
        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(visible_rows)
            .map(|(i, row)| {
                let is_sel = i == selected;
                let tx = self.evt_tx.clone();
                let idx = i as i32;
                let hit_c = if is_sel { paint(pal.accent_ink) } else { paint(pal.mode) };
                let name_c = paint(pal.text);
                let path_c = ink_muted(pal);
                let idx_c = if is_sel { paint(pal.accent_ink) } else { ink_muted(pal) };
                let name_pre = row.name_pre.clone();
                let name_hit = row.name_hit.clone();
                let name_post = row.name_post.clone();
                let rel = row.rel.clone();
                let is_global = row.is_global;
                let index_label = row.index_label.clone();
                let icon = if row.is_folder { IconName::Folder } else { IconName::FileText };

                div()
                    .relative()
                    .flex_shrink_0()
                    .h(px(ROW_H))
                    .w_full()
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .when(is_sel, |this| this.bg(rgba_hex(pal.mode, 0x1E)))
                    .when(!is_sel, |this| this.hover(|s| s.bg(rgba_hex(pal.mode, 0x10))))
                    .when(is_sel, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left(px(2.))
                                .top(px(7.))
                                .bottom(px(7.))
                                .w(px(3.))
                                .rounded(px(2.))
                                .bg(paint(pal.mode)),
                        )
                    })
                    .child(
                        div()
                            .w(px(14.))
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(idx_c)
                            .text_center()
                            .child(index_label),
                    )
                    .child(
                        div().w(px(18.)).flex_shrink_0().flex().items_center().child(
                            Icon::new(icon)
                                .size(px(14.))
                                .text_color(if row.is_folder { paint(pal.mode) } else { path_c }),
                        ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .line_height(px(20.))
                            .text_size(px(13.))
                            .text_color(name_c)
                            .child(name_pre)
                            .child(
                                div()
                                    .text_color(hit_c)
                                    .font_weight(FontWeight::BOLD)
                                    .child(name_hit),
                            )
                            .child(name_post),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(18.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .line_height(px(18.))
                            .text_size(px(11.))
                            .text_color(path_c)
                            .child(rel),
                    )
                    .when(is_global, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .text_color(path_c)
                                .child("全盘"),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::explorer_quickfind::QfPlugin::ID,
                            payload: crate::plugin::PluginPayload::QfRowActivated(idx),
                        });
                        cx.stop_propagation();
                    })
            })
            .collect();

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .rounded(px(CARD_RADIUS))
            .bg(card)
            .border_1()
            .border_color(if pal.dark {
                rgba_hex(0xFFFFFF, 0x1C)
            } else {
                rgba_hex(0x0F172A, 0x22)
            })
            .overflow_hidden()
            .opacity(0.55 + 0.45 * self.intro)
            .when(self.intro < 1.0, |this| this.top(px((1.0 - self.intro) * 6.0)))
            // header
            .child(
                div()
                    .h(px(HEADER_H))
                    .px(px(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink(pal))
                            .opacity(0.7)
                            .child("everything"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(ink_secondary(pal))
                            .child(count),
                    ),
            )
            .child(div().h(px(1.)).flex_shrink_0().bg(rgba_hex(pal.separator, 0xB0)))
            // 检索块：上行当前文件夹，下行输入串
            .child(
                div().h(px(SEARCH_H)).px(px(10.)).py(px(4.)).flex_shrink_0().child(
                    div()
                        .w_full()
                        .h(px(48.))
                        .rounded(px(8.))
                        .bg(paint(pal.surface))
                        .border_1()
                        .border_color(rgba_hex(pal.border, if pal.dark { 0x40 } else { 0x66 }))
                        .px(px(10.))
                        .py(px(5.))
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .overflow_hidden()
                        .child(
                            div()
                                .w_full()
                                .h(px(15.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .line_height(px(15.))
                                .text_size(px(11.))
                                .text_color(ink_secondary(pal))
                                .child(folder),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(20.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .line_height(px(20.))
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(paint(pal.mode))
                                .child(typing),
                        ),
                ),
            )
            // 列表
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .px(px(6.))
                    .overflow_hidden()
                    .when(total == 0, |this| {
                        this.flex().items_center().justify_center().child(
                            div()
                                .px(px(12.))
                                .text_size(px(13.))
                                .text_color(ink_secondary(pal))
                                .child(hint.clone()),
                        )
                    })
                    .children(rows),
            )
            // footer
            .child(
                div()
                    .h(px(FOOTER_H))
                    .px(px(14.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgba_hex(pal.separator, 0xB0))
                    .text_size(px(10.))
                    .text_color(ink_muted(pal))
                    .child("↑↓ 选择  ·  Enter 定位  ·  Esc 关闭"),
            )
    }
}
