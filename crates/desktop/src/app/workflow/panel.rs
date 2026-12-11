use gpui::{Context, Div, FontWeight, Rgba, Stateful, Window, div, prelude::*, px};
use wordtts_protocol::{AutomationGoal, InputRunStatus, InputUnitStatus, Stage};

use crate::components::timeline::progress_track;
use crate::components::workflow_orb::OrbMood;
use crate::components::{Icon, Palette, Tone, caption, icon};
use crate::{Desktop, Overlay};

impl Desktop {
    pub(crate) fn workflow_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        if self.job.is_none() {
            return div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().px(px(9.)).pt(px(6.)).child(caption(
                    "导入文稿后，可自动生成音频并录入乐学。",
                    palette.muted,
                )))
                .child(self.workflow_action(
                    "automation-choose-document",
                    "选择文稿",
                    Icon::Paper,
                    palette.blue,
                    self.client.is_some() && self.busy.is_none(),
                    palette,
                    cx,
                    |this, window, cx| {
                        this.dismiss_overlay(window, cx);
                        this.show_files(window, cx);
                    },
                ));
        }
        let mood = self.workflow_mood();
        let mut panel = div().flex().flex_col().gap(px(2.));
        if let Some(status) = self.workflow_panel_status(mood, palette) {
            panel = panel.child(status);
        }
        if self.workflow.active() {
            return panel.child(self.workflow_action(
                "automation-stop",
                "停止自动执行",
                Icon::Stop,
                palette.error,
                mood != OrbMood::Stopping,
                palette,
                cx,
                |this, _, cx| this.stop_workflow(cx),
            ));
        }
        if self.workflow.command {
            return panel;
        }
        if !self.workflow.choices.is_empty() {
            return panel.child(self.workflow_action(
                "automation-save-choices",
                if self.workflow.saving {
                    "正在保存选择"
                } else {
                    "重试保存选择"
                },
                Icon::Reset,
                palette.blue,
                !self.workflow.saving,
                palette,
                cx,
                |this, _, cx| this.flush_choices(cx),
            ));
        }

        let input = self.workflow_input().map(|state| state.status);
        if input.is_some_and(InputRunStatus::is_active) {
            return panel.child(self.workflow_action(
                "automation-stop-input",
                "停止录入",
                Icon::Stop,
                palette.error,
                input == Some(InputRunStatus::Running) && self.busy.is_none(),
                palette,
                cx,
                |this, _, cx| this.stop_system_input(cx),
            ));
        }
        let needs_reconcile = input == Some(InputRunStatus::Ambiguous);
        let can_configure = self
            .job
            .as_ref()
            .is_some_and(|job| job.stage == Stage::Accepted)
            && self.workflow.state.draft.is_some();
        let has_entry = self.document_entry_kind().is_some();
        let can_start = self.busy.is_none();
        let voice_blocked = self.workflow_voice_blocked();
        let input_blocked = self.workflow_input_blocked();
        if self.workflow_review_available() {
            panel = panel.child(self.workflow_action(
                "automation-review",
                "挑选建议",
                Icon::Check,
                palette.blue,
                can_start,
                palette,
                cx,
                |this, window, cx| this.open_workflow_review(window, cx),
            ));
        } else if voice_blocked {
            panel = panel.child(self.workflow_action(
                "automation-adjust-voices",
                "调整角色音色",
                Icon::Waveform,
                palette.blue,
                can_start,
                palette,
                cx,
                |this, window, cx| this.present(Overlay::ReadingSettings, window, cx),
            ));
            if self.workflow_review_needs_model() {
                panel = panel.child(self.workflow_action(
                    "automation-import-model",
                    "导入本机判定模型",
                    Icon::Gear,
                    palette.muted,
                    can_start,
                    palette,
                    cx,
                    |this, window, cx| {
                        this.select_settings_tab(crate::SettingsTab::Extensions, cx);
                        this.present(Overlay::Settings, window, cx);
                    },
                ));
            }
        } else if self.workflow_review_needs_model() {
            panel = panel.child(self.workflow_action(
                "automation-import-model",
                "导入本机判定模型",
                Icon::Gear,
                if input_blocked {
                    palette.muted
                } else {
                    palette.blue
                },
                can_start,
                palette,
                cx,
                |this, window, cx| {
                    this.select_settings_tab(crate::SettingsTab::Extensions, cx);
                    this.present(Overlay::Settings, window, cx);
                },
            ));
        }
        if needs_reconcile || can_configure || input_blocked {
            panel = panel.child(self.workflow_action(
                "automation-edit-input",
                if needs_reconcile {
                    "核对平台记录"
                } else if input_blocked {
                    "处理录入待办"
                } else {
                    "编辑录入配置"
                },
                if needs_reconcile {
                    Icon::Paper
                } else {
                    Icon::Gear
                },
                if needs_reconcile {
                    palette.warning
                } else if input_blocked {
                    palette.warning
                } else {
                    palette.muted
                },
                can_start,
                palette,
                cx,
                move |this, _, cx| {
                    if needs_reconcile {
                        this.show_system_input(cx);
                    } else {
                        this.open_workflow_draft(cx);
                    }
                },
            ));
        }
        let stage = self.job.as_ref().map(|job| job.stage);
        let audio_ready = matches!(stage, Some(Stage::Ready | Stage::Accepted));
        let resume_goal = self.workflow_resume_goal();
        if resume_goal == Some(AutomationGoal::Audio) || !audio_ready {
            panel = panel.child(self.workflow_action(
                "automation-goal-audio",
                if resume_goal == Some(AutomationGoal::Audio) {
                    "自动继续音频任务"
                } else {
                    "只生成音频"
                },
                Icon::Waveform,
                palette.muted,
                can_start,
                palette,
                cx,
                |this, _, cx| this.start_workflow(AutomationGoal::Audio, cx),
            ));
        } else if stage == Some(Stage::Ready) {
            panel = panel.child(self.workflow_action(
                "automation-confirm-audio",
                "确认现有音频",
                Icon::Waveform,
                palette.muted,
                can_start && !self.workflow.command,
                palette,
                cx,
                |this, _, cx| this.confirm_workflow_audio(cx),
            ));
        }
        if has_entry {
            panel = panel.child(self.workflow_action(
                "automation-goal-platform",
                if resume_goal == Some(AutomationGoal::Platform) {
                    "自动继续全流程"
                } else if audio_ready {
                    "继续录入乐学"
                } else {
                    "生成音频并录入乐学"
                },
                Icon::Arrow,
                if voice_blocked || input_blocked {
                    palette.muted
                } else {
                    palette.blue
                },
                self.can_resume_workflow(AutomationGoal::Platform),
                palette,
                cx,
                |this, _, cx| this.start_workflow(AutomationGoal::Platform, cx),
            ));
        }
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.stage == Stage::Generating)
        {
            panel = panel.child(self.workflow_action(
                "automation-stop-generation",
                "停止生成",
                Icon::Stop,
                palette.error,
                can_start,
                palette,
                cx,
                |this, _, cx| this.stop_generation(cx),
            ));
        }
        panel
    }

    fn workflow_panel_status(&self, mood: OrbMood, palette: Palette) -> Option<Div> {
        if self.overlay == Some(Overlay::SystemInput) && self.workflow_input_blocked() {
            return None;
        }
        let input = self.workflow_input();
        let reason = if self.workflow.command {
            None
        } else if self.workflow_input_blocked() {
            Some(if self.workflow.show_input_draft {
                let count = self.system_input.setup_issues().len();
                if count == 0 {
                    "配置已更新，可点击自动继续录入。".to_owned()
                } else {
                    format!("录入配置还剩 {count} 项，请打开待办清单处理。")
                }
            } else {
                "录入配置待处理，点击「处理录入待办」查看全部项目。".to_owned()
            })
        } else {
            match mood {
                OrbMood::NeedsLogin => Some("在浏览器完成登录后会自动继续。".into()),
                OrbMood::NeedsReview
                    if input.is_some_and(|input| input.status == InputRunStatus::Ambiguous) =>
                {
                    Some("请确认平台是否已保存这条记录。".into())
                }
                OrbMood::Failed | OrbMood::NeedsReview | OrbMood::Stopped => self
                    .workflow
                    .error
                    .clone()
                    .or_else(|| {
                        self.current_workflow_run()
                            .and_then(|run| run.message.clone())
                    })
                    .or_else(|| {
                        self.job
                            .as_ref()
                            .filter(|job| job.stage == Stage::Failed)
                            .and_then(|job| job.error.clone())
                    }),
                _ => self.workflow.error.clone().or_else(|| {
                    self.current_workflow_run()
                        .and_then(|run| run.message.clone())
                }),
            }
        };
        if mood == OrbMood::Standby && reason.is_none() {
            return None;
        }
        let label = match (mood, input.map(|state| state.status)) {
            (OrbMood::Standby, _) => "暂时无法继续",
            (OrbMood::Stopping, _) => "正在停止并保存进度",
            (OrbMood::NeedsReview, Some(InputRunStatus::Ambiguous)) => "待核对平台记录",
            (OrbMood::NeedsReview, Some(InputRunStatus::Partial)) => "部分录入完成",
            (OrbMood::NeedsReview, _) if self.workflow_input_blocked() => "录入配置待处理",
            (OrbMood::Entering, Some(InputRunStatus::Running)) => "正在录入乐学",
            (OrbMood::Entering, _) => "正在检查乐学记录",
            _ => mood.label(),
        };
        let progress = match mood {
            OrbMood::Synthesizing | OrbMood::Paused => self
                .progress
                .as_ref()
                .filter(|progress| progress.stage == Stage::Generating && progress.total > 0)
                .map(|progress| {
                    (
                        progress.generated,
                        progress.total,
                        crate::fraction(progress),
                    )
                }),
            OrbMood::Entering => input
                .filter(|state| state.status == InputRunStatus::Running && !state.units.is_empty())
                .map(|state| {
                    let confirmed = state
                        .units
                        .iter()
                        .filter(|unit| unit.status == InputUnitStatus::Confirmed)
                        .count();
                    let total = state.units.len();
                    (confirmed, total, confirmed as f32 / total as f32)
                }),
            _ => None,
        };
        let title = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.ink)
                    .child(label),
            )
            .children(
                progress.map(|(done, total, _)| caption(format!("{done}/{total}"), palette.muted)),
            );
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .text_size(px(12.))
                .px(px(9.))
                .pt(px(5.))
                .pb(px(7.))
                .child(title)
                .children(progress.map(|(_, _, fraction)| progress_track(fraction, palette)))
                .children(reason.map(|reason| caption(reason, palette.muted))),
        )
    }

    fn workflow_action(
        &mut self,
        id: &str,
        label: &'static str,
        symbol: Icon,
        accent: Rgba,
        enabled: bool,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let row = div()
            .flex()
            .items_center()
            .gap(px(9.))
            .child(icon(
                symbol,
                if enabled { accent } else { palette.muted },
                15.,
            ))
            .child(label);
        self.control(id, row, Tone::Neutral, enabled, palette, cx, action)
            .w_full()
            .h(px(34.))
            .px(px(8.))
            .rounded(px(8.))
            .justify_start()
    }

    pub(crate) fn focus_workflow_menu(&mut self) {
        if self.overlay == Some(Overlay::Automation) && self.keyboard_focus {
            self.focus_after_render = Some("automation-menu");
        }
    }
}
