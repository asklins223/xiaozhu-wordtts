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
mod readback;
mod textbook;
pub(crate) mod textbook_catalog;

const STATE_FILE: &str = "system-input.json";

pub(super) struct RunControl {
    started: u64,
    stop: AtomicBool,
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
    if job.stage != Stage::Accepted {
        return Err(ServiceError::conflict("请先确认音频"));
    }
    plan::textbook_draft(job).map_err(|error| ServiceError::invalid(error.to_string()))
}

pub fn start(
    store: &Store,
    job: &Job,
    request: SystemInputRequest,
) -> Result<SystemInputState, ServiceError> {
    if job.stage != Stage::Accepted {
        return Err(ServiceError::conflict("请先确认音频"));
    }
    let _guard = store.input_write.lock().unwrap();
    if load(store, job.id)
        .map_err(ServiceError::internal)?
        .is_some()
    {
        return Err(ServiceError::conflict("这批音频已有系统录入任务"));
    }
    let plan =
        plan::build(job, request).map_err(|error| ServiceError::invalid(error.to_string()))?;
    let units = plan
        .units
        .iter()
        .map(|unit| InputUnitState {
            unit: unit.clone(),
            status: InputUnitStatus::Pending,
            attempts: 0,
            error: None,
            observed_record_id: None,
            receipt: None,
        })
        .collect();
    let state = SystemInputState {
        version: 1,
        run_id: Uuid::new_v4(),
        status: InputRunStatus::Ready,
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
    let _guard = store.input_write.lock().unwrap();
    let mut state = load(store, job.id)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::not_found("系统录入任务不存在"))?;
    if state.version != expected_version {
        return Err(ServiceError::conflict("录入状态已更新，请刷新后继续"));
    }
    if job.stage != Stage::Accepted || job.generation != state.plan.audio_revision {
        return Err(ServiceError::conflict("录入使用的音频已变更"));
    }
    if !state.can_run() {
        return Err(ServiceError::conflict("目前没有可开始录入的单元"));
    }
    state.status = InputRunStatus::Running;
    save_update(store, job.id, &mut state).map_err(ServiceError::internal)?;
    store.input_runs.lock().unwrap().insert(
        job.id,
        Arc::new(RunControl {
            started: state.version,
            stop: AtomicBool::new(false),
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
    let path = store.job_dir(id).join(STATE_FILE);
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
    write_json(&store.job_dir(id).join(STATE_FILE), state)
}

fn finish_run(store: &Store, id: Uuid, result: Result<()>) -> Result<SystemInputState> {
    let _guard = store.input_write.lock().unwrap();
    store.input_runs.lock().unwrap().remove(&id);
    let mut state = load(store, id)?.context("系统录入任务不存在")?;
    let stopped = matches!(
        state.status,
        InputRunStatus::Cancelling | InputRunStatus::Cancelled
    );
    let error = result.err().map(|error| error.to_string());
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
    let unit = state
        .units
        .iter_mut()
        .find(|unit| unit.unit.id == request.unit_id)
        .ok_or_else(|| ServiceError::not_found("录入条目不存在"))?;
    if unit.status != InputUnitStatus::NeedsReconcile {
        return Err(ServiceError::conflict("条目不需要核对"));
    }
    if request.resume_existing {
        if state.plan.kind != EntryKind::Paper
            || request.not_submitted
            || unit.observed_record_id.is_none()
            || unit.observed_record_id != request.external_record_id
        {
            return Err(ServiceError::invalid("只能继续录入本次已取得编号的试卷"));
        }
        unit.status = InputUnitStatus::FailedRetryable;
        unit.error = Some("可继续录入原试卷".into());
    } else if request.not_submitted {
        unit.status = InputUnitStatus::FailedRetryable;
        unit.error = Some("已确认平台无记录，可重试".into());
        unit.observed_record_id = None;
    } else {
        let external_record_id = request
            .external_record_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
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
        unit.error = None;
    }
    state.status = rollup(&state.units);
    save_update(store, id, &mut state).map_err(ServiceError::internal)?;
    Ok(state)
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
    readback::lookup(store, state.plan.kind, &name).map_err(|error| {
        eprintln!("平台名称查询失败：{error:#}");
        ServiceError::invalid("无法取得平台查询结果，请检查登录状态后重试")
    })
}

pub fn recover_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Ok(());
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
    Ok(())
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
