//! 底部只提供当前确实可用的下一步。切换目标、重新预检都会撤销自动提交。
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    Voices,
    Configure,
    Back,
    Start,
    Confirm,
    Keep,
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
        let unchanged_audio =
            changed && scheduled == 0 && matches!(stage, Stage::Ready | Stage::Accepted);
        let can_skip = !plan.blocked() && platform && pending > 0 && !accepted && !unchanged_audio;
        let submit =
            platform && (accepted || (can_skip && policy == SubmissionPolicy::SubmitVerifiedPlan));
        let fee = if batches > 0 {
            format!("讯飞 {batches} 份作品，可能计费。")
        } else if stage == Stage::Generating {
            "继续当前批次，沿用原朗读设置。".into()
        } else if scheduled > 0 {
            "继续下载或切分已有作品，无需重新提交。".into()
        } else {
            "本次无需向讯飞提交新作品。".into()
        };
        let (next, label, hint) = if let Some(issue) =
            plan.issues.iter().find(|i| i.kind != IssueKind::Notice)
        {
            let (next, label) = match issue.kind {
                IssueKind::Voice if stage != Stage::Generating => (Next::Voices, "去调整朗读设置"),
                IssueKind::Catalog if platform => (
                    Next::Configure,
                    if matches!(plan.config, Some(SystemInputConfig::Paper(_))) {
                        "去同步试卷模板"
                    } else {
                        "去同步教材目录"
                    },
                ),
                IssueKind::Input if platform => (Next::Configure, "去配置乐学录入"),
                _ => (Next::Back, "返回文稿"),
            };
            (next, label.to_owned(), issue.message.clone())
        } else if unchanged_audio {
            let recordings = plan.recordings.len();
            if recordings == plan.retained.len() && recordings > 0 {
                (
                    Next::Keep,
                    "保留原录音".into(),
                    format!(
                        "{recordings} 段均为导入录音。本次调整不会改变原声。保留录音将撤销调整。"
                    ),
                )
            } else {
                (
                    Next::Keep,
                    "保留现有音频".into(),
                    "当前方式不会更新已有音频。保留将撤销本次朗读调整，也可先查看重做范围。".into(),
                )
            }
        } else if platform && pending == 0 && !plan.units.is_empty() && current {
            (
                Next::Done,
                "查看录入结果".into(),
                format!("乐学已确认 {} 份，无需再次提交。", plan.units.len()),
            )
        } else if submit && pending > 0 {
            let label = if scheduled > 0 {
                format!("生成后提交乐学 {pending} 份")
            } else {
                format!("提交乐学 {pending} 份")
            };
            let hint = if scheduled > 0 {
                fee
            } else if accepted {
                format!(
                    "音频已确认 · 使用现有 {} 段音频提交乐学。",
                    plan.retained.len()
                )
            } else {
                "跳过试听，核验现有音频后直接提交乐学。".into()
            };
            (Next::Start, label, hint)
        } else if current && platform {
            (
                Next::Confirm,
                format!("确认这 {} 段音频", plan.retained.len()),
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
            } else if platform {
                format!("生成 {scheduled} 段并等待试听")
            } else {
                format!("生成 {scheduled} 段音频")
            };
            let hint = if platform {
                if batches > 0 {
                    format!("{fee}本次暂不提交乐学。")
                } else {
                    format!("{fee}完成后等待试听，暂不提交乐学。")
                }
            } else {
                fee
            };
            (Next::Start, label, hint)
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
        assert_eq!(summary.label, "去同步教材目录");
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
        assert_eq!(summary.label, "生成 2 段并等待试听");
        assert!(summary.hint.contains("暂不提交乐学"));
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
            Next::Keep
        );
    }

    #[test]
    fn preserving_all_recordings_requires_an_explicit_choice_after_voice_changes() {
        let mut plan = example();
        plan.new_batches.clear();
        plan.scheduled.clear();
        plan.recordings = (1..=6).collect();
        plan.retained = plan.recordings.clone();
        for stage in [Stage::Ready, Stage::Accepted] {
            let summary = PlanSummary::new(
                &plan,
                stage,
                None,
                SubmissionPolicy::SubmitVerifiedPlan,
                true,
            );
            assert_eq!(summary.next, Next::Keep);
            assert!(!summary.can_skip);
            assert_eq!(summary.label, "保留原录音");
            assert!(summary.hint.contains("6 段均为导入录音"));
        }
        plan.scheduled = std::mem::take(&mut plan.retained);
        plan.recordings.clear();
        plan.new_batches.push(plan.scheduled.clone());
        let summary = PlanSummary::new(
            &plan,
            Stage::Accepted,
            Some(AudioApproval::Manual),
            SubmissionPolicy::ReviewFirst,
            true,
        );
        assert_eq!(summary.next, Next::Start);
        assert_eq!(summary.label, "生成 6 段并等待试听");
        assert!(summary.hint.contains("1 份作品"));
        let submit = PlanSummary::new(
            &plan,
            Stage::Accepted,
            Some(AudioApproval::Manual),
            SubmissionPolicy::SubmitVerifiedPlan,
            true,
        );
        assert_eq!(submit.label, "生成后提交乐学 1 份");
        assert!(submit.hint.contains("可能计费"));
    }

    #[test]
    fn receipts_leave_only_pending_units_and_then_open_results() {
        let mut plan = example();
        plan.retained = std::mem::take(&mut plan.scheduled);
        plan.new_batches.clear();
        plan.receipts[0] = Some(wordtts_protocol::EntryReceipt {
            external_record_id: "paper-1".into(),
            canonical_key: "key".into(),
            evidence_hash: "verified".into(),
            verified_at: 1,
            manual: false,
        });
        let summary = |p: &WorkflowPlan| {
            PlanSummary::new(
                p,
                Stage::Accepted,
                Some(AudioApproval::Manual),
                SubmissionPolicy::ReviewFirst,
                false,
            )
        };
        let done = summary(&plan);
        assert_eq!(done.next, Next::Done);
        assert_eq!(done.pending, 0);
        assert!(!done.can_skip);
        plan.units.push("第二份".into());
        plan.receipts.push(None);
        let remaining = summary(&plan);
        assert_eq!(remaining.label, "提交乐学 1 份");
        assert_eq!(remaining.pending, 1);
    }
}
