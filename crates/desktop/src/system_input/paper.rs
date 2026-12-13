use std::time::Duration;

use chrono::Datelike;
use gpui::{Context, Window};
use wordtts_protocol::{
    PaperCategory, PaperChoice, PaperConfig, PaperEntryMode, PaperOptions, PaperPracticeSection,
    PaperTemplateCatalog, PaperTemplateReview, PaperTemplateReviewRequest,
};

use super::{Catalog, SystemInput, SystemInputField};
use crate::{Desktop, client::Client};

mod practice;

#[derive(Default)]
pub(crate) struct PaperSetup {
    pub(crate) templates: Catalog<PaperTemplateCatalog>,
    pub(crate) options: Option<PaperOptions>,
    pub(crate) options_error: Option<String>,
    pub(crate) loading_options: bool,
    pub(crate) details_open: bool,
    pub(crate) category_from_document: bool,
    pub(crate) grade_from_document: bool,
    pub(crate) year_from_document: bool,
    pub(crate) practice_sections: Vec<PaperPracticeSection>,
    pub(crate) input_issue: Option<String>,
    inactive_split: Option<PaperEntryMode>,
    pub(super) grade_hint: Option<String>,
    pub(super) paper_type_hint: Option<String>,
    pub(super) fetched_facts: bool,
    template_review: Option<(PaperConfig, PaperTemplateReview)>,
    template_reviewing: Option<PaperConfig>,
    pending_province: Option<PaperChoice>,
    pending_districts: Vec<PaperChoice>,
}

impl PaperSetup {
    pub(super) fn reset_suggestions(&mut self) {
        self.grade_hint = None;
        self.paper_type_hint = None;
        self.fetched_facts = false;
        self.details_open = false;
        self.category_from_document = false;
        self.grade_from_document = false;
        self.year_from_document = false;
        self.practice_sections.clear();
        self.input_issue = None;
        self.inactive_split = None;
        self.template_review = None;
        self.template_reviewing = None;
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum PaperPicker {
    Region(RegionStep),
    Template,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum RegionStep {
    Province,
    City,
    District,
}

impl RegionStep {
    pub(crate) fn focus_id(self) -> &'static str {
        match self {
            Self::Province => "paper-province",
            Self::City => "paper-city",
            Self::District => "paper-districts",
        }
    }
}

pub(super) const DEFAULT_ANSWER_TIME_MINUTES: u16 = 30;

pub(super) fn current_paper_year() -> u16 {
    chrono::Local::now().year() as u16
}

impl SystemInputField {
    pub(crate) fn is_paper_choice(self) -> bool {
        matches!(
            self,
            Self::Province
                | Self::City
                | Self::Region
                | Self::PaperStage
                | Self::PaperGrade
                | Self::PaperType
                | Self::PaperTemplate
                | Self::PaperSectionTemplate(_)
        )
    }

    pub(crate) fn is_paper_template(self) -> bool {
        matches!(self, Self::PaperTemplate | Self::PaperSectionTemplate(_))
    }

    pub(crate) fn is_paper_search(self) -> bool {
        matches!(self, Self::Province | Self::City | Self::Region) || self.is_paper_template()
    }

    pub(crate) fn paper_focus_id(self) -> Option<&'static str> {
        use SystemInputField::*;
        Some(match self {
            PaperName => "paper-name",
            Province => "paper-province",
            City => "paper-city",
            Region => "paper-region",
            PaperStage => "paper-stage",
            PaperGrade => "paper-grade",
            PaperYear => "paper-year",
            PaperDuration => "paper-duration",
            PaperType => "paper-type",
            PaperTemplate | PaperSectionTemplate(_) => "paper-template",
            _ => return None,
        })
    }
}

impl SystemInput {
    pub(super) fn apply_paper_category(&mut self, category: PaperCategory) {
        if self.paper.category == category {
            return;
        }
        let use_default_duration =
            self.paper_setup.practice_sections.is_empty() && !self.is_edited_key("paper:duration");
        let paper = &mut self.paper;
        paper.category = category;
        if use_default_duration {
            paper.answer_time_minutes = DEFAULT_ANSWER_TIME_MINUTES;
        }
        paper.clear_template();
        paper.paper_type_id = None;
        paper.paper_type_label = None;
        self.autofill_paper_template();
    }

    pub(crate) fn region_summary(&self) -> String {
        let paper = &self.paper;
        let mut parts: Vec<String> = Vec::new();
        if !paper.province_label.trim().is_empty() {
            parts.push(paper.province_label.clone());
        }
        if !paper.city_label.trim().is_empty() && paper.city_label != paper.province_label {
            parts.push(paper.city_label.clone());
        }
        parts.join(" · ")
    }

    fn enter_region_picker(&mut self, step: RegionStep) {
        let paper = &self.paper;
        self.paper_setup.pending_province = (!paper.province_id.is_empty()).then(|| PaperChoice {
            id: paper.province_id.clone(),
            label: paper.province_label.clone(),
        });
        self.paper_setup.pending_districts = paper
            .district_ids
            .iter()
            .zip(&paper.district_labels)
            .map(|(id, label)| PaperChoice {
                id: id.clone(),
                label: label.clone(),
            })
            .collect();
        self.region_step = step;
    }

    pub(crate) fn region_choices(&self) -> Vec<PaperChoice> {
        let Some(options) = &self.paper_setup.options else {
            return Vec::new();
        };
        let paper = &self.paper;
        match self.region_step {
            RegionStep::Province => options
                .provinces
                .iter()
                .map(|item| item.choice.clone())
                .collect(),
            RegionStep::City => self
                .paper_setup
                .pending_province
                .as_ref()
                .and_then(|selected| options.province(&selected.id))
                .map(|province| {
                    province
                        .cities
                        .iter()
                        .map(|city| city.choice.clone())
                        .collect()
                })
                .unwrap_or_default(),
            RegionStep::District => options
                .province(&paper.province_id)
                .and_then(|province| province.city(&paper.city_id))
                .map(|city| city.districts.clone())
                .unwrap_or_default(),
        }
    }

    pub(crate) fn filtered_region_choices(&self, query: &str) -> Vec<PaperChoice> {
        let query = query.trim().to_lowercase();
        self.region_choices()
            .into_iter()
            .filter(|choice| query.is_empty() || choice.label.to_lowercase().contains(&query))
            .collect()
    }

    pub(crate) fn region_choice_selected(&self, choice: &PaperChoice) -> bool {
        let paper = &self.paper;
        let province = self.paper_setup.pending_province.as_ref();
        match self.region_step {
            RegionStep::Province => province.is_some_and(|item| item.id == choice.id),
            RegionStep::City => {
                province.is_some_and(|item| item.id == paper.province_id)
                    && paper.city_id == choice.id
            }
            RegionStep::District => self.paper_setup.pending_districts.contains(choice),
        }
    }

    pub(crate) fn pending_province(&self) -> Option<&str> {
        self.paper_setup
            .pending_province
            .as_ref()
            .map(|province| province.label.as_str())
    }

    pub(crate) fn pending_district_count(&self) -> usize {
        self.paper_setup.pending_districts.len()
    }

    fn apply_region_choice(&mut self, choice: PaperChoice) {
        match self.region_step {
            RegionStep::Province => {
                self.paper_setup.pending_province = Some(choice);
                self.region_step = RegionStep::City;
            }
            RegionStep::City => {
                if let Some(province) = self.paper_setup.pending_province.take() {
                    self.apply_paper_choice(SystemInputField::Province, province);
                    self.apply_paper_choice(SystemInputField::City, choice);
                }
            }
            RegionStep::District => {
                let districts = &mut self.paper_setup.pending_districts;
                if let Some(index) = districts.iter().position(|item| item.id == choice.id) {
                    districts.remove(index);
                } else {
                    districts.push(choice);
                }
            }
        }
    }

    fn commit_districts(&mut self) {
        (self.paper.district_ids, self.paper.district_labels) = self
            .paper_setup
            .pending_districts
            .drain(..)
            .map(|choice| (choice.id, choice.label))
            .unzip();
    }

    pub(crate) fn can_locate_paper_field(&self, field: SystemInputField) -> bool {
        use SystemInputField::*;
        match field {
            PaperSectionTemplate(i) | PaperSectionName(i)
                if self.paper_revision_locks_section(i) =>
            {
                false
            }
            PaperSectionTemplate(_) | PaperSectionName(_) => {
                self.paper_choice_hint(field).is_none()
            }
            _ if self.paper_revision_scope_locked() => false,
            _ if field.is_paper_search() => self.paper_choice_hint(field).is_none(),
            _ if field.is_paper_choice() => !self.paper_choices(field).is_empty(),
            _ => matches!(field, PaperYear | PaperName | PaperDuration),
        }
    }

    pub(crate) fn paper_choice_hint(&self, field: SystemInputField) -> Option<&'static str> {
        use SystemInputField::*;
        let paper = &self.paper;
        match field {
            City if paper.province_id.is_empty() => Some("先选省份"),
            field if field.is_paper_template() && paper.city_id.is_empty() => Some("先选录入城市"),
            PaperGrade if paper.stage_id.is_empty() => Some("先选学段"),
            PaperType if paper.category == PaperCategory::QuestionPractice => {
                Some("题型专项无需设置")
            }
            PaperTemplate
                if paper.category == PaperCategory::ListeningExam && paper.grade_id.is_empty() =>
            {
                Some("先选录入年级")
            }
            field
                if field.is_paper_choice()
                    && !field.is_paper_template()
                    && self.paper_setup.options.is_none() =>
            {
                Some("等待录入选项")
            }
            _ => None,
        }
    }

    pub(crate) fn paper_choices(&self, field: SystemInputField) -> Vec<PaperChoice> {
        use SystemInputField::*;
        if self.paper_choice_hint(field).is_some() {
            return Vec::new();
        }
        if field == PaperTemplate {
            return self.template_choices();
        }
        if let PaperSectionTemplate(index) = field {
            return self
                .practice_template_choices(index)
                .map_or_else(Vec::new, |available| available.choices.clone());
        }
        let Some(options) = &self.paper_setup.options else {
            return Vec::new();
        };
        let paper = &self.paper;
        let province = options.province(&paper.province_id);
        match field {
            Province => options
                .provinces
                .iter()
                .map(|item| item.choice.clone())
                .collect(),
            City => province
                .map(|item| item.cities.iter().map(|city| city.choice.clone()).collect())
                .unwrap_or_default(),
            PaperStage => options
                .stages
                .iter()
                .map(|item| item.choice.clone())
                .collect(),
            PaperGrade => options
                .stage(&paper.stage_id)
                .map(|stage| stage.grades.clone())
                .unwrap_or_default(),
            PaperType => options.paper_types.clone(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn filtered_paper_choices(
        &self,
        field: SystemInputField,
        query: &str,
    ) -> Vec<PaperChoice> {
        let query = query.trim().to_lowercase();
        self.paper_choices(field)
            .into_iter()
            .filter(|choice| query.is_empty() || choice.label.to_lowercase().contains(&query))
            .collect()
    }

    pub(crate) fn template_choices(&self) -> Vec<PaperChoice> {
        let Some(review) = self.current_template_review() else {
            return Vec::new();
        };
        let mut choices = review.choices.clone();
        choices.sort_by_key(|choice| review.recommended.as_ref() != Some(choice));
        choices
    }

    pub(crate) fn checking_paper_templates(&self) -> bool {
        self.paper_setup.template_reviewing.is_some()
    }

    fn paper_without_template(&self) -> PaperConfig {
        let mut config = self.paper.clone();
        config.clear_template();
        config.name.clear();
        config.district_ids.clear();
        config.district_labels.clear();
        config.year = 0;
        config.answer_time_minutes = 0;
        config.paper_type_id = None;
        config.paper_type_label = None;
        if let PaperEntryMode::BySection { templates, names } = &mut config.entry_mode {
            templates.clear();
            names.clear();
        }
        config
    }

    fn current_template_review(&self) -> Option<&PaperTemplateReview> {
        let catalog = self.paper_setup.templates.data.as_ref()?;
        let (target, review) = self.paper_setup.template_review.as_ref()?;
        (review.catalog_synced_at == catalog.synced_at && *target == self.paper_without_template())
            .then_some(review)
    }

    pub(crate) fn paper_template_fit(
        &self,
        field: SystemInputField,
        choice: &PaperChoice,
    ) -> Option<&'static str> {
        if let SystemInputField::PaperSectionTemplate(index) = field {
            return (self.practice_template_choices(index)?.recommended.as_ref() == Some(choice))
                .then_some("建议模板");
        }
        let review = self.current_template_review()?;
        if review.recommended.as_ref() == Some(choice) {
            Some("建议模板")
        } else if review.matching.contains(choice) {
            Some("题型匹配")
        } else {
            Some("需核对题型")
        }
    }

    pub(crate) fn paper_choice_selected(
        &self,
        field: SystemInputField,
        choice: &PaperChoice,
    ) -> bool {
        use SystemInputField::*;
        let paper = &self.paper;
        match field {
            Province => paper.province_id == choice.id,
            City => paper.city_id == choice.id,
            PaperStage => paper.stage_id == choice.id,
            PaperGrade => paper.grade_id == choice.id,
            PaperType => paper.paper_type_id.as_ref() == Some(&choice.id),
            PaperTemplate => paper.template_id == choice.id && paper.template_name == choice.label,
            PaperSectionTemplate(index) => self.practice_template(index) == Some(choice),
            _ => false,
        }
    }

    fn apply_paper_choice(&mut self, field: SystemInputField, choice: PaperChoice) {
        use SystemInputField::*;
        let PaperChoice { id, label } = choice;
        let grade_stage = (field == PaperGrade)
            .then(|| self.paper_setup.options.as_ref())
            .flatten()
            .and_then(|options| {
                options
                    .stages
                    .iter()
                    .find(|stage| stage.grades.iter().any(|grade| grade.id == id))
            })
            .map(|stage| stage.choice.clone());
        let paper = &mut self.paper;
        match field {
            Province if paper.province_id != id => {
                paper.province_id = id;
                paper.province_label = label;
                paper.city_id.clear();
                paper.city_label.clear();
                paper.district_ids.clear();
                paper.district_labels.clear();
                paper.clear_template();
            }
            City if paper.city_id != id => {
                paper.city_id = id;
                paper.city_label = label;
                paper.district_ids.clear();
                paper.district_labels.clear();
                paper.clear_template();
            }
            PaperStage if paper.stage_id != id => {
                paper.stage_id = id;
                paper.stage_label = label;
                paper.grade_id.clear();
                paper.grade_label.clear();
                if paper.category == PaperCategory::ListeningExam {
                    paper.clear_template();
                }
            }
            PaperGrade if paper.grade_id != id => {
                if let Some(stage) = grade_stage {
                    paper.stage_id = stage.id;
                    paper.stage_label = stage.label;
                }
                paper.grade_id = id;
                paper.grade_label = label;
                if paper.category == PaperCategory::ListeningExam {
                    paper.clear_template();
                }
            }
            PaperType => {
                paper.paper_type_id = Some(id);
                paper.paper_type_label = Some(label);
            }
            PaperTemplate => {
                paper.template_id = id;
                paper.template_name = label;
            }
            PaperSectionTemplate(index) => {
                if let PaperEntryMode::BySection { templates, .. } = &mut paper.entry_mode
                    && let Some(section) = self.paper_setup.practice_sections.get(index)
                {
                    templates.insert(section.id.clone(), PaperChoice { id, label });
                }
            }
            _ => {}
        }
        self.autofill_paper_template();
    }

    pub(crate) fn autofill_paper_template(&mut self) {
        if !self.paper.entry_mode.is_whole() {
            self.autofill_practice_templates();
            return;
        }
        if self
            .paper_setup
            .templates
            .data
            .as_ref()
            .is_some_and(|catalog| !catalog.contains_selection(&self.paper))
        {
            self.paper.clear_template();
        }
    }

    pub(super) fn apply_grade_hint(&mut self) {
        if !self.paper.stage_id.is_empty() && !self.paper.grade_id.is_empty() {
            return;
        }
        let Some(grade) = self.paper_setup.grade_hint.as_deref() else {
            return;
        };
        let Some(options) = &self.paper_setup.options else {
            return;
        };
        let mut matches = options
            .stages
            .iter()
            .filter(|stage| {
                self.paper.stage_id.is_empty() || stage.choice.id == self.paper.stage_id
            })
            .flat_map(|stage| {
                stage
                    .grades
                    .iter()
                    .filter(move |choice| choice.label == grade)
                    .map(move |choice| (&stage.choice, choice))
            });
        if let Some((stage, grade)) = matches.next()
            && matches.next().is_none()
        {
            let (stage, grade) = (stage.clone(), grade.clone());
            self.apply_paper_choice(SystemInputField::PaperStage, stage);
            self.apply_paper_choice(SystemInputField::PaperGrade, grade);
            self.paper_setup.grade_from_document = true;
        }
    }

    pub(super) fn apply_paper_type_hint(&mut self) {
        if self.paper.category != PaperCategory::ListeningExam || self.is_edited_key("paper:type") {
            return;
        }
        let Some(label) = self.paper_setup.paper_type_hint.as_deref() else {
            return;
        };
        let Some(choice) = self
            .paper_setup
            .options
            .as_ref()
            .and_then(|options| {
                options
                    .paper_types
                    .iter()
                    .find(|choice| choice.label == label)
            })
            .cloned()
        else {
            return;
        };
        self.apply_paper_choice(SystemInputField::PaperType, choice);
    }
}

impl Desktop {
    pub(super) fn review_open_paper_templates(&mut self, cx: &mut Context<Self>) {
        let paper = &self.system_input.paper;
        let target_ready = paper.validate_region().is_ok()
            && (paper.category == PaperCategory::QuestionPractice
                || paper.validate_stage_grade().is_ok());
        if self.system_input.paper_setup.input_issue.is_some()
            || self.system_input.current_template_review().is_some()
            || !self.system_input.paper_setup.templates.has_data()
            || !target_ready
        {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let (id, version, revision) = (job.id, job.version, self.system_input.revision);
        let target = self.system_input.paper_without_template();
        if self.system_input.paper_setup.template_reviewing.as_ref() == Some(&target) {
            return;
        }
        self.system_input.paper_setup.template_reviewing = Some(target.clone());
        let request = PaperTemplateReviewRequest {
            expected_version: version,
            config: target.clone(),
        };
        Self::request(
            cx,
            move || client.paper_template_review(id, &request),
            move |this, result, cx| {
                if this.system_input.revision != revision {
                    return;
                }
                if this.system_input.paper_setup.template_reviewing.as_ref() == Some(&target) {
                    this.system_input.paper_setup.template_reviewing = None;
                }
                if this.system_input.paper_without_template() != target {
                    this.review_open_paper_templates(cx);
                    return;
                }
                match result {
                    Ok(Some(review))
                        if this
                            .system_input
                            .paper_setup
                            .templates
                            .data
                            .as_ref()
                            .is_some_and(|catalog| {
                                catalog.synced_at == review.catalog_synced_at
                            }) =>
                    {
                        let recommended = review.recommended.clone();
                        this.system_input.paper_setup.template_review = Some((target, review));
                        if !this.system_input.paper.entry_mode.is_whole() {
                            this.system_input.autofill_practice_templates();
                        } else if !this.workflow.state.input_reviewed
                            && !this.system_input.is_edited_key("paper:template")
                            && this.system_input.paper.template_id.is_empty()
                            && let Some(choice) = recommended
                        {
                            this.system_input
                                .apply_paper_choice(SystemInputField::PaperTemplate, choice);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => this.system_input.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn load_paper_setup(&mut self, cx: &mut Context<Self>) {
        self.load_paper_options(cx);
        self.request_catalog(
            |input| &mut input.paper_setup.templates,
            Client::paper_templates,
            false,
            Duration::ZERO,
            cx,
        );
    }

    pub(crate) fn load_paper_options(&mut self, cx: &mut Context<Self>) {
        let setup = &mut self.system_input.paper_setup;
        if setup.options.is_some() || setup.loading_options {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        setup.loading_options = true;
        setup.options_error = None;
        Self::request(
            cx,
            move || client.paper_options(),
            |this, result, cx| {
                let setup = &mut this.system_input.paper_setup;
                setup.loading_options = false;
                match result {
                    Ok(options) => {
                        setup.options = Some(options);
                        if !this.workflow.state.input_reviewed {
                            this.system_input.apply_grade_hint();
                            this.system_input.apply_paper_type_hint();
                        }
                    }
                    Err(error) => setup.options_error = Some(error.to_string()),
                }
                this.review_open_paper_templates(cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(crate) fn sync_paper_templates(&mut self, cx: &mut Context<Self>) {
        self.request_catalog(
            |input| &mut input.paper_setup.templates,
            Client::paper_templates,
            true,
            Duration::ZERO,
            cx,
        );
    }

    pub(crate) fn set_paper_category(&mut self, category: PaperCategory, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.finish_active_field(cx) {
            return;
        }
        self.system_input.mark_key_edited("paper:category");
        self.system_input.apply_paper_category(category);
        self.system_input.apply_paper_type_hint();
        self.persist_input_choice("paper:category", cx);
        self.review_open_paper_templates(cx);
        self.system_input.error = None;
        cx.notify();
    }

    pub(crate) fn close_paper_picker(&mut self, cx: &mut Context<Self>) {
        let return_focus = match self.system_input.paper_picker.take() {
            Some(PaperPicker::Template) => "paper-template",
            Some(PaperPicker::Region(step)) => step.focus_id(),
            None => return,
        };
        self.system_input.close_editor();
        self.system_input.expanded_catalog = None;
        self.focus_after_render = Some(return_focus);
        cx.notify();
    }

    pub(crate) fn locate_paper_issue(
        &mut self,
        field: SystemInputField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use SystemInputField::*;
        if !self.system_input.can_locate_paper_field(field) || !self.finish_active_field(cx) {
            return;
        }
        if matches!(field, PaperStage | PaperGrade | PaperYear) {
            self.system_input.paper_setup.details_open = true;
        }
        if let Some(anchor) = self.system_input.paper_anchor(field) {
            anchor.scroll_to(window, cx);
        }
        if field.is_paper_search() {
            self.open_paper_search(field, window, cx);
        } else if field.is_paper_choice() {
            self.system_input.close_editor();
            self.system_input.expanded_catalog = Some(field);
            if let Some(id) = field.paper_focus_id() {
                window.focus(&self.focus_item(id, cx), cx);
            }
            cx.notify();
        } else {
            let value = self.system_input.paper_field_value(field);
            self.start_inline_field_edit(field, value, window, cx);
        }
    }

    pub(crate) fn open_paper_search(
        &mut self,
        field: SystemInputField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_active_field(cx) {
            return;
        }
        self.system_input.close_editor();
        self.system_input.paper_picker = None;
        let step = match field {
            SystemInputField::Province => Some(RegionStep::Province),
            SystemInputField::City => Some(RegionStep::City),
            SystemInputField::Region => Some(RegionStep::District),
            _ => None,
        };
        if let Some(step) = step {
            self.system_input.enter_region_picker(step);
            self.system_input.region_step = step;
        }
        self.system_input.expanded_catalog = Some(field);
        self.review_open_paper_templates(cx);
        self.open_system_input_editor(String::new(), window, cx);
        self.focus_region_search(cx);
        cx.notify();
    }

    pub(crate) fn close_paper_search(&mut self, cx: &mut Context<Self>) {
        let focus = match self.system_input.expanded_catalog {
            Some(SystemInputField::Province) => RegionStep::Province.focus_id(),
            Some(SystemInputField::City) => RegionStep::City.focus_id(),
            Some(SystemInputField::Region) => RegionStep::District.focus_id(),
            Some(field) if field.is_paper_template() => field.paper_focus_id().unwrap(),
            _ => return,
        };
        self.system_input.expanded_catalog = None;
        self.system_input.close_editor();
        self.focus_after_render = Some(focus);
        cx.notify();
    }

    pub(crate) fn select_inline_region(
        &mut self,
        field: SystemInputField,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(choice) = self
            .system_input
            .region_choices()
            .into_iter()
            .find(|choice| choice.id == id)
        else {
            return;
        };
        match field {
            SystemInputField::Province | SystemInputField::City => {
                self.system_input.apply_paper_choice(field, choice.clone());
                self.persist_input_choice(self.system_input.choice_key(field), cx);
                self.review_open_paper_templates(cx);
                self.system_input.error = None;
                self.close_paper_search(cx);
            }
            SystemInputField::Region => {
                self.system_input.apply_region_choice(choice);
                self.system_input.error = None;
                self.focus_after_render = Some("system-input-editor");
                cx.notify();
            }
            _ => {}
        }
    }

    pub(crate) fn finish_inline_districts(&mut self, cx: &mut Context<Self>) {
        self.system_input.commit_districts();
        self.system_input.autofill_paper_template();
        self.persist_input_choice("paper:districts", cx);
        self.close_paper_search(cx);
    }

    pub(crate) fn select_inline_paper_choice(
        &mut self,
        field: SystemInputField,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let selecting_template = field.is_paper_template();
        let choices = if selecting_template {
            self.system_input
                .filtered_paper_choices(field, self.system_input.field_text(cx))
        } else {
            self.system_input.paper_choices(field)
        };
        let Some(choice) = choices.iter().find(|item| item.id == id).cloned() else {
            return;
        };
        self.system_input.apply_paper_choice(field, choice);
        if field == SystemInputField::PaperType {
            self.system_input.mark_key_edited("paper:type");
        }
        self.system_input.error = None;
        let field = self.system_input.choice_key(field);
        if selecting_template {
            self.persist_input_choice_with_templates(field, choices, cx);
            self.close_paper_search(cx);
        } else {
            if matches!(field.as_str(), "paper.stage" | "paper.grade") {
                self.review_open_paper_templates(cx);
            }
            self.persist_input_choice(field, cx);
            self.system_input.expanded_catalog = None;
            cx.notify();
        }
    }

    pub(crate) fn select_region_choice(&mut self, id: &str, cx: &mut Context<Self>) {
        if !matches!(self.system_input.paper_picker, Some(PaperPicker::Region(_))) {
            return;
        }
        let Some(choice) = self
            .system_input
            .region_choices()
            .into_iter()
            .find(|item| item.id == id)
        else {
            return;
        };
        let step = self.system_input.region_step;
        self.system_input.apply_region_choice(choice);
        self.system_input.error = None;
        match step {
            RegionStep::Province => {
                let cities = self.system_input.region_choices();
                if let [city] = cities.as_slice()
                    && self.system_input.pending_province() == Some(city.label.as_str())
                {
                    self.system_input.apply_region_choice(city.clone());
                    self.persist_input_choice("paper.city", cx);
                    self.review_open_paper_templates(cx);
                    self.close_paper_picker(cx);
                } else {
                    self.focus_region_search(cx);
                }
            }
            RegionStep::City => {
                self.persist_input_choice("paper.city", cx);
                self.review_open_paper_templates(cx);
                self.close_paper_picker(cx);
            }
            RegionStep::District => {}
        }
        cx.notify();
    }

    pub(crate) fn set_region_step(&mut self, step: RegionStep, cx: &mut Context<Self>) {
        self.system_input.region_step = step;
        self.focus_region_search(cx);
        cx.notify();
    }

    pub(crate) fn finish_region_picker(&mut self, cx: &mut Context<Self>) {
        if self.system_input.paper_picker == Some(PaperPicker::Region(RegionStep::District)) {
            self.system_input.commit_districts();
            self.persist_input_choice("paper:districts", cx);
            self.close_paper_picker(cx);
        }
    }

    fn focus_region_search(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.system_input.editor {
            editor.update(cx, |editor, cx| editor.clear(cx));
        }
        self.system_input
            .field_scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.focus_after_render = Some("system-input-editor");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{PaperOptions, PaperStage, PaperTemplate};

    fn choice(id: &str, label: &str) -> PaperChoice {
        PaperChoice {
            id: id.into(),
            label: label.into(),
        }
    }

    #[test]
    fn paper_grades_follow_the_selected_stage() {
        let mut input = SystemInput::default();
        input.paper_setup.options = Some(PaperOptions {
            provinces: Vec::new(),
            stages: vec![
                PaperStage {
                    choice: choice("junior", "初中"),
                    grades: vec![choice("7", "七年级"), choice("8", "八年级")],
                },
                PaperStage {
                    choice: choice("senior", "高中"),
                    grades: vec![choice("10", "十年级"), choice("11", "十一年级")],
                },
            ],
            paper_types: Vec::new(),
            region_snapshot: None,
        });
        input.apply_paper_choice(SystemInputField::PaperStage, choice("junior", "初中"));
        assert_eq!(
            input
                .paper_choices(SystemInputField::PaperGrade)
                .into_iter()
                .map(|grade| grade.id)
                .collect::<Vec<_>>(),
            ["7", "8"]
        );
        input.apply_paper_choice(SystemInputField::PaperGrade, choice("7", "七年级"));
        input.paper.template_id = "old-template".into();
        input.paper.template_name = "旧模板".into();
        input.apply_paper_choice(SystemInputField::PaperStage, choice("senior", "高中"));
        assert!(input.paper.grade_id.is_empty());
        assert!(input.paper.grade_label.is_empty());
        assert!(input.paper.template_id.is_empty());
        assert_eq!(
            input
                .paper_choices(SystemInputField::PaperGrade)
                .into_iter()
                .map(|grade| grade.id)
                .collect::<Vec<_>>(),
            ["10", "11"]
        );
    }

    #[test]
    fn region_change_keeps_previous_target_until_a_city_is_chosen() {
        let mut input = SystemInput::default();
        input.paper.category = PaperCategory::QuestionPractice;
        input.apply_paper_choice(SystemInputField::Province, choice("44", "广东省"));
        input.apply_paper_choice(SystemInputField::City, choice("4403", "深圳市"));
        input.enter_region_picker(RegionStep::District);
        input.apply_region_choice(choice("440305", "南山区"));
        assert!(input.paper.district_ids.is_empty());
        input.commit_districts();
        assert_eq!(input.paper.district_ids, ["440305"]);
        input.paper_setup.templates.data = Some(PaperTemplateCatalog {
            synced_at: 1,
            templates: vec![PaperTemplate {
                choice: choice("sz", "深圳专项"),
                category: PaperCategory::QuestionPractice,
                enabled: true,
                province: Some(choice("44", "广东省")),
                city: Some(choice("4403", "深圳市")),
                stage: None,
                grade: None,
                question_types: Vec::new(),
            }],
        });
        input.apply_paper_choice(SystemInputField::PaperTemplate, choice("sz", "深圳专项"));
        assert_eq!(input.paper.template_id, "sz");

        input.enter_region_picker(RegionStep::Province);
        input.apply_region_choice(choice("42", "湖北省"));
        assert_eq!(input.paper.city_id, "4403");
        assert_eq!(input.paper.district_ids, ["440305"]);
        assert_eq!(input.paper.template_id, "sz");

        input.apply_region_choice(choice("4201", "武汉市"));
        assert_eq!(input.paper.province_id, "42");
        assert_eq!(input.paper.city_id, "4201");
        assert!(input.paper.district_ids.is_empty());
        assert!(input.paper.template_id.is_empty());
    }
}
