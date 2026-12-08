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
