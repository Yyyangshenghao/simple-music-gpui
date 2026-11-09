//! 普通逐行歌词。时间对齐不依赖额外计时器，也不保留逐字动画数据。
use base64::{Engine as _, engine::general_purpose};
use std::{fs::File, io::Read, path::Path, time::Duration};

const MAX_TEXT: usize = 256 * 1024;
const MAX_LINES: usize = 5000;

#[derive(Default)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub plain: Vec<String>,
}

pub struct LyricLine {
    pub time: Duration,
    pub text: String,
    pub translation: String,
    pub romanization: String,
}

impl Lyrics {
    pub fn parse(main: &str, translation: &str, romanization: &str) -> Result<Self, String> {
        let (main, plain) = parse_lrc(main)?;
        let (translation, _) = parse_lrc(translation)?;
        let (romanization, _) = parse_lrc(romanization)?;
        let mut lines = Vec::with_capacity(main.len());
        let mut display_bytes = 0;
        for (time, text) in main {
            let line = LyricLine {
                time: Duration::from_millis(time as u64),
                text,
                translation: aligned(&translation, time),
                romanization: aligned(&romanization, time),
            };
            display_bytes += line.text.len() + line.translation.len() + line.romanization.len();
            if display_bytes > MAX_TEXT * 4 {
                return Err("展开后的歌词超过 1 MiB，暂不载入".into());
            }
            lines.push(line);
        }
        Ok(Self { lines, plain })
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.plain.is_empty()
    }

    /// 正偏移使歌词提前；小于第一句时保持无高亮。seek 向后时重新二分查找。
    pub fn current(&self, position: Duration, offset_ms: i32) -> Option<usize> {
        let offset = Duration::from_millis(u64::from(offset_ms.unsigned_abs()));
        let clock = if offset_ms >= 0 {
            position.checked_add(offset)
        } else {
            position.checked_sub(offset)
        }?;
        self.lines
            .partition_point(|line| line.time <= clock)
            .checked_sub(1)
    }
}

type TimedText = Vec<(i64, String)>;

fn parse_lrc(text: &str) -> Result<(TimedText, Vec<String>), String> {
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
    if minutes.is_empty() || !minutes.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let minutes = minutes.parse::<i64>().ok().filter(|value| *value < 1440)?;
    let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    if seconds.is_empty()
        || !seconds.bytes().all(|c| c.is_ascii_digit())
        || !fraction.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let seconds = seconds.parse::<i64>().ok().filter(|value| *value < 60)?;
    let fraction = fraction.bytes().take(3).collect::<Vec<_>>();
    let millis = fraction
        .iter()
        .enumerate()
        .map(|(index, digit)| i64::from(*digit - b'0') * [100, 10, 1][index])
        .sum::<i64>();
    Some((minutes * 60 + seconds) * 1000 + millis)
}

fn aligned(lines: &TimedText, time: i64) -> String {
    let index = lines.partition_point(|(start, _)| *start < time);
    [index.checked_sub(1), Some(index)]
        .into_iter()
        .flatten()
        .filter_map(|index| lines.get(index))
        .min_by_key(|(start, _)| start.abs_diff(time))
        .filter(|(start, _)| start.abs_diff(time) <= 500)
        .map_or_else(String::new, |(_, text)| text.clone())
}

pub fn load_sidecar(audio: &Path) -> Result<Lyrics, String> {
    for extension in ["lrc", "LRC"] {
        let path = audio.with_extension(extension);
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("无法读取同名 LRC 文件，请检查文件权限".into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_TEXT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "本地歌词读取失败".to_string())?;
        if bytes.len() > MAX_TEXT {
            return Err("本地歌词超过 256 KiB，暂不载入".into());
        }
        let text = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
            if bytes.len() % 2 != 0 {
                return Err("本地 UTF-16 歌词文件不完整".into());
            }
            let little = bytes[0] == 0xff;
            let units = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    if little {
                        u16::from_le_bytes([pair[0], pair[1]])
                    } else {
                        u16::from_be_bytes([pair[0], pair[1]])
                    }
                })
                .collect::<Vec<_>>();
            String::from_utf16(&units).map_err(|_| "本地歌词不是有效 UTF-16".to_string())?
        } else {
            String::from_utf8(bytes)
                .map_err(|_| "本地歌词需为 UTF-8 或带 BOM 的 UTF-16 编码".to_string())?
        };
        return Lyrics::parse(&text, "", "");
    }
    Ok(Lyrics::default())
}

pub fn decode_qq_text(raw: &str) -> String {
    let text = decode_qq_plain_text(raw);
    // musicu 的 Base64 正文也可能没有时间标签。
    // legacy nobase64=1 则只调用 decode_qq_plain_text，避免误解码明文。
    if text.len() >= 16
        && text.len().is_multiple_of(16)
        && text.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return String::new();
    }
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if !text.starts_with('[')
        && let Ok(bytes) = general_purpose::STANDARD
            .decode(&compact)
            .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(&compact))
        && let Ok(decoded) = String::from_utf8(bytes)
    {
        return decode_qq_plain_text(&decoded);
    }
    text
}

pub fn decode_qq_plain_text(raw: &str) -> String {
    if raw.len() > MAX_TEXT * 2 {
        return String::new();
    }
    decode_entities(raw.trim().trim_start_matches('\u{feff}').trim())
}

fn decode_entities(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        text.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find(';').filter(|end| *end <= 16) else {
            text.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let character = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|n| n.parse().ok()))
                .and_then(char::from_u32),
        };
        if let Some(character) = character {
            text.push(character);
        } else {
            text.push_str(&rest[..=end]);
        }
        rest = &rest[end + 1..];
    }
    text.push_str(rest);
    text
}

#[cfg(test)]
mod tests {
    use super::{Lyrics, decode_qq_plain_text, decode_qq_text};
    use std::time::Duration;

    #[test]
    fn qq_untimed_base64_lyrics_are_decoded_as_text() {
        for (raw, expected) in [
            ("57qv6Z+z5LmQ77yM6K+35qyj6LWP", "纯音乐，请欣赏"),
            ("SW5zdHJ1bWVudGFs", "Instrumental"),
        ] {
            let text = decode_qq_text(raw);
            assert_eq!(text, expected);
            let lyrics = Lyrics::parse(&text, "", "").unwrap();
            assert_eq!(lyrics.plain, vec![expected]);
        }
    }

    #[test]
    fn qq_legacy_plain_text_is_not_treated_as_base64() {
        assert_eq!(decode_qq_plain_text("SW5zdHJ1bWVudGFs"), "SW5zdHJ1bWVudGFs");
        assert_eq!(
            decode_qq_plain_text("\u{feff}[00:01.25]A &amp; B"),
            "[00:01.25]A & B"
        );
    }

    #[test]
    fn lyric_clock_keeps_milliseconds_and_handles_seeking_before_the_first_line() {
        let lyrics = Lyrics::parse("[00:00.000]开场\n[00:01.250][00:02.500]重句", "", "").unwrap();
        assert_eq!(lyrics.lines[1].time, Duration::from_millis(1250));
        assert_eq!(lyrics.current(Duration::from_millis(2500), 0), Some(2));
        assert_eq!(lyrics.current(Duration::from_millis(1000), 250), Some(1));
        assert_eq!(lyrics.current(Duration::ZERO, -250), None);
    }
}
