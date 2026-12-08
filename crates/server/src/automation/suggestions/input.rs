use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use wordtts_protocol::{
    EntryKind, Job, PaperCategory, PaperChoice, PaperConfig, PaperOptions, PaperTemplateCatalog,
    SystemInputConfig, TextbookCatalog, TextbookCatalogPath, textbook_lesson_key,
    textbook_unit_key,
};

use super::{Answer, Candidate, Catalog, Decider, Decision, Task, key};
use crate::error::ServiceError;
use crate::system_input;
use crate::system_input::textbook_catalog::titles::BilingualTitles;

mod paper_region;
pub(in crate::automation) mod paper_template;
#[cfg(test)]
mod tests;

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
    let category = fact("entry.paper_category")
        .filter(|fact| fact.confidence >= 95)
        .map(|fact| {
            if fact.value == "listening_exam" {
                PaperCategory::ListeningExam
            } else {
                PaperCategory::QuestionPractice
            }
        });
    let fill_district = draft.is_none();
    let mut config = match draft {
        Some(SystemInputConfig::Paper(config)) => config,
        _ => blank_paper(),
    };
    let mut decisions = Vec::new();
    let mut waiting =
        (!manual_category && category.is_none()).then(|| "请确认试卷分类后继续".to_owned());
    if !manual_category && let Some(category) = category {
        config.category = category;
    }
    if config.name.trim().is_empty() {
        config.name = job.manuscript.title.clone();
        decisions.push(fact_decision("paper.name", &config.name, "文稿标题"));
    }
    if config.year == 0
        && let Some(year) = fact("entry.year").and_then(|f| f.value.parse::<u16>().ok())
    {
        config.year = year;
        decisions.push(fact_decision(
            "paper.year",
            &year.to_string(),
            "文件名或标题",
        ));
    }
    if config.answer_time_minutes == 0 {
        if let Some(minutes) = declared_duration(job) {
            config.answer_time_minutes = minutes;
            decisions.push(fact_decision(
                "paper.duration",
                &minutes.to_string(),
                "文稿中的整卷答题时长",
            ));
        } else if config.category == PaperCategory::QuestionPractice {
            config.answer_time_minutes = 20;
        }
    }
    if !manual_category && let Some(category) = category {
        decisions.push(fact_decision(
            "paper.category",
            category.label(),
            "试卷标题和题型",
        ));
    }
    let evidence = format!("{} {}", job.manuscript.filename, job.manuscript.title);
    decisions.extend(paper_region::suggest(
        &mut config,
        options,
        &evidence,
        decider,
        fill_district,
    )?);
    if config.grade_id.is_empty() {
        let grades: Vec<_> = options
            .stages
            .iter()
            .filter(|stage| config.stage_id.is_empty() || stage.choice.id == config.stage_id)
            .flat_map(|stage| stage.grades.iter().map(move |grade| (&stage.choice, grade)))
            .collect();
        let grade_fact = fact("entry.grade").map_or("", |fact| fact.value.as_str());
        let grade_evidence = format!(
            "{} {} {}",
            job.manuscript.filename, job.manuscript.title, grade_fact
        );
        let decision = choose_paper(
            "paper.grade",
            grades.iter().map(|(_, grade)| *grade),
            &grade_evidence,
            decider,
            Some(Task::Grade),
            false,
        )?;
        if let Some((stage, grade)) = decision
            .accepted()
            .and_then(|id| grades.iter().find(|(_, grade)| grade.id == id))
        {
            config.stage_id.clone_from(&stage.id);
            config.stage_label.clone_from(&stage.label);
            config.grade_id.clone_from(&grade.id);
            config.grade_label.clone_from(&grade.label);
        }
        decisions.push(decision);
    }
    if config.category == PaperCategory::ListeningExam && config.paper_type_id.is_none() {
        let decision = choose_paper(
            "paper.type",
            options.paper_types.iter(),
            &evidence,
            decider,
            None,
            true,
        )?;
        if let Some(kind) = decision
            .accepted()
            .and_then(|id| options.paper_types.iter().find(|choice| choice.id == id))
        {
            config.paper_type_id = Some(kind.id.clone());
            config.paper_type_label = Some(kind.label.clone());
        }
        decisions.push(decision);
    }
    let scope_known = (manual_category || category.is_some())
        && config.validate_region().is_ok()
        && (config.category == PaperCategory::QuestionPractice
            || config.validate_stage_grade().is_ok());
    let mut refresh_catalog = scope_known && templates.is_none();
    let mut template_waiting = templates.is_none().then_some("请先同步乐学试卷模板");
    if scope_known && let Some(templates) = templates {
        if config.template_id.is_empty() {
            let selection = paper_template::for_manuscript(job, templates, &config);
            let selected = match selection.outcome {
                paper_template::TemplateMatch::Verified(choice) => {
                    config.template_id.clone_from(&choice.id);
                    config.template_name.clone_from(&choice.label);
                    Some(choice.id.as_str())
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
            let mut decision = Decision::rank(
                "paper.template".into(),
                Catalog::Paper,
                selection
                    .choices
                    .iter()
                    .map(|item| {
                        Candidate::new(
                            &item.id,
                            &item.label,
                            if selected == Some(item.id.as_str()) {
                                100
                            } else {
                                0
                            },
                        )
                    })
                    .collect(),
                template_waiting.unwrap_or("录入范围和文稿题型与模板一致"),
            );
            if selected.is_none() {
                decision.suggested = None;
                decision.confidence = None;
            }
            decisions.push(decision);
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
                config.validate_name(),
                config.validate_region(),
                config.validate_stage_grade(),
                config.validate_year(),
                config.validate_duration(),
                options.validate_selection(&config),
            ]
            .into_iter()
            .find_map(Result::err)
            .map(str::to_owned)
        })
        .or_else(|| template_waiting.map(str::to_owned))
        .or_else(|| config.validate_template().err().map(str::to_owned));
    Ok(InputSuggestion {
        config: SystemInputConfig::Paper(config),
        decisions,
        waiting,
        refresh_catalog,
    })
}

fn choose_paper<'a>(
    field: &str,
    choices: impl Iterator<Item = &'a PaperChoice>,
    evidence: &str,
    decider: Option<&dyn Decider>,
    task: Option<Task>,
    allow_unique: bool,
) -> Result<Decision, ServiceError> {
    let choices: Vec<_> = choices.collect();
    let picked = if allow_unique && choices.len() == 1 {
        Some(0)
    } else if let Some(index) = mentioned_choice(&choices, evidence) {
        Some(index)
    } else if let (Some(decider), Some(task), true) =
        (decider, task, (2..=8).contains(&choices.len()))
    {
        let labels: Vec<&str> = choices.iter().map(|choice| choice.label.as_str()).collect();
        match decider.choose(task, evidence, &labels, false)? {
            Answer::Option(index) => Some(index),
            _ => None,
        }
    } else {
        None
    };
    Ok(Decision::rank(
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
    ))
}

fn mentioned_choice(choices: &[&PaperChoice], evidence: &str) -> Option<usize> {
    let evidence = key(evidence);
    let matches: Vec<usize> = choices
        .iter()
        .enumerate()
        .filter(|(_, choice)| {
            let name = key(&choice.label);
            name.chars().count() >= 2 && evidence.contains(&name)
        })
        .map(|(index, _)| index)
        .collect();
    (matches.len() == 1).then(|| matches[0])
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
    let preamble = manuscript
        .review
        .iter()
        .flat_map(|review| &review.paragraphs)
        .take_while(|paragraph| crate::source::paper_template_section(&paragraph.text).is_none())
        .map(|paragraph| paragraph.text.as_str());
    let durations = [manuscript.title.as_str(), manuscript.filename.as_str()]
        .into_iter()
        .chain(preamble)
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
        year: 0,
        answer_time_minutes: 0,
        template_id: String::new(),
        template_name: String::new(),
        paper_type_id: None,
        paper_type_label: None,
    }
}

pub(in crate::automation) fn textbook(
    job: &Job,
    draft: Option<SystemInputConfig>,
    catalog: Option<&TextbookCatalog>,
    bilingual: Option<&BilingualTitles>,
) -> Result<InputSuggestion> {
    let draft_from_source =
        system_input::textbook_draft(job).map_err(|error| anyhow::anyhow!(error))?;
    let mut config = draft_from_source.config;
    let mut edited_lessons = BTreeSet::new();
    for record in &mut config.units {
        let name = key(&record.name_zh);
        if matches!(
            name.as_str(),
            "课文" | "句子跟读" | "段落跟读" | "语篇跟读" | "对话跟读"
        ) || ["语篇", "段落"].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
        }) {
            record.name_zh.clear();
        }
        if textbook_lesson_key(&record.name_en) == textbook_lesson_key(&record.lesson) {
            record.name_en.clear();
        }
    }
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
                record.name_zh.clone_from(&previous.name_zh);
                record.name_en.clone_from(&previous.name_en);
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
        for record in &mut config.units {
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
            let mut values = [
                &mut book.version,
                &mut book.stage,
                &mut book.grade,
                &mut book.volume,
                &mut book.unit,
                &mut record.lesson,
            ];
            // A known later value helps disambiguate an earlier empty field.
            let scope: Vec<_> = catalog
                .paths
                .iter()
                .map(path_choices)
                .filter(|path| {
                    values[..5]
                        .iter()
                        .zip(path)
                        .enumerate()
                        .all(|(position, (value, item))| {
                            value.trim().is_empty()
                                || item.is_some_and(|(_, label)| {
                                    textbook_key(position, label) == textbook_key(position, value)
                                })
                        })
                })
                .collect();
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
                && values[..5].iter().all(|value| !value.trim().is_empty())
                && !edited_lessons.contains(&record.unit_id)
                && (paths.is_empty() || (lesson.is_empty() && paths.len() > 1))
            {
                let supported =
                    documented_lessons(titles, &scope, values[5], &record.name_zh, &record.name_en);
                if let [path] = supported.as_slice()
                    && let Some((_, label)) = path[5]
                {
                    *values[5] = label.into();
                    catalog_lesson = Some("乐学同教材单元的已发布课文");
                }
                if !supported.is_empty() {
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
            if let (Some(bilingual), [path]) = (bilingual, paths.as_slice())
                && let Some(title) = bilingual.complete_title(
                    path.map(|choice| choice.map(|(id, _)| id)),
                    &record.name_zh,
                    &record.name_en,
                )
            {
                let (field, value) = if record.name_zh.trim().is_empty() {
                    ("name_zh", &mut record.name_zh)
                } else {
                    ("name_en", &mut record.name_en)
                };
                *value = title.into();
                decisions.push(Decision::rank(
                    format!("textbook.{}.{field}", record.unit_id),
                    Catalog::Textbook,
                    vec![Candidate::new(title, title, 100)],
                    "乐学同教材、单元和课时的双语课名",
                ));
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
