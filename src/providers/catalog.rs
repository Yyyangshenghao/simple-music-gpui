//! 只读歌单分页；重复曲目是不同位置，不能复用搜索的去重逻辑。
use super::{
    OnlineSource, Providers, Track, Url, Value, cookie_map, json, map_track, netease, qq_key,
    qq_request, qq_uin,
};
use crate::domain::{NeteaseSongId, OnlineTrack};
use std::{collections::BTreeMap, sync::Arc};

const PAGE_SIZE: usize = 100;
const MAX_TRACKS: usize = 10_000;
pub(super) const QQ_LIKED_PLAYLIST_ID: &str = "qq-liked:201";

pub struct PlaylistPage {
    pub title: String,
    pub creator: String,
    pub cover_url: Option<String>,
    pub total: Option<usize>,
    pub loaded: usize,
    pub skipped: usize,
    pub limited: bool,
    pub tracks: Vec<Track>,
    pub next: Option<PlaylistCursor>,
}

#[derive(Clone)]
pub struct PlaylistCursor {
    source: OnlineSource,
    epoch: u64,
    id: String,
    title: String,
    creator: String,
    cover_url: Option<String>,
    total: Option<usize>,
    offset: usize,
    ids: Option<Arc<[NeteaseSongId]>>,
}

impl Providers {
    /// 专辑使用专属接口；返回完整曲序，绝不把专辑 ID 传入歌单分页器。
    pub fn open_album(
        &self,
        source: OnlineSource,
        id: &str,
        epoch: u64,
    ) -> Result<PlaylistPage, String> {
        let session = self.session_for(source, epoch)?;
        let page = match source {
            OnlineSource::Netease => {
                let id = valid_id(id).ok_or("网易云专辑 ID 无效")?;
                let value = netease(&format!("/api/v1/album/{id}"), json!({}), &session.cookie)?;
                netease_album_page(&value)?
            }
            OnlineSource::Qq => {
                let id = super::account::valid_album_mid(id).ok_or("QQ 专辑 MID 无效")?;
                let mut tracks = Vec::new();
                let mut loaded = 0;
                let mut title = String::from("QQ 专辑");
                let mut creator = String::new();
                let total = loop {
                    self.session_for(source, epoch)?;
                    let value = qq_request(
                        &json!({
                            "comm": {"ct":24, "cv":0},
                            "albumSongs": {"module":"music.musichallAlbum.AlbumSongList", "method":"GetAlbumSongList",
                                "param":{"albumMid":id,"begin":loaded,"num":300,"order":2}}
                        }),
                        &session.cookie,
                    )?;
                    self.session_for(source, epoch)?;
                    let (songs, total) = qq_album_songs(&value)?;
                    if total > MAX_TRACKS || loaded + songs.len() > MAX_TRACKS {
                        return Err("专辑超过 10000 首读取上限".into());
                    }
                    if loaded == 0
                        && let Some(song) = songs.first()
                    {
                        let song = song.get("songInfo").unwrap_or(song);
                        title = song["album"]["name"].as_str().unwrap_or("QQ 专辑").into();
                        creator = song["singer"]
                            .as_array()
                            .map(|artists| {
                                artists
                                    .iter()
                                    .filter_map(|artist| artist["name"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(" / ")
                            })
                            .unwrap_or_default();
                    }
                    if songs.len() > 300
                        || (songs.is_empty() && loaded < total)
                        || loaded + songs.len() > total
                    {
                        return Err("QQ 专辑分页异常，已停止读取".into());
                    }
                    loaded += songs.len();
                    tracks.extend(songs.iter().filter_map(|song| map_track(source, song)));
                    if loaded >= total {
                        break total;
                    }
                };
                PlaylistPage {
                    title,
                    creator,
                    cover_url: Some(format!(
                        "https://y.gtimg.cn/music/photo_new/T002R300x300M000{id}.jpg"
                    )),
                    total: Some(total),
                    loaded,
                    skipped: loaded - tracks.len(),
                    limited: false,
                    tracks,
                    next: None,
                }
            }
        };
        self.session_for(source, epoch)?;
        Ok(page)
    }

    pub fn open_playlist(
        &self,
        source: OnlineSource,
        input: &str,
        expected_epoch: u64,
    ) -> Result<PlaylistPage, String> {
        let session = self.session_for(source, expected_epoch)?;
        let input = playlist_input(input)?;
        let id = match playlist_id(source, input) {
            Ok(id) => id,
            Err(_) if source == OnlineSource::Netease => {
                self.expand_netease_playlist(input, expected_epoch)?
            }
            Err(error) => return Err(error),
        };
        if !self.is_current(source, expected_epoch) {
            return Err("账号会话已变化，请重新打开歌单".into());
        }
        let mut cursor = PlaylistCursor {
            source,
            epoch: session.epoch,
            id,
            title: "平台歌单".into(),
            creator: String::new(),
            cover_url: None,
            total: None,
            offset: 0,
            ids: None,
        };
        if source == OnlineSource::Netease {
            let value = netease(
                "/api/v6/playlist/detail",
                json!({"id": cursor.id, "n": 100000, "s": 0}),
                &session.cookie,
            )?;
            let detail = value
                .get("playlist")
                .filter(|value| value.is_object())
                .ok_or("网易云未返回歌单详情，请检查歌单 ID 或访问权限")?;
            let items = detail["trackIds"]
                .as_array()
                .or_else(|| detail["tracks"].as_array())
                .ok_or("网易云未返回曲目列表，未将本次请求视为空歌单")?;
            let ids: Vec<NeteaseSongId> = items
                .iter()
                .take(MAX_TRACKS)
                .map(|item| {
                    super::id_text(&item["id"])
                        .and_then(|value| NeteaseSongId::parse(&value))
                        .ok_or("网易云歌单包含无效歌曲 ID")
                })
                .collect::<Result<_, _>>()?;
            cursor.title = detail["name"].as_str().unwrap_or("网易云歌单").into();
            cursor.creator = detail["creator"]["nickname"]
                .as_str()
                .unwrap_or_default()
                .into();
            cursor.cover_url = super::playlist_cover_url(source, detail);
            cursor.total = Some(
                count(&detail["trackCount"])
                    .unwrap_or(items.len())
                    .max(items.len()),
            );
            cursor.ids = Some(ids.into());
        }
        self.next_playlist_page(cursor)
    }

    fn expand_netease_playlist(&self, input: &str, epoch: u64) -> Result<String, String> {
        let mut url = Url::parse(input).map_err(|_| "请输入网易云歌单链接、分享文字或数字 ID")?;
        if !is_netease_shortlink(&url) {
            return Err("请输入网易云歌单链接、163cn.tv 短链或数字 ID".into());
        }
        // 不附带账号 Cookie；全局客户端禁止自动跳转，只请求已检查的官网短链。
        for _ in 0..3 {
            if !self.is_current(OnlineSource::Netease, epoch) {
                return Err("账号会话已变化，请重新打开歌单".into());
            }
            let response = super::client()?
                .get(url.clone())
                .send()
                .map_err(|_| "网易云短链展开失败或超时，请重试或粘贴完整歌单链接")?;
            if !response.status().is_redirection() {
                return Err("网易云短链未返回跳转，可能已失效；请粘贴完整歌单链接".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("网易云短链缺少有效跳转地址")?;
            let next = netease_shortlink_destination(&url, location)?;
            // 完整歌单地址只解析 ID，不携带查询参数或跟随到网页。
            if let Ok(id) = playlist_id(OnlineSource::Netease, next.as_str()) {
                return Ok(id);
            }
            url = next;
        }
        Err("网易云短链跳转过多，请粘贴完整歌单链接".into())
    }

    pub fn next_playlist_page(&self, mut cursor: PlaylistCursor) -> Result<PlaylistPage, String> {
        let session = self.session_for(cursor.source, cursor.epoch)?;
        if cursor.offset >= MAX_TRACKS {
            return Err("Demo 每张歌单最多读取 10000 个位置".into());
        }
        let (tracks, raw_count, has_more): (Vec<Track>, usize, bool) = match cursor.source {
            OnlineSource::Netease => {
                let ids = cursor.ids.as_ref().ok_or("歌单分页信息缺失，请重新打开")?;
                let end = (cursor.offset + PAGE_SIZE).min(ids.len());
                let page = ids.get(cursor.offset..end).ok_or("歌单分页位置无效")?;
                let mut by_id = BTreeMap::new();
                if !page.is_empty() {
                    let songs = page
                        .iter()
                        .map(|id| format!("{{\"id\":{}}}", id.as_str()))
                        .collect::<Vec<_>>()
                        .join(",");
                    let value = netease(
                        "/api/v3/song/detail",
                        json!({"c": format!("[{songs}]")}),
                        &session.cookie,
                    )?;
                    let songs = value["songs"].as_array().ok_or("网易云未返回歌曲详情")?;
                    for song in songs {
                        if let Some(track) = map_track(cursor.source, song)
                            && let super::AudioInput::Online(OnlineTrack::Netease { song_id }) =
                                &track.input
                        {
                            by_id.insert(song_id.clone(), track);
                        }
                    }
                }
                let tracks = page
                    .iter()
                    .filter_map(|id| by_id.get(id).cloned())
                    .collect();
                (tracks, page.len(), end < ids.len())
            }
            OnlineSource::Qq => {
                let data = qq_playlist_data(&cursor.id, cursor.offset, PAGE_SIZE, &session.cookie)?;
                let songs = qq_playlist_songs(&data, PAGE_SIZE)?;
                let detail = &data["dirinfo"];
                cursor.title = detail["title"]
                    .as_str()
                    .or_else(|| detail["dissname"].as_str())
                    .unwrap_or(&cursor.title)
                    .to_string();
                cursor.creator = detail["nickname"]
                    .as_str()
                    .or_else(|| detail["creator"]["nick"].as_str())
                    .unwrap_or(&cursor.creator)
                    .to_string();
                cursor.cover_url =
                    super::playlist_cover_url(cursor.source, detail).or(cursor.cover_url);
                cursor.total = ["total_song_num", "songlist_size", "totalNum"]
                    .iter()
                    .find_map(|key| count(&data[*key]).or_else(|| count(&detail[*key])))
                    .or(cursor.total);
                let end = cursor.offset + songs.len();
                let has_more = data
                    .get("hasmore")
                    .or_else(|| data.get("hasMore"))
                    .map(|value| {
                        value
                            .as_bool()
                            .unwrap_or_else(|| count(value).is_some_and(|value| value > 0))
                    })
                    .unwrap_or_else(|| {
                        cursor
                            .total
                            .map_or(songs.len() == PAGE_SIZE, |total| end < total)
                    });
                if songs.is_empty() && has_more {
                    return Err("QQ 歌单分页未前进，已停止读取；可稍后重试".into());
                }
                let tracks = songs
                    .iter()
                    .filter_map(|song| map_track(cursor.source, song))
                    .collect();
                (tracks, songs.len(), has_more)
            }
        };
        if !self.is_current(cursor.source, cursor.epoch) {
            return Err("账号会话已变化，请重新打开歌单".into());
        }
        let loaded = cursor.offset + raw_count;
        let skipped = raw_count - tracks.len();
        let limited =
            loaded >= MAX_TRACKS && (has_more || cursor.total.is_some_and(|total| total > loaded));
        cursor.offset = loaded;
        Ok(PlaylistPage {
            title: cursor.title.clone(),
            creator: cursor.creator.clone(),
            cover_url: cursor.cover_url.clone(),
            total: cursor.total,
            loaded,
            skipped,
            limited,
            tracks,
            next: (has_more && !limited).then_some(cursor),
        })
    }
}

pub(super) fn qq_playlist_data(
    id: &str,
    offset: usize,
    limit: usize,
    cookie: &str,
) -> Result<Value, String> {
    let liked = id == QQ_LIKED_PLAYLIST_ID;
    if liked && cookie.is_empty() {
        return Err("读取 QQ 我喜欢需要先导入账号 Cookie".into());
    }
    let id: u64 = if liked {
        0
    } else {
        id.parse().map_err(|_| "QQ 歌单 ID 无效")?
    };
    let values = cookie_map(cookie);
    let uin = qq_uin(&values);
    let key = qq_key(&values);
    let mut comm = json!({"ct": 24, "cv": 0, "uin": uin, "format": "json"});
    if !key.is_empty() {
        comm["authst"] = key.into();
    }
    let mut value = qq_request(
        &json!({"comm": comm, "playlist": {
            "module": "music.srfDissInfo.DissInfo", "method": "CgiGetDiss",
            "param": {"disstid": id, "dirid": if liked {201} else {0}, "tag": true, "song_begin": offset,
                "song_num": limit, "userinfo": true, "orderlist": true, "onlysonglist": false}
        }}),
        cookie,
    )?;
    let block = &value["playlist"];
    let data = &block["data"];
    if [
        &value["code"],
        &block["code"],
        &data["code"],
        &data["subcode"],
    ]
    .iter()
    .any(|code| !code.is_null() && code.as_i64().unwrap_or(-1) != 0)
    {
        return Err("QQ 歌单读取被拒绝，请检查歌单 ID、账号会话或访问权限".into());
    }
    value
        .get_mut("playlist")
        .and_then(|block| block.get_mut("data"))
        .map(Value::take)
        .ok_or_else(|| "QQ 未返回歌单详情".into())
}

pub(super) fn qq_playlist_songs(data: &Value, limit: usize) -> Result<&[Value], String> {
    let songs = data["songlist"]
        .as_array()
        .ok_or("QQ 未返回曲目列表，未将本次请求视为空歌单")?;
    if songs.len() > limit {
        return Err("QQ 返回的分页大小异常，请重新打开歌单".into());
    }
    Ok(songs)
}

fn netease_album_page(value: &Value) -> Result<PlaylistPage, String> {
    let album = value
        .get("album")
        .filter(|album| album.is_object())
        .ok_or("网易云未返回专辑资料")?;
    let songs = value["songs"].as_array().ok_or("网易云未返回专辑曲目")?;
    let total = count(&album["size"]).unwrap_or(songs.len());
    if songs.len() > MAX_TRACKS || total > MAX_TRACKS {
        return Err("专辑超过 10000 首读取上限".into());
    }
    if total != songs.len() {
        return Err("网易云专辑曲目未完整返回，请稍后重试".into());
    }
    let tracks: Vec<_> = songs
        .iter()
        .filter_map(|song| map_track(OnlineSource::Netease, song))
        .collect();
    Ok(PlaylistPage {
        title: album["name"]
            .as_str()
            .filter(|title| !title.is_empty())
            .ok_or("网易云专辑缺少名称")?
            .into(),
        creator: album["artists"]
            .as_array()
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(|artist| artist["name"].as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default(),
        cover_url: super::playlist_cover_url(OnlineSource::Netease, album),
        total: Some(total),
        loaded: songs.len(),
        skipped: songs.len() - tracks.len(),
        limited: false,
        tracks,
        next: None,
    })
}

fn qq_album_songs(value: &Value) -> Result<(&[Value], usize), String> {
    let block = &value["albumSongs"];
    if [&value["code"], &block["code"], &block["data"]["code"]]
        .iter()
        .any(|code| !code.is_null() && code.as_i64() != Some(0))
    {
        return Err("QQ 专辑读取被拒绝，请检查账号与访问权限".into());
    }
    let songs = block["data"]["songList"]
        .as_array()
        .ok_or("QQ 未返回专辑曲目")?;
    let total = count(&block["data"]["totalNum"]).ok_or("QQ 未返回专辑曲目总数")?;
    Ok((songs, total))
}

pub(super) fn count(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn valid_id(raw: &str) -> Option<String> {
    if raw.is_empty() || !raw.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>()
        .ok()
        .filter(|id| *id > 0 && *id <= 9_007_199_254_740_991)
        .map(|id| id.to_string())
}

fn playlist_input(input: &str) -> Result<&str, String> {
    let input = input.trim();
    if input.len() > 2048 {
        return Err("歌单链接或分享文字过长".into());
    }
    let start = [input.find("https://"), input.find("http://")]
        .into_iter()
        .flatten()
        .min();
    match start {
        Some(start) => Ok(input[start..]
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '(' | ')' | '（' | '）' | '<' | '>' | '"' | '\'' | '。' | '，'
                    )
            })
            .next()
            .unwrap_or_default()),
        None => Ok(input),
    }
}

fn is_netease_shortlink(url: &Url) -> bool {
    let token = url.path().strip_prefix('/').unwrap_or_default();
    url.scheme() == "https"
        && url.host_str() == Some("163cn.tv")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (1..=64).contains(&token.len())
        && token.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn netease_shortlink_destination(current: &Url, location: &str) -> Result<Url, String> {
    let target = current
        .join(location)
        .map_err(|_| "网易云短链跳转地址无效")?;
    if is_netease_shortlink(&target) || playlist_id(OnlineSource::Netease, target.as_str()).is_ok()
    {
        Ok(target)
    } else {
        Err("网易云短链没有指向受支持的官网歌单，已停止展开".into())
    }
}

fn playlist_id(source: OnlineSource, input: &str) -> Result<String, String> {
    let input = input.trim();
    if source == OnlineSource::Qq && input == QQ_LIKED_PLAYLIST_ID {
        return Ok(input.into());
    }
    if let Some(id) = valid_id(input) {
        return Ok(id);
    }
    let invalid = "请输入当前平台的数字歌单 ID 或完整歌单链接；短链请先在官网展开";
    if input.len() > 2048 {
        return Err(invalid.into());
    }
    let mut url = Url::parse(input).map_err(|_| invalid.to_string())?;
    let allowed = match source {
        OnlineSource::Netease => {
            ["music.163.com", "y.music.163.com"].contains(&url.host_str().unwrap_or_default())
        }
        OnlineSource::Qq => {
            ["y.qq.com", "i.y.qq.com"].contains(&url.host_str().unwrap_or_default())
        }
    };
    if !allowed
        || !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(invalid.into());
    }
    if source == OnlineSource::Netease
        && let Some(fragment) = url
            .fragment()
            .filter(|fragment| fragment.starts_with("/playlist?"))
    {
        url = Url::parse(&format!("https://music.163.com{fragment}"))
            .map_err(|_| invalid.to_string())?;
    }
    let path = url.path();
    let is_playlist = match source {
        OnlineSource::Netease => path.ends_with("/playlist"),
        OnlineSource::Qq => {
            path.contains("/playlist/") || path.contains("/taoge/") || path.ends_with("/taoge.html")
        }
    };
    if !is_playlist {
        return Err(invalid.into());
    }
    let query = url.query_pairs().find_map(|(key, value)| {
        ["id", "disstid"]
            .contains(&key.as_ref())
            .then(|| valid_id(&value))
            .flatten()
    });
    query
        .or_else(|| {
            if source == OnlineSource::Qq && path.contains("/playlist/") {
                valid_id(
                    path.trim_end_matches('/')
                        .rsplit('/')
                        .next()?
                        .trim_end_matches(".html"),
                )
            } else {
                None
            }
        })
        .ok_or_else(|| invalid.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::Source;

    #[test]
    fn album_tracks_preserve_duplicate_positions_and_report_unmapped_items() {
        let song = json!({"id":123, "name":"曲目", "ar":[{"name":"歌手"}], "dt":123000});
        let page = netease_album_page(&json!({
            "album":{"name":"专辑","size":3}, "songs":[song.clone(), song, {"name":"缺少身份"}]
        }))
        .unwrap();
        assert_eq!(page.loaded, 3);
        assert_eq!(page.skipped, 1);
        assert_eq!(page.tracks.len(), 2);
        assert!(page.tracks[0].same_song(&page.tracks[1]));
        assert!(page.next.is_none());
        assert!(
            netease_album_page(&json!({"album":{"name":"未完整专辑","size":4},"songs":[]}))
                .is_err()
        );
        assert!(netease_album_page(&json!({"album":{"name":"缺曲目"}})).is_err());
    }

    #[test]
    fn qq_album_response_rejects_denial_and_missing_totals() {
        assert!(
            qq_album_songs(
                &json!({"code":0,"albumSongs":{"code":0,"data":{"songList":[],"totalNum":0}}})
            )
            .is_ok()
        );
        assert!(
            qq_album_songs(
                &json!({"code":0,"albumSongs":{"code":1000,"data":{"songList":[],"totalNum":0}}})
            )
            .is_err()
        );
        assert!(
            qq_album_songs(&json!({"code":0,"albumSongs":{"code":0,"data":{"songList":[]}}}))
                .is_err()
        );
        assert!(
            Providers::default()
                .open_album(OnlineSource::Netease, "001albumMID", 0)
                .is_err()
        );
        assert!(
            Providers::default()
                .open_album(OnlineSource::Qq, "../path", 0)
                .is_err()
        );
    }

    #[test]
    fn share_text_and_shortlink_redirects_remain_source_bound() {
        assert_eq!(
            playlist_input("分享歌单: 我的歌单 https://163cn.tv/Ab123xyz (@网易云音乐)").unwrap(),
            "https://163cn.tv/Ab123xyz"
        );
        assert_eq!(
            playlist_input("分享歌单：https://music.163.com/m/playlist?id=123（网易云）").unwrap(),
            "https://music.163.com/m/playlist?id=123"
        );
        let current = Url::parse("https://163cn.tv/Ab123xyz").unwrap();
        assert!(is_netease_shortlink(&current));
        let target = netease_shortlink_destination(
            &current,
            "https://music.163.com/m/playlist?app_version=1&id=123&userid=456",
        )
        .unwrap();
        assert_eq!(
            playlist_id(OnlineSource::Netease, target.as_str()).unwrap(),
            "123"
        );
        assert!(netease_shortlink_destination(&current, "/Next123").is_ok());
        for target in [
            "https://163cn.tv.evil.test/Ab123xyz",
            "https://user@163cn.tv/Ab123xyz",
            "http://163cn.tv/Ab123xyz",
            "https://163cn.tv:444/Ab123xyz",
            "https://163cn.tv/Ab123xyz?next=1",
            "https://163cn.tv//Ab123xyz",
        ] {
            assert!(
                !is_netease_shortlink(&Url::parse(target).unwrap()),
                "{target}"
            );
        }
        for target in [
            "https://evil.test/playlist?id=123",
            "http://127.0.0.1/playlist?id=123",
            "https://y.qq.com/n/ryqq/playlist/123",
            "https://music.163.com/song?id=123",
        ] {
            assert!(
                netease_shortlink_destination(&current, target).is_err(),
                "{target}"
            );
        }
        assert!(playlist_input(&"x".repeat(2049)).is_err());
    }

    #[test]
    fn playlist_links_are_source_bound_and_qq_liked_is_not_a_numeric_dissid() {
        assert_eq!(
            playlist_id(
                OnlineSource::Netease,
                "https://music.163.com/#/playlist?id=123"
            )
            .unwrap(),
            "123"
        );
        assert_eq!(
            playlist_id(OnlineSource::Qq, "https://y.qq.com/n/ryqq_v2/playlist/123").unwrap(),
            "123"
        );
        assert_eq!(
            playlist_id(
                OnlineSource::Qq,
                "https://i.y.qq.com/n2/m/share/details/taoge.html?id=123"
            )
            .unwrap(),
            "123"
        );
        assert_eq!(
            playlist_id(OnlineSource::Qq, "qq-liked:201").unwrap(),
            "qq-liked:201"
        );
        assert!(playlist_id(OnlineSource::Netease, "qq-liked:201").is_err());
        assert!(
            playlist_id(
                OnlineSource::Netease,
                "https://y.qq.com/n/ryqq/playlist/123"
            )
            .is_err()
        );
        assert!(playlist_id(OnlineSource::Qq, "https://y.qq.com.evil.test/playlist/123").is_err());
    }

    // 显式运行的公开平台冒烟，不读取本机账号或依赖旧项目 API；默认测试不访问网络。
    fn live_playlist(source: OnlineSource, default_id: &str) {
        let providers = Providers::default();
        let input =
            std::env::var("SIMPLE_MUSIC_TEST_PLAYLIST").unwrap_or_else(|_| default_id.into());
        let page = providers
            .open_playlist(source, &input, 0)
            .expect("读取公开歌单");
        assert!(!page.tracks.is_empty(), "歌单需要至少一首可映射曲目");
        eprintln!(
            "{}：{}，首批 {} 首 / 已读 {} 个位置 / 总数 {:?}",
            source.label(),
            page.title,
            page.tracks.len(),
            page.loaded,
            page.total
        );
        let mut cursor = page.next;
        let mut loaded = page.loaded;
        let mut mapped = page.tracks.len();
        while let Some(next) = cursor {
            let next = providers.next_playlist_page(next).expect("读取后续分页");
            assert!(next.loaded > loaded);
            loaded = next.loaded;
            mapped += next.tracks.len();
            cursor = next.next;
        }
        eprintln!("整单读取结束：{loaded} 个位置 / {mapped} 首可映射曲目");
        let mut playable = false;
        let mut has_lyrics = false;
        for track in page.tracks.iter().take(3) {
            let super::super::AudioInput::Online(identity) = &track.input else {
                unreachable!()
            };
            // 歌词已移到独立模块，以游客身份读取；这里同样覆盖跨平台自动匹配。
            match crate::lyrics::load(&crate::lyrics::Query::from_track(track), &|| false) {
                Ok(lyrics) if !lyrics.is_empty() => {
                    eprintln!(
                        "{}：{} 句同步歌词 / {} 行静态歌词",
                        track.title,
                        lyrics.lines.len(),
                        lyrics.plain.len()
                    );
                    has_lyrics = true;
                }
                Ok(_) => eprintln!("{}：上游暂无普通歌词", track.title),
                Err(error) => eprintln!("歌词：{error}"),
            }
            if !playable {
                match providers.buffer_audio(identity, 0, || false) {
                    Ok(buffered) => {
                        let decoder = buffered.file.decoder().expect("在线音频可解码");
                        assert!(decoder.sample_rate().get() > 0);
                        assert!(
                            decoder.take(96_000).any(|sample| sample.abs() > 0.00001),
                            "采样应包含有效声音"
                        );
                        eprintln!(
                            "{}：{}，试听={}，音频缓冲与解码通过",
                            track.title, buffered.quality, buffered.trial
                        );
                        playable = true;
                    }
                    Err(error) => eprintln!("{}：{error}", track.title),
                }
            }
            if playable && has_lyrics {
                break;
            }
        }
        assert!(has_lyrics, "前三首至少一首应返回普通歌词");
        assert!(
            playable,
            "前三首至少一首应有当前账号可获得的音频；失败需检查网络/登录/版权"
        );
    }

    #[test]
    #[ignore = "显式公开平台联网检查，会缓冲最多一首音频，不连接扬声器"]
    fn live_netease_playlist_smoke() {
        live_playlist(OnlineSource::Netease, "3778678");
    }

    #[test]
    #[ignore = "显式公开平台联网检查，会缓冲最多一首音频，不连接扬声器"]
    fn live_qq_playlist_smoke() {
        live_playlist(OnlineSource::Qq, "7891591354");
    }
}
