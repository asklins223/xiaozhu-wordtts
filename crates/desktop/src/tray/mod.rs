//! 系统托盘：后台运行入口、窗口隐藏与恢复。
//!
//! 关闭窗口不再退出进程：窗口隐藏到后台，托盘图标保留；
//! 托盘左键或菜单恢复窗口，菜单退出。托盘创建失败时保持关闭即退出的旧行为。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{App, AsyncApp, Window, WindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::Desktop;

const SHOW_MENU: &str = "show";
const QUIT_MENU: &str = "quit";
const TOOLTIP: &str = "小猪 WordTTS";
const EVENT_POLL: Duration = Duration::from_millis(50);
/// Windows 按固定 GUID 识别托盘图标，跨版本保留用户的钉住与溢出区设置。
const WINDOWS_GUID: u128 = 0x776f_7264_7474_735f_7472_6179_0000_0001;

static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 安装托盘并接管窗口关闭行为。托盘创建失败时不改写关闭语义。
pub(crate) fn install(cx: &mut App, window: WindowHandle<Desktop>) {
    let Some(tray) = build_tray() else {
        return;
    };
    TRAY_ACTIVE.store(true, Ordering::Release);

    let _ = window.update(cx, |_, window, cx| {
        window.on_window_should_close(cx, |window, _| {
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
            let mut show = false;
            let mut quit = false;
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        ..
                    }
                ) {
                    show = true;
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                show |= event.id == SHOW_MENU;
                quit |= event.id == QUIT_MENU;
            }
            if show || quit {
                cx.update(|cx| {
                    if quit {
                        cx.quit();
                    } else {
                        restore(window, cx);
                    }
                });
            }
            cx.background_executor().timer(EVENT_POLL).await;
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
