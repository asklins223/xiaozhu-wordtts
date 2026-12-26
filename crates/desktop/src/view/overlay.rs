use std::time::Instant;

use gpui::{AnyElement, Context, Div, MouseButton, Stateful, Window, div, point, prelude::*, px};
use wordtts_protocol::{EntryKind, Stage};

use crate::components::material::{Surface, surface};
use crate::components::motion::translated;
use crate::components::segmented::Segmented;
use crate::components::{Icon, Palette, Tone, icon, title};
use crate::{Desktop, Overlay, Theme};

mod audio_import;
mod history;
mod presentation;
mod settings;
mod speech_login;
mod system_input;

use presentation::LayerFrame;
pub(super) use presentation::OverlayMotion;

impl Desktop {
    pub(crate) fn present(&mut self, layer: Overlay, window: &mut Window, cx: &mut Context<Self>) {
        if layer == Overlay::Automation && self.plan_docked() && self.overlay.is_none() {
            self.close_overlay_panel(window, cx);
            return;
        }
        self.return_to_settings =
            self.overlay == Some(Overlay::ReadingSettings) && matches!(layer, Overlay::Voices(_));
        if layer == Overlay::ReadingSettings {
            if self.plan_docked() {
                self.begin_plan_voice_edit();
            }
            self.clear_voice_import_feedback();
        }
        self.overlay = Some(layer);
        if layer == Overlay::Automation {
            self.begin_plan(cx);
        }
        if let Overlay::Voices(target) = layer {
            self.begin_voice_picker(target, cx);
            window.focus(&self.focus_item("voice-search", cx), cx);
        } else {
            window.focus(&self.focus, cx);
        }
        self.focus_workflow_menu();
        cx.notify();
    }

    pub(crate) fn dismiss_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay == Some(Overlay::AutomationReview) && self.saving_workflow_review() {
            return;
        }
        if self.overlay == Some(Overlay::SpeechLogin) {
            self.dismiss_speech_login(cx);
            return;
        }
        if self.overlay == Some(Overlay::AudioImport) && self.cancel_recording_import(cx) {
            return;
        }
        let Some(overlay) = self.front_panel() else {
            return;
        };
        self.overlay = None;
        if overlay == Overlay::Automation {
            self.undock_plan();
        }
        let id = match overlay {
            Overlay::History => "history",
            Overlay::Settings if self.audio_model_settings_requested() => {
                self.close_recording_review(cx);
                "import-existing-audio"
            }
            Overlay::Settings => "settings",
            Overlay::Appearance => "appearance",
            Overlay::Flow => "flow",
            Overlay::Automation => "automation-open",
            Overlay::AutomationReview => {
                self.voice_ui.stop_avatar_prefetch();
                self.overlay = Some(Overlay::Automation);
                self.focus_workflow_menu();
                cx.notify();
                return;
            }
            Overlay::ReadingSettings => {
                if self.editing_plan_voices() {
                    self.return_from_reading(cx);
                    return;
                }
                self.save_reading_settings(cx);
                "reading-settings"
            }
            Overlay::Voices(target) => {
                self.stop_voice_preview();
                self.voice_ui.stop_avatar_prefetch();
                if std::mem::take(&mut self.return_to_settings) {
                    self.overlay = Some(Overlay::ReadingSettings);
                }
                window.focus(&self.focus_item(&target.focus_id(), cx), cx);
                cx.notify();
                return;
            }
            Overlay::AudioImport => {
                self.close_recording_review(cx);
                "import-existing-audio"
            }
            Overlay::SystemInputBatch => {
                self.system_input.close_editor();
                self.system_input.expanded_catalog = None;
                self.overlay = Some(Overlay::SystemInput);
                "overlay-close"
            }
            Overlay::SystemInputReconcile(_) => {
                self.system_input.close_editor();
                self.system_input.error = None;
                "review-mode-entry"
            }
            Overlay::SystemInput => {
                let from_plan = std::mem::take(&mut self.workflow.show_input_draft);
                self.system_input.close_editor();
                self.system_input.expanded_catalog = None;
                if from_plan {
                    self.return_to_plan(cx);
                    return;
                }
                if self.system_input.paper_edit_version.take().is_some() {
                    self.system_input.error = None;
                    self.refresh_system_input(cx);
                    "system-input-revise"
                } else {
                    "system-input"
                }
            }
            Overlay::SpeechLogin => unreachable!(),
        };
        window.focus(&self.focus_item(id, cx), cx);
        cx.notify();
    }

    pub(super) fn overlay_view(
        &mut self,
        overlay: Overlay,
        frame: LayerFrame,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if overlay == Overlay::Automation {
            return self.workflow_popover(frame, palette, window, cx);
        }
        let heading: String = match overlay {
            Overlay::History => "历史任务".into(),
            Overlay::Settings => "设置".into(),
            Overlay::Appearance => "外观".into(),
            Overlay::Flow => "当前流程".into(),
            Overlay::Automation => unreachable!("workflow has its own popover"),
            Overlay::AutomationReview => "挑选建议".into(),
            Overlay::ReadingSettings => "朗读设置".into(),
            Overlay::Voices(target) => format!("为{}选择音色", target.label(&self.speakers())),
            Overlay::AudioImport => "导入已有音频".into(),
            Overlay::SystemInput if self.workflow.show_input_draft => "编辑乐学录入配置".into(),
            Overlay::SystemInput if self.system_input.paper_edit_version.is_some() => {
                "修改录入配置".into()
            }
            Overlay::SystemInput => match self.system_input.kind {
                EntryKind::Paper => "录入试卷",
                EntryKind::Textbook => "录入课文",
            }
            .into(),
            Overlay::SystemInputReconcile(_) => "核对平台记录".into(),
            Overlay::SystemInputBatch => "批量修改".into(),
            Overlay::SpeechLogin => "登录讯飞配音".into(),
        };
        let body = match overlay {
            Overlay::History => self.history_panel(palette, window, cx),
            Overlay::Settings => self.settings_panel(palette, window, cx),
            Overlay::Appearance => self.appearance_panel(palette, cx),
            Overlay::Flow => self.flow_panel(palette, cx),
            Overlay::Automation => unreachable!("workflow has its own popover"),
            Overlay::AutomationReview => self.automation_review_panel(palette, cx),
            Overlay::ReadingSettings => self.reading_settings(palette, window, cx),
            Overlay::Voices(target) => self.voices_panel(target, palette, cx),
            Overlay::AudioImport => self.audio_import_panel(palette, window, cx),
            Overlay::SystemInput => self.system_input_panel(
                window.viewport_size().width >= px(700.),
                palette,
                window,
                cx,
            ),
            Overlay::SystemInputReconcile(index) => {
                self.input_reconciliation_panel(index, palette, cx)
            }
            Overlay::SystemInputBatch => {
                self.textbook_batch_panel(window.viewport_size().width >= px(760.), palette, cx)
            }
            Overlay::SpeechLogin => self.speech_login_panel(palette, cx),
        };
        let page = match overlay {
            Overlay::ReadingSettings => Some(("reading-settings", 0, 0)),
            Overlay::Voices(_) => Some(("reading-settings", 1, 1)),
            Overlay::History => Some((
                "history",
                u64::from(self.history.archived),
                u8::from(self.history.archived),
            )),
            _ => None,
        };
        let body = if let Some((scope, key, order)) = page {
            let frame = self.view_motion.overlay_page.sample(
                scope,
                key,
                order,
                !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
                Instant::now(),
            );
            if frame.moving {
                window.request_animation_frame();
            }
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .opacity(frame.opacity)
                .child(translated(body, point(px(frame.offset), px(0.))))
        } else {
            body
        };
        let wide = overlay.modal();
        let width = window.viewport_size().width;
        let comparing = !self.review.entry_open && self.review.source_open;
        let content_width = if comparing { 1240. } else { 952. };
        let inset = if self.review.model.is_none() {
            25.
        } else if width < px(800.) {
            12.
        } else {
            28.
        };
        let reserved = px(self.view_motion.split.reserved());
        let right = reserved + ((width - reserved - px(content_width)) / 2.).max(px(inset));
        let stable_height = matches!(
            overlay,
            Overlay::AutomationReview
                | Overlay::ReadingSettings
                | Overlay::Voices(_)
                | Overlay::SystemInput
                | Overlay::SystemInputReconcile(_)
                | Overlay::SystemInputBatch
        );
        let editing_input = overlay == Overlay::SystemInput
            && (self.workflow.show_input_draft
                || self.system_input.state.is_none()
                || self.system_input.paper_edit_version.is_some());
        let paper_setup = editing_input && self.system_input.kind == EntryKind::Paper;
        let entry_catalog_missing = editing_input
            && match self.system_input.kind {
                EntryKind::Textbook => !self.system_input.catalog.has_data(),
                EntryKind::Paper => !self.system_input.paper_setup.templates.has_data(),
            };
        let preferred_height = match overlay {
            Overlay::AutomationReview => 480.,
            Overlay::ReadingSettings | Overlay::Voices(_) => 428.,
            Overlay::SystemInputReconcile(_) => 252.,
            Overlay::SystemInput
                if !self.workflow.show_input_draft
                    && self
                        .job
                        .as_ref()
                        .is_some_and(|job| job.stage == Stage::Ready) =>
            {
                208.
            }
            Overlay::SystemInput if entry_catalog_missing => 336.,
            Overlay::SystemInput
                if paper_setup && self.system_input.paper_revision_scope_locked() =>
            {
                let row_height = if width >= px(700.) { 45. } else { 64. };
                (270. + row_height * self.system_input.paper_setup.practice_sections.len() as f32)
                    .min(545.)
            }
            Overlay::SystemInput
                if paper_setup && self.system_input.paper_setup.input_issue.is_some() =>
            {
                300.
            }
            Overlay::SystemInput if paper_setup => 545.,
            Overlay::SystemInput => 520.,
            _ => 552.,
        };
        let preferred_width = if overlay == Overlay::SpeechLogin {
            428.
        } else if overlay == Overlay::AudioImport {
            616.
        } else if overlay == Overlay::SystemInput && preferred_height < 260. {
            464.
        } else if paper_setup {
            672.
        } else if overlay == Overlay::SystemInput {
            704.
        } else if overlay == Overlay::Settings {
            620.
        } else if matches!(overlay, Overlay::SystemInputReconcile(_)) {
            516.
        } else if overlay == Overlay::History {
            580.
        } else if overlay == Overlay::SystemInputBatch {
            760.
        } else if wide {
            640.
        } else {
            286.
        };
        let (preferred_width, preferred_height) = self.view_motion.overlay.size(
            (preferred_width, preferred_height),
            stable_height,
            !self.keyboard_focus && !self.appearance.reduced_motion && !cx.reduce_motion(),
            window,
        );
        let back = matches!(
            overlay,
            Overlay::SystemInputReconcile(_) | Overlay::SystemInputBatch
        ) || (matches!(overlay, Overlay::Voices(_)) && self.return_to_settings)
            || overlay == Overlay::AutomationReview
            || (overlay == Overlay::SystemInput && self.workflow.show_input_draft)
            || (overlay == Overlay::ReadingSettings && self.editing_plan_voices());
        let navigation = match overlay {
            Overlay::History => Some(self.history_filter(palette, cx)),
            Overlay::Settings => Some(self.settings_navigation(palette, cx)),
            _ => None,
        };
        div()
            .id("overlay")
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .p(px(24.))
            .flex()
            .when(wide, |layer| {
                layer.items_center().justify_center().child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(crate::window_shape::corner_radius(window))
                        .bg(palette.scrim)
                        .opacity(frame.scrim),
                )
            })
            .when(!wide, |layer| {
                let (top, right) = match overlay {
                    Overlay::Appearance => (px(45.), px(14.)),
                    Overlay::Flow => (px(91.), right),
                    _ => (px(24.), px(14.)),
                };
                layer.items_start().justify_end().pt(top).pr(right)
            })
            .on_click(cx.listener(|this, _, window, cx| {
                if !matches!(this.overlay, Some(Overlay::AudioImport)) {
                    this.close_overlay_panel(window, cx);
                }
            }))
            .child(translated(
                surface(
                    if wide {
                        Surface::Sheet
                    } else {
                        Surface::Popover
                    },
                    palette,
                )
                .id("sheet")
                .tab_group()
                .w_full()
                .when(stable_height, |sheet| sheet.h(px(preferred_height)))
                .min_h_0()
                .max_w(px(preferred_width))
                .max_h_full()
                .flex()
                .flex_col()
                .gap(px(if wide { 12. } else { 4. }))
                .p(px(if wide { 20. } else { 10. }))
                .opacity(frame.opacity)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.resume_overlay_panel(cx)),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if overlay == Overlay::History {
                        this.close_history_menu(window, cx);
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .children(back.then(|| self.overlay_back(true, palette, cx)))
                                .child(title(heading, if wide { 21. } else { 15. }).truncate()),
                        )
                        .children(navigation)
                        .children(
                            (overlay == Overlay::ReadingSettings)
                                .then(|| self.voice_config_import_button(palette, cx)),
                        )
                        .children((!back).then(|| self.overlay_back(false, palette, cx))),
                )
                .child(
                    div()
                        .when(stable_height, |body| {
                            body.flex().flex_col().flex_1().min_h_0()
                        })
                        .child(body),
                ),
                point(px(0.), px(frame.lift)),
            ))
            .into_any_element()
    }

    pub(super) fn plan_view(
        &mut self,
        frame: Option<LayerFrame>,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let docked = frame.is_none();
        let focus = self.focus_item("automation-menu", cx);
        let body = self.workflow_panel(palette, window, cx);
        let split = &self.view_motion.split;
        let panel = surface(
            if docked {
                Surface::Paper
            } else {
                Surface::Popover
            },
            palette,
        )
        .id("automation-menu")
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
            if this.move_plan_view(&event.keystroke.key, cx) {
                cx.stop_propagation();
            }
        }))
        .tab_group()
        .track_focus(&focus)
        .size_full()
        .max_w(px(super::PLAN_WIDTH))
        .flex()
        .flex_col()
        .overflow_hidden()
        .opacity(
            frame
                .as_ref()
                .map_or_else(|| split.progress.sqrt(), |frame| frame.opacity),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.resume_overlay_panel(cx)),
        )
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(body);
        let container = div()
            .id("plan-frame")
            .absolute()
            .flex()
            .justify_end()
            .occlude();
        let lift = frame.as_ref().map_or(0., |frame| frame.lift);
        let container = if let Some(frame) = frame {
            container
                .inset_0()
                .p(px(12.))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(palette.scrim)
                        .opacity(frame.scrim),
                )
                .on_click(cx.listener(|this, _, window, cx| this.close_overlay_panel(window, cx)))
        } else {
            container
                .right(px(split.right()))
                .top(px(super::TITLE_BAR_HEIGHT + 1.))
                .bottom(px(78.))
                .w(px(super::PLAN_WIDTH))
        };
        container
            .child(translated(panel, point(px(lift), px(0.))))
            .into_any_element()
    }

    fn workflow_popover(
        &mut self,
        frame: LayerFrame,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::components::workflow_orb::{POPOVER_BOTTOM, anchor_right};

        if self.showing_plan() {
            return self.plan_view(Some(frame), palette, window, cx);
        }
        let width = window.viewport_size().width;
        let margin = if width < px(720.) { px(12.) } else { px(25.) };
        let right = anchor_right(width);
        let focus = self.focus_item("automation-menu", cx);
        let wide_popover = self.workflow_popover_wide();
        let max_width = if wide_popover { 344. } else { 284. };
        let body = self.workflow_panel(palette, window, cx);
        div()
            .id("workflow-popover-layer")
            .absolute()
            .inset_0()
            .occlude()
            .size_full()
            .flex()
            .items_end()
            .justify_end()
            .pt(px(16.))
            .pl(margin)
            .pr(right + px(3.))
            .pb(px(POPOVER_BOTTOM))
            .on_click(cx.listener(|this, _, window, cx| this.close_overlay_panel(window, cx)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(crate::window_shape::corner_radius(window))
                    .bg(palette.scrim)
                    .opacity(frame.scrim * 0.45),
            )
            .child(translated(
                surface(Surface::Popover, palette)
                    .id("automation-menu")
                    .track_focus(&focus)
                    .tab_group()
                    .w(px(max_width))
                    .max_w_full()
                    .max_h_full()
                    .overflow_y_scroll()
                    .p(px(14.))
                    .opacity(frame.opacity)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.resume_overlay_panel(cx)),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(body),
                point(px(0.), px(frame.lift)),
            ))
            .into_any_element()
    }

    fn overlay_back(
        &mut self,
        back: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.control(
            "overlay-close",
            icon(
                if back { Icon::ChevronLeft } else { Icon::Close },
                palette.muted,
                16.,
            ),
            Tone::Neutral,
            true,
            palette,
            cx,
            |this, window, cx| this.close_overlay_panel(window, cx),
        )
        .w(px(34.))
        .px_0()
    }

    fn sheet_tab(
        &mut self,
        rail: &crate::components::segmented::Segmented,
        id: &'static str,
        label: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        rail.item(
            id,
            self.control(id, label, rail.tone(id), true, palette, cx, action),
        )
    }

    fn appearance_panel(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let themes = self.theme_picker(palette, cx);
        let transparency = self.control(
            "solid",
            toggle_label("降低透明度", self.appearance.solid, palette),
            Tone::Quiet,
            true,
            palette,
            cx,
            |this, _, cx| {
                this.appearance.solid = !this.appearance.solid;
                this.save_appearance(cx);
            },
        );
        let reduced = self.control(
            "motion",
            toggle_label("减少动态", self.appearance.reduced_motion, palette),
            Tone::Quiet,
            true,
            palette,
            cx,
            |this, _, cx| {
                this.appearance.reduced_motion = !this.appearance.reduced_motion;
                this.save_appearance(cx);
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(themes)
            .child(transparency)
            .child(reduced)
    }

    fn theme_picker(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let rail = Segmented::new(
            self.appearance.theme.label(),
            self.view_motion.theme.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
        );
        rail.track()
            .w_full()
            .children([Theme::System, Theme::Light, Theme::Dark].map(|theme| {
                self.sheet_tab(
                    &rail,
                    theme.label(),
                    theme.label(),
                    palette,
                    cx,
                    move |this, _, cx| this.set_theme(theme, cx),
                )
                .flex_1()
                .px(px(5.))
            }))
    }
}

fn toggle_label(label: &'static str, active: bool, palette: Palette) -> Div {
    let track = div()
        .w(px(33.))
        .h(px(19.))
        .rounded_full()
        .flex()
        .items_center()
        .px(px(2.))
        .bg(if active {
            palette.action
        } else {
            palette.track
        })
        .when(active, |track| track.justify_end())
        .child(div().size(px(15.)).rounded_full().bg(gpui::white()));
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .text_color(palette.ink)
        .child(label)
        .child(track)
}

fn ago(created_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(created_at);
    let delta = now.saturating_sub(created_at);
    if delta < 60 {
        "刚刚".into()
    } else if delta < 3_600 {
        format!("{} 分钟前", delta / 60)
    } else if delta < 86_400 {
        format!("{} 小时前", delta / 3_600)
    } else {
        format!("{} 天前", delta / 86_400)
    }
}
