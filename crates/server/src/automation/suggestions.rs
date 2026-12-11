use serde::{Deserialize, Serialize};

use crate::error::ServiceError;

pub(super) mod input;
pub(super) mod voice;

/// 本机模型负责的训练任务。证据不足时模型会要求人工确认。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Task {
    Voice,
    City,
    Grade,
    PaperCategory,
    PaperType,
    PaperTemplate,
}

#[derive(Clone, Copy)]
pub(super) enum Answer {
    Selected { index: usize, confidence: u8 },
    Unsure,
}

pub(super) trait Decider {
    fn choose(&self, task: Task, evidence: &str, options: &[&str]) -> Result<Answer, ServiceError>;
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Catalog {
    Voice,
    Paper,
    Textbook,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Decision {
    pub(super) field: String,
    pub(super) catalog: Catalog,
    pub(super) candidates: Vec<Candidate>,
    pub(super) suggested: Option<String>,
    pub(super) confidence: Option<u8>,
    pub(super) applied: bool,
    pub(super) model: Option<String>,
    pub(super) evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) catalog_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) input_context: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Candidate {
    pub(super) id: String,
    pub(super) label: String,
    score: u8,
}

impl Candidate {
    fn new(id: &str, label: &str, score: u8) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            score,
        }
    }
}

impl Decision {
    fn rank(
        field: String,
        catalog: Catalog,
        mut candidates: Vec<Candidate>,
        evidence: &str,
    ) -> Self {
        candidates.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
        let first = candidates.first();
        let applied = first.is_some_and(|first| {
            first.score >= 100
                && candidates
                    .get(1)
                    .is_none_or(|second| first.score.saturating_sub(second.score) >= 20)
        });
        let confidence = first.map(|item| item.score);
        let suggested = first.map(|item| item.id.clone());
        Self {
            field,
            catalog,
            candidates,
            suggested,
            confidence,
            applied,
            model: None,
            evidence: evidence.into(),
            catalog_context: None,
            input_context: None,
        }
    }

    pub(super) fn matches(&self, value: Option<&str>) -> Option<bool> {
        let proposed = self.suggested.as_ref()?;
        let candidate = self
            .candidates
            .iter()
            .find(|candidate| candidate.id == *proposed)?;
        Some(value.is_some_and(|value| value == candidate.id || value == candidate.label))
    }

    pub(super) fn accepted(&self) -> Option<&str> {
        self.suggested.as_deref().filter(|_| self.applied)
    }

    fn attribute_to_model(&mut self, confidence: Option<u8>) {
        self.model = Some(super::model::model_id(super::model::Slot::Decision).into());
        self.confidence = confidence;
        if confidence.is_none() {
            self.suggested = None;
        }
    }

    pub(super) fn title(
        unit_id: &str,
        suggestion: &wordtts_protocol::TextbookTitleSuggestion,
        input_context: String,
    ) -> Self {
        use wordtts_protocol::{Language, TextbookTitleOrigin};
        let field = match suggestion.language {
            Language::Chinese => "name_zh",
            Language::English => "name_en",
        };
        let (model, evidence) = match suggestion.origin {
            TextbookTitleOrigin::Published => (None, "乐学已发布课名"),
            TextbookTitleOrigin::LocalTranslation => (
                Some(super::model::model_id(super::model::Slot::Translation).into()),
                "本机课名译稿",
            ),
        };
        let title = &suggestion.title;
        Self {
            field: format!("textbook.{unit_id}.{field}"),
            catalog: Catalog::Textbook,
            candidates: vec![Candidate::new(title, title, 0)],
            suggested: Some(title.clone()),
            confidence: None,
            applied: false,
            model,
            evidence: evidence.into(),
            catalog_context: None,
            input_context: Some(input_context),
        }
    }
}

fn key(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
