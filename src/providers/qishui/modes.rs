//! 模式目录和推荐批次分别对应 Simple Music 的 qishui-client.ts 和 qishui-music-api/feed.cjs。
use super::{QishuiAccount, field, guest, now_ms, qishui_cover, qishui_image_parts, token_read};
use crate::{
    domain::QishuiTrackId,
    library::{AudioInput, Track},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListeningMode {
    pub id: String,
    pub label: String,
    pub icon_url: Option<String>,
}

const PREFERENCES: [(&str, &str); 3] = [
    ("default", "默认模式"),
    ("familiar", "熟悉模式"),
    ("fresh", "新鲜模式"),
];

pub(crate) fn preference_modes() -> Vec<ListeningMode> {
    PREFERENCES
        .iter()
        .map(|&(id, label)| ListeningMode {
            id: id.into(),
            label: label.into(),
            icon_url: None,
        })
        .collect()
}

fn scene_id(id: &str) -> Option<u16> {
    if id.is_empty()
        || id.len() > 4
        || id.starts_with('0')
        || !id.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    id.parse().ok()
}

pub(crate) fn listening_modes() -> Result<Vec<ListeningMode>, String> {
    let url = reqwest::Url::parse_with_params(
        "https://api.qishui.com/luna/pc/feed/mode",
        &[
            ("aid", "386088"),
            ("device_platform", "web"),
            ("channel", "pc_web"),
        ],
    )
    .expect("fixed endpoint");
    parse_modes(&crate::providers::qishui_audio::public_json(url)?)
}

// 场景图标使用 Simple Music qishui-client.ts 的 96px 缩图规则。
fn scene_icon_url(image: &Value) -> Option<String> {
    let (base, uri, template) = qishui_image_parts(image)?;
    Some(match template {
        Some(template) => format!("{base}{uri}~{template}-resize:96:96.image"),
        None => format!("{base}{uri}~c5_96x96.jpg"),
    })
}

fn parse_modes(value: &Value) -> Result<Vec<ListeningMode>, String> {
    let blocks = value["feed_mode_block"]
        .as_array()
        .ok_or("汽水音乐未返回听歌模式目录")?;
    let mut modes = preference_modes();
    let mut seen = HashSet::new();
    for block in blocks.iter().filter(|b| b["type"] == "scene_music") {
        for mode in block["feed_mode"].as_array().into_iter().flatten() {
            let scene = &mode["entity"]["feed_scene_mode"];
            if mode["type"] != "scene_mode" || scene["sub_queue_type"] == "scene_mode_slow_motion" {
                continue;
            }
            let Some(id) = field(&scene["scene_mode_id"]).filter(|v| scene_id(v).is_some()) else {
                continue;
            };
            let Some(label) = mode["text"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            if seen.insert(id.clone()) {
                modes.push(ListeningMode {
                    id,
                    label: label.into(),
                    icon_url: scene_icon_url(&mode["url_info"]),
                });
            }
        }
    }
    Ok(modes)
}

#[derive(Default)]
pub(super) struct RadioState {
    epoch: u64,
    total: u64,
    // 用户已经选择新模式时，旧队列可能还在取下一批；两者独立计数。
    selections: HashMap<String, Selection>,
}

#[derive(Default)]
struct Selection {
    selected_at: u64,
    completed: u64,
    latest: u64,
}

impl RadioState {
    fn request(&mut self, epoch: u64, mode: &str, first: bool, now: u64) -> Result<Value, String> {
        let scene = scene_id(mode);
        if scene.is_none() && !PREFERENCES.iter().any(|(id, _)| *id == mode) {
            return Err("汽水音乐听歌模式无效".into());
        }
        if self.epoch != epoch {
            *self = Self {
                epoch,
                ..Default::default()
            };
        }
        self.total += 1;
        if self.selections.len() >= 128 && !self.selections.contains_key(mode) {
            self.selections
                .retain(|_, entry| self.total - entry.latest < 128);
        }
        let selection = self.selections.entry(mode.to_owned()).or_default();
        if first || selection.latest == 0 {
            selection.selected_at = now;
            selection.completed = 0;
        }
        selection.latest = self.total;
        let count = selection.completed + 1;
        let preference = matches!(mode, "familiar" | "fresh").then_some(mode);
        Ok(
            json!({"played_media":[], "is_first_request":count == 1, "with_client_cache":count != 1,
            "is_did_first_request":false,"count":20, "feed_preference":{"scene_mode_id":scene,
                "scene_mode_select_time":scene.map(|_| selection.selected_at), "preference_mode":preference,
                "total_request_count":self.total, "preference_mode_request_count":count, "current_mode_request_count":count}}),
        )
    }
    fn accepted(&mut self, mode: &str, serial: u64) {
        if let Some(selection) = self.selections.get_mut(mode)
            && selection.latest == serial
        {
            selection.completed += 1;
        }
    }
}

impl QishuiAccount {
    pub(crate) fn mode_epoch(&self) -> u64 {
        self.state.lock().unwrap().epoch
    }

    pub(crate) fn mode_tracks(
        &self,
        epoch: u64,
        mode: &str,
        first: bool,
    ) -> Result<Vec<Track>, String> {
        let changed = "汽水音乐账号已变化，请重新选择模式";
        let current = || self.mode_epoch() == epoch;
        let account = {
            let state = self.state.lock().unwrap();
            if state.epoch != epoch {
                return Err(changed.into());
            }
            state
                .credential
                .as_ref()
                .map(|c| (c.device_id.clone(), c.user_id.clone()))
        };
        let (body, serial) = {
            let mut radio = self.radio.lock().unwrap();
            if !current() {
                return Err(changed.into());
            }
            let body = radio.request(epoch, mode, first, now_ms())?;
            (body, radio.total)
        };
        let (cache, device, user) = match &account {
            Some((device, user)) => (&self.read_token, Some(device.as_str()), Some(user.as_str())),
            None => (guest(), None, None),
        };
        let result = token_read(
            "/feed/song-tab/",
            body,
            cache,
            device,
            user,
            "读取模式歌曲",
            current,
        );
        let mut radio = self.radio.lock().unwrap();
        if !current() || radio.epoch != epoch {
            return Err(changed.into());
        }
        let tracks = parse_tracks(&result?)?;
        radio.accepted(mode, serial);
        Ok(tracks)
    }
}

fn parse_tracks(data: &Value) -> Result<Vec<Track>, String> {
    let items = data["items"]
        .as_array()
        .ok_or("汽水音乐未返回模式歌曲列表")?;
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    for track in items.iter().filter_map(parse_catalog_track) {
        let AudioInput::Qishui(id) = &track.input else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        tracks.push(track);
        if tracks.len() == 20 {
            break;
        }
    }
    if !items.is_empty() && tracks.is_empty() {
        return Err("汽水音乐本批没有可识别的歌曲，请重试".into());
    }
    Ok(tracks)
}

pub(super) fn parse_catalog_track(row: &Value) -> Option<Track> {
    if row["type"].as_str().is_some_and(|kind| kind != "track") {
        return None;
    }
    let track = [
        &row["track_entity"],
        &row["entity"]["media"]["track_entity"],
        &row["entity"]["track_wrapper"]["track"],
        &row["entity"]["track"],
        &row["track"],
        row,
    ]
    .into_iter()
    .find(|value| value.is_object())?;
    let base = &track["base_info"];
    let raw_id = field(&base["id"]).or_else(|| field(&track["id"]))?;
    let id = QishuiTrackId::parse(&raw_id)?;
    let title = base["name"].as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let artist = track["related_info"]["artist_links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            ["simple_display_name", "name"]
                .into_iter()
                .find_map(|k| a[k].as_str().map(str::trim).filter(|name| !name.is_empty()))
        })
        .collect::<Vec<_>>()
        .join(" / ");
    let duration = base["duration_ms"]
        .as_u64()
        .or_else(|| base["duration_ms"].as_str()?.parse().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis);
    Some(Track {
        title: title.into(),
        artist,
        artists: Default::default(),
        duration,
        input: AudioInput::Qishui(id),
        cover_url: qishui_cover(&track["display_info"]["cover_url"]),
        color: 0x386c72,
        liked: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_account_is_rejected_before_fetch() {
        let account = QishuiAccount::default();
        let epoch = account.mode_epoch();
        account.clear();
        assert!(
            account
                .mode_tracks(epoch, "default", true)
                .err()
                .unwrap()
                .contains("账号已变化")
        );
    }

    #[test]
    #[ignore = "显式联网检查：汽水公开模式目录和游客模式推荐"]
    fn live_qishui_listening_modes_and_feed() {
        let modes = listening_modes().expect("汽水模式目录");
        let scene = modes
            .iter()
            .find(|m| scene_id(&m.id).is_some())
            .expect("平台场景");
        let account = QishuiAccount::default();
        for first in [true, false] {
            let tracks = account
                .mode_tracks(account.mode_epoch(), &scene.id, first)
                .expect("模式歌曲");
            assert!(!tracks.is_empty());
        }
    }

    #[test]
    fn scenes_keep_platform_order_without_duplicate_or_speed_only_entries() {
        let scene = |id: &str, name: &str, sub: &str| json!({"type":"scene_mode","text":name,"entity":{"feed_scene_mode":{"scene_mode_id":id,"sub_queue_type":sub}}});
        let mut light = scene("25", " 轻音乐 ", "");
        light["url_info"] = json!({
            "uri": "tos-cn/icon",
            "urls": ["https://other.example/img/", "https://p3-luna.douyinpic.com/img/"],
            "template_prefix": "tplv-b829550vbb"
        });
        let mut classical = scene("32", "古典", "");
        classical["url_info"] = json!({
            "uri": "tos-cn/classical",
            "urls": ["https://p3-luna.douyinpic.com/img/"]
        });
        let mut driving = scene("33", "开车", "");
        driving["url_info"] = json!({
            "uri": "../icon",
            "urls": ["https://p3-luna.douyinpic.com/img/"]
        });
        let mut running = scene("34", "跑步", "");
        running["url_info"] = json!({
            "uri": "tos-cn/running",
            "urls": ["https://other.example/img/"]
        });
        let value = json!({"feed_mode_block":[{"type":"scene_music","feed_mode":[
            light,scene("25","重复",""),scene("9","慢速","scene_mode_slow_motion"),
            scene("01","无效",""),classical,driving,running
        ]}]});
        let modes = parse_modes(&value).unwrap();
        assert_eq!(
            modes.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            [
                "默认模式",
                "熟悉模式",
                "新鲜模式",
                "轻音乐",
                "古典",
                "开车",
                "跑步"
            ]
        );
        assert_eq!(
            modes
                .iter()
                .map(|mode| mode.icon_url.as_deref())
                .collect::<Vec<_>>(),
            [
                None,
                None,
                None,
                Some(
                    "https://p3-luna.douyinpic.com/img/tos-cn/icon~tplv-b829550vbb-resize:96:96.image"
                ),
                Some("https://p3-luna.douyinpic.com/img/tos-cn/classical~c5_96x96.jpg"),
                None,
                None,
            ]
        );
        assert!(parse_modes(&json!({})).is_err());
    }

    #[test]
    fn next_batch_reuses_selection_time_and_switch_or_account_change_resets_counts() {
        let mut radio = RadioState::default();
        let first = radio.request(1, "25", true, 1234).unwrap();
        assert_eq!(first["is_first_request"], true);
        assert_eq!(first["feed_preference"]["scene_mode_id"], 25);
        assert!(first["feed_preference"]["preference_mode"].is_null());
        radio.accepted("25", radio.total);
        let next = radio.request(1, "25", false, 5678).unwrap();
        assert_eq!(next["with_client_cache"], true);
        assert_eq!(next["feed_preference"]["scene_mode_select_time"], 1234);
        assert_eq!(next["feed_preference"]["current_mode_request_count"], 2);
        let fresh = radio.request(1, "fresh", false, 5678).unwrap();
        assert_eq!(fresh["is_first_request"], true);
        assert_eq!(fresh["feed_preference"]["preference_mode"], "fresh");
        assert_eq!(fresh["feed_preference"]["total_request_count"], 3);
        let new = radio.request(2, "default", false, 6000).unwrap();
        assert_eq!(new["feed_preference"]["total_request_count"], 1);
        assert!(new["feed_preference"]["preference_mode"].is_null());
        assert!(radio.request(2, "invalid", true, 0).is_err());
    }

    #[test]
    fn switching_modes_while_another_queue_is_refilling_keeps_both_batches_independent() {
        let mut radio = RadioState::default();
        radio.request(1, "25", true, 100).unwrap();
        radio.accepted("25", radio.total);
        radio.request(1, "fresh", true, 200).unwrap();
        let fresh = radio.total;
        let refill = radio.request(1, "25", false, 300).unwrap();
        assert_eq!(refill["feed_preference"]["current_mode_request_count"], 2);
        radio.accepted("25", radio.total);
        radio.accepted("fresh", fresh);
        let next = radio.request(1, "fresh", false, 400).unwrap();
        assert_eq!(next["feed_preference"]["current_mode_request_count"], 2);
    }

    #[test]
    fn feed_tracks_retain_platform_identity_and_metadata() {
        let track = json!({"base_info":{"id":"7676337516358617115","name":" 测试 ","duration_ms":"237336"},
            "related_info":{"artist_links":[{"name":"歌手甲"},{"simple_display_name":"歌手乙"}]}});
        let tracks = parse_tracks(&json!({"items":[{"type":"ad"},{"entity":{"media":{"track_entity":track}}},{"track":track}]})).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].source_label(), "汽水音乐");
        assert_eq!(tracks[0].artist, "歌手甲 / 歌手乙");
        assert_eq!(tracks[0].duration, Some(Duration::from_millis(237336)));
        assert!(parse_tracks(&json!({})).is_err());
    }
}
