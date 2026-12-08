use std::collections::BTreeSet;

use wordtts_protocol::{
    Job, PaperCategory, PaperChoice, PaperConfig, PaperSection, PaperTemplate,
    PaperTemplateCatalog, PaperTemplateReview, ReviewKind, lexue_label_key,
};

use super::{Answer, Decider, Task};
use crate::error::ServiceError;
use crate::source::paper_template_section;

pub(super) struct TemplateChoices<'a> {
    pub(super) choices: Vec<&'a PaperChoice>,
    pub(super) outcome: TemplateMatch<'a>,
    pub(super) confirmed_structure: bool,
}

#[derive(Clone, Copy)]
pub(super) enum TemplateMatch<'a> {
    Verified(&'a PaperChoice),
    Review(&'static str),
    Missing,
}

pub(super) fn for_manuscript<'a>(
    job: &Job,
    catalog: &'a PaperTemplateCatalog,
    config: &PaperConfig,
) -> TemplateChoices<'a> {
    let required = sections(job);
    let declarations = declarations(job);
    let scoped = catalog.templates_in_scope(config);
    let mut matching = Vec::new();
    let mut unverified = Vec::new();
    for template in &scoped {
        match (required.as_ref(), supported_sections(template)) {
            (Some(required), Some(supported)) => {
                if required
                    .iter()
                    .all(|suite| same_sections(suite, &supported))
                {
                    matching.push(&template.choice);
                }
            }
            _ => unverified.push(&template.choice),
        }
    }
    if let [name] = declarations.as_slice()
        && !scoped
            .iter()
            .any(|item| lexue_label_key(&item.choice.label) == *name)
    {
        return TemplateChoices {
            choices: matching,
            outcome: TemplateMatch::Missing,
            confirmed_structure: true,
        };
    }
    if matching.is_empty() {
        return TemplateChoices {
            outcome: if unverified.is_empty() {
                TemplateMatch::Missing
            } else {
                TemplateMatch::Review("请确认试卷模板，当前题型信息不足")
            },
            choices: unverified,
            confirmed_structure: false,
        };
    }
    let nominated = match declarations.as_slice() {
        [] => match matching.as_slice() {
            [item] => Some(*item),
            _ => None,
        },
        [name] => matching
            .iter()
            .copied()
            .find(|item| lexue_label_key(&item.label) == *name),
        _ => None,
    };
    let outcome = match nominated {
        Some(choice) if catalog.choices_for(config).any(|item| item == choice) => {
            TemplateMatch::Verified(choice)
        }
        Some(_) => TemplateMatch::Review("乐学有同名模板，请核对后选择"),
        None if !declarations.is_empty() => TemplateMatch::Review("请核对文稿中的模板名称和题型"),
        None => TemplateMatch::Review("有多套模板适用，请选择试卷模板"),
    };
    TemplateChoices {
        choices: matching,
        outcome,
        confirmed_structure: true,
    }
}

pub(in crate::automation) fn review(
    job: &Job,
    catalog: &PaperTemplateCatalog,
    config: &PaperConfig,
    decider: Option<&dyn Decider>,
) -> Result<PaperTemplateReview, ServiceError> {
    let selection = for_manuscript(job, catalog, config);
    let recommended = match selection.outcome {
        TemplateMatch::Verified(choice) => Some(choice.clone()),
        TemplateMatch::Review(_) if selection.confirmed_structure => {
            resolve_ambiguous(job, config, &selection.choices, decider)?.cloned()
        }
        _ => None,
    };
    Ok(PaperTemplateReview {
        catalog_synced_at: catalog.synced_at,
        matching: if selection.confirmed_structure {
            selection.choices.into_iter().cloned().collect()
        } else {
            Vec::new()
        },
        recommended,
    })
}

pub(super) fn resolve_ambiguous<'a>(
    job: &Job,
    config: &PaperConfig,
    candidates: &[&'a PaperChoice],
    decider: Option<&dyn Decider>,
) -> Result<Option<&'a PaperChoice>, ServiceError> {
    let Some(decider) = decider.filter(|_| (2..=8).contains(&candidates.len())) else {
        return Ok(None);
    };
    let labels = candidates
        .iter()
        .map(|choice| choice.label.as_str())
        .collect::<Vec<_>>();
    let sections = job
        .manuscript
        .review
        .iter()
        .flat_map(|review| &review.groups)
        .flat_map(|suite| &suite.groups)
        .filter(|group| group.counts(ReviewKind::Paper).entries > 0)
        .map(|group| group.title.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let evidence = format!(
        "文稿标题：{}；文件名：{}；地区：{} {}；年级：{} {}；识别题型：{}",
        job.manuscript.title,
        job.manuscript.filename,
        config.province_label,
        config.city_label,
        config.stage_label,
        config.grade_label,
        sections
    );
    match decider.choose(Task::PaperTemplate, &evidence, &labels, false) {
        Ok(Answer::Option(index)) => Ok(candidates.get(index).copied()),
        Ok(Answer::Unsure | Answer::Sync) => Ok(None),
        Err(error) => {
            eprintln!("本机模型未能选择乐学模板，保留模板候选：{error}");
            Ok(None)
        }
    }
}

fn declarations(job: &Job) -> Vec<String> {
    job.manuscript
        .review
        .iter()
        .flat_map(|review| &review.paragraphs)
        .flat_map(|paragraph| paragraph.text.lines())
        .filter_map(|line| {
            let (field, value) = line.split_once(['：', ':'])?;
            let value = lexue_label_key(value);
            (matches!(field.trim(), "试卷模板" | "题型模板" | "录入模板") && !value.is_empty())
                .then_some(value)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn sections(job: &Job) -> Option<Vec<Vec<PaperSection>>> {
    let review = job.manuscript.review.as_ref()?;
    let suites = review
        .groups
        .iter()
        .map(|suite| {
            suite
                .groups
                .iter()
                .filter(|group| group.counts(ReviewKind::Paper).entries > 0)
                .map(|group| {
                    group
                        .paper_section
                        .or_else(|| paper_template_section(&group.title))
                        .filter(|section| *section != PaperSection::Other)
                })
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    let suites: Vec<_> = suites
        .into_iter()
        .filter(|suite| !suite.is_empty())
        .collect();
    (!suites.is_empty()).then_some(suites)
}

fn supported_sections(template: &PaperTemplate) -> Option<Vec<PaperSection>> {
    match template.category {
        PaperCategory::QuestionPractice => {
            Some(vec![paper_template_section(&template.choice.label)?])
        }
        PaperCategory::ListeningExam if template.question_types.is_empty() => None,
        PaperCategory::ListeningExam => template
            .question_types
            .iter()
            .map(|question| paper_template_section(&question.label))
            .collect(),
    }
}

fn same_sections(required: &[PaperSection], available: &[PaperSection]) -> bool {
    required.iter().all(|section| available.contains(section))
        && available.iter().all(|section| required.contains(section))
}
