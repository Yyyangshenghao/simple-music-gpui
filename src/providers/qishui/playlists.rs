//! 汽水车机协议的账号歌单分页，路径与响应字段参照 qishui-music-api 0.2.2 的 catalog.cjs（MIT）。
use super::modes::parse_catalog_track;
use super::{
    PREFIX, QishuiAccount, client, field, guard_headers, json, params, qishui_cover, send,
    token_read,
};
use crate::{
    domain::QishuiTrackId,
    library::{AudioInput, Track},
    providers::{PlaylistPage as TrackPage, qishui_audio},
};
use reqwest::Url;
use serde_json::Value;
use std::{collections::HashSet, time::Duration};

const PAGE_SIZE: usize = 100;
const COVER_PREVIEW_SIZE: usize = 12;
const MAX_DETAIL_PAGES: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlaylistItem {
    pub id: String,
    pub title: String,
    pub owner_id: Option<String>,
    pub cover_url: Option<String>,
    pub track_count: Option<usize>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct PlaylistPage {
    pub items: Vec<PlaylistItem>,
    pub next: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailSource {
    Web,
    Car,
}

#[derive(Clone)]
pub(crate) struct PlaylistDetailCursor {
    source: DetailSource,
    cursor: String,
    seen: HashSet<String>,
    loaded: usize,
}

impl PlaylistDetailCursor {
    #[cfg(test)]
    pub(crate) fn test_continuation(loaded: usize) -> Self {
        Self {
            source: DetailSource::Web,
            cursor: "next".into(),
            seen: HashSet::from(["0".into()]),
            loaded,
        }
    }

    fn first(source: DetailSource) -> Self {
        Self {
            source,
            cursor: "0".into(),
            seen: HashSet::new(),
            loaded: 0,
        }
    }
}

pub(crate) type PlaylistDetailPage = (TrackPage, Option<PlaylistDetailCursor>);

struct DetailBatch {
    loaded: usize,
    tracks: Vec<Track>,
    next: Option<String>,
}

fn read_with_fallback<T>(
    current: impl Fn() -> bool,
    mut read: impl FnMut(DetailSource) -> Result<T, String>,
) -> Result<T, String> {
    let result = read(DetailSource::Web);
    if !current() {
        return Err("汽水音乐歌单读取已取消或账号已变化".into());
    }
    match result {
        Ok(value) => Ok(value),
        Err(web_error) => read(DetailSource::Car).map_err(|car_error| {
            format!("网页读取失败（{web_error}），车机读取失败（{car_error}）")
        }),
    }
}

impl QishuiAccount {
    pub(crate) fn signed_in_epoch(&self) -> Option<u64> {
        let state = self.state.lock().unwrap();
        state.credential.as_ref().map(|_| state.epoch)
    }

    pub(crate) fn playlist_page(
        &self,
        epoch: u64,
        collected: bool,
        cursor: &str,
    ) -> Result<PlaylistPage, String> {
        let path = if collected {
            "/me/collection/mixed/"
        } else {
            "/me/playlist/"
        };
        let response = self.playlist_request(
            epoch,
            path,
            json!({
                "count": PAGE_SIZE,
                "cursor": cursor,
                "item_types": ["playlist"],
            }),
        )?;
        parse_page(&response["data"], collected)
    }

    pub(crate) fn playlist_track_cover(
        &self,
        epoch: u64,
        item: &PlaylistItem,
    ) -> Result<Option<String>, String> {
        let current = || self.signed_in_epoch() == Some(epoch);
        read_with_fallback(current, |source| {
            let batch =
                self.playlist_detail_batch(epoch, item, source, "0", COVER_PREVIEW_SIZE, current)?;
            Ok(batch.tracks.into_iter().find_map(|track| track.cover_url))
        })
    }

    fn playlist_detail_batch(
        &self,
        epoch: u64,
        item: &PlaylistItem,
        source: DetailSource,
        cursor: &str,
        count: usize,
        current: impl Fn() -> bool,
    ) -> Result<DetailBatch, String> {
        if !current() {
            return Err("汽水音乐歌单读取已取消或账号已变化".into());
        }
        let result = match source {
            DetailSource::Web => {
                let url = web_detail_url(&item.id, cursor, count)?;
                let data = qishui_audio::public_json(url)?;
                parse_web_detail(&data, item, cursor)
            }
            DetailSource::Car => {
                let (device, user) = {
                    let state = self.state.lock().unwrap();
                    let credential = state
                        .credential
                        .as_ref()
                        .filter(|_| state.epoch == epoch)
                        .ok_or("汽水音乐账号已变化，请重新读取歌单")?;
                    (credential.device_id.clone(), credential.user_id.clone())
                };
                let data = token_read(
                    "/playlist/detail/",
                    json!({
                        "playlist_id": item.id,
                        "owner_id": item.owner_id.as_deref().unwrap_or_default(),
                        "count": count,
                        "cursor": cursor,
                        "type": null
                    }),
                    &self.read_token,
                    Some(&device),
                    Some(&user),
                    "读取歌单曲目",
                    &current,
                )?;
                parse_car_detail(&data)
            }
        };
        if !current() {
            return Err("汽水音乐歌单读取已取消或账号已变化".into());
        }
        result
    }

    pub(crate) fn playlist_detail(
        &self,
        epoch: u64,
        item: &PlaylistItem,
        cursor: Option<PlaylistDetailCursor>,
        is_active: impl Fn() -> bool,
    ) -> Result<PlaylistDetailPage, String> {
        let current = || is_active() && self.signed_in_epoch() == Some(epoch);
        let read = |cursor: PlaylistDetailCursor| {
            let batch = self.playlist_detail_batch(
                epoch,
                item,
                cursor.source,
                &cursor.cursor,
                PAGE_SIZE,
                current,
            )?;
            accept_detail_batch(item, cursor, batch)
        };
        match cursor {
            Some(cursor) => read(cursor),
            None => read_with_fallback(current, |source| read(PlaylistDetailCursor::first(source))),
        }
    }

    fn playlist_request(&self, epoch: u64, path: &str, mut body: Value) -> Result<Value, String> {
        let credential = {
            let state = self.state.lock().unwrap();
            if state.epoch != epoch {
                return Err("汽水音乐账号已变化，请重新读取歌单".into());
            }
            state.credential.clone().ok_or("请先登录汽水音乐")?
        };
        body["common_params"] = json!({"user_id": credential.user_id});
        let mut request = client()?
            .post(format!("https://open.douyin.com{PREFIX}{path}"))
            .query(&params(&credential.device_id))
            .json(&body);
        for (name, value) in guard_headers(&credential, path)? {
            request = request.header(name, value);
        }
        let response = send(request).and_then(json);
        if self.signed_in_epoch() != Some(epoch) {
            return Err("汽水音乐账号已变化，请重新读取歌单".into());
        }
        response.map_err(|error| error.message("读取歌单列表"))
    }
}

fn parse_page(data: &Value, collected: bool) -> Result<PlaylistPage, String> {
    let rows = if collected {
        data["mixed_collections"].as_array()
    } else {
        data["playlists"]
            .as_array()
            .or_else(|| data["playlist_list"].as_array())
    }
    .ok_or("汽水音乐未返回账号歌单列表")?;
    if rows.len() > PAGE_SIZE {
        return Err("汽水音乐歌单分页超过请求数量".into());
    }
    let next = next_cursor(data, !rows.is_empty())?;
    let items = rows
        .iter()
        .filter_map(|row| {
            let playlist = row.get("playlist").unwrap_or(row);
            let base = &playlist["base_info"];
            let id = field(&base["id"])?;
            if id.len() > 24 || !id.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let title = ["title", "name"].iter().find_map(|key| {
                base[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
            })?;
            Some(PlaylistItem {
                id,
                title: title.into(),
                owner_id: field(&base["owner_id"])
                    .or_else(|| field(&playlist["relation_info"]["owner"]["id"])),
                cover_url: qishui_cover(&playlist["display_info"]["url_cover"])
                    .or_else(|| qishui_cover(&base["url_cover"]))
                    .or_else(|| qishui_cover(&playlist["url_cover"])),
                track_count: [
                    &playlist["resource_cnt"]["track_cnt"],
                    &base["count_tracks"],
                    &playlist["count_tracks"],
                ]
                .into_iter()
                .find_map(|value| field(value)?.parse().ok()),
            })
        })
        .collect();
    Ok(PlaylistPage { items, next })
}

fn accept_detail_batch(
    item: &PlaylistItem,
    mut cursor: PlaylistDetailCursor,
    batch: DetailBatch,
) -> Result<PlaylistDetailPage, String> {
    cursor.seen.insert(cursor.cursor.clone());
    cursor.loaded += batch.loaded;
    let repeated = batch
        .next
        .as_ref()
        .is_some_and(|next| cursor.seen.contains(next));
    if repeated && cursor.source == DetailSource::Car {
        return Err("汽水音乐歌单分页未推进，请重试".into());
    }
    let limited = !repeated && batch.next.is_some() && cursor.seen.len() >= MAX_DETAIL_PAGES;
    let page = TrackPage {
        title: item.title.clone(),
        creator: String::new(),
        cover_url: item.cover_url.clone(),
        total: item.track_count,
        loaded: cursor.loaded,
        skipped: batch.loaded - batch.tracks.len(),
        limited,
        tracks: batch.tracks,
        next: None,
    };
    let next_cursor = batch.next.filter(|_| !repeated && !limited).map(|next| {
        cursor.cursor = next;
        cursor
    });
    Ok((page, next_cursor))
}

fn detail_rows<'a>(data: &'a Value, field: &str) -> Result<&'a [Value], String> {
    let rows = data[field].as_array().ok_or("汽水音乐未返回歌单曲目")?;
    if rows.len() > PAGE_SIZE {
        return Err("汽水音乐歌单曲目超过单页请求数量".into());
    }
    Ok(rows)
}

fn parse_car_detail(data: &Value) -> Result<DetailBatch, String> {
    let rows = detail_rows(data, "media_entities")?;
    Ok(DetailBatch {
        loaded: rows.len(),
        tracks: rows.iter().filter_map(parse_catalog_track).collect(),
        next: next_cursor(data, !rows.is_empty())?,
    })
}

fn web_detail_url(id: &str, cursor: &str, count: usize) -> Result<Url, String> {
    if id.is_empty() || id.len() > 24 || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("汽水歌单 ID 无效".into());
    }
    Url::parse_with_params(
        "https://api.qishui.com/luna/pc/playlist/detail",
        [
            ("playlist_id", id),
            ("cursor", cursor),
            ("cnt", count.to_string().as_str()),
            ("aid", "386088"),
            ("device_platform", "web"),
            ("channel", "pc_web"),
        ],
    )
    .map_err(|_| "汽水歌单地址无效".into())
}

fn parse_web_detail(
    data: &Value,
    item: &PlaylistItem,
    cursor: &str,
) -> Result<DetailBatch, String> {
    let rows = detail_rows(data, "media_resources")?;
    if cursor == "0"
        && (field(&data["playlist"]["id"]).as_deref() != Some(item.id.as_str())
            || (rows.is_empty() && item.track_count.is_some_and(|count| count > 0)))
    {
        return Err("网页未返回该歌单的曲目".into());
    }
    let next = if rows.is_empty() {
        None
    } else if data["has_more"].is_null() {
        field(&data["next_cursor"])
    } else {
        next_cursor(data, true)?
    };
    Ok(DetailBatch {
        loaded: rows.len(),
        tracks: rows
            .iter()
            .filter_map(|entry| {
                if entry["type"].as_str() != Some("track") {
                    return None;
                }
                let track = &entry["entity"]["track_wrapper"]["track"];
                let id = QishuiTrackId::parse(&field(&track["id"])?)?;
                let title = track["name"].as_str()?.trim();
                if title.is_empty() {
                    return None;
                }
                let artist = track["artists"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|artist| {
                        artist["simple_display_name"]
                            .as_str()
                            .filter(|name| !name.trim().is_empty())
                            .or_else(|| artist["name"].as_str())
                    })
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>()
                    .join(" / ");
                let duration = field(&track["duration"])
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|ms| *ms > 0)
                    .map(Duration::from_millis);
                Some(Track {
                    title: title.into(),
                    artist,
                    artists: Default::default(),
                    duration,
                    input: AudioInput::Qishui(id),
                    cover_url: qishui_cover(&track["album"]["url_cover"]),
                    color: 0x386c72,
                    liked: false,
                })
            })
            .collect(),
        next,
    })
}

fn next_cursor(data: &Value, has_rows: bool) -> Result<Option<String>, String> {
    let more = match &data["has_more"] {
        Value::Bool(value) => *value,
        Value::Null => false,
        value if value.as_u64() == Some(0) => false,
        value if value.as_u64() == Some(1) => true,
        _ => return Err("汽水音乐歌单分页标记无效".into()),
    };
    let next = if more {
        Some(
            field(&data["next_cursor"])
                .filter(|_| has_rows)
                .ok_or("汽水音乐歌单未返回有效的下一页")?,
        )
    } else {
        None
    };
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> PlaylistItem {
        PlaylistItem {
            id: "9".into(),
            title: "歌单".into(),
            owner_id: None,
            cover_url: None,
            track_count: Some(2),
        }
    }

    #[test]
    fn detail_pages_keep_song_order_and_duplicates() {
        let song = json!({"track_entity": {"base_info": {"id":"123", "name":"同一首歌"}}});
        let first_batch = parse_car_detail(&json!({
            "media_entities": [song.clone(), {}],
            "has_more": true,
            "next_cursor": "cursor",
        }))
        .unwrap();
        let (first, next) = accept_detail_batch(
            &item(),
            PlaylistDetailCursor::first(DetailSource::Car),
            first_batch,
        )
        .unwrap();
        let next = next.unwrap();
        assert_eq!(next.cursor, "cursor");
        assert_eq!(next.source, DetailSource::Car);
        assert_eq!(first.loaded, 2);
        assert_eq!(first.skipped, 1);
        let final_batch = parse_car_detail(&json!({"media_entities": [song]})).unwrap();
        let (second, next) = accept_detail_batch(&item(), next, final_batch).unwrap();
        assert_eq!(second.loaded, 3);
        assert_eq!(second.skipped, 0);
        assert!(next.is_none());
        assert!(first.tracks[0].same_song(&second.tracks[0]));
        assert!(
            parse_car_detail(&json!({"media_entities": [], "has_more": true, "next_cursor":"2"}),)
                .is_err()
        );
    }

    #[test]
    fn web_detail_maps_tracks_and_opaque_next_cursor() {
        let data = json!({
            "playlist": {"id": "9"},
            "next_cursor": "page / +2",
            "media_resources": [{
                "type": "track",
                "entity": {"track_wrapper": {"track": {
                    "id": "123",
                    "name": " 歌曲 ",
                    "duration": 183000,
                    "artists": [{"name": "歌手"}],
                    "album": {"url_cover": {"uri": "song/cover", "urls": ["https://p3-luna.douyinpic.com/img/"]}}
                }}}
            }]
        });
        let batch = parse_web_detail(&data, &item(), "0").unwrap();
        let track = &batch.tracks[0];
        assert_eq!(track.title, "歌曲");
        assert_eq!(track.artist, "歌手");
        assert_eq!(track.duration, Some(Duration::from_secs(183)));
        assert!(track.cover_url.as_deref().unwrap().contains("song/cover"));
        let url = web_detail_url("9", batch.next.as_deref().unwrap(), PAGE_SIZE).unwrap();
        assert!(
            url.query_pairs()
                .any(|(name, value)| name == "cursor" && value == "page / +2")
        );
        let preview = web_detail_url("9", "0", COVER_PREVIEW_SIZE).unwrap();
        assert!(
            preview
                .query_pairs()
                .any(|(key, value)| key == "cnt" && value == "12")
        );
        assert!(
            parse_web_detail(
                &json!({"playlist": {"id":"9"}, "media_resources":[]}),
                &item(),
                "0"
            )
            .is_err()
        );
    }

    #[test]
    fn falls_back_from_web_to_car_only_while_session_is_current() {
        use std::cell::Cell;
        let mut requests = Vec::new();
        let result = read_with_fallback(
            || true,
            |source| {
                requests.push(source);
                match source {
                    DetailSource::Web => Err("网页拒绝".into()),
                    DetailSource::Car => Ok(4),
                }
            },
        )
        .unwrap();
        assert_eq!(result, 4);
        assert_eq!(requests, [DetailSource::Web, DetailSource::Car]);

        let current = Cell::new(true);
        let result: Result<(), _> = read_with_fallback(
            || current.get(),
            |source| {
                assert_eq!(source, DetailSource::Web);
                current.set(false);
                Err("网页拒绝".into())
            },
        );
        assert!(result.unwrap_err().contains("已取消或账号已变化"));
    }

    #[test]
    fn reads_owned_and_collected_pages_without_rounding_ids_or_cursors() {
        let owned = json!({
            "playlist_list": [{
                "base_info": {"id": "123456789012345678901234", "name": " 我的歌单 "},
                "display_info": {"url_cover": {"uri": "cover/owned", "urls": ["https://p3-luna.douyinpic.com/img/"]}},
                "resource_cnt": {"track_cnt": "3"}
            }],
            "next_cursor": "001/t:5", "has_more": true
        });
        let page = parse_page(&owned, false).unwrap();
        assert_eq!(
            page.items,
            [PlaylistItem {
                id: "123456789012345678901234".into(),
                title: "我的歌单".into(),
                owner_id: None,
                cover_url: Some("https://p3-luna.douyinpic.com/img/cover/owned~tplv-b829550vbb-resize:300:300.jpg".into()),
                track_count: Some(3),
            }]
        );
        assert_eq!(page.next.as_deref(), Some("001/t:5"));
        let collected = json!({"mixed_collections": [
            {"album": {}}, {"base_info":{"id":"wrong","name":"无效"}},
            {"playlist": {"base_info": {"id": 123, "title": "收藏歌单", "url_cover": {
                "uri": "playlist/front.jpg", "urls": ["https://p3-luna.douyinpic.com/img/"]
            }}, "count_tracks": "12"}}
        ], "has_more": false, "next_cursor": "ignored"});
        let page = parse_page(&collected, true).unwrap();
        assert_eq!(
            page.items,
            [PlaylistItem {
                id: "123".into(),
                title: "收藏歌单".into(),
                owner_id: None,
                cover_url: Some(
                    "https://p3-luna.douyinpic.com/img/playlist/front.jpg~tplv-b829550vbb-resize:300:300.jpg".into()
                ),
                track_count: Some(12),
            }]
        );
        assert_eq!(page.next, None);
        assert!(parse_page(&owned, true).is_err());
    }

    #[test]
    fn distinguishes_empty_page_from_missing_or_broken_pagination() {
        assert!(
            parse_page(&json!({"playlists":[]}), false)
                .unwrap()
                .items
                .is_empty()
        );
        for data in [
            json!({}),
            json!({"playlists":[],"has_more":true,"next_cursor":"2"}),
            json!({"playlists":[{}],"has_more":true}),
            json!({"playlists":[], "has_more":"invalid"}),
            json!({"playlists": vec![Value::Null; PAGE_SIZE + 1]}),
        ] {
            assert!(parse_page(&data, false).is_err());
        }
    }

    #[test]
    fn rejects_signed_out_or_replaced_sessions_before_requesting() {
        let account = QishuiAccount::default();
        assert_eq!(account.signed_in_epoch(), None);
        assert_eq!(
            account.playlist_page(0, false, "").unwrap_err(),
            "请先登录汽水音乐"
        );
        account.set_test_account();
        let epoch = account.signed_in_epoch().unwrap();
        account.set_test_account();
        assert_ne!(account.signed_in_epoch(), Some(epoch));
        assert!(
            account
                .playlist_page(epoch, true, "")
                .unwrap_err()
                .contains("账号已变化")
        );
        account.clear();
        assert_eq!(account.signed_in_epoch(), None);
    }
}
