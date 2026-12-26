use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use unicode_normalization::UnicodeNormalization;
use wordtts_protocol::{
    Manuscript, RecordingMatchIssue, RecordingMatchIssueKind, RecordingPhase, ReviewGroup,
    ReviewKind, Segment,
};

use super::batch::Batch;
use super::continuous::{Target, align};
use super::matching::{MatchOptions, TextProfile};
use super::recognition::{Pcm, Recognizer};
use super::trailing_number;

pub(super) struct Source {
    pub id: u32,
    pub name: String,
    pub duration_ms: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Range {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Clone)]
pub(super) struct Selection {
    pub source_id: u32,
    pub ranges: Vec<Range>,
}

#[derive(Clone)]
struct Candidate {
    selection: Selection,
    segment_id: Option<u32>,
    transcript: Option<String>,
    text_score: Option<f32>,
    exact: bool,
}

pub(super) struct Binding {
    pub segment_id: u32,
    pub selection: Selection,
}

#[derive(Debug)]
pub(super) struct IncompleteMatch(pub Vec<RecordingMatchIssue>);

impl std::fmt::Display for IncompleteMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("录音与文稿未能完整匹配")
    }
}

impl std::error::Error for IncompleteMatch {}

pub(super) fn bind(
    batch: &Batch,
    root: &Path,
    manuscript: &Manuscript,
    sources: Vec<Source>,
) -> Result<Vec<Binding>> {
    let segments = manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .collect::<Vec<_>>();
    let continuous = sources.len() == 1 && segments.len() > 1;
    let mut candidates = if continuous {
        Vec::new()
    } else {
        suggest_by_name(&sources, &segments, manuscript.review.is_none())
    };
    if continuous || !candidates.iter().all(|candidate| candidate.exact) {
        batch.report(RecordingPhase::Recognizing, 0, 0)?;
        let recognizer = Recognizer::load(root)?;
        batch.check_active()?;
        let targets = targets(manuscript, &segments);
        if continuous {
            candidates = analyze_continuous(batch, &recognizer, &sources[0], &targets)?;
        } else {
            recognize_files(batch, &recognizer, &sources, &targets, &mut candidates)?;
        }
    }
    assemble_bindings(&sources, &segments, candidates)
}

fn targets(manuscript: &Manuscript, segments: &[&Segment]) -> Vec<Target> {
    let mut numbers = HashMap::new();
    if let Some(review) = manuscript
        .review
        .as_ref()
        .filter(|review| review.kind == ReviewKind::Paper)
    {
        collect_questions(&review.groups, &mut numbers);
    }
    segments
        .iter()
        .map(|segment| {
            let text = segment
                .utterances()
                .map(|line| line.text)
                .collect::<Vec<_>>()
                .join("\n");
            Target::new(segment.id, &text, numbers.get(&segment.id).copied())
        })
        .collect()
}

fn collect_questions(groups: &[ReviewGroup], numbers: &mut HashMap<u32, u16>) {
    for group in groups {
        for entry in &group.entries {
            if let Some(number) = entry.number {
                for material in entry
                    .materials
                    .iter()
                    .filter(|material| material.is_prompt_audio())
                {
                    numbers.insert(material.segment_id, number);
                }
            }
        }
        collect_questions(&group.groups, numbers);
    }
}

fn suggest_by_name(sources: &[Source], segments: &[&Segment], plain: bool) -> Vec<Candidate> {
    let single = sources.len() == 1 && segments.len() == 1;
    let unique_sequence = sources.len() == segments.len()
        && sources
            .iter()
            .enumerate()
            .all(|(index, source)| trailing_number(&source.name) == Some(index + 1));
    let file_stem = |name: &str| {
        Path::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map_or_else(String::new, normalize_name)
    };
    let same_name = sources
        .iter()
        .map(|source| {
            let name = file_stem(&source.name);
            if plain && name.bytes().all(|b| b.is_ascii_digit()) {
                let id = name.parse::<u32>().ok()?;
                return segments.iter().find(|s| s.id == id).map(|s| s.id);
            }
            let mut matches = segments.iter().filter(|segment| {
                segment
                    .filename_stem
                    .as_deref()
                    .is_some_and(|stem| normalize_name(stem) == name)
            });
            let segment = matches.next()?;
            matches.next().is_none().then_some(segment.id)
        })
        .collect::<Vec<_>>();
    let mut duplicates = HashSet::new();
    let mut seen = HashSet::new();
    for &id in same_name.iter().flatten() {
        if !seen.insert(id) {
            duplicates.insert(id);
        }
    }
    sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let exact = same_name[index].filter(|id| !duplicates.contains(id));
            let id = exact
                .or_else(|| {
                    let segment = segments.get(index)?;
                    (unique_sequence && !seen.contains(&segment.id)).then_some(segment.id)
                })
                .or_else(|| single.then(|| segments[0].id));
            Candidate {
                selection: whole(source),
                segment_id: id,
                transcript: None,
                text_score: None,
                exact: exact.is_some() || single,
            }
        })
        .collect()
}

fn normalize_name(name: &str) -> String {
    name.trim().nfkc().flat_map(char::to_lowercase).collect()
}

fn whole(source: &Source) -> Selection {
    Selection {
        source_id: source.id,
        ranges: vec![Range {
            start_ms: 0,
            end_ms: source.duration_ms,
        }],
    }
}

fn analyze_continuous(
    batch: &Batch,
    recognizer: &Recognizer,
    source: &Source,
    targets: &[Target],
) -> Result<Vec<Candidate>> {
    let mut pcm = Pcm::open(&batch.wav(source.id))?;
    let rows = recognizer.continuous(&mut pcm, |completed, total| {
        batch.report(RecordingPhase::Recognizing, completed as u64, total as u64)
    })?;
    let matches = align(&rows, targets, |completed, total| {
        batch
            .report(RecordingPhase::Matching, completed as u64, total as u64)
            .is_ok()
    });
    batch.check_active()?;
    let mut grouped: BTreeMap<u32, Candidate> = BTreeMap::new();
    for occurrence in matches {
        let candidate = grouped
            .entry(occurrence.segment)
            .or_insert_with(|| Candidate {
                selection: Selection {
                    source_id: source.id,
                    ranges: Vec::new(),
                },
                segment_id: Some(occurrence.segment),
                transcript: Some(String::new()),
                text_score: Some(1.0),
                exact: false,
            });
        let start_ms = (occurrence.span.start * 1000.0).round() as u64;
        let end_ms = ((occurrence.span.end * 1000.0).round() as u64).min(source.duration_ms);
        if start_ms >= end_ms {
            continue;
        }
        candidate.selection.ranges.push(Range { start_ms, end_ms });
        let text = candidate.transcript.as_mut().unwrap();
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&occurrence.transcript);
        candidate.text_score = Some(
            candidate
                .text_score
                .unwrap_or(1.0)
                .min(occurrence.score as f32),
        );
    }
    Ok(grouped
        .into_values()
        .filter(|candidate| !candidate.selection.ranges.is_empty())
        .collect())
}

fn recognize_files(
    batch: &Batch,
    recognizer: &Recognizer,
    sources: &[Source],
    targets: &[Target],
    candidates: &mut [Candidate],
) -> Result<()> {
    let total = sources.len() as u64;
    let mut used = candidates
        .iter()
        .filter(|candidate| candidate.exact)
        .filter_map(|candidate| candidate.segment_id)
        .collect::<HashSet<_>>();
    let mut failures = 0;
    for (index, (source, candidate)) in sources.iter().zip(candidates.iter_mut()).enumerate() {
        batch.report(RecordingPhase::Recognizing, index as u64, total)?;
        if candidate.exact {
            continue;
        }
        let (mut pcm, mut text, opening) =
            match Pcm::open(&batch.wav(source.id)).and_then(|mut pcm| {
                recognizer
                    .opening(&mut pcm)
                    .map(|(text, opening)| (pcm, text, opening))
            }) {
                Ok(recognized) => recognized,
                Err(error) => {
                    eprintln!("录音 {} 识别失败：{error:#}", source.id);
                    candidate.segment_id = None;
                    candidate.text_score = None;
                    failures += 1;
                    continue;
                }
            };
        let mut best = best_target(targets, &used, &text, opening);
        let mut partial_error = false;
        if opening && best.is_none_or(|(_, _, requires_review)| requires_review) {
            match recognizer.continuous(&mut pcm, |_, _| batch.check_active()) {
                Ok(rows) => {
                    partial_error = rows.iter().any(|row| row.error);
                    if partial_error {
                        eprintln!("录音 {} 的部分片段识别失败", source.id);
                        failures += 1;
                    }
                    text = rows
                        .iter()
                        .filter(|row| !row.error)
                        .map(|row| row.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    best = if partial_error {
                        None
                    } else {
                        best_target(targets, &used, &text, false)
                    };
                }
                Err(error) => {
                    eprintln!("录音 {} 的完整识别失败：{error:#}", source.id);
                    best = None;
                    failures += 1;
                }
            }
        }
        candidate.transcript = (!text.trim().is_empty()).then_some(text);
        candidate.segment_id = None;
        candidate.text_score = None;
        if !partial_error
            && let Some((segment, score, requires_review)) = best
            && !requires_review
            && used.insert(segment)
        {
            candidate.segment_id = Some(segment);
            candidate.text_score = Some(score as f32);
        }
    }
    batch.report(RecordingPhase::Matching, total, total)?;
    ensure!(
        failures == 0,
        "{failures} 个音频未能完整识别，请检查录音后重试"
    );
    Ok(())
}

fn best_target(
    targets: &[Target],
    reserved: &HashSet<u32>,
    observed: &str,
    opening: bool,
) -> Option<(u32, f64, bool)> {
    let observed = TextProfile::new(observed);
    let options = MatchOptions {
        opening,
        closing_boundary: false,
    };
    let mut ranked = targets
        .iter()
        .filter(|target| !reserved.contains(&target.segment))
        .filter_map(|target| {
            target
                .compare(&observed, options)
                .map(|result| (target.segment, result))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|(_, left), (_, right)| right.score.total_cmp(&left.score));
    let (segment, top) = ranked.first()?;
    let next = ranked.get(1).map_or(0.0, |(_, result)| result.score);
    (top.score >= 0.60).then_some((
        *segment,
        top.score,
        top.score < 0.82 || top.score - next < 0.08 || !opening && !top.complete,
    ))
}

fn assemble_bindings(
    sources: &[Source],
    segments: &[&Segment],
    candidates: Vec<Candidate>,
) -> Result<Vec<Binding>> {
    let mut issues = Vec::new();
    let mut bindings = Vec::new();
    for segment in segments {
        let mut matched = candidates
            .iter()
            .filter(|candidate| candidate.segment_id == Some(segment.id));
        let Some(candidate) = matched.next() else {
            issues.push(RecordingMatchIssue {
                segment_id: segment.id,
                kind: RecordingMatchIssueKind::Missing,
            });
            continue;
        };
        if matched.next().is_some() {
            issues.push(RecordingMatchIssue {
                segment_id: segment.id,
                kind: RecordingMatchIssueKind::Ambiguous,
            });
            continue;
        }
        let source = sources
            .iter()
            .find(|source| source.id == candidate.selection.source_id)
            .context("录音来源不存在，请重新导入")?;
        ensure!(
            !candidate.selection.ranges.is_empty() && candidate.selection.ranges.len() <= 120,
            "录音切割范围无效，请重新导入"
        );
        let mut previous = 0;
        for range in &candidate.selection.ranges {
            ensure!(
                range.start_ms >= previous
                    && range.start_ms < range.end_ms
                    && range.end_ms <= source.duration_ms,
                "录音切割范围无效，请重新导入"
            );
            previous = range.end_ms;
        }
        bindings.push(Binding {
            segment_id: segment.id,
            selection: candidate.selection.clone(),
        });
    }
    if !issues.is_empty() {
        return Err(IncompleteMatch(issues).into());
    }
    let mut by_source: BTreeMap<u32, Vec<Range>> = BTreeMap::new();
    for binding in &bindings {
        by_source
            .entry(binding.selection.source_id)
            .or_default()
            .extend(binding.selection.ranges.iter().copied());
    }
    for ranges in by_source.values_mut() {
        ranges.sort_by_key(|range| (range.start_ms, range.end_ms));
        ensure!(
            ranges
                .windows(2)
                .all(|pair| pair[0].end_ms <= pair[1].start_ms),
            "录音切割范围重叠，请检查录音与文稿的顺序"
        );
    }
    Ok(bindings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_target_requires_review_for_incomplete_or_ambiguous_full_matches() {
        let targets = vec![
            Target::new(
                1,
                "Good morning everyone today we will talk about climate change and renewable energy",
                None,
            ),
            Target::new(
                2,
                "Good morning everyone today we will talk about climate change and ocean wildlife",
                None,
            ),
        ];
        let reserved = HashSet::new();

        // Exact complete full match passes without review.
        let exact = best_target(
            &targets,
            &reserved,
            "Good morning everyone today we will talk about climate change and renewable energy",
            false,
        );
        assert!(matches!(exact, Some((1, score, false)) if score >= 0.82));

        // Truncated full transcript is flagged for review rather than auto-bound.
        let truncated = best_target(
            &targets,
            &reserved,
            "Good morning everyone today we will talk about climate change",
            false,
        );
        assert!(matches!(truncated, Some((_, _, true)) | None));
    }
}
