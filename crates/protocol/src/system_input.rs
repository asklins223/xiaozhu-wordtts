use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod paper_practice;
pub use paper_practice::{PaperEntryMode, PaperPracticeSection};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Paper,
    Textbook,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextbookForm {
    Synchronized,
    RolePlay,
    Paragraph,
}

impl TextbookForm {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Synchronized => "同步课文",
            Self::RolePlay => "角色扮演",
            Self::Paragraph => "段落",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookClassification {
    pub version: String,
    pub stage: String,
    pub grade: String,
    pub volume: String,
    pub unit: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookUnitConfig {
    pub unit_id: String,
    pub name_zh: String,
    pub name_en: String,
    pub lesson: String,
    pub form: TextbookForm,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<TextbookClassification>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookConfig {
    #[serde(flatten)]
    pub classification: TextbookClassification,
    #[serde(default)]
    pub units: Vec<TextbookUnitConfig>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookTitleRequest {
    pub expected_version: u64,
    pub unit_id: String,
    pub classification: TextbookClassification,
    pub lesson: String,
    pub name_zh: String,
    pub name_en: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextbookTitleOrigin {
    Published,
    LocalTranslation,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookTitleSuggestion {
    pub title: String,
    pub language: crate::Language,
    pub origin: TextbookTitleOrigin,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperCategory {
    QuestionPractice,
    ListeningExam,
}

impl PaperCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::QuestionPractice => "题型专项",
            Self::ListeningExam => "听说考试",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperChoice {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperProvince {
    #[serde(flatten)]
    pub choice: PaperChoice,
    pub cities: Vec<PaperCity>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperCity {
    #[serde(flatten)]
    pub choice: PaperChoice,
    pub districts: Vec<PaperChoice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperStage {
    #[serde(flatten)]
    pub choice: PaperChoice,
    pub grades: Vec<PaperChoice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperOptions {
    pub provinces: Vec<PaperProvince>,
    pub stages: Vec<PaperStage>,
    pub paper_types: Vec<PaperChoice>,
    /// 地区数据快照说明，用于选择界面提示数据时间。
    #[serde(default)]
    pub region_snapshot: Option<String>,
}

impl PaperOptions {
    pub fn province(&self, id: &str) -> Option<&PaperProvince> {
        self.provinces
            .iter()
            .find(|province| province.choice.id == id)
    }

    pub fn stage(&self, id: &str) -> Option<&PaperStage> {
        self.stages.iter().find(|stage| stage.choice.id == id)
    }

    pub fn validate_selection(&self, config: &PaperConfig) -> Result<(), &'static str> {
        let province = self
            .province(&config.province_id)
            .filter(|province| province.choice.label == config.province_label)
            .ok_or("请选择有效省份")?;
        let city = province
            .city(&config.city_id)
            .filter(|city| city.choice.label == config.city_label)
            .ok_or("请选择当前省份下的城市")?;
        if config.district_ids.len() != config.district_labels.len() {
            return Err("区县信息不完整，请重新选择");
        }
        let mut seen = HashSet::new();
        for (id, label) in config.district_ids.iter().zip(&config.district_labels) {
            if !seen.insert(id)
                || !city
                    .districts
                    .iter()
                    .any(|district| &district.id == id && &district.label == label)
            {
                return Err("请重新选择当前城市下的区县");
            }
        }
        let stage = self
            .stage(&config.stage_id)
            .filter(|stage| stage.choice.label == config.stage_label)
            .ok_or("请选择有效学段")?;
        if !stage
            .grades
            .iter()
            .any(|grade| grade.id == config.grade_id && grade.label == config.grade_label)
        {
            return Err("请选择当前学段下的年级");
        }
        match config.category {
            PaperCategory::ListeningExam
                if !self.paper_types.iter().any(|kind| {
                    config.paper_type_id.as_ref() == Some(&kind.id)
                        && config.paper_type_label.as_ref() == Some(&kind.label)
                }) =>
            {
                Err("请选择有效试卷类型")
            }
            PaperCategory::QuestionPractice
                if config.paper_type_id.is_some() || config.paper_type_label.is_some() =>
            {
                Err("题型专项的试卷类型应留空")
            }
            _ => Ok(()),
        }
    }
}

impl PaperProvince {
    pub fn city(&self, id: &str) -> Option<&PaperCity> {
        self.cities.iter().find(|city| city.choice.id == id)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperTemplate {
    #[serde(flatten)]
    pub choice: PaperChoice,
    pub category: PaperCategory,
    pub enabled: bool,
    pub province: Option<PaperChoice>,
    pub city: Option<PaperChoice>,
    pub stage: Option<PaperChoice>,
    pub grade: Option<PaperChoice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub question_types: Vec<PaperChoice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperTemplateCatalog {
    pub synced_at: u64,
    pub templates: Vec<PaperTemplate>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PaperTemplateReviewRequest {
    pub expected_version: u64,
    pub config: PaperConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PaperTemplateReview {
    pub catalog_synced_at: u64,
    pub choices: Vec<PaperChoice>,
    pub matching: Vec<PaperChoice>,
    pub recommended: Option<PaperChoice>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sections: BTreeMap<String, PaperPracticeTemplates>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PaperPracticeTemplates {
    pub choices: Vec<PaperChoice>,
    pub recommended: Option<PaperChoice>,
}

impl PaperTemplateCatalog {
    pub fn contains_selection(&self, target: &PaperConfig) -> bool {
        self.choices_for(target)
            .any(|choice| choice.id == target.template_id && choice.label == target.template_name)
    }

    pub fn choices_for<'a>(
        &'a self,
        target: &PaperConfig,
    ) -> impl Iterator<Item = &'a PaperChoice> {
        self.templates_for(target).map(|template| &template.choice)
    }

    pub fn templates_for<'a>(
        &'a self,
        target: &PaperConfig,
    ) -> impl Iterator<Item = &'a PaperTemplate> {
        let mut counts = HashMap::new();
        let matching = self.templates_in_scope(target);
        for template in &matching {
            *counts
                .entry(lexue_label_key(&template.choice.label))
                .or_insert(0usize) += 1;
        }
        matching
            .into_iter()
            .filter(move |template| counts[&lexue_label_key(&template.choice.label)] == 1)
    }

    pub fn templates_in_scope(&self, target: &PaperConfig) -> Vec<&PaperTemplate> {
        self.templates
            .iter()
            .filter(|template| template.matches_target(target))
            .collect()
    }
}

pub fn lexue_label_key(label: &str) -> String {
    label
        .chars()
        .filter(|character| !character.is_whitespace())
        .map(|character| match character {
            '！'..='～' => char::from_u32(character as u32 - 0xfee0).unwrap_or(character),
            _ => character,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

impl PaperTemplate {
    fn matches_target(&self, target: &PaperConfig) -> bool {
        let practice = self.category == PaperCategory::QuestionPractice;
        self.enabled
            && self.category == target.category
            && scope_matches(&self.province, &target.province_id, &target.province_label)
            && scope_matches(&self.city, &target.city_id, &target.city_label)
            && ((practice && self.stage.is_none())
                || scope_matches(&self.stage, &target.stage_id, &target.stage_label))
            && ((practice && self.grade.is_none())
                || scope_matches(&self.grade, &target.grade_id, &target.grade_label))
    }
}

fn scope_matches(scope: &Option<PaperChoice>, id: &str, label: &str) -> bool {
    !id.is_empty()
        && scope.as_ref().is_some_and(|choice| {
            choice.id == id
                || (!label.is_empty()
                    && choice.id == choice.label
                    && choice.label.trim() == label.trim())
        })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperConfig {
    pub name: String,
    pub category: PaperCategory,
    #[serde(default, skip_serializing_if = "PaperEntryMode::is_whole")]
    pub entry_mode: PaperEntryMode,
    pub province_id: String,
    pub province_label: String,
    pub city_id: String,
    pub city_label: String,
    pub district_ids: Vec<String>,
    pub district_labels: Vec<String>,
    pub stage_id: String,
    pub stage_label: String,
    pub grade_id: String,
    pub grade_label: String,
    pub year: u16,
    pub answer_time_minutes: u16,
    pub template_id: String,
    pub template_name: String,
    pub paper_type_id: Option<String>,
    pub paper_type_label: Option<String>,
}

impl PaperConfig {
    pub fn clear_template(&mut self) {
        self.template_id.clear();
        self.template_name.clear();
    }

    pub fn validate_name(&self) -> Result<(), &'static str> {
        Self::validate_name_value(&self.name)
    }

    pub fn validate_name_value(name: &str) -> Result<(), &'static str> {
        if name.trim().is_empty() {
            Err("请填写试卷名称")
        } else if name.chars().count() > 256 || name.chars().any(char::is_control) {
            Err("试卷名称须为不超过 256 字的单行文字")
        } else {
            Ok(())
        }
    }

    pub fn validate_year(&self) -> Result<(), &'static str> {
        (2000..=2100)
            .contains(&self.year)
            .then_some(())
            .ok_or("年份应在 2000 至 2100 之间")
    }

    pub fn validate_duration(&self) -> Result<(), &'static str> {
        if self.answer_time_minutes == 0 {
            return Err(if self.category == PaperCategory::QuestionPractice {
                "请确认答题时长"
            } else {
                "请确认整卷答题时长"
            });
        }
        (1..=60)
            .contains(&self.answer_time_minutes)
            .then_some(())
            .ok_or("答题时长应在 1 至 60 分钟之间")
    }

    pub fn validate_template(&self) -> Result<(), &'static str> {
        if self.template_id.trim().is_empty() || self.template_name.trim().is_empty() {
            Err("请选择平台模板")
        } else {
            Ok(())
        }
    }

    pub fn validate_region(&self) -> Result<(), &'static str> {
        if self.province_id.is_empty() || self.province_label.is_empty() {
            Err("请选择省份")
        } else if self.city_id.is_empty() || self.city_label.is_empty() {
            Err("请选择城市")
        } else {
            Ok(())
        }
    }

    pub fn validate_stage_grade(&self) -> Result<(), &'static str> {
        if self.stage_id.is_empty() || self.stage_label.is_empty() {
            Err("请选择学段")
        } else if self.grade_id.is_empty() || self.grade_label.is_empty() {
            Err("请选择年级")
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum SystemInputConfig {
    Textbook(TextbookConfig),
    Paper(PaperConfig),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EntryUnit {
    pub id: String,
    pub title: String,
    pub group_path: Vec<usize>,
    pub question_id: Option<u32>,
    pub segment_ids: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookInputDraft {
    pub units: Vec<EntryUnit>,
    pub config: TextbookConfig,
    pub unit_scope: TextbookUnitScope,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TextbookUnitScope {
    Shared,
    PerRecord {
        source_units: BTreeMap<String, String>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookCatalogChoice {
    pub id: String,
    pub label: String,
}

pub fn textbook_unit_key(label: &str) -> String {
    let key = textbook_label_key(label);
    for prefix in ["starterunit", "unit"] {
        if let Some(number) = key
            .strip_prefix(prefix)
            .filter(|suffix| suffix.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|suffix| suffix.parse::<u16>().ok())
        {
            return format!("{prefix}{number}");
        }
    }
    key
}

pub fn textbook_lesson_key(label: &str) -> String {
    let key = textbook_label_key(label);
    if let Some(number) = key
        .strip_prefix("section")
        .map(|section| section.strip_suffix("reading").unwrap_or(section))
        .filter(|suffix| suffix.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|suffix| suffix.parse::<u16>().ok())
    {
        return format!("section{number}");
    }
    match key.as_str() {
        "understandingidea" => "understandingideas".into(),
        "developingidea" => "developingideas".into(),
        "reading+" => "readingplus".into(),
        _ => key,
    }
}

fn textbook_label_key(label: &str) -> String {
    lexue_label_key(label.trim().trim_end_matches([':', '：']))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookCatalogPath {
    pub version: Option<TextbookCatalogChoice>,
    pub stage: Option<TextbookCatalogChoice>,
    pub grade: Option<TextbookCatalogChoice>,
    pub volume: Option<TextbookCatalogChoice>,
    pub unit: Option<TextbookCatalogChoice>,
    pub lesson: Option<TextbookCatalogChoice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextbookCatalog {
    pub synced_at: u64,
    pub paths: Vec<TextbookCatalogPath>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CatalogSync {
    #[default]
    Idle,
    Running,
    Ready,
    ReadyWithWarning {
        message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SystemInputPlan {
    pub kind: EntryKind,
    pub config: SystemInputConfig,
    pub units: Vec<EntryUnit>,
    pub audio_revision: u64,
    pub payload_hash: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unit_payloads: BTreeMap<String, String>,
}

impl SystemInputPlan {
    /// Name used for platform readback and search, including the suffix for each paper in a batch.
    pub fn searchable_name(&self, unit: &EntryUnit) -> Option<Cow<'_, str>> {
        match &self.config {
            SystemInputConfig::Paper(paper) => {
                Some(paper.unit_name(&unit.id, &unit.title, self.units.len() > 1))
            }
            SystemInputConfig::Textbook(book) => book
                .units
                .iter()
                .find(|record| record.unit_id == unit.id)
                .map(|record| Cow::Borrowed(record.name_zh.as_str())),
        }
    }

    pub fn paper_target(&self, unit: &EntryUnit) -> Option<PaperConfig> {
        let SystemInputConfig::Paper(paper) = &self.config else {
            return None;
        };
        paper.unit_target(&unit.id, &unit.title, self.units.len() > 1)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputUnitStatus {
    Pending,
    InFlight,
    Submitted,
    Confirmed,
    FailedRetryable,
    NeedsReconcile,
}

impl InputUnitStatus {
    pub const fn can_attempt(self) -> bool {
        matches!(self, Self::Pending | Self::FailedRetryable)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InputUnitState {
    pub unit: EntryUnit,
    pub status: InputUnitStatus,
    pub attempts: u32,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_record_id: Option<String>,
    #[serde(default)]
    pub external_draft: bool,
    pub receipt: Option<EntryReceipt>,
}

impl InputUnitState {
    pub fn may_have_platform_record(&self) -> bool {
        self.receipt.is_some()
            || self.observed_record_id.is_some()
            || self.external_draft
            || matches!(
                self.status,
                InputUnitStatus::Submitted
                    | InputUnitStatus::NeedsReconcile
                    | InputUnitStatus::Confirmed
            )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EntryReceipt {
    pub external_record_id: String,
    pub canonical_key: String,
    pub evidence_hash: String,
    pub verified_at: u64,
    #[serde(default)]
    pub manual: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputRunStatus {
    Ready,
    Running,
    Cancelling,
    Succeeded,
    Partial,
    Failed,
    Ambiguous,
    Cancelled,
}

impl InputRunStatus {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "等待录入",
            Self::Running => "正在录入",
            Self::Cancelling => "正在停止录入",
            Self::Succeeded => "录入完成",
            Self::Partial => "部分录入完成",
            Self::Failed => "录入失败",
            Self::Ambiguous => "待核对",
            Self::Cancelled => "已停止录入",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SystemInputState {
    pub version: u64,
    pub run_id: Uuid,
    pub status: InputRunStatus,
    pub plan: SystemInputPlan,
    pub units: Vec<InputUnitState>,
}

impl SystemInputState {
    pub fn current_for(&self, job: &crate::Job) -> bool {
        job.stage == crate::Stage::Accepted
            && job.generation == self.plan.audio_revision
            && self.consistent()
    }

    pub fn consistent(&self) -> bool {
        let mut confirmed = HashSet::new();
        let mut identifiers = HashSet::new();
        !self.units.is_empty()
            && self.units.len() == self.plan.unit_payloads.len()
            && self.units.len() == self.plan.units.len()
            && self
                .units
                .iter()
                .zip(&self.plan.units)
                .all(|(state, unit)| {
                    state.unit == *unit
                        && identifiers.insert(&unit.id)
                        && self
                            .plan
                            .unit_payloads
                            .get(&unit.id)
                            .is_some_and(|h| !h.is_empty())
                        && (self.status != InputRunStatus::Succeeded
                            || state.status == InputUnitStatus::Confirmed)
                        && (state.status != InputUnitStatus::Confirmed
                            || state.receipt.as_ref().is_some_and(|receipt| {
                                receipt.canonical_key == unit.id
                                    && !receipt.evidence_hash.is_empty()
                                    && receipt.verified_at > 0
                                    && !receipt.external_record_id.trim().is_empty()
                                    && confirmed.insert(&receipt.external_record_id)
                            }))
                })
    }

    pub fn can_run(&self) -> bool {
        !self.status.is_active()
            && self.status != InputRunStatus::Ambiguous
            && self.units.iter().any(|unit| unit.status.can_attempt())
    }

    pub fn can_revise_paper(&self) -> bool {
        let SystemInputConfig::Paper(paper) = &self.plan.config else {
            return false;
        };
        self.can_run()
            && self
                .units
                .iter()
                .any(|unit| unit.status.can_attempt() && !unit.may_have_platform_record())
            && (!paper.entry_mode.is_whole()
                || self
                    .units
                    .iter()
                    .all(|unit| !unit.may_have_platform_record()))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SystemInputRequest {
    pub expected_version: u64,
    pub kind: EntryKind,
    pub config: SystemInputConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReconcileRequest {
    pub expected_version: u64,
    pub unit_id: String,
    pub external_record_id: Option<String>,
    pub not_submitted: bool,
    #[serde(default)]
    pub resume_existing: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EntryLookupRequest {
    pub expected_version: u64,
    pub unit_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EntryLookup {
    NotFound,
    Found { record_id: Option<String> },
    MultipleMatches,
    Incomplete,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_catalog_uses_category_specific_scopes_and_rejects_same_name_ambiguity() {
        let choice = |id: &str, label: &str| PaperChoice {
            id: id.into(),
            label: label.into(),
        };
        let target = PaperConfig {
            name: "测试卷".into(),
            category: PaperCategory::QuestionPractice,
            entry_mode: Default::default(),
            province_id: "440000".into(),
            province_label: "广东省".into(),
            city_id: "440300".into(),
            city_label: "深圳市".into(),
            stage_id: "2".into(),
            stage_label: "初中".into(),
            grade_id: "7".into(),
            grade_label: "七年级".into(),
            year: 2026,
            answer_time_minutes: 20,
            template_id: String::new(),
            template_name: String::new(),
            district_ids: Vec::new(),
            district_labels: Vec::new(),
            paper_type_id: None,
            paper_type_label: None,
        };
        let practice = PaperTemplate {
            choice: choice("p1", "听后应答"),
            category: PaperCategory::QuestionPractice,
            enabled: true,
            province: Some(choice("440000", "")),
            city: Some(choice("深圳市", "深圳市")),
            stage: None,
            grade: None,
            question_types: Vec::new(),
        };
        let wrong_city = PaperTemplate {
            choice: choice("p10", "错误地区"),
            city: Some(choice("440600", "深圳市")),
            ..practice.clone()
        };
        let unknown_city = PaperTemplate {
            choice: choice("p11", "未知范围"),
            city: None,
            ..practice.clone()
        };
        let exam = PaperTemplate {
            choice: choice("e1", "七年级"),
            category: PaperCategory::ListeningExam,
            stage: Some(choice("2", "初中")),
            grade: Some(choice("7", "七年级")),
            ..practice.clone()
        };
        let incomplete_exam = PaperTemplate {
            choice: choice("e2", "未知年级"),
            grade: None,
            ..exam.clone()
        };
        let mut catalog = PaperTemplateCatalog {
            synced_at: 0,
            templates: vec![
                practice.clone(),
                wrong_city,
                unknown_city,
                exam,
                incomplete_exam,
            ],
        };
        assert_eq!(catalog.choices_for(&target).next(), Some(&practice.choice));
        let exam_target = PaperConfig {
            category: PaperCategory::ListeningExam,
            ..target.clone()
        };
        assert_eq!(
            catalog
                .choices_for(&exam_target)
                .map(|choice| choice.id.as_str())
                .collect::<Vec<_>>(),
            ["e1"]
        );
        catalog.templates.push(PaperTemplate {
            choice: choice("p2", "听后应答"),
            ..practice
        });
        assert_eq!(catalog.choices_for(&target).count(), 0);
    }
}
