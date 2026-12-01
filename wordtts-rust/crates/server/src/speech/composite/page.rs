//! 讯飞多人配音编辑器的页面操作：录入行、标注音色、插入停顿、提交作品。
//!
//! 所有操作都落在可见网页上，并且每次套用后都回读页面标记。选区、标记或
//! 停顿回读失败时直接失败，不猜测页面状态，也不增加计费提交。

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use wordtts_protocol::VoiceParams;

use super::BOUNDARY_MS;
use super::plan::{Row, Work};
use crate::browser::Page;

const VISIBLE_JS: &str = r#"const visible = el => { const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; };
const norm = value => String(value || '').replace(/\s+/g, '').toLowerCase();"#;

fn panel_expression() -> String {
    format!(
        r#"(() => {{
            {VISIBLE_JS}
            const search = root => root.querySelector('input[placeholder*="搜索主播"],input[placeholder*="输入主播名称"]');
            const roots = Array.from(document.querySelectorAll('div.fixed, [role="dialog"], .ant-modal')).filter(visible);
            for (const root of roots) {{
                if (!search(root)) continue;
                const buttons = Array.from(root.querySelectorAll('button,[role="button"]'));
                if (buttons.some(button => norm(button.innerText) === '使用')) return root;
            }}
            return null;
        }})()"#
    )
}

fn search_input_expression(panel: &str) -> String {
    format!(
        "(() => {{ const panel = ({panel}); return panel ? panel.querySelector('input[placeholder*=\"搜索主播\"],input[placeholder*=\"输入主播名称\"]') : null; }})()"
    )
}

fn card_expression(panel: &str, name: &str) -> Result<String> {
    let name = serde_json::to_string(name)?;
    Ok(format!(
        r#"(() => {{
            {VISIBLE_JS}
            const panel = ({panel});
            if (!panel) return null;
            const wanted = norm({name});
            const controls = Array.from(panel.querySelectorAll('button,[role="button"],[data-speaker-id],.cursor-pointer')).filter(visible);
            const candidates = [];
            for (const el of controls) {{
                if (el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
                const text = norm(el.innerText);
                const alt = norm(el.querySelector('img[alt]')?.getAttribute('alt'));
                const label = norm((el.querySelector('p,strong,[class*="name"],[class*="title"]')?.textContent) || '');
                if (!text && !alt) continue;
                if (text.includes('使用') || text === '多人配音') continue;
                if (!(text.includes(wanted) || alt.includes(wanted) || label.includes(wanted))) continue;
                candidates.push({{ el, exact: Number(label === wanted || alt === wanted || text === wanted), card: Number(el.tagName !== 'BUTTON') }});
            }}
            candidates.sort((left, right) => right.exact - left.exact || right.card - left.card);
            return candidates[0]?.el || null;
        }})()"#
    ))
}

fn param_expression(panel: &str, label: &str) -> String {
    let label = serde_json::to_string(label).unwrap_or_else(|_| "\"语速\"".into());
    format!(
        r#"(() => {{
            {VISIBLE_JS}
            const panel = ({panel});
            if (!panel) return null;
            const inputs = Array.from(panel.querySelectorAll('input.w-12, input[placeholder="数值"]')).filter(visible);
            if (inputs.length < 3) return null;
            const wanted = {label};
            for (const input of inputs) {{
                let node = input.parentElement;
                let fallback = null;
                while (node && node !== document.body) {{
                    const text = String(node.innerText || '').replace(/\s+/g, '');
                    const matched = ['语速', '语调', '音量'].find(item => text.includes(item));
                    if (matched && fallback === null) fallback = matched;
                    const count = node.querySelectorAll('input.w-12, input[placeholder="数值"]').length;
                    if (matched && count === 1) {{
                        if (matched === wanted) return input;
                        break;
                    }}
                    node = node.parentElement;
                }}
            }}
            const order = ['语速', '语调', '音量'];
            const index = order.indexOf(wanted);
            return index >= 0 ? inputs[index] : null;
        }})()"#
    )
}

fn control_expression(label: &str, scope: Option<&str>) -> Result<String> {
    let label = serde_json::to_string(label)?;
    let scope = scope.unwrap_or("document");
    Ok(format!(
        r#"(() => {{
            {VISIBLE_JS}
            const scopeRoot = ({scope});
            if (!scopeRoot) return null;
            const wanted = norm({label});
            const controls = Array.from(scopeRoot.querySelectorAll('button,[role="button"],[data-speaker-id],.cursor-pointer')).filter(visible);
            return controls.find(el => !el.disabled && el.getAttribute('aria-disabled') !== 'true' && norm(el.innerText) === wanted) || null;
        }})()"#
    ))
}

fn rows_expression() -> &'static str {
    r#"(() => Array.from(document.querySelectorAll('.ssml-editor p')).map(p => {
        const clone = p.cloneNode(true);
        clone.querySelectorAll('.ssml-editor-placeholder').forEach(node => node.remove());
        return clone.innerText;
    }))()"#
}

fn selection_expression(first: usize, last: usize) -> String {
    format!(
        r#"(([firstIndex, lastIndex]) => {{
            const paragraphs = Array.from(document.querySelectorAll('.ssml-editor p'));
            const first = paragraphs[Number(firstIndex)];
            const last = paragraphs[Number(lastIndex)];
            if (!first || !last) return null;
            const isMetadata = node => Boolean(node?.parentElement?.closest('.ssml-tag, .ssml-editor-placeholder, [data-type="range_anchor"]'));
            const textNodes = root => {{
                const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
                const out = [];
                let current = walker.nextNode();
                while (current) {{
                    if (!isMetadata(current) && current.textContent?.trim()) out.push(current);
                    current = walker.nextNode();
                }}
                return out;
            }};
            const firstNodes = textNodes(first);
            const lastNodes = textNodes(last);
            if (!firstNodes.length || !lastNodes.length) return null;
            const editor = first.closest('.ssml-editor');
            if (!editor) return null;
            editor.focus();
            const range = document.createRange();
            range.setStart(firstNodes[0], 0);
            const lastNode = lastNodes[lastNodes.length - 1];
            range.setEnd(lastNode, lastNode.textContent?.length || 0);
            const selection = window.getSelection();
            if (!selection) return null;
            selection.removeAllRanges();
            selection.addRange(range);
            return {{ text: range.cloneContents().textContent || '' }};
        }})([{first}, {last}])"#
    )
}

fn marks_expression(indices: &[usize]) -> Result<String> {
    let indices = serde_json::to_string(indices)?;
    Ok(format!(
        r#"((indices) => indices.map(index => {{
            const paragraph = document.querySelectorAll('.ssml-editor p')[index];
            if (!paragraph) return {{ index, paragraph: false }};
            const marks = Array.from(paragraph.querySelectorAll('.ssml-text-mark-speaker'));
            const mark = marks[0];
            const content = mark ? Array.from(mark.querySelectorAll('span.range-annotation-content.speaker-content')).filter(el => !el.classList.contains('ssml-tag') && el.getAttribute('data-type') !== 'range_anchor') : [];
            return {{
                index,
                paragraph: true,
                markCount: marks.length,
                speakerId: mark?.getAttribute('data-speaker-id') || '',
                rate: mark?.getAttribute('data-rate') || '',
                pitch: mark?.getAttribute('data-pitch') || '',
                volume: mark?.getAttribute('data-volume') || '',
                contentCount: content.length,
                text: content.length === 1 ? (content[0].textContent || '') : '',
            }};
        }}))({indices})"#
    ))
}

fn pause_expression(boundaries: &[(usize, u32)]) -> Result<String> {
    let expected = serde_json::to_string(
        &boundaries
            .iter()
            .map(|(row, value)| json!({"row": row, "value": value.to_string()}))
            .collect::<Vec<_>>(),
    )?;
    Ok(format!(
        r#"((expected) => {{
            const normalize = raw => String(raw || '').replace(/\s+/g, '').toLowerCase();
            const parseDurations = raw => {{
                const text = normalize(raw);
                if (!text) return [];
                const values = [];
                for (const match of text.matchAll(/(?<![\d.])(\d+(?:\.\d+)?)(ms|毫秒|s|秒)(?!\w)/g)) {{
                    const number = Number(match[1]);
                    values.push((match[2] === 'ms' || match[2] === '毫秒') ? number : number * 1000);
                }}
                if (/^\d+(?:\.\d+)?$/.test(text)) {{
                    const number = Number(text);
                    values.push(number, number * 1000);
                }}
                return values.filter(Number.isFinite);
            }};
            const isTargetPause = (el, value) => {{
                const type = normalize(el.getAttribute('data-type'));
                const className = normalize(typeof el.className === 'string' ? el.className : '');
                if (!/break|pause|停顿/.test(`${{type}} ${{className}}`)) return false;
                const rawValues = [el.getAttribute('data-value'), el.getAttribute('data-duration'), el.getAttribute('data-ms'), el.getAttribute('data-time'), el.getAttribute('aria-label'), el.getAttribute('title'), el.textContent];
                return rawValues.some(raw => parseDurations(raw).some(duration => Math.round(duration) === Number(value)));
            }};
            const markerRoots = (paragraph, value) => {{
                const nodes = paragraph ? [paragraph, ...paragraph.querySelectorAll('*')] : [];
                const matches = nodes.filter(el => isTargetPause(el, value));
                return matches.filter(el => !matches.some(other => other !== el && other.contains(el)));
            }};
            const hasTextAfter = (paragraph, marker) => {{
                try {{
                    const range = document.createRange();
                    range.setStartAfter(marker);
                    range.setEnd(paragraph, paragraph.childNodes.length);
                    const fragment = range.cloneContents();
                    fragment.querySelectorAll('.ssml-tag, .ssml-editor-placeholder, [data-type="range_anchor"], [data-type="break"], [data-type="pause"], [class*="ssml-tag-break"], [class*="pause"], [class*="break"]').forEach(node => node.remove());
                    return Boolean(String(fragment.textContent || '').replace(/\s+/g, ''));
                }} catch (_error) {{
                    return true;
                }}
            }};
            const paragraphs = document.querySelectorAll('.ssml-editor p');
            return expected.map(({{ row, value }}) => {{
                const paragraph = paragraphs[row];
                const markers = markerRoots(paragraph, value);
                const atEndCount = markers.filter(marker => !hasTextAfter(paragraph, marker)).length;
                return {{ row, value, count: markers.length, atEndCount }};
            }}).filter(item => item.count !== 1 || item.atEndCount !== 1);
        }})({expected})"#
    ))
}

// 对齐旧版 page_scripts.DISMISS_LOCAL_DRAFT_PROMPT：持久化 profile 重新打开后
// 页面会先弹「发现本地缓存」拦截层，必须先处理，否则录入落空。
const DISMISS_LOCAL_DRAFT: &str = r#"() => {
const normalize = value => String(value || '').replace(/\s+/g, '').trim();
const visible = el => {
  const style = window.getComputedStyle(el);
  const rect = el.getBoundingClientRect();
  return style.display !== 'none' && style.visibility !== 'hidden' && style.opacity !== '0'
    && rect.width > 0 && rect.height > 0;
};
const roots = [];
for (const element of document.querySelectorAll('body *')) {
  if (!visible(element)) continue;
  const text = normalize(element.innerText || element.textContent || '');
  const cacheNotice = text.includes('发现本地缓存') || text.includes('检测到本地编辑缓存') || text.includes('本地编辑缓存');
  const recoveryChoice = text.includes('恢复本地缓存') || text.includes('是否恢复') || text.includes('空白开始') || text.includes('使用云端缓存');
  if (!cacheNotice || !recoveryChoice) continue;
  roots.push({element, size: text.length});
}
roots.sort((left, right) => left.size - right.size);
for (const {element} of roots) {
  for (const control of element.querySelectorAll('button,[role="button"],[tabindex]')) {
    if (!visible(control)) continue;
    if (control.disabled || control.getAttribute('aria-disabled') === 'true') continue;
    const label = normalize(control.innerText || control.textContent || '');
    if (label === '空白开始' || label === '从空白开始' || label === '新建空白'
        || label === '不恢复缓存' || label === '使用云端缓存') {
      control.click();
      return 'clicked';
    }
  }
}
return roots.length ? 'blocked' : 'none';
}"#;

pub(crate) fn normalize_text(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

fn read_rows(page: &mut Page<'_>) -> Result<Vec<String>> {
    let values = page.eval(rows_expression())?;
    Ok(values
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row.as_str().unwrap_or_default().trim().to_owned())
                .collect()
        })
        .unwrap_or_default())
}

fn wait_until(
    mut check: impl FnMut() -> Result<bool>,
    timeout: Duration,
    interval: Duration,
    label: &str,
) -> Result<()> {
    let started = Instant::now();
    loop {
        if check()? {
            return Ok(());
        }
        if started.elapsed() >= timeout {
            bail!("{label}");
        }
        thread::sleep(interval);
    }
}

fn click_control(page: &mut Page<'_>, label: &str, panel: Option<&str>) -> Result<()> {
    let expression = control_expression(label, panel)?;
    ensure!(
        page.eval(&format!("!!({expression})"))?.as_bool() == Some(true),
        "页面上找不到可用的「{label}」按钮"
    );
    page.click_expression(&expression)?;
    Ok(())
}

fn editor_element(page: &mut Page<'_>) -> Result<()> {
    page.click_expression("document.querySelector('.ssml-editor')")?;
    Ok(())
}

fn dismiss_local_draft(page: &mut Page<'_>) -> Result<()> {
    let result = page.eval(&format!("({DISMISS_LOCAL_DRAFT})()"))?;
    ensure!(
        result.as_str() != Some("blocked"),
        "讯飞页面被本地编辑缓存弹窗遮挡"
    );
    Ok(())
}

pub(crate) fn clear_editor(page: &mut Page<'_>) -> Result<()> {
    dismiss_local_draft(page)?;
    let _ = page.press_escape();
    editor_element(page)?;
    page.select_all()?;
    page.press_backspace()?;
    wait_until(
        || Ok(read_rows(page)?.iter().all(|row| row.trim().is_empty())),
        Duration::from_secs(3),
        Duration::from_millis(40),
        "多人配音编辑器未能清空",
    )
}

pub(crate) fn input_rows(
    page: &mut Page<'_>,
    rows: &[Row],
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<Vec<String>> {
    ensure!(!rows.is_empty(), "多人配音作品没有可录入的行");
    let values = rows
        .iter()
        .flat_map(|row| {
            row.text
                .split('\n')
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    ensure!(!values.is_empty(), "多人配音作品没有可录入的文本");
    ensure!(
        values.iter().all(|value| !value.is_empty()),
        "多人配音文本包含空行，无法安全定位选区"
    );
    clear_editor(page)?;
    ensure!(active()?, "已停止生成");
    editor_element(page)?;
    page.insert_text(&values.join("\n"))?;
    progress(0.05, format!("正在录入 {} 行", values.len()));
    wait_until(
        || {
            let current = read_rows(page)?;
            Ok(current.len() == values.len()
                && current
                    .iter()
                    .zip(&values)
                    .all(|(actual, expected)| normalize_text(actual) == normalize_text(expected)))
        },
        Duration::from_secs(8),
        Duration::from_millis(60),
        "多人配音编辑器行数与文本回读不一致",
    )?;
    Ok(values)
}

fn select_rows(page: &mut Page<'_>, rows: &[String], first: usize, last: usize) -> Result<()> {
    let expected = rows[first..=last]
        .iter()
        .map(|row| normalize_text(row))
        .collect::<String>();
    let selected = page.eval(&selection_expression(first, last))?;
    let text = selected
        .get("text")
        .and_then(Value::as_str)
        .context("多人配音选区无法建立")?;
    ensure!(
        normalize_text(text) == expected,
        "多人配音选区校验失败：期望 {expected:?}，实际 {:?}；已停止以免误套用音色",
        normalize_text(text)
    );
    Ok(())
}

fn wait_panel(page: &mut Page<'_>, timeout: Duration) -> Result<String> {
    let started = Instant::now();
    loop {
        let panel = page.eval(&panel_expression())?;
        if panel.as_object().is_some() {
            return Ok(format!("({})", panel_expression()));
        }
        if started.elapsed() >= timeout {
            bail!("“多人配音”面板未加载");
        }
        thread::sleep(Duration::from_millis(80));
    }
}

fn open_panel(page: &mut Page<'_>) -> Result<String> {
    if page.eval(&panel_expression())?.as_object().is_some() {
        return Ok(format!("({})", panel_expression()));
    }
    click_control(page, "多人配音", None)?;
    wait_panel(page, Duration::from_secs(8))
}

fn close_panel(page: &mut Page<'_>) {
    let _ = page.press_escape();
}

fn apply_voice(
    page: &mut Page<'_>,
    voice_name: &str,
    params: VoiceParams,
    rows: &[String],
    first: usize,
    last: usize,
) -> Result<()> {
    let panel = open_panel(page)?;
    let search = search_input_expression(&panel);
    page.fill_expression(&search, voice_name)?;
    wait_until(
        || {
            Ok(page
                .eval(&card_expression(&panel, voice_name)?)?
                .as_object()
                .is_some())
        },
        Duration::from_secs(8),
        Duration::from_millis(80),
        &format!("多人配音面板未找到音色卡片: {voice_name}"),
    )?;
    let card = card_expression(&panel, voice_name)?;
    // common/list 基础卡片可能没有 data-speaker-id；页面点击后自行落到可用变体，
    // 只要求回读到的 speaker mark 非空（旧版同规则）。
    let speaker_id = page
        .eval(&format!(
            "(() => {{ const card = {card}; return card?.getAttribute('data-speaker-id') || card?.querySelector('[data-speaker-id]')?.getAttribute('data-speaker-id') || ''; }})()"
        ))?
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    page.click_expression(&card)?;
    // 等待详情接口回来再写参数，避免页面覆盖刚输入的语速（旧版 detail_listener）。
    let detail_deadline = Instant::now() + Duration::from_millis(900);
    loop {
        let seen = page.observed_json(&["GET", "POST"], |url| {
            url.contains("common_speaker_detail") || url.contains("favorite/detail")
        })?;
        if !seen.is_empty() || Instant::now() >= detail_deadline {
            break;
        }
        thread::sleep(Duration::from_millis(120));
    }
    for (label, value) in [
        ("语速", params.rate),
        ("语调", params.pitch),
        ("音量", params.volume),
    ] {
        let expected = value.to_string();
        let field = param_expression(&panel, label);
        wait_until(
            || Ok(page.eval(&field)?.as_object().is_some()),
            Duration::from_secs(8),
            Duration::from_millis(80),
            &format!("“多人配音”面板的{label}输入框未加载"),
        )?;
        page.fill_expression(&field, &expected)?;
        page.press_tab()?;
        wait_until(
            || {
                let actual = page.eval(&format!(
                    "(() => {{ const input = {field}; return input ? input.value : null; }})()"
                ))?;
                Ok(actual.as_str() == Some(expected.as_str()))
            },
            Duration::from_secs(3),
            Duration::from_millis(60),
            &format!("多人配音参数[{label}]回读不一致"),
        )?;
    }
    click_control(page, "使用", Some(&panel))?;
    wait_until(
        || Ok(verify_marks(page, &speaker_id, params, rows, first, last).is_ok()),
        Duration::from_secs(8),
        Duration::from_millis(120),
        &format!("多人配音音色标记回读失败：行 {}-{}", first + 1, last + 1),
    )?;
    close_panel(page);
    Ok(())
}

fn verify_marks(
    page: &mut Page<'_>,
    speaker_id: &str,
    params: VoiceParams,
    rows: &[String],
    first: usize,
    last: usize,
) -> Result<()> {
    let indices = (first..=last).collect::<Vec<_>>();
    let snapshot = page.eval(&marks_expression(&indices)?)?;
    let items = snapshot.as_array().context("多人配音标记快照无效")?;
    ensure!(items.len() == indices.len(), "多人配音标记数量不符");
    for (item, &index) in items.iter().zip(&indices) {
        ensure!(
            item.get("markCount").and_then(Value::as_u64) == Some(1),
            "第 {} 行音色标记数量不为 1",
            index + 1
        );
        let actual_speaker = item.get("speakerId").and_then(Value::as_str).unwrap_or("");
        if speaker_id.is_empty() {
            ensure!(
                !actual_speaker.trim().is_empty(),
                "第 {} 行音色标记缺少 speakerId",
                index + 1
            );
        } else {
            ensure!(
                actual_speaker == speaker_id,
                "第 {} 行音色标记与所选音色不一致",
                index + 1
            );
        }
        for (key, expected) in [
            ("rate", params.rate),
            ("pitch", params.pitch),
            ("volume", params.volume),
        ] {
            ensure!(
                item.get(key).and_then(Value::as_str) == Some(expected.to_string().as_str()),
                "第 {} 行{key}标记回读不一致",
                index + 1
            );
        }
        ensure!(
            item.get("contentCount").and_then(Value::as_u64) == Some(1),
            "第 {} 行音色正文标记不唯一",
            index + 1
        );
        ensure!(
            normalize_text(item.get("text").and_then(Value::as_str).unwrap_or_default())
                == normalize_text(&rows[index]),
            "第 {} 行音色标记正文与原文不一致",
            index + 1
        );
    }
    Ok(())
}

fn insert_pause(page: &mut Page<'_>, row_index: usize) -> Result<()> {
    let boundaries = [(row_index, BOUNDARY_MS)];
    let issues = page.eval(&pause_expression(&boundaries)?)?;
    let issues = issues.as_array().cloned().unwrap_or_default();
    if issues.is_empty() {
        return Ok(());
    }
    for issue in &issues {
        let count = issue.get("count").and_then(Value::as_u64).unwrap_or(0);
        let at_end = issue.get("atEndCount").and_then(Value::as_u64).unwrap_or(0);
        if count > 1 || (count == 1 && at_end != 1) {
            bail!("讯飞停顿标记位置或数量异常，拒绝重复插入");
        }
    }
    let _ = page.eval(&selection_expression(row_index, row_index))?;
    page.press_arrow_right()?;
    thread::sleep(Duration::from_millis(30));
    // 老页面把 2s 放在工具栏；新版本先点「停顿」再选时长菜单（旧版
    // _click_composite_pause_control 的两条路径都要支持）。
    if click_control(page, "2s", None).is_err() {
        click_control(page, "停顿", None)?;
        let mut chosen = false;
        for label in ["2s", "2 秒", "2000ms"] {
            if click_control(page, label, None).is_ok() {
                chosen = true;
                break;
            }
        }
        ensure!(chosen, "页面上找不到可用的 2s 停顿选项");
    }
    wait_until(
        || {
            Ok(page
                .eval(&pause_expression(&boundaries)?)?
                .as_array()
                .is_none_or(|items| items.is_empty()))
        },
        Duration::from_secs(3),
        Duration::from_millis(60),
        "讯飞停顿插入校验失败：目标行未找到 2000ms 标记",
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitMark {
    BeforeClick,
    AfterClick,
}

/// 在已打开的编辑器里录入并配置一个作品，返回捕获到的 worksId。
pub(crate) fn prepare_and_submit(
    page: &mut Page<'_>,
    work: &Work,
    active: &dyn Fn() -> Result<bool>,
    mut mark: impl FnMut(SubmitMark) -> Result<()>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<String> {
    let mut rows = Vec::new();
    let mut item_last_rows = Vec::new();
    let mut signatures = Vec::new();
    for item in &work.items {
        for row in &item.rows {
            for line in row
                .text
                .split('\n')
                .map(str::trim)
                .filter(|line| !line.is_empty())
            {
                rows.push(line.to_owned());
                signatures.push((row.voice_id.clone(), row.voice_name.clone(), row.params));
            }
        }
        item_last_rows.push(rows.len() - 1);
    }
    ensure!(!rows.is_empty(), "作品没有可合成的文本");
    let values = input_rows(page, &work_rows(work), active, progress)?;
    ensure!(values.len() == rows.len(), "录入行数与计划不一致");

    let base_signature = most_common(&signatures);
    select_rows(page, &values, 0, values.len() - 1)?;
    progress(0.15, "正在配置默认音色".into());
    apply_voice(
        page,
        &base_signature.1,
        base_signature.2,
        &values,
        0,
        values.len() - 1,
    )?;
    let mut done = 0usize;
    let mut index = 0usize;
    while index < signatures.len() {
        if signatures[index] == base_signature {
            index += 1;
            continue;
        }
        let start = index;
        while index + 1 < signatures.len() && signatures[index + 1] == signatures[start] {
            index += 1;
        }
        let end = index;
        ensure!(active()?, "已停止生成");
        select_rows(page, &values, start, end)?;
        apply_voice(
            page,
            &signatures[start].1,
            signatures[start].2,
            &values,
            start,
            end,
        )?;
        done += end - start + 1;
        progress(
            0.15 + 0.35 * done as f64 / signatures.len() as f64,
            format!("已配置音色 {}/{} 行", done, signatures.len()),
        );
        index += 1;
    }
    ensure!(active()?, "已停止生成");
    for (done, &row_index) in item_last_rows
        .iter()
        .enumerate()
        .take(item_last_rows.len().saturating_sub(1))
    {
        ensure!(active()?, "已停止生成");
        insert_pause(page, row_index)?;
        progress(
            0.5 + 0.2 * (done + 1) as f64 / (item_last_rows.len() - 1).max(1) as f64,
            format!("已插入停顿 {}/{}", done + 1, item_last_rows.len() - 1),
        );
    }
    ensure!(active()?, "已停止生成");
    // 只有真正派发了点击才把 pending 标成不确定；按钮没找到时允许重试。
    mark(SubmitMark::BeforeClick)?;
    page.clear_events();
    if super::super::xunfei::click_exact(page, "生成音频").is_err() {
        // 旧版回退 button.bg-blue-600，兼容按钮文案改版。
        page.click_expression("(() => Array.from(document.querySelectorAll('button.bg-blue-600')).find(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0) || null)")?;
    }
    mark(SubmitMark::AfterClick)?;
    let works_id = super::super::xunfei::submit_and_track(page, &work.name)?;
    progress(0.75, "已提交合并作品，等待合成".into());
    Ok(works_id)
}

fn work_rows(work: &Work) -> Vec<Row> {
    let mut rows = Vec::new();
    for item in &work.items {
        for row in &item.rows {
            rows.push(row.clone());
        }
    }
    rows
}

fn most_common(signatures: &[(String, String, VoiceParams)]) -> (String, String, VoiceParams) {
    let mut counts: Vec<((String, String, VoiceParams), usize, usize)> = Vec::new();
    for (index, signature) in signatures.iter().enumerate() {
        if let Some(entry) = counts.iter_mut().find(|entry| entry.0 == *signature) {
            entry.1 += 1;
        } else {
            counts.push((signature.clone(), 1, index));
        }
    }
    counts
        .into_iter()
        .max_by(|left, right| left.1.cmp(&right.1).then(right.2.cmp(&left.2)))
        .map(|entry| entry.0)
        .unwrap_or_else(|| signatures[0].clone())
}
