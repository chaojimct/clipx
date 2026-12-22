//! 可选中、可复制的富文本元素：`StyledText` + `HighlightStyle` 行内样式，
//! 同时把每一段文本注册为窗口级 `TextSelection` 的参与者。
//!
//! `gpui-base` 自带的 `SelectableText` 只支持纯文本（无行内样式）；文档预览
//! 需要保留标题/粗体/斜体/颜色/命中高亮，所以这里复用同一套窗口选区机制，
//! 只把底层的 `StyledText` 换成带 highlights 的版本。相邻段落/单元格各自是
//! 独立参与者，通过 `document_order` 排阅读序，跨块拖选时窗口选区会按顺序
//! 拼接文本。

use std::ops::Range;

use gpui_kit::base::{TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};
use gpui_kit::*;

/// 文档里的一段可选中富文本。
pub struct SelectableStyledText {
    id: ElementId,
    text: SharedString,
    styled_text: StyledText,
    document_order: u64,
    selection_color: Option<Hsla>,
}

impl SelectableStyledText {
    /// 创建一段可选中文本。`highlights` 为字节区间 → 行内样式（粗体/斜体/颜色/底色）。
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        document_order: u64,
    ) -> Self {
        let text: SharedString = text.into();
        let styled_text = if highlights.is_empty() {
            StyledText::new(text.clone())
        } else {
            StyledText::new(text.clone()).with_highlights(highlights)
        };
        Self {
            id: id.into(),
            text,
            styled_text,
            document_order,
            selection_color: None,
        }
    }

    /// 覆盖选区底色（默认取 gpui-base 主题的 `selection` token）。
    pub fn selection_color(mut self, color: Hsla) -> Self {
        self.selection_color = Some(color);
        self
    }

    fn paint_selection(
        layout: &TextLayout,
        range: Range<usize>,
        color: Hsla,
        window: &mut Window,
    ) {
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            return;
        };
        for bounds in selection_quad_bounds(start, end, layout.bounds(), layout.line_height()) {
            window.paint_quad(PaintQuad {
                bounds,
                background: color.into(),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::default(),
            });
        }
    }
}

fn selection_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }
    let (start, end) = if start.y < end.y {
        (start, end)
    } else {
        (end, start)
    };
    let mut quads = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    quads
}

impl IntoElement for SelectableStyledText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableStyledText {
    type RequestLayoutState = TextSelectionHandle;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // 选区拖拽只更新 handle 内部快照，不会自行安排新帧；必须持有
        // `refresh_window_on_change` 订阅，拖选时窗口才会实时重绘选区高亮
        // （否则要等到滚动等其它重绘才显示选区）。与 gpui-base 的
        // `SelectableText` 自带本地选区路径保持同一做法。
        struct OwnedSelection {
            handle: TextSelectionHandle,
            _refresh: Subscription,
        }
        let handle = window.with_element_state(
            global_id.expect("SelectableStyledText must have a stable element id"),
            |retained: Option<OwnedSelection>, window| {
                let retained = retained.unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new(self.text.clone(), cx);
                    let refresh = handle.refresh_window_on_change(window, cx);
                    OwnedSelection {
                        handle,
                        _refresh: refresh,
                    }
                });
                (retained.handle.clone(), retained)
            },
        );
        handle.set_fallback_copy_text(self.text.to_string(), cx);
        let (layout_id, ()) =
            self.styled_text
                .request_layout(global_id, inspector_id, window, cx);
        (layout_id, handle)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_document_order(self.document_order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(handle, window, cx);
        handle.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        handle: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();
        let projection = handle.update_runs(
            &[
                TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                    .with_document_order(self.document_order),
            ],
            cx,
        );
        let color = self
            .selection_color
            .unwrap_or_else(|| gpui_kit::base::Theme::global(cx).tokens.colors.selection);
        for range in projection.ranges().iter().flatten().cloned() {
            Self::paint_selection(&layout, range, color, window);
        }
        self.styled_text.paint(
            global_id,
            inspector_id,
            bounds,
            &mut (),
            &mut (),
            window,
            cx,
        );
    }
}