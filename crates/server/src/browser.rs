use std::collections::{HashMap, VecDeque};
use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, stream::MaybeTlsStream};

mod disconnect;
pub(crate) use disconnect::is_disconnect_error;
mod control;
mod feedback;
mod glow;
mod lifecycle;
#[cfg(target_os = "macos")]
mod macos_launcher;
mod startup;

use control::ControlFeedback;

#[derive(Debug)]
pub(crate) struct RateLimited;

impl std::fmt::Display for RateLimited {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("平台请求已限流（429），请稍后继续")
    }
}

impl std::error::Error for RateLimited {}
pub(crate) use glow::run as run_window_glow;
use lifecycle::BrowserProcess;
pub(crate) use lifecycle::BrowserProcess as ManagedProcess;
pub(crate) use lifecycle::reclaim;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(8);
const WAIT_INTERVAL: Duration = Duration::from_millis(80);
const MAX_NETWORK_EVENTS: usize = 8_192;

pub(crate) fn text_control(text: &str) -> Result<String> {
    let text = serde_json::to_string(text)?;
    Ok(format!(
        r#"(() => {{
            const normalize = value => (value || '').replace(/\s+/g, '').replace(/：/g, ':');
            const expected = normalize({text});
            const visible = el => el.getClientRects().length && getComputedStyle(el).visibility === 'visible';
            const enabled = el => getComputedStyle(el).pointerEvents !== 'none'
                && !el.closest(':disabled,[aria-disabled="true"],[data-disabled="true"],.is-disabled,.disabled');
            const match = el => visible(el) && enabled(el) && normalize(el.innerText) === expected;
            const controls = 'button,a,[role="button"],[role="tab"],.el-button,.baseBtn,.sureBtn';
            return Array.from(document.querySelectorAll(controls)).find(match)
                || Array.from(document.querySelectorAll('span,div')).find(el => !el.children.length && !el.closest(controls) && match(el))
                || null;
        }})()"#
    ))
}

pub struct Browser {
    cdp: Cdp,
    session: String,
    created_target_id: Option<String>,
    process: Option<BrowserProcess>,
    feedback: Option<ControlFeedback>,
}

struct Cdp {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: VecDeque<Value>,
    requests: HashMap<String, NetworkRequest>,
    accept_before_unload: bool,
}

struct NetworkRequest {
    method: String,
    response_url: Option<String>,
    request: Value,
}

pub struct Page<'a> {
    cdp: &'a mut Cdp,
    session: &'a str,
    process: Option<&'a BrowserProcess>,
    feedback: Option<&'a mut ControlFeedback>,
    control: Option<&'a dyn Fn() -> Result<()>>,
}

impl Browser {
    pub fn open(profile: &Path, url: &str) -> Result<Self> {
        Self::open_with_mode(profile, url, false)
    }

    pub fn open_headless(profile: &Path, url: &str) -> Result<Self> {
        Self::open_with_mode(profile, url, true)
    }

    fn open_with_mode(profile: &Path, url: &str, headless: bool) -> Result<Self> {
        let (mut cdp, process) = startup::connect(profile, url, headless)?;
        let (target, created_target_id) = match cdp.find_page(url, process.is_some())? {
            Some(target) => (target, None),
            None => {
                let id = cdp.create_page("about:blank")?;
                (id.clone(), Some(id))
            }
        };
        let setup = |cdp: &mut Cdp| -> Result<String> {
            let attached = cdp.call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
            )?;
            let session = attached["sessionId"]
                .as_str()
                .context("浏览器没有返回页面会话")?
                .to_owned();
            cdp.call(Some(&session), "Page.enable", json!({}))?;
            cdp.call(Some(&session), "Runtime.enable", json!({}))?;
            cdp.call(Some(&session), "DOM.enable", json!({}))?;
            cdp.call(
                Some(&session),
                "Network.enable",
                json!({"maxPostDataSize": 128 * 1024}),
            )?;
            // 旧版在每次会话建立后统一声明中文语言环境，页面表单和提示才与用户一致。
            cdp.call(
                Some(&session),
                "Network.setExtraHTTPHeaders",
                json!({"headers": {"Accept-Language": "zh-CN,zh;q=0.9,en;q=0.8"}}),
            )
            .context("浏览器语言环境设置失败")?;
            cdp.call(
                Some(&session),
                "Emulation.setLocaleOverride",
                json!({"locale": "zh-CN"}),
            )
            .context("浏览器语言环境设置失败")?;
            cdp.call(Some(&session), "Page.navigate", json!({"url": url}))?;
            let started = Instant::now();
            loop {
                let ready = cdp.call(
                    Some(&session),
                    "Runtime.evaluate",
                    json!({"expression": "document.readyState", "returnByValue": true}),
                )?;
                if ready["result"]["value"] == "complete" {
                    break;
                }
                ensure!(started.elapsed() < Duration::from_secs(20), "页面加载超时");
                thread::sleep(WAIT_INTERVAL);
            }
            Ok(session)
        };
        let session = match setup(&mut cdp) {
            Ok(session) => session,
            Err(error) => {
                // 附着模式下建立会话失败时，不能把新建的空白标签留在用户浏览器里。
                if let Some(id) = &created_target_id {
                    let _ = cdp.call_with_budget(
                        None,
                        "Target.closeTarget",
                        json!({"targetId": id}),
                        Duration::from_millis(140),
                    );
                }
                return Err(error);
            }
        };
        let feedback = (!headless).then(|| {
            let pid = process.as_ref().map(BrowserProcess::pid).or_else(|| {
                let info = cdp
                    .call_with_budget(
                        None,
                        "SystemInfo.getProcessInfo",
                        json!({}),
                        Duration::from_millis(250),
                    )
                    .ok()?;
                let browser = info["processInfo"]
                    .as_array()?
                    .iter()
                    .find(|process| process["type"] == "browser")?;
                u32::try_from(browser["id"].as_u64()?)
                    .ok()
                    .filter(|&pid| pid != 0)
            });
            ControlFeedback::new(pid, profile)
        });
        Ok(Self {
            cdp,
            session,
            created_target_id,
            process,
            feedback,
        })
    }

    pub fn page(&mut self) -> Page<'_> {
        Page {
            cdp: &mut self.cdp,
            session: &self.session,
            process: self.process.as_ref(),
            feedback: self.feedback.as_mut(),
            control: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn process_pid(&self) -> Option<u32> {
        self.process.as_ref().map(BrowserProcess::pid)
    }

    pub fn close(&mut self) -> Result<()> {
        self.clear_feedback();
        if let Some(mut process) = self.process.take() {
            self.created_target_id = None;
            let _ = self.cdp.call(None, "Browser.close", json!({}));
            process.wait_for_exit(Duration::from_secs(3))?;
        } else {
            let _ = self.cdp.call_with_budget(
                None,
                "Target.detachFromTarget",
                json!({"sessionId": self.session}),
                Duration::from_millis(140),
            );
            if let Some(target_id) = self.created_target_id.take() {
                let _ = self.cdp.call_with_budget(
                    None,
                    "Target.closeTarget",
                    json!({"targetId": target_id}),
                    Duration::from_millis(140),
                );
            }
        }
        Ok(())
    }

    fn clear_feedback(&mut self) {
        if let Some(mut feedback) = self.feedback.take() {
            feedback.finish(&mut self.cdp, &self.session);
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.clear_feedback();
        if self.process.is_none() && self.created_target_id.is_some() {
            let _ = self.close();
        }
    }
}

impl Cdp {
    fn connect(
        profile: &Path,
        process: Option<&BrowserProcess>,
        timeout: Duration,
    ) -> Result<Self> {
        let endpoint = wait_for_endpoint(profile, timeout, || {
            process.is_none_or(BrowserProcess::running)
        })?;
        let (mut socket, _) =
            tungstenite::connect(endpoint.as_str()).context("连接浏览器调试端口失败")?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream.set_read_timeout(Some(COMMAND_TIMEOUT))?;
            stream.set_write_timeout(Some(COMMAND_TIMEOUT))?;
        }
        Ok(Self {
            socket,
            next_id: 1,
            events: VecDeque::new(),
            requests: HashMap::new(),
            accept_before_unload: false,
        })
    }

    fn find_page(&mut self, url: &str, launched: bool) -> Result<Option<String>> {
        let result = self.call(None, "Target.getTargets", json!({}))?;
        Ok(result["targetInfos"]
            .as_array()
            .and_then(|targets| pick_page_target(targets, url, launched)))
    }

    fn create_page(&mut self, url: &str) -> Result<String> {
        let result = self.call(None, "Target.createTarget", json!({"url": url}))?;
        result["targetId"]
            .as_str()
            .map(str::to_owned)
            .context("浏览器没有创建页面")
    }

    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        self.call_until(session, method, params, Instant::now() + COMMAND_TIMEOUT)
    }

    fn call_with_budget(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        budget: Duration,
    ) -> Result<Value> {
        self.set_io_timeout(budget)?;
        let result = self.call_until(session, method, params, Instant::now() + budget);
        self.set_io_timeout(COMMAND_TIMEOUT)?;
        result
    }

    fn set_io_timeout(&mut self, timeout: Duration) -> Result<()> {
        if let MaybeTlsStream::Plain(stream) = self.socket.get_mut() {
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
        }
        Ok(())
    }

    fn call_until(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut command = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            command["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(command.to_string().into()))?;
        loop {
            ensure!(Instant::now() < deadline, "{method} 响应超时");
            match self
                .socket
                .read()
                .with_context(|| format!("读取 {method} 响应失败"))?
            {
                Message::Text(message) => {
                    let mut reply: Value = serde_json::from_str(message.as_str())?;
                    if reply.get("id").is_none() {
                        // 页面弹出 alert/confirm 会阻塞后续 CDP 命令；按
                        // Playwright 的默认行为直接关掉（等同旧版自动 dismiss）。
                        if reply["method"].as_str() == Some("Page.javascriptDialogOpening") {
                            let accept = self.accept_before_unload
                                && reply["params"]["type"].as_str() == Some("beforeunload");
                            let mut dismiss = json!({
                                "id": self.next_id,
                                "method": "Page.handleJavaScriptDialog",
                                "params": {"accept": accept},
                            });
                            self.next_id += 1;
                            if let Some(session) = session {
                                dismiss["sessionId"] = json!(session);
                            }
                            let _ = self.socket.send(Message::Text(dismiss.to_string().into()));
                            continue;
                        }
                        if matches!(
                            reply["method"].as_str(),
                            Some(
                                "Network.requestWillBeSent"
                                    | "Network.responseReceived"
                                    | "Network.loadingFinished"
                                    | "Network.loadingFailed"
                            )
                        ) {
                            if self.events.len() == MAX_NETWORK_EVENTS {
                                self.events.pop_front();
                            }
                            self.events.push_back(reply);
                        }
                        continue;
                    }
                    if reply["id"] != id {
                        continue;
                    }
                    ensure!(reply.get("error").is_none(), "{method}：{}", reply["error"]);
                    return Ok(reply["result"].take());
                }
                Message::Close(_) => bail!("浏览器在处理 {method} 时断开"),
                _ => {}
            }
        }
    }
}

fn wait_for_endpoint(
    profile: &Path,
    timeout: Duration,
    running: impl Fn() -> bool,
) -> Result<String> {
    let started = Instant::now();
    loop {
        if let Ok(contents) = fs::read_to_string(profile.join("DevToolsActivePort")) {
            let mut lines = contents.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                let port = port.parse::<u16>().context("浏览器调试端口无效")?;
                ensure!(path.starts_with("/devtools/browser/"), "浏览器调试路径无效");
                return Ok(format!("ws://127.0.0.1:{port}{path}"));
            }
        }
        ensure!(running(), "浏览器进程在调试端口就绪前退出");
        ensure!(started.elapsed() < timeout, "浏览器调试端口尚未就绪");
        thread::sleep(WAIT_INTERVAL);
    }
}

impl<'a> Page<'a> {
    pub(crate) fn set_control(&mut self, control: Option<&'a dyn Fn() -> Result<()>>) {
        self.control = control;
    }

    pub(crate) fn check_control(&self) -> Result<()> {
        self.control.map_or(Ok(()), |check| check())
    }

    /// 用户关窗后不要等调试端口超时，直接按任务停止处理。
    pub(crate) fn browser_closed(&self) -> bool {
        self.process.is_some_and(|process| !process.running())
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        ensure!(!self.browser_closed(), "浏览器已关闭，任务已停止");
        self.check_control()?;
        self.cdp.call(Some(self.session), method, params)
    }

    pub fn navigate(&mut self, url: &str) -> Result<()> {
        self.set_control_feedback(false);
        self.call("Page.navigate", json!({"url": url}))?;
        Ok(())
    }

    pub(crate) fn navigate_discarding_editor(
        &mut self,
        url: &str,
        active: &dyn Fn() -> Result<bool>,
    ) -> Result<()> {
        let previous_document = self.eval("performance.timeOrigin")?;
        self.cdp.accept_before_unload = true;
        let result = (|| {
            self.navigate(url)?;
            self.wait_until(
                Duration::from_secs(20),
                "讯飞编辑器重新加载超时",
                |page| {
                    ensure!(active()?, "已停止生成");
                    ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
                    Ok(page
                        .eval("performance.timeOrigin")
                        .is_ok_and(|document| document.is_number() && document != previous_document)
                        .then_some(()))
                },
            )
        })();
        self.cdp.accept_before_unload = false;
        result
    }

    fn wait_until<T>(
        &mut self,
        timeout: Duration,
        message: &str,
        mut check: impl FnMut(&mut Self) -> Result<Option<T>>,
    ) -> Result<T> {
        let started = Instant::now();
        loop {
            if let Some(value) = check(self)? {
                return Ok(value);
            }
            ensure!(started.elapsed() < timeout, "{message}");
            thread::sleep(WAIT_INTERVAL);
        }
    }

    pub(crate) fn set_control_feedback(&mut self, active: bool) {
        if let Some(feedback) = self.feedback.as_deref_mut() {
            feedback.set_active(self.cdp, self.session, active);
        }
    }

    pub fn eval(&mut self, expression: &str) -> Result<Value> {
        let result = self.call(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
        )?;
        if let Some(details) = result.get("exceptionDetails") {
            let reason = details
                .pointer("/exception/description")
                .or_else(|| details.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            bail!("页面未能执行预期操作：{reason}");
        }
        Ok(result["result"]["value"].clone())
    }

    pub fn wait_for_selector(&mut self, selector: &str) -> Result<u64> {
        self.wait_for_selector_timeout(selector, COMMAND_TIMEOUT)
    }

    pub fn wait_for_selector_timeout(&mut self, selector: &str, timeout: Duration) -> Result<u64> {
        let message = format!("找不到页面元素 {selector}");
        self.wait_until(timeout, &message, |page| page.find_selector(selector))
    }

    pub fn find_selector(&mut self, selector: &str) -> Result<Option<u64>> {
        let document = self.call("DOM.getDocument", json!({"depth": 0}))?;
        let root = document["root"]["nodeId"]
            .as_u64()
            .context("页面缺少文档节点")?;
        let element = self.call(
            "DOM.querySelector",
            json!({"nodeId": root, "selector": selector}),
        );
        let element = match element {
            Ok(element) => element,
            // Navigation can replace the document between getDocument and querySelector.
            Err(error)
                if error
                    .to_string()
                    .contains("Could not find node with given id") =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        Ok(element["nodeId"].as_u64().filter(|id| *id != 0))
    }

    pub fn click_text(&mut self, text: &str) -> Result<()> {
        self.click_expression_within(&text_control(text)?, Duration::from_secs(15), |_| Ok(()))
            .with_context(|| format!("无法点击页面上的「{text}」"))
    }

    pub fn fill_expression(&mut self, expression: &str, text: &str) -> Result<()> {
        let focused = format!(
            "(() => {{ const el = ({expression}); return !!el && el.contains(document.activeElement); }})()"
        );
        for attempt in 0..2 {
            self.click_expression(expression)?;
            if self.eval(&focused)?.as_bool() != Some(true) {
                continue;
            }
            if attempt == 0 {
                self.select_all()?;
            } else {
                self.select_all_in(expression)?;
            }
            if text.is_empty() {
                self.press_backspace()?;
            } else {
                self.insert_text(text)?;
            }
            if self.repair_fill(expression, text)? {
                return Ok(());
            }
        }
        let actual = self.eval(&format!(
            "(() => {{ const el = ({expression}); if (!el) return null; return 'value' in el ? el.value : el.innerText; }})()"
        ))?;
        bail!("表单填写后回读不一致：期望 {text:?}，实际 {actual}");
    }

    /// 返回 `true` 表示回读已一致；输入框走原生 setter，contenteditable
    /// 不再直接写 `textContent`（那只会制造 DOM 假值，编辑器状态仍是旧的）。
    /// 把选区精确铺满目标控件（输入框用 select()，富文本用 Range）。
    pub(crate) fn select_all_in(&mut self, expression: &str) -> Result<()> {
        let selected = format!(
            r#"(() => {{ const el = ({expression}); if (!el) return false; if ('value' in el) {{ el.focus(); el.select(); return true; }} el.focus(); const range = document.createRange(); range.selectNodeContents(el); const selection = window.getSelection(); if (!selection) return false; selection.removeAllRanges(); selection.addRange(range); return true; }})()"#
        );
        ensure!(
            self.eval(&selected)?.as_bool() == Some(true),
            "无法选中控件内容"
        );
        Ok(())
    }

    fn repair_fill(&mut self, expression: &str, text: &str) -> Result<bool> {
        let expected = serde_json::to_string(text)?;
        let matches = format!(
            "(() => {{ const el = ({expression}); if (!el) return false; const actual = 'value' in el ? el.value : el.innerText; if (actual === {expected}) return true; return {expected} === '' && !('value' in el) && actual.replace(/[\\u200b\\u00a0\\s]/g, '') === ''; }})()"
        );
        if self.eval(&matches)?.as_bool() == Some(true) {
            return Ok(true);
        }
        let repaired = format!(
            "(() => {{ const el = ({expression}); if (!el || !('value' in el)) return false; const setter = Object.getOwnPropertyDescriptor(el.constructor.prototype, 'value')?.set || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set || Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set; if (!setter) return false; setter.call(el, {expected}); el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return ('value' in el ? el.value : el.innerText) === {expected}; }})()"
        );
        Ok(self.eval(&repaired)?.as_bool() == Some(true))
    }

    pub fn click_expression(&mut self, expression: &str) -> Result<()> {
        self.click_expression_within(expression, Duration::from_secs(5), |_| Ok(()))
    }

    pub(crate) fn click_with_boundary(
        &mut self,
        expression: &str,
        before_press: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        self.click_expression_within(expression, Duration::from_secs(3), before_press)
    }

    fn click_expression_within(
        &mut self,
        expression: &str,
        timeout: Duration,
        before_press: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        const ENABLED: &str = r#"const enabled = el => el?.isConnected && getComputedStyle(el).visibility === 'visible'
            && !el.disabled && !el.closest(':disabled,[aria-disabled="true"],[data-disabled="true"]');"#;
        let point = format!(
            r#"(() => {{
                {ENABLED}
                const el = ({expression});
                if (!enabled(el)) return null;
                const choosePoint = () => {{
                    const rect = el.getBoundingClientRect();
                    const left = Math.max(0, rect.left), right = Math.min(innerWidth, rect.right);
                    const top = Math.max(0, rect.top), bottom = Math.min(innerHeight, rect.bottom);
                    if (!(right > left && bottom > top)) return null;
                    const insetX = Math.min(8, (right - left) / 4);
                    const insetY = Math.min(8, (bottom - top) / 4);
                    const centerX = (left + right) / 2, centerY = (top + bottom) / 2;
                    const points = [
                        [centerX, centerY],
                        [left + insetX, top + insetY], [right - insetX, top + insetY],
                        [left + insetX, bottom - insetY], [right - insetX, bottom - insetY],
                        [centerX, top + insetY], [centerX, bottom - insetY],
                        [left + insetX, centerY], [right - insetX, centerY],
                    ];
                    return points.find(([x, y]) => el.contains(document.elementFromPoint(x, y))) || null;
                }};
                const initial = choosePoint();
                if (initial) return initial;
                el.scrollIntoView({{block:'center',inline:'nearest',behavior:'instant'}});
                return choosePoint();
            }})()"#
        );
        let started = Instant::now();
        loop {
            let coords = self.eval(&point)?;
            if let (Some(x), Some(y)) = (coords[0].as_f64(), coords[1].as_f64()) {
                self.dispatch_pointer_move(x, y, 0)?;
                // Scrolling and mouseover can replace a control or open an overlay.
                // Resolve the target again before dispatching a press.
                let still_hits = format!(
                    "(() => {{ {ENABLED} const el = ({expression}); return !!enabled(el) && el.contains(document.elementFromPoint({x}, {y})); }})()"
                );
                if self.eval(&still_hits)?.as_bool() == Some(true) {
                    before_press(self)?;
                    return self.press_pointer(x, y);
                }
            }
            if started.elapsed() >= timeout {
                let diagnostic = format!(
                    r#"(() => {{
                        const el = ({expression});
                        const describe = node => node ? {{
                            tag: node.tagName?.toLowerCase() || null,
                            id: node.id || null,
                            className: typeof node.className === 'string' ? node.className.slice(0, 120) : null,
                            text: String(node.getAttribute?.('aria-label') || node.innerText || node.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 100)
                        }} : null;
                        if (!el) return {{target: null}};
                        const rect = el.getBoundingClientRect();
                        const x = Math.max(0, Math.min(innerWidth - 1, (rect.left + rect.right) / 2));
                        const y = Math.max(0, Math.min(innerHeight - 1, (rect.top + rect.bottom) / 2));
                        const hit = document.elementFromPoint(x, y);
                        return {{
                            target: describe(el),
                            visible: !!(rect.width && rect.height && getComputedStyle(el).visibility === 'visible'),
                            disabled: !!(el.disabled || el.closest(':disabled,[aria-disabled="true"],[data-disabled="true"]')),
                            hitTarget: !!hit && el.contains(hit),
                            topElement: describe(hit)
                        }};
                    }})()"#
                );
                let snapshot = self.eval(&diagnostic).unwrap_or(Value::Null);
                let details = serde_json::to_string(&snapshot).unwrap_or_default();
                bail!(
                    "页面控件尚未就绪或被遮挡（等待 {:.1}s）；诊断：{}",
                    started.elapsed().as_secs_f64(),
                    details
                );
            }
            thread::sleep(WAIT_INTERVAL);
        }
    }

    pub fn set_files_expression(&mut self, expression: &str, files: &[PathBuf]) -> Result<()> {
        let node = self.node_from_expression(expression)?;
        let files = files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        self.call(
            "DOM.setFileInputFiles",
            json!({"nodeId": node, "files": files}),
        )?;
        Ok(())
    }

    pub fn fill(&mut self, selector: &str, text: &str) -> Result<()> {
        let selector_json = serde_json::to_string(selector)?;
        let target = format!("document.querySelector({selector_json})");
        self.wait_for_selector(selector)?;
        self.fill_expression(&target, text)
    }

    pub fn select_all(&mut self) -> Result<()> {
        let modifiers = if cfg!(target_os = "macos") { 4 } else { 2 };
        for event_type in ["rawKeyDown", "keyUp"] {
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": event_type, "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "nativeVirtualKeyCode": 0, "modifiers": modifiers}),
            )?;
        }
        Ok(())
    }

    pub fn press_enter(&mut self) -> Result<()> {
        self.press_control_key("Enter", 13)
    }

    pub fn press_escape(&mut self) -> Result<()> {
        self.press_control_key("Escape", 27)
    }

    pub fn press_backspace(&mut self) -> Result<()> {
        self.press_control_key("Backspace", 8)
    }

    pub fn press_tab(&mut self) -> Result<()> {
        self.press_control_key("Tab", 9)
    }

    pub fn insert_text(&mut self, text: &str) -> Result<()> {
        self.call("Input.insertText", json!({"text": text}))?;
        Ok(())
    }

    pub(crate) fn release_modified_pointer(&mut self, x: f64, y: f64) -> Result<()> {
        let modifiers = if cfg!(target_os = "macos") { 4 } else { 2 };
        self.dispatch_pointer_move(x, y, modifiers)?;
        self.call("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1, "modifiers": modifiers}))?;
        self.paint_pointer(x, y, false);
        Ok(())
    }

    fn press_control_key(&mut self, key: &str, virtual_key_code: u32) -> Result<()> {
        for event_type in ["rawKeyDown", "keyUp"] {
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": event_type, "key": key, "code": key, "windowsVirtualKeyCode": virtual_key_code}),
            )?;
        }
        Ok(())
    }

    pub fn wait_for_text_timeout(&mut self, text: &str, timeout: Duration) -> Result<()> {
        let text = serde_json::to_string(text)?;
        let expression = format!("document.body.textContent.includes({text})");
        let message = format!("页面没有出现 {text}");
        self.wait_until(timeout, &message, |page| {
            Ok((page.eval(&expression)?.as_bool() == Some(true)).then_some(()))
        })
    }

    pub fn clear_events(&mut self) {
        self.cdp.events.clear();
        self.cdp.requests.clear();
    }

    pub(crate) fn awaiting_observed_response(&self) -> bool {
        !self.cdp.requests.is_empty()
    }

    pub fn observed_json(
        &mut self,
        methods: &[&str],
        url_matches: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, Value)>> {
        Ok(self
            .observed_json_with_request(methods, url_matches, false)?
            .into_iter()
            .map(|(url, body, _)| (url, body))
            .collect())
    }

    pub(crate) fn observed_json_with_request(
        &mut self,
        methods: &[&str],
        url_matches: impl Fn(&str) -> bool,
        capture_request: bool,
    ) -> Result<Vec<(String, Value, Value)>> {
        self.call(
            "Runtime.evaluate",
            json!({"expression": "1", "returnByValue": true}),
        )?;
        let mut events = std::mem::take(&mut self.cdp.events);
        let mut bodies = Vec::new();
        while let Some(event) = events.pop_front() {
            if event["sessionId"] != self.session {
                continue;
            }
            let params = &event["params"];
            let Some(request_id) = params["requestId"].as_str() else {
                continue;
            };
            match event["method"].as_str() {
                Some("Network.requestWillBeSent") => {
                    self.cdp.requests.remove(request_id);
                    // Keep only the requests the caller is observing. A
                    // redirect replaces the previous request with the same ID.
                    let request = &params["request"];
                    if let Some(method) = request["method"].as_str()
                        && methods.contains(&method)
                        && request["url"].as_str().is_some_and(&url_matches)
                        && self.cdp.requests.len() < 4096
                    {
                        self.cdp.requests.insert(
                            request_id.to_owned(),
                            NetworkRequest {
                                method: method.to_owned(),
                                response_url: None,
                                request: if capture_request { json!({"headers": request["headers"], "postData": request["postData"]}) } else { Value::Null },
                            },
                        );
                    }
                }
                Some("Network.responseReceived") => {
                    let response = &params["response"];
                    if let Some(request) = self.cdp.requests.get_mut(request_id) {
                        let status = response["status"].as_u64().unwrap_or_default();
                        if status == 429 && response["url"].as_str().is_some_and(&url_matches) {
                            self.cdp.requests.remove(request_id);
                            restore_events(&mut self.cdp.events, events);
                            return Err(RateLimited.into());
                        }
                        if (200..300).contains(&status) {
                            request.response_url = response["url"].as_str().map(str::to_owned);
                        }
                    }
                }
                Some("Network.loadingFinished") => {
                    if let Some(request) = self.cdp.requests.remove(request_id)
                        && methods.contains(&request.method.as_str())
                        && let Some(url) = request.response_url.filter(|url| url_matches(url))
                        && let Ok(result) =
                            self.call("Network.getResponseBody", json!({"requestId": request_id}))
                        && let Some(body) = decode_json_body(&result)
                    {
                        if body["code"].as_u64() == Some(429)
                            || body["code"].as_str() == Some("429")
                        {
                            restore_events(&mut self.cdp.events, events);
                            return Err(RateLimited.into());
                        }
                        bodies.push((url, body, request.request));
                    }
                }
                Some("Network.loadingFailed") => {
                    self.cdp.requests.remove(request_id);
                }
                _ => {}
            }
        }
        Ok(bodies)
    }

    fn node_from_expression(&mut self, expression: &str) -> Result<u64> {
        self.node_and_marker_from_expression(expression)
            .map(|(node, _)| node)
    }

    fn node_and_marker_from_expression(&mut self, expression: &str) -> Result<(u64, String)> {
        let marker = format!("wordtts-node-{}", self.cdp.next_id);
        self.cdp.next_id += 1;
        let marker_json = serde_json::to_string(&marker)?;
        let script = format!(
            "(() => {{ const el = ({expression}); if (!el) return false; el.setAttribute('data-wordtts-node', {marker_json}); return true; }})()"
        );
        self.call(
            "Runtime.evaluate",
            json!({"expression": script, "returnByValue": true}),
        )?;
        let document = self.call("DOM.getDocument", json!({"depth": 0}))?;
        let root = document["root"]["nodeId"]
            .as_u64()
            .context("页面缺少文档节点")?;
        let selector = format!("[data-wordtts-node={marker}]");
        let node = self.call(
            "DOM.querySelector",
            json!({"nodeId": root, "selector": selector}),
        )?;
        node["nodeId"]
            .as_u64()
            .filter(|id| *id != 0)
            .map(|node| (node, marker))
            .context("页面控件不存在或不可操作")
    }

    fn node_center(&mut self, node: u64) -> Result<(f64, f64)> {
        let _ = self.call("DOM.scrollIntoViewIfNeeded", json!({"nodeId": node}));
        let started = Instant::now();
        let model = loop {
            self.check_control()?;
            match self.call("DOM.getBoxModel", json!({"nodeId": node})) {
                Ok(model) => break model,
                Err(error) => {
                    ensure!(started.elapsed() < Duration::from_secs(3), "{error}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        };
        let quad = model["model"]["content"]
            .as_array()
            .context("元素没有布局")?;
        ensure!(quad.len() == 8, "元素布局无效");
        let x = (quad[0].as_f64().context("布局坐标无效")?
            + quad[4].as_f64().context("布局坐标无效")?)
            / 2.0;
        let y = (quad[1].as_f64().context("布局坐标无效")?
            + quad[5].as_f64().context("布局坐标无效")?)
            / 2.0;
        Ok((x, y))
    }

    /// 只移动指针不点击；配图等悬浮才挂替换菜单的控件需要它。
    pub fn hover_expression(&mut self, expression: &str) -> Result<()> {
        let node = self.node_from_expression(expression)?;
        let (x, y) = self.node_center(node)?;
        self.dispatch_pointer_move(x, y, 0)?;
        self.paint_pointer(x, y, false);
        Ok(())
    }

    fn dispatch_pointer_move(&mut self, x: f64, y: f64, modifiers: u32) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": x, "y": y, "modifiers": modifiers}),
        )?;
        Ok(())
    }

    fn paint_pointer(&mut self, x: f64, y: f64, clicked: bool) {
        if let Some(feedback) = self.feedback.as_deref_mut() {
            feedback.point_at(self.cdp, self.session, x, y, clicked);
        }
    }

    fn press_pointer(&mut self, x: f64, y: f64) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1}),
        )?;
        // Complete a press already sent to the browser before honoring a stop.
        self.cdp.call(
            Some(self.session),
            "Input.dispatchMouseEvent",
            json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1}),
        )?;
        self.paint_pointer(x, y, true);
        Ok(())
    }
}

fn normalize_target_url(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

fn target_origin(url: &str) -> Option<&str> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    (!scheme.is_empty() && !authority.is_empty())
        .then(|| &url.trim()[..scheme.len() + 3 + authority.len()])
}

fn pick_page_target(targets: &[Value], url: &str, launched: bool) -> Option<String> {
    let expected = normalize_target_url(url);
    let pages: Vec<_> = targets
        .iter()
        .filter(|target| target["type"] == "page")
        .collect();
    if let Some(id) = pages.iter().find_map(|target| {
        let current = target["url"].as_str()?;
        (normalize_target_url(current) == expected)
            .then(|| target["targetId"].as_str().map(str::to_owned))
            .flatten()
    }) {
        return Some(id);
    }
    if launched && pages.len() == 1 {
        let current = pages[0]["url"].as_str().unwrap_or_default();
        let norm = normalize_target_url(current);
        let same_origin = target_origin(current)
            .zip(target_origin(url))
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right));
        if norm.is_empty()
            || norm == "about:blank"
            || norm == "chrome://newtab"
            || norm.starts_with(expected)
            || expected.starts_with(norm)
            || same_origin
        {
            return pages[0]["targetId"].as_str().map(str::to_owned);
        }
    }
    None
}

fn restore_events(target: &mut VecDeque<Value>, mut remaining: VecDeque<Value>) {
    remaining.append(target);
    while remaining.len() > MAX_NETWORK_EVENTS {
        remaining.pop_front();
    }
    *target = remaining;
}

fn decode_json_body(result: &Value) -> Option<Value> {
    let body = result["body"].as_str()?;
    if result["base64Encoded"].as_bool() == Some(true) {
        let bytes =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body).ok()?;
        serde_json::from_slice(&bytes).ok()
    } else {
        serde_json::from_str(body).ok()
    }
}

pub(crate) fn located_executable() -> Result<PathBuf> {
    browser_executable()
}

fn launch_browser(mut command: Command, profile: &Path, headless: bool) -> Result<BrowserProcess> {
    if !headless {
        #[cfg(target_os = "macos")]
        return macos_launcher::launch(&command);
    }
    let log = fs::File::create(profile.join("browser-stderr.log"))?;
    command.stdout(log.try_clone()?).stderr(log);
    BrowserProcess::spawn(command).context("无法启动外部浏览器")
}

fn browser_executable() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("WORDTTS_BROWSER_PATH").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return macos_app_executable(&path).context("浏览器应用包格式不支持");
        }
        ensure!(path.is_file(), "浏览器路径不存在：{}", path.display());
        return Ok(path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let roots = if cfg!(target_os = "macos") {
            vec![PathBuf::from(&home).join("Library/Caches/ms-playwright")]
        } else if cfg!(target_os = "windows") {
            vec![PathBuf::from(&home).join("AppData/Local/ms-playwright")]
        } else {
            vec![PathBuf::from(&home).join(".cache/ms-playwright")]
        };
        for root in roots {
            if let Ok(entries) = fs::read_dir(root) {
                let mut candidates = entries
                    .flatten()
                    .filter_map(|entry| {
                        let path = entry.path();
                        let executable = playwright_executable(&path)?;
                        path.file_name()?.to_str()?.strip_prefix("chromium-")?;
                        Some(executable)
                    })
                    .collect::<Vec<_>>();
                candidates.sort();
                if let Some(path) = candidates.pop() {
                    return Ok(path);
                }
            }
        }
    }
    for path in standard_browsers() {
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(anyhow!(
        "找不到 Chrome、Edge 或 Chromium；请设置 WORDTTS_BROWSER_PATH"
    ))
}

fn playwright_executable(directory: &Path) -> Option<PathBuf> {
    let candidates = if cfg!(target_os = "macos") {
        vec![
            directory.join("chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium"),
            directory.join("chrome-mac-x64/Chromium.app/Contents/MacOS/Chromium"),
            directory.join("chrome-mac/Chromium.app/Contents/MacOS/Chromium"),
        ]
    } else if cfg!(target_os = "windows") {
        vec![directory.join("chrome-win/chrome.exe")]
    } else {
        vec![directory.join("chrome-linux/chrome")]
    };
    candidates.into_iter().find(|path| path.is_file())
}

fn macos_app_executable(directory: &Path) -> Option<PathBuf> {
    let name = directory.file_name()?.to_str()?;
    let executable = if name == "Chromium.app" {
        "Chromium"
    } else if name == "Google Chrome.app" {
        "Google Chrome"
    } else if name == "Microsoft Edge.app" {
        "Microsoft Edge"
    } else {
        return None;
    };
    Some(directory.join("Contents/MacOS").join(executable))
}

fn standard_browsers() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        [
            "/Applications/Google Chrome.app",
            "/Applications/Microsoft Edge.app",
            "/Applications/Chromium.app",
        ]
        .into_iter()
        .filter_map(|path| macos_app_executable(Path::new(path)))
        .collect()
    } else if cfg!(target_os = "windows") {
        vec![
            PathBuf::from(std::env::var_os("PROGRAMFILES").unwrap_or_default())
                .join("Google/Chrome/Application/chrome.exe"),
            PathBuf::from(std::env::var_os("PROGRAMFILES(X86)").unwrap_or_default())
                .join("Google/Chrome/Application/chrome.exe"),
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
                .join("Google/Chrome/Application/chrome.exe"),
            PathBuf::from(std::env::var_os("PROGRAMFILES(X86)").unwrap_or_default())
                .join("Microsoft/Edge/Application/msedge.exe"),
            PathBuf::from(std::env::var_os("PROGRAMFILES").unwrap_or_default())
                .join("Microsoft/Edge/Application/msedge.exe"),
        ]
    } else {
        [
            "/usr/bin/google-chrome",
            "/usr/bin/microsoft-edge",
            "/usr/bin/chromium",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn waits_for_the_uncovered_control_before_dispatching_a_press() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut browser = Browser::open_headless(directory.path(), "about:blank")?;
        let mut page = browser.page();
        page.eval(r#"
            document.body.innerHTML = '<button id="next">下一步</button><div id="overlay" style="position:fixed;inset:0"></div>';
            window.clicks = [];
            document.querySelector('#overlay').onclick = () => clicks.push('overlay');
            setTimeout(() => {
                const original = document.querySelector('#next');
                const replacement = original.cloneNode(true);
                replacement.onclick = () => clicks.push('next');
                original.replaceWith(replacement);
                document.querySelector('#overlay').remove();
            }, 400);
        "#)?;
        let mut boundaries = 0;
        page.click_with_boundary(&text_control("下一步")?, |page| {
            assert_eq!(page.eval("!document.querySelector('#overlay')")?, true);
            assert_eq!(page.eval("clicks")?, json!([]));
            boundaries += 1;
            Ok(())
        })?;
        assert_eq!(boundaries, 1);
        assert_eq!(page.eval("clicks")?, json!(["next"]));
        browser.close()
    }

    #[test]
    fn browser_endpoint_wait_handles_slow_start_and_early_exit() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let path = profile.path().join("DevToolsActivePort");
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            fs::write(path, "12345\n/devtools/browser/test\n")
        });
        let endpoint = wait_for_endpoint(profile.path(), Duration::from_secs(2), || true)?;
        writer.join().expect("测试线程异常")?;
        assert_eq!(endpoint, "ws://127.0.0.1:12345/devtools/browser/test");

        let missing = tempfile::tempdir()?;
        let error = wait_for_endpoint(missing.path(), Duration::from_secs(2), || false)
            .expect_err("浏览器退出时不应继续等待");
        assert!(error.to_string().contains("进程"));
        Ok(())
    }

    #[test]
    fn pick_page_target_reuses_normalized_or_initial_launched_tab() {
        let targets = vec![
            json!({"type": "page", "targetId": "t1", "url": "https://peiyin.xunfei.cn/make/"}),
        ];
        assert_eq!(
            pick_page_target(&targets, "https://peiyin.xunfei.cn/make", false).as_deref(),
            Some("t1")
        );
        let blank = vec![json!({"type": "page", "targetId": "t2", "url": "about:blank"})];
        assert_eq!(
            pick_page_target(&blank, "https://peiyin.xunfei.cn/make", true).as_deref(),
            Some("t2")
        );
        assert_eq!(
            pick_page_target(&blank, "https://peiyin.xunfei.cn/make", false),
            None
        );
    }

    #[test]
    fn restore_events_preserves_unprocessed_fifo_order() {
        let mut target = VecDeque::from([json!({"seq": 3})]);
        let remaining = VecDeque::from([json!({"seq": 1}), json!({"seq": 2})]);
        restore_events(&mut target, remaining);
        assert_eq!(
            target.into_iter().collect::<Vec<_>>(),
            vec![json!({"seq": 1}), json!({"seq": 2}), json!({"seq": 3})]
        );
    }

    fn page_server() -> Result<(
        String,
        std::sync::mpsc::Sender<()>,
        thread::JoinHandle<Result<()>>,
    )> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = std::sync::mpsc::channel();
        let server = thread::spawn(move || -> Result<()> {
            while stopped.try_recv().is_err() {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(COMMAND_TIMEOUT))?;
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request);
                let body = r#"<!doctype html><html><body>WordTTS reclaim</body></html>"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
            Ok(())
        });
        Ok((format!("http://{address}/"), stop, server))
    }

    fn stop_page_server(
        stop: std::sync::mpsc::Sender<()>,
        server: thread::JoinHandle<Result<()>>,
    ) -> Result<()> {
        let _ = stop.send(());
        server.join().map_err(|_| anyhow!("页面服务线程异常"))?
    }

    #[test]
    fn failed_launcher_keeps_no_process_registration() {
        let _guard = lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let command = Command::new("wordtts-missing-browser-fixture");
        let error = BrowserProcess::spawn(command)
            .err()
            .expect("缺失的可执行文件应启动失败");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn reclaim_stops_a_browser_started_by_this_process() -> Result<()> {
        let _guard = lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (url, stop, server) = page_server()?;
        #[cfg(target_os = "macos")]
        let modes = [true, false];
        #[cfg(not(target_os = "macos"))]
        let modes = [true];
        for headless in modes {
            let directory = tempfile::tempdir()?;
            let mut browser = Browser::open_with_mode(directory.path(), &url, headless)?;
            let mut process = browser.process.take().context("缺少浏览器进程")?;
            ensure!(!process.wait_for_exit(Duration::ZERO)?, "浏览器应仍在运行");
            let started = Instant::now();
            reclaim(Duration::from_secs(3));
            ensure!(started.elapsed() < Duration::from_secs(5), "回收超时");
            ensure!(
                process.wait_for_exit(Duration::ZERO)?,
                "本服务启动的浏览器应被结束，headless={headless}"
            );
        }
        stop_page_server(stop, server)
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn reclaim_keeps_a_browser_this_process_did_not_start() -> Result<()> {
        let _guard = lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (url, stop, server) = page_server()?;
        let directory = tempfile::tempdir()?;
        let profile = directory.path().join("external");
        fs::create_dir_all(&profile)?;
        let mut external = Command::new(browser_executable()?)
            .arg("--headless=new")
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-backgrounding-occluded-windows")
            .arg("--use-mock-keychain")
            .arg("--window-size=1280,900")
            .arg(&url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let port_file = profile.join("DevToolsActivePort");
        let started = Instant::now();
        while !port_file.is_file() {
            ensure!(
                started.elapsed() < Duration::from_secs(20),
                "外部浏览器未就绪"
            );
            thread::sleep(WAIT_INTERVAL);
        }
        let mut attached = Browser::open(&profile, &url)?;
        ensure!(attached.process.is_none(), "附着外部浏览器时不应登记子进程");
        reclaim(Duration::from_secs(2));
        ensure!(
            external.try_wait()?.is_none(),
            "不应结束不是本服务启动的浏览器"
        );
        attached.close()?;
        ensure!(external.try_wait()?.is_none(), "结束控制只应释放附着会话");
        let _ = external.kill();
        let _ = external.wait();
        stop_page_server(stop, server)
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn drives_visible_browser_through_cdp() -> Result<()> {
        let _guard = lifecycle::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = std::sync::mpsc::channel();
        let server = thread::spawn(move || -> Result<()> {
            while stopped.try_recv().is_err() {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(COMMAND_TIMEOUT))?;
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request);
                let body = r#"<!doctype html><html><head><title>WordTTS 录入验收</title></head><body>
<input id="title"><input id="audio" type="file"><button id="save">保存</button>
<script>
document.querySelector('#save').addEventListener('click', event => {
    window.lastClick = [event.clientX, event.clientY];
    document.body.append(document.createTextNode(document.querySelector('#title').value));
});
</script></body></html>"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            Ok(())
        });
        let directory = tempfile::tempdir()?;
        let url = format!("http://{address}/");
        let file = directory.path().join("upload-fixture.mp3");
        fs::write(&file, [])?;
        let mut browser = Browser::open(&directory.path().join("browser"), &url)?;
        const FEEDBACK: &str = r#"['pointer', 'outline'].map(name => {
    const node = document.querySelector('[data-wordtts-' + name + ']');
    return node ? getComputedStyle(node).display : 'absent';
})"#;
        {
            let mut page = browser.page();
            for _ in 0..5 {
                page.navigate(&url)?;
                if let Err(error) = page.wait_for_selector("#title") {
                    anyhow::bail!(
                        "{error}; 页面内容：{}",
                        page.eval(
                            "document.body?.innerText || document.documentElement?.outerHTML || ''"
                        )?
                    );
                }
            }
            assert_eq!(page.eval(FEEDBACK)?, json!(["absent", "absent"]));
            page.set_control_feedback(true);
            assert_eq!(page.eval(FEEDBACK)?, json!(["absent", "absent"]));
            page.fill("#title", "WordTTS CDP")?;
            page.set_files_expression(
                "document.getElementById('audio')",
                std::slice::from_ref(&file),
            )?;
            assert_eq!(
                page.eval("document.getElementById('audio').files[0].name")?,
                "upload-fixture.mp3"
            );
            page.click_expression("document.getElementById('save')")?;
            if let Err(error) = page.wait_for_text_timeout("WordTTS CDP", COMMAND_TIMEOUT) {
                anyhow::bail!(
                    "{error}; value={:?}; body={}",
                    page.eval("document.getElementById('title')?.value")?,
                    page.eval("document.body.innerText")?
                );
            }
            assert_eq!(page.eval(FEEDBACK)?, json!(["block", "absent"]));
            assert_eq!(
                page.eval(
                    r#"(() => {
    const pointer = document.querySelector('[data-wordtts-pointer]');
    const rect = pointer.getBoundingClientRect();
    const hotspot = [rect.x + 10, rect.y + 10];
    return hotspot.every((value, index) => Math.abs(value - lastClick[index]) < 1);
})()"#
                )?,
                true
            );
            page.set_control_feedback(false);
            assert_eq!(page.eval(FEEDBACK)?, json!(["none", "absent"]));
            page.fill("#title", "WordTTS login handoff")?;
            assert_eq!(page.eval(FEEDBACK)?, json!(["none", "absent"]));
        }
        browser.close()?;
        stop.send(()).context("无法停止测试页面服务")?;
        server.join().map_err(|_| anyhow!("测试页面线程异常"))??;
        Ok(())
    }
}
