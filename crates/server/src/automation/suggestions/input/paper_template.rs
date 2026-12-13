use std::collections::BTreeSet;

use wordtts_protocol::{
    Job, PaperCategory, PaperChoice, PaperConfig, PaperEntryMode, PaperSection, PaperTemplate,
    PaperTemplateCatalog, PaperTemplateReview, lexue_label_key,
};

use super::{Answer, Assessment, Candidate, Catalog, Decider, Decision, Input, Task};
use crate::automation::{paper_fields, question_groups};
use crate::source::{paper_template_section, retelling_has_reading_stage};
use crate::system_input::paper_options::{
    TemplateFit, paper_sections, review_practice_templates, template_fit,
};

pub(super) struct TemplateChoices<'a> {
    pub(super) choices: Vec<&'a PaperChoice>,
    pub(super) outcome: TemplateMatch<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum TemplateMatch<'a> {
    Verified(&'a PaperChoice),
    Review(&'static str),
    Ambiguous,
    Missing,
}

pub(super) fn for_manuscript<'a>(
    job: &Job,
    catalog: &'a PaperTemplateCatalog,
    config: &PaperConfig,
) -> TemplateChoices<'a> {
    let required = paper_sections(job);
    let declarations = declarations(job);
    let scoped = catalog.templates_in_scope(config);
    let mut matching = Vec::new();
    let mut unverified = Vec::new();
    for template in scoped.iter().copied() {
        match template_fit(required.as_deref(), template) {
            TemplateFit::Matching => matching.push(template),
            TemplateFit::Unverified => unverified.push(&template.choice),
            TemplateFit::Mismatch => {}
        }
    }
    let choices: Vec<_> = matching.iter().map(|template| &template.choice).collect();
    if let [name] = declarations.as_slice()
        && !scoped
            .iter()
            .any(|item| lexue_label_key(&item.choice.label) == *name)
    {
        return TemplateChoices {
            choices,
            outcome: TemplateMatch::Missing,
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
        };
    }
    let nominated = match declarations.as_slice() {
        [] => match choices.as_slice() {
            [item] => Some(*item),
            _ => match named_edition(job, &choices).and_then(|choice| {
                if choice.is_some() {
                    Ok(choice)
                } else {
                    match_format(job, config, &matching, !unverified.is_empty())
                }
            }) {
                Ok(choice) => choice,
                Err(reason) => {
                    return TemplateChoices {
                        choices,
                        outcome: TemplateMatch::Review(reason),
                    };
                }
            },
        },
        [name] => choices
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
        None => TemplateMatch::Ambiguous,
    };
    TemplateChoices { choices, outcome }
}

pub(in crate::automation) fn review(
    job: &Job,
    catalog: &PaperTemplateCatalog,
    config: &PaperConfig,
    decider: Option<&dyn Decider>,
) -> (PaperTemplateReview, Option<Decision>) {
    if !config.entry_mode.is_whole() {
        return (
            PaperTemplateReview {
                catalog_synced_at: catalog.synced_at,
                choices: Vec::new(),
                matching: Vec::new(),
                recommended: None,
                sections: review_practice_templates(job, catalog, config),
            },
            None,
        );
    }
    let selection = for_manuscript(job, catalog, config);
    let assessment = matches!(selection.outcome, TemplateMatch::Ambiguous)
        .then(|| assess_ambiguity(job, config, &selection.choices, decider))
        .flatten();
    let recommended = match selection.outcome {
        TemplateMatch::Verified(choice) => Some(choice),
        TemplateMatch::Ambiguous => assessed_choice(assessment.as_ref(), &selection.choices),
        _ => None,
    };
    let required = paper_sections(job);
    let mut matching = Vec::new();
    let mut unverified = Vec::new();
    for template in catalog.templates_for(config) {
        match template_fit(required.as_deref(), template) {
            TemplateFit::Matching => matching.push(template.choice.clone()),
            TemplateFit::Unverified => unverified.push(template.choice.clone()),
            TemplateFit::Mismatch => {}
        }
    }
    let choices = matching
        .iter()
        .cloned()
        .chain(unverified)
        .collect::<Vec<_>>();
    let recommended = recommended
        .filter(|choice| matching.contains(choice))
        .cloned();
    let decision = assessment.map(|assessment| {
        decision(
            &selection.choices,
            recommended.as_ref().map(|choice| choice.id.as_str()),
            "有多套模板适用，请核对试卷模板",
            Some(assessment),
        )
    });
    (
        PaperTemplateReview {
            catalog_synced_at: catalog.synced_at,
            recommended,
            choices,
            matching,
            sections: Default::default(),
        },
        decision,
    )
}

pub(super) fn fill_practice_templates(
    job: &Job,
    catalog: &PaperTemplateCatalog,
    config: &mut PaperConfig,
) -> (Option<String>, bool) {
    let choices = review_practice_templates(job, catalog, config);
    let PaperEntryMode::BySection { templates, .. } = &mut config.entry_mode else {
        return (None, false);
    };
    let sections = job.manuscript.paper_practice_sections();
    if sections.is_empty() {
        return (Some("此文稿没有可拆分的套卷大题".into()), false);
    }
    let mut waiting = None;
    let mut refresh = false;
    for section in sections {
        let available = choices.get(&section.id);
        if let Some(current) = templates.get(&section.id) {
            if available.is_some_and(|available| available.choices.contains(current)) {
                continue;
            }
        } else if let Some(choice) = available.and_then(|available| available.recommended.clone()) {
            templates.insert(section.id, choice);
            continue;
        }
        refresh |= available.is_none_or(|available| available.choices.is_empty());
        waiting.get_or_insert_with(|| format!("请选择「{}」的专项模板", section.title));
    }
    (waiting, refresh)
}

pub(super) fn assess_ambiguity(
    job: &Job,
    config: &PaperConfig,
    candidates: &[&PaperChoice],
    decider: Option<&dyn Decider>,
) -> Option<Assessment> {
    let sections = question_groups(job)
        .map(|group| group.title.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(12)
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
    Assessment::evaluate(
        Input::new(
            Task::PaperTemplate,
            &evidence,
            candidates
                .iter()
                .map(|choice| (choice.id.as_str(), choice.label.as_str())),
        ),
        decider,
    )
}

pub(super) fn assessed_choice<'a>(
    assessment: Option<&Assessment>,
    choices: &[&'a PaperChoice],
) -> Option<&'a PaperChoice> {
    match assessment.and_then(Assessment::answer) {
        Some(Answer::Selected { index, .. }) => choices.get(index).copied(),
        _ => None,
    }
}

pub(super) fn decision(
    choices: &[&PaperChoice],
    selected: Option<&str>,
    reason: &str,
    assessment: Option<Assessment>,
) -> Decision {
    let mut decision = Decision::rank(
        "paper.template".into(),
        Catalog::Paper,
        choices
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
        reason,
    );
    decision.record_assessment(assessment);
    decision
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

fn named_edition<'a>(
    job: &Job,
    choices: &[&'a PaperChoice],
) -> Result<Option<&'a PaperChoice>, &'static str> {
    const EDITIONS: [&str; 5] = ["人教", "外研", "沪教", "译林", "仁爱"];
    let mut editions = EDITIONS.into_iter().filter(|edition| {
        job.manuscript.filename.contains(edition)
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
    let mut matches = choices
        .iter()
        .copied()
        .filter(|choice| choice.label.contains(edition));
    let choice = matches.next();
    Ok(choice.filter(|_| matches.next().is_none()))
}

fn match_format<'a>(
    job: &Job,
    config: &PaperConfig,
    choices: &[&'a PaperTemplate],
    has_unverified: bool,
) -> Result<Option<&'a PaperChoice>, &'static str> {
    let new_format = |label: &str| {
        let label = lexue_label_key(label);
        label.contains("新题型") || label.ends_with("(新)") || label.ends_with("-新")
    };
    let (newer, older): (Vec<_>, Vec<_>) = choices
        .iter()
        .copied()
        .partition(|template| new_format(&template.choice.label));
    if newer.is_empty() || older.is_empty() {
        return Ok(None);
    }
    let title = job.manuscript.title.as_str();
    let filename = job.manuscript.filename.as_str();
    let older_marked = [title, filename]
        .into_iter()
        .chain(paper_fields(job, &["题型版本"]))
        .map(|text| lexue_label_key(text.trim_end_matches(".docx")))
        .any(|text| {
            text.contains("旧题型")
                || text.contains("旧版")
                || text.ends_with("(旧)")
                || text.ends_with("-旧")
        });
    if let [new] = newer.as_slice() {
        if !older_marked
            && (filename.contains("新题型") || (!title.contains("模板") && new_format(title)))
        {
            return Ok(Some(&new.choice));
        }
        // 乐学佛山新版的转述题有单独的阅图页，可在播放原文前播放图片音频。
        if let [old] = older.as_slice()
            && !older_marked
            && !has_unverified
            && config.category == PaperCategory::ListeningExam
            && config.province_id == "440000"
            && config.city_id == "440600"
            && retelling_type(new).as_deref() == Some("信息转述及询问-新")
            && retelling_type(old).as_deref() == Some("信息转述及询问")
            && has_retelling_reading_stages(job)
        {
            return Ok(Some(&new.choice));
        }
    }
    Err("新旧模板均符合题型，请核对后选择试卷模板")
}

fn retelling_type(template: &PaperTemplate) -> Option<String> {
    let mut types = template.question_types.iter().filter(|question| {
        paper_template_section(&question.label) == Some(PaperSection::InfoRetellingAsk)
    });
    let question = types.next()?;
    types
        .next()
        .is_none()
        .then(|| lexue_label_key(&question.label))
}

fn has_retelling_reading_stages(job: &Job) -> bool {
    let mut groups = question_groups(job)
        .filter(|group| {
            group
                .paper_section
                .or_else(|| paper_template_section(&group.title))
                == Some(PaperSection::InfoRetellingAsk)
        })
        .peekable();
    groups.peek().is_some()
        && groups.all(|group| {
            let mut entries = group
                .groups
                .iter()
                .filter(|section| section.title == "信息转述")
                .flat_map(|section| &section.entries);
            matches!((entries.next(), entries.next()), (Some(entry), None)
                if retelling_has_reading_stage(&job.manuscript, entry))
        })
}
