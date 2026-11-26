//! 探索页展示汽水偏好与场景。浏览只请求模式列表，点选才替换当前队列。
use crate::segment_strip::{SegmentIcon, SegmentItem, segmented_choice};
use crate::*;
use providers::qishui::{self, ListeningMode};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct ModePage {
    modes: Vec<ListeningMode>,
    expanded: bool,
    scroll: ScrollHandle,
    preview_scroll: Point<Pixels>,
    drag: Option<SceneReorder>,
    landing: Option<motion::SceneLanding>,
    catalog: Option<Task<()>>,
    catalog_error: Option<String>,
    loading: Option<(String, Task<()>)>,
    error: Option<String>,
}

const PREVIEW_COUNT: usize = 4;
const PREFERENCE_WIDTH: f32 = 78.0;
const CARD_GAP: f32 = 12.0;
const SCENE_HEIGHT: f32 = 108.0;
const QISHUI_LIME: u32 = 0xd8f653;
const QISHUI_INK: u32 = 0x222908;

pub(super) fn qishui_action(
    id: &'static str,
    label: &'static str,
    p: &ui::Palette,
    cx: &App,
) -> Control {
    ui::push_button(id, label, true, cx)
        .h(px(34.0))
        .rounded_full()
        .when(!p.contrast && !p.frosted, |button| {
            let ink = rgb(QISHUI_INK).into();
            button
                .bg(rgb(QISHUI_LIME))
                .foreground(ink)
                .surface(ink.opacity(0.12), ink.opacity(0.24))
        })
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct SceneOrder {
    pub(crate) order: Arc<Vec<u16>>,
    pub(crate) pinned: Arc<Vec<u16>>,
}

impl Global for SceneOrder {}

impl SceneOrder {
    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    fn rank(&self, id: u16) -> (bool, usize) {
        if let Some(index) = self.pinned.iter().position(|&pin| pin == id) {
            (false, index)
        } else {
            (
                true,
                self.order
                    .iter()
                    .position(|&item| item == id)
                    .unwrap_or(usize::MAX),
            )
        }
    }

    fn toggle_pin(&mut self, id: u16) {
        let pins = Arc::make_mut(&mut self.pinned);
        if let Some(index) = pins.iter().position(|&item| item == id) {
            pins.remove(index);
        } else {
            pins.insert(0, id);
        }
    }

    fn can_reorder(&self, id: u16, target: u16) -> bool {
        id != target && self.pinned.contains(&id) == self.pinned.contains(&target)
    }

    fn move_to(&mut self, id: u16, target: u16, side: DropSide, modes: &[ListeningMode]) -> bool {
        if !self.can_reorder(id, target) {
            return false;
        }
        let mut ids: Vec<u16> = modes
            .iter()
            .filter_map(|mode| mode.id.parse().ok())
            .collect();
        let mut seen: HashSet<_> = ids.iter().copied().collect();
        if !seen.contains(&id) || !seen.contains(&target) {
            return false;
        }
        // 目录可能临时缺少某些场景，重新排序时保留它们的位置及置顶状态。
        ids.extend(
            self.order
                .iter()
                .chain(self.pinned.iter())
                .copied()
                .filter(|&item| seen.insert(item)),
        );
        ids.sort_by_key(|&item| self.rank(item));
        let (Some(from), Some(target_index)) = (
            ids.iter().position(|&item| item == id),
            ids.iter().position(|&item| item == target),
        ) else {
            return false;
        };
        let slot = target_index + usize::from(side == DropSide::After);
        let to = slot - usize::from(from < slot);
        if from == to {
            return false;
        }
        ids.remove(from);
        ids.insert(to, id);
        if self.pinned.contains(&id) {
            self.pinned = Arc::new(
                ids.iter()
                    .copied()
                    .filter(|item| self.pinned.contains(item))
                    .collect(),
            );
        }
        self.order = Arc::new(ids);
        true
    }

    fn save(self, cx: &mut App) {
        cx.set_global(self);
        cx.refresh_windows();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DropSide {
    Before,
    After,
}

#[derive(Clone, Copy)]
struct SceneGrid {
    columns: usize,
    width: f32,
}

impl SceneGrid {
    fn slot(self, index: usize) -> Point<Pixels> {
        point(
            px((index % self.columns) as f32 * (self.width + CARD_GAP)),
            px((index / self.columns) as f32 * (SCENE_HEIGHT + CARD_GAP)),
        )
    }

    fn height(self, count: usize) -> Pixels {
        let rows = count.div_ceil(self.columns);
        px(rows as f32 * (SCENE_HEIGHT + CARD_GAP) - rows.min(1) as f32 * CARD_GAP)
    }

    fn index(self, position: Point<Pixels>, count: usize) -> usize {
        let column = (f32::from(position.x) / (self.width + CARD_GAP)).floor() as usize;
        let row = (f32::from(position.y) / (SCENE_HEIGHT + CARD_GAP)).floor() as usize;
        (row * self.columns + column.min(self.columns - 1)).min(count - 1)
    }
}

struct SceneReorder {
    scene: u16,
    original: SceneOrder,
    preview: SceneOrder,
    grab: Point<Pixels>,
    origin: Option<Point<Pixels>>,
    valid: bool,
}

#[derive(Clone)]
struct SceneDrag {
    id: u16,
    mode: ListeningMode,
    icon: Option<Arc<RenderImage>>,
    width: f32,
    selected: bool,
}

impl Render for SceneDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        let look = ModeLook::new(&self.mode, self.selected, &p);
        look.surface(div())
            .w(px(self.width))
            .h(px(SCENE_HEIGHT))
            .shadow_lg()
            .child(mode_content(&self.mode.label, self.icon.clone(), look, &p))
    }
}

#[derive(Clone, Copy)]
struct ModeLook {
    icon: &'static str,
    ink: Hsla,
    base: Hsla,
    edge: Hsla,
    selected: bool,
}

impl ModeLook {
    fn new(mode: &ListeningMode, selected: bool, p: &ui::Palette) -> Self {
        const SCENES: &[(&[&str], &str, u32, u32)] = &[
            (&["夜", "睡"], "icons/moon.svg", 0xc5b8ff, 0x6554ae),
            (
                &["轻音乐", "放松", "治愈"],
                "icons/leaf.svg",
                0xb6dc8e,
                0x476d2e,
            ),
            (&["古典", "钢琴"], "icons/piano.svg", 0xf5cd9e, 0x8e562e),
            (
                &["健身", "运动", "跑步"],
                "icons/zap.svg",
                0xf9bda2,
                0xa05336,
            ),
            (
                &["通勤", "开车", "驾驶"],
                "icons/car.svg",
                0x9ddcdb,
                0x276b70,
            ),
            (
                &["学习", "阅读", "专注", "工作"],
                "icons/book-open.svg",
                0xaacbff,
                0x3968a0,
            ),
            (&["摇滚", "民谣"], "icons/guitar.svg", 0xf2b7d6, 0x9d4671),
        ];
        let (icon, light, dark) = SCENES
            .iter()
            .find(|(names, ..)| names.iter().any(|name| mode.label.contains(name)))
            .map_or(
                ("icons/disc-3.svg", 0xaac5ff, 0x4a639a),
                |&(_, icon, light, dark)| (icon, light, dark),
            );
        let ink = if p.contrast {
            p.text
        } else {
            rgb(if p.dark { light } else { dark }).into()
        };
        let base = if p.solid {
            p.fill
        } else if p.frosted {
            if selected {
                p.glass.blend(p.selection)
            } else {
                p.glass
            }
        } else {
            motion::lerp_color(p.content, ink, if selected { 0.16 } else { 0.08 })
        };
        let edge = if selected {
            p.accent
        } else if p.frosted {
            p.glass_edge
        } else {
            p.separator
        };
        Self {
            icon,
            ink,
            base,
            edge,
            selected,
        }
    }

    fn surface<E: Styled>(self, element: E) -> E {
        element
            .rounded(px(14.0))
            .border_1()
            .border_color(self.edge)
            .bg(self.base)
    }
}

pub(super) fn record_grooves(size: f32, top: f32, right: f32, ink: Hsla) -> Div {
    div()
        .absolute()
        .top(px(top))
        .right(px(right))
        .size(px(size))
        .rounded_full()
        .bg(ink.opacity(0.05))
        .border_1()
        .border_color(ink.opacity(0.30))
        .children([0.09, 0.16, 0.23, 0.30].map(|ratio| {
            div()
                .absolute()
                .inset(px(size * ratio))
                .rounded_full()
                .border_1()
                .border_color(ink.opacity(0.22))
        }))
        .child(
            div()
                .absolute()
                .inset(px(size * 0.37))
                .rounded_full()
                .bg(ink.opacity(0.22)),
        )
        .child(
            div()
                .absolute()
                .inset(px(size * 0.48))
                .rounded_full()
                .bg(ink.opacity(0.65)),
        )
}

fn preset(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match id {
        "default" => Some(("默认", "熟悉与新鲜兼顾", "icons/activity.svg")),
        "familiar" => Some(("熟悉", "多听熟悉的歌", "icons/clock-3.svg")),
        "fresh" => Some(("新鲜", "多听没听过的歌", "icons/sparkles.svg")),
        _ => None,
    }
}

fn mode_content(
    label: &str,
    icon: Option<Arc<RenderImage>>,
    look: ModeLook,
    p: &ui::Palette,
) -> Div {
    v_flex()
        .size_full()
        .justify_between()
        .items_start()
        .px(px(12.0))
        .py(px(11.0))
        .child(
            h_flex()
                .size(px(38.0))
                .items_center()
                .justify_center()
                .rounded(px(10.0))
                .bg(if p.solid {
                    p.content
                } else {
                    look.ink.opacity(0.12)
                })
                .child(match icon {
                    Some(icon) => img(icon)
                        .size(px(26.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                    None => ui::glyph(look.icon, 21.0)
                        .text_color(look.ink)
                        .into_any_element(),
                }),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_left()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(label.to_owned()),
                )
                .when(look.selected, |row| {
                    row.child(
                        h_flex()
                            .size(px(18.0))
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(p.accent)
                            .child(ui::glyph("icons/check.svg", 12.0).text_color(p.on_accent)),
                    )
                }),
        )
}

fn scene_pin(
    index: usize,
    mode: &ListeningMode,
    pinned: bool,
    p: &ui::Palette,
    cx: &App,
) -> Control {
    let (base, ink) = match (p.contrast, pinned) {
        (true, true) => (p.accent, p.on_accent),
        (true, false) => (p.content, p.text),
        (false, true) => (rgb(QISHUI_LIME).into(), rgb(0x202608).into()),
        (false, false) => (rgb(0x202124).into(), rgb(0xffffff).into()),
    };
    let action = if pinned { "取消置顶" } else { "置顶" };
    Control::new(("scene-pin", index), cx)
        .size(px(32.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(ink.opacity(0.22))
        .bg(base)
        .foreground(ink)
        .surface(ink.opacity(0.10), ink.opacity(0.20))
        .icon(ui::icon("icons/pin.svg").size(px(16.0)))
        .toggled(pinned)
        .accessibility_label(format!("{action}{}", mode.label))
        .tooltip(if pinned {
            "已置顶 · 点击取消"
        } else {
            "置顶此场景"
        })
}

impl MusicDemo {
    pub(super) fn ensure_qishui_modes(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.filter != Filter::Qishui
            || self.lyrics_open
            || !window.is_visible()
            || !self.qishui_modes.modes.is_empty()
        {
            return;
        }
        self.qishui_modes.modes = qishui::preference_modes();
        self.load_qishui_modes(cx);
    }

    fn load_qishui_modes(&mut self, cx: &mut Context<Self>) {
        self.qishui_modes.catalog_error = None;
        let request = io_pool::run(qishui::listening_modes);
        self.qishui_modes.catalog = Some(cx.spawn(async move |view, cx| {
            let result = request.await;
            view.update(cx, |this, cx| {
                this.qishui_modes.catalog = None;
                match result {
                    Ok(modes) => this.qishui_modes.modes = modes,
                    Err(error) => this.qishui_modes.catalog_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn start_qishui_mode(
        &mut self,
        id: String,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let providers = self.providers.clone();
        let epoch = providers.qishui.mode_epoch();
        let core = self.playback.read(cx);
        let radio = core.qishui_mode().map(str::to_owned);
        let state = core.state();
        let session = state.session;
        let queue = state.queue.clone();
        let mode = id.clone();
        let request = io_pool::run(move || providers.qishui.mode_tracks(epoch, &mode, first));
        self.qishui_modes.error = None;
        let requested = id.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = request.await;
            view.update_in(cx, |this, window, cx| {
                this.qishui_modes.loading = None;
                cx.notify();
                let core = this.playback.read(cx);
                let state = core.state();
                let same_radio = radio.is_some() && radio.as_deref() == core.qishui_mode();
                if this.filter != Filter::Qishui
                    || this.providers.qishui.mode_epoch() != epoch
                    || state.session != session
                    || (!same_radio && !Arc::ptr_eq(&state.queue, &queue))
                {
                    return;
                }
                let result = result.and_then(|mut tracks| {
                    if tracks.is_empty() {
                        return Err("这个模式暂时没有推荐歌曲".into());
                    }
                    library::sync_liked(&this.tracks, &mut tracks);
                    this.playback
                        .update(cx, |core, cx| core.play_qishui_mode(id, tracks, epoch, cx))
                });
                match result {
                    Ok(()) => this.acknowledge(Ok(()), window, cx),
                    Err(error) => this.qishui_modes.error = Some(error),
                }
            })
            .ok();
        });
        self.qishui_modes.loading = Some((requested, task));
        cx.notify();
    }

    fn preview_scene_drag(
        &mut self,
        event: &DragMoveEvent<SceneDrag>,
        grid: SceneGrid,
        ids: &[u16],
        cx: &mut Context<Self>,
    ) {
        let scene = event.drag(cx).id;
        let Some(drag) = &mut self.qishui_modes.drag else {
            return;
        };
        drag.origin = Some(event.bounds.origin);
        drag.valid = false;
        if !event.bounds.contains(&event.event.position) {
            return;
        }
        let center = event.event.position - drag.grab - event.bounds.origin
            + point(px(grid.width / 2.0), px(SCENE_HEIGHT / 2.0));
        let mut visible = ids.to_vec();
        visible.sort_by_key(|&id| drag.preview.rank(id));
        let Some(from) = visible.iter().position(|&id| id == scene) else {
            return;
        };
        let to = grid.index(center, visible.len());
        let target = visible[to];
        drag.valid = from == to || drag.preview.can_reorder(scene, target);
        if drag.valid
            && drag.preview.move_to(
                scene,
                target,
                if from < to {
                    DropSide::After
                } else {
                    DropSide::Before
                },
                &self.qishui_modes.modes,
            )
        {
            cx.notify();
        }
    }

    fn finish_scene_drag(
        &mut self,
        scene: u16,
        dropped: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.qishui_modes.drag.take() else {
            return;
        };
        if let Some(origin) = drag.origin {
            let from = window.mouse_position() - drag.grab - origin;
            self.qishui_modes.landing = Some(motion::SceneLanding::new(scene, from, cx));
        }
        if dropped
            && drag.valid
            && drag.preview != drag.original
            && SceneOrder::current(cx) == drag.original
        {
            drag.preview.save(cx);
        }
        cx.notify();
    }

    fn set_scenes_expanded(
        &mut self,
        expanded: bool,
        restore_scroll: bool,
        cx: &mut Context<Self>,
    ) {
        let page = &mut self.qishui_modes;
        if expanded {
            page.preview_scroll = page.scroll.offset();
        } else if restore_scroll {
            page.scroll.set_offset(page.preview_scroll);
        }
        page.expanded = expanded;
        cx.notify();
    }

    pub(super) fn qishui_modes_view(
        &mut self,
        gutter: f32,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let inner = (width - 2.0 * gutter).clamp(0.0, interface::CONTENT_MAX);
        let columns =
            (((inner + CARD_GAP) / (136.0 + CARD_GAP)).floor() as usize).clamp(1, PREVIEW_COUNT);
        let grid = SceneGrid {
            columns,
            width: ((inner - CARD_GAP * (columns - 1) as f32) / columns as f32).floor(),
        };
        let dragging = cx.has_active_drag();
        if !dragging {
            self.qishui_modes.drag = None;
        }
        let page = &self.qishui_modes;
        let scene_reveal = motion::scene_reveal(page.expanded, window, cx);
        let order = page
            .drag
            .as_ref()
            .map_or_else(|| SceneOrder::current(cx), |drag| drag.preview.clone());
        let view = cx.weak_entity();
        let active = self.playback.read(cx).qishui_mode().map(str::to_owned);
        let mode_label = |id: &str| {
            page.modes
                .iter()
                .find(|mode| mode.id == id)
                .map_or("场景模式", |mode| mode.label.as_str())
        };
        let status = page
            .loading
            .as_ref()
            .map(|(id, _)| format!("正在加载“{}”推荐…", mode_label(id)))
            .or_else(|| active.as_deref().map(|id| mode_label(id).to_owned()));
        let (hero_base, hero_edge, hero_ink, hero_secondary) = if p.solid {
            (p.fill, p.separator, p.text, p.secondary)
        } else if p.frosted {
            (p.glass, p.glass_edge, p.text, p.secondary)
        } else if p.dark {
            (
                rgb(0x1b2119).into(),
                rgb(0x424f2f).into(),
                rgb(0xf7faef).into(),
                rgb(0xc0ccae).into(),
            )
        } else {
            (
                rgb(0xecf2df).into(),
                rgb(0xcbd7b7).into(),
                rgb(0x252d1b).into(),
                rgb(0x51613d).into(),
            )
        };
        let hero_end = rgb(if p.dark { 0x34442a } else { 0xd9e7bc });
        let groove_ink = rgb(if p.dark { QISHUI_LIME } else { 0x5e773c }).into();
        let (presets, mut scenes): (Vec<_>, Vec<_>) = page
            .modes
            .iter()
            .enumerate()
            .partition(|(_, mode)| preset(&mode.id).is_some());
        let preferences = (!presets.is_empty()).then(|| {
            let selection = presets
                .iter()
                .position(|(_, mode)| active.as_ref() == Some(&mode.id));
            let ids: Vec<_> = presets.iter().map(|(_, mode)| mode.id.clone()).collect();
            let buttons = presets.iter().map(|(index, mode)| {
                let (label, tooltip, icon) = preset(&mode.id).expect("preset mode");
                SegmentItem {
                    icon: Some(SegmentIcon::Glyph(icon)),
                    tooltip: Some(tooltip.into()),
                    disabled: page
                        .loading
                        .as_ref()
                        .is_some_and(|(pending, _)| pending == &mode.id),
                    ..SegmentItem::text(("qishui-mode", *index), label)
                }
            });
            segmented_choice(
                "qishui-preference-selection",
                selection,
                PREFERENCE_WIDTH,
                buttons,
                cx.listener(move |this, index: &usize, window, cx| {
                    this.start_qishui_mode(ids[*index].clone(), true, window, cx);
                }),
                cx,
            )
        });
        let header = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap(px(8.0))
            .child(
                div()
                    .id("qishui-mode-header")
                    .test_support()
                    .relative()
                    .overflow_hidden()
                    .rounded(px(20.0))
                    .border_1()
                    .border_color(hero_edge)
                    .bg(hero_base)
                    .when(p.frosted, |hero| ui::glass(hero, &p, 20.0))
                    .when(!p.solid && !p.frosted, |hero| {
                        hero.bg(linear_gradient(
                            106.0,
                            linear_color_stop(hero_base, 0.18),
                            linear_color_stop(hero_end, 1.0),
                        ))
                    })
                    .when(!p.solid, |hero| {
                        hero.child(record_grooves(280.0, -78.0, -22.0, groove_ink))
                    })
                    .child(
                        h_flex()
                            .relative()
                            .w_full()
                            .min_h(px(122.0))
                            .px(px(20.0))
                            .py(px(14.0))
                            .items_end()
                            .gap(px(12.0))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(7.0))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(9.0))
                                            .child(QrTarget::Qishui.mark(28.0))
                                            .child(
                                                div()
                                                    .text_size(px(26.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(hero_ink)
                                                    .child("汽水音乐"),
                                            ),
                                    )
                                    .when_some(status, |hero, status| {
                                        hero.child(
                                            div()
                                                .id("qishui-mode-status")
                                                .test_support()
                                                .truncate()
                                                .text_size(px(14.0))
                                                .text_color(hero_secondary)
                                                .child(status),
                                        )
                                    })
                                    .when_some(preferences, |title, preferences| {
                                        title.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(10.0))
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .text_color(hero_secondary)
                                                        .child("推荐偏好"),
                                                )
                                                .child(preferences),
                                        )
                                    }),
                            )
                            .when_some(active.clone(), |row, id| {
                                row.child(
                                    qishui_action("qishui-next-batch", "换一批", &p, cx)
                                        .icon(ui::icon("icons/refresh-cw.svg").size(px(14.0)))
                                        .flex_shrink_0()
                                        .disabled(page.loading.is_some())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_qishui_mode(id.clone(), false, window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            .children(
                page.error
                    .as_ref()
                    .map(|error| div().text_sm().text_color(p.warning).child(error.clone())),
            );
        let total = scenes.len();
        let expandable = total > PREVIEW_COUNT;
        scenes.sort_by_key(|(_, mode)| order.rank(mode.id.parse().expect("validated scene id")));
        if !page.expanded && scene_reveal == 0.0 {
            scenes.truncate(PREVIEW_COUNT);
        }
        let scene_ids: Vec<_> = scenes
            .iter()
            .take(if page.expanded { total } else { PREVIEW_COUNT })
            .filter_map(|(_, mode)| mode.id.parse::<u16>().ok())
            .collect();
        let heading = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(17.0))
                    .text_color(p.text)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("听歌模式"),
            )
            .when(expandable, |row| {
                row.child(
                    ui::push_button(
                        "scene-expand",
                        if page.expanded {
                            "收起"
                        } else {
                            "查看全部"
                        },
                        false,
                        cx,
                    )
                    .min_w(px(86.0))
                    .accessibility_label(if page.expanded {
                        "收起听歌模式".to_owned()
                    } else {
                        format!("查看全部 {total} 个听歌模式")
                    })
                    .when(!page.expanded, |button| {
                        button.tooltip(format!("还有 {} 个场景", total - PREVIEW_COUNT))
                    })
                    .icon(
                        ui::icon(if page.expanded {
                            "icons/chevron-up.svg"
                        } else {
                            "icons/chevron-down.svg"
                        })
                        .size(px(14.0)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_scenes_expanded(!this.qishui_modes.expanded, false, cx);
                    })),
                )
            });
        let buttons = scenes
            .into_iter()
            .enumerate()
            .map(|(slot_index, (index, mode))| {
                let scene = mode.id.parse::<u16>().expect("validated scene id");
                let label = mode.label.as_str();
                let id = mode.id.clone();
                let busy = page
                    .loading
                    .as_ref()
                    .is_some_and(|(pending, _)| pending == &id);
                let selected = active.as_ref() == Some(&id);
                let look = ModeLook::new(mode, selected, &p);
                let icon = mode.icon_url.as_deref().and_then(|url| {
                    self.artwork.update(cx, |cache, cx| {
                        cache.get(url, artwork::ArtworkSize::Small, cx)
                    })
                });
                let closing = !page.expanded && slot_index >= PREVIEW_COUNT;
                let button = Control::new(("qishui-mode", index), cx)
                    .cursor(CursorStyle::OpenHand)
                    .size_full()
                    .p_0()
                    .rounded(px(13.0))
                    .tooltip(mode.label.clone())
                    .toggled(selected)
                    .accessibility_label(format!("播放{label}"))
                    .disabled(busy || closing)
                    .child(mode_content(label, icon.clone(), look, &p))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_qishui_mode(id.clone(), true, window, cx)
                    }));
                let pinned = order.pinned.contains(&scene);
                let slot = grid.slot(slot_index);
                let held = page.drag.as_ref().is_some_and(|drag| drag.scene == scene);
                let shift = motion::scene_shift(scene, slot, window, cx);
                let offset = page
                    .landing
                    .as_ref()
                    .filter(|landing| landing.scene == scene)
                    .and_then(|landing| landing.offset(slot, window, cx))
                    .unwrap_or(shift);
                let view = view.clone();
                let interaction =
                    window.use_keyed_state(("scene-interaction", scene as usize), cx, |_, cx| {
                        (cx.focus_handle().tab_stop(false), false)
                    });
                let (focus, hovered) = interaction.read(cx).clone();
                let show_pin =
                    !dragging && !closing && (hovered || focus.contains_focused(window, cx));
                look.surface(h_flex())
                    .id(("scene-tile", index))
                    .test_support()
                    .relative()
                    .left(offset.x)
                    .top(offset.y)
                    .flex_shrink_0()
                    .w(px(grid.width))
                    .h(px(SCENE_HEIGHT))
                    .track_focus(&focus)
                    .on_hover(move |hovered, _, cx| {
                        interaction.update(cx, |state, cx| {
                            if state.1 != *hovered {
                                state.1 = *hovered;
                                cx.notify();
                            }
                        });
                    })
                    .when(!dragging && slot_index >= PREVIEW_COUNT, |tile| {
                        tile.opacity(scene_reveal)
                    })
                    .when(held, |tile| tile.opacity(0.0))
                    .when(!closing, |tile| {
                        tile.on_drag(
                            SceneDrag {
                                id: scene,
                                mode: mode.clone(),
                                icon,
                                width: grid.width,
                                selected,
                            },
                            move |payload, grab, _, cx| {
                                let original = SceneOrder::current(cx);
                                view.update(cx, |this, cx| {
                                    this.qishui_modes.landing = None;
                                    this.qishui_modes.drag = Some(SceneReorder {
                                        scene,
                                        preview: original.clone(),
                                        original,
                                        grab,
                                        origin: None,
                                        valid: true,
                                    });
                                    cx.notify();
                                })
                                .ok();
                                cx.new(|_| payload.clone())
                            },
                        )
                    })
                    .child(button)
                    .when(show_pin, |tile| {
                        tile.child(div().absolute().top(px(8.0)).right(px(8.0)).child(
                            scene_pin(index, mode, pinned, &p, cx).on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    let mut order = SceneOrder::current(cx);
                                    order.toggle_pin(scene);
                                    order.save(cx);
                                },
                            )),
                        ))
                    })
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let content = h_flex()
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .gap(px(CARD_GAP))
            .when(!scene_ids.is_empty(), |row| {
                row.on_drag_move(cx.listener(
                    move |this, event: &DragMoveEvent<SceneDrag>, _, cx| {
                        this.preview_scene_drag(event, grid, &scene_ids, cx);
                    },
                ))
                .on_drop(cx.listener(|this, payload: &SceneDrag, window, cx| {
                    this.finish_scene_drag(payload.id, true, window, cx);
                }))
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        if let Some(drag) = &this.qishui_modes.drag {
                            this.finish_scene_drag(drag.scene, false, window, cx);
                        }
                    }),
                )
            })
            .children(buttons);
        let mut block = v_flex()
            .id("qishui-mode-scroll")
            .test_support()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&page.scroll)
            .pb(px(20.0))
            .gap(px(10.0))
            .child(heading)
            .child(
                div()
                    .id("mode-grid-clip")
                    .test_support()
                    .w_full()
                    .flex_shrink_0()
                    .when(expandable, |clip| {
                        let preview = grid.height(PREVIEW_COUNT);
                        clip.h(preview + (grid.height(total) - preview) * scene_reveal)
                            .overflow_hidden()
                    })
                    .child(content),
            )
            .when(expandable && page.expanded, |block| {
                block.child(
                    h_flex().justify_center().child(
                        ui::push_button("scene-collapse-bottom", "收起", false, cx)
                            .accessibility_label("收起听歌模式")
                            .icon(ui::icon("icons/chevron-up.svg").size(px(14.0)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_scenes_expanded(false, true, cx);
                            })),
                    ),
                )
            });
        if total == 0 {
            if let Some(error) = &page.catalog_error {
                block = block.child(
                    h_flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(div().text_sm().text_color(p.warning).child("场景加载失败"))
                        .child(
                            ui::push_button("qishui-retry-modes", "重试", false, cx)
                                .accessibility_label("重新加载场景")
                                .tooltip(error.clone())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.load_qishui_modes(cx);
                                })),
                        ),
                );
            } else {
                let note = if page.catalog.is_some() {
                    "正在加载场景…"
                } else {
                    "暂无场景"
                };
                block = block.child(div().text_sm().text_color(p.secondary).child(note));
            }
        }
        v_flex()
            .id("qishui-mode-page")
            .test_support()
            .w_full()
            .h_full()
            .px(px(gutter))
            .pt(px(18.0))
            .items_center()
            .child(
                v_flex()
                    .size_full()
                    .min_h_0()
                    .max_w(px(interface::CONTENT_MAX))
                    .gap(px(16.0))
                    .child(header)
                    .child(block),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{DropSide, ListeningMode, SceneOrder};
    use crate::MusicDemo;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, InputEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
        ScrollDelta, TestAppContext, WindowBounds, WindowOptions, point, px, size,
    };
    use std::sync::Arc;

    #[test]
    fn reordering_keeps_temporarily_unavailable_scenes() {
        let mut order = SceneOrder {
            order: Arc::new(vec![25, 26, 27, 28]),
            pinned: Arc::new(vec![29, 25]),
        };
        let visible = [25, 26, 28].map(|id| ListeningMode {
            id: id.to_string(),
            label: String::new(),
            icon_url: None,
        });

        assert!(order.move_to(28, 26, DropSide::Before, &visible));
        assert_eq!(&*order.pinned, &[29, 25]);
        assert_eq!(&*order.order, &[29, 25, 28, 26, 27]);

        assert!(!order.move_to(29, 25, DropSide::Before, &visible));
        assert!(!order.move_to(26, 25, DropSide::Before, &visible));
        assert!(!order.move_to(26, 28, DropSide::After, &visible));
        assert!(order.move_to(26, 28, DropSide::Before, &visible));
        assert_eq!(&*order.order, &[29, 25, 26, 28, 27]);
        assert_eq!(&*order.pinned, &[29, 25]);

        let returned = [25, 26, 27, 28, 29].map(|id| ListeningMode {
            id: id.to_string(),
            label: String::new(),
            icon_url: None,
        });
        assert!(order.move_to(29, 25, DropSide::After, &returned));
        assert_eq!(&*order.pinned, &[25, 29]);
        assert_eq!(&*order.order, &[25, 29, 26, 28, 27]);
    }

    #[gpui_kit::test]
    fn qishui_modes_navigation(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(960.0), px(540.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
            )
            .unwrap()
        });
        let (first, scroll, preview_scroll, header, collapsed_height, expanded_height) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                cx.set_reduce_motion(true);
                window.hover("source-picker", cx);
                window.render_frame(cx);
                window.find("qishui-source-label");
                assert!(window.try_find("home-qishui").is_none());
                crate::interface::test_switch_source(window, "qq", cx);
                window.render_frame(cx);
                assert!(window.try_find("home-qishui").is_none());
                crate::interface::test_switch_source(window, "qishui-source", cx);
                window.render_frame(cx);
                window.find("qishui-mode-page");
                view.update(cx, |this, cx| {
                    this.qishui_modes.catalog = None;
                    this.qishui_modes.modes = super::qishui::preference_modes();
                    this.qishui_modes.modes.push(super::ListeningMode {
                        id: "25".into(),
                        label: "轻音乐".into(),
                        icon_url: None,
                    });
                    for id in 26..34 {
                        this.qishui_modes.modes.push(super::ListeningMode {
                            id: id.to_string(),
                            label: format!("场景{id}"),
                            icon_url: None,
                        });
                    }
                    cx.notify();
                });
                window.render_frame(cx);
                assert!(window.try_find(("scene-tile", 7usize)).is_none());
                let collapsed_height = window.find("mode-grid-clip").bounds().size.height;
                let first = window.find(("scene-tile", 3usize)).bounds();
                let fourth = window.find(("scene-tile", 6usize)).bounds();
                let scroll = window.find("qishui-mode-scroll").bounds();
                let default = window.find(("qishui-mode", 0usize)).bounds();
                let fresh = window.find(("qishui-mode", 2usize)).bounds();
                let hero = window.find("qishui-mode-header").bounds();
                assert!(hero.contains(&default.center()) && hero.contains(&fresh.center()));
                assert!(hero.bottom() < first.top());
                assert_eq!(first.top(), fourth.top());
                assert_eq!(first.size, fourth.size);
                assert!(window.try_find(("scene-pin", 0usize)).is_none());
                assert!(fourth.right() <= scroll.right() && fourth.bottom() <= scroll.bottom());
                let preview_scroll = view.read(cx).qishui_modes.scroll.offset();
                window.click("scene-expand", cx);
                window.render_frame(cx);
                assert_eq!(view.read(cx).qishui_modes.scroll.offset(), preview_scroll);
                let header = window.find("qishui-mode-header").bounds();
                let expanded_height = window.find("mode-grid-clip").bounds().size.height;
                assert!(expanded_height > collapsed_height);
                cx.set_reduce_motion(false);
                window.render_frame(cx);
                window.click("scene-expand", cx);
                (
                    first,
                    scroll,
                    preview_scroll,
                    header,
                    collapsed_height,
                    expanded_height,
                )
            })
            .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let midway = window.find("mode-grid-clip").bounds().size.height;
            assert!(midway > collapsed_height && midway < expanded_height);
            assert_eq!(window.find(("scene-tile", 3usize)).bounds(), first);
            window.click("scene-expand", cx);
            let reversing = window.find("mode-grid-clip").bounds().size.height;
            assert!((reversing - midway).abs() < px(1.0));
            cx.set_reduce_motion(true);
            window.render_frame(cx);
            let fifth = window.find(("scene-tile", 7usize)).bounds();
            assert_eq!(first.left(), fifth.left());
            assert!(fifth.top() > first.bottom());
            window.scroll(
                "qishui-mode-scroll",
                ScrollDelta::Pixels(point(px(0.0), px(-140.0))),
                cx,
            );
            window.render_frame(cx);
            assert_eq!(window.find("qishui-mode-header").bounds(), header);
            assert!(window.find(("scene-tile", 7usize)).bounds().top() < fifth.top());
            window.scroll(
                "qishui-mode-scroll",
                ScrollDelta::Pixels(point(px(0.0), px(140.0))),
                cx,
            );
            window.render_frame(cx);
            assert!(window.try_find(("scene-pin", 4usize)).is_none());
            window.hover(("scene-tile", 4usize), cx);
            window.render_frame(cx);
            assert_eq!(
                window.find(("scene-pin", 4usize)).bounds().size,
                size(px(32.0), px(32.0))
            );
            window.click(("scene-pin", 4usize), cx);
            window.render_frame(cx);
            assert_eq!(&*super::SceneOrder::current(cx).pinned, &[26]);
            assert!(
                view.read(cx).qishui_modes.loading.is_none(),
                "置顶操作触发了播放"
            );
            let source = window.find(("scene-tile", 5usize)).bounds();
            let target = window.find(("scene-tile", 3usize)).bounds();
            cx.set_reduce_motion(false);
            window.render_frame(cx);
            let from = source.center();
            let destination = point(target.left() + px(18.0), target.center().y);
            let button = MouseButton::Left;
            let modifiers = window.modifiers();
            window.dispatch_event(
                MouseMoveEvent {
                    position: from,
                    pressed_button: None,
                    modifiers,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            window.dispatch_event(
                MouseDownEvent {
                    position: from,
                    button,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            for position in [from - point(px(9.0), px(0.0)), destination] {
                window.dispatch_event(
                    MouseMoveEvent {
                        position,
                        pressed_button: Some(button),
                        modifiers,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            }
            let drag = view.read(cx).qishui_modes.drag.as_ref().unwrap();
            assert_eq!(&*drag.preview.order, &[26, 27, 25, 28, 29, 30, 31, 32, 33]);
            assert!(
                super::SceneOrder::current(cx).order.is_empty(),
                "松手前不能写入排序"
            );
            let during = window.find(("scene-tile", 3usize)).bounds().left();
            assert!(
                (during - target.left()).abs() < px(1.0),
                "让位应从原来的屏幕位置滑出"
            );
            cx.set_reduce_motion(true);
            window.render_frame(cx);
            assert_eq!(
                window.find(("scene-tile", 3usize)).bounds().left(),
                source.left()
            );
            window.dispatch_event(
                MouseUpEvent {
                    position: destination,
                    button,
                    modifiers,
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            assert_eq!(
                &*super::SceneOrder::current(cx).order,
                &[26, 27, 25, 28, 29, 30, 31, 32, 33]
            );
            assert_eq!(&*super::SceneOrder::current(cx).pinned, &[26]);

            let source = window.find(("scene-tile", 5usize)).bounds();
            let pinned = window.find(("scene-tile", 4usize)).bounds();
            window.drag(
                source.center(),
                point(pinned.left() + px(18.0), pinned.center().y),
                cx,
            );
            window.render_frame(cx);
            assert_eq!(
                &*super::SceneOrder::current(cx).order,
                &[26, 27, 25, 28, 29, 30, 31, 32, 33]
            );
            assert_eq!(&*super::SceneOrder::current(cx).pinned, &[26]);
            assert!(
                view.read(cx).qishui_modes.loading.is_none(),
                "拖动操作触发了播放"
            );
            window.hover(("scene-tile", 4usize), cx);
            window.render_frame(cx);
            window.click(("scene-pin", 4usize), cx);
            window.render_frame(cx);
            assert!(super::SceneOrder::current(cx).pinned.is_empty());

            let source = window.find(("scene-tile", 5usize)).bounds();
            let target = window.find(("scene-tile", 6usize)).bounds();
            window.drag(
                source.center(),
                point(target.right() - px(18.0), target.center().y),
                cx,
            );
            window.render_frame(cx);
            let order = super::SceneOrder::current(cx);
            assert_eq!(&*order.order, &[26, 25, 28, 27, 29, 30, 31, 32, 33]);

            let source = window.find(("scene-tile", 5usize)).bounds();
            let fresh = window.find(("qishui-mode", 2usize)).bounds();
            window.drag(source.center(), fresh.center(), cx);
            window.render_frame(cx);
            assert!(super::SceneOrder::current(cx) == order);
            assert_eq!(window.find(("qishui-mode", 2usize)).bounds(), fresh);
            assert!(view.read(cx).qishui_modes.loading.is_none());

            let source = window.find(("scene-tile", 5usize)).bounds();
            window.drag(source.center(), header.center(), cx);
            window.render_frame(cx);
            assert!(super::SceneOrder::current(cx) == order);
            assert!(view.read(cx).qishui_modes.loading.is_none());
            assert!(
                view.read(cx).qishui_modes.loading.is_none(),
                "置顶操作触发了播放"
            );
            window.scroll(
                "qishui-mode-scroll",
                ScrollDelta::Pixels(point(px(0.0), px(-500.0))),
                cx,
            );
            window.render_frame(cx);
            assert!(view.read(cx).qishui_modes.scroll.offset().y < preview_scroll.y);
            let footer = window.find("scene-collapse-bottom").bounds();
            assert!(scroll.contains(&footer.center()));
            window.click("scene-collapse-bottom", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).qishui_modes.scroll.offset(), preview_scroll);
            assert!(window.try_find("scene-collapse-bottom").is_none());
            assert!(window.try_find(("scene-tile", 7usize)).is_none());
            assert!(window.try_find("qishui-mode-status").is_none());
            window.click(("qishui-mode", 3usize), cx);
            window.render_frame(cx);
            window.find("qishui-mode-status");
            assert_eq!(view.read(cx).qishui_modes.loading.as_ref().unwrap().0, "25");
            window.click(("qishui-mode", 2usize), cx);
            assert_eq!(
                view.read(cx).qishui_modes.loading.as_ref().unwrap().0,
                "fresh"
            );
            assert!(view.read(cx).playback_state.queue.is_empty());
            crate::interface::test_switch_source(window, "qq", cx);
            window.render_frame(cx);
            assert!(view.read(cx).qishui_modes.loading.is_none());
            assert!(window.try_find("qishui-mode-page").is_none());
            window.click("account", cx);
            window.render_frame(cx);
            assert!(window.try_find("qishui-playlists").is_none());
            view.update(cx, |this, cx| {
                this.providers.qishui.set_test_account();
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("qishui-playlists").is_none());
            window.find("logout-qishui");
        })
        .unwrap();
    }
}
