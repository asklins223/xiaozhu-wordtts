use std::borrow::Cow;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::browser::{Browser, Page};
use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) mod login;

const HOME: &str = "https://peiyin.xunfei.cn/make";

static SESSION: OnceLock<Mutex<Option<Session>>> = OnceLock::new();

struct Session {
    browser: Browser,
    url: String,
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
    run: impl FnOnce(&mut Page<'_>) -> Result<T>,
) -> Result<T> {
    with_page_url(root, job, active, HOME, false, run)
}

#[cfg(test)]
pub(crate) fn with_page_at<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    url: &str,
    run: impl FnOnce(&mut Page<'_>) -> Result<T>,
) -> Result<T> {
    with_page_url(root, job, active, url, true, run)
}

fn with_page_url<T>(
    root: &Path,
    job: Uuid,
    active: &dyn Fn() -> Result<bool>,
    url: &str,
    headless: bool,
    run: impl FnOnce(&mut Page<'_>) -> Result<T>,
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
    if guard.as_ref().is_some_and(|session| session.url != url) {
        guard.take();
    }
    if guard.is_none() {
        let browser = if headless {
            Browser::open_headless(&root.join("xunfei-headless"), url)?
        } else {
            // Xunfei can require an interactive CAPTCHA before sending an SMS code.
            Browser::open(&root.join("xunfei-headless"), url)?
        };
        *guard = Some(Session {
            browser,
            url: url.to_owned(),
        });
    }
    let session = guard.as_mut().context("讯飞会话未启动")?;
    if let Err(error) = login::ensure_editor(
        &mut session.browser.page(),
        &RenderTarget { url, job, active },
    ) {
        guard.take();
        return Err(error);
    }
    let session = guard.as_mut().context("讯飞会话未启动")?;
    let mut page = session.browser.page();
    run(&mut page)
}

pub(crate) fn download_work_audio(
    page: &mut Page<'_>,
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
        works_id,
        ready_timeout(),
        &works_url,
        &sign_url,
        active,
    )?;
    ensure!(active()?, "已停止生成");
    download(&url, output, &origin, active)
}

struct SubmittedWork {
    id: String,
    temporary: bool,
}

pub(crate) fn submit_and_track(
    page: &mut crate::browser::Page<'_>,
    works_name: &str,
) -> Result<String> {
    let started = Instant::now();
    let mut name_filled = false;
    let mut confirm_clicked = false;
    let mut second_clicked = false;
    let mut temporary_id = None;
    loop {
        let responses = page.observed_json(&["POST"], |url| {
            url.contains("makeMultipleSpeakerWork") || url.contains("order_gen")
        })?;
        for (url, body) in &responses {
            if let Some(work) = works_id_from_response(url, body) {
                if !work.temporary {
                    let _ = page.eval(&format!("({})([])", CLOSE_MODALS));
                    let _ = page.fill(".ssml-editor", "");
                    return Ok(work.id);
                }
                temporary_id = Some(work.id);
            }
        }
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
            anyhow::bail!("讯飞配音登录已失效，请重新登录");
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
        if text.contains("英文发音人提示") && click("继续提交") {
            click_modal_button(page, "继续提交")?;
            thread::sleep(Duration::from_millis(300));
            continue;
        }
        if !name_filled {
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
            thread::sleep(Duration::from_millis(300));
            continue;
        }
        // MP3 必须真实回读为勾选；缺失或禁用都停止提交（旧版同规则）。
        let mp3 = page
            .eval(&format!("({SET_MP3_FORMAT})()"))?
            .as_object()
            .cloned()
            .unwrap_or_default();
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
            "on" => {
                page.eval(&format!("({CLICK_AI_SWITCH})()"))?;
                thread::sleep(Duration::from_millis(150));
            }
            "off" => {}
            _ => {
                if !confirm_clicked && started.elapsed() > Duration::from_secs(12) {
                    anyhow::bail!("讯飞作品设置的 AI 标识无法确认关闭，已停止提交");
                }
            }
        }
        if !confirm_clicked && !mp3_confirmed && started.elapsed() > Duration::from_secs(10) {
            anyhow::bail!("作品设置中没有可用的 MP3 选项，已停止提交");
        }
        if mp3_confirmed && ai_off && click("确认合成") {
            // 合规提示可能吃掉第一次点击；确认后再点一次并等到 worksId。
            if !confirm_clicked {
                click_modal_button(page, "确认合成")?;
                confirm_clicked = true;
            } else if !second_clicked {
                click_modal_button(page, "确认合成")?;
                second_clicked = true;
            }
        }
        let timeout = if cfg!(test) {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(120)
        };
        if started.elapsed() >= timeout {
            if !confirm_clicked && !mp3_confirmed {
                anyhow::bail!("作品设置中没有可用的 MP3 选项，已停止提交");
            }
            if !confirm_clicked && !ai_off {
                anyhow::bail!("讯飞作品设置的 AI 标识无法确认关闭，已停止提交");
            }
            if temporary_id.is_some() {
                anyhow::bail!(
                    "讯飞已返回临时作品编号但未确认正式 worksId，请先在作品页人工核对，避免重复计费"
                );
            }
            anyhow::bail!("讯飞已点击生成但未拿到 worksId，请勿直接重复提交");
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn wait_for_audio_url(
    page: &mut crate::browser::Page<'_>,
    works_id: &str,
    timeout: Duration,
    works_url: &str,
    sign_url: &str,
    active: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    ensure!(active()?, "已停止生成");
    let started = Instant::now();
    let mut page_index = 1;
    loop {
        ensure!(active()?, "已停止生成");
        // 作品列表先按精确 worksId 找记录；列表有记录但音频地址还没补齐时，
        // 每轮都重试签名 URL（旧版 _wait_for_works_ready 的同款路径）。
        let data = match api_post(
            page,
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
                eprintln!("查询讯飞作品列表失败：{error:#}");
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
        if let Some(item) = matched {
            if let Some(url) = item
                .get("audioUrl")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
            {
                return Ok(url.to_owned());
            }
            if let Ok(signed) = api_post(
                page,
                sign_url,
                &json!({"worksId": works_id, "worksType": 1}),
            ) && let Some(url) = signed.pointer("/data/url").and_then(Value::as_str)
                && !url.is_empty()
            {
                return Ok(url.to_owned());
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

fn api_post(page: &mut crate::browser::Page<'_>, url: &str, param: &Value) -> Result<Value> {
    let credentials = page.eval(&format!("({GET_CREDENTIALS})()"))?;
    let user_id = credentials
        .get("userId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let authorization = credentials
        .get("sessid")
        .and_then(Value::as_str)
        .unwrap_or_default();
    ensure!(
        !user_id.is_empty() && !authorization.is_empty(),
        "讯飞配音登录信息已失效"
    );
    let base = json!({
        "appid": "xfpy",
        "sid": uuid::Uuid::new_v4().simple().to_string(),
        "channelId": "40000001",
        "userId": user_id,
        "osid": 0,
    });
    let headers = json!({
        "X-Channel-No": "40000001",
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
    if matches!(status, 401 | 403) {
        anyhow::bail!("讯飞配音登录信息已失效，请重新登录");
    }
    let body = format!("{result}");
    if [
        "登录失效",
        "登录过期",
        "请先登录",
        "请登录",
        "需要登录",
        "未登录",
    ]
    .iter()
    .any(|marker| body.contains(marker))
    {
        anyhow::bail!("讯飞配音登录信息已失效，请重新登录");
    }
    ensure!(status / 100 == 2, "讯飞作品服务暂时不可用");
    let data = result.get("data").cloned().unwrap_or(Value::Null);
    ensure!(
        success_code(data.get("code").or_else(|| data.get("retCode"))),
        "讯飞未返回可用的作品数据"
    );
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

pub(crate) fn click_exact(page: &mut crate::browser::Page<'_>, label: &str) -> Result<()> {
    let label = serde_json::to_string(label)?;
    page.click_expression(&format!("(() => Array.from(document.querySelectorAll('button,[role=\"button\"]')).find(el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && el.textContent.trim() === {label}; }}) || null)()"))
}

fn click_modal_button(page: &mut crate::browser::Page<'_>, label: &str) -> Result<()> {
    let label = serde_json::to_string(label)?;
    // 优先弹窗内精确文案；找不到时回退全页扫描（旧版 CLICK_BTN_IN_MODAL）。
    let modal = format!(
        "(() => {{ const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role=\"dialog\"]')).filter(el => el.getBoundingClientRect().width > 0); for (const modal of modals) {{ const button = Array.from(modal.querySelectorAll('button,[role=\"button\"]')).find(el => el.textContent.trim() === {label}); if (button) return button; }} return null; }})()"
    );
    if page.click_expression(&modal).is_ok() {
        return Ok(());
    }
    page.click_expression(&format!("(() => Array.from(document.querySelectorAll('button,[role=\"button\"]')).find(el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && el.textContent.trim() === {label}; }}) || null)()"))
}

fn download(
    url: &str,
    path: &Path,
    referer: &str,
    active: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    const MAX_WORK_BYTES: u64 = 128 * 1024 * 1024;
    let response = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .new_agent()
        .get(url)
        // 对齐旧版 downloads.py：签名地址同样要 UA/Referer，且 401/403 按登录失效。
        .header("User-Agent", "Mozilla/5.0 WordTTS/1.0")
        .header("Referer", referer)
        .call()?;
    if matches!(
        response.status(),
        ureq::http::StatusCode::UNAUTHORIZED | ureq::http::StatusCode::FORBIDDEN
    ) {
        anyhow::bail!("讯飞配音登录信息已失效，请重新登录");
    }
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
    ensure!(bytes > 0, "讯飞音频不完整");
    let mut head = [0; 4];
    staged.rewind()?;
    staged.read_exact(&mut head).context("讯飞音频不完整")?;
    ensure!(
        super::catalog::looks_like_mp3(&head),
        "讯飞下载内容不是 MP3"
    );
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
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"]')).filter(visible);
const text = modals.map(el => el.innerText || '').join('\n') + '\n' + (document.body?.innerText || '');
const buttons = modals.flatMap(el => Array.from(el.querySelectorAll('button,[role="button"]')).filter(visible).map(button => button.textContent.trim()));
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
const modals = Array.from(document.querySelectorAll('.ant-modal,.ant-modal-content,[role="dialog"]')).filter(visible);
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
  if (text.includes('不再提示')) {
    const inputs = modal.querySelectorAll('input[type="checkbox"],.ant-checkbox-input');
    for (const input of inputs) {
      if (!input.checked) {
        input.click();
        input.dispatchEvent(new Event('input', {bubbles: true}));
        input.dispatchEvent(new Event('change', {bubbles: true}));
        return 'checkbox';
      }
    }
    for (const control of modal.querySelectorAll('.ant-checkbox-wrapper,label,[role="checkbox"],button')) {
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
const readCookie = name => { const prefix = `${name}=`; const item = document.cookie.split('; ').find(value => value.startsWith(prefix)); return item ? decodeURIComponent(item.slice(prefix.length)) : ''; };
let sessid = '';
try { if (typeof window.getSessid === 'function') sessid = window.getSessid() || ''; } catch (_) {}
return {userId: readCookie('uid'), sessid};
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
        let result = submit_and_track(&mut page, "test");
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
}
