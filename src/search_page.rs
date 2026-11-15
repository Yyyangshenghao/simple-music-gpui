//! 搜索页：同一关键词在各平台独立搜索、分别保留结果；未搜索时展示最近搜索与平台热搜。
//! 结果只在本次运行内保留，不写入存档；只有提交过的关键词作为“最近搜索”写入存档，可逐条或全部清除。
use super::interface::{
    CONTENT_MAX, HEADER_GAP, PAGE_BOTTOM, PAGE_TOP, SECTION_GAP, SECTION_HEAD_GAP, empty_state,
    notice, page_title, section_header, track_skeleton,
};
use super::*;
use std::array;

/// 搜索页空状态显示的最近搜索条数；存档保留更多，便于去重后仍有内容。
const RECENT_SHOWN: usize = 12;

/// 单个平台对当前关键词的搜索结果。
#[derive(Default)]
struct Results {
    /// 这份结果对应的关键词与账号 epoch；与当前不一致时需要重搜。
    query: String,
    epoch: u64,
    tracks: Vec<Track>,
    loading: bool,
    error: Option<String>,
    /// 每次发起递增，迟到的旧回执不覆盖新结果。
    sequence: u64,
}

/// 单个平台的热搜词；本次运行只自动读取一次，失败后由用户重试。
#[derive(Default)]
struct Hot {
    words: Vec<String>,
    loading: bool,
    loaded: bool,
    error: Option<String>,
}

pub(crate) struct SearchPage {
    /// 当前显示的平台分栏。
    pub(crate) source: OnlineSource,
    /// 最近一次提交的关键词；空串表示显示热搜。
    pub(crate) query: String,
    results: [Results; 2],
    hot: [Hot; 2],
    /// 上一帧是否渲染在搜索页；用于在离开的那一帧交还搜索框焦点。
    rendered_search: bool,
}

impl SearchPage {
    pub(crate) fn new(source: OnlineSource) -> Self {
        Self {
            source,
            query: String::new(),
            results: array::from_fn(|_| Results::default()),
            hot: array::from_fn(|_| Hot::default()),
            rendered_search: false,
        }
    }

    /// 当前平台分栏的结果。
    pub(crate) fn tracks(&self) -> &[Track] {
        &self.results[self.source.index()].tracks
    }

    /// 所有平台分栏的结果，用于同步喜欢状态。
    pub(crate) fn tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
        self.results
            .iter_mut()
            .flat_map(|results| results.tracks.iter_mut())
    }

    fn needs_search(&self, source: OnlineSource, epoch: u64) -> bool {
        let results = &self.results[source.index()];
        !self.query.is_empty()
            && !results.loading
            && (results.query != self.query || results.epoch != epoch)
    }

    fn needs_hot(&self, source: OnlineSource) -> bool {
        let hot = &self.hot[source.index()];
        self.query.is_empty() && !hot.loading && !hot.loaded
    }

    /// 开始一次搜索，返回本次的序号。
    fn begin(&mut self, source: OnlineSource, epoch: u64) -> u64 {
        let query = self.query.clone();
        let results = &mut self.results[source.index()];
        results.sequence += 1;
        results.query = query;
        results.epoch = epoch;
        results.tracks.clear();
        results.error = None;
        results.loading = true;
        results.sequence
    }

    /// 接收回执；序号过期的旧请求不改变任何状态。账号已变化时只结束加载，等待按新账号重搜。
    fn finish(
        &mut self,
        source: OnlineSource,
        sequence: u64,
        current_account: bool,
        result: Result<Vec<Track>, String>,
    ) -> bool {
        let results = &mut self.results[source.index()];
        if results.sequence != sequence {
            return false;
        }
        results.loading = false;
        if !current_account {
            results.epoch = u64::MAX;
            return false;
        }
        match result {
            Ok(tracks) => {
                results.tracks = tracks;
                true
            }
            Err(error) => {
                results.error = Some(error);
                false
            }
        }
    }
}

impl MusicDemo {
    /// 进入搜索页并聚焦页内搜索框；默认显示最近选中平台的分栏。
    pub(crate) fn open_search_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_lyrics(cx);
        if self.page != Page::Search {
            self.push_history();
            self.search_page.source = self.library_source;
            self.select_filter(Filter::Search, cx);
        }
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    /// 搜索框按 Enter：在当前平台分栏重新搜索；空关键词回到热搜。
    pub(crate) fn submit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        if !query.is_empty() {
            self.library
                .update(cx, |library, cx| library.record_search(&query, cx));
        }
        self.search_page.query = query;
        if !self.search_page.query.is_empty() {
            self.run_search(self.search_page.source, window, cx);
        }
        cx.notify();
    }

    /// 点热搜词：填入搜索框并搜索。
    fn search_keyword(&mut self, word: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value(word, window, cx));
        self.submit_search(window, cx);
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search_page.query.clear();
        cx.notify();
    }

    /// 渲染时补齐当前分栏：未搜索读热搜，关键词或账号变化后重搜。
    pub(crate) fn ensure_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lyrics_open {
            return;
        }
        let was_search = std::mem::replace(
            &mut self.search_page.rendered_search,
            self.page == Page::Search,
        );
        if self.page != Page::Search {
            if !self.search.read(cx).focus_handle(cx).is_focused(window) {
                return;
            }
            if was_search {
                // 刚离开搜索页时把焦点交还主视图，再次点击工具栏搜索框才会重新进入搜索页。
                window.focus(&self.focus, cx);
                return;
            }
            // 搜索框在其他页获得焦点（点击或 Tab）：与 Focus 事件同一入口，重复调用无副作用。
            self.open_search_page(window, cx);
            self.search_page.rendered_search = true;
        }
        let source = self.search_page.source;
        if self.search_page.needs_hot(source) {
            self.load_hot(source, window, cx);
        }
        if self
            .search_page
            .needs_search(source, self.providers.epoch(source))
        {
            self.run_search(source, window, cx);
        }
    }

    fn run_search(&mut self, source: OnlineSource, window: &mut Window, cx: &mut Context<Self>) {
        let epoch = self.providers.epoch(source);
        let sequence = self.search_page.begin(source, epoch);
        if self.filter == Filter::Search && self.search_page.source == source {
            self.rebuild_track_list();
        }
        let query = self.search_page.query.clone();
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.search(source, &query, epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                this.finish_search(source, sequence, epoch, result);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_search(
        &mut self,
        source: OnlineSource,
        sequence: u64,
        epoch: u64,
        result: Result<Vec<Track>, String>,
    ) {
        let result = result.map(|mut tracks| {
            for track in &mut tracks {
                track.liked = self
                    .tracks
                    .iter()
                    .any(|existing| existing.liked && existing.same_song(track));
            }
            tracks
        });
        let current = self.providers.is_current(source, epoch);
        if self.search_page.finish(source, sequence, current, result)
            && self.filter == Filter::Search
            && self.search_page.source == source
        {
            self.rebuild_track_list();
        }
    }

    fn load_hot(&mut self, source: OnlineSource, window: &mut Window, cx: &mut Context<Self>) {
        let hot = &mut self.search_page.hot[source.index()];
        hot.loading = true;
        hot.error = None;
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.hot_keywords(source));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                let hot = &mut this.search_page.hot[source.index()];
                hot.loading = false;
                hot.loaded = true;
                match result {
                    Ok(words) => hot.words = words,
                    Err(error) => hot.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn search_view(
        &self,
        gutter: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.search_page.source;
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let query = &self.search_page.query;
        let results = &self.search_page.results[source.index()];
        let count = results.tracks.len();
        let has_tracks =
            !query.is_empty() && !results.loading && results.error.is_none() && count > 0;
        // 页头只放关键词、数量与平台；搜索中与失败由正文表达，不写进副标题。
        let title = if query.is_empty() {
            page_title(
                "搜索",
                Some(format!("在{}中搜索歌曲或歌手 · ⌘F", source.label())),
                &p,
            )
        } else {
            page_title(
                format!("“{query}”"),
                Some(if has_tracks {
                    format!("{count} 首 · {}", source.label())
                } else {
                    source.label().to_string()
                }),
                &p,
            )
        };
        // 输入框在工具栏尾部；页内只保留标题与结果操作，避免两个搜索框争夺焦点。
        let header = h_flex()
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .items_end()
            .justify_between()
            .gap(px(12.0))
            .child(title)
            .when(!query.is_empty(), |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(px(8.0))
                        .when(has_tracks, |actions| {
                            actions
                                .child(
                                    ui::push_button("play-all", "播放全部", true, cx)
                                        .icon(Icon::new(IconName::Play).size(px(13.0)))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(index) =
                                                this.visible_tracks(cx).first().copied()
                                            {
                                                this.play_track(index, window, cx);
                                            }
                                        })),
                                )
                                .child(
                                    ui::push_button("enqueue-all", "加入队列", false, cx)
                                        .icon(Icon::new(IconName::Plus).size(px(13.0)))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let tracks = this.displayed_tracks().to_vec();
                                            let result = this.playback.update(cx, |core, cx| {
                                                core.enqueue(tracks, false, cx)
                                            });
                                            this.acknowledge(result, window, cx);
                                        })),
                                )
                        })
                        .child(
                            ui::push_button("clear-search", "清除搜索", false, cx).on_click(
                                cx.listener(|this, _, window, cx| this.clear_search(window, cx)),
                            ),
                        ),
                )
            });
        let message = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone());
        let body = if query.is_empty() {
            self.hot_view(cx)
        } else if results.loading {
            // 与结果等尺寸的骨架：表头先到位，结果到达时不跳动。
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(px(4.0))
                .overflow_hidden()
                .child(self.column_header(false, cx))
                .children((0..8).map(|index| track_skeleton(("search-skeleton", index), &p)))
                .into_any_element()
        } else if let Some(error) = &results.error {
            empty_state(
                "icons/search.svg",
                "搜索没有完成",
                error.clone(),
                Some(
                    ui::push_button("retry-search", "重新搜索", true, cx).on_click(
                        cx.listener(move |this, _, window, cx| this.run_search(source, window, cx)),
                    ),
                ),
                &p,
            )
            .into_any_element()
        } else if count == 0 {
            empty_state(
                "icons/search.svg",
                "未找到相关歌曲",
                "可修改关键词，或切换到其他平台查看",
                None,
                &p,
            )
            .into_any_element()
        } else {
            v_flex()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .gap(px(4.0))
                .child(self.column_header(false, cx))
                .child(
                    uniform_list(
                        "tracks",
                        count,
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range.map(|row| this.track_row(row, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.tracks_scroll)
                    .flex_1()
                    .h_full(),
                )
                .children(self.locate_button(self.current_row(cx), cx))
                .into_any_element()
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .justify_center()
            .px(px(gutter))
            .child(
                v_flex()
                    .w(px(inner))
                    .min_w_0()
                    .h_full()
                    .pt(px(PAGE_TOP))
                    .gap(px(HEADER_GAP))
                    .child(header)
                    .when_some(message, |view, message| view.child(notice(message, &p)))
                    .child(body),
            )
            .into_any_element()
    }

    /// 未搜索时的正文：最近搜索与热门搜索两个分区，胶囊自动换行，点击即搜。
    fn hot_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.search_page.source;
        let hot = &self.search_page.hot[source.index()];
        let content = if hot.loading || !hot.loaded {
            // 胶囊骨架：宽度错落，只在加载期间呼吸。
            h_flex()
                .flex_wrap()
                .gap(px(8.0))
                .children(
                    [88.0, 64.0, 112.0, 72.0, 96.0, 56.0, 104.0, 80.0]
                        .into_iter()
                        .enumerate()
                        .map(|(index, width)| {
                            div()
                                .w(px(width))
                                .h(px(28.0))
                                .rounded_full()
                                .bg(p.fill)
                                .pulse(("hot-skeleton", index))
                        }),
                )
                .into_any_element()
        } else if let Some(error) = &hot.error {
            h_flex()
                .gap(px(12.0))
                .child(notice(error.clone(), &p).flex_1())
                .child(ui::push_button("retry-hot", "重试", false, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.load_hot(source, window, cx)),
                ))
                .into_any_element()
        } else if hot.words.is_empty() {
            div()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child("平台暂未返回热搜，可直接在右上角搜索框输入关键词")
                .into_any_element()
        } else {
            h_flex()
                .flex_wrap()
                .gap(px(8.0))
                .children(
                    hot.words
                        .iter()
                        .enumerate()
                        .map(|(index, word)| self.hot_chip(index, word.clone(), cx)),
                )
                .into_any_element()
        };
        let searches = self.library.read(cx).searches().clone();
        let recent = (!searches.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap(px(SECTION_HEAD_GAP))
                .child(section_header(
                    "最近搜索",
                    Some(
                        ui::push_button("clear-searches", "清除", false, cx)
                            .h(px(26.0))
                            .tooltip("清除最近搜索记录")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.library
                                    .update(cx, |library, cx| library.clear_searches(cx));
                            })),
                    ),
                    &p,
                ))
                .child(
                    h_flex().flex_wrap().gap(px(8.0)).children(
                        searches
                            .iter()
                            .take(RECENT_SHOWN)
                            .enumerate()
                            .map(|(index, word)| self.recent_search_chip(index, word.clone(), cx)),
                    ),
                )
        });
        v_flex()
            .id("search-home")
            .flex_1()
            .min_h_0()
            .w_full()
            .pb(px(PAGE_BOTTOM))
            .gap(px(SECTION_GAP))
            .overflow_y_scroll()
            .track_scroll(&self.browse_scroll)
            .children(recent)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(SECTION_HEAD_GAP))
                    .child(section_header("热门搜索", None, &p))
                    .child(content),
            )
            .into_any_element()
    }

    /// 热搜词：与最近搜索同款胶囊，前置名次；前三名用强调色与字重共同标出。
    fn hot_chip(&self, index: usize, word: String, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let key = ("hot-word", index);
        let top = index < 3;
        h_flex()
            .id(key)
            .test_support()
            .h(px(28.0))
            .pl(px(10.0))
            .pr(px(12.0))
            .gap(px(6.0))
            .rounded_full()
            .bg(p.fill)
            .relative()
            .cursor_pointer()
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 14.0, p.hover, p.pressed))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(if top {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if top { p.accent } else { p.tertiary })
                    .child((index + 1).to_string()),
            )
            .child(
                div()
                    .max_w(px(220.0))
                    .truncate()
                    .text_size(px(13.0))
                    .text_color(p.text)
                    .child(word.clone()),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.search_keyword(word.clone(), window, cx)
                }),
            )
            .into_any_element()
    }

    /// 最近搜索词：点击文字重新搜索，悬停时淡入的 × 单独移除该条。
    fn recent_search_chip(&self, index: usize, word: String, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let remove = word.clone();
        h_flex()
            .id(("recent-search", index))
            .test_support()
            .h(px(28.0))
            .pl(px(10.0))
            .pr(px(4.0))
            .gap(px(4.0))
            .rounded_full()
            .bg(p.fill)
            .relative()
            .cursor_pointer()
            .on_hover(self.hover_listener(("recent-search", index), cx))
            .child(self.veil(("recent-search", index), 14.0, p.hover, p.pressed))
            .child(
                Icon::new(IconName::Search)
                    .size(px(11.0))
                    .text_color(p.tertiary),
            )
            .child(
                div()
                    .max_w(px(220.0))
                    .truncate()
                    .text_size(px(13.0))
                    .text_color(p.text)
                    .child(word.clone()),
            )
            .child(
                div()
                    .child(
                        Control::new(("remove-search", index), cx)
                            .foreground(p.secondary)
                            .hover_foreground(p.text)
                            .size(px(20.0))
                            .rounded_full()
                            .child(div().text_size(px(12.0)).child("×"))
                            .accessibility_label(format!("移除最近搜索“{word}”"))
                            .tooltip("移除这条记录")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let remove = remove.clone();
                                this.library
                                    .update(cx, |library, cx| library.remove_search(&remove, cx));
                            })),
                    )
                    .hover_motion(
                        ("recent-search-remove", index),
                        self.home_hover == Some(("recent-search", index)),
                        |zone, amount| zone.opacity(amount),
                    ),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.search_keyword(word.clone(), window, cx)
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::SearchPage;
    use crate::library::{OnlineSource, demo_tracks};
    use crate::{MusicDemo, Page};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

    #[test]
    fn results_are_kept_per_source_and_stale_replies_are_dropped() {
        let (netease, qq) = (OnlineSource::Netease, OnlineSource::Qq);
        let mut page = SearchPage::new(netease);
        assert!(page.needs_hot(netease));
        assert!(!page.needs_search(netease, 0), "未提交关键词不搜索");
        page.query = "晴天".into();
        assert!(!page.needs_hot(netease), "已有关键词时不读热搜");
        assert!(page.needs_search(netease, 0));

        let old = page.begin(netease, 0);
        let new = page.begin(netease, 0);
        assert!(!page.needs_search(netease, 0), "加载中不重复发起");
        page.finish(netease, old, true, Ok(demo_tracks()));
        assert!(page.tracks().is_empty(), "旧序号回执不覆盖新请求");
        page.finish(netease, new, true, Ok(demo_tracks()[..1].to_vec()));
        assert_eq!(page.tracks().len(), 1);
        assert!(!page.needs_search(netease, 0));

        // 另一平台分栏独立：切过去才按同一关键词补搜，不影响已有结果。
        page.source = qq;
        assert!(page.tracks().is_empty());
        assert!(page.needs_search(qq, 0));
        let sequence = page.begin(qq, 0);
        page.finish(qq, sequence, true, Err("QQ 搜索失败".into()));
        assert!(!page.needs_search(qq, 0), "失败后等待用户重试，不自动循环");
        page.source = netease;
        assert_eq!(page.tracks().len(), 1);

        // 新关键词让所有分栏过期；账号变化后旧结果需要重搜。
        assert!(page.needs_search(netease, 1), "账号 epoch 变化后重搜");
        let sequence = page.begin(netease, 1);
        page.finish(netease, sequence, false, Ok(demo_tracks()));
        assert!(page.tracks().is_empty(), "账号已变化的回执被丢弃");
        assert!(page.needs_search(netease, 2));
        page.query = "稻香".into();
        assert!(page.needs_search(qq, 0));
    }

    #[gpui_kit::test]
    fn search_page_keeps_results_across_pages_and_sources(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            cx.bind_keys([gpui_kit::KeyBinding::new("cmd-f", crate::FocusSearch, None)])
        });
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(960.0), px(620.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
            )
            .unwrap()
        });
        let (netease, qq) = (OnlineSource::Netease, OnlineSource::Qq);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 最小宽度下两段导航、工具栏搜索框与平台、账号控件都可点到；点搜索框即进入搜索页。
            window.click("search", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).page == Page::Search);
            window.render_frame(cx);
            assert!(view.read(cx).search_page.hot[0].loading, "进入即读取热搜");
            view.update(cx, |view, _| {
                let hot = &mut view.search_page.hot[0];
                hot.loading = false;
                hot.loaded = true;
                hot.words = vec!["晴天".into()];
            });
            window.render_frame(cx);
            window.click(("hot-word", 0usize), cx);
            assert_eq!(window.find("search").value(), Some("晴天"));
            assert!(view.read(cx).search_page.results[0].loading);
            // 搜索中是曲目骨架；结果操作等结果到了才出现，清除入口一直在。
            window.render_frame(cx);
            assert!(window.try_find(("search-skeleton", 7usize)).is_some());
            assert!(window.try_find("play-all").is_none());
            window.find("clear-search");
            view.update(cx, |view, _| {
                let sequence = view.search_page.results[0].sequence;
                let epoch = view.providers.epoch(netease);
                view.finish_search(netease, sequence, epoch, Ok(demo_tracks()));
            });
            window.render_frame(cx);
            let count = demo_tracks().len();
            assert_eq!(view.read(cx).visible_tracks(cx).len(), count);
            // 结果操作并入页头，最小宽度下与“清除搜索”同一行。
            assert!(window.try_find(("search-skeleton", 0usize)).is_none());
            assert_eq!(
                window.find("play-all").bounds().center().y,
                window.find("clear-search").bounds().center().y
            );

            // 切到 QQ 分栏按同一关键词补搜，网易结果保留。
            window.click("qq", cx);
            window.render_frame(cx);
            assert!(view.read(cx).search_page.results[1].loading);
            assert_eq!(view.read(cx).search_page.results[0].tracks.len(), count);

            // 离开再回来，结果仍在；平台分栏沿用最近选择。
            window.click("library", cx);
            assert!(view.read(cx).page == Page::Library);
            window.render_frame(cx);
            window.click("search", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            assert!(
                view.read(cx).page == Page::Search,
                "离开后再次点击搜索框仍能进入"
            );
            assert!(view.read(cx).search_page.source == qq);
            window.render_frame(cx);
            window.click("netease", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), demo_tracks().len());
            window.click("back", cx);
            assert!(view.read(cx).page == Page::Library);
            // 提交过的关键词记入最近搜索。
            assert_eq!(
                view.read(cx).library.read(cx).searches().as_slice(),
                ["晴天"]
            );
            window.click("explore", cx);
            window.render_frame(cx);
            window.press("cmd-f", cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).page == Page::Search, "⌘F 进入搜索页");
            window.render_frame(cx);
            window.click("clear-search", cx);
            window.render_frame(cx);
            assert!(window.try_find(("recent-search", 0usize)).is_some());
            window.click("search", cx);
            window.input("稻香", cx);
            window.press("enter", cx);
        })
        .unwrap();
        // 输入事件在本次更新结束后才派发给订阅者。
        cx.update_window(handle, |_, window, cx| {
            assert_eq!(view.read(cx).search_page.query, "稻香");
            assert!(view.read(cx).search_page.results[0].loading);
            assert_eq!(
                view.read(cx).library.read(cx).searches().as_slice(),
                ["稻香", "晴天"]
            );
            window.render_frame(cx);
            window.click("clear-search", cx);
            assert!(view.read(cx).search_page.query.is_empty());
            assert_eq!(window.find("search").value(), Some(""));
            // 点最近搜索重新搜索；清除后空状态只剩热搜。
            window.render_frame(cx);
            window.click(("recent-search", 1usize), cx);
            assert_eq!(view.read(cx).search_page.query, "晴天");
            window.render_frame(cx);
            window.click("clear-search", cx);
            window.render_frame(cx);
            window.click("clear-searches", cx);
            assert!(view.read(cx).library.read(cx).searches().is_empty());
            window.render_frame(cx);
            assert!(window.try_find(("recent-search", 0usize)).is_none());
        })
        .unwrap();
    }
}
