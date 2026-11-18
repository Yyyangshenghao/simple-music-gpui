//! 共享主题与基础控件：深浅两套语义色、Liquid Glass 风格近似的功能层表面、
//! 系统辅助偏好（减少动态/透明度、增强对比度）及按钮、滑块等交互反馈。
//! 数值为 DESIGN.md 的初始建议，未经真实窗口校准；组件只引用这里的语义变量。
use crate::control::Control;
use crate::motion::{self, MotionExt, Swap};
use gpui_kit::component::{Icon, Theme, ThemeMode, h_flex};
use gpui_kit::{prelude::*, *};
use std::borrow::Cow;

// 默认资源仅含基础控件图标，额外图标按需打包，避免嵌入整个图标库。
gpui_kit::assets::icon_assets!(
    MusicIcons,
    [
        Bookmark,
        CalendarDays,
        CirclePlus,
        Clock3,
        Compass,
        Disc3,
        GripVertical,
        KeyRound,
        ListEnd,
        ListX,
        ListMusic,
        ListPlus,
        ListStart,
        LocateFixed,
        MicVocal,
        QrCode,
        RefreshCw,
        Smartphone,
        Music,
        Radio,
        Repeat,
        Repeat1,
        Shuffle,
        Volume1,
        Volume2,
        VolumeX,
        X
    ]
);

pub struct Assets;

// 随程序嵌入的界面资源；来源见 assets/README.md。
const EMBEDDED: &[(&str, &[u8])] = &[
    (
        "branding/netease.svg",
        include_bytes!("../assets/branding/netease.svg"),
    ),
    (
        "branding/qq.svg",
        include_bytes!("../assets/branding/qq.svg"),
    ),
    (
        "glyphs/play.svg",
        include_bytes!("../assets/glyphs/play.svg"),
    ),
    (
        "glyphs/pause.svg",
        include_bytes!("../assets/glyphs/pause.svg"),
    ),
    (
        "glyphs/forward.svg",
        include_bytes!("../assets/glyphs/forward.svg"),
    ),
    (
        "glyphs/backward.svg",
        include_bytes!("../assets/glyphs/backward.svg"),
    ),
    (
        "interface/heart.svg",
        include_bytes!("../assets/interface/heart.svg"),
    ),
    (
        "interface/heart-filled.svg",
        include_bytes!("../assets/interface/heart-filled.svg"),
    ),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, data)) = EMBEDDED.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(data)));
        }
        if let Some(data) = MusicIcons.load(path)? {
            return Ok(Some(data));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(MusicIcons.list(path)?);
        paths.extend(
            EMBEDDED
                .iter()
                .map(|(name, _)| *name)
                .filter(|name| name.starts_with(path))
                .map(SharedString::from),
        );
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

// 平台色只用于来源标识，不参与交互强调色。
pub const NETEASE: u32 = 0xe5413a;
pub const QQ: u32 = 0x1ec261;

/// 一套外观下的语义色。深浅外观分别定义，不机械反色；`solid` 为减少透明度/增强对比度的实色降级。
#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub solid: bool,
    pub contrast: bool,
    /// 听歌台卡片底：浮在内容画布上的玻璃卡片，实色降级时不透明。
    pub deck: Hsla,
    /// 内容表面：列表、歌词与表单使用的稳定底色。
    pub content: Hsla,
    /// 内容内的次级填充：封面占位、输入框与次级按钮。
    pub fill: Hsla,
    /// 导航与播放控制的玻璃功能层。
    pub glass: Hsla,
    pub glass_edge: Hsla,
    pub glass_highlight: Hsla,
    /// 菜单、提示等临时浮层：比玻璃层更实，保证复杂文字可读。
    pub popover: Hsla,
    pub shadow: Hsla,
    pub separator: Hsla,
    pub text: Hsla,
    pub secondary: Hsla,
    /// 仅用于装饰或占位，不承载操作信息。
    pub tertiary: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_pressed: Hsla,
    pub on_accent: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub selection: Hsla,
    pub slider_track: Hsla,
    pub slider_fill: Hsla,
    pub like: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    /// 封面上的文字衬底。
    pub scrim: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgba(hex).into()
}

impl Palette {
    pub fn new(dark: bool, solid: bool, contrast: bool) -> Self {
        let solid = solid || contrast;
        if dark {
            Self {
                dark,
                solid,
                contrast,
                deck: c(if solid { 0x2a2a2dff } else { 0x2c2c318c }),
                content: c(0x1c1c1eff),
                fill: c(if solid { 0x2c2c2eff } else { 0xffffff12 }),
                glass: c(if solid { 0x2c2c2fff } else { 0x2a2a2ed1 }),
                glass_edge: c(if contrast { 0xffffff66 } else { 0xffffff1c }),
                glass_highlight: c(if solid { 0xffffff14 } else { 0xffffff2e }),
                popover: c(if solid { 0x2c2c2fff } else { 0x2c2c30f5 }),
                shadow: c(0x00000073),
                separator: c(if contrast { 0xffffff47 } else { 0xffffff17 }),
                text: c(0xf5f5f7ff),
                secondary: c(if contrast { 0xebebf5d9 } else { 0xebebf5a3 }),
                tertiary: c(if contrast { 0xebebf599 } else { 0xebebf55c }),
                // 强调色为黑白单色，与旧版 Simple Music 及听歌台的白色播放键一致；颜色留给封面与平台标识。
                accent: c(if contrast { 0xffffffff } else { 0xf2f2f4ff }),
                accent_hover: c(0xe2e2e6ff),
                accent_pressed: c(0xcdcdd3ff),
                on_accent: c(0x111113ff),
                hover: c(0xffffff0f),
                pressed: c(0xffffff1c),
                selection: c(if contrast { 0xffffff2e } else { 0xffffff1a }),
                slider_track: c(if contrast { 0xffffff47 } else { 0xffffff29 }),
                slider_fill: c(0xffffffd9),
                like: c(0xff375fff),
                warning: c(0xff9f0aff),
                error: c(0xff6961ff),
                scrim: c(0x0000008c),
            }
        } else {
            Self {
                dark,
                solid,
                contrast,
                deck: c(if solid { 0xf0f0f3ff } else { 0xf4f4f7a6 }),
                content: c(0xffffffff),
                fill: c(if solid { 0xf2f2f5ff } else { 0x0000000d }),
                glass: c(if solid { 0xf7f7f9ff } else { 0xfcfcfdd6 }),
                glass_edge: c(if contrast { 0x0000004d } else { 0x00000014 }),
                glass_highlight: c(0xffffffe6),
                popover: c(if solid { 0xfafafbff } else { 0xfcfcfdf7 }),
                shadow: c(0x0000002e),
                separator: c(if contrast { 0x3c3c434d } else { 0x3c3c4324 }),
                text: c(0x1d1d1fff),
                secondary: c(if contrast { 0x3c3c43e6 } else { 0x3c3c43ad }),
                tertiary: c(if contrast { 0x3c3c43a6 } else { 0x3c3c435c }),
                accent: c(if contrast { 0x000000ff } else { 0x1d1d1fff }),
                accent_hover: c(0x38383bff),
                accent_pressed: c(0x000000ff),
                on_accent: c(0xffffffff),
                hover: c(0x0000000b),
                pressed: c(0x00000017),
                selection: c(if contrast { 0x0000001f } else { 0x00000013 }),
                slider_track: c(if contrast { 0x0000003d } else { 0x0000001f }),
                slider_fill: c(0x000000b3),
                like: c(0xff2d55ff),
                warning: c(0xc26a00ff),
                error: c(0xd70015ff),
                scrim: c(0x00000073),
            }
        }
    }
}

/// 当前外观与辅助偏好，按窗口外观变化和激活时同步。
struct Appearance(Palette);

impl Global for Appearance {}

thread_local! {
    /// 构建某个子树期间临时替换的语义色，见 [`with_palette`]。
    static OVERRIDE: std::cell::Cell<Option<Palette>> = const { std::cell::Cell::new(None) };
}

/// 在 `build` 期间让 [`palette`] 返回 `scoped`（为空时不替换），结束后恢复。
/// 元素颜色在构建时取值，因此可用于让一块区域整体换用另一套语义色，例如歌词态的听歌台。
pub fn with_palette<R>(scoped: Option<Palette>, build: impl FnOnce() -> R) -> R {
    let Some(scoped) = scoped else {
        return build();
    };
    /// 离开作用域即恢复，构建中途 panic 也不会把替换色留给后续渲染。
    struct Restore(Option<Palette>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.set(self.0);
        }
    }
    let _restore = Restore(OVERRIDE.replace(Some(scoped)));
    build()
}

pub fn palette(cx: &App) -> Palette {
    if let Some(scoped) = OVERRIDE.get() {
        return scoped;
    }
    cx.try_global::<Appearance>().map_or_else(
        || Palette::new(true, false, false),
        |appearance| appearance.0,
    )
}

/// 系统辅助偏好。macOS 读取“辅助功能 → 显示”的开关；读不到时为关闭。
/// 环境变量 `SIMPLE_MUSIC_REDUCE_MOTION`、`SIMPLE_MUSIC_REDUCE_TRANSPARENCY`、
/// `SIMPLE_MUSIC_INCREASE_CONTRAST` 设为 1 时作为手动保守模式，只能加强、不能关闭系统偏好；
/// `SIMPLE_MUSIC_APPEARANCE=light|dark` 用于固定外观检查。
#[derive(Clone, Copy, Default)]
struct Preferences {
    reduce_motion: bool,
    reduce_transparency: bool,
    increase_contrast: bool,
}

impl Preferences {
    fn read() -> Self {
        let forced = |name: &str| std::env::var(name).is_ok_and(|value| value == "1");
        let system = system_preferences();
        Self {
            reduce_motion: system.reduce_motion || forced("SIMPLE_MUSIC_REDUCE_MOTION"),
            reduce_transparency: system.reduce_transparency
                || forced("SIMPLE_MUSIC_REDUCE_TRANSPARENCY"),
            increase_contrast: system.increase_contrast || forced("SIMPLE_MUSIC_INCREASE_CONTRAST"),
        }
    }
}

#[cfg(target_os = "macos")]
fn system_preferences() -> Preferences {
    use std::ffi::{c_char, c_void};
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFPreferencesGetAppBooleanValue(
            key: *const c_void,
            application: *const c_void,
            valid: *mut u8,
        ) -> u8;
        fn CFRelease(object: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: 字符串均为以 NUL 结尾的静态常量；创建的 CFString 在本函数内释放。
    unsafe {
        let domain = CFStringCreateWithCString(
            std::ptr::null(),
            c"com.apple.universalaccess".as_ptr(),
            UTF8,
        );
        if domain.is_null() {
            return Preferences::default();
        }
        let read = |key: &std::ffi::CStr| {
            let key = CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), UTF8);
            if key.is_null() {
                return false;
            }
            let mut valid = 0u8;
            let value = CFPreferencesGetAppBooleanValue(key, domain, &mut valid);
            CFRelease(key);
            valid != 0 && value != 0
        };
        let preferences = Preferences {
            reduce_motion: read(c"reduceMotion"),
            reduce_transparency: read(c"reduceTransparency"),
            increase_contrast: read(c"increaseContrast"),
        };
        CFRelease(domain);
        preferences
    }
}

#[cfg(not(target_os = "macos"))]
fn system_preferences() -> Preferences {
    Preferences::default()
}

/// 按窗口外观与辅助偏好更新全局语义色、组件主题及减少动态。
/// 窗口整面由应用自绘（内容画布与浮动听歌台），不再请求系统窗口模糊。
pub fn sync_appearance(window: &mut Window, cx: &mut App) {
    let preferences = Preferences::read();
    let dark = match std::env::var("SIMPLE_MUSIC_APPEARANCE").as_deref() {
        Ok("light") => false,
        Ok("dark") => true,
        _ => matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    };
    let next = Palette::new(
        dark,
        preferences.reduce_transparency,
        preferences.increase_contrast,
    );
    cx.set_reduce_motion(preferences.reduce_motion);
    window.set_background_appearance(WindowBackgroundAppearance::Opaque);
    if cx.try_global::<Appearance>().map(|current| current.0) == Some(next) {
        return;
    }
    cx.set_global(Appearance(next));
    apply_component_theme(&next, cx);
    cx.refresh_windows();
}

/// 首个窗口创建前的默认主题；窗口出现后由 `sync_appearance` 换成真实外观。
pub fn init_theme(cx: &mut App) {
    let palette = Palette::new(true, false, false);
    cx.set_global(Appearance(palette));
    apply_component_theme(&palette, cx);
}

fn apply_component_theme(p: &Palette, cx: &mut App) {
    Theme::change(
        if p.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let p = *p;
    Theme::update(cx, |theme| {
        theme.background = p.content;
        theme.foreground = p.text;
        theme.primary = p.accent;
        theme.primary_foreground = p.on_accent;
        theme.primary_hover = p.accent_hover;
        theme.primary_active = p.accent_pressed;
        theme.button_primary = p.accent;
        theme.button_primary_foreground = p.on_accent;
        theme.button_primary_hover = p.accent_hover;
        theme.button_primary_active = p.accent_pressed;
        theme.secondary = p.fill;
        theme.secondary_foreground = p.text;
        theme.secondary_hover = p.fill.blend(p.hover);
        theme.secondary_active = p.fill.blend(p.pressed);
        theme.muted = p.fill;
        theme.muted_foreground = p.secondary;
        theme.accent = p.hover;
        theme.accent_foreground = p.text;
        theme.popover = p.popover;
        theme.popover_foreground = p.text;
        theme.border = p.separator;
        theme.input = p.separator;
        theme.ring = p.accent;
        theme.caret = p.accent;
        theme.selection = p.accent.opacity(0.32);
        theme.list_hover = p.hover;
        theme.list_active = p.selection;
        theme.slider_bar = p.slider_track;
        theme.slider_thumb = p.slider_fill;
        theme.radius = px(8.0);
    });
}

// 返回本地时区的（日, 时）；取不到时区时按 UTC。
pub fn local_day_hour(secs: u64) -> (u32, u32) {
    let (_, day, _, hour) = local_calendar(secs);
    (day, hour)
}

/// 页头日期，例如“11月11日 周三”。
pub fn local_date_label(secs: u64) -> String {
    let (month, day, weekday, _) = local_calendar(secs);
    let weekday = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][weekday as usize % 7];
    format!("{month}月{day}日 {weekday}")
}

/// 本地时区的（月、日、星期、时）；星期 0 为周日。
fn local_calendar(secs: u64) -> (u32, u32, u32, u32) {
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: std::ffi::c_long,
            zone: *const std::ffi::c_char,
        }
        unsafe extern "C" {
            fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let time = secs as i64;
        let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
        // SAFETY: localtime_r 只写入调用方提供的结构体，返回空指针表示失败。
        if !unsafe { localtime_r(&time, tm.as_mut_ptr()) }.is_null() {
            let tm = unsafe { tm.assume_init() };
            return (
                tm.mon as u32 + 1,
                tm.mday as u32,
                tm.wday as u32,
                tm.hour as u32,
            );
        }
    }
    let days = secs / 86_400;
    // 1970-01-01 起的公历日（Howard Hinnant 算法），仅作回退。
    let z = days as i64 + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    (
        (if mp < 10 { mp + 3 } else { mp - 9 }) as u32,
        (doy - (153 * mp + 2) / 5 + 1) as u32,
        // 1970-01-01 是周四。
        ((days + 4) % 7) as u32,
        ((secs % 86_400) / 3600) as u32,
    )
}

pub fn greeting(hour: u32) -> &'static str {
    match hour {
        0..=4 => "夜深了",
        5..=11 => "早上好",
        12..=17 => "下午好",
        _ => "晚上好",
    }
}

pub fn icon(name: &'static str) -> Icon {
    Icon::default().path(name)
}

/// 单色图形；颜色随 `text_color`，不受按钮固定图标尺寸限制。
pub fn glyph(name: impl Into<SharedString>, size: f32) -> Icon {
    // 原始 Svg 只绘制显式 text_color；Icon 在渲染时补入继承色，才能跟随按钮前景淡变。
    Icon::default().path(name).size(px(size)).flex_shrink_0()
}

/// 图标按钮：命中区与图形分开，状态反馈由 `Control` 负责；`active` 表示持续的打开/开启状态。
/// 图形继承按钮前景，提亮与状态层共用悬停节奏。
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    active: bool,
    cx: &App,
) -> Control {
    icon_button_with(id, icon, icon_size, hit, active, None, Swap::None, cx)
}

/// 叠在歌词沉浸背景上的图标按钮：不随浅色外观变暗，始终使用白色图形与白色状态层。
pub fn immersive_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    active: bool,
    cx: &App,
) -> Control {
    let p = lyrics_palette(palette(cx));
    let (rest, hover) = if active {
        (p.text, p.text)
    } else {
        (p.secondary, p.text)
    };
    Control::new(id, cx)
        .surface(p.hover, p.pressed)
        .foreground(rest)
        .hover_foreground(hover)
        .when(active, |button| button.bg(p.selection))
        .p_0()
        .size(px(hit))
        .rounded(px(hit / 2.0))
        .child(glyph(icon, icon_size))
}

/// 歌词页语义色：背景是压暗的模糊封面，深浅外观都用浅色文字；保留减少透明度与增强对比度。
pub fn lyrics_palette(p: Palette) -> Palette {
    let mut lyrics = Palette::new(true, p.solid, p.contrast);
    lyrics.text = c(0xffffffff);
    lyrics.secondary = c(if p.contrast { 0xffffffd9 } else { 0xffffffa6 });
    lyrics.hover = c(0xffffff14);
    lyrics.pressed = c(0xffffff24);
    lyrics.selection = c(0xffffff26);
    lyrics
}

/// 歌词态听歌台的语义色：与歌词页同为深色，卡片退成叠在模糊封面上的薄玻璃；实色降级保持不透明。
pub fn lyrics_deck_palette(p: Palette) -> Palette {
    let mut deck = Palette::new(true, p.solid, p.contrast);
    if !deck.solid {
        deck.deck = c(0x1c1c1e66);
        deck.separator = c(0xffffff1f);
    }
    deck
}

/// 带固定图标色的图标按钮，例如已喜欢的红心；`tint` 为空时与普通图标按钮一致。
pub fn tinted_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    tint: Option<Hsla>,
    cx: &App,
) -> Control {
    icon_button_with(id, icon, icon_size, hit, false, tint, Swap::None, cx)
}

/// 图标会随状态替换的按钮：替换时按 `swap` 进场，其余与普通/着色图标按钮一致。
#[allow(clippy::too_many_arguments)]
pub fn swap_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    active: bool,
    tint: Option<Hsla>,
    swap: Swap,
    cx: &App,
) -> Control {
    icon_button_with(id, icon, icon_size, hit, active, tint, swap, cx)
}

#[allow(clippy::too_many_arguments)]
fn icon_button_with(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    active: bool,
    tint: Option<Hsla>,
    swap: Swap,
    cx: &App,
) -> Control {
    let p = palette(cx);
    let (rest, hover) = match tint {
        Some(tint) => (tint, tint),
        None if active => (p.accent, p.accent),
        None => (p.secondary, p.text),
    };
    Control::new(id, cx)
        .foreground(rest)
        .hover_foreground(hover)
        .when(active, |button| button.bg(p.selection))
        .p_0()
        .size(px(hit))
        .rounded(px(8.0))
        .child(motion::swap_glyph(glyph(icon, icon_size), swap))
}

/// 文字按钮：`prominent` 为页面主操作（强调色），否则为次级填充按钮。圆角矩形，不做成胶囊。
pub fn push_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    prominent: bool,
    cx: &App,
) -> Control {
    let p = palette(cx);
    let (rest, foreground, hover, pressed) = if prominent {
        (
            p.accent,
            p.on_accent,
            on_filled(p.on_accent, 0.12),
            on_filled(p.on_accent, 0.24),
        )
    } else {
        (p.fill, p.text, p.hover, p.pressed)
    };
    Control::new(id, cx)
        .surface(hover, pressed)
        .foreground(foreground)
        .bg(rest)
        .h(px(30.0))
        .px(px(14.0))
        .rounded(px(8.0))
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .label(label.into())
}

/// 实心按钮上的状态层颜色：与前景同色，亮暗外观都能看出变化。
pub fn on_filled(foreground: Hsla, amount: f32) -> Hsla {
    foreground.opacity(amount)
}

/// 分段控件的选中指示器：滑到当前项；没有选中项时隐藏。
pub fn segment_indicator(
    id: &'static str,
    left: f32,
    width: f32,
    radius: Pixels,
    visible: bool,
    p: &Palette,
) -> impl IntoElement + use<> {
    div()
        .absolute()
        .top(px(2.0))
        .bottom(px(2.0))
        .w(px(width))
        .rounded(radius)
        .bg(if p.dark {
            rgba(0xffffff24).into()
        } else {
            p.content
        })
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), p.shadow.opacity(0.5)).blur_radius(px(3.0)),
        ])
        .when(!visible, |indicator| indicator.opacity(0.0))
        .slide_to(id, left, |indicator, left| indicator.left(px(2.0 + left)))
}

/// 内容区分段控件的一段；选中由 `segmented` 的滑动指示器表达，已选项的悬停蒙层减半。
pub fn segment(
    id: impl Into<ElementId>,
    label: &'static str,
    selected: bool,
    width: f32,
    cx: &App,
) -> Control {
    let p = palette(cx);
    Control::new(id, cx)
        .when(selected, |item| {
            item.surface(p.hover.opacity(0.5), p.pressed)
        })
        .foreground(if selected { p.text } else { p.secondary })
        .hover_foreground(p.text)
        .w(px(width))
        .h(px(SEGMENT_HEIGHT))
        .rounded(px(6.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .child(label),
        )
        .accessibility_label(label)
        .toggled(selected)
}

pub const SEGMENT_HEIGHT: f32 = 26.0;

/// 内容区统一的分段容器：填充底、圆角 8，各段等宽紧排，指示器滑到选中项。
/// 工具栏导航另用玻璃容器，那是功能层与内容层的区别。
pub fn segmented(
    indicator: &'static str,
    selected: Option<usize>,
    width: f32,
    items: Vec<Control>,
    p: &Palette,
) -> Div {
    h_flex()
        .relative()
        .flex_shrink_0()
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(p.fill)
        .child(segment_indicator(
            indicator,
            selected.unwrap_or(0) as f32 * width,
            width,
            px(6.0),
            selected.is_some(),
            p,
        ))
        .children(items)
}

/// 玻璃功能层：半透明底、顶部高光、细边与柔和悬浮阴影。GPUI 不能模糊窗口内的内容，
/// 这里是“Liquid Glass 风格近似”，实色降级时底色不透明、只保留边界与阴影。
pub fn glass<E: Styled>(element: E, p: &Palette, radius: f32) -> E {
    element
        .rounded(px(radius))
        .bg(p.glass)
        .border_1()
        .border_color(p.glass_edge)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), p.glass_highlight).inset(),
            BoxShadow::new(px(0.0), px(1.0), p.shadow.opacity(0.4)).blur_radius(px(2.0)),
            BoxShadow::new(px(0.0), px(12.0), p.shadow)
                .blur_radius(px(32.0))
                .spread_radius(px(-10.0)),
        ])
}

/// 播放控制的材质原型，单独加深滑轨并提高时间文字对比度。
pub(crate) fn playback_palette(mut p: Palette) -> Palette {
    if !p.solid {
        p.glass = c(if p.dark { 0x25252aeb } else { 0xf9f9fbe6 });
    }
    p.secondary = p.text;
    p.slider_track = c(if p.dark { 0x858590ff } else { 0x787880ff });
    p.slider_fill = p.text;
    p
}

pub(crate) fn playback_glass(p: &Palette) -> Div {
    glass(
        div()
            .absolute()
            .top(px(-4.0))
            .bottom(px(-4.0))
            .left(px(-6.0))
            .right(px(-6.0)),
        p,
        14.0,
    )
}

/// 菜单与提示浮层：与玻璃层同一高光方向，底色更实。
pub fn popover<E: Styled>(element: E, p: &Palette) -> E {
    element
        .rounded(px(12.0))
        .bg(p.popover)
        .border_1()
        .border_color(p.glass_edge)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), p.glass_highlight).inset(),
            BoxShadow::new(px(0.0), px(10.0), p.shadow)
                .blur_radius(px(28.0))
                .spread_radius(px(-6.0)),
        ])
}

// 复用 GPUI 的滑块状态、拖动与可访问语义：常态 4px 细轨，悬停平滑加粗到 6px 并显出滑点，
// 命中区固定 20px 高，悬停不改变布局。`engaged` 表示正在拖动：指针移出滑块时仍保持
// 加粗与滑点，避免拖到一半控件“消失”；按下滑点时略微放大，确认已抓住。
pub fn slider(
    state: &Entity<gpui_kit::component::slider::SliderState>,
    disabled: bool,
    engaged: bool,
    label: &'static str,
    group: &'static str,
    p: &Palette,
    _cx: &App,
) -> impl IntoElement {
    MusicSlider {
        state: state.clone(),
        disabled,
        engaged,
        label,
        group,
        palette: *p,
    }
}

#[derive(IntoElement)]
struct MusicSlider {
    state: Entity<gpui_kit::component::slider::SliderState>,
    disabled: bool,
    engaged: bool,
    label: &'static str,
    group: &'static str,
    palette: Palette,
}

impl RenderOnce for MusicSlider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            state,
            disabled,
            engaged,
            label,
            group,
            palette: p,
        } = self;
        let state = &state;
        let hover =
            window.use_keyed_state((ElementId::Name(group.into()), "hover"), cx, |_, _| false);
        let pressed =
            window.use_keyed_state((ElementId::Name(group.into()), "pressed"), cx, |_, _| false);
        if disabled {
            pressed.update(cx, |pressed, _| *pressed = false);
        }
        let hovered = !disabled && *hover.read(cx);
        let engaged = (engaged || *pressed.read(cx)) && !disabled;
        let release = pressed.clone();
        use gpui_kit::base::slider::{Slider, SliderIndicator, SliderThumb, SliderTrack};
        let percentage = state.read(cx).percentage().end;
        div()
            .id(group)
            .relative()
            .capture_any_mouse_down(move |event, _, cx| {
                if event.button == MouseButton::Left && !disabled {
                    pressed.update(cx, |pressed, cx| {
                        *pressed = true;
                        cx.notify();
                    });
                }
            })
            .on_hover(move |entered, _, cx| {
                hover.update(cx, |hovered, cx| {
                    if *hovered != *entered {
                        *hovered = *entered;
                        cx.notify();
                    }
                });
            })
            .w_full()
            .h(px(20.0))
            .when(disabled, |slider| slider.opacity(0.45))
            // 在捕获阶段清除按住状态，滑点内部停止冒泡或移出后松开也能恢复。
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let release = release.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                release.update(cx, |pressed, cx| {
                                    if *pressed {
                                        *pressed = false;
                                        cx.notify();
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                Slider::new(state)
                    .axis(Axis::Horizontal)
                    .disabled(disabled)
                    .accessibility_label(label)
                    .flex()
                    .items_center()
                    .w_full()
                    .h(px(20.0))
                    .child(
                        SliderTrack::new(state)
                            .axis(Axis::Horizontal)
                            .disabled(disabled)
                            .flex()
                            .items_center()
                            .h(px(20.0))
                            .w_full()
                            .child(
                                SliderIndicator::new(state)
                                    .relative()
                                    .w_full()
                                    .rounded_full()
                                    .bg(p.slider_track)
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top_0()
                                            .h_full()
                                            .w(relative(percentage))
                                            .rounded_full()
                                            .bg(p.slider_fill),
                                    )
                                    .child(
                                        SliderThumb::new(state)
                                            .axis(Axis::Horizontal)
                                            .disabled(disabled)
                                            .absolute()
                                            .left(relative(percentage))
                                            .ml(px(-6.0))
                                            .top(relative(0.5))
                                            .mt(px(-6.0))
                                            .size(px(12.0))
                                            .rounded_full()
                                            .bg(c(0xffffffff))
                                            .shadow(vec![
                                                BoxShadow::new(px(0.0), px(1.0), c(0x00000040))
                                                    .blur_radius(px(3.0)),
                                            ])
                                            .when(engaged, |thumb| {
                                                thumb.size(px(14.0)).ml(px(-7.0)).mt(px(-7.0))
                                            })
                                            .hover_motion(
                                                (ElementId::Name(group.into()), "thumb"),
                                                hovered || engaged,
                                                |thumb, amount| thumb.opacity(amount),
                                            ),
                                    )
                                    .hover_motion(
                                        (ElementId::Name(group.into()), "track"),
                                        hovered || engaged,
                                        |track, amount| track.h(px(4.0 + 2.0 * amount)),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::Assets;
    use gpui_kit::component::slider::SliderState;
    use gpui_kit::test::{TestEventExt, TestWindowExt};
    use gpui_kit::{
        AppContext, AssetSource, Context, Entity, IntoElement, ParentElement, Render, Styled,
        TestAppContext, Window, WindowOptions, div, point, px,
    };

    struct SliderFixture {
        state: Entity<SliderState>,
        disabled: bool,
    }

    impl Render for SliderFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().p(px(24.0)).w(px(400.0)).child(super::slider(
                &self.state,
                self.disabled,
                false,
                "滑块回归",
                "slider-regression",
                &super::palette(cx),
                cx,
            ))
        }
    }

    #[gpui_kit::test]
    fn thin_slider_maps_click_and_drag_to_the_visible_track(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| SliderFixture {
                    state: cx.new(|_| SliderState::new().default_value(20.0)),
                    disabled: false,
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let track = window.find("slider-bar-container").bounds();
            window.hover("slider-bar-container", cx);
            let thumb = window.find(("slider-thumb", 0u32)).bounds();
            window.pointer_down(thumb.center(), gpui_kit::MouseButton::Left, cx);
            window.pointer_move(
                point(
                    track.origin.x + track.size.width * 0.8,
                    track.origin.y - px(20.0),
                ),
                Some(gpui_kit::MouseButton::Left),
                cx,
            );
            assert_eq!(
                window.find(("slider-thumb", 0u32)).bounds().size.height,
                px(14.0),
                "拖出轨道时保持抓住反馈"
            );
            assert_eq!(
                window.find("slider-bar-container").bounds(),
                track,
                "悬停与拖动不改变命中区"
            );
            window.pointer_up(
                point(
                    track.origin.x + track.size.width * 0.8,
                    track.origin.y - px(20.0),
                ),
                gpui_kit::MouseButton::Left,
                cx,
            );
            assert_eq!(
                window.find(("slider-thumb", 0u32)).bounds().size.height,
                px(12.0),
                "区域外松开后清除按住反馈"
            );
            window.click_at(
                "slider-bar-container",
                point(track.size.width * 0.5, track.size.height * 0.5),
                cx,
            );
            assert!((view.read(cx).state.read(cx).value().end() - 50.0).abs() <= 1.0);
            window.drag(
                track.center(),
                point(track.origin.x + track.size.width * 0.8, track.center().y),
                cx,
            );
            assert!((view.read(cx).state.read(cx).value().end() - 80.0).abs() <= 1.0);
            view.update(cx, |view, _| view.disabled = true);
            window.render_frame(cx);
            window.click_at(
                "slider-bar-container",
                point(track.size.width * 0.1, track.size.height * 0.5),
                cx,
            );
            assert!((view.read(cx).state.read(cx).value().end() - 80.0).abs() <= 1.0);
        })
        .unwrap();
    }

    #[test]
    fn utc_fallback_day_and_greeting_follow_the_original_thresholds() {
        assert_eq!(super::greeting(4), "夜深了");
        assert_eq!(super::greeting(11), "早上好");
        assert_eq!(super::greeting(17), "下午好");
        assert_eq!(super::greeting(18), "晚上好");
        // 2023-11-14 22:13 UTC，周二；本地时区可能已到次日。
        let label = super::local_date_label(1_700_000_000);
        assert!(
            ["11月14日 周二", "11月15日 周三"].contains(&label.as_str()),
            "{label}"
        );
        let (day, hour) = super::local_day_hour(1_700_000_000);
        assert!((1..=31).contains(&day) && hour < 24);
    }

    #[test]
    fn scoped_palette_applies_only_inside_the_build() {
        let lyrics = super::lyrics_deck_palette(super::Palette::new(false, false, false));
        assert!(
            lyrics.dark && lyrics.deck.a < 1.0,
            "歌词态听歌台为深色薄玻璃"
        );
        let inside = super::with_palette(Some(lyrics), || super::OVERRIDE.get());
        assert!(inside == Some(lyrics));
        assert!(super::OVERRIDE.get().is_none());
        let solid = super::lyrics_deck_palette(super::Palette::new(false, true, false));
        assert_eq!(solid.deck.a, 1.0, "实色降级保持不透明");
    }

    #[test]
    fn solid_palettes_are_opaque_and_contrast_strengthens_edges() {
        for dark in [false, true] {
            let glass = super::Palette::new(dark, false, false);
            let solid = super::Palette::new(dark, true, false);
            let contrast = super::Palette::new(dark, false, true);
            assert!(glass.glass.a < 1.0 && glass.deck.a < 1.0);
            assert_eq!(solid.glass.a, 1.0);
            assert_eq!(solid.deck.a, 1.0);
            assert!(contrast.solid, "增强对比度同样使用实色表面");
            assert!(contrast.separator.a > glass.separator.a);
            assert!(contrast.secondary.a > glass.secondary.a);
        }
    }

    #[test]
    fn application_assets_include_music_and_default_control_icons() {
        for path in [
            "icons/music.svg",
            "icons/mic-vocal.svg",
            "icons/compass.svg",
            "icons/list-music.svg",
            "icons/bookmark.svg",
            "icons/clock-3.svg",
            "icons/hard-drive.svg",
            "icons/grip-vertical.svg",
            "icons/key-round.svg",
            "icons/qr-code.svg",
            "icons/refresh-cw.svg",
            "icons/smartphone.svg",
            "icons/x.svg",
            "icons/check.svg",
            "icons/chevron-right.svg",
            "icons/chevron-down.svg",
            "icons/circle-user.svg",
            "icons/volume-1.svg",
            "icons/play.svg",
            "glyphs/play.svg",
            "glyphs/pause.svg",
            "glyphs/forward.svg",
            "glyphs/backward.svg",
            "interface/heart.svg",
            "interface/heart-filled.svg",
            "branding/netease.svg",
            "branding/qq.svg",
        ] {
            assert!(Assets.load(path).unwrap().is_some(), "未打包图标：{path}");
        }
    }
}
