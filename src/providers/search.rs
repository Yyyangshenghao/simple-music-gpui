//! 搜索页的平台热搜词与歌单/专辑/歌手搜索。热搜只作快捷填词，不携带账号凭据，失败不影响登录态。
//! 卡片结果只保留进入详情所需的来源内 ID：歌单 ID、专辑 ID 与歌手 ID 互不混用。
use super::account::valid_album_mid;
use super::catalog::{count, valid_id};
use super::{
    OnlineSource, PlaylistPage, Providers, SEARCH_QUERY_MAX_CHARS, Value, id_text, json, map_track,
    netease, normalize_cover_url, playlist_cover_url, qq_request, qq_search,
};

/// 每类卡片结果最多保留的条数，与单曲搜索一致。
const CARD_LIMIT: usize = 30;
/// 歌手详情读取的热门歌曲数。
const ARTIST_SONGS: usize = 50;
/// 卡片搜索最多翻到的页数；更深的结果请修改关键词。
pub const CARD_MAX_PAGES: usize = 10;
/// 歌手专辑最多读取的条数。
const ARTIST_ALBUM_MAX: usize = 1000;

/// 搜索页的结果分类；单曲走曲目列表，其余三类为封面卡。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchKind {
    #[default]
    Songs,
    Playlists,
    Albums,
    Artists,
}

impl SearchKind {
    pub const ALL: [Self; 4] = [Self::Songs, Self::Playlists, Self::Albums, Self::Artists];

    pub fn label(self) -> &'static str {
        match self {
            Self::Songs => "歌曲",
            Self::Playlists => "歌单",
            Self::Albums => "专辑",
            Self::Artists => "歌手",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    /// 数量单位，用于页头“N 个歌单”。
    pub fn unit(self) -> &'static str {
        match self {
            Self::Songs => "首",
            Self::Playlists | Self::Albums => "张",
            Self::Artists => "位",
        }
    }
}

/// 一页卡片结果；`more` 表示平台声明还有下一页。
#[derive(Debug, Default, PartialEq)]
pub struct CardPage {
    pub cards: Vec<SearchCard>,
    pub more: bool,
}

/// 歌单、专辑或歌手的一条搜索结果；`id` 只在对应来源与分类的详情入口使用。
#[derive(Clone, Debug, PartialEq)]
pub struct SearchCard {
    pub id: String,
    pub title: String,
    /// 歌单为创建者，专辑与歌手为歌手名或作品数说明。
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub count: Option<usize>,
}

/// 每个平台最多展示的热搜词数。
const HOT_LIMIT: usize = 10;

impl Providers {
    pub fn hot_keywords(&self, source: OnlineSource) -> Result<Vec<String>, String> {
        match source {
            OnlineSource::Netease => {
                parse_netease_hot(&netease("/api/hotsearchlist/get", json!({}), "")?)
            }
            OnlineSource::Qq => parse_qq_hot(&qq_request(
                &json!({
                    "comm": {"ct": 24, "cv": 0, "format": "json", "uin": "0"},
                    "hotkeys": {
                        "module": "music.musicsearch.HotkeyService",
                        "method": "GetHotkeyForQQMusicMobile",
                        "param": {"search_id": super::milliseconds().to_string()},
                    },
                }),
                "",
            )?),
        }
    }
}

impl Providers {
    /// 搜索歌单、专辑或歌手，`page` 从 0 开始、每页 30 条。结果绑定发起时的账号 epoch，账号变化即丢弃。
    pub fn search_cards(
        &self,
        source: OnlineSource,
        kind: SearchKind,
        query: &str,
        page: usize,
        expected_epoch: u64,
    ) -> Result<CardPage, String> {
        if page >= CARD_MAX_PAGES {
            return Err(format!("最多显示前 {} 条结果", CARD_MAX_PAGES * CARD_LIMIT));
        }
        let query = query.trim();
        if query.is_empty() || query.chars().count() > SEARCH_QUERY_MAX_CHARS {
            return Err(format!("请输入 1～{SEARCH_QUERY_MAX_CHARS} 个字符的关键词"));
        }
        let session = self.session_for(source, expected_epoch)?;
        let still_current = || self.is_current(source, session.epoch);
        let cards = match source {
            OnlineSource::Netease => {
                let kind_code = match kind {
                    SearchKind::Songs => return Err("单曲请使用曲目搜索".into()),
                    SearchKind::Albums => 10,
                    SearchKind::Artists => 100,
                    SearchKind::Playlists => 1000,
                };
                let offset = page * CARD_LIMIT;
                let value = netease(
                    "/api/cloudsearch/pc",
                    json!({"s": query, "type": kind_code, "limit": CARD_LIMIT, "offset": offset, "total": true}),
                    &session.cookie,
                )?;
                let cards = parse_netease_cards(kind, &value);
                let total_key = match kind {
                    SearchKind::Albums => "albumCount",
                    SearchKind::Artists => "artistCount",
                    _ => "playlistCount",
                };
                let more = !cards.is_empty()
                    && count(&value["result"][total_key])
                        .is_some_and(|total| offset + CARD_LIMIT < total);
                CardPage { cards, more }
            }
            OnlineSource::Qq => {
                let search_type = match kind {
                    SearchKind::Songs => return Err("单曲请使用曲目搜索".into()),
                    SearchKind::Artists => 1,
                    SearchKind::Albums => 2,
                    SearchKind::Playlists => 3,
                };
                let value = qq_search(search_type, query, page + 1, &still_current)?;
                let cards = parse_qq_cards(kind, &value);
                let meta = &value[super::QQ_SEARCH_MODULE]["data"]["meta"];
                let more = !cards.is_empty()
                    && count(&meta["nextpage"]).is_some_and(|next| next > page + 1);
                CardPage { cards, more }
            }
        };
        if !still_current() {
            return Err("账号会话已变化，请重新搜索".into());
        }
        Ok(CardPage {
            more: cards.more && page + 1 < CARD_MAX_PAGES,
            cards: cards.cards,
        })
    }

    /// 歌手的专辑，按 `offset` 分页、每页 30 张；ID 只交给专辑入口。
    pub fn artist_albums(
        &self,
        source: OnlineSource,
        id: &str,
        offset: usize,
        epoch: u64,
    ) -> Result<CardPage, String> {
        if offset >= ARTIST_ALBUM_MAX {
            return Err(format!("最多显示前 {ARTIST_ALBUM_MAX} 张专辑"));
        }
        let session = self.session_for(source, epoch)?;
        let page = match source {
            OnlineSource::Netease => {
                let id = source.artist_id(id).ok_or("网易云歌手 ID 无效")?;
                let value = netease(
                    &format!("/api/artist/albums/{id}"),
                    json!({"limit": CARD_LIMIT, "offset": offset, "total": true}),
                    &session.cookie,
                )?;
                parse_netease_artist_albums(&value)?
            }
            OnlineSource::Qq => {
                let id = source.artist_id(id).ok_or("QQ 歌手 MID 无效")?;
                let value = qq_request(
                    &json!({
                        "comm": {"ct": 24, "cv": 0},
                        "albums": {"module": "music.musichallAlbum.AlbumListServer", "method": "GetAlbumList",
                            "param": {"singerMid": id, "order": 0, "begin": offset, "num": CARD_LIMIT, "songNumTag": 0, "singerID": 0}}
                    }),
                    &session.cookie,
                )?;
                parse_qq_artist_albums(offset, &value)?
            }
        };
        self.session_for(source, epoch)?;
        Ok(CardPage {
            more: page.more && offset + CARD_LIMIT < ARTIST_ALBUM_MAX,
            cards: page.cards,
        })
    }

    /// 歌手详情：热门歌曲（最多 50 首），以歌单页形状返回，复用详情视图与播放全部。
    pub fn open_artist(
        &self,
        source: OnlineSource,
        id: &str,
        epoch: u64,
    ) -> Result<PlaylistPage, String> {
        let session = self.session_for(source, epoch)?;
        let page = match source {
            OnlineSource::Netease => {
                let id = source.artist_id(id).ok_or("网易云歌手 ID 无效")?;
                let value = netease(&format!("/api/artist/{id}"), json!({}), &session.cookie)?;
                parse_netease_artist(&value)?
            }
            OnlineSource::Qq => {
                let id = source.artist_id(id).ok_or("QQ 歌手 MID 无效")?;
                let value = qq_request(
                    &json!({
                        "comm": {"ct": 24, "cv": 0},
                        "songs": {"module": "musichall.song_list_server", "method": "GetSingerSongList",
                            "param": {"singerMid": id, "begin": 0, "num": ARTIST_SONGS, "order": 1}}
                    }),
                    &session.cookie,
                )?;
                parse_qq_artist(&id, &value)?
            }
        };
        self.session_for(source, epoch)?;
        Ok(page)
    }
}

fn names(list: &Value) -> String {
    list.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["name"].as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default()
}

fn card(
    id: Option<String>,
    title: Option<&str>,
    subtitle: String,
    cover_url: Option<String>,
    count: Option<usize>,
) -> Option<SearchCard> {
    let title = title?.trim();
    if title.is_empty() {
        return None;
    }
    Some(SearchCard {
        id: id?,
        title: title.into(),
        subtitle,
        cover_url,
        count,
    })
}

/// 去掉重复 ID 并截断；不同 ID 的同名结果保留。
fn collect(cards: impl Iterator<Item = Option<SearchCard>>) -> Vec<SearchCard> {
    let mut result: Vec<SearchCard> = Vec::new();
    for card in cards.flatten() {
        if !result.iter().any(|existing| existing.id == card.id) {
            result.push(card);
        }
        if result.len() == CARD_LIMIT {
            break;
        }
    }
    result
}

fn artist_subtitle(songs: Option<usize>, albums: Option<usize>) -> String {
    match (songs, albums) {
        (Some(songs), Some(albums)) => format!("{songs} 首歌曲 · {albums} 张专辑"),
        (Some(songs), None) => format!("{songs} 首歌曲"),
        (None, Some(albums)) => format!("{albums} 张专辑"),
        (None, None) => "歌手".into(),
    }
}

fn parse_netease_cards(kind: SearchKind, value: &Value) -> Vec<SearchCard> {
    let source = OnlineSource::Netease;
    let key = match kind {
        SearchKind::Playlists => "playlists",
        SearchKind::Albums => "albums",
        SearchKind::Artists => "artists",
        SearchKind::Songs => return Vec::new(),
    };
    let items = value["result"][key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    collect(items.iter().map(|item| {
        let id = id_text(&item["id"]).and_then(|id| valid_id(&id));
        match kind {
            SearchKind::Playlists => card(
                id,
                item["name"].as_str(),
                item["creator"]["nickname"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                playlist_cover_url(source, item),
                count(&item["trackCount"]),
            ),
            SearchKind::Albums => netease_album_card(item, None),
            _ => card(
                id,
                item["name"].as_str(),
                artist_subtitle(count(&item["musicSize"]), count(&item["albumSize"])),
                ["picUrl", "img1v1Url"].iter().find_map(|key| {
                    item[*key]
                        .as_str()
                        .and_then(|raw| normalize_cover_url(raw, source))
                }),
                None,
            ),
        }
    }))
}

/// 网易专辑卡；`subtitle` 为空时用歌手名。
fn netease_album_card(item: &Value, subtitle: Option<String>) -> Option<SearchCard> {
    let source = OnlineSource::Netease;
    let subtitle = subtitle.unwrap_or_else(|| {
        let artists = names(&item["artists"]);
        if artists.is_empty() {
            item["artist"]["name"].as_str().unwrap_or_default().into()
        } else {
            artists
        }
    });
    card(
        id_text(&item["id"]).and_then(|id| valid_id(&id)),
        item["name"].as_str(),
        subtitle,
        playlist_cover_url(source, item),
        count(&item["size"]),
    )
}

/// 毫秒时间戳的公历年份（北京时间：网易的发行时间多为当地零点）；只用于专辑卡的发行年。
fn year_of_millis(millis: i64) -> Option<i64> {
    let days = millis.checked_add(8 * 3_600_000)?.div_euclid(86_400_000);
    // Howard Hinnant 的 civil_from_days。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (1900..=2200).contains(&year).then_some(year)
}

fn parse_netease_artist_albums(value: &Value) -> Result<CardPage, String> {
    let items = value["hotAlbums"]
        .as_array()
        .ok_or("网易云未返回歌手专辑")?;
    let cards = collect(items.iter().map(|item| {
        let year = item["publishTime"].as_i64().and_then(year_of_millis);
        netease_album_card(
            item,
            Some(year.map(|year| year.to_string()).unwrap_or_default()),
        )
    }));
    Ok(CardPage {
        more: !cards.is_empty() && value["more"].as_bool().unwrap_or(false),
        cards,
    })
}

fn parse_qq_artist_albums(offset: usize, value: &Value) -> Result<CardPage, String> {
    let block = &value["albums"];
    if value["code"].as_i64().unwrap_or(0) != 0 || block["code"].as_i64() != Some(0) {
        return Err("QQ 歌手专辑读取失败，请稍后重试".into());
    }
    let items = block["data"]["albumList"]
        .as_array()
        .ok_or("QQ 未返回歌手专辑")?;
    let cards = collect(items.iter().map(|item| {
        let id = item["albumMid"].as_str().and_then(valid_album_mid);
        let cover = id
            .as_ref()
            .map(|id| format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{id}.jpg"));
        let year = item["publishDate"]
            .as_str()
            .and_then(|date| date.get(..4))
            .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()));
        let subtitle = match (
            year,
            item["albumType"].as_str().filter(|kind| !kind.is_empty()),
        ) {
            (Some(year), Some(kind)) => format!("{year} · {kind}"),
            (Some(year), None) => year.into(),
            (None, Some(kind)) => kind.into(),
            (None, None) => String::new(),
        };
        // QQ 的 totalNum 常为 0，不当作曲目数。
        card(id, item["albumName"].as_str(), subtitle, cover, None)
    }));
    let total = count(&block["data"]["total"]);
    Ok(CardPage {
        more: !items.is_empty() && total.is_some_and(|total| offset + items.len() < total),
        cards,
    })
}

fn parse_qq_cards(kind: SearchKind, value: &Value) -> Vec<SearchCard> {
    let source = OnlineSource::Qq;
    let body = &value[super::QQ_SEARCH_MODULE]["data"]["body"];
    let key = match kind {
        SearchKind::Playlists => "songlist",
        SearchKind::Albums => "album",
        SearchKind::Artists => "singer",
        SearchKind::Songs => return Vec::new(),
    };
    let items = body[key]["list"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    collect(items.iter().map(|item| {
        match kind {
            SearchKind::Playlists => card(
                id_text(&item["dissid"]).and_then(|id| valid_id(&id)),
                item["dissname"].as_str(),
                item["creator"]["name"].as_str().unwrap_or_default().into(),
                item["imgurl"]
                    .as_str()
                    .and_then(|raw| normalize_cover_url(raw, source)),
                count(&item["song_count"]),
            ),
            SearchKind::Albums => {
                let id = item["albumMID"].as_str().and_then(valid_album_mid);
                let cover = id.as_ref().map(|id| {
                    format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{id}.jpg")
                });
                let artists = names(&item["singer_list"]);
                card(
                    id,
                    item["albumName"].as_str(),
                    if artists.is_empty() {
                        item["singerName"].as_str().unwrap_or_default().into()
                    } else {
                        artists
                    },
                    cover,
                    count(&item["song_count"]),
                )
            }
            _ => {
                let id = item["singerMID"].as_str().and_then(valid_album_mid);
                let cover = id.as_ref().map(|id| {
                    format!("https://y.gtimg.cn/music/photo_new/T001R300x300M000{id}.jpg")
                });
                card(
                    id,
                    item["singerName"].as_str(),
                    artist_subtitle(count(&item["songNum"]), count(&item["albumNum"])),
                    cover,
                    None,
                )
            }
        }
    }))
}

fn artist_page(
    title: String,
    cover_url: Option<String>,
    raw_songs: &[Value],
    source: OnlineSource,
) -> PlaylistPage {
    let raw_songs = &raw_songs[..raw_songs.len().min(ARTIST_SONGS)];
    let tracks: Vec<_> = raw_songs
        .iter()
        .filter_map(|song| map_track(source, song))
        .collect();
    PlaylistPage {
        title,
        creator: "热门歌曲".into(),
        cover_url,
        total: Some(raw_songs.len()),
        loaded: raw_songs.len(),
        skipped: raw_songs.len() - tracks.len(),
        limited: false,
        tracks,
        next: None,
    }
}

fn parse_netease_artist(value: &Value) -> Result<PlaylistPage, String> {
    let artist = &value["artist"];
    let title = artist["name"].as_str().ok_or("网易云未返回歌手资料")?;
    let songs = value["hotSongs"]
        .as_array()
        .ok_or("网易云未返回歌手热门歌曲")?;
    let cover = ["picUrl", "img1v1Url"].iter().find_map(|key| {
        artist[*key]
            .as_str()
            .and_then(|raw| normalize_cover_url(raw, OnlineSource::Netease))
    });
    Ok(artist_page(
        title.into(),
        cover,
        songs,
        OnlineSource::Netease,
    ))
}

fn parse_qq_artist(mid: &str, value: &Value) -> Result<PlaylistPage, String> {
    let block = &value["songs"];
    if value["code"].as_i64().unwrap_or(0) != 0 || block["code"].as_i64() != Some(0) {
        return Err("QQ 歌手歌曲读取失败，请稍后重试".into());
    }
    let songs = block["data"]["songList"]
        .as_array()
        .ok_or("QQ 未返回歌手歌曲")?;
    // 歌手名取自歌曲里与该 MID 相符的署名，避免把合唱者当成本人。
    let title = songs
        .iter()
        .filter_map(|song| song["songInfo"]["singer"].as_array())
        .flatten()
        .find(|singer| singer["mid"].as_str() == Some(mid))
        .and_then(|singer| singer["name"].as_str())
        .unwrap_or("QQ 歌手")
        .to_string();
    let cover = Some(format!(
        "https://y.gtimg.cn/music/photo_new/T001R300x300M000{mid}.jpg"
    ));
    Ok(artist_page(title, cover, songs, OnlineSource::Qq))
}

fn unique(words: impl Iterator<Item = String>) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for word in words {
        let word = word.trim();
        if !word.is_empty() && !result.iter().any(|existing| existing == word) {
            result.push(word.to_string());
        }
        if result.len() == HOT_LIMIT {
            break;
        }
    }
    result
}

fn parse_netease_hot(value: &Value) -> Result<Vec<String>, String> {
    let items = value["data"].as_array().ok_or("网易云热搜未返回列表")?;
    Ok(unique(items.iter().filter_map(|item| {
        item["searchWord"].as_str().map(str::to_string)
    })))
}

fn parse_qq_hot(value: &Value) -> Result<Vec<String>, String> {
    let block = &value["hotkeys"];
    if value["code"].as_i64().unwrap_or(0) != 0
        || block.is_null()
        || block["code"].as_i64().unwrap_or(0) != 0
        || block["data"]["ret_code"].as_i64().unwrap_or(0) != 0
    {
        return Err("QQ 热搜读取失败，请稍后重试".into());
    }
    let items = block["data"]["vec_hotkey"]
        .as_array()
        .ok_or("QQ 热搜未返回列表")?;
    Ok(unique(items.iter().filter_map(|item| {
        item["query"].as_str().map(str::to_string)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_keywords_trim_dedupe_and_limit() {
        let mut data: Vec<Value> = (0..12)
            .map(|index| json!({"searchWord": format!(" 词{index} ")}))
            .collect();
        data.insert(1, json!({"searchWord": "词0"}));
        data.insert(2, json!({"searchWord": "  "}));
        data.insert(3, json!({"other": 1}));
        let words = parse_netease_hot(&json!({"code": 200, "data": data})).unwrap();
        assert_eq!(words.len(), HOT_LIMIT);
        assert_eq!(words[0], "词0");
        assert_eq!(words[1], "词1");
        assert!(parse_netease_hot(&json!({"code": 200})).is_err());

        let qq = json!({"code": 0, "hotkeys": {"code": 0, "data": {"ret_code": 0,
            "vec_hotkey": [{"query": "晴天"}, {"query": "晴天"}, {"title": "无 query"}, {"query": "稻香"}]}}});
        assert_eq!(parse_qq_hot(&qq).unwrap(), ["晴天", "稻香"]);
        let failed = json!({"code": 0, "hotkeys": {"code": 0, "data": {"ret_code": 1}}});
        assert!(parse_qq_hot(&failed).is_err());
        assert!(parse_qq_hot(&json!({"code": 0})).is_err());
    }

    #[test]
    fn netease_cards_keep_source_ids_and_sanitize_covers() {
        let value = json!({"result": {"playlists": [
            {"id": 6792103822u64, "name": "精选", "coverImgUrl": "http://p1.music.126.net/a.jpg?param=1",
                "creator": {"nickname": "某人"}, "trackCount": 145},
            {"id": 6792103822u64, "name": "重复"},
            {"id": "../1", "name": "非法 ID"},
            {"id": 7, "name": "  ", "trackCount": 1},
            {"id": 8, "name": "外站封面", "coverImgUrl": "https://evil.test/a.jpg"},
        ]}});
        let cards = parse_netease_cards(SearchKind::Playlists, &value);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].id, "6792103822");
        assert_eq!(cards[0].subtitle, "某人");
        assert_eq!(cards[0].count, Some(145));
        assert_eq!(
            cards[0].cover_url.as_deref(),
            Some("https://p1.music.126.net/a.jpg")
        );
        assert_eq!(cards[1].cover_url, None);

        let albums = json!({"result": {"albums": [{"id": 18909, "name": "拍档", "size": 13,
            "picUrl": "https://p4.music.126.net/b.jpg", "artist": {"name": "甲"},
            "artists": [{"name": "甲"}, {"name": "乙"}]}]}});
        let album = &parse_netease_cards(SearchKind::Albums, &albums)[0];
        assert_eq!(
            (album.id.as_str(), album.subtitle.as_str()),
            ("18909", "甲 / 乙")
        );

        let artists = json!({"result": {"artists": [{"id": 6452, "name": "周杰伦",
            "picUrl": "https://p3.music.126.net/c.jpg", "musicSize": 591, "albumSize": 46}]}});
        let artist = &parse_netease_cards(SearchKind::Artists, &artists)[0];
        assert_eq!(artist.subtitle, "591 首歌曲 · 46 张专辑");
        assert!(parse_netease_cards(SearchKind::Albums, &json!({"result": {}})).is_empty());
    }

    #[test]
    fn qq_cards_validate_mids_and_build_platform_covers() {
        let body = |key: &str, list: Value| json!({(super::super::QQ_SEARCH_MODULE): {"code": 0, "data": {"body": {(key): {"list": list}}}}});
        let albums = body(
            "album",
            json!([
                {"albumMID": "0041WVfh2vtlJE", "albumName": "太阳之子", "singerName": "周杰伦", "song_count": 13},
                {"albumMID": "../x", "albumName": "非法"},
            ]),
        );
        let cards = parse_qq_cards(SearchKind::Albums, &albums);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].subtitle, "周杰伦");
        assert_eq!(
            cards[0].cover_url.as_deref(),
            Some("https://y.gtimg.cn/music/photo_new/T002R300x300M0000041WVfh2vtlJE.jpg")
        );
        let lists = body(
            "songlist",
            json!([{"dissid": "7039749142", "dissname": "歌单",
            "imgurl": "http://qpic.y.qq.com/music_cover/abc/300?n=1", "creator": {"name": "作者"}, "song_count": 99}]),
        );
        let list = &parse_qq_cards(SearchKind::Playlists, &lists)[0];
        assert_eq!(list.id, "7039749142");
        assert_eq!(
            list.cover_url.as_deref(),
            Some("https://qpic.y.qq.com/music_cover/abc/300")
        );
        let singers = body(
            "singer",
            json!([{"singerMID": "0025NhlN2yWrP4", "singerName": "周杰伦", "songNum": 1012, "albumNum": 43}]),
        );
        let singer = &parse_qq_cards(SearchKind::Artists, &singers)[0];
        assert_eq!(singer.subtitle, "1012 首歌曲 · 43 张专辑");
        assert!(
            singer
                .cover_url
                .as_deref()
                .unwrap()
                .contains("T001R300x300M0000025NhlN2yWrP4")
        );
    }

    #[test]
    fn artist_pages_name_the_artist_and_count_unmapped_songs() {
        let page = parse_netease_artist(&json!({"code": 200, "artist": {"name": "甲", "picUrl": "https://p3.music.126.net/a.jpg"},
            "hotSongs": [{"id": 1, "name": "歌", "ar": [{"name": "甲"}], "dt": 1000}, {"name": "无 ID"}]})).unwrap();
        assert_eq!(page.title, "甲");
        assert_eq!((page.loaded, page.tracks.len(), page.skipped), (2, 1, 1));
        assert!(page.next.is_none());
        assert!(parse_netease_artist(&json!({"code": 200})).is_err());

        let qq = json!({"code": 0, "songs": {"code": 0, "data": {"songList": [
            {"songInfo": {"mid": "0039MnYb0qxYhV", "name": "晴天", "interval": 269,
                "singer": [{"mid": "other", "name": "合唱"}, {"mid": "0025NhlN2yWrP4", "name": "周杰伦"}],
                "album": {"mid": "000MkMni19ClKG"}}}]}}});
        let page = parse_qq_artist("0025NhlN2yWrP4", &qq).unwrap();
        assert_eq!(page.title, "周杰伦");
        assert_eq!(page.tracks.len(), 1);
        assert!(parse_qq_artist("x", &json!({"code": 0, "songs": {"code": 1}})).is_err());
    }

    #[test]
    fn artist_album_pages_report_more_and_years() {
        assert_eq!(year_of_millis(1_774_409_488_576), Some(2026));
        assert_eq!(year_of_millis(1_019_750_400_000), Some(2002));
        assert_eq!(year_of_millis(0), Some(1970));
        assert_eq!(
            year_of_millis(1_577_808_000_000),
            Some(2020),
            "北京时间元旦零点"
        );
        assert_eq!(year_of_millis(-99_999_999_999_999), None);
        let page = parse_netease_artist_albums(&json!({"code": 200, "more": true, "hotAlbums": [
            {"id": 1, "name": "甲", "publishTime": 1_774_409_488_576i64, "size": 10}]}))
        .unwrap();
        assert!(page.more);
        assert_eq!(
            (page.cards[0].subtitle.as_str(), page.cards[0].count),
            ("2026", Some(10))
        );
        assert!(parse_netease_artist_albums(&json!({"code": 200})).is_err());
        let empty =
            parse_netease_artist_albums(&json!({"code": 200, "more": true, "hotAlbums": []}))
                .unwrap();
        assert!(!empty.more, "空页不再翻页");

        let qq = |total: u64| {
            json!({"code": 0, "albums": {"code": 0, "data": {"total": total, "albumList": [
            {"albumMid": "0041WVfh2vtlJE", "albumName": "太阳之子", "publishDate": "2026-03-25", "albumType": "录音室专辑", "totalNum": 0},
            {"albumMid": "../x", "albumName": "非法"}]}}})
        };
        let page = parse_qq_artist_albums(0, &qq(43)).unwrap();
        assert_eq!(page.cards.len(), 1);
        assert_eq!(page.cards[0].subtitle, "2026 · 录音室专辑");
        assert_eq!(page.cards[0].count, None);
        assert!(page.more);
        assert!(!parse_qq_artist_albums(41, &qq(43)).unwrap().more);
        assert!(parse_qq_artist_albums(0, &json!({"code": 0, "albums": {"code": 1}})).is_err());
    }

    #[test]
    #[ignore = "显式公开搜索检查，仅使用游客请求，不读取账号凭据"]
    fn live_search_cards_and_artist_guest_protocol() {
        let providers = Providers::default();
        for source in [OnlineSource::Netease, OnlineSource::Qq] {
            let epoch = providers.epoch(source);
            for kind in [
                SearchKind::Playlists,
                SearchKind::Albums,
                SearchKind::Artists,
            ] {
                let page = providers
                    .search_cards(source, kind, "周杰伦", 0, epoch)
                    .unwrap();
                // QQ 歌手只返回精确匹配的少数几位，不足一页时不应声明下一页。
                assert_eq!(
                    page.more,
                    page.cards.len() == 30,
                    "{} {}",
                    source.label(),
                    kind.label()
                );
                if page.more {
                    let next = providers
                        .search_cards(source, kind, "周杰伦", 1, epoch)
                        .unwrap();
                    assert!(next.cards.iter().any(|card| !page.cards.contains(card)));
                }
                let cards = page.cards;
                assert!(
                    !cards.is_empty(),
                    "{} {} 无结果",
                    source.label(),
                    kind.label()
                );
                let missing = cards.iter().filter(|card| card.cover_url.is_none()).count();
                assert!(missing * 4 < cards.len(), "{missing} 条缺封面");
                eprintln!(
                    "{}{}：{} 条，首条 {}",
                    source.label(),
                    kind.label(),
                    cards.len(),
                    cards[0].title
                );
                if kind == SearchKind::Artists {
                    let page = providers.open_artist(source, &cards[0].id, epoch).unwrap();
                    assert!(!page.tracks.is_empty());
                    eprintln!("  歌手 {} 热门 {} 首", page.title, page.tracks.len());
                    let albums = providers
                        .artist_albums(source, &cards[0].id, 0, epoch)
                        .unwrap();
                    let more = providers
                        .artist_albums(source, &cards[0].id, 30, epoch)
                        .unwrap();
                    assert_eq!(albums.cards.len(), 30);
                    assert!(albums.more);
                    assert!(!more.cards.is_empty());
                    eprintln!(
                        "  专辑首页 {} 张，首张 {}（{}），第二页 {} 张，more={}",
                        albums.cards.len(),
                        albums.cards[0].title,
                        albums.cards[0].subtitle,
                        more.cards.len(),
                        more.more
                    );
                }
                if kind == SearchKind::Albums {
                    let page = providers.open_album(source, &cards[0].id, epoch).unwrap();
                    eprintln!("  专辑 {} {} 首", page.title, page.tracks.len());
                }
            }
        }
    }

    #[test]
    #[ignore = "显式公开热搜检查，仅使用游客请求，不读取账号凭据"]
    fn live_hot_keywords_guest_protocol() {
        let providers = Providers::default();
        for source in [OnlineSource::Netease, OnlineSource::Qq] {
            let words = providers.hot_keywords(source).unwrap();
            assert!(!words.is_empty());
            eprintln!("{}热搜：{} 项", source.label(), words.len());
        }
    }
}
