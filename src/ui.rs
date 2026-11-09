//! 共享主题与基础控件：深浅两套语义色、Liquid Glass 风格近似的功能层表面、
//! 系统辅助偏好（减少动态/透明度、增强对比度）及按钮、滑块等交互反馈。
//! 数值为 DESIGN.md 的初始建议，未经真实窗口校准；组件只引用这里的语义变量。
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::{Icon, Theme, ThemeMode};
use gpui_kit::{prelude::*, *};
use std::borrow::Cow;
use std::time::Duration;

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
        ListEnd,
        ListX,
        ListMusic,
        ListPlus,
        ListStart,
        LocateFixed,
        MicVocal,
        Music,
        Radio,
        Repeat,
        Repeat1,
        Shuffle,
        Volume1,
        Volume2,
        VolumeX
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
    /// 听歌台着色：叠在系统窗口模糊上；实色降级或不支持模糊时为不透明底。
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
                deck: c(if solid { 0x232326ff } else { 0x1d1d209e }),
                content: c(0x1c1c1eff),
                fill: c(0x2c2c2eff),
                glass: c(if solid { 0x2c2c2fff } else { 0x2a2a2ed1 }),
                glass_edge: c(if contrast { 0xffffff66 } else { 0xffffff1c }),
                glass_highlight: c(if solid { 0xffffff14 } else { 0xffffff2e }),
                popover: c(if solid { 0x2c2c2fff } else { 0x2c2c30f5 }),
                shadow: c(0x00000073),
                separator: c(if contrast { 0xffffff47 } else { 0xffffff17 }),
                text: c(0xf5f5f7ff),
                secondary: c(if contrast { 0xebebf5d9 } else { 0xebebf5a3 }),
                tertiary: c(if contrast { 0xebebf599 } else { 0xebebf55c }),
                accent: c(if contrast { 0x62e3d3ff } else { 0x34c3b2ff }),
                accent_hover: c(0x52d3c3ff),
                accent_pressed: c(0x24a696ff),
                on_accent: c(0x03221eff),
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
                deck: c(if solid { 0xebebeeff } else { 0xececf0a3 }),
                content: c(0xffffffff),
                fill: c(0xf2f2f5ff),
                glass: c(if solid { 0xf7f7f9ff } else { 0xfcfcfdd6 }),
                glass_edge: c(if contrast { 0x0000004d } else { 0x00000014 }),
                glass_highlight: c(0xffffffe6),
                popover: c(if solid { 0xfafafbff } else { 0xfcfcfdf7 }),
                shadow: c(0x0000002e),
                separator: c(if contrast { 0x3c3c434d } else { 0x3c3c4324 }),
                text: c(0x1d1d1fff),
                secondary: c(if contrast { 0x3c3c43e6 } else { 0x3c3c43ad }),
                tertiary: c(if contrast { 0x3c3c43a6 } else { 0x3c3c435c }),
                accent: c(if contrast { 0x065e54ff } else { 0x0b7d70ff }),
                accent_hover: c(0x0d8f80ff),
                accent_pressed: c(0x086458ff),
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

pub fn palette(cx: &App) -> Palette {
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

/// 按窗口外观与辅助偏好更新全局语义色、组件主题、减少动态及窗口背景。
/// 只有 macOS 使用系统窗口模糊（NSVisualEffectView）承托听歌台；实色降级时改回不透明窗口。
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
    window.set_background_appearance(if cfg!(target_os = "macos") && !next.solid {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    });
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
            return (tm.mday as u32, tm.hour as u32);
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
        (doy - (153 * mp + 2) / 5 + 1) as u32,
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
pub fn glyph(name: impl Into<SharedString>, size: f32) -> Svg {
    svg().path(name).size(px(size)).flex_shrink_0()
}

// 动效起点（DESIGN.md §7）：hover 往返约 160ms，菜单 160ms，面板 220ms；系统减少动态时由
// GPUI 直接呈现终态。弹簧临界阻尼，中途反向从当前值继续，不排队旧动画。
const FADE_SPRING: SpringConfig = SpringConfig::new(840.0, 58.0, 1.0);
pub const MENU_IN: Duration = Duration::from_millis(160);
pub const PANEL_IN: Duration = Duration::from_millis(220);

pub const ICON_SWAP: Duration = Duration::from_millis(180);
const POP: Duration = Duration::from_millis(320);

/// 悬停淡变：中途移出时从当前值反向，不跳变。
pub fn hover_fade(hovered: bool) -> SpringAnimation<f32> {
    SpringAnimation::new(FADE_SPRING).to(if hovered { 1.0 } else { 0.0 })
}

/// 图标替换的进场方式。`id` 随图标语义变化（如播放/暂停、喜欢/未喜欢），
/// 只有状态真正改变时才重新进场；状态不变的重绘不重播。
pub enum Swap {
    None,
    /// 交叉淡入并从 0.8 放大到原尺寸，用于播放/暂停、播放模式等图标替换。
    Fade(ElementId),
    /// 一次轻微过冲后收敛，只用于“喜欢”这类低频的确认时刻，高频按钮不用。
    Pop(ElementId),
}

/// 按 `Swap` 包装图形；减少动态时 GPUI 直接呈现终态。
pub fn swap_glyph(glyph: Svg, swap: Swap) -> AnyElement {
    match swap {
        Swap::None => glyph.into_any_element(),
        Swap::Fade(id) => glyph
            .with_animation(
                id,
                Animation::new(ICON_SWAP).with_easing(ease_out_quint()),
                |glyph, t| {
                    let scale = 0.8 + 0.2 * t;
                    glyph
                        .opacity(t)
                        .with_transformation(Transformation::scale(size(scale, scale)))
                },
            )
            .into_any_element(),
        Swap::Pop(id) => glyph
            .with_animation(id, Animation::new(POP), |glyph, t| {
                // back-out 曲线：0.6 → 约 1.12 → 1.0，单次过冲，不持续回弹。
                let k = 2.4;
                let u = t - 1.0;
                let scale = 0.6 + 0.4 * (1.0 + (k + 1.0) * u * u * u + k * u * u);
                glyph
                    .opacity((t * 3.0).min(1.0))
                    .with_transformation(Transformation::scale(size(scale, scale)))
            })
            .into_any_element(),
    }
}

/// 图标按钮：命中区与图形分开，悬停浅底、按下加深；`active` 表示持续的打开/开启状态。
/// 同名分组只作用于最近的祖先，行内重复使用不会互相影响。
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    active: bool,
    cx: &App,
) -> Button {
    icon_button_with(id, icon, icon_size, hit, active, None, Swap::None, cx)
}

/// 带固定图标色的图标按钮，例如已喜欢的红心；`tint` 为空时与普通图标按钮一致。
pub fn tinted_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<SharedString>,
    icon_size: f32,
    hit: f32,
    tint: Option<Hsla>,
    cx: &App,
) -> Button {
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
) -> Button {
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
) -> Button {
    let p = palette(cx);
    let (rest, hover) = match tint {
        Some(tint) => (tint, tint),
        None if active => (p.accent, p.accent),
        None => (p.secondary, p.text),
    };
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(if active {
                    p.selection
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(if active { p.selection } else { p.hover })
                .active(p.pressed),
        )
        .group("icon-button")
        .when(active, |button| button.bg(p.selection))
        .p_0()
        .size(px(hit))
        .rounded(px(8.0))
        .child(swap_glyph(
            glyph(icon, icon_size)
                .text_color(rest)
                .group_hover("icon-button", move |glyph| glyph.text_color(hover)),
            swap,
        ))
}

/// 文字按钮：`prominent` 为页面主操作（强调色），否则为次级填充按钮。圆角矩形，不做成胶囊。
pub fn push_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    prominent: bool,
    cx: &App,
) -> Button {
    let p = palette(cx);
    // 组件库的自定义变体常态只取 20% 底色，这里显式设置常态底色，悬停/按下仍由变体负责。
    let rest = if prominent { p.accent } else { p.fill };
    let variant = if prominent {
        ButtonCustomVariant::new(cx)
            .color(p.accent)
            .foreground(p.on_accent)
            .hover(p.accent_hover)
            .active(p.accent_pressed)
    } else {
        ButtonCustomVariant::new(cx)
            .color(p.fill)
            .foreground(p.text)
            .hover(p.fill.blend(p.hover))
            .active(p.fill.blend(p.pressed))
    };
    Button::new(id)
        .custom(variant)
        .bg(rest)
        .h(px(30.0))
        .px(px(14.0))
        .rounded(px(8.0))
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .label(label.into())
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

// 复用 GPUI 的滑块状态、拖动与可访问语义：常态 4px 细轨，悬停加粗到 6px 并显出滑点，
// 命中区固定 20px 高，悬停不改变布局。`engaged` 表示正在拖动：指针移出滑块时仍保持
// 加粗与滑点，避免拖到一半控件“消失”；按下滑点时略微放大，确认已抓住。
pub fn slider(
    state: &Entity<gpui_kit::component::slider::SliderState>,
    disabled: bool,
    engaged: bool,
    label: &'static str,
    group: &'static str,
    cx: &App,
) -> impl IntoElement {
    let engaged = engaged && !disabled;
    use gpui_kit::base::slider::{Slider, SliderIndicator, SliderThumb, SliderTrack};
    let p = palette(cx);
    let percentage = state.read(cx).percentage().end;
    div()
        .group(group)
        .w_full()
        .h(px(20.0))
        .when(disabled, |slider| slider.opacity(0.45))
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
                                .h(px(if engaged { 6.0 } else { 4.0 }))
                                .when(!disabled, |track| {
                                    track.group_hover(group, |track| track.h(px(6.0)))
                                })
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
                                        .top(px(-3.0))
                                        .size(px(12.0))
                                        .rounded_full()
                                        .bg(c(0xffffffff))
                                        .shadow(vec![
                                            BoxShadow::new(px(0.0), px(1.0), c(0x00000040))
                                                .blur_radius(px(3.0)),
                                        ])
                                        .opacity(if engaged { 1.0 } else { 0.0 })
                                        .when(engaged, |thumb| {
                                            thumb.size(px(14.0)).ml(px(-7.0)).top(px(-4.0))
                                        })
                                        .when(!disabled, |thumb| {
                                            thumb.group_hover(group, |thumb| thumb.opacity(1.0))
                                        }),
                                ),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::Assets;
    use gpui_kit::component::slider::SliderState;
    use gpui_kit::test::TestWindowExt;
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
                cx,
            ))
        }
    }

    #[gpui_kit::test]
    fn thin_slider_maps_click_and_drag_to_the_visible_track(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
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
        let (day, hour) = super::local_day_hour(1_700_000_000);
        assert!((1..=31).contains(&day) && hour < 24);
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
