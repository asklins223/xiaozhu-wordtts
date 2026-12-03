use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

use crate::browser::{Page, text_control};

const LOGIN_MARKERS: [&str; 5] = [
    "登录状态已失效",
    "欢迎登录",
    "扫码登录",
    "账号登录",
    "密码登录",
];

pub(super) fn requires_login(route: &str, body: &str) -> bool {
    route
        .rsplit_once('#')
        .is_some_and(|(_, route)| route.starts_with("/login"))
        || LOGIN_MARKERS.iter().any(|marker| body.contains(marker))
}

pub(super) const ENTRY_TIMEOUT: &str = "等待乐学平台登录或页面就绪超时；未提交新的录入内容";

pub(super) fn wait_for_page(
    page: &mut Page<'_>,
    url: &str,
    ready: &str,
    timeout_message: &str,
) -> Result<()> {
    let timeout = if cfg!(test) {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(300)
    };
    let started = Instant::now();
    let mut login_notice = false;
    let ready = text_control(ready)?;
    let probe = format!(
        "[location.href, document.body?.innerText || '', !!({ready}), document.readyState]"
    );
    let mut redirected = None;
    loop {
        let snapshot = match page.eval(&probe) {
            Ok(snapshot) => snapshot,
            Err(error)
                if format!("{error:#}").contains("Cannot find context")
                    || format!("{error:#}").contains("Execution context was destroyed") =>
            {
                ensure!(started.elapsed() < timeout, "{timeout_message}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(error) => return Err(error),
        };
        let current = snapshot[0].as_str().unwrap_or_default();
        let body = snapshot[1].as_str().unwrap_or_default();
        let login = requires_login(current, body);
        if snapshot[2].as_bool() == Some(true) && !login {
            page.set_control_feedback(true);
            return Ok(());
        }
        page.set_control_feedback(false);
        if login && !login_notice {
            eprintln!("请在打开的浏览器中完成乐学平台登录，程序会继续等待。");
            login_notice = true;
        }
        if !login
            && current != url
            && snapshot[3].as_str() == Some("complete")
            && redirected.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2))
        {
            page.navigate(url)?;
            redirected = Some(Instant::now());
        }
        ensure!(started.elapsed() < timeout, "{timeout_message}");
        thread::sleep(Duration::from_millis(250));
    }
}
