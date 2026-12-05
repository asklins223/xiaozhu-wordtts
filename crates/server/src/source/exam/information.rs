use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use wordtts_protocol::{
    ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup, ReviewOption, VoiceRole,
};

static POINTS_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:现在[，,]?\s*)?你有\s*[0-9０-９]+\s*秒(?:钟)?\s*(?:的时间)?\s*阅读(?:以下|下列)?\s*(?:要点提示|提示要点)\s*[。.]?$",
    )
    .unwrap()
});
static PLAYBACK_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^下面[，,]?\s*(?:请)?听录音\s*[一二两三四五六七八九十0-9０-９]+\s*遍\s*[。.]?$")
        .unwrap()
});
static ASK_DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]{1,4})\s*秒(?:钟)?\s*(?:的)?提问时间").unwrap());

use super::headings::section;
use super::{
    ANSWER_TIME, EXPECTED_COUNT, PREPARATION, Paragraph, Script, Segments, answer_label,
    apply_marked_answer, body_only, figures_in, is_english, item_score_in_text, letter_options,
    number_and_text, numbered_answers, paragraph_span, plays_in, reference_answers, retelling,
    score_in_text, scoring_annotation, scoring_fields, script_label, seconds_in, without_tech,
};

pub(super) fn info_acquisition(
    paragraphs: &[Paragraph],
    group: &mut ReviewGroup,
    figures: &[ReviewFigure],
    segments: &mut Segments,
) -> Result<()> {
    let sections = numbered_sections(paragraphs);
    let mut last_number = None;
    let mut track = 0usize;
    for (heading, block) in sections {
        let title = if heading.contains("听选信息") {
            "听选信息"
        } else if heading.contains("回答问题") {
            "回答问题"
        } else {
            heading.trim()
        };
        let mut section = ReviewGroup::named(title, paragraph_span(block));
        let section_score = score_in_text(heading);
        let cues = block
            .iter()
            .enumerate()
            .filter_map(|(index, paragraph)| {
                if paragraph.table {
                    return None;
                }
                let cue = paragraph.text.starts_with("听第")
                    || paragraph.text.starts_with("听下面一段")
                        && paragraph.text.contains("回答第");
                cue.then_some(index)
            })
            .collect::<Vec<_>>();
        let chunks = if cues.is_empty() {
            vec![(0, block.len())]
        } else {
            cues.iter()
                .enumerate()
                .map(|(index, &start)| (start, cues.get(index + 1).copied().unwrap_or(block.len())))
                .collect()
        };
        for (start, end) in chunks {
            let chunk = &block[start..end];
            let script_index = chunk
                .iter()
                .position(|paragraph| script_label(&paragraph.text).is_some());
            let question_limit = script_index.unwrap_or(chunk.len());
            let question_area = &chunk[..question_limit];
            let appendix = script_index
                .map(|start| numbered_answers(&body_only(&chunk[start..])))
                .unwrap_or_default();
            let mut prompts = Vec::new();
            for (index, paragraph) in question_area.iter().enumerate() {
                if paragraph.table {
                    continue;
                }
                let text = paragraph.text.trim();
                if answer_label(text).is_some() || scoring_annotation(text).is_some() {
                    continue;
                }
                let explicit = number_and_text(text);
                let english_question = is_english(text) && text.ends_with('?');
                if explicit.is_none() && !english_question {
                    continue;
                }
                if let Some((number, prompt)) = explicit {
                    prompts.push((index, Some(number), prompt.to_owned()));
                } else {
                    prompts.push((index, None, text.to_owned()));
                }
            }
            let mut script = Script::default();
            if let Some(script_index) = script_index {
                let mut recording = false;
                for paragraph in &chunk[script_index..] {
                    if paragraph.table {
                        continue;
                    }
                    if let Some(inline) = script_label(&paragraph.text) {
                        recording = true;
                        script.push(paragraph, inline);
                    } else if recording {
                        if answer_label(&paragraph.text).is_some() {
                            break;
                        }
                        script.push(paragraph, &paragraph.text);
                    }
                }
            }
            let question_score = item_score_in_text(heading).or_else(|| {
                section_score.map(|score| {
                    let count = EXPECTED_COUNT
                        .captures(heading)
                        .and_then(|matched| matched[1].parse::<usize>().ok())
                        .unwrap_or(prompts.len());
                    score / count.max(1) as f32
                })
            });
            let start_entry = section.entries.len();
            for (ordinal, &(index, number, ref prompt)) in prompts.iter().enumerate() {
                let next = prompts
                    .get(ordinal + 1)
                    .map(|(next, _, _)| *next)
                    .unwrap_or(question_limit);
                let question = &question_area[index..next];
                let inferred = number.is_none();
                let number = match number {
                    Some(number) => {
                        last_number = Some(number);
                        Some(number)
                    }
                    None => {
                        let inferred = last_number.map(|number| number + 1);
                        last_number = inferred;
                        inferred
                    }
                };
                let mut scoring = scoring_fields(&body_only(question));
                let source = paragraph_span(question);
                let mut option_source = None;
                let mut options = if title == "听选信息" {
                    question
                        .iter()
                        .skip(1)
                        .take_while(|p| answer_label(&p.text).is_none())
                        .flat_map(|paragraph| {
                            let options = info_options(paragraph);
                            if options.iter().any(|option| option.correct) {
                                option_source = Some(paragraph.span());
                            }
                            options
                        })
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let mut answers = reference_answers(&body_only(question));
                if let Some(appendix) = number.and_then(|number| appendix.get(&number)) {
                    appendix.merge_into(&mut answers, &mut scoring);
                }
                let matches_answer = |option: &ReviewOption| {
                    let option_key = normalized_answer(&option.text);
                    answers
                        .values
                        .iter()
                        .any(|answer| normalized_answer(answer) == option_key)
                };
                if options.iter().any(&matches_answer) {
                    for option in &mut options {
                        option.correct = matches_answer(option);
                    }
                }
                let mut entry = ReviewEntry {
                    number,
                    inferred_number: inferred,
                    prompt: prompt.clone(),
                    source,
                    options,
                    answers: answers.values,
                    answer_source: answers.source.or(option_source),
                    scoring,
                    answer_seconds: seconds_in(block, &ANSWER_TIME),
                    score: question_score,
                    figure_ids: figures_in(figures, source, false),
                    ..Default::default()
                };
                apply_marked_answer(&mut entry);
                let sequence = number.map_or(section.entries.len() + 1, usize::from);
                if let Some(mut stem) = segments.material(
                    prompt,
                    question[0].span(),
                    format!("问题{sequence}"),
                    None,
                )? {
                    stem.question_prompt = true;
                    let speaker = question
                        .iter()
                        .find(|paragraph| !paragraph.table)
                        .map(|paragraph| paragraph.text.trim())
                        .and_then(stem_speaker)
                        .unwrap_or(if sequence % 2 == 1 { 'M' } else { 'W' });
                    segments.items.last_mut().unwrap().voice_role = Some(if speaker == 'M' {
                        VoiceRole::Male
                    } else {
                        VoiceRole::Female
                    });
                    entry.materials.push(stem);
                }
                section.entries.push(entry);
            }
            track += 1;
            let material = script.finish(
                segments,
                format!("{}-{track}", group.title),
                plays_in(block),
            )?;
            if let Some(material) = material {
                for entry in &mut section.entries[start_entry..] {
                    entry.materials.insert(0, material.clone());
                }
            }
        }
        group.groups.push(section);
    }
    Ok(())
}

fn stem_speaker(text: &str) -> Option<char> {
    let rest = super::number_and_text(text).map_or(text, |(_, body)| body);
    let captures = super::SPEAKER_MARKER.captures(rest.trim())?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .and_then(|matched| matched.as_str().chars().next())
        .map(|character| character.to_ascii_uppercase())
}

fn info_options(paragraph: &Paragraph) -> Vec<ReviewOption> {
    let text = paragraph.text.trim();
    if !text.starts_with(['(', '（']) || !text.ends_with([')', '）']) || !text.contains('/') {
        return letter_options(paragraph);
    }
    // Keep byte offsets into the source paragraph so Word's red runs can identify the answer.
    let start = text.chars().next().unwrap().len_utf8();
    let end = text.len() - text.chars().next_back().unwrap().len_utf8();
    let inside = &text[start..end];
    let mut offset = paragraph.text.len() - paragraph.text.trim_start().len() + start;
    let mut options = Vec::new();
    for option in inside.split('/') {
        let start = offset + option.len() - option.trim_start().len();
        offset += option.len() + 1;
        let text = option.trim();
        if !text.is_empty() {
            options.push(ReviewOption {
                label: char::from(b'A' + options.len().min(25) as u8).to_string(),
                text: text.to_owned(),
                correct: paragraph.red_in(start, start + text.len()),
            });
        }
    }
    options
}

fn normalized_answer(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '。', '!', '！', '?', '？'])
        .replace('’', "'")
        .to_lowercase()
}

pub(super) fn info_retelling_ask(
    paragraphs: &[Paragraph],
    group: &mut ReviewGroup,
    figures: &[ReviewFigure],
    extra_figures: &mut Vec<ReviewFigure>,
    segments: &mut Segments,
) -> Result<()> {
    let sections = numbered_sections(paragraphs);
    for (heading, block) in sections {
        if heading.contains("信息转述") || heading.contains("短文复述") {
            let mut entry = retelling(block, "信息转述", figures, segments, None)?;
            let points = retelling_prompt_range(block);
            if let Some(range) = points {
                let next_id = figures
                    .iter()
                    .chain(extra_figures.iter())
                    .map(|figure| figure.id)
                    .max()
                    .unwrap_or(0)
                    + 1;
                extra_figures.push(ReviewFigure {
                    id: next_id,
                    source: range,
                    content: ReviewFigureContent::ParagraphRange,
                });
                if !entry.figure_ids.contains(&next_id) {
                    entry.figure_ids.push(next_id);
                }
            }
            if !entry.materials.is_empty() {
                add_retelling_stems(block, points.is_some(), &mut entry, segments)?;
            }
            if entry.prompt.is_empty() {
                entry.prompt = "信息转述".into();
            }
            entry.score = score_in_text(heading);
            let mut section = ReviewGroup::named("信息转述", paragraph_span(block));
            section.entries.push(entry);
            group.groups.push(section);
        } else if heading.contains("询问") || heading.contains("提问") {
            let mut section = ReviewGroup::named("询问信息", paragraph_span(block));
            let answer_start = block
                .iter()
                .position(|paragraph| answer_label(&paragraph.text).is_some())
                .unwrap_or(block.len());
            let mut answers_by_number = numbered_answers(&block[answer_start..]);
            let mut starts = Vec::new();
            for (index, paragraph) in block[..answer_start].iter().enumerate() {
                if let Some((number, prompt)) = number_and_text(&paragraph.text) {
                    starts.push((index, number, prompt.to_owned()));
                }
            }
            let question_score = item_score_in_text(heading)
                .or_else(|| score_in_text(heading).map(|score| score / starts.len().max(1) as f32));
            let introduction = starts.first().and_then(|(index, _, _)| {
                block[..*index]
                    .iter()
                    .find(|p| p.text.contains("问题") && p.text.contains("提问时间"))
            });
            for (ordinal, &(index, number, ref prompt)) in starts.iter().enumerate() {
                let end = starts
                    .get(ordinal + 1)
                    .map(|(next, _, _)| *next)
                    .map_or(answer_start, |next| next.min(answer_start));
                let question = &block[index..end];
                let source = paragraph_span(question);
                let answers = answers_by_number.remove(&number).unwrap_or_default();
                let mut entry = ReviewEntry {
                    number: Some(number),
                    prompt: prompt.clone(),
                    source,
                    answers: answers.references.values,
                    answer_source: answers.references.source,
                    scoring: answers.scoring,
                    score: question_score,
                    preparation_seconds: seconds_in(block, &PREPARATION),
                    answer_seconds: seconds_in(block, &ASK_DURATION)
                        .or_else(|| seconds_in(block, &ANSWER_TIME)),
                    figure_ids: figures_in(figures, source, false),
                    ..Default::default()
                };
                if ordinal == 0
                    && let Some(introduction) = introduction
                {
                    add_retelling_cue(
                        &mut entry,
                        segments,
                        introduction,
                        &introduction.text,
                        "询问信息题目指导文字",
                        1,
                    )?;
                }
                let previous = ordinal
                    .checked_sub(1)
                    .map_or(0, |previous| starts[previous].0 + 1);
                if let Some(p) = block[previous..index]
                    .iter()
                    .rev()
                    .find(|p| !p.text.trim().is_empty())
                    && p.text.starts_with("请你准备")
                    && p.text.contains("问题")
                {
                    add_retelling_cue(
                        &mut entry,
                        segments,
                        p,
                        &p.text,
                        "询问信息准备指导文字",
                        u32::from(number),
                    )?;
                }
                section.entries.push(entry);
            }
            group.groups.push(section);
        }
    }
    Ok(())
}

/// 定位“阅读要点提示”与“听录音”之间的英文要点段落。
fn retelling_prompt_range(paragraphs: &[Paragraph]) -> Option<wordtts_protocol::SourceSpan> {
    let reading = paragraphs
        .iter()
        .position(|paragraph| POINTS_PROMPT.is_match(paragraph.text.trim()))?;
    let playback = paragraphs
        .iter()
        .skip(reading + 1)
        .position(|paragraph| PLAYBACK_PROMPT.is_match(paragraph.text.trim()))
        .map(|offset| reading + 1 + offset)?;
    let points = paragraphs
        .get(reading + 1..playback)?
        .iter()
        .filter(|paragraph| !paragraph.text.trim().is_empty())
        .collect::<Vec<_>>();
    if points.is_empty()
        || !points
            .iter()
            .all(|paragraph| is_english(paragraph.text.trim()))
    {
        return None;
    }
    Some(wordtts_protocol::SourceSpan {
        first: points.first()?.number,
        last: points.last()?.number,
    })
}

fn add_retelling_stems(
    paragraphs: &[Paragraph],
    with_points: bool,
    entry: &mut ReviewEntry,
    segments: &mut Segments,
) -> Result<()> {
    let Some(recording) = paragraphs
        .iter()
        .position(|p| script_label(&p.text).is_some())
    else {
        return Ok(());
    };
    let preamble: Vec<_> = paragraphs[..recording]
        .iter()
        .filter(|p| !p.table && !p.text.trim().is_empty())
        .collect();
    let Some((first, rest)) = preamble.split_first() else {
        return Ok(());
    };

    let prompt = preamble.iter().rev().find_map(|p| {
        let text = p.text.trim();
        let (prefix, tail) = text.rsplit_once(['：', ':'])?;
        if !is_english(tail) {
            return None;
        }
        let start = prefix
            .rfind(['。', '？', '！', '?', '!'])
            .map_or(0, |index| {
                index + prefix[index..].chars().next().unwrap().len_utf8()
            });
        Some((*p, text[start..].trim()))
    });
    let first_text = first.text.trim();
    let instruction = prompt
        .filter(|(p, _)| p.number == first.number)
        .and_then(|(_, text)| first_text.strip_suffix(text))
        .unwrap_or(first_text)
        .trim();
    if !is_english(instruction) {
        add_retelling_cue(
            entry,
            segments,
            first,
            instruction,
            "信息转述题目指导文字",
            1,
        )?;
    }
    let cues = rest
        .iter()
        .copied()
        .take_while(|p| prompt.is_none_or(|(after, _)| p.number <= after.number))
        .flat_map(|p| {
            let text = prompt
                .filter(|(after, _)| p.number == after.number)
                .and_then(|(_, end)| p.text.trim().strip_suffix(end))
                .unwrap_or(p.text.trim());
            text.split_inclusive(['。', '！', '？'])
                .map(move |text| (p, text.trim()))
        })
        .filter(|(_, text)| !text.is_empty())
        .collect::<Vec<_>>();
    let is_playback = |text: &str| PLAYBACK_PROMPT.is_match(text) || text.starts_with("请听录音");
    let playback = cues.iter().position(|(_, text)| is_playback(text));
    for (index, (p, text)) in cues.into_iter().enumerate() {
        let before_playback = playback.is_some_and(|position| index < position);
        let kind = if is_playback(text) {
            "信息转述播放指导文字"
        } else if (with_points && POINTS_PROMPT.is_match(text))
            || (before_playback
                && text.starts_with("现在")
                && text.contains("秒")
                && (text.contains("阅读") || text.contains("准备")))
        {
            "信息转述阅图提示"
        } else if (text.starts_with("现在") || text.starts_with("下面"))
            && text.contains("准备")
            && text.contains("秒")
        {
            "信息转述准备指导文字"
        } else {
            continue;
        };
        add_retelling_cue(entry, segments, p, text, kind, 1)?;
    }
    if let Some((p, text)) = prompt {
        add_retelling_cue(entry, segments, p, text, "信息转述题干", 1)?;
        entry.prompt = text.into();
    }
    Ok(())
}

fn add_retelling_cue(
    entry: &mut ReviewEntry,
    segments: &mut Segments,
    paragraph: &Paragraph,
    text: &str,
    kind: &str,
    number: u32,
) -> Result<()> {
    if let Some(mut material) =
        segments.material(text, paragraph.span(), format!("{kind}-{number}"), None)?
    {
        material.role = Some(wordtts_protocol::QUESTION_STEM_ROLE.into());
        entry.materials.push(material);
    }
    Ok(())
}

fn numbered_sections(paragraphs: &[Paragraph]) -> Vec<(&str, &[Paragraph])> {
    let mut sections = Vec::new();
    let mut start = 0usize;
    let mut heading = "";
    for (index, paragraph) in paragraphs.iter().enumerate() {
        let text = without_tech(&paragraph.text).trim();
        if !paragraph.table
            && (section(text).is_some()
                || [
                    "听选信息",
                    "回答问题",
                    "信息转述",
                    "短文复述",
                    "询问信息",
                    "提问",
                ]
                .contains(&text.trim_end_matches(['：', ':'])))
        {
            if index > start {
                sections.push((heading, &paragraphs[start..index]));
            }
            heading = text;
            start = index + 1;
        }
    }
    if start < paragraphs.len() {
        sections.push((heading, &paragraphs[start..]));
    }
    sections
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    fn paragraph(number: u32, text: &str) -> Paragraph {
        Paragraph {
            number,
            text: text.into(),
            heading: false,
            heading_format: false,
            centered: false,
            table: false,
            automatic_number: false,
            numbering_number: None,
            marked_red: Vec::new(),
            source_path: None,
        }
    }

    #[test]
    fn detects_english_points_between_cue_and_playback() {
        let paragraphs = vec![
            paragraph(1, "信息转述"),
            paragraph(2, "现在你有60秒的时间阅读以下要点提示。"),
            paragraph(3, "First point about the trip."),
            paragraph(4, "Second point about the weather."),
            paragraph(5, "下面请听录音两遍。"),
            paragraph(6, "The trip was long."),
        ];
        let range = retelling_prompt_range(&paragraphs).expect("应定位要点提示");
        assert_eq!(range.first, 3);
        assert_eq!(range.last, 4);
    }

    #[test]
    fn ignores_mixed_language_points() {
        let paragraphs = vec![
            paragraph(2, "现在你有60秒的时间阅读以下要点提示。"),
            paragraph(3, "First point"),
            paragraph(4, "第二点"),
            paragraph(5, "下面请听录音两遍。"),
        ];
        assert!(retelling_prompt_range(&paragraphs).is_none());
    }
}
