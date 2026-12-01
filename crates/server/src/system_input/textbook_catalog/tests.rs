use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tungstenite::http::Uri;
use wordtts_protocol::TextbookCatalogChoice;

use super::browser::{auth_error_message, is_catalog_url, page_number, page_rows};
use super::*;

fn fixture_page() -> Value {
    serde_json::from_str(include_str!("fixtures/textbook_page.json")).expect("教材列表夹具损坏")
}

fn fixture_paths() -> Vec<TextbookCatalogPath> {
    source::normalize(&page_rows(&fixture_page()).rows).unwrap()
}

fn choice(id: &str, label: &str) -> TextbookCatalogChoice {
    TextbookCatalogChoice {
        id: id.to_owned(),
        label: label.to_owned(),
    }
}

fn labels<'a>(
    paths: &'a [TextbookCatalogPath],
    pick: impl Fn(&'a TextbookCatalogPath) -> Option<&'a TextbookCatalogChoice>,
) -> Vec<&'a str> {
    paths
        .iter()
        .filter_map(pick)
        .map(|choice| choice.label.as_str())
        .collect()
}

#[test]
fn normalizes_nested_units_into_version_to_lesson_paths() {
    let paths = fixture_paths();
    assert_eq!(paths.len(), 4);
    assert_eq!(
        paths[0].version,
        Some(choice("90", "人教版")),
        "版本名来自 name，版本 ID 来自 textBookNameId"
    );
    assert_eq!(paths[0].stage, Some(choice("初中", "初中")));
    assert_eq!(paths[0].grade, Some(choice("七年级", "七年级")));
    assert_eq!(paths[0].volume, Some(choice("上册", "上册")));
    assert_eq!(paths[0].unit, Some(choice("11", "Unit 1")));
    assert_eq!(paths[0].lesson, Some(choice("111", "Section A")));
    assert_eq!(
        paths[3].version,
        Some(choice("91", "外研版")),
        "扁平行使用 versionName/versionId"
    );
    assert_eq!(paths[3].unit, Some(choice("Starter", "Starter")));
    assert_eq!(paths[3].lesson, Some(choice("Hello", "Hello")));
    assert_eq!(
        labels(&paths, |path| path.lesson.as_ref()),
        ["Section A", "Section B", "Section A", "Hello"]
    );
}

#[test]
fn dedupes_paths_while_keeping_exact_ids_and_display_names() {
    // 路径指纹使用精确 ID 加忽略大小写/格式的显示名，只保留首个写法。
    let rows = vec![
        json!({"versionId": "v1", "versionName": "人教版", "stageName": "初中",
               "gradeName": "七年级", "volumeName": "上册", "unitId": "u1", "unitName": "Unit 1",
               "lessonId": "l1", "lessonName": "Section A"}),
        json!({"versionId": "v1", "versionName": "人教版", "stageName": "初中",
               "gradeName": "七年级", "volumeName": "上册", "unitId": "u1", "unitName": "unit 1",
               "lessonId": "l1", "lessonName": "section a"}),
        json!({"versionId": "v1", "versionName": "人教版", "stageName": "初中",
               "gradeName": "七年级", "volumeName": "上册", "unitId": "u2", "unitName": "Unit 1",
               "lessonId": "l1", "lessonName": "Section A"}),
    ];
    let paths = source::normalize(&rows).unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0].unit, Some(choice("u1", "Unit 1")));
    assert_eq!(paths[1].unit, Some(choice("u2", "Unit 1")));
    assert_eq!(paths[0].lesson, Some(choice("l1", "Section A")));
}

#[test]
fn reads_numeric_fields_via_normalized_alias_fallback() {
    let rows = vec![json!({
        "version": 1,
        "name": "人教版",
        "textBookNameId": 90,
        "stageName": 2,
        "grade_name": "七年级",
        "volume": {"id": 5, "dictName": "上册"},
        "unitName": "Unit 1",
        "lessonName": "Section A",
    })];
    let paths = source::normalize(&rows).unwrap();
    assert_eq!(paths.len(), 1);
    let path = &paths[0];
    assert_eq!(path.version, Some(choice("90", "人教版")));
    assert_eq!(path.stage, None, "纯数字的学段名不是显示值");
    assert_eq!(path.grade, Some(choice("七年级", "七年级")));
    assert_eq!(path.volume, Some(choice("5", "上册")));
    assert_eq!(path.unit, Some(choice("Unit 1", "Unit 1")));
}

#[test]
fn skips_rows_without_any_display_choice() {
    let rows = vec![
        json!({"versionName": 2, "stageName": 3, "gradeName": 4,
               "volumeName": 5, "unitName": 6, "lessonName": 7}),
        json!({"name": "人教版"}),
    ];
    let paths = source::normalize(&rows).unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].version, Some(choice("人教版", "人教版")));
}

#[test]
fn reads_common_page_envelopes() {
    let page = page_rows(&json!({"code": 200, "data": {"records": [{"id": 1}], "total": "12"}}));
    assert!(page.is_page);
    assert_eq!(page.total, Some(12));
    assert_eq!(page.rows.len(), 1);

    let page = page_rows(&json!({"code": 200, "data": [{"id": 1}, "skip"]}));
    assert!(page.is_page);
    assert_eq!(page.total, None);
    assert_eq!(page.rows.len(), 1);

    let page = page_rows(&json!({"code": 200, "data": {"list": [], "total": 0}}));
    assert!(page.is_page);
    assert_eq!(page.total, Some(0));
    assert!(page.rows.is_empty());

    let page = page_rows(&json!({"list": [{"id": 1}], "total": "2"}));
    assert!(page.is_page);
    assert_eq!(page.total, Some(2));
    assert_eq!(page.rows.len(), 1);

    assert!(!page_rows(&json!({"code": 200, "data": null})).is_page);
    assert!(!page_rows(&json!({"code": 200, "data": {"msg": "ok"}})).is_page);
    assert!(!page_rows(&json!("text")).is_page);
}

#[test]
fn reads_page_number_from_query_then_body_then_expected() -> Result<()> {
    let url: Uri =
        "https://api.lexuejun.cn/admin-api/system/textbook/page?pageNo=3&pageSize=10".parse()?;
    assert_eq!(page_number(&url, &json!({}), 1), 3);
    let url: Uri = "https://api.lexuejun.cn/admin-api/system/textbook/page?page=2".parse()?;
    assert_eq!(page_number(&url, &json!({}), 1), 2);
    let url: Uri = "https://api.lexuejun.cn/admin-api/system/textbook/page?pageNo=".parse()?;
    assert_eq!(page_number(&url, &json!({"data": {"pageNo": 4}}), 1), 4);
    let url: Uri = "https://api.lexuejun.cn/admin-api/system/textbook/page".parse()?;
    assert_eq!(page_number(&url, &json!({}), 7), 7);
    Ok(())
}

#[test]
fn matches_only_the_textbook_list_path_on_the_api_origin() -> Result<()> {
    let origin: Uri = "https://api.lexuejun.cn".parse()?;
    assert!(is_catalog_url(
        "https://api.lexuejun.cn/admin-api/system/textbook/page?pageNo=1",
        &origin
    ));
    assert!(!is_catalog_url(
        "https://api.lexuejun.cn/admin-api/system/paper/page",
        &origin
    ));
    assert!(!is_catalog_url(
        "https://admin.lexuejun.cn/admin-api/system/textbook/page",
        &origin
    ));
    assert!(!is_catalog_url(
        "http://api.lexuejun.cn/admin-api/system/textbook/page",
        &origin
    ));
    Ok(())
}

#[test]
fn detects_login_required_responses() {
    assert_eq!(
        auth_error_message(&json!({"code": 401, "msg": "账号未登录"})).as_deref(),
        Some("账号未登录")
    );
    assert_eq!(
        auth_error_message(&json!({"code": "403"})).as_deref(),
        Some("账号未登录")
    );
    assert_eq!(
        auth_error_message(&json!({"code": 200, "msg": "登录状态已失效"})).as_deref(),
        Some("登录状态已失效")
    );
    assert!(auth_error_message(&json!({"code": 200, "msg": "ok"})).is_none());
}

#[test]
fn load_returns_none_until_the_catalog_is_synced() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    assert!(load(&store)?.is_none());

    std::fs::write(catalog_path(&store), "{not json")?;
    assert!(load(&store).is_err());
    Ok(())
}

#[test]
fn published_catalog_round_trips_with_stable_ids_and_names() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let catalog = publish(&store, fixture_paths())?;
    assert!(catalog.synced_at > 0);
    assert_eq!(load(&store)?, Some(catalog.clone()));
    let stored = load(&store)?.expect("已写入目录");
    assert_eq!(stored.paths[0].lesson, Some(choice("111", "Section A")));
    assert_eq!(stored.paths.len(), 4);
    Ok(())
}

#[test]
fn failed_publish_keeps_the_previous_cache() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let old = publish(&store, fixture_paths())?;

    let error = publish(&store, Vec::new()).unwrap_err();
    assert!(
        error.to_string().contains("没有返回可用列表数据"),
        "{error:#}"
    );
    assert_eq!(load(&store)?, Some(old));
    Ok(())
}

struct MockCatalog {
    address: SocketAddr,
    stop: Sender<()>,
    handle: thread::JoinHandle<Result<()>>,
    non_get: Arc<AtomicBool>,
    auth_failures: Arc<AtomicUsize>,
}

const API_PATH: &str = "/admin-api/system/textbook/page";

impl MockCatalog {
    fn start(pages: Vec<(u64, &'static str)>, total: u64) -> Result<Self> {
        Self::start_with_failures(pages, total, 0)
    }

    /// 前 `auth_failures` 个列表请求返回 `code: 401`，模拟登录失效后重载重登。
    fn start_with_failures(
        pages: Vec<(u64, &'static str)>,
        total: u64,
        auth_failures: usize,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = channel::<()>();
        let non_get = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(AtomicUsize::new(auth_failures));
        let flag = non_get.clone();
        let remaining = failures.clone();
        let handle = thread::spawn(move || -> Result<()> {
            loop {
                if stopped.try_recv().is_ok() {
                    break;
                }
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut buffer = [0_u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let mut parts = request
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let path = target.split('?').next().unwrap_or_default();
                let response = if path == API_PATH {
                    if method != "GET" {
                        flag.store(true, Ordering::SeqCst);
                        http_response("500 Internal Server Error", "text/plain", "write blocked")
                    } else if remaining.load(Ordering::SeqCst) > 0 {
                        remaining.fetch_sub(1, Ordering::SeqCst);
                        http_response(
                            "200 OK",
                            "application/json; charset=utf-8",
                            r#"{"code":401,"msg":"账号未登录"}"#,
                        )
                    } else {
                        let page_no = query_param(&target, "pageNo")
                            .and_then(|value| value.parse::<u64>().ok())
                            .unwrap_or(1);
                        let rows = pages
                            .iter()
                            .find(|(page, _)| *page == page_no)
                            .map(|(_, rows)| *rows)
                            .unwrap_or("[]");
                        http_response(
                            "200 OK",
                            "application/json; charset=utf-8",
                            &format!(
                                r#"{{"code":200,"data":{{"list":{rows},"total":{total},"pageNo":{page_no},"pageSize":2}}}}"#
                            ),
                        )
                    }
                } else if path == "/favicon.ico" {
                    http_response("404 Not Found", "text/plain", "")
                } else {
                    http_response("200 OK", "text/html; charset=utf-8", &page_html(total))
                };
                let _ = stream.write_all(response.as_bytes());
            }
            Ok(())
        });
        Ok(Self {
            address,
            stop,
            handle,
            non_get,
            auth_failures: failures,
        })
    }

    fn finish(self) -> Result<()> {
        let _ = self.stop.send(());
        self.handle
            .join()
            .map_err(|_| anyhow!("模拟平台线程异常"))??;
        Ok(())
    }
}

fn query_param(target: &str, key: &str) -> Option<String> {
    target
        .split_once('?')?
        .1
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.to_owned())
}

fn http_response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn page_html(total: u64) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1>教材列表</h1><button>添加教材</button>
<div class="el-pagination"><button class="btn-next" aria-label="下一页">下一页</button></div>
<script>
const next = document.querySelector('.btn-next');
let page = 1;
function load() {{
  return fetch('{API_PATH}?pageNo=' + page + '&pageSize=2')
    .then(response => response.json())
    .then(() => {{ if (page * 2 >= {total}) next.disabled = true; }});
}}
next.onclick = () => {{ if (next.disabled) return; page += 1; load(); }};
load();
</script></body></html>"#
    )
}

fn run_sync(store: &Store, address: SocketAddr) -> Result<TextbookCatalog> {
    sync_with(
        store,
        &format!("http://{address}/#/textbook"),
        &format!("http://{address}"),
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
}

const PAGE_ONE: &str = r#"[{"textbookId":1001,"name":"人教版","textBookNameId":90,"stageName":"初中","gradeName":"七年级","volumeName":"上册","units":[{"id":11,"name":"Unit 1","classHours":[{"id":111,"name":"Section A"}]}]},{"id":"2002","versionName":"外研版","versionId":"91","stageName":"初中","gradeName":"八年级","volumeName":"下册","unitName":"Module 1","lessonName":"Unit 1"}]"#;
const PAGE_TWO: &str = r#"[{"id":"3003","versionName":"译林版","versionId":"92","stageName":"小学","gradeName":"三年级","volumeName":"上册","unitName":"Unit 1","lessonName":"Story time"}]"#;

#[test]
#[ignore = "requires an installed Chromium browser"]
fn syncs_paginated_catalog_relogins_and_keeps_cache_on_failure() -> Result<()> {
    let pages = || vec![(1, PAGE_ONE), (2, PAGE_TWO)];
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;

    let server = MockCatalog::start(pages(), 3)?;
    let catalog = run_sync(&store, server.address)?;
    assert_eq!(catalog.paths.len(), 3, "{:?}", catalog.paths);
    assert_eq!(
        labels(&catalog.paths, |path| path.version.as_ref()),
        ["人教版", "外研版", "译林版"],
        "两页目录都读取到"
    );
    assert_eq!(catalog.paths[0].lesson, Some(choice("111", "Section A")));
    assert_eq!(load(&store)?, Some(catalog), "成功后写入本机缓存");

    let relogin = MockCatalog::start_with_failures(pages(), 3, 3)?;
    let recovered = run_sync(&store, relogin.address)?;
    assert_eq!(recovered.paths.len(), 3, "登录失效后重载重新登录再读取");
    assert_eq!(
        relogin.auth_failures.load(Ordering::SeqCst),
        0,
        "预置的 401 全部被观察到并触发重载"
    );
    assert_eq!(load(&store)?, Some(recovered.clone()), "重登成功后替换缓存");

    let failing = MockCatalog::start(vec![(1, "[]")], 0)?;
    let error = run_sync(&store, failing.address).unwrap_err();
    assert!(
        error.to_string().contains("没有返回可用列表数据"),
        "{error:#}"
    );
    assert_eq!(load(&store)?, Some(recovered), "失败时保留原缓存");

    assert!(
        !server.non_get.load(Ordering::SeqCst),
        "同步只允许 GET 读操作"
    );
    assert!(!relogin.non_get.load(Ordering::SeqCst));
    assert!(!failing.non_get.load(Ordering::SeqCst));
    server.finish()?;
    relogin.finish()?;
    failing.finish()?;
    Ok(())
}
