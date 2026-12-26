//! 系统托盘：后台运行入口、窗口隐藏与恢复。
//!
//! 关闭窗口不再退出进程：窗口隐藏到后台，托盘图标保留；
//! 托盘左键或菜单恢复窗口，菜单退出。托盘创建失败时保持关闭即退出的旧行为。

use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

use gpui::{App, AsyncApp, Window, WindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::Desktop;

const SHOW_MENU: &str = "show";
const QUIT_MENU: &str = "quit";
const TOOLTIP: &str = "小猪 WordTTS";
/// Windows 按固定 GUID 识别托盘图标，跨版本保留用户的钉住与溢出区设置。
const WINDOWS_GUID: u128 = 0x776f_7264_7474_735f_7472_6179_0000_0001;

static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
enum TrayAction {
    Show,
    Quit,
}

#[derive(Default)]
struct TraySignal {
    actions: Vec<TrayAction>,
    waker: Option<Waker>,
}

#[derive(Clone, Default)]
struct TrayQueue(Arc<Mutex<TraySignal>>);

impl TrayQueue {
    fn push(&self, action: TrayAction) {
        let waker = {
            let mut signal = self.0.lock().unwrap_or_else(|error| error.into_inner());
            signal.actions.push(action);
            signal.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    async fn drain(&self) -> Vec<TrayAction> {
        poll_fn(|cx| {
            let mut signal = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if signal.actions.is_empty() {
                signal.waker = Some(cx.waker().clone());
                Poll::Pending
            } else {
                Poll::Ready(std::mem::take(&mut signal.actions))
            }
        })
        .await
    }
}

/// 安装托盘并接管窗口关闭行为。托盘创建失败时不改写关闭语义。
pub(crate) fn install(cx: &mut App, window: WindowHandle<Desktop>) {
    // 必须在创建托盘图标前注册事件回调，避免 OnceCell 在首个 OS 事件到达时锁死为 None。
    let queue = TrayQueue::default();
    let icon_queue = queue.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            }
        ) {
            icon_queue.push(TrayAction::Show);
        }
    }));

    let menu_queue = queue.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == QUIT_MENU {
            menu_queue.push(TrayAction::Quit);
        } else if event.id == SHOW_MENU {
            menu_queue.push(TrayAction::Show);
        }
    }));

    let Some(tray) = build_tray() else {
        return;
    };
    TRAY_ACTIVE.store(true, Ordering::Release);

    let _ = window.update(cx, |_, window, cx| {
        window.on_window_should_close(cx, |window, cx| {
            let required_update = window
                .root::<Desktop>()
                .flatten()
                .is_some_and(|root| root.read(cx).startup.is_required_update());
            if required_update {
                cx.quit();
                return true;
            }
            if TRAY_ACTIVE.load(Ordering::Acquire) {
                hide(window);
                false
            } else {
                true
            }
        });
    });

    cx.spawn(async move |cx: &mut AsyncApp| {
        // 托盘图标随任务存活，退出进程时随任务一起释放。
        let _tray = tray;
        loop {
            let actions = queue.drain().await;
            let quit = actions
                .iter()
                .any(|action| matches!(action, TrayAction::Quit));
            let show = actions
                .iter()
                .any(|action| matches!(action, TrayAction::Show));
            if show || quit {
                cx.update(|cx| {
                    if quit {
                        cx.quit();
                    } else {
                        restore(window, cx);
                    }
                });
            }
        }
    })
    .detach();
}

/// Cmd/Ctrl+W 等关闭动作的统一入口。
pub(crate) fn close_window(window: &mut Window) {
    if TRAY_ACTIVE.load(Ordering::Acquire) {
        hide(window);
    } else {
        window.remove_window();
    }
}

fn restore(window: WindowHandle<Desktop>, cx: &mut App) {
    let _ = window.update(cx, |desktop, window, cx| {
        show(window);
        window.focus(&desktop.focus, cx);
    });
    cx.activate(true);
}

pub(crate) fn reopen(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .iter()
        .find_map(|window| window.downcast::<Desktop>())
    {
        restore(window, cx);
    }
}

fn build_tray() -> Option<TrayIcon> {
    let menu = Menu::new();
    menu.append(&MenuItem::with_id(SHOW_MENU, "打开主窗口", true, None))
        .ok()?;
    menu.append(&MenuItem::with_id(QUIT_MENU, "退出", true, None))
        .ok()?;
    TrayIconBuilder::new()
        .with_tooltip(TOOLTIP)
        .with_icon(icon()?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(true)
        .with_guid(WINDOWS_GUID)
        .build()
        .ok()
}

fn icon() -> Option<Icon> {
    let image = image::load_from_memory_with_format(
        include_bytes!("../../assets/brand.png"),
        image::ImageFormat::Png,
    )
    .ok()?
    .into_rgba8();
    // 菜单栏图标按点数缩放，保留原始像素在 Retina 下更清晰；任务栏取 32px 常规尺寸。
    #[cfg(not(target_os = "macos"))]
    let image = image::imageops::resize(&image, 32, 32, image::imageops::FilterType::Lanczos3);
    let (width, height) = (image.width(), image.height());
    Icon::from_rgba(image.into_raw(), width, height).ok()
}

/// 隐藏到后台：macOS 移出屏幕（Dock 图标保留），Windows 从任务栏隐藏，
/// Linux 最小化（Wayland 无法由客户端隐藏窗口，任务栏条目保留）。
#[cfg(target_os = "macos")]
fn hide(window: &Window) {
    use objc2::{msg_send, runtime::AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::AppKit(handle) = handle.as_raw()
    {
        unsafe {
            let view = handle.ns_view.cast::<AnyObject>().as_ref();
            let native: *mut AnyObject = msg_send![view, window];
            if let Some(native) = native.as_ref() {
                let _: () = msg_send![native, orderOut: None::<&AnyObject>];
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn hide(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

#[cfg(target_os = "linux")]
fn hide(window: &Window) {
    window.minimize_window();
}

#[cfg(target_os = "macos")]
fn show(window: &Window) {
    // makeKeyAndOrderFront 会把 orderOut 的窗口重新映射到屏幕。
    window.activate_window();
}

#[cfg(target_os = "windows")]
fn show(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOW, ShowWindow};

    // 隐藏的窗口不是最小化状态，activate 不会替你显示它。
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
    }
    window.activate_window();
}

#[cfg(target_os = "linux")]
fn show(window: &Window) {
    window.activate_window();
}
