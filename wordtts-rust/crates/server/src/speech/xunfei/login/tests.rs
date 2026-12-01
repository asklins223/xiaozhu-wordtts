use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use crate::browser::Browser;

/// 两个浏览器用例共用一个全局挑战位，串行执行避免互相顶掉。
static BROWSER_TEST: Mutex<()> = Mutex::new(());

#[test]
fn challenges_are_scoped_to_the_waiting_job() -> Result<()> {
    let hub = LoginHub {
        state: Mutex::new(None),
        shutting_down: AtomicBool::new(false),
    };
    let job = Uuid::new_v4();
    assert!(hub.status(job).is_none());
    let attempt = hub.start(job);
    let challenge = hub.status(job).context("应发布浏览器登录提示")?;
    assert_eq!(challenge.id, attempt.id);
    assert!(hub.status(Uuid::new_v4()).is_none());

    let running = || Ok(true);
    attempt.check(&running)?;
    hub.cancel(job);
    assert!(hub.status(job).is_none());
    assert!(attempt.check(&running).is_err());
    Ok(())
}

#[test]
fn a_finished_attempt_clears_its_prompt() -> Result<()> {
    let hub = LoginHub {
        state: Mutex::new(None),
        shutting_down: AtomicBool::new(false),
    };
    let job = Uuid::new_v4();
    let first = hub.start(job);
    let first_id = first.id;
    drop(first);
    assert!(hub.status(job).is_none());

    let second = hub.start(job);
    assert_ne!(second.id, first_id);
    assert_eq!(hub.status(job).unwrap().id, second.id);
    hub.stop_waiting();
    assert!(hub.status(job).is_none());
    let running = || Ok(true);
    assert!(second.check(&running).is_err());
    Ok(())
}

struct FixtureServer {
    base: String,
    keep_serving: Arc<AtomicBool>,
    thread: thread::JoinHandle<Result<()>>,
}

impl FixtureServer {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let keep_serving = Arc::new(AtomicBool::new(true));
        let serving = keep_serving.clone();
        let thread = thread::spawn(move || -> Result<()> {
            let body = include_str!("login_fixture.html");
            while serving.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(client) => client,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                if reader.read_line(&mut request).unwrap_or(0) == 0 {
                    continue;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) <= 2 {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = reader.get_mut().write_all(response.as_bytes());
            }
            Ok(())
        });
        Ok(Self {
            base: format!("http://{address}/"),
            keep_serving,
            thread,
        })
    }

    fn stop(self) -> Result<()> {
        self.keep_serving.store(false, Ordering::Relaxed);
        self.thread.join().expect("模拟讯飞页面线程异常")
    }
}

fn wait_for_challenge(job: Uuid) -> Result<SpeechLoginChallenge> {
    let start = Instant::now();
    loop {
        if let Some(value) = status(job) {
            return Ok(value);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(12),
            "未出现浏览器登录提示"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn run_login(profile: PathBuf, url: String, job: Uuid) -> thread::JoinHandle<Result<()>> {
    thread::spawn(move || {
        let result = (|| -> Result<()> {
            let mut browser = Browser::open_headless(&profile, &url)?;
            let active = || Ok(true);
            let target = RenderTarget {
                url: &url,
                job,
                active: &active,
            };
            ensure_editor(&mut browser.page(), &target)?;
            browser.close()?;
            Ok(())
        })();
        if let Err(error) = &result {
            eprintln!("讯飞登录测试线程失败：{error:#}");
        }
        result
    })
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn headless_login_waits_for_browser_session_and_stops_with_job() -> Result<()> {
    let _serial = BROWSER_TEST.lock().unwrap();
    let fixture = FixtureServer::start()?;
    let directory = tempfile::tempdir()?;
    let profile = directory.path().join("browser");
    let job = Uuid::new_v4();

    // 1) 提示出现后，用户在浏览器里完成登录，等待自动结束并清除提示。
    let first = run_login(
        profile.clone(),
        format!("{}?auto-login=1200", fixture.base),
        job,
    );
    let prompt = wait_for_challenge(job)?;
    assert_eq!(status(job).unwrap().id, prompt.id);
    first.join().expect("登录测试线程异常")?;
    assert!(status(job).is_none(), "登录成功后应清除提示");

    // 2) 同一份浏览器档案复用登录态，不再提示。
    {
        let mut browser = Browser::open_headless(&profile, &fixture.base)?;
        let active = || Ok(true);
        let target = RenderTarget {
            url: &fixture.base,
            job,
            active: &active,
        };
        ensure_editor(&mut browser.page(), &target)?;
        assert!(status(job).is_none(), "已登录时不应提示");
        browser.page().eval(
            "localStorage.removeItem('fixture-signed-in'); document.cookie = 'uid=; Path=/; Max-Age=0';",
        )?;
        browser.close()?;
    }

    // 3) 等待登录时停止任务：等待立即结束并清除提示。
    let later = run_login(profile, fixture.base.clone(), job);
    let cancelled = wait_for_challenge(job).map(|prompt| {
        cancel_job(job);
        prompt
    });
    if cancelled.is_err() {
        cancel_job(job);
    }
    let later = later.join().expect("登录测试线程异常");
    assert!(status(job).is_none());
    cancelled?;
    assert!(later.is_err(), "取消后不应认为登录成功");
    fixture.stop()
}

#[test]
#[cfg(unix)]
#[ignore = "requires an installed Chromium browser"]
fn closing_the_browser_stops_the_login_wait() -> Result<()> {
    use std::process::Command;

    let _serial = BROWSER_TEST.lock().unwrap();
    let fixture = FixtureServer::start()?;
    let directory = tempfile::tempdir()?;
    let profile = directory.path().join("browser");
    let url = fixture.base.clone();
    let job = Uuid::new_v4();
    let mut browser = Browser::open_headless(&profile, &url)?;
    let pid = browser.process_pid().context("缺少浏览器进程号")?;
    let killer = thread::spawn(move || -> Result<()> {
        wait_for_challenge(job)?;
        Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()?;
        Ok(())
    });
    let active = || Ok(true);
    let target = RenderTarget {
        url: &url,
        job,
        active: &active,
    };
    let started = Instant::now();
    let error = ensure_editor(&mut browser.page(), &target).expect_err("关闭浏览器后应停止等待");
    assert!(
        error.to_string().contains("浏览器已关闭"),
        "实际错误：{error:#}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "关闭浏览器后应快速失败"
    );
    assert!(status(job).is_none());
    killer.join().expect("关闭浏览器线程异常")?;
    fixture.stop()
}
