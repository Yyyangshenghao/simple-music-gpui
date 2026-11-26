use super::{
    DiscoveryAdapter, DiscoveryContent, DiscoveryPlaylist, DiscoverySurface, Track, count, valid_id,
};
use crate::providers::{
    OnlineSource, Providers, Value, id_text, json, map_track, normalize_cover_url, qq_request,
};

pub(super) struct QqDiscovery;
pub(super) static QQ: QqDiscovery = QqDiscovery;

const SOURCE: OnlineSource = OnlineSource::Qq;
const SURFACES: &[DiscoverySurface] = &[
    DiscoverySurface {
        id: "playlists",
        title: "推荐歌单",
        requires_login: false,
    },
    DiscoverySurface {
        id: "radar",
        title: "雷达推荐",
        requires_login: false,
    },
    DiscoverySurface {
        id: "new_songs",
        title: "新歌速递",
        requires_login: false,
    },
];

impl DiscoveryAdapter for QqDiscovery {
    fn surfaces(&self) -> &'static [DiscoverySurface] {
        SURFACES
    }

    fn load(
        &self,
        providers: &Providers,
        id: &str,
        epoch: u64,
    ) -> Result<DiscoveryContent, String> {
        load(providers, id, epoch, qq_request)
    }
}

fn load(
    providers: &Providers,
    id: &str,
    epoch: u64,
    mut request: impl FnMut(&Value, &str) -> Result<Value, String>,
) -> Result<DiscoveryContent, String> {
    let surface = SURFACES
        .iter()
        .find(|surface| surface.id == id)
        .ok_or("未知的推荐入口")?;
    let current = || {
        providers
            .is_current(SOURCE, epoch)
            .then_some(())
            .ok_or("账号会话已变化，请重新获取推荐")
    };
    let mut fetch = |module: &str, method: &str, param: Value| {
        current()?;
        let result = request(
            &json!({"comm": {"ct": 24, "cv": 0}, "discovery": { "module": module, "method": method, "param": param }}),
            "",
        );
        current()?;
        let value = result?;
        let block = &value["discovery"];
        let data = &block["data"];
        if value["code"].as_i64() != Some(0)
            || block["code"].as_i64() != Some(0)
            || ["code", "retcode", "subcode"]
                .iter()
                .any(|key| data.get(*key).is_some_and(|code| code.as_i64() != Some(0)))
        {
            return Err(format!("QQ {}加载失败，请稍后重试", surface.title));
        }
        Ok(value)
    };

    match id {
        "playlists" => {
            let value = fetch(
                "music.playlist.PlaylistSquare",
                "GetRecommendFeed",
                json!({"From": 0, "Size": 20}),
            )?;
            let items = list(&value["discovery"]["data"]["List"], surface.title, 100)?;
            let playlists: Vec<_> = items.iter().filter_map(map_playlist).collect();
            check_mapped(surface.title, items.len(), playlists.len())?;
            Ok(DiscoveryContent::Playlists(playlists))
        }
        "new_songs" => {
            let value = fetch("QQMusic.MusichallServer", "GetNewSong", json!({"type": 0}))?;
            let items = list(
                &value["discovery"]["data"]["song_list"],
                surface.title,
                1000,
            )?;
            let tracks: Vec<_> = items
                .iter()
                .filter_map(|item| map_track(SOURCE, item))
                .collect();
            check_mapped(surface.title, items.len(), tracks.len())?;
            Ok(DiscoveryContent::Tracks {
                title: surface.title.into(),
                skipped: items.len() - tracks.len(),
                tracks,
            })
        }
        "radar" => {
            let mut tracks: Vec<Track> = Vec::new();
            let mut skipped = 0;
            // 首批只有种子曲时才补一页，避免同一批推荐在队列中重复。
            for page in 1..=2 {
                let value = fetch(
                    "music.recommend.TrackRelationServer",
                    "GetRadarSong",
                    json!({"Page": page}),
                )?;
                let data = &value["discovery"]["data"];
                let items = list(&data["VecSongs"], surface.title, 100)?;
                let batch: Vec<_> = items
                    .iter()
                    .filter_map(|item| map_track(SOURCE, &item["Track"]))
                    .collect();
                check_mapped(surface.title, items.len(), batch.len())?;
                skipped += items.len() - batch.len();
                for track in batch {
                    if !tracks.iter().any(|previous| previous.same_song(&track)) {
                        tracks.push(track);
                    }
                }
                if tracks.len() > 1 || data["HasMore"].as_bool() != Some(true) {
                    break;
                }
            }
            Ok(DiscoveryContent::Tracks {
                title: surface.title.into(),
                tracks,
                skipped,
            })
        }
        _ => unreachable!("入口已经校验"),
    }
}

fn list<'a>(value: &'a Value, label: &str, limit: usize) -> Result<&'a [Value], String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("QQ 未返回{label}列表"))?;
    if items.len() > limit {
        return Err(format!("{label}超过 {limit} 项读取上限"));
    }
    Ok(items)
}

fn check_mapped(label: &str, received: usize, mapped: usize) -> Result<(), String> {
    if received > 0 && mapped == 0 {
        return Err(format!("{label}包含无法识别的条目"));
    }
    Ok(())
}

fn map_playlist(item: &Value) -> Option<DiscoveryPlaylist> {
    let basic = &item["Playlist"]["basic"];
    let id = valid_id(&id_text(&basic["tid"])?)?;
    let title = basic["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())?;
    let cover_url = ["small_url", "medium_url", "default_url", "big_url"]
        .iter()
        .filter_map(|key| basic["cover"][*key].as_str())
        .find_map(|url| normalize_cover_url(url, SOURCE));
    Some(DiscoveryPlaylist {
        source: SOURCE,
        id,
        title: title.into(),
        creator: basic["creator"]["nick"].as_str().unwrap_or_default().into(),
        cover_url,
        count: count(&basic["song_cnt"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(data: Value) -> Value {
        json!({"code": 0, "discovery": {"code": 0, "data": data}})
    }

    #[test]
    fn qq_recommendations_use_public_diss_ids_and_validated_covers() {
        let providers = Providers::default();
        providers
            .set_cookie(SOURCE, "uin=123; qm_keyst=fake")
            .unwrap();
        let content = load(&providers, "playlists", providers.epoch(SOURCE), |payload, cookie| {
            assert!(cookie.is_empty());
            assert!(payload["comm"].get("uin").is_none());
            assert_eq!(payload["discovery"]["param"], json!({"From": 0, "Size": 20}));
            Ok(response(json!({"List": [
                {"Playlist": {"basic": {
                    "tid": 8235572455_u64, "dirid": 403, "title": "推荐歌单",
                    "cover": {
                        "small_url": "https://invalid.example/cover.jpg",
                        "medium_url": "https://music-file.y.qq.com/songlist/cover.jpg?imageView2"
                    },
                    "creator": {"nick": "创建者"}, "song_cnt": 42
                }}},
                {"Playlist": {"basic": {"dirid": 201, "title": "缺少歌单 ID"}}}
            ]})))
        }).unwrap();
        let DiscoveryContent::Playlists(playlists) = content else {
            panic!("应为推荐歌单");
        };
        assert_eq!(playlists.len(), 1);
        let playlist = &playlists[0];
        assert_eq!(playlist.source, SOURCE);
        assert_eq!(playlist.id, "8235572455");
        assert_eq!(playlist.count, Some(42));
        assert_eq!(
            playlist.cover_url.as_deref(),
            Some("https://music-file.y.qq.com/songlist/cover.jpg")
        );
    }

    #[test]
    fn qq_discovery_reports_invalid_responses_and_discards_late_radar_pages() {
        let providers = Providers::default();
        let epoch = providers.epoch(SOURCE);
        let song = json!({"Track": {"mid": "001abcd", "name": "电台曲目"}});
        let mut pages = 0;
        let err = load(&providers, "radar", epoch, |payload, _| {
            pages += 1;
            assert_eq!(payload["discovery"]["param"]["Page"], pages);
            if pages == 2 {
                providers
                    .set_cookie(SOURCE, "uin=123; qm_keyst=fake")
                    .unwrap();
            }
            Ok(response(json!({"VecSongs": [song], "HasMore": true})))
        });
        assert_eq!(pages, 2);
        assert!(err.err().unwrap().contains("账号会话已变化"));
        let epoch = providers.epoch(SOURCE);
        for value in [
            response(json!({"song_list": [{}]})),
            response(json!({})),
            response(json!({"song_list": [], "retcode": 1})),
        ] {
            assert!(load(&providers, "new_songs", epoch, |_, _| Ok(value.clone())).is_err());
        }
        assert!(matches!(
            load(&providers, "new_songs", epoch, |_, _| Ok(response(json!({"song_list": []})))),
            Ok(DiscoveryContent::Tracks { tracks, .. }) if tracks.is_empty()
        ));
    }

    #[test]
    fn qq_radar_supplements_a_seed_without_repeating_it() {
        let providers = Providers::default();
        let seed = json!({"Track": {"mid": "001abcd", "name": "种子曲"}});
        let next = json!({"Track": {"mid": "002abcd", "name": "推荐歌曲"}});
        let content = load(
            &providers,
            "radar",
            providers.epoch(SOURCE),
            |payload, _| {
                let rows = if payload["discovery"]["param"]["Page"] == 1 {
                    vec![seed.clone()]
                } else {
                    vec![seed.clone(), next.clone()]
                };
                Ok(response(json!({"VecSongs": rows, "HasMore": true})))
            },
        )
        .unwrap();
        let DiscoveryContent::Tracks {
            tracks, skipped, ..
        } = content
        else {
            panic!("应为雷达曲目");
        };
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            ["种子曲", "推荐歌曲"]
        );
        assert_eq!(skipped, 0);
    }

    #[test]
    #[ignore = "显式 QQ 游客联网检查"]
    fn live_qq_discovery_guest() {
        let providers = Providers::default();
        let epoch = providers.epoch(SOURCE);
        let DiscoveryContent::Playlists(items) = providers
            .load_discovery(SOURCE, "playlists", epoch)
            .unwrap()
        else {
            panic!("应为推荐歌单");
        };
        assert!(!items.is_empty());
        let details = providers
            .open_playlist(SOURCE, &items[0].id, epoch)
            .unwrap();
        assert!(!details.tracks.is_empty());
        for id in ["radar", "new_songs"] {
            let DiscoveryContent::Tracks { tracks, .. } =
                providers.load_discovery(SOURCE, id, epoch).unwrap()
            else {
                panic!("应为歌曲列表");
            };
            assert!(!tracks.is_empty());
            assert!(
                tracks
                    .iter()
                    .all(|track| track.online_source() == Some(SOURCE))
            );
        }
    }
}
