use gpui::{Context, Div, FontWeight, Rgba, Stateful, Window, div, prelude::*, px};
use wordtts_protocol::{InputRunStatus, InputUnitStatus, Stage};

use crate::components::timeline::progress_track;
use crate::components::workflow_orb::OrbMood;
use crate::components::{Icon, Palette, Tone, caption, icon};
use crate::{Desktop, Overlay};

impl Desktop {
    pub(crate) fn showing_plan(&self) -> bool {
        self.job.is_some()
            && !self.workflow.active()
            && self.next_workflow_action() == Some(wordtts_protocol::WorkflowAction::Plan)
    }

    pub(crate) fn workflow_panel(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
        if self.showing_plan() {
            return self.plan_panel(palette, window, cx);
        }
        let mood = self.workflow_mood();
        let mut panel = div().flex().flex_col().gap(px(2.));
        if let Some(status) = self.workflow_panel_status(mood, palette) {
            panel = panel.child(status);
        }
        if self.workflow.active() {
            if let Some(job) = &self.job
                && job.stage == Stage::Generating
            {
                let paused = job.generation_paused;
                panel = panel.child(self.workflow_action(
                    "plan-pause",
                    if paused {
                        "继续生成"
                    } else {
                        "暂停生成"
                    },
                    if paused { Icon::Play } else { Icon::Pause },
                    palette.blue,
                    mood != OrbMood::Stopping,
                    palette,
                    cx,
                    move |this, _, cx| this.set_generation_paused(!paused, cx),
                ));
            }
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
        if self.workflow.pending() {
            return panel.child(self.pending_choices(palette, cx));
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
        if let Some(work) = self
            .workflow
            .state
            .pending_speech
            .iter()
            .find(|w| w.works_id.is_none())
            .cloned()
        {
            return panel.child(self.pending_panel(work, palette, cx));
        }
        if input == Some(InputRunStatus::Ambiguous) {
            return panel.child(self.workflow_action(
                "automation-reconcile",
                "核对乐学原记录",
                Icon::Paper,
                palette.warning,
                true,
                palette,
                cx,
                |this, _, cx| this.show_system_input(cx),
            ));
        }
        panel
    }

    pub(super) fn pending_choices(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let panel = div().flex().flex_col().gap(px(9.));
        if let Some(id) = self.workflow.job_id
            && let Some((remote, diffs)) = self.workflow.conflicts.get(&id)
        {
            let heading = if diffs.changed_again {
                "草稿仍在更新，已暂停自动合并"
            } else {
                "有同时修改的字段"
            };
            let revision = remote.draft_revision;
            if diffs.fields.is_empty() {
                return panel
                    .child(caption(heading, palette.warning))
                    .child(caption(
                        format!("已读取服务器第 {revision} 版，独立修改可以合并。"),
                        palette.muted,
                    ))
                    .child(self.control(
                        "retry-merge",
                        "继续合并",
                        Tone::Secondary,
                        true,
                        palette,
                        cx,
                        move |this, _, cx| {
                            this.resolve_conflict(id, super::draft::Resolution::Server, cx)
                        },
                    ));
            }
            let rows = diffs
                .fields
                .iter()
                .map(|line| caption(line.clone(), palette.ink).py(px(4.)))
                .collect::<Vec<_>>();
            return panel
                .child(caption(heading, palette.warning).font_weight(FontWeight::SEMIBOLD))
                .child(caption(
                    format!("服务器第 {revision} 版 · 其他独立修改将自动合并"),
                    palette.muted,
                ))
                .children(rows)
                .child(self.control(
                    "choose-server",
                    "冲突项用服务器值",
                    Tone::Secondary,
                    true,
                    palette,
                    cx,
                    move |this, _, cx| {
                        this.resolve_conflict(id, super::draft::Resolution::Server, cx)
                    },
                ))
                .child(self.control(
                    "choose-local",
                    "冲突项用本机值",
                    Tone::Quiet,
                    true,
                    palette,
                    cx,
                    move |this, _, cx| {
                        this.resolve_conflict(id, super::draft::Resolution::Local, cx)
                    },
                ));
        }

        let saving = self.workflow.saving || self.workflow.writing;
        panel
            .children(
                self.workflow
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error)),
            )
            .child(self.workflow_action(
                "automation-save-choices",
                if saving {
                    "正在保存选择…"
                } else {
                    "重试保存选择"
                },
                Icon::Reset,
                palette.blue,
                !saving,
                palette,
                cx,
                |this, _, cx| {
                    if let Some(id) = this.workflow.job_id {
                        this.workflow.failed_choices.remove(&id);
                    }
                    this.persist_choices(cx);
                },
            ))
    }

    fn workflow_panel_status(&self, mood: OrbMood, palette: Palette) -> Option<Div> {
        if self.overlay == Some(Overlay::SystemInput) && self.workflow_input_blocked() {
            return None;
        }
        let input = self.workflow_input();
        let reason = if self.workflow.command {
            None
        } else if let Some(message) = &self.workflow.connection_error {
            Some(message.clone())
        } else if self.workflow_input_blocked() {
            Some(if self.workflow.show_input_draft {
                let count = self.system_input.setup_issues().len();
                if count == 0 {
                    "配置已更新，可点击自动继续录入。".to_owned()
                } else {
                    format!("录入配置还剩 {count} 项，请打开待办清单处理。")
                }
            } else {
                "录入配置待处理，请在执行计划中核对目录与配置。".to_owned()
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
            .gap(px(6.))
            .child(crate::components::document_mark::mark(
                palette.selected_text,
                15.,
            ))
            .child(
                div()
                    .flex_1()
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
        if self.front_panel() == Some(Overlay::Automation) && self.keyboard_focus {
            self.focus_after_render = Some("automation-menu");
        }
    }
}
