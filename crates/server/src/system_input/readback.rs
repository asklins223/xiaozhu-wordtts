use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{EntryKind, EntryLookup, EntryUnit, Job, PaperCategory};

use super::feedback;
use super::paper::{CONTENT_STEP, NEXT_TO_CONTENT, field_component, verify_saved_groups};
use crate::browser::{Browser, Page, text_control};
use crate::store::Store;

// 回读阶段内容早已提交，超时不能再说“未提交新的录入内容”。
const READY_TIMEOUT: &str = "等待页面就绪超时，录入内容可能已保存，请在平台核对";

pub(super) fn lookup(store: &Store, kind: EntryKind, name: &str) -> Result<EntryLookup> {
    let url = match kind {
        EntryKind::Paper => super::paper::PAPER_LIST,
        EntryKind::Textbook => super::textbook::TEXTBOOK_LIST,
    };
    let mut browser = Browser::open(&store.root.join("browser-profile"), url)?;
    let result = lookup_at(&mut browser.page(), url, kind, name);
    let _ = browser.close();
    result
}

fn lookup_at(page: &mut Page<'_>, url: &str, kind: EntryKind, name: &str) -> Result<EntryLookup> {
    let (ready, field, path, titles, ids) = match kind {
        EntryKind::Paper => (
            "新增试卷",
            "试卷名称",
            feedback::PAPER_LIST,
            feedback::PAPER_TITLES,
            feedback::PAPER_IDS,
        ),
        EntryKind::Textbook => (
            "新增课文",
            "课文名称",
            feedback::TEXTBOOK_LIST,
            feedback::TEXTBOOK_TITLES,
            feedback::TEXTBOOK_IDS,
        ),
    };
    super::auth::wait_for_page(page, url, ready, READY_TIMEOUT)?;
    fill_placeholder(page, field, name)?;
    page.clear_events();
    match kind {
        EntryKind::Paper => page.click_text("查询")?,
        EntryKind::Textbook => page.press_enter()?,
    }
    feedback::wait_for_response(
        page,
        url,
        &["GET"],
        |candidate| candidate == path,
        Duration::from_secs(if cfg!(test) { 5 } else { 30 }),
        |uri, body| {
            if feedback::name_query_matches(uri, name)? {
                Ok(feedback::lookup_result(body, name, titles, ids))
            } else {
                Ok(None)
            }
        },
    )
    .context("没有收到平台的名称查询结果")
}

pub(super) fn textbook(
    page: &mut Page<'_>,
    url: &str,
    name: &str,
    saved_id: &str,
    timeout: Duration,
) -> Result<()> {
    page.navigate(url)?;
    super::auth::wait_for_page(page, url, "新增课文", READY_TIMEOUT)?;
    page.clear_events();
    fill_placeholder(page, "课文名称", name)?;
    page.press_enter()?;
    feedback::wait_for_response(
        page,
        url,
        &["GET"],
        |path| path == feedback::TEXTBOOK_LIST,
        timeout,
        |uri, body| {
            let found = feedback::name_query_matches(uri, name)?
                && feedback::list_contains(
                    body,
                    name,
                    saved_id,
                    feedback::TEXTBOOK_TITLES,
                    feedback::TEXTBOOK_IDS,
                );
            Ok(found.then_some(()))
        },
    )
    .with_context(|| format!("课文列表未回读到平台编号 {saved_id}"))
}

pub(super) fn paper(
    page: &mut Page<'_>,
    url: &str,
    job: &Job,
    unit: &EntryUnit,
    name: &str,
    saved_id: &str,
    timeout: Duration,
) -> Result<()> {
    open_paper(page, url, name, saved_id, None, timeout)?;
    let group = super::plan::group_for_unit(job, unit)?;
    verify_saved_groups(page, job, &group).context("保存后的试卷内容回读不一致")
}

pub(super) fn open_paper(
    page: &mut Page<'_>,
    url: &str,
    name: &str,
    saved_id: &str,
    category: Option<PaperCategory>,
    timeout: Duration,
) -> Result<()> {
    page.navigate(url)?;
    super::auth::wait_for_page(page, url, "新增试卷", READY_TIMEOUT)?;
    page.clear_events();
    fill_placeholder(page, "试卷名称", name)?;
    page.click_text("查询")?;
    let unique = feedback::paper_list_match(page, url, name, saved_id, timeout)
        .with_context(|| format!("试卷列表未回读到平台编号 {saved_id}"))?;
    let edit = paper_edit_button(name, saved_id, unique)?;
    wait_for(
        page,
        &format!("!!({edit})"),
        timeout,
        "找不到本次试卷的编辑入口",
    )?;
    page.clear_events();
    page.click_expression(&edit)?;
    reach_paper_content(page, category, timeout)?;
    feedback::paper_content_id(page, url, Some(saved_id), timeout)
        .context("无法确认打开的试卷是本次保存的记录")?;
    Ok(())
}

fn fill_placeholder(page: &mut Page<'_>, fragment: &str, value: &str) -> Result<()> {
    let fragment = serde_json::to_string(fragment)?;
    let expression = format!(
        "Array.from(document.querySelectorAll('input')).find(el => el.placeholder.includes({fragment}) && el.getBoundingClientRect().width > 0) || null"
    );
    page.fill_expression(&expression, value)
}

fn reach_paper_content(
    page: &mut Page<'_>,
    category: Option<PaperCategory>,
    timeout: Duration,
) -> Result<()> {
    let next = text_control(NEXT_TO_CONTENT)?;
    let content = serde_json::to_string(CONTENT_STEP)?;
    let has_content = format!("document.body.innerText.includes({content})");
    wait_for(
        page,
        &format!("{has_content} || !!({next})"),
        timeout,
        "试卷编辑页未就绪",
    )?;
    if page.eval(&has_content)?.as_bool() != Some(true) {
        if let Some(category) = category {
            let component = field_component("试卷分类");
            let actual = page.eval(&format!("({component})?.innerText || ''"))?;
            let actual = actual
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<String>();
            let expected = category.label().split_whitespace().collect::<String>();
            ensure!(
                actual.is_empty() || actual.contains(&expected),
                "已有试卷分类与录入目标「{}」不一致",
                category.label()
            );
        }
        page.click_expression(&next)?;
        wait_for(page, &has_content, timeout, "无法打开试卷内容")?;
    }
    Ok(())
}

fn paper_edit_button(name: &str, saved_id: &str, unique: bool) -> Result<String> {
    let name = serde_json::to_string(name.trim())?;
    let id = serde_json::to_string(saved_id)?;
    Ok(format!(
        r#"(() => {{
            const visible = el => el.getBoundingClientRect().width > 0
                && el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility !== 'hidden';
            const hasText = (row, text) => Array.from(row.querySelectorAll('*'))
                .some(el => visible(el) && el.innerText?.trim() === text);
            const idAttributes = ['data-paper-id', 'data-paperid', 'data-id', 'data-row-key', 'data-key'];
            const idSelector = idAttributes.map(attribute => '[' + attribute + ']').join(',');
            const ids = row => [row, ...row.querySelectorAll(idSelector)]
                .flatMap(el => idAttributes.map(attribute => el.getAttribute(attribute)?.trim()).filter(Boolean));
            const edit = row => Array.from(row.querySelectorAll('button,a,[role=button],span'))
                .find(el => visible(el) && el.innerText?.trim() === '编辑');
            const rows = Array.from(document.querySelectorAll('.el-table__row'))
                .filter(row => visible(row) && hasText(row, {name}));
            const matching = rows.find(row => (ids(row).includes({id}) || hasText(row, {id})) && edit(row));
            if (matching) return edit(matching);
            // Some tables hide the ID. Only use a name if the fresh list
            // response established that it is unique.
            if ({unique} && rows.length === 1 && ids(rows[0]).length === 0) return edit(rows[0]) || null;
            return null;
        }})()"#
    ))
}

fn wait_for(page: &mut Page<'_>, expression: &str, timeout: Duration, error: &str) -> Result<()> {
    let started = Instant::now();
    loop {
        if page.eval(expression)?.as_bool() == Some(true) {
            return Ok(());
        }
        ensure!(started.elapsed() < timeout, "{error}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn platform_lookup_searches_by_name_without_opening_an_editor() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/", listener.local_addr()?);
        let stop = AtomicBool::new(false);
        let writes = AtomicUsize::new(0);
        thread::scope(|scope| -> Result<()> {
            scope.spawn(|| {
                while !stop.load(Ordering::Acquire) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buffer = [0; 4096];
                    let count = stream.read(&mut buffer).unwrap_or(0);
                    if count == 0 {
                        continue;
                    }
                    let request = String::from_utf8_lossy(&buffer[..count]);
                    if request.starts_with("POST ") {
                        writes.fetch_add(1, Ordering::Relaxed);
                    }
                    let (mime, body) = if request.starts_with("GET /admin-api/system/paper/page") {
                        ("application/json; charset=utf-8", r#"{"code":200,"data":{"total":1,"list":[{"id":23,"title":"检查稿"}]}}"#)
                    } else {
                        ("text/html; charset=utf-8", r#"<!doctype html>
                          <input placeholder="请输入试卷名称">
                          <button onclick="fetch('/new',{method:'POST'})">新增试卷</button>
                          <button onclick="fetch('/edit',{method:'POST'})">编辑</button>
                          <button onclick="fetch('/admin-api/system/paper/page?title='+encodeURIComponent(document.querySelector('input').value))">查询</button>"#)
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            let result = (|| -> Result<()> {
                let directory = tempfile::tempdir()?;
                let mut browser = Browser::open_headless(directory.path(), &url)?;
                let result = lookup_at(&mut browser.page(), &url, EntryKind::Paper, "检查稿");
                browser.close()?;
                ensure!(
                    result?
                        == EntryLookup::Found {
                            record_id: Some("23".into())
                        },
                    "只读查询未匹配平台编号"
                );
                Ok(())
            })();
            stop.store(true, Ordering::Release);
            result
        })?;
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        Ok(())
    }
}
