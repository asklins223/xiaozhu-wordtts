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
