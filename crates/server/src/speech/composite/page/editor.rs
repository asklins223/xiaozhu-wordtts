use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::browser::Page;

use super::{close_panel, wait_until};

const EDITOR: &str = r#"document.querySelector('.ssml-editor[contenteditable="true"]')"#;
const EDITOR_ROWS: &str = r#"(() => {
    const editor = document.querySelector('.ssml-editor[contenteditable="true"]');
    if (!editor) return null;
    const rows = Array.from(editor.querySelectorAll('p'));
    const read = row => {
        const copy = row.cloneNode(true);
        copy.querySelectorAll('.ssml-editor-placeholder,.ssml-tag,[data-type="range_anchor"],[contenteditable="false"]').forEach(node => node.remove());
        return copy.textContent || '';
    };
    return (rows.length ? rows : [editor]).map(read);
})()"#;

// See the old provider's DISMISS_LOCAL_DRAFT_PROMPT. The overlay can arrive
// after the editor and may be a plain fixed div rather than a dialog element.
const DRAFT_PROMPT: &str = r#"(() => {
    const visible = el => {
        const rect = el.getBoundingClientRect();
        const style = getComputedStyle(el);
        return rect.width > 0 && rect.height > 0 && style.visibility !== 'hidden' && style.opacity !== '0';
    };
    const norm = value => String(value || '').replace(/\s+/g, '');
    const label = node => norm(node.innerText || node.getAttribute('aria-label') || node.title);
    const controls = 'button,[role="button"],[tabindex],a';
    const choices = ['空白开始','从空白开始','新建空白','不恢复缓存','不恢复','不使用本地缓存',
                     '清空本地缓存','清除本地缓存','清空缓存','清除缓存','确认清空','清空','使用云端缓存'];
    const roots = new Set();
    for (const leaf of document.querySelectorAll('body *')) {
        if (leaf.closest('.ssml-editor') || leaf.children.length > 2) continue;
        const text = norm(leaf.textContent);
        if (!/(本地.{0,8}缓存|编辑缓存|缓存草稿|上次编辑内容)/.test(text) || text.length > 140 || !visible(leaf)) continue;
        for (let el = leaf; el && el !== document.body && !el.querySelector('.ssml-editor'); el = el.parentElement) {
            if (!el.querySelector(controls)) continue;
            if (el.matches('[role="dialog"],.ant-modal,.el-dialog,.fixed') ||
                [...el.querySelectorAll(controls)].filter(visible).length >= 2) {
                roots.add(el);
                break;
            }
        }
    }
    for (const root of roots) {
        const buttons = Array.from(root.querySelectorAll(controls)).filter(node =>
            visible(node) && !node.disabled && node.getAttribute('aria-disabled') !== 'true');
        for (const choice of choices) {
            const button = buttons.find(node => label(node) === choice);
            if (button) return {state:'action', button, choice};
        }
        // Treat generic confirmation only as affirmative on an explicit clear prompt.
        if (/(是否|确认|确定|要)(清空|清除|删除)(本地.{0,8})?缓存/.test(norm(root.innerText))) {
            const button = buttons.find(node => /^(确认|确定)$/.test(label(node)));
            if (button) return {state:'action', button, choice:label(button)};
        }
    }
    return {state:roots.size ? 'blocked' : 'none'};
})()"#;

fn dismiss_draft(page: &mut Page<'_>, active: &dyn Fn() -> Result<bool>) -> Result<()> {
    let started = Instant::now();
    let mut clicked = None;
    loop {
        ensure!(active()?, "已停止生成");
        let prompt = page.eval(&format!(
            "(() => {{ const {{state, choice}} = {DRAFT_PROMPT}; return {{state, choice}}; }})()"
        ))?;
        match prompt["state"].as_str() {
            Some("none")
                if clicked.is_some() || started.elapsed() >= Duration::from_millis(1500) =>
            {
                return Ok(());
            }
            Some("action") => {
                let choice = prompt["choice"].as_str().context("无法读取讯飞缓存按钮")?;
                if clicked.as_deref() != Some(choice) {
                    let choice_json = serde_json::to_string(choice)?;
                    let button = format!(
                        "(() => {{ const prompt = {DRAFT_PROMPT}; return prompt.choice === {choice_json} ? prompt.button : null; }})()"
                    );
                    if page.click_expression(&button).is_ok() {
                        clicked = Some(choice.to_owned());
                    }
                }
            }
            _ => {}
        }
        if started.elapsed() >= Duration::from_secs(8) {
            bail!("讯飞本地编辑缓存弹窗仍在，请在浏览器选择空白开始或清空缓存后继续");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn read_rows(page: &mut Page<'_>) -> Result<Vec<String>> {
    let value = page.eval(EDITOR_ROWS)?;
    let rows = value.as_array().context("讯飞编辑器尚未就绪")?;
    Ok(rows
        .iter()
        .map(|row| row.as_str().unwrap_or_default().trim().to_owned())
        .collect())
}

fn focus_editor(page: &mut Page<'_>) -> Result<()> {
    page.click_expression(EDITOR)?;
    ensure!(
        page.eval(&format!("document.activeElement === ({EDITOR})"))?
            .as_bool()
            == Some(true),
        "讯飞编辑器被浮层遮挡，未发送清空或输入操作"
    );
    Ok(())
}

fn is_empty(page: &mut Page<'_>) -> Result<bool> {
    Ok(read_rows(page)?
        .iter()
        .all(|row| row.trim_matches(['\u{200b}', '\u{feff}']).is_empty()))
}

fn clear_editor(page: &mut Page<'_>, active: &dyn Fn() -> Result<bool>) -> Result<()> {
    dismiss_draft(page, active)?;
    close_panel(page, active)?;
    page.press_escape()?;
    thread::sleep(Duration::from_millis(35));
    if is_empty(page)? {
        return Ok(());
    }
    focus_editor(page)?;
    page.select_all()?;
    page.press_backspace()?;
    let cleared = wait_until(
        || {
            ensure!(active()?, "已停止生成");
            is_empty(page)
        },
        Duration::from_secs(1),
        Duration::from_millis(45),
        "讯飞未响应编辑器清空",
    );
    if cleared.is_ok() {
        return Ok(());
    }
    ensure!(active()?, "已停止生成");
    // If a browser shortcut was consumed by the editor, target the same editable
    // through the native selection, then send a real deletion event.
    let selected = page.eval(&format!(
        r#"(() => {{
        const editor = {EDITOR};
        if (editor !== document.activeElement) return false;
        const selection = window.getSelection();
        if (!selection) return false;
        const range = document.createRange();
        range.selectNodeContents(editor);
        selection.removeAllRanges();
        selection.addRange(range);
        return editor.contains(selection.anchorNode) && editor.contains(selection.focusNode);
    }})()"#
    ))?;
    ensure!(
        selected == Value::Bool(true),
        "讯飞编辑器失去焦点，未发送清空操作"
    );
    page.press_backspace()?;
    wait_until(
        || {
            ensure!(active()?, "已停止生成");
            is_empty(page)
        },
        Duration::from_secs(2),
        Duration::from_millis(60),
        "讯飞编辑器清空后仍有旧内容",
    )
}

pub(super) fn input_rows(
    page: &mut Page<'_>,
    rows: &[String],
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<()> {
    ensure!(!rows.is_empty(), "多人配音作品没有可录入的行");
    progress(0.01, "正在检查讯飞缓存并清空旧稿".into());
    clear_editor(page, active)?;
    ensure!(active()?, "已停止生成");
    focus_editor(page)?;
    page.insert_text(&rows.join("\n"))?;
    progress(0.05, format!("正在录入 {} 行", rows.len()));
    wait_until(
        || {
            ensure!(active()?, "已停止生成");
            Ok(read_rows(page)? == rows)
        },
        Duration::from_secs(8),
        Duration::from_millis(60),
        "多人配音编辑器行数与文本回读不一致",
    )
}
