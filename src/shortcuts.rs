//! 键盘快捷键与 macOS 菜单栏。绑定、菜单项和动作处理集中在这里；真正的播放与队列操作仍走
//! 协调层既有入口，因此键盘、菜单和按钮的结果一致。
//!
//! 空格不走 KeyBinding：绑定会先于按钮的键盘激活执行，也会变成菜单的按键等价物，抢走输入框的
//! 空格。它只在根视图持有焦点时生效，所以输入框打字、Tab 选中按钮后按空格都保持原有含义。
use crate::*;
use gpui_kit::component::WindowExt as _;

actions!(
    simple_music,
    [
        PlayPause,
        NextTrack,
        PreviousTrack,
        VolumeUp,
        VolumeDown,
        ToggleMute,
        LocateCurrent,
        NavigateBack,
        NavigateForward,
        ToggleLyrics,
        OpenSettings,
        Dismiss,
    ]
);

/// 输入框内的编辑键（⌘← 回行首、Esc 清空等）优先。输入框没有处理的组合键（如 ⌘L）仍会
/// 经菜单的按键等价物触发，它们不改文字。
const NOT_EDITING: Option<&str> = Some("!Input");
pub(crate) const LYRICS_REVEAL_CONTEXT: &str = "LyricsReveal";
const VOLUME_STEP: f32 = 0.05;

/// macOS 用 ⌘，其他平台用 Ctrl。
macro_rules! primary {
    ($rest:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $rest)
        } else {
            concat!("ctrl-", $rest)
        }
    };
}

pub(crate) fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(primary!("right"), NextTrack, NOT_EDITING),
        KeyBinding::new(primary!("left"), PreviousTrack, NOT_EDITING),
        KeyBinding::new(primary!("up"), VolumeUp, NOT_EDITING),
        KeyBinding::new(primary!("down"), VolumeDown, NOT_EDITING),
        KeyBinding::new(primary!("alt-down"), ToggleMute, NOT_EDITING),
        KeyBinding::new(primary!("l"), LocateCurrent, NOT_EDITING),
        KeyBinding::new(primary!("["), NavigateBack, NOT_EDITING),
        KeyBinding::new(primary!("]"), NavigateForward, NOT_EDITING),
        KeyBinding::new(primary!(","), OpenSettings, None),
        KeyBinding::new("escape", Dismiss, NOT_EDITING),
        // 歌词过渡期间同时绘制两个页面，暂缓 Tab 遍历以免焦点进入过渡图层。
        KeyBinding::new("tab", NoAction {}, Some(LYRICS_REVEAL_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction {}, Some(LYRICS_REVEAL_CONTEXT)),
    ]);
    // 窗口内的处理在视图上，并且会拦下动作；这里只接没有窗口（或窗口不在前台）时的菜单命令。
    cx.on_action(|_: &PlayPause, cx| report(transport::Command::Toggle, cx));
    cx.on_action(|_: &NextTrack, cx| report(transport::Command::Next, cx));
    cx.on_action(|_: &PreviousTrack, cx| report(transport::Command::Previous, cx));
}

fn report(command: transport::Command, cx: &mut App) {
    if let Err(error) = transport::run(command, cx) {
        eprintln!("播放控制失败：{error}");
    }
}

/// 提示文字里的快捷键写法，与平台习惯一致。
pub(crate) fn hint(label: &str, key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("{label} · ⌘{key}")
    } else {
        format!("{label} · Ctrl+{key}")
    }
}

/// 应用菜单：让快捷键可被发现。动作发给当前窗口的主视图；没有窗口时只有播放控制仍可用。
pub(crate) fn set_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu::new("Simple Music").items([
            MenuItem::action("设置…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("退出 Simple Music", Quit),
        ]),
        Menu::new("播放控制").items([
            MenuItem::action("播放 / 暂停（空格）", PlayPause),
            MenuItem::action("下一首", NextTrack),
            MenuItem::action("上一首", PreviousTrack),
            MenuItem::separator(),
            MenuItem::action("增大音量", VolumeUp),
            MenuItem::action("减小音量", VolumeDown),
            MenuItem::action("静音 / 恢复音量", ToggleMute),
            MenuItem::separator(),
            MenuItem::action("定位到当前播放", LocateCurrent),
        ]),
        Menu::new("显示").items([
            MenuItem::action("搜索", FocusSearch),
            MenuItem::action("后退", NavigateBack),
            MenuItem::action("前进", NavigateForward),
            MenuItem::separator(),
            MenuItem::action("歌词", ToggleLyrics),
        ]),
    ]);
}

impl MusicDemo {
    /// 把快捷键动作、空格与“点击后交还焦点”接到主视图根元素上。
    pub(crate) fn with_shortcuts(&self, root: Div, cx: &mut Context<Self>) -> Div {
        let root = root
            .on_key_down(cx.listener(Self::space_toggles_playback))
            .on_action(cx.listener(|this, _: &PlayPause, window, cx| this.toggle(window, cx)))
            .on_action(cx.listener(|this, _: &NextTrack, window, cx| this.skip(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTrack, window, cx| this.skip(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &VolumeUp, window, cx| {
                this.nudge_volume(VOLUME_STEP, window, cx)
            }))
            .on_action(cx.listener(|this, _: &VolumeDown, window, cx| {
                this.nudge_volume(-VOLUME_STEP, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleMute, window, cx| {
                let result = this.playback.update(cx, |core, cx| core.toggle_mute(cx));
                this.acknowledge(result, window, cx);
            }))
            .on_action(cx.listener(|this, _: &LocateCurrent, _, cx| this.locate_current(cx)))
            .on_action(cx.listener(|this, _: &NavigateBack, window, cx| {
                this.go_history(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateForward, window, cx| {
                this.go_history(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleLyrics, window, cx| {
                if this.lyrics_open || this.current_track().is_some() {
                    this.toggle_lyrics(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)));
        self.returns_focus_on_click(root, cx)
    }

    /// 鼠标点完控件后把焦点交还主视图，否则紧接着按空格会再次触发刚点过的按钮。
    /// 输入框保留焦点；Tab 选中的按钮不受影响，因为这里只响应鼠标。
    pub(crate) fn returns_focus_on_click(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element.on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                let editing = window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Input"));
                if !editing && !this.focus.is_focused(window) {
                    window.focus(&this.focus, cx);
                }
            }),
        )
    }

    fn space_toggles_playback(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        // 长按产生的重复按键不再切换，否则会让播放来回抖动。
        if keystroke.key != "space"
            || keystroke.modifiers.modified()
            || event.is_held
            || !self.focus.is_focused(window)
        {
            return;
        }
        cx.stop_propagation();
        self.toggle(window, cx);
    }

    /// 按键和滚轮共用：钳到 0～100% 并取整，避免累计出浮点尾数。
    pub(crate) fn set_volume(&mut self, volume: f32, window: &mut Window, cx: &mut Context<Self>) {
        let volume = (volume.clamp(0.0, 1.0) * 100.0).round() / 100.0;
        let result = self.playback.update(cx, |core, cx| core.volume(volume, cx));
        self.acknowledge(result, window, cx);
    }

    /// 键盘调音量时直接给出音量读数。
    fn nudge_volume(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        let volume = (self.playback_state.volume + delta).clamp(0.0, 1.0);
        self.set_volume(volume, window, cx);
        self.show_bar_notice(format!("音量 {}%", (volume * 100.0).round() as u32), cx);
        cx.notify();
    }

    /// Esc 逐层返回：先取消确认与浮层，再收起歌词。
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_queue_drag(window, cx) {
            cx.notify();
            return;
        } else if window.has_active_dialog(cx) {
            window.close_dialog(cx);
            return;
        } else if self.qr_open() {
            self.cancel_qr(window, cx);
        } else if self.cookie_open {
            self.cookie_open = false;
        } else if self.account_open {
            self.account_open = false;
        } else if self.queue_clear_confirm {
            self.queue_clear_confirm = false;
        } else if self.track_menu.is_some() {
            self.track_menu = None;
        } else if self.collect_open() {
            self.close_collect();
        } else if self.library_sort_open {
            self.library_sort_open = false;
        } else if self.library_add_open {
            self.library_add_open = false;
        } else if self.recent_clear_confirm {
            self.recent_clear_confirm = false;
        } else if self.lyrics_open && self.lyrics_picker.open {
            self.lyrics_picker.open = false;
        } else if self.lyrics_open && self.lyrics_settings_open {
            self.lyrics_settings_open = false;
        } else if self.lyrics_open {
            self.toggle_lyrics(window, cx);
        } else {
            cx.propagate();
            return;
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 关闭所有弹出菜单。
    pub(crate) fn close_menus(&mut self) {
        self.account_open = false;
        self.library_sort_open = false;
        self.library_add_open = false;
        self.track_menu = None;
        self.lyrics_picker.open = false;
        self.lyrics_settings_open = false;
        self.close_collect();
    }

    /// 菜单打开时铺在其下的透明遮罩：点外部只关闭菜单，不穿透到底下的曲目行或按钮。
    /// 触发按钮也在遮罩下面，所以再点它同样是关闭，不会关了又开。
    pub(crate) fn menu_scrim(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let picker = self.lyrics_open && (self.lyrics_picker.open || self.lyrics_settings_open);
        (self.account_open
            || self.library_sort_open
            || self.library_add_open
            || self.track_menu.is_some()
            || self.collect_open()
            || picker)
            .then(|| {
                deferred(
                    div()
                        .id("menu-scrim")
                        .test_support()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.close_menus();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        // 遮罩挡住了下面的行；右键同样只关闭菜单，不留下点不掉的菜单。
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _, _, cx| {
                                this.close_menus();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
                .with_priority(1)
            })
    }

    /// 页面上此刻是否真的显示着曲目列表；首页、歌单列表页和热搜状态都没有。
    pub(crate) fn track_list_visible(&self) -> bool {
        !(self.lyrics_open
            || (self.on_qishui_library() && !self.on_qishui_detail())
            || self.user_playlists_open
            || self.discovery_items.is_some()
            || (self.page == Page::Explore && self.home)
            || (self.page == Page::Search
                && (self.search_page.query.is_empty()
                    || self.search_page.kind() != crate::providers::SearchKind::Songs)))
    }

    /// 当前页面列表里正在播放的那一行。
    pub(crate) fn current_row(&self, _cx: &App) -> Option<usize> {
        if self.track_list_visible() {
            self.track_list.current_row
        } else {
            None
        }
    }

    /// 定位到当前播放：在播放列表与可见的歌曲页中对齐当前曲目。
    pub(crate) fn locate_current(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.playback_state.current else {
            return;
        };
        if let Some(row) = self.current_row(cx) {
            let scroll = if self.page == Page::Search {
                self.search_page
                    .scroll(self.search_page.source, self.search_page.kind())
            } else {
                &self.tracks_scroll
            };
            scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        self.queue_scroll
            .scroll_to_item(current, ScrollStrategy::Center);
        cx.notify();
    }

    /// 曲目列表右下角的“定位到当前播放”；列表里没有当前曲目时不出现。
    pub(crate) fn locate_button(&self, row: Option<usize>, cx: &mut Context<Self>) -> Option<Div> {
        row?;
        let p = ui::palette(cx);
        Some(
            // 叠在列表上，要挡住鼠标，否则这一下点击也会落到下面的曲目行上开始播放。
            div()
                .occlude()
                .absolute()
                .right(px(12.0))
                .bottom(px(10.0))
                .child(ui::glass(
                    ui::icon_button(
                        "locate-current",
                        "icons/locate-fixed.svg",
                        15.0,
                        30.0,
                        false,
                        cx,
                    )
                    .accessibility_label("定位到当前播放")
                    .tooltip(hint("定位到当前播放", "L"))
                    .on_click(cx.listener(|this, _, _, cx| this.locate_current(cx))),
                    &p,
                    8.0,
                )),
        )
    }

    /// 普通曲目列表换页或换歌单时回到顶部；搜索使用独立的滚动句柄。
    pub(crate) fn sync_list_scroll(&mut self) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.page as u8, self.filter as u8, self.home).hash(&mut hasher);
        self.playlist
            .as_ref()
            .map(|page| page.title.as_str())
            .hash(&mut hasher);
        self.discovery_title.hash(&mut hasher);
        let identity = hasher.finish();
        if std::mem::replace(&mut self.list_identity, identity) != identity {
            self.tracks_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        // 歌词暂时隐藏浏览内容，只有实际换页才重置歌单架、账号与热搜的滚动位置。
        (self.user_playlists_open, self.library_source).hash(&mut hasher);
        let identity = hasher.finish();
        if std::mem::replace(&mut self.browse_identity, identity) != identity {
            self.playlists_scroll = Default::default();
            self.browse_scroll = Default::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{VOLUME_STEP, bind};
    use crate::MusicDemo;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext, Entity, Focusable, TestAppContext, Window, WindowOptions,
    };

    fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<MusicDemo>) {
        cx.update(gpui_kit::init);
        cx.update(bind);
        cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MusicDemo::new(window, cx))
            })
            .unwrap()
        })
    }

    fn with_queue(view: &Entity<MusicDemo>, window: &mut Window, cx: &mut App) {
        view.update(cx, |view, cx| {
            let tracks = crate::library::demo_tracks();
            view.playback
                .update(cx, |core, cx| core.enqueue(tracks, false, cx))
                .unwrap();
            view.receive_playback(window, cx);
        });
    }

    // 全局兜底不能和视图上的处理叠加，否则一次按键跳两首；关窗后菜单命令仍要可用。
    #[gpui_kit::test]
    fn skip_runs_once_with_a_window_and_still_works_without_one(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        let playback = cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            let playback = view.read(cx).playback.clone();
            let before = playback.read(cx).state().current.unwrap();
            let focus = view.read(cx).focus.clone();
            focus.dispatch_action(&super::NextTrack, window, cx);
            assert_eq!(playback.read(cx).state().current, Some(before + 1));
            window.remove_window();
            playback
        });
        let playback = playback.unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.windows().is_empty());
            let before = playback.read(cx).state().current.unwrap();
            cx.dispatch_action(&super::NextTrack);
            assert_eq!(playback.read(cx).state().current, Some(before + 1));
        });
    }

    #[gpui_kit::test]
    fn space_toggles_only_with_root_focus_and_not_while_typing(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            let session = view.read(cx).playback_state.session;
            let restored = view.read(cx).playback_state.restored;
            assert!(restored, "入队后处于未开始播放的恢复态");
            window.press("space", cx);
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            assert!(
                !view.read(cx).playback_state.restored
                    || view.read(cx).playback_state.session != session,
                "根焦点下空格走播放/暂停"
            );

            // 输入框聚焦时空格只是文字。
            let session = view.read(cx).playback_state.session;
            window.click("search-tab", cx);
            window.render_frame(cx);
            window.click("search", cx);
            window.press("space", cx);
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            assert_eq!(view.read(cx).playback_state.session, session);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn playlist_is_always_visible_and_scroll_does_not_move_the_controls(cx: &mut TestAppContext) {
        use gpui_kit::{ScrollDelta, point, px};

        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("queue-body").visible());
            assert!(window.find("queue-count").visible());
            assert!(window.try_find("queue-toggle").is_none());
            assert!(window.try_find(("queue-row", 0usize)).is_none());
            let controls = ["cover-lyrics", "progress-line", "play-pause", "mute"];
            let bounds = controls.map(|id| window.find(id).bounds());

            with_queue(&view, window, cx);
            window.render_frame(cx);
            assert!(window.find(("queue-row", 0usize)).visible());
            for y in [-20.0, 20.0] {
                window.scroll("queue-body", ScrollDelta::Pixels(point(px(0.0), px(y))), cx);
            }
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.find("queue-body").visible());
            assert_eq!(controls.map(|id| window.find(id).bounds()), bounds);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn playlist_scrollbar_drags_to_the_end_and_locate_keeps_lyrics_open(cx: &mut TestAppContext) {
        use gpui_kit::{point, px};

        let (handle, view) = open(cx);
        let count = 451;
        cx.update_window(handle, |_, window, cx| {
            cx.set_global(crate::ui::InterfaceStyle::FrostedGlass);
            crate::ui::init_theme(cx);
            let playback = view.read(cx).playback.clone();
            let track = crate::library::demo_tracks().remove(0);
            playback
                .update(cx, |core, cx| core.enqueue(vec![track; count], false, cx))
                .unwrap();
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            window.render_frame(cx);
            assert!(window.find("queue-count").visible());
            assert_eq!(view.read(cx).playback_state.queue.len(), count);
            assert!(window.try_find(("queue-row", count - 1)).is_none());
            let list = view.read(cx).queue_scroll.0.borrow().base_handle.bounds();
            let x = list.right() + px(6.0);
            window.drag(
                point(x, list.top() + px(8.0)),
                point(x, list.bottom() - px(1.0)),
                cx,
            );
            window.render_frame(cx);
            assert!(window.find(("queue-row", count - 1)).visible());
            assert_eq!(view.read(cx).playback_state.current, Some(0));

            cx.set_reduce_motion(true);
            window.click("cover-lyrics", cx);
            window.render_frame(cx);
            assert!(window.find("lyrics-view").visible());
            window.click("queue-locate", cx);
            window.render_frame(cx);
            assert!(window.find(("queue-row", 0usize)).visible());
            assert!(view.read(cx).lyrics_open);
            assert!(window.find("lyrics-view").visible());
            window.click("cover-lyrics", cx);
            assert!(!view.read(cx).lyrics_open);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn mouse_click_takes_focus_back_from_a_tabbed_button(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            window.press("tab", cx);
            assert!(
                !view.read(cx).focus.is_focused(window),
                "Tab 选中了某个控件"
            );
            let mode = view.read(cx).playback.read(cx).state().mode;
            window.click("playback-mode", cx);
            let clicked = view.read(cx).playback.read(cx).state().mode;
            assert!(clicked != mode);
            assert!(
                view.read(cx).focus.is_focused(window),
                "鼠标点击后焦点回到主视图"
            );
            window.press("space", cx);
            assert!(
                view.read(cx).playback.read(cx).state().mode == clicked,
                "空格不再重复点播放模式按钮"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn escape_closes_one_layer_at_a_time(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            view.update(cx, |view, _| {
                view.lyrics_open = true;
                view.lyrics_settings_open = true;
                view.account_open = true;
            });
            window.render_frame(cx);
            window.press("escape", cx);
            assert!(!view.read(cx).account_open);
            assert!(view.read(cx).lyrics_settings_open && view.read(cx).lyrics_open);
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_settings_open);
            assert!(view.read(cx).lyrics_open);
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_open);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn outside_click_only_closes_the_menu_and_trigger_does_not_reopen(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            window.click("account", cx);
            assert!(view.read(cx).account_open);
            let page = view.read(cx).page;
            // 点在“资料库”的位置：关闭菜单，但不穿透去换页。
            let library = window.find("library").bounds().center();
            window.click_at("menu-scrim", library, cx);
            assert!(!view.read(cx).account_open, "点外部关闭");
            assert!(view.read(cx).page == page, "点击不穿透");

            window.click("account", cx);
            assert!(view.read(cx).account_open);
            let trigger = window.find("account").bounds().center();
            window.click_at("menu-scrim", trigger, cx);
            assert!(!view.read(cx).account_open, "再点按钮是关闭，不是关了又开");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn account_menu_lists_every_platform_and_login_layers_close_one_by_one(
        cx: &mut TestAppContext,
    ) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // 账号菜单不换页：在任何页面点头像都列出全部平台。
            window.click("account", cx);
            window.render_frame(cx);
            assert!(view.read(cx).account_open);
            for id in ["login-netease", "login-qq", "login-qishui", "cookie-login"] {
                assert!(window.find(id).visible(), "{id}");
            }
            // Cookie 登录是独立的居中弹层，打开时菜单收起。
            window.click("cookie-login", cx);
            window.render_frame(cx);
            assert!(!view.read(cx).account_open && view.read(cx).cookie_open);
            window.find("apply-cookie");
            window.click("cookie-qq", cx);
            assert_eq!(view.read(cx).cookie_source, crate::OnlineSource::Qq);
            window.press("escape", cx);
            assert!(!view.read(cx).cookie_open);

            // 预置一张已过期的 QQ 扫码弹层，测试不发网络请求。
            let stale = |method| crate::QrPanel {
                target: crate::QrTarget::Qq(method),
                width: 0,
                modules: std::sync::Arc::new(Vec::new()),
                phase: crate::QrPhase::Stale("二维码已过期".into()),
                login: None,
            };
            view.update(cx, |view, _| {
                view.account_open = true;
                view.qr = Some(stale(crate::QqMethod::Wechat));
            });
            window.render_frame(cx);
            for id in ["qr-dialog", "qr-retry", "qr-method-qq", "qr-method-wechat"] {
                assert!(window.find(id).visible(), "{id}");
            }
            // Esc 先关扫码弹层，再关账号菜单。
            window.press("escape", cx);
            assert!(!view.read(cx).qr_open());
            assert!(view.read(cx).account_open);
            window.press("escape", cx);
            assert!(!view.read(cx).account_open);
            // 点弹层内部不关闭，关闭按钮关闭。
            view.update(cx, |view, _| view.qr = Some(stale(crate::QqMethod::Qq)));
            window.render_frame(cx);
            window.click("qr-status", cx);
            assert!(view.read(cx).qr_open());
            window.click("qr-close", cx);
            assert!(!view.read(cx).qr_open());
            window.render_frame(cx);
            assert!(window.try_find("qr-dialog").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn locate_button_click_does_not_reach_the_track_row_below(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                let tracks = crate::library::demo_tracks();
                view.select_filter(crate::Filter::Recent, cx);
                view.recent = std::sync::Arc::new((0..40).map(|_| tracks[0].clone()).collect());
                view.rebuild_track_list();
                view.playback
                    .update(cx, |core, cx| {
                        core.enqueue(vec![tracks[0].clone()], false, cx)
                    })
                    .unwrap();
                view.receive_playback(window, cx);
            });
            window.render_frame(cx);
            assert_eq!(view.read(cx).current_row(cx), Some(0));
            let session = view.read(cx).playback_state.session;
            window.click("locate-current", cx);
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            assert_eq!(view.read(cx).playback_state.session, session, "不换歌");
            assert_eq!(view.read(cx).playback_state.queue.len(), 1, "不替换队列");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn shortcuts_still_work_after_entering_lyrics_from_the_search_box(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            window.click("search-tab", cx);
            window.render_frame(cx);
            window.click("search", cx);
            window.render_frame(cx);
            window.click("cover-lyrics", cx);
            assert!(view.read(cx).lyrics_open);
            window.press("escape", cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(view.read(cx).page == crate::Page::Search);
            window.click("cover-lyrics", cx);
            assert!(view.read(cx).lyrics_open);
            let focus = view.read(cx).focus.clone();
            focus.dispatch_action(&crate::FocusSearch, window, cx);
            window.render_frame(cx);
            assert!(!view.read(cx).lyrics_open);
            assert!(view.read(cx).page == crate::Page::Search);
            assert!(
                view.read(cx)
                    .search
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn escape_closes_the_menu_instead_of_clearing_the_search_box(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            window.click("search-tab", cx);
            window.render_frame(cx);
            window.click("search", cx);
            window.render_frame(cx);
            window.click("account", cx);
            assert!(view.read(cx).account_open);
            window.press("escape", cx);
            assert!(!view.read(cx).account_open);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn volume_shortcuts_step_and_clamp(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let primary = if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            };
            let start = view.read(cx).playback_state.volume;
            window.press(&format!("{primary}-down"), cx);
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            let lowered = view.read(cx).playback_state.volume;
            assert!((start - lowered - VOLUME_STEP).abs() < 0.011);
            view.update(cx, |view, cx| view.set_volume(5.0, window, cx));
            view.update(cx, |view, cx| view.receive_playback(window, cx));
            assert_eq!(view.read(cx).playback_state.volume, 1.0);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn locate_scrolls_to_a_listed_track_or_falls_back_to_the_queue(cx: &mut TestAppContext) {
        let (handle, view) = open(cx);
        cx.update_window(handle, |_, window, cx| {
            with_queue(&view, window, cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).current_row(cx), None, "首页没有曲目行");
            view.update(cx, |view, cx| view.locate_current(cx));
            window.render_frame(cx);
            assert!(window.find(("queue-row", 0usize)).visible());
        })
        .unwrap();
    }
}
