//! macOS 系统集成：媒体键与控制中心“正在播放”（MediaPlayer）、菜单栏图标（AppKit）。
//!
//! 这里只做原生对象的搭建和翻译，业务都在 `transport`。系统回调不直接进入应用状态，而是排到下一轮
//! 前台任务，避免在 GPUI 持有 App 借用时重入。
use crate::transport::{self, Command, NowPlaying, Presenter, Update};
use block2::RcBlock;
use gpui_kit::{App, AsyncApp, Task};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyObject, NSObject, NSObjectProtocol},
    sel,
};
use objc2_app_kit::{
    NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSData, NSDictionary, NSInteger, NSNumber, NSString, ns_string};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyArtist,
    MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle,
    MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use std::{cell::RefCell, ptr::NonNull, rc::Rc, time::Duration};

const TAG_TOGGLE: NSInteger = 1;
const TAG_NEXT: NSInteger = 2;
const TAG_PREVIOUS: NSInteger = 3;
const TAG_SHOW: NSInteger = 4;
const TAG_QUIT: NSInteger = 5;

/// 排到下一轮前台任务再进入应用。只能在主线程调用。
fn later(app: &AsyncApp, action: impl FnOnce(&mut App) + 'static) {
    let handle = app.clone();
    app.foreground_executor()
        .spawn(async move { handle.update(action) })
        .detach();
}

fn send(command: Command, cx: &mut App) {
    // 指令用的是此刻的会话，不会因快照过期被拒绝；剩下的错误这里没有页面可以提示。
    if let Err(error) = transport::run(command, cx) {
        eprintln!("系统播放控制失败：{error}");
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SimpleMusicStatusMenuTarget"]
    #[ivars = AsyncApp]
    struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    impl MenuTarget {
        #[unsafe(method(activate:))]
        fn activate(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            later(self.ivars(), move |cx| match tag {
                TAG_TOGGLE => send(Command::Toggle, cx),
                TAG_NEXT => send(Command::Next, cx),
                TAG_PREVIOUS => send(Command::Previous, cx),
                TAG_SHOW => crate::open_main_window(cx),
                TAG_QUIT => crate::quit_app(cx),
                _ => {}
            });
        }
    }
);

impl MenuTarget {
    fn new(app: AsyncApp, mtm: MainThreadMarker) -> Retained<Self> {
        let this: Allocated<Self> = Self::alloc(mtm);
        let this = this.set_ivars(app);
        unsafe { msg_send![super(this), init] }
    }
}

struct StatusMenu {
    // 菜单项的 target 是弱引用，状态栏项也要持有才会留在菜单栏上。
    _target: Retained<MenuTarget>,
    _item: Retained<NSStatusItem>,
    title: Retained<NSMenuItem>,
    toggle: Retained<NSMenuItem>,
    next: Retained<NSMenuItem>,
    previous: Retained<NSMenuItem>,
}

impl StatusMenu {
    fn new(app: AsyncApp, mtm: MainThreadMarker) -> Self {
        let target = MenuTarget::new(app, mtm);
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let add = |label: &NSString, tag: NSInteger| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    label,
                    Some(sel!(activate:)),
                    ns_string!(""),
                )
            };
            unsafe { item.setTarget(Some(&target)) };
            item.setTag(tag);
            menu.addItem(&item);
            item
        };
        let title = add(ns_string!("没有正在播放的歌曲"), 0);
        title.setEnabled(false);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let toggle = add(ns_string!("播放"), TAG_TOGGLE);
        let next = add(ns_string!("下一首"), TAG_NEXT);
        let previous = add(ns_string!("上一首"), TAG_PREVIOUS);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(ns_string!("显示窗口"), TAG_SHOW);
        add(ns_string!("退出 Simple Music"), TAG_QUIT);

        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                ns_string!("music.note"),
                Some(ns_string!("Simple Music")),
            );
            if let Some(image) = image {
                // 模板图才会跟随菜单栏的深浅色。
                image.setTemplate(true);
                button.setImage(Some(&image));
            } else {
                button.setTitle(ns_string!("♪"));
            }
        }
        item.setMenu(Some(&menu));
        let this = Self {
            _target: target,
            _item: item,
            title,
            toggle,
            next,
            previous,
        };
        this.show(None);
        this
    }

    fn show(&self, now: Option<&NowPlaying>) {
        let label = now.map_or_else(
            || "没有正在播放的歌曲".to_string(),
            |now| {
                if now.artist.is_empty() {
                    now.title.clone()
                } else {
                    format!("{} — {}", now.title, now.artist)
                }
            },
        );
        self.title.setTitle(&NSString::from_str(&label));
        self.toggle.setTitle(if now.is_some_and(|now| now.playing) {
            ns_string!("暂停")
        } else {
            ns_string!("播放")
        });
        self.toggle.setEnabled(now.is_some());
        self.next.setEnabled(now.is_some());
        self.previous.setEnabled(now.is_some());
    }
}

/// 所有 Objective-C 对象都按 AnyObject 放进字典。
fn any<T: Message>(object: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: 任何 Objective-C 对象都是 AnyObject，这里只放宽类型。
    unsafe { Retained::cast_unchecked(object) }
}

fn artwork_from(bytes: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))?;
    let size = image.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let handler = RcBlock::new(move |_: CGSize| NonNull::from(&*image));
    // SAFETY: 回调持有 image，返回的指针在系统使用期间有效。
    Some(unsafe {
        MPMediaItemArtwork::initWithBoundsSize_requestHandler(
            MPMediaItemArtwork::alloc(),
            size,
            &handler,
        )
    })
}

struct NowPlayingCenter {
    center: Retained<MPNowPlayingInfoCenter>,
    // 同一张封面只下载、解码一次；url 用来丢弃迟到的结果。
    cover: Option<(String, Option<Retained<MPMediaItemArtwork>>)>,
    current: Option<NowPlaying>,
}

impl NowPlayingCenter {
    fn publish(&self) {
        let Some(now) = &self.current else {
            // SAFETY: 主线程上调用 MediaPlayer。
            unsafe {
                self.center.setNowPlayingInfo(None);
                self.center
                    .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
            }
            return;
        };
        // SAFETY: 这些属性键是框架导出的常量，取值类型符合 MediaPlayer 文档。
        unsafe {
            let mut keys: Vec<&NSString> = vec![
                MPMediaItemPropertyTitle,
                MPMediaItemPropertyArtist,
                MPNowPlayingInfoPropertyElapsedPlaybackTime,
                MPNowPlayingInfoPropertyPlaybackRate,
            ];
            let mut values = vec![
                any(NSString::from_str(&now.title)),
                any(NSString::from_str(&now.artist)),
                any(NSNumber::new_f64(now.position.as_secs_f64())),
                any(NSNumber::new_f64(if now.playing { 1.0 } else { 0.0 })),
            ];
            if let Some(duration) = now.duration {
                keys.push(MPMediaItemPropertyPlaybackDuration);
                values.push(any(NSNumber::new_f64(duration.as_secs_f64())));
            }
            if let Some((url, Some(artwork))) = &self.cover
                && now.cover_url.as_deref() == Some(url)
            {
                keys.push(MPMediaItemPropertyArtwork);
                values.push(any(artwork.clone()));
            }
            let info = NSDictionary::from_retained_objects(&keys, &values);
            self.center.setNowPlayingInfo(Some(&info));
            self.center.setPlaybackState(if now.playing {
                MPNowPlayingPlaybackState::Playing
            } else {
                MPNowPlayingPlaybackState::Paused
            });
        }
    }
}

struct SystemMedia {
    menu: StatusMenu,
    center: NowPlayingCenter,
    cover_task: Option<Task<()>>,
}

impl SystemMedia {
    fn apply(this: &Rc<RefCell<Self>>, update: Update, cx: &mut App) {
        let wanted = {
            let mut system = this.borrow_mut();
            let now = match update {
                Update::Clear => None,
                Update::Show(now) => Some(now),
            };
            system.menu.show(now.as_ref());
            let url = now.as_ref().and_then(|now| now.cover_url.as_deref());
            let previous = system.center.cover.as_ref().map(|(url, _)| url.as_str());
            let wanted = if url == previous {
                None
            } else {
                system.cover_task = None;
                system.center.cover = url.map(|url| (url.to_owned(), None));
                url.map(str::to_owned)
            };
            system.center.current = now;
            system.center.publish();
            wanted
        };
        let Some(url) = wanted else {
            return;
        };
        // 封面失败只是少一张图，不重试：同一 url 已记为处理过。
        let system = Rc::downgrade(this);
        this.borrow_mut().cover_task = Some(cx.spawn(async move |_| {
            let request_url = url.clone();
            let result = crate::io_pool::run_or(
                move || crate::artwork::cover_bytes(&request_url),
                || Err(()),
            )
            .await;
            let Some(system) = system.upgrade() else {
                return;
            };
            let mut system = system.borrow_mut();
            if system
                .center
                .cover
                .as_ref()
                .is_some_and(|(loaded, _)| *loaded == url)
            {
                system.cover_task = None;
                if let Ok(bytes) = result {
                    system.center.cover = Some((url, artwork_from(&bytes)));
                    system.center.publish();
                }
            }
        }));
    }
}

fn on_command(
    command: Retained<MPRemoteCommand>,
    app: &AsyncApp,
    action: impl Fn(&MPRemoteCommandEvent, &mut Vec<Command>) + 'static,
) {
    let app = app.clone();
    let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
        // 排到前台任务要求在主线程；框架实际在主线程回调，不在时宁可失败也不跨线程碰应用。
        if MainThreadMarker::new().is_none() {
            return MPRemoteCommandHandlerStatus::CommandFailed;
        }
        let mut commands = Vec::with_capacity(1);
        // SAFETY: 系统在回调期间保证事件对象有效。
        action(unsafe { event.as_ref() }, &mut commands);
        later(&app, move |cx| {
            for command in commands {
                send(command, cx);
            }
        });
        MPRemoteCommandHandlerStatus::Success
    });
    // SAFETY: 主线程注册；命令中心单例和回调都活到进程结束，所以不保留注销用的令牌。
    unsafe {
        command.setEnabled(true);
        let _ = command.addTargetWithHandler(&handler);
    }
}

fn register_commands(app: &AsyncApp) {
    // SAFETY: 主线程读取系统单例。
    let (play, pause, toggle, next, previous, seek) = unsafe {
        let center = MPRemoteCommandCenter::sharedCommandCenter();
        (
            center.playCommand(),
            center.pauseCommand(),
            center.togglePlayPauseCommand(),
            center.nextTrackCommand(),
            center.previousTrackCommand(),
            center.changePlaybackPositionCommand(),
        )
    };
    on_command(play, app, |_, out| out.push(Command::Play));
    on_command(pause, app, |_, out| out.push(Command::Pause));
    on_command(toggle, app, |_, out| out.push(Command::Toggle));
    on_command(next, app, |_, out| out.push(Command::Next));
    on_command(previous, app, |_, out| out.push(Command::Previous));
    on_command(Retained::into_super(seek), app, |event, out| {
        // SAFETY: 该命令的事件固定是这个子类。
        let event = unsafe {
            &*(event as *const MPRemoteCommandEvent as *const MPChangePlaybackPositionCommandEvent)
        };
        // SAFETY: 回调期间读取事件属性。
        if let Ok(position) = Duration::try_from_secs_f64(unsafe { event.positionTime() }) {
            out.push(Command::Seek(position));
        }
    });
}

/// 建立菜单栏图标、注册媒体键并开始同步“正在播放”。只在应用启动时、主线程调用一次。
pub fn install(cx: &mut App) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = cx.to_async();
    register_commands(&app);
    let system = Rc::new(RefCell::new(SystemMedia {
        menu: StatusMenu::new(app, mtm),
        cover_task: None,
        center: NowPlayingCenter {
            // SAFETY: 主线程读取系统单例。
            center: unsafe { MPNowPlayingInfoCenter::defaultCenter() },
            cover: None,
            current: None,
        },
    }));
    let playback = crate::playback::AppServices::ensure(cx).playback;
    let mut presenter = Presenter::default();
    if let Some(update) = presenter.update(playback.read(cx).state(), std::time::Instant::now()) {
        SystemMedia::apply(&system, update, cx);
    }
    cx.observe(&playback, move |playback, cx| {
        let update = presenter.update(playback.read(cx).state(), std::time::Instant::now());
        if let Some(update) = update {
            SystemMedia::apply(&system, update, cx);
        }
    })
    .detach();
}
