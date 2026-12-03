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
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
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
    assert!(!source.contains("data-wordtts-outline"));
    assert!(source.contains("width: 38px") && source.contains("height: 42px"));
    assert!(source.contains("left: 10px"));
}

#[test]
fn moves_the_tip_to_exact_coordinates_and_reuses_the_script() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
    assert!(pointer.move_to(&mut host, 120.0, 80.5));
    let expression = host.last_expression().expect("定位脚本");
    assert!(
        expression.contains("translate3d(110px, 70.5px, 0)"),
        "宿主偏移 10px 后尖端仍落在 (120, 80.5)：{expression}"
    );
    assert!(expression.contains("display', 'block'"));
    assert!(pointer.move_to(&mut host, 0.0, 0.0));
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);
}

#[test]
fn ignores_non_finite_coordinates_without_touching_cdp() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(!pointer.move_to(&mut host, f64::NAN, 1.0));
    assert!(!pointer.move_to(&mut host, f64::INFINITY, 1.0));
    assert!(host.calls.is_empty(), "非法坐标不发起任何 CDP 调用");
    assert!(pointer.script.is_none() && !pointer.degraded);
}

#[test]
fn never_sends_input_focus_or_page_interaction_events() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
    assert!(pointer.move_to(&mut host, 30.0, 40.0));
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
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
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
    host.eval_results.push_back(json!(false));
    host.eval_results.push_back(json!(true));
    host.eval_results.push_back(json!(true));
    assert!(pointer.move_to(&mut host, 12.0, 16.0));
    assert!(pointer.script.is_some() && !pointer.degraded);
    assert_eq!(host.count("Page.addScriptToEvaluateOnNewDocument"), 1);
    assert_eq!(host.count("Runtime.evaluate"), 5);
    assert!(
        host.last_expression()
            .is_some_and(|expression| expression.contains("translate3d(2px, 6px, 0)"))
    );
}

#[test]
fn degrades_on_cdp_loss_and_stays_quiet() {
    let mut host = MockCdp {
        fail_method: Some("Page.addScriptToEvaluateOnNewDocument"),
        ..MockCdp::default()
    };
    let mut pointer = PagePointer::default();
    assert!(!pointer.move_to(&mut host, 10.0, 10.0));
    assert!(pointer.degraded);

    let calls = host.calls.len();
    assert!(!pointer.move_to(&mut host, 10.0, 10.0));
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
    assert!(!pointer.move_to(&mut host, 10.0, 10.0));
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
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
    assert!(pointer.move_to(&mut host, 10.0, 20.0));
    assert!(pointer.move_to(&mut host, 10.0, 10.0));
    pointer.remove(&mut host);
    assert!(pointer.script.is_none() && !pointer.degraded);
    let removed = host
        .calls
        .iter()
        .find(|(method, _)| method == "Page.removeScriptToEvaluateOnNewDocument")
        .expect("应注销导航脚本");
    assert_eq!(removed.1["identifier"], "script-1");
    let cleanup = host.last_expression().expect("清理脚本");
    assert!(cleanup.contains("[data-wordtts-pointer]"));
    assert!(cleanup.contains("remove()"));
    let calls = host.calls.len();
    pointer.remove(&mut host);
    assert_eq!(host.calls.len(), calls, "空闲时 remove 不再访问页面");
}

#[test]
fn a_click_flashes_the_ring_and_handoff_resets_it() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 18.0, 24.0));
    assert!(!host.last_expression().unwrap().contains("wordttsClick"));
    assert!(pointer.click_at(&mut host, 18.0, 24.0));
    assert!(host.last_expression().unwrap().contains("wordttsClick"));
    assert!(pointer.hide(&mut host));
    assert!(
        host.last_expression()
            .unwrap()
            .contains("wordttsResetClick")
    );
}

#[test]
fn reduced_motion_rebuilds_the_pointer_with_an_opacity_only_click() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 18.0, 24.0));
    pointer.set_reduced_motion(&mut host, true);
    assert!(pointer.click_at(&mut host, 18.0, 24.0));
    assert_eq!(host.count("Page.removeScriptToEvaluateOnNewDocument"), 1);
    let source = host
        .calls
        .iter()
        .rev()
        .find(|(name, _)| name == "Page.addScriptToEvaluateOnNewDocument")
        .unwrap()
        .1["source"]
        .as_str()
        .unwrap();
    assert!(source.contains("const still = true"));
}

#[test]
fn hiding_before_install_does_not_register_a_script() {
    let mut host = MockCdp::default();
    let pointer = PagePointer::default();
    assert!(!pointer.hide(&mut host));
    assert!(host.calls.is_empty());
}

#[test]
fn hides_existing_marks_after_a_failed_render() {
    let mut host = MockCdp::default();
    let mut pointer = PagePointer::default();
    assert!(pointer.move_to(&mut host, 10.0, 10.0));

    host.fail_method = Some("Runtime.evaluate");
    assert!(!pointer.move_to(&mut host, 1.0, 1.0));
    assert!(pointer.degraded);
    host.fail_method = None;

    assert!(pointer.hide(&mut host));
    let calls = host.calls.len();
    assert!(!pointer.move_to(&mut host, 1.0, 1.0));
    assert_eq!(host.calls.len(), calls);
}

// ---- 本机夹具 + headless Chromium（默认忽略，仅本机回环） ----

const POINTER_ELEMENT: &str = "[data-wordtts-pointer]";

fn display_expression() -> String {
    format!("getComputedStyle(document.querySelector('{POINTER_ELEMENT}')).display")
}

fn transform_expression() -> String {
    format!("document.querySelector('{POINTER_ELEMENT}').style.transform")
}

fn computed_expression(selector: &str, property: &str) -> String {
    format!("getComputedStyle(document.querySelector('{selector}')).{property}")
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

        assert!(pointer.move_to(&mut page, 40.0, 80.0));
        assert!(pointer.script.is_some() && !pointer.degraded);
        assert_eq!(
            page.eval("document.querySelector('[data-wordtts-outline]') === null")?,
            true
        );
        assert_eq!(
            page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}').shadowRoot === null"
            ))?,
            true
        );
        assert_eq!(
            page.eval(&computed_expression(POINTER_ELEMENT, "pointerEvents"))?,
            "none"
        );
        assert_eq!(
            page.eval(&computed_expression(POINTER_ELEMENT, "zIndex"))?,
            "2147483647"
        );
        assert_eq!(page.eval(&display_expression())?, "block");
        assert_eq!(
            page.eval(&transform_expression())?,
            "translate3d(30px, 70px, 0px)"
        );
        assert_eq!(
            page.eval("(document.elementFromPoint(46, 86) || {}).id || ''")?,
            "target"
        );
        assert!(pointer.click_at(&mut page, 40.0, 80.0));
        assert!(pointer.hide(&mut page));
        assert_eq!(page.eval(&display_expression())?, "none");

        let navigation = page.call("Page.navigate", json!({"url": second}))?;
        if let Err(error) = page.wait_for_text_timeout("second", COMMAND_TIMEOUT) {
            let actual = page.eval("[location.href, document.readyState, document.title]")?;
            bail!("{error}，导航结果 {navigation}，页面 {actual}");
        }
        page.wait_for_selector(POINTER_ELEMENT)?;
        assert_eq!(page.eval(&display_expression())?, "none");
        assert!(pointer.move_to(&mut page, 24.0, 32.0));
        assert_eq!(
            page.eval(&transform_expression())?,
            "translate3d(14px, 22px, 0px)"
        );

        assert!(pointer.remove(&mut page));
        page.navigate(&first)?;
        page.wait_for_text_timeout("first", COMMAND_TIMEOUT)?;
        assert_eq!(
            page.eval(&format!(
                "document.querySelector('{POINTER_ELEMENT}') === null"
            ))?,
            true
        );
    }
    browser.close()?;
    server.finish();
    Ok(())
}
