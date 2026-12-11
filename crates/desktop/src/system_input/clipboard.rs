use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{ClipboardItem, Context, point, px};
use serde::{Deserialize, Serialize};
use wordtts_protocol::{
    EntryKind, EntryUnit, PaperCategory, PaperConfig, PaperEntryMode, PaperPracticeSection,
    PaperTemplateCatalog, SystemInputConfig, SystemInputPlan, TextbookConfig, TextbookInputDraft,
    TextbookUnitScope,
};

use super::{ClassificationField, SystemInput};
use crate::Desktop;
use crate::app::config_clipboard::{ConfigCopy, TaskClipboard};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InputCopy {
    Config,
    Names,
    Unit(String),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "wordtts_entry_config", rename_all = "snake_case")]
pub(crate) enum EntryClipboardConfig {
    Paper {
        config: PaperConfig,
    },
    Textbook {
        config: TextbookConfig,
        source_records: BTreeMap<String, String>,
    },
}

impl EntryClipboardConfig {
    pub(crate) fn from_plan(plan: &SystemInputPlan) -> Self {
        match &plan.config {
            SystemInputConfig::Paper(config) => Self::Paper {
                config: config.clone(),
            },
            SystemInputConfig::Textbook(config) => Self::textbook(config, &plan.units),
        }
    }

    fn textbook(config: &TextbookConfig, units: &[EntryUnit]) -> Self {
        Self::Textbook {
            config: config.clone(),
            source_records: record_titles(units),
        }
    }

    fn from_clipboard(text: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Clipboard {
            Entry(EntryClipboardConfig),
            Task(TaskClipboard),
        }

        match serde_json::from_str(text).context("剪贴板里没有有效的 WordTTS 录入配置")?
        {
            Clipboard::Entry(config)
            | Clipboard::Task(TaskClipboard::Task { entry: config, .. }) => Ok(config),
            Clipboard::Task(TaskClipboard::Voice { .. }) => {
                bail!("剪贴板里只有音色配置，请先复制录入配置或全部配置")
            }
        }
    }
}

fn record_titles(units: &[EntryUnit]) -> BTreeMap<String, String> {
    units
        .iter()
        .map(|unit| (unit.id.clone(), unit.title.clone()))
        .collect()
}

impl Desktop {
    pub(crate) fn copy_system_input_setup(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.system_input.setup_issue().is_some() {
            return;
        }
        let config = match self.system_input.kind {
            EntryKind::Paper => EntryClipboardConfig::Paper {
                config: self.system_input.paper.clone(),
            },
            EntryKind::Textbook => {
                let Some(draft) = &self.system_input.textbook else {
                    return;
                };
                EntryClipboardConfig::textbook(&draft.config, &draft.units)
            }
        };
        self.copy_entry_config(config, cx);
    }

    pub(crate) fn copy_system_input_result(&mut self, target: InputCopy, cx: &mut Context<Self>) {
        let Some(state) = &self.system_input.state else {
            return;
        };
        let plan = &state.plan;
        let result = match &target {
            InputCopy::Config => {
                self.copy_entry_config(EntryClipboardConfig::from_plan(plan), cx);
                return;
            }
            InputCopy::Names => Ok(plan
                .units
                .iter()
                .filter_map(|unit| plan.searchable_name(unit))
                .filter(|name| !name.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n")),
            InputCopy::Unit(id) => plan
                .units
                .iter()
                .find(|unit| &unit.id == id)
                .and_then(|unit| plan.searchable_name(unit))
                .map(|name| name.into_owned())
                .context("该记录缺少平台检索名称"),
        };
        match result {
            Ok(value) if !value.trim().is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(value));
                self.system_input.copied = Some(target);
            }
            Ok(_) => self.system_input.error = Some("没有可复制的平台检索名称".into()),
            Err(error) => self.system_input.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn copy_entry_config(&mut self, config: EntryClipboardConfig, cx: &mut Context<Self>) {
        match serde_json::to_string_pretty(&config) {
            Ok(value) => self.write_config_to_clipboard(ConfigCopy::Entry, value, cx),
            Err(_) => self.system_input.error = Some("无法复制本次录入配置，请重试".into()),
        }
        cx.notify();
    }

    pub(crate) fn import_system_input_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.system_input.paper_revision_scope_locked()
            || !self.finish_active_field(cx)
        {
            return;
        }
        let result = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|value| !value.trim().is_empty())
            .context("剪贴板为空，请先复制录入配置或全部配置")
            .and_then(|value| EntryClipboardConfig::from_clipboard(&value))
            .and_then(|config| self.system_input.import_config(config));
        match result {
            Ok(()) => {
                self.system_input.error = None;
                self.system_input.expanded_catalog = None;
                self.system_input.config_imported = true;
                let field = if self.system_input.kind == EntryKind::Paper {
                    "paper:category"
                } else {
                    "textbook:clipboard"
                };
                self.persist_input_choice(field, cx);
                if self.system_input.kind == EntryKind::Paper {
                    self.review_open_paper_templates(cx);
                }
                self.system_input.paper_setup.details_open = false;
                self.system_input
                    .setup_scroll
                    .set_offset(point(px(0.), px(0.)));
            }
            Err(error) => {
                self.system_input.error = Some(error.to_string());
                self.system_input.config_imported = false;
            }
        }
        cx.notify();
    }
}

impl SystemInput {
    fn import_config(&mut self, clipboard: EntryClipboardConfig) -> Result<()> {
        match (self.kind, clipboard) {
            (EntryKind::Paper, EntryClipboardConfig::Paper { config }) => {
                let sections = &self.paper_setup.practice_sections;
                ensure!(
                    if sections.is_empty() {
                        !self.paper_setup.category_from_document
                            || self.paper.category == config.category
                    } else {
                        !config.entry_mode.is_whole()
                            || config.category == PaperCategory::ListeningExam
                    },
                    "配置的试卷分类与当前文稿不同，请核对「识别信息」里的分类"
                );
                let options = self
                    .paper_setup
                    .options
                    .as_ref()
                    .context("请读取录入选项后再导入配置")?;
                validate_paper_values(&config, sections, self.paper_setup.templates.data.as_ref())?;
                options
                    .validate_selection(&config)
                    .map_err(anyhow::Error::msg)?;
                self.paper_setup.grade_from_document &= self.paper.stage_id == config.stage_id
                    && self.paper.grade_id == config.grade_id;
                self.paper_setup.year_from_document &= self.paper.year == config.year;
                self.paper = config;
                for key in [
                    "paper:name",
                    "paper:year",
                    "paper:duration",
                    "paper:category",
                ] {
                    self.mark_key_edited(key);
                }
            }
            (
                EntryKind::Textbook,
                EntryClipboardConfig::Textbook {
                    config,
                    source_records,
                },
            ) => {
                let draft = self.textbook.as_mut().context("课文配置仍在读取")?;
                let config = match_textbook_records(draft, config, source_records)?;
                self.book_overrides = config
                    .units
                    .iter()
                    .map(|unit| {
                        ClassificationField::ALL
                            .into_iter()
                            .filter(|field| {
                                unit.classification.as_ref().is_some_and(|book| {
                                    field.value(book) != field.value(&config.classification)
                                })
                            })
                            .collect()
                    })
                    .collect();
                draft.config = config;
            }
            _ => bail!("配置类型与当前文稿不匹配"),
        }
        Ok(())
    }
}

fn valid_line(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 256 && !value.chars().any(char::is_control)
}

fn validate_paper_values(
    config: &PaperConfig,
    sections: &[PaperPracticeSection],
    catalog: Option<&PaperTemplateCatalog>,
) -> Result<()> {
    config.validate_year().map_err(anyhow::Error::msg)?;
    config.validate_duration().map_err(anyhow::Error::msg)?;
    config.validate_entry_mode().map_err(anyhow::Error::msg)?;
    let validate_template = |target: &PaperConfig| -> Result<()> {
        target.validate_template().map_err(anyhow::Error::msg)?;
        ensure!(valid_line(&target.template_name), "平台模板名称无效");
        ensure!(
            catalog.is_none_or(|catalog| catalog.contains_selection(target)),
            "配置中的平台模板在当前目录不可用，请同步模板目录后重试"
        );
        Ok(())
    };
    let PaperEntryMode::BySection { templates, names } = &config.entry_mode else {
        config.validate_name().map_err(anyhow::Error::msg)?;
        return validate_template(config);
    };
    ensure!(
        !sections.is_empty()
            && templates.len() == sections.len()
            && names.keys().all(|id| templates.contains_key(id)),
        "配置的专项与当前文稿的大题不匹配"
    );
    config
        .validate_practice_names(sections)
        .map_err(|(_, message)| anyhow::Error::msg(message))?;
    for section in sections {
        let target = config
            .unit_target(&section.id, &section.title, true)
            .with_context(|| format!("配置缺少「{}」的专项模板", section.title))?;
        validate_template(&target)?;
    }
    Ok(())
}

fn match_textbook_records(
    draft: &TextbookInputDraft,
    mut config: TextbookConfig,
    source_records: BTreeMap<String, String>,
) -> Result<TextbookConfig> {
    ensure!(
        source_records == record_titles(&draft.units),
        "配置的课文记录与当前文稿不匹配"
    );
    if matches!(draft.unit_scope, TextbookUnitScope::PerRecord { .. }) {
        ensure!(
            config.classification.unit.is_empty()
                && config
                    .units
                    .iter()
                    .all(|record| record.classification.is_some()),
            "当前文稿需要为每条课文单独设置教材单元"
        );
    }
    let count = config.units.len();
    let mut rows: BTreeMap<_, _> = std::mem::take(&mut config.units)
        .into_iter()
        .map(|record| (record.unit_id.clone(), record))
        .collect();
    ensure!(
        count == rows.len() && count == draft.units.len(),
        "配置的课文记录有缺失或重复"
    );
    for current in &draft.config.units {
        let mut row = rows
            .remove(&current.unit_id)
            .context("配置的课文记录与当前文稿不匹配")?;
        let book = row
            .classification
            .as_ref()
            .unwrap_or(&config.classification);
        ensure!(
            [
                &row.name_zh,
                &row.name_en,
                &row.lesson,
                &book.version,
                &book.stage,
                &book.grade,
                &book.volume,
                &book.unit
            ]
            .into_iter()
            .all(|value| valid_line(value)),
            "课文名称、课时和教材位置需要填写完整"
        );
        row.form = current.form;
        config.units.push(row);
    }
    ensure!(rows.is_empty(), "配置的课文记录与当前文稿不匹配");
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{
        PaperCategory, PaperChoice, PaperCity, PaperOptions, PaperProvince, PaperStage,
        TextbookClassification, TextbookForm, TextbookUnitConfig,
    };

    fn unit(id: &str, title: &str) -> EntryUnit {
        EntryUnit {
            id: id.into(),
            title: title.into(),
            group_path: vec![],
            question_id: None,
            segment_ids: vec![],
        }
    }

    #[test]
    fn paper_result_copies_exact_search_names_and_imports_every_field() -> Result<()> {
        let mut input = SystemInput {
            kind: EntryKind::Paper,
            ..Default::default()
        };
        let choice = |id: &str, label: &str| PaperChoice {
            id: id.into(),
            label: label.into(),
        };
        input.paper_setup.options = Some(PaperOptions {
            provinces: vec![PaperProvince {
                choice: choice("44", "广东省"),
                cities: vec![PaperCity {
                    choice: choice("4403", "深圳市"),
                    districts: vec![choice("440303", "罗湖区")],
                }],
            }],
            stages: vec![PaperStage {
                choice: choice("2", "初中"),
                grades: vec![choice("7", "七年级")],
            }],
            paper_types: vec![choice("1", "单元测试")],
            region_snapshot: None,
        });
        let config = PaperConfig {
            name: "平台检索用名称".into(),
            province_id: "44".into(),
            province_label: "广东省".into(),
            city_id: "4403".into(),
            city_label: "深圳市".into(),
            district_ids: vec!["440303".into()],
            district_labels: vec!["罗湖区".into()],
            stage_id: "2".into(),
            stage_label: "初中".into(),
            grade_id: "7".into(),
            grade_label: "七年级".into(),
            year: 2027,
            answer_time_minutes: 35,
            template_id: "qa-1".into(),
            template_name: "七年级模板".into(),
            paper_type_id: Some("1".into()),
            paper_type_label: Some("单元测试".into()),
            ..input.paper.clone()
        };
        let mut plan = SystemInputPlan {
            kind: EntryKind::Paper,
            config: SystemInputConfig::Paper(config.clone()),
            units: vec![unit("0", "原文第一套"), unit("1", "原文第二套")],
            audio_revision: 0,
            payload_hash: String::new(),
            unit_payloads: Default::default(),
        };
        assert_eq!(
            plan.searchable_name(&plan.units[1]).as_deref(),
            Some("平台检索用名称 · 原文第二套")
        );
        plan.units.truncate(1);
        assert_eq!(
            plan.searchable_name(&plan.units[0]).as_deref(),
            Some("平台检索用名称")
        );
        let copied = serde_json::to_string(&EntryClipboardConfig::from_plan(&plan))?;
        input.import_config(EntryClipboardConfig::from_clipboard(&copied)?)?;
        assert_eq!(input.paper, config);

        input.paper_setup.category_from_document = true;
        let wrong_category = PaperConfig {
            category: PaperCategory::QuestionPractice,
            paper_type_id: None,
            paper_type_label: None,
            ..config.clone()
        };
        assert!(
            input
                .import_config(EntryClipboardConfig::Paper {
                    config: wrong_category
                })
                .is_err()
        );
        assert_eq!(input.paper, config);

        let invalid = PaperConfig {
            city_id: "missing".into(),
            ..config.clone()
        };
        assert!(
            input
                .import_config(EntryClipboardConfig::Paper { config: invalid })
                .is_err()
        );
        assert_eq!(input.paper, config);
        input.apply_paper_category(PaperCategory::QuestionPractice);
        assert_eq!(input.paper.answer_time_minutes, 35);
        assert!(input.paper.template_id.is_empty());
        Ok(())
    }

    #[test]
    fn textbook_config_rebinds_records_and_preserves_document_forms() -> Result<()> {
        let class = TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "Unit 3".into(),
        };
        let records = vec![
            unit("0/0", "Unit 3 / 句子跟读"),
            unit("0/1", "Unit 3 / 段落跟读"),
        ];
        let row = |id: &str, name: &str| TextbookUnitConfig {
            unit_id: id.into(),
            name_zh: name.into(),
            name_en: "Understanding Idea".into(),
            lesson: "Section A".into(),
            form: TextbookForm::Paragraph,
            classification: None,
        };
        let mut config = TextbookConfig {
            classification: class.clone(),
            units: vec![row("0/0", "复习句子"), row("0/1", "复习段落")],
        };
        config.units[1].classification = Some(TextbookClassification {
            unit: "Unit 4".into(),
            ..class
        });
        let mut draft = TextbookInputDraft {
            units: records,
            config: config.clone(),
            unit_scope: TextbookUnitScope::Shared,
        };
        draft.config.units[0].form = TextbookForm::RolePlay;
        draft.config.units[0].name_zh.clear();
        let mut input = SystemInput {
            textbook: Some(draft.clone()),
            ..Default::default()
        };
        let plan = SystemInputPlan {
            kind: EntryKind::Textbook,
            config: SystemInputConfig::Textbook(config.clone()),
            units: draft.units.clone(),
            audio_revision: 0,
            payload_hash: String::new(),
            unit_payloads: Default::default(),
        };
        assert_eq!(
            plan.searchable_name(&plan.units[0]).as_deref(),
            Some("复习句子")
        );
        let mut imported = EntryClipboardConfig::from_plan(&plan);
        if let EntryClipboardConfig::Textbook { config, .. } = &mut imported {
            config.units.reverse();
        }
        let copied = serde_json::to_string(&TaskClipboard::Task {
            voice: Default::default(),
            entry: imported,
        })?;
        input.import_config(EntryClipboardConfig::from_clipboard(&copied)?)?;
        config.units[0].form = TextbookForm::RolePlay;
        assert_eq!(input.textbook.as_ref().unwrap().config, config);
        assert!(input.book_overrides[1].contains(&ClassificationField::Unit));

        let mut other = record_titles(&draft.units);
        other.insert("0/1".into(), "另一篇原文".into());
        assert!(
            input
                .import_config(EntryClipboardConfig::Textbook {
                    config: TextbookConfig::default(),
                    source_records: other,
                })
                .is_err()
        );
        assert_eq!(input.textbook.unwrap().config, config);
        Ok(())
    }
}
