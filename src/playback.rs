//! 应用级播放协调。窗口只持有投影和控制句柄，自动走序不依赖窗口计时器。
use crate::{
    audio::{AudioHandle, Snapshot},
    library::{OnlineSource, Track},
    library_state::LibraryState,
    persistence::Persistence,
    providers::{Providers, qishui::QishuiAccount},
    storage::{Archive, Startup},
};
use gpui_kit::{App, AppContext, Context, Entity, Global, Task};
use std::{collections::hash_map::RandomState, hash::BuildHasher, sync::Arc, time::Duration};

#[derive(Clone)]
pub struct AppServices {
    pub providers: Providers,
    pub playback: Entity<PlaybackCore>,
    pub library: Entity<LibraryState>,
    pub persistence: Option<Entity<Persistence>>,
}

impl Global for AppServices {}

impl AppServices {
    pub fn ensure(cx: &mut App) -> Self {
        if !cx.has_global::<Self>() {
            let providers = Providers::default();
            let playback = cx.new(|_| PlaybackCore::new(providers.clone()));
            let library = cx.new(|_| LibraryState::new());
            // 最近播放随应用级播放会话记录，不依赖窗口是否可见；音频真正开始播放才算一次，
            // 加载失败、存档恢复的暂停态都不记，同一会话内暂停/继续也不重复记。
            let mut recorded = 0;
            cx.observe(&playback, {
                let library = library.clone();
                move |playback, cx| {
                    let state = playback.read(cx).state();
                    if state.loading()
                        || !state.snapshot.playing
                        || state.current.is_none()
                        || state.session == recorded
                    {
                        return;
                    }
                    recorded = state.session;
                    if let Some(track) = state.current_track().cloned() {
                        library.update(cx, |library, cx| library.record_play(&track, cx));
                    }
                }
            })
            .detach();
            cx.set_global(Self {
                providers,
                playback,
                library,
                persistence: None,
            });
        }
        cx.global::<Self>().clone()
    }

    pub fn install_storage(startup: Startup, cx: &mut App) {
        let services = Self::ensure(cx);
        cx.set_global(startup.archive.scene_order.clone());
        cx.set_global(startup.archive.interface_style);
        cx.set_global(startup.archive.lyrics_size);
        services.library.update(cx, |library, cx| {
            library.restore(startup.archive.library.clone(), cx);
            library.restore_recent(startup.archive.recent.clone(), cx);
            library.restore_searches(startup.archive.searches.clone(), cx);
        });
        services
            .playback
            .update(cx, |core, cx| core.restore(&startup.archive, cx));
        let persistence =
            cx.new(|cx| Persistence::new(startup, services.playback, services.library, cx));
        cx.global_mut::<Self>().persistence = Some(persistence);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackMode {
    #[default]
    Sequential,
    RepeatOne,
    RepeatAll,
    Shuffle,
}

impl PlaybackMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sequential => "顺序播放",
            Self::RepeatOne => "单曲循环",
            Self::RepeatAll => "列表循环",
            Self::Shuffle => "随机播放",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Sequential => Self::RepeatOne,
            Self::RepeatOne => Self::RepeatAll,
            Self::RepeatAll => Self::Shuffle,
            Self::Shuffle => Self::Sequential,
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::RepeatOne => "repeat_one",
            Self::RepeatAll => "repeat_all",
            Self::Shuffle => "shuffle",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "sequential" => Some(Self::Sequential),
            "repeat_one" => Some(Self::RepeatOne),
            "repeat_all" => Some(Self::RepeatAll),
            "shuffle" => Some(Self::Shuffle),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct PlaybackState {
    pub queue: Arc<Vec<Track>>,
    pub current: Option<usize>,
    pub session: u64,
    pub pending: u64,
    pub snapshot: Snapshot,
    pub volume: f32,
    pub resume_volume: f32,
    pub mode: PlaybackMode,
    pub shuffle_order: Arc<Vec<usize>>,
    pub restored: bool,
}

impl PlaybackState {
    pub fn current_track(&self) -> Option<&Track> {
        self.current.and_then(|index| self.queue.get(index))
    }

    pub fn loading(&self) -> bool {
        self.current.is_some() && self.session != self.snapshot.session
    }
}

const RADIO_LOOKAHEAD: usize = 3;
const RADIO_HISTORY: usize = 30;
const MAX_RADIO_BATCH: usize = 100;

struct QishuiRadio {
    mode: String,
    epoch: u64,
    // 即使随后重新选择同一模式，前一次请求也不能修改新队列。
    start_session: u64,
    attempted_session: Option<u64>,
    retry_after: Option<std::time::Instant>,
    task: Option<Task<()>>,
}

pub struct PlaybackCore {
    qishui: Arc<QishuiAccount>,
    radio: Option<QishuiRadio>,
    audio: AudioHandle,
    state: PlaybackState,
    poll_task: Option<Task<()>>,
}

impl PlaybackCore {
    fn new(providers: Providers) -> Self {
        Self {
            qishui: providers.qishui.clone(),
            audio: AudioHandle::new(providers, 0.35),
            state: PlaybackState {
                queue: Arc::new(Vec::new()),
                current: None,
                session: 0,
                pending: 0,
                snapshot: Snapshot::default(),
                volume: 0.35,
                resume_volume: 0.35,
                mode: PlaybackMode::default(),
                shuffle_order: Arc::new(Vec::new()),
                restored: false,
            },
            radio: None,
            poll_task: None,
        }
    }

    pub fn state(&self) -> &PlaybackState {
        &self.state
    }

    fn restore(&mut self, archive: &Archive, cx: &mut Context<Self>) {
        self.radio = None;
        self.state.queue = archive.queue.clone();
        self.state.current = archive.current;
        self.state.volume = archive.volume;
        self.state.resume_volume = archive.resume_volume;
        self.state.mode = archive.mode;
        self.state.shuffle_order = archive.shuffle_order.clone();
        self.state.restored = archive.current.is_some();
        let duration = self.state.current_track().and_then(|track| track.duration);
        let position = crate::domain::resume_position(archive.position, duration);
        self.state.snapshot = Snapshot {
            position,
            duration,
            ..Snapshot::default()
        };
        // 设置音量不会打开输出设备或解析在线音频。
        if let Ok(revision) = self.audio.volume(archive.volume) {
            self.state.pending = revision;
        }
        cx.notify();
    }

    pub fn play_list(
        &mut self,
        queue: Vec<Track>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if queue.len() > crate::storage::MAX_TRACKS {
            return Err("队列最多支持 20000 首，请分批播放".into());
        }
        let input = queue.get(index).ok_or("播放位置已失效")?.input.clone();
        let session = self.audio.load(input)?;
        self.radio = None;
        self.state.queue = Arc::new(queue);
        self.reset_order(Some(index));
        self.started(index, session, cx);
        Ok(())
    }

    pub(crate) fn play_qishui_mode(
        &mut self,
        mode: String,
        tracks: Vec<Track>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.qishui.mode_epoch() != epoch {
            return Err("汽水账号已变化，请重新选择听歌模式".into());
        }
        if tracks.len() > MAX_RADIO_BATCH {
            return Err("汽水音乐返回的推荐歌曲过多".into());
        }
        self.play_list(tracks, 0, cx)?;
        self.radio = Some(QishuiRadio {
            mode,
            epoch,
            start_session: self.state.session,
            attempted_session: None,
            retry_after: None,
            task: None,
        });
        self.refill_radio(cx);
        Ok(())
    }

    pub(crate) fn qishui_mode(&self) -> Option<&str> {
        self.radio
            .as_ref()
            .filter(|radio| radio.epoch == self.qishui.mode_epoch())
            .map(|radio| radio.mode.as_str())
    }

    /// 返回当前曲目在实际播放顺序中的位置。单曲循环不需要预取。
    fn radio_cursor(&self) -> Option<usize> {
        let current = self.state.current?;
        match self.state.mode {
            PlaybackMode::Shuffle => self
                .state
                .shuffle_order
                .iter()
                .position(|index| *index == current),
            PlaybackMode::RepeatOne => None,
            _ => Some(current),
        }
    }

    fn refill_radio(&mut self, cx: &mut Context<Self>) {
        let Some(radio) = &self.radio else { return };
        if radio.epoch != self.qishui.mode_epoch() {
            self.radio = None;
            return;
        }
        if radio.task.is_some()
            || radio.attempted_session == Some(self.state.session)
            || radio
                .retry_after
                .is_some_and(|time| time > std::time::Instant::now())
            || !self.radio_cursor().is_some_and(|cursor| {
                self.state.queue.len().saturating_sub(cursor + 1) <= RADIO_LOOKAHEAD
            })
        {
            return;
        }
        let account = self.qishui.clone();
        let (mode, epoch, start) = (radio.mode.clone(), radio.epoch, radio.start_session);
        let request = crate::io_pool::run(move || account.mode_tracks(epoch, &mode, false));
        let radio = self.radio.as_mut().unwrap();
        radio.retry_after = None;
        radio.attempted_session = Some(self.state.session);
        radio.task = Some(cx.spawn(async move |core, cx| {
            let response = request.await;
            core.update(cx, |core, cx| core.receive_radio(start, response, cx))
                .ok();
        }));
    }

    fn receive_radio(
        &mut self,
        start: u64,
        response: Result<Vec<Track>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(radio) = self
            .radio
            .as_mut()
            .filter(|radio| radio.start_session == start)
        else {
            return;
        };
        if radio.epoch != self.qishui.mode_epoch() {
            self.radio = None;
            cx.notify();
            return;
        }
        radio.task = None;
        let Some(cursor) = self.radio_cursor() else {
            return;
        };
        if self.state.queue.len().saturating_sub(cursor + 1) > RADIO_LOOKAHEAD {
            return;
        }
        // 优先当前历史之外的推荐；游客曲库较小时允许重新推荐已经播完的歌。
        let order = if self.state.mode == PlaybackMode::Shuffle {
            self.state.shuffle_order.to_vec()
        } else {
            (0..self.state.queue.len()).collect()
        };
        let discard = cursor.saturating_sub(RADIO_HISTORY);
        let mut additions = Vec::new();
        let mut repeats = Vec::new();
        for track in response
            .unwrap_or_default()
            .into_iter()
            .take(MAX_RADIO_BATCH)
        {
            if order[cursor..]
                .iter()
                .any(|index| self.state.queue[*index].same_song(&track))
            {
                continue;
            }
            let target = if order[discard..cursor]
                .iter()
                .any(|index| self.state.queue[*index].same_song(&track))
            {
                &mut repeats
            } else {
                &mut additions
            };
            if !target.iter().any(|old: &Track| old.same_song(&track)) {
                target.push(track);
            }
        }
        if additions.is_empty() {
            additions = repeats;
        }
        if additions.is_empty() {
            self.radio.as_mut().unwrap().retry_after =
                Some(std::time::Instant::now() + Duration::from_secs(30));
            return;
        }
        if let Some(services) = cx.try_global::<AppServices>() {
            crate::library::sync_liked(services.library.read(cx).tracks(), &mut additions);
        }
        // 同步裁剪实体队列和随机索引。保留窗口看到的曲序与当前项，补歌不会重载音频。
        if discard > 0 {
            let mut removed = order[..discard].to_vec();
            removed.sort_unstable();
            let remap = |index: usize| index - removed.partition_point(|&old| old < index);
            let queue = Arc::make_mut(&mut self.state.queue);
            let mut indices = 0..queue.len();
            queue.retain(|_| removed.binary_search(&indices.next().unwrap()).is_err());
            self.state.current = Some(remap(order[cursor]));
            self.state.shuffle_order =
                Arc::new(order[discard..].iter().copied().map(remap).collect());
        }
        self.ensure_order();
        let queue = Arc::make_mut(&mut self.state.queue);
        let first = queue.len();
        queue.extend(additions);
        Arc::make_mut(&mut self.state.shuffle_order).extend(first..queue.len());
        // 在尾曲正常结束后才收到下一批时，唤醒既有 EOF 走序；暂停与 Stop 仍保持原状。
        if self.state.snapshot.ended {
            self.watch(cx);
        }
        cx.notify();
    }

    pub fn enqueue(
        &mut self,
        tracks: Vec<Track>,
        next: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if tracks.is_empty() {
            return Ok(());
        }
        if tracks.len() > crate::storage::MAX_TRACKS.saturating_sub(self.state.queue.len()) {
            return Err("队列最多支持 20000 首，请先移除部分歌曲".into());
        }
        self.radio = None;
        let empty = self.state.queue.is_empty();
        let position = if next {
            self.state
                .current
                .map_or(self.state.queue.len(), |index| index + 1)
        } else {
            self.state.queue.len()
        };
        let count = tracks.len();
        self.ensure_order();
        let cursor = self.state.current.and_then(|current| {
            self.state
                .shuffle_order
                .iter()
                .position(|index| *index == current)
        });
        let order = Arc::make_mut(&mut self.state.shuffle_order);
        for index in order.iter_mut() {
            if *index >= position {
                *index += count;
            }
        }
        let insertion = if next {
            cursor.map_or(order.len(), |cursor| cursor + 1)
        } else {
            order.len()
        };
        order.splice(insertion..insertion, position..position + count);
        Arc::make_mut(&mut self.state.queue).splice(position..position, tracks);
        if empty {
            self.state.current = Some(0);
            self.state.restored = true;
            self.state.snapshot = Snapshot {
                revision: self.state.pending,
                session: self.state.session,
                duration: self.state.current_track().and_then(|track| track.duration),
                ..Snapshot::default()
            };
        }
        cx.notify();
        Ok(())
    }

    fn require_queue(&self, expected: u64, queue: &Arc<Vec<Track>>) -> Result<(), String> {
        self.require_session(expected)?;
        if !Arc::ptr_eq(queue, &self.state.queue) {
            return Err("队列已更新，请重新操作".into());
        }
        Ok(())
    }

    pub fn play_queued(
        &mut self,
        expected: u64,
        queue: &Arc<Vec<Track>>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_queue(expected, queue)?;
        self.play_index(index, cx)
    }

    pub fn remove_queued(
        &mut self,
        expected: u64,
        queue: &Arc<Vec<Track>>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_queue(expected, queue)?;
        if index >= self.state.queue.len() {
            return Err("队列位置已失效".into());
        }
        if self.state.current == Some(index) {
            if self.state.queue.len() == 1 {
                return self.clear_queue(expected, queue, cx);
            }
            let next = if self.state.mode == PlaybackMode::Shuffle {
                self.shuffle_neighbor(true).ok_or("随机队列位置已失效")?
            } else if index + 1 < self.state.queue.len() {
                index + 1
            } else {
                index - 1
            };
            let session = self.audio.load(self.state.queue[next].input.clone())?;
            self.radio = None;
            self.remove_order_index(index);
            Arc::make_mut(&mut self.state.queue).remove(index);
            self.started(if next > index { next - 1 } else { next }, session, cx);
        } else {
            self.radio = None;
            self.remove_order_index(index);
            Arc::make_mut(&mut self.state.queue).remove(index);
            if let Some(current) = self.state.current.as_mut()
                && *current > index
            {
                *current -= 1;
            }
            cx.notify();
        }
        Ok(())
    }

    pub fn move_queued(
        &mut self,
        expected: u64,
        queue: &Arc<Vec<Track>>,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_queue(expected, queue)?;
        if from >= self.state.queue.len() || to >= self.state.queue.len() {
            return Err("队列位置已失效".into());
        }
        if from == to {
            return Ok(());
        }
        self.radio = None;
        self.ensure_order();
        for index in Arc::make_mut(&mut self.state.shuffle_order) {
            *index = moved_index(*index, from, to);
        }
        let queue = Arc::make_mut(&mut self.state.queue);
        let track = queue.remove(from);
        queue.insert(to, track);
        self.state.current = self.state.current.map(|current| {
            if current == from {
                to
            } else if from < current && current <= to {
                current - 1
            } else if to <= current && current < from {
                current + 1
            } else {
                current
            }
        });
        cx.notify();
        Ok(())
    }

    pub fn clear_queue(
        &mut self,
        expected: u64,
        queue: &Arc<Vec<Track>>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_queue(expected, queue)?;
        let revision = self.audio.stop()?;
        self.radio = None;
        self.state.queue = Arc::new(Vec::new());
        self.state.shuffle_order = Arc::new(Vec::new());
        self.state.current = None;
        self.state.restored = false;
        self.state.session = revision;
        self.state.snapshot = Snapshot::default();
        self.pending(revision, cx);
        Ok(())
    }

    fn play_index(&mut self, index: usize, cx: &mut Context<Self>) -> Result<(), String> {
        let input = self
            .state
            .queue
            .get(index)
            .ok_or("队列位置已失效")?
            .input
            .clone();
        let session = self.audio.load(input)?;
        self.started(index, session, cx);
        Ok(())
    }

    fn started(&mut self, index: usize, session: u64, cx: &mut Context<Self>) {
        self.state.current = Some(index);
        self.state.session = session;
        self.state.pending = session;
        self.state.restored = false;
        self.state.snapshot = Snapshot {
            revision: self.state.snapshot.revision,
            session: self.state.snapshot.session,
            ..Snapshot::default()
        };
        self.watch(cx);
        self.refill_radio(cx);
        cx.notify();
    }

    pub fn toggle(&mut self, expected: u64, cx: &mut Context<Self>) -> Result<(), String> {
        self.require_session(expected)?;
        if self.state.loading() {
            return Err("正在加载歌曲，可停止或切换歌曲".into());
        }
        if self.state.current.is_none() {
            return Err("请先选择歌曲".into());
        }
        if self.state.restored {
            let input = self
                .state
                .current_track()
                .ok_or("请先选择歌曲")?
                .input
                .clone();
            let position = self.state.snapshot.position;
            let session = self.audio.load_at(input, position)?;
            self.started(self.state.current.unwrap(), session, cx);
            self.state.snapshot.position = position;
            return Ok(());
        }
        if self.state.snapshot.ended || self.state.snapshot.load_failed {
            let index = self.state.current.ok_or("请先选择歌曲")?;
            return self.play_index(index, cx);
        }
        let revision = self.audio.toggle(self.state.session)?;
        self.pending(revision, cx);
        Ok(())
    }

    pub fn stop(&mut self, expected: u64, cx: &mut Context<Self>) -> Result<(), String> {
        self.require_session(expected)?;
        let revision = self.audio.stop()?;
        self.radio = None;
        let duration = self.state.current_track().and_then(|track| track.duration);
        self.state.session = revision;
        self.state.snapshot = Snapshot {
            session: revision,
            duration,
            ..Snapshot::default()
        };
        self.state.restored = self.state.current.is_some();
        self.pending(revision, cx);
        Ok(())
    }

    pub fn skip(
        &mut self,
        expected: u64,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_session(expected)?;
        let count = self.state.queue.len();
        if count == 0 {
            return Err("队列为空，请先选择歌曲".into());
        }
        let index = if self.state.mode == PlaybackMode::Shuffle {
            self.ensure_order();
            self.shuffle_neighbor(forward).ok_or("队列为空")?
        } else {
            match self.state.current {
                Some(index) if forward => (index + 1) % count,
                Some(index) => (index + count - 1) % count,
                None => 0,
            }
        };
        self.play_index(index, cx)
    }

    pub fn seek(
        &mut self,
        expected: u64,
        position: Duration,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.require_session(expected)?;
        if self.state.loading() || self.state.current.is_none() {
            return Err("歌曲尚未就绪，暂不能定位".into());
        }
        if self.state.restored {
            self.state.snapshot.position = self
                .state
                .snapshot
                .duration
                .map_or(position, |duration| position.min(duration));
            cx.notify();
            return Ok(());
        }
        let revision = self.audio.seek(self.state.session, position)?;
        self.pending(revision, cx);
        Ok(())
    }

    fn reset_order(&mut self, first: Option<usize>) {
        let mut order = (0..self.state.queue.len()).collect::<Vec<_>>();
        if self.state.mode == PlaybackMode::Shuffle {
            let random = RandomState::new();
            order.sort_by_key(|index| random.hash_one(index));
            if let Some(cursor) =
                first.and_then(|first| order.iter().position(|index| *index == first))
            {
                order.swap(0, cursor);
            }
        }
        self.state.shuffle_order = Arc::new(order);
    }

    fn ensure_order(&mut self) {
        if self.state.shuffle_order.len() != self.state.queue.len() {
            self.reset_order(self.state.current);
        }
    }

    fn remove_order_index(&mut self, removed: usize) {
        self.ensure_order();
        let order = Arc::make_mut(&mut self.state.shuffle_order);
        order.retain(|index| *index != removed);
        for index in order {
            if *index > removed {
                *index -= 1;
            }
        }
    }

    fn shuffle_neighbor(&self, forward: bool) -> Option<usize> {
        let order = &self.state.shuffle_order;
        if order.is_empty() {
            return None;
        }
        let Some(cursor) = self
            .state
            .current
            .and_then(|current| order.iter().position(|index| *index == current))
        else {
            return order.first().copied();
        };
        Some(
            order[if forward {
                (cursor + 1) % order.len()
            } else {
                (cursor + order.len() - 1) % order.len()
            }],
        )
    }

    pub fn set_mode(&mut self, mode: PlaybackMode, cx: &mut Context<Self>) {
        if self.state.mode != mode {
            self.state.mode = mode;
            if mode == PlaybackMode::Shuffle {
                self.reset_order(self.state.current);
            }
            self.refill_radio(cx);
            cx.notify();
        }
    }

    pub fn volume(&mut self, value: f32, cx: &mut Context<Self>) -> Result<(), String> {
        if !value.is_finite() {
            return Err("音量无效".into());
        }
        let value = value.clamp(0.0, 1.0);
        let revision = self.audio.volume(value)?;
        self.state.volume = value;
        if value > 0.0 {
            self.state.resume_volume = value;
        }
        self.pending(revision, cx);
        Ok(())
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.volume(
            if self.state.volume > 0.0 {
                0.0
            } else {
                self.state.resume_volume
            },
            cx,
        )
    }

    /// 账号变化时停止该来源的当前播放；队列只存曲目身份，保留给用户，重播时按新账号载入。
    pub fn stop_source(
        &mut self,
        source: OnlineSource,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.state.current_track().and_then(Track::online_source) != Some(source) {
            return Ok(());
        }
        self.stop(self.state.session, cx)
    }

    pub fn set_liked(&mut self, track: &Track, cx: &mut Context<Self>) {
        if self
            .state
            .queue
            .iter()
            .any(|item| item.same_song(track) && item.liked != track.liked)
        {
            for item in Arc::make_mut(&mut self.state.queue)
                .iter_mut()
                .filter(|item| item.same_song(track))
            {
                item.liked = track.liked;
            }
            cx.notify();
        }
    }

    fn pending(&mut self, revision: u64, cx: &mut Context<Self>) {
        // 合并的音量指令回执可能早于已发出的载入，等待目标不能倒退。
        self.state.pending = self.state.pending.max(revision);
        self.watch(cx);
        cx.notify();
    }

    fn require_session(&self, expected: u64) -> Result<(), String> {
        if expected != self.state.session {
            return Err("播放已切换，请重新操作".into());
        }
        Ok(())
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        if self.poll_task.is_some() {
            return;
        }
        self.poll_task = Some(cx.spawn(async |core, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let keep = core
                    .update(cx, |this, cx| {
                        let keep = this.refresh(cx);
                        if !keep {
                            this.poll_task = None;
                        }
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) -> bool {
        let snapshot = self.audio.snapshot();
        if snapshot.revision < self.state.pending {
            return true;
        }
        if self.state.restored {
            // 启动时未载入音频，音量回执不应清掉恢复位置/元数据时长。
            return false;
        }
        if snapshot.session == self.state.session {
            let changed = snapshot != self.state.snapshot;
            self.state.snapshot = snapshot;
            // 沿用播放时已有的状态轮询，网络恢复后也能在同一首内再试。暂停或结束后不额外唤醒。
            if self.state.snapshot.playing
                && let Some(radio) = &mut self.radio
                && radio
                    .retry_after
                    .is_some_and(|time| std::time::Instant::now() >= time)
            {
                radio.retry_after = None;
                radio.attempted_session = None;
                self.refill_radio(cx);
            }
            if self.state.snapshot.ended
                && let Some(index) = self
                    .state
                    .current
                    .filter(|index| *index < self.state.queue.len())
                    .and_then(|index| match self.state.mode {
                        PlaybackMode::RepeatOne => Some(index),
                        PlaybackMode::RepeatAll => Some((index + 1) % self.state.queue.len()),
                        PlaybackMode::Shuffle => self.shuffle_neighbor(true),
                        PlaybackMode::Sequential => {
                            (index + 1 < self.state.queue.len()).then_some(index + 1)
                        }
                    })
            {
                match self.play_index(index, cx) {
                    Ok(()) => return true,
                    Err(error) => self.state.snapshot.error = Some(error),
                }
                cx.notify();
                return false;
            }
            if changed {
                cx.notify();
            }
        }
        self.state.snapshot.playing || self.state.snapshot.seeking
    }
}

fn moved_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

#[cfg(test)]
impl PlaybackCore {
    pub(crate) fn for_test(
        audio: AudioHandle,
        tracks: Vec<Track>,
        current: Option<usize>,
        session: u64,
    ) -> Self {
        Self {
            audio,
            state: PlaybackState {
                queue: Arc::new(tracks),
                current,
                session,
                pending: 0,
                snapshot: Snapshot::default(),
                volume: 0.35,
                resume_volume: 0.35,
                mode: PlaybackMode::default(),
                shuffle_order: Arc::new(Vec::new()),
                restored: false,
            },
            qishui: Default::default(),
            radio: None,
            poll_task: None,
        }
    }

    pub(crate) fn set_snapshot_for_test(&mut self, playing: bool) {
        self.state.snapshot.session = self.state.session;
        self.state.snapshot.playing = playing;
    }
}

#[cfg(test)]
mod tests {
    use super::{AppServices, PlaybackCore, PlaybackMode, PlaybackState};
    use crate::{
        audio::{Snapshot, recording_handle},
        library::demo_tracks,
    };
    use gpui_kit::{AppContext, TestAppContext};
    use std::sync::Arc;

    #[gpui_kit::test]
    fn progress_stays_at_the_latest_drag_target_until_seek_finishes(cx: &mut TestAppContext) {
        use crate::MusicDemo;
        use gpui_kit::{WindowOptions, point, test::TestWindowExt};
        use std::time::Duration;

        let initial = Snapshot {
            revision: 1,
            session: 1,
            position: Duration::from_secs(10),
            duration: Some(Duration::from_secs(100)),
            ..Snapshot::default()
        };
        let (audio, _receiver) = recording_handle(initial.clone());
        let (handle, view, playback) = cx.update(|cx| {
            gpui_kit::init(cx);
            let playback = cx.new(|cx| {
                let mut core = PlaybackCore::for_test(audio.clone(), demo_tracks(), Some(0), 1);
                core.refresh(cx);
                core
            });
            AppServices::ensure(cx);
            cx.global_mut::<AppServices>().playback = playback.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| MusicDemo::new(window, cx))
                })
                .unwrap();
            (handle, view, playback)
        });
        let check_progress = |cx: &mut TestAppContext, seconds: u64| {
            cx.update(|cx| {
                let view = view.read(cx);
                assert_eq!(view.playback_position(cx), Duration::from_secs(seconds));
                assert_eq!(view.progress.read(cx).value().end(), seconds as f32);
            });
        };
        let publish = |cx: &mut TestAppContext, snapshot| {
            audio.set_snapshot_for_test(snapshot);
            cx.update(|cx| playback.update(cx, |core, cx| core.refresh(cx)));
        };
        let click_progress = |cx: &mut TestAppContext, fraction: f32| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let mut progress = window.within("progress-line");
                let size = progress.find("slider-bar-container").bounds().size;
                progress.click_at(
                    "slider-bar-container",
                    point(size.width * fraction, size.height * 0.5),
                    cx,
                );
            })
            .unwrap();
        };
        let revision = |cx: &mut TestAppContext| cx.update(|cx| playback.read(cx).state.pending);

        check_progress(cx, 10);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let track = window
                .within("progress-line")
                .find("slider-bar-container")
                .bounds();
            window.drag(track.center(), point(track.right(), track.center().y), cx);
        })
        .unwrap();
        check_progress(cx, 100);
        let first_revision = revision(cx);
        assert!(first_revision > initial.revision);
        publish(
            cx,
            Snapshot {
                revision: first_revision,
                seeking: true,
                ..initial.clone()
            },
        );
        check_progress(cx, 100);

        click_progress(cx, 0.5);
        check_progress(cx, 50);
        let second_revision = revision(cx);
        assert!(second_revision > first_revision);
        publish(
            cx,
            Snapshot {
                revision: first_revision,
                position: Duration::from_secs(100),
                ..initial.clone()
            },
        );
        check_progress(cx, 50);
        publish(
            cx,
            Snapshot {
                revision: second_revision,
                position: Duration::from_secs(51),
                ..initial.clone()
            },
        );
        check_progress(cx, 51);

        click_progress(cx, 0.25);
        check_progress(cx, 25);
        let third_revision = revision(cx);
        assert!(third_revision > second_revision);
        publish(
            cx,
            Snapshot {
                revision: third_revision,
                position: Duration::from_secs(51),
                error: Some("无法定位到该位置".into()),
                ..initial
            },
        );
        check_progress(cx, 51);

        click_progress(cx, 0.75);
        check_progress(cx, 75);
        cx.update(|cx| playback.update(cx, |core, cx| core.stop(1, cx)).unwrap());
        check_progress(cx, 0);
    }

    #[gpui_kit::test]
    fn pause_after_a_control_error_does_not_reload_the_song(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let snapshot = Snapshot {
                revision: 1,
                session: 1,
                playing: true,
                error: Some("无法定位到该位置".into()),
                ..Snapshot::default()
            };
            let (audio, toggle_was_sent) = recording_handle(snapshot.clone());
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(demo_tracks()),
                    current: Some(0),
                    session: 1,
                    pending: 1,
                    snapshot,
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            core.update(cx, |core, cx| core.toggle(1, cx)).unwrap();
            assert!(toggle_was_sent(), "可继续播放的控制错误不应触发载入歌曲");
            assert_eq!(core.read(cx).state.session, 1);
        });
    }

    #[gpui_kit::test]
    fn a_failed_load_is_retried_when_play_is_pressed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let snapshot = Snapshot {
                revision: 1,
                session: 1,
                load_failed: true,
                error: Some("音频无法载入".into()),
                ..Snapshot::default()
            };
            let (audio, toggle_was_sent) = recording_handle(snapshot.clone());
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(demo_tracks()),
                    current: Some(0),
                    session: 1,
                    pending: 1,
                    snapshot,
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            core.update(cx, |core, cx| core.toggle(1, cx)).unwrap();
            assert!(
                !toggle_was_sent(),
                "载入失败必须重新载入，而非发送空暂停命令"
            );
            assert_eq!(core.read(cx).state.session, 2);
            assert_eq!(core.read(cx).state.current, Some(0));
        });
    }

    #[gpui_kit::test]
    fn eof_advances_without_a_window_and_does_not_advance_twice(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(cx.windows().is_empty());
            let snapshot = Snapshot {
                revision: 1,
                session: 1,
                ended: true,
                ..Snapshot::default()
            };
            let (audio, _recorded_commands) = recording_handle(snapshot.clone());
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(demo_tracks()),
                    current: Some(0),
                    session: 1,
                    pending: 1,
                    snapshot: Snapshot::default(),
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            assert!(core.update(cx, |core, cx| core.refresh(cx)));
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(core.read(cx).state.session, 2);
            // 新歌曲尚未回执，旧 EOF 快照不能继续跳到第三首。
            assert!(core.update(cx, |core, cx| core.refresh(cx)));
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(core.read(cx).state.session, 2);
            assert!(cx.windows().is_empty());
        });
    }

    #[gpui_kit::test]
    fn eof_at_the_end_of_the_queue_stops_in_sequential_mode(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let snapshot = Snapshot {
                revision: 1,
                session: 1,
                ended: true,
                ..Snapshot::default()
            };
            let (audio, _recorded_commands) = recording_handle(snapshot.clone());
            let tracks = demo_tracks();
            let last = tracks.len() - 1;
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(tracks),
                    current: Some(last),
                    session: 1,
                    pending: 1,
                    snapshot: Snapshot::default(),
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            assert!(!core.update(cx, |core, cx| core.refresh(cx)));
            assert_eq!(core.read(cx).state.current, Some(last));
            assert_eq!(core.read(cx).state.session, 1);
            assert!(core.read(cx).state.snapshot.ended);
            assert!(!core.read(cx).state.snapshot.playing);
        });
    }

    #[gpui_kit::test]
    fn repeat_modes_restart_at_eof_and_ignore_the_old_receipt(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for mode in [PlaybackMode::RepeatOne, PlaybackMode::RepeatAll] {
                let tracks = demo_tracks();
                let count = tracks.len();
                let last = count - 1;
                let snapshot = Snapshot {
                    revision: 1,
                    session: 1,
                    ended: true,
                    ..Snapshot::default()
                };
                let (audio, _commands) = recording_handle(snapshot);
                let core = cx.new(|_| PlaybackCore {
                    audio,
                    state: PlaybackState {
                        queue: Arc::new(tracks),
                        current: Some(last),
                        session: 1,
                        pending: 1,
                        snapshot: Snapshot::default(),
                        volume: 0.35,
                        resume_volume: 0.35,
                        mode: PlaybackMode::Sequential,
                        shuffle_order: Arc::new(Vec::new()),
                        restored: false,
                    },
                    qishui: Default::default(),
                    radio: None,
                    poll_task: None,
                });
                core.update(cx, |core, cx| core.set_mode(mode, cx));
                assert_eq!(core.read(cx).state.session, 1, "切模式不重载歌曲");
                assert!(core.update(cx, |core, cx| core.refresh(cx)));
                let expected = if mode == PlaybackMode::RepeatOne {
                    last
                } else {
                    0
                };
                assert_eq!(core.read(cx).state.current, Some(expected));
                assert_eq!(core.read(cx).state.session, 2);
                assert!(core.update(cx, |core, cx| core.refresh(cx)));
                assert_eq!(core.read(cx).state.session, 2, "旧 EOF 不得重复载入");
                core.update(cx, |core, cx| core.skip(2, true, cx)).unwrap();
                assert_eq!(core.read(cx).state.current, Some((expected + 1) % count));
            }
        });
    }

    #[gpui_kit::test]
    fn repeat_modes_handle_empty_single_and_failed_queues(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for mode in [PlaybackMode::RepeatOne, PlaybackMode::RepeatAll] {
                for (count, failed) in [(0, false), (1, false), (1, true)] {
                    let snapshot = Snapshot {
                        revision: 1,
                        session: 1,
                        ended: !failed,
                        load_failed: failed,
                        ..Snapshot::default()
                    };
                    let (audio, _commands) = recording_handle(snapshot);
                    let core = cx.new(|_| PlaybackCore {
                        audio,
                        state: PlaybackState {
                            queue: Arc::new(demo_tracks().into_iter().take(count).collect()),
                            current: (count > 0).then_some(0),
                            session: 1,
                            pending: 1,
                            snapshot: Snapshot::default(),
                            volume: 0.35,
                            resume_volume: 0.35,
                            mode,
                            shuffle_order: Arc::new(Vec::new()),
                            restored: false,
                        },
                        qishui: Default::default(),
                        radio: None,
                        poll_task: None,
                    });
                    let should_restart = count == 1 && !failed;
                    assert_eq!(core.update(cx, |core, cx| core.refresh(cx)), should_restart);
                    assert_eq!(
                        core.read(cx).state.session,
                        if should_restart { 2 } else { 1 }
                    );
                    assert_eq!(core.read(cx).state.current, (count > 0).then_some(0));
                }
            }
        });
    }

    #[gpui_kit::test]
    fn manual_skips_preserve_duplicate_positions_and_reject_old_controls(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let snapshot = Snapshot {
                revision: 1,
                session: 1,
                playing: true,
                ..Snapshot::default()
            };
            let (audio, _commands) = recording_handle(snapshot.clone());
            let mut tracks = demo_tracks();
            tracks.insert(1, tracks[0].clone());
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(tracks),
                    current: Some(0),
                    session: 1,
                    pending: 1,
                    snapshot,
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            core.update(cx, |core, cx| core.skip(1, true, cx)).unwrap();
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(core.read(cx).state.queue.len(), 4);
            assert!(core.update(cx, |core, cx| core.skip(1, true, cx)).is_err());
            core.update(cx, |core, cx| core.skip(2, false, cx)).unwrap();
            assert_eq!(core.read(cx).state.current, Some(0));
            core.update(cx, |core, cx| core.skip(3, false, cx)).unwrap();
            assert_eq!(core.read(cx).state.current, Some(3));
        });
    }

    #[gpui_kit::test]
    fn restored_queue_is_silent_until_play_and_resumes_the_selected_duplicate(
        cx: &mut TestAppContext,
    ) {
        use crate::{audio::recording_load_positions, storage::Archive};
        use std::time::Duration;
        cx.update(|cx| {
            let (audio, loads) = recording_load_positions(Snapshot::default());
            let archive = Archive {
                queue: Arc::new(vec![demo_tracks()[0].clone(); 3]),
                current: Some(1),
                position: Duration::from_millis(5400),
                volume: 0.2,
                mode: PlaybackMode::RepeatOne,
                ..Archive::default()
            };
            let core = cx.new(|_| PlaybackCore {
                audio,
                state: PlaybackState {
                    queue: Arc::new(Vec::new()),
                    current: None,
                    session: 0,
                    pending: 0,
                    snapshot: Snapshot::default(),
                    volume: 0.35,
                    resume_volume: 0.35,
                    mode: PlaybackMode::default(),
                    shuffle_order: Arc::new(Vec::new()),
                    restored: false,
                },
                qishui: Default::default(),
                radio: None,
                poll_task: None,
            });
            core.update(cx, |core, cx| core.restore(&archive, cx));
            assert!(loads().is_empty(), "恢复存档不得载入音频或自动联网");
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(core.read(cx).state.queue.len(), 3);
            assert_eq!(core.read(cx).state.volume, 0.2);
            assert_eq!(core.read(cx).state.mode, PlaybackMode::RepeatOne);
            assert!(!core.read(cx).state.snapshot.playing);
            assert!(core.read(cx).poll_task.is_none());
            core.update(cx, |core, cx| core.seek(0, Duration::from_secs(6), cx))
                .unwrap();
            assert!(loads().is_empty(), "恢复态拖动只改断点，不打开文件或设备");
            core.update(cx, |core, cx| core.toggle(0, cx)).unwrap();
            assert_eq!(loads(), vec![Duration::from_secs(6)]);
            assert_eq!(core.read(cx).state.current, Some(1));
            assert!(!core.read(cx).state.restored);
        });
    }

    fn queue_core(
        audio: crate::audio::AudioHandle,
        tracks: Vec<crate::library::Track>,
        current: Option<usize>,
    ) -> PlaybackCore {
        PlaybackCore {
            audio,
            state: PlaybackState {
                queue: Arc::new(tracks),
                current,
                session: 1,
                pending: 1,
                snapshot: Snapshot {
                    session: 1,
                    revision: 1,
                    playing: current.is_some(),
                    ..Snapshot::default()
                },
                volume: 0.35,
                resume_volume: 0.35,
                mode: PlaybackMode::Sequential,
                shuffle_order: Arc::new(Vec::new()),
                restored: false,
            },
            qishui: Default::default(),
            radio: None,
            poll_task: None,
        }
    }

    fn radio_track(id: usize) -> crate::library::Track {
        let mut track = demo_tracks().remove(0);
        track.input = crate::library::AudioInput::Qishui(
            crate::domain::QishuiTrackId::parse(&id.to_string()).unwrap(),
        );
        track.title = id.to_string();
        track
    }

    #[gpui_kit::test]
    fn radio_refills_without_a_window_and_preserves_current_shuffle_position(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot::default());
            let core = cx.new(|_| queue_core(audio, Vec::new(), None));
            core.update(cx, |core, cx| {
                let epoch = core.qishui.mode_epoch();
                core.play_qishui_mode(
                    "fresh".into(),
                    (1..=40).map(radio_track).collect(),
                    epoch,
                    cx,
                )
                .unwrap();
                let start = core.state.session;
                assert!(core.radio.as_ref().unwrap().task.is_none());
                core.state.mode = PlaybackMode::Shuffle;
                core.state.shuffle_order = Arc::new((0..40).rev().collect());
                core.play_index(1, cx).unwrap();
                let current_session = core.state.session;
                assert!(core.radio.as_ref().unwrap().task.is_some());
                core.receive_radio(
                    start,
                    Ok([2, 1, 41, 41, 42].into_iter().map(radio_track).collect()),
                    cx,
                );
                assert_eq!(core.state.session, current_session);
                assert_eq!(core.state.current_track().unwrap().title, "2");
                let titles: Vec<_> = core
                    .state
                    .shuffle_order
                    .iter()
                    .map(|&i| core.state.queue[i].title.clone())
                    .collect();
                let mut expected: Vec<_> = (1..=32).rev().map(|n| n.to_string()).collect();
                expected.extend(["41".into(), "42".into()]);
                assert_eq!(titles, expected);
                assert_eq!(loads().len(), 2, "补歌不重新载入当前曲目");
            });
        });
    }

    #[gpui_kit::test]
    fn radio_batch_after_tail_eof_resumes_the_next_song_once(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ended: true,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, vec![radio_track(1)], Some(0)));
            core.update(cx, |core, cx| {
                core.radio = Some(super::QishuiRadio {
                    mode: "default".into(),
                    epoch: core.qishui.mode_epoch(),
                    start_session: 1,
                    attempted_session: Some(1),
                    retry_after: None,
                    task: None,
                });
                assert!(!core.refresh(cx));
                core.receive_radio(1, Ok(vec![radio_track(2)]), cx);
                assert!(core.poll_task.is_some());
                assert!(core.refresh(cx));
                assert_eq!(core.state.current_track().unwrap().title, "2");
                assert_eq!(loads().len(), 1);
                assert!(core.refresh(cx));
                assert!(loads().is_empty());
            });
        });
    }

    #[gpui_kit::test]
    fn radio_edits_account_changes_and_failed_refills_leave_playback_intact(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let (audio, _loads) = crate::audio::recording_load_positions(Snapshot::default());
            let core = cx.new(|_| queue_core(audio, Vec::new(), None));
            core.update(cx, |core, cx| {
                let epoch = core.qishui.mode_epoch();
                core.play_qishui_mode("fresh".into(), vec![radio_track(1)], epoch, cx)
                    .unwrap();
                let start = core.state.session;
                core.receive_radio(start, Err("超时".into()), cx);
                core.refill_radio(cx);
                assert!(core.radio.as_ref().unwrap().task.is_none());
                assert_eq!(core.state.current_track().unwrap().title, "1");
                core.play_qishui_mode("fresh".into(), vec![radio_track(2)], epoch, cx)
                    .unwrap();
                let second = core.state.session;
                core.receive_radio(start, Ok(vec![radio_track(3)]), cx);
                assert_eq!(core.state.queue.len(), 1);
                assert!(core.radio.as_ref().unwrap().task.is_some());
                core.enqueue(vec![radio_track(4)], false, cx).unwrap();
                core.receive_radio(second, Ok(vec![radio_track(3)]), cx);
                assert!(core.qishui_mode().is_none());
                assert_eq!(core.state.queue.len(), 2);
                core.play_qishui_mode("familiar".into(), vec![radio_track(5)], epoch, cx)
                    .unwrap();
                let third = core.state.session;
                core.qishui.clear();
                assert!(core.qishui_mode().is_none());
                core.receive_radio(third, Ok(vec![radio_track(6)]), cx);
                assert_eq!(core.state.queue.len(), 1);
                assert!(core.radio.is_none());
            });
        });
    }

    #[gpui_kit::test]
    fn queue_append_and_insert_preserve_positions_without_loading(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, Vec::new(), None));
            let tracks = demo_tracks();
            core.update(cx, |core, cx| {
                core.enqueue(vec![tracks[0].clone(), tracks[0].clone()], false, cx)
            })
            .unwrap();
            assert!(core.read(cx).state.restored);
            assert_eq!(core.read(cx).state.current, Some(0));
            assert!(!core.read(cx).state.loading());
            assert!(!core.read(cx).state.snapshot.playing);
            core.update(cx, |core, cx| {
                core.enqueue(vec![tracks[1].clone(), tracks[2].clone()], true, cx)
            })
            .unwrap();
            let state = &core.read(cx).state;
            assert_eq!(state.queue.len(), 4);
            assert!(state.queue[0].same_song(&state.queue[3]));
            assert!(state.queue[1].same_song(&tracks[1]));
            assert!(state.queue[2].same_song(&tracks[2]));
            assert!(loads().is_empty());
            let queue = state.queue.clone();
            core.update(cx, |core, cx| core.play_queued(1, &queue, 3, cx))
                .unwrap();
            assert_eq!(core.read(cx).state.current, Some(3));
            assert_eq!(loads().len(), 1);
        });
    }

    #[gpui_kit::test]
    fn queue_edits_follow_current_position_and_reject_stale_snapshots(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let mut tracks = demo_tracks();
            tracks.insert(1, tracks[0].clone());
            let core = cx.new(|_| queue_core(audio, tracks, Some(1)));
            let old = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.move_queued(1, &old, 1, 3, cx))
                .unwrap();
            assert_eq!(core.read(cx).state.current, Some(3));
            assert_eq!(core.read(cx).state.session, 1);
            assert!(
                core.update(cx, |core, cx| core.remove_queued(1, &old, 0, cx))
                    .is_err()
            );
            assert!(
                core.update(cx, |core, cx| core.play_queued(1, &old, 0, cx))
                    .is_err()
            );
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.remove_queued(1, &queue, 0, cx))
                .unwrap();
            assert_eq!(core.read(cx).state.current, Some(2));
            assert_eq!(core.read(cx).state.session, 1);
            assert!(loads().is_empty());
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.remove_queued(1, &queue, 2, cx))
                .unwrap();
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(core.read(cx).state.session, 2);
            assert_eq!(loads().len(), 1);
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.clear_queue(2, &queue, cx))
                .unwrap();
            assert!(core.read(cx).state.queue.is_empty());
            assert!(core.read(cx).state.current.is_none());
            assert!(core.read(cx).state.session > 2);
        });
    }

    #[gpui_kit::test]
    fn queue_remove_current_uses_next_and_failed_commands_keep_queue(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, commands) = recording_handle(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(0)));
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.remove_queued(1, &queue, 0, cx))
                .unwrap();
            assert!(core.read(cx).state.queue[0].same_song(&demo_tracks()[1]));
            assert_eq!(core.read(cx).state.current, Some(0));
            drop(commands);
            let queue = core.read(cx).state.queue.clone();
            assert!(
                core.update(cx, |core, cx| core.remove_queued(2, &queue, 0, cx))
                    .is_err()
            );
            assert!(Arc::ptr_eq(&queue, &core.read(cx).state.queue));
            assert!(
                core.update(cx, |core, cx| core.clear_queue(2, &queue, cx))
                    .is_err()
            );
            assert!(Arc::ptr_eq(&queue, &core.read(cx).state.queue));
        });
    }

    #[gpui_kit::test]
    fn queue_reorder_across_current_and_remove_last_item(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, _commands) = recording_handle(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(1)));
            for (from, to, current) in [(0, 2, 0), (2, 0, 1)] {
                let queue = core.read(cx).state.queue.clone();
                core.update(cx, |core, cx| core.move_queued(1, &queue, from, to, cx))
                    .unwrap();
                assert_eq!(core.read(cx).state.current, Some(current));
                assert!(
                    core.read(cx)
                        .state
                        .current_track()
                        .unwrap()
                        .same_song(&demo_tracks()[1])
                );
                assert_eq!(core.read(cx).state.session, 1);
            }
            for index in [2, 0] {
                let queue = core.read(cx).state.queue.clone();
                core.update(cx, |core, cx| core.remove_queued(1, &queue, index, cx))
                    .unwrap();
            }
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.remove_queued(1, &queue, 0, cx))
                .unwrap();
            assert!(core.read(cx).state.queue.is_empty());
            assert!(core.read(cx).state.current.is_none());
            assert!(!core.read(cx).state.snapshot.playing);
            assert_eq!(core.read(cx).state.session, 2);
        });
    }

    #[gpui_kit::test]
    fn oversized_queue_batches_are_rejected_without_changing_playback(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot::default());
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(0)));
            let queue = core.read(cx).state.queue.clone();
            let too_many = vec![demo_tracks()[0].clone(); crate::storage::MAX_TRACKS + 1];
            assert!(
                core.update(cx, |core, cx| core.enqueue(too_many.clone(), false, cx))
                    .is_err()
            );
            assert!(
                core.update(cx, |core, cx| core.play_list(too_many, 0, cx))
                    .is_err()
            );
            assert!(Arc::ptr_eq(&queue, &core.read(cx).state.queue));
            assert_eq!(core.read(cx).state.current, Some(0));
            assert!(loads().is_empty());
        });
    }

    #[gpui_kit::test]
    fn shuffle_visits_each_position_and_previous_retraces_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, _commands) = recording_handle(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let mut tracks = demo_tracks();
            tracks.insert(1, tracks[0].clone());
            let core = cx.new(|_| queue_core(audio, tracks, Some(1)));
            core.update(cx, |core, cx| core.set_mode(PlaybackMode::Shuffle, cx));
            let order = core.read(cx).state.shuffle_order.clone();
            assert_eq!(order[0], 1);
            let mut sorted = order.as_ref().clone();
            sorted.sort_unstable();
            assert_eq!(sorted, vec![0, 1, 2, 3]);
            let mut expected_session = 1;
            for expected in order.iter().skip(1).chain(order.iter().take(1)) {
                core.update(cx, |core, cx| core.skip(expected_session, true, cx))
                    .unwrap();
                expected_session += 1;
                assert_eq!(core.read(cx).state.current, Some(*expected));
            }
            core.update(cx, |core, cx| core.skip(expected_session, false, cx))
                .unwrap();
            assert_eq!(core.read(cx).state.current, order.last().copied());
            assert_eq!(core.read(cx).state.shuffle_order, order);
        });
    }

    #[gpui_kit::test]
    fn shuffle_queue_edits_keep_position_mapping_and_next_insertion(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, _commands) = recording_handle(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(0)));
            core.update(cx, |core, cx| {
                core.state.mode = PlaybackMode::Shuffle;
                core.state.shuffle_order = Arc::new(vec![0, 2, 1]);
                core.enqueue(vec![demo_tracks()[0].clone()], true, cx)
            })
            .unwrap();
            assert_eq!(*core.read(cx).state.shuffle_order, vec![0, 1, 3, 2]);
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.move_queued(1, &queue, 3, 0, cx))
                .unwrap();
            assert_eq!(*core.read(cx).state.shuffle_order, vec![1, 2, 0, 3]);
            assert_eq!(core.read(cx).state.current, Some(1));
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.remove_queued(1, &queue, 1, cx))
                .unwrap();
            assert_eq!(*core.read(cx).state.shuffle_order, vec![1, 0, 2]);
            assert_eq!(core.read(cx).state.current, Some(1));
        });
    }

    #[gpui_kit::test]
    fn shuffle_restores_order_silently_and_eof_advances_once(cx: &mut TestAppContext) {
        use crate::storage::Archive;
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ended: true,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, Vec::new(), None));
            let archive = Archive {
                queue: Arc::new(demo_tracks()),
                current: Some(2),
                mode: PlaybackMode::Shuffle,
                shuffle_order: Arc::new(vec![0, 2, 1]),
                ..Archive::default()
            };
            core.update(cx, |core, cx| core.restore(&archive, cx));
            assert!(loads().is_empty());
            assert_eq!(core.read(cx).state.shuffle_order, archive.shuffle_order);
            assert!(!core.read(cx).state.snapshot.playing);
            core.update(cx, |core, _| {
                core.state.restored = false;
                core.state.pending = 1;
            });
            assert!(core.update(cx, |core, cx| core.refresh(cx)));
            assert_eq!(core.read(cx).state.current, Some(1));
            assert_eq!(loads().len(), 1);
            assert!(core.update(cx, |core, cx| core.refresh(cx)));
            assert!(loads().is_empty());
        });
    }

    #[gpui_kit::test]
    fn stop_cancels_loading_keeps_queue_and_rejects_old_controls(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(0)));
            core.update(cx, |core, _| core.state.snapshot = Snapshot::default());
            let queue = core.read(cx).state.queue.clone();
            // session 1 尚未得到音频回执，重复“播放”不能排入迟到的暂停指令。
            assert!(core.update(cx, |core, cx| core.toggle(1, cx)).is_err());
            core.update(cx, |core, cx| core.stop(1, cx)).unwrap();
            assert!(Arc::ptr_eq(&queue, &core.read(cx).state.queue));
            assert_eq!(core.read(cx).state.current, Some(0));
            let session = core.read(cx).state.session;
            assert!(core.read(cx).state.restored);
            assert!(!core.read(cx).state.loading());
            assert!(core.update(cx, |core, cx| core.toggle(1, cx)).is_err());
            core.update(cx, |core, cx| core.toggle(session, cx))
                .unwrap();
            assert_eq!(loads(), vec![std::time::Duration::ZERO]);
        });
    }

    #[gpui_kit::test]
    fn account_change_stops_its_source_but_keeps_the_queue(cx: &mut TestAppContext) {
        use crate::{
            domain::{NeteaseSongId, OnlineTrack},
            library::{AudioInput, OnlineSource},
        };
        cx.update(|cx| {
            let (audio, loads) = crate::audio::recording_load_positions(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let mut tracks = demo_tracks();
            tracks[1].input = AudioInput::Online(OnlineTrack::Netease {
                song_id: NeteaseSongId::parse("123").unwrap(),
            });
            let core = cx.new(|_| queue_core(audio, tracks, Some(1)));
            let queue = core.read(cx).state.queue.clone();
            core.update(cx, |core, cx| core.stop_source(OnlineSource::Qq, cx))
                .unwrap();
            assert_eq!(
                core.read(cx).state.session,
                1,
                "其他来源的账号变化不打断播放"
            );
            core.update(cx, |core, cx| core.stop_source(OnlineSource::Netease, cx))
                .unwrap();
            let state = &core.read(cx).state;
            assert!(
                Arc::ptr_eq(&queue, &state.queue),
                "账号变化不能清掉用户队列"
            );
            assert_eq!(state.current, Some(1));
            assert!(state.restored && state.session > 1);
            assert!(loads().is_empty());
        });
    }

    #[gpui_kit::test]
    fn mute_restores_the_last_nonzero_volume(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, _commands) = recording_handle(Snapshot {
                session: 1,
                revision: 1,
                ..Snapshot::default()
            });
            let core = cx.new(|_| queue_core(audio, demo_tracks(), Some(0)));
            core.update(cx, |core, cx| core.volume(0.72, cx)).unwrap();
            core.update(cx, |core, cx| core.toggle_mute(cx)).unwrap();
            assert_eq!(core.read(cx).state.volume, 0.0);
            assert_eq!(core.read(cx).state.resume_volume, 0.72);
            core.update(cx, |core, cx| core.toggle_mute(cx)).unwrap();
            assert_eq!(core.read(cx).state.volume, 0.72);
        });
    }

    #[gpui_kit::test]
    fn application_services_survive_replacing_their_clients(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let first = AppServices::ensure(cx);
            let playback_id = first.playback.entity_id();
            let library_id = first.library.entity_id();
            let mut liked = first.library.read(cx).tracks()[0].clone();
            liked.liked = true;
            first
                .library
                .update(cx, |library, cx| library.set_liked(&liked, cx))
                .unwrap();
            let epoch = first.providers.epoch(crate::library::OnlineSource::Qq);
            first
                .providers
                .clear_cookie(crate::library::OnlineSource::Qq);
            drop(first);
            let reopened = AppServices::ensure(cx);
            assert_eq!(reopened.playback.entity_id(), playback_id);
            assert_eq!(reopened.library.entity_id(), library_id);
            assert!(reopened.library.read(cx).tracks()[0].liked);
            assert_ne!(
                reopened.providers.epoch(crate::library::OnlineSource::Qq),
                epoch
            );
        });
    }
}
