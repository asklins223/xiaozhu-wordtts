use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::{ReviewScoring, ReviewScoringField, SourceSpan};

use super::{Paragraph, answer_label, is_tech, number_and_text, script_label};

static ORDERED_ANSWER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^answer\s*[0-9]+\s*[:：.]\s*").unwrap());
static INLINE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)([0-9]{1,3})\s*[.．、)）：:]\s*").unwrap());

#[derive(Default)]
pub(super) struct Answers {
    pub values: Vec<String>,
    pub source: Option<SourceSpan>,
}

impl Answers {
    pub fn record(&mut self, value: &str, source: SourceSpan) {
        if !value.is_empty() {
            self.values.push(value.to_owned());
            self.mark(source);
        }
    }

    fn extend_from(&mut self, other: &Self) {
        if let Some(source) = other.source {
            for value in &other.values {
                if !self.values.contains(value) {
                    self.record(value, source);
                }
            }
        }
    }

    fn mark(&mut self, source: SourceSpan) {
        let span = self.source.get_or_insert(source);
        span.first = span.first.min(source.first);
        span.last = span.last.max(source.last);
    }
}

pub(super) fn answer_matches_option(option: &str, answer: &str) -> bool {
    let normalize = |text: &str| text.trim().trim_end_matches(['.', '。']).to_owned();
    normalize(option) == normalize(answer)
}

pub(super) fn scoring_annotation(line: &str) -> Option<(&str, &str)> {
    let (label, text) = line.split_once([':', '：'])?;
    let label = label.trim();
    ["关键词", "错误回答", "错误答案", "关键字"]
        .iter()
        .any(|prefix| label.starts_with(prefix))
        .then_some((label, text.trim()))
}

fn normalize_expression(text: &str) -> String {
    text.split("||")
        .map(|alternative| {
            alternative
                .split('*')
                .map(str::trim)
                .filter(|term| !term.is_empty())
                .collect::<Vec<_>>()
                .join("*")
        })
        .filter(|alternative| !alternative.is_empty())
        .collect::<Vec<_>>()
        .join("||")
}

fn record_scoring(scoring: &mut ReviewScoring, label: &str, text: &str, source: SourceSpan) {
    // 每个字段使用文稿中的一整条表达式，编号行和权重标注只用于隔离正文。
    let field = match label {
        "关键词" | "关键字" => &mut scoring.keyword,
        "错误回答" | "错误答案" => &mut scoring.wrong_answer,
        _ => return,
    };
    let text = normalize_expression(text);
    if !text.is_empty() {
        field.get_or_insert_with(|| ReviewScoringField { text, source });
    }
}

pub(super) fn scoring_fields(paragraphs: &[Paragraph]) -> ReviewScoring {
    let mut scoring = ReviewScoring::default();
    for paragraph in paragraphs {
        for (label, text) in paragraph.text.lines().filter_map(scoring_annotation) {
            record_scoring(&mut scoring, label, text, paragraph.span());
        }
    }
    scoring
}

fn answer_blocks(paragraphs: &[Paragraph]) -> impl Iterator<Item = (SourceSpan, &str, bool)> {
    let mut in_answers = false;
    paragraphs.iter().filter_map(move |paragraph| {
        let text = &paragraph.text;
        if let Some(inline) = answer_label(text) {
            in_answers = true;
            return Some((paragraph.span(), inline, true));
        }
        if (text.starts_with(['(', '（']) && is_tech(text))
            || script_label(text).is_some()
            || text.starts_with("朗读评分")
        {
            in_answers = false;
        }
        in_answers.then_some((paragraph.span(), text.as_str(), false))
    })
}

pub(super) fn answer_lines(paragraphs: &[Paragraph]) -> impl Iterator<Item = (SourceSpan, &str)> {
    answer_blocks(paragraphs).flat_map(|(span, text, _)| {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && scoring_annotation(line).is_none())
            .map(move |line| (span, line))
    })
}

pub(super) fn reference_answers(paragraphs: &[Paragraph]) -> Answers {
    let mut answers = Answers::default();
    let mut ordered = false;
    let mut new_answer = false;
    for (span, line) in answer_lines(paragraphs) {
        let marker = ORDERED_ANSWER.find(line);
        let numbered = number_and_text(line);
        let value = marker.map_or_else(
            || numbered.map_or(line, |(_, answer)| answer),
            |marker| &line[marker.end()..],
        );
        if marker.is_some() {
            ordered = true;
            new_answer = true;
        }
        if value.is_empty() {
            continue;
        }
        if ordered && !new_answer && numbered.is_none() {
            if let Some(answer) = answers.values.last_mut() {
                answer.push(' ');
                answer.push_str(value);
                answers.mark(span);
            } else {
                answers.record(value, span);
            }
        } else if ordered {
            answers.record(value, span);
            new_answer = false;
        } else {
            for answer in value.split('/').map(str::trim) {
                answers.record(answer, span);
            }
        }
    }
    answers
}

#[derive(Default)]
pub(super) struct NumberedAnswers {
    pub references: Answers,
    pub scoring: ReviewScoring,
}

impl NumberedAnswers {
    pub fn merge_into(&self, answers: &mut Answers, scoring: &mut ReviewScoring) {
        if !self.references.values.is_empty() {
            answers.values.clear();
            answers.source = None;
            answers.extend_from(&self.references);
        }
        if scoring.keyword.is_none() {
            scoring.keyword.clone_from(&self.scoring.keyword);
        }
        if scoring.wrong_answer.is_none() {
            scoring.wrong_answer.clone_from(&self.scoring.wrong_answer);
        }
    }
}

pub(super) fn numbered_answers(paragraphs: &[Paragraph]) -> BTreeMap<u16, NumberedAnswers> {
    let mut answers = BTreeMap::<u16, NumberedAnswers>::new();
    let mut current: Option<u16> = None;
    for (span, text, starts_block) in answer_blocks(paragraphs) {
        if starts_block {
            current = None;
        }
        for line in text.lines() {
            if let Some((label, text)) = scoring_annotation(line) {
                if let Some(rows) = current.and_then(|number| answers.get_mut(&number)) {
                    record_scoring(&mut rows.scoring, label, text, span);
                }
                continue;
            }
            let keys: Vec<_> = INLINE_NUMBER
                .captures_iter(line)
                .filter(|key| {
                    let marker = key.get(0).unwrap();
                    let remainder = &line[marker.end()..];
                    marker.as_str().ends_with(char::is_whitespace)
                        || !remainder.as_bytes().first().is_some_and(u8::is_ascii_digit)
                })
                .collect();
            if keys
                .first()
                .is_none_or(|key| !line[..key.get(0).unwrap().start()].trim().is_empty())
            {
                continue;
            }
            for (index, key) in keys.iter().enumerate() {
                let Ok(number) = key[1].parse::<u16>() else {
                    continue;
                };
                let next = keys
                    .get(index + 1)
                    .map_or(line.len(), |key| key.get(0).unwrap().start());
                let value = &line[key.get(0).unwrap().end()..next];
                for answer in value.split('/').map(str::trim) {
                    answers
                        .entry(number)
                        .or_default()
                        .references
                        .record(answer, span);
                }
                current = Some(number);
            }
        }
    }
    answers
}
