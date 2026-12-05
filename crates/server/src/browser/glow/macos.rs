//! 将透明提示面板放在受控浏览器的普通窗口层。父进程通过管道控制显示和退出。
//! 只有同一浏览器进程的主窗口唯一可定位时才绘制。

use std::sync::mpsc::TryRecvError;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, rc::autoreleasepool,
    runtime::Bool, runtime::NSObject,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSPanel,
    NSResponder, NSScreen, NSWindow, NSWindowAnimationBehavior, NSWindowOrderingMode,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGNullWindowID, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::{NSDate, NSRunLoop};
use objc2_quartz_core::{CALayer, CATransaction};

use super::badge::macos::Badge;
use super::curtain::Curtain;
use super::{CommandLine, read_commands};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

const WINDOW_TICK: Duration = Duration::from_millis(40);
const GLOW_MARGIN: f64 = 16.0;
const CORNER_RADIUS: f64 = 12.0;

type WindowInfo = CFDictionary<CFString, CFType>;

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WordTTSGlowPanel"]
    struct GlowPanel;

    impl GlowPanel {
        // 面板要跟随浏览器外沿，顶部光晕允许延伸到菜单栏所在区域。
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame(&self, frame: CGRect, _screen: Option<&NSScreen>) -> CGRect {
            frame
        }
    }
);

/// CGWindowList 顺序里的一个窗口（front-to-back）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct ListedWindow {
    number: i64,
    owner_pid: i64,
    layer: i64,
}

/// 同一 PID 的可见主窗口必须在列表里恰好一个；0 个或多个都降级。
fn unique_main_window(pid: i64, windows: &[ListedWindow]) -> Option<usize> {
    let mut found = None;
    for (index, window) in windows.iter().enumerate() {
        if window.owner_pid == pid && window.layer == 0 {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

/// 面板是否紧贴在浏览器窗口正上方（列表前一位即面板）。
fn directly_above(windows: &[ListedWindow], browser_index: usize, panel_number: i64) -> bool {
    windows[..browser_index]
        .iter()
        .rev()
        .find(|window| window.layer == 0)
        .is_some_and(|window| window.number == panel_number)
}

/// CG 全局坐标（主屏左上原点、y 向下）转 NS 全局坐标（主屏左下原点、y 向上）。
fn frame_for_bounds(bounds: CGRect, display_top: f64) -> CGRect {
    CGRect::new(
        CGPoint::new(
            bounds.origin.x - GLOW_MARGIN,
            display_top - bounds.origin.y - bounds.size.height - GLOW_MARGIN,
        ),
        CGSize::new(
            bounds.size.width + 2.0 * GLOW_MARGIN,
            bounds.size.height + 2.0 * GLOW_MARGIN,
        ),
    )
}

/// 子进程入口：必须在 macOS 主线程上调用（tokio Runtime 建立之前）。
pub fn run(pid: u32) -> Result<()> {
    ensure!(pid != 0, "无效的浏览器进程号");
    let main_thread = MainThreadMarker::new().context("窗口光效需要在 macOS 主线程启动")?;
    let commands = read_commands();
    let mut glow = WindowGlow::new(main_thread, i64::from(pid))?;
    let mut desired = None;
    let mut reported = false;
    let mut last_sync = None;
    loop {
        loop {
            match commands.try_recv() {
                Ok(CommandLine::Show { animated }) => {
                    let reduced: Bool = unsafe {
                        msg_send![
                            &*NSWorkspace::sharedWorkspace(),
                            accessibilityDisplayShouldReduceMotion
                        ]
                    };
                    let mode = Some(animated && !reduced.as_bool());
                    if desired != mode {
                        desired = mode;
                        last_sync = None;
                    }
                }
                Ok(CommandLine::Hide) => {
                    desired = None;
                    glow.hide();
                }
                Ok(CommandLine::Quit) => return Ok(()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if last_sync.is_none_or(|instant: Instant| instant.elapsed() >= WINDOW_TICK) {
            autoreleasepool(|_| glow.sync(desired));
            last_sync = Some(Instant::now());
        }
        if glow.visible != reported {
            reported = glow.visible;
            super::report_visibility(reported)?;
        }
        pump_appkit(WINDOW_TICK);
    }
}

struct WindowGlow {
    main_thread: MainThreadMarker,
    pid: i64,
    panel: Retained<GlowPanel>,
    curtain: Curtain,
    badge: Badge,
    visible: bool,
    shown_bounds: Option<CGRect>,
    animated: bool,
}

struct Placement {
    browser_number: i64,
    bounds: CGRect,
    directly_above: bool,
}

impl WindowGlow {
    fn new(main_thread: MainThreadMarker, pid: i64) -> Result<Self> {
        let app = NSApplication::sharedApplication(main_thread);
        ensure!(
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory),
            "无法创建不抢占焦点的辅助窗口"
        );
        app.finishLaunching();

        let initial_frame = CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0));
        let styles = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: GlowPanel inherits NSPanel's designated initializer and is allocated on the main thread.
        let panel: Retained<GlowPanel> = unsafe {
            msg_send![
                main_thread.alloc::<GlowPanel>(),
                initWithContentRect: initial_frame,
                styleMask: styles,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setLevel(0);
        panel.setHidesOnDeactivate(false);
        panel.setIgnoresMouseEvents(true);
        panel.setExcludedFromWindowsMenu(true);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);

        let view = panel.contentView().context("辅助窗口缺少内容视图")?;
        let layer = CALayer::layer();
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);

        let curtain = Curtain::new(&layer);
        let badge = Badge::new(&layer);

        Ok(Self {
            main_thread,
            pid,
            panel,
            curtain,
            badge,
            visible: false,
            shown_bounds: None,
            animated: false,
        })
    }

    fn sync(&mut self, desired: Option<bool>) {
        let Some(animated) = desired else {
            self.hide();
            return;
        };
        let Some(placement) = self.lookup() else {
            self.hide();
            return;
        };
        let resized = self
            .shown_bounds
            .is_none_or(|bounds| bounds.size != placement.bounds.size);
        if self.shown_bounds != Some(placement.bounds) {
            self.align(placement.bounds);
            self.shown_bounds = Some(placement.bounds);
        }
        if resized {
            let browser = CGRect::new(
                CGPoint::new(GLOW_MARGIN, GLOW_MARGIN),
                placement.bounds.size,
            );
            self.curtain
                .configure(browser, self.panel.frame().size, CORNER_RADIUS);
        }
        if !self.visible || self.animated != animated {
            self.curtain.set_breathing(animated);
            self.animated = animated;
        }
        if !self.visible || !placement.directly_above {
            // 始终紧贴浏览器窗口上方，其他应用前层窗口可以覆盖两者。
            self.panel.orderWindow_relativeTo(
                NSWindowOrderingMode::Above,
                placement.browser_number as isize,
            );
            self.panel.display();
            CATransaction::flush();
            self.visible = true;
        }
    }

    fn hide(&mut self) {
        self.shown_bounds = None;
        if std::mem::replace(&mut self.visible, false) {
            self.curtain.set_breathing(false);
            self.panel.orderOut(None);
            CATransaction::flush();
        }
    }

    fn lookup(&self) -> Option<Placement> {
        let windows = onscreen_windows()?;
        let listed = listed_windows(&windows);
        let index = unique_main_window(self.pid, &listed)?;
        let browser = listed[index];
        let panel_number = self.panel.windowNumber() as i64;
        Some(Placement {
            browser_number: browser.number,
            bounds: window_bounds(&windows, browser.number)?,
            directly_above: directly_above(&listed, index, panel_number),
        })
    }

    fn align(&self, bounds: CGRect) {
        self.panel.setFrame_display(
            frame_for_bounds(bounds, display_top(self.main_thread)),
            false,
        );
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let browser = CGRect::new(CGPoint::new(GLOW_MARGIN, GLOW_MARGIN), bounds.size);
        self.badge.align(browser, self.panel.backingScaleFactor());
        CATransaction::commit();
    }
}

impl Drop for WindowGlow {
    fn drop(&mut self) {
        self.panel.orderOut(None);
        CATransaction::flush();
    }
}

fn display_top(main_thread: MainThreadMarker) -> f64 {
    NSScreen::screens(main_thread)
        .firstObject()
        .map(|screen| {
            let frame = screen.frame();
            frame.origin.y + frame.size.height
        })
        .unwrap_or(0.0)
}

fn listed_windows(windows: &CFArray<WindowInfo>) -> Vec<ListedWindow> {
    windows
        .iter()
        .filter_map(|info| {
            Some(ListedWindow {
                number: window_number_value(&info, unsafe { kCGWindowNumber })?,
                owner_pid: window_number_value(&info, unsafe { kCGWindowOwnerPID })?,
                layer: window_number_value(&info, unsafe { kCGWindowLayer })?,
            })
        })
        .collect()
}

fn window_bounds(windows: &CFArray<WindowInfo>, number: i64) -> Option<CGRect> {
    for info in windows {
        if window_number_value(&info, unsafe { kCGWindowNumber }) != Some(number) {
            continue;
        }
        let dict = info
            .get(unsafe { kCGWindowBounds })?
            .downcast::<CFDictionary>()
            .ok()?;
        let mut bounds = CGRect::ZERO;
        // 输入是 Core Graphics 自己的 bounds 字典，结果写入本地存储。
        let valid = unsafe { CGRectMakeWithDictionaryRepresentation(Some(&dict), &mut bounds) };
        return (valid && bounds.size.width > 32.0 && bounds.size.height > 32.0).then_some(bounds);
    }
    None
}

fn onscreen_windows() -> Option<CFRetained<CFArray<WindowInfo>>> {
    let windows = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        kCGNullWindowID,
    )?;
    // Core Graphics 返回 CFString 键、CF 值的窗口字典数组。
    Some(unsafe { CFRetained::cast_unchecked(windows) })
}

fn window_number_value(info: &WindowInfo, key: &CFString) -> Option<i64> {
    info.get(key)?.downcast::<CFNumber>().ok()?.as_i64()
}

fn pump_appkit(tick: Duration) {
    let start = Instant::now();
    autoreleasepool(|_| {
        NSRunLoop::currentRunLoop()
            .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(tick.as_secs_f64()));
    });
    if let Some(remaining) = tick.checked_sub(start.elapsed()) {
        thread::sleep(remaining);
    }
}
