//! 内容区横向分段控件，以及顶栏导航共用的指针跟踪与透镜绘制。
use crate::{control::Control, motion, motion::MotionExt, ui};
use gpui_kit::{component::h_flex, prelude::*, *};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Instant};

const PADDING: f32 = 2.0;
/// 透镜模式的轨道内边距，对应原版 `.subTabs { padding: 3px }`。
pub(crate) const LENS_PADDING: f32 = 3.0;
pub(crate) const LENS_GAP: f32 = 4.0;
/// 浮起后透镜内容的放大倍数（原版 `LENS_MAGNIFY`）。
const LENS_MAGNIFY: f32 = 1.08;
const DRAG_THRESHOLD: f32 = 6.0;

#[derive(Clone, Copy)]
pub(crate) enum SegmentIcon {
    Glyph(&'static str),
    Brand(&'static str),
}

pub(crate) struct SegmentItem {
    pub id: ElementId,
    pub label: SharedString,
    pub icon: Option<SegmentIcon>,
    pub tooltip: Option<SharedString>,
    pub disabled: bool,
    pub muted: bool,
    pub pending: bool,
}

impl SegmentItem {
    pub(crate) fn text(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            tooltip: None,
            disabled: false,
            muted: false,
            pending: false,
        }
    }
}

/// 共用资料库的分段外观。调用处只提供选项、宽度、当前值和选择动作。
pub(crate) fn segmented_choice(
    id: &'static str,
    selected: Option<usize>,
    width: f32,
    items: impl IntoIterator<Item = SegmentItem>,
    select: impl Fn(&usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let palette = ui::palette(cx);
    let items: Vec<_> = items.into_iter().collect();
    if items.is_empty() {
        return div().into_any_element();
    }
    let has_icons = items.iter().any(|item| item.icon.is_some());
    let stacks_labels = palette.liquid
        && items
            .iter()
            .any(|item| item.icon.is_some() && !item.label.is_empty());
    let height = if stacks_labels {
        47.0
    } else if has_icons {
        30.0
    } else {
        28.0
    };
    let track = h_flex()
        .flex_shrink_0()
        .bg(palette.fill)
        .when_else(
            palette.liquid,
            |track| {
                track
                    .p(px(LENS_PADDING))
                    .gap(px(LENS_GAP))
                    .rounded_full()
                    .border_1()
                    .border_color(palette.separator)
            },
            |track| track.p(px(PADDING)).rounded(px(8.0)),
        )
        .when(palette.frosted, |track| {
            ui::frosted_surface(track, &palette, 999.0, palette.glass).border_0()
        });
    let buttons = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let active = selected == Some(index);
            let name = if item.label.is_empty() {
                item.tooltip.clone().unwrap_or_default()
            } else {
                item.label.clone()
            };
            Control::new(item.id.clone(), cx)
                .w(px(width))
                .h(px(height))
                .p_0()
                .flex_shrink_0()
                .rounded(px(if palette.liquid || palette.frosted {
                    height / 2.0
                } else {
                    6.0
                }))
                .accessibility_label(name)
                .when_some(item.tooltip.clone(), |button, tip| button.tooltip(tip))
                .disabled(item.disabled)
                .toggled(active)
                .when_else(
                    palette.liquid,
                    |button| button.surface(transparent_black(), transparent_black()),
                    |button| {
                        button
                            .when(item.icon.is_some() && !item.label.is_empty(), |button| {
                                button.px(px(6.0))
                            })
                            .when(active && !palette.frosted, |button| {
                                button.surface(palette.hover.opacity(0.5), palette.pressed)
                            })
                            .foreground(if active {
                                palette.text
                            } else {
                                palette.secondary
                            })
                            .hover_foreground(palette.text)
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .when(!item.label.is_empty(), |button| {
                                button.label(item.label.clone())
                            })
                            .when_some(item.icon, |button, icon| {
                                let glyph = match icon {
                                    SegmentIcon::Glyph(path) => {
                                        ui::glyph(path, 14.0).into_any_element()
                                    }
                                    SegmentIcon::Brand(path) => {
                                        img(path).size(px(18.0)).rounded_full().into_any_element()
                                    }
                                };
                                button.leading(
                                    div()
                                        .opacity(if item.muted { 0.35 } else { 1.0 })
                                        .child(glyph),
                                )
                            })
                    },
                )
                .when(item.pending, |button| {
                    button.child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .right(px(6.0))
                            .size(px(4.0))
                            .rounded_full()
                            .bg(palette.secondary)
                            .pulse("segment-pending"),
                    )
                })
        })
        .collect();
    // 禁用项同样拦住拖动和方向键，避免绕开按钮的禁用态。
    let enabled: Vec<_> = items.iter().map(|item| !item.disabled).collect();
    SegmentStrip {
        id,
        track,
        width,
        selected,
        palette,
        buttons,
        lens: palette.liquid.then_some(LensContent::new(
            items,
            height,
            if stacks_labels { 11.0 } else { 13.0 },
        )),
        select: move |index: &usize, window: &mut Window, cx: &mut App| {
            if enabled.get(*index) == Some(&true) {
                select(index, window, cx);
            }
        },
    }
    .into_any_element()
}

#[derive(Clone, Copy)]
struct Grip {
    start: Point<Pixels>,
    pointer: Point<Pixels>,
    track_left: Pixels,
    grab_offset: Pixels,
    started: Instant,
    on_selection: bool,
    drag: Option<f32>,
}

struct Pointer {
    grip: Option<Grip>,
    suppress_click: bool,
    /// 透镜模式下指针悬停的标签：原标签由独立图层绘制，悬停提亮要自己跟踪。
    hover: Option<usize>,
    _activation: Subscription,
}

impl Pointer {
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.grip.take().is_some() {
            self.suppress_click = true;
            cx.notify();
        }
    }
}

#[derive(IntoElement)]
pub(crate) struct SegmentStrip<F: Fn(&usize, &mut Window, &mut App) + 'static> {
    pub id: &'static str,
    pub track: Div,
    pub width: f32,
    pub selected: Option<usize>,
    pub palette: ui::Palette,
    pub buttons: Vec<Control>,
    /// 流体玻璃下按透镜轮廓重绘标签；普通外观由按钮绘制标签。
    pub lens: Option<LensContent>,
    pub select: F,
}

/// 透镜内重绘的标签：与真实按钮同布局，统一用强调色，供放大与边缘色散使用。
pub(crate) struct LensContent {
    items: Vec<SegmentItem>,
    /// 单个标签的高度（不含轨道内边距）。
    height: f32,
    font: f32,
}

impl LensContent {
    pub(crate) fn new(items: Vec<SegmentItem>, height: f32, font: f32) -> Self {
        Self {
            items,
            height,
            font,
        }
    }
}

impl<F: Fn(&usize, &mut Window, &mut App) + 'static> RenderOnce for SegmentStrip<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            track,
            width,
            selected,
            palette,
            buttons,
            lens: content,
            select,
        } = self;
        let last = buttons.len().saturating_sub(1);
        let state =
            window.use_keyed_state((ElementId::from(id), "pointer"), cx, |window, cx| Pointer {
                grip: None,
                suppress_click: false,
                hover: None,
                _activation: cx.observe_window_activation(
                    window,
                    |state: &mut Pointer, window, cx| {
                        if !window.is_window_active() {
                            state.cancel(cx);
                        }
                    },
                ),
            });
        let grip = state.read(cx).grip;
        let drag = grip.and_then(|grip| grip.drag);
        let lens_mode = palette.liquid && content.is_some();
        let pad = if lens_mode { LENS_PADDING } else { PADDING };
        let stride = width + if lens_mode { LENS_GAP } else { 0.0 };
        let target = drag.unwrap_or(selected.unwrap_or(0) as f32 * stride);
        let preview = drag.map(|left| (left / stride).round() as usize);
        let lens = motion::navigation_lens(
            id,
            motion::LensSlot {
                width,
                height: content.as_ref().map_or(0.0, |content| content.height),
                pad,
            },
            target,
            lens_mode,
            grip.map(|grip| motion::NavigationGrip {
                started: grip.started,
                on_selection: grip.on_selection,
                dragging: drag.is_some(),
                pointer_x: f32::from(grip.pointer.x - grip.track_left) - pad,
                offset_y: f32::from(grip.pointer.y - grip.start.y),
            }),
            window,
            cx,
        );
        let visible = selected.is_some() || drag.is_some();
        let indicator = (visible && !lens_mode).then(|| {
            div()
                .id((id, 0u32))
                .test_support()
                .absolute()
                .left(px(pad + lens.left))
                .top(px(lens.inset))
                .bottom(px(lens.inset))
                .w(px(lens.width))
                .rounded(px(8.0))
                .when_else(
                    palette.frosted,
                    |indicator| ui::frosted_indicator(indicator, &palette),
                    |indicator| {
                        indicator.bg(if palette.dark {
                            rgba(0xffffff24).into()
                        } else {
                            palette.content
                        })
                    },
                )
        });
        let hover = state.read(cx).hover;
        let lens_marker = content
            .as_ref()
            .filter(|_| lens_mode && visible)
            .map(|content| {
                div()
                    .id((id, 0u32))
                    .test_support()
                    .absolute()
                    .left(px(pad + lens.left))
                    .top(px(lens.inset))
                    .w(px(lens.width))
                    .h(px(content.height + 2.0 * (pad - lens.inset)))
            });
        let lens_layer = content.filter(|_| lens_mode).map(|content| {
            let brand_icons = content
                .items
                .iter()
                .map(|item| match item.icon {
                    Some(SegmentIcon::Brand(path)) => window
                        .use_asset::<ImgResourceLoader>(&Resource::Embedded(path.into()), cx)
                        .and_then(Result::ok),
                    _ => None,
                })
                .collect();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    LensPaint {
                        content,
                        brand_icons,
                        track: bounds,
                        lens: visible.then_some(lens),
                        width,
                        stride,
                        pad,
                        hover,
                        palette,
                    }
                    .paint(window, cx);
                },
            )
            .absolute()
            .inset_0()
        });

        let track_left = Rc::new(Cell::new(px(0.0)));
        let down = state.clone();
        let down_origin = track_left.clone();
        let move_state = state.clone();
        let up_state = state.clone();
        let cancel = state.clone();
        let hover_state = state.clone();
        let select = Rc::new(select);
        let release_select = select.clone();
        let key_select = select.clone();
        track
            .id(id)
            .relative()
            .when(lens_mode || drag.is_some(), |track| {
                track.cursor(if drag.is_some() {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::PointingHand
                })
            })
            .capture_any_mouse_down(move |event, _, cx| {
                if event.button == MouseButton::Left {
                    let x = event.position.x;
                    let item = segment_position(x, down_origin.get(), pad, width, stride, last).1;
                    down.update(cx, |state, cx| {
                        state.suppress_click = false;
                        state.grip = Some(Grip {
                            start: event.position,
                            pointer: event.position,
                            grab_offset: if lens_mode && selected == Some(item) {
                                x - down_origin.get() - px(pad + item as f32 * stride + width / 2.0)
                            } else {
                                px(0.0)
                            },
                            track_left: down_origin.get(),
                            started: cx.background_executor().now(),
                            on_selection: selected == Some(item),
                            drag: None,
                        });
                        cx.notify();
                    });
                }
            })
            .capture_key_down(move |event, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let next = match event.keystroke.key.as_str() {
                    "escape" if cancel.read(cx).grip.is_some() => {
                        cancel.update(cx, Pointer::cancel);
                        cx.stop_propagation();
                        return;
                    }
                    "left" => {
                        selected.map_or(last, |index| if index == 0 { last } else { index - 1 })
                    }
                    "right" => selected.map_or(0, |index| (index + 1) % (last + 1)),
                    "home" => 0,
                    "end" => last,
                    _ => return,
                };
                key_select(&next, window, cx);
                cx.stop_propagation();
            })
            .child(
                canvas(
                    move |bounds, _, _| track_left.set(bounds.left()),
                    move |bounds, _, window, _| {
                        let move_state = move_state.clone();
                        let up_state = up_state.clone();
                        let release_select = release_select.clone();
                        let left = bounds.left();
                        if lens_mode {
                            let hover_state = hover_state.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let next = bounds.contains(&event.position).then(|| {
                                    segment_position(
                                        event.position.x,
                                        left,
                                        pad,
                                        width,
                                        stride,
                                        last,
                                    )
                                    .1
                                });
                                if hover_state.read(cx).hover != next {
                                    hover_state.update(cx, |state, cx| {
                                        state.hover = next;
                                        cx.notify();
                                    });
                                }
                            });
                        }
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture || move_state.read(cx).grip.is_none()
                            {
                                return;
                            }
                            move_state.update(cx, |state, cx| {
                                if !event.dragging() {
                                    state.cancel(cx);
                                    return;
                                }
                                let Some(grip) = &mut state.grip else { return };
                                let x = event.position.x;
                                if grip.drag.is_some()
                                    || f32::from((x - grip.start.x).abs()) >= DRAG_THRESHOLD
                                {
                                    grip.drag = Some(
                                        segment_position(
                                            x - grip.grab_offset,
                                            left,
                                            pad,
                                            width,
                                            stride,
                                            last,
                                        )
                                        .0,
                                    );
                                }
                                if grip.drag.is_some() || lens_mode {
                                    grip.pointer = event.position;
                                    grip.track_left = left;
                                    cx.notify();
                                }
                            });
                        });
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture
                                || event.button != MouseButton::Left
                                || up_state.read(cx).grip.is_none()
                            {
                                return;
                            }
                            let released = up_state.update(cx, |state, cx| {
                                let grip = state.grip.take().unwrap();
                                let dragged = grip.drag.is_some()
                                    || f32::from((event.position.x - grip.start.x).abs())
                                        >= DRAG_THRESHOLD;
                                let commit =
                                    dragged || (lens_mode && bounds.contains(&event.position));
                                state.suppress_click = commit;
                                cx.notify();
                                commit.then_some(if dragged {
                                    event.position.x - grip.grab_offset
                                } else {
                                    event.position.x
                                })
                            });
                            if let Some(x) = released {
                                let (_, index) =
                                    segment_position(x, left, pad, width, stride, last);
                                release_select(&index, window, cx);
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(indicator)
            .children(buttons.into_iter().enumerate().map(|(index, button)| {
                let select = select.clone();
                let state = state.clone();
                button
                    .when(preview.is_some() && !lens_mode, |button| {
                        button.foreground(if preview == Some(index) {
                            palette.text
                        } else {
                            palette.secondary
                        })
                    })
                    .on_click(move |event, window, cx| {
                        if !matches!(event, ClickEvent::Mouse(_)) || !state.read(cx).suppress_click
                        {
                            select(&index, window, cx);
                        }
                    })
            }))
            .children(lens_marker)
            .children(lens_layer)
    }
}

fn segment_position(
    x: Pixels,
    origin: Pixels,
    pad: f32,
    width: f32,
    stride: f32,
    last: usize,
) -> (f32, usize) {
    let left = (f32::from(x - origin) - pad - width / 2.0).clamp(0.0, last as f32 * stride);
    (left, (left / stride).round() as usize)
}

struct LensPaint {
    content: LensContent,
    brand_icons: Vec<Option<Arc<RenderImage>>>,
    track: Bounds<Pixels>,
    lens: Option<motion::NavigationLens>,
    width: f32,
    stride: f32,
    pad: f32,
    hover: Option<usize>,
    palette: ui::Palette,
}

enum PaintedIcon {
    Glyph(SharedString),
    Brand(Arc<RenderImage>),
}

struct TabLabel {
    center: Point<Pixels>,
    icon: Option<PaintedIcon>,
    color: Hsla,
    line: Option<ShapedLine>,
    line_height: Pixels,
    icon_size: Pixels,
    muted: bool,
}

impl TabLabel {
    fn paint(&self, clip: Bounds<Pixels>, bend: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let center = self.center + bend;
        let icon = self.icon.as_ref().map(|icon| {
            let top = if self.line.is_some() {
                (self.icon_size + self.line_height + px(2.0)) / 2.0
            } else {
                self.icon_size / 2.0
            };
            let bounds = Bounds::new(
                center - point(self.icon_size / 2.0, top),
                size(self.icon_size, self.icon_size),
            );
            (icon, bounds)
        });
        let text = self.line.as_ref().map(|line| {
            let y = if icon.is_some() {
                (self.icon_size + px(2.0) - self.line_height) / 2.0
            } else {
                -self.line_height / 2.0
            };
            let origin = center + point(-line.width() / 2.0, y);
            (
                line,
                Bounds::new(origin, size(line.width(), self.line_height)),
            )
        });
        let icon = icon.filter(|(_, bounds)| clip.intersects(bounds));
        let text = text.filter(|(_, bounds)| clip.intersects(bounds));
        if icon.is_none() && text.is_none() {
            return;
        }
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            match icon {
                Some((PaintedIcon::Glyph(path), bounds)) => {
                    let _ = window.paint_svg(
                        bounds,
                        path.clone(),
                        None,
                        TransformationMatrix::unit(),
                        self.color.opacity(if self.muted { 0.35 } else { 1.0 }),
                        cx,
                    );
                }
                Some((PaintedIcon::Brand(image), bounds)) => {
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        (self.icon_size / 2.0).into(),
                        image.clone(),
                        0,
                        self.muted,
                    );
                }
                None => {}
            }
            if let Some((line, bounds)) = text {
                let _ = line.paint(
                    bounds.origin,
                    self.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        });
    }
}

impl LensPaint {
    fn labels(&self, refraction: Option<(Point<Pixels>, f32)>, window: &Window) -> Vec<TabLabel> {
        let mut font = window.text_style().font();
        font.weight = FontWeight::MEDIUM;
        let zoom = refraction.map_or(1.0, |(_, zoom)| zoom);
        self.content
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let color = if refraction.is_some() {
                    self.palette.accent
                } else if self.hover == Some(index) {
                    self.palette.text
                } else {
                    self.palette.secondary
                };
                let center = self.track.origin
                    + point(
                        px(self.pad + self.width / 2.0 + index as f32 * self.stride),
                        px(self.pad + self.content.height / 2.0 + 0.5),
                    );
                let center =
                    refraction.map_or(center, |(origin, _)| origin + (center - origin) * zoom);
                let icon = match item.icon {
                    Some(SegmentIcon::Glyph(path)) => Some(PaintedIcon::Glyph(path.into())),
                    Some(SegmentIcon::Brand(_)) => {
                        self.brand_icons[index].clone().map(PaintedIcon::Brand)
                    }
                    None => None,
                };
                let color = if item.disabled {
                    color.opacity(0.45)
                } else {
                    color
                };
                let line = (!item.label.is_empty()).then(|| {
                    window.text_system().shape_line(
                        item.label.clone(),
                        px(self.content.font * zoom),
                        &[TextRun {
                            len: item.label.len(),
                            color,
                            font: font.clone(),
                            ..Default::default()
                        }],
                        None,
                    )
                });
                TabLabel {
                    center,
                    icon,
                    color,
                    line,
                    line_height: px((self.content.font + 3.0) * zoom),
                    icon_size: px(20.0 * zoom),
                    muted: item.muted,
                }
            })
            .collect()
    }

    fn paint(self, window: &mut Window, cx: &mut App) {
        let mut plain = self.labels(None, window);
        let paint_labels =
            |labels: &[TabLabel], clip: Bounds<Pixels>, bend, window: &mut Window, cx: &mut App| {
                if clip.size.width > px(0.0) && clip.size.height > px(0.0) {
                    for label in labels {
                        label.paint(clip, bend, window, cx);
                    }
                }
            };
        let zero = point(px(0.0), px(0.0));
        let Some(lens) = self.lens else {
            paint_labels(&plain, self.track, zero, window, cx);
            return;
        };
        let shape = LensShape {
            bounds: Bounds::new(
                self.track.origin + point(px(self.pad + lens.left), px(lens.inset)),
                size(
                    px(lens.width),
                    px(self.content.height + 2.0 * (self.pad - lens.inset)),
                ),
            ),
            flow: lens.flow,
        };
        // 量化放大档位，避免连续浮起期间给字形图集留下每一帧的独立尺寸。
        let zoom = 1.0 + (lens.lift * 12.0).round() / 12.0 * (LENS_MAGNIFY - 1.0);
        let refracted = self.labels(Some((shape.bounds.center(), zoom)), window);
        shape.paint_glass(lens.lift, self.palette, window);
        // 远离透镜的标签整块绘制一次，只有与透镜可能相交的标签走分带裁切。
        let flow_margin = px(5.0);
        plain.retain(|label| {
            let text_width = label.line.as_ref().map_or(px(0.0), ShapedLine::width);
            let half_width = text_width.max(label.icon_size) / 2.0;
            let overlaps = label.center.x + half_width >= shape.bounds.left() - flow_margin
                && label.center.x - half_width <= shape.bounds.right() + flow_margin;
            if !overlaps {
                label.paint(self.track, zero, window, cx);
            }
            overlaps
        });
        let height = f32::from(shape.bounds.size.height);
        let bezel = height * (0.10 + 0.12 * lens.lift);
        let depth = height * (0.04 + 0.05 * lens.lift);
        let scale = window.scale_factor();
        let snap = |value: Pixels| px((f32::from(value) * scale).round() / scale);
        let left = snap(shape.bounds.left());
        let right = snap(shape.bounds.right());
        let top = self.track.top().min(shape.bounds.top());
        let bottom = self.track.bottom().max(shape.bounds.bottom());
        // GPUI 将遮罩向外取整。共享边界先对齐同一设备像素，防止相邻切片
        // 在一个像素内重复绘制不同位置的字形。
        let rect = |x, y, end_x, end_y| {
            Bounds::from_corners(point(snap(x), snap(y)), point(snap(end_x), snap(end_y)))
        };
        for clip in [
            rect(self.track.left(), top, left, bottom),
            rect(right, top, self.track.right(), bottom),
        ] {
            paint_labels(&plain, clip, zero, window, cx);
        }
        // 各纵切片共用轮廓截面。倒角分层向内减弱折射，中心保持等比放大。
        let mut x = left;
        while x < right {
            let next = (x + px(3.0 / scale)).min(right);
            let mid = (x + next) / 2.0;
            let draw = |labels, y, end_y, bend, window: &mut Window, cx: &mut App| {
                paint_labels(labels, rect(x, y, next, end_y), bend, window, cx);
            };
            if let Some((mut upper, mut lower)) = shape.span(mid, 0.0) {
                draw(&plain, top, upper, zero, window, cx);
                draw(&plain, lower, bottom, zero, window, cx);
                for layer in 0..3 {
                    let t = (layer as f32 + 0.5) / 3.0;
                    let bend = depth * (1.0 - t * t * (3.0 - 2.0 * t));
                    let inner = shape.span(mid, bezel * (layer + 1) as f32 / 3.0);
                    let center = (upper + lower) / 2.0;
                    let (inner_top, inner_bottom) = inner.unwrap_or((center, center));
                    let offset = |y| shape.normal_offset(mid, y, bend);
                    draw(
                        &refracted,
                        upper,
                        inner_top,
                        offset((upper + inner_top) / 2.0),
                        window,
                        cx,
                    );
                    draw(
                        &refracted,
                        inner_bottom,
                        lower,
                        offset((inner_bottom + lower) / 2.0),
                        window,
                        cx,
                    );
                    upper = inner_top;
                    lower = inner_bottom;
                    if inner.is_none() {
                        break;
                    }
                }
                draw(&refracted, upper, lower, zero, window, cx);
            } else {
                draw(&plain, top, bottom, zero, window, cx);
            }
            x = next;
        }
        shape.paint_rim(window);
    }
}

struct LensShape {
    bounds: Bounds<Pixels>,
    flow: Point<f32>,
}

impl LensShape {
    // 按横坐标求上下边。牵拉让上、下缘产生不同的起伏，各层倒角沿同一形变收缩。
    fn span(&self, x: Pixels, inset: f32) -> Option<(Pixels, Pixels)> {
        let half_w = f32::from(self.bounds.size.width) * 0.5;
        let half_h = f32::from(self.bounds.size.height) * 0.5;
        let grip = self.flow.x.abs().max(self.flow.y.abs()).min(1.0);
        let dx = f32::from(x - self.bounds.center().x) / (1.0 - 3.0 * grip / half_w);
        if dx.abs() > half_w - inset + 0.001 {
            return None;
        }
        let radius = half_h.min(half_w) - inset;
        let corner = (dx.abs() - (half_w - inset - radius)).max(0.0);
        let extent = half_h - inset - radius + (radius * radius - corner * corner).max(0.0).sqrt();
        let u = dx / half_w;
        let edge = |y: f32| {
            let v = y / half_h;
            let ripple = self.flow.y * (3.2 * u - 0.7 * v).sin()
                + 0.35 * self.flow.x * (1.7 * u + 2.1 * v).sin();
            self.bounds.center().y + px(y * (1.0 - 3.0 * grip / half_h) + 2.2 * ripple)
        };
        Some((edge(-extent), edge(extent)))
    }

    fn normal_offset(&self, x: Pixels, y: Pixels, depth: f32) -> Point<Pixels> {
        let center = self.bounds.center();
        let dx = f32::from(x - center.x);
        let dy = f32::from(y - center.y);
        let straight = f32::from(self.bounds.size.width - self.bounds.size.height).max(0.0) / 2.0;
        let nx = dx - dx.clamp(-straight, straight);
        let length = nx.hypot(dy).max(0.001);
        point(px(depth * nx / length), px(depth * dy / length))
    }

    fn trace(&self, mut path: PathBuilder) -> Option<Path<Pixels>> {
        // 余弦分布在两个圆端加密采样，避免端部出现折角。
        let half = self.bounds.size.width / 2.0;
        let shrink = self.flow.x.abs().max(self.flow.y.abs()).min(1.0) * 3.0;
        let edge = |i: usize| {
            let phase = i as f32 * std::f32::consts::PI / 48.0;
            let x = self.bounds.center().x - (half - px(shrink)) * phase.cos();
            let (upper, lower) = self.span(x, 0.0)?;
            Some((point(x, upper), point(x, lower)))
        };
        path.move_to(edge(0)?.0);
        for i in 1..=48 {
            path.line_to(edge(i)?.0);
        }
        for i in (0..=48).rev() {
            path.line_to(edge(i)?.1);
        }
        path.close();
        path.build().ok()
    }

    fn paint_glass(&self, lift: f32, p: ui::Palette, window: &mut Window) {
        let radius = self.bounds.size.height.min(self.bounds.size.width) / 2.0;
        window.paint_drop_shadows(
            self.bounds,
            radius.into(),
            &[
                BoxShadow::new(
                    px(0.0),
                    px(2.0),
                    Hsla::from(rgba(0x000000ff)).opacity(if p.dark { 0.21 } else { 0.10 }),
                )
                .blur_radius(px(7.0))
                .spread_radius(px(-1.0)),
                BoxShadow::new(
                    px(0.0),
                    px(6.0),
                    Hsla::from(rgba(0x000000ff)).opacity(lift * if p.dark { 0.25 } else { 0.15 }),
                )
                .blur_radius(px(17.0))
                .spread_radius(px(-3.0)),
            ],
        );
        if let Some(surface) = self.trace(PathBuilder::fill()) {
            let white = Hsla::from(rgba(0xffffffff));
            window.paint_path(
                surface,
                linear_gradient(
                    180.0,
                    linear_color_stop(white.opacity(if p.dark { 0.035 } else { 0.09 }), 0.0),
                    linear_color_stop(white.opacity(0.01), 1.0),
                ),
            );
        }
    }

    fn paint_rim(&self, window: &mut Window) {
        let white = Hsla::from(rgba(0xffffffff));
        let middle = 0.45;
        let split = self.bounds.top() + self.bounds.size.height * middle;
        let margin = px(2.0);
        for (y, end, start_alpha, end_alpha, start_stop, end_stop) in [
            (self.bounds.top() - margin, split, 0.5, 0.06, 0.0, middle),
            (split, self.bounds.bottom() + margin, 0.06, 0.2, middle, 1.0),
        ] {
            if let Some(rim) = self.trace(PathBuilder::stroke(px(1.0))) {
                let clip = Bounds::new(
                    point(self.bounds.left() - margin, y),
                    size(self.bounds.size.width + margin * 2.0, end - y),
                );
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    window.paint_path(
                        rim,
                        linear_gradient(
                            180.0,
                            linear_color_stop(white.opacity(start_alpha), start_stop),
                            linear_color_stop(white.opacity(end_alpha), end_stop),
                        ),
                    );
                });
            }
        }
    }
}
