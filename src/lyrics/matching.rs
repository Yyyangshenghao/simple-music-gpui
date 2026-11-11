//! 同录音判定：标题主体、版本标记、艺人与时长分项计分（移植自旧版 track-match）。
//! 当前曲目没有专辑与 ISRC，评分只用标题、艺人、时长；任何硬冲突都返回 `None`，禁止自动套用。
use std::time::Duration;

/// 自动套用歌词所需的最低分。
pub const THRESHOLD: u8 = 80;
/// 缺少时长无法排除不同录音，分数封顶（自动匹配另外要求时长）。
const NO_DURATION_MAX: u8 = 85;
/// 不知道歌手（如本地文件名只有歌名）时只能供手动挑选。
const NO_ARTIST_MAX: u8 = 70;

/// 版本标记：两边集合必须完全一致，现场版、伴奏、翻唱等互不替代。
const VERSION_TAGS: &[(u32, &[&str])] = &[
    (1 << 0, &["live", "现场", "演唱会"]),
    (
        1 << 1,
        &[
            "instrumental",
            "karaoke",
            "伴奏",
            "inst",
            "off vocal",
            "offvocal",
            "纯音乐",
        ],
    ),
    (1 << 2, &["remix", "mix", "混音版"]),
    (1 << 3, &["cover", "翻唱", "翻自", "男声版", "女声版"]),
    (1 << 4, &["remaster", "remastered", "重制"]),
    (1 << 5, &["acoustic", "不插电"]),
    (1 << 6, &["demo"]),
    (
        1 << 7,
        &[
            "sped up",
            "spedup",
            "slowed",
            "nightcore",
            "加速",
            "减速",
            "降速",
            "升调",
            "降调",
            "倍速",
        ],
    ),
    (1 << 8, &["dj"]),
    (
        1 << 9,
        &[
            "radio edit",
            "extended",
            "short ver",
            "short version",
            "tv size",
            "tv ver",
            "tv version",
            "剪辑版",
        ],
    ),
    (
        1 << 10,
        &[
            "taylor's version",
            "taylor’s version",
            "taylors version",
            "re-recorded",
            "rerecorded",
            "重录",
        ],
    ),
    (
        1 << 11,
        &[
            "piano ver",
            "piano version",
            "orchestra ver",
            "orchestral ver",
            "orchestra version",
            "orchestral version",
            "钢琴版",
            "吉他版",
            "交响版",
        ],
    ),
    (
        1 << 12,
        &["japanese ver", "japanese version", "日文版", "日语版"],
    ),
    (
        1 << 13,
        &["korean ver", "korean version", "韩文版", "韩语版"],
    ),
    (
        1 << 14,
        &["english ver", "english version", "英文版", "英语版"],
    ),
    (1 << 15, &["cantonese ver", "cantonese version", "粤语版"]),
    (
        1 << 16,
        &[
            "chinese ver",
            "chinese version",
            "mandarin ver",
            "mandarin version",
            "国语版",
            "中文版",
            "华语版",
        ],
    ),
];
/// 前面不能紧跟字母或数字的标记，避免「少女版图」这类正文误判。
const STANDALONE_COVER: &[&str] = &["男版", "女版"];
/// 不影响录音身份的括注：feat、Explicit、影视宣传语等。其余括注（Reprise、Part 2…）保留比对。
const NOISE_WORDS: &[&str] = &[
    "feat",
    "ft",
    "featuring",
    "explicit",
    "clean",
    "deluxe",
    "album ver",
    "album version",
    "single ver",
    "single version",
    "original ver",
    "original version",
    "ost",
];
const NOISE_TEXT: &[&str] = &[
    "主题曲",
    "插曲",
    "片头曲",
    "片尾曲",
    "推广曲",
    "宣传曲",
    "印象曲",
    "角色曲",
    "原声带",
    "from \"",
    "from “",
    "from 《",
    "《",
];

/// 宽字符转半角，各式括号统一成半角圆括号。
fn fold(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '（' | '【' | '［' | '〔' => '(',
            '）' | '】' | '］' | '〕' => ')',
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '[' => '(',
            ']' => ')',
            _ => c,
        })
        .collect()
}

/// 比对用归一化：宽字符、大小写、标点、符号与空白差异都不计。
pub fn normalize(value: &str) -> String {
    fold(value)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// 标题比对键：去掉括注后归一化，供识别署名标题行。
pub fn title_key(value: &str) -> String {
    normalize(&remove_segments(&fold(value), |_| true))
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// ASCII 关键词按单词边界匹配；中文关键词直接包含即可。
fn has_word(haystack: &str, needle: &str) -> bool {
    find_words(haystack, needle).next().is_some()
}

fn find_words<'a>(haystack: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    let ascii = needle.is_ascii();
    haystack.match_indices(needle).filter_map(move |(at, _)| {
        if !ascii {
            return Some(at);
        }
        let before = haystack[..at].chars().next_back().is_some_and(is_word_char);
        let after = haystack[at + needle.len()..]
            .chars()
            .next()
            .is_some_and(is_word_char);
        (!before && !after).then_some(at)
    })
}

fn version_tags(title: &str) -> u32 {
    let text = fold(title).to_lowercase();
    let mut tags = VERSION_TAGS
        .iter()
        .filter(|(_, words)| words.iter().any(|word| has_word(&text, word)))
        .fold(0, |tags, (tag, _)| tags | tag);
    let standalone = STANDALONE_COVER.iter().any(|word| {
        text.match_indices(word).any(|(at, _)| {
            !text[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
        })
    });
    if standalone {
        tags |= 1 << 3;
    }
    tags
}

/// 去掉满足条件的 `(…)` 括注，不处理嵌套。
fn remove_segments(text: &str, remove: impl Fn(&str) -> bool) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let segment = &rest[open..=open + close];
        output.push_str(&rest[..open]);
        output.push(' ');
        if !remove(segment) {
            output.push_str(segment);
        }
        rest = &rest[open + close + 1..];
    }
    output.push_str(rest);
    output
}

/// 「 - X」后缀等同括注 X。
fn dash_to_segment(text: &str) -> String {
    match [" - ", " – ", " — "]
        .iter()
        .filter_map(|dash| text.find(dash).map(|at| (at, dash.len())))
        .min_by_key(|(at, _)| *at)
    {
        Some((at, len)) if at > 0 => format!("{} ({})", &text[..at], text[at + len..].trim()),
        _ => text.to_string(),
    }
}

/// 去掉括注外的「feat. X」：一直删到下一个括注或结尾。
fn remove_featuring(text: &str) -> String {
    let mut depth = 0;
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() && depth == 0 && at > 0 => {
                let rest = &text[at + c.len_utf8()..];
                let token = rest.split_whitespace().next().unwrap_or("");
                let featuring = matches!(
                    token.to_lowercase().as_str(),
                    "feat" | "feat." | "ft" | "ft." | "featuring"
                );
                if featuring && rest.trim_start().len() > token.len() {
                    let end = text[at..]
                        .find('(')
                        .map_or(text.len(), |offset| at + offset);
                    return format!("{} {}", &text[..at], &text[end..]);
                }
            }
            _ => {}
        }
    }
    text.to_string()
}

fn is_noise_segment(segment: &str) -> bool {
    NOISE_WORDS.iter().any(|word| has_word(segment, word))
        || NOISE_TEXT.iter().any(|word| segment.contains(word))
}

/// 标题主体：去掉版本括注（另由版本标记把关）、不影响录音身份的括注、feat 与版本词。
fn title_body(name: &str) -> String {
    let text = remove_featuring(&dash_to_segment(&fold(name))).to_lowercase();
    let mut text = remove_segments(&text, |segment| {
        is_noise_segment(segment) || version_tags(segment) != 0
    });
    for (_, words) in VERSION_TAGS {
        for word in *words {
            let hits: Vec<usize> = find_words(&text, word).collect();
            for at in hits.into_iter().rev() {
                text.replace_range(at..at + word.len(), " ");
            }
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn base_title(name: &str) -> String {
    let body = normalize(&title_body(name));
    if body.is_empty() {
        normalize(name)
    } else {
        body
    }
}

/// 降级搜索用的标题：保留原文字，只去掉括注、feat 与「 - X」后缀。
pub fn search_title(name: &str) -> String {
    let text = fold(name);
    let text = [" - ", " – ", " — "]
        .iter()
        .filter_map(|dash| text.find(dash))
        .min()
        .filter(|at| *at > 0)
        .map_or(text.as_str(), |at| &text[..at])
        .to_string();
    let text = remove_segments(&remove_featuring(&text), |_| true);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        name.trim().to_string()
    } else {
        text
    }
}

/// 拆分合唱署名：`/ 、 , & × ;` 以及 feat、with、x 等连接词。
fn split_artists(value: &str) -> Vec<String> {
    let mut names = Vec::new();
    for part in fold(value).split(['/', '、', ',', '，', '&', '×', ';', '；']) {
        let mut current: Vec<&str> = Vec::new();
        for word in part.split_whitespace() {
            if matches!(
                word.to_lowercase().as_str(),
                "feat" | "feat." | "ft" | "ft." | "featuring" | "with" | "x"
            ) {
                if !current.is_empty() {
                    names.push(current.join(" "));
                }
                current.clear();
            } else {
                current.push(word);
            }
        }
        if !current.is_empty() {
            names.push(current.join(" "));
        }
    }
    names
}

pub fn primary_artist(value: &str) -> String {
    split_artists(value).into_iter().next().unwrap_or_default()
}

/// 每位艺人的主名与别名。平台常在主名后附加别名括注（「周杰伦 (Jay Chou)」），
/// 中外文连写的署名（「G.E.M.邓紫棋」）也拆成两部分作别名，只用于跨语言署名。
struct Artists {
    names: Vec<String>,
    aliases: Vec<String>,
}

impl Artists {
    fn of(value: &str) -> Self {
        let mut names = Vec::new();
        let mut aliases = Vec::new();
        for raw in split_artists(value) {
            let primary = normalize(&remove_segments(&raw, |_| true));
            let full = normalize(&raw);
            let name = if primary.is_empty() {
                full.clone()
            } else {
                primary
            };
            if name.is_empty() || names.contains(&name) {
                continue;
            }
            let mut rest = raw.as_str();
            while let Some(open) = rest.find('(') {
                let Some(close) = rest[open..].find(')') else {
                    break;
                };
                let alias = normalize(&rest[open + 1..open + close]);
                if !alias.is_empty() {
                    aliases.push(alias);
                }
                rest = &rest[open + close + 1..];
            }
            let latin: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
            let other: String = name
                .chars()
                .filter(|c| !c.is_ascii_alphanumeric())
                .collect();
            if !latin.is_empty() && !other.is_empty() {
                if other.chars().count() >= 2 {
                    aliases.push(other);
                }
                if latin.len() >= 3 {
                    aliases.push(latin);
                }
            }
            names.push(name);
        }
        Self { names, aliases }
    }
}

/// 艺人重合度（0–1）与是否只靠别名对上；无交集返回 `None`。
fn artist_match(origin: &Artists, candidate: &Artists) -> Option<(f32, bool)> {
    let direct = origin
        .names
        .iter()
        .filter(|name| candidate.names.contains(name))
        .count();
    let overlap = if direct > 0 {
        direct
    } else {
        let left = origin
            .names
            .iter()
            .filter(|name| candidate.aliases.contains(name))
            .count();
        let right = candidate
            .names
            .iter()
            .filter(|name| origin.aliases.contains(name))
            .count();
        // 两边都用别名对上（「周杰伦 (Jay Chou)」对「Jay Chou」以外的同名写法）。
        let both = origin
            .aliases
            .iter()
            .filter(|alias| candidate.aliases.contains(alias))
            .count()
            .min(origin.names.len());
        left.max(right).max(both)
    };
    if overlap == 0 {
        return None;
    }
    let (small, large) = (
        origin.names.len().min(candidate.names.len()),
        origin.names.len().max(candidate.names.len()),
    );
    // 一方的艺人全部出现在另一方（合唱版多署了一位）视为一致，否则按重合比例计分。
    let value = if overlap >= small {
        1.0
    } else {
        0.5 + 0.5 * overlap as f32 / large as f32
    };
    Some(if direct > 0 {
        (value, false)
    } else {
        (value * 0.8, true)
    })
}

/// 编辑距离相似度（0–1），只用于较长标题的个别错字。
fn similarity(a: &str, b: &str) -> f32 {
    let x: Vec<char> = a.chars().collect();
    let y: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=y.len()).collect();
    for (i, cx) in x.iter().enumerate() {
        let mut current = vec![i + 1; y.len() + 1];
        for (j, cy) in y.iter().enumerate() {
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + usize::from(cx != cy));
        }
        previous = current;
    }
    1.0 - previous[y.len()] as f32 / x.len().max(y.len()).max(1) as f32
}

fn digits(value: &str) -> Vec<&str> {
    value
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .collect()
}

/// 时长差分档计分；超过 3 秒视为不同录音。
fn duration_value(origin: Duration, candidate: Duration) -> Option<f32> {
    match origin.abs_diff(candidate).as_millis() {
        0..=300 => Some(1.0),
        301..=700 => Some(0.9),
        701..=1500 => Some(0.75),
        1501..=3000 => Some(0.5),
        _ => None,
    }
}

/// 一首歌的比对身份。
pub struct Identity<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub duration: Option<Duration>,
}

/// 保守的同曲评分（0–100）；返回 `None` 表示存在硬冲突。
/// 硬冲突：标题主体不同、版本标记不同、艺人无交集、时长相差超过 3 秒；
/// 只靠别名对上艺人时时长须相差 1.5 秒以内。
pub fn score(origin: &Identity, candidate: &Identity) -> Option<u8> {
    let origin_title = normalize(origin.title);
    let candidate_title = normalize(candidate.title);
    if origin_title.is_empty() || candidate_title.is_empty() {
        return None;
    }
    if version_tags(origin.title) != version_tags(candidate.title) {
        return None;
    }
    let duration = match origin.duration.zip(candidate.duration) {
        Some((a, b)) => Some(duration_value(a, b)?),
        None => None,
    };
    let close = duration.is_some_and(|value| value >= 0.75);
    let origin_base = base_title(origin.title);
    let candidate_base = base_title(candidate.title);
    let title = if origin_title == candidate_title {
        1.0
    } else if origin_base == candidate_base {
        0.9
    } else if close
        && origin_base
            .chars()
            .count()
            .min(candidate_base.chars().count())
            >= 6
        && digits(&origin_base) == digits(&candidate_base)
        && similarity(&origin_base, &candidate_base) >= 0.9
    {
        // 轻微差异只在较长标题、编号一致且时长接近时接受：短标题差一个字往往就是另一首歌。
        0.7
    } else {
        return None;
    };
    let origin_artists = Artists::of(origin.artist);
    let mut values = vec![title];
    let mut cap = if duration.is_some() {
        100
    } else {
        NO_DURATION_MAX
    };
    if origin_artists.names.is_empty() {
        cap = cap.min(NO_ARTIST_MAX);
    } else {
        let (artist, via_alias) = artist_match(&origin_artists, &Artists::of(candidate.artist))?;
        if via_alias && !close {
            return None;
        }
        values.push(artist);
    }
    values.extend(duration);
    let average = values.iter().sum::<f32>() / values.len() as f32;
    Some(((average * 100.0).round() as u8).min(cap))
}

/// 分级搜索词：完整标题 + 歌手 → 去掉括注与 feat 的标题 + 主歌手 → 只搜标题。
pub fn search_queries(title: &str, artist: &str) -> Vec<String> {
    let title = title.trim();
    if title.is_empty() {
        return Vec::new();
    }
    let short = search_title(title);
    let mut queries: Vec<String> = Vec::new();
    for query in [
        format!("{title} {}", artist.trim()),
        format!("{short} {}", primary_artist(artist)),
        short.clone(),
    ] {
        let query = query.trim().to_string();
        if !query.is_empty() && !queries.contains(&query) {
            queries.push(query);
        }
    }
    queries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id<'a>(title: &'a str, artist: &'a str, seconds: Option<f32>) -> Identity<'a> {
        Identity {
            title,
            artist,
            duration: seconds.map(Duration::from_secs_f32),
        }
    }

    #[test]
    fn same_recording_scores_high_and_versions_conflict() {
        let origin = id("晴天", "周杰伦", Some(269.0));
        assert_eq!(
            score(&origin, &id("晴天", "周杰伦", Some(269.2))),
            Some(100)
        );
        // 宽字符、括注 feat 与「 - 」后缀不影响主体。
        assert!(
            score(&origin, &id("晴天（Explicit）", "周杰伦", Some(269.5))).unwrap() >= THRESHOLD
        );
        for conflict in [
            id("晴天 (Live)", "周杰伦", Some(269.0)),
            id("晴天 (钢琴版)", "周杰伦", Some(269.0)),
            id("晴天（伴奏）", "周杰伦", Some(269.0)),
            id("晴天", "周杰伦", Some(275.0)),
            id("晴天", "哇欣", Some(269.0)),
            id("雨天", "周杰伦", Some(269.0)),
        ] {
            assert_eq!(score(&origin, &conflict), None, "{}", conflict.title);
        }
    }

    #[test]
    fn artist_aliases_and_featuring_are_understood() {
        let origin = id("光年之外", "G.E.M.邓紫棋", Some(235.0));
        assert!(score(&origin, &id("光年之外", "邓紫棋", Some(235.4))).unwrap() >= THRESHOLD);
        let qq = id("告白气球", "周杰伦 (Jay Chou)", Some(215.0));
        assert!(score(&qq, &id("告白气球", "Jay Chou", Some(215.2))).unwrap() >= THRESHOLD);
        // 只靠别名对上时时长必须接近。
        assert_eq!(score(&qq, &id("告白气球", "Jay Chou", Some(217.5))), None);
        let duet = id(
            "Stay - feat. Justin Bieber",
            "The Kid LAROI / Justin Bieber",
            Some(141.0),
        );
        assert!(score(&duet, &id("Stay", "The Kid LAROI", Some(141.0))).unwrap() >= THRESHOLD);
    }

    #[test]
    fn unknown_artist_or_duration_cannot_reach_auto_threshold_alone() {
        let local = id("晴天", "", Some(269.0));
        assert!(score(&local, &id("晴天", "周杰伦", Some(269.0))).unwrap() < THRESHOLD);
        let untimed = id("晴天", "周杰伦", None);
        assert!(score(&untimed, &id("晴天", "周杰伦", Some(269.0))).unwrap() <= 85);
        // 标题个别错字只在较长标题且时长接近时接受。
        let long = id("Bohemian Rhapsody Remastered", "Queen", Some(355.0));
        assert_eq!(
            score(&long, &id("Bohemian Rhapsody", "Queen", Some(355.0))),
            None
        );
        let typo = id("Somewhere Only We Know", "Keane", Some(237.0));
        assert!(score(&typo, &id("Somewhere Only We Knew", "Keane", Some(237.2))).is_some());
        assert_eq!(
            score(
                &id("Part 1", "A", Some(100.0)),
                &id("Part 2", "A", Some(100.0))
            ),
            None
        );
    }

    #[test]
    fn search_queries_step_down_from_full_to_plain_title() {
        assert_eq!(
            search_queries(
                "Stay (feat. Justin Bieber)",
                "The Kid LAROI / Justin Bieber"
            ),
            [
                "Stay (feat. Justin Bieber) The Kid LAROI / Justin Bieber",
                "Stay The Kid LAROI",
                "Stay"
            ]
        );
        assert_eq!(search_queries("晴天", ""), ["晴天"]);
        assert!(search_queries("  ", "x").is_empty());
        assert_eq!(title_key("晴天 (Live)"), "晴天");
    }
}
