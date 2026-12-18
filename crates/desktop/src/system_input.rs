use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, AppContext, Context, Entity, KeyDownEvent, ListAlignment, ListState, ScrollHandle,
    ScrollStrategy, Subscription, UniformListScrollHandle, Window, point, px,
};
use wordtts_protocol::{
    EntryKind, EntryLookup, EntryLookupRequest, Job, PaperCategory, PaperConfig, PaperEntryMode,
    ReconcileRequest, Stage, SystemInputConfig, SystemInputRequest, SystemInputState,
    TextbookCatalog, TextbookInputDraft,
};

use crate::{Desktop, Overlay};

mod catalog;
mod clipboard;
mod paper;
mod textbook;
mod title_suggestion;
use crate::components::text_editor::TextEditor;
pub(crate) use catalog::Catalog;
pub(crate) use clipboard::{EntryClipboardConfig, InputCopy};
use paper::{DEFAULT_ANSWER_TIME_MINUTES, current_paper_year};
pub(crate) use paper::{PaperPicker, PaperSetup, RegionStep};
pub(crate) use textbook::{BatchField, ClassificationField};
pub(crate) use title_suggestion::TitleLookupStatus;

#[derive(Clone)]
pub(crate) struct SetupIssue {
    pub(crate) message: String,
    pub(crate) field: Option<SystemInputField>,
}

pub(super) struct SystemInput {
    pub(super) state: Option<Arc<SystemInputState>>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) lookup: Option<EntryLookup>,
    observing: bool,
    previous_input: Option<u64>,
    revision: u64,
    pub(super) textbook: Option<TextbookInputDraft>,
    title_lookup: Option<title_suggestion::TitleLookup>,
    pub(super) source_lessons: Vec<String>,
    pub(super) batch: textbook::BatchEdit,
    pub(super) book_overrides: Vec<HashSet<ClassificationField>>,
    pub(super) selected_textbook_record: Option<usize>,
    pub(super) textbook_placement_open: bool,
    pub(super) expanded_catalog: Option<SystemInputField>,
    pub(super) inline_editor_field: Option<SystemInputField>,
    pub(super) paper_picker: Option<paper::PaperPicker>,
    pub(super) region_step: paper::RegionStep,
    pub(super) edited: HashSet<String>,
    pub(crate) catalog: Catalog<TextbookCatalog>,
    pub(crate) paper_setup: PaperSetup,
    pub(crate) setup_scroll: ScrollHandle,
    pub(crate) issue_anchor: Option<(SystemInputField, gpui::ScrollAnchor)>,
    pub(crate) progress_records: ListState,
    pub(crate) progress_config_scroll: ScrollHandle,
    pub(crate) batch_fields_scroll: ScrollHandle,
    pub(crate) batch_records: ListState,
    pub(crate) field_scroll: UniformListScrollHandle,
    pub(crate) copied: Option<InputCopy>,
    pub(crate) config_imported: bool,
    pub(crate) paper_edit_version: Option<u64>,
    pub(super) paper: PaperConfig,
    pub(super) kind: EntryKind,
    pub(super) editor: Option<Entity<TextEditor>>,
    editor_watch: Option<Subscription>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SystemInputField {
    TextbookBatch(BatchField),
    TextbookNameZh(usize),
    TextbookNameEn(usize),
    TextbookLesson(usize),
    TextbookClass(Option<usize>, ClassificationField),
    PaperName,
    PaperSectionName(usize),
    Province,
    City,
    Region,
    PaperTemplate,
    PaperSectionTemplate(usize),
    PaperStage,
    PaperGrade,
    PaperYear,
    PaperDuration,
    PaperType,
}

impl SystemInput {
    pub(super) fn choice_key(&self, field: SystemInputField) -> String {
        use SystemInputField::*;
        let unit_id = |index: usize| {
            self.textbook
                .as_ref()
                .and_then(|draft| draft.config.units.get(index))
                .map_or("", |record| record.unit_id.as_str())
        };
        match field {
            PaperName => "paper.name".into(),
            PaperSectionName(index) => self
                .paper_setup
                .practice_sections
                .get(index)
                .map(|section| format!("paper.section_name.{}", section.id))
                .unwrap_or_default(),
            Province => "paper.province".into(),
            City => "paper.city".into(),
            Region => "paper.districts".into(),
            PaperTemplate => "paper.template".into(),
            PaperSectionTemplate(index) => self
                .paper_setup
                .practice_sections
                .get(index)
                .map(|section| format!("paper.section_template.{}", section.id))
                .unwrap_or_default(),
            PaperStage => "paper.stage".into(),
            PaperGrade => "paper.grade".into(),
            PaperYear => "paper.year".into(),
            PaperDuration => "paper.duration".into(),
            PaperType => "paper.type".into(),
            TextbookNameZh(index) => format!("textbook.{}.name_zh", unit_id(index)),
            TextbookNameEn(index) => format!("textbook.{}.name_en", unit_id(index)),
            TextbookLesson(index) => format!("textbook.{}.lesson", unit_id(index)),
            TextbookClass(index, level) => {
                let level = format!("{level:?}").to_ascii_lowercase();
                format!("textbook.{}.{level}", index.map_or("shared", unit_id))
            }
            TextbookBatch(_) => "textbook:batch".into(),
        }
    }

    pub(crate) fn paper_anchor(&self, field: SystemInputField) -> Option<gpui::ScrollAnchor> {
        self.issue_anchor
            .as_ref()
            .filter(|(target, _)| *target == field)
            .map(|(_, anchor)| anchor.clone())
    }

    pub(crate) fn setup_issue(&self) -> Option<SetupIssue> {
        self.setup_issues().into_iter().next()
    }

    pub(crate) fn setup_issues(&self) -> Vec<SetupIssue> {
        if self.kind == EntryKind::Paper {
            if let Some(message) = &self.paper_setup.input_issue {
                return vec![SetupIssue {
                    message: message.clone(),
                    field: None,
                }];
            }
            let paper = &self.paper;
            let mut issues = Vec::new();
            if paper.entry_mode.is_whole()
                && let Err(message) = paper.validate_name()
            {
                issues.push(SetupIssue {
                    message: message.into(),
                    field: Some(SystemInputField::PaperName),
                });
            }
            if paper.province_id.is_empty() {
                issues.push(SetupIssue {
                    message: "请选择省份".into(),
                    field: Some(SystemInputField::Province),
                });
            }
            if paper.city_id.is_empty() {
                issues.push(SetupIssue {
                    message: "请选择城市".into(),
                    field: Some(SystemInputField::City),
                });
            }
            if paper.stage_id.is_empty() {
                issues.push(SetupIssue {
                    message: "请选择学段".into(),
                    field: Some(SystemInputField::PaperStage),
                });
            }
            if paper.grade_id.is_empty() {
                issues.push(SetupIssue {
                    message: "请选择年级".into(),
                    field: Some(SystemInputField::PaperGrade),
                });
            }
            if paper.category == PaperCategory::ListeningExam
                && (paper.paper_type_id.is_none() || paper.paper_type_label.is_none())
            {
                issues.push(SetupIssue {
                    message: "请选择试卷类型".into(),
                    field: Some(SystemInputField::PaperType),
                });
            }
            if let Err(message) = paper.validate_year() {
                issues.push(SetupIssue {
                    message: message.into(),
                    field: Some(SystemInputField::PaperYear),
                });
            }
            if let Err(message) = paper.validate_duration() {
                issues.push(SetupIssue {
                    message: message.into(),
                    field: Some(SystemInputField::PaperDuration),
                });
            }
            if let Err((index, message)) =
                paper.validate_practice_names(&self.paper_setup.practice_sections)
            {
                issues.push(SetupIssue {
                    message,
                    field: Some(SystemInputField::PaperSectionName(index)),
                });
            }
            issues.extend(self.paper_template_issues());
            return issues;
        }
        let Some(draft) = &self.textbook else {
            return Vec::new();
        };
        if draft.units.is_empty() {
            return vec![SetupIssue {
                message: "没有识别到可录入的记录，请在 Word 中检查章节后重新导入".into(),
                field: None,
            }];
        }
        let mut issues: Vec<_> = self
            .common_book_missing()
            .into_iter()
            .map(|field| SetupIssue {
                message: format!("请选择共同教材的{}", field.label()),
                field: Some(SystemInputField::TextbookClass(None, field)),
            })
            .collect();
        for (index, unit) in draft.units.iter().enumerate() {
            let mut missing = self.unit_missing(index);
            if missing.is_empty() {
                continue;
            }
            missing
                .sort_by_key(|(_, field)| !matches!(field, SystemInputField::TextbookClass(_, _)));
            let label = unit.title.replace(" / ", " › ");
            for (name, field) in missing {
                let message = match field {
                    SystemInputField::TextbookClass(_, _) => format!("请为「{label}」选择{name}"),
                    SystemInputField::TextbookNameZh(_) => {
                        format!("请核对「{label}」的{name}（原文没有对应中文标题）")
                    }
                    _ => format!("请核对「{label}」的{name}"),
                };
                issues.push(SetupIssue {
                    message,
                    field: Some(field),
                });
            }
        }
        issues
    }

    pub(super) fn paper_field_value(&self, field: SystemInputField) -> String {
        use SystemInputField::*;

        let paper = &self.paper;
        match field {
            PaperName => paper.name.clone(),
            PaperSectionName(index) => self
                .paper_setup
                .practice_sections
                .get(index)
                .map(|section| {
                    paper
                        .unit_name(&section.id, &section.title, true)
                        .into_owned()
                })
                .unwrap_or_default(),
            Province => paper.province_label.clone(),
            City => paper.city_label.clone(),
            Region => self.region_summary(),
            PaperTemplate => paper.template_name.clone(),
            PaperSectionTemplate(index) => self
                .practice_template(index)
                .map_or_else(String::new, |choice| choice.label.clone()),
            PaperStage => paper.stage_label.clone(),
            PaperGrade => paper.grade_label.clone(),
            PaperYear => paper.year.to_string(),
            PaperDuration => paper.answer_time_minutes.to_string(),
            PaperType => paper.paper_type_label.clone().unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn mark_field_edited(&mut self, field: SystemInputField) {
        let key = match field {
            SystemInputField::PaperName => "paper:name",
            SystemInputField::PaperYear => "paper:year",
            SystemInputField::PaperDuration => "paper:duration",
            _ => return,
        };
        self.mark_key_edited(key);
    }

    pub(crate) fn mark_key_edited(&mut self, key: &str) {
        self.edited.insert(key.to_owned());
    }

    pub(crate) fn is_edited_key(&self, key: &str) -> bool {
        self.edited.contains(key)
    }

    fn save_field(&mut self, field: SystemInputField, value: String) -> Result<()> {
        use SystemInputField::*;

        let value = value.trim().to_owned();
        anyhow::ensure!(
            !value.chars().any(char::is_control) && value.chars().count() <= 256,
            "请填写不超过 256 字的单行文字"
        );
        self.mark_field_edited(field);
        let paper = &mut self.paper;
        match field {
            TextbookNameZh(_)
            | TextbookNameEn(_)
            | TextbookLesson(_)
            | TextbookClass(_, _)
            | TextbookBatch(_) => {
                self.save_textbook_field(field, value)?;
                if let SystemInputField::TextbookClass(Some(index), field) = field
                    && let Some(overrides) = self.book_overrides.get_mut(index)
                {
                    overrides.insert(field);
                }
                return Ok(());
            }
            PaperName => {
                let candidate = PaperConfig {
                    name: value,
                    ..paper.clone()
                };
                candidate.validate_name().map_err(anyhow::Error::msg)?;
                paper.name = candidate.name;
            }
            PaperSectionName(index) => self.save_practice_name(index, value)?,
            PaperYear => {
                let candidate = PaperConfig {
                    year: value.parse().unwrap_or_default(),
                    ..paper.clone()
                };
                candidate.validate_year().map_err(anyhow::Error::msg)?;
                paper.year = candidate.year;
            }
            PaperDuration => {
                let candidate = PaperConfig {
                    answer_time_minutes: value.parse().unwrap_or_default(),
                    ..paper.clone()
                };
                candidate.validate_duration().map_err(anyhow::Error::msg)?;
                paper.answer_time_minutes = candidate.answer_time_minutes;
            }
            _ => anyhow::bail!("请从录入选项中选择"),
        }
        Ok(())
    }

    pub(super) fn field_text<'a>(&'a self, cx: &'a App) -> &'a str {
        self.editor
            .as_ref()
            .map_or("", |editor| editor.read(cx).text())
    }

    pub(super) fn close_editor(&mut self) {
        self.editor_watch = None;
        self.editor = None;
        self.inline_editor_field = None;
    }
}

impl Default for SystemInput {
    fn default() -> Self {
        Self {
            state: None,
            loading: false,
            error: None,
            lookup: None,
            observing: false,
            previous_input: None,
            revision: 0,
            textbook: None,
            title_lookup: None,
            source_lessons: Vec::new(),
            batch: textbook::BatchEdit::default(),
            book_overrides: Vec::new(),
            selected_textbook_record: None,
            textbook_placement_open: false,
            expanded_catalog: None,
            inline_editor_field: None,
            paper_picker: None,
            region_step: paper::RegionStep::Province,
            edited: HashSet::new(),
            catalog: Catalog::default(),
            paper_setup: PaperSetup::default(),
            setup_scroll: ScrollHandle::new(),
            issue_anchor: None,
            progress_records: ListState::new(0, ListAlignment::Top, px(160.)),
            progress_config_scroll: ScrollHandle::new(),
            batch_fields_scroll: ScrollHandle::new(),
            batch_records: ListState::new(0, ListAlignment::Top, px(120.)),
            field_scroll: UniformListScrollHandle::new(),
            copied: None,
            config_imported: false,
            paper_edit_version: None,
            paper: PaperConfig {
                name: String::new(),
                category: PaperCategory::ListeningExam,
                entry_mode: Default::default(),
                province_id: String::new(),
                province_label: String::new(),
                city_id: String::new(),
                city_label: String::new(),
                district_ids: Vec::new(),
                district_labels: Vec::new(),
                stage_id: String::new(),
                stage_label: String::new(),
                grade_id: String::new(),
                grade_label: String::new(),
                year: current_paper_year(),
                answer_time_minutes: DEFAULT_ANSWER_TIME_MINUTES,
                template_id: String::new(),
                template_name: String::new(),
                paper_type_id: None,
                paper_type_label: None,
            },
            kind: EntryKind::Textbook,
            editor: None,
            editor_watch: None,
        }
    }
}

impl Desktop {
    pub(super) fn reset_system_input(&mut self, job: &Job) {
        let revision = self.system_input.revision.wrapping_add(1);
        self.system_input = SystemInput {
            revision,
            catalog: std::mem::take(&mut self.system_input.catalog),
            paper_setup: std::mem::take(&mut self.system_input.paper_setup),
            ..SystemInput::default()
        };
        self.system_input.paper_setup.reset_suggestions();
        let Some(review) = &job.manuscript.review else {
            return;
        };
        let Some(kind) = review.kind.entry_kind() else {
            return;
        };
        self.system_input.kind = kind;
        self.system_input.paper.name = job.manuscript.title.clone();
        self.system_input.paper_setup.input_issue = review
            .paper_input_issue()
            .map(|issue| issue.message.clone());
        self.system_input.paper_setup.practice_sections = job.manuscript.paper_practice_sections();
        if let Some(category) = job.manuscript.default_paper_category() {
            self.system_input.paper.category = category;
        }
    }

    pub(crate) fn open_input_configuration(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        if (job.stage != Stage::Accepted && !self.workflow.show_input_draft)
            || self.workflow.active()
        {
            return;
        }
        self.review.entry_open = false;
        self.overlay = Some(Overlay::SystemInput);
        self.system_input.error = None;
        self.workflow.clear_error();
        self.apply_workflow_draft();
        self.refresh_system_input(cx);
        if self.system_input.kind == EntryKind::Paper {
            self.load_paper_setup(cx);
        } else {
            self.load_textbook_catalog(cx);
        }
        cx.notify();
    }

    pub(crate) fn apply_workflow_draft(&mut self) {
        let config = self.workflow.input_draft_for_editor().or_else(|| {
            self.system_input
                .state
                .as_ref()
                .map(|state| &state.plan.config)
        });
        match config {
            Some(SystemInputConfig::Paper(config)) => {
                let has_year = config.year != 0;
                let has_reviewed_duration =
                    self.workflow.state.input_reviewed && config.answer_time_minutes != 0;
                let has_reviewed_year = self.workflow.state.input_reviewed && has_year;
                self.system_input.paper.clone_from(config);
                if self.system_input.paper_setup.practice_sections.is_empty()
                    && !self.system_input.paper.entry_mode.is_whole()
                {
                    self.system_input.paper.entry_mode = PaperEntryMode::Whole;
                    self.system_input.paper.clear_template();
                    self.system_input.paper.paper_type_id = None;
                    self.system_input.paper.paper_type_label = None;
                    self.system_input.paper.category = PaperCategory::QuestionPractice;
                } else if !self.system_input.paper_setup.practice_sections.is_empty()
                    && config.entry_mode.is_whole()
                {
                    self.system_input
                        .apply_paper_category(PaperCategory::ListeningExam);
                }
                if self.system_input.paper.year == 0 {
                    self.system_input.paper.year = current_paper_year();
                }
                if self.system_input.paper.answer_time_minutes == 0 {
                    self.system_input.paper.answer_time_minutes = DEFAULT_ANSWER_TIME_MINUTES;
                }
                self.system_input.mark_key_edited("paper:name");
                if self.workflow.state.paper_category_confirmed {
                    self.system_input.mark_key_edited("paper:category");
                }
                if has_reviewed_year {
                    self.system_input.mark_key_edited("paper:year");
                }
                if has_reviewed_duration {
                    self.system_input.mark_key_edited("paper:duration");
                }
            }
            Some(SystemInputConfig::Textbook(config)) => {
                if let Some(draft) = &mut self.system_input.textbook
                    && draft
                        .config
                        .units
                        .iter()
                        .map(|unit| &unit.unit_id)
                        .eq(config.units.iter().map(|unit| &unit.unit_id))
                {
                    draft.config.clone_from(config);
                    self.system_input.sync_book_overrides();
                }
            }
            None => {}
        }
    }

    pub(super) fn show_system_input(&mut self, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        if self.document_entry_kind().is_none()
            || !matches!(job.stage, Stage::Ready | Stage::Accepted)
        {
            return;
        }
        let accepted = job.stage == Stage::Accepted;
        let current = self
            .system_input
            .state
            .as_ref()
            .is_some_and(|s| s.current_for(job));
        if self.plan_docked() && !current {
            self.edit_docked_input(cx);
            return;
        }
        self.workflow.show_input_draft = false;
        self.stop_audio();
        self.system_input.copied = None;
        self.system_input
            .setup_scroll
            .set_offset(point(px(0.), px(0.)));
        self.system_input.error = None;
        if accepted && current {
            self.review.entry_open = true;
            self.overlay = None;
            self.focus_after_render = Some("review-mode-entry");
            self.refresh_system_input(cx);
        } else {
            self.review.entry_open = false;
            self.apply_workflow_draft();
            self.overlay = Some(Overlay::SystemInput);
            if !accepted {
                self.focus_after_render = Some("system-input-confirm-audio");
            } else {
                self.refresh_system_input(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn leave_input_view(&mut self, cx: &mut Context<Self>) {
        self.review.entry_open = false;
        self.review.audio_open = false;
        self.review.reset_detail();
        self.focus_after_render = Some("review-mode-result");
        cx.notify();
    }

    pub(super) fn confirm_system_input_audio(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if job.stage != Stage::Ready || self.document_entry_kind().is_none() || self.busy.is_some()
        {
            return;
        }
        let (id, version) = (job.id, job.version);
        let revision = self.system_input.revision;
        self.busy = Some("正在确认音频");
        self.system_input.error = None;
        Self::request(
            cx,
            move || client.accept(id, version),
            move |this, result, cx| {
                // 切换任务会重置录入状态，这次确认不再写回，但必须释放自己占用的忙碌位。
                if this.busy == Some("正在确认音频") {
                    this.busy = None;
                }
                if this.system_input.revision != revision {
                    return;
                }
                match result {
                    Ok(job) => this.adopt(job, cx),
                    Err(error) => this.system_input.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    pub(super) fn refresh_system_input(&mut self, cx: &mut Context<Self>) {
        self.observe_system_input(Duration::ZERO, cx);
    }

    fn observe_system_input(&mut self, wait: Duration, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if self.system_input.observing
            || (job.stage != Stage::Accepted && !self.workflow.show_input_draft)
            || self.document_entry_kind().is_none()
        {
            return;
        }
        let id = job.id;
        let revision = self.system_input.revision;
        let editing_workflow = self.workflow.show_input_draft;
        let fetch_draft =
            self.system_input.kind == EntryKind::Textbook && self.system_input.textbook.is_none();
        let fetch_paper = self.system_input.kind == EntryKind::Paper
            && !self.system_input.paper_setup.fetched_facts;
        let current_job = job.clone();
        self.system_input.observing = true;
        self.system_input.loading = self.system_input.state.is_none();
        let delay = cx.background_executor().timer(wait);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            delay.await;
            let result = bg
                .spawn(async move {
                    let state = client.system_input(id)?;
                    let setup = editing_workflow
                        || state.as_ref().is_none_or(|s| !s.current_for(&current_job));
                    let draft = if fetch_draft && setup {
                        Some(client.textbook_input_draft(id)?)
                    } else {
                        None
                    };
                    let facts = if fetch_paper && setup {
                        client
                            .automation(id)
                            .ok()
                            .map(|assessment| assessment.facts)
                    } else {
                        None
                    };
                    Ok::<_, anyhow::Error>((state, draft, facts))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.system_input.revision != revision {
                    return;
                }
                this.system_input.observing = false;
                if editing_workflow != this.workflow.show_input_draft {
                    this.refresh_system_input(cx);
                    return;
                }
                let mut result = result;
                if let Ok((state, _, _)) = &mut result
                    && let Some(previous) = state
                        .as_ref()
                        .filter(|s| this.job.as_ref().is_none_or(|j| !s.current_for(j)))
                {
                    this.system_input.previous_input = Some(previous.version);
                    this.system_input.state = None;
                    this.review.entry_open = false;
                    *state = None;
                }
                if !editing_workflow
                    && let Ok((Some(state), _, _)) = &result
                    && this.system_input.error.is_none()
                    && this.system_input.state.as_ref().is_some_and(|current| {
                        current.run_id == state.run_id && current.version == state.version
                    })
                {
                    if state.status.is_active() {
                        this.observe_system_input(Duration::from_millis(600), cx);
                    }
                    return;
                }
                this.system_input.loading = false;
                let failed = result.is_err();
                let interval = match result {
                    Ok((Some(state), _, _)) if !editing_workflow => {
                        this.system_input.error = None;
                        this.receive_system_input(state, cx);
                        Duration::from_millis(600)
                    }
                    Ok((_, draft, facts)) => {
                        if this.overlay == Some(Overlay::SystemInput) {
                            this.system_input.error = None;
                        }
                        if this.system_input.textbook.is_none() {
                            this.system_input.source_lessons = draft
                                .as_ref()
                                .map(|draft| {
                                    draft
                                        .config
                                        .units
                                        .iter()
                                        .map(|unit| unit.lesson.clone())
                                        .collect()
                                })
                                .unwrap_or_default();
                            this.system_input.textbook = draft;
                            this.apply_workflow_draft();
                            this.system_input.sync_book_overrides();
                            this.system_input
                                .setup_scroll
                                .set_offset(point(px(0.), px(0.)));
                            if let Some(draft) = &this.system_input.textbook {
                                let count = draft.config.units.len();
                                this.system_input.selected_textbook_record = (0..count)
                                    .find(|&index| {
                                        !this.system_input.unit_missing(index).is_empty()
                                    })
                                    .or_else(|| (count > 0).then_some(0));
                                this.load_textbook_catalog(cx);
                            }
                        }
                        if this.system_input.kind == EntryKind::Paper {
                            this.system_input.paper_setup.fetched_facts |= facts.is_some();
                            if let Some(facts) =
                                facts.filter(|_| !this.workflow.state.input_reviewed)
                            {
                                for fact in facts {
                                    match fact.key.as_str() {
                                        "entry.grade" => {
                                            this.system_input.paper_setup.grade_hint =
                                                Some(fact.value);
                                        }
                                        "entry.year"
                                            if !this.system_input.is_edited_key("paper:year") =>
                                        {
                                            if let Ok(year @ 2000..=2100) = fact.value.parse() {
                                                this.system_input.paper.year = year;
                                                this.system_input.paper_setup.year_from_document =
                                                    fact.confidence >= 95;
                                            }
                                        }
                                        "entry.paper_category"
                                            if !this
                                                .system_input
                                                .is_edited_key("paper:category")
                                                && this
                                                    .system_input
                                                    .paper_setup
                                                    .practice_sections
                                                    .is_empty() =>
                                        {
                                            let category = match fact.value.as_str() {
                                                "listening_exam" => PaperCategory::ListeningExam,
                                                "question_practice" => {
                                                    PaperCategory::QuestionPractice
                                                }
                                                _ => continue,
                                            };
                                            this.system_input.paper_setup.category_from_document =
                                                fact.confidence >= 95;
                                            this.system_input.apply_paper_category(category);
                                        }
                                        "entry.paper_type"
                                            if !this.system_input.is_edited_key("paper:type") =>
                                        {
                                            this.system_input.paper_setup.paper_type_hint =
                                                Some(fact.value);
                                            this.system_input.apply_paper_type_hint();
                                        }
                                        "document.title"
                                            if !this.system_input.is_edited_key("paper:name")
                                                && this.system_input.paper.name.is_empty() =>
                                        {
                                            this.system_input.paper.name = fact.value;
                                        }
                                        _ => {}
                                    }
                                }
                                this.system_input.apply_grade_hint();
                            }
                            this.load_paper_setup(cx);
                            this.review_open_paper_templates(cx);
                        }
                        if this.overlay == Some(Overlay::SystemInput)
                            && this.system_input.state.is_none()
                        {
                            this.focus_after_render = Some("overlay-close");
                        }
                        Duration::from_millis(600)
                    }
                    Err(error) => {
                        this.system_input.error = Some(error.to_string());
                        Duration::from_millis(1400)
                    }
                };
                let keep_observing = this
                    .system_input
                    .state
                    .as_ref()
                    .is_some_and(|state| state.status.is_active());
                // 首拉失败（state 还是 None）也要在配置弹层里继续重试，
                // 否则一次抖动就停在错误上。
                let retry_after_error = failed && this.overlay == Some(Overlay::SystemInput);
                if keep_observing || retry_after_error {
                    this.observe_system_input(interval, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn receive_system_input(&mut self, state: SystemInputState, cx: &mut Context<Self>) {
        if self
            .system_input
            .state
            .as_ref()
            .is_some_and(|current| current.version > state.version)
        {
            return;
        }
        let outcome_changed = self
            .system_input
            .state
            .as_ref()
            .is_none_or(|current| current.status != state.status);
        self.system_input.previous_input = None;
        self.system_input.state = Some(Arc::new(state));
        if outcome_changed
            && self.overlay == Some(Overlay::SystemInput)
            && self.system_input.paper_edit_version.is_none()
        {
            self.overlay = None;
            self.review.entry_open = true;
            self.focus_after_render = Some("review-mode-entry");
            cx.notify();
        }
    }

    pub(super) fn start_inline_field_edit(
        &mut self,
        field: SystemInputField,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_active_field(cx) {
            return;
        }
        self.system_input.close_editor();
        self.system_input.expanded_catalog = None;
        self.system_input.inline_editor_field = Some(field);
        let focus = self.focus_item("system-input-editor", cx);
        let editor = cx.new(|_| TextEditor::new(value, focus.clone()));
        self.system_input.editor_watch = Some(cx.on_blur(&focus, window, move |this, _, cx| {
            if this.system_input.inline_editor_field == Some(field) {
                this.save_inline_field(cx);
            }
        }));
        self.system_input.editor = Some(editor);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn save_inline_field(&mut self, cx: &mut Context<Self>) {
        let Some(field) = self.system_input.inline_editor_field else {
            return;
        };
        let value = self.system_input.field_text(cx).to_owned();
        if let Err(error) = self.system_input.save_field(field, value) {
            self.system_input.error = Some(error.to_string());
            self.focus_after_render = Some("system-input-editor");
            cx.notify();
            return;
        }
        if let SystemInputField::TextbookClass(unit, changed) = field {
            self.system_input.reconcile_classification(unit, changed);
        }
        self.system_input.close_editor();
        self.system_input.error = None;
        self.persist_input_choice(self.system_input.choice_key(field), cx);
        cx.notify();
    }

    pub(super) fn cancel_inline_field(&mut self, cx: &mut Context<Self>) {
        self.system_input.close_editor();
        self.system_input.error = None;
        cx.notify();
    }

    pub(super) fn finish_active_field(&mut self, cx: &mut Context<Self>) -> bool {
        if self.system_input.inline_editor_field.is_some() {
            self.save_inline_field(cx);
        }
        self.system_input.inline_editor_field.is_none()
    }

    pub(super) fn toggle_inline_catalog(
        &mut self,
        field: SystemInputField,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_active_field(cx) {
            return;
        }
        self.system_input.close_editor();
        self.system_input.expanded_catalog = if self.system_input.expanded_catalog == Some(field) {
            None
        } else {
            Some(field)
        };
        cx.notify();
    }

    pub(super) fn apply_inline_catalog_value(
        &mut self,
        field: SystemInputField,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.system_input.save_field(field, value) {
            self.system_input.error = Some(error.to_string());
            cx.notify();
            return;
        }
        if let SystemInputField::TextbookClass(unit, changed) = field {
            self.system_input.reconcile_classification(unit, changed);
        }
        if let SystemInputField::TextbookBatch(changed) = field {
            self.system_input.reconcile_batch_classification(changed);
        }
        self.system_input.expanded_catalog = None;
        self.system_input.error = None;
        if !matches!(field, SystemInputField::TextbookBatch(_)) {
            self.persist_input_choice(self.system_input.choice_key(field), cx);
        }
        cx.notify();
    }

    fn open_system_input_editor(
        &mut self,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.focus_item("system-input-editor", cx);
        let editor = cx.new(|_| TextEditor::new(value, focus.clone()));
        self.system_input.editor_watch = Some(cx.observe(&editor, |this, _, cx| {
            if this.system_input.paper_picker.is_some()
                || this
                    .system_input
                    .expanded_catalog
                    .is_some_and(SystemInputField::is_paper_search)
            {
                this.system_input
                    .field_scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
            }
            cx.notify();
        }));
        self.system_input.editor = Some(editor);
        window.focus(&focus, cx);
        self.focus_after_render = Some("system-input-editor");
    }

    pub(super) fn start_system_input(&mut self, cx: &mut Context<Self>) {
        if self.workflow.show_input_draft
            || !self.workflow.allows_manual_changes()
            || self.busy.is_some()
            || self.system_input.inline_editor_field.is_some()
            || self.system_input.paper_picker.is_some()
        {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if let Some(issue) = self.system_input.setup_issue() {
            self.system_input.error = Some(issue.message);
            cx.notify();
            return;
        }
        let (kind, config) = match self.system_input.kind {
            EntryKind::Textbook => {
                let Some(draft) = &self.system_input.textbook else {
                    return;
                };
                (
                    EntryKind::Textbook,
                    SystemInputConfig::Textbook(draft.config.clone()),
                )
            }
            EntryKind::Paper => (
                EntryKind::Paper,
                SystemInputConfig::Paper(self.system_input.paper.clone()),
            ),
        };
        let request = SystemInputRequest {
            expected_version: job.version,
            kind,
            config,
        };
        let id = job.id;
        let revision = self.system_input.revision;
        let input_version = self
            .system_input
            .paper_edit_version
            .or(self.system_input.previous_input);
        self.busy = Some("正在准备录入");
        self.system_input.error = None;
        Self::request(
            cx,
            move || {
                let plan = match client.configure_system_input(id, &request, input_version) {
                    Ok(plan) => plan,
                    Err(error) if input_version.is_some() => return Err(error),
                    Err(error) => {
                        return match client.system_input(id) {
                            Ok(Some(state)) => Ok((state, Some(error.to_string()))),
                            _ => Err(error),
                        };
                    }
                };
                if !plan.can_run() {
                    return Ok((plan, None));
                }
                match client.run_system_input(id, plan.version) {
                    Ok(state) => Ok((state, None)),
                    Err(error) => {
                        let state = client.system_input(id).ok().flatten().unwrap_or(plan);
                        Ok((state, Some(error.to_string())))
                    }
                }
            },
            move |this, result, cx| {
                if this.system_input.revision != revision {
                    return;
                }
                this.busy = None;
                match result {
                    Ok((state, error)) => {
                        let running = state.status.is_active();
                        this.review.entry_open = true;
                        this.overlay = None;
                        this.workflow.show_input_draft = false;
                        this.system_input.paper_edit_version = None;
                        this.focus_after_render = Some("review-mode-entry");
                        this.receive_system_input(state, cx);
                        this.system_input.error = error;
                        if running {
                            this.observe_system_input(Duration::from_millis(600), cx);
                        }
                    }
                    Err(error) => this.system_input.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    pub(super) fn run_system_input(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.workflow.allows_manual_changes() {
            return;
        }
        let (Some(client), Some(job), Some(state)) = (
            self.client.clone(),
            self.job.as_ref(),
            self.workflow_input().filter(|input| input.can_run()),
        ) else {
            return;
        };
        let version = state.version;
        let id = job.id;
        self.undock_plan();
        self.change_system_input("正在启动浏览器录入", cx, move || {
            client.run_system_input(id, version)
        });
    }

    pub(super) fn stop_system_input(&mut self, cx: &mut Context<Self>) {
        if self.workflow.active() {
            self.stop_workflow(cx);
            return;
        }
        let (Some(client), Some(job), Some(state)) = (
            self.client.clone(),
            self.job.as_ref(),
            self.system_input.state.as_ref(),
        ) else {
            return;
        };
        if state.status != wordtts_protocol::InputRunStatus::Running {
            return;
        }
        let version = state.version;
        let id = job.id;
        self.change_system_input("正在停止录入", cx, move || {
            client.cancel_system_input(id, version)
        });
    }

    fn reconcile_system_input(
        &mut self,
        unit_index: usize,
        external_record_id: Option<String>,
        resume_existing: bool,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), Some(job), Some(state)) = (
            self.client.clone(),
            self.job.as_ref(),
            self.system_input.state.as_ref(),
        ) else {
            return;
        };
        let Some(unit) = state.units.get(unit_index) else {
            return;
        };
        if self.busy.is_some() || unit.status != wordtts_protocol::InputUnitStatus::NeedsReconcile {
            return;
        }
        let request = ReconcileRequest {
            expected_version: state.version,
            unit_id: unit.unit.id.clone(),
            not_submitted: external_record_id.is_none(),
            external_record_id,
            resume_existing,
        };
        let id = job.id;
        self.change_system_input("正在保存核对结果", cx, move || {
            client.reconcile_system_input(id, &request)
        });
    }

    pub(super) fn show_input_reconciliation(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = self
            .system_input
            .state
            .as_ref()
            .and_then(|state| state.units.get(unit_index))
            .and_then(|unit| unit.observed_record_id.clone())
            .unwrap_or_default();
        self.system_input.error = None;
        self.system_input.lookup = None;
        self.overlay = Some(Overlay::SystemInputReconcile(unit_index));
        self.open_system_input_editor(value, window, cx);
        cx.notify();
    }

    pub(super) fn confirm_reconciliation(&mut self, recorded: bool, cx: &mut Context<Self>) {
        let Some(Overlay::SystemInputReconcile(unit_index)) = self.overlay else {
            return;
        };
        let id = self.system_input.field_text(cx).trim().to_owned();
        if recorded && id.is_empty() {
            self.system_input.error = Some("请输入平台编号".into());
            cx.notify();
            return;
        }
        self.reconcile_system_input(unit_index, recorded.then_some(id), false, cx);
    }

    pub(super) fn resume_input_draft(&mut self, index: usize, cx: &mut Context<Self>) {
        let value = self.system_input.field_text(cx).trim().to_owned();
        if !value.is_empty() {
            self.reconcile_system_input(index, Some(value), true, cx);
        }
    }

    pub(super) fn lookup_input_record(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(client), Some(job), Some(state)) = (
            self.client.clone(),
            self.job.as_ref(),
            self.system_input.state.as_ref(),
        ) else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let Some(unit) = state.units.get(index) else {
            return;
        };
        let request = EntryLookupRequest {
            expected_version: state.version,
            unit_id: unit.unit.id.clone(),
        };
        let known = unit.observed_record_id.clone();
        let id = job.id;
        let revision = self.system_input.revision;
        self.busy = Some("正在查询平台");
        self.system_input.lookup = None;
        self.system_input.error = None;
        Self::request(
            cx,
            move || client.lookup_system_input(id, &request),
            move |this, result, cx| {
                if this.system_input.revision != revision {
                    return;
                }
                this.busy = None;
                if this.overlay != Some(Overlay::SystemInputReconcile(index)) {
                    return;
                }
                match result {
                    Ok(lookup) => {
                        if let EntryLookup::Found {
                            record_id: Some(id),
                        } = &lookup
                            && known.as_ref().is_none_or(|known| known == id)
                            && let Some(editor) = &this.system_input.editor
                        {
                            editor.update(cx, |editor, cx| editor.set_text(id, cx));
                        }
                        this.system_input.lookup = Some(lookup);
                    }
                    Err(error) => this.system_input.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn change_system_input(
        &mut self,
        action: &'static str,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<SystemInputState> + Send + 'static,
    ) {
        let revision = self.system_input.revision;
        self.busy = Some(action);
        self.system_input.error = None;
        Self::request(cx, work, move |this, result, cx| {
            if this.system_input.revision != revision {
                return;
            }
            this.busy = None;
            match result {
                Ok(state) => {
                    let running = state.status.is_active();
                    if matches!(this.overlay, Some(Overlay::SystemInputReconcile(_))) {
                        this.overlay = None;
                        this.system_input.close_editor();
                        this.focus_after_render = Some(if state.can_run() {
                            "system-input-run"
                        } else {
                            "review-mode-entry"
                        });
                    }
                    this.receive_system_input(state, cx);
                    if running {
                        this.observe_system_input(Duration::from_millis(600), cx);
                    }
                }
                Err(error) => this.system_input.error = Some(error.to_string()),
            }
        });
        cx.notify();
    }

    pub(super) fn system_input_editor_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && !event.is_held {
            if self.system_input.inline_editor_field.is_some() {
                self.cancel_inline_field(cx);
                cx.stop_propagation();
            } else if self
                .system_input
                .expanded_catalog
                .is_some_and(SystemInputField::is_paper_search)
            {
                self.close_paper_search(cx);
                cx.stop_propagation();
            } else if self.system_input.paper_picker.is_some() {
                self.close_paper_picker(cx);
                cx.stop_propagation();
            }
            return;
        }
        if event.keystroke.key != "enter" || event.is_held {
            return;
        }
        if self.system_input.inline_editor_field.is_some() {
            self.save_inline_field(cx);
            cx.stop_propagation();
            return;
        }
        if let Some(field) = self
            .system_input
            .expanded_catalog
            .filter(|field| field.is_paper_search())
        {
            let query = self.system_input.field_text(cx).to_owned();
            if field.is_paper_template() {
                let mut matches = self
                    .system_input
                    .filtered_paper_choices(field, &query)
                    .into_iter();
                if let Some(choice) = matches.next()
                    && matches.next().is_none()
                {
                    self.select_inline_paper_choice(field, &choice.id, cx);
                }
            } else {
                let mut matches = self
                    .system_input
                    .filtered_region_choices(&query)
                    .into_iter();
                if let Some(choice) = matches.next()
                    && matches.next().is_none()
                {
                    self.select_inline_region(field, &choice.id, cx);
                }
            }
            cx.stop_propagation();
            return;
        }
        if matches!(self.system_input.paper_picker, Some(PaperPicker::Region(_))) {
            let query = self.system_input.field_text(cx).to_owned();
            let mut matches = self
                .system_input
                .filtered_region_choices(&query)
                .into_iter();
            if let Some(choice) = matches.next()
                && matches.next().is_none()
            {
                self.select_region_choice(&choice.id, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.system_input.paper_picker == Some(paper::PaperPicker::Template) {
            let query = self.system_input.field_text(cx).to_owned();
            let mut matches = self
                .system_input
                .filtered_paper_choices(SystemInputField::PaperTemplate, &query)
                .into_iter();
            if let Some(choice) = matches.next()
                && matches.next().is_none()
            {
                self.select_inline_paper_choice(SystemInputField::PaperTemplate, &choice.id, cx);
            }
            cx.stop_propagation();
            return;
        }
    }

    pub(super) fn document_entry_kind(&self) -> Option<EntryKind> {
        self.job
            .as_ref()?
            .manuscript
            .review
            .as_ref()?
            .kind
            .entry_kind()
    }

    pub(super) fn entry_available(&self) -> bool {
        self.client.is_some() && self.document_entry_kind().is_some()
    }
}
