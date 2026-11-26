//! 平台推荐发现适配边界；入口由适配器声明，推荐内容不伪装成账号收藏。
use super::catalog::{count, valid_id};
use super::{OnlineSource, Providers, Track, Value, id_text, json, map_track, netease};

mod qq;

#[derive(Clone, Copy)]
pub struct DiscoverySurface {
    pub id: &'static str,
    pub title: &'static str,
    pub requires_login: bool,
}

#[derive(Clone)]
pub struct DiscoveryPlaylist {
    pub source: OnlineSource,
    pub id: String,
    pub title: String,
    pub creator: String,
    pub cover_url: Option<String>,
    pub count: Option<usize>,
}

pub enum DiscoveryContent {
    Tracks {
        title: String,
        tracks: Vec<Track>,
        skipped: usize,
    },
    Playlist(DiscoveryPlaylist),
    Playlists(Vec<DiscoveryPlaylist>),
}

pub trait DiscoveryAdapter: Sync {
    fn surfaces(&self) -> &'static [DiscoverySurface];
    fn load(&self, providers: &Providers, id: &str, epoch: u64)
    -> Result<DiscoveryContent, String>;
}

pub(crate) const NETEASE_RADAR_ID: &str = "3136952023";

struct NeteaseDiscovery;
static NETEASE: NeteaseDiscovery = NeteaseDiscovery;
const SURFACES: &[DiscoverySurface] = &[
    DiscoverySurface {
        id: "daily",
        title: "每日推荐",
        requires_login: true,
    },
    DiscoverySurface {
        id: "radar",
        title: "私人雷达",
        requires_login: true,
    },
    DiscoverySurface {
        id: "playlists",
        title: "推荐歌单",
        requires_login: true,
    },
    DiscoverySurface {
        id: "charts",
        title: "网易云榜单",
        requires_login: false,
    },
    DiscoverySurface {
        id: "new_songs",
        title: "新歌速递",
        requires_login: false,
    },
];

fn adapter(source: OnlineSource) -> &'static dyn DiscoveryAdapter {
    match source {
        OnlineSource::Netease => &NETEASE,
        OnlineSource::Qq => &qq::QQ,
    }
}

impl Providers {
    pub fn discovery_surfaces(&self, source: OnlineSource) -> &'static [DiscoverySurface] {
        adapter(source).surfaces()
    }

    pub fn load_discovery(
        &self,
        source: OnlineSource,
        id: &str,
        epoch: u64,
    ) -> Result<DiscoveryContent, String> {
        adapter(source).load(self, id, epoch)
    }
}

impl DiscoveryAdapter for NeteaseDiscovery {
    fn surfaces(&self) -> &'static [DiscoverySurface] {
        SURFACES
    }

    fn load(
        &self,
        providers: &Providers,
        id: &str,
        epoch: u64,
    ) -> Result<DiscoveryContent, String> {
        load_netease(providers, id, epoch, netease)
    }
}

fn load_netease(
    providers: &Providers,
    id: &str,
    epoch: u64,
    mut request: impl FnMut(&str, Value, &str) -> Result<Value, String>,
) -> Result<DiscoveryContent, String> {
    let surface = SURFACES
        .iter()
        .find(|surface| surface.id == id)
        .ok_or("未知的推荐入口")?;
    let source = OnlineSource::Netease;
    let session = providers.session_for(source, epoch)?;
    if surface.requires_login && session.cookie.is_empty() {
        return Err("请先扫码登录网易云，再获取个人推荐".into());
    }
    if surface.requires_login {
        // 推荐接口可能向失效凭据返回游客内容，先确认请求绑定的账号仍有效。
        let account = request("/api/nuser/account/get", json!({}), &session.cookie);
        if !providers.is_current(source, epoch) {
            return Err("账号会话已变化，请重新获取推荐".into());
        }
        let account = account?;
        success(&account)?;
        let user = id_text(&account["profile"]["userId"])
            .or_else(|| id_text(&account["account"]["id"]))
            .and_then(|id| valid_id(&id));
        if user.is_none() {
            return Err("网易云登录未通过核验，请重新登录后获取个人推荐".into());
        }
    }
    let result = match id {
        "radar" => Ok(DiscoveryContent::Playlist(DiscoveryPlaylist {
            source,
            id: NETEASE_RADAR_ID.into(),
            title: surface.title.into(),
            creator: String::new(),
            cover_url: None,
            count: None,
        })),
        "daily" => request(
            "/api/v3/discovery/recommend/songs",
            json!({}),
            &session.cookie,
        )
        .and_then(|value| parse_daily(&value)),
        "playlists" => request(
            "/api/v1/discovery/recommend/resource",
            json!({}),
            &session.cookie,
        )
        .and_then(|value| parse_playlists(&value)),
        // 公共发现内容不携带账号凭据，但仍绑定发起时的 epoch。
        "charts" => request("/api/toplist", json!({}), "").and_then(|value| parse_charts(&value)),
        "new_songs" => request(
            "/api/v1/discovery/new/songs",
            json!({"areaId": 0, "total": true}),
            "",
        )
        .and_then(|value| parse_new_songs(&value)),
        _ => unreachable!("入口已经校验"),
    };
    // 阻塞请求失败时也先检查账号，不能把旧账号的结果交回新会话。
    if !providers.is_current(source, epoch) {
        return Err("账号会话已变化，请重新获取推荐".into());
    }
    result
}

fn success(value: &Value) -> Result<(), String> {
    match value["code"].as_i64() {
        Some(200) => Ok(()),
        Some(301 | 401) => Err("网易云登录已失效，请重新登录".into()),
        Some(code) => Err(format!("网易云推荐请求被拒绝（{code}），请稍后重试")),
        None => Err("网易云推荐响应缺少状态码".into()),
    }
}

fn parse_daily(value: &Value) -> Result<DiscoveryContent, String> {
    success(value)?;
    let items = [
        value.pointer("/data/dailySongs"),
        value.pointer("/data/recommend"),
        value.get("recommend"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_array)
    .ok_or("网易云未返回每日推荐歌曲列表")?;
    if items.len() > 1000 {
        return Err("每日推荐超过 1000 首读取上限".into());
    }
    let tracks = items
        .iter()
        .filter_map(|item| map_track(OnlineSource::Netease, item))
        .collect::<Vec<_>>();
    if !items.is_empty() && tracks.is_empty() {
        return Err("每日推荐包含无法识别的歌曲，未视为空列表".into());
    }
    Ok(DiscoveryContent::Tracks {
        title: "每日推荐".into(),
        skipped: items.len() - tracks.len(),
        tracks,
    })
}

fn parse_playlists(value: &Value) -> Result<DiscoveryContent, String> {
    parse_playlist_collection(value, "recommend", "推荐歌单", 100)
}

fn parse_charts(value: &Value) -> Result<DiscoveryContent, String> {
    parse_playlist_collection(value, "list", "榜单", 200)
}

fn parse_playlist_collection(
    value: &Value,
    key: &str,
    label: &str,
    limit: usize,
) -> Result<DiscoveryContent, String> {
    success(value)?;
    let items = value[key]
        .as_array()
        .ok_or_else(|| format!("网易云未返回{label}列表"))?;
    if items.len() > limit {
        return Err(format!("{label}超过 {limit} 项读取上限"));
    }
    let playlists = items
        .iter()
        .filter_map(|item| {
            Some(DiscoveryPlaylist {
                source: OnlineSource::Netease,
                id: valid_id(&id_text(&item["id"])?)?,
                title: item["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())?
                    .into(),
                creator: item["creator"]["nickname"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                count: count(&item["trackCount"]),
                cover_url: super::playlist_cover_url(OnlineSource::Netease, item),
            })
        })
        .collect::<Vec<_>>();
    if !items.is_empty() && playlists.is_empty() {
        return Err(format!("{label}包含无法识别的条目，未视为空列表"));
    }
    Ok(DiscoveryContent::Playlists(playlists))
}

fn parse_new_songs(value: &Value) -> Result<DiscoveryContent, String> {
    success(value)?;
    let items = value["data"].as_array().ok_or("网易云未返回新歌速递列表")?;
    if items.len() > 1000 {
        return Err("新歌速递超过 1000 首读取上限".into());
    }
    let tracks = items
        .iter()
        .filter_map(|item| map_track(OnlineSource::Netease, item))
        .collect::<Vec<_>>();
    if !items.is_empty() && tracks.is_empty() {
        return Err("新歌速递包含无法识别的歌曲，未视为空列表".into());
    }
    Ok(DiscoveryContent::Tracks {
        title: "新歌速递".into(),
        skipped: items.len() - tracks.len(),
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_and_unknown_entries_do_not_fall_through_to_another_platform() {
        let providers = Providers::default();
        assert_eq!(providers.discovery_surfaces(OnlineSource::Netease).len(), 5);
        let qq = providers.discovery_surfaces(OnlineSource::Qq);
        assert_eq!(
            qq.iter().map(|surface| surface.id).collect::<Vec<_>>(),
            ["playlists", "radar", "new_songs"]
        );
        assert!(qq.iter().all(|surface| !surface.requires_login));
        assert!(
            providers
                .load_discovery(OnlineSource::Qq, "daily", 0)
                .is_err()
        );
        assert!(
            load_netease(&providers, "invalid", 0, |_, _, _| panic!(
                "不能请求未知入口"
            ))
            .is_err()
        );
        for id in ["daily", "radar", "playlists"] {
            assert!(load_netease(&providers, id, 0, |_, _, _| panic!("游客不发个人请求")).is_err());
        }
    }

    #[test]
    fn daily_preserves_duplicate_positions_and_rejects_bad_or_oversized_responses() {
        let song = json!({"id": 123, "name": "歌曲", "dt": 10000, "ar": [{"name": "歌手"}], "al":{"picUrl":"https://p3.music.126.net/song.jpg"}});
        let content =
            parse_daily(&json!({"code":200,"data":{"dailySongs":[song.clone(),{},song]}})).unwrap();
        let DiscoveryContent::Tracks {
            tracks, skipped, ..
        } = content
        else {
            panic!("应为歌曲列表")
        };
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].same_song(&tracks[1]));
        assert_eq!(tracks[0].cover_url, tracks[1].cover_url);
        assert_eq!(
            tracks[0].cover_url.as_deref(),
            Some("https://p3.music.126.net/song.jpg")
        );
        assert_eq!(skipped, 1);
        for value in [
            json!({"code":301}),
            json!({"data":{"dailySongs":[]}}),
            json!({"code":200}),
            json!({"code":200,"recommend":[{}]}),
            json!({"code":200,"recommend":vec![json!({});1001]}),
        ] {
            assert!(parse_daily(&value).is_err());
        }
        for value in [
            json!({"code":200,"data":{"recommend":[]}}),
            json!({"code":200,"recommend":[]}),
        ] {
            assert!(parse_daily(&value).is_ok());
        }
    }

    #[test]
    fn recommendation_playlists_are_typed_and_empty_is_distinct_from_invalid() {
        let content = parse_playlists(&json!({"code":200,"recommend":[{"id":"000123","name":"推荐歌单","creator":{"nickname":"创建者"},"trackCount":35,"picUrl":"http://p3.music.126.net/playlist.jpg?param=300y300"},{}]})).unwrap();
        let DiscoveryContent::Playlists(playlists) = content else {
            panic!("应为歌单列表")
        };
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].id, "123");
        assert_eq!(playlists[0].source, OnlineSource::Netease);
        assert_eq!(playlists[0].count, Some(35));
        assert_eq!(
            playlists[0].cover_url.as_deref(),
            Some("https://p3.music.126.net/playlist.jpg")
        );
        assert!(parse_playlists(&json!({"code":200,"recommend":[]})).is_ok());
        for value in [
            json!({"code":200}),
            json!({"code":401}),
            json!({"code":200,"recommend":[{"id":0,"name":"无效"}]}),
            json!({"code":200,"recommend":vec![json!({});101]}),
        ] {
            assert!(parse_playlists(&value).is_err());
        }
    }

    #[test]
    fn charts_keep_platform_identity_and_reject_invalid_or_oversized_lists() {
        let content = parse_charts(&json!({"code":200,"list":[
            {"id":"00019723756","name":"飙升榜","coverImgUrl":"http://p2.music.126.net/chart.jpg?param=300y300","trackCount":100},
            {"id":0,"name":"无效榜单"}
        ]})).unwrap();
        let DiscoveryContent::Playlists(items) = content else {
            panic!("应为榜单歌单列表")
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].source, OnlineSource::Netease);
        assert_eq!(items[0].id, "19723756");
        assert_eq!(items[0].count, Some(100));
        assert_eq!(items[0].creator, "");
        assert_eq!(
            items[0].cover_url.as_deref(),
            Some("https://p2.music.126.net/chart.jpg")
        );
        assert!(parse_charts(&json!({"code":200,"list":[]})).is_ok());
        for value in [
            json!({"code":200}),
            json!({"code":500,"list":[]}),
            json!({"code":200,"list":[{}]}),
            json!({"code":200,"list":vec![json!({});201]}),
        ] {
            assert!(parse_charts(&value).is_err());
        }
    }

    #[test]
    fn new_songs_support_legacy_metadata_and_preserve_duplicate_positions() {
        let song = json!({"id":123,"name":"新歌","duration":168000,
            "artists":[{"name":"歌手"}],"album":{"picUrl":"http://p1.music.126.net/new.jpg"}});
        let content = parse_new_songs(&json!({"code":200,"data":[song.clone(),{},song]})).unwrap();
        let DiscoveryContent::Tracks {
            title,
            tracks,
            skipped,
        } = content
        else {
            panic!("应为新歌列表")
        };
        assert_eq!(title, "新歌速递");
        assert_eq!(tracks.len(), 2);
        assert_eq!(skipped, 1);
        assert!(tracks[0].same_song(&tracks[1]));
        assert_eq!(tracks[0].artist, "歌手");
        assert_eq!(
            tracks[0].duration,
            Some(std::time::Duration::from_secs(168))
        );
        assert_eq!(
            tracks[0].cover_url.as_deref(),
            Some("https://p1.music.126.net/new.jpg")
        );
        assert!(parse_new_songs(&json!({"code":200,"data":[]})).is_ok());
        for value in [
            json!({"code":200}),
            json!({"code":401,"data":[]}),
            json!({"code":200,"data":[{}]}),
            json!({"code":200,"data":vec![json!({});1001]}),
        ] {
            assert!(parse_new_songs(&value).is_err());
        }
    }

    #[test]
    fn public_discovery_never_sends_account_credentials_or_requires_login() {
        let providers = Providers::default();
        for logged_in in [false, true] {
            if logged_in {
                providers
                    .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
                    .unwrap();
            }
            let epoch = providers.epoch(OnlineSource::Netease);
            for (id, endpoint, field) in [
                ("charts", "/api/toplist", "list"),
                ("new_songs", "/api/v1/discovery/new/songs", "data"),
            ] {
                let mut calls = 0;
                let content = load_netease(&providers, id, epoch, |path, data, cookie| {
                    calls += 1;
                    assert_eq!(path, endpoint);
                    assert!(cookie.is_empty(), "公共内容不能附带账号凭据");
                    if id == "new_songs" {
                        assert_eq!(data, json!({"areaId":0,"total":true}));
                    }
                    let mut response = json!({"code":200});
                    response[field] = json!([]);
                    Ok(response)
                })
                .unwrap();
                assert_eq!(calls, 1, "公共内容不先读取账号资料");
                assert!(matches!(
                    content,
                    DiscoveryContent::Tracks { .. } | DiscoveryContent::Playlists(_)
                ));
            }
        }
    }

    #[test]
    fn public_discovery_rejects_stale_epochs_before_and_after_io() {
        for id in ["charts", "new_songs"] {
            let providers = Providers::default();
            providers
                .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
                .unwrap();
            let epoch = providers.epoch(OnlineSource::Netease);
            assert!(
                load_netease(&providers, id, epoch - 1, |_, _, _| panic!(
                    "旧会话不能发请求"
                ))
                .is_err()
            );
            assert!(
                load_netease(&providers, id, epoch, |_, _, _| {
                    providers.clear_cookie(OnlineSource::Netease);
                    Ok(json!({"code":200,"list":[],"data":[]}))
                })
                .is_err(),
                "切换账号后丢弃旧公共发现结果"
            );
        }
    }

    #[test]
    fn requests_are_bound_to_the_original_account_before_and_after_io() {
        let providers = Providers::default();
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
            .unwrap();
        let epoch = providers.epoch(OnlineSource::Netease);
        assert!(
            load_netease(&providers, "daily", epoch - 1, |_, _, _| panic!(
                "旧会话不发请求"
            ))
            .is_err()
        );
        assert!(
            load_netease(&providers, "daily", epoch, |path, _, _| {
                assert_eq!(path, "/api/nuser/account/get");
                providers.clear_cookie(OnlineSource::Netease);
                Ok(json!({"code":200,"recommend":[]}))
            })
            .is_err()
        );
    }

    #[test]
    fn changing_accounts_during_the_content_request_discards_the_result() {
        let providers = Providers::default();
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
            .unwrap();
        let epoch = providers.epoch(OnlineSource::Netease);
        let mut calls = 0;
        let result = load_netease(&providers, "daily", epoch, |path, _, _| {
            calls += 1;
            if path == "/api/nuser/account/get" {
                Ok(json!({"code":200,"profile":{"userId":123}}))
            } else {
                providers.clear_cookie(OnlineSource::Netease);
                Ok(json!({"code":200,"data":{"dailySongs":[{"id":123,"name":"旧账号推荐"}]}}))
            }
        });
        assert_eq!(calls, 2);
        assert!(result.is_err(), "内容请求期间切账号，不得交回旧推荐");
    }

    #[test]
    fn expired_credentials_cannot_turn_guest_recommendations_into_personal_content() {
        let providers = Providers::default();
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
            .unwrap();
        let epoch = providers.epoch(OnlineSource::Netease);
        let mut calls = 0;
        assert!(
            load_netease(&providers, "daily", epoch, |path, _, _| {
                calls += 1;
                assert_eq!(path, "/api/nuser/account/get");
                Ok(json!({"code":200,"account":null,"profile":null}))
            })
            .is_err()
        );
        assert_eq!(calls, 1, "无效账号不继续获取游客日推");
        let mut paths = Vec::new();
        let content = load_netease(&providers, "daily", epoch, |path, _, _| {
            paths.push(path.to_string());
            if path == "/api/nuser/account/get" {
                Ok(json!({"code":200,"profile":{"userId":123}}))
            } else {
                Ok(json!({"code":200,"data":{"dailySongs":[]}}))
            }
        })
        .unwrap();
        assert_eq!(
            paths,
            vec![
                "/api/nuser/account/get",
                "/api/v3/discovery/recommend/songs"
            ]
        );
        assert!(matches!(content, DiscoveryContent::Tracks { .. }));
    }

    #[test]
    fn radar_returns_a_platform_reference_for_the_existing_playlist_reader() {
        let providers = Providers::default();
        providers
            .set_cookie(OnlineSource::Netease, "MUSIC_U=fictional-test")
            .unwrap();
        let content = load_netease(
            &providers,
            "radar",
            providers.epoch(OnlineSource::Netease),
            |path, _, _| {
                assert_eq!(path, "/api/nuser/account/get");
                Ok(json!({"code":200,"profile":{"userId":123}}))
            },
        )
        .unwrap();
        let DiscoveryContent::Playlist(playlist) = content else {
            panic!("应为平台歌单引用")
        };
        assert_eq!(playlist.id, "3136952023");
        assert_eq!(playlist.source, OnlineSource::Netease);
    }

    #[test]
    #[ignore = "显式公开协议检查，仅使用游客请求，不读取账号凭据"]
    fn live_netease_discovery_guest_protocol() {
        for (path, daily) in [
            ("/api/v3/discovery/recommend/songs", true),
            ("/api/v1/discovery/recommend/resource", false),
        ] {
            let value = super::super::netease_raw(path, json!({}), "").unwrap().0;
            match value["code"].as_i64() {
                Some(200) => {
                    let content = if daily {
                        parse_daily(&value)
                    } else {
                        parse_playlists(&value)
                    }
                    .unwrap();
                    let count = match content {
                        DiscoveryContent::Tracks { tracks, .. } => tracks.len(),
                        DiscoveryContent::Playlists(items) => items.len(),
                        _ => unreachable!(),
                    };
                    eprintln!("游客协议响应：{path}，{count} 项；不代表登录账号个性化验收");
                }
                Some(301 | 401) => assert!(success(&value).is_err()),
                code => panic!("未预期的推荐协议状态：{code:?}"),
            }
        }
    }

    #[test]
    #[ignore = "显式公共榜单/新歌检查，仅游客请求，不读取账号凭据"]
    fn live_netease_public_discovery_guest_protocol() {
        let providers = Providers::default();
        let epoch = providers.epoch(OnlineSource::Netease);
        for id in ["charts", "new_songs"] {
            let content = providers
                .load_discovery(OnlineSource::Netease, id, epoch)
                .unwrap();
            let count = match content {
                DiscoveryContent::Tracks { tracks, .. } => tracks.len(),
                DiscoveryContent::Playlists(items) => items.len(),
                _ => panic!("公共入口不应返回单个歌单引用"),
            };
            assert!(count > 0, "公开内容当前应有可映射条目");
            eprintln!("网易云公共发现：{id}，{count} 项；未验收真实播放与窗口");
        }
    }
}
