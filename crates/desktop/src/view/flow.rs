use gpui::{AnyElement, Context, Div, FontWeight, Rgba, Stateful, div, prelude::*, px};
use wordtts_protocol::{InputRunStatus, InputUnitStatus, Stage};

use crate::components::{Icon, Palette, Tone, caption, icon};
use crate::{Desktop, Overlay};

#[derive(Clone, Copy, PartialEq)]
enum FlowMark {
    Done,
    Current,
    Pending,
    Attention,
    Failed,
}

fn input_flow_mark(status: InputRunStatus) -> FlowMark {
    match status {
        InputRunStatus::Succeeded => FlowMark::Done,
        InputRunStatus::Ready | InputRunStatus::Running | InputRunStatus::Cancelling => {
            FlowMark::Current
        }
        InputRunStatus::Failed => FlowMark::Failed,
        InputRunStatus::Partial | InputRunStatus::Ambiguous | InputRunStatus::Cancelled => {
            FlowMark::Attention
        }
    }
}

struct FlowStep {
    label: &'static str,
    note: Option<String>,
    mark: FlowMark,
    entry: bool,
}

struct FlowPill {
    mark: FlowMark,
    position: Option<(usize, usize)>,
    label: &'static str,
}

struct FlowSnapshot {
    steps: Vec<FlowStep>,
    pill: FlowPill,
}

impl Desktop {
    fn flow_snapshot(&self) -> FlowSnapshot {
        let stage = self.visible_stage();
        let entry_status = self.workflow_input().map(|state| state.status);
        let entry_progress = self.workflow_input().map(|state| {
            let verified = state
                .units
                .iter()
                .filter(|unit| unit.status == InputUnitStatus::Confirmed)
                .count();
            format!("{verified} / {} 条", state.units.len())
        });
        let entry_current = self.entry_flow_is_current();
        let progress = self
            .progress
            .as_ref()
            .map(|status| format!("{} / {} 段", status.generated, status.total));
        let mut steps = vec![
            FlowStep {
                label: "导入文稿",
                note: None,
                mark: FlowMark::Done,
                entry: false,
            },
            FlowStep {
                label: "核对文稿",
                note: None,
                mark: match stage {
                    Stage::Draft => FlowMark::Current,
                    _ => FlowMark::Done,
                },
                entry: false,
            },
            FlowStep {
                label: "生成音频",
                note: match stage {
                    Stage::Generating => progress,
                    Stage::Failed => Some("可重新生成".into()),
                    _ => None,
                },
                mark: match stage {
                    Stage::Draft => FlowMark::Pending,
                    Stage::Generating => FlowMark::Current,
                    Stage::Failed => FlowMark::Failed,
                    Stage::Ready | Stage::Accepted => FlowMark::Done,
                },
                entry: false,
            },
            FlowStep {
                label: "音频交付",
                note: matches!(stage, Stage::Ready).then(|| "试听并确认".into()),
                mark: match stage {
                    Stage::Ready => FlowMark::Current,
                    Stage::Accepted => FlowMark::Done,
                    _ => FlowMark::Pending,
                },
                entry: false,
            },
        ];
        if self.document_entry_kind().is_some() {
            let (mark, note) = match entry_status {
                Some(InputRunStatus::Succeeded) => (FlowMark::Done, None),
                Some(InputRunStatus::Running) => (FlowMark::Current, entry_progress),
                Some(status) => (input_flow_mark(status), Some(status.label().into())),
                None if entry_current => (FlowMark::Current, None),
                None => (FlowMark::Pending, Some("可选".into())),
            };
            steps.push(FlowStep {
                label: "系统录入",
                note,
                mark,
                entry: true,
            });
        }
        let total = steps.len();
        let pill = match stage {
            Stage::Draft => FlowPill {
                mark: FlowMark::Current,
                position: Some((2, total)),
                label: "核对文稿",
            },
            Stage::Generating => FlowPill {
                mark: FlowMark::Current,
                position: Some((3, total)),
                label: "生成中",
            },
            Stage::Failed => FlowPill {
                mark: FlowMark::Failed,
                position: Some((3, total)),
                label: "生成失败",
            },
            Stage::Ready => FlowPill {
                mark: FlowMark::Current,
                position: Some((4, total)),
                label: "音频交付",
            },
            Stage::Accepted if entry_current => match entry_status {
                Some(status) => FlowPill {
                    mark: input_flow_mark(status),
                    position: None,
                    label: status.label(),
                },
                None => FlowPill {
                    mark: FlowMark::Current,
                    position: None,
                    label: "系统录入",
                },
            },
            Stage::Accepted => FlowPill {
                mark: FlowMark::Done,
                position: None,
                label: "音频已交付",
            },
        };
        FlowSnapshot { steps, pill }
    }

    pub(super) fn flow_entry(&mut self, palette: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let snapshot = self.flow_snapshot();
        let label_color = match snapshot.pill.mark {
            FlowMark::Failed => palette.error,
            FlowMark::Attention => palette.warning,
            FlowMark::Done | FlowMark::Current | FlowMark::Pending => palette.ink,
        };
        let mut content = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(flow_marker(snapshot.pill.mark, palette));
        if let Some((position, total)) = snapshot.pill.position {
            content = content.child(caption(format!("{position}/{total}"), palette.muted));
        }
        self.control(
            "flow",
            content
                .child(
                    div()
                        .text_color(label_color)
                        .font_weight(FontWeight::MEDIUM)
                        .child(snapshot.pill.label),
                )
                .child(icon(Icon::Chevron, palette.muted, 14.)),
            Tone::Quiet,
            self.overlay.is_none(),
            palette,
            cx,
            |this, window, cx| this.present(Overlay::Flow, window, cx),
        )
        .h(px(30.))
        .px(px(10.))
        .rounded_full()
        .bg(palette.material())
    }

    pub(super) fn flow_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let snapshot = self.flow_snapshot();
        let detail = match self.visible_stage() {
            Stage::Accepted => self.input_failure_detail(),
            Stage::Failed => self
                .job
                .as_ref()
                .filter(|job| !job.generation_stopped)
                .and_then(|job| job.error.as_deref()),
            _ => None,
        }
        .map(|message| {
            div()
                .id("flow-error")
                .max_h(px(100.))
                .overflow_y_scroll()
                .child(caption(message.to_owned(), palette.error))
        });
        let can_open_entry = self.entry_available()
            && self.busy.is_none()
            && matches!(self.visible_stage(), Stage::Ready | Stage::Accepted);
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .children(snapshot.steps.into_iter().map(|step| {
                let current = step.mark == FlowMark::Current;
                let label_color = match step.mark {
                    FlowMark::Failed => palette.error,
                    FlowMark::Done | FlowMark::Pending | FlowMark::Attention => palette.muted,
                    FlowMark::Current => palette.ink,
                };
                let note_color = match step.mark {
                    FlowMark::Failed => palette.error,
                    FlowMark::Attention => palette.warning,
                    FlowMark::Current => palette.selected_text,
                    FlowMark::Done | FlowMark::Pending => palette.muted,
                };
                let note = step.note.map(|note| caption(note, note_color).flex_none());
                let row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(36.))
                    .rounded(px(8.))
                    .child(flow_marker(step.mark, palette))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(label_color)
                            .child(step.label),
                    )
                    .children(note);
                if step.entry && can_open_entry {
                    div().child(
                        self.control(
                            "flow-entry",
                            row.child(icon(Icon::ChevronRight, palette.muted, 12.)),
                            if current {
                                Tone::Selected
                            } else {
                                Tone::Neutral
                            },
                            true,
                            palette,
                            cx,
                            |this, _, cx| this.show_system_input(cx),
                        )
                        .w_full()
                        .h(px(36.))
                        .px(px(8.)),
                    )
                } else {
                    row.px(px(8.)).when(current, |row| row.bg(palette.selected))
                }
            }))
            .children(detail)
    }
}

fn flow_marker(mark: FlowMark, palette: Palette) -> Div {
    let marker: AnyElement = match mark {
        FlowMark::Done => icon(Icon::Check, palette.success, 14.),
        FlowMark::Current => dot(px(7.), palette.blue),
        FlowMark::Pending => div()
            .size(px(11.))
            .rounded_full()
            .border_1()
            .border_color(palette.outline)
            .into_any_element(),
        FlowMark::Attention => dot(px(7.), palette.warning),
        FlowMark::Failed => dot(px(8.), palette.error),
    };
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(marker)
}

fn dot(size: gpui::Pixels, color: Rgba) -> AnyElement {
    div().size(size).rounded_full().bg(color).into_any_element()
}
