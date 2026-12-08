//! 试卷页面音频字段的定位与回显判定。
//!
//! 只认标签所在容器自己的 `.examAudioContent`：整页同名文本、别题同名文件
//! 都不能证明本字段已经绑定音频。定位规则与旧版页面适配器一致：标签可见，
//! 从标签向上最多 8 层找唯一的可见 `.examAudioContent`，并且不允许越过当前
//! 作用域——题卡内没有自己的音频字段时不能借用兄弟题卡的控件。标签允许
//! “原文音频*”这类带必填标记的嵌套写法，只看叶节点会漏。
//! “已有音频”时平台会移除 file input，只保留 `.showNameContent` 文件名和
//! `audio[src]` 预览；因此回显判定优先比文件名，没有文件名时接受预览。

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use std::thread;

use crate::browser::Page;

pub(super) fn timeout() -> Duration {
    if cfg!(test) {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(20)
    }
}

/// Clear an existing optional audio using the control owned by that field.
/// The legacy page adapter always removed stale question and answer-analysis
/// audio before saving, even when the current document did not provide audio
/// for those fields.
pub(super) fn clear_existing(page: &mut Page<'_>, region: &str, description: &str) -> Result<()> {
    let delete = format!(
        r#"(() => {{ const region = ({region}); if (!region) return null; const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }}; return Array.from(region.querySelectorAll('.deleteBtn img')).find(visible) || null; }})()"#
    );
    if page.eval(&format!("!!({delete})"))?.as_bool() != Some(true) {
        return Ok(());
    }
    page.click_expression(&delete)
        .with_context(|| format!("{description}清除已有音频失败"))?;
    let cleared = format!(
        r#"(() => {{ const region = ({region}); if (!region) return true; const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }}; return !Array.from(region.querySelectorAll('.deleteBtn img')).some(visible); }})()"#
    );
    super::wait_for_expression(page, &cleared, Duration::from_secs(15))
        .with_context(|| format!("{description}清除已有音频后页面仍显示旧文件"))
}

/// 指定作用域内第一个标签对应的音频区域；找不到时为 null。
pub(super) fn region(scope: &str, label: &str) -> String {
    region_at(scope, label, 0)
}

/// 指定作用域内第 `occurrence` 个标签对应的音频区域；找不到时为 null。
pub(super) fn region_at(scope: &str, label: &str, occurrence: usize) -> String {
    let labels = serde_json::to_string(&[label]).unwrap();
    format!("({})[{occurrence}] || null", regions(scope, &labels))
}

/// 全页可见标签（如材料区的“原文音频/音频”）对应的音频区域。
pub(super) fn page_region(labels: &[&str], occurrence: usize) -> String {
    let labels = serde_json::to_string(labels).unwrap();
    format!("({})[{occurrence}] || null", regions("document", &labels))
}

fn regions(scope: &str, labels: &str) -> String {
    format!(
        r#"(() => {{
            const scope = ({scope});
            if (!scope) return [];
            const visible = el => {{ const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }};
            const normalize = text => String(text || '').replace(/\s+/g, '').replace(/[*＊]/g, '');
            const wanted = new Set(({labels}).map(normalize));
            const nodes = Array.from(scope.querySelectorAll('*')).filter(el => visible(el) && wanted.has(normalize(el.textContent)));
            const regions = [];
            for (const labelEl of nodes) {{
                let node = labelEl;
                for (let level = 0; level < 8; level++) {{
                    node = node.parentElement;
                    if (!node) break;
                    const matches = Array.from(node.querySelectorAll('.examAudioContent')).filter(visible);
                    if (matches.length === 1) {{
                        if (!regions.includes(matches[0])) regions.push(matches[0]);
                        break;
                    }}
                    // 不允许越过当前作用域：题卡内缺字段时不能借用兄弟题卡的控件。
                    if (node === scope) break;
                }}
            }}
            return regions;
        }})()"#
    )
}

/// 确保区域里有上传控件；已有音频时先点字段自己的删除图标（旧版
/// `_audio_delete_near_label` 同规则），控件回来后再返回。
pub(crate) fn ensure_input(page: &mut Page<'_>, region: &str, description: &str) -> Result<String> {
    let input = input(region);
    if page.eval(&format!("!!({input})"))?.as_bool() == Some(true) {
        return Ok(input);
    }
    let delete = format!(
        r#"(() => {{ const region = ({region}); if (!region) return null; const visible = el => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; const target = Array.from(region.querySelectorAll('.deleteBtn img,.deleteBtn')).find(visible); return target || null; }})()"#
    );
    if page.eval(&format!("!!({delete})"))?.as_bool() == Some(true) {
        page.click_expression(&delete)?;
        let started = Instant::now();
        loop {
            if page.eval(&format!("!!({input})"))?.as_bool() == Some(true) {
                return Ok(input);
            }
            ensure!(
                started.elapsed() < Duration::from_secs(15),
                "{description}清除已有音频后上传控件没有出现"
            );
            thread::sleep(Duration::from_millis(150));
        }
    }
    anyhow::bail!("{description}没有找到上传控件（字段可能已有音频）")
}

/// 区域内唯一的上传控件；已有音频时平台不渲染 input，返回 null。
pub(super) fn input(region: &str) -> String {
    format!(
        "(() => {{ const region = ({region}); if (!region) return null; const inputs = Array.from(region.querySelectorAll('input[type=\"file\"]')); return inputs.length === 1 ? inputs[0] : null; }})()"
    )
}

/// 区域显示本次上传文件名的判定；没有文件名显示时才接受音频预览。
pub(super) fn rendered(region: &str, stem: &str) -> String {
    let stem = serde_json::to_string(stem).unwrap();
    format!(
        r#"(() => {{
            const region = ({region});
            if (!region) return false;
            const visible = el => {{ const rect = el.getBoundingClientRect(); return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }};
            const normalize = text => String(text || '').replace(/[^0-9A-Za-z\u4e00-\u9fff]+/g, '').toLowerCase();
            const expected = normalize({stem});
            const displays = Array.from(region.querySelectorAll('.showNameContent')).filter(visible);
            if (expected && displays.some(el => normalize(el.textContent).includes(expected))) return true;
            if (displays.length) return false;
            return Array.from(region.querySelectorAll('audio[src]')).some(visible);
        }})()"#
    )
}
