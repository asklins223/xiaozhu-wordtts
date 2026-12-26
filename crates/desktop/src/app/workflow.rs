use std::time::Duration;

use gpui::{
    AppContext, Context, Div, Entity, MouseButton, MouseMoveEvent, Stateful, div, prelude::*, px,
};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationDraftRequest, AutomationGoal, AutomationPhase, AutomationRunRequest, AutomationState,
    AutomationStatus, AutomationVoiceChoiceRequest, EntryKind, GenerateRequest, PaperChoice,
    SegmentEdit, Stage, SystemInputConfig,
};

use crate::components::material::{Surface, surface};
use crate::components::workflow_orb::{DIAMETER, OrbStyle, WorkflowOrb};
use crate::components::{Palette, Tone, caption};
use crate::{Desktop, Overlay};

mod draft;
mod outbox;
mod panel;
mod planning;
mod review;
mod status;
mod welcome;
use outbox::{Choice, Queue};
use welcome::Welcome;

#[derive(Default)]
pub(crate) struct WorkflowUi {
    job_id: Option<Uuid>,
    revision: u64,
    pub(crate) state: AutomationState,
    plan: planning::PlanUi,
    pub(crate) original_selection: Option<Vec<bool>>,
    connection_error: Option<String>,
    writing: bool,
    queued_write: bool,
    conflicts: std::collections::HashMap<Uuid, (AutomationState, draft::Differences)>,
    failed_choices: std::collections::HashSet<Uuid>,
    observing: bool,
    command: bool,
    saving: bool,
    draft_revision: u64,
    choices: Queue,
    recovered: bool,
    error: Option<String>,
    pub(crate) show_input_draft: bool,
    review: review::Picker,
    orb: Option<Entity<WorkflowOrb>>,
    orb_hovered: bool,
    welcome: Welcome,
}

impl WorkflowUi {
    pub(crate) fn input_draft_for_editor(&self) -> Option<&SystemInputConfig> {
        // 首次进入时显示计划里的识别结果，保留真实草稿作为保存和冲突合并的基准。
        if self.show_input_draft
            && let Some((_, plan)) = &self.plan.ready
            && plan.draft_revision == self.state.draft_revision
            && plan.config.is_some()
        {
            return plan.config.as_ref();
        }
        self.state.draft.as_ref()
    }

    pub(crate) fn set_plan_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(crate) fn reset_plan(&mut self) {
        self.plan = Default::default();
    }
    fn pending(&self) -> bool {
        self.choices
            .iter()
            .any(|(job, _)| Some(*job) == self.job_id)
    }

    pub(crate) fn active(&self) -> bool {
        self.state
            .run
            .as_ref()
            .is_some_and(|run| run.status.is_active())
    }

    // 启动请求发出后、服务端返回运行状态前，仍可浏览，但不能再发起手动操作。
    pub(crate) fn allows_manual_changes(&self) -> bool {
        !self.command && !self.active()
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }
}

impl Desktop {
    pub(crate) fn open_workflow(&mut self, cx: &mut Context<Self>) {
        self.undock_plan();
        self.workflow.revision = self.workflow.revision.wrapping_add(1);
        self.workflow.job_id = self.job.as_ref().map(|job| job.id);
        self.workflow.state = AutomationState::default();
        self.workflow.plan = Default::default();
        self.workflow.connection_error = None;
        self.workflow.observing = false;
        self.workflow.command = false;
        self.workflow.error = None;
        self.workflow.show_input_draft = false;
        self.workflow.review = review::Picker::default();
        self.workflow.orb = None;
        self.workflow.orb_hovered = false;
        self.resume_workflow_outbox(cx);
        self.observe_workflow(Duration::ZERO, cx);
    }

    pub(crate) fn clear_workflow(&mut self) {
        self.undock_plan();
        self.workflow.revision = self.workflow.revision.wrapping_add(1);
        self.workflow.job_id = None;
        self.workflow.state = AutomationState::default();
        self.workflow.plan = Default::default();
        self.workflow.original_selection = None;
        self.workflow.connection_error = None;
        self.workflow.observing = false;
        self.workflow.command = false;
        self.workflow.error = None;
        self.workflow.show_input_draft = false;
        self.workflow.review = review::Picker::default();
        self.workflow.orb = None;
        self.workflow.orb_hovered = false;
    }

    pub(crate) fn resume_workflow_outbox(&mut self, cx: &mut Context<Self>) {
        if !self.workflow.recovered {
            self.workflow.recovered = true;
            Self::request(cx, outbox::load, |this, result, cx| {
                match result {
                    Ok(mut choices) => {
                        if !choices.is_empty() {
                            choices.append(&mut this.workflow.choices);
                            this.workflow.choices = choices;
                        }
                    }
                    Err(error) => {
                        this.workflow.error = Some(format!("无法恢复待保存的选择：{error}"));
                        cx.notify();
                        return;
                    }
                }
                this.apply_recovered_outbox(cx);
            });
            return;
        }
        self.apply_recovered_outbox(cx);
    }

    fn apply_recovered_outbox(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.workflow.job_id
            && let Some((config, revision)) =
                self.workflow
                    .choices
                    .iter()
                    .rev()
                    .find_map(|(job, action)| match action {
                        Choice::Input { request, .. } if *job == id => {
                            Some((request.config.clone(), request.expected_revision + 1))
                        }
                        _ => None,
                    })
        {
            self.workflow.state.draft = Some(config);
            self.workflow.state.draft_revision = revision;
        }
        self.flush_choices(cx);
    }

    pub(crate) fn workflow_message(&self) -> Option<String> {
        if let Some(error) = &self.workflow.error {
            return Some(error.clone());
        }
        if let Some(message) = &self.workflow.connection_error {
            return Some(message.clone());
        }
        let run = self.current_workflow_run()?;
        if run.status == AutomationStatus::Running && run.message.is_some() {
            return run.message.clone();
        }
        Some(
            match run.status {
                AutomationStatus::Running => match run.phase {
                    AutomationPhase::Preparing => "正在检查剩余工作",
                    AutomationPhase::Generating => "正在自动生成音频",
                    AutomationPhase::Input => "正在核对平台并继续录入",
                },
                AutomationStatus::Stopping => "正在停止并保存进度",
                AutomationStatus::Stopped => "已停止，可调整后自动继续",
                AutomationStatus::Waiting | AutomationStatus::Failed => return run.message.clone(),
                AutomationStatus::Completed => match run.goal {
                    AutomationGoal::Audio => "音频已就绪",
                    AutomationGoal::Platform => "平台录入已确认",
                },
            }
            .into(),
        )
    }

    pub(crate) fn can_resume_workflow(&self) -> bool {
        self.client.is_some()
            && self.busy.is_none()
            && !self.workflow.review.applying
            && !self.workflow.pending()
            && !self.workflow.command
            && self.showing_plan()
    }

    pub(crate) fn workflow_button(
        &mut self,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.job.as_ref().is_some_and(|job| job.archived) || self.audio_import_state.is_some() {
            self.workflow.orb = None;
            self.workflow.orb_hovered = false;
            return None;
        }
        let mood = self.workflow_mood();
        let enabled = enabled && self.client.is_some();
        let can_show_hint = enabled
            && self.overlay.is_none()
            && !self.plan_docked()
            && !self.workflow_welcome_visible();
        if !can_show_hint {
            self.workflow.orb_hovered = false;
        }
        let style = OrbStyle {
            mood,
            open: self.workflow_open(),
            reduced_motion: self.appearance.reduced_motion,
            greeting: self.workflow.welcome == Welcome::Showing,
            palette,
        };
        let orb = self
            .workflow
            .orb
            .get_or_insert_with(|| cx.new(|_| WorkflowOrb::new(style)))
            .clone();
        orb.update(cx, |orb, cx| orb.set_style(style, cx));
        let control = self
            .control(
                "automation-open",
                orb,
                Tone::Bare,
                enabled,
                palette,
                cx,
                |this, window, cx| {
                    this.workflow.orb_hovered = false;
                    this.dismiss_workflow_welcome(cx);
                    this.present(Overlay::Automation, window, cx);
                },
            )
            .size(px(DIAMETER))
            .px_0()
            .rounded_full()
            .relative()
            .aria_label("全流程控制")
            .aria_description(mood.label())
            .when(enabled, |control| {
                control.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if !hovered && let Some(orb) = &this.workflow.orb {
                        orb.update(cx, WorkflowOrb::rest);
                    }
                    let show = *hovered
                        && this.overlay.is_none()
                        && !this.plan_docked()
                        && !this.workflow_welcome_visible();
                    if this.workflow.orb_hovered != show {
                        this.workflow.orb_hovered = show;
                        cx.notify();
                    }
                }))
            })
            .when(self.workflow.orb_hovered, |control| {
                control.child(
                    div().absolute().right_0().bottom(px(DIAMETER + 5.)).child(
                        surface(Surface::Popover, palette)
                            .rounded(px(7.))
                            .px(px(8.))
                            .py(px(3.))
                            .whitespace_nowrap()
                            .child(caption("全流程控制", palette.ink)),
                    ),
                )
            })
            .when(enabled && !style.reduced_motion, |control| {
                control
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if let Some(orb) = &this.workflow.orb {
                            orb.update(cx, |orb, cx| orb.look(event, cx));
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if let Some(orb) = &this.workflow.orb {
                                orb.update(cx, |orb, cx| orb.press(true, cx));
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if let Some(orb) = &this.workflow.orb {
                                orb.update(cx, |orb, cx| orb.press(false, cx));
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if let Some(orb) = &this.workflow.orb {
                                orb.update(cx, WorkflowOrb::rest);
                            }
                        }),
                    )
            });
        Some(control)
    }

    pub(crate) fn assist_entry(&mut self, cx: &mut Context<Self>) {
        self.persist_input_choice(
            match self.system_input.kind {
                EntryKind::Textbook => "textbook:configuration",
                EntryKind::Paper => "paper:configuration",
            },
            cx,
        );
        self.workflow.plan = Default::default();
        self.workflow.plan.goal = Some(AutomationGoal::Platform);
        self.return_to_plan(cx);
    }

    pub(crate) fn return_to_plan(&mut self, cx: &mut Context<Self>) {
        let goal = self.workflow.plan.goal.unwrap_or(AutomationGoal::Audio);
        self.overlay = Some(Overlay::Automation);
        self.workflow.show_input_draft = false;
        self.workflow.plan.editing_voices = false;
        self.workflow.review = Default::default();
        self.load_plan(goal, cx);
        self.focus_workflow_menu();
    }

    pub(crate) fn begin_plan_voice_edit(&mut self) {
        self.workflow.plan.editing_voices = true;
        self.workflow.plan.feedback = None;
    }

    pub(crate) fn editing_plan_voices(&self) -> bool {
        self.workflow.plan.editing_voices
    }

    pub(crate) fn return_from_reading(&mut self, cx: &mut Context<Self>) {
        let returning = self.workflow.plan.editing_voices;
        if !returning {
            self.workflow.plan = Default::default();
            self.workflow.plan.goal = Some(AutomationGoal::Audio);
        }
        if self.adjustments.is_some() && !self.reading_changed() {
            self.adjustments = None;
            self.voice_ui.dirty = false;
        }
        // 正在编辑的音色先落盘，建议和计划才能引用相同的任务版本。
        if self.voice_ui.dirty && self.adjustments.is_none() {
            self.overlay = Some(Overlay::Automation);
            self.workflow.plan.invalidate();
            self.workflow.plan.editing_voices = false;
            self.save_reading_settings(cx);
            return;
        }
        self.return_to_plan(cx);
    }

    fn execute_plan(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(id), Some((mut request, plan))) = (
            self.client.clone(),
            self.workflow.job_id,
            self.workflow.plan.ready.clone(),
        ) else {
            return;
        };
        if !self.can_resume_workflow() || self.workflow.active() || plan.blocked() {
            return;
        }
        if !self.request_is_current(&request)
            || plan.draft_revision != self.workflow.state.draft_revision
        {
            self.reload_workflow_plan(cx);
            return;
        }
        request.plan_id = Some(plan.plan_id.clone());
        request.submission = self.workflow.plan.policy;
        self.workflow.plan.invalidate();
        self.workflow.plan.feedback = None;
        self.workflow.show_input_draft = false;
        self.stop_audio();
        self.error = None;
        self.workflow.error = None;
        self.workflow.command = true;
        let revision = self.workflow.revision;
        self.focus_workflow_menu();
        Self::request(
            cx,
            move || client.start_workflow(id, &request),
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) || this.workflow.revision != revision {
                    return;
                }
                this.workflow.command = false;
                match result {
                    Ok(state) => {
                        this.workflow.state = state;
                        if let Some(run) = &this.workflow.state.run {
                            this.workflow.plan.observe_run(run);
                        }
                        if !this.workflow.active() && this.workflow_open() {
                            this.reload_workflow_plan(cx);
                        }
                    }
                    Err(error) => this.workflow.error = Some(error.to_string()),
                }
                this.observe_workflow(Duration::ZERO, cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    /// 确认已生成的现有音频，与录入前的「确认音频」是同一次验收。
    pub(crate) fn confirm_workflow_audio(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if !(job.stage == Stage::Ready
            || job.stage == Stage::Accepted
                && job.approval == Some(wordtts_protocol::AudioApproval::Automatic))
            || self.busy.is_some()
            || self.workflow.command
        {
            return;
        }
        if !self
            .workflow
            .plan
            .ready
            .as_ref()
            .is_some_and(|(request, plan)| {
                self.request_is_current(request)
                    && !plan.blocked()
                    && plan.scheduled.is_empty()
                    && plan.draft_revision == self.workflow.state.draft_revision
            })
        {
            self.reload_workflow_plan(cx);
            return;
        }
        let (id, version) = (job.id, job.version);
        self.busy = Some("正在确认音频");
        self.workflow.error = None;
        Self::request(
            cx,
            move || client.accept(id, version),
            move |this, result, cx| {
                // 切换任务后这次确认不再写回，但必须释放自己占用的忙碌位。
                if this.busy == Some("正在确认音频") {
                    this.busy = None;
                }
                if this.job.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                match result {
                    Ok(job) => {
                        this.adopt(job, cx);
                        this.load_plan(
                            this.workflow.plan.goal.unwrap_or(AutomationGoal::Audio),
                            cx,
                        );
                    }
                    Err(error) => this.workflow.error = Some(error.to_string()),
                }
                this.observe_workflow(Duration::ZERO, cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(crate) fn stop_workflow(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(id), Some(run)) = (
            self.client.clone(),
            self.workflow.job_id,
            self.workflow.state.run.as_ref(),
        ) else {
            return;
        };
        if self.workflow.command || run.status != AutomationStatus::Running {
            return;
        }
        let run_id = run.id;
        let revision = self.workflow.revision;
        self.workflow.command = true;
        self.focus_workflow_menu();
        Self::request(
            cx,
            move || client.stop_workflow(id, run_id),
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) || this.workflow.revision != revision {
                    return;
                }
                this.workflow.command = false;
                match result {
                    Ok(state) => this.workflow.state = state,
                    Err(error) => this.workflow.error = Some(error.to_string()),
                }
                this.observe_workflow(Duration::ZERO, cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn observe_workflow(&mut self, wait: Duration, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        if self.workflow.observing || self.workflow.job_id != Some(id) {
            return;
        }
        self.workflow.observing = true;
        let revision = self.workflow.revision;
        let (known_stage, known_version) = (job.stage, job.version);
        let draft_revision = self.workflow.draft_revision;
        let delay = cx.background_executor().timer(wait);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            delay.await;
            let still_current = this
                .update(cx, |this, _| {
                    this.workflow.job_id == Some(id) && this.workflow.revision == revision
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let result = bg
                .spawn(async move {
                    let state = client.workflow(id)?;
                    let mut updated = None;
                    if state.run.is_some() {
                        let progress = client.progress(id)?;
                        if progress.stage != known_stage
                            || (progress.stage != Stage::Generating
                                && progress.version != known_version)
                        {
                            updated = Some(client.job(id)?);
                        }
                    }
                    Ok::<_, anyhow::Error>((state, updated))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.workflow.job_id != Some(id) || this.workflow.revision != revision {
                    return;
                }
                this.workflow.observing = false;
                let was_active = this.workflow.active();
                match result {
                    Ok((state, updated)) => {
                        this.workflow.connection_error = None;
                        if state.seq < this.workflow.state.seq || this.workflow.command {
                            this.observe_workflow(Duration::from_millis(200), cx);
                            return;
                        }
                        this.workflow.state.seq = state.seq;
                        this.workflow.state.pending_speech = state.pending_speech;
                        this.workflow.state.actions = state.actions;
                        this.workflow.state.run = state.run;
                        if !this.workflow.choices.iter().any(|(job, _)| *job == id)
                            && !this.workflow.review.applying
                            && !matches!(
                                this.overlay,
                                Some(Overlay::SystemInput | Overlay::SystemInputBatch)
                            )
                            && this.workflow.draft_revision == draft_revision
                        {
                            this.workflow.state.draft_revision = state.draft_revision;
                            this.workflow.state.draft = state.draft;
                            this.workflow.state.paper_category_confirmed =
                                state.paper_category_confirmed;
                            this.workflow.state.voice_draft = state.voice_draft;
                            this.workflow.state.input_reviewed = state.input_reviewed;
                        }
                        if was_active && let Some(run) = &this.workflow.state.run {
                            this.workflow.plan.observe_run(run);
                        }
                        if let Some(job) = updated {
                            if was_active || this.workflow.active() {
                                this.adopt(job, cx);
                            } else {
                                this.receive_newer_job(job, cx);
                            }
                        }
                        if !this.workflow.active()
                            && this.restore_reviewed_voices()
                            && !was_active
                            && this.workflow_open()
                        {
                            this.reload_workflow_plan(cx);
                        }
                        if this
                            .workflow
                            .state
                            .run
                            .as_ref()
                            .is_some_and(|run| run.phase == AutomationPhase::Input)
                            && (was_active || this.workflow.active())
                        {
                            this.refresh_system_input(cx);
                        }
                        if this.workflow.active() {
                            this.observe_workflow(Duration::from_millis(650), cx);
                        }
                        this.refresh_open_workflow_review(cx);
                        if was_active && !this.workflow.active() && this.workflow_open() {
                            let goal = this
                                .workflow
                                .state
                                .run
                                .as_ref()
                                .map(|run| run.goal)
                                .or(this.workflow.plan.goal)
                                .unwrap_or(AutomationGoal::Audio);
                            this.load_plan(goal, cx);
                        }
                    }
                    Err(error) => {
                        this.workflow.connection_error = Some(error.to_string());
                        if was_active {
                            this.observe_workflow(Duration::from_secs(1), cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn persist_input_choice(
        &mut self,
        field: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.persist_input_choice_with_templates(field.into(), Vec::new(), cx);
    }

    pub(crate) fn persist_input_choice_with_templates(
        &mut self,
        field: String,
        shown_templates: Vec<PaperChoice>,
        cx: &mut Context<Self>,
    ) {
        if self.system_input.paper_edit_version.is_some() {
            return;
        }
        self.workflow.plan.feedback = None;
        let Some(id) = self.job.as_ref().map(|job| job.id) else {
            return;
        };
        let config = match self.system_input.kind {
            EntryKind::Paper => SystemInputConfig::Paper(self.system_input.paper.clone()),
            EntryKind::Textbook => {
                let Some(draft) = self.system_input.textbook.as_ref() else {
                    return;
                };
                SystemInputConfig::Textbook(draft.config.clone())
            }
        };
        self.workflow.draft_revision = self.workflow.draft_revision.wrapping_add(1);
        let base = self.workflow.state.draft.replace(config.clone());
        if field == "paper:category" {
            self.workflow.state.paper_category_confirmed = true;
        }
        self.workflow.choices.push_back((
            id,
            Choice::Input {
                base,
                attempts: 0,
                request: AutomationDraftRequest {
                    expected_revision: self.workflow.state.draft_revision,
                    id: Uuid::new_v4(),
                    config,
                    field,
                    shown_templates,
                },
            },
        ));
        self.workflow.state.draft_revision += 1;
        if let Some((remote, _)) = self.workflow.conflicts.remove(&id) {
            // A new edit may resolve a conflict or change the values shown to the user.
            self.reconcile_draft(id, remote, None, cx);
        }
        self.persist_choices(cx);
    }

    pub(crate) fn persist_voice_choice(
        &mut self,
        field: String,
        before: Option<String>,
        after: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.job.as_ref().map(|job| job.id) else {
            return;
        };
        self.workflow.choices.push_back((
            id,
            Choice::Voice(AutomationVoiceChoiceRequest {
                id: Uuid::new_v4(),
                field,
                before,
                after,
            }),
        ));
        self.persist_choices(cx);
    }

    pub(crate) fn discard_queued_choices(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.workflow.choices.retain(|(job, _)| *job != id);
        self.workflow.failed_choices.remove(&id);
        self.workflow.conflicts.remove(&id);
        self.persist_choices(cx);
    }

    fn resolve_conflict(
        &mut self,
        id: Uuid,
        resolution: draft::Resolution,
        cx: &mut Context<Self>,
    ) {
        if let Some((remote, _)) = self.workflow.conflicts.remove(&id) {
            self.reconcile_draft(id, remote, Some(resolution), cx);
        }
    }

    fn reconcile_draft(
        &mut self,
        id: Uuid,
        remote: AutomationState,
        resolution: Option<draft::Resolution>,
        cx: &mut Context<Self>,
    ) {
        match draft::rebase(&mut self.workflow.choices, id, &remote, resolution) {
            Err(diffs) => {
                self.workflow.conflicts.insert(id, (remote, diffs));
                self.workflow.failed_choices.insert(id);
                self.flush_choices(cx);
            }
            Ok(state) => {
                self.workflow.failed_choices.remove(&id);
                if self.workflow.job_id == Some(id) {
                    self.workflow.state = state;
                    self.workflow.draft_revision = self.workflow.draft_revision.wrapping_add(1);
                    self.workflow.error = None;
                    if self.overlay == Some(Overlay::SystemInput) {
                        self.apply_workflow_draft();
                    }
                    if !self.workflow.pending() && self.workflow_open() {
                        let goal = self.workflow.plan.goal.unwrap_or(AutomationGoal::Platform);
                        self.load_plan(goal, cx);
                    }
                }
                self.persist_choices(cx);
            }
        }
        cx.notify();
    }

    fn persist_choices(&mut self, cx: &mut Context<Self>) {
        if self.workflow.writing {
            self.workflow.queued_write = true;
            return;
        }
        self.workflow.writing = true;
        let snapshot = self.workflow.choices.clone();
        Self::request(
            cx,
            move || outbox::save(&snapshot),
            |this, result, cx| {
                this.workflow.writing = false;
                if let Err(error) = result {
                    this.workflow.error = Some(format!("本机缓存写入失败，请重试：{error}"));
                    return;
                }
                if std::mem::take(&mut this.workflow.queued_write) {
                    this.persist_choices(cx);
                } else {
                    this.flush_choices(cx);
                }
            },
        );
    }

    fn flush_choices(&mut self, cx: &mut Context<Self>) {
        if self.workflow.saving || self.workflow.writing {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some((id, choice)) = self
            .workflow
            .choices
            .iter()
            .find(|(id, _)| !self.workflow.failed_choices.contains(id))
            .cloned()
        else {
            return;
        };
        self.workflow.saving = true;
        let key = choice.id();
        Self::request(
            cx,
            move || match choice {
                Choice::Input { request, .. } => match client.save_workflow_draft(id, &request) {
                    Ok(_) => Ok(None),
                    Err(err) => match client.workflow(id) {
                        Ok(state) if state.draft_revision != request.expected_revision => {
                            Ok(Some(state))
                        }
                        _ => Err(err),
                    },
                },
                Choice::Voice(request) => client.record_voice_choice(id, &request).map(|_| None),
            },
            move |this, result, cx| {
                this.workflow.saving = false;
                if !this
                    .workflow
                    .choices
                    .iter()
                    .any(|(_, entry)| entry.id() == key)
                {
                    this.flush_choices(cx);
                    return;
                }
                match result {
                    Ok(Some(server)) => {
                        this.reconcile_draft(id, server, None, cx);
                    }
                    Ok(None) => {
                        this.workflow.choices.retain(|(_, entry)| entry.id() != key);
                        if this.workflow.job_id == Some(id) && !this.workflow.pending() {
                            this.workflow.error = None;
                            this.observe_workflow(Duration::ZERO, cx);
                            if this.workflow_open() {
                                let goal = this.workflow.plan.goal.unwrap_or(AutomationGoal::Audio);
                                this.load_plan(goal, cx);
                            }
                        }
                        this.persist_choices(cx);
                    }
                    Err(error) => {
                        this.workflow.failed_choices.insert(id);
                        if this.workflow.job_id == Some(id) {
                            this.workflow.error = Some(format!("未保存：{error}"));
                        }
                        this.flush_choices(cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn open_workflow_draft(&mut self, cx: &mut Context<Self>) {
        self.workflow.show_input_draft = true;
        self.open_input_configuration(cx);
    }
}
