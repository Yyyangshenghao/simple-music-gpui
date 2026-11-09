//! 窗口之外的播放入口。媒体键、菜单栏图标和“没有窗口时的菜单”都走这里，不依赖任何视图；
//! 窗口内的按钮和快捷键仍走视图方法（多一层“播放当前可见列表”和回执提示）。
//!
//! `Presenter` 决定什么时候把状态推给系统：播放核心每 200ms 更新一次进度，而系统会按播放速率
//! 自行推算进度，所以只有换歌、播放状态变化、时长变化和进度跳变才需要推送。
use crate::playback::{AppServices, PlaybackState};
use gpui_kit::App;
use std::time::{Duration, Instant};

/// 进度与推算值相差超过它才算跳变；小于轮询和音频缓冲带来的正常抖动不推送。
const POSITION_DRIFT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    Seek(Duration),
}

/// 这里没有页面可供提示，所以“没有可操作的歌曲”“正在加载”不算错误，直接忽略。
/// 系统发来的是当下的意图，不绑定旧快照，因此使用此刻的播放会话。
pub fn run(command: Command, cx: &mut App) -> Result<(), String> {
    let playback = AppServices::ensure(cx).playback;
    let state = playback.read(cx).state();
    let session = state.session;
    let playing = state.snapshot.playing;
    let settled = state.current.is_some() && !state.loading();
    let has_queue = !state.queue.is_empty();
    // 音频线程翻转播放状态，而快照最多滞后约 200ms。上一条指令还没回执时无法判断 Play/Pause
    // 是否已经满足，连按两次暂停会互相抵消，所以先忽略。恢复态没有音频线程回执，不受影响。
    let awaiting = !state.restored && state.pending > state.snapshot.revision;
    match command {
        Command::Toggle | Command::Play | Command::Pause => {
            let wanted = match command {
                Command::Play => true,
                Command::Pause => false,
                _ => !playing,
            };
            if !settled || wanted == playing || (awaiting && command != Command::Toggle) {
                return Ok(());
            }
            playback.update(cx, |core, cx| core.toggle(session, cx))
        }
        Command::Next | Command::Previous if has_queue => {
            let forward = command == Command::Next;
            playback.update(cx, |core, cx| core.skip(session, forward, cx))
        }
        Command::Next | Command::Previous => Ok(()),
        Command::Seek(position) => {
            if !settled {
                return Ok(());
            }
            playback.update(cx, |core, cx| core.seek(session, position, cx))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NowPlaying {
    pub session: u64,
    pub title: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub duration: Option<Duration>,
    pub position: Duration,
    pub playing: bool,
}

impl NowPlaying {
    fn of(state: &PlaybackState) -> Option<Self> {
        let track = state.current_track()?;
        Some(Self {
            session: state.session,
            title: track.title.clone(),
            artist: track.artist.clone(),
            cover_url: track.cover_url.clone(),
            duration: state.snapshot.duration.or(track.duration),
            position: state.snapshot.position,
            playing: state.snapshot.playing,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Clear,
    Show(NowPlaying),
}

#[derive(Default)]
pub struct Presenter {
    last: Option<(NowPlaying, Instant)>,
    started: bool,
}

impl Presenter {
    pub fn update(&mut self, state: &PlaybackState, now: Instant) -> Option<Update> {
        let first = !self.started;
        self.started = true;
        let Some(next) = NowPlaying::of(state) else {
            let had = self.last.take().is_some();
            return (had || first).then_some(Update::Clear);
        };
        if let Some((last, at)) = &self.last
            && !Self::differs(last, *at, &next, now)
        {
            return None;
        }
        self.last = Some((next.clone(), now));
        Some(Update::Show(next))
    }

    fn differs(last: &NowPlaying, at: Instant, next: &NowPlaying, now: Instant) -> bool {
        if last.session != next.session
            || last.playing != next.playing
            || last.duration != next.duration
            || last.title != next.title
            || last.artist != next.artist
            || last.cover_url != next.cover_url
        {
            return true;
        }
        // 暂停时系统不会推算进度，任何变化都是用户拖动。
        if !last.playing {
            return last.position != next.position;
        }
        let expected = last.position + now.saturating_duration_since(at);
        expected.abs_diff(next.position) > POSITION_DRIFT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{Snapshot, recording_handle, recording_load_positions},
        library::demo_tracks,
        playback::PlaybackCore,
    };
    use gpui_kit::{AppContext, TestAppContext};
    use std::sync::Arc;

    fn install(
        cx: &mut App,
        audio: crate::audio::AudioHandle,
        current: Option<usize>,
        session: u64,
    ) {
        AppServices::ensure(cx);
        let core = cx.new(|_| PlaybackCore::for_test(audio, demo_tracks(), current, session));
        cx.global_mut::<AppServices>().playback = core;
    }

    fn state(position: u64, playing: bool, session: u64) -> PlaybackState {
        PlaybackState {
            queue: Arc::new(demo_tracks()),
            current: Some(0),
            session,
            pending: 0,
            snapshot: Snapshot {
                session,
                position: Duration::from_secs(position),
                playing,
                ..Snapshot::default()
            },
            volume: 0.35,
            resume_volume: 0.35,
            mode: Default::default(),
            shuffle_order: Arc::new(Vec::new()),
            restored: false,
        }
    }

    #[gpui_kit::test]
    fn toggle_follows_the_current_session_and_play_pause_are_idempotent(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, toggled) = recording_handle(Snapshot {
                session: 3,
                playing: true,
                ..Snapshot::default()
            });
            install(cx, audio, Some(0), 3);
            let playback = AppServices::ensure(cx).playback;
            playback.update(cx, |core, _| core.set_snapshot_for_test(true));
            run(Command::Play, cx).unwrap();
            assert!(!toggled(), "已在播放时 Play 不发指令");
            run(Command::Pause, cx).unwrap();
            assert!(toggled());
            run(Command::Toggle, cx).unwrap();
            assert!(toggled());
            playback.update(cx, |core, _| core.set_snapshot_for_test(false));
            run(Command::Pause, cx).unwrap();
            assert!(!toggled(), "已暂停时 Pause 不发指令");
        });
    }

    #[gpui_kit::test]
    fn repeated_pause_before_the_receipt_does_not_cancel_itself(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, toggled) = recording_handle(Snapshot {
                session: 3,
                playing: true,
                ..Snapshot::default()
            });
            install(cx, audio, Some(0), 3);
            let playback = AppServices::ensure(cx).playback;
            playback.update(cx, |core, _| core.set_snapshot_for_test(true));
            run(Command::Pause, cx).unwrap();
            assert!(toggled());
            run(Command::Pause, cx).unwrap();
            run(Command::Play, cx).unwrap();
            assert!(!toggled(), "没有回执前不再翻转");
            // 切换键的语义就是翻转，连按照常生效。
            run(Command::Toggle, cx).unwrap();
            assert!(toggled());
        });
    }

    #[gpui_kit::test]
    fn commands_without_a_song_or_while_loading_do_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, toggled) = recording_handle(Snapshot::default());
            install(cx, audio, None, 0);
            let playback = AppServices::ensure(cx).playback;
            run(Command::Toggle, cx).unwrap();
            run(Command::Seek(Duration::from_secs(1)), cx).unwrap();
            assert!(!toggled());
            assert!(playback.read(cx).state().current.is_none());

            // 播放核心的会话领先于音频回执，即加载中。
            let (audio, toggled) = recording_handle(Snapshot::default());
            install(cx, audio, Some(0), 5);
            run(Command::Toggle, cx).unwrap();
            assert!(!toggled());
        });
    }

    #[gpui_kit::test]
    fn next_and_previous_move_through_the_queue_without_a_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (audio, loads) = recording_load_positions(Snapshot::default());
            install(cx, audio, Some(0), 0);
            let playback = AppServices::ensure(cx).playback;
            run(Command::Next, cx).unwrap();
            assert_eq!(playback.read(cx).state().current, Some(1));
            run(Command::Previous, cx).unwrap();
            assert_eq!(playback.read(cx).state().current, Some(0));
            assert_eq!(loads().len(), 2);
        });
    }

    #[test]
    fn progress_ticks_are_not_pushed_but_real_changes_are() {
        let start = Instant::now();
        let mut presenter = Presenter::default();
        assert!(matches!(
            presenter.update(&state(0, true, 1), start),
            Some(Update::Show(_))
        ));
        // 进度沿推算值走，不推送。
        let later = start + Duration::from_secs(10);
        assert_eq!(presenter.update(&state(10, true, 1), later), None);
        // 拖动进度。
        let Some(Update::Show(seek)) = presenter.update(&state(60, true, 1), later) else {
            panic!("跳变要推送");
        };
        assert_eq!(seek.position, Duration::from_secs(60));
        // 暂停后进度不再推算。
        assert!(presenter.update(&state(60, false, 1), later).is_some());
        let idle = later + Duration::from_secs(600);
        assert_eq!(presenter.update(&state(60, false, 1), idle), None);
        // 暂停时的小幅拖动也要同步，系统不会自己更新。
        assert!(presenter.update(&state(61, false, 1), idle).is_some());
        // 换歌。
        let Some(Update::Show(next)) = presenter.update(&state(0, false, 2), idle) else {
            panic!("换歌要推送");
        };
        assert_eq!(next.session, 2);
    }

    #[test]
    fn clearing_is_reported_once_and_an_empty_start_clears_stale_system_state() {
        let now = Instant::now();
        let mut presenter = Presenter::default();
        let mut empty = state(0, false, 0);
        empty.current = None;
        assert_eq!(presenter.update(&empty, now), Some(Update::Clear));
        assert_eq!(presenter.update(&empty, now), None);
        assert!(presenter.update(&state(0, true, 1), now).is_some());
        assert_eq!(presenter.update(&empty, now), Some(Update::Clear));
        assert_eq!(presenter.update(&empty, now), None);
    }
}
