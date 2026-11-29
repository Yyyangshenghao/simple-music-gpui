//! 搜索页：同一关键词在各平台独立搜索、分别保留结果；未搜索时展示最近搜索与平台热搜。
//! 结果和滚动位置随窗口保留；提交过的关键词作为“最近搜索”写入存档，可逐条或全部清除。
use super::interface::{
    CONTENT_MAX, HEADER_GAP, PAGE_BOTTOM, PAGE_TOP, SECTION_GAP, SECTION_HEAD_GAP, empty_state,
    notice, section_header, track_skeleton,
};
use super::*;
use crate::providers::{CARD_MAX_PAGES, CardPage, SEARCH_QUERY_MAX_CHARS, SearchCard, SearchKind};
use crate::segment_strip::{SegmentItem, segmented_choice};
use crate::view_components::card_columns;
use std::array;

/// 搜索页空状态显示的最近搜索条数；存档保留更多，便于去重后仍有内容。
const RECENT_SHOWN: usize = 12;

/// 单个平台、单个分类对当前关键词的搜索结果。
struct Results<T> {
    /// 这份结果对应的关键词与账号 epoch；与当前不一致时需要重搜。
    query: String,
    epoch: u64,
    items: Vec<T>,
    loading: bool,
    error: Option<String>,
    /// 每次发起递增，迟到的旧回执不覆盖新结果。
    sequence: u64,
    task: Option<Task<()>>,
    /// 卡片结果：平台声明还有下一页、下一页页码与“加载更多”的状态。单曲不分页。
    more: bool,
    next_page: usize,
    loading_more: bool,
    more_error: Option<String>,
}

impl<T> Default for Results<T> {
    fn default() -> Self {
        Self {
            query: String::new(),
            epoch: 0,
            items: Vec::new(),
            loading: false,
            error: None,
            sequence: 0,
            task: None,
            more: false,
            next_page: 0,
            loading_more: false,
            more_error: None,
        }
    }
}

impl<T> Results<T> {
    fn needs(&self, query: &str, epoch: u64) -> bool {
        !query.is_empty() && (self.query != query || self.epoch != epoch)
    }

    fn begin(&mut self, query: &str, epoch: u64) -> u64 {
        self.task = None;
        self.sequence += 1;
        self.query = query.to_string();
        self.epoch = epoch;
        self.items.clear();
        self.error = None;
        self.loading = true;
        self.more = false;
        self.next_page = 0;
        self.loading_more = false;
        self.more_error = None;
        self.sequence
    }

    /// 接收回执；序号过期的旧请求不改变任何状态。账号已变化时只结束加载，等待按新账号重搜。
    fn finish(
        &mut self,
        sequence: u64,
        current_account: bool,
        result: Result<Vec<T>, String>,
    ) -> bool {
        if self.sequence != sequence {
            return false;
        }
        self.task = None;
        self.loading = false;
        if !current_account {
            self.epoch = u64::MAX;
            return false;
        }
        match result {
            Ok(items) => {
                self.items = items;
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }
}

impl Results<SearchCard> {
    /// 接收一页卡片：首页替换、后续页按 ID 去重追加。旧序号或账号已变化的回执不改变结果。
    fn finish_page(
        &mut self,
        sequence: u64,
        current_account: bool,
        result: Result<CardPage, String>,
    ) -> bool {
        if self.sequence != sequence {
            return false;
        }
        self.task = None;
        let append = self.loading_more;
        self.loading = false;
        self.loading_more = false;
        if !current_account {
            self.epoch = u64::MAX;
            return false;
        }
        match result {
            Ok(page) => {
                if !append {
                    self.items.clear();
                }
                for card in page.cards {
                    if !self.items.iter().any(|existing| existing.id == card.id) {
                        self.items.push(card);
                    }
                }
                self.more = page.more;
                self.next_page += 1;
                true
            }
            Err(error) => {
                if append {
                    self.more_error = Some(error);
                } else {
                    self.error = Some(error);
                }
                false
            }
        }
    }

    /// 开始读取下一页；正在读取或没有下一页时返回 None。返回本次序号与页码。
    fn begin_more(&mut self) -> Option<(u64, usize)> {
        if self.loading || self.loading_more || !self.more {
            return None;
        }
        self.loading_more = true;
        self.more_error = None;
        Some((self.sequence, self.next_page))
    }
}

/// 歌手详情的专辑分区：按 30 张一页读取，结果绑定歌手、来源与发起时的账号 epoch。
pub(crate) struct ArtistAlbums {
    /// 每次打开歌手详情唯一；重开同一歌手时旧实例的回执靠它丢弃（序号会从 0 重新计）。
    token: u64,
    source: OnlineSource,
    id: String,
    epoch: u64,
    /// 当前显示专辑分区（否则为热门歌曲）。
    pub(crate) albums_tab: bool,
    albums: Results<SearchCard>,
    /// 已发起过首次读取；切到专辑分区时才读，失败后由用户重试。
    started: bool,
    scroll: UniformListScrollHandle,
}

impl ArtistAlbums {
    pub(crate) fn new(source: OnlineSource, id: String, epoch: u64, albums_tab: bool) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            token: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            source,
            id,
            epoch,
            albums_tab,
            albums: Results::default(),
            started: false,
            scroll: UniformListScrollHandle::new(),
        }
    }
}

/// 单个平台的热搜词；本次运行只自动读取一次，失败后由用户重试。
#[derive(Default)]
struct Hot {
    words: Vec<String>,
    loading: bool,
    loaded: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchSource {
    Online(OnlineSource),
    Qishui,
}

impl SearchSource {
    fn index(self) -> usize {
        match self {
            Self::Online(source) => source.index(),
            Self::Qishui => 2,
        }
    }

    fn epoch(self, providers: &crate::providers::Providers) -> u64 {
        match self {
            Self::Online(source) => providers.epoch(source),
            // 汽水搜索始终走游客接口，与登录态无关。
            Self::Qishui => 0,
        }
    }
}

pub(crate) struct SearchPage {
    /// 当前显示的平台分栏。
    pub(crate) source: SearchSource,
    /// 网易云与 QQ 共用的分类，汽水分栏固定为歌曲。
    kind: SearchKind,
    /// 最近一次提交的关键词；空串表示显示热搜。
    pub(crate) query: String,
    results: [Results<Track>; 3],
    /// 歌单、专辑、歌手三类卡片结果，按平台与分类分别保留。
    cards: [[Results<SearchCard>; 3]; 2],
    /// 歌曲列表和卡片网格按平台、分类分别保留位置。
    scroll: [[UniformListScrollHandle; 4]; 3],
    hot: [Hot; 2],
    visited: bool,
}

fn search_failure(
    query: &str,
    p: &ui::Palette,
    cx: &mut Context<MusicDemo>,
    retry: impl Fn(&mut MusicDemo, &mut Window, &mut Context<MusicDemo>) + 'static,
) -> Div {
    if query.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return empty_state(
            "icons/search.svg",
            format!("关键词最多 {SEARCH_QUERY_MAX_CHARS} 个字符"),
            "",
            None,
            p,
        );
    }
    empty_state(
        "icons/search.svg",
        "暂时无法搜索",
        "",
        Some(
            ui::push_button("retry-search", "重试", true, cx)
                .on_click(cx.listener(move |this, _, window, cx| retry(this, window, cx))),
        ),
        p,
    )
}

impl SearchPage {
    pub(crate) fn new(source: OnlineSource) -> Self {
        Self {
            source: SearchSource::Online(source),
            kind: SearchKind::Songs,
            query: String::new(),
            results: array::from_fn(|_| Results::default()),
            cards: array::from_fn(|_| array::from_fn(|_| Results::default())),
            scroll: array::from_fn(|_| array::from_fn(|_| UniformListScrollHandle::new())),
            hot: array::from_fn(|_| Hot::default()),
            visited: false,
        }
    }

    pub(crate) fn kind(&self) -> SearchKind {
        match self.source {
            SearchSource::Online(_) => self.kind,
            SearchSource::Qishui => SearchKind::Songs,
        }
    }

    pub(crate) fn scroll(
        &self,
        source: SearchSource,
        kind: SearchKind,
    ) -> &UniformListScrollHandle {
        &self.scroll[source.index()][kind.index()]
    }

    /// 当前平台分栏的结果。
    pub(crate) fn tracks(&self) -> &[Track] {
        &self.results[self.source.index()].items
    }

    /// 所有平台分栏的结果，用于同步喜欢状态。
    pub(crate) fn tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
        self.results
            .iter_mut()
            .flat_map(|results| results.items.iter_mut())
    }

    /// 卡片分类在数组中的位置；单曲没有卡片。
    fn card_slot(kind: SearchKind) -> Option<usize> {
        kind.index().checked_sub(1)
    }

    fn card_results(&self, source: OnlineSource, kind: SearchKind) -> Option<&Results<SearchCard>> {
        Some(&self.cards[source.index()][Self::card_slot(kind)?])
    }

    fn card_results_mut(
        &mut self,
        source: OnlineSource,
        kind: SearchKind,
    ) -> Option<&mut Results<SearchCard>> {
        Some(&mut self.cards[source.index()][Self::card_slot(kind)?])
    }

    /// 当前平台与分类是否需要按当前关键词（重新）搜索。
    fn needs_search(&self, source: SearchSource, epoch: u64) -> bool {
        let cards = match source {
            SearchSource::Online(source) => self.card_results(source, self.kind),
            SearchSource::Qishui => None,
        };
        match cards {
            Some(cards) => cards.needs(&self.query, epoch),
            None => self.results[source.index()].needs(&self.query, epoch),
        }
    }

    fn needs_hot(&self, source: OnlineSource) -> bool {
        let hot = &self.hot[source.index()];
        self.query.is_empty() && !hot.loading && !hot.loaded
    }

    /// 开始一次单曲搜索，返回本次的序号。
    fn begin(&mut self, source: SearchSource, epoch: u64) -> u64 {
        let query = self.query.clone();
        self.scroll(source, SearchKind::Songs)
            .scroll_to_item_strict(0, ScrollStrategy::Top);
        self.results[source.index()].begin(&query, epoch)
    }

    fn finish(
        &mut self,
        source: SearchSource,
        sequence: u64,
        current_account: bool,
        result: Result<Vec<Track>, String>,
    ) -> bool {
        self.results[source.index()].finish(sequence, current_account, result)
    }

    /// 开始一次卡片搜索；网格回到顶部。
    fn begin_cards(&mut self, source: OnlineSource, kind: SearchKind, epoch: u64) -> Option<u64> {
        let query = self.query.clone();
        let sequence = self.card_results_mut(source, kind)?.begin(&query, epoch);
        self.scroll(SearchSource::Online(source), kind)
            .scroll_to_item_strict(0, ScrollStrategy::Top);
        Some(sequence)
    }
}

impl MusicDemo {
    /// 顶栏回到搜索页，保留上次选中的平台和分类。
    pub(crate) fn open_search_page(
        &mut self,
        focus_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_lyrics(cx);
        let entering = self.page != Page::Search;
        if entering {
            self.push_history();
            if !self.search_page.visited {
                self.search_page.source =
                    if self.filter == Filter::Qishui || self.on_qishui_library() {
                        SearchSource::Qishui
                    } else {
                        SearchSource::Online(self.library_source)
                    };
                self.search_page.visited = true;
            }
            self.select_filter(Filter::Search, cx);
        }
        if focus_input || (entering && self.search_page.query.is_empty()) {
            self.search.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// 搜索框按 Enter：在当前平台分栏重新搜索；空关键词回到热搜。
    pub(crate) fn submit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Search {
            return;
        }
        let query = self.search.read(cx).value().trim().to_string();
        if !query.is_empty() {
            self.library
                .update(cx, |library, cx| library.record_search(&query, cx));
        }
        self.search_page.query = query;
        if !self.search_page.query.is_empty() {
            self.run_current_search(self.search_page.source, window, cx);
        }
        cx.notify();
    }

    /// 按当前分类发起搜索：单曲进曲目列表，其余进卡片网格。
    fn run_current_search(
        &mut self,
        source: SearchSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (source, self.search_page.kind()) {
            (SearchSource::Online(source), kind) if kind != SearchKind::Songs => {
                self.run_card_search(source, kind, window, cx);
            }
            _ => self.run_search(source, window, cx),
        }
    }

    pub(crate) fn select_search_source(&mut self, source: SearchSource, cx: &mut Context<Self>) {
        if self.search_page.source != source {
            self.search_page.source = source;
            self.track_menu = None;
            self.rebuild_track_list();
            cx.notify();
        }
    }

    /// 切换结果分类；该分类没有当前关键词的结果时由渲染补搜。
    fn select_search_kind(&mut self, kind: SearchKind, cx: &mut Context<Self>) {
        if self.search_page.kind == kind {
            return;
        }
        self.search_page.kind = kind;
        self.track_menu = None;
        self.rebuild_track_list();
        cx.notify();
    }

    fn run_card_search(
        &mut self,
        source: OnlineSource,
        kind: SearchKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.providers.epoch(source);
        let Some(sequence) = self.search_page.begin_cards(source, kind, epoch) else {
            return;
        };
        let query = self.search_page.query.clone();
        self.fetch_cards(source, kind, sequence, 0, epoch, query, window, cx);
    }

    /// 卡片结果的下一页；结果追加到当前列表，失败只在网格底部提示重试。
    fn load_more_cards(
        &mut self,
        source: OnlineSource,
        kind: SearchKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(results) = self.search_page.card_results_mut(source, kind) else {
            return;
        };
        let epoch = results.epoch;
        let query = results.query.clone();
        let Some((sequence, page)) = results.begin_more() else {
            return;
        };
        self.fetch_cards(source, kind, sequence, page, epoch, query, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_cards(
        &mut self,
        source: OnlineSource,
        kind: SearchKind,
        sequence: u64,
        page: usize,
        epoch: u64,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let providers = self.providers.clone();
        let Some(cards) = self.search_page.card_results_mut(source, kind) else {
            return;
        };
        cards.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result =
                io_pool::run(move || providers.search_cards(source, kind, &query, page, epoch))
                    .await;
            view.update(cx, |this, cx| {
                let current = this.providers.is_current(source, epoch);
                if let Some(cards) = this.search_page.card_results_mut(source, kind) {
                    cards.finish_page(sequence, current, result);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// 切换歌手详情的分区；第一次进入专辑分区时开始读取。
    pub(crate) fn select_artist_tab(&mut self, albums: bool, cx: &mut Context<Self>) {
        let Some(artist) = self.artist.as_mut() else {
            return;
        };
        if artist.albums_tab == albums {
            return;
        }
        artist.albums_tab = albums;
        if albums && !artist.started {
            self.load_artist_albums(cx);
        }
        cx.notify();
    }

    /// 读取歌手专辑的下一页（首次即第一页）。账号变化后从第一页按新账号重读；
    /// 重开详情或账号变化后迟到的回执丢弃。
    pub(crate) fn load_artist_albums(&mut self, cx: &mut Context<Self>) {
        let Some(artist) = self.artist.as_mut() else {
            return;
        };
        let current_epoch = self.providers.epoch(artist.source);
        if artist.epoch != current_epoch && !artist.albums.loading && !artist.albums.loading_more {
            artist.epoch = current_epoch;
            artist.albums = Results::default();
            artist.started = false;
        }
        let request = if artist.started {
            artist.albums.begin_more()
        } else if artist.albums.loading {
            None
        } else {
            artist.started = true;
            let id = artist.id.clone();
            Some((artist.albums.begin(&id, artist.epoch), 0))
        };
        let Some((sequence, page)) = request else {
            return;
        };
        let (token, source, id, epoch) =
            (artist.token, artist.source, artist.id.clone(), artist.epoch);
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.artist_albums(source, &id, page * 30, epoch));
        cx.spawn(async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                let current = this.providers.is_current(source, epoch);
                if let Some(artist) = this.artist.as_mut().filter(|artist| artist.token == token) {
                    let first = !artist.albums.loading_more;
                    artist.albums.finish_page(sequence, current, result);
                    if !current && artist.albums.sequence == sequence {
                        // 账号已变化：提示重试；重试时按新账号从第一页读起。
                        artist.started = false;
                        if first {
                            artist.albums.error = Some("账号会话已变化，请重试".into());
                        } else {
                            artist.albums.more_error = Some("账号会话已变化，请重试".into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 重试歌手专辑：首页失败重新开始，翻页失败重读那一页。
    fn retry_artist_albums(&mut self, cx: &mut Context<Self>) {
        if let Some(artist) = self.artist.as_mut()
            && artist.albums.error.is_some()
        {
            artist.started = false;
        }
        self.load_artist_albums(cx);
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
        if self.page != Page::Search {
            if self.search.read(cx).focus_handle(cx).is_focused(window) {
                window.focus(&self.focus, cx);
            }
            return;
        }
        let source = self.search_page.source;
        if let SearchSource::Online(source) = source
            && self.search_page.needs_hot(source)
        {
            self.load_hot(source, window, cx);
        }
        if self
            .search_page
            .needs_search(source, source.epoch(&self.providers))
        {
            self.run_current_search(source, window, cx);
        }
    }

    fn run_search(&mut self, source: SearchSource, window: &mut Window, cx: &mut Context<Self>) {
        let epoch = source.epoch(&self.providers);
        let sequence = self.search_page.begin(source, epoch);
        if self.filter == Filter::Search && self.search_page.source == source {
            self.rebuild_track_list();
        }
        let query = self.search_page.query.clone();
        let providers = self.providers.clone();
        self.search_page.results[source.index()].task =
            Some(cx.spawn_in(window, async move |view, cx| {
                let result = io_pool::run(move || match source {
                    SearchSource::Online(source) => providers.search(source, &query, epoch),
                    SearchSource::Qishui => crate::providers::qishui::search_songs(&query),
                })
                .await;
                view.update(cx, |this, cx| {
                    this.finish_search(source, sequence, epoch, result);
                    cx.notify();
                })
                .ok();
            }));
        cx.notify();
    }

    fn finish_search(
        &mut self,
        source: SearchSource,
        sequence: u64,
        epoch: u64,
        result: Result<Vec<Track>, String>,
    ) {
        let result = result.map(|mut tracks| {
            library::sync_liked(&self.tracks, &mut tracks);
            tracks
        });
        let current = source.epoch(&self.providers) == epoch;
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.search_page.source;
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let query = &self.search_page.query;
        let kind = self.search_page.kind();
        let results = &self.search_page.results[source.index()];
        let cards = match source {
            SearchSource::Online(source) => self.search_page.card_results(source, kind),
            SearchSource::Qishui => None,
        };
        let (loading, error, count) = match cards {
            Some(cards) => (cards.loading, cards.error.as_ref(), cards.items.len()),
            None => (results.loading, results.error.as_ref(), results.items.len()),
        };
        let has_items = !query.is_empty() && !loading && error.is_none() && count > 0;
        let has_tracks = has_items && kind == SearchKind::Songs;
        let input = self.search.read(cx);
        let draft = input.value();
        let focused = input.focus_handle(cx).is_focused(window);
        let minimal = ui::InterfaceStyle::current(cx) == ui::InterfaceStyle::Minimal;
        let field = div().flex_1().min_w_0().child(
            Input::new(&self.search)
                .id("search")
                .aria_label("搜索音乐")
                .appearance(false)
                .w_full()
                .pl(px(10.0))
                .pr(px(2.0))
                .text_size(px(14.0))
                .prefix(
                    Icon::new(IconName::Search)
                        .size(px(17.0))
                        .text_color(if focused { p.text } else { p.secondary }),
                )
                .when(!draft.is_empty() || !query.is_empty(), |input| {
                    input.suffix(
                        ui::icon_button("clear-search", "icons/x.svg", 14.0, 28.0, false, cx)
                            .when(p.liquid, |button| button.rounded_full())
                            .when(minimal, |button| button.rounded(px(6.0)))
                            .accessibility_label("清除搜索")
                            .tooltip("清除搜索")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_search(window, cx);
                            })),
                    )
                }),
        );
        let search_bar = h_flex()
            .id("search-bar")
            .w_full()
            .max_w(px(640.0))
            .h(px(46.0))
            .flex_shrink_0()
            .gap(px(4.0))
            .p(px(4.0))
            .when(p.liquid, |bar| ui::glass(bar, &p, 23.0))
            .when(p.frosted, |bar| ui::glass(bar, &p, 14.0))
            .when(!p.liquid && !p.frosted, |bar| {
                bar.rounded(px(if minimal { 8.0 } else { 14.0 }))
                    .bg(p.fill)
                    .border_1()
                    .border_color(p.separator)
            })
            .when(focused, |bar| {
                let surface = if p.liquid || p.frosted {
                    p.glass
                } else {
                    p.fill
                };
                let alpha = surface.a + p.hover.a * (1.0 - surface.a);
                let surface = surface.blend(p.hover.alpha(p.hover.a / alpha)).alpha(alpha);
                if p.frosted {
                    bar.bg(ui::frosted_gradient(&p, surface))
                        .border_color(p.secondary.opacity(0.34))
                } else {
                    bar.bg(surface)
                }
            })
            .when(!p.liquid && !p.frosted && !p.solid, |bar| {
                bar.shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), p.glass_highlight.opacity(0.5)).inset(),
                ])
            })
            .child(field)
            .child(
                ui::push_button("submit-search", "搜索", !p.liquid, cx)
                    .h(px(36.0))
                    .px(px(18.0))
                    .rounded(px(if minimal { 6.0 } else { 10.0 }))
                    .when(p.liquid, |button| {
                        button
                            .rounded_full()
                            .bg(p.selection)
                            .border_1()
                            .border_color(p.glass_edge)
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_shrink_0()
                    .disabled(draft.trim().is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.submit_search(window, cx))),
            );
        let result_header = (!query.is_empty()).then(|| {
            let summary = match (draft.trim() != query, has_items) {
                (true, true) => Some(format!("“{query}” · {count} {}", kind.unit())),
                (true, false) => Some(format!("“{query}”")),
                (false, true) => Some(format!("{count} {}", kind.unit())),
                (false, false) => None,
            };
            h_flex()
                .w_full()
                .flex_shrink_0()
                .flex_wrap()
                .gap(px(8.0))
                .when(matches!(source, SearchSource::Online(_)), |row| {
                    row.child(self.kind_tabs(cx))
                })
                .child(div().flex_1())
                .when_some(summary, |row, summary| {
                    row.child(
                        div()
                            .min_w_0()
                            .max_w(px(180.0))
                            .truncate()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(summary),
                    )
                })
                .when(has_tracks, |row| {
                    row.child(self.play_all_button("播放全部", false, cx))
                        .child(self.enqueue_all_button(false, cx))
                })
        });
        let message = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone());
        let body = if query.is_empty() {
            self.search_home(cx)
        } else if let SearchSource::Online(source) = source
            && cards.is_some()
        {
            self.cards_view(source, kind, inner, cx)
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
        } else if results.error.is_some() {
            search_failure(query, &p, cx, move |this, window, cx| {
                this.run_search(source, window, cx);
            })
            .into_any_element()
        } else if count == 0 {
            empty_state(
                "icons/search.svg",
                "未找到相关歌曲",
                "试试其他关键词或平台",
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
                .child(self.song_rows(count, self.search_page.scroll(source, kind), cx))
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
                    .child(search_bar)
                    .children(result_header)
                    .when_some(message, |view, message| view.child(notice(message, &p)))
                    .child(body),
            )
            .into_any_element()
    }

    /// 结果分类分段：歌曲、歌单、专辑、歌手。
    fn kind_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        segmented_choice(
            "search-kind-indicator",
            Some(self.search_page.kind.index()),
            52.0,
            SearchKind::ALL
                .map(|kind| SegmentItem::text(("search-kind", kind.index()), kind.label())),
            cx.listener(|this, index: &usize, _, cx| {
                this.select_search_kind(SearchKind::ALL[*index], cx);
            }),
            cx,
        )
    }

    /// 歌单、专辑、歌手的封面卡网格；点卡片进入对应来源的详情。
    fn cards_view(
        &self,
        source: OnlineSource,
        kind: SearchKind,
        inner: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let (columns, tile_width) = card_columns(inner);
        let Some(results) = self.search_page.card_results(source, kind) else {
            return div().into_any_element();
        };
        if results.loading {
            return view_components::cover_grid_skeleton(
                "search-card-skeleton",
                2,
                (columns, tile_width),
                &p,
            );
        }
        if results.error.is_some() {
            return search_failure(&self.search_page.query, &p, cx, move |this, window, cx| {
                this.run_card_search(source, kind, window, cx);
            })
            .into_any_element();
        }
        if results.items.is_empty() {
            return empty_state(
                "icons/search.svg",
                format!("未找到相关{}", kind.label()),
                "试试其他关键词或平台",
                None,
                &p,
            )
            .into_any_element();
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.card_grid(
                "search-card-grid",
                source,
                kind,
                columns,
                tile_width,
                |this, source, kind| this.search_page.card_results(source, kind),
                self.search_page.scroll(SearchSource::Online(source), kind),
                cx,
            ))
            .children(self.more_footer(
                "search-cards",
                results,
                Some(CARD_MAX_PAGES * 30),
                move |this, window, cx| this.load_more_cards(source, kind, window, cx),
                cx,
            ))
            .into_any_element()
    }

    /// 封面卡网格：每行 `columns` 张，按需渲染；`items` 每帧从视图取最新结果。
    #[allow(clippy::too_many_arguments)]
    fn card_grid(
        &self,
        id: &'static str,
        source: OnlineSource,
        kind: SearchKind,
        columns: usize,
        tile_width: f32,
        items: fn(&Self, OnlineSource, SearchKind) -> Option<&Results<SearchCard>>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = items(self, source, kind).map_or(0, |results| results.items.len());
        view_components::cover_grid(
            id,
            count,
            (columns, tile_width),
            scroll,
            move |this, indices, cx| {
                let cards = items(this, source, kind).map_or_else(Vec::new, |results| {
                    indices
                        .filter_map(|index| {
                            results.items.get(index).cloned().map(|card| (index, card))
                        })
                        .collect()
                });
                cards
                    .into_iter()
                    .map(|(index, card)| {
                        this.search_card(source, kind, index, card, tile_width, cx)
                    })
                    .collect()
            },
            cx,
        )
    }

    /// 网格底部：有下一页时“加载更多”，翻页失败时说明并重试，到达上限时说明。
    fn more_footer(
        &self,
        id: &'static str,
        results: &Results<SearchCard>,
        cap: Option<usize>,
        load: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = ui::palette(cx);
        let capped = cap.is_some_and(|cap| !results.more && results.items.len() >= cap);
        if !results.more && !capped {
            return None;
        }
        let note = if results.more_error.is_some() {
            "暂时无法加载更多".to_owned()
        } else if capped {
            format!(
                "最多显示前 {} 条，可修改关键词缩小范围",
                CARD_MAX_PAGES * 30
            )
        } else {
            format!("已显示 {} 条", results.items.len())
        };
        Some(
            h_flex()
                .flex_shrink_0()
                .gap(px(12.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(p.separator)
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child(note),
                )
                .when(results.more, |row| {
                    row.child(
                        ui::push_button(
                            (id, 0usize),
                            if results.more_error.is_some() {
                                "重试"
                            } else {
                                "加载更多"
                            },
                            false,
                            cx,
                        )
                        .h(px(26.0))
                        .loading(results.loading_more)
                        .disabled(results.loading_more)
                        .on_click(cx.listener(move |this, _, window, cx| load(this, window, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    /// 歌手详情的分区：热门歌曲 / 专辑。
    pub(crate) fn artist_tabs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let artist = self.artist.as_ref()?;
        Some(segmented_choice(
            "artist-tab-indicator",
            Some(usize::from(artist.albums_tab)),
            72.0,
            ["热门歌曲", "专辑"]
                .into_iter()
                .enumerate()
                .map(|(index, label)| SegmentItem::text(("artist-tab", index), label)),
            cx.listener(|this, index: &usize, _, cx| {
                this.select_artist_tab(*index == 1, cx);
            }),
            cx,
        ))
    }

    /// 歌手的专辑网格；点专辑进入专辑详情，后退回到这里。
    pub(crate) fn artist_albums_view(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let Some(artist) = self.artist.as_ref() else {
            return div().into_any_element();
        };
        let (columns, tile_width) = card_columns(inner);
        let results = &artist.albums;
        if results.loading || (!artist.started && results.items.is_empty()) {
            return view_components::cover_grid_skeleton(
                "artist-album-skeleton",
                2,
                (columns, tile_width),
                &p,
            );
        }
        if let Some(error) = &results.error {
            return empty_state(
                "icons/triangle-alert.svg",
                "暂时无法加载专辑",
                error.clone(),
                Some(
                    ui::push_button("artist-albums-retry", "重试", false, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.retry_artist_albums(cx))),
                ),
                &p,
            )
            .into_any_element();
        }
        if results.items.is_empty() {
            return empty_state(
                "icons/music.svg",
                "平台没有返回这位歌手的专辑",
                "",
                None,
                &p,
            )
            .into_any_element();
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.card_grid(
                "artist-album-grid",
                artist.source,
                SearchKind::Albums,
                columns,
                tile_width,
                |this, _, _| this.artist.as_ref().map(|artist| &artist.albums),
                &artist.scroll,
                cx,
            ))
            .children(self.more_footer(
                "artist-albums",
                results,
                None,
                |this, _, cx| this.load_artist_albums(cx),
                cx,
            ))
            .into_any_element()
    }

    fn search_card(
        &self,
        source: OnlineSource,
        kind: SearchKind,
        index: usize,
        card: SearchCard,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Button {
        let subtitle = match (kind, card.count) {
            (SearchKind::Artists, _) | (_, None) => card.subtitle.clone(),
            (_, Some(count)) if card.subtitle.is_empty() => format!("{count} 首"),
            (_, Some(count)) => format!("{} · {count} 首", card.subtitle),
        };
        let preview = CollectionPreview {
            kind: match kind {
                SearchKind::Albums => "专辑",
                SearchKind::Artists => "歌手",
                _ => "歌单",
            },
            title: card.title.clone(),
            creator: if kind == SearchKind::Artists {
                "热门歌曲".into()
            } else {
                card.subtitle.clone()
            },
            cover_url: card.cover_url.clone(),
            count: card.count,
        };
        let id = card.id;
        self.cover_card(
            ("search-card", index),
            preview.cover_url.as_deref(),
            card.title.into(),
            subtitle,
            width,
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            let preview = preview.clone();
            match kind {
                SearchKind::Albums => {
                    this.open_library_album(source, id.clone(), preview, window, cx)
                }
                SearchKind::Artists => this.open_artist(source, id.clone(), preview, window, cx),
                _ => this.open_playlist_detail(source, id.clone(), preview, window, cx),
            }
        }))
    }

    fn hot_section(&self, source: OnlineSource, cx: &mut Context<Self>) -> Div {
        let p = ui::palette(cx);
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
        } else if hot.error.is_some() {
            h_flex()
                .gap(px(12.0))
                .child(notice("暂时无法加载热门搜索", &p).flex_1())
                .child(ui::push_button("retry-hot", "重试", false, cx).on_click(
                    cx.listener(move |this, _, window, cx| this.load_hot(source, window, cx)),
                ))
                .into_any_element()
        } else if hot.words.is_empty() {
            div()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child("暂无热门搜索")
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
        v_flex()
            .w_full()
            .gap(px(SECTION_HEAD_GAP))
            .child(section_header("热门搜索", None, &p))
            .child(content)
    }

    /// 未搜索时显示最近搜索，以及当前平台支持的热门搜索。
    fn search_home(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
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
            .when_some(
                match self.search_page.source {
                    SearchSource::Online(source) => Some(source),
                    SearchSource::Qishui => None,
                },
                |view, source| view.child(self.hot_section(source, cx)),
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
    use super::{SearchPage, SearchSource};
    use crate::library::{AudioInput, OnlineSource, demo_tracks};
    use crate::providers::{CardPage, SearchCard, SearchKind};
    use crate::{MusicDemo, Page};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Focusable, ScrollStrategy, TestAppContext, WindowBounds, WindowOptions,
        px, size,
    };

    #[test]
    fn results_are_kept_per_source_and_stale_replies_are_dropped() {
        let (netease, qq) = (OnlineSource::Netease, OnlineSource::Qq);
        let mut page = SearchPage::new(netease);
        assert!(page.needs_hot(netease));
        let (netease_search, qq_search) = (SearchSource::Online(netease), SearchSource::Online(qq));
        assert!(!page.needs_search(netease_search, 0), "未提交关键词不搜索");
        page.query = "晴天".into();
        assert!(!page.needs_hot(netease), "已有关键词时不读热搜");
        assert!(page.needs_search(netease_search, 0));

        let old = page.begin(netease_search, 0);
        let new = page.begin(netease_search, 0);
        assert!(!page.needs_search(netease_search, 0), "加载中不重复发起");
        assert!(
            page.needs_search(netease_search, 1),
            "账号变化后可以替换旧请求"
        );
        page.finish(netease_search, old, true, Ok(demo_tracks()));
        assert!(page.tracks().is_empty(), "旧序号回执不覆盖新请求");
        page.finish(netease_search, new, true, Ok(demo_tracks()[..1].to_vec()));
        assert_eq!(page.tracks().len(), 1);
        assert!(!page.needs_search(netease_search, 0));

        // 另一平台分栏独立：切过去才按同一关键词补搜，不影响已有结果。
        page.source = qq_search;
        assert!(page.tracks().is_empty());
        assert!(page.needs_search(qq_search, 0));
        let sequence = page.begin(qq_search, 0);
        page.finish(qq_search, sequence, true, Err("QQ 搜索失败".into()));
        assert!(
            !page.needs_search(qq_search, 0),
            "失败后等待用户重试，不自动循环"
        );
        page.source = netease_search;
        assert_eq!(page.tracks().len(), 1);

        // 新关键词让所有分栏过期；账号变化后旧结果需要重搜。
        assert!(
            page.needs_search(netease_search, 1),
            "账号 epoch 变化后重搜"
        );
        let sequence = page.begin(netease_search, 1);
        page.finish(netease_search, sequence, false, Ok(demo_tracks()));
        assert!(page.tracks().is_empty(), "账号已变化的回执被丢弃");
        assert!(page.needs_search(netease_search, 2));
        page.query = "稻香".into();
        assert!(page.needs_search(qq_search, 0));
    }

    fn card(id: &str) -> SearchCard {
        SearchCard {
            id: id.into(),
            title: format!("卡片 {id}"),
            subtitle: "歌手".into(),
            cover_url: None,
            count: Some(3),
        }
    }

    #[test]
    fn card_kinds_keep_results_per_source_and_kind() {
        let netease = OnlineSource::Netease;
        let mut page = SearchPage::new(netease);
        page.query = "晴天".into();
        page.kind = SearchKind::Albums;
        assert!(page.needs_search(SearchSource::Online(netease), 0));
        let old = page.begin_cards(netease, SearchKind::Albums, 0).unwrap();
        let new = page.begin_cards(netease, SearchKind::Albums, 0).unwrap();
        assert!(
            !page.needs_search(SearchSource::Online(netease), 0),
            "加载中不重复发起"
        );
        let albums = page.card_results_mut(netease, SearchKind::Albums).unwrap();
        albums.finish(old, true, Ok(vec![card("1"), card("2")]));
        assert!(albums.items.is_empty(), "旧序号回执不覆盖新请求");
        albums.finish(new, true, Ok(vec![card("1")]));
        assert!(!page.needs_search(SearchSource::Online(netease), 0));

        // 换分类各自补搜，单曲结果与专辑结果互不覆盖。
        page.kind = SearchKind::Artists;
        assert!(page.needs_search(SearchSource::Online(netease), 0));
        page.kind = SearchKind::Songs;
        assert!(page.needs_search(SearchSource::Online(netease), 0));
        assert!(page.begin_cards(netease, SearchKind::Songs, 0).is_none());
        let albums = page.card_results(netease, SearchKind::Albums).unwrap();
        assert_eq!(albums.items.len(), 1);
        // 新关键词或账号变化后卡片也过期。
        page.kind = SearchKind::Albums;
        assert!(page.needs_search(SearchSource::Online(netease), 1));
        page.query = "稻香".into();
        assert!(page.needs_search(SearchSource::Online(netease), 0));
    }

    fn cards(ids: &[&str], more: bool) -> Result<CardPage, String> {
        Ok(CardPage {
            cards: ids.iter().map(|id| card(id)).collect(),
            more,
        })
    }

    #[test]
    fn card_pages_append_dedupe_and_drop_stale_replies() {
        let mut results = super::Results::<SearchCard>::default();
        assert!(results.begin_more().is_none(), "没有首页时不能翻页");
        let first = results.begin("晴天", 0);
        results.finish_page(first, true, cards(&["1", "2"], true));
        assert_eq!(results.items.len(), 2);
        let (sequence, page) = results.begin_more().unwrap();
        assert_eq!(page, 1);
        assert!(results.begin_more().is_none(), "翻页中不重复发起");
        results.finish_page(sequence, true, cards(&["2", "3"], false));
        let ids: Vec<_> = results.items.iter().map(|card| card.id.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3"], "后续页按 ID 去重追加");
        assert!(!results.more);
        assert!(results.begin_more().is_none(), "没有下一页");

        // 翻页失败只记在页脚，已显示的结果保留，可重试同一页。
        let first = results.begin("稻香", 0);
        results.finish_page(first, true, cards(&["9"], true));
        let (sequence, page) = results.begin_more().unwrap();
        results.finish_page(sequence, true, Err("超时".into()));
        assert_eq!(results.items.len(), 1);
        assert!(results.error.is_none());
        assert_eq!(results.more_error.as_deref(), Some("超时"));
        assert_eq!(results.begin_more().unwrap().1, page, "重试同一页");

        // 翻页途中重新搜索：旧页回执丢弃。
        let new = results.begin("七里香", 0);
        assert!(!results.finish_page(sequence, true, cards(&["old"], true)));
        results.finish_page(new, true, cards(&["7"], false));
        assert_eq!(results.items[0].id, "7");
        assert_eq!(results.items.len(), 1);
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
        let tracks: Vec<_> = (0..10).flat_map(|_| demo_tracks()).collect();
        let count = tracks.len();
        let mut sequence = 0;
        let mut offset = px(0.0);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("search").is_none());
            window.click("search-tab", cx);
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
                sequence = view.search_page.results[0].sequence;
                let epoch = view.providers.epoch(netease);
                view.finish_search(SearchSource::Online(netease), sequence, epoch, Ok(tracks));
            });
            window.render_frame(cx);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), count);
            assert!(window.try_find(("search-skeleton", 0usize)).is_none());
            assert!(window.find("play-all").visible());
            let scroll = view
                .read(cx)
                .search_page
                .scroll(SearchSource::Online(netease), SearchKind::Songs);
            scroll.scroll_to_item_strict(8, ScrollStrategy::Top);
            window.render_frame(cx);
            offset = view
                .read(cx)
                .search_page
                .scroll(SearchSource::Online(netease), SearchKind::Songs)
                .0
                .borrow()
                .base_handle
                .offset()
                .y;
            assert!(offset < px(0.0));

            // 切到专辑分类：按同一关键词补搜卡片，单曲结果保留；结果卡片可进入专辑详情。
            window.click(("search-kind", SearchKind::Albums.index()), cx);
            window.render_frame(cx);
            assert!(window.try_find(("search-card-skeleton", 0usize)).is_some());
            assert!(
                window.try_find("play-all").is_none(),
                "卡片分类不显示播放全部"
            );
            view.update(cx, |view, _| {
                let results = view
                    .search_page
                    .card_results_mut(netease, SearchKind::Albums)
                    .unwrap();
                assert!(results.loading);
                let sequence = results.sequence;
                results.finish(sequence, true, Ok(vec![card("18909")]));
            });
            window.render_frame(cx);
            window.click(("search-card", 0usize), cx);
            assert!(view.read(cx).page == Page::Library, "点专辑进入详情");
            assert!(view.read(cx).playlist_loading);
            window.render_frame(cx);
            window.click("back", cx);
            assert!(view.read(cx).page == Page::Search, "返回搜索页");
            assert!(view.read(cx).search_page.kind() == SearchKind::Albums);
            window.render_frame(cx);
            crate::interface::test_switch_source(window, "qishui-source", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).search_page.source, SearchSource::Qishui);
            assert_eq!(view.read(cx).search_page.kind(), SearchKind::Songs);
            assert!(
                window
                    .try_find(("search-kind", SearchKind::Albums.index()))
                    .is_none()
            );
            let mut track = demo_tracks().remove(0);
            track.input = AudioInput::Qishui(crate::domain::QishuiTrackId::parse("12345").unwrap());
            let expected = track.clone();
            view.update(cx, |view, _| {
                let result = &view.search_page.results[SearchSource::Qishui.index()];
                assert!(result.loading);
                view.finish_search(SearchSource::Qishui, result.sequence, 0, Ok(vec![track]));
            });
            window.render_frame(cx);
            assert!(view.read(cx).track_list_visible());
            let current = view.read(cx);
            assert!(current.displayed_tracks()[current.visible_tracks(cx)[0]].same_song(&expected));
            window.click("enqueue-all", cx);
            assert!(view.read(cx).playback.read(cx).state().queue[0].same_song(&expected));
            crate::interface::test_switch_source(window, "netease", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).search_page.kind(), SearchKind::Albums);
            assert!(window.try_find(("search-card", 0usize)).is_some());
            window.click(("search-kind", SearchKind::Songs.index()), cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), count);

            // 切到 QQ 分栏按同一关键词补搜，网易结果保留。
            crate::interface::test_switch_source(window, "qq", cx);
            window.render_frame(cx);
            assert!(view.read(cx).search_page.results[1].loading);
            assert_eq!(view.read(cx).search_page.results[0].items.len(), count);

            // 保留未提交的编辑，同时继续浏览已提交的关键词结果。
            view.update(cx, |view, cx| {
                view.search
                    .update(cx, |input, cx| input.set_value("晴天 live", window, cx));
            });
            window.click("library", cx);
            assert!(view.read(cx).page == Page::Library);
            window.render_frame(cx);
            assert!(window.try_find("search").is_none());
            window.click("search-tab", cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).page == Page::Search, "通过导航返回结果");
            assert!(view.read(cx).search_page.source == SearchSource::Online(qq));
            window.render_frame(cx);
            crate::interface::test_switch_source(window, "netease", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), count);
            assert_eq!(window.find("search").value(), Some("晴天 live"));
            let page = &view.read(cx).search_page;
            assert_eq!(page.query, "晴天");
            assert_eq!(page.results[0].sequence, sequence, "回到结果后不重新请求");
            assert_eq!(
                page.scroll(SearchSource::Online(netease), SearchKind::Songs)
                    .0
                    .borrow()
                    .base_handle
                    .offset()
                    .y,
                offset,
                "从其他页面和平台回来后仍在原位置"
            );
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
            assert!(
                view.read(cx)
                    .search
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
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
            // 点最近搜索可恢复查询；清除搜索不会清除历史。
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

    #[gpui_kit::test]
    fn artist_albums_tab_pages_and_back_returns_to_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1200.0), px(800.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
            )
            .unwrap()
        });
        let netease = OnlineSource::Netease;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                let preview = crate::CollectionPreview {
                    kind: "歌手",
                    title: "歌手甲".into(),
                    creator: "热门歌曲".into(),
                    cover_url: None,
                    count: None,
                };
                view.open_artist(netease, "6452".into(), preview, window, cx);
            });
            let first_token = view.read(cx).artist.as_ref().unwrap().token;
            window.render_frame(cx);
            assert!(view.read(cx).page == Page::Library);
            assert!(
                view.read(cx)
                    .artist
                    .as_ref()
                    .is_some_and(|artist| !artist.started)
            );
            // 切到专辑分区才开始读取；骨架先到位。
            window.click(("artist-tab", 1usize), cx);
            window.render_frame(cx);
            assert!(window.try_find(("artist-album-skeleton", 0usize)).is_some());
            view.update(cx, |view, _| {
                let albums = &mut view.artist.as_mut().unwrap().albums;
                assert!(albums.loading);
                let sequence = albums.sequence;
                albums.finish_page(sequence, true, cards(&["18909", "2"], true));
            });
            window.render_frame(cx);
            assert!(
                window.try_find(("artist-albums", 0usize)).is_some(),
                "有下一页时显示加载更多"
            );
            window.click(("artist-albums", 0usize), cx);
            assert!(view.read(cx).artist.as_ref().unwrap().albums.loading_more);
            // 点专辑进入详情，后退回到歌手的专辑分区并重新读取。
            window.click(("search-card", 0usize), cx);
            assert!(view.read(cx).artist.is_none());
            assert!(matches!(
                view.read(cx).detail,
                Some(crate::Detail::Album { .. })
            ));
            window.render_frame(cx);
            window.click("back", cx);
            let artist = view.read(cx).artist.as_ref().expect("回到歌手详情");
            assert_ne!(
                artist.token, first_token,
                "重开的歌手详情不接收旧实例的回执"
            );
            assert!(artist.albums_tab);
            assert!(artist.albums.loading);
            assert!(matches!(
                view.read(cx).detail,
                Some(crate::Detail::Artist { .. })
            ));
            assert_eq!(
                view.read(cx)
                    .collection_preview
                    .as_ref()
                    .map(|preview| preview.title.as_str()),
                Some("歌手甲")
            );
            // 前进再回到专辑。
            window.render_frame(cx);
            window.click("forward", cx);
            assert!(matches!(
                view.read(cx).detail,
                Some(crate::Detail::Album { .. })
            ));
        })
        .unwrap();
    }
}
