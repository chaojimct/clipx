//! 行内补全小窗（GPUI）。
//!
//! 不抢焦点：键盘/触发仍由全局钩子 → logic 处理；这里只画帧、收点击。

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::follow_anim::{FollowAnim, FOLLOW_ANIM_TICK_MS};
use crate::gpui_popup::{card_bg, hwnd_raw, ink, ink_muted, paint, rgba_hex, Pal};
use crate::inline::{InlineFrame, InlineMsg};
use crate::logic::AppEvt;

const CARD_RADIUS: f32 = 8.0;
const ROW_H: f32 = 30.0;
const FOOTER_H: f32 = 30.0;

enum InlineOp {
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
        /// true = 逐帧平滑滑动（消息循环只先对齐尺寸）；false = 立即跳位。
        animate: bool,
    },
    Hide,
}

/// 行内卡片的四种落位规则（贴 HUD / 收起提示卡 / 展开列表）。
fn inline_xy(
    w: f32,
    h: f32,
    ax: i32,
    ay: i32,
    compact: bool,
    beside_hud: Option<(i32, i32, i32, i32)>,
) -> (i32, i32) {
    let (x, y, _, _) = if let Some(hud) = beside_hud {
        crate::win_popup::inline_rect_beside_hud(hud, w, h)
    } else if compact {
        crate::win_popup::inline_preview_rect(w, h, ax, ay)
    } else {
        crate::win_popup::inline_rect(w, h, ax, ay)
    };
    (x, y)
}

pub struct InlineFloat {
    frame: InlineFrame,
    visible: bool,
    /// 最近一次真正落位的物理矩形（x, y, 逻辑 w, h）：目标没变就不重复挪窗。
    placed: Option<(i32, i32, f32, f32)>,
    /// 跟随动画：锚点变化时从当前显示位置缓出滑到新目标。
    anim: FollowAnim,
    /// 动画代际：新 Move / Show / Hide 递增，旧 tick 任务发现代际不符自退。
    anim_gen: u64,
    handle: AnyWindowHandle,
    raw: isize,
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
                        InlineOp::Show { dark, glass, w, h, x, y } => {
                            crate::gpui_float::show_float(raw, dark, glass, x, y, w, h);
                        }
                        InlineOp::Move { w, h, x, y, animate } => {
                            if animate {
                                // 尺寸先就位，位置由动画 tick 逐帧改。
                                crate::gpui_float::prepare_float(raw, w, h);
                            } else {
                                crate::gpui_float::move_float(raw, x, y, w, h);
                            }
                        }
                        InlineOp::Hide => {
                            crate::gpui_float::hide_float(raw);
                        }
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
                    crate::gpui_float::set_float_pos(raw, x, y);
                    last_sent = Some((x, y));
                }
                if !active {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, frame: InlineFrame, ops: &mut Vec<InlineOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let newly = frame.newly_shown;
        let compact = frame.compact;
        let (w, h, ax, ay) = (frame.win_w, frame.win_h, frame.ax, frame.ay);
        let beside_hud = frame.beside_hud;
        // 收起态每键重算位置：输入法候选窗随时会弹/收，必须跟着避让。
        // HUD 显隐/队列宽度变化会改变 beside_hud，也要重排卡片。
        let changed = compact
            || beside_hud != self.frame.beside_hud
            || (w - self.frame.win_w).abs() > 0.5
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
                let (x, y) = inline_xy(w, h, ax, ay, compact, beside_hud);
                self.placed = Some((x, y, w, h));
                self.anim_gen = self.anim_gen.wrapping_add(1);
                self.anim.jump(x, y);
                ops.push(InlineOp::Show {
                    dark,
                    glass,
                    w,
                    h,
                    x,
                    y,
                });
            } else if changed {
                let (x, y) = inline_xy(w, h, ax, ay, compact, beside_hud);
                let placed = Some((x, y, w, h));
                if self.placed != placed {
                    self.placed = placed;
                    let now = Instant::now();
                    let (cx0, cy0) = self.anim.current(now);
                    if self.frame.follow_anim && self.anim.start(cx0, cy0, x, y, now) {
                        self.anim_gen = self.anim_gen.wrapping_add(1);
                        ops.push(InlineOp::Move {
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
                        ops.push(InlineOp::Move {
                            w,
                            h,
                            x,
                            y,
                            animate: false,
                        });
                    }
                }
            }
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<InlineOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.placed = None;
        self.anim_gen = self.anim_gen.wrapping_add(1);
        self.anim.cancel();
        ops.push(InlineOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

/// 按字符下标把 preview 切成 前/命中/后 三段（命中为空则只有前段）。
fn split_hit(preview: &str, hi: Option<(usize, usize)>) -> (String, Option<String>, String) {
    let Some((s, e)) = hi else {
        return (preview.to_string(), None, String::new());
    };
    let bs = preview
        .char_indices()
        .nth(s)
        .map(|(i, _)| i)
        .unwrap_or(preview.len());
    let be = preview
        .char_indices()
        .nth(e)
        .map(|(i, _)| i)
        .unwrap_or(preview.len());
    if be <= bs {
        return (preview.to_string(), None, String::new());
    }
    (
        preview[..bs].to_string(),
        Some(preview[bs..be].to_string()),
        preview[be..].to_string(),
    )
}

impl Render for InlineFloat {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
                let card = card_bg(pal);
        let selected = self.frame.selected;
        let compact = self.frame.compact;
        let hint = self.frame.hint.clone();
        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .map(|(i, (preview, badge, _pinned, hi))| {
                // 收起态的 chip 不高亮整行，避免看起来像展开的列表。
                let is_sel = !compact && i == selected;
                let hint_inline = hint.clone();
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
                    .child({
                        // 命中段单独上色加粗（与主弹窗同一套 pinyin_hit_span 结果）。
                        let (before, hit, after) = split_hit(preview, *hi);
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .line_height(px(20.))
                            .text_size(px(12.5))
                            .child(
                                div().whitespace_nowrap().text_color(text_c).child(before),
                            )
                            .when_some(hit, |this, h| {
                                this.child(
                                    div()
                                        .whitespace_nowrap()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_sel {
                                            paint(pal.accent_ink)
                                        } else {
                                            paint(pal.mode)
                                        })
                                        .child(h),
                                )
                            })
                            .child(
                                div().whitespace_nowrap().text_color(text_c).child(after),
                            )
                    })
                    .when(compact, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .text_color(ink_muted(pal))
                                .child(hint_inline),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        // 收起态点击 = 展开列表（不是补全）：卡片可能只是「↓N」入口，
                        // 点一下就补全第一条会把拼音命中整段替换，太容易误伤。
                        let payload = if compact {
                            crate::plugin::PluginPayload::InlineKey(
                                crate::keyboard_hook::KeyEvt::InlineExpand,
                            )
                        } else {
                            crate::plugin::PluginPayload::InlineActivate(idx)
                        };
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::INLINE_ID,
                            payload,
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
            .when(!compact, |this| this.child(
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
            ))
    }
}
