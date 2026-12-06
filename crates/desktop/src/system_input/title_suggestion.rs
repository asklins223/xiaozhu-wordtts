use gpui::Context;
use uuid::Uuid;
use wordtts_protocol::{Language, TextbookTitleRequest, TextbookTitleSuggestion};

use super::{SystemInput, SystemInputField};
use crate::Desktop;

pub(super) struct TitleLookup {
    id: Uuid,
    request: TextbookTitleRequest,
    status: TitleLookupStatus,
}

pub(crate) enum TitleLookupStatus {
    Loading,
    Ready(TextbookTitleSuggestion),
    Failed(String),
}

impl SystemInput {
    pub(crate) fn title_request(
        &self,
        index: usize,
        expected_version: u64,
    ) -> Option<TextbookTitleRequest> {
        let config = &self.textbook.as_ref()?.config;
        let record = config.units.get(index)?;
        if record.name_zh.trim().is_empty() == record.name_en.trim().is_empty() {
            return None;
        }
        Some(TextbookTitleRequest {
            expected_version,
            unit_id: record.unit_id.clone(),
            classification: record
                .classification
                .as_ref()
                .unwrap_or(&config.classification)
                .clone(),
            lesson: record.lesson.clone(),
            name_zh: record.name_zh.clone(),
            name_en: record.name_en.clone(),
        })
    }

    pub(crate) fn title_lookup_status(
        &self,
        request: &TextbookTitleRequest,
    ) -> Option<&TitleLookupStatus> {
        self.title_lookup
            .as_ref()
            .filter(|lookup| &lookup.request == request)
            .map(|lookup| &lookup.status)
    }

    pub(crate) fn title_lookup_in_progress(&self) -> bool {
        self.title_lookup
            .as_ref()
            .is_some_and(|lookup| matches!(lookup.status, TitleLookupStatus::Loading))
    }
}

impl Desktop {
    pub(crate) fn request_textbook_title(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.workflow.active()
            || self.system_input.catalog.busy()
            || self.system_input.title_lookup_in_progress()
            || !self.finish_active_field(cx)
        {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let Some(request) = self.system_input.title_request(index, job.version) else {
            return;
        };
        let (id, revision) = (job.id, self.system_input.revision);
        let lookup_id = Uuid::new_v4();
        self.system_input.title_lookup = Some(TitleLookup {
            id: lookup_id,
            request: request.clone(),
            status: TitleLookupStatus::Loading,
        });
        Self::request(
            cx,
            move || client.suggest_textbook_title(id, &request),
            move |this, result, _| {
                if this.system_input.revision == revision
                    && let Some(lookup) = &mut this.system_input.title_lookup
                    && lookup.id == lookup_id
                {
                    lookup.status = match result {
                        Ok(suggestion) => TitleLookupStatus::Ready(suggestion),
                        Err(error) => TitleLookupStatus::Failed(error.to_string()),
                    };
                }
            },
        );
        cx.notify();
    }

    pub(crate) fn adopt_textbook_title(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.workflow.active() || !self.finish_active_field(cx) {
            return;
        }
        let Some(request) = self
            .job
            .as_ref()
            .and_then(|job| self.system_input.title_request(index, job.version))
        else {
            return;
        };
        let Some(TitleLookupStatus::Ready(suggestion)) =
            self.system_input.title_lookup_status(&request)
        else {
            return;
        };
        let field = match suggestion.language {
            Language::Chinese if request.name_zh.trim().is_empty() => {
                SystemInputField::TextbookNameZh(index)
            }
            Language::English if request.name_en.trim().is_empty() => {
                SystemInputField::TextbookNameEn(index)
            }
            _ => return,
        };
        let title = suggestion.title.clone();
        if let Err(error) = self.system_input.save_field(field, title) {
            self.system_input.error = Some(error.to_string());
        } else {
            self.system_input.title_lookup = None;
            self.system_input.error = None;
            self.persist_input_choice(self.system_input.choice_key(field), cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use wordtts_protocol::{
        TextbookConfig, TextbookForm, TextbookInputDraft, TextbookTitleOrigin, TextbookUnitConfig,
        TextbookUnitScope,
    };

    use super::*;

    #[test]
    fn a_looked_up_title_is_bound_to_the_original_title_and_record() {
        let record = |unit_id: &str| TextbookUnitConfig {
            unit_id: unit_id.into(),
            name_zh: String::new(),
            name_en: "The Little Bridge".into(),
            lesson: "Section A".into(),
            form: TextbookForm::Synchronized,
            classification: None,
        };
        let mut input = SystemInput {
            textbook: Some(TextbookInputDraft {
                units: Vec::new(),
                config: TextbookConfig {
                    units: vec![record("0"), record("1")],
                    ..Default::default()
                },
                unit_scope: TextbookUnitScope::Shared,
            }),
            ..Default::default()
        };
        let request = input.title_request(0, 1).unwrap();
        input.title_lookup = Some(TitleLookup {
            id: Uuid::new_v4(),
            request,
            status: TitleLookupStatus::Ready(TextbookTitleSuggestion {
                title: "小桥".into(),
                language: Language::Chinese,
                origin: TextbookTitleOrigin::Published,
            }),
        });
        assert!(
            input
                .title_lookup_status(&input.title_request(0, 1).unwrap())
                .is_some()
        );
        assert!(
            input
                .title_lookup_status(&input.title_request(1, 1).unwrap())
                .is_none()
        );
        assert!(
            input
                .title_lookup_status(&input.title_request(0, 2).unwrap())
                .is_none()
        );
        input.textbook.as_mut().unwrap().config.units[0].name_en = "Another Title".into();
        assert!(
            input
                .title_lookup_status(&input.title_request(0, 1).unwrap())
                .is_none()
        );
        input.textbook.as_mut().unwrap().config.units[0].name_zh = "手动名称".into();
        assert!(input.title_request(0, 1).is_none());
    }
}
