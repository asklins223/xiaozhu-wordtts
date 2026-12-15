use anyhow::{Context, Result, ensure};
use wordtts_protocol::ReviewScoring;

use crate::browser::Page;

pub(super) const RESPONSE_QUESTION_KEYWORD_WEIGHT: f32 = 0.7;

/// 平台的“关键词得分权重”随关键词一起存进 keyPoints；没有关键词的题
/// 平台不落这份数据，权重会一直是模板默认值，不能按 0.7 填写或校验。
pub(super) fn has_keyword(scoring: &ReviewScoring) -> bool {
    scoring
        .keyword
        .as_ref()
        .is_some_and(|field| !field.text.trim().is_empty())
}

pub(super) fn fill(page: &mut Page<'_>, card: &str, scoring: &ReviewScoring) -> Result<()> {
    for (label, expected) in fields(scoring) {
        let inputs = field_inputs(card, label);
        let actual = read_value(page, &inputs, label)?;
        if let Some(actual) = actual {
            if actual != expected {
                page.fill_expression(&format!("({inputs})[0]"), expected)
                    .with_context(|| format!("填写「{label}」"))?;
                ensure!(
                    read_value(page, &inputs, label)?.as_deref() == Some(expected),
                    "填写后的「{label}」与文稿不一致"
                );
            }
        } else {
            ensure!(expected.is_empty(), "试题缺少「{label}」输入框");
        }
    }
    Ok(())
}

pub(super) fn fill_keyword_weight(page: &mut Page<'_>, card: &str, expected: f32) -> Result<()> {
    let inputs = weight_inputs(card);
    let actual =
        read_value(page, &inputs, "关键词得分权重")?.context("试题缺少“关键词得分权重”输入框")?;
    if parse_weight(&actual) != Some(expected) {
        page.fill_expression(&format!("({inputs})[0]"), &expected.to_string())
            .context("填写“关键词得分权重”")?;
    }
    verify_keyword_weight(page, card, expected)
}

pub(super) fn verify_keyword_weight(page: &mut Page<'_>, card: &str, expected: f32) -> Result<()> {
    let inputs = weight_inputs(card);
    let actual = read_value(page, &inputs, "关键词得分权重")?.unwrap_or_default();
    ensure!(
        parse_weight(&actual) == Some(expected),
        "保存后的“关键词得分权重”应为 {expected}"
    );
    Ok(())
}

pub(super) fn verify(page: &mut Page<'_>, card: &str, scoring: &ReviewScoring) -> Result<()> {
    for (label, expected) in fields(scoring) {
        let actual = read_value(page, &field_inputs(card, label), label)?;
        ensure!(
            actual.as_deref().unwrap_or_default() == expected,
            "保存后的「{label}」与文稿不一致"
        );
    }
    Ok(())
}

fn fields(scoring: &ReviewScoring) -> [(&'static str, &str); 2] {
    [
        (
            "关键词",
            scoring.keyword.as_ref().map_or("", |field| &field.text),
        ),
        (
            "错误回答",
            scoring
                .wrong_answer
                .as_ref()
                .map_or("", |field| &field.text),
        ),
    ]
}

fn read_value(page: &mut Page<'_>, inputs: &str, label: &str) -> Result<Option<String>> {
    let values: Vec<String> =
        serde_json::from_value(page.eval(&format!("({inputs}).map(input => input.value)"))?)?;
    ensure!(values.len() <= 1, "试题有多个「{label}」输入框");
    Ok(values.into_iter().next())
}

fn weight_inputs(card: &str) -> String {
    format!(
        r#"(() => {{
            const card = ({card});
            if (!card) return [];
            const visible = el => el.getBoundingClientRect().width > 0
                && el.getBoundingClientRect().height > 0
                && getComputedStyle(el).visibility === 'visible';
            return Array.from(card.querySelectorAll(
                '.weightInputContent input:not([type="file"]), .weightInputContent textarea'
            )).filter(visible);
        }})()"#
    )
}

fn parse_weight(value: &str) -> Option<f32> {
    let weight = value.trim().parse::<f32>().ok()?;
    weight.is_finite().then_some(weight)
}

fn field_inputs(card: &str, label: &str) -> String {
    format!(
        r#"(() => {{
            const card = ({card});
            if (!card) return [];
            const labels = {label:?} === '关键词' ? ['关键词', '关键字'] : ['错误回答', '错误答案'];
            const matches = text => labels.includes(text.replace(/[\s*＊:：]/g, ''));
            const visible = el => el.getBoundingClientRect().width > 0
                && el.getBoundingClientRect().height > 0 && getComputedStyle(el).visibility === 'visible';
            const controls = Array.from(card.querySelectorAll('input:not([type="file"]), textarea')).filter(visible);
            const prompted = controls.filter(input => matches(input.placeholder.replace(/^请输入/, '')));
            if (prompted.length) return prompted;
            const labeled = new Set();
            for (const node of card.querySelectorAll('*')) {{
                if (node.children.length || !matches(node.textContent) || !visible(node)) continue;
                for (let row = node.parentElement; row && row !== card; row = row.parentElement) {{
                    const inputs = controls.filter(input => row.contains(input));
                    if (inputs.length === 1) labeled.add(inputs[0]);
                    if (inputs.length) break;
                }}
            }}
            return Array.from(labeled);
        }})()"#
    )
}
