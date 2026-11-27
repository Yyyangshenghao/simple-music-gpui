//! Windows 通知区域。收到系统消息后在前台队列处理，播放状态始终来自应用服务。
use crate::playback::{AppServices, PlaybackState};
use gpui_kit::{App, AppContext, AsyncApp, Context, Global, IntoElement, Render, Window, div};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    ptr::{null, null_mut},
    rc::{Rc, Weak},
};
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Input::KeyboardAndMouse::{GetKeyState, VK_APPS, VK_F10, VK_SHIFT},
        Shell::*,
        WindowsAndMessaging::*,
    },
};
use windows_sys::w;

const TRAY_EVENT: u32 = WM_APP + 1;
const SHOW_PANEL: u32 = WM_APP + 2;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const ICON_ID: u32 = 1;
const WINDOW_CLASS: windows_sys::core::PCWSTR = w!("SimpleMusicTray");
const ICON_FILE: &[u8] = include_bytes!("../assets/tray.ico");
const ICON_RESOURCE_OFFSET: usize = 22; // 单图 ICO 的目录标头（6 字节）和目录项（16 字节）。

// CreateIconFromResourceEx 要求图像数据从 4 字节对齐地址开始。
#[repr(C, align(4))]
struct IconFile {
    _padding: [u8; 2],
    bytes: [u8; ICON_FILE.len()],
}
static TRAY_ICON: IconFile = IconFile {
    _padding: [0; 2],
    bytes: *include_bytes!("../assets/tray.ico"),
};

thread_local! {
    // WindowProc 与 GPUI 共用主线程。弱引用让 App 负责托盘的生命周期。
    static TRAY: RefCell<Weak<Tray>> = const { RefCell::new(Weak::new()) };
}

struct Installed(Rc<Tray>);
impl Global for Installed {}

struct Tray {
    app: AsyncApp,
    hwnd: HWND,
    instance: HINSTANCE,
    taskbar_created: u32,
    icon: HICON,
    tip: Cell<[u16; 128]>,
    track_session: Cell<Option<u64>>,
    pending_panel: Cell<Option<(HWND, RECT)>>,
}

impl Tray {
    fn new(app: AsyncApp) -> std::io::Result<Rc<Self>> {
        // SAFETY: 类名为进程期常量，窗口和图标由当前 UI 线程创建并在同一线程销毁。
        unsafe {
            let instance = GetModuleHandleW(null());
            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            if taskbar_created == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: WINDOW_CLASS,
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // 隐藏的顶级窗口接收 Explorer 重启广播，HWND_MESSAGE 不接收广播。
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                WINDOW_CLASS,
                w!("Simple Music"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                let error = std::io::Error::last_os_error();
                UnregisterClassW(WINDOW_CLASS, instance);
                return Err(error);
            }
            let image = &TRAY_ICON.bytes[ICON_RESOURCE_OFFSET..];
            let icon = CreateIconFromResourceEx(
                image.as_ptr(),
                image.len() as u32,
                1,
                0x0003_0000,
                0,
                0,
                0,
            );
            let tray = Rc::new(Self {
                app,
                hwnd,
                instance,
                taskbar_created,
                icon,
                tip: Cell::new(tooltip("Simple Music")),
                track_session: Cell::new(None),
                pending_panel: Cell::new(None),
            });
            if icon.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            TRAY.with_borrow_mut(|current| *current = Rc::downgrade(&tray));
            Ok(tray)
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: TRAY_EVENT,
            hIcon: self.icon,
            szTip: self.tip.get(),
            ..Default::default()
        }
    }

    fn register(&self) -> bool {
        let mut data = self.data();
        // SAFETY: 通知数据只在调用期间被读取，句柄在 Tray 生命周期内有效。
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                return false;
            }
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if Shell_NotifyIconW(NIM_SETVERSION, &data) == 0 {
                Shell_NotifyIconW(NIM_DELETE, &data);
                return false;
            }
        }
        true
    }

    fn available(&self) -> bool {
        // SAFETY: 通知数据只在调用期间被读取。
        (unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) != 0 }) || self.register()
    }

    fn update_tip(&self, state: &PlaybackState) {
        let track = state.current_track();
        let session = track.map(|_| state.session);
        if self.track_session.replace(session) == session {
            return;
        }
        let text = match track {
            Some(track) if !track.artist.is_empty() => format!("{}\n{}", track.title, track.artist),
            Some(track) => track.title.clone(),
            None => "Simple Music".to_owned(),
        };
        let tip = tooltip(&text);
        if self.tip.replace(tip) != tip {
            // SAFETY: 更新失败时保留最新文本，Explorer 重建图标时会读取。
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) };
        }
    }

    fn anchor(&self, keyboard: bool) -> Option<RECT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        let mut rect = RECT::default();
        let mut cursor = POINT::default();
        // SAFETY: 在回调入口采样，避免查询 Explorer 或切换前台后才读取位置。
        let pointer = unsafe { GetCursorPos(&mut cursor) } != 0;
        // SAFETY: 句柄有效，Windows 只在调用期间写入矩形。
        let icon = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) } == 0
            && rect.left < rect.right
            && rect.top < rect.bottom;
        menu_anchor(icon.then_some(rect), pointer.then_some(cursor), keyboard)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: 先注销 Explorer 项，再释放由 Tray 独占的窗口和图标。
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            DestroyWindow(self.hwnd);
            if !self.icon.is_null() {
                DestroyIcon(self.icon);
            }
            UnregisterClassW(WINDOW_CLASS, self.instance);
        }
    }
}

fn menu_anchor(icon: Option<RECT>, pointer: Option<POINT>, keyboard: bool) -> Option<RECT> {
    if let Some(rect) = icon
        && (keyboard
            || pointer.is_none_or(|p| {
                p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
            }))
    {
        return Some(rect);
    }
    // 第三方托盘可能在别处绘制图标，Explorer 仍会返回系统托盘中同一图标的矩形。
    pointer.map(|p| RECT {
        left: p.x,
        top: p.y,
        right: p.x + 1,
        bottom: p.y + 1,
    })
}

fn keyboard_context(wparam: WPARAM) -> bool {
    // SAFETY: 读取当前 UI 线程的键盘队列状态。托盘回调的 wParam
    // 未保证包含坐标，但第三方转发的键盘消息可能带 (-1, -1) 标记。
    unsafe {
        GetKeyState(i32::from(VK_APPS)) < 0
            || (GetKeyState(i32::from(VK_SHIFT)) < 0 && GetKeyState(i32::from(VK_F10)) < 0)
            || wparam as u32 == u32::MAX
    }
}

fn panel_bounds(anchor: RECT, work: RECT, dpi: u32) -> RECT {
    let scale = dpi as f32 / 96.0;
    let margin = (8.0 * scale).round() as i32;
    let width = ((crate::tray_panel::WIDTH * scale).round() as i32).min(work.right - work.left);
    let height = ((crate::tray_panel::HEIGHT * scale).round() as i32).min(work.bottom - work.top);
    let centered_x = anchor.left + (anchor.right - anchor.left - width) / 2;
    let centered_y = anchor.top + (anchor.bottom - anchor.top - height) / 2;
    let (left, top) = if anchor.left >= work.right {
        (work.right - width - margin, centered_y)
    } else if anchor.right <= work.left {
        (work.left + margin, centered_y)
    } else if anchor.bottom <= work.top {
        (centered_x, work.top + margin)
    } else if anchor.top - height - margin >= work.top {
        (centered_x, anchor.top - height - margin)
    } else {
        (centered_x, anchor.bottom + margin)
    };
    let left = left.clamp(work.left, work.right - width);
    let top = top.clamp(work.top, work.bottom - height);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn position_panel(hwnd: HWND, anchor: RECT) -> bool {
    // SAFETY: 在下一条 Win32 消息里设置位置，此时 GPUI 未借用 App。
    unsafe {
        let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return false;
        }
        let (mut dpi, mut dpi_y) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) < 0 {
            dpi = 96;
        }
        let bounds = panel_bounds(anchor, info.rcWork, dpi);
        let shown = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_SHOWWINDOW,
        ) != 0;
        shown && SetForegroundWindow(hwnd) != 0
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(tray) = TRAY.with_borrow(Weak::upgrade)
        && tray.hwnd == hwnd
    {
        if message == tray.taskbar_created {
            tray.register();
            return 0;
        }
        if message == SHOW_PANEL {
            if let Some((panel, anchor)) = tray.pending_panel.take()
                && !position_panel(panel, anchor)
            {
                tray.app
                    .spawn(async |app| app.update(crate::tray_panel::close))
                    .detach();
            }
            return 0;
        }
        if message == TRAY_EVENT {
            match (lparam & 0xffff) as u32 {
                WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => {
                    tray.pending_panel.take();
                    tray.app
                        .spawn(async |app| {
                            app.update(|cx| {
                                crate::tray_panel::close(cx);
                                crate::open_main_window(cx);
                            })
                        })
                        .detach();
                }
                WM_CONTEXTMENU => {
                    let Some(anchor) = tray.anchor(keyboard_context(wparam)) else {
                        return 0;
                    };
                    let task = tray.app.clone();
                    task.spawn(async move |app| {
                        if let Some(panel) = app.update(crate::tray_panel::open) {
                            tray.pending_panel.set(Some((panel, anchor)));
                            // SAFETY: Tray 在调用期间持有 HWND，消息不携带指针。
                            if unsafe { PostMessageW(tray.hwnd, SHOW_PANEL, 0, 0) } == 0 {
                                tray.pending_panel.take();
                                app.update(crate::tray_panel::close);
                            }
                        }
                    })
                    .detach();
                }
                _ => {}
            }
            return 0;
        }
    }
    // SAFETY: 未处理的消息和原始参数交给 Win32 默认窗口过程。
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn tooltip(text: &str) -> [u16; 128] {
    let mut result = [0; 128];
    let mut len = 0;
    for ch in text.chars().filter(|&ch| ch != '\0') {
        let next = len + ch.len_utf16();
        if next >= result.len() {
            break;
        }
        ch.encode_utf16(&mut result[len..next]);
        len = next;
    }
    result
}

pub fn available(cx: &App) -> bool {
    cx.try_global::<Installed>()
        .is_some_and(|tray| tray.0.available())
}

struct Parked;

impl Render for Parked {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub fn raw_hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

fn set_window_visibility(window: &Window, command: i32) -> bool {
    // SAFETY: HWND 由 GPUI 持有。异步显示命令避免在 GPUI 更新窗口期间重入。
    raw_hwnd(window).is_some_and(|hwnd| unsafe { ShowWindowAsync(hwnd, command) != 0 })
}

pub fn hide_window(window: &Window) -> bool {
    set_window_visibility(window, SW_HIDE)
}

pub fn park(window: &mut Window, cx: &mut App) {
    if hide_window(window) {
        // UI Automation 可能仍持有该 HWND 的 AccessKit provider。保留句柄，
        // 卸载播放器视图以结束视图任务并释放封面纹理。
        set_parked(window, cx, true);
    }
}

pub fn restore(window: &mut Window, cx: &mut App) {
    if window.root::<Parked>().flatten().is_some() && set_window_visibility(window, SW_SHOW) {
        set_parked(window, cx, false);
    }
}

fn set_parked(window: &mut Window, cx: &mut App, parked: bool) {
    if parked {
        window.replace_root(cx, |_, _| Parked);
    } else {
        window.replace_root(cx, |window, cx| {
            let view = cx.new(|cx| crate::MusicDemo::new(window, cx));
            gpui_kit::base::Root::new(view, window, cx)
        });
    }
}

pub fn has_player_window(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|handle| {
        !crate::tray_panel::owns_window(handle, cx)
            && handle
                .update(cx, |_, window, _| {
                    window.root::<Parked>().flatten().is_none()
                })
                .unwrap_or(false)
    })
}

pub fn install(cx: &mut App) {
    let tray = match Tray::new(cx.to_async()) {
        Ok(tray) => tray,
        Err(error) => {
            eprintln!("无法初始化系统托盘：{error}");
            return;
        }
    };
    let playback = AppServices::ensure(cx).playback;
    tray.update_tip(playback.read(cx).state());
    if !tray.register() {
        eprintln!("系统托盘尚不可用");
    }
    let weak = Rc::downgrade(&tray);
    cx.observe(&playback, move |playback, cx| {
        if let Some(tray) = weak.upgrade() {
            tray.update_tip(playback.read(cx).state());
        }
    })
    .detach();
    cx.set_global(Installed(tray));
    cx.on_app_quit(|cx| {
        cx.remove_global::<Installed>();
        async {}
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, WindowOptions};

    #[test]
    fn popup_follows_a_forwarded_right_click_instead_of_the_explorer_icon() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let explorer_icon = RECT {
            left: -24,
            top: 1040,
            right: 0,
            bottom: 1064,
        };
        let mydock_click = POINT { x: -480, y: 14 };
        let anchor = menu_anchor(Some(explorer_icon), Some(mydock_click), false).unwrap();
        let pane = panel_bounds(anchor, work, 120);
        assert_eq!(pane.top, 25);
        assert!(pane.left < mydock_click.x && pane.right > mydock_click.x);

        let native_click = POINT { x: -12, y: 1052 };
        let anchor = menu_anchor(Some(explorer_icon), Some(native_click), false).unwrap();
        assert_eq!(anchor.top, explorer_icon.top);
        let anchor = menu_anchor(Some(explorer_icon), Some(mydock_click), true).unwrap();
        assert_eq!(anchor.top, explorer_icon.top);
    }

    #[test]
    fn panel_fits_the_icon_monitor_at_different_dpi() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let bottom_icon = RECT {
            left: -20,
            top: 1041,
            right: -1,
            bottom: 1060,
        };
        let pane = panel_bounds(bottom_icon, work, 144);
        assert_eq!(pane.right, work.right);
        assert_eq!(pane.bottom, bottom_icon.top - 12);
        assert_eq!(pane.right - pane.left, 531);

        let top_work = RECT { top: 40, ..work };
        let top_icon = RECT {
            top: 0,
            bottom: 40,
            ..bottom_icon
        };
        let pane = panel_bounds(top_icon, top_work, 96);
        assert_eq!(pane.top, 48);

        let left_icon = RECT {
            left: -1960,
            right: -1920,
            top: 5,
            bottom: 25,
        };
        let pane = panel_bounds(left_icon, work, 96);
        assert_eq!(pane.left, work.left + 8);
        assert_eq!(pane.top, work.top);
    }

    #[gpui_kit::test]
    fn replacing_the_hidden_window_root_releases_the_view_and_keeps_playback(
        cx: &mut TestAppContext,
    ) {
        let (handle, view, playback) = cx.update(|cx| {
            gpui_kit::init(cx);
            let playback = AppServices::ensure(cx).playback;
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| crate::MusicDemo::new(window, cx))
                })
                .unwrap();
            (handle, view, playback)
        });
        let old_view = view.downgrade();
        drop(view);

        for _ in 0..2 {
            cx.update_window(handle, |_, window, cx| set_parked(window, cx, true))
                .unwrap();
            cx.run_until_parked();
            assert!(old_view.upgrade().is_none());
            assert_eq!(cx.windows().len(), 1);
            cx.update(|cx| assert!(!has_player_window(cx)));

            cx.update_window(handle, |_, window, cx| set_parked(window, cx, false))
                .unwrap();
            cx.run_until_parked();
            cx.update(|cx| {
                assert!(has_player_window(cx));
                assert_eq!(AppServices::ensure(cx).playback, playback);
            });
        }
    }
}
