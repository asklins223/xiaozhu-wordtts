use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, Context, Div, FontWeight, MouseButton, Pixels, SharedString, Stateful, canvas, div,
    prelude::*, px, relative,
};
use wordtts_protocol::{Job, Stage, VoiceParams, VoiceSettings, VoiceSettingsRequest, VoiceSlot};

use super::clipboard::ImportFeedback;
use super::{Speaker, VoiceTarget};
use crate::app::config_clipboard::ConfigCopy;
use crate::components::{Icon, Palette, Tone, caption, icon, title, with_tip};
use crate::{Desktop, Overlay};

enum VoiceSave {
    Saved(Job),
    Conflict(Job),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Parameter {
    Rate,
    Pitch,
    Volume,
}

impl Parameter {
    const ALL: [Self; 3] = [Self::Rate, Self::Pitch, Self::Volume];

    fn name(self) -> &'static str {
        match self {
            Self::Rate => "语速",
            Self::Pitch => "语调",
            Self::Volume => "音量",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Rate => "rate",
            Self::Pitch => "pitch",
            Self::Volume => "volume",
        }
    }

    fn get(self, params: VoiceParams) -> u16 {
        match self {
            Self::Rate => params.rate,
            Self::Pitch => params.pitch,
            Self::Volume => params.volume,
        }
    }

    fn set(self, params: &mut VoiceParams, value: u16) {
        *match self {
            Self::Rate => &mut params.rate,
            Self::Pitch => &mut params.pitch,
            Self::Volume => &mut params.volume,
        } = value;
    }
}

impl Desktop {
    pub(crate) fn voice_config_import_button(
        &mut self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.control(
            "voice-import-config",
            "导入音色配置",
            Tone::Secondary,
            self.busy.is_none(),
            palette,
            cx,
            |this, _, cx| this.import_voice_config(cx),
        )
        .h(px(32.))
        .rounded_full()
    }

    pub(crate) fn reading_settings(
        &mut self,
        palette: Palette,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(job) = self.job.as_ref() else {
            return div();
        };
        let speakers = self.speakers();
        // One speaker can fall back to different slots. Resolve each distinct pair
        // once, even for documents with thousands of dialogue lines.
        let mut checked = std::collections::HashSet::new();
        let mut used = std::collections::HashSet::new();
        let mut unresolved = Vec::new();
        let mut extra_slots = Vec::new();
        let mut selected = 0;
        for segment in &job.manuscript.segments {
            selected += usize::from(segment.included);
            for utterance in segment.utterances() {
                let slot = job.settings.fallback_slot(utterance.slot);
                if segment.included && checked.insert((utterance.speaker, utterance.slot)) {
                    let target = utterance
                        .speaker
                        .and_then(|label| {
                            let key = wordtts_protocol::speaker_key(label);
                            speakers.iter().position(|s| s.key == key)
                        })
                        .map(VoiceTarget::Speaker)
                        .unwrap_or(VoiceTarget::Slot(slot));
                    used.insert(target);
                    let missing = match job.settings.voice_for(utterance) {
                        Some(id) => !self.catalog.iter().any(|v| {
                            v.id == id && wordtts_protocol::xunfei_common_id(id).is_some()
                        }),
                        None => slot.default_voice(&self.catalog).is_none(),
                    };
                    if missing && !unresolved.contains(&target) {
                        unresolved.push(target);
                    }
                }
                if matches!(
                    slot,
                    VoiceSlot::Chinese | VoiceSlot::English | VoiceSlot::QuestionStem
                ) && !extra_slots.contains(&slot)
                {
                    extra_slots.push(slot);
                }
            }
        }
        let failed = job.stage == Stage::Failed;
        let error = job.error.clone();
        let idle = self.busy.is_none();
        let import_feedback =
            self.voice_ui
                .import_feedback
                .as_ref()
                .map(|feedback| match feedback {
                    ImportFeedback::Applied { unmatched_roles: 0 } => {
                        caption("已导入音色配置", palette.success)
                    }
                    ImportFeedback::Applied { unmatched_roles } => caption(
                        format!("已导入音色配置，已跳过当前文稿中没有的 {unmatched_roles} 个角色"),
                        palette.warning,
                    ),
                    ImportFeedback::Failed(error) => caption(error.clone(), palette.error),
                });
        let from_plan = self.editing_plan_voices();
        let targets = [VoiceSlot::EnglishFemale, VoiceSlot::EnglishMale]
            .into_iter()
            .chain(extra_slots)
            .map(VoiceTarget::Slot)
            .chain((0..speakers.len()).map(VoiceTarget::Speaker))
            .filter(|target| !from_plan || used.is_empty() || used.contains(target))
            .collect::<Vec<_>>();
        let active = if targets.contains(&self.voice_ui.active) {
            self.voice_ui.active
        } else {
            targets[0]
        };
        let index = targets
            .iter()
            .position(|target| *target == active)
            .unwrap_or(0);
        let page = self.view_motion.voice_detail.sample(
            "voice-detail",
            index as u64,
            index.min(255) as u8,
            !self.appearance.reduced_motion && !self.keyboard_focus && !cx.reduce_motion(),
            std::time::Instant::now(),
        );
        if page.moving {
            window.request_animation_frame();
        }
        let roles = targets
            .into_iter()
            .map(|target| {
                let selected_voice = self.voice_for_target(target, &speakers).cloned();
                let missing = unresolved.contains(&target) && !self.catalog.is_empty();
                let voice_name = if missing {
                    "待选音色".into()
                } else {
                    selected_voice
                        .as_ref()
                        .map_or_else(|| "选择音色".to_owned(), |voice| voice.name.clone())
                };
                let face = selected_voice
                    .as_ref()
                    .map(|voice| self.voice_face(voice, None, 26., palette, cx));
                let selected = active == target;
                let child = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.))
                    .w_full()
                    .min_w_0()
                    .children(face)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().truncate().child(target.label(&speakers)))
                            .child(
                                caption(
                                    voice_name,
                                    if missing {
                                        palette.warning
                                    } else if selected {
                                        palette.selected_text
                                    } else {
                                        palette.muted
                                    },
                                )
                                .truncate(),
                            ),
                    );
                self.selectable_control(
                    &target.focus_id(),
                    child,
                    selected,
                    idle,
                    palette,
                    cx,
                    move |this, _, cx| {
                        this.voice_ui.active = target;
                        this.voice_ui.param_input = None;
                        this.stop_voice_preview();
                        cx.notify();
                    },
                )
                .justify_start()
                .h(px(49.))
                .flex()
                .items_center()
                .w_full()
                .rounded(px(11.))
            })
            .collect::<Vec<_>>();
        let detail = self
            .voice_detail(active, &speakers, palette, cx)
            .opacity(page.opacity);
        let summary = if selected == 0 {
            "未选择朗读段落".into()
        } else if from_plan {
            format!("已选 {selected} 段 · 返回计划核对生成范围")
        } else {
            format!("已选 {selected} 段 · 讯飞合成可能产生费用")
        };
        let fix = unresolved
            .first()
            .copied()
            .filter(|_| !self.catalog.is_empty())
            .map(|target| {
                self.control(
                    "voice-fill-missing",
                    format!("补选音色（{}）", unresolved.len()),
                    Tone::Quiet,
                    idle,
                    palette,
                    cx,
                    move |this, window, cx| {
                        this.voice_ui.active = target;
                        this.voice_ui.param_input = None;
                        this.stop_voice_preview();
                        this.present(Overlay::Voices(target), window, cx);
                    },
                )
                .text_color(palette.warning)
            });
        let assist = self.control(
            "voice-assist",
            if from_plan {
                "保存并返回计划"
            } else {
                "智能辅助"
            },
            if from_plan {
                Tone::Primary
            } else {
                Tone::Secondary
            },
            idle && !self.workflow.active(),
            palette,
            cx,
            |this, window, cx| {
                this.stop_voice_preview();
                this.voice_ui.param_input = None;
                window.focus(&this.focus, cx);
                this.return_from_reading(cx);
            },
        );
        let generate = (!from_plan).then(|| {
            self.control(
                "voice-generate",
                if failed {
                    "生成剩余音频"
                } else {
                    "生成音频"
                },
                Tone::Primary,
                idle && selected != 0 && !self.workflow.active(),
                palette,
                cx,
                |this, window, cx| {
                    this.overlay = None;
                    this.stop_voice_preview();
                    this.voice_ui.param_input = None;
                    window.focus(&this.focus, cx);
                    this.generate(cx);
                },
            )
            .h(px(40.))
            .px(px(19.))
            .rounded_full()
        });
        let copy = self.control(
            "voice-copy-config",
            ConfigCopy::Voice.label(),
            Tone::Quiet,
            idle,
            palette,
            cx,
            |this, _, cx| this.copy_task_config(ConfigCopy::Voice, cx),
        );

        div()
            .flex()
            .flex_col()
            .h_full()
            .min_h_0()
            .gap(px(15.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_stretch()
                    .min_h_0()
                    .gap(px(19.))
                    .child(
                        div()
                            .id("voice-roles")
                            .w(px(146.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .overflow_y_scroll()
                            .children(roles),
                    )
                    .child(
                        div()
                            .id("reading-voice-detail-scroll")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .child(crate::components::motion::translated(
                                detail,
                                gpui::point(px(0.), px(page.offset)),
                            )),
                    ),
            )
            .children(
                error
                    .as_deref()
                    .map(|error| caption(error.to_owned(), palette.error)),
            )
            .children(import_feedback)
            .when(
                window.viewport_size().width < px(690.) || fix.is_some(),
                |row| row.child(caption(summary.clone(), palette.muted)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .pt(px(3.))
                    .child(
                        div().flex_1().min_w_0().children(
                            (window.viewport_size().width >= px(690.) && fix.is_none())
                                .then(|| caption(summary, palette.muted).truncate()),
                        ),
                    )
                    .children(fix)
                    .child(copy)
                    .child(assist.when(from_plan, |button| {
                        button.h(px(40.)).px(px(19.)).rounded_full()
                    }))
                    .children(generate),
            )
    }

    fn voice_detail(
        &mut self,
        target: VoiceTarget,
        speakers: &[Speaker],
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let voice = self.voice_for_target(target, speakers).cloned();
        let name = voice
            .as_ref()
            .map_or_else(|| "选择音色".to_owned(), |voice| voice.name.clone());
        let avatar = voice
            .as_ref()
            .map(|voice| self.voice_face(voice, None, 48., palette, cx));
        let preview = voice
            .filter(|voice| voice.sample_url.is_some())
            .map(|voice| {
                let is_playing = self.voice_ui.preview_id.as_deref() == Some(voice.id.as_str());
                let symbol = if is_playing { Icon::Pause } else { Icon::Play };
                let label = if is_playing {
                    "停止试听样音"
                } else {
                    "试听样音"
                };
                with_tip(
                    self.control(
                        "settings-sample",
                        icon(symbol, palette.blue, 14.),
                        Tone::Secondary,
                        true,
                        palette,
                        cx,
                        move |this, _, cx| this.toggle_voice_preview(voice.clone(), None, cx),
                    )
                    .size(px(33.))
                    .px_0()
                    .rounded_full(),
                    label,
                    palette,
                )
            });
        let change = self
            .control(
                "settings-change-voice",
                "更换音色",
                Tone::Secondary,
                true,
                palette,
                cx,
                move |this, window, cx| this.present(Overlay::Voices(target), window, cx),
            )
            .h(px(33.))
            .rounded_full();
        let (params, defaults) = self.job.as_ref().map_or_else(Default::default, |job| {
            (
                target.params(&job.settings, speakers),
                target.default_params(),
            )
        });
        let controls = Parameter::ALL
            .into_iter()
            .map(|param| {
                self.param_row(
                    target,
                    param,
                    param.get(params),
                    param.get(defaults),
                    palette,
                    cx,
                )
            })
            .collect::<Vec<_>>();

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(17.))
            .p(px(14.))
            .bg(palette.paper)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(48.))
                    .children(avatar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(caption(target.label(speakers), palette.muted).truncate())
                            .child(title(name, 17.).truncate()),
                    )
                    .children(preview)
                    .child(change),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .pt(px(7.))
                    .children(controls),
            )
            .children(
                self.voice_ui
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error)),
            )
    }

    fn param_row(
        &mut self,
        target: VoiceTarget,
        param: Parameter,
        value: u16,
        default: u16,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let slider_id = format!("voice-{}-slider", param.key());
        let focus = self.focus_item(&slider_id, cx);
        let click_focus = focus.clone();
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let layout = bounds.clone();
        let drag = bounds.clone();
        let ratio = f32::from(value) / 100.;
        let track = div()
            .id(SharedString::from(slider_id))
            .relative()
            .h(px(31.))
            .flex_1()
            .min_w(px(50.))
            .flex()
            .items_center()
            .cursor_pointer()
            .track_focus(&focus)
            .rounded(px(9.))
            .border_1()
            .border_color(gpui::transparent_black())
            .when(self.keyboard_focus, |track| {
                track.focus(move |style| style.border_color(palette.focus))
            })
            .child(
                canvas(move |rect, _, _| layout.set(Some(rect)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .relative()
                    .rounded_full()
                    .bg(palette.track)
                    .child(
                        div()
                            .w(relative(ratio))
                            .h_full()
                            .rounded_full()
                            .bg(palette.blue),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(ratio))
                            .top(px(-4.))
                            .ml(px(-6.))
                            .size(px(12.))
                            .rounded_full()
                            .bg(palette.blue)
                            .border_2()
                            .border_color(palette.paper),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.voice_ui.param_input = None;
                    this.voice_ui.param_drag = Some(param);
                    window.focus(&click_focus, cx);
                    if let Some(rect) = bounds.get() {
                        this.set_voice_param(target, param, value_at(rect, event.position.x), cx);
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    if this.voice_ui.param_drag == Some(param)
                        && event.pressed_button == Some(MouseButton::Left)
                        && let Some(rect) = drag.get()
                    {
                        this.set_voice_param(target, param, value_at(rect, event.position.x), cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.voice_ui.param_drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.voice_ui.param_drag = None),
            )
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                let next = match event.keystroke.key.as_str() {
                    "left" | "down" => value.saturating_sub(1),
                    "right" | "up" => (value + 1).min(100),
                    "home" => 0,
                    "end" => 100,
                    _ => return,
                };
                this.set_voice_param(target, param, next, cx);
                cx.stop_propagation();
            }));
        let number_id = format!("voice-{}-value", param.key());
        let focus = self.focus_item(&number_id, cx);
        let click_focus = focus.clone();
        let input = self
            .voice_ui
            .param_input
            .as_ref()
            .filter(|(active, text)| *active == param && !text.is_empty())
            .map_or_else(|| value.to_string(), |(_, text)| text.clone());
        let number = div()
            .id(SharedString::from(number_id))
            .track_focus(&focus)
            .flex()
            .items_center()
            .justify_center()
            .w(px(39.))
            .h(px(28.))
            .rounded(px(7.))
            .bg(palette.field)
            .text_size(px(13.))
            .text_color(palette.selected_text)
            .font_weight(FontWeight::MEDIUM)
            .focus(move |style| style.bg(palette.selected))
            .cursor_text()
            .child(input)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&click_focus, cx);
                    this.voice_ui.param_input = Some((param, String::new()));
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                this.voice_number_input(target, param, &event.keystroke.key, cx);
            }));
        let reset = with_tip(
            self.control(
                &format!("voice-{}-reset", param.key()),
                icon(Icon::Reset, palette.muted, 12.),
                Tone::Quiet,
                true,
                palette,
                cx,
                move |this, _, cx| {
                    this.voice_ui.param_input = None;
                    this.set_voice_param(target, param, default, cx);
                },
            )
            .size(px(25.))
            .px_0()
            .rounded_full(),
            "恢复默认值",
            palette,
        );

        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(11.))
            .h(px(42.))
            .child(caption(param.name(), palette.muted).w(px(29.)).flex_none())
            .child(track)
            .child(number)
            .child(reset)
    }

    fn voice_number_input(
        &mut self,
        target: VoiceTarget,
        param: Parameter,
        key: &str,
        cx: &mut Context<Self>,
    ) {
        let is_digit = key.len() == 1 && key.as_bytes()[0].is_ascii_digit();
        if !is_digit && !matches!(key, "backspace" | "enter") {
            return;
        }
        if key == "enter" {
            self.voice_ui.param_input = None;
        } else {
            let input = self
                .voice_ui
                .param_input
                .get_or_insert_with(|| (param, String::new()));
            if input.0 != param {
                *input = (param, String::new());
            }
            if is_digit {
                if input.1.len() == 3 {
                    input.1.clear();
                }
                input.1.push_str(key);
            } else {
                input.1.pop();
            }
            if let Ok(number) = input.1.parse::<u16>() {
                let value = number.min(100);
                if value != number {
                    input.1 = value.to_string();
                }
                self.set_voice_param(target, param, value, cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn set_voice_param(
        &mut self,
        target: VoiceTarget,
        param: Parameter,
        value: u16,
        cx: &mut Context<Self>,
    ) {
        let speakers = self.speakers();
        let Some(job) = self.job.as_mut() else {
            return;
        };
        let mut params = target.params(&job.settings, &speakers);
        if param.get(params) == value {
            return;
        }
        param.set(&mut params, value);
        match target {
            VoiceTarget::Slot(slot) => {
                job.settings.slot_params.insert(slot, params);
            }
            VoiceTarget::Speaker(index) => {
                let Some(speaker) = speakers.get(index) else {
                    return;
                };
                job.settings.role_params.insert(speaker.key.clone(), params);
            }
        }
        self.voice_ui.dirty = true;
        cx.notify();
    }

    pub(crate) fn save_reading_settings(&mut self, cx: &mut Context<Self>) {
        self.stop_voice_preview();
        self.voice_ui.param_input = None;
        self.voice_ui.param_drag = None;
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if !self.voice_ui.dirty
            || self.busy.is_some()
            || self.adjustments.is_some()
            || !matches!(job.stage, Stage::Draft | Stage::Failed)
        {
            return;
        }
        let id = job.id;
        let request = VoiceSettingsRequest {
            expected_version: job.version,
            settings: job.settings.clone(),
        };
        let from_plan = self.workflow_open();
        self.busy = Some("正在保存音色");
        self.error = None;
        Self::request(
            cx,
            move || match client.save_voice_settings(id, &request) {
                Ok(job) => Ok(VoiceSave::Saved(job)),
                Err(error) if from_plan => match client.job(id) {
                    Ok(job) if job.archived || job.version > request.expected_version => {
                        Ok(VoiceSave::Conflict(job))
                    }
                    _ => Err(error),
                },
                Err(error) => Err(error),
            },
            move |this, result, cx| {
                this.busy = None;
                if this.job.as_ref().is_none_or(|j| j.id != id) {
                    return;
                }
                match result {
                    Ok(VoiceSave::Conflict(latest)) => this.receive_newer_job(latest, cx),
                    Ok(VoiceSave::Saved(saved)) => {
                        if let Some(job) = this.job.as_mut().filter(|job| job.id == id) {
                            job.settings = saved.settings;
                            job.version = saved.version;
                            job.stage = saved.stage;
                            job.error = saved.error;
                            job.voice_snapshot = saved.voice_snapshot;
                            job.audio = saved.audio;
                            this.review.sync_audio(job);
                            this.voice_ui.dirty = false;
                            if let Some(progress) = this.progress.as_mut() {
                                progress.version = job.version;
                                progress.stage = job.stage;
                                progress.generated = job.audio.len();
                            }
                            if this.workflow_open() {
                                this.reload_workflow_plan(cx);
                            }
                        }
                    }
                    Err(error) if this.workflow_open() => {
                        this.workflow.set_plan_error(error.to_string())
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
            },
        );
    }
}

impl VoiceTarget {
    fn params(self, settings: &VoiceSettings, speakers: &[Speaker]) -> VoiceParams {
        match self {
            Self::Slot(slot) => settings.params(slot),
            Self::Speaker(index) => speakers
                .get(index)
                .map_or_else(VoiceParams::default, |speaker| {
                    settings.role_params(&speaker.key)
                }),
        }
    }

    fn default_params(self) -> VoiceParams {
        match self {
            Self::Slot(slot) => slot.defaults(),
            Self::Speaker(_) => VoiceParams::default(),
        }
    }
}

fn value_at(bounds: Bounds<Pixels>, x: Pixels) -> u16 {
    let ratio = (x - bounds.origin.x) / bounds.size.width;
    (ratio.clamp(0., 1.) * 100.).round() as u16
}
