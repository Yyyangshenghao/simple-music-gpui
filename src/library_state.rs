//! 应用拥有的曲库；存档恢复不打开或改写用户原文件。
use crate::library::{AudioInput, Track, demo_tracks};
use gpui_kit::Context;
use std::{collections::HashSet, sync::Arc};

// 原版最近播放：跨来源按曲目去重，最新在前，上限 200 条。
pub const MAX_RECENT: usize = 200;
/// 最近搜索：按关键词去重，最新在前。
pub const MAX_SEARCHES: usize = 20;
/// 单个关键词的存档上限（字节）；超出的仍可搜索，只是不记入历史。
pub const MAX_SEARCH_BYTES: usize = 512;

pub struct LibraryState {
    tracks: Arc<Vec<Track>>,
    recent: Arc<Vec<Track>>,
    searches: Arc<Vec<String>>,
}

impl LibraryState {
    pub fn new() -> Self {
        Self {
            tracks: Arc::new(demo_tracks()),
            recent: Arc::new(Vec::new()),
            searches: Arc::new(Vec::new()),
        }
    }

    pub fn restore(&mut self, tracks: Arc<Vec<Track>>, cx: &mut Context<Self>) {
        self.tracks = tracks;
        cx.notify();
    }

    pub fn tracks(&self) -> &Arc<Vec<Track>> {
        &self.tracks
    }

    pub fn restore_recent(&mut self, recent: Arc<Vec<Track>>, cx: &mut Context<Self>) {
        self.recent = recent;
        cx.notify();
    }

    pub fn recent(&self) -> &Arc<Vec<Track>> {
        &self.recent
    }

    pub fn restore_searches(&mut self, searches: Arc<Vec<String>>, cx: &mut Context<Self>) {
        self.searches = searches;
        cx.notify();
    }

    pub fn searches(&self) -> &Arc<Vec<String>> {
        &self.searches
    }

    /// 记录一次提交的搜索：同一关键词移到最前；空白或超长的关键词不记录。
    pub fn record_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim();
        if query.is_empty()
            || query.len() > MAX_SEARCH_BYTES
            || self.searches.first().is_some_and(|first| first == query)
        {
            return;
        }
        let searches = Arc::make_mut(&mut self.searches);
        searches.retain(|item| item != query);
        searches.insert(0, query.to_string());
        searches.truncate(MAX_SEARCHES);
        cx.notify();
    }

    pub fn remove_search(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.searches.iter().any(|item| item == query) {
            Arc::make_mut(&mut self.searches).retain(|item| item != query);
            cx.notify();
        }
    }

    pub fn clear_searches(&mut self, cx: &mut Context<Self>) {
        if !self.searches.is_empty() {
            self.searches = Arc::new(Vec::new());
            cx.notify();
        }
    }

    /// 记录一次开始播放：同一首移到最前，喜欢状态以本机曲库为准。
    pub fn record_play(&mut self, track: &Track, cx: &mut Context<Self>) {
        if self
            .recent
            .first()
            .is_some_and(|first| first.same_song(track))
        {
            return;
        }
        let mut entry = track.clone();
        entry.liked = self
            .tracks
            .iter()
            .any(|item| item.liked && item.same_song(track));
        let recent = Arc::make_mut(&mut self.recent);
        recent.retain(|item| !item.same_song(track));
        recent.insert(0, entry);
        recent.truncate(MAX_RECENT);
        cx.notify();
    }

    pub fn clear_recent(&mut self, cx: &mut Context<Self>) {
        if !self.recent.is_empty() {
            self.recent = Arc::new(Vec::new());
            cx.notify();
        }
    }

    pub fn add(
        &mut self,
        incoming: Vec<Track>,
        mut skipped: usize,
        cx: &mut Context<Self>,
    ) -> (usize, usize) {
        let mut added: Vec<Track> = Vec::new();
        let mut local_paths = self
            .tracks
            .iter()
            .filter_map(|track| match &track.input {
                AudioInput::File(path) => Some(path.clone()),
                _ => None,
            })
            .collect::<HashSet<_>>();
        for track in incoming {
            if self.tracks.len() + added.len() >= crate::storage::MAX_TRACKS {
                skipped += 1;
                continue;
            }
            let duplicate = match &track.input {
                AudioInput::File(path) => !local_paths.insert(path.clone()),
                _ => self
                    .tracks
                    .iter()
                    .chain(added.iter())
                    .any(|existing| existing.same_song(&track)),
            };
            if duplicate {
                skipped += 1;
            } else {
                added.push(track);
            }
        }
        let count = added.len();
        if count > 0 {
            Arc::make_mut(&mut self.tracks).extend(added);
            cx.notify();
        }
        (count, skipped)
    }

    pub fn remove(
        &mut self,
        expected: &Arc<Vec<Track>>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !Arc::ptr_eq(expected, &self.tracks) {
            return Err("曲库已更新，请重新操作".into());
        }
        if index >= self.tracks.len() {
            return Err("曲目位置已失效".into());
        }
        let mut removed = Arc::make_mut(&mut self.tracks).remove(index);
        // 移出曲库即不再是本机喜欢，最近播放里的同一首同步取消标记。
        removed.liked = false;
        self.sync_recent_liked(&removed);
        cx.notify();
        Ok(())
    }

    pub fn set_liked(&mut self, track: &Track, cx: &mut Context<Self>) -> Result<(), String> {
        // 只改了最近播放的标记时也要通知，界面投影与存档才能跟上。
        if self.sync_recent_liked(track) {
            cx.notify();
        }
        if let Some(index) = self.tracks.iter().position(|item| item.same_song(track)) {
            if self.tracks[index].liked == track.liked {
                return Ok(());
            }
            Arc::make_mut(&mut self.tracks)[index].liked = track.liked;
        } else if track.liked {
            if self.tracks.len() >= crate::storage::MAX_TRACKS {
                return Err("本机曲库最多支持 20000 首，请先整理曲库".into());
            }
            Arc::make_mut(&mut self.tracks).push(track.clone());
        } else {
            return Ok(());
        }
        cx.notify();
        Ok(())
    }
}

impl LibraryState {
    fn sync_recent_liked(&mut self, track: &Track) -> bool {
        if !self
            .recent
            .iter()
            .any(|item| item.same_song(track) && item.liked != track.liked)
        {
            return false;
        }
        for item in Arc::make_mut(&mut self.recent) {
            if item.same_song(track) {
                item.liked = track.liked;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext, TestAppContext};

    #[gpui_kit::test]
    fn recent_plays_move_repeats_to_the_front_and_stay_bounded(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let library = cx.new(|_| LibraryState::new());
            let demos = demo_tracks();
            library.update(cx, |library, cx| {
                library.record_play(&demos[0], cx);
                library.record_play(&demos[1], cx);
                library.record_play(&demos[0], cx);
            });
            let recent = library.read(cx).recent().clone();
            assert_eq!(recent.len(), 2);
            assert!(recent[0].same_song(&demos[0]));
            let mut liked = demos[1].clone();
            liked.liked = true;
            library.update(cx, |library, cx| library.set_liked(&liked, cx).unwrap());
            assert!(library.read(cx).recent()[1].liked);
            library.update(cx, |library, cx| {
                for index in 0..(MAX_RECENT + 5) {
                    let mut track = demos[0].clone();
                    track.input = AudioInput::File(format!("/music/{index}.wav").into());
                    library.record_play(&track, cx);
                }
            });
            assert_eq!(library.read(cx).recent().len(), MAX_RECENT);
            library.update(cx, |library, cx| library.clear_recent(cx));
            assert!(library.read(cx).recent().is_empty());
        });
    }

    #[gpui_kit::test]
    fn recent_searches_dedupe_skip_blank_and_stay_bounded(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let library = cx.new(|_| LibraryState::new());
            library.update(cx, |library, cx| {
                library.record_search("晴天", cx);
                library.record_search("  稻香 ", cx);
                library.record_search("晴天", cx);
                library.record_search("   ", cx);
                library.record_search(&"长".repeat(MAX_SEARCH_BYTES), cx);
            });
            assert_eq!(library.read(cx).searches().as_slice(), ["晴天", "稻香"]);
            library.update(cx, |library, cx| library.remove_search("晴天", cx));
            assert_eq!(library.read(cx).searches().as_slice(), ["稻香"]);
            library.update(cx, |library, cx| {
                for index in 0..(MAX_SEARCHES + 5) {
                    library.record_search(&format!("词{index}"), cx);
                }
            });
            assert_eq!(library.read(cx).searches().len(), MAX_SEARCHES);
            assert_eq!(
                library.read(cx).searches()[0],
                format!("词{}", MAX_SEARCHES + 4)
            );
            library.update(cx, |library, cx| library.clear_searches(cx));
            assert!(library.read(cx).searches().is_empty());
        });
    }

    #[gpui_kit::test]
    fn capacity_and_local_duplicates_preserve_the_existing_library(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let library = cx.new(|_| LibraryState::new());
            let mut local = demo_tracks()[0].clone();
            local.input = AudioInput::File("/music/test.wav".into());
            assert_eq!(
                library.update(cx, |library, cx| library.add(
                    vec![local.clone(), local.clone()],
                    0,
                    cx
                )),
                (1, 1)
            );
            let full = Arc::new(vec![demo_tracks()[0].clone(); crate::storage::MAX_TRACKS]);
            library.update(cx, |library, cx| library.restore(full.clone(), cx));
            assert_eq!(
                library.update(cx, |library, cx| library.add(vec![local.clone()], 0, cx)),
                (0, 1)
            );
            local.liked = true;
            assert!(
                library
                    .update(cx, |library, cx| library.set_liked(&local, cx))
                    .is_err()
            );
            assert!(Arc::ptr_eq(&full, library.read(cx).tracks()));
            library
                .update(cx, |library, cx| library.remove(&full, 0, cx))
                .unwrap();
            assert_eq!(
                library.read(cx).tracks().len(),
                crate::storage::MAX_TRACKS - 1
            );
            assert!(
                library
                    .update(cx, |library, cx| library.remove(&full, 0, cx))
                    .is_err()
            );
        });
    }
}
