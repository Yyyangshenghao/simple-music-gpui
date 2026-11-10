//! 渐进解码实验。解码在测试线程完成，阻塞读取不会进入播放器的实时输出回调。
use super::{AudioInput, OnlineSource, Providers};
use rodio::{Decoder, Source};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

const CHUNK: usize = 64 * 1024;
const INTERVAL: Duration = Duration::from_millis(50); // 每路 1.25 MiB/s
const PREROLL: u64 = (CHUNK * 2) as u64;

struct Spool {
    state: Mutex<SpoolState>,
    changed: Condvar,
    len: u64,
}

struct SpoolState {
    file: File,
    written: u64,
    finished: Option<io::Result<()>>,
}

impl Spool {
    fn new(len: u64) -> io::Result<Self> {
        Ok(Self {
            state: Mutex::new(SpoolState {
                file: tempfile::tempfile()?,
                written: 0,
                finished: None,
            }),
            changed: Condvar::new(),
            len,
        })
    }

    fn replay(&self, mut input: impl Read) {
        let result = (|| -> io::Result<()> {
            let mut chunk = [0; CHUNK];
            let mut deadline = Instant::now();
            let mut remaining = self.len;
            while remaining > 0 {
                let count = remaining.min(CHUNK as u64) as usize;
                input.read_exact(&mut chunk[..count])?;
                deadline += INTERVAL;
                thread::sleep(deadline.saturating_duration_since(Instant::now()));
                let mut state = self.state.lock().unwrap();
                let end = state.written;
                state.file.seek(SeekFrom::Start(end))?;
                state.file.write_all(&chunk[..count])?;
                state.written += count as u64;
                remaining -= count as u64;
                self.changed.notify_all();
            }
            Ok(())
        })();
        self.state.lock().unwrap().finished = Some(result);
        self.changed.notify_all();
    }

    fn wait_for(&self, position: u64) -> io::Result<std::sync::MutexGuard<'_, SpoolState>> {
        let state = self
            .changed
            .wait_while(self.state.lock().unwrap(), |state| {
                state.written < position && state.finished.is_none()
            })
            .unwrap();
        if let Some(Err(error)) = &state.finished {
            return Err(io::Error::new(error.kind(), error.to_string()));
        }
        Ok(state)
    }
}

struct GrowingFile {
    spool: Arc<Spool>,
    offset: u64,
}

impl Read for GrowingFile {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() || self.offset >= self.spool.len {
            return Ok(0);
        }
        let mut state = self.spool.wait_for(self.offset + 1)?;
        let count = (state.written - self.offset).min(bytes.len() as u64) as usize;
        state.file.seek(SeekFrom::Start(self.offset))?;
        let received = state.file.read(&mut bytes[..count])?;
        self.offset += received as u64;
        Ok(received)
    }
}

impl Seek for GrowingFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.offset = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.offset.checked_add_signed(offset),
            SeekFrom::End(offset) => self.spool.len.checked_add_signed(offset),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

#[derive(Debug, PartialEq)]
struct Decoded {
    samples: u64,
    hash: u64,
}

fn measure(file: &mut File, progressive: bool) -> (u128, Decoded) {
    file.rewind().unwrap();
    let spool = Arc::new(Spool::new(file.metadata().unwrap().len()).unwrap());
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| spool.replay(file));
        let ready = if progressive {
            PREROLL.min(spool.len)
        } else {
            spool.len
        };
        drop(spool.wait_for(ready).unwrap());
        let mut decoder = Decoder::builder()
            .with_data(GrowingFile {
                spool: spool.clone(),
                offset: 0,
            })
            .with_byte_len(spool.len)
            .with_seekable(true)
            .build()
            .expect("曲目需要支持解码");
        let mut first = None;
        let mut decoded = Decoded {
            samples: 0,
            hash: 0,
        };
        for sample in decoder.by_ref() {
            if first.is_none() && sample.abs() > 0.00001 {
                first = Some(start.elapsed().as_millis());
            }
            decoded.samples += 1;
            decoded.hash = decoded.hash.rotate_left(7) ^ u64::from(sample.to_bits());
        }
        (first.expect("应有非静音采样"), decoded)
    })
}

#[test]
fn growing_file_can_seek_and_detect_a_truncated_replay() {
    let spool = Arc::new(Spool::new(3).unwrap());
    thread::scope(|scope| {
        scope.spawn(|| spool.replay(&[1, 2, 3][..]));
        let mut reader = GrowingFile {
            spool: spool.clone(),
            offset: 0,
        };
        reader.seek(SeekFrom::End(-1)).unwrap();
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [3]);
        reader.rewind().unwrap();
        reader.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [1]);
    });
    let truncated = Spool::new(3).unwrap();
    truncated.replay(&[1, 2][..]);
    assert_eq!(
        truncated.wait_for(3).err().unwrap().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

fn probe(source: OnlineSource, playlist: &str) {
    let providers = Providers::default();
    let tracks = providers.open_playlist(source, playlist, 0).unwrap().tracks;
    let (track, mut buffered, live_ms) = tracks
        .iter()
        .take(3)
        .find_map(|track| {
            let AudioInput::Online(identity) = &track.input else {
                return None;
            };
            let start = Instant::now();
            let buffered = providers.buffer_audio(identity, 0, || false).ok()?;
            (!buffered.trial).then_some((track, buffered, start.elapsed().as_millis()))
        })
        .expect("前三首需要至少一首可整曲缓冲的游客曲目");
    let decoder = Decoder::try_from(buffered.file.try_clone().unwrap()).unwrap();
    eprintln!(
        "{} | {} | {} | {} B | {} Hz | {} ch | 当前公网整曲缓冲与验证 {} ms",
        source.label(),
        track.title,
        buffered.quality,
        buffered.file.metadata().unwrap().len(),
        decoder.sample_rate(),
        decoder.channels(),
        live_ms
    );
    drop(decoder);
    for round in 1..=5 {
        let (baseline, full) = measure(&mut buffered.file, false);
        let (progressive, growing) = measure(&mut buffered.file, true);
        assert_eq!(full, growing, "渐进解码应产生一致的整曲采样");
        eprintln!(
            "{} | {round} | 整曲缓冲 {baseline} ms | 渐进 {progressive} ms | {} 采样一致",
            source.label(),
            full.samples
        );
    }
}

#[test]
#[ignore = "公开平台各读一首可授权音频，以固定速率重放两种解码路径，不使用账号或扬声器"]
fn live_progressive_audio_probe() {
    thread::scope(|scope| {
        scope.spawn(|| probe(OnlineSource::Netease, "3778678"));
        scope.spawn(|| probe(OnlineSource::Qq, "7891591354"));
    });
}
