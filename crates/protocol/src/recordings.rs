use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingPhase {
    Preparing,
    DownloadingModel,
    Recognizing,
    Matching,
    Saving,
    Completed,
    Failed,
    Cancelled,
}

impl RecordingPhase {
    pub fn is_processing(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::DownloadingModel
                | Self::Recognizing
                | Self::Matching
                | Self::Saving
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecordingImport {
    pub id: Uuid,
    pub phase: RecordingPhase,
    pub completed: u64,
    pub total: u64,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_issues: Vec<RecordingMatchIssue>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RecordingMatchIssue {
    pub segment_id: u32,
    pub kind: RecordingMatchIssueKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingMatchIssueKind {
    Missing,
    Ambiguous,
}

pub const MAX_RECORDING_FILES: usize = 2_000;
pub const MAX_RECORDING_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_RECORDING_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
