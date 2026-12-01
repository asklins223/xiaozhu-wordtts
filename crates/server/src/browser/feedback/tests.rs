use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{Sender, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use anyhow::bail;
use serde_json::{Value, json};

use super::super::{Browser, COMMAND_TIMEOUT, Page};
use super::{PagePointer, PointerHost};

struct MockCdp {
    calls: Vec<(String, Value)>,
    fail_method: Option<&'static str>,
    eval_results: VecDeque<Value>,
}

impl Default for MockCdp {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            fail_method: None,
            eval_results: VecDeque::new(),
        }
    }
}

impl MockCdp {
    fn count(&self, method: &str) -> usize {
        self.calls.iter().filter(|(name, _)| name == method).count()
    }

    fn last_expression(&self) -> Option<&str> {
        self.calls
            .iter()
            .rev()
            .find(|(name, _)| name == "Runtime.evaluate")
            .and_then(|(_, params)| params["expression"].as_str())
    }

    fn add_script_source(&self) -> String {
        self.calls
            .iter()
            .find(|(name, _)| name == "Page.addScriptToEvaluateOnNewDocument")
            .and_then(|(_, params)| params["source"].as_str())
            .expect("没有注册指针脚本")
            .to_owned()
    }
}

impl PointerHost for MockCdp {
    fn cdp(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.calls.push((method.to_owned(), params));
        if self.fail_method.is_some_and(|failed| failed == method) {
            bail!("模拟 CDP 断开：{method}");
        }
        Ok(match method {
            "Page.addScriptToEvaluateOnNewDocument" => json!({"identifier": "script-1"}),
            "Runtime.evaluate" => {
                let value = self.eval_results.pop_front().unwrap_or_else(|| json!(true));
                json!({"result": {"value": value}})
            }
            _ => json!({}),
        })
    }
}

#[test]
fn installs_a_hidden_isolated_pointer_with_the_blue_arrow() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.script.is_some() && !pointer.degraded);
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);

    let source = host.add_script_source();
    assert!(
        source.contains("attachShadow({ mode: 'closed' })"),
        "必须使用 closed shadow root 隔离样式：{source}"
    );
    assert!(source.contains("pointer-events: none !important"));
    assert!(source.contains("display: none !important"), "默认隐藏");
    assert!(source.contains("data-wordtts-pointer"));
    assert!(source.contains("#096AFF"), "箭头是规范亮蓝");
    assert!(source.contains("#F8FBFF"), "近白描边");
    assert!(
        !source.contains("0fc5d9") && !source.contains("186773"),
        "不得沿用旧青色"
    );
    assert!(!source.contains("window."), "不得挂页面全局");
    assert!(
        source.contains("data-wordtts-outline"),
        "同一脚本创建页面边缘光"
    );
    assert!(source.contains("box-shadow: inset"), "边缘光贴边用内阴影");
    assert!(
        source.contains("pointer-events: none; box-shadow"),
        "边缘光内层不会重置为可命中"
    );
    assert!(source.contains("z-index: 2147483646"), "边缘光在指针之下");
    assert!(
        source.contains("width: 30px") && source.contains("height: 34px"),
        "指针宿主四周留出柔光边距"
    );
    assert!(source.contains("left: 6px"), "箭头在宿主内偏移 6px");
}

#[test]
fn moves_the_tip_to_exact_coordinates_and_reuses_the_script() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.move_to(&mut host, 120.0, 80.5, false));
    let expression = host.last_expression().expect("定位脚本");
    assert!(
        expression.contains("translate3d(114px, 74.5px, 0)"),
        "宿主偏移 6px 后尖端仍落在 (120, 80.5)：{expression}"
    );
    assert!(expression.contains("display', 'block'"));
    assert!(pointer.move_to(&mut host, 0.0, 0.0, false));
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);
}

#[test]
fn ignores_non_finite_coordinates_without_touching_cdp() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(!pointer.move_to(&mut host, f64::NAN, 1.0, false));
    assert!(!pointer.move_to(&mut host, f64::INFINITY, 1.0, false));
    assert!(host.calls.is_empty(), "非法坐标不发起任何 CDP 调用");
    assert!(pointer.script.is_none() && !pointer.degraded);
}

#[test]
fn never_sends_input_focus_or_page_interaction_events() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.move_to(&mut host, 30.0, 40.0, false));
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.hide(&mut host));
    assert!(pointer.hide(&mut host));
    pointer.remove(&mut host);
    for (method, params) in &host.calls {
        assert!(
            matches!(
                method.as_str(),
                "Page.addScriptToEvaluateOnNewDocument"
                    | "Page.removeScriptToEvaluateOnNewDocument"
                    | "Runtime.evaluate"
            ),
            "不允许的 CDP 方法：{method}"
        );
        let expression = params["expression"].as_str().unwrap_or_default();
        assert!(
            !expression.contains("dispatchEvent")
                && !expression.contains(".click(")
                && !expression.contains(".focus("),
            "指针脚本不得不触发页面交互：{expression}"
        );
    }
}

#[test]
fn replays_the_install_script_when_the_host_disappeared() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    host.eval_results.push_back(json!(false));
    host.eval_results.push_back(json!(true));
    host.eval_results.push_back(json!(true));
    assert!(pointer.move_to(&mut host, 12.0, 16.0, false));
    assert!(pointer.script.is_some() && !pointer.degraded);
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);
    assert_eq!(host.count("Runtime.evaluate"), 5);
    assert!(
        host.last_expression()
            .is_some_and(|expression| expression.contains("translate3d(6px, 10px, 0)"))
    );
}

#[test]
fn degrades_on_cdp_loss_and_stays_quiet() {
    let mut host = MockCdp {
        fail_method: Some("Page.addScriptToEvaluateOnNewDocument"),
        ..MockCdp::default()
    };
    let mut pointer = PagePointer::default();
    assert!(!pointer.show_outline(&mut host));
    assert!(pointer.degraded);

    let calls = host.calls.len();
    assert!(!pointer.move_to(&mut host, 10.0, 10.0, false));
    assert!(!pointer.hide(&mut host));
    assert_eq!(host.calls.len(), calls, "降级后不再尝试 CDP");

    pointer.remove(&mut host);
    assert!(pointer.script.is_none() && !pointer.degraded);
}

#[test]
fn degrades_when_the_first_render_call_fails_and_remove_still_cleans_up() {
    let mut host = MockCdp {
        fail_method: Some("Runtime.evaluate"),
        ..MockCdp::default()
    };
    let mut pointer = PagePointer::default();
    assert!(!pointer.show_outline(&mut host));
    assert!(pointer.degraded);
    pointer.remove(&mut host);
    assert!(pointer.script.is_none() && !pointer.degraded);
    assert_eq!(
        host.count("Page.removeScriptToEvaluateOnNewDocument"),
        1,
        "已登记的脚本仍会注销"
    );
}

#[test]
fn remove_unregisters_and_clears_state() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.move_to(&mut host, 10.0, 20.0, false));
    assert!(pointer.show_outline(&mut host));
    pointer.remove(&mut host);
    assert!(pointer.script.is_none() && !pointer.degraded);
    let removed = host
        .calls
        .iter()
        .find(|(method, _)| method == "Page.removeScriptToEvaluateOnNewDocument")
        .expect("应注销导航脚本");
    assert_eq!(removed.1["identifier"], "script-1");
    let cleanup = host.last_expression().expect("清理脚本");
    assert!(cleanup.contains("el.remove()"));
    assert!(cleanup.contains("'data-wordtts-outline'"), "一并清理边缘光");
    let calls = host.calls.len();
    pointer.remove(&mut host);
    assert_eq!(host.calls.len(), calls, "空闲时 remove 不再访问页面");
}

#[test]
fn toggles_the_page_edge_outline_and_auto_installs() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.script.is_some() && !pointer.degraded);
    let opened = host.last_expression().expect("打开边缘光");
    assert!(opened.contains("[data-wordtts-outline]"), "{opened}");
    assert!(opened.contains("display', 'block'"), "{opened}");

    assert!(pointer.hide(&mut host));
    let closed = host.last_expression().expect("关闭边缘光");
    assert!(closed.contains("display', 'none'"), "{closed}");
}

#[test]
fn hiding_before_install_does_not_register_a_script() {
    let mut host = MockCdp::default();
    let pointer = PagePointer::default();
    assert!(!pointer.hide(&mut host));
    assert!(host.calls.is_empty());
}

#[test]
fn hiding_the_pointer_also_hides_the_page_edge_outline() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));
    assert!(pointer.move_to(&mut host, 10.0, 12.0, true));
    assert!(pointer.hide(&mut host));
    let hidden = host.last_expression().expect("隐藏脚本");
    assert!(hidden.contains("[data-wordtts-outline]"), "{hidden}");
    assert!(hidden.contains("[data-wordtts-pointer]"), "{hidden}");
}

#[test]
fn replays_the_install_script_when_the_outline_host_disappeared() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 12.0, 16.0, false));
    host.eval_results.push_back(json!(false));
    host.eval_results.push_back(json!(true));
    host.eval_results.push_back(json!(true));
    assert!(pointer.show_outline(&mut host));
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);
    assert_eq!(host.count("Runtime.evaluate"), 5);
}

#[test]
fn hides_existing_marks_after_a_failed_render() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.show_outline(&mut host));

    host.fail_method = Some("Runtime.evaluate");
    assert!(!pointer.move_to(&mut host, 1.0, 1.0, false));
    assert!(pointer.degraded);
    host.fail_method = None;

    assert!(pointer.hide(&mut host));
    let calls = host.calls.len();
    assert!(!pointer.move_to(&mut host, 1.0, 1.0, false));
    assert_eq!(host.calls.len(), calls);
}

// ---- 本机夹具 + headless Chromium（默认忽略，仅本机回环） ----

const POINTER_ELEMENT: &str = "[data-wordtts-pointer]";
const OUTLINE_ELEMENT: &str = "[data-wordtts-outline]";

fn display_expression() -> String {
    format!("getComputedStyle(document.querySelector('{POINTER_ELEMENT}')).display")
}

fn outline_display_expression() -> String {
    format!("getComputedStyle(document.querySelector('{OUTLINE_ELEMENT}')).display")
}

fn transform_expression() -> String {
    format!("document.querySelector('{POINTER_ELEMENT}').style.transform")
}

fn computed_expression(selector: &str, property: &str) -> String {
    format!("getComputedStyle(document.querySelector('{selector}')).{property}")
}

fn hit_test_expression(x: u32, y: u32) -> String {
    format!("(document.elementFromPoint({x}, {y}) || {{}}).id || ''")
}

struct FixtureServer {
    address: SocketAddr,
    stop: Sender<()>,
    handle: thread::JoinHandle<()>,
}

impl FixtureServer {
    fn start() -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = channel::<()>();
        let handle = thread::spawn(move || {
            thread::scope(|scope| {
                while matches!(stopped.try_recv(), Err(TryRecvError::Empty)) {
                    let (stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    scope.spawn(move || serve_test_page(stream));
                }
            });
        });
        Ok(Self {
            address,
            stop,
            handle,
        })
    }

    fn first_url(&self) -> String {
        format!("http://{}/", self.address)
    }

    fn second_url(&self) -> String {
        format!("http://{}/second", self.address)
    }

    fn finish(self) {
        let _ = self.stop.send(());
        let _ = self.handle.join();
    }
}

fn serve_test_page(mut stream: std::net::TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buffer = [0_u8; 4096];
    let Ok(read) = stream.read(&mut buffer) else {
        return;
    };
    let request = String::from_utf8_lossy(&buffer[..read]);
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1));
    let (status, body) = match path {
        Some("/") => ("200 OK", page_html("first")),
        Some("/second") => ("200 OK", page_html("second")),
        _ => ("404 Not Found", String::new()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn page_html(title: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>{title}</title>
<style>html, body {{ margin: 0; height: 100%; background: #ffffff; }}
#target {{ position: fixed; left: 0; top: 0; width: 320px; height: 240px; background: #eef3ff; }}</style>
</head><body><div id="target">{title}</div></body></html>"#
    )
}

impl PointerHost for Page<'_> {
    fn cdp(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.call(method, params)
    }
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn draws_the_pointer_in_a_headless_local_fixture() -> anyhow::Result<()> {
    let server = FixtureServer::start()?;
    let first = server.first_url();
    let second = server.second_url();

    let _guard = super::super::lifecycle::TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let profile = tempfile::tempdir()?;
    let mut browser = Browser::open_headless(profile.path(), &first)?;
    {
        let mut page = browser.page();
        page.wait_for_text_timeout("first", COMMAND_TIMEOUT)?;
        let mut pointer = PagePointer::default();

        assert!(pointer.show_outline(&mut page));
        assert!(pointer.hide(&mut page));
        assert!(pointer.script.is_some() && !pointer.degraded);
        assert!(
            (page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}') !== null"
            ))? == true)
        );
        assert!(
            (page.eval(&format!(
                "document.querySelector('{OUTLINE_ELEMENT}') !== null"
            ))? == true)
        );
        assert_eq!(
            page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}').shadowRoot === null ? 'closed' : 'open'"
            ))?,
            "closed",
            "closed shadow root 隔离页面样式"
        );
        assert_eq!(
            page.eval(&format!(
                "document.querySelector('{OUTLINE_ELEMENT}').shadowRoot === null ? 'closed' : 'open'"
            ))?,
            "closed"
        );
        assert_eq!(
            page.eval(&computed_expression(POINTER_ELEMENT, "pointerEvents"))?,
            "none"
        );
        assert_eq!(
            page.eval(&computed_expression(OUTLINE_ELEMENT, "pointerEvents"))?,
            "none"
        );
        assert_eq!(page.eval(&display_expression())?, "none", "初始隐藏");
        assert_eq!(
            page.eval(&outline_display_expression())?,
            "none",
            "边缘光初始隐藏"
        );
        assert_eq!(
            page.eval(&computed_expression(OUTLINE_ELEMENT, "zIndex"))?,
            "2147483646",
            "边缘光在指针之下且低于最大值"
        );
        assert_eq!(
            page.eval(&computed_expression(POINTER_ELEMENT, "zIndex"))?,
            "2147483647"
        );
        assert_eq!(
            page.eval("(document.elementFromPoint(46, 86) || {}).id || ''")?,
            "target"
        );

        assert!(pointer.move_to(&mut page, 40.0, 80.0, false));
        assert!(
            page.eval(&transform_expression())? == "translate3d(34px, 74px, 0px)",
            "宿主偏移 6px 后尖端对准 (40, 80)"
        );
        assert_eq!(page.eval(&display_expression())?, "block");
        assert_eq!(
            page.eval(
                "(() => { const rect = document.querySelector('[data-wordtts-pointer]').getBoundingClientRect(); return Math.round(rect.width) + 'x' + Math.round(rect.height); })()"
            )?,
            "30x34",
            "宿主留出柔光边距，避免裁切指针光晕"
        );
        assert_eq!(
            page.eval("(document.elementFromPoint(46, 86) || {}).id || ''")?,
            "target",
            "指针自身不接收点击"
        );
        assert!((page.eval("typeof window.__wordttsPointer === 'undefined'")? == true));
        assert!((page.eval("typeof window.__wordtts === 'undefined'")? == true));

        assert!(pointer.show_outline(&mut page));
        assert_eq!(page.eval(&outline_display_expression())?, "block");
        assert_eq!(
            page.eval(&hit_test_expression(200, 10))?,
            "target",
            "页面边缘光鼠标穿透"
        );
        assert_eq!(
            page.eval(&hit_test_expression(160, 120))?,
            "target",
            "不遮挡正文的命中"
        );

        assert!(pointer.hide(&mut page), "登录阶段可隐藏");
        assert_eq!(page.eval(&display_expression())?, "none");
        assert_eq!(
            page.eval(&outline_display_expression())?,
            "none",
            "登录等待同时关闭边缘光"
        );
        assert!(pointer.move_to(&mut page, 40.0, 80.0, false));
        assert_eq!(page.eval(&display_expression())?, "block");
        assert_eq!(
            page.eval(&outline_display_expression())?,
            "none",
            "仅显示指针时边缘光保持隐藏"
        );

        assert!(pointer.show_outline(&mut page));
        let navigation = page.call("Page.navigate", json!({"url": second}))?;
        if let Err(error) = page.wait_for_text_timeout("second", COMMAND_TIMEOUT) {
            let actual = page.eval(
                "[location.href, document.readyState, document.title, document.body?.textContent]",
            )?;
            bail!("{error}，导航结果 {navigation}，页面 {actual}");
        }
        page.wait_for_selector(POINTER_ELEMENT)?;
        assert_eq!(
            page.eval(&display_expression())?,
            "none",
            "跨导航重建后指针保持隐藏"
        );
        assert_eq!(
            page.eval(&outline_display_expression())?,
            "none",
            "跨导航重建后边缘光保持隐藏"
        );
        assert!(pointer.move_to(&mut page, 24.0, 32.0, true));
        assert_eq!(page.eval(&outline_display_expression())?, "block");
        assert!(page.eval(&transform_expression())? == "translate3d(18px, 26px, 0px)");

        pointer.remove(&mut page);
        assert!(
            (page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}') === null"
            ))? == true)
        );
        assert!(
            (page.eval(&format!(
                "document.querySelector('{OUTLINE_ELEMENT}') === null"
            ))? == true)
        );
        page.navigate(&first)?;
        page.wait_for_text_timeout("first", COMMAND_TIMEOUT)?;
        assert!(
            (page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}') === null"
            ))? == true),
            "注销脚本后不再重建指针"
        );
        assert!(
            (page.eval(&format!(
                "document.querySelector('{OUTLINE_ELEMENT}') === null"
            ))? == true)
        );
    }
    browser.close()?;
    server.finish();
    Ok(())
}
