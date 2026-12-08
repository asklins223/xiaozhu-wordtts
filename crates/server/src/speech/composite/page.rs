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
use super::plan::Work;
use crate::browser::Page;
use crate::speech::xunfei::RequestContext;

mod editor;
mod selection;

const VISIBLE_JS: &str = r#"const visible = el => { const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; };
const norm = value => String(value || '').replace(/\s+/g, '').toLowerCase();"#;

fn panel_expression(require_use: bool) -> String {
    format!(
        r#"(() => {{
            {VISIBLE_JS}
            const roots = Array.from(document.querySelectorAll('div.fixed, [role="dialog"], .ant-modal,.ant-modal-content')).filter(visible);
            for (const root of roots.reverse()) {{
                if (!Array.from(root.querySelectorAll('input[placeholder*="搜索主播"],input[placeholder*="输入主播名称"]')).some(visible)) continue;
                const buttons = Array.from(root.querySelectorAll('button,[role="button"]'));
                if (!{require_use} || buttons.some(button => visible(button) && norm(button.innerText) === '使用')) return root;
            }}
            return null;
        }})()"#
    )
}

fn search_input_expression(panel: &str) -> String {
    format!(
        "(() => {{ {VISIBLE_JS} const panel = ({panel}); return Array.from(panel?.querySelectorAll('input[placeholder*=\"搜索主播\"],input[placeholder*=\"输入主播名称\"]') || []).find(visible) || null; }})()"
    )
}

fn card_expression(
    panel: &str,
    name: &str,
    voice_id: &str,
    include_recent: bool,
) -> Result<String> {
    let name = serde_json::to_string(name)?;
    let common_id = serde_json::to_string(voice_id.strip_prefix("xunfei:common:").unwrap_or(""))?;
    Ok(format!(
        r#"(() => {{
            {VISIBLE_JS}
            const panel = ({panel});
            if (!panel) return null;
            const nameKey = value => norm(value).replace(/[-－]/g, '');
            const wanted = nameKey({name});
            const commonId = {common_id};
            const match = value => nameKey(value) === wanted || nameKey(norm(value).replace(/^(?:英语|英文|中文|普通话|汉语|english)[-－]/, '')) === wanted;
            const controls = new Set(Array.from(panel.querySelectorAll('button,[role="button"],[data-speaker-id],[data-common-id],.cursor-pointer')));
            for (const image of panel.querySelectorAll('img[alt]')) {{
                if (!match(image.alt)) continue;
                const card = image.closest('button,[role="button"],[data-speaker-id],[data-common-id],.cursor-pointer,.w-full');
                if (card && panel.contains(card)) controls.add(card);
            }}
            const candidates = [];
            for (const el of controls) {{
                if (!visible(el) || el.disabled || el.getAttribute('aria-disabled') === 'true') continue;
                const alt = el.querySelector('img[alt]')?.alt;
                const label = el.querySelector('p,strong,[class*="name"],[class*="title"]')?.textContent;
                if (![el.innerText, alt, label].some(match) || norm(el.innerText).includes('使用')) continue;
                const id = el.getAttribute('data-common-id') || el.querySelector('[data-common-id]')?.getAttribute('data-common-id');
                if (commonId && id && id !== commonId) continue;
                const result = el.tagName !== 'BUTTON' || el.classList.contains('w-full');
                if (result || {include_recent}) candidates.push({{el, result, identified: !!commonId && id === commonId}});
            }}
            let pool = candidates.filter(candidate => candidate.identified);
            if (!pool.length) pool = candidates.filter(candidate => candidate.result);
            if (!pool.length) pool = candidates;
            const separate = pool.filter(candidate => !pool.some(other => other !== candidate && candidate.el.contains(other.el)));
            return separate.length === 1 ? separate[0].el : null;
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

fn control_expression(labels: &[&str], scope: Option<&str>) -> Result<String> {
    let labels = serde_json::to_string(labels)?;
    let scope = scope.unwrap_or("document");
    Ok(format!(
        r#"(() => {{
            {VISIBLE_JS}
            const scopeRoot = ({scope});
            if (!scopeRoot) return null;
            const wanted = new Set({labels}.map(norm));
            const unavailable = el => el.disabled || el.closest(':disabled,[aria-disabled="true"],[data-disabled="true"]');
            const controls = Array.from(scopeRoot.querySelectorAll('button,[role="button"],[data-speaker-id],.cursor-pointer')).filter(visible);
            return controls.find(el => !el.closest('.ssml-editor') && !unavailable(el)
                && [el.innerText, el.getAttribute('aria-label'), el.title].some(label => wanted.has(norm(label)))) || null;
        }})()"#
    ))
}

fn generate_button_expression() -> &'static str {
    r#"(() => {
        const visible = el => {
            const rect = el.getBoundingClientRect();
            return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden';
        };
        const norm = value => String(value || '').replace(/\s+/g, '').toLowerCase();
        const buttons = Array.from(document.querySelectorAll('button')).filter(visible);
        return buttons.find(button => [button.innerText, button.getAttribute('aria-label'), button.title]
            .some(label => norm(label).includes('生成音频')))
            || buttons.find(button => button.classList.contains('bg-blue-600'))
            || null;
    })()"#
}

fn generate_button_state_expression(button: &str) -> String {
    format!(
        r#"(() => {{
            const el = ({button});
            const style = el ? getComputedStyle(el) : null;
            const rect = el?.getBoundingClientRect();
            const blocker = el?.closest(':disabled,[aria-disabled="true"],[data-disabled="true"]');
            return {{
                found: !!el,
                ready: !!el && el.isConnected && rect.width > 0 && rect.height > 0
                    && style.visibility !== 'hidden' && !el.disabled && !blocker,
                text: el?.innerText || '',
                disabled: !!el?.disabled,
                ariaDisabled: el?.getAttribute('aria-disabled') || '',
                dataDisabled: el?.getAttribute('data-disabled') || '',
                classes: String(el?.className || ''),
                blocker: blocker ? `${{blocker.tagName.toLowerCase()}}.${{String(blocker.className || '').replace(/\s+/g, '.')}}` : '',
                visibility: style?.visibility || '',
                pointerEvents: style?.pointerEvents || ''
            }};
        }})()"#
    )
}

fn wait_for_generate_button(
    page: &mut Page<'_>,
    active: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    const TIMEOUT: Duration = Duration::from_secs(5);
    const INTERVAL: Duration = Duration::from_millis(100);
    let button = generate_button_expression();
    let state = generate_button_state_expression(button);
    let started = Instant::now();
    loop {
        ensure!(active()?, "已停止生成");
        let current = page.eval(&state)?;
        if current["ready"].as_bool() == Some(true) {
            return Ok(button.to_owned());
        }
        if started.elapsed() >= TIMEOUT {
            bail!("讯飞生成音频按钮等待超时，页面状态：{current}");
        }
        thread::sleep(INTERVAL);
    }
}

fn selection_expression(first: usize, last: usize, caret_at_end: bool) -> String {
    format!(
        r#"(([firstIndex, lastIndex, caretAtEnd]) => {{
            const paragraphs = Array.from(document.querySelectorAll('.ssml-editor p'));
            const first = paragraphs[Number(firstIndex)];
            const last = paragraphs[Number(lastIndex)];
            if (!first || !last) return null;
            const metadata = '.ssml-tag, .ssml-editor-placeholder, [data-type="range_anchor"], [contenteditable="false"]';
            const isMetadata = node => Boolean(node?.parentElement?.closest(metadata));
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
            last.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'instant' }});
            editor.focus({{preventScroll:true}});
            const range = document.createRange();
            range.setStart(firstNodes[0], 0);
            const lastNode = lastNodes[lastNodes.length - 1];
            range.setEnd(lastNode, lastNode.textContent?.length || 0);
            if (caretAtEnd) range.collapse(false);
            const selection = window.getSelection();
            if (!selection) return null;
            selection.removeAllRanges();
            selection.addRange(range);
            const content = range.cloneContents();
            content.querySelectorAll(metadata).forEach(node => node.remove());
            const rect = last.getBoundingClientRect();
            return {{ text: content.textContent || '', focused: document.activeElement === editor,
                x: rect.left + rect.width / 2, y: rect.top + Math.min(6, Math.max(3, rect.height * 0.12)) }};
        }})([{first}, {last}, {caret_at_end}])"#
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
pub(crate) fn normalize_text(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .to_lowercase()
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
    let expression = control_expression(&[label], panel)?;
    ensure!(
        page.eval(&format!("!!({expression})"))?.as_bool() == Some(true),
        "页面上找不到可用的「{label}」按钮"
    );
    page.click_expression(&expression)?;
    Ok(())
}

fn select_rows(page: &mut Page<'_>, rows: &[String], first: usize, last: usize) -> Result<Value> {
    let expected = rows[first..=last]
        .iter()
        .map(|row| normalize_text(row))
        .collect::<String>();
    let selected = page.eval(&selection_expression(first, last, false))?;
    let text = selected
        .get("text")
        .and_then(Value::as_str)
        .context("多人配音选区无法建立")?;
    ensure!(
        selected["focused"].as_bool() == Some(true) && normalize_text(text) == expected,
        "多人配音第 {}–{} 行的正文字段或焦点校验失败",
        first + 1,
        last + 1,
    );
    Ok(selected)
}

fn wait_panel(page: &mut Page<'_>, timeout: Duration) -> Result<String> {
    let expression = panel_expression(true);
    let started = Instant::now();
    loop {
        if page.eval(&format!("!!({expression})"))?.as_bool() == Some(true) {
            return Ok(expression);
        }
        if started.elapsed() >= timeout {
            bail!("“多人配音”面板未加载");
        }
        thread::sleep(Duration::from_millis(80));
    }
}

fn open_panel(page: &mut Page<'_>) -> Result<String> {
    let panel = panel_expression(true);
    if page.eval(&format!("!!({panel})"))?.as_bool() == Some(true) {
        return Ok(panel);
    }
    let button = control_expression(&["多人配音"], None)?;
    // ProseMirror updates the toolbar after the native selectionchange event.
    wait_until(
        || Ok(page.eval(&format!("!!({button})"))?.as_bool() == Some(true)),
        Duration::from_secs(3),
        Duration::from_millis(40),
        "多人配音工具栏尚未就绪",
    )?;
    page.click_expression(&button)?;
    wait_panel(page, Duration::from_secs(8))
}

fn close_panel(page: &mut Page<'_>, active: &dyn Fn() -> Result<bool>) -> Result<()> {
    let panel = panel_expression(false);
    let closed = format!("!({panel})");
    if page.eval(&closed)?.as_bool() == Some(true) {
        return Ok(());
    }
    page.press_escape()?;
    if wait_until(
        || {
            ensure!(active()?, "已停止生成");
            Ok(page.eval(&closed)?.as_bool() == Some(true))
        },
        Duration::from_millis(450),
        Duration::from_millis(60),
        "讯飞音色面板仍可见",
    )
    .is_ok()
    {
        return Ok(());
    }
    ensure!(active()?, "已停止生成");
    let close = control_expression(&["关闭", "取消", "×", "✕", "close", "cancel"], Some(&panel))?;
    page.click_expression(&close)
        .context("讯飞多人配音面板遮挡编辑器，无法关闭")?;
    wait_until(
        || {
            ensure!(active()?, "已停止生成");
            Ok(page.eval(&closed)?.as_bool() == Some(true))
        },
        Duration::from_secs(2),
        Duration::from_millis(60),
        "讯飞多人配音面板关闭超时",
    )
}

fn apply_voice(
    page: &mut Page<'_>,
    signature: &(String, String, VoiceParams),
    rows: &[String],
    indices: &[usize],
    active: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    let (voice_id, voice_name, params) = signature;
    let params = *params;
    let panel = open_panel(page)?;
    let search = search_input_expression(&panel);
    wait_until(
        || Ok(page.eval(&format!("!!({search})"))?.as_bool() == Some(true)),
        Duration::from_secs(8),
        Duration::from_millis(80),
        "多人配音的音色搜索框尚未就绪",
    )?;
    page.fill_expression(&search, voice_name)?;
    let result = card_expression(&panel, voice_name, voice_id, false)?;
    let recent = card_expression(&panel, voice_name, voice_id, true)?;
    let searched = Instant::now();
    let mut card = &result;
    wait_until(
        || {
            ensure!(active()?, "已停止生成");
            if searched.elapsed() >= Duration::from_secs(2) {
                card = &recent;
            }
            Ok(page.eval(&format!("!!({card})"))?.as_bool() == Some(true))
        },
        Duration::from_secs(8),
        Duration::from_millis(80),
        &format!("多人配音面板未找到音色卡片: {voice_name}"),
    )?;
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
    page.clear_events();
    page.click_expression(card)?;
    // 等待详情接口回来再写参数，避免页面覆盖刚输入的语速（旧版 detail_listener）。
    let detail_deadline = Instant::now() + Duration::from_millis(900);
    loop {
        ensure!(active()?, "已停止生成");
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
            || {
                ensure!(active()?, "已停止生成");
                Ok(page.eval(&format!("!!({field})"))?.as_bool() == Some(true))
            },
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
    let deadline = Instant::now() + Duration::from_secs(8);
    let verified_speaker = loop {
        ensure!(active()?, "已停止生成");
        ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
        match verify_marks(page, &speaker_id, params, rows, indices) {
            Ok(id) => break id,
            Err(error) if Instant::now() >= deadline => {
                return Err(error).with_context(|| {
                    format!(
                        "多人配音音色标记回读失败：{voice_name}，第 {} 行起共 {} 行",
                        indices[0] + 1,
                        indices.len()
                    )
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(120)),
        }
    };
    close_panel(page, active)?;
    Ok(verified_speaker)
}

fn verify_marks(
    page: &mut Page<'_>,
    speaker_id: &str,
    params: VoiceParams,
    rows: &[String],
    indices: &[usize],
) -> Result<String> {
    let snapshot = page.eval(&marks_expression(indices)?)?;
    let items = snapshot.as_array().context("多人配音标记快照无效")?;
    ensure!(items.len() == indices.len(), "多人配音标记数量不符");
    let mut chosen = speaker_id;
    for (item, &index) in items.iter().zip(indices) {
        ensure!(
            item.get("markCount").and_then(Value::as_u64) == Some(1),
            "第 {} 行音色标记数量不为 1",
            index + 1
        );
        let actual_speaker = item.get("speakerId").and_then(Value::as_str).unwrap_or("");
        if chosen.is_empty() {
            ensure!(
                !actual_speaker.trim().is_empty(),
                "第 {} 行音色标记缺少 speakerId",
                index + 1
            );
            chosen = actual_speaker;
        } else {
            ensure!(
                actual_speaker == chosen,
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
    Ok(chosen.to_owned())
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
    let selection = selection_expression(row_index, row_index, true);
    ensure!(
        page.eval(&selection)?.is_object(),
        "无法定位第 {} 行末尾的停顿",
        row_index + 1
    );
    let duration = control_expression(&["2s", "2 秒", "2000ms"], None)?;
    let trigger = control_expression(&["停顿", "插入停顿"], None)?;
    wait_until(
        || {
            Ok(page
                .eval(&format!("!!(({duration}) || ({trigger}))"))?
                .as_bool()
                == Some(true))
        },
        Duration::from_secs(2),
        Duration::from_millis(40),
        "停顿工具栏尚未就绪",
    )?;
    if page.eval(&format!("!!({duration})"))?.as_bool() != Some(true) {
        page.click_expression(&trigger)?;
        wait_until(
            || Ok(page.eval(&format!("!!({duration})"))?.as_bool() == Some(true)),
            Duration::from_secs(2),
            Duration::from_millis(40),
            "页面上找不到可用的 2s 停顿选项",
        )?;
        ensure!(page.eval(&selection)?.is_object(), "停顿的行尾选区已失效");
    }
    page.click_expression(&duration)?;
    wait_until(
        || {
            Ok(page
                .eval(&pause_expression(&boundaries)?)?
                .as_array()
                .is_some_and(|items| items.is_empty()))
        },
        Duration::from_secs(3),
        Duration::from_millis(60),
        "讯飞停顿插入校验失败：目标行未找到 2000ms 标记",
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmitMark<'a> {
    SettingsOpen,
    MaySubmit,
    Confirmed(&'a str),
}

/// 在已打开的编辑器里录入并配置一个作品，返回捕获到的 worksId。
pub(crate) fn prepare_and_submit(
    page: &mut Page<'_>,
    request_context: &mut RequestContext,
    work: &Work,
    active: &dyn Fn() -> Result<bool>,
    mut mark: impl FnMut(SubmitMark<'_>) -> Result<()>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<String> {
    let mut rows = Vec::new();
    let mut item_last_rows = Vec::new();
    let mut signatures = Vec::new();
    for item in &work.items {
        let start = rows.len();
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
        ensure!(
            rows.len() > start,
            "第 {} 段没有可合成的文本",
            item.segment_id
        );
        item_last_rows.push(rows.len() - 1);
    }
    editor::input_rows(page, &rows, active, progress)?;
    selection::apply_voices(page, &rows, &signatures, active, progress)?;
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
    progress(0.71, "正在等待讯飞生成按钮可用".into());
    let generate = wait_for_generate_button(page, active)?;
    page.click_with_boundary(&generate, |page| {
        ensure!(active()?, "已停止生成");
        page.clear_events();
        mark(SubmitMark::MaySubmit)
    })?;
    progress(0.72, "正在确认讯飞合成回执".into());
    let works_id = super::super::xunfei::submit_and_track(
        page,
        request_context,
        &work.name,
        active,
        &mut mark,
    )?;
    progress(0.75, "已提交合并作品，等待合成".into());
    Ok(works_id)
}
