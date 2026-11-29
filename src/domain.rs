//! 平台身份和时间边界；不在歌曲身份中保存临时音频 URL。
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OnlineSource {
    Netease,
    Qq,
}

impl OnlineSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Netease => "网易云音乐",
            Self::Qq => "QQ 音乐",
        }
    }

    pub fn website(self) -> &'static str {
        match self {
            Self::Netease => "https://music.163.com/",
            Self::Qq => "https://y.qq.com/",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Netease => 0,
            Self::Qq => 1,
        }
    }

    pub(crate) fn artist_id(self, raw: &str) -> Option<String> {
        match self {
            Self::Netease => numeric_id(raw).filter(|id| {
                id.parse::<u64>()
                    .is_ok_and(|id| id <= 9_007_199_254_740_991)
            }),
            Self::Qq => mid(raw),
        }
    }
}

fn numeric_id(raw: &str) -> Option<String> {
    if raw.is_empty() || !raw.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
}

fn mid(raw: &str) -> Option<String> {
    (!raw.is_empty() && raw.len() <= 128 && raw.bytes().all(|c| c.is_ascii_alphanumeric()))
        .then(|| raw.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NeteaseSongId(String);

impl NeteaseSongId {
    pub fn parse(raw: &str) -> Option<Self> {
        numeric_id(raw).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QqSongMid(String);

impl QqSongMid {
    pub fn parse(raw: &str) -> Option<Self> {
        mid(raw).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QqSongId(String);

impl QqSongId {
    pub fn parse(raw: &str) -> Option<Self> {
        numeric_id(raw).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QqMediaMid(String);

impl QqMediaMid {
    pub fn parse(raw: &str) -> Option<Self> {
        mid(raw).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QishuiTrackId(String);

impl QishuiTrackId {
    pub fn parse(raw: &str) -> Option<Self> {
        ((1..=24).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug)]
pub enum OnlineTrack {
    Netease {
        song_id: NeteaseSongId,
    },
    Qq {
        song_mid: QqSongMid,
        song_id: Option<QqSongId>,
        media_mid: Option<QqMediaMid>,
    },
}

impl OnlineTrack {
    pub fn source(&self) -> OnlineSource {
        match self {
            Self::Netease { .. } => OnlineSource::Netease,
            Self::Qq { .. } => OnlineSource::Qq,
        }
    }

    pub fn song_key(&self) -> (OnlineSource, &str) {
        match self {
            Self::Netease { song_id } => (OnlineSource::Netease, song_id.as_str()),
            Self::Qq { song_mid, .. } => (OnlineSource::Qq, song_mid.as_str()),
        }
    }
}

/// 元数据时长必须为正；缺失、0、负数和非有限数保留为未知。
pub fn duration_from_seconds(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|duration| !duration.is_zero())
}

pub fn duration_from_millis(millis: f64) -> Option<Duration> {
    duration_from_seconds(millis / 1000.0)
}

/// 进度百分比只在界面边界使用，避免把 NaN 送入 Duration 或音频后端。
pub fn position_at_percent(duration: Duration, percent: f32) -> Option<Duration> {
    if !percent.is_finite() {
        return None;
    }
    Duration::try_from_secs_f64(
        duration.as_secs_f64() * f64::from(percent.clamp(0.0, 100.0)) / 100.0,
    )
    .ok()
    .map(|position| position.min(duration))
}

/// 恢复时音频可能变短（例如完整曲变试听）；不能把旧断点定位到新音频 EOF。
pub fn resume_position(position: Duration, duration: Option<Duration>) -> Duration {
    if duration.is_some_and(|duration| position >= duration) {
        Duration::ZERO
    } else {
        position
    }
}

#[cfg(test)]
mod tests {
    use super::{duration_from_millis, duration_from_seconds, position_at_percent};
    use std::time::Duration;

    #[test]
    fn metadata_units_and_seek_values_have_different_zero_semantics() {
        assert_eq!(duration_from_millis(1250.0), duration_from_seconds(1.25));
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(duration_from_seconds(invalid), None);
        }
        assert_eq!(
            position_at_percent(Duration::from_secs(10), 0.0),
            Some(Duration::ZERO)
        );
        assert_eq!(
            position_at_percent(Duration::from_secs(10), 150.0),
            Some(Duration::from_secs(10))
        );
        assert_eq!(position_at_percent(Duration::from_secs(10), f32::NAN), None);
    }

    #[test]
    fn a_shorter_trial_resumes_from_zero_instead_of_skipping_at_eof() {
        let saved = Duration::from_secs(120);
        assert_eq!(
            super::resume_position(saved, Some(Duration::from_secs(240))),
            saved
        );
        assert_eq!(
            super::resume_position(saved, Some(Duration::from_secs(30))),
            Duration::ZERO
        );
        assert_eq!(
            super::resume_position(Duration::from_secs(30), Some(Duration::from_secs(30))),
            Duration::ZERO
        );
        assert_eq!(super::resume_position(saved, None), saved);
    }
}
