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
    /// mac：根节点焦点，保证 Esc / Enter 能送到本窗。
    #[cfg(target_os = "macos")]
    focus: FocusHandle,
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
                // mac：窗口操作挪到 update_window 之外，避免 AppKit 回调重入 GPUI。
                #[cfg(target_os = "macos")]
                let mut mac_op: Option<Option<Option<(i32, i32)>>> = None;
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
                            #[cfg(target_os = "macos")]
                            {
                                mac_op = Some(Some(anchor));
                                window.focus(&ui.focus, cx);
                            }
                            #[cfg(not(target_os = "macos"))]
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
                                // mac 主题由渲染本身切换，重新 show_document 会把窗口拉回屏幕中央。
                                if ui.visible && !cfg!(target_os = "macos") {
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
                                #[cfg(target_os = "macos")]
                                {
                                    mac_op = Some(None);
                                }
                                #[cfg(not(target_os = "macos"))]
                                crate::gpui_float::hide_document(raw);
                                cx.notify();
                            }
                        }
                    })
                });
                #[cfg(target_os = "macos")]
                match mac_op {
                    Some(Some(anchor)) => crate::mac_win::show_document(raw, W, H, anchor),
                    Some(None) => crate::gpui_float::hide_document(raw),
                    None => {}
                }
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
                ball_size: "Medium".into(),
                ball_preview: true,
                batch_mode: "Off".into(),
                queue_trial: String::new(),
                batch_queue_len: 0,
                batch_auto_off: true,
                batch_merge: false,
                queue_hud: true,
                run_at_startup: false,
                check_updates: true,
                filejump_enabled: true,
                quickfind_enabled: true,
                preview_pane_enabled: false,
                space_preview_enabled: false,
                ocr_enabled: true,
                inline_enabled: false,
                vault_enabled: false,
                mcp_enabled: false,
                dark: true,
                glass: false,
            },
            visible: false,
            dark: true,
            glass: false,
            drag_origin: None,
            evt_tx,
            #[cfg(target_os = "macos")]
            focus: cx.focus_handle(),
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

    fn mac_focus(&self) -> Option<FocusHandle> {
        #[cfg(target_os = "macos")]
        return Some(self.focus.clone());
        #[cfg(not(target_os = "macos"))]
        None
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
                        t("本次更新带来面向 Agent 的只读 MCP 服务：把本机剪贴板历史开放给 Claude Desktop / Cursor / VS Code / Windsurf / Claude Code，并补齐设置入口、状态展示与一键接入。下面先带你快速配置，再逐项过一遍。").to_string(),
                    )
                };
                let mut col = div().flex().flex_col().gap(px(12.)).child(
                    div().flex().flex_col().gap(px(6.))
                        .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(text).child(title))
                        .child(div().text_size(px(13.)).text_color(secondary).child(desc)),
                );
                if !first {
                    let bullets = [
                        t("MCP 服务：设置 → MCP 服务 或托盘菜单直达；默认关闭，开启后仅监听 127.0.0.1 并需 Bearer 令牌，支持 Streamable HTTP 与 --mcp-stdio"),
                        t("5 个只读工具：list_recent_clipboard / search_clipboard（全文与 OCR 深度搜索）/ get_clipboard_item / get_clipboard_stats / list_clipboard_sources；不写剪贴板与数据库"),
                        t("Agent 一键添加：Claude Desktop / Cursor / VS Code / Windsurf / Claude Code 一键写入或合并配置（保留其他 MCP 服务），未安装或配置异常时只复制片段不改原文件"),
                        t("状态与安全：服务状态、端点、请求 / 工具调用 / 会话统计、重启服务与工具清单一屏展示；令牌本机保存不在界面明文展示，复制配置不进入剪贴板历史"),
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
                        (t("全局悬浮球"), t("桌面常驻的队列环：单击呼出剪贴板、双击直接粘贴、右键切换队列模式与预览，不占任务栏也不抢焦点。")),
                        (t("FIFO / LIFO 批量队列"), t("Alt+/ 循环切换普通 → LIFO → FIFO；Alt+点击 入队，Enter 贴下一条，Ctrl+Enter 一次贴完全部。")),
                        (t("呼出面板"), t("任意应用里按热键呼出面板，焦点不丢；直接打字即可用拼音/首字母模糊搜索。")),
                        (t("按住功能键 + 方向键"), t("呼出后继续按住功能键：↑↓ 上下选择、←→ 左右翻页，松开功能键直接粘贴；连点呼出键也能循环选下一条。↑↓←→ 由面板接管，不会漏给系统（Alt+Tab、Win+其他 等系统组合仍照常生效）。")),
                        (t("输入增强五件套"), t("文件夹快速跳转、文件快搜、预览窗格替代、空格预览与 OCR——后面可以逐项了解、启用并试用。")),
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
            Step::FloatingBall => {
                let mut col = Self::head(
                    t("全局悬浮球"),
                    t("桌面常驻的队列环：不占任务栏、不抢焦点，随时掌握剪贴板状态，点一下就能呼出面板。"),
                    text,
                    secondary,
                );
                let mut size_row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(Self::eyebrow(t("悬浮球尺寸"), muted));
                for (val, label) in [("Small", t("小")), ("Medium", t("标准")), ("Large", t("大"))] {
                    let tx = self.evt_tx.clone();
                    let v = val.to_string();
                    let selected = snap.ball_size == val;
                    size_row = size_row.child(chip(label, selected, accent, text, border, pal, move |cx| {
                        let _ = tx.send(AppEvt::CfgChoice("ballsize".into(), v.clone()));
                        cx.stop_propagation();
                    }));
                }
                col = col
                    .child(self.toggle_row(
                        pal,
                        t("显示悬浮球"),
                        t("桌面常驻队列环，可拖到任意位置；单击呼出剪贴板，双击直接粘贴"),
                        snap.floating_ball,
                        "floatball",
                    ))
                    .child(size_row)
                    .child(self.toggle_row(
                        pal,
                        t("环心显示内容预览"),
                        t("开 = 环心展示图片缩略图、文本摘要、域名或色块；关 = 只显示类型字形"),
                        snap.ball_preview,
                        "ballpreview",
                    ))
                    .child(self.guide_card(
                        pal,
                        t("悬浮球怎么用"),
                        t("开启后常驻桌面右下角，可拖到任意顺手的位置；托盘右键菜单也能随时显示或隐藏。"),
                        t("环外进度弧与右下角数字徽标实时显示队列剩余条数与下一条"),
                        t("单击呼出剪贴板 · 双击直接粘贴队首 · 右键打开菜单（普通 / FIFO / LIFO、内容预览、打开或关闭面板、设置…）"),
                        t("打开「显示悬浮球」，把球拖到屏幕右侧，单击呼出面板，再按 Esc 关闭"),
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(t("悬浮球不抢焦点、不挡键盘；面板打开后方向键、数字键等由 clipx 接管，Alt+Tab、Win+其他 等系统组合仍照常生效。")),
                    );
                col
            }
            Step::Queue => {
                let mut col = Self::head(
                    t("批量队列：FIFO / LIFO 两种特殊模式"),
                    t("平时保持普通模式即可，无需任何设置；需要一次按顺序连贴多条时，再临时切到 FIFO 或 LIFO，贴完自动回到普通模式。"),
                    text,
                    secondary,
                );
                // 「默认就是普通模式」安心条：不逼用户做选择，只说明这两种模式是可选增强。
                // 注意保持单行 row（标题 + 说明 + 可选状态），不要在这里嵌套 w_full 子列，
                // 否则父级 flex 列会按内容撑宽导致整页横向溢出（英文文案已缩短到一行内）。
                col = col.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(rgba_hex(pal.border, 0x66))
                        .bg(rgba_hex(pal.mode, 0x10))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(accent)
                                .child(t("默认：普通模式")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.5))
                                .text_color(secondary)
                                .child(t("选一条贴一条，不影响日常使用；下面两种是给「一次要贴好几条」准备的可选模式")),
                        )
                        .when(
                            snap.batch_mode != "Off" && snap.queue_trial.is_empty(),
                            |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.5))
                                        .text_color(accent)
                                        .child(
                                            tf("当前已开启：{m}").replace(
                                                "{m}",
                                                if snap.batch_mode == "Fifo" { "FIFO" } else { "LIFO" },
                                            ),
                                        ),
                                )
                            },
                        ),
                );
                let trial = snap.queue_trial.as_str();
                let fifo_trying = trial == "Fifo";
                let lifo_trying = trial == "Lifo";
                let tx_fifo = self.evt_tx.clone();
                let tx_lifo = self.evt_tx.clone();
                col = col.child(
                    div()
                        .w_full()
                        .flex()
                        .items_stretch()
                        .gap(px(10.))
                        .child(queue_mode_intro(
                            t("FIFO · 先进先出"),
                            "FIFO",
                            t("最早加入的最先贴：按加入顺序挨个贴完，适合整理好的一组内容。"),
                            t("例：依次复制「姓名 / 电话 / 地址」，再按顺序连贴三次。"),
                            fifo_trying,
                            accent,
                            text,
                            secondary,
                            border,
                            pal,
                            move |cx| {
                                let _ = tx_fifo.send(if fifo_trying {
                                    AppEvt::OnbQueueStop
                                } else {
                                    AppEvt::OnbQueueTry("Fifo".into())
                                });
                                cx.stop_propagation();
                            },
                        ))
                        .child(queue_mode_intro(
                            t("LIFO · 后进先出"),
                            "LIFO",
                            t("最后加入的最先贴：连续复制几条后，从最近的一条开始往前贴。"),
                            t("例：临时复制了几条地址，从最新那条开始往回贴。"),
                            lifo_trying,
                            accent,
                            text,
                            secondary,
                            border,
                            pal,
                            move |cx| {
                                let _ = tx_lifo.send(if lifo_trying {
                                    AppEvt::OnbQueueStop
                                } else {
                                    AppEvt::OnbQueueTry("Lifo".into())
                                });
                                cx.stop_propagation();
                            },
                        )),
                );
                if !trial.is_empty() {
                    let mode_label = if trial == "Fifo" { "FIFO" } else { "LIFO" };
                    let rest = snap.batch_queue_len;
                    let msg = if rest > 0 {
                        tf("试用中：{m} 已开启并放入 {n} 条示例。按 Enter 逐条贴、Ctrl+Enter 一次贴完；点「结束试用」回到普通模式。")
                            .replace("{m}", mode_label)
                            .replace("{n}", &rest.to_string())
                    } else {
                        tf("试用中：{m} 已开启（剪贴板暂无记录，无示例）。复制几条后 Alt+点击 入队试试，或点「结束试用」返回普通模式。")
                            .replace("{m}", mode_label)
                    };
                    let tx_stop = self.evt_tx.clone();
                    col = col.child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(px(9.))
                            .border_1()
                            .border_color(accent)
                            .bg(rgba_hex(pal.mode, 0x1E))
                            .child(div().flex_1().text_size(px(11.5)).text_color(text).child(msg))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(accent)
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .text_color(accent)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba_hex(pal.mode, 0x20)))
                                    .child(t("结束试用"))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let _ = tx_stop.send(AppEvt::OnbQueueStop);
                                        cx.stop_propagation();
                                    }),
                            ),
                    );
                }
                col = col
                    .child(self.guide_card(
                        pal,
                        t("队列怎么用"),
                        t("正常使用完全不用管它；想一次连续贴多条时再切过来：Alt+点击条目即可入队或出队，FIFO 取最早加入的一条，LIFO 取最新加入的一条，队首变化时自动预写回剪贴板。"),
                        t("Alt+/ 循环切换 普通 → LIFO → FIFO，或在面板顶栏点模式标签；右键悬浮球也能切模式；双击条目始终直接粘贴、不入队"),
                        t("Enter 粘贴下一条并出队 · Ctrl+Enter（或 Ctrl+Shift+V）按顺序一次贴完全部 · 贴完（开启自动回普通时）自动回到普通模式"),
                        t("点上面任一模式的「试用一下」：自动切到该模式并放入 3 条示例，到任意窗口连续按 Enter 体验；点「结束试用」或离开本步即恢复普通模式"),
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("贴完自动回普通模式"),
                        t("开 = 队列清空后自动回到普通模式；关 = 保持当前队列模式"),
                        snap.batch_auto_off,
                        "autooff",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("文本批量合并粘贴"),
                        t("开 = 相邻纯文本合并成一段再贴；关 = 逐条粘贴"),
                        snap.batch_merge,
                        "merge",
                    ))
                    .child(self.toggle_row(
                        pal,
                        t("队列状态浮窗"),
                        t("FIFO / LIFO 时在插入点旁显示剩余条数与下一条"),
                        snap.queue_hud,
                        "qhud",
                    ));
                col
            }
            Step::Hotkey => {
                let mut col = Self::head(
                    t("选择呼出快捷键"),
                    t("呼出面板的全局热键。出厂默认 Ctrl+`；它在 VS Code、终端、JetBrains 里常被占作「切换面板」，撞车就换成 Alt+`。"),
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
                                t("Alt + `（少冲突）"),
                                if cfg!(target_os = "macos") { "⌥ + `" } else { "Alt + `" },
                                preset == "Alt",
                                accent, text, secondary, border, pal,
                                move |cx| {
                                    let _ = tx0.send(AppEvt::CfgChoice("hotkey".into(), "Alt".into()));
                                    cx.stop_propagation();
                                },
                            ))
                            .child(option_row(
                                t("Ctrl + `（出厂默认）"),
                                if cfg!(target_os = "macos") { "⌃ + `" } else { "Ctrl + `" },
                                preset == "Ctrl",
                                accent, text, secondary, border, pal,
                                move |cx| {
                                    let _ = tx1.send(AppEvt::CfgChoice("hotkey".into(), "Ctrl".into()));
                                    cx.stop_propagation();
                                },
                            )),
                    )
                    .when(!cfg!(target_os = "macos"), |this| {
                        this.child(self.toggle_row(
                            pal,
                            t("接管系统 Win+V"),
                            t("开启后按 Win+V 会直接打开 clipx，而不是 Windows 自带的剪贴板历史。"),
                            snap.replace_win_v,
                            "winv",
                        ))
                    })
                    .child(
                        div().flex().flex_col().gap(px(4.))
                            .child(div().text_size(px(12.)).text_color(accent).child(tf("当前生效：{hk}").replace("{hk}", &snap.hotkey_text)))
                            .child(div().text_size(px(11.5)).text_color(muted).child(t("之后可在 设置 → 剪贴板 → 呼出快捷键 录制任意组合键。"))),
                    )
                    .child(self.guide_card(
                        pal,
                        t("按住方向键 · 连点轮选"),
                        t("呼出面板后不用离开手位：继续按住功能键，↑↓ 上下选择、←→ 左右翻页，松开直接粘贴当前条；也可以按住功能键连点呼出键循环选下一条。"),
                        t("按住功能键点 ↑↓←→，或按住功能键连点呼出键（Alt+` / Ctrl+` / Win+V 均适用）"),
                        t("↑↓←→ 导航或连点轮选都算选过，松开功能键直接粘贴并关窗；这四个方向键由面板接管、不漏给系统（Alt+Tab、Alt+F4、Win+其他 等系统组合仍照常放行）"),
                        t("呼出面板，按住 Alt 点几下 ↓，再松开 Alt 看它直接粘贴到当前窗口"),
                    ));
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
                let mac = cfg!(target_os = "macos");
                row = row
                    .child(chip(
                        if mac { "Cmd+V" } else { "Ctrl+V" },
                        mac || mode == "CtrlV",
                        accent, text, border, pal,
                        move |cx| {
                            let _ = tx0.send(AppEvt::CfgChoice("paste".into(), "CtrlV".into()));
                            cx.stop_propagation();
                        },
                    ))
                    // mac 统一用 Cmd+V，没有 Shift+Insert 粘贴。
                    .when(!mac, |this| {
                        this.child(chip(
                            "Shift+Insert",
                            mode == "ShiftInsert",
                            accent, text, border, pal,
                            move |cx| {
                                let _ = tx1.send(AppEvt::CfgChoice("paste".into(), "ShiftInsert".into()));
                                cx.stop_propagation();
                            },
                        ))
                    });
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
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(t("小贴士：富文本会按原 HTML 格式粘回 Word / 浏览器；在桌面或资源管理器直接粘贴文字 / 图片会自动落成时间戳文件（右键可随时改选「作为文件粘贴」或「粘贴为 JSON 文件」）。")),
                    );
                col
            }
            Step::Features => {
                let mut col = Self::head(
                    t("主面板里的效率操作"),
                    t("除了呼出与粘贴，这些能力都在面板里直接完成——不用进设置，也不用死记快捷键。"),
                    text,
                    secondary,
                );
                // 两列 × 三行：只讲前面步骤没提过的能力（悬浮球 / 队列 / 热键 / 输入增强各有专页）。
                let cards: [(&str, &str, &str, &str); 6] = [
                    (
                        "键",
                        t("数字快贴与多选"),
                        t("Ctrl+1…9 快贴当前列表第 N 条（面板主键默认 Ctrl，可在设置改）；Shift+↑↓ 或 Shift/Ctrl+单击多选，Enter 一次连贴；Alt+单击入队，中键预览。"),
                        if cfg!(target_os = "macos") { "Control + 1…9" } else { "Ctrl + 1…9" },
                    ),
                    (
                        "短",
                        t("快捷短语"),
                        t("右键历史条目「设为快捷短语」，或到 设置 → 记录与检索 管理；主键+Tab 只看短语。"),
                        t("主键 + Tab"),
                    ),
                    (
                        "速",
                        t("快捷键与类型筛选"),
                        t("方向键 / PgUp·PgDn / Home·End 导航；Space 预览、Ctrl+P 置顶、Del×2 删除；Tab 在 全部 → 文本 → 代码 → 图片 → 链接 → 颜色 → 文件 → 短语 八档间循环。"),
                        "Space · Tab",
                    ),
                    (
                        "文",
                        t("右键菜单与粘贴为文件"),
                        t("右键可编辑文本、OCR 粘贴、另存图片、复制路径、只看来自；可作文件 / JSON 粘贴，桌面或资源管理器直接粘贴自动落成时间戳文件。"),
                        t("右键条目"),
                    ),
                    (
                        "隐",
                        t("隐私与数据尽在掌控"),
                        t("托盘一键暂停采集；退出可清空历史；支持标题 / 内容关键词过滤、排除应用不触发热键、历史导出 / 导入 JSON；敏感格式自动跳过。"),
                        t("托盘右键"),
                    ),
                    (
                        "饰",
                        t("外观与可选增强"),
                        t("面板右上角调材质、布局、密度、主题色与透明度；行内补全、密码库与 MCP 服务在下一步介绍，可即时启用。"),
                        t("面板右上角"),
                    ),
                ];
                let mut grid = div().w_full().flex().flex_col().gap(px(6.));
                for pair in cards.chunks(2) {
                    let mut row = div().w_full().flex().items_stretch().gap(px(8.));
                    for &(glyph, title, desc, keys) in pair {
                        row = row.child(Self::feature_card(pal, glyph, title, desc, keys));
                    }
                    grid = grid.child(row);
                }
                col = col
                    .child(grid)
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(muted)
                            .child(t("更多细节：链接抓标题 / 图标 · 颜色条目出色块 · 多文件逐文件切换 · 文档正文可拖选 · 二维码本地识别 · 富文本按原 HTML 粘回。")),
                    );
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
                        action: None,
                    },
                    EnhCard {
                        glyph: "搜",
                        title: t("文件快搜"),
                        platform: "Windows / macOS",
                        desc: t("在资源管理器里直接打字：当前文件夹优先，再搜全盘。"),
                        trigger: t("打开资源管理器窗口，直接敲中英文、拼音或首字母"),
                        how: t("↑↓ 选择 · ←→ 翻页 · Ctrl+1…9 快选 · Enter 定位 · Esc 关闭"),
                        trial: t("随便打开一个文件夹，打两个字，按 Enter 定位文件"),
                        note: None,
                        on: snap.quickfind_enabled,
                        key: "qf",
                        action: None,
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
                        action: None,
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
                        action: None,
                    },
                    EnhCard {
                        glyph: "字",
                        title: t("OCR 图片文字识别"),
                        platform: "Windows / macOS",
                        desc: t("本地识别截图与图片中的文字和二维码：可搜索、可选词复制，不联网。"),
                        trigger: t("复制截图或图片（文件条目里的图片也会自动识别）"),
                        how: t("在面板直接搜索图中文字；预览里单击选词、框选多行按阅读顺序复制，或按 Shift+Enter 把 OCR 文字贴到当前窗口"),
                        trial: t("截一张带字的图，呼出面板搜图里的词，或在预览里选词"),
                        note: None,
                        on: snap.ocr_enabled,
                        key: "ocr",
                        action: None,
                    },
                ];
                let mut list = div().flex().flex_col().gap(px(8.));
                for c in cards {
                    // 预览窗格 / 空格预览依赖 Windows 资源管理器，mac 上不展示。
                    if cfg!(target_os = "macos") && matches!(c.key, "shellprev" | "spaceprev") {
                        continue;
                    }
                    list = list.child(self.enh_card(pal, c));
                }
                col = col.child(list).child(
                    div()
                        .text_size(px(11.5))
                        .text_color(muted)
                        .child(t("预览窗格与空格预览还支持多文件逐文件切换、文档正文拖选复制（Ctrl+C 入历史）；所有开关都会即时保存，之后可在 设置 的对应插件页随时调整或查看详细选项。")),
                );
                col
            }
            Step::Plugins => {
                let mut col = Self::head(
                    t("可选插件：行内补全、密码库与 MCP 服务"),
                    t("三个默认关闭的进阶能力，平时不开也不影响主剪贴板流程；未启用时不会安装或拉起任何 bw 进程，也不会监听任何 MCP 端口。下面说明如何触发、如何操作、如何快速试用——需要哪项再打开，开关立即生效。"),
                    text,
                    secondary,
                );
                let cards = [
                    EnhCard {
                        glyph: "补",
                        title: t("行内补全"),
                        platform: "Windows / macOS",
                        desc: t("在任意输入框打字时，光标旁提示匹配过的剪贴板内容或快捷短语。"),
                        trigger: t("开启后，在任意输入框键入一段已复制文字的 3 个以上开头字符"),
                        how: t("光标旁出现候选卡：Tab 接受 · ↑↓ 选择 · Esc 关闭；匹配方式可在设置里切换"),
                        trial: t("先复制一句常用文字，启用后到记事本输入它的前 3 个字符，按 Tab 补全"),
                        note: Some(t("默认关闭；可在 设置 → 行内补全 配置排除应用、匹配方式与跟进速度。")),
                        on: snap.inline_enabled,
                        key: "inline",
                        action: None,
                    },
                    EnhCard {
                        glyph: "钥",
                        title: t("密码库只读填充"),
                        platform: "Windows / macOS",
                        desc: t("只读填充 Bitwarden / Vaultwarden 的登录类条目：对接官方 bw CLI，填入账号、密码与验证码；不保存主密码，也不写回或修改密码库。"),
                        trigger: t("先在 设置 → 密码库 启用并下载或指定 bw CLI（未启用不会安装或拉起 bw / bw serve 进程），登录并解锁后，可用面板 bw 检索或专属热键呼出；想在某应用的账号 / 密码框旁直接填，再到 设置 → 密码库 → 输入框辅助 打开「输入框内填充」（默认关闭）"),
                        how: t("↑↓ 选择 · Enter 全填 · Alt+1/2/3 分别填账号 / 密码 / 验证码 · Esc 关闭；Windows 支持空闲超时 / 系统锁屏自动锁定"),
                        trial: t("打开 设置 → 密码库，点「下载」自动获取 bw CLI（或手动填路径）→ 登录 → 解锁 → 需要行内填充再打开「输入框内填充」，然后到登录页点一下密码框"),
                        note: Some(t("仅支持登录类条目的只读填充（不支持新建 / 编辑 / 删除条目）；支持 Bitwarden 官方云与 Vaultwarden 自建服务器；Windows 完整支持（浏览器站点严格匹配、自动锁定），macOS 支持识别与填充。")),
                        on: snap.vault_enabled,
                        key: "vault",
                        action: Some((t("去 设置 → 密码库 启用 / 下载 / 登录 →"), "vault-settings")),
                    },
                    EnhCard {
                        glyph: "M",
                        title: t("MCP 服务（Agent 接入）"),
                        platform: "本地只读 · HTTP / stdio",
                        desc: t("把本机剪贴板历史以 5 个只读工具开放给 Claude Desktop、Cursor、VS Code、Windsurf 等 Agent：列最近记录、全文与 OCR 搜索、读单条、看统计与来源。"),
                        trigger: t("开启后，在 设置 → MCP 服务 直接点对应客户端的一键添加，或复制 HTTP / stdio 配置片段（自动带上端点与令牌）；命令行 Agent 也可用内置 stdio 模式接入"),
                        how: t("一键添加会写入或合并客户端配置并保留其他 MCP 服务；重启客户端后，直接让 AI「搜索我剪贴板里的…」即可。工具只读，不写剪贴板与数据库"),
                        trial: t("开启 MCP 服务 → 点 Claude Desktop / Cursor / VS Code / Windsurf 一键添加（未安装的客户端会改为复制配置片段），或复制 stdio JSON 片段"),
                        note: Some(t("默认关闭；仅监听 127.0.0.1 并需 Bearer 令牌，不暴露到局域网；未安装对应客户端或配置无法安全合并时只复制片段，不改动原文件。")),
                        on: snap.mcp_enabled,
                        key: "mcp",
                        action: Some((t("去 设置 → MCP 服务 查看端点 / 一键添加 →"), "mcp-settings")),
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
                        .child(t("三个插件默认关闭，不启用完全不影响日常剪贴板；所有开关都会即时保存，之后可在 设置 的对应插件页调整详细选项。")),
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
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(t("更多外观在面板右上角的外观菜单：液态玻璃 / 亚克力材质、列表 / 平铺布局、三档密度、6 种主题色与透明度；行内补全、密码库与 MCP 服务在 设置 → 行内补全 / 密码库 / MCP 服务 开启。")),
                    );
                col
            }
            Step::Done => {
                let paste = if cfg!(target_os = "macos") {
                    "Cmd+V"
                } else if snap.paste_mode == "ShiftInsert" {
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
                        t("队列模式：{mode}").replace("{mode}", match snap.batch_mode.as_str() {
                            "Fifo" => t("FIFO 队列（先进先出）"),
                            "Lifo" => t("LIFO 队列（后进先出）"),
                            _ => t("普通模式"),
                        }),
                        String::new(),
                    ),
                    (
                        tf("输入增强：{n} / {total} 项已启用")
                            .replace("{n}", &snap.platform_enhancers().0.to_string())
                            .replace("{total}", &snap.platform_enhancers().1.to_string()),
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
        let action = c.action;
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
                    })
                    .when_some(action, |this, (label, act)| {
                        let tx_act = self.evt_tx.clone();
                        let act_id = act.to_string();
                        this.child(
                            div()
                                .id(act_id.clone())
                                .mt(px(3.))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(accent)
                                .child(label.to_string())
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let _ = tx_act.send(AppEvt::OnboardingAction(act_id.clone()));
                                    cx.stop_propagation();
                                }),
                        )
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

    /// 「效率操作」两列卡片：左侧字形 + 标题 / 说明 / 键位胶囊（胶囊在卡片底部，窄列也放得下）。
    fn feature_card(pal: Pal, glyph: &str, title: &str, desc: &str, keys: &str) -> Div {
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, 0x88);
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_start()
            .gap(px(8.))
            .p(px(8.))
            .rounded(px(10.))
            .border_1()
            .border_color(border)
            .bg(paint(pal.surface))
            .child(
                div()
                    .w(px(24.))
                    .h(px(24.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .bg(rgba_hex(pal.mode, 0x1E))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(accent)
                    .child(glyph.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(text).child(title.to_string()))
                    .child(div().text_size(px(11.)).text_color(secondary).child(desc.to_string()))
                    .child(
                        div().flex().child(
                            div()
                                .h(px(17.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .text_size(px(10.))
                                .text_color(accent)
                                .child(keys.to_string()),
                        ),
                    ),
            )
    }

    /// 引导卡片：标题 + 简述 + 「如何触发 / 如何操作 / 快速试用」三行（悬浮球、热键与队列步骤共用）。
    fn guide_card(
        &self,
        pal: Pal,
        title: &'static str,
        desc: &'static str,
        trigger: &'static str,
        how: &'static str,
        trial: &'static str,
    ) -> Div {
        let text = paint(pal.text);
        let secondary = paint(pal.secondary);
        let accent = paint(pal.mode);
        let border = rgba_hex(pal.border, 0x88);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .p(px(14.))
            .rounded(px(10.))
            .border_1()
            .border_color(border)
            .bg(paint(pal.surface))
            .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).text_color(text).child(title.to_string()))
            .child(div().text_size(px(12.)).text_color(secondary).child(desc.to_string()))
            .child(Self::enh_line(t("如何触发"), trigger, accent, text))
            .child(Self::enh_line(t("如何操作"), how, accent, text))
            .child(Self::enh_line(t("快速试用"), trial, accent, text))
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
    /// 可选直达入口（文案，OnboardingAction 动作 id）。
    action: Option<(&'static str, &'static str)>,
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
            .h(px(if cfg!(target_os = "macos") { 28. } else { 44. }))
            .when(cfg!(target_os = "macos"), |this| this.relative())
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
                    // mac：标题居中，避开左侧红绿灯。
                    .when(cfg!(target_os = "macos"), |this| {
                        this.absolute().left(px(0.)).right(px(0.)).text_center()
                    })
                    .child(title),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("onb-skip")
                    .h(px(if cfg!(target_os = "macos") { 22. } else { 26. }))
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
            .when_some(self.mac_focus(), |this, f| this.track_focus(&f))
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

/// 队列模式介绍卡（FIFO / LIFO）：标题 + 模式徽标 + 「试用一下 / 结束试用」按钮 + 说明 + 适用示例。
/// 只做介绍与可选试用，不要求用户在此处选择日常模式（默认保持普通模式）。
#[allow(clippy::too_many_arguments)]
fn queue_mode_intro(
    label: &str,
    keycap: &str,
    desc: &str,
    example: &str,
    trying: bool,
    accent: gpui::Hsla,
    text: gpui::Hsla,
    secondary: gpui::Hsla,
    border: gpui::Hsla,
    pal: Pal,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(13.))
        .rounded(px(10.))
        .border_1()
        .border_color(if trying { accent } else { border })
        .bg(if trying { rgba_hex(pal.mode, 0x1E) } else { paint(pal.surface) })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if trying { accent } else { text })
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .h(px(19.))
                        .px(px(6.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .text_size(px(10.))
                        .text_color(secondary)
                        .child(keycap.to_string()),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex_shrink_0()
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(if trying { accent } else { border })
                        .bg(if trying { rgba_hex(pal.mode, 0x28) } else { paint(pal.surface) })
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if trying { accent } else { text })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba_hex(pal.mode, 0x22)))
                        .child(if trying { t("结束试用") } else { t("试用一下") })
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| on_click(cx)),
                ),
        )
        .child(div().text_size(px(11.5)).text_color(secondary).child(desc.to_string()))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(secondary)
                .child(example.to_string()),
        )
}