//! clipx 主弹窗的 GPUI Kit 原型。
//!
//! 不接日常的 Slint 进程。要验证的是：GPU 直接合成窗口上的 DWM 亚克力、
//! 圆角外圈不出黑框、出生时不抢前台、单色几何图标、2000 行虚拟列表。
//!
//! 渲染是 GPUI 的 Direct3D 11。亚克力不走 `SetWindowCompositionAttribute`：
//! 这种窗口带 `WS_EX_NOREDIRECTIONBITMAP`，旧接口会返回成功但画面是空的。
//! 正确路径是 `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`。
//!
//! 启动后窗口带 `WS_EX_NOACTIVATE`。点搜索框才会拿掉这个位，之后才能输入。
//! 列表用鼠标滚轮就能滚。点一行选中，双击或 Enter 复制到剪贴板。
//! 列表有焦点时 1–9 复制当前可见的前九条。Esc 或右上角关闭。

mod clipboard;
mod history;

use std::sync::{Arc, OnceLock};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const WIN_W: f32 = 416.0;
const WIN_H: f32 = 528.0;
const PREVIEW_W: f32 = 300.0;
const ROW_H: f32 = 44.0;

fn main() {
    eprintln!("clipx-gpui-spike: GPUI Kit 0.9.1 弹窗原型（本机历史，Space 预览）");
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            // 默认浅色主题会把搜索框涂成白底。弹窗跟日常那张暗色卡片走。
            gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
            // gpui-component 的 WindowState 会给根表面铺一层不透明底。
            // 那层在的话，DWM 亚克力会被完全盖住。
            gpui_kit::base::Root::register_plugin::<ClearRoot>(cx, |_, _| ClearRoot);
            let bounds = WindowBounds::centered(size(px(WIN_W), px(WIN_H)), cx);
            let options = WindowOptions {
                window_bounds: Some(bounds),
                titlebar: None,
                kind: WindowKind::PopUp,
                focus: false,
                show: true,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                window_min_size: Some(size(px(WIN_W), px(WIN_H))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("clipx GPUI 原型");
                cx.new(|cx| Popup::new(window, cx))
            })
            .expect("打开 GPUI 弹窗失败");
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}

/// 把根表面的不透明底色拿掉，窗口未被卡片盖住的像素保持透明。
struct ClearRoot;

impl Render for ClearRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl gpui_kit::base::RootPlugin for ClearRoot {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, _: &mut App) {
        use gpui_kit::{Refineable as _, Styled as _};
        surface
            .style()
            .refine(&StyleRefinement::default().bg(transparent_black()));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Image,
    File,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chip {
    All,
    Text,
    Image,
    File,
}

impl Chip {
    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Text => "文本",
            Self::Image => "图片",
            Self::File => "文件",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::All => "spike-chip-all",
            Self::Text => "spike-chip-text",
            Self::Image => "spike-chip-image",
            Self::File => "spike-chip-file",
        }
    }

    fn allows(self, kind: Kind) -> bool {
        match self {
            Self::All => true,
            Self::Text => kind == Kind::Text,
            Self::Image => kind == Kind::Image,
            Self::File => kind == Kind::File,
        }
    }
}

struct Row {
    id: i64,
    kind: Kind,
    pinned: bool,
    title: String,
    sub: String,
    /// 样本数据的正文。真实历史留空，预览打开时再按 id 读。
    body: String,
}

struct Popup {
    list_focus: FocusHandle,
    search: Entity<InputState>,
    rows: Arc<Vec<Row>>,
    chip: Chip,
    selected: usize,
    scroll: UniformListScrollHandle,
    notice: String,
    db_path: Option<std::path::PathBuf>,
    preview_open: bool,
    detail_id: Option<i64>,
    detail: String,
    /// 第一帧画完再改窗口样式。GPUI 的 show 会把事先写的 EXSTYLE 冲掉。
    styled: bool,
}

impl Popup {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let loaded = history::load();
        let from_db = loaded.path.is_some();
        let rows: Vec<Row> = if from_db {
            loaded.rows.into_iter().map(row_from_loaded).collect()
        } else {
            sample_rows()
        };
        let count = rows.len();
        let placeholder = "搜索";
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.selected = 0;
                this.detail_id = None;
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let shown = this.filtered(cx);
                this.confirm(&shown, cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        })
        .detach();
        Self {
            list_focus: cx.focus_handle(),
            search,
            rows: Arc::new(rows),
            chip: Chip::All,
            selected: 0,
            scroll: UniformListScrollHandle::default(),
            notice: if from_db { format!("{count} 条") } else { loaded.summary },
            db_path: loaded.path,
            preview_open: false,
            detail_id: None,
            detail: String::new(),
            styled: false,
        }
    }

    fn filtered(&self, cx: &App) -> Vec<usize> {
        let query = self.search.read(cx).value().to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                self.chip.allows(row.kind)
                    && (query.is_empty()
                        || row.title.to_lowercase().contains(&query)
                        || row.sub.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn confirm(&mut self, shown: &[usize], cx: &mut Context<Self>) {
        let pos = if shown.is_empty() {
            0
        } else {
            self.selected.min(shown.len() - 1)
        };
        self.copy_pos(pos, shown, cx);
    }

    fn copy_pos(&mut self, pos: usize, shown: &[usize], cx: &mut Context<Self>) {
        let Some(raw) = shown.get(pos).copied() else {
            self.notice = "没有可复制的条目".into();
            cx.notify();
            return;
        };
        self.selected = pos;
        self.scroll
            .scroll_to_item(pos, ScrollStrategy::Nearest);
        let (id, kind, body) = {
            let row = &self.rows[raw];
            (row.id, row.kind, row.body.clone())
        };
        let taken = if let Some(path) = &self.db_path {
            history::take_clip(path, id, body_kind(kind))
        } else if body.is_empty() {
            Err("没有可复制的内容".into())
        } else {
            Ok(history::Payload::Text {
                text: body,
                truncated: false,
            })
        };
        self.notice = match taken {
            Ok(payload) => {
                let truncated = matches!(
                    &payload,
                    history::Payload::Text { truncated: true, .. }
                );
                match clipboard::write(&clip_of(payload)) {
                    Ok(label) if truncated => format!("{label} · 正文过长，已截断"),
                    Ok(label) => label.into(),
                    Err(err) => format!("复制失败 · {err}"),
                }
            }
            Err(err) => format!("复制失败 · {err}"),
        };
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, shown: usize) {
        if shown == 0 {
            return;
        }
        let current = self.selected.min(shown - 1);
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current.saturating_add(delta as usize).min(shown - 1)
        };
        self.selected = next;
        self.detail_id = None;
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }

    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_open = !self.preview_open;
        self.detail_id = None;
        resize_for_preview(window, self.preview_open);
        cx.notify();
    }

    fn current_row(&self, cx: &App) -> Option<&Row> {
        let shown = self.filtered(cx);
        if shown.is_empty() {
            return None;
        }
        let pos = self.selected.min(shown.len() - 1);
        self.rows.get(shown[pos])
    }

    fn ensure_detail(&mut self, cx: &App) {
        let picked = self
            .current_row(cx)
            .map(|row| (row.id, row.kind, row.body.clone()));
        let Some((id, kind, fallback)) = picked else {
            self.detail_id = None;
            self.detail = "没有可预览的条目".into();
            return;
        };
        if self.detail_id == Some(id) {
            return;
        }
        self.detail = if let Some(path) = &self.db_path {
            history::read_body(path, id, body_kind(kind))
        } else if fallback.is_empty() {
            "没有正文".into()
        } else {
            fallback
        };
        self.detail_id = Some(id);
    }

    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.filtered(cx);
        let plain = event.keystroke.modifiers.number_of_modifiers() == 0;
        if plain {
            if let Ok(n) = event.keystroke.key.parse::<usize>() {
                if (1..=9).contains(&n) {
                    let pos = visible_start(&self.scroll) + n - 1;
                    if pos < shown.len() {
                        self.copy_pos(pos, &shown, cx);
                    }
                    return;
                }
            }
        }
        if !plain {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "up" => {
                self.move_selection(-1, shown.len());
                cx.notify();
            }
            "down" => {
                self.move_selection(1, shown.len());
                cx.notify();
            }
            "pageup" => {
                self.move_selection(-8, shown.len());
                cx.notify();
            }
            "pagedown" => {
                self.move_selection(8, shown.len());
                cx.notify();
            }
            "home" => {
                if !shown.is_empty() {
                    self.selected = 0;
                    self.detail_id = None;
                    self.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            }
            "end" => {
                if !shown.is_empty() {
                    self.selected = shown.len() - 1;
                    self.detail_id = None;
                    self.scroll
                        .scroll_to_item(self.selected, ScrollStrategy::Nearest);
                    cx.notify();
                }
            }
            "space" => self.toggle_preview(window, cx),
            "enter" => self.confirm(&shown, cx),
            _ => {}
        }
    }
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.styled {
            self.styled = true;
            apply_popup_style(window);
        }

        let shown = self.filtered(cx);
        let selected = if shown.is_empty() {
            0
        } else {
            self.selected.min(shown.len() - 1)
        };
        let rows = self.rows.clone();
        let indices = shown.clone();
        let total = indices.len();
        let entity = cx.entity();
        let list_focus = self.list_focus.clone();
        let query = self.search.read(cx).value().to_string();
        let visible = visible_start(&self.scroll);
        let list = if total == 0 {
            div()
                .p(px(16.))
                .text_size(px(13.))
                .text_color(ink_muted())
                .child("没有匹配")
                .into_any_element()
        } else {
            uniform_list("spike-rows", total, move |range, _, _| {
                note_visible(range.start, range.end, total);
                let mut items = Vec::with_capacity(range.len());
                for pos in range {
                    let raw = indices[pos];
                    let row = &rows[raw];
                    let entity = entity.clone();
                    let list_focus = list_focus.clone();
                    let on = pos == selected;
                    let hotkey = hotkey_for(pos, visible);
                    items.push(row_view(row, pos, on, &query, hotkey, entity, list_focus));
                }
                items
            })
            .track_scroll(&self.scroll)
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .into_any_element()
        };

        let preview = if self.preview_open {
            self.ensure_detail(cx);
            let row = self.current_row(cx);
            Some(PreviewModel {
                title: row
                    .map(|row| row.title.clone())
                    .unwrap_or_else(|| "预览".into()),
                sub: row.map(|row| row.sub.clone()).unwrap_or_default(),
                lines: preview_lines(&self.detail),
            })
        } else {
            None
        };

        // 窗口本身就是亚克力卡片。外圈留白会让 DWM 模糊铺成一个直角方块。
        // 着色大约 38%。再深的话系统模糊会被盖成一块纯色。
        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(rgba(0x1E1E1E61))
            .border_1()
            .border_color(rgba(0xFFFFFF1A))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .child(header(shown.len(), self.preview_open, cx))
                    .child(search_box(&self.search))
                    .child(chips(self.chip, cx))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.))
                            .w_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("spike-list")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .min_h(px(0.))
                                    .overflow_hidden()
                                    .track_focus(&self.list_focus)
                                    .on_key_down(cx.listener(
                                        |this, event: &KeyDownEvent, window, cx| {
                                            this.on_list_key(event, window, cx);
                                        },
                                    ))
                                    .child(list),
                            )
                            .children(preview.map(preview_pane)),
                    )
                    .child(footer(&self.notice, self.preview_open)),
            )
    }
}

fn header(count: usize, preview_open: bool, cx: &mut Context<Popup>) -> impl IntoElement {
    let entity = cx.entity();
    div()
        .h(px(40.))
        .px(px(12.))
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .id("spike-drag")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.start_window_move();
                })
                .child(div().text_size(px(14.)).text_color(ink()).child("剪贴板"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(ink_muted())
                        .child(format!("{count}")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(preview_toggle(preview_open, cx))
                .child(
                    div()
                        .id("spike-close")
                .w(px(22.))
                .h(px(22.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(14.))
                .text_color(ink_muted())
                .hover(|style| style.bg(rgb(0x3A3A3A)).text_color(ink()))
                .child("×")
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    let _ = entity;
                    window.remove_window();
                    cx.stop_propagation();
                }),
                )
        )
}

fn search_box(search: &Entity<InputState>) -> impl IntoElement {
    div()
        .px(px(10.))
        .pb(px(6.))
        .on_mouse_down(MouseButton::Left, |_, window, _| allow_activate(window))
        .child(
            Input::new(search)
                .appearance(true)
                .h(px(30.))
                .cleanable(true),
        )
}

fn chips(current: Chip, cx: &mut Context<Popup>) -> impl IntoElement {
    let mut row = div().flex().gap(px(4.)).px(px(10.)).pb(px(6.));
    for chip in [Chip::All, Chip::Text, Chip::Image, Chip::File] {
        let on = chip == current;
        let entity = cx.entity();
        row = row.child(
            div()
                .id(chip.element_id())
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(if on { rgb(0xFFFFFF).into() } else { ink_secondary() })
                .bg(if on { rgb(0x139493) } else { rgba(0xFFFFFF14) })
                .child(chip.label())
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.chip = chip;
                        this.selected = 0;
                        this.detail_id = None;
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    });
                }),
        );
    }
    row
}

fn row_view(
    row: &Row,
    pos: usize,
    selected: bool,
    query: &str,
    hotkey: Option<u8>,
    entity: Entity<Popup>,
    list_focus: FocusHandle,
) -> impl IntoElement {
    // 选中不要铺满整行。日常弹窗是内缩 8px 圆角，左边再压一条亮色。
    let title: Hsla = if selected {
        rgb(0xF4F4F4).into()
    } else {
        rgb(0xD0D0D0).into()
    };
    let sub: Hsla = if selected {
        rgb(0xC9E4E3).into()
    } else {
        rgb(0x8E8E8E).into()
    };
    div()
        .id(("spike-row", pos))
        .h(px(ROW_H))
        .px(px(8.))
        .py(px(2.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            window.focus(&list_focus, cx);
            let copy = event.click_count >= 2;
            entity.update(cx, |this, cx| {
                if copy {
                    let shown = this.filtered(cx);
                    this.copy_pos(pos, &shown, cx);
                } else {
                    this.selected = pos;
                    this.detail_id = None;
                    this.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                    cx.notify();
                }
            });
        })
        .child(
            div()
                .size_full()
                .rounded(px(8.))
                .relative()
                .overflow_hidden()
                .when(selected, |this| this.bg(rgba(0x185656E8)))
                .when(!selected, |this| this.hover(|style| style.bg(rgba(0xFFFFFF10))))
                .when(selected, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(8.))
                            .w(px(2.))
                            .h(px(ROW_H - 20.))
                            .rounded_r(px(2.))
                            .bg(rgb(0x7EDCD8)),
                    )
                })
                .child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .child(glyph(row.kind))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(marked_text(&row.title, query, 13., title))
                                        .when(row.pinned, |this| this.child(pin_mark())),
                                )
                                .child(marked_text(&row.sub, query, 11., sub)),
                        )
                        .child(hotkey_badge(hotkey, selected)),
                ),
        )
}

fn footer(notice: &str, preview_open: bool) -> impl IntoElement {
    let hint = if preview_open {
        "Enter 复制 · Space 收起"
    } else {
        "Enter 复制 · Space 预览"
    };
    div()
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .border_t_1()
        .border_color(rgba(0xFFFFFF18))
        .text_size(px(11.))
        .text_color(ink_muted())
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(format!("{notice} · {hint}")),
        )
}

fn glyph(kind: Kind) -> impl IntoElement {
    let g = div().relative().w(px(14.)).h(px(14.)).flex_shrink_0();
    match kind {
        Kind::Text => g
            .child(bar(0., 2., 14., 1.6))
            .child(bar(0., 6.2, 14., 1.6))
            .child(bar(0., 10.4, 9., 1.6)),
        Kind::Image => g
            .child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(1.))
                    .w(px(14.))
                    .h(px(12.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(ink_secondary()),
            )
            .child(bar(2., 7., 4., 3.))
            .child(bar(7., 5., 5., 5.)),
        Kind::File => g.child(bar(1., 1., 6., 2.4)).child(
            div()
                .absolute()
                .left(px(1.))
                .top(px(3.))
                .w(px(12.))
                .h(px(9.))
                .rounded(px(1.5))
                .border_1()
                .border_color(ink_secondary()),
        ),
    }
}

fn pin_mark() -> impl IntoElement {
    div()
        .relative()
        .w(px(10.))
        .h(px(10.))
        .flex_shrink_0()
        .child(bar(3., 0., 4., 1.4))
        .child(bar(3.8, 1., 2.4, 5.))
        .child(bar(1.5, 5.6, 7., 1.6))
        .child(bar(4.4, 7., 1.2, 3.))
}

fn bar(x: f32, y: f32, w: f32, h: f32) -> impl IntoElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(1.))
        .bg(ink_secondary())
}

fn ink() -> Hsla {
    rgb(0xCCCCCC).into()
}
fn ink_secondary() -> Hsla {
    rgb(0x9D9D9D).into()
}
fn ink_muted() -> Hsla {
    rgb(0x858585).into()
}

fn card_shadow() -> Vec<BoxShadow> {
    vec![shadow(0.28, 18., 6.), shadow(0.18, 6., 1.)]
}

fn shadow(alpha: f32, blur: f32, y: f32) -> BoxShadow {
    BoxShadow {
        color: Hsla {
            h: 0.,
            s: 0.,
            l: 0.,
            a: alpha,
        },
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

struct PreviewModel {
    title: String,
    sub: String,
    lines: Vec<String>,
}

fn preview_toggle(open: bool, cx: &mut Context<Popup>) -> impl IntoElement {
    let entity = cx.entity();
    div()
        .id("spike-preview-toggle")
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(if open { rgb(0xFFFFFF).into() } else { ink_secondary() })
        .bg(if open { rgb(0x139493) } else { rgba(0xFFFFFF14) })
        .child(if open { "收起" } else { "预览" })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            let open = entity.update(cx, |this, cx| {
                this.preview_open = !this.preview_open;
                this.detail_id = None;
                cx.notify();
                this.preview_open
            });
            resize_for_preview(window, open);
            cx.stop_propagation();
        })
}

fn preview_pane(model: PreviewModel) -> impl IntoElement {
    let mut text = div().w_full().flex().flex_col().gap(px(2.));
    for (index, line) in model.lines.into_iter().enumerate() {
        text = text.child(
            div()
                .id(("spike-preview-line", index))
                .w_full()
                .text_size(px(13.))
                .text_color(ink())
                .whitespace_normal()
                .child(line),
        );
    }
    div()
        .id("spike-preview")
        .w(px(PREVIEW_W))
        .h_full()
        .flex()
        .flex_col()
        .min_h(px(0.))
        .border_l_1()
        .border_color(rgba(0xFFFFFF18))
        .bg(rgba(0x14141455))
        .child(
            div()
                .px(px(14.))
                .pt(px(12.))
                .pb(px(8.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(ink())
                        .whitespace_normal()
                        .child(model.title),
                )
                .child(
                    div()
                        .pt(px(2.))
                        .text_size(px(12.))
                        .text_color(ink_muted())
                        .child(model.sub),
                ),
        )
        .child(
            div()
                .id("spike-preview-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .px(px(14.))
                .pb(px(12.))
                .child(text),
        )
}

fn preview_lines(text: &str) -> Vec<String> {
    const MAX_LINES: usize = 160;
    const MAX_CHARS: usize = 180;
    let mut out = Vec::new();
    let mut more = false;
    for line in text.split('\n') {
        if out.len() == MAX_LINES {
            more = true;
            break;
        }
        let count = line.chars().count();
        if count == 0 {
            out.push(" ".into());
        } else if count > MAX_CHARS {
            let cut: String = line.chars().take(MAX_CHARS).collect();
            out.push(format!("{cut}…"));
        } else {
            out.push(line.to_string());
        }
    }
    if out.is_empty() {
        out.push("没有可显示的内容".into());
    }
    if more {
        out.push("后面还有，这版只显示前 160 行。".into());
    }
    out
}

fn row_from_loaded(row: history::LoadedRow) -> Row {
    let kind = match row.kind {
        1 => Kind::Image,
        2 => Kind::File,
        _ => Kind::Text,
    };
    let title = one_line(&row.preview);
    let title = if title.is_empty() {
        match kind {
            Kind::Image => "图片".into(),
            Kind::File => "文件".into(),
            Kind::Text => "空白文本".into(),
        }
    } else {
        title
    };
    let when = history::time_ago(row.created_ms);
    let source = row.source.trim();
    let sub = if source.is_empty() {
        when
    } else {
        format!("{source} · {when}")
    };
    Row {
        id: row.id,
        kind,
        pinned: row.pinned,
        title,
        sub,
        body: String::new(),
    }
}

fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 80 {
        flat
    } else {
        let cut: String = flat.chars().take(80).collect();
        format!("{cut}…")
    }
}

fn clip_of(payload: history::Payload) -> clipboard::Clip {
    match payload {
        history::Payload::Text { text, .. } => clipboard::Clip::Text(text),
        history::Payload::Files(paths) => clipboard::Clip::Files(paths),
        history::Payload::Image(bytes) => clipboard::Clip::Image(bytes),
    }
}

fn body_kind(kind: Kind) -> history::BodyKind {
    match kind {
        Kind::Image => history::BodyKind::Image,
        Kind::File => history::BodyKind::File,
        Kind::Text => history::BodyKind::Text,
    }
}

fn resize_for_preview(window: &mut Window, open: bool) {
    let width = if open { WIN_W + PREVIEW_W } else { WIN_W };
    window.resize(size(px(width), px(WIN_H)));
    #[cfg(windows)]
    if let Some(hwnd) = hwnd_of(window) {
        apply_acrylic(window, hwnd);
    }
}

fn sample_rows() -> Vec<Row> {
    const KINDS: [Kind; 3] = [Kind::Text, Kind::Image, Kind::File];
    (0..2000)
        .map(|i| {
            let kind = KINDS[i % 3];
            let (title, sub, body) = match kind {
                Kind::Text => (
                    format!("文本片段 {i:04}  会议纪要"),
                    "样本 · 没有历史库时才出现".into(),
                    format!("这是第 {i} 条样本。\n用来确认预览栏能跟着选中项变。"),
                ),
                Kind::Image => (
                    format!("截图 {i:04}.png"),
                    format!("1920×1080 · 第 {i} 条"),
                    "样本图片。真实历史不会把图片读进内存。".into(),
                ),
                Kind::File => (
                    format!("资料 {i:04}.pdf"),
                    format!("样本路径 · 第 {i} 条"),
                    format!("C:\\docs\\file-{i}.pdf"),
                ),
            };
            Row {
                id: i as i64 + 1,
                kind,
                pinned: i % 7 == 0,
                title,
                sub,
                body,
            }
        })
        .collect()
}

/// 1–9 对的是当前视口第一条，不是选中项。
/// 列表回调里的区间包含测量用的单行，不能拿来当视口起点。
fn visible_start(scroll: &UniformListScrollHandle) -> usize {
    let y = -scroll.0.borrow().base_handle.offset().y;
    if y <= px(0.) {
        return 0;
    }
    let rows = y / px(ROW_H);
    if rows.is_finite() && rows > 0. {
        rows.floor() as usize
    } else {
        0
    }
}

fn hotkey_for(pos: usize, visible: usize) -> Option<u8> {
    let delta = pos.checked_sub(visible)?;
    if delta < 9 {
        Some((delta + 1) as u8)
    } else {
        None
    }
}

fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let lower_text = text.to_lowercase();
    let lower_query = query.to_lowercase();
    // 大小写折起来长度变了的话，字节下标会对不齐，宁可不标。
    if lower_text.len() != text.len() || lower_query.len() != query.len() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while let Some(pos) = lower_text[start..].find(&lower_query) {
        let from = start + pos;
        let to = from + lower_query.len();
        if text.is_char_boundary(from) && text.is_char_boundary(to) {
            ranges.push(from..to);
        }
        start = to.max(from + 1);
        if start >= lower_text.len() {
            break;
        }
    }
    ranges
}

fn marked_text(text: &str, query: &str, size: f32, color: Hsla) -> impl IntoElement {
    let hit = HighlightStyle {
        color: Some(rgb(0x7EDCD8).into()),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    let ranges = match_ranges(text, query);
    div()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(px(size))
        .text_color(color)
        .child(
            StyledText::new(text.to_string())
                .with_highlights(ranges.into_iter().map(|range| (range, hit))),
        )
}

fn hotkey_badge(n: Option<u8>, selected: bool) -> impl IntoElement {
    div()
        .w(px(if n.is_some() { 14. } else { 0. }))
        .flex_shrink_0()
        .text_size(px(11.))
        .text_color(if selected {
            rgb(0x7EDCD8).into()
        } else {
            ink_muted()
        })
        .child(n.map(|n| n.to_string()).unwrap_or_default())
}

fn note_visible(start: usize, end: usize, total: usize) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // 测量阶段只拿 1 行。真正的可视区间 end 会更大，两边都记下来。
    static LAST_END: AtomicUsize = AtomicUsize::new(usize::MAX);
    if LAST_END.swap(end, Ordering::Relaxed) != end {
        eprintln!("clipx-gpui-spike: 绘制行 {start}..{end} / {total}");
    }
}

#[cfg(windows)]
fn apply_popup_style(window: &Window) {
    let Some(hwnd) = hwnd_of(window) else {
        eprintln!("clipx-gpui-spike: 拿不到 HWND，窗口样式没改");
        return;
    };
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
            GWLP_HWNDPARENT, GWL_EXSTYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        };
        let owner = owner_window();
        if owner != 0 {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner);
        }
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize;
        let remove = WS_EX_APPWINDOW.0 as isize;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (current | add) & !remove);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let fg = GetForegroundWindow();
        eprintln!(
            "clipx-gpui-spike: 弹窗 {hwnd:?} 前台 {fg:?} 抢了前台={}",
            fg == hwnd
        );
        apply_acrylic(window, hwnd);
    }
}

/// 系统亚克力。`Transparent` 会让 GPUI 写一条旧的混色策略，这条必须清掉，
/// 否则它会挡住 `DWMSBT_TRANSIENTWINDOW`。
#[cfg(windows)]
fn apply_acrylic(_window: &Window, hwnd: windows::Win32::Foundation::HWND) {
    // 不要再调 `set_background_appearance(Transparent)`。
    // 创建窗口时已经按透明清屏；再调一次会把下面清掉的混色策略写回去。
    unsafe {
        use windows::Win32::Graphics::Dwm::{
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
        };
        use windows::Win32::UI::Controls::MARGINS;

        let dark: u32 = 1;
        let dark_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark as *const _ as *const _,
            std::mem::size_of_val(&dark) as u32,
        );
        // DWMWCP_ROUND。无边框弹窗靠它把亚克力裁成圆角，避免四角铺成方块。
        let round: u32 = 2;
        let round_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &round as *const _ as *const _,
            std::mem::size_of_val(&round) as u32,
        );
        // DWMWA_COLOR_NONE，去掉系统给无边框窗口补的浅色描边。
        let border: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );
        // 整窗都算进框架，系统背景才会铺满这种没有标题栏的弹窗。
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let frame_ok = DwmExtendFrameIntoClientArea(hwnd, &margins);
        // DWMSBT_TRANSIENTWINDOW，也就是系统亚克力。
        let backdrop: u32 = 3;
        let backdrop_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        );
        clear_accent(hwnd);
        eprintln!(
            "clipx-gpui-spike: 亚克力 dark={:?} round={:?} frame={:?} backdrop={:?}",
            dark_ok.err(),
            round_ok.err(),
            frame_ok.err(),
            backdrop_ok.err(),
        );
    }
}

/// 清掉 `SetWindowCompositionAttribute` 的 Accent Policy。state 0 = 关闭。
#[cfg(windows)]
fn clear_accent(hwnd: windows::Win32::Foundation::HWND) {
    use windows::core::{BOOL, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }
    #[repr(C)]
    struct CompositionData {
        attrib: u32,
        data: *mut std::ffi::c_void,
        count: usize,
    }

    unsafe {
        type FnTy = unsafe extern "system" fn(
            windows::Win32::Foundation::HWND,
            *mut CompositionData,
        ) -> BOOL;
        let Ok(user32) = GetModuleHandleA(PCSTR::from_raw(c"user32.dll".as_ptr() as *const u8))
        else {
            eprintln!("clipx-gpui-spike: 找不到 user32，混色策略没清");
            return;
        };
        if user32.is_invalid() {
            return;
        }
        let Some(proc) = GetProcAddress(
            user32,
            PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr() as *const u8),
        ) else {
            eprintln!("clipx-gpui-spike: 没有 SetWindowCompositionAttribute");
            return;
        };
        let set: FnTy = std::mem::transmute(proc);
        let mut policy = AccentPolicy {
            state: 0,
            flags: 2,
            gradient: 0,
            animation: 0,
        };
        let mut data = CompositionData {
            attrib: 19,
            data: &mut policy as *mut _ as *mut _,
            count: std::mem::size_of::<AccentPolicy>(),
        };
        let ok = set(hwnd, &mut data);
        eprintln!(
            "clipx-gpui-spike: 清混色策略 ok={}",
            ok.as_bool()
        );
    }
}

#[cfg(windows)]
fn allow_activate(window: &Window) {
    let Some(hwnd) = hwnd_of(window) else {
        return;
    };
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
            SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE,
        };
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let bit = WS_EX_NOACTIVATE.0 as isize;
        if current & bit == 0 {
            return;
        }
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, current & !bit);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        let _ = SetForegroundWindow(hwnd);
        eprintln!("clipx-gpui-spike: 搜索框被点中，窗口改为可输入");
    }
}

#[cfg(not(windows))]
fn apply_popup_style(_: &Window) {}
#[cfg(not(windows))]
fn allow_activate(_: &Window) {}

#[cfg(windows)]
fn hwnd_of(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(raw) => {
            Some(windows::Win32::Foundation::HWND(raw.hwnd.get() as *mut _))
        }
        _ => None,
    }
}

#[cfg(windows)]
fn owner_window() -> isize {
    static OWNER: OnceLock<isize> = OnceLock::new();
    *OWNER.get_or_init(|| unsafe {
        use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WINDOW_EX_STYLE,
            WINDOW_STYLE, WNDCLASSW,
        };

        unsafe extern "system" fn wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        let hinstance = HINSTANCE(
            GetModuleHandleW(None)
                .map(|module| module.0)
                .unwrap_or(std::ptr::null_mut()),
        );
        let class_name = windows::core::w!("clipx_gpui_spike_owner");
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            windows::core::w!("clipx-gpui-spike-owner"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )
        .map(|hwnd| hwnd.0 as isize)
        .unwrap_or(0)
    })
}
