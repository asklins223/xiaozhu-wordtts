use std::collections::HashSet;

use wordtts_protocol::{ReviewEntry, Segment};

use super::platform_text;

/// The rows a recording card keeps as reference answers. Explicit answer
/// labels in the document win. Imitation reading without one keeps the
/// passage that is read aloud, which the platform stores in the card's
/// answer rows.
pub(super) fn card_answers(
    section_title: &str,
    entry: &ReviewEntry,
    segments: &[Segment],
) -> Vec<String> {
    if !entry.answers.is_empty() {
        return entry
            .answers
            .iter()
            .map(|answer| platform_text(answer).into_owned())
            .collect();
    }
    if section_title != "模仿朗读" {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    entry
        .materials
        .iter()
        .filter(|material| seen.insert(material.segment_id))
        .filter_map(|material| {
            segments
                .iter()
                .find(|segment| segment.id == material.segment_id)
        })
        .map(|segment| {
            // Answer rows are single-line inputs; the browser drops newlines
            // from their values, which would fail the read-back comparison.
            platform_text(&segment.text)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use wordtts_protocol::{Language, ReviewEntry, ReviewMaterial, Segment};

    use super::card_answers;

    fn segment(id: u32, text: &str) -> Segment {
        Segment {
            id,
            location: id.to_string(),
            text: text.into(),
            language: Language::English,
            kind: Default::default(),
            included: true,
            filename_stem: None,
            voice_role: None,
            script: Vec::new(),
        }
    }

    fn material(segment_id: u32) -> ReviewMaterial {
        ReviewMaterial {
            segment_id,
            source: None,
            plays: None,
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        }
    }

    #[test]
    fn explicit_answers_win_over_the_material_text() {
        let entry = ReviewEntry {
            answers: vec!["Labeled answer.".into()],
            materials: vec![material(1)],
            ..Default::default()
        };
        let segments = [segment(1, "Spoken passage.")];
        assert_eq!(
            card_answers("模仿朗读", &entry, &segments),
            ["Labeled answer."]
        );
    }

    #[test]
    fn imitation_reading_keeps_the_passage_as_its_answer() {
        let entry = ReviewEntry {
            materials: vec![material(1), material(1)],
            ..Default::default()
        };
        let segments = [segment(1, "First line.\nSecond line.")];
        assert_eq!(
            card_answers("模仿朗读", &entry, &segments),
            ["First line. Second line."]
        );
    }

    #[test]
    fn other_sections_without_answers_stay_empty() {
        let entry = ReviewEntry {
            materials: vec![material(1)],
            ..Default::default()
        };
        let segments = [segment(1, "Spoken passage.")];
        assert!(card_answers("第一节 · 听后记录", &entry, &segments).is_empty());
    }
}
