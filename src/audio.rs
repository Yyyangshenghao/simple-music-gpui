use crate::library::AudioInput;
use crate::providers::{
    Providers,
    spool::{AudioReader, Spool},
};
use rodio::{
    ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source,
};
use std::{
    collections::VecDeque,
    fs::File,
    io::Cursor,
    sync::{
        Arc, Condvar, Mutex,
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
    pub seeking: bool,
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
            seeking: false,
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

    fn refresh_media(&mut self, player: &Player, position: Duration, download: Option<&Spool>) {
        self.refresh(player);
        if self.ended && download.is_some_and(|spool| spool.failure().is_some()) {
            self.ended = false;
            self.seeking = false;
            self.load_failed = true;
            self.error = Some("音频下载中断，请重试".into());
        }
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
    // 取最新的音量；值放在 `Settings` 中，未处理前的后续调整并入同一条指令。
    Settings,
}

struct Settings {
    volume: f32,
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
                let mut media_position = Arc::new(Mutex::new(Duration::ZERO));
                let mut resume_checkpoint = None;
                let mut online: Option<Arc<StreamShared>> = None;
                let mut download: Option<Arc<Spool>> = None;
                loop {
                    let command = if state.playing || state.seeking {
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
                            resume_checkpoint = None;
                            online = None;
                            download = None;
                            media_position = Arc::new(Mutex::new(Duration::ZERO));
                            state = Snapshot {
                                session: revision.unwrap(),
                                ..Snapshot::default()
                            };
                            let result = (|| -> Result<Player, String> {
                                let cancel_load = latest.clone();
                                let cancel = move || cancel_load.load(Ordering::Acquire) > request;
                                let buffered = match &input {
                                    AudioInput::Online(track) => Some(providers.buffer_audio(
                                        track,
                                        account_epoch.ok_or("播放账号上下文缺失")?,
                                        cancel,
                                    )?),
                                    AudioInput::Qishui(id) => {
                                        Some(crate::providers::qishui_audio::buffer(id, cancel)?)
                                    }
                                    _ => None,
                                };
                                let source: Box<dyn Source<Item = f32> + Send> =
                                    if let Some(buffered) = buffered {
                                        state.quality = buffered.quality;
                                        state.trial = buffered.trial;
                                        download = Some(buffered.file.spool().clone());
                                        // 在线音源自带媒体时钟：欠载补静音时不推进歌词与进度。
                                        let stream = OnlineStream::start(
                                            buffered.file,
                                            media_position.clone(),
                                        )?;
                                        online = Some(stream.shared.clone());
                                        Box::new(stream)
                                    } else {
                                        Box::new(track_media_position(
                                            decode(input)?,
                                            media_position.clone(),
                                        ))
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
                                next.append(source);
                                let position =
                                    crate::domain::resume_position(position, state.duration);
                                if !position.is_zero() {
                                    resume_checkpoint = online.as_ref().map(|_| position);
                                    seek_media(
                                        &next,
                                        position,
                                        online.is_none().then_some(&media_position),
                                    )
                                    .map_err(|_| {
                                        "无法恢复播放位置，可再次点击播放从头开始".to_string()
                                    })?;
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
                                    online = None;
                                    download = None;
                                    state.error = Some(error);
                                    state.load_failed = true;
                                }
                            }
                        }
                        Some(Command::Stop) => {
                            if let Some(old) = player.take() {
                                old.stop();
                            }
                            resume_checkpoint = None;
                            online = None;
                            download = None;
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
                                match seek_media(
                                    player,
                                    position,
                                    online.is_none().then_some(&media_position),
                                ) {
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
                            }
                            if let Some(player) = &player {
                                player.set_volume(volume);
                            }
                            state.clear_control_error();
                        }
                        None => {}
                    }
                    if let Some(stream) = &online {
                        let mut stream = stream.state.lock().unwrap();
                        state.seeking = stream.seeking;
                        let error = stream.seek_error.take();
                        drop(stream);
                        if let Some(error) = error {
                            online = None;
                            download = None;
                            state.seeking = false;
                            // 解码器出错后位置未定义，保留最后可信时钟并让播放键从头重试。
                            if let Some(old) = player.take() {
                                old.stop();
                            }
                            output = None;
                            state.position = resume_checkpoint
                                .take()
                                .unwrap_or_else(|| *media_position.lock().unwrap());
                            state.playing = false;
                            state.ended = false;
                            state.load_failed = true;
                            state.error = Some(format!("无法定位到该位置，可重新播放：{error}"));
                        }
                    }
                    if let Some(player) = &player {
                        let position = *media_position.lock().unwrap();
                        state.refresh_media(player, position, download.as_deref());
                        if state.seeking {
                            if let Some(checkpoint) = resume_checkpoint {
                                state.position = checkpoint;
                                state.playing = false;
                            }
                        } else {
                            resume_checkpoint = None;
                        }
                    }
                    if state.load_failed
                        && let Some(old) = player.take()
                    {
                        old.stop();
                        online = None;
                        download = None;
                        output = None;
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

    #[cfg(test)]
    pub(crate) fn set_snapshot_for_test(&self, snapshot: Snapshot) {
        *self.snapshot.lock().unwrap() = snapshot;
    }
}

fn seek_media(
    player: &Player,
    position: Duration,
    local_clock: Option<&Mutex<Duration>>,
) -> Result<(), rodio::source::SeekError> {
    player.try_seek(position)?;
    if let Some(clock) = local_clock {
        *clock.lock().unwrap() = position;
    }
    Ok(())
}

// 在音源进入 Player 前跟踪媒体时间，歌词与定位都以它为准。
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

const STREAM_FRAMES: usize = 1024;
// 约 1 秒（44.1kHz）的已解码采样；低于一半时唤醒解码线程补齐。
const STREAM_CHUNKS: usize = 48;

struct StreamShared {
    state: Mutex<StreamState>,
    changed: Condvar,
}

#[derive(Default)]
struct StreamState {
    chunks: VecDeque<Vec<f32>>,
    generation: u64,
    seek: Option<Duration>,
    seeking: bool,
    seek_error: Option<String>,
    finished: bool,
    closed: bool,
}

/// 在线音源：后台线程边下边解码，实时混音回调只从有界队列取已解码采样，
/// 数据未到时输出整帧静音而不阻塞。
struct OnlineStream {
    shared: Arc<StreamShared>,
    chunk: Vec<f32>,
    index: usize,
    silence: usize,
    // 已输出采样在当前帧内的声道位置；定位后先补齐本帧，避免左右声道错位。
    phase: usize,
    channels: ChannelCount,
    sample_rate: SampleRate,
    duration: Option<Duration>,
    position: Arc<Mutex<Duration>>,
    base: Duration,
    frames: u64,
}

impl OnlineStream {
    fn start(reader: AudioReader, position: Arc<Mutex<Duration>>) -> Result<Self, String> {
        let shared = Arc::new(StreamShared {
            state: Mutex::new(StreamState::default()),
            changed: Condvar::new(),
        });
        let (ready, format) = mpsc::sync_channel(1);
        let worker = shared.clone();
        let clock = position.clone();
        std::thread::Builder::new()
            .name("online-decode".into())
            .spawn(move || {
                let Ok(decoder) = reader.decoder() else {
                    let _ = ready.send(None);
                    return;
                };
                let _ = ready.send(Some((
                    decoder.channels(),
                    decoder.sample_rate(),
                    decoder.total_duration(),
                )));
                decode_stream(decoder, &worker, &clock);
            })
            .map_err(|_| "无法启动在线音频解码".to_string())?;
        let (channels, sample_rate, duration) = format
            .recv()
            .ok()
            .flatten()
            .ok_or("在线音频无法解码，请换一首或重试")?;
        Ok(Self {
            shared,
            chunk: Vec::new(),
            index: 0,
            silence: 0,
            phase: 0,
            channels,
            sample_rate,
            duration,
            position,
            base: Duration::ZERO,
            frames: 0,
        })
    }

    fn advance_clock(&mut self) {
        self.frames += 1;
        let rate = u64::from(self.sample_rate.get());
        if self.frames.is_multiple_of((rate / 50).max(1)) {
            *self.position.lock().unwrap() = self.base
                + Duration::from_secs(self.frames / rate)
                + Duration::from_nanos(self.frames % rate * 1_000_000_000 / rate);
        }
    }
}

fn decode_stream(
    mut decoder: impl Source<Item = f32>,
    shared: &StreamShared,
    clock: &Mutex<Duration>,
) {
    let chunk_len = STREAM_FRAMES * usize::from(decoder.channels().get());
    let mut generation = 0;
    loop {
        let mut state = shared.state.lock().unwrap();
        loop {
            if state.closed {
                return;
            }
            if let Some(target) = state.seek.take() {
                generation = state.generation;
                drop(state);
                let result = decoder.try_seek(target);
                state = shared.state.lock().unwrap();
                if generation == state.generation && !state.closed {
                    state.seeking = false;
                    match result {
                        Ok(()) => *clock.lock().unwrap() = target,
                        Err(error) => {
                            state.seek_error = Some(error.to_string());
                            return;
                        }
                    }
                }
                continue;
            }
            if !state.finished && state.chunks.len() < STREAM_CHUNKS {
                break;
            }
            state = shared.changed.wait(state).unwrap();
        }
        drop(state);
        let mut chunk = Vec::with_capacity(chunk_len);
        chunk.extend(decoder.by_ref().take(chunk_len));
        let ended = chunk.len() < chunk_len;
        let mut state = shared.state.lock().unwrap();
        // 解码期间发生过定位时丢弃这一块，避免旧位置的采样混进新位置。
        if state.generation == generation {
            if !chunk.is_empty() {
                state.chunks.push_back(chunk);
            }
            state.finished = ended;
        }
    }
}

impl Iterator for OnlineStream {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.next_sample()?;
        self.phase = (self.phase + 1) % usize::from(self.channels.get());
        Some(sample)
    }
}

impl OnlineStream {
    fn next_sample(&mut self) -> Option<f32> {
        loop {
            if let Some(&sample) = self.chunk.get(self.index) {
                self.index += 1;
                if self.index.is_multiple_of(usize::from(self.channels.get())) {
                    self.advance_clock();
                }
                return Some(sample);
            }
            if self.silence > 0 {
                self.silence -= 1;
                return Some(0.0);
            }
            let mut state = self.shared.state.lock().unwrap();
            if let Some(chunk) = state.chunks.pop_front() {
                if state.chunks.len() == STREAM_CHUNKS / 2 {
                    self.shared.changed.notify_all();
                }
                drop(state);
                self.chunk = chunk;
                self.index = 0;
                continue;
            }
            if state.finished && state.seek.is_none() {
                return None;
            }
            drop(state);
            self.silence = usize::from(self.channels.get()) - 1;
            return Some(0.0);
        }
    }
}

impl Source for OnlineStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }

    // 在混音回调内调用：只登记目标并清空队列，实际定位交给解码线程。
    fn try_seek(&mut self, position: Duration) -> Result<(), rodio::source::SeekError> {
        let position = self
            .duration
            .map_or(position, |duration| position.min(duration));
        let mut state = self.shared.state.lock().unwrap();
        state.generation += 1;
        state.seek = Some(position);
        state.seeking = true;
        state.chunks.clear();
        state.finished = false;
        drop(state);
        self.shared.changed.notify_all();
        self.chunk.clear();
        self.index = 0;
        let channels = usize::from(self.channels.get());
        self.silence = (channels - self.phase) % channels;
        self.base = position;
        self.frames = 0;
        Ok(())
    }
}

impl Drop for OnlineStream {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().closed = true;
        self.shared.changed.notify_all();
    }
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
        AudioInput::Online(_) | AudioInput::Qishui(_) => Err("在线曲目需先解析并缓冲".into()),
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
    use super::{AudioReader, Command, OnlineStream, Request, Snapshot, decode};
    use crate::library::{AudioInput, demo_tracks};
    use rodio::{Decoder, Player, Source};
    use std::{
        io::{Cursor, Write},
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[test]
    fn pause_holds_the_media_clock_and_paused_seek_moves_it() {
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
        player.pause();
        output.by_ref().take(11025).for_each(drop);
        let paused = *clock.lock().unwrap();
        output.by_ref().take(11025).for_each(drop);
        assert_eq!(*clock.lock().unwrap(), paused);
        let seek_clock = clock.clone();
        let seek = std::thread::spawn(move || {
            let result = super::seek_media(&player, Duration::from_secs(7), Some(&seek_clock));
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
        player.play();
        output.by_ref().take(11025).for_each(drop);
        let resumed = clock.lock().unwrap().as_secs_f64();
        assert!(
            (resumed - 7.5).abs() < 0.1,
            "resuming must continue from the seek target, got {resumed}"
        );
        let mut snapshot = Snapshot {
            duration: Some(Duration::from_secs(16)),
            ..Snapshot::default()
        };
        snapshot.refresh_media(&player, *clock.lock().unwrap(), None);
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
        }
        assert!(handle.stop().unwrap() > first, "停止不能被积压的调整挡住");
        let commands = receiver.try_iter().collect::<Vec<_>>();
        assert_eq!(commands.len(), 2);
        assert!(matches!(commands[0].command, Command::Settings));
        let settings = handle.settings.lock().unwrap();
        assert_eq!(settings.volume, 0.99);
        assert_eq!(settings.pending, Some(first));
    }

    fn growing_wav() -> (Arc<crate::providers::spool::Spool>, &'static [u8]) {
        let bytes: &'static [u8] = include_bytes!("../assets/morning.wav");
        let spool = crate::providers::spool::Spool::new(bytes.len() as u64).unwrap();
        spool.append(&bytes[..64 * 1024]).unwrap();
        (spool, bytes)
    }

    #[test]
    fn online_stream_plays_while_downloading_and_matches_the_whole_file() {
        let (spool, bytes) = growing_wav();
        let position = Arc::new(Mutex::new(Duration::ZERO));
        let stream = OnlineStream::start(AudioReader::new(spool.clone()), position.clone())
            .expect("开头字节到达即可开始解码");
        assert_eq!(stream.total_duration(), Some(Duration::from_secs(16)));
        let writer = spool.clone();
        let feeder = std::thread::spawn(move || {
            for part in bytes[64 * 1024..].chunks(32 * 1024) {
                std::thread::sleep(Duration::from_millis(1));
                writer.append(part).unwrap();
            }
            writer.finish(Ok(()));
        });
        let channels = usize::from(stream.channels().get());
        // 欠载补的是整帧静音；两边都去掉全零帧后应逐样本一致。
        let audible = |samples: Vec<f32>| -> Vec<f32> {
            samples
                .chunks(channels)
                .filter(|frame| frame.iter().any(|value| *value != 0.0))
                .flatten()
                .copied()
                .collect()
        };
        let expected = audible(Decoder::try_from(Cursor::new(bytes)).unwrap().collect());
        let played = audible(stream.collect());
        feeder.join().unwrap();
        assert!(!expected.is_empty());
        assert!(played == expected, "渐进播放的采样应与整曲解码一致");
        assert!(*position.lock().unwrap() > Duration::from_secs(15));
    }

    #[test]
    fn online_stream_underrun_is_silent_and_does_not_advance_the_clock() {
        let bytes: &'static [u8] = include_bytes!("../assets/morning.wav");
        let spool = crate::providers::spool::Spool::new(bytes.len() as u64).unwrap();
        spool.append(&bytes[..4096]).unwrap();
        let position = Arc::new(Mutex::new(Duration::ZERO));
        let mut stream =
            OnlineStream::start(AudioReader::new(spool.clone()), position.clone()).unwrap();
        // 先取完已到达的少量数据，之后应得到静音而不是结束或阻塞。
        let silent = stream
            .by_ref()
            .take(200_000)
            .filter(|value| *value == 0.0)
            .count();
        assert!(silent > 100_000);
        let before = *position.lock().unwrap();
        assert!(before < Duration::from_millis(100));
        stream.try_seek(Duration::from_secs(10)).unwrap();
        assert_eq!(*position.lock().unwrap(), before);
        spool.append(&bytes[4096..]).unwrap();
        spool.finish(Ok(()));
        let audible = stream
            .by_ref()
            .take(2_000_000)
            .any(|value| value.abs() > 0.01);
        assert!(audible, "数据到达并定位后应继续出声");
        assert!(*position.lock().unwrap() >= Duration::from_secs(10));
    }

    #[test]
    fn rejected_online_seek_preserves_clock_and_reports_failure() {
        let clock = Mutex::new(Duration::from_secs(2));
        let shared = super::StreamShared {
            state: Mutex::new(super::StreamState {
                generation: 1,
                seek: Some(Duration::from_secs(9)),
                seeking: true,
                ..Default::default()
            }),
            changed: Default::default(),
        };
        super::decode_stream(rodio::source::Empty::new(), &shared, &clock);
        let state = shared.state.lock().unwrap();
        assert!(state.seek_error.is_some());
        assert!(!state.seeking && !state.finished);
        assert_eq!(*clock.lock().unwrap(), Duration::from_secs(2));
    }

    // 左声道恒为正、右声道恒为负的立体声 PCM，用于检查声道是否错位。
    fn stereo_wav(seconds: u32) -> Vec<u8> {
        let rate = 8000u32;
        let data = rate * seconds * 4;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for _ in 0..rate * seconds {
            bytes.extend_from_slice(&8000i16.to_le_bytes());
            bytes.extend_from_slice(&(-8000i16).to_le_bytes());
        }
        bytes
    }

    #[test]
    fn seeking_in_the_middle_of_a_frame_keeps_left_and_right_channels() {
        let bytes = stereo_wav(4);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let spool = crate::providers::spool::Spool::complete(file, bytes.len() as u64);
        let mut stream = OnlineStream::start(AudioReader::new(spool), Arc::default()).unwrap();
        let first = std::iter::from_fn(|| stream.next())
            .find(|value| *value != 0.0)
            .unwrap();
        assert!(first > 0.0, "首个有声采样应为左声道");
        assert_eq!(stream.phase, 1);
        stream.try_seek(Duration::from_secs(2)).unwrap();
        assert_eq!(stream.next(), Some(0.0), "先补齐被打断的一帧");
        let frame: Vec<f32> = std::iter::from_fn(|| stream.next())
            .collect::<Vec<_>>()
            .chunks(2)
            .find(|frame| frame.iter().any(|value| *value != 0.0))
            .unwrap()
            .to_vec();
        assert!(frame[0] > 0.0 && frame[1] < 0.0, "定位后左右声道不应互换");
    }

    #[test]
    fn interrupted_download_preserves_media_position_and_reports_retry_instead_of_eof() {
        let (spool, _) = growing_wav();
        let position = Arc::new(Mutex::new(Duration::ZERO));
        let stream =
            OnlineStream::start(AudioReader::new(spool.clone()), position.clone()).unwrap();
        let mut snapshot = Snapshot {
            duration: stream.total_duration(),
            ..Snapshot::default()
        };
        let (player, mut output) = Player::new();
        player.append(stream);
        spool.finish(Err(std::io::ErrorKind::Interrupted.into()));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !player.empty() && std::time::Instant::now() < deadline {
            output.by_ref().take(1024).for_each(drop);
            std::thread::yield_now();
        }
        assert!(player.empty(), "下载中断后音源应结束而不是无限静音");
        let position = *position.lock().unwrap();
        assert!(position > Duration::ZERO && position < snapshot.duration.unwrap());
        snapshot.refresh_media(&player, position, Some(&spool));
        assert_eq!(snapshot.position, position);
        assert!(snapshot.load_failed);
        assert!(!snapshot.playing && !snapshot.ended);
        assert_eq!(snapshot.error.as_deref(), Some("音频下载中断，请重试"));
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
