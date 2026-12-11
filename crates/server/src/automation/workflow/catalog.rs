use std::panic::{AssertUnwindSafe, catch_unwind};

use uuid::Uuid;
use wordtts_protocol::{CatalogSync, EntryKind, Job, SystemInputConfig};

use super::{load, running, save};
use crate::StateData;
use crate::automation::suggestions::Decider;
use crate::automation::suggestions::input::{self, InputSuggestion};
use crate::error::ServiceError;
use crate::store::Store;
use crate::system_input::{paper_catalog, paper_options, textbook_catalog};

pub(super) fn suggest(
    store: &Store,
    job: &Job,
    kind: EntryKind,
    draft: Option<SystemInputConfig>,
    manual_category: bool,
    decider: Option<&dyn Decider>,
) -> Result<InputSuggestion, ServiceError> {
    match kind {
        EntryKind::Paper => {
            let mut job = job.clone();
            store.restore_review_paragraphs(&mut job)?;
            input::paper(
                &job,
                draft,
                manual_category,
                paper_options::options().map_err(ServiceError::internal)?,
                paper_catalog::load(store)
                    .map_err(ServiceError::internal)?
                    .as_ref(),
                decider,
            )
        }
        EntryKind::Textbook => {
            let mut job = job.clone();
            store.restore_review_paragraphs(&mut job)?;
            let titles_need_sync = textbook_catalog::titles_need_sync(store);
            let bilingual = textbook_catalog::titles::load(&store.root)
                .inspect_err(|error| eprintln!("乐学课名缓存：{error:#}"))
                .ok()
                .flatten();
            let mut suggestion = input::textbook(
                &job,
                draft,
                textbook_catalog::load(store)
                    .map_err(ServiceError::internal)?
                    .as_ref(),
                bilingual.as_ref(),
            )
            .map_err(ServiceError::internal)?;
            suggestion.refresh_catalog |= titles_need_sync;
            Ok(suggestion)
        }
    }
}

pub(super) fn suggest_with_refresh(
    suggest: impl Fn() -> Result<InputSuggestion, ServiceError>,
    refresh: impl FnMut() -> Result<(), ServiceError>,
) -> Result<InputSuggestion, ServiceError> {
    let mut input = suggest()?;
    let mut refresh = refresh;
    for _ in 0..2 {
        if !input.refresh_catalog {
            break;
        }
        match refresh() {
            Ok(()) => input = suggest()?,
            Err(error) => {
                input.waiting = Some(error.message);
                break;
            }
        }
    }
    Ok(input)
}

pub(super) fn refresh(
    state: &StateData,
    id: Uuid,
    run_id: Uuid,
    kind: EntryKind,
) -> Result<(), ServiceError> {
    let store = &state.store;
    let (name, status) = match kind {
        EntryKind::Paper => ("试卷模板", &state.paper_catalog_sync),
        EntryKind::Textbook => ("教材目录", &state.textbook_catalog_sync),
    };
    {
        let _lock = store.automation_write.lock().unwrap();
        let mut journal = load(store, id)?;
        running(&journal, run_id)?;
        journal.state.run.as_mut().unwrap().message = Some(format!(
            "正在同步乐学{name}，如有登录提示，请在浏览器完成登录"
        ));
        save(store, id, &journal)?;
    }

    let check = || -> anyhow::Result<()> {
        running(&load(store, id)?, run_id)?;
        Ok(())
    };
    *status.write().unwrap() = CatalogSync::Running;
    let result = catch_unwind(AssertUnwindSafe(|| match kind {
        EntryKind::Paper => paper_catalog::sync(store, Some(&check)).map(|_| CatalogSync::Ready),
        EntryKind::Textbook => textbook_catalog::sync(store, Some(&check)),
    }));
    let result = match result {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) => Err(format!("乐学{name}同步失败：{error}")),
        Err(_) => Err(format!("乐学{name}同步中断")),
    };
    *status.write().unwrap() = match &result {
        Ok(ready) => ready.clone(),
        Err(message) => CatalogSync::Failed {
            message: message.clone(),
        },
    };
    result.map(|_| ()).map_err(ServiceError::conflict)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use wordtts_protocol::{TextbookConfig, TextbookForm, TextbookUnitConfig};

    use super::*;

    fn proposal(refresh_catalog: bool) -> InputSuggestion {
        InputSuggestion {
            config: SystemInputConfig::Textbook(TextbookConfig {
                units: vec![TextbookUnitConfig {
                    unit_id: "fixture".into(),
                    name_zh: "已手动确认的名称".into(),
                    name_en: "Confirmed title".into(),
                    lesson: "Section A".into(),
                    form: TextbookForm::Synchronized,
                    classification: None,
                }],
                ..Default::default()
            }),
            decisions: Vec::new(),
            waiting: refresh_catalog.then(|| "教材目录缺少此条目".into()),
            refresh_catalog,
        }
    }

    #[test]
    fn retries_the_same_selection_after_two_catalog_refreshes() -> Result<(), ServiceError> {
        let proposals = Cell::new(0);
        let refreshes = Cell::new(0);
        let input = suggest_with_refresh(
            || {
                proposals.set(proposals.get() + 1);
                Ok(proposal(refreshes.get() < 2))
            },
            || {
                refreshes.set(refreshes.get() + 1);
                Ok(())
            },
        )?;
        assert_eq!((proposals.get(), refreshes.get()), (3, 2));
        assert!(input.waiting.is_none());
        let SystemInputConfig::Textbook(config) = input.config else {
            panic!("expected a textbook draft");
        };
        assert_eq!(config.units[0].name_zh, "已手动确认的名称");
        Ok(())
    }

    #[test]
    fn stops_after_two_refreshes_when_the_catalog_still_lacks_the_entry() -> Result<(), ServiceError>
    {
        let proposals = Cell::new(0);
        let refreshes = Cell::new(0);
        let input = suggest_with_refresh(
            || {
                proposals.set(proposals.get() + 1);
                Ok(proposal(true))
            },
            || {
                refreshes.set(refreshes.get() + 1);
                Ok(())
            },
        )?;
        assert_eq!((proposals.get(), refreshes.get()), (3, 2));
        assert_eq!(input.waiting.as_deref(), Some("教材目录缺少此条目"));
        Ok(())
    }

    #[test]
    fn keeps_the_draft_when_refresh_fails() -> Result<(), ServiceError> {
        let input = suggest_with_refresh(
            || Ok(proposal(true)),
            || Err(ServiceError::conflict("需要完成乐学登录")),
        )?;
        assert_eq!(input.waiting.as_deref(), Some("需要完成乐学登录"));
        let SystemInputConfig::Textbook(config) = input.config else {
            panic!("expected a textbook draft");
        };
        assert_eq!(config.units[0].name_zh, "已手动确认的名称");
        Ok(())
    }
}
