//! 行内补全小窗（GPUI）。
//!
//! 不抢焦点：键盘/触发仍由全局钩子 → logic 处理；这里只画帧、收点击。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{hwnd_raw, ink, ink_muted, paint, rgba_hex, Pal};
use crate::inline::{InlineFrame, InlineMsg};
use crate::logic::AppEvt;

const CARD_RADIUS: f32 = 8.0;
const ROW_H: f32 = 30.0;
const FOOTER_H: f32 = 30.0;

enum InlineOp {
    Show { dark: bool, glass: bool, w: f32, h: f32, ax: i32, ay: i32 },
    Move { w: f32, h: f32, ax: i32, ay: i32 },
    Hide,
}

pub struct InlineFloat {
    frame: InlineFrame,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl InlineFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<InlineMsg>>>,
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
                let mut ops: Vec<InlineOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        InlineMsg::Frame(frame) => ui.apply(*frame, &mut ops, cx),
                        InlineMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                for op in ops {
                    match op {
                        InlineOp::Show { dark, glass, w, h, ax, ay } => {
                            let (x, y, _, _) = crate::win_popup::inline_rect(w, h, ax, ay);
                            crate::gpui_float::show_float(raw, dark, glass, x, y, w, h);
                        }
                        InlineOp::Move { w, h, ax, ay } => {
                            let (x, y, _, _) = crate::win_popup::inline_rect(w, h, ax, ay);
                            crate::gpui_float::move_float(raw, x, y, w, h);
                        }
                        InlineOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            frame: InlineFrame {
                win_w: 340.0,
                win_h: 92.0,
                opacity: 1.0,
                dark: true,
                ..Default::default()
            },
            visible: false,
            evt_tx,
        }
    }

    fn apply(&mut self, frame: InlineFrame, ops: &mut Vec<InlineOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let newly = frame.newly_shown;
        let (w, h, ax, ay) = (frame.win_w, frame.win_h, frame.ax, frame.ay);
        let changed = (w - self.frame.win_w).abs() > 0.5
            || (h - self.frame.win_h).abs() > 0.5
            || ax != self.frame.ax
            || ay != self.frame.ay;
        let dark = frame.dark;
        let glass = frame.glass;
        let was = self.visible;
        self.frame = frame;
        if show {
            self.visible = true;
            if newly || !was {
                ops.push(InlineOp::Show { dark, glass, w, h, ax, ay });
            } else if changed {
                ops.push(InlineOp::Move { w, h, ax, ay });
            }
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<InlineOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(InlineOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

impl Render for InlineFloat {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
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
        let hint = self.frame.hint.clone();
        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .map(|(i, (preview, badge, _pinned))| {
                let is_sel = i == selected;
                let tx = self.evt_tx.clone();
                let idx = i as i32;
                let badge_c = paint(pal.mode);
                let text_c = if is_sel {
                    paint(pal.accent_ink)
                } else {
                    ink(pal)
                };
                div()
                    .relative()
                    .flex_shrink_0()
                    .h(px(ROW_H))
                    .w_full()
                    .px(px(10.))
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
                                .top(px(6.))
                                .bottom(px(6.))
                                .w(px(3.))
                                .rounded(px(2.))
                                .bg(paint(pal.mode)),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(badge_c)
                            .child(badge.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(20.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .line_height(px(20.))
                            .text_size(px(12.5))
                            .text_color(text_c)
                            .child(preview.clone()),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::INLINE_ID,
                            payload: crate::plugin::PluginPayload::InlineActivate(idx),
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
            .opacity(self.frame.opacity.clamp(0.4, 1.0))
            .children(rows)
            .child(
                div()
                    .h(px(FOOTER_H))
                    .px(px(10.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgba_hex(pal.separator, 0xB0))
                    .text_size(px(10.))
                    .text_color(ink_muted(pal))
                    .child(hint),
            )
    }
}
