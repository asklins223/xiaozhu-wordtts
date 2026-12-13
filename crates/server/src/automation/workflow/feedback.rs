use wordtts_protocol::{EntryKind, Job, SystemInputConfig, Voice};

use super::{Journal, catalog, record_decisions, review};
use crate::automation::suggestions;
use crate::error::ServiceError;
use crate::store::Store;
use crate::system_input::paper_options;

pub(super) fn record_manual_paper_evidence(
    store: &Store,
    job: &Job,
    journal: &mut Journal,
    field: &str,
    config: &SystemInputConfig,
    context: Option<String>,
) {
    let SystemInputConfig::Paper(paper) = config else {
        return;
    };
    let field = match field {
        "paper:category" => "paper.category",
        "paper:type" => "paper.type",
        _ => field,
    };
    if journal.has_model_input(job.version, field) {
        return;
    }
    if matches!(field, "paper.category" | "paper.type") {
        let decision = (|| -> Result<_, ServiceError> {
            let mut source = job.clone();
            store.restore_review_paragraphs(&mut source)?;
            let options = paper_options::options().map_err(ServiceError::internal)?;
            Ok(suggestions::input::manual_paper_metadata(
                &source, paper, field, options,
            ))
        })();
        match decision {
            Ok(decision) => record(job, journal, field, context, decision),
            Err(error) => eprintln!("无法采集手选试卷字段的证据：{error}"),
        }
        return;
    }
    let mut paper = paper.clone();
    match field {
        "paper.city" => {
            paper.city_id.clear();
            paper.city_label.clear();
            paper.district_ids.clear();
            paper.district_labels.clear();
        }
        "paper.grade" => {
            paper.grade_id.clear();
            paper.grade_label.clear();
        }
        "paper.template" => paper.clear_template(),
        _ => return,
    }
    let input = catalog::suggest(
        store,
        job,
        EntryKind::Paper,
        Some(SystemInputConfig::Paper(paper)),
        true,
        None,
    );
    match input {
        Ok(input) => record(job, journal, field, context, input.decisions),
        Err(error) => eprintln!("无法采集手选试卷字段的证据：{error}"),
    }
}

pub(super) fn record_manual_voice_evidence(
    store: &Store,
    job: &Job,
    journal: &mut Journal,
    field: &str,
    voices: &[Voice],
    context: String,
) {
    let Some(role) = field.strip_prefix("role.") else {
        return;
    };
    if journal.has_model_input(job.version, field) {
        return;
    }
    let decisions = (|| -> Result<_, ServiceError> {
        let mut job = job.clone();
        store.restore_review_paragraphs(&mut job)?;
        crate::source::speakers::populate(&mut job.manuscript);
        let mut settings = journal
            .state
            .voice_draft
            .as_ref()
            .filter(|draft| draft.job_version == job.version)
            .map_or_else(|| job.settings.clone(), |draft| draft.settings.clone());
        settings.role_voices.remove(role);
        suggestions::voice::suggest(
            &job.manuscript,
            &mut review::voice_request(&job, settings),
            voices,
            None,
        )
    })();
    match decisions {
        Ok(decisions) => record(job, journal, field, Some(context), decisions),
        Err(error) => eprintln!("无法采集手选角色音色的证据：{error}"),
    }
}

fn record(
    job: &Job,
    journal: &mut Journal,
    field: &str,
    context: Option<String>,
    decisions: impl IntoIterator<Item = suggestions::Decision>,
) {
    if let Some(mut decision) = decisions
        .into_iter()
        .find(|decision| decision.field == field && decision.model_input.is_some())
    {
        decision.applied = false;
        record_decisions(journal, job, [decision], context);
    }
}
