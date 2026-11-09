use crate::library::AudioInput;
use crate::providers::Providers;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use std::{
    fs::File,
    io::Cursor,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    time::Duration,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub revision: u64,
    pub session: u64,
    pub playing: bool,
    pub ended: bool,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub error: Option<String>,
    pub load_failed: bool,
    pub quality: String,
    pub trial: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            session: 0,
            playing: false,
            ended: false,
            position: Duration::ZERO,
            duration: None,
            error: None,
            load_failed: false,
            quality: String::new(),
            trial: false,
        }
    }
}

impl Snapshot {
    fn clear_control_error(&mut self) {
        if !self.load_failed {
            self.error = None;
        }
    }

    fn refresh_media(&mut self, player: &Player, position: Duration) {
        self.refresh(player);
        if !self.ended || self.duration.is_none() {
            self.position = position;
        }
    }

    fn refresh(&mut self, player: &Player) {
        self.ended = player.empty();
        self.playing = !self.ended && !player.is_paused();
        self.position = if self.ended {
            self.duration.unwrap_or_else(|| player.get_pos())
        } else {
            player.get_pos()
        };
    }
}

enum Command {
    Load(AudioInput, Duration),
    Stop,
    Toggle,
    Seek(Duration),
    // 取最新的音量与倍速；值放在 `Settings` 中，未处理前的后续调整并入同一条指令。
    Settings,
}

struct Settings {
    volume: f32,
    speed: f32,
    pending: Option<u64>,
}

struct Request {
    revision: u64,
    session: Option<u64>,
    account_epoch: Option<u64>,
    command: Command,
}

impl Request {
    fn applies_to(&self, session: u64, latest_load: u64) -> bool {
        match &self.command {
            Command::Load(_, _) | Command::Stop => self.revision >= latest_load,
            Command::Toggle | Command::Seek(_) => {
                self.session == Some(session) && session >= latest_load
            }
            Command::Settings => true,
        }
    }
}

#[derive(Clone)]
pub struct AudioHandle {
    commands: SyncSender<Request>,
    snapshot: Arc<Mutex<Snapshot>>,
    sequence: Arc<Mutex<u64>>,
    latest_load: Arc<AtomicU64>,
    settings: Arc<Mutex<Settings>>,
    providers: Providers,
}

impl AudioHandle {
    pub fn new(providers: Providers, initial_volume: f32) -> Self {
        let provider_handle = providers.clone();
        let (commands, receiver) = mpsc::sync_channel::<Request>(32);
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let shared = snapshot.clone();
        let latest_load = Arc::new(AtomicU64::new(0));
        let latest = latest_load.clone();
        let initial_volume = initial_volume.clamp(0.0, 1.0);
        let settings = Arc::new(Mutex::new(Settings {
            volume: initial_volume,
            speed: 1.0,
            pending: None,
        }));
        let latest_settings = settings.clone();
        std::thread::Builder::new()
            .name("music-playback".into())
            .spawn(move || {
                let mut output = None;
                let mut player: Option<Player> = None;
                let mut state = Snapshot::default();
                let mut volume = initial_volume;
                let mut speed = 1.0;
                let mut media_position = Arc::new(Mutex::new(Duration::ZERO));
                loop {
                    let command = if state.playing {
                        match receiver.recv_timeout(Duration::from_millis(200)) {
                            Ok(command) => Some(command),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match receiver.recv() {
                            Ok(command) => Some(command),
                            Err(_) => break,
                        }
                    };
                    let revision = command.as_ref().map(|request| request.revision);
                    let account_epoch = command.as_ref().and_then(|request| request.account_epoch);
                    if let Some(request) = &command
                        && !request.applies_to(state.session, latest.load(Ordering::Acquire))
                    {
                        state.revision = request.revision;
                        *shared.lock().unwrap() = state.clone();
                        continue;
                    }
                    match command.map(|request| request.command) {
                        Some(Command::Load(input, position)) => {
                            let request = revision.unwrap();
                            if latest.load(Ordering::Acquire) > request {
                                continue;
                            }
                            if let Some(old) = player.take() {
                                old.stop();
                            }
                            media_position = Arc::new(Mutex::new(Duration::ZERO));
                            state = Snapshot {
                                session: revision.unwrap(),
                                ..Snapshot::default()
                            };
                            let result = (|| -> Result<Player, String> {
                                let source = match input {
                                    AudioInput::Online(track) => {
                                        let buffered = providers.buffer_audio(
                                            &track,
                                            account_epoch.ok_or("播放账号上下文缺失")?,
                                            || latest.load(Ordering::Acquire) > request,
                                        )?;
                                        state.quality = buffered.quality;
                                        state.trial = buffered.trial;
                                        Decoder::try_from(buffered.file)
                                            .map(|source| {
                                                Box::new(source)
                                                    as Box<dyn Source<Item = f32> + Send>
                                            })
                                            .map_err(|_| {
                                                "在线音频无法解码，请换一首或重试".to_string()
                                            })?
                                    }
                                    input => decode(input)?,
                                };
                                if latest.load(Ordering::Acquire) > request {
                                    return Err("播放请求已取消".into());
                                }
                                if output.is_none() {
                                    output = Some(
                                        open_output()
                                            .map_err(|e| format!("无法打开音频设备：{e}"))?,
                                    );
                                }
                                state.duration =
                                    source.total_duration().filter(|value| !value.is_zero());
                                let next = Player::connect_new(output.as_ref().unwrap().mixer());
                                next.pause();
                                next.set_volume(volume);
                                next.set_speed(speed);
                                next.append(track_media_position(source, media_position.clone()));
                                let position =
                                    crate::domain::resume_position(position, state.duration);
                                if !position.is_zero() {
                                    seek_media(&next, position, speed, &media_position).map_err(
                                        |_| "无法恢复播放位置，可再次点击播放从头开始".to_string(),
                                    )?;
                                }
                                Ok(next)
                            })();
                            match result {
                                Ok(next) => {
                                    if latest.load(Ordering::Acquire) > request {
                                        next.stop();
                                        continue;
                                    }
                                    next.play();
                                    player = Some(next);
                                    state.playing = true;
                                }
                                Err(_) if latest.load(Ordering::Acquire) > request => continue,
                                Err(error) => {
                                    output = None;
                                    state.error = Some(error);
                                    state.load_failed = true;
                                }
                            }
                        }
                        Some(Command::Stop) => {
                            if let Some(old) = player.take() {
                                old.stop();
                            }
                            output = None;
                            state = Snapshot {
                                session: revision.unwrap(),
                                ..Snapshot::default()
                            };
                        }
                        Some(Command::Toggle) => {
                            if let Some(player) = &player {
                                if player.is_paused() {
                                    player.play();
                                } else {
                                    player.pause();
                                }
                                state.playing = !player.is_paused() && !player.empty();
                                state.clear_control_error();
                            }
                        }
                        Some(Command::Seek(position)) => {
                            if let Some(player) = &player {
                                let position = state
                                    .duration
                                    .map_or(position, |duration| position.min(duration));
                                match seek_media(player, position, speed, &media_position) {
                                    Ok(()) => state.clear_control_error(),
                                    Err(error) => {
                                        state.error = Some(format!("无法定位到该位置：{error}"))
                                    }
                                }
                            }
                        }
                        Some(Command::Settings) => {
                            {
                                let mut wanted = latest_settings.lock().unwrap();
                                wanted.pending = None;
                                volume = wanted.volume;
                                speed = wanted.speed;
                            }
                            if let Some(player) = &player {
                                player.set_volume(volume);
                                player.set_speed(speed);
                            }
                            state.clear_control_error();
                        }
                        None => {}
                    }
                    if let Some(player) = &player {
                        state.refresh_media(player, *media_position.lock().unwrap());
                    }
                    if let Some(revision) = revision {
                        state.revision = revision;
                    }
                    *shared.lock().unwrap() = state.clone();
                }
            })
            .expect("无法创建音频工作线程");
        Self {
            commands,
            snapshot,
            sequence: Arc::new(Mutex::new(0)),
            latest_load,
            settings,
            providers: provider_handle,
        }
    }

    fn send(
        &self,
        command: Command,
        session: Option<u64>,
        changes_session: bool,
    ) -> Result<u64, String> {
        // 编号和入队必须保持同一顺序，克隆句柄并发发送不能让回执编号倒退。
        let mut sequence = self
            .sequence
            .lock()
            .map_err(|_| "播放控制状态不可用".to_string())?;
        let revision = sequence.checked_add(1).ok_or("播放指令序号已耗尽")?;
        let account_epoch = if let Command::Load(AudioInput::Online(track), _) = &command {
            Some(self.providers.epoch(track.source()))
        } else {
            None
        };
        self.commands
            .try_send(Request {
                revision,
                session: if changes_session {
                    Some(revision)
                } else {
                    session
                },
                account_epoch,
                command,
            })
            .map_err(|_| "播放控制暂忙，请稍后重试".to_string())?;
        *sequence = revision;
        if changes_session {
            self.latest_load.fetch_max(revision, Ordering::AcqRel);
        }
        Ok(revision)
    }

    pub fn load(&self, input: AudioInput) -> Result<u64, String> {
        self.load_at(input, Duration::ZERO)
    }

    pub fn load_at(&self, input: AudioInput, position: Duration) -> Result<u64, String> {
        self.send(Command::Load(input, position), None, true)
    }

    pub fn stop(&self) -> Result<u64, String> {
        self.send(Command::Stop, None, true)
    }

    pub fn toggle(&self, session: u64) -> Result<u64, String> {
        self.send(Command::Toggle, Some(session), false)
    }
    pub fn seek(&self, session: u64, position: Duration) -> Result<u64, String> {
        self.send(Command::Seek(position), Some(session), false)
    }
    pub fn volume(&self, value: f32) -> Result<u64, String> {
        if !value.is_finite() {
            return Err("音量无效".into());
        }
        self.send_settings(|settings| settings.volume = value.clamp(0.0, 1.0))
    }
    pub fn speed(&self, value: f32) -> Result<u64, String> {
        if !valid_speed(value) {
            return Err("倍速需在 0.5～2.0 之间".into());
        }
        self.send_settings(|settings| settings.speed = value)
    }

    // 拖动滑块每帧都会调整；在线歌曲缓冲时音频线程暂不取指令，逐条入队会占满通道，
    // 停止与切歌也随之发不出去。尚未处理的调整只改值并沿用同一回执。
    fn send_settings(&self, update: impl FnOnce(&mut Settings)) -> Result<u64, String> {
        let mut settings = self
            .settings
            .lock()
            .map_err(|_| "播放控制状态不可用".to_string())?;
        if let Some(revision) = settings.pending {
            update(&mut settings);
            return Ok(revision);
        }
        // 持锁入队：音频线程读取设置前必须等到本次新值写入。
        let revision = self.send(Command::Settings, None, false)?;
        update(&mut settings);
        settings.pending = Some(revision);
        Ok(revision)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().unwrap().clone()
    }
}

pub(crate) fn valid_speed(value: f32) -> bool {
    value.is_finite() && (0.5..=2.0).contains(&value)
}

fn seek_media(
    player: &Player,
    position: Duration,
    speed: f32,
    media_position: &Mutex<Duration>,
) -> Result<(), rodio::source::SeekError> {
    player.try_seek(position.div_f32(speed))?;
    *media_position.lock().unwrap() = position;
    Ok(())
}

// 必须在 Player 内部的变速器之前跟踪原媒体时间，才能在中途变速后继续同步歌词和定位。
fn track_media_position(
    source: Box<dyn Source<Item = f32> + Send>,
    position: Arc<Mutex<Duration>>,
) -> impl Source<Item = f32> + Send {
    source
        .track_position()
        .periodic_access(Duration::from_millis(20), move |source| {
            *position.lock().unwrap() = source.get_pos();
        })
}

// rodio 默认按 50ms 申请固定缓冲（44.1kHz 为 2048 帧），部分蓝牙耳机只支持到 1024；
// 其内置兜底在 macOS 上会因设备缺少 driver 描述而跳过，这里按设备声明的范围收紧后重试一次。
fn open_output() -> Result<MixerDeviceSink, rodio::DeviceSinkError> {
    use rodio::cpal::{BufferSize, SupportedBufferSize, traits::HostTrait};
    DeviceSinkBuilder::open_default_sink().or_else(|original| {
        let device = rodio::cpal::default_host()
            .default_output_device()
            .ok_or(rodio::DeviceSinkError::NoDevice)?;
        let config = rodio::cpal::traits::DeviceTrait::default_output_config(&device)
            .map_err(rodio::DeviceSinkError::DefaultSinkConfigError)?;
        // 仍以约 50ms 为目标，只在设备上限内取值；范围未知时交给系统决定。
        let buffer = match *config.buffer_size() {
            SupportedBufferSize::Range { min, max } if min <= max => {
                BufferSize::Fixed((config.sample_rate() / 20).clamp(min, max))
            }
            _ => BufferSize::Default,
        };
        DeviceSinkBuilder::from_device(device)?
            .with_buffer_size(buffer)
            .open_stream()
            .map_err(|_| original)
    })
}

pub fn decode(input: AudioInput) -> Result<Box<dyn Source<Item = f32> + Send>, String> {
    match input {
        AudioInput::Bundled(id) => Decoder::try_from(Cursor::new(id.bytes()))
            .map(|source| Box::new(source) as Box<dyn Source<Item = f32> + Send>)
            .map_err(|e| format!("试听音频无法解码：{e}")),
        AudioInput::File(path) => File::open(path)
            .map_err(|e| format!("无法读取文件：{e}"))
            .and_then(|file| {
                Decoder::try_from(file)
                    .map(|source| Box::new(source) as Box<dyn Source<Item = f32> + Send>)
                    .map_err(|e| format!("音频格式无法解码：{e}"))
            }),
        AudioInput::Online(_) => Err("在线曲目需先解析并缓冲".into()),
    }
}

#[cfg(test)]
fn recording_channel(snapshot: Snapshot) -> (AudioHandle, mpsc::Receiver<Request>) {
    let (commands, receiver) = mpsc::sync_channel::<Request>(32);
    let revision = snapshot.revision.max(snapshot.session);
    let session = snapshot.session;
    let handle = AudioHandle {
        commands,
        snapshot: Arc::new(Mutex::new(snapshot)),
        sequence: Arc::new(Mutex::new(revision)),
        latest_load: Arc::new(AtomicU64::new(session)),
        settings: Arc::new(Mutex::new(Settings {
            volume: 0.35,
            speed: 1.0,
            pending: None,
        })),
        providers: Providers::default(),
    };
    (handle, receiver)
}

#[cfg(test)]
pub(crate) fn recording_handle(snapshot: Snapshot) -> (AudioHandle, impl Fn() -> bool) {
    let (handle, receiver) = recording_channel(snapshot);
    (handle, move || {
        matches!(
            receiver.try_recv().map(|request| request.command),
            Ok(Command::Toggle)
        )
    })
}

#[cfg(test)]
pub(crate) fn recording_load_positions(
    snapshot: Snapshot,
) -> (AudioHandle, impl Fn() -> Vec<Duration>) {
    let (handle, receiver) = recording_channel(snapshot);
    (handle, move || {
        receiver
            .try_iter()
            .filter_map(|request| match request.command {
                Command::Load(_, position) => Some(position),
                _ => None,
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::{Command, Request, Snapshot, decode};
    use crate::library::{AudioInput, demo_tracks};
    use rodio::Player;
    use std::{io::Write, time::Duration};

    #[test]
    fn speed_changes_keep_media_time_and_paused_seek_uses_original_seconds() {
        use std::sync::{Arc, Mutex};
        let (mixer, mut output) = rodio::mixer::mixer(
            rodio::ChannelCount::new(1).unwrap(),
            rodio::SampleRate::new(22050).unwrap(),
        );
        let player = Player::connect_new(&mixer);
        let clock = Arc::new(Mutex::new(Duration::ZERO));
        player.append(super::track_media_position(
            decode(demo_tracks().remove(0).input).unwrap(),
            clock.clone(),
        ));
        output.by_ref().take(22050).for_each(drop);
        let first = clock.lock().unwrap().as_secs_f64();
        assert!((first - 1.0).abs() < 0.08, "normal media clock {first}");
        player.set_speed(2.0);
        output.by_ref().take(22050).for_each(drop);
        let fast = clock.lock().unwrap().as_secs_f64();
        assert!(
            (fast - 3.0).abs() < 0.1,
            "speed must advance media time, got {fast}"
        );
        player.pause();
        output.by_ref().take(11025).for_each(drop);
        let paused = *clock.lock().unwrap();
        output.by_ref().take(11025).for_each(drop);
        assert_eq!(*clock.lock().unwrap(), paused);
        let seek_clock = clock.clone();
        let seek = std::thread::spawn(move || {
            let result = super::seek_media(&player, Duration::from_secs(7), 2.0, &seek_clock);
            (player, result)
        });
        for _ in 0..5000 {
            assert!(output.by_ref().take(256).all(|sample| sample == 0.0));
            if seek.is_finished() {
                break;
            }
            std::thread::yield_now();
        }
        assert!(seek.is_finished());
        let (player, result) = seek.join().unwrap();
        result.unwrap();
        assert!(player.is_paused());
        assert_eq!(*clock.lock().unwrap(), Duration::from_secs(7));
        player.set_speed(0.5);
        player.play();
        output.by_ref().take(22050).for_each(drop);
        let slow = clock.lock().unwrap().as_secs_f64();
        assert!(
            (slow - 7.5).abs() < 0.1,
            "changing speed must not jump time, got {slow}"
        );
        let mut snapshot = Snapshot {
            duration: Some(Duration::from_secs(16)),
            ..Snapshot::default()
        };
        snapshot.refresh_media(&player, *clock.lock().unwrap());
        assert!((snapshot.position.as_secs_f64() - 7.5).abs() < 0.1);
        assert_eq!(snapshot.duration, Some(Duration::from_secs(16)));
    }

    #[test]
    fn a_draining_old_source_cannot_change_the_replacement_media_clock() {
        use std::sync::{Arc, Mutex};
        let old_clock = Arc::new(Mutex::new(Duration::ZERO));
        let current_clock = Arc::new(Mutex::new(Duration::ZERO));
        let mut old = super::track_media_position(
            decode(demo_tracks().remove(0).input).unwrap(),
            old_clock.clone(),
        );
        let mut current = super::track_media_position(
            decode(demo_tracks().remove(1).input).unwrap(),
            current_clock.clone(),
        );
        current.by_ref().take(11025).for_each(drop);
        let expected = *current_clock.lock().unwrap();
        old.by_ref().take(22050).for_each(drop);
        assert!(*old_clock.lock().unwrap() > expected);
        assert_eq!(*current_clock.lock().unwrap(), expected);
    }

    #[test]
    fn old_controls_cannot_mutate_a_replacement_session() {
        for command in [Command::Toggle, Command::Seek(Duration::ZERO)] {
            let request = Request {
                revision: 3,
                session: Some(1),
                account_epoch: None,
                command,
            };
            assert!(!request.applies_to(2, 2));
            assert!(!request.applies_to(1, 2));
        }
        let seek = Request {
            revision: 4,
            session: Some(2),
            account_epoch: None,
            command: Command::Seek(Duration::ZERO),
        };
        assert!(seek.applies_to(2, 2));
        assert!(!seek.applies_to(2, 5));
    }

    #[test]
    fn cloned_handles_enqueue_revisions_in_order() {
        let (handle, receiver) = super::recording_channel(Snapshot::default());
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let handle = handle.clone();
                std::thread::spawn(move || {
                    for _ in 0..8 {
                        handle.toggle(0).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(
            receiver
                .try_iter()
                .map(|request| request.revision)
                .collect::<Vec<_>>(),
            (1..=16).collect::<Vec<_>>()
        );
    }

    #[test]
    fn slider_drags_while_loading_do_not_block_stop() {
        let (handle, receiver) = super::recording_channel(Snapshot::default());
        // 模拟音频线程正忙于缓冲：没有消费者，拖动远超通道容量。
        let first = handle.volume(0.1).unwrap();
        for step in 0..100 {
            assert_eq!(handle.volume(step as f32 / 100.0).unwrap(), first);
            assert_eq!(handle.speed(1.5).unwrap(), first);
        }
        assert!(handle.stop().unwrap() > first, "停止不能被积压的调整挡住");
        let commands = receiver.try_iter().collect::<Vec<_>>();
        assert_eq!(commands.len(), 2);
        assert!(matches!(commands[0].command, Command::Settings));
        let settings = handle.settings.lock().unwrap();
        assert_eq!((settings.volume, settings.speed), (0.99, 1.5));
        assert_eq!(settings.pending, Some(first));
    }

    #[test]
    fn bundled_clips_decode_have_duration_and_non_silent_samples() {
        for track in demo_tracks() {
            let source = decode(track.input).unwrap();
            assert!((source.total_duration().unwrap().as_secs_f64() - 16.0).abs() < 0.01);
            assert!(source.take(22050).any(|sample| sample.abs() > 0.01));
        }
    }

    #[test]
    fn broken_file_is_an_error_instead_of_false_playing_state() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"not a sound file").unwrap();
        assert!(decode(AudioInput::File(file.path().into())).is_err());
        assert!(decode(AudioInput::File("/nonexistent/simple-music.wav".into())).is_err());
    }

    #[test]
    fn pause_at_eof_still_reports_ended_and_allows_a_fresh_play() {
        let (player, mut output) = Player::new();
        player.append(decode(demo_tracks().remove(0).input).unwrap());
        output.by_ref().take(22050 * 18).for_each(drop);
        assert!(player.empty());
        // 模拟自然结束已发生，但 UI 的暂停命令先于下一次状态采样到达。
        player.pause();
        let mut snapshot = Snapshot {
            playing: true,
            duration: Some(Duration::from_secs(16)),
            ..Snapshot::default()
        };
        snapshot.refresh(&player);
        assert!(snapshot.ended);
        assert!(!snapshot.playing);
        assert_eq!(snapshot.position, Duration::from_secs(16));
        player.append(decode(demo_tracks().remove(1).input).unwrap());
        player.play();
        snapshot.refresh(&player);
        assert!(!snapshot.ended);
        assert!(snapshot.playing);
    }

    #[test]
    fn a_paused_player_can_seek_before_the_first_audible_sample() {
        let (player, mut output) = Player::new();
        player.pause();
        player.append(decode(demo_tracks().remove(0).input).unwrap());
        let seek = std::thread::spawn(move || {
            let result = player.try_seek(Duration::from_secs(7));
            (player, result)
        });
        for _ in 0..5000 {
            assert!(output.by_ref().take(256).all(|sample| sample == 0.0));
            if seek.is_finished() {
                break;
            }
            std::thread::yield_now();
        }
        assert!(seek.is_finished(), "暂停预定位应在处理静音采样时完成");
        let (player, result) = seek.join().unwrap();
        result.unwrap();
        assert!(player.is_paused());
        assert!(player.get_pos() >= Duration::from_secs(7));
        player.play();
        assert!(output.take(22050).any(|sample| sample.abs() > 0.01));
    }
}
