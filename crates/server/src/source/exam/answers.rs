use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::{ReviewEntry, SourceSpan};

use super::{Paragraph, answer_label, is_tech, number_and_text, script_label};

static ORDERED_ANSWER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^answer\s*[0-9]+\s*[:：.]\s*").unwrap());
static INLINE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)([0-9]{1,3})\s*[.．、)）：:]\s*").unwrap());
static SCORING_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(关键词|关键字|错误回答|错误答案)\s*\d{0,3}\s*[:：]\s*(\S.*?)\s*$").unwrap()
});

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

#[derive(Default)]
pub(super) struct ScoringRows {
    keywords: Answers,
    wrong_answers: Answers,
}

impl ScoringRows {
    fn record(&mut self, heading: &str, value: &str, span: SourceSpan) {
        let rows = match heading {
            "关键词" | "关键字" => &mut self.keywords,
            _ => &mut self.wrong_answers,
        };
        rows.record(value, span);
    }

    pub fn extend_from(&mut self, other: &Self) {
        self.keywords.extend_from(&other.keywords);
        self.wrong_answers.extend_from(&other.wrong_answers);
    }

    pub fn apply(self, entry: &mut ReviewEntry, weight: f32) {
        if !self.keywords.values.is_empty() || !self.wrong_answers.values.is_empty() {
            entry.keyword_weight = Some(weight);
            entry.keywords = self.keywords.values;
            entry.keyword_source = self.keywords.source;
            entry.wrong_answers = self.wrong_answers.values;
            entry.wrong_answer_source = self.wrong_answers.source;
        }
    }
}

pub(super) fn scoring_rows(paragraphs: &[Paragraph]) -> ScoringRows {
    let mut rows = ScoringRows::default();
    for paragraph in paragraphs {
        for line in paragraph.text.lines() {
            if let Some(fields) = SCORING_ROW.captures(line) {
                rows.record(&fields[1], &fields[2], paragraph.span());
            }
        }
    }
    rows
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
            .filter(|line| !line.is_empty() && !SCORING_ROW.is_match(line))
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
    pub scoring: ScoringRows,
}

impl NumberedAnswers {
    pub fn merge_into(&self, answers: &mut Answers, scoring: &mut ScoringRows) {
        answers.extend_from(&self.references);
        scoring.extend_from(&self.scoring);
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
            if let Some(fields) = SCORING_ROW.captures(line) {
                if let Some(rows) = current.and_then(|number| answers.get_mut(&number)) {
                    // The suffix of "错误回答1" is a row index within the current question.
                    rows.scoring.record(&fields[1], &fields[2], span);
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
