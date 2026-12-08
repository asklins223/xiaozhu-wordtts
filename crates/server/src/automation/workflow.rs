use std::path::PathBuf;
use std::sync::MutexGuard;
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

use super::{local_model, model, suggestions};
use journal::{Action, Checkpoint, Journal};

mod catalog;
mod journal;
mod review;

pub(crate) fn routes() -> Router<StateData> {
    Router::new()
        .route("/jobs/{id}/workflow", get(status))
        .route("/jobs/{id}/workflow/run", post(start))
        .route("/jobs/{id}/workflow/stop", post(stop))
        .route("/jobs/{id}/workflow/draft", put(draft))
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
        let job = state.store.read(id)?;
        if job.version != request.expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        if suggestions::input::kind(&job) != Some(EntryKind::Paper) {
            return Err(ServiceError::invalid("当前文稿不是试卷"));
        }
        let templates =
            system_input::paper_catalog::load(&state.store).map_err(ServiceError::internal)?;
        Ok(Json(templates.as_ref().map(|catalog| {
            suggestions::input::paper_template::review(&job, catalog, &request.config)
        })))
    })
    .await
}

async fn status(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        state.store.status(id)?;
        Ok(Json(load(&state.store, id)?.state))
    })
    .await
}

fn load(store: &Store, id: Uuid) -> Result<Journal, ServiceError> {
    Journal::load(store, id).map_err(ServiceError::internal)
}

fn save(store: &Store, id: Uuid, journal: &Journal) -> Result<(), ServiceError> {
    journal.save(store, id).map_err(ServiceError::internal)
}

/// 记录本次自动执行停在用户必须处理的那一步，桌面端据此给出直接动作。
fn mark_blocker(store: &Store, id: Uuid, blocker: AutomationBlocker) -> Result<(), ServiceError> {
    let _lock = store.automation_write.lock().unwrap();
    let mut journal = load(store, id)?;
    if let Some(run) = journal.state.run.as_mut() {
        run.blocker = Some(blocker);
    }
    save(store, id, &journal)
}

fn clear_blocker(journal: &mut Journal, blocker: AutomationBlocker) {
    if let Some(run) = journal.state.run.as_mut()
        && run.blocker == Some(blocker)
    {
        run.blocker = None;
    }
}

async fn start(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationRunRequest>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        let response = {
            let _lock = state.store.automation_write.lock().unwrap();
            let job = state.store.read(id)?;
            let mut journal = load(&state.store, id)?;
            if journal.contains(request.id) {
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
            if job.archived {
                return Err(ServiceError::conflict("请先恢复已归档任务"));
            }
            if job.version != request.generation.expected_version
                && !(job.stage == Stage::Generating
                    && job.version > request.generation.expected_version)
            {
                return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
            }
            if request.goal == AutomationGoal::Platform && suggestions::input::kind(&job).is_none()
            {
                return Err(ServiceError::invalid("此文稿只支持音频交付"));
            }
            if request.generation.segments.len() != job.manuscript.segments.len()
                || request
                    .generation
                    .segments
                    .iter()
                    .zip(&job.manuscript.segments)
                    .any(|(edit, segment)| edit.id != segment.id)
                || !request.generation.segments.iter().any(|edit| edit.included)
            {
                return Err(ServiceError::invalid(
                    "段落选择与文稿不一致，或尚未选择朗读段落",
                ));
            }
            let source = state.store.source_path(id, job.manuscript.format);
            let source_sha256 =
                crate::speech::sha256_file(&source).map_err(ServiceError::internal)?;
            let input = system_input::load(&state.store, id).map_err(ServiceError::internal)?;
            journal::retain_audio(&state.store, &job).map_err(ServiceError::internal)?;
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
                    goal: request.goal,
                    resumed_from,
                    source_sha256,
                    context,
                    selection: request.generation.segments.clone(),
                    voice_settings: request.generation.settings.clone(),
                    checkpoint: Checkpoint::new(&job, input.as_ref()),
                },
            );
            save(&state.store, id, &journal)?;
            journal.state
        };
        tokio::task::spawn_blocking(move || run(&state, id, request));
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
        let _lock = store.automation_write.lock().unwrap();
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
            save(store, id, &journal)?;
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
        if !journal.contains(request.id) {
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
            let feedback = journal.input_feedback(&request.field, &request.config);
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
            clear_blocker(&mut journal, AutomationBlocker::Input);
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
            save(store, id, &journal)?;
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
        if !journal.contains(request.id) {
            let before =
                journal::context(store, id, &request.before).map_err(ServiceError::internal)?;
            let after =
                journal::context(store, id, &request.after).map_err(ServiceError::internal)?;
            let catalog = voice_context(store, id, &state.voices.read().unwrap())
                .map_err(ServiceError::internal)?;
            if let Some(draft) = &mut journal.state.voice_draft
                && draft.job_version == job.version
            {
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
            let feedback =
                vec![journal.feedback(request.field.clone(), request.before, request.after, true)];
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
            clear_blocker(&mut journal, AutomationBlocker::Voices);
            save(store, id, &journal)?;
        }
        Ok(Json(()))
    })
    .await
}

pub(crate) fn manual(store: &Store, id: Uuid) -> Result<MutexGuard<'_, ()>, ServiceError> {
    let lock = store.automation_write.lock().unwrap();
    if load(store, id)?
        .state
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
) -> Result<(), ServiceError> {
    let _guard = manual(store, id)?;
    let job = store.read(id)?;
    if job.version != request.expected_version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    let mut journal = load(store, id)?;
    let context = journal::context(store, id, request).map_err(ServiceError::internal)?;
    let decision = suggestions::Decision::title(&request.unit_id, suggestion, context);
    journal.record(Uuid::new_v4(), &job, Action::Suggestion { decision });
    save(store, id, &journal)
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
    save(store, id, &journal)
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
    let feedback = journal.input_feedback(field, &input.plan.config);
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
    save(store, job.id, &journal)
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
        save(store, id, &journal)?;
    }
    Ok(())
}

pub(crate) fn platform_checked(
    store: &Store,
    job: &Job,
    unit_id: &str,
    result: &EntryLookup,
) -> Result<()> {
    let _lock = store.automation_write.lock().unwrap();
    let mut journal = Journal::load(store, job.id)?;
    journal.record(
        Uuid::new_v4(),
        job,
        Action::PlatformPreflight {
            unit_id: unit_id.into(),
            result: result.clone(),
        },
    );
    journal.save(store, job.id)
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

fn run(state: &StateData, id: Uuid, request: AutomationRunRequest) {
    let run_id = request.id;
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(state, id, request)))
            .unwrap_or_else(|_| Err(ServiceError::internal("自动执行意外中断")));
    let store = &state.store;
    let _lock = store.automation_write.lock().unwrap();
    if let Err(error) = finish(store, id, run_id, result) {
        eprintln!("无法保存自动执行结果：{error}");
    }
}

fn wait_for_manual_work(store: &Store, id: Uuid, run_id: Uuid) -> Result<(), ServiceError> {
    loop {
        let journal = load(store, id)?;
        let run = journal
            .current(run_id)
            .ok_or_else(|| ServiceError::conflict("自动执行已停止"))?;
        let (progress, _) = store.status(id)?;
        let input = system_input::load(store, id).map_err(ServiceError::internal)?;
        if progress.stage != Stage::Generating
            && !input.is_some_and(|input| input.status.is_active())
        {
            return running(&journal, run_id);
        }
        if !run.status.is_active() {
            return Err(ServiceError::conflict("自动执行已停止"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn execute(state: &StateData, id: Uuid, request: AutomationRunRequest) -> Result<(), ServiceError> {
    let store = &state.store;
    let run_id = request.id;
    let model_installed = model::installed(&store.root);
    let generation = {
        let _lock = store.automation_write.lock().unwrap();
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        let mut job = store.read(id)?;
        if job.stage == Stage::Generating {
            phase(store, id, &mut journal, AutomationPhase::Generating)?;
            if job.generation_paused {
                jobs::resume(store, id, job.version)?;
            }
            None
        } else if matches!(job.stage, Stage::Draft | Stage::Failed)
            || (matches!(job.stage, Stage::Ready | Stage::Accepted)
                && (job.settings != request.generation.settings
                    || job
                        .manuscript
                        .segments
                        .iter()
                        .zip(&request.generation.segments)
                        .any(|(segment, edit)| segment.included != edit.included)))
        {
            let permit = state
                .speech_slot
                .clone()
                .try_acquire_owned()
                .map_err(|_| ServiceError::conflict("已有任务正在生成音频，请稍后继续"))?;
            crate::source::speakers::populate(&mut job.manuscript);
            let voices = state.voices.read().unwrap().clone();
            let mut generate = request.generation;
            generate.expected_version = job.version;
            // 模型只在生成音色建议时运行，建议写完立即结束进程。
            let decider = if model_installed {
                Some(local_model::LocalModel::start(&store.root)?)
            } else {
                None
            };
            let decisions = suggestions::voice::suggest(
                &job.manuscript,
                &mut generate,
                &voices,
                decider
                    .as_ref()
                    .map(|decider| decider as &dyn suggestions::Decider),
            )?;
            drop(decider);
            let missing = decisions
                .iter()
                .find(|decision| !decision.applied)
                .map(|decision| decision.evidence.clone());
            if model_installed && !decisions.is_empty() {
                let reference =
                    voice_context(store, id, &voices).map_err(ServiceError::internal)?;
                record_decisions(&mut journal, &job, decisions, Some(reference));
                save(store, id, &journal)?;
            }
            if let Some(role) = missing {
                if let Some(run) = journal.state.run.as_mut() {
                    run.blocker = Some(AutomationBlocker::Voices);
                }
                save(store, id, &journal)?;
                if !model_installed {
                    return Err(ServiceError::conflict(format!(
                        "请为「{role}」手动确认音色，或在设置的「扩展资源」中导入本机模型"
                    )));
                }
                return Err(ServiceError::conflict(format!(
                    "请为「{role}」确认音色后继续"
                )));
            }
            phase(store, id, &mut journal, AutomationPhase::Generating)?;
            let job = jobs::prepare(store, id, generate, &voices)?;
            let settings =
                journal::context(store, id, &job.settings).map_err(ServiceError::internal)?;
            let retained_segments: Vec<_> = job.audio.iter().map(|clip| clip.segment_id).collect();
            let retained: std::collections::HashSet<_> =
                retained_segments.iter().copied().collect();
            let scheduled_segments = job
                .manuscript
                .segments
                .iter()
                .filter(|segment| segment.included && !retained.contains(&segment.id))
                .map(|segment| segment.id)
                .collect();
            journal.record(
                Uuid::new_v4(),
                &job,
                Action::GenerationPrepared {
                    settings,
                    retained_segments,
                    scheduled_segments,
                },
            );
            if let Err(error) = save(store, id, &journal) {
                let _ = jobs::stop(store, id, job.version);
                return Err(error);
            }
            Some((permit, job))
        } else {
            None
        }
    };
    if let Some((_permit, job)) = generation {
        jobs::generate(store, &job);
    }
    wait_for_manual_work(store, id, run_id)?;
    let job = store.read(id)?;
    if !matches!(job.stage, Stage::Ready | Stage::Accepted) {
        return Err(ServiceError::conflict("音频尚未完成，请检查生成进度后继续"));
    }
    if request.goal == AutomationGoal::Audio {
        jobs::verify_delivery(store, &job)?;
        return Ok(());
    }

    let _permit = state
        .input_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有平台目录同步或系统录入任务在执行"))?;
    let (job, kind, draft, manual_category) = {
        let _lock = store.automation_write.lock().unwrap();
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        phase(store, id, &mut journal, AutomationPhase::Input)?;
        let job = if job.stage == Stage::Ready {
            jobs::accept(store, id, job.version)?
        } else {
            jobs::verify_delivery(store, &job)?;
            job
        };
        let kind = suggestions::input::kind(&job)
            .ok_or_else(|| ServiceError::invalid("文稿没有录入内容"))?;
        let previous = system_input::load(store, id).map_err(ServiceError::internal)?;
        let manual_category = previous
            .as_ref()
            .is_some_and(|state| state.plan.kind == EntryKind::Paper)
            || journal.state.paper_category_confirmed;
        let mut draft = journal
            .state
            .draft
            .clone()
            .or_else(|| previous.as_ref().map(|input| input.plan.config.clone()));
        if let Some(SystemInputConfig::Paper(config)) = &mut draft
            && !config.template_id.is_empty()
            && !journal.explicitly_selected("paper.template", &config.template_id)
            && !previous.as_ref().is_some_and(|input| {
                matches!(&input.plan.config, SystemInputConfig::Paper(paper)
                    if paper.template_id == config.template_id && paper.template_name == config.template_name)
            })
        {
            // The editor can prefill a sole candidate while recording a different field.
            config.clear_template();
        }
        (job, kind, draft, manual_category)
    };
    let input = match model_installed {
        true => {
            // 模型只在生成本次录入建议时运行，建议写完立即结束进程。
            let decider = local_model::LocalModel::start(&store.root)?;
            let input = catalog::suggest_with_refresh(
                || {
                    catalog::suggest(
                        store,
                        &job,
                        kind,
                        draft.clone(),
                        manual_category,
                        Some(&decider),
                    )
                },
                || catalog::refresh(state, id, run_id, kind),
            )?;
            drop(decider);
            input
        }
        false => {
            let Some(config) = draft else {
                mark_blocker(store, id, AutomationBlocker::Input)?;
                return Err(ServiceError::conflict(
                    "请填写录入配置，或在设置的「扩展资源」中导入本机模型",
                ));
            };
            if matches!(&config, SystemInputConfig::Paper(_)) && !manual_category {
                mark_blocker(store, id, AutomationBlocker::Input)?;
                return Err(ServiceError::conflict("请确认试卷分类后继续录入"));
            }
            suggestions::input::InputSuggestion {
                config,
                decisions: Vec::new(),
                waiting: None,
                refresh_catalog: false,
            }
        }
    };
    {
        let _lock = store.automation_write.lock().unwrap();
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        journal.state.run.as_mut().unwrap().message = None;
        let reference = catalog_context(store, id, Some(kind)).map_err(ServiceError::internal)?;
        record_decisions(&mut journal, &job, input.decisions, reference);
        journal.state.draft = Some(input.config.clone());
        save(store, id, &journal)?;
        if let Some(waiting) = input.waiting {
            journal.state.run.as_mut().unwrap().blocker = Some(AutomationBlocker::Input);
            save(store, id, &journal)?;
            return Err(ServiceError::conflict(waiting));
        }
        if let SystemInputConfig::Paper(config) = &input.config
            && let Err(error) = system_input::paper_options::validate_target(store, config)
        {
            journal.state.run.as_mut().unwrap().blocker = Some(AutomationBlocker::Input);
            save(store, id, &journal)?;
            return Err(error);
        }
        let configured = system_input::configure(
            store,
            &job,
            SystemInputRequest {
                expected_version: job.version,
                kind,
                config: input.config,
            },
            system_input::PlanUpdate::Automatic,
        )?;
        let reference =
            journal::context(store, id, &configured.plan.config).map_err(ServiceError::internal)?;
        journal.record(
            Uuid::new_v4(),
            &job,
            Action::Configuration {
                context: reference,
                input_version: configured.version,
            },
        );
        save(store, id, &journal)?;
        if configured.status == InputRunStatus::Succeeded {
            return Ok(());
        }
        if !configured.can_run() {
            return Err(ServiceError::conflict("请核对平台记录后继续录入"));
        }
        system_input::begin(store, &job, configured.version, true)?;
    }
    system_input::run(store, &job, kind);
    let result = system_input::load(store, id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::conflict("录入结果暂不可用，请刷新后核对"))?;
    match result.status {
        InputRunStatus::Succeeded => Ok(()),
        InputRunStatus::Ambiguous => Err(ServiceError::conflict("请核对平台记录后继续录入")),
        _ => Err(ServiceError::conflict(
            "还有录入单元待完成，可检查录入进度后继续",
        )),
    }
}

fn record_decisions(
    journal: &mut Journal,
    job: &Job,
    decisions: Vec<suggestions::Decision>,
    reference: Option<String>,
) {
    for mut decision in decisions {
        decision.catalog_context.clone_from(&reference);
        journal.record(Uuid::new_v4(), job, Action::Suggestion { decision });
    }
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
    if let Err(error) = journal::retain_audio(store, &job) {
        eprintln!("无法留存任务 {id} 的历史音频：{error}");
    }
    let (status, message) = if run.status == AutomationStatus::Stopping {
        (AutomationStatus::Stopped, None)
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
    journal.record(
        Uuid::new_v4(),
        &job,
        Action::Ended {
            status,
            phase,
            checkpoint: Checkpoint::new(&job, input.as_ref()),
        },
    );
    save(store, id, &journal)?;
    crate::collection::capture(store, &job);
    Ok(())
}

pub(crate) fn recover(store: &Store) -> Result<()> {
    for (id, _) in store.job_versions() {
        if !store.job_dir(id).join(journal::FILE).is_file() {
            continue;
        }
        if let Err(error) = (|| -> Result<(), ServiceError> {
            let mut journal = load(store, id)?;
            if let Some(run) = journal
                .state
                .run
                .as_mut()
                .filter(|run| run.status.is_active())
            {
                run.status = AutomationStatus::Stopping;
                run.message = Some("上次自动执行中断，可以继续剩余工作".into());
                let run_id = run.id;
                save(store, id, &journal)?;
                finish(store, id, run_id, Ok(()))?;
            }
            Ok(())
        })() {
            eprintln!("无法恢复任务 {id} 的自动执行记录：{error}");
        }
    }
    Ok(())
}

pub(crate) fn export_paths(store: &Store, id: Uuid) -> Result<Vec<(String, PathBuf)>> {
    journal::paths(store, id)
}

pub(crate) fn training_coverage(store: &Store, id: Uuid) -> Result<impl serde::Serialize> {
    let mut coverage = Journal::load(store, id)?.coverage();
    let input = system_input::load(store, id)?;
    coverage.record_receipts(input.as_ref());
    Ok(coverage)
}

pub(crate) fn event_count(store: &Store, id: Uuid) -> usize {
    Journal::load(store, id).map_or(0, |journal| journal.event_count())
}

#[cfg(test)]
mod tests;
