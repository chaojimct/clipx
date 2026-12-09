//! 账号填充下拉窗（GPUI）：贴着输入框下沿展开，上沿直角、下沿圆角。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{hwnd_raw, ink, ink_muted, ink_secondary, paint, rgba_hex, Pal};
use crate::logic::AppEvt;
use crate::vault_fill::{FillMsg, FillSnapshot};

const ROW_H: f32 = 42.0;
const STATE_H: f32 = 46.0;
const FOOTER_H: f32 = 24.0;

enum FillOp {
    Show { dark: bool, glass: bool, w: f32, h: f32, x: i32, y: i32 },
    Hide,
}

pub struct VaultFillFloat {
    frame: FillSnapshot,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl VaultFillFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<FillMsg>>>,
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
                let mut ops: Vec<FillOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        FillMsg::Frame(snap) => ui.apply(*snap, &mut ops, cx),
                        FillMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                for op in ops {
                    match op {
                        FillOp::Show { dark, glass, w, h, x, y } => {
                            crate::gpui_float::show_float(raw, dark, glass, x, y, w, h);
                        }
                        FillOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            frame: FillSnapshot {
                rows: Vec::new(),
                selected: 0,
                mode: "list",
                hint: String::new(),
                state_text: String::new(),
                state_icon: String::new(),
                state_btn: String::new(),
                x: 0,
                y: 0,
                w: 340.0,
                h: 50.0,
                dark: true,
                glass: false,
            },
            visible: false,
            evt_tx,
        }
    }

    fn apply(&mut self, frame: FillSnapshot, ops: &mut Vec<FillOp>, cx: &mut Context<Self>) {
        let dark = frame.dark;
        let glass = frame.glass;
        let (w, h, x, y) = (frame.w, frame.h, frame.x, frame.y);
        let changed = !self.visible
            || (w - self.frame.w).abs() > 0.5
            || (h - self.frame.h).abs() > 0.5
            || x != self.frame.x
            || y != self.frame.y;
        self.frame = frame;
        self.visible = true;
        if changed {
            ops.push(FillOp::Show { dark, glass, w, h, x, y });
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<FillOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(FillOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

impl Render for VaultFillFloat {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
        let card = if pal.dark {
            rgba_hex(0x1A1D22, 0xFA)
        } else {
            rgba_hex(0xFCFDFE, 0xFA)
        };
        let list_mode = self.frame.mode == "list";
        let selected = self.frame.selected;

        let mut body = div().flex().flex_col().flex_1().min_h(px(0.));
        if list_mode {
            for (i, row) in self.frame.rows.iter().enumerate() {
                let is_sel = i == selected;
                let tx = self.evt_tx.clone();
                let idx = i as i32;
                let letter = row.letter.clone();
                let name = row.name.clone();
                let user = row.user.clone();
                let letter_c = paint(pal.mode);
                let name_c = ink(pal);
                let user_c = ink_secondary(pal);
                let enter_c = if is_sel { paint(pal.mode) } else { ink_muted(pal) };
                body = body.child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .h(px(ROW_H))
                        .w_full()
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(6.))
                        .when(is_sel, |this| this.bg(rgba_hex(pal.mode, 0x18)))
                        .when(!is_sel, |this| this.hover(|s| s.bg(rgba_hex(pal.mode, 0x0E))))
                        .when(is_sel, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .left(px(2.))
                                    .top(px(8.))
                                    .bottom(px(8.))
                                    .w(px(3.))
                                    .rounded(px(2.))
                                    .bg(paint(pal.mode)),
                            )
                        })
                        .child(
                            div()
                                .w(px(24.))
                                .h(px(24.))
                                .flex_shrink_0()
                                .rounded(px(6.))
                                .bg(rgba_hex(pal.mode, 0x14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(letter_c)
                                .child(letter),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(18.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .line_height(px(18.))
                                        .text_size(px(12.5))
                                        .text_color(name_c)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(15.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .line_height(px(15.))
                                        .text_size(px(11.))
                                        .text_color(user_c)
                                        .child(user),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .text_color(enter_c)
                                .child("↵"),
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx.send(AppEvt::VaultFillPick(idx));
                            cx.stop_propagation();
                        }),
                );
            }
        } else {
            let tx = self.evt_tx.clone();
            let state_icon = self.frame.state_icon.clone();
            let state_text = self.frame.state_text.clone();
            let state_btn = self.frame.state_btn.clone();
            body = body.child(
                div()
                    .h(px(STATE_H))
                    .w_full()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba_hex(pal.mode, 0x0E)))
                    .child(
                        div()
                            .w(px(24.))
                            .h(px(24.))
                            .flex_shrink_0()
                            .rounded(px(6.))
                            .bg(rgba_hex(pal.mode, 0x14))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(paint(pal.mode))
                            .child(state_icon),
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
                            .text_size(px(12.5))
                            .text_color(ink(pal))
                            .child(state_text),
                    )
                    .child(
                        div()
                            .w(px(58.))
                            .h(px(26.))
                            .flex_shrink_0()
                            .rounded(px(6.))
                            .bg(paint(pal.mode))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .text_color(paint(pal.accent_ink))
                            .child(state_btn),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::VaultFillPick(-1));
                        cx.stop_propagation();
                    }),
            );
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(card)
            .border_1()
            .border_color(if pal.dark {
                rgba_hex(0xFFFFFF, 0x1C)
            } else {
                rgba_hex(0x0F172A, 0x22)
            })
            // 上沿直角贴住输入框，只保留下沿圆角。
            .rounded_bl(px(8.))
            .rounded_br(px(8.))
            .overflow_hidden()
            .child(body)
            .child(
                div()
                    .h(px(FOOTER_H))
                    .px(px(12.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgba_hex(pal.separator, 0xB0))
                    .text_size(px(10.))
                    .text_color(ink_muted(pal))
                    .child(self.frame.hint.clone()),
            )
    }
}
