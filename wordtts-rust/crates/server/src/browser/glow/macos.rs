//! 将透明提示面板放在受控浏览器的普通窗口层。父进程通过管道控制显示和退出。
//! 只有同一浏览器进程的主窗口唯一可定位时才绘制。

use std::io::{BufRead, stdin};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use objc2::{MainThreadMarker, rc::Retained, rc::autoreleasepool};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSPanel, NSScreen,
    NSWindowAnimationBehavior, NSWindowOrderingMode, NSWindowStyleMask,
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

const TICK: Duration = Duration::from_millis(40);
const GLOW_MARGIN: f64 = 16.0;
const CORNER_RADIUS: f64 = 12.0;
// 与视觉规范一致：主色 #096AFF、夜间焦点环 #9CC6FF，柔光取两者之间。
const BORDER_RGBA: (f64, f64, f64, f64) = (0.035, 0.416, 1.0, 0.90);
const GLOW_RGBA: (f64, f64, f64, f64) = (0.302, 0.565, 1.0, 1.0);
const LINE_RGBA: (f64, f64, f64, f64) = (0.612, 0.776, 1.0, 0.95);

type WindowInfo = CFDictionary<CFString, CFType>;

/// 父进程经 stdin 下发的控制命令。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Command {
    Show,
    Hide,
    Quit,
}

/// 只认小写协议行；空行与未知行忽略，保持向前兼容。
fn parse_command(line: &str) -> Option<Command> {
    match line.trim() {
        "show" => Some(Command::Show),
        "hide" => Some(Command::Hide),
        "quit" => Some(Command::Quit),
        _ => None,
    }
}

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
    let mut desired = false;
    let mut reported = false;
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Show) => desired = true,
                Ok(Command::Hide) => {
                    desired = false;
                    glow.hide();
                }
                Ok(Command::Quit) => return Ok(()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        autoreleasepool(|_| glow.sync(desired));
        if glow.visible != reported {
            reported = glow.visible;
            super::report_visibility(reported)?;
        }
        pump_appkit();
    }
}

/// 读取线程只解析协议并转发；EOF 时丢弃 sender，让主循环自然退出。
fn read_commands() -> Receiver<Command> {
    let (sender, receiver) = channel();
    thread::spawn(move || {
        for line in stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Some(command) = parse_command(&line) else {
                continue;
            };
            let quit = command == Command::Quit;
            if sender.send(command).is_err() || quit {
                return;
            }
        }
    });
    receiver
}

struct WindowGlow {
    main_thread: MainThreadMarker,
    pid: i64,
    panel: Retained<NSPanel>,
    halo: Retained<CALayer>,
    line: Retained<CALayer>,
    visible: bool,
    shown_bounds: Option<CGRect>,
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

        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            main_thread.alloc(),
            CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0)),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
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

        let halo = CALayer::layer();
        halo.setCornerRadius(CORNER_RADIUS);
        halo.setBorderWidth(2.8);
        halo.setBorderColor(Some(&color(BORDER_RGBA).CGColor()));
        halo.setShadowColor(Some(&color(GLOW_RGBA).CGColor()));
        halo.setShadowOpacity(0.95);
        halo.setShadowOffset(CGSize::ZERO);
        halo.setShadowRadius(7.5);
        layer.addSublayer(&halo);

        let line = CALayer::layer();
        line.setCornerRadius(CORNER_RADIUS - 0.6);
        line.setBorderWidth(1.25);
        line.setBorderColor(Some(&color(LINE_RGBA).CGColor()));
        layer.addSublayer(&line);

        Ok(Self {
            main_thread,
            pid,
            panel,
            halo,
            line,
            visible: false,
            shown_bounds: None,
        })
    }

    fn sync(&mut self, desired: bool) {
        if !desired {
            self.hide();
            return;
        }
        let Some(placement) = self.lookup() else {
            self.hide();
            return;
        };
        if self.shown_bounds != Some(placement.bounds) {
            self.align(placement.bounds);
            self.shown_bounds = Some(placement.bounds);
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
        self.halo.setFrame(CGRect::new(
            CGPoint::new(GLOW_MARGIN, GLOW_MARGIN),
            bounds.size,
        ));
        let line_inset = GLOW_MARGIN + 0.7;
        self.line.setFrame(CGRect::new(
            CGPoint::new(line_inset, line_inset),
            CGSize::new(bounds.size.width - 1.4, bounds.size.height - 1.4),
        ));
        CATransaction::commit();
    }
}

impl Drop for WindowGlow {
    fn drop(&mut self) {
        self.panel.orderOut(None);
        CATransaction::flush();
    }
}

fn color((red, green, blue, alpha): (f64, f64, f64, f64)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, alpha)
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

fn pump_appkit() {
    let start = Instant::now();
    autoreleasepool(|_| {
        NSRunLoop::currentRunLoop()
            .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(TICK.as_secs_f64()));
    });
    if let Some(remaining) = TICK.checked_sub(start.elapsed()) {
        thread::sleep(remaining);
    }
}
