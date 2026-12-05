//! 佛山信息转述把听力原文、指导语、配图与题干放在不同页面区域。

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{Job, ReviewGroup, Segment};

use super::{
    audio, card_expression, fill_answer_fields, fill_editor_in_scope, fill_figure_fields,
    fill_score_fields, labeled_editor_in_scope, labeled_input_in_scope, saved_image, verify,
    wait_for_expression,
};
use crate::browser::Page;
use crate::store::Store;

const CARD_KIND: &str = "录音题";
const GUIDANCE: &str = "题目指导文字";
const GUIDANCE_AUDIO: &str = "题目指导文字音频";
const GUIDANCE_PLAYS: &str = "题目指导文字播放次数(次)";
const WAIT_TEXT: &str = "等待提示文本";
const WAIT_TIME: &str = "等待时长(秒)";

pub(super) fn applies(section: &ReviewGroup) -> bool {
    matches!(section.title.as_str(), "信息转述" | "询问信息")
}

pub(super) fn fill(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    group: &ReviewGroup,
) -> Result<()> {
    visit(page, Some(store), job, group)
}

pub(super) fn verify(page: &mut Page<'_>, job: &Job, group: &ReviewGroup) -> Result<()> {
    visit(page, None, job, group)
}

fn visit(page: &mut Page<'_>, store: Option<&Store>, job: &Job, group: &ReviewGroup) -> Result<()> {
    let retelling = group.title == "信息转述";
    if retelling {
        ensure!(group.entries.len() == 1, "信息转述模板只能录入一题");
    }
    for (index, entry) in group.entries.iter().enumerate() {
        let card = card_expression(CARD_KIND, index);
        let number = entry.number.unwrap_or(index as u16 + 1).to_string();
        for material in &entry.materials {
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("信息转述及询问缺少材料正文")?;
            let control = material_control(segment, material.is_prompt_audio(), &card)?;
            bind_material(page, store, job, segment, &control)
                .with_context(|| format!("{}第{number}题的{}", group.title, control.text_label))?;
            if let Some(plays) = material.plays.or(control.default_plays) {
                let input = labeled_input_in_scope(&control.scope, &[control.plays_label]);
                number_field(page, store, &input, plays, control.plays_label)?;
            }
            if let Some((expression, duration)) = control.wait {
                number_field(page, store, &expression, duration, WAIT_TIME)?;
            }
        }
        let image_page = page_scope(2);
        if let Some(store) = store {
            fill_editor_in_scope(page, &card, "题干", &entry.prompt)?;
            fill_answer_fields(page, entry, &card, &number)?;
            fill_score_fields(page, entry, &card, false)?;
            if retelling {
                fill_figure_fields(page, store, job, &entry.figure_ids, &image_page, &number)?;
            }
        } else {
            verify::verify_card(page, entry, index, CARD_KIND, false, &number, &entry.prompt)?;
            if retelling && !entry.figure_ids.is_empty() {
                let image = saved_image(&image_page);
                ensure!(
                    page.eval(&format!("!!({image})"))?.as_bool() == Some(true),
                    "保存后的信息转述缺少配图"
                );
            }
        }
        if !retelling && let Some(seconds) = entry.preparation_seconds {
            let question_page = format!("({card})?.closest('.rightMiddleContent')");
            let input = labeled_input_in_scope(&question_page, &[WAIT_TIME]);
            number_field(page, store, &input, seconds, WAIT_TIME)?;
        }
    }
    Ok(())
}

struct Control {
    scope: String,
    text_label: &'static str,
    audio_label: &'static str,
    plays_label: &'static str,
    default_plays: Option<u16>,
    wait: Option<(String, u16)>,
}

fn material_control(segment: &Segment, cue: bool, card: &str) -> Result<Control> {
    let recording_page = page_scope(2);
    let mut control = Control {
        scope: recording_page.clone(),
        text_label: "听力原文",
        audio_label: "原文音频",
        plays_label: "原文播放次数(次)",
        default_plays: None,
        wait: None,
    };
    if !cue {
        return Ok(control);
    }
    let filename = segment.filename_stem.as_deref().context("指导语缺少分类")?;
    let (kind, _) = filename.rsplit_once('-').context("指导语缺少分类")?;
    control.text_label = GUIDANCE;
    control.audio_label = GUIDANCE_AUDIO;
    control.plays_label = GUIDANCE_PLAYS;
    control.default_plays = Some(1);
    control.scope = match kind {
        "信息转述题目指导文字" | "询问信息题目指导文字" => {
            guidance_scope(&page_scope(1), None)
        }
        "信息转述播放指导文字" | "信息转述阅图指导文字" if segment.text.contains("听录音") => {
            guidance_scope(&recording_page, Some(false))
        }
        "信息转述准备指导文字" => {
            control.wait =
                duration(&segment.text).map(|seconds| (wait_input(&recording_page, true), seconds));
            guidance_scope(&recording_page, Some(true))
        }
        "信息转述阅图提示" | "信息转述阅图指导文字" => {
            control.text_label = WAIT_TEXT;
            control.audio_label = "图片音频";
            control.plays_label = "图片音频播放次数(次)";
            control.wait = duration(&segment.text)
                .map(|seconds| (wait_input(&recording_page, false), seconds));
            recording_page
        }
        "信息转述题干" => {
            control.text_label = "题干";
            control.audio_label = "题干音频";
            control.plays_label = "题干播放次数(次)";
            card.to_owned()
        }
        "询问信息准备指导文字" => {
            guidance_scope(&format!("({card})?.closest('.rightMiddleContent')"), None)
        }
        _ => anyhow::bail!("无法定位「{kind}」的录入字段"),
    };
    Ok(control)
}

fn bind_material(
    page: &mut Page<'_>,
    store: Option<&Store>,
    job: &Job,
    segment: &Segment,
    control: &Control,
) -> Result<()> {
    let scope = &control.scope;
    let label = control.text_label;
    let region = audio::region(scope, control.audio_label);
    ensure!(
        page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
        "缺少「{}」",
        control.audio_label
    );
    let stem = format!("{:04}", segment.id);
    if let Some(store) = store {
        if label == WAIT_TEXT {
            page.fill_expression(&labeled_input_in_scope(scope, &[label]), &segment.text)?;
        } else {
            fill_editor_in_scope(page, scope, label, &segment.text)?;
        }
        let input = audio::ensure_input(page, &region, control.audio_label)?;
        page.set_files_expression(&input, &[store.clip_path(job, segment.id)])?;
        wait_for_expression(page, &audio::rendered(&region, &stem), audio::timeout())?;
    } else if label == WAIT_TEXT {
        let input = labeled_input_in_scope(scope, &[label]);
        let actual = page.eval(&format!("({input})?.value"))?;
        ensure!(
            actual.as_str() == Some(&segment.text),
            "保存后的「{label}」与文稿不一致"
        );
    } else {
        verify::expect_text(
            page,
            &labeled_editor_in_scope(scope, label),
            &segment.text,
            label,
        )?;
    }
    ensure!(
        page.eval(&audio::rendered(&region, &stem))?.as_bool() == Some(true),
        "「{}」未回读到对应音频",
        control.audio_label
    );
    Ok(())
}

fn number_field(
    page: &mut Page<'_>,
    store: Option<&Store>,
    input: &str,
    number: u16,
    label: &str,
) -> Result<()> {
    if store.is_some() {
        page.fill_expression(input, &number.to_string())?;
    }
    verify::expect_number(page, input, f32::from(number), label)
}

fn page_scope(number: u8) -> String {
    format!(
        r#"(() => {{
        const visible = el => el.getClientRects().length && getComputedStyle(el).visibility === 'visible';
        const pages = Array.from(document.querySelectorAll('.rightMiddleContent')).filter(el => visible(el) &&
            Array.from(el.querySelectorAll('*')).some(node => !node.children.length && visible(node) && node.innerText.trim().replace(/\s+/g, '') === '页面{number}'));
        return pages.length === 1 ? pages[0] : null;
    }})()"#
    )
}

fn guidance_scope(scope: &str, after_recording: Option<bool>) -> String {
    let side = after_recording.map_or("null", |after| if after { "true" } else { "false" });
    format!(
        r#"(() => {{
        const root = ({scope});
        if (!root) return null;
        const visible = el => el.getClientRects().length && getComputedStyle(el).visibility === 'visible';
        const labels = el => el.innerText.trim().replace(/\s+|[*＊]/g, '');
        const position = (a, b) => Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
        const original = Array.from(root.querySelectorAll('.textWord')).filter(el => visible(el) && labels(el) === '听力原文');
        const after = {side};
        if (after !== null && original.length !== 1) return null;
        const fields = Array.from(root.querySelectorAll('.textAudioContent')).filter(el => visible(el) &&
            Array.from(el.querySelectorAll('.textWord')).some(node => visible(node) && labels(node) === '题目指导文字') &&
            (after === null || position(original[0], el) === after));
        return fields.length === 1 ? fields[0] : null;
    }})()"#
    )
}

fn wait_input(scope: &str, after: bool) -> String {
    format!(
        r#"(() => {{
        const root = ({scope});
        if (!root) return null;
        const labels = Array.from(root.querySelectorAll('.textWord')).filter(el => el.getClientRects().length);
        const original = labels.findIndex(el => el.innerText.trim() === '听力原文');
        if (original < 0) return null;
        const matches = labels.filter((el, i) => el.innerText.trim() === '{WAIT_TIME}' && (i > original) === {after});
        if (matches.length !== 1) return null;
        for (let node = matches[0].parentElement; node && node !== root; node = node.parentElement) {{
            const inputs = Array.from(node.querySelectorAll('input:not([type=file])')).filter(el => el.getClientRects().length);
            if (inputs.length) return inputs.length === 1 ? inputs[0] : null;
        }}
        return null;
    }})()"#
    )
}

fn duration(text: &str) -> Option<u16> {
    let (prefix, _) = text.split_once('秒')?;
    prefix
        .trim_end()
        .rsplit(|ch: char| !ch.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}
