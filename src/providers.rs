//! 网易 EAPI 参数算法移植自 NeteaseCloudMusicApi（Binaryify，MIT）；
//! QQ 请求和映射沿用原 Simple Music（GPL-3.0-only）。来源见 docs/online-sources.md。
use crate::domain::{
    NeteaseSongId, QqMediaMid, QqSongId, QqSongMid, duration_from_millis, duration_from_seconds,
};
use crate::library::{AudioInput, OnlineSource, OnlineTrack, Track, normalize_cover_url};
mod account;
mod catalog;
mod discovery;
mod favorite;
mod login;
#[cfg(test)]
mod progressive_probe;
pub mod qishui;
mod qq_login;
mod search;
pub use search::{CARD_MAX_PAGES, CardPage, SearchCard, SearchKind};
mod vault;
pub use account::{UserAlbum, UserPlaylist, UserPlaylistPage};
use aes::{
    Aes128,
    cipher::{Block, BlockEncrypt, KeyInit},
};
pub use catalog::PlaylistPage;
pub(crate) use discovery::NETEASE_RADAR_ID;
pub use discovery::{DiscoveryContent, DiscoveryPlaylist};
pub use login::{QrLogin, QrStatus, qr_modules};
use md5::{Digest, Md5};
pub use qq_login::{QqMethod, QqQr};
use reqwest::{
    Url,
    blocking::{Client, Response},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
pub use vault::FileVault;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const MAX_JSON: u64 = 4 * 1024 * 1024;
const MAX_AUDIO: u64 = 96 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct Providers {
    sessions: Arc<Mutex<[Session; 2]>>,
    vaults: Arc<[OnceLock<vault::VaultLink>; 2]>,
    pub qishui: Arc<qishui::QishuiAccount>,
}

#[derive(Clone, Default)]
struct Session {
    cookie: String,
    epoch: u64,
    // 平台核验过的昵称；导入 Cookie 时为空，不当作已登录。
    nickname: Option<String>,
}

pub struct Candidate {
    url: Url,
    pub quality: String,
    pub trial: bool,
}

pub struct BufferedAudio {
    pub file: File,
    pub quality: String,
    pub trial: bool,
}

pub(crate) fn client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(UA)
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(12))
                .pool_max_idle_per_host(2)
                .build()
                .map_err(|_| "无法创建网络客户端".into())
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn read_json(response: Response) -> Result<Value, String> {
    let response = response.error_for_status().map_err(|error| {
        error
            .status()
            .map_or("平台请求失败或超时".into(), |status| {
                format!("平台请求失败（HTTP {status}）")
            })
    })?;
    let mut bytes = Vec::new();
    response
        .take(MAX_JSON + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "平台响应读取失败".to_string())?;
    if bytes.len() as u64 > MAX_JSON {
        return Err("平台响应超出限制".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "平台响应不是有效 JSON".into())
}

fn cookie_map(cookie: &str) -> BTreeMap<String, String> {
    cookie
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .map(|(key, value)| (key.trim().into(), value.trim().into()))
        .collect()
}

pub fn normalize_cookie(source: OnlineSource, raw: &str) -> Result<String, String> {
    if raw.len() > 16 * 1024 {
        return Err("Cookie 过长".into());
    }
    let raw = raw.trim().strip_prefix("Cookie:").unwrap_or(raw.trim());
    let parts = raw.lines().flat_map(|line| line.split(';'));
    let mut values = BTreeMap::new();
    for part in parts {
        if let Some((key, value)) = part.trim().split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if [
                "path", "domain", "expires", "max-age", "samesite", "secure", "httponly",
            ]
            .contains(&key.to_ascii_lowercase().as_str())
            {
                continue;
            }
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || !value
                    .bytes()
                    .all(|c| (0x21..=0x7e).contains(&c) && c != b';')
            {
                return Err("Cookie 格式无效，请粘贴请求头中的 Cookie 值".into());
            }
            if !value.is_empty() {
                values.insert(key.to_string(), value.to_string());
            }
        }
    }
    let present = match source {
        OnlineSource::Netease => values.contains_key("MUSIC_U"),
        OnlineSource::Qq => qq_uin(&values) != "0" && !qq_key(&values).is_empty(),
    };
    if !present {
        return Err(match source {
            OnlineSource::Netease => "网易云 Cookie 缺少 MUSIC_U",
            OnlineSource::Qq => "QQ Cookie 缺少 uin 或登录票据",
        }
        .into());
    }
    Ok(values
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("; "))
}

fn qq_uin(values: &BTreeMap<String, String>) -> String {
    let names = if values.get("login_type").is_some_and(|value| value == "2") {
        ["wxuin", "uin", "p_uin", "qqmusic_uin"]
    } else {
        ["uin", "qqmusic_uin", "wxuin", "p_uin"]
    };
    names
        .iter()
        .filter_map(|key| values.get(*key))
        .map(|value| {
            value
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
        })
        .map(|value| value.trim_start_matches('0').to_string())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "0".into())
}

fn qq_key(values: &BTreeMap<String, String>) -> String {
    [
        "qm_keyst",
        "qqmusic_key",
        "music_key",
        "p_skey",
        "skey",
        "psrf_qqaccess_token",
        "psrf_qqrefresh_token",
        "wxrefresh_token",
        "wxskey",
    ]
    .iter()
    .find_map(|key| values.get(*key).filter(|value| !value.is_empty()))
    .cloned()
    .unwrap_or_default()
}

fn qq_playback_ready(cookie: &str) -> bool {
    let values = cookie_map(cookie);
    qq_uin(&values) != "0"
        && ["qm_keyst", "qqmusic_key", "music_key", "wxskey"]
            .iter()
            .any(|key| values.contains_key(*key))
}

impl Providers {
    fn session(&self, source: OnlineSource) -> Session {
        self.sessions.lock().unwrap()[source.index()].clone()
    }

    fn session_for(&self, source: OnlineSource, expected_epoch: u64) -> Result<Session, String> {
        let session = self.session(source);
        if session.epoch != expected_epoch {
            return Err("账号会话已变化，请重新操作".into());
        }
        Ok(session)
    }

    pub fn epoch(&self, source: OnlineSource) -> u64 {
        self.session(source).epoch
    }

    pub fn is_current(&self, source: OnlineSource, epoch: u64) -> bool {
        self.epoch(source) == epoch
    }

    pub fn set_cookie(&self, source: OnlineSource, raw: &str) -> Result<(), String> {
        let cookie = normalize_cookie(source, raw)?;
        let mut sessions = self.sessions.lock().unwrap();
        let session = &mut sessions[source.index()];
        session.epoch += 1;
        session.cookie = cookie;
        session.nickname = None;
        // 导入的 Cookie 未经核验不保存；替换后旧的扫码登录也不应在重启时回来。
        self.vault_send(source, vault::Op::Delete);
        Ok(())
    }

    pub fn clear_cookie(&self, source: OnlineSource) {
        let mut sessions = self.sessions.lock().unwrap();
        let session = &mut sessions[source.index()];
        session.epoch += 1;
        session.cookie.clear();
        session.nickname = None;
        self.vault_send(source, vault::Op::Delete);
    }

    pub fn has_cookie(&self, source: OnlineSource) -> bool {
        !self.sessions.lock().unwrap()[source.index()]
            .cookie
            .is_empty()
    }

    /// 平台核验过的昵称；游客与仅导入 Cookie 时为空。
    pub fn nickname(&self, source: OnlineSource) -> Option<String> {
        let session = self.session(source);
        session.nickname.filter(|_| !session.cookie.is_empty())
    }

    pub fn account_label(&self, source: OnlineSource) -> String {
        let session = self.session(source);
        if let Some(nickname) = session.nickname.filter(|_| !session.cookie.is_empty()) {
            return format!("已登录 · {nickname} · 播放权限以实际响应为准");
        }
        if session.cookie.is_empty() {
            "游客 · 尚未登录".into()
        } else if source == OnlineSource::Qq && !qq_playback_ready(&session.cookie) {
            "已导入 · 仍缺少完整播放票据".into()
        } else {
            "已导入 Cookie · 登录与权限待实际响应确认".into()
        }
    }

    pub fn search(
        &self,
        source: OnlineSource,
        query: &str,
        expected_epoch: u64,
    ) -> Result<Vec<Track>, String> {
        let query = query.trim();
        if query.is_empty() || query.chars().count() > 100 {
            return Err("请输入 1～100 个字符的关键词".into());
        }
        let session = self.session_for(source, expected_epoch)?;
        let result = search_tracks(source, query, &session.cookie, &|| {
            self.is_current(source, session.epoch)
        })?;
        if !self.is_current(source, session.epoch) {
            return Err("账号会话已变化，请重新搜索".into());
        }
        Ok(result)
    }

    pub fn buffer_audio(
        &self,
        track: &OnlineTrack,
        expected_epoch: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<BufferedAudio, String> {
        let source = track.source();
        let session = self.session_for(source, expected_epoch)?;
        let stale = || cancelled() || !self.is_current(source, session.epoch);
        let candidates = self.resolve(track, &session.cookie, &stale)?;
        buffer_candidates(candidates, &stale, |candidate| {
            download(candidate, source, &stale)
        })
    }

    fn resolve(
        &self,
        track: &OnlineTrack,
        cookie: &str,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Vec<Candidate>, String> {
        match track {
            OnlineTrack::Netease { song_id } => {
                let mut trial = None;
                for quality in ["exhigh", "standard"] {
                    if cancelled() {
                        return Err("播放请求已取消".into());
                    }
                    let value = netease(
                        "/api/song/enhance/player/url/v1",
                        json!({"ids": format!("[{}]", song_id.as_str()), "level": quality, "encodeType": "flac"}),
                        cookie,
                    )?;
                    if let Some(data) = value["data"].as_array().and_then(|items| items.first())
                        && let Some(url) = data["url"].as_str().filter(|url| !url.is_empty())
                    {
                        let candidate = Candidate {
                            url: media_url(url, OnlineSource::Netease)?,
                            quality: data["level"].as_str().unwrap_or(quality).into(),
                            trial: !data["freeTrialInfo"].is_null(),
                        };
                        if !candidate.trial {
                            return Ok(vec![candidate]);
                        }
                        trial = Some(candidate);
                    }
                }
                trial
                    .map(|candidate| vec![candidate])
                    .ok_or_else(|| "网易云未返回播放地址，请检查登录、会员或版权限制".into())
            }
            OnlineTrack::Qq {
                song_mid,
                media_mid,
                ..
            } => {
                let values = cookie_map(cookie);
                let uin = qq_uin(&values);
                let key = qq_key(&values);
                let mut filenames = Vec::new();
                for id in media_mid
                    .iter()
                    .map(QqMediaMid::as_str)
                    .chain(std::iter::once(song_mid.as_str()))
                {
                    for (prefix, extension) in
                        [("M800", ".mp3"), ("M500", ".mp3"), ("C400", ".m4a")]
                    {
                        let file = format!("{prefix}{id}{extension}");
                        if !filenames.contains(&file) {
                            filenames.push(file);
                        }
                    }
                }
                let mut comm = json!({"uin": uin, "format": "json", "ct": if key.is_empty() {24} else {19}, "cv": 0});
                if !key.is_empty() {
                    comm["authst"] = key.into();
                }
                let value = qq_request(
                    &json!({"comm": comm, "req_0": {"module": "vkey.GetVkeyServer", "method": "CgiGetVkey", "param": {
                        "guid": milliseconds().to_string(), "songmid": vec![song_mid.as_str(); filenames.len()], "songtype": vec![0; filenames.len()],
                        "uin": uin, "loginflag": 1, "platform": "20", "filename": filenames,
                    }}}),
                    cookie,
                )?;
                if value["code"].as_i64().unwrap_or(0) != 0
                    || value["req_0"]["code"].as_i64().unwrap_or(0) != 0
                {
                    return Err("QQ 播放地址请求被拒绝，请检查登录或权限".into());
                }
                let data = &value["req_0"]["data"];
                let infos = data["midurlinfo"].as_array().ok_or("QQ 未返回播放信息")?;
                let mut candidates = Vec::new();
                for filename in &filenames {
                    for info in infos
                        .iter()
                        .filter(|info| info["filename"].as_str() == Some(filename.as_str()))
                    {
                        let Some(purl) = info["purl"].as_str().filter(|purl| !purl.is_empty())
                        else {
                            continue;
                        };
                        let bases = data["sip"]
                            .as_array()
                            .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                            .unwrap_or_default();
                        for base in bases
                            .into_iter()
                            .chain(std::iter::once("https://ws.stream.qqmusic.qq.com/"))
                        {
                            let url = Url::parse(base).ok().and_then(|base| base.join(purl).ok());
                            if let Some(url) =
                                url.and_then(|url| media_url(url.as_str(), OnlineSource::Qq).ok())
                            {
                                if candidates
                                    .iter()
                                    .any(|existing: &Candidate| existing.url == url)
                                {
                                    continue;
                                }
                                candidates.push(Candidate {
                                    url,
                                    quality: if filename.starts_with("M800") {
                                        "320k MP3"
                                    } else if filename.starts_with("M500") {
                                        "128k MP3"
                                    } else {
                                        "AAC/M4A"
                                    }
                                    .into(),
                                    trial: false,
                                });
                            }
                            if candidates.len() >= 6 {
                                break;
                            }
                        }
                        if candidates.len() >= 6 {
                            break;
                        }
                    }
                    if candidates.len() >= 6 {
                        break;
                    }
                }
                if candidates.is_empty() {
                    return Err(if !qq_playback_ready(cookie) {
                        "QQ 未返回音频：请扫码登录 QQ 音乐后重试；歌曲也可能受会员或版权限制"
                    } else {
                        "QQ 未返回音频，可能受会员、购买或版权限制"
                    }
                    .into());
                }
                Ok(candidates)
            }
        }
    }
}

fn milliseconds() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn eapi(path: &str, data: &Value) -> String {
    let text = data.to_string();
    let digest = format!(
        "{:x}",
        Md5::digest(format!("nobody{path}use{text}md5forencrypt"))
    );
    let mut bytes = format!("{path}-36cd479b6b5-{text}-36cd479b6b5-{digest}").into_bytes();
    let padding = 16 - bytes.len() % 16;
    bytes.extend(std::iter::repeat_n(padding as u8, padding));
    let cipher = Aes128::new_from_slice(b"e82ckenh8dichen8").expect("fixed protocol key");
    let mut result = String::with_capacity(bytes.len() * 2);
    for chunk in bytes.as_chunks::<16>().0 {
        let mut block = Block::<Aes128>::default();
        block.copy_from_slice(chunk);
        cipher.encrypt_block(&mut block);
        for byte in block {
            use std::fmt::Write;
            write!(&mut result, "{byte:02X}").unwrap();
        }
    }
    result
}

pub(crate) fn netease(path: &str, data: Value, cookie: &str) -> Result<Value, String> {
    let (value, _) = netease_raw(path, data, cookie)?;
    let code = value["code"].as_i64().unwrap_or(-1);
    if code != 200 {
        return Err(format!(
            "网易云请求被拒绝（{code}），请检查账号会话或稍后重试"
        ));
    }
    Ok(value)
}

// 返回未检查业务码的响应及 Set-Cookie 的 name=value 段；扫码状态码不是 200。
fn netease_raw(path: &str, mut data: Value, cookie: &str) -> Result<(Value, Vec<String>), String> {
    let values = cookie_map(cookie);
    let mut header = json!({"os": "pc", "appver": "3.0.18.203152", "osver": "Microsoft-Windows-10-Professional-build-19045-64bit",
        "deviceId": "simple-music-gpui", "versioncode": "140", "channel": "netease", "resolution": "1920x1080",
        "__csrf": values.get("__csrf").cloned().unwrap_or_default(), "requestId": format!("{}_0000", milliseconds())});
    if let Some(token) = values.get("MUSIC_U") {
        header["MUSIC_U"] = token.clone().into();
    }
    data["header"] = header;
    data["e_r"] = false.into();
    let url = format!(
        "https://interface.music.163.com/eapi/{}",
        path.trim_start_matches("/api/")
    );
    let response = client()?
        .post(url)
        .header("Referer", "https://music.163.com/")
        .header("Cookie", format!("os=pc; appver=3.0.18.203152; {cookie}"))
        .form(&[("params", eapi(path, &data))])
        .send()
        .map_err(|_| "网易云请求失败或超时".to_string())?;
    let cookies = response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .map(|pair| pair.trim().to_string())
        .collect();
    Ok((read_json(response)?, cookies))
}

pub(crate) fn qq_request(payload: &Value, cookie: &str) -> Result<Value, String> {
    let mut request = client()?
        .post("https://u.y.qq.com/cgi-bin/musicu.fcg")
        .header("Referer", "https://y.qq.com/")
        .json(payload);
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    read_json(
        request
            .send()
            .map_err(|_| "QQ 请求失败或超时".to_string())?,
    )
}

/// 按关键词搜索平台单曲。`still_current` 返回 false 时放弃重试；歌词匹配以空 Cookie 调用，即游客搜索。
pub(crate) fn search_tracks(
    source: OnlineSource,
    query: &str,
    cookie: &str,
    still_current: &dyn Fn() -> bool,
) -> Result<Vec<Track>, String> {
    let result = match source {
        OnlineSource::Netease => {
            let value = netease(
                "/api/cloudsearch/pc",
                json!({"s": query, "type": 1, "limit": 30, "offset": 0, "total": true}),
                cookie,
            )?;
            map_tracks(
                source,
                value
                    .pointer("/result/songs")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            )
        }
        OnlineSource::Qq => {
            let module = QQ_SEARCH_MODULE;
            let value = qq_search(0, query, 1, still_current)?;
            map_tracks(
                source,
                value[module]
                    .pointer("/data/body/song/list")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            )
        }
    };
    Ok(result)
}

const QQ_SEARCH_MODULE: &str = "music.search.SearchCgiService";

/// QQ 桌面搜索：`search_type` 0 单曲、1 歌手、2 专辑、3 歌单；`page_num` 从 1 开始，每页 30 条。
/// 上游偶发 2001 时短暂重试；`still_current` 返回 false 即放弃。
pub(crate) fn qq_search(
    search_type: u8,
    query: &str,
    page_num: usize,
    still_current: &dyn Fn() -> bool,
) -> Result<Value, String> {
    let module = QQ_SEARCH_MODULE;
    let payload = json!({(module): {"module": module, "method": "DoSearchForQQMusicDesktop", "param": {"search_type": search_type, "query": query, "page_num": page_num, "num_per_page": 30}}});
    for attempt in 0..5 {
        if !still_current() {
            return Err("账号会话已变化，请重新搜索".into());
        }
        let value = qq_request(&payload, "")?;
        let outer = value["code"].as_i64().unwrap_or(0);
        let code = if outer != 0 {
            outer
        } else {
            value[module]["code"].as_i64().unwrap_or(0)
        };
        if code == 0 && value.get(module).is_some() {
            return Ok(value);
        }
        if code != 2001 || attempt == 4 {
            return Err(format!("QQ 搜索失败（{code}），请稍后重试"));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("QQ 搜索未返回结果".into())
}

pub fn map_tracks(source: OnlineSource, songs: &[Value]) -> Vec<Track> {
    let mut tracks: Vec<Track> = Vec::new();
    for song in songs.iter().take(30) {
        if let Some(track) = map_track(source, song)
            && !tracks.iter().any(|existing| existing.same_song(&track))
        {
            tracks.push(track);
        }
    }
    tracks
}

fn map_track(source: OnlineSource, raw: &Value) -> Option<Track> {
    let song = if source == OnlineSource::Qq
        && !["mid", "songmid"]
            .iter()
            .any(|key| raw[*key].as_str().is_some_and(|value| !value.is_empty()))
    {
        ["track_info", "songInfo", "songinfo", "song"]
            .iter()
            .find_map(|key| raw.get(*key).filter(|value| value.is_object()))
            .unwrap_or(raw)
    } else {
        raw
    };
    let (online, title, artists, duration) = match source {
        OnlineSource::Netease => (
            OnlineTrack::Netease {
                song_id: NeteaseSongId::parse(&id_text(&song["id"])?)?,
            },
            song["name"].as_str(),
            song.get("ar").or_else(|| song.get("artists")),
            number(&song["dt"])
                .and_then(duration_from_millis)
                .or_else(|| number(&song["duration"]).and_then(duration_from_millis)),
        ),
        OnlineSource::Qq => (
            OnlineTrack::Qq {
                song_mid: ["mid", "songmid"]
                    .iter()
                    .filter_map(|key| song[*key].as_str().and_then(QqSongMid::parse))
                    .next()?,
                song_id: [&song["id"], &song["songid"], &raw["id"], &raw["songid"]]
                    .iter()
                    .filter_map(|value| id_text(value).and_then(|value| QqSongId::parse(&value)))
                    .next(),
                media_mid: [
                    &song["file"]["media_mid"],
                    &song["strMediaMid"],
                    &song["media_mid"],
                    &raw["strMediaMid"],
                ]
                .iter()
                .filter_map(|value| value.as_str().and_then(QqMediaMid::parse))
                .next(),
            },
            song["name"]
                .as_str()
                .or_else(|| song["title"].as_str())
                .or_else(|| song["songname"].as_str()),
            song.get("singer").or_else(|| song.get("singers")),
            number(&song["interval"]).and_then(duration_from_seconds),
        ),
    };
    let title = title.filter(|title| !title.is_empty())?;
    let artist = artists
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["name"].as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default();
    Some(Track {
        title: title.into(),
        artist,
        cover_url: match source {
            OnlineSource::Netease => [&song["al"]["picUrl"], &song["album"]["picUrl"]]
                .iter()
                .find_map(|value| {
                    value
                        .as_str()
                        .and_then(|raw| normalize_cover_url(raw, source))
                }),
            OnlineSource::Qq => [&song["album"]["mid"], &song["albummid"], &raw["albummid"]]
                .iter()
                .filter_map(|value| value.as_str())
                .find(|mid| {
                    (1..=128).contains(&mid.len())
                        && mid.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
                .map(|mid| format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{mid}.jpg")),
        },
        input: AudioInput::Online(online),
        duration,
        color: if source == OnlineSource::Netease {
            0x8c5050
        } else {
            0x4b7963
        },
        liked: false,
    })
}

fn playlist_cover_url(source: OnlineSource, item: &Value) -> Option<String> {
    let keys: &[&str] = match source {
        OnlineSource::Netease => &["coverImgUrl", "picUrl"],
        OnlineSource::Qq => &["diss_cover", "logo", "picurl", "cover"],
    };
    keys.iter().find_map(|key| {
        item[*key]
            .as_str()
            .and_then(|raw| normalize_cover_url(raw, source))
    })
}

fn id_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn media_url(raw: &str, source: OnlineSource) -> Result<Url, String> {
    let mut url = Url::parse(raw).map_err(|_| "音频地址无效".to_string())?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let allowed = match source {
        OnlineSource::Netease => ["music.126.net", "music.163.com"]
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}"))),
        OnlineSource::Qq => ["qqmusic.qq.com", "qqmusic.tc.qq.com"]
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}"))),
    };
    if !allowed
        || !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|port| port != 80 && port != 443)
    {
        return Err("音频地址不在当前平台 CDN 范围内".into());
    }
    if url.scheme() == "http" {
        url.set_scheme("https")
            .map_err(|_| "音频协议无效".to_string())?;
        url.set_port(None).map_err(|_| "音频端口无效".to_string())?;
    }
    Ok(url)
}

// 下载成功不等于可播放：在现有有限候选内验证，坏响应不能挡住后续可用地址。
fn buffer_candidates(
    candidates: Vec<Candidate>,
    stale: &impl Fn() -> bool,
    mut fetch: impl FnMut(&Candidate) -> Result<File, String>,
) -> Result<BufferedAudio, String> {
    let mut invalid_audio = false;
    for candidate in candidates {
        if stale() {
            return Err("播放请求已取消".into());
        }
        let mut file = match fetch(&candidate) {
            Ok(file) => file,
            Err(_) if stale() => return Err("播放请求已取消".into()),
            Err(_) => continue,
        };
        if stale() {
            return Err("播放请求已取消".into());
        }
        // try_clone 共享文件偏移；验证结束先释放解码器，再把原句柄复位给播放线程。
        let playable = file
            .try_clone()
            .ok()
            .and_then(|file| rodio::Decoder::try_from(file).ok())
            .is_some_and(|mut decoder| decoder.next().is_some());
        if stale() {
            return Err("播放请求已取消".into());
        }
        if !playable {
            invalid_audio = true;
            continue;
        }
        file.rewind()
            .map_err(|_| "音频临时文件定位失败".to_string())?;
        return Ok(BufferedAudio {
            file,
            quality: candidate.quality,
            trial: candidate.trial,
        });
    }
    if invalid_audio {
        Err("音频无法解码：已尝试可用地址，请换一首或重试".into())
    } else {
        Err("音频缓冲失败：网络、文件大小或地址限制，请换一首或重试".into())
    }
}

fn download(
    candidate: &Candidate,
    source: OnlineSource,
    cancelled: &impl Fn() -> bool,
) -> Result<File, String> {
    let mut url = candidate.url.clone();
    for _ in 0..5 {
        if cancelled() {
            return Err("播放请求已取消".into());
        }
        let mut response = client()?
            .get(url.clone())
            .timeout(Duration::from_secs(45))
            .header("Referer", source.website())
            .send()
            .map_err(|_| "音频请求失败或超时".to_string())?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("Location")
                .and_then(|value| value.to_str().ok())
                .ok_or("无效音频跳转")?;
            url = media_url(
                url.join(location).map_err(|_| "无效音频跳转")?.as_str(),
                source,
            )?;
            continue;
        }
        if !response.status().is_success() {
            return Err("音频服务拒绝请求".into());
        }
        let length = response.content_length();
        if length.is_some_and(|length| length > MAX_AUDIO) {
            return Err("音频超过 96 MiB 暂存限制".into());
        }
        let mut file = tempfile::tempfile().map_err(|_| "无法创建音频临时文件".to_string())?;
        let mut buffer = [0u8; 64 * 1024];
        let mut received = 0u64;
        loop {
            if cancelled() {
                return Err("播放请求已取消".into());
            }
            let count = response
                .read(&mut buffer)
                .map_err(|_| "音频读取中断".to_string())?;
            if count == 0 {
                break;
            }
            received += count as u64;
            if received > MAX_AUDIO {
                return Err("音频超过 96 MiB 暂存限制".into());
            }
            file.write_all(&buffer[..count])
                .map_err(|_| "音频暂存失败，请检查磁盘空间".to_string())?;
        }
        if received == 0 || length.is_some_and(|length| length != received) {
            return Err("音频文件不完整".into());
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|_| "音频临时文件定位失败".to_string())?;
        return Ok(file);
    }
    Err("音频跳转次数过多".into())
}

#[cfg(test)]
mod tests {
    use super::{Providers, map_tracks, media_url, normalize_cookie};
    use crate::library::{AudioInput, OnlineSource, OnlineTrack};
    use serde_json::json;
    use std::time::Duration;

    fn audio_candidates() -> Vec<super::Candidate> {
        ["first", "second"]
            .into_iter()
            .map(|quality| super::Candidate {
                url: reqwest::Url::parse("https://m10.music.126.net/test").unwrap(),
                quality: quality.into(),
                trial: false,
            })
            .collect()
    }

    fn audio_file(bytes: &[u8]) -> std::fs::File {
        use std::io::{Seek, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        file
    }

    #[test]
    fn bad_download_does_not_hide_the_next_playable_candidate() {
        use rodio::Source;
        let mut attempts = 0;
        let buffered = super::buffer_candidates(audio_candidates(), &|| false, |_| {
            attempts += 1;
            Ok(audio_file(if attempts == 1 {
                b"<html>not audio</html>"
            } else {
                include_bytes!("../assets/morning.wav")
            }))
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(buffered.quality, "second");
        let mut decoder = rodio::Decoder::try_from(buffered.file).unwrap();
        assert_eq!(decoder.total_duration(), Some(Duration::from_secs(16)));
        assert!(decoder.next().is_some(), "验证后必须从文件起点重新解码");
    }

    #[test]
    fn unusable_candidates_distinguish_decode_and_network_failures() {
        let error =
            super::buffer_candidates(audio_candidates(), &|| false, |_| Ok(audio_file(b"broken")))
                .err()
                .unwrap();
        assert!(error.contains("无法解码"));
        let error =
            super::buffer_candidates(audio_candidates(), &|| false, |_| Err("network".into()))
                .err()
                .unwrap();
        assert!(error.contains("缓冲失败"));
    }

    #[test]
    fn cancelled_download_never_tries_another_candidate() {
        use std::cell::Cell;
        let cancelled = Cell::new(false);
        let mut attempts = 0;
        let error = super::buffer_candidates(audio_candidates(), &|| cancelled.get(), |_| {
            attempts += 1;
            cancelled.set(true);
            Ok(audio_file(include_bytes!("../assets/morning.wav")))
        })
        .err()
        .unwrap();
        assert_eq!(attempts, 1);
        assert!(error.contains("取消"));
    }

    #[test]
    fn source_mapping_preserves_id_and_duration_units() {
        let ne = map_tracks(
            OnlineSource::Netease,
            &[json!({"id": 123, "name": "测试歌曲", "ar": [{"name": "歌手"}], "dt": 123000})],
        );
        let qq = map_tracks(
            OnlineSource::Qq,
            &[
                json!({"mid": "123", "id": 456, "name": "测试歌曲", "singer": [{"name": "歌手"}], "interval": 123, "file": {"media_mid": "media123"}}),
            ],
        );
        assert_eq!(ne[0].duration, Some(Duration::from_secs(123)));
        assert_eq!(qq[0].duration, Some(Duration::from_secs(123)));
        assert!(!ne[0].same_song(&qq[0]));
        let AudioInput::Online(OnlineTrack::Qq {
            song_mid,
            song_id,
            media_mid,
        }) = &qq[0].input
        else {
            panic!("QQ 身份丢失");
        };
        assert_eq!(song_mid.as_str(), "123");
        assert_eq!(song_id.as_ref().unwrap().as_str(), "456");
        assert_eq!(media_mid.as_ref().unwrap().as_str(), "media123");
    }

    #[test]
    fn song_cover_mapping_supports_album_shapes_without_trusting_arbitrary_urls_or_mids() {
        for album in [
            json!({"al": {"picUrl": "http://p3.music.126.net/album.jpg?token=private"}}),
            json!({"album": {"picUrl": "https://p3.music.126.net/album.jpg"}}),
            json!({"al": {"picUrl": "https://evil.test/album.jpg"}, "album": {"picUrl": "https://p3.music.126.net/album.jpg"}}),
        ] {
            let mut song = json!({"id":123,"name":"歌曲"});
            song.as_object_mut()
                .unwrap()
                .extend(album.as_object().unwrap().clone());
            let tracks = map_tracks(OnlineSource::Netease, &[song]);
            assert_eq!(
                tracks[0].cover_url.as_deref(),
                Some("https://p3.music.126.net/album.jpg")
            );
        }
        for song in [
            json!({"mid":"song123","name":"新格式","album":{"mid":"Album123"}}),
            json!({"songmid":"song123","songname":"旧格式","albummid":"Album123"}),
            json!({"track_info":{"mid":"song123","name":"嵌套格式","album":{"mid":"Album123"}}}),
        ] {
            let tracks = map_tracks(OnlineSource::Qq, &[song]);
            assert_eq!(
                tracks[0].cover_url.as_deref(),
                Some("https://y.gtimg.cn/music/photo_new/T002R300x300M000Album123.jpg")
            );
        }
        for album_mid in ["", "../secret", "album?token=private", "album/other"] {
            let tracks = map_tracks(
                OnlineSource::Qq,
                &[json!({"mid":"song123","name":"歌曲","album":{"mid":album_mid}})],
            );
            assert!(tracks[0].cover_url.is_none());
        }
        for song in [
            json!({"id":123,"name":"缺图"}),
            json!({"id":123,"name":"无效图","al":{"picUrl":"https://127.0.0.1/cover.jpg"}}),
        ] {
            assert!(
                map_tracks(OnlineSource::Netease, &[song])[0]
                    .cover_url
                    .is_none()
            );
        }
    }

    #[test]
    fn numeric_ids_never_substitute_for_qq_mids_and_unknown_duration_stays_unknown() {
        assert!(map_tracks(OnlineSource::Qq, &[json!({"id": 123, "name": "没有 MID"})]).is_empty());
        for value in [json!(0), json!(-1), json!(null), json!("NaN"), json!("inf")] {
            let tracks = map_tracks(
                OnlineSource::Qq,
                &[
                    json!({"songmid": "song123", "songid": "456", "songname": "旧格式", "interval": value}),
                ],
            );
            assert_eq!(tracks[0].duration, None);
        }
        let tracks = map_tracks(
            OnlineSource::Netease,
            &[json!({"id": "9007199254740993", "name": "大整数身份", "dt": 0})],
        );
        let AudioInput::Online(OnlineTrack::Netease { song_id }) = &tracks[0].input else {
            panic!("网易身份丢失");
        };
        assert_eq!(song_id.as_str(), "9007199254740993");
        assert_eq!(tracks[0].duration, None);
    }

    #[test]
    fn qq_identity_survives_metadata_updates() {
        let before = map_tracks(
            OnlineSource::Qq,
            &[json!({"mid": "song123", "name": "歌曲"})],
        );
        let after = map_tracks(
            OnlineSource::Qq,
            &[
                json!({"mid": "song123", "id": 456, "name": "歌曲", "file": {"media_mid": "media456"}}),
            ],
        );
        assert!(before[0].same_song(&after[0]));
    }

    #[test]
    fn media_redirects_cannot_leave_the_source_cdn() {
        assert!(
            media_url("http://m701.music.126.net/demo.mp3", OnlineSource::Netease)
                .unwrap()
                .as_str()
                .starts_with("https://")
        );
        for bad in [
            "https://127.0.0.1/demo.mp3",
            "https://music.126.net.evil.example/demo.mp3",
            "https://user:password@m701.music.126.net/demo.mp3",
            "file:///tmp/a.mp3",
            "https://m701.music.126.net:1234/a.mp3",
        ] {
            assert!(media_url(bad, OnlineSource::Netease).is_err());
        }
        assert!(
            media_url(
                "https://ws.stream.qqmusic.qq.com/a.mp3",
                OnlineSource::Netease
            )
            .is_err()
        );
    }

    #[test]
    fn cookie_import_is_not_reported_as_verified_login() {
        let providers = Providers::default();
        assert!(
            normalize_cookie(
                OnlineSource::Netease,
                "MUSIC_U=demo; Path=/; Domain=.music.163.com"
            )
            .unwrap()
            .contains("MUSIC_U=demo")
        );
        providers
            .set_cookie(OnlineSource::Qq, "uin=o00123; skey=demo")
            .unwrap();
        assert_eq!(
            providers.account_label(OnlineSource::Qq),
            "已导入 · 仍缺少完整播放票据"
        );
        let epoch = providers.epoch(OnlineSource::Qq);
        providers.clear_cookie(OnlineSource::Qq);
        assert!(!providers.is_current(OnlineSource::Qq, epoch));
    }

    #[test]
    fn request_context_is_bound_before_a_background_job_starts() {
        let providers = Providers::default();
        let old_epoch = providers.epoch(OnlineSource::Netease);
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fake-session-one")
            .unwrap();
        assert!(
            providers
                .session_for(OnlineSource::Netease, old_epoch)
                .is_err()
        );
        let captured = providers
            .session_for(
                OnlineSource::Netease,
                providers.epoch(OnlineSource::Netease),
            )
            .unwrap();
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fake-session-two")
            .unwrap();
        assert!(captured.cookie.contains("fake-session-one"));
        assert!(
            providers
                .session_for(OnlineSource::Netease, captured.epoch)
                .is_err()
        );
    }
}
