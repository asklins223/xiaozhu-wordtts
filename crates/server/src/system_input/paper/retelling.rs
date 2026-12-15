//! 信息转述把听力原文、指导语、配图与题干放在不同页面区域。

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{
    Job, RetellingCue, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup, Segment,
};

use super::super::pacing::{self, Beat};
use super::{
    audio, card_number_expression, fill_answer_fields, fill_editor_in_scope, fill_figure_fields,
    fill_retelling_figure_field, fill_score_fields, labeled_editor_in_scope,
    labeled_input_in_scope, platform_text, prepare_retelling_figure, saved_image, trace_step,
    verify, wait_for_expression,
};
use crate::browser::Page;
use crate::store::Store;

const CARD_KIND: &str = "录音题";
const GUIDANCE: &str = "题目指导文字";
const GUIDANCE_AUDIO: &str = "题目指导文字音频";
const GUIDANCE_PLAYS: &str = "题目指导文字播放次数(次)";
const WAIT_TIME: &str = "等待时长(秒)";

pub(super) fn applies(section: &ReviewGroup) -> bool {
    section.is_information_retelling() || section.title == "询问信息"
}

pub(super) fn fill(
    page: &mut Page<'_>,
    store: &Store,
    job: &Job,
    record: &ReviewGroup,
    group: &ReviewGroup,
) -> Result<()> {
    visit(page, Some(store), job, record, group)
}

pub(super) fn verify(
    page: &mut Page<'_>,
    job: &Job,
    record: &ReviewGroup,
    group: &ReviewGroup,
) -> Result<()> {
    visit(page, None, job, record, group)
}

fn visit(
    page: &mut Page<'_>,
    store: Option<&Store>,
    job: &Job,
    record: &ReviewGroup,
    group: &ReviewGroup,
) -> Result<()> {
    let retelling = group.is_information_retelling();
    if retelling {
        ensure!(group.entries.len() == 1, "信息转述模板只能录入一题");
    }
    for (index, entry) in group.entries.iter().enumerate() {
        let number = entry.number.unwrap_or(index as u16 + 1);
        let card = card_expression_for_entry(record, group, index)?;
        ensure!(
            page.eval(&format!("!!({card})"))?.as_bool() == Some(true),
            "{}第{number}题没有唯一匹配的录音题卡，已停止填写以避免写错题",
            group.title
        );
    }

    let image_plans = group
        .entries
        .iter()
        .map(|entry| {
            let reading_cue = retelling && retelling_reading_cue(entry, job).is_some();
            if reading_cue {
                let figures = job
                    .manuscript
                    .review
                    .as_ref()
                    .context("信息转述阅图提示缺少配图")?
                    .figures
                    .as_slice();
                Ok(Some(
                    retelling_images(entry, figures).context("信息转述阅图提示缺少思维导图")?,
                ))
            } else {
                Ok(None)
            }
        })
        .collect::<Result<Vec<_>>>()?;

    if let Some(store) = store {
        for (index, images) in image_plans
            .iter()
            .enumerate()
            .filter_map(|(index, images)| images.as_ref().map(|images| (index, images)))
        {
            // 先确认导图本身可完整渲染，再处理任何音频或题干字段，避免留下半套录入。
            prepare_retelling_figure(store, job, images.mind_map, None, None)
                .context("信息转述思维导图截图预检查失败")?;
            let prompt_map = images.compose_prompt.then_some(images.mind_map);
            let cue_text = retelling_reading_cue(&group.entries[index], job)
                .map(|segment| segment.text.as_str());
            prepare_retelling_figure(store, job, images.prompt, prompt_map, cue_text)
                .context("信息转述首张提示图截图预检查失败")?;
        }
    }

    // 先完成所有音频和图片上传。平台上传可能重建题卡，若边上传边填答案，
    // 后续页面更新会清空前一题已填写的内容。
    for (index, entry) in group.entries.iter().enumerate() {
        let number = entry.number.unwrap_or(index as u16 + 1);
        let card = card_expression_for_entry(record, group, index)?;
        let number = number.to_string();
        for material in &entry.materials {
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("信息转述及询问缺少材料正文")?;
            let control = material_control(segment, material.is_prompt_audio(), &card)?;
            let label = control.text_label.unwrap_or(control.audio_label);
            trace_step(
                store.map(|store| (store, job.id)),
                &format!("{}第{number}题定位并上传「{label}」", group.title),
                || bind_material(page, store, job, segment, &control),
            )
            .with_context(|| format!("{}第{number}题的{label}", group.title))?;
        }
    }

    if let Some(store) = store {
        for (index, entry) in group.entries.iter().enumerate() {
            let number = entry.number.unwrap_or(index as u16 + 1).to_string();
            if retelling {
                if let Some(images) = image_plans[index] {
                    let prompt_map = images.compose_prompt.then_some(images.mind_map);
                    trace_step(
                        Some((store, job.id)),
                        &format!("信息转述第{number}题上传第一页提示图"),
                        || {
                            fill_retelling_figure_field(
                                page,
                                store,
                                job,
                                images.prompt,
                                prompt_map,
                                retelling_reading_cue(entry, job)
                                    .map(|segment| segment.text.as_str()),
                                &page_scope(1),
                                &number,
                            )
                        },
                    )?;
                    for page_number in [2, 3] {
                        trace_step(
                            Some((store, job.id)),
                            &format!("信息转述第{number}题上传第{page_number}页思维导图"),
                            || {
                                fill_retelling_figure_field(
                                    page,
                                    store,
                                    job,
                                    images.mind_map,
                                    None,
                                    None,
                                    &page_scope(page_number),
                                    &number,
                                )
                            },
                        )?;
                    }
                } else {
                    fill_figure_fields(
                        page,
                        store,
                        job,
                        &entry.figure_ids,
                        &page_scope(2),
                        &number,
                        true,
                    )?;
                }
            }
        }
    }

    for (index, entry) in group.entries.iter().enumerate() {
        let number = entry.number.unwrap_or(index as u16 + 1);
        let card = card_expression_for_entry(record, group, index)?;
        for material in &entry.materials {
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("信息转述及询问缺少材料正文")?;
            let control = material_control(segment, material.is_prompt_audio(), &card)?;
            let label = control.text_label.unwrap_or(control.audio_label);
            trace_step(
                store.map(|store| (store, job.id)),
                &format!("{}第{number}题填写「{label}」字段", group.title),
                || {
                    fill_material_fields(
                        page,
                        store,
                        segment,
                        material.plays.or(control.default_plays),
                        &control,
                    )
                },
            )?;
        }
    }

    if !retelling
        && let Some(text) = group
            .entries
            .iter()
            .find_map(|entry| entry.guidance_text.as_deref())
    {
        let scope = guidance_scope(&page_scope(1), None);
        let expected = platform_text(text);
        if store.is_some() {
            trace_step(
                store.map(|store| (store, job.id)),
                "填写询问信息总指导语",
                || fill_editor_in_scope(page, &scope, GUIDANCE, expected.as_ref()),
            )?;
        } else {
            verify::expect_text(
                page,
                &labeled_editor_in_scope(&scope, GUIDANCE),
                expected.as_ref(),
                GUIDANCE,
            )?;
        }
    }

    for (index, entry) in group.entries.iter().enumerate() {
        let number = entry.number.unwrap_or(index as u16 + 1);
        let card = card_expression_for_entry(record, group, index)?;
        let number = number.to_string();
        if store.is_some() {
            if !retelling {
                trace_step(
                    store.map(|store| (store, job.id)),
                    &format!("{}第{number}题填写题干", group.title),
                    || {
                        fill_editor_in_scope(
                            page,
                            &card,
                            "题干",
                            platform_text(&entry.prompt).as_ref(),
                        )
                    },
                )?;
            }
            trace_step(
                store.map(|store| (store, job.id)),
                &format!("{}第{number}题填写参考答案", group.title),
                || fill_answer_fields(page, entry, &card, &number),
            )?;
            trace_step(
                store.map(|store| (store, job.id)),
                &format!("{}第{number}题填写分数与答题时长", group.title),
                || fill_score_fields(page, entry, &card, entry.answer_seconds),
            )?;
            pacing::pace(page, Beat::Item)?;
        } else {
            verify::verify_card_in_scope(
                page,
                entry,
                &card,
                CARD_KIND,
                false,
                &number,
                (!retelling)
                    .then(|| platform_text(&entry.prompt))
                    .as_deref(),
                None,
            )?;
            if retelling && image_plans[index].is_some() {
                for page_number in [1, 2, 3] {
                    let image = saved_image(&page_scope(page_number));
                    ensure!(
                        page.eval(&format!("!!({image})"))?.as_bool() == Some(true),
                        "保存后的信息转述页面{page_number}缺少配图"
                    );
                }
                let images = image_plans[index].expect("前面已检查阅图配图");
                ensure!(
                    images.prompt != 0 && images.mind_map != 0,
                    "信息转述配图计划无效"
                );
            } else if retelling && !entry.figure_ids.is_empty() {
                let image = saved_image(&page_scope(2));
                ensure!(
                    page.eval(&format!("!!({image})"))?.as_bool() == Some(true),
                    "保存后的信息转述缺少配图"
                );
            }
        }
        if !retelling && let Some(seconds) = entry.preparation_seconds {
            let question_page = format!("({card})?.closest('.rightMiddleContent')");
            let input = labeled_input_in_scope(&question_page, &[WAIT_TIME]);
            trace_step(
                store.map(|store| (store, job.id)),
                &format!("询问信息第{number}题填写准备时长"),
                || number_field(page, store, &input, seconds, WAIT_TIME),
            )?;
        }
    }
    if store.is_some() {
        visit(page, None, job, record, group)
            .with_context(|| format!("{}录入后完整回读", group.title))?;
    }
    Ok(())
}

fn card_expression_for_entry(
    record: &ReviewGroup,
    target: &ReviewGroup,
    index: usize,
) -> Result<String> {
    let mut preceding_cards = 0usize;
    let number = platform_question_number(
        std::slice::from_ref(record),
        target,
        index,
        &mut preceding_cards,
    )
    .with_context(|| format!("无法将「{}」映射到当前录入记录的题号", target.title))?;
    let number = u16::try_from(number).context("平台题号超出范围")?;
    Ok(card_number_expression(CARD_KIND, number))
}

fn platform_question_number(
    groups: &[ReviewGroup],
    target: &ReviewGroup,
    index: usize,
    preceding_cards: &mut usize,
) -> Option<usize> {
    for group in groups {
        let same_group = group.title == target.title
            && group.entries.len() == target.entries.len()
            && group
                .entries
                .iter()
                .zip(&target.entries)
                .all(|(left, right)| left.number == right.number && left.prompt == right.prompt);
        if same_group {
            return (index < group.entries.len()).then_some(*preceding_cards + index + 1);
        }
        *preceding_cards += group.entries.len();
        if let Some(number) =
            platform_question_number(&group.groups, target, index, preceding_cards)
        {
            return Some(number);
        }
    }
    None
}

struct Control {
    scope: String,
    text_label: Option<&'static str>,
    audio_label: &'static str,
    plays_label: &'static str,
    default_plays: Option<u16>,
    wait: Option<(String, u16)>,
    wait_text: Option<String>,
}

fn material_control(segment: &Segment, cue: bool, card: &str) -> Result<Control> {
    let recording_page = page_scope(2);
    let mut control = Control {
        scope: recording_page.clone(),
        text_label: Some("听力原文"),
        audio_label: "原文音频",
        plays_label: "原文播放次数(次)",
        default_plays: None,
        wait: None,
        wait_text: None,
    };
    if !cue {
        return Ok(control);
    }
    let filename = segment.filename_stem.as_deref().context("指导语缺少分类")?;
    let (kind, _) = filename.rsplit_once('-').context("指导语缺少分类")?;
    let cue = RetellingCue::from_filename_prefix(kind)
        .with_context(|| format!("无法定位「{kind}」的录入字段"))?;
    control.text_label = Some(GUIDANCE);
    control.audio_label = GUIDANCE_AUDIO;
    control.plays_label = GUIDANCE_PLAYS;
    control.default_plays = Some(1);
    control.scope = match cue {
        RetellingCue::Directions | RetellingCue::AskingDirections => {
            guidance_scope(&page_scope(1), None)
        }
        RetellingCue::PlaybackDirections | RetellingCue::ReadingDirections => {
            guidance_scope(&recording_page, Some(false))
        }
        RetellingCue::PrepareRetelling => {
            control.wait =
                duration(&segment.text).map(|seconds| (wait_input(&recording_page, true), seconds));
            guidance_scope(&recording_page, Some(true))
        }
        RetellingCue::ReadPoints => {
            control.text_label = None;
            control.audio_label = "图片音频";
            control.plays_label = "图片音频播放次数(次)";
            let first_page = page_scope(1);
            control.wait = duration(&segment.text)
                .map(|seconds| (labeled_input_in_scope(&first_page, &[WAIT_TIME]), seconds));
            control.wait_text = Some(labeled_input_in_scope(&first_page, &["等待提示文本"]));
            first_page
        }
        RetellingCue::Starter => {
            control.text_label = Some(GUIDANCE);
            control.audio_label = GUIDANCE_AUDIO;
            control.plays_label = GUIDANCE_PLAYS;
            guidance_scope(&page_scope(3), None)
        }
        RetellingCue::PrepareQuestion => {
            guidance_scope(&format!("({card})?.closest('.rightMiddleContent')"), None)
        }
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
    let region = audio::region(scope, control.audio_label);
    ensure!(
        page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
        "缺少「{}」",
        control.audio_label
    );
    let stem = format!("{:04}", segment.id);
    if let Some(store) = store {
        let input = audio::ensure_input(page, &region, control.audio_label)?;
        page.set_files_expression(&input, &[store.clip_path(job, segment.id)])?;
        wait_for_expression(page, &audio::rendered(&region, &stem), audio::timeout())?;
    }
    ensure!(
        page.eval(&audio::rendered(&region, &stem))?.as_bool() == Some(true),
        "「{}」未回读到对应音频",
        control.audio_label
    );
    Ok(())
}

fn fill_material_fields(
    page: &mut Page<'_>,
    store: Option<&Store>,
    segment: &Segment,
    plays: Option<u16>,
    control: &Control,
) -> Result<()> {
    if let Some(label) = control.text_label {
        let expected = platform_text(&segment.text);
        if store.is_some() {
            fill_editor_in_scope(page, &control.scope, label, expected.as_ref())?;
        } else {
            verify::expect_text(
                page,
                &labeled_editor_in_scope(&control.scope, label),
                expected.as_ref(),
                label,
            )?;
        }
    }
    if let Some(plays) = plays {
        let input = labeled_input_in_scope(&control.scope, &[control.plays_label]);
        number_field(page, store, &input, plays, control.plays_label)?;
    }
    if let Some((input, duration)) = &control.wait {
        number_field(page, store, input, *duration, WAIT_TIME)?;
    }
    if let Some(input) = &control.wait_text {
        let expected = platform_text(&segment.text);
        text_field(page, store, input, expected.as_ref(), "等待提示文本")?;
    }
    Ok(())
}

fn text_field(
    page: &mut Page<'_>,
    store: Option<&Store>,
    input: &str,
    expected: &str,
    label: &str,
) -> Result<()> {
    if store.is_some() {
        page.fill_expression(input, expected)?;
    }
    let actual = page.eval(&format!("({input})?.value ?? null"))?;
    ensure!(actual.as_str() == Some(expected), "填写{label}后回读不一致");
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RetellingImages {
    prompt: u32,
    mind_map: u32,
    compose_prompt: bool,
}

fn retelling_reading_cue<'a>(entry: &ReviewEntry, job: &'a Job) -> Option<&'a Segment> {
    entry.materials.iter().find_map(|material| {
        let segment = job
            .manuscript
            .segments
            .iter()
            .find(|segment| segment.id == material.segment_id)?;
        (RetellingCue::from_segment(segment) == Some(RetellingCue::ReadPoints)).then_some(segment)
    })
}

fn retelling_images(entry: &ReviewEntry, figures: &[ReviewFigure]) -> Option<RetellingImages> {
    let referenced = entry
        .figure_ids
        .iter()
        .filter_map(|id| figures.iter().find(|figure| figure.id == *id))
        .collect::<Vec<_>>();
    let paragraph_ranges = referenced
        .iter()
        .filter(|figure| matches!(&figure.content, ReviewFigureContent::ParagraphRange { .. }))
        .collect::<Vec<_>>();
    if let Some((prompt, mind_map)) = paragraph_ranges.iter().find_map(|prompt| {
        paragraph_ranges
            .iter()
            .find(|mind_map| {
                prompt.id != mind_map.id
                    && prompt.source.first < mind_map.source.first
                    && prompt.source.last == mind_map.source.last
                    && prompt.source.contains(mind_map.source.first)
            })
            .map(|mind_map| (*prompt, *mind_map))
    }) {
        return Some(RetellingImages {
            prompt: prompt.id,
            mind_map: mind_map.id,
            compose_prompt: false,
        });
    }
    let mind_map = referenced
        .iter()
        .find(|figure| !matches!(&figure.content, ReviewFigureContent::ParagraphRange { .. }))?;
    let prompt = referenced
        .iter()
        .find(|figure| matches!(&figure.content, ReviewFigureContent::ParagraphRange { .. }))
        .or_else(|| {
            referenced
                .iter()
                .rev()
                .find(|figure| figure.id != mind_map.id)
        })
        .unwrap_or(mind_map);
    Some(RetellingImages {
        prompt: prompt.id,
        mind_map: mind_map.id,
        compose_prompt: true,
    })
}

/// 预览和录入共用同一套出图规则：界面里看到的就是录入时会用的那张图。
pub(in crate::system_input) fn preview_figure_path(
    store: &Store,
    job: &Job,
    figure_id: u32,
) -> Result<std::path::PathBuf> {
    let review = job.manuscript.review.as_ref().context("文稿缺少核对数据")?;
    let figure = review
        .figures
        .iter()
        .find(|figure| figure.id == figure_id)
        .context("题目引用的图片不存在")?;
    match &figure.content {
        ReviewFigureContent::Diagram { .. } | ReviewFigureContent::Table { .. } => {
            super::figure_path(store, job, figure_id, true, None, None)
        }
        ReviewFigureContent::ParagraphRange { .. } => {
            let entry = all_entries(&review.groups)
                .into_iter()
                .find(|entry| entry.figure_ids.contains(&figure_id))
                .filter(|entry| retelling_reading_cue(entry, job).is_some());
            let cue_text = entry.and_then(|entry| {
                retelling_reading_cue(entry, job).map(|segment| segment.text.as_str())
            });
            let prompt_map = entry
                .and_then(|entry| retelling_images(entry, &review.figures))
                .filter(|images| images.prompt == figure_id && images.compose_prompt)
                .map(|images| images.mind_map);
            super::figure_path(store, job, figure_id, true, prompt_map, cue_text)
        }
        _ => anyhow::bail!("仅支持预览思维导图和转述提示图"),
    }
}

fn all_entries(groups: &[ReviewGroup]) -> Vec<&ReviewEntry> {
    fn collect<'a>(groups: &'a [ReviewGroup], output: &mut Vec<&'a ReviewEntry>) {
        for group in groups {
            output.extend(group.entries.iter());
            collect(&group.groups, output);
        }
    }
    let mut output = Vec::new();
    collect(groups, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{Language, SegmentKind, SourceSpan};

    #[test]
    fn final_mind_map_prompt_sets_image_audio_and_reading_wait() {
        let segment = Segment {
            id: 18,
            location: "第 106 段".into(),
            text: "现在你有15秒钟的时间阅读思维导图。".into(),
            language: Language::Chinese,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: Some("信息转述阅图提示-1".into()),
            voice_role: None,
            script: Vec::new(),
        };
        let control = material_control(&segment, true, "recording-card").unwrap();

        assert_eq!(control.text_label, None);
        assert_eq!(control.audio_label, "图片音频");
        assert_eq!(control.plays_label, "图片音频播放次数(次)");
        assert_eq!(control.default_plays, Some(1));
        assert!(control.scope.contains("页面1"));
        assert_eq!(control.wait.as_ref().map(|(_, seconds)| *seconds), Some(15));
        assert!(control.wait_text.as_ref().unwrap().contains("等待提示文本"));
    }

    #[test]
    fn jiangmen_key_point_prompt_uses_image_audio_and_one_play() {
        let segment = Segment {
            id: 20,
            location: "第 106 段".into(),
            text: "现在，你有15秒钟的时间阅读要点提示。".into(),
            language: Language::Chinese,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: Some("信息转述阅图提示-1".into()),
            voice_role: None,
            script: Vec::new(),
        };
        let control = material_control(&segment, true, "recording-card").unwrap();

        assert_eq!(control.text_label, None);
        assert_eq!(control.audio_label, "图片音频");
        assert_eq!(control.plays_label, "图片音频播放次数(次)");
        assert_eq!(control.default_plays, Some(1));
        assert!(control.scope.contains("页面1"));
        assert_eq!(control.wait.as_ref().map(|(_, seconds)| *seconds), Some(15));
    }

    #[test]
    fn retelling_starter_uses_third_page_guidance_audio() {
        let segment = Segment {
            id: 19,
            location: "第 110 段".into(),
            text: "Last Saturday, Lucy saw a little bird.".into(),
            language: Language::English,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: Some("信息转述题干-1".into()),
            voice_role: None,
            script: Vec::new(),
        };
        let control = material_control(&segment, true, "recording-card").unwrap();

        assert_eq!(control.text_label, Some(GUIDANCE));
        assert_eq!(control.audio_label, GUIDANCE_AUDIO);
        assert_eq!(control.plays_label, GUIDANCE_PLAYS);
        assert!(control.scope.contains("页面3"));
    }

    #[test]
    fn inquiry_total_guidance_uses_question_guidance_audio_field() {
        let segment = Segment {
            id: 21,
            location: "第 110 段".into(),
            text: "你希望了解更多关于Susan那天的经历。".into(),
            language: Language::Chinese,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: Some("询问信息题目指导文字-1".into()),
            voice_role: None,
            script: Vec::new(),
        };
        let control = material_control(&segment, true, "recording-card").unwrap();

        assert_eq!(control.text_label, Some(GUIDANCE));
        assert_eq!(control.audio_label, GUIDANCE_AUDIO);
        assert_eq!(control.plays_label, GUIDANCE_PLAYS);
        assert_eq!(control.default_plays, Some(1));
        assert!(control.scope.contains("页面1"));
        assert!(control.scope.contains("题目指导文字"));
    }

    #[test]
    fn foshan_image_plan_composes_prompt_and_reuses_the_diagram() {
        let entry = wordtts_protocol::ReviewEntry {
            figure_ids: vec![1, 2],
            ..Default::default()
        };
        let figures = [
            ReviewFigure {
                id: 1,
                source: SourceSpan::paragraph(10),
                content: ReviewFigureContent::Diagram { rows: Vec::new() },
            },
            ReviewFigure {
                id: 2,
                source: SourceSpan { first: 9, last: 12 },
                content: ReviewFigureContent::ParagraphRange { points: Vec::new() },
            },
        ];

        assert_eq!(
            retelling_images(&entry, &figures),
            Some(RetellingImages {
                prompt: 2,
                mind_map: 1,
                compose_prompt: true,
            })
        );
    }

    #[test]
    fn jiangmen_image_plan_uses_prompt_and_point_ranges_without_composing_twice() {
        let entry = wordtts_protocol::ReviewEntry {
            figure_ids: vec![1, 2],
            ..Default::default()
        };
        let figures = [
            ReviewFigure {
                id: 1,
                source: SourceSpan { first: 9, last: 15 },
                content: ReviewFigureContent::ParagraphRange { points: Vec::new() },
            },
            ReviewFigure {
                id: 2,
                source: SourceSpan {
                    first: 10,
                    last: 15,
                },
                content: ReviewFigureContent::ParagraphRange { points: Vec::new() },
            },
        ];

        assert_eq!(
            retelling_images(&entry, &figures),
            Some(RetellingImages {
                prompt: 1,
                mind_map: 2,
                compose_prompt: false,
            })
        );
    }
}
