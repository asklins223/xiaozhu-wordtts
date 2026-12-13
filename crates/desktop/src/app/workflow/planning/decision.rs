//! 底部只提供当前确实可用的下一步。切换目标、重新预检都会撤销自动提交。
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    Voices,
    Configure,
    Back,
    Start,
    Confirm,
    Export,
    Done,
}

pub(super) struct PlanSummary {
    pub next: Next,
    pub label: String,
    pub hint: String,
    pub can_skip: bool,
    pub pending: usize,
}

impl PlanSummary {
    pub(super) fn new(
        plan: &WorkflowPlan,
        stage: Stage,
        approval: Option<AudioApproval>,
        policy: SubmissionPolicy,
        changed: bool,
    ) -> Self {
        let scheduled = plan.scheduled.len();
        let batches = plan.new_batches.len();
        let pending = plan
            .units
            .len()
            .saturating_sub(plan.receipts.iter().flatten().count());
        let platform = plan.goal == AutomationGoal::Platform;
        let current = !changed && scheduled == 0 && matches!(stage, Stage::Ready | Stage::Accepted);
        let accepted =
            current && stage == Stage::Accepted && approval != Some(AudioApproval::Automatic);
        let can_skip = !plan.blocked() && platform && pending > 0 && !accepted;
        let submit =
            platform && (accepted || (can_skip && policy == SubmissionPolicy::SubmitVerifiedPlan));
        let fee = if batches > 0 {
            format!("将向讯飞提交 {batches} 份作品，可能计费。")
        } else if stage == Stage::Generating {
            "继续当前批次，沿用原朗读设置。".into()
        } else if scheduled > 0 {
            "继续下载或切分已有作品，无需重新提交。".into()
        } else {
            "本次无需向讯飞提交新作品。".into()
        };
        let (next, label, hint) =
            if let Some(issue) = plan.issues.iter().find(|i| i.kind != IssueKind::Notice) {
                let (next, label) = match issue.kind {
                    IssueKind::Voice
                        if matches!(stage, Stage::Draft | Stage::Failed | Stage::Ready) =>
                    {
                        (Next::Voices, "去调整朗读设置")
                    }
                    IssueKind::Input | IssueKind::Catalog if platform => {
                        (Next::Configure, "去配置乐学录入")
                    }
                    _ => (Next::Back, "返回文稿"),
                };
                (next, label.to_owned(), issue.message.clone())
            } else if platform && pending == 0 && !plan.units.is_empty() && current {
                (
                    Next::Done,
                    "完成".into(),
                    "全部录入记录已核对，无需再次提交。".into(),
                )
            } else if submit && pending > 0 {
                let label = if scheduled > 0 {
                    format!("生成后提交乐学 {pending} 份")
                } else {
                    format!("提交乐学 {pending} 份")
                };
                (Next::Start, label, fee)
            } else if current && platform {
                (
                    Next::Confirm,
                    "我已试听，确认音频".into(),
                    "确认后还需单独提交乐学。".into(),
                )
            } else if current {
                (
                    Next::Export,
                    "导出音频".into(),
                    "现有音频可直接导出。".into(),
                )
            } else {
                let label = if stage == Stage::Generating {
                    "接管当前生成".into()
                } else if scheduled == 0 {
                    "核验现有音频".into()
                } else if batches == 0 {
                    format!("继续处理 {scheduled} 段音频")
                } else {
                    format!("生成 {scheduled} 段音频")
                };
                (Next::Start, label, fee)
            };
        Self {
            next,
            label,
            hint,
            can_skip,
            pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::PlanIssue;

    fn example() -> WorkflowPlan {
        WorkflowPlan {
            plan_id: "test".into(),
            job_version: 1,
            draft_revision: 0,
            goal: AutomationGoal::Platform,
            units: vec!["试卷".into()],
            receipts: vec![None],
            new_batches: vec![vec![1, 2]],
            scheduled: vec![1, 2],
            retained: vec![],
            recordings: vec![],
            config: None,
            settings: Default::default(),
            issues: vec![],
        }
    }

    #[test]
    fn catalog_blocker_always_takes_priority_over_submission() {
        let mut plan = example();
        plan.issues.push(PlanIssue {
            kind: IssueKind::Catalog,
            field: "catalog".into(),
            message: "同步目录".into(),
        });
        let summary = PlanSummary::new(
            &plan,
            Stage::Draft,
            None,
            SubmissionPolicy::SubmitVerifiedPlan,
            false,
        );
        assert_eq!(summary.next, Next::Configure);
        assert!(!summary.can_skip);
        assert_eq!(summary.hint, "同步目录");
    }

    #[test]
    fn new_audio_requires_review_even_if_previous_audio_was_accepted() {
        let mut plan = example();
        let review = SubmissionPolicy::ReviewFirst;
        let summary = PlanSummary::new(
            &plan,
            Stage::Accepted,
            Some(AudioApproval::Manual),
            review,
            false,
        );
        assert_eq!(summary.label, "生成 2 段音频");
        assert!(summary.hint.contains("1 份作品"));
        assert!(summary.can_skip);
        plan.scheduled.clear();
        plan.new_batches.clear();
        let automatic = PlanSummary::new(
            &plan,
            Stage::Accepted,
            Some(AudioApproval::Automatic),
            review,
            false,
        );
        assert_eq!(automatic.next, Next::Confirm);
        assert_eq!(
            PlanSummary::new(&plan, Stage::Ready, None, review, false).next,
            Next::Confirm
        );
        let accepted = PlanSummary::new(
            &plan,
            Stage::Accepted,
            Some(AudioApproval::Manual),
            review,
            false,
        );
        assert_eq!(accepted.label, "提交乐学 1 份");
        assert!(!accepted.can_skip);
        plan.goal = AutomationGoal::Audio;
        assert_eq!(
            PlanSummary::new(&plan, Stage::Ready, None, review, false).next,
            Next::Export
        );
        assert_eq!(
            PlanSummary::new(&plan, Stage::Ready, None, review, true).next,
            Next::Start
        );
    }
}
