//! 汽水公开试听与播放，接口字段参考原项目 server/lib/qishui-client.ts。
use super::{
    BufferedAudio, Candidate, MediaOrigin, buffer_candidates, client, download, media_url, number,
    read_json,
};
use crate::domain::QishuiTrackId;
use reqwest::Url;
use serde_json::Value;
use std::sync::Arc;

const QISHUI_TRACK: &str = "https://beta-luna.douyin.com/luna/h5/seo_track";
const QISHUI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

pub(super) fn public_json(url: Url) -> Result<Value, String> {
    let response = client()?
        .get(url)
        .header("User-Agent", QISHUI_UA)
        .header("Accept", "application/json")
        .send()
        .map_err(|_| "汽水音乐请求失败或超时".to_owned())?;
    let value = read_json(response)?;
    let code = value["status_code"]
        .as_i64()
        .or_else(|| value["status_info"]["status_code"].as_i64())
        .unwrap_or(0);
    if code != 0 {
        return Err(format!("汽水音乐返回失败（{code}）"));
    }
    Ok(value)
}

pub(crate) fn detail(id: &str) -> Result<Value, String> {
    let mut url = Url::parse(QISHUI_TRACK).expect("fixed endpoint");
    url.query_pairs_mut()
        .append_pair("track_id", id)
        .append_pair("device_platform", "web");
    public_json(url)
}

fn player_info(detail: &Value) -> Result<Url, String> {
    let raw = detail["track_player"]["url_player_info"]
        .as_str()
        .ok_or("汽水未提供公开播放信息")?;
    Url::parse(raw)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("vod-luna.douyin.com")
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
        })
        .ok_or_else(|| "汽水播放信息地址无效".into())
}

fn candidates(detail: &Value, player: &Value) -> Result<Vec<Candidate>, String> {
    let track = &detail["seo_track"]["track"];
    let full_seconds = number(&track["duration"])
        .filter(|value| *value > 0.0)
        .map(|ms| ms / 1000.0);
    let vip = track["label_info"]["only_vip_playable"].as_bool() == Some(true);
    let infos = player["Result"]["Data"]["PlayInfoList"]
        .as_array()
        .ok_or("汽水未返回可播放的音频")?;
    let mut candidates = Vec::new();
    for (level, label) in [
        ("highest", "256k AAC"),
        ("higher", "128k AAC"),
        ("medium", "64k AAC"),
    ] {
        for info in infos
            .iter()
            .filter(|info| info["Quality"].as_str() == Some(level))
        {
            if !info["PlayAuth"].is_null() && info["PlayAuth"].as_str() != Some("") {
                continue;
            }
            let trial = vip
                || full_seconds
                    .zip(number(&info["Duration"]))
                    .is_some_and(|(full, length)| length > 0.0 && length + 5.0 < full);
            for field in ["MainPlayUrl", "BackupPlayUrl"] {
                let Some(url) = info[field]
                    .as_str()
                    .and_then(|raw| media_url(raw, MediaOrigin::Qishui).ok())
                else {
                    continue;
                };
                if !candidates
                    .iter()
                    .any(|existing: &Candidate| existing.url == url)
                {
                    candidates.push(Candidate {
                        url,
                        quality: label.into(),
                        trial,
                    });
                }
                if candidates.len() >= 6 {
                    return Ok(candidates);
                }
            }
        }
    }
    if candidates.is_empty() {
        Err("汽水未提供可直接播放的公开音频，歌曲可能受会员或版权限制".into())
    } else {
        Ok(candidates)
    }
}

pub(crate) fn buffer(
    id: &QishuiTrackId,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<BufferedAudio, String> {
    if cancelled() {
        return Err("播放请求已取消".into());
    }
    let detail = detail(id.as_str())?;
    if cancelled() {
        return Err("播放请求已取消".into());
    }
    let player = public_json(player_info(&detail)?)?;
    let candidates = candidates(&detail, &player)?;
    let cancelled: super::spool::ReadCancellation = Arc::new(cancelled);
    buffer_candidates(candidates, cancelled.clone(), |candidate| {
        download(
            candidate,
            MediaOrigin::Qishui,
            &cancelled,
            cancelled.clone(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "公开联网检查：从游客默认听歌模式取曲并解码公开音频"]
    fn live_qishui_mode_track_decodes() {
        let account = crate::providers::qishui::QishuiAccount::default();
        let tracks = account
            .mode_tracks(account.mode_epoch(), "default", true)
            .expect("读取汽水默认模式");
        for track in tracks.iter().take(5) {
            let crate::library::AudioInput::Qishui(id) = &track.input else {
                panic!("模式曲目的来源身份错误");
            };
            if let Ok(audio) = buffer(id, || false) {
                let mut decoder = audio.file.decoder().expect("播放缓冲可重新解码");
                assert!(
                    decoder
                        .by_ref()
                        .take(1_000_000)
                        .any(|sample| sample.abs() > 0.001),
                    "应有非静音采样"
                );
                return;
            }
        }
        panic!("前五首均未取得可解码公开音频");
    }

    #[test]
    fn public_streams_filter_rights_and_hosts_and_preserve_quality_and_trial() {
        let detail = json!({"seo_track":{"track":{"duration":"200000"}}});
        let player = json!({"Result":{"Data":{"PlayInfoList":[
            {"Quality":"medium","MainPlayUrl":"https://v3-luna.douyinvod.com/medium","Duration":"200"},
            {"Quality":"higher","MainPlayUrl":"https://v3-luna.douyinvod.com/higher","Duration":60},
            {"Quality":"highest","MainPlayUrl":"https://v3-luna.douyinvod.com/encrypted","PlayAuth":"required"},
            {"Quality":"highest","MainPlayUrl":"https://v3-luna.douyinvod.com.evil.test/a",
                "BackupPlayUrl":"https://v3-luna.douyinvod.com/backup","Duration":199}
        ]}}});
        let actual = candidates(&detail, &player).unwrap();
        assert_eq!(
            actual
                .iter()
                .map(|item| (&*item.quality, item.url.path(), item.trial))
                .collect::<Vec<_>>(),
            [
                ("256k AAC", "/backup", false),
                ("128k AAC", "/higher", true),
                ("64k AAC", "/medium", false)
            ]
        );
        let vip = json!({"seo_track":{"track":{"label_info":{"only_vip_playable":true}}}});
        assert!(
            candidates(&vip, &player)
                .unwrap()
                .iter()
                .all(|item| item.trial)
        );
        for url in [
            "https://vod-luna.douyin.com.evil.test/",
            "http://vod-luna.douyin.com/",
            "https://user@vod-luna.douyin.com/",
            "https://vod-luna.douyin.com:444/",
        ] {
            assert!(player_info(&json!({"track_player":{"url_player_info":url}})).is_err());
        }
        let protected = json!({"Result":{"Data":{"PlayInfoList":[{"Quality":"highest","MainPlayUrl":"https://v3-luna.douyinvod.com/x","PlayAuth":"required"}]}}});
        assert!(candidates(&detail, &protected).is_err());
    }
}
