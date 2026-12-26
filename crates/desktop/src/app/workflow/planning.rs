//! 计划只在用户选择执行后提交，预检结果绑定请求快照。
use super::*;
use crate::components::{Icon, icon, segmented::Segmented, title, with_tip};
use crate::components::{
    document_mark,
    motion::{PageMotion, RevealFrame, ease_out, revealing},
};
use gpui::{FontWeight, Window};
use std::time::Instant;
mod decision;
mod details;
mod snapshot;
use decision::{Next, PlanSummary};
use wordtts_protocol::{
    AudioApproval, GenerationIntent, IssueKind, PendingSpeech, SpeechCheck, SpeechResolution,
    SubmissionPolicy, WorkflowPlan,
};

#[derive(Default)]
pub(super) struct PlanUi {
    pub(super) ready: Option<(AutomationRunRequest, std::rc::Rc<WorkflowPlan>)>,
    pub(super) goal: Option<AutomationGoal>,
    pub(super) policy: SubmissionPolicy,
    pub(super) input_suggestions: bool,
    pub(super) intent: GenerationIntent,
    rail: crate::components::segmented::SelectionMotion,
    segment_page: Option<usize>,
    page_motion: PageMotion,
    received: Option<Instant>,
    readout: details::Readout,
    pub(super) scroll: gpui::ScrollHandle,
    show_intents: bool,
    show_units: bool,
    show_voices: bool,
    pub(super) editing_voices: bool,
    loading: Option<Uuid>,
    conflict: Option<Box<wordtts_protocol::Job>>,
    pub(super) feedback: Option<String>,
    check: Option<(Uuid, Option<String>)>,
}

impl Desktop {
    pub(crate) fn begin_plan(&mut self, cx: &mut Context<Self>) {
        self.workflow.review = review::Picker::default();
        self.workflow.plan.editing_voices = false;
        self.workflow.plan.feedback = None;
        let goal = if self.review.entry_open {
            AutomationGoal::Platform
        } else {
            self.workflow
                .plan
                .goal
                .or_else(|| self.workflow.state.run.as_ref().map(|run| run.goal))
                .unwrap_or(AutomationGoal::Audio)
        };
        self.load_plan(goal, cx);
    }

    pub(crate) fn reload_workflow_plan(&mut self, cx: &mut Context<Self>) {
        let goal = self.workflow.plan.goal.unwrap_or(AutomationGoal::Audio);
        self.load_plan(goal, cx);
    }

    pub(super) fn load_plan(&mut self, goal: AutomationGoal, cx: &mut Context<Self>) {
        self.workflow.plan.invalidate();
        if self.workflow.plan.goal != Some(goal) {
            self.workflow.plan.scroll = Default::default();
            self.workflow.plan.show_units = false;
            self.workflow.plan.feedback = None;
        }
        if goal == AutomationGoal::Audio && self.workflow.plan.input_suggestions {
            self.workflow.plan.input_suggestions = false;
            self.workflow.review = Default::default();
        }
        self.workflow.plan.goal = Some(goal);
        if self.workflow.active() || self.workflow.pending() || self.workflow.command {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        let token = Uuid::new_v4();
        let request = AutomationRunRequest {
            id: token,
            goal,
            submission: SubmissionPolicy::ReviewFirst,
            plan_id: None,
            adopt_generation: (job.stage == Stage::Generating).then_some(job.generation),
            generation: GenerateRequest {
                expected_version: job.version,
                settings: job.settings.clone(),
                intent: self.workflow.plan.intent,
                segments: job
                    .manuscript
                    .segments
                    .iter()
                    .map(|s| SegmentEdit {
                        id: s.id,
                        included: s.included,
                    })
                    .collect(),
            },
        };
        self.workflow.plan.loading = Some(token);
        self.workflow.error = None;
        let query = request.clone();
        Self::request(
            cx,
            move || {
                let state = client.workflow(id)?;
                let plan = state
                    .actions
                    .contains(&wordtts_protocol::WorkflowAction::Plan)
                    .then(|| client.workflow_plan(id, &query));
                // 预检失败时才回读整份文稿，区分版本变化和普通请求失败。
                let updated = if plan.as_ref().is_some_and(|p| p.is_err()) {
                    client
                        .job(id)
                        .ok()
                        .filter(|j| j.archived || j.version > query.generation.expected_version)
                } else {
                    None
                };
                Ok((state, plan, updated))
            },
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) || this.workflow.plan.loading != Some(token) {
                    return;
                }
                this.workflow.plan.loading = None;
                match result {
                    Ok((state, plan, updated)) => {
                        if state.seq < this.workflow.state.seq
                            || this.workflow.pending()
                            || this.workflow.command
                            || this.workflow.plan.goal != Some(goal)
                        {
                            this.workflow.error = Some("任务状态已变更，请刷新计划".into());
                            cx.notify();
                            return;
                        }
                        if this.workflow.state.draft_revision != state.draft_revision {
                            this.workflow.review = Default::default();
                        }
                        this.workflow.state = state;
                        this.workflow.connection_error = None;
                        if let Some(latest) = updated {
                            this.receive_newer_job(latest, cx);
                            return;
                        }
                        if !this.workflow.active() && this.restore_reviewed_voices() {
                            this.load_plan(goal, cx);
                            return;
                        }
                        let Some(plan) = plan else {
                            if this.workflow.active() {
                                this.observe_workflow(Duration::ZERO, cx);
                            } else if !this
                                .workflow
                                .state
                                .actions
                                .contains(&wordtts_protocol::WorkflowAction::CheckSpeech)
                            {
                                this.workflow.error = Some("录入状态已变化，请核对录入进度".into());
                                this.refresh_system_input(cx);
                            }
                            cx.notify();
                            return;
                        };
                        match plan {
                            Ok(plan)
                                if plan.goal == goal
                                    && plan.draft_revision
                                        == this.workflow.state.draft_revision
                                    && request.generation.expected_version == plan.job_version
                                    && this.request_is_current(&request) =>
                            {
                                let job = this.job.as_ref().unwrap();
                                this.workflow.plan.readout = details::Readout::new(&plan, job);
                                this.workflow.plan.received = Some(Instant::now());
                                this.workflow.plan.ready = Some((request, std::rc::Rc::new(plan)));
                            }
                            Ok(_) => this.workflow.error = Some("任务已变更，请刷新计划".into()),
                            Err(error) => this.workflow.error = Some(error.to_string()),
                        }
                    }
                    Err(error) => this.workflow.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn speech_resolution(
        &mut self,
        operation_id: Uuid,
        resolution: SpeechResolution,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), Some(id)) = (self.client.clone(), self.workflow.job_id) else {
            return;
        };
        let lookup = matches!(resolution, SpeechResolution::Lookup);
        let revision = self.workflow.revision;
        self.workflow.command = true;
        self.workflow.error = None;
        Self::request(
            cx,
            move || {
                client.speech_check(
                    id,
                    &SpeechCheck {
                        operation_id,
                        resolution,
                    },
                )
            },
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) || this.workflow.revision != revision {
                    return;
                }
                this.workflow.command = false;
                match result {
                    Ok(candidate) if lookup => {
                        this.workflow.plan.check = Some((operation_id, candidate))
                    }
                    Ok(_) => {
                        this.workflow.plan.check = None;
                        this.load_plan(
                            this.workflow.plan.goal.unwrap_or(AutomationGoal::Audio),
                            cx,
                        );
                    }
                    Err(error) => this.workflow.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn pending_panel(
        &mut self,
        work: PendingSpeech,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let op = work.operation_id;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(title("请核对讯飞作品", 18.))
            .child(caption(
                format!("{} · {} 段", work.name, work.segments.len()),
                p.ink,
            ))
            .child(caption(
                "生成请求可能已送达，已暂停新提交。请在原账号核对作品名称和内容。",
                p.warning,
            ))
            .child(self.control(
                "speech-find",
                "打开讯飞并查询原作品",
                Tone::Secondary,
                true,
                p,
                cx,
                move |this, _, cx| this.speech_resolution(op, SpeechResolution::Lookup, cx),
            ));
        if let Some((id, found)) = self.workflow.plan.check.clone()
            && id == op
        {
            body = match found {
                Some(works_id) => body
                    .child(caption(
                        format!("候选编号 {works_id} · 请核对原作品内容"),
                        p.ink,
                    ))
                    .child(self.control(
                        "speech-link",
                        "已核对一致，关联原作品",
                        Tone::Primary,
                        true,
                        p,
                        cx,
                        move |this, _, cx| {
                            this.speech_resolution(
                                op,
                                SpeechResolution::ConfirmMatch {
                                    works_id: works_id.clone(),
                                },
                                cx,
                            )
                        },
                    )),
                None => body
                    .child(caption(
                        "本次查询未找到记录。仅在讯飞确认未保存时解锁，重新生成可能计费。",
                        p.warning,
                    ))
                    .child(self.control(
                        "speech-unlock",
                        "我已确认原作品未提交",
                        Tone::Secondary,
                        true,
                        p,
                        cx,
                        move |this, _, cx| {
                            this.speech_resolution(
                                op,
                                SpeechResolution::ConfirmAbsent {
                                    checked_name: work.name.clone(),
                                },
                                cx,
                            )
                        },
                    )),
            };
        }
        body.child(self.control(
            "speech-later",
            "稍后核对",
            Tone::Quiet,
            true,
            p,
            cx,
            |this, window, cx| this.dismiss_overlay(window, cx),
        ))
    }
}

impl Desktop {
    pub(crate) fn move_plan_view(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let plan = &mut self.workflow.plan;
        if let Some(page) = plan.segment_page {
            let count = plan
                .ready
                .as_ref()
                .map_or(0, |(_, p)| p.scheduled.len() + p.retained.len());
            plan.segment_page = match key {
                "escape" => None,
                "pageup" | "left" => Some(page.saturating_sub(1)),
                "pagedown" | "right" => {
                    Some((page + 1).min(count.saturating_sub(1) / details::PAGE_SIZE))
                }
                _ => return false,
            };
        } else {
            let scroll = &plan.scroll;
            let height = scroll.bounds().size.height;
            let bottom = -scroll.max_offset().y;
            let y = scroll.offset().y;
            let next = match key {
                "pageup" => y + height * 0.8,
                "pagedown" => y - height * 0.8,
                "up" => y + px(40.),
                "down" => y - px(40.),
                "home" => px(0.),
                "end" => bottom,
                _ => return false,
            };
            scroll.set_offset(gpui::point(px(0.), next.clamp(bottom, px(0.))));
        }
        cx.notify();
        true
    }

    fn plan_heading(&mut self, goal: AutomationGoal, p: Palette, cx: &mut Context<Self>) -> Div {
        let refresh = self
            .control(
                "plan-refresh",
                icon(Icon::Reset, p.muted, 15.),
                Tone::Quiet,
                self.workflow.plan.loading.is_none()
                    && !self.workflow.pending()
                    && !self.workflow.command,
                p,
                cx,
                move |this, _, cx| this.load_plan(goal, cx),
            )
            .size(px(28.))
            .px_0()
            .rounded_full();
        let close = self
            .control(
                "plan-close",
                icon(Icon::Close, p.muted, 15.),
                Tone::Quiet,
                true,
                p,
                cx,
                |this, window, cx| this.close_overlay_panel(window, cx),
            )
            .size(px(28.))
            .px_0()
            .rounded_full();
        let mut heading = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(12.))
            .pb(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .child(document_mark::mark(p.selected_text, 19.))
                    .child(title("智能执行计划", 19.).pl(px(4.)).flex_1())
                    .child(with_tip(refresh, "刷新计划", p))
                    .child(with_tip(close, "关闭执行计划", p)),
            );
        if self.document_entry_kind().is_some() {
            let rail = Segmented::new(
                if goal == AutomationGoal::Platform {
                    "plan-platform"
                } else {
                    "plan-audio"
                },
                self.workflow.plan.rail.clone(),
                p,
                !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            );
            let mut bar = rail.track();
            for (id, label, target) in [
                ("plan-audio", "只生成音频", AutomationGoal::Audio),
                ("plan-platform", "生成并录入乐学", AutomationGoal::Platform),
            ] {
                let tab = self
                    .control(
                        id,
                        label,
                        rail.tone(id),
                        !self.workflow.command,
                        p,
                        cx,
                        move |this, _, cx| {
                            if goal != target {
                                this.load_plan(target, cx);
                            }
                        },
                    )
                    .flex_1();
                bar = bar.child(rail.item(id, tab).h(px(30.)));
            }
            heading = heading.child(bar);
        }
        heading
    }

    fn plan_voices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_plan_voice_edit();
        if self
            .job
            .as_ref()
            .is_some_and(|j| matches!(j.stage, Stage::Ready | Stage::Accepted))
            && self.adjustments.is_none()
        {
            self.adjust(window, cx);
        } else {
            self.present(Overlay::ReadingSettings, window, cx);
        }
    }

    pub(crate) fn edit_docked_input(&mut self, cx: &mut Context<Self>) {
        if self.workflow.plan.goal != Some(AutomationGoal::Platform) {
            self.overlay = None;
            self.load_plan(AutomationGoal::Platform, cx);
        } else if self.workflow.plan.ready.is_some() {
            self.configure_plan(cx);
        }
    }

    fn configure_plan(&mut self, cx: &mut Context<Self>) {
        self.workflow.plan.feedback = None;
        self.open_workflow_draft(cx);
    }

    pub(super) fn plan_panel(
        &mut self,
        p: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let goal = self.workflow.plan.goal.unwrap_or(AutomationGoal::Audio);
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .px(px(19.))
            .pt(px(17.))
            .pb(px(18.))
            .child(self.plan_heading(goal, p, cx));
        if self.busy == Some("正在保存音色") {
            return panel.child(caption("正在保存音色…", p.muted).pt(px(14.)));
        }
        if self.workflow.command {
            return panel.child(caption("正在确认执行范围…", p.muted).pt(px(14.)));
        }
        if self.workflow.pending() {
            return panel.child(
                div()
                    .id("plan-pending-edits")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(self.pending_choices(p, cx)),
            );
        }
        if self.workflow.plan.conflict.is_some() {
            return panel.child(self.plan_conflict(p, cx));
        }
        let Some(plan) = self.workflow.plan.ready.as_ref().map(|(_, p)| p.clone()) else {
            let message = if self.workflow.plan.loading.is_some() {
                caption("正在核对文稿和已有音频…", p.muted)
            } else {
                caption(
                    self.workflow
                        .error
                        .clone()
                        .unwrap_or_else(|| "计划已失效，请刷新。".into()),
                    p.error,
                )
            };
            return panel.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.))
                    .pt(px(28.))
                    .child(message)
                    .children(
                        (self.workflow.plan.loading.is_none() && !self.workflow.active()).then(
                            || {
                                let entry =
                                    matches!(self.visible_stage(), Stage::Ready | Stage::Accepted);
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(self.control(
                                        "plan-retry",
                                        "重试",
                                        Tone::Quiet,
                                        true,
                                        p,
                                        cx,
                                        move |this, _, cx| this.load_plan(goal, cx),
                                    ))
                                    .children((!entry || self.entry_available()).then(|| {
                                        self.control(
                                            "plan-manual",
                                            if entry {
                                                "手动录入"
                                            } else {
                                                "手动配音"
                                            },
                                            Tone::Secondary,
                                            self.busy.is_none(),
                                            p,
                                            cx,
                                            move |this, window, cx| {
                                                this.workflow.plan = Default::default();
                                                this.workflow.error = None;
                                                this.undock_plan();
                                                this.overlay = None;
                                                if entry {
                                                    this.show_system_input(cx);
                                                } else {
                                                    this.present(
                                                        Overlay::ReadingSettings,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            },
                                        )
                                    }))
                            },
                        ),
                    ),
            );
        };
        let animate = !self.appearance.reduced_motion
            && !cx.reduce_motion()
            && !self.keyboard_focus
            && window.is_window_active();
        let now = Instant::now();
        let page = self.workflow.plan.segment_page;
        let order = page.map_or(0, |i| i.saturating_add(1));
        let frame = self.workflow.plan.page_motion.sample(
            "segments",
            order as u64,
            order.min(255) as u8,
            animate,
            now,
        );
        if frame.moving {
            window.request_animation_frame();
        }
        let slide = |body: Div| {
            crate::components::motion::translated(
                body.opacity(frame.opacity),
                gpui::point(px(frame.offset), px(0.)),
            )
        };
        if let Some(page) = page {
            return panel.child(slide(self.segment_details(&plan, page, p, cx)));
        }
        let elapsed = self
            .workflow
            .plan
            .received
            .filter(|_| animate)
            .map_or(1., |start| {
                now.saturating_duration_since(start).as_secs_f32()
            });
        if elapsed < 0.24 {
            window.request_animation_frame();
        }
        let enter = |content: Div, delay: f32| {
            let progress = ease_out((elapsed - delay) / 0.18);
            revealing(
                content,
                RevealFrame {
                    progress: 0.68 + 0.32 * progress,
                },
                14.,
            )
        };
        let job = self.job.as_ref().unwrap();
        let stage = job.stage;
        let summary = PlanSummary::new(
            &plan,
            stage,
            job.approval,
            self.workflow.plan.policy,
            self.reading_changed(),
        );
        let mut content = div().flex().flex_col().pb(px(8.));
        if let Some(message) = &self.workflow.plan.feedback {
            content = content.child(caption(message.clone(), p.success).pb(px(8.)));
        }
        if let Some(error) = self
            .workflow
            .error
            .as_ref()
            .or(self.workflow.connection_error.as_ref())
        {
            content = content.child(caption(error.clone(), p.error).pb(px(8.)));
        } else if goal == AutomationGoal::Platform
            && let Some(reason) = self.input_failure_detail()
        {
            content = content.child(caption(format!("录入详情 · {reason}"), p.error).pb(px(8.)));
        } else if let Some(run) = self.current_workflow_run().filter(|r| {
            r.goal == goal
                && matches!(
                    r.status,
                    AutomationStatus::Waiting | AutomationStatus::Stopped
                )
                && !matches!(
                    r.blocker,
                    Some(
                        wordtts_protocol::AutomationBlocker::Resource
                            | wordtts_protocol::AutomationBlocker::AudioReview
                            | wordtts_protocol::AutomationBlocker::Input
                            | wordtts_protocol::AutomationBlocker::Voices
                    )
                )
        }) {
            let message = run
                .message
                .clone()
                .unwrap_or_else(|| "已停止，请核对剩余工作后继续。".into());
            content = content.child(caption(message, p.warning).pb(px(8.)));
        } else if let Some(error) = self
            .current_workflow_run()
            .filter(|r| r.status == AutomationStatus::Failed)
            .and_then(|r| r.message.clone())
            .or_else(|| {
                self.job
                    .as_ref()
                    .filter(|j| j.stage == Stage::Failed && !j.generation_stopped)
                    .and_then(|j| j.error.clone())
            })
        {
            content = content.child(caption(format!("上次执行失败 · {error}"), p.error).pb(px(8.)));
        }
        content = content.child(enter(self.plan_audio_details(&plan, stage, p, cx), 0.));
        if matches!(stage, Stage::Draft | Stage::Failed)
            || !plan.scheduled.is_empty()
            || summary.next == Next::Voices
        {
            content = content.child(enter(self.plan_voice_details(stage, p, cx), 0.03));
        }
        if goal == AutomationGoal::Platform {
            content = content.child(enter(self.plan_input_details(&plan, &summary, p, cx), 0.06));
        }
        let list = div()
            .id(if goal == AutomationGoal::Audio {
                "plan-audio-content"
            } else {
                "plan-platform-content"
            })
            .track_scroll(&self.workflow.plan.scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(content.flex_none());
        panel
            .child(slide(
                div().flex().flex_col().flex_1().min_h_0().child(list),
            ))
            .child(self.plan_footer(&plan, summary, p, cx))
    }

    fn plan_footer(
        &mut self,
        plan: &WorkflowPlan,
        summary: PlanSummary,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut footer = div()
            .flex_none()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(p.border)
            .pt(px(13.))
            .gap(px(9.));
        if let Some(run) = self.current_workflow_run().filter(|run| {
            run.goal == plan.goal
                && run.status == AutomationStatus::Waiting
                && run.blocker == Some(wordtts_protocol::AutomationBlocker::Resource)
                && summary.next == Next::Start
        }) {
            let message = run.message.as_deref().unwrap_or("请稍后继续生成");
            footer = footer.child(caption(
                format!(
                    "{message} · 已有 {} 段，待处理 {} 段",
                    plan.retained.len(),
                    plan.scheduled.len()
                ),
                p.warning,
            ));
        }
        if summary.can_skip {
            let auto = self.workflow.plan.policy == SubmissionPolicy::SubmitVerifiedPlan;
            let check = div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(5.))
                .border_1()
                .border_color(if auto { p.action } else { p.outline })
                .when(auto, |d| {
                    d.bg(p.action).child(icon(Icon::Check, p.on_action, 12.))
                });
            let label = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(check)
                .child(format!("跳过试听，核验后自动提交 {} 份", summary.pending));
            footer = footer.child(
                self.control(
                    "plan-policy",
                    label,
                    Tone::Neutral,
                    true,
                    p,
                    cx,
                    move |this, _, _| {
                        this.workflow.plan.policy = if auto {
                            SubmissionPolicy::ReviewFirst
                        } else {
                            SubmissionPolicy::SubmitVerifiedPlan
                        };
                    },
                )
                .justify_start()
                .h(px(28.))
                .px_0(),
            );
        }
        let next = summary.next;
        let enabled = self.can_resume_workflow();
        let primary = self
            .control(
                "plan-start",
                summary.label,
                Tone::Primary,
                enabled,
                p,
                cx,
                move |this, window, cx| match next {
                    Next::Voices => this.plan_voices(window, cx),
                    Next::Configure => this.configure_plan(cx),
                    Next::Back => this.close_overlay_panel(window, cx),
                    Next::Done => {
                        this.undock_plan();
                        this.overlay = None;
                        this.review.entry_open = true;
                        this.refresh_system_input(cx);
                    }
                    Next::Keep => this.discard_reading_adjustments(cx),
                    Next::Start => this.execute_plan(cx),
                    Next::Confirm => this.confirm_workflow_audio(cx),
                    Next::Export => {
                        if !this.plan_docked() {
                            this.dismiss_overlay(window, cx);
                        }
                        this.choose_export(window, cx);
                    }
                },
            )
            .h(px(40.))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .flex_1();
        let mut actions = div().flex().items_center().gap(px(8.));
        if next == Next::Keep {
            let recordings = !plan.recordings.is_empty();
            let goal = plan.goal;
            actions = actions.child(self.control(
                "plan-check-replacement",
                if recordings {
                    "查看替换范围"
                } else {
                    "查看重做范围"
                },
                Tone::Secondary,
                enabled,
                p,
                cx,
                move |this, _, cx| {
                    this.workflow.plan.intent = if recordings {
                        GenerationIntent::ReplaceRecordings
                    } else {
                        GenerationIntent::RegenerateAll
                    };
                    this.load_plan(goal, cx);
                },
            ));
        }
        if matches!(next, Next::Confirm | Next::Export) {
            let playing = self.player.as_ref().is_some_and(|player| player.playing());
            let listen = self
                .control(
                    "plan-listen",
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(icon(
                            if playing { Icon::Pause } else { Icon::Play },
                            p.ink,
                            13.,
                        ))
                        .child(if playing { "暂停" } else { "试听" }),
                    Tone::Secondary,
                    enabled,
                    p,
                    cx,
                    |this, window, cx| {
                        if !this.plan_docked() {
                            this.dismiss_overlay(window, cx);
                        }
                        if this.review.model.is_some() {
                            this.open_audio_review(cx);
                        }
                        this.play(cx);
                    },
                )
                .rounded_full()
                .h(px(40.));
            actions = actions.child(listen);
        }
        let hint = if plan.blocked() {
            let message = if summary.hint.chars().count() > 96 {
                format!("{}…", summary.hint.chars().take(95).collect::<String>())
            } else {
                summary.hint.clone()
            };
            let hint = caption(message, p.warning)
                .font_weight(FontWeight::MEDIUM)
                .px(px(10.))
                .py(px(6.))
                .bg(p.warning_fill)
                .rounded(px(8.))
                .id("plan-warning");
            with_tip(hint, summary.hint, p).into_any_element()
        } else {
            caption(summary.hint, p.muted).into_any_element()
        };
        footer.child(hint).child(actions.child(primary))
    }
}
