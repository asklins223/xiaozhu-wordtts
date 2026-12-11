use std::time::Duration;

use gpui::{
    AppContext, Context, Div, Entity, MouseButton, MouseMoveEvent, PathPromptOptions, Stateful,
    div, prelude::*, px,
};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationDraftRequest, AutomationGoal, AutomationModelKind, AutomationPhase,
    AutomationRunRequest, AutomationState, AutomationStatus, AutomationVoiceChoiceRequest,
    EntryKind, GenerateRequest, PaperChoice, SegmentEdit, Stage, SystemInputConfig,
};

use crate::components::material::{Surface, surface};
use crate::components::workflow_orb::{DIAMETER, OrbStyle, WorkflowOrb};
use crate::components::{Palette, Tone, caption};
use crate::{Desktop, Overlay};

mod outbox;
mod panel;
mod review;
mod status;
mod welcome;
use outbox::{Choice, Queue};
use welcome::Welcome;

#[derive(Default)]
pub(crate) struct WorkflowUi {
    job_id: Option<Uuid>,
    pub(crate) state: AutomationState,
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
    pub(crate) fn active(&self) -> bool {
        self.state
            .run
            .as_ref()
            .is_some_and(|run| run.status.is_active())
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }
}

impl Desktop {
    pub(crate) fn open_workflow(&mut self, cx: &mut Context<Self>) {
        self.workflow.job_id = self.job.as_ref().map(|job| job.id);
        self.workflow.state = AutomationState::default();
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

    pub(crate) fn resume_workflow_outbox(&mut self, cx: &mut Context<Self>) {
        if !self.workflow.recovered {
            match outbox::load() {
                Ok(mut choices) => {
                    choices.append(&mut self.workflow.choices);
                    self.workflow.choices = choices;
                }
                Err(error) => {
                    self.workflow.error = Some(format!("无法恢复待保存的选择：{error}"));
                    return;
                }
            }
            self.workflow.recovered = true;
        }
        if let Some(id) = self.workflow.job_id
            && let Some(config) = self
                .workflow
                .choices
                .iter()
                .rev()
                .find_map(|(job, action)| match action {
                    Choice::Input(request) if *job == id => Some(request.config.clone()),
                    _ => None,
                })
        {
            self.workflow.state.draft = Some(config);
        }
        self.flush_choices(cx);
    }

    pub(crate) fn workflow_message(&self) -> Option<String> {
        if let Some(error) = &self.workflow.error {
            return Some(error.clone());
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

    pub(crate) fn workflow_resume_goal(&self) -> Option<AutomationGoal> {
        let job = self.job.as_ref()?;
        if self.workflow.job_id != Some(job.id) || job.archived || self.workflow.active() {
            return None;
        }
        self.workflow
            .state
            .run
            .as_ref()
            .filter(|run| {
                matches!(
                    run.status,
                    AutomationStatus::Stopped
                        | AutomationStatus::Waiting
                        | AutomationStatus::Failed
                )
            })
            .map(|run| run.goal)
            .or_else(|| {
                (job.stage == Stage::Failed && job.generation_stopped)
                    .then_some(AutomationGoal::Audio)
            })
    }

    pub(crate) fn can_resume_workflow(&self, goal: AutomationGoal) -> bool {
        self.client.is_some()
            && self.busy.is_none()
            && !self.workflow.command
            && !self.workflow.review.applying
            && self.workflow.choices.is_empty()
            && self.workflow_input().is_none_or(|input| {
                !input.status.is_active()
                    && (goal == AutomationGoal::Audio
                        || input.status != wordtts_protocol::InputRunStatus::Ambiguous)
            })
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
        let can_show_hint = enabled && self.overlay.is_none() && !self.workflow_welcome_visible();
        if !can_show_hint {
            self.workflow.orb_hovered = false;
        }
        let style = OrbStyle {
            mood,
            open: self.overlay == Some(Overlay::Automation),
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
                    let show =
                        *hovered && this.overlay.is_none() && !this.workflow_welcome_visible();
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

    pub(crate) fn start_workflow(&mut self, goal: AutomationGoal, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if !self.can_resume_workflow(goal) || self.workflow.active() {
            return;
        }
        let id = job.id;
        let request = AutomationRunRequest {
            id: Uuid::new_v4(),
            goal,
            generation: GenerateRequest {
                expected_version: self
                    .progress
                    .as_ref()
                    .map_or(job.version, |p| p.version.max(job.version)),
                segments: job
                    .manuscript
                    .segments
                    .iter()
                    .map(|segment| SegmentEdit {
                        id: segment.id,
                        included: segment.included,
                    })
                    .collect(),
                settings: job.settings.clone(),
            },
        };
        if self.overlay != Some(Overlay::Automation) {
            self.overlay = None;
        }
        self.workflow.show_input_draft = false;
        self.stop_audio();
        self.error = None;
        self.workflow.error = None;
        self.workflow.command = true;
        self.focus_workflow_menu();
        Self::request(
            cx,
            move || client.start_workflow(id, &request),
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) {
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

    /// 确认已生成的现有音频，与录入前的「确认音频」是同一次验收。
    pub(crate) fn confirm_workflow_audio(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if job.stage != Stage::Ready || self.busy.is_some() || self.workflow.command {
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
                    Ok(job) => this.adopt(job, cx),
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
        self.workflow.command = true;
        self.focus_workflow_menu();
        Self::request(
            cx,
            move || client.stop_workflow(id, run_id),
            move |this, result, cx| {
                if this.workflow.job_id != Some(id) {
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
        let (known_stage, known_version) = (job.stage, job.version);
        let draft_revision = self.workflow.draft_revision;
        let delay = cx.background_executor().timer(wait);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            delay.await;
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
                if this.workflow.job_id != Some(id) {
                    return;
                }
                this.workflow.observing = false;
                let was_active = this.workflow.active();
                match result {
                    Ok((state, updated)) => {
                        if !this.workflow.command {
                            this.workflow.state.run = state.run;
                        }
                        if !this.workflow.saving
                            && !this.workflow.choices.iter().any(|(job, _)| *job == id)
                            && !this.workflow.review.applying
                            && this.workflow.draft_revision == draft_revision
                        {
                            this.workflow.state.draft = state.draft;
                            this.workflow.state.paper_category_confirmed =
                                state.paper_category_confirmed;
                            this.workflow.state.voice_draft = state.voice_draft;
                            this.workflow.state.input_reviewed = state.input_reviewed;
                        }
                        if let Some(job) = updated {
                            this.adopt(job, cx);
                        }
                        let input_blocked = this.workflow.state.run.as_ref().is_some_and(|run| {
                            run.status == AutomationStatus::Waiting
                                && run.blocker == Some(wordtts_protocol::AutomationBlocker::Input)
                        });
                        if input_blocked
                            && this.overlay != Some(Overlay::SystemInput)
                            && !this.workflow.show_input_draft
                        {
                            this.open_workflow_draft(cx);
                        }
                        if !this.workflow.active() {
                            this.restore_reviewed_voices();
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
                    }
                    Err(error) => {
                        this.workflow.error = Some(error.to_string());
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
        self.workflow.state.draft = Some(config.clone());
        if field == "paper:category" {
            self.workflow.state.paper_category_confirmed = true;
        }
        self.workflow.choices.push_back((
            id,
            Choice::Input(AutomationDraftRequest {
                id: Uuid::new_v4(),
                config,
                field,
                shown_templates,
            }),
        ));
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

    fn persist_choices(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = outbox::save(&self.workflow.choices) {
            self.workflow.error = Some(format!("无法在本机缓存选择：{error}"));
        }
        self.flush_choices(cx);
    }

    fn flush_choices(&mut self, cx: &mut Context<Self>) {
        let Some((id, choice)) = self.workflow.choices.front().cloned() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.workflow.saving {
            return;
        }
        self.workflow.saving = true;
        self.workflow.error = None;
        Self::request(
            cx,
            move || match choice {
                Choice::Input(request) => client.save_workflow_draft(id, &request).map(|_| ()),
                Choice::Voice(request) => client.record_voice_choice(id, &request),
            },
            move |this, result, cx| {
                this.workflow.saving = false;
                match result {
                    Ok(_) => {
                        this.workflow.choices.pop_front();
                        if this.workflow.choices.is_empty() {
                            // 手动选择会在服务端解除对应的阻塞原因，重新读一次运行状态。
                            this.observe_workflow(Duration::ZERO, cx);
                        }
                        this.persist_choices(cx);
                    }
                    Err(error) => {
                        this.workflow.error =
                            Some(format!("选择尚未保存，可点击自动继续重试：{error}"))
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn open_workflow_draft(&mut self, cx: &mut Context<Self>) {
        self.workflow.show_input_draft = true;
        self.open_input_configuration(cx);
    }

    pub(crate) fn choose_automation_model(
        &mut self,
        slot: AutomationModelKind,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() || self.settings_resource_request {
            return;
        }
        self.settings_resource_request = true;
        self.settings_resource_error = None;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format!("选择{}（.gguf）", slot.label()).into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                this.settings_resource_request = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let [path] = paths.as_slice() {
                            let path = path.clone();
                            this.change_extensions(cx, move |client| {
                                client.import_automation_model(&path, slot)
                            });
                        }
                    }
                    Ok(Err(error)) => this.settings_resource_error = Some(error.to_string()),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
