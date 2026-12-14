use std::time::Instant;

use gpui::{Context, Div, Stateful, Window, div, point, prelude::*, px};
use wordtts_protocol::{EntryKind, Stage};

use crate::Desktop;
use crate::app::config_clipboard::ConfigCopy;
use crate::components::material::{Surface, surface};
use crate::components::motion::translated;
use crate::components::{Icon, Palette, Tone, caption, disclosure_chevron, icon, title, with_tip};
use crate::system_input::{PaperPicker, RegionStep, SystemInputField};

mod batch;
mod paper;
mod progress;
mod textbook;

impl Desktop {
    fn input_audio_confirmation(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let count = self.job.as_ref().map_or(0, |job| job.audio.len());
        let confirm = self.control(
            "system-input-confirm-audio",
            if self.busy.is_some() {
                "正在确认…"
            } else {
                "确认音频"
            },
            Tone::Primary,
            self.busy.is_none() && count > 0,
            palette,
            cx,
            |this, _, cx| this.confirm_system_input_audio(cx),
        );
        div()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(title(format!("{count} 段 MP3 待确认"), 21.))
            .child(caption("确认音频后选择录入目标。", palette.muted))
            .children(
                self.system_input
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error)),
            )
            .child(div().flex_1())
            .child(div().flex_none().flex().justify_end().child(confirm))
    }

    fn source_summary(&self, is_textbook: bool) -> (String, String) {
        let Some(job) = self.job.as_ref() else {
            return (String::new(), String::new());
        };
        let count = if is_textbook {
            self.system_input
                .textbook
                .as_ref()
                .map_or(0, |draft| draft.units.len())
        } else {
            job.manuscript
                .review
                .as_ref()
                .map_or(0, |review| review.counts().entries)
        };
        let unit = if is_textbook { "条记录" } else { "道题" };
        (
            job.manuscript.title.clone(),
            if self.workflow.show_input_draft {
                let selected = job
                    .manuscript
                    .segments
                    .iter()
                    .filter(|s| s.included)
                    .count();
                format!("{count} {unit} · 已选 {selected} 段音频")
            } else {
                format!("{count} {unit} · {} 段音频", job.audio.len())
            },
        )
    }

    fn input_setup_panel(
        &mut self,
        roomy: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_textbook = self.system_input.kind == EntryKind::Textbook;
        let error = self.system_input.error.clone();
        if is_textbook && self.system_input.textbook.is_none() {
            return div()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(caption(
                    error.unwrap_or_else(|| "课文配置尚未读取".into()),
                    palette.error,
                ))
                .child(div().flex_1())
                .child(div().flex().justify_end().child(self.control(
                    "system-input-reload-textbook",
                    "重新读取",
                    Tone::Secondary,
                    true,
                    palette,
                    cx,
                    |this, _, cx| this.refresh_system_input(cx),
                )));
        }

        let picker = (!is_textbook)
            .then_some(self.system_input.paper_picker)
            .flatten();

        let textbook_sync = is_textbook && !self.system_input.catalog.has_data();
        let has_multiple_records = is_textbook
            && self
                .system_input
                .textbook
                .as_ref()
                .is_some_and(|draft| draft.units.len() > 1);
        let catalog_busy = if is_textbook {
            self.system_input.catalog.busy()
        } else {
            self.system_input.paper_setup.templates.busy()
        };
        let catalog_missing = if is_textbook {
            !self.system_input.catalog.has_data()
        } else {
            !self.system_input.paper_setup.templates.has_data()
        };
        let paper_blocker = self
            .system_input
            .paper_setup
            .input_issue
            .clone()
            .filter(|_| !is_textbook);
        let setup_blocked = picker.is_none() && (catalog_missing || paper_blocker.is_some());
        let editing = self.system_input.inline_editor_field.is_some();
        let issues = self.system_input.setup_issues();
        let issue = issues.first().cloned();
        let field = issue.as_ref().and_then(|issue| issue.field);
        let target = field.filter(|_| !is_textbook && !setup_blocked && picker.is_none());
        if self
            .system_input
            .issue_anchor
            .as_ref()
            .map(|(field, _)| *field)
            != target
        {
            self.system_input.issue_anchor = target.map(|field| {
                (
                    field,
                    gpui::ScrollAnchor::for_handle(self.system_input.setup_scroll.clone()),
                )
            });
        }
        let content = if let Some(picker) = picker {
            self.paper_picker_panel(picker, palette, cx)
        } else if let Some(message) = &paper_blocker {
            div().flex_1().min_h_0().child(
                surface(Surface::Dock, palette)
                    .w_full()
                    .p(px(12.))
                    .child(caption(message.clone(), palette.warning)),
            )
        } else if setup_blocked {
            self.entry_catalog_guide(is_textbook, catalog_busy, palette, cx)
        } else if is_textbook {
            self.textbook_setup(roomy, palette, window, cx)
        } else {
            let form = self.paper_setup_panel(roomy, palette, cx);
            self.scroll_setup_fields(form, cx)
        };
        let (page_key, page_order) = match picker {
            Some(PaperPicker::Region(_)) => match self.system_input.region_step {
                RegionStep::Province => (1, 1),
                RegionStep::City => (2, 2),
                RegionStep::District => (3, 1),
            },
            Some(PaperPicker::Template) => (4, 1),
            None => (0, 0),
        };
        let frame = self.view_motion.system_input_page.sample(
            "system-input",
            page_key,
            page_order,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            Instant::now(),
        );
        if frame.moving {
            window.request_animation_frame();
        }
        let content = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .opacity(frame.opacity)
            .child(translated(content, point(px(frame.offset), px(0.))));
        let locate_issue = field
            .is_some_and(|field| is_textbook || self.system_input.can_locate_paper_field(field));
        let catalog_error = is_textbook
            .then(|| self.system_input.catalog.detail())
            .flatten()
            .and_then(|(message, failed)| failed.then_some(message.to_owned()));
        let footer_message = if editing {
            None
        } else if let Some(message) = catalog_error.as_ref().filter(|_| textbook_sync) {
            Some(caption(message.clone(), palette.error))
        } else if catalog_busy {
            Some(caption("正在同步目录…", palette.muted))
        } else if textbook_sync {
            Some(caption("同步后核对教材和课时", palette.muted))
        } else if is_textbook && let Some(message) = self.system_input.catalog.warning() {
            Some(caption(message.to_owned(), palette.warning))
        } else if let Some(issue) = &issue {
            let message = if issues.len() > 1 {
                format!("{}，另有 {} 项待补齐", issue.message, issues.len() - 1)
            } else {
                issue.message.clone()
            };
            Some(caption(message, palette.warning))
        } else {
            Some(caption("配置已齐全", palette.success))
        };
        let idle = self.busy.is_none();
        let can_start = issues.is_empty()
            && (is_textbook || self.system_input.paper_setup.templates.has_data());
        // 已确认音频且没有在执行的录入任务时，两个入口使用同一个表单和提交动作。
        let direct = self
            .job
            .as_ref()
            .is_some_and(|j| j.stage == Stage::Accepted)
            && self.system_input.state.is_none();
        let return_only = self.workflow.show_input_draft && !direct;
        let (action_label, action_enabled) = if !idle {
            ("正在准备…", false)
        } else if editing {
            ("保存字段", true)
        } else if textbook_sync {
            ("同步教材目录", !catalog_busy)
        } else if locate_issue {
            ("定位待填项", !catalog_busy)
        } else if return_only {
            ("返回执行计划", can_start && !catalog_busy)
        } else if self.system_input.paper_edit_version.is_some() {
            ("保存并录入", can_start && !catalog_busy)
        } else {
            ("开始录入", can_start && !catalog_busy)
        };
        let assist = (!editing
            && picker.is_none()
            && !return_only
            && self.system_input.paper_edit_version.is_none())
        .then(|| {
            self.control(
                "input-assist",
                if self.workflow.show_input_draft {
                    "返回执行计划"
                } else {
                    "智能辅助"
                },
                Tone::Secondary,
                idle && !catalog_busy && !self.workflow.active(),
                palette,
                cx,
                |this, _, cx| {
                    this.assist_entry(cx);
                },
            )
        });
        let footer_action = self
            .control(
                "system-input-start",
                action_label,
                Tone::Primary,
                action_enabled,
                palette,
                cx,
                move |this, window, cx| {
                    if editing {
                        this.save_inline_field(cx);
                    } else if textbook_sync {
                        this.sync_textbook_catalog(cx);
                    } else if locate_issue {
                        if is_textbook {
                            this.locate_system_input_issue(window, cx);
                        } else if let Some(field) = field {
                            this.locate_paper_issue(field, window, cx);
                        }
                    } else if return_only {
                        this.assist_entry(cx);
                    } else {
                        this.start_system_input(cx);
                    }
                },
            )
            .rounded_full()
            .px(px(16.));
        let batch = (has_multiple_records && !textbook_sync && !setup_blocked)
            .then(|| self.textbook_batch_button(palette, cx));
        let copy = (can_start && !editing).then(|| {
            self.control(
                "system-input-copy-setup",
                ConfigCopy::Entry.label(),
                Tone::Quiet,
                idle,
                palette,
                cx,
                |this, _, cx| this.copy_system_input_setup(cx),
            )
        });
        let sync = if picker.is_some() || paper_blocker.is_some() {
            None
        } else if is_textbook && self.system_input.catalog.has_data() {
            Some(self.textbook_sync_button("textbook-header-sync", Tone::Selected, palette, cx))
        } else if !is_textbook && self.system_input.paper_setup.templates.has_data() {
            Some(self.paper_sync_button("paper-header-sync", Tone::Selected, palette, cx))
        } else {
            None
        };
        let (source_title, totals) = self.source_summary(is_textbook);
        let import = (picker.is_none()
            && !setup_blocked
            && !self.system_input.paper_revision_scope_locked())
        .then(|| {
            self.control(
                "system-input-import-config",
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .children(
                        self.system_input
                            .config_imported
                            .then(|| icon(Icon::Check, palette.success, 13.)),
                    )
                    .child("导入配置"),
                Tone::Secondary,
                idle,
                palette,
                cx,
                |this, _, cx| this.import_system_input_from_clipboard(cx),
            )
            .h(px(30.))
            .w(px(94.))
            .flex_none()
        });
        div()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::Paper, palette.muted, 14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .flex_1()
                            .min_w_0()
                            .child(caption(source_title, palette.ink).truncate().min_w_0())
                            .child(caption(format!("乐学 · {totals}"), palette.muted).flex_none()),
                    )
                    .children(sync)
                    .children(import)
                    .children(assist),
            )
            .child(content)
            .children(error.map(|error| caption(error, palette.error).flex_none()))
            .children((picker.is_none() && !setup_blocked).then(|| {
                div()
                    .flex_none()
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(palette.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(div().flex_1().min_w_0().children(footer_message))
                    .children(batch)
                    .children(copy)
                    .child(footer_action)
            }))
    }

    fn entry_catalog_guide(
        &mut self,
        is_textbook: bool,
        busy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let detail = if is_textbook {
            self.system_input.catalog.detail()
        } else {
            self.system_input.paper_setup.templates.detail()
        };
        let error = detail.and_then(|(message, failed)| failed.then(|| message.to_owned()));
        let noun = if is_textbook {
            "教材目录"
        } else {
            "试卷模板"
        };
        let heading = if busy {
            format!("正在同步{noun}…")
        } else {
            format!("还没有可用的{noun}")
        };
        let body = if busy {
            "请在打开的乐学页面完成登录，读取完成后会自动继续。".to_owned()
        } else if is_textbook {
            "同步后会自动匹配课文章节、课时和音频。".to_owned()
        } else {
            "同步后会自动匹配试卷名称、地区和题型。".to_owned()
        };
        let label = if busy {
            "正在同步…"
        } else if is_textbook {
            "同步目录"
        } else {
            "同步模板"
        };
        let action = self
            .control(
                "entry-sync-catalog",
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(Icon::Download, palette.on_action, 14.))
                    .child(label),
                Tone::Primary,
                !busy && self.busy.is_none(),
                palette,
                cx,
                move |this, _, cx| {
                    if is_textbook {
                        this.sync_textbook_catalog(cx);
                    } else {
                        this.sync_paper_templates(cx);
                    }
                },
            )
            .h(px(34.))
            .rounded_full()
            .px(px(14.));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(18.))
            .child(
                surface(Surface::Dock, palette)
                    .w_full()
                    .max_w(px(560.))
                    .p(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        div()
                            .size(px(40.))
                            .flex_none()
                            .rounded(px(12.))
                            .bg(palette.selected)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(Icon::Download, palette.selected_text, 19.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(title(heading, 16.))
                            .child(caption(body, palette.muted))
                            .children(error.map(|error| caption(error, palette.error))),
                    )
                    .child(action.flex_none()),
            )
    }

    fn scroll_setup_fields(&self, fields: Div, cx: &mut Context<Self>) -> Div {
        let scroll = div()
            .id("system-input-setup-scroll")
            .track_scroll(&self.system_input.setup_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pr(px(10.))
            .on_click(cx.listener(|this, _, _, cx| {
                if this
                    .system_input
                    .expanded_catalog
                    .is_some_and(SystemInputField::is_paper_search)
                {
                    this.close_paper_search(cx);
                } else if this.system_input.expanded_catalog.take().is_some() {
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !event.is_held {
                    if this
                        .system_input
                        .expanded_catalog
                        .is_some_and(SystemInputField::is_paper_search)
                    {
                        this.close_paper_search(cx);
                        cx.stop_propagation();
                    } else if this.system_input.expanded_catalog.take().is_some() {
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.system_input.inline_editor_field.is_some() {
                        this.cancel_inline_field(cx);
                        cx.stop_propagation();
                    }
                }
            }))
            .child(fields.flex_none());
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(scroll)
    }

    fn inline_value_field(
        &mut self,
        id: &str,
        field: SystemInputField,
        value: String,
        suffix: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.system_input.inline_editor_field == Some(field) {
            return self.inline_field_editor(field, palette, cx);
        }
        let (label, color) = if value.trim().is_empty() {
            ("点击填写".into(), palette.muted)
        } else {
            (format!("{value}{suffix}"), palette.ink)
        };
        div().w_full().child(
            self.control(
                id,
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_color(color)
                    .child(label),
                Tone::Secondary,
                self.busy.is_none(),
                palette,
                cx,
                move |this, window, cx| {
                    this.start_inline_field_edit(field, value.clone(), window, cx)
                },
            )
            .w_full()
            .px(px(9.))
            .justify_start()
            .cursor_text(),
        )
    }

    fn setup_disclosure(
        &mut self,
        id: &str,
        label: &'static str,
        summary: String,
        progress: f32,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.control(
            id,
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(9.))
                .child(div().flex_none().child(label))
                .child(
                    caption(summary, palette.muted)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(disclosure_chevron(progress, palette.muted, 12.)),
            Tone::Neutral,
            self.busy.is_none(),
            palette,
            cx,
            action,
        )
        .w_full()
        .h(px(34.))
        .px(px(7.))
    }

    fn inline_field_editor(
        &mut self,
        field: SystemInputField,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.system_input.inline_editor_field != Some(field) {
            return div();
        }
        let input = self
            .input_editor(field.title(), palette, cx)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .border_0()
            .text_size(px(13.))
            .px(px(8.));
        let cancel = with_tip(
            self.control(
                "inline-editor-cancel",
                icon(Icon::Close, palette.muted, 12.),
                Tone::Quiet,
                true,
                palette,
                cx,
                |this, _, cx| this.cancel_inline_field(cx),
            )
            .size(px(25.))
            .px_0(),
            "取消",
            palette,
        );
        let save = with_tip(
            self.control(
                "inline-editor-save",
                icon(Icon::Check, palette.selected_text, 14.),
                Tone::Quiet,
                self.busy.is_none(),
                palette,
                cx,
                |this, _, cx| this.save_inline_field(cx),
            )
            .size(px(25.))
            .px_0(),
            "保存",
            palette,
        );
        div()
            .h(px(36.))
            .flex()
            .items_center()
            .pr(px(3.))
            .rounded(px(10.))
            .border_1()
            .border_color(palette.focus)
            .bg(palette.field)
            .child(input)
            .child(cancel)
            .child(save)
    }

    pub(super) fn system_input_panel(
        &mut self,
        roomy: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if !self.workflow.show_input_draft
            && self
                .job
                .as_ref()
                .is_some_and(|job| job.stage == Stage::Ready)
        {
            return self.input_audio_confirmation(palette, cx);
        }
        if self.system_input.loading {
            return div().child(caption("正在读取录入状态…", palette.muted));
        }
        let Some(state) = self.system_input.state.clone().filter(|_| {
            !self.workflow.show_input_draft && self.system_input.paper_edit_version.is_none()
        }) else {
            return self.input_setup_panel(roomy, palette, window, cx);
        };
        self.system_input_progress(state, palette, cx)
    }

    fn input_editor(
        &mut self,
        placeholder: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.focus_item("system-input-editor", cx);
        let editor = self.system_input.editor.clone().map(|editor| {
            editor.update(cx, |editor, _| editor.style(placeholder, palette));
            editor
        });
        div()
            .id("system-input-editor")
            .flex()
            .items_center()
            .min_h(px(42.))
            .px(px(12.))
            .rounded(px(10.))
            .bg(palette.field)
            .border_1()
            .border_color(if self.keyboard_focus {
                palette.focus
            } else {
                palette.rim
            })
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(palette.ink)
            .children(editor)
            .on_click(move |_, window, cx| {
                window.focus(&focus, cx);
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, event, _, cx| this.system_input_editor_key(event, cx)))
    }
}

fn tag(text: impl Into<gpui::SharedString>, fill: gpui::Rgba, color: gpui::Rgba) -> Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(fill)
        .child(caption(text, color))
}

fn input_value_control_left(value: String, empty: bool, open: f32, palette: Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .truncate()
                .text_left()
                .text_color(if empty { palette.muted } else { palette.ink })
                .child(value),
        )
        .child(disclosure_chevron(open, palette.muted, 12.))
}

fn field_frame(label: &str, control: impl gpui::IntoElement, palette: Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(caption(label.to_owned(), palette.muted))
        .child(control)
}

fn form_row(fields: Vec<Div>) -> Div {
    let mut row = div().w_full().flex().items_start().gap(px(12.));
    for field in fields {
        row = row.child(field.flex_1().min_w_0());
    }
    row
}
