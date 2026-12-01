//! 试卷录入的离线选项：省市区三级目录、学段/年级和内置试卷类型。
//!
//! 地区快照来自旧版 v3.4.15 的 `electron/renderer/data/region-tree.json`
//! （version 2026-09-03），保留原始稳定 ID、标签和源顺序，只去掉旧版
//! 渲染用的 sort/createTime 字段；学段、年级和试卷类型取自旧版
//! `electron/renderer/modules/core/runtime-state.js` 的
//! SYSTEM_INPUT_STAGES、SYSTEM_INPUT_GRADES、SYSTEM_INPUT_PAPER_TYPES。
//! 数据在首次使用时解析并复用，不随任务变化，也不访问外部平台。

use std::sync::OnceLock;

use anyhow::{Result, bail};
use wordtts_protocol::{PaperConfig, PaperOptions};

use crate::error::ServiceError;
use crate::store::Store;

mod data;

#[cfg(test)]
mod tests;

/// 返回内置录入选项；首次调用解析内置快照，之后复用同一份数据。
pub(crate) fn options() -> Result<&'static PaperOptions> {
    static OPTIONS: OnceLock<Result<PaperOptions, String>> = OnceLock::new();
    match OPTIONS.get_or_init(|| data::build().map_err(|error| format!("{error:#}"))) {
        Ok(options) => Ok(options),
        Err(message) => bail!("内置录入选项不可用：{message}"),
    }
}

pub(crate) fn validate_target(store: &Store, config: &PaperConfig) -> Result<(), ServiceError> {
    options()
        .map_err(ServiceError::internal)?
        .validate_selection(config)
        .map_err(ServiceError::invalid)?;
    let templates = super::paper_catalog::load(store)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::conflict("请先同步乐学模板"))?;
    if !templates.contains_selection(config) {
        return Err(ServiceError::invalid(
            "当前模板已变更或不适用于所选范围，请重新选择",
        ));
    }
    Ok(())
}
