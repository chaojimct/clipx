//! 密码库行内钥匙按钮（GPUI）：36×36 裸图标，不抢焦点。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use crate::gpui_popup::{hwnd_raw, paint, Pal};
use crate::logic::AppEvt;
use crate::vault_key::{VaultKeyFrame, VaultKeyMsg};

const KEY_W: f32 = 36.0;
const KEY_H: f32 = 36.0;

enum KeyOp {
    Show { dark: bool, glass: bool, x: i32, y: i32 },
    Hide,
}

pub struct VaultKeyFloat {
    frame: VaultKeyFrame,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl VaultKeyFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<VaultKeyMsg>>>,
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
                let mut ops: Vec<KeyOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        VaultKeyMsg::Frame(frame) => ui.apply(*frame, &mut ops, cx),
                        VaultKeyMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                for op in ops {
                    match op {
                        KeyOp::Show { dark, glass, x, y } => {
                            crate::gpui_float::show_float(raw, dark, glass, x, y, KEY_W, KEY_H);
                        }
                        KeyOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            frame: VaultKeyFrame {
                dark: true,
                ..Default::default()
            },
            visible: false,
            evt_tx,
        }
    }

    fn apply(&mut self, frame: VaultKeyFrame, ops: &mut Vec<KeyOp>, cx: &mut Context<Self>) {
        let dark = frame.dark;
        let glass = frame.glass;
        let (x, y) = (frame.x, frame.y);
        let changed = !self.visible || x != self.frame.x || y != self.frame.y;
        self.frame = frame;
        if changed {
            self.visible = true;
            ops.push(KeyOp::Show { dark, glass, x, y });
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<KeyOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(KeyOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

impl Render for VaultKeyFloat {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
        let tx = self.evt_tx.clone();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(
                Icon::new(IconName::KeyRound)
                    .size(px(20.))
                    .text_color(paint(pal.mode)),
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = tx.send(AppEvt::VaultFillOpen);
                cx.stop_propagation();
            })
    }
}
