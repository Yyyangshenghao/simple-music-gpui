//! 在线音频边下边读：下载线程向匿名临时文件追加字节，读取端按偏移等待已到达的部分。
//! 读取会阻塞，只能交给后台解码线程，不能直接进入实时混音回调。
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

pub(super) type ReadCancellation = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct Spool {
    state: Mutex<SpoolState>,
    changed: Condvar,
    len: u64,
}

struct SpoolState {
    file: File,
    written: u64,
    finished: Option<Result<(), io::ErrorKind>>,
}

impl Spool {
    pub fn new(len: u64) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            state: Mutex::new(SpoolState {
                file: tempfile::tempfile()?,
                written: 0,
                finished: None,
            }),
            changed: Condvar::new(),
            len,
        }))
    }

    /// 已完整写入的文件，长度以实际字节为准。
    pub fn complete(file: File, len: u64) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SpoolState {
                file,
                written: len,
                finished: Some(Ok(())),
            }),
            changed: Condvar::new(),
            len,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.written + bytes.len() as u64 > self.len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let end = state.written;
        state.file.seek(SeekFrom::Start(end))?;
        state.file.write_all(bytes)?;
        state.written += bytes.len() as u64;
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// 下载线程在任何退出路径都要调用，否则等待中的读取端不会醒来。
    /// symphonia 遇到 `Interrupted` 会原地重试，结束后的缓冲不能再返回它，否则解码线程空转。
    pub fn finish(&self, result: io::Result<()>) {
        let mut state = self.state.lock().unwrap();
        state.finished = Some(match result {
            Ok(()) if state.written < self.len => Err(io::ErrorKind::UnexpectedEof),
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                Err(io::ErrorKind::ConnectionAborted)
            }
            Err(error) => Err(error.kind()),
        });
        drop(state);
        self.changed.notify_all();
    }

    /// 下载中断或数据不完整时返回原因；仍在下载或已完整时为 `None`。
    pub fn failure(&self) -> Option<io::ErrorKind> {
        self.state.lock().unwrap().finished.and_then(Result::err)
    }

    fn wait_for(
        &self,
        position: u64,
        cancelled: Option<&ReadCancellation>,
    ) -> io::Result<MutexGuard<'_, SpoolState>> {
        let mut state = self.state.lock().unwrap();
        while state.written < position && state.finished.is_none() {
            state = if let Some(cancelled) = cancelled {
                if cancelled() {
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                // 请求取消与下载线程无关。正文停滞时也要检查，不能只等下载唤醒。
                self.changed
                    .wait_timeout(state, Duration::from_millis(50))
                    .unwrap()
                    .0
            } else {
                self.changed.wait(state).unwrap()
            };
        }
        if state.written < position
            && let Some(Err(kind)) = state.finished
        {
            return Err(kind.into());
        }
        Ok(state)
    }
}

/// 同一缓冲的独立读取位置；`reopen` 从头另开一个，供验证与正式解码分别使用。
pub struct AudioReader {
    spool: Arc<Spool>,
    offset: u64,
    cancelled: Option<ReadCancellation>,
}

impl AudioReader {
    pub fn new(spool: Arc<Spool>) -> Self {
        Self {
            spool,
            offset: 0,
            cancelled: None,
        }
    }

    pub fn reopen(&self) -> Self {
        Self {
            spool: self.spool.clone(),
            offset: 0,
            cancelled: self.cancelled.clone(),
        }
    }

    pub(super) fn with_cancellation(mut self, cancelled: ReadCancellation) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    pub fn len(&self) -> u64 {
        self.spool.len()
    }

    pub fn spool(&self) -> &Arc<Spool> {
        &self.spool
    }

    pub fn decoder(self) -> Result<rodio::Decoder<Self>, rodio::decoder::DecoderError> {
        let len = self.len();
        rodio::Decoder::builder()
            .with_data(self)
            .with_byte_len(len)
            .with_seekable(true)
            .build()
    }
}

impl Read for AudioReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() || self.offset >= self.spool.len {
            return Ok(0);
        }
        if self.cancelled.as_ref().is_some_and(|cancelled| cancelled()) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let mut state = self
            .spool
            .wait_for(self.offset + 1, self.cancelled.as_ref())?;
        let count = (state.written - self.offset).min(bytes.len() as u64) as usize;
        state.file.seek(SeekFrom::Start(self.offset))?;
        let received = state.file.read(&mut bytes[..count])?;
        self.offset += received as u64;
        Ok(received)
    }
}

impl Seek for AudioReader {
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

#[cfg(test)]
mod tests {
    use super::{AudioReader, Spool};
    use std::io::{self, Read, Seek, SeekFrom};

    #[test]
    fn reader_waits_for_bytes_and_seeks_within_a_growing_file() {
        let spool = Spool::new(3).unwrap();
        std::thread::scope(|scope| {
            let writer = spool.clone();
            scope.spawn(move || {
                for byte in [1, 2, 3] {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    writer.append(&[byte]).unwrap();
                }
                writer.finish(Ok(()));
            });
            let mut reader = AudioReader::new(spool.clone());
            reader.seek(SeekFrom::End(-1)).unwrap();
            let mut byte = [0];
            reader.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [3]);
            let mut again = reader.reopen();
            again.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [1]);
        });
        assert_eq!(spool.failure(), None);
    }

    #[test]
    fn truncated_or_cancelled_download_wakes_the_reader_with_an_error() {
        let spool = Spool::new(3).unwrap();
        spool.append(&[1, 2]).unwrap();
        spool.finish(Ok(()));
        let mut reader = AudioReader::new(spool.clone());
        let mut bytes = [0; 3];
        assert_eq!(
            reader.read_exact(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(spool.failure(), Some(io::ErrorKind::UnexpectedEof));
        assert!(spool.append(&[3, 4]).is_err(), "不能写超声明长度");

        let cancelled = Spool::new(3).unwrap();
        let waiting = AudioReader::new(cancelled.clone());
        let handle = std::thread::spawn(move || {
            let mut waiting = waiting;
            waiting.read(&mut [0]).map_err(|error| error.kind())
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        cancelled.finish(Err(io::ErrorKind::Interrupted.into()));
        // 不能把 Interrupted 交给 symphonia，否则它会无限重试。
        assert_eq!(
            handle.join().unwrap(),
            Err(io::ErrorKind::ConnectionAborted)
        );
    }
}
