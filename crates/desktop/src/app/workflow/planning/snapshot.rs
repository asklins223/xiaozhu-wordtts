//! 普通选择可在同一任务内保留。可执行请求和跳过试听的授权只对一次预检有效。
use super::*;
use crate::ReviewChanges;
use wordtts_protocol::Job;

impl PlanUi {
    fn matches(&self, job: &Job, request: &AutomationRunRequest) -> bool {
        let g = &request.generation;
        !job.archived
            && self.goal == Some(request.goal)
            && self.intent == g.intent
            && job.version == g.expected_version
            && job.settings == g.settings
            && job
                .manuscript
                .segments
                .iter()
                .map(|s| (s.id, s.included))
                .eq(g.segments.iter().map(|s| (s.id, s.included)))
            && request.adopt_generation
                == (job.stage == Stage::Generating).then_some(job.generation)
    }

    pub(in crate::app::workflow) fn observe_run(&mut self, run: &wordtts_protocol::AutomationRun) {
        // 生成资源被占用时还没执行替换，继续沿用用户核对过的生成方式。
        if run.phase != AutomationPhase::Preparing || run.status == AutomationStatus::Completed {
            self.intent = GenerationIntent::RefreshChanged;
        }
    }

    pub(in crate::app::workflow) fn invalidate(&mut self) {
        self.loading = None;
        self.ready = None;
        self.policy = SubmissionPolicy::ReviewFirst;
        self.conflict = None;
        self.segment_page = None;
        self.show_intents = false;
        self.received = None;
        self.page_motion = Default::default();
        self.readout = Default::default();
    }
}

fn same_selection(job: &Job, selection: &[bool]) -> bool {
    job.manuscript
        .segments
        .iter()
        .map(|s| s.included)
        .eq(selection.iter().copied())
}

fn changed_segments(job: &Job, remote: &Job) -> usize {
    job.manuscript
        .segments
        .iter()
        .zip(&remote.manuscript.segments)
        .filter(|(a, b)| a.included != b.included)
        .count()
}

impl Desktop {
    pub(in crate::app::workflow) fn request_is_current(
        &self,
        request: &AutomationRunRequest,
    ) -> bool {
        let Some(job) = &self.job else { return false };
        self.workflow.job_id == Some(job.id) && self.workflow.plan.matches(job, request)
    }

    pub(in crate::app::workflow) fn reading_changed(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            self.adjustments
                .as_ref()
                .is_some_and(|a| a.settings != job.settings || !same_selection(job, &a.selection))
        })
    }

    pub(crate) fn invalidate_reading_plan(&mut self, cx: &mut Context<Self>) {
        self.workflow.plan.invalidate();
        self.workflow.plan.feedback = None;
        if self.workflow_open() {
            self.reload_workflow_plan(cx);
        }
    }

    fn local_selection_changed(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            self.workflow
                .original_selection
                .as_ref()
                .is_some_and(|base| !same_selection(job, base))
                || self
                    .adjustments
                    .as_ref()
                    .is_some_and(|base| !same_selection(job, &base.selection))
        })
    }

    pub(crate) fn receive_newer_job(&mut self, latest: Job, cx: &mut Context<Self>) {
        let Some(job) = self.job.as_ref().filter(|j| j.id == latest.id) else {
            return;
        };
        if !latest.archived && latest.version <= job.version {
            if self.workflow_open() && self.workflow.plan.ready.is_none() {
                self.reload_workflow_plan(cx);
            }
            return;
        }
        if latest.archived
            || self.voice_ui.dirty
            || self.reading_changed()
            || self.local_selection_changed()
        {
            self.workflow.plan.invalidate();
            self.workflow.plan.conflict = Some(Box::new(latest));
        } else {
            self.adopt(latest, cx);
            self.workflow.review = Default::default();
            self.workflow.plan.invalidate();
            if self.workflow_open() {
                self.workflow.plan.feedback = Some("已载入最新文稿，请核对更新后的计划".into());
                self.reload_workflow_plan(cx);
            }
        }
        cx.notify();
    }

    fn reading_difference(&self, job: &Job, latest: &Job) -> Option<String> {
        if job.settings == latest.settings {
            return None;
        }
        for line in job
            .manuscript
            .segments
            .iter()
            .filter(|s| s.included)
            .flat_map(|s| s.utterances())
        {
            let describe = |j: &Job| {
                let settings = &j.settings;
                let voice = match settings.voice_for(line) {
                    Some(id) => self
                        .catalog
                        .iter()
                        .chain(&j.voice_snapshot)
                        .find(|voice| voice.id == id)
                        .map_or(id, |v| v.name.as_str()),
                    None => settings
                        .fallback_slot(line.slot)
                        .default_voice(&self.catalog)
                        .map_or("未指定", |v| v.name.as_str()),
                };
                let params = settings.params_for(line);
                format!(
                    "{voice} · 语速 {} · 语调 {} · 音量 {}",
                    params.rate, params.pitch, params.volume
                )
            };
            let (local, remote) = (describe(job), describe(latest));
            if local != remote {
                return Some(format!("{}\n本机 {local}\n新版 {remote}", line.label()));
            }
        }
        None
    }

    pub(super) fn plan_conflict(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let job = self.job.as_ref().unwrap();
        let latest = self.workflow.plan.conflict.as_ref().unwrap();
        let body = div().pt(px(12.)).flex().flex_col().gap(px(10.));
        if latest.archived {
            return body.child(caption("任务已归档。请从历史任务恢复后再刷新。", p.warning));
        }
        let same_source = job.manuscript.segments.iter().map(|s| s.id).eq(latest
            .manuscript
            .segments
            .iter()
            .map(|s| s.id));
        let keep = same_source
            && !matches!(latest.stage, Stage::Generating)
            && (!self.local_selection_changed()
                || matches!(latest.stage, Stage::Draft | Stage::Failed));
        let diff = format!(
            "本机第 {} 版，最新第 {} 版。{}，选段相差 {} 段。",
            job.version,
            latest.version,
            if job.settings != latest.settings {
                "朗读设置不同"
            } else {
                "朗读设置相同"
            },
            changed_segments(job, latest)
        );
        body.child(title("文稿已更新，本地修改已保留", 15.))
            .child(caption(diff, p.muted))
            .children(
                self.reading_difference(job, latest)
                    .map(|line| caption(line, p.ink)),
            )
            .child(self.control(
                "plan-use-latest",
                "放弃本地修改，载入最新版",
                Tone::Secondary,
                true,
                p,
                cx,
                |this, _, cx| this.resolve_plan_conflict(false, cx),
            ))
            .children(keep.then(|| {
                self.control(
                    "plan-keep-local",
                    "保留本机设置，重新预检",
                    Tone::Secondary,
                    true,
                    p,
                    cx,
                    |this, _, cx| this.resolve_plan_conflict(true, cx),
                )
            }))
    }

    fn resolve_plan_conflict(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(latest) = self.workflow.plan.conflict.take() else {
            return;
        };
        let Some(job) = self
            .job
            .as_ref()
            .filter(|j| j.id == latest.id && j.version < latest.version)
        else {
            self.reload_workflow_plan(cx);
            return;
        };
        let settings =
            (keep && (self.voice_ui.dirty || self.reading_changed())).then(|| job.settings.clone());
        let selection = (keep && self.local_selection_changed()).then(|| {
            job.manuscript
                .segments
                .iter()
                .map(|s| s.included)
                .collect::<Vec<_>>()
        });
        self.adopt(*latest, cx);
        let job = self.job.as_mut().unwrap();
        if let Some(selection) = selection {
            self.workflow.original_selection =
                Some(job.manuscript.segments.iter().map(|s| s.included).collect());
            for (s, selected) in job.manuscript.segments.iter_mut().zip(selection) {
                s.included = selected;
            }
        }
        if let Some(settings) = settings
            && settings != job.settings
        {
            if matches!(job.stage, Stage::Ready | Stage::Accepted) {
                self.adjustments = Some(ReviewChanges {
                    settings: job.settings.clone(),
                    selection: job.manuscript.segments.iter().map(|s| s.included).collect(),
                });
            }
            job.settings = settings;
            self.voice_ui.dirty = true;
        }
        self.workflow.plan.feedback = Some(if keep {
            "已保留本机修改，仅用于本次计划".into()
        } else {
            "已载入最新文稿，请核对生成范围".into()
        });
        self.reload_workflow_plan(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{AutomationBlocker, AutomationRun, VoiceSettings};

    fn example() -> (Job, PlanUi, AutomationRunRequest) {
        let job: Job = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(), "created_at": 0, "version": 2, "stage": "ready",
            "generation": 1, "settings": VoiceSettings::default(), "audio": [],
            "manuscript": {"filename": "a.docx", "title": "a", "format": "docx",
                "segments": [{"id": 1, "location": "1", "text": "Hello",
                    "language": "english", "included": true}]}
        }))
        .unwrap();
        let goal = AutomationGoal::Platform;
        let intent = GenerationIntent::ReplaceRecordings;
        let request = AutomationRunRequest {
            goal,
            id: Uuid::new_v4(),
            plan_id: None,
            submission: Default::default(),
            adopt_generation: None,
            generation: GenerateRequest {
                intent,
                expected_version: 2,
                settings: job.settings.clone(),
                segments: vec![SegmentEdit {
                    id: 1,
                    included: true,
                }],
            },
        };
        let plan = PlanUi {
            goal: Some(goal),
            intent,
            ..Default::default()
        };
        (job, plan, request)
    }

    #[test]
    fn cancelled_selection_or_voice_cannot_reuse_a_request_at_the_same_version() {
        let (mut job, mut ui, request) = example();
        assert!(ui.matches(&job, &request));
        job.settings.english = Some("changed".into());
        assert!(!ui.matches(&job, &request));
        job.settings = request.generation.settings.clone();
        job.manuscript.segments[0].included = false;
        assert!(!ui.matches(&job, &request));
        job.manuscript.segments[0].included = true;
        job.version += 1;
        assert!(!ui.matches(&job, &request));
        job.version -= 1;
        ui.intent = GenerationIntent::FillMissing;
        assert!(!ui.matches(&job, &request));
        ui.intent = request.generation.intent;
        ui.goal = Some(AutomationGoal::Audio);
        assert!(!ui.matches(&job, &request));
    }

    #[test]
    fn invalidation_revokes_late_responses_and_automatic_submission_only() {
        let (_, mut ui, request) = example();
        ui.loading = Some(request.id);
        ui.policy = SubmissionPolicy::SubmitVerifiedPlan;
        ui.segment_page = Some(1);
        ui.invalidate();
        assert_eq!(ui.loading, None);
        assert_eq!(ui.segment_page, None);
        assert_eq!(ui.policy, SubmissionPolicy::ReviewFirst);
        assert_eq!(ui.goal, Some(AutomationGoal::Platform));
        assert_eq!(ui.intent, GenerationIntent::ReplaceRecordings);
    }

    #[test]
    fn a_busy_synthesizer_does_not_consume_the_replacement_intent() {
        let (_, mut ui, request) = example();
        let mut run = AutomationRun {
            id: request.id,
            goal: request.goal,
            status: AutomationStatus::Waiting,
            phase: AutomationPhase::Preparing,
            message: None,
            blocker: Some(AutomationBlocker::Resource),
            finished_job_version: Some(2),
            finished_input_version: None,
        };
        ui.observe_run(&run);
        assert_eq!(ui.intent, GenerationIntent::ReplaceRecordings);
        run.phase = AutomationPhase::Generating;
        run.blocker = None;
        run.status = AutomationStatus::Running;
        ui.observe_run(&run);
        assert_eq!(ui.intent, GenerationIntent::RefreshChanged);
    }
}
