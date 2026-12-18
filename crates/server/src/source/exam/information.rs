use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use wordtts_protocol::{
    Manuscript, RetellingCue, ReviewEntry, ReviewFigure, ReviewFigureContent, ReviewGroup,
    ReviewOption, SourceSpan, VoiceRole, lexue_label_key,
};

static POINTS_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:现在[，,]?\s*)?你有\s*([0-9０-９]+)\s*秒(?:钟)?\s*(?:的时间)?\s*阅读(?:以下|下列)?\s*(?:要点提示|提示要点|思维导图)\s*[。.]?$",
    )
    .unwrap()
});
static PLAYBACK_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^下面[，,]?\s*(?:请)?听录音\s*[一二两三四五六七八九十0-9０-９]+\s*遍\s*[。.]?$")
        .unwrap()
});
static ASK_DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]{1,4})\s*秒(?:钟)?\s*(?:的)?提问时间").unwrap());

const POINTS_SENTENCE_ENDINGS: [char; 9] = ['。', '.', '！', '!', '？', '?', '；', ';', '\n'];

use super::headings::section;
use super::{
    ANSWER_TIME, EXPECTED_COUNT, PREPARATION, Paragraph, Script, Segments, answer_label,
    apply_marked_answer, body_only, figures_in, is_chinese, is_english, item_score_in_text,
    letter_options, number_and_text, numbered_answers, paragraph_span, plays_in, reference_answers,
    retelling, score_in_text, scoring_annotation, scoring_fields, script_label, seconds_in,
    without_tech,
};

fn contains_points_prompt(text: &str) -> bool {
    text.split(POINTS_SENTENCE_ENDINGS)
        .any(|sentence| POINTS_PROMPT.is_match(sentence.trim()))
}

fn extract_points_prompt(text: &str) -> (String, Option<String>) {
    let mut offset = 0;
    for sentence in text.split_inclusive(POINTS_SENTENCE_ENDINGS) {
        if POINTS_PROMPT.is_match(sentence.trim()) {
            let start = offset + sentence.len() - sentence.trim_start().len();
            let end = offset + sentence.trim_end().len();
            let remaining = format!("{}{}", &text[..start], &text[end..]);
            return (
                remaining.trim().to_owned(),
                Some(sentence.trim().to_owned()),
            );
        }
        offset += sentence.len();
    }
    (text.trim().to_owned(), None)
}

pub(crate) fn retelling_has_reading_stage(manuscript: &Manuscript, entry: &ReviewEntry) -> bool {
    let Some(review) = &manuscript.review else {
        return false;
    };
    let (mut reading, mut playback) = (None, None);
    for material in entry
        .materials
        .iter()
        .filter(|material| material.is_prompt_audio())
    {
        let Some(segment) = manuscript
            .segments
            .iter()
            .find(|segment| segment.id == material.segment_id)
        else {
            return false;
        };
        let text = segment.text.trim();
        if let Some(cue) = POINTS_PROMPT.captures(text) {
            if reading.is_some()
                || material.source.is_none()
                || !text.contains("思维导图")
                || lexue_label_key(&cue[1]) != "15"
            {
                return false;
            }
            reading = material.source;
        } else if PLAYBACK_PROMPT.is_match(text) {
            if playback.is_some() || material.source.is_none() {
                return false;
            }
            playback = material.source;
        }
    }
    let (Some(reading), Some(playback)) = (reading, playback) else {
        return false;
    };
    reading.last < playback.first
        && review.figures.iter().any(|figure| {
            entry.figure_ids.contains(&figure.id)
                && reading.first <= figure.source.first
                && figure.source.last < playback.first
        })
}

pub(super) fn info_acquisition(
    paragraphs: &[Paragraph],
    group: &mut ReviewGroup,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<()> {
    let sections = numbered_sections(paragraphs);
    let mut last_number = None;
    let mut prompt_counts = HashMap::<String, usize>::new();
    let mut script_counts = HashMap::<String, usize>::new();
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
                    score: question_score,
                    figure_ids: figures_in(figures, source, false),
                    ..Default::default()
                };
                apply_marked_answer(&mut entry);
                let sequence = number.map_or(section.entries.len() + 1, usize::from);
                let prompt_category = format!("{title}题目");
                let prompt_index = prompt_counts.entry(prompt_category.clone()).or_default();
                *prompt_index += 1;
                let requested = if exam_audio_naming {
                    format!("{prompt_category}-{prompt_index}")
                } else {
                    format!("问题{sequence}")
                };
                if let Some(mut stem) = segments.legacy_material(
                    prompt,
                    question[0].span(),
                    &prompt_category,
                    Some(&requested),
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
            let script_category = format!("{title}录音稿");
            let script_index = script_counts.entry(script_category.clone()).or_default();
            *script_index += 1;
            let requested = exam_audio_naming.then(|| format!("{title}-{script_index}"));
            let material = script.finish_legacy(
                segments,
                &script_category,
                requested.as_deref(),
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
    let mut with_points = false;
    for (heading, block) in sections {
        if heading.contains("信息转述") || heading.contains("短文复述") {
            with_points = block
                .iter()
                .any(|paragraph| contains_points_prompt(&paragraph.text));
            let mut entry = retelling(block, "信息转述", figures, segments, None)?;
            if let Some(ranges) = retelling_prompt_ranges(block) {
                let mut next_id = figures
                    .iter()
                    .chain(extra_figures.iter())
                    .map(|figure| figure.id)
                    .max()
                    .unwrap_or(0)
                    + 1;
                for (source, points) in [(ranges.prompt, Vec::new()), (ranges.map, ranges.points)] {
                    extra_figures.push(ReviewFigure {
                        id: next_id,
                        source,
                        content: ReviewFigureContent::ParagraphRange { points },
                    });
                    entry.figure_ids.push(next_id);
                    next_id += 1;
                }
            } else if let Some(cue) = block
                .iter()
                .find(|paragraph| contains_points_prompt(&paragraph.text))
            {
                add_captioned_mind_map(figures, extra_figures, &mut entry, cue.span());
            }
            if !entry.materials.is_empty() {
                add_retelling_stems(block, with_points, &mut entry, segments)?;
            }
            if let Some(cue) = block
                .iter()
                .find(|paragraph| contains_points_prompt(&paragraph.text))
            {
                order_retelling_prompt_first(&mut entry, figures, extra_figures, cue.span().first);
            }
            if !with_points {
                entry.preparation_seconds = None;
                entry.answer_seconds = None;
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
                    preparation_seconds: with_points
                        .then(|| seconds_in(block, &PREPARATION))
                        .flatten(),
                    answer_seconds: with_points
                        .then(|| {
                            seconds_in(block, &ASK_DURATION)
                                .or_else(|| seconds_in(block, &ANSWER_TIME))
                        })
                        .flatten(),
                    figure_ids: figures_in(figures, source, false),
                    ..Default::default()
                };
                if ordinal == 0
                    && let Some(introduction) = introduction
                {
                    if with_points {
                        // 总提示作为首题指导语素材进入音频生成和题目指导字段。
                        add_retelling_cue(
                            &mut entry,
                            segments,
                            introduction,
                            &introduction.text,
                            RetellingCue::AskingDirections,
                            1,
                        )?;
                    } else {
                        entry.guidance_text = Some(introduction.text.clone());
                    }
                }
                let previous = ordinal
                    .checked_sub(1)
                    .map_or(0, |previous| starts[previous].0 + 1);
                if with_points
                    && let Some(p) = block[previous..index]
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
                        RetellingCue::PrepareQuestion,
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

/// 没有独立英文要点图时，复制思维导图并把阅读提示段落并入图片裁剪范围。
fn add_captioned_mind_map(
    figures: &[ReviewFigure],
    extra_figures: &mut Vec<ReviewFigure>,
    entry: &mut ReviewEntry,
    cue: wordtts_protocol::SourceSpan,
) {
    let Some(figure) = entry
        .figure_ids
        .iter()
        .filter_map(|id| figures.iter().find(|figure| figure.id == *id))
        .find(|figure| {
            matches!(
                &figure.content,
                ReviewFigureContent::Image { .. }
                    | ReviewFigureContent::Diagram { .. }
                    | ReviewFigureContent::Table { .. }
            )
        })
    else {
        return;
    };
    let source = wordtts_protocol::SourceSpan {
        first: cue.first.min(figure.source.first),
        last: cue.last.max(figure.source.last),
    };
    if source.first == figure.source.first && source.last == figure.source.last {
        return;
    }
    let id = figures
        .iter()
        .chain(extra_figures.iter())
        .map(|figure| figure.id)
        .max()
        .unwrap_or(0)
        + 1;
    let mut captioned = figure.clone();
    captioned.id = id;
    captioned.source = source;
    captioned.content = ReviewFigureContent::ParagraphRange { points: Vec::new() };
    extra_figures.push(captioned);
    entry.figure_ids.push(id);
}

fn order_retelling_prompt_first(
    entry: &mut ReviewEntry,
    figures: &[ReviewFigure],
    extra_figures: &[ReviewFigure],
    cue_paragraph: u32,
) {
    let find_figure = |id| {
        figures
            .iter()
            .chain(extra_figures)
            .find(|figure| figure.id == id)
    };
    let prompt_id = entry.figure_ids.iter().position(|id| {
        find_figure(*id).is_some_and(|figure| {
            matches!(&figure.content, ReviewFigureContent::ParagraphRange { .. })
                && figure.source.contains(cue_paragraph)
        })
    });
    if let Some(index) = prompt_id.filter(|index| *index > 0) {
        let prompt_id = entry.figure_ids.remove(index);
        entry.figure_ids.insert(0, prompt_id);
    }
}

struct RetellingPromptRanges {
    prompt: SourceSpan,
    map: SourceSpan,
    points: Vec<String>,
}

fn is_prepare_retelling_cue(text: &str) -> bool {
    let text = text.trim();
    text.starts_with("下面") && text.contains("准备") && text.contains("秒")
}

fn starter_prompt_text(text: &str) -> Option<&str> {
    let text = text.trim();
    let (prefix, tail) = text.rsplit_once(['：', ':'])?;
    if !is_english(tail) {
        return None;
    }
    let start = prefix
        .rfind(['。', '？', '！', '?', '!'])
        .map_or(0, |index| {
            index + prefix[index..].chars().next().unwrap().len_utf8()
        });
    Some(text[start..].trim())
}

pub(super) fn is_retelling_starter_line(text: &str) -> bool {
    starter_prompt_text(text).is_some_and(|prompt| {
        prompt.split_once(['：', ':']).is_some_and(|(prefix, _)| {
            is_chinese(prefix) && (prefix.contains("开始") || prefix.contains("开头"))
        })
    })
}

pub(super) fn is_retelling_post_script_cue(text: &str) -> bool {
    is_prepare_retelling_cue(text) || is_retelling_starter_line(text)
}

/// 江门样式用一段文字要点作导图：首图包含阅读提示和要点，后两图只含要点。
fn retelling_prompt_ranges(paragraphs: &[Paragraph]) -> Option<RetellingPromptRanges> {
    let reading = paragraphs
        .iter()
        .position(|paragraph| contains_points_prompt(&paragraph.text))?;
    let end = paragraphs
        .iter()
        .skip(reading + 1)
        .position(|paragraph| {
            let text = paragraph.text.trim();
            PLAYBACK_PROMPT.is_match(text)
                || is_retelling_post_script_cue(text)
                || script_label(text).is_some()
        })
        .map(|offset| reading + 1 + offset)?;
    let points = paragraphs
        .get(reading + 1..end)?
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
    Some(RetellingPromptRanges {
        // 首图包含阅读提示和要点；第二、三张只截取英文要点。
        prompt: SourceSpan {
            first: paragraphs.get(reading)?.number,
            last: points.last()?.number,
        },
        map: SourceSpan {
            first: points.first()?.number,
            last: points.last()?.number,
        },
        points: points
            .into_iter()
            .map(|paragraph| paragraph.text.trim().to_owned())
            .collect(),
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
    let answer_start = paragraphs
        .iter()
        .position(|p| answer_label(&p.text).is_some())
        .unwrap_or(paragraphs.len());
    let preamble: Vec<_> = paragraphs[..recording]
        .iter()
        .filter(|p| !p.table && !p.text.trim().is_empty())
        .collect();
    let postscript: Vec<_> = paragraphs
        .get(recording + 1..answer_start)
        .unwrap_or_default()
        .iter()
        .filter(|p| !p.table && !p.text.trim().is_empty())
        .collect();
    let Some((first, rest)) = preamble.split_first() else {
        return Ok(());
    };

    fn explicit_starter<'a>(list: &[&'a Paragraph]) -> Option<(&'a Paragraph, &'a str)> {
        list.iter().rev().find_map(|p| {
            is_retelling_starter_line(&p.text)
                .then(|| starter_prompt_text(&p.text).map(|text| (*p, text)))
                .flatten()
        })
    }
    let prompt = explicit_starter(&preamble)
        .or_else(|| explicit_starter(&postscript))
        .or_else(|| {
            preamble
                .iter()
                .rev()
                .find_map(|p| starter_prompt_text(&p.text).map(|text| (*p, text)))
        });
    let first_text = first.text.trim();
    let instruction = prompt
        .filter(|(p, _)| p.number == first.number)
        .and_then(|(_, text)| first_text.strip_suffix(text))
        .unwrap_or(first_text)
        .trim();
    let (instruction, reading_cue) = extract_points_prompt(instruction);
    if !instruction.is_empty() && !is_english(&instruction) {
        add_retelling_cue(
            entry,
            segments,
            first,
            &instruction,
            RetellingCue::Directions,
            1,
        )?;
    }
    if let Some(reading_cue) = reading_cue {
        add_retelling_cue(
            entry,
            segments,
            first,
            &reading_cue,
            RetellingCue::ReadPoints,
            1,
        )?;
    }
    let cues = rest
        .iter()
        .copied()
        .chain(postscript.iter().copied())
        // The legacy parser treats a paragraph containing both cues and the
        // English retelling starter as the starter itself. Standalone cues
        // before or after the starter/script remain separate materials.
        .filter(|p| prompt.is_none_or(|(after, _)| p.number != after.number))
        .flat_map(|p| {
            let text = p.text.trim();
            text.split_inclusive(['。', '！', '？'])
                .map(move |text| (p, text.trim()))
        })
        .filter(|(_, text)| !text.is_empty())
        .collect::<Vec<_>>();
    let is_playback = |text: &str| PLAYBACK_PROMPT.is_match(text) || text.starts_with("请听录音");
    let playback = cues.iter().position(|(_, text)| is_playback(text));
    for (index, (p, text)) in cues.into_iter().enumerate() {
        let before_playback = playback.is_some_and(|position| index < position);
        let cue = if is_playback(text) {
            if with_points {
                RetellingCue::PlaybackDirections
            } else {
                RetellingCue::ReadingDirections
            }
        } else if with_points && contains_points_prompt(text) {
            RetellingCue::ReadPoints
        } else if is_prepare_retelling_cue(text) {
            RetellingCue::PrepareRetelling
        } else if !with_points && before_playback && text.starts_with("现在") && text.contains("秒")
        {
            RetellingCue::ReadingDirections
        } else {
            continue;
        };
        add_retelling_cue(entry, segments, p, text, cue, 1)?;
    }
    if let Some((p, text)) = prompt {
        add_retelling_cue(entry, segments, p, text, RetellingCue::Starter, 1)?;
        entry.prompt = text.into();
    }
    Ok(())
}

fn add_retelling_cue(
    entry: &mut ReviewEntry,
    segments: &mut Segments,
    paragraph: &Paragraph,
    text: &str,
    cue: RetellingCue,
    number: u32,
) -> Result<()> {
    if let Some(mut material) = segments.material(
        text,
        paragraph.span(),
        format!("{}-{number}", cue.filename_prefix()),
        None,
    )? {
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
    fn separates_jiangmen_cue_image_from_the_text_only_map() {
        let paragraphs = vec![
            paragraph(1, "信息转述"),
            paragraph(2, "现在，你有15秒钟的时间阅读要点提示。"),
            paragraph(3, "She joined the club ..."),
            paragraph(4, "Every week, they ..."),
            paragraph(5, "They clean the books ..."),
            paragraph(6, "Last month, their club held ..."),
            paragraph(7, "Many students learned to ..."),
            paragraph(8, "The club has made ..."),
            paragraph(9, "下面请听录音两遍。"),
            paragraph(10, "The trip was long."),
        ];
        let ranges = retelling_prompt_ranges(&paragraphs).expect("应定位要点提示");
        assert_eq!(ranges.prompt, SourceSpan { first: 2, last: 8 });
        assert_eq!(ranges.map, SourceSpan { first: 3, last: 8 });
    }

    #[test]
    fn recognizes_final_mind_map_and_key_point_reading_cues() {
        assert!(POINTS_PROMPT.is_match("现在你有15秒钟的时间阅读思维导图。"));
        assert!(POINTS_PROMPT.is_match("现在，你有15秒钟的时间阅读要点提示。"));
        assert!(contains_points_prompt(
            "你将听到一段故事。现在你有15秒钟的时间阅读思维导图。"
        ));
    }

    #[test]
    fn extracts_embedded_reading_cue_from_retelling_guidance() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "信息转述"),
            paragraph(
                2,
                "你将听到Susan讲述她暴风雨天的经历。现在你有15秒钟的时间阅读思维导图。",
            ),
            paragraph(3, "Susan stayed at home with her family."),
            paragraph(4, "下面请听录音两遍。"),
            paragraph(5, "录音原文："),
            paragraph(6, "(W) Susan stayed at home with her family."),
        ];
        let mut group = ReviewGroup::named("信息转述及询问", None);
        let mut extra_figures = Vec::new();
        let mut segments = Segments::default();

        info_retelling_ask(
            &paragraphs,
            &mut group,
            &[],
            &mut extra_figures,
            &mut segments,
        )?;

        let entry = group
            .groups
            .iter()
            .find(|section| section.title == "信息转述")
            .and_then(|section| section.entries.first())
            .expect("应生成信息转述题");
        let text_for = |stem: &str| {
            entry
                .materials
                .iter()
                .filter_map(|material| {
                    segments
                        .items
                        .iter()
                        .find(|segment| segment.id == material.segment_id)
                })
                .find(|segment| segment.filename_stem.as_deref() == Some(stem))
                .map(|segment| segment.text.as_str())
        };

        assert_eq!(
            text_for("信息转述题目指导文字-1"),
            Some("你将听到Susan讲述她暴风雨天的经历。")
        );
        assert_eq!(
            text_for("信息转述阅图提示-1"),
            Some("现在你有15秒钟的时间阅读思维导图。")
        );
        assert!(entry.figure_ids.len() >= 2, "应保留提示图裁剪范围");
        Ok(())
    }

    #[test]
    fn reading_cue_variants_do_not_capture_other_timed_instructions() {
        for prompt in [
            "现在你有15秒钟的时间阅读思维导图。",
            "现在，你有１５秒的时间阅读思维导图。",
            "你有60秒钟阅读以下要点提示。",
            "你有30秒的时间阅读下列提示要点。",
            "现在你有15秒钟的时间阅读思维导图",
        ] {
            assert!(POINTS_PROMPT.is_match(prompt), "{prompt}");
        }
        for prompt in [
            "现在你有15秒钟的时间准备。",
            "现在有15秒钟的时间阅读思维导图。",
            "你有15秒钟的时间阅读录音材料。",
            "你有15秒钟的时间阅读思维导图，然后开始录音。",
        ] {
            assert!(!POINTS_PROMPT.is_match(prompt), "{prompt}");
        }
    }

    #[test]
    fn ignores_mixed_language_points() {
        let paragraphs = vec![
            paragraph(2, "现在你有60秒的时间阅读以下要点提示。"),
            paragraph(3, "First point"),
            paragraph(4, "第二点"),
            paragraph(5, "下面请听录音两遍。"),
        ];
        assert!(retelling_prompt_ranges(&paragraphs).is_none());
    }

    #[test]
    fn jiangmen_key_points_create_separate_prompt_and_map_figures() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "信息转述"),
            paragraph(2, "你将听到一段关于 Green Guardian Club 的故事。"),
            paragraph(3, "现在，你有15秒钟的时间阅读要点提示。"),
            paragraph(4, "She joined the club ..."),
            paragraph(5, "Every week, they ..."),
            paragraph(6, "They clean the books ..."),
            paragraph(7, "Last month, their club held ..."),
            paragraph(8, "Many students learned to ..."),
            paragraph(9, "The club has made ..."),
            paragraph(10, "下面请听录音两遍。"),
            paragraph(11, "录音原文："),
            paragraph(12, "(W) The Green Guardian Club has many members."),
        ];
        let mut group = ReviewGroup::named("信息转述及询问", None);
        let mut extra_figures = Vec::new();
        let mut segments = Segments::default();

        info_retelling_ask(
            &paragraphs,
            &mut group,
            &[],
            &mut extra_figures,
            &mut segments,
        )?;

        let entry = group
            .groups
            .first()
            .and_then(|section| section.entries.first())
            .expect("应生成信息转述题");
        assert_eq!(entry.figure_ids, [1, 2]);
        assert_eq!(extra_figures[0].source, SourceSpan { first: 3, last: 9 });
        assert_eq!(extra_figures[1].source, SourceSpan { first: 4, last: 9 });
        assert!(matches!(
            &extra_figures[0].content,
            ReviewFigureContent::ParagraphRange { points } if points.is_empty()
        ));
        let ReviewFigureContent::ParagraphRange { points } = &extra_figures[1].content else {
            panic!("应保留文字版阅读要点");
        };
        assert_eq!(
            points,
            &[
                "She joined the club ...",
                "Every week, they ...",
                "They clean the books ...",
                "Last month, their club held ...",
                "Many students learned to ...",
                "The club has made ...",
            ],
        );
        let cue = entry
            .materials
            .iter()
            .filter_map(|material| {
                segments
                    .items
                    .iter()
                    .find(|segment| segment.id == material.segment_id)
            })
            .find(|segment| segment.filename_stem.as_deref() == Some("信息转述阅图提示-1"))
            .expect("应生成江门要点提示音频材料");
        assert_eq!(cue.text, "现在，你有15秒钟的时间阅读要点提示。");
        Ok(())
    }

    #[test]
    fn inquiry_total_instruction_becomes_first_question_audio_material() -> Result<()> {
        let introduction = "你希望了解更多关于Susan那天的经历，请根据以下提示向她提两个问题。每个问题有15秒钟的准备时间和8秒钟的提问时间。";
        let paragraphs = vec![
            paragraph(1, "信息转述"),
            paragraph(
                2,
                "你将听到Susan讲述她暴风雨天的经历，录音播放两遍。请根据所听到的内容，在50秒钟内转述介绍，包含以下要点。现在你有15秒钟的时间阅读思维导图。",
            ),
            paragraph(3, "Mary joined the club."),
            paragraph(4, "询问信息"),
            paragraph(5, introduction),
            paragraph(6, "请你准备第一个问题。"),
            paragraph(7, "11. 你做了什么来保证安全？"),
            paragraph(8, "请你准备第二个问题。"),
            paragraph(9, "12. 暴风雨来的时候，你是什么心情？"),
        ];
        let mut group = ReviewGroup::named("信息转述及询问", None);
        let mut extra_figures = Vec::new();
        let mut segments = Segments::default();

        info_retelling_ask(
            &paragraphs,
            &mut group,
            &[],
            &mut extra_figures,
            &mut segments,
        )?;

        let inquiry = group
            .groups
            .iter()
            .find(|section| section.title == "询问信息")
            .expect("应生成询问信息小节");
        let first_question = inquiry.entries.first().expect("应生成首个询问信息题");
        let second_question = inquiry.entries.get(1).expect("应生成第二个询问信息题");
        let material = first_question
            .materials
            .iter()
            .find(|material| {
                segments.items.iter().any(|segment| {
                    segment.id == material.segment_id
                        && segment.filename_stem.as_deref() == Some("询问信息题目指导文字-1")
                        && segment.text == introduction
                })
            })
            .expect("总指导语应成为首题音频素材");
        assert!(material.is_prompt_audio());
        assert!(first_question.guidance_text.is_none());
        assert_eq!(first_question.preparation_seconds, Some(15));
        assert_eq!(first_question.answer_seconds, Some(8));
        assert_eq!(second_question.preparation_seconds, Some(15));
        assert_eq!(second_question.answer_seconds, Some(8));
        assert!(second_question.guidance_text.is_none());
        let second_prep = second_question.materials.iter().any(|material| {
            segments.items.iter().any(|segment| {
                segment.id == material.segment_id
                    && segment.filename_stem.as_deref() == Some("询问信息准备指导文字-12")
                    && segment.text == "请你准备第二个问题。"
            })
        });
        assert!(second_prep, "第二题准备提示应留在第二题音频素材中");
        Ok(())
    }

    #[test]
    fn jiangmen_retelling_supports_prepare_and_starter_before_playback_prompt() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "第一节 信息转述（共1题，满分6分）"),
            paragraph(
                2,
                "你将听到 Li Hua 对保护老虎的介绍，录音播放两遍。请根据所听到的内容和提示，在 60 秒钟内复述 Li Hua 对保护老虎的介绍，包含全部要点。",
            ),
            paragraph(3, "现在，你有 15 秒钟的时间阅读要点提示。"),
            paragraph(4, "Li Hua is ..."),
            paragraph(5, "Around 1900, there were ..."),
            paragraph(6, "Tigers are important ..."),
            paragraph(7, "下面你有 50 秒钟的时间准备。"),
            paragraph(8, "你的介绍可以这样开始：Li Hua is ..."),
            paragraph(9, "下面请听录音两遍。"),
            paragraph(10, "听力原文："),
            paragraph(11, "(M) Hello, I'm Li Hua."),
            paragraph(12, "参考答案"),
            paragraph(13, "1. Li Hua is a student from Jiangmen."),
        ];
        let mut group = ReviewGroup::named("信息转述及询问", None);
        let mut extra_figures = Vec::new();
        let mut segments = Segments::default();

        info_retelling_ask(
            &paragraphs,
            &mut group,
            &[],
            &mut extra_figures,
            &mut segments,
        )?;

        let entry = &group.groups[0].entries[0];
        assert_eq!(entry.figure_ids, [1, 2]);
        assert_eq!(extra_figures[0].source, SourceSpan { first: 3, last: 6 });
        assert_eq!(extra_figures[1].source, SourceSpan { first: 4, last: 6 });
        let text_for = |stem: &str| {
            segments
                .items
                .iter()
                .find(|segment| segment.filename_stem.as_deref() == Some(stem))
                .map(|segment| segment.text.as_str())
        };
        assert_eq!(
            text_for("信息转述阅图提示-1"),
            Some("现在，你有 15 秒钟的时间阅读要点提示。")
        );
        assert_eq!(
            text_for("信息转述准备指导文字-1"),
            Some("下面你有 50 秒钟的时间准备。")
        );
        assert_eq!(
            text_for("信息转述播放指导文字-1"),
            Some("下面请听录音两遍。")
        );
        assert_eq!(
            text_for("信息转述题干-1"),
            Some("你的介绍可以这样开始：Li Hua is ...")
        );
        assert_eq!(text_for("信息转述-1"), Some("(M) Hello, I'm Li Hua."));
        Ok(())
    }

    #[test]
    fn retelling_supports_prepare_and_starter_after_listening_script() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "第一节 信息转述（共1题，满分6分）"),
            paragraph(2, "现在，你有 15 秒钟的时间阅读要点提示。"),
            paragraph(3, "Leo gets up at 7:30 a.m. ..."),
            paragraph(4, "Leo thinks ..."),
            paragraph(5, "下面请听录音两遍。"),
            paragraph(6, "听力原文："),
            paragraph(7, "(M) Hello, my name is Leo."),
            paragraph(8, "下面你有 50 秒钟的时间准备。"),
            paragraph(
                9,
                "你的介绍可以这样开始：Leo is a student from Jiangmen who talks about pocket money.",
            ),
            paragraph(10, "参考答案"),
            paragraph(11, "1. Leo is a student from Jiangmen."),
        ];
        let mut group = ReviewGroup::named("信息转述及询问", None);
        let mut extra_figures = Vec::new();
        let mut segments = Segments::default();

        info_retelling_ask(
            &paragraphs,
            &mut group,
            &[],
            &mut extra_figures,
            &mut segments,
        )?;

        let entry = &group.groups[0].entries[0];
        assert_eq!(entry.figure_ids, [1, 2]);
        let text_for = |stem: &str| {
            segments
                .items
                .iter()
                .find(|segment| segment.filename_stem.as_deref() == Some(stem))
                .map(|segment| segment.text.as_str())
        };
        assert_eq!(text_for("信息转述-1"), Some("(M) Hello, my name is Leo."));
        assert_eq!(
            text_for("信息转述准备指导文字-1"),
            Some("下面你有 50 秒钟的时间准备。")
        );
        assert_eq!(
            text_for("信息转述题干-1"),
            Some(
                "你的介绍可以这样开始：Leo is a student from Jiangmen who talks about pocket money."
            )
        );
        assert_eq!(
            entry.prompt,
            "你的介绍可以这样开始：Leo is a student from Jiangmen who talks about pocket money."
        );
        Ok(())
    }
}
