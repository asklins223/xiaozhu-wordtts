use wordtts_protocol::{
    AutomationBlocker, AutomationGoal, AutomationPhase, AutomationRun, AutomationStatus,
    InputRunStatus, InputUnitStatus, Stage, SystemInputState, WorkflowAction,
};

use crate::components::workflow_orb::OrbMood;
use crate::{Desktop, STOPPING_GENERATION};

impl Desktop {
    pub(super) fn next_workflow_action(&self) -> Option<WorkflowAction> {
        self.workflow
            .state
            .primary_action(self.workflow_input().map(|input| input.status))
    }

    pub(crate) fn plan_button_label(&self, compact: bool) -> &'static str {
        if self.plan_docked() {
            return "收起计划";
        }
        if let Some(id) = self.workflow.job_id {
            if self.workflow.conflicts.contains_key(&id) {
                return "核对草稿";
            }
            if self.workflow.failed_choices.contains(&id) {
                return "重试保存";
            }
        }
        match self.next_workflow_action() {
            Some(WorkflowAction::CheckSpeech) => "核对合成",
            Some(WorkflowAction::CheckPlatform) => "核对录入",
            Some(WorkflowAction::StopInput) | None => "录入进度",
            _ if compact => "执行计划",
            _ => "智能执行计划",
        }
    }

    pub(crate) fn workflow_input(&self) -> Option<&SystemInputState> {
        let job = self.job.as_ref()?;
        self.system_input
            .state
            .as_deref()
            .filter(|input| input.current_for(job))
    }

    pub(crate) fn input_failure_detail(&self) -> Option<&str> {
        let input = self.workflow_input()?;
        let status = match input.status {
            InputRunStatus::Failed | InputRunStatus::Partial => InputUnitStatus::FailedRetryable,
            InputRunStatus::Ambiguous => InputUnitStatus::NeedsReconcile,
            _ => return None,
        };
        input
            .units
            .iter()
            .filter(|unit| unit.status == status)
            .filter_map(|unit| unit.error.as_deref())
            .find(|message| !message.trim().is_empty())
    }

    pub(super) fn current_workflow_run(&self) -> Option<&AutomationRun> {
        let job = self.job.as_ref()?;
        let run = self.workflow.state.run.as_ref()?;
        let input_version = self.workflow_input().map(|input| input.version);
        (self.workflow.job_id == Some(job.id) && current(run, job.version, input_version))
            .then_some(run)
    }

    pub(super) fn workflow_input_blocked(&self) -> bool {
        self.current_workflow_run()
            .is_some_and(|run| run.blocker == Some(AutomationBlocker::Input))
    }

    pub(super) fn workflow_mood(&self) -> OrbMood {
        let Some(job) = self.job.as_ref() else {
            return OrbMood::Standby;
        };
        if self.busy == Some(STOPPING_GENERATION)
            || (self.workflow.command && self.workflow.active())
        {
            return OrbMood::Stopping;
        }
        if self.workflow.command {
            return OrbMood::Preparing;
        }
        let audio = match job.stage {
            Stage::Draft => OrbMood::Standby,
            Stage::Generating if job.generation_paused => OrbMood::Paused,
            Stage::Generating if self.speech_login.is_some() => OrbMood::NeedsLogin,
            Stage::Generating => OrbMood::Synthesizing,
            Stage::Failed if job.generation_stopped => OrbMood::Stopped,
            Stage::Failed => OrbMood::Failed,
            Stage::Ready | Stage::Accepted => OrbMood::AudioReady,
        };
        mood(
            audio,
            self.workflow_input().map(|input| input.status),
            self.current_workflow_run(),
        )
    }
}

fn current(run: &AutomationRun, job_version: u64, input_version: Option<u64>) -> bool {
    run.status.is_active()
        || (run
            .finished_job_version
            .is_none_or(|version| job_version <= version)
            && input_version
                .is_none_or(|version| version <= run.finished_input_version.unwrap_or(0)))
}

fn mood(audio: OrbMood, input: Option<InputRunStatus>, run: Option<&AutomationRun>) -> OrbMood {
    if input == Some(InputRunStatus::Cancelling)
        || run.is_some_and(|run| run.status == AutomationStatus::Stopping)
    {
        return OrbMood::Stopping;
    }
    if input == Some(InputRunStatus::Running) {
        return OrbMood::Entering;
    }
    if matches!(audio, OrbMood::Paused | OrbMood::NeedsLogin) {
        return audio;
    }
    if let Some(run) = run.filter(|run| run.status == AutomationStatus::Running) {
        return match run.phase {
            AutomationPhase::Preparing => OrbMood::Preparing,
            AutomationPhase::Generating => OrbMood::Synthesizing,
            AutomationPhase::Input => OrbMood::Entering,
        };
    }
    if audio == OrbMood::Synthesizing {
        return audio;
    }
    // A possible external write takes precedence over the stopped state until it is resolved.
    if input == Some(InputRunStatus::Ambiguous) {
        return OrbMood::NeedsReview;
    }
    if let Some(run) = run {
        return match run.status {
            AutomationStatus::Running => unreachable!("active runs are handled above"),
            AutomationStatus::Stopping => unreachable!("stopping runs are handled above"),
            AutomationStatus::Stopped => OrbMood::Stopped,
            AutomationStatus::Failed => OrbMood::Failed,
            AutomationStatus::Waiting => match run.phase {
                AutomationPhase::Generating if audio == OrbMood::Failed => OrbMood::Failed,
                AutomationPhase::Generating if audio == OrbMood::Stopped => OrbMood::Stopped,
                AutomationPhase::Input if input == Some(InputRunStatus::Failed) => OrbMood::Failed,
                _ => OrbMood::NeedsReview,
            },
            AutomationStatus::Completed => match run.goal {
                AutomationGoal::Audio if input != Some(InputRunStatus::Succeeded) => {
                    OrbMood::AudioReady
                }
                AutomationGoal::Audio | AutomationGoal::Platform => OrbMood::Completed,
            },
        };
    }
    match input {
        Some(InputRunStatus::Ready) => OrbMood::AwaitingInput,
        Some(InputRunStatus::Succeeded) => OrbMood::Completed,
        Some(InputRunStatus::Partial | InputRunStatus::Ambiguous) => OrbMood::NeedsReview,
        Some(InputRunStatus::Failed) => OrbMood::Failed,
        Some(InputRunStatus::Cancelled) => OrbMood::Stopped,
        Some(InputRunStatus::Running | InputRunStatus::Cancelling) | None => audio,
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn run(status: AutomationStatus, phase: AutomationPhase) -> AutomationRun {
        AutomationRun {
            id: Uuid::nil(),
            goal: AutomationGoal::Platform,
            status,
            phase,
            message: None,
            blocker: None,
            finished_job_version: Some(12),
            finished_input_version: Some(7),
        }
    }

    #[test]
    fn manual_changes_wait_for_the_command_and_its_active_run() {
        let mut workflow = super::super::WorkflowUi::default();
        assert!(workflow.allows_manual_changes());
        workflow.command = true;
        assert!(!workflow.allows_manual_changes());
        workflow.command = false;
        workflow.state.run = Some(run(AutomationStatus::Running, AutomationPhase::Input));
        assert!(!workflow.allows_manual_changes());
        workflow.state.run = Some(run(AutomationStatus::Failed, AutomationPhase::Input));
        assert!(workflow.allows_manual_changes());
    }

    #[test]
    fn automation_changes_expression_with_its_phase_and_outcome() {
        use AutomationPhase::*;
        use AutomationStatus::*;

        for (status, phase, expected) in [
            (Running, Preparing, OrbMood::Preparing),
            (Running, Generating, OrbMood::Synthesizing),
            (Running, Input, OrbMood::Entering),
            (Stopping, Input, OrbMood::Stopping),
            (Stopped, Input, OrbMood::Stopped),
            (Waiting, Input, OrbMood::NeedsReview),
            (Failed, Preparing, OrbMood::Failed),
            (Completed, Input, OrbMood::Completed),
        ] {
            assert_eq!(
                mood(OrbMood::Standby, None, Some(&run(status, phase))),
                expected
            );
        }
        let mut audio_run = run(Completed, Generating);
        audio_run.goal = AutomationGoal::Audio;
        assert_eq!(
            mood(OrbMood::AudioReady, None, Some(&audio_run)),
            OrbMood::AudioReady
        );
    }

    #[test]
    fn outcomes_distinguish_stopped_failed_and_unverified_writes() {
        let stopping = run(AutomationStatus::Stopped, AutomationPhase::Input);
        assert_eq!(
            mood(
                OrbMood::AudioReady,
                Some(InputRunStatus::Ambiguous),
                Some(&stopping)
            ),
            OrbMood::NeedsReview,
        );
        for (status, expected) in [
            (InputRunStatus::Ready, OrbMood::AwaitingInput),
            (InputRunStatus::Running, OrbMood::Entering),
            (InputRunStatus::Cancelling, OrbMood::Stopping),
            (InputRunStatus::Partial, OrbMood::NeedsReview),
            (InputRunStatus::Cancelled, OrbMood::Stopped),
            (InputRunStatus::Failed, OrbMood::Failed),
            (InputRunStatus::Succeeded, OrbMood::Completed),
        ] {
            assert_eq!(mood(OrbMood::AudioReady, Some(status), None), expected);
        }
        let generating = run(AutomationStatus::Running, AutomationPhase::Generating);
        assert_eq!(
            mood(OrbMood::NeedsLogin, None, Some(&generating)),
            OrbMood::NeedsLogin
        );
        assert_eq!(
            mood(OrbMood::Paused, None, Some(&generating)),
            OrbMood::Paused
        );
    }

    #[test]
    fn later_manual_runs_replace_an_old_automation_outcome() {
        let completed = run(AutomationStatus::Completed, AutomationPhase::Input);
        assert!(current(&completed, 12, Some(7)));
        assert!(!current(&completed, 13, Some(7)));
        assert!(!current(&completed, 12, Some(8)));
    }
}
