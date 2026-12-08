use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationApplyReview, AutomationBlocker, AutomationReview, AutomationReviewCandidate,
    AutomationReviewKind, AutomationReviewRequest, AutomationReviewRow, AutomationState,
    AutomationVoiceDraft, GenerateRequest, Job, PaperChoice, SegmentEdit, Stage, SystemInputConfig,
    Voice, VoiceSettings,
};

use super::{
    Action, Journal, catalog, catalog_context, clear_blocker, journal, load, manual,
    record_decisions, save, voice_context,
};
use crate::automation::{local_model, model, suggestions};
use crate::error::ServiceError;
use crate::{ApiResult, StateData, blocking, system_input};

mod input;

pub(super) fn routes() -> Router<StateData> {
    Router::new()
        .route("/jobs/{id}/workflow/review", post(preview))
        .route("/jobs/{id}/workflow/review/apply", post(apply))
}

#[derive(Serialize)]
struct Plan {
    base: Base,
    rows: Vec<Row>,
    voices: BTreeMap<String, Voice>,
    decisions: Vec<suggestions::Decision>,
    message: Option<String>,
}

#[derive(Serialize)]
enum Base {
    Voices(VoiceSettings),
    Input {
        current: SystemInputConfig,
        proposed: SystemInputConfig,
    },
}

#[derive(Serialize)]
struct Row {
    public: AutomationReviewRow,
    options: Vec<Edit>,
}

#[derive(Serialize)]
enum Edit {
    Voice {
        role: String,
        id: String,
    },
    Paper(input::PaperField),
    Template(PaperChoice),
    Textbook {
        index: usize,
        field: input::TextbookField,
    },
}

impl Row {
    fn one(label: String, current: String, proposed: String, edit: Edit) -> Option<Self> {
        (current != proposed && !proposed.is_empty())
            .then(|| Self::recommended(label, current, proposed, edit))
    }

    fn recommended(label: String, current: String, proposed: String, edit: Edit) -> Self {
        Self {
            public: AutomationReviewRow {
                label,
                current: (!current.is_empty()).then_some(current),
                candidates: vec![AutomationReviewCandidate {
                    label: proposed,
                    voice_id: None,
                }],
                recommended: Some(0),
            },
            options: vec![edit],
        }
    }
}

impl Plan {
    fn revision(&self, version: u64) -> Result<String, ServiceError> {
        let bytes = serde_json::to_vec(&(version, self)).map_err(ServiceError::internal)?;
        Ok(Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    fn selection(&self, request: &AutomationApplyReview) -> Result<Vec<&Edit>, ServiceError> {
        let mut rows = BTreeSet::new();
        if request.selected.is_empty() || request.selected.len() > self.rows.len() {
            return Err(ServiceError::invalid("请选择要采用的建议"));
        }
        request
            .selected
            .iter()
            .map(|selected| {
                if !rows.insert(selected.row) {
                    return Err(ServiceError::invalid("同一项请只选一个候选"));
                }
                self.rows
                    .get(selected.row)
                    .and_then(|row| row.options.get(selected.option))
                    .ok_or_else(|| ServiceError::invalid("所选候选已失效"))
            })
            .collect()
    }
}

async fn preview(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationReviewRequest>,
) -> ApiResult<Json<AutomationReview>> {
    blocking(move || {
        let store = &state.store;
        let _lock = manual(store, id)?;
        let job = store.read(id)?;
        let journal = load(store, id)?;
        let Some(plan) = build(&state, &job, &journal, request)? else {
            return Ok(Json(AutomationReview {
                revision: String::new(),
                kind: request.kind,
                rows: Vec::new(),
                model_required: true,
                voices: BTreeMap::new(),
                message: Some(model::MODEL_REQUIRED.into()),
            }));
        };
        Ok(Json(AutomationReview {
            revision: plan.revision(job.version)?,
            kind: request.kind,
            rows: plan.rows.into_iter().map(|row| row.public).collect(),
            model_required: false,
            voices: plan.voices,
            message: plan.message,
        }))
    })
    .await
}

async fn apply(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationApplyReview>,
) -> ApiResult<Json<AutomationState>> {
    blocking(move || {
        let store = &state.store;
        let _lock = manual(store, id)?;
        let mut journal = load(store, id)?;
        if journal.contains(request.id) {
            return Ok(Json(journal.state));
        }
        let job = store.read(id)?;
        let mut plan = build(&state, &job, &journal, request.request)?
            .ok_or_else(|| ServiceError::conflict(model::MODEL_REQUIRED))?;
        if plan.revision(job.version)? != request.revision {
            return Err(ServiceError::conflict("配置或目录已变化，请重新查看建议"));
        }
        let selected = plan.selection(&request)?;
        let explicit: BTreeSet<_> = selected
            .iter()
            .flat_map(|edit| match edit {
                Edit::Voice { role, .. } => vec![format!("role.{role}")],
                Edit::Paper(field) => field
                    .keys()
                    .iter()
                    .map(|key| format!("paper.{key}"))
                    .collect(),
                Edit::Template(_) => vec!["paper.template".into()],
                Edit::Textbook { index, field } => {
                    let Base::Input {
                        current: SystemInputConfig::Textbook(book),
                        ..
                    } = &plan.base
                    else {
                        unreachable!("课时建议需要教材草稿")
                    };
                    let prefix = &book.units[*index].unit_id;
                    field
                        .keys()
                        .iter()
                        .map(|key| format!("textbook.{prefix}.{key}"))
                        .collect()
                }
            })
            .collect();
        let shown_templates: Vec<_> = if selected
            .iter()
            .any(|edit| matches!(edit, Edit::Template(_)))
        {
            plan.rows
                .iter()
                .flat_map(|row| &row.options)
                .filter_map(|edit| match edit {
                    Edit::Template(choice) => Some(choice.clone()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let change = match &plan.base {
            Base::Voices(current) => {
                let voices = state.voices.read().unwrap().clone();
                let proposed = approved_voices(&job, current, &selected, &voices)?;
                Applied::Voices(proposed)
            }
            Base::Input { current, proposed } => {
                let (config, category_confirmed) =
                    input::apply(store, current, proposed, &selected)?;
                Applied::Input {
                    config,
                    category_confirmed,
                }
            }
        };
        for decision in &mut plan.decisions {
            decision.applied = false;
        }
        let reference = match request.request.kind {
            AutomationReviewKind::Voices => Some(
                voice_context(store, id, &state.voices.read().unwrap())
                    .map_err(ServiceError::internal)?,
            ),
            AutomationReviewKind::Input => {
                catalog_context(store, id, suggestions::input::kind(&job))
                    .map_err(ServiceError::internal)?
            }
        };
        record_decisions(&mut journal, &job, plan.decisions, reference.clone());
        let (before, after, feedback) = match (plan.base, change) {
            (Base::Voices(current), Applied::Voices(proposed)) => {
                let feedback = proposed
                    .role_voices
                    .iter()
                    .filter_map(|(role, voice)| {
                        let field = format!("role.{role}");
                        explicit.contains(&field).then(|| {
                            journal.feedback(
                                field,
                                current.role_voices.get(role).cloned(),
                                Some(voice.clone()),
                                true,
                            )
                        })
                    })
                    .collect();
                let after =
                    journal::context(store, id, &proposed).map_err(ServiceError::internal)?;
                journal.state.voice_draft = Some(AutomationVoiceDraft {
                    job_version: job.version,
                    settings: proposed,
                });
                (journal::context(store, id, &current), after, feedback)
            }
            (
                Base::Input { current, .. },
                Applied::Input {
                    config,
                    category_confirmed,
                },
            ) => {
                let feedback = journal.reviewed_input_feedback(&current, &config, &explicit);
                let after = journal::context(store, id, &config).map_err(ServiceError::internal)?;
                journal.state.draft = Some(config);
                journal.state.paper_category_confirmed |= category_confirmed;
                journal.state.input_reviewed = true;
                (journal::context(store, id, &current), after, feedback)
            }
            _ => unreachable!("批量选择与草稿类型已核对"),
        };
        journal.record(
            request.id,
            &job,
            Action::ManualChoice {
                field: if shown_templates.is_empty() {
                    "workflow:review"
                } else {
                    "paper.template"
                }
                .into(),
                before: Some(before.map_err(ServiceError::internal)?),
                after,
                catalog: reference,
                feedback,
                shown_templates,
            },
        );
        clear_blocker(
            &mut journal,
            match request.request.kind {
                AutomationReviewKind::Voices => AutomationBlocker::Voices,
                AutomationReviewKind::Input => AutomationBlocker::Input,
            },
        );
        save(store, id, &journal)?;
        Ok(Json(journal.state))
    })
    .await
}

enum Applied {
    Voices(VoiceSettings),
    Input {
        config: SystemInputConfig,
        category_confirmed: bool,
    },
}

fn build(
    state: &StateData,
    job: &Job,
    journal: &Journal,
    request: AutomationReviewRequest,
) -> Result<Option<Plan>, ServiceError> {
    if job.version != request.expected_version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    if job.archived || job.stage == Stage::Generating {
        return Err(ServiceError::conflict("当前任务无法修改，请先停止生成"));
    }
    let existing = system_input::load(&state.store, job.id).map_err(ServiceError::internal)?;
    if existing
        .as_ref()
        .is_some_and(|input| input.status.is_active())
    {
        return Err(ServiceError::conflict("请先停止当前录入任务"));
    }
    let plan = match request.kind {
        AutomationReviewKind::Voices => {
            if !matches!(job.stage, Stage::Draft | Stage::Failed) {
                return Err(ServiceError::conflict(
                    "已有待确认音频，可在朗读设置中手动调整",
                ));
            }
            let base = journal
                .state
                .voice_draft
                .as_ref()
                .filter(|draft| draft.job_version == job.version)
                .map_or(&job.settings, |draft| &draft.settings);
            if !model::installed(&state.store.root) {
                return Ok(None);
            }
            // 模型只在本次建议期间运行，返回后立即结束进程。
            let decider = local_model::LocalModel::start(&state.store.root)?;
            voice_plan(job, base, &state.voices.read().unwrap(), &decider)?
        }
        AutomationReviewKind::Input => {
            if job.stage != Stage::Accepted {
                return Err(ServiceError::conflict("确认音频后可挑选录入建议"));
            }
            let kind = suggestions::input::kind(job)
                .ok_or_else(|| ServiceError::invalid("文稿没有录入内容"))?;
            let existing = existing.map(|input| input.plan.config);
            let previous = journal.state.draft.clone().or_else(|| existing.clone());
            let category = journal.state.paper_category_confirmed
                || matches!(existing, Some(SystemInputConfig::Paper(_)));
            if !model::installed(&state.store.root) {
                return Ok(None);
            }
            // 模型只在本次建议期间运行，返回后立即结束进程。
            let decider = local_model::LocalModel::start(&state.store.root)?;
            let proposed = catalog::suggest(
                &state.store,
                job,
                kind,
                previous.clone(),
                category,
                Some(&decider),
            )?;
            input::plan(job, previous, proposed)?
        }
    };
    Ok(Some(plan))
}

fn voice_request(job: &Job, settings: VoiceSettings) -> GenerateRequest {
    GenerateRequest {
        expected_version: job.version,
        settings,
        segments: job
            .manuscript
            .segments
            .iter()
            .map(|segment| SegmentEdit {
                id: segment.id,
                included: segment.included,
            })
            .collect(),
    }
}

fn voice_plan(
    job: &Job,
    current: &VoiceSettings,
    voices: &[Voice],
    decider: &dyn suggestions::Decider,
) -> Result<Plan, ServiceError> {
    let mut request = voice_request(job, current.clone());
    let mut manuscript = job.manuscript.clone();
    crate::source::speakers::populate(&mut manuscript);
    let decisions = suggestions::voice::suggest(&manuscript, &mut request, voices, Some(decider))?;
    let rows: Vec<_> = decisions
        .iter()
        .filter_map(|decision| {
            let role = decision.field.strip_prefix("role.")?;
            if decision.candidates.is_empty() {
                return None;
            }
            let existing = current.role_voices.get(role).and_then(|id| {
                voices
                    .iter()
                    .find(|voice| voice.id == *id)
                    .map(|voice| voice.name.clone())
            });
            let candidates = decision
                .candidates
                .iter()
                .map(|item| AutomationReviewCandidate {
                    label: item.label.clone(),
                    voice_id: Some(item.id.clone()),
                })
                .collect();
            let options = decision
                .candidates
                .iter()
                .map(|item| Edit::Voice {
                    role: role.into(),
                    id: item.id.clone(),
                })
                .collect();
            let recommended = decision
                .accepted()
                .and_then(|best| decision.candidates.iter().position(|item| item.id == best));
            Some(Row {
                public: AutomationReviewRow {
                    label: decision.evidence.clone(),
                    current: existing,
                    candidates,
                    recommended,
                },
                options,
            })
        })
        .collect();
    let offered_ids: BTreeSet<_> = rows
        .iter()
        .flat_map(|row| &row.public.candidates)
        .filter_map(|item| item.voice_id.as_deref())
        .collect();
    let voices = voices
        .iter()
        .filter(|voice| offered_ids.contains(voice.id.as_str()))
        .map(|voice| (voice.id.clone(), voice.clone()))
        .collect();
    let message = decisions
        .iter()
        .any(|decision| decision.candidates.is_empty())
        .then(|| "部分角色需要在朗读设置中确认音色".into());
    Ok(Plan {
        base: Base::Voices(current.clone()),
        rows,
        voices,
        decisions,
        message,
    })
}

fn approved_voices(
    job: &Job,
    current: &VoiceSettings,
    selected: &[&Edit],
    voices: &[Voice],
) -> Result<VoiceSettings, ServiceError> {
    let mut settings = current.clone();
    let mut fields = BTreeSet::new();
    for edit in selected {
        let Edit::Voice { role, id } = edit else {
            return Err(ServiceError::invalid("所选候选不是角色音色"));
        };
        if !voices
            .iter()
            .any(|voice| voice.id == *id && suggestions::voice::english_xunfei(voice))
        {
            return Err(ServiceError::conflict("音色目录已更新，请重新挑选"));
        }
        settings.role_voices.insert(role.clone(), id.clone());
        fields.insert(format!("role.{role}"));
    }
    let mut manuscript = job.manuscript.clone();
    crate::source::speakers::populate(&mut manuscript);
    let decisions = suggestions::voice::suggest(
        &manuscript,
        &mut voice_request(job, settings.clone()),
        voices,
        None,
    )?;
    if let Some(conflict) = decisions
        .iter()
        .find(|decision| fields.contains(&decision.field))
    {
        return Err(ServiceError::conflict(format!(
            "「{}」的音色与同组角色或固定音色重复，请换一项",
            conflict.evidence,
        )));
    }
    Ok(settings)
}
