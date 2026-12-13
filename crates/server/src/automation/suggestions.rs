use serde::{Deserialize, Serialize};

use crate::error::ServiceError;

pub(super) use super::decision_readout::{Input, Task};

pub(super) mod input;
pub(super) mod voice;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Answer {
    Selected { index: usize, confidence: u8 },
    Unsure,
}

pub(super) trait Decider {
    fn choose(&self, input: &Input) -> Result<Inference, ServiceError>;
}

#[derive(Clone)]
pub(super) struct Inference {
    pub(super) answer: Answer,
    pub(super) model_sha256: String,
}

pub(super) struct Assessment {
    input: Input,
    inference: Option<Inference>,
    error: Option<String>,
}

impl Assessment {
    pub(super) fn evaluate(input: Option<Input>, decider: Option<&dyn Decider>) -> Option<Self> {
        let input = input?;
        let mut failure = None;
        let inference = decider.and_then(|decider| match decider.choose(&input) {
            Ok(inference) => Some(inference),
            Err(error) => {
                eprintln!("本机判定模型未能判断 {:?}：{error}", input.task);
                failure = Some(error.message);
                None
            }
        });
        Some(Self {
            input,
            inference,
            error: failure,
        })
    }

    pub(super) fn answer(&self) -> Option<Answer> {
        self.inference.as_ref().map(|inference| inference.answer)
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Catalog {
    Voice,
    Paper,
    Textbook,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(super) struct Decision {
    pub(super) field: String,
    pub(super) catalog: Catalog,
    pub(super) candidates: Vec<Candidate>,
    pub(super) suggested: Option<String>,
    pub(super) confidence: Option<u8>,
    pub(super) applied: bool,
    pub(super) model: Option<String>,
    pub(super) evidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model_input: Option<Input>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model_answer: Option<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) inference_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) catalog_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) input_context: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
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
            model_input: None,
            model_answer: None,
            inference_error: None,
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

    pub(super) fn requires_voice_confirmation(&self) -> bool {
        !self.applied || self.model.as_deref() == Some("english-name-gender-v1")
    }

    pub(super) fn accepted(&self) -> Option<&str> {
        self.suggested.as_deref().filter(|_| self.applied)
    }

    fn record_assessment(&mut self, assessment: Option<Assessment>) {
        if let Some(assessment) = assessment {
            self.model_input = Some(assessment.input);
            self.inference_error = assessment.error;
            if let Some(inference) = assessment.inference {
                self.model = Some(format!("sha256:{}", inference.model_sha256));
                self.model_answer = Some(inference.answer);
                if let Answer::Selected { confidence, .. } = inference.answer
                    && self.applied
                {
                    self.confidence = Some(confidence);
                }
            }
        }
        if !self.applied {
            self.suggested = None;
            self.confidence = None;
        }
    }

    pub(super) fn title(
        unit_id: &str,
        suggestion: &wordtts_protocol::TextbookTitleSuggestion,
        input_context: String,
        model_sha256: Option<String>,
    ) -> Self {
        use wordtts_protocol::{Language, TextbookTitleOrigin};
        let field = match suggestion.language {
            Language::Chinese => "name_zh",
            Language::English => "name_en",
        };
        let (model, evidence) = match suggestion.origin {
            TextbookTitleOrigin::Published => (None, "乐学已发布课名"),
            TextbookTitleOrigin::LocalTranslation => (
                model_sha256.map(|sha256| format!("sha256:{sha256}")),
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
            model_input: None,
            model_answer: None,
            inference_error: None,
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
