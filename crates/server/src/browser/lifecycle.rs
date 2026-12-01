//! 本服务启动的浏览器和光效进程登记与回收。
//!
//! 正常关闭仍由 `BrowserProcess` 的析构负责；强制退出时进程析构不会运行，
//! 因此把进程句柄集中登记，供退出路径在有限时间内只结束本服务自己启动的
//! 浏览器。外部已有浏览器（通过 DevTools 端口附着的实例）从不登记。

use std::collections::BTreeMap;
use std::process::{Child, ChildStdin, ChildStdout, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use objc2::{rc::Retained, rc::autoreleasepool};
#[cfg(target_os = "macos")]
use objc2_app_kit::NSRunningApplication;

const WAIT_INTERVAL: Duration = Duration::from_millis(40);

type ProcessRegistry = BTreeMap<u64, Arc<Mutex<Process>>>;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESSES: OnceLock<Mutex<ProcessRegistry>> = OnceLock::new();

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

fn registry() -> MutexGuard<'static, ProcessRegistry> {
    PROCESSES
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn forget(id: u64) {
    registry().remove(&id);
}

pub(crate) struct BrowserProcess {
    id: u64,
    pid: u32,
    process: Arc<Mutex<Process>>,
}

enum Process {
    Child(Child),
    #[cfg(target_os = "macos")]
    Application(Retained<NSRunningApplication>),
}

impl Process {
    fn exited(&mut self) -> std::io::Result<bool> {
        match self {
            Self::Child(child) => Ok(child.try_wait()?.is_some()),
            #[cfg(target_os = "macos")]
            Self::Application(app) => Ok(application_exited(app)),
        }
    }

    fn terminate(&mut self) {
        match self {
            Self::Child(child) => {
                let _ = child.kill();
            }
            #[cfg(target_os = "macos")]
            Self::Application(app) => {
                autoreleasepool(|_| {
                    if !application_exited(app) {
                        app.forceTerminate();
                    }
                });
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn application_exited(app: &NSRunningApplication) -> bool {
    let pid = app.processIdentifier();
    if pid <= 0 || app.isTerminated() {
        return true;
    }
    // AppKit's termination notification may be waiting for the main run loop.
    // A zero signal only checks whether this process still exists.
    let result = unsafe { libc::kill(pid, 0) };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

impl BrowserProcess {
    pub(crate) fn spawn(mut command: Command) -> std::io::Result<Self> {
        let child = command.spawn()?;
        Ok(Self::register(child.id(), Process::Child(child)))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn from_application(app: Retained<NSRunningApplication>) -> Option<Self> {
        let pid = u32::try_from(app.processIdentifier()).ok()?;
        (pid > 0).then(|| Self::register(pid, Process::Application(app)))
    }

    fn register(pid: u32, process: Process) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let process = Arc::new(Mutex::new(process));
        registry().insert(id, process.clone());
        Self { id, pid, process }
    }

    fn lock(&self) -> MutexGuard<'_, Process> {
        self.process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    /// 用户手动关掉浏览器窗口等同于停止任务，页面操作前据此快速判断。
    pub(super) fn running(&self) -> bool {
        self.lock().exited().map(|exited| !exited).unwrap_or(true)
    }

    pub(super) fn take_stdin(&self) -> Option<ChildStdin> {
        match &mut *self.lock() {
            Process::Child(child) => child.stdin.take(),
            #[cfg(target_os = "macos")]
            Process::Application(_) => None,
        }
    }

    pub(super) fn take_stdout(&self) -> Option<ChildStdout> {
        match &mut *self.lock() {
            Process::Child(child) => child.stdout.take(),
            #[cfg(target_os = "macos")]
            Process::Application(_) => None,
        }
    }

    pub(crate) fn wait_for_exit(&mut self, timeout: Duration) -> std::io::Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let exited = self.lock().exited()?;
            if exited {
                forget(self.id);
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(WAIT_INTERVAL);
        }
    }

    fn stop(&mut self) {
        {
            let mut process = self.lock();
            process.terminate();
            match &mut *process {
                Process::Child(child) => {
                    let _ = child.wait();
                }
                #[cfg(target_os = "macos")]
                Process::Application(_) => {}
            }
        }
        forget(self.id);
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 只结束本进程启动且仍登记的浏览器，整体不超过 `timeout`。
pub(crate) fn reclaim(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let snapshot: Vec<_> = registry()
            .iter()
            .map(|(id, process)| (*id, process.clone()))
            .collect();
        if snapshot.is_empty() {
            return;
        }
        for (id, process) in snapshot {
            reclaim_one(id, &process, deadline);
        }
        if Instant::now() >= deadline {
            return;
        }
    }
}

fn reclaim_one(id: u64, process: &Arc<Mutex<Process>>, deadline: Instant) {
    let mut guard = match process.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            // 句柄正被正常关闭路径持有；交给它在有界回收之后再结束。
            return;
        }
    };
    if guard.exited().unwrap_or(false) {
        drop(guard);
        forget(id);
        return;
    }
    guard.terminate();
    drop(guard);
    loop {
        let exited = {
            let Ok(mut guard) = process.try_lock() else {
                if Instant::now() >= deadline {
                    return;
                }
                thread::sleep(WAIT_INTERVAL);
                continue;
            };
            guard.exited().unwrap_or(false)
        };
        if exited {
            forget(id);
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(WAIT_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked() -> usize {
        registry().len()
    }

    fn sleeper() -> Command {
        let mut command = Command::new("sleep");
        command.arg("30");
        command
    }

    #[test]
    fn failed_launch_does_not_register_a_process() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let command = Command::new("wordtts-missing-browser-fixture");
        let error = BrowserProcess::spawn(command)
            .err()
            .expect("缺失的可执行文件应启动失败");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(tracked(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn reports_running_until_the_process_exits() -> anyhow::Result<()> {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let mut process = BrowserProcess::spawn(sleeper())?;
        assert!(process.running());
        process.stop();
        assert!(!process.running());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_browser_process_reaps_it_and_clears_the_registry() -> anyhow::Result<()> {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let mut process = BrowserProcess::spawn(sleeper())?;
        assert!(!process.wait_for_exit(Duration::ZERO)?);
        assert_eq!(tracked(), 1);
        drop(process);
        assert_eq!(tracked(), 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reclaim_stops_only_processes_started_by_this_service() -> anyhow::Result<()> {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let mut unowned = Command::new("sleep").arg("30").spawn()?;
        let mut owned = BrowserProcess::spawn(sleeper())?;
        let started = Instant::now();
        reclaim(Duration::from_secs(3));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(tracked(), 0);
        assert!(
            unowned.try_wait()?.is_none(),
            "不应结束不是本服务启动的进程"
        );
        assert!(
            owned.wait_for_exit(Duration::ZERO)?,
            "本服务启动的进程应被回收"
        );
        let _ = unowned.kill();
        let _ = unowned.wait();
        Ok(())
    }
}
