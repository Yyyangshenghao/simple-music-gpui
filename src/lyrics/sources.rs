//! 四个歌词来源的游客请求：网易云、QQ 音乐、酷狗歌词库与汽水音乐。
//! 只访问固定的公开端点，不带账号 Cookie；搜索只取歌曲元数据，取词时才下载正文。
use super::{
    Lyrics,
    parse::MAX_TEXT,
    text::{decode_qq_plain_text, decode_qq_text},
};
use crate::domain::{QqSongId, duration_from_millis};
use crate::library::{AudioInput, OnlineSource, OnlineTrack};
use crate::providers::qishui::qishui_cover;
use crate::providers::{client, netease, qishui, qq_request, read_json, search_tracks};
use base64::{Engine as _, engine::general_purpose};
use flate2::read::ZlibDecoder;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::{io::Read, time::Duration};

const KUGOU_SEARCH: &str = "https://lyrics.kugou.com/v1/search";
const KUGOU_DOWNLOAD: &str = "https://lyrics.kugou.com/download";
/// 酷狗客户端签名盐值与 KRC 密钥，参考 LDDC（GPL-3.0）记录的公开协议，只移植协议常量。
const KUGOU_SALT: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
const KRC_KEY: [u8; 16] = [
    0x40, 0x47, 0x61, 0x77, 0x5e, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2d, 0xce, 0xd2, 0x6e, 0x69,
];
const KUGOU_UA: &str = "Android14-1070-11070-201-0-Lyric-wifi";
/// 解压后的 KRC 上限，防止异常数据占满内存。
const MAX_KRC: u64 = 1024 * 1024;
/// 每个来源每次搜索最多保留的候选数。
const SEARCH_LIMIT: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LyricSource {
    Netease,
    Qq,
    Kugou,
    Qishui,
    Local,
}

impl LyricSource {
    /// 自动匹配与候选列表的来源顺序：有平台 ID 的曲库在前，按文字匹配的歌词库在后。
    pub const SEARCHABLE: [Self; 4] = [Self::Netease, Self::Qq, Self::Kugou, Self::Qishui];

    pub fn label(self) -> &'static str {
        match self {
            Self::Netease => "网易云",
            Self::Qq => "QQ 音乐",
            Self::Kugou => "酷狗",
            Self::Qishui => "汽水音乐",
            Self::Local => "本地 LRC",
        }
    }

    pub(super) fn of_online(source: OnlineSource) -> Self {
        match source {
            OnlineSource::Netease => Self::Netease,
            OnlineSource::Qq => Self::Qq,
        }
    }

    fn rank(self) -> usize {
        Self::SEARCHABLE
            .iter()
            .position(|source| *source == self)
            .unwrap_or(usize::MAX)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Online(OnlineTrackKey),
    Kugou { id: String, access_key: String },
    Qishui(String),
}

/// 只用于比较与取词的曲目 ID；`OnlineTrack` 本身不实现相等。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OnlineTrackKey {
    Netease(String),
    Qq { mid: String, id: Option<String> },
}

/// 一条可取词的搜索结果。
#[derive(Clone, Debug)]
pub struct Candidate {
    pub source: LyricSource,
    pub title: String,
    pub artist: String,
    pub duration: Option<Duration>,
    /// 网易云与 QQ 搜索结果自带、已按来源校验的封面地址，供面板与当前曲目对照；其余来源没有。
    pub cover_url: Option<String>,
    /// 与当前曲目的同录音评分；`None` 表示版本、艺人或时长存在硬冲突。
    pub score: Option<u8>,
    key: Key,
}

impl Candidate {
    /// 界面测试用的候选，不对应任何真实曲目。
    #[cfg(test)]
    pub fn sample(source: LyricSource, title: &str, artist: &str, score: Option<u8>) -> Self {
        Self {
            source,
            title: title.into(),
            artist: artist.into(),
            duration: Some(Duration::from_secs(269)),
            cover_url: None,
            score,
            key: Key::Qishui(format!("{title}{artist}")),
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        self.key == other.key
    }

    pub(super) fn key(&self) -> &Key {
        &self.key
    }

    pub(super) fn has_key(&self, key: &Key) -> bool {
        &self.key == key
    }

    pub fn sort_key(&self) -> (std::cmp::Reverse<Option<u8>>, usize) {
        (std::cmp::Reverse(self.score), self.source.rank())
    }
}

impl Key {
    pub(super) fn own(track: &OnlineTrack) -> Self {
        Self::Online(online_key(track))
    }
}

fn online_key(track: &OnlineTrack) -> OnlineTrackKey {
    match track {
        OnlineTrack::Netease { song_id } => OnlineTrackKey::Netease(song_id.as_str().into()),
        OnlineTrack::Qq {
            song_mid, song_id, ..
        } => OnlineTrackKey::Qq {
            mid: song_mid.as_str().into(),
            id: song_id.as_ref().map(|id| id.as_str().into()),
        },
    }
}

/// 在一个来源按关键词搜索候选；评分由调用方填写。`manual` 为手动挑选：酷狗返回完整候选列表，
/// 自动匹配只要它判定的最佳一条。
pub(super) fn search(
    source: LyricSource,
    keyword: &str,
    duration: Option<Duration>,
    manual: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Candidate>, String> {
    let keyword: String = keyword.chars().take(100).collect();
    let mut found = match source {
        LyricSource::Netease | LyricSource::Qq => {
            let online = if source == LyricSource::Netease {
                OnlineSource::Netease
            } else {
                OnlineSource::Qq
            };
            search_tracks(online, &keyword, "", &|| !cancelled())?
                .into_iter()
                .filter_map(|track| match track.input {
                    AudioInput::Online(online) => Some(Candidate {
                        source,
                        title: track.title,
                        artist: track.artist,
                        duration: track.duration,
                        cover_url: track.cover_url,
                        score: None,
                        key: Key::Online(online_key(&online)),
                    }),
                    _ => None,
                })
                .collect()
        }
        LyricSource::Kugou => kugou_search(&keyword, duration, manual)?,
        LyricSource::Qishui => qishui_search(&keyword)?,
        LyricSource::Local => Vec::new(),
    };
    found.truncate(SEARCH_LIMIT);
    Ok(found)
}

/// 下载候选的歌词正文。`title` 用于识别署名标题行。
pub(super) fn fetch(candidate: &Candidate, title: &str) -> Result<Lyrics, String> {
    match &candidate.key {
        Key::Online(OnlineTrackKey::Netease(id)) => netease_lyrics(id, title),
        Key::Online(OnlineTrackKey::Qq { mid, id }) => qq_lyrics(mid, id.as_deref(), title),
        Key::Kugou { id, access_key } => kugou_lyrics(id, access_key, title),
        Key::Qishui(id) => qishui_lyrics(id, title),
    }
}

/// 按本曲自身的平台 ID 取词。
pub(super) fn own(track: &OnlineTrack, title: &str) -> Result<Lyrics, String> {
    match online_key(track) {
        OnlineTrackKey::Netease(id) => netease_lyrics(&id, title),
        OnlineTrackKey::Qq { mid, id } => qq_lyrics(&mid, id.as_deref(), title),
    }
}

fn netease_lyrics(id: &str, title: &str) -> Result<Lyrics, String> {
    // v1 接口在逐行 LRC 之外同时给出逐字 YRC 及与之对齐的翻译、音译。
    let value = netease(
        "/api/song/lyric/v1",
        json!({"id": id, "cp": false, "tv": -1, "lv": -1, "rv": -1, "kv": -1, "yv": -1, "ytv": -1, "yrv": -1}),
        "",
    )?;
    let text = |keys: &[&str]| {
        keys.iter()
            .filter_map(|key| value[*key]["lyric"].as_str())
            .find(|text| !text.trim().is_empty())
            .unwrap_or_default()
    };
    // 逐字版本解析失败或为空时退回逐行 LRC，不因新格式丢掉原有歌词。
    let words = Lyrics::from_yrc(
        text(&["yrc"]),
        text(&["ytlrc", "tlyric"]),
        text(&["yromalrc", "romalrc"]),
        title,
    )
    .ok()
    .filter(|lyrics| !lyrics.lines.is_empty());
    let lyrics = match words {
        Some(lyrics) => lyrics,
        None => Lyrics::parse_titled(text(&["lrc"]), text(&["tlyric"]), text(&["romalrc"]), title)?,
    };
    // 网易云明确标注纯音乐时，即使没有占位句也不再去别处找词。
    Ok(
        if lyrics.is_empty() && value["pureMusic"].as_bool() == Some(true) {
            Lyrics {
                instrumental: true,
                ..lyrics
            }
        } else {
            lyrics
        },
    )
}

fn qq_lyrics(mid: &str, id: Option<&str>, title: &str) -> Result<Lyrics, String> {
    let mut param = json!({
        "songMID": mid, "crypt": 1, "qrc": 1, "roma": 1, "trans": 1,
        "qrc_t": 0, "lrc_t": 0, "roma_t": 0, "trans_t": 0, "type": 0
    });
    if let Some(id) = id
        .and_then(QqSongId::parse)
        .and_then(|id| id.as_str().parse::<u64>().ok())
    {
        param["songID"] = id.into();
    }
    let modern = qq_request(
        &json!({"comm": {"ct": 24, "cv": 0}, "lyric": {
            "module": "music.musichallSong.PlayLyricInfo", "method": "GetPlayLyricInfo", "param": param
        }}),
        "",
    )
    .and_then(|value| {
        if value["code"].as_i64().unwrap_or(-1) != 0
            || value["lyric"]["code"].as_i64().unwrap_or(-1) != 0
        {
            return Err("QQ 歌词接口返回失败".to_string());
        }
        qq_lyric_data(&value["lyric"]["data"], title)
    });
    if let Ok(lyrics) = &modern
        && (!lyrics.is_empty() || lyrics.instrumental)
    {
        return modern;
    }
    // 固定官方只读端点，不跟随重定向，不展开用户提供的任意 URL。
    let legacy = client()?
        .get("https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg")
        .header("Referer", "https://y.qq.com/portal/player.html")
        .query(&[
            ("songmid", mid),
            ("songtype", "0"),
            ("format", "json"),
            ("nobase64", "1"),
            ("g_tk", "5381"),
            ("loginUin", "0"),
            ("hostUin", "0"),
            ("inCharset", "utf8"),
            ("outCharset", "utf-8"),
            ("notice", "0"),
            ("platform", "yqq.json"),
            ("needNewCode", "0"),
        ])
        .send()
        .map_err(|_| "QQ 歌词请求失败或超时".to_string())
        .and_then(read_json)
        .and_then(|value| {
            if value["retcode"]
                .as_i64()
                .or_else(|| value["code"].as_i64())
                .unwrap_or(-1)
                != 0
            {
                return Err("QQ 普通歌词接口返回失败".to_string());
            }
            Lyrics::parse_titled(
                &decode_qq_plain_text(value["lyric"].as_str().unwrap_or_default()),
                &decode_qq_plain_text(
                    value["trans"]
                        .as_str()
                        .or_else(|| value["tlyric"].as_str())
                        .unwrap_or_default(),
                ),
                "",
                title,
            )
        });
    match legacy {
        Ok(lyrics) => Ok(lyrics),
        Err(_) if modern.is_ok() => modern,
        Err(error) => Err(error),
    }
}

/// crypt=1 时主词、翻译、音译分别加密；部分歌曲仍返回普通文本或 Base64 LRC。
fn qq_lyric_data(data: &Value, title: &str) -> Result<Lyrics, String> {
    let decode = |key: &str| -> Result<String, String> {
        let raw = data[key].as_str().unwrap_or_default().trim();
        if raw.len() > MAX_TEXT * 2 {
            return Err("QQ 歌词超过 512 KiB，暂不载入".into());
        }
        if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            super::qrc::decrypt(raw)
        } else {
            Ok(decode_qq_text(raw))
        }
    };
    let main = decode("lyric")?;
    // 附加语言损坏不应让可用的原文一起丢失。
    let translation = decode("trans").unwrap_or_default();
    let romanization = decode("roma").unwrap_or_default();
    let lyrics = Lyrics::from_qrc(&main, &translation, &romanization, title)?;
    if !lyrics.is_empty() || lyrics.instrumental {
        return Ok(lyrics);
    }
    Lyrics::parse_titled(&main, &translation, &romanization, title)
}

fn value_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

fn millis(value: &Value) -> Option<Duration> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .and_then(duration_from_millis)
}

/// 酷狗客户端签名：盐值 + 按键排序的 k=v 串 + 盐值，取 MD5。
fn kugou_signature(params: &[(&str, String)]) -> String {
    let mut sorted: Vec<&(&str, String)> = params.iter().collect();
    sorted.sort_by_key(|(key, _)| *key);
    let body: String = sorted
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    format!(
        "{:x}",
        Md5::digest(format!("{KUGOU_SALT}{body}{KUGOU_SALT}"))
    )
}

fn kugou_request(url: &str, params: Vec<(&str, String)>) -> Result<Value, String> {
    let mut params = params;
    params.push(("appid", "3116".into()));
    params.push(("clientver", "11070".into()));
    let signature = kugou_signature(&params);
    params.push(("signature", signature));
    client()?
        .get(url)
        .header("User-Agent", KUGOU_UA)
        .header("KG-Rec", "1")
        .header("KG-RC", "1")
        .query(&params)
        .send()
        .map_err(|_| "酷狗歌词请求失败或超时".to_string())
        .and_then(read_json)
}

fn kugou_search(
    keyword: &str,
    duration: Option<Duration>,
    manual: bool,
) -> Result<Vec<Candidate>, String> {
    // man=no 只回酷狗自动匹配的一条；man=yes 回同曲各时长、各上传者的歌词版本（约 10～20 条）。
    let mut params = vec![
        ("keyword", keyword.to_string()),
        ("lrctxt", "1".into()),
        ("man", if manual { "yes" } else { "no" }.into()),
    ];
    if let Some(duration) = duration {
        params.push(("duration", duration.as_millis().to_string()));
    }
    let value = kugou_request(KUGOU_SEARCH, params)?;
    let list = value["candidates"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    Ok(list
        .iter()
        .filter_map(|item| {
            let id = value_text(&item["id"]).filter(|id| {
                (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
            })?;
            let access_key = item["accesskey"].as_str().filter(|key| {
                (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric())
            })?;
            let title = item["song"].as_str()?.trim();
            (!title.is_empty()).then(|| Candidate {
                source: LyricSource::Kugou,
                title: title.to_string(),
                artist: item["singer"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                duration: millis(&item["duration"]),
                cover_url: None,
                score: None,
                key: Key::Kugou {
                    id,
                    access_key: access_key.to_string(),
                },
            })
        })
        .collect())
}

/// KRC 密文：去掉 4 字节文件头，按 16 字节密钥循环异或后 zlib 解压。
fn decrypt_krc(content: &[u8]) -> Result<String, String> {
    if content.len() <= 4 || !content.starts_with(b"krc1") {
        return Err("酷狗歌词为空".into());
    }
    let body: Vec<u8> = content[4..]
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ KRC_KEY[index % KRC_KEY.len()])
        .collect();
    let mut text = String::new();
    ZlibDecoder::new(body.as_slice())
        .take(MAX_KRC + 1)
        .read_to_string(&mut text)
        .map_err(|_| "酷狗歌词解密失败".to_string())?;
    if text.len() as u64 > MAX_KRC {
        return Err("酷狗歌词超出限制".into());
    }
    Ok(text)
}

fn kugou_lyrics(id: &str, access_key: &str, title: &str) -> Result<Lyrics, String> {
    let value = kugou_request(
        KUGOU_DOWNLOAD,
        vec![
            ("accesskey", access_key.to_string()),
            ("charset", "utf8".into()),
            ("client", "mobi".into()),
            ("fmt", "krc".into()),
            ("id", id.to_string()),
            ("ver", "1".into()),
        ],
    )?;
    kugou_lyric_data(&value, title)
}

fn kugou_lyric_data(value: &Value, title: &str) -> Result<Lyrics, String> {
    let content = value["content"]
        .as_str()
        .filter(|content| !content.is_empty())
        .ok_or("酷狗未返回歌词正文")?;
    let bytes = general_purpose::STANDARD
        .decode(content)
        .map_err(|_| "酷狗歌词编码无效".to_string())?;
    // 以正文文件头判别 KRC；平台 contenttype 并不是稳定的格式标记。
    if !bytes.starts_with(b"krc1") {
        let text = String::from_utf8(bytes).map_err(|_| "酷狗歌词编码无效".to_string())?;
        let lyrics = Lyrics::from_krc(&text, title)?;
        return if lyrics.is_empty() && !lyrics.instrumental {
            Lyrics::parse_titled(&text, "", "", title)
        } else {
            Ok(lyrics)
        };
    }
    let text = decrypt_krc(&bytes)?;
    let lyrics = Lyrics::from_krc(&text, title)?;
    // 解出的不是 KRC 时再当 LRC 读；超出 LRC 上限的视为没有歌词，而不是报错。
    if lyrics.is_empty() && !lyrics.instrumental && text.len() <= MAX_TEXT {
        return Lyrics::parse_titled(&text, "", "", title);
    }
    Ok(lyrics)
}

fn qishui_id(id: &str) -> bool {
    (1..=24).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// 汽水搜索走车机曲库的游客接口：网页端搜索现需应用签名，未签名请求只返回空内容。
fn qishui_search(keyword: &str) -> Result<Vec<Candidate>, String> {
    let search_id = qishui::search_id()?;
    let data = qishui::guest_read(
        "/search/",
        json!({
            "q": keyword, "cursor": "0", "search_id": search_id, "from_search_id": search_id,
            "search_method": "input", "search_type": "track", "search_scene": "normal",
            "scene_name": "search", "ab_param": "", "last_viewed_media": {}
        }),
    )?;
    Ok(qishui_candidates(&data))
}

fn qishui_candidates(data: &Value) -> Vec<Candidate> {
    let groups = data["result_groups"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let group = groups
        .iter()
        .find(|group| group["id"] == "tracks")
        .or(groups.first());
    let items = group
        .and_then(|group| group["data"].as_array())
        .map_or(&[][..], Vec::as_slice);
    items
        .iter()
        .filter_map(|item| {
            let track = &item["entity"]["track"];
            let base = &track["base_info"];
            let id = value_text(&base["id"]).filter(|id| qishui_id(id))?;
            let title = base["name"].as_str()?.trim();
            let artist = track["related_info"]["artist_links"]
                .as_array()
                .map(|artists| {
                    artists
                        .iter()
                        .filter_map(|artist| {
                            artist["simple_display_name"]
                                .as_str()
                                .filter(|name| !name.is_empty())
                                .or_else(|| artist["name"].as_str())
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            (!title.is_empty()).then(|| Candidate {
                source: LyricSource::Qishui,
                title: title.to_string(),
                artist,
                duration: millis(&base["duration_ms"]),
                cover_url: qishui_cover(&track["display_info"]["cover_url"]),
                score: None,
                key: Key::Qishui(id),
            })
        })
        .collect()
}

pub(super) fn qishui_lyrics(id: &str, title: &str) -> Result<Lyrics, String> {
    let value = crate::providers::qishui_audio::detail(id)?;
    let text = value["lyric"]["content"]
        .as_str()
        .or_else(|| value["seo_track"]["lyric"]["content"].as_str())
        .unwrap_or_default();
    Lyrics::from_krc(text, title)
}

#[cfg(test)]
mod tests {
    use super::{KRC_KEY, decrypt_krc, kugou_signature};

    #[test]
    #[ignore = "显式公开歌词检查：以游客身份访问汽水车机搜索与 seo_track 取词"]
    fn live_qishui_guest_search_and_lyrics() {
        let found = super::qishui_search("晴天 周杰伦").expect("汽水车机搜索可读");
        let first = found.first().expect("有汽水候选");
        eprintln!(
            "汽水：{} 条，首条 {} · {} 封面 {:?}",
            found.len(),
            first.title,
            first.artist,
            first.cover_url
        );
        assert!(found.iter().any(|candidate| candidate.cover_url.is_some()));
        let lyrics = super::fetch(first, &first.title).expect("汽水歌词可读");
        assert!(!lyrics.lines.is_empty());
    }

    #[test]
    fn qishui_car_search_maps_tracks_and_bounds_cover_urls() {
        let image = |base: &str, uri: &str| serde_json::json!({"uri": uri, "urls": [base], "template_prefix": "tplv-b829550vbb"});
        let data = serde_json::json!({"result_groups": [{"id": "tracks", "data": [
            {"entity": {"track": {
                "base_info": {"id": "7678897838486882344", "name": "晴天", "duration_ms": 269000},
                "related_info": {"artist_links": [{"simple_display_name": "周杰伦"}, {"name": "乐队"}]},
                "display_info": {"cover_url": image("https://p3-luna.douyinpic.com/img/", "tos-cn-v-2774c002/abc")}
            }}},
            {"entity": {"track": {
                "base_info": {"id": "1", "name": "外链封面"},
                "display_info": {"cover_url": image("https://evil.example/img/", "tos/abc")}
            }}},
            {"entity": {"track": {"base_info": {"id": "not-a-number", "name": "坏 ID"}}}}
        ]}]});
        let found = super::qishui_candidates(&data);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].artist, "周杰伦 / 乐队");
        assert_eq!(found[0].duration, Some(std::time::Duration::from_secs(269)));
        assert_eq!(
            found[0].cover_url.as_deref(),
            Some(
                "https://p3-luna.douyinpic.com/img/tos-cn-v-2774c002/abc~tplv-b829550vbb-resize:300:300.jpg"
            )
        );
        assert_eq!(found[1].cover_url, None);
        assert_eq!(
            super::qishui_cover(&image("https://p3-luna.douyinpic.com/img/", "../etc")),
            None
        );
        assert!(crate::artwork::qishui_image_host("p26-luna.douyinpic.com"));
        assert!(!crate::artwork::qishui_image_host(
            "p3-luna.douyinpic.com.evil.example"
        ));
        assert!(!crate::artwork::qishui_image_host("luna.douyinpic.com"));
    }
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    #[ignore = "显式公开歌词检查：以游客身份访问 QQ 逐字歌词接口"]
    fn live_qq_lyrics_carry_word_timing() {
        let lyrics =
            super::qq_lyrics("0039MnYb0qxYhV", Some("97773"), "晴天").expect("QQ 歌词可读");
        let worded = lyrics
            .lines
            .iter()
            .filter(|line| !line.words.is_empty())
            .count();
        eprintln!("QQ：{} 句，其中逐字 {worded} 句", lyrics.lines.len());
        assert!(lyrics.lines.len() > 10 && worded * 2 > lyrics.lines.len());
    }

    #[test]
    #[ignore = "显式公开歌词检查：以游客身份访问酷狗搜索及逐字歌词接口"]
    fn live_kugou_lyrics_carry_word_timing() {
        let candidates = super::kugou_search(
            "周杰伦 - 晴天",
            Some(std::time::Duration::from_secs(269)),
            true,
        )
        .expect("酷狗搜索可读");
        let lyrics =
            super::fetch(candidates.first().expect("有酷狗候选"), "晴天").expect("酷狗歌词可读");
        let worded = lyrics
            .lines
            .iter()
            .filter(|line| !line.words.is_empty())
            .count();
        eprintln!("酷狗：{} 句，其中逐字 {worded} 句", lyrics.lines.len());
        assert!(lyrics.lines.len() > 10 && worded * 2 > lyrics.lines.len());
    }

    #[test]
    fn qq_decodes_qrc_and_keeps_plain_lrc_fallback() {
        let cipher = "c90db2e3f6940a43538b45865eb6753863c981f936a71a093b450246d48b65f0cc33f3e3c8c7ffa3d0209dd81d7c626110efec1931903f02940ce79922504590dcf1fc1d4ab2fda3";
        let lyrics = super::qq_lyric_data(
            &serde_json::json!({"lyric":cipher,"trans":"0000000000000000"}),
            "",
        )
        .unwrap();
        assert_eq!(lyrics.format_label(), "逐字");
        assert_eq!(lyrics.lines[0].words.len(), 2);
        let plain = super::qq_lyric_data(&serde_json::json!({"lyric":"[00:01]你好"}), "").unwrap();
        assert_eq!(plain.format_label(), "逐行");
        assert!(
            super::qq_lyric_data(&serde_json::json!({"lyric":"0000000000000000"}), "").is_err()
        );
    }

    #[test]
    fn kugou_uses_header_instead_of_contenttype_and_keeps_lrc_fallback() {
        use base64::Engine as _;
        let encode = |text: &[u8]| base64::engine::general_purpose::STANDARD.encode(text);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all("[1000,500]<0,500,0>好".as_bytes())
            .unwrap();
        let mut bytes = b"krc1".to_vec();
        bytes.extend(
            encoder
                .finish()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ KRC_KEY[index % KRC_KEY.len()]),
        );
        let lyrics = super::kugou_lyric_data(
            &serde_json::json!({"contenttype":2,"content":encode(&bytes)}),
            "",
        )
        .unwrap();
        assert_eq!(lyrics.format_label(), "逐字");
        let lyrics = super::kugou_lyric_data(
            &serde_json::json!({"contenttype":0,"content":encode("[00:01]你好".as_bytes())}),
            "",
        )
        .unwrap();
        assert_eq!(lyrics.format_label(), "逐行");
    }

    #[test]
    #[ignore = "显式公开歌词检查：以游客身份访问网易云逐字歌词接口"]
    fn live_netease_lyrics_carry_word_timing() {
        // 《孤勇者》：网易云有逐字版本。
        let lyrics = super::netease_lyrics("1901371647", "孤勇者").expect("网易云歌词可读");
        let worded = lyrics
            .lines
            .iter()
            .filter(|line| !line.words.is_empty())
            .count();
        eprintln!(
            "网易云：{} 句，其中逐字 {worded} 句；首句 {:?} {} 字段",
            lyrics.lines.len(),
            lyrics.lines[0].text,
            lyrics.lines[0].words.len()
        );
        assert!(lyrics.lines.len() > 10 && worded * 2 > lyrics.lines.len());
    }

    #[test]
    fn kugou_signature_sorts_keys_between_salts() {
        let params = vec![("b", "2".to_string()), ("a", "1".to_string())];
        let expected = format!(
            "{:x}",
            <md5::Md5 as md5::Digest>::digest(
                "LnT6xpN3khm36zse0QzvmgTZ3waWdRSAa=1b=2LnT6xpN3khm36zse0QzvmgTZ3waWdRSA"
            )
        );
        assert_eq!(kugou_signature(&params), expected);
    }

    #[test]
    fn krc_round_trips_through_xor_and_zlib() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all("[1000,500]<0,500,0>好".as_bytes())
            .unwrap();
        let mut content = b"krc1".to_vec();
        content.extend(
            encoder
                .finish()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ KRC_KEY[index % KRC_KEY.len()]),
        );
        assert_eq!(decrypt_krc(&content).unwrap(), "[1000,500]<0,500,0>好");
        assert!(decrypt_krc(b"krc").is_err());
    }
}
