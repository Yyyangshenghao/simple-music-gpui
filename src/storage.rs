//! 独立的 v1 会话存档。只保存曲目身份/元数据，不保存账号或临时媒体地址。
use crate::{
    domain::{NeteaseSongId, OnlineTrack, QqMediaMid, QqSongId, QqSongMid},
    library::{ArtistCredit, AudioInput, DemoTrackId, Track, demo_tracks},
    playback::PlaybackMode,
    ui::{InterfaceStyle, LyricsSize},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const FORMAT: &str = "simple-music-gpui-state";
const VERSION: u64 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_TRACKS: usize = 20_000;

#[derive(Clone)]
pub struct Archive {
    pub scene_order: crate::qishui_modes::SceneOrder,
    pub interface_style: InterfaceStyle,
    /// 歌词字号；旧存档缺少该字段时为标准档。
    pub lyrics_size: LyricsSize,
    pub library: Arc<Vec<Track>>,
    pub queue: Arc<Vec<Track>>,
    pub current: Option<usize>,
    pub position: Duration,
    pub volume: f32,
    pub resume_volume: f32,
    pub mode: PlaybackMode,
    pub shuffle_order: Arc<Vec<usize>>,
    /// 最近播放，最新在前；旧存档缺少该字段时为空。
    pub recent: Arc<Vec<Track>>,
    /// 最近搜索的关键词，最新在前；旧存档缺少该字段时为空。
    pub searches: Arc<Vec<String>>,
}

impl Default for Archive {
    fn default() -> Self {
        Self {
            scene_order: Default::default(),
            interface_style: InterfaceStyle::default(),
            lyrics_size: LyricsSize::default(),
            library: Arc::new(demo_tracks()),
            queue: Arc::new(Vec::new()),
            current: None,
            position: Duration::ZERO,
            volume: 0.35,
            resume_volume: 0.35,
            mode: PlaybackMode::default(),
            shuffle_order: Arc::new(Vec::new()),
            recent: Arc::new(Vec::new()),
            searches: Arc::new(Vec::new()),
        }
    }
}

fn scene_ids(value: &Value) -> Arc<Vec<u16>> {
    let mut seen = std::collections::HashSet::new();
    Arc::new(
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .filter(|id| (1..=9999).contains(id) && seen.insert(*id))
            .map(|id| id as u16)
            .collect(),
    )
}

pub struct Startup {
    pub store: Option<DiskStore>,
    pub archive: Archive,
    pub notice: Option<String>,
    // 从备份恢复时主存档与内存不一致，即使没有新改动，退出时也需写回。
    pub recovered: bool,
}

#[derive(Clone)]
pub struct DiskStore(Arc<Mutex<StoreState>>, bool);

struct StoreState {
    root: PathBuf,
    _lock: File,
    writable: bool,
    skip_backup: bool,
    revision: u64,
}

impl Startup {
    // 在创建 GPUI/窗口前读取有上限的小型存档；不打开任何用户音频或访问平台。
    pub fn load_default() -> Self {
        match data_dir() {
            Ok(root) => Self::load(root),
            Err(error) => Self {
                store: None,
                archive: Archive::default(),
                notice: Some(error),
                recovered: false,
            },
        }
    }

    pub fn load(root: PathBuf) -> Self {
        let mut archive = Archive::default();
        let opened = (|| -> Result<StoreState, String> {
            let mut directory = fs::DirBuilder::new();
            directory.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                directory.mode(0o700);
            }
            directory
                .create(&root)
                .map_err(|_| "无法创建独立数据目录，本次改动不会保存")?;
            regular_or_missing(&root.join("state.lock"))?;
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join("state.lock"))
                .map_err(|_| "无法打开数据目录锁，本次改动不会保存")?;
            lock.try_lock()
                .map_err(|_| "数据目录正在使用或无法锁定，本次改动不会保存")?;
            Ok(StoreState {
                root,
                _lock: lock,
                writable: true,
                skip_backup: false,
                revision: 0,
            })
        })();
        let mut state = match opened {
            Ok(state) => state,
            Err(error) => {
                return Self {
                    store: None,
                    archive,
                    notice: Some(error),
                    recovered: false,
                };
            }
        };
        let primary = read_bytes(&state.root.join("state.json"));
        let mut notice = None;
        let mut recovered = false;
        match primary
            .as_ref()
            .map(|bytes| bytes.as_deref().map(decode).transpose())
        {
            Ok(Ok(Some(saved))) => archive = saved,
            Ok(Ok(None)) => match read_bytes(&state.root.join("state.backup.json")) {
                Ok(Some(bytes)) => match decode(&bytes) {
                    Ok(saved) => {
                        archive = saved;
                        recovered = true;
                        notice = Some("主存档缺失，已从备份恢复为暂停".into());
                    }
                    Err(_) => {
                        state.writable = false;
                        notice = Some("备份不可读取，已保留原文件；本次改动不会保存".into());
                    }
                },
                Ok(None) => {}
                Err(_) => {
                    state.writable = false;
                    notice = Some("备份无法读取，已停止写入以保护原文件".into());
                }
            },
            Ok(Err(DecodeError::Version)) => {
                state.writable = false;
                notice = Some("存档格式或版本不受支持，已保留原文件；本次改动不会保存".into());
            }
            _ => {
                let backup = read_bytes(&state.root.join("state.backup.json"))
                    .ok()
                    .flatten()
                    .and_then(|bytes| decode(&bytes).ok());
                if let Some(saved) = backup {
                    archive = saved;
                    recovered = true;
                    // 仅保留一个损坏副本；已有不同副本时停止写入，不无限积累或覆盖旧证据。
                    let preserved = primary
                        .as_ref()
                        .ok()
                        .and_then(|bytes| bytes.as_ref())
                        .is_some_and(|bytes| preserve_damaged(&state.root, bytes).is_ok());
                    state.writable = preserved;
                    state.skip_backup = true;
                    notice = Some(
                        if preserved {
                            "主存档损坏，已保留损坏副本并从备份恢复为暂停"
                        } else {
                            "已从备份恢复为暂停；无法保留损坏副本，本次改动不会保存"
                        }
                        .into(),
                    );
                } else {
                    state.writable = false;
                    notice =
                        Some("存档无法读取且没有有效备份，已保留原文件；本次改动不会保存".into());
                }
            }
        }
        let writable = state.writable;
        Self {
            store: Some(DiskStore(Arc::new(Mutex::new(state)), writable)),
            archive,
            notice,
            recovered,
        }
    }
}

impl DiskStore {
    pub fn writable(&self) -> bool {
        self.1
    }

    pub fn save(&self, revision: u64, archive: &Archive) -> Result<(), String> {
        let bytes = encode(archive)?;
        let mut state = self.0.lock().map_err(|_| "存档状态不可用")?;
        if !state.writable {
            return Err("存档处于只读保护，本次改动不会保存".into());
        }
        if revision <= state.revision {
            return Ok(());
        }
        // 即使较新的保存失败，较旧的后台任务也不能回头覆盖它。
        state.revision = revision;
        if !state.skip_backup
            && let Some(previous) = read_bytes(&state.root.join("state.json"))?
        {
            decode(&previous).map_err(|_| "磁盘存档在运行中发生变化，已停止覆盖")?;
            atomic_write(&state.root, "state.backup.json", &previous)?;
        }
        atomic_write(&state.root, "state.json", &bytes)?;
        state.skip_backup = false;
        Ok(())
    }
}

pub(crate) fn data_dir() -> Result<PathBuf, String> {
    if let Some(root) = std::env::var_os("SIMPLE_MUSIC_GPUI_DATA_DIR") {
        let root = PathBuf::from(root);
        return root
            .is_absolute()
            .then_some(root)
            .ok_or("自定义数据目录必须是绝对路径".into());
    }
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    root.filter(|root| root.is_absolute())
        .map(|root| root.join("simple-music-gpui"))
        .ok_or("无法确定独立数据目录，本次改动不会保存".into())
}

fn regular_or_missing(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("存档路径不是普通文件，已停止读写".into()),
    }
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    regular_or_missing(path)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("无法读取存档文件".into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "存档读取中断")?;
    if bytes.len() > MAX_BYTES {
        return Err("存档超过 16 MiB 上限，已停止读取".into());
    }
    Ok(Some(bytes))
}

fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    regular_or_missing(&root.join(name))?;
    let mut temp = tempfile::NamedTempFile::new_in(root).map_err(|_| "无法创建存档临时文件")?;
    temp.write_all(bytes)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|_| "存档写入失败，原存档未替换")?;
    temp.persist(root.join(name))
        .map_err(|_| "无法原子替换存档，原存档未替换")?;
    #[cfg(unix)]
    File::open(root)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| "存档已替换，但目录同步失败")?;
    Ok(())
}

fn preserve_damaged(root: &Path, bytes: &[u8]) -> Result<(), String> {
    let path = root.join("state.damaged.json");
    if let Some(previous) = read_bytes(&path)? {
        return (previous == bytes)
            .then_some(())
            .ok_or("已有不同的损坏副本".into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(root).map_err(|_| "无法保留损坏副本")?;
    temp.write_all(bytes)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|_| "无法保留损坏副本")?;
    temp.persist_noclobber(path)
        .map_err(|_| "无法保留损坏副本")?;
    Ok(())
}

#[derive(Debug, PartialEq)]
enum DecodeError {
    Version,
    Invalid,
}

fn decode(bytes: &[u8]) -> Result<Archive, DecodeError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| DecodeError::Invalid)?;
    if value["format"].as_str() != Some(FORMAT) || value["version"].as_u64() != Some(VERSION) {
        return Err(DecodeError::Version);
    }
    let parse = || -> Option<Archive> {
        let tracks = |value: &Value| -> Option<Arc<Vec<Track>>> {
            let list = value.as_array()?;
            if list.len() > MAX_TRACKS {
                return None;
            }
            list.iter()
                .map(decode_track)
                .collect::<Option<Vec<_>>>()
                .map(Arc::new)
        };
        let library = tracks(&value["library"])?;
        // 最近播放只是附属记录：缺失或损坏时丢弃历史，不影响曲库与会话恢复。
        let mut recent = value.get("recent").and_then(tracks).unwrap_or_default();
        Arc::make_mut(&mut recent).truncate(crate::library_state::MAX_RECENT);
        // 最近搜索同样只是附属记录：整体损坏时清空，不拒绝整份存档。
        let searches = value
            .get("searches")
            .and_then(decode_searches)
            .unwrap_or_default();
        let playback = &value["playback"];
        let queue = tracks(&playback["queue"])?;
        let current = if playback["current"].is_null() {
            None
        } else {
            let index = usize::try_from(playback["current"].as_u64()?).ok()?;
            if index >= queue.len() {
                return None;
            }
            Some(index)
        };
        let volume = playback["volume"].as_f64()?;
        if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
            return None;
        }
        let resume_volume = match playback.get("resume_volume") {
            Some(value) => value.as_f64()?,
            None if volume > 0.0 => volume,
            None => 0.35,
        };
        if !resume_volume.is_finite()
            || resume_volume <= 0.0
            || resume_volume > 1.0
            || resume_volume as f32 == 0.0
        {
            return None;
        }
        let mode = match playback.get("mode") {
            None => PlaybackMode::default(),
            Some(value) => PlaybackMode::from_key(value.as_str()?)?,
        };
        let shuffle_order = match playback.get("shuffle_order") {
            None => (0..queue.len()).collect::<Vec<_>>(),
            Some(value) => {
                let list = value.as_array()?;
                if list.len() != queue.len() {
                    return None;
                }
                let mut seen = vec![false; queue.len()];
                let mut order = Vec::with_capacity(list.len());
                for value in list {
                    let index = usize::try_from(value.as_u64()?).ok()?;
                    if index >= seen.len() || seen[index] {
                        return None;
                    }
                    seen[index] = true;
                    order.push(index);
                }
                order
            }
        };
        let position = Duration::from_millis(playback["position_ms"].as_u64()?);
        Some(Archive {
            scene_order: crate::qishui_modes::SceneOrder {
                order: scene_ids(&value["scene_order"]),
                pinned: scene_ids(&value["scene_pins"]),
            },
            interface_style: value["interface_style"]
                .as_str()
                .and_then(InterfaceStyle::from_key)
                .unwrap_or_default(),
            lyrics_size: value["lyrics_size"]
                .as_str()
                .and_then(LyricsSize::from_key)
                .unwrap_or_default(),
            library,
            queue,
            current,
            position: if current.is_some() {
                position
            } else {
                Duration::ZERO
            },
            volume: volume as f32,
            resume_volume: resume_volume as f32,
            mode,
            shuffle_order: Arc::new(shuffle_order),
            recent,
            searches,
        })
    };
    parse().ok_or(DecodeError::Invalid)
}

fn decode_searches(value: &Value) -> Option<Arc<Vec<String>>> {
    let list = value.as_array()?;
    let mut searches = list
        .iter()
        .map(|value| {
            let word = text(value, crate::library_state::MAX_SEARCH_BYTES)?;
            (!word.trim().is_empty()).then(|| word.to_string())
        })
        .collect::<Option<Vec<_>>>()?;
    searches.truncate(crate::library_state::MAX_SEARCHES);
    Some(Arc::new(searches))
}

fn text(value: &Value, max: usize) -> Option<&str> {
    let value = value.as_str()?;
    (value.len() <= max).then_some(value)
}

fn decode_track(value: &Value) -> Option<Track> {
    // 与平台入口一致只拒绝空标题；纯空白标题也能进入曲库，拒绝会让整份存档再也无法保存。
    let title = text(&value["title"], 4096)?.to_string();
    if title.is_empty() {
        return None;
    }
    let artist = text(&value["artist"], 4096)?.to_string();
    let source = &value["input"];
    let input = match source["kind"].as_str()? {
        "demo" => AudioInput::Bundled(match source["id"].as_str()? {
            "morning" => DemoTrackId::Morning,
            "tide" => DemoTrackId::Tide,
            "night" => DemoTrackId::Night,
            _ => return None,
        }),
        "file" => {
            let path = PathBuf::from(text(&source["path"], 32768)?);
            if !path.is_absolute() {
                return None;
            }
            AudioInput::File(path)
        }
        "qishui" => AudioInput::Qishui(crate::domain::QishuiTrackId::parse(
            source["track_id"].as_str()?,
        )?),
        "netease" => AudioInput::Online(OnlineTrack::Netease {
            song_id: NeteaseSongId::parse(source["song_id"].as_str()?)?,
        }),
        "qq" => AudioInput::Online(OnlineTrack::Qq {
            song_mid: QqSongMid::parse(source["song_mid"].as_str()?)?,
            song_id: if source["song_id"].is_null() {
                None
            } else {
                Some(QqSongId::parse(source["song_id"].as_str()?)?)
            },
            media_mid: if source["media_mid"].is_null() {
                None
            } else {
                Some(QqMediaMid::parse(source["media_mid"].as_str()?)?)
            },
        }),
        _ => return None,
    };
    let duration = if value["duration_ms"].is_null() {
        None
    } else {
        let millis = value["duration_ms"].as_u64()?;
        if millis == 0 {
            return None;
        }
        Some(Duration::from_millis(millis))
    };
    let color = u32::try_from(value["color"].as_u64()?).ok()?;
    if color > 0xffffff {
        return None;
    }
    let artists = match (&input, value["artists"].as_array()) {
        (AudioInput::Online(track), Some(items)) => items
            .iter()
            .filter_map(|item| {
                let name = text(&item["name"], 4096)?;
                (!name.trim().is_empty()).then(|| ArtistCredit {
                    name: name.into(),
                    id: item["id"]
                        .as_str()
                        .and_then(|id| track.source().artist_id(id)),
                })
            })
            .collect(),
        _ => Default::default(),
    };
    Some(Track {
        title,
        artist,
        artists,
        cover_url: value["cover_url"].as_str().and_then(|raw| input.cover(raw)),
        input,
        duration,
        color,
        liked: value["liked"].as_bool()?,
    })
}

fn encode(archive: &Archive) -> Result<Vec<u8>, String> {
    if archive.library.len() > MAX_TRACKS || archive.queue.len() > MAX_TRACKS {
        return Err("曲库或队列超过 20000 项，原存档保持不变".into());
    }
    let track = |track: &Track| -> Result<Value, String> {
        let input = match &track.input {
            AudioInput::Bundled(id) => json!({"kind": "demo", "id": match id {
                DemoTrackId::Morning => "morning", DemoTrackId::Tide => "tide", DemoTrackId::Night => "night" }}),
            AudioInput::File(path) => {
                json!({"kind": "file", "path": path.to_str().ok_or("非 UTF-8 路径暂不能保存")?})
            }
            AudioInput::Qishui(id) => json!({"kind": "qishui", "track_id": id.as_str()}),
            AudioInput::Online(OnlineTrack::Netease { song_id }) => {
                json!({"kind": "netease", "song_id": song_id.as_str()})
            }
            AudioInput::Online(OnlineTrack::Qq {
                song_mid,
                song_id,
                media_mid,
            }) => json!({"kind": "qq", "song_mid": song_mid.as_str(),
                "song_id": song_id.as_ref().map(QqSongId::as_str), "media_mid": media_mid.as_ref().map(QqMediaMid::as_str)}),
        };
        let mut value = json!({"title": track.title, "artist": track.artist, "input": input,
            "cover_url": track.cover_url.as_deref().and_then(|raw| track.input.cover(raw)),
            // 不足 1 毫秒的时长按未知保存，避免写出解码会拒绝的 0。
            "duration_ms": track.duration.map(|value| u64::try_from(value.as_millis())).transpose().map_err(|_| "曲目时长超出存档范围")?.filter(|millis| *millis > 0),
            "color": track.color, "liked": track.liked});
        if track.artists.iter().any(|artist| artist.id.is_some()) {
            value["artists"] = Value::Array(
                track
                    .artists
                    .iter()
                    .map(|artist| json!({"name": artist.name, "id": artist.id}))
                    .collect(),
            );
        }
        if decode_track(&value).is_none() {
            return Err("曲目元数据无法保存，原存档保持不变".into());
        }
        Ok(value)
    };
    let value = json!({"format": FORMAT, "version": VERSION,
        "scene_order": &*archive.scene_order.order,
        "scene_pins": &*archive.scene_order.pinned,
        "interface_style": archive.interface_style.key(),
        "lyrics_size": archive.lyrics_size.key(),
        "library": archive.library.iter().map(track).collect::<Result<Vec<_>, _>>()?,
        // 最近播放只是附属记录：存不下的条目直接跳过，不让它拖住整份存档。
        "recent": archive.recent.iter().filter_map(|item| track(item).ok()).collect::<Vec<_>>(),
        "searches": archive.searches.iter().filter(|word| !word.trim().is_empty() && word.len() <= crate::library_state::MAX_SEARCH_BYTES).take(crate::library_state::MAX_SEARCHES).collect::<Vec<_>>(),
        "playback": {"queue": archive.queue.iter().map(track).collect::<Result<Vec<_>, _>>()?,
            "current": archive.current, "position_ms": u64::try_from(archive.position.as_millis()).map_err(|_| "播放位置超出存档范围")?,
            "volume": archive.volume, "resume_volume": archive.resume_volume, "mode": archive.mode.key(), "shuffle_order": if archive.shuffle_order.is_empty() && archive.mode != PlaybackMode::Shuffle { (0..archive.queue.len()).collect::<Vec<_>>() } else { archive.shuffle_order.as_ref().clone() } }});
    let bytes = serde_json::to_vec(&value).map_err(|_| "无法编码存档")?;
    if bytes.len() > MAX_BYTES {
        return Err("存档超过 16 MiB 上限，原存档保持不变".into());
    }
    decode(&bytes).map_err(|_| "会话状态无法保存，原存档保持不变")?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Archive {
        let mut library = demo_tracks();
        library[0].liked = true;
        library.push(Track {
            title: "中文缺失文件".into(),
            artist: "本地音乐".into(),
            artists: Default::default(),
            cover_url: None,
            input: AudioInput::File(std::env::temp_dir().join("simple-music-missing/中文.wav")),
            duration: None,
            color: 0x123456,
            liked: true,
        });
        library.push(Track {
            title: "网易曲目".into(),
            artist: "歌手".into(),
            artists: Default::default(),
            cover_url: None,
            input: AudioInput::Online(OnlineTrack::Netease {
                song_id: NeteaseSongId::parse("9007199254740993").unwrap(),
            }),
            duration: Some(Duration::from_millis(123456)),
            color: 0x123456,
            liked: true,
        });
        library.push(Track {
            title: "QQ 曲目".into(),
            artist: "歌手".into(),
            artists: Default::default(),
            cover_url: None,
            input: AudioInput::Online(OnlineTrack::Qq {
                song_mid: QqSongMid::parse("Song123").unwrap(),
                song_id: Some(QqSongId::parse("1234").unwrap()),
                media_mid: Some(QqMediaMid::parse("Media567").unwrap()),
            }),
            duration: None,
            color: 0x123456,
            liked: false,
        });
        Archive {
            scene_order: Default::default(),
            interface_style: InterfaceStyle::Classic,
            lyrics_size: LyricsSize::Large,
            queue: Arc::new(vec![
                library[4].clone(),
                library[5].clone(),
                library[4].clone(),
                library[3].clone(),
            ]),
            library: Arc::new(library),
            current: Some(2),
            position: Duration::from_millis(9876),
            volume: 0.67,
            resume_volume: 0.67,
            mode: PlaybackMode::RepeatAll,
            shuffle_order: Arc::new(vec![0, 1, 2, 3]),
            recent: Arc::new(Vec::new()),
            searches: Arc::new(vec!["周杰伦".into(), "晴天".into()]),
        }
    }

    #[test]
    fn qishui_queue_restores_its_own_id_and_public_cover_only() {
        let mut archive = fixture();
        let mut track = archive.queue[0].clone();
        track.input =
            AudioInput::Qishui(crate::domain::QishuiTrackId::parse("7676337516358617115").unwrap());
        track.cover_url = Some("https://p3-luna.douyinpic.com/img/cover.jpg?temporary=1".into());
        archive.queue = Arc::new(vec![track.clone(), track.clone()]);
        archive.current = Some(1);
        archive.shuffle_order = Arc::new(vec![0, 1]);
        let bytes = encode(&archive).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("temporary"));
        let restored = decode(&bytes).unwrap();
        assert_eq!(restored.queue.len(), 2);
        assert!(track.same_song(&restored.queue[1]));
        assert_eq!(restored.queue[0].source_label(), "汽水音乐");
        assert_eq!(
            restored.queue[0].cover_url.as_deref(),
            Some("https://p3-luna.douyinpic.com/img/cover.jpg")
        );
    }

    #[test]
    fn interface_style_roundtrips_and_legacy_or_unknown_values_use_classic() {
        let mut archive = fixture();
        for style in InterfaceStyle::ALL {
            archive.interface_style = style;
            let bytes = encode(&archive).unwrap();
            assert_eq!(decode(&bytes).unwrap().interface_style, style);
        }

        let mut value: Value = serde_json::from_slice(&encode(&archive).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("interface_style");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(legacy.interface_style, InterfaceStyle::Classic);
        value["interface_style"] = json!("future_style");
        let unknown = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(unknown.interface_style, InterfaceStyle::Classic);
        assert_eq!(unknown.current, archive.current);
    }

    #[test]
    fn scene_order_roundtrips_and_old_archives_use_catalog_order() {
        let mut archive = fixture();
        archive.scene_order.order = Arc::new(vec![32, 25]);
        archive.scene_order.pinned = Arc::new(vec![25]);
        let bytes = encode(&archive).unwrap();
        assert!(decode(&bytes).unwrap().scene_order == archive.scene_order);
        let mut legacy: Value = serde_json::from_slice(&bytes).unwrap();
        legacy.as_object_mut().unwrap().remove("scene_order");
        legacy.as_object_mut().unwrap().remove("scene_pins");
        assert!(
            decode(&serde_json::to_vec(&legacy).unwrap())
                .unwrap()
                .scene_order
                == Default::default()
        );
    }

    #[test]
    fn lyrics_size_roundtrips_and_legacy_or_unknown_values_use_standard() {
        let archive = fixture();
        let bytes = encode(&archive).unwrap();
        assert_eq!(decode(&bytes).unwrap().lyrics_size, LyricsSize::Large);
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value.as_object_mut().unwrap().remove("lyrics_size");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(legacy.lyrics_size, LyricsSize::Standard);
        value["lyrics_size"] = json!("enormous");
        let unknown = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(unknown.lyrics_size, LyricsSize::Standard);
    }

    #[test]
    fn recent_searches_roundtrip_and_damage_only_clears_history() {
        let mut archive = fixture();
        let decoded = decode(&encode(&archive).unwrap()).unwrap();
        assert_eq!(decoded.searches.as_slice(), ["周杰伦", "晴天"]);
        // 写出时跳过空白与超长关键词，不让它们拖住整份存档。
        archive.searches = Arc::new(vec![
            " ".into(),
            "长".repeat(crate::library_state::MAX_SEARCH_BYTES),
            "稻香".into(),
        ]);
        assert_eq!(
            decode(&encode(&archive).unwrap())
                .unwrap()
                .searches
                .as_slice(),
            ["稻香"]
        );
        let mut value: Value = serde_json::from_slice(&encode(&archive).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("searches");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(legacy.searches.is_empty());
        for damaged in [json!("稻香"), json!([1]), json!([""]), json!(["好", null])] {
            value["searches"] = damaged;
            let decoded = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(decoded.searches.is_empty());
            assert_eq!(decoded.library.len(), archive.library.len());
        }
        value["searches"] = json!(vec!["词"; crate::library_state::MAX_SEARCHES + 5]);
        let decoded = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(decoded.searches.len(), crate::library_state::MAX_SEARCHES);
    }

    #[test]
    fn recent_plays_roundtrip_and_old_archives_have_none() {
        let mut archive = fixture();
        archive.recent = Arc::new(vec![archive.library[5].clone(), archive.library[3].clone()]);
        let decoded = decode(&encode(&archive).unwrap()).unwrap();
        assert_eq!(decoded.recent.len(), 2);
        assert!(decoded.recent[0].same_song(&archive.library[5]));
        let mut value: Value = serde_json::from_slice(&encode(&archive).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("recent");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(legacy.recent.is_empty());
        assert_eq!(legacy.library.len(), archive.library.len());
        value["recent"] = json!([{"title": ""}]);
        let mut oversized = archive.clone();
        let mut long = archive.library[3].clone();
        long.title = "长".repeat(4096);
        oversized.recent = Arc::new(vec![long, archive.library[5].clone()]);
        let saved = decode(&encode(&oversized).unwrap()).unwrap();
        assert_eq!(saved.recent.len(), 1);
        let damaged = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(damaged.recent.is_empty());
        assert_eq!(damaged.library.len(), archive.library.len());
    }

    // 倍速已移除：旧存档里的字段不论取值都忽略，不能让整份存档被判为损坏。
    #[test]
    fn old_archive_speed_field_is_ignored() {
        let archive = fixture();
        let bytes = encode(&archive).unwrap();
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value["playback"].get("speed").is_none());
        for old in [json!(1.5), json!(9.0), json!("fast"), Value::Null] {
            value["playback"]["speed"] = old;
            let decoded = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert_eq!(decoded.current, archive.current);
            assert_eq!(decoded.queue.len(), archive.queue.len());
        }
    }

    #[test]
    fn shuffle_order_roundtrips_and_rejects_invalid_permutations() {
        let mut archive = fixture();
        archive.mode = PlaybackMode::Shuffle;
        archive.shuffle_order = Arc::new(vec![2, 0, 3, 1]);
        let bytes = encode(&archive).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.mode, PlaybackMode::Shuffle);
        assert_eq!(decoded.shuffle_order, archive.shuffle_order);
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["playback"]
            .as_object_mut()
            .unwrap()
            .remove("shuffle_order");
        assert_eq!(
            *decode(&serde_json::to_vec(&value).unwrap())
                .unwrap()
                .shuffle_order,
            vec![0, 1, 2, 3]
        );
        for invalid in [
            json!([0, 0, 2, 3]),
            json!([0, 1, 2, 4]),
            json!([0, 1, 2]),
            json!([0, 1, 2, "3"]),
            json!(null),
        ] {
            value["playback"]["shuffle_order"] = invalid;
            assert!(matches!(
                decode(&serde_json::to_vec(&value).unwrap()),
                Err(DecodeError::Invalid)
            ));
        }
    }

    #[test]
    fn roundtrip_preserves_ids_unknown_time_duplicate_positions_and_missing_files() {
        let archive = fixture();
        let bytes = encode(&archive).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(decoded.library.len(), 6);
        assert_eq!(decoded.queue.len(), 4);
        assert!(decoded.queue[0].same_song(&decoded.queue[2]));
        assert!(decoded.queue[0].same_song(&archive.queue[0]));
        assert!(decoded.queue[1].same_song(&archive.queue[1]));
        assert!(decoded.queue[3].same_song(&archive.queue[3]));
        assert_eq!(decoded.current, Some(2));
        assert_eq!(decoded.position, Duration::from_millis(9876));
        assert_eq!(decoded.volume, 0.67);
        assert_eq!(decoded.resume_volume, 0.67);
        assert_eq!(decoded.mode, PlaybackMode::RepeatAll);
        assert!(decoded.library[0].liked);
        assert_eq!(decoded.library[3].duration, None);
        let text = String::from_utf8(bytes).unwrap();
        for forbidden in [
            "MUSIC_U", "cookie", "token", "https://", "playing", "session",
        ] {
            assert!(!text.contains(forbidden), "不应保存 {forbidden}");
        }
    }

    #[test]
    fn artist_links_roundtrip_and_legacy_tracks_keep_their_display_names() {
        let mut archive = fixture();
        let track = &mut Arc::make_mut(&mut archive.queue)[1];
        track.artists = Arc::new([ArtistCredit {
            name: track.artist.clone(),
            id: Some("SingerMid".into()),
        }]);
        let bytes = encode(&archive).unwrap();
        let restored = decode(&bytes).unwrap();
        assert_eq!(restored.queue[1].artists, archive.queue[1].artists);
        assert!(restored.queue[0].artists.is_empty());
        assert_eq!(restored.queue[0].artist, "歌手");

        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["playback"]["queue"][1]["artists"][0]["id"] = json!("invalid/id");
        let restored = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(restored.queue[1].artist, "歌手");
        assert!(restored.queue[1].artists[0].id.is_none());
    }

    #[test]
    fn optional_cover_metadata_roundtrips_without_credentials_or_changing_v1_compatibility() {
        let mut archive = fixture();
        Arc::make_mut(&mut archive.library)[4].cover_url =
            Some("http://p3.music.126.net/album.jpg?token=private#fragment".into());
        Arc::make_mut(&mut archive.library)[5].cover_url =
            Some("https://y.gtimg.cn/music/photo_new/album.jpg?max_age=2592000".into());
        Arc::make_mut(&mut archive.queue)[0].cover_url = archive.library[4].cover_url.clone();
        let bytes = encode(&archive).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(
            decoded.library[4].cover_url.as_deref(),
            Some("https://p3.music.126.net/album.jpg")
        );
        assert_eq!(
            decoded.library[5].cover_url.as_deref(),
            Some("https://y.gtimg.cn/music/photo_new/album.jpg")
        );
        assert_eq!(decoded.queue[0].cover_url, decoded.library[4].cover_url);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(!text.contains("private") && !text.contains("token") && !text.contains("fragment"));

        let mut legacy: Value = serde_json::from_slice(&bytes).unwrap();
        for track in legacy["library"].as_array_mut().unwrap() {
            track.as_object_mut().unwrap().remove("cover_url");
        }
        for track in legacy["playback"]["queue"].as_array_mut().unwrap() {
            track.as_object_mut().unwrap().remove("cover_url");
        }
        let legacy = decode(&serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(
            legacy
                .library
                .iter()
                .chain(legacy.queue.iter())
                .all(|track| track.cover_url.is_none())
        );
        assert!(legacy.queue[0].same_song(&archive.queue[0]));
        assert_eq!(legacy.current, archive.current);
    }

    #[test]
    fn untrusted_optional_cover_metadata_is_discarded_without_losing_the_session() {
        let mut value: Value = serde_json::from_slice(&encode(&fixture()).unwrap()).unwrap();
        for invalid in [
            json!("https://127.0.0.1/cover.jpg"),
            json!("https://y.gtimg.cn/music/photo_new/album.jpg"),
            json!(format!("https://p3.music.126.net/{}", "x".repeat(2048))),
            json!({"url":"https://p3.music.126.net/album.jpg"}),
        ] {
            value["library"][4]["cover_url"] = invalid;
            let decoded = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(decoded.library[4].cover_url.is_none());
            assert_eq!(decoded.queue.len(), 4);
        }
        value["library"][3]["cover_url"] = json!("https://p3.music.126.net/album.jpg");
        let decoded = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(
            decoded.library[3].cover_url.is_none(),
            "本地文件不接受远程封面"
        );
        let mut archive = fixture();
        Arc::make_mut(&mut archive.library)[4].cover_url =
            Some("https://evil.test/cover.jpg?token=private".into());
        let bytes = encode(&archive).unwrap();
        assert!(decode(&bytes).unwrap().library[4].cover_url.is_none());
        assert!(!String::from_utf8(bytes).unwrap().contains("private"));
    }

    #[test]
    fn mode_is_backward_compatible_but_rejects_unknown_or_invalid_values() {
        let mut value: Value = serde_json::from_slice(&encode(&fixture()).unwrap()).unwrap();
        value["playback"].as_object_mut().unwrap().remove("mode");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(legacy.mode, PlaybackMode::Sequential);
        for mode in [json!("random_future"), Value::Null, json!(1)] {
            value["playback"]["mode"] = mode;
            assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        }
    }

    #[test]
    fn muted_volume_roundtrips_and_legacy_volume_has_a_restore_level() {
        let mut archive = fixture();
        archive.volume = 0.0;
        archive.resume_volume = 0.67;
        let decoded = decode(&encode(&archive).unwrap()).unwrap();
        assert_eq!(decoded.volume, 0.0);
        assert_eq!(decoded.resume_volume, 0.67);

        let mut value: Value = serde_json::from_slice(&encode(&archive).unwrap()).unwrap();
        value["playback"]
            .as_object_mut()
            .unwrap()
            .remove("resume_volume");
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(legacy.resume_volume, 0.35);
        value["playback"]["volume"] = json!(0.6);
        let legacy = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(legacy.resume_volume, 0.6);
        for invalid in [
            json!(0),
            json!(-0.1),
            json!(1.1),
            Value::Null,
            json!("0.5"),
            json!(1e-300),
        ] {
            value["playback"]["resume_volume"] = invalid;
            assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        archive.resume_volume = 0.0;
        assert!(encode(&archive).is_err());
    }

    #[test]
    fn atomic_save_keeps_previous_good_backup_and_ignores_older_jobs() {
        let root = tempfile::tempdir().unwrap();
        let startup = Startup::load(root.path().into());
        let store = startup.store.unwrap();
        let mut archive = fixture();
        store.save(1, &archive).unwrap();
        archive.volume = 0.2;
        store.save(3, &archive).unwrap();
        archive.volume = 0.9;
        store.save(2, &archive).unwrap();
        assert_eq!(
            decode(&fs::read(root.path().join("state.json")).unwrap())
                .unwrap()
                .volume,
            0.2
        );
        assert_eq!(
            decode(&fs::read(root.path().join("state.backup.json")).unwrap())
                .unwrap()
                .volume,
            0.67
        );
        drop(store);
        let restarted = Startup::load(root.path().into());
        assert!(restarted.notice.is_none());
        assert!(!restarted.recovered);
        assert_eq!(restarted.archive.volume, 0.2);
        assert_eq!(restarted.archive.queue.len(), 4);
    }

    #[test]
    fn corrupt_main_recovers_backup_preserves_damage_and_repairs_without_losing_backup() {
        let root = tempfile::tempdir().unwrap();
        let mut archive = fixture();
        let store = Startup::load(root.path().into()).store.unwrap();
        store.save(1, &archive).unwrap();
        archive.volume = 0.2;
        store.save(2, &archive).unwrap();
        drop(store);
        fs::write(root.path().join("state.json"), b"{broken").unwrap();
        let restored = Startup::load(root.path().into());
        assert!(restored.notice.is_some());
        assert!(restored.recovered);
        assert_eq!(restored.archive.volume, 0.67);
        let store = restored.store.unwrap();
        assert!(store.writable());
        store.save(1, &restored.archive).unwrap();
        assert_eq!(
            fs::read(root.path().join("state.damaged.json")).unwrap(),
            b"{broken"
        );
        assert_eq!(
            decode(&fs::read(root.path().join("state.backup.json")).unwrap())
                .unwrap()
                .volume,
            0.67
        );
        assert_eq!(
            decode(&fs::read(root.path().join("state.json")).unwrap())
                .unwrap()
                .queue
                .len(),
            4
        );
    }

    #[test]
    fn unknown_schema_is_read_only_even_with_valid_backup() {
        let root = tempfile::tempdir().unwrap();
        let bytes = br#"{"format":"simple-music-gpui-state","version":99,"future":"keep"}"#;
        fs::write(root.path().join("state.json"), bytes).unwrap();
        fs::write(
            root.path().join("state.backup.json"),
            encode(&fixture()).unwrap(),
        )
        .unwrap();
        let loaded = Startup::load(root.path().into());
        assert!(loaded.notice.is_some());
        let store = loaded.store.unwrap();
        assert!(!store.writable());
        assert!(store.save(1, &Archive::default()).is_err());
        assert_eq!(fs::read(root.path().join("state.json")).unwrap(), bytes);
    }

    #[test]
    fn failed_save_does_not_replace_primary_and_another_instance_cannot_write() {
        let root = tempfile::tempdir().unwrap();
        let store = Startup::load(root.path().into()).store.unwrap();
        store.save(1, &fixture()).unwrap();
        let before = fs::read(root.path().join("state.json")).unwrap();
        let other = Startup::load(root.path().into());
        assert!(other.store.is_none());
        assert!(other.notice.is_some());
        fs::create_dir(root.path().join("state.backup.json")).unwrap();
        assert!(store.save(2, &Archive::default()).is_err());
        assert_eq!(fs::read(root.path().join("state.json")).unwrap(), before);
        let mut invalid = fixture();
        invalid.current = Some(999);
        assert!(store.save(3, &invalid).is_err());
        assert_eq!(fs::read(root.path().join("state.json")).unwrap(), before);
    }

    #[test]
    fn blank_titles_and_sub_millisecond_durations_do_not_block_saving() {
        let mut archive = fixture();
        let mut library = (*archive.library).clone();
        library[0].title = "  ".into();
        library[1].duration = Some(Duration::from_micros(400));
        archive.library = Arc::new(library);
        let decoded = decode(&encode(&archive).unwrap()).unwrap();
        assert_eq!(decoded.library[0].title, "  ");
        assert_eq!(decoded.library[1].duration, None);
    }

    #[test]
    fn malformed_fields_and_oversized_files_are_protected() {
        let mut value: Value = serde_json::from_slice(&encode(&fixture()).unwrap()).unwrap();
        value["playback"]["queue"][1]["input"]["song_mid"] = json!("");
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        let root = tempfile::tempdir().unwrap();
        let file = File::create(root.path().join("state.json")).unwrap();
        file.set_len(MAX_BYTES as u64 + 1).unwrap();
        let loaded = Startup::load(root.path().into());
        assert!(!loaded.store.unwrap().writable());
        assert_eq!(file.metadata().unwrap().len(), MAX_BYTES as u64 + 1);
    }
}
