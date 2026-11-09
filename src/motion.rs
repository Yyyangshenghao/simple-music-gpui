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
use std::time::Duration;

/// 菜单、小浮层、页面内容的进场。
const MENU: Duration = Duration::from_millis(160);
/// 面板、歌词页、队列展开。
const PANEL: Duration = Duration::from_millis(220);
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
const PLAY_HOVER_SCALE: f32 = 1.04;
const PLAY_PRESS_SCALE: f32 = 0.95;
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
/// 歌词页从听歌台一侧展开的距离。
const STAGE_SHIFT: f32 = 32.0;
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

    /// 歌词页从听歌台所在的左侧展开，方向与空间关系一致。
    fn stage_in(self, id: impl Into<ElementId>) -> AnimationElement<Self> {
        self.with_animation(
            id,
            Animation::new(PANEL).with_easing(ease_out_quint()),
            |element, t| element.opacity(t).ml(px(-STAGE_SHIFT * (1.0 - t))),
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

impl<E: IntoElement + Styled + Sized + 'static> MotionExt for E {}

/// 菜单类浮层的显隐：`Some(进度)` 时渲染，配合 `menu_frame` 使用。
pub(crate) fn menu_presence(
    id: &'static str,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    presence(id, open, MENU, window, cx)
}

/// 面板类内容的显隐。
pub(crate) fn panel_presence(
    id: &'static str,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    presence(id, open, PANEL, window, cx)
}

fn presence(
    id: &'static str,
    open: bool,
    enter: Duration,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let sample = Presence::new(id, open)
        .transition(Transition::new(if open { enter } else { EXIT }).ease(ease_out_quint()))
        .sample(window, cx);
    sample
        .should_render()
        .then_some(sample.progress.clamp(0.0, 1.0))
}

/// 把菜单内容放进带淡变和短位移的框里，方向朝锚点收拢。
pub(crate) fn menu_frame(content: impl IntoElement, progress: f32) -> Div {
    div()
        .opacity(progress)
        .mt(px(MENU_SHIFT * (1.0 - progress)))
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
pub fn swap_glyph(glyph: Svg, swap: Swap) -> AnyElement {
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
    let toward = |from: Point<Pixels>, to: Point<Pixels>, radius: f32| {
        let (dx, dy) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
        let length = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
        let reach = radius.min(length / 2.0);
        point(
            from.x + px(dx / length * reach),
            from.y + px(dy / length * reach),
        )
    };
    for index in 0..4 {
        let corner = corners[index];
        let (previous, next) = (corners[(index + 3) % 4], corners[(index + 1) % 4]);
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
    use super::{GLYPH_BOX, morph_quads};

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
    fn animation_code_stays_in_this_module() {
        const BANNED: [&str; 10] = [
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
