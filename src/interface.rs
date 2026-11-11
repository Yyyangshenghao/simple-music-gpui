//! 按 DESIGN.md 的 Apple 设计语言组织的窗口壳：玻璃导航侧栏、工具栏、稳定内容区、悬浮玻璃播放条
//! 与专注阅读的歌词页。侧栏在 macOS 叠在系统窗口模糊上；播放条与浮层为 Liquid Glass 风格近似
//! （GPUI 不能模糊窗口内的内容），实色降级时换成不透明表面。动效只用于悬停、选择与面板进出，
//! 静止后不请求帧；业务操作仍交给既有协调方法，动画值不参与播放、账号或持久化判断。
use crate::artwork::ArtworkSize;
use crate::*;

const TOOLBAR_HEIGHT: f32 = 52.0;
/// 听歌台卡片与窗口边缘、右侧内容之间的留白；卡片浮在内容画布上，不用竖分隔线。
const DECK_INSET: f32 = 8.0;
const DECK_PADDING: f32 = 14.0;
const DECK_RADIUS: f32 = 20.0;
/// 歌单磁贴高度：封面在左、文字在右，长标题不撑高网格。
pub(crate) const TILE_HEIGHT: f32 = 72.0;
const TILE_MIN: f32 = 236.0;
const TILE_GAP: f32 = 12.0;
pub(crate) const CONTENT_MAX: f32 = 1240.0;

#[derive(Default)]
pub(crate) struct HomeFeed {
    pub(crate) key: Option<(OnlineSource, u64)>,
    visible: bool,
    pub(crate) scroll: ScrollHandle,
    pub(crate) recommendations: HomeSection<Vec<DiscoveryPlaylist>>,
    daily: HomeSection<HomeDaily>,
    radar: HomeSection<HomeRadar>,
    charts: HomeSection<Vec<DiscoveryPlaylist>>,
    new_songs: HomeSection<HomeDaily>,
}

impl HomeFeed {
    fn enter(&mut self) {
        self.visible = true;
        self.recommendations.enter();
        self.daily.enter();
        self.radar.enter();
        self.charts.enter();
        self.new_songs.enter();
    }
}

pub(crate) struct HomeSection<T> {
    pub(crate) shown: Option<T>,
    next: Option<T>,
    error: Option<String>,
}

impl<T> Default for HomeSection<T> {
    fn default() -> Self {
        Self {
            shown: None,
            next: None,
            error: None,
        }
    }
}

impl<T> HomeSection<T> {
    fn unrequested(&self) -> bool {
        self.shown.is_none() && self.error.is_none()
    }

    fn receive(&mut self, result: Result<T, String>) {
        match result {
            Ok(items) => {
                self.error = None;
                if self.shown.is_some() {
                    self.next = Some(items);
                } else {
                    self.shown = Some(items);
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn enter(&mut self) {
        if let Some(items) = self.next.take() {
            self.shown = Some(items);
        }
    }
}

#[derive(Clone, Copy)]
enum HomePart {
    Recommendations,
    Daily,
    Radar,
    Charts,
    NewSongs,
}

#[derive(Clone)]
pub(crate) struct HomeDaily {
    pub(crate) title: String,
    pub(crate) tracks: Vec<Track>,
    pub(crate) skipped: usize,
}

pub(crate) struct HomeRadar {
    tracks: Vec<Track>,
    total: Option<usize>,
}

pub(crate) enum HomeReply {
    Recommendations(Result<Vec<DiscoveryPlaylist>, String>),
    Daily(Result<HomeDaily, String>),
    Radar(Result<HomeRadar, String>),
    Charts(Result<Vec<DiscoveryPlaylist>, String>),
    NewSongs(Result<HomeDaily, String>),
}

impl HomePart {
    fn load(
        self,
        providers: &Providers,
        source: OnlineSource,
        epoch: u64,
        cancel: &AtomicBool,
    ) -> HomeReply {
        let discovery = |id| providers.load_discovery(source, id, epoch);
        let invalid = || "推荐响应与入口不匹配".to_string();
        match self {
            Self::Recommendations => {
                HomeReply::Recommendations(discovery("playlists").and_then(|content| {
                    match content {
                        DiscoveryContent::Playlists(mut items)
                            if items.iter().all(|item| item.source == source) =>
                        {
                            // 提交前去重，雷达回执不会改变已显示卡片的次序。
                            if source == OnlineSource::Netease {
                                items.retain(|item| item.id != providers::NETEASE_RADAR_ID);
                            }
                            Ok(items)
                        }
                        _ => Err(invalid()),
                    }
                }))
            }
            Self::Charts => {
                HomeReply::Charts(discovery("charts").and_then(|content| match content {
                    DiscoveryContent::Playlists(items)
                        if items.iter().all(|item| item.source == source) =>
                    {
                        Ok(items)
                    }
                    _ => Err(invalid()),
                }))
            }
            Self::Daily | Self::NewSongs => {
                let id = if matches!(self, Self::Daily) {
                    "daily"
                } else {
                    "new_songs"
                };
                let result = discovery(id).and_then(|content| match content {
                    DiscoveryContent::Tracks {
                        title,
                        tracks,
                        skipped,
                    } if tracks
                        .iter()
                        .all(|track| track.online_source() == Some(source)) =>
                    {
                        Ok(HomeDaily {
                            title,
                            tracks,
                            skipped,
                        })
                    }
                    _ => Err(invalid()),
                });
                if matches!(self, Self::Daily) {
                    HomeReply::Daily(result)
                } else {
                    HomeReply::NewSongs(result)
                }
            }
            Self::Radar => HomeReply::Radar(discovery("radar").and_then(|content| {
                match content {
                    DiscoveryContent::Playlist(playlist)
                        if playlist.source == source && !cancel.load(Ordering::Relaxed) =>
                    {
                        providers
                            .open_playlist(source, &playlist.id, epoch)
                            .map(|mut page| {
                                page.tracks.truncate(3);
                                HomeRadar {
                                    tracks: page.tracks,
                                    total: page.total,
                                }
                            })
                    }
                    _ => Err(invalid()),
                }
            })),
        }
    }
}

/// 我的库歌单架：一次读完当前平台账号的全部歌单（至多 2000 项），歌单/收藏两页按 `subscribed` 分开展示。
pub(crate) struct LibraryShelf {
    source: OnlineSource,
    epoch: u64,
    loading: bool,
    playlists: Vec<providers::UserPlaylist>,
    error: Option<String>,
    limited: bool,
}

/// 收藏专辑独立于账号歌单读取，响应只写回发起时的请求与账号。
pub(crate) struct AlbumShelf {
    source: OnlineSource,
    epoch: u64,
    loading: bool,
    albums: Vec<providers::UserAlbum>,
    error: Option<String>,
    request: Arc<()>,
}

#[cfg(test)]
impl AlbumShelf {
    pub(crate) fn loaded(
        source: OnlineSource,
        epoch: u64,
        albums: Vec<providers::UserAlbum>,
    ) -> Self {
        Self {
            source,
            epoch,
            albums,
            loading: false,
            error: None,
            request: Arc::new(()),
        }
    }
}

#[cfg(test)]
impl LibraryShelf {
    pub(crate) fn loaded(
        source: OnlineSource,
        epoch: u64,
        playlists: Vec<providers::UserPlaylist>,
    ) -> Self {
        Self {
            source,
            epoch,
            loading: false,
            playlists,
            error: None,
            limited: false,
        }
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading
    }
}

/// 卡片按钮去掉组件自带的瞬时底色，悬停与按压由卡片自己的蒙层表达。
fn bare_card(id: impl Into<ElementId>, cx: &App) -> Button {
    Button::new(id)
        .custom(ButtonCustomVariant::new(cx))
        .group("card")
        .p_0()
}

/// 按宽度计算一行磁贴的列数与宽度。
fn tile_columns(inner: f32) -> (usize, f32) {
    let columns = ((inner + TILE_GAP) / (TILE_MIN + TILE_GAP))
        .floor()
        .clamp(1.0, 5.0) as usize;
    let width = (inner - TILE_GAP * (columns - 1) as f32) / columns as f32;
    (columns, width)
}

/// 听歌台所占的左栏宽度，含卡片四周的留白。
fn deck_width(width: f32) -> f32 {
    if width < 1200.0 { 280.0 } else { 308.0 }
}

fn content_gutter(width: f32) -> f32 {
    (width * 0.03).clamp(20.0, 36.0)
}

/// 页面大标题与说明行。
pub(crate) fn page_title(
    title: impl Into<SharedString>,
    subtitle: Option<String>,
    p: &ui::Palette,
) -> Div {
    v_flex()
        .min_w_0()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(26.0))
                .line_height(relative(1.2))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .truncate()
                .child(title.into()),
        )
        .when_some(subtitle, |column, subtitle| {
            column.child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.secondary)
                    .truncate()
                    .child(subtitle),
            )
        })
}

/// 区块标题，右侧可放“查看全部”等次级操作。
pub(crate) fn section_header(title: &'static str, action: Option<Control>, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .h(px(32.0))
        .justify_between()
        .child(
            div()
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title),
        )
        .children(action)
}

/// 就近说明：图标加文字，不只靠颜色传达。
pub(crate) fn notice(text: impl Into<SharedString>, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .bg(p.fill)
        .text_size(px(12.0))
        .text_color(p.text)
        .child(
            Icon::new(IconName::Info)
                .size(px(14.0))
                .text_color(p.secondary),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// 空、未登录与失败状态的居中说明，附带真实可用的恢复入口。
pub(crate) fn empty_state(
    icon: &'static str,
    headline: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    action: Option<Control>,
    p: &ui::Palette,
) -> Div {
    v_flex()
        .w_full()
        .py(px(40.0))
        .px(px(16.0))
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(ui::glyph(icon, 30.0).text_color(p.tertiary))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(headline.into()),
        )
        .child(
            div()
                .max_w(px(420.0))
                .text_size(px(12.0))
                .text_center()
                .text_color(p.secondary)
                .child(hint.into()),
        )
        .children(action.map(|action| div().mt(px(8.0)).child(action)))
}

// 播放岛时间按 mm:ss 补零显示。
fn clock(time: Duration) -> String {
    let total = time.as_secs();
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// 列表序号：悬停时序号淡出、播放三角淡入，两者叠放在同一格内，列宽不变。
pub(crate) fn hover_index(
    label: String,
    key: (&'static str, usize),
    hovered: bool,
    p: &ui::Palette,
) -> AnyElement {
    let (name, index) = key;
    let p = *p;
    let key = |part: &str| ElementId::NamedInteger(format!("{name}-{part}").into(), index as u64);
    div()
        .relative()
        .w(px(18.0))
        .h(px(16.0))
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .right_0()
                .text_size(px(11.0))
                .text_color(p.tertiary)
                .child(label)
                .hover_motion(key("number"), hovered, |number, hover| {
                    number.opacity(1.0 - hover)
                }),
        )
        .child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(ui::glyph("glyphs/play.svg", 11.0).text_color(p.text))
                .hover_motion(key("glyph"), hovered, |glyph, hover| glyph.opacity(hover)),
        )
        .into_any_element()
}

fn source_color(source: OnlineSource) -> u32 {
    if source == OnlineSource::Netease {
        ui::NETEASE
    } else {
        ui::QQ
    }
}

fn source_logo(source: OnlineSource) -> &'static str {
    if source == OnlineSource::Netease {
        "branding/netease.svg"
    } else {
        "branding/qq.svg"
    }
}

fn source_filter(source: OnlineSource) -> Filter {
    match source {
        OnlineSource::Netease => Filter::Netease,
        OnlineSource::Qq => Filter::Qq,
    }
}

impl MusicDemo {
    pub(crate) fn push_history(&mut self) {
        self.navigation_back.push((self.page, self.filter));
        if self.navigation_back.len() > 32 {
            self.navigation_back.remove(0);
        }
        self.navigation_forward.clear();
    }

    /// 一级导航“为你推荐”：回到当前平台的推荐首页。
    fn open_explore(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Explore && self.home && !self.account_open {
            return;
        }
        self.push_history();
        let filter = source_filter(self.selected_source().unwrap_or(self.library_source));
        self.select_filter(filter, cx);
    }

    /// 一级导航“资料库”：回到上次停留的资料库分类，默认是我的歌单。
    fn open_library(&mut self, cx: &mut Context<Self>) {
        let section = self.library_origin().unwrap_or(self.library_section);
        self.open_section(section, cx);
    }

    /// 资料库二级分类。
    fn open_section(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.page == Page::Library && self.filter == filter && !self.account_open {
            return;
        }
        self.push_history();
        self.select_filter(filter, cx);
        self.library_sort_open = false;
    }

    pub(crate) fn go_history(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.lyrics_open && !forward {
            self.close_lyrics(cx);
            return;
        }
        // 从探索首页进入的歌单/搜索结果，后退先回到首页。
        if !forward && self.page == Page::Explore && !self.home {
            let filter = self.filter;
            self.select_filter(filter, cx);
            return;
        }
        let route = if forward {
            self.navigation_forward.pop()
        } else {
            self.navigation_back.pop()
        };
        if let Some((page, filter)) = route {
            self.close_lyrics(cx);
            let current = (self.page, self.filter);
            if forward {
                self.navigation_back.push(current);
            } else {
                self.navigation_forward.push(current);
            }
            self.select_filter(filter, cx);
            self.page = page;
            self.home = page == Page::Explore;
            cx.notify();
        }
    }

    /// 侧栏中应标为选中的资料库分类；从歌单架打开的歌单详情仍归属原分类。
    fn library_origin(&self) -> Option<Filter> {
        if self.page != Page::Library {
            return None;
        }
        if self.selected_source().is_none() {
            return Some(self.filter);
        }
        self.navigation_back
            .last()
            .map(|(_, filter)| *filter)
            .filter(|filter| matches!(filter, Filter::Playlists | Filter::Collected))
    }

    /// 切换浏览来源：探索页换平台首页；歌单/收藏页只换读取的平台，不改变当前播放来源。
    fn switch_source(&mut self, source: OnlineSource, cx: &mut Context<Self>) {
        // 搜索页切换平台只换显示的结果分栏；该平台没有当前关键词的结果时由渲染补搜。
        if self.page == Page::Search {
            if self.search_page.source != source {
                self.search_page.source = source;
                self.library_source = source;
                self.rebuild_track_list();
                cx.notify();
            }
            return;
        }
        if self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected)
        {
            if self.library_source != source {
                self.library_source = source;
                cx.notify();
            }
            return;
        }
        let filter = source_filter(source);
        if self.filter == filter && self.home && !self.account_open {
            return;
        }
        self.select_filter(filter, cx);
    }

    pub(crate) fn toggle_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menus();
        // 从搜索框进入歌词时，把播放和退出快捷键交还给主视图。
        window.focus(&self.focus, cx);
        if self.lyrics_open {
            self.close_lyrics(cx);
            return;
        }
        self.lyrics_open = true;
        self.cancel_home_request();
        if self.lyrics.is_empty() {
            self.lyrics_loaded = false;
        }
        self.request_lyrics(window, cx);
        self.sync_lyrics();
        self.follow_lyrics(cx);
    }

    pub(crate) fn close_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.lyrics_open {
            self.lyrics_open = false;
            self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
            self.lyrics_picker.open = false;
            cx.notify();
        }
    }

    pub(crate) fn toggle_queue(&mut self, cx: &mut Context<Self>) {
        self.set_queue_open(!self.queue_open);
        self.queue_clear_confirm = false;
        if self.queue_open
            && let Some(index) = self.playback_state.current
        {
            self.queue_scroll.scroll_to_item(index, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn wheel_queue(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let vertical = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y),
        };
        if self.queue_open || vertical == 0.0 || self.playback_state.queue.is_empty() {
            return;
        }
        self.set_queue_open(true);
        self.queue_clear_confirm = false;
        // 延续预览的第一首；最后一首没有后续项时，定位当前项。
        let index = self.playback_state.current.map_or(0, |current| {
            (current + 1).min(self.playback_state.queue.len() - 1)
        });
        self.queue_scroll.scroll_to_item(index, ScrollStrategy::Top);
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn toggle_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_lyrics(cx);
        if self.selected_source().is_none() {
            let filter = source_filter(self.library_source);
            self.push_history();
            self.select_filter(filter, cx);
        }
        self.cancel_qishui_qr();
        self.account_open = !self.account_open;
        self.user_playlists_open = false;
        // 关闭时 Cookie 输入框随面板消失，焦点不能留在它上面。
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_home_route(&self) -> bool {
        self.page == Page::Explore && self.home && !self.account_open
    }

    pub(crate) fn cancel_home(&mut self) {
        self.cancel_home_request();
        self.home_feed.visible = false;
    }

    fn cancel_home_request(&mut self) {
        if let Some(cancel) = self.home_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn ensure_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 离页时保留同账号的内容；平台或凭据变化使缓存失效。
        let key = self
            .selected_source()
            .or_else(|| self.home_feed.key.map(|(source, _)| source))
            .map(|source| (source, self.providers.epoch(source)));
        if self.home_feed.key != key {
            self.cancel_home();
            self.home_feed = HomeFeed {
                key,
                ..HomeFeed::default()
            };
            self.home_hover = None;
        }
        if !self.on_home_route() || !window.is_visible() {
            self.cancel_home();
            return;
        }
        if self.lyrics_open {
            // 歌词临时替换内容区，先暂停加载，保留首页已展示的内容与滚动位置。
            self.cancel_home_request();
            return;
        }
        let Some((source, epoch)) = key else {
            return;
        };
        if !self.home_feed.visible {
            self.home_feed.enter();
        }
        if self.home_cancel.is_none() {
            self.request_home(source, epoch, false, window, cx);
        }
    }

    fn home_matches(&self, source: OnlineSource, epoch: u64) -> bool {
        self.on_home_route()
            && !self.lyrics_open
            && self.selected_source() == Some(source)
            && self.home_feed.key == Some((source, epoch))
            && self.providers.is_current(source, epoch)
    }

    pub(crate) fn cached_home_tracks(
        &self,
        source: OnlineSource,
        epoch: u64,
        id: &str,
    ) -> Option<HomeDaily> {
        if !self.home_matches(source, epoch) {
            return None;
        }
        let section = match id {
            // 日推保留再次打开时重新获取的行为；其他分区等待时复用已到的预览。
            "daily" if self.home_cancel.is_some() => &self.home_feed.daily,
            "new_songs" => &self.home_feed.new_songs,
            _ => return None,
        };
        section
            .shown
            .as_ref()
            .filter(|page| !page.tracks.is_empty())
            .cloned()
    }

    fn refresh_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, epoch)) = self.home_feed.key else {
            return;
        };
        if self.home_cancel.is_none() && self.home_matches(source, epoch) {
            self.request_home(source, epoch, true, window, cx);
            cx.notify();
        }
    }

    fn request_home(
        &mut self,
        source: OnlineSource,
        epoch: u64,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let surfaces = self.providers.discovery_surfaces(source);
        let mut parts = Vec::new();
        for (id, part, unrequested) in [
            (
                "playlists",
                HomePart::Recommendations,
                self.home_feed.recommendations.unrequested(),
            ),
            ("daily", HomePart::Daily, self.home_feed.daily.unrequested()),
            ("radar", HomePart::Radar, self.home_feed.radar.unrequested()),
            (
                "charts",
                HomePart::Charts,
                self.home_feed.charts.unrequested(),
            ),
            (
                "new_songs",
                HomePart::NewSongs,
                self.home_feed.new_songs.unrequested(),
            ),
        ] {
            if (refresh || unrequested)
                && surfaces.iter().any(|surface| {
                    surface.id == id
                        && (!surface.requires_login || self.providers.has_cookie(source))
                })
            {
                parts.push(part);
            }
        }
        if parts.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.home_cancel = Some(cancel.clone());
        let providers = self.providers.clone();
        cx.spawn_in(window, async move |view, cx| {
            let mut completed = true;
            for part in parts {
                let providers = providers.clone();
                let canceled = cancel.clone();
                let reply = io_pool::run(move || {
                    if canceled.load(Ordering::Relaxed) || !providers.is_current(source, epoch) {
                        return None;
                    }
                    Some(part.load(&providers, source, epoch, &canceled))
                })
                .await;
                let Some(reply) = reply else {
                    completed = false;
                    break;
                };
                let accepted = view.update_in(cx, |this, window, cx| {
                    if !window.is_visible()
                        || !this.accept_home_reply(source, epoch, &cancel, reply)
                    {
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(accepted, Ok(true)) {
                    completed = false;
                    break;
                }
            }
            view.update(cx, |this, cx| {
                if this
                    .home_cancel
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &cancel))
                {
                    if completed {
                        this.home_cancel = None;
                    } else {
                        this.cancel_home();
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn accept_home_reply(
        &mut self,
        source: OnlineSource,
        epoch: u64,
        batch: &Arc<AtomicBool>,
        reply: HomeReply,
    ) -> bool {
        if !self.home_matches(source, epoch)
            || !self
                .home_cancel
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, batch))
        {
            return false;
        }
        match reply {
            HomeReply::Recommendations(result) => self.home_feed.recommendations.receive(result),
            HomeReply::Daily(result) => self.home_feed.daily.receive(result),
            HomeReply::Radar(result) => self.home_feed.radar.receive(result),
            HomeReply::Charts(result) => self.home_feed.charts.receive(result),
            HomeReply::NewSongs(result) => self.home_feed.new_songs.receive(result),
        }
        true
    }

    pub(crate) fn cover(
        &self,
        url: Option<&str>,
        color: u32,
        edge: f32,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .size(px(edge))
            .flex_shrink_0()
            .child(self.cover_fill(
                url,
                ArtworkSize::for_edge(edge),
                color,
                edge * 0.38,
                radius,
                cx,
            ))
            .into_any_element()
    }

    /// 铺满父元素的封面；缺失或读取失败时显示带曲目色调的占位。
    fn cover_fill(
        &self,
        url: Option<&str>,
        size: ArtworkSize,
        color: u32,
        icon: f32,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let image = url.and_then(|url| {
            self.artwork
                .update(cx, |cache, cx| cache.get(url, size, cx))
        });
        div()
            .size_full()
            .rounded(px(radius))
            .overflow_hidden()
            .child(if let Some(image) = image {
                img(image)
                    .size_full()
                    .rounded(px(radius))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                v_flex()
                    .size_full()
                    .rounded(px(radius))
                    .bg(p.fill)
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size_full()
                            .rounded(px(radius))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(Hsla::from(rgb(color)).opacity(0.16))
                            .child(ui::glyph("icons/music.svg", icon).text_color(p.tertiary)),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    /// 记录悬停卡片、行或侧栏项；移出时只清除自己，避免与相邻项的移入事件互相覆盖。
    pub(crate) fn hover_listener(
        &self,
        key: (&'static str, usize),
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            let next = if *hovered {
                Some(key)
            } else if this.home_hover == Some(key) {
                None
            } else {
                return;
            };
            if this.home_hover != next {
                this.home_hover = next;
                cx.notify();
            }
        })
    }

    /// 悬停淡变的蒙层，叠在卡片或行上；按下时立即加深。
    pub(crate) fn veil(
        &self,
        key: (&'static str, usize),
        radius: f32,
        color: Hsla,
        pressed: Hsla,
    ) -> impl IntoElement {
        let (name, index) = key;
        let hovered = self.home_hover == Some(key);
        div()
            .id(ElementId::NamedInteger(
                format!("{name}-press").into(),
                index as u64,
            ))
            .absolute()
            .inset_0()
            .rounded(px(radius))
            .active(move |style| style.bg(pressed))
            .group_active("card", move |style| style.bg(pressed))
            .hover_surface(
                ElementId::NamedInteger(format!("{name}-veil").into(), index as u64),
                hovered,
                color,
            )
    }

    /// 顶部玻璃分段导航：只区分“为你推荐”和“资料库”两个一级区域，指示器滑到当前区域；
    /// 搜索由工具栏尾部的搜索框进入，处于搜索页时两段都不选中。
    fn nav_bar(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        // 最小窗口宽度下收窄分段，避免与搜索框、平台和账号控件挤出工具栏。
        let item_width = if compact { 72.0 } else { 84.0 };
        let items: [(&'static str, &'static str, Page); 2] = [
            ("explore", "为你推荐", Page::Explore),
            ("library", "资料库", Page::Library),
        ];
        let selected = items
            .iter()
            .position(|(_, _, page)| *page == self.page && !self.account_open);
        let indicator = ui::segment_indicator(
            "nav-indicator",
            selected.unwrap_or(0) as f32 * item_width,
            item_width,
            px(8.0),
            selected.is_some(),
            &p,
        );
        let mut buttons = Vec::new();
        for (index, (id, label, page)) in items.into_iter().enumerate() {
            let active = selected == Some(index);
            buttons.push(
                Control::new(id, cx)
                    .when(active, |item| item.surface(p.hover.opacity(0.5), p.pressed))
                    .foreground(if active { p.text } else { p.secondary })
                    .hover_foreground(p.text)
                    .w(px(item_width))
                    .h(px(28.0))
                    .rounded(px(8.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(label),
                    )
                    .accessibility_label(label)
                    .toggled(active)
                    .on_click(cx.listener(move |this, _, _, cx| match page {
                        Page::Explore => this.open_explore(cx),
                        _ => this.open_library(cx),
                    })),
            );
        }
        ui::glass(h_flex().relative().p(px(2.0)), &p, 10.0)
            .child(indicator)
            .children(buttons)
            .into_any_element()
    }

    /// 资料库内的二级分段；收藏内部再区分歌单与专辑。
    fn library_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let items: [(&'static str, &'static str, Filter); 4] = [
            ("playlists", "我的歌单", Filter::Playlists),
            ("collected", "我的收藏", Filter::Collected),
            ("recent", "最近播放", Filter::Recent),
            ("local", "本地音乐", Filter::Local),
        ];
        const TAB_WIDTH: f32 = 76.0;
        const TAB_GAP: f32 = 4.0;
        let origin = self.library_origin();
        let selected = items
            .iter()
            .position(|(_, _, filter)| origin == Some(*filter));
        h_flex()
            .relative()
            .gap(px(TAB_GAP))
            .p(px(2.0))
            .child(ui::segment_indicator(
                "library-tab-indicator",
                selected.unwrap_or(0) as f32 * (TAB_WIDTH + TAB_GAP),
                TAB_WIDTH,
                px(14.0),
                selected.is_some(),
                &p,
            ))
            .children(items.into_iter().map(|(id, label, filter)| {
                let active = origin == Some(filter);
                Control::new(id, cx)
                    .when(active, |item| item.surface(p.hover.opacity(0.5), p.pressed))
                    .foreground(if active { p.text } else { p.secondary })
                    .hover_foreground(p.text)
                    .w(px(TAB_WIDTH))
                    .h(px(28.0))
                    .rounded_full()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(label),
                    )
                    .accessibility_label(label)
                    .toggled(active)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_section(filter, cx)))
            }))
            .into_any_element()
    }

    /// 平台分段控件：只在探索、搜索与歌单/收藏页出现；窄窗只显示平台标识。
    fn source_picker(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let library = self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected);
        if !library && self.page == Page::Library {
            return None;
        }
        let p = ui::palette(cx);
        let current = if self.page == Page::Search {
            self.search_page.source
        } else if library {
            self.library_source
        } else {
            self.selected_source().unwrap_or(self.library_source)
        };
        let item = if compact { 34.0 } else { 80.0 };
        let index = if current == OnlineSource::Netease {
            0.0
        } else {
            1.0
        };
        let indicator =
            ui::segment_indicator("source-indicator", index * item, item, px(6.0), true, &p);
        Some(
            h_flex()
                .relative()
                .p(px(2.0))
                .rounded(px(8.0))
                .bg(p.hover)
                .child(indicator)
                .children(
                    [("netease", OnlineSource::Netease), ("qq", OnlineSource::Qq)]
                        .into_iter()
                        .map(|(id, source)| {
                            let selected = source == current;
                            Control::new(id, cx)
                                .when(selected, |item| {
                                    item.surface(p.hover.opacity(0.5), p.pressed)
                                })
                                .foreground(if selected { p.text } else { p.secondary })
                                .hover_foreground(p.text)
                                .w(px(item))
                                .h(px(26.0))
                                .rounded(px(6.0))
                                .child(
                                    h_flex()
                                        .gap(px(6.0))
                                        .child(img(source_logo(source)).size(px(13.0)))
                                        .when(!compact, |row| {
                                            row.child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(if selected {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .child(if source == OnlineSource::Netease {
                                                        "网易云"
                                                    } else {
                                                        "QQ"
                                                    }),
                                            )
                                        }),
                                )
                                .accessibility_label(source.label())
                                .when(compact, |button| button.tooltip(source.label()))
                                .toggled(selected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.switch_source(source, cx);
                                }))
                        }),
                )
                .into_any_element(),
        )
    }

    fn toolbar(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let compact = width < 820.0;
        let can_back =
            !self.navigation_back.is_empty() || (self.page == Page::Explore && !self.home);
        let source = self.selected_source().unwrap_or(self.library_source);
        let signed_in = self.providers.has_cookie(source);
        h_flex()
            .id("toolbar")
            .h(px(TOOLBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .px(px(14.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .child(
                        ui::icon_button("back", "icons/chevron-left.svg", 18.0, 30.0, false, cx)
                            .disabled(!can_back)
                            .accessibility_label("后退")
                            .tooltip("后退")
                            .on_click(cx.listener(|this, _, _, cx| this.go_history(false, cx))),
                    )
                    .child(
                        ui::icon_button(
                            "forward",
                            "icons/chevron-right.svg",
                            18.0,
                            30.0,
                            false,
                            cx,
                        )
                        .disabled(self.navigation_forward.is_empty())
                        .accessibility_label("前进")
                        .tooltip("前进")
                        .on_click(cx.listener(|this, _, _, cx| this.go_history(true, cx))),
                    ),
            )
            .child(self.nav_bar(compact, cx))
            .child(div().flex_1())
            .child(self.toolbar_search(compact, cx))
            .children(self.source_picker(compact, cx))
            .child(
                ui::icon_button(
                    "account",
                    "icons/circle-user.svg",
                    18.0,
                    30.0,
                    self.account_open,
                    cx,
                )
                .relative()
                // 登录状态用圆点与文字说明双重表达，不只靠颜色。
                .child(
                    div()
                        .absolute()
                        .right(px(4.0))
                        .bottom(px(4.0))
                        .size(px(8.0))
                        .rounded_full()
                        .border_1()
                        .border_color(p.content)
                        .bg(if signed_in {
                            rgb(0x30c060).into()
                        } else {
                            p.tertiary
                        }),
                )
                .accessibility_label(format!(
                    "{}账号，{}",
                    source.label(),
                    if signed_in { "已登录" } else { "未登录" }
                ))
                .tooltip(format!(
                    "{} · {}",
                    source.label(),
                    if signed_in {
                        "已登录"
                    } else {
                        "未登录，点击登录"
                    }
                ))
                .toggled(self.account_open)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_account(window, cx))),
            )
            .into_any_element()
    }

    /// 工具栏尾部的搜索框：获得焦点即进入搜索页（空状态为最近搜索与热搜），Enter 提交，
    /// Esc 清空。搜索是目的明确的操作，不与推荐、资料库并列成一级分段。
    fn toolbar_search(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let active = self.page == Page::Search && !self.account_open;
        div()
            .w(px(if compact { 168.0 } else { 232.0 }))
            .flex_shrink_0()
            .child(
                Input::new(&self.search)
                    .id("search")
                    .h(px(30.0))
                    .rounded(px(8.0))
                    .border_color(if active { p.accent } else { p.separator })
                    .bg(p.fill)
                    .text_size(px(13.0))
                    .prefix(
                        Icon::new(IconName::Search)
                            .size(px(14.0))
                            .text_color(if active { p.text } else { p.secondary }),
                    )
                    .cleanable(true),
            )
            .into_any_element()
    }

    pub(crate) fn source_badge(&self, source: OnlineSource, cx: &App) -> AnyElement {
        let p = ui::palette(cx);
        h_flex()
            .gap(px(5.0))
            .h(px(22.0))
            .pl(px(6.0))
            .pr(px(9.0))
            .rounded(px(6.0))
            .bg(p.fill)
            .child(img(source_logo(source)).size(px(12.0)))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.secondary)
                    .child(source.label()),
            )
            .into_any_element()
    }

    /// 歌单磁贴：小封面在左、两行标题与说明在右；悬停底色淡入，按下加深，网格不因悬停重排。
    fn playlist_tile(
        &self,
        key: (&'static str, usize),
        cover: Option<&str>,
        title: SharedString,
        subtitle: String,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Button {
        let p = ui::palette(cx);
        bare_card(key, cx)
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h(px(TILE_HEIGHT))
            .rounded(px(12.0))
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 12.0, p.hover, p.pressed))
            .child(
                h_flex()
                    .size_full()
                    .px(px(8.0))
                    .gap(px(12.0))
                    .child(
                        div()
                            .relative()
                            .size(px(56.0))
                            .flex_shrink_0()
                            .child(self.cover(cover, 0x8e8e93, 56.0, 8.0, cx))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(p.separator),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .w_full()
                                    .whitespace_normal()
                                    .text_left()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .line_clamp(2)
                                    .child(title.clone()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_left()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(self.open_chevron(key, 14.0, false, cx)),
            )
            .accessibility_label(title)
    }

    /// 普通项的箭头只提亮，重点推荐卡片另加轻推；减少动态时不位移。
    fn open_chevron(
        &self,
        key: (&'static str, usize),
        size: f32,
        featured: bool,
        cx: &App,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let (name, index) = key;
        let hovered = self.home_hover == Some(key);
        let shift = if featured && !cx.reduce_motion() {
            motion::FEATURED_CHEVRON_SHIFT
        } else {
            0.0
        };
        div()
            .w(px(size + 4.0))
            .flex_shrink_0()
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(size))
                    .text_color(p.tertiary),
            )
            .hover_motion(
                ElementId::NamedInteger(format!("{name}-chevron").into(), index as u64),
                hovered,
                move |chevron, hover| chevron.pl(px(shift * hover)).opacity(0.45 + 0.55 * hover),
            )
            .into_any_element()
    }

    /// 每日推荐、私人雷达：左侧三张封面错落叠放，右侧标题与数量。
    fn today_card(&self, index: usize, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let (id, title, hint, icon) = if index == 0 {
            (
                "daily",
                "每日推荐",
                "每天 6:00 更新",
                "icons/calendar-days.svg",
            )
        } else {
            ("radar", "私人雷达", "根据你的口味", "icons/radio.svg")
        };
        let tracks: &[Track] = if index == 0 {
            self.home_feed
                .daily
                .shown
                .as_ref()
                .map_or(&[], |daily| daily.tracks.as_slice())
        } else {
            self.home_feed
                .radar
                .shown
                .as_ref()
                .map_or(&[], |page| page.tracks.as_slice())
        };
        let count = if index == 1 {
            self.home_feed
                .radar
                .shown
                .as_ref()
                .and_then(|page| page.total)
                .map(|count| format!("{count} 首 · {hint}"))
        } else {
            (!tracks.is_empty()).then(|| format!("{} 首 · {hint}", tracks.len()))
        };
        let (error, unrequested) = if index == 0 {
            (
                &self.home_feed.daily.error,
                self.home_feed.daily.unrequested(),
            )
        } else {
            (
                &self.home_feed.radar.error,
                self.home_feed.radar.unrequested(),
            )
        };
        let card_hint = if error.is_some() {
            "读取失败，点击重试"
        } else if unrequested && self.home_cancel.is_some() {
            "正在读取…"
        } else {
            hint
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (day, _) = ui::local_day_hour(now);
        let key = ("discovery", index);
        let hovered = self.home_hover == Some(key);
        let spread = if cx.reduce_motion() {
            0.0
        } else {
            motion::FEATURED_FAN_SPREAD
        };
        // 重点推荐保留小幅封面展开，预留空间保证文字、命中区与卡片布局不变。
        let mut mosaic = div()
            .relative()
            .w(px(52.0 + 30.0 * 2.0))
            .h(px(52.0))
            .flex_shrink_0();
        for slot in (0..3).rev() {
            let track = tracks.get(slot);
            mosaic = mosaic.child(
                div()
                    .absolute()
                    .top_0()
                    .size(px(52.0))
                    .rounded(px(9.0))
                    .border_2()
                    .border_color(p.fill)
                    .shadow(vec![
                        BoxShadow::new(px(2.0), px(0.0), p.shadow.opacity(0.4))
                            .blur_radius(px(6.0)),
                    ])
                    .child(self.cover(
                        track.and_then(|track| track.cover_url.as_deref()),
                        track.map_or(if index == 0 { 0xff8a4c } else { 0x6e7cff }, |track| {
                            track.color
                        }),
                        48.0,
                        7.0,
                        cx,
                    ))
                    .hover_motion(
                        ElementId::NamedInteger("discovery-fan".into(), (index * 3 + slot) as u64),
                        hovered,
                        move |cover, amount| cover.left(px(slot as f32 * (24.0 + spread * amount))),
                    ),
            );
        }
        bare_card(key, cx)
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h(px(84.0))
            .rounded(px(14.0))
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(p.fill)
                    .hover(p.fill)
                    .active(p.fill),
            )
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 14.0, p.hover, p.pressed))
            .child(
                h_flex()
                    .size_full()
                    .px(px(16.0))
                    .gap(px(16.0))
                    .child(mosaic)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(3.0))
                            .child(
                                h_flex()
                                    .gap(px(6.0))
                                    .child(ui::glyph(icon, 14.0).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(title),
                                    )
                                    .when(index == 0, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.0))
                                                .rounded(px(5.0))
                                                .bg(p.accent.opacity(0.16))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.accent)
                                                .child(format!("{day} 日")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(count.unwrap_or_else(|| card_hint.into())),
                            ),
                    )
                    .child(self.open_chevron(key, 16.0, true, cx)),
            )
            .accessibility_label(title)
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.home_matches(source, epoch) {
                    this.load_discovery(source, id, window, cx);
                }
            }))
            .into_any_element()
    }

    /// 公共发现内容：榜单用大封面浏览，新歌用紧凑曲目行直接播放。
    fn public_discovery_section(
        &self,
        id: &'static str,
        title: &'static str,
        inner: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let charts = id == "charts";
        let index = usize::from(!charts);
        let all = ui::push_button(("home-public-all", index), "查看全部", false, cx)
            .h(px(26.0))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.home_matches(source, epoch) {
                    this.load_discovery(source, id, window, cx);
                }
            }));
        let (empty, error, unrequested) = if charts {
            (
                self.home_feed
                    .charts
                    .shown
                    .as_ref()
                    .is_none_or(Vec::is_empty),
                &self.home_feed.charts.error,
                self.home_feed.charts.unrequested(),
            )
        } else {
            (
                self.home_feed
                    .new_songs
                    .shown
                    .as_ref()
                    .is_none_or(|page| page.tracks.is_empty()),
                &self.home_feed.new_songs.error,
                self.home_feed.new_songs.unrequested(),
            )
        };
        let body = if empty {
            div()
                .w_full()
                .text_size(px(13.0))
                .text_color(p.secondary)
                .child(if let Some(error) = error {
                    format!("{error} · 可点击查看全部重试")
                } else if unrequested && self.home_cancel.is_some() {
                    format!("正在读取{title}…")
                } else {
                    "平台暂未返回内容，可点击查看全部重试".into()
                })
                .into_any_element()
        } else if charts {
            let columns = ((inner + TILE_GAP) / 172.0).floor().clamp(2.0, 6.0) as usize;
            let card_width = (inner - TILE_GAP * (columns - 1) as f32) / columns as f32;
            let mut cards = Vec::new();
            for (index, item) in self
                .home_feed
                .charts
                .shown
                .as_deref()
                .unwrap_or_default()
                .iter()
                .take(columns)
                .enumerate()
            {
                let key = ("home-chart", index);
                let playlist = item.clone();
                cards.push(
                    bare_card(key, cx)
                        .relative()
                        .w(px(card_width))
                        .h(px(card_width + 66.0))
                        .rounded(px(12.0))
                        .on_hover(self.hover_listener(key, cx))
                        .child(self.veil(key, 12.0, p.hover, p.pressed))
                        .child(
                            v_flex()
                                .size_full()
                                .gap(px(8.0))
                                .p(px(6.0))
                                .child(self.cover(
                                    item.cover_url.as_deref(),
                                    ui::NETEASE,
                                    card_width - 12.0,
                                    10.0,
                                    cx,
                                ))
                                .child(
                                    div()
                                        .w_full()
                                        .text_left()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .truncate()
                                        .child(item.title.clone()),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .justify_between()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(12.0))
                                                .text_color(p.secondary)
                                                .truncate()
                                                .child(
                                                    item.count
                                                        .filter(|count| *count > 0)
                                                        .map_or_else(
                                                            || "打开榜单".into(),
                                                            |count| format!("{count} 首"),
                                                        ),
                                                ),
                                        )
                                        .child(self.open_chevron(key, 13.0, false, cx)),
                                ),
                        )
                        .accessibility_label(format!("打开{}", item.title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.home_matches(source, epoch) {
                                this.open_discovery_playlist(playlist.clone(), window, cx);
                            }
                        })),
                );
            }
            h_flex()
                .w_full()
                .gap(px(TILE_GAP))
                .items_start()
                .children(cards)
                .into_any_element()
        } else {
            let columns = if inner >= 600.0 { 2 } else { 1 };
            let width = (inner - TILE_GAP * (columns - 1) as f32) / columns as f32;
            let mut rows = Vec::new();
            if let Some(page) = &self.home_feed.new_songs.shown {
                for (index, track) in page.tracks.iter().take(6).enumerate() {
                    let key = ("home-new-song", index);
                    rows.push(
                        bare_card(key, cx)
                            .relative()
                            .w(px(width))
                            .h(px(TILE_HEIGHT))
                            .rounded(px(12.0))
                            .on_hover(self.hover_listener(key, cx))
                            .child(self.veil(key, 12.0, p.hover, p.pressed))
                            .child(
                                h_flex()
                                    .size_full()
                                    .px(px(8.0))
                                    .gap(px(12.0))
                                    .child(self.cover(
                                        track.cover_url.as_deref(),
                                        track.color,
                                        48.0,
                                        8.0,
                                        cx,
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_start()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .text_left()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text)
                                                    .truncate()
                                                    .child(track.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .text_left()
                                                    .text_size(px(12.0))
                                                    .text_color(p.secondary)
                                                    .truncate()
                                                    .child(track.artist.clone()),
                                            ),
                                    )
                                    .child(ui::glyph("glyphs/play.svg", 16.0).text_color(p.accent)),
                            )
                            .accessibility_label(format!("播放{}，{}", track.title, track.artist))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.home_matches(source, epoch)
                                    && let Some(page) = &this.home_feed.new_songs.shown
                                {
                                    let mut tracks = page.tracks.clone();
                                    for track in &mut tracks {
                                        track.liked = this.tracks.iter().any(|existing| {
                                            existing.liked && existing.same_song(track)
                                        });
                                    }
                                    let result = this
                                        .playback
                                        .update(cx, |core, cx| core.play_list(tracks, index, cx));
                                    this.acknowledge(result, window, cx);
                                }
                            })),
                    );
                }
            }
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(rows)
                .into_any_element()
        };
        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(section_header(title, Some(all), &p))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .child(if charts {
                        "从热门榜单里，找到下一首想听的歌"
                    } else {
                        "听听新鲜声音 · 点击歌曲开始播放"
                    }),
            )
            // 预留预览高度，后到的内容不会把下方分区推走。
            .child(
                div()
                    .min_h(px(if charts {
                        let columns = ((inner + TILE_GAP) / 172.0).floor().clamp(2.0, 6.0);
                        (inner - TILE_GAP * (columns - 1.0)) / columns + 66.0
                    } else if inner >= 600.0 {
                        TILE_HEIGHT * 3.0 + TILE_GAP * 2.0
                    } else {
                        TILE_HEIGHT * 6.0 + TILE_GAP * 5.0
                    }))
                    .child(body),
            )
            .into_any_element()
    }

    fn home_view(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let signed_in = self.providers.has_cookie(source);
        let discovery = !self.providers.discovery_surfaces(source).is_empty();
        let gutter = content_gutter(width);
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let (columns, tile_width) = tile_columns(inner);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (_, hour) = ui::local_day_hour(now);
        let loading = self.home_cancel.is_some();
        let feed = &self.home_feed;
        let has_error = [
            &feed.recommendations.error,
            &feed.daily.error,
            &feed.radar.error,
            &feed.charts.error,
            &feed.new_songs.error,
        ]
        .into_iter()
        .any(Option::is_some);
        let has_updates = feed.recommendations.next.is_some()
            || feed.daily.next.is_some()
            || feed.radar.next.is_some()
            || feed.charts.next.is_some()
            || feed.new_songs.next.is_some();
        let subtitle = if loading {
            format!("{} · 正在读取{}…", ui::greeting(hour), source.label())
        } else if has_error {
            format!("{} · 部分内容读取失败", ui::greeting(hour))
        } else if has_updates {
            format!("{} · 重新进入后显示更新", ui::greeting(hour))
        } else {
            format!("{} · 来自{}", ui::greeting(hour), source.label())
        };
        let placeholder = |text: SharedString| {
            div()
                .w_full()
                .py(px(18.0))
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text)
                .into_any_element()
        };
        let grid = |tiles: Vec<Button>| {
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(tiles)
                .into_any_element()
        };
        let mut sections = Vec::new();
        if !signed_in {
            sections.push(
                h_flex()
                    .w_full()
                    .gap(px(14.0))
                    .p(px(16.0))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(p.separator)
                    .child(
                        div()
                            .size(px(36.0))
                            .flex_shrink_0()
                            .p(px(8.0))
                            .rounded(px(10.0))
                            .bg(Hsla::from(rgb(source_color(source))).opacity(0.16))
                            .child(img(source_logo(source)).size_full()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(format!("登录{}", source.label())),
                            )
                            .child(div().text_size(px(12.0)).text_color(p.secondary).child(
                                if discovery {
                                    "先逛逛榜单与新歌，登录后还可获取每日推荐和私人雷达。"
                                } else {
                                    "登录后查看你的歌单；未登录仍可搜索与播放本地音乐。"
                                },
                            )),
                    )
                    .child(
                        ui::push_button("home-login", "登录", true, cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.account_open = true;
                                cx.notify();
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        if discovery && signed_in {
            let recommendations = feed.recommendations.shown.as_deref().unwrap_or_default();
            let card_width = (inner - TILE_GAP) / 2.0;
            sections.push(
                h_flex()
                    .w_full()
                    .gap(px(TILE_GAP))
                    .child(self.today_card(0, card_width, cx))
                    .child(self.today_card(1, card_width, cx))
                    .into_any_element(),
            );
            let all = ui::push_button("home-all-recommend", "全部", false, cx)
                .h(px(26.0))
                .disabled(recommendations.is_empty())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.home_matches(source, epoch) {
                        this.load_discovery(source, "playlists", window, cx);
                    }
                }));
            let body = if recommendations.is_empty() {
                placeholder(if let Some(error) = &feed.recommendations.error {
                    error.clone().into()
                } else if loading && feed.recommendations.unrequested() {
                    "正在获取推荐歌单…".into()
                } else if signed_in {
                    "暂时没有推荐歌单".into()
                } else {
                    "登录后显示为你推荐的歌单".into()
                })
            } else {
                let mut tiles = Vec::new();
                // 推荐只预览两行，完整列表从“全部”进入。
                for (index, item) in recommendations.iter().take(columns * 2).enumerate() {
                    let playlist = item.clone();
                    // 部分推荐歌单（如雷达类）接口返回 0 首，不展示这个误导性的数字。
                    let subtitle = match (
                        item.count.filter(|count| *count > 0),
                        item.creator.is_empty(),
                    ) {
                        (Some(count), true) => format!("{count} 首"),
                        (Some(count), false) => format!("{count} 首 · {}", item.creator),
                        (None, true) => "平台推荐".into(),
                        (None, false) => item.creator.clone(),
                    };
                    tiles.push(
                        self.playlist_tile(
                            ("recommend", index),
                            item.cover_url.as_deref(),
                            item.title.clone().into(),
                            subtitle,
                            tile_width,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this.home_matches(source, epoch) {
                                    this.open_discovery_playlist(playlist.clone(), window, cx);
                                }
                            },
                        )),
                    );
                }
                grid(tiles)
            };
            sections.push(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(section_header("为你推荐的歌单", Some(all), &p))
                    // 预留两行高度，推荐返回时不推移下方公共分区。
                    .child(
                        div()
                            .when(signed_in, |body| {
                                body.min_h(px(TILE_HEIGHT * 2.0 + TILE_GAP))
                            })
                            .child(body),
                    )
                    .into_any_element(),
            );
        }
        for (id, title) in [("charts", "网易云榜单"), ("new_songs", "新歌速递")] {
            if self
                .providers
                .discovery_surfaces(source)
                .iter()
                .any(|surface| surface.id == id)
            {
                sections.push(self.public_discovery_section(id, title, inner, cx));
            }
        }
        h_flex()
            .id("explore-scroll")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&feed.scroll)
            .items_start()
            .justify_center()
            .px(px(gutter))
            .child(
                v_flex()
                    .w(px(inner))
                    .flex_shrink_0()
                    .pt(px(6.0))
                    .pb(px(28.0))
                    .gap(px(22.0))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(page_title("今日", Some(subtitle), &p))
                            .when(signed_in || discovery, |header| {
                                header.child(
                                    ui::push_button("home-refresh", "刷新", false, cx)
                                        .h(px(26.0))
                                        .disabled(loading)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.refresh_home(window, cx);
                                        })),
                                )
                            }),
                    )
                    .children(sections)
                    // 切换平台时内容短暂淡入，不移动布局。
                    .page_in(ElementId::Name(format!("home-source-{source:?}").into())),
            )
            .into_any_element()
    }

    /// 本地音乐排序：下拉按钮，选项浮层锚定在按钮下方；Esc 或外部点击关闭。
    fn library_sort(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let menu = if self.lyrics_open {
            None
        } else {
            motion::menu_presence("library-sort-menu", self.library_sort_open, window, cx)
        };
        div()
            .id("library-sort-control")
            .relative()
            .child(
                ui::push_button("library-sort", self.track_sort.label(), false, cx)
                    .icon(Icon::new(IconName::ChevronDown).size(px(13.0)))
                    .accessibility_label("曲库排序")
                    .tooltip("排序方式")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library_sort_open = !this.library_sort_open;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .when_some(menu, |control, progress| {
                control.child(
                    deferred(
                        div()
                            .absolute()
                            .top(px(30.0))
                            .right_0()
                            .child(motion::menu_frame(
                                ui::popover(
                                    v_flex()
                                        .id("library-sort-menu")
                                        .occlude()
                                        .min_w(px(140.0))
                                        .p(px(4.0))
                                        .gap(px(2.0)),
                                    &p,
                                )
                                .children(
                                    [TrackSort::Added, TrackSort::Title, TrackSort::Artist]
                                        .into_iter()
                                        .enumerate()
                                        .map(|(index, sort)| {
                                            let selected = self.track_sort == sort;
                                            Control::new(("library-sort-option", index), cx)
                                                .w_full()
                                                .h(px(26.0))
                                                .justify_start()
                                                .px(px(8.0))
                                                .rounded(px(6.0))
                                                .child(
                                                    h_flex()
                                                        .gap(px(6.0))
                                                        .child(div().w(px(14.0)).when(
                                                            selected,
                                                            |mark| {
                                                                mark.child(
                                                                    Icon::new(IconName::Check)
                                                                        .size(px(13.0)),
                                                                )
                                                            },
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(px(13.0))
                                                                .child(sort.label()),
                                                        ),
                                                )
                                                .toggled(selected)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if this.track_sort != sort {
                                                        this.track_sort = sort;
                                                        this.rebuild_track_list();
                                                    }
                                                    this.library_sort_open = false;
                                                    cx.notify();
                                                }))
                                        }),
                                ),
                                progress,
                            )),
                    )
                    .with_priority(2),
                )
            })
            .into_any_element()
    }

    fn collection_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .gap(px(6.0))
            .children(
                [
                    (false, "collection-playlists", "歌单"),
                    (true, "collection-albums", "专辑"),
                ]
                .into_iter()
                .map(|(albums, id, label)| {
                    ui::push_button(id, label, self.library_albums == albums, cx)
                        .h(px(28.0))
                        .toggled(self.library_albums == albums)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.library_albums = albums;
                            this.playlists_scroll.scroll_to_item(0, ScrollStrategy::Top);
                            this.ensure_library_shelf(cx);
                            cx.notify();
                        }))
                }),
            )
            .into_any_element()
    }

    fn ensure_library_albums(&mut self, cx: &mut Context<Self>) {
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if self.providers.has_cookie(source)
            && !self
                .album_shelf
                .as_ref()
                .is_some_and(|shelf| shelf.source == source && shelf.epoch == epoch)
        {
            self.load_library_albums(cx);
        }
    }

    fn load_library_albums(&mut self, cx: &mut Context<Self>) {
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        let previous = self
            .album_shelf
            .take()
            .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
            .map(|shelf| shelf.albums)
            .unwrap_or_default();
        let request = Arc::new(());
        self.album_shelf = Some(AlbumShelf {
            source,
            epoch,
            loading: true,
            albums: previous,
            error: None,
            request: request.clone(),
        });
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.user_albums(source, epoch));
        cx.spawn(async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if !this.providers.is_current(source, epoch) {
                    return;
                }
                let Some(shelf) = this
                    .album_shelf
                    .as_mut()
                    .filter(|shelf| Arc::ptr_eq(&shelf.request, &request))
                else {
                    return;
                };
                shelf.loading = false;
                match result {
                    Ok(albums) => shelf.albums = albums,
                    Err(error) => shelf.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_library_album(
        &mut self,
        source: OnlineSource,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_history();
        self.select_filter(source_filter(source), cx);
        self.page = Page::Library;
        self.home = false;
        self.playlist_loading = true;
        let sequence = self.search_sequence;
        let epoch = self.providers.epoch(source);
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.open_album(source, &id, epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if this.search_sequence != sequence
                    || this.selected_source() != Some(source)
                    || !this.providers.is_current(source, epoch)
                {
                    return;
                }
                this.playlist_loading = false;
                match result {
                    Ok(page) => this.accept_playlist_page(page, false),
                    Err(error) => this.message = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn library_albums_view(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.library_source;
        let signed_in = self.providers.has_cookie(source);
        let shelf = self
            .album_shelf
            .as_ref()
            .filter(|shelf| shelf.source == source && shelf.epoch == self.providers.epoch(source));
        let (columns, tile_width) = tile_columns(inner);
        if !signed_in {
            return empty_state(
                "icons/circle-user.svg",
                format!("登录{}后查看收藏的专辑", source.label()),
                "在音源与账号中登录后，可读取平台收藏。",
                Some(
                    ui::push_button("library-login", "去登录", true, cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.push_history();
                            this.select_filter(source_filter(source), cx);
                            this.account_open = true;
                            cx.notify();
                        },
                    )),
                ),
                &p,
            )
            .into_any_element();
        }
        let albums = shelf
            .map(|shelf| shelf.albums.as_slice())
            .unwrap_or_default();
        if albums.is_empty() {
            let (title, hint) = if shelf.is_some_and(|shelf| shelf.loading) {
                ("正在读取收藏的专辑", "请稍候。".to_string())
            } else if let Some(error) = shelf.and_then(|shelf| shelf.error.clone()) {
                ("暂时无法读取收藏的专辑", error)
            } else {
                (
                    "还没有收藏的专辑",
                    "在平台收藏的专辑会显示在这里。".to_string(),
                )
            };
            return empty_state("icons/music.svg", title, hint, None, &p).into_any_element();
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(
                shelf
                    .and_then(|shelf| shelf.error.as_ref())
                    .map(|error| notice(error.clone(), &p)),
            )
            .child(
                uniform_list(
                    "library-album-grid",
                    albums.len().div_ceil(columns),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| {
                                let mut cards = Vec::new();
                                if let Some(shelf) = this.album_shelf.as_ref().filter(|shelf| {
                                    shelf.source == this.library_source
                                        && shelf.epoch == this.providers.epoch(this.library_source)
                                }) {
                                    for (index, album) in shelf
                                        .albums
                                        .iter()
                                        .enumerate()
                                        .skip(row * columns)
                                        .take(columns)
                                    {
                                        let source = shelf.source;
                                        let id = album.id.clone();
                                        cards.push(
                                            this.playlist_tile(
                                                ("library-album", index),
                                                album.cover_url.as_deref(),
                                                album.title.clone().into(),
                                                album.count.map_or_else(
                                                    || album.artist.clone(),
                                                    |count| {
                                                        if album.artist.is_empty() {
                                                            format!("{count} 首")
                                                        } else {
                                                            format!("{count} 首 · {}", album.artist)
                                                        }
                                                    },
                                                ),
                                                tile_width,
                                                cx,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.open_library_album(
                                                        source,
                                                        id.clone(),
                                                        window,
                                                        cx,
                                                    )
                                                }),
                                            ),
                                        );
                                    }
                                }
                                h_flex()
                                    .h(px(TILE_HEIGHT + TILE_GAP))
                                    .gap(px(TILE_GAP))
                                    .items_start()
                                    .children(cards)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.playlists_scroll)
                .flex_1()
                .h_full(),
            )
            .into_any_element()
    }

    /// 进入资料库时按平台与账号 epoch 读取，收藏专辑独立缓存。
    pub(crate) fn ensure_library_shelf(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Library
            || !matches!(self.filter, Filter::Playlists | Filter::Collected)
        {
            return;
        }
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if self.filter == Filter::Collected && self.library_albums {
            self.ensure_library_albums(cx);
            return;
        }
        if self
            .library_shelf
            .as_ref()
            .is_some_and(|shelf| shelf.source == source && shelf.epoch == epoch)
            || !self.providers.has_cookie(source)
        {
            return;
        }
        self.load_library_shelf(cx);
    }

    /// 读取全部账号歌单分页；刷新时保留已有卡片，旧请求由取消标记与平台/epoch 双重丢弃。
    fn load_library_shelf(&mut self, cx: &mut Context<Self>) {
        if self.filter == Filter::Collected && self.library_albums {
            self.load_library_albums(cx);
            return;
        }
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if let Some(cancel) = self.library_shelf_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let previous = self
            .library_shelf
            .take()
            .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
            .map(|shelf| shelf.playlists)
            .unwrap_or_default();
        self.library_shelf = Some(LibraryShelf {
            source,
            epoch,
            loading: true,
            playlists: previous,
            error: None,
            limited: false,
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.library_shelf_cancel = Some(cancel.clone());
        let background_cancel = cancel.clone();
        let providers = self.providers.clone();
        let task = io_pool::run(move || {
            let mut page = providers.user_playlists(source, epoch)?;
            let mut playlists = std::mem::take(&mut page.playlists);
            let mut limited = page.limited;
            let mut error = None;
            let mut next = page.next.take();
            while let Some(cursor) = next.take() {
                if background_cancel.load(Ordering::Relaxed) {
                    break;
                }
                match providers.next_user_playlist_page(cursor) {
                    Ok(page) => {
                        for playlist in page.playlists {
                            if !playlists.iter().any(|item| item.id == playlist.id) {
                                playlists.push(playlist);
                            }
                        }
                        limited = page.limited;
                        next = page.next;
                    }
                    Err(message) => error = Some(message),
                }
            }
            Ok::<_, String>((playlists, limited, error))
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if cancel.load(Ordering::Relaxed) || !this.providers.is_current(source, epoch) {
                    return;
                }
                let Some(shelf) = this
                    .library_shelf
                    .as_mut()
                    .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
                else {
                    return;
                };
                shelf.loading = false;
                match result {
                    Ok((playlists, limited, error)) => {
                        shelf.playlists = playlists;
                        shelf.limited = limited;
                        shelf.error = error;
                    }
                    Err(error) => shelf.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 从我的库打开歌单：歌单详情仍挂在我的库下，后退回到原分类。
    fn open_library_playlist(
        &mut self,
        source: OnlineSource,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_history();
        self.select_filter(source_filter(source), cx);
        self.page = Page::Library;
        self.home = false;
        self.playlist_input
            .update(cx, |input, cx| input.set_value(id, window, cx));
        self.load_playlist(false, window, cx);
    }

    /// 歌单/收藏页：自动填充的卡片网格、读取骨架或说明。
    fn library_shelf_view(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.library_source;
        let collected = self.filter == Filter::Collected;
        if collected && self.library_albums {
            return self.library_albums_view(inner, cx);
        }
        let signed_in = self.providers.has_cookie(source);
        let shelf = self
            .library_shelf
            .as_ref()
            .filter(|shelf| shelf.source == source && shelf.epoch == self.providers.epoch(source));
        let loading = shelf.is_some_and(|shelf| shelf.loading);
        let items = shelf
            .map(|shelf| {
                shelf
                    .playlists
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.subscribed == collected)
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let (columns, tile_width) = tile_columns(inner);
        let body = if !signed_in {
            empty_state(
                "icons/circle-user.svg",
                format!("登录{}后查看你的歌单", source.label()),
                "登录只影响平台歌单与推荐；本地音乐和正在播放的内容不受影响。",
                Some(
                    ui::push_button("library-login", "去登录", true, cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.push_history();
                            this.select_filter(source_filter(source), cx);
                            this.account_open = true;
                            cx.notify();
                        },
                    )),
                ),
                &p,
            )
            .into_any_element()
        } else if items.is_empty() && loading {
            // 读取骨架：仅在读取期间呼吸，结束即停止；减少动态时为静态。
            h_flex()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children((0..(columns * 2).min(8)).map(|index| {
                    h_flex()
                        .w(px(tile_width))
                        .h(px(TILE_HEIGHT))
                        .px(px(8.0))
                        .gap(px(12.0))
                        .child(div().size(px(56.0)).rounded(px(8.0)).bg(p.fill))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(relative(0.8))
                                        .h(px(12.0))
                                        .rounded(px(4.0))
                                        .bg(p.fill),
                                )
                                .child(
                                    div()
                                        .w(relative(0.4))
                                        .h(px(10.0))
                                        .rounded(px(4.0))
                                        .bg(p.fill),
                                ),
                        )
                        .pulse(("library-skeleton", index))
                }))
                .into_any_element()
        } else if items.is_empty() {
            match shelf.and_then(|shelf| shelf.error.clone()) {
                Some(error) => empty_state(
                    "icons/triangle-alert.svg",
                    "这个平台暂时无法加载",
                    error,
                    Some(
                        ui::push_button("library-retry", "重试", false, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                    ),
                    &p,
                )
                .into_any_element(),
                None => empty_state(
                    if collected {
                        "icons/bookmark.svg"
                    } else {
                        "icons/list-music.svg"
                    },
                    if collected {
                        "还没有收藏的歌单"
                    } else {
                        "这个平台暂时没有你创建的歌单"
                    },
                    "也可以在探索页打开推荐歌单，或用歌单链接直接读取。",
                    None,
                    &p,
                )
                .into_any_element(),
            }
        } else {
            let rows = items.len().div_ceil(columns);
            let items = Rc::new(items);
            uniform_list(
                "library-shelf-grid",
                rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let source = this.library_source;
                    range
                        .map(|row| {
                            let mut cards = Vec::new();
                            for index in items.iter().skip(row * columns).take(columns) {
                                let Some(item) = this
                                    .library_shelf
                                    .as_ref()
                                    .and_then(|shelf| shelf.playlists.get(*index))
                                else {
                                    continue;
                                };
                                let id = item.id.clone();
                                let cover = item.cover_url.clone();
                                let title = item.title.clone();
                                let subtitle =
                                    item.count.map_or("—".into(), |count| format!("{count} 首"));
                                cards.push(
                                    this.playlist_tile(
                                        ("library-playlist", *index),
                                        cover.as_deref(),
                                        title.into(),
                                        subtitle,
                                        tile_width,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.open_library_playlist(
                                                source,
                                                id.clone(),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                                );
                            }
                            h_flex()
                                .h(px(TILE_HEIGHT + TILE_GAP))
                                .gap(px(TILE_GAP))
                                .items_start()
                                .children(cards)
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.playlists_scroll)
            .flex_1()
            .h_full()
            .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body)
            .when(shelf.is_some_and(|shelf| shelf.limited), |view| {
                view.child(notice("已到 2000 项读取上限，其余歌单可用链接打开", &p).mt(px(8.0)))
            })
            .into_any_element()
    }

    /// 资料库页：歌单/收藏为卡片网格，最近播放与本地音乐为曲目列表。
    fn library_view(
        &self,
        gutter: f32,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let shelf = matches!(self.filter, Filter::Playlists | Filter::Collected);
        let count = self.visible_tracks(cx).len();
        let recent = self.filter == Filter::Recent;
        let summary = format!("{count} 首");
        let notices = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone())
            .into_iter()
            .chain(
                self.persistence
                    .as_ref()
                    .and_then(|state| state.read(cx).notice.clone()),
            )
            .map(|text| notice(text, &p))
            .collect::<Vec<_>>();
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let subtitle = match self.filter {
            Filter::Playlists => format!("{}账号创建的歌单", self.library_source.label()),
            Filter::Collected => format!(
                "{}账号收藏的{}",
                self.library_source.label(),
                if self.library_albums {
                    "专辑"
                } else {
                    "歌单"
                }
            ),
            Filter::Recent => format!("最近播放 · {summary}"),
            _ => format!("本机索引的音乐 · {summary}"),
        };
        let signed_in = self.providers.has_cookie(self.library_source);
        let loading = if self.filter == Filter::Collected && self.library_albums {
            self.album_shelf.as_ref().is_some_and(|shelf| {
                shelf.loading
                    && shelf.source == self.library_source
                    && shelf.epoch == self.providers.epoch(self.library_source)
            })
        } else {
            self.library_shelf.as_ref().is_some_and(|shelf| {
                shelf.loading
                    && shelf.source == self.library_source
                    && shelf.epoch == self.providers.epoch(self.library_source)
            })
        };
        let actions = if shelf {
            h_flex()
                .when(signed_in, |row| {
                    row.child(
                        ui::icon_button(
                            "library-refresh",
                            "icons/refresh-cw.svg",
                            15.0,
                            30.0,
                            false,
                            cx,
                        )
                        .accessibility_label(if loading { "正在刷新" } else { "刷新" })
                        .tooltip(if loading { "正在刷新" } else { "刷新" })
                        .disabled(loading)
                        .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                    )
                })
                .into_any_element()
        } else if recent {
            ui::push_button("clear-recent", "清空记录", false, cx)
                .tooltip("只清空本机播放记录，不影响曲库与队列")
                .disabled(count == 0)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.library
                        .update(cx, |library, cx| library.clear_recent(cx));
                    this.refresh_library_tracks(cx);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            h_flex()
                .flex_wrap()
                .justify_end()
                .gap(px(8.0))
                .child(
                    ui::push_button("play-all", "播放全部", true, cx)
                        .icon(Icon::new(IconName::Play).size(px(13.0)))
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(index) = this.visible_tracks(cx).first().copied() {
                                this.play_track(index, window, cx);
                            }
                        })),
                )
                .child(
                    ui::push_button("enqueue-all", "加入队列", false, cx)
                        .icon(Icon::new(IconName::Plus).size(px(13.0)))
                        .disabled(count == 0)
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
                        })),
                )
                .child(self.library_sort(window, cx))
                .child(
                    ui::push_button("import-folder", "添加文件夹", false, cx)
                        .icon(Icon::new(IconName::FolderOpen).size(px(13.0)))
                        .disabled(self.importing)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.import_kind(true, window, cx)),
                        ),
                )
                .child(if self.importing {
                    ui::push_button("cancel-import", "停止导入", false, cx)
                        .loading(true)
                        .tooltip("正在选择或扫描音乐；已有曲库仍可播放")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(cancel) = &this.import_cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                            this.message =
                                Some("正在停止导入；文件选择器如仍打开，请关闭它".into());
                            cx.notify();
                        }))
                } else {
                    ui::push_button("import", "添加音乐", false, cx)
                        .icon(Icon::new(IconName::Plus).size(px(13.0)))
                        .on_click(cx.listener(|this, _, window, cx| this.import(window, cx)))
                })
                .into_any_element()
        };
        let body = if shelf {
            self.library_shelf_view(inner, cx)
        } else if count == 0 {
            let (icon, headline, hint) = if recent {
                (
                    "icons/clock-3.svg",
                    "还没有播放记录",
                    "在探索页或本地音乐中播放歌曲后，会记录在这里。",
                )
            } else {
                (
                    "icons/hard-drive.svg",
                    "还没有导入本地音乐",
                    "选择音乐文件夹建立本机索引；移出记录不会删除原文件。",
                )
            };
            empty_state(icon, headline, hint, None, &p).into_any_element()
        } else {
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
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
        let filter_id = match self.filter {
            Filter::Recent => "recent",
            Filter::Local => "local",
            Filter::Playlists => "playlists",
            Filter::Collected => "collected",
            _ => "library",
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
                    .pt(px(6.0))
                    .gap(px(14.0))
                    .child(page_title("资料库", Some(subtitle), &p))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .justify_between()
                            .gap(px(12.0))
                            .child(self.library_tabs(cx))
                            .child(actions),
                    )
                    .when(self.filter == Filter::Collected, |view| {
                        view.child(self.collection_tabs(cx))
                    })
                    .children(notices)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(body)
                            .page_in(ElementId::Name(format!("library-tab-{filter_id}").into())),
                    ),
            )
            .into_any_element()
    }

    /// 曲目列表表头：与行内对齐的列名与分隔线。
    pub(crate) fn column_header(&self, playlists: bool, cx: &App) -> AnyElement {
        let p = ui::palette(cx);
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .h(px(28.0))
                    .px(px(12.0))
                    .gap(px(12.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.secondary)
                    .child(div().w(px(24.0)).text_right().child("#"))
                    .child(
                        div()
                            .flex_1()
                            .child(if playlists { "歌单" } else { "标题" }),
                    )
                    .when(!playlists, |row| {
                        row.child(div().w(px(44.0)).text_right().child("时长"))
                    }),
            )
            .child(div().h(px(1.0)).bg(p.separator))
            .into_any_element()
    }

    // 歌曲、歌单、搜索结果与账号页共用的列表页。
    fn list_view(
        &self,
        gutter: f32,
        width: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.selected_source().is_none() {
            return self.library_view(gutter, width, window, cx);
        }
        let p = ui::palette(cx);
        let count = self.visible_tracks(cx).len();
        let source = self.selected_source();
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let default_title = match self.filter {
            Filter::Netease => "网易云音乐",
            Filter::Qq => "QQ 音乐",
            _ => "音乐",
        };
        // 首次读取歌单时还没有详情，不能沿用上一页的标题和说明。
        let opening = self.playlist_loading && self.playlist.is_none();
        let title = if self.account_open {
            "音源与账号".to_string()
        } else if opening {
            "正在打开内容".to_string()
        } else if self.user_playlists_open {
            "我的歌单".to_string()
        } else {
            self.playlist.as_ref().map_or_else(
                || {
                    self.discovery_title
                        .clone()
                        .unwrap_or_else(|| default_title.to_string())
                },
                |page| page.title.clone(),
            )
        };
        let subtitle = if self.account_open || opening {
            None
        } else if let Some(items) = &self.discovery_items {
            Some(format!("{} 张歌单", items.len()))
        } else if self.user_playlists_open {
            Some(format!(
                "{} 张歌单",
                self.user_playlists
                    .as_ref()
                    .map_or(0, |page| page.playlists.len())
            ))
        } else if self.discovery_title.is_some() {
            Some(format!("{count} 首 · 来自{}", default_title))
        } else {
            None
        };
        let message = self
            .message
            .clone()
            .or_else(|| self.playback_state.snapshot.error.clone());
        let storage_notice = self
            .persistence
            .as_ref()
            .and_then(|state| state.read(cx).notice.clone());
        let detail = self
            .playlist
            .as_ref()
            .filter(|_| !self.user_playlists_open && !self.account_open);
        let mut track_actions = (!self.user_playlists_open && !self.account_open && count > 0)
            .then(|| {
                h_flex()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        ui::push_button(
                            "play-all",
                            if self.playlist_incomplete() {
                                "播放已读取的歌曲"
                            } else {
                                "播放全部"
                            },
                            true,
                            cx,
                        )
                        .icon(Icon::new(IconName::Play).size(px(13.0)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(index) = this.visible_tracks(cx).first().copied() {
                                this.play_track(index, window, cx);
                            }
                        })),
                    )
                    .child(
                        ui::push_button("enqueue-all", "加入队列", false, cx)
                            .icon(Icon::new(IconName::Plus).size(px(13.0)))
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
                            })),
                    )
                    .when(self.playlist_loading, |view| {
                        view.child(
                            ui::push_button("cancel-playlist", "停止读取", false, cx).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.search_sequence += 1;
                                    this.playlist_loading = false;
                                    this.message =
                                        Some("已停止后续分页，保留已读取歌曲；可继续读取".into());
                                    cx.notify();
                                }),
                            ),
                        )
                    })
                    .into_any_element()
            });
        let header =
            if let Some(page) = detail {
                // 歌单详情：大封面、标题、来源和作者，操作贴齐信息区底部；矮窗口限制封面高度。
                let edge = (width * 0.2)
                    .clamp(132.0, 220.0)
                    .min((height * 0.26).max(120.0));
                let compact = inner <= 680.0 || height < 700.0;
                v_flex()
                    .flex_shrink_0()
                    .child(
                        h_flex()
                            .items_end()
                            .gap(px(if compact { 16.0 } else { 24.0 }))
                            .child(
                                div()
                                    .rounded(px(12.0))
                                    .shadow(vec![
                                        BoxShadow::new(px(0.0), px(8.0), p.shadow)
                                            .blur_radius(px(24.0))
                                            .spread_radius(px(-8.0)),
                                    ])
                                    .child(self.cover(
                                        page.cover_url.as_deref(),
                                        0x8e8e93,
                                        edge,
                                        12.0,
                                        cx,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.0))
                                    // 来源标签贴内容宽度，不拉伸成整行底条。
                                    .child(h_flex().children(
                                        source.map(|source| self.source_badge(source, cx)),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(if compact { 22.0 } else { 28.0 }))
                                            .line_height(relative(1.2))
                                            .font_weight(FontWeight::BOLD)
                                            .line_clamp(2)
                                            .child(title),
                                    )
                                    .when(!page.creator.is_empty(), |view| {
                                        view.child(
                                            div()
                                                .text_size(px(13.0))
                                                .text_color(p.secondary)
                                                .truncate()
                                                .child(page.creator.clone()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(p.secondary)
                                            .child(format!("已显示 {count} 首")),
                                    )
                                    .when_some(track_actions.take(), |view, actions| {
                                        view.child(div().mt(px(6.0)).child(actions))
                                    }),
                            ),
                    )
                    .into_any_element()
            } else {
                page_title(title, subtitle, &p)
                    .flex_shrink_0()
                    .into_any_element()
            };
        let body = if let Some(source) = source.filter(|_| self.account_open) {
            div()
                .id("account-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.browse_scroll)
                .child(self.account_panel(source, cx))
                .into_any_element()
        } else {
            let list = if self.discovery_items.is_some() {
                self.discovery_list(cx)
            } else if self.user_playlists_open {
                self.user_playlist_list(cx)
            } else if count == 0 {
                let (icon, headline, hint) = if self.discovery_loading {
                    ("icons/loader.svg", "正在获取推荐内容…", "")
                } else if self.playlist_loading {
                    ("icons/loader.svg", "正在读取歌单…", "")
                } else if self.playlist.is_some() {
                    (
                        "icons/list-music.svg",
                        "当前没有可显示的曲目",
                        "缺失详情会单独计数；有后续分页时可继续加载",
                    )
                } else if self.discovery_title.is_some() {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的推荐内容",
                        "可返回探索页重新进入，或检查账号状态",
                    )
                } else {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的内容",
                        "可返回探索页重新进入，或到搜索页查找歌曲",
                    )
                };
                empty_state(icon, headline, hint, None, &p).into_any_element()
            } else {
                uniform_list(
                    "tracks",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|row| this.track_row(row, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.tracks_scroll)
                .flex_1()
                .h_full()
                .into_any_element()
            };
            let locate = self.locate_button(self.current_row(cx), cx);
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .gap(px(10.0))
                .when_some(track_actions.take(), |view, actions| view.child(actions))
                .when(
                    count > 0 || self.discovery_items.is_some() || self.user_playlists_open,
                    |view| {
                        view.child(self.column_header(
                            self.user_playlists_open || self.discovery_items.is_some(),
                            cx,
                        ))
                    },
                )
                .child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(list)
                        .children(locate),
                )
                .when(
                    !self.user_playlists_open && self.playlist.is_some(),
                    |view| view.child(self.playlist_footer(cx)),
                )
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
                    .pt(px(6.0))
                    .gap(px(14.0))
                    .child(header)
                    .when(self.importing, |view| {
                        view.child(
                            notice("正在选择或扫描音乐；已有曲库仍可播放", &p).child(
                                ui::push_button("cancel-import", "停止导入", false, cx)
                                    .h(px(26.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(cancel) = &this.import_cancel {
                                            cancel.store(true, Ordering::Relaxed);
                                        }
                                        this.message = Some(
                                            "正在停止导入；文件选择器如仍打开，请关闭它".into(),
                                        );
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                    .when_some(message, |view, message| view.child(notice(message, &p)))
                    .when_some(storage_notice, |view, message| {
                        view.child(notice(message, &p))
                    })
                    .child(body),
            )
            .into_any_element()
    }

    /// “更多”按钮与锚定在它上方的菜单；菜单延后绘制，浮在相邻内容之上。
    fn more_control(&self, hit: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let menu = motion::menu_presence("more-menu", self.more_open, window, cx);
        div()
            .id("more-control")
            .test_support()
            .relative()
            .child(
                ui::icon_button(
                    "more-player",
                    "icons/ellipsis.svg",
                    16.0,
                    hit,
                    self.more_open,
                    cx,
                )
                .accessibility_label("更多播放选项")
                .tooltip("更多播放选项")
                .toggled(self.more_open)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.more_open = !this.more_open;
                    // 按钮不夺焦点；交还主视图，Esc 才是关菜单而不是清空搜索框。
                    window.focus(&this.focus, cx);
                    cx.notify();
                })),
            )
            .when_some(menu, |control, progress| {
                control.child(
                    deferred(
                        div()
                            .absolute()
                            .right_0()
                            .bottom(px(hit + 6.0))
                            .child(motion::menu_frame(self.player_menu(cx), progress)),
                    )
                    .with_priority(2),
                )
            })
            .into_any_element()
    }

    /// 收起队列时的“接下来播放”预览：当前项之后的若干首，单击即播放该队列位置。
    fn up_next(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let queue = self.playback_state.queue.clone();
        let session = self.playback_state.session;
        let start = self.playback_state.current.map_or(0, |current| current + 1);
        if start >= queue.len() {
            return div()
                .flex_1()
                .pt(px(6.0))
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(if queue.is_empty() {
                    "从右侧列表选择歌曲，或点“加入队列”"
                } else {
                    "这是队列中的最后一首"
                })
                .into_any_element();
        }
        let mut rows = Vec::new();
        for index in start..queue.len().min(start + 12) {
            let track = &queue[index];
            let play_queue = queue.clone();
            let key = ("upnext", index);
            let hovered = self.home_hover == Some(key);
            rows.push(
                h_flex()
                    .id(key)
                    .relative()
                    .h(px(46.0))
                    .flex_shrink_0()
                    .w_full()
                    .px(px(8.0))
                    .gap(px(10.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .on_hover(self.hover_listener(key, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_queue(
                            QueueAction::Play,
                            index,
                            play_queue.clone(),
                            session,
                            window,
                            cx,
                        )
                    }))
                    .child(self.veil(key, 8.0, p.hover, p.pressed))
                    // 序号悬停换成播放三角，与曲目行同一语法：点这一行就播放它。
                    .child(hover_index(
                        (index - start + 1).to_string(),
                        key,
                        hovered,
                        &p,
                    ))
                    .child(self.cover(track.cover_url.as_deref(), track.color, 32.0, 5.0, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(p.text)
                                    .truncate()
                                    .child(track.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(track.artist.clone()),
                            ),
                    ),
            );
        }
        v_flex()
            .id("up-next")
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .children(rows)
            .into_any_element()
    }

    /// 听歌台：浮在内容画布左侧的玻璃卡片，当前曲、播放控制、音量与队列放在一起。
    /// 收起队列时封面大、只预览接下来几首；展开队列时封面收成一行，队列可编辑与拖动排序。
    /// `surface` 为卡片底色：歌词揭开时由外部渐变为叠在模糊封面上的薄玻璃，与歌词页成为同一画面。
    fn deck(
        &self,
        width: f32,
        height: f32,
        surface: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        static PLAYBACK_GLASS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let experiment = *PLAYBACK_GLASS.get_or_init(|| {
            cfg!(target_os = "macos")
                && std::env::var("SIMPLE_MUSIC_PLAYBACK_GLASS").as_deref() == Ok("1")
        });
        let controls = if experiment {
            ui::playback_palette(p)
        } else {
            p
        };
        let track = self.current_track();
        let loading = self.playback_state.loading();
        let expanded = self.queue_open;
        let inner = width - (DECK_INSET + DECK_PADDING) * 2.0;
        // 队列展开时封面收成一行：尺寸、位置和文字沿同一进度移动，不是两套布局切换。
        let large = inner.min((height * 0.34).max(120.0));
        let open = motion::panel_value("deck-cover", if expanded { 0.0 } else { 1.0 }, window, cx);
        let edge = motion::lerp(48.0, large, open);
        let radius = motion::lerp(8.0, 14.0, open);
        let white: Hsla = rgb(0xffffff).into();
        let lyrics_label = if self.lyrics_open {
            "收起歌词"
        } else {
            "展开歌词"
        };
        let cover_key = ("deck-cover", 0);
        let hovered = self.home_hover == Some(cover_key);
        let cover = Button::new("cover-lyrics")
            .custom(ButtonCustomVariant::new(cx))
            .group("card")
            .relative()
            .p_0()
            .size(px(edge))
            .flex_shrink_0()
            .rounded(px(radius))
            .when(open > 0.5, |cover| {
                cover.shadow(vec![
                    BoxShadow::new(px(0.0), px(10.0), p.shadow)
                        .blur_radius(px(26.0))
                        .spread_radius(px(-10.0)),
                ])
            })
            .on_hover(self.hover_listener(cover_key, cx))
            // 按最大尺寸取图，收放途中不重新解码。
            .child(div().size_full().child(self.cover_fill(
                track.and_then(|track| track.cover_url.as_deref()),
                ArtworkSize::for_edge(large),
                track.map_or(0x8e8e93, |track| track.color),
                edge * 0.38,
                radius,
                cx,
            )))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius))
                    .border_1()
                    .border_color(p.separator),
            )
            .when(track.is_some(), |cover| {
                cover.child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .rounded(px(radius))
                        .items_center()
                        .justify_center()
                        .gap(px(4.0))
                        .bg(p.scrim)
                        .child(ui::glyph("icons/mic-vocal.svg", 18.0).text_color(white))
                        .when(!expanded, |hint| {
                            hint.child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(white)
                                    .child(lyrics_label),
                            )
                        })
                        .hover_motion("deck-cover-hint", hovered, |hint, hover| {
                            hint.opacity(hover)
                        }),
                )
            })
            // 封面已有悬停提示，同一按钮不再叠加 tooltip。
            .accessibility_label(lyrics_label)
            .disabled(track.is_none() && !self.lyrics_open)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx)));
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(motion::lerp(13.0, 16.0, open)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if track.is_some() { p.text } else { p.secondary })
                    .truncate()
                    .child(
                        track
                            .map_or("未在播放", |track| track.title.as_str())
                            .to_string(),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .truncate()
                    .child(if loading {
                        "正在打开音频…".to_string()
                    } else {
                        track.map_or_else(
                            || "选择一首歌开始".to_string(),
                            |track| format!("{} · {}", track.artist, track.source_label()),
                        )
                    }),
            );
        let actions = h_flex().flex_shrink_0().when(track.is_some(), |row| {
            row.child(self.heart_button(cx)).child(
                div()
                    .id("collect-control")
                    .relative()
                    .child(self.collect_button(cx))
                    .when(self.collect_open(), |control| {
                        control.child(
                            deferred(
                                div()
                                    .absolute()
                                    .left(px(-8.0))
                                    .top(px(34.0))
                                    .child(self.collect_menu(cx)),
                            )
                            .with_priority(2),
                        )
                    }),
            )
        });
        const TITLE_ROW: f32 = 40.0;
        const TITLE_GAP: f32 = 14.0;
        let now_playing = div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .h(px(motion::lerp(48.0, large + TITLE_GAP + TITLE_ROW, open)))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px((inner - edge) / 2.0 * open))
                    .child(cover),
            )
            .child(
                h_flex()
                    .absolute()
                    .right_0()
                    .left(px(motion::lerp(58.0, 0.0, open)))
                    .top(px(motion::lerp(4.0, large + TITLE_GAP, open)))
                    .h(px(TITLE_ROW))
                    .gap(px(6.0))
                    .child(title)
                    .child(actions),
            );
        let volume = self.playback_state.volume;
        let volume_icon = if volume <= 0.0 {
            "icons/volume-x.svg"
        } else if volume < 0.5 {
            "icons/volume-1.svg"
        } else {
            "icons/volume-2.svg"
        };
        let volume_key = ("volume-zone", 0);
        let volume_hovered = self.home_hover == Some(volume_key);
        let utility = h_flex()
            .w_full()
            .gap(px(4.0))
            .child(
                h_flex()
                    .id("volume-zone")
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .on_hover(self.hover_listener(volume_key, cx))
                    .on_scroll(cx.listener(Self::wheel_volume))
                    .child(
                        ui::swap_icon_button(
                            "mute",
                            volume_icon,
                            16.0,
                            30.0,
                            false,
                            None,
                            motion::Swap::Fade(ElementId::Name(volume_icon.into())),
                            cx,
                        )
                        .accessibility_label(if volume > 0.0 {
                            "静音"
                        } else {
                            "恢复音量"
                        })
                        .tooltip(format!("音量 {}%", (volume * 100.0).round() as u32))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result = this.playback.update(cx, |core, cx| core.toggle_mute(cx));
                            this.acknowledge(result, window, cx);
                        })),
                    )
                    .child(div().flex_1().min_w_0().child(ui::slider(
                        &self.volume,
                        false,
                        false,
                        "音量",
                        "volume",
                        &controls,
                        cx,
                    )))
                    // 悬停音量区时淡入百分比，滚轮或拖动时直接读数；固定列宽，数字变化不挤动滑块。
                    .child(
                        div()
                            .w(px(30.0))
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_right()
                            .text_color(p.secondary)
                            .child(format!("{}%", (volume * 100.0).round() as u32))
                            .hover_motion("volume-readout", volume_hovered, |readout, hover| {
                                readout.opacity(hover)
                            }),
                    ),
            )
            .child(div().w(px(4.0)))
            .child(self.more_control(30.0, window, cx));
        let count = self.playback_state.queue.len();
        let queue_header = if expanded && self.queue_clear_confirm {
            // 破坏性动作写明范围；点外部、Esc 或收起队列都算取消。
            let queue = self.playback_state.queue.clone();
            let session = self.playback_state.session;
            h_flex()
                .id("clear-queue-prompt")
                .w_full()
                .h(px(28.0))
                .gap(px(6.0))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.queue_clear_confirm = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .text_color(p.text)
                        .truncate()
                        .child(format!("清空 {count} 首并停止？")),
                )
                .child(
                    ui::push_button("clear-queue-cancel", "取消", false, cx)
                        .h(px(26.0))
                        .px(px(10.0))
                        .text_size(px(12.0))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.queue_clear_confirm = false;
                            cx.notify();
                        })),
                )
                .child(
                    Control::new("clear-queue-confirm", cx)
                        .surface(
                            ui::on_filled(rgb(0xffffff).into(), 0.14),
                            ui::on_filled(rgb(0xffffff).into(), 0.28),
                        )
                        .foreground(rgb(0xffffff).into())
                        .bg(p.error)
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .label("清空")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.queue_clear_confirm = false;
                            this.edit_queue(
                                QueueAction::Clear,
                                0,
                                queue.clone(),
                                session,
                                window,
                                cx,
                            )
                        })),
                )
        } else {
            h_flex()
                .id("queue-header")
                .w_full()
                .gap(px(2.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(if expanded {
                                    "播放队列"
                                } else {
                                    "接下来播放"
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.secondary)
                                .child(format!("{count} 首")),
                        ),
                )
                .when(expanded, |row| {
                    row.child(
                        ui::icon_button(
                            "queue-locate",
                            "icons/locate-fixed.svg",
                            14.0,
                            28.0,
                            false,
                            cx,
                        )
                        .accessibility_label("定位到当前播放")
                        .tooltip(shortcuts::hint("定位到当前播放", "L"))
                        .disabled(self.playback_state.current.is_none())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.locate_current(window, cx)),
                        ),
                    )
                    .child(
                        ui::icon_button("clear-queue", "icons/list-x.svg", 15.0, 28.0, false, cx)
                            .accessibility_label("清空队列并停止")
                            .tooltip("清空队列并停止…")
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.queue_clear_confirm = true;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            })),
                    )
                })
                .child(
                    ui::swap_icon_button(
                        "toggle-queue",
                        if expanded {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/list-music.svg"
                        },
                        15.0,
                        28.0,
                        expanded,
                        None,
                        motion::Swap::Fade(ElementId::NamedInteger(
                            "queue-toggle-glyph".into(),
                            expanded as u64,
                        )),
                        cx,
                    )
                    .accessibility_label(format!(
                        "{}播放队列，{count} 首",
                        if expanded { "收起" } else { "展开" }
                    ))
                    .tooltip(if expanded {
                        "收起队列"
                    } else {
                        "展开队列与排序"
                    })
                    .toggled(expanded)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_queue(cx))),
                )
        };
        let card = v_flex()
            .id("deck")
            .test_support()
            .size_full()
            .rounded(px(DECK_RADIUS))
            .bg(surface)
            .border_1()
            .border_color(p.glass_edge)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(8.0), p.shadow.opacity(0.6))
                    .blur_radius(px(28.0))
                    .spread_radius(px(-12.0)),
            ])
            // 顶部留给系统交通灯与窗口拖动。
            .pt(px(TOOLBAR_HEIGHT - DECK_INSET))
            .px(px(DECK_PADDING))
            .pb(px(12.0))
            .gap(px(12.0))
            .child(now_playing)
            .child(
                v_flex()
                    .relative()
                    .w_full()
                    .flex_shrink_0()
                    .gap(px(12.0))
                    .when(experiment, |group| {
                        group.child(ui::playback_glass(&controls))
                    })
                    .child(self.progress_line(&controls, cx))
                    .child(self.transport_controls(window, cx))
                    .child(utility),
            )
            .child(div().h(px(1.0)).w_full().flex_shrink_0().bg(p.separator))
            .child(queue_header.fade_in(ElementId::Name(
                format!("queue-header-{expanded}-{}", self.queue_clear_confirm).into(),
            )))
            .child(
                v_flex()
                    .id("queue-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(!expanded, |body| {
                        body.on_scroll(cx.listener(Self::wheel_queue))
                    })
                    .child(if expanded {
                        self.queue_panel(cx)
                    } else {
                        self.up_next(cx)
                    })
                    .panel_in(ElementId::Name(format!("queue-body-{expanded}").into())),
            );
        div()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .p(px(DECK_INSET))
            .child(card)
            .into_any_element()
    }

    pub(crate) fn shell(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let deck = deck_width(width);
        let main_width = width - deck;
        let home = self.page == Page::Explore
            && self.home
            && !self.account_open
            && self.selected_source().is_some();
        let gutter = content_gutter(main_width);
        let lyrics_reveal = motion::lyrics_reveal_progress(self.lyrics_open, window, cx);
        let closing_lyrics = !self.lyrics_open && lyrics_reveal > 0.0;
        if !self.lyrics_open && !closing_lyrics {
            self.lyrics_settings_open = false;
        }
        let revealing_lyrics = self.lyrics_open && lyrics_reveal < 1.0;
        if self.lyrics_open || closing_lyrics {
            self.drive_lyrics_follow(window, cx);
        }
        let notice = self.bar_notice(window, cx).map(|notice| {
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(20.0))
                .justify_center()
                .child(notice)
        });
        // 内容不再自带底色：整窗共用一张内容画布，听歌台浮在其上；歌词背景由窗口层铺满。
        let main = v_flex()
            .id("main")
            .test_support()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative();
        let main = main.when(!self.lyrics_open || revealing_lyrics, |main| {
            let page_key = format!(
                "page-{:?}-{}-{}",
                self.page as u8, self.filter as u8, home as u8
            );
            let content = if self.page == Page::Search && !self.account_open {
                self.search_view(gutter, main_width, cx)
            } else if home {
                self.home_view(main_width, cx)
            } else {
                self.list_view(gutter, main_width, height, window, cx)
            };
            main.child(
                motion::behind_lyrics(v_flex().size_full().min_h_0(), lyrics_reveal)
                    .child(self.toolbar(main_width, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .w_full()
                                    .when(!home, |content| content.pb(px(16.0)))
                                    .child(content),
                            )
                            .page_in(ElementId::Name(page_key.into())),
                    ),
            )
        });
        let main = main
            // 展开时挡住后方页面，收回时挡住正在退出的歌词控件。
            .when(revealing_lyrics, |main| {
                main.child(div().absolute().inset_0().occlude())
            })
            .when(self.lyrics_open || closing_lyrics, |main| {
                main.child(motion::reveal_lyrics(
                    self.lyrics_view(gutter, deck, width, window, cx),
                    px(main_width),
                    lyrics_reveal,
                    &p,
                ))
            })
            .when(closing_lyrics, |main| {
                main.child(div().absolute().inset_0().occlude())
            });
        // 歌词揭开时听歌台底色渐变为薄玻璃，过半后换用歌词页的深色语义色。
        let immersed = ui::lyrics_deck_palette(p);
        let deck_surface = motion::lerp_color(p.deck, immersed.deck, lyrics_reveal);
        let deck_palette = (lyrics_reveal > 0.5).then_some(immersed);
        let root = h_flex()
            .size_full()
            .relative()
            .text_color(p.text)
            .font_family(".AppleSystemUIFont")
            .when(revealing_lyrics || closing_lyrics, |root| {
                root.key_context(shortcuts::LYRICS_REVEAL_CONTEXT)
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.open_search_page(window, cx);
            }))
            .bg(p.content)
            // 歌词背景铺满整窗，听歌台叠在其上，左右成为同一幅画面。
            .when(lyrics_reveal > 0.0, |root| {
                root.child(motion::lyrics_scene(
                    self.lyrics_backdrop(cx),
                    lyrics_reveal,
                ))
            })
            .child(ui::with_palette(deck_palette, || {
                self.deck(deck, height, deck_surface, window, cx)
            }))
            .child(main)
            .children(notice)
            .children(self.menu_scrim(cx));
        self.with_shortcuts(root, cx).into_any_element()
    }

    fn playback_position(&self, cx: &App) -> Duration {
        if self.playback_state.loading() {
            return Duration::ZERO;
        }
        if self.dragging && self.drag_session == Some(self.playback_state.session) {
            return self
                .playback_state
                .snapshot
                .duration
                .and_then(|duration| {
                    position_at_percent(duration, self.progress.read(cx).value().end())
                })
                .unwrap_or(self.playback_state.snapshot.position);
        }
        self.playback_state.snapshot.position
    }

    // 左右对称，主播放按钮对齐进度条中线。
    fn transport_controls(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let loading = self.playback_state.loading();
        let playing = self.playback_state.snapshot.playing && !loading;
        let mode = self.playback_state.mode;
        // 默认顺序/列表循环弱化，随机与单曲循环以强调色表示开启。
        let (mode_icon, lit) = match mode {
            playback::PlaybackMode::Sequential => ("icons/list-end.svg", false),
            playback::PlaybackMode::RepeatAll => ("icons/repeat.svg", false),
            playback::PlaybackMode::RepeatOne => ("icons/repeat-1.svg", true),
            playback::PlaybackMode::Shuffle => ("icons/shuffle.svg", true),
        };
        let play_label = if loading {
            "加载中"
        } else if self.playback_state.snapshot.load_failed {
            "重试播放"
        } else if playing {
            "暂停"
        } else {
            "播放"
        };
        let (play_edge, skip, skip_hit, hit) = (44.0, 22.0, 38.0, 32.0);
        let round_skip = |id: &'static str, glyph: &'static str, cx: &App| {
            ui::tinted_icon_button(id, glyph, skip, skip_hit, Some(p.text), cx).rounded_full()
        };
        h_flex()
            .gap(px(6.0))
            .items_center()
            .justify_center()
            .child(
                ui::swap_icon_button(
                    "playback-mode",
                    mode_icon,
                    15.0,
                    hit,
                    lit,
                    None,
                    motion::Swap::Fade(ElementId::Name(format!("mode-{mode_icon}").into())),
                    cx,
                )
                .accessibility_label(format!("播放模式：{}", mode.label()))
                .tooltip(format!("{} · 点击切换播放模式", mode.label()))
                .on_click(cx.listener(|this, _, _, cx| {
                    let mode = this.playback_state.mode.next();
                    this.playback.update(cx, |core, cx| core.set_mode(mode, cx));
                })),
            )
            .child(
                round_skip("previous", "glyphs/backward.svg", cx)
                    .accessibility_label("上一首")
                    .tooltip(shortcuts::hint("上一首", "←"))
                    .on_click(cx.listener(|this, _, window, cx| this.skip(false, window, cx))),
            )
            .child(motion::play_button(
                "play-pause-face",
                motion::PlayFace {
                    edge: play_edge,
                    disc: p.text,
                    glyph: p.content,
                    playing,
                    loading,
                },
                // 圆盘和图形由 motion 绘制，这里只留透明按钮负责点击、键盘和无障碍。
                Control::new("play-pause", cx)
                    .surface(gpui_kit::transparent_black(), gpui_kit::transparent_black())
                    .p_0()
                    .size_full()
                    .rounded_full()
                    .loading(loading)
                    .accessibility_label(play_label)
                    .tooltip(if loading {
                        "正在打开音频…".to_string()
                    } else {
                        format!("{play_label} · 空格")
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
                window,
                cx,
            ))
            .child(
                round_skip("next", "glyphs/forward.svg", cx)
                    .accessibility_label("下一首")
                    .tooltip(shortcuts::hint("下一首", "→"))
                    .on_click(cx.listener(|this, _, window, cx| this.skip(true, window, cx))),
            )
            .child(
                ui::icon_button(
                    "toggle-lyrics",
                    "icons/mic-vocal.svg",
                    16.0,
                    hit,
                    self.lyrics_open,
                    cx,
                )
                .accessibility_label(if self.lyrics_open {
                    "收起歌词"
                } else {
                    "展开歌词"
                })
                .tooltip("歌词")
                .toggled(self.lyrics_open)
                .disabled(self.current_track().is_none() && !self.lyrics_open)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx))),
            )
            .into_any_element()
    }

    // 时间弱化，悬停进度条时提亮；拖动中当前时间高亮，提示松手跳到这里。未知时长禁用 seek。
    fn progress_line(&self, p: &ui::Palette, cx: &mut Context<Self>) -> AnyElement {
        let p = *p;
        let loading = self.playback_state.loading();
        let scrubbing = self.dragging && self.drag_session == Some(self.playback_state.session);
        let hover_key = ("progress-time", 0);
        let hovered = self.home_hover == Some(hover_key);
        let time = |id: &'static str, text: String, lit: bool| {
            div()
                .w(px(40.0))
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_center()
                .child(text)
                .hover_motion(id, hovered || lit, move |time, amount| {
                    time.text_color(motion::lerp_color(p.secondary, p.text, amount))
                })
        };
        h_flex()
            .id("progress-line")
            .on_hover(self.hover_listener(hover_key, cx))
            .w_full()
            .gap(px(8.0))
            .child(time(
                "elapsed-time-hover",
                clock(self.playback_position(cx)),
                scrubbing,
            ))
            .child(div().flex_1().min_w_0().child(ui::slider(
                &self.progress,
                loading || self.playback_state.snapshot.duration.is_none(),
                scrubbing,
                "播放进度",
                "progress",
                &p,
                cx,
            )))
            .child(time(
                "duration-time-hover",
                if loading {
                    "—".into()
                } else {
                    self.playback_state
                        .snapshot
                        .duration
                        .map(clock)
                        .unwrap_or_else(|| "—".into())
                },
                false,
            ))
            .into_any_element()
    }

    // 滚轮每格 5%，触控板按像素细调。
    fn wheel_volume(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step = match event.delta {
            ScrollDelta::Lines(lines) => lines.y.signum() * 0.05,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 400.0,
        };
        if step == 0.0 {
            return;
        }
        cx.stop_propagation();
        self.set_volume(self.playback_state.volume + step, window, cx);
    }

    /// “更多”菜单；点外部或 Esc 关闭。
    fn player_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        ui::popover(
            v_flex()
                .id("player-menu")
                .occlude()
                .w(px(180.0))
                .p(px(6.0))
                .gap(px(4.0)),
            &p,
        )
        .child(
            Control::new("stop-playback", cx)
                .w_full()
                .h(px(30.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.0))
                        .text_size(px(13.0))
                        .child(Icon::new(IconName::Square).size(px(12.0)))
                        .child("停止播放"),
                )
                .accessibility_label("停止播放")
                .tooltip("停止播放或取消加载，保留队列")
                .disabled(self.playback_state.current.is_none())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.more_open = false;
                    this.stop(window, cx);
                })),
        )
        .into_any_element()
    }

    /// 歌词占满右栏，顶部只保留歌词设置和收起按钮。背景与窗口层同一张模糊封面，
    /// 按整窗尺寸左移 `offset` 对齐，揭开过程中与听歌台下方的背景无缝相接。
    fn lyrics_view(
        &self,
        gutter: f32,
        offset: f32,
        window_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let searchable = self
            .current_track()
            .is_some_and(|track| !matches!(track.input, AudioInput::Bundled(_)));
        let button = |id: &'static str, icon: &'static str, size: f32, on: bool, cx: &App| {
            ui::immersive_icon_button(id, icon, size, 34.0, on, cx)
        };
        v_flex()
            .id("lyrics-view")
            .test_support()
            .relative()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-offset))
                    .w(px(window_width))
                    .child(self.lyrics_backdrop(cx)),
            )
            .child(
                v_flex()
                    .relative()
                    .size_full()
                    .min_h_0()
                    .px(px(gutter))
                    .pt(px(12.0))
                    .pb(px(20.0))
                    .items_center()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(880.0))
                            .flex_1()
                            .min_h_0()
                            .gap(px(12.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_shrink_0()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(
                                                ui::lyrics_palette(ui::palette(cx)).secondary,
                                            )
                                            .child(self.lyrics.origin.as_ref().map_or_else(
                                                String::new,
                                                |origin| {
                                                    format!(
                                                        "{} · {}歌词",
                                                        origin.source.label(),
                                                        self.lyrics.format_label()
                                                    )
                                                },
                                            )),
                                    )
                                    .child(
                                        button(
                                            "lyrics-versions",
                                            "icons/list-music.svg",
                                            16.0,
                                            self.lyrics_picker.open,
                                            cx,
                                        )
                                        .accessibility_label("歌词版本")
                                        .tooltip("选择歌词：预览逐字或逐行版本，再确认使用")
                                        .toggled(self.lyrics_picker.open)
                                        .disabled(!searchable)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.toggle_lyric_picker(window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "lyrics-settings",
                                            "icons/settings-2.svg",
                                            16.0,
                                            self.lyrics_settings_open,
                                            cx,
                                        )
                                        .accessibility_label("歌词设置")
                                        .tooltip("歌词设置：偏移、翻译与音译")
                                        .toggled(self.lyrics_settings_open)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.lyrics_settings_open =
                                                    !this.lyrics_settings_open;
                                                // 设置与歌词版本两个浮层互斥。
                                                this.lyrics_picker.open = false;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "hide-lyrics",
                                            "icons/chevron-down.svg",
                                            18.0,
                                            false,
                                            cx,
                                        )
                                        .accessibility_label("收起歌词")
                                        .tooltip("收起歌词 · Esc")
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.toggle_lyrics(window, cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(self.lyrics_panel(window, cx)),
                    ),
            )
            .into_any_element()
    }

    /// 歌词背景：曲目色压暗作底，封面模糊图换歌时淡入，再叠上下加深的遮罩保证白字可读。
    /// 减少透明度时只保留实色底，不加载模糊图。
    fn lyrics_backdrop(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = self.current_track();
        let tint = Hsla::from(rgb(track.map_or(0x3a3a3c, |track| track.color)));
        let base = Hsla {
            s: tint.s.min(0.45),
            l: 0.16,
            a: 1.0,
            ..tint
        };
        let url = track.and_then(|track| track.cover_url.clone());
        let image = url.as_deref().filter(|_| !p.solid).and_then(|url| {
            self.artwork
                .update(cx, |cache, cx| cache.get(url, ArtworkSize::Backdrop, cx))
        });
        let black: Hsla = rgb(0x000000).into();
        let (top, bottom) = if p.contrast {
            (0.50, 0.66)
        } else {
            (0.30, 0.48)
        };
        div()
            .absolute()
            .inset_0()
            .bg(base)
            .when_some(image, |layer, image| {
                layer.child(
                    div()
                        .absolute()
                        .inset(px(-48.0))
                        .child(img(image).size_full().object_fit(ObjectFit::Cover))
                        .panel_in(ElementId::Name(
                            format!("lyrics-backdrop-{}", url.unwrap_or_default()).into(),
                        )),
                )
            })
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.0,
                linear_color_stop(black.opacity(top), 0.0),
                linear_color_stop(black.opacity(bottom), 1.0),
            )))
            .into_any_element()
    }
}
