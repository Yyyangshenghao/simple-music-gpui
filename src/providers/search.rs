//! 搜索页的平台热搜词；公开榜单只作快捷填词，不携带账号凭据，失败不影响登录态。
use super::{OnlineSource, Providers, Value, json, netease, qq_request};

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
