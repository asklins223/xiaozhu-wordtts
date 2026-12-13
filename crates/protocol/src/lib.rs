use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod automation;
mod collection;
mod extensions;
mod recordings;
mod review;
mod system_input;
pub use automation::*;
pub use collection::*;
pub use extensions::*;
pub use recordings::*;
pub use review::*;
pub use system_input::*;

pub const API_VERSION: u16 = 13;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DocumentPhase {
    Receiving,
    Reading,
    Analyzing,
    Rendering,
    Saving,
}

pub const MAX_JSON_RESPONSE_BYTES: u64 = 12 * 1024 * 1024;
pub const MAX_UPLOAD_BYTES: u64 = 300 * 1024 * 1024;
pub const MAX_SEGMENTS: usize = 2_000;
pub const MAX_SEGMENT_CHARS: usize = 4_000;
pub const MAX_DOCUMENT_CHARS: usize = 600_000;
pub const ENDPOINT_FILE: &str = "endpoint.json";

pub fn data_dir() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("WORDTTS_DATA_DIR").filter(|path| !path.is_empty()) {
        return Ok(path.into());
    }
    directories::ProjectDirs::from("app", "WordTTS", "WordTTS Rust")
        .map(|dirs| dirs.data_local_dir().to_owned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到应用数据目录"))
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Endpoint {
    pub version: u16,
    pub address: SocketAddr,
    pub token: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    Docx,
    Xlsx,
}

impl SourceFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Chinese,
    English,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    #[default]
    Text,
    Heading,
    Reference,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Segment {
    pub id: u32,
    pub location: String,
    pub text: String,
    pub language: Language,
    #[serde(default)]
    pub kind: SegmentKind,
    pub included: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename_stem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_role: Option<VoiceRole>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script: Vec<ScriptLine>,
}

impl Segment {
    pub fn utterances(&self) -> impl Iterator<Item = Utterance<'_>> {
        let whole = self.script.is_empty().then(|| Utterance {
            slot: VoiceSlot::for_text(self.language, self.voice_role),
            speaker: None,
            text: &self.text,
        });
        whole.into_iter().chain(self.script.iter().map(|line| {
            let question_stem = line.speaker.as_deref() == Some(QUESTION_STEM_ROLE);
            Utterance {
                slot: if question_stem {
                    VoiceSlot::QuestionStem
                } else {
                    VoiceSlot::for_text(
                        line.language.unwrap_or(self.language),
                        line.role.or(self.voice_role),
                    )
                },
                speaker: line.speaker.as_deref().filter(|_| !question_stem),
                text: &line.text,
            }
        }))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Utterance<'a> {
    pub slot: VoiceSlot,
    pub speaker: Option<&'a str>,
    pub text: &'a str,
}

impl Utterance<'_> {
    pub fn label(&self) -> &str {
        self.speaker.unwrap_or(self.slot.label())
    }
}

pub fn speaker_key(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScriptLine {
    pub role: Option<VoiceRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Manuscript {
    pub filename: String,
    pub title: String,
    pub format: SourceFormat,
    pub segments: Vec<Segment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ManuscriptReview>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Voice {
    pub id: String,
    pub name: String,
    pub locale: String,
    pub language: Language,
    #[serde(default)]
    pub gender: Option<VoiceRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

pub const XUNFEI_AMANDA: &str = "xunfei:common:10001009";
pub const XUNFEI_GEORGE: &str = "xunfei:common:10001089";
pub const XUNFEI_XIAOYAN: &str = "xunfei:common:10000023";

pub fn xunfei_common_id(id: &str) -> Option<&str> {
    id.strip_prefix("xunfei:common:")
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
}

impl Voice {
    pub fn supports_language(&self, language: Language) -> bool {
        self.language == language || self.locale == "mul"
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct VoiceCatalogStatus {
    pub needs_sync: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceAssetKind {
    Avatar,
    Sample,
}

impl VoiceAssetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Avatar => "avatar",
            Self::Sample => "sample",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceRole {
    Male,
    Female,
}

pub const QUESTION_STEM_ROLE: &str = "题干音色";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSlot {
    English,
    Chinese,
    EnglishMale,
    EnglishFemale,
    QuestionStem,
}

impl VoiceSlot {
    pub const ALL: [Self; 5] = [
        Self::EnglishFemale,
        Self::EnglishMale,
        Self::English,
        Self::Chinese,
        Self::QuestionStem,
    ];

    pub fn for_text(language: Language, role: Option<VoiceRole>) -> Self {
        match (language, role) {
            (Language::Chinese, _) => Self::Chinese,
            (Language::English, Some(VoiceRole::Male)) => Self::EnglishMale,
            (Language::English, Some(VoiceRole::Female)) => Self::EnglishFemale,
            (Language::English, None) => Self::English,
        }
    }

    pub fn supports(self, voice: &Voice) -> bool {
        self == Self::QuestionStem || voice.supports_language(self.language())
    }

    pub fn language(self) -> Language {
        match self {
            Self::Chinese | Self::QuestionStem => Language::Chinese,
            _ => Language::English,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::English => "英语旁白",
            Self::Chinese => "中文",
            Self::EnglishMale => "默认男声",
            Self::EnglishFemale => "默认女声",
            Self::QuestionStem => QUESTION_STEM_ROLE,
        }
    }

    pub fn defaults(self) -> VoiceParams {
        VoiceParams {
            rate: match self {
                Self::EnglishMale => 35,
                Self::QuestionStem => 40,
                _ => 50,
            },
            ..VoiceParams::default()
        }
    }

    pub fn default_voice(self, voices: &[Voice]) -> Option<&Voice> {
        let mut valid = voices
            .iter()
            .filter(|voice| xunfei_common_id(&voice.id).is_some() && self.supports(voice));
        let preferred = match self {
            Self::English | Self::EnglishFemale => XUNFEI_AMANDA,
            Self::Chinese | Self::QuestionStem => XUNFEI_XIAOYAN,
            Self::EnglishMale => XUNFEI_GEORGE,
        };
        let preferred_gender = match self {
            Self::EnglishMale => Some(VoiceRole::Male),
            Self::EnglishFemale => Some(VoiceRole::Female),
            _ => None,
        };
        valid
            .clone()
            .find(|voice| voice.id == preferred)
            .or_else(|| {
                valid.clone().find(|voice| {
                    voice.supports_language(self.language())
                        && preferred_gender.is_none_or(|gender| voice.gender == Some(gender))
                })
            })
            .or_else(|| valid.next())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct VoiceParams {
    pub rate: u16,
    pub pitch: u16,
    pub volume: u16,
}

impl Default for VoiceParams {
    fn default() -> Self {
        Self {
            rate: 50,
            pitch: 50,
            volume: 50,
        }
    }
}

impl VoiceParams {
    pub fn is_valid(self) -> bool {
        [self.rate, self.pitch, self.volume]
            .into_iter()
            .all(|value| value <= 100)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct VoiceSettings {
    pub english: Option<String>,
    pub chinese: Option<String>,
    pub speed_percent: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub english_male: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub english_female: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_stem: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_voices: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub slot_params: BTreeMap<VoiceSlot, VoiceParams>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub role_params: BTreeMap<String, VoiceParams>,
}

impl VoiceSettings {
    pub fn uses_xunfei_only(&self) -> bool {
        VoiceSlot::ALL
            .into_iter()
            .filter_map(|slot| self.voice(slot))
            .chain(self.role_voices.values().map(String::as_str))
            .all(|id| xunfei_common_id(id).is_some())
    }

    pub fn params_are_valid(&self) -> bool {
        (60..=150).contains(&self.speed_percent)
            && self
                .slot_params
                .values()
                .chain(self.role_params.values())
                .all(|params| params.is_valid())
    }

    pub fn voice(&self, slot: VoiceSlot) -> Option<&str> {
        match slot {
            VoiceSlot::English => self.english.as_deref(),
            VoiceSlot::Chinese => self.chinese.as_deref(),
            VoiceSlot::EnglishMale => self.english_male.as_deref(),
            VoiceSlot::EnglishFemale => self.english_female.as_deref(),
            VoiceSlot::QuestionStem => self.question_stem.as_deref(),
        }
    }

    pub fn set_voice(&mut self, slot: VoiceSlot, voice: Option<String>) {
        let field = match slot {
            VoiceSlot::English => &mut self.english,
            VoiceSlot::Chinese => &mut self.chinese,
            VoiceSlot::EnglishMale => &mut self.english_male,
            VoiceSlot::EnglishFemale => &mut self.english_female,
            VoiceSlot::QuestionStem => &mut self.question_stem,
        };
        *field = voice;
    }

    pub fn fallback_slot(&self, slot: VoiceSlot) -> VoiceSlot {
        if slot == VoiceSlot::English
            && self.english.is_none()
            && !self.slot_params.contains_key(&slot)
        {
            VoiceSlot::EnglishFemale
        } else {
            slot
        }
    }

    pub fn params(&self, slot: VoiceSlot) -> VoiceParams {
        let slot = self.fallback_slot(slot);
        if let Some(params) = self.slot_params.get(&slot) {
            return *params;
        }
        if self.speed_percent != 100 && slot != VoiceSlot::QuestionStem {
            return VoiceParams {
                rate: ((i32::from(self.speed_percent) - 100) / 2 + 50).clamp(0, 100) as u16,
                ..VoiceParams::default()
            };
        }
        slot.defaults()
    }

    pub fn role_params(&self, role: &str) -> VoiceParams {
        self.role_params
            .get(&speaker_key(role))
            .copied()
            .unwrap_or_default()
    }

    pub fn voice_for(&self, utterance: Utterance<'_>) -> Option<&str> {
        utterance
            .speaker
            .and_then(|speaker| {
                self.role_voices
                    .get(&speaker_key(speaker))
                    .map(String::as_str)
            })
            .or_else(|| self.voice(self.fallback_slot(utterance.slot)))
    }

    pub fn params_for(&self, utterance: Utterance<'_>) -> VoiceParams {
        match utterance.speaker {
            Some(role) => self.role_params(role),
            None => self.params(utterance.slot),
        }
    }
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            english: None,
            chinese: None,
            speed_percent: 100,
            english_male: None,
            english_female: None,
            question_stem: None,
            role_voices: BTreeMap::new(),
            slot_params: BTreeMap::new(),
            role_params: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Draft,
    Generating,
    Ready,
    Accepted,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    #[default]
    Wav,
    Mp3,
}

impl AudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            Self::Mp3 => "audio/mpeg",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AudioClip {
    #[serde(default)]
    pub origin: ClipOrigin,
    pub segment_id: u32,
    pub duration_ms: u64,
    pub bytes: u64,
    pub peaks: Vec<u8>,
    #[serde(default)]
    pub format: AudioFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<ClipVoice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClipVoice {
    pub label: String,
    pub voice_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<VoiceParams>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Job {
    pub id: Uuid,
    pub created_at: u64,
    pub version: u64,
    pub stage: Stage,
    #[serde(default)]
    pub archived: bool,
    pub manuscript: Manuscript,
    pub settings: VoiceSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voice_snapshot: Vec<Voice>,
    pub generation: u64,
    #[serde(default)]
    pub generation_paused: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generation_stopped: bool,
    #[serde(default)]
    pub approval: Option<AudioApproval>,
    pub audio: Vec<AudioClip>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct JobProgress {
    pub version: u64,
    pub stage: Stage,
    pub generated: usize,
    pub total: usize,
    /// 生成过程中的连续进度（0..=total），把页面录入、提交、下载、切割与
    /// 编码都计入，避免进度条只在切割完成时从 0 跳到 100%。
    #[serde(default)]
    pub processed: f64,
    /// 当前生成阶段的界面文案。
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_login: Option<SpeechLoginChallenge>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobSummary {
    pub id: Uuid,
    pub title: String,
    pub filename: String,
    pub stage: Stage,
    pub created_at: u64,
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_status: Option<InputRunStatus>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobPage {
    pub jobs: Vec<JobSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Health {
    pub version: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SegmentEdit {
    pub id: u32,
    pub included: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GenerateRequest {
    #[serde(default)]
    pub intent: GenerationIntent,
    pub expected_version: u64,
    pub segments: Vec<SegmentEdit>,
    pub settings: VoiceSettings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VersionRequest {
    pub expected_version: u64,
}

/// 讯飞登录在可见浏览器内完成；桌面端只据此提示，并在登录成功后收到空值。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SpeechLoginChallenge {
    pub id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VoiceSettingsRequest {
    pub expected_version: u64,
    pub settings: VoiceSettings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_state_names_keep_the_wire_contract() {
        assert_eq!(
            serde_json::to_string(&Stage::Generating).ok().as_deref(),
            Some("\"generating\"")
        );
        assert_eq!(
            serde_json::to_string(&InputRunStatus::Partial)
                .ok()
                .as_deref(),
            Some("\"partial\"")
        );
        assert_eq!(
            serde_json::to_string(&RecordingPhase::DownloadingModel)
                .ok()
                .as_deref(),
            Some("\"downloading_model\"")
        );
    }

    #[test]
    fn older_progress_snapshots_keep_loading() {
        let progress: JobProgress =
            serde_json::from_str(r#"{"version":4,"stage":"generating","generated":3,"total":9}"#)
                .unwrap();
        assert_eq!(progress.generated, 3);
        assert!(progress.speech_login.is_none());
        let encoded = serde_json::to_value(&progress).unwrap();
        assert!(encoded.get("speech_login").is_none());
    }
}
