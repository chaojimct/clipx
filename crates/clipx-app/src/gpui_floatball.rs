//! 桌面悬浮球（GPUI）：常驻小圆球，可拖动，点一下呼出剪贴板面板。
//!
//! 不抢焦点：与 HUD / 钥匙按钮同一套无激活浮窗。拖动不依赖抬起事件能否投递到本窗
//! （mac 交给窗口服务器原生拖动后，GPUI 未必收得到 mouseUp）：按下后起一个 16ms 轮询，
//! 直到全局左键松开，再按窗口位移判「点击」还是「拖动结束」。

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::*;

use crate::float_ball::{FloatBallFrame, BALL_SIZE};
use crate::gpui_popup::hwnd_raw;
use crate::logic::AppEvt;

/// 悬浮球图标（256px 圆形 PNG，透明底；64pt 球在 4x 屏上也不糊）。只解码一次。
fn ball_image() -> Arc<Image> {
    static IMG: std::sync::OnceLock<Arc<Image>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/float_ball.png").to_vec(),
        ))
    })
    .clone()
}

enum BallOp {
    Show { dark: bool, x: i32, y: i32 },
    Hide,
}

pub struct FloatBall {
    frame: FloatBallFrame,
    visible: bool,
    /// 当前落位（平台坐标口径）：同位置的重复帧不再挪窗。
    placed: Option<(i32, i32)>,
    /// 一次按下-松开会话进行中（防重复起轮询）。
    pressing: bool,
    hovered: bool,
    raw: isize,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl FloatBall {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<FloatBallFrame>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        crate::mouse_hook::BALL_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);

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
                let Some(frame) = msg else { break };
                let mut ops: Vec<BallOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |ui, cx| ui.apply(frame, &mut ops, cx))
                });
                for op in ops {
                    match op {
                        BallOp::Show { dark, x, y } => {
                            crate::gpui_float::show_float_plain(raw, dark, x, y, BALL_SIZE, BALL_SIZE);
                        }
                        BallOp::Hide => crate::gpui_float::hide_float(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            frame: FloatBallFrame {
                dark: true,
                accent: 0x139493,
                ..Default::default()
            },
            visible: false,
            placed: None,
            pressing: false,
            hovered: false,
            raw,
            evt_tx,
        }
    }

    fn apply(&mut self, frame: FloatBallFrame, ops: &mut Vec<BallOp>, cx: &mut Context<Self>) {
        let dark = frame.dark;
        let show = frame.show;
        let want = frame.pos;
        self.frame = frame;
        if !show {
            if self.visible {
                self.visible = false;
                self.placed = None;
                ops.push(BallOp::Hide);
            }
            cx.notify();
            return;
        }
        // 拖动中逻辑层回发的落点帧不打断手势。
        if self.pressing {
            cx.notify();
            return;
        }
        let (x, y) = want.unwrap_or_else(|| crate::gpui_float::default_ball_pos(BALL_SIZE));
        if !self.visible || self.placed != Some((x, y)) {
            self.visible = true;
            self.placed = Some((x, y));
            ops.push(BallOp::Show { dark, x, y });
        }
        cx.notify();
    }

    fn begin_press(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.pressing || self.raw == 0 {
            return;
        }
        self.pressing = true;
        let raw = self.raw;
        let (sx, sy) = crate::gpui_float::cursor_pos();
        let (ox, oy) = crate::gpui_float::window_origin(raw);
        // mac：窗口服务器原生拖动（跟手）；其余平台下面的轮询里逐帧挪窗。
        #[cfg(target_os = "macos")]
        crate::mac_win::begin_native_drag(raw, 0);
        let _ = window;
        let evt_tx = self.evt_tx.clone();
        cx.spawn(async move |this, cx| {
            let mut last = (ox, oy);
            let mut dragged = false;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let (cx_, cy_) = crate::gpui_float::cursor_pos();
                let (dx, dy) = (cx_ - sx, cy_ - sy);
                if !crate::float_ball::is_click(dx, dy) {
                    dragged = true;
                }
                if !cfg!(target_os = "macos") && dragged && (ox + dx, oy + dy) != last {
                    last = (ox + dx, oy + dy);
                    crate::gpui_float::queue_window_move(raw, last.0, last.1);
                }
                if !crate::gpui_float::left_button_down() {
                    break;
                }
            }
            if cfg!(target_os = "macos") {
                last = crate::gpui_float::window_origin(raw);
                dragged = dragged || !crate::float_ball::is_click(last.0 - ox, last.1 - oy);
            }
            let _ = this.update(cx, |ui, cx| {
                ui.pressing = false;
                if dragged {
                    ui.placed = Some(last);
                }
                cx.notify();
            });
            let evt = if dragged {
                AppEvt::FloatBallMoved(last.0, last.1)
            } else {
                AppEvt::FloatBallClick(ox, oy)
            };
            if evt_tx.send(evt).is_err() {
                eprintln!("悬浮球：事件发送失败（逻辑线程已退出）");
            }
        })
        .detach();
    }
}

impl Render for FloatBall {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full().into_any_element();
        }
        // 悬停/按下时实一点；平时略透，不挡桌面内容。
        let opacity = if self.hovered || self.pressing { 1.0 } else { 0.88 };
        let d = BALL_SIZE - 4.0;
        div()
            .id("float-ball")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                img(ball_image())
                    .w(px(d))
                    .h(px(d))
                    .rounded(px(d / 2.0))
                    .opacity(opacity)
                    .cursor_pointer(),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.begin_press(window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }
}
