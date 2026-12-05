use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use wordtts_protocol::VoiceParams;

use crate::browser::Page;

use super::{apply_voice, close_panel, select_rows, verify_marks, wait_until};

// The public editor marks queued ranges after a Ctrl/Cmd pointerup. A
// browser Selection alone is sufficient only for the contiguous fallback.
const QUEUE_STATE: &str = r#"(() => {
    const rows = Array.from(document.querySelectorAll('.ssml-editor p'));
    const pending = Array.from(document.querySelectorAll('.msq-pending-range'))
        .filter(node => !node.parentElement?.closest('.msq-pending-range'));
    const badge = Array.from(document.querySelectorAll('.msq-queue-badge')).map(el => el.textContent).join(' ');
    const count = Math.max(pending.length, Number(badge.match(/已选\s*(\d+)\s*段/)?.[1] ?? 0));
    const indices = pending.map(node => {
        const row = rows.indexOf(node.closest('.ssml-editor p'));
        if (row >= 0) return row;
        const index = node.getAttribute('data-row-index') ?? node.getAttribute('data-paragraph-index') ?? node.getAttribute('data-editor-row');
        return index !== null && /^\d+$/.test(index) && +index < rows.length ? +index : null;
    });
    return { count, rows: indices.length === count && indices.every(index => index !== null) ? indices : null };
})()"#;

#[derive(Deserialize)]
struct QueueState {
    count: usize,
    rows: Option<Vec<usize>>,
}

fn queue_state(page: &mut Page<'_>) -> Result<QueueState> {
    serde_json::from_value(page.eval(QUEUE_STATE)?).context("无法读取讯飞多段选区队列")
}

fn clear_queue(page: &mut Page<'_>, active: &dyn Fn() -> Result<bool>) -> Result<()> {
    page.press_escape()?;
    wait_until(
        || {
            ensure!(active()?, "已停止生成");
            Ok(queue_state(page)?.count == 0)
        },
        Duration::from_secs(2),
        Duration::from_millis(65),
        "讯飞多段选区未清空",
    )
}

fn select_queue(
    page: &mut Page<'_>,
    rows: &[String],
    indices: &[usize],
    active: &dyn Fn() -> Result<bool>,
) -> Result<()> {
    ensure!(queue_state(page)?.count == 0, "讯飞仍有旧的多段选区");
    let expected: BTreeSet<_> = indices.iter().copied().collect();
    let mut remaining = indices.to_vec();
    for attempt in 0..=2 {
        for index in remaining {
            ensure!(active()?, "已停止生成");
            let selection = select_rows(page, rows, index, index)?;
            let x = selection["x"].as_f64().context("讯飞选区横坐标不可用")?;
            let y = selection["y"].as_f64().context("讯飞选区纵坐标不可用")?;
            thread::sleep(Duration::from_millis(20));
            page.release_modified_pointer(x, y)?;
            thread::sleep(Duration::from_millis(20));
            if indices.len() > 1 && index == indices[0] && attempt == 0 {
                // On an older editor without the queue, proceed to contiguous
                // ranges after the first row instead of trying the entire work.
                wait_until(
                    || {
                        ensure!(active()?, "已停止生成");
                        Ok(queue_state(page)?.count > 0)
                    },
                    Duration::from_millis(550),
                    Duration::from_millis(55),
                    "当前讯飞页面未启用多段选区",
                )?;
            }
        }
        let started = Instant::now();
        let snapshot = loop {
            ensure!(active()?, "已停止生成");
            let snapshot = queue_state(page)?;
            if snapshot.count == indices.len()
                && snapshot
                    .rows
                    .as_ref()
                    .is_none_or(|rows| rows.iter().copied().collect::<BTreeSet<_>>() == expected)
            {
                return Ok(());
            }
            if started.elapsed() >= Duration::from_secs(2) {
                break snapshot;
            }
            thread::sleep(Duration::from_millis(90));
        };
        let observed = snapshot.rows.context("讯飞多段选区行号无法核对")?;
        let actual: BTreeSet<_> = observed.iter().copied().collect();
        ensure!(
            actual.len() == observed.len() && actual.is_subset(&expected),
            "讯飞多段选区包含重复行或额外行"
        );
        remaining = expected.difference(&actual).copied().collect();
    }
    anyhow::bail!("讯飞多段选区缺少目标行")
}

fn apply_ranges(
    page: &mut Page<'_>,
    rows: &[String],
    indices: &[usize],
    signature: &(String, String, VoiceParams),
    active: &dyn Fn() -> Result<bool>,
) -> Result<String> {
    let mut selected = String::new();
    for range in indices.chunk_by(|before, after| *after == *before + 1) {
        ensure!(active()?, "已停止生成");
        let apply = |page: &mut Page<'_>| -> Result<String> {
            select_rows(page, rows, range[0], range[range.len() - 1])?;
            apply_voice(page, signature, rows, range, active)
        };
        let speaker = match apply(page) {
            Ok(speaker) => speaker,
            Err(error) => {
                ensure!(active()?, "已停止生成");
                ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
                close_panel(page, active)?;
                apply(page).with_context(|| format!("重新标注音色失败，首次错误为 {error:#}"))?
            }
        };
        ensure!(
            selected.is_empty() || selected == speaker,
            "同一配置的音色回读不一致"
        );
        selected = speaker;
    }
    Ok(selected)
}

pub(super) fn apply_voices(
    page: &mut Page<'_>,
    rows: &[String],
    signatures: &[(String, String, VoiceParams)],
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<()> {
    let mut groups: Vec<(&(String, String, VoiceParams), Vec<usize>)> = Vec::new();
    for (index, signature) in signatures.iter().enumerate() {
        if let Some((_, indices)) = groups.iter_mut().find(|(key, _)| *key == signature) {
            indices.push(index);
        } else {
            groups.push((signature, vec![index]));
        }
    }
    let mut done = 0;
    let mut queue_available = true;
    let mut verified = Vec::new();
    for (signature @ (_, name, params), indices) in groups {
        ensure!(active()?, "已停止生成");
        progress(
            0.15 + 0.35 * done as f64 / rows.len() as f64,
            format!("正在设置 {name}，已完成 {done}/{} 行", rows.len()),
        );
        let mut speaker = None;
        if queue_available && indices.len() > 1 {
            let attempt = select_queue(page, rows, &indices, active)
                .and_then(|_| apply_voice(page, signature, rows, &indices, active));
            match attempt {
                Ok(id) => {
                    clear_queue(page, active)?;
                    speaker = Some(id);
                }
                Err(error) => {
                    ensure!(active()?, "已停止生成");
                    close_panel(page, active)?;
                    clear_queue(page, active)?;
                    eprintln!("讯飞多段选区切换为连续区间：{error:#}");
                    queue_available = false;
                }
            }
        }
        let speaker = match speaker {
            Some(speaker) => speaker,
            None => apply_ranges(page, rows, &indices, signature, active)?,
        };
        done += indices.len();
        verified.push((speaker, *params, indices));
    }
    for (speaker, params, indices) in verified {
        verify_marks(page, &speaker, params, rows, &indices)
            .context("多人配音最终回读发现音色、参数或正文明细不一致")?;
    }
    Ok(())
}
