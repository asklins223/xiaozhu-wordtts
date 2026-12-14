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
    #[serde(default)]
    pub needs_asr: bool,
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

/// 与 expected_version 对应的段落顺序，最多 MAX_SEGMENTS 个 ASCII 字符。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub struct RecordingSelection(String);

impl RecordingSelection {
    pub fn from_segments(segments: &[crate::Segment]) -> Self {
        Self(
            segments
                .iter()
                .map(|s| if s.included { '1' } else { '0' })
                .collect(),
        )
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn apply(&self, segments: &mut [crate::Segment]) -> Result<(), &'static str> {
        if self.0.len() != segments.len()
            || !self.0.bytes().all(|b| matches!(b, b'0' | b'1'))
            || !self.0.contains('1')
        {
            return Err("选段与文稿不一致，请重新选择朗读段落");
        }
        for (item, flag) in segments.iter_mut().zip(self.0.bytes()) {
            item.included = flag == b'1';
        }
        Ok(())
    }
}
