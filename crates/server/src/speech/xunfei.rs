use std::borrow::Cow;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::browser::{Browser, Page};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) mod login;
use super::composite::page::SubmitMark;

const HOME: &str = "https://peiyin.xunfei.cn/make";
const MAX_WORK_BYTES: u64 = 128 * 1024 * 1024;

static SESSION: OnceLock<Mutex<Option<Session>>> = OnceLock::new();

#[derive(Debug)]
struct LoginExpired;

impl std::fmt::Display for LoginExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("讯飞配音登录信息已失效，请在浏览器中重新登录")
    }
}

impl std::error::Error for LoginExpired {}

struct Session {
    browser: Browser,
    url: String,
    request_context: RequestContext,
    used_editor: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageMode {
    Compose,
    Readback,
    #[cfg(test)]
    HeadlessCompose,
}

/// Defaults observed on the provider page itself. The session token stays in memory.
#[derive(Default)]
pub(crate) struct RequestContext {
    base: Value,
    authorization: Option<String>,
}

impl RequestContext {
    fn observe(&mut self, request: &Value) {
        if let Some(base) = request["postData"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|body| body.get("base").cloned())
            .filter(Value::is_object)
        {
            self.base = base;
        }
        if let Some(value) = request["headers"]
            .as_object()
            .and_then(|headers| {
                headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            })
            .and_then(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
        {
            self.authorization = Some(value.to_owned());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.browser.close();
    }
}

pub fn close() {
    if let Some(mutex) = SESSION.get()
        && let Ok(mut session) = mutex.lock()
    {
        session.take();
    }
}

struct RenderTarget<'a> {
    url: &'a str,
    job: Uuid,
    active: &'a dyn Fn() -> Result<bool>,
}

pub(crate) fn with_page<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    run: impl FnOnce(&mut Page<'_>, &mut RequestContext) -> Result<T>,
) -> Result<T> {
    with_page_url(root, job, active, HOME, PageMode::Readback, run)
}

pub(crate) fn with_fresh_editor<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    run: impl FnOnce(&mut Page<'_>, &mut RequestContext) -> Result<T>,
) -> Result<T> {
    with_page_url(root, job, active, HOME, PageMode::Compose, run)
}

#[cfg(test)]
pub(crate) fn with_page_at<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    url: &str,
    run: impl FnOnce(&mut Page<'_>, &mut RequestContext) -> Result<T>,
) -> Result<T> {
    with_page_url(root, job, active, url, PageMode::HeadlessCompose, run)
}

fn with_page_url<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    url: &str,
    mode: PageMode,
    run: impl FnOnce(&mut Page<'_>, &mut RequestContext) -> Result<T>,
) -> Result<T> {
    let mut guard = match SESSION.get_or_init(|| Mutex::new(None)).lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            // 上一个持锁任务 panic 后，丢弃可能损坏的会话并重新建立，
            // 不让一次 panic 永久废掉后续所有生成。
            let mut guard = poisoned.into_inner();
            guard.take();
            guard
        }
    };
    if guard
        .as_mut()
        .is_some_and(|session| session.url != url || session.browser.page().browser_closed())
    {
        guard.take();
    }
    if guard.is_none() {
        #[cfg(test)]
        let headless = mode == PageMode::HeadlessCompose;
        #[cfg(not(test))]
        let headless = false;
        let browser = if headless {
            Browser::open_headless(&root.join("xunfei-headless"), url)?
        } else {
            // Xunfei can require an interactive CAPTCHA before sending an SMS code.
            Browser::open(&root.join("xunfei-headless"), url)?
        };
        *guard = Some(Session {
            browser,
            url: url.to_owned(),
            request_context: RequestContext::default(),
            used_editor: false,
        });
    }
    let session = guard.as_mut().context("讯飞会话未启动")?;
    let mut page = session.browser.page();
    let target = RenderTarget { url, job, active };
    let entering_editor = (|| {
        if mode != PageMode::Readback && std::mem::replace(&mut session.used_editor, true) {
            // The site's order dialog keeps state after closing. Start the next composition in a new document.
            page.navigate_discarding_editor(target.url, target.active)?;
        }
        login::ensure_editor(&mut page, &target)
    })();
    if let Err(error) = entering_editor {
        guard.take();
        return Err(error);
    }
    page.set_control_feedback(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&mut page, &mut session.request_context)
    }));
    page.set_control_feedback(false);
    let result = result.unwrap_or_else(|payload| std::panic::resume_unwind(payload));
    if page.browser_closed()
        || result
            .as_ref()
            .is_err_and(|error| error.is::<LoginExpired>())
    {
        guard.take();
    }
    result
}

pub(crate) fn download_work_audio(
    page: &mut Page<'_>,
    request_context: &RequestContext,
    works_id: &str,
    output: &Path,
    active: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    let origin = page
        .eval("location.origin")?
        .as_str()
        .context("讯飞页面缺少来源地址")?
        .to_owned();
    let works_url = format!("{origin}/video-api/synth/qry_works_synth_list");
    let sign_url = format!("{origin}/video-api/synth/get_work_sign_url");
    let url = wait_for_audio_url(
        page,
        request_context,
        works_id,
        ready_timeout(),
        &works_url,
        &sign_url,
        active,
    )?;
    let referer = format!("{origin}/");
    let Err(mut failed) = download(&url, output, &referer, active) else {
        return Ok(());
    };
    ensure!(active()?, "已停止生成");
    let fresh = signed_url(page, request_context, &sign_url, works_id)?;
    let retry_url = fresh.as_deref().unwrap_or(&url);
    if retry_url != url {
        let Err(error) = download(retry_url, output, &referer, active) else {
            return Ok(());
        };
        failed = error;
    }
    download_in_browser(page, retry_url, output, active)
        .with_context(|| format!("直连下载失败：{failed}"))
}

pub(crate) fn account_scope(page: &mut Page<'_>, context: &RequestContext) -> Result<String> {
    let credentials = page.eval(&format!("({GET_CREDENTIALS})()"))?;
    let user = credentials
        .get("userId")
        .and_then(work_id)
        .or_else(|| work_id(&context.base["userId"]))
        .filter(|user| !user.is_empty())
        .context("无法确认讯飞账号，请重新登录再继续")?;
    Ok(<sha2::Sha256 as sha2::Digest>::digest(user.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(crate) fn lookup_work_by_name(
    page: &mut Page<'_>,
    request_context: &RequestContext,
    name: &str,
) -> Result<Option<String>> {
    let origin = page.eval("location.origin")?;
    let origin = origin.as_str().context("讯飞页面缺少来源地址")?;
    let url = format!("{origin}/video-api/synth/qry_works_synth_list");
    let data = api_post(
        page,
        request_context,
        &url,
        &json!({
            "needCount": 1, "pageIndex": 1, "pageSize": 50, "worksName": name,
        }),
    )?;
    let rows = data["data"]["userWorksList"]
        .as_array()
        .context("无法读取作品清单，请稍后核对")?;
    if rows.is_empty()
        && ["total", "totalCount"].iter().all(|key| {
            let count = &data["data"][*key];
            count.is_null() || work_id(count).is_some_and(|value| value == "0")
        })
    {
        return Ok(None);
    }
    unique_named_work(&data, name)
        .map(Some)
        .context("作品清单不完整或存在同名记录，请在讯飞核对后再查询")
}

fn unique_named_work(response: &Value, name: &str) -> Option<String> {
    let data = &response["data"];
    let list = data["userWorksList"].as_array()?;
    let total = ["total", "totalCount"]
        .iter()
        .find_map(|key| work_id(&data[*key])?.parse::<usize>().ok());
    if list.len() >= 50 || total.is_some_and(|total| total > list.len()) {
        return None;
    }
    let mut matches = list
        .iter()
        .filter(|item| item["worksName"].as_str() == Some(name));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    work_id(&first["worksId"])
        .or_else(|| work_id(&first["id"]))
        .map(Cow::into_owned)
}

struct SubmittedWork {
    id: String,
    temporary: bool,
}

pub(crate) fn submit_and_track(
    page: &mut Page<'_>,
    request_context: &mut RequestContext,
    works_name: &str,
    active: &dyn Fn() -> Result<bool>,
    mark: &mut dyn FnMut(SubmitMark<'_>) -> Result<()>,
) -> Result<String> {
    let started = Instant::now();
    let mut name_filled = false;
    let mut confirmations = 0;
    let mut followup_after_notice = false;
    let mut settings_open = false;
    let mut warning_clicked = false;
    let mut ai_switch_clicked = false;
    let mut temporary_id_observed = false;
    let origin = page
        .eval("location.origin")?
        .as_str()
        .context("讯飞页面缺少来源地址")?
        .to_owned()
        + "/";
    loop {
        let responses = page.observed_json_with_request(
            &["POST"],
            |url| {
                url.starts_with(&origin)
                    && (url.contains("makeMultipleSpeakerWork") || url.contains("order_gen"))
            },
            true,
        )?;
        for (url, body, request) in &responses {
            request_context.observe(request);
            if let Some(work) = works_id_from_response(url, body) {
                if !work.temporary {
                    mark(SubmitMark::Confirmed(&work.id))?;
                    let _ = page.eval(&format!("({CLOSE_MODALS})()"));
                    return Ok(work.id);
                }
                temporary_id_observed = true;
            }
        }
        ensure!(active()?, "已停止生成");
        let state = page
            .eval(&format!("({PROBE_STATE})()"))?
            .as_object()
            .cloned()
            .unwrap_or_default();
        let text = state
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if text.contains("额度不足") {
            anyhow::bail!("讯飞配音额度不足");
        }
        if text.contains("登录失效") || text.contains("请先登录") {
            return Err(LoginExpired.into());
        }
        if text.contains("频繁") || text.contains("限流") {
            anyhow::bail!("讯飞配音触发频控，本次不自动重复提交");
        }
        let buttons = state
            .get("buttons")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let click = |label: &str| buttons.iter().any(|button| button.as_str() == Some(label));
        if !warning_clicked
            && text.contains("英文发音人提示")
            && click("继续提交")
            && let Some(button) = modal_button(page, "继续提交")?
        {
            page.click_with_boundary(&button, |_| {
                ensure!(active()?, "已停止生成");
                mark(SubmitMark::MaySubmit)
            })?;
            warning_clicked = true;
            continue;
        }
        if !settings_open
            && confirmations == 0
            && !temporary_id_observed
            && click("确认合成")
            && !page.awaiting_observed_response()
        {
            mark(SubmitMark::SettingsOpen)?;
            settings_open = true;
        }
        if confirmations == 0 && !name_filled {
            let name_json = serde_json::to_string(works_name)?;
            if page
                .eval(&format!("({SET_WORKS_NAME})({name_json})"))?
                .as_bool()
                == Some(true)
            {
                name_filled = true;
            }
        }
        // 合规/水印说明弹窗优先关闭，否则后续点击会被遮罩吞掉。
        let dismissed = page.eval(&format!("({DISMISS_COMPLIANCE})()"))?;
        if dismissed.as_str().is_some_and(|value| value != "none") {
            followup_after_notice |= confirmations == 1 && dismissed.as_str() == Some("watermark");
            thread::sleep(Duration::from_millis(300));
            continue;
        }
        // Some accounts return to settings after a separate AI notice. Only
        // allow the follow-up when the first click has not started an order.
        let can_confirm = confirmations == 0
            || (confirmations == 1
                && followup_after_notice
                && !temporary_id_observed
                && !page.awaiting_observed_response());
        // MP3 必须真实回读为勾选；缺失或禁用都停止提交（旧版同规则）。
        let mp3 = if can_confirm {
            page.eval(&format!("({SET_MP3_FORMAT})()"))?
        } else {
            Value::Null
        };
        let mp3_status = mp3
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("not_found");
        if mp3_status == "mp3_disabled" {
            anyhow::bail!("作品设置的 MP3 选项不可用，已停止提交");
        }
        let mp3_confirmed = matches!(mp3_status, "already_mp3" | "clicked_mp3")
            && mp3.get("checked").and_then(Value::as_bool) == Some(true);
        // AI 标识开关必须回读为关闭；找不到开关同样停止提交（旧版
        // ensure_ai_off 的 not_found 判定），避免生成带水印音频。
        let ai_switch = state
            .get("ai_switch")
            .and_then(Value::as_str)
            .unwrap_or("not_found");
        let ai_off = ai_switch == "off";
        match ai_switch {
            "on" if can_confirm && !ai_switch_clicked => {
                page.eval(&format!("({CLICK_AI_SWITCH})()"))?;
                ai_switch_clicked = true;
                // Changing this switch can mount a separate confirmation dialog.
                thread::sleep(Duration::from_millis(350));
                continue;
            }
            "off" => {}
            _ => {
                if confirmations == 0 && started.elapsed() > Duration::from_secs(12) {
                    anyhow::bail!("讯飞作品设置的 AI 标识无法确认关闭，已停止提交");
                }
            }
        }
        if confirmations == 0 && !mp3_confirmed && started.elapsed() > Duration::from_secs(15) {
            anyhow::bail!("作品设置中没有可用的 MP3 选项，已停止提交");
        }
        if can_confirm
            && mp3_confirmed
            && ai_off
            && click("确认合成")
            && let Some(button) = modal_button(page, "确认合成")?
        {
            page.click_with_boundary(&button, |_| {
                ensure!(active()?, "已停止生成");
                mark(SubmitMark::MaySubmit)
            })?;
            confirmations += 1;
        }
        let timeout = if cfg!(test) {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(120)
        };
        if started.elapsed() >= timeout {
            if confirmations == 0 && !mp3_confirmed {
                anyhow::bail!("作品设置中没有可用的 MP3 选项，已停止提交");
            }
            if confirmations == 0 && !ai_off {
                anyhow::bail!("讯飞作品设置的 AI 标识无法确认关闭，已停止提交");
            }
            anyhow::bail!("讯飞未确认 worksId，请先在作品页核对「{works_name}」，避免重复计费");
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn wait_for_audio_url(
    page: &mut crate::browser::Page<'_>,
    request_context: &RequestContext,
    works_id: &str,
    timeout: Duration,
    works_url: &str,
    sign_url: &str,
    active: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    ensure!(active()?, "已停止生成");
    let started = Instant::now();
    let mut page_index = 1;
    let mut last_direct_probe = None;
    loop {
        ensure!(active()?, "已停止生成");
        // 作品列表先按精确 worksId 找记录；列表有记录但音频地址还没补齐时，
        // 每轮都重试签名 URL（旧版 _wait_for_works_ready 的同款路径）。
        let data = match api_post(
            page,
            request_context,
            works_url,
            &json!({
                "needCount": 1,
                "pageIndex": page_index,
                "pageSize": 50,
                "worksName": "",
            }),
        ) {
            Ok(data) => Some(data),
            Err(error) => {
                if error.is::<LoginExpired>() || page.browser_closed() {
                    return Err(error);
                }
                None
            }
        };
        let matched = data.as_ref().and_then(|data| {
            data.pointer("/data/userWorksList")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|item| {
                        ["id", "worksId"]
                            .iter()
                            .any(|key| work_id(&item[*key]).as_deref() == Some(works_id))
                    })
                })
        });
        if let Some(url) = matched.and_then(|item| {
            item.get("audioUrl")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
        }) {
            return Ok(url.to_owned());
        }
        // The work can be available by ID while the list is still updating.
        if matched.is_some()
            || (page_index == 1
                && last_direct_probe
                    .is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(10)))
        {
            last_direct_probe = Some(Instant::now());
            match signed_url(page, request_context, sign_url, works_id) {
                Ok(Some(url)) => return Ok(url),
                Err(error) if error.is::<LoginExpired>() || page.browser_closed() => {
                    return Err(error);
                }
                _ => {}
            }
        }
        let finished = data
            .as_ref()
            .and_then(|data| data.pointer("/data/userWorksList"))
            .and_then(Value::as_array)
            .is_none_or(|items| items.len() < 50);
        // 页数有界：翻到头回到第一页继续等，不无限放大 pageIndex。
        if finished || page_index >= 40 {
            page_index = 1;
        } else {
            page_index += 1;
        }
        if started.elapsed() >= timeout {
            anyhow::bail!("讯飞作品 {works_id} 在限定时间内仍不可下载");
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn signed_url(
    page: &mut Page<'_>,
    request_context: &RequestContext,
    url: &str,
    works_id: &str,
) -> Result<Option<String>> {
    let data = api_post(
        page,
        request_context,
        url,
        &json!({"worksId": works_id, "worksType": 1}),
    )?;
    Ok(data
        .pointer("/data/url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned))
}

fn api_post(
    page: &mut Page<'_>,
    request_context: &RequestContext,
    url: &str,
    param: &Value,
) -> Result<Value> {
    let credentials = page.eval(&format!("({GET_CREDENTIALS})()"))?;
    let user_id = credentials
        .get("userId")
        .and_then(work_id)
        .or_else(|| work_id(&request_context.base["userId"]));
    let authorization = credentials
        .get("sessid")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .or(request_context.authorization.as_deref());
    let (Some(user_id), Some(authorization)) = (user_id, authorization) else {
        return Err(LoginExpired.into());
    };
    let channel = work_id(&request_context.base["channelId"]).unwrap_or(Cow::Borrowed("40000001"));
    let base = json!({
        "appid": request_context.base["appid"].as_str().filter(|id| !id.is_empty()).unwrap_or("xfpy"),
        "sid": uuid::Uuid::new_v4().simple().to_string(),
        "channelId": channel,
        "userId": user_id,
        "osid": request_context.base.get("osid").filter(|value| !value.is_null()).cloned().unwrap_or(json!(0)),
    });
    let headers = json!({
        "X-Channel-No": channel,
        "authorization": authorization,
        "sign": api_sign(param, &base),
        "x-accept-language": "zh_CN",
    });
    let args = json!([url, param, base, headers]);
    let result = page.eval(&format!("({POST_API_JSON})({args})"))?;
    let status = result
        .get("httpStatus")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let data = result.get("data").cloned().unwrap_or(Value::Null);
    let code = data
        .get("code")
        .filter(|code| !code.is_null())
        .or_else(|| data.get("retCode"));
    if matches!(status, 401 | 403)
        || matches!(code.and_then(work_id).as_deref(), Some("401" | "403"))
    {
        return Err(LoginExpired.into());
    }
    let body = format!("{result}").to_ascii_lowercase();
    if [
        "登录失效",
        "登录过期",
        "请先登录",
        "请登录",
        "需要登录",
        "未登录",
        "会话过期",
        "未授权",
        "session expired",
        "login required",
    ]
    .iter()
    .any(|marker| body.contains(marker))
    {
        return Err(LoginExpired.into());
    }
    ensure!(status / 100 == 2, "讯飞作品服务暂时不可用");
    ensure!(success_code(code), "讯飞未返回可用的作品数据");
    Ok(data)
}

fn api_sign(param: &Value, base: &Value) -> String {
    let base_digest = format!("{:x}", Md5::digest(canonical(base).as_bytes()));
    let payload = json!({"param": param, "base": base});
    format!(
        "{:x}",
        Md5::digest(format!("{}{}", canonical(&payload), base_digest).as_bytes())
    )
}

fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort();
            keys.into_iter()
                .filter_map(|key| {
                    let child = canonical(&map[key]);
                    (!child.is_empty() || map[key].is_array()).then(|| format!("{key}={child}"))
                })
                .collect::<Vec<_>>()
                .join("&")
        }
        Value::Array(items) => items.iter().map(canonical).collect::<Vec<_>>().join(","),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => value.clone(),
        Value::Null => "null".into(),
    }
}

fn success_code(code: Option<&Value>) -> bool {
    match code {
        Some(Value::Number(code)) => matches!(code.as_i64(), Some(0) | Some(200)),
        Some(Value::String(code)) => matches!(code.trim(), "0" | "200" | "000000"),
        _ => false,
    }
}

fn work_id(value: &Value) -> Option<Cow<'_, str>> {
    match value {
        Value::String(id) if !id.trim().is_empty() => Some(Cow::Borrowed(id.trim())),
        Value::Number(id) if id.is_u64() => Some(Cow::Owned(id.to_string())),
        _ => None,
    }
}

fn works_id_from_response(url: &str, value: &Value) -> Option<SubmittedWork> {
    if !success_code(value.get("retCode").or_else(|| value.get("code"))) {
        return None;
    }
    if url.contains("makeMultipleSpeakerWork") {
        let formal = value.get("worksId").and_then(work_id).map(Cow::into_owned);
        if formal.is_some() {
            return formal.map(|id| SubmittedWork {
                id,
                temporary: false,
            });
        }
        return value
            .get("tempWorksId")
            .and_then(work_id)
            .map(|id| SubmittedWork {
                id: id.into_owned(),
                temporary: true,
            });
    }
    if url.contains("order_gen") {
        return value
            .pointer("/data/payOrder/worksId")
            .and_then(work_id)
            .map(|id| SubmittedWork {
                id: id.into_owned(),
                temporary: false,
            });
    }
    None
}

fn modal_button(page: &mut Page<'_>, label: &str) -> Result<Option<String>> {
    let label = serde_json::to_string(label)?;
    let modal = format!(
        r#"(() => {{
            for (const el of document.querySelectorAll('.ant-modal button,.el-dialog button,.el-message-box button,[role="dialog"] button,[role="dialog"] [role="button"]')) {{
                if (el.disabled || el.getAttribute('aria-disabled') === 'true' || el.textContent.replace(/\s+/g, '') !== {label}) continue;
                const r = el.getBoundingClientRect();
                const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
                if (r.width > 0 && r.height > 0 && el.contains(top)) return el;
            }}
            return null;
        }})()"#
    );
    Ok((page.eval(&format!("!!({modal})"))?.as_bool() == Some(true)).then_some(modal))
}

fn download(
    url: &str,
    path: &Path,
    referer: &str,
    active: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    let response = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(300)))
        .http_status_as_error(false)
        .build()
        .new_agent()
        .get(url)
        // 对齐旧版 downloads.py：签名地址同样要 UA/Referer，且 401/403 按登录失效。
        .header("User-Agent", "Mozilla/5.0 WordTTS/1.0")
        .header("Referer", referer)
        .call()
        .map_err(|error| {
            let reason = match error {
                ureq::Error::BadUri(_) | ureq::Error::Http(_) => "地址格式无效",
                ureq::Error::HostNotFound => "域名解析失败",
                ureq::Error::Timeout(_) => "连接超时",
                ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::TlsRequired => {
                    "TLS 连接失败"
                }
                _ => "网络连接失败",
            };
            anyhow::anyhow!("无法连接讯飞音频下载地址（{reason}）")
        })?;
    ensure!(
        response.status().is_success(),
        "讯飞音频下载失败（HTTP {}）",
        response.status().as_u16()
    );
    let mut body = response.into_body();
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().context("缺少音频目录")?)?;
    let mut reader = body.as_reader();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    loop {
        ensure!(active()?, "已停止生成");
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        ensure!(bytes <= MAX_WORK_BYTES, "讯飞音频文件过大");
        staged.write_all(&buffer[..read])?;
    }
    finish_download(staged, path)
}

fn download_in_browser(
    page: &mut Page<'_>,
    url: &str,
    path: &Path,
    active: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    ensure!(active()?, "已停止生成");
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| anyhow::anyhow!("讯飞下载地址无效"))?;
    ensure!(
        matches!(uri.scheme_str(), Some("https" | "http")) && uri.host().is_some(),
        "讯飞下载地址无效"
    );
    // Chromium can use the system proxy even when the backend has no proxy environment.
    let frame = page.call("Page.getFrameTree", json!({}))?;
    let frame = frame
        .pointer("/frameTree/frame/id")
        .and_then(Value::as_str)
        .context("找不到讯飞浏览器页面")?;
    let result = page.call(
        "Network.loadNetworkResource",
        json!({"frameId": frame, "url": url, "options": {"disableCache": true, "includeCredentials": false}}),
    ).map_err(|_| anyhow::anyhow!("浏览器未能下载讯飞音频"))?;
    let resource = &result["resource"];
    let status = resource["httpStatusCode"].as_u64();
    let reason = match resource["netErrorName"].as_str() {
        Some("net::ERR_CERT_DATE_INVALID") => "讯飞下载服务器的证书日期无效",
        Some(error) => error,
        None => "无下载响应",
    };
    let stream = resource["stream"].as_str();
    let outcome = (|| -> Result<()> {
        ensure!(
            resource["success"].as_bool() == Some(true)
                && status.is_none_or(|code| (200..300).contains(&code)),
            "浏览器下载讯飞音频失败（{}）",
            status.map_or_else(|| reason.to_owned(), |status| format!("HTTP {status}"))
        );
        let stream = stream.context("浏览器未返回讯飞音频流")?;
        let mut staged = tempfile::NamedTempFile::new_in(path.parent().context("缺少音频目录")?)?;
        let mut bytes = 0_u64;
        loop {
            ensure!(active()?, "已停止生成");
            let chunk = page.call("IO.read", json!({"handle": stream, "size": 65536}))?;
            let data = chunk["data"].as_str().context("浏览器音频流无效")?;
            let decoded = if chunk["base64Encoded"].as_bool() == Some(true) {
                Cow::Owned(base64::engine::general_purpose::STANDARD.decode(data)?)
            } else {
                Cow::Borrowed(data.as_bytes())
            };
            bytes += decoded.len() as u64;
            ensure!(bytes <= MAX_WORK_BYTES, "讯飞音频文件过大");
            staged.write_all(&decoded)?;
            if chunk["eof"].as_bool() == Some(true) {
                return finish_download(staged, path);
            }
            ensure!(!decoded.is_empty(), "浏览器音频流提前终止");
        }
    })();
    if let Some(stream) = stream {
        let _ = page.call("IO.close", json!({"handle": stream}));
    }
    outcome
}

fn finish_download(mut staged: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    let mut head = [0; 4];
    staged.rewind()?;
    staged.read_exact(&mut head).context("讯飞音频不完整")?;
    ensure!(
        super::catalog::looks_like_mp3(&head),
        "讯飞下载内容不是 MP3"
    );
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

fn ready_timeout() -> Duration {
    let seconds = std::env::var("WORDTTS_XUNFEI_READY_TIMEOUT")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(900)
        .clamp(120, 3600);
    if cfg!(test) {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(seconds)
    }
}

const CLOSE_MODALS: &str = r#"() => {
let closed = 0;
for (const modal of document.querySelectorAll('.ant-modal')) {
if (modal.getBoundingClientRect().width === 0) continue;
const close = modal.querySelector('button.ant-modal-close,.ant-modal-close-x');
if (close) { close.click(); closed += 1; }
}
return closed;
}"#;

// 对齐旧版 xunfei/page_actions.py:1821-1905：AI 标识开关按行内文本定位并回读状态。
const PROBE_STATE: &str = r#"() => {
const normalize = value => String(value || '').replace(/\s+/g, '');
const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"],.el-dialog,.el-message-box')).filter(visible);
const alerts = Array.from(document.querySelectorAll('.ant-message-notice,.ant-notification-notice,[role="alert"],.el-message')).filter(visible);
const text = modals.concat(alerts).map(el => normalize(el.innerText)).join('\n');
const buttons = modals.flatMap(el => Array.from(el.querySelectorAll('button,[role="button"]')).filter(visible).map(button => normalize(button.textContent)));
const mp3Labels = modals.flatMap(el => Array.from(el.querySelectorAll('label')).filter(label => visible(label) && label.textContent.trim().toUpperCase() === 'MP3'));
const hasMp3 = mp3Labels.length > 0;
const mp3 = hasMp3 && mp3Labels.some(label => label.querySelector('input[type="radio"]:checked'));
const switchSelector = '[role="switch"], .ant-switch, button[aria-pressed]';
const findSwitch = modal => {
const aiLabel = Array.from(modal.querySelectorAll('span,div,label')).find(el => el.children.length === 0 && normalize(el.textContent) === 'AI标识');
let parent = aiLabel;
for (let level = 0; parent && parent !== modal && level < 6; level += 1) {
const switches = Array.from(parent.querySelectorAll(switchSelector)).filter(visible);
if (switches.length === 1) return switches[0];
if (switches.length > 1) return null;
parent = parent.parentElement;
}
return null;
};
let aiSwitch = 'not_found';
for (const modal of modals) {
const modalText = normalize(modal.innerText || modal.textContent || '');
if (modalText.includes('不再提示')) continue;
if (!modalText.includes('作品设置') && !modalText.includes('确认合成') && !modalText.includes('作品名称')) continue;
const sw = findSwitch(modal);
if (!sw) continue;
const isOn = sw.getAttribute('aria-checked') === 'true' || sw.getAttribute('aria-pressed') === 'true' || sw.classList.contains('ant-switch-checked');
aiSwitch = isOn ? 'on' : 'off';
break;
}
return {text, buttons, hasMp3, mp3, ai_switch: aiSwitch};
}"#;

// 对齐旧版 xunfei/page_actions.py:1821-1905：只点真实的 aria-checked 开关，并返回点击结果。
const CLICK_AI_SWITCH: &str = r#"() => {
const normalize = value => String(value || '').replace(/\s+/g, '');
const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"],.el-dialog,.el-message-box')).filter(visible);
const switchSelector = '[role="switch"], .ant-switch, button[aria-pressed]';
const findSwitch = modal => {
const aiLabel = Array.from(modal.querySelectorAll('span,div,label')).find(el => el.children.length === 0 && normalize(el.textContent) === 'AI标识');
let parent = aiLabel;
for (let level = 0; parent && parent !== modal && level < 6; level += 1) {
const switches = Array.from(parent.querySelectorAll(switchSelector)).filter(visible);
if (switches.length === 1) return switches[0];
if (switches.length > 1) return null;
parent = parent.parentElement;
}
return null;
};
for (const modal of modals) {
const modalText = normalize(modal.innerText || modal.textContent || '');
if (modalText.includes('不再提示')) continue;
if (!modalText.includes('作品设置') && !modalText.includes('确认合成') && !modalText.includes('作品名称')) continue;
const sw = findSwitch(modal);
if (!sw || !visible(sw)) continue;
const isOn = sw.getAttribute('aria-checked') === 'true' || sw.getAttribute('aria-pressed') === 'true' || sw.classList.contains('ant-switch-checked');
if (!isOn) return 'already_off';
sw.click();
return 'clicked';
}
return 'not_found';
}"#;

// 对齐旧版 page_scripts.CHECK_NO_REMIND / CLICK_AI_CONFIRM / CLEAR_AI_WATERMARK：
// 「不再提示」弹窗先勾选再点确认，水印提示点「已明确并使用」。
const DISMISS_COMPLIANCE: &str = r#"() => {
const normalize = value => String(value || '').replace(/\s+/g, '').trim();
const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"],.el-dialog,.el-message-box')).filter(visible);
const confirmLabels = new Set(['确认', '确定', '知道了', '我知道了', '继续']);
const watermarkLabels = new Set(['已明确并使用', '明确并使用', '我已知悉并使用', '已知悉并使用']);
for (const modal of modals) {
  const text = normalize(modal.textContent || '');
  if (text.includes('不再提示') && /(AI标识|标识说明|关闭标识|水印)/i.test(text)) {
    const inputs = Array.from(modal.querySelectorAll('input[type="checkbox"],.ant-checkbox-input'));
    for (const input of inputs) {
      if (!input.checked) {
        input.click();
        input.dispatchEvent(new Event('input', {bubbles: true}));
        input.dispatchEvent(new Event('change', {bubbles: true}));
        return 'checkbox';
      }
    }
    for (const control of inputs.length ? [] : modal.querySelectorAll('.ant-checkbox-wrapper,label,[role="checkbox"]')) {
      if (!visible(control)) continue;
      if (!normalize(control.textContent || '').includes('不再提示')) continue;
      const checked = control.getAttribute('aria-checked') === 'true' || control.classList.contains('ant-checkbox-checked');
      if (!checked) { control.click(); return 'label'; }
      break;
    }
    for (const button of modal.querySelectorAll('button,[role="button"],.ant-btn')) {
      if (!visible(button)) continue;
      if (confirmLabels.has(normalize(button.textContent || ''))) { button.click(); return 'confirm'; }
    }
    return 'none';
  }
  if (watermarkLabels.has([...watermarkLabels].find(label => text.includes(label)) || '')) {
    for (const button of modal.querySelectorAll('button,[role="button"],.ant-btn')) {
      if (!visible(button)) continue;
      if (watermarkLabels.has(normalize(button.textContent || ''))) { button.click(); return 'watermark'; }
    }
  }
}
return 'none';
}"#;

// 对齐旧版 page_scripts.SET_MP3_FORMAT：提交前把格式真实切到 MP3 并回读勾选。
const SET_MP3_FORMAT: &str = r#"() => {
const normalize = value => String(value || '').replace(/\s+/g, '').trim().toLowerCase();
const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"],.el-dialog,.el-message-box')).filter(visible);
const labelText = input => {
  const label = input.closest('label');
  if (label) return normalize(label.textContent || '');
  return normalize(input.parentElement?.textContent || '');
};
for (const modal of modals) {
  const radios = Array.from(modal.querySelectorAll('input[type="radio"]'));
  if (!radios.length) continue;
  const mp3 = radios.find(input => normalize(input.value) === 'mp3' || labelText(input).startsWith('mp3'));
  if (!mp3) continue;
  if (mp3.disabled) return {status: 'mp3_disabled', checked: Boolean(mp3.checked)};
  if (mp3.checked) return {status: 'already_mp3', checked: true};
  mp3.click();
  if (!mp3.checked) {
    const label = mp3.closest('label');
    if (label) label.click();
  }
  return {status: 'clicked_mp3', checked: Boolean(mp3.checked)};
}
return {status: 'not_found', checked: false};
}"#;

// 对齐旧版 page_actions._set_works_name：提交前把唯一名写进作品设置，
// 人工核对/对账时能按名称定位；字段缺失时静默跳过。
const SET_WORKS_NAME: &str = r#"(name) => {
const normalize = value => String(value || '').replace(/\s+/g, '').trim();
const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"],.el-dialog')).filter(visible);
for (const modal of modals) {
  const inputs = Array.from(modal.querySelectorAll('input[type="text"],input:not([type])')).filter(visible);
  const input = inputs.find(el => {
    const hint = normalize(el.placeholder || '') + normalize((el.closest('label') || {}).textContent || '') + normalize(el.getAttribute('aria-label') || '');
    return hint.includes('作品名称');
  });
  if (!input) continue;
  if (input.value === name) return true;
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
  if (setter) setter.call(input, name); else input.value = name;
  input.dispatchEvent(new Event('input', {bubbles: true}));
  input.dispatchEvent(new Event('change', {bubbles: true}));
  return input.value === name;
}
return false;
}"#;

const GET_CREDENTIALS: &str = r#"() => {
const readCookie = name => {
  try { if (typeof window.getCookie === 'function') { const value = window.getCookie(name); if (value) return String(value); } } catch (_) {}
  const prefix = `${name}=`;
  const item = document.cookie.split('; ').find(value => value.startsWith(prefix));
  if (!item) return '';
  try { return decodeURIComponent(item.slice(prefix.length)); } catch (_) { return ''; }
};
let sessid = '';
try { if (typeof window.getSessid === 'function') sessid = window.getSessid() || ''; } catch (_) {}
return {userId: readCookie('uid'), sessid: String(sessid)};
}"#;

const POST_API_JSON: &str = r#"async ([url, param, base, headers]) => {
try {
const response = await fetch(url, {method:'POST', credentials:'include', headers:Object.assign({'Content-Type':'application/json'}, headers || {}), body:JSON.stringify({param, base})});
const body = await response.text();
let data = null;
if (body.trim()) { try { data = JSON.parse(body); } catch (_) { data = body; } }
return {httpStatus:response.status, data};
} catch (error) { return {httpStatus:0, error:String(error)}; }
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn browser_download_keeps_binary_audio_bytes() -> Result<()> {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let base = format!("http://{}", listener.local_addr()?);
        let mut audio = vec![0xff; 70_000];
        audio[..4].copy_from_slice(b"ID3\x04");
        let stop = AtomicBool::new(false);
        thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let Ok((mut connection, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let _ = connection.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut request = [0; 4096];
                    let Ok(count) = connection.read(&mut request) else {
                        continue;
                    };
                    let request = String::from_utf8_lossy(&request[..count]);
                    let (kind, body): (&str, &[u8]) = if request.starts_with("GET /work.mp3 ") {
                        ("audio/mpeg", &audio)
                    } else {
                        ("text/html", b"<!doctype html><title>WordTTS</title>")
                    };
                    let _ = write!(connection, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = connection.write_all(body);
                }
            });
            let result = (|| -> Result<()> {
                let directory = tempfile::tempdir()?;
                let mut browser = Browser::open_headless(&directory.path().join("profile"), &base)?;
                let output = directory.path().join("work.mp3");
                download_in_browser(
                    &mut browser.page(),
                    &format!("{base}/work.mp3"),
                    &output,
                    &|| Ok(true),
                )?;
                ensure!(std::fs::read(output)? == audio, "音频下载字节不一致");
                Ok(())
            })();
            stop.store(true, Ordering::Relaxed);
            worker.join().expect("HTTP fixture panicked");
            result
        })
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn submission_requires_the_actual_ai_switch_and_checked_mp3() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut browser = Browser::open_headless(directory.path(), "about:blank")?;
        let mut page = browser.page();
        page.eval(
            r#"document.body.innerHTML = `<div class="ant-modal" style="width:400px;height:200px">
              作品设置<div><span>其他设置</span><button role="switch" aria-checked="false">其他</button></div>
              <label><input type="radio" name="format" checked>WAV</label>
              <label><input type="radio" name="format" value="mp3" onclick="event.preventDefault()">MP3</label>
              <button onclick="window.confirmed=true">确认合成</button></div>`"#,
        )?;
        let state = page.eval(&format!("({PROBE_STATE})()"))?;
        assert_eq!(state["ai_switch"], "not_found");
        assert_eq!(page.eval(&format!("({CLICK_AI_SWITCH})()"))?, "not_found");

        page.eval(r#"document.querySelector('.ant-modal').insertAdjacentHTML('beforeend', '<div><span>AI标识</span><button role="switch" aria-checked="false">AI</button></div>')"#)?;
        assert_eq!(
            page.eval(&format!("({PROBE_STATE})()"))?["ai_switch"],
            "off"
        );
        let result = submit_and_track(
            &mut page,
            &mut RequestContext::default(),
            "test",
            &|| Ok(true),
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        assert_ne!(page.eval("window.confirmed === true")?, true);
        browser.close()?;
        Ok(())
    }

    #[test]
    fn matches_the_provider_signing_canonicalization() {
        let param = json!({"worksId": "42", "worksType": 1});
        let base = json!({"appid":"xfpy","sid":"abc","channelId":"40000001","userId":"7","osid":0});
        assert_eq!(canonical(&param), "worksId=42&worksType=1");
        assert_eq!(api_sign(&param, &base).len(), 32);
    }

    #[test]
    fn extracts_only_successful_submission_works_ids() {
        let formal = works_id_from_response(
            "https://peiyin.xunfei.cn/video-api/synth/order_gen",
            &json!({"code":200,"data":{"payOrder":{"worksId":"123"}}}),
        )
        .unwrap();
        assert_eq!(formal.id, "123");
        assert!(!formal.temporary);
        let temporary = works_id_from_response(
            "https://peiyin.xunfei.cn/video-api/synth/makeMultipleSpeakerWork",
            &json!({"retCode":200,"tempWorksId":"456"}),
        )
        .unwrap();
        assert_eq!(temporary.id, "456");
        assert!(temporary.temporary);
        let preferred = works_id_from_response(
            "https://peiyin.xunfei.cn/video-api/synth/makeMultipleSpeakerWork",
            &json!({"retCode":200,"tempWorksId":"temp","worksId":"formal"}),
        )
        .unwrap();
        assert_eq!(preferred.id, "formal");
        assert!(!preferred.temporary);
        assert!(
            works_id_from_response(
                "https://peiyin.xunfei.cn/video-api/synth/makeMultipleSpeakerWork",
                &json!({"retCode":500,"worksId":"failed"}),
            )
            .is_none()
        );
        assert!(
            works_id_from_response(
                "https://peiyin.xunfei.cn/video-api/synth/qry_works_synth_list",
                &json!({"code":200,"data":{"worksId":"old"}}),
            )
            .is_none()
        );
    }

    #[test]
    fn recovers_a_submission_only_from_one_exact_work_name() {
        let response = |list| json!({"data":{"userWorksList":list}});
        let record = |id, name| json!({"id": id, "worksName": name});
        let target = "wordtts_abc";
        assert_eq!(
            unique_named_work(
                &response(vec![record(1, "wordtts_abcd"), record(2, target)]),
                target
            )
            .as_deref(),
            Some("2")
        );
        assert_eq!(
            unique_named_work(&response(vec![record(1, "wordtts_abcd")]), target),
            None
        );
        assert_eq!(
            unique_named_work(
                &response(vec![record(1, target), record(2, target)]),
                target
            ),
            None
        );
    }
}
