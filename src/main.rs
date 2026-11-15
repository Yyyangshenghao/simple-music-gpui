mod artwork;
mod artwork_disk;
mod audio;
mod control;
mod domain;
mod favorites;
mod interface;
mod io_pool;
mod library;
mod library_state;
mod lyrics;
mod motion;
mod perf;
mod persistence;
mod playback;
mod providers;
mod search_page;
mod shortcuts;
mod storage;
#[cfg(target_os = "macos")]
mod system_media;
// 目前只有 macOS 的系统集成在用推送判定和分立的播放/暂停指令。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod transport;
mod ui;

use control::Control;
use domain::position_at_percent;
use gpui_kit::component::{
    Disableable, Icon, IconName,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    input::{Input, InputContentType, InputEvent, InputState},
    slider::{SliderEvent, SliderState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use library::{AudioInput, OnlineSource, Track, format_time, import_files};
use library_state::LibraryState;
use lyrics::Lyrics;
use motion::MotionExt;
use playback::{AppServices, PlaybackCore, PlaybackState};
use providers::{
    DiscoveryContent, DiscoveryPlaylist, PlaylistPage, Providers, QrLogin, QrStatus,
    UserPlaylistPage,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

actions!(simple_music, [Quit, TogglePerfMonitor, FocusSearch]);

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    /// 当前平台账号创建的歌单。
    Playlists,
    /// 当前平台账号收藏的歌单与专辑。
    Collected,
    /// 本机最近播放记录。
    Recent,
    Local,
    Netease,
    Qq,
    /// 搜索页；结果按平台分别保存在 `search_page`。
    Search,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Explore,
    Library,
    Search,
}

enum QrAttempt {
    Netease(QrLogin),
    Qishui(providers::qishui::QishuiQr),
}

impl QrAttempt {
    fn url(&self) -> &str {
        match self {
            Self::Netease(login) => &login.url,
            Self::Qishui(login) => &login.url,
        }
    }

    fn cancel(&self, providers: &Providers) -> bool {
        match self {
            Self::Netease(login) => providers.netease_qr_cancel(login),
            Self::Qishui(login) => {
                providers.qishui.cancel(login);
                false
            }
        }
    }

    fn poll(&self, providers: &Providers) -> Result<QrStatus, String> {
        match self {
            Self::Netease(login) => providers.netease_qr_poll(login),
            Self::Qishui(login) => providers.qishui.poll(login),
        }
    }
}

// 扫码视图状态；凭据只在核验后提交到应用级 Providers。
struct QrPanel {
    width: usize,
    modules: Arc<Vec<bool>>,
    status: String,
    active: bool,
    qishui: bool,
    login: Option<(Providers, Arc<QrAttempt>)>,
}

impl QrPanel {
    // 取消扫码授权；返回 true 表示取消前已提交登录。
    fn cancel(&mut self) -> bool {
        self.login
            .take()
            .is_some_and(|(providers, login)| login.cancel(&providers))
    }
}

// 面板被替换、隐藏或窗口释放时，在途的轮询不能再提交授权。
impl Drop for QrPanel {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// 打开歌单或专辑时从卡片带入的摘要：详情返回前先撑起页头，不出现整页“正在打开”。
/// 只属于视图；新的打开、读取推荐与切换分类都会清除，迟到的旧回执另由请求序号丢弃。
struct CollectionPreview {
    kind: &'static str,
    title: String,
    creator: String,
    cover_url: Option<String>,
    count: Option<usize>,
}

/// 曲目行的“更多”与右键菜单：行在当前列表中的下标、打开时的曲目与指针位置。
/// 执行前核对下标处仍是同一首歌，列表换了就只关闭菜单。
struct TrackMenu {
    index: usize,
    track: Track,
    position: gpui_kit::Point<Pixels>,
}

#[derive(Clone, Copy, PartialEq)]
enum TrackMenuAction {
    PlayNext,
    Enqueue,
    Like,
    Reveal,
    Remove,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum TrackSort {
    #[default]
    Added,
    Title,
    Artist,
}

impl TrackSort {
    fn label(self) -> &'static str {
        match self {
            Self::Added => "添加顺序",
            Self::Title => "按歌名",
            Self::Artist => "按歌手",
        }
    }
}

struct TrackRowText {
    title: SharedString,
    subtitle: SharedString,
    duration: SharedString,
}

impl TrackRowText {
    fn new(track: &Track, show_source: bool) -> Self {
        Self {
            title: (&track.title).into(),
            subtitle: if show_source {
                format!("{} · {}", track.artist, track.source_label()).into()
            } else {
                (&track.artist).into()
            },
            duration: track
                .duration
                .map_or_else(|| "—".into(), |duration| format_time(duration).into()),
        }
    }
}

#[derive(Default)]
struct TrackList {
    // 按可见顺序保存原曲目索引，同一首歌在歌单里可以出现多次。
    indices: Vec<usize>,
    labels: Vec<(SharedString, TrackRowText)>,
    current_row: Option<usize>,
}

impl TrackList {
    fn push(&mut self, index: usize, track: &Track, show_source: bool) {
        self.indices.push(index);
        self.labels.push((
            self.indices.len().to_string().into(),
            TrackRowText::new(track, show_source),
        ));
    }
}

#[derive(Clone)]
struct QueueDrag {
    queue: Arc<Vec<Track>>,
    session: u64,
    index: usize,
}

impl Render for QueueDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 拖动预览跟随指针，用浮层表面标明正在移动的队列项；手柄图形与行内一致，提示“正在搬动”。
        let p = ui::palette(cx);
        let track = self.queue.get(self.index);
        ui::popover(
            h_flex()
                .w(px(240.0))
                .pl(px(8.0))
                .pr(px(12.0))
                .py(px(7.0))
                .gap(px(8.0)),
            &p,
        )
        .child(ui::glyph("icons/grip-vertical.svg", 14.0).text_color(p.accent))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .truncate()
                        .child(
                            track
                                .map_or("队列曲目", |track| track.title.as_str())
                                .to_string(),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.secondary)
                        .truncate()
                        .child(format!(
                            "第 {} 首 · {}",
                            self.index + 1,
                            track.map_or("", |track| track.artist.as_str())
                        )),
                ),
        )
    }
}

#[derive(Clone, Copy)]
enum QueueAction {
    Play,
    Remove,
    MoveUp,
    MoveDown,
    Clear,
}

/// 当前句在歌词视口中的位置（自顶部起的比例），略偏上便于预读下一句。
const LYRICS_ANCHOR: f32 = 0.42;

/// 歌词版本面板。收起后保留本曲的搜索结果，再次打开不重复请求；换歌时清空。
#[derive(Default)]
struct LyricPicker {
    open: bool,
    /// 按 `LyricSource::SEARCHABLE` 顺序的各来源结果；空表示本曲尚未搜索。
    sources: Vec<(lyrics::LyricSource, SourceResult)>,
    /// 只看某个来源；`None` 为全部。
    filter: Option<lyrics::LyricSource>,
    /// 最近一次换用失败的版本与原因；当前歌词保持不变。
    failure: Option<(LyricPick, String)>,
    /// 只缓存实际取到过的格式；搜索结果不能证明是否有逐字时间。
    formats: Vec<(lyrics::Candidate, &'static str)>,
    preview: Option<LyricPreview>,
    preview_serial: u64,
    preview_task: Option<Task<()>>,
}

struct LyricPreview {
    candidate: lyrics::Candidate,
    /// None 表示正在读取；预览成功前不改变正在使用的歌词。
    result: Option<Result<Lyrics, String>>,
}

enum SourceResult {
    Loading,
    Ready(Vec<lyrics::Candidate>),
    Failed(String),
}

/// 歌词版本面板里的一项选择：自动取词，或某个来源的具体版本。
#[derive(Clone)]
enum LyricPick {
    Auto,
    Version(lyrics::Candidate),
}

impl LyricPick {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Auto, Self::Auto) => true,
            (Self::Version(a), Self::Version(b)) => a.same(b),
            _ => false,
        }
    }
}

struct MusicDemo {
    page: Page,
    home: bool,
    navigation_back: Vec<(Page, Filter)>,
    navigation_forward: Vec<(Page, Filter)>,
    more_open: bool,
    lyrics_settings_open: bool,
    home_cancel: Option<Arc<AtomicBool>>,
    artwork: Entity<artwork::ArtworkCache>,
    favorites: favorites::Favorites,
    home_feed: interface::HomeFeed,
    /// 卡片、曲目行或侧栏项的当前悬停项，仅驱动悬停淡变。
    home_hover: Option<(&'static str, usize)>,
    library: Entity<LibraryState>,
    tracks: Arc<Vec<Track>>,
    /// 最近播放的窗口侧投影，来自应用级曲库。
    recent: Arc<Vec<Track>>,
    playback: Entity<PlaybackCore>,
    playback_state: PlaybackState,
    queue_rows: Vec<TrackRowText>,
    playback_needs_sync: bool,
    persistence: Option<Entity<persistence::Persistence>>,
    online_results: Vec<Track>,
    playlist: Option<PlaylistPage>,
    playlist_input: Entity<InputState>,
    /// 资料库歌单与专辑的就地筛选；只影响显示，不发请求。
    library_filter: Entity<InputState>,
    playlist_loading: bool,
    user_playlists: Option<UserPlaylistPage>,
    user_playlists_open: bool,
    user_playlists_loading: bool,
    discovery_loading: bool,
    discovery_items: Option<Vec<DiscoveryPlaylist>>,
    discovery_title: Option<String>,
    providers: Providers,
    cookie_inputs: [Entity<InputState>; 2],
    account_open: bool,
    qr: Option<QrPanel>,
    qr_sequence: u64,
    qr_task: Option<Task<()>>,
    search_sequence: u64,
    /// 搜索页的关键词、各平台结果与热搜；只在本次运行内保留。
    search_page: search_page::SearchPage,
    lyrics: Lyrics,
    lyrics_open: bool,
    lyrics_translation: bool,
    lyrics_romanization: bool,
    lyrics_loading: bool,
    lyrics_loaded: bool,
    lyrics_error: Option<String>,
    /// 歌词请求代次：换歌、收起或重新取词时递增，网络线程据此放弃过期的自动匹配。
    lyrics_sequence: Arc<AtomicU64>,
    /// 用户在候选列表里选定的版本；换歌后清空，不写入存档。
    lyrics_choice: Option<lyrics::Candidate>,
    lyrics_picker: LyricPicker,
    /// 正在换用的版本：载入期间继续显示当前歌词，成功后才替换。
    lyrics_pending: Option<LyricPick>,
    lyrics_search_sequence: Arc<AtomicU64>,
    lyrics_current: Option<usize>,
    lyrics_offset_ms: i32,
    lyrics_scroll: UniformListScrollHandle,
    /// 用户手动滚动歌词后暂停自动跟随，直到点“回到当前句”、点击某句或换歌。
    lyrics_browsing: bool,
    /// 自动跟随的滚动动画；`lyrics_frame` 为本帧时钟，供各行计算错峰滞后。
    lyrics_follow: motion::LyricFollow,
    lyrics_frame: Option<std::time::Instant>,
    /// 逐字填色：回执间外推的播放位置、本帧换算偏移后的歌词时钟、按需的低频重绘。
    lyrics_karaoke: motion::KaraokeClock,
    lyrics_clock: Option<Duration>,
    lyrics_tick: Option<Task<()>>,
    queue_open: bool,
    queue_scroll: UniformListScrollHandle,
    /// 曲目列表共用的滚动句柄，用于定位到当前播放。
    tracks_scroll: UniformListScrollHandle,
    track_list: TrackList,
    /// 当前列表内容的标识；变化时列表回到顶部。
    list_identity: u64,
    /// 同一时间只展示一个浏览列表或滚动页，歌词切换期间保留句柄。
    playlists_scroll: UniformListScrollHandle,
    browse_scroll: ScrollHandle,
    browse_identity: u64,
    /// “清空并停止”已点第一下，等待确认。
    queue_clear_confirm: bool,
    filter: Filter,
    track_sort: TrackSort,
    /// 我的库排序下拉是否展开。
    library_sort_open: bool,
    collection_preview: Option<CollectionPreview>,
    track_menu: Option<TrackMenu>,
    /// 本地音乐的“添加”菜单。
    library_add_open: bool,
    /// 最近播放的清空确认；点外部、Esc 或切换分类都算取消。
    recent_clear_confirm: bool,
    /// 我的库歌单/收藏所读的平台：最近一次在探索页或平台 dock 选中的平台。
    library_source: OnlineSource,
    /// 我的库歌单架；按平台与账号 epoch 缓存，切换账号后重新读取。
    /// 主视图的根焦点；离开搜索页时焦点交还到这里。
    focus: FocusHandle,
    library_shelf: Option<interface::LibraryShelf>,
    library_albums: bool,
    album_shelf: Option<interface::AlbumShelf>,
    /// 一级导航“资料库”回到的分类：上次停留的歌单/收藏/最近/本地。
    library_section: Filter,
    library_shelf_cancel: Option<Arc<AtomicBool>>,
    search: Entity<InputState>,
    progress: Entity<SliderState>,
    volume: Entity<SliderState>,
    dragging: bool,
    drag_session: Option<u64>,
    importing: bool,
    import_cancel: Option<Arc<AtomicBool>>,
    message: Option<String>,
    /// 性能浮层；关闭时为 None，且不保留采样任务。
    perf: Option<Rc<RefCell<perf::Monitor>>>,
    perf_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for MusicDemo {
    fn drop(&mut self) {
        if let Some(cancel) = &self.import_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = &self.home_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = &self.library_shelf_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl MusicDemo {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索歌曲、歌手")
                .clean_on_escape()
        });
        let playlist_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("粘贴当前平台的完整歌单链接或数字 ID")
        });
        let library_filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("筛选")
                .clean_on_escape()
        });
        let cookie_inputs = [
            cx.new(|cx| {
                InputState::new(window, cx).placeholder("粘贴网易云 Cookie（包含 MUSIC_U）")
            }),
            cx.new(|cx| {
                InputState::new(window, cx).placeholder("粘贴 QQ Cookie（uin 与播放票据）")
            }),
        ];
        let services = AppServices::ensure(cx);
        let providers = services.providers;
        let playback = services.playback;
        let library = services.library;
        let tracks = library.read(cx).tracks().clone();
        let recent = library.read(cx).recent().clone();
        let playback_state = playback.read(cx).state().clone();
        let initial_progress = playback_state
            .snapshot
            .duration
            .filter(|duration| !duration.is_zero())
            .map_or(0.0, |duration| {
                (playback_state.snapshot.position.as_secs_f64() / duration.as_secs_f64() * 100.0)
                    .clamp(0.0, 100.0) as f32
            });
        let progress = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(0.1)
                .default_value(initial_progress)
        });
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(playback_state.volume * 100.0)
        });
        let artwork = cx.new(artwork::ArtworkCache::install);
        let mut subscriptions = vec![
            cx.observe_in(&artwork, window, |_, _, window, cx| {
                if window.is_visible() {
                    cx.notify();
                }
            }),
            cx.observe_in(&library, window, |this, _, window, cx| {
                this.refresh_library_tracks(cx);
                for track in this
                    .online_results
                    .iter_mut()
                    .chain(this.search_page.tracks_mut())
                {
                    track.liked = this
                        .tracks
                        .iter()
                        .any(|item| item.liked && item.same_song(track));
                }
                if window.is_visible() {
                    cx.notify();
                }
            }),
            cx.observe_in(&playback, window, |this, _, window, cx| {
                this.receive_playback(window, cx)
            }),
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    // 工具栏搜索框：获得焦点即进入搜索页，按 Enter 提交。
                    InputEvent::Change => cx.notify(),
                    InputEvent::Focus => this.open_search_page(window, cx),
                    InputEvent::PressEnter { .. } => this.submit_search(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &library_filter,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        // 结果变了，回到网格顶部。
                        this.playlists_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &playlist_input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.search_sequence += 1;
                        this.playlist_loading = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.load_playlist(false, window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &progress,
                window,
                |this, _, event: &SliderEvent, window, cx| match event {
                    SliderEvent::Change(_) => {
                        this.dragging = true;
                        this.drag_session.get_or_insert(this.playback_state.session);
                    }
                    SliderEvent::Release(value) => {
                        this.dragging = false;
                        let expected = this.drag_session.take();
                        if expected != Some(this.playback_state.session)
                            || this.playback_state.snapshot.session != this.playback_state.session
                        {
                            this.receive_playback(window, cx);
                            return;
                        }
                        if let Some(position) = this
                            .playback_state
                            .snapshot
                            .duration
                            .and_then(|duration| position_at_percent(duration, value.end()))
                        {
                            let expected = this.playback_state.session;
                            let result = this
                                .playback
                                .update(cx, |core, cx| core.seek(expected, position, cx));
                            this.acknowledge(result, window, cx);
                        }
                    }
                },
            ),
            cx.subscribe_in(
                &volume,
                window,
                |this, _, event: &SliderEvent, window, cx| {
                    if let SliderEvent::Change(value) = event {
                        let result = this
                            .playback
                            .update(cx, |core, cx| core.volume(value.end() / 100.0, cx));
                        this.acknowledge(result, window, cx);
                    }
                },
            ),
        ];
        if let Some(persistence) = &services.persistence {
            subscriptions.push(cx.observe_in(persistence, window, |_, _, _, cx| cx.notify()));
        }
        subscriptions.push(cx.observe_global_in::<perf::Switch>(window, Self::sync_perf));
        // 外观随系统深浅色切换；窗口激活时重读辅助偏好并更新失焦弱化。
        ui::sync_appearance(window, cx);
        subscriptions.push(
            cx.observe_window_appearance(window, |_, window, cx| ui::sync_appearance(window, cx)),
        );
        subscriptions.push(cx.observe_window_activation(window, |_, window, cx| {
            ui::sync_appearance(window, cx);
            cx.notify();
        }));
        let focus = cx.focus_handle();
        // 主视图持有根焦点：没有输入框聚焦时 ⌘F 等快捷键仍能派发到这里。
        window.focus(&focus, cx);
        let mut this = Self {
            focus,
            page: Page::Explore,
            home: true,
            navigation_back: Vec::new(),
            navigation_forward: Vec::new(),
            more_open: false,
            lyrics_settings_open: false,
            home_cancel: None,
            artwork,
            home_feed: interface::HomeFeed::default(),
            home_hover: None,
            library,
            tracks,
            recent,
            playback,
            playback_state,
            queue_rows: Vec::new(),
            playback_needs_sync: false,
            persistence: services.persistence,
            online_results: Vec::new(),
            playlist: None,
            playlist_input,
            library_filter,
            playlist_loading: false,
            user_playlists: None,
            user_playlists_open: false,
            user_playlists_loading: false,
            discovery_loading: false,
            discovery_items: None,
            discovery_title: None,
            providers,
            cookie_inputs,
            account_open: false,
            qr: None,
            qr_sequence: 0,
            qr_task: None,
            search_sequence: 0,
            search_page: search_page::SearchPage::new(OnlineSource::Netease),
            lyrics: Lyrics::default(),
            lyrics_open: false,
            lyrics_translation: true,
            lyrics_romanization: true,
            lyrics_loading: false,
            lyrics_loaded: false,
            lyrics_error: None,
            lyrics_sequence: Arc::default(),
            lyrics_choice: None,
            lyrics_picker: LyricPicker::default(),
            lyrics_pending: None,
            lyrics_search_sequence: Arc::default(),
            lyrics_current: None,
            lyrics_offset_ms: 0,
            lyrics_scroll: UniformListScrollHandle::new(),
            lyrics_browsing: false,
            lyrics_follow: motion::LyricFollow::default(),
            lyrics_frame: None,
            lyrics_karaoke: motion::KaraokeClock::default(),
            lyrics_clock: None,
            lyrics_tick: None,
            queue_open: false,
            queue_scroll: UniformListScrollHandle::new(),
            tracks_scroll: UniformListScrollHandle::new(),
            track_list: TrackList::default(),
            list_identity: 0,
            playlists_scroll: UniformListScrollHandle::new(),
            browse_scroll: ScrollHandle::new(),
            browse_identity: 0,
            queue_clear_confirm: false,
            filter: Filter::Netease,
            track_sort: TrackSort::default(),
            library_sort_open: false,
            collection_preview: None,
            track_menu: None,
            library_add_open: false,
            recent_clear_confirm: false,
            library_source: OnlineSource::Netease,
            library_shelf: None,
            library_albums: false,
            album_shelf: None,
            library_section: Filter::Playlists,
            library_shelf_cancel: None,
            search,
            progress,
            volume,
            dragging: false,
            drag_session: None,
            importing: false,
            import_cancel: None,
            message: None,
            favorites: favorites::Favorites::default(),
            perf: None,
            perf_task: None,
            _subscriptions: subscriptions,
        };
        this.sync_perf(window, cx);
        this
    }

    // 开关只在应用级 Switch；每个窗口按它创建或丢弃自己的监视器与采样任务。
    fn sync_perf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !perf::enabled(cx) {
            if self.perf.take().is_some() {
                self.perf_task = None;
                cx.notify();
            }
            return;
        }
        if self.perf.is_some() {
            return;
        }
        self.perf = Some(Rc::new(RefCell::new(perf::Monitor::new())));
        self.perf_task = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(perf::SAMPLE_INTERVAL).await;
                let updated = view.update_in(cx, |this, window, cx| {
                    // 隐藏窗口不采样也不重绘，避免监控本身让后台持续出帧。
                    if let Some(perf) = &this.perf
                        && window.is_visible()
                    {
                        perf.borrow_mut().sample();
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn acknowledge(
        &mut self,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.message = result.err();
        self.receive_playback(window, cx);
        cx.notify();
    }

    fn receive_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.playback.read(cx).state().clone();
        let changed_song = state.session != self.playback_state.session;
        let changed_queue = !Arc::ptr_eq(&state.queue, &self.playback_state.queue);
        // 恢复暂停的同一队列位置只会建立新的音频会话，不是换歌。
        let resuming_song = self.playback_state.restored
            && !state.restored
            && !changed_queue
            && state.current == self.playback_state.current;
        let changed_current = state.current != self.playback_state.current;
        if changed_queue {
            self.queue_rows = if self.queue_open {
                Self::queue_row_text(&state)
            } else {
                Vec::new()
            };
        }
        self.playback_state = state;
        if changed_song || changed_queue || changed_current {
            self.track_list.current_row = self.find_current_row(0);
        }
        if changed_song {
            self.reset_lyrics(resuming_song);
            self.close_collect();
        }
        if !window.is_visible() {
            self.playback_needs_sync = true;
            return;
        }
        self.playback_needs_sync = false;
        if !self.dragging
            || self
                .drag_session
                .is_some_and(|session| session != self.playback_state.session)
        {
            let value = if self.playback_state.loading() {
                0.0
            } else {
                self.playback_state
                    .snapshot
                    .duration
                    .filter(|duration| !duration.is_zero())
                    .map_or(0.0, |duration| {
                        (self.playback_state.snapshot.position.as_secs_f64()
                            / duration.as_secs_f64()
                            * 100.0)
                            .clamp(0.0, 100.0) as f32
                    })
            };
            self.progress
                .update(cx, |slider, cx| slider.set_value(value, window, cx));
        }
        let volume = self.playback_state.volume * 100.0;
        if (self.volume.read(cx).value().end() - volume).abs() > 0.1 {
            self.volume
                .update(cx, |slider, cx| slider.set_value(volume, window, cx));
        }
        self.request_lyrics(window, cx);
        self.sync_lyrics();
        cx.notify();
    }

    fn selected_source(&self) -> Option<OnlineSource> {
        match self.filter {
            Filter::Netease => Some(OnlineSource::Netease),
            Filter::Qq => Some(OnlineSource::Qq),
            _ => None,
        }
    }

    fn displayed_tracks(&self) -> &[Track] {
        if self.filter == Filter::Search {
            self.search_page.tracks()
        } else if self.selected_source().is_some() {
            &self.online_results
        } else if self.filter == Filter::Recent {
            &self.recent
        } else {
            &self.tracks
        }
    }

    fn refresh_library_tracks(&mut self, cx: &App) {
        // 曲库或最近播放重排后，菜单记录的下标不再可靠。
        self.track_menu = None;
        let library = self.library.read(cx);
        let changed = match self.filter {
            Filter::Local => !Arc::ptr_eq(&self.tracks, library.tracks()),
            Filter::Recent => !Arc::ptr_eq(&self.recent, library.recent()),
            _ => false,
        };
        self.tracks = library.tracks().clone();
        self.recent = library.recent().clone();
        if changed {
            self.rebuild_track_list();
        }
    }

    fn replace_online_results(&mut self, tracks: Vec<Track>) {
        // 列表整体换了，菜单记录的下标不再可靠。
        self.track_menu = None;
        self.online_results = tracks;
        if self.selected_source().is_some() {
            self.rebuild_track_list();
        }
    }

    fn current_track(&self) -> Option<&Track> {
        self.playback_state
            .current
            .and_then(|index| self.playback_state.queue.get(index))
    }

    fn select_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.cancel_home();
        self.search_sequence += 1;
        self.clear_discovery();
        self.online_results.clear();
        self.playlist = None;
        self.playlist_loading = false;
        self.user_playlists = None;
        self.user_playlists_open = false;
        self.cancel_qishui_qr();
        self.account_open = false;
        self.library_sort_open = false;
        self.library_add_open = false;
        self.recent_clear_confirm = false;
        self.collection_preview = None;
        self.track_menu = None;
        self.message = None;
        self.filter = filter;
        // 无论经分段、后退/前进还是导入进入资料库分类，“资料库”都回到最后停留的那一个。
        if matches!(
            filter,
            Filter::Playlists | Filter::Collected | Filter::Recent | Filter::Local
        ) {
            self.library_section = filter;
        }
        if let Some(source) = self.selected_source() {
            self.library_source = source;
        }
        self.page = if filter == Filter::Search {
            Page::Search
        } else if self.selected_source().is_some() {
            Page::Explore
        } else {
            Page::Library
        };
        self.home = self.selected_source().is_some();
        self.rebuild_track_list();
        cx.notify();
    }

    fn play_track(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_tracks(cx);
        let Some(position) = visible.iter().position(|candidate| *candidate == index) else {
            return;
        };
        let queue = visible
            .iter()
            .map(|index| self.displayed_tracks()[*index].clone())
            .collect();
        let result = self
            .playback
            .update(cx, |core, cx| core.play_list(queue, position, cx));
        self.acknowledge(result, window, cx);
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 加载中按钮是禁用的；空格和菜单同样不发命令，否则会留下一条过期的提示。
        if self.playback_state.loading() {
            return;
        }
        if self.playback_state.current.is_none() {
            // 只播放用户看得见的列表：账号页或热搜状态下，背后的旧结果不算。
            if self.track_list_visible()
                && let Some(index) = self.visible_tracks(cx).first()
            {
                self.play_track(*index, window, cx);
            }
        } else {
            let expected = self.playback_state.session;
            let result = self
                .playback
                .update(cx, |core, cx| core.toggle(expected, cx));
            self.acknowledge(result, window, cx);
        }
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let expected = self.playback_state.session;
        let result = self.playback.update(cx, |core, cx| core.stop(expected, cx));
        self.acknowledge(result, window, cx);
    }

    fn skip(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.playback_state.queue.is_empty() {
            self.toggle(window, cx);
            return;
        }
        let expected = self.playback_state.session;
        let result = self
            .playback
            .update(cx, |core, cx| core.skip(expected, forward, cx));
        self.acknowledge(result, window, cx);
    }

    fn enqueue_track(
        &mut self,
        index: usize,
        next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.displayed_tracks().get(index).cloned() else {
            return;
        };
        let result = self
            .playback
            .update(cx, |core, cx| core.enqueue(vec![track], next, cx));
        self.acknowledge(result, window, cx);
    }

    fn edit_queue(
        &mut self,
        action: QueueAction,
        index: usize,
        queue: Arc<Vec<Track>>,
        session: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self.playback.update(cx, |core, cx| match action {
            QueueAction::Play => core.play_queued(session, &queue, index, cx),
            QueueAction::Remove => core.remove_queued(session, &queue, index, cx),
            QueueAction::MoveUp => {
                core.move_queued(session, &queue, index, index.saturating_sub(1), cx)
            }
            QueueAction::MoveDown => core.move_queued(session, &queue, index, index + 1, cx),
            QueueAction::Clear => core.clear_queue(session, &queue, cx),
        });
        self.acknowledge(result, window, cx);
    }

    fn clear_discovery(&mut self) {
        self.discovery_items = None;
        self.discovery_title = None;
    }

    fn load_discovery(
        &mut self,
        source: OnlineSource,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_source() != Some(source)
            || self.playlist_loading
            || self.user_playlists_loading
            || self.discovery_loading
        {
            return;
        }
        let Some(surface) = self
            .providers
            .discovery_surfaces(source)
            .iter()
            .find(|surface| surface.id == id)
            .copied()
        else {
            return;
        };
        if surface.requires_login && !self.providers.has_cookie(source) {
            self.account_open = true;
            self.user_playlists_open = false;
            self.message = Some(format!(
                "请先登录{}，再获取{}",
                source.label(),
                surface.title
            ));
            cx.notify();
            return;
        }
        let epoch = self.providers.epoch(source);
        let daily = self.cached_home_tracks(source, epoch, id);
        self.home = false;
        self.cancel_home();
        self.search_sequence += 1;
        let sequence = self.search_sequence;
        self.user_playlists_open = false;
        self.cancel_qishui_qr();
        self.account_open = false;
        self.playlist = None;
        self.collection_preview = None;
        self.replace_online_results(Vec::new());
        self.discovery_items = None;
        self.discovery_title = Some(surface.title.into());
        self.message = None;
        if let Some(daily) = daily {
            self.finish_discovery(
                Ok(DiscoveryContent::Tracks {
                    title: daily.title,
                    tracks: daily.tracks,
                    skipped: daily.skipped,
                }),
                source,
                epoch,
                sequence,
                window,
                cx,
            );
            return;
        }
        self.discovery_loading = true;
        let providers = self.providers.clone();
        let task = io_pool::run(move || providers.load_discovery(source, id, epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update_in(cx, |this, window, cx| {
                this.finish_discovery(result, source, epoch, sequence, window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_discovery(
        &mut self,
        result: Result<DiscoveryContent, String>,
        source: OnlineSource,
        epoch: u64,
        sequence: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.discovery_loading = false;
        if self.search_sequence != sequence
            || self.selected_source() != Some(source)
            || !self.providers.is_current(source, epoch)
        {
            cx.notify();
            return;
        }
        match result {
            Ok(content) => self.accept_discovery(content, source, window, cx),
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    fn accept_discovery(
        &mut self,
        content: DiscoveryContent,
        source: OnlineSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match content {
            DiscoveryContent::Tracks {
                title,
                mut tracks,
                skipped,
            } => {
                if tracks
                    .iter()
                    .any(|track| track.online_source() != Some(source))
                {
                    self.message = Some("推荐结果来源不匹配，请重新获取".into());
                    return;
                }
                for track in &mut tracks {
                    track.liked = self
                        .tracks
                        .iter()
                        .any(|existing| existing.liked && existing.same_song(track));
                }
                self.replace_online_results(tracks);
                self.discovery_title = Some(title);
                if self.online_results.is_empty() {
                    self.message = Some("平台暂未返回推荐歌曲，可稍后点击入口重试".into());
                } else if skipped > 0 {
                    self.message = Some(format!("已跳过 {skipped} 首无法识别的推荐歌曲"));
                }
            }
            DiscoveryContent::Playlist(playlist) => {
                self.open_discovery_playlist(playlist, window, cx)
            }
            DiscoveryContent::Playlists(playlists) => {
                if playlists.iter().any(|playlist| playlist.source != source) {
                    self.message = Some("推荐歌单来源不匹配，请重新获取".into());
                    return;
                }
                self.discovery_items = Some(playlists);
            }
        }
    }

    fn open_discovery_playlist(
        &mut self,
        playlist: DiscoveryPlaylist,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_source() != Some(playlist.source) {
            return;
        }
        let preview = CollectionPreview {
            kind: "歌单",
            title: playlist.title,
            creator: playlist.creator,
            cover_url: playlist.cover_url,
            count: playlist.count,
        };
        self.playlist_input
            .update(cx, |input, cx| input.set_value(playlist.id, window, cx));
        self.open_playlist_with(preview, window, cx);
    }

    /// 读取输入框里的歌单并带入卡片摘要。读取没有真正发起（例如另一项仍在读取）时不带入，
    /// 避免把这张卡片的标题安到别的内容上。
    fn open_playlist_with(
        &mut self,
        preview: CollectionPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sequence = self.search_sequence;
        self.load_playlist(false, window, cx);
        if self.search_sequence != sequence && self.playlist_loading {
            self.collection_preview = Some(preview);
        }
    }

    fn open_track_menu(
        &mut self,
        index: usize,
        position: gpui_kit::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.displayed_tracks().get(index).cloned() else {
            return;
        };
        self.close_menus();
        self.track_menu = Some(TrackMenu {
            index,
            track,
            position,
        });
        cx.notify();
    }

    fn run_track_menu(
        &mut self,
        action: TrackMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.track_menu.take() else {
            return;
        };
        cx.notify();
        let index = menu.index;
        if !self
            .displayed_tracks()
            .get(index)
            .is_some_and(|track| track.same_song(&menu.track))
        {
            return;
        }
        match action {
            TrackMenuAction::PlayNext => self.enqueue_track(index, true, window, cx),
            TrackMenuAction::Enqueue => self.enqueue_track(index, false, window, cx),
            TrackMenuAction::Like => self.toggle_liked(index, cx),
            TrackMenuAction::Reveal => {
                if let AudioInput::File(path) = &menu.track.input {
                    if path.is_file() {
                        cx.reveal_path(path);
                    } else {
                        self.message = Some("文件已移动、缺失或暂不可访问，请重新添加".into());
                    }
                }
            }
            TrackMenuAction::Remove => {
                if self.filter == Filter::Local {
                    let expected = self.tracks.clone();
                    self.remove_local(index, expected, cx);
                }
            }
        }
    }

    /// 歌单列表行：封面、标题与说明，悬停浅底、按下加深；推荐歌单与我的歌单共用。
    #[allow(clippy::too_many_arguments)]
    fn playlist_row(
        &self,
        id: ElementId,
        index: usize,
        cover: Option<&str>,
        title: String,
        summary: String,
        trailing: Option<String>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = ui::palette(cx);
        let key = ("playlist-row", index);
        let hovered = self.home_hover == Some(key);
        h_flex()
            .id(id)
            .relative()
            .h(px(60.0))
            .w_full()
            .px(px(12.0))
            .gap(px(12.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, 8.0, p.hover, p.pressed))
            .child(
                div()
                    .w(px(24.0))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .child((index + 1).to_string()),
            )
            .child(self.cover(cover, 0x8e8e93, 42.0, 6.0, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .truncate()
                            .text_color(p.secondary)
                            .child(summary),
                    ),
            )
            .children(trailing.map(|text| {
                div()
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .child(text)
            }))
            .child(ui::glyph("icons/chevron-right.svg", 14.0).hover_motion(
                ("playlist-chevron", index),
                hovered,
                move |chevron, amount| {
                    chevron.text_color(motion::lerp_color(p.tertiary, p.secondary, amount))
                },
            ))
    }

    /// “查看全部”进入的歌单列表：与资料库相同的封面卡网格。
    pub(crate) fn discovery_list(&self, inner: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let count = self.discovery_items.as_ref().map_or(0, Vec::len);
        if count == 0 {
            return interface::section_status("暂时没有歌单，可返回为你推荐重新加载", None, &p)
                .into_any_element();
        }
        let (columns, width) = interface::card_columns(inner);
        uniform_list(
            "discovery-playlists",
            count.div_ceil(columns),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|row| {
                        let mut cards = Vec::new();
                        let items = this.discovery_items.clone().unwrap_or_default();
                        for (index, playlist) in items
                            .into_iter()
                            .enumerate()
                            .skip(row * columns)
                            .take(columns)
                        {
                            let subtitle = match (
                                playlist.count.filter(|count| *count > 0),
                                playlist.creator.is_empty(),
                            ) {
                                (Some(count), true) => format!("{count} 首"),
                                (Some(count), false) => {
                                    format!("{} · {count} 首", playlist.creator)
                                }
                                (None, _) => playlist.creator.clone(),
                            };
                            cards.push(
                                this.cover_card(
                                    ("discovery-playlist", index),
                                    playlist.cover_url.as_deref(),
                                    playlist.title.clone().into(),
                                    subtitle,
                                    width,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_discovery_playlist(playlist.clone(), window, cx)
                                    },
                                )),
                            );
                        }
                        h_flex()
                            .h(px(interface::card_height(width) + interface::GRID_GAP))
                            .gap(px(interface::GRID_GAP))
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
    }

    fn load_playlist(&mut self, more: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.home = false;
        self.cancel_home();
        let Some(source) = self.selected_source() else {
            return;
        };
        if self.playlist_loading || self.user_playlists_loading || self.discovery_loading {
            return;
        }
        let cursor = if more {
            let Some(cursor) = self.playlist.as_ref().and_then(|page| page.next.clone()) else {
                return;
            };
            Some(cursor)
        } else {
            None
        };
        let input = self.playlist_input.read(cx).value().trim().to_string();
        if !more && input.is_empty() {
            self.message = Some("请输入歌单链接或 ID".into());
            cx.notify();
            return;
        }
        self.search_sequence += 1;
        let sequence = self.search_sequence;
        let epoch = self.providers.epoch(source);
        let providers = self.providers.clone();
        self.playlist_loading = true;
        self.message = None;
        if !more {
            self.clear_discovery();
            self.replace_online_results(Vec::new());
            self.playlist = None;
            self.collection_preview = None;
        }
        self.user_playlists_open = false;
        cx.spawn_in(window, async move |view, cx| {
            let mut cursor = cursor;
            let mut append = more;
            loop {
                let client = providers.clone();
                let input = input.clone();
                let result = io_pool::run(move || match cursor {
                    Some(cursor) => client.next_playlist_page(cursor),
                    None => client.open_playlist(source, &input, epoch),
                })
                .await;
                let next = view
                    .update(cx, |this, cx| {
                        if this.search_sequence != sequence {
                            return None;
                        }
                        if this.selected_source() != Some(source)
                            || !this.providers.is_current(source, epoch)
                        {
                            this.playlist_loading = false;
                            cx.notify();
                            return None;
                        }
                        match result {
                            Ok(page) => {
                                this.accept_playlist_page(page, append);
                                let next =
                                    this.playlist.as_ref().and_then(|page| page.next.clone());
                                this.playlist_loading = next.is_some();
                                cx.notify();
                                next
                            }
                            Err(error) => {
                                this.playlist_loading = false;
                                this.message = Some(error);
                                cx.notify();
                                None
                            }
                        }
                    })
                    .ok()
                    .flatten();
                let Some(next) = next else {
                    break;
                };
                cursor = Some(next);
                append = true;
            }
        })
        .detach();
        cx.notify();
    }

    fn accept_playlist_page(&mut self, mut page: PlaylistPage, append: bool) {
        self.home = false;
        self.cancel_home();
        for track in &mut page.tracks {
            track.liked = self
                .tracks
                .iter()
                .any(|item| item.liked && item.same_song(track));
        }
        if append {
            page.skipped += self.playlist.as_ref().map_or(0, |page| page.skipped);
            let start = self.online_results.len();
            if self.selected_source().is_some() {
                for (offset, track) in page.tracks.iter().enumerate() {
                    self.track_list.push(start + offset, track, false);
                }
            }
            self.online_results.append(&mut page.tracks);
            if self.selected_source().is_some() && self.track_list.current_row.is_none() {
                self.track_list.current_row = self.find_current_row(start);
            }
        } else {
            self.replace_online_results(std::mem::take(&mut page.tracks));
        }
        if page.loaded == 0 {
            self.message = Some(
                if page.total.is_some_and(|total| total > 0) {
                    "平台没有返回可播放的歌曲，请检查访问权限或稍后重试"
                } else {
                    "歌单当前没有歌曲"
                }
                .into(),
            );
        }
        self.playlist = Some(page);
    }

    fn load_user_playlists(&mut self, more: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.selected_source() else {
            return;
        };
        if self.playlist_loading || self.user_playlists_loading || self.discovery_loading {
            return;
        }
        if !self.providers.has_cookie(source) {
            self.account_open = true;
            self.user_playlists_open = false;
            self.message = Some(
                match source {
                    OnlineSource::Netease => "请先扫码登录网易云，再打开我的歌单",
                    OnlineSource::Qq => "请先导入 QQ 登录 Cookie，再打开我的歌单",
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let cursor = if more {
            let Some(cursor) = self
                .user_playlists
                .as_ref()
                .and_then(|page| page.next.clone())
            else {
                return;
            };
            Some(cursor)
        } else {
            None
        };
        self.clear_discovery();
        self.search_sequence += 1;
        let sequence = self.search_sequence;
        let epoch = self.providers.epoch(source);
        let providers = self.providers.clone();
        self.user_playlists_loading = true;
        self.user_playlists_open = true;
        self.cancel_qishui_qr();
        self.account_open = false;
        self.message = None;
        if !more {
            self.user_playlists = None;
        }
        let task = io_pool::run(move || match cursor {
            Some(cursor) => providers.next_user_playlist_page(cursor),
            None => providers.user_playlists(source, epoch),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                this.user_playlists_loading = false;
                if this.search_sequence != sequence
                    || this.selected_source() != Some(source)
                    || !this.providers.is_current(source, epoch)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(mut page) => {
                        if more && let Some(mut previous) = this.user_playlists.take() {
                            for playlist in page.playlists {
                                if !previous.playlists.iter().any(|item| item.id == playlist.id) {
                                    previous.playlists.push(playlist);
                                }
                            }
                            page.playlists = previous.playlists;
                        }
                        this.user_playlists = Some(page);
                    }
                    Err(error) => this.message = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn user_playlist_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let playlist = &self.user_playlists.as_ref().unwrap().playlists[index];
        let id = playlist.id.clone();
        let summary = format!(
            "{}{}",
            if playlist.subscribed {
                "收藏"
            } else {
                "创建"
            },
            if playlist.creator.is_empty() {
                String::new()
            } else {
                format!(" · {}", playlist.creator)
            }
        );
        let count = playlist
            .count
            .map_or("—".into(), |count| format!("{count} 首"));
        let title = playlist.title.clone();
        let cover = playlist.cover_url.clone();
        self.playlist_row(
            ("user-playlist", index).into(),
            index,
            cover.as_deref(),
            title,
            summary,
            Some(count),
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            this.playlist_input
                .update(cx, |input, cx| input.set_value(id.clone(), window, cx));
            this.load_playlist(false, window, cx);
        }))
        .into_any_element()
    }

    fn user_playlist_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let count = self
            .user_playlists
            .as_ref()
            .map_or(0, |page| page.playlists.len());
        v_flex()
            .flex_1()
            .min_h_0()
            .h_full()
            .gap(px(10.0))
            .child(if count == 0 {
                div()
                    .flex_1()
                    .py(px(24.0))
                    .text_size(px(13.0))
                    .text_color(p.secondary)
                    .child(if self.user_playlists_loading {
                        "正在读取我的歌单…"
                    } else {
                        "暂无创建或收藏的歌单，可刷新重试，或用歌单链接直接打开。"
                    })
                    .into_any_element()
            } else {
                uniform_list(
                    "user-playlists",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.user_playlist_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.playlists_scroll)
                .flex_1()
                .h_full()
                .into_any_element()
            })
            .when(
                self.user_playlists
                    .as_ref()
                    .is_some_and(|page| page.next.is_some()),
                |view| {
                    view.child(
                        h_flex().child(
                            ui::push_button("more-user-playlists", "继续读取歌单", false, cx)
                                .loading(self.user_playlists_loading)
                                .disabled(self.user_playlists_loading || self.playlist_loading)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.load_user_playlists(true, window, cx)
                                })),
                        ),
                    )
                },
            )
            .when(
                self.user_playlists
                    .as_ref()
                    .is_some_and(|page| page.limited),
                |view| {
                    view.child(interface::notice(
                        "已到 2000 项上限，其他歌单仍可用链接打开",
                        &p,
                    ))
                },
            )
            .into_any_element()
    }

    /// 列表下方的补充说明：读完且没有异常时不显示；读取中的进度在页头。
    pub(crate) fn playlist_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = ui::palette(cx);
        let page = self.playlist.as_ref()?;
        let shown = self.online_results.len();
        let mut notes = Vec::new();
        let resumable = page.next.is_some() && !self.playlist_loading;
        if resumable {
            notes.push(match page.total {
                Some(total) => format!("已加载 {shown} / {total} 首"),
                None => format!("已加载 {shown} 首"),
            });
        }
        if page.skipped > 0 {
            notes.push(format!("{} 首暂时无法显示", page.skipped));
        }
        if page.limited {
            notes.push("已显示前 10000 首".into());
        } else if page.next.is_none()
            && let Some(total) = page.total.filter(|total| *total > page.loaded)
        {
            notes.push(format!("平台只返回了 {} / {total} 首", page.loaded));
        }
        if notes.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .flex_shrink_0()
                .flex_wrap()
                .gap(px(12.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(p.separator)
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child(notes.join(" · ")),
                )
                .when(resumable, |view| {
                    view.child(
                        ui::push_button("more-playlist", "继续加载", false, cx)
                            .h(px(26.0))
                            .disabled(self.user_playlists_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_playlist(true, window, cx)
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn playlist_incomplete(&self) -> bool {
        self.playlist_loading
            || self.playlist.as_ref().is_some_and(|page| {
                page.next.is_some()
                    || page.limited
                    || page.total.is_some_and(|total| total > page.loaded)
            })
    }

    fn reset_lyrics(&mut self, resuming_song: bool) {
        self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
        self.lyrics_search_sequence.fetch_add(1, Ordering::Relaxed);
        if !resuming_song {
            self.lyrics = Lyrics::default();
            self.lyrics_loaded = false;
            self.lyrics_error = None;
            self.lyrics_choice = None;
            self.lyrics_pending = None;
            self.lyrics_offset_ms = 0;
        }
        self.lyrics_picker = LyricPicker::default();
        self.lyrics_current = None;
        self.lyrics_karaoke = motion::KaraokeClock::default();
        self.lyrics_clock = None;
        self.lyrics_tick = None;
        self.lyrics_scroll = UniformListScrollHandle::new();
        self.lyrics_browsing = false;
        self.lyrics_follow.cancel();
        // 旧请求仍占用唯一歌词任务；它看到代次变化会尽快放弃，结束后再为最新播放会话重发。
    }

    fn request_lyrics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.lyrics_open || !window.is_visible() || self.lyrics_loading || self.lyrics_loaded {
            return;
        }
        let Some(track) = self.current_track() else {
            return;
        };
        // 歌词全部以游客身份读取，不随账号切换失效。
        let query = lyrics::Query::from_track(track);
        let pick = self.lyrics_pending.clone().unwrap_or_else(|| {
            self.lyrics_choice
                .clone()
                .map_or(LyricPick::Auto, LyricPick::Version)
        });
        let generation = self.lyrics_sequence.clone();
        let sequence = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let session = self.playback_state.session;
        self.lyrics_loading = true;
        self.lyrics_error = None;
        let task = io_pool::run(move || match pick {
            LyricPick::Version(candidate) => lyrics::fetch(&query, &candidate),
            LyricPick::Auto => {
                lyrics::load(&query, &|| generation.load(Ordering::Relaxed) != sequence)
            }
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update_in(cx, |this, window, cx| {
                this.lyrics_loading = false;
                if this.lyrics_sequence.load(Ordering::Relaxed) != sequence
                    || this.playback_state.session != session
                    || !this.lyrics_open
                    || !window.is_visible()
                {
                    this.request_lyrics(window, cx);
                    cx.notify();
                    return;
                }
                this.lyrics_loaded = true;
                let pending = this.lyrics_pending.take();
                match result {
                    Ok(lyrics) => {
                        if let Some(pick) = pending {
                            this.lyrics_choice = match pick {
                                LyricPick::Auto => None,
                                LyricPick::Version(candidate) => Some(candidate),
                            };
                            // 偏移属于某一份歌词的时间轴，换版本后归零。
                            this.lyrics_offset_ms = 0;
                            this.lyrics_picker.failure = None;
                        }
                        this.lyrics = lyrics;
                        this.lyrics_current = None;
                        this.lyrics_scroll = UniformListScrollHandle::new();
                        this.lyrics_browsing = false;
                        this.lyrics_follow.cancel();
                    }
                    // 换用失败时保留正在显示的歌词，原因标在面板里的那一项上。
                    Err(error) => {
                        if this.lyrics.is_empty() {
                            this.lyrics_error = Some(error.clone());
                        }
                        if let Some(pick) = pending {
                            this.lyrics_picker.failure = Some((pick, error));
                        }
                    }
                }
                this.sync_lyrics();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 打开或收起歌词版本面板；与歌词设置互斥。首次打开时搜索四个来源。
    fn toggle_lyric_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lyrics_picker.open {
            self.lyrics_picker.open = false;
        } else {
            self.close_menus();
            self.lyrics_settings_open = false;
            self.lyrics_picker.open = true;
            if self.lyrics_picker.sources.is_empty() {
                self.search_lyric_versions(window, cx);
            }
        }
        // 按钮不夺焦点；交还主视图，Esc 才能逐层关闭。
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 四个来源各自一个后台请求，先返回的先显示；换歌或重新搜索后迟到的结果丢弃。
    fn search_lyric_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = self.current_track() else {
            return;
        };
        let query = Arc::new(lyrics::Query::from_track(track));
        let generation = self.lyrics_search_sequence.clone();
        let sequence = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let session = self.playback_state.session;
        self.lyrics_picker.preview = None;
        self.lyrics_picker.preview_task = None;
        self.lyrics_picker.formats.clear();
        self.lyrics_picker.preview_serial += 1;
        self.lyrics_picker.sources = lyrics::LyricSource::SEARCHABLE
            .iter()
            .map(|source| (*source, SourceResult::Loading))
            .collect();
        for source in lyrics::LyricSource::SEARCHABLE {
            let query = query.clone();
            let generation = generation.clone();
            let task = io_pool::run(move || {
                lyrics::search_source(&query, source, &|| {
                    generation.load(Ordering::Relaxed) != sequence
                })
            });
            cx.spawn_in(window, async move |view, cx| {
                let result = task.await;
                view.update(cx, |this, cx| {
                    if this.lyrics_search_sequence.load(Ordering::Relaxed) != sequence
                        || this.playback_state.session != session
                    {
                        return;
                    }
                    if let Some((_, slot)) = this
                        .lyrics_picker
                        .sources
                        .iter_mut()
                        .find(|(entry, _)| *entry == source)
                    {
                        *slot = match result {
                            Ok(found) => SourceResult::Ready(found),
                            Err(error) => SourceResult::Failed(error),
                        };
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    /// 当前采用的选择：手动选定的版本，否则为自动。
    fn lyric_pick_is_current(&self, pick: &LyricPick) -> bool {
        match (pick, &self.lyrics_choice) {
            (LyricPick::Auto, None) => true,
            (LyricPick::Version(candidate), Some(choice)) => choice.same(candidate),
            _ => false,
        }
    }

    /// 换用一份歌词。载入期间继续显示当前歌词；再点同一项或正在载入的项不重复请求。
    fn pick_lyrics(&mut self, pick: LyricPick, window: &mut Window, cx: &mut Context<Self>) {
        // 行按钮不夺焦点，Esc 仍能逐层关闭。
        window.focus(&self.focus, cx);
        self.lyrics_picker.preview = None;
        self.lyrics_picker.preview_task = None;
        self.lyrics_picker.preview_serial += 1;
        let pending_same = self
            .lyrics_pending
            .as_ref()
            .is_some_and(|pending| pending.same(&pick));
        if pending_same || (self.lyrics_pending.is_none() && self.lyric_pick_is_current(&pick)) {
            cx.notify();
            return;
        }
        self.lyrics_pending = Some(pick);
        self.lyrics_picker.failure = None;
        self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
        self.lyrics_loaded = false;
        self.lyrics_error = None;
        self.request_lyrics(window, cx);
        cx.notify();
    }

    /// 预览只下载所点选的一份，旧回执不能覆盖新选择或新一轮搜索。
    fn preview_lyrics(
        &mut self,
        candidate: lyrics::Candidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        if self.lyrics_picker.preview.as_ref().is_some_and(|preview| {
            preview.candidate.same(&candidate) && !matches!(preview.result, Some(Err(_)))
        }) {
            return;
        }
        let Some(track) = self.current_track() else {
            return;
        };
        let query = lyrics::Query::from_track(track);
        let session = self.playback_state.session;
        let search = self.lyrics_search_sequence.load(Ordering::Relaxed);
        self.lyrics_picker.preview_serial += 1;
        let serial = self.lyrics_picker.preview_serial;
        self.lyrics_picker.preview = Some(LyricPreview {
            candidate: candidate.clone(),
            result: None,
        });
        let task = io_pool::run(move || lyrics::fetch(&query, &candidate));
        self.lyrics_picker.preview_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if this.playback_state.session == session
                    && this.lyrics_search_sequence.load(Ordering::Relaxed) == search
                {
                    this.receive_lyric_preview(serial, result);
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn receive_lyric_preview(&mut self, serial: u64, result: Result<Lyrics, String>) {
        if self.lyrics_picker.preview_serial != serial {
            return;
        }
        let Some(preview) = self.lyrics_picker.preview.as_mut() else {
            return;
        };
        if let Ok(lyrics) = &result {
            let format = lyrics.format_label();
            if let Some((_, known)) = self
                .lyrics_picker
                .formats
                .iter_mut()
                .find(|(candidate, _)| candidate.same(&preview.candidate))
            {
                *known = format;
            } else {
                self.lyrics_picker
                    .formats
                    .push((preview.candidate.clone(), format));
            }
        }
        preview.result = Some(result);
    }

    fn use_lyric_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = self
            .lyrics_picker
            .preview
            .as_ref()
            .is_some_and(|preview| matches!(preview.result, Some(Ok(_))));
        if !ready {
            return;
        }
        let preview = self.lyrics_picker.preview.take().unwrap();
        let Some(Ok(lyrics)) = preview.result else {
            return;
        };
        // 已预览的数据直接使用；使在途自动取词失效，避免迟到结果改回旧版本。
        self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
        self.lyrics_pending = None;
        self.lyrics_choice = Some(preview.candidate);
        self.lyrics = lyrics;
        self.lyrics_loaded = true;
        self.lyrics_error = None;
        self.lyrics_picker.failure = None;
        self.lyrics_offset_ms = 0;
        self.lyrics_current = None;
        self.lyrics_scroll = UniformListScrollHandle::new();
        self.lyrics_browsing = false;
        self.lyrics_follow.cancel();
        self.sync_lyrics();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn sync_lyrics(&mut self) {
        if !self.lyrics_open || self.playback_state.snapshot.session != self.playback_state.session
        {
            return;
        }
        let current = self
            .lyrics
            .current(self.playback_state.snapshot.position, self.lyrics_offset_ms);
        if current != self.lyrics_current {
            self.lyrics_current = current;
            if !self.lyrics_browsing {
                self.scroll_lyrics_to_current();
            }
        }
    }

    fn offset_lyrics(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.lyrics_offset_ms = (self.lyrics_offset_ms + delta).clamp(-10_000, 10_000);
        self.sync_lyrics();
        cx.notify();
    }

    /// 点击某句歌词时实际跳到的位置：按当前偏移换算，并限制在已知时长内。
    fn lyric_target(&self, index: usize) -> Option<Duration> {
        let line = self.lyrics.lines.get(index)?;
        let duration = self.playback_state.snapshot.duration?;
        let offset = Duration::from_millis(u64::from(self.lyrics_offset_ms.unsigned_abs()));
        Some(
            if self.lyrics_offset_ms >= 0 {
                line.time.saturating_sub(offset)
            } else {
                line.time.saturating_add(offset)
            }
            .min(duration),
        )
    }

    /// 结束手动浏览，把当前句滚回中间并恢复自动跟随。
    fn follow_lyrics(&mut self, cx: &mut Context<Self>) {
        self.lyrics_browsing = false;
        self.scroll_lyrics_to_current();
        cx.notify();
    }

    /// 当前句停在视口偏上处。已知上次布局时直接设置偏移并记录位移，
    /// 由各行错峰滑回；首次打开还没有布局时交给列表按居中定位。
    fn scroll_lyrics_to_current(&mut self) {
        let index = match self.lyrics_current {
            Some(index) => index,
            None if !self.lyrics.lines.is_empty() => 0,
            None => return,
        };
        let count = if self.lyrics.lines.is_empty() {
            self.lyrics.plain.len()
        } else {
            self.lyrics.lines.len()
        };
        let state = self.lyrics_scroll.0.borrow();
        let base = state.base_handle.clone();
        // 列表记录的是上次布局的视口与内容尺寸；统一行高由两者换算。
        let measured = state.last_item_size.map(|size| {
            (
                f32::from(size.item.height),
                f32::from(size.contents.height) / count.max(1) as f32,
            )
        });
        drop(state);
        let Some((viewport, item)) =
            measured.filter(|(viewport, item)| *item > 0.0 && *viewport > 0.0)
        else {
            self.lyrics_scroll.scroll_to_item_strict(
                index,
                if self.lyrics_current.is_some() {
                    ScrollStrategy::Center
                } else {
                    ScrollStrategy::Top
                },
            );
            return;
        };
        let max = f32::from(base.max_offset().y);
        let old = f32::from(base.offset().y);
        let target = if self.lyrics_current.is_some() {
            index as f32 * item + item / 2.0 - viewport * LYRICS_ANCHOR
        } else {
            0.0
        };
        let new = -target.clamp(0.0, max.max(0.0));
        // 当前句停留越短，切句动画越快，保证在下一句之前落位。
        let dwell = match (
            self.lyrics.lines.get(index),
            self.lyrics.lines.get(index + 1),
        ) {
            (Some(line), Some(next)) => next.time.saturating_sub(line.time).as_secs_f32(),
            _ => 1.0,
        };
        self.lyrics_follow.request(old, new, index, viewport, dwell);
    }

    /// 每帧推进歌词跟随：设置真实滚动偏移，动画未结束时继续请求下一帧。
    fn drive_lyrics_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lyrics_browsing {
            self.lyrics_follow.cancel();
        }
        let now = cx.background_executor().now();
        self.lyrics_frame = Some(now);
        let (offset, running) = self.lyrics_follow.sample(now, cx);
        if let Some(offset) = offset {
            let base = self.lyrics_scroll.0.borrow().base_handle.clone();
            base.set_offset(point(base.offset().x, px(offset)));
        }
        if running {
            window.request_animation_frame();
        }
        self.drive_karaoke(now, window, cx);
    }

    /// 逐字填色：当前句播放中且未唱完时约 30fps 重绘；暂停、唱完、隐藏或减少动态时不出帧。
    fn drive_karaoke(
        &mut self,
        now: std::time::Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = &self.playback_state.snapshot;
        let live = snapshot.session == self.playback_state.session;
        let playing = live && snapshot.playing;
        let position = self.lyrics_karaoke.sample(
            snapshot.session,
            snapshot.position,
            playing,
            now,
            cx.reduce_motion(),
        );
        self.lyrics_clock = live
            .then(|| Lyrics::clock(position, self.lyrics_offset_ms))
            .flatten();
        let singing = playing
            && window.is_visible()
            && !cx.reduce_motion()
            && self
                .lyrics_current
                .and_then(|index| self.lyrics.lines.get(index))
                .zip(self.lyrics_clock)
                .is_some_and(|(line, clock)| line.singing(clock));
        if !singing {
            self.lyrics_tick = None;
            return;
        }
        if self.lyrics_tick.is_some() {
            return;
        }
        self.lyrics_tick = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(motion::KARAOKE_FRAME).await;
            view.update(cx, |this, cx| {
                this.lyrics_tick = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn seek_lyric(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.playback_state.snapshot.session != self.playback_state.session {
            return;
        }
        if let Some(target) = self.lyric_target(index) {
            // 点哪句就从哪句继续跟随。
            self.lyrics_browsing = false;
            let expected = self.playback_state.session;
            let result = self
                .playback
                .update(cx, |core, cx| core.seek(expected, target, cx));
            self.acknowledge(result, window, cx);
        }
    }

    fn set_cookie(
        &mut self,
        source: OnlineSource,
        clear: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.cookie_inputs[source.index()]
            .read(cx)
            .value()
            .to_string();
        if clear {
            self.providers.clear_cookie(source);
        } else if let Err(error) = self.providers.set_cookie(source, &raw) {
            self.message = Some(error);
            cx.notify();
            return;
        }
        self.cookie_inputs[source.index()].update(cx, |input, cx| input.set_value("", window, cx));
        self.account_changed(
            source,
            if clear {
                if source == OnlineSource::Netease {
                    "已清除网易云账号会话，并删除本地保存的登录"
                } else {
                    "已清除本次运行的账号会话"
                }
            } else {
                "Cookie 已导入本次运行；登录与播放权限以平台实际响应为准"
            },
            window,
            cx,
        );
    }

    // 账号变化后丢弃旧结果并停止该来源的播放；扫码进行中的旧授权由账号版本拒绝。
    fn account_changed(
        &mut self,
        source: OnlineSource,
        done: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_sequence += 1;
        self.clear_discovery();
        self.replace_online_results(Vec::new());
        self.playlist = None;
        // 账号换了，原先点开的那张卡片不再对应可读内容。
        self.collection_preview = None;
        self.playlist_loading = false;
        self.user_playlists = None;
        let result = self
            .playback
            .update(cx, |core, cx| core.stop_source(source, cx));
        if result.is_err() {
            self.message = Some("账号已更新，播放停止指令暂未送达，请暂停播放".into());
            cx.notify();
            return;
        }
        self.receive_playback(window, cx);
        self.message = Some(done.into());
        cx.notify();
    }

    fn start_qr(&mut self, qishui: bool, window: &mut Window, cx: &mut Context<Self>) {
        let scan_prompt = if qishui {
            "请用已登录的抖音 App 扫码"
        } else {
            "请用网易云音乐 App 扫码"
        };
        self.qr_sequence += 1;
        let sequence = self.qr_sequence;
        let providers = self.providers.clone();
        self.qr = Some(QrPanel {
            width: 0,
            modules: Arc::new(Vec::new()),
            status: "正在获取二维码…".into(),
            active: true,
            qishui,
            login: None,
        });
        // 二维码约 3 分钟过期；本地最多轮询 5 分钟，面板关闭或离开账号页即停止。
        self.qr_task = Some(cx.spawn_in(window, async move |view, cx| {
            let started = io_pool::run({
                let providers = providers.clone();
                move || {
                    let login = if qishui {
                        QrAttempt::Qishui(providers.qishui.start()?)
                    } else {
                        QrAttempt::Netease(providers.netease_qr_start()?)
                    };
                    let matrix = providers::qr_modules(login.url())?;
                    Ok::<_, String>((login, matrix))
                }
            })
            .await;
            let login = match started {
                Ok((login, (width, modules))) => {
                    let login = Arc::new(login);
                    let shown = view.update(cx, |this, cx| {
                        let Some(panel) = this.qr.as_mut().filter(|_| this.qr_sequence == sequence)
                        else {
                            return false;
                        };
                        panel.width = width;
                        panel.modules = Arc::new(modules);
                        panel.status = scan_prompt.into();
                        panel.login = Some((this.providers.clone(), login.clone()));
                        cx.notify();
                        true
                    });
                    if !shown.unwrap_or(false) {
                        // 视图已不再显示这次扫码，阻止后续任何提交。
                        login.cancel(&providers);
                        return;
                    }
                    login
                }
                Err(error) => {
                    view.update(cx, |this, cx| this.finish_qr(sequence, error, cx))
                        .ok();
                    return;
                }
            };
            for _ in 0..150 {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let visible = view
                    .update(cx, |this, cx| {
                        let visible = this.qr_sequence == sequence
                            && this.account_open
                            && (qishui || this.selected_source() == Some(OnlineSource::Netease));
                        if !visible && this.qr_sequence == sequence {
                            this.qr_sequence += 1;
                            this.qr = None;
                            cx.notify();
                        }
                        visible
                    })
                    .unwrap_or(false);
                if !visible {
                    return;
                }
                let result = io_pool::run({
                    let providers = providers.clone();
                    let login = login.clone();
                    move || login.poll(&providers)
                })
                .await;
                let keep = view
                    .update_in(cx, |this, window, cx| {
                        if this.qr_sequence != sequence {
                            return false;
                        }
                        let status = match result {
                            Ok(QrStatus::Waiting) => scan_prompt.into(),
                            Ok(QrStatus::Scanned(name)) => match name {
                                Some(name) => format!("{name} 已扫码，请在手机上确认登录"),
                                None => "已扫码，请在手机上确认登录".into(),
                            },
                            Ok(QrStatus::Expired) => {
                                this.finish_qr(sequence, "二维码已过期，请重新获取".into(), cx);
                                return false;
                            }
                            Ok(QrStatus::LoggedIn { nickname, epoch }) => {
                                // 已提交，面板释放时的取消不再影响结果。
                                this.qr = None;
                                // 提交后若又导入/清除了 Cookie，那次操作已处理界面，不再提示登录成功。
                                if qishui {
                                    cx.notify();
                                } else if this.providers.is_current(OnlineSource::Netease, epoch) {
                                    this.account_changed(
                                        OnlineSource::Netease,
                                        &format!("已登录网易云：{nickname}，已保存到本地"),
                                        window,
                                        cx,
                                    );
                                }
                                return false;
                            }
                            Err(error) => {
                                this.finish_qr(sequence, error, cx);
                                return false;
                            }
                        };
                        if let Some(panel) = this.qr.as_mut() {
                            panel.status = status;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            view.update(cx, |this, cx| {
                this.finish_qr(sequence, "等待超时，请重新获取二维码".into(), cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn finish_qr(&mut self, sequence: u64, status: String, cx: &mut Context<Self>) {
        if self.qr_sequence != sequence {
            return;
        }
        if let Some(panel) = self.qr.as_mut() {
            panel.status = status;
            panel.active = false;
        }
        cx.notify();
    }

    fn cancel_qishui_qr(&mut self) {
        if self.qr.as_ref().is_some_and(|panel| panel.qishui) {
            self.qr_sequence += 1;
            self.qr = None;
            self.qr_task = None;
        }
    }

    fn cancel_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.qr_sequence += 1;
        let committed = self.qr.take().is_some_and(|mut panel| panel.cancel());
        self.qr_task = None;
        if committed {
            self.account_changed(
                OnlineSource::Netease,
                "取消前已完成网易云登录；如需退出请点击“清除会话”",
                window,
                cx,
            );
        }
        cx.notify();
    }

    /// 扫码区：左侧二维码，右侧依次是用哪个 App、三步说明、真实状态与操作。
    fn qr_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let Some(panel) = &self.qr else {
            return div().into_any_element();
        };
        let qishui = panel.qishui;
        const MODULE: f32 = 4.0;
        // 四周保留 4 个模块的静区，便于手机识别；二维码在深浅外观下都保持白底黑码。
        let code = (panel.width > 0).then(|| {
            v_flex()
                .flex_shrink_0()
                .p(px(MODULE * 4.0))
                .bg(rgb(0xffffff))
                .rounded(px(interface::RADIUS_MD))
                .border_1()
                .border_color(p.separator)
                .children(panel.modules.chunks(panel.width).map(|row| {
                    h_flex().children(row.iter().map(|dark| {
                        div()
                            .flex_shrink_0()
                            .size(px(MODULE))
                            .when(*dark, |cell| cell.bg(rgb(0x000000)))
                    }))
                }))
        });
        let step = |number: usize, text: &'static str| {
            h_flex()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(12.0))
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.tertiary)
                        .child(number.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child(text),
                )
        };
        h_flex()
            .gap(px(16.0))
            .items_center()
            .children(code)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(if qishui {
                                "用抖音 App 扫码"
                            } else {
                                "用网易云音乐 App 扫码"
                            }),
                    )
                    .child(
                        v_flex()
                            .gap(px(4.0))
                            .child(step(1, "打开 App 的“扫一扫”"))
                            .child(step(2, "扫描这个二维码"))
                            .child(step(3, "在手机上确认登录")),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .child(
                                Icon::new(IconName::Info)
                                    .size(px(14.0))
                                    .text_color(p.secondary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.0))
                                    .text_color(p.text)
                                    .child(panel.status.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .when(!panel.active, |row| {
                                row.child(
                                    ui::push_button("qr-retry", "重新获取", true, cx).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.start_qr(qishui, window, cx)
                                        }),
                                    ),
                                )
                            })
                            .child(
                                ui::push_button("qr-cancel", "取消扫码", false, cx).on_click(
                                    cx.listener(|this, _, window, cx| this.cancel_qr(window, cx)),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn qishui_account_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        let name = self.providers.qishui.nickname();
        let signed_in = name.is_some();
        let showing_qr = self.qr.as_ref().is_some_and(|panel| panel.qishui);
        let actions =
            h_flex()
                .gap(px(8.0))
                .flex_shrink_0()
                .when(!showing_qr && self.qr.is_none(), |row| {
                    row.child(ui::push_button("qishui-qr", "抖音扫码", true, cx).on_click(
                        cx.listener(|this, _, window, cx| this.start_qr(true, window, cx)),
                    ))
                })
                .when(signed_in, |row| {
                    row.child(
                        ui::push_button("qishui-clear", "清除会话", false, cx)
                            .text_color(p.error)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_qishui_qr();
                                this.providers.qishui.clear();
                                cx.notify();
                            })),
                    )
                });
        account_card(&p)
            .child(account_row(
                ui::glyph("icons/list-music.svg", 18.0)
                    .text_color(p.secondary)
                    .into_any_element(),
                "汽水音乐",
                name.map_or_else(
                    || "未登录 · 抖音扫码授权".into(),
                    |name| format!("已登录 · {name}"),
                ),
                signed_in,
                self.providers.qishui.notice(),
                actions,
                &p,
            ))
            .when(showing_qr, |panel| {
                panel
                    .child(div().h(px(1.0)).bg(p.separator))
                    .child(self.qr_panel(cx))
            })
    }

    /// 音源与账号页：账号卡（当前平台、汽水音乐）与次级的 Cookie 导入，两组之间留 24。
    fn account_panel(&self, source: OnlineSource, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let group = |title: &'static str| {
            div()
                .px(px(4.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.secondary)
                .child(title)
        };
        let actions = h_flex()
            .gap(px(8.0))
            .flex_shrink_0()
            .when(
                source == OnlineSource::Netease && self.qr.is_none(),
                |row| {
                    row.child(ui::push_button("qr-login", "扫码登录", true, cx).on_click(
                        cx.listener(|this, _, window, cx| this.start_qr(false, window, cx)),
                    ))
                },
            )
            .child(
                ui::push_button("official-login", "在官网登录", false, cx)
                    .icon(Icon::new(IconName::ExternalLink).size(px(13.0)))
                    .on_click(move |_, _, cx| cx.open_url(source.website())),
            );
        let showing_qr =
            source == OnlineSource::Netease && self.qr.as_ref().is_some_and(|panel| !panel.qishui);
        v_flex()
            .max_w(px(640.0))
            .gap(px(24.0))
            .pb(px(interface::PAGE_BOTTOM))
            .child(
                v_flex()
                    .gap(px(12.0))
                    .child(group("账号"))
                    .child(
                        account_card(&p)
                            .child(account_row(
                                img(interface::source_logo(source))
                                    .size(px(20.0))
                                    .into_any_element(),
                                source.label(),
                                self.providers.account_label(source),
                                self.providers.has_cookie(source),
                                self.providers
                                    .vault_notice()
                                    .filter(|_| source == OnlineSource::Netease),
                                actions,
                                &p,
                            ))
                            .when(showing_qr, |panel| {
                                panel
                                    .child(div().h(px(1.0)).bg(p.separator))
                                    .child(self.qr_panel(cx))
                            }),
                    )
                    .child(self.qishui_account_panel(cx)),
            )
            .child(
                v_flex()
                    .gap(px(12.0))
                    .child(group("导入 Cookie"))
                    .child(
                        account_card(&p)
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .child(format!(
                                        "粘贴{}的 Cookie，仅本次运行有效。",
                                        source.label()
                                    )),
                            )
                            .child(
                                Input::new(&self.cookie_inputs[source.index()])
                                    .h(px(30.0))
                                    .rounded(px(interface::RADIUS_SM))
                                    .bg(p.content)
                                    .content_type(InputContentType::Password),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .child(
                                        ui::push_button("apply-cookie", "应用 Cookie", true, cx)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.set_cookie(source, false, window, cx)
                                            })),
                                    )
                                    .child(
                                        ui::push_button("clear-cookie", "清除会话", false, cx)
                                            .text_color(p.error)
                                            .tooltip("退出当前平台账号并删除本地保存的登录；不影响本地音乐与播放队列")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.set_cookie(source, true, window, cx)
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px(px(4.0))
                            .text_size(px(12.0))
                            .text_color(p.secondary)
                            .child("扫码登录保存在本地数据目录，清除会话即删除。会员与版权限制仍由平台决定。"),
                    ),
            )
            .into_any_element()
    }

    fn toggle_liked(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(track) = self.displayed_tracks().get(index).cloned() else {
            return;
        };
        self.toggle_track_liked(track, cx);
    }

    fn toggle_track_liked(&mut self, mut track: Track, cx: &mut Context<Self>) {
        track.liked = !track.liked;
        if let Err(error) = self
            .library
            .update(cx, |library, cx| library.set_liked(&track, cx))
        {
            self.message = Some(error);
            cx.notify();
            return;
        }
        self.refresh_library_tracks(cx);
        for existing in self
            .online_results
            .iter_mut()
            .chain(self.search_page.tracks_mut())
        {
            if existing.same_song(&track) {
                existing.liked = track.liked;
            }
        }
        self.playback
            .update(cx, |core, cx| core.set_liked(&track, cx));
        cx.notify();
    }

    fn remove_local(&mut self, index: usize, expected: Arc<Vec<Track>>, cx: &mut Context<Self>) {
        let Some(mut track) = expected
            .get(index)
            .filter(|track| matches!(track.input, AudioInput::File(_)))
            .cloned()
        else {
            return;
        };
        match self
            .library
            .update(cx, |library, cx| library.remove(&expected, index, cx))
        {
            Ok(()) => {
                track.liked = false;
                self.playback
                    .update(cx, |core, cx| core.set_liked(&track, cx));
                self.refresh_library_tracks(cx);
                self.message = Some("已移出本机曲库；原文件与播放队列保留".into());
            }
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    fn import_kind(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        self.importing = true;
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_cancel = Some(cancel.clone());
        let navigation_sequence = self.search_sequence;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some(
                if folders {
                    "选择音乐文件夹（包含子目录）"
                } else {
                    "选择音频文件"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match selection.await {
                Ok(Ok(Some(paths))) => {
                    let imported = cx
                        .background_executor()
                        .spawn(async move {
                            if folders {
                                library::import_folders(paths, &cancel)
                            } else if cancel.load(Ordering::Relaxed) {
                                library::FolderImport {
                                    tracks: Vec::new(),
                                    skipped: 0,
                                    visited: 0,
                                    cancelled: true,
                                    limited: false,
                                }
                            } else {
                                let mut tracks = Vec::new();
                                let (_, skipped) = import_files(&mut tracks, paths);
                                library::FolderImport {
                                    tracks,
                                    skipped,
                                    visited: 0,
                                    cancelled: cancel.load(Ordering::Relaxed),
                                    limited: false,
                                }
                            }
                        })
                        .await;
                    Ok(Some(imported))
                }
                Ok(Ok(None)) => Ok(None),
                Ok(Err(error)) => Err(format!("无法打开文件选择器：{error}")),
                Err(error) => Err(format!("文件选择已中断：{error}")),
            };
            view.update(cx, |this, cx| {
                this.importing = false;
                this.import_cancel = None;
                match result {
                    Ok(Some(imported)) => {
                        let (added, skipped) = this.library.update(cx, |library, cx| {
                            library.add(imported.tracks, imported.skipped, cx)
                        });
                        this.refresh_library_tracks(cx);
                        if this.search_sequence == navigation_sequence {
                            this.select_filter(Filter::Local, cx);
                        }
                        this.message = Some(format!(
                            "{}已添加 {added} 首，跳过 {skipped} 项{}{}",
                            if imported.cancelled {
                                "已停止扫描；"
                            } else {
                                ""
                            },
                            if folders {
                                format!("，扫描 {} 项", imported.visited)
                            } else {
                                String::new()
                            },
                            if imported.limited {
                                "；达到扫描上限，请按子目录分批导入"
                            } else {
                                ""
                            }
                        ));
                    }
                    Ok(None) => {}
                    Err(error) => this.message = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn visible_tracks(&self, _cx: &App) -> &[usize] {
        &self.track_list.indices
    }

    fn rebuild_track_list(&mut self) {
        let tracks = self.displayed_tracks();
        let mut list = TrackList::default();
        match self.filter {
            Filter::Local => {
                let mut indices = tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| matches!(track.input, AudioInput::File(_)))
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                match self.track_sort {
                    TrackSort::Added => {}
                    TrackSort::Title => {
                        indices.sort_by_cached_key(|index| tracks[*index].title.to_lowercase())
                    }
                    TrackSort::Artist => indices.sort_by_cached_key(|index| {
                        (
                            tracks[*index].artist.to_lowercase(),
                            tracks[*index].title.to_lowercase(),
                        )
                    }),
                }
                for index in indices {
                    list.push(index, &tracks[index], true);
                }
            }
            Filter::Recent | Filter::Netease | Filter::Qq | Filter::Search => {
                for (index, track) in tracks.iter().enumerate() {
                    list.push(index, track, self.filter == Filter::Recent);
                }
            }
            Filter::Playlists | Filter::Collected => {}
        }
        self.track_list = list;
        self.track_list.current_row = self.find_current_row(0);
    }

    fn find_current_row(&self, start: usize) -> Option<usize> {
        let current = self.current_track()?;
        let tracks = self.displayed_tracks();
        self.track_list.indices[start..]
            .iter()
            .position(|&index| tracks[index].same_song(current))
            .map(|row| start + row)
    }

    /// 曲目行：52px 行加 2px 间距；悬停时底色淡入、序号换成播放三角、行内操作显形。
    /// 单击整行播放（沿用既有行为）；行内操作不冒泡。当前曲目以强调色与静态扬声器标记，
    /// 不做持续跳动，避免额外出帧。
    fn track_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let index = self.track_list.indices[row];
        let (number, text) = &self.track_list.labels[row];
        let track = &self.displayed_tracks()[index];
        let active = self
            .current_track()
            .is_some_and(|playing| playing.same_song(track));
        let key = ("track", index);
        // 菜单打开期间该行保持悬停外观。
        let hovered = self.home_hover == Some(key)
            || self
                .track_menu
                .as_ref()
                .is_some_and(|menu| menu.index == index);
        let reveal = |element: Control, id: &'static str, always: bool| {
            element.hover_motion((id, index), hovered, move |element, hover| {
                element.opacity(if always { 1.0 } else { hover })
            })
        };
        let index_cell = if active {
            div()
                .w(px(24.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                // 播放与暂停用不同图标，不只靠颜色。
                .child(
                    ui::glyph(
                        if self.playback_state.snapshot.playing {
                            "icons/volume-2.svg"
                        } else {
                            "glyphs/pause.svg"
                        },
                        14.0,
                    )
                    .text_color(p.accent),
                )
                .into_any_element()
        } else {
            div()
                .relative()
                .w(px(24.0))
                .h(px(16.0))
                .flex_shrink_0()
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child(number.clone())
                        .hover_motion(("track-number", index), hovered, |number, hover| {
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
                        .child(ui::glyph("glyphs/play.svg", 13.0).text_color(p.text))
                        .hover_motion(("track-glyph", index), hovered, |glyph, hover| {
                            glyph.opacity(hover)
                        }),
                )
                .into_any_element()
        };

        let row_view = h_flex()
            .id(key)
            .test_support()
            .relative()
            .w_full()
            .h(px(52.0))
            .px(px(12.0))
            .gap(px(12.0))
            .rounded(px(8.0))
            .cursor_pointer()
            // 当前曲目的底色是持续状态，与悬停蒙层叠加、互不覆盖。
            .when(active, |row| row.bg(p.selection))
            .on_hover(self.hover_listener(key, cx))
            .on_click(cx.listener(move |this, _, window, cx| this.play_track(index, window, cx)))
            // 右键打开与“更多”相同的菜单，锚定在指针位置。
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_track_menu(index, event.position, cx);
                }),
            )
            .child(self.veil(key, 8.0, p.hover, p.pressed))
            .child(index_cell)
            .child(self.cover(track.cover_url.as_deref(), track.color, 40.0, 6.0, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(relative(1.25))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active { p.accent } else { p.text })
                            .truncate()
                            .child(text.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(relative(1.25))
                            .text_color(p.secondary)
                            .truncate()
                            .child(text.subtitle.clone()),
                    ),
            )
            // 行内常驻预留三个按钮；加入队尾与本地文件操作在“更多”与右键菜单里。
            .child(reveal(
                ui::tinted_icon_button(
                    ("like", index),
                    if track.liked {
                        "interface/heart-filled.svg"
                    } else {
                        "interface/heart.svg"
                    },
                    15.0,
                    28.0,
                    track.liked.then_some(p.like),
                    cx,
                )
                .toggled(track.liked)
                .accessibility_label(if track.liked {
                    "取消本机喜欢"
                } else {
                    "加入本机喜欢"
                })
                .tooltip(if track.liked {
                    "取消本机喜欢"
                } else {
                    "加入本机喜欢"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_liked(index, cx);
                    cx.notify();
                })),
                "track-like",
                track.liked,
            ))
            .child(reveal(
                ui::icon_button(
                    ("play-next", index),
                    "icons/list-start.svg",
                    15.0,
                    28.0,
                    false,
                    cx,
                )
                .accessibility_label("下一首播放")
                .tooltip("下一首播放")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.enqueue_track(index, true, window, cx);
                })),
                "track-next",
                false,
            ))
            .child(reveal(
                ui::icon_button(
                    ("track-more", index),
                    "interface/more.svg",
                    15.0,
                    28.0,
                    false,
                    cx,
                )
                .accessibility_label("更多操作")
                .tooltip("更多")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_track_menu(index, window.mouse_position(), cx);
                })),
                "track-more",
                false,
            ))
            .child(
                div()
                    .w(px(44.0))
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .text_color(p.secondary)
                    .text_right()
                    .child(text.duration.clone()),
            );
        div()
            .h(px(54.0))
            .pb(px(2.0))
            .child(row_view)
            .into_any_element()
    }

    /// 用文字明度区分当前句与上下文，切句时保持每行的文字布局和命中区稳定。
    fn lyric_row(&self, index: usize, height: Pixels, cx: &mut Context<Self>) -> AnyElement {
        // 歌词页铺压暗的模糊封面，深浅外观都用白字。
        let p = ui::lyrics_palette(ui::palette(cx));
        let row = v_flex()
            .h(height)
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .gap(px(4.0))
            .justify_center()
            .overflow_hidden();
        if let Some(line) = self.lyrics.lines.get(index) {
            let key = ("lyric", index);
            let target = self.lyric_target(index);
            let hovered = target.is_some() && self.home_hover == Some(key);
            let distance = self.lyrics_current.map(|current| current.abs_diff(index));
            let emphasis = match distance {
                Some(0) => 1.0,
                _ if hovered => 0.88,
                _ if p.contrast => 0.80,
                None => 0.72,
                _ if self.lyrics_browsing => 0.72,
                Some(1) => 0.52,
                _ => 0.36,
            };
            // 翻译与音译随主句明度一起淡变，整体比主句再弱一档。
            let subtitle = p.text.opacity(0.78);
            // 当前句有逐字时间时，未唱满的字压暗，正在唱的字按进度渐亮。
            let unsung = match (distance, self.lyrics_clock) {
                (Some(0), Some(clock)) if !line.words.is_empty() => line.unsung(clock),
                _ => Vec::new(),
            };
            let text = if unsung.is_empty() {
                StyledText::new(line.text.clone())
            } else {
                StyledText::new(line.text.clone()).with_highlights(
                    unsung
                        .into_iter()
                        .map(|(range, lit)| (range, motion::karaoke_highlight(lit))),
                )
            };
            // 错峰跟随：整行（含命中区）相对列表滞后，不裁切行内文字。
            let lag = self
                .lyrics_frame
                .map_or(0.0, |now| self.lyrics_follow.lag(index, now));
            let row = row
                .id(key)
                .test_support()
                .relative()
                .when_some(target, |row, time| {
                    row.pr(px(68.0))
                        .rounded(px(10.0))
                        .cursor_pointer()
                        .on_hover(self.hover_listener(key, cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.seek_lyric(index, window, cx);
                        }))
                        .child(self.veil(key, 10.0, p.hover, p.pressed))
                        .child(
                            h_flex()
                                .absolute()
                                .right(px(12.0))
                                .top_0()
                                .bottom_0()
                                .gap(px(4.0))
                                .text_size(px(12.0))
                                .text_color(p.secondary)
                                .child(ui::glyph("glyphs/play.svg", 9.0).text_color(p.secondary))
                                .child(format_time(time))
                                .hover_motion(("lyric-time", index), hovered, |time, hover| {
                                    time.opacity(hover)
                                }),
                        )
                })
                .when(lag.abs() >= 0.1, |row| row.top(px(lag)))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(34.0))
                                .line_height(px(38.0))
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .line_clamp(2)
                                .child(text)
                                .slide_to(("lyric-fade", index), emphasis, move |text, lit| {
                                    text.text_color(p.text.opacity(lit.clamp(0.36, 1.0)))
                                }),
                        )
                        .when(
                            self.lyrics_translation && !line.translation.is_empty(),
                            |body| {
                                body.child(
                                    div()
                                        .id(("lyric-translation", index))
                                        .test_support()
                                        .flex_shrink_0()
                                        .text_size(px(15.0))
                                        .line_height(px(19.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .line_clamp(2)
                                        .child(line.translation.clone())
                                        .slide_to(
                                            ("lyric-translation-fade", index),
                                            emphasis,
                                            move |text, lit| {
                                                text.text_color(
                                                    subtitle.opacity(lit.clamp(0.36, 1.0)),
                                                )
                                            },
                                        ),
                                )
                            },
                        )
                        .when(
                            self.lyrics_romanization && !line.romanization.is_empty(),
                            |body| {
                                body.child(
                                    div()
                                        .id(("lyric-romanization", index))
                                        .test_support()
                                        .flex_shrink_0()
                                        .text_size(px(13.0))
                                        .line_height(px(16.0))
                                        .truncate()
                                        .child(line.romanization.clone())
                                        .slide_to(
                                            ("lyric-romanization-fade", index),
                                            emphasis,
                                            move |text, lit| {
                                                text.text_color(
                                                    subtitle.opacity(lit.clamp(0.36, 1.0)),
                                                )
                                            },
                                        ),
                                )
                            },
                        ),
                );
            // 外层占住虚拟列表的格子且不裁切，内层整行按滞后量移动。
            div().h(height).w_full().child(row).into_any_element()
        } else {
            row.child(
                div()
                    .text_size(px(15.0))
                    .line_height(px(16.0))
                    .text_color(p.secondary)
                    .line_clamp(5)
                    .child(self.lyrics.plain.get(index).cloned().unwrap_or_default()),
            )
            .into_any_element()
        }
    }

    fn lyrics_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        // 提示文字叠在模糊封面上；设置浮层仍随系统外观。
        let lp = ui::lyrics_palette(p);
        let has_translation = self
            .lyrics
            .lines
            .iter()
            .any(|line| !line.translation.is_empty());
        let has_romanization = self
            .lyrics
            .lines
            .iter()
            .any(|line| !line.romanization.is_empty());
        // 同一首歌的虚拟列表保持统一行高，切换翻译或音译时不会跳动滚动位置。
        let row_height = if self.lyrics.lines.is_empty() {
            px(100.0)
        } else {
            px(96.0
                + if has_translation { 42.0 } else { 0.0 }
                + if has_romanization { 20.0 } else { 0.0 })
        };
        let count = if self.lyrics.lines.is_empty() {
            self.lyrics.plain.len()
        } else {
            self.lyrics.lines.len()
        };
        let hint = |text: String| {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_size(px(14.0))
                .text_color(lp.secondary)
                .child(text)
        };
        let searchable = self
            .current_track()
            .is_some_and(|track| !matches!(track.input, AudioInput::Bundled(_)));
        let search_button = |cx: &mut Context<Self>| {
            ui::push_button("search-lyrics", "搜索歌词", false, cx)
                .icon(ui::icon("icons/search.svg").size(px(13.0)))
                .tooltip("在网易云、QQ 音乐、酷狗、汽水中搜索同一首歌的歌词")
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.lyrics_picker.open {
                        this.toggle_lyric_picker(window, cx);
                    }
                }))
        };
        // 收起后会丢弃过期回执，退场中的加载提示留到歌词页消失。
        let closing_while_loading =
            !self.lyrics_open && !self.lyrics_loaded && self.current_track().is_some();
        // 换用版本时继续显示当前歌词，只有本来就没有歌词时才显示读取提示。
        let content = if (self.lyrics_loading && self.lyrics.is_empty()) || closing_while_loading {
            hint("正在读取歌词…".into()).into_any_element()
        } else if let Some(error) = &self.lyrics_error {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(lp.secondary)
                        .child(error.clone()),
                )
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .child(
                            ui::push_button("retry-lyrics", "重试歌词", false, cx).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.lyrics_loaded = false;
                                    this.request_lyrics(window, cx);
                                }),
                            ),
                        )
                        .when(searchable, |row| row.child(search_button(cx))),
                )
                .into_any_element()
        } else if count == 0 {
            let text = match self.current_track() {
                None => "播放歌曲后即可查看歌词",
                Some(_) if self.lyrics.instrumental => "纯音乐，请欣赏",
                Some(track) if matches!(track.input, AudioInput::File(_)) => {
                    "没有同名 LRC，也未自动匹配到同一录音。可搜索歌词，或在音频旁放置同名 .lrc 文件。"
                }
                Some(_) => "暂无歌词，四个来源也未匹配到同一录音",
            };
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(
                    div()
                        .max_w(px(420.0))
                        .text_center()
                        .text_size(px(14.0))
                        .text_color(lp.secondary)
                        .child(text),
                )
                .when(searchable && !self.lyrics_picker.open, |column| {
                    column.child(search_button(cx))
                })
                .into_any_element()
        } else {
            let browsing = self.lyrics_browsing;
            div()
                .id("lyrics-scroll-zone")
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                // 滚轮/触控板手动浏览时暂停自动跟随，避免下一句把视线拽回去。
                .on_scroll(cx.listener(|this, _: &ScrollEvent, _, cx| {
                    if !this.lyrics.lines.is_empty() && !this.lyrics_browsing {
                        this.lyrics_browsing = true;
                        cx.notify();
                    }
                }))
                .child(
                    uniform_list(
                        "lyrics",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|index| this.lyric_row(index, row_height, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.lyrics_scroll)
                    .flex_1()
                    .h_full(),
                )
                .when(browsing, |zone| {
                    zone.child(
                        h_flex()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(px(8.0))
                            .justify_center()
                            .child(
                                div()
                                    .block_mouse_except_scroll()
                                    .child(ui::glass(
                                        ui::push_button("follow-lyrics", "回到当前句", false, cx)
                                            .icon(ui::icon("icons/locate-fixed.svg").size(px(13.0)))
                                            .tooltip("恢复歌词自动跟随")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.follow_lyrics(cx);
                                            })),
                                        &p,
                                        8.0,
                                    ))
                                    .rise_in("follow-lyrics-in"),
                            ),
                    )
                })
                .into_any_element()
        };
        let small = |id: &'static str, label: &'static str, cx: &App| {
            ui::push_button(id, label, false, cx)
                .h(px(26.0))
                .px(px(10.0))
                .text_size(px(12.0))
        };
        let toggle = |button: Control, on: bool| {
            button.when(on, |button| {
                button.bg(p.accent.opacity(0.16)).text_color(p.accent)
            })
        };
        v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(10.0))
            .when(self.lyrics_settings_open, |panel| {
                panel.child(
                    ui::popover(
                        h_flex().flex_wrap().gap(px(6.0)).p(px(8.0)).items_center(),
                        &p,
                    )
                    .child(
                        small("lyrics-later", "延后", cx)
                            .tooltip("歌词延后 0.25 秒")
                            .disabled(self.lyrics.lines.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.offset_lyrics(-250, cx))),
                    )
                    .child(
                        div()
                            .w(px(64.0))
                            .text_center()
                            .text_size(px(12.0))
                            .text_color(p.secondary)
                            .child(format!(
                                "{:+.2} 秒",
                                f64::from(self.lyrics_offset_ms) / 1000.0
                            )),
                    )
                    .child(
                        small("lyrics-earlier", "提前", cx)
                            .tooltip("歌词提前 0.25 秒")
                            .disabled(self.lyrics.lines.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.offset_lyrics(250, cx))),
                    )
                    .child(
                        small("lyrics-reset-offset", "重置偏移", cx)
                            .disabled(self.lyrics_offset_ms == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_offset_ms = 0;
                                this.sync_lyrics();
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(1.0)).h(px(18.0)).mx(px(4.0)).bg(p.separator))
                    .child(toggle(
                        small("lyrics-translation", "翻译", cx)
                            .toggled(self.lyrics_translation)
                            .disabled(!has_translation)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_translation = !this.lyrics_translation;
                                cx.notify();
                            })),
                        self.lyrics_translation && has_translation,
                    ))
                    .child(toggle(
                        small("lyrics-romanization", "音译", cx)
                            .toggled(self.lyrics_romanization)
                            .disabled(!has_romanization)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_romanization = !this.lyrics_romanization;
                                cx.notify();
                            })),
                        self.lyrics_romanization && has_romanization,
                    )),
                )
            })
            .child(content)
            .children(self.lyric_picker(window, cx))
            .when(
                self.lyrics_settings_open && !self.lyrics.lines.is_empty(),
                |panel| {
                    panel.child(div().text_size(px(12.0)).text_color(lp.secondary).child(
                        match self.lyrics.origin.as_ref() {
                            Some(origin) => format!(
                                "来源：{}{} · 点击歌词定位 · 正偏移表示提前",
                                origin.source.label(),
                                origin.matched.as_ref().map_or_else(String::new, |matched| {
                                    format!(
                                        "（{}：{matched}）",
                                        if origin.manual {
                                            "手动选择"
                                        } else {
                                            "自动匹配"
                                        }
                                    )
                                })
                            ),
                            None => "点击歌词定位 · 正偏移表示提前".into(),
                        },
                    ))
                },
            )
            .into_any_element()
    }

    /// 歌词版本面板：锚定在歌词页右上角的浮层。首项“自动选择”，其后按同录音评分列出各来源版本；
    /// 正在使用的项打勾，载入中与失败的项各有标记。点外部或按 Esc 收起，再次打开沿用本曲结果。
    fn lyric_picker(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let progress = motion::menu_presence(
            "lyric-picker",
            self.lyrics_open && self.lyrics_picker.open,
            window,
            cx,
        )?;
        let p = ui::palette(cx);
        let picker = &self.lyrics_picker;
        let loading = picker
            .sources
            .iter()
            .any(|(_, result)| matches!(result, SourceResult::Loading));
        let total: usize = picker
            .sources
            .iter()
            .map(|(_, result)| match result {
                SourceResult::Ready(found) => found.len(),
                _ => 0,
            })
            .sum();
        let mut found: Vec<&lyrics::Candidate> = picker
            .sources
            .iter()
            .filter(|(source, _)| picker.filter.is_none_or(|filter| filter == *source))
            .flat_map(|(_, result)| match result {
                SourceResult::Ready(found) => found.as_slice(),
                _ => &[],
            })
            .collect();
        found.sort_by_key(|candidate| candidate.sort_key());

        let chip = |id: ElementId, label: String, selected: bool, cx: &App| {
            ui::push_button(id, label, false, cx)
                .h(px(24.0))
                .px(px(9.0))
                .rounded(px(12.0))
                .text_size(px(12.0))
                .toggled(selected)
                .when(selected, |chip| {
                    chip.bg(p.accent.opacity(0.16)).text_color(p.accent)
                })
        };
        let mut chips = vec![
            chip(
                "lyric-filter-all".into(),
                format!("全部 {total}"),
                picker.filter.is_none(),
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.lyrics_picker.filter = None;
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .into_any_element(),
        ];
        for (index, (source, result)) in picker.sources.iter().enumerate() {
            let source = *source;
            let selected = picker.filter == Some(source);
            let (label, tooltip) = match result {
                SourceResult::Loading => (format!("{} …", source.label()), "正在搜索".to_string()),
                SourceResult::Ready(found) => (
                    format!("{} {}", source.label(), found.len()),
                    format!("只看{}的版本", source.label()),
                ),
                SourceResult::Failed(error) => (format!("{} 失败", source.label()), error.clone()),
            };
            let failed = matches!(result, SourceResult::Failed(_));
            let chip = chip(("lyric-filter", index).into(), label, selected, cx)
                .when(failed && !selected, |chip| chip.text_color(p.warning))
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.lyrics_picker.filter = Some(source);
                    window.focus(&this.focus, cx);
                    cx.notify();
                }));
            // 搜索中的来源轻微呼吸，与结果数、失败一眼区分，且不改变标签宽度。
            chips.push(if matches!(result, SourceResult::Loading) {
                chip.pulse(("lyric-filter-loading", index))
                    .into_any_element()
            } else {
                chip.into_any_element()
            });
        }

        let origin = self.lyrics.origin.as_ref();
        let auto_subtitle = match origin {
            Some(origin) if self.lyrics_choice.is_none() => match &origin.matched {
                Some(matched) => format!("正在使用 {} · {matched}", origin.source.label()),
                None if origin.source == lyrics::LyricSource::Local => {
                    "正在使用同名 LRC".to_string()
                }
                None => format!("正在使用本曲的{}歌词", origin.source.label()),
            },
            _ => "本曲来源优先，没有歌词时匹配同一录音".to_string(),
        };
        let track_duration = self.current_track().and_then(|track| track.duration);
        let mut rows = vec![self.lyric_pick_row(
            "lyric-version-auto".into(),
            LyricPick::Auto,
            "自动选择".into(),
            auto_subtitle,
            None,
            cx,
        )];
        for (index, candidate) in found.iter().enumerate() {
            let (badge, tone) = match candidate.score {
                Some(score) if score >= lyrics::MATCH_THRESHOLD => ("匹配度高", p.accent),
                Some(_) => ("可能相同", p.secondary),
                None => ("版本不同", p.warning),
            };
            let duration = match (candidate.duration, track_duration) {
                (Some(own), Some(track)) => {
                    let delta = own.as_secs_f64() - track.as_secs_f64();
                    // 相差很大时“版本不同”已足够说明，只为接近的时长标出差值。
                    if delta.abs() < 0.1 || delta.abs() >= 10.0 {
                        format_time(own)
                    } else {
                        format!("{} ({delta:+.1}s)", format_time(own))
                    }
                }
                (Some(own), None) => format_time(own),
                (None, _) => "--:--".into(),
            };
            let mut subtitle = if candidate.artist.is_empty() {
                candidate.source.label().to_string()
            } else {
                format!("{} · {}", candidate.artist, candidate.source.label())
            };
            if self.lyrics_choice.is_none() && origin.is_some_and(|origin| origin.uses(candidate)) {
                subtitle.push_str(" · 自动选用中");
            }
            let format = if origin.is_some_and(|origin| origin.uses(candidate)) {
                self.lyrics.format_label()
            } else {
                picker
                    .formats
                    .iter()
                    .find(|(known, _)| known.same(candidate))
                    .map_or("格式待确认", |(_, format)| *format)
            };
            subtitle.push_str(&format!(" · {format}"));
            rows.push(self.lyric_pick_row(
                ("lyric-version", index).into(),
                LyricPick::Version((*candidate).clone()),
                candidate.title.clone(),
                subtitle,
                Some((duration, badge, tone)),
                cx,
            ));
        }
        let note = |text: String, pulse: bool| {
            let line = div()
                .py(px(10.0))
                .text_center()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text);
            if pulse {
                line.pulse("lyric-versions-searching").into_any_element()
            } else {
                line.into_any_element()
            }
        };
        let filtered_failure = picker.filter.and_then(|filter| {
            picker
                .sources
                .iter()
                .find_map(|(source, result)| match result {
                    SourceResult::Failed(error) if *source == filter => Some(error.clone()),
                    _ => None,
                })
        });
        let filtered_loading = picker.filter.is_some_and(|filter| {
            picker.sources.iter().any(|(source, result)| {
                *source == filter && matches!(result, SourceResult::Loading)
            })
        });
        let status = if let Some(error) = filtered_failure {
            Some(note(error, false))
        } else if found.is_empty() && (loading && picker.filter.is_none() || filtered_loading) {
            Some(note("正在网易云、QQ 音乐、酷狗、汽水中搜索…".into(), true))
        } else if found.is_empty() {
            Some(note("没有找到其他版本".into(), false))
        } else if loading && picker.filter.is_none() {
            Some(note("其余来源仍在搜索…".into(), true))
        } else {
            None
        };

        let header = h_flex()
            .w_full()
            .flex_shrink_0()
            .gap(px(4.0))
            .pl(px(4.0))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child("选择歌词"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.secondary)
                            .child("点选仅预览 · 点击“使用这份歌词”后生效"),
                    ),
            )
            .child(
                ui::icon_button(
                    "lyric-versions-refresh",
                    "icons/refresh-cw.svg",
                    14.0,
                    28.0,
                    false,
                    cx,
                )
                .accessibility_label("重新搜索")
                .tooltip("重新搜索四个来源")
                .disabled(loading)
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.search_lyric_versions(window, cx);
                })),
            )
            .child(
                ui::icon_button(
                    "lyric-versions-close",
                    "icons/close.svg",
                    14.0,
                    28.0,
                    false,
                    cx,
                )
                .accessibility_label("关闭歌词版本")
                .tooltip("关闭 · Esc")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_lyric_picker(window, cx);
                })),
            );
        let panel = ui::popover(
            v_flex()
                .id("lyric-picker")
                .test_support()
                .occlude()
                .w(px(480.0))
                .max_h(window.viewport_size().height - px(72.0))
                .p(px(12.0))
                .gap(px(10.0)),
            &p,
        )
        .child(header)
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(6.0))
                .px(px(2.0))
                .children(chips),
        )
        .child(div().h(px(1.0)).mx(px(2.0)).bg(p.separator))
        .child(
            v_flex()
                .id("lyric-versions")
                .min_h_0()
                .max_h(px(if picker.preview.is_some() {
                    180.0
                } else {
                    300.0
                }))
                .overflow_y_scroll()
                .gap(px(2.0))
                .children(rows)
                .children(status),
        )
        .child(self.lyric_preview_panel(cx))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(p.secondary)
                .child("格式以实际歌词为准；选择仅对本次播放有效"),
        );
        Some(
            deferred(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .child(motion::menu_frame(panel, progress)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn lyric_preview_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let Some(preview) = &self.lyrics_picker.preview else {
            return div().into_any_element();
        };
        let candidate = preview.candidate.clone();
        let mut panel = v_flex()
            .id("lyric-preview")
            .test_support()
            .flex_shrink_0()
            .gap(px(8.0))
            .pt(px(10.0))
            .border_t_1()
            .border_color(p.separator);
        match &preview.result {
            None => {
                panel = panel.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child("正在读取预览，当前歌词继续显示…"),
                );
            }
            Some(Err(error)) => {
                panel = panel
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.warning)
                            .child(format!("无法预览：{error}")),
                    )
                    .child(
                        ui::push_button("retry-lyric-preview", "重试预览", false, cx).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.preview_lyrics(candidate.clone(), window, cx);
                            }),
                        ),
                    );
            }
            Some(Ok(lyrics)) => {
                let worded = lyrics.format_label() == "逐字";
                let description = if worded {
                    "含逐字时间，播放时逐字点亮"
                } else {
                    "这份歌词没有逐字时间，可选择其他版本"
                };
                panel = panel.child(
                    h_flex()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(format!("{}歌词预览", lyrics.format_label())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(p.secondary)
                                .child(format!(
                                    "{} · {}",
                                    candidate.title,
                                    candidate.source.label()
                                )),
                        ),
                );
                let snippets: Vec<String> = if lyrics.lines.is_empty() {
                    lyrics.plain.iter().take(2).cloned().collect()
                } else {
                    lyrics
                        .lines
                        .iter()
                        .take(2)
                        .map(|line| line.text.clone())
                        .collect()
                };
                panel = panel
                    .child(
                        v_flex()
                            .gap(px(3.0))
                            .children(snippets.into_iter().map(|line| {
                                div()
                                    .truncate()
                                    .text_size(px(14.0))
                                    .text_color(p.text)
                                    .child(line)
                            })),
                    )
                    .child(
                        h_flex()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.0))
                                    .text_color(p.secondary)
                                    .child(description),
                            )
                            .child(
                                ui::push_button("use-lyric-preview", "使用这份歌词", false, cx)
                                    .bg(p.accent.opacity(0.18))
                                    .foreground(p.accent)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.use_lyric_preview(window, cx);
                                    })),
                            ),
                    );
            }
        }
        panel.into_any_element()
    }

    /// 歌词版本面板中的一行：前导标记区分正在使用 / 载入中 / 失败，悬停与按下由按钮外壳提供。
    fn lyric_pick_row(
        &self,
        id: ElementId,
        pick: LyricPick,
        title: String,
        subtitle: String,
        trailing: Option<(String, &'static str, Hsla)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let current = self.lyric_pick_is_current(&pick);
        let preview = self.lyrics_picker.preview.as_ref().filter(|preview| {
            matches!(&pick, LyricPick::Version(candidate) if candidate.same(&preview.candidate))
        });
        let inspecting = preview.is_some();
        let pending = preview.is_some_and(|preview| preview.result.is_none())
            || self
                .lyrics_pending
                .as_ref()
                .is_some_and(|pending| pending.same(&pick));
        let failure = preview
            .and_then(|preview| match &preview.result {
                Some(Err(error)) => Some(error.clone()),
                _ => None,
            })
            .or_else(|| {
                self.lyrics_picker
                    .failure
                    .as_ref()
                    .filter(|(failed, _)| failed.same(&pick))
                    .map(|(_, error)| error.clone())
            });
        let leading = if pending {
            div()
                .child(
                    ui::icon("icons/loader.svg")
                        .size(px(14.0))
                        .text_color(p.secondary),
                )
                .pulse("lyric-pick-pending")
                .into_any_element()
        } else if failure.is_some() {
            ui::icon("icons/triangle-alert.svg")
                .size(px(14.0))
                .text_color(p.warning)
                .into_any_element()
        } else if current {
            Icon::new(IconName::Check)
                .size(px(14.0))
                .text_color(p.accent)
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let (subtitle, subtitle_color) = match (&failure, pending) {
            (_, true) => ("正在读取歌词与逐字时间…".to_string(), p.secondary),
            (Some(error), false) => (format!("读取失败：{error}"), p.warning),
            _ if current => (format!("{subtitle} · 使用中"), p.secondary),
            _ if inspecting => (format!("{subtitle} · 预览未应用"), p.secondary),
            _ => (subtitle, p.secondary),
        };
        let label = format!(
            "{title}，{subtitle}{}",
            if current {
                "，正在使用"
            } else if matches!(&pick, LyricPick::Auto) {
                "，恢复自动选择"
            } else {
                "，点击预览"
            }
        );
        Control::new(id, cx)
            .w_full()
            .h(px(56.0))
            .px(px(10.0))
            .rounded(px(10.0))
            .justify_start()
            .toggled(current || inspecting)
            .when(current || inspecting, |row| row.bg(p.accent.opacity(0.12)))
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| match &pick {
                LyricPick::Auto => this.pick_lyrics(pick.clone(), window, cx),
                LyricPick::Version(candidate) if !current => {
                    this.preview_lyrics(candidate.clone(), window, cx);
                }
                LyricPick::Version(_) => {}
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(16.0))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child(leading),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if current { p.accent } else { p.text })
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(subtitle_color)
                                    .child(subtitle),
                            ),
                    )
                    .when_some(trailing, |row, (duration, badge, tone)| {
                        row.child(
                            v_flex()
                                .flex_shrink_0()
                                .items_end()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(p.secondary)
                                        .child(duration),
                                )
                                .child(div().text_size(px(11.0)).text_color(tone).child(badge)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// 听歌台展开后的可编辑队列列表；表头与“清空并停止”在听歌台里。
    fn queue_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let count = self.playback_state.queue.len();
        if count == 0 {
            return v_flex()
                .id("queue-panel")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(ui::glyph("icons/list-music.svg", 24.0).text_color(p.tertiary))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child("队列为空，可从歌曲列表加入"),
                )
                .into_any_element();
        }
        v_flex()
            .id("queue-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .mx(px(-6.0))
            .child(
                uniform_list(
                    "queue-items",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.queue_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.queue_scroll)
                .flex_1()
                .h_full(),
            )
            .into_any_element()
    }

    fn set_queue_open(&mut self, open: bool) {
        self.queue_open = open;
        // 收起期间若队列未变，重新展开时直接复用。
        if open && self.queue_rows.is_empty() {
            self.queue_rows = Self::queue_row_text(&self.playback_state);
        }
    }

    fn queue_row_text(state: &PlaybackState) -> Vec<TrackRowText> {
        state
            .queue
            .iter()
            .map(|track| TrackRowText::new(track, true))
            .collect()
    }

    /// 队列行：左侧手柄拖动排序（按队列位置提交，重复曲目不混淆），封面与文字单击播放该位置。
    /// 右侧静止时只显示时长，悬停才换成上移/下移/移除，歌名因此不被常驻按钮截断。
    /// 拖到目标行时显示落点底色，拖出队列松开即取消。
    fn queue_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = &self.playback_state.queue[index];
        let text = &self.queue_rows[index];
        let queue = self.playback_state.queue.clone();
        let session = self.playback_state.session;
        let active = self.playback_state.current == Some(index);
        let play_queue = queue.clone();
        let key = ("queue-row", index);
        let hovered = self.home_hover == Some(key);
        let trailing = if hovered {
            let mut actions = h_flex().flex_shrink_0();
            for (id, icon, label, action, disabled) in [
                (
                    "queue-up",
                    "icons/chevron-up.svg",
                    "上移",
                    QueueAction::MoveUp,
                    index == 0,
                ),
                (
                    "queue-down",
                    "icons/chevron-down.svg",
                    "下移",
                    QueueAction::MoveDown,
                    index + 1 == queue.len(),
                ),
                (
                    "queue-remove",
                    "icons/close.svg",
                    "移出队列",
                    QueueAction::Remove,
                    false,
                ),
            ] {
                let queue = queue.clone();
                actions = actions.child(
                    ui::icon_button((id, index), icon, 13.0, 26.0, false, cx)
                        .accessibility_label(label)
                        .tooltip(label)
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_queue(action, index, queue.clone(), session, window, cx)
                        })),
                );
            }
            actions.fade_in(("queue-actions", index)).into_any_element()
        } else {
            div()
                .flex_shrink_0()
                .pr(px(6.0))
                .text_size(px(11.0))
                .text_color(p.secondary)
                .child(text.duration.clone())
                .into_any_element()
        };
        // 封面上的标记：当前项为静态扬声器，其余悬停时淡入播放三角，都是“点这里”的同一语法。
        let cover_mark = v_flex()
            .absolute()
            .inset_0()
            .rounded(px(6.0))
            .items_center()
            .justify_center()
            .bg(p.scrim)
            .child(
                ui::glyph(
                    if active {
                        "icons/volume-2.svg"
                    } else {
                        "glyphs/play.svg"
                    },
                    14.0,
                )
                .text_color(rgb(0xffffff)),
            )
            .hover_motion(
                ("queue-cover-mark", index),
                hovered || active,
                |mark, hover| mark.opacity(hover),
            );
        div()
            .h(px(54.0))
            .pb(px(2.0))
            .child(
                h_flex()
                    .id(key)
                    .test_support()
                    .relative()
                    .h(px(52.0))
                    .w_full()
                    .pr(px(4.0))
                    .gap(px(4.0))
                    .rounded(px(interface::RADIUS_SM))
                    .when(active, |row| row.bg(p.selection))
                    .on_hover(self.hover_listener(key, cx))
                    // 落点线：向下拖时落在目标行之后（底边），向上拖时落在之前（顶边）；拖回原位不画线。
                    .drag_over::<QueueDrag>(move |style, payload, _, _| {
                        if payload.index == index {
                            return style.bg(p.hover);
                        }
                        let edge = if payload.index < index { -2.0 } else { 2.0 };
                        style
                            .bg(p.accent.opacity(0.10))
                            .shadow(vec![BoxShadow::new(px(0.0), px(edge), p.accent).inset()])
                    })
                    .on_drop(cx.listener(move |this, payload: &QueueDrag, window, cx| {
                        let result = this.playback.update(cx, |core, cx| {
                            core.move_queued(
                                payload.session,
                                &payload.queue,
                                payload.index,
                                index,
                                cx,
                            )
                        });
                        this.acknowledge(result, window, cx);
                    }))
                    .when(!active, |row| {
                        row.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(interface::RADIUS_SM))
                                .hover_surface(("queue-veil", index), hovered, p.hover),
                        )
                    })
                    .child(
                        div()
                            .id(("queue-drag", index))
                            .test_support()
                            .h_full()
                            .w(px(18.0))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .cursor(CursorStyle::OpenHand)
                            .active(move |handle| handle.bg(p.pressed))
                            .on_drag(
                                QueueDrag {
                                    queue: queue.clone(),
                                    session,
                                    index,
                                },
                                |payload, _, _, cx| cx.new(|_| payload.clone()),
                            )
                            // 静止时手柄很淡，行悬停时提亮，提示这一行可以拖动。
                            .child(ui::glyph("icons/grip-vertical.svg", 13.0).hover_motion(
                                ("queue-grip", index),
                                hovered,
                                move |grip, amount| {
                                    grip.text_color(motion::lerp_color(
                                        p.tertiary.opacity(0.5),
                                        p.secondary,
                                        amount,
                                    ))
                                },
                            )),
                    )
                    .child(
                        h_flex()
                            .id(("queue-play", index))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .active(|zone| zone.opacity(0.7))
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
                            .child(
                                div()
                                    .relative()
                                    .size(px(36.0))
                                    .flex_shrink_0()
                                    .child(self.cover(
                                        track.cover_url.as_deref(),
                                        track.color,
                                        36.0,
                                        6.0,
                                        cx,
                                    ))
                                    .child(cover_mark),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(if active {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(if active { p.accent } else { p.text })
                                            .truncate()
                                            .child(text.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(p.secondary)
                                            .truncate()
                                            .child(text.subtitle.clone()),
                                    ),
                            ),
                    )
                    .child(trailing),
            )
            .into_any_element()
    }
}

impl Render for MusicDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let perf = self.perf.clone();
        if let Some(perf) = &perf {
            perf.borrow_mut().begin_frame();
        }
        if window.is_visible() {
            if self.playback_needs_sync {
                self.receive_playback(window, cx);
            }
            self.request_lyrics(window, cx);
            self.sync_lyrics();
            self.ensure_search(window, cx);
            self.ensure_library_shelf(cx);
            self.ensure_netease_likes(window, cx);
            self.sync_list_scroll();
            // 焦点丢失时快捷键派发不到主视图，这里兜底交还。
            if window.focused(cx).is_none() {
                window.focus(&self.focus, cx);
            }
        }
        self.ensure_home(window, cx);
        let shell = self.shell(window, cx);
        match perf {
            Some(perf) => div()
                .size_full()
                .relative()
                .child(shell)
                .children(perf::overlay(&perf))
                .into_any_element(),
            None => shell,
        }
    }
}

fn open_main_window(cx: &mut App) {
    AppServices::ensure(cx);
    if let Some(handle) = cx.windows().into_iter().next() {
        handle
            .update(cx, |_, window, _| window.activate_window())
            .ok();
        cx.activate(true);
        return;
    }
    let bounds = Bounds::centered(None, size(px(1536.0), px(864.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(960.0), px(540.0))),
        titlebar: Some(TitlebarOptions {
            title: Some("Simple Music".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(16.0), px(14.0))),
        }),
        // 听歌时常在别的应用里看歌词：窗口不在前台也按显示器刷新率出动画帧，
        // 否则切句跟随被限到 30 帧会明显卡顿。帧只在动画进行时请求，空闲时不增加开销。
        inactive_frame_interval: None,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| MusicDemo::new(window, cx))
    })
    .expect("无法创建播放器窗口");
    cx.activate(true);
}

/// 账号页的分组卡：填充底、圆角 16、内边距 16。
fn account_card(p: &ui::Palette) -> Div {
    v_flex()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(interface::RADIUS_LG))
        .bg(p.fill)
}

/// 账号行：标识、名称、带状态点的状态行与可选提醒，操作靠右。各平台同一结构；
/// 登录与否由状态点与文字共同表达。
fn account_row(
    mark: AnyElement,
    name: impl Into<SharedString>,
    status: String,
    signed_in: bool,
    warning: Option<String>,
    actions: Div,
    p: &ui::Palette,
) -> Div {
    h_flex()
        .justify_between()
        .gap(px(12.0))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(12.0))
                .child(
                    div()
                        .size(px(36.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(interface::RADIUS_SM))
                        .bg(p.content)
                        .child(mark),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .truncate()
                                .child(name.into()),
                        )
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(if signed_in { p.accent } else { p.tertiary }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(p.secondary)
                                        .child(status),
                                ),
                        )
                        .children(warning.map(|warning| {
                            div()
                                .text_size(px(12.0))
                                .text_color(p.warning)
                                .child(warning)
                        })),
                ),
        )
        .child(actions)
}

// 扫码登录保存在数据目录的独立文件；读盘与平台核验放在后台，恢复和核验后各刷新一次窗口。
fn restore_saved_login(cx: &mut App) {
    let Ok(dir) = storage::data_dir() else {
        return;
    };
    let providers = cx.global::<AppServices>().providers.clone();
    let netease = dir.join("netease-session.json");
    // 旧调试版写在 netease-session.dev.json：新文件不存在时沿用，避免已登录用户重新扫码。
    let legacy = dir.join("netease-session.dev.json");
    if !netease.exists() && legacy.is_file() {
        let _ = std::fs::rename(&legacy, &netease);
    }
    providers.enable_vault(Arc::new(providers::FileVault(netease)));
    providers
        .qishui
        .enable_store(dir.join("qishui-session.json"));
    let background = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let restored = background
            .spawn({
                let providers = providers.clone();
                async move { (providers.restore_saved(), providers.qishui.restore()) }
            })
            .await;
        cx.update(|cx| cx.refresh_windows());
        let (netease, qishui) = restored;
        let netease = netease.ok().flatten().map(|(_, epoch)| epoch);
        let qishui = qishui.then_some(());
        if netease.is_some() || qishui.is_some() {
            let _ = io_pool::run(move || {
                if let Some(epoch) = netease {
                    let _ = providers.verify_restored(epoch);
                }
                if qishui.is_some() {
                    providers.qishui.verify_restored();
                }
            })
            .await;
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

fn quit_app(cx: &mut App) {
    // 等待登录文件的保存/删除落地，避免“清除会话后立刻退出”在重启时恢复旧登录。
    let providers = &cx.global::<AppServices>().providers;
    providers.vault_flush(Duration::from_secs(2));
    providers.qishui.flush(Duration::from_secs(1));
    persistence::Persistence::quit(cx)
}

fn main() {
    let startup = storage::Startup::load_default();
    let app = gpui_kit::application().with_assets(ui::Assets);
    app.on_reopen(open_main_window);
    app.run(|cx| {
        gpui_kit::init(cx);
        AppServices::install_storage(startup, cx);
        ui::init_theme(cx);
        restore_saved_login(cx);
        cx.on_action(|_: &Quit, cx| quit_app(cx));
        cx.set_global(perf::Switch::from_env());
        cx.on_action(|_: &TogglePerfMonitor, cx| perf::toggle(cx));
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("cmd-alt-shift-m", TogglePerfMonitor, None),
            KeyBinding::new("ctrl-alt-shift-m", TogglePerfMonitor, None),
            KeyBinding::new("cmd-f", FocusSearch, None),
            KeyBinding::new("ctrl-f", FocusSearch, None),
        ]);
        shortcuts::bind(cx);
        shortcuts::set_menus(cx);
        #[cfg(target_os = "macos")]
        system_media::install(cx);
        // macOS 关闭窗口后由 Dock 重新打开；其他平台待托盘实现后再改变退出策略。
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                persistence::Persistence::quit(cx);
            }
        })
        .detach();
        open_main_window(cx);
    });
}

#[cfg(test)]
mod ui_tests {
    use super::{Filter, MusicDemo};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

    #[gpui_kit::test]
    fn home_preview_is_bounded_and_player_controls_stay_centered(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for dimensions in [(1536.0, 864.0), (960.0, 540.0)] {
            let (handle, view) = cx.update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(dimensions.0), px(dimensions.1)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
                )
                .unwrap()
            });
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, _| {
                    let source = crate::OnlineSource::Netease;
                    view.providers
                        .set_cookie(source, "MUSIC_U=fixture")
                        .unwrap();
                    view.home_feed.key = Some((source, view.providers.epoch(source)));
                    view.home_feed.recommendations.shown = Some(
                        (0..100)
                            .map(|index| crate::providers::DiscoveryPlaylist {
                                source,
                                id: index.to_string(),
                                title: "用于检查卡片两行换行的完整歌单名称".into(),
                                creator: String::new(),
                                cover_url: None,
                                count: Some(10),
                            })
                            .collect(),
                    );
                });
                window.render_frame(cx);
                // 封面卡高度只随卡宽变化，长标题只换行到两行，不撑高网格；预览限两行。
                let tile = window.find(("recommend", 0usize)).bounds().size;
                assert_eq!(
                    tile.height,
                    px(crate::interface::card_height(f32::from(tile.width)))
                );
                let columns: usize = if dimensions.0 > 1000.0 { 7 } else { 4 };
                assert!(window.try_find(("recommend", columns * 2 - 1)).is_some());
                assert!(window.try_find(("recommend", columns * 2)).is_none());
                let last = window.find(("recommend", columns - 1)).bounds();
                let first = window.find(("recommend", 0usize)).bounds();
                assert_eq!(last.origin.y, first.origin.y);
                assert!(window.find(("recommend", columns)).bounds().origin.y > first.origin.y);
                assert!(window.try_find("home-all-playlists").is_none());
                let play = window.find("play-pause").bounds();
                let progress = window
                    .within("progress-line")
                    .find("slider-bar-container")
                    .bounds();
                assert!((f32::from(play.center().x - progress.center().x)).abs() <= 2.0);
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                view.update(cx, |view, cx| {
                    view.home_cancel = Some(cancel.clone());
                    view.select_filter(Filter::Qq, cx);
                });
                window.render_frame(cx);
                assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
                assert!(view.read(cx).home_cancel.is_none());
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn home_sections_land_before_radar_and_keep_visible_order(cx: &mut TestAppContext) {
        use crate::{
            OnlineSource,
            domain::NeteaseSongId,
            interface::{HomeDaily, HomeReply},
            library::{AudioInput, OnlineTrack, demo_tracks},
            providers::DiscoveryPlaylist,
        };
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        // 这里核对的是布局不被后到的回执推移；分区的入场位移会在途中改变卡片位置，先关掉。
        // 窗口创建时会按系统偏好重设，所以放在打开窗口之后。
        cx.update(|cx| cx.set_reduce_motion(true));
        cx.update_window(handle, |_, window, cx| {
            let source = OnlineSource::Netease;
            let (epoch, batch) = view.update(cx, |this, cx| {
                this.providers
                    .set_cookie(source, "MUSIC_U=fixture")
                    .unwrap();
                this.select_filter(Filter::Netease, cx);
                this.ensure_home(window, cx);
                (
                    this.providers.epoch(source),
                    this.home_cancel.clone().unwrap(),
                )
            });
            let playlists = |id: &str| {
                HomeReply::Recommendations(Ok((0..12)
                    .map(|index| DiscoveryPlaylist {
                        source,
                        id: if index == 0 {
                            id.into()
                        } else {
                            format!("{id}{index}")
                        },
                        title: id.into(),
                        creator: String::new(),
                        cover_url: None,
                        count: None,
                    })
                    .collect()))
            };
            let mut track = demo_tracks().remove(0);
            track.input = AudioInput::Online(OnlineTrack::Netease {
                song_id: NeteaseSongId::parse("123").unwrap(),
            });
            view.update(cx, |this, _| {
                assert!(this.accept_home_reply(source, epoch, &batch, playlists("1")));
            });
            window.render_frame(cx);
            view.read(cx)
                .home_feed
                .scroll
                .set_offset(gpui_kit::point(px(0.0), px(-30.0)));
            window.render_frame(cx);
            let scrolled = view.read(cx).home_feed.scroll.offset();
            assert!(scrolled.y < px(0.0));
            let original = window.find(("recommend", 0usize)).bounds();
            view.update(cx, |this, _| {
                let items = ["2", "3"].map(|id| DiscoveryPlaylist {
                    source,
                    id: id.into(),
                    title: id.into(),
                    creator: String::new(),
                    cover_url: None,
                    count: None,
                });
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Recommendations(Ok(items.into()))
                ));
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Daily(Ok(HomeDaily {
                        title: "每日推荐".into(),
                        tracks: vec![track.clone()],
                        skipped: 0,
                    }))
                ));
                assert!(this.playback_state.queue.is_empty());
            });
            window.render_frame(cx);
            assert_eq!(window.find(("recommend", 0usize)).bounds(), original);
            assert!(window.try_find(("recommend", 1usize)).is_some());
            view.update(cx, |this, _| {
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Radar(Err("测试超时".into()))
                ));
                this.home_cancel = None;
            });
            window.render_frame(cx);
            assert_eq!(window.find(("recommend", 0usize)).bounds(), original);
            window.click("home-refresh", cx);
            let refresh = view.update(cx, |this, _| {
                let refresh = this.home_cancel.clone().unwrap();
                assert!(!this.accept_home_reply(source, epoch, &batch, playlists("3")));
                assert!(this.accept_home_reply(source, epoch, &refresh, playlists("4")));
                assert_eq!(
                    this.home_feed.recommendations.shown.as_ref().unwrap()[0].id,
                    "1"
                );
                refresh
            });
            window.render_frame(cx);
            assert_eq!(view.read(cx).home_feed.scroll.offset(), scrolled);
            assert_eq!(window.find(("recommend", 0usize)).bounds(), original);
            window.click(("discovery", 0usize), cx);
            window.render_frame(cx);
            window.find("play-all");
            assert_eq!(view.read(cx).online_results.len(), 1);
            assert!(view.read(cx).playback_state.queue.is_empty());
            window.click("enqueue-all", cx);
            assert!(view.read(cx).playback.read(cx).state().queue[0].same_song(&track));
            view.update(cx, |this, cx| {
                this.select_filter(Filter::Netease, cx);
                this.ensure_home(window, cx);
                assert_eq!(
                    this.home_feed.recommendations.shown.as_ref().unwrap()[0].id,
                    "4"
                );
                assert!(!this.accept_home_reply(source, epoch, &refresh, playlists("5")));
                this.providers.clear_cookie(source);
                this.ensure_home(window, cx);
                assert!(this.home_feed.recommendations.shown.is_none());
                assert!(!this.accept_home_reply(source, epoch, &refresh, playlists("6")));
            });
            window.render_frame(cx);
            assert!(window.try_find(("recommend", 0usize)).is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn public_discovery_is_available_to_guests_and_browsing_preserves_queue(
        cx: &mut TestAppContext,
    ) {
        use crate::{
            OnlineSource,
            domain::NeteaseSongId,
            interface::{HomeDaily, HomeReply},
            library::{AudioInput, OnlineTrack, demo_tracks},
            providers::DiscoveryPlaylist,
        };
        cx.update(gpui_kit::init);
        for dimensions in [(960.0, 540.0), (1536.0, 864.0)] {
            let (handle, view) = cx.update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(dimensions.0), px(dimensions.1)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
                )
                .unwrap()
            });
            cx.update_window(handle, |_, window, cx| {
                let source = OnlineSource::Netease;
                let original_queue = view.read(cx).playback.read(cx).state().queue.clone();
                let (epoch, batch) = view.update(cx, |this, cx| {
                    this.select_filter(Filter::Netease, cx);
                    this.ensure_home(window, cx);
                    assert!(!this.providers.has_cookie(source));
                    (
                        this.providers.epoch(source),
                        this.home_cancel.clone().unwrap(),
                    )
                });
                let mut track = demo_tracks().remove(0);
                track.input = AudioInput::Online(OnlineTrack::Netease {
                    song_id: NeteaseSongId::parse("123").unwrap(),
                });
                view.update(cx, |this, _| {
                    assert!(this.accept_home_reply(
                        source,
                        epoch,
                        &batch,
                        HomeReply::Charts(Ok(vec![DiscoveryPlaylist {
                            source,
                            id: "123".into(),
                            title: "用于检查完整长名称的网易云榜单".into(),
                            creator: String::new(),
                            cover_url: None,
                            count: Some(100)
                        }]))
                    ));
                    assert!(this.accept_home_reply(
                        source,
                        epoch,
                        &batch,
                        HomeReply::NewSongs(Ok(HomeDaily {
                            title: "新歌速递".into(),
                            tracks: vec![track.clone(), track.clone()],
                            skipped: 0,
                        }))
                    ));
                    assert_eq!(this.playback_state.queue.len(), original_queue.len());
                    assert!(
                        this.playback_state
                            .queue
                            .iter()
                            .zip(original_queue.iter())
                            .all(|(current, original)| current.same_song(original))
                    );
                });
                window.render_frame(cx);
                assert!(window.try_find("home-login").is_some());
                assert!(window.try_find(("discovery", 0usize)).is_none());
                assert!(window.try_find(("home-chart", 0usize)).is_some());
                assert!(window.try_find(("home-new-song", 1usize)).is_some());
                assert_eq!(
                    window.find(("home-new-song", 0usize)).bounds().size.height,
                    px(crate::interface::SONG_ROW_HEIGHT)
                );
                let action = window.find(("home-public-all", 1usize)).bounds();
                view.read(cx)
                    .home_feed
                    .scroll
                    .set_offset(gpui_kit::point(px(0.0), px(100.0) - action.origin.y));
                window.render_frame(cx);
                window.click(("home-public-all", 1usize), cx);
                assert!(!view.read(cx).account_open);
                assert!(
                    !view.read(cx).discovery_loading,
                    "复用预览，不重新请求新歌列表"
                );
                assert_eq!(view.read(cx).online_results.len(), 2);
                assert!(
                    view.read(cx).online_results[0].same_song(&view.read(cx).online_results[1])
                );
                let queue = view.read(cx).playback.read(cx).state().queue.clone();
                assert_eq!(queue.len(), original_queue.len());
                assert!(
                    queue
                        .iter()
                        .zip(original_queue.iter())
                        .all(|(current, original)| current.same_song(original))
                );
                view.update(cx, |this, _| {
                    assert!(!this.accept_home_reply(
                        source,
                        epoch,
                        &batch,
                        HomeReply::Charts(Ok(Vec::new()))
                    ));
                });
                window.render_frame(cx);
                window.click("enqueue-all", cx);
                assert_eq!(
                    view.read(cx).playback.read(cx).state().queue.len(),
                    original_queue.len() + 2
                );
                view.update(cx, |this, cx| this.select_filter(Filter::Qq, cx));
                window.render_frame(cx);
                assert!(window.try_find(("home-chart", 0usize)).is_none());
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn home_play_retry_and_updates_stay_scoped_to_their_controls(cx: &mut TestAppContext) {
        use crate::{
            OnlineSource,
            domain::NeteaseSongId,
            interface::{HomeDaily, HomePart, HomeReply},
            library::{AudioInput, OnlineTrack, demo_tracks},
            providers::DiscoveryPlaylist,
        };
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            let source = OnlineSource::Netease;
            let (epoch, batch) = view.update(cx, |this, cx| {
                this.providers
                    .set_cookie(source, "MUSIC_U=fixture")
                    .unwrap();
                this.select_filter(Filter::Netease, cx);
                this.ensure_home(window, cx);
                (
                    this.providers.epoch(source),
                    this.home_cancel.clone().unwrap(),
                )
            });
            let playlists = |id: &str| {
                HomeReply::Recommendations(Ok(vec![DiscoveryPlaylist {
                    source,
                    id: id.into(),
                    title: id.into(),
                    creator: String::new(),
                    cover_url: None,
                    count: None,
                }]))
            };
            let tracks: Vec<_> = ["101", "102"]
                .into_iter()
                .map(|id| {
                    let mut track = demo_tracks().remove(0);
                    track.title = id.into();
                    track.input = AudioInput::Online(OnlineTrack::Netease {
                        song_id: NeteaseSongId::parse(id).unwrap(),
                    });
                    track
                })
                .collect();
            // 新歌与日推的首曲不同，才能分辨播放钮播的是哪个集合。
            let songs = |title: &str| HomeDaily {
                title: title.into(),
                tracks: if title == "新歌速递" {
                    tracks.iter().rev().cloned().collect()
                } else {
                    tracks.clone()
                },
                skipped: 0,
            };
            // 首次读取中：推荐歌单、排行榜是封面卡骨架；雷达未读回，播放钮无效且不进入详情。
            window.render_frame(cx);
            assert!(window.try_find(("recommend-skeleton", 0usize)).is_some());
            assert!(window.try_find(("home-chart-skeleton", 0usize)).is_some());
            window.click(("home-play", 1usize), cx);
            assert!(view.read(cx).home, "禁用的播放钮不进入详情");
            assert!(view.read(cx).playback.read(cx).state().queue.is_empty());
            view.update(cx, |this, _| {
                assert!(this.accept_home_reply(source, epoch, &batch, playlists("1")));
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Daily(Ok(songs("每日推荐")))
                ));
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Charts(Err("榜单超时".into()))
                ));
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::NewSongs(Ok(songs("新歌速递")))
                ));
                // 雷达也要有结果，否则回到页面时会为它另起一批读取。
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Radar(Err("雷达超时".into()))
                ));
                this.home_cancel = None;
            });
            window.render_frame(cx);
            assert!(window.try_find(("recommend-skeleton", 0usize)).is_none());
            assert_eq!(
                window.find(("discovery", 0usize)).bounds().size.height,
                px(96.0)
            );

            // 新歌行的“下一首播放”只入队，不播放、不离开页面。
            let songs_top = window.find(("home-public-all", 1usize)).bounds().origin.y;
            view.read(cx)
                .home_feed
                .scroll
                .set_offset(gpui_kit::point(px(0.0), px(100.0) - songs_top));
            window.render_frame(cx);
            assert_eq!(
                window.find(("home-new-song", 0usize)).bounds().size.height,
                px(crate::interface::SONG_ROW_HEIGHT)
            );
            view.update(cx, |this, _| this.home_hover = Some(("home-new-song", 1)));
            window.render_frame(cx);
            window.click(("home-new-song-next", 1usize), cx);
            {
                let state = view.read(cx).playback.read(cx).state();
                assert_eq!(state.queue.len(), 1);
                assert!(state.queue[0].same_song(&tracks[0]), "新歌第二行是 101");
                assert!(!state.snapshot.playing);
            }
            // 精选卡播放钮：队列换成该集合已读回的曲目，仍停留在为你推荐。
            view.read(cx)
                .home_feed
                .scroll
                .set_offset(gpui_kit::point(px(0.0), px(0.0)));
            window.render_frame(cx);
            window.click(("home-play", 0usize), cx);
            {
                let state = view.read(cx).playback.read(cx).state();
                assert_eq!(state.queue.len(), 2);
                assert!(state.queue[0].same_song(&tracks[0]));
            }
            assert!(view.read(cx).home, "播放钮不进入详情");
            assert!(view.read(cx).online_results.is_empty());

            // 就近重试只发起这一个分区；旧批次与切换平台后的回执都被丢弃。
            assert!(window.try_find(("home-retry", 0usize)).is_none());
            window.click(("home-retry", 1usize), cx);
            let retry = view.read(cx).home_cancel.clone().unwrap();
            window.render_frame(cx);
            assert!(window.try_find(("home-chart-skeleton", 0usize)).is_some());
            view.update(cx, |this, cx| {
                assert!(!this.accept_home_reply(
                    source,
                    epoch,
                    &batch,
                    HomeReply::Charts(Ok(Vec::new()))
                ));
                // 读取期间再点重试不会另起一批。
                this.retry_home(HomePart::Charts, window, cx);
                assert!(std::sync::Arc::ptr_eq(
                    this.home_cancel.as_ref().unwrap(),
                    &retry
                ));
                this.select_filter(Filter::Qq, cx);
                assert!(!this.accept_home_reply(
                    source,
                    epoch,
                    &retry,
                    HomeReply::Charts(Ok(Vec::new()))
                ));
                this.select_filter(Filter::Netease, cx);
                this.ensure_home(window, cx);
            });

            // 已有内容的分区失败后重试：只发起它自己，失败说明留到结果回来，结果直接显示。
            let refresh = view.read(cx).home_cancel.clone().unwrap();
            view.update(cx, |this, cx| {
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &refresh,
                    HomeReply::Charts(Ok(Vec::new()))
                ));
                assert!(this.accept_home_reply(
                    source,
                    epoch,
                    &refresh,
                    HomeReply::Recommendations(Err("推荐超时".into()))
                ));
                this.home_cancel = None;
                this.retry_home(HomePart::Recommendations, window, cx);
                let retry = this
                    .home_cancel
                    .clone()
                    .expect("已有内容的分区也能单独重试");
                assert!(this.home_feed.recommendations.shown.is_some());
                assert!(this.accept_home_reply(source, epoch, &retry, playlists("9")));
                assert_eq!(
                    this.home_feed.recommendations.shown.as_ref().unwrap()[0].id,
                    "9"
                );
                this.home_cancel = None;
            });
            window.render_frame(cx);
            assert!(window.try_find("home-apply-updates").is_none());
            window.click("home-refresh", cx);

            // 刷新读回的内容先留在后台；点“显示”才替换，并回到顶部。
            let refresh = view.read(cx).home_cancel.clone().unwrap();
            view.update(cx, |this, _| {
                assert!(this.accept_home_reply(source, epoch, &refresh, playlists("2")));
            });
            window.render_frame(cx);
            assert!(
                window.try_find("home-apply-updates").is_none(),
                "读取期间不提示"
            );
            view.update(cx, |this, _| this.home_cancel = None);
            view.read(cx)
                .home_feed
                .scroll
                .set_offset(gpui_kit::point(px(0.0), px(-10.0)));
            window.render_frame(cx);
            assert_eq!(
                view.read(cx)
                    .home_feed
                    .recommendations
                    .shown
                    .as_ref()
                    .unwrap()[0]
                    .id,
                "9"
            );
            window.click("home-apply-updates", cx);
            assert_eq!(
                view.read(cx)
                    .home_feed
                    .recommendations
                    .shown
                    .as_ref()
                    .unwrap()[0]
                    .id,
                "2"
            );
            assert_eq!(view.read(cx).home_feed.scroll.offset().y, px(0.0));
            window.render_frame(cx);
            assert!(window.try_find("home-apply-updates").is_none());
        })
        .unwrap();
    }

    /// 我的库不再单列内置试听曲目；界面测试把它们换成本地文件路径，从“本地文件”页操作。
    fn use_demos_as_local_files(view: &gpui_kit::Entity<MusicDemo>, cx: &mut gpui_kit::App) {
        view.update(cx, |view, cx| {
            let tracks = crate::library::demo_tracks()
                .into_iter()
                .enumerate()
                .map(|(index, mut track)| {
                    track.input = crate::library::AudioInput::File(
                        std::env::temp_dir().join(format!("simple-music-ui-test-{index}.wav")),
                    );
                    track
                })
                .collect::<Vec<_>>();
            view.library.update(cx, |library, cx| {
                library.restore(std::sync::Arc::new(tracks), cx)
            });
            view.refresh_library_tracks(cx);
        });
    }

    #[gpui_kit::test]
    fn recent_tab_lists_history_and_clears_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                let demos = crate::library::demo_tracks();
                view.library.update(cx, |library, cx| {
                    library.record_play(&demos[0], cx);
                    library.record_play(&demos[1], cx);
                });
                view.refresh_library_tracks(cx);
            });
            window.render_frame(cx);
            window.click("library", cx);
            window.render_frame(cx);
            window.click("recent", cx);
            assert!(view.read(cx).filter == Filter::Recent);
            assert_eq!(view.read(cx).visible_tracks(cx), vec![0, 1]);
            assert_eq!(view.read(cx).displayed_tracks()[0].title, "潮汐");
            window.render_frame(cx);
            // 清空要先确认：取消、Esc 与切换分类都保留记录。
            window.click("clear-recent", cx);
            assert!(view.read(cx).recent_clear_confirm);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), 2);
            window.render_frame(cx);
            assert!(window.try_find("clear-recent").is_none());
            window.click("clear-recent-cancel", cx);
            assert!(!view.read(cx).recent_clear_confirm);
            window.render_frame(cx);
            window.click("clear-recent", cx);
            window.render_frame(cx);
            let focus = view.read(cx).focus.clone();
            focus.dispatch_action(&crate::shortcuts::Dismiss, window, cx);
            assert!(!view.read(cx).recent_clear_confirm);
            window.render_frame(cx);
            window.click("clear-recent", cx);
            window.render_frame(cx);
            window.click("local", cx);
            assert!(!view.read(cx).recent_clear_confirm);
            window.render_frame(cx);
            window.click("recent", cx);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), 2);
            window.render_frame(cx);
            window.click("clear-recent", cx);
            window.render_frame(cx);
            window.click("clear-recent-confirm", cx);
            assert!(!view.read(cx).recent_clear_confirm);
            assert!(view.read(cx).visible_tracks(cx).is_empty());
            // 不分平台的分类保留平台分段的占位，工具栏不跳动。
            window.render_frame(cx);
            let account = window.find("account").bounds();
            window.click("playlists", cx);
            window.render_frame(cx);
            assert_eq!(window.find("account").bounds(), account);
            assert!(window.try_find("netease").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn library_filter_narrows_cards_without_touching_shelf_or_queue(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            let set =
                |text: &'static str, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
                    view.update(cx, |view, cx| {
                        view.library_filter
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                    });
                    window.render_frame(cx);
                };
            view.update(cx, |view, _| {
                let source = crate::OnlineSource::Qq;
                view.providers
                    .set_cookie(source, "uin=o00123; skey=demo")
                    .unwrap();
                view.library_source = source;
                let epoch = view.providers.epoch(source);
                view.library_shelf = Some(crate::interface::LibraryShelf::loaded(
                    source,
                    epoch,
                    [
                        ("Road Trip", "", false),
                        ("夜跑", "", false),
                        ("通勤", "Roadie", true),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(
                        |(index, (title, creator, subscribed))| crate::providers::UserPlaylist {
                            id: index.to_string(),
                            title: title.into(),
                            creator: creator.into(),
                            cover_url: None,
                            count: Some(10),
                            subscribed,
                        },
                    )
                    .collect(),
                ));
                view.album_shelf = Some(crate::interface::AlbumShelf::loaded(
                    source,
                    epoch,
                    ["Blue", "Road Songs"]
                        .into_iter()
                        .map(|title| crate::providers::UserAlbum {
                            id: title.into(),
                            title: title.into(),
                            artist: "歌手".into(),
                            cover_url: None,
                            count: None,
                        })
                        .collect(),
                ));
            });
            window.render_frame(cx);
            window.click("library", cx);
            window.render_frame(cx);
            assert!(window.try_find("library-filter").is_some());
            // 不区分大小写；卡片保留原下标，点击打开的仍是那一个歌单。
            set("road", window, cx);
            assert!(window.try_find(("library-playlist", 0usize)).is_some());
            assert!(window.try_find(("library-playlist", 1usize)).is_none());
            // 没有匹配与“还没有歌单”是两种状态；清除后恢复全部。
            set("不存在", window, cx);
            assert!(window.try_find(("library-playlist", 0usize)).is_none());
            window.click("library-filter-clear", cx);
            window.render_frame(cx);
            assert!(view.read(cx).library_filter.read(cx).value().is_empty());
            assert!(window.try_find(("library-playlist", 1usize)).is_some());
            // 收藏歌单同时匹配创建者；专辑匹配名称，第二张专辑保留下标 1。
            set("road", window, cx);
            window.click("collected", cx);
            window.render_frame(cx);
            assert!(window.try_find(("library-playlist", 2usize)).is_some());
            window.click("collection-albums", cx);
            window.render_frame(cx);
            assert!(window.try_find(("library-album", 1usize)).is_some());
            assert!(window.try_find(("library-album", 0usize)).is_none());
            // 筛选只改显示：歌单架、专辑架与播放队列都没有变化，也没有发起读取。
            let view = view.read(cx);
            assert!(
                view.library_shelf
                    .as_ref()
                    .is_some_and(|shelf| !shelf.loading())
            );
            assert!(view.playback_state.queue.is_empty());
            // 最近播放与本地音乐没有筛选框。
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.click("recent", cx);
            window.render_frame(cx);
            assert!(window.try_find("library-filter").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn library_playlists_and_collected_split_the_account_shelf(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, _| {
                // 预置已读完的歌单架，测试不发网络请求；QQ 假 Cookie 不触碰本地登录文件。
                let source = crate::OnlineSource::Qq;
                view.providers
                    .set_cookie(source, "uin=o00123; skey=demo")
                    .unwrap();
                view.library_source = source;
                view.library_shelf = Some(crate::interface::LibraryShelf::loaded(
                    source,
                    view.providers.epoch(source),
                    (0..4)
                        .map(|index| crate::providers::UserPlaylist {
                            id: index.to_string(),
                            title: format!("歌单 {index}"),
                            creator: String::new(),
                            cover_url: None,
                            count: Some(10),
                            subscribed: index % 2 == 1,
                        })
                        .collect(),
                ));
            });
            window.render_frame(cx);
            // 一级“资料库”默认进入我的歌单，收藏歌单是同页的二级分段。
            window.click("library", cx);
            assert!(view.read(cx).filter == Filter::Playlists);
            window.render_frame(cx);
            assert!(window.try_find(("library-playlist", 0usize)).is_some());
            assert!(window.try_find(("library-playlist", 2usize)).is_some());
            assert!(window.try_find(("library-playlist", 1usize)).is_none());
            view.update(cx, |view, _| {
                let source = view.library_source;
                view.album_shelf = Some(crate::interface::AlbumShelf::loaded(
                    source,
                    view.providers.epoch(source),
                    vec![crate::providers::UserAlbum {
                        id: "album-mid".into(),
                        title: "收藏专辑".into(),
                        artist: "歌手".into(),
                        cover_url: None,
                        count: Some(8),
                    }],
                ));
            });
            window.click("collected", cx);
            window.render_frame(cx);
            assert!(window.try_find("collection-albums").is_some());
            assert!(window.try_find(("library-playlist", 1usize)).is_some());
            assert!(window.try_find(("library-playlist", 0usize)).is_none());
            window.click("collection-albums", cx);
            window.render_frame(cx);
            assert!(window.try_find(("library-album", 0usize)).is_some());
            assert!(window.try_find(("library-playlist", 1usize)).is_none());
            window.click("playlists", cx);
            window.render_frame(cx);
            assert!(window.try_find("collection-albums").is_none());
            assert!(window.try_find(("library-playlist", 0usize)).is_some());
            window.click("collected", cx);
            window.render_frame(cx);
            assert!(window.try_find(("library-album", 0usize)).is_some());
            window.click("collection-playlists", cx);
            window.render_frame(cx);
            assert!(window.try_find(("library-playlist", 1usize)).is_some());
            assert!(
                view.read(cx)
                    .library_shelf
                    .as_ref()
                    .is_some_and(|shelf| !shelf.loading())
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn navigation_through_real_controls(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1000.0), px(620.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
            )
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("explore", cx);
            assert!(view.read(cx).filter == Filter::Netease);
            // 顶部平台分段控件切换浏览来源。
            window.click("qq", cx);
            assert!(view.read(cx).filter == Filter::Qq);
            use_demos_as_local_files(&view, cx);
            window.click("library", cx);
            assert!(view.read(cx).filter == Filter::Playlists);
            // 歌单页切换平台只改变读取来源，不离开当前分类。
            window.click("netease", cx);
            assert!(view.read(cx).filter == Filter::Playlists);
            assert!(view.read(cx).library_source == crate::OnlineSource::Netease);
            window.click("back", cx);
            assert!(view.read(cx).filter == Filter::Qq);
            window.render_frame(cx);
            assert!(
                window.try_find("recent").is_none(),
                "资料库分段只在资料库内出现"
            );
            window.click("library", cx);
            window.render_frame(cx);
            window.click("recent", cx);
            assert!(view.read(cx).filter == Filter::Recent);
            assert!(view.read(cx).visible_tracks(cx).is_empty());
            window.click("local", cx);
            assert!(view.read(cx).filter == Filter::Local);
            assert_eq!(view.read(cx).visible_tracks(cx).len(), 3);
            // 离开后再点“资料库”回到上次停留的分类，后退到的分类同样算停留。
            window.click("back", cx);
            assert!(view.read(cx).filter == Filter::Recent);
            window.click("explore", cx);
            window.click("library", cx);
            assert!(view.read(cx).filter == Filter::Recent);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn lyrics_reveal_opens_closes_and_reverses_at_the_current_width(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::shortcuts::bind(cx);
        });
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.playback
                    .update(cx, |core, cx| {
                        core.enqueue(crate::library::demo_tracks(), false, cx)
                    })
                    .unwrap();
                view.receive_playback(window, cx);
            });
            cx.set_reduce_motion(false);
            window.render_frame(cx);
            window.click("cover-lyrics", cx);
            let mask = window.find("lyrics-reveal-mask").bounds();
            // 听歌台是带留白的浮动卡片，歌词从右侧内容区的左缘揭开。
            assert_eq!(mask.origin.x, window.find("main").bounds().origin.x);
            assert!(mask.origin.x > window.find("deck").bounds().right());
            assert_eq!(mask.size.width, px(0.0));
            assert!(window.find("search").visible());
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(130));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mask = window.find("lyrics-reveal-mask").bounds();
            let lyrics = window.find("lyrics-view").bounds();
            assert_eq!(mask.origin, lyrics.origin);
            assert!(mask.size.width > px(0.0) && mask.right() < lyrics.right());
            window.press("shift-tab", cx);
            assert!(view.read(cx).focus.is_focused(window));
            window.click("search", cx);
            assert!(view.read(cx).lyrics_open);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(130));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mask = window.find("lyrics-reveal-mask").bounds();
            assert_eq!(mask, window.find("lyrics-view").bounds());
            assert!(window.try_find("search").is_none());
            window.click("lyrics-settings", cx);
            window.click("hide-lyrics", cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(view.read(cx).lyrics_settings_open);
            assert_eq!(window.find("lyrics-reveal-mask").bounds(), mask);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mask = window.find("lyrics-reveal-mask").bounds();
            let lyrics = window.find("lyrics-view").bounds();
            assert_eq!(mask.origin, lyrics.origin);
            assert!(mask.size.width > px(0.0) && mask.right() < lyrics.right());
            assert!(window.find("search").visible());
            window.click("cover-lyrics", cx);
            assert!(view.read(cx).lyrics_open);
            assert_eq!(window.find("lyrics-reveal-mask").bounds(), mask);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(260));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("hide-lyrics", cx);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("lyrics-reveal-mask").is_none());
            assert!(!view.read(cx).lyrics_settings_open);
            assert!(window.find("search").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn compact_lyrics_covers_the_right_pane_and_toolbar(cx: &mut TestAppContext) {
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
            view.update(cx, |view, cx| {
                let mut track = crate::library::demo_tracks()[0].clone();
                track.title = "用于检查两行截断与歌词可见空间的长歌曲名称".repeat(3);
                let next = crate::library::demo_tracks()[1].clone();
                view.lyrics_open = false;
                view.playback
                    .update(cx, |core, cx| core.enqueue(vec![track, next], false, cx))
                    .unwrap();
                view.receive_playback(window, cx);
                view.select_filter(Filter::Netease, cx);
                view.ensure_home(window, cx);
                view.home_feed.recommendations.shown = Some(
                    (0..12)
                        .map(|index| crate::providers::DiscoveryPlaylist {
                            source: crate::OnlineSource::Netease,
                            id: index.to_string(),
                            title: format!("歌单 {index}"),
                            creator: String::new(),
                            cover_url: None,
                            count: None,
                        })
                        .collect(),
                );
                let source = crate::library::OnlineSource::Netease;
                let batch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                view.home_cancel = Some(batch.clone());
                assert!(view.accept_home_reply(
                    source,
                    view.providers.epoch(source),
                    &batch,
                    crate::interface::HomeReply::Recommendations(Ok(Vec::new())),
                ));
                view.lyrics = crate::lyrics::Lyrics::parse(
                    "[00:00]把那些还未说完的话留给正在慢慢苏醒的清晨",
                    "[00:00]Leave all the words we never had a chance to say for the morning that is slowly waking up.",
                    "[00:00]bǎ nà xiē hái wèi shuō wán de huà",
                )
                .unwrap();
                view.lyrics_loaded = true;
            });
            window.render_frame(cx);
            let deck = window.find("deck").bounds();
            let cover = window.find("cover-lyrics").bounds();
            let play = window.find("play-pause").bounds();
            assert!(!view.read(cx).lyrics_open);
            assert!(window.find("explore-scroll").visible());
            assert!(window.find("search").visible());
            let scroll = &view.read(cx).home_feed.scroll;
            scroll.set_offset(gpui_kit::point(px(0.0), px(-40.0)));
            window.render_frame(cx);
            let scrolled = view.read(cx).home_feed.scroll.offset();
            assert!(scrolled.y < px(0.0));
            cx.set_reduce_motion(true);
            window.click("cover-lyrics", cx);
            window.click("lyrics-settings", cx);
            window.render_frame(cx);
            let lyrics_view = window.find("lyrics-view").bounds();
            let lyric = window.find(("lyric", 0usize)).bounds();
            let translation = window.find(("lyric-translation", 0usize)).bounds();
            let romanization = window.find(("lyric-romanization", 0usize)).bounds();
            assert_eq!(translation.size.height, px(38.0));
            assert!(translation.bottom() <= romanization.origin.y);
            assert!(romanization.bottom() <= lyric.bottom());
            assert_eq!(window.find("deck").bounds(), deck);
            assert_eq!(window.find("cover-lyrics").bounds(), cover);
            assert_eq!(window.find("play-pause").bounds(), play);
            assert!(window.try_find("search").is_none());
            assert!(window.try_find("account").is_none());
            assert!(window.try_find("explore-scroll").is_none());
            let main = window.find("main").bounds();
            assert_eq!(lyrics_view.origin, main.origin);
            assert_eq!(lyrics_view.bottom(), main.bottom());
            assert!(lyrics_view.origin.x > deck.right() && lyrics_view.origin.y < deck.origin.y);
            assert!(lyric.origin.y >= window.find("lyrics-earlier").bounds().bottom());
            assert!(lyric.bottom() <= lyrics_view.bottom());
            window.click("lyrics-romanization", cx);
            window.render_frame(cx);
            assert!(window.try_find(("lyric-romanization", 0usize)).is_none());
            assert_eq!(window.find(("lyric", 0usize)).bounds(), lyric);
            window.click("next", cx);
            assert_eq!(view.read(cx).playback.read(cx).state().current, Some(1));
            assert!(view.read(cx).lyrics_open);
            window.click("toggle-queue", cx);
            assert!(view.read(cx).queue_open);
            assert!(view.read(cx).lyrics_open);
            assert!(window.find("clear-queue").visible());
            window.click("hide-lyrics", cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(view.read(cx).queue_open);
            assert!(window.find("explore-scroll").visible());
            assert!(window.find("search").visible());
            assert_eq!(view.read(cx).home_feed.scroll.offset(), scrolled);
            assert_eq!(
                view.read(cx)
                    .home_feed
                    .recommendations
                    .shown
                    .as_ref()
                    .unwrap()
                    .len(),
                12
            );
            window.click("account", cx);
            assert!(view.read(cx).account_open);
            assert!(window.find("clear-queue").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn local_library_header_groups_actions_and_add_menu_closes_cleanly(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for dimensions in [(1536.0, 864.0), (960.0, 540.0)] {
            let (handle, view) = cx.update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(dimensions.0), px(dimensions.1)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
                )
                .unwrap()
            });
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.click("library", cx);
                window.render_frame(cx);
                window.click("local", cx);
                window.render_frame(cx);
                // 空曲库就地给出添加入口。
                if view.read(cx).visible_tracks(cx).is_empty() {
                    assert!(window.try_find("empty-import-folder").is_some());
                }
                use_demos_as_local_files(&view, cx);
                window.render_frame(cx);
                assert!(window.try_find("empty-import-folder").is_none());
                // 播放、入队、排序与添加在同一行，两个基准窗口都不折行。
                let play = window.find("play-all").bounds();
                let add = window.find("library-add").bounds();
                assert_eq!(
                    play.center().y,
                    window.find("enqueue-all").bounds().center().y
                );
                assert_eq!(
                    play.center().y,
                    window.find("library-sort").bounds().center().y
                );
                assert_eq!(play.center().y, add.center().y);
                assert!(add.origin.x > play.origin.x);
                // 添加与排序两个菜单互斥；点外部与 Esc 只关菜单。
                window.click("library-add", cx);
                assert!(view.read(cx).library_add_open);
                window.render_frame(cx);
                assert!(window.try_find(("library-add-option", 1usize)).is_some());
                window.click("menu-scrim", cx);
                assert!(!view.read(cx).library_add_open);
                window.render_frame(cx);
                window.click("library-sort", cx);
                window.render_frame(cx);
                assert!(view.read(cx).library_sort_open);
                view.update(cx, |view, cx| {
                    view.close_menus();
                    view.library_add_open = true;
                    cx.notify();
                });
                window.render_frame(cx);
                let focus = view.read(cx).focus.clone();
                focus.dispatch_action(&crate::shortcuts::Dismiss, window, cx);
                assert!(!view.read(cx).library_add_open);
                assert!(!view.read(cx).playback_state.snapshot.playing);
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn queue_and_mute_actions_through_real_controls(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 启动落在推荐页，先经资料库切到本地音乐。
            use_demos_as_local_files(&view, cx);
            window.click("library", cx);
            window.render_frame(cx);
            window.click("local", cx);
            window.click("enqueue-all", cx);
            assert_eq!(view.read(cx).playback_state.queue.len(), 3);
            assert!(view.read(cx).queue_rows.is_empty(), "收起时延后准备行文本");
            assert!(view.read(cx).playback_state.restored);
            assert!(!view.read(cx).playback_state.snapshot.playing);
            window.click("library-sort", cx);
            window.click(("library-sort-option", 1usize), cx);
            assert!(!view.read(cx).library_sort_open);
            assert_eq!(view.read(cx).visible_tracks(cx), vec![2, 0, 1]);
            assert_eq!(view.read(cx).track_list.labels[0].1.title.as_ref(), "夜航");
            assert_eq!(view.read(cx).current_row(cx), Some(1));
            assert_eq!(
                view.read(cx).playback_state.queue[0].title,
                "晨光",
                "页面排序不改现有播放队列"
            );
            window.click("toggle-queue", cx);
            assert!(view.read(cx).queue_open);
            // 行内操作只在悬停时出现。
            window.hover(("queue-row", 1usize), cx);
            window.click(("queue-up", 1usize), cx);
            assert_eq!(view.read(cx).playback_state.current, Some(1));
            assert_eq!(view.read(cx).queue_rows[0].title.as_ref(), "潮汐");
            window.hover(("queue-row", 0usize), cx);
            window.click(("queue-remove", 0usize), cx);
            assert_eq!(view.read(cx).playback_state.queue.len(), 2);
            assert_eq!(view.read(cx).playback_state.current, Some(0));
            window.click("mute", cx);
            assert_eq!(view.read(cx).playback_state.volume, 0.0);
            window.click("mute", cx);
            assert_eq!(view.read(cx).playback_state.volume, 0.35);
            window.click("more-player", cx);
            window.click("stop-playback", cx);
            assert_eq!(view.read(cx).playback_state.queue.len(), 2);
            assert!(view.read(cx).playback_state.current.is_some());
            assert!(!view.read(cx).playback_state.loading());
            assert!(!view.read(cx).playback_state.snapshot.playing);
            // 破坏性动作要二次确认：第一下只进入确认，取消后队列不变。
            window.click("clear-queue", cx);
            assert_eq!(view.read(cx).playback_state.queue.len(), 2);
            window.render_frame(cx);
            assert!(
                window.find("clear-queue-confirm").bounds().right()
                    <= window.find("deck").bounds().right(),
                "确认按钮不超出听歌台"
            );
            window.click("clear-queue-cancel", cx);
            assert!(!view.read(cx).queue_clear_confirm);
            assert_eq!(view.read(cx).playback_state.queue.len(), 2);
            window.click("clear-queue", cx);
            window.click("clear-queue-confirm", cx);
            assert!(view.read(cx).playback_state.queue.is_empty());
            assert!(view.read(cx).queue_rows.is_empty());
            assert!(view.read(cx).current_row(cx).is_none());
            assert!(view.read(cx).playback_state.current.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn queue_drag_reorders_without_reloading_and_outside_drop_cancels(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 启动落在推荐页，先经资料库切到本地音乐。
            use_demos_as_local_files(&view, cx);
            window.click("library", cx);
            window.render_frame(cx);
            window.click("local", cx);
            window.click("enqueue-all", cx);
            window.click("toggle-queue", cx);
            let session = view.read(cx).playback_state.session;
            window.drag_to(("queue-drag", 0usize), ("queue-row", 1usize), cx);
            assert_eq!(view.read(cx).playback_state.current, Some(1));
            assert_eq!(view.read(cx).playback_state.queue[0].title, "潮汐");
            assert_eq!(view.read(cx).playback_state.session, session);
            let queue = view.read(cx).playback_state.queue.clone();
            let from = window.find(("queue-drag", 0usize)).bounds().center();
            window.drag(from, gpui_kit::point(px(0.0), px(0.0)), cx);
            assert!(std::sync::Arc::ptr_eq(
                &queue,
                &view.read(cx).playback_state.queue
            ));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn removing_a_local_record_keeps_the_file_and_queue(cx: &mut TestAppContext) {
        use crate::library::{AudioInput, demo_tracks};
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("original.wav");
        std::fs::write(&path, b"original contents").unwrap();
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                let mut local = demo_tracks()[0].clone();
                local.input = AudioInput::File(path.clone());
                view.library
                    .update(cx, |library, cx| library.add(vec![local.clone()], 0, cx));
                view.refresh_library_tracks(cx);
                view.playback
                    .update(cx, |core, cx| core.enqueue(vec![local], false, cx))
                    .unwrap();
                view.receive_playback(window, cx);
                view.select_filter(Filter::Local, cx);
                // 行内操作随整行悬停显形；测试帧不推进动画时钟，首帧即悬停才可点。
                view.home_hover = Some(("track", 3));
            });
            window.render_frame(cx);
            // 本地文件操作在右键菜单里；打开菜单本身不播放、不改队列。
            assert!(window.try_find(("remove-local", 3usize)).is_none());
            window.right_click(("track", 3usize), cx);
            assert!(view.read(cx).track_menu.is_some());
            assert!(!view.read(cx).playback_state.snapshot.playing);
            window.render_frame(cx);
            window.click(("track-menu-item", 4usize), cx);
            assert!(view.read(cx).track_menu.is_none());
            assert!(view.read(cx).visible_tracks(cx).is_empty());
            assert_eq!(view.read(cx).playback_state.queue.len(), 1);
            assert!(!view.read(cx).playback_state.snapshot.playing);
            assert_eq!(std::fs::read(&path).unwrap(), b"original contents");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn discovery_capabilities_auth_and_late_results_preserve_playback(cx: &mut TestAppContext) {
        use crate::{
            domain::NeteaseSongId,
            library::{AudioInput, OnlineSource, OnlineTrack, demo_tracks},
            providers::DiscoveryContent,
        };
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.select_filter(Filter::Netease, cx));
            window.render_frame(cx);
            // 未登录时个人推荐转去账号面板，不发请求。
            view.update(cx, |view, cx| {
                view.load_discovery(OnlineSource::Netease, "radar", window, cx)
            });
            assert!(view.read(cx).account_open);
            assert!(!view.read(cx).discovery_loading);
            window.render_frame(cx);
            assert!(window.try_find(("discovery", 0usize)).is_none());
            view.update(cx, |view, cx| {
                view.select_filter(Filter::Netease, cx);
                let mut track = demo_tracks()[0].clone();
                track.input = AudioInput::Online(OnlineTrack::Netease {
                    song_id: NeteaseSongId::parse("123").unwrap(),
                });
                let content = || DiscoveryContent::Tracks {
                    title: "每日推荐".into(),
                    tracks: vec![track.clone(), track.clone()],
                    skipped: 0,
                };
                let sequence = view.search_sequence;
                let epoch = view.providers.epoch(OnlineSource::Netease);
                view.finish_discovery(
                    Ok(content()),
                    OnlineSource::Netease,
                    epoch,
                    sequence,
                    window,
                    cx,
                );
                assert_eq!(view.online_results.len(), 2);
                assert!(view.online_results[0].same_song(&view.online_results[1]));
                assert!(
                    view.playback_state.queue.is_empty(),
                    "浏览推荐不改变播放队列"
                );
                view.select_filter(Filter::Qq, cx);
                view.finish_discovery(
                    Ok(content()),
                    OnlineSource::Netease,
                    epoch,
                    sequence,
                    window,
                    cx,
                );
                assert!(view.online_results.is_empty(), "旧平台回执不能覆盖新页面");
                view.select_filter(Filter::Netease, cx);
                let sequence = view.search_sequence;
                view.providers.clear_cookie(OnlineSource::Netease);
                view.finish_discovery(
                    Ok(content()),
                    OnlineSource::Netease,
                    epoch,
                    sequence,
                    window,
                    cx,
                );
                assert!(view.online_results.is_empty(), "旧账号回执不能覆盖新账号");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn collection_header_arrives_before_tracks_and_row_menu_never_leaks_clicks(
        cx: &mut TestAppContext,
    ) {
        use crate::{CollectionPreview, library::demo_tracks, providers::PlaylistPage};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        let preview = |title: &str| CollectionPreview {
            kind: "歌单",
            title: title.into(),
            creator: "测试".into(),
            cover_url: None,
            count: Some(3),
        };
        cx.update_window(handle, |_, window, cx| {
            let tracks = demo_tracks();
            view.update(cx, |view, cx| {
                view.filter = Filter::Netease;
                view.home = false;
                // 另一项仍在读取时，新的打开不会发起，也不带入它的摘要。
                view.playlist_loading = true;
                view.collection_preview = Some(preview("先点的歌单"));
                view.open_playlist_with(preview("后点的歌单"), window, cx);
                assert_eq!(
                    view.collection_preview.as_ref().unwrap().title,
                    "先点的歌单"
                );
            });
            window.render_frame(cx);
            // 曲目未到：页头已在，播放按钮禁用，曲目区是骨架。
            assert!(window.try_find("collection-header").is_some());
            assert!(window.try_find(("track-skeleton", 7usize)).is_some());
            assert!(window.try_find(("track", 0usize)).is_none());
            window.click("play-all", cx);
            assert!(view.read(cx).playback_state.queue.is_empty());
            view.update(cx, |view, _| {
                view.playlist_loading = false;
                view.accept_playlist_page(
                    PlaylistPage {
                        title: "平台返回的标题".into(),
                        cover_url: None,
                        creator: "测试".into(),
                        total: Some(3),
                        loaded: 3,
                        skipped: 0,
                        limited: false,
                        tracks: tracks.clone(),
                        next: None,
                    },
                    false,
                );
                // 读完且无异常：没有页脚。
                assert!(!view.playlist_incomplete());
            });
            window.render_frame(cx);
            assert!(window.try_find(("track-skeleton", 0usize)).is_none());
            assert!(window.try_find("more-playlist").is_none());
            let header = window.find("collection-header").bounds();

            // 右键与“更多”打开同一个菜单；点外部只关菜单，不落到行上播放。
            window.right_click(("track", 1usize), cx);
            assert_eq!(view.read(cx).track_menu.as_ref().unwrap().index, 1);
            window.render_frame(cx);
            assert_eq!(window.find("collection-header").bounds(), header);
            assert!(window.try_find(("track-menu-item", 2usize)).is_some());
            assert!(
                window.try_find(("track-menu-item", 3usize)).is_none(),
                "在线曲目没有本地文件操作"
            );
            window.click("menu-scrim", cx);
            assert!(view.read(cx).track_menu.is_none());
            assert!(view.read(cx).playback_state.queue.is_empty());

            view.update(cx, |view, _| view.home_hover = Some(("track", 2)));
            window.render_frame(cx);
            window.click(("track-more", 2usize), cx);
            assert_eq!(view.read(cx).track_menu.as_ref().unwrap().index, 2);
            assert!(view.read(cx).playback_state.queue.is_empty());
            window.render_frame(cx);
            // “加入队尾”只入队这一首，不开始播放。
            window.click(("track-menu-item", 1usize), cx);
            assert!(view.read(cx).track_menu.is_none());
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            assert_eq!(view.read(cx).playback_state.queue.len(), 1);
            assert!(view.read(cx).playback_state.queue[0].same_song(&tracks[2]));

            // Esc 关闭菜单；列表换了之后，旧菜单的操作不落到新列表上。
            view.update(cx, |view, cx| {
                view.open_track_menu(0, gpui_kit::point(px(9000.0), px(9000.0)), cx)
            });
            window.render_frame(cx);
            let menu = window.find("track-menu").bounds();
            let viewport = window.viewport_size();
            assert!(menu.right() <= viewport.width && menu.bottom() <= viewport.height);
            let focus = view.read(cx).focus.clone();
            focus.dispatch_action(&crate::shortcuts::Dismiss, window, cx);
            assert!(view.read(cx).track_menu.is_none());
            view.update(cx, |view, cx| {
                view.open_track_menu(0, gpui_kit::point(px(10.0), px(10.0)), cx);
                let stale = view.track_menu.take();
                view.replace_online_results(vec![tracks[1].clone()]);
                view.track_menu = stale;
                view.run_track_menu(crate::TrackMenuAction::Enqueue, window, cx);
                view.receive_playback(window, cx);
                assert!(view.track_menu.is_none());
                assert_eq!(view.playback_state.queue.len(), 1);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn discovery_loading_stays_plain_and_stale_preview_or_menu_is_dropped(cx: &mut TestAppContext) {
        use crate::{CollectionPreview, OnlineSource, library::demo_tracks};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            // 推荐入口读取中：还不知道返回曲目还是歌单列表，不预设集合页头与曲目骨架。
            view.update(cx, |view, _| {
                view.filter = Filter::Netease;
                view.home = false;
                view.discovery_title = Some("推荐歌单".into());
                view.discovery_loading = true;
            });
            window.render_frame(cx);
            assert!(window.try_find("collection-header").is_none());
            assert!(window.try_find(("track-skeleton", 0usize)).is_none());

            // 账号变化后，原先点开的卡片摘要不再留在页头。
            view.update(cx, |view, cx| {
                view.discovery_loading = false;
                view.collection_preview = Some(CollectionPreview {
                    kind: "歌单",
                    title: "旧账号的歌单".into(),
                    creator: String::new(),
                    cover_url: None,
                    count: None,
                });
                view.account_changed(OnlineSource::Netease, "已退出", window, cx);
                assert!(view.collection_preview.is_none());
            });
            window.render_frame(cx);
            assert!(window.try_find("collection-header").is_none());

            // 菜单打开时在别处右键：只关闭菜单，不播放也不入队。
            view.update(cx, |view, cx| {
                view.replace_online_results(demo_tracks());
                view.open_track_menu(0, gpui_kit::point(px(10.0), px(10.0)), cx);
            });
            window.render_frame(cx);
            window.right_click("menu-scrim", cx);
            assert!(view.read(cx).track_menu.is_none());
            assert!(view.read(cx).playback_state.queue.is_empty());
            assert!(!view.read(cx).playback_state.snapshot.playing);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn full_playlist_pages_keep_order_duplicates_and_on_demand_lyrics(cx: &mut TestAppContext) {
        use crate::{library::demo_tracks, providers::PlaylistPage};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, _| {
                view.filter = Filter::Netease;
                // 与原版一致，歌词由播放岛按钮按需打开。
                assert!(!view.lyrics_open);
                let tracks = demo_tracks();
                let page = |tracks, loaded, skipped| PlaylistPage {
                    title: "自己的歌单".into(),
                    cover_url: None,
                    creator: "测试".into(),
                    total: Some(121),
                    loaded,
                    skipped,
                    limited: false,
                    tracks,
                    next: None,
                };
                view.accept_playlist_page(page(vec![tracks[0].clone(); 100], 100, 0), false);
                // 中途失败/取消时忙态已结束，未读完整仍不能宣称“播放全部”。
                assert!(!view.playlist_loading);
                assert!(view.playlist_incomplete());
                view.accept_playlist_page(page(vec![tracks[1].clone(); 20], 121, 1), true);
                assert!(!view.playlist_incomplete());
                assert_eq!(view.online_results.len(), 120);
                assert!(view.online_results[99].same_song(&tracks[0]));
                assert!(view.online_results[100].same_song(&tracks[1]));
                assert_eq!(view.track_list.indices[99..101], [99, 100]);
                let (number, text) = &view.track_list.labels[100];
                assert_eq!(number.as_ref(), "101");
                assert_eq!(text.title.as_ref(), "潮汐");
                assert_eq!(text.duration.as_ref(), "0:16");
                assert_eq!(view.playlist.as_ref().unwrap().skipped, 1);
                assert!(
                    view.playback_state.queue.is_empty(),
                    "读取分页不自动覆盖正在播放的队列"
                );
            });
            window.render_frame(cx);
            window.find("play-all");
            window.find("toggle-lyrics");
            assert!(window.try_find("my-playlists").is_none());
            let sequence = view.update(cx, |view, _| {
                view.playlist_loading = true;
                view.search_sequence
            });
            window.render_frame(cx);
            window.click("cancel-playlist", cx);
            assert!(!view.read(cx).playlist_loading);
            assert!(view.read(cx).search_sequence > sequence);
            assert_eq!(view.read(cx).online_results.len(), 120);
            view.update(cx, |view, cx| view.load_user_playlists(false, window, cx));
            window.render_frame(cx);
            assert!(view.read(cx).account_open);
            assert!(!view.read(cx).user_playlists_loading);
            window.find("qr-login");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn lyric_picker_marks_states_filters_sources_and_keeps_lyrics_while_switching(
        cx: &mut TestAppContext,
    ) {
        use crate::lyrics::{Candidate, LyricSource, Origin};
        use crate::{LyricPick, SourceResult};
        cx.update(gpui_kit::init);
        cx.update(crate::shortcuts::bind);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(true);
            view.update(cx, |view, cx| {
                let track = crate::library::demo_tracks()[0].clone();
                view.playback
                    .update(cx, |core, cx| core.enqueue(vec![track], false, cx))
                    .unwrap();
                view.receive_playback(window, cx);
                view.lyrics = crate::Lyrics::parse("[00:01.00]一\n[00:05.00]二", "", "").unwrap();
                view.lyrics.origin = Some(Origin::sample(
                    LyricSource::Kugou,
                    Some("晴天 · 周杰伦"),
                    true,
                ));
                view.lyrics_loaded = true;
                view.lyrics_open = true;
                let same = Candidate::sample(LyricSource::Qq, "晴天", "周杰伦", Some(100));
                let chosen = Candidate::sample(LyricSource::Kugou, "晴天", "周杰伦", Some(72));
                let live = Candidate::sample(LyricSource::Qishui, "晴天 (Live)", "周杰伦", None);
                view.lyrics_choice = Some(chosen.clone());
                view.lyrics_picker.open = true;
                view.lyrics_picker.sources = vec![
                    (
                        LyricSource::Netease,
                        SourceResult::Failed("网易云请求失败或超时".into()),
                    ),
                    (LyricSource::Qq, SourceResult::Ready(vec![same])),
                    (LyricSource::Kugou, SourceResult::Ready(vec![chosen])),
                    (LyricSource::Qishui, SourceResult::Ready(vec![live.clone()])),
                ];
                view.lyrics_picker.failure =
                    Some((LyricPick::Version(live), "该版本没有歌词".into()));
            });
            window.render_frame(cx);
            window.find("lyric-picker");
            window.find("lyric-version-auto");
            window.find("lyric-filter-all");
            for index in 0..3usize {
                window.find(("lyric-version", index));
            }
            // 失败的来源可单独查看原因，此时没有可选版本。
            window.click(("lyric-filter", 0usize), cx);
            window.render_frame(cx);
            assert_eq!(
                view.read(cx).lyrics_picker.filter,
                Some(LyricSource::Netease)
            );
            assert!(window.try_find(("lyric-version", 0usize)).is_none());
            window.click("lyric-filter-all", cx);
            window.render_frame(cx);
            // 按评分排序：第二项是手动选定的酷狗版本，再点不会重复请求。
            window.click(("lyric-version", 1usize), cx);
            assert!(view.read(cx).lyrics_pending.is_none());
            // 换回自动：载入期间仍显示原歌词，并在该项上标出载入中。
            window.click("lyric-version-auto", cx);
            assert!(matches!(
                view.read(cx).lyrics_pending,
                Some(LyricPick::Auto)
            ));
            window.render_frame(cx);
            window.find(("lyric", 0usize));
            // Esc 先收起面板，歌词页仍打开；再次打开沿用本曲结果，不重新搜索。
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_picker.open);
            assert!(view.read(cx).lyrics_open);
            assert_eq!(view.read(cx).lyrics_picker.sources.len(), 4);
            // 换歌后清空选择、结果与载入中的版本，不带到下一首。
            view.update(cx, |view, _| view.reset_lyrics(false));
            let view = view.read(cx);
            assert!(view.lyrics_choice.is_none() && view.lyrics_pending.is_none());
            assert!(view.lyrics_picker.sources.is_empty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn lyric_preview_requires_confirmation_and_discards_old_results(cx: &mut TestAppContext) {
        use crate::LyricPreview;
        use crate::lyrics::{Candidate, LyricSource};
        cx.update(gpui_kit::init);
        cx.update(crate::shortcuts::bind);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(true);
            let candidate = Candidate::sample(LyricSource::Qq, "预览歌曲", "歌手", Some(100));
            view.update(cx, |view, _| {
                view.lyrics_open = true;
                view.lyrics_loaded = true;
                view.lyrics = crate::Lyrics::parse("[00:01]原歌词", "", "").unwrap();
                view.lyrics_offset_ms = 500;
                view.lyrics_picker.open = true;
                view.lyrics_picker.preview_serial = 2;
                view.lyrics_picker.preview = Some(LyricPreview {
                    candidate: candidate.clone(),
                    result: None,
                });
                view.receive_lyric_preview(
                    1,
                    Ok(crate::Lyrics::parse("[00:01]过期", "", "").unwrap()),
                );
                assert!(
                    view.lyrics_picker
                        .preview
                        .as_ref()
                        .unwrap()
                        .result
                        .is_none()
                );
                view.receive_lyric_preview(2, Err("网络超时".into()));
            });
            window.render_frame(cx);
            window.find("retry-lyric-preview");
            assert!(window.try_find("use-lyric-preview").is_none());
            assert_eq!(view.read(cx).lyrics.lines[0].text, "原歌词");
            // 自动模式本来就生效时，点自动仍应退出候选预览，但不重新联网。
            window.click("lyric-version-auto", cx);
            assert!(view.read(cx).lyrics_picker.preview.is_none());
            assert!(view.read(cx).lyrics_pending.is_none());
            view.update(cx, |view, _| {
                view.lyrics_picker.preview_serial = 2;
                view.lyrics_picker.preview = Some(LyricPreview {
                    candidate: candidate.clone(),
                    result: None,
                });
                view.receive_lyric_preview(
                    2,
                    Ok(crate::Lyrics::parse("[00:01]新歌词", "", "").unwrap()),
                );
                assert_eq!(view.lyrics.lines[0].text, "原歌词");
                assert_eq!(view.lyrics_picker.formats[0].1, "逐行");
            });
            window.render_frame(cx);
            window.click("use-lyric-preview", cx);
            let state = view.read(cx);
            assert_eq!(state.lyrics.lines[0].text, "新歌词");
            assert!(state.lyrics_choice.as_ref().unwrap().same(&candidate));
            assert_eq!(state.lyrics_offset_ms, 0);
            assert!(state.lyrics_pending.is_none());
            assert!(state.lyrics_picker.preview.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn manual_lyric_browsing_pauses_follow_until_resumed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, _| {
                view.lyrics =
                    crate::Lyrics::parse("[00:01.00]一\n[00:05.00]二\n[00:09.00]三", "", "")
                        .unwrap();
                view.lyrics_loaded = true;
                view.lyrics_open = true;
                view.queue_open = false;
                let session = view.playback_state.session;
                view.playback_state.snapshot.session = session;
                view.playback_state.snapshot.duration = Some(std::time::Duration::from_secs(60));
                view.playback_state.snapshot.position = std::time::Duration::from_secs(6);
                view.sync_lyrics();
                assert_eq!(view.lyrics_current, Some(1));
                // 手动浏览期间当前句照常更新（高亮仍正确），只是不再自动滚动。
                view.lyrics_browsing = true;
                view.playback_state.snapshot.position = std::time::Duration::from_secs(10);
                view.sync_lyrics();
                assert_eq!(view.lyrics_current, Some(2));
                assert!(view.lyrics_browsing);
                // 悬停提示的跳转时间与点击定位使用同一换算。
                assert_eq!(
                    view.lyric_target(0),
                    Some(std::time::Duration::from_secs(1))
                );
                view.lyrics_offset_ms = 250;
                assert_eq!(
                    view.lyric_target(0),
                    Some(std::time::Duration::from_millis(750))
                );
            });
            window.render_frame(cx);
            cx.set_reduce_motion(true);
            window.click("follow-lyrics", cx);
            assert!(!view.read(cx).lyrics_browsing);
            window.render_frame(cx);
            assert!(window.try_find("follow-lyrics").is_none());
            view.update(cx, |view, _| {
                view.lyrics_browsing = true;
                view.reset_lyrics(false);
                assert!(!view.lyrics_browsing);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn following_the_next_line_scrolls_and_lines_glide_back_in_order(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        let text: String = (0..30)
            .map(|second| format!("[00:{second:02}.00]第{second}句\n"))
            .collect();
        cx.update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(false);
            view.update(cx, |view, _| {
                view.lyrics = crate::Lyrics::parse(&text, "", "").unwrap();
                view.lyrics_loaded = true;
                view.lyrics_open = true;
                let session = view.playback_state.session;
                view.playback_state.snapshot.session = session;
                view.playback_state.snapshot.duration = Some(std::time::Duration::from_secs(60));
            });
            window.render_frame(cx);
            view.update(cx, |view, _| {
                view.playback_state.snapshot.position = std::time::Duration::from_millis(10_500);
                view.sync_lyrics();
            });
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(800));
        let settled = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let row = window.find(("lyric", 10usize)).bounds();
                let view_bounds = view.read(cx).lyrics_scroll.0.borrow().base_handle.bounds();
                // 当前句停在视口偏上处。
                let center = f32::from(row.center().y - view_bounds.origin.y);
                let ratio = center / f32::from(view_bounds.size.height);
                assert!((ratio - crate::LYRICS_ANCHOR).abs() < 0.05, "{ratio}");
                view.update(cx, |view, _| {
                    view.playback_state.snapshot.position =
                        std::time::Duration::from_millis(11_500);
                    view.sync_lyrics();
                });
                window.render_frame(cx);
                row
            })
            .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(120));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 自然推进到下一句：列表在滚动途中，后面的行比已唱过的行滞后（位于列表位置下方）。
            let view = view.read(cx);
            let now = view.lyrics_frame.unwrap();
            assert_eq!(view.lyrics_follow.lag(8, now), 0.0);
            assert!(view.lyrics_follow.lag(14, now) > view.lyrics_follow.lag(11, now));
            assert!(view.lyrics_follow.lag(11, now) > 0.0);
            let row = window.find(("lyric", 11usize)).bounds();
            assert!(row.origin.y > settled.origin.y, "仍在从旧位置滑向新位置");
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1_000));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let row = window.find(("lyric", 11usize)).bounds();
            assert_eq!(row.origin.y, settled.origin.y);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn resuming_restored_song_keeps_word_lyrics_but_switching_song_clears_them(
        cx: &mut TestAppContext,
    ) {
        use crate::lyrics::{Candidate, LyricSource, LyricWord};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.playback
                    .update(cx, |core, cx| {
                        core.enqueue(crate::library::demo_tracks(), false, cx)
                    })
                    .unwrap();
                view.receive_playback(window, cx);
                assert!(view.playback_state.restored);
                let chosen = Candidate::sample(LyricSource::Kugou, "本曲", "歌手", Some(100));
                view.lyrics = crate::Lyrics::parse("[00:01]你好", "", "").unwrap();
                view.lyrics.lines[0].words = vec![LyricWord {
                    start: std::time::Duration::from_millis(1000),
                    end: std::time::Duration::from_millis(2000),
                    range: 0..6,
                }];
                view.lyrics_loaded = true;
                view.lyrics_choice = Some(chosen.clone());
                view.lyrics_offset_ms = 500;
                let session = view.playback_state.session;
                let generation = view
                    .lyrics_sequence
                    .load(std::sync::atomic::Ordering::Relaxed);
                view.playback
                    .update(cx, |core, cx| core.toggle(session, cx))
                    .unwrap();
                view.receive_playback(window, cx);
                assert_ne!(view.playback_state.session, session);
                assert!(!view.playback_state.restored);
                assert!(
                    view.lyrics_choice
                        .as_ref()
                        .is_some_and(|candidate| candidate.same(&chosen)),
                    "同曲首次恢复播放不能清掉手动歌词选择"
                );
                assert_eq!(view.lyrics.format_label(), "逐字");
                assert!(view.lyrics_loaded);
                assert_eq!(view.lyrics_offset_ms, 500);
                assert!(
                    view.lyrics_sequence
                        .load(std::sync::atomic::Ordering::Relaxed)
                        > generation
                );
                let queue = view.playback_state.queue.clone();
                let session = view.playback_state.session;
                view.playback
                    .update(cx, |core, cx| core.play_queued(session, &queue, 1, cx))
                    .unwrap();
                view.receive_playback(window, cx);
                assert!(view.lyrics_choice.is_none());
                assert!(view.lyrics.is_empty());
                assert_eq!(view.lyrics_offset_ms, 0);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn karaoke_redraws_only_while_the_current_line_is_sung(cx: &mut TestAppContext) {
        use std::time::Duration;
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        let word = |start: u64, end: u64, range: std::ops::Range<usize>| crate::lyrics::LyricWord {
            start: Duration::from_millis(start),
            end: Duration::from_millis(end),
            range,
        };
        cx.update_window(handle, |_, window, cx| {
            cx.set_reduce_motion(false);
            view.update(cx, |view, _| {
                view.lyrics =
                    crate::Lyrics::parse("[00:01.00]你好\n[00:05.00]再见", "", "").unwrap();
                view.lyrics.lines[0].words = vec![word(1000, 1400, 0..3), word(1400, 2000, 3..6)];
                view.lyrics_loaded = true;
                view.lyrics_open = true;
                let session = view.playback_state.session;
                view.playback_state.snapshot.session = session;
                view.playback_state.snapshot.duration = Some(Duration::from_secs(60));
                view.playback_state.snapshot.position = Duration::from_millis(1200);
                view.playback_state.snapshot.playing = true;
            });
            window.render_frame(cx);
            let state = view.read(cx);
            assert_eq!(state.lyrics_current, Some(0));
            assert!(state.lyrics_clock >= Some(Duration::from_millis(1200)));
            assert!(state.lyrics_tick.is_some(), "唱到一半时按需重绘");
            // 暂停后不再出帧，填色停在当前位置。
            view.update(cx, |view, _| view.playback_state.snapshot.playing = false);
            window.render_frame(cx);
            let state = view.read(cx);
            assert!(state.lyrics_tick.is_none());
            assert_eq!(state.lyrics_clock, Some(Duration::from_millis(1200)));
            // 唱完整句后即使仍在播放也不再重绘。
            view.update(cx, |view, _| {
                view.playback_state.snapshot.playing = true;
                view.playback_state.snapshot.position = Duration::from_millis(3000);
            });
            window.render_frame(cx);
            assert!(view.read(cx).lyrics_tick.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn perf_overlay_follows_switch_and_measures_frames(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        // 全局开关的观察者在本次更新结束后才执行，所以切换与检查分两次更新。
        cx.update(|cx| {
            assert!(view.read(cx).perf.is_none());
            crate::perf::toggle(cx);
        });
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).perf_task.is_some());
            window.render_frame(cx);
            let perf = view.read(cx).perf.clone().unwrap();
            perf.borrow_mut().sample();
            assert!(perf.borrow().snapshot().frames_per_sec > Some(0.0));
        })
        .unwrap();
        cx.update(crate::perf::toggle);
        cx.update(|cx| {
            assert!(view.read(cx).perf.is_none());
            assert!(view.read(cx).perf_task.is_none());
        });
    }
}
