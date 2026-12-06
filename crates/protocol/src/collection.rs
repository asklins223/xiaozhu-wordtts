//! 本机训练数据采集的状态与导出记录。

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CollectionStatus {
    pub tasks: usize,
    pub events: usize,
    #[serde(default)]
    pub automation_events: usize,
    pub eligible: usize,
    pub weak: usize,
    pub quarantine: usize,
    pub exports: usize,
    pub bytes: u64,
    #[serde(default)]
    pub exports_recent: Vec<CollectionExport>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CollectionExport {
    pub id: String,
    pub created_at: u64,
    pub bytes: u64,
    pub sha256: String,
    pub tasks: usize,
}
