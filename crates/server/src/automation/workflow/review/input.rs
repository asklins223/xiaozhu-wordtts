use std::collections::BTreeMap;

use serde::Serialize;
use wordtts_protocol::{
    AutomationReviewCandidate, AutomationReviewRow, Job, PaperCategory, PaperChoice, PaperConfig,
    SystemInputConfig, TextbookClassification, TextbookConfig, TextbookUnitConfig,
};

use super::{Base, Edit, Plan, Row};
use crate::automation::suggestions::Decision;
use crate::automation::suggestions::input::{self, InputSuggestion};
use crate::error::ServiceError;
use crate::store::Store;
use crate::system_input;

#[derive(Clone, Copy, Serialize)]
pub(super) enum PaperField {
    Name,
    Category,
    Region,
    Grade,
    Year,
    Duration,
    Type,
}

impl PaperField {
    const ALL: [Self; 7] = [
        Self::Name,
        Self::Category,
        Self::Region,
        Self::Grade,
        Self::Year,
        Self::Duration,
        Self::Type,
    ];

    fn label(self, category: PaperCategory) -> &'static str {
        match self {
            Self::Name => "试卷名称",
            Self::Category => "试卷分类",
            Self::Region => "省市及录入地区",
            Self::Grade => "学段及年级",
            Self::Year => "年份",
            Self::Duration if category == PaperCategory::QuestionPractice => "答题时长",
            Self::Duration => "整卷答题时长",
            Self::Type => "试卷类型",
        }
    }

    pub(super) fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Name => &["name"],
            Self::Category => &["category"],
            Self::Region => &["province", "city", "districts"],
            Self::Grade => &["stage", "grade"],
            Self::Year => &["year"],
            Self::Duration => &["duration"],
            Self::Type => &["type"],
        }
    }

    fn display(self, config: &PaperConfig) -> String {
        match self {
            Self::Name => config.name.clone(),
            Self::Category => config.category.label().into(),
            Self::Region => std::iter::once(&config.province_label)
                .chain(std::iter::once(&config.city_label))
                .chain(&config.district_labels)
                .filter(|label| !label.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" / "),
            Self::Grade => [&config.stage_label, &config.grade_label]
                .into_iter()
                .filter(|label| !label.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" / "),
            Self::Year if config.year != 0 => config.year.to_string(),
            Self::Duration if config.answer_time_minutes != 0 => {
                format!("{} 分钟", config.answer_time_minutes)
            }
            Self::Type => config.paper_type_label.clone().unwrap_or_default(),
            Self::Year | Self::Duration => String::new(),
        }
    }

    fn copy(self, current: &mut PaperConfig, proposed: &PaperConfig) {
        match self {
            Self::Name => current.name.clone_from(&proposed.name),
            Self::Category => current.category = proposed.category,
            Self::Region => {
                current.province_id.clone_from(&proposed.province_id);
                current.province_label.clone_from(&proposed.province_label);
                current.city_id.clone_from(&proposed.city_id);
                current.city_label.clone_from(&proposed.city_label);
                current.district_ids.clone_from(&proposed.district_ids);
                current
                    .district_labels
                    .clone_from(&proposed.district_labels);
            }
            Self::Grade => {
                current.stage_id.clone_from(&proposed.stage_id);
                current.stage_label.clone_from(&proposed.stage_label);
                current.grade_id.clone_from(&proposed.grade_id);
                current.grade_label.clone_from(&proposed.grade_label);
            }
            Self::Year => current.year = proposed.year,
            Self::Duration => current.answer_time_minutes = proposed.answer_time_minutes,
            Self::Type => {
                current.paper_type_id.clone_from(&proposed.paper_type_id);
                current
                    .paper_type_label
                    .clone_from(&proposed.paper_type_label);
            }
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub(super) enum TextbookField {
    Placement,
    ChineseTitle,
    EnglishTitle,
}

impl TextbookField {
    const ALL: [Self; 3] = [Self::Placement, Self::ChineseTitle, Self::EnglishTitle];

    fn label(self) -> &'static str {
        match self {
            Self::Placement => "教材及课时",
            Self::ChineseTitle => "中文名称",
            Self::EnglishTitle => "英文名称",
        }
    }

    pub(super) fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Placement => &["version", "stage", "grade", "volume", "unit", "lesson"],
            Self::ChineseTitle => &["name_zh"],
            Self::EnglishTitle => &["name_en"],
        }
    }

    fn display(self, book: &TextbookConfig, index: usize) -> String {
        let unit = &book.units[index];
        match self {
            Self::Placement => {
                let (classification, lesson) = placement(book, unit);
                [
                    classification.version.as_str(),
                    classification.stage.as_str(),
                    classification.grade.as_str(),
                    classification.volume.as_str(),
                    classification.unit.as_str(),
                    lesson,
                ]
                .into_iter()
                .filter(|value| !value.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
            }
            Self::ChineseTitle => unit.name_zh.clone(),
            Self::EnglishTitle => unit.name_en.clone(),
        }
    }
}

fn placement<'a>(
    book: &'a TextbookConfig,
    unit: &'a TextbookUnitConfig,
) -> (&'a TextbookClassification, &'a str) {
    (
        unit.classification.as_ref().unwrap_or(&book.classification),
        &unit.lesson,
    )
}

pub(super) fn plan(
    job: &Job,
    previous: Option<SystemInputConfig>,
    proposed: InputSuggestion,
    preview: Option<SystemInputConfig>,
) -> Result<Plan, ServiceError> {
    let InputSuggestion {
        config,
        decisions,
        waiting,
        ..
    } = proposed;
    let mut rows = Vec::new();
    let current = match &config {
        SystemInputConfig::Paper(paper) => {
            let current = match previous {
                Some(SystemInputConfig::Paper(current)) => current,
                _ => input::blank_paper(),
            };
            rows.extend(PaperField::ALL.into_iter().filter_map(|field| {
                if matches!(field, PaperField::Year | PaperField::Duration)
                    && !decisions.iter().any(|d| {
                        d.applied && d.field.strip_prefix("paper.") == Some(field.keys()[0])
                    })
                {
                    return None;
                }
                let label = field.label(paper.category).into();
                let before = field.display(&current);
                let after = field.display(paper);
                let edit = Edit::Paper(field);
                if matches!(field, PaperField::Category) {
                    decisions
                        .iter()
                        .any(|decision| decision.field == "paper.category" && decision.applied)
                        .then(|| Row::recommended(label, before, after, edit))
                } else if matches!(field, PaperField::Type) && after.is_empty() {
                    decisions
                        .iter()
                        .find(|decision| {
                            decision.field == "paper.type" && !decision.candidates.is_empty()
                        })
                        .map(|decision| paper_choices(label, &before, decision, Edit::PaperType))
                } else {
                    Row::one(label, before, after, edit)
                }
            }));
            if let Some(templates) = decisions.iter().find(|decision| {
                decision.field == "paper.template" && !decision.candidates.is_empty()
            }) {
                rows.push(paper_choices(
                    "试卷模板".into(),
                    &current.template_name,
                    templates,
                    Edit::Template,
                ));
            }
            SystemInputConfig::Paper(current)
        }
        SystemInputConfig::Textbook(book) => {
            let current = input::textbook(job, previous, None, None)
                .map_err(ServiceError::internal)?
                .config;
            let SystemInputConfig::Textbook(base) = &current else {
                unreachable!()
            };
            let source = system_input::textbook_draft(job)?;
            for (index, unit) in source.units.iter().enumerate() {
                rows.extend(TextbookField::ALL.into_iter().filter_map(|field| {
                    Row::one(
                        format!("{} / {}", unit.title, field.label()),
                        field.display(base, index),
                        field.display(book, index),
                        Edit::Textbook { index, field },
                    )
                }));
            }
            current
        }
    };
    let visible = preview.as_ref().unwrap_or(&config);
    for row in &mut rows {
        let value = match (visible, row.options.first()) {
            (SystemInputConfig::Paper(paper), Some(Edit::Paper(field))) => field.display(paper),
            (SystemInputConfig::Paper(paper), Some(Edit::Template(_))) => {
                paper.template_name.clone()
            }
            (SystemInputConfig::Paper(paper), Some(Edit::PaperType(_))) => {
                PaperField::Type.display(paper)
            }
            (SystemInputConfig::Textbook(book), Some(Edit::Textbook { index, field })) => {
                field.display(book, *index)
            }
            _ => continue,
        };
        row.public.current = (!value.is_empty()).then_some(value);
    }
    Ok(Plan {
        base: Base::Input {
            current,
            proposed: config,
        },
        rows,
        voices: BTreeMap::new(),
        decisions,
        message: waiting,
    })
}

fn paper_choices(
    label: String,
    current: &str,
    decision: &Decision,
    edit: fn(PaperChoice) -> Edit,
) -> Row {
    Row {
        public: AutomationReviewRow {
            label,
            current: (!current.is_empty()).then(|| current.to_owned()),
            candidates: decision
                .candidates
                .iter()
                .map(|item| AutomationReviewCandidate {
                    label: item.label.clone(),
                    voice_id: None,
                })
                .collect(),
            recommended: decision
                .accepted()
                .and_then(|id| decision.candidates.iter().position(|item| item.id == id)),
        },
        options: decision
            .candidates
            .iter()
            .map(|item| {
                edit(PaperChoice {
                    id: item.id.clone(),
                    label: item.label.clone(),
                })
            })
            .collect(),
    }
}

pub(super) fn apply(
    store: &Store,
    current: &SystemInputConfig,
    proposed: &SystemInputConfig,
    selected: &[&Edit],
) -> Result<(SystemInputConfig, bool), ServiceError> {
    match (current, proposed) {
        (SystemInputConfig::Paper(current), SystemInputConfig::Paper(proposed)) => {
            let mut next = current.clone();
            let mut category_confirmed = false;
            let mut template = None;
            let mut paper_type = None;
            for edit in selected {
                match edit {
                    Edit::Paper(field) => {
                        field.copy(&mut next, proposed);
                        category_confirmed |= matches!(field, PaperField::Category);
                    }
                    Edit::PaperType(choice) => paper_type = Some(choice),
                    Edit::Template(choice) => template = Some(choice),
                    _ => return Err(ServiceError::invalid("所选候选与试卷不符")),
                }
            }
            if let Some(choice) = paper_type {
                if next.category != PaperCategory::ListeningExam || !next.entry_mode.is_whole() {
                    return Err(ServiceError::conflict(
                        "试卷类型适用于听说考试，请一并确认试卷分类",
                    ));
                }
                next.paper_type_id = Some(choice.id.clone());
                next.paper_type_label = Some(choice.label.clone());
            }
            if category_confirmed && next.category == PaperCategory::QuestionPractice {
                next.paper_type_id = None;
                next.paper_type_label = None;
            }
            if let Some(choice) = template {
                next.template_id.clone_from(&choice.id);
                next.template_name.clone_from(&choice.label);
            }
            if template.is_some()
                || (!next.template_id.is_empty()
                    && template_scope(&next) != template_scope(current))
            {
                let catalog =
                    system_input::paper_catalog::load(store).map_err(ServiceError::internal)?;
                if !catalog.is_some_and(|catalog| catalog.contains_selection(&next)) {
                    return Err(ServiceError::conflict(
                        "所选模板需要匹配省市、分类及年级，请一并检查这些选项",
                    ));
                }
            }
            Ok((SystemInputConfig::Paper(next), category_confirmed))
        }
        (SystemInputConfig::Textbook(current), SystemInputConfig::Textbook(proposed)) => {
            let mut next = current.clone();
            for edit in selected {
                let Edit::Textbook { index, field } = edit else {
                    return Err(ServiceError::invalid("所选候选与课文不符"));
                };
                let suggested = &proposed.units[*index];
                let target = &mut next.units[*index];
                match field {
                    TextbookField::Placement => {
                        let (book, lesson) = placement(proposed, suggested);
                        target.classification = Some(book.clone());
                        target.lesson = lesson.into();
                    }
                    TextbookField::ChineseTitle => target.name_zh.clone_from(&suggested.name_zh),
                    TextbookField::EnglishTitle => target.name_en.clone_from(&suggested.name_en),
                }
            }
            for edit in selected {
                if let Edit::Textbook {
                    index,
                    field: TextbookField::ChineseTitle | TextbookField::EnglishTitle,
                } = edit
                    && placement(&next, &next.units[*index])
                        != placement(proposed, &proposed.units[*index])
                {
                    return Err(ServiceError::conflict(
                        "所选译名与教材位置绑定，请一并选择该课的教材及课时",
                    ));
                }
            }
            Ok((SystemInputConfig::Textbook(next), false))
        }
        _ => Err(ServiceError::invalid("录入配置与候选不一致")),
    }
}

fn template_scope(paper: &PaperConfig) -> (PaperCategory, &str, &str, &str, &str) {
    (
        paper.category,
        &paper.province_id,
        &paper.city_id,
        &paper.stage_id,
        &paper.grade_id,
    )
}
