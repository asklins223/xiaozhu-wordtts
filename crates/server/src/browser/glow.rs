#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::io::BufRead;
use std::io::Write;
use std::process::{ChildStdin, Command, Stdio};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use anyhow::{Context, Result};

use super::lifecycle::BrowserProcess;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod badge;
#[cfg(target_os = "macos")]
mod curtain;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
mod raster;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod style;
#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandLine {
    Show { animated: bool },
    Hide,
    Quit,
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl CommandLine {
    fn parse(line: &str) -> Option<Self> {
        match line.trim() {
            "show" => Some(Self::Show { animated: true }),
            "show-static" => Some(Self::Show { animated: false }),
            "hide" => Some(Self::Hide),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn read_commands() -> Receiver<CommandLine> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Some(command) = CommandLine::parse(&line) else {
                continue;
            };
            if sender.send(command).is_err() || command == CommandLine::Quit {
                return;
            }
        }
    });
    receiver
}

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

    pub(super) fn set_visible(&mut self, visible: bool, animated: bool) {
        if self
            .helper
            .as_ref()
            .is_some_and(|helper| !helper.process.running())
        {
            self.helper = None;
        }
        if visible
            && self.helper.is_none()
            && let Some(pid) = self.browser_pid
        {
            self.helper = Helper::start(pid).ok();
        }
        if let Some(helper) = self.helper.as_mut()
            && helper
                .send(match (visible, animated) {
                    (true, true) => b"show\n",
                    (true, false) => b"show-static\n",
                    (false, _) => b"hide\n",
                })
                .is_err()
        {
            self.helper = None;
        }
    }
}

struct Helper {
    process: BrowserProcess,
    input: ChildStdin,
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
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let process = BrowserProcess::spawn(command)?;
        let input = process.take_stdin().context("窗口反馈通道未建立")?;
        Ok(Self { process, input })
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
