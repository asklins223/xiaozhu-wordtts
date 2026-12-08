use anyhow::Result;
use wordtts_protocol::{ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup};

use super::headings::section;
use super::{
    ANSWER_TIME, PLAIN_SCRIPT_TRIGGER, Paragraph, SPEAKER_MARKER, Script, Segments, answer_label,
    body_only, control_line, is_chinese, is_major_boundary, item_score_in, numbered_answers,
    paragraph_span, payload_before_control, plays_in, record_answer_end, retelling, script_label,
    seconds_in,
};

pub(super) fn record_retelling(
    paragraphs: &[Paragraph],
    group: &mut ReviewGroup,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<()> {
    let boundary = paragraphs
        .iter()
        .position(|p| {
            section(&p.text).is_some_and(|(number, _)| matches!(number, "二" | "2" | "２"))
        })
        .unwrap_or(paragraphs.len());
    // 旧版 RE_SECTION_END：第二节标题与第一条“参考答案/答题区域”都结束第一节正文。
    let record_end = paragraphs
        .iter()
        .position(|p| answer_label(&p.text).is_some())
        .unwrap_or(paragraphs.len())
        .min(boundary);
    let record = &paragraphs[..record_end];
    let repeat = &paragraphs[boundary..];
    // 本节答案只读到第二节或下一大题标题，不把后续题号算进来。
    let answers_end = paragraphs[record_end..]
        .iter()
        .position(|p| is_major_boundary(&p.text))
        .map_or(paragraphs.len(), |offset| record_end + offset)
        .min(boundary);
    let answer_area = &paragraphs[..answers_end];
    let source = paragraph_span(record);
    let mut recorded = ReviewGroup::named("第一节 · 听后记录", source);
    let tables: Vec<_> = figures
        .iter()
        .filter(|figure| {
            source.is_some_and(|source| source.contains(figure.source.first))
                && matches!(figure.content, ReviewFigureContent::Table { .. })
        })
        .take(1)
        .map(|figure| figure.id)
        .collect();
    let mut script = Script::default();
    let mut collecting = false;
    let mut plain_pending = false;
    // 旧版只在录音稿标记、“听短文N遍”或说话人标记后收集正文，中文控制行即停。
    for p in record {
        if p.table {
            continue;
        }
        if record_answer_end(&p.text) {
            collecting = false;
            plain_pending = false;
            continue;
        }
        let text = &p.text;
        if collecting {
            if let Some(payload) = payload_before_control(text) {
                let payload = payload.trim();
                if !payload.is_empty() && !is_chinese(payload) {
                    script.push(p, payload);
                }
                collecting = false;
                plain_pending = false;
                continue;
            }
            if is_chinese(text) || control_line(text) {
                collecting = false;
                continue;
            }
            script.push(p, text);
            continue;
        }
        if let Some(inline) = script_label(text) {
            collecting = true;
            plain_pending = false;
            script.push(p, inline);
        } else if PLAIN_SCRIPT_TRIGGER.is_match(text) {
            plain_pending = true;
        } else if plain_pending {
            // 正文与控制提示挤在同一段时，只截取控制前的英文前缀；
            // 纯控制行不消耗触发状态（旧版同样先收尾再等正文）。
            if let Some(payload) = payload_before_control(text) {
                if !payload.is_empty() && !is_chinese(payload) {
                    collecting = true;
                    plain_pending = false;
                    script.push(p, payload);
                }
            } else if !is_chinese(text) && !control_line(text) {
                collecting = true;
                plain_pending = false;
                script.push(p, text);
            }
        } else if SPEAKER_MARKER.is_match(text) {
            collecting = true;
            script.push(p, text);
        }
    }
    let requested = exam_audio_naming.then(|| format!("{}-第一节听后记录-1", group.title));
    let material = script.finish_legacy(
        segments,
        "听后记录并转述信息录音稿",
        requested.as_deref(),
        plays_in(record),
    )?;
    let record_score = item_score_in(record).or(Some(1.0));
    for (number, answers) in numbered_answers(&body_only(answer_area)) {
        let entry = ReviewEntry {
            number: Some(number),
            prompt: String::from("填写信息记录表"),
            source: tables
                .first()
                .and_then(|id| figures.iter().find(|figure| figure.id == *id))
                .map(|figure| figure.source),
            answers: answers.references.values,
            answer_source: answers.references.source,
            scoring: answers.scoring,
            materials: material.iter().cloned().collect(),
            answer_seconds: seconds_in(record, &ANSWER_TIME),
            score: record_score,
            figure_ids: tables.clone(),
            ..Default::default()
        };
        recorded.entries.push(entry);
    }
    if recorded.entries.is_empty()
        && let Some(material) = &material
    {
        recorded.entries.push(ReviewEntry {
            prompt: "听后记录".into(),
            source,
            materials: vec![material.clone()],
            figure_ids: tables.clone(),
            ..Default::default()
        });
    }
    group.groups.push(recorded);
    if !repeat.is_empty() {
        let mut repeated = ReviewGroup::named("第二节 · 信息转述", paragraph_span(repeat));
        let mut entry = retelling(repeat, &group.title, figures, segments, material)?;
        entry.figure_ids.extend(tables);
        repeated.entries.push(entry);
        group.groups.push(repeated);
    }
    Ok(())
}
