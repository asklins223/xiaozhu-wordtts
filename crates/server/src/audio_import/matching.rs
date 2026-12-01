mod levenshtein;
mod normalize;

#[cfg(test)]
mod tests;

use levenshtein::{prefix_similarity, whole_comparison};

pub(super) fn chinese_number(text: &str) -> String {
    normalize::chinese_number(text)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextProfile {
    pub original: String,
    pub text: String,
    pub phonetic: String,
    pub numbers: Vec<String>,
    pub negations: Vec<String>,
    pub questions: Vec<String>,
}

impl TextProfile {
    pub fn new(raw: impl Into<String>) -> Self {
        normalize::profile(raw.into())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchOptions {
    pub opening: bool,
    pub closing_boundary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchMethod {
    EditDistance,
    Pronunciation,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextMatch {
    pub score: f64,
    pub coverage: f64,
    pub complete: bool,
    pub compatible: bool,
    pub method: MatchMethod,
}

#[cfg(test)]
fn compare_text(source: &str, observed: &str, options: MatchOptions) -> TextMatch {
    compare_transcript(
        &TextProfile::new(source),
        &TextProfile::new(observed),
        options,
    )
}

pub fn compare_transcript(
    source: &TextProfile,
    observed: &TextProfile,
    options: MatchOptions,
) -> TextMatch {
    let compatible = compatible(source, observed, options.opening);
    if source.text.is_empty() || observed.text.is_empty() {
        return TextMatch {
            score: 0.0,
            coverage: 0.0,
            complete: false,
            compatible,
            method: MatchMethod::EditDistance,
        };
    }
    if source.text == observed.text && compatible && !options.opening {
        return TextMatch {
            score: 1.0,
            coverage: 1.0,
            complete: true,
            compatible,
            method: MatchMethod::EditDistance,
        };
    }

    let mut best = TextMatch {
        score: 0.0,
        coverage: 0.0,
        complete: false,
        compatible,
        method: MatchMethod::EditDistance,
    };
    compare_channel(
        options,
        compatible,
        &source.text,
        &observed.text,
        1.0,
        MatchMethod::EditDistance,
        &mut best,
    );
    if source.phonetic != source.text || observed.phonetic != observed.text {
        compare_channel(
            options,
            compatible,
            &source.phonetic,
            &observed.phonetic,
            0.97,
            MatchMethod::Pronunciation,
            &mut best,
        );
    }
    best
}

fn compare_channel(
    options: MatchOptions,
    compatible: bool,
    expected: &str,
    actual: &str,
    penalty: f64,
    method: MatchMethod,
    best: &mut TextMatch,
) {
    let (score, coverage, complete) = if options.opening {
        (prefix_similarity(expected, actual) * penalty, 0.0, false)
    } else {
        let comparison = whole_comparison(expected, actual, penalty, options.closing_boundary);
        (comparison.score, comparison.coverage, comparison.complete)
    };
    if score > best.score {
        *best = TextMatch {
            score,
            coverage,
            complete: complete && compatible,
            compatible,
            method,
        };
    }
}

fn compatible(source: &TextProfile, observed: &TextProfile, opening: bool) -> bool {
    if opening {
        observed.numbers.len() <= source.numbers.len()
            && observed.questions.len() <= source.questions.len()
            && observed.negations.len() <= source.negations.len()
            && source.numbers.starts_with(&observed.numbers)
            && source.questions.starts_with(&observed.questions)
            && source.negations.starts_with(&observed.negations)
    } else {
        source.numbers == observed.numbers
            && source.questions == observed.questions
            && source.negations == observed.negations
    }
}
