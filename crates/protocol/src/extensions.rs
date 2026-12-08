//! 设置中心的扩展资源状态。

use serde::{Deserialize, Serialize};

pub const MAX_AUTOMATION_MODEL_BYTES: usize = 3 * 1024 * 1024 * 1024;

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
    #[serde(default)]
    pub automation_model: ExtensionItem,
    pub browser: ExtensionItem,
    pub voice_cache: ExtensionItem,
}
