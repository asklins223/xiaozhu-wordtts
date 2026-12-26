use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::json;
use uuid::Uuid;
use wordtts_protocol::{
    AutomationBlocker, AutomationDraftRequest, AutomationGoal, AutomationPhase, AutomationRun,
    AutomationRunRequest, AutomationState, AutomationStatus, AutomationStopRequest,
    AutomationVoiceChoiceRequest, EntryKind, EntryLookup, InputRunStatus, Job, Stage,
    SystemInputConfig, SystemInputRequest, SystemInputState,
};

use crate::error::{ErrorKind, ServiceError};
use crate::store::Store;
use crate::{ApiResult, StateData, blocking, jobs, system_input};

use super::{local_model, suggestions};
pub(crate) use journal::PageCache;
use journal::{Action, Checkpoint, Journal};

mod catalog;
mod feedback;
mod journal;
mod plan;
mod review;

pub(crate) fn routes() -> Router<StateData> {
    Router::new()
        .route("/jobs/{id}/workflow", get(status))
        .route("/jobs/{id}/workflow/run", post(start))
        .route("/jobs/{id}/workflow/stop", post(stop))
        .route("/jobs/{id}/workflow/draft", put(draft).patch(draft))
        .route("/jobs/{id}/workflow/plan", post(plan::preview))
        .route("/jobs/{id}/workflow/speech-check", post(plan::check))
        .route(
            "/jobs/{id}/workflow/paper-templates",
            post(paper_template_review),
        )
        .route("/jobs/{id}/workflow/voice-choice", post(voice_choice))
        .merge(review::routes())
}

async fn paper_template_review(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<wordtts_protocol::PaperTemplateReviewRequest>,
) -> ApiResult<Json<Option<wordtts_protocol::PaperTemplateReview>>> {
    blocking(move || {
        let mut job = state.store.read(id)?;
        if job.version != request.expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        if suggestions::input::kind(&job) != Some(EntryKind::Paper) {
            return Err(ServiceError::invalid("当前文稿不是试卷"));
        }
        let templates =
            system_input::paper_catalog::load(&state.store).map_err(ServiceError::internal)?;
        if templates.is_some() {
            state.store.restore_review_paragraphs(&mut job)?;
        }
        let decider = local_model::DecisionModel::available(&state.store);
        let Some(templates) = templates else {
            return Ok(Json(None));
        };
        let (review, decision) = suggestions::input::paper_template::review(
            &job,
            &templates,
            &request.config,
            decider
                .as_ref()
                .map(|model| model as &dyn suggestions::Decider),
        );
        drop(decider);
        if let Some(mut decision) = decision {
            let _guard = state.store.workflow_lock(id);
            if state.store.status(id)?.0.version != job.version {
                return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
            }
            let mut journal = load(&state.store, id)?;
            if !journal
                .state
                .run
                .as_ref()
                .is_some_and(|run| run.status.is_active())
            {
                decision.applied = false;
                let reference = catalog_context(&state.store, id, Some(EntryKind::Paper))
                    .map_err(ServiceError::internal)?;
                if record_decisions(&mut journal, &job, [decision], reference) {
                    save(&state.store, id, &mut journal)?;
                }
            }
        }
        Ok(Json(Some(review)))
    })
    .await
}

async fn status(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || plan::status(&state.store, id).map(Json)).await
}

fn journal_read_error(error: anyhow::Error) -> ServiceError {
    let mut failure = ServiceError::internal(error);
    failure.message =
        "无法读取自动执行记录。请检查记录版本，或从备份恢复完整任务目录后重试。".into();
    failure
}

fn read_state(store: &Store, id: Uuid) -> Result<AutomationState, ServiceError> {
    Journal::summary(store, id)
        .map(|(state, _)| state)
        .map_err(journal_read_error)
}

fn load(store: &Store, id: Uuid) -> Result<Journal, ServiceError> {
    Journal::load(store, id).map_err(journal_read_error)
}

const MAX_WORKFLOW_CACHE: usize = 64;

pub(super) fn cache_workflow_state(store: &Store, id: Uuid, state: AutomationState) {
    let mut cache = store
        .workflow_cache
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !cache.contains_key(&id) {
        while cache.len() >= MAX_WORKFLOW_CACHE {
            let Some(evict) = cache
                .iter()
                .find(|(_, entry)| !entry.run.as_ref().is_some_and(|run| run.status.is_active()))
                .map(|(job_id, _)| *job_id)
            else {
                break;
            };
            cache.remove(&evict);
        }
    }
    cache.insert(id, state);
}

fn save(store: &Store, id: Uuid, journal: &mut Journal) -> Result<(), ServiceError> {
    journal.save(store, id).map_err(ServiceError::internal)?;
    cache_workflow_state(store, id, journal.state.clone());
    Ok(())
}

async fn start(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationRunRequest>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        let (response, plan) = {
            let _lock = state.store.workflow_lock(id);
            let job = state.store.read(id)?;
            let mut journal = load(&state.store, id)?;
            if journal.repeated(request.id, "start", &request)? {
                if journal.current(request.id).is_none() {
                    journal.state.run = Some(
                        journal
                            .result(request.id)
                            .cloned()
                            .ok_or_else(|| ServiceError::conflict("找不到该次运行，请刷新"))?,
                    );
                }
                return Ok(Json(journal.state));
            }
            if journal
                .state
                .run
                .as_ref()
                .is_some_and(|r| r.status.is_active())
            {
                return Err(ServiceError::conflict("当前任务正在自动执行"));
            }
            drop(_lock);
            let plan = plan::build(&state, &job, &journal, &request)?;
            let real_submit = !plan.scheduled.is_empty()
                || request.goal == AutomationGoal::Platform
                    && (plan.receipts.is_empty() || plan.receipts.iter().any(Option::is_none));
            if request
                .plan_id
                .as_ref()
                .is_some_and(|hash| hash != &plan.plan_id)
                || request.plan_id.is_none()
                    && (!plan.blocked() && real_submit
                        || request.submission
                            == wordtts_protocol::SubmissionPolicy::SubmitVerifiedPlan)
            {
                return Err(ServiceError::conflict(
                    "执行范围已变化或尚未预检，请查看最新执行计划",
                ));
            }
            let source = state.store.source_path(id, job.manuscript.format);
            let source_sha256 =
                crate::speech::sha256_file(&source).map_err(ServiceError::internal)?;
            let input = system_input::load(&state.store, id).map_err(ServiceError::internal)?;
            journal::retain_audio(&state.store, &job).map_err(ServiceError::internal)?;
            let _lock = state.store.workflow_lock(id);
            plan::unchanged(&state.store, id, job.version, journal.state.seq)?;
            let context = journal::context(&state.store, id, &journal.state.draft)
                .map_err(ServiceError::internal)?;
            let resumed_from = journal.state.run.as_ref().map(|run| run.id);
            journal.state.run = Some(AutomationRun {
                id: request.id,
                goal: request.goal,
                status: AutomationStatus::Running,
                phase: AutomationPhase::Preparing,
                message: None,
                blocker: None,
                finished_job_version: None,
                finished_input_version: None,
            });
            journal.record(
                request.id,
                &job,
                Action::Started {
                    plan_id: plan.plan_id.clone(),
                    submission: request.submission,
                    intent: request.generation.intent,
                    goal: request.goal,
                    resumed_from,
                    source_sha256,
                    context,
                    selection: request.generation.segments.clone(),
                    voice_settings: plan.settings.clone(),
                    checkpoint: Checkpoint::new(&job, input.as_ref()),
                },
            );
            save(&state.store, id, &mut journal)?;
            (journal.state, plan)
        };
        tokio::task::spawn_blocking(move || run(&state, id, request, plan));
        Ok(Json(response))
    })
    .await
}

async fn stop(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationStopRequest>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        let store = &state.store;
        let _lock = store.workflow_lock(id);
        let mut journal = load(store, id)?;
        let run = journal
            .state
            .run
            .as_mut()
            .filter(|run| run.id == request.run_id)
            .ok_or_else(|| ServiceError::conflict("自动执行已切换，请刷新后继续"))?;
        if !run.status.is_active() {
            return Ok(Json(journal.state));
        }
        let job = store.read(id)?;
        if run.status == AutomationStatus::Running {
            run.status = AutomationStatus::Stopping;
            let phase = run.phase;
            let input = system_input::load(store, id).map_err(ServiceError::internal)?;
            journal.record(
                Uuid::new_v4(),
                &job,
                Action::StopRequested {
                    phase,
                    checkpoint: Checkpoint::new(&job, input.as_ref()),
                },
            );
            save(store, id, &mut journal)?;
        }
        if job.stage == Stage::Generating {
            let (progress, _) = store.status(id)?;
            if progress.stage == Stage::Generating
                && let Err(error) = jobs::stop(store, id, progress.version)
                && !matches!(error.kind, ErrorKind::Conflict)
            {
                return Err(error);
            }
        }
        if let Some(input) = system_input::load(store, id).map_err(ServiceError::internal)?
            && input.status == InputRunStatus::Running
            && let Err(error) = system_input::cancel(store, id, input.version)
            && !matches!(error.kind, ErrorKind::Conflict)
        {
            return Err(error);
        }
        Ok(Json(journal.state))
    })
    .await
}

async fn draft(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationDraftRequest>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        let store = &state.store;
        let _lock = manual(store, id)?;
        let job = store.read(id)?;
        let matches_kind = matches!(
            (&request.config, suggestions::input::kind(&job)),
            (SystemInputConfig::Textbook(_), Some(EntryKind::Textbook))
                | (SystemInputConfig::Paper(_), Some(EntryKind::Paper))
        );
        if !matches_kind || request.field.is_empty() || request.field.len() > 256 {
            return Err(ServiceError::invalid("录入草稿与当前文稿不一致"));
        }
        let mut journal = load(store, id)?;
        if !journal.repeated(request.id, "draft", &request)? {
            if request.expected_revision != journal.state.draft_revision {
                return Err(ServiceError::conflict(format!(
                    "录入草稿已更新到第 {} 版。当前修改已保留，请刷新后核对差异",
                    journal.state.draft_revision
                )));
            }
            journal.state.draft_revision += 1;
            let before = journal
                .state
                .draft
                .as_ref()
                .map(|value| journal::context(store, id, value))
                .transpose()
                .map_err(ServiceError::internal)?;
            let after =
                journal::context(store, id, &request.config).map_err(ServiceError::internal)?;
            let catalog = catalog_context(store, id, suggestions::input::kind(&job))
                .map_err(ServiceError::internal)?;
            feedback::record_manual_paper_evidence(
                store,
                &job,
                &mut journal,
                &request.field,
                &request.config,
                catalog.clone(),
            );
            let feedback = journal.input_feedback(job.version, &request.field, &request.config);
            let shown_templates = if request.field == "paper.template"
                && let SystemInputConfig::Paper(paper) = &request.config
                && request.shown_templates.iter().any(|choice| {
                    choice.id == paper.template_id && choice.label == paper.template_name
                }) {
                request.shown_templates
            } else {
                Vec::new()
            };
            if request.field == "paper:category" {
                journal.state.paper_category_confirmed = true;
            }
            journal.state.draft = Some(request.config);
            plan::recheck_input(store, &job, &mut journal)?;
            journal.record(
                request.id,
                &job,
                Action::ManualChoice {
                    field: request.field,
                    before,
                    after,
                    catalog,
                    feedback,
                    shown_templates,
                },
            );
            save(store, id, &mut journal)?;
        }
        Ok(Json(journal.state))
    })
    .await
}

async fn voice_choice(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationVoiceChoiceRequest>,
) -> ApiResult<Json<()>> {
    blocking(move || {
        let store = &state.store;
        let _lock = manual(store, id)?;
        let job = store.read(id)?;
        if request.field.len() > 256
            || (!request.field.starts_with("role.") && !request.field.starts_with("voice."))
            || [&request.before, &request.after]
                .into_iter()
                .flatten()
                .any(|voice| wordtts_protocol::xunfei_common_id(voice).is_none())
        {
            return Err(ServiceError::invalid("音色选择与当前任务不一致"));
        }
        let mut journal = load(store, id)?;
        if !journal.repeated(request.id, "voice", &request)? {
            let before =
                journal::context(store, id, &request.before).map_err(ServiceError::internal)?;
            let after =
                journal::context(store, id, &request.after).map_err(ServiceError::internal)?;
            let voices = state.voices.read().unwrap().clone();
            let catalog = voice_context(store, id, &voices).map_err(ServiceError::internal)?;
            if request.after.is_some() {
                feedback::record_manual_voice_evidence(
                    store,
                    &job,
                    &mut journal,
                    &request.field,
                    &voices,
                    catalog.clone(),
                );
            }
            if journal
                .state
                .voice_draft
                .as_ref()
                .is_none_or(|d| d.job_version != job.version)
            {
                journal.state.voice_draft = Some(wordtts_protocol::AutomationVoiceDraft {
                    job_version: job.version,
                    settings: job.settings.clone(),
                });
            }
            if let Some(draft) = &mut journal.state.voice_draft {
                if let Some(role) = request.field.strip_prefix("role.") {
                    if let Some(voice) = &request.after {
                        draft
                            .settings
                            .role_voices
                            .insert(role.to_owned(), voice.clone());
                    } else {
                        draft.settings.role_voices.remove(role);
                    }
                } else if let Some(label) = request.field.strip_prefix("voice.")
                    && let Some(slot) = wordtts_protocol::VoiceSlot::ALL
                        .into_iter()
                        .find(|slot| slot.label() == label)
                {
                    draft.settings.set_voice(slot, request.after.clone());
                }
            }
            let feedback = vec![journal.feedback(
                job.version,
                request.field.clone(),
                request.before,
                request.after,
                true,
            )];
            journal.record(
                request.id,
                &job,
                Action::ManualChoice {
                    field: request.field,
                    before: Some(before),
                    after,
                    catalog: Some(catalog),
                    feedback,
                    shown_templates: Vec::new(),
                },
            );
            plan::recheck_voice(&state, &job, &mut journal)?;
            save(store, id, &mut journal)?;
        }
        Ok(Json(()))
    })
    .await
}

pub(crate) fn manual(
    store: &Store,
    id: Uuid,
) -> Result<crate::store::WorkflowGuard<'_>, ServiceError> {
    let lock = store.workflow_lock(id);
    if read_state(store, id)?
        .run
        .as_ref()
        .is_some_and(|run| run.status.is_active())
    {
        return Err(ServiceError::conflict("请先停止自动执行，再手动修改此任务"));
    }
    Ok(lock)
}

pub(crate) fn record_title_suggestion(
    store: &Store,
    id: Uuid,
    request: &wordtts_protocol::TextbookTitleRequest,
    suggestion: &wordtts_protocol::TextbookTitleSuggestion,
    model_sha256: Option<String>,
) -> Result<(), ServiceError> {
    let _guard = manual(store, id)?;
    let job = store.read(id)?;
    if job.version != request.expected_version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    let mut journal = load(store, id)?;
    let context = journal::context(store, id, request).map_err(ServiceError::internal)?;
    let decision =
        suggestions::Decision::title(&request.unit_id, suggestion, context, model_sha256);
    if record_decisions(&mut journal, &job, [decision], None) {
        save(store, id, &mut journal)?;
    }
    Ok(())
}

pub(crate) fn record_voice(
    store: &Store,
    before: &Job,
    after: &Job,
    voices: &[wordtts_protocol::Voice],
    field: Option<String>,
) -> Result<(), ServiceError> {
    if before.settings == after.settings && field.is_none() {
        return Ok(());
    }
    let id = after.id;
    let mut journal = load(store, id)?;
    let before = journal::context(store, id, &before.settings).map_err(ServiceError::internal)?;
    let next = journal::context(store, id, &after.settings).map_err(ServiceError::internal)?;
    let catalog = voice_context(store, id, voices).map_err(ServiceError::internal)?;
    journal.record(
        Uuid::new_v4(),
        after,
        Action::ManualChoice {
            field: field.unwrap_or_else(|| "voice.settings".into()),
            before: Some(before),
            after: next,
            catalog: Some(catalog),
            feedback: Vec::new(),
            shown_templates: Vec::new(),
        },
    );
    save(store, id, &mut journal)
}

pub(crate) fn input_configured(
    store: &Store,
    job: &Job,
    input: &SystemInputState,
) -> Result<(), ServiceError> {
    let mut journal = load(store, job.id)?;
    let field = if input.plan.kind == EntryKind::Paper {
        "paper:clipboard"
    } else {
        "textbook:configuration"
    };
    let feedback = journal.input_feedback(job.version, field, &input.plan.config);
    let before = journal
        .state
        .draft
        .as_ref()
        .map(|value| journal::context(store, job.id, value))
        .transpose()
        .map_err(ServiceError::internal)?;
    let after =
        journal::context(store, job.id, &input.plan.config).map_err(ServiceError::internal)?;
    let catalog =
        catalog_context(store, job.id, Some(input.plan.kind)).map_err(ServiceError::internal)?;
    journal.state.draft_revision += 1;
    journal.state.draft = Some(input.plan.config.clone());
    journal.state.paper_category_confirmed = input.plan.kind == EntryKind::Paper;
    journal.record(
        Uuid::new_v4(),
        job,
        Action::ManualChoice {
            field: field.into(),
            before,
            after,
            catalog,
            feedback,
            shown_templates: Vec::new(),
        },
    );
    save(store, job.id, &mut journal)
}

pub(crate) fn input_reconciled(
    store: &Store,
    id: Uuid,
    input: &SystemInputState,
    unit_id: &str,
) -> Result<(), ServiceError> {
    let job = store.read(id)?;
    let mut journal = load(store, id)?;
    if let Some(unit) = input.units.iter().find(|unit| unit.unit.id == unit_id) {
        journal.record(
            Uuid::new_v4(),
            &job,
            Action::PlatformReconciled {
                input_version: input.version,
                unit: unit.into(),
            },
        );
        save(store, id, &mut journal)?;
    }
    Ok(())
}

pub(crate) fn platform_checked(
    store: &Store,
    job: &Job,
    unit_id: &str,
    result: &EntryLookup,
) -> Result<()> {
    let _lock = store.workflow_lock(job.id);
    let mut journal = Journal::load(store, job.id)?;
    journal.record(
        Uuid::new_v4(),
        job,
        Action::PlatformPreflight {
            unit_id: unit_id.into(),
            result: result.clone(),
        },
    );
    save(store, job.id, &mut journal).map_err(Into::into)
}

fn voice_context(store: &Store, id: Uuid, voices: &[wordtts_protocol::Voice]) -> Result<String> {
    let safe: Vec<_> = voices.iter().map(|voice| {
        json!({"id": voice.id, "label": voice.name, "locale": voice.locale, "language": voice.language,
               "gender": voice.gender, "tags": voice.tags})
    }).collect();
    journal::context(store, id, &safe)
}

fn catalog_context(store: &Store, id: Uuid, kind: Option<EntryKind>) -> Result<Option<String>> {
    match kind {
        Some(EntryKind::Paper) => journal::context(
            store,
            id,
            &(
                system_input::paper_options::options()?,
                system_input::paper_catalog::load(store)?,
            ),
        )
        .map(Some),
        Some(EntryKind::Textbook) => {
            journal::context(store, id, &system_input::textbook_catalog::load(store)?).map(Some)
        }
        None => Ok(None),
    }
}

fn running(journal: &Journal, id: Uuid) -> Result<(), ServiceError> {
    if journal
        .current(id)
        .is_some_and(|run| run.status == AutomationStatus::Running)
    {
        Ok(())
    } else {
        Err(ServiceError::conflict("自动执行已停止"))
    }
}

fn phase(
    store: &Store,
    id: Uuid,
    journal: &mut Journal,
    next: AutomationPhase,
) -> Result<(), ServiceError> {
    let run = journal.state.run.as_mut().unwrap();
    if run.phase != next {
        run.phase = next;
        save(store, id, journal)?;
    }
    Ok(())
}

fn run(
    state: &StateData,
    id: Uuid,
    request: AutomationRunRequest,
    plan: wordtts_protocol::WorkflowPlan,
) {
    let run_id = request.id;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute(state, id, request, plan)
    }))
    .unwrap_or_else(|_| Err(ServiceError::internal("自动执行意外中断")));
    let store = &state.store;
    if let Ok(job) = store.read(id)
        && let Err(error) = journal::retain_audio(store, &job)
    {
        eprintln!("无法留存任务 {id} 的历史音频：{error}");
    }
    let _lock = store.workflow_lock(id);
    if let Err(error) = finish(store, id, run_id, result) {
        eprintln!("无法保存自动执行结果：{error}");
    }
}

fn wait_for_manual_work(store: &Store, id: Uuid, run_id: Uuid) -> Result<(), ServiceError> {
    loop {
        let (progress, _) = store.status(id)?;
        if progress.stage != Stage::Generating
            && !system_input::load(store, id)
                .map_err(ServiceError::internal)?
                .is_some_and(|i| i.status.is_active())
        {
            return running(&load(store, id)?, run_id);
        }
        let active = store
            .workflow_cache
            .lock()
            .unwrap()
            .get(&id)
            .is_none_or(|s| {
                s.run
                    .as_ref()
                    .is_some_and(|run| run.id == run_id && run.status.is_active())
            });
        if !active {
            return Err(ServiceError::conflict("自动执行已停止"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn wait(
    store: &Store,
    id: Uuid,
    journal: &mut Journal,
    reason: AutomationBlocker,
    message: impl Into<String>,
) -> Result<(), ServiceError> {
    journal.state.run.as_mut().unwrap().blocker = Some(reason);
    save(store, id, journal)?;
    Err(ServiceError::conflict(message.into()))
}

fn execute(
    state: &StateData,
    id: Uuid,
    request: AutomationRunRequest,
    plan: wordtts_protocol::WorkflowPlan,
) -> Result<(), ServiceError> {
    use wordtts_protocol::{AudioApproval, IssueKind, SubmissionPolicy};
    let store = &state.store;
    let run_id = request.id;
    let generation = {
        let _lock = store.workflow_lock(id);
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        let job = store.read(id)?;
        if job.version != plan.job_version || journal.state.draft_revision != plan.draft_revision {
            return Err(ServiceError::conflict("执行计划已变更，请重新预检"));
        }
        if let Some(config) = &plan.config
            && journal.state.draft.as_ref() != Some(config)
        {
            journal.state.draft = Some(config.clone());
            journal.state.draft_revision += 1;
            save(store, id, &mut journal)?;
        }
        if let Some(problem) = plan
            .issues
            .iter()
            .find(|item| item.kind != IssueKind::Notice)
        {
            let reason = match problem.kind {
                IssueKind::Voice => AutomationBlocker::Voices,
                IssueKind::Reconciliation => AutomationBlocker::Reconcile,
                _ => AutomationBlocker::Input,
            };
            return wait(store, id, &mut journal, reason, problem.message.clone());
        }
        if job.stage == Stage::Generating {
            phase(store, id, &mut journal, AutomationPhase::Generating)?;
            None
        } else if !plan.scheduled.is_empty()
            || matches!(job.stage, Stage::Draft | Stage::Failed)
            || job
                .manuscript
                .segments
                .iter()
                .zip(&request.generation.segments)
                .any(|(s, e)| s.included != e.included)
        {
            let Ok(permit) = state.speech_slot.clone().try_acquire_owned() else {
                return wait(
                    store,
                    id,
                    &mut journal,
                    AutomationBlocker::Resource,
                    "已有任务正在生成，请稍后继续",
                );
            };
            let voices = state.voices.read().unwrap().clone();
            let mut generate = request.generation.clone();
            generate.settings = plan.settings.clone();
            drop(_lock);
            let (next, resume) = jobs::preview(store, job, generate, &voices)?;
            let retained: Vec<_> = next.audio.iter().map(|a| a.segment_id).collect();
            if retained != plan.retained
                || jobs::planned_batches(store, &next, resume).map_err(ServiceError::internal)?
                    != plan.new_batches
            {
                return Err(ServiceError::conflict("可复用音频已变化，请重新核对计划"));
            }
            let _lock = store.workflow_lock(id);
            let mut journal = load(store, id)?;
            running(&journal, run_id)?;
            if store.status(id)?.0.version != next.version {
                return Err(ServiceError::conflict("任务已更新，请重新核对计划"));
            }
            // 先写可恢复的执行意图。准备之后没有可能提前返回的日志写入。
            let settings =
                journal::context(store, id, &next.settings).map_err(ServiceError::internal)?;
            journal.state.run.as_mut().unwrap().phase = AutomationPhase::Generating;
            journal.record(
                Uuid::new_v4(),
                &next,
                Action::GenerationPrepared {
                    settings,
                    retained_segments: retained,
                    scheduled_segments: plan.scheduled.clone(),
                },
            );
            save(store, id, &mut journal)?;
            let job = jobs::commit_preview(store, next, resume)?;
            (job.stage == Stage::Generating).then_some((permit, job))
        } else {
            None
        }
    };
    if let Some((_permit, job)) = generation {
        jobs::generate(store, &job);
    }
    wait_for_manual_work(store, id, run_id)?;
    let mut job = store.read(id)?;
    if !matches!(job.stage, Stage::Ready | Stage::Accepted) {
        let message = job
            .error
            .unwrap_or_else(|| "音频尚未完成，请检查生成进度".into());
        let _lock = store.workflow_lock(id);
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        if crate::speech::composite::submit::outstanding(&store.root, id)
            .map_err(|e| ServiceError::conflict(e.to_string()))?
            .iter()
            .any(|p| p.works_id.is_none())
        {
            return wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::Reconcile,
                message,
            );
        }
        return Err(ServiceError::conflict(message));
    }
    jobs::verify_delivery(store, &job)?;
    if request.goal == AutomationGoal::Audio {
        return Ok(());
    }
    if !plan.receipts.is_empty()
        && plan.receipts.iter().all(Option::is_some)
        && system_input::load(store, id)
            .map_err(ServiceError::internal)?
            .is_some_and(|p| p.current_for(&job) && p.status == InputRunStatus::Succeeded)
    {
        return Ok(());
    }
    let config = plan
        .config
        .ok_or_else(|| ServiceError::invalid("请先确认录入目标"))?;
    let kind =
        suggestions::input::kind(&job).ok_or_else(|| ServiceError::invalid("文稿没有录入内容"))?;
    let _permit = {
        let _lock = store.workflow_lock(id);
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        phase(store, id, &mut journal, AutomationPhase::Input)?;
        if request.submission == SubmissionPolicy::ReviewFirst
            && (job.stage == Stage::Ready || job.approval == Some(AudioApproval::Automatic))
        {
            return wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::AudioReview,
                "文件已核验，请试听确认后再提交乐学",
            );
        }
        let Ok(permit) = state.input_slot.clone().try_acquire_owned() else {
            return wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::Resource,
                "平台正在同步或录入，请稍后继续",
            );
        };
        if job.stage == Stage::Ready {
            job = jobs::approve(store, id, job.version, AudioApproval::Automatic)?;
        }
        permit
    };
    let checked = catalog::suggest(store, &job, kind, Some(config.clone()), true, None)?;
    let target = system_input::preview_plan(
        &job,
        SystemInputRequest {
            kind,
            expected_version: job.version,
            config: config.clone(),
        },
    )
    .map_err(|e| ServiceError::conflict(e.to_string()))?;
    let units = target
        .units
        .iter()
        .map(|u| {
            target
                .searchable_name(u)
                .map(|s| s.into_owned())
                .unwrap_or_else(|| u.title.clone())
        })
        .collect::<Vec<_>>();
    {
        let _lock = store.workflow_lock(id);
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        if checked.config != config
            || checked.waiting.is_some()
            || checked.refresh_catalog
            || units != plan.units
        {
            return wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::Input,
                "录入目标或目录已变化，请重新核对计划",
            );
        }
        if let SystemInputConfig::Paper(paper) = &config {
            system_input::paper_options::validate_target(store, &job, paper)?;
        }
        let configured = system_input::configure(
            store,
            &job,
            SystemInputRequest {
                expected_version: job.version,
                kind,
                config,
            },
            system_input::PlanUpdate::Automatic,
        )?;
        let context =
            journal::context(store, id, &configured.plan.config).map_err(ServiceError::internal)?;
        journal.record(
            Uuid::new_v4(),
            &job,
            Action::Configuration {
                context,
                input_version: configured.version,
            },
        );
        save(store, id, &mut journal)?;
        if configured.status == InputRunStatus::Succeeded && configured.current_for(&job) {
            return Ok(());
        }
        if !configured.can_run() {
            return wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::Reconcile,
                "请核对平台记录后继续录入",
            );
        }
        system_input::begin(store, &job, configured.version, true)?;
    }
    system_input::run(store, &job, kind);
    let result = system_input::load(store, id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::conflict("请刷新后核对录入结果"))?;
    match result.status {
        InputRunStatus::Succeeded if result.current_for(&job) => Ok(()),
        InputRunStatus::Ambiguous => {
            let _lock = store.workflow_lock(id);
            let mut journal = load(store, id)?;
            running(&journal, run_id)?;
            wait(
                store,
                id,
                &mut journal,
                AutomationBlocker::Reconcile,
                "请核对平台记录后继续录入",
            )
        }
        _ => Err(ServiceError::conflict(
            "还有录入单元待完成，可检查录入进度后继续",
        )),
    }
}

fn record_decisions(
    journal: &mut Journal,
    job: &Job,
    decisions: impl IntoIterator<Item = suggestions::Decision>,
    reference: Option<String>,
) -> bool {
    let mut changed = false;
    for mut decision in decisions {
        decision.catalog_context.clone_from(&reference);
        changed |= journal.record_suggestion(job, decision);
    }
    changed
}

fn finish(
    store: &Store,
    id: Uuid,
    run_id: Uuid,
    result: Result<(), ServiceError>,
) -> Result<(), ServiceError> {
    let mut journal = load(store, id)?;
    let Some(run) = journal
        .state
        .run
        .as_mut()
        .filter(|run| run.id == run_id && run.status.is_active())
    else {
        return Ok(());
    };
    let job = store.read(id)?;
    let input = system_input::load(store, id).map_err(ServiceError::internal)?;
    let (status, message) = if run.status == AutomationStatus::Stopping {
        (
            AutomationStatus::Stopped,
            run.message
                .take()
                .filter(|message| message.contains("中断")),
        )
    } else {
        match result {
            Ok(()) => (AutomationStatus::Completed, None),
            Err(error) if matches!(error.kind, ErrorKind::Internal) => {
                (AutomationStatus::Failed, Some(error.message))
            }
            Err(error) => (AutomationStatus::Waiting, Some(error.message)),
        }
    };
    run.status = status;
    run.message = message;
    run.finished_job_version = Some(job.version);
    run.finished_input_version = input.as_ref().map(|input| input.version);
    let phase = run.phase;
    let finished = run.clone();
    journal.finish_run(finished);
    journal.record(
        Uuid::new_v4(),
        &job,
        Action::Ended {
            status,
            phase,
            checkpoint: Checkpoint::new(&job, input.as_ref()),
        },
    );
    save(store, id, &mut journal)?;
    crate::collection::capture(store, &job);
    Ok(())
}

pub(crate) fn recover(store: &Store) -> Result<()> {
    // Job IDs are UUIDv7. Keep only recent summaries from the recovery scan.
    // Opening the latest jobs should not parse their complete event histories twice.
    const WARM_STATES: usize = 32;
    for (id, _) in store.job_versions().into_iter().rev() {
        if !store.job_dir(id).join(journal::FILE).is_file() {
            continue;
        }
        if let Err(error) = (|| -> Result<(), ServiceError> {
            let state = read_state(store, id)?;
            if state.run.as_ref().is_some_and(|run| run.status.is_active()) {
                let mut journal = load(store, id)?;
                let Some(run) = journal.state.run.as_mut() else {
                    return Ok(());
                };
                run.status = AutomationStatus::Stopping;
                run.message = Some("上次自动执行中断，可以继续剩余工作".into());
                let run_id = run.id;
                save(store, id, &mut journal)?;
                finish(store, id, run_id, Ok(()))?;
            } else {
                let mut cache = store.workflow_cache.lock().unwrap();
                if cache.len() < WARM_STATES {
                    cache.insert(id, state);
                }
            }
            Ok(())
        })() {
            eprintln!("无法恢复任务 {id} 的自动执行记录：{error}");
        }
    }
    Ok(())
}

pub(crate) struct WorkflowExport {
    pub(crate) coverage: journal::TrainingCoverage,
    pub(crate) decision_examples: usize,
    pub(crate) journal: Option<Vec<u8>>,
    pub(crate) files: Vec<(String, PathBuf)>,
}

pub(crate) fn export_data(
    store: &Store,
    id: Uuid,
    group: &str,
    output: &mut impl std::io::Write,
    full: bool,
) -> Result<WorkflowExport> {
    let guard = store.workflow_lock(id);
    let journal = Journal::load(store, id)?;
    let include_journal = full && store.job_dir(id).join(journal::FILE).is_file();
    let files = if full {
        journal::paths(store, id)?
    } else {
        Vec::new()
    };
    let input = system_input::load(store, id)?;
    let job = store.read(id)?;
    drop(guard);

    let mut coverage = journal.coverage();
    coverage.record_receipts(input.as_ref().filter(|input| input.current_for(&job)));
    let decision_examples = journal.write_labels(store, id, group, output)?;
    Ok(WorkflowExport {
        coverage,
        decision_examples,
        files,
        journal: include_journal.then(|| journal.snapshot()).transpose()?,
    })
}

pub(crate) fn event_count(store: &Store, id: Uuid) -> Result<usize> {
    Journal::summary(store, id).map(|(_, count)| count)
}

#[cfg(test)]
mod tests;
