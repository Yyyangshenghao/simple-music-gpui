//! 网易账号红心与收藏到歌单（账号写入）。请求绑定发起时的账号 epoch；
//! 接口路径与参数对照 NeteaseCloudMusicApi 的 like / likelist / playlist_tracks 模块（MIT）。
use super::account::{UserPlaylist, map_playlist, netease_uid};
use super::catalog::valid_id;
use super::{OnlineSource, Providers, Value, json, netease, netease_raw};
use crate::domain::NeteaseSongId;
use std::collections::HashSet;

const MAX_LIKED: usize = 50_000;
const COLLECT_LIMIT: usize = 1000;

impl Providers {
    fn netease_cookie(&self, epoch: u64) -> Result<String, String> {
        let session = self.session_for(OnlineSource::Netease, epoch)?;
        if session.cookie.is_empty() {
            return Err("请先在账号面板登录网易云".into());
        }
        Ok(session.cookie)
    }

    /// 账号红心歌曲 ID 集合（无序）；只用于显示当前曲目的红心状态。
    pub fn netease_liked_ids(&self, epoch: u64) -> Result<HashSet<String>, String> {
        let cookie = self.netease_cookie(epoch)?;
        let user = netease_uid(&cookie)?;
        let value = netease("/api/song/like/get", json!({ "uid": user }), &cookie)?;
        liked_ids(&value)
    }

    /// 红心或取消红心；平台回执 200 才算成功。
    pub fn netease_set_liked(
        &self,
        song: &NeteaseSongId,
        like: bool,
        epoch: u64,
    ) -> Result<(), String> {
        let cookie = self.netease_cookie(epoch)?;
        let (value, _) = netease_raw(
            "/api/radio/like",
            json!({ "alg": "itembased", "trackId": song.as_str(), "like": like, "time": "3" }),
            &cookie,
        )?;
        match value["code"].as_i64() {
            Some(200) => Ok(()),
            Some(301) => Err("网易云登录已失效，请重新登录后再红心".into()),
            code => Err(format!(
                "网易云未接受红心操作（{}），请稍后重试",
                code.unwrap_or(-1)
            )),
        }
    }

    /// 可收藏的目标：本人创建的歌单，去掉「我喜欢的音乐」（由红心维护）。
    pub fn netease_collect_targets(&self, epoch: u64) -> Result<Vec<UserPlaylist>, String> {
        let cookie = self.netease_cookie(epoch)?;
        let user = netease_uid(&cookie)?;
        let value = netease(
            "/api/user/playlist",
            json!({ "uid": user, "limit": COLLECT_LIMIT, "offset": 0, "includeVideo": false }),
            &cookie,
        )?;
        let items = value["playlist"]
            .as_array()
            .ok_or("网易云未返回账号歌单，请检查登录状态")?;
        Ok(collect_targets(items, &user))
    }

    /// 把歌曲加入本人创建的歌单；已存在时明确提示，不当作失败重试。
    pub fn netease_collect(
        &self,
        playlist: &str,
        song: &NeteaseSongId,
        epoch: u64,
    ) -> Result<(), String> {
        let playlist = valid_id(playlist).ok_or("歌单 ID 无效")?;
        let cookie = self.netease_cookie(epoch)?;
        let (value, _) = netease_raw(
            "/api/playlist/manipulate/tracks",
            json!({
                "op": "add", "pid": playlist,
                "trackIds": json!([song.as_str()]).to_string(), "imme": "true"
            }),
            &cookie,
        )?;
        match value["code"].as_i64() {
            Some(200) => Ok(()),
            Some(502) => Err("这首歌已在该歌单中".into()),
            Some(301) => Err("网易云登录已失效，请重新登录后再收藏".into()),
            code => Err(format!(
                "网易云未接受收藏（{}），歌单可能已满或无权修改",
                code.unwrap_or(-1)
            )),
        }
    }
}

fn liked_ids(value: &Value) -> Result<HashSet<String>, String> {
    let ids = value["ids"]
        .as_array()
        .ok_or("网易云未返回红心列表，请检查登录状态")?;
    Ok(ids
        .iter()
        .take(MAX_LIKED)
        .filter_map(super::id_text)
        .filter_map(|id| valid_id(&id))
        .collect())
}

fn collect_targets(items: &[Value], user: &str) -> Vec<UserPlaylist> {
    items
        .iter()
        .filter(|item| super::id_text(&item["creator"]["userId"]).as_deref() == Some(user))
        .filter(|item| item["specialType"].as_i64() != Some(5))
        .filter_map(|item| map_playlist(OnlineSource::Netease, item, false))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liked_ids_accept_numbers_and_skip_invalid_entries() {
        let ids = liked_ids(&json!({"code": 200, "ids": [123, "456", "x", 0]})).unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("123") && ids.contains("456"));
        assert!(liked_ids(&json!({"code": 200})).is_err());
    }

    #[test]
    fn collect_targets_keep_only_own_playlists_without_the_liked_list() {
        let items = [
            json!({"id": 1, "name": "我喜欢的音乐", "specialType": 5, "creator": {"userId": 9}}),
            json!({"id": 2, "name": "自建", "specialType": 0, "creator": {"userId": 9}}),
            json!({"id": 3, "name": "收藏的", "subscribed": true, "creator": {"userId": 8}}),
        ];
        let targets = collect_targets(&items, "9");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "2");
    }
}
