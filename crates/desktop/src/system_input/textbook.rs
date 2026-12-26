use std::collections::HashSet;

use anyhow::{Context as _, Result};
use gpui::{Context, Window, point, px};
use wordtts_protocol::{TextbookClassification, TextbookConfig, TextbookUnitScope};

use super::{SystemInput, SystemInputField};
use crate::Desktop;

pub(crate) fn textbook_summary_book(config: &TextbookConfig) -> &TextbookClassification {
    match config.units.as_slice() {
        [record] => record
            .classification
            .as_ref()
            .unwrap_or(&config.classification),
        _ => &config.classification,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatchField {
    Version,
    Stage,
    Grade,
    Volume,
    Unit,
    Lesson,
}

impl BatchField {
    pub(crate) const ALL: [Self; 6] = [
        Self::Version,
        Self::Stage,
        Self::Grade,
        Self::Volume,
        Self::Unit,
        Self::Lesson,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Version => "教材版本",
            Self::Stage => "学段",
            Self::Grade => "年级",
            Self::Volume => "册别",
            Self::Unit => "教材单元",
            Self::Lesson => "课时",
        }
    }

    fn position(self) -> usize {
        match self {
            Self::Version => 0,
            Self::Stage => 1,
            Self::Grade => 2,
            Self::Volume => 3,
            Self::Unit => 4,
            Self::Lesson => 5,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct BatchEdit {
    pub(crate) selected: Vec<bool>,
    pub(crate) lesson: String,
    pub(crate) version: String,
    pub(crate) stage: String,
    pub(crate) grade: String,
    pub(crate) volume: String,
    pub(crate) unit: String,
    pub(crate) fill_empty: bool,
}

impl BatchEdit {
    pub(crate) fn has_values(&self) -> bool {
        [
            &self.lesson,
            &self.version,
            &self.stage,
            &self.grade,
            &self.volume,
            &self.unit,
        ]
        .iter()
        .any(|value| !value.trim().is_empty())
    }

    fn apply_value(&self, value: &str, destination: &mut String) {
        let value = value.trim();
        if !value.is_empty() && (!self.fill_empty || destination.trim().is_empty()) {
            *destination = value.to_owned();
        }
    }

    fn apply_classification(&self, book: &mut TextbookClassification) {
        for (value, destination) in [
            (&self.version, &mut book.version),
            (&self.stage, &mut book.stage),
            (&self.grade, &mut book.grade),
            (&self.volume, &mut book.volume),
            (&self.unit, &mut book.unit),
        ] {
            self.apply_value(value, destination);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ClassificationField {
    Version,
    Stage,
    Grade,
    Volume,
    Unit,
}

impl ClassificationField {
    pub(crate) const ALL: [Self; 5] = [
        Self::Version,
        Self::Stage,
        Self::Grade,
        Self::Volume,
        Self::Unit,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Version => "教材版本",
            Self::Stage => "学段",
            Self::Grade => "年级",
            Self::Volume => "册别",
            Self::Unit => "教材单元",
        }
    }

    pub(super) fn value<'a>(self, book: &'a TextbookClassification) -> &'a str {
        match self {
            Self::Version => &book.version,
            Self::Stage => &book.stage,
            Self::Grade => &book.grade,
            Self::Volume => &book.volume,
            Self::Unit => &book.unit,
        }
    }

    fn slot(self, book: &mut TextbookClassification) -> &mut String {
        match self {
            Self::Version => &mut book.version,
            Self::Stage => &mut book.stage,
            Self::Grade => &mut book.grade,
            Self::Volume => &mut book.volume,
            Self::Unit => &mut book.unit,
        }
    }
}

impl SystemInputField {
    pub(crate) fn title(self) -> &'static str {
        use SystemInputField::*;
        match self {
            TextbookBatch(field) => match field {
                BatchField::Lesson => "批量课时",
                BatchField::Version => "批量教材版本",
                BatchField::Stage => "批量学段",
                BatchField::Grade => "批量年级",
                BatchField::Volume => "批量册别",
                BatchField::Unit => "批量教材单元",
            },
            TextbookNameZh(_) => "中文名称",
            TextbookNameEn(_) => "英文名称",
            TextbookLesson(_) => "课时",
            TextbookClass(_, field) => field.label(),
            PaperName => "试卷名称",
            PaperSectionName(_) => "专项名称",
            Province => "省份",
            City => "城市",
            Region => "录入地区",
            PaperTemplate => "试卷模板",
            PaperSectionTemplate(_) => "专项模板",
            PaperStage => "学段",
            PaperGrade => "年级",
            PaperYear => "年份",
            PaperDuration => "答题时长（分钟）",
            PaperType => "试卷类型",
        }
    }
}

impl SystemInput {
    pub(crate) fn common_book(&self) -> Option<&TextbookClassification> {
        self.textbook
            .as_ref()
            .map(|draft| &draft.config.classification)
    }

    pub(crate) fn common_book_summary(&self) -> String {
        let Some(book) = self.common_book() else {
            return String::new();
        };
        [
            book.version.as_str(),
            book.grade.as_str(),
            book.volume.as_str(),
            book.unit.as_str(),
        ]
        .into_iter()
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }

    pub(super) fn sync_book_overrides(&mut self) {
        let Some(draft) = &self.textbook else {
            self.book_overrides.clear();
            return;
        };
        // 目录自动补全不能覆盖草稿、导入配置或批量修改中已选的独立位置。
        let shared = &draft.config.classification;
        self.book_overrides = draft
            .config
            .units
            .iter()
            .map(|record| {
                let Some(book) = &record.classification else {
                    return HashSet::new();
                };
                ClassificationField::ALL
                    .into_iter()
                    .filter(|field| {
                        let value = field.value(book);
                        !value.trim().is_empty() && value != field.value(shared)
                    })
                    .collect()
            })
            .collect();
    }

    pub(crate) fn textbook_uses_record_units(&self) -> bool {
        self.textbook
            .as_ref()
            .is_some_and(|draft| matches!(draft.unit_scope, TextbookUnitScope::PerRecord { .. }))
    }

    pub(crate) fn textbook_unit_summary(&self) -> Option<(Vec<String>, usize)> {
        let draft = self.textbook.as_ref()?;
        if !self.textbook_uses_record_units() {
            return None;
        }
        let mut names = Vec::new();
        let mut missing = 0;
        for (index, record) in draft.config.units.iter().enumerate() {
            if self.textbook_catalog_needs_choice(SystemInputField::TextbookClass(
                Some(index),
                ClassificationField::Unit,
            )) {
                missing += 1;
            } else if let Some(book) = &record.classification
                && !names.contains(&book.unit)
            {
                names.push(book.unit.clone());
            }
        }
        Some((names, missing))
    }

    pub(crate) fn propagate_common_classification(&mut self) {
        let Some(draft) = &mut self.textbook else {
            return;
        };
        let common = draft.config.classification.clone();
        for (index, target) in draft.config.units.iter_mut().enumerate() {
            let Some(book) = target.classification.as_mut() else {
                continue;
            };
            for field in [
                ClassificationField::Version,
                ClassificationField::Stage,
                ClassificationField::Grade,
                ClassificationField::Volume,
            ] {
                if !self
                    .book_overrides
                    .get(index)
                    .is_some_and(|overrides| overrides.contains(&field))
                {
                    *field.slot(book) = field.value(&common).to_owned();
                }
            }
        }
    }

    pub(crate) fn common_book_missing(&self) -> Vec<ClassificationField> {
        // 与录入计划一致，只有未设置独立教材的记录才读取共同教材。
        if self.textbook.as_ref().is_none_or(|draft| {
            draft
                .config
                .units
                .iter()
                .all(|record| record.classification.is_some())
        }) {
            return Vec::new();
        }
        let per_record = self.textbook_uses_record_units();
        ClassificationField::ALL
            .into_iter()
            .filter(|field| {
                !(per_record && *field == ClassificationField::Unit)
                    && self.textbook_catalog_needs_choice(SystemInputField::TextbookClass(
                        None, *field,
                    ))
            })
            .collect()
    }

    /// 不同原文单元中的同名章节保留各自的记录。
    pub(crate) fn textbook_groups(&self) -> Vec<(String, Vec<usize>)> {
        let Some(draft) = &self.textbook else {
            return Vec::new();
        };
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (index, record) in draft.units.iter().enumerate() {
            let mut parts = record.title.split(" / ");
            let first = parts.next().unwrap_or(&record.title);
            let chapter = match &draft.unit_scope {
                TextbookUnitScope::Shared => first.to_owned(),
                TextbookUnitScope::PerRecord { source_units } => {
                    let source_unit = source_units.get(&record.id);
                    let chapter = if source_unit.is_some() {
                        parts.next().unwrap_or("课文")
                    } else {
                        first
                    };
                    let unit = self.textbook_field_value(SystemInputField::TextbookClass(
                        Some(index),
                        ClassificationField::Unit,
                    ));
                    let unit = if unit.trim().is_empty() {
                        source_unit.map_or("单元待确认", String::as_str)
                    } else {
                        &unit
                    };
                    if chapter == "课文" {
                        unit.to_owned()
                    } else {
                        format!("{unit} · {chapter}")
                    }
                }
            };
            match groups.iter_mut().find(|(name, _)| *name == chapter) {
                Some((_, indices)) => indices.push(index),
                None => groups.push((chapter, vec![index])),
            }
        }
        groups
    }

    pub(crate) fn unit_row_label(&self, index: usize) -> String {
        let Some(unit) = self
            .textbook
            .as_ref()
            .and_then(|draft| draft.units.get(index))
        else {
            return String::new();
        };
        let mut parts = unit.title.split(" / ");
        parts.next();
        let rest = parts.collect::<Vec<_>>().join(" › ");
        if rest.is_empty() {
            unit.title.clone()
        } else {
            rest
        }
    }

    /// 单条记录需要补齐的字段；教材归属只在设置了独立教材时参与。
    pub(crate) fn unit_missing(&self, index: usize) -> Vec<(&'static str, SystemInputField)> {
        use SystemInputField::*;
        let Some(draft) = &self.textbook else {
            return Vec::new();
        };
        let Some(target) = draft.config.units.get(index) else {
            return Vec::new();
        };
        let mut missing = Vec::new();
        if target.name_zh.trim().is_empty() {
            missing.push(("中文名称", TextbookNameZh(index)));
        }
        if target.name_en.trim().is_empty() {
            missing.push(("英文名称", TextbookNameEn(index)));
        }
        if self.textbook_catalog_needs_choice(TextbookLesson(index)) {
            missing.push(("课时", TextbookLesson(index)));
        }
        if target.classification.is_some() {
            for field in ClassificationField::ALL {
                let choice = TextbookClass(Some(index), field);
                if self.textbook_catalog_needs_choice(choice) {
                    missing.push((field.label(), choice));
                }
            }
        }
        missing
    }

    pub(crate) fn unit_clip_count(&self, index: usize) -> usize {
        self.textbook
            .as_ref()
            .and_then(|draft| draft.units.get(index))
            .map_or(0, |unit| unit.segment_ids.len())
    }

    pub(crate) fn unit_form(&self, index: usize) -> Option<wordtts_protocol::TextbookForm> {
        self.textbook
            .as_ref()
            .and_then(|draft| draft.config.units.get(index))
            .map(|target| target.form)
    }

    pub(crate) fn textbook_field_value(&self, field: SystemInputField) -> String {
        use SystemInputField::*;
        let Some(draft) = &self.textbook else {
            return String::new();
        };
        let record = |index: usize| draft.config.units.get(index);
        match field {
            TextbookNameZh(index) => record(index).map_or(String::new(), |t| t.name_zh.clone()),
            TextbookNameEn(index) => record(index).map_or(String::new(), |t| t.name_en.clone()),
            TextbookLesson(index) => record(index).map_or(String::new(), |t| t.lesson.clone()),
            TextbookClass(unit, field) => {
                let book = match unit {
                    Some(index) => draft
                        .config
                        .units
                        .get(index)
                        .and_then(|target| target.classification.as_ref())
                        .unwrap_or(&draft.config.classification),
                    None => &draft.config.classification,
                };
                field.value(book).to_owned()
            }
            _ => return String::new(),
        }
    }

    pub(crate) fn unit_classification_is_own(&self, index: usize) -> bool {
        self.textbook
            .as_ref()
            .and_then(|draft| draft.config.units.get(index))
            .is_some_and(|target| target.classification.is_some())
    }

    pub(crate) fn record_book_overrides_shared_fields(&self, index: usize) -> bool {
        self.book_overrides.get(index).is_some_and(|fields| {
            fields
                .iter()
                .any(|field| *field != ClassificationField::Unit)
        })
    }

    fn toggle_record_book(&mut self, index: usize) -> bool {
        let use_record_units = self.textbook_uses_record_units();
        let Some(draft) = &mut self.textbook else {
            return false;
        };
        self.book_overrides
            .resize_with(draft.config.units.len(), HashSet::new);
        let Some(target) = draft.config.units.get_mut(index) else {
            return false;
        };
        let shared = &draft.config.classification;
        target.classification = match target.classification.take() {
            Some(book) if use_record_units => Some(TextbookClassification {
                unit: book.unit,
                ..shared.clone()
            }),
            Some(_) => None,
            None => Some(shared.clone()),
        };
        self.book_overrides[index].clear();
        true
    }

    pub(super) fn save_textbook_field(
        &mut self,
        field: SystemInputField,
        value: String,
    ) -> Result<()> {
        use SystemInputField::*;
        let config = &mut self.textbook.as_mut().context("课文配置尚未加载")?.config;
        match field {
            TextbookNameZh(index) | TextbookNameEn(index) | TextbookLesson(index) => {
                let target = config.units.get_mut(index).context("找不到课文单元")?;
                match field {
                    TextbookNameZh(_) => target.name_zh = value,
                    TextbookNameEn(_) => target.name_en = value,
                    TextbookLesson(_) => target.lesson = value,
                    _ => unreachable!(),
                }
            }
            TextbookClass(unit, field) => {
                let classification = match unit {
                    Some(index) => config
                        .units
                        .get_mut(index)
                        .and_then(|target| target.classification.as_mut())
                        .context("这条课文使用共同教材信息")?,
                    None => &mut config.classification,
                };
                *field.slot(classification) = value;
            }
            TextbookBatch(field) => {
                let batch = &mut self.batch;
                let slot = match field {
                    BatchField::Lesson => &mut batch.lesson,
                    BatchField::Version => &mut batch.version,
                    BatchField::Stage => &mut batch.stage,
                    BatchField::Grade => &mut batch.grade,
                    BatchField::Volume => &mut batch.volume,
                    BatchField::Unit => &mut batch.unit,
                };
                *slot = value;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// 批量表单里的上级取值：先看本次要改的值，再回落到共同教材。
    /// 这样只改年级时不必把版本、学段重新选一遍。
    pub(crate) fn batch_context_book(&self) -> TextbookClassification {
        let mut book = self
            .textbook
            .as_ref()
            .map(|draft| draft.config.classification.clone())
            .unwrap_or_default();
        for (value, slot) in [
            (&self.batch.version, &mut book.version),
            (&self.batch.stage, &mut book.stage),
            (&self.batch.grade, &mut book.grade),
            (&self.batch.volume, &mut book.volume),
            (&self.batch.unit, &mut book.unit),
        ] {
            if !value.trim().is_empty() {
                *slot = value.clone();
            }
        }
        book
    }

    pub(crate) fn batch_unit_summary(&self, index: usize) -> String {
        let Some(draft) = &self.textbook else {
            return String::new();
        };
        let Some(target) = draft.config.units.get(index) else {
            return String::new();
        };
        let (ownership, book) = match &target.classification {
            Some(book) => ("单独教材", book),
            None => ("共同教材", &draft.config.classification),
        };
        let placement = [
            book.version.as_str(),
            book.unit.as_str(),
            target.lesson.as_str(),
        ]
        .into_iter()
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        if placement.is_empty() {
            ownership.to_owned()
        } else {
            format!("{ownership} · {placement}")
        }
    }

    pub(crate) fn batch_field_value(&self, field: BatchField) -> String {
        match field {
            BatchField::Version => self.batch.version.clone(),
            BatchField::Stage => self.batch.stage.clone(),
            BatchField::Grade => self.batch.grade.clone(),
            BatchField::Volume => self.batch.volume.clone(),
            BatchField::Unit => self.batch.unit.clone(),
            BatchField::Lesson => self.batch.lesson.clone(),
        }
    }

    pub(crate) fn batch_parent_hint(&self, field: BatchField) -> Option<&'static str> {
        let book = self.batch_context_book();
        let missing = match field {
            BatchField::Version => None,
            BatchField::Stage => book.version.trim().is_empty().then_some("教材版本"),
            BatchField::Grade => {
                if book.version.trim().is_empty() {
                    Some("教材版本")
                } else if book.stage.trim().is_empty() {
                    Some("学段")
                } else {
                    None
                }
            }
            BatchField::Volume => {
                if book.version.trim().is_empty() {
                    Some("教材版本")
                } else if book.stage.trim().is_empty() {
                    Some("学段")
                } else if book.grade.trim().is_empty() {
                    Some("年级")
                } else {
                    None
                }
            }
            BatchField::Unit => {
                if book.version.trim().is_empty() {
                    Some("教材版本")
                } else if book.stage.trim().is_empty() {
                    Some("学段")
                } else if book.grade.trim().is_empty() {
                    Some("年级")
                } else if book.volume.trim().is_empty() {
                    Some("册别")
                } else {
                    None
                }
            }
            BatchField::Lesson => {
                if book.version.trim().is_empty() {
                    Some("教材版本")
                } else if book.stage.trim().is_empty() {
                    Some("学段")
                } else if book.grade.trim().is_empty() {
                    Some("年级")
                } else if book.volume.trim().is_empty() {
                    Some("册别")
                } else if book.unit.trim().is_empty() {
                    Some("教材单元")
                } else {
                    None
                }
            }
        };
        missing.map(|label| match label {
            "教材版本" => "先选择教材版本",
            "学段" => "先选择学段",
            "年级" => "先选择年级",
            "册别" => "先选择册别",
            "教材单元" => "先选择教材单元",
            _ => "先选择上级选项",
        })
    }

    pub(crate) fn reconcile_batch_classification(&mut self, changed: BatchField) {
        if self.catalog.data.is_none() {
            return;
        }
        for field in BatchField::ALL.into_iter().skip(changed.position() + 1) {
            let choices = self.batch_choices(field);
            let current = self.batch_field_value(field);
            let valid = choices.iter().any(|choice| choice.trim() == current.trim());
            if current.trim().is_empty() || !valid {
                let replacement = if choices.len() == 1 {
                    Some(choices[0].clone())
                } else if current.trim().is_empty() {
                    None
                } else {
                    Some(String::new())
                };
                if let Some(value) = replacement {
                    let _ = self.save_textbook_field(SystemInputField::TextbookBatch(field), value);
                }
            }
        }
    }

    pub(crate) fn batch_fields(&self) -> Vec<(SystemInputField, &'static str, String)> {
        BatchField::ALL
            .into_iter()
            .map(|field| {
                (
                    SystemInputField::TextbookBatch(field),
                    field.label(),
                    self.batch_field_value(field),
                )
            })
            .collect()
    }
}

impl Desktop {
    pub(crate) fn select_textbook_record(
        &mut self,
        record: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.finish_active_field(cx) {
            return false;
        }
        self.system_input.expanded_catalog = None;
        if self.system_input.selected_textbook_record != record {
            self.system_input.selected_textbook_record = record;
            self.system_input.textbook_placement_open = false;
            self.system_input
                .setup_scroll
                .set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
        true
    }

    pub(crate) fn open_textbook_prerequisite(
        &mut self,
        field: SystemInputField,
        cx: &mut Context<Self>,
    ) {
        let SystemInputField::TextbookClass(record, level) = field else {
            return;
        };
        if !self.select_textbook_record(record, cx) {
            return;
        }
        if let Some(index) = record
            && level == ClassificationField::Unit
            && !self.system_input.unit_classification_is_own(index)
        {
            self.toggle_textbook_unit_classification(index, cx);
        }
        self.system_input.expanded_catalog = Some(field);
        self.system_input.textbook_placement_open = true;
    }

    pub(crate) fn toggle_textbook_unit_classification(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_active_field(cx) || !self.system_input.toggle_record_book(index) {
            return;
        }
        self.system_input.expanded_catalog = None;
        self.system_input.textbook_placement_open = true;
        self.system_input.reconcile_lessons(Some(index));
        cx.notify();
    }

    pub(crate) fn locate_system_input_issue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(issue) = self.system_input.setup_issue() else {
            return;
        };
        let Some(field) = issue.field else {
            return;
        };
        let record = match field {
            SystemInputField::TextbookNameZh(index)
            | SystemInputField::TextbookNameEn(index)
            | SystemInputField::TextbookLesson(index) => Some(index),
            SystemInputField::TextbookClass(record, _) => record,
            _ => return,
        };
        if !self.select_textbook_record(record, cx) {
            return;
        }
        self.system_input
            .setup_scroll
            .set_offset(point(px(0.), px(0.)));
        match field {
            SystemInputField::TextbookNameZh(_) | SystemInputField::TextbookNameEn(_) => {
                let value = self.system_input.textbook_field_value(field);
                self.start_inline_field_edit(field, value, window, cx);
            }
            _ => {
                self.system_input.textbook_placement_open = true;
                self.system_input.expanded_catalog = Some(field);
            }
        }
    }
}

impl SystemInput {
    pub(crate) fn open_batch_edit(&mut self) {
        let count = self.textbook.as_ref().map_or(0, |draft| draft.units.len());
        self.batch = BatchEdit {
            selected: vec![true; count],
            fill_empty: true,
            ..Default::default()
        };
        self.batch_fields_scroll.set_offset(point(px(0.), px(0.)));
        self.batch_records.reset(0);
    }

    pub(crate) fn toggle_batch_unit(&mut self, index: usize) {
        if let Some(flag) = self.batch.selected.get_mut(index) {
            *flag = !*flag;
        }
    }

    pub(crate) fn select_all_batch_units(&mut self, selected: bool) {
        for flag in &mut self.batch.selected {
            *flag = selected;
        }
    }

    pub(crate) fn apply_batch_edit(&mut self) -> anyhow::Result<()> {
        let draft = self.textbook.as_mut().context("课文配置尚未加载")?;
        let batch = &self.batch;
        anyhow::ensure!(
            batch
                .selected
                .iter()
                .take(draft.config.units.len())
                .any(|selected| *selected),
            "请至少选择一条录入记录"
        );
        let selected = |index| batch.selected.get(index).copied().unwrap_or(false);
        let mut shared_indices = draft
            .config
            .units
            .iter()
            .enumerate()
            .filter(|(_, target)| target.classification.is_none())
            .map(|(index, _)| index)
            .peekable();
        let update_shared = shared_indices.peek().is_some() && shared_indices.all(selected);
        if update_shared {
            batch.apply_classification(&mut draft.config.classification);
        }
        let shared = &draft.config.classification;
        for (index, target) in draft.config.units.iter_mut().enumerate() {
            if !selected(index) {
                continue;
            }
            batch.apply_value(&batch.lesson, &mut target.lesson);
            if let Some(book) = target.classification.as_mut() {
                batch.apply_classification(book);
            } else if !update_shared {
                let mut book = shared.clone();
                batch.apply_classification(&mut book);
                if book != *shared {
                    target.classification = Some(book);
                }
            }
        }
        self.sync_book_overrides();
        self.reconcile_lessons(None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{
        EntryUnit, TextbookConfig, TextbookForm, TextbookInputDraft, TextbookUnitConfig,
    };

    fn unit(id: &str, title: &str, segments: &[u32]) -> EntryUnit {
        EntryUnit {
            id: id.into(),
            title: title.into(),
            group_path: vec![0],
            question_id: None,
            segment_ids: segments.to_vec(),
        }
    }

    fn config(id: &str, lesson: &str) -> TextbookUnitConfig {
        TextbookUnitConfig {
            unit_id: id.into(),
            name_zh: format!("课文 {id}"),
            name_en: String::new(),
            lesson: lesson.into(),
            form: TextbookForm::Synchronized,
            classification: None,
        }
    }

    fn input() -> SystemInput {
        let mut input = SystemInput::default();
        input.textbook = Some(TextbookInputDraft {
            unit_scope: TextbookUnitScope::Shared,
            units: vec![
                unit("a", "Understanding Idea / 句子跟读", &[1, 2]),
                unit("b", "Understanding Idea / 段落跟读", &[3, 4]),
            ],
            config: TextbookConfig {
                classification: Default::default(),
                units: vec![config("a", ""), config("b", "Lesson 2")],
            },
        });
        input
    }

    fn single_role_play() -> SystemInput {
        use wordtts_protocol::{TextbookCatalog, TextbookCatalogChoice, TextbookCatalogPath};
        let mut input = SystemInput::default();
        let book = TextbookClassification {
            version: "外研版".into(),
            stage: "初中".into(),
            grade: "九年级".into(),
            volume: "下册".into(),
            unit: "Unit 1".into(),
        };
        input.textbook = Some(TextbookInputDraft {
            units: vec![unit(
                "0/0/0",
                "课文 / 语篇跟读 / 语篇 1",
                &(1..=14).collect::<Vec<_>>(),
            )],
            unit_scope: TextbookUnitScope::Shared,
            config: TextbookConfig {
                classification: TextbookClassification {
                    version: String::new(),
                    ..book.clone()
                },
                units: vec![TextbookUnitConfig {
                    unit_id: "0/0/0".into(),
                    name_zh: "Developing ideas".into(),
                    name_en: "Auto-loving girl".into(),
                    lesson: "Developing ideas".into(),
                    form: TextbookForm::RolePlay,
                    classification: Some(book),
                }],
            },
        });
        let choice = |label: &str| {
            Some(TextbookCatalogChoice {
                id: label.into(),
                label: label.into(),
            })
        };
        input.catalog.data = Some(TextbookCatalog {
            synced_at: 1,
            paths: ["人教版", "外研版"]
                .map(|version| TextbookCatalogPath {
                    version: choice(version),
                    stage: choice("初中"),
                    grade: choice("九年级"),
                    volume: choice("下册"),
                    unit: choice("Unit 1"),
                    lesson: choice("Developing ideas"),
                })
                .into(),
        });
        input.sync_book_overrides();
        input
    }

    #[test]
    fn single_record_validates_its_own_catalog_path() {
        let mut input = single_role_play();
        assert!(input.setup_issues().is_empty());
        let config = &input.textbook.as_ref().unwrap().config;
        assert_eq!(textbook_summary_book(config).version, "外研版");
        assert!(config.classification.version.is_empty());
        let version = SystemInputField::TextbookClass(Some(0), ClassificationField::Version);
        for value in ["", "目录中不存在的版本"] {
            input.save_field(version, value.into()).unwrap();
            assert_eq!(input.setup_issue().unwrap().field, Some(version));
        }
        input.save_field(version, "外研版".into()).unwrap();
        assert!(input.setup_issues().is_empty());
    }

    #[test]
    fn catalog_refresh_preserves_saved_record_placement() {
        let mut input = single_role_play();
        input.autofill_classification(None);
        input.autofill_classification(Some(0));
        let version = SystemInputField::TextbookClass(Some(0), ClassificationField::Version);
        assert_eq!(input.textbook_field_value(version), "外研版");
        assert_eq!(
            input.textbook_field_value(SystemInputField::TextbookLesson(0)),
            "Developing ideas"
        );
        assert!(input.setup_issues().is_empty());
    }

    #[test]
    fn shared_book_is_required_only_for_records_that_inherit_it() {
        let mut input = single_role_play();
        let shared_version = SystemInputField::TextbookClass(None, ClassificationField::Version);
        assert!(input.toggle_record_book(0));
        let issue = input.setup_issue().unwrap();
        assert_eq!(issue.field, Some(shared_version));
        assert_eq!(issue.message, "请选择教材版本");
        input.save_field(shared_version, "外研版".into()).unwrap();
        assert!(input.setup_issues().is_empty());

        let draft = input.textbook.as_mut().unwrap();
        draft.units.push(unit("b", "第二篇", &[15]));
        draft.config.units.push(TextbookUnitConfig {
            unit_id: "b".into(),
            classification: Some(draft.config.classification.clone()),
            ..draft.config.units[0].clone()
        });
        draft.config.classification.version.clear();
        assert_eq!(input.setup_issue().unwrap().field, Some(shared_version));
        assert!(input.toggle_record_book(0));
        let own_version = SystemInputField::TextbookClass(Some(0), ClassificationField::Version);
        assert_eq!(input.setup_issue().unwrap().field, Some(own_version));
        input.save_field(own_version, "外研版".into()).unwrap();
        assert!(input.setup_issues().is_empty());
    }

    #[test]
    fn groups_records_by_source_chapter() {
        let input = input();
        let groups = input.textbook_groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "Understanding Idea");
        assert_eq!(groups[0].1, [0, 1]);
        assert_eq!(input.unit_row_label(0), "句子跟读");
    }

    #[test]
    fn missing_names_follow_language_evidence() {
        let mut input = input();
        input
            .textbook
            .as_mut()
            .unwrap()
            .config
            .units
            .get_mut(1)
            .unwrap()
            .name_en = "Paragraphs".into();
        assert_eq!(
            input
                .unit_missing(0)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>(),
            ["英文名称", "课时"],
            "中文名称有值，英文名称和课时为空"
        );
        assert!(input.unit_missing(1).is_empty());
    }

    #[test]
    fn batch_defaults_to_fill_empty() {
        let mut input = input();
        input.open_batch_edit();
        assert!(input.batch.fill_empty);
        assert!(input.batch.selected.iter().all(|selected| *selected));
    }

    #[test]
    fn batch_choice_saves_into_batch_draft() {
        let mut input = input();
        input
            .save_field(
                SystemInputField::TextbookBatch(BatchField::Stage),
                "初中".to_owned(),
            )
            .unwrap();
        assert_eq!(input.batch.stage, "初中");
    }

    #[test]
    fn batch_fill_empty_only_touches_blank_fields() {
        let mut input = input();
        input.open_batch_edit();
        input.batch.lesson = "Lesson 9".into();
        input.batch.version = "人教版".into();
        input.batch.fill_empty = true;
        input.apply_batch_edit().unwrap();
        let config = &input.textbook.as_ref().unwrap().config;
        assert_eq!(config.units[0].lesson, "Lesson 9");
        assert_eq!(config.units[1].lesson, "Lesson 2");
        assert_eq!(config.classification.version, "人教版");
    }

    #[test]
    fn batch_summary_marks_shared_and_own_books() {
        let mut input = input();
        {
            let draft = input.textbook.as_mut().unwrap();
            draft.config.classification.version = "人教版".into();
            draft.config.classification.unit = "Unit 3".into();
            draft.config.units[0].lesson = "Lesson 1".into();
            draft.config.units[1].classification = Some(TextbookClassification {
                version: "外研版".into(),
                ..Default::default()
            });
        }
        assert_eq!(
            input.batch_unit_summary(0),
            "共同教材 · 人教版 · Unit 3 · Lesson 1"
        );
        assert_eq!(input.batch_unit_summary(1), "单独教材 · 外研版 · Lesson 2");
    }

    #[test]
    fn batch_overwrite_replaces_all_selected() {
        let mut input = input();
        input.open_batch_edit();
        input.batch.lesson = "Lesson 9".into();
        input.batch.fill_empty = false;
        input.apply_batch_edit().unwrap();
        let config = &input.textbook.as_ref().unwrap().config;
        assert_eq!(config.units[0].lesson, "Lesson 9");
        assert_eq!(config.units[1].lesson, "Lesson 9");
    }

    #[test]
    fn batch_book_changes_do_not_affect_unselected_records_using_shared_book() {
        let mut input = input();
        input
            .textbook
            .as_mut()
            .unwrap()
            .config
            .classification
            .version = "人教版".into();
        input.open_batch_edit();
        input.toggle_batch_unit(1);
        input.batch.version = "外研版".into();
        input.batch.fill_empty = false;

        input.apply_batch_edit().unwrap();
        input.autofill_classification(None);

        let config = &input.textbook.as_ref().unwrap().config;
        assert_eq!(config.classification.version, "人教版");
        assert_eq!(
            config.units[0].classification.as_ref().unwrap().version,
            "外研版"
        );
        assert!(config.units[1].classification.is_none());
    }

    #[test]
    fn multi_unit_common_book_skips_unit_and_propagates_shared_fields() {
        let mut input = SystemInput::default();
        let shared = TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: String::new(),
        };
        let mut draft = TextbookInputDraft {
            unit_scope: TextbookUnitScope::PerRecord {
                source_units: [("a".into(), "Unit 5".into()), ("b".into(), "Unit 6".into())].into(),
            },
            units: vec![
                unit("a", "Unit 5 / Understanding Idea / 句子跟读", &[1]),
                unit("b", "Unit 6 / Understanding Idea / 句子跟读", &[2]),
            ],
            config: TextbookConfig {
                classification: shared.clone(),
                units: vec![
                    TextbookUnitConfig {
                        classification: Some(TextbookClassification {
                            unit: "Unit 5".into(),
                            ..shared.clone()
                        }),
                        ..config("a", "Understanding Idea")
                    },
                    TextbookUnitConfig {
                        classification: Some(TextbookClassification {
                            unit: "Unit 6".into(),
                            ..shared.clone()
                        }),
                        ..config("b", "Understanding Idea")
                    },
                ],
            },
        };
        input.textbook = Some(draft.clone());
        input.sync_book_overrides();
        assert!(input.textbook_uses_record_units());
        assert_eq!(input.textbook_groups()[0].0, "Unit 5 · Understanding Idea");
        assert_eq!(input.textbook_groups()[1].0, "Unit 6 · Understanding Idea");
        assert_eq!(
            input.textbook_unit_summary(),
            Some((vec!["Unit 5".into(), "Unit 6".into()], 0))
        );
        {
            let draft = input.textbook.as_mut().unwrap();
            let TextbookUnitScope::PerRecord { source_units } = &mut draft.unit_scope else {
                unreachable!();
            };
            source_units.remove("a");
            draft.units[0].title = "Understanding Idea / 句子跟读".into();
            draft.config.units[0]
                .classification
                .as_mut()
                .unwrap()
                .unit
                .clear();
        }
        assert_eq!(
            input.textbook_groups()[0].0,
            "单元待确认 · Understanding Idea"
        );
        assert_eq!(
            input.textbook_unit_summary(),
            Some((vec!["Unit 6".into()], 1))
        );
        input
            .save_field(
                SystemInputField::TextbookClass(Some(0), ClassificationField::Unit),
                "Unit 5".into(),
            )
            .unwrap();
        assert_eq!(input.textbook_groups()[0].0, "Unit 5 · Understanding Idea");
        assert_eq!(
            input.textbook_unit_summary(),
            Some((vec!["Unit 5".into(), "Unit 6".into()], 0))
        );
        assert!(
            !input
                .common_book_missing()
                .contains(&ClassificationField::Unit)
        );

        input
            .save_field(
                SystemInputField::TextbookClass(None, ClassificationField::Version),
                "外研版".into(),
            )
            .unwrap();
        input.reconcile_classification(None, ClassificationField::Version);
        input
            .save_field(
                SystemInputField::TextbookClass(Some(1), ClassificationField::Version),
                "沪教版".into(),
            )
            .unwrap();
        assert!(input.record_book_overrides_shared_fields(1));
        assert!(input.toggle_record_book(1));
        assert!(!input.record_book_overrides_shared_fields(1));
        draft = input.textbook.unwrap();
        assert_eq!(
            draft.config.units[0]
                .classification
                .as_ref()
                .unwrap()
                .version,
            "外研版"
        );
        assert_eq!(
            draft.config.units[1]
                .classification
                .as_ref()
                .unwrap()
                .version,
            "外研版"
        );
        assert_eq!(
            draft.config.units[0].classification.as_ref().unwrap().unit,
            "Unit 5"
        );
        assert_eq!(
            draft.config.units[1].classification.as_ref().unwrap().unit,
            "Unit 6"
        );
    }

    #[test]
    fn manual_record_override_survives_common_book_changes() {
        let mut input = input();
        let shared = TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "Unit 3".into(),
        };
        input.textbook.as_mut().unwrap().config.classification = shared.clone();
        input.textbook.as_mut().unwrap().config.units[0].classification = Some(shared);
        input.sync_book_overrides();
        input
            .save_field(
                SystemInputField::TextbookClass(Some(0), ClassificationField::Version),
                "外研版".into(),
            )
            .unwrap();
        input
            .save_field(
                SystemInputField::TextbookClass(None, ClassificationField::Version),
                "人教版".into(),
            )
            .unwrap();
        input.propagate_common_classification();
        let target = &input.textbook.as_ref().unwrap().config.units[0];
        assert_eq!(target.classification.as_ref().unwrap().version, "外研版");
        assert_eq!(target.classification.as_ref().unwrap().stage, "初中");
    }
}
