use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use uuid::Uuid;
use wordtts_protocol::SpeechLoginChallenge;

use crate::browser::Page;

use super::RenderTarget;

const INPUT_TIMEOUT: Duration = Duration::from_secs(600);
const PAGE_TIMEOUT: Duration = Duration::from_secs(20);
const UNREADABLE_GRACE: Duration = Duration::from_secs(5);
const CHECK_INTERVAL: Duration = Duration::from_millis(140);

const PHONE: &str = "document.querySelector('#phone')";
const CODE: &str = "document.querySelector('#validCode')";
const SMS: &str = "document.querySelector('.h5_sms_code_btn')";
const OPEN: &str = "exact(['登录', '立即登录', '登录/注册', '登录注册', '扫码登录', '手机号登录'], 'button, a, [role=button], div')";
const PAGE_HELPERS: &str = r#"
    const visible = el => !!el && el.getClientRects().length > 0 && getComputedStyle(el).visibility === 'visible';
    const exact = (labels, selectors) => Array.from(document.querySelectorAll(selectors))
        .find(el => visible(el) && (el.tagName !== 'DIV' || !el.querySelector('button,a,[role=button]'))
            && labels.includes(el.innerText?.replace(/\s+/g, '')));
"#;

static LOGIN: LoginHub = LoginHub {
    state: Mutex::new(None),
    shutting_down: AtomicBool::new(false),
};

struct LoginHub {
    state: Mutex<Option<Pending>>,
    shutting_down: AtomicBool,
}

struct Pending {
    job: Uuid,
    id: Uuid,
}

impl LoginHub {
    fn lock(&self) -> MutexGuard<'_, Option<Pending>> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn start(&self, job: Uuid) -> Attempt<'_> {
        let id = Uuid::new_v4();
        *self.lock() = Some(Pending { job, id });
        Attempt { hub: self, id }
    }

    fn status(&self, job: Uuid) -> Option<SpeechLoginChallenge> {
        self.lock()
            .as_ref()
            .filter(|pending| pending.job == job)
            .map(|pending| SpeechLoginChallenge { id: pending.id })
    }

    fn cancel(&self, job: Uuid) {
        let mut state = self.lock();
        if state.as_ref().is_some_and(|pending| pending.job == job) {
            *state = None;
        }
    }

    fn stop_waiting(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
        *self.lock() = None;
    }
}

struct Attempt<'a> {
    hub: &'a LoginHub,
    id: Uuid,
}

impl Attempt<'_> {
    fn check(&self, active: &dyn Fn() -> Result<bool>) -> Result<()> {
        ensure!(
            !self.hub.shutting_down.load(Ordering::Relaxed),
            "已停止生成"
        );
        ensure!(
            self.hub
                .lock()
                .as_ref()
                .is_some_and(|pending| pending.id == self.id),
            "已取消讯飞登录"
        );
        ensure!(active()?, "已停止生成");
        Ok(())
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let mut state = self.hub.lock();
        if state.as_ref().is_some_and(|pending| pending.id == self.id) {
            *state = None;
        }
    }
}

pub(crate) fn status(job: Uuid) -> Option<SpeechLoginChallenge> {
    LOGIN.status(job)
}

pub(crate) fn cancel_job(job: Uuid) {
    LOGIN.cancel(job);
}

pub(crate) fn stop_waiting() {
    LOGIN.stop_waiting();
}

#[derive(Deserialize)]
struct ProviderPage {
    login_button: bool,
    phone_form: bool,
    editor: bool,
}

impl ProviderPage {
    fn authenticated(&self) -> bool {
        self.editor && !self.login_button && !self.phone_form
    }
}

fn observe(page: &mut Page<'_>, origin: &str) -> Result<Option<ProviderPage>> {
    let expression = format!(
        r#"(() => {{
            if (location.origin !== {origin}) return null;
            {PAGE_HELPERS}
            const phone = {PHONE};
            const sms = {SMS};
            return {{
                login_button: visible({OPEN}),
                phone_form: visible(phone) && visible({CODE}) && visible(sms),
                editor: document.readyState !== 'loading' && visible(document.querySelector('.ssml-editor[contenteditable="true"]')),
            }};
        }})()"#
    );
    page.clear_events();
    let value = page.eval(&expression)?;
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .context("无法读取讯飞配音登录页")
        .map(Some)
}

fn control(origin: &str, selector: &str) -> String {
    format!(
        "(() => {{
            if (location.origin !== {origin}) return null;
            {PAGE_HELPERS}
            const el = {selector};
            return visible(el) && !el.disabled ? el : null;
        }})()"
    )
}

fn active(target: &RenderTarget<'_>) -> Result<bool> {
    Ok(!LOGIN.shutting_down.load(Ordering::Relaxed) && (target.active)()?)
}

pub(super) fn ensure_editor(page: &mut Page<'_>, target: &RenderTarget<'_>) -> Result<()> {
    let uri: ureq::http::Uri = target.url.parse().context("讯飞地址无效")?;
    let scheme = uri.scheme_str().context("讯飞地址缺少协议")?;
    let authority = uri.authority().context("讯飞地址缺少主机")?;
    let origin = serde_json::to_string(&format!("{scheme}://{authority}"))?;
    // 先等页面渲染出明确状态，避免已登录时闪一下登录提示；加载中的读取失败同样在时限内重试。
    let opened = Instant::now();
    let login_button;
    loop {
        ensure!(active(target)?, "已停止生成");
        // 用户关掉浏览器窗口就当作停止任务，不跟着页面加载超时傻等。
        ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
        match observe(page, &origin) {
            Ok(Some(view)) if view.authenticated() => return Ok(()),
            Ok(Some(view)) if view.login_button || view.phone_form => {
                login_button = view.login_button;
                break;
            }
            Err(error) if crate::browser::is_disconnect_error(&error) => return Err(error),
            _ => {}
        }
        ensure!(
            opened.elapsed() < PAGE_TIMEOUT,
            "讯飞配音页面加载失败，请在浏览器中重试"
        );
        thread::sleep(CHECK_INTERVAL);
    }
    if login_button {
        // 打开站点自己的登录表单；验证码、极验滑块都在浏览器里完成。
        let _ = page.click_expression(&control(&origin, OPEN));
    }
    let attempt = LOGIN.start(target.job);
    let deadline = Instant::now() + INPUT_TIMEOUT;
    let mut unreadable_since = None;
    while Instant::now() < deadline {
        attempt.check(target.active)?;
        ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
        // 登录可能跳转站外页面或让页面短暂不可读；宽限内继续等，直到回到配音页。
        match observe(page, &origin) {
            Ok(Some(view)) if view.authenticated() => return Ok(()),
            Ok(_) => unreadable_since = None,
            Err(error) if crate::browser::is_disconnect_error(&error) => return Err(error),
            Err(error) => {
                let since = *unreadable_since.get_or_insert_with(Instant::now);
                ensure!(
                    since.elapsed() < UNREADABLE_GRACE,
                    "讯飞页面不可用：{error}"
                );
            }
        }
        thread::sleep(CHECK_INTERVAL);
    }
    bail!("等候讯飞登录超时，请重新生成")
}

#[cfg(test)]
mod tests;
