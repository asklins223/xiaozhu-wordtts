use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wordtts_protocol::{
    EntryKind, EntryLookup, EntryLookupRequest, EntryReceipt, InputRunStatus, InputUnitState,
    InputUnitStatus, Job, ReconcileRequest, Stage, SystemInputRequest, SystemInputState,
    TextbookInputDraft,
};

use crate::error::ServiceError;
use crate::store::{Store, read_json, write_json};

mod auth;
mod feedback;
mod form;
mod pacing;
mod paper;
pub(crate) mod paper_catalog;
pub(crate) mod paper_options;
mod plan;
pub(crate) use plan::preview as preview_plan;
mod readback;
mod textbook;
pub(crate) mod textbook_catalog;

pub(super) fn title_routes() -> axum::Router<crate::StateData> {
    textbook::title_suggestion::routes()
}

pub(crate) fn review_figure_path(
    store: &Store,
    job: &Job,
    figure_id: u32,
) -> Result<std::path::PathBuf, ServiceError> {
    paper::preview_figure_path(store, job, figure_id).map_err(|error| {
        eprintln!("读取文稿配图失败：{error:#}");
        ServiceError::invalid("这张配图暂时无法预览")
    })
}

const STATE_FILE: &str = "system-input.json";

pub(super) struct RunControl {
    started: u64,
    stop: AtomicBool,
    automatic: bool,
}

impl RunControl {
    fn check(&self) -> Result<()> {
        ensure!(!self.stop.load(Ordering::Acquire), "录入已停止");
        Ok(())
    }
}

fn run_control(store: &Store, id: Uuid) -> Result<Arc<RunControl>> {
    store
        .input_runs
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .context("当前没有正在执行的录入任务")
}

pub(super) fn textbook_draft(job: &Job) -> Result<TextbookInputDraft, ServiceError> {
    plan::textbook_draft(job).map_err(|error| ServiceError::invalid(error.to_string()))
}

pub fn start(
    store: &Store,
    job: &Job,
    request: SystemInputRequest,
) -> Result<SystemInputState, ServiceError> {
    configure(store, job, request, PlanUpdate::Create)
}

#[derive(Clone, Copy)]
pub(super) enum PlanUpdate {
    Create,
    Revise { expected_input_version: u64 },
    Automatic,
}

pub(super) fn configure(
    store: &Store,
    job: &Job,
    request: SystemInputRequest,
    update: PlanUpdate,
) -> Result<SystemInputState, ServiceError> {
    let _guard = store.input_write.lock().unwrap();
    let (progress, _) = store.status(job.id)?;
    if job.version != request.expected_version || progress.version != job.version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    if job.stage != Stage::Accepted {
        return Err(ServiceError::conflict("请先确认音频"));
    }
    let mut previous = load(store, job.id).map_err(ServiceError::internal)?;
    match (update, previous.as_ref()) {
        (PlanUpdate::Create, Some(_)) => {
            return Err(ServiceError::conflict("这批音频已有系统录入任务"));
        }
        (PlanUpdate::Revise { .. }, None) => {
            return Err(ServiceError::not_found("系统录入任务不存在"));
        }
        (
            PlanUpdate::Revise {
                expected_input_version,
            },
            Some(previous),
        ) if previous.version != expected_input_version => {
            return Err(ServiceError::conflict("录入状态已更新，请刷新后继续"));
        }
        (_, Some(previous)) if previous.status.is_active() => {
            return Err(ServiceError::conflict("请等当前录入结束后再更新计划"));
        }
        _ => {}
    }
    let plan =
        plan::build(job, request).map_err(|error| ServiceError::invalid(error.to_string()))?;
    if let Some(previous) = &previous
        && !previous.consistent()
    {
        return Err(ServiceError::conflict(
            "历史录入条目与回执不符，请先核对原记录",
        ));
    }
    if let Some(previous) = &previous
        && previous.plan.payload_hash == plan.payload_hash
    {
        return Ok(previous.clone());
    }
    if let Some(previous) = &mut previous
        && plan.kind == EntryKind::Paper
    {
        plan::replan::align_paper_hashes(job, &plan, previous).map_err(ServiceError::internal)?;
        plan::replan::check_paper_revision(&plan, previous)?;
    }
    let units = plan::replan::units(&plan, previous.as_ref())?;
    let state = SystemInputState {
        version: previous.as_ref().map_or(1, |state| state.version + 1),
        run_id: previous
            .as_ref()
            .map_or_else(Uuid::new_v4, |state| state.run_id),
        status: rollup(&units),
        plan,
        units,
    };
    save(store, job.id, &state).map_err(ServiceError::internal)?;
    Ok(state)
}

pub(super) fn begin_run(
    store: &Store,
    job: &Job,
    expected_version: u64,
) -> Result<SystemInputState, ServiceError> {
    begin(store, job, expected_version, false)
}

pub(super) fn begin(
    store: &Store,
    job: &Job,
    expected_version: u64,
    automatic: bool,
) -> Result<SystemInputState, ServiceError> {
    let _guard = store.input_write.lock().unwrap();
    let (progress, generation) = store.status(job.id)?;
    let mut state = load(store, job.id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::not_found("系统录入任务不存在"))?;
    if state.version != expected_version {
        return Err(ServiceError::conflict("录入状态已更新，请刷新后继续"));
    }
    if progress.stage != Stage::Accepted
        || generation != job.generation
        || job.generation != state.plan.audio_revision
    {
        return Err(ServiceError::conflict("录入使用的音频已变更"));
    }
    if !state.consistent() {
        return Err(ServiceError::conflict("录入条目或回执缺失，请先核对原记录"));
    }
    if !state.can_run() {
        return Err(ServiceError::conflict("目前没有可开始录入的单元"));
    }
    if let wordtts_protocol::SystemInputConfig::Paper(config) = &state.plan.config {
        paper_options::recheck_saved_paper(store, job, config)?;
    }
    state.status = InputRunStatus::Running;
    save_update(store, job.id, &mut state).map_err(ServiceError::internal)?;
    store.input_runs.lock().unwrap().insert(
        job.id,
        Arc::new(RunControl {
            started: state.version,
            stop: AtomicBool::new(false),
            automatic,
        }),
    );
    Ok(state)
}

pub fn cancel(store: &Store, id: Uuid, version: u64) -> Result<SystemInputState, ServiceError> {
    let _guard = store.input_write.lock().unwrap();
    let mut state = load(store, id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::not_found("系统录入任务不存在"))?;
    let control =
        run_control(store, id).map_err(|error| ServiceError::conflict(error.to_string()))?;
    if !(control.started..=state.version).contains(&version) {
        return Err(ServiceError::conflict("录入状态已更新，请刷新后继续"));
    }
    if state.status != InputRunStatus::Running {
        return Err(ServiceError::conflict("当前没有正在执行的录入任务"));
    }
    state.status = InputRunStatus::Cancelling;
    save_update(store, id, &mut state).map_err(ServiceError::internal)?;
    control.stop.store(true, Ordering::Release);
    Ok(state)
}

pub(super) fn run(store: &Store, job: &Job, kind: EntryKind) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind {
        EntryKind::Paper => paper::run(store, job),
        EntryKind::Textbook => textbook::run(store, job),
    }))
    .unwrap_or_else(|_| Err(anyhow::anyhow!("录入任务意外中断")));
    if let Err(error) = &result {
        eprintln!("任务 {} 录入失败：{error:#}", job.id);
    }
    if let Err(error) = finish_run(store, job.id, result) {
        eprintln!("任务 {} 无法保存录入结果：{error:#}", job.id);
    }
}

pub fn load(store: &Store, id: Uuid) -> Result<Option<SystemInputState>> {
    let path = state_path(store, id);
    match read_json(&path) {
        Ok(state) => Ok(Some(state)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn save(store: &Store, id: Uuid, state: &SystemInputState) -> Result<()> {
    write_json(&state_path(store, id), state)?;
    store.note_input_status(id, state);
    Ok(())
}

pub(super) fn state_path(store: &Store, id: Uuid) -> std::path::PathBuf {
    store.job_dir(id).join(STATE_FILE)
}

fn finish_run(store: &Store, id: Uuid, result: Result<()>) -> Result<SystemInputState> {
    let _guard = store.input_write.lock().unwrap();
    store.input_runs.lock().unwrap().remove(&id);
    let mut state = load(store, id)?.context("系统录入任务不存在")?;
    let stopped = matches!(
        state.status,
        InputRunStatus::Cancelling | InputRunStatus::Cancelled
    );
    let error = result.err().map(|error| format!("{error:#}"));
    for unit in &mut state.units {
        if unit.status == InputUnitStatus::Submitted {
            unit.status = InputUnitStatus::NeedsReconcile;
            unit.error = Some("录入在保存边界中断，请核对平台记录".into());
        } else {
            if unit.status == InputUnitStatus::InFlight {
                unit.status = InputUnitStatus::Pending;
                unit.error = None;
            }
            if !stopped
                && unit.status.can_attempt()
                && let Some(error) = &error
            {
                unit.status = InputUnitStatus::FailedRetryable;
                unit.error = Some(error.clone());
            }
        }
    }
    state.status = finish_status(&state.units, stopped);
    save_update(store, id, &mut state)?;
    Ok(state)
}

fn save_update(store: &Store, id: Uuid, state: &mut SystemInputState) -> Result<()> {
    state.version += 1;
    save(store, id, state)
}

pub(super) fn browser_disconnected(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_lowercase();
    [
        "cdp",
        "connection reset",
        "connection closed",
        "websocket",
        "browser",
        "chromium",
        "连接外部浏览器",
        "浏览器调试端口",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

pub fn mark_in_flight(store: &Store, id: Uuid, unit_id: &str) -> Result<()> {
    update_unit(store, id, unit_id, |_, unit| {
        ensure!(unit.status.can_attempt(), "条目当前不可重试");
        unit.status = InputUnitStatus::InFlight;
        unit.attempts += 1;
        unit.error = None;
        Ok(())
    })
}

pub fn mark_submitted(store: &Store, id: Uuid, unit_id: &str) -> Result<()> {
    update_unit(store, id, unit_id, |status, unit| {
        ensure!(status == InputRunStatus::Running, "录入已停止");
        ensure!(unit.status == InputUnitStatus::InFlight, "录入单元尚未开始");
        unit.status = InputUnitStatus::Submitted;
        Ok(())
    })
}

fn observe_record(store: &Store, id: Uuid, unit_id: &str, record_id: &str) -> Result<()> {
    update_unit(store, id, unit_id, |_, unit| {
        ensure!(
            unit.status == InputUnitStatus::Submitted,
            "录入单元尚未提交"
        );
        ensure!(
            unit.observed_record_id
                .as_deref()
                .is_none_or(|known| known == record_id),
            "平台返回了不同的录入编号"
        );
        unit.observed_record_id = Some(record_id.to_owned());
        Ok(())
    })
}

pub fn mark_confirmed(store: &Store, id: Uuid, unit_id: &str, receipt: EntryReceipt) -> Result<()> {
    update_unit(store, id, unit_id, |_, unit| {
        ensure!(
            unit.status == InputUnitStatus::Submitted,
            "录入单元尚未提交"
        );
        ensure!(
            unit.observed_record_id
                .as_deref()
                .is_none_or(|known| known == receipt.external_record_id),
            "回执的平台编号与本次录入不一致"
        );
        unit.status = InputUnitStatus::Confirmed;
        unit.observed_record_id = None;
        unit.external_draft = false;
        unit.receipt = Some(receipt);
        unit.error = None;
        Ok(())
    })
}

fn record_unit_error(store: &Store, id: Uuid, unit_id: &str, error: &anyhow::Error) -> Result<()> {
    update_unit(store, id, unit_id, |status, unit| {
        match unit.status {
            InputUnitStatus::Submitted => unit.status = InputUnitStatus::NeedsReconcile,
            InputUnitStatus::InFlight if status == InputRunStatus::Cancelling => {
                unit.status = InputUnitStatus::Pending;
                unit.error = None;
                return Ok(());
            }
            InputUnitStatus::InFlight => unit.status = InputUnitStatus::FailedRetryable,
            _ => anyhow::bail!("录入单元尚未开始"),
        }
        unit.error = Some(format!("{error:#}"));
        Ok(())
    })
}

pub fn reconcile(
    store: &Store,
    id: Uuid,
    request: ReconcileRequest,
) -> Result<SystemInputState, ServiceError> {
    let _guard = store.input_write.lock().unwrap();
    let mut state = load(store, id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::not_found("系统录入任务不存在"))?;
    if state.version != request.expected_version {
        return Err(ServiceError::conflict("录入状态已更新，请刷新后继续"));
    }
    if state.status.is_active() {
        return Err(ServiceError::conflict("请等当前录入结束后再核对"));
    }
    if let Some(record) = request
        .external_record_id
        .as_deref()
        .and_then(valid_record_id)
        && state.units.iter().any(|other| {
            other.unit.id != request.unit_id
                && (other.observed_record_id.as_deref() == Some(record)
                    || other
                        .receipt
                        .as_ref()
                        .is_some_and(|receipt| receipt.external_record_id == record))
        })
    {
        return Err(ServiceError::conflict(
            "该平台编号已经关联到本任务的其他条目",
        ));
    }
    let unit = state
        .units
        .iter_mut()
        .find(|unit| unit.unit.id == request.unit_id)
        .ok_or_else(|| ServiceError::not_found("录入条目不存在"))?;
    if unit.status != InputUnitStatus::NeedsReconcile {
        return Err(ServiceError::conflict("条目不需要核对"));
    }
    if request.resume_existing {
        let record = request
            .external_record_id
            .as_deref()
            .and_then(valid_record_id)
            .ok_or_else(|| ServiceError::invalid("请输入要接续的平台编号"))?;
        if request.not_submitted
            || (unit.observed_record_id.is_none() && !unit.external_draft)
            || unit
                .observed_record_id
                .as_deref()
                .is_some_and(|known| known != record)
        {
            return Err(ServiceError::invalid("请核对要接续的原平台记录"));
        }
        unit.observed_record_id = Some(record.into());
        unit.status = InputUnitStatus::FailedRetryable;
        unit.error = Some("可继续录入原记录".into());
    } else if request.not_submitted {
        unit.status = InputUnitStatus::FailedRetryable;
        unit.error = Some("已确认平台无记录，可重试".into());
        if unit.external_draft && unit.receipt.is_some() {
            return Err(ServiceError::conflict("原记录已有回执，请核对其平台编号"));
        }
        unit.observed_record_id = None;
        unit.external_draft = false;
    } else {
        let external_record_id = request
            .external_record_id
            .as_deref()
            .and_then(valid_record_id)
            .ok_or_else(|| ServiceError::invalid("请输入有效的平台编号"))?;
        if unit
            .observed_record_id
            .as_deref()
            .is_some_and(|known| known != external_record_id)
        {
            return Err(ServiceError::invalid("请核对本次录入对应的平台编号"));
        }
        let evidence = format!("{}|{}", unit.unit.id, external_record_id);
        unit.receipt = Some(EntryReceipt {
            canonical_key: unit.unit.id.clone(),
            evidence_hash: hash_bytes(evidence.as_bytes()),
            external_record_id: external_record_id.to_owned(),
            verified_at: now(),
            manual: true,
        });
        unit.status = InputUnitStatus::Confirmed;
        unit.observed_record_id = None;
        unit.external_draft = false;
        unit.error = None;
    }
    state.status = rollup(&state.units);
    save_update(store, id, &mut state).map_err(ServiceError::internal)?;
    Ok(state)
}

fn valid_record_id(value: &str) -> Option<&str> {
    let id = value.trim();
    (!id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)).then_some(id)
}

fn lookup_names<'a>(
    plan: &'a wordtts_protocol::SystemInputPlan,
    unit: &wordtts_protocol::EntryUnit,
    name: &'a str,
) -> Vec<&'a str> {
    let mut names = vec![name];
    if let wordtts_protocol::SystemInputConfig::Textbook(book) = &plan.config
        && let Some(record) = book.units.iter().find(|record| record.unit_id == unit.id)
        && !record.name_en.trim().is_empty()
        && record.name_en.trim() != name.trim()
    {
        names.push(record.name_en.trim());
    }
    names
}

fn preflight(
    store: &Store,
    job: &Job,
    page: &mut crate::browser::Page<'_>,
    url: &str,
    plan: &wordtts_protocol::SystemInputPlan,
    unit: &wordtts_protocol::EntryUnit,
) -> Result<bool> {
    let name = plan.searchable_name(unit).context("缺少平台检索名称")?;
    let names = lookup_names(plan, unit, &name);
    let result = readback::lookup_names_at(page, url, plan.kind, &names)?;
    crate::automation::workflow::platform_checked(store, job, &unit.id, &result)?;
    let (record, message) = match result {
        EntryLookup::NotFound => return Ok(true),
        EntryLookup::Found {
            record_id: Some(record),
        } => (
            Some(record),
            "平台已有同名候选，请核对所属教材或试卷信息与内容后绑定",
        ),
        EntryLookup::Found { record_id: None } => (None, "同名记录缺少编号，请在平台核对"),
        EntryLookup::MultipleMatches => (None, "平台有多条同名记录，请在平台核对"),
        EntryLookup::Incomplete => (None, "平台搜索结果不完整，请核对后继续"),
    };
    update_unit(store, job.id, &unit.id, |status, unit| {
        ensure!(
            status == InputRunStatus::Running && unit.status.can_attempt(),
            "录入已停止"
        );
        unit.status = InputUnitStatus::NeedsReconcile;
        unit.observed_record_id = record;
        unit.external_draft = true;
        unit.error = Some(message.into());
        Ok(())
    })?;
    Ok(false)
}

fn preflight_batch(
    store: &Store,
    job: &Job,
    page: &mut crate::browser::Page<'_>,
    url: &str,
    state: &SystemInputState,
) -> Result<bool> {
    let mut clear = true;
    for unit in &state.units {
        if needs_preflight(unit) {
            page.check_control()?;
            if !preflight(store, job, page, url, &state.plan, &unit.unit)? {
                clear = false;
            }
        }
    }
    Ok(clear)
}

pub(super) fn has_preflight_candidates(state: &SystemInputState) -> bool {
    state.units.iter().any(needs_preflight)
}

fn needs_preflight(unit: &InputUnitState) -> bool {
    unit.status.can_attempt()
        && unit.observed_record_id.is_none()
        && (unit.attempts > 0 || unit.external_draft)
}

pub(super) fn lookup(
    store: &Store,
    id: Uuid,
    request: EntryLookupRequest,
) -> Result<EntryLookup, ServiceError> {
    let state = load(store, id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::not_found("系统录入任务不存在"))?;
    if state.version != request.expected_version || state.status.is_active() {
        return Err(ServiceError::conflict("录入状态已更新，请刷新后核对"));
    }
    let unit = state
        .units
        .iter()
        .find(|unit| unit.unit.id == request.unit_id)
        .ok_or_else(|| ServiceError::not_found("录入条目不存在"))?;
    let name = state
        .plan
        .searchable_name(&unit.unit)
        .ok_or_else(|| ServiceError::invalid("缺少平台检索名称"))?;
    let names = lookup_names(&state.plan, &unit.unit, &name);
    readback::lookup(store, state.plan.kind, &names).map_err(|error| {
        eprintln!("平台名称查询失败：{error:#}");
        ServiceError::invalid("无法取得平台查询结果，请检查登录状态后重试")
    })
}

pub(super) fn recover_file(path: &Path) -> Result<Option<InputRunStatus>> {
    if !path.is_file() {
        return Ok(None);
    }
    let mut state: SystemInputState = read_json(path)?;
    let mut changed = state.status.is_active();
    for unit in &mut state.units {
        match unit.status {
            InputUnitStatus::InFlight => {
                unit.status = InputUnitStatus::Pending;
                unit.error = None;
                changed = true;
            }
            InputUnitStatus::Submitted => {
                unit.status = InputUnitStatus::NeedsReconcile;
                unit.error = Some("上次录入在提交边界附近中断，需要核对".into());
                changed = true;
            }
            _ => {}
        }
    }
    if changed {
        state.version += 1;
        let stopped = matches!(
            state.status,
            InputRunStatus::Cancelling | InputRunStatus::Cancelled
        );
        state.status = finish_status(&state.units, stopped);
        write_json(path, &state)?;
    }
    Ok(Some(state.status))
}

fn update_unit(
    store: &Store,
    id: Uuid,
    unit_id: &str,
    change: impl FnOnce(InputRunStatus, &mut InputUnitState) -> Result<()>,
) -> Result<()> {
    let _guard = store.input_write.lock().unwrap();
    let mut state = load(store, id)?.context("系统录入任务不存在")?;
    let unit = state
        .units
        .iter_mut()
        .find(|unit| unit.unit.id == unit_id)
        .context("录入条目不存在")?;
    ensure!(
        state.status == InputRunStatus::Running
            || (state.status == InputRunStatus::Cancelling
                && matches!(
                    unit.status,
                    InputUnitStatus::InFlight | InputUnitStatus::Submitted
                )),
        "录入任务已停止"
    );
    change(state.status, unit)?;
    save_update(store, id, &mut state)
}

fn finish_status(units: &[InputUnitState], stopped: bool) -> InputRunStatus {
    let status = rollup(units);
    if stopped
        && !matches!(
            status,
            InputRunStatus::Succeeded | InputRunStatus::Ambiguous
        )
    {
        InputRunStatus::Cancelled
    } else {
        status
    }
}

fn rollup(units: &[InputUnitState]) -> InputRunStatus {
    if units
        .iter()
        .any(|unit| unit.status == InputUnitStatus::NeedsReconcile)
    {
        InputRunStatus::Ambiguous
    } else if units
        .iter()
        .all(|unit| unit.status == InputUnitStatus::Confirmed)
    {
        InputRunStatus::Succeeded
    } else if units
        .iter()
        .all(|unit| unit.status == InputUnitStatus::Pending)
    {
        InputRunStatus::Ready
    } else if units
        .iter()
        .any(|unit| unit.status == InputUnitStatus::Confirmed)
    {
        InputRunStatus::Partial
    } else {
        InputRunStatus::Failed
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests;
