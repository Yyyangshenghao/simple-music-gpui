//! 账号歌单只读发现；凭据和分页绑定发起时的账号，不写回平台。
use super::catalog::{QQ_LIKED_PLAYLIST_ID, count, qq_playlist_data, qq_playlist_songs, valid_id};
use super::{
    OnlineSource, Providers, Value, client, cookie_map, json, map_track, netease, qq_uin, read_json,
};

const PAGE_SIZE: usize = 100;
const MAX_PLAYLISTS: usize = 2000;

pub struct UserPlaylist {
    pub id: String,
    pub title: String,
    pub creator: String,
    pub cover_url: Option<String>,
    pub count: Option<usize>,
    pub subscribed: bool,
}

/// 专辑 ID 只交给专辑读取入口，不作为歌单 ID 使用。
pub struct UserAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cover_url: Option<String>,
    pub count: Option<usize>,
}

pub struct UserPlaylistPage {
    pub playlists: Vec<UserPlaylist>,
    pub next: Option<UserPlaylistCursor>,
    pub limited: bool,
}

#[derive(Clone)]
pub struct UserPlaylistCursor {
    source: OnlineSource,
    epoch: u64,
    user: String,
    offset: usize,
    collected: bool,
    read: usize,
}

impl Providers {
    /// 参照 Simple Music 的收藏专辑读取；有界分页，每页绑定发起时的账号。
    pub fn user_albums(&self, source: OnlineSource, epoch: u64) -> Result<Vec<UserAlbum>, String> {
        let session = self.session_for(source, epoch)?;
        if session.cookie.is_empty() {
            return Err("请先登录当前平台，再读取收藏专辑".into());
        }
        let user = match source {
            OnlineSource::Netease => netease_uid(&session.cookie)?,
            OnlineSource::Qq => valid_id(&qq_uin(&cookie_map(&session.cookie)))
                .ok_or("QQ Cookie 缺少有效的账号标识")?,
        };
        let page_size = if source == OnlineSource::Qq {
            60
        } else {
            PAGE_SIZE
        };
        let mut albums = Vec::new();
        let mut offset = 0;
        loop {
            self.session_for(source, epoch)?;
            let value = match source {
                OnlineSource::Netease => netease(
                    "/api/album/sublist",
                    json!({"limit": page_size, "offset": offset, "total": true}),
                    &session.cookie,
                )?,
                OnlineSource::Qq => read_json(
                    client()?
                        .get("https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg")
                        .header("Referer", "https://y.qq.com/portal/profile.html")
                        .header("Cookie", &session.cookie)
                        .query(&[
                            ("userid", user.clone()),
                            ("loginUin", user.clone()),
                            ("ct", "20".into()),
                            ("cid", "205360956".into()),
                            ("reqtype", "2".into()),
                            ("sin", offset.to_string()),
                            ("ein", (offset + page_size - 1).to_string()),
                            ("format", "json".into()),
                            ("g_tk", "5381".into()),
                            ("inCharset", "utf8".into()),
                            ("outCharset", "utf-8".into()),
                        ])
                        .send()
                        .map_err(|_| "QQ 收藏专辑请求失败或超时")?,
                )?,
            };
            self.session_for(source, epoch)?;
            let (items, more) = album_items(source, &value)?;
            if items.len() > page_size || (items.is_empty() && more) {
                return Err("收藏专辑分页异常，已停止读取".into());
            }
            if offset + items.len() > MAX_PLAYLISTS
                || (more && offset + items.len() >= MAX_PLAYLISTS)
            {
                return Err("收藏专辑超过 2000 项读取上限".into());
            }
            for item in items {
                let album = map_album(source, item).ok_or("收藏专辑包含无效的专辑资料")?;
                if !albums
                    .iter()
                    .any(|existing: &UserAlbum| existing.id == album.id)
                {
                    albums.push(album);
                }
            }
            if !more {
                return Ok(albums);
            }
            offset += items.len();
        }
    }

    pub fn user_playlists(
        &self,
        source: OnlineSource,
        epoch: u64,
    ) -> Result<UserPlaylistPage, String> {
        let session = self.session_for(source, epoch)?;
        if session.cookie.is_empty() {
            return Err(match source {
                OnlineSource::Netease => "请先在账号面板扫码登录，再读取我的歌单",
                OnlineSource::Qq => "请先在账号面板导入 QQ Cookie，再读取我的歌单",
            }
            .into());
        }
        let user = match source {
            OnlineSource::Netease => netease_uid(&session.cookie)?,
            OnlineSource::Qq => {
                let user = qq_uin(&cookie_map(&session.cookie));
                valid_id(&user).ok_or("QQ Cookie 缺少有效的账号标识")?
            }
        };
        self.next_user_playlist_page(UserPlaylistCursor {
            source,
            epoch,
            user,
            offset: 0,
            collected: false,
            read: 0,
        })
    }

    pub fn next_user_playlist_page(
        &self,
        mut cursor: UserPlaylistCursor,
    ) -> Result<UserPlaylistPage, String> {
        let session = self.session_for(cursor.source, cursor.epoch)?;
        if cursor.read >= MAX_PLAYLISTS {
            return Err("账号歌单已到 2000 项读取上限".into());
        }
        let (items, more) = match cursor.source {
            OnlineSource::Netease => {
                let value = netease(
                    "/api/user/playlist",
                    json!({
                        "uid": cursor.user, "limit": PAGE_SIZE, "offset": cursor.offset, "includeVideo": false
                    }),
                    &session.cookie,
                )?;
                let items = value["playlist"]
                    .as_array()
                    .ok_or("网易云未返回账号歌单，请检查登录状态")?
                    .clone();
                let more = value["more"].as_bool().unwrap_or(items.len() == PAGE_SIZE);
                (items, more)
            }
            OnlineSource::Qq => {
                let endpoint = if cursor.collected {
                    "https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg"
                } else {
                    "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss"
                };
                let value = read_json(
                    client()?
                        .get(endpoint)
                        .header("Referer", "https://y.qq.com/portal/profile.html")
                        .header("Cookie", &session.cookie)
                        .query(&[
                            ("hostuin", cursor.user.clone()),
                            ("userid", cursor.user.clone()),
                            ("loginUin", cursor.user.clone()),
                            ("hostUin", "0".into()),
                            ("sin", cursor.offset.to_string()),
                            ("size", PAGE_SIZE.to_string()),
                            ("ein", (cursor.offset + PAGE_SIZE - 1).to_string()),
                            ("ct", "20".into()),
                            ("cid", "205360956".into()),
                            ("reqtype", "3".into()),
                            ("g_tk", "5381".into()),
                            ("format", "json".into()),
                            ("inCharset", "utf8".into()),
                            ("outCharset", "utf-8".into()),
                            ("notice", "0".into()),
                            ("platform", "yqq.json".into()),
                            ("needNewCode", "0".into()),
                        ])
                        .send()
                        .map_err(|_| "QQ 账号歌单请求失败或超时".to_string())?,
                )?;
                let items = qq_items(&value, cursor.collected)?.to_vec();
                let more = items.len() == PAGE_SIZE;
                (items, more)
            }
        };
        if !self.is_current(cursor.source, cursor.epoch) {
            return Err("账号会话已变化，请重新读取我的歌单".into());
        }
        if items.len() > PAGE_SIZE || (items.is_empty() && more) {
            return Err("账号歌单分页异常，已停止继续读取".into());
        }
        let mut playlists: Vec<_> = items
            .iter()
            .filter_map(|item| map_playlist(cursor.source, item, cursor.collected))
            .collect();
        if cursor.source == OnlineSource::Qq && !cursor.collected {
            fill_qq_liked_cover(&mut playlists, || {
                qq_playlist_data(QQ_LIKED_PLAYLIST_ID, 0, 1, &session.cookie)
            });
            if !self.is_current(cursor.source, cursor.epoch) {
                return Err("账号会话已变化，请重新读取我的歌单".into());
            }
        }
        cursor.read += items.len();
        cursor.offset += items.len();
        let next = more || (cursor.source == OnlineSource::Qq && !cursor.collected);
        if !more && cursor.source == OnlineSource::Qq && !cursor.collected {
            cursor.collected = true;
            cursor.offset = 0;
        }
        let limited = next && cursor.read >= MAX_PLAYLISTS;
        Ok(UserPlaylistPage {
            playlists,
            next: (next && !limited).then_some(cursor),
            limited,
        })
    }
}

fn album_items(source: OnlineSource, value: &Value) -> Result<(&[Value], bool), String> {
    match source {
        OnlineSource::Netease => Ok((
            value["data"]
                .as_array()
                .map(Vec::as_slice)
                .ok_or("网易云未返回收藏专辑列表")?,
            value["hasMore"]
                .as_bool()
                .ok_or("网易云未返回专辑分页状态")?,
        )),
        OnlineSource::Qq => {
            if [&value["code"], &value["subcode"], &value["data"]["code"]]
                .iter()
                .any(|code| !code.is_null() && code.as_i64() != Some(0))
            {
                return Err("QQ 收藏专辑读取被拒绝，请检查登录状态".into());
            }
            let data = &value["data"];
            let more = data["has_more"]
                .as_bool()
                .or_else(|| count(&data["has_more"]).map(|n| n > 0))
                .ok_or("QQ 未返回专辑分页状态")?;
            Ok((
                data["albumlist"]
                    .as_array()
                    .map(Vec::as_slice)
                    .ok_or("QQ 未返回收藏专辑列表")?,
                more,
            ))
        }
    }
}

pub(super) fn valid_album_mid(raw: &str) -> Option<String> {
    ((1..=128).contains(&raw.len()) && raw.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| raw.to_string())
}

pub(super) fn map_album(source: OnlineSource, item: &Value) -> Option<UserAlbum> {
    let (id, title, artist, cover_url, count) = match source {
        OnlineSource::Netease => (
            valid_id(&super::id_text(&item["id"])?)?,
            item["name"].as_str()?,
            item["artists"]
                .as_array()
                .map(|artists| {
                    artists
                        .iter()
                        .filter_map(|artist| artist["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default(),
            super::playlist_cover_url(source, item),
            count(&item["size"]),
        ),
        OnlineSource::Qq => {
            let id = valid_album_mid(item["albummid"].as_str()?)?;
            let cover_url = Some(format!(
                "https://y.gtimg.cn/music/photo_new/T002R300x300M000{id}.jpg"
            ));
            (
                id,
                item["albumname"].as_str()?,
                item["singername"].as_str().unwrap_or_default().into(),
                cover_url,
                count(&item["songnum"]),
            )
        }
    };
    if title.trim().is_empty() {
        return None;
    }
    Some(UserAlbum {
        id,
        title: title.into(),
        artist,
        cover_url,
        count,
    })
}

pub(super) fn netease_uid(cookie: &str) -> Result<String, String> {
    let value = netease("/api/nuser/account/get", json!({}), cookie)?;
    super::id_text(&value["profile"]["userId"])
        .and_then(|id| valid_id(&id))
        .ok_or_else(|| "网易云登录已失效或未返回账号资料，请重新登录".into())
}

fn qq_items(value: &Value, collected: bool) -> Result<&[Value], String> {
    if [&value["code"], &value["subcode"], &value["data"]["code"]]
        .iter()
        .any(|code| !code.is_null() && code.as_i64() != Some(0))
    {
        return Err("QQ 账号歌单读取被拒绝，请重新导入 Cookie；私密歌单需有效登录".into());
    }
    value["data"][if collected { "cdlist" } else { "disslist" }]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "QQ 未返回账号歌单列表，请检查登录状态".into())
}

pub(super) fn map_playlist(
    source: OnlineSource,
    item: &Value,
    collected: bool,
) -> Option<UserPlaylist> {
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| item[*key].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let (id, title, creator, count, subscribed) = match source {
        OnlineSource::Netease => (
            valid_id(&super::id_text(&item["id"])?)?,
            text(&["name"]),
            item["creator"]["nickname"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            count(&item["trackCount"]),
            item["subscribed"].as_bool().unwrap_or(false),
        ),
        OnlineSource::Qq => {
            let liked = !collected && super::id_text(&item["dirid"]).as_deref() == Some("201");
            let id = if liked {
                QQ_LIKED_PLAYLIST_ID.into()
            } else {
                ["dissid", "tid", "diss_id", "id"]
                    .iter()
                    .find_map(|key| super::id_text(&item[*key]).and_then(|id| valid_id(&id)))?
            };
            (
                id,
                text(&["diss_name", "dissname", "name", "title"]),
                text(&["hostname", "nick", "nickname"]),
                ["song_cnt", "songnum", "total_song_num", "song_count"]
                    .iter()
                    .find_map(|key| count(&item[*key])),
                collected,
            )
        }
    };
    if title.trim().is_empty() {
        return None;
    }
    Some(UserPlaylist {
        id,
        title,
        creator,
        cover_url: super::playlist_cover_url(source, item),
        count,
        subscribed,
    })
}

fn fill_qq_liked_cover(
    playlists: &mut [UserPlaylist],
    fetch: impl FnOnce() -> Result<Value, String>,
) {
    let Some(liked) = playlists
        .iter_mut()
        .find(|playlist| playlist.id == QQ_LIKED_PLAYLIST_ID && playlist.cover_url.is_none())
    else {
        return;
    };
    let Ok(data) = fetch() else {
        return;
    };
    let source = OnlineSource::Qq;
    liked.cover_url = super::playlist_cover_url(source, &data["dirinfo"]).or_else(|| {
        let song = qq_playlist_songs(&data, 1).ok()?.first()?;
        map_track(source, song)?.cover_url
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collected_albums_keep_album_identity_and_sanitize_covers() {
        let album = map_album(
            OnlineSource::Netease,
            &json!({
                "id":123,"name":"专辑","size":2,"artists":[{"name":"甲"},{"name":"乙"}],
                "picUrl":"http://p3.music.126.net/album.jpg?token=private"
            }),
        )
        .unwrap();
        assert_eq!(album.id, "123");
        assert_eq!(album.artist, "甲 / 乙");
        assert_eq!(album.count, Some(2));
        assert_eq!(
            album.cover_url.as_deref(),
            Some("https://p3.music.126.net/album.jpg")
        );
        let album = map_album(
            OnlineSource::Qq,
            &json!({"albummid":"001albumMID", "albumname":"QQ 专辑","songnum":4}),
        )
        .unwrap();
        assert_eq!(album.id, "001albumMID");
        assert_eq!(album.count, Some(4));
        assert!(
            map_album(
                OnlineSource::Qq,
                &json!({"albummid":"../path", "albumname":"危险 ID"})
            )
            .is_none()
        );
        assert!(
            map_album(
                OnlineSource::Netease,
                &json!({"id":"001albumMID", "name":"错误来源"})
            )
            .is_none()
        );
    }

    #[test]
    fn albums_distinguish_empty_lists_from_denied_or_malformed_responses() {
        assert!(
            album_items(OnlineSource::Netease, &json!({"data":[],"hasMore":false}))
                .unwrap()
                .0
                .is_empty()
        );
        assert!(album_items(OnlineSource::Netease, &json!({"data":[]})).is_err());
        assert!(
            album_items(
                OnlineSource::Qq,
                &json!({"code":1000,"data":{"albumlist":[],"has_more":0}})
            )
            .is_err()
        );
        assert!(
            album_items(
                OnlineSource::Qq,
                &json!({"code":0,"data":{"albumlist":[],"has_more":0}})
            )
            .unwrap()
            .0
            .is_empty()
        );
        assert!(album_items(OnlineSource::Qq, &json!({"code":0,"data":{"has_more":0}})).is_err());
        let providers = Providers::default();
        assert!(providers.user_albums(OnlineSource::Netease, 0).is_err());
        assert!(providers.user_albums(OnlineSource::Qq, 0).is_err());
    }

    #[test]
    fn account_lists_preserve_private_playlists_and_distinguish_qq_liked() {
        let private = map_playlist(
            OnlineSource::Netease,
            &json!({"id": 123, "name": "私密歌单", "privacy": 10, "trackCount": 120}),
            false,
        )
        .unwrap();
        assert_eq!(private.id, "123");
        assert_eq!(private.count, Some(120));
        let liked = map_playlist(
            OnlineSource::Qq,
            &json!({"dirid": 201, "dissid": "777", "diss_name": "我喜欢"}),
            false,
        )
        .unwrap();
        assert_eq!(liked.id, "qq-liked:201");
        let collected = map_playlist(
            OnlineSource::Qq,
            &json!({"dirid": 201, "dissid": "777", "dissname": "收藏歌单"}),
            true,
        )
        .unwrap();
        assert_eq!(collected.id, "777");
        assert!(collected.subscribed);
        assert!(
            map_playlist(
                OnlineSource::Qq,
                &json!({"dirid": 202, "diss_name": "只有目录号"}),
                false
            )
            .is_none()
        );
    }

    #[test]
    fn account_playlist_covers_use_provider_fields_and_skip_invalid_candidates() {
        let netease = map_playlist(
            OnlineSource::Netease,
            &json!({"id":123,"name":"歌单","coverImgUrl":"http://p3.music.126.net/playlist.jpg?token=private"}),
            false,
        ).unwrap();
        assert_eq!(
            netease.cover_url.as_deref(),
            Some("https://p3.music.126.net/playlist.jpg")
        );
        for key in ["diss_cover", "logo", "picurl", "cover"] {
            let mut item = json!({"dissid":"123","diss_name":"歌单","diss_cover":"?n=1"});
            item[key] = json!("//qpic.y.qq.com/music_cover/abc/300?n=1");
            let qq = map_playlist(OnlineSource::Qq, &item, true).unwrap();
            assert_eq!(
                qq.cover_url.as_deref(),
                Some("https://qpic.y.qq.com/music_cover/abc/300")
            );
        }
        let missing = map_playlist(
            OnlineSource::Qq,
            &json!({"dissid":"123","diss_name":"缺图","logo":"https://127.0.0.1/cover.jpg"}),
            false,
        )
        .unwrap();
        assert!(missing.cover_url.is_none());
    }

    #[test]
    fn qq_liked_cover_preserves_list_art_then_prefers_detail_art_to_the_first_track() {
        let liked = |cover| {
            map_playlist(
                OnlineSource::Qq,
                &json!({"dirid": 201, "diss_name":"我喜欢", "logo": cover}),
                false,
            )
            .unwrap()
        };
        let mut existing = [liked("https://qpic.y.qq.com/list.jpg")];
        fill_qq_liked_cover(&mut existing, || panic!("已有封面时不请求详情"));
        let song =
            json!({"track_info": {"mid": "001abcd", "name": "首曲", "album": {"mid": "002abcd"}}});
        let mut missing = [liked("?n=1")];
        fill_qq_liked_cover(&mut missing, || {
            Ok(json!({"dirinfo": {"logo": "//qpic.y.qq.com/detail.jpg?n=1"}, "songlist": [song]}))
        });
        assert_eq!(
            missing[0].cover_url.as_deref(),
            Some("https://qpic.y.qq.com/detail.jpg")
        );
        let mut missing = [liked("?n=1")];
        fill_qq_liked_cover(&mut missing, || {
            Ok(json!({"dirinfo": {"logo": "//qpic.y.qq.com/detail.jpg?n=1"}}))
        });
        assert_eq!(
            missing[0].cover_url.as_deref(),
            Some("https://qpic.y.qq.com/detail.jpg")
        );
        let mut missing = [liked("?n=1")];
        fill_qq_liked_cover(&mut missing, || {
            Ok(json!({"dirinfo": {"logo": "https://example.com/cover.jpg"}, "songlist": [song]}))
        });
        assert_eq!(
            missing[0].cover_url.as_deref(),
            Some("https://y.gtimg.cn/music/photo_new/T002R300x300M000002abcd.jpg")
        );
        let mut missing = [liked("?n=1")];
        fill_qq_liked_cover(&mut missing, || Err("详情暂不可用".into()));
        fill_qq_liked_cover(&mut missing, || Ok(json!({"dirinfo": {}, "songlist": []})));
        assert!(missing[0].cover_url.is_none());
        assert_eq!(missing[0].id, QQ_LIKED_PLAYLIST_ID);
    }

    #[test]
    fn expired_or_missing_account_lists_are_not_empty_successes() {
        assert!(qq_items(&json!({"code": 1000, "data": {"disslist": []}}), false).is_err());
        assert!(qq_items(&json!({"code": 0, "data": {}}), true).is_err());
        assert!(
            qq_items(&json!({"code": 0, "data": {"cdlist": []}}), true)
                .unwrap()
                .is_empty()
        );
        let providers = Providers::default();
        assert!(providers.user_playlists(OnlineSource::Netease, 0).is_err());
        assert!(providers.user_playlists(OnlineSource::Qq, 1).is_err());
    }
}
