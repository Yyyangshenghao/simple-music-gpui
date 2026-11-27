//! 应用自己的临时面板和模态窗口共用的外观。
use crate::ui;
use gpui_kit::{component::dialog::Dialog, *};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::{cell::Cell, rc::Rc};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use {
    crate::control::Control,
    gpui_kit::{
        component::{WindowExt as _, h_flex, v_flex},
        prelude::*,
    },
};

pub fn dialog(dialog: Dialog, width: f32, p: &ui::Palette) -> Dialog {
    dialog
        .centered()
        .w(px(width))
        .p(px(22.0))
        .rounded(px(20.0))
        .bg(p.popover)
        .border_color(p.glass_edge)
        .text_color(p.text)
}

pub fn symbol(icon: &'static str, p: &ui::Palette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.0))
        .rounded(px(11.0))
        .bg(p.fill)
        .border_1()
        .border_color(p.glass_edge)
        .text_color(p.text)
        .child(ui::glyph(icon, 17.0))
}

pub fn title(text: impl Into<SharedString>, p: &ui::Palette) -> Div {
    div()
        .text_size(px(17.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text)
        .child(text.into())
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn install_close_prompt(
    window: &Window,
    cx: &App,
    background_label: &'static str,
    background_available: fn(&App) -> bool,
    enter_background: fn(&mut Window, &mut App),
) {
    let prompting = Rc::new(Cell::new(false));
    window.on_window_should_close(cx, move |window, cx| {
        if window.root::<gpui_kit::base::Root>().flatten().is_none() {
            return false;
        }
        if !prompting.replace(true) {
            let prompting = prompting.clone();
            window.defer(cx, move |window, cx| {
                let available = background_available(cx);
                // 关闭确认取消后，由 Dialog 恢复此前弹层和焦点。
                window.open_dialog(cx, move |panel, _, cx| {
                    let p = ui::palette(cx);
                    let dismissed = prompting.clone();
                    let cancel = prompting.clone();
                    let leave = prompting.clone();
                    let background = prompting.clone();
                    dialog(panel, 356.0, &p)
                        .close_button(false)
                        .overlay_closable(false)
                        .on_close(move |_, _, _| dismissed.set(false))
                        .title(
                            h_flex()
                                .gap(px(12.0))
                                .items_center()
                                .child(symbol("icons/app-window.svg", &p))
                                .child(title("关闭播放器", &p)),
                        )
                        .child(
                            v_flex()
                                .id("close-player-choices")
                                .test_support()
                                .gap(px(8.0))
                                .when(available, |content| {
                                    content.child(
                                        option(
                                            "close-player-background",
                                            "icons/archive.svg",
                                            background_label,
                                            "继续播放",
                                            false,
                                            &p,
                                            cx,
                                        )
                                        .on_click(
                                            move |_, window, cx| {
                                                if background_available(cx) {
                                                    background.set(false);
                                                    window.close_dialog(cx);
                                                    enter_background(window, cx);
                                                }
                                            },
                                        ),
                                    )
                                })
                                .when(!available, |content| {
                                    content.child(
                                        div().text_sm().text_color(p.secondary).child("托盘不可用"),
                                    )
                                })
                                .child(
                                    option(
                                        "close-player-exit",
                                        "icons/power.svg",
                                        "退出应用",
                                        "停止播放",
                                        true,
                                        &p,
                                        cx,
                                    )
                                    .on_click(
                                        move |_, window, cx| {
                                            leave.set(false);
                                            window.close_dialog(cx);
                                            crate::quit_app(cx);
                                        },
                                    ),
                                ),
                        )
                        .footer(
                            h_flex().w_full().justify_end().child(
                                Control::new("close-player-cancel", cx)
                                    .label("取消")
                                    .icon(ui::glyph("icons/x.svg", 14.0))
                                    .h(px(34.0))
                                    .px(px(16.0))
                                    .rounded(px(9.0))
                                    .bg(p.fill)
                                    .on_click(move |_, window, cx| {
                                        cancel.set(false);
                                        window.close_dialog(cx);
                                    }),
                            ),
                        )
                });
            });
        }
        false
    });
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn option(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    detail: &'static str,
    destructive: bool,
    p: &ui::Palette,
    cx: &App,
) -> Control {
    let color = if destructive { p.error } else { p.text };
    Control::new(id, cx)
        .w_full()
        .h(px(46.0))
        .px(px(12.0))
        .rounded(px(12.0))
        .bg(if destructive { p.fill } else { p.selection })
        .border_1()
        .border_color(p.glass_edge)
        .accessibility_label(format!("{label}，{detail}"))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(12.0))
                .child(ui::glyph(icon, 19.0).text_color(color))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(label),
                )
                .child(div().text_xs().text_color(p.secondary).child(detail)),
        )
}
