use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use wordtts_protocol::{
    Language, ManuscriptReview, PROMPT_IMITATION_READING, PaperSection as Major, ReviewEntry,
    ReviewFigure, ReviewFigureContent, ReviewGroup, ReviewIssue, ReviewIssueKind, ReviewKind,
    ReviewMaterial, ReviewOption, SourceSpan,
};

use super::docx::{Docx, Paragraph};
use super::{Segments, language};

mod answers;
mod headings;
mod information;
mod record_retelling;

use answers::{
    answer_lines, answer_matches_option, numbered_answers, reference_answers, scoring_annotation,
    scoring_fields,
};
use headings::{headings, is_major_boundary, section, split_markers};
pub(crate) use information::retelling_has_reading_stage;
use information::{info_acquisition, info_retelling_ask};
use record_retelling::record_retelling;

static UNIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^U(?:nit\s*)?\s*[0-9]+\s*[:：]?$").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:第\s*)?([0-9]{1,4})\s*[.．、)）：:]\s*([^\n]*)").unwrap());
static OPTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s+)([A-DＡ-Ｄ])\s*[.．、)）:：]\s*").unwrap());
static PLAYS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([一二两三四五1-5])\s*遍").unwrap());
static SECONDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9]{1,4})\s*秒").unwrap());
static PREPARATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]{1,4})\s*秒(?:钟)?[^。？！，,；]{0,18}准备").unwrap());
static ANSWER_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:在|答题时间为|答题时间[：:]|回答时间[：:]|录音时间[：:]|请用)\s*([0-9]{1,4})\s*秒",
    )
    .unwrap()
});
static EXPECTED_COUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"共\s*([0-9]{1,3})\s*(?:道\s*)?(?:小题|题)").unwrap());
static ANSWER_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s，,；;])([0-9]{1,3})\s*[.．、)）：:]\s*([A-D])\b").unwrap()
});
static SCORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9０-９]+(?:[.．][0-9０-９]+)?)\s*分").unwrap());
static ITEM_SCORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"每\s*(?:小题|道题|题)\s*[:：]?\s*([0-9０-９]+(?:[.．][0-9０-９]+)?)\s*分",
        r"|([0-9０-９]+(?:[.．][0-9０-９]+)?)\s*分\s*[×xX*＊]\s*[0-9０-９]+",
    ))
    .unwrap()
});
static BUNDLE_SCORE_SIGNAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:共\s*[：:]?\s*[0-9０-９零〇一二两三四五六七八九十百]+\s*(?:小\s*题|道\s*题|题|分)|满分\s*[：:]?\s*[0-9０-９零〇一二两三四五六七八九十百]+\s*分)",
    )
    .unwrap()
});
static GRADE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([789七八九])\s*(?:年级\s*)?上").unwrap());
static PLAIN_SCRIPT_TRIGGER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:听短文|短文听)(?:一|两|三|四|五|[0-9])?遍").unwrap());
static SPEAKER_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:([WwMm])\s*[:：]|[（(]\s*([WwMm])\s*[）)])").unwrap());

pub(super) fn is_paper_title(text: &str) -> bool {
    text.chars().count() <= 100
        && !text.starts_with(['（', '('])
        && ["听说测试", "听说考试", "听说练习卷", "模仿朗读试题"]
            .iter()
            .any(|title| text.contains(title))
}

pub(crate) fn paper_template_section(name: &str) -> Option<Major> {
    headings::template_section(name)
}

pub(super) fn parse(
    docx: &Docx,
    title: &str,
    segments: &mut Segments,
) -> Result<Option<ManuscriptReview>> {
    let paragraphs = split_markers(&docx.paragraphs);
    let headings = headings(&paragraphs);
    if headings.iter().all(|heading| heading.kind == Major::Other) {
        return Ok(None);
    }
    let mut suites = vec![ReviewGroup::named(title, None)];
    let mut issues = Vec::new();
    let mut previous = 0;
    let mut figures = docx.figures.clone();
    let grade = grade_prefix(title, &docx.paragraphs);
    let exam_audio_naming = legacy_exam_audio_naming(&docx.paragraphs);
    for (ordinal, heading) in headings.iter().enumerate() {
        let (start, kind, label) = (heading.start, heading.kind, heading.label);
        if kind == Major::Other {
            if heading.unrecognized_section {
                let paragraph = &paragraphs[start];
                issues.push(ReviewIssue {
                    kind: ReviewIssueKind::MissingPaperSection,
                    message: format!("无法识别大题「{}」，请核对原稿后重新导入", paragraph.text),
                    entry_id: None,
                    source: Some(paragraph.span()),
                });
            }
            continue;
        }
        if let Some(boundary) = paragraphs[previous..start]
            .iter()
            .rfind(|p| is_paper_title(&p.text) || UNIT.is_match(&p.text))
        {
            let suite = suites.last_mut().unwrap();
            let name = boundary.text.trim_end_matches(['：', ':']);
            if suite.groups.is_empty() {
                suite.title = name.to_owned();
                suite.source = Some(boundary.span());
            } else {
                suites.push(ReviewGroup::named(name, Some(boundary.span())));
            }
        }
        previous = start + 1;
        let next = headings
            .get(ordinal + 1)
            .map_or(paragraphs.len(), |heading| heading.start);
        let end = paragraphs[start + 1..next]
            .iter()
            .position(|p| is_paper_title(&p.text) || UNIT.is_match(&p.text))
            .map_or(next, |offset| start + 1 + offset);
        let content = &paragraphs[start + usize::from(!heading.keep_in_body)..end];
        let source = paragraph_span(&paragraphs[start..end]);
        let mut group = ReviewGroup::named(label, source);
        group.paper_section = Some(kind);
        match kind {
            Major::Selection => {
                group.entries = selection(content, label, &figures, segments, exam_audio_naming)?
            }
            Major::Response => response(
                content,
                &mut group,
                &figures,
                segments,
                &grade,
                exam_audio_naming,
            )?,
            Major::Imitation => {
                group.entries = imitation(content, &figures, segments, exam_audio_naming)?
            }
            Major::Retelling => group
                .entries
                .push(retelling(content, label, &figures, segments, None)?),
            Major::RecordRetelling => {
                record_retelling(content, &mut group, &figures, segments, exam_audio_naming)?
            }
            Major::InfoAcquisition => {
                info_acquisition(content, &mut group, &figures, segments, exam_audio_naming)?
            }
            Major::InfoRetellingAsk => {
                let mut extra = Vec::new();
                info_retelling_ask(content, &mut group, &figures, &mut extra, segments)?;
                figures.extend(extra);
            }
            Major::Other => {}
        }
        let entries = group.counts(ReviewKind::Paper).entries;
        if entries == 0 {
            issues.push(ReviewIssue {
                kind: ReviewIssueKind::MissingPaperSection,
                message: format!("大题「{label}」未识别出题目，请核对原稿后重新导入"),
                entry_id: None,
                source,
            });
            continue;
        }
        let expected = parse_group_number(&EXPECTED_COUNT, &paragraphs[start].text);
        if matches!(
            kind,
            Major::Selection | Major::Response | Major::Imitation | Major::Retelling
        ) {
            let heading = &paragraphs[start].text;
            let score = item_score_in_text(heading).or_else(|| match kind {
                Major::Imitation | Major::Retelling => score_in_text(heading),
                _ => None,
            });
            if let Some(score) = score {
                let mut scored = Vec::new();
                collect_entries(&mut group, &mut scored);
                for (entry, _) in scored {
                    if kind == Major::Imitation && entries == 1 {
                        // A one-question imitation section's heading score is
                        // the item score. Do not retain a score accidentally
                        // read from the next section's first instruction.
                        entry.score = Some(score);
                    } else {
                        entry.score.get_or_insert(score);
                    }
                }
            }
        }
        if let Some(expected) = expected
            && entries != usize::from(expected)
        {
            issues.push(ReviewIssue {
                kind: ReviewIssueKind::Notice,
                message: format!("{label}原文标 {expected} 题，识别出 {entries} 题"),
                entry_id: None,
                source,
            });
        }
        let suite = suites.last_mut().unwrap();
        if let Some(source) = source {
            suite.source.get_or_insert(source).last = source.last;
        }
        suite.groups.push(group);
    }
    let mut next_id = 0;
    for suite in &mut suites {
        if suite.groups.len() >= 3 {
            apply_imitation_references(suite, segments);
        }
        let mut entries = Vec::new();
        collect_entries(suite, &mut entries);
        infer_numbers(&mut entries);
        let mut seen = HashSet::new();
        let duplicates: HashSet<_> = entries
            .iter()
            .filter_map(|(entry, _)| entry.number)
            .filter(|number| !seen.insert(*number))
            .collect();
        for (entry, expectations) in &mut entries {
            next_id += 1;
            entry.id = next_id;
            let label = entry
                .number
                .map_or_else(|| "未编号条目".to_owned(), |n| format!("第 {n} 题"));
            let specialized_material = entry.number.is_none()
                && matches!(entry.prompt.as_str(), prompt if prompt.starts_with("外网") || prompt.starts_with("教材"));
            if entry.inferred_number {
                issue(&mut issues, entry, format!("{label}题号由相邻编号推断"));
            } else if expectations.requires_number
                && entry.number.is_none()
                && !specialized_material
            {
                issue(&mut issues, entry, String::from("这道题缺少题号"));
            } else if entry
                .number
                .is_some_and(|number| duplicates.contains(&number))
            {
                issue(&mut issues, entry, format!("{label}有重复编号"));
            }
            if expectations.requires_recording
                && entry
                    .materials
                    .iter()
                    .all(|material| material.is_prompt_audio())
            {
                issue(&mut issues, entry, format!("{label}缺少录音材料"));
            }
            if !entry.options.is_empty() && !entry.options.iter().any(|option| option.correct) {
                issue(&mut issues, entry, format!("{label}未识别到正确选项"));
            }
            if let Some(keyword) = &entry.scoring.keyword {
                let mut counts = keyword
                    .text
                    .split("||")
                    .map(|text| text.matches('*').count());
                if let Some(first) = counts.next()
                    && counts.any(|count| count != first)
                {
                    issues.push(ReviewIssue {
                        kind: ReviewIssueKind::Notice,
                        message: format!("{label}关键词的各个备选表达式建议使用相同数量的 *"),
                        entry_id: Some(entry.id),
                        source: Some(keyword.source),
                    });
                }
            }
            if entry.figure_ids.iter().any(|id| {
                docx.figures.iter().any(|figure| {
                    figure.id == *id && matches!(figure.content, ReviewFigureContent::Unavailable)
                })
            }) {
                issue(&mut issues, entry, format!("{label}有配图无法预览"));
            }
        }
        for (left, right) in seen
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .iter()
            .zip(
                entries
                    .iter()
                    .filter_map(|(entry, _)| entry.number)
                    .collect::<std::collections::BTreeSet<_>>()
                    .iter()
                    .skip(1),
            )
        {
            if right - left > 1 {
                let missing = if right - left == 2 {
                    (left + 1).to_string()
                } else {
                    format!("{}–{}", left + 1, right - 1)
                };
                let next = entries
                    .iter()
                    .find(|(entry, _)| entry.number == Some(*right))
                    .unwrap();
                issue(&mut issues, next.0, format!("题号 {missing} 未在卷中识别"));
            }
        }
    }
    suites.retain(|suite| !suite.groups.is_empty());
    if suites.is_empty() {
        return Ok(None);
    }
    let mut review = ManuscriptReview::new(ReviewKind::Paper, suites);
    review.issues = issues;
    review.figures = figures;
    Ok(Some(review))
}

fn issue(issues: &mut Vec<ReviewIssue>, entry: &ReviewEntry, message: String) {
    issues.push(ReviewIssue {
        kind: ReviewIssueKind::Notice,
        message,
        entry_id: Some(entry.id),
        source: entry.source,
    });
}

#[derive(Clone, Copy)]
struct EntryExpectations {
    requires_number: bool,
    requires_recording: bool,
}

fn collect_entries<'a>(
    group: &'a mut ReviewGroup,
    entries: &mut Vec<(&'a mut ReviewEntry, EntryExpectations)>,
) {
    let expectations = EntryExpectations {
        // 单篇模仿朗读和单篇转述常按大题计分，正文不另编号。
        requires_number: group.entries.len() != 1
            || !(group.is_information_retelling() || group.is_imitation()),
        requires_recording: group.title != "询问信息",
    };
    entries.extend(group.entries.iter_mut().map(|entry| (entry, expectations)));
    for group in &mut group.groups {
        collect_entries(group, entries);
    }
}

fn infer_numbers(entries: &mut [(&mut ReviewEntry, EntryExpectations)]) {
    let mut previous: Option<(usize, u16)> = None;
    for index in 0..entries.len() {
        let Some(number) = entries[index].0.number else {
            continue;
        };
        if let Some((start, before)) = previous
            && number.checked_sub(before) == u16::try_from(index - start).ok()
        {
            for (offset, (missing, _)) in entries[start + 1..index].iter_mut().enumerate() {
                if !missing.options.is_empty() || missing.answer_seconds.is_some() {
                    missing.number = Some(before + 1 + offset as u16);
                    missing.inferred_number = true;
                }
            }
        }
        previous = Some((index, number));
    }
}

#[derive(Default)]
struct ReadingCue<'a> {
    entries: Vec<ReviewEntry>,
    script: Script<'a>,
    recording: bool,
    reading_seconds: Option<u16>,
    score: Option<f32>,
}

fn legacy_exam_audio_naming(paragraphs: &[Paragraph]) -> bool {
    const MODERN: [&str; 4] = ["听后选择", "听后应答", "听后记录并转述信息", "模仿朗读"];
    const LEGACY: [&str; 3] = ["信息获取", "信息转述及询问", "短文复述及提问"];
    let text = paragraphs
        .iter()
        .map(|paragraph| paragraph.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if MODERN.iter().all(|marker| text.contains(marker)) {
        return true;
    }
    let type_count = MODERN
        .iter()
        .chain(LEGACY.iter())
        .filter(|marker| text.contains(**marker))
        .count();
    let score_signals = BUNDLE_SCORE_SIGNAL.find_iter(&text).count();
    type_count >= 3 && score_signals >= 2
}

fn selection(
    paragraphs: &[Paragraph],
    label: &str,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<Vec<ReviewEntry>> {
    let mut track = 0;
    let mut result = Vec::new();
    let plays = plays_in(paragraphs);
    let mut cue = ReadingCue::default();
    let answer_keys = answer_lines(paragraphs)
        .flat_map(|(span, text)| {
            ANSWER_KEY.captures_iter(text).filter_map(move |answer| {
                Some((
                    answer[1].parse::<u16>().ok()?,
                    (answer.get(2)?.as_str(), span),
                ))
            })
        })
        .collect::<BTreeMap<_, _>>();
    let mut in_answers = false;
    for paragraph in paragraphs {
        if paragraph.table {
            continue;
        }
        let text = &paragraph.text;
        if answer_label(text).is_some() {
            in_answers = true;
            cue.recording = false;
        } else if selection_cue(text) {
            in_answers = false;
            finish_selection(
                &mut cue,
                &mut result,
                label,
                plays,
                &mut track,
                figures,
                segments,
                exam_audio_naming,
            )?;
            cue.reading_seconds = parse_group_number(&SECONDS, text);
            cue.score = item_score_in_text(text);
        } else if in_answers {
            continue;
        } else if let Some(inline) = script_label(text) {
            if cue.recording && !cue.script.lines.is_empty() {
                finish_selection(
                    &mut cue,
                    &mut result,
                    label,
                    plays,
                    &mut track,
                    figures,
                    segments,
                    exam_audio_naming,
                )?;
            }
            cue.recording = true;
            cue.script.push(paragraph, inline);
        } else if let Some((number, prompt)) = number_and_text(text)
            && !prompt.is_empty()
            && !is_tech(prompt)
        {
            if cue.recording && !cue.script.lines.is_empty() {
                finish_selection(
                    &mut cue,
                    &mut result,
                    label,
                    plays,
                    &mut track,
                    figures,
                    segments,
                    exam_audio_naming,
                )?;
            }
            cue.entries.push(ReviewEntry {
                number: Some(number),
                prompt: english_body(prompt).to_owned(),
                source: Some(paragraph.span()),
                ..Default::default()
            });
        } else if !cue.recording {
            let options = letter_options(paragraph);
            if let Some(entry) = cue.entries.last_mut()
                && !options.is_empty()
            {
                if options.iter().any(|option| option.correct) {
                    entry.answer_source = Some(paragraph.span());
                }
                entry.options.extend(options);
                entry.source.as_mut().unwrap().last = paragraph.number;
            } else if paragraph.numbering_number.is_some()
                && english_body(text).starts_with(|character: char| character.is_ascii_alphabetic())
            {
                cue.entries.push(ReviewEntry {
                    number: paragraph.numbering_number,
                    prompt: english_body(text).to_owned(),
                    source: Some(paragraph.span()),
                    ..Default::default()
                });
            }
        } else if !is_tech(text) && !paragraph.table {
            cue.script.push(paragraph, text);
        }
    }
    finish_selection(
        &mut cue,
        &mut result,
        label,
        plays,
        &mut track,
        figures,
        segments,
        exam_audio_naming,
    )?;
    for entry in &mut result {
        if let Some(&(answer, source)) = entry.number.and_then(|number| answer_keys.get(&number)) {
            for option in &mut entry.options {
                option.correct = option.label == answer;
            }
            entry.answer_source = Some(source);
        }
        apply_marked_answer(entry);
    }
    Ok(result)
}

fn finish_selection(
    cue: &mut ReadingCue<'_>,
    result: &mut Vec<ReviewEntry>,
    label: &str,
    plays: Option<u16>,
    track: &mut usize,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<()> {
    let mut finished = std::mem::take(cue);
    if finished.entries.is_empty() {
        return Ok(());
    }
    *track += 1;
    let requested = exam_audio_naming.then(|| format!("{label}-{track}"));
    let material =
        finished
            .script
            .finish_legacy(segments, "听后选择录音稿", requested.as_deref(), plays)?;
    let seconds = finished
        .reading_seconds
        .map(|value| value / finished.entries.len() as u16);
    for mut entry in finished.entries.drain(..) {
        entry.preparation_seconds = seconds.filter(|value| *value > 0);
        entry.score = finished.score;
        entry.figure_ids = figures_in(figures, entry.source, false);
        entry.materials.extend(material.clone());
        result.push(entry);
    }
    Ok(())
}

fn response(
    paragraphs: &[Paragraph],
    group: &mut ReviewGroup,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    grade: &str,
    exam_audio_naming: bool,
) -> Result<()> {
    let mut sections = Vec::new();
    let mut start = 0;
    let mut heading = "";
    for (index, paragraph) in paragraphs.iter().enumerate() {
        if paragraph.table {
            continue;
        }
        let text = without_tech(&paragraph.text).trim_end_matches(['：', ':']);
        if let Some((number, _)) = section(text)
            && matches!(number, "一" | "1" | "１" | "二" | "2" | "２")
        {
            if index > start {
                sections.push((heading, &paragraphs[start..index]));
            }
            heading = if matches!(number, "二" | "2" | "２") {
                "第二节"
            } else {
                "第一节"
            };
            start = index + 1;
        }
    }
    sections.push((heading, &paragraphs[start..]));
    let mut track = 0;
    for (name, block) in sections {
        let cues: Vec<_> = block
            .iter()
            .enumerate()
            .filter_map(|(index, p)| response_cue(&p.text).then_some(index))
            .collect();
        let default_plays = plays_in(block);
        let default_seconds = block
            .iter()
            .find_map(|p| parse_group_number(&SECONDS, &p.text));
        let mut entries = Vec::new();
        for (index, &start) in cues.iter().enumerate() {
            let end = cues.get(index + 1).copied().unwrap_or(block.len());
            let question = &block[start..end];
            let mut entry = ReviewEntry {
                source: paragraph_span(question),
                number: number_and_text(&question[0].text).map(|(number, _)| number),
                answer_seconds: default_seconds,
                ..Default::default()
            };
            let mut script = Script::default();
            let single_sentences = !question[0].text.contains("对话");
            let mut spoken_numbers = Vec::new();
            let mut prompt_seen = false;
            for p in question.iter().skip(1) {
                if p.table {
                    continue;
                }
                let text = &p.text;
                if answer_label(text).is_some() {
                    break;
                }
                if scoring_annotation(text).is_some() {
                    continue;
                }
                let body = without_tech(text);
                if let Some(prompt) = body.strip_prefix("Q:").or_else(|| body.strip_prefix("Q："))
                {
                    entry.prompt = prompt.trim().to_owned();
                    prompt_seen = true;
                } else if response_options_row(text) {
                    entry.number = number_and_text(text)
                        .map(|(number, _)| number)
                        .or(entry.number);
                    let options = star_options(p, entry.options.len());
                    if options.iter().any(|option| option.correct) {
                        entry.answer_source = Some(p.span());
                    }
                    entry.options.extend(options);
                    prompt_seen = true;
                } else if let Some(inline) = script_label(text) {
                    push_response_audio(
                        &mut script,
                        &mut spoken_numbers,
                        p,
                        inline,
                        single_sentences,
                    );
                } else if !prompt_seen && !is_tech(text) {
                    push_response_audio(
                        &mut script,
                        &mut spoken_numbers,
                        p,
                        text,
                        single_sentences,
                    );
                }
                if text.contains("倒计时") {
                    entry.answer_seconds =
                        parse_group_number(&SECONDS, text).or(entry.answer_seconds);
                }
            }
            if single_sentences && let Some(last) = script.lines.pop() {
                let first_number = number_and_text(&question[0].text).map(|(number, _)| number);
                for (position, (source, text)) in script.lines.drain(..).enumerate() {
                    let number =
                        spoken_numbers[position].or(first_number.filter(|_| position == 0));
                    let line = Script {
                        lines: vec![(source, text)],
                    };
                    track += 1;
                    let mut separate = ReviewEntry {
                        number,
                        prompt: text.to_owned(),
                        source: Some(SourceSpan::paragraph(source)),
                        answer_seconds: entry.answer_seconds,
                        ..Default::default()
                    };
                    let requested = if exam_audio_naming {
                        format!("听后应答-{track}")
                    } else {
                        format!("{grade}-应答-{track}")
                    };
                    separate.materials.extend(line.finish_legacy(
                        segments,
                        "听后应答录音稿",
                        Some(&requested),
                        default_plays,
                    )?);
                    entries.push(separate);
                }
                if entry.number == first_number && spoken_numbers.len() > 1 {
                    entry.number = spoken_numbers.last().copied().flatten();
                } else if entry.number.is_none() {
                    entry.number = spoken_numbers.last().copied().flatten();
                }
                script.lines.push(last);
            }
            if entry.prompt.is_empty() {
                entry.prompt = script
                    .lines
                    .iter()
                    .map(|(_, text)| *text)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            let answers = reference_answers(question);
            entry.answers = answers.values;
            entry.answer_source = answers.source.or(entry.answer_source);
            if let [answer] = entry.answers.as_slice()
                && entry
                    .options
                    .iter()
                    .any(|option| answer_matches_option(&option.text, answer))
            {
                for option in &mut entry.options {
                    option.correct = answer_matches_option(&option.text, answer);
                }
            }
            apply_marked_answer(&mut entry);
            entry.score = item_score_in(question);
            entry.scoring = scoring_fields(question);
            entry.figure_ids = figures_in(figures, entry.source, false);
            if !entry.prompt.is_empty() || !entry.options.is_empty() || !script.lines.is_empty() {
                track += 1;
                let requested = if exam_audio_naming {
                    format!("听后应答-{track}")
                } else {
                    format!("{grade}-应答-{track}")
                };
                entry.materials.extend(script.finish_legacy(
                    segments,
                    "听后应答录音稿",
                    Some(&requested),
                    default_plays,
                )?);
                entries.push(entry);
            }
        }
        infer_response_numbers(&mut entries);
        if name.is_empty() {
            group.entries.extend(entries);
        } else {
            let mut section = ReviewGroup::named(name, paragraph_span(block));
            section.entries = entries;
            group.groups.push(section);
        }
    }
    Ok(())
}

fn response_options_row(text: &str) -> bool {
    number_and_text(text)
        .map_or(text, |(_, text)| text)
        .starts_with(['★', '☆', '*'])
}

fn push_response_audio<'a>(
    script: &mut Script<'a>,
    numbers: &mut Vec<Option<u16>>,
    paragraph: &Paragraph,
    text: &'a str,
    single_sentences: bool,
) {
    if !single_sentences {
        script.push(paragraph, text);
        return;
    }
    for line in text.lines() {
        let line = line.trim().trim_start_matches(['★', '☆', '*']).trim();
        let numbered = number_and_text(line);
        let before = script.lines.len();
        script.push(paragraph, numbered.map_or(line, |(_, body)| body));
        if script.lines.len() > before {
            numbers.push(numbered.map(|(number, _)| number));
        }
    }
}

fn infer_response_numbers(entries: &mut [ReviewEntry]) {
    let mut anchors = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| Some(i32::from(entry.number?) - index as i32));
    let (Some(base), Some(next)) = (anchors.next(), anchors.next()) else {
        return;
    };
    if base < 1 || base != next || anchors.any(|other| other != base) {
        return;
    }
    for (index, entry) in entries.iter_mut().enumerate() {
        if entry.number.is_none()
            && let Ok(number) = u16::try_from(base + index as i32)
        {
            entry.number = Some(number);
            entry.inferred_number = true;
        }
    }
}

fn imitation(
    paragraphs: &[Paragraph],
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<Vec<ReviewEntry>> {
    let markers: Vec<_> = paragraphs
        .iter()
        .enumerate()
        .filter_map(|(index, p)| {
            let text = p.text.trim_end_matches(['：', ':']).trim();
            (matches!(text, "外网" | "教材") && p.text.trim().ends_with(['：', ':']))
                .then_some((index, text))
        })
        .collect();
    if markers.is_empty() {
        let numbered = imitation_questions(paragraphs);
        if numbered.len() > 1 {
            return numbered_imitation(paragraphs, &numbered, figures, segments, exam_audio_naming);
        }
        let instructions = paragraphs
            .iter()
            .find(|p| number_and_text(&p.text).is_some());
        let mut script = Script::default();
        for paragraph in paragraphs {
            if answer_label(&paragraph.text).is_some() || paragraph.text.starts_with("朗读评分")
            {
                break;
            }
            if let Some(inline) = script_label(&paragraph.text) {
                script.push(paragraph, inline);
            } else if paragraph.table || !is_tech(&paragraph.text) {
                script.push(paragraph, &paragraph.text);
            } else if is_tech(&paragraph.text) && !script.lines.is_empty() {
                break;
            }
        }
        if script.lines.is_empty() {
            return Ok(Vec::new());
        }
        let source = paragraph_span(paragraphs);
        let number = instructions.and_then(|p| number_and_text(&p.text).map(|parts| parts.0));
        let answers = reference_answers(paragraphs);
        let mut entry = ReviewEntry {
            number,
            prompt: String::from(PROMPT_IMITATION_READING),
            source,
            answers: answers.values,
            answer_source: answers.source,
            preparation_seconds: seconds_in(paragraphs, &PREPARATION),
            answer_seconds: seconds_in(paragraphs, &ANSWER_TIME),
            score: score_in(paragraphs),
            figure_ids: figures_in(figures, source, false),
            ..Default::default()
        };
        let category = imitation_audio_category(paragraphs);
        let requested = exam_audio_naming.then(|| format!("模仿朗读-1"));
        entry.materials.extend(script.finish_legacy(
            segments,
            category,
            requested.as_deref(),
            plays_in(paragraphs),
        )?);
        return Ok(vec![entry]);
    }
    let mut occurrences = BTreeMap::<&str, usize>::new();
    let mut entries = Vec::new();
    for (index, &(start, kind)) in markers.iter().enumerate() {
        let end = markers
            .get(index + 1)
            .map_or(paragraphs.len(), |(next, _)| *next);
        let mut script = Script::default();
        for paragraph in &paragraphs[start + 1..end] {
            script.push(paragraph, &paragraph.text);
        }
        let count = occurrences.entry(kind).or_default();
        *count += 1;
        let name = format!("{kind} · 第{count}稿");
        let mut entry = ReviewEntry {
            prompt: name.clone(),
            source: paragraph_span(&paragraphs[start..end]),
            preparation_seconds: seconds_in(&paragraphs[..markers[0].0], &PREPARATION),
            answer_seconds: seconds_in(&paragraphs[..markers[0].0], &ANSWER_TIME),
            score: score_in(&paragraphs[..markers[0].0]),
            ..Default::default()
        };
        let requested = exam_audio_naming.then(|| format!("模仿朗读-{}", entries.len() + 1));
        entry.materials.extend(script.finish_legacy(
            segments,
            "模仿朗读-录音稿",
            requested.as_deref(),
            plays_in(&paragraphs[..markers[0].0]),
        )?);
        entries.push(entry);
    }
    Ok(entries)
}

fn imitation_audio_category(paragraphs: &[Paragraph]) -> &'static str {
    if paragraphs.iter().any(|paragraph| paragraph.table) {
        "模仿朗读-框内英文"
    } else {
        "模仿朗读-试卷正文"
    }
}

fn imitation_questions(paragraphs: &[Paragraph]) -> Vec<(usize, u16)> {
    paragraphs
        .iter()
        .enumerate()
        .filter_map(|(index, paragraph)| {
            if paragraph.table {
                return None;
            }
            let (number, rest) = number_and_text(&paragraph.text)?;
            (rest.starts_with(['（', '(']) || rest.contains("模仿朗读") || rest.contains("请听"))
                .then_some((index, number))
        })
        .collect()
}

fn numbered_imitation(
    paragraphs: &[Paragraph],
    numbered: &[(usize, u16)],
    figures: &[ReviewFigure],
    segments: &mut Segments,
    exam_audio_naming: bool,
) -> Result<Vec<ReviewEntry>> {
    let mut entries = Vec::new();
    let category = imitation_audio_category(paragraphs);
    for (ordinal, &(start, number)) in numbered.iter().enumerate() {
        let end = numbered
            .get(ordinal + 1)
            .map_or(paragraphs.len(), |(next, _)| *next);
        let block = &paragraphs[start..end];
        let mut script = Script::default();
        for paragraph in block.iter().skip(1) {
            let text = &paragraph.text;
            if answer_label(text).is_some() || text.starts_with("朗读评分") {
                break;
            }
            if let Some(inline) = script_label(text) {
                script.push(paragraph, inline);
            } else if is_tech(text) {
                if !script.lines.is_empty() {
                    break;
                }
            } else {
                script.push(paragraph, text);
            }
        }
        let source = paragraph_span(block);
        let answers = reference_answers(block);
        let requested = exam_audio_naming.then(|| format!("模仿朗读-{}", ordinal + 1));
        let Some(material) = script.finish_legacy(
            segments,
            category,
            requested.as_deref(),
            plays_in(block).or_else(|| plays_in(paragraphs)),
        )?
        else {
            continue;
        };
        entries.push(ReviewEntry {
            number: Some(number),
            prompt: String::from(PROMPT_IMITATION_READING),
            source,
            answers: answers.values,
            answer_source: answers.source,
            materials: vec![material],
            preparation_seconds: seconds_in(block, &PREPARATION)
                .or_else(|| seconds_in(paragraphs, &PREPARATION)),
            answer_seconds: seconds_in(block, &ANSWER_TIME)
                .or_else(|| seconds_in(paragraphs, &ANSWER_TIME)),
            score: score_in(block).or_else(|| score_in(paragraphs)),
            figure_ids: figures_in(figures, source, false),
            ..Default::default()
        });
    }
    Ok(entries)
}

fn apply_imitation_references(suite: &mut ReviewGroup, segments: &Segments) {
    // The platform grades imitation in a complete exam against the source passage.
    for group in &mut suite.groups {
        if !group.is_imitation() {
            continue;
        }
        for entry in &mut group.entries {
            if entry.answers.is_empty()
                && let Some(material) = entry.materials.first()
                && let Some(segment) = segments.items.get(material.segment_id as usize - 1)
            {
                entry.answers.push(segment.text.clone());
                entry.answer_source = material.source;
            }
        }
    }
}

fn retelling(
    paragraphs: &[Paragraph],
    label: &str,
    figures: &[ReviewFigure],
    segments: &mut Segments,
    shared: Option<ReviewMaterial>,
) -> Result<ReviewEntry> {
    let mut recording = false;
    let mut script = Script::default();
    let mut prompt = String::new();
    let mut number = None;
    for p in paragraphs {
        let text = &p.text;
        if answer_label(text).is_some() {
            break;
        }
        if let Some((n, _)) = number_and_text(text) {
            number.get_or_insert(n);
        }
        if p.table {
            continue;
        }
        if let Some(inline) = script_label(text) {
            recording = true;
            script.push(p, inline);
        } else if recording && information::is_retelling_post_script_cue(text) {
            recording = false;
        } else if recording {
            script.push(p, text);
        } else if !p.table
            && prompt.is_empty()
            && let Some(candidate) = retelling_prompt(text)
        {
            prompt = candidate;
        }
    }
    let mut materials = Vec::new();
    if let Some(shared) = shared {
        materials.push(shared);
    } else {
        materials.extend(script.finish(segments, format!("{label}-1"), plays_in(paragraphs))?);
    }
    let source = paragraph_span(paragraphs);
    let answers = reference_answers(&body_only(paragraphs));
    let entry = ReviewEntry {
        number,
        source,
        prompt,
        materials,
        figure_ids: figures_in(figures, source, true),
        answers: answers.values,
        answer_source: answers.source,
        scoring: scoring_fields(paragraphs),
        score: score_in(paragraphs),
        preparation_seconds: seconds_in(paragraphs, &PREPARATION),
        answer_seconds: seconds_in(paragraphs, &ANSWER_TIME),
        ..Default::default()
    };
    Ok(entry)
}

#[derive(Default)]
struct Script<'a> {
    lines: Vec<(u32, &'a str)>,
}

impl<'a> Script<'a> {
    fn push(&mut self, p: &Paragraph, text: &'a str) {
        let mut end = 0;
        for line in text.split_inclusive('\n') {
            if scoring_annotation(line).is_some() {
                break;
            }
            end += line.len();
        }
        let text = english_body(&text[..end]);
        if is_english(text) {
            self.lines.push((p.number, text));
        }
    }

    fn finish(
        &self,
        segments: &mut Segments,
        stem: String,
        plays: Option<u16>,
    ) -> Result<Option<ReviewMaterial>> {
        let Some((text, source)) = self.audio_content() else {
            return Ok(None);
        };
        segments.material(&text, source, stem, plays)
    }

    fn finish_legacy(
        &self,
        segments: &mut Segments,
        category: &str,
        requested: Option<&str>,
        plays: Option<u16>,
    ) -> Result<Option<ReviewMaterial>> {
        let Some((text, source)) = self.audio_content() else {
            return Ok(None);
        };
        segments.legacy_material(&text, source, category, requested, plays)
    }

    fn audio_content(&self) -> Option<(String, SourceSpan)> {
        let (Some((first, _)), Some((last, _))) = (self.lines.first(), self.lines.last()) else {
            return None;
        };
        let text = self
            .lines
            .iter()
            .map(|(_, text)| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n");
        Some((
            text,
            SourceSpan {
                first: *first,
                last: *last,
            },
        ))
    }
}

fn paragraph_span(paragraphs: &[Paragraph]) -> Option<SourceSpan> {
    Some(SourceSpan {
        first: paragraphs.first()?.number,
        last: paragraphs.last()?.number,
    })
}

fn figures_in(
    figures: &[ReviewFigure],
    span: Option<SourceSpan>,
    include_tables: bool,
) -> Vec<u32> {
    let Some(span) = span else { return Vec::new() };
    figures
        .iter()
        .filter(|figure| {
            span.contains(figure.source.first)
                && (include_tables || !matches!(figure.content, ReviewFigureContent::Table { .. }))
        })
        .map(|figure| figure.id)
        .collect()
}

fn is_english(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_alphabetic()) && language(text) == Language::English
}

fn english_body(text: &str) -> &str {
    let end = ["（计算机", "(计算机", "（电脑", "(电脑"]
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .unwrap_or(text.len());
    text[..end].trim()
}

fn without_tech(text: &str) -> &str {
    let text = text.trim();
    if text.starts_with(['（', '('])
        && is_tech(text)
        && let Some((_, remainder)) = text.split_once(['）', ')'])
    {
        return remainder.trim();
    }
    text
}

fn is_tech(text: &str) -> bool {
    text.contains("计算机") || text.contains("电脑") || text.contains("倒计时")
}

fn selection_cue(text: &str) -> bool {
    text.contains("听下面") && text.contains("回答")
}

fn response_cue(text: &str) -> bool {
    let text = number_and_text(text).map_or(text, |(_, rest)| rest);
    let cue = without_tech(text);
    cue.starts_with("听下面") && (cue.contains("句") || cue.contains("对话"))
}

fn number_and_text(text: &str) -> Option<(u16, &str)> {
    let matched = NUMBER.captures(text)?;
    Some((matched[1].parse().ok()?, matched.get(2)?.as_str().trim()))
}

fn label_text<'a>(text: &'a str, labels: &[&str]) -> Option<&'a str> {
    let text = text.trim_start_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, '【' | '[' | '（' | '(' | '〔')
    });
    labels.iter().find_map(|label| {
        let suffix = text.strip_prefix(label)?;
        (suffix.is_empty()
            || suffix.starts_with(|ch: char| {
                ch.is_whitespace() || matches!(ch, '：' | ':' | '】' | ']' | '）' | ')' | '〕')
            }))
        .then(|| {
            suffix
                .trim_start_matches([' ', '：', ':', '】', ']', '）', ')', '〕'])
                .trim()
        })
    })
}

fn answer_label(text: &str) -> Option<&str> {
    label_text(text, &["参考答案", "答案", "解析"])
}

fn script_label(text: &str) -> Option<&str> {
    label_text(text, &["录音原文", "听力原文", "录音稿"])
}

fn plays_in(paragraphs: &[Paragraph]) -> Option<u16> {
    paragraphs.iter().find_map(|p| {
        let matched = PLAYS.captures(&p.text)?;
        match &matched[1] {
            "一" => Some(1),
            "两" | "二" => Some(2),
            "三" => Some(3),
            "四" => Some(4),
            "五" => Some(5),
            value => value.parse().ok(),
        }
    })
}

fn seconds_in(paragraphs: &[Paragraph], pattern: &Regex) -> Option<u16> {
    paragraphs
        .iter()
        .find_map(|p| parse_group_number(pattern, &p.text))
}

fn score_in(paragraphs: &[Paragraph]) -> Option<f32> {
    paragraphs
        .iter()
        .find_map(|paragraph| score_in_text(&paragraph.text))
}

fn item_score_in(paragraphs: &[Paragraph]) -> Option<f32> {
    paragraphs
        .iter()
        .find_map(|paragraph| item_score_in_text(&paragraph.text))
}

fn grade_prefix(title: &str, paragraphs: &[Paragraph]) -> String {
    let mut haystack = title.to_owned();
    for paragraph in paragraphs.iter().take(8) {
        haystack.push(' ');
        haystack.push_str(&paragraph.text);
    }
    let matched = GRADE.captures_iter(&haystack).find(|matched| {
        let before = &haystack[..matched.get(0).map_or(0, |whole| whole.start())];
        !before.ends_with(|character: char| character.is_ascii_digit())
    });
    let Some(matched) = matched else {
        return "应答".to_owned();
    };
    match &matched[1] {
        "7" | "七" => "7上",
        "8" | "八" => "8上",
        "9" | "九" => "9上",
        _ => "应答",
    }
    .to_owned()
}

fn is_chinese(text: &str) -> bool {
    text.chars()
        .any(|character| ('\u{3400}'..='\u{9fff}').contains(&character))
}

fn control_line(text: &str) -> bool {
    [
        "计算机",
        "屏幕",
        "答题区域",
        "参考答案",
        "答题时间",
        "倒计时",
        "开始答题",
        "停止转述",
        "听短文",
        "转述准备",
        "完成转述",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

fn payload_before_control(text: &str) -> Option<&str> {
    let index = [
        "计算机",
        "屏幕显示",
        "答题区域",
        "参考答案",
        "开始答题",
        "停止转述",
    ]
    .iter()
    .filter_map(|marker| text.find(marker))
    .min()?;
    // 旧版把控制提示前的括号算进匹配范围，括号前的内容才是正文。
    let before = text[..index].trim_end();
    let stripped = before.trim_end_matches(['（', '(', '【', '[']);
    Some(stripped.trim())
}

fn body_only(paragraphs: &[Paragraph]) -> Vec<Paragraph> {
    paragraphs
        .iter()
        .filter(|paragraph| !paragraph.table)
        .cloned()
        .collect()
}

fn record_answer_end(text: &str) -> bool {
    answer_label(text).is_some()
        || text
            .trim_start_matches(['【', '[', '（', '('])
            .starts_with("答题区域")
}

fn retelling_prompt(text: &str) -> Option<String> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let candidates = if is_chinese(raw) {
        raw.lines().collect::<Vec<_>>()
    } else {
        vec![raw]
    };
    for candidate in candidates {
        let candidate = candidate.trim();
        if candidate.is_empty() || candidate.contains("参考答案") || control_line(candidate) {
            continue;
        }
        if script_label(candidate).is_some() {
            continue;
        }
        let mut prompt = NUMBER
            .captures(candidate)
            .and_then(|captured| captured.get(2))
            .map_or(candidate, |body| body.as_str())
            .replace(['_', '＿'], "");
        prompt = prompt.trim().to_owned();
        // 清理题干与版式横线拼接出的重复句号，但保留单个句号。
        while prompt.ends_with("..") {
            prompt.pop();
        }
        if prompt
            .chars()
            .any(|character| character.is_ascii_alphabetic())
        {
            return Some(prompt);
        }
    }
    None
}

fn score_in_text(text: &str) -> Option<f32> {
    SCORE.captures_iter(text).find_map(|matched| {
        let end = matched.get(0)?.end();
        if text[end..].starts_with('钟') {
            return None;
        }
        score_value(matched.get(1)?.as_str())
    })
}

fn item_score_in_text(text: &str) -> Option<f32> {
    let matched = ITEM_SCORE.captures(text)?;
    score_value(matched.get(1).or_else(|| matched.get(2))?.as_str())
}

fn score_value(text: &str) -> Option<f32> {
    let digits = text
        .chars()
        .map(|digit| match digit {
            '０'..='９' => char::from(b'0' + (digit as u32 - '０' as u32) as u8),
            '．' => '.',
            other => other,
        })
        .collect::<String>();
    digits.parse().ok()
}

fn parse_group_number(pattern: &Regex, text: &str) -> Option<u16> {
    pattern.captures(text)?.get(1)?.as_str().parse().ok()
}

fn letter_options(paragraph: &Paragraph) -> Vec<ReviewOption> {
    let matches: Vec<_> = OPTION.captures_iter(&paragraph.text).collect();
    if matches
        .first()
        .is_none_or(|matched| matched.get(0).unwrap().start() != 0)
    {
        return Vec::new();
    }
    matches
        .iter()
        .enumerate()
        .filter_map(|(index, matched)| {
            let option = matched.get(0)?;
            let end = matches
                .get(index + 1)
                .map_or(paragraph.text.len(), |next| next.get(0).unwrap().start());
            let label = matched[1].chars().next()?;
            let label = char::from_u32(if label >= 'Ａ' {
                label as u32 - 0xff00 + 0x20
            } else {
                label as u32
            })?;
            let letter_start = matched.get(1)?.start();
            let raw = &paragraph.text[option.end()..end];
            let text = raw.trim();
            (!text.is_empty()).then(|| ReviewOption {
                label: label.to_string(),
                text: text.to_owned(),
                correct: paragraph.red_in(letter_start, option.end() + raw.trim_end().len()),
            })
        })
        .collect()
}

fn star_options(paragraph: &Paragraph, offset: usize) -> Vec<ReviewOption> {
    let markers: Vec<_> = paragraph
        .text
        .match_indices(['★', '☆', '*'])
        .map(|(index, marker)| (index, marker.len()))
        .collect();
    markers
        .iter()
        .enumerate()
        .filter_map(|(index, &(start, marker_len))| {
            let end = markers
                .get(index + 1)
                .map(|(offset, _)| *offset)
                .unwrap_or(paragraph.text.len());
            let raw = &paragraph.text[start + marker_len..end];
            let text = raw.trim();
            let start = start + marker_len + raw.len() - raw.trim_start().len();
            (!text.is_empty()).then(|| ReviewOption {
                label: char::from(b'A' + (offset + index).min(25) as u8).to_string(),
                text: text.split_whitespace().collect::<Vec<_>>().join(" "),
                correct: paragraph.red_in(start, start + text.len()),
            })
        })
        .collect()
}

fn apply_marked_answer(entry: &mut ReviewEntry) {
    if entry.options.is_empty() {
        return;
    }
    if let [label] = entry.answers.as_slice()
        && entry.options.iter().any(|option| option.label == *label)
    {
        for option in &mut entry.options {
            option.correct = option.label == *label;
        }
        entry.answers.clear();
    }
    let correct = entry
        .options
        .iter()
        .filter(|option| option.correct)
        .collect::<Vec<_>>();
    if let [option] = correct.as_slice() {
        if entry.answers.is_empty() {
            entry.answers.push(option.text.clone());
        }
    } else if entry.answers.is_empty() {
        entry.answer_source = None;
        for option in &mut entry.options {
            option.correct = false;
        }
    }
}

#[cfg(test)]
mod tests;
