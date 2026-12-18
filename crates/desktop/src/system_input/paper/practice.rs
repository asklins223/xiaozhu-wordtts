use gpui::Context;
use wordtts_protocol::{
    PaperCategory, PaperChoice, PaperEntryMode, PaperPracticeTemplates, SystemInputConfig,
};

use super::{SystemInput, SystemInputField};
use crate::{Desktop, Overlay, system_input::SetupIssue};

impl SystemInput {
    pub(crate) fn paper_revision_scope_locked(&self) -> bool {
        self.paper_edit_version.is_some()
            && !self.paper.entry_mode.is_whole()
            && !self.paper_setup.practice_sections.is_empty()
            && self.state.as_ref().is_some_and(|state| {
                state
                    .units
                    .iter()
                    .any(|unit| unit.may_have_platform_record())
            })
    }

    pub(crate) fn paper_revision_locks_section(&self, index: usize) -> bool {
        self.paper_edit_version.is_some()
            && self.state.as_ref().is_some_and(|state| {
                self.paper_setup
                    .practice_sections
                    .get(index)
                    .is_some_and(|section| {
                        state.units.iter().any(|unit| {
                            unit.unit.id == section.id && unit.may_have_platform_record()
                        })
                    })
            })
    }

    pub(in crate::system_input) fn practice_template(&self, index: usize) -> Option<&PaperChoice> {
        let PaperEntryMode::BySection { templates, .. } = &self.paper.entry_mode else {
            return None;
        };
        templates.get(&self.paper_setup.practice_sections.get(index)?.id)
    }

    pub(in crate::system_input) fn save_practice_name(
        &mut self,
        index: usize,
        value: String,
    ) -> anyhow::Result<()> {
        let section = self
            .paper_setup
            .practice_sections
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("找不到专项对应的大题"))?;
        let default_name = self.paper.default_section_name(&section.title);
        let PaperEntryMode::BySection { names, .. } = &mut self.paper.entry_mode else {
            anyhow::bail!("请选择分开录入后再设置专项名称");
        };
        if value.is_empty() || value == default_name {
            names.remove(&section.id);
        } else {
            names.insert(section.id.clone(), value);
        }
        Ok(())
    }

    pub(super) fn practice_template_choices(
        &self,
        index: usize,
    ) -> Option<&PaperPracticeTemplates> {
        let section = self.paper_setup.practice_sections.get(index)?;
        self.current_template_review()?.sections.get(&section.id)
    }

    pub(in crate::system_input) fn paper_template_issues(&self) -> Vec<SetupIssue> {
        if self.paper.entry_mode.is_whole() {
            let message = match self.current_template_review() {
                _ if !self.paper_setup.templates.has_data() => Some("请先同步模板"),
                None if self.checking_paper_templates() => Some("正在核对平台模板题型"),
                None => Some("请在「平台模板」中核对题型"),
                Some(review) if review.choices.is_empty() => Some("当前范围没有适用的模板"),
                Some(_) if self.paper.validate_template().is_err() => Some("请选择平台模板"),
                Some(review)
                    if !review.choices.iter().any(|choice| {
                        choice.id == self.paper.template_id
                            && choice.label == self.paper.template_name
                    }) =>
                {
                    Some("原模板与文稿题型不符，请重新选择")
                }
                Some(_) => None,
            };
            return message
                .into_iter()
                .map(|message| SetupIssue {
                    message: message.into(),
                    field: Some(SystemInputField::PaperTemplate),
                })
                .collect();
        }
        if self.paper_setup.practice_sections.is_empty() {
            return vec![SetupIssue {
                message: "此文稿没有可拆分的套卷大题".into(),
                field: None,
            }];
        }
        self.paper_setup
            .practice_sections
            .iter()
            .enumerate()
            .filter_map(|(index, section)| {
                if self.paper_revision_locks_section(index) {
                    return None;
                }
                let available = self.practice_template_choices(index);
                if let (Some(available), Some(selected)) =
                    (available, self.practice_template(index))
                    && available.choices.contains(selected)
                {
                    return None;
                }
                let message = if self.checking_paper_templates() {
                    "正在核对专项模板题型".into()
                } else if available.is_some_and(|available| available.choices.is_empty()) {
                    format!("当前地区没有「{}」的专项模板", section.title)
                } else {
                    format!("请选择「{}」的专项模板", section.title)
                };
                Some(SetupIssue {
                    message,
                    field: Some(SystemInputField::PaperSectionTemplate(index)),
                })
            })
            .collect()
    }

    pub(super) fn autofill_practice_templates(&mut self) {
        let Some(review) = self.current_template_review() else {
            return;
        };
        let PaperEntryMode::BySection { templates, .. } = &self.paper.entry_mode else {
            return;
        };
        let templates = self
            .paper_setup
            .practice_sections
            .iter()
            .enumerate()
            .filter_map(|(index, section)| {
                let id = &section.id;
                if self.paper_revision_locks_section(index) {
                    return templates
                        .get(id)
                        .cloned()
                        .map(|choice| (id.clone(), choice));
                }
                let available = review.sections.get(id)?;
                let choice = templates
                    .get(id)
                    .filter(|choice| available.choices.contains(choice))
                    .or(available.recommended.as_ref())?;
                Some((id.clone(), choice.clone()))
            })
            .collect();
        if let PaperEntryMode::BySection {
            templates: selected,
            ..
        } = &mut self.paper.entry_mode
        {
            *selected = templates;
        }
    }
}

impl Desktop {
    pub(crate) fn open_paper_input_revision(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.workflow.active() {
            return;
        }
        let Some(state) = self
            .system_input
            .state
            .as_ref()
            .filter(|state| state.can_revise_paper())
        else {
            return;
        };
        let SystemInputConfig::Paper(config) = &state.plan.config else {
            return;
        };
        self.system_input.paper.clone_from(config);
        if self.system_input.paper_setup.practice_sections.is_empty()
            && !self.system_input.paper.entry_mode.is_whole()
        {
            self.system_input.paper.entry_mode = PaperEntryMode::Whole;
            self.system_input.paper.clear_template();
            self.system_input.paper.paper_type_id = None;
            self.system_input.paper.paper_type_label = None;
            self.system_input.paper.category = PaperCategory::QuestionPractice;
        }
        self.system_input.paper_edit_version = Some(state.version);
        self.system_input.paper_setup.inactive_split = None;
        self.system_input.close_editor();
        self.system_input.expanded_catalog = None;
        self.system_input.paper_picker = None;
        self.system_input.config_imported = false;
        self.system_input.error = None;
        self.system_input
            .setup_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        self.workflow.show_input_draft = false;
        self.overlay = Some(Overlay::SystemInput);
        self.load_paper_setup(cx);
        self.review_open_paper_templates(cx);
        cx.notify();
    }

    pub(crate) fn set_paper_entry_mode(&mut self, mode: PaperEntryMode, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.system_input.paper_revision_scope_locked()
            || !self.finish_active_field(cx)
            || self.system_input.paper_setup.practice_sections.is_empty()
        {
            return;
        }
        let category = if mode.is_whole() {
            PaperCategory::ListeningExam
        } else {
            PaperCategory::QuestionPractice
        };
        self.system_input.close_editor();
        self.system_input.expanded_catalog = None;
        self.system_input.mark_key_edited("paper:category");
        let current = &mut self.system_input.paper.entry_mode;
        let inactive = &mut self.system_input.paper_setup.inactive_split;
        if current.is_whole() && !mode.is_whole() {
            *current = inactive.take().unwrap_or(mode);
        } else if !current.is_whole() && mode.is_whole() {
            *inactive = Some(std::mem::replace(current, mode));
        }
        self.system_input.apply_paper_category(category);
        self.system_input.apply_paper_type_hint();
        self.system_input.error = None;
        self.persist_input_choice("paper:category", cx);
        self.review_open_paper_templates(cx);
        cx.notify();
    }
}
