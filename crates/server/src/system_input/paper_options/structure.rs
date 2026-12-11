use wordtts_protocol::{Job, PaperCategory, PaperSection, PaperTemplate, ReviewKind};

use crate::source::paper_template_section;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum TemplateFit {
    Matching,
    Unverified,
    Mismatch,
}

pub(crate) fn paper_sections(job: &Job) -> Option<Vec<Vec<PaperSection>>> {
    let review = job.manuscript.review.as_ref()?;
    if review.paper_input_issue().is_some() {
        return None;
    }
    let suites = review
        .groups
        .iter()
        .filter(|suite| !suite.groups.is_empty())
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

pub(crate) fn template_fit(
    required: Option<&[Vec<PaperSection>]>,
    template: &PaperTemplate,
) -> TemplateFit {
    let available = match template.category {
        PaperCategory::QuestionPractice => {
            super::practice::template_section(template).map(|section| vec![section])
        }
        PaperCategory::ListeningExam if template.question_types.is_empty() => None,
        PaperCategory::ListeningExam => template
            .question_types
            .iter()
            .map(|question| paper_template_section(&question.label))
            .collect(),
    };
    let (Some(required), Some(available)) = (required, available) else {
        return TemplateFit::Unverified;
    };
    if required.iter().all(|suite| {
        suite.iter().all(|section| available.contains(section))
            && available.iter().all(|section| suite.contains(section))
    }) {
        TemplateFit::Matching
    } else {
        TemplateFit::Mismatch
    }
}
