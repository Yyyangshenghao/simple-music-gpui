//! 全应用动效的唯一入口：时长、曲线、弹簧参数和动画写法都在这里，组件只说“要什么效果”。
//! 底部的 `animation_code_stays_in_this_module` 测试会扫描源码，防止动画代码再次散落。
//!
//! 约定（DESIGN.md §7）：
//! - 进场用 `MotionExt` 的 `*_in`，id 变化时重播，状态不变的重绘不重播。
//! - 往返状态用 `hover_motion`、`slide_to`：弹簧中途反向从当前值继续，不排队旧动画。
//! - 需要退场的浮层用 `*_presence`：返回 `Some(进度)` 时才渲染，关闭后渲染到淡出结束。
//! - 系统“减少动态”下 GPUI 与 gpui-base 都直接呈现终态；静止后不再请求帧。
use gpui_kit::base::{Presence, Transition, transition};
use gpui_kit::component::Sizable;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::{prelude::*, *};
use std::f32::consts::PI;
use std::time::{Duration, Instant};

/// 分区依次升入时，相邻两个的起步间隔与起始下沉量。
const STAGGER: Duration = Duration::from_millis(55);
const STAGGER_RISE: f32 = 14.0;
/// 菜单、小浮层、页面内容的进场。
const MENU: Duration = Duration::from_millis(160);
/// 面板、队列展开。
const PANEL: Duration = Duration::from_millis(220);
/// 从右侧内容区左缘向右揭开歌词页。
const LYRICS_REVEAL: Duration = Duration::from_millis(260);
/// 歌词页沿原路收回，略快于展开。
const LYRICS_RETRACT: Duration = Duration::from_millis(200);
/// 歌词切句错峰弹簧（与原版 Simple Music `lyric-follow` 一致）：逐行延迟、上限与时长。
const LYRIC_FOLLOW_STEP: f32 = 34.0;
const LYRIC_FOLLOW_MAX_DELAY: f32 = 300.0;
const LYRIC_FOLLOW_DURATION: f32 = 720.0;
/// 跳转、拖动进度或远距离定位时的平滑滚动，不做错峰。
const LYRIC_SCROLL_DURATION: f32 = 420.0;
/// 与上一次切句间隔太短（拖动进度时的连续跳变）不用弹簧，避免原地抖动。
const LYRIC_NATURAL_GAP: Duration = Duration::from_millis(250);
/// 退场比进场更短，关闭不拖泥带水。
const EXIT: Duration = Duration::from_millis(120);
/// 播放/暂停等图标替换。
const SWAP: Duration = Duration::from_millis(180);
/// “喜欢”这类低频确认时刻的单次过冲。
const POP: Duration = Duration::from_millis(320);
/// 骨架屏呼吸周期。
const PULSE: Duration = Duration::from_millis(1400);
/// 主播放键：竖条与三角之间的形变。
const MORPH: Duration = Duration::from_millis(240);
/// 主播放键：按下要跟手，松开稍慢。
const PRESS_IN: Duration = Duration::from_millis(70);
const PRESS_OUT: Duration = Duration::from_millis(180);
/// 主播放键：打开音频超过一半时长才露出转圈，本地切歌不闪。
const LOADING_IN: Duration = Duration::from_millis(400);
const LOADING_OUT: Duration = Duration::from_millis(120);

/// 主播放键圆盘的缩放：悬停略大，按下略小，都不改变命中区。
const PLAY_HOVER_SCALE: f32 = 1.02;
const PLAY_PRESS_SCALE: f32 = 0.97;
/// 重点推荐卡片的特色反馈：小幅展开封面；普通列表保持稳定。
pub(crate) const FEATURED_FAN_SPREAD: f32 = 4.0;
/// 图形占圆盘直径的比例。
const PLAY_GLYPH_RATIO: f32 = 0.54;
/// 转圈占圆盘直径的比例。
const PLAY_SPINNER_RATIO: f32 = 0.36;

/// 悬停往返，约 160ms，临界阻尼。
const HOVER_SPRING: SpringConfig = SpringConfig::new(840.0, 58.0, 1.0);
/// 选择指示器滑动，约 200ms，不回弹。
const SLIDE_SPRING: SpringConfig = SpringConfig::new(520.0, 46.0, 1.0);

/// 菜单从锚点移入的距离。
const MENU_SHIFT: f32 = 6.0;
/// 回执从下方升入的距离。
const NOTICE_SHIFT: f32 = 8.0;
/// 页面切换时内容的起始不透明度：只提示变化，不让内容完全消失。
const PAGE_FLOOR: f32 = 0.5;

pub(crate) trait MotionExt: IntoElement + Styled + Sized + 'static {
    /// 页面或分区内容换了：短暂淡入，不移动布局。
    fn page_in(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(MENU).with_easing(ease_out_quint()),
            |element, t| element.opacity(PAGE_FLOOR + (1.0 - PAGE_FLOOR) * t),
        )
    }

    /// 从无到有地淡入。
    fn fade_in(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(MENU).with_easing(ease_out_quint()),
            |element, t| element.opacity(t),
        )
    }

    /// 面板级内容替换的淡入。
    fn panel_in(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(PANEL).with_easing(ease_out_quint()),
            |element, t| element.opacity(t),
        )
    }

    /// 从下方轻升入位。
    fn rise_in(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(MENU).with_easing(ease_out_quint()),
            |element, t| element.opacity(t).mb(px(-MENU_SHIFT * (1.0 - t))),
        )
    }

    /// 分区依次升入：第 `index` 个晚一拍起步，淡入并从下方 14pt 归位。
    /// 位移用相对定位，不推动相邻布局；只在进场时播放一次。
    fn stagger_in(self, id: impl Into<ElementId>, index: usize) -> AnimationElement<Self> {
        let delay = STAGGER.as_secs_f32() * index.min(6) as f32;
        let run = POP.as_secs_f32();
        let total = run + delay;
        self.with_animation(
            id,
            Animation::new(Duration::from_secs_f32(total)),
            move |element, t| {
                let local = ((t * total - delay) / run).clamp(0.0, 1.0);
                let eased = ease_out_quint()(local);
                element
                    .opacity(eased)
                    .relative()
                    .top(px(STAGGER_RISE * (1.0 - eased)))
            },
        )
    }

    /// 骨架屏呼吸；只在元素可见时运行。
    fn pulse(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(id, Animation::new(PULSE).repeat(), |element, t| {
            element.opacity(1.0 - 0.4 * (PI * t).sin())
        })
    }

    /// 悬停或其他开关状态的往返；回调收到 0～1 的当前值。
    fn hover_motion(
        self,
        id: impl Into<ElementId>,
        on: bool,
        apply: impl FnOnce(Self, f32) -> Self + 'static,
    ) -> SpringAnimationElement<Self> {
        self.with_spring(
            id,
            SpringAnimation::new(HOVER_SPRING).to(if on { 1.0 } else { 0.0 }),
            move |element, value: f32| apply(element, value.clamp(0.0, 1.0)),
        )
    }

    /// 状态底色保留主题透明度；opacity 已经乘以原 alpha，不能再重复相乘。
    fn hover_surface(
        self,
        id: impl Into<ElementId>,
        on: bool,
        color: Hsla,
    ) -> SpringAnimationElement<Self> {
        self.hover_motion(id, on, move |element, amount| {
            element.bg(surface_color(color, amount))
        })
    }

    /// 选择指示器滑到新位置；回调收到当前位置。
    fn slide_to(
        self,
        id: impl Into<ElementId>,
        target: f32,
        apply: impl FnOnce(Self, f32) -> Self + 'static,
    ) -> SpringAnimationElement<Self> {
        self.with_spring(id, SpringAnimation::new(SLIDE_SPRING).to(target), apply)
    }
}

fn surface_color(color: Hsla, amount: f32) -> Hsla {
    color.opacity(amount.clamp(0.0, 1.0))
}

pub(crate) fn lyrics_reveal_progress(open: bool, window: &mut Window, cx: &mut App) -> f32 {
    let duration = if !window.is_visible() {
        Duration::ZERO
    } else if open {
        LYRICS_REVEAL
    } else {
        LYRICS_RETRACT
    };
    transition(
        "lyrics-reveal",
        if open { 1.0 } else { 0.0 },
        Transition::new(duration).ease(ease_in_out),
        window,
        cx,
    )
}

/// 从左边缘揭开歌词。内层保持最终宽度，过渡只改变可见范围；内容自带不透明背景。
pub(crate) fn reveal_lyrics(
    content: impl IntoElement,
    width: Pixels,
    progress: f32,
    p: &crate::ui::Palette,
) -> impl IntoElement {
    div()
        .id("lyrics-reveal-mask")
        .test_support()
        .absolute()
        .top_0()
        .left_0()
        .w(width * progress)
        .h_full()
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w(width)
                .h_full()
                .child(content),
        )
        .when(progress < 1.0, |mask| {
            mask.child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(1.0))
                    .bg(p.separator),
            )
        })
}

/// 铺满整窗的歌词背景层，随揭开进度淡入；听歌台卡片叠在它上面。
pub(crate) fn lyrics_scene(backdrop: impl IntoElement, progress: f32) -> Div {
    div().absolute().inset_0().opacity(progress).child(backdrop)
}

/// 被歌词覆盖的浏览页面随揭开进度淡出，收回时淡入。
pub(crate) fn behind_lyrics(page: Div, progress: f32) -> Div {
    if progress > 0.0 {
        page.opacity(1.0 - progress)
    } else {
        page
    }
}

/// 逐字填色的重绘间隔（约 30fps）：只在当前句播放且尚未唱完时运行。
pub(crate) const KARAOKE_FRAME: Duration = Duration::from_millis(33);
/// 新回执落后外推值不超过这么多时视为回执抖动，不回退已点亮的字。
const KARAOKE_SLACK: Duration = Duration::from_millis(300);
/// 回执迟迟不来（卡顿、缓冲）时最多外推这么久，避免字跑到声音前面太远。
const KARAOKE_LEAD: Duration = Duration::from_millis(600);
/// 当前句未唱的字的明度，已唱的字为整句明度。
pub(crate) const KARAOKE_DIM: f32 = 0.42;

/// 逐字填色的歌词时钟。播放回执约 200ms 一次，帧间按界面时钟外推；
/// 回执略慢于外推时不回退，seek、暂停、换歌时直接对齐回执。减少动态时只用回执。
#[derive(Clone, Copy, Default)]
pub(crate) struct KaraokeClock {
    anchor: Option<ClockAnchor>,
}

#[derive(Clone, Copy)]
struct ClockAnchor {
    session: u64,
    playing: bool,
    /// 最近一次回执的原值，用来识别新回执。
    reported: Duration,
    position: Duration,
    at: Instant,
}

impl ClockAnchor {
    fn at(&self, now: Instant) -> Duration {
        if self.playing {
            self.position + now.saturating_duration_since(self.at).min(KARAOKE_LEAD)
        } else {
            self.position
        }
    }
}

impl KaraokeClock {
    pub(crate) fn sample(
        &mut self,
        session: u64,
        position: Duration,
        playing: bool,
        now: Instant,
        reduce_motion: bool,
    ) -> Duration {
        if reduce_motion {
            self.anchor = None;
            return position;
        }
        let fresh = match self.anchor {
            Some(anchor)
                if anchor.session == session
                    && anchor.playing == playing
                    && anchor.reported == position =>
            {
                None
            }
            Some(anchor) if anchor.session == session && anchor.playing && playing => {
                let projected = anchor.at(now);
                Some(
                    if position <= projected && projected - position <= KARAOKE_SLACK {
                        projected
                    } else {
                        position
                    },
                )
            }
            _ => Some(position),
        };
        if let Some(start) = fresh {
            self.anchor = Some(ClockAnchor {
                session,
                playing,
                reported: position,
                position: start,
                at: now,
            });
        }
        self.anchor.map_or(position, |anchor| anchor.at(now))
    }
}

/// 未唱满的字按点亮程度从暗到整句明度渐变。
pub(crate) fn karaoke_highlight(lit: f32) -> HighlightStyle {
    let alpha = KARAOKE_DIM + (1.0 - KARAOKE_DIM) * lit.clamp(0.0, 1.0);
    HighlightStyle {
        // GPUI 的 color 是叠色，半透明白叠在白字上不会变暗；fade_out 才会缩减字形 alpha。
        fade_out: Some(1.0 - alpha),
        ..Default::default()
    }
}

/// 歌词跟随滚动。列表偏移由这里逐帧给出，行只叠加相对列表的滞后量：
/// 自然推进到下一句时，已唱过的行与列表同步，当前句及以下逐行延后（原版的错峰弹簧，
/// 轻微过冲落位）；跳转、拖动进度、远距离定位或减少动态时整体平滑滚动或直接到位。
/// 偏移是真实滚动位置，虚拟列表只绘制视口内的行也不会出现行突然消失。
#[derive(Clone, Copy, Default)]
pub(crate) struct LyricFollow {
    current: Option<FollowRun>,
    /// 上一次错峰还没落位的残余滞后，叠加到新一次上，连续切句不跳帧。
    previous: Option<FollowRun>,
    pending: Option<FollowRequest>,
    last_index: Option<usize>,
    last_at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct FollowRequest {
    from: f32,
    to: f32,
    anchor: usize,
    viewport: f32,
    /// 按当前句停留时长压缩动画，短句也能在下一句之前落位。
    scale: f32,
}

#[derive(Clone, Copy)]
struct FollowRun {
    from: f32,
    to: f32,
    anchor: usize,
    start: Instant,
    duration: f32,
    scale: f32,
    wave: bool,
}

impl FollowRun {
    fn elapsed(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.start).as_secs_f32() * 1000.0
    }

    fn eased(&self, now: Instant, delay: f32) -> f32 {
        let t = ((self.elapsed(now) - delay) / self.duration).clamp(0.0, 1.0);
        if self.wave {
            lyric_spring(t)
        } else {
            1.0 - (1.0 - t).powi(3)
        }
    }

    fn delay(&self, index: usize) -> f32 {
        let order = (index + 1).saturating_sub(self.anchor) as f32;
        (order * LYRIC_FOLLOW_STEP).min(LYRIC_FOLLOW_MAX_DELAY) * self.scale
    }

    fn offset(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.eased(now, 0.0)
    }

    /// 行相对列表的位移：列表已走到 E(t)，该行只走到 E(t - delay)。
    fn lag(&self, index: usize, now: Instant) -> f32 {
        if !self.wave {
            return 0.0;
        }
        let delay = self.delay(index);
        (self.to - self.from) * (self.eased(now, delay) - self.eased(now, 0.0))
    }

    fn running(&self, now: Instant) -> bool {
        let tail = if self.wave {
            LYRIC_FOLLOW_MAX_DELAY * self.scale
        } else {
            0.0
        };
        self.elapsed(now) < self.duration + tail
    }
}

impl LyricFollow {
    /// 记录一次切句；真正的起点在下一帧绘制时确定，与界面时钟一致。
    pub(crate) fn request(&mut self, from: f32, to: f32, anchor: usize, viewport: f32, dwell: f32) {
        self.pending = Some(FollowRequest {
            from,
            to,
            anchor,
            viewport,
            scale: (dwell / 0.9).clamp(0.45, 1.0),
        });
    }

    /// 用户手动滚动或换歌：停止驱动偏移，保留滚动位置。
    pub(crate) fn cancel(&mut self) {
        self.current = None;
        self.previous = None;
        self.pending = None;
    }

    /// 每帧调用：返回需要设置的列表偏移，以及是否还要继续请求下一帧。
    pub(crate) fn sample(&mut self, now: Instant, cx: &App) -> (Option<f32>, bool) {
        if let Some(request) = self.pending.take() {
            // 正在滚动时从当前位置接着走，残余的行滞后交给 previous 自然衰减。
            let from = self
                .current
                .filter(|run| run.running(now))
                .map_or(request.from, |run| run.offset(now));
            let natural = self
                .last_index
                .is_some_and(|last| last + 1 == request.anchor)
                && self
                    .last_at
                    .is_some_and(|at| now.saturating_duration_since(at) > LYRIC_NATURAL_GAP);
            let distance = (request.to - from).abs();
            self.last_index = Some(request.anchor);
            self.last_at = Some(now);
            self.previous = self.current.filter(|run| run.wave && run.running(now));
            if cx.reduce_motion() || distance < 1.0 {
                self.current = None;
                self.previous = None;
                return (Some(request.to), false);
            }
            let wave = natural && distance <= request.viewport;
            self.current = Some(FollowRun {
                from,
                to: request.to,
                anchor: request.anchor,
                start: now,
                duration: if wave {
                    LYRIC_FOLLOW_DURATION * request.scale
                } else {
                    LYRIC_SCROLL_DURATION
                },
                scale: request.scale,
                wave,
            });
        }
        if self.previous.is_some_and(|run| !run.running(now)) {
            self.previous = None;
        }
        let Some(run) = self.current else {
            return (None, false);
        };
        if run.running(now) {
            (Some(run.offset(now)), true)
        } else {
            self.current = None;
            self.previous = None;
            (Some(run.to), false)
        }
    }

    /// 某一行相对列表的绘制位移（像素），只在错峰弹簧进行中非零。
    pub(crate) fn lag(&self, index: usize, now: Instant) -> f32 {
        [self.current, self.previous]
            .into_iter()
            .flatten()
            .map(|run| run.lag(index, now))
            .sum()
    }
}

/// 原版的 `cubic-bezier(0.32, 1.26, 0.58, 1)`：轻微过冲后回落。
fn lyric_spring(t: f32) -> f32 {
    cubic_bezier(0.32, 1.26, 0.58, 1.0, t)
}

fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let curve = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // 二分求解 x(t) = x，曲线 x 单调，二十次足够亚像素精度。
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..20 {
        let mid = (low + high) / 2.0;
        if curve(x1, x2, mid) < x {
            low = mid;
        } else {
            high = mid;
        }
    }
    curve(y1, y2, (low + high) / 2.0)
}

impl<E: IntoElement + Styled + Sized + 'static> MotionExt for E {}

/// 菜单类浮层的显隐：`Some(进度)` 时渲染，配合 `menu_frame` 使用。
pub(crate) fn menu_presence(
    id: &'static str,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let sample = Presence::new(id, open)
        .transition(Transition::new(if open { MENU } else { EXIT }).ease(ease_out_quint()))
        .sample(window, cx);
    let progress = sample.progress.clamp(0.0, 1.0);
    // 初始关闭也可能处于退出阶段。完全透明的菜单不能挡住底下的控件。
    (sample.should_render() && (open || progress > 0.0)).then_some(progress)
}

/// 把菜单内容放进带淡变和短位移的框里，方向朝锚点收拢。
pub(crate) fn menu_frame(content: impl IntoElement, progress: f32) -> Div {
    div()
        .opacity(progress)
        .mt(px(MENU_SHIFT * (1.0 - progress)))
        .child(content)
}

/// 从侧边按钮旁展开的浮层：淡入并自锚点一侧滑出短距离，退场原路收回。
pub(crate) fn flyout_frame(content: impl IntoElement, progress: f32) -> Div {
    div()
        .relative()
        .left(px(-MENU_SHIFT * 2.0 * (1.0 - progress)))
        .opacity(progress)
        .child(content)
}

/// 回执：从下方升入，退场时原路返回。
pub(crate) fn notice_frame(content: impl IntoElement, progress: f32) -> Div {
    div()
        .opacity(progress)
        .mb(px(-NOTICE_SHIFT * (1.0 - progress)))
        .child(content)
}

/// 布局值的平滑过渡，如队列展开时的封面尺寸；中途反向从当前值继续。
pub(crate) fn panel_value(id: &'static str, target: f32, window: &mut Window, cx: &mut App) -> f32 {
    transition(
        id,
        target,
        Transition::new(PANEL).ease(ease_out_quint()),
        window,
        cx,
    )
}

pub(crate) fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// 颜色按进度逐分量线性混合（含透明度），用于跨状态的连续底色过渡。
pub(crate) fn lerp_color(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let (a, b, t) = (from.to_rgb(), to.to_rgb(), t.clamp(0.0, 1.0));
    Rgba {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    }
    .into()
}

/// 图标替换的进场方式。`id` 随图标语义变化（如播放/暂停、喜欢/未喜欢），
/// 只有状态真正改变时才重新进场；状态不变的重绘不重播。
pub enum Swap {
    None,
    /// 旧图标不再绘制，新图标从半透明、略小收拢到原样，不出现空白帧；用于播放模式等图标替换。
    Fade(ElementId),
    /// 一次轻微过冲后收敛，只用于“喜欢”这类低频的确认时刻，高频按钮不用。
    Pop(ElementId),
}

/// 按 `Swap` 包装图形。
pub fn swap_glyph(glyph: gpui_kit::component::Icon, swap: Swap) -> AnyElement {
    match swap {
        Swap::None => glyph.into_any_element(),
        Swap::Fade(id) => glyph
            .with_animation(
                id,
                Animation::new(SWAP).with_easing(ease_out_quint()),
                |glyph, t| {
                    let scale = 0.88 + 0.12 * t;
                    glyph
                        .opacity(0.35 + 0.65 * t)
                        .transform(Transformation::scale(size(scale, scale)))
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
                    .transform(Transformation::scale(size(scale, scale)))
            })
            .into_any_element(),
    }
}

/// 切歌双三角与推进轨迹移植自 Simple Music 的 PlayerBar（GPL-3.0-only）。
/// 点击只重置本按钮的起点；命令立即提交，连点不排队，静止及隐藏时不请求帧。
pub(crate) fn skip_button(
    id: &'static str,
    forward: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let p = crate::ui::palette(cx);
    let state = window.use_keyed_state((ElementId::from(id), "face"), cx, |_, _| {
        (false, false, None::<Instant>)
    });
    let (hovered, pressed, started) = *state.read(cx);
    let scale = transition(
        (id, "scale"),
        if pressed {
            0.94_f32
        } else if hovered {
            1.08
        } else {
            1.0
        },
        Transition::new(if pressed { PRESS_IN } else { PRESS_OUT })
            .ease(|t| cubic_bezier(0.16, 1.0, 0.3, 1.0, t)),
        window,
        cx,
    );
    let now = Instant::now();
    let elapsed = started.map(|start| now.saturating_duration_since(start));
    let running =
        !cx.reduce_motion() && window.is_visible() && elapsed.is_some_and(|elapsed| elapsed < SKIP);
    let progress = if running {
        window.request_animation_frame();
        cubic_bezier(
            0.16,
            1.0,
            0.3,
            1.0,
            elapsed.unwrap().as_secs_f32() / SKIP.as_secs_f32(),
        )
    } else {
        0.0
    };
    let paint = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let unit = 22.0 / GLYPH_BOX * scale;
            let color = window.text_style().color;
            for (x, piece_scale, opacity) in skip_pieces(progress) {
                if piece_scale <= 0.0 || opacity <= 0.0 {
                    continue;
                }
                // 原 SVG 的 1.6 描边扩大三角轮廓；这里直接绘制圆角实心轮廓。
                let corners = [[-0.8, 5.1], [11.1, 12.0], [-0.8, 18.9]].map(|[px_x, y]| {
                    let x = x + 4.75 + (px_x - 4.75) * piece_scale;
                    let x = if forward { x } else { GLYPH_BOX - x };
                    point(
                        center.x + px((x - 12.0) * unit),
                        center.y + px((y - 12.0) * piece_scale * unit),
                    )
                });
                let mut path = PathBuilder::fill();
                add_rounded_polygon(&mut path, corners, [0.8 * unit * piece_scale; 3]);
                if let Ok(path) = path.build() {
                    window.paint_path(path, color.opacity(opacity));
                }
            }
        },
    )
    .size(px(22.0));
    let (hover_state, down_state, up_state, out_state) =
        (state.clone(), state.clone(), state.clone(), state.clone());
    div()
        .id((ElementId::from(id), "motion"))
        .size(px(38.0))
        .flex_shrink_0()
        .on_hover(move |entered, _, cx| {
            hover_state.update(cx, |value, cx| {
                value.0 = *entered;
                value.1 &= *entered;
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            down_state.update(cx, |value, cx| {
                value.1 = true;
                cx.notify();
            });
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            up_state.update(cx, |value, cx| {
                value.1 = false;
                cx.notify();
            });
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            out_state.update(cx, |value, cx| {
                value.1 = false;
                cx.notify();
            });
        })
        .child(
            crate::control::Control::new(id, cx)
                .surface(transparent_black(), transparent_black())
                .foreground(p.secondary)
                .hover_foreground(p.text)
                .size_full()
                .rounded_full()
                .accessibility_label(if forward { "下一首" } else { "上一首" })
                .tooltip(crate::shortcuts::hint(
                    if forward { "下一首" } else { "上一首" },
                    if forward { "→" } else { "←" },
                ))
                .child(paint)
                .on_click(move |event, window, cx| {
                    state.update(cx, |value, cx| {
                        value.2 = (!cx.reduce_motion() && window.is_visible()).then(Instant::now);
                        cx.notify();
                    });
                    on_click(event, window, cx);
                }),
        )
        .into_any_element()
}

const SKIP: Duration = Duration::from_millis(420);

/// 前三角退场、后三角补位、尾部新三角长出；两端的可见图形相同。
fn skip_pieces(t: f32) -> [(f32, f32, f32); 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (12.0 + 3.0 * t, 1.0 - t, 1.0 - t),
        (2.5 + 9.5 * t, 1.0, 1.0),
        (2.5, t, t),
    ]
}

/// 主播放键。圆盘和图形都画在固定命中区内，缩放不影响布局；`control` 是盖在上面的透明按钮，
/// 负责点击、键盘和无障碍。形变、缩放都从当前值转向新目标，连点不排队也不跳变。
pub(crate) struct PlayFace {
    pub edge: f32,
    pub disc: Hsla,
    pub glyph: Hsla,
    pub playing: bool,
    pub loading: bool,
}

pub(crate) fn play_button(
    id: &'static str,
    face: PlayFace,
    control: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let PlayFace {
        edge,
        disc,
        glyph,
        playing,
        loading,
    } = face;
    let state = window.use_keyed_state((id, 0usize), cx, |_, _| (false, false));
    let (hovered, pressed) = *state.read(cx);
    let set = {
        let state = state.clone();
        move |change: &dyn Fn(&mut (bool, bool)), cx: &mut App| {
            state.update(cx, |value, cx| {
                let before = *value;
                change(value);
                if *value != before {
                    cx.notify();
                }
            });
        }
    };

    // 加载中保持竖条：多数切歌是“播放 → 播放”，图形不该来回变。
    let shape = transition(
        (id, "shape"),
        if playing || loading { 1.0_f32 } else { 0.0 },
        Transition::new(MORPH).ease(ease_out_quint()),
        window,
        cx,
    );
    let press = !loading && pressed;
    let scale = transition(
        (id, "scale"),
        if press {
            PLAY_PRESS_SCALE
        } else if hovered && !loading {
            PLAY_HOVER_SCALE
        } else {
            1.0_f32
        },
        Transition::new(if press { PRESS_IN } else { PRESS_OUT }).ease(ease_out_quint()),
        window,
        cx,
    );
    let hint = transition(
        (id, "hint"),
        if loading { 1.0_f32 } else { 0.0 },
        Transition::new(if loading { LOADING_IN } else { LOADING_OUT }).ease(|t| t),
        window,
        cx,
    );
    // 进度过半才开始交接：短加载看不到转圈。
    let spinner = ((hint - 0.5) * 2.0).clamp(0.0, 1.0);

    let paint = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let size_now = bounds.size.width * scale;
            let origin = point(center.x - size_now / 2.0, center.y - size_now / 2.0);
            window.paint_quad(
                fill(
                    Bounds::new(origin, gpui_kit::size(size_now, size_now)),
                    disc,
                )
                .corner_radii(size_now / 2.0),
            );
            let color = glyph.opacity(glyph.a * (1.0 - spinner));
            if color.a <= 0.0 {
                return;
            }
            let unit = f32::from(size_now) * PLAY_GLYPH_RATIO / GLYPH_BOX;
            // 两块放进同一条路径：分开绘制时，三角接缝处的抗锯齿会露出色差。
            let mut path = PathBuilder::fill();
            for (corners, radii) in morph_quads(shape) {
                let at = corners.map(|[x, y]| {
                    point(
                        center.x + px((x - GLYPH_BOX / 2.0) * unit),
                        center.y + px((y - GLYPH_BOX / 2.0) * unit),
                    )
                });
                add_rounded_quad(&mut path, at, radii.map(|radius| radius * unit));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .size_full();

    let (hover_set, down_set, up_set, out_set) = (set.clone(), set.clone(), set.clone(), set);
    div()
        .id(id)
        .relative()
        .size(px(edge))
        .flex_shrink_0()
        .rounded_full()
        .on_hover(move |entered, _, cx| {
            let entered = *entered;
            // 指针离开时一并结束按压，否则移出再松开后圆盘会停在缩小状态。
            hover_set(&|value| *value = (entered, value.1 && entered), cx);
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            down_set(&|value| value.1 = true, cx);
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            up_set(&|value| value.1 = false, cx);
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
            out_set(&|value| value.1 = false, cx);
        })
        .child(paint)
        .when(spinner > 0.0, |button| {
            button.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(spinner)
                    .child(
                        Spinner::new()
                            .color(glyph)
                            .with_size(px(edge * PLAY_SPINNER_RATIO)),
                    ),
            )
        })
        .child(control)
        .into_any_element()
}

/// 形变图形的坐标系边长，与 `assets/glyphs` 的 24 × 24 一致。
const GLYPH_BOX: f32 = 24.0;
/// 三角顶端留一小段边，圆角才连续，不会在形变末尾突然变尖。
const PLAY_TIP: f32 = 0.9;

/// 两根竖条（`t = 1`）到三角左右两半（`t = 0`）的四边形，顶点依次为左上、右上、右下、左下。
/// 返回每块的顶点和对应圆角；接缝处的圆角随形变归零，三角内部不留缺口。
fn morph_quads(t: f32) -> [([[f32; 2]; 4], [f32; 4]); 2] {
    let (left, top, bottom) = (7.5, 4.3, 19.7);
    let (right, seam) = (20.4, 13.95);
    let middle = (top + bottom) / 2.0;
    // 三角上边在 x 处的高度；下边对称。
    let edge_y = |x: f32| top + (middle - top) * (x - left) / (right - left);
    let seam_top = edge_y(seam);
    let seam_bottom = top + bottom - seam_top;
    let tip_top = middle - PLAY_TIP;
    let tip_x = left + (right - left) * (tip_top - top) / (middle - top);
    let play = [
        [
            [left, top],
            [seam, seam_top],
            [seam, seam_bottom],
            [left, bottom],
        ],
        [
            [seam, seam_top],
            [tip_x, tip_top],
            [tip_x, middle + PLAY_TIP],
            [seam, seam_bottom],
        ],
    ];
    let pause = [
        [[6.0, 4.5], [10.2, 4.5], [10.2, 19.5], [6.0, 19.5]],
        [[13.8, 4.5], [18.0, 4.5], [18.0, 19.5], [13.8, 19.5]],
    ];
    let bar = 1.3;
    let (outer, tip, inner) = (lerp(1.0, bar, t), lerp(PLAY_TIP, bar, t), bar * t);
    let radii = [[outer, inner, inner, outer], [inner, tip, tip, inner]];
    std::array::from_fn(|piece| {
        let corners = std::array::from_fn(|corner| {
            let [x0, y0] = play[piece][corner];
            let [x1, y1] = pause[piece][corner];
            [lerp(x0, x1, t), lerp(y0, y1, t)]
        });
        (corners, radii[piece])
    })
}

/// 把带圆角的四边形加进路径；圆角不超过相邻边的一半。
fn add_rounded_quad(path: &mut PathBuilder, corners: [Point<Pixels>; 4], radii: [f32; 4]) {
    add_rounded_polygon(path, corners, radii);
}

fn add_rounded_polygon<const N: usize>(
    path: &mut PathBuilder,
    corners: [Point<Pixels>; N],
    radii: [f32; N],
) {
    let toward = |from: Point<Pixels>, to: Point<Pixels>, radius: f32| {
        let (dx, dy) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
        let length = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
        let reach = radius.min(length / 2.0);
        point(
            from.x + px(dx / length * reach),
            from.y + px(dy / length * reach),
        )
    };
    for index in 0..N {
        let corner = corners[index];
        let (previous, next) = (corners[(index + N - 1) % N], corners[(index + 1) % N]);
        let entry = toward(corner, previous, radii[index]);
        if index == 0 {
            path.move_to(entry);
        } else {
            path.line_to(entry);
        }
        path.curve_to(toward(corner, next, radii[index]), corner);
    }
    path.close();
}

#[cfg(test)]
mod tests {
    use super::{GLYPH_BOX, KaraokeClock, lerp_color, morph_quads, surface_color};
    use gpui_kit::{Hsla, rgb};

    #[test]
    fn karaoke_highlight_dims_unsung_glyphs_after_gpui_style_composition() {
        use gpui_kit::TextStyle;
        for opacity in [1.0, 0.52] {
            let base = TextStyle {
                color: gpui_kit::rgba(0xffffffff).into(),
                ..Default::default()
            };
            let base = TextStyle {
                color: base.color.opacity(opacity),
                ..base
            };
            let applied = |lit| {
                base.clone()
                    .highlight(super::karaoke_highlight(lit))
                    .color
                    .a
            };
            let unsung = applied(0.0);
            let singing = applied(0.5);
            let sung = applied(1.0);
            assert!(
                (unsung - opacity * super::KARAOKE_DIM).abs() < 1e-6,
                "未唱到的字必须在 GPUI 样式合成后变暗，实际 alpha={unsung}"
            );
            assert!(unsung < singing && singing < sung);
            assert!((sung - opacity).abs() < 1e-6);
        }
    }

    #[test]
    fn hover_surface_preserves_theme_alpha() {
        // 深色、浅色与沉浸歌词的悬停色，任何中间帧都不能比主题终态更浓。
        for color in [0xffffff0f, 0x0000000b, 0xffffff14] {
            let color: Hsla = gpui_kit::rgba(color).into();
            assert_eq!(surface_color(color, 0.0).a, 0.0);
            assert_eq!(surface_color(color, 1.0), color);
            assert_eq!(surface_color(color, -0.1).a, 0.0);
            assert_eq!(surface_color(color, 1.1), color);
            assert!((surface_color(color, 0.5).a - color.a * 0.5).abs() < 1e-6);
        }
    }

    #[test]
    fn color_lerp_hits_both_ends_and_mixes_alpha() {
        let from: Hsla = rgb(0xffffff).into();
        let to = Hsla::from(rgb(0x000000)).opacity(0.0);
        assert_eq!(lerp_color(from, to, 0.0).to_rgb(), from.to_rgb());
        assert_eq!(lerp_color(from, to, 1.0).to_rgb(), to.to_rgb());
        let mid = lerp_color(from, to, 0.5).to_rgb();
        assert!((mid.r - 0.5).abs() < 1e-4 && (mid.a - 0.5).abs() < 1e-4);
        assert_eq!(
            lerp_color(from, to, 2.0).to_rgb(),
            to.to_rgb(),
            "进度越界时夹到终点"
        );
    }

    #[test]
    fn morph_ends_on_pause_bars_and_a_seamless_triangle() {
        let [(left, left_radii), (right, right_radii)] = morph_quads(1.0);
        assert_eq!(left[0], [6.0, 4.5]);
        assert_eq!(right[2], [18.0, 19.5]);
        assert!(left_radii.iter().chain(&right_radii).all(|r| *r == 1.3));

        let [(left, left_radii), (right, right_radii)] = morph_quads(0.0);
        assert_eq!((left[1], left[2]), (right[0], right[3]), "两半共用接缝");
        assert_eq!((left_radii[1], right_radii[0]), (0.0, 0.0));
        // 上下对称，三角不歪。
        for [_, y] in left.into_iter().chain(right) {
            assert!((0.0..=GLYPH_BOX).contains(&y));
        }
        assert!((left[0][1] + left[3][1] - 24.0).abs() < 0.001);
        assert!((right[1][1] + right[2][1] - 24.0).abs() < 0.001);
    }

    /// 动画 API 只允许出现在本文件：新增效果先在这里加一个有名字的方法。
    #[test]
    fn lyric_follow_waves_down_and_lands_without_residue() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let run = super::FollowRun {
            from: 0.0,
            to: -100.0,
            anchor: 10,
            start,
            duration: super::LYRIC_FOLLOW_DURATION,
            scale: 1.0,
            wave: true,
        };
        let at = |ms: u64| start + Duration::from_millis(ms);
        // 已唱过的行与列表同步，当前句及以下逐行滞后（向下跟随时行在列表位置下方）。
        assert_eq!(run.lag(5, at(200)), 0.0);
        assert!(run.lag(10, at(200)) > 0.0);
        assert!(run.lag(14, at(200)) > run.lag(10, at(200)));
        // 曲线轻微过冲，结束时全部归零。
        assert!((0..=720).any(|ms| super::lyric_spring(ms as f32 / 720.0) > 1.0));
        assert!((super::lyric_spring(1.0) - 1.0).abs() < 1e-3);
        assert!(run.running(at(900)));
        assert!(!run.running(at(1100)));
        assert!(run.lag(14, at(1100)).abs() < 1e-3);
        assert!((run.offset(at(1100)) + 100.0).abs() < 1e-3);
    }

    #[test]
    fn karaoke_clock_extrapolates_between_receipts_without_stepping_back() {
        let start = std::time::Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let ms = std::time::Duration::from_millis;
        let mut clock = KaraokeClock::default();
        assert_eq!(clock.sample(1, ms(1000), true, at(0), false), ms(1000));
        // 回执之间按界面时钟外推。
        assert_eq!(clock.sample(1, ms(1000), true, at(150), false), ms(1150));
        // 新回执略落后于外推值：不回退。
        assert_eq!(clock.sample(1, ms(1180), true, at(200), false), ms(1200));
        // 卡顿时外推有上限。
        assert_eq!(clock.sample(1, ms(1180), true, at(5000), false), ms(1800));
        // 向后 seek 与暂停直接对齐回执。
        assert_eq!(clock.sample(1, ms(400), true, at(5010), false), ms(400));
        assert_eq!(clock.sample(1, ms(420), false, at(5100), false), ms(420));
        assert_eq!(clock.sample(1, ms(420), false, at(9000), false), ms(420));
        // 换歌与减少动态只用回执。
        assert_eq!(clock.sample(2, ms(0), true, at(9000), false), ms(0));
        assert_eq!(clock.sample(2, ms(0), true, at(9100), true), ms(0));
    }

    #[test]
    fn animation_code_stays_in_this_module() {
        const BANNED: [&str; 11] = [
            ".with_animation(",
            ".with_animations(",
            ".with_spring(",
            "Animation::new(",
            "SpringAnimation::new(",
            "SpringConfig::new(",
            "Presence::new(",
            "ease_out_quint(",
            // 瞬间切换的悬停底色：行用 `veil`，按钮用 `Control`。
            ".hover(|",
            ".hover(move |",
            // 颜色、显隐和几何变化统一走 hover_motion，避免组悬停瞬间跳变。
            ".group_hover(",
        ];
        fn visit(dir: &std::path::Path, offenders: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, offenders);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && path.file_name().is_some_and(|name| name != "motion.rs")
                {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for (number, line) in source.lines().enumerate() {
                        if BANNED.iter().any(|banned| line.contains(banned)) {
                            offenders.push(format!("{}:{}", path.display(), number + 1));
                        }
                    }
                }
            }
        }
        let mut offenders = Vec::new();
        visit(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut offenders,
        );
        assert!(
            offenders.is_empty(),
            "动画代码请放进 src/motion.rs：{offenders:#?}"
        );
    }
}
