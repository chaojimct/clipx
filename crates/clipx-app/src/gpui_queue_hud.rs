//! 队列 HUD 小窗（GPUI）。
//!
//! 不抢焦点：显示/隐藏/落位全部由逻辑线程通过 channel 驱动，这里只画和收点击。
//! 锚点、位置、材质与行内补全同一套（`inline_preview_rect` + `gpui_float`），
//! 两者由逻辑层的槽位仲裁保证互斥，不会同时出现。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{hwnd_raw, paint, rgba_hex, Pal};
use crate::logic::AppEvt;
use crate::queue_hud::{QueueHudFrame, QueueHudMsg};

enum HudOp {
    Show {
        dark: bool,
        glass: bool,
        w: f32,
        h: f32,
        x: i32,
        y: i32,
    },
    Move {
        w: f32,
        h: f32,
        x: i32,
        y: i32,
    },
    Hide,
}

fn hud_xy(w: f32, h: f32, ax: i32, ay: i32, right_of: Option<(i32, i32, i32, i32)>) -> (i32, i32) {
    // 优先用行内补全窗**当前真实**的矩形（由 gpui_inline 每次 Show/Move 写入）：
    // 逻辑层重算的位置可能和真实窗错位，或残留上一会话的旧值。
    match crate::queue_hud::inline_rect_now().or(right_of) {
        Some(rect) => {
            let (x, y, _, _) = crate::win_popup::queue_hud_rect_beside(rect, w, h);
            (x, y)
        }
        None => {
            let (x, y, _, _) = crate::win_popup::queue_hud_rect(w, h, ax, ay);
            (x, y)
        }
    }
}

pub struct QueueHudFloat {
    frame: QueueHudFrame,
    visible: bool,
    /// 最近一次真正落位的物理矩形（x, y, 逻辑 w, h）：逻辑层会高频补推
    /// 「只重算输入法避让」的帧，坐标没变就不必反复 SetWindowPos。
    placed: Option<(i32, i32, f32, f32)>,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl QueueHudFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<QueueHudMsg>>>,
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
                let mut ops: Vec<HudOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        QueueHudMsg::Frame(frame) => ui.apply(*frame, &mut ops, cx),
                        QueueHudMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                for op in ops {
                    match op {
                        HudOp::Show { dark, glass, w, h, x, y } => {
                            let _ = glass;
                            crate::gpui_float::show_float_plain(raw, dark, x, y, w, h);
                        }
                        HudOp::Move { w, h, x, y } => {
                            crate::gpui_float::move_float_plain(raw, x, y, w, h);
                        }
                        HudOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            frame: QueueHudFrame {
                w: crate::queue_hud::QUEUE_HUD_W,
                h: crate::queue_hud::QUEUE_HUD_H,
                dark: true,
                ..Default::default()
            },
            visible: false,
            placed: None,
            evt_tx,
        }
    }

    fn apply(&mut self, frame: QueueHudFrame, ops: &mut Vec<HudOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let newly = frame.newly_shown;
        let (w, h, ax, ay) = (frame.w, frame.h, frame.ax, frame.ay);
        // 每帧都重算落点：输入法候选窗弹出/收起时，锚点和队列都没变但需要抬升避让。
        let right_of = frame.right_of;
        let dark = frame.dark;
        let glass = frame.glass;
        let was = self.visible;
        self.frame = frame;
        if show {
            self.visible = true;
            let (x, y) = hud_xy(w, h, ax, ay, right_of);
            let placed = Some((x, y, w, h));
            if newly || !was {
                self.placed = placed;
                ops.push(HudOp::Show {
                    dark,
                    glass,
                    w,
                    h,
                    x,
                    y,
                });
            } else if self.placed != placed {
                self.placed = placed;
                // 坐标真的变了才挪窗；逻辑层补推的避让帧不会造成抖动。
                ops.push(HudOp::Move { w, h, x, y });
            }
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<HudOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.placed = None;
        ops.push(HudOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(
            self.frame.dark,
            &self.frame.mode,
            self.frame.accent,
            self.frame.glass,
        )
    }
}

impl Render for QueueHudFloat {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
        let count = self.frame.count;
        let label = if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        };
        let letter = self.frame.letter.clone();
        let evt_tx = self.evt_tx.clone();
        // 半透明：素窗 + region 之后没有亚克力，直接用 alpha 让底下的应用透出来。
        let chip = rgba_hex(pal.mode, if pal.glass { 0xB4 } else { 0xC8 });

        // 极简：一枚模式色胶囊，白字 `F 8`（模式字母 + 剩余条数），没有角标圈。
        div()
            .size_full()
            .rounded(px(7.))
            .bg(chip)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .cursor_pointer()
            .text_size(px(11.))
            .line_height(px(13.))
            .font_weight(FontWeight::BOLD)
            .text_color(paint(0xFFFFFF))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = evt_tx.send(AppEvt::QueueHudOpen);
                cx.stop_propagation();
            })
            .child(letter)
            .child(label)
    }
}
