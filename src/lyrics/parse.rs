//! 歌词解析：LRC、KRC（酷狗/汽水）与网易云 YRC，去掉首尾署名与占位行，并按时间对齐翻译、音译。
//! KRC 与 YRC 保留逐字时间，供当前句逐字填色；LRC 只有整句时间。
use super::{Origin, matching};
use base64::{Engine as _, engine::general_purpose};
use serde_json::Value;
use std::{ops::Range, time::Duration};

pub(super) const MAX_TEXT: usize = 256 * 1024;
const MAX_LINES: usize = 5000;
/// 翻译、音译与主句的最大时间差。
const ALIGN_TOLERANCE_MS: u64 = 500;
/// 开头最多认几行署名（含「歌名 - 歌手」标题行），结尾最多认几行。
const CREDIT_HEAD: usize = 12;
const CREDIT_TAIL: usize = 4;

#[derive(Default)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub plain: Vec<String>,
    /// 平台只给出「纯音乐，请欣赏」一类声明：不当作缺词，也不自动去别处搜。
    pub instrumental: bool,
    /// 歌词实际来自哪里；没有歌词时为空。
    pub origin: Option<Origin>,
}

pub struct LyricLine {
    pub time: Duration,
    pub text: String,
    pub translation: String,
    pub romanization: String,
    /// 逐字时间；只有整句时间的歌词为空。
    pub words: Vec<LyricWord>,
}

/// 一个字（或一段字）的演唱区间，`range` 为其在 `LyricLine::text` 中的字节范围。
#[derive(Clone, Debug, PartialEq)]
pub struct LyricWord {
    pub start: Duration,
    pub end: Duration,
    pub range: Range<usize>,
}

impl LyricLine {
    /// 间奏行：没有正文，界面画成三个圆点。
    pub fn interlude(&self) -> bool {
        self.text.is_empty()
    }

    /// 当前句的逐字填色：把每个字段的进度按字符摊开，返回尚未唱满的字符及其点亮程度（0～1）。
    /// 已唱满的字符不返回，沿用整句颜色。
    pub fn unsung(&self, clock: Duration) -> Vec<(Range<usize>, f32)> {
        let mut output = Vec::new();
        for word in &self.words {
            let Some(segment) = self.text.get(word.range.clone()) else {
                continue;
            };
            let progress = if clock >= word.end {
                1.0
            } else if clock <= word.start {
                0.0
            } else {
                (clock - word.start).as_secs_f32() / (word.end - word.start).as_secs_f32()
            };
            if progress >= 1.0 {
                continue;
            }
            let count = segment.chars().count() as f32;
            for (index, (at, c)) in segment.char_indices().enumerate() {
                let lit = (progress * count - index as f32).clamp(0.0, 1.0);
                if lit < 1.0 {
                    let start = word.range.start + at;
                    output.push((start..start + c.len_utf8(), lit));
                }
            }
        }
        output
    }

    /// 逐字填色是否还在进行：有逐字时间且最后一个字尚未唱完。
    pub fn singing(&self, clock: Duration) -> bool {
        self.words.last().is_some_and(|word| clock < word.end)
    }
}

pub(super) type TimedText = Vec<(i64, String)>;

/// 解析中的逐字区间，时间为毫秒。
#[derive(Clone, Debug)]
struct RawWord {
    start: i64,
    end: i64,
    range: Range<usize>,
}

/// 带逐字时间的一行：（行起点, 正文, 逐字区间）。
type WordLine = (i64, String, Vec<RawWord>);

impl Lyrics {
    /// 只根据已经读取的正文判断，搜索候选的来源不能代表实际格式。
    pub fn format_label(&self) -> &'static str {
        if self.instrumental {
            "纯音乐"
        } else if self.lines.iter().any(|line| !line.words.is_empty()) {
            "逐字"
        } else if !self.lines.is_empty() {
            "逐行"
        } else if !self.plain.is_empty() {
            "纯文本"
        } else {
            "无歌词"
        }
    }

    /// QQ QRC 的时间标签位于字后，字起点为绝对毫秒；正文可能包在 XML 属性内。
    pub(super) fn from_qrc(
        main: &str,
        translation: &str,
        romanization: &str,
        title: &str,
    ) -> Result<Self, String> {
        let main = parse_qrc_lines(main)?;
        let auxiliary = |text: &str| -> Result<TimedText, String> {
            let words = parse_qrc_lines(text)?;
            if words.is_empty() {
                parse_lrc(text).map(|(timed, _)| timed)
            } else {
                Ok(words
                    .into_iter()
                    .map(|(time, text, _)| (time, text))
                    .collect())
            }
        };
        Self::assemble(
            main,
            Vec::new(),
            // 翻译或音译损坏只影响该语言，不能把正常主词降级为逐行。
            auxiliary(translation).unwrap_or_default(),
            auxiliary(romanization).unwrap_or_default(),
            title,
        )
    }

    #[cfg(test)]
    pub fn parse(main: &str, translation: &str, romanization: &str) -> Result<Self, String> {
        Self::parse_titled(main, translation, romanization, "")
    }

    /// `title` 只用于识别开头「歌名 - 歌手」形式的标题行。
    pub(super) fn parse_titled(
        main: &str,
        translation: &str,
        romanization: &str,
        title: &str,
    ) -> Result<Self, String> {
        let (main, plain) = parse_lrc(main)?;
        let (translation, _) = parse_lrc(translation)?;
        let (romanization, _) = parse_lrc(romanization)?;
        // 只有时间没有正文的行是上一句的结束标记，由 `assemble` 换成间奏行或丢弃。
        let main = main
            .into_iter()
            .map(|(time, text)| (time, text, Vec::new()))
            .collect();
        Self::assemble(main, plain, translation, romanization, title)
    }

    /// 酷狗与汽水共用的 KRC 明文：`[行起点,行时长]<字偏移,字时长,0>字…`，
    /// 翻译与音译放在 `[language:Base64(JSON)]` 标签里，按行序与正文对应。
    pub(super) fn from_krc(text: &str, title: &str) -> Result<Self, String> {
        let (all, language) = parse_word_lines(text, ('<', '>'), true)?;
        let (translation, romanization) = language
            .map(|value| krc_language(&value, &all))
            .unwrap_or_default();
        let mut main: Vec<WordLine> = all
            .into_iter()
            .filter(|(_, text, _)| !text.trim().is_empty())
            .collect();
        main.sort_by_key(|(time, ..)| *time);
        Self::assemble(main, Vec::new(), translation, romanization, title)
    }

    /// 网易云 YRC：`[行起点,行时长](字起点,字时长,0)字…`，字起点为绝对时间；
    /// `{"t":…}` 形式的 JSON 署名行跳过。翻译、音译为普通 LRC，按时间对齐。
    /// 解析不出正文时返回空歌词，由调用方退回逐行 LRC。
    pub(super) fn from_yrc(
        main: &str,
        translation: &str,
        romanization: &str,
        title: &str,
    ) -> Result<Self, String> {
        let (all, _) = parse_word_lines(main, ('(', ')'), false)?;
        let mut main: Vec<WordLine> = all
            .into_iter()
            .filter(|(_, text, _)| !text.trim().is_empty())
            .collect();
        if main.is_empty() {
            return Ok(Self::default());
        }
        main.sort_by_key(|(time, ..)| *time);
        let (translation, _) = parse_lrc(translation)?;
        let (romanization, _) = parse_lrc(romanization)?;
        Self::assemble(main, Vec::new(), translation, romanization, title)
    }

    fn assemble(
        main: Vec<WordLine>,
        plain: Vec<String>,
        translation: TimedText,
        romanization: TimedText,
        title: &str,
    ) -> Result<Self, String> {
        fn timed(line: &(i64, String)) -> &str {
            &line.1
        }
        fn worded(line: &WordLine) -> &str {
            &line.1
        }
        let millis = |value: i64| Duration::from_millis(value.max(0) as u64);
        let breaks: Vec<Duration> = main
            .iter()
            .filter(|(_, text, _)| text.trim().is_empty())
            .map(|(time, ..)| millis(*time))
            .collect();
        let main: Vec<WordLine> = main
            .into_iter()
            .filter(|(_, text, _)| !text.trim().is_empty())
            .collect();
        let main = strip_credits(main, worded, title);
        let plain = strip_credits(plain, String::as_str, title);
        let translation = strip_credits(translation, timed, "");
        let romanization = strip_credits(romanization, timed, "");
        let texts: Vec<&str> = if main.is_empty() {
            plain.iter().map(String::as_str).collect()
        } else {
            main.iter().map(|(_, text, _)| text.as_str()).collect()
        };
        match placeholder(&texts) {
            Placeholder::Instrumental => {
                return Ok(Self {
                    instrumental: true,
                    ..Self::default()
                });
            }
            Placeholder::Missing => return Ok(Self::default()),
            Placeholder::None => {}
        }
        let translation = align(&main, &translation);
        let romanization = align(&main, &romanization);
        let mut lines = Vec::with_capacity(main.len());
        let mut display_bytes = 0;
        for (((time, text, words), translation), romanization) in
            main.into_iter().zip(translation).zip(romanization)
        {
            let line = LyricLine {
                time: millis(time),
                text,
                translation,
                romanization,
                words: words
                    .into_iter()
                    .map(|word| LyricWord {
                        start: millis(word.start),
                        end: millis(word.end.max(word.start)),
                        range: word.range,
                    })
                    .collect(),
            };
            display_bytes += line.text.len() + line.translation.len() + line.romanization.len();
            if display_bytes > MAX_TEXT * 4 {
                return Err("展开后的歌词超过 1 MiB，暂不载入".into());
            }
            lines.push(line);
        }
        Ok(Self {
            lines: with_interludes(lines, &breaks),
            plain,
            instrumental: false,
            origin: None,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.plain.is_empty()
    }

    /// 正偏移使歌词提前；小于第一句时保持无高亮。seek 向后时重新二分查找。
    pub fn current(&self, position: Duration, offset_ms: i32) -> Option<usize> {
        let clock = Self::clock(position, offset_ms)?;
        self.lines
            .partition_point(|line| line.time <= clock)
            .checked_sub(1)
    }

    /// 按偏移换算歌词时钟：正偏移使歌词提前；早于零时为空。
    pub fn clock(position: Duration, offset_ms: i32) -> Option<Duration> {
        let offset = Duration::from_millis(u64::from(offset_ms.unsigned_abs()));
        if offset_ms >= 0 {
            position.checked_add(offset)
        } else {
            position.checked_sub(offset)
        }
    }

    /// 跨来源歌词的时间轴不能超出本曲：超过时长 3 秒的句子说明是另一个录音版本。
    pub(super) fn fits(&self, duration: Option<Duration>) -> bool {
        let Some(duration) = duration else {
            return true;
        };
        let end = duration + Duration::from_secs(3);
        self.lines.iter().all(|line| line.time <= end)
    }
}

/// 间奏至少这么长才单独占一行。
const INTERLUDE_MIN: Duration = Duration::from_secs(5);

/// 在长间奏处插入没有正文的间奏行：开头的前奏，以及上一句结束（逐字歌词取最后一个字的
/// 结束时间，逐行歌词取平台给出的空白时间行）到下一句之间。短于 `INTERLUDE_MIN` 的空档不插入。
fn with_interludes(lines: Vec<LyricLine>, breaks: &[Duration]) -> Vec<LyricLine> {
    let interlude = |time| LyricLine {
        time,
        text: String::new(),
        translation: String::new(),
        romanization: String::new(),
        words: Vec::new(),
    };
    let mut output = Vec::with_capacity(lines.len() + 2);
    if lines.first().is_some_and(|line| line.time >= INTERLUDE_MIN) {
        output.push(interlude(Duration::ZERO));
    }
    let mut lines = lines.into_iter().peekable();
    while let Some(line) = lines.next() {
        let gap = lines.peek().and_then(|next| {
            let end = line.words.last().map(|word| word.end).or_else(|| {
                breaks
                    .iter()
                    .copied()
                    .find(|time| *time > line.time && *time < next.time)
            })?;
            (next.time.saturating_sub(end) >= INTERLUDE_MIN).then_some(end)
        });
        output.push(line);
        output.extend(gap.map(interlude));
    }
    output
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// 逐字歌词的行：`[行起点,行时长]` 后跟带逐字标签的正文。`relative` 时字起点相对行起点（KRC），
/// 否则为绝对时间（YRC）。顺带取出 KRC 的 `[language:…]` 值。
fn parse_word_lines(
    text: &str,
    tags: (char, char),
    relative: bool,
) -> Result<(Vec<WordLine>, Option<String>), String> {
    if text.len() > MAX_TEXT * 2 {
        return Err("歌词超过 512 KiB，暂不载入".into());
    }
    let mut all = Vec::new();
    let mut language = None;
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let raw = raw.trim();
        if let Some(value) = raw
            .strip_prefix("[language:")
            .and_then(|rest| rest.strip_suffix(']'))
        {
            language = Some(value.to_string());
            continue;
        }
        let Some((head, body)) = raw.strip_prefix('[').and_then(|rest| rest.split_once(']')) else {
            continue;
        };
        let Some((start, length)) = head.split_once(',') else {
            continue;
        };
        if !is_digits(start) || !is_digits(length) {
            continue;
        }
        let Ok(start) = start.parse::<i64>() else {
            continue;
        };
        let (text, words) = word_body(body, tags, if relative { start } else { 0 });
        all.push((start, text, words));
        if all.len() > MAX_LINES {
            return Err("歌词行数超过 5000，暂不载入".into());
        }
    }
    Ok((all, language))
}

fn parse_qrc_lines(raw: &str) -> Result<Vec<WordLine>, String> {
    if raw.len() > MAX_TEXT * 2 {
        return Err("QQ 歌词超过 512 KiB，暂不载入".into());
    }
    let text = if let Some((_, rest)) = raw.split_once("LyricContent=\"") {
        let Some((content, _)) = rest.split_once('"') else {
            return Err("QQ 逐字歌词正文不完整".into());
        };
        super::text::decode_qq_plain_text(content)
    } else {
        super::text::decode_qq_plain_text(raw)
    };
    let mut lines = Vec::new();
    for raw in text.lines() {
        let Some((head, mut rest)) = raw
            .trim()
            .strip_prefix('[')
            .and_then(|line| line.split_once(']'))
        else {
            continue;
        };
        let Some((start, length)) = head.split_once(',') else {
            continue;
        };
        if !is_digits(start) || !is_digits(length) {
            continue;
        }
        let Ok(start) = start.parse::<i64>() else {
            continue;
        };
        let mut text = String::new();
        let mut words = Vec::new();
        let mut search = 0;
        while let Some(found) = rest[search..].find('(') {
            let index = search + found;
            let tail = &rest[index + 1..];
            let tag = tail.find(')').and_then(|end| {
                let (start, length) = tail[..end].split_once(',')?;
                Some((start.parse::<i64>().ok()?, length.parse::<i64>().ok()?, end))
            });
            let Some((time, length, end)) = tag else {
                search = index + 1;
                continue;
            };
            let at = text.len();
            text.push_str(&rest[..index]);
            if at < text.len() {
                words.push(RawWord {
                    start: time,
                    end: time.saturating_add(length.max(0)),
                    range: at..text.len(),
                });
            }
            rest = &tail[end + 1..];
            search = 0;
        }
        text.push_str(rest);
        let lead = text.len() - text.trim_start().len();
        let kept = text.trim().len();
        for word in &mut words {
            word.range.start = word.range.start.saturating_sub(lead).min(kept);
            word.range.end = word.range.end.saturating_sub(lead).min(kept);
        }
        words.retain(|word| !word.range.is_empty());
        if !text.trim().is_empty() {
            lines.push((start, text.trim().to_string(), words));
        }
        if lines.len() > MAX_LINES {
            return Err("歌词行数超过 5000，暂不载入".into());
        }
    }
    lines.sort_by_key(|(time, ..)| *time);
    Ok(lines)
}

/// 拆开逐字正文：每个 `开(起点,时长,…)闭` 标签管到下一个标签之前的文字，`base` 加在起点上。
/// 不是数字标签的括号按原文保留；首尾空白去掉，区间随之平移。
fn word_body(body: &str, (open, close): (char, char), base: i64) -> (String, Vec<RawWord>) {
    let mut text = String::with_capacity(body.len());
    let mut words = Vec::new();
    let mut timing: Option<(i64, i64)> = None;
    let mut push = |segment: &str, timing: Option<(i64, i64)>, text: &mut String| {
        let at = text.len();
        text.push_str(segment);
        if let Some((start, length)) = timing
            && !segment.is_empty()
        {
            words.push(RawWord {
                start: base.saturating_add(start),
                end: base.saturating_add(start).saturating_add(length.max(0)),
                range: at..text.len(),
            });
        }
    };
    let mut rest = body;
    let mut search = 0;
    while let Some(found) = rest[search..].find(open) {
        let index = search + found;
        let tail = &rest[index + open.len_utf8()..];
        let tag = tail.find(close).and_then(|end| {
            let mut fields = tail[..end].split(',');
            let start = fields.next()?.parse::<i64>().ok()?;
            let length = fields.next()?.parse::<i64>().ok()?;
            fields
                .all(|field| field.parse::<i64>().is_ok())
                .then_some((start, length, end))
        });
        let Some((start, length, end)) = tag else {
            search = index + open.len_utf8();
            continue;
        };
        push(&rest[..index], timing, &mut text);
        timing = Some((start, length));
        rest = &tail[end + close.len_utf8()..];
        search = 0;
    }
    push(rest, timing, &mut text);
    let lead = text.len() - text.trim_start().len();
    let kept = text.trim().len();
    let words = words
        .into_iter()
        .filter_map(|mut word| {
            word.range.start = word.range.start.saturating_sub(lead).min(kept);
            word.range.end = word.range.end.saturating_sub(lead).min(kept);
            (!word.range.is_empty()).then_some(word)
        })
        .collect();
    (text.trim().to_string(), words)
}

/// type 1 为逐行翻译，type 0 为逐字音译；条数少于原文时说明跳过了没有字的行。
fn krc_language(value: &str, all: &[WordLine]) -> (TimedText, TimedText) {
    let parsed = general_purpose::STANDARD
        .decode(value.trim())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let mut translation = Vec::new();
    let mut romanization = Vec::new();
    let Some(entries) = parsed
        .as_ref()
        .and_then(|value| value["content"].as_array())
    else {
        return (translation, romanization);
    };
    let texted: Vec<&WordLine> = all.iter().filter(|(_, text, _)| !text.is_empty()).collect();
    for entry in entries {
        let (output, joiner) = match entry["type"].as_i64() {
            Some(1) => (&mut translation, ""),
            Some(0) => (&mut romanization, " "),
            _ => continue,
        };
        let Some(rows) = entry["lyricContent"].as_array() else {
            continue;
        };
        let targets: Vec<&WordLine> = if rows.len() == all.len() {
            all.iter().collect()
        } else {
            texted.clone()
        };
        for ((time, text, _), row) in targets.into_iter().zip(rows) {
            let value = row
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(joiner)
                })
                .unwrap_or_default();
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            if !value.is_empty() && !text.is_empty() {
                output.push((*time, value));
            }
        }
    }
    translation.sort_by_key(|(time, _)| *time);
    romanization.sort_by_key(|(time, _)| *time);
    (translation, romanization)
}

pub(super) fn parse_lrc(text: &str) -> Result<(TimedText, Vec<String>), String> {
    if text.len() > MAX_TEXT {
        return Err("歌词超过 256 KiB，暂不载入".into());
    }
    let text = text.trim_start_matches('\u{feff}');
    let offset = text
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("[offset:")?
                .strip_suffix(']')?
                .trim()
                .parse::<i64>()
                .ok()
        })
        .next_back()
        .unwrap_or(0)
        .clamp(-60_000, 60_000);
    let mut timed = Vec::new();
    let mut plain = Vec::new();
    let mut expanded_bytes = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut rest = line;
        let mut times = Vec::new();
        while let Some(tagged) = rest.strip_prefix('[') {
            let Some((tag, tail)) = tagged.split_once(']') else {
                break;
            };
            let Some(time) = timestamp(tag) else {
                break;
            };
            times.push(time.saturating_sub(offset).max(0));
            if times.len() > MAX_LINES {
                return Err("单行时间标签超过 5000，暂不载入".into());
            }
            rest = tail;
        }
        if times.is_empty() {
            // 元数据标签与未支持的逐字格式不能冒充普通正文。
            if !line.starts_with('[') {
                plain.push(line.to_string());
            }
        } else {
            let body = rest.trim().to_string();
            for time in times {
                expanded_bytes += body.len();
                if expanded_bytes > MAX_TEXT * 4 || timed.len() >= MAX_LINES {
                    return Err("展开后的歌词超过行数或 1 MiB 限制，暂不载入".into());
                }
                timed.push((time, body.clone()));
            }
        }
        if timed.len() > MAX_LINES || plain.len() > MAX_LINES {
            return Err("歌词行数超过 5000，暂不载入".into());
        }
    }
    timed.sort_by_key(|(time, _)| *time);
    let mut merged: TimedText = Vec::new();
    for (time, text) in timed {
        if let Some((last_time, last_text)) = merged.last_mut()
            && *last_time == time
        {
            if !text.is_empty() && *last_text != text {
                if !last_text.is_empty() {
                    last_text.push_str(" / ");
                }
                last_text.push_str(&text);
            }
        } else {
            merged.push((time, text));
        }
    }
    if !merged.is_empty() {
        plain.clear();
    }
    Ok((merged, plain))
}

fn timestamp(tag: &str) -> Option<i64> {
    let (minutes, seconds) = tag.split_once(':')?;
    if !is_digits(minutes) {
        return None;
    }
    let minutes = minutes.parse::<i64>().ok().filter(|value| *value < 1440)?;
    let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    if !is_digits(seconds) || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seconds = seconds.parse::<i64>().ok().filter(|value| *value < 60)?;
    let millis = fraction
        .bytes()
        .take(3)
        .enumerate()
        .map(|(index, digit)| i64::from(digit - b'0') * [100, 10, 1][index])
        .sum::<i64>();
    Some((minutes * 60 + seconds) * 1000 + millis)
}

/// 单调双指针对齐：每句翻译最多用一次，且只给时间最接近的主句。
/// 与主句文字相同的「翻译」（部分平台把原文填进翻译）和只有斜杠的占位不显示。
fn align(main: &[WordLine], companion: &TimedText) -> Vec<String> {
    let mut output = vec![String::new(); main.len()];
    let mut next = 0;
    for (index, (time, text, _)) in main.iter().enumerate() {
        let time = *time;
        while companion
            .get(next)
            .is_some_and(|(start, _)| start.saturating_add(ALIGN_TOLERANCE_MS as i64) < time)
        {
            next += 1;
        }
        let Some((start, value)) = companion.get(next) else {
            break;
        };
        let distance = start.abs_diff(time);
        if distance > ALIGN_TOLERANCE_MS {
            continue;
        }
        // 下一句主歌词离这句翻译更近时，留给下一句。
        if main
            .get(index + 1)
            .is_some_and(|(following, ..)| following.abs_diff(*start) < distance)
        {
            continue;
        }
        next += 1;
        let value = value.trim();
        if value.is_empty()
            || value.chars().all(|c| c == '/')
            || matching::normalize(value) == matching::normalize(text)
        {
            continue;
        }
        output[index] = value.to_string();
    }
    output
}

enum Placeholder {
    None,
    Missing,
    Instrumental,
}

/// 平台用来占位的「纯音乐，请欣赏」「暂无歌词」：只有不超过三行且含这类句子时视为没有歌词。
fn placeholder(texts: &[&str]) -> Placeholder {
    let lines: Vec<&str> = texts
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > 3 {
        return Placeholder::None;
    }
    if lines.iter().any(|text| is_instrumental_line(text)) {
        return Placeholder::Instrumental;
    }
    if lines.iter().any(|text| {
        let lower = text.to_lowercase();
        text.contains("暂无歌词") || matches!(lower.as_str(), "no lyric" | "no lyrics")
    }) {
        return Placeholder::Missing;
    }
    Placeholder::None
}

fn is_instrumental_line(text: &str) -> bool {
    if text.eq_ignore_ascii_case("instrumental") || text.contains("没有填词的纯音乐") {
        return true;
    }
    // 纯音乐.{0,4}请.{0,2}欣赏
    text.match_indices("纯音乐").any(|(index, word)| {
        let rest: Vec<char> = text[index + word.len()..].chars().collect();
        rest.iter()
            .take(5)
            .position(|c| *c == '请')
            .is_some_and(|at| {
                let after: String = rest[at + 1..].iter().take(4).collect();
                after
                    .find("欣赏")
                    .is_some_and(|byte| after[..byte].chars().count() <= 2)
            })
    })
}

/// 去掉开头的署名块（含「歌名 - 歌手」或「歌手 - 歌名」标题行）与结尾的署名、版权声明。
/// 只认首尾连续的块，正文中间的行一律保留；全部像署名时原样返回。
fn strip_credits<T>(lines: Vec<T>, text_of: impl Fn(&T) -> &str, title: &str) -> Vec<T> {
    let title = matching::title_key(title);
    let is_title_line = |text: &str, next: &str| {
        if title.is_empty() {
            return false;
        }
        if let Some((left, right)) = split_dash(text) {
            return matching::title_key(left) == title || matching::title_key(right) == title;
        }
        matching::title_key(text) == title && is_credit_line(next)
    };
    let mut head = 0;
    while head < lines.len().min(CREDIT_HEAD) {
        let text = text_of(&lines[head]);
        let next = lines.get(head + 1).map(&text_of).unwrap_or("");
        let credit = is_credit_line(text)
            || (head == 0 && is_title_line(text, next))
            // 开头的版权声明只在已认出署名块之后才去掉。
            || (head > 0 && is_notice_line(text));
        if !credit {
            break;
        }
        head += 1;
    }
    let mut tail = 0;
    while tail < (lines.len() - head).min(CREDIT_TAIL) {
        let text = text_of(&lines[lines.len() - 1 - tail]);
        if !is_credit_line(text) && !is_notice_line(text) {
            break;
        }
        tail += 1;
    }
    if (head == 0 && tail == 0) || head + tail >= lines.len() {
        return lines;
    }
    let end = lines.len() - tail;
    lines.into_iter().take(end).skip(head).collect()
}

fn split_dash(text: &str) -> Option<(&str, &str)> {
    [" - ", " – ", " — "]
        .iter()
        .filter_map(|dash| text.find(dash).map(|at| (at, dash.len())))
        .min_by_key(|(at, _)| *at)
        .filter(|(at, _)| *at > 0)
        .map(|(at, len)| (&text[..at], &text[at + len..]))
}

/// 中文职务（可连写或并列，含常见繁体写法），其后可跟英文职务名。
const CJK_ROLES: &[&str] = &[
    "作词",
    "作詞",
    "词",
    "詞",
    "作曲",
    "曲",
    "编曲",
    "編曲",
    "编配",
    "制作人",
    "製作人",
    "制作",
    "製作",
    "监制",
    "監製",
    "出品人",
    "出品方",
    "出品",
    "发行方",
    "发行",
    "發行",
    "策划",
    "企划",
    "统筹",
    "統籌",
    "混音工程师",
    "混音师",
    "混音",
    "缩混",
    "母带工程师",
    "母带处理",
    "母带",
    "录音工程师",
    "录音师",
    "录音室",
    "录音",
    "錄音",
    "和声编写",
    "和声",
    "和聲",
    "配唱",
    "人声编辑",
    "人声",
    "吉他",
    "贝斯",
    "鼓",
    "键盘",
    "钢琴",
    "弦乐",
    "合成器",
    "音乐总监",
    "演唱",
    "原唱",
    "歌手",
    "翻译",
    "翻譯",
    "译者",
];
/// 英文职务须是完整写法，避免「Mix it up: …」这类正文被误删。
const LATIN_ROLES: &[&str] = &[
    "op",
    "sp",
    "isrc",
    "vocal by",
    "vocals by",
    "performed by",
    "lyric",
    "lyrics",
    "lyric by",
    "lyrics by",
    "lyricist",
    "written by",
    "words by",
    "music by",
    "composer",
    "composed by",
    "arranger",
    "arranged by",
    "producer",
    "produced by",
    "mix by",
    "mixed by",
    "mixing by",
    "mix engineer",
    "mixing engineer",
    "master by",
    "mastered by",
    "mastering by",
    "mastering engineer",
    "record by",
    "recorded by",
    "recording by",
    "recording engineer",
];

/// 署名行：职务 + 冒号。「鼓起勇气说：」与对唱标记「男：」不会命中。
fn is_credit_line(text: &str) -> bool {
    let text = text.trim();
    let Some(colon) = text.find([':', '：']) else {
        return false;
    };
    let prefix = text[..colon].trim();
    if prefix.is_empty() || prefix.chars().count() > 40 {
        return false;
    }
    let lower = prefix.to_lowercase();
    if lower
        .split(['/', '&', ','])
        .all(|part| LATIN_ROLES.contains(&part.trim()))
    {
        return true;
    }
    // 「编曲 Arrangement」：去掉末尾的英文职务名后再按中文职务逐段消耗。
    let cjk = match lower.rsplit_once(' ') {
        Some((head, latin))
            if !head.trim().is_empty()
                && latin
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || " .&/-".contains(c)) =>
        {
            head.trim()
        }
        _ => lower.as_str(),
    };
    let mut rest = cjk;
    let mut roles = 0;
    while !rest.is_empty() {
        rest = rest.trim_start_matches(['/', '&', '、', ',', '，', ' ']);
        if rest.is_empty() {
            break;
        }
        let Some(role) = CJK_ROLES.iter().find(|role| rest.starts_with(**role)) else {
            return false;
        };
        rest = &rest[role.len()..];
        roles += 1;
    }
    roles > 0
}

fn is_notice_line(text: &str) -> bool {
    let within = |first: &str, second: &[&str], gap: usize| {
        text.match_indices(first).any(|(index, word)| {
            let rest = &text[index + word.len()..];
            second.iter().any(|target| {
                rest.find(target)
                    .is_some_and(|at| rest[..at].chars().count() <= gap)
            })
        })
    };
    text.contains("享有本翻译作品的著作权")
        || text.contains("版权所有")
        || within("未经", &["许可"], 12)
        || within("不得", &["翻唱", "翻录", "使用"], 8)
}

#[cfg(test)]
mod tests {
    use super::{LyricWord, Lyrics, is_credit_line, is_instrumental_line};

    #[test]
    fn malformed_qrc_auxiliary_does_not_discard_main_word_timing() {
        let malformed = "<Lyric_1 LyricContent=\"unfinished";
        for (translation, romanization) in
            [(malformed, "[00:01]ni hao"), ("[00:01]Hello", malformed)]
        {
            let lyrics = Lyrics::from_qrc(
                "[1000,1000]你(1000,400)好(1400,600)",
                translation,
                romanization,
                "",
            )
            .unwrap();
            assert_eq!(lyrics.format_label(), "逐字");
            assert_eq!(lyrics.lines[0].words.len(), 2);
            if translation == malformed {
                assert!(lyrics.lines[0].translation.is_empty());
                assert_eq!(lyrics.lines[0].romanization, "ni hao");
            } else {
                assert_eq!(lyrics.lines[0].translation, "Hello");
                assert!(lyrics.lines[0].romanization.is_empty());
            }
        }
    }

    #[test]
    fn qrc_postfix_word_times_xml_entities_and_auxiliary_languages() {
        let main = "<QrcInfos><Lyric_1 LyricType=\"1\" LyricContent=\"[1000,1500] 你(1000,400)&amp;好(1400,600) (2000,500)\n[3000,800]再见(3000,800)\"/></QrcInfos>";
        let translation = "<Lyric_1 LyricType=\"1\" LyricContent=\"[1000,1500]Hello(1000,1500)\n[3000,800]Bye(3000,800)\"/>";
        let lyrics = Lyrics::from_qrc(main, translation, "[00:01]ni hao", "").unwrap();
        let first = &lyrics.lines[0];
        assert_eq!(first.text, "你&好");
        assert_eq!(first.words.len(), 2);
        assert_eq!(first.words[0].range, 0..3);
        assert_eq!(first.words[1].range, 3..7);
        assert_eq!(first.words[1].start, std::time::Duration::from_millis(1400));
        assert_eq!(first.words[1].end, std::time::Duration::from_millis(2000));
        assert_eq!(first.translation, "Hello");
        assert_eq!(first.romanization, "ni hao");
        assert_eq!(lyrics.format_label(), "逐字");
    }

    #[test]
    fn qrc_preserves_literal_parentheses_and_handles_empty_timing() {
        let lyrics = Lyrics::from_qrc(
            "[1000,800]Hi (live)(1000,800)\n[2000,800](2000,800)",
            "",
            "",
            "",
        )
        .unwrap();
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "Hi (live)");
        assert_eq!(lyrics.lines[0].words.len(), 1);
        assert!(Lyrics::from_qrc("<Lyric_1 LyricContent=\"unfinished", "", "", "").is_err());
        assert_eq!(
            Lyrics::parse("[00:01]Hello", "", "")
                .unwrap()
                .format_label(),
            "逐行"
        );
        assert_eq!(
            Lyrics::parse("Hello", "", "").unwrap().format_label(),
            "纯文本"
        );
        assert_eq!(Lyrics::default().format_label(), "无歌词");
    }
    use base64::{Engine as _, engine::general_purpose};
    use std::time::Duration;

    #[test]
    fn lyric_clock_keeps_milliseconds_and_handles_seeking_before_the_first_line() {
        let lyrics = Lyrics::parse("[00:00.000]开场\n[00:01.250][00:02.500]重句", "", "").unwrap();
        assert_eq!(lyrics.lines[1].time, Duration::from_millis(1250));
        assert_eq!(lyrics.current(Duration::from_millis(2500), 0), Some(2));
        assert_eq!(lyrics.current(Duration::from_millis(1000), 250), Some(1));
        assert_eq!(lyrics.current(Duration::ZERO, -250), None);
    }

    #[test]
    fn credits_and_title_lines_are_stripped_only_at_the_edges() {
        let text = "[00:00.10]周杰伦 - 晴天\n[00:01.00]作词：周杰伦\n[00:02.00]作曲/编曲 Arrangement：周杰伦\n\
            [00:29.00]故事的小黄花\n[00:33.00]制作人：不是署名而是正文\n[00:40.00]鼓起勇气说：你好\n\
            [04:20.00]录音：某某\n[04:21.00]未经著作权人许可，不得翻唱";
        let lyrics = Lyrics::parse_titled(text, "", "", "晴天").unwrap();
        // 署名去掉后正文从 29 秒开始，前面是一个前奏间奏行。
        assert!(lyrics.lines[0].interlude());
        let texts: Vec<_> = lyrics.lines[1..]
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(
            texts,
            [
                "故事的小黄花",
                "制作人：不是署名而是正文",
                "鼓起勇气说：你好"
            ]
        );
        assert!(!is_credit_line("男：我爱你"));
        assert!(!is_credit_line("Mix it up: tonight"));
        assert!(is_credit_line("Mixed by: Someone"));
        // 全部像署名时原样保留，不把整首歌删光。
        let only = Lyrics::parse("[00:01.00]作词：甲\n[00:02.00]作曲：乙", "", "").unwrap();
        assert_eq!(only.lines.len(), 2);
    }

    #[test]
    fn placeholders_are_empty_and_instrumental_is_remembered() {
        let pure = Lyrics::parse("[00:00.00]纯音乐，请欣赏", "", "").unwrap();
        assert!(pure.is_empty() && pure.instrumental);
        let missing = Lyrics::parse("[00:00.00]暂无歌词", "", "").unwrap();
        assert!(missing.is_empty() && !missing.instrumental);
        assert!(is_instrumental_line("此歌曲为没有填词的纯音乐，请您欣赏"));
        assert!(!is_instrumental_line("纯音乐是一种生活"));
    }

    #[test]
    fn translations_align_monotonically_and_skip_duplicates() {
        let main = "[00:01.00]第一句\n[00:01.30]第二句\n[00:05.00]Same\n[00:09.00]第四句";
        let translation = "[00:01.25]second\n[00:05.00]same\n[00:09.10]//\n[00:12.00]无主句";
        let lyrics = Lyrics::parse(main, translation, "").unwrap();
        let values: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| line.translation.as_str())
            .collect();
        // 01.25 离第二句更近，不会被第一句抢走；与原文相同或只有斜杠的不显示。
        assert_eq!(values, ["", "second", "", ""]);
    }

    #[test]
    fn krc_folds_word_tags_and_reads_language_rows() {
        let language = general_purpose::STANDARD.encode(
            r#"{"content":[{"type":1,"lyricContent":[["Lyrics"],["Hello"],["World"]]},{"type":0,"lyricContent":[["ni","hao"],["shi","jie"]]}]}"#,
        );
        let text = format!(
            "\u{feff}[ti:你好]\n[language:{language}]\n[0,500]<0,200,0>作<200,300,0>词：某人\n\
             [1000,800]<0,400,0>你<400,400,0>好\n[3000,600]<0,300,0>世<300,300,0>界"
        );
        let lyrics = Lyrics::from_krc(&text, "你好").unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "你好");
        assert_eq!(lyrics.lines[0].time, Duration::from_millis(1000));
        // 字偏移相对行起点。
        assert_eq!(
            lyrics.lines[0].words,
            [
                LyricWord {
                    start: Duration::from_millis(1000),
                    end: Duration::from_millis(1400),
                    range: 0..3
                },
                LyricWord {
                    start: Duration::from_millis(1400),
                    end: Duration::from_millis(1800),
                    range: 3..6
                }
            ]
        );
        // 翻译与全部行等长时逐行对应，署名行去掉后不影响正文的翻译。
        assert_eq!(lyrics.lines[0].translation, "Hello");
        assert_eq!(lyrics.lines[1].translation, "World");
        // 音译比全部行少一行：按有字的行顺序对应（这里首行是署名，随之去掉）。
        assert_eq!(lyrics.lines[0].romanization, "shi jie");
        // 最后一句在 3 秒：本曲至少 0 秒 + 3 秒容差即可容纳，更短的时间轴视为错配。
        assert!(lyrics.fits(Some(Duration::ZERO)));
        assert!(lyrics.fits(None));
        let late = Lyrics::parse("[00:10.00]尾声", "", "").unwrap();
        assert!(!late.fits(Some(Duration::from_secs(6))));
    }

    #[test]
    fn lrc_drops_timed_lines_without_text() {
        let lyrics = Lyrics::parse(
            "[00:01.00]第一句\n[00:05.00]\n[00:06.00]   \n[00:09.00]第二句",
            "[00:01.00]one\n[00:05.00]\n[00:09.00]two",
            "",
        )
        .unwrap();
        let lines: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| (line.text.as_str(), line.translation.as_str()))
            .collect();
        assert_eq!(lines, [("第一句", "one"), ("第二句", "two")]);
        // 短空档不占行，期间仍停在上一句。
        assert_eq!(lyrics.current(Duration::from_secs(7), 0), Some(0));
    }

    #[test]
    fn long_gaps_become_interlude_lines() {
        // 前奏 6 秒；第一句在 10 秒处结束，离下一句 10 秒；没有结束标记的空档不猜。
        let lrc = "[00:06.00]第一句\n[00:10.00]\n[00:20.00]第二句\n[00:40.00]第三句";
        let lyrics = Lyrics::parse(lrc, "", "").unwrap();
        let lines: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| (line.time.as_secs(), line.text.as_str(), line.interlude()))
            .collect();
        assert_eq!(
            lines,
            [
                (0, "", true),
                (6, "第一句", false),
                (10, "", true),
                (20, "第二句", false),
                (40, "第三句", false),
            ]
        );
        // 逐字歌词用最后一个字的结束时间。
        let yrc = "[0,1000](0,1000,0)唱\n[9000,1000](9000,1000,0)完";
        let lyrics = Lyrics::from_yrc(yrc, "", "", "").unwrap();
        let times: Vec<_> = lyrics
            .lines
            .iter()
            .map(|line| (line.time.as_millis(), line.interlude()))
            .collect();
        assert_eq!(times, [(0, false), (1000, true), (9000, false)]);
    }

    #[test]
    fn yrc_keeps_absolute_word_times_and_aligns_lrc_translation() {
        let yrc = "{\"t\":0,\"c\":[{\"tx\":\"作词: \"},{\"tx\":\"某人\"}]}\n\
            [1000,1200](1000,400,0)Hello (1400,800,0)world\n\
            [3000,500](3000,500,0)(ooh) 是括号\n[5000,300]";
        let lyrics = Lyrics::from_yrc(yrc, "[00:01.05]你好世界", "", "").unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        let first = &lyrics.lines[0];
        assert_eq!(first.text, "Hello world");
        assert_eq!(first.translation, "你好世界");
        assert_eq!(first.words.len(), 2);
        assert_eq!(&first.text[first.words[0].range.clone()], "Hello ");
        assert_eq!(first.words[1].start, Duration::from_millis(1400));
        assert_eq!(first.words[1].end, Duration::from_millis(2200));
        // 不是数字的括号是正文。
        assert_eq!(lyrics.lines[1].text, "(ooh) 是括号");
        // 没有逐字行时返回空，由调用方退回 LRC。
        assert!(
            Lyrics::from_yrc("[00:01.00]普通", "", "", "")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unsung_spreads_word_progress_across_characters() {
        let yrc = "[0,1000](0,1000,0)ab(1000,1000,0)你";
        let lyrics = Lyrics::from_yrc(yrc, "", "", "").unwrap();
        let line = &lyrics.lines[0];
        let ms = Duration::from_millis;
        // 唱到第一段的 75%：a 已满不返回，b 半亮，后一段全暗。
        assert_eq!(line.unsung(ms(750)), [(1..2, 0.5), (2..5, 0.0)]);
        assert!(line.singing(ms(1999)));
        assert!(line.unsung(ms(2000)).is_empty() && !line.singing(ms(2000)));
    }
}
