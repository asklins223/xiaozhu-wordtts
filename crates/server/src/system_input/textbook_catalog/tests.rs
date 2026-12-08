use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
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
fn excludes_off_shelf_books_units_and_lessons() -> Result<()> {
    let hidden =
        json!({"name":"外研版", "status":0, "unitName":"Unit 1", "lessonName":"Reading plus"});
    let active = json!({
        "name":"人教版", "status":1, "units":[
            {"id":11, "unit":"Unit 1", "statusName":"下架", "classHours":[{"id":111,"name":"Section A"}]},
            {"id":12, "unit":"Unit 2", "classHours":[
                {"id":121,"name":"Section A","status":"0"},
                {"id":122,"name":"Section B"}
            ]}
        ]
    });
    let paths = source::normalize(&[hidden.clone(), active])?;
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].unit, Some(choice("12", "Unit 2")));
    assert_eq!(paths[0].lesson, Some(choice("122", "Section B")));
    let rows = [hidden];
    assert!(source::all_off_shelf(&rows));
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    publish(&store, fixture_paths(), false)?;
    publish(
        &store,
        source::normalize(&rows)?,
        source::all_off_shelf(&rows),
    )?;
    assert!(load(&store)?.unwrap().paths.is_empty());
    Ok(())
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
fn missing_bilingual_title_cache_requests_a_textbook_sync() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    assert!(titles_need_sync(&store));

    titles::publish_rows(
        &store.root,
        vec![json!({
            "id": 1,
            "status": 1,
            "name": "港湾的歌",
            "englishName": "A Song for the Harbour",
            "textBookNameId": "90",
            "stageId": "2",
            "gradeId": "7",
            "volumeId": "1",
            "unitId": "11",
            "classHourId": "111"
        })],
    )?;
    assert!(!titles_need_sync(&store));
    Ok(())
}

#[test]
fn published_catalog_round_trips_with_stable_ids_and_names() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let catalog = publish(&store, fixture_paths(), false)?;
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
    let old = publish(&store, fixture_paths(), false)?;

    let error = publish(&store, Vec::new(), false).unwrap_err();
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
    title_requests: Arc<Mutex<Vec<u64>>>,
}

const API_PATH: &str = "/admin-api/system/textbook/page";
const TITLE_API_PATH: &str = "/admin-api/system/text/page";

struct MockTitles {
    pages: Vec<(u64, &'static str)>,
    total: u64,
    limited_page: Option<u64>,
}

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
        Self::start_with_lists(pages, total, auth_failures, None)
    }

    fn start_with_lists(
        pages: Vec<(u64, &'static str)>,
        total: u64,
        auth_failures: usize,
        titles: Option<MockTitles>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = channel::<()>();
        let non_get = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(AtomicUsize::new(auth_failures));
        let title_requests = Arc::new(Mutex::new(Vec::new()));
        let title_log = title_requests.clone();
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
                let response = if matches!(path, API_PATH | TITLE_API_PATH) && method != "GET" {
                    flag.store(true, Ordering::SeqCst);
                    http_response("500 Internal Server Error", "text/plain", "write blocked")
                } else if path == TITLE_API_PATH {
                    let page = requested_page(&target);
                    title_log.lock().unwrap().push(page);
                    match &titles {
                        Some(titles) if titles.limited_page == Some(page) => http_response(
                            "429 Too Many Requests",
                            "application/json; charset=utf-8",
                            r#"{"code":429}"#,
                        ),
                        Some(titles) => list_response(page, titles.total, &titles.pages),
                        None => http_response("404 Not Found", "text/plain", ""),
                    }
                } else if path == API_PATH {
                    if remaining.load(Ordering::SeqCst) > 0 {
                        remaining.fetch_sub(1, Ordering::SeqCst);
                        http_response(
                            "200 OK",
                            "application/json; charset=utf-8",
                            r#"{"code":401,"msg":"账号未登录"}"#,
                        )
                    } else {
                        list_response(requested_page(&target), total, &pages)
                    }
                } else if path == "/favicon.ico" {
                    http_response("404 Not Found", "text/plain", "")
                } else {
                    let title_total = titles.as_ref().map_or(0, |value| value.total);
                    http_response(
                        "200 OK",
                        "text/html; charset=utf-8",
                        &page_html(total, title_total),
                    )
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
            title_requests,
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

fn requested_page(target: &str) -> u64 {
    query_param(target, "pageNo")
        .and_then(|value| value.parse().ok())
        .unwrap_or(1)
}

fn list_response(page: u64, total: u64, rows: &[(u64, &str)]) -> String {
    let rows = rows
        .iter()
        .find(|(number, _)| *number == page)
        .map_or("[]", |(_, rows)| *rows);
    http_response(
        "200 OK",
        "application/json; charset=utf-8",
        &format!(
            r#"{{"code":200,"data":{{"list":{rows},"total":{total},"pageNo":{page},"pageSize":2}}}}"#
        ),
    )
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

fn page_html(total: u64, title_total: u64) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1 id="heading"></h1>
<div class="el-pagination"><button class="btn-next" aria-label="下一页">下一页</button></div>
<script>
const next = document.querySelector('.btn-next');
let page = 1;
function load() {{
  const titles = location.hash === '#/resource/text';
  document.getElementById('heading').innerText = titles ? '课文管理' : '教材列表';
  const path = titles ? '{TITLE_API_PATH}' : '{API_PATH}';
  const total = titles ? {title_total} : {total};
  return fetch(path + '?pageNo=' + page + '&pageSize=2')
    .then(response => response.json())
    .then(() => {{ next.disabled = page * 2 >= total; }});
}}
next.onclick = () => {{ if (next.disabled) return; page += 1; load(); }};
window.addEventListener('hashchange', () => {{ page = 1; next.disabled = true; load(); }});
load();
</script></body></html>"#
    )
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn syncs_published_titles_and_keeps_cache_when_the_next_page_is_rate_limited() -> Result<()> {
    let fixture = |limited_page| MockTitles {
        total: 3,
        pages: vec![
            (
                1,
                r#"[{"id":700,"status":1,"name":"港湾的歌","englishName":"A Song for the Harbour","textBookNameId":90,"stageId":2,"gradeId":7,"volumeId":1,"unitId":11,"classHourId":111},{"id":701,"status":0,"name":"已下架的名字","englishName":"A Song for the Harbour","textBookNameId":90,"stageId":2,"gradeId":7,"volumeId":1,"unitId":11,"classHourId":111}]"#,
            ),
            (
                2,
                r#"[{"id":702,"status":1,"name":"河边的灯","englishName":"Lights by the River","textBookNameId":90,"stageId":2,"gradeId":7,"volumeId":1,"unitId":11,"classHourId":111}]"#,
            ),
        ],
        limited_page,
    };
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let run = |server: &MockCatalog| {
        sync_with(
            &store,
            &format!("http://{}/#/textbook", server.address),
            &format!("http://{}", server.address),
            Some(&format!("http://{}/#/resource/text", server.address)),
            Duration::from_secs(5),
            Duration::from_secs(5),
            None,
        )
    };
    let pages = || vec![(1, PAGE_ONE), (2, PAGE_TWO)];
    let complete = MockCatalog::start_with_lists(pages(), 3, 0, Some(fixture(None)))?;
    assert_eq!(run(&complete)?, CatalogSync::Ready);
    assert_eq!(*complete.title_requests.lock().unwrap(), [1, 2]);
    assert!(!complete.non_get.load(Ordering::SeqCst));
    complete.finish()?;

    let cache = store.root.join("lexue-title-cache.json");
    let before = std::fs::read(cache.as_path())?;
    let titles = titles::load(&store.root)?.context("缺少同步后的课名缓存")?;
    let scope = ["90", "2", "7", "1", "11", "111"].map(Some);
    assert_eq!(
        titles.complete_title(scope, "", "A Song for the Harbour"),
        Some("港湾的歌")
    );
    assert_eq!(
        titles.complete_title(scope, "河边的灯", ""),
        Some("Lights by the River")
    );
    let other_scope = ["91", "2", "7", "1", "11", "111"].map(Some);
    assert_eq!(titles.complete_title(other_scope, "河边的灯", ""), None);
    assert!(titles::is_recent(&store.root));

    let limited = MockCatalog::start_with_lists(pages(), 3, 0, Some(fixture(Some(2))))?;
    let CatalogSync::ReadyWithWarning { message } = run(&limited)? else {
        anyhow::bail!("课名的限流不应当把教材同步标为失败")
    };
    assert!(message.contains("429"), "{message}");
    assert_eq!(*limited.title_requests.lock().unwrap(), [1, 2]);
    assert!(!limited.non_get.load(Ordering::SeqCst));
    assert_eq!(std::fs::read(cache)?, before);
    assert_eq!(load(&store)?.unwrap().paths.len(), 3);
    limited.finish()?;

    let mut missing_page = fixture(None);
    missing_page.pages[1].1 = "[]";
    let incomplete = MockCatalog::start_with_lists(pages(), 3, 0, Some(missing_page))?;
    let CatalogSync::ReadyWithWarning { message } = run(&incomplete)? else {
        anyhow::bail!("缺少课名页时应保留目录和旧课名")
    };
    assert!(message.contains("2 / 3"), "{message}");
    assert_eq!(
        std::fs::read(store.root.join("lexue-title-cache.json"))?,
        before
    );
    incomplete.finish()?;
    Ok(())
}

fn run_sync(store: &Store, address: SocketAddr) -> Result<TextbookCatalog> {
    sync_with(
        store,
        &format!("http://{address}/#/textbook"),
        &format!("http://{address}"),
        None,
        Duration::from_secs(5),
        Duration::from_secs(5),
        None,
    )?;
    load(store)?.context("缺少同步后的教材目录")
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
