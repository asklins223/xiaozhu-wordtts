mod decision_readout;
pub(crate) mod local_model;
pub(super) mod model;
mod paper_scope;
mod runtime;
mod suggestions;
pub(super) mod training;
pub(super) mod workflow;

pub(crate) use decision_readout::CONTRACT as DECISION_CONTRACT;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use wordtts_protocol::{
    AutomationAssessment, AutomationFact, EntryKind, Job, PaperSection, ReviewKind,
};

use crate::system_input::paper_options::paper_sections;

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
            facts.extend(paper_type_fact(job));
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
    let grade = match entry_kind {
        Some(EntryKind::Paper) => match paper_scope::grade(job) {
            paper_scope::Grade::Confirmed(grade) => Some(grade),
            _ => None,
        },
        _ => {
            let grades = grade_mentions(&metadata);
            unique_value(grades.into_iter())
        }
    };
    if let Some(grade) = grade {
        facts.push(fact("entry.grade", grade, 90, "document_metadata"));
    }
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

const PAPER_CATEGORY_CONFLICT: &str = "title_structure_conflict";
const PAPER_TYPE_CONFLICT: &str = "paper_type_conflict";

fn paper_category_fact(job: &Job) -> Option<AutomationFact> {
    let manuscript = &job.manuscript;
    let review = manuscript.review.as_ref()?;
    let suite_types = review
        .groups
        .iter()
        .map(|suite| {
            suite_questions(suite)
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
        [
            "听说测试",
            "听说考试",
            "听说试卷",
            "听说模拟卷",
            "听说综合卷",
            "综合套卷",
            "听说整卷",
        ]
        .iter()
        .any(|marker| title.contains(marker))
    });
    let named_practice = headings.clone().any(|title| title.contains("专项"));
    let sections = paper_sections(job);
    let mixed = |suite: &[PaperSection]| suite.iter().any(|section| *section != suite[0]);
    let mixed_suite = sections.as_ref().map_or_else(
        || suite_types.iter().any(|types| types.len() > 1),
        |suites| suites.iter().any(|suite| mixed(suite)),
    );
    let category = if mixed_suite {
        "listening_exam"
    } else {
        "question_practice"
    };
    let consistent = sections.as_ref().is_some_and(|suites| {
        if mixed_suite {
            suites.iter().all(|suite| mixed(suite))
        } else {
            suites.iter().all(|suite| suite[0] == suites[0][0])
        }
    });
    let conflict = (named_exam && named_practice)
        || (sections.is_some()
            && (!consistent || (mixed_suite && named_practice) || (!mixed_suite && named_exam)));
    let (confidence, source) = if conflict {
        (60, PAPER_CATEGORY_CONFLICT)
    } else if consistent {
        (95, "title_and_structure")
    } else {
        (60, "parser")
    };
    Some(fact("entry.paper_category", category, confidence, source))
}

fn question_groups(job: &Job) -> impl Iterator<Item = &wordtts_protocol::ReviewGroup> {
    job.manuscript
        .review
        .iter()
        .flat_map(|review| &review.groups)
        .flat_map(suite_questions)
}

fn suite_questions(
    suite: &wordtts_protocol::ReviewGroup,
) -> impl Iterator<Item = &wordtts_protocol::ReviewGroup> {
    suite
        .groups
        .iter()
        .filter(|group| group.counts(ReviewKind::Paper).entries > 0)
}

fn paper_preamble(job: &Job) -> impl Iterator<Item = &str> {
    let first_question = question_groups(job)
        .filter_map(|group| group.source.map(|span| span.first))
        .min();
    let title = job.manuscript.title.as_str();
    job.manuscript
        .review
        .iter()
        .flat_map(|review| &review.paragraphs)
        .take_while(move |paragraph| {
            first_question.map_or_else(
                || {
                    paragraph.text == title
                        || crate::source::paper_template_section(&paragraph.text).is_none()
                },
                |number| paragraph.number < number,
            )
        })
        .flat_map(|paragraph| paragraph.text.lines())
}

fn paper_fields<'a>(job: &'a Job, names: &'static [&str]) -> impl Iterator<Item = &'a str> {
    paper_preamble(job).filter_map(move |line| paper_field_value(line, names))
}

pub(crate) fn paper_edition(
    job: &Job,
    labels: &[&str],
) -> Result<Option<&'static str>, &'static str> {
    const EDITIONS: [&str; 5] = ["人教", "外研", "沪教", "译林", "仁爱"];
    let mut editions = EDITIONS.into_iter().filter(|edition| {
        job.manuscript.filename.contains(edition)
            || labels.iter().any(|label| label.contains(edition))
            || paper_fields(job, &["教材版本", "教材版别"]).any(|value| value.contains(edition))
    });
    let Some(edition) = editions.next() else {
        return Ok(None);
    };
    if editions.next().is_some()
        || EDITIONS
            .iter()
            .any(|other| *other != edition && job.manuscript.title.contains(other))
    {
        return Err("文稿中的教材版本有冲突，请核对试卷模板");
    }
    Ok(Some(edition))
}

fn paper_field_value<'a>(line: &'a str, names: &[&str]) -> Option<&'a str> {
    let (label, value) = line.split_once(['：', ':'])?;
    let value = value.trim();
    (names.contains(&label.trim()) && !value.is_empty()).then_some(value)
}

fn paper_type_fact(job: &Job) -> Option<AutomationFact> {
    let (value, confidence, source) = match paper_scope::paper_type(job) {
        paper_scope::PaperTypeHint::Confirmed(kind, source) => (kind.label(), 95, source),
        paper_scope::PaperTypeHint::NeedsReview => ("待确认", 0, PAPER_TYPE_CONFLICT),
        paper_scope::PaperTypeHint::Unspecified => return None,
    };
    Some(fact("entry.paper_type", value, confidence, source))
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
    let text = normalize_metadata(text);
    if let Some(value) = extract_volume(&text) {
        facts.push(fact("entry.volume", value, 90, "filename_or_title"));
    }
    if let Some(value) = extract_unit(&text) {
        facts.push(fact("entry.unit", value, 90, "filename_or_title"));
    }
    if let Some(value) = extract_year(&text) {
        facts.push(fact("entry.year", value, 95, "filename_or_title"));
    }
}

fn normalize_metadata(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '！'..='～' => char::from_u32(character as u32 - 0xfee0).unwrap_or(character),
            '_' | '\u{3000}' => ' ',
            _ => character,
        })
        .collect()
}

fn grade_pattern() -> &'static Regex {
    static GRADE: OnceLock<Regex> = OnceLock::new();
    GRADE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?-u:\b)g(?:rade\s+)?(?P<code>[0-9]{1,2})(?-u:\b)",
            r"|(?-u:\b)(?P<number>[0-9]{1,2})\s*年级",
            r"|(?-u:\b)(?P<term>[789])\s*[上下]",
            r"|[一二三四五六七八九]年级|[初高][一二三]|[七八九]\s*[上下]",
        ))
        .unwrap()
    })
}

fn grade_mentions(text: &str) -> BTreeSet<&'static str> {
    const GRADES: [&str; 12] = [
        "一年级",
        "二年级",
        "三年级",
        "四年级",
        "五年级",
        "六年级",
        "七年级",
        "八年级",
        "九年级",
        "高一",
        "高二",
        "高三",
    ];
    let text = normalize_metadata(text);
    grade_pattern()
        .captures_iter(&text)
        .filter_map(|capture| {
            if let Some(number) = capture
                .name("code")
                .or_else(|| capture.name("number"))
                .or_else(|| capture.name("term"))
            {
                let index = number.as_str().parse::<usize>().ok()?.checked_sub(1)?;
                return GRADES.get(index).copied();
            }
            let label = capture.get(0)?.as_str();
            match label {
                "初一" => Some("七年级"),
                "初二" => Some("八年级"),
                "初三" => Some("九年级"),
                _ if label.ends_with(['上', '下']) => match label.chars().next()? {
                    '七' => Some("七年级"),
                    '八' => Some("八年级"),
                    '九' => Some("九年级"),
                    _ => None,
                },
                _ => GRADES.into_iter().find(|grade| *grade == label),
            }
        })
        .collect()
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
    if paper_scope::spans_units(text) {
        return None;
    }
    static UNIT: OnceLock<Regex> = OnceLock::new();
    let regex = UNIT.get_or_init(|| {
        Regex::new(r"(?i)(?-u:\b)(?:unit|u|starter|g[789]\s*[-－])\s*([0-9]{1,2})(?-u:\b)").unwrap()
    });
    unique_value(
        regex
            .captures_iter(text)
            .filter_map(|captures| captures.get(1)?.as_str().parse::<u8>().ok()),
    )
    .map(|unit| unit.to_string())
}

fn extract_year(text: &str) -> Option<&str> {
    static YEAR: OnceLock<Regex> = OnceLock::new();
    let regex = YEAR.get_or_init(|| Regex::new(r"(?-u:\b)20[0-9]{2}(?-u:\b)").unwrap());
    unique_value(regex.find_iter(text).map(|value| value.as_str()))
}

fn unique_value<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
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
            generation_stopped: false,
            approval: None,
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
    fn starter_and_unit_ranges_keep_their_real_scope() {
        let title = "佛山七上Starter 1";
        let assessment = assess(&job(
            title,
            "佛山七上Starter 1.docx",
            Some(ManuscriptReview::new(ReviewKind::Paper, Vec::new())),
        ));
        assert_eq!(fact_value(&assessment, "entry.unit"), Some(("1", 90)));
        assert_eq!(
            fact_value(&assessment, "entry.paper_type"),
            Some(("单元测试题", 95))
        );
        assert_eq!(extract_unit("武汉新题型-U5-1.docx U5"), Some("5".into()));
        for ambiguous in ["U5-U6", "Us1-4.docx Unit 1", "U3.docx Unit 4", "Menu2"] {
            assert_eq!(extract_unit(ambiguous), None);
        }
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
    fn recognizes_composite_papers_only_when_the_parsed_question_types_agree() {
        let mut review = ManuscriptReview::new(
            ReviewKind::Paper,
            vec![ReviewGroup {
                title: "第1套".into(),
                groups: [
                    ("模仿朗读", PaperSection::Imitation),
                    ("信息获取", PaperSection::InfoAcquisition),
                ]
                .into_iter()
                .map(|(title, section)| ReviewGroup {
                    title: title.into(),
                    paper_section: Some(section),
                    entries: vec![ReviewEntry::default()],
                    ..Default::default()
                })
                .collect(),
                ..Default::default()
            }],
        );
        let check = |review| {
            assess(&job(
                "2028年八年级英语",
                "2028年八年级英语综合套卷.docx",
                Some(review),
            ))
        };
        assert_eq!(
            fact_value(&check(review.clone()), "entry.paper_category"),
            Some(("listening_exam", 95))
        );
        let generic_title = assess(&job(
            "佛山七上U6（综合）",
            "佛山七上U6（综合）(1).docx",
            Some(review.clone()),
        ));
        assert_eq!(
            fact_value(&generic_title, "entry.paper_category"),
            Some(("listening_exam", 95))
        );
        assert_eq!(
            fact_value(&generic_title, "entry.paper_type"),
            Some(("单元测试题", 95))
        );
        review.groups[0].groups[1].paper_section = Some(PaperSection::Other);
        assert_eq!(
            fact_value(&check(review), "entry.paper_category"),
            Some(("listening_exam", 60))
        );
    }

    #[test]
    fn accepts_standard_grade_formats_and_leaves_conflicting_metadata_unset() {
        let assessment = assess(&job(
            "２０２８年英语 ６ 年级质检",
            "练习_2028_Grade 6.docx",
            None,
        ));
        assert_eq!(fact_value(&assessment, "entry.grade"), Some(("六年级", 90)));
        assert_eq!(fact_value(&assessment, "entry.year"), Some(("2028", 95)));

        let assessment = assess(&job("2028年九年级", "2029年初二.docx", None));
        assert!(fact_value(&assessment, "entry.grade").is_none());
        assert!(fact_value(&assessment, "entry.year").is_none());

        let assessment = assess(&job("G70 教室活动", "转存号20280516.docx", None));
        assert!(fact_value(&assessment, "entry.grade").is_none());
        assert!(fact_value(&assessment, "entry.year").is_none());

        let assessment = assess(&job("英语课堂小测", "课堂小测_2028_Grade 6.docx", None));
        assert_eq!(fact_value(&assessment, "entry.grade"), Some(("六年级", 90)));
        assert_eq!(fact_value(&assessment, "entry.year"), Some(("2028", 95)));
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
