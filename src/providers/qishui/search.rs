//! 汽水歌曲搜索与歌词候选共用车机游客请求。
use super::{Value, guest_read, json, modes::parse_catalog_track, search_id};
use crate::{
    library::{AudioInput, Track},
    providers::SEARCH_QUERY_MAX_CHARS,
};
use std::collections::HashSet;

pub(crate) fn guest_search(query: &str) -> Result<Value, String> {
    let search_id = search_id()?;
    guest_read(
        "/search/",
        json!({
            "q": query, "cursor": "0", "search_id": search_id, "from_search_id": search_id,
            "search_method": "input", "search_type": "track", "search_scene": "normal",
            "scene_name": "search", "ab_param": "", "last_viewed_media": {}
        }),
    )
}

fn search_items(data: &Value) -> Option<&[Value]> {
    let groups = data["result_groups"].as_array()?;
    if groups.is_empty() {
        return Some(&[]);
    }
    let group = groups.iter().find(|group| group["id"] == "tracks")?;
    group["data"].as_array().map(Vec::as_slice)
}

pub(crate) fn search_songs(query: &str) -> Result<Vec<Track>, String> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > SEARCH_QUERY_MAX_CHARS {
        return Err(format!("请输入 1～{SEARCH_QUERY_MAX_CHARS} 个字符的关键词"));
    }
    parse_songs(&guest_search(query)?)
}

fn parse_songs(data: &Value) -> Result<Vec<Track>, String> {
    let items = search_items(data).ok_or("汽水音乐未返回歌曲搜索结果")?;
    let mut seen = HashSet::new();
    let tracks: Vec<_> = items
        .iter()
        .filter_map(parse_catalog_track)
        .filter(|track| match &track.input {
            AudioInput::Qishui(id) => seen.insert(id.clone()),
            _ => false,
        })
        .take(30)
        .collect();
    if !items.is_empty() && tracks.is_empty() {
        return Err("汽水音乐未返回可识别的歌曲".into());
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_maps_unique_qishui_tracks() {
        let row = json!({"entity": {"track": {
            "base_info": {"id": "7678897838486882344", "name": "晴天", "duration_ms": 269000},
            "related_info": {"artist_links": [{"name": "周杰伦"}]},
            "display_info": {"cover_url": {"uri": "tos/abc", "urls": ["https://p3-luna.douyinpic.com/img/"]}}
        }}});
        let result = parse_songs(&json!({"result_groups": [
            {"id": "albums", "data": []}, {"id": "tracks", "data": [row.clone(), row, {}]}
        ]}))
        .unwrap();
        assert_eq!(result.len(), 1);
        let track = &result[0];
        assert!(
            matches!(&track.input, AudioInput::Qishui(id) if id.as_str() == "7678897838486882344")
        );
        assert_eq!(track.title, "晴天");
        assert_eq!(track.artist, "周杰伦");
        assert_eq!(track.duration, Some(std::time::Duration::from_secs(269)));
        assert!(track.cover_url.is_some());
    }

    #[test]
    fn empty_search_is_distinct_from_malformed_response() {
        assert!(
            parse_songs(&json!({"result_groups": []}))
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_songs(&json!({"result_groups": [{"id": "tracks", "data": []}]}))
                .unwrap()
                .is_empty()
        );
        assert!(parse_songs(&json!({})).is_err());
        assert!(parse_songs(&json!({"result_groups": [{"id": "tracks", "data": [{}]}]})).is_err());
    }

    #[test]
    #[ignore = "显式公开平台检查：游客车机歌曲搜索"]
    fn live_qishui_song_search() {
        let tracks = search_songs("周杰伦").expect("汽水搜索接口可用");
        assert!(!tracks.is_empty());
        assert!(
            tracks
                .iter()
                .all(|track| matches!(track.input, AudioInput::Qishui(_)))
        );
        assert!(tracks.iter().any(|track| track.cover_url.is_some()));
    }
}
