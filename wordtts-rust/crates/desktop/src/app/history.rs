use std::sync::Arc;

use gpui::{ListAlignment, ListState, px};
use uuid::Uuid;
use wordtts_protocol::JobSummary;

pub(crate) struct HistoryView {
    pub(crate) jobs: Vec<Arc<JobSummary>>,
    pub(crate) list: ListState,
    pub(crate) archived: bool,
    pub(crate) loading: bool,
    pub(crate) loading_more: bool,
    pub(crate) next_cursor: Option<Uuid>,
    pub(crate) request: u64,
    pub(crate) action: Option<HistoryChoice>,
    pub(crate) mutating: bool,
    pub(crate) error: Option<String>,
}

impl Default for HistoryView {
    fn default() -> Self {
        Self {
            jobs: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(140.)),
            archived: false,
            loading: false,
            loading_more: false,
            next_cursor: None,
            request: 0,
            action: None,
            mutating: false,
            error: None,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum HistoryChoice {
    Actions(Uuid),
    Delete(Uuid),
}
