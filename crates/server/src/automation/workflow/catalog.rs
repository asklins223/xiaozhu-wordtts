use wordtts_protocol::{EntryKind, Job, SystemInputConfig};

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
