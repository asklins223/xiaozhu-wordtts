use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationPhase, AutomationRun, AutomationState, AutomationStatus, EntryLookup, EntryReceipt,
    InputUnitStatus, Job, PaperChoice, SegmentEdit, Stage, SystemInputConfig, SystemInputState,
    VoiceSettings,
};

use super::super::suggestions::Decision;
use crate::store::{Store, read_json, write_bytes};

mod training;

const VERSION: u32 = 2;
pub(in crate::automation) const FILE: &str = "automation.json";
pub(in crate::automation) const CONTEXT_DIR: &str = "automation-context";
const AUDIO_DIR: &str = "automation-audio";

mod storage;
pub(crate) use storage::PageCache;

#[derive(Default, Deserialize, Serialize)]
struct Records {
    commands: BTreeMap<Uuid, String>,
    results: BTreeMap<Uuid, AutomationRun>,
    events: Vec<Event>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Journal {
    schema_version: u32,
    pub(super) state: AutomationState,
    pages: Vec<storage::Page>,
    #[serde(flatten)]
    recent: Records,
    #[serde(skip)]
    history: Vec<std::sync::Arc<storage::Sealed>>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            schema_version: VERSION,
            state: AutomationState::default(),
            recent: Records::default(),
            pages: Vec::new(),
            history: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Event {
    id: Uuid,
    at_ms: u64,
    run_id: Option<Uuid>,
    job_version: u64,
    audio_revision: u64,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Action {
    Started {
        plan_id: String,
        submission: wordtts_protocol::SubmissionPolicy,
        intent: wordtts_protocol::GenerationIntent,
        goal: wordtts_protocol::AutomationGoal,
        resumed_from: Option<Uuid>,
        source_sha256: String,
        context: String,
        selection: Vec<SegmentEdit>,
        voice_settings: VoiceSettings,
        checkpoint: Checkpoint,
    },
    StopRequested {
        phase: AutomationPhase,
        checkpoint: Checkpoint,
    },
    Ended {
        status: AutomationStatus,
        phase: AutomationPhase,
        checkpoint: Checkpoint,
    },
    Suggestion {
        decision: Decision,
    },
    GenerationPrepared {
        settings: String,
        retained_segments: Vec<u32>,
        scheduled_segments: Vec<u32>,
    },
    ManualChoice {
        field: String,
        before: Option<String>,
        after: String,
        catalog: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        feedback: Vec<Feedback>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        shown_templates: Vec<PaperChoice>,
    },
    PlatformPreflight {
        unit_id: String,
        result: EntryLookup,
    },
    PlatformReconciled {
        input_version: u64,
        unit: Unit,
    },
    Configuration {
        context: String,
        input_version: u64,
    },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Feedback {
    field: String,
    previous: Option<String>,
    selected: Option<String>,
    suggestion_event_id: Option<Uuid>,
    accepted_suggestion: Option<bool>,
    explicit: bool,
}

#[derive(Default, Serialize)]
pub(crate) struct TrainingCoverage {
    events: usize,
    runs: usize,
    stop_requests: usize,
    saved_stops: usize,
    suggestions: usize,
    confirmed_suggestions: usize,
    changed_suggestions: usize,
    manual_field_choices: usize,
    automatic_completions: usize,
    platform_preflights: usize,
    automatic_platform_receipts: usize,
    manual_platform_receipts: usize,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Checkpoint {
    stage: Stage,
    included: Vec<u32>,
    audio: Vec<Clip>,
    input_version: Option<u64>,
    input: Vec<Unit>,
}

#[derive(Deserialize, Serialize)]
struct Clip {
    segment_id: u32,
    sha256: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Unit {
    id: String,
    status: InputUnitStatus,
    attempts: u32,
    receipt: Option<EntryReceipt>,
    platform_candidate: Option<String>,
}

impl From<&wordtts_protocol::InputUnitState> for Unit {
    fn from(unit: &wordtts_protocol::InputUnitState) -> Self {
        Self {
            id: unit.unit.id.clone(),
            status: unit.status,
            attempts: unit.attempts,
            receipt: unit.receipt.clone(),
            platform_candidate: unit.observed_record_id.clone(),
        }
    }
}

impl Checkpoint {
    pub(super) fn new(job: &Job, input: Option<&SystemInputState>) -> Self {
        Self {
            stage: job.stage,
            included: job
                .manuscript
                .segments
                .iter()
                .filter(|segment| segment.included)
                .map(|segment| segment.id)
                .collect(),
            audio: job
                .audio
                .iter()
                .map(|clip| Clip {
                    segment_id: clip.segment_id,
                    sha256: clip.sha256.clone(),
                })
                .collect(),
            input_version: input.map(|state| state.version),
            input: input
                .into_iter()
                .flat_map(|state| &state.units)
                .map(Unit::from)
                .collect(),
        }
    }
}

impl TrainingCoverage {
    pub(super) fn record_receipts(&mut self, input: Option<&SystemInputState>) {
        for receipt in input
            .into_iter()
            .flat_map(|state| &state.units)
            .filter(|unit| unit.status == InputUnitStatus::Confirmed)
            .filter_map(|unit| unit.receipt.as_ref())
        {
            if receipt.manual {
                self.manual_platform_receipts += 1;
            } else {
                self.automatic_platform_receipts += 1;
            }
        }
    }
}

impl Journal {
    fn records(&self) -> impl DoubleEndedIterator<Item = &Records> {
        self.history
            .iter()
            .map(|page| &page.records)
            .chain(std::iter::once(&self.recent))
    }

    fn events(&self) -> impl DoubleEndedIterator<Item = &Event> {
        self.records().flat_map(|records| &records.events)
    }

    /// Export one self-contained journal from the exact events used for labels.
    pub(super) fn snapshot(&self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            schema_version: u32,
            state: &'a AutomationState,
            pages: [storage::Page; 0],
            commands: BTreeMap<&'a Uuid, &'a String>,
            results: BTreeMap<&'a Uuid, &'a AutomationRun>,
            events: Vec<&'a Event>,
        }
        Ok(serde_json::to_vec(&Snapshot {
            schema_version: VERSION,
            state: &self.state,
            pages: [],
            commands: self.records().flat_map(|r| &r.commands).collect(),
            results: self.records().flat_map(|r| &r.results).collect(),
            events: self.events().collect(),
        })?)
    }

    pub(super) fn result(&self, id: Uuid) -> Option<&AutomationRun> {
        self.records()
            .rev()
            .find_map(|records| records.results.get(&id))
    }

    pub(super) fn finish_run(&mut self, run: AutomationRun) {
        self.recent.results.insert(run.id, run);
    }

    // 去重与业务事件分开。调用者只在命令执行成功后一同保存日志。
    pub(super) fn repeated(
        &mut self,
        id: Uuid,
        kind: &str,
        payload: &impl Serialize,
    ) -> Result<bool, crate::error::ServiceError> {
        use crate::error::ServiceError;
        let hash = digest(&serde_json::to_vec(&(kind, payload)).map_err(ServiceError::internal)?);
        if let Some(recorded) = self
            .records()
            .rev()
            .find_map(|block| block.commands.get(&id))
        {
            if &hash != recorded {
                return Err(ServiceError::conflict(
                    "请求编号已用于不同操作，请刷新后重试",
                ));
            }
            return Ok(true);
        }
        if self.contains(id) {
            return Err(ServiceError::conflict("请求编号已占用"));
        }
        self.recent.commands.insert(id, hash);
        Ok(false)
    }

    pub(super) fn current(&self, run_id: Uuid) -> Option<&AutomationRun> {
        self.state.run.as_ref().filter(|run| run.id == run_id)
    }

    pub(super) fn contains(&self, id: Uuid) -> bool {
        self.recent.events.iter().any(|event| event.id == id)
            || self.history.iter().any(|page| page.ids.contains(&id))
    }

    pub(super) fn record(&mut self, id: Uuid, job: &Job, action: Action) {
        if self.contains(id) {
            return;
        }
        self.recent.events.push(Event {
            id,
            at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            run_id: self.state.run.as_ref().map(|run| run.id),
            job_version: job.version,
            audio_revision: job.generation,
            action,
        });
    }

    pub(super) fn record_suggestion(&mut self, job: &Job, decision: Decision) -> bool {
        let run_id = self.state.run.as_ref().map(|run| run.id);
        if self
            .latest_suggestion(job.version, &decision.field)
            .is_some_and(|(event, previous)| event.run_id == run_id && previous == &decision)
        {
            return false;
        }
        self.record(Uuid::new_v4(), job, Action::Suggestion { decision });
        true
    }

    fn latest_suggestion(&self, job_version: u64, field: &str) -> Option<(&Event, &Decision)> {
        self.events().rev().find_map(|event| match &event.action {
            Action::Suggestion { decision }
                if event.job_version == job_version && decision.field == field =>
            {
                Some((event, decision))
            }
            _ => None,
        })
    }

    pub(super) fn has_model_input(&self, job_version: u64, field: &str) -> bool {
        self.latest_suggestion(job_version, field)
            .is_some_and(|(_, decision)| decision.model_input.is_some())
    }

    pub(super) fn feedback(
        &self,
        job_version: u64,
        field: String,
        previous: Option<String>,
        selected: Option<String>,
        explicit: bool,
    ) -> Feedback {
        let suggestion = self.latest_suggestion(job_version, &field);
        Feedback {
            field,
            previous,
            explicit,
            selected: selected.clone(),
            suggestion_event_id: suggestion.map(|(event, _)| event.id),
            accepted_suggestion: suggestion
                .and_then(|(_, decision)| decision.matches(selected.as_deref())),
        }
    }

    pub(super) fn input_feedback(
        &self,
        job_version: u64,
        explicit_field: &str,
        config: &SystemInputConfig,
    ) -> Vec<Feedback> {
        let prior = self
            .state
            .draft
            .as_ref()
            .map(config_values)
            .unwrap_or_default();
        let selected = config_values(config);
        selected
            .into_iter()
            .filter_map(|(field, value)| {
                let previous = prior.get(&field).cloned().flatten();
                let explicit = field == explicit_field
                    || explicit_field
                        .strip_prefix("paper:")
                        .is_some_and(|suffix| field.strip_prefix("paper.") == Some(suffix));
                (explicit || value != previous)
                    .then(|| self.feedback(job_version, field, previous, value, explicit))
            })
            .collect()
    }

    pub(super) fn reviewed_input_feedback(
        &self,
        job_version: u64,
        before: &SystemInputConfig,
        after: &SystemInputConfig,
        explicit: &BTreeSet<String>,
    ) -> Vec<Feedback> {
        let before = config_values(before);
        config_values(after)
            .into_iter()
            .filter_map(|(field, value)| {
                let previous = before.get(&field).cloned().flatten();
                let explicit = explicit.contains(&field);
                (explicit || value != previous)
                    .then(|| self.feedback(job_version, field, previous, value, explicit))
            })
            .collect()
    }

    pub(super) fn explicitly_selected(&self, field: &str, value: &str) -> bool {
        self.events()
            .rev()
            .filter_map(|event| match &event.action {
                Action::ManualChoice { feedback, .. } => Some(feedback),
                _ => None,
            })
            .flatten()
            .find(|choice| choice.field == field)
            .is_some_and(|choice| choice.explicit && choice.selected.as_deref() == Some(value))
    }

    pub(super) fn coverage(&self) -> TrainingCoverage {
        let mut result = TrainingCoverage {
            events: self.event_count(),
            ..Default::default()
        };
        for event in self.events() {
            match &event.action {
                Action::Started { .. } => result.runs += 1,
                Action::StopRequested { .. } => result.stop_requests += 1,
                Action::Ended {
                    status: AutomationStatus::Stopped,
                    ..
                } => result.saved_stops += 1,
                Action::Ended {
                    status: AutomationStatus::Completed,
                    ..
                } => result.automatic_completions += 1,
                Action::Suggestion { .. } => result.suggestions += 1,
                Action::ManualChoice { feedback, .. } => {
                    for choice in feedback.iter().filter(|choice| choice.explicit) {
                        result.manual_field_choices += 1;
                        match choice.accepted_suggestion {
                            Some(true) => result.confirmed_suggestions += 1,
                            Some(false) => result.changed_suggestions += 1,
                            None => {}
                        }
                    }
                }
                Action::PlatformPreflight { .. } => result.platform_preflights += 1,
                _ => {}
            }
        }
        result
    }

    pub(super) fn event_count(&self) -> usize {
        self.pages.iter().map(|page| page.count).sum::<usize>() + self.recent.events.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_a_selected_template_from_an_incidental_prefill() {
        let mut journal = Journal::default();
        let event = |value: &str, explicit| Event {
            id: Uuid::new_v4(),
            at_ms: 0,
            run_id: None,
            job_version: 1,
            audio_revision: 0,
            action: Action::ManualChoice {
                field: if explicit {
                    "paper.template"
                } else {
                    "paper.city"
                }
                .into(),
                before: None,
                after: "draft".into(),
                catalog: None,
                shown_templates: Vec::new(),
                feedback: vec![Feedback {
                    field: "paper.template".into(),
                    previous: None,
                    selected: Some(value.into()),
                    suggestion_event_id: None,
                    accepted_suggestion: None,
                    explicit,
                }],
            },
        };
        journal.recent.events.push(event("old-template", false));
        assert!(!journal.explicitly_selected("paper.template", "old-template"));
        journal.recent.events.push(event("old-template", true));
        assert!(journal.explicitly_selected("paper.template", "old-template"));
        journal.recent.events.push(event("new-template", false));
        assert!(!journal.explicitly_selected("paper.template", "old-template"));
        assert!(!journal.explicitly_selected("paper.template", "new-template"));
    }
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn context(store: &Store, id: Uuid, value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value)?;
    let hash = digest(&bytes);
    let directory = store.job_dir(id).join(CONTEXT_DIR);
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{hash}.json"));
    if !path.is_file() {
        write_bytes(&path, &bytes)?;
    }
    Ok(hash)
}

fn config_values(config: &SystemInputConfig) -> BTreeMap<String, Option<String>> {
    let mut values = BTreeMap::new();
    let mut field = |key: String, value: &str| {
        values.insert(key, (!value.trim().is_empty()).then(|| value.to_owned()));
    };
    match config {
        SystemInputConfig::Paper(paper) => {
            for (name, value) in [
                ("name", paper.name.as_str()),
                ("category", paper.category.label()),
                ("province", &paper.province_id),
                ("city", &paper.city_id),
                ("stage", &paper.stage_id),
                ("grade", &paper.grade_id),
                ("template", &paper.template_id),
                ("type", paper.paper_type_id.as_deref().unwrap_or("")),
                ("districts", &paper.district_ids.join(",")),
                ("year", &paper.year.to_string()),
                ("duration", &paper.answer_time_minutes.to_string()),
            ] {
                field(format!("paper.{name}"), value);
            }
            if let wordtts_protocol::PaperEntryMode::BySection { names, .. } = &paper.entry_mode {
                for (id, name) in names {
                    field(format!("paper.section_name.{id}"), name);
                }
            }
        }
        SystemInputConfig::Textbook(textbook) => {
            for unit in &textbook.units {
                let book = unit
                    .classification
                    .as_ref()
                    .unwrap_or(&textbook.classification);
                for (name, value) in [
                    ("name_zh", &unit.name_zh),
                    ("name_en", &unit.name_en),
                    ("lesson", &unit.lesson),
                    ("version", &book.version),
                    ("stage", &book.stage),
                    ("grade", &book.grade),
                    ("volume", &book.volume),
                    ("unit", &book.unit),
                ] {
                    field(format!("textbook.{}.{name}", unit.unit_id), value);
                }
            }
        }
    }
    values
}

pub(super) fn retain_audio(store: &Store, job: &Job) -> Result<()> {
    if job.audio.is_empty() {
        return Ok(());
    }
    let directory = store.job_dir(job.id).join(AUDIO_DIR);
    fs::create_dir_all(&directory)?;
    for clip in &job.audio {
        let Some(hash) = clip.sha256.as_deref().filter(|hash| is_hash(hash)) else {
            continue;
        };
        let target = directory.join(format!("{hash}.mp3"));
        let source = store.clip_path(job, clip.segment_id);
        if !target.is_file() && source.is_file() && crate::jobs::clip_valid(store, job, clip) {
            if fs::hard_link(&source, &target).is_err() {
                let staged = tempfile::NamedTempFile::new_in(&directory)?;
                fs::copy(&source, staged.path())?;
                staged.persist(target)?;
            }
        }
    }
    Ok(())
}

fn is_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn paths(store: &Store, id: Uuid) -> Result<Vec<(String, PathBuf)>> {
    let base = store.job_dir(id);
    let mut paths = Vec::new();
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        let filename = entry.file_name();
        if entry.file_type()?.is_file()
            && let Some(name) = filename.to_str()
            && let Some(key) = name
                .strip_prefix("speech-receipt-")
                .or_else(|| name.strip_prefix("speech-absent-"))
            && key
                .strip_suffix(".json")
                .is_some_and(|s| Uuid::parse_str(s).is_ok())
        {
            paths.push((name.to_owned(), entry.path()));
        }
    }
    for (directory, suffix) in [(CONTEXT_DIR, ".json"), (AUDIO_DIR, ".mp3")] {
        let dir = base.join(directory);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file()
                && let Some(name) = name.to_str()
                && name.strip_suffix(suffix).is_some_and(is_hash)
            {
                paths.push((format!("{directory}/{name}"), entry.path()));
            }
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(paths)
}
