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
mod popup;
mod providers;
mod qishui_modes;
mod qishui_shelf;
mod search_page;
mod segment_strip;
mod shortcuts;
mod storage;
#[cfg(target_os = "macos")]
mod system_media;
#[cfg(target_os = "windows")]
mod tray_panel;
#[cfg(target_os = "windows")]
mod windows_tray;
// 目前只有 macOS 的系统集成使用定位指令和播放状态推送。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod transport;
mod ui;
mod view_components;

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
    DiscoveryContent, DiscoveryPlaylist, PlaylistPage, Providers, QqMethod, QqQr, QrLogin,
    QrStatus, UserPlaylistPage,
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
    Qishui,
    /// 搜索页；结果按平台分别保存在 `search_page`。
    Search,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Explore,
    Library,
    Search,
}

/// 一次扫码登录的目标平台与方式；账号页与各处“登录”入口都通过它打开同一个扫码弹层。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum QrTarget {
    Netease,
    Qq(QqMethod),
    Qishui,
}

impl QrTarget {
    pub(crate) fn for_source(source: OnlineSource) -> Self {
        match source {
            OnlineSource::Netease => Self::Netease,
            OnlineSource::Qq => Self::Qq(QqMethod::Qq),
        }
    }

    fn source(self) -> Option<OnlineSource> {
        match self {
            Self::Netease => Some(OnlineSource::Netease),
            Self::Qq(_) => Some(OnlineSource::Qq),
            Self::Qishui => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Netease => "网易云音乐",
            Self::Qq(_) => "QQ 音乐",
            Self::Qishui => "汽水音乐",
        }
    }

    fn mark(self, size: f32) -> AnyElement {
        let logo = self
            .source()
            .map(interface::source_logo)
            .unwrap_or("branding/qishui.png");
        img(logo).size(px(size)).rounded_full().into_any_element()
    }

    /// “打开 X 扫一扫”里的 X。
    fn scanner(self) -> &'static str {
        match self {
            Self::Netease => "网易云音乐 App",
            Self::Qq(method) => method.scanner(),
            Self::Qishui => "抖音 App",
        }
    }

    /// 账号菜单按此顺序列出平台；接入新平台时在这里加一项。
    const ALL: [Self; 3] = [Self::Netease, Self::Qq(QqMethod::Qq), Self::Qishui];

    /// 控件 ID 用的短名。
    fn key(self) -> &'static str {
        match self {
            Self::Netease => "netease",
            Self::Qq(_) => "qq",
            Self::Qishui => "qishui",
        }
    }
}

enum QrAttempt {
    Netease(QrLogin),
    Qq(QqQr),
    Qishui(providers::qishui::QishuiQr),
}

impl QrAttempt {
    fn matrix(&self) -> Result<(usize, Vec<bool>), String> {
        match self {
            Self::Netease(login) => providers::qr_modules(&login.url),
            Self::Qq(login) => Ok(login.matrix.clone()),
            Self::Qishui(login) => providers::qr_modules(&login.url),
        }
    }

    fn cancel(&self, providers: &Providers) -> bool {
        match self {
            Self::Netease(login) => providers.netease_qr_cancel(login),
            Self::Qq(login) => providers.qq_qr_cancel(login),
            Self::Qishui(login) => {
                providers.qishui.cancel(login);
                false
            }
        }
    }

    fn poll(&self, providers: &Providers) -> Result<QrStatus, String> {
        match self {
            Self::Netease(login) => providers.netease_qr_poll(login),
            Self::Qq(login) => providers.qq_qr_poll(login),
            Self::Qishui(login) => providers.qishui.poll(login),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum QrPhase {
    Loading,
    Waiting,
    Scanned(Option<String>),
    /// 过期或失败：二维码不再可用，附原因，可一键刷新。
    Stale(String),
    Done(String),
}

// 扫码弹层的视图状态；凭据只在核验后提交到应用级 Providers。
struct QrPanel {
    target: QrTarget,
    width: usize,
    modules: Arc<Vec<bool>>,
    phase: QrPhase,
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

// 弹层被替换、关闭或窗口释放时，在途的轮询不能再提交授权。
impl Drop for QrPanel {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// 打开歌单或专辑时从卡片带入的摘要：详情返回前先撑起页头，不出现整页“正在打开”。
/// 只属于视图；新的打开、读取推荐与切换分类都会清除，迟到的旧回执另由请求序号丢弃。
#[derive(Clone)]
struct CollectionPreview {
    kind: &'static str,
    title: String,
    creator: String,
    cover_url: Option<String>,
    count: Option<usize>,
}

/// 可从返回历史重新打开的平台详情。歌单、专辑与歌手的 ID 分开保存，不互相转用。
#[derive(Clone)]
enum Detail {
    QishuiPlaylist {
        item: providers::qishui::PlaylistItem,
        epoch: u64,
    },
    Playlist {
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
        page: Page,
    },
    Discovery {
        source: OnlineSource,
        id: &'static str,
    },
    Album {
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
    },
    Artist {
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
        /// 离开时停留在专辑分区。
        albums: bool,
    },
}

struct Route {
    page: Page,
    filter: Filter,
    detail: Option<Detail>,
    library_source: OnlineSource,
    library_qishui: bool,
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

const QUEUE_ROW_HEIGHT: f32 = 54.0;

fn scroll_to_playing_queue_row(scroll: &UniformListScrollHandle, current: usize, count: usize) {
    if count - current <= 2 {
        scroll.scroll_to_item_strict(count - 1, ScrollStrategy::Bottom);
    } else {
        scroll.scroll_to_item_strict(current, ScrollStrategy::Center);
    }
}

struct QueueReorder {
    from: usize,
    target: usize,
    grab: Point<Pixels>,
    motion: Rc<RefCell<motion::QueueDragMotion>>,
}

impl QueueReorder {
    fn target(&self, pointer: Point<Pixels>, scroll: &ScrollHandle, count: usize) -> Option<usize> {
        let bounds = scroll.bounds();
        if count == 0 || !bounds.contains(&pointer) {
            return None;
        }
        let center =
            pointer.y - self.grab.y - bounds.top() - scroll.offset().y + px(QUEUE_ROW_HEIGHT / 2.0);
        Some(((f32::from(center) / QUEUE_ROW_HEIGHT).floor() as usize).min(count - 1))
    }

    fn displacement(&self, index: usize) -> Pixels {
        if self.from < index && index <= self.target {
            px(-QUEUE_ROW_HEIGHT)
        } else if self.target <= index && index < self.from {
            px(QUEUE_ROW_HEIGHT)
        } else {
            px(0.0)
        }
    }

    fn landing(&self, target: usize, scroll: &ScrollHandle, cx: &App) -> motion::QueueLanding {
        let slot = scroll.bounds().origin
            + point(
                px(0.0),
                scroll.offset().y + px(QUEUE_ROW_HEIGHT * target as f32),
            );
        motion::QueueLanding::new(target, self.motion.borrow().pose, slot, cx)
    }
}

struct QueueDrag {
    queue: Arc<Vec<Track>>,
    session: u64,
    index: usize,
}

struct QueueDragPreview {
    track: Track,
    artwork: Entity<artwork::ArtworkCache>,
    width: Pixels,
    grab: Point<Pixels>,
    motion: Rc<RefCell<motion::QueueDragMotion>>,
}

impl Render for QueueDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        let pointer_origin = window.mouse_position() - self.grab;
        let pose = self.motion.borrow_mut().frame(pointer_origin, window, cx);
        let height = px(QUEUE_ROW_HEIGHT - 2.0);
        let growth = pose.scale - 1.0;
        // GPUI 已把拖影放在指针下方，这里只应用平滑跟手和中心缩放的相对位移。
        let offset =
            pose.origin - pointer_origin - point(self.width * growth / 2.0, height * growth / 2.0);
        let width = self.width * pose.scale;
        let content_shift = motion::queue_content_shift(width, pose.scale, pose.tilt);
        let cover = self.track.cover_url.as_deref().and_then(|url| {
            self.artwork.update(cx, |cache, cx| {
                cache.get(url, artwork::ArtworkSize::for_edge(36.0), cx)
            })
        });
        h_flex()
            .relative()
            .left(offset.x)
            .top(offset.y)
            .w(width)
            .h(height * pose.scale)
            .px(px(8.0 * pose.scale))
            .gap(px(8.0 * pose.scale))
            .child(motion::queue_drag_surface(p, pose.tilt, 1.0))
            .child(ui::glyph("icons/grip-vertical.svg", 13.0 * pose.scale).text_color(p.secondary))
            .child(
                div()
                    .relative()
                    .top(content_shift.cover)
                    .size(px(36.0 * pose.scale))
                    .flex_shrink_0()
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(Hsla::from(rgb(self.track.color)).opacity(0.18))
                    .child(if let Some(cover) = cover {
                        img(cover)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .into_any_element()
                    } else {
                        ui::glyph("icons/music.svg", 14.0)
                            .text_color(p.tertiary)
                            .into_any_element()
                    }),
            )
            .child(
                v_flex()
                    .relative()
                    .top(content_shift.text)
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.0 * pose.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .truncate()
                            .child(self.track.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0 * pose.scale))
                            .text_color(p.secondary)
                            .truncate()
                            .child(self.track.artist.clone()),
                    ),
            )
            .child(
                div()
                    .relative()
                    .top(content_shift.trailing)
                    .flex_shrink_0()
                    .text_size(px(11.0 * pose.scale))
                    .text_color(p.secondary)
                    .child(self.track.duration.map_or_else(|| "—".into(), format_time)),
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
    navigation_back: Vec<Route>,
    navigation_forward: Vec<Route>,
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
    qishui_shelf: Option<qishui_shelf::Shelf>,
    qishui_playlist_request: Option<Arc<()>>,
    qishui_playlist_next: Option<providers::qishui::PlaylistDetailCursor>,
    qishui_modes: qishui_modes::ModePage,
    qr: Option<QrPanel>,
    cookie_open: bool,
    cookie_error: Option<String>,
    cookie_source: OnlineSource,
    qr_sequence: u64,
    qr_task: Option<Task<()>>,
    search_sequence: u64,
    /// 搜索页的关键词、各平台结果与热搜；只在本次运行内保留。
    search_page: search_page::SearchPage,
    lyrics: Lyrics,
    lyrics_open: bool,
    lyrics_deck_collapsed: bool,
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
    /// 按住偏移步进键时的连续调整任务；`held` 表示这次按住已经连续调整过，松开时不再补一步。
    lyrics_offset_hold: Option<Task<()>>,
    lyrics_offset_held: bool,
    lyrics_scroll: UniformListScrollHandle,
    /// 用户手动滚动歌词后暂停自动跟随，直到点“回到当前句”、点击某句或换歌。
    lyrics_browsing: bool,
    /// 自动跟随的滚动动画；`lyrics_frame` 为本帧时钟，供各行计算错峰滞后。
    lyrics_follow: motion::LyricFollow,
    lyrics_frame: Option<std::time::Instant>,
    /// 逐字填色：回执间外推的播放位置、本帧换算偏移后的歌词时钟、本帧是否为填色续帧。
    lyrics_karaoke: motion::KaraokeClock,
    lyrics_clock: Option<Duration>,
    lyrics_singing: bool,
    /// 歌词工具列：是否显示、指针是否停在列上、淡出时刻与等待它的唯一计时任务。
    lyrics_rail_awake: bool,
    lyrics_rail_hovered: bool,
    lyrics_rail_until: std::time::Instant,
    lyrics_rail_sleep: Option<Task<()>>,
    queue_scroll: UniformListScrollHandle,
    queue_drag: Option<QueueReorder>,
    queue_landing: Option<motion::QueueLanding>,
    queue_layout_revision: usize,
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
    /// 当前从卡片打开的平台详情；记入返回历史，后退时据此重新打开。切换分类即清除。
    detail: Option<Detail>,
    /// 歌手详情的专辑分区；只在 `detail` 为歌手时存在。
    artist: Option<search_page::ArtistAlbums>,
    track_menu: Option<TrackMenu>,
    /// 本地音乐的“添加”菜单。
    library_add_open: bool,
    /// 最近播放的清空确认；点外部、Esc 或切换分类都算取消。
    recent_clear_confirm: bool,
    /// 我的库歌单/收藏所读的平台：最近一次在探索页或平台 dock 选中的平台。
    library_source: OnlineSource,
    library_qishui: bool,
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
    drag_session: Option<u64>,
    progress_seek: Option<ProgressSeek>,
    importing: bool,
    import_cancel: Option<Arc<AtomicBool>>,
    message: Option<String>,
    /// 性能浮层；关闭时为 None，且不保留采样任务。
    perf: Option<Rc<RefCell<perf::Monitor>>>,
    perf_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

struct ProgressSeek {
    session: u64,
    revision: u64,
    position: Duration,
}

impl Drop for MusicDemo {
    fn drop(&mut self) {
        self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
        self.lyrics_search_sequence.fetch_add(1, Ordering::Relaxed);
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("输入关键词"));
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
        let queue_scroll = UniformListScrollHandle::new();
        if let Some(current) = playback_state.current {
            scroll_to_playing_queue_row(&queue_scroll, current, playback_state.queue.len());
        }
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
                    InputEvent::Change => cx.notify(),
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
                        this.drag_session.get_or_insert(this.playback_state.session);
                        cx.notify();
                    }
                    SliderEvent::Release(value) => {
                        let expected = this.drag_session.take();
                        if expected != Some(this.playback_state.session)
                            || this.playback_state.snapshot.session != this.playback_state.session
                        {
                            this.receive_playback(window, cx);
                            return;
                        }
                        let Some(position) = this
                            .playback_state
                            .snapshot
                            .duration
                            .and_then(|duration| position_at_percent(duration, value.end()))
                        else {
                            this.receive_playback(window, cx);
                            return;
                        };
                        let session = this.playback_state.session;
                        let result = this
                            .playback
                            .update(cx, |core, cx| core.seek(session, position, cx));
                        if result.is_ok() {
                            let state = this.playback.read(cx).state();
                            this.progress_seek = (!state.restored).then_some(ProgressSeek {
                                session,
                                revision: state.pending,
                                position,
                            });
                        }
                        this.acknowledge(result, window, cx);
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
        ui::sync_appearance(window, cx);
        // 更新失焦弱化。
        subscriptions.push(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        let focus = cx.focus_handle();
        // 主视图持有根焦点：没有输入框聚焦时 ⌘F 等快捷键仍能派发到这里。
        window.focus(&focus, cx);
        let mut this = Self {
            focus,
            page: Page::Explore,
            home: true,
            navigation_back: Vec::new(),
            navigation_forward: Vec::new(),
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
            qishui_shelf: None,
            qishui_playlist_request: None,
            qishui_playlist_next: None,
            qishui_modes: Default::default(),
            qr: None,
            cookie_open: false,
            cookie_error: None,
            cookie_source: OnlineSource::Netease,
            qr_sequence: 0,
            qr_task: None,
            search_sequence: 0,
            search_page: search_page::SearchPage::new(OnlineSource::Netease),
            lyrics: Lyrics::default(),
            lyrics_open: false,
            lyrics_deck_collapsed: false,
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
            lyrics_offset_hold: None,
            lyrics_offset_held: false,
            lyrics_scroll: UniformListScrollHandle::new(),
            lyrics_browsing: false,
            lyrics_follow: motion::LyricFollow::default(),
            lyrics_frame: None,
            lyrics_karaoke: motion::KaraokeClock::default(),
            lyrics_clock: None,
            lyrics_singing: false,
            lyrics_rail_awake: true,
            lyrics_rail_hovered: false,
            lyrics_rail_until: std::time::Instant::now(),
            lyrics_rail_sleep: None,
            queue_scroll,
            queue_drag: None,
            queue_landing: None,
            queue_layout_revision: 0,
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
            detail: None,
            artist: None,
            track_menu: None,
            library_add_open: false,
            recent_clear_confirm: false,
            library_source: OnlineSource::Netease,
            library_qishui: false,
            library_shelf: None,
            library_albums: false,
            album_shelf: None,
            library_section: Filter::Playlists,
            library_shelf_cancel: None,
            search,
            progress,
            volume,
            drag_session: None,
            progress_seek: None,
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
            self.queue_layout_revision = self.queue_layout_revision.wrapping_add(1);
        }
        if changed_queue || changed_song {
            self.cancel_queue_drag(window, cx);
            self.queue_landing = None;
        }
        // 只在选中新的播放项时跟随，保留手动浏览和拖动排序的位置。
        if let Some(current) = state.current
            && (self.playback_state.current.is_none()
                || (changed_song && (changed_current || changed_queue)))
        {
            scroll_to_playing_queue_row(&self.queue_scroll, current, state.queue.len());
        }
        if self.progress_seek.as_ref().is_some_and(|seek| {
            // 在线解码器接到指令后仍可能在等数据，此时回执里的位置还是旧的。
            seek.session != state.session
                || (state.snapshot.session == seek.session
                    && state.snapshot.revision >= seek.revision
                    && !state.snapshot.seeking)
        }) {
            self.progress_seek = None;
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
        if self.drag_session != Some(self.playback_state.session) {
            let position = self.playback_position(cx);
            let value = self
                .playback_state
                .snapshot
                .duration
                .filter(|duration| !duration.is_zero())
                .map_or(0.0, |duration| {
                    (position.as_secs_f64() / duration.as_secs_f64() * 100.0).clamp(0.0, 100.0)
                        as f32
                });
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

    fn playback_position(&self, cx: &App) -> Duration {
        let state = &self.playback_state;
        if state.loading() {
            return Duration::ZERO;
        }
        if self.drag_session == Some(state.session) {
            return state
                .snapshot
                .duration
                .and_then(|duration| {
                    position_at_percent(duration, self.progress.read(cx).value().end())
                })
                .unwrap_or(state.snapshot.position);
        }
        self.progress_seek
            .as_ref()
            .map_or(state.snapshot.position, |seek| seek.position)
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
        } else if self.selected_source().is_some() || self.on_qishui_detail() {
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
        let tracks_changed = !Arc::ptr_eq(&self.tracks, library.tracks());
        let changed = match self.filter {
            Filter::Local => tracks_changed,
            Filter::Recent => !Arc::ptr_eq(&self.recent, library.recent()),
            _ => false,
        };
        if tracks_changed {
            self.tracks = library.tracks().clone();
            library::sync_liked(
                &self.tracks,
                self.online_results
                    .iter_mut()
                    .chain(self.search_page.tracks_mut()),
            );
        }
        self.recent = library.recent().clone();
        if changed {
            self.rebuild_track_list();
        }
    }

    fn replace_online_results(&mut self, tracks: Vec<Track>) {
        // 列表整体换了，菜单记录的下标不再可靠。
        self.track_menu = None;
        self.online_results = tracks;
        if self.selected_source().is_some() || self.on_qishui_detail() {
            self.rebuild_track_list();
        }
    }

    fn current_track(&self) -> Option<&Track> {
        self.playback_state
            .current
            .and_then(|index| self.playback_state.queue.get(index))
    }

    fn select_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.qishui_modes = Default::default();
        self.cancel_home();
        self.search_sequence += 1;
        self.clear_discovery();
        self.online_results.clear();
        self.playlist = None;
        self.playlist_loading = false;
        // 旧的歌单架/推荐读取随序号失效（其回执先复位标志再核对序号），不能挡住新分类的读取。
        self.user_playlists_loading = false;
        self.discovery_loading = false;
        self.user_playlists = None;
        self.user_playlists_open = false;
        self.dismiss_qr(cx);
        self.account_open = false;
        self.qishui_shelf = None;
        self.qishui_playlist_request = None;
        self.qishui_playlist_next = None;
        self.library_sort_open = false;
        self.library_add_open = false;
        self.recent_clear_confirm = false;
        self.collection_preview = None;
        self.detail = None;
        self.artist = None;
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
        } else if self.selected_source().is_some() || filter == Filter::Qishui {
            Page::Explore
        } else {
            Page::Library
        };
        self.home = self.page == Page::Explore;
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
        self.dismiss_qr(cx);
        self.account_open = false;
        self.playlist = None;
        self.collection_preview = None;
        self.replace_online_results(Vec::new());
        self.discovery_items = None;
        self.discovery_title = Some(surface.title.into());
        self.detail = Some(Detail::Discovery { source, id });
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
                library::sync_liked(&self.tracks, &mut tracks);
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
        let id = playlist.id;
        self.playlist_input
            .update(cx, |input, cx| input.set_value(id.clone(), window, cx));
        let sequence = self.search_sequence;
        self.open_playlist_with(preview.clone(), window, cx);
        if self.search_sequence != sequence {
            self.detail = Some(Detail::Playlist {
                source: playlist.source,
                id,
                preview,
                page: self.page,
            });
        }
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
        let (columns, width) = view_components::card_columns(inner);
        view_components::cover_grid(
            "discovery-playlists",
            count,
            (columns, width),
            &self.playlists_scroll,
            move |this, indices, cx| {
                let items = this.discovery_items.as_deref().unwrap_or_default();
                let mut cards = Vec::new();
                for index in indices {
                    let Some(playlist) = items.get(index) else {
                        break;
                    };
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
                        .on_click(cx.listener({
                            let playlist = playlist.clone();
                            move |this, _, window, cx| {
                                this.open_discovery_playlist(playlist.clone(), window, cx)
                            }
                        })),
                    );
                }
                cards
            },
            cx,
        )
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
        library::sync_liked(&self.tracks, &mut page.tracks);
        if append {
            page.skipped += self.playlist.as_ref().map_or(0, |page| page.skipped);
            let start = self.online_results.len();
            if self.selected_source().is_some() || self.on_qishui_detail() {
                for (offset, track) in page.tracks.iter().enumerate() {
                    self.track_list.push(start + offset, track, false);
                }
            }
            self.online_results.append(&mut page.tracks);
            if (self.selected_source().is_some() || self.on_qishui_detail())
                && self.track_list.current_row.is_none()
            {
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
                    OnlineSource::Qq => "请先扫码登录 QQ 音乐，再打开我的歌单",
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
        self.dismiss_qr(cx);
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
        let has_more = self.has_more_playlist_tracks();
        let resumable = has_more && !self.playlist_loading;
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
        } else if !has_more && let Some(total) = page.total.filter(|total| *total > page.loaded) {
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
                                if this.on_qishui_detail() {
                                    this.resume_qishui_playlist(window, cx);
                                } else {
                                    this.load_playlist(true, window, cx);
                                }
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn has_more_playlist_tracks(&self) -> bool {
        self.qishui_playlist_next.is_some()
            || self
                .playlist
                .as_ref()
                .is_some_and(|page| page.next.is_some())
    }

    fn playlist_incomplete(&self) -> bool {
        self.playlist_loading
            || self.has_more_playlist_tracks()
            || self.playlist.as_ref().is_some_and(|page| {
                page.limited || page.total.is_some_and(|total| total > page.loaded)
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
            self.lyrics_offset_hold = None;
            self.lyrics_offset_hold = None;
        }
        self.lyrics_picker = LyricPicker::default();
        self.lyrics_current = None;
        self.lyrics_karaoke = motion::KaraokeClock::default();
        self.lyrics_clock = None;
        self.lyrics_singing = false;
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
        self.lyrics_offset_hold = None;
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

    /// 按住步进键：先等一小会儿，再按固定节奏连续调整，松开或移出时由调用方丢弃任务。
    fn hold_lyrics_offset(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.lyrics_offset_held = false;
        self.lyrics_offset_hold = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(420))
                .await;
            loop {
                let alive = view
                    .update(cx, |this, cx| {
                        this.lyrics_offset_held = true;
                        this.offset_lyrics(delta, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
            }
        }));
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

    /// 逐字填色：当前句播放中且未唱完时随屏幕刷新出帧（与切句滚动同一机制，节奏与显示同步，
    /// 不再用定时器）；暂停、唱完、隐藏或减少动态时不出帧。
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
        self.lyrics_singing = singing;
        if singing {
            window.request_animation_frame();
        }
    }

    /// 显示歌词工具列并重新计时；静止 `LYRICS_RAIL_IDLE` 后淡出。指针停在列上或
    /// 版本、设置浮层打开时不隐藏，关闭后等下一次移动再计时。
    pub(crate) fn wake_lyrics_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.lyrics_rail_awake {
            self.lyrics_rail_awake = true;
            cx.notify();
        }
        // 移动只推后淡出时刻；同一时间只有一个计时任务，到点再看是否被推后。
        self.lyrics_rail_until = std::time::Instant::now() + motion::LYRICS_RAIL_IDLE;
        if self.lyrics_rail_sleep.is_some() {
            return;
        }
        self.lyrics_rail_sleep = Some(cx.spawn_in(window, async move |view, cx| {
            let mut wait = motion::LYRICS_RAIL_IDLE;
            loop {
                cx.background_executor().timer(wait).await;
                let next = view
                    .update(cx, |this, cx| {
                        let left = this
                            .lyrics_rail_until
                            .saturating_duration_since(std::time::Instant::now());
                        if !left.is_zero() {
                            return Some(left);
                        }
                        this.lyrics_rail_sleep = None;
                        if !(this.lyrics_rail_hovered
                            || this.lyrics_picker.open
                            || this.lyrics_settings_open)
                        {
                            this.lyrics_rail_awake = false;
                            cx.notify();
                        }
                        None
                    })
                    .ok()
                    .flatten();
                match next {
                    Some(left) => wait = left,
                    None => return,
                }
            }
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
            // Cookie 弹层开着时错误留在弹层里，否则落到页面提示。
            if self.cookie_open {
                self.cookie_error = Some(error);
            } else {
                self.message = Some(error);
            }
            cx.notify();
            return;
        }
        self.cookie_open = false;
        self.cookie_error = None;
        self.cookie_inputs[source.index()].update(cx, |input, cx| input.set_value("", window, cx));
        self.account_changed(
            source,
            Some(if clear {
                match source {
                    OnlineSource::Netease => "已退出网易云音乐，并删除本地保存的登录",
                    OnlineSource::Qq => "已退出 QQ 音乐，并删除本地保存的登录",
                }
            } else {
                "Cookie 已导入本次运行；登录与播放权限以平台实际响应为准"
            }),
            window,
            cx,
        );
    }

    // 账号变化后丢弃旧结果并停止该来源的播放；扫码进行中的旧授权由账号版本拒绝。
    fn account_changed(
        &mut self,
        source: OnlineSource,
        done: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.account_reset(source, done, cx) {
            self.receive_playback(window, cx);
        }
    }

    // 不依赖窗口的部分：清掉旧账号的结果并停止该来源的播放；播放状态随后由观察回调同步。
    fn account_reset(
        &mut self,
        source: OnlineSource,
        done: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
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
        let stopped = result.is_ok();
        self.message = if stopped {
            done.map(str::to_owned)
        } else {
            Some("账号已更新，播放停止指令暂未送达，请暂停播放".into())
        };
        cx.notify();
        stopped
    }

    /// 作废当前扫码并收起弹层；授权若已在后台提交，返回对应平台，调用方须按账号变化处理。
    fn retire_qr(&mut self) -> Option<OnlineSource> {
        self.qr_sequence += 1;
        self.qr_task = None;
        let mut panel = self.qr.take()?;
        let source = panel.target.source();
        source.filter(|_| panel.cancel())
    }

    /// 打开扫码弹层并开始取码；已有的扫码被替换并作废。
    pub(crate) fn start_qr(
        &mut self,
        target: QrTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 换码前旧授权恰好已提交：按登录成功处理，不再出新码。
        if let Some(source) = self.retire_qr() {
            self.account_changed(source, Some(QR_ALREADY_DONE), window, cx);
            return;
        }
        let sequence = self.qr_sequence;
        let providers = self.providers.clone();
        self.qr = Some(QrPanel {
            target,
            width: 0,
            modules: Arc::new(Vec::new()),
            phase: QrPhase::Loading,
            login: None,
        });
        // 二维码约 3 分钟过期；本地最多轮询 5 分钟，弹层关闭即停止。
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        self.qr_task = Some(cx.spawn_in(window, async move |view, cx| {
            let started = io_pool::run({
                let providers = providers.clone();
                move || {
                    let login = match target {
                        QrTarget::Netease => QrAttempt::Netease(providers.netease_qr_start()?),
                        QrTarget::Qq(method) => QrAttempt::Qq(providers.qq_qr_start(method)?),
                        QrTarget::Qishui => QrAttempt::Qishui(providers.qishui.start()?),
                    };
                    let matrix = login.matrix()?;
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
                        panel.phase = QrPhase::Waiting;
                        panel.login = Some((this.providers.clone(), login.clone()));
                        cx.notify();
                        true
                    });
                    if !shown.unwrap_or(false) {
                        // 弹层已不再显示这次扫码，阻止后续任何提交。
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
            while std::time::Instant::now() < deadline {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let current = view
                    .update(cx, |this, _| this.qr_sequence == sequence)
                    .unwrap_or(false);
                if !current {
                    return;
                }
                let result = io_pool::run({
                    let providers = providers.clone();
                    let login = login.clone();
                    move || login.poll(&providers)
                })
                .await;
                // None 继续轮询，Some(true) 为登录成功后稍作停留再关闭，Some(false) 结束。
                let next = view
                    .update_in(cx, |this, window, cx| {
                        if this.qr_sequence != sequence {
                            return Some(false);
                        }
                        let phase = match result {
                            Ok(QrStatus::Waiting) => QrPhase::Waiting,
                            Ok(QrStatus::Scanned(name)) => QrPhase::Scanned(name),
                            Ok(QrStatus::Expired) => {
                                this.finish_qr(sequence, "二维码已过期".into(), cx);
                                return Some(false);
                            }
                            Ok(QrStatus::LoggedIn { nickname, epoch }) => {
                                if let Some(panel) = this.qr.as_mut() {
                                    // 已提交：弹层关闭时的取消不再影响结果，也不重复提示。
                                    panel.login = None;
                                    panel.phase = QrPhase::Done(nickname);
                                }
                                // 若提交后凭据已变化，由后一次操作刷新界面。
                                match target.source() {
                                    Some(source) if this.providers.is_current(source, epoch) => {
                                        this.account_changed(source, None, window, cx);
                                    }
                                    _ => cx.notify(),
                                }
                                return Some(true);
                            }
                            Err(error) => {
                                this.finish_qr(sequence, error, cx);
                                return Some(false);
                            }
                        };
                        if let Some(panel) = this.qr.as_mut() {
                            panel.phase = phase;
                        }
                        cx.notify();
                        None
                    })
                    .unwrap_or(Some(false));
                match next {
                    None => {}
                    Some(false) => return,
                    Some(true) => {
                        cx.background_executor().timer(QR_DONE_LINGER).await;
                        view.update(cx, |this, cx| {
                            if this.qr_sequence == sequence {
                                this.qr = None;
                                cx.notify();
                            }
                        })
                        .ok();
                        return;
                    }
                }
            }
            view.update(cx, |this, cx| {
                this.finish_qr(sequence, "等待超时，请刷新二维码".into(), cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn finish_qr(&mut self, sequence: u64, reason: String, cx: &mut Context<Self>) {
        if self.qr_sequence != sequence {
            return;
        }
        if let Some(panel) = self.qr.as_mut() {
            panel.phase = QrPhase::Stale(reason);
        }
        cx.notify();
    }

    /// 页面切换等场合收起扫码弹层，在途授权作废。
    pub(crate) fn dismiss_qr(&mut self, cx: &mut Context<Self>) {
        if let Some(source) = self.retire_qr() {
            self.account_reset(source, Some(QR_ALREADY_DONE), cx);
        }
    }

    pub(crate) fn qr_open(&self) -> bool {
        self.qr.is_some()
    }

    /// 用户主动关闭扫码弹层（关闭按钮、点外部或 Esc）。
    pub(crate) fn cancel_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(source) = self.retire_qr() {
            self.account_changed(source, Some(QR_ALREADY_DONE), window, cx);
        }
        cx.notify();
    }

    /// 二维码本体：同一行相邻的深色模块合并成一段，始终白底深码，深浅外观都能识别。
    fn qr_code(panel: &QrPanel, side: f32) -> Option<Div> {
        (panel.width > 0).then(|| {
            // 取半点的整数倍，Retina 下模块边缘落在像素上。
            let unit = (side * 2.0 / panel.width as f32).floor() / 2.0;
            v_flex()
                .flex_shrink_0()
                .children(panel.modules.chunks(panel.width).map(|row| {
                    h_flex()
                        .h(px(unit))
                        .children(row.chunk_by(|a, b| a == b).map(|run| {
                            div()
                                .flex_shrink_0()
                                .h_full()
                                .w(px(unit * run.len() as f32))
                                .when(run[0], |cell| cell.bg(rgb(0x111114)))
                        }))
                }))
        })
    }

    /// 居中的扫码弹层：平台与方式、二维码、状态行；过期可原地刷新，登录成功后自动收起。
    pub(crate) fn qr_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        const SIDE: f32 = 196.0;
        let panel = self.qr.as_ref()?;
        let p = ui::palette(cx);
        let progress = motion::menu_presence("qr-dialog", true, window, cx).unwrap_or(1.0);
        let target = panel.target;
        let phase = panel.phase.clone();
        let readable = matches!(phase, QrPhase::Waiting);
        let badge = |icon: &'static str, color: Hsla, ink: Hsla| {
            div()
                .size(px(56.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(color)
                .child(ui::glyph(icon, 26.0).text_color(ink))
                .rise_in(icon)
                .into_any_element()
        };
        let overlay = match &phase {
            QrPhase::Loading => Some(
                div()
                    .size(px(SIDE))
                    .rounded(px(10.0))
                    .bg(rgb(0xececf0))
                    .pulse("qr-loading")
                    .into_any_element(),
            ),
            QrPhase::Waiting => None,
            // 二维码框恒为白底，徽标用深色，不随外观变化。
            QrPhase::Scanned(_) => Some(badge(
                "icons/smartphone.svg",
                rgb(0x1d1d1f).into(),
                rgb(0xffffff).into(),
            )),
            QrPhase::Done(_) => Some(badge(
                "icons/check.svg",
                rgb(0x30c060).into(),
                rgb(0xffffff).into(),
            )),
            QrPhase::Stale(_) => Some(
                ui::push_button("qr-retry", "刷新二维码", true, cx)
                    .icon(ui::glyph("icons/refresh-cw.svg", 14.0))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.start_qr(target, window, cx)),
                    )
                    .into_any_element(),
            ),
        };
        let frame = div()
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(SIDE + 32.0))
            .rounded(px(18.0))
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(p.separator)
            .children(Self::qr_code(panel, SIDE).map(|code| {
                // 不可扫的状态下把码压淡，避免对着失效的码继续扫。
                code.when(!readable, |code| code.opacity(0.1))
            }))
            .children(overlay.map(|overlay| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(overlay)
            }));
        let (status, tone) = match &phase {
            QrPhase::Loading => ("生成二维码…".to_string(), p.secondary),
            QrPhase::Waiting => (format!("用{}扫码", target.scanner()), p.text),
            QrPhase::Scanned(Some(name)) => (format!("手机确认 · {name}"), p.text),
            QrPhase::Scanned(None) => ("请在手机确认".to_string(), p.text),
            QrPhase::Stale(reason) => (reason.clone(), p.warning),
            QrPhase::Done(name) => (format!("登录成功 · {name}"), p.text),
        };
        let mark = target.mark(20.0);
        let switchable = !matches!(phase, QrPhase::Loading | QrPhase::Done(_));
        let methods = match target {
            QrTarget::Qq(current) => {
                use segment_strip::{SegmentItem, segmented_choice};

                let choices = [
                    ("qr-method-qq", QqMethod::Qq),
                    ("qr-method-wechat", QqMethod::Wechat),
                ];
                Some(segmented_choice(
                    "qr-method",
                    Some(usize::from(current == QqMethod::Wechat)),
                    104.0,
                    choices.map(|(id, method)| SegmentItem {
                        disabled: !switchable,
                        ..SegmentItem::text(id, method.scanner())
                    }),
                    cx.listener(move |this, index: &usize, window, cx| {
                        let method = choices[*index].1;
                        if method != current {
                            this.start_qr(QrTarget::Qq(method), window, cx);
                        }
                    }),
                    cx,
                ))
            }
            _ => None,
        };
        let card = dialog_card("qr-dialog", &p)
            .child(dialog_header(
                mark,
                format!("登录{}", target.label()).into(),
                ui::icon_button("qr-close", "icons/x.svg", 16.0, 28.0, false, cx)
                    .accessibility_label("关闭")
                    .tooltip("关闭（Esc）")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_qr(window, cx))),
                &p,
            ))
            .children(methods)
            .child(frame)
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    // 状态行固定占位，文案切换不挤动布局。
                    .child(
                        div()
                            .id("qr-status")
                            .test_support()
                            .h(px(20.0))
                            .max_w_full()
                            .truncate()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tone)
                            .child(status),
                    ),
            );
        Some(dialog_layer(
            "qr-scrim",
            card,
            progress,
            cx.listener(|this, _, window, cx| {
                this.cancel_qr(window, cx);
                cx.stop_propagation();
            }),
        ))
    }

    pub(crate) fn any_signed_in(&self) -> bool {
        QrTarget::ALL.iter().any(|target| self.signed_in(*target))
    }

    fn signed_in(&self, target: QrTarget) -> bool {
        match target.source() {
            Some(source) => self.providers.has_cookie(source),
            None => self.providers.qishui.nickname().is_some(),
        }
    }

    /// 账号菜单里的一行：标识、平台名、昵称或“未登录”，右侧一个中性的登录/退出按钮。
    /// 新平台只需在 `QrTarget::ALL` 里多一项。
    fn account_row(&self, target: QrTarget, cx: &mut Context<Self>) -> Div {
        let p = ui::palette(cx);
        let key = target.key();
        let signed_in = self.signed_in(target);
        let (status, warning) = match target.source() {
            Some(source) => (
                match self.providers.nickname(source) {
                    Some(name) => name,
                    // 已导入但未核验：沿用会话给出的说明（含 QQ 缺播放票据的提示）。
                    None if signed_in => self.providers.account_label(source),
                    None => "未登录".into(),
                },
                self.providers.vault_notice(source),
            ),
            None => (
                self.providers
                    .qishui
                    .nickname()
                    .unwrap_or_else(|| "未登录".into()),
                self.providers.qishui.notice(),
            ),
        };
        let small = |id: String, label: &'static str, cx: &mut Context<Self>| {
            ui::push_button(SharedString::from(id), label, false, cx)
                .h(px(26.0))
                .px(px(10.0))
                .text_size(px(12.0))
        };
        let action = if signed_in {
            small(format!("logout-{key}"), "退出", cx)
                .accessibility_label(format!("退出{}", target.label()))
                .tooltip("退出登录并删除本机保存的登录")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss_qr(cx);
                    match target.source() {
                        Some(source) => this.set_cookie(source, true, window, cx),
                        None => {
                            this.providers.qishui.clear();
                            cx.notify();
                        }
                    }
                }))
        } else {
            small(format!("login-{key}"), "登录", cx)
                .accessibility_label(format!("扫码登录{}", target.label()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.account_open = false;
                    this.start_qr(target, window, cx);
                }))
        };
        h_flex()
            .min_h(px(44.0))
            .px(px(6.0))
            .gap(px(10.0))
            .child(
                div()
                    .size(px(22.0))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .child(target.mark(22.0)),
            )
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
                            .child(target.label()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.secondary)
                            .truncate()
                            .child(status),
                    )
                    .children(warning.map(|warning| {
                        div()
                            .text_size(px(11.0))
                            .text_color(p.warning)
                            .child(warning)
                    })),
            )
            .child(action)
    }

    /// 头像按钮下方的账号菜单：所有平台的登录都在这里，材质与应用里其他菜单一致。
    pub(crate) fn account_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let progress = motion::menu_presence("account-menu", self.account_open, window, cx)?;
        let p = ui::palette(cx);
        let menu = ui::popover(
            v_flex()
                .id("account-menu")
                .test_support()
                .occlude()
                .w(px(280.0))
                .p(px(6.0)),
            &p,
        );
        let menu = menu
            .child(
                h_flex()
                    .px(px(6.0))
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .gap(px(6.0))
                    .items_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.secondary)
                    .child(ui::glyph("icons/circle-user.svg", 14.0))
                    .child("账号"),
            )
            .children(
                QrTarget::ALL
                    .iter()
                    .map(|target| self.account_row(*target, cx)),
            )
            .child(div().h(px(1.0)).mx(px(6.0)).my(px(4.0)).bg(p.separator))
            .child(
                Control::new("cookie-login", cx)
                    .w_full()
                    .h(px(30.0))
                    .px(px(6.0))
                    .rounded(px(6.0))
                    .foreground(p.secondary)
                    .hover_foreground(p.text)
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(10.0))
                            .text_size(px(13.0))
                            .child(
                                div()
                                    .w(px(22.0))
                                    .flex()
                                    .justify_center()
                                    .child(ui::glyph("icons/key-round.svg", 14.0)),
                            )
                            .child("Cookie 登录…"),
                    )
                    .accessibility_label("使用 Cookie 登录")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.account_open = false;
                        this.cookie_error = None;
                        this.cookie_open = true;
                        cx.notify();
                    })),
            );
        Some(
            deferred(
                div()
                    .absolute()
                    .top(px(ACCOUNT_MENU_TOP))
                    .right(px(interface::account_menu_right(window)))
                    .child(motion::menu_frame(menu, progress)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Cookie 登录弹层：与扫码弹层同一外壳，次级入口，不占页面。
    pub(crate) fn cookie_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.cookie_open {
            return None;
        }
        let p = ui::palette(cx);
        let progress = motion::menu_presence("cookie-dialog", true, window, cx).unwrap_or(1.0);
        let source = self.cookie_source;
        use segment_strip::{SegmentItem, segmented_choice};

        let choices = [
            ("cookie-netease", OnlineSource::Netease),
            ("cookie-qq", OnlineSource::Qq),
        ];
        let card = dialog_card("cookie-dialog", &p)
            .child(dialog_header(
                popup::symbol("icons/key-round.svg", &p).into_any_element(),
                "使用 Cookie 登录".into(),
                ui::icon_button("cookie-close", "icons/x.svg", 16.0, 28.0, false, cx)
                    .accessibility_label("关闭")
                    .tooltip("关闭（Esc）")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cookie_open = false;
                        cx.notify();
                    })),
                &p,
            ))
            .child(segmented_choice(
                "cookie-source",
                Some(source.index()),
                110.0,
                choices.map(|(id, item)| SegmentItem::text(id, item.label())),
                cx.listener(move |this, index: &usize, _, cx| {
                    this.cookie_source = choices[*index].1;
                    this.cookie_error = None;
                    cx.notify();
                }),
                cx,
            ))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(ui::field_frame(
                        div().w_full(),
                        Input::new(&self.cookie_inputs[source.index()])
                            .h(px(32.0))
                            .content_type(InputContentType::Password),
                        interface::RADIUS_SM,
                        &p,
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(if self.cookie_error.is_some() {
                                p.warning
                            } else {
                                p.secondary
                            })
                            .child(self.cookie_error.clone().unwrap_or_else(|| {
                                "粘贴请求头中的 Cookie · 仅本次运行有效".to_string()
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        ui::push_button("official-login", "打开官网", false, cx)
                            .icon(Icon::new(IconName::ExternalLink).size(px(13.0)))
                            .on_click(move |_, _, cx| cx.open_url(source.website())),
                    )
                    .child(div().flex_1())
                    .child(ui::push_button("apply-cookie", "登录", true, cx).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.set_cookie(source, false, window, cx)
                        }),
                    )),
            );
        Some(dialog_layer(
            "cookie-scrim",
            card,
            progress,
            cx.listener(|this, _, _, cx| {
                this.cookie_open = false;
                cx.stop_propagation();
                cx.notify();
            }),
        ))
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
            Filter::Playlists | Filter::Collected if self.on_qishui_detail() => {
                for (index, track) in tracks.iter().enumerate() {
                    list.push(index, track, false);
                }
            }
            Filter::Playlists | Filter::Collected | Filter::Qishui => {}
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
                    .child(self.artist_line(
                        ("track-artists", row),
                        track,
                        text.subtitle.clone(),
                        self.filter == Filter::Recent,
                        false,
                        cx,
                    )),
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
                Some(_) if self.lyrics_browsing && hovered && !p.contrast => 0.68,
                _ if hovered => 0.88,
                _ if p.contrast => 0.80,
                None => 0.72,
                _ if self.lyrics_browsing => 0.52,
                // 字号全程一致，层次只靠明度：紧邻句明显退后，越远越暗，上下两端自然隐入背景。
                Some(1) => 0.46,
                Some(2) => 0.34,
                Some(3) => 0.26,
                _ => 0.20,
            };
            // 远处的句子带柔边，越远越虚；悬停、手动浏览与增强对比度下保持清晰。
            let soften = match distance {
                Some(far) if far >= 2 && !hovered && !self.lyrics_browsing && !p.contrast => {
                    0.5 + 0.45 * (far.min(5) - 1) as f32
                }
                _ => 0.0,
            };
            // 翻译与音译随主句明度一起淡变，整体比主句再弱一档。
            let subtitle = p.text.opacity(0.78);
            let scale = ui::LyricsSize::current(cx).scale();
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
            // 间奏行画三个圆点：轮到它时随间奏进度依次点亮并呼吸，其余时候是一个暗的段落记号。
            let dots = line.interlude().then(|| {
                let current = distance == Some(0);
                let progress = match (self.lyrics_clock, self.lyrics.lines.get(index + 1)) {
                    (Some(clock), Some(next)) if current && next.time > line.time => {
                        clock.saturating_sub(line.time).as_secs_f32()
                            / (next.time - line.time).as_secs_f32()
                    }
                    _ => 0.0,
                };
                let row = h_flex()
                    .id(("lyric-interlude", index))
                    .test_support()
                    .h(px(38.0))
                    .gap(px(9.0))
                    .children((0..3).map(|dot| {
                        let level = if current {
                            0.28 + 0.72 * (progress * 3.0 - dot as f32).clamp(0.0, 1.0)
                        } else {
                            emphasis * 0.45
                        };
                        div().size(px(11.0)).rounded_full().slide_to(
                            ("lyric-dot", index * 3 + dot),
                            level,
                            move |dot, level| dot.bg(p.text.opacity(level.clamp(0.08, 1.0))),
                        )
                    }));
                if current && self.playback_state.snapshot.playing && !cx.reduce_motion() {
                    row.pulse(("lyric-interlude-pulse", index))
                        .into_any_element()
                } else {
                    row.into_any_element()
                }
            });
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
                .when(self.lyrics_browsing && distance == Some(0), |row| {
                    row.child(
                        h_flex().absolute().left(px(2.0)).top_0().bottom_0().child(
                            div()
                                .id(("browsing-lyric-marker", index))
                                .test_support()
                                .w(px(3.0))
                                .h(px(24.0))
                                .rounded_full()
                                .bg(p.text),
                        ),
                    )
                })
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(4.0))
                        .children(dots)
                        .when(!line.interlude(), |body| {
                            body.child(
                                div()
                                    .flex_shrink_0()
                                    // 所有句子同字号同行高：切句时不重排、不换行，只有明度过渡。
                                    .text_size(px(32.0 * scale))
                                    .line_height(px(38.0 * scale))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .child(
                                        div()
                                            .relative()
                                            .map(|body| {
                                                if soften > 0.0 {
                                                    // 没有真正的高斯模糊：同一行字向八个方向错开重画，叠出柔边。
                                                    let copy = || {
                                                        div().line_clamp(2).child(StyledText::new(
                                                            line.text.clone(),
                                                        ))
                                                    };
                                                    body.child(copy().opacity(0.32)).children(
                                                        (0..8).map(|step| {
                                                            let angle = step as f32
                                                                * std::f32::consts::FRAC_PI_4;
                                                            copy()
                                                                .absolute()
                                                                .top(px(soften * angle.sin()))
                                                                .left(px(soften * angle.cos()))
                                                                .w_full()
                                                                .opacity(0.11)
                                                        }),
                                                    )
                                                } else {
                                                    body.child(div().line_clamp(2).child(text))
                                                }
                                            })
                                            .slide_to(
                                                ("lyric-fade", index),
                                                emphasis,
                                                move |text, lit| {
                                                    text.text_color(
                                                        p.text.opacity(lit.clamp(0.2, 1.0)),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                        })
                        .when(
                            self.lyrics_translation && !line.translation.is_empty(),
                            |body| {
                                body.child(
                                    div()
                                        .id(("lyric-translation", index))
                                        .test_support()
                                        .flex_shrink_0()
                                        .text_size(px(18.0 * scale))
                                        .line_height(px(23.0 * scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .line_clamp(2)
                                        .child(line.translation.clone())
                                        .slide_to(
                                            ("lyric-translation-fade", index),
                                            emphasis,
                                            move |text, lit| {
                                                text.text_color(
                                                    subtitle.opacity(lit.clamp(0.2, 1.0)),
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
                                        .text_size(px(14.0 * scale))
                                        .line_height(px(18.0 * scale))
                                        .truncate()
                                        .child(line.romanization.clone())
                                        .slide_to(
                                            ("lyric-romanization-fade", index),
                                            emphasis,
                                            move |text, lit| {
                                                text.text_color(
                                                    subtitle.opacity(lit.clamp(0.2, 1.0)),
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

    fn lyrics_panel(&self, cx: &mut Context<Self>) -> AnyElement {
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
        // 同一首歌的虚拟列表保持统一行高，切换翻译或音译时不会跳动滚动位置；行高随歌词字号缩放。
        let row_height = if self.lyrics.lines.is_empty() {
            px(100.0)
        } else {
            px(lyric_row_height(
                ui::LyricsSize::current(cx),
                has_translation,
                has_romanization,
            ))
        };
        let count = if self.lyrics.lines.is_empty() {
            self.lyrics.plain.len()
        } else {
            self.lyrics.lines.len()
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
            // 与歌词行同位置的骨架，只在加载期间呼吸。
            v_flex()
                .id("lyrics-skeleton")
                .test_support()
                .flex_1()
                .justify_center()
                .px(px(12.0))
                .gap(px(40.0))
                .children([0.62, 0.44, 0.78, 0.5, 0.36].into_iter().enumerate().map(
                    |(index, width)| {
                        div()
                            .w(relative(width))
                            .max_w(px(560.0))
                            .h(px(28.0))
                            .rounded(px(8.0))
                            .bg(lp.text.opacity(if index == 2 { 0.22 } else { 0.10 }))
                    },
                ))
                .pulse("lyrics-skeleton-pulse")
                .into_any_element()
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
                Some(_) if self.lyrics.instrumental => "纯音乐",
                Some(track) if matches!(track.input, AudioInput::File(_)) => {
                    "暂无歌词。可将同名 .lrc 文件放在歌曲旁。"
                }
                Some(_) => "暂无歌词",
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
        v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(content)
            .into_any_element()
    }

    /// 歌词设置：从左侧工具列旁展开的浮层。时间偏移是步进器，翻译与音译是整行可点的开关，
    /// 底部说明当前歌词的来源。点外部或按 Esc 收起；调整时歌词在后面即时变化。
    fn lyric_settings(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let progress = motion::menu_presence(
            "lyric-settings",
            self.lyrics_open && self.lyrics_settings_open,
            window,
            cx,
        )?;
        let p = ui::lyrics_palette(ui::palette(cx));
        let timed = !self.lyrics.lines.is_empty();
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
        let caption = |text: &'static str| {
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.secondary)
                .child(text)
        };
        // 步进键：单击 ±0.1 秒，按住约 0.4 秒后连续调整；松开或移出即停。键盘激活走单击。
        let step = |id: &'static str,
                    icon: IconName,
                    delta: i32,
                    tooltip: &'static str,
                    cx: &mut Context<Self>| {
            div()
                .flex_shrink_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if timed {
                            this.hold_lyrics_offset(delta, window, cx);
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| this.lyrics_offset_hold = None),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| this.lyrics_offset_hold = None),
                )
                .child(
                    Control::new(id, cx)
                        .surface(p.hover, p.pressed)
                        .foreground(p.text)
                        .p_0()
                        .size(px(32.0))
                        .rounded_full()
                        .bg(p.hover)
                        .icon(Icon::new(icon).size(px(15.0)))
                        .accessibility_label(tooltip)
                        .tooltip(tooltip)
                        .disabled(!timed)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.lyrics_offset_hold = None;
                            if std::mem::take(&mut this.lyrics_offset_held) {
                                return;
                            }
                            this.offset_lyrics(delta, cx);
                        })),
                )
        };
        let offset = self.lyrics_offset_ms;
        let offset_row = h_flex()
            .h(px(40.0))
            .p(px(4.0))
            .gap(px(8.0))
            .rounded(px(20.0))
            .bg(p.hover)
            .child(step(
                "lyrics-later",
                IconName::Minus,
                -100,
                "延后 0.1 秒 · 按住连续调整",
                cx,
            ))
            .child(
                v_flex().flex_1().min_w_0().items_center().child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if offset == 0 { p.secondary } else { p.text })
                        .child(match offset.cmp(&0) {
                            std::cmp::Ordering::Equal => "未偏移".to_string(),
                            std::cmp::Ordering::Greater => {
                                format!("提前 {:.1} 秒", f64::from(offset) / 1000.0)
                            }
                            std::cmp::Ordering::Less => {
                                format!("延后 {:.1} 秒", -f64::from(offset) / 1000.0)
                            }
                        }),
                ),
            )
            .child(step(
                "lyrics-earlier",
                IconName::Plus,
                100,
                "提前 0.1 秒 · 按住连续调整",
                cx,
            ));
        let offset_header = h_flex()
            .h(px(20.0))
            .gap(px(6.0))
            .items_center()
            .child(ui::glyph("icons/clock-3.svg", 14.0).text_color(p.secondary))
            .child(div().flex_1().child(caption("时间偏移")))
            .when(offset != 0, |row| {
                row.child(
                    ui::lyrics_push_button("lyrics-reset-offset", "重置", false, cx)
                        .h(px(20.0))
                        .px(px(8.0))
                        .text_size(px(11.0))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lyrics_offset_ms = 0;
                            this.sync_lyrics();
                            cx.notify();
                        })),
                )
            });
        // 整行可点的开关：右侧的滑块只是状态指示，命中区是整行。
        let switch = |id: &'static str,
                      knob: &'static str,
                      title: &'static str,
                      icon: &'static str,
                      on: bool,
                      available: bool,
                      cx: &App| {
            let on = on && available;
            Control::new(id, cx)
                .surface(p.hover, p.pressed)
                .w_full()
                .h(px(38.0))
                .px(px(10.0))
                .rounded(px(interface::RADIUS_MD))
                .justify_start()
                .toggled(on)
                .disabled(!available)
                .accessibility_label(format!(
                    "{title}，{}",
                    if !available {
                        "不可用"
                    } else if on {
                        "已显示"
                    } else {
                        "已隐藏"
                    }
                ))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(10.0))
                        .child(ui::glyph(icon, 15.0).text_color(p.secondary))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .relative()
                                .w(px(34.0))
                                .h(px(20.0))
                                .rounded(px(10.0))
                                .slide_to(
                                    ElementId::Name(format!("{knob}-track").into()),
                                    if on { 1.0 } else { 0.0 },
                                    move |track, lit| {
                                        track.bg(motion::lerp_color(
                                            p.fill,
                                            p.accent,
                                            lit.clamp(0.0, 1.0),
                                        ))
                                    },
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(2.0))
                                        .size(px(16.0))
                                        .rounded_full()
                                        .slide_to(
                                            knob,
                                            if on { 1.0 } else { 0.0 },
                                            move |knob, at| {
                                                let at = at.clamp(0.0, 1.0);
                                                knob.left(px(2.0 + 14.0 * at)).bg(
                                                    motion::lerp_color(
                                                        p.secondary,
                                                        p.on_accent,
                                                        at,
                                                    ),
                                                )
                                            },
                                        ),
                                ),
                        ),
                )
        };
        let source = match self.lyrics.origin.as_ref() {
            Some(origin) => format!(
                "{} · {}歌词{}",
                origin.source.label(),
                self.lyrics.format_label(),
                origin
                    .matched
                    .as_ref()
                    .map_or_else(String::new, |matched| format!(
                        "（{}：{matched}）",
                        if origin.manual {
                            "手动选择"
                        } else {
                            "自动匹配"
                        }
                    ))
            ),
            None => "暂无歌词".to_string(),
        };
        let panel = ui::lyrics_popover(
            v_flex()
                .id("lyric-settings")
                .test_support()
                .occlude()
                .w(px(300.0))
                .p(px(16.0))
                .gap(px(10.0)),
            &p,
            self.lyrics_popover_tone(cx),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(8.0))
                .child(ui::glyph("icons/sliders-horizontal.svg", 17.0).text_color(p.secondary))
                .child(popup::title("歌词设置", &p)),
        )
        .child(
            v_flex()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(interface::RADIUS_MD))
                .bg(p.fill)
                .child(offset_header)
                .child(offset_row)
                .when(!timed, |card| card.child(caption("无时间轴"))),
        )
        .child(
            v_flex()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(interface::RADIUS_MD))
                .bg(p.fill)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(ui::glyph("icons/a-large-small.svg", 14.0).text_color(p.secondary))
                        .child(div().flex_1().child(caption("字号")))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.secondary)
                                .child(ui::LyricsSize::current(cx).label()),
                        ),
                )
                .child(self.lyrics_size_scale(&p, cx)),
        )
        .child(
            v_flex()
                .child(
                    switch(
                        "lyrics-translation",
                        "lyrics-translation-knob",
                        "翻译",
                        "icons/languages.svg",
                        self.lyrics_translation,
                        has_translation,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lyrics_translation = !this.lyrics_translation;
                        cx.notify();
                    })),
                )
                .child(
                    switch(
                        "lyrics-romanization",
                        "lyrics-romanization-knob",
                        "音译",
                        "icons/mic-vocal.svg",
                        self.lyrics_romanization,
                        has_romanization,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lyrics_romanization = !this.lyrics_romanization;
                        cx.notify();
                    })),
                ),
        )
        .child(div().h(px(1.0)).bg(p.separator))
        .child(
            v_flex().gap(px(2.0)).child(caption("来源")).child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text)
                    .line_clamp(2)
                    .child(source),
            ),
        );
        Some(interface::lyrics_flyout(panel, progress))
    }

    /// 歌词浮层的底色来源：当前封面模糊背景的平均色，与身后背景同一色调；
    /// 封面未载入或无封面时用中性灰，不用按平台写死的曲目色。
    /// 字号刻度条：两端小 A、大 A，中间四档刻度；选中档是白色圆钮，在档位间弹簧滑动。
    /// 每档是一个按钮（命中区占满本档宽度），读屏可逐档选择。
    fn lyrics_size_scale(&self, p: &ui::Palette, cx: &mut Context<Self>) -> AnyElement {
        let current = ui::LyricsSize::current(cx);
        let count = ui::LyricsSize::ALL.len();
        let selected = ui::LyricsSize::ALL
            .iter()
            .position(|size| *size == current)
            .unwrap_or(1);
        let glyph = |size: f32| {
            div()
                .flex_shrink_0()
                .w(px(20.0))
                .text_center()
                .text_size(px(size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.secondary)
                .child("A")
        };
        let (knob, dot) = (16.0, 6.0);
        let stops = ui::LyricsSize::ALL
            .into_iter()
            .enumerate()
            .map(|(index, size)| {
                let on = index == selected;
                Control::new(("lyrics-size-option", index), cx)
                    .surface(gpui_kit::transparent_black(), gpui_kit::transparent_black())
                    .flex_1()
                    .h(px(32.0))
                    .p_0()
                    .accessibility_label(format!("歌词字号：{}", size.label()))
                    .tooltip(size.label())
                    .toggled(on)
                    .child(div().size(px(dot)).rounded_full().bg(if index < selected {
                        p.text.opacity(0.7)
                    } else {
                        p.secondary
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_lyrics_size(size, cx)))
            });
        // 圆钮在 [0, 1] 的轨道比例上滑动：每档中心为 (i + 0.5) / count。
        let at = (selected as f32 + 0.5) / count as f32;
        let track = div()
            .relative()
            .flex_1()
            .h(px(32.0))
            .child(
                // 底线：已选档左侧亮、右侧暗，只作指示，不接收点击。
                div()
                    .absolute()
                    .left(relative(0.5 / count as f32))
                    .right(relative(0.5 / count as f32))
                    .top(px(15.0))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(p.hover),
            )
            .child(h_flex().absolute().inset_0().children(stops))
            .child(
                div()
                    .absolute()
                    .top(px((32.0 - knob) / 2.0))
                    .size(px(knob))
                    .ml(px(-knob / 2.0))
                    .rounded_full()
                    .bg(p.text)
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(1.0), gpui_kit::black().opacity(0.3))
                            .blur_radius(px(3.0)),
                    ])
                    .slide_to("lyrics-size-knob", at, |knob, at| knob.left(relative(at))),
            );
        h_flex()
            .id("lyrics-size")
            .gap(px(6.0))
            .child(glyph(11.0))
            .child(track)
            .child(glyph(19.0))
            .into_any_element()
    }

    /// 切换歌词字号：存为应用级偏好（随存档保存），并按行高比例换算滚动偏移，当前句不跳位。
    fn set_lyrics_size(&mut self, size: ui::LyricsSize, cx: &mut Context<Self>) {
        let old = ui::LyricsSize::current(cx);
        if old == size {
            return;
        }
        if !self.lyrics.lines.is_empty() {
            let translation = self
                .lyrics
                .lines
                .iter()
                .any(|line| !line.translation.is_empty());
            let romanization = self
                .lyrics
                .lines
                .iter()
                .any(|line| !line.romanization.is_empty());
            let ratio = lyric_row_height(size, translation, romanization)
                / lyric_row_height(old, translation, romanization);
            self.lyrics_follow.cancel();
            let base = self.lyrics_scroll.0.borrow().base_handle.clone();
            let offset = base.offset();
            base.set_offset(point(offset.x, offset.y * ratio));
        }
        cx.set_global(size);
        cx.notify();
    }

    fn lyrics_popover_tone(&self, cx: &App) -> u32 {
        self.current_track()
            .and_then(|track| track.cover_url.as_deref())
            .and_then(|url| self.artwork.read(cx).backdrop_tone(url))
            .unwrap_or(0x3a3a3c)
    }

    /// 歌词版本面板：从左侧工具列旁展开的浮层。首项“自动选择”，其后按同录音评分列出各来源版本；
    /// 正在使用的项打勾，载入中与失败的项各有标记。点外部或按 Esc 收起，再次打开沿用本曲结果。
    fn lyric_picker(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let progress = motion::menu_presence(
            "lyric-picker",
            self.lyrics_open && self.lyrics_picker.open,
            window,
            cx,
        )?;
        let p = ui::lyrics_palette(ui::palette(cx));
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

        use segment_strip::{SegmentIcon, SegmentItem, segmented_choice};

        let mut filters = vec![SegmentItem::text(
            "lyric-filter-all",
            format!("全部 {total}"),
        )];
        let mut sources = vec![None];
        for (index, (source, result)) in picker.sources.iter().enumerate() {
            sources.push(Some(*source));
            let tooltip = match result {
                SourceResult::Loading => format!("{} · 正在搜索", source.label()),
                SourceResult::Ready(found) => {
                    format!("{} · {} 个版本", source.label(), found.len())
                }
                SourceResult::Failed(error) => format!("{} · 搜索失败：{error}", source.label()),
            };
            filters.push(SegmentItem {
                icon: Some(lyric_source_logo(*source).map_or(
                    SegmentIcon::Glyph("icons/mic-vocal.svg"),
                    SegmentIcon::Brand,
                )),
                tooltip: Some(tooltip.into()),
                muted: matches!(result, SourceResult::Failed(_)),
                pending: matches!(result, SourceResult::Loading),
                ..SegmentItem::text(("lyric-filter", index), "")
            });
        }
        let selected = sources.iter().position(|source| *source == picker.filter);
        let filters = ui::with_palette(Some(p), || {
            segmented_choice(
                "lyric-filters",
                selected,
                64.0,
                filters,
                cx.listener(move |this, index: &usize, window, cx| {
                    this.lyrics_picker.filter = sources[*index];
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
                cx,
            )
        });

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
        // 按同录音评分分组：组标题说明匹配程度，行内不再重复徽标。
        let mut tier = None;
        for (index, candidate) in found.iter().enumerate() {
            let (rank, heading) = match candidate.score {
                Some(score) if score >= lyrics::MATCH_THRESHOLD => (0, "同一录音"),
                Some(_) => (1, "可能相同"),
                None => (2, "其他版本"),
            };
            if tier != Some(rank) {
                tier = Some(rank);
                rows.push(
                    div()
                        .flex_shrink_0()
                        .px(px(12.0))
                        .pt(px(10.0))
                        .pb(px(2.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.secondary)
                        .child(heading)
                        .into_any_element(),
                );
            }
            let (duration, delta) = match (candidate.duration, track_duration) {
                (Some(own), Some(track)) => {
                    let delta = own.as_secs_f64() - track.as_secs_f64();
                    // 相差很大时分组已足够说明，只为接近的时长标出差值。
                    let note = if delta.abs() < 0.1 {
                        Some("时长一致".to_string())
                    } else if delta.abs() < 10.0 {
                        Some(format!("{delta:+.1}s"))
                    } else {
                        None
                    };
                    (format_time(own), note)
                }
                (Some(own), None) => (format_time(own), None),
                (None, _) => ("--:--".into(), None),
            };
            let mut parts: Vec<String> = Vec::new();
            if !candidate.artist.is_empty() {
                parts.push(candidate.artist.clone());
            }
            parts.push(candidate.source.label().to_string());
            let format = if origin.is_some_and(|origin| origin.uses(candidate)) {
                Some(self.lyrics.format_label())
            } else {
                picker
                    .formats
                    .iter()
                    .find(|(known, _)| known.same(candidate))
                    .map(|(_, format)| *format)
            };
            if let Some(format) = format {
                parts.push(format.to_string());
            }
            if self.lyrics_choice.is_none() && origin.is_some_and(|origin| origin.uses(candidate)) {
                parts.push("自动选用中".into());
            }
            rows.push(self.lyric_pick_row(
                ("lyric-version", index).into(),
                LyricPick::Version((*candidate).clone()),
                candidate.title.clone(),
                parts.join(" · "),
                Some((duration, delta, rank == 2)),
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
            Some(note("搜索中…".into(), true))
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
            .gap(px(7.0))
            .items_center()
            .pl(px(12.0))
            .pt(px(4.0))
            .child(ui::glyph("icons/list-music.svg", 17.0).text_color(p.secondary))
            .child(popup::title("歌词版本", &p).flex_1().min_w_0())
            .child(
                ui::immersive_icon_button(
                    "lyric-versions-refresh",
                    "icons/refresh-cw.svg",
                    14.0,
                    28.0,
                    false,
                    cx,
                )
                .accessibility_label("重新搜索")
                .tooltip("重新搜索")
                .disabled(loading)
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.search_lyric_versions(window, cx);
                })),
            )
            .child(
                ui::immersive_icon_button(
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
        let panel = ui::lyrics_popover(
            v_flex()
                .id("lyric-picker")
                .test_support()
                .occlude()
                .w(px(440.0))
                .max_h(window.viewport_size().height - px(48.0))
                .p(px(12.0))
                .gap(px(10.0)),
            &p,
            self.lyrics_popover_tone(cx),
        )
        .child(header)
        .child(filters)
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
                .flex_shrink_0()
                .mx(px(12.0))
                .pt(px(10.0))
                .pb(px(2.0))
                .border_t_1()
                .border_color(p.separator)
                .text_size(px(11.0))
                .text_color(p.secondary)
                .child("仅本次播放有效"),
        );
        Some(interface::lyrics_flyout(panel, progress))
    }

    fn lyric_preview_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::lyrics_palette(ui::palette(cx));
        let Some(preview) = &self.lyrics_picker.preview else {
            return div().into_any_element();
        };
        let candidate = preview.candidate.clone();
        let mut panel = v_flex()
            .id("lyric-preview")
            .test_support()
            .flex_shrink_0()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(interface::RADIUS_LG))
            .bg(p.fill);
        match &preview.result {
            None => {
                panel = panel.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child("正在加载预览…"),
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
                        ui::lyrics_push_button("retry-lyric-preview", "重试预览", false, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.preview_lyrics(candidate.clone(), window, cx);
                            })),
                    );
            }
            Some(Ok(lyrics)) => {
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
                        .filter(|line| !line.interlude())
                        .take(3)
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
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child(line)
                            })),
                    )
                    .child(
                        h_flex().justify_end().child(
                            ui::lyrics_push_button("use-lyric-preview", "使用这份歌词", true, cx)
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
        trailing: Option<(String, Option<String>, bool)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::lyrics_palette(ui::palette(cx));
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
        // 前导格：来源标识（自动选择为魔法棒式的通用图标）；载入中与失败替换图标，使用中在右下角打勾。
        let mark = if pending {
            div()
                .child(
                    ui::icon("icons/loader.svg")
                        .size(px(16.0))
                        .text_color(p.secondary),
                )
                .pulse("lyric-pick-pending")
                .into_any_element()
        } else if failure.is_some() {
            ui::icon("icons/triangle-alert.svg")
                .size(px(16.0))
                .text_color(p.warning)
                .into_any_element()
        } else {
            match &pick {
                // 有封面时直接放封面，便于和正在播放的封面对照出同一张专辑。
                LyricPick::Version(candidate) if candidate.cover_url.is_some() => {
                    self.cover(candidate.cover_url.as_deref(), 0x8e8e93, 40.0, 8.0, cx)
                }
                // 没有封面的来源（酷狗、汽水）铺满来源标识，与有封面的行同样大小。
                LyricPick::Version(candidate) => lyric_source_mark(candidate.source, 40.0, &p),
                LyricPick::Auto => ui::glyph("icons/refresh-cw.svg", 15.0)
                    .text_color(if current { p.accent } else { p.secondary })
                    .into_any_element(),
            }
        };
        let leading = div()
            .relative()
            .size(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(p.fill)
            .child(mark)
            .when(current && !pending && failure.is_none(), |tile| {
                tile.child(
                    div()
                        .absolute()
                        .right(px(-4.0))
                        .bottom(px(-4.0))
                        .size(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(p.accent)
                        .child(
                            Icon::new(IconName::Check)
                                .size(px(10.0))
                                .text_color(p.on_accent),
                        ),
                )
            });
        let (subtitle, subtitle_color) = match (&failure, pending) {
            (_, true) => ("正在读取歌词与逐字时间…".to_string(), p.secondary),
            (Some(error), false) => (format!("读取失败：{error}"), p.warning),
            // 自动选择的副标题已写明“正在使用”，不再重复。
            _ if current && !subtitle.starts_with("正在使用") => {
                (format!("{subtitle} · 使用中"), p.secondary)
            }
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
            .h(px(60.0))
            .px(px(12.0))
            .rounded(px(interface::RADIUS_LG))
            .justify_start()
            .surface(p.hover, p.pressed)
            .toggled(current || inspecting)
            .when(current || inspecting, |row| row.bg(p.selection))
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
                    .gap(px(12.0))
                    .child(div().flex_shrink_0().child(leading))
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
                    .when_some(trailing, |row, (duration, delta, _)| {
                        row.child(
                            v_flex()
                                .flex_shrink_0()
                                .items_end()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.secondary)
                                        .child(duration),
                                )
                                .when_some(delta, |column, delta| {
                                    column.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(p.tertiary)
                                            .child(delta),
                                    )
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn update_queue_drag(&mut self, window: &mut Window, cx: &App) {
        if !cx.has_active_drag() {
            self.queue_drag = None;
            return;
        }
        if let Some(drag) = &mut self.queue_drag {
            let scroll = &self.queue_scroll.0.borrow().base_handle;
            let pointer = window.mouse_position();
            motion::scroll_queue_drag(scroll, pointer, window);
            drag.target = drag
                .target(pointer, scroll, self.playback_state.queue.len())
                .unwrap_or(drag.from);
        }
    }

    fn cancel_queue_drag(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let Some(drag) = self.queue_drag.take() else {
            return false;
        };
        self.queue_landing =
            Some(drag.landing(drag.from, &self.queue_scroll.0.borrow().base_handle, cx));
        cx.stop_active_drag(window);
        true
    }

    /// 听歌台中的可编辑队列，曲目按可见范围绘制。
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
                        .child("队列为空"),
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
            .relative()
            .pr(px(12.0))
            .on_drag_move(|_: &DragMoveEvent<QueueDrag>, window, _| window.refresh())
            .on_drop(cx.listener(move |this, payload: &QueueDrag, window, cx| {
                let Some(drag) = this
                    .queue_drag
                    .take()
                    .filter(|drag| drag.from == payload.index)
                else {
                    return;
                };
                let release = window.mouse_position();
                let landing = {
                    let scroll = &this.queue_scroll.0.borrow().base_handle;
                    drag.target(release, scroll, this.playback_state.queue.len())
                        .map(|target| drag.landing(target, scroll, cx))
                };
                if let Some(landing) = landing {
                    let result = this.playback.update(cx, |core, cx| {
                        core.move_queued(
                            payload.session,
                            &payload.queue,
                            payload.index,
                            landing.index,
                            cx,
                        )
                    });
                    let moved = result.is_ok();
                    this.acknowledge(result, window, cx);
                    if moved {
                        this.queue_landing = Some(landing);
                    }
                } else {
                    cx.notify();
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.cancel_queue_drag(window, cx) {
                        cx.notify();
                    }
                }),
            )
            .child(
                uniform_list(
                    "queue-items",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                        range
                            .map(|index| this.queue_row(index, window, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.queue_scroll)
                .flex_1()
                .h_full(),
            )
            .child(
                div().absolute().inset_0().child(
                    gpui_kit::base::Scrollbar::vertical(&self.queue_scroll)
                        .id("queue-scrollbar")
                        .viewport_from_layout()
                        .mode(gpui_kit::base::ScrollbarMode::Always)
                        .styles(|style| {
                            let style = style.track(|track| track.width(px(12.0)));
                            if p.frosted {
                                // 显式覆盖组件主题的轨道底色，包括悬停和拖动。
                                return style
                                    .track(|track| {
                                        track
                                            .bg(transparent_black())
                                            .border_color(transparent_black())
                                    })
                                    .thumb(|thumb| {
                                        thumb
                                            .bg(p.text.opacity(0.40))
                                            .width(px(4.0))
                                            .radius(px(4.0))
                                            .min_length(px(20.0))
                                    })
                                    .thumb_hover(|thumb| {
                                        thumb.bg(p.text.opacity(0.62)).width(px(6.0))
                                    })
                                    .thumb_active(|thumb| {
                                        thumb.bg(p.text.opacity(0.85)).width(px(6.0))
                                    });
                            }
                            style
                                .thumb(|thumb| {
                                    thumb
                                        .bg(p.secondary.opacity(0.65))
                                        .width(px(5.0))
                                        .min_length(px(20.0))
                                })
                                .thumb_hover(|thumb| thumb.bg(p.secondary).width(px(7.0)))
                                .thumb_active(|thumb| thumb.bg(p.text).width(px(7.0)))
                        }),
                ),
            )
            .into_any_element()
    }

    /// 队列行：左侧手柄拖动排序（按队列位置提交，重复曲目不混淆），封面与文字单击播放该位置。
    /// 右侧静止时只显示时长，悬停才换成上移/下移/移除，歌名因此不被常驻按钮截断。
    /// 拖动时保留固定行高，受影响的行移动一格给拖动项让位。
    fn queue_row(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = &self.playback_state.queue[index];
        let text = TrackRowText::new(track, true);
        let queue = self.playback_state.queue.clone();
        let session = self.playback_state.session;
        let active = self.playback_state.current == Some(index);
        let play_queue = queue.clone();
        let view = cx.entity().downgrade();
        let artwork = self.artwork.clone();
        let key = ("queue-row", index);
        let hovered = self.queue_drag.is_none() && self.home_hover == Some(key);
        let held = self
            .queue_drag
            .as_ref()
            .is_some_and(|drag| drag.from == index);
        let shift = motion::queue_row_shift(
            self.queue_layout_revision,
            index,
            self.queue_drag
                .as_ref()
                .map_or(px(0.0), |drag| drag.displacement(index)),
            window,
            cx,
        );
        let landing = self
            .queue_landing
            .as_ref()
            .filter(|landing| landing.index == index)
            .and_then(|landing| landing.frame(window, cx));
        let height = px(QUEUE_ROW_HEIGHT - 2.0);
        let width = self.queue_scroll.0.borrow().base_handle.bounds().size.width;
        let (offset, scale) = landing.map_or((point(px(0.0), px(0.0)), 1.0), |(pose, _)| {
            let growth = pose.scale - 1.0;
            (
                pose.origin - point(width * growth / 2.0, height * growth / 2.0),
                pose.scale,
            )
        });
        let content_shift = motion::queue_content_shift(
            width * scale,
            scale,
            landing.map_or(0.0, |(pose, _)| pose.tilt),
        );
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
            .h(px(QUEUE_ROW_HEIGHT))
            .pb(px(2.0))
            .child(
                h_flex()
                    .id(key)
                    .test_support()
                    .relative()
                    .left(offset.x)
                    .top(shift + offset.y)
                    .h(height * scale)
                    .w_full()
                    .when(landing.is_some() && width > px(0.0), |row| {
                        row.w(width * scale)
                    })
                    .pr(px(4.0))
                    .gap(px(4.0))
                    .rounded(px(interface::RADIUS_SM))
                    .when(held, |row| row.opacity(0.0))
                    .when(active, |row| row.bg(p.selection))
                    .when_some(landing, |row, (pose, lift)| {
                        row.child(motion::queue_drag_surface(p, pose.tilt, lift))
                    })
                    .on_hover(self.hover_listener(key, cx))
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
                            .w(px(26.0))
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
                                move |payload, grab, window, cx| {
                                    let follow =
                                        Rc::new(RefCell::new(motion::QueueDragMotion::new(
                                            window.mouse_position() - grab,
                                            cx.background_executor().now(),
                                        )));
                                    let width = view
                                        .update(cx, |this, cx| {
                                            this.queue_landing = None;
                                            this.queue_drag = Some(QueueReorder {
                                                from: payload.index,
                                                target: payload.index,
                                                grab,
                                                motion: follow.clone(),
                                            });
                                            cx.notify();
                                            this.queue_scroll
                                                .0
                                                .borrow()
                                                .base_handle
                                                .bounds()
                                                .size
                                                .width
                                        })
                                        .unwrap_or(px(240.0));
                                    cx.new(|_| QueueDragPreview {
                                        track: payload.queue[payload.index].clone(),
                                        artwork: artwork.clone(),
                                        width,
                                        grab,
                                        motion: follow,
                                    })
                                },
                            )
                            // 序号与拖动手柄共用同一列，悬停时切换形态，不挤压歌曲信息。
                            .child(
                                div()
                                    .relative()
                                    .flex()
                                    .size(px(18.0))
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(p.tertiary)
                                            .child((index + 1).to_string())
                                            .hover_motion(
                                                ("queue-number", index),
                                                hovered,
                                                |number, hover| number.opacity(1.0 - hover),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                ui::glyph("icons/grip-vertical.svg", 13.0)
                                                    .text_color(p.secondary),
                                            )
                                            .hover_motion(
                                                ("queue-grip", index),
                                                hovered,
                                                |grip, hover| grip.opacity(hover),
                                            ),
                                    ),
                            ),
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
                                    .top(content_shift.cover)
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
                                    .relative()
                                    .top(content_shift.text)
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
                                    .child(self.artist_line(
                                        ("queue-artists", index),
                                        track,
                                        text.subtitle.clone(),
                                        true,
                                        false,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .top(content_shift.trailing)
                            .flex_shrink_0()
                            .child(trailing),
                    ),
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
        self.ensure_qishui_modes(window, cx);
        let shell = self.shell(window, cx);
        match perf {
            Some(perf) => div()
                .size_full()
                .relative()
                .child(shell)
                .children(perf::overlay(&perf, &ui::palette(cx)))
                .into_any_element(),
            None => shell,
        }
    }
}

fn open_main_window(cx: &mut App) {
    AppServices::ensure(cx);
    if let Some(handle) = cx.windows().into_iter().find(|_handle| {
        #[cfg(target_os = "windows")]
        return !tray_panel::owns_window(*_handle, cx);
        #[cfg(not(target_os = "windows"))]
        return true;
    }) {
        handle
            .update(cx, |_, window, _cx| {
                #[cfg(target_os = "windows")]
                windows_tray::restore(window, _cx);
                window.activate_window();
            })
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
        // 由工具栏的留白区发起窗口拖动，让 AppKit 把导航上的拖动交给应用。
        app_owns_titlebar_drag: true,
        // 听歌时常在别的应用里看歌词：窗口不在前台也按显示器刷新率出动画帧，
        // 否则切句跟随被限到 30 帧会明显卡顿。帧只在动画进行时请求，空闲时不增加开销。
        inactive_frame_interval: None,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        #[cfg(target_os = "windows")]
        popup::install_close_prompt(
            window,
            cx,
            "缩到托盘",
            windows_tray::available,
            windows_tray::park,
        );
        #[cfg(target_os = "macos")]
        popup::install_close_prompt(
            window,
            cx,
            "收起到菜单栏",
            |_| true,
            |window, _| {
                window.remove_window();
            },
        );
        cx.new(|cx| MusicDemo::new(window, cx))
    })
    .expect("无法创建播放器窗口");
    cx.activate(true);
}

/// 账号菜单相对窗口顶部的位置：紧贴工具栏头像按钮下方。
const ACCOUNT_MENU_TOP: f32 = 46.0;

/// 登录弹层的卡片外壳：与菜单同材质，圆角更大；弹层内的点击不算“点外部”。
fn dialog_card(id: &'static str, p: &ui::Palette) -> impl IntoElement + ParentElement {
    ui::popover(v_flex(), p)
        .id(id)
        .test_support()
        .occlude()
        .w(px(320.0))
        .p(px(20.0))
        .gap(px(16.0))
        .items_center()
        .rounded(px(20.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn dialog_header(mark: AnyElement, title: SharedString, close: Control, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .items_center()
        .gap(px(10.0))
        .child(mark)
        .child(popup::title(title, p).flex_1().min_w_0())
        .child(close)
}

/// 居中弹层的遮罩：压暗底下的页面并拦住点击，点遮罩即关闭。
fn dialog_layer(
    id: &'static str,
    card: impl IntoElement,
    progress: f32,
    dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    deferred(
        div()
            .id(id)
            .test_support()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::black().opacity(0.36 * progress))
            .on_mouse_down(MouseButton::Left, dismiss)
            .child(motion::menu_frame(card, progress)),
    )
    .with_priority(3)
    .into_any_element()
}

const QR_ALREADY_DONE: &str = "关闭前已完成登录；如需退出请点击“退出登录”";

/// 扫码成功后弹层停留的时间：让人看清“登录成功”再收起。
const QR_DONE_LINGER: Duration = Duration::from_millis(1100);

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
    providers.enable_vault(
        OnlineSource::Netease,
        Arc::new(providers::FileVault(netease)),
    );
    providers.enable_vault(
        OnlineSource::Qq,
        Arc::new(providers::FileVault(dir.join("qq-session.json"))),
    );
    providers
        .qishui
        .enable_store(dir.join("qishui-session.json"));
    let background = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let restored = background
            .spawn({
                let providers = providers.clone();
                async move {
                    // QQ 没有可靠的失效判定接口：恢复后不另行核验，以实际请求结果为准。
                    let _ = providers.restore_saved(OnlineSource::Qq);
                    (
                        providers.restore_saved(OnlineSource::Netease),
                        providers.qishui.restore(),
                    )
                }
            })
            .await;
        cx.update(|cx| cx.refresh_windows());
        let (netease, qishui) = restored;
        let netease = netease.ok().flatten().map(|(_, epoch)| epoch);
        let qishui = qishui.then_some(());
        if netease.is_some() || qishui.is_some() {
            // 启动核验每次只做一批，不能因交互请求拥堵而静默跳过。
            background
                .spawn(async move {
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
    let app = gpui_kit::application()
        .with_assets(ui::Assets)
        .with_quit_mode(QuitMode::Explicit);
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
        #[cfg(target_os = "windows")]
        windows_tray::install(cx);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                quit_app(cx);
            }
        })
        .detach();
        open_main_window(cx);
    });
}

/// 歌词行高：主句两行加上下内边距，翻译、音译各占一段；都随字号档位等比缩放。
fn lyric_row_height(size: ui::LyricsSize, translation: bool, romanization: bool) -> f32 {
    let scale = size.scale();
    20.0 + scale
        * (76.0 + if translation { 50.0 } else { 0.0 } + if romanization { 22.0 } else { 0.0 })
}

fn lyric_source_logo(source: lyrics::LyricSource) -> Option<&'static str> {
    match source {
        lyrics::LyricSource::Netease => Some(interface::source_logo(OnlineSource::Netease)),
        lyrics::LyricSource::Qq => Some(interface::source_logo(OnlineSource::Qq)),
        lyrics::LyricSource::Kugou => Some("branding/kugou.png"),
        lyrics::LyricSource::Qishui => Some("branding/qishui.png"),
        lyrics::LyricSource::Local => None,
    }
}

/// 歌词来源的官方标识：网易云与 QQ 为矢量圆标，酷狗与汽水为官方 App 图标（方图裁成圆形）。
/// 40pt 前导格里只占一半，与有封面的行同样大小。
fn lyric_source_mark(source: lyrics::LyricSource, edge: f32, p: &ui::Palette) -> AnyElement {
    let Some(path) = lyric_source_logo(source) else {
        return ui::glyph("icons/mic-vocal.svg", edge * 0.4)
            .text_color(p.secondary)
            .into_any_element();
    };
    let size = if edge > 20.0 { edge * 0.5 } else { edge };
    img(path)
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .into_any_element()
}

#[cfg(test)]
mod ui_tests {
    use super::{Filter, MusicDemo};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

    #[gpui_kit::test]
    fn settings_apply_and_save_interface_style_without_resetting_playback(cx: &mut TestAppContext) {
        use super::{AppServices, storage, ui};
        use gpui_kit::component::WindowExt as _;
        use ui::InterfaceStyle;

        let data = tempfile::tempdir().unwrap();
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            super::shortcuts::bind(cx);
            AppServices::install_storage(storage::Startup::load(data.path().into()), cx);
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
            view.read(cx)
                .playback
                .clone()
                .update(cx, |core, cx| {
                    core.enqueue(super::library::demo_tracks(), false, cx)
                })
                .unwrap();
            window.render_frame(cx);
            crate::interface::test_switch_source(window, "qq", cx);
            window.hover("open-settings", cx);
            cx.set_reduce_motion(true);
            window.render_frame(cx);
            let platform = window.find(("source-card", 1usize)).bounds();
            let before = view.read(cx).playback.read(cx).state().clone();
            assert_eq!(InterfaceStyle::current(cx), InterfaceStyle::Classic);
            window.click("open-settings", cx);
            assert!(window.has_active_dialog(cx));
            window.render_frame(cx);
            window.click("liquid_glass", cx);
            assert_eq!(InterfaceStyle::current(cx), InterfaceStyle::LiquidGlass);
            window.render_frame(cx);
            assert_eq!(window.find(("source-card", 1usize)).bounds(), platform);
            assert!(view.read(cx).filter == super::Filter::Qq);
            window.click("minimal", cx);
            assert_eq!(InterfaceStyle::current(cx), InterfaceStyle::Minimal);
            assert!(ui::palette(cx).solid);
            window.render_frame(cx);
            assert_eq!(window.find(("source-card", 1usize)).bounds(), platform);
            assert!(view.read(cx).filter == super::Filter::Qq);
            window.click("frosted_glass", cx);
            assert_eq!(InterfaceStyle::current(cx), InterfaceStyle::FrostedGlass);
            window.render_frame(cx);
            assert_eq!(window.find(("source-card", 1usize)).bounds(), platform);
            assert!(view.read(cx).filter == super::Filter::Qq);
            let after = view.read(cx).playback.read(cx).state();
            assert_eq!(after.session, before.session);
            assert_eq!(after.current, before.current);
            assert!(std::sync::Arc::ptr_eq(&after.queue, &before.queue));
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("escape", cx);
            assert!(!window.has_active_dialog(cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();

        let saved = std::fs::read(data.path().join("state.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved["interface_style"], "frosted_glass");
        assert_eq!(saved["playback"]["queue"].as_array().unwrap().len(), 3);
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[gpui_kit::test]
    fn close_prompt_can_be_cancelled_then_background_playback(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let playback = cx.update(|cx| {
            cx.set_quit_mode(gpui_kit::QuitMode::Explicit);
            super::AppServices::ensure(cx).playback
        });
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                super::popup::install_close_prompt(
                    window,
                    cx,
                    "缩到托盘",
                    |_| true,
                    |window, _| {
                        window.remove_window();
                    },
                );
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        drop(view);
        let mut window = gpui_kit::VisualTestContext::from_window(handle, cx);

        assert!(!window.simulate_close());
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.find("close-player-choices");
        })
        .unwrap();
        assert!(!window.simulate_close());
        cx.update_window(handle, |_, window, cx| {
            window.press("escape", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!window.simulate_close());
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("close-player-cancel", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);

        assert!(!window.simulate_close());
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("close-player-background", cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
        cx.update(|cx| assert_eq!(super::AppServices::ensure(cx).playback, playback));
    }

    #[gpui_kit::test]
    fn reopening_windows_releases_view_and_artwork_but_keeps_playback(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let playback = cx.update(|cx| super::AppServices::ensure(cx).playback);
        for _ in 0..3 {
            let (handle, view) = cx.update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| MusicDemo::new(window, cx))
                })
                .unwrap()
            });
            let weak_view = view.downgrade();
            let (artwork, lyrics_sequence, search_sequence) = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    let view = view.read(cx);
                    let released = (
                        view.artwork.downgrade(),
                        view.lyrics_sequence.clone(),
                        view.lyrics_search_sequence.clone(),
                    );
                    window.remove_window();
                    released
                })
                .unwrap();
            let order = std::sync::atomic::Ordering::Relaxed;
            let previous = (lyrics_sequence.load(order), search_sequence.load(order));
            cx.update(|_| drop(view));
            cx.run_until_parked();
            assert!(weak_view.upgrade().is_none());
            assert!(artwork.upgrade().is_none());
            assert_ne!(lyrics_sequence.load(order), previous.0);
            assert_ne!(search_sequence.load(order), previous.1);
            cx.update(|cx| assert_eq!(super::AppServices::ensure(cx).playback, playback));
        }
    }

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
                    px(crate::view_components::card_height(f32::from(tile.width)))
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
                let this = view.read(cx);
                let source = crate::OnlineSource::Qq;
                assert_eq!(
                    this.home_feed.key,
                    Some((source, this.providers.epoch(source)))
                );
                assert!(
                    this.home_cancel
                        .as_ref()
                        .is_some_and(|batch| !std::sync::Arc::ptr_eq(batch, &cancel))
                );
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
                let source = OnlineSource::Qq;
                view.update(cx, |this, cx| {
                    this.ensure_home(window, cx);
                    let epoch = this.providers.epoch(source);
                    let batch = this.home_cancel.clone().unwrap();
                    assert!(!this.providers.has_cookie(source));
                    assert!(this.accept_home_reply(
                        source,
                        epoch,
                        &batch,
                        HomeReply::Recommendations(Ok(vec![DiscoveryPlaylist {
                            source,
                            id: "7891591354".into(),
                            title: "QQ 推荐歌单".into(),
                            creator: String::new(),
                            cover_url: None,
                            count: Some(100),
                        }]))
                    ));
                });
                window.render_frame(cx);
                assert!(window.try_find(("recommend", 0usize)).is_some());
                assert!(window.try_find(("discovery", 1usize)).is_some());
                assert!(window.try_find(("discovery", 0usize)).is_none());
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
    fn navigation_lens_tracks_the_pointer_and_commits_on_release(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, test::TestEventExt};

        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            super::ui::InterfaceStyle::LiquidGlass.select(window, cx);
            window.render_frame(cx);
            let drag_area = window.find("window-drag-area").bounds();
            assert!(window.find("search-tab").bounds().right() <= drag_area.left());
            assert!(drag_area.size.width > px(0.0));
            let from = window.find("explore").bounds().center();
            let to = window.find("library").bounds().center();
            let mid = gpui_kit::point(from.x + (to.x - from.x) * 0.62, from.y + px(36.0));
            window.pointer_down(from, MouseButton::Left, cx);
            window.pointer_move(mid, Some(MouseButton::Left), cx);
            window.render_frame(cx);
            let lens = window.find(("nav-indicator", 0u32)).bounds();
            assert!((lens.center().x - mid.x).abs() < px(1.5));
            assert!(view.read(cx).filter == Filter::Netease);
            assert!(view.read(cx).navigation_back.is_empty());
            window.pointer_up(mid, MouseButton::Left, cx);
            assert!(view.read(cx).filter == Filter::Playlists);
            assert_eq!(view.read(cx).navigation_back.len(), 1);

            window.render_frame(cx);
            let from = window.find("playlists").bounds().center();
            let to = window.find("recent").bounds().center();
            let resting = window.find(("library-tab-indicator", 0u32)).bounds();
            assert!((resting.center().x - from.x).abs() < px(1.0));
            assert!((resting.center().y - from.y).abs() < px(1.0));

            let between = gpui_kit::point(from.x + (to.x - from.x) * 0.69, from.y + px(18.0));
            let grab_offset = gpui_kit::point(px(14.0), px(0.0));
            window.pointer_down(from + grab_offset, MouseButton::Left, cx);
            window.pointer_move(between + grab_offset, Some(MouseButton::Left), cx);
            window.render_frame(cx);
            let lens = window.find(("library-tab-indicator", 0u32)).bounds();
            assert!((lens.center().x - between.x).abs() < px(1.5));
            assert!(view.read(cx).filter == Filter::Playlists);
            window.pointer_move(to + grab_offset, Some(MouseButton::Left), cx);
            window.pointer_up(to + grab_offset, MouseButton::Left, cx);
            assert!(view.read(cx).filter == Filter::Recent);
            assert_eq!(view.read(cx).navigation_back.len(), 2);
            window.click("local", cx);
            assert!(view.read(cx).filter == Filter::Local);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn library_click_slides_between_tabs(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, _view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        let indicator = ("library-tab-indicator", 0u32);
        let (from, to) = cx
            .update_window(handle, |_, window, cx| {
                cx.set_reduce_motion(false);
                super::ui::InterfaceStyle::LiquidGlass.select(window, cx);
                window.render_frame(cx);
                window.click("library", cx);
                window.render_frame(cx);
                let from = window.find(indicator).bounds().center().x;
                let to = window.find("local").bounds().center().x;
                window.click("local", cx);
                window.render_frame(cx);
                assert!(
                    (window.find(indicator).bounds().center().x - from).abs() < px(1.0),
                    "点击首帧须保留旧位置"
                );
                (from, to)
            })
            .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(64));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mid = window.find(indicator).bounds().center().x;
            assert!(from < mid && mid < to, "透镜应经过两项之间");
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!((window.find(indicator).bounds().center().x - to).abs() < px(1.0));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn content_segments_follow_the_same_style_and_keep_their_selection(cx: &mut TestAppContext) {
        use super::ui::InterfaceStyle;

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
            window.click("collected", cx);
            window.render_frame(cx);
            window.click("collection-albums", cx);
            window.render_frame(cx);

            let library = ("library-tab-indicator", 0u32);
            let collection = ("collection-tab-indicator", 0u32);
            let options = [
                (library, "playlists", "collected"),
                (collection, "collection-playlists", "collection-albums"),
            ];
            for (_, previous, selection) in options {
                assert_eq!(
                    window.find(previous).bounds().right(),
                    window.find(selection).bounds().left()
                );
            }
            let library_tab_width = |window: &gpui_kit::Window| {
                let tabs = ["playlists", "collected", "recent", "local"]
                    .map(|id| window.find(id).bounds());
                assert!(tabs.iter().all(|tab| tab.top() == tabs[0].top()));
                assert!(tabs[3].right() <= window.find("main").bounds().right());
                tabs[0].size.width
            };
            let horizontal_width = library_tab_width(window);
            // Windows 回退字体下，较窄的分段会把四字标签缩成省略号。
            assert!(horizontal_width >= px(98.0));
            let top_height = window.find("library").bounds().size.height;
            InterfaceStyle::LiquidGlass.select(window, cx);
            window.render_frame(cx);
            assert!(library_tab_width(window) < horizontal_width);
            for (indicator, previous, selection) in options {
                let lens = window.find(indicator).bounds();
                let target = window.find(selection).bounds();
                assert!(target.left() > window.find(previous).bounds().right());
                assert!((lens.center().x - target.center().x).abs() <= px(1.0));
            }
            assert_eq!(window.find("library").bounds().size.height, top_height);
            assert!(view.read(cx).filter == Filter::Collected);
            assert!(view.read(cx).library_albums);

            InterfaceStyle::FrostedGlass.select(window, cx);
            window.render_frame(cx);
            assert_eq!(library_tab_width(window), horizontal_width);
            for (indicator, _, selection) in options {
                let indicator = window.find(indicator).bounds();
                let target = window.find(selection).bounds();
                assert!((indicator.center().x - target.center().x).abs() <= px(1.0));
            }
            assert_eq!(window.find("library").bounds().size.height, top_height);
            assert!(view.read(cx).library_albums);

            InterfaceStyle::Minimal.select(window, cx);
            window.render_frame(cx);
            assert_eq!(library_tab_width(window), horizontal_width);
            for (_, previous, selection) in options {
                assert_eq!(
                    window.find(previous).bounds().right(),
                    window.find(selection).bounds().left()
                );
            }
            assert!(view.read(cx).library_albums);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn source_picker_reveals_choices_and_keeps_its_right_edge(cx: &mut TestAppContext) {
        use std::time::Duration;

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
        let (closed, account) = cx
            .update_window(handle, |_, window, cx| {
                cx.set_reduce_motion(false);
                window.render_frame(cx);
                let closed = window.find("source-picker").bounds();
                let account = window.find("account").bounds();
                assert!(window.try_find("qq").is_none());
                assert!(window.try_find("qishui-source").is_none());
                window.hover("netease", cx);
                window.render_frame(cx);
                assert_eq!(window.find("source-picker").bounds(), closed);
                (closed, account)
            })
            .unwrap();

        cx.executor().advance_clock(Duration::from_millis(45));
        let opening = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let opening = window.find("source-picker").bounds();
                assert!(opening.size.width > closed.size.width);
                assert_eq!(opening.right(), closed.right());
                window.hover("account", cx);
                window.render_frame(cx);
                assert_eq!(window.find("source-picker").bounds(), opening);
                opening
            })
            .unwrap();

        cx.executor().advance_clock(Duration::from_millis(35));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let closing = window.find("source-picker").bounds();
            assert!(
                closed.size.width < closing.size.width && closing.size.width < opening.size.width
            );
            window.hover("netease", cx);
            window.render_frame(cx);
            assert_eq!(window.find("source-picker").bounds(), closing);
        })
        .unwrap();

        cx.executor().advance_clock(Duration::from_millis(250));
        let (netease, qq, qishui) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let open = window.find("source-picker").bounds();
                assert!(open.size.width > opening.size.width);
                assert_eq!(open.right(), closed.right());
                assert_eq!(window.find("account").bounds(), account);
                let qq = window.find("qq").bounds();
                assert!(qq.right() < window.find("netease").bounds().left());
                window.hover("qq", cx);
                window.render_frame(cx);
                assert_eq!(window.find("source-picker").bounds(), open);
                let netease = window.find(("source-card", 0usize)).bounds();
                let qq = window.find(("source-card", 1usize)).bounds();
                let qishui = window.find(("source-card", 2usize)).bounds();
                window.click("qq", cx);
                window.render_frame(cx);
                assert!(view.read(cx).filter == Filter::Qq);
                assert_eq!(window.find(("source-card", 0usize)).bounds(), netease);
                assert_eq!(window.find(("source-card", 1usize)).bounds(), qq);
                (netease, qq, qishui)
            })
            .unwrap();

        cx.executor().advance_clock(Duration::from_millis(110));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let old = window.find(("source-card", 0usize)).bounds();
            let incoming = window.find(("source-card", 1usize)).bounds();
            assert!(qq.right() < old.right() && old.right() < netease.right());
            assert!(qq.right() < incoming.right() && incoming.right() < netease.right());
            assert!(old.top() > netease.top());
            assert!(incoming.top() < qq.top());
            assert_eq!(window.find(("source-card", 2usize)).bounds(), qishui);

            let top_button = window.find("qq").bounds();
            let lower_button = window.find("netease").bounds();
            let overlap = top_button.intersect(&lower_button);
            assert!(overlap.size.width > px(0.0) && overlap.size.height > px(0.0));
            window.click_at("qq", overlap.center() - top_button.origin, cx);
            assert!(view.read(cx).filter == Filter::Qq, "重叠区只响应上层卡片");

            window.click("netease", cx);
            window.render_frame(cx);
            assert!(view.read(cx).filter == Filter::Netease);
            assert_eq!(window.find(("source-card", 0usize)).bounds(), old);
            assert_eq!(window.find(("source-card", 1usize)).bounds(), incoming);
        })
        .unwrap();

        cx.executor().advance_clock(Duration::from_millis(300));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(("source-card", 0usize)).bounds(), netease);
            assert_eq!(window.find(("source-card", 1usize)).bounds(), qq);
            window.click("qq", cx);
            window.hover("account", cx);
            window.render_frame(cx);
        })
        .unwrap();

        cx.executor().advance_clock(Duration::from_millis(300));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("source-picker").bounds(), closed);
            assert!(window.try_find("netease").is_none());
            assert_eq!(
                window.find(("source-card", 1usize)).bounds().right(),
                closed.right(),
            );

            cx.set_reduce_motion(true);
            for _ in 0..64 {
                if window.find("qq").focused() == Some(true) {
                    break;
                }
                window.focus_next(cx);
                window.render_frame(cx);
            }
            assert_eq!(window.find("qq").focused(), Some(true));
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(window.try_find("netease").is_some());
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.try_find("netease").is_none());
            assert_eq!(window.find("qq").focused(), Some(true));

            window.press("enter", cx);
            window.render_frame(cx);
            window.focus_next(cx);
            window.render_frame(cx);
            assert_eq!(window.find("netease").focused(), Some(true));
            window.press("enter", cx);
            window.render_frame(cx);
            assert!(view.read(cx).filter == Filter::Netease);
            assert!(window.try_find("qq").is_none());
            assert_eq!(window.find("netease").focused(), Some(true));

            window.press("enter", cx);
            window.render_frame(cx);
            for _ in 0..3 {
                window.focus_next(cx);
                window.render_frame(cx);
            }
            assert!(window.try_find("qq").is_none(), "焦点离开一组后应收起");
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
            // 窄窗仍能看到完整名称并点入汽水，入口不能与账号按钮重叠。
            cx.set_reduce_motion(true);
            window.hover("source-picker", cx);
            window.render_frame(cx);
            let entry = window.find("qishui-source").bounds();
            let label = window.find("qishui-source-label").bounds();
            assert!(
                entry.contains(&label.center())
                    && entry.right() <= window.find("account").bounds().left()
            );
            crate::interface::test_switch_source(window, "qishui-source", cx);
            window.render_frame(cx);
            window.find("qishui-mode-page");
            // 顶部平台分段控件切换浏览来源。
            crate::interface::test_switch_source(window, "qq", cx);
            assert!(view.read(cx).filter == Filter::Qq);
            use_demos_as_local_files(&view, cx);
            window.click("library", cx);
            assert!(view.read(cx).filter == Filter::Playlists);
            // 歌单页切换平台只改变读取来源，不离开当前分类。
            crate::interface::test_switch_source(window, "netease", cx);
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
            assert!(window.find("search-tab").visible());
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
            window.click("search-tab", cx);
            assert!(view.read(cx).lyrics_open);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(130));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mask = window.find("lyrics-reveal-mask").bounds();
            assert_eq!(mask, window.find("lyrics-view").bounds());
            assert!(window.try_find("search-tab").is_none());
            window.click("lyrics-settings", cx);
            assert!(view.read(cx).lyrics_settings_open);
            // 设置浮层拦住听歌台开关，第一次点击只关闭浮层。
            window.click("toggle-lyrics-deck", cx);
            assert!(view.read(cx).lyrics_open && !view.read(cx).lyrics_settings_open);
            assert!(!view.read(cx).lyrics_deck_collapsed);
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_open);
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
            assert!(window.find("search-tab").visible());
            window.click("cover-lyrics", cx);
            assert!(view.read(cx).lyrics_open);
            assert_eq!(window.find("lyrics-reveal-mask").bounds(), mask);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(260));
        let (deck, lyrics) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let deck = window.find("deck").bounds();
                let lyrics = window.find("lyrics-view").bounds();
                window.click("toggle-lyrics-deck", cx);
                assert_eq!(window.find("lyrics-view").bounds(), lyrics);
                (deck, lyrics)
            })
            .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(110));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let sliding_deck = window.find("deck").bounds();
            let wider_lyrics = window.find("lyrics-view").bounds();
            assert_eq!(sliding_deck.size, deck.size);
            assert!(sliding_deck.origin.x < deck.origin.x);
            assert!(wider_lyrics.origin.x > px(0.0) && wider_lyrics.origin.x < lyrics.origin.x);
            assert_eq!(wider_lyrics.right(), lyrics.right());
            window.click("toggle-lyrics-deck", cx);
            assert_eq!(window.find("lyrics-view").bounds(), wider_lyrics);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(260));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("deck").bounds(), deck);
            assert_eq!(window.find("lyrics-view").bounds(), lyrics);
            window.click("toggle-lyrics-deck", cx);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(220));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("deck").is_none());
            let full_lyrics = window.find("lyrics-reveal-mask").bounds();
            assert_eq!(full_lyrics.origin.x, px(0.0));
            window.press("escape", cx);
            assert_eq!(window.find("lyrics-reveal-mask").bounds(), full_lyrics);
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("deck").bounds(), deck);
            assert!(window.try_find("lyrics-reveal-mask").is_none());
            assert!(!view.read(cx).lyrics_settings_open);
            assert!(window.find("search-tab").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn compact_lyrics_covers_the_right_pane_and_toolbar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::shortcuts::bind(cx);
        });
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
            assert!(window.find("search-tab").visible());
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
            assert_eq!(translation.size.height, px(46.0));
            assert!(translation.bottom() <= romanization.origin.y);
            assert!(romanization.bottom() <= lyric.bottom());
            assert_eq!(window.find("deck").bounds(), deck);
            assert_eq!(window.find("cover-lyrics").bounds(), cover);
            assert_eq!(window.find("play-pause").bounds(), play);
            assert!(window.try_find("search-tab").is_none());
            assert!(window.try_find("account").is_none());
            assert!(window.try_find("explore-scroll").is_none());
            let main = window.find("main").bounds();
            assert_eq!(lyrics_view.origin, main.origin);
            assert_eq!(lyrics_view.bottom(), main.bottom());
            assert!(lyrics_view.origin.x > deck.right() && lyrics_view.origin.y < deck.origin.y);
            // 工具列竖排在歌词区左缘，窄窗口下也不压歌词；设置浮层从它右侧展开且不出歌词区。
            let rail = window.find("lyrics-rail").bounds();
            let settings = window.find("lyric-settings").bounds();
            assert!(rail.origin.x >= lyrics_view.origin.x && rail.right() <= lyric.origin.x);
            assert!(window.find("toggle-lyrics-deck").bounds().right() <= settings.origin.x);
            assert!(settings.right() <= lyrics_view.right());
            assert!(settings.origin.y >= lyrics_view.origin.y);
            assert!(settings.bottom() <= lyrics_view.bottom());
            assert!(window.find("lyrics-earlier").visible());
            // 单击步进 0.1 秒，“重置”归零。
            window.click("lyrics-earlier", cx);
            assert_eq!(view.read(cx).lyrics_offset_ms, 100);
            window.click("lyrics-later", cx);
            window.click("lyrics-later", cx);
            assert_eq!(view.read(cx).lyrics_offset_ms, -100);
            window.render_frame(cx);
            window.click("lyrics-reset-offset", cx);
            assert_eq!(view.read(cx).lyrics_offset_ms, 0);
            window.render_frame(cx);
            assert!(lyric.bottom() <= lyrics_view.bottom());
            window.click("lyrics-romanization", cx);
            window.render_frame(cx);
            assert!(window.try_find(("lyric-romanization", 0usize)).is_none());
            assert_eq!(window.find(("lyric", 0usize)).bounds(), lyric);
            // 字号“特大”让每句行高等比变大，设为应用级偏好；切回标准后行高复原。
            window.click(("lyrics-size-option", 3usize), cx);
            window.render_frame(cx);
            assert_eq!(crate::ui::LyricsSize::current(cx), crate::ui::LyricsSize::Huge);
            assert!(window.find(("lyric", 0usize)).bounds().size.height > lyric.size.height);
            window.click(("lyrics-size-option", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(window.find(("lyric", 0usize)).bounds(), lyric);
            // 再点一次设置按钮收起浮层，之后听歌台的按钮才接收点击。
            window.click("lyrics-settings", cx);
            assert!(!view.read(cx).lyrics_settings_open);
            window.click("next", cx);
            assert_eq!(view.read(cx).playback.read(cx).state().current, Some(1));
            assert!(view.read(cx).lyrics_open);
            window.render_frame(cx);
            assert!(window.find("queue-body").visible());
            assert!(view.read(cx).lyrics_open);
            assert!(window.find("clear-queue").visible());
            window.click("toggle-lyrics-deck", cx);
            window.render_frame(cx);
            assert!(view.read(cx).lyrics_open && view.read(cx).lyrics_deck_collapsed);
            assert!(window.try_find("deck").is_none());
            assert!(window.try_find("play-pause").is_none());
            assert!(window.try_find("queue-body").is_none());
            let expanded_lyrics = window.find("lyrics-view").bounds();
            assert!(expanded_lyrics.origin.x < lyrics_view.origin.x);
            assert_eq!(expanded_lyrics.right(), lyrics_view.right());
            window.click("toggle-lyrics-deck", cx);
            window.render_frame(cx);
            assert_eq!(window.find("deck").bounds(), deck);
            assert_eq!(window.find("lyrics-view").bounds(), lyrics_view);
            window.click("toggle-lyrics-deck", cx);
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(!view.read(cx).lyrics_deck_collapsed);
            assert!(window.find("queue-body").visible());
            assert!(window.find("explore-scroll").visible());
            assert!(window.find("search-tab").visible());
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
            window.render_frame(cx);
            assert!(window.find("queue-body").visible());
            // 行内操作只在悬停时出现。
            window.hover(("queue-row", 1usize), cx);
            window.click(("queue-up", 1usize), cx);
            assert_eq!(view.read(cx).playback_state.current, Some(1));
            assert_eq!(view.read(cx).playback_state.queue[0].title.as_str(), "潮汐");
            window.hover(("queue-row", 0usize), cx);
            window.click(("queue-remove", 0usize), cx);
            assert_eq!(view.read(cx).playback_state.queue.len(), 2);
            assert_eq!(view.read(cx).playback_state.current, Some(0));
            window.click("mute", cx);
            assert_eq!(view.read(cx).playback_state.volume, 0.0);
            window.click("mute", cx);
            assert_eq!(view.read(cx).playback_state.volume, 0.35);
            let mut volume = window.within("volume-zone");
            let track = volume.find("slider-bar-container").bounds();
            assert_eq!(track.size.height, px(28.0));
            volume.click_at(
                "slider-bar-container",
                gpui_kit::point(track.size.width * 0.5, track.size.height * 0.5),
                cx,
            );
            assert_eq!(view.read(cx).volume.read(cx).value().end(), 50.0);
            window.drag(
                track.center(),
                gpui_kit::point(track.left() + track.size.width * 0.8, track.top() - px(8.0)),
                cx,
            );
            assert_eq!(view.read(cx).volume.read(cx).value().end(), 80.0);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            assert_eq!(view.read(cx).playback_state.volume, 0.8);
            window.click("mute", cx);
            window.click("mute", cx);
            assert_eq!(view.read(cx).playback_state.volume, 0.8);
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
            assert!(view.read(cx).current_row(cx).is_none());
            assert!(view.read(cx).playback_state.current.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn queue_follows_playback_changes_without_interrupting_browsing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(960.0), px(720.0)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MusicDemo::new(window, cx)),
            )
            .unwrap()
        });
        let (playback, scroll) = cx.update(|cx| {
            let view = view.read(cx);
            (
                view.playback.clone(),
                view.queue_scroll.0.borrow().base_handle.clone(),
            )
        });
        let assert_centered = |index: usize, window: &gpui_kit::Window| {
            let row = window.find(("queue-row", index)).bounds();
            let viewport = scroll.bounds();
            assert!((row.center().y - viewport.center().y).abs() <= px(1.0));
        };
        let track = crate::library::demo_tracks().remove(0);
        cx.update(|cx| playback.update(cx, |core, cx| core.play_list(vec![track; 40], 24, cx)))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_centered(24, window);
            scroll.set_offset(Default::default());
        })
        .unwrap();

        cx.update(|cx| playback.update(cx, |core, cx| core.volume(0.5, cx)))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(scroll.offset().y, px(0.0));
        })
        .unwrap();

        cx.update(|cx| playback.update(cx, |core, cx| core.skip(core.state().session, true, cx)))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(view.read(cx).playback_state.current, Some(25));
            assert_centered(25, window);
        })
        .unwrap();

        let play_queued = |index, cx: &mut TestAppContext| {
            cx.update(|cx| {
                playback.update(cx, |core, cx| {
                    let queue = core.state().queue.clone();
                    core.play_queued(core.state().session, &queue, index, cx)
                })
            })
            .unwrap();
        };
        for current in [26, 37] {
            play_queued(current, cx);
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert_centered(current, window);
            })
            .unwrap();
        }

        for current in [38, 39] {
            play_queued(current, cx);
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(scroll.offset().y, -scroll.max_offset().y);
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn queue_drag_animates_reorder_and_landing_without_reloading(cx: &mut TestAppContext) {
        use gpui_kit::{
            App, InputEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window,
            point,
        };

        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        });
        let (session, target, first, second) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                // 启动落在推荐页，先经资料库切到本地音乐。
                use_demos_as_local_files(&view, cx);
                window.click("library", cx);
                window.render_frame(cx);
                window.click("local", cx);
                window.click("enqueue-all", cx);
                window.render_frame(cx);
                let session = view.read(cx).playback_state.session;
                let from = window.find(("queue-drag", 0usize)).bounds().center();
                let first = window.find(("queue-row", 0usize)).bounds();
                let second = window.find(("queue-row", 1usize)).bounds();
                let target = point(from.x + px(40.0), second.center().y);
                let button = MouseButton::Left;
                let modifiers = window.modifiers();
                let move_pointer = |window: &mut Window, position, pressed_button, cx: &mut App| {
                    window.dispatch_event(
                        MouseMoveEvent {
                            position,
                            pressed_button,
                            modifiers,
                        }
                        .to_platform_input(),
                        cx,
                    );
                    window.render_frame(cx);
                };
                move_pointer(window, from, None, cx);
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
                cx.set_reduce_motion(false);
                move_pointer(window, from + point(px(0.0), px(8.0)), Some(button), cx);
                move_pointer(window, target, Some(button), cx);
                assert_eq!(view.read(cx).queue_drag.as_ref().unwrap().target, 1);
                assert_eq!(
                    window.find(("queue-row", 1usize)).bounds().top(),
                    second.top()
                );
                assert_eq!(view.read(cx).playback_state.queue[0].title, "晨光");
                (session, target, first, second)
            })
            .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(55));
        let landing_left = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let midway = window.find(("queue-row", 1usize)).bounds().top();
                assert!(
                    first.top() < midway && midway < second.top(),
                    "邻行应连续让位"
                );
                let button = MouseButton::Left;
                let modifiers = window.modifiers();
                window.dispatch_event(
                    MouseUpEvent {
                        position: target,
                        button,
                        modifiers,
                        click_count: 1,
                    }
                    .to_platform_input(),
                    cx,
                );
                assert_eq!(view.read(cx).playback_state.current, Some(1));
                assert_eq!(view.read(cx).playback_state.queue[0].title, "潮汐");
                assert_eq!(view.read(cx).playback_state.session, session);
                window.render_frame(cx);
                let left = window.find(("queue-row", 1usize)).bounds().left();
                assert!(left > second.left(), "松手时应从指针下方开始落位");
                left
            })
            .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(55));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let left = window.find(("queue-row", 1usize)).bounds().left();
            assert!(
                second.left() < left && left < landing_left,
                "落位应有中间帧"
            );
        })
        .unwrap();

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(220));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(("queue-row", 1usize)).bounds(), second);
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
    fn song_artist_links_open_the_selected_credit_without_playing_the_row(cx: &mut TestAppContext) {
        use crate::{Detail, OnlineSource, Page, library::ArtistCredit};
        use gpui_kit::ElementId;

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
        cx.update_window(handle, |_, window, cx| {
            let mut song = crate::library::demo_tracks().remove(0);
            song.input = crate::AudioInput::Online(crate::domain::OnlineTrack::Netease {
                song_id: crate::domain::NeteaseSongId::parse("123").unwrap(),
            });
            song.artist = "歌手甲 / 歌手乙".into();
            song.artists = std::sync::Arc::new([
                ArtistCredit {
                    name: "歌手甲".into(),
                    id: Some("42".into()),
                },
                ArtistCredit {
                    name: "歌手乙".into(),
                    id: Some("43".into()),
                },
            ]);
            let queue = std::sync::Arc::new(vec![song.clone()]);
            view.update(cx, |view, cx| {
                view.select_filter(Filter::Netease, cx);
                view.page = Page::Library;
                view.home = false;
                view.replace_online_results(vec![song]);
                view.playback_state.queue = queue.clone();
                view.playback_state.current = Some(0);
            });
            let playback_before = view.read(cx).playback.read(cx).state().clone();
            let link = |group: ElementId, index: &str| {
                ElementId::NamedChild(std::sync::Arc::new(group), index.to_string().into())
            };
            for (group, index, expected) in [
                (("track-artists", 0usize).into(), "1", "43"),
                ("deck-artists".into(), "0", "42"),
                (("queue-artists", 0usize).into(), "1", "43"),
            ] {
                window.render_frame(cx);
                window.click(link(group, index), cx);
                let player = view.read(cx);
                assert!(matches!(
                    &player.detail,
                    Some(Detail::Artist { source: OnlineSource::Netease, id, .. }) if id == expected
                ));
                assert!(std::sync::Arc::ptr_eq(&player.playback_state.queue, &queue));
                let playback_after = player.playback.read(cx).state();
                assert_eq!(playback_after.session, playback_before.session);
                assert!(std::sync::Arc::ptr_eq(
                    &playback_after.queue,
                    &playback_before.queue
                ));
            }
            view.update(cx, |view, cx| view.go_history(false, window, cx));
            assert!(matches!(
                &view.read(cx).detail,
                Some(Detail::Artist { id, .. }) if id == "42"
            ));

            view.update(cx, |view, cx| {
                view.select_filter(Filter::Playlists, cx);
                view.library_source = OnlineSource::Qq;
                view.playback_state.session = view.playback_state.snapshot.session.wrapping_add(1);
                view.lyrics_open = true;
            });
            window.render_frame(cx);
            window.click(link("deck-artists".into(), "0"), cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(view.read(cx).playback_state.loading());
            view.update(cx, |view, _| {
                view.playlist_loading = false;
                view.playlist = None;
            });
            let history_len = view.read(cx).navigation_back.len();
            window.render_frame(cx);
            window.click(link("deck-artists".into(), "0"), cx);
            assert_eq!(view.read(cx).navigation_back.len(), history_len);
            view.update(cx, |view, cx| view.go_history(false, window, cx));
            assert!(view.read(cx).filter == Filter::Playlists);
            assert!(view.read(cx).library_source == OnlineSource::Qq);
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
                view.account_changed(OnlineSource::Netease, Some("已退出"), window, cx);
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
                // 歌词由封面按需打开。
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
            window.find("cover-lyrics");
            assert!(window.try_find("toggle-lyrics").is_none());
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
            window.find("login-netease");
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
            super::ui::InterfaceStyle::LiquidGlass.select(window, cx);
            window.render_frame(cx);
            window.find(("lyric-filters", 0u32));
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
            assert!(window.try_find(("browsing-lyric-marker", 2usize)).is_some());
            assert!(window.try_find(("browsing-lyric-marker", 1usize)).is_none());
            cx.set_reduce_motion(true);
            window.click("follow-lyrics", cx);
            assert!(!view.read(cx).lyrics_browsing);
            window.render_frame(cx);
            assert!(window.try_find("follow-lyrics").is_none());
            assert!(window.try_find(("browsing-lyric-marker", 2usize)).is_none());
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
            assert!(state.lyrics_singing, "唱到一半时随屏幕刷新出帧");
            // 暂停后不再出帧，填色停在当前位置。
            view.update(cx, |view, _| view.playback_state.snapshot.playing = false);
            window.render_frame(cx);
            let state = view.read(cx);
            assert!(!state.lyrics_singing);
            assert_eq!(state.lyrics_clock, Some(Duration::from_millis(1200)));
            // 唱完整句后即使仍在播放也不再重绘。
            view.update(cx, |view, _| {
                view.playback_state.snapshot.playing = true;
                view.playback_state.snapshot.position = Duration::from_millis(3000);
            });
            window.render_frame(cx);
            assert!(!view.read(cx).lyrics_singing);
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
