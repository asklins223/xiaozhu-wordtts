use gpui::{
    Anchor, Context, Div, FontWeight, ListSizingBehavior, Rgba, Stateful, Window, anchored,
    deferred, div, list, point, prelude::*, px,
};
use uuid::Uuid;
use wordtts_protocol::{InputRunStatus, JobSummary, Stage};

use super::ago;
use crate::Desktop;
use crate::app::HistoryChoice;
use crate::components::material::{Surface, alpha, surface};
use crate::components::motion::revealing;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, caption, icon, title};

impl Desktop {
    pub(super) fn history_filter(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let archived = self.history.archived;
        let rail = Segmented::new(
            if archived {
                "history-archived"
            } else {
                "history-recent"
            },
            self.view_motion.history.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
        );
        let recent = self.sheet_tab(
            &rail,
            "history-recent",
            "最近",
            palette,
            cx,
            |this, _, cx| this.show_history_tab(false, cx),
        );
        let archive = self.sheet_tab(
            &rail,
            "history-archived",
            "已归档",
            palette,
            cx,
            |this, _, cx| this.show_history_tab(true, cx),
        );
        rail.track().child(recent).child(archive)
    }

    pub(super) fn history_panel(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let height = (window.viewport_size().height - px(168.)).clamp(px(60.), px(374.));
        let mut body = div()
            .id("history-rows")
            .min_h(px(56.))
            .max_h(height)
            .min_w_0();
        if self.history.jobs.is_empty() && self.history.error.is_none() {
            body = body.child(
                caption(
                    if self.history.loading {
                        "正在读取任务…"
                    } else if self.history.archived {
                        "暂无已归档任务"
                    } else {
                        "导入的文稿将在这里保留进度"
                    },
                    palette.muted,
                )
                .py(px(14.))
                .px(px(9.)),
            );
        } else if !self.history.jobs.is_empty() {
            let weak = cx.weak_entity();
            self.history.list.set_scroll_handler(move |event, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.history.action.take().is_some() {
                        cx.notify();
                    }
                    if event.is_scrolled
                        && event.visible_range.end + 1 >= this.history.jobs.len()
                        && this.history.error.is_none()
                    {
                        this.load_more_history(cx);
                    }
                });
            });
            let entity = cx.entity();
            body = body.child(
                list(self.history.list.clone(), move |index, _, app| {
                    entity.update(app, |this, cx| {
                        this.history
                            .jobs
                            .get(index)
                            .cloned()
                            .map_or_else(
                                || div(),
                                |job| this.history_row(job.as_ref(), palette, cx),
                            )
                            .into_any_element()
                    })
                })
                .with_sizing_behavior(ListSizingBehavior::Infer)
                .w_full()
                .max_h(height),
            );
        }
        let body = self.view_motion.overlay.history_height.fit(
            div().child(body),
            height,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            self.history.loading,
            std::time::Instant::now(),
        );
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(8.))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.history.action.is_some() {
                    this.close_history_menu(window, cx);
                    cx.stop_propagation();
                }
            }))
            .children(self.history.error.clone().map(|error| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(caption(error, palette.error).flex_1().min_w_0())
                    .child(self.control(
                        "history-retry",
                        "刷新列表",
                        Tone::Neutral,
                        !self.history.loading,
                        palette,
                        cx,
                        |this, _, cx| this.load_history(cx),
                    ))
            }))
            .child(body)
            .children(self.history.loading_more.then(|| {
                caption("正在加载更多…", palette.muted)
                    .py(px(6.))
                    .px(px(9.))
            }))
            .children(
                (self.busy == Some("正在打开文稿"))
                    .then(|| caption("正在打开文稿…", palette.muted)),
            )
            .children(self.history_popover(palette, cx))
    }

    fn history_row(&mut self, job: &JobSummary, palette: Palette, cx: &mut Context<Self>) -> Div {
        let id = job.id;
        let current = self.job.as_ref().is_some_and(|open| open.id == id);
        let active = self.history.action.is_some_and(|choice| match choice {
            HistoryChoice::Actions(job) | HistoryChoice::Delete(job) => id == job,
        });
        let editable = !self.history.mutating && !self.history.loading && self.busy.is_none();
        let label = if job.title.trim().is_empty() {
            job.filename.clone()
        } else {
            job.title.clone()
        };
        let (stage_text, stage_color) = history_stage(job.stage, job.entry_status, palette);
        let format = job
            .filename
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_uppercase())
            .filter(|ext| matches!(ext.as_str(), "DOCX" | "XLSX"));
        let mut context = Vec::new();
        if current {
            context.push("当前文稿".into());
        }
        if label != job.filename {
            context.push(job.filename.clone());
        } else if let Some(format) = format {
            context.push(format);
        }
        context.push(ago(job.created_at));
        let body = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(11.))
            .child(
                div()
                    .flex_none()
                    .size(px(34.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(if current {
                        palette.selected
                    } else {
                        palette.field
                    })
                    .child(icon(
                        Icon::Paper,
                        if current {
                            palette.selected_text
                        } else {
                            palette.muted
                        },
                        17.,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(title(label, 14.).truncate())
                    .child(caption(context.join("  ·  "), palette.muted).truncate()),
            )
            .child(
                caption(stage_text, stage_color)
                    .font_weight(FontWeight::MEDIUM)
                    .flex_none()
                    .bg(alpha(stage_color, 0.09))
                    .rounded_full()
                    .px(px(9.))
                    .py(px(3.)),
            );
        let open = self
            .control(
                &format!("job-{id}"),
                body,
                Tone::Neutral,
                editable,
                palette,
                cx,
                move |this, _, cx| {
                    this.history.action = None;
                    this.open_job(id, cx)
                },
            )
            .h(px(52.))
            .flex_1()
            .min_w_0()
            .px(px(8.))
            .justify_start();
        let more = self
            .control(
                &format!("job-actions-{id}"),
                "···",
                Tone::Neutral,
                editable && job.stage != Stage::Generating,
                palette,
                cx,
                move |this, window, cx| {
                    if active {
                        this.close_history_menu(window, cx);
                    } else {
                        this.history.action = Some(HistoryChoice::Actions(id));
                        window.focus(&this.focus_item(&format!("job-archive-{id}"), cx), cx);
                    }
                },
            )
            .size(px(32.))
            .px_0()
            .rounded_full()
            .text_color(palette.muted)
            .when(active, |button| button.bg(palette.track));
        div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .py(px(2.))
            .child(open)
            .child(more.flex_none())
    }

    fn history_popover(&mut self, palette: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let reveal = self.menu_reveal("history-menu", self.history.action.is_some());
        let id = match self.history.action? {
            HistoryChoice::Actions(id) | HistoryChoice::Delete(id) => id,
        };
        let index = self.history.jobs.iter().position(|job| job.id == id)?;
        let row = self.history.list.bounds_for_item(index)?;
        let job = self.history.jobs[index].clone();
        let editable = !self.history.mutating && !self.history.loading && self.busy.is_none();
        let menu = self.history_menu(&job, editable, palette, cx);
        // Paint alongside the list so its scroll mask cannot clip the menu.
        Some(
            div().absolute().child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .position(point(row.right(), row.center().y + px(20.)))
                        .snap_to_window_with_margin(px(12.))
                        .child(revealing(menu, reveal, -4.)),
                )
                .priority(1),
            ),
        )
    }

    fn history_menu(
        &mut self,
        job: &JobSummary,
        editable: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (id, version, archived) = (job.id, job.version, job.archived);
        let confirming = self.history.action == Some(HistoryChoice::Delete(id));
        let surface = surface(Surface::Popover, palette)
            .id("history-job-menu")
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(5.));
        if confirming {
            return surface
                .w(px(232.))
                .p(px(12.))
                .child(title("删除此任务？", 14.))
                .child(caption("任务及生成的音频会一并删除。", palette.muted))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(5.))
                        .pt(px(6.))
                        .child(
                            self.control(
                                "history-cancel-delete",
                                "取消",
                                Tone::Secondary,
                                editable,
                                palette,
                                cx,
                                |this, window, cx| this.close_history_menu(window, cx),
                            )
                            .h(px(30.)),
                        )
                        .child(
                            self.control(
                                "history-confirm-delete",
                                "删除任务",
                                Tone::Neutral,
                                editable,
                                palette,
                                cx,
                                move |this, _, cx| this.delete_history_job(id, version, cx),
                            )
                            .h(px(30.))
                            .text_color(palette.error),
                        ),
                );
        }
        surface
            .w(px(126.))
            .child(
                self.control(
                    &format!("job-archive-{id}"),
                    if archived { "移回最近" } else { "归档" },
                    Tone::Neutral,
                    editable,
                    palette,
                    cx,
                    move |this, _, cx| this.archive_history_job(id, version, !archived, cx),
                )
                .justify_start()
                .h(px(32.)),
            )
            .children(matches!(job.stage, Stage::Draft | Stage::Failed).then(|| {
                self.control(
                    &format!("job-delete-{id}"),
                    "删除…",
                    Tone::Neutral,
                    editable,
                    palette,
                    cx,
                    move |this, window, cx| {
                        this.history.action = Some(HistoryChoice::Delete(id));
                        window.focus(&this.focus_item("history-cancel-delete", cx), cx);
                    },
                )
                .justify_start()
                .h(px(32.))
                .text_color(palette.error)
            }))
    }

    pub(super) fn close_history_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id: Uuid = match self.history.action.take() {
            Some(HistoryChoice::Actions(id) | HistoryChoice::Delete(id)) => id,
            None => return,
        };
        window.focus(&self.focus_item(&format!("job-actions-{id}"), cx), cx);
        cx.notify();
    }
}

fn history_stage(
    stage: Stage,
    entry: Option<InputRunStatus>,
    palette: Palette,
) -> (&'static str, Rgba) {
    match stage {
        Stage::Draft => ("待生成", palette.muted),
        Stage::Generating => ("生成中", palette.selected_text),
        Stage::Ready => ("音频待确认", palette.selected_text),
        Stage::Accepted => entry.map_or(("音频已确认", palette.success), |status| {
            let color = match status {
                InputRunStatus::Succeeded => palette.success,
                InputRunStatus::Ready | InputRunStatus::Running | InputRunStatus::Cancelling => {
                    palette.selected_text
                }
                InputRunStatus::Cancelled | InputRunStatus::Partial | InputRunStatus::Ambiguous => {
                    palette.warning
                }
                InputRunStatus::Failed => palette.error,
            };
            (status.label(), color)
        }),
        Stage::Failed => ("生成失败", palette.error),
    }
}
