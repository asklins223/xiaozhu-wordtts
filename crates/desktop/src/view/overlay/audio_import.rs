use std::collections::HashMap;
use std::time::Instant;

use gpui::{Context, Div, FontWeight, Rgba, Window, div, prelude::*, px, relative, uniform_list};
use wordtts_protocol::{RecordingImport, RecordingMatchIssueKind, RecordingPhase};

use crate::Desktop;
use crate::audio_import::{AudioImportRetry, AudioImportStep};
use crate::components::material::alpha;
use crate::components::timeline::progress_track;
use crate::components::{Icon, Palette, Tone, caption, icon, title};

impl Desktop {
    pub(super) fn audio_import_panel(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(state) = &self.audio_import_state else {
            return div();
        };
        let source = state.source_label.clone();
        let target_count = state.target_count;
        let started = state.started;
        let (label, reading, can_cancel) = match &state.step {
            AudioImportStep::NeedsModel => {
                return self.audio_model_prompt(palette, cx);
            }
            AudioImportStep::Failed { message, retry } => {
                let message = message.clone();
                let retry = *retry;
                return self.audio_import_error(message, retry, source.is_some(), palette, cx);
            }
            AudioImportStep::ChoosingFiles => ("正在选择音频", None, false),
            AudioImportStep::Sending => ("正在读取所选音频", None, true),
            AudioImportStep::Cancelling => ("正在取消导入", None, false),
            AudioImportStep::Processing(progress) => {
                let phase = progress.phase;
                match phase {
                    RecordingPhase::Preparing => ("正在读取录音", counts(progress, "个文件"), true),
                    RecordingPhase::DownloadingModel => ("正在准备语音识别模型", None, true),
                    RecordingPhase::Recognizing => ("正在识别录音", counts(progress, "项"), true),
                    RecordingPhase::Matching => ("正在匹配文稿", counts(progress, "项"), true),
                    RecordingPhase::Saving => ("正在保存音频", counts(progress, "段"), true),
                    RecordingPhase::Completed => ("正在打开试听列表", None, false),
                    RecordingPhase::Failed | RecordingPhase::Cancelled => {
                        if !progress.match_issues.is_empty() {
                            let issues = progress
                                .match_issues
                                .iter()
                                .map(|issue| (issue.segment_id, issue.kind))
                                .collect();
                            return self.audio_match_problems(
                                issues,
                                target_count,
                                palette,
                                window,
                                cx,
                            );
                        }
                        let message = progress
                            .message
                            .clone()
                            .unwrap_or_else(|| "请重新选择音频。".into());
                        return self.audio_import_error(
                            message,
                            AudioImportRetry::Start,
                            true,
                            palette,
                            cx,
                        );
                    }
                }
            }
        };
        let track = match reading {
            Some((done, total, _)) => progress_track(done as f32 / total as f32, palette),
            None => indeterminate_track(
                started,
                self.appearance.reduced_motion || cx.reduce_motion(),
                palette,
                window,
            ),
        };
        let footer = can_cancel.then(|| {
            self.control(
                "audio-import-cancel",
                "取消导入",
                Tone::Quiet,
                true,
                palette,
                cx,
                |this, _, cx| {
                    this.cancel_recording_import(cx);
                },
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(15.))
            .children(source.map(|name| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(12.))
                    .bg(palette.paper)
                    .child(audio_mark(Icon::Waveform, palette.selected_text))
                    .child(title(name, 14.).min_w_0().flex_1().truncate())
                    .child(caption(format!("待匹配 {target_count} 段"), palette.muted).flex_none())
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(title(label, 16.).min_w_0())
                            .children(reading.map(|(done, total, unit)| {
                                caption(format!("{done} / {total} {unit}"), palette.selected_text)
                                    .flex_none()
                            })),
                    )
                    .child(track),
            )
            .child(div().flex().justify_end().min_h(px(36.)).children(footer))
    }

    fn audio_model_prompt(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let heading = "部分录音无法按文件名匹配";
        let detail = if self
            .job
            .as_ref()
            .is_some_and(|j| j.manuscript.review.is_none())
        {
            "每段一份录音，按原文段号命名，如 01.mp3、03.mp3。整段录音自动切分需要语音识别模型。"
        } else {
            "可按文稿中的音频名重新选择文件。整段录音自动切分或按内容匹配需要语音识别模型。"
        }
        .to_string();
        let settings = self.control(
            "audio-model-settings",
            "设置识别模型",
            Tone::Secondary,
            true,
            palette,
            cx,
            |this, window, cx| this.open_audio_model_settings(window, cx),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(audio_summary(
                Icon::Download,
                palette.selected_text,
                heading,
                detail,
                palette,
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(self.close_audio_import_button("取消", palette, cx))
                    .child(settings)
                    .child(self.control(
                        "audio-reselect",
                        "重新选择",
                        Tone::Primary,
                        true,
                        palette,
                        cx,
                        |this, _, cx| this.retry_audio_import(AudioImportRetry::Start, cx),
                    )),
            )
    }

    fn audio_match_problems(
        &mut self,
        issues: HashMap<u32, RecordingMatchIssueKind>,
        total: usize,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let rows = self
            .job
            .iter()
            .flat_map(|job| &job.manuscript.segments)
            .filter(|segment| segment.included)
            .enumerate()
            .filter_map(|(index, segment)| {
                Some((
                    index + 1,
                    segment
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                    *issues.get(&segment.id)?,
                ))
            })
            .collect::<Vec<_>>();
        let has_missing = rows
            .iter()
            .any(|row| row.2 == RecordingMatchIssueKind::Missing);
        let has_duplicates = rows
            .iter()
            .any(|row| row.2 == RecordingMatchIssueKind::Ambiguous);
        let detail = match (has_missing, has_duplicates) {
            (true, true) => "补齐缺少的录音，检查重复匹配后重新选择这批音频。",
            (false, true) => "检查同一段是否有重复录音，然后重新选择这批音频。",
            _ => "补齐下列录音后，重新选择这批音频。",
        };
        let row_count = rows.len();
        let height = (window.viewport_size().height - px(250.))
            .clamp(px(44.), px(240.))
            .min(px(44. * row_count as f32));
        let list = uniform_list("audio-match-issues", row_count, move |visible, _, _| {
            visible
                .map(|index| {
                    let (number, text, kind) = &rows[index];
                    let label = match kind {
                        RecordingMatchIssueKind::Missing => "未找到录音",
                        RecordingMatchIssueKind::Ambiguous => "多条候选",
                    };
                    div()
                        .h(px(44.))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(11.))
                        .border_b_1()
                        .border_color(palette.border)
                        .child(caption(format!("音频 {number:02}"), palette.muted).flex_none())
                        .child(div().min_w_0().flex_1().truncate().child(text.clone()))
                        .child(caption(label, palette.warning).flex_none())
                })
                .collect::<Vec<_>>()
        })
        .w_full()
        .h(height);
        div()
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(audio_summary(
                Icon::Waveform,
                palette.warning,
                format!("已匹配 {} / {total} 段", total.saturating_sub(issues.len())),
                detail.into(),
                palette,
            ))
            .children((row_count > 0).then(|| {
                div()
                    .w_full()
                    .rounded(px(12.))
                    .overflow_hidden()
                    .bg(palette.paper)
                    .child(list)
            }))
            .child(self.audio_import_error_actions(
                "重新选择",
                AudioImportRetry::Start,
                palette,
                cx,
            ))
    }

    fn audio_import_error(
        &mut self,
        message: String,
        retry: AudioImportRetry,
        has_source: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let action = match retry {
            AudioImportRetry::Start if has_source => "重新选择",
            AudioImportRetry::Start => "重试",
            AudioImportRetry::Progress => "重新读取进度",
            AudioImportRetry::Cancel => "重试取消",
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(audio_summary(
                Icon::Waveform,
                palette.error,
                "音频导入未完成",
                message,
                palette,
            ))
            .child(self.audio_import_error_actions(action, retry, palette, cx))
    }

    fn audio_import_error_actions(
        &mut self,
        action: &'static str,
        retry: AudioImportRetry,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(self.close_audio_import_button("关闭", palette, cx))
            .child(self.control(
                "retry-audio-import",
                action,
                Tone::Primary,
                true,
                palette,
                cx,
                move |this, _, cx| this.retry_audio_import(retry, cx),
            ))
    }

    fn close_audio_import_button(
        &mut self,
        text: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.control(
            "audio-import-close",
            text,
            Tone::Quiet,
            true,
            palette,
            cx,
            |this, window, cx| this.dismiss_overlay(window, cx),
        )
    }
}

fn counts(progress: &RecordingImport, unit: &'static str) -> Option<(u64, u64, &'static str)> {
    (progress.total > 0).then_some((progress.completed.min(progress.total), progress.total, unit))
}

fn audio_summary(
    symbol: Icon,
    color: Rgba,
    heading: impl Into<gpui::SharedString>,
    detail: String,
    palette: Palette,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(12.))
        .child(audio_mark(symbol, color))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(title(heading, 17.).font_weight(FontWeight::SEMIBOLD))
                .child(caption(detail, palette.muted)),
        )
}

fn audio_mark(symbol: Icon, color: Rgba) -> Div {
    div()
        .size(px(38.))
        .flex_none()
        .rounded(px(11.))
        .bg(alpha(color, 0.13))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(symbol, color, 20.))
}

fn indeterminate_track(
    started: Instant,
    reduced_motion: bool,
    palette: Palette,
    window: &Window,
) -> Div {
    if reduced_motion {
        return progress_track(0., palette);
    }
    if window.is_window_active() {
        window.request_animation_frame();
    }
    let span = 0.24;
    let fraction = (started.elapsed().as_secs_f32() / 1.2).fract();
    let left = fraction * (1. + span) - span;
    let start = left.max(0.);
    let width = (left + span).min(1.) - start;
    div()
        .relative()
        .w_full()
        .h(px(4.))
        .overflow_hidden()
        .rounded_full()
        .bg(palette.track)
        .child(
            div()
                .absolute()
                .top_0()
                .left(relative(start))
                .w(relative(width.max(0.)))
                .h_full()
                .rounded_full()
                .bg(palette.blue),
        )
}
