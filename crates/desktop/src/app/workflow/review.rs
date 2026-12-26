use gpui::{Context, Div, ScrollHandle, Window, div, prelude::*, px, uniform_list};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationApplyReview, AutomationReview, AutomationReviewChoice, AutomationReviewKind,
    AutomationReviewRequest, InputRunStatus, Stage, Voice, VoiceRole,
};

use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::{Desktop, Overlay};

#[derive(Default)]
pub(super) struct Picker {
    pub(super) target: Option<ReviewTarget>,
    offer: Option<AutomationReview>,
    rows: Vec<Selection>,
    focused: Option<usize>,
    options_scroll: ScrollHandle,
    id: Uuid,
    pub(super) error: Option<String>,
    pub(super) loading: bool,
    pub(super) applying: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct ReviewTarget {
    job: Uuid,
    request: AutomationReviewRequest,
    draft_revision: u64,
}

#[derive(Clone, Copy)]
struct Selection {
    option: Option<usize>,
    checked: bool,
    explicit: bool,
}

impl Picker {
    fn selected(&self) -> Vec<AutomationReviewChoice> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(row, selected)| {
                (selected.checked)
                    .then_some(selected.option)
                    .flatten()
                    .map(|option| AutomationReviewChoice {
                        row,
                        option,
                        explicit: selected.explicit,
                    })
            })
            .collect()
    }

    fn load_offer(&mut self, offer: AutomationReview) {
        self.rows = offer
            .rows
            .iter()
            .map(|row| Selection {
                option: row.recommended,
                checked: row.recommended.is_some(),
                explicit: false,
            })
            .collect();
        self.focused = (offer.kind == AutomationReviewKind::Voices)
            .then(|| offer.rows.iter().position(|row| !row.candidates.is_empty()))
            .flatten();
        self.offer = Some(offer);
    }

    fn can_open(&self, target: ReviewTarget) -> bool {
        self.target == Some(target)
            && !self.loading
            && self
                .offer
                .as_ref()
                .is_some_and(AutomationReview::has_candidates)
    }

    fn amend(&mut self) {
        self.id = Uuid::new_v4();
        self.error = None;
    }
}

impl Desktop {
    pub(super) fn workflow_review_target(&self) -> Option<ReviewTarget> {
        let job = self.job.as_ref()?;
        if job.archived
            || self.adjustments.is_some()
            || self.busy.is_some()
            || self.client.is_none()
            || self.workflow.pending()
            || self.workflow.active()
            || self.workflow.command
            || self.workflow.review.applying
            || self.workflow_input().is_some_and(|input| {
                input.status.is_active() || input.status == InputRunStatus::Ambiguous
            })
        {
            return None;
        }
        let kind = match job.stage {
            Stage::Draft | Stage::Failed
                if self.workflow.plan.input_suggestions && self.document_entry_kind().is_some() =>
            {
                AutomationReviewKind::Input
            }
            Stage::Draft | Stage::Failed if !self.voice_ui.dirty => AutomationReviewKind::Voices,
            Stage::Ready | Stage::Accepted if self.document_entry_kind().is_some() => {
                AutomationReviewKind::Input
            }
            _ => return None,
        };
        Some(ReviewTarget {
            job: job.id,
            request: AutomationReviewRequest {
                expected_version: job.version,
                kind,
            },
            draft_revision: self.workflow.state.draft_revision,
        })
    }

    pub(super) fn workflow_review_available(&self) -> bool {
        self.workflow_review_target()
            .is_some_and(|target| self.workflow.review.can_open(target))
    }

    pub(super) fn workflow_review_needs_model(&self) -> bool {
        let picker = &self.workflow.review;
        self.workflow_review_target().is_some_and(|target| {
            picker.target == Some(target)
                && picker
                    .offer
                    .as_ref()
                    .is_some_and(|offer| offer.model_required)
        })
    }

    pub(super) fn open_workflow_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow.review.loading || self.workflow_review_available() {
            self.present(Overlay::AutomationReview, window, cx);
            self.focus_after_render = Some("overlay-close");
        }
    }

    pub(crate) fn refresh_open_workflow_review(&mut self, cx: &mut Context<Self>) {
        if self.workflow_open()
            && self.workflow.review.target.is_some()
            && self.workflow.review.target != self.workflow_review_target()
        {
            self.load_workflow_review(cx);
        }
    }

    pub(crate) fn load_workflow_review(&mut self, cx: &mut Context<Self>) {
        let (Some(target), Some(client)) = (self.workflow_review_target(), self.client.clone())
        else {
            self.workflow.review = Picker::default();
            self.leave_unavailable_review();
            cx.notify();
            return;
        };
        let token = Uuid::new_v4();
        self.workflow.review = Picker {
            target: Some(target),
            id: token,
            loading: true,
            ..Picker::default()
        };
        Self::request(
            cx,
            move || client.workflow_review(target.job, &target.request),
            move |this, result, cx| {
                if this.workflow.review.id != token {
                    return;
                }
                if this.workflow_review_target() != Some(target) {
                    this.workflow.review = Picker::default();
                    this.leave_unavailable_review();
                    this.refresh_open_workflow_review(cx);
                    return;
                }
                this.workflow.review.loading = false;
                match result {
                    Ok(offer) => this.workflow.review.load_offer(offer),
                    Err(error) => this.workflow.review.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn leave_unavailable_review(&mut self) {
        if self.overlay == Some(Overlay::AutomationReview) {
            self.overlay = Some(Overlay::Automation);
            self.focus_workflow_menu();
        }
    }

    pub(super) fn restore_reviewed_voices(&mut self) -> bool {
        if self.voice_ui.dirty {
            return false;
        }
        if let (Some(job), Some(draft)) = (&mut self.job, &self.workflow.state.voice_draft)
            && job.version == draft.job_version
            && matches!(job.stage, Stage::Draft | Stage::Failed)
            && job.settings != draft.settings
        {
            job.settings.clone_from(&draft.settings);
            self.voice_ui.dirty = true;
            return true;
        }
        false
    }

    fn apply_reviewed_choices(&mut self, cx: &mut Context<Self>) {
        let picker = &mut self.workflow.review;
        let (Some(job), Some(client), Some(offer), Some(request)) = (
            self.job.as_ref(),
            self.client.clone(),
            picker.offer.as_ref(),
            picker.target.map(|target| target.request),
        ) else {
            return;
        };
        let selected = picker.selected();
        if selected.is_empty() || picker.applying {
            return;
        }
        let labels = selected
            .iter()
            .map(|choice| offer.rows[choice.row].label.as_str())
            .take(3)
            .collect::<Vec<_>>()
            .join("、");
        let feedback = format!(
            "已应用 {} 项建议 · {}{}",
            selected.len(),
            labels,
            if selected.len() > 3 { "等" } else { "" }
        );
        let command = AutomationApplyReview {
            id: picker.id,
            request,
            revision: offer.revision.clone(),
            selected,
        };
        let token = picker.id;
        let job_id = job.id;
        picker.applying = true;
        picker.error = None;
        Self::request(
            cx,
            move || client.apply_workflow_review(job_id, &command),
            move |this, result, cx| {
                if this.workflow.job_id != Some(job_id) || this.workflow.review.id != token {
                    return;
                }
                this.workflow.review.applying = false;
                match result {
                    Ok(state) => {
                        this.workflow.draft_revision = this.workflow.draft_revision.wrapping_add(1);
                        this.workflow.state = state;
                        if this.overlay == Some(Overlay::AutomationReview) {
                            this.workflow.plan.feedback = Some(feedback);
                            this.workflow.plan.scroll = Default::default();
                            if request.kind == AutomationReviewKind::Voices {
                                this.restore_reviewed_voices();
                                this.workflow.plan.editing_voices = true;
                                this.workflow.review = Default::default();
                                this.return_from_reading(cx);
                            } else {
                                this.return_to_plan(cx);
                            }
                        }
                    }
                    Err(error) => this.workflow.review.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn open_review_editor(&mut self, kind: AutomationReviewKind, cx: &mut Context<Self>) {
        match kind {
            AutomationReviewKind::Voices => {
                self.voice_ui.stop_avatar_prefetch();
                self.clear_voice_import_feedback();
                self.workflow.plan.editing_voices = true;
                self.overlay = Some(Overlay::ReadingSettings);
                self.focus_after_render = Some("overlay-close");
            }
            AutomationReviewKind::Input => self.open_workflow_draft(cx),
        }
        cx.notify();
    }

    pub(crate) fn saving_workflow_review(&self) -> bool {
        self.workflow.review.applying
    }

    pub(crate) fn automation_review_panel(
        &mut self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let picker = &self.workflow.review;
        let mode = picker.target.map(|target| target.request.kind);
        let frame = div().flex().flex_col().flex_1().min_h_0().gap(px(10.));
        if picker.loading {
            let message = match mode {
                Some(AutomationReviewKind::Voices) => "正在核对角色台词和可用音色…",
                _ => "正在核对文稿与录入目录…",
            };
            return frame
                .items_center()
                .justify_center()
                .child(caption(message, palette.muted));
        }
        let Some(offer) = picker.offer.as_ref() else {
            return frame
                .children(
                    picker
                        .error
                        .clone()
                        .map(|message| caption(message, palette.error)),
                )
                .child(self.control(
                    "review-retry",
                    "重新查看",
                    Tone::Secondary,
                    true,
                    palette,
                    cx,
                    |this, _, cx| this.load_workflow_review(cx),
                ));
        };
        if !offer.has_candidates() {
            let kind = offer.kind;
            let message = offer
                .message
                .clone()
                .unwrap_or_else(|| "没有可推荐的改动，当前设置会保留。".into());
            let model = offer.model_required;
            let mut details = frame
                .items_center()
                .justify_center()
                .child(title("暂无建议", 17.))
                .child(caption(message, palette.muted).max_w(px(380.)));
            if model {
                details = details.child(self.control(
                    "review-model",
                    "查看判定模型",
                    Tone::Quiet,
                    true,
                    palette,
                    cx,
                    |this, window, cx| this.open_extension_settings(window, cx),
                ));
            }
            return details.child(self.control(
                "review-open-editor",
                if kind == AutomationReviewKind::Voices {
                    "朗读设置"
                } else {
                    "编辑录入"
                },
                Tone::Secondary,
                true,
                palette,
                cx,
                move |this, _, cx| this.open_review_editor(kind, cx),
            ));
        }
        let total = offer.rows.len();
        let selected = picker.selected().len();
        let available = picker
            .rows
            .iter()
            .filter(|row| row.option.is_some())
            .count();
        let all = available > 0 && selected == available;
        let error = picker.error.clone();
        let message = offer.message.clone();
        let applying = picker.applying;
        let entity = cx.entity();
        let list = uniform_list("workflow-review-rows", total, move |range, _, app| {
            entity.update(app, |this, cx| {
                range
                    .map(|index| this.workflow_review_row(index, palette, cx))
                    .collect::<Vec<_>>()
            })
        })
        .w_full()
        .min_h_0()
        .flex_1();
        let options = self.workflow_review_options(palette, cx);
        let toggle = self
            .control(
                "review-toggle-all",
                if all {
                    "取消全选"
                } else {
                    "全选已有候选"
                },
                Tone::Quiet,
                available > 0 && !applying,
                palette,
                cx,
                move |this, _, cx| {
                    let picker = &mut this.workflow.review;
                    for row in &mut picker.rows {
                        row.explicit = false;
                        row.checked = !all && row.option.is_some();
                    }
                    picker.amend();
                    cx.notify();
                },
            )
            .h(px(27.));
        let footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .flex_none()
            .children(mode.map(|kind| {
                self.control(
                    "review-open-editor",
                    if kind == AutomationReviewKind::Voices {
                        "朗读设置"
                    } else {
                        "编辑录入"
                    },
                    Tone::Quiet,
                    !applying,
                    palette,
                    cx,
                    move |this, _, cx| this.open_review_editor(kind, cx),
                )
            }))
            .child(self.control(
                "review-apply",
                if applying {
                    "正在应用…"
                } else {
                    "应用所选"
                },
                Tone::Primary,
                selected > 0 && !applying,
                palette,
                cx,
                |this, _, cx| this.apply_reviewed_choices(cx),
            ));
        frame
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_none()
                    .child(
                        title(
                            if mode == Some(AutomationReviewKind::Voices) {
                                "角色音色"
                            } else {
                                "录入配置"
                            },
                            14.,
                        )
                        .flex_1(),
                    )
                    .child(caption(format!("已选 {selected} 项"), palette.muted))
                    .child(toggle),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(10.))
                    .child(list)
                    .children(options),
            )
            .children(message.map(|message| caption(message, palette.warning).flex_none()))
            .children(error.map(|error| {
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(caption(error, palette.error).flex_1())
                    .child(self.control(
                        "review-refresh",
                        "刷新建议",
                        Tone::Quiet,
                        !applying,
                        palette,
                        cx,
                        |this, _, cx| this.load_workflow_review(cx),
                    ))
            }))
            .child(footer)
    }

    fn workflow_review_voice(
        &mut self,
        voice: &Voice,
        avatar_size: f32,
        selected: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let name = voice.name.strip_prefix("英语-").unwrap_or(&voice.name);
        let gender = match voice.gender {
            Some(VoiceRole::Male) => "男声",
            Some(VoiceRole::Female) => "女声",
            None => "性别未标注",
        };
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(8.))
            .child(self.voice_face(voice, None, avatar_size, palette, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(if selected {
                                palette.selected_text
                            } else {
                                palette.ink
                            })
                            .truncate()
                            .child(name.to_owned()),
                    )
                    .child(caption(gender, palette.muted)),
            )
    }

    fn workflow_review_row(
        &mut self,
        index: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let picker = &self.workflow.review;
        let Some(offer) = picker.offer.as_ref() else {
            return div().h(px(54.));
        };
        let row = &offer.rows[index];
        let selected = picker.rows[index];
        let focus = picker.focused == Some(index);
        let available = !row.candidates.is_empty();
        let name = row.label.clone();
        let current = row.current.clone();
        let candidate = selected
            .option
            .and_then(|option| row.candidates.get(option));
        let confirming = offer.kind == AutomationReviewKind::Input
            && candidate.is_some_and(|c| current.as_ref() == Some(&c.label));
        let voice = candidate
            .and_then(|item| offer.voices.get(item.voice_id.as_deref()?))
            .cloned();
        let value = candidate.map_or_else(
            || {
                if available {
                    "选择候选".into()
                } else {
                    "去朗读设置".into()
                }
            },
            |item| item.label.clone(),
        );
        let enabled = !picker.applying;
        let choice = if let Some(voice) = &voice {
            self.workflow_review_voice(voice, 25., selected.checked, palette, cx)
        } else {
            caption(
                value,
                if selected.checked {
                    palette.selected_text
                } else {
                    palette.muted
                },
            )
            .truncate()
        };
        let mark = div()
            .size(px(19.))
            .flex_none()
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(if selected.checked {
                palette.action
            } else {
                palette.outline
            })
            .when(selected.checked, |mark| {
                mark.bg(palette.action)
                    .child(icon(Icon::Check, palette.on_action, 13.))
            });
        let check = self
            .control(
                &format!("review-check-{index}"),
                mark,
                Tone::Quiet,
                enabled && available,
                palette,
                cx,
                move |this, _, cx| {
                    let picker = &mut this.workflow.review;
                    let Some(row) = picker.rows.get_mut(index) else {
                        return;
                    };
                    if row.option.is_some() {
                        row.checked = !row.checked;
                        row.explicit = true;
                        picker.amend();
                    } else {
                        picker.focused = Some(index);
                        picker.options_scroll = ScrollHandle::new();
                    }
                    cx.notify();
                },
            )
            .aria_label("切换是否采用该项")
            .w(px(33.))
            .h(px(43.))
            .px_0()
            .flex_none();
        let content = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().child(name))
                    .children(current.map(|value| {
                        let hint = if confirming {
                            "确认计划中的识别结果".into()
                        } else {
                            format!("当前 {value}")
                        };
                        caption(hint, palette.muted).truncate()
                    })),
            )
            .child(choice.max_w(px(185.)))
            .children(available.then(|| icon(Icon::ChevronRight, palette.muted, 13.)));
        div()
            .flex()
            .items_center()
            .w_full()
            .h(px(54.))
            .gap(px(3.))
            .border_b_1()
            .border_color(palette.border)
            .child(check)
            .child(
                self.selectable_control(
                    &format!("review-row-{index}"),
                    content,
                    focus,
                    enabled && available,
                    palette,
                    cx,
                    move |this, _, cx| {
                        let picker = &mut this.workflow.review;
                        picker.focused = if picker.focused == Some(index) {
                            None
                        } else {
                            Some(index)
                        };
                        picker.options_scroll = ScrollHandle::new();
                        cx.notify();
                    },
                )
                .flex_1()
                .min_w_0()
                .h(px(45.)),
            )
    }

    fn workflow_review_options(&mut self, palette: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let picker = &self.workflow.review;
        let index = picker.focused?;
        let offer = picker.offer.as_ref()?;
        let row = offer.rows.get(index)?;
        let heading = row.label.clone();
        let candidates = row
            .candidates
            .iter()
            .map(|item| {
                let voice = item.voice_id.as_ref().and_then(|id| offer.voices.get(id));
                (item.label.clone(), voice.cloned())
            })
            .collect::<Vec<_>>();
        let current = picker.rows.get(index)?.option;
        let enabled = !picker.applying;
        let scroll = picker.options_scroll.clone();
        let choices: Vec<_> = candidates
            .into_iter()
            .enumerate()
            .map(|(choice, (label, voice))| {
                let selected = current == Some(choice);
                let content = match voice {
                    Some(voice) => self.workflow_review_voice(&voice, 32., selected, palette, cx),
                    None => div().child(label),
                };
                self.selectable_control(
                    &format!("review-option-{index}-{choice}"),
                    content.w_full().min_w_0(),
                    selected,
                    enabled,
                    palette,
                    cx,
                    move |this, _, cx| {
                        let picker = &mut this.workflow.review;
                        let Some(slot) = picker.rows.get_mut(index) else {
                            return;
                        };
                        *slot = Selection {
                            option: Some(choice),
                            checked: true,
                            explicit: true,
                        };
                        picker.amend();
                        cx.notify();
                    },
                )
                .w_full()
                .min_h(px(42.))
                .flex_none()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .w(px(192.))
                .flex_none()
                .min_h_0()
                .gap(px(6.))
                .border_l_1()
                .border_color(palette.border)
                .pl(px(9.))
                .child(title(heading, 13.).flex_none().truncate())
                .child(
                    div()
                        .id("workflow-review-options")
                        .track_scroll(&scroll)
                        .overflow_y_scroll()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .children(choices),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{AutomationReviewCandidate, AutomationReviewRow};

    #[test]
    fn picker_only_opens_for_a_current_offer_with_candidates() {
        let request = AutomationReviewRequest {
            expected_version: 2,
            kind: AutomationReviewKind::Voices,
        };
        let target = ReviewTarget {
            job: Uuid::new_v4(),
            request,
            draft_revision: 0,
        };
        let mut picker = Picker {
            target: Some(target),
            loading: true,
            ..Picker::default()
        };
        assert!(!picker.can_open(target));
        let mut offer = AutomationReview {
            revision: "example".into(),
            kind: request.kind,
            rows: Vec::new(),
            model_required: false,
            voices: Default::default(),
            message: None,
        };
        picker.loading = false;
        picker.load_offer(offer.clone());
        assert!(!picker.can_open(target));
        offer.rows.push(AutomationReviewRow {
            label: "Emma".into(),
            current: None,
            recommended: None,
            candidates: vec![AutomationReviewCandidate {
                label: "Amanda".into(),
                voice_id: None,
            }],
        });
        picker.load_offer(offer);
        assert!(picker.can_open(target));
        assert_eq!(picker.focused, Some(0));
        assert!(!picker.can_open(ReviewTarget {
            draft_revision: 1,
            ..target
        }));
    }
}
