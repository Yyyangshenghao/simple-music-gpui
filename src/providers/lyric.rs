use super::{OnlineTrack, Providers, client, json, netease, qq_request, read_json};
use crate::lyrics::{Lyrics, decode_qq_plain_text, decode_qq_text};

impl Providers {
    pub fn lyrics(&self, track: &OnlineTrack, expected_epoch: u64) -> Result<Lyrics, String> {
        let source = track.source();
        let session = self.session_for(source, expected_epoch)?;
        let lyrics = match track {
            OnlineTrack::Netease { song_id } => {
                let value = netease(
                    "/api/song/lyric",
                    json!({"id": song_id.as_str(), "tv": -1, "lv": -1, "rv": -1, "kv": -1, "_nmclfl": 1}),
                    &session.cookie,
                )?;
                Lyrics::parse(
                    value["lrc"]["lyric"].as_str().unwrap_or_default(),
                    value["tlyric"]["lyric"].as_str().unwrap_or_default(),
                    value["romalrc"]["lyric"].as_str().unwrap_or_default(),
                )?
            }
            OnlineTrack::Qq {
                song_mid, song_id, ..
            } => {
                let mut param = json!({"songMID": song_mid.as_str()});
                if let Some(id) = song_id
                    .as_ref()
                    .and_then(|id| id.as_str().parse::<u64>().ok())
                {
                    param["songID"] = id.into();
                }
                let modern = qq_request(&json!({"comm": {"ct": 24, "cv": 0}, "lyric": {
                    "module": "music.musichallSong.PlayLyricInfo", "method": "GetPlayLyricInfo", "param": param
                }}), &session.cookie).and_then(|value| {
                    if value["code"].as_i64().unwrap_or(-1) != 0 || value["lyric"]["code"].as_i64().unwrap_or(-1) != 0 {
                        return Err("QQ 歌词接口返回失败".to_string());
                    }
                    let data = &value["lyric"]["data"];
                    Lyrics::parse(&decode_qq_text(data["lyric"].as_str().unwrap_or_default()),
                        &decode_qq_text(data["trans"].as_str().unwrap_or_default()),
                        &decode_qq_text(data["roma"].as_str().unwrap_or_default()))
                });
                if !self.is_current(source, session.epoch) {
                    return Err("账号会话已变化，请重新载入歌词".into());
                }
                match modern {
                    Ok(lyrics) if !lyrics.is_empty() => lyrics,
                    result => {
                        // 固定官方只读端点，不跟随重定向，不展开用户提供的任意 URL。
                        let mut request = client()?
                            .get("https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg")
                            .header("Referer", "https://y.qq.com/portal/player.html")
                            .query(&[
                                ("songmid", song_mid.as_str()),
                                ("songtype", "0"),
                                ("format", "json"),
                                ("nobase64", "1"),
                                ("g_tk", "5381"),
                                ("loginUin", "0"),
                                ("hostUin", "0"),
                                ("inCharset", "utf8"),
                                ("outCharset", "utf-8"),
                                ("notice", "0"),
                                ("platform", "yqq.json"),
                                ("needNewCode", "0"),
                            ]);
                        if !session.cookie.is_empty() {
                            request = request.header("Cookie", session.cookie.as_str());
                        }
                        let legacy = request
                            .send()
                            .map_err(|_| "QQ 歌词请求失败或超时".to_string())
                            .and_then(read_json)
                            .and_then(|value| {
                                if value["retcode"]
                                    .as_i64()
                                    .or_else(|| value["code"].as_i64())
                                    .unwrap_or(-1)
                                    != 0
                                {
                                    return Err("QQ 普通歌词接口返回失败".to_string());
                                }
                                Lyrics::parse(
                                    &decode_qq_plain_text(
                                        value["lyric"].as_str().unwrap_or_default(),
                                    ),
                                    &decode_qq_plain_text(
                                        value["trans"]
                                            .as_str()
                                            .or_else(|| value["tlyric"].as_str())
                                            .unwrap_or_default(),
                                    ),
                                    "",
                                )
                            });
                        match legacy {
                            Ok(lyrics) => lyrics,
                            Err(_) if result.is_ok() => Lyrics::default(),
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
        };
        if !self.is_current(source, session.epoch) {
            return Err("账号会话已变化，请重新载入歌词".into());
        }
        Ok(lyrics)
    }
}
