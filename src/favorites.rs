//! 播放岛的网易红心与收藏到歌单：仅对网易在线曲目且已登录时写入账号，其余来源保留本机喜欢。
//! 写入等待平台回执后才改变界面；账号 epoch 变化后丢弃旧结果。
use crate::*;
use domain::NeteaseSongId;
use providers::UserPlaylist;
use std::{collections::HashSet, time::Instant};

#[derive(Default)]
pub(crate) struct Favorites {
    // 已为该 epoch 发起过红心列表读取；None 表示未登录或尚未读取。
    likes_key: Option<u64>,
    likes: Option<HashSet<String>>,
    // 读取失败后的最早重试时间，避免每帧重试。
    likes_retry_at: Option<Instant>,
    like_pending: Option<String>,
    collect_open: bool,
    collect_key: Option<u64>,
    collect_loading: bool,
    collect_targets: Vec<UserPlaylist>,
    collect_error: Option<String>,
    collect_pending: Option<String>,
    notice: Option<String>,
    notice_text: String,
    notice_sequence: u64,
    // 用户在当前曲目上确认生效的最近一次喜欢切换（序号, 时刻）。只有刚生效的切换才播放红心动效，
    // 切歌、启动或从歌词页返回重新挂载听歌台时直接呈现状态。
    heart_toggled: Option<(u64, Instant)>,
}

impl MusicDemo {
    fn current_netease_song(&self) -> Option<NeteaseSongId> {
        match &self.current_track()?.input {
            AudioInput::Online(library::OnlineTrack::Netease { song_id }) => Some(song_id.clone()),
            _ => None,
        }
    }

    // 当前曲目走网易账号红心（Some(是否红心)），否则走本机喜欢（None）。
    fn netease_heart(&self) -> Option<bool> {
        let song = self.current_netease_song()?;
        if !self.providers.has_cookie(OnlineSource::Netease) {
            return None;
        }
        Some(
            self.favorites
                .likes
                .as_ref()
                .is_some_and(|likes| likes.contains(song.as_str())),
        )
    }

    pub(crate) fn ensure_netease_likes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = OnlineSource::Netease;
        if !self.providers.has_cookie(source) {
            if self.favorites.likes_key.take().is_some() {
                self.favorites.likes = None;
                self.favorites.collect_key = None;
                self.favorites.collect_targets.clear();
                self.favorites.collect_open = false;
            }
            return;
        }
        let epoch = self.providers.epoch(source);
        // 只在播放网易曲目时读取，避免未用到时请求账号数据。
        if self.favorites.likes_key == Some(epoch)
            || self.current_netease_song().is_none()
            || self
                .favorites
                .likes_retry_at
                .is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        self.favorites.likes_retry_at = None;
        self.favorites.likes_key = Some(epoch);
        self.favorites.likes = None;
        let providers = self.providers.clone();
        let task = crate::io_pool::run(move || providers.netease_liked_ids(epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if this.favorites.likes_key != Some(epoch)
                    || !this.providers.is_current(source, epoch)
                {
                    return;
                }
                match result {
                    Ok(likes) => this.favorites.likes = Some(likes),
                    Err(error) => {
                        // 允许稍后重读；点击红心可立即重试。
                        this.favorites.likes_key = None;
                        this.favorites.likes_retry_at =
                            Some(Instant::now() + Duration::from_secs(30));
                        this.show_bar_notice(format!("红心状态读取失败：{error}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn mark_heart_toggled(&mut self) {
        let sequence = self
            .favorites
            .heart_toggled
            .map_or(1, |(sequence, _)| sequence + 1);
        self.favorites.heart_toggled = Some((sequence, Instant::now()));
    }

    fn toggle_current_heart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(liked) = self.netease_heart() else {
            if let Some(track) = self.current_track().cloned() {
                self.toggle_track_liked(track, cx);
                self.mark_heart_toggled();
            }
            return;
        };
        if self.favorites.like_pending.is_some() {
            return;
        }
        let epoch = self.providers.epoch(OnlineSource::Netease);
        let Some(song) = self.current_netease_song() else {
            return;
        };
        if self.favorites.likes_key != Some(epoch) {
            // 上次读取失败：清除退避，下一帧重新读取。
            self.favorites.likes_retry_at = None;
            self.show_bar_notice("正在重新读取红心状态，请稍后再试".into(), cx);
            cx.notify();
            return;
        }
        if self.favorites.likes.is_none() {
            self.show_bar_notice("红心状态仍在读取，请稍后再试".into(), cx);
            return;
        }
        let target = !liked;
        self.favorites.like_pending = Some(song.as_str().to_string());
        let providers = self.providers.clone();
        let request = song.clone();
        let task =
            crate::io_pool::run(move || providers.netease_set_liked(&request, target, epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                this.favorites.like_pending = None;
                if this.favorites.likes_key != Some(epoch)
                    || !this.providers.is_current(OnlineSource::Netease, epoch)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        if let Some(likes) = this.favorites.likes.as_mut() {
                            if target {
                                likes.insert(song.as_str().to_string());
                            } else {
                                likes.remove(song.as_str());
                            }
                        }
                        // 回执到达时已切到别的歌，则只更新记录，不在新歌的红心上播放动效。
                        if this.current_netease_song().as_ref() == Some(&song) {
                            this.mark_heart_toggled();
                        }
                    }
                    Err(error) => this.show_bar_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn toggle_collect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.favorites.collect_open = !self.favorites.collect_open;
        window.focus(&self.focus, cx);
        let source = OnlineSource::Netease;
        let epoch = self.providers.epoch(source);
        if !self.favorites.collect_open
            || (self.favorites.collect_key == Some(epoch) && self.favorites.collect_error.is_none())
            || !self.providers.has_cookie(source)
        {
            cx.notify();
            return;
        }
        self.favorites.collect_key = Some(epoch);
        self.favorites.collect_loading = true;
        self.favorites.collect_error = None;
        self.favorites.collect_targets.clear();
        let providers = self.providers.clone();
        let task = crate::io_pool::run(move || providers.netease_collect_targets(epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                if this.favorites.collect_key != Some(epoch)
                    || !this.providers.is_current(source, epoch)
                {
                    return;
                }
                this.favorites.collect_loading = false;
                match result {
                    Ok(targets) => this.favorites.collect_targets = targets,
                    Err(error) => this.favorites.collect_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn collect_current(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(song), Some(epoch)) = (self.current_netease_song(), self.favorites.collect_key)
        else {
            return;
        };
        let Some(target) = self.favorites.collect_targets.get(index) else {
            return;
        };
        if self.favorites.collect_pending.is_some() {
            return;
        }
        let (playlist, title) = (target.id.clone(), target.title.clone());
        self.favorites.collect_pending = Some(playlist.clone());
        let providers = self.providers.clone();
        let task = crate::io_pool::run(move || providers.netease_collect(&playlist, &song, epoch));
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            view.update(cx, |this, cx| {
                this.favorites.collect_pending = None;
                if !this.providers.is_current(OnlineSource::Netease, epoch) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        this.favorites.collect_open = false;
                        // 歌单曲目数已变，下次打开重新读取。
                        this.favorites.collect_key = None;
                        this.show_bar_notice(format!("已收藏到「{title}」"), cx);
                    }
                    Err(error) => this.show_bar_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // 播放岛上方的一次性提示，4 秒后自动收起；不建立常驻计时。
    pub(crate) fn show_bar_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.favorites.notice_text = text.clone();
        self.favorites.notice = Some(text);
        self.favorites.notice_sequence += 1;
        let sequence = self.favorites.notice_sequence;
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            view.update(cx, |this, cx| {
                if this.favorites.notice_sequence == sequence {
                    this.favorites.notice = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn heart_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let track = self.current_track();
        let netease = self.netease_heart();
        let liked = netease.unwrap_or_else(|| track.is_some_and(|track| track.liked));
        let pending = self.favorites.like_pending.is_some();
        let label = match (netease.is_some(), liked) {
            (true, true) => "取消红心",
            (true, false) => "红心（同步网易云）",
            (false, true) => "取消本机喜欢",
            (false, false) => "本机喜欢",
        };
        // 喜欢状态以平台回执或本机记录为准；等待回执期间禁用，不提前显示成功。
        // 用户的切换生效后，变为喜欢时红心轻弹一次、取消时淡入空心；等待中不播放确认动效。
        // 动效只在切换生效后的短窗口内出现（动效本身约 320ms）。
        let toggled = self
            .favorites
            .heart_toggled
            .filter(|(_, at)| at.elapsed() < Duration::from_millis(600))
            .map(|(sequence, _)| ElementId::NamedInteger("like-current-glyph".into(), sequence));
        ui::swap_icon_button(
            "like-current",
            if liked {
                "interface/heart-filled.svg"
            } else {
                "interface/heart.svg"
            },
            16.0,
            30.0,
            false,
            liked.then_some(p.like),
            match (toggled, liked) {
                (None, _) => motion::Swap::None,
                (Some(glyph), true) => motion::Swap::Pop(glyph),
                (Some(glyph), false) => motion::Swap::Fade(glyph),
            },
            cx,
        )
        .flex_shrink_0()
        .accessibility_label(label)
        .tooltip(if pending {
            "正在等待平台确认…"
        } else {
            label
        })
        .toggled(liked)
        .disabled(track.is_none() || pending)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_current_heart(window, cx)))
        .into_any_element()
    }

    pub(crate) fn collect_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.current_netease_song().is_some()
            && self.providers.has_cookie(OnlineSource::Netease);
        let label = if ready {
            "收藏到网易歌单"
        } else {
            "收藏到歌单：登录网易云并播放网易歌曲后可用"
        };
        ui::icon_button(
            "add-current",
            "icons/circle-plus.svg",
            16.0,
            30.0,
            self.favorites.collect_open,
            cx,
        )
        .flex_shrink_0()
        .accessibility_label(label)
        .tooltip(label)
        .toggled(self.favorites.collect_open)
        .disabled(!ready)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_collect(window, cx)))
        .into_any_element()
    }

    pub(crate) fn close_collect(&mut self) {
        self.favorites.collect_open = false;
    }

    // 弹层只显示当前账号读取的歌单；换账号后旧列表不再出现。
    pub(crate) fn collect_open(&self) -> bool {
        self.favorites.collect_open
            && self.favorites.collect_key == Some(self.providers.epoch(OnlineSource::Netease))
            && self.current_netease_song().is_some()
            && self.providers.has_cookie(OnlineSource::Netease)
    }

    pub(crate) fn collect_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ui::palette(cx);
        let pending = self.favorites.collect_pending.as_deref();
        let status = |text: String| {
            div()
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(p.secondary)
                .child(text)
        };
        let body = if self.favorites.collect_loading {
            status("正在读取我创建的歌单…".into()).into_any_element()
        } else if let Some(error) = &self.favorites.collect_error {
            status(error.clone()).into_any_element()
        } else if self.favorites.collect_targets.is_empty() {
            status("还没有自己创建的歌单".into()).into_any_element()
        } else {
            v_flex()
                .id("collect-targets")
                .max_h(px(320.0))
                .overflow_y_scroll()
                .gap(px(2.0))
                .children(self.favorites.collect_targets.iter().enumerate().map(
                    |(index, playlist)| {
                        let busy = pending == Some(playlist.id.as_str());
                        h_flex()
                            .id(("collect-target", index))
                            .relative()
                            .h(px(46.0))
                            .px(px(6.0))
                            .gap(px(10.0))
                            .rounded(px(8.0))
                            // 写入期间只保留等待中的一项高亮，其余不可再次提交。
                            .when(pending.is_none(), |row| {
                                row.cursor_pointer()
                                    .active(move |row| row.bg(p.pressed))
                                    .on_hover(self.hover_listener(("collect-target", index), cx))
                                    .child(self.veil(
                                        ("collect-target", index),
                                        8.0,
                                        p.hover,
                                        p.pressed,
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.collect_current(index, window, cx)
                                    }))
                            })
                            .when(pending.is_some() && !busy, |row| row.opacity(0.5))
                            .when(busy, |row| row.bg(p.selection))
                            .child(self.cover(
                                playlist.cover_url.as_deref(),
                                0x8e8e93,
                                34.0,
                                6.0,
                                cx,
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .truncate()
                                            .child(playlist.title.clone()),
                                    )
                                    .child(
                                        div().text_size(px(11.0)).text_color(p.secondary).child(
                                            if busy {
                                                "正在收藏…".to_string()
                                            } else {
                                                playlist.count.map_or("—".into(), |count| {
                                                    format!("{count} 首")
                                                })
                                            },
                                        ),
                                    ),
                            )
                    },
                ))
                .into_any_element()
        };
        ui::popover(
            v_flex()
                .id("collect-menu")
                .occlude()
                .w(px(280.0))
                .p(px(6.0))
                .gap(px(2.0)),
            &p,
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.secondary)
                .child("收藏到网易歌单"),
        )
        .child(body)
        .into_any_element()
    }

    /// 播放条上方的短暂回执：写入成功或失败都以真实结果为准。
    pub(crate) fn bar_notice(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let progress =
            motion::menu_presence("bar-notice", self.favorites.notice.is_some(), window, cx)?;
        // 退场时文字已清除，继续显示最后一条直到淡出结束。
        let text = self.favorites.notice_text.clone();
        let p = ui::palette(cx);
        Some(
            ui::popover(div().px(px(14.0)).py(px(7.0)), &p)
                .text_size(px(12.0))
                .text_color(p.text)
                .child(text)
                .into_any_element(),
        )
        .map(|notice| motion::notice_frame(notice, progress).into_any_element())
    }
}
