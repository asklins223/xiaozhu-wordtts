use serde::Deserialize;

use super::*;

#[derive(Deserialize)]
struct Fixture {
    items: Vec<Item>,
    speech: Vec<Span>,
    expected_spans: Vec<Vec<[f64; 2]>>,
}

#[derive(Deserialize)]
struct Item {
    normalized_content: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    category: String,
    number: Option<u16>,
}

#[derive(Deserialize)]
struct Span {
    start: f64,
    end: f64,
    text: String,
    #[serde(default)]
    error: bool,
}

#[test]
fn preserves_the_cut_boundaries_of_both_shenzhen_exams() -> anyhow::Result<()> {
    for (name, data) in [
        (
            "2025 深圳",
            include_str!("../../../../../../tests/fixtures/audio_asr_exam.json"),
        ),
        (
            "2024 深圳第 2 套",
            include_str!("../../../../../../tests/fixtures/audio_asr_exam_shenzhen_2024_set2.json"),
        ),
    ] {
        let Fixture {
            items,
            speech,
            expected_spans,
        } = serde_json::from_str(data)?;
        let targets = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let category = &item.metadata.category;
                let number = item.metadata.number.filter(|_| {
                    category.contains("题目")
                        && !category.contains("指导")
                        && !category.contains("录音稿")
                });
                Target::new(index as u32, &item.normalized_content, number)
            })
            .collect::<Vec<_>>();
        let rows = speech
            .into_iter()
            .map(|value| TranscriptRow {
                span: AudioSpan {
                    start: value.start,
                    end: value.end,
                },
                text: value.text,
                error: value.error,
            })
            .collect::<Vec<_>>();
        let matches = align(&rows, &targets, |_, _| true);
        let mut problems = Vec::new();
        let mut maximum_error = 0.0_f64;
        for (index, expected) in expected_spans.iter().enumerate() {
            let actual = matches
                .iter()
                .filter(|occurrence| occurrence.segment == index as u32)
                .collect::<Vec<_>>();
            let in_tolerance = actual.len() == expected.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(occurrence, &[start, end])| {
                        let error = (occurrence.span.start - start)
                            .abs()
                            .max((occurrence.span.end - end).abs());
                        maximum_error = maximum_error.max(error);
                        error <= 0.01
                    });
            if !in_tolerance {
                problems.push(format!(
                    "{} {}: expected {expected:?}, found {actual:#?}",
                    index, items[index].normalized_content
                ));
            }
        }
        assert!(problems.is_empty(), "{name}\n{}", problems.join("\n"));
        assert!(
            matches
                .windows(2)
                .all(|rows| !rows[0].span.overlaps(rows[1].span))
        );
        eprintln!(
            "{name}: {} items, {} ranges, maximum error {maximum_error:.4}s",
            expected_spans.len(),
            matches.len()
        );
    }
    Ok(())
}

#[test]
fn keeps_a_sentence_initial_number_and_repeats_but_marks_unconvincing_ordinal_fallback() {
    let rows = [
        (0.0, 0.5, "one"),
        (0.56, 2.75, "night I saw a fox near the tree."),
        (3.1, 3.52, "one"),
        (3.6, 5.95, "night I saw a fox near the tree."),
        (6.3, 6.6, "three"),
        (7.1, 9.0, "Someone brought a ball into the yard."),
        (9.3, 11.2, "请等待录音。"),
    ]
    .map(|(start, end, text)| TranscriptRow {
        span: AudioSpan { start, end },
        text: text.into(),
        error: false,
    });
    let targets = [
        Target::new(10, "One night I saw a fox near the tree.", None),
        Target::new(20, "What did the dog bring into the house?", Some(3)),
    ];
    let found = align(&rows, &targets, |_, _| true);
    assert_eq!(found.len(), 3, "{found:#?}");
    assert_eq!(
        found[0].span,
        AudioSpan {
            start: 0.0,
            end: 2.75
        }
    );
    assert_eq!(
        found[1].span,
        AudioSpan {
            start: 3.1,
            end: 5.95
        }
    );
    assert_eq!(found[2].segment, 20);
    assert_eq!(found[2].span.start, 7.1);
}
