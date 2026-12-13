use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;

use gpui::{Context, Div, Window, div, prelude::*, px};
use wordtts_protocol::data_dir;

use crate::components::material::{Surface, surface};
use crate::components::workflow_orb::{POPOVER_BOTTOM, anchor_right};
use crate::components::{Palette, Tone, caption, title};
use crate::{Desktop, Overlay};

// Increment this when a later workflow release needs a new introduction.
const WELCOME_MARKER: &str = "workflow-intro-v1.seen";

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Welcome {
    #[default]
    Pending,
    Checking,
    Showing,
    Seen,
}

fn claim_introduction(root: &Path) -> io::Result<bool> {
    fs::create_dir_all(root)?;
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(WELCOME_MARKER))
    {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

impl Desktop {
    fn workflow_can_show_welcome(&self) -> bool {
        self.client.is_some()
            && self.overlay.is_none()
            && self.busy.is_none()
            && self.document_import.is_none()
            && self.audio_import_state.is_none()
            && self.file_drop.is_none()
            && self.job.as_ref().is_none_or(|job| !job.archived)
    }

    pub(crate) fn begin_workflow_welcome(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.workflow.welcome != Welcome::Pending
            || !window.is_window_active()
            || !self.workflow_can_show_welcome()
        {
            return;
        }
        self.workflow.welcome = Welcome::Checking;
        Self::request(
            cx,
            || Ok(claim_introduction(&data_dir()?)?),
            |this, claimed, _| {
                this.workflow.welcome = match claimed {
                    Ok(true) => Welcome::Showing,
                    Ok(false) => Welcome::Seen,
                    Err(error) => {
                        eprintln!("无法保存全流程引导标记：{error:#}");
                        Welcome::Showing
                    }
                };
            },
        );
    }

    pub(crate) fn dismiss_workflow_welcome(&mut self, cx: &mut Context<Self>) -> bool {
        if self.workflow.welcome == Welcome::Showing {
            self.workflow.welcome = Welcome::Seen;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn workflow_welcome_visible(&self) -> bool {
        self.workflow.welcome == Welcome::Showing && self.workflow_can_show_welcome()
    }

    pub(crate) fn workflow_welcome_layer(
        &mut self,
        window: &Window,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.workflow_welcome_visible() {
            return None;
        }
        let has_document = self.job.is_some();
        let through = self.control(
            "workflow-welcome-continue",
            if has_document {
                "查看执行计划"
            } else {
                "选择文稿"
            },
            Tone::Primary,
            true,
            palette,
            cx,
            move |this, window, cx| {
                this.dismiss_workflow_welcome(cx);
                if has_document {
                    this.present(Overlay::Automation, window, cx);
                } else {
                    this.show_files(window, cx);
                }
            },
        );
        let close = self.control(
            "workflow-welcome-dismiss",
            "知道了",
            Tone::Quiet,
            true,
            palette,
            cx,
            |this, _, cx| {
                this.dismiss_workflow_welcome(cx);
            },
        );
        Some(
            div()
                .absolute()
                .right(anchor_right(window.viewport_size().width) + px(3.))
                .bottom(px(POPOVER_BOTTOM))
                .child(
                    surface(Surface::Popover, palette)
                        .id("workflow-welcome")
                        .occlude()
                        .w(px(256.))
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .p(px(12.))
                        .child(title("先看执行计划", 15.))
                        .child(caption(
                            if has_document {
                                "生成前先核对段落、计费批次和录入目标。可随时点小球查看进度。"
                            } else {
                                "导入文稿后，打开执行计划查看待生成的段落和录入目标。"
                            },
                            palette.muted,
                        ))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(4.))
                                .child(close.h(px(30.)))
                                .child(through.h(px(30.))),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_previous_install_without_the_marker_sees_the_feature_once() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("appearance.json"), "{}")?;
        assert!(claim_introduction(root.path())?);
        assert!(!claim_introduction(root.path())?);
        Ok(())
    }
}
