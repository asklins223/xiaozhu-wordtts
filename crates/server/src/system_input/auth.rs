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
pub(super) const PAGINATION_WARNING: &str = "Array.from(document.querySelectorAll('.tipContent')).find(el => el.getClientRects().length && el.innerText.includes('页码最小值为 1'))";

pub(super) fn dismiss_pagination_warning(page: &mut Page<'_>) -> Result<bool> {
    let confirm = format!(
        "Array.from(({PAGINATION_WARNING})?.querySelectorAll('button,.baseBtn,[role=button],div,span') || []).find(el => el.getClientRects().length && el.innerText.trim() === '确定') || null"
    );
    if page.eval(&format!("!!({confirm})"))?.as_bool() != Some(true) {
        return Ok(false);
    }
    page.click_expression(&confirm)?;
    Ok(true)
}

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
    let home = text_control("GOGOGO")?;
    let sidebar = sidebar_destination(url)?;
    let probe = format!(
        "[location.href, document.body?.innerText || '', !!({ready}), document.readyState]"
    );
    let mut redirected = None;
    let mut ready_since = None;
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
        if !login && body.contains("页码最小值为 1") && dismiss_pagination_warning(page)? {
            ready_since = None;
            ensure!(started.elapsed() < timeout, "{timeout_message}");
            thread::sleep(Duration::from_millis(250));
            continue;
        }
        if snapshot[2].as_bool() == Some(true) && !login {
            let since = ready_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(150) {
                page.set_control_feedback(true);
                return Ok(());
            }
        } else {
            ready_since = None;
        }
        page.set_control_feedback(false);
        if login && !login_notice {
            eprintln!("请在打开的浏览器中完成乐学平台登录，程序会继续等待。");
            login_notice = true;
        }
        let route_missing = body.contains("没有找到对应页面");
        if !login
            && (current != url || route_missing)
            && snapshot[3].as_str() == Some("complete")
            && redirected.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(2))
        {
            if route_missing {
                // The platform can finish restoring the routes while the recovery button is being located.
                let _ = page.click_expression(&home);
                page.check_control()?;
            } else if let Some(sidebar) = &sidebar
                && page.eval(&format!("!!({sidebar})"))?.as_bool() == Some(true)
            {
                let _ = page.click_expression(sidebar);
                page.check_control()?;
            } else {
                page.navigate(url)?;
            }
            redirected = Some(Instant::now());
        }
        ensure!(started.elapsed() < timeout, "{timeout_message}");
        thread::sleep(Duration::from_millis(250));
    }
}

fn sidebar_destination(url: &str) -> Result<Option<String>> {
    let label = match url.split_once('#').map(|(_, route)| route) {
        Some("/resource/exam") => "试卷管理",
        Some("/resource/text") => "课文管理",
        Some("/text-role") => "课文角色管理",
        _ => return Ok(None),
    };
    let label = serde_json::to_string(label)?;
    Ok(Some(format!(
        r#"(() => {{
            const visible = el => el.getClientRects().length && getComputedStyle(el).visibility === 'visible';
            const items = Array.from(document.querySelectorAll('.sidebar-menu .menu-item'));
            return items.find(el => visible(el) && el.innerText.trim() === {label})
                || Array.from(document.querySelectorAll('.sidebar-menu .menu-group')).find(el =>
                    visible(el) && el.querySelector('.menu-title')?.innerText.trim() === '资源管理')
                || null;
        }})()"#
    )))
}
