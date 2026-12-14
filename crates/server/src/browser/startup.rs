//! 仅在建立页面会话前处理浏览器启动与进程交接。
use std::{fs, path::Path, process::Command, time::Duration};

use anyhow::{Context, Result};

use super::{BrowserProcess, Cdp, browser_executable, launch_browser};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const HANDOFF_WAIT: Duration = Duration::from_millis(1200);

pub(super) fn connect(
    profile: &Path,
    url: &str,
    headless: bool,
) -> Result<(Cdp, Option<BrowserProcess>)> {
    fs::create_dir_all(profile)?;
    connect_or_launch(profile, HANDOFF_WAIT, || {
        let executable = browser_executable()?;
        let mut command = Command::new(&executable);
        if headless {
            command.arg("--headless=new");
        }
        command
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-backgrounding-occluded-windows")
            // 与旧版浏览器启动参数保持一致，避免自动化特征被平台识别。
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--lang=zh-CN")
            .arg("--mute-audio")
            .arg("--disable-extensions")
            .arg("--disable-background-mode")
            .arg("--disable-sync")
            .arg("--disable-component-update")
            .arg("--disable-background-timer-throttling")
            .arg("--disable-renderer-backgrounding")
            .arg("--disable-features=CalculateNativeWinOcclusion")
            .arg("--window-size=1280,900")
            .arg(url);
        // The isolated profile must persist cookies without a system keychain prompt.
        #[cfg(target_os = "macos")]
        command.arg("--use-mock-keychain");
        launch_browser(command, profile, headless)
    })
}

fn connect_or_launch(
    profile: &Path,
    handoff_wait: Duration,
    mut launch: impl FnMut() -> Result<BrowserProcess>,
) -> Result<(Cdp, Option<BrowserProcess>)> {
    let port_file = profile.join("DevToolsActivePort");
    let mut retried = false;
    loop {
        if port_file.is_file() {
            if let Ok(cdp) = Cdp::connect(profile, None, handoff_wait) {
                return Ok((cdp, None));
            }
            // 只移除失效的端口文件。单实例锁由浏览器自己判定和释放。
            match fs::remove_file(&port_file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        let process = launch()?;
        match Cdp::connect(profile, Some(&process), START_TIMEOUT) {
            Ok(cdp) => return Ok((cdp, process.running().then_some(process))),
            Err(error) if !process.running() => {
                // 启动进程可能把窗口交给了同一目录的另一个实例，端口稍后才写入。
                // 附着成功后不持有已退出的进程，也不负责关闭接管窗口的实例。
                drop(process);
                if let Ok(cdp) = Cdp::connect(profile, None, handoff_wait) {
                    return Ok((cdp, None));
                }
                if retried {
                    return Err(error)
                        .context("重试后仍无法连接外部浏览器，请关闭小猪打开的浏览器窗口后重试");
                }
                retried = true;
            }
            Err(error) => return Err(error).context("连接外部浏览器调试端口失败"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, process::Stdio, thread};

    fn exited_launcher() -> Result<BrowserProcess> {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("--help").stdout(Stdio::null());
        let mut process = BrowserProcess::spawn(command)?;
        assert!(process.wait_for_exit(Duration::from_secs(5))?);
        Ok(process)
    }

    fn publish_endpoint(profile: &Path) -> Result<thread::JoinHandle<()>> {
        let server = TcpListener::bind("127.0.0.1:0")?;
        let port = server.local_addr()?.port();
        let path = profile.join("DevToolsActivePort");
        Ok(thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            fs::write(path, format!("{port}\n/devtools/browser/fixture\n")).unwrap();
            let (stream, _) = server.accept().unwrap();
            tungstenite::accept(stream).unwrap();
        }))
    }

    #[test]
    fn late_port_after_launcher_exit_attaches_without_owning_or_relaunching() -> Result<()> {
        let _guard = super::super::lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir()?;
        let mut server = None;
        let (_, process) = connect_or_launch(dir.path(), Duration::from_secs(2), || {
            assert!(server.is_none());
            let process = exited_launcher()?;
            server = Some(publish_endpoint(dir.path())?);
            Ok(process)
        })?;
        assert!(process.is_none());
        server.unwrap().join().unwrap();
        Ok(())
    }

    #[test]
    fn missing_endpoint_after_exit_retries_and_connects() -> Result<()> {
        let _guard = super::super::lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir()?;
        let mut attempts = 0;
        let mut server = None;
        let (_, process) = connect_or_launch(dir.path(), Duration::from_millis(500), || {
            attempts += 1;
            let process = exited_launcher()?;
            if attempts == 2 {
                server = Some(publish_endpoint(dir.path())?);
            }
            Ok(process)
        })?;
        assert_eq!(attempts, 2);
        assert!(process.is_none());
        server.unwrap().join().unwrap();
        Ok(())
    }

    #[test]
    fn retries_early_exit_once_and_keeps_profile_data() -> Result<()> {
        let _guard = super::super::lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("DevToolsActivePort"), "stale")?;
        fs::write(dir.path().join("SingletonLock"), "existing")?;
        let mut attempts = 0;
        let result = connect_or_launch(dir.path(), Duration::ZERO, || {
            attempts += 1;
            assert!(!dir.path().join("DevToolsActivePort").exists());
            exited_launcher()
        });
        assert_eq!(attempts, 2);
        let error = result.err().expect("两次启动均失败时应返回错误");
        assert!(format!("{error:#}").contains("调试端口就绪前退出"));
        assert_eq!(
            fs::read_to_string(dir.path().join("SingletonLock"))?,
            "existing"
        );
        Ok(())
    }

    #[test]
    fn launch_configuration_errors_are_not_retried() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut attempts = 0;
        let result = connect_or_launch(dir.path(), Duration::ZERO, || {
            attempts += 1;
            anyhow::bail!("浏览器路径不存在")
        });
        assert!(result.is_err());
        assert_eq!(attempts, 1);
        Ok(())
    }
}
