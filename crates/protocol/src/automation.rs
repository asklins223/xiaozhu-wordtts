use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationFact {
    pub key: String,
    pub value: String,
    pub confidence: u8,
    pub source: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationAssessment {
    pub facts: Vec<AutomationFact>,
}

use uuid::Uuid;

use crate::{GenerateRequest, PaperChoice, SystemInputConfig, Voice, VoiceSettings};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationGoal {
    Audio,
    Platform,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationPhase {
    Preparing,
    Generating,
    Input,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationStatus {
    Running,
    Stopping,
    Stopped,
    Waiting,
    Failed,
    Completed,
}

impl AutomationStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Stopping)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationBlocker {
    AudioReview,
    Reconcile,
    Resource,
    Voices,
    Input,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationRun {
    pub id: Uuid,
    pub goal: AutomationGoal,
    pub status: AutomationStatus,
    pub phase: AutomationPhase,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<AutomationBlocker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_job_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_input_version: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct AutomationState {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub draft_revision: u64,
    #[serde(default)]
    pub pending_speech: Vec<PendingSpeech>,
    #[serde(default)]
    pub actions: Vec<WorkflowAction>,
    pub run: Option<AutomationRun>,
    pub draft: Option<SystemInputConfig>,
    #[serde(default)]
    pub paper_category_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_draft: Option<AutomationVoiceDraft>,
    #[serde(default)]
    pub input_reviewed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationVoiceDraft {
    pub job_version: u64,
    pub settings: VoiceSettings,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationReviewKind {
    Voices,
    Input,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AutomationReviewRequest {
    pub expected_version: u64,
    pub kind: AutomationReviewKind,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationReview {
    pub revision: String,
    pub kind: AutomationReviewKind,
    pub rows: Vec<AutomationReviewRow>,
    #[serde(default)]
    pub model_required: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub voices: BTreeMap<String, Voice>,
    pub message: Option<String>,
}

impl AutomationReview {
    pub fn has_candidates(&self) -> bool {
        self.rows.iter().any(|row| !row.candidates.is_empty())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationReviewRow {
    pub label: String,
    pub current: Option<String>,
    pub candidates: Vec<AutomationReviewCandidate>,
    pub recommended: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationReviewCandidate {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct AutomationReviewChoice {
    #[serde(default)]
    pub explicit: bool,
    pub row: usize,
    pub option: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationApplyReview {
    pub id: Uuid,
    pub request: AutomationReviewRequest,
    pub revision: String,
    pub selected: Vec<AutomationReviewChoice>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationRunRequest {
    pub plan_id: Option<String>,
    #[serde(default)]
    pub submission: SubmissionPolicy,
    pub adopt_generation: Option<u64>,
    pub id: Uuid,
    pub goal: AutomationGoal,
    pub generation: GenerateRequest,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationStopRequest {
    pub run_id: Uuid,
}

/// The id is retained on retries of the same user action.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationDraftRequest {
    pub expected_revision: u64,
    pub id: Uuid,
    pub config: SystemInputConfig,
    pub field: String,
    /// The filtered template list at the time of a desktop selection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_templates: Vec<PaperChoice>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AutomationVoiceChoiceRequest {
    pub id: Uuid,
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GenerationIntent {
    #[default]
    RefreshChanged,
    FillMissing,
    ReplaceRecordings,
    RegenerateAll,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipOrigin {
    #[default]
    Synthesized,
    Imported,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioApproval {
    Manual,
    Automatic,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionPolicy {
    #[default]
    ReviewFirst,
    SubmitVerifiedPlan,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowAction {
    Plan,
    ReviewAudio,
    Stop,
    Pause,
    Resume,
    CheckSpeech,
    CheckPlatform,
    StopInput,
    Export,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PendingSpeech {
    pub operation_id: Uuid,
    pub name: String,
    pub segments: Vec<u32>,
    pub works_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum SpeechResolution {
    Lookup,
    ConfirmMatch { works_id: String },
    ConfirmAbsent { checked_name: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SpeechCheck {
    pub operation_id: Uuid,
    pub resolution: SpeechResolution,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    Voice,
    Recording,
    Input,
    Catalog,
    Evidence,
    Reconciliation,
    Notice,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlanIssue {
    pub kind: IssueKind,
    pub field: String,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkflowPlan {
    /// 仅包含仍需提交的作品。已知编号只恢复下载或切割。
    pub new_batches: Vec<Vec<u32>>,
    /// 与 units 同序。只引用本代、当前选段、同一有效载荷已经确认的回执。
    pub receipts: Vec<Option<crate::EntryReceipt>>,
    pub plan_id: String,
    pub job_version: u64,
    pub draft_revision: u64,
    pub goal: AutomationGoal,
    pub retained: Vec<u32>,
    pub recordings: Vec<u32>,
    pub scheduled: Vec<u32>,
    pub units: Vec<String>,
    pub issues: Vec<PlanIssue>,
    pub config: Option<SystemInputConfig>,
    pub settings: VoiceSettings,
}
impl WorkflowPlan {
    pub fn blocked(&self) -> bool {
        self.issues
            .iter()
            .any(|item| item.kind != IssueKind::Notice)
    }
}

impl AutomationState {
    /// The primary action follows the write in progress. An external submission
    /// with an unknown outcome must be reconciled before planning another one.
    pub fn primary_action(&self, input: Option<crate::InputRunStatus>) -> Option<WorkflowAction> {
        use crate::InputRunStatus;
        match self.run.as_ref().map(|run| run.status) {
            Some(AutomationStatus::Running) => return Some(WorkflowAction::Stop),
            Some(AutomationStatus::Stopping) => return None,
            _ => {}
        }
        match input {
            Some(InputRunStatus::Running) => return Some(WorkflowAction::StopInput),
            Some(InputRunStatus::Cancelling) => return None,
            _ => {}
        }
        if self
            .pending_speech
            .iter()
            .any(|item| item.works_id.is_none())
        {
            Some(WorkflowAction::CheckSpeech)
        } else if input == Some(InputRunStatus::Ambiguous) {
            Some(WorkflowAction::CheckPlatform)
        } else {
            Some(WorkflowAction::Plan)
        }
    }

    pub fn available_actions(
        &self,
        stage: crate::Stage,
        paused: bool,
        input: Option<crate::InputRunStatus>,
    ) -> Vec<WorkflowAction> {
        use crate::Stage;
        let primary = self.primary_action(input);
        let mut actions: Vec<_> = primary.into_iter().collect();
        if stage == Stage::Generating && primary.is_some() {
            actions.push(if paused {
                WorkflowAction::Resume
            } else {
                WorkflowAction::Pause
            });
        }
        if !self.run.as_ref().is_some_and(|run| run.status.is_active())
            && matches!(stage, Stage::Ready | Stage::Accepted)
        {
            actions.push(WorkflowAction::Export);
            if stage == Stage::Ready {
                actions.push(WorkflowAction::ReviewAudio);
            }
        }
        actions
    }
}

#[cfg(test)]
mod action_tests {
    use super::*;
    use crate::{InputRunStatus, Stage};
    #[test]
    fn uncertain_speech_requires_lookup_but_known_works_can_resume() {
        use WorkflowAction::*;
        let mut state = AutomationState::default();
        state.pending_speech.push(PendingSpeech {
            operation_id: Uuid::new_v4(),
            name: "test".into(),
            segments: vec![1],
            works_id: None,
        });
        assert_eq!(
            state.available_actions(Stage::Failed, false, None),
            [CheckSpeech]
        );
        state.pending_speech[0].works_id = Some("existing".into());
        assert_eq!(state.available_actions(Stage::Failed, false, None), [Plan]);
    }

    #[test]
    fn planning_waits_for_pending_writes_and_stops() {
        use WorkflowAction::*;
        let mut state = AutomationState::default();
        assert_eq!(
            state.available_actions(Stage::Accepted, false, Some(InputRunStatus::Ambiguous)),
            [CheckPlatform, Export]
        );
        assert_eq!(
            state.available_actions(Stage::Accepted, false, Some(InputRunStatus::Running)),
            [StopInput, Export]
        );
        assert_eq!(
            state.available_actions(Stage::Accepted, false, Some(InputRunStatus::Cancelling)),
            [Export]
        );
        assert_eq!(
            state.available_actions(Stage::Ready, false, None),
            [Plan, Export, ReviewAudio]
        );
        state.run = Some(AutomationRun {
            id: Uuid::new_v4(),
            goal: AutomationGoal::Platform,
            status: AutomationStatus::Running,
            phase: AutomationPhase::Generating,
            message: None,
            blocker: None,
            finished_job_version: None,
            finished_input_version: None,
        });
        assert_eq!(
            state.available_actions(Stage::Generating, true, None),
            [Stop, Resume]
        );
        state.run.as_mut().unwrap().status = AutomationStatus::Stopping;
        assert!(
            state
                .available_actions(Stage::Generating, false, None)
                .is_empty()
        );
    }
}
