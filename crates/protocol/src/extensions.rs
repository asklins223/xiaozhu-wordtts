//! 设置中心的扩展资源状态。

use serde::{Deserialize, Serialize};

pub const MAX_AUTOMATION_MODEL_BYTES: usize = 3 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationModelKind {
    Decision,
    Translation,
}

impl AutomationModelKind {
    pub fn path_segment(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Translation => "translation",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Decision => "本机判定模型",
            Self::Translation => "课名翻译模型",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExtensionItem {
    pub installed: bool,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub processed: u64,
    #[serde(default)]
    pub total: u64,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ExtensionsStatus {
    pub asr: ExtensionItem,
    /// 判定模型：读候选字母的 logits，给出音色、考区、年级、题型和模板建议。
    #[serde(default)]
    pub automation_model: ExtensionItem,
    /// 翻译模型：按训练格式生成课名译稿，只在乐学已发布课名查不到时使用。
    #[serde(default)]
    pub translation_model: ExtensionItem,
    pub browser: ExtensionItem,
    pub voice_cache: ExtensionItem,
}
