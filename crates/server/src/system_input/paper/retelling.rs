//! 信息转述把听力原文、指导语、配图与题干放在不同页面区域。

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{Job, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup, Segment};

use super::{
    audio, card_expression, fill_answer_fields, fill_editor_in_scope, fill_figure_fields,
    fill_retelling_figure_field, fill_score_fields, labeled_editor_in_scope,
    labeled_input_in_scope, platform_text, prepare_retelling_figure, saved_image, verify,
    wait_for_expression,
};
use crate::browser::Page;
use crate::store::Store;

const CARD_KIND: &str = "录音题";
const GUIDANCE: &str = "题目指导文字";
const GUIDANCE_AUDIO: &str = "题目指导文字音频";
const GUIDANCE_PLAYS: &str = "题目指导文字播放次数(次)";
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
    } else if let Some(text) = group
        .entries
        .iter()
        .find_map(|entry| entry.guidance_text.as_deref())
    {
        let scope = guidance_scope(&page_scope(1), None);
        let expected = platform_text(text);
        if store.is_some() {
            fill_editor_in_scope(page, &scope, GUIDANCE, expected.as_ref())?;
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
        let card = card_expression(CARD_KIND, index);
        let number = entry.number.unwrap_or(index as u16 + 1).to_string();
        let reading_cue = retelling_reading_cue(entry, job);
        let image_plan = if reading_cue.is_some() {
            let figures = job
                .manuscript
                .review
                .as_ref()
                .context("信息转述阅图提示缺少配图")?
                .figures
                .as_slice();
            Some(retelling_images(entry, figures).context("信息转述阅图提示缺少思维导图")?)
        } else {
            None
        };
        if let (Some(store), Some(images)) = (store, image_plan) {
            // 先确认导图本身可完整渲染，再处理任何音频或题干字段，避免留下半套录入。
            prepare_retelling_figure(store, job, images.mind_map, None)
                .context("信息转述思维导图截图预检查失败")?;
            let prompt_map = images.compose_prompt.then_some(images.mind_map);
            prepare_retelling_figure(store, job, images.prompt, prompt_map)
                .context("信息转述首张提示图截图预检查失败")?;
        }
        for material in &entry.materials {
            let segment = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
                .context("信息转述及询问缺少材料正文")?;
            let control = material_control(segment, material.is_prompt_audio(), &card)?;
            bind_material(page, store, job, segment, &control).with_context(|| {
                format!(
                    "{}第{number}题的{}",
                    group.title,
                    control.text_label.unwrap_or(control.audio_label)
                )
            })?;
            if let Some(plays) = material.plays.or(control.default_plays) {
                let input = labeled_input_in_scope(&control.scope, &[control.plays_label]);
                number_field(page, store, &input, plays, control.plays_label)?;
            }
            if let Some((expression, duration)) = control.wait {
                number_field(page, store, &expression, duration, WAIT_TIME)?;
            }
        }
        if let Some(store) = store {
            fill_editor_in_scope(page, &card, "题干", platform_text(&entry.prompt).as_ref())?;
            fill_answer_fields(page, entry, &card, &number)?;
            fill_score_fields(page, entry, &card, entry.answer_seconds)?;
            if retelling {
                if let Some(images) = image_plan {
                    let prompt_map = images.compose_prompt.then_some(images.mind_map);
                    fill_retelling_figure_field(
                        page,
                        store,
                        job,
                        images.prompt,
                        prompt_map,
                        &page_scope(1),
                        &number,
                    )?;
                    for page_number in [2, 3] {
                        fill_retelling_figure_field(
                            page,
                            store,
                            job,
                            images.mind_map,
                            None,
                            &page_scope(page_number),
                            &number,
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
                    )?;
                }
            }
        } else {
            verify::verify_card(
                page,
                entry,
                index,
                CARD_KIND,
                false,
                &number,
                platform_text(&entry.prompt).as_ref(),
            )?;
            if retelling && let Some(images) = image_plan {
                for page_number in [1, 2, 3] {
                    let image = saved_image(&page_scope(page_number));
                    ensure!(
                        page.eval(&format!("!!({image})"))?.as_bool() == Some(true),
                        "保存后的信息转述页面{page_number}缺少配图"
                    );
                }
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
            number_field(page, store, &input, seconds, WAIT_TIME)?;
        }
    }
    Ok(())
}

struct Control {
    scope: String,
    text_label: Option<&'static str>,
    audio_label: &'static str,
    plays_label: &'static str,
    default_plays: Option<u16>,
    wait: Option<(String, u16)>,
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
    };
    if !cue {
        return Ok(control);
    }
    let filename = segment.filename_stem.as_deref().context("指导语缺少分类")?;
    let (kind, _) = filename.rsplit_once('-').context("指导语缺少分类")?;
    control.text_label = Some(GUIDANCE);
    control.audio_label = GUIDANCE_AUDIO;
    control.plays_label = GUIDANCE_PLAYS;
    control.default_plays = Some(1);
    control.scope = match kind {
        "信息转述题目指导文字" | "询问信息题目指导文字" => {
            guidance_scope(&page_scope(1), None)
        }
        "信息转述播放指导文字" | "信息转述阅图指导文字" => {
            guidance_scope(&recording_page, Some(false))
        }
        "信息转述准备指导文字" => {
            control.wait =
                duration(&segment.text).map(|seconds| (wait_input(&recording_page, true), seconds));
            guidance_scope(&recording_page, Some(true))
        }
        "信息转述阅图提示" => {
            control.text_label = None;
            control.audio_label = "图片音频";
            control.plays_label = "图片音频播放次数(次)";
            let first_page = page_scope(1);
            control.wait = duration(&segment.text)
                .map(|seconds| (labeled_input_in_scope(&first_page, &[WAIT_TIME]), seconds));
            first_page
        }
        "信息转述题干" => {
            control.text_label = Some(GUIDANCE);
            control.audio_label = GUIDANCE_AUDIO;
            control.plays_label = GUIDANCE_PLAYS;
            guidance_scope(&page_scope(3), None)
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
    let expected_text = platform_text(&segment.text);
    let region = audio::region(scope, control.audio_label);
    ensure!(
        page.eval(&format!("!!({region})"))?.as_bool() == Some(true),
        "缺少「{}」",
        control.audio_label
    );
    let stem = format!("{:04}", segment.id);
    if let Some(store) = store {
        if let Some(label) = label {
            fill_editor_in_scope(page, scope, label, expected_text.as_ref())?;
        }
        let input = audio::ensure_input(page, &region, control.audio_label)?;
        page.set_files_expression(&input, &[store.clip_path(job, segment.id)])?;
        wait_for_expression(page, &audio::rendered(&region, &stem), audio::timeout())?;
    } else if let Some(label) = label {
        verify::expect_text(
            page,
            &labeled_editor_in_scope(scope, label),
            expected_text.as_ref(),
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
        segment
            .filename_stem
            .as_deref()
            .is_some_and(|stem| stem.starts_with("信息转述阅图提示-"))
            .then_some(segment)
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
        .filter(|figure| matches!(&figure.content, ReviewFigureContent::ParagraphRange))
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
        .find(|figure| !matches!(&figure.content, ReviewFigureContent::ParagraphRange))?;
    let prompt = referenced
        .iter()
        .find(|figure| matches!(&figure.content, ReviewFigureContent::ParagraphRange))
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
                content: ReviewFigureContent::ParagraphRange,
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
                content: ReviewFigureContent::ParagraphRange,
            },
            ReviewFigure {
                id: 2,
                source: SourceSpan {
                    first: 10,
                    last: 15,
                },
                content: ReviewFigureContent::ParagraphRange,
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
