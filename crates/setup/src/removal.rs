use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, FocusHandle, RenderImage, Window};

use crate::{platform, view};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RemovalTarget {
    pub root: PathBuf,
    pub version: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RemovalStep {
    Confirm,
    InProgress,
    Complete,
}

pub(super) struct RemovalWizard {
    pub(super) target: Option<RemovalTarget>,
    pub(super) step: RemovalStep,
    pub(super) error: Option<String>,
    pub(super) brand: Option<Arc<RenderImage>>,
    pub(super) focus: HashMap<&'static str, FocusHandle>,
    pub(super) next_focus: Option<&'static str>,
    removing: Arc<AtomicBool>,
}

impl RemovalWizard {
    pub(super) fn new(
        target: anyhow::Result<RemovalTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        crate::windows_frame::install(window, cx);
        let removing = Arc::new(AtomicBool::new(false));
        let busy = removing.clone();
        window.on_window_should_close(cx, move |_, _| !busy.load(Ordering::Relaxed));
        let (target, error) = match target {
            Ok(target) => (Some(target), None),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        Self {
            target,
            step: RemovalStep::Confirm,
            error,
            brand: view::brand(),
            focus: ["removal-cancel", "removal-confirm", "removal-done"]
                .into_iter()
                .map(|id| (id, cx.focus_handle().tab_stop(true)))
                .collect(),
            next_focus: Some("removal-cancel"),
            removing,
        }
    }

    pub(super) fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.step != RemovalStep::Confirm {
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        self.step = RemovalStep::InProgress;
        self.error = None;
        self.removing.store(true, Ordering::Relaxed);
        let task = cx
            .background_executor()
            .spawn(async move { platform::remove(&target) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.removing.store(false, Ordering::Relaxed);
                match result {
                    Ok(()) => {
                        this.step = RemovalStep::Complete;
                        this.next_focus = Some("removal-done");
                    }
                    Err(error) => {
                        this.step = RemovalStep::Confirm;
                        this.next_focus = Some("removal-cancel");
                        this.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if self.step != RemovalStep::InProgress {
            window.remove_window();
        }
    }
}
