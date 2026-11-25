//! 页面共用的列表、网格与菜单布局。调用处提供内容和事件，组件负责渲染和命中区。
use crate::{MusicDemo, control::Control, interface, motion, motion::MotionExt, ui};
use gpui_kit::{
    component::{Icon, IconName, h_flex, v_flex},
    prelude::*,
    *,
};
use std::ops::Range;

/// 网格与并排卡片的间距。
pub(super) const GRID_GAP: f32 = 16.0;
/// 封面卡的最小宽度；列数由它与网格间距决定。
const CARD_MIN: f32 = 144.0;
/// 封面下的文字区：8 间距、两行标题 34、2 间距、一行说明 16。
const CARD_TEXT: f32 = 60.0;

/// 按宽度计算一行封面卡的列数与卡宽：2～7 列，卡宽平分剩余宽度并取整。
/// 不取整时各卡宽之和可能因浮点误差略超一行，最后一张会被换到下一行。
pub(crate) fn card_columns(inner: f32) -> (usize, f32) {
    let columns = ((inner + GRID_GAP) / (CARD_MIN + GRID_GAP))
        .floor()
        .clamp(2.0, 7.0) as usize;
    let width = ((inner - GRID_GAP * (columns - 1) as f32) / columns as f32).floor();
    (columns, width)
}

/// 封面卡高度：正方形封面加固定的文字区，标题不足两行也保留两行，整行等高。
pub(crate) fn card_height(width: f32) -> f32 {
    width + CARD_TEXT
}

/// 封面卡骨架：与真实卡片等尺寸，只在读取期间呼吸；不可聚焦、不可点击。
pub(crate) fn card_skeleton(id: (&'static str, usize), width: f32, p: &ui::Palette) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .w(px(width))
        .h(px(card_height(width)))
        .flex_shrink_0()
        .child(
            div()
                .size(px(width))
                .rounded(px(interface::RADIUS_MD))
                .bg(p.fill),
        )
        .child(
            div()
                .mt(px(12.0))
                .w(relative(0.8))
                .h(px(12.0))
                .rounded(px(4.0))
                .bg(p.fill),
        )
        .child(
            div()
                .mt(px(8.0))
                .w(relative(0.4))
                .h(px(12.0))
                .rounded(px(4.0))
                .bg(p.fill),
        )
        .pulse(ElementId::NamedInteger(
            format!("{}-pulse", id.0).into(),
            id.1 as u64,
        ))
        .into_any_element()
}

pub(super) fn grid_row(height: f32, children: impl IntoIterator<Item = impl IntoElement>) -> Div {
    h_flex()
        .h(px(height + GRID_GAP))
        .gap(px(GRID_GAP))
        .items_start()
        .children(children)
}

pub(super) fn cover_grid<E: IntoElement + 'static>(
    id: &'static str,
    count: usize,
    layout: (usize, f32),
    scroll: &UniformListScrollHandle,
    cards: impl Fn(&mut MusicDemo, Range<usize>, &mut Context<MusicDemo>) -> Vec<E> + 'static,
    cx: &mut Context<MusicDemo>,
) -> AnyElement {
    let (columns, width) = layout;
    uniform_list(
        id,
        count.div_ceil(columns),
        cx.processor(move |view, rows: Range<usize>, _, cx| {
            rows.map(|row| {
                let indices = row * columns..((row + 1) * columns).min(count);
                grid_row(card_height(width), cards(view, indices, cx))
            })
            .collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .flex_1()
    .h_full()
    .into_any_element()
}

pub(super) fn cover_grid_skeleton(
    id: &'static str,
    rows: usize,
    layout: (usize, f32),
    p: &ui::Palette,
) -> AnyElement {
    let (columns, width) = layout;
    h_flex()
        .flex_wrap()
        .gap(px(GRID_GAP))
        .children((0..columns * rows).map(|index| card_skeleton((id, index), width, p)))
        .into_any_element()
}

pub(super) fn menu_panel(
    id: &'static str,
    p: &ui::Palette,
) -> impl Styled + ParentElement + IntoElement {
    ui::popover(
        v_flex()
            .id(id)
            .test_support()
            .occlude()
            .p(px(4.0))
            .gap(px(2.0)),
        p,
    )
}

pub(super) fn menu_item(id: impl Into<ElementId>, label: &'static str, cx: &App) -> Control {
    Control::new(id, cx)
        .w_full()
        .h(px(26.0))
        .justify_start()
        .px(px(8.0))
        .rounded(px(interface::RADIUS_XS))
        .text_size(px(13.0))
        .label(label)
}

pub(super) fn anchored_menu(menu: impl IntoElement, top: f32, progress: f32) -> impl IntoElement {
    deferred(
        div()
            .absolute()
            .top(px(top))
            .right_0()
            .child(motion::menu_frame(menu, progress)),
    )
    .with_priority(2)
}

impl MusicDemo {
    pub(crate) fn song_rows(
        &self,
        count: usize,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> UniformList {
        uniform_list(
            "tracks",
            count,
            cx.processor(|this, range: Range<usize>, _, cx| {
                range.map(|row| this.track_row(row, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(scroll)
        .flex_1()
        .h_full()
    }

    pub(super) fn play_all_button(
        &self,
        label: &'static str,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Control {
        ui::push_button("play-all", label, primary, cx)
            .icon(Icon::new(IconName::Play).size(px(13.0)))
            .disabled(self.visible_tracks(cx).is_empty())
            .on_click(cx.listener(|this, _, window, cx| {
                if let Some(index) = this.visible_tracks(cx).first().copied() {
                    this.play_track(index, window, cx);
                }
            }))
    }

    pub(super) fn enqueue_all_button(&self, compact: bool, cx: &mut Context<Self>) -> Control {
        let button = if compact {
            ui::icon_button("enqueue-all", "icons/list-plus.svg", 15.0, 30.0, false, cx)
                .bg(ui::palette(cx).fill)
                .accessibility_label("加入队列")
                .tooltip("加入队列")
        } else {
            ui::push_button("enqueue-all", "加入队列", false, cx)
                .icon(Icon::new(IconName::Plus).size(px(13.0)))
        };
        button
            .disabled(self.visible_tracks(cx).is_empty())
            .on_click(cx.listener(|this, _, window, cx| {
                let tracks = this
                    .visible_tracks(cx)
                    .iter()
                    .map(|index| this.displayed_tracks()[*index].clone())
                    .collect();
                let result = this
                    .playback
                    .update(cx, |core, cx| core.enqueue(tracks, false, cx));
                this.acknowledge(result, window, cx);
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{CARD_MIN, GRID_GAP, card_columns, card_height};
    use crate::interface::CONTENT_MAX;

    #[test]
    fn card_grid_fills_both_reference_widths_and_stays_within_bounds() {
        // 960 与 1536 窗口下的内容宽度。
        assert_eq!(card_columns(640.0), (4, 148.0));
        // 卡宽取整，一行总宽不超过内容宽，余量不足一列。
        assert_eq!(card_columns(1156.0), (7, 151.0));
        for inner in [333.0_f32, 640.0, 777.5, 1156.0, 1240.0] {
            let (columns, width) = card_columns(inner);
            let row = width * columns as f32 + GRID_GAP * (columns - 1) as f32;
            assert!(row <= inner && inner - row < columns as f32);
        }
        // 极窄与极宽都不越过 2～7 列，卡宽始终铺满一行。
        assert_eq!(card_columns(200.0).0, 2);
        let (columns, width) = card_columns(CONTENT_MAX);
        assert_eq!(columns, 7);
        assert!(width >= CARD_MIN);
        assert_eq!(card_height(148.0), 208.0);
    }
}
