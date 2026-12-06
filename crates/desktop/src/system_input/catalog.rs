use std::{collections::BTreeMap, time::Duration};

use gpui::Context;
use wordtts_protocol::{
    CatalogSync, PaperTemplateCatalog, TextbookCatalog, TextbookCatalogPath,
    TextbookClassification, textbook_lesson_key, textbook_unit_key,
};

use super::{BatchField, ClassificationField, SystemInput, SystemInputField};
use crate::{Desktop, client::Client};

pub(crate) struct Catalog<T> {
    pub(super) data: Option<T>,
    pub(super) state: CatalogSync,
    loading: bool,
}

impl<T> Default for Catalog<T> {
    fn default() -> Self {
        Self {
            data: None,
            state: CatalogSync::Idle,
            loading: false,
        }
    }
}

impl<T> Catalog<T> {
    pub(crate) fn busy(&self) -> bool {
        self.loading || self.state == CatalogSync::Running
    }

    pub(crate) fn has_data(&self) -> bool {
        self.data.is_some()
    }

    pub(crate) fn detail(&self) -> Option<(&str, bool)> {
        match &self.state {
            CatalogSync::Failed { message } => Some((message, true)),
            _ if self.busy() => None,
            _ if self.data.is_some() => Some(("已同步", false)),
            _ => None,
        }
    }

    pub(crate) fn warning(&self) -> Option<&str> {
        match &self.state {
            CatalogSync::ReadyWithWarning { message } => Some(message),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{
        TextbookCatalog, TextbookCatalogChoice, TextbookClassification, TextbookConfig,
        TextbookForm, TextbookInputDraft, TextbookUnitConfig, TextbookUnitScope,
    };

    #[test]
    fn catalog_choices_follow_each_records_placement() {
        let choice = |id: &str, label: &str| {
            Some(TextbookCatalogChoice {
                id: id.into(),
                label: label.into(),
            })
        };
        let path =
            |version: (&str, &str), unit: (&str, &str), lesson: (&str, &str)| TextbookCatalogPath {
                version: choice(version.0, version.1),
                stage: choice("1", "初中"),
                grade: choice("7", "七年级"),
                volume: choice("1", "上册"),
                unit: choice(unit.0, unit.1),
                lesson: choice(lesson.0, lesson.1),
            };
        let book = TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "Unit 3".into(),
        };
        let catalog = TextbookCatalog {
            synced_at: 1,
            paths: vec![
                path(("pep", "人教版"), ("p1", "Unit 1"), ("p11", "Section A")),
                path(
                    ("pep", "人教版"),
                    ("p3", "Unit 3"),
                    ("p31", "Understanding Idea"),
                ),
                path(("pep", "人教版"), ("p3", "Unit 3"), ("p32", "同名课时")),
                path(("pep", "人教版"), ("p3", "Unit 3"), ("p33", "同名课时")),
                path(
                    ("fl", "外研版"),
                    ("f3", "Unit 3"),
                    ("f31", "Developing Ideas"),
                ),
            ],
        };
        let inherited = TextbookUnitConfig {
            unit_id: "0/1".into(),
            name_zh: String::new(),
            name_en: String::new(),
            lesson: String::new(),
            form: TextbookForm::Synchronized,
            classification: None,
        };
        let mut input = SystemInput {
            textbook: Some(TextbookInputDraft {
                units: Vec::new(),
                unit_scope: TextbookUnitScope::Shared,
                config: TextbookConfig {
                    units: vec![
                        TextbookUnitConfig {
                            unit_id: "0/0".into(),
                            classification: Some(TextbookClassification {
                                version: "外研版".into(),
                                ..book.clone()
                            }),
                            ..inherited.clone()
                        },
                        inherited,
                    ],
                    classification: book,
                },
            }),
            source_lessons: vec!["Understanding Idea".into(); 2],
            catalog: Catalog {
                data: Some(catalog),
                ..Catalog::default()
            },
            ..SystemInput::default()
        };
        assert_eq!(
            input.textbook_choices(SystemInputField::TextbookClass(
                None,
                ClassificationField::Unit
            )),
            ["Unit 1", "Unit 3"]
        );
        assert_eq!(
            input.textbook_choices(SystemInputField::TextbookLesson(0)),
            ["Developing Ideas"]
        );
        assert_eq!(
            input.textbook_choices(SystemInputField::TextbookLesson(1)),
            ["Understanding Idea"]
        );
        let shared_volume = SystemInputField::TextbookClass(None, ClassificationField::Volume);
        input
            .save_textbook_field(shared_volume, "下册".into())
            .unwrap();
        assert_eq!(
            input.textbook_choice_prerequisite(SystemInputField::TextbookLesson(1)),
            Some(shared_volume)
        );
        assert_eq!(
            input.textbook_choice_prerequisite(SystemInputField::TextbookLesson(0)),
            None
        );
        input
            .save_textbook_field(shared_volume, "上册".into())
            .unwrap();
        assert_eq!(
            input.textbook_choices(SystemInputField::TextbookBatch(BatchField::Version)),
            ["人教版", "外研版"]
        );
        // 共同教材已经填好上级字段，批量表单只改年级时不再要求重选版本和学段。
        assert_eq!(input.batch_parent_hint(BatchField::Grade), None);
        assert_eq!(input.batch_choices(BatchField::Grade), ["七年级"]);
        let lessons = input.batch_choices(BatchField::Lesson);
        assert_eq!(lessons, ["Understanding Idea"]);
        input.batch.version = "人教版".into();
        input.batch.stage = "初中".into();
        input.batch.grade = "七年级".into();
        input.batch.volume = "上册".into();
        input.batch.unit = "Unit 3".into();
        let lessons = input.batch_choices(BatchField::Lesson);
        assert_eq!(lessons, ["Understanding Idea"]);

        input.reconcile_lessons(None);
        let first = SystemInputField::TextbookLesson(0);
        let second = SystemInputField::TextbookLesson(1);
        assert_eq!(input.textbook_field_value(first), "");
        assert_eq!(input.textbook_field_value(second), "Understanding Idea");

        input
            .save_textbook_field(first, "Developing Ideas".into())
            .unwrap();
        input.reconcile_lessons(None);
        assert_eq!(input.textbook_field_value(first), "Developing Ideas");

        input
            .save_textbook_field(
                SystemInputField::TextbookClass(Some(0), ClassificationField::Version),
                "人教版".into(),
            )
            .unwrap();
        input.reconcile_classification(Some(0), ClassificationField::Version);
        assert_eq!(input.textbook_field_value(first), "Understanding Idea");
    }
}

impl SystemInput {
    pub(crate) fn textbook_choice_prerequisite(
        &self,
        field: SystemInputField,
    ) -> Option<SystemInputField> {
        use SystemInputField::{TextbookClass, TextbookLesson};

        let (record, before, own_book) = match field {
            TextbookClass(record, level) => (record, Some(level), record.is_some()),
            TextbookLesson(record) => (Some(record), None, self.unit_classification_is_own(record)),
            _ => return None,
        };
        let per_record = self.textbook_uses_record_units();
        ClassificationField::ALL
            .into_iter()
            .take_while(|level| Some(*level) != before)
            .map(|level| {
                let separate_unit = level == ClassificationField::Unit && per_record;
                let scope = (own_book || separate_unit).then_some(record).flatten();
                TextbookClass(scope, level)
            })
            .find(|parent| self.textbook_catalog_needs_choice(*parent))
    }

    pub(crate) fn textbook_choices(&self, field: SystemInputField) -> Vec<String> {
        let (index, position) = match field {
            SystemInputField::TextbookClass(index, field) => (
                index,
                match field {
                    ClassificationField::Version => 0,
                    ClassificationField::Stage => 1,
                    ClassificationField::Grade => 2,
                    ClassificationField::Volume => 3,
                    ClassificationField::Unit => 4,
                },
            ),
            SystemInputField::TextbookLesson(index) => (Some(index), 5),
            SystemInputField::TextbookBatch(field) => return self.batch_choices(field),
            _ => return Vec::new(),
        };
        let Some(draft) = &self.textbook else {
            return Vec::new();
        };
        let book = match index {
            Some(index) => {
                let Some(target) = draft.config.units.get(index) else {
                    return Vec::new();
                };
                target
                    .classification
                    .as_ref()
                    .unwrap_or(&draft.config.classification)
            }
            None => &draft.config.classification,
        };
        self.catalog_choices_for_book(
            book,
            position,
            matches!(field, SystemInputField::TextbookLesson(_)),
        )
    }

    pub(crate) fn batch_choices(&self, field: BatchField) -> Vec<String> {
        let position = match field {
            BatchField::Version => 0,
            BatchField::Stage => 1,
            BatchField::Grade => 2,
            BatchField::Volume => 3,
            BatchField::Unit => 4,
            BatchField::Lesson => 5,
        };
        self.catalog_choices_for_book(&self.batch_context_book(), position, true)
    }

    pub(crate) fn textbook_catalog_needs_choice(&self, field: SystemInputField) -> bool {
        let key = match field {
            SystemInputField::TextbookClass(_, ClassificationField::Unit) => textbook_unit_key,
            SystemInputField::TextbookLesson(_) => textbook_lesson_key,
            _ => catalog_key,
        };
        let current = key(&self.textbook_field_value(field));
        current.is_empty()
            || (self.catalog.has_data()
                && !self
                    .textbook_choices(field)
                    .iter()
                    .any(|choice| key(choice) == current))
    }

    fn catalog_choices_for_book(
        &self,
        book: &TextbookClassification,
        position: usize,
        strict: bool,
    ) -> Vec<String> {
        let Some(catalog) = &self.catalog.data else {
            return Vec::new();
        };
        let selected = [
            &book.version,
            &book.stage,
            &book.grade,
            &book.volume,
            &book.unit,
        ];
        if strict
            && selected[..position]
                .iter()
                .any(|value| value.trim().is_empty())
        {
            return Vec::new();
        }
        let prefix: Vec<_> = selected[..position]
            .iter()
            .enumerate()
            .map(|(level, value)| classification_key(level, value))
            .collect();
        let mut options = BTreeMap::new();
        for path in &catalog.paths {
            let TextbookCatalogPath {
                version,
                stage,
                grade,
                volume,
                unit,
                lesson,
            } = path;
            let choices = [version, stage, grade, volume, unit, lesson];
            if !prefix
                .iter()
                .zip(&choices)
                .enumerate()
                .all(|(level, (value, choice))| {
                    value.is_empty()
                        || choice.as_ref().is_some_and(|choice| {
                            classification_key(level, &choice.label) == *value
                        })
                })
            {
                continue;
            }
            if let Some(choice) = choices[position] {
                options
                    .entry(choice.label.as_str())
                    .and_modify(|id| {
                        if *id != Some(choice.id.as_str()) {
                            *id = None;
                        }
                    })
                    .or_insert(Some(choice.id.as_str()));
            }
        }
        options
            .into_iter()
            .filter_map(|(label, id)| id.map(|_| label.to_owned()))
            .collect()
    }
}

fn catalog_key(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn classification_key(level: usize, value: &str) -> String {
    if level == 4 {
        textbook_unit_key(value)
    } else {
        catalog_key(value)
    }
}

fn is_textbook_catalog<T: 'static>() -> bool {
    std::any::TypeId::of::<T>() == std::any::TypeId::of::<TextbookCatalog>()
}

fn is_paper_catalog<T: 'static>() -> bool {
    std::any::TypeId::of::<T>() == std::any::TypeId::of::<PaperTemplateCatalog>()
}

impl SystemInput {
    /// 父级改变后重新核对目录。课时只沿用有效选择或与原文章节匹配的值。
    pub(crate) fn reconcile_classification(
        &mut self,
        unit: Option<usize>,
        changed: ClassificationField,
    ) {
        let start = match changed {
            ClassificationField::Version => 1,
            ClassificationField::Stage => 2,
            ClassificationField::Grade => 3,
            ClassificationField::Volume => 4,
            ClassificationField::Unit => 5,
        };
        self.match_classification_from(unit, start);
        if unit.is_none() {
            self.propagate_common_classification();
        }
        self.reconcile_lessons(unit);
    }

    pub(crate) fn autofill_classification(&mut self, unit: Option<usize>) {
        self.match_classification_from(unit, 0);
        if unit.is_none() {
            self.propagate_common_classification();
        }
        self.reconcile_lessons(unit);
    }

    pub(super) fn reconcile_lessons(&mut self, unit: Option<usize>) {
        if !self.catalog.has_data() {
            return;
        }
        let Some(draft) = &self.textbook else {
            return;
        };
        let count = draft.config.units.len();
        let indices = unit.map_or(0..count, |index| index..index.saturating_add(1).min(count));
        for index in indices {
            let field = SystemInputField::TextbookLesson(index);
            let current = self.textbook_field_value(field);
            let choices = self.textbook_choices(field);
            let source = self.source_lessons.get(index).map_or("", String::as_str);
            let replacement = [current.as_str(), source]
                .into_iter()
                .filter(|value| !value.trim().is_empty())
                .find_map(|value| {
                    let key = textbook_lesson_key(value);
                    let mut matches = choices
                        .iter()
                        .filter(|choice| textbook_lesson_key(choice) == key);
                    let matched = matches.next()?;
                    matches.next().is_none().then_some(matched)
                })
                .map_or("", String::as_str);
            if current != replacement {
                let _ = self.save_textbook_field(field, replacement.to_owned());
            }
        }
    }

    fn match_classification_from(&mut self, unit: Option<usize>, start: usize) {
        let Some(draft) = &self.textbook else {
            return;
        };
        let book = match unit {
            Some(index) => draft
                .config
                .units
                .get(index)
                .and_then(|target| target.classification.as_ref()),
            None => Some(&draft.config.classification),
        };
        if book.is_none() {
            return;
        }
        for field in ClassificationField::ALL.into_iter().skip(start) {
            if field == ClassificationField::Unit && self.textbook_uses_record_units() {
                continue;
            }
            let field = SystemInputField::TextbookClass(unit, field);
            if self.textbook_field_value(field).trim().is_empty()
                && let [choice] = self.textbook_choices(field).as_slice()
            {
                let _ = self.save_textbook_field(field, choice.clone());
            }
        }
    }
}

impl Desktop {
    pub(super) fn load_textbook_catalog(&mut self, cx: &mut Context<Self>) {
        self.request_catalog(
            |input| &mut input.catalog,
            Client::textbook_catalog,
            false,
            Duration::ZERO,
            cx,
        );
    }

    pub(crate) fn sync_textbook_catalog(&mut self, cx: &mut Context<Self>) {
        self.system_input.title_lookup = None;
        self.request_catalog(
            |input| &mut input.catalog,
            Client::textbook_catalog,
            true,
            Duration::ZERO,
            cx,
        );
    }

    pub(super) fn request_catalog<T: Send + 'static>(
        &mut self,
        select: fn(&mut SystemInput) -> &mut Catalog<T>,
        fetch: fn(&Client, bool) -> anyhow::Result<(CatalogSync, Option<T>)>,
        start: bool,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let catalog = select(&mut self.system_input);
        if catalog.loading || (start && catalog.busy()) {
            return;
        }
        catalog.loading = true;
        let timer = cx.background_executor().timer(delay);
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            timer.await;
            let result = background.spawn(async move { fetch(&client, start) }).await;
            let _ = this.update(cx, |this, cx| {
                let mut loaded_textbook = false;
                let mut loaded_paper = false;
                {
                    let catalog = select(&mut this.system_input);
                    catalog.loading = false;
                    match result {
                        Ok((state, data)) => {
                            loaded_textbook = is_textbook_catalog::<T>() && data.is_some();
                            loaded_paper = is_paper_catalog::<T>() && data.is_some();
                            catalog.state = state;
                            if data.is_some() {
                                catalog.data = data;
                            }
                        }
                        Err(error) => {
                            catalog.state = CatalogSync::Failed {
                                message: error.to_string(),
                            }
                        }
                    }
                    if catalog.state == CatalogSync::Running {
                        this.request_catalog(select, fetch, false, Duration::from_millis(750), cx);
                    }
                }
                if loaded_textbook {
                    this.system_input.title_lookup = None;
                }
                if loaded_textbook && !this.workflow.state.input_reviewed {
                    this.system_input.autofill_classification(None);
                    let count = this
                        .system_input
                        .textbook
                        .as_ref()
                        .map_or(0, |draft| draft.config.units.len());
                    for index in 0..count {
                        if this.system_input.unit_classification_is_own(index) {
                            this.system_input.autofill_classification(Some(index));
                        }
                    }
                }
                if loaded_paper {
                    if !this.workflow.state.input_reviewed {
                        this.system_input.autofill_paper_template();
                    }
                    this.review_open_paper_templates(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
