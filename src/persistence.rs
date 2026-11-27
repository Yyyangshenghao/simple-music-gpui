//! 有变化才保存；窗口不拥有存档，进度按五秒检查点、其他修改合并后后台提交。
use crate::{
    library_state::LibraryState,
    playback::{AppServices, PlaybackCore},
    storage::{Archive, DiskStore, Startup},
    ui::{InterfaceStyle, LyricsSize},
};
use gpui_kit::{App, Context, Entity, Subscription, Task};
use std::{sync::Arc, time::Duration};

pub struct Persistence {
    store: Option<DiskStore>,
    playback: Entity<PlaybackCore>,
    library: Entity<LibraryState>,
    observed: Archive,
    observed_active: bool,
    revision: u64,
    saved: u64,
    task: Option<Task<()>>,
    pub notice: Option<String>,
    quitting: bool,
    quit_failed: bool,
    _subscriptions: Vec<Subscription>,
}

impl Persistence {
    pub fn new(
        startup: Startup,
        playback: Entity<PlaybackCore>,
        library: Entity<LibraryState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&playback, |this, _, cx| this.changed(cx)),
            cx.observe(&library, |this, _, cx| this.changed(cx)),
            cx.observe_global::<InterfaceStyle>(|this, cx| this.changed(cx)),
            cx.observe_global::<crate::qishui_modes::SceneOrder>(|this, cx| this.changed(cx)),
            cx.observe_global::<LyricsSize>(|this, cx| this.changed(cx)),
            cx.on_app_quit(|this, cx| {
                let archive = this.capture(cx);
                // 应用内退出刚提交过同一检查点时不再写第二次，避免备份轮换成与主存档相同的内容。
                let committed =
                    this.saved == this.revision && same_checkpoint(&this.observed, &archive);
                this.revision += 1;
                let revision = this.revision;
                let store = this
                    .store
                    .clone()
                    .filter(|store| !committed && store.writable());
                // 系统退出（Dock、注销）不经过 Quit 动作，这里同样等待登录文件写入。
                let providers = cx.global::<AppServices>().providers.clone();
                cx.background_executor().spawn(async move {
                    if let Some(store) = store {
                        let _ = store.save(revision, &archive);
                    }
                    providers.vault_flush(Duration::from_secs(1));
                    providers.qishui.flush(Duration::from_secs(1));
                })
            }),
        ];
        let observed = Archive {
            scene_order: crate::qishui_modes::SceneOrder::current(cx),
            interface_style: InterfaceStyle::current(cx),
            lyrics_size: LyricsSize::current(cx),
            library: library.read(cx).tracks().clone(),
            queue: playback.read(cx).state().queue.clone(),
            current: playback.read(cx).state().current,
            position: playback.read(cx).state().snapshot.position,
            volume: playback.read(cx).state().volume,
            resume_volume: playback.read(cx).state().resume_volume,
            mode: playback.read(cx).state().mode,
            shuffle_order: playback.read(cx).state().shuffle_order.clone(),
            recent: library.read(cx).recent().clone(),
            searches: library.read(cx).searches().clone(),
        };
        let state = playback.read(cx).state();
        let observed_active = state.snapshot.playing || state.loading();
        Self {
            store: startup.store,
            playback,
            library,
            observed,
            observed_active,
            revision: u64::from(startup.recovered),
            saved: 0,
            task: None,
            notice: startup.notice,
            quitting: false,
            quit_failed: false,
            _subscriptions: subscriptions,
        }
    }

    fn capture(&self, cx: &App) -> Archive {
        let state = self.playback.read(cx).state();
        Archive {
            scene_order: crate::qishui_modes::SceneOrder::current(cx),
            interface_style: InterfaceStyle::current(cx),
            lyrics_size: LyricsSize::current(cx),
            library: self.library.read(cx).tracks().clone(),
            queue: state.queue.clone(),
            current: state.current,
            position: if state.snapshot.ended {
                Duration::ZERO
            } else {
                state.snapshot.position
            },
            volume: state.volume,
            resume_volume: state.resume_volume,
            mode: state.mode,
            shuffle_order: state.shuffle_order.clone(),
            recent: self.library.read(cx).recent().clone(),
            searches: self.library.read(cx).searches().clone(),
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if self.quitting || !self.store.as_ref().is_some_and(DiskStore::writable) {
            return;
        }
        let archive = self.capture(cx);
        let state = self.playback.read(cx).state();
        let active = state.snapshot.playing || state.loading();
        if same_checkpoint(&self.observed, &archive) && self.observed_active == active {
            return;
        }
        self.observed = archive;
        self.observed_active = active;
        self.revision += 1;
        self.schedule(cx);
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        self.task = Some(cx.spawn(async |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let Some((store, revision, archive)) = view
                    .update(cx, |this, cx| {
                        if this.quitting {
                            this.task = None;
                            return None;
                        }
                        Some((this.store.clone()?, this.revision, this.capture(cx)))
                    })
                    .ok()
                    .flatten()
                else {
                    break;
                };
                let result = cx
                    .background_executor()
                    .spawn(async move { store.save(revision, &archive) })
                    .await;
                let keep = view
                    .update(cx, |this, cx| {
                        match result {
                            Ok(()) => this.saved = this.saved.max(revision),
                            Err(error) => {
                                this.notice = Some(format!("保存失败：{error}"));
                                cx.notify();
                            }
                        }
                        let keep = !this.quitting && this.revision != revision;
                        if !keep {
                            this.task = None;
                        }
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    // Cmd+Q/应用内退出先等待最新快照提交，再交给 GPUI 关闭；原生系统退出只拥有框架的短清理窗口。
    // 保存失败时提示并留在应用内；再次退出或已无窗口可提示时不再保存，避免无法退出或留下后台进程。
    pub fn quit(cx: &mut App) {
        let persistence = cx.global::<AppServices>().persistence.clone();
        let Some(view) = persistence else {
            cx.quit();
            return;
        };
        view.update(cx, |this, cx| {
            if this.quitting {
                return;
            }
            let store = this.store.clone().filter(DiskStore::writable);
            let Some(store) = store.filter(|_| !this.quit_failed) else {
                cx.quit();
                return;
            };
            this.quitting = true;
            this.revision += 1;
            let revision = this.revision;
            let archive = this.capture(cx);
            let committed = archive.clone();
            cx.spawn(async move |view, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { store.save(revision, &archive) })
                    .await;
                view.update(cx, |this, cx| match result {
                    Ok(()) => {
                        this.saved = this.saved.max(revision);
                        this.observed = committed;
                        cx.quit();
                    }
                    Err(_) if !can_show_save_error(cx) => cx.quit(),
                    Err(error) => {
                        this.quitting = false;
                        this.quit_failed = true;
                        this.notice = Some(format!(
                            "保存失败，暂未退出：{error}；再次退出将不保存直接退出"
                        ));
                        // 退出等待期间的改动被跳过，这里补排一次后台保存。
                        this.schedule(cx);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        });
    }
}

fn can_show_save_error(cx: &mut App) -> bool {
    #[cfg(target_os = "windows")]
    return crate::windows_tray::has_player_window(cx);
    #[cfg(not(target_os = "windows"))]
    return !cx.windows().is_empty();
}

fn same_checkpoint(a: &Archive, b: &Archive) -> bool {
    a.scene_order == b.scene_order
        && a.interface_style == b.interface_style
        && a.lyrics_size == b.lyrics_size
        && Arc::ptr_eq(&a.library, &b.library)
        && Arc::ptr_eq(&a.recent, &b.recent)
        && Arc::ptr_eq(&a.searches, &b.searches)
        && Arc::ptr_eq(&a.queue, &b.queue)
        && a.current == b.current
        && a.volume == b.volume
        && a.resume_volume == b.resume_volume
        && a.mode == b.mode
        && a.shuffle_order == b.shuffle_order
        && a.position.as_secs() / 5 == b.position.as_secs() / 5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_does_not_write_on_every_tick_but_structural_edits_do() {
        let a = Archive::default();
        let mut b = a.clone();
        b.position = Duration::from_millis(4999);
        assert!(same_checkpoint(&a, &b));
        b.position = Duration::from_secs(5);
        assert!(!same_checkpoint(&a, &b));
        b.position = Duration::ZERO;
        b.volume = 0.5;
        assert!(!same_checkpoint(&a, &b));
        b = a.clone();
        b.resume_volume = 0.7;
        assert!(!same_checkpoint(&a, &b));
        b = a.clone();
        b.mode = crate::playback::PlaybackMode::RepeatOne;
        assert!(!same_checkpoint(&a, &b));
        b = a.clone();
        b.queue = Arc::new(vec![a.library[0].clone()]);
        assert!(!same_checkpoint(&a, &b));
    }

    // 测试平台的 quit 不触发 on_app_quit；这里只覆盖应用内退出的提交与备份轮换。
    #[gpui_kit::test]
    fn quit_commits_the_latest_change_and_keeps_the_previous_backup(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        cx.update(|cx| AppServices::install_storage(Startup::load(root.path().into()), cx));
        let set_volume = |cx: &mut gpui_kit::TestAppContext, value| {
            cx.update(|cx| {
                let core = cx.global::<AppServices>().playback.clone();
                core.update(cx, |core, cx| core.volume(value, cx)).unwrap();
            });
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(500));
            cx.run_until_parked();
        };
        set_volume(cx, 0.4);
        set_volume(cx, 0.5);
        cx.update(|cx| {
            let core = cx.global::<AppServices>().playback.clone();
            core.update(cx, |core, cx| core.volume(0.7, cx)).unwrap();
            Persistence::quit(cx);
        });
        cx.run_until_parked();
        let volume = |name| {
            let bytes = std::fs::read(root.path().join(name)).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value["playback"]["volume"].as_f64().unwrap()
        };
        assert!((volume("state.json") - 0.7).abs() < 0.0001);
        assert!((volume("state.backup.json") - 0.5).abs() < 0.0001);
    }

    #[gpui_kit::test]
    fn changes_are_saved_again_after_a_pending_task_is_stopped_for_quit(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        // 观察者在安装所在的效果周期结束后才生效；首个修改需放到下一周期。
        cx.update(|cx| AppServices::install_storage(Startup::load(root.path().into()), cx));
        let persistence = cx.update(|cx| {
            let services = cx.global::<AppServices>().clone();
            services
                .playback
                .update(cx, |core, cx| core.volume(0.4, cx))
                .unwrap();
            services.persistence.unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            persistence.update(cx, |this, _| {
                assert!(this.task.is_some());
                // 对应最终保存仍在等待时，原合并任务先遇到 quitting。
                this.quitting = true;
            })
        });
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        cx.update(|cx| {
            persistence.update(cx, |this, _| {
                assert!(this.task.is_none());
                // 对应最终保存失败，应用继续运行。
                this.quitting = false;
            })
        });
        cx.update(|cx| {
            let core = cx.global::<AppServices>().playback.clone();
            core.update(cx, |core, cx| core.volume(0.7, cx)).unwrap();
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        let bytes = std::fs::read(root.path().join("state.json")).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!((value["playback"]["volume"].as_f64().unwrap() - 0.7).abs() < 0.0001);
    }
}
