use std::path::PathBuf;

use gpui::{ColorExt, Context, Div, ExternalPaths, Stateful, Window, div, prelude::*, px};
use wordtts_protocol::Stage;

use crate::Desktop;
use crate::components::{Icon, Palette, caption, icon, title};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropPurpose {
    Document,
    Audio,
    MultipleDocuments,
    Unsupported,
    Wait,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileDropState {
    paths: Vec<PathBuf>,
    busy: bool,
    allow_audio: bool,
    pub(crate) purpose: DropPurpose,
}

impl Desktop {
    pub(crate) fn update_file_drop(&mut self, paths: &[PathBuf]) -> bool {
        let (busy, allow_audio) = self.drop_context();
        if let Some(current) = &self.file_drop
            && current.paths == paths
            && current.busy == busy
            && current.allow_audio == allow_audio
        {
            return false;
        }
        let purpose = classify(paths, busy, allow_audio);
        let changed = self.file_drop.as_ref().map(|state| state.purpose) != Some(purpose);
        self.file_drop = Some(FileDropState {
            paths: paths.to_vec(),
            busy,
            allow_audio,
            purpose,
        });
        changed
    }

    fn drop_context(&self) -> (bool, bool) {
        let busy = self.busy.is_some()
            || self.dialog_open
            || self.client.is_none()
            || self.overlay.is_some()
            || self.document_import.is_some()
            || self.audio_import_state.is_some()
            || !self.workflow.allows_manual_changes()
            || self
                .job
                .as_ref()
                .is_some_and(|job| job.stage == Stage::Generating)
            || self
                .system_input
                .state
                .as_ref()
                .is_some_and(|state| state.status.is_active());
        let audio = self
            .job
            .as_ref()
            .is_some_and(|job| job.stage == Stage::Draft && !job.archived && job.audio.is_empty());
        (busy, audio)
    }

    pub(crate) fn drop_purpose(&self, paths: &[PathBuf]) -> DropPurpose {
        let (busy, audio) = self.drop_context();
        classify(paths, busy, audio)
    }

    pub(crate) fn receive_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.file_drop = None;
        match self.drop_purpose(paths) {
            DropPurpose::Document => self.import(paths[0].clone(), cx),
            DropPurpose::Audio => self.import_audio_paths(paths.to_vec(), cx),
            purpose => self.error = Some(purpose.message().into()),
        }
        cx.notify();
    }

    pub(crate) fn file_drop_layer(
        &mut self,
        window: &Window,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let purpose = self.file_drop.as_ref()?.purpose;
        if !cx.has_active_drag() {
            self.file_drop = None;
            return None;
        }
        // GPUI clears an external drag on exit without invalidating the view.
        window.request_animation_frame();
        let valid = matches!(purpose, DropPurpose::Document | DropPurpose::Audio);
        let color = if valid { palette.blue } else { palette.muted };
        let detail = match purpose {
            DropPurpose::Document | DropPurpose::Unsupported => Some("DOCX 或 XLSX"),
            DropPurpose::Audio => Some("音频文件、文件夹或 ZIP"),
            DropPurpose::MultipleDocuments | DropPurpose::Wait => None,
        };
        Some(
            div()
                .id("file-drop-layer")
                .absolute()
                .inset_0()
                .size_full()
                .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                    this.receive_files(files.paths(), cx);
                }))
                .bg(palette.scrim)
                .rounded(crate::window_shape::corner_radius(window))
                .p(px(14.))
                .child(
                    div()
                        .size_full()
                        .rounded(px(17.))
                        .bg(palette.material())
                        .border_1()
                        .border_color(color.opacity(0.53))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(9.))
                                .child(
                                    div()
                                        .size(px(50.))
                                        .rounded(px(15.))
                                        .bg(palette.selected)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(icon(Icon::Paper, color, 26.)),
                                )
                                .child(title(purpose.message(), 24.))
                                .children(detail.map(|detail| caption(detail, palette.muted))),
                        ),
                ),
        )
    }
}

impl DropPurpose {
    fn message(self) -> &'static str {
        match self {
            Self::Document => "松开即可导入文稿",
            Self::Audio => "松开即可导入音频",
            Self::MultipleDocuments => "每次导入一份文稿",
            Self::Unsupported => "无法导入此文件",
            Self::Wait => "请等待当前操作完成",
        }
    }
}

fn classify(paths: &[PathBuf], busy: bool, allow_audio: bool) -> DropPurpose {
    if busy {
        return DropPurpose::Wait;
    }
    if let [path] = paths
        && crate::local::supported(path)
    {
        return DropPurpose::Document;
    }
    if paths.len() > 1 && paths.iter().all(|path| crate::local::supported(path)) {
        return DropPurpose::MultipleDocuments;
    }
    if allow_audio
        && !paths.is_empty()
        && paths
            .iter()
            .all(|path| crate::local::audio_supported(path) || path.is_dir())
    {
        return DropPurpose::Audio;
    }
    DropPurpose::Unsupported
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_the_same_drop_feedback_and_import_rules() {
        let word = PathBuf::from("稿件.DOCX");
        let sheet = PathBuf::from("词表.xlsx");
        let audio = PathBuf::from("音频.mp3");
        assert_eq!(
            classify(std::slice::from_ref(&word), false, false),
            DropPurpose::Document
        );
        assert_eq!(
            classify(&[word.clone(), sheet], false, false),
            DropPurpose::MultipleDocuments
        );
        assert_eq!(classify(&[word], true, true), DropPurpose::Wait);
        assert_eq!(
            classify(std::slice::from_ref(&audio), false, false),
            DropPurpose::Unsupported
        );
        assert_eq!(classify(&[audio], false, true), DropPurpose::Audio);
    }
}
