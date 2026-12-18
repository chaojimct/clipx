//! 队列 HUD 小窗（GPUI）。
//!
//! 不抢焦点：显示/隐藏/落位全部由逻辑线程通过 channel 驱动，这里只画和收点击。
//! 锚点、位置、材质与行内补全同一套（`queue_hud_rect` + `gpui_float`）。
//! HUD 位置只由独立锚点决定；行内补全卡片出现时贴到 HUD 右侧，HUD 自身不挪位。

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::follow_anim::{FollowAnim, FOLLOW_ANIM_TICK_MS};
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
        /// true = 逐帧平滑滑动（消息循环只先对齐尺寸/region）；false = 立即跳位。
        animate: bool,
    },
    Hide,
}

fn hud_xy(w: f32, h: f32, ax: i32, ay: i32) -> (i32, i32) {
    // 队列 HUD 永远按独立锚点落位：补全卡片出现/消失时 HUD 位置保持不变，
    // 由补全卡片贴到 HUD 右侧，避免 HUD 横跳闪烁。
    let (x, y, _, _) = crate::win_popup::queue_hud_rect(w, h, ax, ay);
    (x, y)
}

pub struct QueueHudFloat {
    frame: QueueHudFrame,
    visible: bool,
    /// 最近一次真正落位的物理矩形（x, y, 逻辑 w, h）：逻辑层会高频补推
    /// 「只重算输入法避让」的帧，坐标没变就不必反复 SetWindowPos。
    placed: Option<(i32, i32, f32, f32)>,
    /// 跟随动画：锚点变化时从当前显示位置缓出滑到新目标。
    anim: FollowAnim,
    /// 动画代际：新 Move / Show / Hide 递增，旧 tick 任务发现代际不符自退。
    anim_gen: u64,
    handle: AnyWindowHandle,
    raw: isize,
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
                        HudOp::Move { w, h, x, y, animate } => {
                            if animate {
                                // 尺寸/region 先就位，位置由动画 tick 逐帧改。
                                crate::gpui_float::prepare_float_plain(raw, w, h, x, y);
                            } else {
                                crate::gpui_float::move_float_plain(raw, x, y, w, h);
                            }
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
            anim: FollowAnim::new(),
            anim_gen: 0,
            handle,
            raw,
            evt_tx,
        }
    }

    /// 动画 tick：等待一帧时长后采样缓出位置并挪窗；代际变了/动画结束即退出。
    fn spawn_anim_tick(&self, cx: &mut Context<Self>, handle: AnyWindowHandle, raw: isize) {
        let gen = self.anim_gen;
        cx.spawn(async move |this, cx| {
            let mut last_sent: Option<(i32, i32)> = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(FOLLOW_ANIM_TICK_MS))
                    .await;
                let step = cx
                    .update_window(handle, |_, _, cx| {
                        this.update(cx, |ui, _cx| {
                            if ui.anim_gen != gen || !ui.anim.is_active() {
                                return None;
                            }
                            let (x, y, active) = ui.anim.sample(Instant::now());
                            Some((x, y, active))
                        })
                        .ok()
                    })
                    .ok()
                    .flatten()
                    .flatten();
                let Some((x, y, active)) = step else { break };
                if last_sent != Some((x, y)) {
                    crate::gpui_float::set_float_plain_pos(raw, x, y);
                    last_sent = Some((x, y));
                }
                if !active {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, frame: QueueHudFrame, ops: &mut Vec<HudOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let newly = frame.newly_shown;
        let (w, h, ax, ay) = (frame.w, frame.h, frame.ax, frame.ay);
        let dark = frame.dark;
        let glass = frame.glass;
        let was = self.visible;
        self.frame = frame;
        if show {
            self.visible = true;
            let (x, y) = hud_xy(w, h, ax, ay);
            let placed = Some((x, y, w, h));
            if newly || !was {
                self.placed = placed;
                self.anim_gen = self.anim_gen.wrapping_add(1);
                self.anim.jump(x, y);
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
                let now = Instant::now();
                let (cx0, cy0) = self.anim.current(now);
                if self.frame.follow_anim && self.anim.start(cx0, cy0, x, y, now) {
                    self.anim_gen = self.anim_gen.wrapping_add(1);
                    ops.push(HudOp::Move {
                        w,
                        h,
                        x,
                        y,
                        animate: true,
                    });
                    let handle = self.handle;
                    let raw = self.raw;
                    self.spawn_anim_tick(cx, handle, raw);
                } else {
                    self.anim_gen = self.anim_gen.wrapping_add(1);
                    self.anim.jump(x, y);
                    ops.push(HudOp::Move {
                        w,
                        h,
                        x,
                        y,
                        animate: false,
                    });
                }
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
        self.anim_gen = self.anim_gen.wrapping_add(1);
        self.anim.cancel();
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
