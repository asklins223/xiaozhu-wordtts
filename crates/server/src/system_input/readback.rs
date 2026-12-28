use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{EntryKind, EntryLookup, PaperCategory, TextbookUnitConfig};

use super::feedback;
use super::paper::{CONTENT_STEP, NEXT_TO_CONTENT, field_component};
use crate::browser::{Browser, Page, RateLimited, text_control};
use crate::store::Store;

// 回读阶段内容早已提交，超时不能再说“未提交新的录入内容”。
const READY_TIMEOUT: &str = "等待页面就绪超时，录入内容可能已保存，请在平台核对";

pub(super) fn lookup(
    store: &Store,
    kind: EntryKind,
    names: &[&str],
    known_id: Option<&str>,
) -> Result<EntryLookup> {
    let url = match kind {
        EntryKind::Paper => super::paper::PAPER_LIST,
        EntryKind::Textbook => super::textbook::TEXTBOOK_LIST,
    };
    let mut browser = Browser::open(&store.root.join("browser-profile"), url)?;
    let result = lookup_names_at(&mut browser.page(), url, kind, names, known_id);
    let _ = browser.close();
    result
}

pub(super) fn lookup_names_at(
    page: &mut Page<'_>,
    url: &str,
    kind: EntryKind,
    names: &[&str],
    known_id: Option<&str>,
) -> Result<EntryLookup> {
    let mut found = None;
    for name in names {
        match lookup_at(page, url, kind, name)? {
            EntryLookup::NotFound => {}
            EntryLookup::Found {
                record_id: Some(id),
            } => {
                if found.as_ref().is_some_and(|known| known != &id) {
                    return Ok(EntryLookup::MultipleMatches);
                }
                found = Some(id);
            }
            uncertain => return Ok(uncertain),
        }
    }
    if found.is_none()
        && let (EntryKind::Paper, [name], Some(id)) = (kind, names, known_id)
        && let Some(compact) = compact_unit_name(name)
    {
        return lookup_compact_paper(page, url, &compact, id);
    }
    Ok(
        found.map_or(EntryLookup::NotFound, |id| EntryLookup::Found {
            record_id: Some(id),
        }),
    )
}

// 原任务的「人教九上-U-8-3」在乐学中可能已命名为「人教九上-U8-3」。
fn compact_unit_name(name: &str) -> Option<String> {
    let (prefix, suffix) = name.rsplit_once("-U-")?;
    let unit = suffix.split('-').next()?;
    if prefix.is_empty() || unit.is_empty() || !unit.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("{prefix}-U{suffix}"))
}

// 仅在原名查无结果、任务已记录编号时补查。保留多条或不完整结果的核对状态。
fn lookup_compact_paper(
    page: &mut Page<'_>,
    url: &str,
    compact: &str,
    id: &str,
) -> Result<EntryLookup> {
    Ok(match lookup_at(page, url, EntryKind::Paper, compact)? {
        EntryLookup::Found {
            record_id: Some(record),
        } if record != id => EntryLookup::NotFound,
        result => result,
    })
}

fn lookup_at(page: &mut Page<'_>, url: &str, kind: EntryKind, name: &str) -> Result<EntryLookup> {
    let (ready, field, titles, ids) = match kind {
        EntryKind::Paper => (
            "新增试卷",
            "试卷名称",
            feedback::PAPER_TITLES,
            feedback::PAPER_IDS,
        ),
        EntryKind::Textbook => (
            "新增课文",
            "课文名称",
            feedback::TEXTBOOK_TITLES,
            feedback::TEXTBOOK_IDS,
        ),
    };
    let query = |page: &mut Page<'_>| {
        super::auth::wait_for_page(page, url, ready, READY_TIMEOUT)?;
        fill_placeholder(page, field, name)?;
        super::pacing::before_read(page)?;
        page.clear_events();
        match kind {
            EntryKind::Paper => page.click_text("查询")?,
            EntryKind::Textbook => search_textbook(page)?,
        }
        feedback::wait_for_response(
            page,
            url,
            &["GET"],
            |path| match kind {
                EntryKind::Paper => path == feedback::PAPER_LIST,
                EntryKind::Textbook => feedback::is_textbook_list(path),
            },
            Duration::from_secs(if cfg!(test) { 5 } else { 20 }),
            |uri, body| {
                if !feedback::name_query_matches(uri, name)? {
                    return Ok(None);
                }
                ensure!(
                    feedback::successful_data(body).is_some(),
                    "乐学名称查询返回异常"
                );
                Ok(feedback::lookup_result(body, name, titles, ids))
            },
        )
        .context("没有收到平台的名称查询结果")
    };
    match query(page) {
        Ok(result) => Ok(result),
        Err(error) if error.is::<RateLimited>() => Err(error),
        Err(error) => {
            page.check_control()?;
            ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
            // A failed list search can leave the platform at page zero.
            // Reopening the list is read-only and resets its pagination.
            page.set_control_feedback(false);
            super::pacing::before_read(page)?;
            page.call("Page.reload", serde_json::json!({}))?;
            query(page).with_context(|| format!("重新查询失败，首次错误为 {error:#}"))
        }
    }
}

pub(super) fn textbook(
    page: &mut Page<'_>,
    url: &str,
    target: &TextbookUnitConfig,
    saved_id: &str,
    timeout: Duration,
) -> Result<()> {
    navigate_list(page, url, super::textbook::EDITOR_STEPS)?;
    super::auth::wait_for_page(page, url, "新增课文", READY_TIMEOUT)?;
    // Use the fresh list returned after saving when it contains the record.
    // Some builds search only the displayed English name, so the next search
    // probes both names and verifies the exact title and the saved ID.
    let names = [target.name_en.trim(), target.name_zh.trim()];
    let contains_record = |body: &serde_json::Value| {
        names.iter().any(|name| {
            feedback::list_contains(
                body,
                name,
                saved_id,
                feedback::TEXTBOOK_TITLES,
                feedback::TEXTBOOK_IDS,
            )
        })
    };
    let verify = |page: &mut Page<'_>, keyword: Option<&str>, limit: Duration| {
        feedback::wait_for_response(
            page,
            url,
            &["GET"],
            feedback::is_textbook_list,
            limit,
            |uri, body| {
                if contains_record(body) {
                    return Ok(Some(true));
                }
                if let Some(keyword) = keyword
                    && feedback::name_query_matches(uri, keyword)?
                {
                    ensure!(
                        feedback::successful_data(body).is_some(),
                        "乐学课文查询返回异常"
                    );
                    return Ok(Some(false));
                }
                Ok(None)
            },
        )
    };
    match verify(page, None, timeout.min(Duration::from_millis(900))) {
        Ok(true) => return Ok(()),
        Err(error) if error.is::<RateLimited>() => return Err(error),
        _ => {}
    }
    for keyword in names.into_iter().filter(|name| !name.is_empty()) {
        fill_placeholder(page, "课文名称", keyword)?;
        super::pacing::before_read(page)?;
        page.clear_events();
        search_textbook(page)?;
        match verify(page, Some(keyword), timeout.min(Duration::from_secs(20))) {
            Ok(true) => return Ok(()),
            Err(error) if error.is::<RateLimited>() => return Err(error),
            _ => {}
        }
        page.check_control()?;
        ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
    }
    anyhow::bail!("课文列表未回读到平台编号 {saved_id}")
}

fn search_textbook(page: &mut Page<'_>) -> Result<()> {
    let query = text_control("查询")?;
    if page.eval(&format!("!!({query})"))?.as_bool() == Some(true) {
        page.click_expression(&query)
    } else {
        page.press_enter()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TextbookDraftContent {
    Empty,
    Present,
    Unverified,
}

pub(super) fn open_textbook(
    page: &mut Page<'_>,
    url: &str,
    target: &TextbookUnitConfig,
    saved_id: &str,
    timeout: Duration,
) -> Result<TextbookDraftContent> {
    navigate_list(page, url, super::textbook::EDITOR_STEPS)?;
    super::auth::wait_for_page(page, url, "新增课文", READY_TIMEOUT)?;
    let names = [target.name_zh.trim(), target.name_en.trim()];
    let mut found = None;
    for (index, name) in names.iter().copied().enumerate() {
        if name.is_empty() || names[..index].contains(&name) {
            continue;
        }
        fill_placeholder(page, "课文名称", name)?;
        super::pacing::before_read(page)?;
        page.clear_events();
        search_textbook(page)?;
        found = feedback::wait_for_response(
            page,
            url,
            &["GET"],
            feedback::is_textbook_list,
            timeout,
            |uri, body| {
                if !feedback::name_query_matches(uri, name)? {
                    return Ok(None);
                }
                ensure!(
                    feedback::successful_data(body).is_some(),
                    "乐学课文查询返回异常"
                );
                let titles = feedback::TEXTBOOK_TITLES;
                let ids = feedback::TEXTBOOK_IDS;
                let matching = names
                    .iter()
                    .any(|title| feedback::list_contains(body, title, saved_id, titles, ids));
                let unique = matches!(
                    feedback::lookup_result(body, name, titles, ids),
                    Some(EntryLookup::Found { record_id: Some(record) }) if record == saved_id
                );
                Ok(Some(matching.then_some(unique)))
            },
        )?;
        if found.is_some() {
            break;
        }
    }
    let unique =
        found.with_context(|| format!("课文列表中没有找到要继续录入的课文编号 {saved_id}"))?;
    let edit = record_edit_button(&names, saved_id, unique)?;
    wait_for(
        page,
        &format!("!!({edit})"),
        timeout,
        "找不到本次课文的编辑入口",
    )?;
    page.clear_events();
    page.click_expression(&edit)?;
    feedback::wait_for_response(
        page,
        url,
        &["GET"],
        |path| {
            matches!(
                path,
                "/admin-api/system/text/get" | "/admin-api/system/textbook/get"
            )
        },
        timeout,
        |_, body| {
            let Some(data) = feedback::successful_data(body) else {
                return Ok(None);
            };
            ensure!(
                feedback::TEXTBOOK_IDS
                    .iter()
                    .any(|key| feedback::record_id(&data[*key]).as_deref() == Some(saved_id))
                    && feedback::TEXTBOOK_TITLES.iter().any(|key| data[*key]
                        .as_str()
                        .map(str::trim)
                        .is_some_and(|title| !title.is_empty() && names.contains(&title))),
                "打开的课文与本次录入的名称或编号不一致"
            );
            let collections: Vec<_> = ["sentences", "paragraphs", "items"]
                .iter()
                .filter_map(|key| data[*key].as_array())
                .collect();
            let content = if collections.is_empty() {
                TextbookDraftContent::Unverified
            } else if collections.iter().all(|rows| rows.is_empty()) {
                TextbookDraftContent::Empty
            } else {
                TextbookDraftContent::Present
            };
            Ok(Some(content))
        },
    )
    .context("无法确认打开的是本次录入的原课文")
}

pub(super) fn open_paper(
    page: &mut Page<'_>,
    url: &str,
    name: &str,
    saved_id: &str,
    category: Option<PaperCategory>,
    timeout: Duration,
) -> Result<bool> {
    navigate_list(page, url, &[CONTENT_STEP, NEXT_TO_CONTENT])?;
    super::auth::wait_for_page(page, url, "新增试卷", READY_TIMEOUT)?;
    fill_placeholder(page, "试卷名称", name)?;
    super::pacing::before_read(page)?;
    page.clear_events();
    page.click_text("查询")?;
    let matched = feedback::paper_list_match(page, url, name, saved_id, timeout)
        .with_context(|| format!("试卷列表未回读到平台编号 {saved_id}"))?;
    let edit = match matched {
        feedback::PaperMatch::NotFound => {
            let compact = compact_unit_name(name)
                .with_context(|| format!("试卷列表未回读到平台编号 {saved_id}"))?;
            ensure!(
                matches!(
                    lookup_compact_paper(page, url, &compact, saved_id)?,
                    EntryLookup::Found { record_id: Some(_) }
                ),
                "试卷列表未唯一匹配平台编号 {saved_id}"
            );
            record_edit_button(&[&compact], saved_id, true)?
        }
        feedback::PaperMatch::Unique => record_edit_button(&[name], saved_id, true)?,
        feedback::PaperMatch::ById => record_edit_button(&[name], saved_id, false)?,
    };
    wait_for(
        page,
        &format!("!!({edit})"),
        timeout,
        "找不到本次试卷的编辑入口",
    )?;
    page.clear_events();
    page.click_expression(&edit)
        .context("无法点击本次试卷的编辑入口")?;
    reach_paper_content(page, category, timeout)?;
    feedback::paper_content(page, url, Some(saved_id), timeout)
        .map(|(_, empty)| empty)
        .context("无法确认打开的试卷是本次保存的记录")
}

pub(super) fn navigate_list(page: &mut Page<'_>, url: &str, editor_steps: &[&str]) -> Result<()> {
    let editors = serde_json::to_string(editor_steps)?;
    let list = serde_json::to_string(url)?;
    let same_route_editor = format!(
        "location.href === {list} && {editors}.some(step => document.body?.innerText.includes(step))"
    );
    if page.eval(&same_route_editor)?.as_bool() == Some(true) {
        // The editor and the list share a hash route. Navigating to that same
        // URL again leaves the saved editor open instead of reopening the list.
        page.set_control_feedback(false);
        page.call("Page.reload", serde_json::json!({}))?;
    } else {
        page.navigate(url)?;
    }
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
        if wait_for(
            page,
            &has_content,
            Duration::from_secs(2),
            "试卷内容尚未挂载",
        )
        .is_err()
            && page.eval(&format!("!!({next})"))?.as_bool() == Some(true)
        {
            // Editing an identified record can leave its first step open while
            // the platform loads the form. Open the same editor after it settles.
            page.eval(&format!("({next})?.click()"))?;
        }
        wait_for(page, &has_content, timeout, "无法打开试卷内容")?;
    }
    Ok(())
}

fn record_edit_button(names: &[&str], saved_id: &str, unique: bool) -> Result<String> {
    let names: Vec<_> = names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .collect();
    let names = serde_json::to_string(&names)?;
    let id = serde_json::to_string(saved_id)?;
    Ok(format!(
        r#"(() => {{
            const visible = el => el.getBoundingClientRect().width > 0
                && el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility !== 'hidden';
            const hasText = (row, text) => Array.from(row.querySelectorAll('*'))
                .some(el => visible(el) && el.innerText?.trim() === text);
            const idAttributes = ['data-paper-id', 'data-paperid', 'data-text-id', 'data-textid', 'data-id', 'data-row-key', 'data-key'];
            const idSelector = idAttributes.map(attribute => '[' + attribute + ']').join(',');
            const ids = row => [row, ...row.querySelectorAll(idSelector)]
                .flatMap(el => idAttributes.map(attribute => el.getAttribute(attribute)?.trim()).filter(Boolean));
            const edit = row => Array.from(row.querySelectorAll('button,a,[role=button],span,.modifyBtn'))
                .find(el => visible(el) && el.innerText?.trim() === '编辑');
            const rows = Array.from(document.querySelectorAll('.el-table__row'))
                .filter(row => visible(row) && {names}.some(name => hasText(row, name)));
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
    use wordtts_protocol::{
        EntryUnit, InputRunStatus, InputUnitStatus, PaperConfig, SystemInputConfig,
        SystemInputPlan, SystemInputState,
    };

    #[test]
    fn compact_name_only_joins_the_numeric_unit() {
        assert_eq!(
            compact_unit_name("人教九上-U-8-3").as_deref(),
            Some("人教九上-U8-3")
        );
        assert_eq!(
            compact_unit_name("人教八上-U-10").as_deref(),
            Some("人教八上-U10")
        );
        for title in [
            "人教九上-U8-3",
            "人教九上-U-综合-3",
            "人教九上-U--3",
            "人教九上-8-3",
        ] {
            assert_eq!(compact_unit_name(title), None);
        }
    }

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn platform_lookup_searches_by_name_without_opening_an_editor() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/#/resource/exam", listener.local_addr()?);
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
                        let request_uri: Option<tungstenite::http::Uri> = request.split_whitespace().nth(1).and_then(|uri| uri.parse().ok());
                        let title = ["检查稿", "联查 · 草稿甲", "联查 · 草稿乙", "人教九上-U8-3"]
                            .into_iter().enumerate().find(|(_, title)| request_uri.as_ref().is_some_and(|uri| feedback::name_query_matches(uri, title).unwrap_or(false)));
                        let rows: Vec<_> = title.into_iter().map(|(index, title)| serde_json::json!({"id":23+index,"title":title})).collect();
                        ("application/json; charset=utf-8", serde_json::json!({"code":200,"data":{"total":rows.len(),"list":rows}}).to_string())
                    } else if request.starts_with("GET /admin-api/system/paper/content/get?paperId=26") {
                        ("application/json; charset=utf-8", r#"{"code":200,"data":null}"#.to_owned())
                    } else {
                        ("text/html; charset=utf-8", r#"<!doctype html>
                          <input placeholder="请输入试卷名称">
                          <button onclick="fetch('/new',{method:'POST'})">新增试卷</button>
                          <button onclick="fetch('/edit',{method:'POST'})">编辑</button>
                          <div class="el-table__row" id="unit" hidden><span>人教九上-U8-3</span>
                          <button onclick="fetch('/admin-api/system/paper/content/get?paperId=26');document.body.append('第二步：录入试卷内容')">编辑</button></div>
                          <div class="tipContent" style="position:fixed;inset:0;background:#fff">页码最小值为 1 <button onclick="this.parentElement.remove()">确定</button></div>
                          <button onclick="const name=document.querySelector('input').value;document.querySelector('#unit').hidden=name!=='人教九上-U8-3';fetch('/admin-api/system/paper/page?title='+encodeURIComponent(name))">查询</button>"#.to_owned())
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
                let mut page = browser.page();
                page.wait_for_text_timeout("新增试卷", Duration::from_secs(5))?;
                let editor = serde_json::to_string(CONTENT_STEP)?;
                page.eval(&format!("document.body.append({editor})"))?;
                navigate_list(&mut page, &url, &[CONTENT_STEP, NEXT_TO_CONTENT])?;
                wait_for(
                    &mut page,
                    &format!(
                        "document.readyState === 'complete' && !document.body.innerText.includes({editor})"
                    ),
                    Duration::from_secs(5),
                    "原试卷编辑器未退出",
                )?;
                ensure!(
                    lookup_at(&mut page, &url, EntryKind::Paper, "检查稿")?
                        == EntryLookup::Found {
                            record_id: Some("23".into())
                        },
                    "只读查询未匹配平台编号"
                );
                verify_whole_batch_preflight(&mut page, &url, directory.path())?;
                let paper = "人教九上-U-8-3";
                for known in [None, Some("99")] {
                    assert_eq!(
                        lookup_names_at(&mut page, &url, EntryKind::Paper, &[paper], known)?,
                        EntryLookup::NotFound,
                    );
                }
                assert_eq!(
                    lookup_names_at(&mut page, &url, EntryKind::Paper, &[paper], Some("26"))?,
                    EntryLookup::Found {
                        record_id: Some("26".into())
                    }
                );
                assert_eq!(
                    page.eval(&format!("document.body.innerText.includes({editor})"))?,
                    false
                );
                assert!(open_paper(
                    &mut page,
                    &url,
                    paper,
                    "26",
                    None,
                    Duration::from_secs(5)
                )?);
                browser.close()?;
                Ok(())
            })();
            stop.store(true, Ordering::Release);
            result
        })?;
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        Ok(())
    }

    fn verify_whole_batch_preflight(
        page: &mut Page<'_>,
        url: &str,
        root: &std::path::Path,
    ) -> Result<()> {
        use crate::system_input::{
            finish_run, load, plan, preflight_batch, reconcile, save, tests::parsed_job,
        };
        use wordtts_protocol::ReconcileRequest;

        let store = Store::open(root.join("store"))?;
        let job = parsed_job("九上Unit1模仿朗读(1).docx")?;
        store.create(&job, Vec::new(), None, None)?;
        let plan = SystemInputPlan {
            kind: EntryKind::Paper,
            config: SystemInputConfig::Paper(PaperConfig {
                name: "联查".into(),
                category: PaperCategory::ListeningExam,
                entry_mode: Default::default(),
                province_id: String::new(),
                province_label: String::new(),
                city_id: String::new(),
                city_label: String::new(),
                district_ids: vec![],
                district_labels: vec![],
                stage_id: String::new(),
                stage_label: String::new(),
                grade_id: String::new(),
                grade_label: String::new(),
                year: 2026,
                answer_time_minutes: 20,
                template_id: String::new(),
                template_name: String::new(),
                paper_type_id: None,
                paper_type_label: None,
            }),
            units: ["没有同名", "草稿甲", "草稿乙"]
                .into_iter()
                .enumerate()
                .map(|(index, title)| EntryUnit {
                    id: index.to_string(),
                    title: title.into(),
                    group_path: vec![],
                    question_id: None,
                    segment_ids: vec![],
                })
                .collect(),
            audio_revision: job.generation,
            payload_hash: "fixture".into(),
            unit_payloads: Default::default(),
        };
        let mut units = plan::replan::units(&plan, None)?;
        for unit in &mut units[1..] {
            unit.attempts = 1;
            unit.external_draft = true;
        }
        let state = SystemInputState {
            version: 1,
            run_id: job.id,
            status: InputRunStatus::Running,
            units,
            plan,
        };
        save(&store, job.id, &state)?;
        assert!(!preflight_batch(&store, &job, page, url, &state)?);
        let found = load(&store, job.id)?.context("缺少预检状态")?;
        assert_eq!(found.units[0].status, InputUnitStatus::Pending);
        assert_eq!(found.units[1].observed_record_id.as_deref(), Some("24"));
        assert_eq!(found.units[2].observed_record_id.as_deref(), Some("25"));
        assert!(
            found.units[1..]
                .iter()
                .all(|unit| unit.status == InputUnitStatus::NeedsReconcile)
        );
        let waiting = finish_run(&store, job.id, Ok(()))?;
        let resume = |unit: &str, record: &str, version| ReconcileRequest {
            expected_version: version,
            unit_id: unit.into(),
            external_record_id: Some(record.into()),
            not_submitted: false,
            resume_existing: true,
        };
        assert!(reconcile(&store, job.id, resume("1", "99", waiting.version)).is_err());
        let first = reconcile(&store, job.id, resume("1", "24", waiting.version))?;
        assert!(!first.can_run());
        let ready = reconcile(&store, job.id, resume("2", "25", first.version))?;
        assert!(ready.can_run());
        assert!(
            ready.units[1..]
                .iter()
                .all(|unit| unit.external_draft && unit.status == InputUnitStatus::FailedRetryable)
        );
        Ok(())
    }
}
