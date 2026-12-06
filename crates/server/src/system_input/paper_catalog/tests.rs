use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tungstenite::http::Uri;
use wordtts_protocol::{PaperCategory, PaperChoice, PaperTemplate};

use super::super::textbook_catalog::browser::ListRoute;
use super::browser::TemplateList;
use super::source;
use super::*;

const QUESTION_PAGE_PATH: &str = "/admin-api/system/question-type-template/page";
const PAPER_PAGE_PATH: &str = "/admin-api/system/paper-template/page";

const Q_PAGE_ONE: &str = r#"[
  {"id":"q1","templateName":"语音专项一","enabled":1,
   "provinceId":10,"provinceName":"浙江省","cityName":"杭州市","cityId":"101",
   "stageName":"初中","stageId":2,"gradeName":"七年级","gradeId":"7"},
  {"id":"q2","templateName":"语音专项二","enabled":0}
]"#;
const Q_PAGE_TWO: &str = r#"[{"questionTypeTemplateId":"q3","question_type_template_name":"词汇专项","isEnabled":true}]"#;
const P_PAGE_ONE: &str = r#"[
  {"paperTemplateId":501,"paperTemplateName":"期中听力","enabled":"1",
   "provinceName":"浙江省","provinceId":"10","city":{"id":"101","name":"杭州市"},
   "stageName":"初中","grade":{"id":"7","label":"七年级"},
   "questionTypes":[{"questionTypeId":"201","questionTypeName":"听力选择"},
                     {"questionTypeName":"听力填空"},{"questionTypeName":"听力选择"}]},
  {"id":"p2","templateName":"期末听力","status":"停用","questionTypes":"听力选择，听写"}
]"#;
const P_PAGE_TWO: &str = r#"[{"id":"p3","name":"模拟听力","status":0}]"#;

fn rows(raw: &str) -> Vec<Value> {
    serde_json::from_str(raw).expect("模板列表夹具损坏")
}

fn choice(id: &str, label: &str) -> PaperChoice {
    PaperChoice {
        id: id.to_owned(),
        label: label.to_owned(),
    }
}

fn fixture_templates() -> Vec<PaperTemplate> {
    source::normalize(&rows(Q_PAGE_ONE), &rows(P_PAGE_ONE)).unwrap()
}

#[test]
fn normalizes_both_template_lists_with_ids_scopes_and_question_types() {
    let templates = fixture_templates();
    assert_eq!(templates.len(), 4);
    let question = &templates[0];
    assert_eq!(question.category, PaperCategory::QuestionPractice);
    assert_eq!(question.choice, choice("q1", "语音专项一"));
    assert!(question.enabled);
    assert_eq!(question.province, Some(choice("10", "浙江省")));
    assert_eq!(question.city, Some(choice("101", "杭州市")));
    assert_eq!(question.stage, Some(choice("2", "初中")));
    assert_eq!(question.grade, Some(choice("7", "七年级")));
    assert!(question.question_types.is_empty(), "题型模板不读取可用题型");
    assert!(!templates[1].enabled);
    assert_eq!(templates[1].province, None, "完全没有范围字段才按全局处理");
    assert_eq!(templates[1].city, None);
    assert_eq!(templates[1].stage, None);
    assert_eq!(templates[1].grade, None);

    let paper = &templates[2];
    assert_eq!(paper.category, PaperCategory::ListeningExam);
    assert_eq!(paper.choice, choice("501", "期中听力"));
    assert!(paper.enabled);
    assert_eq!(paper.province, Some(choice("10", "浙江省")));
    assert_eq!(paper.city, Some(choice("101", "杭州市")));
    assert_eq!(paper.stage, Some(choice("初中", "初中")));
    assert_eq!(paper.grade, Some(choice("7", "七年级")));
    assert_eq!(
        paper.question_types,
        [choice("201", "听力选择"), choice("听力填空", "听力填空")],
        "可用题型按名称去重并保留真实 ID"
    );
    let disabled = &templates[3];
    assert_eq!(disabled.choice, choice("p2", "期末听力"));
    assert!(!disabled.enabled);
    assert_eq!(
        disabled.question_types,
        [choice("听力选择", "听力选择"), choice("听写", "听写")],
        "逗号分隔的题型名称也能展开"
    );
    assert_eq!(disabled.province, None);
    assert_eq!(disabled.grade, None);
}

#[test]
fn dedupes_templates_by_id_or_normalized_name() {
    let question_rows = vec![
        json!({"id": "q1", "templateName": "语音专项"}),
        json!({"id": "q1", "templateName": "语音专项（重复）"}),
        json!({"templateName": "语音 专项"}),
        json!({"templateName": "语音专项"}),
        json!({"id": "q9", "templateName": "语 音专项"}),
        json!({"id": "q2"}),
    ];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    assert_eq!(templates.len(), 3);
    assert_eq!(templates[0].choice, choice("q1", "语音专项"));
    assert_eq!(
        templates[1].choice,
        choice("语音 专项", "语音 专项"),
        "没有 ID 时按归一化名称去重"
    );
    assert_eq!(templates[2].choice, choice("q9", "语 音专项"));
}

#[test]
fn reads_enabled_flags_from_boolean_number_and_text() {
    let cases = [
        (json!(true), true),
        (json!(false), false),
        (json!(1), true),
        (json!(0), false),
        (json!("1"), true),
        (json!("0"), false),
        (json!("启用"), true),
        (json!("停用"), false),
        (json!("disabled"), false),
        (json!("inactive"), false),
        (Value::Null, true),
        (json!(""), true),
    ];
    for (value, expected) in cases {
        let rows = vec![json!({"id": "t1", "templateName": "模板", "status": value})];
        let templates = source::normalize(&rows, &[]).unwrap();
        assert_eq!(templates[0].enabled, expected, "status = {value}");
    }
    let rows = vec![json!({"id": "t1", "templateName": "模板"})];
    assert!(
        source::normalize(&rows, &[]).unwrap()[0].enabled,
        "缺少启用字段时按启用处理"
    );
}

#[test]
fn keeps_stable_scope_ids_when_labels_are_missing() {
    // 真实列表可能只给 ID：范围必须保留，不能因为缺名称变成全局。
    let question_rows = vec![json!({
        "id": "q1",
        "templateName": "语音专项",
        "provinceId": 42,
        "cityId": "4201",
        "stageId": 2,
        "gradeId": "7",
    })];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    let template = &templates[0];
    assert_eq!(template.province, Some(choice("42", "")));
    assert_eq!(template.city, Some(choice("4201", "")));
    assert_eq!(template.stage, Some(choice("2", "")));
    assert_eq!(template.grade, Some(choice("7", "")));
}

#[test]
fn numeric_scope_names_become_ids_instead_of_dropping_the_scope() {
    let question_rows = vec![json!({
        "id": "q1",
        "templateName": "语音专项",
        "provinceId": "42",
        "provinceName": 42,
        "cityName": 4201,
        "stage": {"name": 2},
    })];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    let template = &templates[0];
    assert_eq!(
        template.province,
        Some(choice("42", "")),
        "正式 ID 优先，数字名称不当作标签"
    );
    assert_eq!(
        template.city,
        Some(choice("4201", "")),
        "没有 ID 的数字名称按 ID 保留"
    );
    assert_eq!(template.stage, Some(choice("2", "")));
}

#[test]
fn reads_mapping_valued_scope_aliases() {
    let question_rows = vec![json!({
        "id": "q1",
        "templateName": "语音专项",
        "province": {"id": "42", "name": "湖北省"},
        "stageId": {"id": 2},
        "grade": {"id": "7", "label": "七年级"},
    })];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    let template = &templates[0];
    assert_eq!(template.province, Some(choice("42", "湖北省")));
    assert_eq!(template.city, None, "缺失的层级才为空");
    assert_eq!(template.stage, Some(choice("2", "")));
    assert_eq!(template.grade, Some(choice("7", "七年级")));
}

#[test]
fn only_rows_without_any_scope_value_stay_unscoped() {
    let question_rows = vec![json!({"id": "q1", "templateName": "语音专项"})];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    let template = &templates[0];
    assert_eq!(template.province, None);
    assert_eq!(template.city, None);
    assert_eq!(template.stage, None);
    assert_eq!(template.grade, None);

    // 部分范围：只缺的层级为空，已有的 ID 仍然保留。
    let question_rows = vec![json!({
        "id": "q1",
        "templateName": "语音专项",
        "gradeId": "7",
    })];
    let templates = source::normalize(&question_rows, &[]).unwrap();
    assert_eq!(templates[0].province, None);
    assert_eq!(templates[0].grade, Some(choice("7", "")));
}

#[test]
fn routes_known_template_paths_and_falls_back_to_the_open_tab() -> Result<()> {
    let origin: Uri = "https://api.lexuejun.cn".parse()?;
    assert!(TemplateList::observes(
        "https://api.lexuejun.cn/admin-api/system/question-type-template/page?pageNo=1",
        &origin
    ));
    assert!(TemplateList::observes(
        "https://api.lexuejun.cn/admin-api/system/paper-template/question-type-library/page",
        &origin
    ));
    assert!(!TemplateList::observes(
        "https://api.lexuejun.cn/admin-api/system/paper/page",
        &origin
    ));
    assert!(
        !TemplateList::observes(
            "https://admin.lexuejun.cn/admin-api/system/paper-template/page",
            &origin
        ),
        "只观察平台接口源"
    );
    assert_eq!(
        TemplateList::route(
            "https://api.lexuejun.cn/admin-api/system/question-type-template/page",
            &origin,
            TemplateList::Paper
        ),
        Some(TemplateList::QuestionType),
        "已知路径优先于当前页签"
    );
    assert_eq!(
        TemplateList::route(
            "https://api.lexuejun.cn/admin-api/system/paper-template/question-type-library/page",
            &origin,
            TemplateList::Paper
        ),
        Some(TemplateList::QuestionType)
    );
    assert_eq!(
        TemplateList::route(
            "https://api.lexuejun.cn/admin-api/system/paper-template/page",
            &origin,
            TemplateList::QuestionType
        ),
        Some(TemplateList::Paper)
    );
    assert_eq!(
        TemplateList::route(
            "https://api.lexuejun.cn/admin-api/system/sample-template/page",
            &origin,
            TemplateList::Paper
        ),
        Some(TemplateList::Paper),
        "未知的模板列表接口归到当前页签"
    );
    Ok(())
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
fn published_catalog_round_trips_and_failed_publish_keeps_the_cache() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let old = publish(&store, fixture_templates())?;
    assert!(old.synced_at > 0);
    assert_eq!(load(&store)?, Some(old.clone()));
    let stored = load(&store)?.expect("已写入目录");
    assert_eq!(stored.templates[0].choice, choice("q1", "语音专项一"));

    let error = publish(&store, Vec::new()).unwrap_err();
    assert!(error.to_string().contains("没有返回可用模板"), "{error:#}");
    assert_eq!(load(&store)?, Some(old), "失败时保留原缓存");
    Ok(())
}

struct MockPlatform {
    address: SocketAddr,
    stop: Sender<()>,
    handle: thread::JoinHandle<Result<()>>,
    non_get: Arc<AtomicBool>,
    paper_failures: Arc<AtomicUsize>,
}

impl MockPlatform {
    /// 前 `paper_failures` 个试卷模板列表请求返回 `code: 401`，模拟登录失效。
    fn start(paper_failures: usize) -> Result<Self> {
        Self::with_paper_failure(
            paper_failures,
            "200 OK",
            r#"{"code":401,"msg":"账号未登录"}"#,
        )
    }

    fn with_paper_failure(
        paper_failures: usize,
        failure_status: &'static str,
        failure_body: &'static str,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, stopped) = channel::<()>();
        let non_get = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(AtomicUsize::new(paper_failures));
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
                let response = if path == QUESTION_PAGE_PATH || path == PAPER_PAGE_PATH {
                    if method != "GET" {
                        flag.store(true, Ordering::SeqCst);
                        http_response("500 Internal Server Error", "text/plain", "write blocked")
                    } else if path == PAPER_PAGE_PATH && remaining.load(Ordering::SeqCst) > 0 {
                        remaining.fetch_sub(1, Ordering::SeqCst);
                        http_response(
                            failure_status,
                            "application/json; charset=utf-8",
                            failure_body,
                        )
                    } else {
                        let (first, second) = if path == QUESTION_PAGE_PATH {
                            (Q_PAGE_ONE, Q_PAGE_TWO)
                        } else {
                            (P_PAGE_ONE, P_PAGE_TWO)
                        };
                        http_response(
                            "200 OK",
                            "application/json; charset=utf-8",
                            &list_response(&target, first, second),
                        )
                    }
                } else if path == "/favicon.ico" {
                    http_response("404 Not Found", "text/plain", "")
                } else {
                    http_response("200 OK", "text/html; charset=utf-8", &page_html())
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
            paper_failures: failures,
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

fn list_response(target: &str, first: &str, second: &str) -> String {
    let page_no = target
        .split_once('?')
        .into_iter()
        .flat_map(|(_, query)| query.split('&'))
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == "pageNo")
        .and_then(|(_, value)| value.parse::<u64>().ok())
        .unwrap_or(1);
    let rows = if page_no == 1 { first } else { second };
    format!(r#"{{"code":200,"data":{{"list":{rows},"total":3,"pageNo":{page_no},"pageSize":2}}}}"#)
}

fn http_response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn page_html() -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
<h1>模板管理</h1>
<div class="topContent">
  <div class="selectBtnNormal" id="question-tab"><svg width="12" height="12"></svg>题型模板管理<span></span></div>
  <div class="selectBtnNormal" id="paper-tab"><svg width="12" height="12"></svg>试卷模板管理</div>
</div>
<div class="el-pagination"><button class="btn-next" aria-label="下一页">下一页</button></div>
<script>
const next = document.querySelector('.btn-next');
const paths = {{question: '{QUESTION_PAGE_PATH}', paper: '{PAPER_PAGE_PATH}'}};
let kind = 'question', page = 1;
function load() {{
  return fetch(paths[kind] + '?pageNo=' + page + '&pageSize=2')
    .then(response => response.json())
    .then(() => {{ next.disabled = page * 2 >= 3; }});
}}
function open(which) {{ kind = which; page = 1; next.disabled = false; load(); }}
document.getElementById('question-tab').onclick = () => open('question');
document.getElementById('paper-tab').onclick = () => open('paper');
next.onclick = () => {{ if (next.disabled) return; page += 1; load(); }};
load();
</script></body></html>"#
    )
}

fn run_sync(store: &Store, address: SocketAddr) -> Result<PaperTemplateCatalog> {
    sync_with(
        store,
        &format!("http://{address}/#/resource/template"),
        &format!("http://{address}"),
        Duration::from_secs(5),
        Duration::from_secs(5),
        None,
    )
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn syncs_both_template_tabs_and_keeps_cache_on_partial_failure() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;

    let server = MockPlatform::start(0)?;
    let catalog = run_sync(&store, server.address)?;
    assert_eq!(catalog.templates.len(), 6, "{:?}", catalog.templates);
    let categories = catalog
        .templates
        .iter()
        .map(|template| template.category)
        .collect::<Vec<_>>();
    assert_eq!(
        categories,
        [
            PaperCategory::QuestionPractice,
            PaperCategory::QuestionPractice,
            PaperCategory::QuestionPractice,
            PaperCategory::ListeningExam,
            PaperCategory::ListeningExam,
            PaperCategory::ListeningExam,
        ],
        "题型模板在前、试卷模板在后"
    );
    assert_eq!(catalog.templates[0].choice, choice("q1", "语音专项一"));
    assert_eq!(catalog.templates[2].choice, choice("q3", "词汇专项"));
    assert_eq!(catalog.templates[3].choice, choice("501", "期中听力"));
    assert_eq!(
        catalog.templates[3].question_types,
        [choice("201", "听力选择"), choice("听力填空", "听力填空")]
    );
    assert!(!catalog.templates[4].enabled);
    assert_eq!(catalog.templates[5].choice, choice("p3", "模拟听力"));
    assert_eq!(load(&store)?, Some(catalog.clone()), "成功后写入本机缓存");

    let failing = MockPlatform::start(1_000)?;
    let error = run_sync(&store, failing.address).unwrap_err();
    assert!(error.to_string().contains("登录"), "{error:#}");
    assert_eq!(load(&store)?, Some(catalog), "任一页签失败保留原缓存");

    assert!(
        !server.non_get.load(Ordering::SeqCst),
        "同步只允许 GET 读操作"
    );
    assert!(!failing.non_get.load(Ordering::SeqCst));
    assert!(
        failing.paper_failures.load(Ordering::SeqCst) < 1_000,
        "预置的 401 被观察到并中止了同步"
    );
    server.finish()?;
    failing.finish()?;
    Ok(())
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn stops_at_the_first_rate_limit_and_keeps_the_previous_catalog() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let catalog = publish(&store, fixture_templates())?;

    for (status, body) in [
        ("429 Too Many Requests", "Rate limited"),
        ("200 OK", r#"{"code":"429","msg":"请求频繁"}"#),
    ] {
        let server = MockPlatform::with_paper_failure(2, status, body)?;
        let error = run_sync(&store, server.address).unwrap_err();
        assert!(error.is::<crate::browser::RateLimited>(), "{error:#}");
        assert_eq!(server.paper_failures.load(Ordering::SeqCst), 1);
        assert_eq!(load(&store)?, Some(catalog.clone()));
        assert!(!server.non_get.load(Ordering::SeqCst));
        server.finish()?;
    }
    Ok(())
}
