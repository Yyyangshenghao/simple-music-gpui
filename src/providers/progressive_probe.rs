//! 渐进解码实验。解码在测试线程完成，阻塞读取不会进入播放器的实时输出回调。
use super::spool::{AudioReader, Spool};
use super::{AudioInput, OnlineSource, Providers};
use rodio::{Decoder, Source};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    thread,
    time::{Duration, Instant},
};

const CHUNK: usize = 64 * 1024;
const INTERVAL: Duration = Duration::from_millis(50); // 每路 1.25 MiB/s
const PREROLL: u64 = (CHUNK * 2) as u64;

// 按固定速率把整曲样本重放进生产用的缓冲，模拟限速网络。
fn replay(spool: &Spool, mut input: impl Read) {
    let result = (|| -> io::Result<()> {
        let mut chunk = [0; CHUNK];
        let mut deadline = Instant::now();
        let mut remaining = spool.len();
        while remaining > 0 {
            let count = remaining.min(CHUNK as u64) as usize;
            input.read_exact(&mut chunk[..count])?;
            deadline += INTERVAL;
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            spool.append(&chunk[..count])?;
            remaining -= count as u64;
        }
        Ok(())
    })();
    spool.finish(result);
}

#[derive(Debug, PartialEq)]
struct Decoded {
    samples: u64,
    hash: u64,
}

fn measure(file: &mut File, progressive: bool) -> (u128, Decoded) {
    file.rewind().unwrap();
    let len = file.metadata().unwrap().len();
    let spool = Spool::new(len).unwrap();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| replay(&spool, file));
        let ready = if progressive { PREROLL.min(len) } else { len };
        let mut probe = AudioReader::new(spool.clone());
        probe.seek(SeekFrom::Start(ready - 1)).unwrap();
        probe.read_exact(&mut [0]).unwrap();
        let mut decoder = AudioReader::new(spool.clone())
            .decoder()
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

fn probe(source: OnlineSource, playlist: &str) {
    let providers = Providers::default();
    let tracks = providers.open_playlist(source, playlist, 0).unwrap().tracks;
    let (track, buffered, mut file, live_ms) = tracks
        .iter()
        .take(3)
        .find_map(|track| {
            let AudioInput::Online(identity) = &track.input else {
                return None;
            };
            let start = Instant::now();
            let buffered = providers.buffer_audio(identity, 0, || false).ok()?;
            let elapsed = start.elapsed().as_millis();
            let mut file = tempfile::tempfile().unwrap();
            io::copy(&mut buffered.file.reopen(), &mut file).unwrap();
            file.rewind().unwrap();
            (!buffered.trial).then_some((track, buffered, file, elapsed))
        })
        .expect("前三首需要至少一首可缓冲的游客曲目");
    let decoder = Decoder::try_from(file.try_clone().unwrap()).unwrap();
    eprintln!(
        "{} | {} | {} | {} B | {} Hz | {} ch | 公网首个采样就绪 {} ms",
        source.label(),
        track.title,
        buffered.quality,
        file.metadata().unwrap().len(),
        decoder.sample_rate(),
        decoder.channels(),
        live_ms
    );
    drop(decoder);
    for round in 1..=5 {
        let (baseline, full) = measure(&mut file, false);
        let (progressive, growing) = measure(&mut file, true);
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
