//! 试卷录入的离线选项：省市区三级目录、学段/年级和内置试卷类型。
//!
//! 地区快照来自旧版 v3.4.15 的 `electron/renderer/data/region-tree.json`
//! （version 2026-09-03），保留原始稳定 ID、标签和源顺序，只去掉旧版
//! 渲染用的 sort/createTime 字段；学段、年级和试卷类型取自旧版
//! `electron/renderer/modules/core/runtime-state.js` 的
//! SYSTEM_INPUT_STAGES、SYSTEM_INPUT_GRADES、SYSTEM_INPUT_PAPER_TYPES。
//! 数据在首次使用时解析并复用，不随任务变化，也不访问外部平台。

use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use wordtts_protocol::{Job, PaperConfig, PaperEntryMode, PaperOptions, SystemInputConfig};

use crate::error::ServiceError;
use crate::store::Store;

mod data;
mod practice;
mod structure;
pub(crate) use practice::review_practice_templates;
pub(crate) use structure::{TemplateFit, paper_sections, template_fit};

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

pub(crate) fn validate_target(
    store: &Store,
    job: &Job,
    config: &PaperConfig,
) -> Result<(), ServiceError> {
    let options = options().map_err(ServiceError::internal)?;
    options
        .validate_selection(config)
        .map_err(ServiceError::invalid)?;
    let sections = super::plan::practice_sections(job, config)
        .map_err(|error| ServiceError::invalid(error.to_string()))?;
    let templates = super::paper_catalog::load(store)
        .map_err(ServiceError::internal)?
        .ok_or_else(|| ServiceError::conflict("请先同步乐学试卷模板"))?;
    let PaperEntryMode::BySection {
        templates: selected,
        ..
    } = &config.entry_mode
    else {
        let template = templates
            .templates_for(config)
            .find(|item| {
                item.choice.id == config.template_id && item.choice.label == config.template_name
            })
            .ok_or_else(|| ServiceError::invalid("当前模板已变更或不适用于所选范围，请重新选择"))?;
        return validate_whole_structure(job, template);
    };
    let review = job
        .manuscript
        .review
        .as_ref()
        .context("缺少套卷核对结构")
        .map_err(ServiceError::internal)?;
    let previous = super::load(store, job.id).map_err(ServiceError::internal)?;
    let submitted = previous.as_ref().and_then(|state| {
        let SystemInputConfig::Paper(paper) = &state.plan.config else {
            return None;
        };
        let PaperEntryMode::BySection { templates, .. } = &paper.entry_mode else {
            return None;
        };
        Some((&state.units, templates))
    });
    for section in sections {
        if let Some((units, templates)) = submitted
            && selected.get(&section.id) == templates.get(&section.id)
            && units
                .iter()
                .any(|unit| unit.unit.id == section.id && unit.may_have_platform_record())
        {
            // Replanning checks that the whole submitted payload remains identical.
            continue;
        }
        let group = super::plan::group_at_path(&review.groups, &section.group_path)
            .context("找不到专项对应的原文大题")
            .map_err(ServiceError::internal)?;
        let eligible = practice::choices(&templates, config, group);
        if !eligible.choices.contains(&selected[&section.id]) {
            return Err(ServiceError::invalid(format!(
                "「{}」的模板已变更或与录入范围、题型不符，请重新选择",
                section.title
            )));
        }
    }
    Ok(())
}

fn validate_whole_structure(
    job: &Job,
    template: &wordtts_protocol::PaperTemplate,
) -> Result<(), ServiceError> {
    if template_fit(paper_sections(job).as_deref(), template) == TemplateFit::Mismatch {
        return Err(ServiceError::invalid(format!(
            "模板「{}」的题型与文稿不符，请修改录入配置",
            template.choice.label
        )));
    }
    Ok(())
}

pub(super) fn recheck_saved_paper(
    store: &Store,
    job: &Job,
    config: &PaperConfig,
) -> Result<(), ServiceError> {
    if let Some(issue) = job
        .manuscript
        .review
        .as_ref()
        .and_then(|review| review.paper_input_issue())
    {
        return Err(ServiceError::invalid(&issue.message));
    }
    if config.entry_mode.is_whole()
        && let Some(catalog) = super::paper_catalog::load(store).map_err(ServiceError::internal)?
        && let Some(template) = catalog
            .templates_for(config)
            .find(|item| item.choice.id == config.template_id)
    {
        validate_whole_structure(job, template)?;
    }
    Ok(())
}
