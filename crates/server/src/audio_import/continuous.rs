mod structure;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::matching::{MatchOptions, TextMatch, TextProfile, compare_transcript};
use structure::{han_count, looks_english, ordinal, question_numbers};

const PROMPT_PAUSE: f64 = 0.22;
const MAX_CONTENT_PAUSE: f64 = 3.2;
const MAX_MIXED_NAME_GAP: f64 = 1.6;
const MAX_WINDOW_SECONDS: f64 = 180.0;
const MAX_WINDOW_ROWS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AudioSpan {
    pub start: f64,
    pub end: f64,
}

impl AudioSpan {
    pub fn overlaps(self, other: Self) -> bool {
        self.end.min(other.end) - self.start.max(other.start) > 0.01
    }

    fn duration(self) -> f64 {
        self.end - self.start
    }
}

#[derive(Debug)]
pub(super) struct TranscriptRow {
    pub span: AudioSpan,
    pub text: String,
    pub error: bool,
}

pub(super) struct Target {
    pub segment: u32,
    pub number: Option<u16>,
    profiles: Vec<TextProfile>,
    length: usize,
}

static SPOKEN_ROLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^[ \t]*(?:[WMF]|man|woman|boy|girl|male|female|speaker[ \t]*\d+)\s*[:：][ \t]*",
    )
    .unwrap()
});
static TRAILING_CHOICES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[（(]([^()（）]+)[)）]\s*$").unwrap());

impl Target {
    pub fn new(segment: u32, text: &str, number: Option<u16>) -> Self {
        let raw = SPOKEN_ROLE.replace_all(text, "");
        let mut profiles = vec![TextProfile::new(raw.trim())];
        if let Some(choices) = TRAILING_CHOICES.captures(&raw)
            && choices[1].contains('/')
            && let Some(suffix) = choices.get(0)
        {
            let question = raw[..suffix.start()].trim_end();
            if question.ends_with(['?', '？']) {
                profiles.push(TextProfile::new(question));
            }
        }
        let length = profiles.iter().map(profile_length).max().unwrap_or(0);
        Self {
            segment,
            number,
            profiles,
            length,
        }
    }

    pub fn compare(&self, observed: &TextProfile, options: MatchOptions) -> Option<TextMatch> {
        self.profiles
            .iter()
            .map(|profile| compare_transcript(profile, observed, options))
            .filter(|comparison| comparison.compatible)
            .max_by(|left, right| left.score.total_cmp(&right.score))
    }
}

#[derive(Debug)]
pub(super) struct Occurrence {
    pub segment: u32,
    pub span: AudioSpan,
    pub transcript: String,
    pub score: f64,
}

struct RowFacts {
    prompt: Option<u16>,
    announcement: bool,
    content: bool,
    length: usize,
}

struct Ranked {
    target: usize,
    comparison: TextMatch,
    length: usize,
    weighted: f64,
}

struct Proposal {
    occurrence: Occurrence,
    prompt: Option<usize>,
    strength: f64,
    coverage: f64,
}

pub(super) fn align(
    transcript: &[TranscriptRow],
    targets: &[Target],
    mut report: impl FnMut(usize, usize) -> bool,
) -> Vec<Occurrence> {
    let includes_chinese = targets.iter().any(|target| {
        target
            .profiles
            .iter()
            .any(|profile| han_count(&profile.original) > 0)
    });
    let has_questions = targets.iter().any(|target| target.number.is_some());
    let facts = classify(transcript, includes_chinese, has_questions);
    let runs = content_runs(transcript, &facts);
    let maximum_length = targets
        .iter()
        .map(|target| target.length)
        .max()
        .unwrap_or(0);
    let total = runs.iter().map(Range::len).sum();
    let mut completed = 0;
    let mut proposals = Vec::new();
    for run in runs {
        for start in run.clone() {
            if !report(completed, total) {
                return Vec::new();
            }
            completed += 1;
            let prompt = preceding_prompt(&facts, start);
            let number = prompt.and_then(|row| facts[row].prompt);
            let mut length = 0;
            let mut text = String::new();
            for end in start..run.end.min(start + MAX_WINDOW_ROWS) {
                let span = window_span(transcript, start, end);
                length += facts[end].length;
                if span.duration() > MAX_WINDOW_SECONDS
                    || length as f64 > maximum_length as f64 * 1.35
                {
                    break;
                }
                if end > start {
                    text.push(' ');
                }
                text.push_str(transcript[end].text.trim());
                let profile = TextProfile::new(text.as_str());
                let closing_boundary = facts.get(end + 1).is_some_and(|row| row.announcement);
                let ranked = rank(targets, &profile, number, closing_boundary);
                let Some(top) = ranked.first() else { continue };
                let score = top.comparison.score;
                let threshold = if top.length >= 36 { 0.76 } else { 0.80 };
                if !top.comparison.complete || score < threshold {
                    continue;
                }
                proposals.push(Proposal {
                    occurrence: Occurrence {
                        segment: targets[top.target].segment,
                        span,
                        transcript: text.clone(),
                        score,
                    },
                    prompt,
                    strength: top.weighted * (top.length as f64).sqrt(),
                    coverage: top.comparison.coverage,
                });
            }
        }
    }
    report(completed, total);
    let mut selected = choose_disjoint(proposals);
    recover_numbered(transcript, &facts, targets, &mut selected);
    selected.sort_by(|left, right| {
        left.occurrence
            .span
            .start
            .total_cmp(&right.occurrence.span.start)
    });
    selected
        .into_iter()
        .map(|candidate| candidate.occurrence)
        .collect()
}

fn classify(
    transcript: &[TranscriptRow],
    includes_chinese: bool,
    has_questions: bool,
) -> Vec<RowFacts> {
    transcript
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let han = han_count(&row.text);
            let prompt = (has_questions && !row.error)
                .then(|| ordinal(&row.text))
                .flatten()
                .filter(|_| {
                    transcript
                        .get(index + 1)
                        .is_some_and(|next| next.span.start - row.span.end >= PROMPT_PAUSE)
                });
            let announcement = !row.error && han >= 4 && !looks_english(&row.text);
            let short_name = (1..=3).contains(&han)
                && [
                    index.checked_sub(1).and_then(|index| transcript.get(index)),
                    transcript.get(index + 1),
                ]
                .into_iter()
                .flatten()
                .any(|other| {
                    looks_english(&other.text)
                        && row.span.start - other.span.end <= MAX_MIXED_NAME_GAP
                        && other.span.start - row.span.end <= MAX_MIXED_NAME_GAP
                });
            let length = row
                .text
                .chars()
                .filter(|character| character.is_alphanumeric())
                .count();
            let content = length > 0
                && !row.error
                && prompt.is_none()
                && (looks_english(&row.text) || (includes_chinese && han > 0) || short_name);
            RowFacts {
                prompt,
                announcement,
                content,
                length,
            }
        })
        .collect()
}

fn content_runs(transcript: &[TranscriptRow], facts: &[RowFacts]) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (index, _) in facts.iter().enumerate().filter(|(_, row)| row.content) {
        if let Some(run) = runs.last_mut()
            && run.end == index
            && transcript[index].span.start - transcript[index - 1].span.end <= MAX_CONTENT_PAUSE
        {
            run.end += 1;
        } else {
            runs.push(index..index + 1);
        }
    }
    runs
}

fn preceding_prompt(facts: &[RowFacts], start: usize) -> Option<usize> {
    facts[..start]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, row)| row.prompt.is_some() || row.content && !row.announcement)
        .and_then(|(index, row)| row.prompt.map(|_| index))
}

fn window_span(transcript: &[TranscriptRow], start: usize, end: usize) -> AudioSpan {
    AudioSpan {
        start: transcript[start].span.start,
        end: transcript[end].span.end,
    }
}

fn profile_length(profile: &TextProfile) -> usize {
    profile
        .text
        .chars()
        .count()
        .max(profile.phonetic.chars().count())
}

fn rank(
    targets: &[Target],
    observed: &TextProfile,
    number: Option<u16>,
    closing_boundary: bool,
) -> Vec<Ranked> {
    let length = profile_length(observed);
    let mut ranked = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let options = MatchOptions {
            opening: false,
            closing_boundary,
        };
        let comparison = target
            .profiles
            .iter()
            .filter_map(|profile| {
                let size = profile_length(profile);
                if length.max(size) > 5 && length < 5 {
                    return None;
                }
                let comparison = compare_transcript(profile, observed, options);
                (comparison.compatible && comparison.score > 0.0).then_some((profile, comparison))
            })
            .max_by(|(_, left), (_, right)| left.score.total_cmp(&right.score));
        let Some((profile, comparison)) = comparison else {
            continue;
        };
        let weight = match (target.number, number) {
            (Some(expected), Some(actual)) if expected == actual => 1.15,
            (Some(_), Some(_)) => 0.72,
            _ => 1.0,
        };
        ranked.push(Ranked {
            target: index,
            length: profile.text.chars().count(),
            weighted: comparison.score * weight,
            comparison,
        });
    }
    ranked.sort_by(|left, right| right.weighted.total_cmp(&left.weighted));
    ranked
}

fn choose_disjoint(mut proposals: Vec<Proposal>) -> Vec<Proposal> {
    proposals.sort_by(|left, right| {
        right
            .strength
            .total_cmp(&left.strength)
            .then_with(|| right.occurrence.score.total_cmp(&left.occurrence.score))
            .then_with(|| right.coverage.total_cmp(&left.coverage))
            .then_with(|| {
                left.occurrence
                    .span
                    .duration()
                    .total_cmp(&right.occurrence.span.duration())
            })
    });
    let mut selected: Vec<Proposal> = Vec::new();
    for candidate in proposals {
        if selected
            .iter()
            .all(|current| !current.occurrence.span.overlaps(candidate.occurrence.span))
        {
            selected.push(candidate);
        }
    }
    selected
}

fn recover_numbered(
    transcript: &[TranscriptRow],
    facts: &[RowFacts],
    targets: &[Target],
    selected: &mut Vec<Proposal>,
) {
    let mut matched = selected
        .iter()
        .map(|candidate| candidate.occurrence.segment)
        .collect::<HashSet<_>>();
    let mut used_prompts = selected
        .iter()
        .filter_map(|candidate| candidate.prompt)
        .collect::<HashSet<_>>();
    let mut hints = Vec::with_capacity(facts.len());
    let mut latest = None;
    for row in transcript {
        if !row.error
            && let Some(numbers) = question_numbers(&row.text)
        {
            latest = Some(numbers);
        }
        hints.push(latest.clone());
    }
    for (index, target) in targets.iter().enumerate() {
        let Some(number) = target.number.filter(|_| !matched.contains(&target.segment)) else {
            continue;
        };
        for (prompt, row) in facts.iter().enumerate() {
            if row.prompt != Some(number)
                || used_prompts.contains(&prompt)
                || hints[prompt]
                    .as_ref()
                    .is_some_and(|numbers| !numbers.contains(&number))
            {
                continue;
            }
            let start = prompt + 1;
            let Some(last) = anchored_last(transcript, facts, start) else {
                continue;
            };
            let span = window_span(transcript, start, last);
            if selected
                .iter()
                .any(|candidate| candidate.occurrence.span.overlaps(span))
            {
                continue;
            }
            let text = transcript[start..=last]
                .iter()
                .map(|row| row.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            let observed = TextProfile::new(text.as_str());
            let length = profile_length(&observed);
            if length < 6 || !(0.35..=1.8).contains(&(length as f64 / target.length.max(1) as f64))
            {
                continue;
            }
            let ranked = rank(targets, &observed, None, false);
            if ranked
                .first()
                .is_some_and(|best| best.target != index && best.comparison.score >= 0.82)
            {
                continue;
            }
            let own = ranked.iter().find(|candidate| candidate.target == index);
            selected.push(Proposal {
                occurrence: Occurrence {
                    segment: target.segment,
                    span,
                    transcript: text,
                    score: own.map_or(0.0, |value| value.comparison.score),
                },
                prompt: Some(prompt),
                strength: 0.0,
                coverage: own.map_or(0.0, |value| value.comparison.coverage),
            });
            matched.insert(target.segment);
            used_prompts.insert(prompt);
            break;
        }
    }
}

fn anchored_last(transcript: &[TranscriptRow], facts: &[RowFacts], first: usize) -> Option<usize> {
    let mut previous = None;
    for index in first..facts.len().min(first + 60) {
        let marker = &facts[index];
        if marker.prompt.is_some() || marker.announcement || !marker.content {
            break;
        }
        if index > first
            && transcript[index].span.start - transcript[index - 1].span.end > MAX_CONTENT_PAUSE
            || transcript[index].span.end - transcript[first].span.start > 120.0
        {
            break;
        }
        previous = Some(index);
    }
    previous
}
