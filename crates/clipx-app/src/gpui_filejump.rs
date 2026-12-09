//! FolderJump 浮层（GPUI）。
//!
//! 纯展示 + 鼠标：键盘（↑↓/Enter/Esc/分页）一直由全局钩子 → logic 处理，
//! 这里只画帧、收点击。窗口常驻隐藏，跟随光标或停靠在资源管理器对话框旁。

use std::sync::{Arc, Mutex, mpsc};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::filejump::{FjFrame, FjMsg, FJ_SEARCH_H};
use crate::gpui_popup::{apply_window_acrylic, hwnd_raw, ink, ink_muted, paint, rgba_hex, Pal};
use crate::logic::AppEvt;

/// 与主弹窗 Pal::radius_panel 一致：必须跟 DWMWCP_ROUND（~8px）对齐，
/// 否则外层系统圆弧和内层卡片弧叠在一起，看着像「两层圆角/厚边框」。
const CARD_RADIUS: f32 = 8.0;
const ROW_H: f32 = 44.0;
const PAGE: usize = 8;
const INTRO_SECS: f32 = 0.14;

enum FjOp {
    Show {
        dark: bool,
        glass: bool,
        w: f32,
        h: f32,
        dialog: isize,
    },
    Hide,
    Resize { w: f32, h: f32 },
}

pub struct FileJumpFloat {
    frame: FjFrame,
    visible: bool,
    evt_tx: mpsc::Sender<AppEvt>,
    intro: f32,
    intro_started: std::time::Instant,
    intro_gen: u64,
    last_w: f32,
    last_h: f32,
}

impl FileJumpFloat {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        rx: Arc<Mutex<mpsc::Receiver<FjMsg>>>,
        evt_tx: mpsc::Sender<AppEvt>,
    ) -> Self {
        let handle = window.window_handle();
        let raw = hwnd_raw(window).unwrap_or(0);
        // 停靠跟随 / 鼠标命中判定都靠这个全局句柄。
        #[cfg(windows)]
        crate::mouse_hook::FJ_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);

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
                let mut ops: Vec<FjOp> = Vec::new();
                let _ = cx.update_window(handle, |_, _window, cx| {
                    this.update(cx, |fj, cx| match msg {
                        FjMsg::Frame(frame) => fj.apply(*frame, &mut ops, cx),
                        FjMsg::Hide => fj.apply_hide(&mut ops, cx),
                    })
                });
                // Win32 一律在 GPUI borrow 外跑。
                for op in ops {
                    match op {
                        FjOp::Show {
                            dark,
                            glass,
                            w,
                            h,
                            dialog,
                        } => {
                            let (x, y, _, _) = crate::win_popup::fj_rect(
                                crate::filejump::follow_mouse(),
                                dialog,
                                w,
                                h,
                            );
                            show_floating(raw, dark, glass, x, y, w, h);
                            crate::win_popup::clamp_floating(raw);
                        }
                        FjOp::Hide => hide_floating(raw),
                        FjOp::Resize { w, h } => {
                            crate::win_popup::resize_hwnd(raw, w, h);
                            // 高度变化后可能顶出工作区（贴底停靠时最常见），再夹一次。
                            crate::win_popup::clamp_floating(raw);
                        }
                    }
                }
            }
        })
        .detach();

        Self {
            frame: FjFrame {
                show: false,
                dialog: 0,
                dark: true,
                glass: false,
                rows: Vec::new(),
                selected: 0,
                first_visible: 0,
                title: String::new(),
                search: String::new(),
                menu_open: false,
                menu_index: 0,
                menu_is_fav: false,
                count: String::new(),
                hint: String::new(),
                win_w: 400.0,
                win_h: 300.0,
            },
            visible: false,
            evt_tx,
            intro: 0.0,
            intro_started: std::time::Instant::now(),
            intro_gen: 0,
            last_w: 0.0,
            last_h: 0.0,
        }
    }

    fn apply(&mut self, frame: FjFrame, ops: &mut Vec<FjOp>, cx: &mut Context<Self>) {
        let show = frame.show;
        let was = self.visible;
        let (w, h) = (frame.win_w, frame.win_h);
        let dialog = frame.dialog;
        let dark = frame.dark;
        let glass = frame.glass;
        self.frame = frame;
        if show {
            self.visible = true;
        }
        if self.visible {
            if show && !was {
                // 首次显示才重新定位：用户拖过的窗口不能因为打字被拽回去。
                self.intro_gen = self.intro_gen.wrapping_add(1);
                self.intro = 0.0;
                self.intro_started = std::time::Instant::now();
                ops.push(FjOp::Show {
                    dark,
                    glass,
                    w,
                    h,
                    dialog,
                });
            } else if (w - self.last_w).abs() > 0.5 || (h - self.last_h).abs() > 0.5 {
                // 结果条数变化只改高度，位置保持不动；show=false 的增量帧也会走到这里。
                ops.push(FjOp::Resize { w, h });
            }
            self.last_w = w;
            self.last_h = h;
        }
        cx.notify();
    }

    fn apply_hide(&mut self, ops: &mut Vec<FjOp>, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.visible = false;
        ops.push(FjOp::Hide);
        cx.notify();
    }

    fn pal(&self) -> Pal {
        Pal::new(self.frame.dark, "Off", 0x139493, self.frame.glass)
    }
}

impl Render for FileJumpFloat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().size_full();
        }
        // 入场：淡入 + 上浮 6px（和主弹窗同一套观感）。
        {
            let el = self.intro_started.elapsed().as_secs_f32() / INTRO_SECS;
            let p = el.clamp(0.0, 1.0);
            self.intro = 1.0 - (1.0 - p).powi(3);
            if el < 1.0 {
                window.request_animation_frame();
            }
        }
        let pal = self.pal();
        // 半透明 tint：跟主弹窗同一套密度，亚克力/玻璃透出来。
        let alpha: u8 = if pal.glass {
            if pal.dark { 0x5A } else { 0x48 }
        } else if pal.dark {
            0x78
        } else {
            0x62
        };
        let card = if pal.dark {
            rgba_hex(0x1A1D22, alpha)
        } else {
            rgba_hex(0xFCFDFE, alpha)
        };
        let fv = self.frame.first_visible.max(0) as usize;
        let selected = self.frame.selected.max(0) as usize;
        let hint = self.frame.hint.clone();
        let title = self.frame.title.clone();
        let search = self.frame.search.clone();
        let count = self.frame.count.clone();
        let empty = self.frame.rows.is_empty();

        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .skip(fv)
            // 高度只够 PAGE 行；多画一行会顶进底栏叠字。
            .take(PAGE)
            .map(|(i, row)| {
                let is_sel = i == selected;
                let tx = self.evt_tx.clone();
                let tx_r = self.evt_tx.clone();
                let idx = i as i32;
                let hit_c = paint(pal.mode);
                let name_c = paint(pal.text);
                let path_c = ink_muted(pal);
                let label_c = ink_muted(pal);
                let idx_c = if is_sel {
                    paint(pal.accent_ink)
                } else {
                    ink_muted(pal)
                };
                let name_pre = row.name_pre.clone();
                let name_hit = row.name_hit.clone();
                let name_post = row.name_post.clone();
                let sub_pre = row.sub_pre.clone();
                let sub_hit = row.sub_hit.clone();
                let sub_post = row.sub_post.clone();
                let label = row.label.clone();
                let index_label = row.index_label.clone();

                div()
                    .relative()
                    .flex_shrink_0()
                    .h(px(ROW_H))
                    .w_full()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .when(is_sel, |this| this.bg(rgba_hex(pal.mode, 0x1E)))
                    .when(is_sel, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(6.))
                                .bottom(px(6.))
                                .w(px(2.))
                                .rounded(px(1.))
                                .bg(paint(pal.mode)),
                        )
                    })
                    .child(
                        div()
                            .w(px(12.))
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .text_color(idx_c)
                            .child(index_label),
                    )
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
                                    .w_full()
                                    .h(px(18.))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .line_height(px(18.))
                                    .text_size(px(13.))
                                    .text_color(name_c)
                                    .child(name_pre)
                                    .child(
                                        div()
                                            .text_color(hit_c)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name_hit),
                                    )
                                    .child(name_post),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .h(px(15.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .line_height(px(15.))
                                            .text_size(px(11.))
                                            .text_color(path_c)
                                            .child(sub_pre)
                                            .child(sub_hit)
                                            .child(sub_post),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .line_height(px(15.))
                                            .text_size(px(10.5))
                                            .text_color(label_c)
                                            .child(label),
                                    ),
                            )
                    )
                    .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                        let _ = tx_r.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjMenuOpen(idx),
                        });
                        cx.stop_propagation();
                    })

                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = tx.send(AppEvt::PluginEvt {
                            plugin: crate::plugin::FILEJUMP_ID,
                            payload: crate::plugin::PluginPayload::FjRowActivated(idx),
                        });
                        cx.stop_propagation();
                    })
            })
            .collect();

        // 卡片铺满窗口（对齐主弹窗）：阴影/圆角外缘交给 DWM，不再留 inset 假阴影边。
        // self.intro 已在上面 ease-out；别再套一层，否则入场会拖泥带水。
        let shell = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .rounded(px(CARD_RADIUS))
            .bg(card)
            .border_1()
            // 浅色用深发丝线；浅白边在深壁纸下会整圈发光，圆角处只剩一段弧。
            .border_color(if pal.dark {
                rgba_hex(0xFFFFFF, 0x1C)
            } else {
                rgba_hex(0x0F172A, 0x22)
            })
            .overflow_hidden()
            .opacity(0.55 + 0.45 * self.intro)
            .when(self.intro < 1.0, |this| this.top(px((1.0 - self.intro) * 6.0)))
            // header：标题 + 计数
            .child(
                div()
                    .h(px(40.))
                    .px(px(12.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink(pal))
                            .child(title),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(ink_muted(pal))
                            .child(count),
                    ),
            )
            // 检索行：空查询隐藏（对齐主弹窗 search_line）
            .when(!search.is_empty(), |this| {
                let tx_clear = self.evt_tx.clone();
                this.child(
                    div()
                        .h(px(FJ_SEARCH_H))
                        .px(px(10.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .w_full()
                                .h(px(30.))
                                .rounded(px(8.))
                                .bg(paint(pal.surface))
                                .border_1()
                                .border_color(rgba_hex(
                                    pal.border,
                                    if pal.dark { 0x40 } else { 0x66 },
                                ))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(ink(pal))
                                        .child(search.clone()),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .id("fj-search-clear")
                                        .cursor_pointer()
                                        .rounded(px(4.))
                                        .px(px(4.))
                                        .text_size(px(12.))
                                        .text_color(ink_muted(pal))
                                        .hover(|s| s.bg(rgba_hex(pal.mode, 0x14)))
                                        .child("×")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |_, _, cx| {
                                                let _ = tx_clear.send(
                                                    AppEvt::PluginEvt {
                                                        plugin: crate::plugin::FILEJUMP_ID,
                                                        payload: crate::plugin::PluginPayload::FjClearQuery,
                                                    },
                                                );
                                                cx.stop_propagation();
                                            },
                                        ),
                                ),
                        ),
                )
            })
            // 列表
            .child({
                let wheel_tx = self.evt_tx.clone();
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .px(px(8.))
                    .overflow_hidden()
                    .on_scroll_wheel(move |event: &ScrollEvent, _, cx| {
                        let dy = event.delta.pixel_delta(px(ROW_H)).y.as_f32();
                        // 滚轮向下 → 看更后面的行 → first_visible +
                        let steps = (-dy / ROW_H).round() as i32;
                        if steps != 0 {
                            let _ = wheel_tx.send(AppEvt::PluginEvt {
                                plugin: crate::plugin::FILEJUMP_ID,
                                payload: crate::plugin::PluginPayload::FjWheel(steps),
                            });
                        }
                        cx.stop_propagation();
                    })
                    .when(empty, |this| {
                        this.child(
                            div()
                                .h(px(ROW_H))
                                .px(px(12.))
                                .flex()
                                .items_center()
                                .text_size(px(11.))
                                .text_color(ink_muted(pal))
                                .child("没有匹配的文件夹"),
                        )
                    })
                    .children(rows)
            })
            // footer
            .child(
                div()
                    .h(px(32.))
                    .px(px(12.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgba_hex(pal.separator, 0xB0))
                    .text_size(px(10.))
                    .text_color(ink_muted(pal))
                    .child(hint),
            )
            // 行右键菜单（surface 卡 + hover 项，观感对齐主弹窗）
            .when(self.frame.menu_open, |this| {
                let tx_close = self.evt_tx.clone();
                let tx_reopen = self.evt_tx.clone();
                let tx_fav = self.evt_tx.clone();
                let tx_copy = self.evt_tx.clone();
                let is_fav = self.frame.menu_is_fav;
                let fv = self.frame.first_visible.max(0) as f32;
                let idx = self.frame.menu_index.max(0) as f32;
                let search_off = if search.is_empty() { 0.0 } else { FJ_SEARCH_H };
                let want = 40.0 + search_off + (idx - fv).max(0.0) * ROW_H + 4.0;
                let menu_h = 2.0 * 30.0 + 8.0 + 8.0;
                let top = want.clamp(8.0, (self.frame.win_h - menu_h - 36.0).max(8.0));
                this.child(
                    div()
                        .id("fj-menu-layer")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = tx_close.send(AppEvt::PluginEvt {
                                plugin: crate::plugin::FILEJUMP_ID,
                                payload: crate::plugin::PluginPayload::FjMenuClose,
                            });
                            cx.stop_propagation();
                        })
                        // 菜单开着时右击另一行：直接在该行重开（对齐主弹窗）。
                        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                            let y = event.position.y.as_f32();
                            let rel = ((y - 40.0 - search_off) / ROW_H).floor();
                            if rel >= 0.0 {
                                let idx = fv as i32 + rel as i32;
                                let _ = tx_reopen.send(AppEvt::PluginEvt {
                                    plugin: crate::plugin::FILEJUMP_ID,
                                    payload: crate::plugin::PluginPayload::FjMenuOpen(idx),
                                });
                            }
                            cx.stop_propagation();
                        })
                        // fj-menu-reopen
                        .child(
                            div().absolute().right(px(10.)).top(px(top)).w(px(150.))
                                .rounded(px(8.))
                                .bg(paint(pal.surface))
                                .border_1()
                                .border_color(rgba_hex(pal.border, 0x66))
                                .p(px(4.))
                                .flex().flex_col().gap(px(2.))
                                .child(
                                    div().h(px(30.)).px(px(10.)).rounded(px(6.))
                                        .flex().items_center()
                                        .text_size(px(11.5))
                                        .text_color(ink(pal))
                                        .hover(|s| s.bg(rgba_hex(pal.mode, 0x18)))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            let _ = tx_fav.send(AppEvt::PluginEvt {
                                                plugin: crate::plugin::FILEJUMP_ID,
                                                payload: crate::plugin::PluginPayload::FjToggleFav,
                                            });
                                            cx.stop_propagation();
                                        })
                                        .child(if is_fav { "取消收藏" } else { "收藏" }),
                                )
                                .child(
                                    div().h(px(30.)).px(px(10.)).rounded(px(6.))
                                        .flex().items_center()
                                        .text_size(px(11.5))
                                        .text_color(ink(pal))
                                        .hover(|s| s.bg(rgba_hex(pal.mode, 0x18)))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            let _ = tx_copy.send(AppEvt::PluginEvt {
                                                plugin: crate::plugin::FILEJUMP_ID,
                                                payload: crate::plugin::PluginPayload::FjCopyPath,
                                            });
                                            cx.stop_propagation();
                                        })
                                        .child("复制路径"),
                                ),
                        ),
                )
            });
        shell
    }
}

#[cfg(windows)]
fn show_floating(raw: isize, dark: bool, glass: bool, x: i32, y: i32, w: f32, h: f32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowLongW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOSIZE, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let drop = (0x00C0_0000i32)
            | (0x0004_0000i32)
            | (0x0008_0000i32)
            | (0x0002_0000i32)
            | (0x0001_0000i32);
        let _ = SetWindowLongW(hwnd, GWL_STYLE, style & !drop);
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let add = (WS_EX_TOOLWINDOW.0
            | WS_EX_TOPMOST.0
            | WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_NOACTIVATE.0) as isize;
        let _ = SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (cur | add) & !(WS_EX_APPWINDOW.0 as isize),
        );
        let dark_attr: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark_attr as *const _ as *const _,
            std::mem::size_of_val(&dark_attr) as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
    apply_window_acrylic(raw, dark, glass);
    crate::win_popup::resize_hwnd(raw, w, h);
    // hide 时清过 0：每次显示都恢复，停靠跟随/拖动才知道往哪挪。
    crate::mouse_hook::FJ_HWND.store(raw, std::sync::atomic::Ordering::SeqCst);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    // 停靠跟随用物理矩形自检一次（部分宿主改窗口后 DWM 延迟刷新）。
    #[cfg(windows)]
    {
        let mut rc = RECT::default();
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc) };
        let _ = (rc.left, rc.top);
    }
}

#[cfg(not(windows))]
fn show_floating(
    _raw: isize,
    _dark: bool,
    _glass: bool,
    _x: i32,
    _y: i32,
    _w: f32,
    _h: f32,
) {
}

#[cfg(windows)]
fn hide_floating(raw: isize) {
    if raw == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut std::ffi::c_void), SW_HIDE);
    }
}

#[cfg(not(windows))]
fn hide_floating(_raw: isize) {}