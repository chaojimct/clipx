//! 新手引导窗口（GPUI）：首次安装 / 升级后分步介绍关键功能，并让用户当场选好关键配置。
//!
//! 常驻隐藏窗（对齐设置窗 / 密码库弹窗）：`OnboardingMsg` 驱动显隐与数据刷新；
//! 渲染时按 `crate::i18n::current()` 取文案——切语言后逻辑层会推一帧 `Patch`，整窗立即换语言。

use std::sync::{Arc, Mutex, mpsc};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gpui_popup::{card_bg, hwnd_raw, paint, rgba_hex, Pal};
use crate::i18n::{t, tf};
use crate::logic::AppEvt;
use crate::onboarding::{Mode, OnboardingMsg, OnboardingSnapshot, Step};

const W: f32 = 760.0;
const H: f32 = 580.0;

pub struct OnboardingWindow {
    snap: OnboardingSnapshot,
    visible: bool,
    dark: bool,
    glass: bool,
    drag_origin: Option<(i32, i32, i32, i32)>,
    evt_tx: mpsc::Sender<AppEvt>,
}

impl OnboardingWindow {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<OnboardingMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        {
            // 点窗口 × 等同「跳过」：记住本版本看过，不再每次启动都弹。
            let tx = evt_tx.clone();
            window.on_window_should_close(cx, move |_window, _cx| {
                let _ = tx.send(AppEvt::OnboardingAction("skip".into()));
                false
            });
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
                let _ = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |ui, cx| match msg {
                        OnboardingMsg::Open(snap, anchor) => {
                            let theme_changed =
                                ui.dark != snap.dark || ui.glass != snap.glass;
                            ui.snap = *snap;
                            ui.dark = ui.snap.dark;
                            ui.glass = ui.snap.glass;
                            ui.visible = true;
                            let _ = theme_changed;
                            crate::gpui_float::show_document(
                                raw,
                                W,
                                H,
                                ui.dark,
                                ui.glass,
                                window.scale_factor(),
                                anchor,
                            );
                            cx.notify();
                        }
                        OnboardingMsg::Patch(snap) => {
                            let theme_changed =
                                ui.dark != snap.dark || ui.glass != snap.glass;
                            if ui.snap != *snap {
                                ui.snap = *snap;
                                cx.notify();
                            }
                            if theme_changed {
                                ui.dark = ui.snap.dark;
                                ui.glass = ui.snap.glass;
                                if ui.visible {
                                    crate::gpui_float::show_document(
                                        raw,
                                        W,
                                        H,
                                        ui.dark,
                                        ui.glass,
                                        window.scale_factor(),
                                        None,
                                    );
                                }
                            }
                        }
                        OnboardingMsg::Hide => {
                            if ui.visible {
                                ui.visible = false;
                                crate::gpui_float::hide_document(raw);
                                cx.notify();
                            }
                        }
                    })
                });
            }
        })
        .detach();

        Self {
            snap: crate::onboarding::OnboardingSnapshot {
                mode: Mode::Manual,
                step: 0,
                version: crate::onboarding::APP_VERSION.to_string(),
                language: "system".into(),
                hotkey_text: String::new(),
                hotkey_preset: "",
                replace_win_v: false,
                paste_mode: "CtrlV".into(),
                paste_double_click: false,
                paste_simulate: true,
                paste_touch_top: false,
                theme: "System".into(),
                floating_ball: false,
                run_at_startup: false,
                check_updates: true,
                filejump_enabled: true,
                quickfind_enabled: true,
                preview_pane_enabled: false,
                space_preview_enabled: false,
                ocr_enabled: true,
                dark: true,
                glass: false,
            },
            visible: false,
            dark: true,
            glass: false,
            drag_origin: None,
            evt_tx,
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

    fn send(&self, evt: AppEvt) {
        let _ = self.evt_tx.send(evt);
    }

    fn pal(&self) -> Pal {
        Pal::new(self.dark, "Off", 0x139493, self.glass)
    }

    /// 当前步的正文（各步独立成块，便于整窗换语言）。
    fn render_step(&self, pal: Pal) -> Div {
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let muted = paint(pal.muted);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, 0x88);
        let step = self.snap.step_id();
        let snap = &self.snap;

        match step {
            Step::Welcome | Step::WhatsNew => {
                let first = step == Step::Welcome;
                let (title, desc) = if first {
                    (
                        t("欢迎使用 clipx").to_string(),
                        t("一个快、轻、悦目的原生剪贴板管理器。先选好界面语言，后面每一步都能随时在设置里改。").to_string(),
                    )
                } else {
                    (
                        tf("你已成功升级到 v{v}").replace("{v}", &snap.version),
                        t("本次更新带来输入增强五件套的逐项引导：如何触发、如何操作、如何快速试用，并可在引导内直接决定是否启用。").to_string(),
                    )
                };
                let mut col = div().flex().flex_col().gap(px(12.)).child(
                    div().flex().flex_col().gap(px(6.))
                        .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(text).child(title))
                        .child(div().text_size(px(13.)).text_color(secondary).child(desc)),
                );
                if !first {
                    let bullets = [
                        t("新增「输入增强」引导：文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR 逐项讲清"),
                        t("每项增强都能当场开关，选择即时生效并保存"),
                        t("界面语言：简体中文 / 繁體中文 / English，可随时切换（托盘右键 → 新手引导 可重看）"),
                    ];
                    let mut card = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .p(px(14.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(border)
                        .bg(paint(pal.surface))
                        .child(Self::eyebrow(t("版本亮点"), muted));
                    for b in bullets {
                        card = card.child(
                            div().flex().items_start().gap(px(8.))
                                .child(div().mt(px(4.)).w(px(5.)).h(px(5.)).rounded_full().bg(accent))
                                .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).text_color(text).child(b)),
                        );
                    }
                    col = col.child(card);
                    col = col.child(div().text_size(px(12.)).text_color(muted).child(t("可以继续选择你的常用配置，也可以直接跳过。")));
                } else {
                    let features = [
                        (t("呼出面板"), t("任意应用里按热键呼出面板，焦点不丢；直接打字即可用拼音/首字母模糊搜索。")),
                        (t("按住功能键 + 方向键"), t("呼出后继续按住功能键：↑↓ 上下选择、←→ 左右翻页，松开功能键直接粘贴。按键被面板吞掉，不会穿透给系统。")),
                        (t("批量队列"), t("Alt+/ 切换 FIFO / LIFO 队列，Ctrl+Enter 按顺序一次贴完全部。")),
                        (t("输入增强五件套"), t("文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR——下一步可以逐项了解、启用并试用。")),
                    ];
                    let mut card = div()
                        .w_full().flex().flex_col().gap(px(10.)).p(px(14.))
                        .rounded(px(10.)).border_1().border_color(border).bg(paint(pal.surface));
                    for (ft, fd) in features {
                        card = card.child(
                            div().flex().flex_col().gap(px(2.))
                                .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).text_color(text).child(ft))
                                .child(div().text_size(px(12.)).text_color(secondary).child(fd)),
                        );
                    }
                    col = col.child(card);
                }
                col.child(self.language_block(pal, text, secondary, accent, border))
            }
            Step::Hotkey => {
                let mut col = Self::head(
                    t("选择呼出快捷键"),
                    t("呼出剪贴板面板的全局热键。推荐 Alt+`，避开与系统 Win+V 的冲突。"),
                    text,
                    secondary,
                );
                let tx0 = self.evt_tx.clone();
                let tx1 = self.evt_tx.clone();
                let preset = snap.hotkey_preset;
                col = col
                    .child(
                        div().flex().flex_col().gap(px(8.))
                            .child(option_row(
                                t("Alt + `（推荐）"),
                                "Alt + `",
                                preset == "Alt",
                                accent, text, secondary, border, pal,
                                move |cx| {
                                    let _ = tx0.send(AppEvt::CfgChoice("hotkey".into(), "Alt".into()));
                                    cx.stop_propagation();
                                },
                            ))
                            .child(option_row(
                                t("Ctrl + `（默认）"),
                                "Ctrl + `",
                                preset == "Ctrl",
                                accent, text, secondary, border, pal,
                                move |cx| {
                                    let _ = tx1.send(AppEvt::CfgChoice("hotkey".into(), "Ctrl".into()));
                                    cx.stop_propagation();
                                },
                            )),
                    )
                    .child(self.toggle_row(
                        pal,
                        t("接管系统 Win+V"),
                        t("开启后按 Win+V 会直接打开 clipx，而不是 Windows 自带的剪贴板历史。"),
                        snap.replace_win_v,
                        "winv",
                    ))
                    .child(
                        div().flex().flex_col().gap(px(4.))
                            .child(div().text_size(px(12.)).text_color(accent).child(tf("当前生效：{hk}").replace("{hk}", &snap.hotkey_text)))
                            .child(div().text_size(px(11.5)).text_color(muted).child(t("之后可在 设置 → 剪贴板 → 呼出快捷键 录制任意组合键。"))),
                    );
                col
            }
            Step::Paste => {
                let mut col = Self::head(
                    t("选择粘贴方式"),
                    t("选中条目后 clipx 会把内容写回剪贴板并模拟按键粘贴到前台应用。"),
                    text,
                    secondary,
                );
                let tx0 = self.evt_tx.clone();
                let tx1 = self.evt_tx.clone();
                let mode = snap.paste_mode.as_str();
                let mut row = div().w_full().flex().items_center().gap(px(8.))
                    .child(Self::eyebrow(t("粘贴按键"), muted));
                row = row
                    .child(chip(
                        "Ctrl+V",
                        mode == "CtrlV",
                        accent, text, border, pal,
                        move |cx| {
                            let _ = tx0.send(AppEvt::CfgChoice("paste".into(), "CtrlV".into()));
                            cx.stop_propagation();
                        },
                    ))
                    .child(chip(
                        "Shift+Insert",
                        mode == "ShiftInsert",
                        accent, text, border, pal,
                        move |cx| {
                            let _ = tx1.send(AppEvt::CfgChoice("paste".into(), "ShiftInsert".into()));
                            cx.stop_propagation();
                        },
                    ));
                col = col
                    .child(row)
                    .child(self.toggle_row(
                        pal,
                        t("双击才粘贴"),
                        t("开 = 单击只选中，双击才粘贴并关窗"),
                        snap.paste_double_click,
                        "dblclick",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("模拟粘贴"),
                        t("写回剪贴板后自动发送粘贴键；关则只复制不粘贴"),
                        snap.paste_simulate,
                        "simulate",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("粘贴后置顶"),
                        t("贴过的条目回到列表最上方"),
                        snap.paste_touch_top,
                        "touch",
                    ));
                col
            }
            Step::Features => {
                let mut col = Self::head(
                    t("认识几个核心功能"),
                    t("这些是日常最常用的能力，记住快捷键就够用了。"),
                    text,
                    secondary,
                );
                let cards: [(&str, &str, &str, Option<&str>); 5] = [
                    (
                        "◉",
                        t("呼出面板"),
                        t("任意应用里按热键呼出面板，焦点不丢；直接打字即可用拼音/首字母模糊搜索。"),
                        Some(t("↑↓ 选择 · Enter 粘贴 · Tab 预览 · Esc 关闭")),
                    ),
                    (
                        "↕",
                        t("按住功能键 + 方向键"),
                        t("呼出后继续按住功能键：↑↓ 上下选择、←→ 左右翻页，松开功能键直接粘贴。按键被面板吞掉，不会穿透给系统。"),
                        Some("Alt + ` + ↑ ↓ ← →"),
                    ),
                    (
                        "≣",
                        t("批量队列"),
                        t("Alt+/ 切换 FIFO / LIFO 队列，Ctrl+Enter 按顺序一次贴完全部。"),
                        Some("Alt + /  ·  Ctrl + Enter"),
                    ),
                    (
                        "▤",
                        t("预览与资源管理器"),
                        t("Word / Excel / PPT / Markdown / PDF 与图片原生预览、OCR 可搜；资源管理器里按空格快速预览。"),
                        Some("Space"),
                    ),
                    (
                        "◈",
                        t("文件跳转与悬浮球"),
                        t("文件对话框里按 Ctrl+G 直达收藏/常用目录；开启悬浮球后桌面常驻队列环，点一下即可呼出。"),
                        Some("Ctrl + G"),
                    ),
                ];
                let mut list = div().flex().flex_col().gap(px(8.));
                for (glyph, title, desc, keys) in cards {
                    let mut card = div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap(px(12.))
                        .p(px(12.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(border)
                        .bg(paint(pal.surface))
                        .child(
                            div()
                                .w(px(30.))
                                .h(px(30.))
                                .flex_shrink_0()
                                .rounded(px(8.))
                                .bg(rgba_hex(pal.mode, 0x1E))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(15.))
                                .text_color(accent)
                                .child(glyph.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).text_color(text).child(title.to_string()))
                                .child(div().text_size(px(12.)).text_color(secondary).child(desc.to_string())),
                        );
                    if let Some(k) = keys {
                        card = card.child(
                            div()
                                .flex_shrink_0()
                                .h(px(24.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .text_size(px(11.))
                                .text_color(accent)
                                .child(k.to_string()),
                        );
                    }
                    list = list.child(card);
                }
                col = col.child(list);
                col
            }
            Step::Enhancers => {
                let mut col = Self::head(
                    t("输入增强五件套"),
                    t("clipx 除了剪贴板，还内置五项系统级增强。下面逐项说明如何触发、如何操作、如何快速试用——需要哪项就打开哪项，开关立即生效。"),
                    text,
                    secondary,
                );
                let win_only = t("仅 Windows");
                let cards = [
                    EnhCard {
                        glyph: "跳",
                        title: t("文件夹快速跳转"),
                        platform: "Windows / macOS",
                        desc: t("在「打开 / 保存」对话框里，一键直达收藏或最近的文件夹。"),
                        trigger: t("在任意打开 / 保存对话框里按 Ctrl+G"),
                        how: t("输入关键字筛选 → ↑↓ 选择 → Enter 立即跳转"),
                        trial: t("打开记事本「另存为」，按 Ctrl+G 输入「桌面」回车"),
                        note: None,
                        on: snap.filejump_enabled,
                        key: "fj",
                    },
                    EnhCard {
                        glyph: "搜",
                        title: t("文件快搜"),
                        platform: "Windows / macOS",
                        desc: t("在资源管理器里直接打字：当前文件夹优先，再搜全盘。"),
                        trigger: t("打开资源管理器窗口，直接敲中英文、拼音或首字母"),
                        how: t("↑↓ 选择 · ←→ 翻页 · Ctrl+N 快选 · Enter 定位 · Esc 关闭"),
                        trial: t("随便打开一个文件夹，打两个字，按 Enter 定位文件"),
                        note: None,
                        on: snap.quickfind_enabled,
                        key: "qf",
                    },
                    EnhCard {
                        glyph: "窗",
                        title: t("预览窗格替代"),
                        platform: win_only,
                        desc: t("用 clipx 原生渲染接管资源管理器右侧预览窗格，选中即预览。"),
                        trigger: t("开启后，在资源管理器里单击选中任意支持的文件"),
                        how: t("右侧窗格即时显示图片、PDF、Office、Markdown 与代码；拖动窗口实时跟随"),
                        trial: t("开启后打开一个装有文档或图片的文件夹，点选文件看右侧窗格"),
                        note: Some(t("开启会写入当前用户的预览处理器注册（自动备份原处理器，可随时关闭恢复）。")),
                        on: snap.preview_pane_enabled,
                        key: "shellprev",
                    },
                    EnhCard {
                        glyph: "空",
                        title: t("空格预览"),
                        platform: win_only,
                        desc: t("Quick Look 式浮窗：资源管理器里选中文件按空格，原地看内容。"),
                        trigger: t("在资源管理器选中文件后按 空格"),
                        how: t("再按 空格 或 Esc 关闭；点击别处、进入编辑框自动收起"),
                        trial: t("开启后选中一张图片或一个文档，按一下空格键"),
                        note: None,
                        on: snap.space_preview_enabled,
                        key: "spaceprev",
                    },
                    EnhCard {
                        glyph: "字",
                        title: t("OCR 图片文字识别"),
                        platform: "Windows / macOS",
                        desc: t("本地识别截图与图片中的文字：可搜索、可选词复制，不联网。"),
                        trigger: t("复制截图或图片（文件条目里的图片也会自动识别）"),
                        how: t("在面板直接搜索图中文字；预览里单击选词、框选多行按阅读顺序复制"),
                        trial: t("截一张带字的图，呼出面板搜图里的词，或在预览里选词"),
                        note: None,
                        on: snap.ocr_enabled,
                        key: "ocr",
                    },
                ];
                let mut list = div().flex().flex_col().gap(px(8.));
                for c in cards {
                    list = list.child(self.enh_card(pal, c));
                }
                col = col.child(list).child(
                    div()
                        .text_size(px(11.5))
                        .text_color(muted)
                        .child(t("所有开关都会即时保存，之后可在 设置 → 插件 中随时调整或查看详细选项。")),
                );
                col
            }
            Step::Appearance => {
                let mut col = Self::head(
                    t("外观与启动"),
                    t("选一个顺眼的外观，并决定 clipx 如何随系统启动。"),
                    text,
                    secondary,
                );
                let mut row = div().w_full().flex().items_center().gap(px(8.))
                    .child(Self::eyebrow(t("外观主题"), muted));
                let theme = snap.theme.as_str();
                for (val, label) in [("System", t("跟随系统")), ("Dark", t("暗色")), ("Light", t("亮色"))] {
                    let tx = self.evt_tx.clone();
                    let v = val.to_string();
                    row = row.child(chip(label, theme == val, accent, text, border, pal, move |cx| {
                        let _ = tx.send(AppEvt::CfgChoice("theme".into(), v.clone()));
                        cx.stop_propagation();
                    }));
                }
                col = col
                    .child(row)
                    .child(self.toggle_row(
                        pal,
                        t("显示悬浮球"),
                        t("桌面常驻队列环，可拖动，点一下呼出剪贴板"),
                        snap.floating_ball,
                        "floatball",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("开机自启动"),
                        t("登录系统后自动启动 clipx"),
                        snap.run_at_startup,
                        "startup",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("启动时自动检查更新"),
                        t("发现新版本会提示你，点一下即可下载安装"),
                        snap.check_updates,
                        "updates",
                    ));
                col
            }
            Step::Done => {
                let paste = if snap.paste_mode == "ShiftInsert" {
                    "Shift+Insert"
                } else {
                    "Ctrl+V"
                };
                let theme = match snap.theme.as_str() {
                    "Dark" => t("暗色"),
                    "Light" => t("亮色"),
                    _ => t("跟随系统"),
                };
                let lines: Vec<(String, String)> = vec![
                    (t("呼出键：{hk}").replace("{hk}", &snap.hotkey_text), snap.hotkey_text.clone()),
                    (
                        t("粘贴方式：{paste}").replace("{paste}", paste),
                        paste.to_string(),
                    ),
                    (t("外观：{theme}").replace("{theme}", theme), theme.to_string()),
                    (
                        t("悬浮球：{ball}").replace("{ball}", t(if snap.floating_ball { "已开启" } else { "已关闭" })),
                        String::new(),
                    ),
                    (
                        tf("输入增强：{n} / {total} 项已启用")
                            .replace("{n}", &snap.enhancers_enabled().to_string())
                            .replace("{total}", &crate::onboarding::ENHANCER_TOTAL.to_string()),
                        String::new(),
                    ),
                ];
                let mut card = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(16.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border)
                    .bg(paint(pal.surface));
                for (line, _) in lines {
                    card = card.child(
                        div().flex().items_center().gap(px(8.))
                            .child(div().w(px(6.)).h(px(6.)).flex_shrink_0().rounded_full().bg(accent))
                            .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).text_color(text).child(line)),
                    );
                }
                Self::head(
                    t("一切就绪"),
                    &tf("随时按 {hk} 呼出剪贴板。所有设置都可以在设置窗口里调整，也会即时保存。")
                        .replace("{hk}", &snap.hotkey_text),
                    text,
                    secondary,
                )
                .child(card)
                .child(div().text_size(px(11.5)).text_color(muted).child(t("以后可在 托盘右键 → 新手引导 重新打开本页")))
            }
        }
    }

    fn head(title: &str, desc: &str, text: gpui::Hsla, secondary: gpui::Hsla) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(text).child(title.to_string()))
            .child(div().text_size(px(13.)).text_color(secondary).child(desc.to_string()))
    }

    fn eyebrow(label: &str, color: gpui::Hsla) -> Div {
        div().text_size(px(11.)).text_color(color).child(label.to_string())
    }

    /// 语言选择块（欢迎页 / 升级页共用；点了立即整窗换语言）。
    fn language_block(
        &self,
        pal: Pal,
        text: gpui::Hsla,
        _secondary: gpui::Hsla,
        accent: gpui::Hsla,
        border: gpui::Hsla,
    ) -> Div {
        let cur = crate::i18n::resolve(&self.snap.language);
        let row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.))
            .pt(px(6.))
            .child(Self::eyebrow(t("界面语言"), paint(pal.muted)));
        let opts: [(crate::i18n::Lang, &str, &str); 3] = [
            (crate::i18n::Lang::ZhCn, "zh-CN", "简体中文"),
            (crate::i18n::Lang::ZhTw, "zh-TW", "繁體中文"),
            (crate::i18n::Lang::En, "en-US", "English"),
        ];
        let mut row = row;
        for (lang, val, label) in opts {
            let tx = self.evt_tx.clone();
            let v = val.to_string();
            row = row.child(chip(label, cur == lang, accent, text, border, pal, move |cx| {
                let _ = tx.send(AppEvt::CfgChoice("language".into(), v.clone()));
                cx.stop_propagation();
            }));
        }
        row
    }

    fn toggle_row(
        &self,
        pal: Pal,
        label: &'static str,
        desc: &'static str,
        on: bool,
        key: &'static str,
    ) -> Div {
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let border = rgba_hex(pal.border, 0x88);
        let accent = paint(pal.mode);
        let tx = self.evt_tx.clone();
        let k = key.to_string();
        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(14.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(border)
            .bg(paint(pal.surface))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).text_color(text).child(label.to_string()))
                    .child(div().text_size(px(11.5)).text_color(secondary).child(desc.to_string())),
            )
            .child(
                div()
                    .id(key)
                    .w(px(38.))
                    .h(px(22.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(if on { accent } else { rgba_hex(pal.border, 0xCC) })
                    .flex()
                    .items_center()
                    .when(on, |this| this.justify_end())
                    .when(!on, |this| this.justify_start())
                    .child(
                        div()
                            .mx(px(3.))
                            .w(px(16.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(paint(0xFFFFFF)),
                    )
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::CfgBool(k.clone()));
                        cx.stop_propagation();
                    }),
            )
    }

    /// 「输入增强五件套」卡片：左侧字形 + 中间「是什么 / 如何触发 / 如何操作 / 快速试用」+ 右侧启用开关。
    /// 开关复用 `AppEvt::CfgBool`（键与设置页同源：fj / qf / shellprev / spaceprev / ocr），
    /// 逻辑层落盘并 `apply_live_settings` 即时扇出，成功后自动回推快照刷新本窗。
    fn enh_card(&self, pal: Pal, c: EnhCard) -> Div {
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let muted = paint(pal.muted);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, 0x88);
        let tx = self.evt_tx.clone();
        let k = c.key.to_string();
        let on = c.on;
        let on_color = if on { accent } else { secondary };
        let switch_col = div()
            .id(c.key)
            .flex_shrink_0()
            .w(px(52.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(5.))
            .pt(px(2.))
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(on_color)
                    .child(if on { t("已启用") } else { t("未启用") }),
            )
            .child(
                div()
                    .w(px(38.))
                    .h(px(22.))
                    .rounded_full()
                    .bg(if on { accent } else { rgba_hex(pal.border, 0xCC) })
                    .flex()
                    .items_center()
                    .when(on, |this| this.justify_end())
                    .when(!on, |this| this.justify_start())
                    .child(div().mx(px(3.)).w(px(16.)).h(px(16.)).rounded_full().bg(paint(0xFFFFFF))),
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = tx.send(AppEvt::CfgBool(k.clone()));
                cx.stop_propagation();
            });

        div()
            .w_full()
            .flex()
            .items_start()
            .gap(px(12.))
            .p(px(11.))
            .rounded(px(10.))
            .border_1()
            .border_color(if on { rgba_hex(pal.mode, 0x66) } else { border })
            .bg(paint(pal.surface))
            .child(
                div()
                    .w(px(30.))
                    .h(px(30.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .bg(rgba_hex(pal.mode, if on { 0x26 } else { 0x14 }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(on_color)
                    .child(c.glyph.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(text)
                                    .child(c.title.to_string()),
                            )
                            .child(
                                div()
                                    .h(px(17.))
                                    .px(px(6.))
                                    .rounded(px(4.))
                                    .bg(rgba_hex(pal.border, 0x44))
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.))
                                    .text_color(muted)
                                    .child(c.platform.to_string()),
                            ),
                    )
                    .child(div().text_size(px(12.)).text_color(secondary).child(c.desc.to_string()))
                    .child(Self::enh_line(t("如何触发"), c.trigger, accent, text))
                    .child(Self::enh_line(t("如何操作"), c.how, accent, text))
                    .child(Self::enh_line(t("快速试用"), c.trial, accent, text))
                    .when_some(c.note, |this, note| {
                        this.child(div().text_size(px(10.5)).text_color(muted).child(note.to_string()))
                    }),
            )
            .child(switch_col)
    }

    /// 增强卡片里的一行说明：短标签（彩色）+ 正文。
    fn enh_line(label: &'static str, body: &'static str, label_color: gpui::Hsla, text: gpui::Hsla) -> Div {
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(50.))
                    .text_size(px(10.5))
                    .text_color(label_color)
                    .child(label.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(11.5))
                    .text_color(text)
                    .child(body.to_string()),
            )
    }
}

/// 「输入增强五件套」引导卡片的数据（文案已按当前语言取好）。
struct EnhCard {
    glyph: &'static str,
    title: &'static str,
    platform: &'static str,
    desc: &'static str,
    trigger: &'static str,
    how: &'static str,
    trial: &'static str,
    note: Option<&'static str>,
    on: bool,
    key: &'static str,
}

impl Render for OnboardingWindow {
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

        let snap = &self.snap;
        let title = match snap.mode {
            Mode::FirstRun | Mode::Manual => t("Clipx 引导").to_string(),
            Mode::Upgrade => format!("Clipx · v{}", snap.version),
        };
        let total = snap.total();
        let step = snap.step_clamped();
        let last = snap.is_last();
        let can_back = snap.can_back();
        let progress = snap.progress();

        // ---- 顶部标题栏（可拖动）----
        let tx_skip = self.evt_tx.clone();
        let tx_close = self.evt_tx.clone();
        let header = div()
            .h(px(if cfg!(target_os = "macos") { 30. } else { 44. }))
            .px(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(rgba_hex(pal.separator, 0xA0))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(text)
                    .child(title),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("onb-skip")
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(secondary)
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba_hex(pal.mode, 0x18)).text_color(text))
                    .child(t("跳过引导"))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx_skip.send(AppEvt::OnboardingAction("skip".into()));
                        cx.stop_propagation();
                    }),
            )
            .when(!cfg!(target_os = "macos"), |this| {
                this.child(
                    div()
                        .id("onb-close")
                        .w(px(26.))
                        .h(px(26.))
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
                            let _ = tx_close.send(AppEvt::OnboardingAction("skip".into()));
                            cx.stop_propagation();
                        }),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| this.begin_drag(window)),
            );

        // ---- 进度条 ----
        let bar_w = (W * progress.clamp(0.0, 1.0)).max(4.0);
        let progress_bar = div()
            .w_full()
            .h(px(3.))
            .flex_shrink_0()
            .bg(rgba_hex(pal.border, 0x66))
            .child(div().w(px(bar_w)).h_full().bg(accent));

        // ---- 正文（超出可滚）----
        let body = div()
            .id("onb-body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(22.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(self.render_step(pal)),
            );

        // ---- 底部按钮排 ----
        let tx_back = self.evt_tx.clone();
        let tx_next = self.evt_tx.clone();
        let mut buttons = div().flex().items_center().gap(px(8.));
        if snap.step_id() == Step::Done {
            let tx_set = self.evt_tx.clone();
            buttons = buttons.child(small_btn(
                t("打开设置"),
                false,
                true,
                text,
                border,
                pal.surface,
                move |cx| {
                    let _ = tx_set.send(AppEvt::OnboardingAction("settings".into()));
                    cx.stop_propagation();
                },
            ));
        } else if can_back {
            // 占位保持「上一步」位置（最后一步不显示上一步，由「打开设置」替位）。
            buttons = buttons.child(small_btn(
                t("上一步"),
                false,
                true,
                text,
                border,
                pal.surface,
                move |cx| {
                    let _ = tx_back.send(AppEvt::OnboardingAction("back".into()));
                    cx.stop_propagation();
                },
            ));
        }
        let next_label = if last { t("开始使用") } else { t("下一步") };
        buttons = buttons.child(primary_btn(next_label, move |cx| {
            let _ = tx_next.send(AppEvt::OnboardingAction("next".into()));
            cx.stop_propagation();
        }));

        let footer = div()
            .h(px(58.))
            .flex_shrink_0()
            .px(px(22.))
            .flex()
            .items_center()
            .border_t_1()
            .border_color(rgba_hex(pal.separator, 0xA0))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(tf("第 {} / {} 步").replacen("{}", &(step + 1).to_string(), 1).replacen("{}", &total.to_string(), 1)),
            )
            .child(div().flex_1())
            .when(snap.step_id() != Step::Done && can_back, |this| {
                // 「上一步」与「下一步」都在这里追加（上一步在上面的 buttons 里已放好）。
                this
            })
            .child(buttons);

        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(page)
            .overflow_hidden()
            .child(header)
            .child(progress_bar)
            .child(body)
            .child(footer)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                // Esc = 跳过；Enter = 下一步 / 开始使用（按钮点击之外顺手支持键盘）。
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.send(AppEvt::OnboardingAction("skip".into()));
                        cx.stop_propagation();
                    }
                    "enter" => {
                        let act = if this.snap.is_last() { "done" } else { "next" };
                        this.send(AppEvt::OnboardingAction(act.into()));
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .on_mouse_move(cx.listener(|this, _event: &MouseMoveEvent, window, _| this.drag_move(window)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag_origin = None))
    }
}

fn chip(
    label: &str,
    selected: bool,
    accent: gpui::Hsla,
    text: gpui::Hsla,
    border: gpui::Hsla,
    pal: Pal,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .h(px(30.))
        .px(px(14.))
        .rounded(px(8.))
        .border_1()
        .border_color(if selected { accent } else { border })
        .bg(if selected { rgba_hex(pal.mode, 0x24) } else { paint(pal.surface) })
        .flex()
        .items_center()
        .text_size(px(12.5))
        .text_color(if selected { accent } else { text })
        .cursor_pointer()
        .child(label.to_string())
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
}

/// 大号选项卡（热键预设）：主标题 + 右侧热键帽 + 选中态描边。
fn option_row(
    label: &str,
    keycap: &str,
    selected: bool,
    accent: gpui::Hsla,
    text: gpui::Hsla,
    secondary: gpui::Hsla,
    border: gpui::Hsla,
    pal: Pal,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .py(px(11.))
        .rounded(px(10.))
        .border_1()
        .border_color(if selected { accent } else { border })
        .bg(if selected { rgba_hex(pal.mode, 0x1E) } else { paint(pal.surface) })
        .cursor_pointer()
        .child(
            div()
                .w(px(16.))
                .h(px(16.))
                .rounded_full()
                .border_1()
                .border_color(if selected { accent } else { border })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |this| this.child(div().w(px(8.)).h(px(8.)).rounded_full().bg(accent))),
        )
        .child(div().flex_1().text_size(px(13.)).text_color(if selected { accent } else { text }).child(label.to_string()))
        .child(
            div()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(border)
                .flex()
                .items_center()
                .text_size(px(11.5))
                .text_color(secondary)
                .child(keycap.to_string()),
        )
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
}

fn small_btn(
    label: &str,
    primary: bool,
    enabled: bool,
    text: gpui::Hsla,
    border: gpui::Hsla,
    surface: u32,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .h(px(32.))
        .px(px(16.))
        .rounded(px(8.))
        .border_1()
        .border_color(if primary { paint(0x139493) } else { border })
        .bg(if primary { paint(0x139493) } else { paint(surface) })
        .flex()
        .items_center()
        .text_size(px(13.))
        .text_color(if primary { paint(0xFFFFFF) } else { text })
        .when(enabled, |this| this.cursor_pointer())
        .child(label.to_string())
        .when(enabled, |this| {
            this.on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
        })
}

fn primary_btn(label: &str, on_click: impl Fn(&mut gpui::App) + 'static) -> Div {
    div()
        .h(px(32.))
        .px(px(18.))
        .rounded(px(8.))
        .bg(paint(0x139493))
        .flex()
        .items_center()
        .text_size(px(13.))
        .text_color(paint(0xFFFFFF))
        .cursor_pointer()
        .child(label.to_string())
        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx))
}