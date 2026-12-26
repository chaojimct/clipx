//! 登录 / 解锁弹窗（GPUI）：字体框是真正的输入框，状态由 DialogMsg 驱动。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{card_bg, hwnd_raw, paint, rgba_hex, Pal};
use crate::logic::AppEvt;
use crate::vault_dialog::{DialogInit, DialogMsg, DialogSnapshot};

const W: f32 = 460.0;

enum Op {
    Show { dark: bool, glass: bool, h: f32, focus: Focus, scale: f32, anchor: Option<(i32, i32)> },
    Resize { h: f32 },
    Hide,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Email,
    Pw,
    Server,
    Code,
    None,
}

fn height(init: &DialogInit) -> f32 {
    match (init.mode, init.step) {
        ("unlock", _) => 216.0,
        ("login", 2) => 300.0,
        ("login", _) if init.show_server => 364.0,
        _ => 300.0,
    }
}

fn snap_height(mode: &str, step: u8, show_server: bool) -> f32 {
    match (mode, step) {
        ("unlock", _) => 216.0,
        ("login", 2) => 300.0,
        ("login", _) if show_server => 364.0,
        _ => 300.0,
    }
}

pub struct VaultDialogFloat {
    mode: String,
    step: u8,
    busy: bool,
    status: String,
    status_warn: bool,
    suggest_login: bool,
    show_server: bool,
    method: u8,
    hello_available: bool,
    visible: bool,
    dark: bool,
    glass: bool,
    drag_origin: Option<(i32, i32, i32, i32)>,
    evt_tx: mpsc::Sender<AppEvt>,
    email: Entity<InputState>,
    pw: Entity<InputState>,
    server: Entity<InputState>,
    code: Entity<InputState>,
}

impl VaultDialogFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<DialogMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        {
            let tx = evt_tx.clone();
            window.on_window_should_close(cx, move |_window, _cx| {
                let _ = tx.send(AppEvt::VaultDialogClose);
                false
            });
        }
        let email = cx.new(|cx| InputState::new(window, cx));
        let pw = cx.new(|cx| InputState::new(window, cx).masked(true));
        let server = cx.new(|cx| InputState::new(window, cx));
        let code = cx.new(|cx| InputState::new(window, cx));
        for (key, ent) in [
            ("email", &email),
            ("pw", &pw),
            ("server", &server),
            ("code", &code),
        ] {
            let tx = evt_tx.clone();
            let k = key.to_string();
            cx.subscribe(ent, move |_this, input, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let v = input.read(cx).value().to_string();
                        let _ = tx.send(AppEvt::VaultDialogField(k.clone(), v));
                    }
                    // 解锁/登录窗里回车 = 点主按钮（和 WPF 版一致）。
                    // 主弹窗的 Enter 被钩子当粘贴键；弹窗开着时钩子已放行，
                    // 事件由 GPUI 输入框接住，这里转成 submit。
                    InputEvent::PressEnter { .. } => {
                        let _ = tx.send(AppEvt::VaultDialogAction("submit".into()));
                    }
                    _ => {}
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
                        DialogMsg::Open { init, dark, glass } => {
                            ui.apply_open(*init, dark, glass, &mut ops, window, cx)
                        }
                        DialogMsg::Push(snap) => ui.apply_push(*snap, &mut ops, cx),
                        DialogMsg::Hide => ui.apply_hide(&mut ops, cx),
                    })
                });
                let mut focus_after: Option<Focus> = None;
                for op in ops {
                    match op {
                        Op::Show { dark, glass, h, focus, scale, anchor } => {
                            crate::gpui_float::show_document(raw, W, h, dark, glass, scale, anchor);
                            focus_after = Some(focus);
                        }
                        Op::Resize { h } => {
                            crate::gpui_float::resize_document(raw, W, h);
                        }
                        Op::Hide => crate::gpui_float::hide_document(raw),
                    }
                }
                if let Some(f) = focus_after {
                    if f != Focus::None {
                        let _ = cx.update_window(handle, |_, window, cx| {
                            this.update(cx, |ui, cx| {
                                if let Some(fh) = ui.focus_handle_for(f, cx) {
                                    window.focus(&fh, cx);
                                }
                            })
                        });
                    }
                }
            }
        })
        .detach();

        Self {
            mode: "login".into(),
            step: 1,
            busy: false,
            status: String::new(),
            status_warn: false,
            suggest_login: false,
            show_server: false,
            method: 0,
            hello_available: false,
            visible: false,
            dark: true,
            glass: false,
            drag_origin: None,
            evt_tx,
            email,
            pw,
            server,
            code,
        }
    }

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

    fn apply_open(
        &mut self,
        init: DialogInit,
        dark: bool,
        glass: bool,
        ops: &mut Vec<Op>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dark = dark;
        self.glass = glass;
        self.mode = init.mode.to_string();
        self.step = init.step;
        self.busy = false;
        self.status.clear();
        self.status_warn = false;
        self.suggest_login = false;
        self.show_server = init.show_server;
        self.hello_available = init.hello_available;
        self.method = 0;
        let h = height(&init);
        let _ = self.email.update(cx, |st, cx| {
            st.set_value(init.email.clone(), window, cx)
        });
        let _ = self.pw.update(cx, |st, cx| st.set_value("", window, cx));
        let _ = self.server.update(cx, |st, cx| {
            st.set_value(init.server.clone(), window, cx)
        });
        let _ = self.code.update(cx, |st, cx| st.set_value("", window, cx));
        let focus = if init.mode == "login" && init.step == 1 {
            Focus::Email
        } else if init.mode == "login" && init.step == 2 {
            Focus::Code
        } else {
            Focus::Pw
        };
        let _ = window;
        self.visible = true;
        // 主弹窗还在背后显示，但键盘必须全部让给本窗（否则字符进搜索框）。
        crate::keyboard_hook::set_vault_dialog_open(true);
        ops.push(Op::Show {
            dark,
            glass,
            h,
            focus,
            scale: window.scale_factor(),
            anchor: init.anchor,
                });
        cx.notify();
    }

    fn focus_handle_for(
        &self,
        f: Focus,
        cx: &mut Context<Self>,
    ) -> Option<gpui::FocusHandle> {
        match f {
            Focus::Email => Some(self.email.read(cx).focus_handle(cx)),
            Focus::Pw => Some(self.pw.read(cx).focus_handle(cx)),
            Focus::Server => Some(self.server.read(cx).focus_handle(cx)),
            Focus::Code => Some(self.code.read(cx).focus_handle(cx)),
            Focus::None => None,
        }
    }

    fn apply_push(&mut self, snap: DialogSnapshot, ops: &mut Vec<Op>, cx: &mut Context<Self>) {
        let old_h = snap_height(&self.mode, self.step, self.show_server);
        let new_h = snap_height(snap.mode, snap.step, snap.show_server);
        self.mode = snap.mode.to_string();
        self.step = snap.step;
        self.busy = snap.busy;
        self.status = snap.status;
        self.status_warn = snap.status_warn;
        self.suggest_login = snap.suggest_login;
        self.show_server = snap.show_server;
        self.method = snap.method;
        self.hello_available = snap.hello_available;
        if (old_h - new_h).abs() > 0.5 {
            ops.push(Op::Resize { h: new_h });
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<Op>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        crate::keyboard_hook::set_vault_dialog_open(false);
        ops.push(Op::Hide);
        cx.notify();
    }

    fn send(&self, evt: AppEvt) {
        let _ = self.evt_tx.send(evt);
    }
}

impl Render for VaultDialogFloat {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        let pal = self.pal();
        let page = card_bg(pal);
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let muted = paint(pal.muted);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, 0x88);
        let danger = paint(pal.danger);
        let login = self.mode == "login";
        let unlock = !login;

        let title = if unlock {
            crate::i18n::t("解锁密码库")
        } else if self.step == 2 {
            crate::i18n::t("登录 · 二次验证")
        } else {
            crate::i18n::t("登录 Bitwarden")
        };
        let desc = if unlock {
            crate::i18n::t("输入主密码解锁；关闭窗口即清空，不保存。")
        } else if self.step == 2 {
            crate::i18n::t("账号开启了二次验证，输入验证码完成登录。")
        } else {
            crate::i18n::t("主密码只进内存、永不保存；自建服务器（Vaultwarden）可在下方填地址。")
        };

        let mut body = div().w_full().flex().flex_col().gap(px(8.));
        // 字段行 helper 由闭包不好写，逐段展开。
        let field_row = |label: &str, input: Entity<InputState>| {
            div().w_full().flex().items_center().gap(px(10.))
                .child(div().w(px(76.)).text_size(px(12.)).text_color(text).child(label.to_string()))
                .child(field_box(&input, pal))
        };

        if login && self.step == 1 {
            body = body
                .child(section(crate::i18n::t("账号"), muted))
                .child(field_row(crate::i18n::t("邮箱"), self.email.clone()))
                .child(field_row(crate::i18n::t("主密码"), self.pw.clone()));
            let tx = self.evt_tx.clone();
            let open = self.show_server;
            body = body.child(
                div().w_full().flex().items_center().gap(px(10.))
                    .child(div().w(px(76.)).text_size(px(12.)).text_color(text).child(crate::i18n::t("自建服务器")))
                    .child(
                        div().h(px(26.)).px(px(12.)).rounded(px(6.)).border_1()
                            .border_color(if open { accent } else { border })
                            .bg(if open { rgba_hex(pal.mode, 0x1E) } else { paint(pal.surface) })
                            .flex().items_center().text_size(px(12.))
                            .text_color(if open { accent } else { text }).cursor_pointer()
                            .child(if open { crate::i18n::t("收起地址") } else { crate::i18n::t("展开填地址") })
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::VaultDialogAction("server".into()));
                                cx.stop_propagation();
                            }),
                    ),
            );
            if self.show_server {
                body = body.child(field_row(crate::i18n::t("服务器地址"), self.server.clone()));
            }
        }

        if login && self.step == 2 {
            body = body.child(section(crate::i18n::t("验证方式"), muted)).child({
                let tx0 = self.evt_tx.clone();
                let tx1 = self.evt_tx.clone();
                let m = self.method;
                div().w_full().flex().items_center().gap(px(8.)).child(chip(crate::i18n::t("验证器 App"), m == 0, accent, text, border, pal, move |cx| {
                    let _ = tx0.send(AppEvt::VaultDialogField("method".into(), "0".into()));
                    cx.stop_propagation();
                })).child(chip(crate::i18n::t("邮箱"), m == 1, accent, text, border, pal, move |cx| {
                    let _ = tx1.send(AppEvt::VaultDialogField("method".into(), "1".into()));
                    cx.stop_propagation();
                }))
            });
            body = body.child({
                let tx = self.evt_tx.clone();
                let email_method = self.method == 1;
                div().w_full().flex().items_center().gap(px(10.))
                    .child(div().w(px(76.)).text_size(px(12.)).text_color(text).child(crate::i18n::t("验证码")))
                    .child(field_box(&self.code, pal))
                    .when(email_method, |this| this.child(
                        div().h(px(28.)).px(px(10.)).rounded(px(6.)).border_1()
                            .border_color(border).bg(paint(pal.surface)).flex().items_center()
                            .text_size(px(12.)).text_color(text).cursor_pointer().child(crate::i18n::t("发送验证码"))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::VaultDialogAction("send-email".into()));
                                cx.stop_propagation();
                            }),
                    ))
            });
        }

        if unlock {
            body = body.child(section(crate::i18n::t("解锁"), muted)).child({
                let tx = self.evt_tx.clone();
                let hello = self.hello_available;
                div().w_full().flex().items_center().gap(px(10.))
                    .child(div().w(px(76.)).text_size(px(12.)).text_color(text).child(crate::i18n::t("主密码")))
                    .child(field_box(&self.pw, pal))
                    .when(hello, |this| this.child(
                        div().h(px(28.)).px(px(10.)).rounded(px(6.)).border_1()
                            .border_color(border).bg(paint(pal.surface)).flex().items_center()
                            .text_size(px(12.)).text_color(text).cursor_pointer().child(crate::hello::hello_name!())
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = tx.send(AppEvt::VaultDialogAction("hello".into()));
                                cx.stop_propagation();
                            }),
                    ))
            });
        }

        if !self.status.is_empty() {
            body = body.child(
                div().w_full().text_size(px(11.))
                    .text_color(if self.status_warn { danger } else { secondary })
                    .child(self.status.clone()),
            );
        }
        if self.suggest_login {
            let tx = self.evt_tx.clone();
            body = body.child(
                div().h(px(26.)).px(px(10.)).rounded(px(6.)).border_1().border_color(border)
                    .bg(paint(pal.surface)).flex().items_center().text_size(px(12.)).text_color(text)
                    .cursor_pointer().child(crate::i18n::t("还没登录？改为登录 →"))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::VaultDialogAction("switch".into()));
                        cx.stop_propagation();
                    }),
            );
        }

        // 主按钮排
        let submit_label = if self.busy {
            crate::i18n::t("请稍候…")
        } else if unlock {
            crate::i18n::t("解锁")
        } else if self.step == 2 {
            crate::i18n::t("继续")
        } else {
            crate::i18n::t("登录")
        };
        let tx_submit = self.evt_tx.clone();
        let tx_cancel = self.evt_tx.clone();
        let tx_back = self.evt_tx.clone();
        let en = !self.busy;
        let mut buttons = div().w_full().flex().items_center().justify_end().gap(px(8.));
        if login && self.step == 2 {
            buttons = buttons.child(
                small_btn(crate::i18n::t("返回上一步"), false, false, en, text, border, pal.surface, move |cx| {
                    let _ = tx_back.send(AppEvt::VaultDialogAction("back".into()));
                    cx.stop_propagation();
                }),
            );
        }
        buttons = buttons
            .child(small_btn(submit_label, true, false, en, text, border, pal.surface, move |cx| {
                let _ = tx_submit.send(AppEvt::VaultDialogAction("submit".into()));
                cx.stop_propagation();
            }))
            .child(small_btn(crate::i18n::t("取消"), false, false, en, text, border, pal.surface, move |cx| {
                let _ = tx_cancel.send(AppEvt::VaultDialogClose);
                cx.stop_propagation();
            }));

        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(page)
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
                            .child(title);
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
                            .id("vault-dialog-close")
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
                                let _ = tx_close.send(AppEvt::VaultDialogClose);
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
                    .child(div().w_full().text_size(px(11.)).text_color(muted).child(desc))
                    .child(body)
                    .child(div().flex_1())
                    .child(buttons),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                // Esc 关闭登录/解锁窗（先交给输入法取消组字，再到这里）。
                if event.keystroke.key == "escape" {
                    let _ = this.evt_tx.send(AppEvt::VaultDialogClose);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_move(
                cx.listener(|this, _event: &MouseMoveEvent, window, _| this.drag_move(window)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag_origin = None),
            )
    }
}

fn section(label: &str, muted: gpui::Hsla) -> Div {
    div().pt(px(4.)).text_size(px(10.5)).text_color(muted).child(label.to_string())
}

fn chip(
    label: &str,
    armed: bool,
    accent: gpui::Hsla,
    text: gpui::Hsla,
    border: gpui::Hsla,
    pal: Pal,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .h(px(26.))
        .px(px(12.))
        .rounded(px(6.))
        .border_1()
        .border_color(if armed { accent } else { border })
        .bg(if armed { rgba_hex(pal.mode, 0x1E) } else { paint(pal.surface) })
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(if armed { accent } else { text })
        .cursor_pointer()
        .child(label.to_string())
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
}

fn small_btn(
    label: &str,
    primary: bool,
    danger: bool,
    enabled: bool,
    text: gpui::Hsla,
    border: gpui::Hsla,
    surface: u32,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(if primary { paint(0x139493) } else { paint(surface) })
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(if primary { paint(0xFFFFFF) } else if danger { text } else { text })
        .when(enabled, |this| this.cursor_pointer())
        .child(label.to_string())
        .when(enabled, |this| {
            this.on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
        })
}


fn field_box(input: &Entity<InputState>, pal: Pal) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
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
