use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use crate::browser::Page;

const DOM: &str = r#"
    const normalize = value => String(value || '').replace(/\s+/g, '').toLowerCase();
    const visible = el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0
        && getComputedStyle(el).visibility === 'visible';
"#;

/// 题干缺失时不能越过题卡，借用外层的听力原文或指导文字编辑器。
pub(super) fn labeled_editor_in_scope(scope: &str, label: &str) -> String {
    format!(
        r#"(() => {{
            {DOM}
            const scope = ({scope});
            if (!scope) return null;
            const labels = Array.from(scope.querySelectorAll('*')).filter(el =>
                !el.children.length && el.textContent.trim() === {label:?}
                && !el.closest('.editor-content') && visible(el));
            if (labels.length !== 1) return null;
            for (let row = labels[0].parentElement; row; row = row.parentElement) {{
                const editors = Array.from(row.querySelectorAll('.editor-content[contenteditable="true"]')).filter(visible);
                if (editors.length) return editors.length === 1 ? editors[0] : null;
                if (row === scope) break;
            }}
            return null;
        }})()"#
    )
}

fn search_input(field: &str) -> String {
    format!(
        r#"(() => {{
            {DOM}
            return Array.from(({field})?.querySelectorAll('input.el-select__input,input[role="combobox"]') || [])
                .find(input => visible(input) && !input.readOnly && !input.disabled) || null;
        }})()"#
    )
}

pub(super) fn open_dropdown(page: &mut Page<'_>, field: &str) -> Result<()> {
    let trigger = format!(
        r#"(() => {{
            const field = ({field});
            if (!field) return null;
            return field.querySelector('.el-select__wrapper') || field.querySelector('.el-select') || field;
        }})()"#
    );
    page.click_expression(&trigger)
}

pub(super) fn dropdown_option(field: &str, value: &str, id: &str) -> Result<String> {
    let value = serde_json::to_string(value)?;
    let id = serde_json::to_string(id)?;
    Ok(format!(
        r#"(() => {{
            {DOM}
            const wanted = normalize({value}), id = {id};
            const field = ({field});
            if (!field) return null;
            const control = field.matches('[aria-controls],[aria-owns]') ? field : field.querySelector('[aria-controls],[aria-owns]');
            const popupIds = (control?.getAttribute('aria-controls') || control?.getAttribute('aria-owns') || '').split(/\s+/).filter(Boolean);
            const roots = popupIds.length ? popupIds.map(id => document.getElementById(id)).filter(Boolean) : [document];
            const options = [...new Set(roots.flatMap(root => Array.from(root.querySelectorAll('.el-select-dropdown__item,[role="option"]'))))]
                .filter(el => visible(el) && !el.closest('[aria-disabled="true"],.is-disabled'));
            const exact = options.filter(el => normalize(el.innerText) === wanted);
            const identified = id ? exact.filter(el => el.getAttribute('data-value') === id) : [];
            if (identified.length === 1) return identified[0];
            if (exact.length) {{
                const candidate = exact[0];
                return exact.length === 1 && (!id || !candidate.hasAttribute('data-value')) ? candidate : null;
            }}
            const similar = options.filter(el => wanted.length >= 2 && normalize(el.innerText).includes(wanted)
                && (!id || !el.hasAttribute('data-value') || el.getAttribute('data-value') === id));
            return similar.length === 1 ? similar[0] : null;
        }})()"#
    ))
}

fn selected_value(field: &str, value: &str) -> Result<String> {
    let expected = serde_json::to_string(value)?;
    Ok(format!(
        r#"(() => {{
            {DOM}
            const field = ({field});
            if (!field) return false;
            const wanted = normalize({expected});
            if (Array.from(field.querySelectorAll('input[readonly]')).some(el => visible(el) && normalize(el.value) === wanted)) return true;
            const popup = '.el-select-dropdown,.el-select-dropdown__item,[role="option"],.el-select__placeholder.is-transparent';
            return [field, ...field.querySelectorAll('*')].some(el => visible(el) && !el.closest(popup)
                && Array.from(el.childNodes).some(node => node.nodeType === Node.TEXT_NODE && normalize(node.textContent) === wanted));
        }})()"#
    ))
}

pub(super) fn select_option(page: &mut Page<'_>, field: &str, value: &str, id: &str) -> Result<()> {
    let selected = selected_value(field, value)?;
    if id.is_empty() && page.eval(&selected)?.as_bool() == Some(true) {
        return Ok(());
    }
    open_dropdown(page, field)?;
    let search = search_input(field);
    if page.eval(&format!("!!({search})"))?.as_bool() == Some(true) {
        page.fill_expression(&search, value)?;
    }
    let option = dropdown_option(field, value, id)?;
    wait_for_option(page, &option)
        .with_context(|| format!("找不到唯一可用的下拉选项「{value}」"))?;
    let option_text = page.eval(&format!("({option})?.innerText"))?;
    page.click_expression(&option)?;
    let selected = selected_value(field, option_text.as_str().unwrap_or(value))?;
    wait_for(page, &selected).with_context(|| format!("页面未回读到已选值「{value}」"))
}

pub(super) fn wait_for_option(page: &mut Page<'_>, option: &str) -> Result<()> {
    wait_for(page, &format!("!!({option})"))
}

fn wait_for(page: &mut Page<'_>, condition: &str) -> Result<()> {
    let started = Instant::now();
    loop {
        if page.eval(condition)?.as_bool() == Some(true) {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(10),
            "等待下拉框更新超时"
        );
        thread::sleep(Duration::from_millis(80));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Browser;

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn a_matching_label_does_not_skip_a_different_option_id() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let mut browser = Browser::open_headless(profile.path(), "about:blank")?;
        let mut page = browser.page();
        page.eval(
            r#"document.body.innerHTML = `
                <div id="field">
                    <button class="el-select__wrapper" aria-controls="options"
                        onclick="document.getElementById('options').hidden = false">同名地区</button>
                </div>
                <div id="options" hidden>
                    <button role="option" data-value="A" onclick="window.selectedId = 'A'">同名地区</button>
                    <button role="option" data-value="B" onclick="window.selectedId = 'B'">同名地区</button>
                </div>`;
                window.selectedId = 'A';"#,
        )?;
        select_option(
            &mut page,
            "document.getElementById('field')",
            "同名地区",
            "B",
        )?;
        assert_eq!(page.eval("window.selectedId")?, "B");
        browser.close()
    }
}
