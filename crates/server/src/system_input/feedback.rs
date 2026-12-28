use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde_json::Value;
use tungstenite::http::Uri;
use wordtts_protocol::EntryLookup;

use crate::browser::Page;

const PAPER_CONTENT: &str = "/admin-api/system/paper/content/get";
pub(super) const PAPER_LIST: &str = "/admin-api/system/paper/page";
pub(super) const PAPER_TITLES: &[&str] = &["title", "paperName", "name"];
pub(super) const PAPER_IDS: &[&str] = &["paperId", "id"];
pub(super) const TEXTBOOK_TITLES: &[&str] = &[
    "nameZh",
    "titleZh",
    "name_zh",
    "nameEn",
    "titleEn",
    "name_en",
    "name",
    "title",
    "textbookName",
    "textName",
];
pub(super) const TEXTBOOK_IDS: &[&str] = &["textbookId", "textId", "id"];
const API_ORIGIN: &str = "https://api.lexuejun.cn";

pub(super) fn is_textbook_list(path: &str) -> bool {
    matches!(
        path,
        "/admin-api/system/text/page" | "/admin-api/system/textbook/page"
    )
}

pub(super) fn paper_content_id(
    page: &mut Page<'_>,
    admin_url: &str,
    expected: Option<&str>,
    timeout: Duration,
) -> Result<String> {
    paper_content(page, admin_url, expected, timeout).map(|(id, _)| id)
}

pub(super) fn paper_content(
    page: &mut Page<'_>,
    admin_url: &str,
    expected: Option<&str>,
    timeout: Duration,
) -> Result<(String, bool)> {
    wait_for_response(
        page,
        admin_url,
        &["GET"],
        |path| path == PAPER_CONTENT,
        timeout,
        |url, body| {
            let Some(id) = read_paper_content_id(url, body)? else {
                return Ok(None);
            };
            if let Some(expected) = expected {
                ensure!(id == expected, "打开的是平台试卷 {id}，应为 {expected}");
            }
            Ok(Some((id, body.get("data").is_some_and(Value::is_null))))
        },
    )
}

pub(super) enum PaperMatch {
    Unique,
    ById,
    NotFound,
}

pub(super) fn paper_list_match(
    page: &mut Page<'_>,
    admin_url: &str,
    name: &str,
    id: &str,
    timeout: Duration,
) -> Result<PaperMatch> {
    wait_for_response(
        page,
        admin_url,
        &["GET"],
        |path| path == PAPER_LIST,
        timeout,
        |uri, body| {
            if !name_query_matches(uri, name)? {
                return Ok(None);
            }
            Ok(match lookup_result(body, name, PAPER_TITLES, PAPER_IDS) {
                Some(EntryLookup::NotFound) => Some(PaperMatch::NotFound),
                Some(EntryLookup::Found {
                    record_id: Some(record),
                }) if record == id => Some(PaperMatch::Unique),
                _ if list_contains(body, name, id, PAPER_TITLES, PAPER_IDS) => {
                    Some(PaperMatch::ById)
                }
                _ => None,
            })
        },
    )
}

pub(super) fn name_query_matches(uri: &Uri, name: &str) -> Result<bool> {
    let axum::extract::Query(query) =
        axum::extract::Query::<std::collections::BTreeMap<String, String>>::try_from_uri(uri)?;
    Ok(query.values().any(|value| value.trim() == name.trim()))
}

pub(super) fn wait_for_response<T>(
    page: &mut Page<'_>,
    admin_url: &str,
    methods: &[&str],
    match_path: impl Fn(&str) -> bool,
    timeout: Duration,
    mut read: impl FnMut(&Uri, &Value) -> Result<Option<T>>,
) -> Result<T> {
    let admin_origin: Uri = admin_url.split('#').next().unwrap_or_default().parse()?;
    let api_origin: Uri = API_ORIGIN.parse()?;
    let started = Instant::now();
    loop {
        for (url, body) in page.observed_json(methods, |url| {
            url.parse::<Uri>().is_ok_and(|url| {
                match_path(url.path())
                    && (same_origin(&url, &admin_origin) || same_origin(&url, &api_origin))
            })
        })? {
            if let Some(value) = read(&url.parse()?, &body)? {
                return Ok(value);
            }
        }
        ensure!(started.elapsed() < timeout, "等待平台回读超时");
        thread::sleep(Duration::from_millis(100));
    }
}

pub(super) fn wait_saved(page: &mut Page<'_>, admin_url: &str, timeout: Duration) -> Result<()> {
    let admin_origin: Uri = admin_url.split('#').next().unwrap_or_default().parse()?;
    let api_origin: Uri = API_ORIGIN.parse()?;
    let started = Instant::now();
    loop {
        let saved = page.observed_json(&["POST", "PUT"], |url| {
            url.parse::<Uri>().is_ok_and(|url| {
                matches!(
                    url.path(),
                    "/admin-api/system/paper/content/create"
                        | "/admin-api/system/paper/content/update"
                ) && (same_origin(&url, &admin_origin) || same_origin(&url, &api_origin))
            })
        })?;
        let mut confirmed = false;
        for (_, body) in saved {
            if let Some(code) = body.get("code").filter(|code| !code.is_null()) {
                ensure!(success_code(code), "平台未接受试题保存（业务码 {code}）");
                confirmed = true;
            }
        }
        if confirmed
            || page
                .eval("document.body?.innerText.includes('保存成功')")?
                .as_bool()
                == Some(true)
        {
            return Ok(());
        }
        ensure!(started.elapsed() < timeout, "平台未确认保存试题内容");
        thread::sleep(Duration::from_millis(100));
    }
}

fn same_origin(left: &Uri, right: &Uri) -> bool {
    left.scheme() == right.scheme()
        && left
            .authority()
            .zip(right.authority())
            .is_some_and(|(left, right)| left.as_str().eq_ignore_ascii_case(right.as_str()))
}

pub(super) fn successful_data(body: &Value) -> Option<&Value> {
    success_code(&body["code"])
        .then(|| body.get("data"))
        .flatten()
}

fn success_code(code: &Value) -> bool {
    matches!(code.as_u64(), Some(0 | 200)) || matches!(code.as_str(), Some("0" | "200"))
}

pub(super) fn record_id(value: &Value) -> Option<String> {
    let id = value
        .as_u64()
        .map(|id| id.to_string())
        .or_else(|| value.as_str().map(str::trim).map(str::to_owned))?;
    (!id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)).then_some(id)
}

fn read_paper_content_id(url: &Uri, body: &Value) -> Result<Option<String>> {
    if !success_code(&body["code"]) {
        return Ok(None);
    }
    // The first content read can legitimately return null for a new draft.
    let data = &body["data"];
    let axum::extract::Query(query) =
        axum::extract::Query::<Vec<(String, String)>>::try_from_uri(url)?;
    let mut ids = query
        .into_iter()
        .filter(|(key, _)| matches!(key.as_str(), "paperId" | "paper_id"))
        .filter_map(|(_, id)| record_id(&Value::String(id)))
        .chain(
            ["paperId", "paper_id", "paperID"]
                .iter()
                .filter_map(|key| record_id(&data[*key])),
        );
    let id = ids.next();
    ensure!(
        ids.all(|other| Some(&other) == id.as_ref()),
        "平台试卷回读返回了不同的编号"
    );
    Ok(id.filter(|id| !id.is_empty()))
}

pub(super) fn list_contains(
    body: &Value,
    name: &str,
    id: &str,
    title_keys: &[&str],
    id_keys: &[&str],
) -> bool {
    successful_data(body)
        .and_then(list_rows)
        .is_some_and(|rows| {
            matching_rows(rows, name, title_keys, id_keys)
                .any(|record| record.as_deref() == Some(id))
        })
}

fn list_rows(data: &Value) -> Option<&[Value]> {
    data.as_array()
        .or_else(|| data["list"].as_array())
        .or_else(|| data["records"].as_array())
        .or_else(|| data["rows"].as_array())
        .map(Vec::as_slice)
}

fn matching_rows<'a>(
    rows: &'a [Value],
    name: &'a str,
    title_keys: &'a [&str],
    id_keys: &'a [&str],
) -> impl Iterator<Item = Option<String>> + 'a {
    rows.iter().filter_map(move |record| {
        title_keys
            .iter()
            .any(|key| record[*key].as_str().map(str::trim) == Some(name.trim()))
            .then(|| id_keys.iter().find_map(|key| record_id(&record[*key])))
    })
}

pub(super) fn lookup_result(
    body: &Value,
    name: &str,
    title_keys: &[&str],
    id_keys: &[&str],
) -> Option<EntryLookup> {
    let data = successful_data(body)?;
    let rows = list_rows(data)?;
    let total = ["total", "totalCount", "count"].iter().find_map(|key| {
        let total = &data[*key];
        total.as_u64().or_else(|| total.as_str()?.parse().ok())
    });
    let mut matches = matching_rows(rows, name, title_keys, id_keys);
    let first = matches.next();
    Some(if matches.next().is_some() {
        EntryLookup::MultipleMatches
    } else if total.is_none_or(|total| total > rows.len() as u64) && !data.is_array() {
        EntryLookup::Incomplete
    } else if let Some(record_id) = first {
        EntryLookup::Found { record_id }
    } else {
        EntryLookup::NotFound
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn paper_content_requires_success_and_matching_identifiers() -> Result<()> {
        let url =
            "https://api.lexuejun.cn/admin-api/system/paper/content/get?paperId=42".parse()?;
        assert_eq!(
            read_paper_content_id(&url, &json!({"code": 200, "data": {"paperId": 42}}))?,
            Some("42".to_owned())
        );
        assert_eq!(
            read_paper_content_id(&url, &json!({"code": 0, "data": null}))?.as_deref(),
            Some("42")
        );
        assert!(
            read_paper_content_id(&url, &json!({"code": 200, "data": {"paperId": 43}})).is_err()
        );
        let conflicting =
            "https://api.lexuejun.cn/admin-api/system/paper/content/get?paperId=42&paperId=43"
                .parse()?;
        assert!(read_paper_content_id(&conflicting, &json!({"code": 0, "data": null})).is_err());
        assert_eq!(
            read_paper_content_id(&url, &json!({"code": 500, "data": {"paperId": 42}}))?,
            None
        );
        Ok(())
    }

    #[test]
    fn list_record_must_match_exact_id_and_title_on_same_row() {
        let body = json!({"code": 200, "data": {"list": [
            {"id": 142, "title": "同名试卷"},
            {"id": 42, "title": "同名试卷（旧）"},
            {"id": 43, "title": "同名试卷"}
        ]}});
        let contains = |id| list_contains(&body, "同名试卷", id, &["title"], &["id"]);
        assert!(contains("43"));
        assert!(!contains("42"));
        assert!(!contains("4"));
    }

    #[test]
    fn lookup_distinguishes_missing_duplicate_and_incomplete_results() {
        let lookup = |body| lookup_result(&body, "试卷", PAPER_TITLES, PAPER_IDS);
        assert_eq!(
            lookup(json!({"code":0,"data":{"list":[],"total":0}})),
            Some(EntryLookup::NotFound)
        );
        assert_eq!(
            lookup(json!({"code":0,"data":{"list":[{"id":7,"title":"试卷"}],"total":1}})),
            Some(EntryLookup::Found {
                record_id: Some("7".to_owned())
            }),
        );
        assert_eq!(
            lookup(json!({"code":0,"data":{"list":[{"id":7,"title":"试卷"}],"total":3}})),
            Some(EntryLookup::Incomplete),
        );
        assert_eq!(
            lookup(
                json!({"code":0,"data":{"list":[{"id":7,"title":"试卷"},{"id":8,"title":"试卷"}],"total":2}})
            ),
            Some(EntryLookup::MultipleMatches),
        );
    }
}
