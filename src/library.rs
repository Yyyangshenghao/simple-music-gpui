pub use crate::domain::{OnlineSource, OnlineTrack};
use rodio::Source;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DemoTrackId {
    Morning,
    Tide,
    Night,
}

impl DemoTrackId {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Morning => include_bytes!("../assets/morning.wav"),
            Self::Tide => include_bytes!("../assets/tide.wav"),
            Self::Night => include_bytes!("../assets/night.wav"),
        }
    }
}

#[derive(Clone)]
pub enum AudioInput {
    Bundled(DemoTrackId),
    File(PathBuf),
    Online(OnlineTrack),
    Qishui(crate::domain::QishuiTrackId),
}

#[derive(Clone)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub artists: Arc<[ArtistCredit]>,
    pub cover_url: Option<String>,
    pub input: AudioInput,
    pub duration: Option<Duration>,
    pub color: u32,
    pub liked: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ArtistCredit {
    pub name: String,
    pub id: Option<String>,
}

#[derive(PartialEq, Eq, Hash)]
enum SongKey<'a> {
    Bundled(DemoTrackId),
    File(&'a Path),
    Online(OnlineSource, &'a str),
    Qishui(&'a str),
}

/// 批量同步红心时只扫一次曲库；索引借用歌曲身份，不复制路径或平台 ID。
pub(crate) fn sync_liked<'a>(library: &[Track], tracks: impl IntoIterator<Item = &'a mut Track>) {
    let mut tracks = tracks.into_iter().peekable();
    if tracks.peek().is_none() {
        return;
    }
    let liked: HashSet<_> = library
        .iter()
        .filter(|track| track.liked)
        .map(Track::song_key)
        .collect();
    for track in tracks {
        track.liked = liked.contains(&track.song_key());
    }
}

// 只保存可公开读取的当前来源图片地址；请求参数和片段不进入界面或存档。
pub fn normalize_cover_url(raw: &str, source: OnlineSource) -> Option<String> {
    if raw.len() > 2048 {
        return None;
    }
    let raw = raw.trim();
    let mut url = if raw.starts_with("//") {
        reqwest::Url::parse(&format!("https:{raw}")).ok()?
    } else {
        reqwest::Url::parse(raw).ok()?
    };
    let host = url.host_str()?;
    let allowed = match source {
        OnlineSource::Netease => host == "music.126.net" || host.ends_with(".music.126.net"),
        OnlineSource::Qq => ["y.gtimg.cn", "qpic.y.qq.com", "music-file.y.qq.com"].contains(&host),
    };
    if !allowed
        || !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url
            .port()
            .is_some_and(|port| port != 443 && !(url.scheme() == "http" && port == 80))
        || url.path() == "/"
    {
        return None;
    }
    url.set_scheme("https").ok()?;
    url.set_port(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

impl AudioInput {
    pub(crate) fn cover(&self, raw: &str) -> Option<String> {
        match self {
            Self::Online(track) => normalize_cover_url(raw, track.source()),
            Self::Qishui(_) => crate::artwork::qishui_cover_url(raw),
            _ => None,
        }
    }
}

impl Track {
    pub fn online_source(&self) -> Option<OnlineSource> {
        match &self.input {
            AudioInput::Online(track) => Some(track.source()),
            _ => None,
        }
    }

    pub fn source_label(&self) -> &'static str {
        match &self.input {
            AudioInput::Qishui(_) => "汽水音乐",
            AudioInput::Online(track) => track.source().label(),
            AudioInput::Bundled(_) => "合成试听",
            AudioInput::File(_) => "本地文件",
        }
    }

    pub fn same_song(&self, other: &Self) -> bool {
        self.song_key() == other.song_key()
    }

    fn song_key(&self) -> SongKey<'_> {
        match &self.input {
            AudioInput::Bundled(id) => SongKey::Bundled(*id),
            AudioInput::Qishui(id) => SongKey::Qishui(id.as_str()),
            AudioInput::File(path) => SongKey::File(path),
            AudioInput::Online(track) => {
                let (source, id) = track.song_key();
                SongKey::Online(source, id)
            }
        }
    }
}

pub fn demo_tracks() -> Vec<Track> {
    [
        ("晨光", DemoTrackId::Morning, 0x61705a),
        ("潮汐", DemoTrackId::Tide, 0x536f80),
        ("夜航", DemoTrackId::Night, 0x7b637f),
    ]
    .into_iter()
    .map(|(title, id, color)| Track {
        title: title.into(),
        artist: "Simple Music · 合成试听".into(),
        artists: Default::default(),
        cover_url: None,
        input: AudioInput::Bundled(id),
        duration: Some(Duration::from_secs(16)),
        color,
        liked: false,
    })
    .collect()
}

pub fn import_files(tracks: &mut Vec<Track>, paths: Vec<PathBuf>) -> (usize, usize) {
    let mut added = 0;
    let mut skipped = 0;
    for path in paths {
        let extension = path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !["mp3", "flac", "wav", "m4a", "aac", "ogg"].contains(&extension.as_str()) {
            skipped += 1;
            continue;
        }
        let Ok(path) = path.canonicalize() else {
            skipped += 1;
            continue;
        };
        if !path.is_file()
            || tracks.iter().any(
                |track| matches!(&track.input, AudioInput::File(existing) if existing == &path),
            )
        {
            skipped += 1;
            continue;
        }
        tracks.push(local_track(path, &extension));
        added += 1;
    }
    (added, skipped)
}

fn local_track(path: PathBuf, extension: &str) -> Track {
    let duration = fs::File::open(&path)
        .ok()
        .and_then(|file| rodio::Decoder::try_from(file).ok())
        .and_then(|source| source.total_duration())
        .filter(|duration| !duration.is_zero());
    Track {
        title: path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        artist: format!("本地文件 · {}", extension.to_uppercase()),
        artists: Default::default(),
        cover_url: None,
        input: AudioInput::File(path),
        duration,
        color: 0x73664f,
        liked: false,
    }
}

pub struct FolderImport {
    pub tracks: Vec<Track>,
    pub skipped: usize,
    pub visited: usize,
    pub cancelled: bool,
    pub limited: bool,
}

pub fn import_folders(roots: Vec<PathBuf>, cancelled: &AtomicBool) -> FolderImport {
    const MAX_ENTRIES: usize = 100_000;
    const MAX_AUDIO: usize = 10_000;
    let mut result = FolderImport {
        tracks: Vec::new(),
        skipped: 0,
        visited: 0,
        cancelled: false,
        limited: false,
    };
    let mut directories = HashSet::new();
    let mut files = HashSet::new();
    let mut pending = Vec::new();
    for root in roots {
        if cancelled.load(Ordering::Relaxed) {
            result.cancelled = true;
            return result;
        }
        match root.canonicalize() {
            Ok(root) if root.is_dir() => pending.push(root),
            _ => result.skipped += 1,
        }
    }
    pending.sort();
    pending.reverse();
    while let Some(directory) = pending.pop() {
        if cancelled.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }
        if !directories.insert(directory.clone()) {
            result.skipped += 1;
            continue;
        }
        if result.visited >= MAX_ENTRIES {
            result.limited = true;
            break;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        let mut paths = Vec::new();
        for entry in entries {
            if cancelled.load(Ordering::Relaxed) {
                result.cancelled = true;
                return result;
            }
            if result.visited >= MAX_ENTRIES {
                result.limited = true;
                break;
            }
            result.visited += 1;
            match entry {
                Ok(entry) => paths.push(entry.path()),
                Err(_) => result.skipped += 1,
            }
        }
        paths.sort();
        let mut children = Vec::new();
        for path in paths {
            if cancelled.load(Ordering::Relaxed) {
                result.cancelled = true;
                return result;
            }
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => {
                    result.skipped += 1;
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                result.skipped += 1;
            } else if metadata.is_dir() {
                children.push(path);
            } else if metadata.is_file() {
                let extension = extension(&path);
                if !["mp3", "flac", "wav", "m4a", "aac", "ogg"].contains(&extension.as_str()) {
                    result.skipped += 1;
                    continue;
                }
                let path = match path.canonicalize() {
                    Ok(path) => path,
                    Err(_) => {
                        result.skipped += 1;
                        continue;
                    }
                };
                if !files.insert(path.clone()) || fs::File::open(&path).is_err() {
                    result.skipped += 1;
                    continue;
                }
                if result.tracks.len() >= MAX_AUDIO {
                    result.limited = true;
                    return result;
                }
                result.tracks.push(local_track(path, &extension));
            } else {
                result.skipped += 1;
            }
        }
        pending.extend(children.into_iter().rev());
    }
    result
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase()
}

pub fn format_time(time: Duration) -> String {
    let total = time.as_secs();
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::{
        AudioInput, OnlineSource, OnlineTrack, demo_tracks, format_time, import_files,
        import_folders, normalize_cover_url, sync_liked,
    };
    use std::{fs, path::PathBuf, sync::atomic::AtomicBool, time::Duration};

    #[test]
    fn demo_tracks_have_no_cover() {
        let tracks = demo_tracks();
        assert!(tracks.iter().all(|track| track.cover_url.is_none()));
    }

    #[test]
    fn batch_likes_respect_platform_identity_and_keep_duplicate_rows() {
        use crate::domain::{NeteaseSongId, QqMediaMid, QqSongId, QqSongMid};

        let mut liked = demo_tracks().remove(0);
        liked.input = AudioInput::Online(OnlineTrack::Qq {
            song_mid: QqSongMid::parse("123").unwrap(),
            song_id: None,
            media_mid: None,
        });
        liked.liked = true;
        let mut matching = liked.clone();
        matching.input = AudioInput::Online(OnlineTrack::Qq {
            song_mid: QqSongMid::parse("123").unwrap(),
            song_id: QqSongId::parse("456"),
            media_mid: QqMediaMid::parse("newMedia"),
        });
        matching.liked = false;
        let mut other_source = liked.clone();
        other_source.input = AudioInput::Online(OnlineTrack::Netease {
            song_id: NeteaseSongId::parse("123").unwrap(),
        });
        let mut candidates = [matching.clone(), other_source, matching];

        sync_liked(&[liked], &mut candidates);

        assert_eq!(candidates.map(|track| track.liked), [true, false, true]);
    }

    #[test]
    fn cover_urls_are_https_source_bound_and_do_not_retain_query_credentials() {
        for raw in [
            "http://p3.music.126.net/album.jpg?param=300y300&token=private#fragment",
            "//p3.music.126.net/album.jpg?token=private",
            "https://p3.music.126.net/album.jpg",
        ] {
            assert_eq!(
                normalize_cover_url(raw, OnlineSource::Netease).as_deref(),
                Some("https://p3.music.126.net/album.jpg")
            );
        }
        for raw in [
            "https://127.0.0.1/album.jpg",
            "https://localhost/album.jpg",
            "https://music.126.net.evil.test/album.jpg",
            "https://user:secret@p3.music.126.net/album.jpg",
            "https://p3.music.126.net:444/album.jpg",
            "file:///tmp/album.jpg",
            "https://y.gtimg.cn/music/photo_new/album.jpg",
            "https://p3.music.126.net/",
        ] {
            assert!(
                normalize_cover_url(raw, OnlineSource::Netease).is_none(),
                "{raw}"
            );
        }
        assert!(
            normalize_cover_url(
                &format!("https://p3.music.126.net/{}", "x".repeat(2048)),
                OnlineSource::Netease
            )
            .is_none()
        );
        assert!(
            normalize_cover_url("https://p3.music.126.net/album.jpg", OnlineSource::Qq).is_none()
        );
        assert!(
            normalize_cover_url("https://y.gtimg.cn.evil.test/album.jpg", OnlineSource::Qq)
                .is_none()
        );
        assert_eq!(
            normalize_cover_url(
                "http://qpic.y.qq.com/music_cover/abc/300?n=1",
                OnlineSource::Qq
            )
            .as_deref(),
            Some("https://qpic.y.qq.com/music_cover/abc/300")
        );
    }

    #[test]
    fn import_preserves_original_and_deduplicates_paths() {
        let mut tracks = demo_tracks();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/morning.wav");
        let before = std::fs::metadata(&path).unwrap().len();
        assert_eq!(
            import_files(
                &mut tracks,
                vec![path.clone(), path.clone(), PathBuf::from("missing.mp3")]
            ),
            (1, 2)
        );
        assert_eq!(tracks.len(), 4);
        assert_eq!(std::fs::metadata(path).unwrap().len(), before);
    }

    #[test]
    fn local_import_reads_available_duration_but_keeps_broken_files_visible() {
        let mut tracks = Vec::new();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/morning.wav");
        assert_eq!(import_files(&mut tracks, vec![path]), (1, 0));
        assert_eq!(tracks[0].duration, Some(Duration::from_secs(16)));
        assert!(tracks[0].cover_url.is_none());
        let folder = tempfile::tempdir().unwrap();
        let broken = folder.path().join("broken.wav");
        fs::write(&broken, b"not audio").unwrap();
        assert_eq!(import_files(&mut tracks, vec![broken.clone()]), (1, 0));
        assert!(tracks[1].duration.is_none());
        assert_eq!(fs::read(broken).unwrap(), b"not audio");
    }

    #[test]
    fn elapsed_time_formats_whole_seconds() {
        assert_eq!(format_time(Duration::from_millis(125900)), "2:05");
        assert_eq!(format_time(Duration::ZERO), "0:00");
    }
    #[test]
    fn folder_import_is_recursive_deterministic_and_deduplicates_roots() {
        let folder = tempfile::tempdir().unwrap();
        let nested = folder.path().join("album");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(folder.path().join("b.MP3"), b"original").unwrap();
        std::fs::write(folder.path().join("a.wav"), b"original").unwrap();
        std::fs::write(nested.join("c.flac"), b"original").unwrap();
        std::fs::write(folder.path().join("cover.jpg"), b"cover").unwrap();
        let result = import_folders(
            vec![folder.path().into(), nested, folder.path().into()],
            &AtomicBool::new(false),
        );
        assert_eq!(
            result
                .tracks
                .iter()
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert_eq!(result.skipped, 3);
        assert_eq!(result.visited, 5);
        assert!(!result.limited && !result.cancelled);
        assert_eq!(
            std::fs::read(folder.path().join("a.wav")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn folder_import_cancellation_and_missing_roots_preserve_existing_files() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("song.mp3"), b"original").unwrap();
        let result = import_folders(vec![folder.path().into()], &AtomicBool::new(true));
        assert!(result.cancelled);
        assert_eq!(result.visited, 0);
        assert!(result.tracks.is_empty());
        let result = import_folders(vec![folder.path().join("missing")], &AtomicBool::new(false));
        assert_eq!(result.skipped, 1);
        assert!(result.tracks.is_empty());
        assert_eq!(
            std::fs::read(folder.path().join("song.mp3")).unwrap(),
            b"original"
        );
    }

    #[cfg(unix)]
    #[test]
    fn folder_import_does_not_follow_nested_file_or_directory_symlinks() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("song.wav"), b"original").unwrap();
        std::fs::write(outside.path().join("other.mp3"), b"outside").unwrap();
        symlink(folder.path(), folder.path().join("loop")).unwrap();
        symlink(outside.path(), folder.path().join("outside")).unwrap();
        symlink(
            outside.path().join("other.mp3"),
            folder.path().join("alias.mp3"),
        )
        .unwrap();
        let result = import_folders(vec![folder.path().into()], &AtomicBool::new(false));
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.tracks[0].title, "song");
        assert_eq!(result.skipped, 3);
        assert_eq!(result.visited, 4);
        assert!(!result.limited && !result.cancelled);
    }
    #[test]
    fn folder_import_stops_before_exceeding_the_audio_limit() {
        let folder = tempfile::tempdir().unwrap();
        for index in 0..10_001 {
            std::fs::write(folder.path().join(format!("{index:05}.wav")), b"original").unwrap();
        }
        let result = import_folders(vec![folder.path().into()], &AtomicBool::new(false));
        assert!(result.limited);
        assert!(!result.cancelled);
        assert_eq!(result.tracks.len(), 10_000);
        assert_eq!(result.tracks.first().unwrap().title, "00000");
        assert_eq!(result.tracks.last().unwrap().title, "09999");
        assert_eq!(
            std::fs::read(folder.path().join("10000.wav")).unwrap(),
            b"original"
        );
    }
}
