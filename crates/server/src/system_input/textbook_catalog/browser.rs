//! 可见浏览器分页读取：只导航、点击渲染出的下一页并观察平台发出的 GET
//! 列表响应；登录失效时重载页面等待用户重新登录。
//!
//! 教材目录与模板目录共用本模块的列表分页收集器。调用方以 `ListRoute`
//! 描述自己的列表接口与重新载入方式，分页状态机、翻页控件和响应整理
//! 只有一套实现。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tungstenite::http::Uri;

use crate::browser::Page;
use crate::system_input::auth::requires_login;

const TEXTBOOK_PAGE_PATH: &str = "/admin-api/system/textbook/page";
const TITLE_PAGE_PATH: &str = "/admin-api/system/text/page";
const MAX_RECOVERIES: u32 = 3;
const MAX_PAGES: usize = 1_000;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const TEXTBOOK_SHELL: Shell<'static> = Shell {
    route: "#/textbook",
    markers: &["教材列表", "添加教材"],
    title: "教材管理列表",
};

const TITLE_SHELL: Shell<'static> = Shell {
    route: "#/resource/text",
    markers: &["课文管理", "新增课文", "课文列表"],
    title: "课文管理列表",
};

pub(super) fn collect_rows(
    page: &mut Page<'_>,
    page_url: &str,
    api_origin: &str,
    login_timeout: Duration,
    response_timeout: Duration,
) -> Result<Vec<Value>> {
    reopen_textbook(page, page_url, login_timeout)?;
    let mut collection = ListCollection::new(
        TextbookList,
        api_origin,
        page_url,
        login_timeout,
        Relogin::Allowed,
    )?;
    collection.wait_for_first_page(page)?;
    collection.collect(page, response_timeout)
}

pub(super) fn collect_titles(
    page: &mut Page<'_>,
    page_url: &str,
    api_origin: &str,
    response_timeout: Duration,
) -> Result<Vec<Value>> {
    super::super::pacing::before_read(page)?;
    page.navigate(page_url)?;
    wait_for_shell(page, page_url, &TITLE_SHELL, response_timeout)?;
    let mut collection = ListCollection::new(
        PublishedTitleList,
        api_origin,
        page_url,
        response_timeout,
        Relogin::Allowed,
    )?;
    collection.wait_for_first_page(page)?;
    collection.collect(page, response_timeout)
}

/// 可见页面的稳定特征：路由前缀加任意一个特征文案。
pub(crate) struct Shell<'a> {
    pub(crate) route: &'a str,
    pub(crate) markers: &'a [&'a str],
    pub(crate) title: &'a str,
}

/// 重新加载当前页面，让平台在已启用网络观察之后重新发出列表请求。
///
/// `Browser::open` 会先按启动参数打开页面再连接调试端口，首次列表响应
/// 早于观察开始；同地址再导航又不会真正刷新，所以必须显式重载。
pub(crate) fn reload_and_wait(
    page: &mut Page<'_>,
    page_url: &str,
    shell: &Shell<'_>,
    login_timeout: Duration,
) -> Result<()> {
    page.set_control_feedback(false);
    super::super::pacing::before_read(page)?;
    page.call("Page.reload", json!({"ignoreCache": true}))?;
    wait_for_shell(page, page_url, shell, login_timeout)
}

fn reopen_textbook(page: &mut Page<'_>, page_url: &str, login_timeout: Duration) -> Result<()> {
    reload_and_wait(page, page_url, &TEXTBOOK_SHELL, login_timeout)
}

fn wait_for_shell(
    page: &mut Page<'_>,
    page_url: &str,
    shell: &Shell<'_>,
    login_timeout: Duration,
) -> Result<()> {
    let started = Instant::now();
    let mut last_navigation = started;
    let mut login_notice = false;
    loop {
        page.check_control()?;
        let (route, body) = page_state(page)?;
        let login = requires_login(&route, &body);
        let on_shell = route.starts_with(shell.route);
        if !login && on_shell && shell.markers.iter().any(|marker| body.contains(*marker)) {
            page.set_control_feedback(true);
            return Ok(());
        }
        if login {
            page.set_control_feedback(false);
            if !login_notice {
                eprintln!("请在打开的浏览器中完成乐学平台登录，程序会继续等待。");
                login_notice = true;
            }
        } else if !on_shell && last_navigation.elapsed() >= Duration::from_secs(2) {
            page.navigate(page_url)?;
            last_navigation = Instant::now();
        }
        ensure!(
            started.elapsed() < login_timeout,
            "等待登录/{}页面超时；未读取目录数据。",
            shell.title
        );
        thread::sleep(Duration::from_millis(200));
    }
}

fn page_shows_login(page: &mut Page<'_>) -> Result<bool> {
    let (route, body) = page_state(page)?;
    let login = requires_login(&route, &body);
    if login {
        page.set_control_feedback(false);
    }
    Ok(login)
}

fn page_state(page: &mut Page<'_>) -> Result<(String, String)> {
    let state = page.eval("[location.hash, document.body?.innerText || '']")?;
    serde_json::from_value(state).context("无法读取页面状态")
}

/// 同源接口地址；不属于平台接口的响应不参与观察。
pub(crate) fn api_uri(url: &str, api_origin: &Uri) -> Option<Uri> {
    let uri: Uri = url.parse().ok()?;
    same_origin(&uri, api_origin).then_some(uri)
}

/// 一个目录的列表接口识别与重载方式；`active` 用于无法从路径区分
/// 列表时归属到当前打开的列表。
pub(crate) trait ListRoute: Copy + Eq {
    fn observes(url: &str, api_origin: &Uri) -> bool;
    fn route(url: &str, api_origin: &Uri, active: Self) -> Option<Self>;
    fn label(self) -> &'static str;
    fn reopen(page: &mut Page<'_>, page_url: &str, login_timeout: Duration) -> Result<()>;

    fn requires_exact_total(self) -> bool {
        false
    }
}

/// 登录失效后是否允许重载页面重新登录。列表依赖页签状态时重载会丢失
/// 当前页签，直接失败让用户重试同步。
#[derive(Clone, Copy)]
pub(crate) enum Relogin {
    Allowed,
    Denied,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TextbookList;

impl ListRoute for TextbookList {
    fn observes(url: &str, api_origin: &Uri) -> bool {
        is_catalog_url(url, api_origin)
    }

    fn route(url: &str, api_origin: &Uri, _active: Self) -> Option<Self> {
        is_catalog_url(url, api_origin).then_some(Self)
    }

    fn label(self) -> &'static str {
        "教材列表"
    }

    fn reopen(page: &mut Page<'_>, page_url: &str, login_timeout: Duration) -> Result<()> {
        reopen_textbook(page, page_url, login_timeout)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct PublishedTitleList;

impl ListRoute for PublishedTitleList {
    fn observes(url: &str, api_origin: &Uri) -> bool {
        api_uri(url, api_origin).is_some_and(|uri| uri.path() == TITLE_PAGE_PATH)
    }

    fn route(url: &str, api_origin: &Uri, _active: Self) -> Option<Self> {
        Self::observes(url, api_origin).then_some(Self)
    }

    fn label(self) -> &'static str {
        "乐学课名列表"
    }

    fn reopen(page: &mut Page<'_>, page_url: &str, login_timeout: Duration) -> Result<()> {
        reload_and_wait(page, page_url, &TITLE_SHELL, login_timeout)
    }

    fn requires_exact_total(self) -> bool {
        true
    }
}

/// 单个列表的分页状态机：每页只有在观察到平台自己发出的新响应后才计入。
pub(crate) struct ListCollection<K> {
    kind: K,
    api_origin: Uri,
    page_url: String,
    first_page_timeout: Duration,
    relogin: Relogin,
    pages: BTreeMap<i64, Vec<Value>>,
    versions: HashMap<i64, u32>,
    total: Option<u64>,
    expected: i64,
    visited: BTreeSet<i64>,
    current: i64,
    recoveries: u32,
}

impl<K: ListRoute> ListCollection<K> {
    pub(crate) fn new(
        kind: K,
        api_origin: &str,
        page_url: &str,
        first_page_timeout: Duration,
        relogin: Relogin,
    ) -> Result<Self> {
        Ok(Self {
            kind,
            api_origin: api_origin.parse().context("列表接口地址无效")?,
            page_url: page_url.to_owned(),
            first_page_timeout,
            relogin,
            pages: BTreeMap::new(),
            versions: HashMap::new(),
            total: None,
            expected: 1,
            visited: BTreeSet::from([1]),
            current: 1,
            recoveries: 0,
        })
    }

    fn reset(&mut self) {
        self.pages.clear();
        self.versions.clear();
        self.total = None;
        self.expected = 1;
        self.visited = BTreeSet::from([1]);
        self.current = 1;
    }

    fn received(&self) -> usize {
        self.visited
            .iter()
            .filter_map(|page| self.pages.get(page))
            .map(Vec::len)
            .sum()
    }

    fn drain(&mut self, page: &mut Page<'_>) -> Result<Option<String>> {
        page.check_control()?;
        let mut auth = None;
        let origin = &self.api_origin;
        for (url, body) in page.observed_json(&["GET"], |url| K::observes(url, origin))? {
            if K::route(&url, origin, self.kind) != Some(self.kind) {
                continue;
            }
            let Ok(uri) = url.parse::<Uri>() else {
                continue;
            };
            if let Some(message) = auth_error_message(&body) {
                auth.get_or_insert(message);
                continue;
            }
            let rows = page_rows(&body);
            if !rows.is_page {
                continue;
            }
            if self.kind.requires_exact_total() {
                let total = rows.total.context("乐学课名列表没有返回总条数")?;
                ensure!(
                    self.total.is_none_or(|accepted| accepted == total),
                    "乐学课名列表在分页期间发生了变化"
                );
                ensure!(
                    json_int(&body["code"]).is_none_or(|code| matches!(code, 0 | 200)),
                    "乐学课名接口返回异常"
                );
            }
            if let Some(total) = rows.total {
                self.total.get_or_insert(total);
            }
            let number = page_number(&uri, &body, self.expected);
            *self.versions.entry(number).or_default() += 1;
            self.pages.insert(number, rows.rows);
        }
        Ok(auth)
    }

    fn restart(&mut self, page: &mut Page<'_>) -> Result<()> {
        page.set_control_feedback(false);
        if let Relogin::Denied = self.relogin {
            bail!(
                "{}同步期间登录状态已失效，请在打开的浏览器窗口登录后重试。",
                self.kind.label()
            );
        }
        self.recoveries += 1;
        ensure!(
            self.recoveries <= MAX_RECOVERIES,
            "{}读取期间登录状态反复失效，请在打开的浏览器窗口完成登录后重试同步。",
            self.kind.label()
        );
        self.reset();
        K::reopen(page, &self.page_url, self.first_page_timeout)
    }

    /// 先拿到第一页列表响应再翻页：登录过期时给用户留出重新登录的
    /// 时间，和翻页中的恢复共用同一个登录等待窗口。
    pub(crate) fn wait_for_first_page(&mut self, page: &mut Page<'_>) -> Result<()> {
        let deadline = Instant::now() + self.first_page_timeout;
        loop {
            if self.drain(page)?.is_some() {
                self.restart(page)?;
                continue;
            }
            if self.pages.contains_key(&1) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                if page_shows_login(page)? {
                    bail!("平台登录状态已失效，请在打开的浏览器窗口登录后重试同步。");
                }
                bail!("等待{}接口响应超时，未读取目录数据。", self.kind.label());
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    pub(crate) fn collect(
        mut self,
        page: &mut Page<'_>,
        response_timeout: Duration,
    ) -> Result<Vec<Value>> {
        'collect: loop {
            if self.drain(page)?.is_some() {
                self.restart(page)?;
                continue;
            }
            let received = self.received();
            if self.total.is_some_and(|total| received as u64 >= total) {
                break;
            }
            let deadline = Instant::now() + CONTROL_TIMEOUT;
            loop {
                page.check_control()?;
                match next_control_state(page)? {
                    NextControl::Enabled => break,
                    NextControl::Disabled => {
                        if self.total.is_none() {
                            break 'collect;
                        }
                    }
                    NextControl::Missing => {}
                }
                if Instant::now() >= deadline {
                    if let Some(total) = self.total {
                        bail!(
                            "{}只读取到 {received} / {total} 条，无法继续翻页，请重试同步。",
                            self.kind.label()
                        );
                    }
                    bail!(
                        "{}缺少总数和分页控件，无法确认数据是否完整。",
                        self.kind.label()
                    );
                }
                thread::sleep(POLL_INTERVAL);
            }
            ensure!(
                self.visited.len() < MAX_PAGES,
                "{}超过 {MAX_PAGES} 页，未能完整同步。",
                self.kind.label()
            );
            let target = self.current + 1;
            let before = self.versions.get(&target).copied().unwrap_or(0);
            self.expected = target;
            click_next_control(page, self.kind.label())?;
            let deadline = Instant::now() + response_timeout;
            let mut restarted = false;
            loop {
                if self.drain(page)?.is_some() {
                    self.restart(page)?;
                    restarted = true;
                    break;
                }
                if self.versions.get(&target).copied().unwrap_or(0) > before {
                    break;
                }
                if Instant::now() >= deadline {
                    if page_shows_login(page)? {
                        bail!("平台登录状态已失效，请在打开的浏览器窗口登录后重试同步。");
                    }
                    bail!(
                        "等待{}第 {target} 页响应超时，未保存不完整数据。",
                        self.kind.label()
                    );
                }
                thread::sleep(POLL_INTERVAL);
            }
            if restarted {
                continue 'collect;
            }
            self.visited.insert(target);
            self.current = target;
        }

        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for page_no in &self.visited {
            for row in self.pages.get(page_no).into_iter().flatten() {
                let fingerprint = serde_json::to_string(row)?;
                if seen.insert(fingerprint) {
                    rows.push(row.clone());
                }
            }
        }
        if let Some(total) = self.total {
            let read = rows.len() as u64;
            ensure!(
                if self.kind.requires_exact_total() {
                    read == total
                } else {
                    read >= total
                },
                "{}去重后读取到 {} / {total} 条，未保存不完整数据。",
                self.kind.label(),
                rows.len()
            );
        }
        Ok(rows)
    }
}

pub(super) fn is_catalog_url(url: &str, api_origin: &Uri) -> bool {
    url.parse::<Uri>()
        .is_ok_and(|url| url.path() == TEXTBOOK_PAGE_PATH && same_origin(&url, api_origin))
}

pub(super) fn same_origin(left: &Uri, right: &Uri) -> bool {
    left.scheme() == right.scheme()
        && left
            .authority()
            .zip(right.authority())
            .is_some_and(|(left, right)| left.as_str().eq_ignore_ascii_case(right.as_str()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::system_input) enum NextControl {
    Missing,
    Disabled,
    Enabled,
}

const NEXT_CONTROL_SELECTORS: &str = r#"["button.btn-next", ".el-pagination button[aria-label*='下一页']", ".el-pagination button[title*='下一页']", ".arrow-right"]"#;

const NEXT_CONTROL_SCRIPT: &str = r#"(() => {
    const selectors = //SELECTORS//;
    const visible = (element) => {
        if (!element) return false;
        const style = window.getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
    };
    const disabled = (element) => {
        if (!element) return true;
        if (element.disabled === true) return true;
        const classes = String(element.className || '').split(/\s+/);
        if (classes.includes('is-disabled') || classes.includes('disabled') || classes.includes('no-change')) return true;
        return String(element.getAttribute('aria-disabled')).toLowerCase() === 'true';
    };
    let button = null;
    for (const selector of selectors) {
        button = Array.from(document.querySelectorAll(selector)).find(visible) || null;
        if (button) break;
    }
    if (!button) return null;
    const target = button.classList.contains('arrow-right') ? (button.parentElement || button) : button;
    //RESULT//
})()"#;

fn next_control_script(result: &str) -> String {
    NEXT_CONTROL_SCRIPT
        .replace("//SELECTORS//", NEXT_CONTROL_SELECTORS)
        .replace("//RESULT//", result)
}

pub(in crate::system_input) fn next_control_state(page: &mut Page<'_>) -> Result<NextControl> {
    let script = next_control_script(
        "return disabled(button) || disabled(target) ? 'disabled' : 'enabled';",
    );
    Ok(match page.eval(&script)?.as_str() {
        Some("enabled") => NextControl::Enabled,
        Some("disabled") => NextControl::Disabled,
        _ => NextControl::Missing,
    })
}

pub(in crate::system_input) fn click_next_control(page: &mut Page<'_>, label: &str) -> Result<()> {
    let script = next_control_script("return target;");
    super::super::pacing::before_read(page)?;
    page.click_expression(&script)
        .with_context(|| format!("无法点击{label}下一页"))
}

pub(super) struct PageRows {
    pub(super) rows: Vec<Value>,
    pub(super) total: Option<u64>,
    pub(super) is_page: bool,
}

pub(super) fn page_rows(body: &Value) -> PageRows {
    let source = body
        .get("data")
        .filter(|data| data.is_object())
        .unwrap_or(body);
    if let Some(data) = source.as_object() {
        let total = ["total", "totalCount", "count"]
            .iter()
            .find_map(|key| data.get(*key))
            .and_then(safe_uint);
        for key in ["list", "records", "rows", "items", "data"] {
            if let Some(rows) = data.get(key).and_then(Value::as_array) {
                return PageRows {
                    rows: rows.iter().filter(|row| row.is_object()).cloned().collect(),
                    total,
                    is_page: true,
                };
            }
        }
        return PageRows {
            rows: Vec::new(),
            total,
            is_page: total == Some(0),
        };
    }
    if let Some(rows) = source.as_array() {
        return PageRows {
            rows: rows.iter().filter(|row| row.is_object()).cloned().collect(),
            total: None,
            is_page: true,
        };
    }
    PageRows {
        rows: Vec::new(),
        total: None,
        is_page: false,
    }
}

pub(super) fn page_number(uri: &Uri, body: &Value, expected: i64) -> i64 {
    query_int(uri, &["pageNo", "page"])
        .or_else(|| json_int(&body["data"]["pageNo"]))
        .unwrap_or(expected)
}

fn query_int(uri: &Uri, keys: &[&str]) -> Option<i64> {
    let query = uri.query()?;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| {
            if keys.contains(&key) {
                value.trim().parse().ok()
            } else {
                None
            }
        })
}

pub(super) fn auth_error_message(body: &Value) -> Option<String> {
    let code = json_int(&body["code"]);
    let message = ["msg", "message", "error"]
        .iter()
        .find_map(|key| body.get(*key).map(|value| text_limit(value, 256)))
        .unwrap_or_default();
    if matches!(code, Some(401 | 403)) || message.contains("登录") {
        return Some(if message.is_empty() {
            "账号未登录".to_owned()
        } else {
            message
        });
    }
    None
}

fn text_limit(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => String::new(),
    };
    text.chars().take(limit).collect()
}

fn safe_uint(value: &Value) -> Option<u64> {
    json_int(value)
        .filter(|number| *number >= 0)
        .map(|number| number as u64)
}

fn json_int(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    if let Some(number) = value.as_u64() {
        return i64::try_from(number).ok();
    }
    if let Some(number) = value.as_f64() {
        let integral = number.is_finite()
            && number.fract() == 0.0
            && number >= i64::MIN as f64
            && number <= i64::MAX as f64;
        return integral.then_some(number as i64);
    }
    value.as_str().and_then(|text| text.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_control_script_returns_null_when_button_is_missing() {
        let click_script = next_control_script("return target;");
        assert!(click_script.contains("if (!button) return null;"));
        assert!(!click_script.contains("return 'missing'"));
    }
}
