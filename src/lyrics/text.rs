//! 歌词文本解码：QQ 的 Base64/HTML 实体正文，以及本地同名 LRC 的 UTF-8/UTF-16 读取。
use super::{Lyrics, parse::MAX_TEXT};
use base64::{Engine as _, engine::general_purpose};
use std::{fs::File, io::Read, path::Path};

/// 音频旁的同名 `.lrc`；没有文件时返回空歌词，读取失败或编码不支持时给出原因。
pub(super) fn load_sidecar(audio: &Path, title: &str) -> Result<Lyrics, String> {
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
        return Lyrics::parse_titled(&text, "", "", title);
    }
    Ok(Lyrics::default())
}

pub(super) fn decode_qq_text(raw: &str) -> String {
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

pub(super) fn decode_qq_plain_text(raw: &str) -> String {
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
    use super::{decode_qq_plain_text, decode_qq_text};
    use crate::lyrics::Lyrics;

    #[test]
    fn qq_untimed_base64_lyrics_are_decoded_as_text() {
        for (raw, expected) in [
            ("57qv6Z+z5LmQ77yM6K+35qyj6LWP", "纯音乐，请欣赏"),
            ("SW5zdHJ1bWVudGFs", "Instrumental"),
        ] {
            let text = decode_qq_text(raw);
            assert_eq!(text, expected);
            let lyrics = Lyrics::parse(&text, "", "").unwrap();
            // 无时间标签的纯音乐声明视为纯音乐，而不是一段正文。
            assert!(lyrics.instrumental && lyrics.is_empty());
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
}
