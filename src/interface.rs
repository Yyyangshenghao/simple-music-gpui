//! 按 DESIGN.md 的 Apple 设计语言组织的窗口壳：玻璃导航侧栏、工具栏、稳定内容区、悬浮玻璃播放条
//! 与专注阅读的歌词页。侧栏在 macOS 叠在系统窗口模糊上；播放条与浮层为 Liquid Glass 风格近似
//! （GPUI 不能模糊窗口内的内容），实色降级时换成不透明表面。动效只用于悬停、选择与面板进出，
//! 静止后不请求帧；业务操作仍交给既有协调方法，动画值不参与播放、账号或持久化判断。
use crate::artwork::ArtworkSize;
use crate::search_page::SearchSource;
use crate::ui::InterfaceStyle;
use crate::view_components::{GRID_GAP, card_columns, card_height, card_skeleton};
use crate::*;
use gpui_kit::component::WindowExt as _;

const TOOLBAR_HEIGHT: f32 = 52.0;
const TOOLBAR_INSET: f32 = 14.0;
const TOOLBAR_GAP: f32 = 8.0;
const TOOLBAR_ACTION_WIDTH: f32 = 30.0;
const WINDOW_BUTTON_WIDTH: f32 = 36.0;
const SOURCE_STACK_STEP: f32 = 5.0;
const SOURCE_CARD_HEIGHT: f32 = 28.0;
const SOURCE_GROUP_HEIGHT: f32 = 44.0;
const SOURCE_CARDS: [SearchSource; 3] = [
    SearchSource::Online(OnlineSource::Netease),
    SearchSource::Online(OnlineSource::Qq),
    SearchSource::Qishui,
];

pub(crate) fn window_controls_inset(window: &Window) -> f32 {
    if cfg!(target_os = "windows") && !window.is_fullscreen() {
        3.0 * WINDOW_BUTTON_WIDTH + TOOLBAR_GAP
    } else {
        0.0
    }
}

pub(crate) fn account_menu_right(window: &Window) -> f32 {
    TOOLBAR_INSET + window_controls_inset(window) + TOOLBAR_ACTION_WIDTH + TOOLBAR_GAP
}

#[cfg(target_os = "windows")]
fn post_window_command(window: &Window, command: usize) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    const WM_SYSCOMMAND: u32 = 0x0112;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PostMessageW(hwnd: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
    }

    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        // SAFETY: GPUI 持有该 HWND；系统命令只传整数，消息队列不会引用借用数据。
        unsafe { PostMessageW(handle.hwnd.get() as *mut c_void, WM_SYSCOMMAND, command, 0) };
    }
}

#[cfg(target_os = "windows")]
fn window_controls(window: &Window, cx: &App) -> AnyElement {
    const SC_MINIMIZE: usize = 0xf020;
    const SC_MAXIMIZE: usize = 0xf030;
    const SC_CLOSE: usize = 0xf060;
    const SC_RESTORE: usize = 0xf120;
    const BUTTON_HEIGHT: f32 = 34.0;

    let (icon, label, command) = if window.is_maximized() {
        ("icons/window-restore.svg", "还原", SC_RESTORE)
    } else {
        ("icons/window-maximize.svg", "最大化", SC_MAXIMIZE)
    };
    let buttons = [
        (
            "window-minimize",
            "icons/window-minimize.svg",
            "最小化",
            WindowControlArea::Min,
            SC_MINIMIZE,
        ),
        (
            "window-maximize",
            icon,
            label,
            WindowControlArea::Max,
            command,
        ),
        (
            "window-close",
            "icons/window-close.svg",
            "关闭",
            WindowControlArea::Close,
            SC_CLOSE,
        ),
    ];
    h_flex()
        .absolute()
        .top(px((TOOLBAR_HEIGHT - BUTTON_HEIGHT) / 2.0))
        .right(px(TOOLBAR_INSET))
        .children(buttons.map(|(id, icon, label, area, command)| {
            div().window_control_area(area).occlude().child(
                ui::icon_button(id, icon, 12.0, BUTTON_HEIGHT, false, cx)
                    .w(px(WINDOW_BUTTON_WIDTH))
                    .when(command == SC_CLOSE, |button| {
                        button
                            .surface(rgb(0xc42b1c).into(), rgb(0xa4261b).into())
                            .hover_foreground(white())
                    })
                    .accessibility_label(label)
                    .tooltip(label)
                    .on_click(move |event, window, _| {
                        // 鼠标由 GPUI 的 Windows 非客户区消息处理，保留系统窗口命中。
                        if !matches!(event, ClickEvent::Mouse(_)) {
                            post_window_command(window, command);
                        }
                    }),
            )
        }))
        .into_any_element()
}

struct SourcePickerState {
    hovered: bool,
    keyboard_open: bool,
    order: [SearchSource; 3],
    group_focus: FocusHandle,
    trigger_focus: FocusHandle,
}

#[cfg(test)]
pub(crate) fn test_switch_source(window: &mut Window, id: &str, cx: &mut App) {
    use gpui_kit::test::TestWindowExt;

    let reduce_motion = cx.reduce_motion();
    cx.set_reduce_motion(true);
    window.hover("source-picker", cx);
    window.click(id.to_string(), cx);
    cx.set_reduce_motion(reduce_motion);
}

/// 听歌台卡片与窗口边缘、右侧内容之间的留白；卡片浮在内容画布上，不用竖分隔线。
const DECK_INSET: f32 = 8.0;
const DECK_PADDING: f32 = 16.0;
const DECK_RADIUS: f32 = 20.0;
/// 流体玻璃播放岛圆角，原版 `.dock .panel { border-radius: 22px }`。
const LIQUID_DECK_RADIUS: f32 = 22.0;
/// 首页新歌行的高度：封面在左、文字在右。
pub(crate) const SONG_ROW_HEIGHT: f32 = 56.0;
/// 首页新歌行之间的纵向间距。
const SONG_ROW_GAP: f32 = 4.0;
/// 精选卡（每日推荐、私人雷达）的高度。
const FEATURED_HEIGHT: f32 = 96.0;
pub(crate) const CONTENT_MAX: f32 = 1240.0;

// 页面级间距与圆角，见 docs/page-redesign.md §4；三页共用，不在渲染函数里另写数值。
pub(crate) const PAGE_TOP: f32 = 8.0;
pub(crate) const PAGE_BOTTOM: f32 = 32.0;
/// 页头到正文。
pub(crate) const HEADER_GAP: f32 = 16.0;
/// 分区之间。
pub(crate) const SECTION_GAP: f32 = 32.0;
/// 分区标题到内容。
pub(crate) const SECTION_HEAD_GAP: f32 = 12.0;
/// 边长 44 以下的封面、菜单项。
/// 歌词工具列：距歌词区左缘的距离、玻璃条内边距，以及浮层的左边界（工具列右侧再留 10）。
pub(crate) const LYRICS_RAIL_INSET: f32 = 14.0;
const LYRICS_RAIL_PAD: f32 = 6.0;
/// 工具列整体宽度：34 的按钮、两侧内边距与 1px 描边。
const LYRICS_RAIL_WIDTH: f32 = 34.0 + LYRICS_RAIL_PAD * 2.0 + 2.0;
pub(crate) const LYRICS_FLYOUT_LEFT: f32 = LYRICS_RAIL_INSET + 34.0 + LYRICS_RAIL_PAD * 2.0 + 12.0;
pub(crate) const RADIUS_XS: f32 = 6.0;
/// 行、按钮、输入框与边长 45～96 的封面。
pub(crate) const RADIUS_SM: f32 = 8.0;
/// 卡片封面、详情大封面与提示条。
pub(crate) const RADIUS_MD: f32 = 12.0;
/// 精选卡与引导卡。
pub(crate) const RADIUS_LG: f32 = 16.0;

#[derive(Default)]
pub(crate) struct HomeFeed {
    pub(crate) key: Option<(OnlineSource, u64)>,
    visible: bool,
    pub(crate) scroll: ScrollHandle,
    /// 用户正在就近重试的分区：它的结果直接替换眼前内容，不进“有新内容”。
    retrying: Option<HomePart>,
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

    /// 刷新读回、尚未替换到眼前的内容。
    fn has_updates(&self) -> bool {
        self.recommendations.next.is_some()
            || self.daily.next.is_some()
            || self.radar.next.is_some()
            || self.charts.next.is_some()
            || self.new_songs.next.is_some()
    }

    /// 开始就近重试：没有内容的分区清掉失败说明，回到读取中的呈现；已有内容的分区保留
    /// 提示条，重试被取消时失败状态不会静默丢失。
    fn begin_retry(&mut self, part: HomePart) {
        fn reset<T>(section: &mut HomeSection<T>) {
            if section.shown.is_none() {
                section.error = None;
            }
        }
        match part {
            HomePart::Recommendations => reset(&mut self.recommendations),
            HomePart::Daily => reset(&mut self.daily),
            HomePart::Radar => reset(&mut self.radar),
            HomePart::Charts => reset(&mut self.charts),
            HomePart::NewSongs => reset(&mut self.new_songs),
        }
        self.retrying = Some(part);
    }

    fn enter_part(&mut self, part: HomePart) {
        match part {
            HomePart::Recommendations => self.recommendations.enter(),
            HomePart::Daily => self.daily.enter(),
            HomePart::Radar => self.radar.enter(),
            HomePart::Charts => self.charts.enter(),
            HomePart::NewSongs => self.new_songs.enter(),
        }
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

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum HomePart {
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
    skipped: usize,
}

pub(crate) enum HomeReply {
    Recommendations(Result<Vec<DiscoveryPlaylist>, String>),
    Daily(Result<HomeDaily, String>),
    Radar(Result<HomeRadar, String>),
    Charts(Result<Vec<DiscoveryPlaylist>, String>),
    NewSongs(Result<HomeDaily, String>),
}

impl HomePart {
    fn failed(self, error: String) -> HomeReply {
        match self {
            Self::Recommendations => HomeReply::Recommendations(Err(error)),
            Self::Daily => HomeReply::Daily(Err(error)),
            Self::Radar => HomeReply::Radar(Err(error)),
            Self::Charts => HomeReply::Charts(Err(error)),
            Self::NewSongs => HomeReply::NewSongs(Err(error)),
        }
    }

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
                            // 保留读回的第一页：卡片取前三张封面，播放钮播放这一页。
                            .map(|page| HomeRadar {
                                tracks: page.tracks,
                                total: page.total,
                                skipped: 0,
                            })
                    }
                    DiscoveryContent::Tracks {
                        tracks, skipped, ..
                    } if tracks
                        .iter()
                        .all(|track| track.online_source() == Some(source)) =>
                    {
                        Ok(HomeRadar {
                            total: (!tracks.is_empty()).then_some(tracks.len()),
                            tracks,
                            skipped,
                        })
                    }
                    _ => Err(invalid()),
                }
            })),
        }
    }
}

/// 保存当前筛选的原始下标。播放进度、悬停等重绘可以直接复用同一份结果。
#[derive(Default)]
struct ShelfFilter(RefCell<Option<ShelfMatches>>);

#[derive(Clone)]
struct ShelfMatches {
    needle: String,
    collected: bool,
    total: usize,
    indices: Rc<Vec<usize>>,
}

impl ShelfFilter {
    fn matches<T>(
        &self,
        items: &[T],
        needle: String,
        collected: bool,
        in_category: impl Fn(&T) -> bool,
        matches_name: impl Fn(&T, &str) -> bool,
    ) -> ShelfMatches {
        let mut cache = self.0.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.needle == needle
            && previous.collected == collected
        {
            return previous.clone();
        }
        let mut total = 0;
        let mut indices = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if in_category(item) {
                total += 1;
                if matches_name(item, &needle) {
                    indices.push(index);
                }
            }
        }
        let result = ShelfMatches {
            needle,
            collected,
            total,
            indices: Rc::new(indices),
        };
        *cache = Some(result.clone());
        result
    }
}

/// 我的库歌单架：一次读完当前平台账号的全部歌单（至多 2000 项），歌单/收藏两页按 `subscribed` 分开展示。
pub(crate) struct LibraryShelf {
    filter: ShelfFilter,
    source: OnlineSource,
    epoch: u64,
    loading: bool,
    playlists: Vec<providers::UserPlaylist>,
    error: Option<String>,
    limited: bool,
}

/// 收藏专辑独立于账号歌单读取，响应只写回发起时的请求与账号。
pub(crate) struct AlbumShelf {
    filter: ShelfFilter,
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
            filter: ShelfFilter::default(),
            albums,
            loading: false,
            error: None,
            request: Arc::new(()),
        }
    }
}

impl LibraryShelf {
    fn apply_pages(
        &mut self,
        playlists: Vec<providers::UserPlaylist>,
        limited: bool,
        error: Option<String>,
    ) {
        if error.is_none() || self.playlists.is_empty() {
            self.playlists = playlists;
            self.filter = ShelfFilter::default();
            self.limited = limited;
        }
        self.error = error;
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
            filter: ShelfFilter::default(),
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

/// 曲目行骨架：与曲目行等高，列位置一致。
pub(crate) fn track_skeleton(id: (&'static str, usize), p: &ui::Palette) -> AnyElement {
    h_flex()
        .id(id)
        .test_support()
        .w_full()
        .h(px(54.0))
        .pb(px(2.0))
        .px(px(12.0))
        .gap(px(12.0))
        .child(div().w(px(24.0)).flex_shrink_0())
        .child(
            div()
                .size(px(40.0))
                .flex_shrink_0()
                .rounded(px(RADIUS_XS))
                .bg(p.fill),
        )
        .child(
            v_flex()
                .flex_1()
                .gap(px(8.0))
                .child(
                    div()
                        .w(relative(0.4))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(p.fill),
                )
                .child(
                    div()
                        .w(relative(0.2))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(p.fill),
                ),
        )
        .pulse(ElementId::NamedInteger(
            format!("{}-pulse", id.0).into(),
            id.1 as u64,
        ))
        .into_any_element()
}

/// 首页新歌行骨架：与新歌行等尺寸。
fn song_skeleton(index: usize, width: f32, p: &ui::Palette) -> AnyElement {
    h_flex()
        .w(px(width))
        .h(px(SONG_ROW_HEIGHT))
        .px(px(8.0))
        .gap(px(12.0))
        .child(
            div()
                .size(px(40.0))
                .flex_shrink_0()
                .rounded(px(RADIUS_XS))
                .bg(p.fill),
        )
        .child(
            v_flex()
                .flex_1()
                .gap(px(8.0))
                .child(
                    div()
                        .w(relative(0.4))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(p.fill),
                )
                .child(
                    div()
                        .w(relative(0.2))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(p.fill),
                ),
        )
        .pulse(("home-new-song-skeleton", index))
        .into_any_element()
}

/// 分区内的状态说明：空、读取中或失败；失败时就近给出重试，不借用“查看全部”。
pub(crate) fn section_status(
    text: impl Into<SharedString>,
    retry: Option<Control>,
    p: &ui::Palette,
) -> Div {
    h_flex()
        .w_full()
        .py(px(16.0))
        .gap(px(12.0))
        .child(
            div()
                .min_w_0()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text.into()),
        )
        .children(retry)
}

/// 就地筛选：筛选词（已转小写）为空时全部通过，否则任一字段包含它即可，不区分大小写。
pub(crate) fn name_matches<'a>(needle: &str, fields: impl IntoIterator<Item = &'a String>) -> bool {
    needle.is_empty()
        || fields
            .into_iter()
            .any(|field| field.to_lowercase().contains(needle))
}

/// 听歌台所占的左栏宽度，含卡片四周的留白。
/// 把歌词版本、歌词设置这类浮层放到工具列右侧并垂直居中；绘制在点外部关闭的遮罩之上。
pub(crate) fn lyrics_flyout(panel: impl IntoElement, progress: f32) -> AnyElement {
    deferred(
        v_flex()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(LYRICS_FLYOUT_LEFT))
            .justify_center()
            .child(motion::flyout_frame(panel, progress)),
    )
    .with_priority(2)
    .into_any_element()
}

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

/// 分区标题右侧的“查看全部”：各分区用词与尺寸一致。
pub(crate) fn see_all(id: impl Into<ElementId>, cx: &App) -> Control {
    ui::push_button(id, "查看全部", false, cx).h(px(26.0))
}

/// 就近说明：图标加文字，不只靠颜色传达。
pub(crate) fn notice(text: impl Into<SharedString>, p: &ui::Palette) -> Div {
    h_flex()
        .w_full()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(RADIUS_MD))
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
    let hint = hint.into();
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
        .when(!hint.is_empty(), |column| {
            column.child(
                div()
                    .max_w(px(420.0))
                    .text_size(px(12.0))
                    .text_center()
                    .text_color(p.secondary)
                    .child(hint),
            )
        })
        .children(action.map(|action| div().mt(px(8.0)).child(action)))
}

// 播放岛时间按 mm:ss 补零显示。
fn clock(time: Duration) -> String {
    let total = time.as_secs();
    format!("{:02}:{:02}", total / 60, total % 60)
}

fn source_color(source: OnlineSource) -> u32 {
    if source == OnlineSource::Netease {
        ui::NETEASE
    } else {
        ui::QQ
    }
}

pub(crate) fn source_logo(source: OnlineSource) -> &'static str {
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
        self.navigation_back.push(self.current_route());
        if self.navigation_back.len() > 32 {
            self.navigation_back.remove(0);
        }
        self.navigation_forward.clear();
    }

    /// 一级导航“为你推荐”：回到当前平台的推荐首页。
    fn open_explore(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Explore && self.home {
            return;
        }
        self.push_history();
        let filter = if self.page == Page::Library && self.library_qishui {
            Filter::Qishui
        } else {
            source_filter(self.selected_source().unwrap_or(self.library_source))
        };
        self.select_filter(filter, cx);
    }

    fn open_qishui_modes(&mut self, cx: &mut Context<Self>) {
        if self.filter != Filter::Qishui {
            self.push_history();
            self.select_filter(Filter::Qishui, cx);
        }
    }

    /// 一级导航“资料库”：回到上次停留的资料库分类，默认是我的歌单。
    fn open_library(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Explore {
            self.library_qishui = self.filter == Filter::Qishui;
        }
        let section = self.library_origin().unwrap_or(self.library_section);
        self.open_section(section, cx);
    }

    pub(super) fn on_qishui_library(&self) -> bool {
        self.page == Page::Library
            && self.library_qishui
            && matches!(self.filter, Filter::Playlists | Filter::Collected)
    }

    pub(super) fn on_qishui_detail(&self) -> bool {
        self.on_qishui_library() && matches!(self.detail, Some(Detail::QishuiPlaylist { .. }))
    }

    /// 资料库二级分类。
    fn open_section(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.page == Page::Library && self.filter == filter && !self.on_qishui_detail() {
            return;
        }
        self.push_history();
        self.select_filter(filter, cx);
        self.library_sort_open = false;
    }

    pub(crate) fn go_history(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        if let Some(Route {
            page,
            filter,
            detail,
            library_source,
            library_qishui,
        }) = route
        {
            self.close_lyrics(cx);
            let current = self.current_route();
            if forward {
                self.navigation_back.push(current);
            } else {
                self.navigation_forward.push(current);
            }
            let shelf = (self.on_qishui_library()
                && library_qishui
                && page == Page::Library
                && self.filter == filter)
                .then(|| self.qishui_shelf.take())
                .flatten();
            self.select_filter(filter, cx);
            if shelf.is_some() {
                self.qishui_shelf = shelf;
            }
            self.page = page;
            self.home = page == Page::Explore;
            self.library_source = library_source;
            self.library_qishui = library_qishui;
            if let Some(detail) = detail {
                self.show_detail(detail, window, cx);
            }
            cx.notify();
        }
    }

    fn current_route(&self) -> Route {
        Route {
            page: self.page,
            filter: self.filter,
            detail: self.current_detail(),
            library_source: self.library_source,
            library_qishui: self.library_qishui,
        }
    }

    /// 当前详情及其分区状态，用于写入返回历史。
    fn current_detail(&self) -> Option<Detail> {
        let mut detail = self.detail.clone()?;
        if let Detail::Artist { albums, .. } = &mut detail {
            *albums = self.artist.as_ref().is_some_and(|artist| artist.albums_tab);
        }
        Some(detail)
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
            .map(|route| route.filter)
            .filter(|filter| matches!(filter, Filter::Playlists | Filter::Collected))
    }

    /// 切换浏览来源：探索页换平台首页；歌单/收藏页只换读取的平台，不改变当前播放来源。
    fn switch_source(&mut self, source: OnlineSource, cx: &mut Context<Self>) {
        // 搜索页切换平台只换显示的结果分栏；该平台没有当前关键词的结果时由渲染补搜。
        if self.page == Page::Search {
            self.select_search_source(SearchSource::Online(source), cx);
            return;
        }
        if self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected)
        {
            if self.library_qishui || self.library_source != source {
                if self.on_qishui_detail() {
                    self.select_filter(self.filter, cx);
                }
                self.library_qishui = false;
                self.qishui_shelf = None;
                self.library_source = source;
                cx.notify();
            }
            return;
        }
        let filter = source_filter(source);
        if self.filter == filter && self.home {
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
        self.wake_lyrics_rail(window, cx);
    }

    pub(crate) fn close_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.lyrics_open {
            self.lyrics_open = false;
            self.lyrics_deck_collapsed = false;
            self.lyrics_sequence.fetch_add(1, Ordering::Relaxed);
            self.lyrics_picker.open = false;
            cx.notify();
        }
    }

    /// 右上角头像按钮：展开或收起账号菜单。菜单不换页，底下的页面与播放照常。
    pub(crate) fn toggle_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.account_open;
        self.close_menus();
        self.account_open = open;
        // 按钮不夺焦点；交还主视图，Esc 才是关菜单。
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_home_route(&self) -> bool {
        self.page == Page::Explore && self.home && self.filter != Filter::Qishui
    }

    pub(crate) fn cancel_home(&mut self) {
        self.cancel_home_request();
        self.home_feed.visible = false;
    }

    fn cancel_home_request(&mut self) {
        if let Some(cancel) = self.home_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.home_feed.retrying = None;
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
            self.request_home(source, epoch, false, None, window, cx);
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
        if id == "radar" && source == OnlineSource::Qq {
            return self
                .home_feed
                .radar
                .shown
                .as_ref()
                .filter(|page| !page.tracks.is_empty())
                .map(|page| HomeDaily {
                    title: "雷达推荐".into(),
                    tracks: page.tracks.clone(),
                    skipped: page.skipped,
                });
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
            self.request_home(source, epoch, true, None, window, cx);
            cx.notify();
        }
    }

    /// 只重新读取一个分区；沿用批次与账号版本核对，批次读取期间不重复发起。
    pub(crate) fn retry_home(
        &mut self,
        part: HomePart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((source, epoch)) = self.home_feed.key else {
            return;
        };
        if self.home_cancel.is_none() && self.home_matches(source, epoch) {
            self.request_home(source, epoch, false, Some(part), window, cx);
            if self.home_cancel.is_some() {
                self.home_feed.begin_retry(part);
            }
            cx.notify();
        }
    }

    fn request_home(
        &mut self,
        source: OnlineSource,
        epoch: u64,
        refresh: bool,
        only: Option<HomePart>,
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
            if only.map_or(refresh || unrequested, |only| only == part)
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
                let reply = io_pool::run_or(
                    move || {
                        if canceled.load(Ordering::Relaxed) || !providers.is_current(source, epoch)
                        {
                            return None;
                        }
                        Some(part.load(&providers, source, epoch, &canceled))
                    },
                    || Some(part.failed(io_pool::BUSY.into())),
                )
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
        // 重试批次只有这一个分区：用户点的就是它，结果直接显示。
        if let Some(part) = self.home_feed.retrying.take() {
            self.home_feed.enter_part(part);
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

    /// 顶部玻璃分段导航：指示器在推荐、资料库和搜索之间滑动。
    fn nav_bar(&self, item_width: f32, cx: &mut Context<Self>) -> AnyElement {
        use crate::segment_strip::{
            LENS_GAP, LENS_PADDING, LensContent, SegmentItem, SegmentStrip,
        };

        const ITEM_HEIGHT: f32 = 28.0;
        const LABEL_SIZE: f32 = 13.0;
        let p = ui::palette(cx);
        let item_height = if p.frosted { 30.0 } else { ITEM_HEIGHT };
        let items = [
            ("explore", "为你推荐", Page::Explore),
            ("library", "资料库", Page::Library),
            ("search-tab", "搜索", Page::Search),
        ];
        let selected = items.iter().position(|(_, _, page)| *page == self.page);
        let mut buttons = Vec::new();
        for (index, (id, label, page)) in items.into_iter().enumerate() {
            let active = selected == Some(index);
            buttons.push(
                Control::new(id, cx)
                    .w(px(item_width))
                    .h(px(item_height))
                    .rounded(px(if p.liquid || p.frosted {
                        item_height / 2.0
                    } else {
                        8.0
                    }))
                    .when_else(
                        p.liquid,
                        |item| item.surface(transparent_black(), transparent_black()),
                        |item| {
                            item.when(active, |item| item.surface(p.hover.opacity(0.5), p.pressed))
                                .foreground(if active { p.text } else { p.secondary })
                                .hover_foreground(p.text)
                                .text_size(px(LABEL_SIZE))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .label(label)
                        },
                    )
                    .accessibility_label(label)
                    .when(page == Page::Search, |button| {
                        button.tooltip(shortcuts::hint("搜索", "F"))
                    })
                    .toggled(active),
            );
        }
        let track = h_flex().flex_shrink_0().when_else(
            p.liquid,
            |track| track.p(px(LENS_PADDING)).gap(px(LENS_GAP)),
            |track| track.p(px(2.0)),
        );
        let track = if p.frosted {
            let tint = if p.dark {
                p.content
            } else {
                p.glass.blend(p.pressed)
            };
            // 边框画在独立底层，滑块和拖动共用分段轨道的 2 点内边距。
            track.child(
                ui::frosted_surface(div().absolute().inset_0(), &p, 999.0, tint.alpha(0.95))
                    .border_color(p.separator),
            )
        } else {
            ui::glass(track, &p, if p.liquid { 999.0 } else { 10.0 })
        };
        SegmentStrip {
            id: "nav-indicator",
            track,
            width: item_width,
            selected,
            palette: p,
            buttons,
            lens: p.liquid.then(|| {
                LensContent::new(
                    items
                        .into_iter()
                        .map(|(id, label, _)| SegmentItem::text(id, label))
                        .collect(),
                    ITEM_HEIGHT,
                    LABEL_SIZE,
                )
            }),
            select: cx.listener(
                move |this, index: &usize, window, cx| match items[*index].2 {
                    Page::Explore => this.open_explore(cx),
                    Page::Library => this.open_library(cx),
                    Page::Search => this.open_search_page(false, window, cx),
                },
            ),
        }
        .into_any_element()
    }

    /// 资料库内的二级分段；收藏内部再区分歌单与专辑。
    fn library_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::segment_strip::{SegmentIcon, SegmentItem, segmented_choice};
        let items: [(&'static str, &'static str, &'static str, Filter); 4] = [
            (
                "playlists",
                "我的歌单",
                "interface/library-playlists.svg",
                Filter::Playlists,
            ),
            (
                "collected",
                "我的收藏",
                "interface/library-collected.svg",
                Filter::Collected,
            ),
            (
                "recent",
                "最近播放",
                "interface/library-recent.svg",
                Filter::Recent,
            ),
            (
                "local",
                "本地音乐",
                "interface/library-local.svg",
                Filter::Local,
            ),
        ];
        let origin = self.library_origin();
        let selected = items
            .iter()
            .position(|(_, _, _, filter)| origin == Some(*filter));
        // 横排为系统回退字体的四字标签、图标、间距和内边距预留宽度。
        let width = if ui::palette(cx).liquid { 64.0 } else { 98.0 };
        segmented_choice(
            "library-tab-indicator",
            selected,
            width,
            items.map(|(id, label, icon, _)| SegmentItem {
                icon: Some(SegmentIcon::Glyph(icon)),
                ..SegmentItem::text(id, label)
            }),
            cx.listener(move |this, index: &usize, _, cx| {
                this.open_section(items[*index].3, cx);
            }),
            cx,
        )
    }

    /// 当前平台靠右固定，另外两个平台从卡片叠层向左展开。
    fn source_picker(
        &self,
        item: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let library = self.page == Page::Library
            && matches!(self.filter, Filter::Playlists | Filter::Collected);
        if !library && self.page == Page::Library {
            return None;
        }
        let p = ui::palette(cx);
        let minimal = InterfaceStyle::current(cx) == InterfaceStyle::Minimal;
        let (radius, surface, edge) = if p.liquid {
            (
                SOURCE_CARD_HEIGHT / 2.0,
                p.content.blend(p.glass).opacity(0.94),
                p.glass_edge,
            )
        } else if minimal {
            (6.0, p.fill, p.separator)
        } else if p.frosted {
            (8.0, p.glass, p.glass_edge)
        } else {
            (8.0, p.content.blend(p.popover), p.glass_edge)
        };
        let current = if self.page == Page::Search {
            self.search_page.source
        } else if self.filter == Filter::Qishui || self.on_qishui_library() {
            SearchSource::Qishui
        } else if library {
            SearchSource::Online(self.library_source)
        } else {
            SearchSource::Online(self.selected_source().unwrap_or(self.library_source))
        };
        let state = window.use_keyed_state("source-picker-state", cx, |_, cx| {
            let mut order = SOURCE_CARDS;
            let current_slot = order.iter().position(|source| *source == current).unwrap();
            order.swap(0, current_slot);
            SourcePickerState {
                hovered: false,
                keyboard_open: false,
                order,
                group_focus: cx.focus_handle(),
                trigger_focus: cx.focus_handle(),
            }
        });
        let picker_state = state.read(cx);
        let group_focus = picker_state.group_focus.clone();
        let trigger_focus = picker_state.trigger_focus.clone();
        let group_focused = group_focus.contains_focused(window, cx);
        let choice_focused =
            group_focused && !group_focus.is_focused(window) && !trigger_focus.is_focused(window);
        let keyboard_open = picker_state.keyboard_open;
        let keyboard_expanded = (group_focused && keyboard_open) || choice_focused;
        let expanded = picker_state.hovered || keyboard_expanded;
        let mut order = picker_state.order;
        let current_slot = order.iter().position(|source| *source == current).unwrap();
        if current_slot != 0 || (keyboard_open && !group_focused) {
            order.swap(0, current_slot);
            state.update(cx, |state, _| {
                state.order = order;
                state.keyboard_open = keyboard_open && group_focused;
            });
        }
        let reveal = motion::source_picker_reveal(expanded, window, cx);
        let stride = SOURCE_STACK_STEP + (item + 4.0 - SOURCE_STACK_STEP) * reveal;
        let width = item + 2.0 * stride;

        let mut positions = std::array::from_fn::<_, 3, _>(|slot| {
            let source = order[slot];
            let source_id = SOURCE_CARDS
                .iter()
                .position(|entry| *entry == source)
                .unwrap();
            let position = motion::source_card_position(source_id, slot, window, cx);
            (slot, source, source_id, position)
        });
        // 按画面上的深度绘制，改变目标槽位时保留当前的遮挡关系。
        positions.sort_by(|a, b| {
            a.3.prominence
                .total_cmp(&b.3.prominence)
                .then_with(|| b.3.offset.total_cmp(&a.3.offset))
                .then_with(|| a.2.cmp(&b.2))
        });

        let card = |source, slot, height, visibility, foreground| {
            let selected = slot == 0;
            let (id, label, name, mark) = match source {
                SearchSource::Online(source) => {
                    let (id, label) = match source {
                        OnlineSource::Netease => ("netease", "网易云"),
                        OnlineSource::Qq => ("qq", "QQ"),
                    };
                    (
                        id,
                        label,
                        source.label(),
                        img(source_logo(source)).size(px(13.0)).into_any_element(),
                    )
                }
                SearchSource::Qishui => (
                    "qishui-source",
                    "汽水",
                    "汽水音乐",
                    QrTarget::Qishui.mark(13.0).into_any_element(),
                ),
            };
            Control::new(id, cx)
                .tab_index(slot as isize)
                .w(px(item))
                .h(px(height))
                .rounded(px(radius))
                .foreground(foreground)
                .hover_foreground(p.text)
                .accessibility_label(if selected {
                    format!("{name}，切换平台")
                } else {
                    name.to_string()
                })
                .toggled(selected)
                .child(
                    h_flex().gap(px(6.0)).opacity(visibility).child(mark).child(
                        div()
                            .id(format!("{id}-label"))
                            .test_support()
                            .whitespace_nowrap()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label),
                    ),
                )
        };

        let activate = |source, selected| {
            let state = state.clone();
            cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if selected && event.is_keyboard() {
                    state.update(cx, |state, cx| {
                        state.keyboard_open = !state.keyboard_open;
                        cx.notify();
                    });
                    return;
                }
                if !selected && event.is_keyboard() {
                    state.update(cx, |state, cx| {
                        state.keyboard_open = false;
                        state.trigger_focus.focus(window, cx);
                        cx.notify();
                    });
                }
                match source {
                    SearchSource::Online(source) => this.switch_source(source, cx),
                    SearchSource::Qishui => match this.page {
                        Page::Search => this.select_search_source(source, cx),
                        Page::Library => {
                            this.library_qishui = true;
                            cx.notify();
                        }
                        _ => this.open_qishui_modes(cx),
                    },
                }
            })
        };

        let hover_state = state.clone();
        let picker = div()
            .id("source-picker")
            .test_support()
            .occlude()
            .track_focus(&group_focus)
            .tab_group()
            .absolute()
            .top_0()
            .right_0()
            .w(px(width))
            .h(px(SOURCE_GROUP_HEIGHT))
            .flex_shrink_0()
            .on_hover(move |hovered, _, cx| {
                hover_state.update(cx, |state, cx| {
                    if state.hovered != *hovered {
                        state.hovered = *hovered;
                        cx.notify();
                    }
                });
            })
            .when(keyboard_expanded, |picker| {
                let outside_state = state.clone();
                let root_focus = self.focus.clone();
                let escape_state = state.clone();
                picker
                    .on_mouse_down_out(move |_, window, cx| {
                        outside_state.update(cx, |state, cx| {
                            state.keyboard_open = false;
                            root_focus.focus(window, cx);
                            cx.notify();
                        });
                    })
                    .on_key_down(move |event, window, cx| {
                        if event.keystroke.key == "escape" {
                            escape_state.update(cx, |state, cx| {
                                state.hovered = false;
                                state.keyboard_open = false;
                                state.trigger_focus.focus(window, cx);
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                    })
            });
        let cards = positions
            .into_iter()
            .map(|(slot, source, source_id, position)| {
                let motion::SourceCardPosition {
                    offset,
                    prominence,
                    lift,
                } = position;
                let inset = 1.5 * offset * (1.0 - reveal);
                let height = SOURCE_CARD_HEIGHT - 2.0 * inset;
                let top = (SOURCE_GROUP_HEIGHT - SOURCE_CARD_HEIGHT) / 2.0 + inset + lift;
                let visibility = reveal + (1.0 - reveal) * prominence;
                // 两张卡最接近时减淡文字，让卡边和换位轨迹保持清楚。
                let crossing = 4.0 * prominence * (1.0 - prominence);
                let label_visibility = visibility * (1.0 - crossing.powi(4));
                let foreground = motion::lerp_color(p.secondary, p.text, prominence);
                div()
                    .id(("source-card", source_id))
                    .test_support()
                    .absolute()
                    .right(px(offset * stride))
                    .top(px(top))
                    .w(px(item))
                    .h(px(height))
                    .rounded(px(radius))
                    .border_1()
                    .border_color(edge)
                    .bg(if p.frosted {
                        ui::frosted_gradient(&p, surface)
                    } else {
                        surface.into()
                    })
                    .when(!p.liquid && !p.solid, |layer| {
                        layer.shadow(vec![
                            BoxShadow::new(px(0.0), px(1.0), p.glass_highlight.opacity(0.5))
                                .inset(),
                        ])
                    })
                    .when(slot == 0 || visibility > 0.0, |layer| {
                        layer.child(
                            card(source, slot, height - 2.0, label_visibility, foreground)
                                .w_full()
                                .when(slot == 0, |card| card.track_focus(&trigger_focus))
                                .disabled(slot > 0 && !expanded)
                                .on_click(activate(source, slot == 0)),
                        )
                    })
            })
            .collect::<Vec<_>>();

        // 工具栏只保留收起时的宽度。展开覆盖左侧留白，头像与窗口按钮不被挤走。
        Some(
            div()
                .relative()
                .flex_shrink_0()
                .w(px(item + 2.0 * SOURCE_STACK_STEP))
                .h(px(SOURCE_GROUP_HEIGHT))
                .child(picker.children(cards))
                .into_any_element(),
        )
    }

    fn toolbar(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let window_inset = window_controls_inset(window);
        let available = width - window_inset;
        let (nav_width, source_width, arrow_width) = if available < 630.0 {
            // 窄窗保留平台展开所需空间，搜索和其他一级导航仍可点击。
            (60.0, 62.0, 24.0)
        } else if available < 860.0 {
            (72.0, 68.0, 30.0)
        } else {
            (84.0, 80.0, 30.0)
        };
        let can_back =
            !self.navigation_back.is_empty() || (self.page == Page::Explore && !self.home);
        // 任一平台已登录即点亮状态点；各平台的明细在菜单里。
        let signed_in = self.any_signed_in();
        h_flex()
            .id("toolbar")
            .h(px(TOOLBAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .pl(px(TOOLBAR_INSET))
            .pr(px(TOOLBAR_INSET + window_inset))
            .gap(px(TOOLBAR_GAP))
            .child(
                h_flex()
                    .child(
                        ui::icon_button("back", "icons/chevron-left.svg", 18.0, 30.0, false, cx)
                            .w(px(arrow_width))
                            .disabled(!can_back)
                            .accessibility_label("后退")
                            .tooltip("后退")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go_history(false, window, cx)
                            })),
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
                        .w(px(arrow_width))
                        .disabled(self.navigation_forward.is_empty())
                        .accessibility_label("前进")
                        .tooltip("前进")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.go_history(true, window, cx)),
                        ),
                    ),
            )
            .child(self.nav_bar(nav_width, cx))
            .child(
                div()
                    .id("window-drag-area")
                    .test_support()
                    .flex_1()
                    .h_full()
                    .when(window_inset > 0.0, |region| {
                        region.window_control_area(WindowControlArea::Drag)
                    })
                    .when(cfg!(target_os = "macos"), |region| {
                        region.on_mouse_down(MouseButton::Left, |event, window, _| {
                            if window.is_fullscreen() {
                                return;
                            }
                            match event.click_count {
                                1 => window.start_window_move(),
                                2 => window.titlebar_double_click(),
                                _ => {}
                            }
                        })
                    }),
            )
            // 最近播放与本地音乐留出收起后的平台控件宽度。
            .child(
                self.source_picker(source_width, window, cx)
                    .unwrap_or_else(|| {
                        div()
                            .w(px(source_width + 2.0 * SOURCE_STACK_STEP))
                            .flex_shrink_0()
                            .into_any_element()
                    }),
            )
            .child(
                ui::icon_button(
                    "account",
                    "icons/circle-user.svg",
                    18.0,
                    TOOLBAR_ACTION_WIDTH,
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
                .accessibility_label(if signed_in {
                    "账号，已登录"
                } else {
                    "账号，未登录"
                })
                .tooltip("账号")
                .toggled(self.account_open)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_account(window, cx))),
            )
            .child(
                ui::icon_button(
                    "open-settings",
                    "icons/settings.svg",
                    18.0,
                    TOOLBAR_ACTION_WIDTH,
                    false,
                    cx,
                )
                .accessibility_label("设置")
                .tooltip(shortcuts::hint("设置", ","))
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
            .into_any_element()
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cookie_open || self.qr_open() || window.has_active_dialog(cx) {
            return;
        }
        self.close_menus();
        cx.notify();
        window.open_dialog(cx, |dialog, _, cx| {
            let selected = InterfaceStyle::current(cx);
            let p = ui::palette(cx);
            let title = h_flex()
                .gap(px(12.0))
                .items_center()
                .child(crate::popup::symbol("icons/settings.svg", &p))
                .child(crate::popup::title("设置", &p));
            crate::popup::dialog(dialog, 356.0, &p).title(title).child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .child(
                        div()
                            .mb(px(4.0))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("界面风格"),
                    )
                    .children(InterfaceStyle::ALL.into_iter().map(|style| {
                        let (label, icon) = match style {
                            InterfaceStyle::Classic => ("经典", "icons/layers.svg"),
                            InterfaceStyle::LiquidGlass => ("流体玻璃", "icons/droplet.svg"),
                            InterfaceStyle::FrostedGlass => ("毛玻璃", "icons/cloud.svg"),
                            InterfaceStyle::Minimal => ("极简", "icons/square.svg"),
                        };
                        let active = selected == style;
                        Control::new(style.key(), cx)
                            .w_full()
                            .h(px(42.0))
                            .rounded(px(9.0))
                            .px(px(12.0))
                            .bg(if active { p.selection } else { p.fill })
                            .toggled(active)
                            .accessibility_label(label)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(ui::glyph(icon, 17.0).text_color(p.secondary))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(label),
                                    )
                                    .when(active, |row| {
                                        row.child(Icon::new(IconName::Check).size(px(16.0)))
                                    }),
                            )
                            .on_click(move |_, window, cx| style.select(window, cx))
                    })),
            )
        });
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

    /// 封面卡：歌单、专辑、榜单共用。正方形封面在上，两行标题与一行说明在下；悬停蒙层只盖
    /// 在封面上，按下加深，不缩放，网格不因悬停重排。封面固定取中档缩图：一屏几十张时
    /// 大档会顶满封面缓存。
    pub(crate) fn cover_card(
        &self,
        key: (&'static str, usize),
        cover: Option<&str>,
        title: SharedString,
        subtitle: String,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Button {
        let p = ui::palette(cx);
        let hovered = self.home_hover == Some(key);
        let shadow = p.shadow;
        bare_card(key, cx)
            .flex_shrink_0()
            .w(px(width))
            .h(px(card_height(width)))
            .rounded(px(RADIUS_MD))
            .on_hover(self.hover_listener(key, cx))
            .child(
                v_flex()
                    .size_full()
                    .items_start()
                    .child(
                        div()
                            .relative()
                            .size(px(width))
                            .flex_shrink_0()
                            .rounded(px(RADIUS_MD))
                            // 悬停时封面投下阴影，像被托起；不改尺寸，网格不重排。
                            .hover_motion(
                                ElementId::NamedInteger(
                                    format!("{}-lift", key.0).into(),
                                    key.1 as u64,
                                ),
                                hovered,
                                move |cover, amount| {
                                    cover.shadow(vec![
                                        BoxShadow::new(px(0.0), px(10.0 * amount), shadow)
                                            .blur_radius(px(24.0 * amount))
                                            .spread_radius(px(-8.0)),
                                    ])
                                },
                            )
                            .child(self.cover_fill(
                                cover,
                                ArtworkSize::Medium,
                                0x8e8e93,
                                width * 0.3,
                                RADIUS_MD,
                                cx,
                            ))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(RADIUS_MD))
                                    .border_1()
                                    .border_color(p.separator),
                            )
                            .child(self.veil(key, RADIUS_MD, p.hover, p.pressed)),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .w_full()
                            .h(px(34.0))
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
                            .mt(px(2.0))
                            .w_full()
                            .h(px(16.0))
                            .text_left()
                            .text_size(px(12.0))
                            .line_height(px(16.0))
                            .text_color(p.secondary)
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .accessibility_label(format!("打开{title}"))
    }

    /// 把首页已读回的曲目作为新队列播放；喜欢标记以本机曲库为准。
    fn play_home_tracks(
        &mut self,
        mut tracks: Vec<Track>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= tracks.len() {
            return;
        }
        library::sync_liked(&self.tracks, &mut tracks);
        let result = self
            .playback
            .update(cx, |core, cx| core.play_list(tracks, index, cx));
        self.acknowledge(result, window, cx);
    }

    /// 区块内的“重试”：只重新读取这个区块，批次读取期间不可用。
    fn home_retry(&self, part: HomePart, slot: usize, cx: &mut Context<Self>) -> Control {
        ui::push_button(("home-retry", slot), "重试", false, cx)
            .h(px(26.0))
            .disabled(self.home_cancel.is_some())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.retry_home(part, window, cx);
            }))
    }

    /// 区块没有内容时的呈现：失败在预留高度内居中给出原因与重试，空则一行说明。
    fn home_fallback(
        &self,
        part: HomePart,
        slot: usize,
        error: Option<&String>,
        empty: &'static str,
        reserved: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let Some(error) = error else {
            return section_status(empty, None, &p).into_any_element();
        };
        v_flex()
            .w_full()
            .h(px(reserved))
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(
                div()
                    .max_w(px(420.0))
                    .text_size(px(12.0))
                    .text_center()
                    .text_color(p.secondary)
                    .child(error.clone()),
            )
            .child(self.home_retry(part, slot, cx))
            .into_any_element()
    }

    /// 首页分区：标题与“查看全部”、已有内容时的失败提示条、预留高度的正文。
    /// 预留高度保证后到的内容不会把下方分区推走。
    #[allow(clippy::too_many_arguments)]
    fn home_section(
        &self,
        title: &'static str,
        all: Control,
        part: HomePart,
        slot: usize,
        banner: Option<&String>,
        reserved: f32,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        v_flex()
            .w_full()
            .gap(px(SECTION_HEAD_GAP))
            .child(section_header(title, Some(all), &p))
            .children(
                banner
                    .map(|error| notice(error.clone(), &p).child(self.home_retry(part, slot, cx))),
            )
            .child(div().min_h(px(reserved)).child(body))
            .into_any_element()
    }

    /// 每日推荐、私人雷达：左侧封面错落叠放，中间标题与数量，右侧直接播放已读回的曲目。
    /// 卡片主体进入详情；播放钮单独命中，不冒泡到卡片。
    fn today_card(
        &self,
        index: usize,
        width: f32,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let (id, hint, icon) = if index == 0 {
            ("daily", "每天 6:00 更新", "icons/calendar-days.svg")
        } else if source == OnlineSource::Qq {
            ("radar", "发现推荐歌曲", "icons/radio.svg")
        } else {
            ("radar", "根据你的口味", "icons/radio.svg")
        };
        let title = self
            .providers
            .discovery_surfaces(source)
            .iter()
            .find(|surface| surface.id == id)
            .expect("只绘制已注册的推荐入口")
            .title;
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
        let total = if index == 1 {
            self.home_feed
                .radar
                .shown
                .as_ref()
                .and_then(|page| page.total)
        } else {
            (!tracks.is_empty()).then_some(tracks.len())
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
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (day, _) = ui::local_day_hour(now);
        // 窄内容时日期徽标并入说明行，标题不被截断。
        let detail = match total {
            Some(count) if narrow && index == 0 => format!("{day} 日 · {count} 首"),
            Some(count) if narrow => format!("{count} 首"),
            Some(count) => format!("{count} 首 · {hint}"),
            None if error.is_some() => "加载失败，点击重试".into(),
            None if unrequested && self.home_cancel.is_some() => "正在加载…".into(),
            None if !unrequested && source == OnlineSource::Qq => "暂时没有推荐歌曲".into(),
            None => hint.into(),
        };
        let key = ("discovery", index);
        let retry = source == OnlineSource::Qq && tracks.is_empty() && error.is_some();
        let hovered = self.home_hover == Some(key);
        // 两张精选卡各有一组固定色，斜向渐变铺在填充底上；与封面、强调色无关。
        let (warm, cool): (Hsla, Hsla) = if index == 0 {
            (rgb(0xff8a4c).into(), rgb(0xff375f).into())
        } else {
            (rgb(0x6e7cff).into(), rgb(0x34c3b2).into())
        };
        let wash = if p.dark { 0.34 } else { 0.22 };
        let spread = if cx.reduce_motion() {
            0.0
        } else {
            motion::FEATURED_FAN_SPREAD
        };
        let slots = if narrow { 2 } else { 3 };
        // 重点推荐保留小幅封面展开，预留空间保证文字、命中区与卡片布局不变。
        let mut mosaic = div()
            .relative()
            .w(px(56.0 + 28.0 * (slots - 1) as f32))
            .h(px(56.0))
            .flex_shrink_0();
        for slot in (0..slots).rev() {
            let track = tracks.get(slot);
            mosaic = mosaic.child(
                div()
                    .absolute()
                    .top_0()
                    .size(px(56.0))
                    .rounded(px(RADIUS_SM))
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
                        52.0,
                        RADIUS_XS,
                        cx,
                    ))
                    .hover_motion(
                        ElementId::NamedInteger("discovery-fan".into(), (index * 3 + slot) as u64),
                        hovered,
                        move |cover, amount| cover.left(px(slot as f32 * (24.0 + spread * amount))),
                    ),
            );
        }
        let play = Control::new(("home-play", index), cx)
            .surface(
                ui::on_filled(p.on_accent, 0.12),
                ui::on_filled(p.on_accent, 0.24),
            )
            .foreground(p.on_accent)
            .bg(p.accent)
            .p_0()
            .size(px(36.0))
            .rounded(px(18.0))
            .child(ui::glyph("glyphs/play.svg", 14.0))
            .accessibility_label(format!("播放{title}"))
            .tooltip(format!("播放{title}"))
            .disabled(tracks.is_empty())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if !this.home_matches(source, epoch) {
                    return;
                }
                let tracks = if index == 0 {
                    this.home_feed
                        .daily
                        .shown
                        .as_ref()
                        .map(|daily| daily.tracks.clone())
                } else {
                    this.home_feed
                        .radar
                        .shown
                        .as_ref()
                        .map(|page| page.tracks.clone())
                };
                this.play_home_tracks(tracks.unwrap_or_default(), 0, window, cx);
            }));
        bare_card(key, cx)
            .relative()
            .flex_shrink_0()
            .w(px(width))
            .h(px(FEATURED_HEIGHT))
            .rounded(px(RADIUS_LG))
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(p.fill)
                    .hover(p.fill)
                    .active(p.fill),
            )
            .on_hover(self.hover_listener(key, cx))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(RADIUS_LG))
                    .bg(linear_gradient(
                        115.0,
                        linear_color_stop(warm.opacity(wash), 0.0),
                        linear_color_stop(cool.opacity(wash * 0.25), 1.0),
                    )),
            )
            .child(self.veil(key, RADIUS_LG, p.hover, p.pressed))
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
                            .gap(px(4.0))
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .child(ui::glyph(icon, 14.0).text_color(if p.dark {
                                        warm
                                    } else {
                                        p.accent
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(title),
                                    )
                                    .when(index == 0 && !narrow, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.0))
                                                .rounded(px(RADIUS_XS))
                                                .bg(p.accent.opacity(0.16))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.accent)
                                                .child(format!("{day} 日")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_left()
                                    .text_size(px(12.0))
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(detail),
                            ),
                    )
                    // 播放钮所在的格子吞掉点击：禁用时点到它也不会进入详情。
                    .child(
                        div()
                            .id(("home-play-slot", index))
                            .flex_shrink_0()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(play),
                    ),
            )
            .accessibility_label(title)
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.home_matches(source, epoch) {
                    if retry {
                        this.retry_home(HomePart::Radar, window, cx);
                    } else {
                        this.load_discovery(source, id, window, cx);
                    }
                }
            }))
            .into_any_element()
    }

    /// 新歌行：静止时只有封面、歌名、艺人与时长；悬停时封面上出现播放三角并露出“下一首播放”。
    /// 正在播放的那首用强调色、字重与封面上的状态图标三种线索表达。
    fn new_song_row(
        &self,
        index: usize,
        track: &Track,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let key = ("home-new-song", index);
        let hovered = self.home_hover == Some(key);
        let active = self
            .current_track()
            .is_some_and(|playing| playing.same_song(track));
        let mark = if !active {
            "glyphs/play.svg"
        } else if self.playback_state.snapshot.playing {
            "icons/volume-2.svg"
        } else {
            "glyphs/pause.svg"
        };
        bare_card(key, cx)
            .relative()
            .w(px(width))
            .h(px(SONG_ROW_HEIGHT))
            .rounded(px(RADIUS_SM))
            .on_hover(self.hover_listener(key, cx))
            .child(self.veil(key, RADIUS_SM, p.hover, p.pressed))
            .child(
                h_flex()
                    .size_full()
                    .px(px(8.0))
                    .gap(px(12.0))
                    .child(
                        div()
                            .relative()
                            .size(px(40.0))
                            .flex_shrink_0()
                            .child(self.cover(
                                track.cover_url.as_deref(),
                                track.color,
                                40.0,
                                RADIUS_XS,
                                cx,
                            ))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(RADIUS_XS))
                                    .bg(Hsla::from(rgb(0x000000)).opacity(0.45))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        ui::glyph(mark, 14.0).text_color(Hsla::from(rgb(0xffffff))),
                                    )
                                    .hover_motion(
                                        ("home-new-song-mark", index),
                                        hovered || active,
                                        |mark, amount| mark.opacity(amount),
                                    ),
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
                                    .text_left()
                                    .text_size(px(13.0))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if active { p.accent } else { p.text })
                                    .truncate()
                                    .child(track.title.clone()),
                            )
                            .child(self.artist_line(
                                ("new-song-artists", index),
                                track,
                                (&track.artist).into(),
                                false,
                                false,
                                cx,
                            )),
                    )
                    .child(
                        ui::icon_button(
                            ("home-new-song-next", index),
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
                            if this.home_matches(source, epoch)
                                && let Some(track) = this
                                    .home_feed
                                    .new_songs
                                    .shown
                                    .as_ref()
                                    .and_then(|page| page.tracks.get(index))
                                    .cloned()
                            {
                                let result = this
                                    .playback
                                    .update(cx, |core, cx| core.enqueue(vec![track], true, cx));
                                this.acknowledge(result, window, cx);
                            }
                        }))
                        .hover_motion(
                            ("home-new-song-reveal", index),
                            hovered,
                            |button, hover| button.opacity(hover),
                        ),
                    )
                    .children(track.duration.map(|duration| {
                        div()
                            .w(px(44.0))
                            .flex_shrink_0()
                            .text_size(px(12.0))
                            .text_color(p.secondary)
                            .text_right()
                            .child(format_time(duration))
                    })),
            )
            .accessibility_label(format!("播放{}，{}", track.title, track.artist))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.home_matches(source, epoch)
                    && let Some(page) = &this.home_feed.new_songs.shown
                {
                    // 以本次新歌列表续播。
                    this.play_home_tracks(page.tracks.clone(), index, window, cx);
                }
            }))
            .into_any_element()
    }

    /// 公共发现内容：排行榜用一行封面卡浏览，新歌用紧凑曲目行直接播放。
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
        let (part, slot) = if charts {
            (HomePart::Charts, 1)
        } else {
            (HomePart::NewSongs, 2)
        };
        let (empty, error, unrequested) = if charts {
            (
                self.home_feed
                    .charts
                    .shown
                    .as_ref()
                    .is_none_or(Vec::is_empty),
                self.home_feed.charts.error.as_ref(),
                self.home_feed.charts.unrequested(),
            )
        } else {
            (
                self.home_feed
                    .new_songs
                    .shown
                    .as_ref()
                    .is_none_or(|page| page.tracks.is_empty()),
                self.home_feed.new_songs.error.as_ref(),
                self.home_feed.new_songs.unrequested(),
            )
        };
        let all = see_all(("home-public-all", slot - 1), cx)
            .disabled(empty)
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.home_matches(source, epoch) {
                    this.load_discovery(source, id, window, cx);
                }
            }));
        let reading = unrequested && self.home_cancel.is_some();
        let (columns, card_width) = card_columns(inner);
        let song_columns = if inner >= 600.0 { 2 } else { 1 };
        let song_width = (inner - GRID_GAP * (song_columns - 1) as f32) / song_columns as f32;
        let song_rows = 6 / song_columns;
        let reserved = if charts {
            card_height(card_width)
        } else {
            SONG_ROW_HEIGHT * song_rows as f32 + SONG_ROW_GAP * (song_rows - 1) as f32
        };
        let songs = |rows: Vec<AnyElement>| {
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_x(px(GRID_GAP))
                .gap_y(px(SONG_ROW_GAP))
                .children(rows)
                .into_any_element()
        };
        let body = if empty && reading && charts {
            h_flex()
                .w_full()
                .gap(px(GRID_GAP))
                .items_start()
                .children(
                    (0..columns)
                        .map(|index| card_skeleton(("home-chart-skeleton", index), card_width, &p)),
                )
                .into_any_element()
        } else if empty && reading {
            songs(
                (0..6)
                    .map(|index| song_skeleton(index, song_width, &p))
                    .collect(),
            )
        } else if empty {
            self.home_fallback(part, slot, error, "平台暂时没有返回内容", reserved, cx)
        } else if charts {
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
                let playlist = item.clone();
                cards.push(
                    self.cover_card(
                        ("home-chart", index),
                        item.cover_url.as_deref(),
                        item.title.clone().into(),
                        item.count
                            .filter(|count| *count > 0)
                            .map_or_else(String::new, |count| format!("{count} 首")),
                        card_width,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.home_matches(source, epoch) {
                            this.open_discovery_playlist(playlist.clone(), window, cx);
                        }
                    })),
                );
            }
            h_flex()
                .w_full()
                .gap(px(GRID_GAP))
                .items_start()
                .children(cards)
                .into_any_element()
        } else {
            let mut rows = Vec::new();
            if let Some(page) = &self.home_feed.new_songs.shown {
                for (index, track) in page.tracks.iter().take(6).enumerate() {
                    rows.push(self.new_song_row(index, track, song_width, cx));
                }
            }
            songs(rows)
        };
        self.home_section(
            title,
            all,
            part,
            slot,
            error.filter(|_| !empty),
            reserved,
            body,
            cx,
        )
    }

    fn home_view(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let source = self.selected_source().unwrap_or(OnlineSource::Netease);
        let epoch = self.providers.epoch(source);
        let signed_in = self.providers.has_cookie(source);
        let surfaces = self.providers.discovery_surfaces(source);
        let available = |id: &str| {
            surfaces
                .iter()
                .any(|surface| surface.id == id && (!surface.requires_login || signed_in))
        };
        let discovery = !surfaces.is_empty();
        let gutter = content_gutter(width);
        let inner = (width - gutter * 2.0).min(CONTENT_MAX);
        let (columns, tile_width) = card_columns(inner);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let (_, hour) = ui::local_day_hour(now);
        let loading = self.home_cancel.is_some();
        let feed = &self.home_feed;
        // 页头只放问候与日期；加载、失败由各分区自己表达。
        let subtitle = format!("{} · {}", ui::greeting(hour), ui::local_date_label(now));
        let mut sections = Vec::new();
        if !signed_in {
            sections.push(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .p(px(16.0))
                    .rounded(px(RADIUS_LG))
                    .bg(p.fill)
                    .child(
                        div()
                            .size(px(36.0))
                            .flex_shrink_0()
                            .p(px(8.0))
                            .rounded(px(RADIUS_SM))
                            .bg(Hsla::from(rgb(source_color(source))).opacity(0.16))
                            .child(img(source_logo(source)).size_full()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(if source == OnlineSource::Netease {
                                "登录后查看每日推荐和私人雷达"
                            } else {
                                "登录后查看你的歌单"
                            }),
                    )
                    .child(
                        ui::push_button("home-login", format!("登录{}", source.label()), true, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_qr(crate::QrTarget::for_source(source), window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        let featured: Vec<_> = ["daily", "radar"]
            .into_iter()
            .enumerate()
            .filter(|(_, id)| available(id))
            .collect();
        if !featured.is_empty() {
            let card_width =
                (inner - GRID_GAP * (featured.len() - 1) as f32) / featured.len() as f32;
            let cards = h_flex()
                .w_full()
                .gap(px(GRID_GAP))
                .children(featured.into_iter().map(|(index, _)| {
                    self.today_card(index, card_width, card_width < (720.0 - GRID_GAP) / 2.0, cx)
                }));
            if source == OnlineSource::Qq
                && let Some(error) = &feed.radar.error
                && feed
                    .radar
                    .shown
                    .as_ref()
                    .is_some_and(|page| !page.tracks.is_empty())
            {
                sections.push(
                    v_flex()
                        .w_full()
                        .gap(px(SECTION_HEAD_GAP))
                        .child(notice(error.clone(), &p).child(self.home_retry(
                            HomePart::Radar,
                            3,
                            cx,
                        )))
                        .child(cards)
                        .into_any_element(),
                );
            } else {
                sections.push(cards.into_any_element());
            }
        }
        if available("playlists") {
            let recommendations = feed.recommendations.shown.as_deref().unwrap_or_default();
            let empty = recommendations.is_empty();
            let all = see_all("home-all-recommend", cx)
                .disabled(empty)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.home_matches(source, epoch) {
                        this.load_discovery(source, "playlists", window, cx);
                    }
                }));
            // 预留两行高度，推荐返回时不推移下方公共分区。
            let reserved = card_height(tile_width) * 2.0 + GRID_GAP;
            let grid = |cards: Vec<AnyElement>| {
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(GRID_GAP))
                    .children(cards)
                    .into_any_element()
            };
            let body = if empty && loading && feed.recommendations.unrequested() {
                grid(
                    (0..columns * 2)
                        .map(|index| card_skeleton(("recommend-skeleton", index), tile_width, &p))
                        .collect(),
                )
            } else if empty {
                self.home_fallback(
                    HomePart::Recommendations,
                    0,
                    feed.recommendations.error.as_ref(),
                    "暂时没有推荐歌单",
                    reserved,
                    cx,
                )
            } else {
                let mut tiles = Vec::new();
                // 推荐只预览两行，完整列表从“查看全部”进入。
                for (index, item) in recommendations.iter().take(columns * 2).enumerate() {
                    let playlist = item.clone();
                    // 部分推荐歌单（如雷达类）接口返回 0 首，不展示这个误导性的数字。
                    let subtitle = match (
                        item.count.filter(|count| *count > 0),
                        item.creator.is_empty(),
                    ) {
                        (Some(count), true) => format!("{count} 首"),
                        (Some(count), false) => format!("{} · {count} 首", item.creator),
                        (None, true) => String::new(),
                        (None, false) => item.creator.clone(),
                    };
                    tiles.push(
                        self.cover_card(
                            ("recommend", index),
                            item.cover_url.as_deref(),
                            item.title.clone().into(),
                            subtitle,
                            tile_width,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.home_matches(source, epoch) {
                                this.open_discovery_playlist(playlist.clone(), window, cx);
                            }
                        }))
                        .into_any_element(),
                    );
                }
                grid(tiles)
            };
            sections.push(self.home_section(
                "推荐歌单",
                all,
                HomePart::Recommendations,
                0,
                feed.recommendations.error.as_ref().filter(|_| !empty),
                reserved,
                body,
                cx,
            ));
        }
        for (id, title) in [("charts", "排行榜"), ("new_songs", "新歌速递")] {
            if available(id) {
                sections.push(self.public_discovery_section(id, title, inner, cx));
            }
        }
        let actions = (signed_in || discovery).then(|| {
            h_flex()
                .flex_shrink_0()
                .gap(px(8.0))
                // 刷新读回的内容先留在后台，由用户决定何时替换眼前的卡片。
                .when(feed.has_updates() && !loading, |actions| {
                    actions.child(
                        ui::push_button("home-apply-updates", "有新内容 · 显示", false, cx)
                            .h(px(26.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.home_feed.enter();
                                this.home_feed.scroll.set_offset(point(px(0.0), px(0.0)));
                                cx.notify();
                            })),
                    )
                })
                .child(
                    ui::icon_button(
                        "home-refresh",
                        if loading {
                            "icons/loader.svg"
                        } else {
                            "icons/refresh-cw.svg"
                        },
                        15.0,
                        30.0,
                        false,
                        cx,
                    )
                    .accessibility_label(if loading { "正在刷新" } else { "刷新" })
                    .tooltip(if loading { "正在刷新" } else { "刷新" })
                    .disabled(loading)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.refresh_home(window, cx);
                    })),
                )
        });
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
                    .pt(px(PAGE_TOP))
                    .pb(px(PAGE_BOTTOM))
                    .gap(px(SECTION_GAP))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_start()
                            .child(page_title("为你推荐", Some(subtitle), &p))
                            .child(h_flex().items_center().gap(px(8.0)).children(actions)),
                    )
                    .children(sections.into_iter().enumerate().map(|(index, section)| {
                        v_flex().w_full().flex_shrink_0().child(section).stagger_in(
                            ElementId::NamedInteger(
                                format!("home-section-{source:?}").into(),
                                index as u64,
                            ),
                            index,
                        )
                    }))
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
                        this.library_add_open = false;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .when_some(menu, |control, progress| {
                control.child(view_components::anchored_menu(
                    view_components::menu_panel("library-sort-menu", &p)
                        .min_w(px(140.0))
                        .children(
                            [TrackSort::Added, TrackSort::Title, TrackSort::Artist]
                                .into_iter()
                                .enumerate()
                                .map(|(index, sort)| {
                                    let selected = self.track_sort == sort;
                                    view_components::menu_item(
                                        ("library-sort-option", index),
                                        sort.label(),
                                        cx,
                                    )
                                    .leading(div().w(px(14.0)).when(selected, |mark| {
                                        mark.child(Icon::new(IconName::Check).size(px(13.0)))
                                    }))
                                    .toggled(selected)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if this.track_sort != sort {
                                                this.track_sort = sort;
                                                this.rebuild_track_list();
                                            }
                                            this.library_sort_open = false;
                                            cx.notify();
                                        },
                                    ))
                                }),
                        ),
                    30.0,
                    progress,
                ))
            })
            .into_any_element()
    }

    /// 本地音乐的“添加”：菜单内选择文件夹或文件；导入期间换成“停止导入”。
    fn library_add(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        if self.importing {
            return ui::push_button("cancel-import", "停止导入", false, cx)
                .tooltip("正在选择或扫描音乐；已有曲库仍可播放")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(cancel) = &this.import_cancel {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    this.message = Some("正在停止导入；文件选择器如仍打开，请关闭它".into());
                    cx.notify();
                }))
                .into_any_element();
        }
        let menu = if self.lyrics_open {
            None
        } else {
            motion::menu_presence("library-add-menu", self.library_add_open, window, cx)
        };
        div()
            .id("library-add-control")
            .relative()
            .child(
                ui::push_button("library-add", "添加", false, cx)
                    .icon(Icon::new(IconName::Plus).size(px(13.0)))
                    .accessibility_label("添加本地音乐")
                    .tooltip("添加本地音乐")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library_add_open = !this.library_add_open;
                        this.library_sort_open = false;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .when_some(menu, |control, progress| {
                control.child(view_components::anchored_menu(
                    view_components::menu_panel("library-add-menu", &p)
                        .min_w(px(140.0))
                        .children(
                            [(true, "添加文件夹…"), (false, "添加文件…")]
                                .into_iter()
                                .enumerate()
                                .map(|(index, (folders, label))| {
                                    view_components::menu_item(
                                        ("library-add-option", index),
                                        label,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.library_add_open = false;
                                            this.import_kind(folders, window, cx);
                                        },
                                    ))
                                }),
                        ),
                    30.0,
                    progress,
                ))
            })
            .into_any_element()
    }

    fn collection_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::segment_strip::{SegmentItem, segmented_choice};

        segmented_choice(
            "collection-tab-indicator",
            Some(usize::from(self.library_albums)),
            52.0,
            [
                SegmentItem::text("collection-playlists", "歌单"),
                SegmentItem::text("collection-albums", "专辑"),
            ],
            cx.listener(|this, index: &usize, _, cx| {
                let albums = *index == 1;
                if this.library_albums != albums {
                    this.library_albums = albums;
                    this.playlists_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    this.ensure_library_shelf(cx);
                    cx.notify();
                }
            }),
            cx,
        )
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
            filter: ShelfFilter::default(),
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
                    Ok(albums) => {
                        shelf.albums = albums;
                        shelf.filter = ShelfFilter::default();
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

    pub(crate) fn open_library_album(
        &mut self,
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_history();
        self.show_detail(
            Detail::Album {
                source,
                id,
                preview,
            },
            window,
            cx,
        );
    }

    pub(super) fn artist_line(
        &self,
        id: impl Into<ElementId>,
        track: &Track,
        fallback: SharedString,
        show_source: bool,
        in_deck: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let text = |label: SharedString| div().min_w_0().truncate().child(label);
        let Some(source) = track
            .online_source()
            .filter(|_| track.artists.iter().any(|artist| artist.id.is_some()))
        else {
            return text(fallback)
                .text_size(px(12.0))
                .line_height(relative(1.25))
                .text_color(p.secondary)
                .into_any_element();
        };
        let group = Arc::new(id.into());
        let mut line = h_flex()
            .min_w_0()
            .max_w_full()
            .overflow_hidden()
            .text_size(px(12.0))
            .line_height(relative(1.25))
            .text_color(p.secondary);
        for (index, artist) in track.artists.iter().enumerate() {
            if index > 0 {
                line = line.child(div().flex_shrink_0().px(px(3.0)).child("/"));
            }
            let name: SharedString = (&artist.name).into();
            let Some(id) = artist.id.clone() else {
                line = line.child(text(name));
                continue;
            };
            let preview = CollectionPreview {
                kind: "歌手",
                title: artist.name.clone(),
                creator: "热门歌曲".into(),
                cover_url: None,
                count: None,
            };
            line = line.child(
                Control::new(
                    ElementId::NamedChild(group.clone(), index.to_string().into()),
                    cx,
                )
                .min_w_0()
                .h(px(if in_deck { 20.0 } else { 16.0 }))
                .line_height(relative(1.25))
                .rounded(px(3.0))
                .cursor_pointer()
                .when(in_deck, |link| link.px(px(2.0)))
                .surface(transparent_black(), transparent_black())
                .foreground(motion::lerp_color(p.text, p.secondary, 0.45))
                .hover_foreground(p.text)
                .child(
                    text(name)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .id("artist-name")
                        .cursor_pointer()
                        .active(|name| name.opacity(0.78)),
                )
                .accessibility_label(format!("打开{}的歌手页", artist.name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_artist(source, id.clone(), preview.clone(), window, cx);
                })),
            );
        }
        if show_source {
            line = line.child(text(format!(" · {}", track.source_label()).into()).flex_shrink_0());
        }
        line.into_any_element()
    }

    /// 歌手详情：以歌单详情的形状展示热门歌曲，另有可分页的专辑分区。
    pub(crate) fn open_artist(
        &mut self,
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menus();
        self.close_lyrics(cx);
        window.focus(&self.focus, cx);
        let same_artist = matches!(
            &self.detail,
            Some(Detail::Artist { source: current_source, id: current_id, .. })
                if *current_source == source && *current_id == id
        );
        if same_artist && (self.playlist_loading || self.playlist.is_some()) {
            cx.notify();
            return;
        }
        if !same_artist {
            self.push_history();
        }
        let detail = Detail::Artist {
            source,
            id,
            preview,
            albums: false,
        };
        self.show_detail(detail, window, cx);
    }

    /// 打开平台歌单并逐页读取整单，保留调用页供返回。
    pub(crate) fn open_playlist_detail(
        &mut self,
        source: OnlineSource,
        id: String,
        preview: CollectionPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_history();
        self.show_detail(
            Detail::Playlist {
                source,
                id,
                preview,
                page: Page::Library,
            },
            window,
            cx,
        );
    }

    /// 打开（或从历史重新打开）一个平台详情；不写返回历史。
    fn show_detail(&mut self, detail: Detail, window: &mut Window, cx: &mut Context<Self>) {
        match detail.clone() {
            Detail::QishuiPlaylist { item, epoch } => {
                self.library_qishui = true;
                self.show_qishui_playlist(item, epoch, window, cx);
                return;
            }
            Detail::Playlist {
                source,
                id,
                preview,
                page,
            } => {
                self.select_filter(source_filter(source), cx);
                self.page = page;
                self.playlist_input
                    .update(cx, |input, cx| input.set_value(id, window, cx));
                self.open_playlist_with(preview, window, cx);
            }
            Detail::Discovery { source, id } => {
                self.load_discovery(source, id, window, cx);
                return;
            }
            Detail::Album {
                source,
                id,
                preview,
            } => {
                self.open_remote_collection(
                    source,
                    preview,
                    window,
                    cx,
                    move |providers, epoch| providers.open_album(source, &id, epoch),
                );
            }
            Detail::Artist {
                source,
                id,
                preview,
                albums,
            } => {
                let artist_id = id.clone();
                self.open_remote_collection(
                    source,
                    preview,
                    window,
                    cx,
                    move |providers, epoch| providers.open_artist(source, &artist_id, epoch),
                );
                let epoch = self.providers.epoch(source);
                self.artist = Some(crate::search_page::ArtistAlbums::new(
                    source, id, epoch, albums,
                ));
                if albums {
                    self.load_artist_albums(cx);
                }
            }
        }
        self.detail = Some(detail);
    }

    /// 打开一次性读取完整的平台合集（专辑、歌手热门歌曲）；结果绑定发起时的分类与账号。
    fn open_remote_collection(
        &mut self,
        source: OnlineSource,
        preview: CollectionPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
        load: impl FnOnce(&providers::Providers, u64) -> Result<providers::PlaylistPage, String>
        + Send
        + 'static,
    ) {
        self.select_filter(source_filter(source), cx);
        self.page = Page::Library;
        self.home = false;
        self.playlist_loading = true;
        self.collection_preview = Some(preview);
        let sequence = self.search_sequence;
        let epoch = self.providers.epoch(source);
        let providers = self.providers.clone();
        let task = io_pool::run(move || load(&providers, epoch));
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
        let (columns, tile_width) = card_columns(inner);
        if !signed_in {
            return empty_state(
                "icons/circle-user.svg",
                format!("登录{}后查看收藏的专辑", source.label()),
                "",
                Some(
                    ui::push_button("library-login", "去登录", true, cx).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.push_history();
                            this.select_filter(source_filter(source), cx);
                            this.start_qr(crate::QrTarget::for_source(source), window, cx);
                        },
                    )),
                ),
                &p,
            )
            .into_any_element();
        }
        let matched = shelf.map(|shelf| {
            shelf.filter.matches(
                &shelf.albums,
                self.library_needle(cx),
                true,
                |_| true,
                |album, needle| name_matches(needle, [&album.title, &album.artist]),
            )
        });
        let Some(matched) = matched.filter(|matched| matched.total > 0) else {
            if shelf.is_some_and(|shelf| shelf.loading) {
                return view_components::cover_grid_skeleton(
                    "album-skeleton",
                    2,
                    (columns, tile_width),
                    &p,
                );
            }
            return match shelf.and_then(|shelf| shelf.error.clone()) {
                Some(error) => empty_state(
                    "icons/triangle-alert.svg",
                    "暂时无法加载收藏的专辑",
                    error,
                    Some(
                        ui::push_button("library-retry", "重试", false, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                    ),
                    &p,
                ),
                None => empty_state(
                    "icons/music.svg",
                    "还没有收藏的专辑",
                    format!("在{}收藏的专辑会显示在这里。", source.label()),
                    None,
                    &p,
                ),
            }
            .into_any_element();
        };
        let matched = matched.indices;
        let body = if matched.is_empty() {
            self.library_no_match("专辑", cx)
        } else {
            view_components::cover_grid(
                "library-album-grid",
                matched.len(),
                (columns, tile_width),
                &self.playlists_scroll,
                move |this, indices, cx| {
                    let mut cards = Vec::new();
                    if let Some(shelf) = this.album_shelf.as_ref().filter(|shelf| {
                        shelf.source == this.library_source
                            && shelf.epoch == this.providers.epoch(this.library_source)
                    }) {
                        for index in indices.filter_map(|slot| matched.get(slot).copied()) {
                            let Some(album) = shelf.albums.get(index) else {
                                continue;
                            };
                            let source = shelf.source;
                            let id = album.id.clone();
                            let (title, artist, cover, count) = (
                                album.title.clone(),
                                album.artist.clone(),
                                album.cover_url.clone(),
                                album.count,
                            );
                            cards.push(
                                this.cover_card(
                                    ("library-album", index),
                                    album.cover_url.as_deref(),
                                    album.title.clone().into(),
                                    album.count.map_or_else(
                                        || album.artist.clone(),
                                        |count| {
                                            if album.artist.is_empty() {
                                                format!("{count} 首")
                                            } else {
                                                format!("{} · {count} 首", album.artist)
                                            }
                                        },
                                    ),
                                    tile_width,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_library_album(
                                            source,
                                            id.clone(),
                                            CollectionPreview {
                                                kind: "专辑",
                                                title: title.clone(),
                                                creator: artist.clone(),
                                                cover_url: cover.clone(),
                                                count,
                                            },
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            );
                        }
                    }
                    cards
                },
                cx,
            )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(shelf.and_then(|shelf| shelf.error.as_ref()).map(|error| {
                notice(error.clone(), &p).mb(px(8.0)).child(
                    ui::push_button("library-album-retry", "重试", false, cx)
                        .h(px(26.0))
                        .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx))),
                )
            }))
            .child(body)
            .into_any_element()
    }

    /// 资料库筛选词：去掉首尾空白并转小写；为空表示不筛选。
    fn library_needle(&self, cx: &App) -> String {
        self.library_filter.read(cx).value().trim().to_lowercase()
    }

    /// 有内容但筛选后一项不剩：说明匹配范围，并给出清除入口。
    fn library_no_match(&self, what: &str, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let needle = self.library_filter.read(cx).value().trim().to_string();
        empty_state(
            "icons/search.svg",
            format!("没有匹配“{needle}”的{what}"),
            "筛选只匹配名称与创建者或艺人，不会搜索平台。",
            Some(
                ui::push_button("library-filter-clear", "清除筛选", false, cx).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.library_filter
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.playlists_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }),
                ),
            ),
            &p,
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
        if self.on_qishui_library() {
            self.ensure_qishui_shelf(cx);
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
        if self.on_qishui_library() {
            self.open_qishui_playlists(cx);
            return;
        }
        if self.filter == Filter::Collected && self.library_albums {
            self.load_library_albums(cx);
            return;
        }
        let source = self.library_source;
        let epoch = self.providers.epoch(source);
        if let Some(cancel) = self.library_shelf_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let (playlists, limited) = self
            .library_shelf
            .take()
            .filter(|shelf| shelf.source == source && shelf.epoch == epoch)
            .map(|shelf| (shelf.playlists, shelf.limited))
            .unwrap_or_default();
        self.library_shelf = Some(LibraryShelf {
            source,
            epoch,
            filter: ShelfFilter::default(),
            loading: true,
            playlists,
            error: None,
            limited,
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
                        shelf.apply_pages(playlists, limited, error);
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
        let matched = shelf.map(|shelf| {
            shelf.filter.matches(
                &shelf.playlists,
                self.library_needle(cx),
                collected,
                |item| item.subscribed == collected,
                |item, needle| name_matches(needle, [&item.title, &item.creator]),
            )
        });
        let items_empty = matched.as_ref().is_none_or(|matched| matched.total == 0);
        let items = matched.map(|matched| matched.indices).unwrap_or_default();
        let (columns, tile_width) = card_columns(inner);
        let body = if !signed_in {
            empty_state(
                "icons/circle-user.svg",
                format!("登录{}后查看你的歌单", source.label()),
                "",
                Some(
                    ui::push_button("library-login", "去登录", true, cx).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.push_history();
                            this.select_filter(source_filter(source), cx);
                            this.start_qr(crate::QrTarget::for_source(source), window, cx);
                        },
                    )),
                ),
                &p,
            )
            .into_any_element()
        } else if items.is_empty() && !items_empty {
            self.library_no_match("歌单", cx)
        } else if items.is_empty() && loading {
            // 读取骨架：仅在读取期间呼吸，结束即停止；减少动态时为静态。
            view_components::cover_grid_skeleton("library-skeleton", 2, (columns, tile_width), &p)
        } else if items.is_empty() {
            match shelf.and_then(|shelf| shelf.error.clone()) {
                Some(error) => empty_state(
                    "icons/triangle-alert.svg",
                    "暂时无法加载歌单",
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
                        "还没有创建歌单"
                    },
                    format!(
                        "在{}{}的歌单会显示在这里。",
                        source.label(),
                        if collected { "收藏" } else { "创建" }
                    ),
                    None,
                    &p,
                )
                .into_any_element(),
            }
        } else {
            view_components::cover_grid(
                "library-shelf-grid",
                items.len(),
                (columns, tile_width),
                &self.playlists_scroll,
                move |this, indices, cx| {
                    let source = this.library_source;
                    let mut cards = Vec::new();
                    for index in indices.filter_map(|slot| items.get(slot)) {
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
                        let (creator, count) = (item.creator.clone(), item.count);
                        let (preview_title, preview_cover) = (title.clone(), cover.clone());
                        let subtitle = match (item.count, item.subscribed) {
                            (Some(count), true) if !item.creator.is_empty() => {
                                format!("{} · {count} 首", item.creator)
                            }
                            (Some(count), _) => format!("{count} 首"),
                            (None, true) => item.creator.clone(),
                            (None, false) => String::new(),
                        };
                        cards.push(
                            this.cover_card(
                                ("library-playlist", *index),
                                cover.as_deref(),
                                title.into(),
                                subtitle,
                                tile_width,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_playlist_detail(
                                        source,
                                        id.clone(),
                                        CollectionPreview {
                                            kind: "歌单",
                                            title: preview_title.clone(),
                                            creator: creator.clone(),
                                            cover_url: preview_cover.clone(),
                                            count,
                                        },
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        );
                    }
                    cards
                },
                cx,
            )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            // 已有歌单时的读取失败：保留网格，提示条内就近重试。
            .children(
                shelf
                    .filter(|_| !items_empty)
                    .and_then(|shelf| shelf.error.as_ref())
                    .map(|error| {
                        notice(error.clone(), &p).mb(px(8.0)).child(
                            ui::push_button("library-shelf-retry", "重试", false, cx)
                                .h(px(26.0))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.load_library_shelf(cx)),
                                ),
                        )
                    }),
            )
            .child(body)
            .when(shelf.is_some_and(|shelf| shelf.limited), |view| {
                view.child(notice("已显示前 2000 个歌单", &p).mt(px(8.0)))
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
        let qishui = self.on_qishui_library();
        let signed_in = if qishui {
            self.providers.qishui.signed_in_epoch().is_some()
        } else {
            self.providers.has_cookie(self.library_source)
        };
        let loading = if qishui {
            self.qishui_shelf
                .as_ref()
                .is_some_and(|shelf| shelf.loading())
        } else if self.filter == Filter::Collected && self.library_albums {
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
        // 页头第一行：标题；歌单与收藏的刷新放在右侧。
        let refresh = (shelf && signed_in).then(|| {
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
            .on_click(cx.listener(|this, _, _, cx| this.load_library_shelf(cx)))
        });
        let meta = |text: String| {
            div()
                .flex_shrink_0()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text)
        };
        // 最近播放与本地音乐的信息与操作行；歌单与收藏没有这一行。
        let actions = if shelf {
            None
        } else if recent {
            let prompt = self.recent_clear_confirm && count > 0;
            Some(
                h_flex()
                    .w_full()
                    .h(px(30.0))
                    .justify_between()
                    .gap(px(12.0))
                    .child(meta(summary))
                    .child(if prompt {
                        // 破坏性动作写明范围；点外部、Esc 或切换分类都算取消。
                        h_flex()
                            .id("clear-recent-prompt")
                            .gap(px(8.0))
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.recent_clear_confirm = false;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.text)
                                    .child(format!("清空 {count} 条本机播放记录？")),
                            )
                            .child(
                                ui::push_button("clear-recent-cancel", "取消", false, cx)
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .text_size(px(12.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.recent_clear_confirm = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Control::new("clear-recent-confirm", cx)
                                    .surface(
                                        ui::on_filled(rgb(0xffffff).into(), 0.14),
                                        ui::on_filled(rgb(0xffffff).into(), 0.28),
                                    )
                                    .foreground(rgb(0xffffff).into())
                                    .bg(p.error)
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .rounded(px(RADIUS_SM))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.recent_clear_confirm = false;
                                        this.library
                                            .update(cx, |library, cx| library.clear_recent(cx));
                                        this.refresh_library_tracks(cx);
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        ui::push_button("clear-recent", "清空记录", false, cx)
                            .tooltip("只清空本机播放记录，不影响曲库与队列")
                            .disabled(count == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recent_clear_confirm = true;
                                cx.notify();
                            }))
                            .into_any_element()
                    })
                    .into_any_element(),
            )
        } else {
            Some(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .when(count > 0, |row| row.child(meta(summary).mr(px(4.0))))
                            .child(self.play_all_button("播放全部", true, cx))
                            // 窄窗只留图标，名称由提示与可访问名称承担。
                            .child(self.enqueue_all_button(inner < 720.0, cx)),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .child(self.library_sort(window, cx))
                            .child(self.library_add(window, cx)),
                    )
                    .into_any_element(),
            )
        };
        let body = if qishui {
            self.qishui_library_view(inner, cx)
        } else if shelf {
            self.library_shelf_view(inner, cx)
        } else if count == 0 {
            if recent {
                empty_state("icons/clock-3.svg", "还没有播放记录", "", None, &p)
            } else {
                empty_state(
                    "icons/hard-drive.svg",
                    "还没有本地音乐",
                    "",
                    Some(
                        ui::push_button("empty-import-folder", "添加文件夹", true, cx)
                            .icon(Icon::new(IconName::FolderOpen).size(px(13.0)))
                            .disabled(self.importing)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.import_kind(true, window, cx)
                            })),
                    ),
                    &p,
                )
            }
            .into_any_element()
        } else {
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.column_header(false, cx))
                .child(self.song_rows(count, &self.tracks_scroll, cx))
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
                    .pt(px(PAGE_TOP))
                    .gap(px(12.0))
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(32.0))
                            .justify_between()
                            .child(if qishui {
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(QrTarget::Qishui.mark(24.0))
                                    .child(page_title("资料库", None, &p))
                            } else {
                                page_title("资料库", None, &p)
                            })
                            .children(refresh),
                    )
                    // 第二行：主分段，收藏的“歌单 / 专辑”紧跟其后，窄时折到下一行靠左。
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(12.0))
                            .child(self.library_tabs(cx))
                            .when(self.filter == Filter::Collected && !qishui, |row| {
                                row.child(self.collection_tabs(cx))
                            })
                            // 歌单与专辑的就地筛选，靠右；窄时随分段折行。
                            .when(shelf && signed_in && !qishui, |row| {
                                row.child(ui::field_frame(
                                    div().ml_auto().w(px(180.0)).flex_shrink_0(),
                                    Input::new(&self.library_filter)
                                        .id("library-filter")
                                        .h(px(30.0))
                                        .border_color(p.separator)
                                        .text_size(px(13.0))
                                        .prefix(
                                            Icon::new(IconName::Search)
                                                .size(px(14.0))
                                                .text_color(p.secondary),
                                        )
                                        .cleanable(true),
                                    RADIUS_SM,
                                    &p,
                                ))
                            }),
                    )
                    .children(actions)
                    .children(notices)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .pt(px(4.0))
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
        if self.selected_source().is_none() && !self.on_qishui_detail() {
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
        let opening = self.playlist_loading && self.playlist.is_none();
        let preview = self.collection_preview.as_ref();
        // 歌单、专辑、每日推荐等曲目集合共用一个页头；账号页与歌单列表用普通标题。
        let plain = self.user_playlists_open || self.discovery_items.is_some();
        let collection = !plain
            && (self.playlist.is_some()
                || preview.is_some()
                || opening
                // 推荐入口可能返回曲目，也可能返回歌单列表；曲目到了才用集合页头。
                || (self.discovery_title.is_some() && count > 0));
        let title = if self.user_playlists_open {
            "我的歌单".to_string()
        } else if let Some(page) = &self.playlist {
            page.title.clone()
        } else if let Some(preview) = preview {
            preview.title.clone()
        } else if opening {
            "歌单".to_string()
        } else {
            self.discovery_title
                .clone()
                .unwrap_or_else(|| default_title.to_string())
        };
        let subtitle = if let Some(items) = &self.discovery_items {
            Some(format!("{} 个歌单", items.len()))
        } else if self.user_playlists_open {
            Some(format!(
                "{} 个歌单",
                self.user_playlists
                    .as_ref()
                    .map_or(0, |page| page.playlists.len())
            ))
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
        let skeleton = count == 0 && self.playlist_loading;
        // 播放与入队：集合页头里常驻（没有曲目时禁用，页头不因读取完成而跳动）。
        let track_actions = |cx: &mut Context<Self>| {
            h_flex()
                .gap(px(8.0))
                .flex_wrap()
                .child(self.play_all_button(
                    if self.playlist_incomplete() && count > 0 {
                        "播放已加载的歌曲"
                    } else {
                        "播放全部"
                    },
                    true,
                    cx,
                ))
                .child(self.enqueue_all_button(false, cx))
                .when(self.playlist_loading && count > 0, |view| {
                    view.child(
                        ui::push_button("cancel-playlist", "停止加载", false, cx).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.search_sequence += 1;
                                this.qishui_playlist_request = None;
                                this.playlist_loading = false;
                                this.message =
                                    Some("已停止加载，保留已加载的歌曲；可继续加载".into());
                                cx.notify();
                            }),
                        ),
                    )
                })
                .into_any_element()
        };
        let mut plain_actions = None;
        let header = if collection {
            // 紧凑：矮窗或窄内容时封面收到 96，标题一行，创建者与数量并成一行。
            let compact = inner <= 680.0 || height < 700.0;
            let edge = if compact {
                96.0
            } else {
                (width * 0.2)
                    .clamp(132.0, 200.0)
                    .min((height * 0.26).max(120.0))
            };
            let page = self.playlist.as_ref();
            let creator = page
                .map(|page| page.creator.clone())
                .or_else(|| preview.map(|preview| preview.creator.clone()))
                .filter(|creator| !creator.is_empty());
            let meta = if let Some(page) = page {
                // 只在读取中或可继续加载时显示进度；上限与平台少返回由页脚说明。
                if self.playlist_loading || self.has_more_playlist_tracks() {
                    match page.total {
                        Some(total) => format!("已加载 {count} / {total} 首"),
                        None => format!("已加载 {count} 首"),
                    }
                } else {
                    format!("{count} 首")
                }
            } else if let Some(total) = preview
                .and_then(|preview| preview.count)
                .filter(|total| *total > 0)
            {
                format!("{total} 首")
            } else if count > 0 {
                format!("{count} 首")
            } else {
                String::new()
            };
            let kind = preview.map(|preview| preview.kind).or(page.map(|_| "歌单"));
            let cover = if page.is_none() && preview.is_none() {
                // 每日推荐、新歌等没有封面的集合：前四首的封面拼成 2 × 2。
                let tracks = self
                    .visible_tracks(cx)
                    .iter()
                    .take(4)
                    .map(|index| {
                        let track = &self.displayed_tracks()[*index];
                        (track.cover_url.clone(), track.color)
                    })
                    .collect::<Vec<_>>();
                if tracks.len() == 4 {
                    let half = edge / 2.0;
                    div()
                        .size(px(edge))
                        .flex_shrink_0()
                        .rounded(px(RADIUS_MD))
                        .overflow_hidden()
                        .flex()
                        .flex_wrap()
                        .children(tracks.into_iter().map(|(url, color)| {
                            div().size(px(half)).child(self.cover_fill(
                                url.as_deref(),
                                ArtworkSize::for_edge(half),
                                color,
                                half * 0.3,
                                0.0,
                                cx,
                            ))
                        }))
                        .into_any_element()
                } else {
                    let (url, color) = tracks.into_iter().next().unwrap_or((None, 0x8e8e93));
                    self.cover(url.as_deref(), color, edge, RADIUS_MD, cx)
                }
            } else {
                self.cover(
                    page.and_then(|page| page.cover_url.as_deref())
                        .or(preview.and_then(|preview| preview.cover_url.as_deref())),
                    0x8e8e93,
                    edge,
                    RADIUS_MD,
                    cx,
                )
            };
            let line = |text: String, size: f32| {
                div()
                    .text_size(px(size))
                    .text_color(p.secondary)
                    .truncate()
                    .child(text)
            };
            h_flex()
                .id("collection-header")
                .test_support()
                .flex_shrink_0()
                .items_end()
                .gap(px(if compact { 16.0 } else { 24.0 }))
                .child(
                    div()
                        .rounded(px(RADIUS_MD))
                        .shadow(vec![
                            BoxShadow::new(px(0.0), px(8.0), p.shadow)
                                .blur_radius(px(24.0))
                                .spread_radius(px(-8.0)),
                        ])
                        .child(cover),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(if compact { 4.0 } else { 8.0 }))
                        // 来源标签贴内容宽度，不拉伸成整行底条。
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .children(source.map(|source| self.source_badge(source, cx)))
                                .when(self.on_qishui_detail(), |row| {
                                    row.child(QrTarget::Qishui.mark(14.0))
                                })
                                .children(kind.map(|kind| {
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.secondary)
                                        .child(kind)
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(if compact { 22.0 } else { 28.0 }))
                                .line_height(relative(1.2))
                                .font_weight(FontWeight::BOLD)
                                .line_clamp(if compact { 1 } else { 2 })
                                .child(title),
                        )
                        .map(|view| {
                            if compact {
                                let text = match (creator, meta.is_empty()) {
                                    (Some(creator), false) => format!("{creator} · {meta}"),
                                    (Some(creator), true) => creator,
                                    (None, _) => meta,
                                };
                                view.child(line(text, 12.0).h(px(16.0)))
                            } else {
                                view.children(creator.map(|creator| line(creator, 13.0)))
                                    .child(line(meta, 12.0).h(px(16.0)))
                            }
                        })
                        .child(div().mt(px(4.0)).child(track_actions(cx))),
                )
                .into_any_element()
        } else {
            if !plain && count > 0 {
                plain_actions = Some(track_actions(cx));
            }
            page_title(title, subtitle, &p)
                .flex_shrink_0()
                .into_any_element()
        };
        let artist_albums = self.artist.as_ref().is_some_and(|artist| artist.albums_tab);
        let body = if artist_albums {
            self.artist_albums_view(inner, cx)
        } else {
            let list = if self.discovery_items.is_some() {
                self.discovery_list(inner, cx)
            } else if self.user_playlists_open {
                self.user_playlist_list(cx)
            } else if count == 0 && self.discovery_loading {
                // 还不知道这个入口返回曲目还是歌单列表，不预设骨架形状。
                section_status("正在加载…", None, &p).into_any_element()
            } else if skeleton {
                v_flex()
                    .w_full()
                    .children((0..8).map(|index| track_skeleton(("track-skeleton", index), &p)))
                    .into_any_element()
            } else if count == 0 && self.on_qishui_detail() && self.playlist.is_none() {
                empty_state(
                    "icons/list-music.svg",
                    "暂时无法加载歌单",
                    "",
                    Some(
                        ui::push_button("qishui-detail-retry", "重试", false, cx).on_click(
                            cx.listener(|this, _, window, cx| {
                                if let Some(Detail::QishuiPlaylist { item, epoch }) =
                                    this.detail.clone()
                                {
                                    this.show_qishui_playlist(item, epoch, window, cx);
                                }
                            }),
                        ),
                    ),
                    &p,
                )
                .into_any_element()
            } else if count == 0 {
                let (icon, headline, hint) = if self.playlist.is_some() {
                    ("icons/list-music.svg", "这个歌单暂时没有可播放的歌曲", "")
                } else if self.discovery_title.is_some() {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的推荐内容",
                        "可返回为你推荐重新进入，或检查账号状态",
                    )
                } else {
                    (
                        "icons/compass.svg",
                        "当前没有可显示的内容",
                        "可返回为你推荐重新进入，或到搜索页查找歌曲",
                    )
                };
                empty_state(icon, headline, hint, None, &p).into_any_element()
            } else {
                self.song_rows(count, &self.tracks_scroll, cx)
                    .into_any_element()
            };
            let locate = self.locate_button(self.current_row(cx), cx);
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .gap(px(8.0))
                .children(plain_actions)
                // 歌单列表是封面卡网格，没有表头；曲目骨架期间表头先到位。
                .when(
                    self.discovery_items.is_none()
                        && (count > 0 || skeleton || self.user_playlists_open),
                    |view| view.child(self.column_header(self.user_playlists_open, cx)),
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
                .children(
                    (!self.user_playlists_open)
                        .then(|| self.playlist_footer(cx))
                        .flatten(),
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
                    .pt(px(PAGE_TOP))
                    .gap(px(HEADER_GAP))
                    .child(header)
                    .children(self.artist_tabs(cx).map(|tabs| h_flex().child(tabs)))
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

    /// 曲目行的“更多”与右键菜单：锚定在打开时的指针位置，贴边时收回窗口内。
    /// 遮罩在它下面，点外部只关闭菜单，不会落到底下的行上开始播放。
    fn track_menu_view(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.track_menu.as_ref()?;
        let p = ui::palette(cx);
        let local = matches!(menu.track.input, AudioInput::File(_));
        let mut items = vec![
            (TrackMenuAction::PlayNext, "下一首播放"),
            (TrackMenuAction::Enqueue, "加入队尾"),
            (
                TrackMenuAction::Like,
                if menu.track.liked {
                    "取消本机喜欢"
                } else {
                    "加入本机喜欢"
                },
            ),
        ];
        if local {
            items.push((TrackMenuAction::Reveal, "在访达中显示"));
        }
        // 移出按曲库下标执行，只有本地音乐页的行下标与曲库一致；最近播放等页面不提供。
        if local && self.filter == Filter::Local {
            items.push((TrackMenuAction::Remove, "移出本机曲库（不删除原文件）"));
        }
        const WIDTH: f32 = 220.0;
        let height = items.len() as f32 * 28.0 + 8.0;
        let viewport = window.viewport_size();
        let left = f32::from(menu.position.x)
            .min(f32::from(viewport.width) - WIDTH - 8.0)
            .max(8.0);
        let top = f32::from(menu.position.y)
            .min(f32::from(viewport.height) - height - 8.0)
            .max(8.0);
        let progress = motion::menu_presence("track-menu", true, window, cx).unwrap_or(1.0);
        Some(
            deferred(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .child(motion::menu_frame(
                        view_components::menu_panel("track-menu", &p)
                            .w(px(WIDTH))
                            .children(items.into_iter().enumerate().map(
                                |(index, (action, label))| {
                                    view_components::menu_item(
                                        ("track-menu-item", index),
                                        label,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.run_track_menu(action, window, cx);
                                        },
                                    ))
                                },
                            )),
                        progress,
                    )),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// 听歌台：浮在内容画布左侧的玻璃卡片，当前曲、播放控制、音量与队列放在一起。
    /// 播放列表常驻在固定的封面与播放控件下方。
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
        let track = self.current_track();
        let inner = width - (DECK_INSET + DECK_PADDING) * 2.0;
        // 430 点留给窗口边距、控制区和播放列表，封面尺寸只随窗口变化。
        let edge = inner.min((height * 0.34).min(height - 430.0).max(112.0));
        let radius = RADIUS_MD;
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
            .shadow(vec![
                BoxShadow::new(px(0.0), px(14.0), p.shadow)
                    .blur_radius(px(32.0))
                    .spread_radius(px(-10.0)),
            ])
            .on_hover(self.hover_listener(cover_key, cx))
            .child(
                div()
                    .size_full()
                    .child(self.cover_fill(
                        track.and_then(|track| track.cover_url.as_deref()),
                        ArtworkSize::for_edge(edge),
                        track.map_or(0x8e8e93, |track| track.color),
                        edge * 0.38,
                        radius,
                        cx,
                    ))
                    // 换歌时新封面淡入。
                    .panel_in(ElementId::Name(
                        format!(
                            "deck-cover-art-{}",
                            track
                                .and_then(|track| track.cover_url.as_deref())
                                .unwrap_or_default()
                        )
                        .into(),
                    )),
            )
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
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(white)
                                .child(lyrics_label),
                        )
                        .hover_motion("deck-cover-hint", hovered, |hint, hover| {
                            hint.opacity(hover)
                        }),
                )
            })
            // 封面已有悬停提示，同一按钮不再叠加 tooltip。
            .accessibility_label(lyrics_label)
            .disabled(track.is_none() && !self.lyrics_open)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_lyrics(window, cx)));
        let subtitle = match track {
            Some(track) => self.artist_line(
                "deck-artists",
                track,
                format!("{} · {}", track.artist, track.source_label()).into(),
                true,
                true,
                cx,
            ),
            None => div()
                .text_size(px(12.0))
                .text_color(p.secondary)
                .truncate()
                .child("选择一首歌开始")
                .into_any_element(),
        };
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if track.is_some() { p.text } else { p.secondary })
                    .truncate()
                    .child(
                        track
                            .map_or("未在播放", |track| track.title.as_str())
                            .to_string(),
                    ),
            )
            .child(subtitle);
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
        let now_playing = v_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.0))
            .child(cover)
            .child(
                h_flex()
                    .w_full()
                    .h(px(42.0))
                    .gap(px(8.0))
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
        // 与进度行同构：两端各一列 40px、间距 8，音量条与进度条首尾对齐；
        // 右列常显百分比，对应进度行的时长，悬停或滚轮调节时提亮。
        const SIDE_COLUMN: f32 = 40.0;
        let utility = h_flex()
            .id("volume-zone")
            .test_support()
            .w_full()
            .gap(px(8.0))
            .on_hover(self.hover_listener(volume_key, cx))
            .on_scroll(cx.listener(Self::wheel_volume))
            .child(
                h_flex()
                    .w(px(SIDE_COLUMN))
                    .flex_shrink_0()
                    .justify_center()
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
                        .tooltip(if volume > 0.0 {
                            "静音"
                        } else {
                            "恢复音量"
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result = this.playback.update(cx, |core, cx| core.toggle_mute(cx));
                            this.acknowledge(result, window, cx);
                        })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::volume_slider(&self.volume, &p)),
            )
            .child(
                div()
                    .w(px(SIDE_COLUMN))
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_center()
                    .child(format!("{}%", (volume * 100.0).round() as u32))
                    .hover_motion("volume-readout", volume_hovered, move |readout, amount| {
                        readout.text_color(motion::lerp_color(p.secondary, p.text, amount))
                    }),
            );
        let count = self.playback_state.queue.len();
        let queue_header = if self.queue_clear_confirm {
            // 破坏性动作写明范围；点外部或按 Esc 时取消确认。
            let queue = self.playback_state.queue.clone();
            let session = self.playback_state.session;
            h_flex()
                .id("clear-queue-prompt")
                .w_full()
                .h(px(28.0))
                .gap(px(8.0))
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
                .min_h(px(30.0))
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child("播放列表"),
                )
                .child(
                    div()
                        .id("queue-count")
                        .test_support()
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(p.secondary)
                        .child(format!("{count} 首")),
                )
                .child(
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
                    .on_click(cx.listener(|this, _, _, cx| this.locate_current(cx))),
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
        };
        let card = v_flex()
            .id("deck")
            .test_support()
            .size_full()
            .relative()
            .rounded(px(if p.liquid {
                LIQUID_DECK_RADIUS
            } else {
                DECK_RADIUS
            }))
            .when(!p.liquid && !p.frosted, |card| {
                card.bg(surface).shadow(vec![
                    BoxShadow::new(px(0.0), px(8.0), p.shadow.opacity(0.6))
                        .blur_radius(px(28.0))
                        .spread_radius(px(-12.0)),
                ])
            })
            .when(p.frosted, |card| {
                ui::frosted_surface(card, &p, DECK_RADIUS, surface)
            })
            // 照原版播放岛 `PlayerGlass`：--glass-bg-card 到 --glass-bg-base 的 135° 渐变，
            // 顶部 1px 内高光与两层投影；左侧叠一层封面主色晕染。
            .when(p.liquid, |card| {
                card.bg(linear_gradient(
                    135.0,
                    linear_color_stop(surface, 0.0),
                    linear_color_stop(surface.opacity(surface.a * 0.75), 1.0),
                ))
                .shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), p.glass_highlight).inset(),
                    BoxShadow::new(px(0.0), px(1.0), rgba(0x0000000f).into()).blur_radius(px(2.0)),
                    BoxShadow::new(px(0.0), px(18.0), rgba(0x00000052).into())
                        .blur_radius(px(40.0))
                        .spread_radius(px(-16.0)),
                ])
                .when_some(track.map(|track| track.color), |card, color| {
                    let tint: Hsla = rgb(color).into();
                    card.child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(LIQUID_DECK_RADIUS))
                            .bg(linear_gradient(
                                90.0,
                                linear_color_stop(tint.opacity(0.16), 0.0),
                                linear_color_stop(tint.opacity(0.0), 0.6),
                            )),
                    )
                })
            })
            // 常规外观不描边，避免卡片四周出现突兀的细框；仅“增强对比度”保留边界。
            .when(p.contrast, |card| {
                card.border_1().border_color(p.glass_edge)
            })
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
                    .child(self.progress_line(&p, cx))
                    .child(self.transport_controls(window, cx))
                    .child(utility),
            )
            .child(div().h(px(1.0)).w_full().flex_shrink_0().bg(p.separator))
            .child(queue_header)
            .child(
                v_flex()
                    .id("queue-body")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.queue_panel(cx)),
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
        self.update_queue_drag(window, cx);
        if let Some(Detail::QishuiPlaylist { epoch, .. }) = &self.detail
            && self.providers.qishui.signed_in_epoch() != Some(*epoch)
        {
            self.select_filter(self.filter, cx);
        }
        let p = ui::palette(cx);
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let full_deck = deck_width(width);
        let deck_progress =
            motion::lyrics_deck_progress(self.lyrics_open, self.lyrics_deck_collapsed, window, cx);
        let deck = full_deck * deck_progress;
        let browse_width = width - full_deck;
        let main_width = width - deck;
        let home = self.page == Page::Explore && self.home;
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
            // 资料库的四个分类共用分段栏；只让下方内容按分类重新进场。
            let page_key = if self.page == Page::Library && self.selected_source().is_none() {
                "page-library".to_owned()
            } else {
                format!(
                    "page-{:?}-{}-{}",
                    self.page as u8, self.filter as u8, home as u8
                )
            };
            let browse_gutter = content_gutter(browse_width);
            let content = if self.page == Page::Search {
                self.search_view(browse_gutter, browse_width, window, cx)
            } else if home && self.filter == Filter::Qishui {
                self.qishui_modes_view(browse_gutter, browse_width, window, cx)
            } else if home {
                self.home_view(browse_width, cx)
            } else {
                self.list_view(browse_gutter, browse_width, height, window, cx)
            };
            main.child(
                motion::behind_lyrics(v_flex().size_full().min_h_0(), lyrics_reveal)
                    // 退出歌词时保持浏览页原有版式，避免跟着听歌台逐帧重排。
                    .when(deck_progress < 1.0, |page| {
                        page.absolute().top_0().right_0().w(px(browse_width))
                    })
                    .child(self.toolbar(browse_width, window, cx))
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
                    self.lyrics_view(gutter, deck, width, height, window, cx),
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
                this.open_search_page(true, window, cx);
            }))
            .when(!p.native_window_blur(), |root| root.bg(p.content))
            .children(self.ambient_backdrop(full_deck, width, cx))
            // 歌词背景铺满整窗，听歌台叠在其上，左右成为同一幅画面。
            .when(lyrics_reveal > 0.0, |root| {
                root.child(motion::lyrics_scene(
                    self.lyrics_backdrop(cx),
                    lyrics_reveal,
                ))
            })
            .when(deck_progress > 0.0, |root| {
                let content = ui::with_palette(deck_palette, || {
                    self.deck(full_deck, height, deck_surface, window, cx)
                });
                root.child(motion::lyrics_deck_slot(
                    content,
                    px(full_deck),
                    deck_progress,
                ))
            })
            .child(main)
            .children(notice)
            .when(window_controls_inset(window) > 0.0, |root| {
                #[cfg(target_os = "windows")]
                let root = root.child(ui::with_palette(deck_palette, || {
                    window_controls(window, cx)
                }));
                root
            })
            .children(self.menu_scrim(cx))
            .children(self.track_menu_view(window, cx))
            .children(self.account_menu(window, cx))
            .children(self.cookie_dialog(window, cx))
            .children(self.qr_dialog(window, cx));
        self.with_shortcuts(root, cx).into_any_element()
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
        let (play_edge, hit) = (44.0, 32.0);
        h_flex()
            .gap(px(8.0))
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
            .child(motion::skip_button(
                "previous",
                false,
                cx.listener(|this, _, window, cx| this.skip(false, window, cx)),
                window,
                cx,
            ))
            .child(motion::play_button(
                "play-pause-face",
                motion::PlayFace {
                    edge: play_edge,
                    disc: p.text,
                    glyph: if p.liquid { p.text } else { p.content },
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
            .child(motion::skip_button(
                "next",
                true,
                cx.listener(|this, _, window, cx| this.skip(true, window, cx)),
                window,
                cx,
            ))
            // 右侧留出与播放模式按钮同宽的空间，主播放按钮保持居中。
            .child(div().w(px(hit)).flex_shrink_0())
            .into_any_element()
    }

    // 时间弱化，悬停进度条时提亮；拖动中当前时间高亮，提示松手跳到这里。未知时长禁用 seek。
    fn progress_line(&self, p: &ui::Palette, cx: &mut Context<Self>) -> AnyElement {
        let p = *p;
        let loading = self.playback_state.loading();
        let scrubbing = self.drag_session == Some(self.playback_state.session);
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
            .test_support()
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

    /// 当前曲目的模糊封面与歌词页共用缓存。毛玻璃在听歌台一侧保留封面色。
    fn ambient_backdrop(
        &self,
        deck: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = ui::palette(cx);
        if p.solid {
            return None;
        }
        let artwork = self
            .current_track()
            .and_then(|track| track.cover_url.clone())
            .and_then(|url| {
                self.artwork
                    .update(cx, |cache, cx| cache.get(&url, ArtworkSize::Backdrop, cx))
                    .map(|image| (url, image))
            });
        if !p.frosted && artwork.is_none() {
            return None;
        }
        let (angle, dim, top, bottom, end) = if p.frosted {
            // 渐变随听歌台宽度变化，宽屏上也能在正文开始处收住封面色。
            let end = ((deck + 36.0) / width.max(1.0)).min(1.0);
            (90.0, 0.0, if p.dark { 0.23 } else { 0.12 }, 0.94, end)
        } else if p.liquid {
            if p.dark {
                (180.0, 0.10, 0.58, 0.95, 1.0)
            } else {
                (180.0, 0.0, 0.73, 0.96, 1.0)
            }
        } else if p.dark {
            (180.0, 0.10, 0.36, 0.90, 1.0)
        } else {
            (180.0, 0.0, 0.60, 0.94, 1.0)
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .when(p.frosted && artwork.is_none(), |layer| {
                    layer.bg(linear_gradient(
                        angle,
                        linear_color_stop(rgba(if p.dark { 0x69625b28 } else { 0xf3e2cf48 }), 0.0),
                        linear_color_stop(p.content.opacity(0.91), end),
                    ))
                })
                .when_some(artwork, |layer, (url, image)| {
                    let cover = img(image)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .when(p.frosted, |cover| {
                            cover.opacity(if p.dark { 0.51 } else { 0.55 })
                        });
                    layer
                        .child(
                            div()
                                .absolute()
                                .inset(px(-ui::AMBIENT_OVERSCAN))
                                .child(cover)
                                .panel_in(ElementId::Name(format!("ambient-{url}").into())),
                        )
                        .when(dim > 0.0, |layer| {
                            let black: Hsla = rgb(0x000000).into();
                            layer.child(div().absolute().inset_0().bg(black.opacity(dim)))
                        })
                        .child(div().absolute().inset_0().bg(linear_gradient(
                            angle,
                            linear_color_stop(p.content.opacity(top), 0.0),
                            linear_color_stop(p.content.opacity(bottom), end),
                        )))
                })
                .into_any_element(),
        )
    }

    /// 歌词占满可用空间；歌词工具（版本、设置、翻译、音译、听歌台开关）竖排在左缘，
    /// 版本与设置的浮层从这一列旁边展开。背景与窗口层同一张模糊封面，
    /// 按整窗尺寸左移 `offset` 对齐，揭开过程中与听歌台下方的背景无缝相接。
    fn lyrics_view(
        &self,
        gutter: f32,
        offset: f32,
        window_width: f32,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lp = ui::lyrics_palette(ui::palette(cx));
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
        // 翻译、音译的开关只在这份歌词提供对应内容时出现。
        let quick =
            |id: &'static str, label: &'static str, name: &'static str, on: bool, cx: &App| {
                let hint = if on {
                    format!("隐藏{name}")
                } else {
                    format!("显示{name}")
                };
                Control::new(id, cx)
                    .surface(lp.hover, lp.pressed)
                    .foreground(if on { lp.text } else { lp.secondary })
                    .hover_foreground(lp.text)
                    .when(on, |button| button.bg(lp.selection))
                    .p_0()
                    .size(px(34.0))
                    .rounded(px(17.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .label(label)
                    .accessibility_label(hint.clone())
                    .tooltip(hint)
                    .toggled(on)
            };
        // 上下边缘的消隐带：把背景按位置分条重画在歌词之上，越靠边越不透明，歌词像融进背景。
        // 手动浏览时让出底部（那里有“回到当前句”）。
        const FADE_STEPS: usize = 8;
        const FADE_STEP: f32 = 11.0;
        const FADE_TOP: f32 = 0.0;
        let (fade_base, fade_image, scrim_top, scrim_bottom) = self.lyrics_backdrop_layers(cx);
        let fade_strip = |edge: usize, step: usize| {
            // step 0 最靠边、最不透明。
            let alpha = 1.0 - (step as f32 + 0.5) / FADE_STEPS as f32;
            let y = if edge == 0 {
                FADE_TOP + FADE_STEP * step as f32
            } else {
                height - FADE_STEP * (step + 1) as f32
            };
            let mid = y + FADE_STEP / 2.0;
            // 背景是“模糊图 + 上浅下深的黑色遮罩”两层。逐层透明度不等于整组透明度，
            // 所以分别重画：图用 alpha，遮罩用换算后的 beta，没有歌词的地方叠完与原背景一致，不出条纹。
            let alpha = alpha * alpha.sqrt();
            let scrim = scrim_top + (scrim_bottom - scrim_top) * (mid / height).clamp(0.0, 1.0);
            let beta = scrim * alpha / (1.0 - scrim + scrim * alpha);
            div()
                .id(("lyrics-fade", edge * FADE_STEPS + step))
                .absolute()
                .left_0()
                .right_0()
                .top(px(y))
                .h(px(FADE_STEP))
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top(px(-y))
                        .left(px(-offset))
                        .w(px(window_width))
                        .h(px(height))
                        .map(|layer| match fade_image.clone() {
                            Some(image) => layer.child(
                                div()
                                    .absolute()
                                    .inset(px(-48.0))
                                    .opacity(alpha)
                                    .child(img(image).size_full().object_fit(ObjectFit::Cover)),
                            ),
                            None => layer.bg(fade_base.opacity(alpha)),
                        }),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui_kit::black().opacity(beta)),
                )
        };
        let timed = !self.lyrics.lines.is_empty();
        let mut fades = Vec::new();
        if timed {
            fades.extend((0..FADE_STEPS).map(|step| fade_strip(0, step)));
        }
        if timed && !self.lyrics_browsing {
            fades.extend((0..FADE_STEPS).map(|step| fade_strip(1, step)));
        }
        let searchable = self
            .current_track()
            .is_some_and(|track| !matches!(track.input, AudioInput::Bundled(_)));
        let button = |id: &'static str, icon: &'static str, size: f32, on: bool, cx: &App| {
            ui::immersive_icon_button(id, icon, size, 34.0, on, cx)
        };
        let (deck_icon, deck_label) = if self.lyrics_deck_collapsed {
            ("icons/chevron-right.svg", "展开听歌台")
        } else {
            ("icons/chevron-left.svg", "收起听歌台")
        };
        let origin = self.lyrics.origin.as_ref().map_or_else(
            || "选择歌词：预览逐字或逐行版本，再确认使用".to_string(),
            |origin| {
                format!(
                    "歌词版本 · 正在使用{}{}歌词",
                    origin.source.label(),
                    self.lyrics.format_label()
                )
            },
        );
        // 静止一会儿后淡出，鼠标在歌词页内移动即回来；浮层打开或指针停在列上时保持显示。
        let rail_shown = motion::lyrics_rail_fade(
            self.lyrics_rail_awake || self.lyrics_picker.open || self.lyrics_settings_open,
            window,
            cx,
        );
        let rail_slide = motion::lyrics_rail_slide(rail_shown, cx);
        let rail = v_flex()
            .id("lyrics-rail")
            .test_support()
            .absolute()
            .top_0()
            .bottom_0()
            // 隐藏时向左滑出歌词区（歌词区裁剪溢出），显示时从左缘滑回；同时淡出，不留残影。
            .left(px(
                LYRICS_RAIL_INSET - rail_slide * (LYRICS_RAIL_INSET + LYRICS_RAIL_WIDTH + 8.0)
            ))
            .justify_center()
            .opacity(rail_shown)
            .child(
                v_flex()
                    .id("lyrics-rail-tools")
                    .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                        this.lyrics_rail_hovered = *hovered;
                        if !*hovered {
                            this.wake_lyrics_rail(window, cx);
                        }
                    }))
                    .p(px(LYRICS_RAIL_PAD))
                    .gap(px(4.0))
                    .items_center()
                    .rounded(px(LYRICS_RAIL_PAD + 17.0))
                    .bg(lp.hover)
                    .border_1()
                    .border_color(lp.hover)
                    .child(
                        button(
                            "lyrics-versions",
                            "icons/list-music.svg",
                            16.0,
                            self.lyrics_picker.open,
                            cx,
                        )
                        .accessibility_label("歌词版本")
                        .tooltip(origin)
                        .toggled(self.lyrics_picker.open)
                        .disabled(!searchable)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_lyric_picker(window, cx);
                        })),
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
                        .tooltip("歌词设置：时间偏移、翻译与音译")
                        .toggled(self.lyrics_settings_open)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let open = !this.lyrics_settings_open;
                            // 设置与歌词版本两个浮层互斥。
                            this.close_menus();
                            this.lyrics_settings_open = open;
                            window.focus(&this.focus, cx);
                            cx.notify();
                        })),
                    )
                    .when(has_translation, |rail| {
                        rail.child(
                            quick(
                                "lyrics-translation-quick",
                                "译",
                                "翻译",
                                self.lyrics_translation,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_translation = !this.lyrics_translation;
                                cx.notify();
                            })),
                        )
                    })
                    .when(has_romanization, |rail| {
                        rail.child(
                            quick(
                                "lyrics-romanization-quick",
                                "音",
                                "音译",
                                self.lyrics_romanization,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_romanization = !this.lyrics_romanization;
                                cx.notify();
                            })),
                        )
                    })
                    .child(div().w(px(18.0)).h(px(1.0)).my(px(3.0)).bg(lp.selection))
                    .child(
                        button("toggle-lyrics-deck", deck_icon, 18.0, false, cx)
                            .accessibility_label(deck_label)
                            .tooltip(deck_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.lyrics_deck_collapsed = !this.lyrics_deck_collapsed;
                                if this.lyrics_deck_collapsed {
                                    this.queue_clear_confirm = false;
                                }
                                this.wake_lyrics_rail(window, cx);
                                cx.notify();
                            })),
                    ),
            );
        v_flex()
            .id("lyrics-view")
            .test_support()
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, window, cx| {
                this.wake_lyrics_rail(window, cx);
            }))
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
                    // 左侧给工具列留位，窄窗口下歌词也不会压到按钮。
                    .pl(px(gutter.max(LYRICS_FLYOUT_LEFT)))
                    .pr(px(gutter))
                    .pb(px(20.0))
                    .items_center()
                    .child(v_flex().w_full().max_w(px(880.0)).flex_1().min_h_0().child(
                        ui::with_palette(lp.frosted.then_some(lp), || self.lyrics_panel(cx)),
                    )),
            )
            .children(fades)
            .child(rail)
            .children(self.lyric_picker(window, cx))
            .children(self.lyric_settings(window, cx))
            .into_any_element()
    }

    /// 歌词背景：曲目色压暗作底，封面模糊图换歌时淡入，再叠上下加深的遮罩保证白字可读。
    /// 减少透明度时只保留实色底，不加载模糊图。
    fn lyrics_backdrop(&self, cx: &mut Context<Self>) -> AnyElement {
        let (base, image, top, bottom) = self.lyrics_backdrop_layers(cx);
        let url = self
            .current_track()
            .and_then(|track| track.cover_url.clone());
        let black: Hsla = rgb(0x000000).into();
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

    /// 歌词背景的组成：压暗的曲目色、模糊封面（减少透明度或未取到时为空）、遮罩上下两端的不透明度。
    fn lyrics_backdrop_layers(
        &self,
        cx: &mut Context<Self>,
    ) -> (Hsla, Option<Arc<RenderImage>>, f32, f32) {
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
        let (top, bottom) = if p.contrast {
            (0.50, 0.66)
        } else {
            (0.30, 0.48)
        };
        (base, image, top, bottom)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn partial_pages_preserve_existing_cards_and_complete_refresh_invalidates_filter() {
        let card = |title: &str| super::providers::UserPlaylist {
            title: title.into(),
            id: title.into(),
            creator: String::new(),
            cover_url: None,
            count: None,
            subscribed: false,
        };
        let mut shelf = super::LibraryShelf::loaded(super::OnlineSource::Qq, 1, vec![]);
        let matches = |shelf: &super::LibraryShelf| {
            shelf
                .filter
                .matches(
                    &shelf.playlists,
                    "旧".into(),
                    false,
                    |_| true,
                    |item, needle| item.title.contains(needle),
                )
                .indices
        };
        shelf.apply_pages(vec![card("旧歌单")], false, Some("分页失败".into()));
        assert_eq!(shelf.playlists.len(), 1);
        shelf.apply_pages(vec![card("旧歌单")], true, None);
        let cached = matches(&shelf);
        assert_eq!(cached.as_slice(), &[0]);
        shelf.apply_pages(vec![card("新歌单")], false, Some("刷新失败".into()));
        assert!(shelf.limited);
        assert_eq!(shelf.error.as_deref(), Some("刷新失败"));
        assert_eq!(shelf.playlists[0].title, "旧歌单");
        assert!(super::Rc::ptr_eq(&cached, &matches(&shelf)));
        shelf.apply_pages(vec![card("新歌单")], false, None);
        assert!(matches(&shelf).is_empty());
        assert!(!shelf.limited && shelf.error.is_none());
    }
}
