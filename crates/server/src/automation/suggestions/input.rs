use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::LazyLock;

use anyhow::Result;
use chrono::Datelike;
use regex::Regex;
use wordtts_protocol::{
    EntryKind, Job, PaperCategory, PaperChoice, PaperConfig, PaperEntryMode, PaperOptions,
    PaperTemplateCatalog, SystemInputConfig, TextbookCatalog, TextbookCatalogPath,
    TextbookClassification, TextbookConfig, TextbookUnitScope, textbook_lesson_key,
    textbook_unit_key,
};

use super::{Answer, Assessment, Candidate, Catalog, Decider, Decision, Input, Task, key};
use crate::automation::paper_scope::{self, Grade, Region};
use crate::automation::{
    PAPER_CATEGORY_CONFLICT, PAPER_TYPE_CONFLICT, paper_preamble, suite_questions,
};
use crate::error::ServiceError;
use crate::system_input;
use crate::system_input::textbook_catalog::titles::BilingualTitles;

mod paper_region;
pub(in crate::automation) mod paper_template;
#[cfg(test)]
mod tests;
mod textbook_titles;

pub(in crate::automation) struct InputSuggestion {
    pub config: SystemInputConfig,
    pub decisions: Vec<Decision>,
    pub waiting: Option<String>,
    pub refresh_catalog: bool,
}

pub(in crate::automation) fn paper(
    job: &Job,
    draft: Option<SystemInputConfig>,
    manual_category: bool,
    options: &PaperOptions,
    templates: Option<&PaperTemplateCatalog>,
    decider: Option<&dyn Decider>,
) -> Result<InputSuggestion, ServiceError> {
    let facts = super::super::assess(job).facts;
    let fact = |key: &str| facts.iter().find(|fact| fact.key == key);
    let category_fact = fact("entry.paper_category");
    let category = category_fact.and_then(|fact| match fact.value.as_str() {
        "listening_exam" => Some(PaperCategory::ListeningExam),
        "question_practice" => Some(PaperCategory::QuestionPractice),
        _ => None,
    });
    let has_draft = matches!(&draft, Some(SystemInputConfig::Paper(_)));
    let fill_district = draft.is_none();
    let mut config = match draft {
        Some(SystemInputConfig::Paper(config)) => config,
        _ => blank_paper(),
    };
    if let Some(issue) = job
        .manuscript
        .review
        .as_ref()
        .and_then(|review| review.paper_input_issue())
    {
        return Ok(InputSuggestion {
            config: SystemInputConfig::Paper(config),
            decisions: Vec::new(),
            waiting: Some(issue.message.clone()),
            refresh_catalog: false,
        });
    }
    let mut decisions = Vec::new();
    let mut waiting = None;
    let metadata = [
        job.manuscript.filename.as_str(),
        job.manuscript.title.as_str(),
    ];
    let evidence = paper_heading(job);
    let can_split = !job.manuscript.paper_practice_sections().is_empty();
    let mut manual_category = manual_category;
    if !can_split && !config.entry_mode.is_whole() {
        config.entry_mode = PaperEntryMode::Whole;
        config.clear_template();
        config.paper_type_id = None;
        config.paper_type_label = None;
        config.category = PaperCategory::QuestionPractice;
        manual_category = false;
    }
    let split_practices = !config.entry_mode.is_whole();
    let mut category_confirmed = manual_category || split_practices;
    if !category_confirmed {
        let conflict = category_fact.is_some_and(|fact| fact.source == PAPER_CATEGORY_CONFLICT);
        let verified = category_fact.is_some_and(|fact| fact.confidence >= 95);
        let category_decision =
            (!verified && !conflict).then(|| paper_category_decision(job, &evidence, decider));
        let model_category = category_decision
            .as_ref()
            .and_then(Decision::accepted)
            .and_then(|id| match id {
                "listening_exam" => Some(PaperCategory::ListeningExam),
                "question_practice" => Some(PaperCategory::QuestionPractice),
                _ => None,
            });
        if let Some(category) = model_category.or(category) {
            if config.category != category {
                config.clear_template();
                config.paper_type_id = None;
                config.paper_type_label = None;
            }
            config.category = category;
        }
        category_confirmed = verified || model_category.is_some();
        if !category_confirmed {
            waiting = Some(
                if conflict {
                    "试卷标题与题型结构有冲突，请确认试卷分类"
                } else {
                    "请确认试卷分类后继续"
                }
                .into(),
            );
        }
        if let Some(decision) = category_decision {
            decisions.push(decision);
        } else if verified && let Some(category) = category {
            decisions.push(fact_decision(
                "paper.category",
                category.label(),
                "标题和已解析题型",
            ));
        }
    }
    if config.name.trim().is_empty() {
        config.name = job.manuscript.title.clone();
        decisions.push(fact_decision("paper.name", &config.name, "文稿标题"));
    }
    if !(has_draft && config.year != 0) {
        if let Some(year @ 2000..=2100) =
            fact("entry.year").and_then(|fact| fact.value.parse::<u16>().ok())
        {
            config.year = year;
            decisions.push(fact_decision(
                "paper.year",
                &year.to_string(),
                "文件名或标题",
            ));
        } else if config.year == 0 {
            config.year = current_year();
        }
    }
    if !(has_draft && config.answer_time_minutes != 0) {
        if let Some(minutes) = declared_duration(job) {
            config.answer_time_minutes = minutes;
            decisions.push(fact_decision(
                "paper.duration",
                &minutes.to_string(),
                if config.category == PaperCategory::QuestionPractice {
                    "文稿中的答题时长"
                } else {
                    "文稿中的整卷答题时长"
                },
            ));
        } else {
            config.answer_time_minutes = 30;
        }
    }
    match paper_scope::region(job, options) {
        Region::Unspecified => decisions.extend(paper_region::suggest(
            &mut config,
            options,
            &metadata,
            true,
            decider,
            fill_district,
        )),
        Region::Declared(locations) => decisions.extend(paper_region::suggest(
            &mut config,
            options,
            &locations,
            false,
            None,
            fill_district,
        )),
        Region::NeedsReview if config.city_id.is_empty() => {
            waiting.get_or_insert_with(|| "请确认文稿中的录入地区".into());
        }
        Region::NeedsReview => {}
    }
    if config.grade_id.is_empty() {
        let grades: Vec<_> = options
            .stages
            .iter()
            .filter(|stage| config.stage_id.is_empty() || stage.choice.id == config.stage_id)
            .flat_map(|stage| stage.grades.iter().map(move |grade| (&stage.choice, grade)))
            .collect();
        let decision = match paper_scope::grade(job) {
            Grade::Confirmed(label) => {
                grades
                    .iter()
                    .find(|(_, grade)| grade.label == label)
                    .map(|(_, grade)| {
                        Decision::rank(
                            "paper.grade".into(),
                            Catalog::Paper,
                            vec![Candidate::new(&grade.id, label, 100)],
                            "文件名、题头或适用年级声明",
                        )
                    })
            }
            Grade::Unspecified if !config.stage_id.is_empty() => Some(choose_paper(
                "paper.grade",
                grades.iter().map(|(_, grade)| *grade),
                &evidence,
                decider,
                Task::Grade,
            )),
            Grade::NeedsReview if config.category == PaperCategory::ListeningExam => {
                waiting.get_or_insert_with(|| "文稿中的适用年级需要核对，请确认学段及年级".into());
                None
            }
            _ => None,
        };
        if let Some((stage, grade)) = decision
            .as_ref()
            .and_then(Decision::accepted)
            .and_then(|id| grades.iter().find(|(_, grade)| grade.id == id))
        {
            config.stage_id.clone_from(&stage.id);
            config.stage_label.clone_from(&stage.label);
            config.grade_id.clone_from(&grade.id);
            config.grade_label.clone_from(&grade.label);
        }
        decisions.extend(decision);
    }
    if category_confirmed
        && config.category == PaperCategory::ListeningExam
        && config.paper_type_id.is_none()
    {
        let type_fact = fact("entry.paper_type");
        let conflict = type_fact.is_some_and(|fact| fact.source == PAPER_TYPE_CONFLICT);
        let type_decision = (type_fact.is_none() || conflict).then(|| {
            paper_type_decision(
                options,
                &paper_type_evidence(job),
                if conflict { None } else { decider },
            )
        });
        let model_choice = type_decision
            .as_ref()
            .and_then(Decision::accepted)
            .and_then(|id| options.paper_types.iter().find(|choice| choice.id == id));
        let fact_choice = type_fact.and_then(|fact| {
            options
                .paper_types
                .iter()
                .find(|choice| fact.confidence >= 95 && choice.label == fact.value)
        });
        if let Some(kind) = model_choice.or(fact_choice) {
            config.paper_type_id = Some(kind.id.clone());
            config.paper_type_label = Some(kind.label.clone());
        } else {
            waiting.get_or_insert_with(|| {
                if conflict {
                    "文稿中的考试范围有冲突或尚未确定，请确认试卷类型"
                } else {
                    "请确认试卷类型后继续"
                }
                .into()
            });
        }
        if let Some(decision) = type_decision {
            decisions.push(decision);
        } else if type_fact.is_some_and(|fact| fact.confidence >= 95)
            && let Some(choice) = fact_choice
        {
            decisions.push(fact_decision(
                "paper.type",
                &choice.label,
                type_fact.map_or("文稿标题", |fact| fact.source.as_str()),
            ));
        }
    } else if config.category == PaperCategory::QuestionPractice {
        config.paper_type_id = None;
        config.paper_type_label = None;
    }
    let scope_known = category_confirmed
        && config.validate_region().is_ok()
        && (config.category == PaperCategory::QuestionPractice
            || config.validate_stage_grade().is_ok());
    // 配置页没有模板时只能先同步，地区和分类要在同步后才能编辑。
    let mut refresh_catalog = templates.is_none();
    let mut template_waiting = templates.is_none().then_some("请先同步乐学试卷模板");
    if scope_known && let Some(templates) = templates {
        if split_practices {
            let (unresolved, refresh) =
                paper_template::fill_practice_templates(job, templates, &mut config);
            refresh_catalog = refresh;
            waiting = waiting.or(unresolved);
        } else if config.template_id.is_empty() {
            let selection = paper_template::for_manuscript(job, templates, &config);
            let assessment = matches!(selection.outcome, paper_template::TemplateMatch::Ambiguous)
                .then(|| {
                    paper_template::assess_ambiguity(job, &config, &selection.choices, decider)
                })
                .flatten();
            let model_choice =
                paper_template::assessed_choice(assessment.as_ref(), &selection.choices);
            let selected = match selection.outcome {
                paper_template::TemplateMatch::Verified(choice) => {
                    config.template_id.clone_from(&choice.id);
                    config.template_name.clone_from(&choice.label);
                    Some(choice.id.as_str())
                }
                paper_template::TemplateMatch::Ambiguous => {
                    if let Some(choice) = model_choice {
                        config.template_id.clone_from(&choice.id);
                        config.template_name.clone_from(&choice.label);
                        Some(choice.id.as_str())
                    } else {
                        template_waiting = Some("有多套模板适用，请选择试卷模板");
                        None
                    }
                }
                paper_template::TemplateMatch::Review(reason) => {
                    template_waiting = Some(reason);
                    None
                }
                paper_template::TemplateMatch::Missing => {
                    refresh_catalog = true;
                    template_waiting = Some("乐学目录缺少符合文稿录入范围和题型的模板");
                    None
                }
            };
            decisions.push(paper_template::decision(
                &selection.choices,
                selected,
                template_waiting.unwrap_or("录入范围和文稿题型与模板一致"),
                assessment,
            ));
        } else if !templates.contains_selection(&config) {
            refresh_catalog = !templates
                .templates_in_scope(&config)
                .iter()
                .any(|template| {
                    template.choice.id == config.template_id
                        && template.choice.label == config.template_name
                });
            template_waiting = Some("请重新核对当前选择的乐学模板");
        }
    }
    waiting = waiting
        .or_else(|| {
            [
                config.validate_region(),
                config.validate_stage_grade(),
                config.validate_year(),
                config.validate_duration(),
                config.validate_entry_mode(),
                options.validate_selection(&config),
            ]
            .into_iter()
            .find_map(Result::err)
            .map(str::to_owned)
        })
        .or_else(|| {
            if split_practices {
                config
                    .validate_practice_names(&job.manuscript.paper_practice_sections())
                    .err()
                    .map(|(_, message)| message)
            } else {
                config.validate_name().err().map(str::to_owned)
            }
        })
        .or_else(|| template_waiting.map(str::to_owned))
        .or_else(|| {
            (!split_practices)
                .then(|| config.validate_template().err().map(str::to_owned))
                .flatten()
        });
    Ok(InputSuggestion {
        config: SystemInputConfig::Paper(config),
        decisions,
        waiting,
        refresh_catalog,
    })
}

pub(in crate::automation) fn manual_paper_metadata(
    job: &Job,
    paper: &PaperConfig,
    field: &str,
    options: &PaperOptions,
) -> Option<Decision> {
    if !paper.entry_mode.is_whole()
        || job
            .manuscript
            .review
            .as_ref()?
            .paper_input_issue()
            .is_some()
    {
        return None;
    }
    match field {
        "paper.category" => Some(paper_category_decision(job, &paper_heading(job), None)),
        "paper.type"
            if paper.category == PaperCategory::ListeningExam
                && options.paper_types.iter().any(|choice| {
                    paper.paper_type_id.as_deref() == Some(choice.id.as_str())
                        && paper.paper_type_label.as_deref() == Some(choice.label.as_str())
                }) =>
        {
            Some(paper_type_decision(
                options,
                &paper_type_evidence(job),
                None,
            ))
        }
        _ => None,
    }
}

fn paper_heading(job: &Job) -> String {
    format!(
        "文件名：{}\n题头：{}",
        job.manuscript.filename, job.manuscript.title
    )
}

fn paper_type_evidence(job: &Job) -> String {
    let mut evidence = paper_heading(job);
    for value in paper_scope::type_declarations(job) {
        evidence.push_str("\n试卷类型：");
        evidence.push_str(value);
    }
    evidence
}

fn paper_category_decision(job: &Job, heading: &str, decider: Option<&dyn Decider>) -> Decision {
    let choices = [
        PaperChoice {
            id: "question_practice".into(),
            label: PaperCategory::QuestionPractice.label().into(),
        },
        PaperChoice {
            id: "listening_exam".into(),
            label: PaperCategory::ListeningExam.label().into(),
        },
    ];
    let suites: Vec<_> = job
        .manuscript
        .review
        .iter()
        .flat_map(|review| &review.groups)
        .filter_map(|suite| {
            let sections: BTreeSet<_> = suite_questions(suite)
                .map(|group| group.title.as_str())
                .collect();
            (!sections.is_empty())
                .then(|| sections.into_iter().take(12).collect::<Vec<_>>().join("、"))
        })
        .collect();
    let mut evidence = heading.to_owned();
    if suites.len() > 1 {
        for (index, sections) in suites.iter().take(8).enumerate() {
            let _ = write!(evidence, "\n第{}套题型：{sections}", index + 1);
        }
    } else {
        evidence.push_str("\n已解析的大题：");
        evidence.push_str(suites.first().map_or("", String::as_str));
    }
    choose_paper(
        "paper.category",
        choices.iter(),
        &evidence,
        decider,
        Task::PaperCategory,
    )
}

fn paper_type_decision(
    options: &PaperOptions,
    heading: &str,
    decider: Option<&dyn Decider>,
) -> Decision {
    choose_paper(
        "paper.type",
        options.paper_types.iter(),
        heading,
        decider,
        Task::PaperType,
    )
}

fn choose_paper<'a>(
    field: &str,
    choices: impl Iterator<Item = &'a PaperChoice>,
    evidence: &str,
    decider: Option<&dyn Decider>,
    task: Task,
) -> Decision {
    let choices: Vec<_> = choices.collect();
    let assessment = Assessment::evaluate(
        Input::new(
            task,
            evidence,
            choices
                .iter()
                .map(|choice| (choice.id.as_str(), choice.label.as_str())),
        ),
        decider,
    );
    let picked = match assessment.as_ref().and_then(Assessment::answer) {
        Some(Answer::Selected { index, .. }) if index < choices.len() => Some(index),
        _ => None,
    };
    let mut decision = Decision::rank(
        field.into(),
        Catalog::Paper,
        choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                Candidate::new(
                    &choice.id,
                    &choice.label,
                    if Some(index) == picked { 100 } else { 0 },
                )
            })
            .collect(),
        evidence,
    );
    decision.record_assessment(assessment);
    decision
}

fn fact_decision(field: &str, value: &str, evidence: &str) -> Decision {
    Decision::rank(
        field.into(),
        Catalog::Paper,
        vec![Candidate::new(value, value, 100)],
        evidence,
    )
}

fn declared_duration(job: &Job) -> Option<u16> {
    static DURATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[ \(（【，,])(?:考试时间|考试时长|试卷时长|答题总时长|整卷答题时长)\s*[:：]?\s*([0-9０-９]{1,3})\s*分钟")
            .unwrap()
    });
    let manuscript = &job.manuscript;
    let durations = [manuscript.title.as_str(), manuscript.filename.as_str()]
        .into_iter()
        .chain(paper_preamble(job))
        .flat_map(|text| DURATION.captures_iter(text.lines().next().unwrap_or_default()))
        .map(|capture| wordtts_protocol::lexue_label_key(&capture[1]).parse::<u16>())
        .collect::<Result<BTreeSet<_>, _>>()
        .ok()?;
    let minutes = *durations.first()?;
    (durations.len() == 1 && (1..=60).contains(&minutes)).then_some(minutes)
}

pub(in crate::automation) fn blank_paper() -> PaperConfig {
    PaperConfig {
        name: String::new(),
        category: PaperCategory::ListeningExam,
        entry_mode: Default::default(),
        province_id: String::new(),
        province_label: String::new(),
        city_id: String::new(),
        city_label: String::new(),
        district_ids: Vec::new(),
        district_labels: Vec::new(),
        stage_id: String::new(),
        stage_label: String::new(),
        grade_id: String::new(),
        grade_label: String::new(),
        year: current_year(),
        answer_time_minutes: 30,
        template_id: String::new(),
        template_name: String::new(),
        paper_type_id: None,
        paper_type_label: None,
    }
}

fn current_year() -> u16 {
    chrono::Local::now().year() as u16
}

pub(in crate::automation) fn textbook(
    job: &Job,
    draft: Option<SystemInputConfig>,
    catalog: Option<&TextbookCatalog>,
    bilingual: Option<&BilingualTitles>,
) -> Result<InputSuggestion> {
    let draft_from_source =
        system_input::textbook_draft(job).map_err(|error| anyhow::anyhow!(error))?;
    let source_version = match (catalog, bilingual, &draft_from_source.unit_scope) {
        (Some(catalog), Some(_), TextbookUnitScope::Shared) => {
            source_chapter_edition(&draft_from_source.config, catalog)
        }
        _ => None,
    };
    let source_book = draft_from_source.config.classification.clone();
    let mut config = draft_from_source.config.clone();
    let mut edited_lessons = BTreeSet::new();
    if let Some(SystemInputConfig::Textbook(previous)) = draft {
        config.classification = previous.classification;
        for record in &mut config.units {
            if let Some(previous) = previous
                .units
                .iter()
                .find(|unit| unit.unit_id == record.unit_id)
            {
                if !previous.lesson.trim().is_empty()
                    && textbook_lesson_key(&previous.lesson) != textbook_lesson_key(&record.lesson)
                {
                    edited_lessons.insert(record.unit_id.clone());
                }
                // The review baseline has no catalog. Show what is actually
                // saved there so source names can be selected as suggestions.
                if catalog.is_none() || !previous.name_zh.trim().is_empty() {
                    record.name_zh.clone_from(&previous.name_zh);
                }
                if catalog.is_none() || !previous.name_en.trim().is_empty() {
                    record.name_en.clone_from(&previous.name_en);
                }
                record.lesson.clone_from(&previous.lesson);
                if previous.classification.is_some() {
                    record.classification.clone_from(&previous.classification);
                }
            }
        }
    }
    let mut decisions = Vec::new();
    let mut waiting = catalog.is_none().then(|| "请先同步乐学教材目录".into());
    let mut refresh_catalog = catalog.is_none();
    if let Some(catalog) = catalog {
        let levels = ["version", "stage", "grade", "volume", "unit", "lesson"];
        for (index, record) in config.units.iter_mut().enumerate() {
            let mut book = record
                .classification
                .clone()
                .unwrap_or_else(|| config.classification.clone());
            for (field, common) in [
                (&mut book.version, &config.classification.version),
                (&mut book.stage, &config.classification.stage),
                (&mut book.grade, &config.classification.grade),
                (&mut book.volume, &config.classification.volume),
                (&mut book.unit, &config.classification.unit),
            ] {
                if field.is_empty() {
                    field.clone_from(common);
                }
            }
            // A published alias can borrow the edition supported by the other
            // chapters of this same source unit. Keep manual scopes independent.
            let anchored_version =
                source_version.filter(|_| book == source_book && !record.lesson.trim().is_empty());
            let scope: Vec<_> = catalog
                .paths
                .iter()
                .map(path_choices)
                .filter(|path| matches_book(&book, path))
                .collect();
            let mut values = [
                &mut book.version,
                &mut book.stage,
                &mut book.grade,
                &mut book.volume,
                &mut book.unit,
                &mut record.lesson,
            ];
            // A known later value helps disambiguate an earlier empty field.
            let lesson = textbook_lesson_key(values[5]);
            let mut paths: Vec<_> = scope
                .iter()
                .copied()
                .filter(|path| {
                    lesson.is_empty()
                        || path[5].is_some_and(|(_, label)| textbook_lesson_key(label) == lesson)
                })
                .collect();
            let mut catalog_lesson = None;
            if let Some(titles) = bilingual
                && (anchored_version.is_some()
                    || values[..5].iter().all(|value| !value.trim().is_empty()))
                && !edited_lessons.contains(&record.unit_id)
                && (paths.is_empty() || (lesson.is_empty() && paths.len() > 1))
            {
                let supported: Vec<_> =
                    documented_lessons(titles, &scope, values[5], &record.name_zh, &record.name_en)
                        .into_iter()
                        .filter(|path| {
                            anchored_version
                                .is_none_or(|version| path[0].is_some_and(|(id, _)| id == version))
                        })
                        .collect();
                if let [path] = supported.as_slice()
                    && let Some((_, label)) = path[5]
                {
                    *values[5] = label.into();
                    catalog_lesson = Some("乐学同教材单元的已发布课文");
                }
                if catalog_lesson.is_some() || (anchored_version.is_none() && !supported.is_empty())
                {
                    paths = supported;
                }
            }
            for (position, (level, value)) in levels.iter().zip(values.iter_mut()).enumerate() {
                let mut unique = BTreeMap::<&str, &str>::new();
                for (id, label) in paths.iter().filter_map(|path| path[position]) {
                    unique.insert(id, label);
                }
                refresh_catalog |= unique.is_empty();
                let evidence = if position == 5 {
                    catalog_lesson.map_or_else(|| value.to_string(), str::to_owned)
                } else {
                    value.to_string()
                };
                let normalized = textbook_key(position, value);
                let candidates = unique
                    .iter()
                    .map(|(id, label)| {
                        let matches = if normalized.is_empty() {
                            unique.len() == 1
                        } else {
                            textbook_key(position, label) == normalized
                        };
                        Candidate::new(id, label, if matches { 100 } else { 0 })
                    })
                    .collect();
                let decision = Decision::rank(
                    format!("textbook.{}.{level}", record.unit_id),
                    Catalog::Textbook,
                    candidates,
                    &evidence,
                );
                // Existing selections must match their live directory label or a
                // normalized equivalent. A changed directory needs review.
                if let Some(id) = decision.accepted()
                    && let Some(&label) = unique.get(id)
                {
                    **value = label.into();
                    paths.retain(|path| path[position].is_some_and(|(found, _)| found == id));
                } else {
                    waiting.get_or_insert_with(|| {
                        let title = if record.name_en.trim().is_empty() {
                            &record.name_zh
                        } else {
                            &record.name_en
                        };
                        let fallback = format!("第 {} 篇 · {}", index + 1, record.unit_id);
                        let title = if title.trim().is_empty() {
                            &fallback
                        } else {
                            title
                        };
                        if unique.is_empty() {
                            format!("乐学目录缺少「{title}」对应的教材或课时，请核对录入范围")
                        } else {
                            format!("「{title}」有多条教材分类或课时匹配，请选择")
                        }
                    });
                    let mut decision = decision;
                    decision.applied = false;
                    decisions.push(decision);
                    break;
                }
                decisions.push(decision);
            }
            if record.classification.is_some() || book != config.classification {
                record.classification = Some(book);
            }
            if let (Some(bilingual), [path]) = (bilingual, paths.as_slice()) {
                let scope = path.map(|choice| choice.map(|(id, _)| id));
                let source = &draft_from_source.config.units[index];
                let placement_from_source =
                    matches_book(source.classification.as_ref().unwrap_or(&source_book), path)
                        && (textbook_lesson_key(&source.lesson)
                            == textbook_lesson_key(&record.lesson)
                            || bilingual.documents_heading(scope, &source.lesson));
                let names = textbook_titles::suggest(
                    bilingual,
                    scope,
                    job,
                    &draft_from_source,
                    index,
                    record,
                    placement_from_source,
                );
                for (field, value, title) in [
                    ("name_zh", &mut record.name_zh, names.chinese),
                    ("name_en", &mut record.name_en, names.english),
                ] {
                    if let Some(title) = title {
                        *value = title.into();
                        decisions.push(Decision::rank(
                            format!("textbook.{}.{field}", record.unit_id),
                            Catalog::Textbook,
                            vec![Candidate::new(title, title, 100)],
                            "原文及乐学同教材、单元和课时的已发布课名",
                        ));
                    }
                }
            }
            if record.name_zh.trim().is_empty() || record.name_en.trim().is_empty() {
                waiting.get_or_insert_with(|| "请补全课文的中英文名称".into());
            }
        }
    }
    Ok(InputSuggestion {
        config: SystemInputConfig::Textbook(config),
        decisions,
        waiting,
        refresh_catalog,
    })
}

type PathChoices<'a> = [Option<(&'a str, &'a str)>; 6];

fn matches_book(book: &TextbookClassification, path: &PathChoices<'_>) -> bool {
    [
        &book.version,
        &book.stage,
        &book.grade,
        &book.volume,
        &book.unit,
    ]
    .into_iter()
    .zip(path)
    .enumerate()
    .all(|(position, (value, item))| {
        value.trim().is_empty()
            || item.is_some_and(|(_, label)| {
                textbook_key(position, label) == textbook_key(position, value)
            })
    })
}

fn source_chapter_edition<'a>(
    config: &TextbookConfig,
    catalog: &'a TextbookCatalog,
) -> Option<&'a str> {
    let book = &config.classification;
    if !book.version.trim().is_empty()
        || [&book.stage, &book.grade, &book.volume, &book.unit]
            .iter()
            .any(|value| value.trim().is_empty())
    {
        return None;
    }
    let lessons: BTreeSet<_> = config
        .units
        .iter()
        .map(|record| textbook_lesson_key(&record.lesson))
        .filter(|lesson| !lesson.is_empty())
        .collect();
    if lessons.len() < 2 {
        return None;
    }
    let scope: Vec<_> = catalog
        .paths
        .iter()
        .map(path_choices)
        .filter(|path| matches_book(book, path))
        .collect();
    // Unknown aliases are checked against the title index afterwards. Matching
    // chapters must all agree on the edition before an alias can inherit it.
    let mut editions = lessons.iter().filter_map(|lesson| {
        let matching: BTreeSet<_> = scope
            .iter()
            .filter(|path| path[5].is_some_and(|(_, label)| textbook_lesson_key(label) == *lesson))
            .filter_map(|path| path[0].map(|(id, _)| id))
            .collect();
        (!matching.is_empty()).then_some(matching)
    });
    let mut compatible = editions.next()?;
    for matches in editions {
        compatible.retain(|edition| matches.contains(edition));
    }
    compatible
        .first()
        .copied()
        .filter(|_| compatible.len() == 1)
}

fn documented_lessons<'a>(
    titles: &BilingualTitles,
    scope: &[PathChoices<'a>],
    heading: &str,
    chinese: &str,
    english: &str,
) -> Vec<PathChoices<'a>> {
    scope
        .iter()
        .copied()
        .filter(|path| {
            let ids = path.map(|choice| choice.map(|(id, _)| id));
            ids[5].is_some()
                && if heading.trim().is_empty() {
                    titles.documents_title(ids, chinese, english)
                } else {
                    titles.documents_heading(ids, heading)
                }
        })
        .collect()
}

fn textbook_key(position: usize, value: &str) -> String {
    match position {
        4 => textbook_unit_key(value),
        5 => textbook_lesson_key(value),
        _ => key(value),
    }
}

fn path_choices(path: &TextbookCatalogPath) -> PathChoices<'_> {
    [
        &path.version,
        &path.stage,
        &path.grade,
        &path.volume,
        &path.unit,
        &path.lesson,
    ]
    .map(|item| {
        item.as_ref()
            .map(|item| (item.id.as_str(), item.label.as_str()))
    })
}

pub(in crate::automation) fn kind(job: &Job) -> Option<EntryKind> {
    job.manuscript.review.as_ref()?.kind.entry_kind()
}
