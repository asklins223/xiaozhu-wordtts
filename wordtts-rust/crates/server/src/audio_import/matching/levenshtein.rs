const MIN_SIMILARITY: f64 = 0.72;
const MIN_LENGTH_RATIO: f64 = 0.72;
const MAX_LENGTH_RATIO: f64 = 1.35;
const MIN_COVERAGE: f64 = 0.86;
const MIN_EDGE_EVIDENCE: f64 = 0.60;
const RELAXED_TAIL_EVIDENCE: f64 = 0.30;
const SHORT_ITEM_MAX_CHARS: usize = 80;
const MAX_EDGE_COMPARISON_CHARS: usize = 4_096;

pub(super) struct WholeComparison {
    pub score: f64,
    pub coverage: f64,
    pub complete: bool,
}

fn similarity_chars(expected: &[char], observed: &[char]) -> f64 {
    let maximum = expected.len().max(observed.len());
    if maximum == 0 {
        return 1.0;
    }
    1.0 - distance(expected, observed) as f64 / maximum as f64
}

pub(super) fn prefix_similarity(expected: &str, observed: &str) -> f64 {
    let expected = expected.chars().collect::<Vec<_>>();
    let observed = observed.chars().collect::<Vec<_>>();
    let length = expected.len().min(observed.len());
    [length.saturating_sub(3), length, length + 4, length + 12]
        .into_iter()
        .map(|size| similarity_chars(&expected[..size.min(expected.len())], &observed))
        .fold(0.0_f64, f64::max)
}

pub(super) fn whole_comparison(
    expected: &str,
    observed: &str,
    penalty: f64,
    closing_boundary: bool,
) -> WholeComparison {
    let expected = expected.chars().collect::<Vec<_>>();
    let observed = observed.chars().collect::<Vec<_>>();
    if expected.is_empty() || observed.is_empty() {
        return WholeComparison {
            score: 0.0,
            coverage: 0.0,
            complete: false,
        };
    }
    let ratio = observed.len() as f64 / expected.len() as f64;
    if !(MIN_LENGTH_RATIO..=MAX_LENGTH_RATIO).contains(&ratio) {
        return WholeComparison {
            score: 0.0,
            coverage: 0.0,
            complete: false,
        };
    }
    let maximum = expected.len().max(observed.len());
    let Some(distance) = levenshtein::distance_with_args(
        expected.iter().copied(),
        observed.iter().copied(),
        &levenshtein::Args::default()
            .score_cutoff((maximum as f64 * (1.0 - MIN_SIMILARITY)).ceil() as usize),
    ) else {
        return WholeComparison {
            score: 0.0,
            coverage: 0.0,
            complete: false,
        };
    };
    let raw_score = 1.0 - distance as f64 / maximum as f64;
    if raw_score < MIN_SIMILARITY {
        return WholeComparison {
            score: 0.0,
            coverage: 0.0,
            complete: false,
        };
    }
    if maximum > MAX_EDGE_COMPARISON_CHARS {
        return WholeComparison {
            score: raw_score * penalty,
            coverage: 0.0,
            complete: false,
        };
    }

    let mut evidence = vec![1.0; expected.len()];
    for (tag, position) in editops(&expected, &observed) {
        match tag {
            EditTag::Delete => evidence[position] = 0.0,
            EditTag::Replace => evidence[position] = 0.35,
            EditTag::Insert => {}
        }
    }
    let coverage = evidence.iter().sum::<f64>() / expected.len() as f64;
    let anchor = (expected.len() / 6).clamp(5, 20).min(expected.len());
    let head = evidence[..anchor].iter().sum::<f64>() / anchor as f64;
    let tail = evidence[expected.len() - anchor..].iter().sum::<f64>() / anchor as f64;
    let complete = coverage >= MIN_COVERAGE
        && head >= MIN_EDGE_EVIDENCE
        && tail
            >= if closing_boundary && expected.len() <= SHORT_ITEM_MAX_CHARS {
                RELAXED_TAIL_EVIDENCE
            } else {
                MIN_EDGE_EVIDENCE
            };
    WholeComparison {
        score: raw_score * penalty,
        coverage,
        complete,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditTag {
    Delete,
    Insert,
    Replace,
}

fn distance(expected: &[char], observed: &[char]) -> usize {
    levenshtein::distance(expected.iter().copied(), observed.iter().copied())
}

fn editops(expected: &[char], observed: &[char]) -> Vec<(EditTag, usize)> {
    let width = observed.len() + 1;
    let mut previous = (0..=observed.len()).collect::<Vec<_>>();
    let mut current = vec![0; width];
    let mut directions = vec![0_u8; (expected.len() + 1) * width];
    for (row, expected_char) in expected.iter().enumerate() {
        current[0] = row + 1;
        directions[(row + 1) * width] = 1;
        for (column, observed_char) in observed.iter().enumerate() {
            let diagonal = previous[column] + usize::from(expected_char != observed_char);
            let delete = previous[column + 1] + 1;
            let insert = current[column] + 1;
            let value = diagonal.min(delete).min(insert);
            current[column + 1] = value;
            directions[(row + 1) * width + column + 1] = if diagonal == value {
                0
            } else if delete == value {
                1
            } else {
                2
            };
        }
        std::mem::swap(&mut previous, &mut current);
    }

    let mut operations = Vec::new();
    let (mut row, mut column) = (expected.len(), observed.len());
    while row > 0 || column > 0 {
        let direction = directions[row * width + column];
        if row > 0 && column > 0 && expected[row - 1] == observed[column - 1] {
            row -= 1;
            column -= 1;
        } else if direction == 0 && row > 0 && column > 0 {
            operations.push((EditTag::Replace, row - 1));
            row -= 1;
            column -= 1;
        } else if direction == 1 && row > 0 {
            operations.push((EditTag::Delete, row - 1));
            row -= 1;
        } else if column > 0 {
            operations.push((EditTag::Insert, row));
            column -= 1;
        } else {
            row -= 1;
        }
    }
    operations.reverse();
    operations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_alignment(expected: &str, observed: &str) {
        let source = expected.chars().collect::<Vec<_>>();
        let target = observed.chars().collect::<Vec<_>>();
        let operations = editops(&source, &target);
        assert_eq!(operations.len(), distance(&source, &target));
        let mut rebuilt = Vec::new();
        let mut source_cursor = 0;
        let mut destination = 0;
        for &(tag, position) in &operations {
            while source_cursor < position {
                assert_eq!(source[source_cursor], target[destination], "{operations:?}");
                rebuilt.push(source[source_cursor]);
                source_cursor += 1;
                destination += 1;
            }
            match tag {
                EditTag::Insert => {
                    rebuilt.push(target[destination]);
                    destination += 1;
                }
                EditTag::Replace => {
                    rebuilt.push(target[destination]);
                    source_cursor += 1;
                    destination += 1;
                }
                EditTag::Delete => source_cursor += 1,
            }
        }
        while source_cursor < source.len() {
            assert_eq!(source[source_cursor], target[destination], "{operations:?}");
            rebuilt.push(source[source_cursor]);
            source_cursor += 1;
            destination += 1;
        }
        assert_eq!(destination, target.len(), "{operations:?}");
        assert_eq!(rebuilt, target, "{operations:?}");
    }

    #[test]
    fn edit_alignments_reconstruct_the_observed_text() {
        assert_alignment("howdoesthemanfeel", "whydoesthemanfeel");
        assert_alignment("whatdopeoplethinkofamy", "whatdopeoplethinkoff");
        assert_alignment("whereismrwhitefrom", "whereismrwitefrom");
        assert_alignment("abc", "abxc");
        assert_alignment("abxc", "abc");
    }
}
use rapidfuzz::distance::levenshtein;
