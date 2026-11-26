//! 统一的按钮外壳。方法名沿用组件库的 `Button`，内部补上项目需要的状态层：
//! 悬停底色淡入淡出、按下立即加深、松开淡回；禁用或加载中没有任何指针反馈。
//!
//! 为什么不直接用 `Button` 的 hover：它是瞬间切换，而 `Button::on_hover` 又和 `tooltip`
//! 占用同一个监听器。这里把状态层做成独立元素，所以提示和悬停互不干扰；键盘激活、焦点环和
//! 无障碍语义仍由内层 `Button` 提供。
use crate::motion::MotionExt;
use crate::ui;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::{Disableable, Icon, h_flex};
use gpui_kit::{prelude::*, *};

#[derive(IntoElement)]
pub struct Control {
    id: ElementId,
    button: Button,
    hover: Hsla,
    pressed: Hsla,
    disabled: bool,
    loading: bool,
    hover_foreground: Option<Hsla>,
    icon: Option<Icon>,
    /// 排在文字前的任意元素（如彩色平台标识），`Icon` 只能单色着色。
    leading: Option<AnyElement>,
    label: Option<SharedString>,
    labelled: bool,
    children: Vec<AnyElement>,
}

impl Control {
    pub fn new(id: impl Into<ElementId>, cx: &App) -> Self {
        let id = id.into();
        let p = ui::palette(cx);
        Self {
            button: Button::new(id.clone())
                .custom(ButtonCustomVariant::new(cx).foreground(p.text))
                .text_color(p.text),
            id,
            hover: p.hover,
            pressed: p.pressed,
            disabled: false,
            loading: false,
            hover_foreground: None,
            icon: None,
            leading: None,
            label: None,
            labelled: false,
            children: Vec::new(),
        }
    }

    /// 状态层颜色：普通控件沿用默认反馈，导航选中项可减轻蒙层，强调底色单独配色。
    pub fn surface(mut self, hover: Hsla, pressed: Hsla) -> Self {
        self.hover = hover;
        self.pressed = pressed;
        self
    }

    /// 前景色，禁用时由组件库弱化。
    pub fn foreground(mut self, color: Hsla) -> Self {
        self.button = self.button.text_color(color);
        self
    }

    /// 图标和文字与状态底色使用同一悬停节奏，避免瞬间跳色。
    pub fn hover_foreground(mut self, color: Hsla) -> Self {
        self.hover_foreground = Some(color);
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.labelled = true;
        self.button = self.button.accessibility_label(label);
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.button = self.button.tooltip(tooltip);
        self
    }

    pub fn tab_index(mut self, index: isize) -> Self {
        self.button = self.button.tab_index(index);
        self
    }

    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.button = self.button.track_focus(focus);
        self
    }

    pub fn toggled(mut self, toggled: bool) -> Self {
        self.button = self.button.toggled(toggled);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self.button = self.button.loading(loading);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }
}

impl Styled for Control {
    fn style(&mut self) -> &mut StyleRefinement {
        self.button.style()
    }
}

impl ParentElement for Control {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Control {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let interactive = !self.disabled && !self.loading;
        let state = window.use_keyed_state(
            ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "hover".into()),
            cx,
            |_, _| false,
        );
        if !interactive && *state.read(cx) {
            state.update(cx, |hovered, _| *hovered = false);
        }
        let hovered = interactive && *state.read(cx);

        // 内边距挪到内层，状态层才能铺满整个按钮；圆角跟随按钮。
        let style = self.button.style();
        // 基色交给 variant 持有，否则组件库的 hover/active 会用透明背景和默认前景覆盖它。
        // 同时移除实例覆盖，让组件库的禁用弱化仍然生效。
        let background = style
            .background
            .as_ref()
            .and_then(|fill| fill.color())
            .and_then(|color| color.as_solid());
        if background.is_some() {
            style.background = None;
        }
        let foreground = style.text.color.take().unwrap_or(ui::palette(cx).text);
        let padding = std::mem::take(&mut style.padding);
        let corners = style.corner_radii.clone();
        let background = background.unwrap_or_else(transparent_black);
        self.button = self.button.custom(
            ButtonCustomVariant::new(cx)
                .color(background)
                .hover(background)
                .active(background)
                .foreground(foreground),
        );
        let mut content = h_flex()
            .relative()
            .size_full()
            .min_w_0()
            .items_center()
            .justify_center()
            .gap(px(6.0));
        content.style().padding = padding;

        let (hover, pressed) = (self.hover, self.pressed);
        let mut layer = div().id("state-layer").test_support().absolute().inset_0();
        layer.style().corner_radii = corners.clone();
        let layer = layer
            .active(move |layer| layer.bg(pressed))
            .on_hover(move |entered, _, cx| {
                let entered = *entered;
                state.update(cx, |hovered, cx| {
                    if *hovered != entered {
                        *hovered = entered;
                        cx.notify();
                    }
                });
            })
            .hover_surface("state-layer-fade", hovered, hover);

        if let Some(label) = self.label.clone().filter(|_| !self.labelled) {
            self.button = self.button.accessibility_label(label);
        }
        let label = self.label.map(|label| {
            div()
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label)
        });
        // 组件库会把自定义底色混入透明（常态只剩一成多），强调色按钮看起来像被禁用。
        // 底色由这里自己画：可用时实色，禁用时保留三成，仍看得出是哪种按钮。
        let base = (background.a > 0.0).then(|| {
            let mut base = div().absolute().inset_0();
            base.style().corner_radii = corners.clone();
            base.bg(if self.disabled {
                background.opacity(0.3)
            } else {
                background
            })
        });
        let content = content
            .children(base)
            .when(interactive, |content| content.child(layer))
            .children(self.icon)
            .children(self.leading)
            .children(label)
            .children(self.children);
        let content = match self.hover_foreground.filter(|_| interactive) {
            Some(hover_color) => content
                .hover_motion("foreground-fade", hovered, move |content, amount| {
                    content.text_color(crate::motion::lerp_color(foreground, hover_color, amount))
                })
                .into_any_element(),
            None => content.into_any_element(),
        };
        self.button.p_0().disabled(self.disabled).child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::Control;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
        WindowOptions, div, px,
    };

    struct Fixture {
        disabled: bool,
        loading: bool,
        clicks: std::rc::Rc<std::cell::Cell<u32>>,
        color: std::rc::Rc<std::cell::Cell<gpui_kit::Hsla>>,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let color = self.color.clone();
            div().p(px(24.0)).child(
                Control::new("control", cx)
                    .tooltip("提示和悬停共存")
                    .disabled(self.disabled)
                    .loading(self.loading)
                    .foreground(gpui_kit::rgb(0x334455).into())
                    .hover_foreground(gpui_kit::rgb(0xeeeeee).into())
                    .px(px(14.0))
                    .h(px(30.0))
                    .label("按钮")
                    .child(
                        gpui_kit::canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                color.set(window.text_style().color);
                            },
                        )
                        .size(px(1.0)),
                    )
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
        }
    }

    #[gpui_kit::test]
    fn state_layer_fills_the_button_and_disabled_has_no_feedback(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let clicks = std::rc::Rc::new(std::cell::Cell::new(0));
        let color = std::rc::Rc::new(std::cell::Cell::new(gpui_kit::transparent_black()));
        let (handle, view) = cx.update(|cx| {
            let clicks = clicks.clone();
            let color = color.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
                cx.new(|_| Fixture {
                    disabled: false,
                    loading: false,
                    clicks,
                    color,
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 带提示的按钮可以悬停（组件库 on_hover 与 tooltip 同用会断言失败）。
            window.hover("control", cx);
            window.render_frame(cx);
            let actual = color.get().to_rgb();
            let expected = gpui_kit::rgb(0xeeeeee);
            assert!(
                (actual.r - expected.r).abs() < 1e-5
                    && (actual.g - expected.g).abs() < 1e-5
                    && (actual.b - expected.b).abs() < 1e-5,
                "减少动态时前景直接呈现悬停终态"
            );
            let button = window.find("control").bounds();
            let layer = window.find("state-layer").bounds();
            assert_eq!(layer, button, "内边距挪到内层后，状态层铺满按钮");
            window.click("control", cx);
            assert_eq!(clicks.get(), 1);

            view.update(cx, |view, _| view.disabled = true);
            window.render_frame(cx);
            assert!(
                window.try_find("state-layer").is_none(),
                "禁用时不渲染状态层，就没有悬停和按压反馈"
            );
            window.click("control", cx);
            assert_eq!(clicks.get(), 1, "禁用时不响应点击");

            view.update(cx, |view, _| {
                view.disabled = false;
                view.loading = true;
            });
            window.render_frame(cx);
            assert!(
                window.try_find("state-layer").is_none(),
                "等待时不出现悬停层"
            );
            window.click("control", cx);
            assert_eq!(clicks.get(), 1, "等待时不重复提交");
        })
        .unwrap();
    }
}
