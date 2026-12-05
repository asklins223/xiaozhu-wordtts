#![cfg(target_os = "macos")]
//! macOS 原生窗口光效验收（默认 ignored，真实 GUI）。
//!
//! 前置：`--overlay-glow` 已接线；浏览器是正常带标签栏窗口；本地 `file://`
//! 页面，运行不联网。运行：
//!
//! ```text
//! cargo test -p wordtts-server --test native_window_glow --no-run
//! cargo test -p wordtts-server --test native_window_glow -- --ignored --nocapture
//! ```
//!
//! 可用 `WORDTTS_GLOW_BROWSER=/Applications/Chromium.app` 指定浏览器，
//! 用 `WORDTTS_GLOW_SERVER` 指定已打包的后端可执行文件。
//!
//! 通过条件：默认不显示且 stdout 无状态；`show` 报 `visible` 且出现唯一层 0
//! 面板（边界=浏览器窗口外扩 16pt，±1pt；在层 0 窗口里紧贴浏览器正上方）；
//! `hide` 报 `hidden`、面板消失、浏览器仍在；再次 `show` 恢复；`quit` / 关闭
//! stdin（EOF）后子进程 5s 内 0 退出、面板消失；每一步前后前台应用 ASN 与
//! 全局鼠标坐标不变。
//!
//! 安静运行：启动阶段浏览器可能短暂激活（基线在窗口就绪后取），此后不要移动
//! 鼠标或切换前台应用；工具移动真实鼠标会让用例失败（报错带前后坐标）。
//! Chromium 由测试直接 spawn 到私有临时 profile，`Child` 句柄即进程身份（未
//! 回收前 PID 不会被复用），回收只 kill 这个句柄；不解析进程表、不全局 kill，
//! 临时目录自动删除。

use std::ffi::c_void;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use objc2::{msg_send, runtime::Bool};
use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGNullWindowID, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};

const POLL: Duration = Duration::from_millis(100);
const GLOW_MARGIN: f64 = 16.0;
const BROWSER_BOOT_TIMEOUT: Duration = Duration::from_secs(30);
const GLOW_TIMEOUT: Duration = Duration::from_secs(12);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

// 鼠标读取不在已启用的 objc2-core-graphics feature 里，保留最小 FFI。
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *const c_void) -> CGPoint;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

// ---- 系统窗口元数据（层 0 = 普通窗口层） ----

type WindowInfo = CFDictionary<CFString, CFType>;

#[derive(Clone, Debug)]
struct Target {
    number: i64,
    owner_pid: i64,
    bounds: CGRect,
}

fn i64_value(info: &WindowInfo, key: &CFString) -> Option<i64> {
    info.get(key)?.downcast::<CFNumber>().ok()?.as_i64()
}

fn layer0_windows() -> Result<Vec<Target>> {
    let windows = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        kCGNullWindowID,
    )
    .context("无法读取系统窗口列表")?;
    let windows: CFRetained<CFArray<WindowInfo>> = unsafe { CFRetained::cast_unchecked(windows) };
    let mut result = Vec::new();
    for info in &*windows {
        let (Some(number), Some(owner_pid), Some(0)) = (
            i64_value(&info, unsafe { kCGWindowNumber }),
            i64_value(&info, unsafe { kCGWindowOwnerPID }),
            i64_value(&info, unsafe { kCGWindowLayer }),
        ) else {
            continue;
        };
        let Some(dict) = info
            .get(unsafe { kCGWindowBounds })
            .and_then(|value| value.downcast::<CFDictionary>().ok())
        else {
            continue;
        };
        let mut bounds = CGRect::ZERO;
        if unsafe { CGRectMakeWithDictionaryRepresentation(Some(&dict), &mut bounds) } {
            result.push(Target {
                number,
                owner_pid,
                bounds,
            });
        }
    }
    Ok(result)
}

fn windows_of(pid: i64) -> Result<Vec<Target>> {
    Ok(layer0_windows()?
        .into_iter()
        .filter(|window| window.owner_pid == pid)
        .collect())
}

fn panel_of(pid: i64) -> Result<Option<Target>> {
    Ok(windows_of(pid)?.into_iter().next())
}

/// 面板边界必须等于浏览器窗口外扩 16pt（±1pt）。
fn follows(panel: CGRect, browser: CGRect) -> bool {
    let expected = CGRect::new(
        CGPoint::new(
            browser.origin.x - GLOW_MARGIN,
            browser.origin.y - GLOW_MARGIN,
        ),
        CGSize::new(
            browser.size.width + 2.0 * GLOW_MARGIN,
            browser.size.height + 2.0 * GLOW_MARGIN,
        ),
    );
    (panel.origin.x - expected.origin.x).abs() <= 1.0
        && (panel.origin.y - expected.origin.y).abs() <= 1.0
        && (panel.size.width - expected.size.width).abs() <= 1.0
        && (panel.size.height - expected.size.height).abs() <= 1.0
}

// ---- 焦点、鼠标与进程身份 ----

fn mouse_location() -> Result<CGPoint> {
    let event = unsafe { CGEventCreate(std::ptr::null()) };
    ensure!(!event.is_null(), "无法读取全局鼠标位置");
    let location = unsafe { CGEventGetLocation(event) };
    unsafe { CFRelease(event.cast()) };
    Ok(location)
}

fn frontmost_application() -> Result<String> {
    let output = Command::new("lsappinfo")
        .arg("front")
        .output()
        .context("无法执行 lsappinfo")?;
    ensure!(output.status.success(), "lsappinfo front 失败");
    let asn = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    ensure!(!asn.is_empty(), "无法读取前台应用");
    Ok(asn)
}

// 直接启动测试浏览器，以子进程句柄绑定临时实例的身份。

struct Chromium {
    child: Child,
}

impl Chromium {
    fn launch(profile: &Path, page: &Path) -> Result<Self> {
        let executable = browser_executable()?;
        fs::create_dir_all(profile)?;
        let url = format!("file://{}", page.display().to_string().replace(' ', "%20"));
        let child = Command::new(executable)
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--test-type")
            .arg("--disable-background-networking")
            .arg("--disable-backgrounding-occluded-windows")
            .arg("--use-mock-keychain")
            .arg("--window-size=900,720")
            .arg("--window-position=36,0")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动隔离 Chromium")?;
        Ok(Self { child })
    }

    fn pid(&self) -> i64 {
        i64::from(self.child.id())
    }
}

impl Drop for Chromium {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn browser_executable() -> Result<PathBuf> {
    let path = if let Some(path) = std::env::var_os("WORDTTS_GLOW_BROWSER") {
        PathBuf::from(path)
    } else {
        let mut candidates = vec![
            PathBuf::from("/Applications/Chromium.app"),
            PathBuf::from("/Applications/Google Chrome.app"),
            PathBuf::from("/Applications/Microsoft Edge.app"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            candidates.push(home.join("Applications/Chromium.app"));
            candidates.push(home.join("Applications/Google Chrome.app"));
        }
        candidates
            .into_iter()
            .find(|path| path.is_dir())
            .context("未找到 Chromium/Chrome/Edge；可设 WORDTTS_GLOW_BROWSER 指向 .app")?
    };
    if path.is_dir() {
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .context("浏览器 .app 名称无效")?;
        let executable = path.join("Contents/MacOS").join(name);
        ensure!(
            executable.is_file(),
            "{} 缺少可执行文件",
            executable.display()
        );
        Ok(executable)
    } else {
        ensure!(path.is_file(), "WORDTTS_GLOW_BROWSER 指向的路径不存在");
        Ok(path)
    }
}

// ---- 光效子进程：stdin 协议 + stdout 状态 ----

struct Overlay {
    child: Child,
    stdin: Option<ChildStdin>,
    markers: Receiver<&'static str>,
}

impl Overlay {
    fn spawn(browser_pid: i64, data_dir: &Path) -> Result<Self> {
        let executable = std::env::var_os("WORDTTS_GLOW_SERVER")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_wordtts-server").into());
        let mut child = Command::new(executable)
            .arg("--overlay-glow")
            .arg(browser_pid.to_string())
            .env("WORDTTS_DATA_DIR", data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("无法启动 --overlay-glow 子进程")?;
        let stdin = child.stdin.take().context("光效子进程缺少 stdin")?;
        let stdout = child.stdout.take().context("光效子进程缺少 stdout")?;
        let (sender, markers) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let marker = match line.trim() {
                    "visible" => "visible",
                    "hidden" => "hidden",
                    other => {
                        eprintln!("光效子进程输出了未知状态行：{other:?}");
                        continue;
                    }
                };
                if sender.send(marker).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            stdin: Some(stdin),
            markers,
        })
    }

    fn pid(&self) -> i64 {
        i64::from(self.child.id())
    }

    fn send(&mut self, line: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("光效子进程 stdin 已关闭")?;
        writeln!(stdin, "{line}")?;
        stdin.flush()?;
        Ok(())
    }

    fn expect(&mut self, expected: &str, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.markers.try_recv() {
                Ok(marker) if marker == expected => return Ok(()),
                Ok(marker) => bail!("stdout 顺序异常：期望 {expected}，收到 {marker}"),
                Err(TryRecvError::Empty) if Instant::now() < deadline => thread::sleep(POLL),
                Err(TryRecvError::Empty) => bail!("等待 stdout {expected} 超时"),
                Err(TryRecvError::Disconnected) => bail!(
                    "光效子进程提前退出：未收到 {expected}；\
                     确认 --overlay-glow 已接线并在 tokio 之前的主线程运行"
                ),
            }
        }
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn wait_exit(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let child = &mut self.child;
        wait_until("光效子进程退出", timeout, || Ok(child.try_wait()?))
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// ---- 等待与共享断言 ----

fn wait_until<T>(
    what: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "{what} 超时（{timeout:?}）");
        thread::sleep(POLL);
    }
}

/// 浏览器就绪：隔离实例恰好一个可见主窗口（正常带标签栏窗口）。
fn wait_browser(pid: i64) -> Result<Target> {
    wait_until("浏览器可见主窗口", BROWSER_BOOT_TIMEOUT, || {
        let windows = windows_of(pid)?;
        match windows.len() {
            0 => Ok(None),
            1 => Ok(windows.into_iter().next()),
            count => bail!("浏览器有 {count} 个可见主窗口，光效按设计降级；测试需要单窗口"),
        }
    })
}

fn show_and_wait(overlay: &mut Overlay, browser: &Target) -> Result<Target> {
    overlay.send("show")?;
    let overlay_pid = overlay.pid();
    let panel = wait_until("光效面板出现", GLOW_TIMEOUT, || {
        let Some(panel) = panel_of(overlay_pid)? else {
            return Ok(None);
        };
        Ok(follows(panel.bounds, browser.bounds).then_some(panel))
    })
    .context("如果超时：确认 --overlay-glow 接线与 Cargo macOS 依赖")?;
    overlay.expect("visible", Duration::from_secs(3))?;
    Ok(panel)
}

fn wait_hidden(overlay_pid: i64) -> Result<()> {
    wait_until("光效隐藏", Duration::from_secs(5), || {
        Ok(panel_of(overlay_pid)?.is_none().then_some(()))
    })
}

fn wait_glow_above(panel: &Target, browser: &Target) -> Result<()> {
    wait_until("光效贴靠层序", Duration::from_secs(3), || {
        let windows = layer0_windows()?;
        let panel_index = windows
            .iter()
            .position(|window| window.number == panel.number);
        let browser_index = windows
            .iter()
            .position(|window| window.number == browser.number);
        Ok(matches!((panel_index, browser_index), (Some(p), Some(b)) if p + 1 == b).then_some(()))
    })
}

fn assert_no_side_effects(front: &str, mouse: CGPoint, stage: &str) -> Result<()> {
    let current_front = frontmost_application()?;
    ensure!(
        current_front == front,
        "{stage}前台应用从 {front} 变成了 {current_front}"
    );
    let current_mouse = mouse_location()?;
    ensure!(
        (current_mouse.x - mouse.x).abs() <= 0.5 && (current_mouse.y - mouse.y).abs() <= 0.5,
        "{stage}全局鼠标从 ({:.1}, {:.1}) 移到 ({:.1}, {:.1})；\
         请安静运行，测试期间不要移动鼠标",
        mouse.x,
        mouse.y,
        current_mouse.x,
        current_mouse.y
    );
    Ok(())
}

fn capture_curtain(browser: &Target, panel: &Target, directory: &Path) -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let capture = |window: &Target, filename: &str| -> Result<image::RgbaImage> {
        let path = temporary.path().join(filename);
        let status = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-o", "-l", &window.number.to_string()])
            .arg(&path)
            .status()?;
        ensure!(
            status.success(),
            "无法截取 Chromium 测试窗口 {}",
            window.number
        );
        Ok(image::open(path)?.into_rgba8())
    };

    let browser_image = capture(browser, "browser.png")?;
    let curtain = capture(panel, "curtain.png")?;
    ensure!(
        curtain.width() > browser_image.width() && curtain.height() > browser_image.height(),
        "光幕应包住整个浏览器窗口"
    );
    let inset_x = (curtain.width() - browser_image.width()) / 2;
    let inset_y = (curtain.height() - browser_image.height()) / 2;
    let across_toolbar = (inset_y as f64 * 64.0 / GLOW_MARGIN).round() as u32;
    let across_side = (inset_x as f64 * 64.0 / GLOW_MARGIN).round() as u32;
    let (center_x, center_y) = (curtain.width() / 2, curtain.height() / 2);
    let edges = [
        (center_x, inset_y + across_toolbar),
        (center_x, curtain.height() - inset_y - across_toolbar),
        (inset_x + across_side, center_y),
        (curtain.width() - inset_x - across_side, center_y),
    ];
    for (x, y) in edges {
        ensure!(
            curtain.get_pixel(x, y).0[3] >= 16,
            "光幕没有覆盖到边缘内侧 ({x}, {y})"
        );
    }
    ensure!(
        curtain.get_pixel(center_x, center_y).0[3] <= 4,
        "窗口中央应保持透明"
    );
    let scale = f64::from(inset_y) / GLOW_MARGIN;
    let badge_y = curtain.height() - inset_y - (36.0 * scale).round() as u32;
    let badge_x = center_x - (55.0 * scale).round() as u32;
    let badge_background = curtain.get_pixel(badge_x, badge_y);
    ensure!(
        badge_background.0[3] >= 225 && badge_background.0[0] < 100,
        "浏览器底部中央应显示深色控制状态条"
    );

    let reduced: Bool = unsafe {
        msg_send![
            &*NSWorkspace::sharedWorkspace(),
            accessibilityDisplayShouldReduceMotion
        ]
    };
    let peak = if !reduced.as_bool() {
        thread::sleep(Duration::from_millis(1450));
        let peak = capture(panel, "peak.png")?;
        thread::sleep(Duration::from_millis(2450));
        let faded = capture(panel, "faded.png")?;
        let brightness = |frame: &image::RgbaImage| edges.map(|(x, y)| frame.get_pixel(x, y).0[3]);
        let start = brightness(&curtain);
        let high = brightness(&peak);
        let finish = brightness(&faded);
        ensure!(
            (0..4).all(|edge| high[edge] >= start[edge] + 12 && high[edge] >= finish[edge] + 12),
            "四边应该一起亮起再暗下：{start:?} → {high:?} → {finish:?}"
        );
        let badge_alpha = |frame: &image::RgbaImage| frame.get_pixel(badge_x, badge_y).0[3];
        ensure!(
            badge_alpha(&peak).abs_diff(badge_alpha(&curtain)) <= 5,
            "状态条不随光幕呼吸"
        );
        eprintln!("四边同步呼吸：{start:?} → {high:?} → {finish:?}");
        Some(peak)
    } else {
        None
    };

    let mut preview = image::RgbaImage::new(curtain.width(), curtain.height());
    image::imageops::overlay(
        &mut preview,
        &browser_image,
        i64::from(inset_x),
        i64::from(inset_y),
    );
    fs::create_dir_all(directory)?;
    for (frame, name) in std::iter::once((curtain, "browser-window-curtain.png"))
        .chain(peak.map(|peak| (peak, "browser-window-curtain-bright.png")))
    {
        let mut composed = preview.clone();
        image::imageops::overlay(&mut composed, &frame, 0, 0);
        composed.save(directory.join(name))?;
    }
    Ok(())
}

// ---- 测试本体 ----

#[test]
#[ignore = "需要真实 GUI：先接线 --overlay-glow；运行会短暂打开隔离 Chromium 窗口"]
fn native_window_glow_lifecycle() -> Result<()> {
    let root = tempfile::tempdir().context("无法创建临时目录")?;
    let profile = root.path().join("chromium-profile");
    let page = root.path().join("glow-test.html");
    fs::write(
        &page,
        "<!doctype html><meta charset=\"utf-8\"><title>glow</title>\
         <body style=\"margin:0;background:#f2f5fb;color:#17243a;font:16px -apple-system\">\
         <main style=\"margin:72px auto;max-width:540px;padding:36px;background:white;border-radius:20px;border:1px solid #dce4f0\">\
         <h1 style=\"font-size:26px;margin:0 0 28px\">试卷录入</h1>\
         <label>试卷名称<br><input style=\"display:block;width:100%;box-sizing:border-box;padding:12px;margin:8px 0 20px;border:1px solid #bccadc;border-radius:8px\" value=\"英语听说练习\"></label>\
         <button style=\"border:0;border-radius:8px;padding:10px 18px;background:#096aff;color:white\">录入试题内容</button></main></body>",
    )?;

    let chromium = Chromium::launch(&profile, &page)?;
    let browser_pid = chromium.pid();
    let browser = wait_browser(browser_pid)?;

    // 浏览器就绪后再取基线，排除启动阶段的激活/指针变化。
    thread::sleep(Duration::from_millis(600));
    let front_before = frontmost_application()?;
    let mouse_before = mouse_location()?;

    let data_dir = root.path().join("overlay-data");
    let mut overlay = Overlay::spawn(browser_pid, &data_dir)?;
    let overlay_pid = overlay.pid();
    thread::sleep(Duration::from_millis(300));
    ensure!(
        panel_of(overlay_pid)?.is_none(),
        "光效子进程在 show 之前就出现了窗口"
    );
    match overlay.markers.try_recv() {
        Err(TryRecvError::Empty) => {}
        Ok(marker) => bail!("默认隐藏却收到状态 {marker}"),
        Err(TryRecvError::Disconnected) => bail!("光效子进程 stdout 提前关闭"),
    }

    // show：stdout visible 与元数据同时成立。
    let panel = show_and_wait(&mut overlay, &browser)?;
    wait_glow_above(&panel, &browser)?;
    thread::sleep(Duration::from_millis(300));
    assert_no_side_effects(&front_before, mouse_before, "show 后")?;
    if let Some(directory) = std::env::var_os("WORDTTS_GLOW_CAPTURE_DIR") {
        capture_curtain(&browser, &panel, Path::new(&directory))?;
    }

    // hide：stdout hidden + 面板消失 + 浏览器仍在。
    overlay.send("hide")?;
    wait_hidden(overlay_pid)?;
    overlay.expect("hidden", Duration::from_secs(3))?;
    ensure!(
        windows_of(browser_pid)?
            .iter()
            .any(|window| window.number == browser.number),
        "hide 之后浏览器窗口不在了"
    );
    assert_no_side_effects(&front_before, mouse_before, "hide 后")?;

    // 再次 show 恢复。
    show_and_wait(&mut overlay, &browser)?;
    assert_no_side_effects(&front_before, mouse_before, "再次 show 后")?;

    // quit：子进程 0 退出、窗口消失。
    overlay.send("quit")?;
    let status = overlay.wait_exit(EXIT_TIMEOUT)?;
    ensure!(status.success(), "quit 后光效子进程退出码异常：{status}");
    wait_hidden(overlay_pid)?;
    assert_no_side_effects(&front_before, mouse_before, "quit 后")?;

    // EOF 与 quit 等效。
    let mut eof_overlay = Overlay::spawn(browser_pid, &data_dir)?;
    let eof_pid = eof_overlay.pid();
    show_and_wait(&mut eof_overlay, &browser)?;
    eof_overlay.close_stdin();
    let status = eof_overlay.wait_exit(EXIT_TIMEOUT)?;
    ensure!(status.success(), "EOF 后光效子进程退出码异常：{status}");
    wait_hidden(eof_pid)?;
    assert_no_side_effects(&front_before, mouse_before, "EOF 后")?;

    eprintln!("native_window_glow_lifecycle 全部检查通过：{browser_pid}");
    Ok(())
}
