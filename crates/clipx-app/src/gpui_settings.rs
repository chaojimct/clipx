//! 统一设置窗（GPUI）：左导航 + 右详情，全即时语义。
//!
//! 键盘录制由全局钩子在录制态直接吞键上报（RecordVk），这里只画覆盖层；
//! 文本行是真正的 GPUI 输入框，改动即发 CfgText。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::base::{Align, ElementExt as _, Placement, Positioner};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{card_bg, hwnd_raw, paint, rgba_hex, Pal};
use crate::logic::AppEvt;
use crate::plugin_win::{
    clamp_selected, pack_view, PluginSnapshot, SettingsMsg,
};
use crate::section::{CfgKind, NavGroup};

const NAV_W: f32 = 236.0;

enum Op {
    Show {
        dark: bool,
        glass: bool,
        scale: f32,
        anchor: Option<(i32, i32)>,
    },
    Hide,
}

pub struct SettingsWindow {
    snap: PluginSnapshot,
    selected: usize,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
    inputs: HashMap<String, Entity<InputState>>,
    trig: Entity<InputState>,
    body: Entity<InputState>,
    trig_seen: String,
    body_seen: String,
    opacity: Entity<SliderState>,
    dark: bool,
    glass: bool,
    /// 打开时以哪一点所在显示器为落点（剪贴板弹窗中心；None = 本窗所在屏）。
    anchor: Option<(i32, i32)>,
    drag_origin: Option<(i32, i32, i32, i32)>,
    /// 当前展开的下拉选择行 key（None = 都收起）。
    open_choice: Option<String>,
    /// 各下拉触发器在窗口坐标里的最新 bounds（prepaint 捕获），浮层按它锚定。
    choice_bounds: HashMap<String, Bounds<Pixels>>,
}

impl SettingsWindow {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<SettingsMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);

        // 原生 X：通知逻辑层收尾（清主密码等），窗口只隐藏不销毁。
        {
            let tx = evt_tx.clone();
            window.on_window_should_close(cx, move |_window, _cx| {
                let _ = tx.send(AppEvt::PluginClose);
                false
            });
        }

        let trig = cx.new(|cx| InputState::new(window, cx));
        let body = cx.new(|cx| InputState::new(window, cx));
        {
            let tx = evt_tx.clone();
            cx.subscribe(&trig, move |_this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    let _ = tx.send(AppEvt::PhraseTrig(v));
                }
            })
            .detach();
            let tx = evt_tx.clone();
            cx.subscribe(&body, move |_this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    let _ = tx.send(AppEvt::PhraseBody(v));
                }
            })
            .detach();
        }
        let opacity = cx.new(|_| {
            SliderState::new().min(0.4).max(1.0).step(0.01).default_value(1.0)
        });
        {
            let tx = evt_tx.clone();
            cx.subscribe(&opacity, move |_this, _s, event: &SliderEvent, _cx| {
                if let SliderEvent::Release(v) | SliderEvent::Change(v) = event {
                    let n = match *v {
                        SliderValue::Single(n) => n as f64,
                        SliderValue::Range(_, end) => end as f64,
                    }
                    .clamp(0.4, 1.0);
                    let _ = tx.send(AppEvt::CfgSlider("opacity".into(), n as f32));
                }
            })
            .detach();
        }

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
                let mut ops: Vec<Op> = Vec::new();
                let _ = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        SettingsMsg::Open(snap, sel, anchor) => {
                            ui.anchor = anchor;
                            ui.apply(*snap, sel, true, &mut ops, window, cx)
                        }
                        // 存量刷新绝不负责开窗：窗关着时 push 只更新数据，不能把设置窗弹出来。
                        SettingsMsg::Patch(snap, sel) => ui.apply(*snap, sel, false, &mut ops, window, cx),
                        SettingsMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                for op in ops {
                    match op {
                        Op::Show { dark, glass, scale, anchor } => crate::gpui_float::show_document(
                            raw,
                            860.0,
                            640.0,
                            dark,
                            glass,
                            scale,
                            anchor,
                        ),
                        // 文档窗用 hide_document：只收窗，不写悬浮球整窗穿透样式（否则再打开无法操作）。
                        Op::Hide => crate::gpui_float::hide_document(raw),
                    }
                }
            }
        })
        .detach();

        Self {
            snap: PluginSnapshot {
                packs: Vec::new(),
                sections: Vec::new(),
                recording: -1,
                vault_busy: false,
                vault_nocli: false,
                phrase: crate::plugin_win::PhraseView {
                    rows: Vec::new(),
                    index: 0,
                    trig: String::new(),
                    body: String::new(),
                },
                procs: Vec::new(),
                proc_index: 0,
                custom_rows: Vec::new(),
                rule_rows: Vec::new(),
                excl_rows: Vec::new(),
                legacy_visible: false,
                legacy_status: String::new(),
                legacy_has_autostart: false,
                legacy_busy: false,
                dark: true,
                glass: false,
            },
            selected: 0,
            visible: false,
            evt_tx,
            inputs: HashMap::new(),
            trig,
            body,
            trig_seen: String::new(),
            body_seen: String::new(),
            opacity,
            dark: true,
            glass: false,
            anchor: None,
            drag_origin: None,
            open_choice: None,
            choice_bounds: HashMap::new(),
        }
    }

    fn apply(
        &mut self,
        snap: PluginSnapshot,
        selected: usize,
        show: bool,
        ops: &mut Vec<Op>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show = show && !self.visible;
        self.dark = snap.dark;
        self.glass = snap.glass;
        let next_selected = clamp_selected(&snap, selected);
        if next_selected != self.selected {
            // 切走设置组时收起下拉，避免残留展开态落到新页面上。
            self.open_choice = None;
        }
        self.selected = next_selected;
        // 下拉 key 在当前组不存在（行被阶段门控隐藏）时也收起。
        if let Some(open_key) = self.open_choice.clone() {
            let still_there = snap
                .sections
                .get(self.selected)
                .map(|sec| {
                    sec.rows.iter().any(|r| {
                        matches!(&r.kind, CfgKind::Choice { key, .. } if *key == open_key)
                    })
                })
                .unwrap_or(false);
            if !still_there {
                self.open_choice = None;
            }
        }
        // 文本行：建/同步输入框（值不同才写，避免光标跳）。
        if let Some(sec) = snap.sections.get(self.selected) {
            let rows: Vec<(String, String, i32)> = sec
                .rows
                .iter()
                .filter_map(|r| match &r.kind {
                    CfgKind::Text { key, value, width } => {
                        Some((key.to_string(), value.clone(), *width))
                    }
                    _ => None,
                })
                .collect();
            for (key, value, _w) in rows {
                let entity = match self.inputs.get(&key) {
                    Some(e) => e.clone(),
                    None => {
                        let e = cx.new(|cx| InputState::new(window, cx));
                        let tx = self.evt_tx.clone();
                        let k = key.clone();
                        cx.subscribe(&e, move |_this, input, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::Change) {
                                let v = input.read(cx).value().to_string();
                                let _ = tx.send(AppEvt::CfgText(k.clone(), v));
                            }
                        })
                        .detach();
                        self.inputs.insert(key.clone(), e.clone());
                        e
                    }
                };
                if entity.read(cx).value().as_ref() != value.as_str() {
                    let _ = entity.update(cx, |st, cx| st.set_value(value.clone(), window, cx));
                }
            }
        }
        // 短语字段（不打断正在编辑的同一文本）。
        if self.trig_seen != snap.phrase.trig {
            let _ = self.trig.update(cx, |st, cx| {
                st.set_value(snap.phrase.trig.clone(), window, cx)
            });
            self.trig_seen = snap.phrase.trig.clone();
        }
        if self.body_seen != snap.phrase.body {
            let _ = self.body.update(cx, |st, cx| {
                st.set_value(snap.phrase.body.clone(), window, cx)
            });
            self.body_seen = snap.phrase.body.clone();
        }
        // 不透明度滑条：与快照对齐（拖动中同值 no-op）。
        let target = self
            .snap
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .find_map(|r| match &r.kind {
                CfgKind::Slider { key, value } if *key == "opacity" => Some(*value),
                _ => None,
            })
            .unwrap_or(1.0);
        let _ = self.opacity.update(cx, |st, cx| {
            let cur = st.value();
            let cur = match cur {
                SliderValue::Single(n) => n as f32,
                SliderValue::Range(_, e) => e as f32,
            };
            if (cur - target).abs() > 0.001 {
                st.set_value(SliderValue::Single(target as f32), window, cx);
            }
        });
        self.snap = snap;
        // visible 只在「真的 show」时置位：Patch 只更新数据，
        // 否则 visible 先变 true，下一次 Open 会被 show && !visible 挡掉 —— 设置窗再也开不出来。
        if show {
            self.visible = true;
            ops.push(Op::Show {
                dark: self.dark,
                glass: self.glass,
                scale: window.scale_factor(),
                anchor: self.anchor,
            });
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<Op>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.open_choice = None;
        ops.push(Op::Hide);
        cx.notify();
    }

    fn send(&self, evt: AppEvt) {
        let _ = self.evt_tx.send(evt);
    }

    /// Windows 上 GPUI 的 start_window_move 是空实现：自己记起点挪 HWND。
    fn begin_drag(&mut self, window: &Window) {
        let Some(raw) = hwnd_raw(window) else { return };
        let (cx, cy) = crate::gpui_float::cursor_pos();
        let (ox, oy) = crate::gpui_float::window_origin(raw);
        self.drag_origin = Some((cx, cy, ox, oy));
    }

    fn drag_move(&mut self, window: &Window) {
        let Some((sx, sy, ox, oy)) = self.drag_origin else { return };
        let Some(raw) = hwnd_raw(window) else { return };
        let (cx, cy) = crate::gpui_float::cursor_pos();
        crate::gpui_float::queue_window_move(raw, ox + (cx - sx), oy + (cy - sy));
    }

    fn pal(&self) -> Pal {
        Pal::new(self.dark, "Off", 0x139493, self.glass)
    }

    /// 单行配置的渲染：左侧标签 + 说明，右侧控件；下拉选择展开时在行下方列出全部候选项。
    fn cfg_row_element(
        &self,
        ri: usize,
        is_last: bool,
        row: &crate::section::CfgRow,
        pal: Pal,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let surface = paint(pal.surface);
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let muted = paint(pal.muted);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, if pal.dark { 0x66 } else { 0x88 });
        let hair = rgba_hex(pal.separator, if pal.dark { 0xB0 } else { 0xCC });
        let danger = paint(pal.danger);

        let wrap = |inner: Div| -> Div {
            div()
                .w_full()
                .when(!is_last, |d| d.border_b_1().border_color(hair))
                .px(px(14.))
                .py(px(10.))
                .child(inner)
        };

        match &row.kind {
            CfgKind::Info { text: t, warn } => {
                return wrap(
                    div()
                        .w_full()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(if *warn { danger } else { secondary })
                        .child(t.clone()),
                )
                .into_any_element();
            }
            CfgKind::Progress { value } => {
                let v = *value;
                return wrap(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .h(px(6.))
                                .rounded(px(3.))
                                .bg(rgba_hex(pal.border, 0xAA))
                                .child(
                                    div()
                                        .h(px(6.))
                                        .rounded(px(3.))
                                        .w(px(if v < 0. { 140. } else { 140.0 * v.clamp(0., 1.) }))
                                        .bg(accent),
                                ),
                        )
                        .when(v >= 0., |d| {
                            d.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(secondary)
                                    .child(format!("{}%", (v * 100.0).round() as i32)),
                            )
                        }),
                )
                .into_any_element();
            }
            _ => {}
        }

        let mut left = div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(2.));
        if !row.label.is_empty() {
            left = left.child(
                div()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text)
                    .child(row.label),
            );
        }
        if !row.help.is_empty() {
            left = left.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(muted)
                    .child(row.help),
            );
        }

        let mut right = div().flex_shrink_0().flex().items_center().gap(px(8.));
        let mut popup: Option<AnyElement> = None;

        match &row.kind {
            CfgKind::Toggle { key, on } => {
                let tx = self.evt_tx.clone();
                let k = key.to_string();
                let on = *on;
                right = right.child(
                    div()
                        .id(("tg", ri))
                        .w(px(38.))
                        .h(px(20.))
                        .rounded(px(10.))
                        .bg(if on { accent } else { rgba_hex(pal.border, 0xAA) })
                        .relative()
                        .cursor_pointer()
                        .child(
                            div()
                                .absolute()
                                .top(px(2.))
                                .left(px(if on { 20. } else { 2. }))
                                .w(px(16.))
                                .h(px(16.))
                                .rounded(px(8.))
                                .bg(if on { paint(0xFFFFFF) } else { paint(pal.card) }),
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx.send(AppEvt::CfgBool(k.clone()));
                            cx.stop_propagation();
                        }),
                );
            }
            CfgKind::Text { key, width, .. } => {
                if let Some(input) = self.inputs.get(*key).cloned() {
                    right = right.child(
                        div()
                            .w(px(*width as f32 + 16.))
                            .h(px(30.))
                            .rounded(px(6.))
                            .bg(surface)
                            .border_1()
                            .border_color(border)
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .child(Input::new(&input).appearance(false).h_full().w_full()),
                    );
                }
            }
            CfgKind::Choice { key, value, label, options } => {
                let open = self.open_choice.as_deref() == Some(*key);
                let k = key.to_string();
                let view = cx.entity();
                let bounds_key = key.to_string();
                let trigger = div()
                    .id(("sel", ri))
                    .h(px(30.))
                    .w(px(172.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if open { accent } else { border })
                    .bg(surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba_hex(pal.mode, 0x14)))
                    .text_size(px(12.))
                    .text_color(text)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(9.))
                            .text_color(if open { accent } else { muted })
                            .child(if open { "▴" } else { "▾" }),
                    )
                    .on_prepaint(move |bounds, _, cx| {
                        view.update(cx, |this, _| {
                            this.choice_bounds.insert(bounds_key.clone(), bounds);
                        });
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.open_choice = if open { None } else { Some(k.clone()) };
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    );
                right = right.child(trigger);
                if open {
                    // 浮层下拉：锚定在触发器下方右对齐，不挤压、不推动其它设置行。
                    let anchor = self.choice_bounds.get(*key).cloned().unwrap_or_else(|| {
                        Bounds::new(point(px(0.), px(0.)), size(px(172.), px(30.)))
                    });
                    let mut menu = div()
                        .id(("choice-menu", ri))
                        .occlude()
                        .w(px(204.))
                        .p(px(5.))
                        .rounded(px(9.))
                        .bg(paint(pal.card))
                        .border_1()
                        .border_color(rgba_hex(pal.border, if pal.dark { 0xAA } else { 0xCC }))
                        .shadow(vec![BoxShadow::new(
                            px(0.),
                            px(4.),
                            rgba_hex(0x000000, if pal.dark { 0x66 } else { 0x24 }),
                        )
                        .blur_radius(px(14.))
                        .spread_radius(px(0.))])
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            if this.open_choice.is_some() {
                                this.open_choice = None;
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }));
                    for (oi, (v, l)) in options.iter().enumerate() {
                        let cur = v == value;
                        let tx2 = self.evt_tx.clone();
                        let k2 = key.to_string();
                        let v2 = v.clone();
                        menu = menu.child(
                            div()
                                .id(("opt", (ri as u64) * 1000 + oi as u64))
                                .h(px(30.))
                                .w_full()
                                .px(px(8.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .when(cur, |d| d.bg(rgba_hex(pal.mode, 0x16)))
                                .when(!cur, |d| d.hover(|s| s.bg(rgba_hex(pal.mode, 0x0E))))
                                .text_size(px(12.))
                                .text_color(if cur { text } else { secondary })
                                .child(
                                    div()
                                        .w(px(14.))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.))
                                        .text_color(accent)
                                        .child(if cur { "✓" } else { "" }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .when(cur, |d| d.font_weight(FontWeight::MEDIUM))
                                        .child(l.clone()),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_choice = None;
                                        let _ = tx2.send(AppEvt::CfgChoice(
                                            k2.clone(),
                                            v2.clone(),
                                        ));
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                        );
                    }
                    let positioned = Positioner::side(anchor)
                        .placement(Placement::Bottom)
                        .align(Align::End)
                        .offset(px(6.))
                        .margin(px(8.))
                        .occlude()
                        .child(menu);
                    popup = Some(
                        deferred(positioned)
                            .with_priority(gpui_kit::base::POPUP_PRIORITY)
                            .into_any_element(),
                    );
                }
            }
            CfgKind::Action { key, label, danger: d, enabled } => {
                let tx = self.evt_tx.clone();
                let k = key.to_string();
                let en = *enabled;
                let d = *d;
                right = right.child(
                    div()
                        .h(px(30.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if d { rgba_hex(pal.danger, 0x88) } else { border })
                        .bg(surface)
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(if !en { muted } else if d { danger } else { text })
                        .when(en, |this| {
                            this.cursor_pointer().hover(|s| s.bg(rgba_hex(pal.mode, 0x14)))
                        })
                        .child(label.clone())
                        .when(en, |this| {
                            this.on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::CfgAction(k.clone()));
                                cx.stop_propagation();
                            })
                        }),
                );
            }
            CfgKind::Record { slot, label, recording } => {
                let tx = self.evt_tx.clone();
                let s = *slot;
                let rec = *recording;
                right = right.child(
                    div()
                        .h(px(30.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if rec { accent } else { border })
                        .bg(if rec { rgba_hex(pal.mode, 0x1E) } else { surface })
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(if rec { accent } else { text })
                        .child(if rec {
                            crate::i18n::tf("按下快捷键… Esc 取消")
                        } else {
                            label.clone()
                        })
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx.send(AppEvt::CfgRecord(s));
                            cx.stop_propagation();
                        }),
                );
            }
            CfgKind::Slider { value, .. } => {
                let v = *value;
                right = right
                    .child(div().w(px(190.)).child(Slider::new(&self.opacity)))
                    .child(
                        div()
                            .w(px(42.))
                            .text_size(px(12.))
                            .text_color(secondary)
                            .child(format!("{}%", (v * 100.0).round() as i32)),
                    );
            }
            _ => {}
        }

        let top = div()
            .w_full()
            .flex()
            .items_start()
            .gap(px(16.))
            .child(left)
            .child(right);
        let body = div().w_full().flex().flex_col().gap(px(6.)).child(top);
        let mut row_el = wrap(body);
        if let Some(pop) = popup {
            // deferred 浮层：挂在行元素下但不占布局，由 Positioner 锚定到窗口坐标。
            row_el = row_el.child(pop);
        }
        row_el.into_any_element()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
        let page = paint(pal.card);
        let card = card_bg(pal);
        let surface = paint(pal.surface);
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let muted = paint(pal.muted);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, if pal.dark { 0x66 } else { 0x88 });
        let danger = paint(pal.danger);
        let selected = self.selected;

        // ---- 左导航 ----
        let mut nav = div().w(px(NAV_W)).flex_shrink_0().rounded(px(10.)).bg(surface)
            .border_1().border_color(border).p(px(10.)).flex().flex_col().gap(px(4.));
        let mut last_group: Option<NavGroup> = None;
        for (i, sec) in self.snap.sections.iter().enumerate() {
            if last_group != Some(sec.group) {
                let label = match sec.group {
                    NavGroup::Settings => crate::i18n::t("设置"),
                    NavGroup::Plugins => crate::i18n::t("插件"),
                    NavGroup::Other => crate::i18n::t("其他"),
                };
                nav = nav.child(
                    div().px(px(8.)).pt(px(6.)).pb(px(2.)).text_size(px(10.5))
                        .text_color(muted).child(label),
                );
                last_group = Some(sec.group);
            }
            let on = i == selected;
            let tx = self.evt_tx.clone();
            let idx = i as i32;
            let dot = sec.dot;
            nav = nav.child(
                div()
                    .id(("nav", i))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(rgba_hex(pal.mode, 0x1E)))
                    .when(!on, |this| this.hover(|s| s.bg(rgba_hex(pal.mode, 0x10))))
                    .when(!dot.is_empty(), |this| {
                        this.child(
                            div().w(px(8.)).h(px(8.)).rounded(px(4.)).bg(if dot == "ok" {
                                accent
                            } else if dot == "warn" {
                                paint(pal.highlight)
                            } else {
                                muted
                            }),
                        )
                    })
                    .child(
                        div().flex_1().min_w(px(0.)).h(px(18.)).line_height(px(18.))
                            .overflow_hidden().whitespace_nowrap().text_ellipsis()
                            .text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                            .text_color(text).child(sec.name),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.open_choice = None;
                            let _ = tx.send(AppEvt::PluginSelect(idx));
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            );
        }
        nav = nav.child(div().flex_1()).child(
            div().px(px(8.)).pb(px(4.)).text_size(px(11.)).text_color(muted)
                .child(crate::i18n::tf(&format!("共 {} 项", self.snap.sections.len()))),
        );

        // ---- 右详情：标题 + 分组卡片（每组小标题 + 圆角卡片，行内左右两列） ----
        let mut detail = div().flex().flex_col().gap(px(14.)).p(px(18.)).w_full();
        if let Some(sec) = self.snap.sections.get(selected) {
            detail = detail.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pb(px(2.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .line_height(px(26.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text)
                            .child(sec.name),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(muted)
                            .child(sec.note),
                    ),
            );

            let rows = &sec.rows;
            let mut start = 0usize;
            while start < rows.len() {
                let group = rows[start].group;
                let mut end = start + 1;
                while end < rows.len() && rows[end].group == group {
                    end += 1;
                }
                if !group.is_empty() {
                    detail = detail.child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pt(px(2.))
                            .child(
                                div()
                                    .w(px(3.))
                                    .h(px(12.))
                                    .rounded(px(1.5))
                                    .bg(rgba_hex(pal.mode, 0xB0)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(secondary)
                                    .child(group),
                            ),
                    );
                }
                let mut group_card = div()
                    .w_full()
                    .rounded(px(10.))
                    .bg(page)
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .flex()
                    .flex_col();
                for ri in start..end {
                    let is_last = ri + 1 == end;
                    group_card = group_card
                        .child(self.cfg_row_element(ri, is_last, &rows[ri], pal, cx));
                }
                detail = detail.child(group_card);
                start = end;
            }

            // ---- 关联拓展包 ----
            let pv = if self.snap.vault_nocli && sec.id == "vault" {
                None
            } else {
                sec.pack.and_then(|k| pack_view(&self.snap.packs, k))
            };
            if let Some(pv) = pv {
                let mut card = div().w_full().rounded(px(8.)).bg(page).p(px(10.))
                    .flex().flex_col().gap(px(4.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(pv.name))
                    .child(div().text_size(px(11.)).text_color(muted).child(pv.desc));
                let mut line = div().w_full().flex().items_center().gap(px(8.))
                    .child(div().flex_1().text_size(px(11.)).text_color(secondary)
                        .child(crate::i18n::tf(&format!("状态：{}", pv.state))));
                if pv.has_btn {
                    let tx = self.evt_tx.clone();
                    let label = pv.btn_label.clone();
                    let is_url = pv.btn_is_url;
                    let target = pv.btn_target.clone();
                    line = line.child(
                        div().h(px(26.)).px(px(10.)).rounded(px(6.)).bg(accent)
                            .flex().items_center().text_size(px(11.5))
                            .text_color(paint(0xFFFFFF)).cursor_pointer()
                            .child(label)
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if is_url {
                                    let _ = tx.send(AppEvt::OpenUrl(target.clone()));
                                } else {
                                    let _ = tx.send(AppEvt::PackDownload(target.clone()));
                                }
                                cx.stop_propagation();
                            }),
                    );
                }
                card = card.child(line)
                    .child(div().text_size(px(11.)).text_color(muted).child(pv.note));
                detail = detail.child(card);
            }

            // ---- 短语编辑器 ----
            if sec.phrases {
                detail = detail.child(
                    div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("快捷短语")),
                );
                let mut list = div().w_full().flex().flex_col().gap(px(6.));
                for (pi, line) in self.snap.phrase.rows.iter().enumerate() {
                    let on = pi == self.snap.phrase.index;
                    let tx = self.evt_tx.clone();
                    let idx = pi as i32;
                    list = list.child(
                        div().h(px(32.)).w_full().rounded(px(8.)).px(px(10.))
                            .bg(if on { rgba_hex(pal.mode, 0x1E) } else { surface })
                            .border_1().border_color(if on { accent } else { border })
                            .flex().items_center().cursor_pointer()
                            .text_size(px(12.)).text_color(text)
                            .overflow_hidden()
                            .child(line.clone())
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::PhraseSel(idx));
                                cx.stop_propagation();
                            }),
                    );
                }
                detail = detail.child(list);
                {
                    let tx_add = self.evt_tx.clone();
                    let tx_del = self.evt_tx.clone();
                    detail = detail.child(
                        div().flex().gap(px(8.)).child(
                            div().h(px(28.)).px(px(12.)).rounded(px(6.)).border_1()
                                .border_color(border).bg(surface).flex().items_center()
                                .text_size(px(12.)).text_color(text).cursor_pointer()
                                .hover(|s| s.bg(rgba_hex(pal.mode, 0x14)))
                                .child(crate::i18n::t("新增空短语"))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let _ = tx_add.send(AppEvt::PhraseAdd);
                                    cx.stop_propagation();
                                }),
                        )
                        .child(
                            div().h(px(28.)).px(px(12.)).rounded(px(6.)).border_1()
                                .border_color(rgba_hex(pal.danger, 0x88)).bg(surface)
                                .flex().items_center().text_size(px(12.)).text_color(danger)
                                .cursor_pointer().child(crate::i18n::t("删除选中"))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let _ = tx_del.send(AppEvt::PhraseDel);
                                    cx.stop_propagation();
                                }),
                        ),
                    );
                }
                detail = detail
                    .child(
                        div().flex().items_center().gap(px(12.))
                            .child(div().w(px(120.)).text_size(px(12.5)).text_color(text).child(crate::i18n::t("触发词")))
                            .child(inline_field(&self.trig, 220., pal)),
                    )
                    .child(
                        div().flex().items_center().gap(px(12.))
                            .child(div().w(px(120.)).text_size(px(12.5)).text_color(text).child(crate::i18n::t("正文")))
                            .child(inline_field(&self.body, 280., pal)),
                    );
            }

            // ---- 高级：穿透规则 / 排除应用 / 最近进程 ----
            if sec.id == "advanced" {
                detail = detail.child(div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("穿透规则")));
                let mut list = div().w_full().flex().flex_col().gap(px(6.));
                for (i, r) in self.snap.rule_rows.iter().enumerate() {
                    let tx = self.evt_tx.clone();
                    let idx = i as i32;
                    list = list.child(
                        div().w_full().flex().items_center().gap(px(8.))
                            .child(div().flex_1().text_size(px(12.)).text_color(text).child(r.clone()))
                            .child(
                                div().h(px(24.)).px(px(10.)).rounded(px(6.)).border_1()
                                    .border_color(rgba_hex(pal.danger, 0x88)).text_size(px(11.))
                                    .text_color(danger).flex().items_center().cursor_pointer()
                                    .child(crate::i18n::t("删除"))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let _ = tx.send(AppEvt::RuleDel(idx));
                                        cx.stop_propagation();
                                    }),
                            ),
                    );
                }
                detail = detail.child(list);
                detail = detail
                    .child(div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("排除应用")))
                    .child(div().text_size(px(11.)).text_color(muted).child(crate::i18n::t("前台属于这些进程时，全局热键不触发")));
                let mut list = div().w_full().flex().flex_col().gap(px(6.));
                for (i, r) in self.snap.excl_rows.iter().enumerate() {
                    let tx = self.evt_tx.clone();
                    let idx = i as i32;
                    list = list.child(
                        div().w_full().flex().items_center().gap(px(8.))
                            .child(div().flex_1().text_size(px(12.)).text_color(text).child(r.clone()))
                            .child(
                                div().h(px(24.)).px(px(10.)).rounded(px(6.)).border_1()
                                    .border_color(rgba_hex(pal.danger, 0x88)).text_size(px(11.))
                                    .text_color(danger).flex().items_center().cursor_pointer()
                                    .child(crate::i18n::t("删除"))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let _ = tx.send(AppEvt::ExclDel(idx));
                                        cx.stop_propagation();
                                    }),
                            ),
                    );
                }
                detail = detail.child(list);
                detail = detail.child(div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("最近进程")));
                let mut list = div().w_full().flex().flex_col().gap(px(4.));
                for (i, r) in self.snap.procs.iter().enumerate() {
                    let on = i == self.snap.proc_index;
                    let tx = self.evt_tx.clone();
                    let idx = i as i32;
                    list = list.child(
                        div().h(px(26.)).w_full().rounded(px(6.)).px(px(8.))
                            .when(on, |this| this.bg(rgba_hex(pal.mode, 0x1E)))
                            .flex().items_center().text_size(px(12.)).text_color(text)
                            .cursor_pointer().child(r.clone())
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::PluginProcSel(idx));
                                cx.stop_propagation();
                            }),
                    );
                }
                detail = detail.child(list);
                {
                    let tx = self.evt_tx.clone();
                    detail = detail.child(
                        div().h(px(28.)).px(px(12.)).rounded(px(6.)).border_1()
                            .border_color(border).bg(surface).flex().items_center()
                            .text_size(px(12.)).text_color(text).cursor_pointer()
                            .hover(|s| s.bg(rgba_hex(pal.mode, 0x14)))
                            .child(crate::i18n::t("添加到排除"))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::ExclAdd);
                                cx.stop_propagation();
                            }),
                    );
                }
            }

            // ---- filejump：自定义对话框列表 ----
            if sec.id == "filejump" {
                detail = detail.child(div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("已收录窗口")));
                let mut list = div().w_full().flex().flex_col().gap(px(6.));
                for (i, r) in self.snap.custom_rows.iter().enumerate() {
                    let tx = self.evt_tx.clone();
                    let idx = i as i32;
                    list = list.child(
                        div().w_full().flex().items_center().gap(px(8.))
                            .child(div().flex_1().text_size(px(12.)).text_color(text).child(r.clone()))
                            .child(
                                div().h(px(24.)).px(px(10.)).rounded(px(6.)).border_1()
                                    .border_color(rgba_hex(pal.danger, 0x88)).text_size(px(11.))
                                    .text_color(danger).flex().items_center().cursor_pointer()
                                    .child(crate::i18n::t("删除"))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let _ = tx.send(AppEvt::CustomDel(idx));
                                        cx.stop_propagation();
                                    }),
                            ),
                    );
                }
                detail = detail.child(list);
            }

            // ---- about：老版迁移卡片 ----
            if sec.id == "about" && self.snap.legacy_visible {
                detail = detail
                    .child(div().pt(px(6.)).text_size(px(11.)).text_color(muted).child(crate::i18n::t("老版 ClipboardX 迁移收尾")))
                    .child(div().text_size(px(12.)).text_color(secondary).child(self.snap.legacy_status.clone()));
                let tx = self.evt_tx.clone();
                let en = self.snap.legacy_has_autostart && !self.snap.legacy_busy;
                detail = detail.child(
                    div().h(px(28.)).px(px(12.)).rounded(px(6.)).bg(accent)
                        .flex().items_center().text_size(px(12.))
                        .text_color(paint(0xFFFFFF))
                        .when(en, |this| this.cursor_pointer())
                        .child(if self.snap.legacy_busy { crate::i18n::t("处理中…") } else { crate::i18n::t("停用老版开机自启") })
                        .when(en, |this| {
                            this.on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::LegacyDisableAutostart);
                                cx.stop_propagation();
                            })
                        }),
                );
                detail = detail.child(
                    div().text_size(px(11.5)).text_color(danger)
                        .child(crate::i18n::t("停用只移除开机自启，不动老版程序与历史数据。确认历史已导入后，可运行老版卸载程序——卸载时选「否」保留数据，切勿选「是」（会一并删除历史库）。")),
                );
            }
        }

        let detail_card = div().id("settings-detail").flex_1().min_w(px(0.)).rounded(px(10.)).bg(surface)
            .border_1().border_color(border).overflow_y_scroll().child(detail);

        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(card)
            .overflow_hidden()
            .child({
                let tx_close = self.evt_tx.clone();
                div()
                    // mac 有原生红绿灯：标题栏压到系统标题栏高度（28），标题居中且与红绿灯同一水平线。
                    .h(px(if cfg!(target_os = "macos") { 28. } else { 40. }))
                    .px(px(14.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(rgba_hex(pal.separator, 0xA0))
                    .child({
                        let t = div().text_size(px(14.)).font_weight(FontWeight::BOLD).text_color(text)
                            .child(crate::i18n::t("设置"));
                        if cfg!(target_os = "macos") {
                            // 居中显示（对齐系统窗口标题的位置）。
                            t.flex_1().text_center()
                        } else {
                            t
                        }
                    })
                    .children(if cfg!(target_os = "macos") {
                        None
                    } else {
                        Some(div().flex_1())
                    })
                    // mac 用原生红灯关闭（已拦截成「只隐藏」），不再画右侧 ×。
                    .children(if cfg!(target_os = "macos") {
                        None
                    } else {
                        Some(
                        div()
                            .id("settings-close")
                            .w(px(24.))
                            .h(px(24.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.))
                            .text_color(secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba_hex(pal.mode, 0x18)).text_color(text))
                            .child("×")
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx_close.send(AppEvt::PluginClose);
                                cx.stop_propagation();
                            }),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, _| this.begin_drag(window)),
                    )
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div().text_size(px(11.)).text_color(muted).child(
                            crate::i18n::t("左侧选条目，右侧调；所有改动即时生效并落盘（危险操作二次确认），无需保存。"),
                        ),
                    )
                    .child(
                        div().flex_1().min_h(px(0.)).flex().gap(px(12.))
                            .child(nav)
                            .child(detail_card),
                    ),
            )
            // 录制覆盖层：只做提示，按键由全局钩子吞并上报。
            .when(self.snap.recording >= 0, |this| {
                this.child(
                    div().absolute().inset_0().flex().items_center().justify_center()
                        .bg(rgba_hex(0x000000, 0x66))
                        .child(
                            div().w(px(300.)).rounded(px(10.)).bg(surface)
                                .border_1().border_color(accent).p(px(18.))
                                .flex().flex_col().items_center().gap(px(6.))
                                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text).child(crate::i18n::t("按下快捷键…")))
                                .child(div().text_size(px(11.)).text_color(muted).child(crate::i18n::t("Esc 取消"))),
                        ),
                )
            })
            .on_mouse_move(
                cx.listener(|this, _event: &MouseMoveEvent, window, _| this.drag_move(window)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag_origin = None),
            )
    }
}

fn inline_field(input: &Entity<InputState>, width: f32, pal: Pal) -> Div {
    div()
        .w(px(width))
        .h(px(30.))
        .rounded(px(6.))
        .bg(paint(pal.surface))
        .border_1()
        .border_color(rgba_hex(pal.border, if pal.dark { 0x55 } else { 0x88 }))
        .px(px(8.))
        .flex()
        .items_center()
        .child(Input::new(input).appearance(false).h_full().w_full())
}
