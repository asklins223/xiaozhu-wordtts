use std::collections::BTreeMap;

use wordtts_protocol::{
    Job, PaperConfig, PaperPracticeTemplates, PaperSection, PaperTemplate, PaperTemplateCatalog,
    ReviewGroup, lexue_label_key,
};

use crate::source::paper_template_section;

pub(crate) fn review_practice_templates(
    job: &Job,
    catalog: &PaperTemplateCatalog,
    config: &PaperConfig,
) -> BTreeMap<String, PaperPracticeTemplates> {
    let Some(review) = &job.manuscript.review else {
        return BTreeMap::new();
    };
    job.manuscript
        .paper_practice_sections()
        .into_iter()
        .filter_map(|section| {
            let group = super::super::plan::group_at_path(&review.groups, &section.group_path)?;
            Some((section.id, choices(catalog, config, group)))
        })
        .collect()
}

pub(super) fn choices(
    catalog: &PaperTemplateCatalog,
    config: &PaperConfig,
    group: &ReviewGroup,
) -> PaperPracticeTemplates {
    let required = group
        .paper_section
        .or_else(|| paper_template_section(&group.title));
    let mut matching = Vec::new();
    let mut unverified = Vec::new();
    for template in catalog.templates_for(config) {
        match (required, template_section(template)) {
            (Some(required), Some(section)) if required == section => {
                matching.push(template.choice.clone());
            }
            (Some(_), Some(_)) => {}
            _ => unverified.push(template.choice.clone()),
        }
    }
    let recommended = match matching.as_slice() {
        [choice] => Some(choice.clone()),
        _ => None,
    };
    matching.extend(unverified);
    PaperPracticeTemplates {
        choices: matching,
        recommended,
    }
}

pub(super) fn template_section(template: &PaperTemplate) -> Option<PaperSection> {
    fn from_label(label: &str) -> Option<PaperSection> {
        let label = lexue_label_key(label);
        let label = label.strip_suffix("专项").unwrap_or(&label);
        paper_template_section(label)
    }
    if let [kind] = template.question_types.as_slice()
        && let Some(section) = from_label(&kind.label)
    {
        return Some(section);
    }
    from_label(&template.choice.label)
}
