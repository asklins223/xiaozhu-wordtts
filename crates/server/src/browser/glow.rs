use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

use super::lifecycle::BrowserProcess;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
mod windows;

pub(crate) fn run(browser_pid: u32) -> Result<()> {
    #[cfg(target_os = "macos")]
    return macos::run(browser_pid);
    #[cfg(target_os = "windows")]
    return windows::run(browser_pid);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = browser_pid;
        anyhow::bail!("此系统未启用浏览器外框提示");
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn report_visibility(visible: bool) -> Result<()> {
    let mut output = std::io::stdout().lock();
    writeln!(output, "{}", if visible { "visible" } else { "hidden" })?;
    output.flush()?;
    Ok(())
}

pub(super) struct WindowGlow {
    browser_pid: Option<u32>,
    helper: Option<Helper>,
}

impl WindowGlow {
    pub(super) fn new(browser_pid: Option<u32>) -> Self {
        Self {
            browser_pid: browser_pid
                .filter(|_| cfg!(any(target_os = "macos", target_os = "windows"))),
            helper: None,
        }
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        if visible
            && self.helper.is_none()
            && let Some(pid) = self.browser_pid
        {
            self.helper = Helper::start(pid).ok();
        }
        if let Some(helper) = self.helper.as_mut()
            && helper
                .send(if visible { b"show\n" } else { b"hide\n" })
                .is_err()
        {
            self.helper = None;
        }
    }

    pub(super) fn is_visible(&self) -> bool {
        self.helper
            .as_ref()
            .is_some_and(|helper| helper.visible.load(Ordering::Acquire))
    }

    /// show 命令刚发出、可见性尚未回传时，helper 已经在接管整窗提示。
    pub(super) fn available(&self) -> bool {
        self.helper.is_some()
    }
}

struct Helper {
    process: BrowserProcess,
    input: ChildStdin,
    visible: Arc<AtomicBool>,
}

impl Helper {
    fn start(browser_pid: u32) -> Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .arg("--overlay-glow")
            .arg(browser_pid.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let process = BrowserProcess::spawn(command)?;
        let input = process.take_stdin().context("窗口反馈通道未建立")?;
        let output = process.take_stdout().context("窗口反馈未返回状态通道")?;
        let visible = Arc::new(AtomicBool::new(false));
        let current = visible.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output)
                .lines()
                .map_while(std::result::Result::ok)
            {
                match line.trim() {
                    "visible" => current.store(true, Ordering::Release),
                    "hidden" => current.store(false, Ordering::Release),
                    _ => {}
                }
            }
            current.store(false, Ordering::Release);
        });
        Ok(Self {
            process,
            input,
            visible,
        })
    }

    fn send(&mut self, command: &[u8]) -> std::io::Result<()> {
        self.input.write_all(command)?;
        self.input.flush()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.send(b"quit\n");
        let _ = self.process.wait_for_exit(Duration::from_millis(160));
    }
}
