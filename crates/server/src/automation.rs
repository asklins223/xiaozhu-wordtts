use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use wordtts_protocol::{AutomationAssessment, AutomationFact, EntryKind, Job, ReviewKind};

pub fn assess(job: &Job) -> AutomationAssessment {
    let entry_kind = job
        .manuscript
        .review
        .as_ref()
        .and_then(|review| review.kind.entry_kind());
    let included = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| segment.id)
        .collect::<BTreeSet<_>>();
    let mut facts = Vec::new();
    facts.push(fact(
        "document.format",
        format!("{:?}", job.manuscript.format),
        100,
        "parser",
    ));
    facts.push(fact(
        "document.title",
        job.manuscript.title.clone(),
        100,
        "document",
    ));
    facts.push(fact(
        "audio.segment_count",
        included.len().to_string(),
        100,
        "parser",
    ));
    if let Some(kind) = entry_kind {
        if kind == EntryKind::Paper {
            facts.extend(paper_category_fact(job));
        }
        facts.push(fact(
            "entry.kind",
            match kind {
                EntryKind::Paper => "paper",
                EntryKind::Textbook => "textbook",
            },
            100,
            "parser.review",
        ));
    }
    let metadata = format!("{} {}", job.manuscript.filename, job.manuscript.title);
    add_metadata_facts(&metadata, &mut facts);
    let roles = job
        .manuscript
        .segments
        .iter()
        .flat_map(|segment| segment.utterances())
        .filter_map(|utterance| utterance.speaker)
        .collect::<BTreeSet<_>>();
    if !roles.is_empty() {
        facts.push(fact(
            "voice.roles",
            roles.into_iter().collect::<Vec<_>>().join("、"),
            100,
            "parser.speakers",
        ));
    }
    if entry_kind == Some(EntryKind::Textbook) {
        let form = if job.manuscript.title.contains("角色扮演") || roles_len(job) > 1 {
            "role_play"
        } else if job.manuscript.title.contains("段落") {
            "paragraph"
        } else {
            "synchronized"
        };
        facts.push(fact(
            "entry.form",
            form,
            if form == "synchronized" { 60 } else { 90 },
            "title_and_roles",
        ));
    }
    AutomationAssessment { facts }
}

fn paper_category_fact(job: &Job) -> Option<AutomationFact> {
    let manuscript = &job.manuscript;
    let review = manuscript.review.as_ref()?;
    let suite_types = review
        .groups
        .iter()
        .map(|suite| {
            suite
                .groups
                .iter()
                .filter(|group| group.counts(ReviewKind::Paper).entries > 0)
                .map(|group| group.title.as_str())
                .collect::<BTreeSet<_>>()
        })
        .collect::<Vec<_>>();
    if suite_types.iter().all(BTreeSet::is_empty) {
        return None;
    }
    let headings = [manuscript.title.as_str(), manuscript.filename.as_str()]
        .into_iter()
        .chain(review.groups.iter().map(|suite| suite.title.as_str()));
    let named_exam = headings.clone().any(|title| {
        ["听说测试", "听说考试", "听说试卷"]
            .iter()
            .any(|marker| title.contains(marker))
    });
    let named_practice = headings.clone().any(|title| title.contains("专项"));
    let mixed_suite = suite_types.iter().any(|types| types.len() > 1);
    let category = if mixed_suite {
        "listening_exam"
    } else {
        "question_practice"
    };
    // Require the title and the questions within each suite to agree.
    let recognized = match (named_exam, named_practice) {
        (true, false) => suite_types.iter().all(|types| types.len() > 1),
        (false, true) => suite_types.first().is_some_and(|first| {
            first.len() == 1 && suite_types.iter().all(|types| types == first)
        }),
        _ => false,
    };
    Some(fact(
        "entry.paper_category",
        category,
        if recognized { 95 } else { 60 },
        if recognized {
            "title_and_structure"
        } else {
            "parser"
        },
    ))
}

fn roles_len(job: &Job) -> usize {
    job.manuscript
        .segments
        .iter()
        .flat_map(|segment| segment.utterances())
        .filter_map(|utterance| utterance.speaker)
        .collect::<BTreeSet<_>>()
        .len()
}

fn add_metadata_facts(text: &str, facts: &mut Vec<AutomationFact>) {
    if let Some(value) = extract_grade(text) {
        facts.push(fact("entry.grade", value, 90, "filename_or_title"));
    }
    if let Some(value) = extract_volume(text) {
        facts.push(fact("entry.volume", value, 90, "filename_or_title"));
    }
    if let Some(value) = extract_unit(text) {
        facts.push(fact("entry.unit", value, 90, "filename_or_title"));
    }
    if let Some(value) = extract_year(text) {
        facts.push(fact("entry.year", value, 95, "filename_or_title"));
    }
}

fn extract_grade(text: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    for (marker, grade) in [
        ("G7", "七年级"),
        ("G8", "八年级"),
        ("G9", "九年级"),
        ("七年级", "七年级"),
        ("八年级", "八年级"),
        ("九年级", "九年级"),
        ("初一", "七年级"),
        ("初二", "八年级"),
        ("初三", "九年级"),
        ("七上", "七年级"),
        ("七下", "七年级"),
        ("八上", "八年级"),
        ("八下", "八年级"),
        ("九上", "九年级"),
        ("九下", "九年级"),
    ] {
        if upper.contains(marker) {
            return Some(grade.to_owned());
        }
    }
    None
}

fn extract_volume(text: &str) -> Option<String> {
    for (marker, volume) in [
        ("七上", "上册"),
        ("七下", "下册"),
        ("八上", "上册"),
        ("八下", "下册"),
        ("九上", "上册"),
        ("九下", "下册"),
        ("上册", "上册"),
        ("下册", "下册"),
    ] {
        if text.contains(marker) {
            return Some(volume.to_owned());
        }
    }
    None
}

fn extract_unit(text: &str) -> Option<String> {
    static UNIT: OnceLock<Regex> = OnceLock::new();
    let regex = UNIT.get_or_init(|| {
        Regex::new(r"(?i)(?:unit|u|g[789]\s*[-－])\s*([0-9]{1,2})(?:[^0-9]|$)").unwrap()
    });
    regex
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_owned())
}

fn extract_year(text: &str) -> Option<String> {
    static YEAR: OnceLock<Regex> = OnceLock::new();
    let regex = YEAR.get_or_init(|| Regex::new(r"(20\d{2})年?").unwrap());
    regex
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_owned())
}

fn fact(key: &str, value: impl Into<String>, confidence: u8, source: &str) -> AutomationFact {
    AutomationFact {
        key: key.to_owned(),
        value: value.into(),
        confidence,
        source: source.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use wordtts_protocol::{
        Manuscript, ManuscriptReview, ReviewEntry, ReviewGroup, Segment, SourceFormat, Stage,
        VoiceSettings,
    };

    fn job(title: &str, filename: &str, review: Option<ManuscriptReview>) -> Job {
        Job {
            id: Uuid::new_v4(),
            created_at: 0,
            version: 1,
            stage: Stage::Draft,
            archived: false,
            manuscript: Manuscript {
                filename: filename.to_owned(),
                title: title.to_owned(),
                format: SourceFormat::Docx,
                segments: vec![Segment {
                    id: 1,
                    location: "p1".into(),
                    text: "Hello".into(),
                    language: wordtts_protocol::Language::English,
                    kind: wordtts_protocol::SegmentKind::Text,
                    included: true,
                    filename_stem: None,
                    voice_role: None,
                    script: Vec::new(),
                }],
                review,
            },
            settings: VoiceSettings::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            audio: Vec::new(),
            error: None,
        }
    }

    fn fact_value<'a>(assessment: &'a AutomationAssessment, key: &str) -> Option<(&'a str, u8)> {
        assessment
            .facts
            .iter()
            .find(|fact| fact.key == key)
            .map(|fact| (fact.value.as_str(), fact.confidence))
    }

    #[test]
    fn extracts_textbook_metadata() {
        let assessment = assess(&job(
            "课文跟读-G7-3",
            "课文跟读-G7-3.docx",
            Some(ManuscriptReview::new(ReviewKind::Textbook, Vec::new())),
        ));
        assert_eq!(
            fact_value(&assessment, "entry.kind"),
            Some(("textbook", 100))
        );
        assert_eq!(
            fact_value(&assessment, "audio.segment_count"),
            Some(("1", 100))
        );
        assert_eq!(
            fact_value(&assessment, "entry.grade").map(|(value, _)| value),
            Some("七年级")
        );
        assert_eq!(
            fact_value(&assessment, "entry.unit").map(|(value, _)| value),
            Some("3")
        );
        assert_eq!(
            fact_value(&assessment, "entry.form").map(|(value, _)| value),
            Some("synchronized")
        );
    }

    #[test]
    fn extracts_paper_year_and_category() {
        let review = ManuscriptReview::new(
            ReviewKind::Paper,
            vec![ReviewGroup {
                title: "套卷".into(),
                groups: ["听后选择", "听后应答", "模仿朗读", "听后记录并转述信息"]
                    .into_iter()
                    .map(|title| ReviewGroup {
                        title: title.into(),
                        entries: vec![ReviewEntry::default()],
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
        );
        let assessment = assess(&job(
            "七上 Starter Unit 1 听说测试题（2026新题型）",
            "七上Starter Unit 1 听说测试题（2026新题型）.docx",
            Some(review),
        ));
        assert_eq!(fact_value(&assessment, "entry.kind"), Some(("paper", 100)));
        assert_eq!(
            fact_value(&assessment, "entry.year").map(|(value, _)| value),
            Some("2026")
        );
        assert_eq!(
            fact_value(&assessment, "entry.paper_category"),
            Some(("listening_exam", 95))
        );
    }

    #[test]
    fn vocabulary_has_no_entry_kind_fact() {
        let assessment = assess(&job(
            "U6单词",
            "U6单词导入模板.xlsx",
            Some(ManuscriptReview::new(ReviewKind::Vocabulary, Vec::new())),
        ));
        assert!(
            assessment
                .facts
                .iter()
                .all(|fact| fact.key != "entry.kind" && fact.key != "entry.form")
        );
    }
}
