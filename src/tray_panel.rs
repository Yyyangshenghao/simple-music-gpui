//! Windows 托盘的 GPUI 播放面板，关闭时释放封面缓存并停止刷新。
use crate::artwork::{ArtworkCache, ArtworkSize};
use crate::control::Control;
use crate::library::format_time;
use crate::playback::{AppServices, PlaybackCore, PlaybackMode};
use crate::transport::{self, Command};
use crate::{ui, windows_tray};
use gpui_kit::component::{
    h_flex,
    slider::{SliderEvent, SliderState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use windows_sys::Win32::Foundation::HWND;

pub const WIDTH: f32 = 354.0;
pub const HEIGHT: f32 = 328.0;

#[derive(Clone)]
struct PanelWindow {
    window: AnyWindowHandle,
    panel: Entity<TrayPanel>,
}
impl Global for PanelWindow {}

pub fn owns_window(handle: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<PanelWindow>()
        .is_some_and(|panel| panel.window == handle)
}

pub fn open(cx: &mut App) -> Option<HWND> {
    let panel = if let Some(panel) = cx.try_global::<PanelWindow>() {
        panel.clone()
    } else {
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Simple Music 托盘播放器".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(WIDTH), px(HEIGHT)),
                cx,
            ))),
            window_background: WindowBackgroundAppearance::Transparent,
            kind: WindowKind::PopUp,
            show: false,
            focus: false,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        let (window, panel) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| TrayPanel::new(window, cx))
        })
        .inspect_err(|error| eprintln!("无法打开托盘面板：{error}"))
        .ok()?;
        window
            .update(cx, |_, window, cx| {
                if let Some(root) = window.root::<gpui_kit::base::Root>().flatten() {
                    root.update(cx, |root, cx| {
                        root.style()
                            .refine(&StyleRefinement::default().bg(transparent_black()));
                        cx.notify();
                    });
                }
            })
            .ok();
        let panel = PanelWindow { window, panel };
        cx.set_global(panel.clone());
        panel
    };
    panel
        .window
        .update(cx, |_, window, cx| {
            let hwnd = windows_tray::raw_hwnd(window)?;
            panel.panel.update(cx, |panel, cx| panel.show(window, cx));
            Some(hwnd)
        })
        .ok()
        .flatten()
}

pub fn close(cx: &mut App) {
    if let Some(panel) = cx.try_global::<PanelWindow>().cloned() {
        panel
            .window
            .update(cx, |_, window, cx| {
                panel.panel.update(cx, |panel, cx| panel.hide(window, cx));
            })
            .ok();
    }
}

struct TrayPanel {
    focus: FocusHandle,
    playback: Entity<PlaybackCore>,
    volume: Entity<SliderState>,
    artwork: Option<Entity<ArtworkCache>>,
    error: Option<String>,
}

impl TrayPanel {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let playback = AppServices::ensure(cx).playback;
        let volume = cx.new(|_| SliderState::new().min(0.0).max(100.0).step(1.0));
        let panel = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let panel = panel.clone();
            window.defer(cx, move |window, cx| {
                panel.update(cx, |panel, cx| panel.hide(window, cx)).ok();
            });
            false
        });
        cx.observe_in(&playback, window, |panel, _, window, cx| {
            if panel.artwork.is_some() {
                panel.sync_volume(window, cx);
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&volume, window, |panel, _, event: &SliderEvent, _, cx| {
            if let SliderEvent::Change(value) = event {
                let result = panel
                    .playback
                    .update(cx, |core, cx| core.volume(value.end() / 100.0, cx));
                panel.report(result, cx);
            }
        })
        .detach();
        cx.observe_window_activation(window, |panel, window, cx| {
            if !window.is_window_active() && panel.artwork.is_some() {
                panel.hide(window, cx);
            }
        })
        .detach();
        cx.observe_window_appearance(window, |panel, window, cx| {
            if panel.artwork.is_some() {
                ui::sync_popup_appearance(window, cx);
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            playback,
            volume,
            artwork: None,
            error: None,
        }
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        ui::sync_popup_appearance(window, cx);
        if self.artwork.is_none() {
            let artwork = cx.new(ArtworkCache::install);
            cx.observe(&artwork, |_, _, cx| cx.notify()).detach();
            self.artwork = Some(artwork);
        }
        self.sync_volume(window, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn hide(&mut self, window: &Window, cx: &mut Context<Self>) {
        windows_tray::hide_window(window);
        self.artwork = None;
        self.error = None;
        cx.notify();
    }

    fn sync_volume(&self, window: &mut Window, cx: &mut Context<Self>) {
        let percent = self.playback.read(cx).state().volume * 100.0;
        if (self.volume.read(cx).value().end() - percent).abs() >= 0.5 {
            self.volume
                .update(cx, |slider, cx| slider.set_value(percent, window, cx));
        }
    }

    fn report(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.error = result.err();
        cx.notify();
    }

    fn transport(
        &self,
        id: &'static str,
        icon: &'static str,
        label: &'static str,
        command: Command,
        enabled: bool,
        cx: &Context<Self>,
    ) -> Control {
        ui::icon_button(id, icon, 18.0, 36.0, false, cx)
            .accessibility_label(label)
            .tooltip(label)
            .disabled(!enabled)
            .on_click(cx.listener(move |this, _, _, cx| {
                let result = transport::run(command, cx);
                this.report(result, cx);
            }))
    }
}

impl Render for TrayPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        let state = self.playback.read(cx).state().clone();
        let track = state.current_track();
        let title = track
            .map_or("未在播放", |track| track.title.as_str())
            .to_owned();
        let subtitle = if state.loading() {
            Some("加载中…".to_owned())
        } else {
            track
                .map(|track| track.artist.clone())
                .filter(|artist| !artist.is_empty())
        };
        let tone = track.map_or(p.fill, |track| {
            if p.solid {
                p.fill
            } else {
                Hsla::from(rgb(track.color)).opacity(0.25)
            }
        });
        let cover = self.artwork.as_ref().and_then(|cache| {
            track
                .and_then(|track| track.cover_url.as_deref())
                .and_then(|url| {
                    cache.update(cx, |cache, cx| {
                        cache.get(url, ArtworkSize::for_edge(64.0), cx)
                    })
                })
        });
        let ready = state.current.is_some() && !state.loading();
        let has_queue = !state.queue.is_empty();
        let playing = state.snapshot.playing;
        let volume = state.volume;
        let duration = state
            .snapshot
            .duration
            .or_else(|| state.current_track()?.duration);
        let position = state.snapshot.position;
        let fraction = duration
            .filter(|duration| !duration.is_zero())
            .map_or(0.0, |duration| {
                (position.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32
            });
        let mode = state.mode;
        let play = if playing {
            ("glyphs/pause.svg", "暂停", Command::Pause)
        } else {
            ("glyphs/play.svg", "播放", Command::Play)
        };
        let mute = if volume == 0.0 {
            "取消静音"
        } else {
            "静音"
        };
        ui::popover(v_flex(), &p)
            .id("tray-player")
            .test_support()
            .size_full()
            .overflow_hidden()
            .rounded(px(20.0))
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(10.0))
            .track_focus(&self.focus)
            .tab_group()
            .on_key_down(cx.listener(|panel, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    panel.hide(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.secondary)
                            .child("Simple Music"),
                    )
                    .child(
                        ui::icon_button(
                            "tray-show",
                            "icons/arrow-up-right.svg",
                            15.0,
                            26.0,
                            false,
                            cx,
                        )
                        .rounded(px(7.0))
                        .accessibility_label("打开主窗口")
                        .tooltip("主窗口")
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel.hide(window, cx);
                            crate::open_main_window(cx);
                        })),
                    ),
            )
            .child(
                h_flex()
                    .h(px(62.0))
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        div()
                            .size(px(62.0))
                            .flex_shrink_0()
                            .rounded(px(13.0))
                            .overflow_hidden()
                            .bg(tone)
                            .border_1()
                            .border_color(p.glass_edge)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(match cover {
                                Some(cover) => img(cover)
                                    .size_full()
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element(),
                                None => ui::glyph("icons/music.svg", 24.0)
                                    .text_color(p.secondary)
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(18.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .truncate()
                                    .child(title),
                            )
                            .children(subtitle.map(|subtitle| {
                                div()
                                    .text_sm()
                                    .text_color(p.secondary)
                                    .truncate()
                                    .child(subtitle)
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(5.0))
                    .child(
                        div()
                            .h(px(3.0))
                            .w_full()
                            .rounded_full()
                            .overflow_hidden()
                            .bg(p.slider_track)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(p.slider_fill),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .text_size(px(11.0))
                            .text_color(p.secondary)
                            .child(format_time(position))
                            .child(duration.map_or("—".into(), format_time)),
                    ),
            )
            .child(
                h_flex()
                    .h(px(44.0))
                    .justify_center()
                    .items_center()
                    .gap(px(13.0))
                    .child(self.transport(
                        "tray-previous",
                        "glyphs/backward.svg",
                        "上一首",
                        Command::Previous,
                        has_queue,
                        cx,
                    ))
                    .child(
                        self.transport("tray-play", play.0, play.1, play.2, ready, cx)
                            .size(px(42.0))
                            .rounded_full()
                            .bg(p.accent)
                            .foreground(p.on_accent)
                            .surface(p.accent_hover, p.accent_pressed),
                    )
                    .child(self.transport(
                        "tray-next",
                        "glyphs/forward.svg",
                        "下一首",
                        Command::Next,
                        has_queue,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .h(px(30.0))
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        ui::icon_button(
                            "tray-mute",
                            if volume == 0.0 {
                                "icons/volume-x.svg"
                            } else {
                                "icons/volume-2.svg"
                            },
                            16.0,
                            28.0,
                            false,
                            cx,
                        )
                        .accessibility_label(mute)
                        .tooltip(mute)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let result = this.playback.update(cx, |core, cx| core.toggle_mute(cx));
                            this.report(result, cx);
                        })),
                    )
                    .child(div().flex_1().child(ui::slider(
                        &self.volume,
                        false,
                        false,
                        "音量",
                        "tray-volume",
                        &p,
                        cx,
                    )))
                    .child(
                        div()
                            .w(px(36.0))
                            .text_right()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(format!("{:.0}%", volume * 100.0)),
                    ),
            )
            .child(
                h_flex()
                    .h(px(31.0))
                    .gap(px(5.0))
                    .items_center()
                    .rounded(px(9.0))
                    .p(px(2.0))
                    .bg(p.fill)
                    .children(
                        [
                            (PlaybackMode::Sequential, "icons/list-ordered.svg"),
                            (PlaybackMode::RepeatOne, "icons/repeat-1.svg"),
                            (PlaybackMode::RepeatAll, "icons/repeat.svg"),
                            (PlaybackMode::Shuffle, "icons/shuffle.svg"),
                        ]
                        .into_iter()
                        .map(|(choice, icon)| {
                            Control::new(("tray-mode", choice as usize), cx)
                                .h_full()
                                .flex_1()
                                .px(px(3.0))
                                .rounded(px(7.0))
                                .when(choice == mode, |button| button.bg(p.selection))
                                .toggled(choice == mode)
                                .icon(ui::glyph(icon, 16.0))
                                .accessibility_label(choice.label())
                                .tooltip(choice.label())
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    panel
                                        .playback
                                        .update(cx, |core, cx| core.set_mode(choice, cx));
                                }))
                        }),
                    ),
            )
            .child(
                h_flex()
                    .h(px(23.0))
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .text_color(p.error)
                            .children(self.error.clone()),
                    )
                    .child(
                        Control::new("tray-exit", cx)
                            .h_full()
                            .px(px(8.0))
                            .rounded(px(7.0))
                            .foreground(p.secondary)
                            .icon(ui::glyph("icons/power.svg", 13.0))
                            .label("退出")
                            .accessibility_label("退出应用")
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.hide(window, cx);
                                crate::quit_app(cx);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{HEIGHT, TrayPanel, WIDTH};
    use crate::playback::{AppServices, PlaybackMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size,
    };

    #[gpui_kit::test]
    fn compact_panel_fits_and_updates_the_shared_mode(cx: &mut TestAppContext) {
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(WIDTH), px(HEIGHT)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| TrayPanel::new(window, cx)),
            )
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |panel, cx| panel.show(window, cx));
            window.render_frame(cx);
            let panel = window.find("tray-player").bounds();
            let exit = window.find("tray-exit").bounds();
            assert!(panel.contains(&exit.center()));
            window.click(("tray-mode", PlaybackMode::Shuffle as usize), cx);
            assert_eq!(
                AppServices::ensure(cx).playback.read(cx).state().mode,
                PlaybackMode::Shuffle
            );
            window.press("escape", cx);
            assert!(view.read(cx).artwork.is_none());
        })
        .unwrap();
    }
}
