//! 资料库中的汽水只读歌单。每次打开或切换分类都有独立任务，结果只属于发起时的账号。
use crate::interface::{GRID_GAP, card_columns, notice};
use crate::providers::qishui::{
    PlaylistDetailCursor, PlaylistDetailPage, PlaylistItem, PlaylistPage,
};
use crate::qishui_modes::{qishui_action, record_grooves};
use crate::*;
use std::collections::{HashMap, HashSet};

const COVER_PREVIEW_CONCURRENCY: usize = 2;
const TILE_INSET: f32 = 5.0;
const COVER_RADIUS: f32 = 14.0;

fn tile_height(width: f32) -> f32 {
    width + 55.0
}

fn tile_frame<E: Styled>(tile: E, width: f32) -> E {
    tile.w(px(width))
        .h(px(tile_height(width)))
        .flex_shrink_0()
        .rounded(px(COVER_RADIUS + TILE_INSET))
        .p(px(TILE_INSET))
}

fn tile_skeleton(index: usize, width: f32, p: &ui::Palette) -> AnyElement {
    let edge = width - 2.0 * TILE_INSET;
    tile_frame(v_flex(), width)
        .gap(px(9.0))
        .child(div().size(px(edge)).rounded(px(COVER_RADIUS)).bg(p.fill))
        .child(
            div()
                .w(relative(0.74))
                .h(px(12.0))
                .rounded_full()
                .bg(p.fill),
        )
        .child(div().w(relative(0.34)).h(px(9.0)).rounded_full().bg(p.fill))
        .pulse(("qishui-shelf-skeleton", index))
        .into_any_element()
}

fn fallback_cover(id: &str, edge: f32, p: &ui::Palette) -> Div {
    let shade = id.bytes().fold(0usize, |sum, byte| sum + usize::from(byte));
    let (deep, tint) = [
        (0x263b30, 0xaed58c),
        (0x24344e, 0xaac5eb),
        (0x4c2a38, 0xebadc5),
        (0x233c3b, 0x98d8cc),
    ][shade % 4];
    let ink: Hsla = if p.solid {
        p.secondary
    } else {
        rgb(tint).into()
    };
    let record_size = edge * 0.72;
    let inset = (edge - record_size) * 0.5;
    div()
        .relative()
        .size_full()
        .bg(p.fill)
        .when(!p.solid, |cover| {
            cover.bg(linear_gradient(
                138.0,
                linear_color_stop(rgb(deep), 0.08),
                linear_color_stop(motion::lerp_color(rgb(deep).into(), ink, 0.38), 1.0),
            ))
        })
        .child(record_grooves(record_size, inset, inset, ink))
}

fn shelf_state(
    mark: AnyElement,
    title: &'static str,
    action: Option<Control>,
    p: &ui::Palette,
) -> impl IntoElement {
    h_flex()
        .id("qishui-shelf-state")
        .test_support()
        .w_full()
        .flex_shrink_0()
        .min_h(px(76.0))
        .px(px(14.0))
        .py(px(12.0))
        .items_center()
        .gap(px(12.0))
        .rounded(px(14.0))
        .bg(p.fill)
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child(title),
        )
        .children(action)
}

pub(super) struct Shelf {
    pub(super) epoch: u64,
    collected: bool,
    items: Vec<PlaylistItem>,
    ids: HashSet<String>,
    next: Option<String>,
    cursors: HashSet<String>,
    error: Option<String>,
    task: Option<Task<()>>,
    track_covers: HashMap<String, Option<String>>,
    cover_tasks: HashMap<String, Task<()>>,
    request: Arc<()>,
    scroll: UniformListScrollHandle,
}

impl Shelf {
    pub(super) fn loading(&self) -> bool {
        self.task.is_some()
    }

    fn append(&mut self, cursor: String, page: PlaylistPage) {
        if cursor.is_empty() {
            self.items.clear();
            self.ids.clear();
        }
        self.cursors.insert(cursor);
        self.items.extend(
            page.items
                .into_iter()
                .filter(|item| self.ids.insert(item.id.clone())),
        );
        self.next = page.next;
        if let Some(next) = &self.next {
            if self.cursors.contains(next) {
                self.error = Some("平台重复返回同一页，已停止读取".into());
                self.next = None;
            } else if self.cursors.len() >= 20 {
                self.error = Some("已达到 20 页读取上限".into());
                self.next = None;
            }
        }
    }
}

impl MusicDemo {
    pub(super) fn ensure_qishui_shelf(&mut self, cx: &mut Context<Self>) {
        let Some(epoch) = self.providers.qishui.signed_in_epoch() else {
            self.qishui_shelf = None;
            return;
        };
        if !self.qishui_shelf.as_ref().is_some_and(|shelf| {
            shelf.epoch == epoch && shelf.collected == (self.filter == Filter::Collected)
        }) {
            self.open_qishui_playlists(cx);
        }
    }

    pub(super) fn open_qishui_playlists(&mut self, cx: &mut Context<Self>) {
        let Some(epoch) = self.providers.qishui.signed_in_epoch() else {
            return;
        };
        let collected = self.filter == Filter::Collected;
        let (items, scroll) = self
            .qishui_shelf
            .take()
            .filter(|shelf| shelf.epoch == epoch && shelf.collected == collected)
            .map_or_else(
                || (Vec::new(), UniformListScrollHandle::new()),
                |shelf| (shelf.items, shelf.scroll),
            );
        self.qishui_shelf = Some(Shelf {
            epoch,
            collected,
            items,
            ids: HashSet::new(),
            next: Some(String::new()),
            cursors: HashSet::new(),
            error: None,
            task: None,
            track_covers: HashMap::new(),
            cover_tasks: HashMap::new(),
            request: Arc::new(()),
            scroll,
        });
        self.load_qishui_playlists(cx);
    }

    fn load_qishui_playlists(&mut self, cx: &mut Context<Self>) {
        let Some(shelf) = &mut self.qishui_shelf else {
            return;
        };
        let Some(cursor) = shelf.next.clone() else {
            return;
        };
        if shelf.task.is_some() {
            return;
        }
        shelf.error = None;
        let (epoch, collected) = (shelf.epoch, shelf.collected);
        let request_id = shelf.request.clone();
        let providers = self.providers.clone();
        let query = cursor.clone();
        let request =
            io_pool::run(move || providers.qishui.playlist_page(epoch, collected, &query));
        shelf.task = Some(cx.spawn(async move |view, cx| {
            let result = request.await;
            view.update(cx, |this, cx| {
                if !this.on_qishui_library()
                    || this.providers.qishui.signed_in_epoch() != Some(epoch)
                {
                    return;
                }
                let Some(shelf) = this
                    .qishui_shelf
                    .as_mut()
                    .filter(|shelf| Arc::ptr_eq(&shelf.request, &request_id))
                else {
                    return;
                };
                shelf.task = None;
                match result {
                    Ok(page) => shelf.append(cursor, page),
                    Err(error) => shelf.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// 只为可见的自建歌单补取封面，给详情和播放保留后台线程。
    fn load_visible_qishui_cover(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let Some(shelf) = self.qishui_shelf.as_mut() else {
            return;
        };
        if shelf.collected || shelf.loading() {
            return;
        }
        let available = COVER_PREVIEW_CONCURRENCY.saturating_sub(shelf.cover_tasks.len());
        let items = shelf.items
            [range.start.min(shelf.items.len())..range.end.min(shelf.items.len())]
            .iter()
            .filter(|item| {
                item.track_count != Some(0)
                    && !shelf.track_covers.contains_key(&item.id)
                    && !shelf.cover_tasks.contains_key(&item.id)
            })
            .take(available)
            .cloned()
            .collect::<Vec<_>>();
        let epoch = shelf.epoch;
        for item in items {
            let generation = shelf.request.clone();
            let id = item.id.clone();
            let key = id.clone();
            let providers = self.providers.clone();
            let task = io_pool::run(move || providers.qishui.playlist_track_cover(epoch, &item));
            shelf.cover_tasks.insert(
                key,
                cx.spawn(async move |view, cx| {
                    let result = task.await;
                    view.update(cx, |this, cx| {
                        if this.providers.qishui.signed_in_epoch() != Some(epoch) {
                            return;
                        }
                        let Some(shelf) = this
                            .qishui_shelf
                            .as_mut()
                            .filter(|shelf| Arc::ptr_eq(&generation, &shelf.request))
                        else {
                            return;
                        };
                        shelf.cover_tasks.remove(&id);
                        shelf
                            .track_covers
                            .entry(id)
                            .or_insert_with(|| result.ok().flatten());
                        cx.notify();
                    })
                    .ok();
                }),
            );
        }
    }

    pub(super) fn show_qishui_playlist(
        &mut self,
        item: PlaylistItem,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_qishui_library() || self.providers.qishui.signed_in_epoch() != Some(epoch) {
            return;
        }
        if let Some(shelf) = &mut self.qishui_shelf {
            shelf.cover_tasks.clear();
        }
        self.begin_qishui_playlist(&item, epoch);
        self.read_qishui_playlist(item, epoch, window, cx);
    }

    pub(super) fn resume_qishui_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.playlist_loading || self.qishui_playlist_next.is_none() {
            return;
        }
        if let Some(Detail::QishuiPlaylist { item, epoch }) = self.detail.clone()
            && self.providers.qishui.signed_in_epoch() == Some(epoch)
        {
            self.search_sequence += 1;
            self.read_qishui_playlist(item, epoch, window, cx);
        }
    }

    fn read_qishui_playlist(
        &mut self,
        item: PlaylistItem,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sequence = self.search_sequence;
        let active = Arc::new(());
        let request_id = Arc::downgrade(&active);
        self.qishui_playlist_request = Some(active);
        self.playlist_loading = true;
        self.message = None;
        let providers = self.providers.clone();
        let mut cursor = self.qishui_playlist_next.clone();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                let client = providers.clone();
                let item = item.clone();
                let request = request_id.clone();
                let result = io_pool::run(move || {
                    client
                        .qishui
                        .playlist_detail(epoch, &item, cursor, || request.strong_count() > 0)
                })
                .await;
                let next = view
                    .update(cx, |this, cx| {
                        this.finish_qishui_playlist(sequence, epoch, result, cx)
                    })
                    .ok()
                    .flatten();
                let Some(next) = next else {
                    break;
                };
                cursor = Some(next);
            }
        })
        .detach();
        cx.notify();
    }

    fn begin_qishui_playlist(&mut self, item: &PlaylistItem, epoch: u64) {
        self.search_sequence += 1;
        self.detail = Some(Detail::QishuiPlaylist {
            item: item.clone(),
            epoch,
        });
        self.collection_preview = Some(CollectionPreview {
            kind: "歌单",
            title: item.title.clone(),
            creator: String::new(),
            cover_url: self
                .qishui_shelf
                .as_ref()
                .and_then(|shelf| shelf.track_covers.get(&item.id))
                .and_then(Clone::clone)
                .or_else(|| item.cover_url.clone()),
            count: item.track_count,
        });
        self.replace_online_results(Vec::new());
        self.tracks_scroll = UniformListScrollHandle::new();
        self.playlist_loading = true;
        self.playlist = None;
        self.qishui_playlist_next = None;
        self.message = None;
    }

    fn finish_qishui_playlist(
        &mut self,
        sequence: u64,
        epoch: u64,
        result: Result<PlaylistDetailPage, String>,
        cx: &mut Context<Self>,
    ) -> Option<PlaylistDetailCursor> {
        if self.search_sequence != sequence
            || !self.on_qishui_detail()
            || self.providers.qishui.signed_in_epoch() != Some(epoch)
        {
            return None;
        }
        let next = match result {
            Ok((mut page, next)) => {
                if self.filter == Filter::Playlists {
                    let cover = self
                        .online_results
                        .iter()
                        .chain(&page.tracks)
                        .find_map(|track| track.cover_url.clone());
                    if let Some(url) = &cover {
                        page.cover_url = Some(url.clone());
                    }
                    if let (Some(Detail::QishuiPlaylist { item, .. }), Some(shelf)) =
                        (&self.detail, &mut self.qishui_shelf)
                    {
                        shelf.track_covers.insert(item.id.clone(), cover);
                    }
                }
                let append = self.playlist.is_some();
                self.accept_playlist_page(page, append);
                self.qishui_playlist_next = next.clone();
                next
            }
            Err(error) => {
                self.message = Some(error);
                None
            }
        };
        self.playlist_loading = next.is_some();
        if !self.playlist_loading {
            self.qishui_playlist_request = None;
        }
        cx.notify();
        next
    }

    pub(super) fn qishui_library_view(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let Some(epoch) = self.providers.qishui.signed_in_epoch() else {
            return shelf_state(
                QrTarget::Qishui.mark(42.0),
                "登录汽水音乐后查看歌单",
                Some(
                    qishui_action("qishui-library-login", "登录", &p, cx).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.start_qr(QrTarget::Qishui, window, cx);
                        },
                    )),
                ),
                &p,
            )
            .into_any_element();
        };
        let collected = self.filter == Filter::Collected;
        let (columns, tile_width) = card_columns(inner);
        let row_height = tile_height(tile_width) + GRID_GAP;
        let Some(shelf) = self
            .qishui_shelf
            .as_ref()
            .filter(|shelf| shelf.epoch == epoch && shelf.collected == collected)
        else {
            return div().into_any_element();
        };
        let busy = shelf.loading();
        let count = shelf.items.len();
        let retry = shelf.next.is_some() && shelf.error.is_some();
        let body = if count > 0 {
            uniform_list(
                ("qishui-library-list", usize::from(collected)),
                count.div_ceil(columns),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    if !this.qishui_shelf.as_ref().is_some_and(|shelf| {
                        shelf.collected == collected
                            && shelf.epoch == epoch
                            && this.providers.qishui.signed_in_epoch() == Some(epoch)
                    }) {
                        return Vec::new();
                    }
                    this.load_visible_qishui_cover(range.start * columns..range.end * columns, cx);
                    let shelf = this.qishui_shelf.as_ref().expect("validated shelf");
                    range
                        .map(|row| {
                            h_flex()
                                .h(px(row_height))
                                .items_start()
                                .gap(px(GRID_GAP))
                                .children(
                                    shelf
                                        .items
                                        .iter()
                                        .enumerate()
                                        .skip(row * columns)
                                        .take(columns)
                                        .map(|(index, item)| {
                                            this.qishui_playlist_card(
                                                item,
                                                shelf
                                                    .track_covers
                                                    .get(&item.id)
                                                    .and_then(Option::as_deref),
                                                index,
                                                epoch,
                                                tile_width,
                                                cx,
                                            )
                                        }),
                                )
                        })
                        .collect()
                }),
            )
            .track_scroll(&shelf.scroll)
            .flex_1()
            .min_h_0()
            .w_full()
            .into_any_element()
        } else if busy {
            h_flex()
                .gap(px(GRID_GAP))
                .children((0..columns).map(|index| tile_skeleton(index, tile_width, &p)))
                .into_any_element()
        } else {
            shelf_state(
                h_flex()
                    .size(px(48.0))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(p.fill)
                    .child(ui::glyph("icons/list-music.svg", 22.0).text_color(p.secondary))
                    .into_any_element(),
                if shelf.error.is_some() {
                    "歌单加载失败"
                } else if collected {
                    "还没有收藏的歌单"
                } else {
                    "还没有创建歌单"
                },
                if retry {
                    Some(
                        ui::push_button("qishui-shelf-more", "重试", true, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_qishui_playlists(cx))),
                    )
                } else if collected && shelf.error.is_none() {
                    Some(
                        ui::push_button("qishui-my-playlists", "我的歌单", false, cx).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.push_history();
                                this.select_filter(Filter::Playlists, cx);
                            }),
                        ),
                    )
                } else {
                    None
                },
                &p,
            )
            .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(8.0))
            .child(body)
            .when(
                shelf.error.is_some() && (count > 0 || shelf.next.is_none()),
                |panel| {
                    panel.child(notice(
                        if shelf.next.is_some() {
                            "暂时无法加载更多歌单".to_owned()
                        } else {
                            shelf.error.clone().unwrap_or_default()
                        },
                        &p,
                    ))
                },
            )
            .when(
                shelf.next.is_some() && (count > 0 || (!busy && !retry)),
                |panel| {
                    panel.child(
                        h_flex().flex_shrink_0().justify_center().pb(px(8.0)).child(
                            ui::push_button(
                                "qishui-shelf-more",
                                if busy {
                                    "加载中…"
                                } else if retry {
                                    "重试"
                                } else {
                                    "加载更多"
                                },
                                false,
                                cx,
                            )
                            .loading(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.load_qishui_playlists(cx))),
                        ),
                    )
                },
            )
            .into_any_element()
    }

    fn qishui_playlist_card(
        &self,
        item: &PlaylistItem,
        track_cover: Option<&str>,
        index: usize,
        epoch: u64,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Control {
        let p = ui::palette(cx);
        let edge = width - 2.0 * TILE_INSET;
        let key = ("qishui-library-playlist", index);
        let hovered = self.home_hover == Some(key);
        let shadow = p.shadow;
        let image = [track_cover, item.cover_url.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|url| {
                self.artwork.update(cx, |cache, cx| {
                    cache.get(url, artwork::ArtworkSize::Medium, cx)
                })
            });
        let cover = div()
            .id(("qishui-playlist-cover", index))
            .relative()
            .size(px(edge))
            .flex_shrink_0()
            .rounded(px(COVER_RADIUS))
            .on_hover(self.hover_listener(key, cx))
            .hover_motion(
                ("qishui-cover-shadow", index),
                hovered,
                move |cover, amount| {
                    cover.shadow(vec![
                        BoxShadow::new(px(0.0), px(7.0 * amount), shadow.opacity(amount))
                            .blur_radius(px(16.0 * amount))
                            .spread_radius(px(-4.0)),
                    ])
                },
            )
            .child(
                div()
                    .size_full()
                    .rounded(px(COVER_RADIUS))
                    .overflow_hidden()
                    .child(match image {
                        Some(image) => img(image)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element(),
                        None => fallback_cover(&item.id, edge, &p).into_any_element(),
                    }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(COVER_RADIUS))
                    .border_1()
                    .border_color(p.glass_edge),
            )
            .child(self.veil(key, COVER_RADIUS, p.hover, p.pressed));

        let item = item.clone();
        tile_frame(Control::new(key, cx).cursor_pointer(), width)
            .child(
                v_flex().size_full().gap(px(8.0)).child(cover).child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .px(px(2.0))
                        .gap(px(3.0))
                        .text_left()
                        .child(
                            div()
                                .w_full()
                                .whitespace_normal()
                                .line_clamp(2)
                                .line_height(px(17.0))
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(item.title.clone()),
                        )
                        .when_some(item.track_count, |column, count| {
                            column.child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(relative(1.2))
                                    .text_color(p.secondary)
                                    .child(format!("{count} 首")),
                            )
                        }),
                ),
            )
            .accessibility_label(format!("打开{}", item.title))
            .tooltip(item.title.clone())
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.on_qishui_library()
                    && this.providers.qishui.signed_in_epoch() == Some(epoch)
                {
                    this.push_history();
                    this.show_qishui_playlist(item.clone(), epoch, window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaylistItem, Shelf};
    use crate::MusicDemo;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, TestAppContext, UniformListScrollHandle, WindowBounds, WindowOptions,
        px, size,
    };
    use std::collections::HashSet;
    use std::sync::Arc;

    #[gpui_kit::test]
    fn qishui_library_uses_platform_navigation_and_keeps_paging_visible(cx: &mut TestAppContext) {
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
        cx.update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(true);
            window.render_frame(cx);
            window.click("library", cx);
            window.render_frame(cx);
            window.click("qishui-source", cx);
            window.render_frame(cx);
            window.find("qishui-library-login");
            let state = window.find("qishui-shelf-state").bounds();
            assert!(state.size.height < window.viewport_size().height / 3.0);
            assert!(window.try_find("qishui-mode-page").is_none());
            view.update(cx, |this, cx| {
                this.providers.qishui.set_test_account();
                this.qishui_shelf = Some(Shelf {
                    epoch: this.providers.qishui.signed_in_epoch().unwrap(),
                    collected: false,
                    items: (0..10)
                        .map(|index| PlaylistItem {
                            id: index.to_string(),
                            title: format!("我的歌单 {index}"),
                            owner_id: None,
                            cover_url: None,
                            track_count: Some(12),
                        })
                        .collect(),
                    ids: HashSet::new(),
                    next: Some("more".into()),
                    cursors: HashSet::new(),
                    error: None,
                    task: None,
                    track_covers: (0..10).map(|index| (index.to_string(), None)).collect(),
                    cover_tasks: Default::default(),
                    request: Arc::new(()),
                    scroll: UniformListScrollHandle::new(),
                });
                cx.notify();
            });
            window.render_frame(cx);
            let item = |index| window.find(("qishui-library-playlist", index)).bounds();
            assert_eq!(item(0usize).top(), item(2usize).top());
            assert!(item(0usize).right() < item(1usize).left());
            assert!(item(2usize).bottom() < item(4usize).top());
            assert!(
                window.find("qishui-shelf-more").bounds().bottom() < window.viewport_size().height
            );
            view.update(cx, |this, cx| {
                this.qishui_shelf.as_mut().unwrap().track_covers.clear();
                this.load_visible_qishui_cover(0..10, cx);
                this.load_visible_qishui_cover(0..10, cx);
                assert_eq!(this.qishui_shelf.as_ref().unwrap().cover_tasks.len(), 2);
            });
            let (sequence, epoch) = view.update(cx, |this, cx| {
                let shelf = this.qishui_shelf.as_ref().unwrap();
                let item = shelf.items[0].clone();
                let epoch = shelf.epoch;
                this.push_history();
                this.begin_qishui_playlist(&item, epoch);
                cx.notify();
                (this.search_sequence, epoch)
            });
            window.render_frame(cx);
            window.find("collection-header");
            window.find("play-all");
            assert!(
                window
                    .try_find(("qishui-library-playlist", 0usize))
                    .is_none()
            );
            view.update(cx, |this, cx| {
                this.finish_qishui_playlist(
                    sequence,
                    epoch,
                    Ok((
                        crate::providers::PlaylistPage {
                            title: "我的歌单 0".into(),
                            creator: String::new(),
                            cover_url: None,
                            total: Some(2),
                            loaded: 1,
                            skipped: 0,
                            limited: false,
                            tracks: vec![crate::Track {
                                title: "歌单歌曲".into(),
                                artist: "艺人".into(),
                                duration: None,
                                input: crate::AudioInput::Qishui(
                                    crate::domain::QishuiTrackId::parse("123").unwrap(),
                                ),
                                cover_url: Some(
                                    "https://p3-luna.douyinpic.com/img/test-song.jpg".into(),
                                ),
                                color: 0x386c72,
                                liked: false,
                            }],
                            next: None,
                        },
                        Some(super::PlaylistDetailCursor::test_continuation(1)),
                    )),
                    cx,
                );
                assert_eq!(
                    this.qishui_shelf.as_ref().unwrap().track_covers["0"].as_deref(),
                    Some("https://p3-luna.douyinpic.com/img/test-song.jpg")
                );
                assert!(this.playback_state.queue.is_empty());
                assert!(this.playlist_loading && this.has_more_playlist_tracks());
                assert_eq!(this.visible_tracks(cx), &[0]);
            });
            window.render_frame(cx);
            window.click("enqueue-all", cx);
            view.update(cx, |this, cx| {
                assert_eq!(this.playback.read(cx).state().queue[0].title, "歌单歌曲");
            });
            view.update(cx, |this, cx| {
                let mut track = this.online_results[0].clone();
                track.title = "第二页歌曲".into();
                this.finish_qishui_playlist(
                    sequence,
                    epoch,
                    Ok((
                        crate::providers::PlaylistPage {
                            title: "我的歌单 0".into(),
                            creator: String::new(),
                            cover_url: None,
                            total: Some(2),
                            loaded: 2,
                            skipped: 0,
                            limited: false,
                            tracks: vec![track],
                            next: None,
                        },
                        None,
                    )),
                    cx,
                );
                assert_eq!(this.visible_tracks(cx), &[0, 1]);
                assert_eq!(this.online_results[1].title, "第二页歌曲");
                assert_eq!(this.playback.read(cx).state().queue.len(), 1);
                assert!(!this.playlist_loading && !this.has_more_playlist_tracks());
            });
            window.click("back", cx);
            window.render_frame(cx);
            window.find(("qishui-library-playlist", 0usize));
            view.update(cx, |this, cx| {
                this.finish_qishui_playlist(sequence, epoch, Err("过期结果".into()), cx);
                assert!(!this.on_qishui_detail());
                assert!(this.message.is_none());
            });
            window.click("account", cx);
            window.render_frame(cx);
            window.find("logout-qishui");
            assert!(window.try_find("qishui-playlists").is_none());
            window.click("account", cx);
            window.render_frame(cx);
            window.click("collected", cx);
            view.update(cx, |this, cx| {
                assert!(this.on_qishui_library());
                assert!(this.filter == crate::Filter::Collected);
                this.providers.qishui = Arc::default();
                cx.notify();
            });
            window.render_frame(cx);
            window.find("qishui-library-login");
            assert!(window.try_find("collection-albums").is_none());
            window.click("qq", cx);
            window.render_frame(cx);
            window.find("collection-albums");
            assert!(window.try_find("qishui-library-login").is_none());
        })
        .unwrap();
    }
}
