//! 预检只读取文稿和本地目录，不打开浏览器或下载模型。
use super::*;
use crate::speech::composite::submit;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use wordtts_protocol::{
    ClipOrigin, GenerationIntent, IssueKind, PlanIssue, SpeechCheck, WorkflowPlan,
};

pub(super) fn unchanged(
    store: &Store,
    id: Uuid,
    version: u64,
    seq: u64,
) -> Result<(), ServiceError> {
    if store.status(id)?.0.version != version || read_state(store, id)?.seq != seq {
        return Err(ServiceError::conflict("任务或草稿已变化，请刷新计划"));
    }
    Ok(())
}

pub(super) fn status(store: &Store, id: Uuid) -> Result<AutomationState, ServiceError> {
    let _guard = store.workflow_lock(id);
    let (stage, paused, input) = store.workflow_controls(id)?;
    let cached = store.workflow_cache.lock().unwrap().get(&id).cloned();
    let mut state = match cached {
        Some(state) => state,
        None => {
            let state = read_state(store, id)?;
            store
                .workflow_cache
                .lock()
                .unwrap()
                .insert(id, state.clone());
            state
        }
    };
    state.pending_speech =
        submit::outstanding(&store.root, id).map_err(|e| ServiceError::conflict(e.to_string()))?;
    state.actions = state.available_actions(stage, paused, input);
    Ok(state)
}

pub(super) async fn check(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(check): Json<SpeechCheck>,
) -> ApiResult<Json<Option<String>>> {
    let _permit = state
        .speech_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("请等待正在进行的讯飞操作完成"))?;
    blocking(move || {
        let _permit = _permit;
        drop(manual(&state.store, id)?);
        state.store.status(id)?;
        submit::reconcile(&state.store.root, id, check)
            .map(Json)
            .map_err(|e| ServiceError::conflict(e.to_string()))
    })
    .await
}

pub(super) async fn preview(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<AutomationRunRequest>,
) -> ApiResult<Json<WorkflowPlan>> {
    blocking(move || {
        let job = state.store.read(id)?;
        let journal = load(&state.store, id)?;
        build(&state, &job, &journal, &request).map(Json)
    })
    .await
}

fn issue(kind: IssueKind, field: impl Into<String>, message: impl Into<String>) -> PlanIssue {
    PlanIssue {
        kind,
        field: field.into(),
        message: message.into(),
    }
}

pub(super) fn recheck_input(
    store: &Store,
    job: &Job,
    journal: &mut Journal,
) -> Result<(), ServiceError> {
    if !journal
        .state
        .run
        .as_ref()
        .is_some_and(|run| run.blocker == Some(AutomationBlocker::Input))
    {
        return Ok(());
    }
    let Some(kind) = suggestions::input::kind(job) else {
        return Ok(());
    };
    let input = catalog::suggest(
        store,
        job,
        kind,
        journal.state.draft.clone(),
        journal.state.paper_category_confirmed,
        None,
    )?;
    let run = journal.state.run.as_mut().unwrap();
    run.message = input
        .waiting
        .or_else(|| input.refresh_catalog.then(|| "请先同步乐学目录".to_owned()))
        .or_else(|| {
            system_input::preview_plan(
                job,
                SystemInputRequest {
                    expected_version: job.version,
                    kind,
                    config: input.config,
                },
            )
            .err()
            .map(|e| e.to_string())
        });
    if run.message.is_none() {
        run.blocker = None;
        run.message = Some("录入配置已更新，请核对执行计划".into());
    }
    Ok(())
}

pub(super) fn recheck_voice(
    state: &StateData,
    job: &Job,
    journal: &mut Journal,
) -> Result<(), ServiceError> {
    if !journal
        .state
        .run
        .as_ref()
        .is_some_and(|run| run.blocker == Some(AutomationBlocker::Voices))
    {
        return Ok(());
    }
    let mut request = review::voice_request(
        job,
        journal
            .state
            .voice_draft
            .as_ref()
            .map_or_else(|| job.settings.clone(), |draft| draft.settings.clone()),
    );
    let mut manuscript = job.manuscript.clone();
    crate::source::speakers::populate(&mut manuscript);
    let decisions = suggestions::voice::suggest(
        &manuscript,
        &mut request,
        &state.voices.read().unwrap(),
        None,
    )?;
    let run = journal.state.run.as_mut().unwrap();
    if let Some(d) = decisions.iter().find(|d| d.requires_voice_confirmation()) {
        run.message = Some(format!("请为「{}」确认音色", d.evidence));
    } else {
        run.blocker = None;
        run.message = Some("音色已更新，请核对执行计划".into());
    }
    Ok(())
}

fn validate(job: &Job, request: &AutomationRunRequest) -> Result<(), ServiceError> {
    let g = &request.generation;
    if job.archived || g.expected_version != job.version {
        return Err(ServiceError::conflict("任务已更新或归档，请刷新后继续"));
    }
    let segments = &job.manuscript.segments;
    if segments.len() != g.segments.len()
        || !g.segments.iter().any(|s| s.included)
        || segments.iter().zip(&g.segments).any(|(a, b)| a.id != b.id)
    {
        return Err(ServiceError::invalid(
            "段落选择与文稿不一致，或尚未选择朗读段落",
        ));
    }
    if job.stage == Stage::Generating {
        if request.adopt_generation != Some(job.generation)
            || job.settings != g.settings
            || g.intent != GenerationIntent::RefreshChanged
            || job.generation_paused
            || segments
                .iter()
                .zip(&g.segments)
                .any(|(a, b)| a.included != b.included)
        {
            return Err(ServiceError::conflict(
                "接管需要相同批次、朗读设置和段落。已暂停的任务请先手动恢复",
            ));
        }
    } else if request.adopt_generation.is_some() {
        return Err(ServiceError::conflict("原生成已结束，请重新核对计划"));
    }
    Ok(())
}

pub(super) fn build(
    state: &StateData,
    job: &Job,
    journal: &Journal,
    request: &AutomationRunRequest,
) -> Result<WorkflowPlan, ServiceError> {
    validate(job, request)?;
    let store = &state.store;
    let mut generation = request.generation.clone();
    let mut source = job.clone();
    store.restore_review_paragraphs(&mut source)?;
    for (s, edit) in source
        .manuscript
        .segments
        .iter_mut()
        .zip(&generation.segments)
    {
        s.included = edit.included;
    }
    let mut issues = Vec::new();
    let voices = state.voices.read().unwrap().clone();
    let outstanding = submit::outstanding(&store.root, job.id)
        .map_err(|e| ServiceError::conflict(e.to_string()))?;
    for item in &outstanding {
        if item.works_id.is_none() {
            issues.push(issue(
                IssueKind::Reconciliation,
                item.name.clone(),
                format!("请先核对讯飞作品「{}」", item.name),
            ));
        }
    }
    let original_retry = job.stage == Stage::Failed
        && !job.voice_snapshot.is_empty()
        && job.settings == generation.settings
        && generation.intent == GenerationIntent::RefreshChanged
        && job
            .manuscript
            .segments
            .iter()
            .zip(&generation.segments)
            .all(|(s, e)| s.included == e.included);
    if matches!(job.stage, Stage::Draft | Stage::Failed)
        && outstanding.is_empty()
        && !original_retry
    {
        crate::source::speakers::populate(&mut source.manuscript);
        for d in suggestions::voice::suggest(&source.manuscript, &mut generation, &voices, None)? {
            if d.requires_voice_confirmation() {
                let hint = if d.candidates.is_empty() {
                    "无可用音色，请刷新目录或调整同组角色"
                } else {
                    "请在朗读设置中选择"
                };
                issues.push(issue(
                    IssueKind::Voice,
                    d.field,
                    format!("为「{}」确认音色 · {hint}", d.evidence),
                ));
            }
        }
    }
    let mut new_batches = Vec::new();
    let mut retained = Vec::new();
    let mut recordings = Vec::new();
    let prepared = if job.stage == Stage::Generating {
        Some(job.clone())
    } else {
        match jobs::preview(store, job.clone(), generation.clone(), &voices) {
            Ok((snapshot, resume)) => {
                if snapshot.stage == Stage::Generating {
                    generation.settings = snapshot.settings.clone();
                    match jobs::planned_batches(store, &snapshot, resume) {
                        Ok(batches) => new_batches = batches,
                        Err(e) => issues.push(issue(
                            if outstanding.is_empty() {
                                IssueKind::Voice
                            } else {
                                IssueKind::Reconciliation
                            },
                            "batches",
                            e.to_string(),
                        )),
                    }
                }
                Some(snapshot)
            }
            Err(error) => {
                issues.push(issue(
                    if outstanding.is_empty() {
                        IssueKind::Voice
                    } else {
                        IssueKind::Reconciliation
                    },
                    "audio",
                    error.message,
                ));
                None
            }
        }
    };
    if let Some(snapshot) = &prepared {
        for clip in &snapshot.audio {
            retained.push(clip.segment_id);
            if clip.origin == ClipOrigin::Imported {
                recordings.push(clip.segment_id);
            }
        }
    }
    // Keep response order stable while indexing repeated membership checks.
    let retained_ids: HashSet<_> = retained.iter().copied().collect();
    let scheduled = generation
        .segments
        .iter()
        .filter(|s| s.included && !retained_ids.contains(&s.id))
        .map(|s| s.id)
        .collect();
    let mut units = Vec::new();
    let mut receipts = Vec::new();
    let mut config = None;
    let previous = system_input::load(store, job.id).map_err(ServiceError::internal)?;
    if request.goal == AutomationGoal::Platform {
        let kind = suggestions::input::kind(job)
            .ok_or_else(|| ServiceError::invalid("此文稿只支持音频交付"))?;
        let draft = journal
            .state
            .draft
            .clone()
            .or_else(|| previous.as_ref().map(|i| i.plan.config.clone()));
        let manual = journal.state.paper_category_confirmed
            || previous
                .as_ref()
                .is_some_and(|i| i.plan.kind == EntryKind::Paper);
        let suggestion = catalog::suggest(store, &source, kind, draft, manual, None)?;
        if suggestion.refresh_catalog {
            let message = match kind {
                EntryKind::Paper => "请先同步乐学试卷模板",
                EntryKind::Textbook => "请先同步乐学教材目录和课名",
            };
            issues.push(issue(IssueKind::Catalog, "catalog", message));
        }
        if let Some(reason) = suggestion.waiting {
            issues.push(issue(IssueKind::Input, "input", reason));
        }
        if previous
            .as_ref()
            .is_some_and(|i| i.status == InputRunStatus::Ambiguous || i.status.is_active())
        {
            issues.push(issue(
                IssueKind::Reconciliation,
                "input",
                "请先等待录入完成或核对原平台记录",
            ));
        }
        let target = suggestion.config;
        match &target {
            SystemInputConfig::Textbook(book) => {
                for (n, u) in book.units.iter().enumerate() {
                    if u.name_zh.trim().is_empty()
                        || u.name_en.trim().is_empty()
                        || u.lesson.trim().is_empty()
                    {
                        issues.push(issue(
                            IssueKind::Input,
                            &u.unit_id,
                            format!("第 {} 篇 · 请补全中英文课名和课时", n + 1),
                        ));
                    }
                }
            }
            SystemInputConfig::Paper(paper) => {
                for check in [
                    paper.validate_name(),
                    paper.validate_year(),
                    paper.validate_duration(),
                    paper.validate_region(),
                    paper.validate_entry_mode(),
                ] {
                    if let Err(msg) = check {
                        issues.push(issue(IssueKind::Input, "paper", msg));
                    }
                }
                if paper.entry_mode.is_whole()
                    && let Err(msg) = paper.validate_template()
                {
                    issues.push(issue(IssueKind::Input, "paper.template", msg));
                }
                for (key, label, value) in [
                    ("paper.year", "年份", paper.year),
                    ("paper.duration", "时长（分钟）", paper.answer_time_minutes),
                ] {
                    if !suggestion
                        .decisions
                        .iter()
                        .any(|d| d.field == key && d.applied)
                        && !journal.explicitly_selected(key, &value.to_string())
                    {
                        issues.push(issue(
                            IssueKind::Notice,
                            key,
                            format!("{label} {value} · 可能为默认值，提交前请核对"),
                        ));
                    }
                }
                if let Err(error) =
                    system_input::paper_options::validate_target(store, &source, paper)
                {
                    issues.push(issue(IssueKind::Input, "paper.target", error.message));
                }
            }
        }
        match system_input::preview_plan(
            &source,
            SystemInputRequest {
                expected_version: job.version,
                kind,
                config: target.clone(),
            },
        ) {
            Ok(input) => {
                if let Some(old) = &previous {
                    if !old.consistent() {
                        issues.push(issue(
                            IssueKind::Reconciliation,
                            "receipt",
                            "历史回执与录入单元不符，请先核对原记录",
                        ));
                    } else {
                        for unit in old
                            .units
                            .iter()
                            .filter(|unit| unit.may_have_platform_record())
                        {
                            let key = &unit.unit.id;
                            if !input.unit_payloads.contains_key(key)
                                || kind == EntryKind::Paper
                                    && (old.plan.unit_payloads.get(key)
                                        != input.unit_payloads.get(key)
                                        || unit
                                            .unit
                                            .segment_ids
                                            .iter()
                                            .any(|id| !retained_ids.contains(id)))
                            {
                                issues.push(issue(
                                    IssueKind::Reconciliation,
                                    key,
                                    format!(
                                        "「{}」可能已保存，不能移除或替换已录入的试卷内容",
                                        unit.unit.title
                                    ),
                                ));
                            }
                        }
                    }
                }
                // current_for validates the entire receipt list. Do this once per plan.
                let current = previous.as_ref().filter(|state| state.current_for(job));
                let confirmed: HashMap<_, _> = current
                    .into_iter()
                    .flat_map(|state| &state.units)
                    .filter(|u| u.status == wordtts_protocol::InputUnitStatus::Confirmed)
                    .filter_map(|unit| Some((unit.unit.id.as_str(), unit.receipt.as_ref()?)))
                    .collect();
                receipts = input
                    .units
                    .iter()
                    .map(|unit| {
                        let old = current?;
                        if !unit.segment_ids.iter().all(|id| retained_ids.contains(id))
                            || input.unit_payloads.get(&unit.id)
                                != old.plan.unit_payloads.get(&unit.id)
                        {
                            return None;
                        }
                        confirmed.get(unit.id.as_str()).copied().cloned()
                    })
                    .collect();
                units = input
                    .units
                    .iter()
                    .map(|u| {
                        input
                            .searchable_name(u)
                            .map(|x| x.into_owned())
                            .unwrap_or_else(|| u.title.clone())
                    })
                    .collect();
            }
            Err(error) => issues.push(issue(IssueKind::Input, "units", error.to_string())),
        }
        // 目录未就绪时，还不能选择模板。忽略同一个缺失字段在单元预检中的连带报错。
        if suggestion.refresh_catalog
            && let SystemInputConfig::Paper(paper) = &target
            && paper.entry_mode.is_whole()
            && let Err(missing) = paper.validate_template()
        {
            issues.retain(|i| i.kind != IssueKind::Input || i.message != missing);
        }
        config = Some(target);
    }
    let mut seen = std::collections::BTreeSet::new();
    issues.retain(|i| seen.insert(i.message.clone()));
    issues.sort_by_key(|item| item.kind == IssueKind::Notice);
    let mut plan = WorkflowPlan {
        new_batches,
        receipts,
        plan_id: String::new(),
        job_version: job.version,
        draft_revision: journal.state.draft_revision,
        goal: request.goal,
        retained,
        recordings,
        scheduled,
        units,
        issues,
        config,
        settings: generation.settings,
    };
    let payload = serde_json::to_vec(&(
        job.id,
        &job.manuscript,
        job.generation,
        &job.audio,
        &journal.state.voice_draft,
        &request.generation,
        request.adopt_generation,
        &plan,
        previous.as_ref().map(|p| p.version),
        &outstanding,
    ))
    .map_err(ServiceError::internal)?;
    plan.plan_id = Sha256::digest(payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(plan)
}
