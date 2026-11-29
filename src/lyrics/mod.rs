//! 歌词模块：逐行与逐字歌词的解析与对时，以及网易云、QQ、酷狗、汽水四个来源的游客取词、
//! 跨平台同录音搜索与评分。歌词只读公开数据，不携带账号 Cookie，也不绑定账号会话。
//!
//! 取词顺序：本曲自身来源（平台 ID 或同名 LRC）→ 没有可用歌词时按同录音评分自动匹配
//! → 用户可在候选列表里手动换一份。手动选择只在本次播放有效，不写入存档。
mod matching;
mod parse;
mod qrc;
mod sources;
mod text;

pub use matching::THRESHOLD as MATCH_THRESHOLD;
#[cfg(test)]
pub use parse::LyricWord;
pub use parse::Lyrics;
pub use sources::{Candidate, LyricSource};

use crate::library::{AudioInput, OnlineTrack, Track};
use matching::{Identity, THRESHOLD};
use std::{path::PathBuf, time::Duration};

/// 自动匹配时每个来源最多试取几份达标候选的歌词。
const AUTO_ATTEMPTS: usize = 2;
/// 每个来源的候选列表最多展示的条数。
const CANDIDATE_LIMIT: usize = 30;
/// 手动搜索累计到这么多条结果就不再降级搜索。
const MANUAL_ENOUGH: usize = 5;

/// 歌词来自哪里。
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub source: LyricSource,
    /// 跨来源时匹配到的「歌名 · 歌手」；本曲自身来源为空。
    pub matched: Option<String>,
    /// 由用户在候选列表中选定。
    pub manual: bool,
    /// 歌词所属曲目，用于在候选列表里标出正在使用的版本；本地 LRC 为空。
    key: Option<sources::Key>,
}

impl Origin {
    /// 这份歌词是否就来自该候选（含本曲自身平台的同一首）。
    pub fn uses(&self, candidate: &Candidate) -> bool {
        self.key.as_ref().is_some_and(|key| candidate.has_key(key))
    }

    #[cfg(test)]
    pub fn sample(source: LyricSource, matched: Option<&str>, manual: bool) -> Self {
        Self {
            source,
            matched: matched.map(str::to_string),
            manual,
            key: None,
        }
    }
}

#[derive(Clone)]
enum Own {
    Qishui(crate::domain::QishuiTrackId),
    Online(OnlineTrack),
    File(PathBuf),
    None,
}

/// 一次取词所需的曲目信息。在 UI 线程构造，交给网络线程执行。
#[derive(Clone)]
pub struct Query {
    own: Own,
    /// 比对身份（歌名, 歌手）。本地文件名「A - B」无法确定先后，两种读法都参与评分。
    identities: Vec<(String, String)>,
    duration: Option<Duration>,
}

impl Query {
    pub fn from_track(track: &Track) -> Self {
        let (own, identities) = match &track.input {
            AudioInput::Qishui(id) => (
                Own::Qishui(id.clone()),
                vec![(track.title.clone(), track.artist.clone())],
            ),
            AudioInput::Online(online) => (
                Own::Online(online.clone()),
                vec![(track.title.clone(), track.artist.clone())],
            ),
            // 本地曲目的“歌手”只是格式说明，身份只能从文件名推断。
            AudioInput::File(path) => (Own::File(path.clone()), file_identities(&track.title)),
            AudioInput::Bundled(_) => (Own::None, Vec::new()),
        };
        Self {
            own,
            identities,
            duration: track.duration,
        }
    }

    fn title(&self) -> &str {
        self.identities.first().map_or("", |(title, _)| title)
    }

    fn own_source(&self) -> Option<LyricSource> {
        match &self.own {
            Own::Online(track) => Some(LyricSource::of_online(track.source())),
            Own::Qishui(_) => Some(LyricSource::Qishui),
            Own::File(_) => Some(LyricSource::Local),
            Own::None => None,
        }
    }

    /// 只有已知时长、歌名与歌手时才允许自动套用别处的歌词。
    fn reliable(&self) -> bool {
        self.duration.is_some()
            && self
                .identities
                .iter()
                .any(|(title, artist)| !title.trim().is_empty() && !artist.trim().is_empty())
    }

    fn score(&self, candidate: &Candidate) -> Option<u8> {
        let target = Identity {
            title: &candidate.title,
            artist: &candidate.artist,
            duration: candidate.duration,
        };
        self.identities
            .iter()
            .filter_map(|(title, artist)| {
                matching::score(
                    &Identity {
                        title,
                        artist,
                        duration: self.duration,
                    },
                    &target,
                )
            })
            .max()
    }

    /// 分级搜索词。酷狗歌词库按「歌手 - 歌名」检索最准，先用这种写法。
    fn queries_for(&self, source: LyricSource) -> Vec<String> {
        let mut queries: Vec<String> = Vec::new();
        if source == LyricSource::Kugou {
            for (title, artist) in &self.identities {
                if !artist.trim().is_empty() && !title.trim().is_empty() {
                    let query = format!("{} - {}", artist.trim(), title.trim());
                    if !queries.contains(&query) {
                        queries.push(query);
                    }
                }
            }
        }
        for query in self.queries() {
            if !queries.contains(&query) {
                queries.push(query);
            }
        }
        queries
    }

    fn queries(&self) -> Vec<String> {
        let mut queries: Vec<String> = Vec::new();
        for (title, artist) in &self.identities {
            for query in matching::search_queries(title, artist) {
                if !queries.contains(&query) {
                    queries.push(query);
                }
            }
        }
        queries
    }
}

/// 文件名推断身份：去掉开头的曲序，「歌手 - 歌名」与「歌名 - 歌手」两种读法都保留。
fn file_identities(stem: &str) -> Vec<(String, String)> {
    let trimmed = stem.trim();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let stem = if (1..=3).contains(&digits)
        && trimmed[digits..].starts_with(['.', ' ', '-', '_'])
        && !trimmed[digits..]
            .trim_start_matches(['.', ' ', '-', '_'])
            .is_empty()
    {
        trimmed[digits..].trim_start_matches(['.', ' ', '-', '_'])
    } else {
        trimmed
    };
    match stem.split_once(" - ") {
        Some((left, right)) if !left.trim().is_empty() && !right.trim().is_empty() => {
            let (left, right) = (left.trim().to_string(), right.trim().to_string());
            vec![(right.clone(), left.clone()), (left, right)]
        }
        _ => vec![(stem.to_string(), String::new())],
    }
}

fn with_origin(mut lyrics: Lyrics, origin: Origin) -> Lyrics {
    if !lyrics.is_empty() {
        lyrics.origin = Some(origin);
    }
    lyrics
}

/// 读取当前曲目的歌词：先取自身来源，没有可用歌词时自动匹配别处的同一录音。
/// `cancelled` 返回 true 时尽快放弃（切歌或关闭歌词后），不再发起后续请求。
pub fn load(query: &Query, cancelled: &dyn Fn() -> bool) -> Result<Lyrics, String> {
    let Some(source) = query.own_source() else {
        return Ok(Lyrics::default());
    };
    let own = match &query.own {
        Own::Qishui(id) => sources::qishui_lyrics(id.as_str(), query.title()),
        Own::Online(track) => sources::own(track, query.title()),
        Own::File(path) => text::load_sidecar(path, query.title()),
        Own::None => Ok(Lyrics::default()),
    }
    .map(|lyrics| {
        with_origin(
            lyrics,
            Origin {
                source,
                matched: None,
                manual: false,
                key: match &query.own {
                    Own::Qishui(id) => Some(sources::Key::Qishui(id.as_str().to_owned())),
                    Own::Online(track) => Some(sources::Key::own(track)),
                    _ => None,
                },
            },
        )
    });
    // 自身来源声明纯音乐时不去别处找：跨平台的“歌词”可能是粉丝上传的错配。
    if matches!(&own, Ok(lyrics) if !lyrics.is_empty() || lyrics.instrumental) {
        return own;
    }
    match auto_match(query, source, cancelled) {
        Some(lyrics) => Ok(lyrics),
        None => own,
    }
}

fn auto_match(query: &Query, skip: LyricSource, cancelled: &dyn Fn() -> bool) -> Option<Lyrics> {
    if !query.reliable() {
        return None;
    }
    for source in LyricSource::SEARCHABLE {
        if source == skip || cancelled() {
            continue;
        }
        let Ok(ranked) = ranked(query, source, true, cancelled) else {
            continue;
        };
        let passing = ranked
            .iter()
            .filter(|candidate| candidate.score.is_some_and(|score| score >= THRESHOLD))
            // 自动套用还要求候选自身有时长，才能核对歌词时间轴。
            .filter(|candidate| candidate.duration.is_some())
            .take(AUTO_ATTEMPTS);
        for candidate in passing {
            if cancelled() {
                return None;
            }
            let Ok(lyrics) = sources::fetch(candidate, query.title()) else {
                continue;
            };
            // 未带时间标签的正文无法核对版本，只供手动选择。
            if lyrics.lines.is_empty() || !lyrics.fits(query.duration) {
                continue;
            }
            return Some(matched(lyrics, candidate, false));
        }
    }
    None
}

fn matched(lyrics: Lyrics, candidate: &Candidate, manual: bool) -> Lyrics {
    let label = if candidate.artist.is_empty() {
        candidate.title.clone()
    } else {
        format!("{} · {}", candidate.title, candidate.artist)
    };
    with_origin(
        lyrics,
        Origin {
            source: candidate.source,
            matched: Some(label),
            manual,
            key: Some(candidate.key().clone()),
        },
    )
}

/// 在一个来源分级搜索并评分。自动匹配出现达标候选即停；手动列表攒够几条即停。
fn ranked(
    query: &Query,
    source: LyricSource,
    auto: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Candidate>, String> {
    let mut found: Vec<Candidate> = Vec::new();
    let mut failure = None;
    for keyword in query.queries_for(source) {
        if cancelled() {
            break;
        }
        match sources::search(source, &keyword, query.duration, !auto, cancelled) {
            Ok(results) => {
                for mut candidate in results {
                    if found.iter().any(|existing| existing.same(&candidate)) {
                        continue;
                    }
                    candidate.score = query.score(&candidate);
                    found.push(candidate);
                }
            }
            // 一级搜索失败就停下：后面的降级词只会遇到同样的网络或接口问题。
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
        let enough = if auto {
            found
                .iter()
                .any(|candidate| candidate.score.is_some_and(|score| score >= THRESHOLD))
        } else {
            found.len() >= MANUAL_ENOUGH
        };
        if enough {
            break;
        }
    }
    if found.is_empty()
        && let Some(error) = failure
    {
        return Err(error);
    }
    // 同分保持搜索结果原有的先后。
    found.sort_by_key(Candidate::sort_key);
    Ok(found)
}

/// 在单个来源搜索候选并按同录音评分排序，供候选列表逐来源展示。
pub fn search_source(
    query: &Query,
    source: LyricSource,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Candidate>, String> {
    if query.queries().is_empty() {
        return Err("缺少歌名，无法搜索歌词".into());
    }
    let mut found = ranked(query, source, false, cancelled)?;
    // 同一来源里歌名、歌手与时长（按秒）都相同的条目在列表里无法区分，只保留评分最高的一条。
    let mut seen = Vec::new();
    found.retain(|candidate| {
        let key = (
            matching::normalize(&candidate.title),
            matching::normalize(&candidate.artist),
            candidate.duration.map(|duration| duration.as_secs()),
        );
        let fresh = !seen.contains(&key);
        if fresh {
            seen.push(key);
        }
        fresh
    });
    found.truncate(CANDIDATE_LIMIT);
    Ok(found)
}

/// 取用户选定候选的歌词。手动选择不再核对时间轴，由用户自行判断。
pub fn fetch(query: &Query, candidate: &Candidate) -> Result<Lyrics, String> {
    let lyrics = sources::fetch(candidate, query.title())?;
    if lyrics.is_empty() {
        return Err(if lyrics.instrumental {
            "该版本标注为纯音乐，没有歌词".into()
        } else {
            "该版本没有歌词".into()
        });
    }
    Ok(matched(lyrics, candidate, true))
}

#[cfg(test)]
mod tests {
    use super::{Query, file_identities};
    use crate::library::{AudioInput, Track};
    use std::{path::PathBuf, time::Duration};

    #[test]
    fn local_file_names_yield_both_readings_without_track_numbers() {
        assert_eq!(
            file_identities("01. 周杰伦 - 晴天"),
            [
                ("晴天".to_string(), "周杰伦".to_string()),
                ("周杰伦".to_string(), "晴天".to_string())
            ]
        );
        assert_eq!(
            file_identities("晴天"),
            [("晴天".to_string(), String::new())]
        );
        // 纯数字歌名不当作曲序。
        assert_eq!(
            file_identities("1989"),
            [("1989".to_string(), String::new())]
        );
    }

    #[test]
    #[ignore = "显式公开歌词检查：以游客身份访问网易云、QQ、酷狗、汽水的固定端点"]
    fn live_lyrics_guest_sources_search_and_fetch() {
        use super::{LyricSource, MATCH_THRESHOLD, fetch, search_source};
        let track = Track {
            title: "周杰伦 - 晴天".into(),
            artist: "本地文件 · MP3".into(),
            artists: Default::default(),
            cover_url: None,
            input: AudioInput::File(PathBuf::from("/nonexistent/周杰伦 - 晴天.mp3")),
            duration: Some(Duration::from_millis(269_000)),
            color: 0,
            liked: false,
        };
        let query = Query::from_track(&track);
        let found: Vec<_> = LyricSource::SEARCHABLE
            .iter()
            .flat_map(|source| search_source(&query, *source, &|| false).unwrap_or_default())
            .collect();
        for source in LyricSource::SEARCHABLE {
            let best = found.iter().find(|candidate| candidate.source == source);
            let Some(best) = best else {
                eprintln!("{}：无候选", source.label());
                continue;
            };
            let lyrics = fetch(&query, best);
            let count = found
                .iter()
                .filter(|candidate| candidate.source == source)
                .count();
            eprintln!(
                "{}：{count} 个候选，首条 {} · {} 评分 {:?}，歌词 {:?} 句",
                source.label(),
                best.title,
                best.artist,
                best.score,
                lyrics.as_ref().map(|lyrics| lyrics.lines.len())
            );
        }
        assert!(
            found
                .iter()
                .any(|candidate| candidate.score >= Some(MATCH_THRESHOLD))
        );
        // 本地无 LRC 时自动匹配到同一录音。
        let lyrics = super::load(&query, &|| false).expect("自动匹配不报错");
        let origin = lyrics.origin.as_ref().expect("应自动匹配到歌词");
        eprintln!(
            "自动匹配：{} {:?}，{} 句",
            origin.source.label(),
            origin.matched,
            lyrics.lines.len()
        );
        assert!(lyrics.lines.len() > 10 && !origin.manual);
    }

    #[test]
    fn local_files_without_artist_never_auto_match() {
        let track = |title: &str, duration| Track {
            title: title.into(),
            artist: "本地文件 · MP3".into(),
            artists: Default::default(),
            cover_url: None,
            input: AudioInput::File(PathBuf::from("/tmp/x.mp3")),
            duration,
            color: 0,
            liked: false,
        };
        assert!(!Query::from_track(&track("晴天", Some(Duration::from_secs(269)))).reliable());
        assert!(!Query::from_track(&track("周杰伦 - 晴天", None)).reliable());
        let query = Query::from_track(&track("周杰伦 - 晴天", Some(Duration::from_secs(269))));
        assert!(query.reliable());
        assert_eq!(query.queries()[0], "晴天 周杰伦");
    }
}
