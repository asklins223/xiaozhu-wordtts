use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, Context, Div, Entity, ObjectFit, RenderImage, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window, div, img, prelude::*, px, uniform_list,
};
use uuid::Uuid;
use wordtts_protocol::{
    AudioClip, Language, SegmentKind, Voice, VoiceRole, VoiceSlot, speaker_key, xunfei_common_id,
};

use crate::components::segmented::Segmented;
use crate::components::text_editor::TextEditor;
use crate::components::{Icon, Palette, Tone, caption, icon, image_frame, with_tip};
use crate::{Desktop, Player};

mod settings;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum VoiceTarget {
    Slot(VoiceSlot),
    Speaker(usize),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VoiceFilter {
    All,
    English,
    Multilingual,
    Female,
    Male,
}

impl VoiceFilter {
    fn id(self) -> &'static str {
        match self {
            Self::All => "voice-filter-all",
            Self::English => "voice-filter-english",
            Self::Multilingual => "voice-filter-multilingual",
            Self::Female => "voice-filter-female",
            Self::Male => "voice-filter-male",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::English => "英语",
            Self::Multilingual => "多语种",
            Self::Female => "女声",
            Self::Male => "男声",
        }
    }

    fn matches(self, voice: &Voice) -> bool {
        match self {
            Self::All => true,
            Self::English => voice.language == Language::English || voice.locale == "mul",
            Self::Multilingual => {
                voice.locale == "mul"
                    || voice.tags.iter().any(|tag| {
                        matches!(tag.as_str(), "多语种" | "multilingual" | "Multilingual")
                    })
            }
            Self::Female => voice.gender == Some(VoiceRole::Female),
            Self::Male => voice.gender == Some(VoiceRole::Male),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Speaker {
    pub label: String,
    pub key: String,
    pub slots: Vec<VoiceSlot>,
}

pub(crate) struct VoiceState {
    pub query: String,
    filter: VoiceFilter,
    search_editor: Option<Entity<TextEditor>>,
    search_watch: Option<Subscription>,
    scroll: UniformListScrollHandle,
    refreshing: bool,
    pub(crate) sync_failed: bool,
    sync_updated: bool,
    avatar: HashMap<(String, String), Option<Arc<RenderImage>>>,
    preview_id: Option<String>,
    preview: Option<Player>,
    preview_revision: u64,
    error: Option<String>,
    active: VoiceTarget,
    param_drag: Option<settings::Parameter>,
    param_input: Option<(settings::Parameter, String)>,
    pub(crate) dirty: bool,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            query: String::new(),
            filter: VoiceFilter::All,
            search_editor: None,
            search_watch: None,
            scroll: UniformListScrollHandle::default(),
            refreshing: false,
            sync_failed: false,
            sync_updated: false,
            avatar: HashMap::new(),
            preview_id: None,
            preview: None,
            preview_revision: 0,
            error: None,
            active: VoiceTarget::Slot(VoiceSlot::EnglishFemale),
            param_drag: None,
            param_input: None,
            dirty: false,
        }
    }
}

impl VoiceTarget {
    pub fn focus_id(self) -> String {
        match self {
            Self::Slot(slot) => slot.label().to_owned(),
            Self::Speaker(index) => format!("voice-speaker-{index}"),
        }
    }

    pub fn label(self, speakers: &[Speaker]) -> String {
        match self {
            Self::Slot(slot) => slot.label().to_owned(),
            Self::Speaker(index) => speakers
                .get(index)
                .map_or_else(|| "角色音色".to_owned(), |speaker| speaker.label.clone()),
        }
    }
}

impl Desktop {
    pub(crate) fn speakers(&self) -> Vec<Speaker> {
        let Some(job) = &self.job else {
            return Vec::new();
        };
        let mut speakers: Vec<Speaker> = Vec::new();
        for utterance in job
            .manuscript
            .segments
            .iter()
            .filter(|segment| segment.kind == SegmentKind::Text)
            .flat_map(|segment| segment.utterances())
        {
            let Some(label) = utterance.speaker else {
                continue;
            };
            let key = speaker_key(label);
            if let Some(speaker) = speakers.iter_mut().find(|speaker| speaker.key == key) {
                if !speaker.slots.contains(&utterance.slot) {
                    speaker.slots.push(utterance.slot);
                }
            } else {
                speakers.push(Speaker {
                    label: label.to_owned(),
                    key,
                    slots: vec![utterance.slot],
                });
            }
        }
        speakers
    }

    pub(crate) fn begin_voice_picker(&mut self, target: VoiceTarget, cx: &mut Context<Self>) {
        self.voice_ui.query.clear();
        self.voice_ui.filter = VoiceFilter::All;
        self.voice_ui.error = None;
        self.voice_ui.scroll = UniformListScrollHandle::default();
        self.voice_ui.search_watch = None;
        let focus = self.focus_item("voice-search", cx);
        let editor = cx.new(|_| TextEditor::new(String::new(), focus));
        self.voice_ui.search_watch = Some(cx.observe(&editor, |this, _, cx| {
            let query = this
                .voice_ui
                .search_editor
                .as_ref()
                .map_or(String::new(), |editor| editor.read(cx).text().to_owned());
            if this.voice_ui.query != query {
                this.voice_ui.query = query;
                this.voice_ui.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            cx.notify();
        }));
        self.voice_ui.search_editor = Some(editor);
        let speakers = self.speakers();
        let selected = self
            .voice_for_target(target, &speakers)
            .map(|voice| voice.id.clone());
        if let Some(index) = selected.and_then(|id| {
            self.catalog
                .iter()
                .filter(|voice| xunfei_common_id(&voice.id).is_some())
                .position(|voice| voice.id == id)
        }) {
            self.voice_ui
                .scroll
                .scroll_to_item(index, ScrollStrategy::Top);
        }
    }

    pub(crate) fn refresh_voice_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.voice_ui.refreshing {
            return;
        }
        self.voice_ui.refreshing = true;
        self.voice_ui.sync_failed = false;
        self.voice_ui.sync_updated = false;
        Self::request(
            cx,
            move || client.refresh_voices(),
            |this, result, _| {
                this.voice_ui.refreshing = false;
                match result {
                    Ok(voices) => {
                        this.catalog = voices;
                        this.voice_ui.sync_updated = true;
                        this.voice_ui.avatar.retain(|_, image| image.is_some());
                    }
                    Err(_) => this.voice_ui.sync_failed = true,
                }
            },
        );
    }

    fn target_selection(&self, target: VoiceTarget, speakers: &[Speaker]) -> Option<&str> {
        let settings = &self.job.as_ref()?.settings;
        match target {
            VoiceTarget::Slot(slot) => settings.voice(slot),
            VoiceTarget::Speaker(index) => settings
                .role_voices
                .get(&speakers.get(index)?.key)
                .map(String::as_str),
        }
    }

    pub(crate) fn voice_for_target(
        &self,
        target: VoiceTarget,
        speakers: &[Speaker],
    ) -> Option<&Voice> {
        if let Some(id) = self.target_selection(target, speakers) {
            return self
                .catalog
                .iter()
                .find(|voice| voice.id == id && xunfei_common_id(id).is_some());
        }
        let slot = match target {
            VoiceTarget::Slot(slot) => self.job.as_ref()?.settings.fallback_slot(slot),
            VoiceTarget::Speaker(index) => {
                let [slot] = speakers.get(index)?.slots.as_slice() else {
                    return None;
                };
                self.job.as_ref()?.settings.fallback_slot(*slot)
            }
        };
        self.job
            .as_ref()
            .and_then(|job| job.settings.voice(slot))
            .and_then(|id| {
                self.catalog
                    .iter()
                    .find(|voice| voice.id == id && xunfei_common_id(id).is_some())
            })
            .or_else(|| slot.default_voice(&self.catalog))
    }

    fn choose_voice(
        &mut self,
        target: VoiceTarget,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let speakers = self.speakers();
        if let Some(job) = self.job.as_mut() {
            let previous = job.settings.clone();
            match target {
                VoiceTarget::Slot(slot) => job.settings.set_voice(slot, id),
                VoiceTarget::Speaker(index) => {
                    if let Some(speaker) = speakers.get(index) {
                        if let Some(id) = id {
                            job.settings.role_voices.insert(speaker.key.clone(), id);
                        } else {
                            job.settings.role_voices.remove(&speaker.key);
                        }
                    }
                }
            }
            self.voice_ui.dirty |= job.settings != previous;
        }
        self.dismiss_overlay(window, cx);
    }

    pub(crate) fn voice_face(
        &mut self,
        voice: &Voice,
        job: Option<Uuid>,
        size: f32,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let avatar_url = voice.avatar_url.clone().or_else(|| {
            self.catalog
                .iter()
                .find(|candidate| candidate.id == voice.id)
                .and_then(|candidate| candidate.avatar_url.clone())
        });
        let image = avatar_url.as_ref().and_then(|url| {
            let key = (voice.id.clone(), url.clone());
            if let Some(image) = self.voice_ui.avatar.get(&key) {
                return image.clone();
            }
            let client = self.client.clone()?;
            self.voice_ui.avatar.insert(key.clone(), None);
            let id = voice.id.clone();
            let retry_key = key.clone();
            Self::request(
                cx,
                move || client.voice_avatar(&id, job),
                move |this, result, cx| {
                    if let Ok(pixels) = result {
                        this.voice_ui.avatar.insert(key, Some(image_frame(pixels)));
                        cx.notify();
                    } else {
                        let executor = cx.background_executor().clone();
                        cx.spawn(async move |this, cx| {
                            executor.timer(Duration::from_secs(2)).await;
                            let _ = this.update(cx, |this, cx| {
                                if this
                                    .voice_ui
                                    .avatar
                                    .get(&retry_key)
                                    .is_some_and(|image| image.is_none())
                                {
                                    this.voice_ui.avatar.remove(&retry_key);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                },
            );
            None
        });
        let marker = voice
            .name
            .trim_start_matches("英语-")
            .chars()
            .next()
            .unwrap_or('♪');
        div()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .overflow_hidden()
            .bg(palette.selected)
            .child(image.map_or_else(
                || caption(marker.to_string(), palette.selected_text).into_any_element(),
                |image| {
                    img(image)
                        .object_fit(ObjectFit::Cover)
                        .size_full()
                        .rounded_full()
                        .into_any_element()
                },
            ))
    }

    fn voice_sample_button(
        &mut self,
        voice: &Voice,
        job: Option<Uuid>,
        control_id: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let face = self.voice_face(voice, job, 26., palette, cx);
        if voice.sample_url.is_none() {
            return face.into_any_element();
        }
        let activated = self.voice_ui.preview_id.as_deref() == Some(voice.id.as_str());
        let symbol = if activated { Icon::Pause } else { Icon::Play };
        let badge = div()
            .absolute()
            .right(px(0.))
            .bottom(px(0.))
            .size(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(palette.action)
            .child(icon(symbol, palette.on_action, 7.));
        let label = if activated {
            "停止音色试听"
        } else {
            "试听音色"
        };
        let voice = voice.clone();
        with_tip(
            self.control(
                control_id,
                div().relative().child(face).child(badge),
                Tone::Quiet,
                true,
                palette,
                cx,
                move |this, _, cx| this.toggle_voice_preview(voice.clone(), job, cx),
            )
            .size(px(34.))
            .px_0()
            .rounded_full(),
            label,
            palette,
        )
        .into_any_element()
    }

    pub(crate) fn stop_voice_preview(&mut self) {
        if let Some(player) = self.voice_ui.preview.take() {
            player.pause();
        }
        self.voice_ui.preview_id = None;
        self.voice_ui.preview_revision = self.voice_ui.preview_revision.wrapping_add(1);
    }

    fn toggle_voice_preview(&mut self, voice: Voice, job: Option<Uuid>, cx: &mut Context<Self>) {
        if self.voice_ui.preview_id.as_deref() == Some(voice.id.as_str()) {
            self.stop_voice_preview();
            cx.notify();
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.stop_audio();
        self.voice_ui.error = None;
        self.voice_ui.preview_id = Some(voice.id.clone());
        let revision = self.voice_ui.preview_revision;
        Self::request(
            cx,
            move || client.voice_sample(&voice, job),
            move |this, result, cx| {
                if revision != this.voice_ui.preview_revision {
                    return;
                }
                match result.and_then(|path| Player::open(&path)) {
                    Ok(player) if player.play() => {
                        this.voice_ui.preview = Some(player);
                        this.poll_voice_preview(cx);
                    }
                    _ => {
                        this.stop_voice_preview();
                        this.voice_ui.error = Some("音色样音暂不可用".into());
                    }
                }
            },
        );
        cx.notify();
    }

    fn poll_voice_preview(&self, cx: &mut Context<Self>) {
        let revision = self.voice_ui.preview_revision;
        let delay = cx.background_executor().timer(Duration::from_millis(200));
        cx.spawn(async move |this, cx| {
            delay.await;
            let _ = this.update(cx, |this, cx| {
                if revision != this.voice_ui.preview_revision {
                    return;
                }
                if this.voice_ui.preview.as_ref().is_some_and(Player::playing) {
                    this.poll_voice_preview(cx);
                } else {
                    this.stop_voice_preview();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn clip_voices(
        &mut self,
        clip: &AudioClip,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let job = self.job.as_ref()?;
        let job_id = Some(job.id);
        let matched = clip
            .voices
            .iter()
            .filter_map(|used| {
                xunfei_common_id(&used.voice_id)?;
                job.voice_snapshot
                    .iter()
                    .find(|voice| voice.id == used.voice_id)
                    .or_else(|| self.catalog.iter().find(|voice| voice.id == used.voice_id))
                    .map(|voice| (used.label.clone(), voice.clone()))
            })
            .collect::<Vec<_>>();
        if matched.is_empty() {
            return None;
        }
        let display_error = self.voice_ui.error.clone();
        let items = matched
            .into_iter()
            .enumerate()
            .map(|(index, (label, voice))| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .pr(px(8.))
                    .rounded_full()
                    .bg(palette.field)
                    .child(self.voice_sample_button(
                        &voice,
                        job_id,
                        &format!("clip-voice-{index}"),
                        palette,
                        cx,
                    ))
                    .child(caption(voice_display_name(&label, &voice), palette.muted))
            })
            .collect::<Vec<_>>();
        Some(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(5.))
                .children(items)
                .children(display_error.map(|error| caption(error, palette.error))),
        )
    }

    pub(crate) fn clip_voice_tags(
        &mut self,
        clip: &AudioClip,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(job) = self.job.as_ref() else {
            return Vec::new();
        };
        let job_id = job.id;
        let matched = clip
            .voices
            .iter()
            .filter_map(|used| {
                let voice = job
                    .voice_snapshot
                    .iter()
                    .find(|voice| voice.id == used.voice_id)
                    .or_else(|| self.catalog.iter().find(|voice| voice.id == used.voice_id))?;
                Some((used.label.clone(), voice.clone()))
            })
            .take(2)
            .collect::<Vec<_>>();
        matched
            .into_iter()
            .map(|(label, voice)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(self.voice_face(&voice, Some(job_id), 22., palette, cx))
                    .child(
                        div()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .bg(palette.selected)
                            .child(caption(
                                voice_display_name(&label, &voice),
                                palette.selected_text,
                            )),
                    )
                    .into_any_element()
            })
            .collect()
    }

    pub(crate) fn voices_panel(
        &mut self,
        target: VoiceTarget,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let speakers = self.speakers();
        let assigned = self.target_selection(target, &speakers).map(str::to_owned);
        let selected = self
            .voice_for_target(target, &speakers)
            .map(|voice| voice.id.clone());
        let query = search_key(&self.voice_ui.query);
        let voices = self.catalog.iter().filter(|voice| {
            xunfei_common_id(&voice.id).is_some() && self.voice_ui.filter.matches(voice)
        });
        let total = voices.clone().count();
        let voices = voices
            .filter(|voice| voice_matches_query(voice, &query))
            .cloned()
            .collect::<Vec<_>>();
        let count = voices.len();
        let entity = cx.entity();
        let list = uniform_list("voice-rows", count, move |range, _, cx| {
            entity.update(cx, |this, cx| {
                range
                    .map(|index| {
                        let voice = &voices[index];
                        let chosen = selected.as_deref() == Some(voice.id.as_str());
                        this.voice_option(voice, target, chosen, palette, cx)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.voice_ui.scroll)
        .flex_1()
        .min_h_0();

        let focus = self.focus_item("voice-search", cx);
        let search_focus = focus.clone();
        let editor = self.voice_ui.search_editor.clone().map(|editor| {
            editor.update(cx, |editor, _| editor.style("按名称或风格搜索", palette));
            editor
        });
        let search = div()
            .id("voice-search")
            .track_focus(&focus)
            .flex_1()
            .min_w_0()
            .h(px(34.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(9.))
            .bg(palette.field)
            .border_1()
            .border_color(palette.field)
            .focus(|field| field.border_color(palette.selected))
            .children(editor)
            .on_click(cx.listener(move |_, _, window, cx| window.focus(&search_focus, cx)));
        let clear = (!self.voice_ui.query.is_empty()).then(|| {
            with_tip(
                self.control(
                    "clear-voice-search",
                    icon(Icon::Close, palette.muted, 11.),
                    Tone::Quiet,
                    true,
                    palette,
                    cx,
                    |this, window, cx| {
                        if let Some(editor) = &this.voice_ui.search_editor {
                            editor.update(cx, |editor, cx| editor.clear(cx));
                        }
                        this.voice_ui.query.clear();
                        this.voice_ui.scroll.scroll_to_item(0, ScrollStrategy::Top);
                        window.focus(&this.focus_item("voice-search", cx), cx);
                    },
                )
                .size(px(29.))
                .px_0()
                .rounded_full(),
                "清除搜索",
                palette,
            )
        });

        let sync = self
            .control(
                "voice-sync-retry",
                if self.voice_ui.refreshing {
                    "刷新中"
                } else if self.voice_ui.sync_failed {
                    "重试刷新"
                } else {
                    "刷新"
                },
                Tone::Secondary,
                !self.voice_ui.refreshing,
                palette,
                cx,
                |this, _, cx| this.refresh_voice_catalog(cx),
            )
            .h(px(28.))
            .px(px(9.))
            .rounded_full();
        let subtitle = if self.voice_ui.refreshing {
            "正在获取音色与样音".into()
        } else if self.voice_ui.sync_failed {
            if total > 0 {
                "刷新失败 · 使用已有目录".into()
            } else {
                "目录暂时无法加载".into()
            }
        } else if self.voice_ui.sync_updated {
            format!("{total} 款 · 刚刚更新")
        } else {
            format!("{total} 款")
        };

        let filter_rail = Segmented::new(
            self.voice_ui.filter.id(),
            self.view_motion.voice_filter.clone(),
            palette,
            !self.appearance.reduced_motion && !self.keyboard_focus,
        );
        let mut filters = filter_rail.track().w_full();
        for filter in [
            VoiceFilter::All,
            VoiceFilter::English,
            VoiceFilter::Multilingual,
            VoiceFilter::Female,
            VoiceFilter::Male,
        ] {
            filters = filters.child(
                filter_rail
                    .item(
                        filter.id(),
                        self.control(
                            filter.id(),
                            filter.label(),
                            Tone::Quiet,
                            true,
                            palette,
                            cx,
                            move |this, _, cx| {
                                this.voice_ui.filter = filter;
                                this.voice_ui.scroll.scroll_to_item(0, ScrollStrategy::Top);
                                cx.notify();
                            },
                        ),
                    )
                    .flex_1()
                    .px(px(5.)),
            );
        }

        let restore = assigned.as_deref().and_then(|id| {
            let label = match target {
                VoiceTarget::Speaker(_) => "跟随默认音色",
                VoiceTarget::Slot(slot) => {
                    let fallback = self.job.as_ref()?.settings.fallback_slot(slot);
                    if fallback == slot
                        && slot
                            .default_voice(&self.catalog)
                            .is_some_and(|voice| voice.id == id)
                    {
                        return None;
                    }
                    "恢复推荐音色"
                }
            };
            Some(
                self.control(
                    "voice-default",
                    label,
                    Tone::Quiet,
                    true,
                    palette,
                    cx,
                    move |this, window, cx| this.choose_voice(target, None, window, cx),
                )
                .h(px(28.))
                .px(px(7.)),
            )
        });

        div()
            .flex()
            .flex_col()
            .h_full()
            .min_h_0()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(7.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(caption("讯飞音色", palette.ink))
                            .child(caption(
                                subtitle,
                                if self.voice_ui.sync_failed {
                                    palette.error
                                } else {
                                    palette.muted
                                },
                            )),
                    )
                    .child(sync),
            )
            .child(filters)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(search)
                    .children(clear),
            )
            .when(count > 0, |panel| panel.child(list))
            .when(count == 0, |panel| {
                panel.child(
                    caption(
                        if self.voice_ui.refreshing {
                            "正在刷新目录"
                        } else {
                            "没有符合条件的音色"
                        },
                        palette.muted,
                    )
                    .flex_1()
                    .min_h_0()
                    .px(px(10.))
                    .py(px(15.)),
                )
            })
            .children(restore)
            .children(
                self.voice_ui
                    .error
                    .clone()
                    .map(|error| caption(error, palette.error)),
            )
    }

    fn voice_option(
        &mut self,
        voice: &Voice,
        target: VoiceTarget,
        chosen: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let face = self.voice_face(voice, None, 32., palette, cx);
        let id = voice.id.clone();
        let display_name = voice.name.strip_prefix("英语-").unwrap_or(&voice.name);
        let language = if voice.locale == "mul" {
            "多语种"
        } else if voice.language == Language::English {
            "英语"
        } else if !voice.locale.starts_with("zh") {
            voice.locale.as_str()
        } else {
            "中文"
        };
        let gender = match voice.gender {
            Some(VoiceRole::Female) => Some("女声"),
            Some(VoiceRole::Male) => Some("男声"),
            None => None,
        };
        let descriptor = gender.map_or_else(
            || language.to_owned(),
            |gender| format!("{language} · {gender}"),
        );
        let content = div()
            .flex()
            .items_center()
            .w_full()
            .gap(px(9.))
            .child(face)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().truncate().child(display_name.to_owned()))
                    .child(
                        caption(
                            descriptor,
                            if chosen {
                                palette.selected_text
                            } else {
                                palette.muted
                            },
                        )
                        .text_size(px(10.5)),
                    ),
            )
            .when(chosen, |row| {
                row.child(icon(Icon::Check, palette.blue, 13.))
            });
        let option = self
            .selectable_control(
                &format!("voice-option-{}", voice.id),
                content,
                chosen,
                true,
                palette,
                cx,
                move |this, window, cx| this.choose_voice(target, Some(id.clone()), window, cx),
            )
            .h(px(44.))
            .w_auto()
            .min_w_0()
            .flex_1()
            .px_0();
        let preview = voice.sample_url.as_ref().map(|_| {
            let playing = self.voice_ui.preview_id.as_deref() == Some(voice.id.as_str());
            let id = format!("sample-{}", voice.id);
            let voice = voice.clone();
            let symbol = if playing { Icon::Pause } else { Icon::Play };
            self.control(
                &id,
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(symbol, palette.blue, 11.))
                    .child(if playing { "停止" } else { "试听" }),
                Tone::Quiet,
                true,
                palette,
                cx,
                move |this, _, cx| this.toggle_voice_preview(voice.clone(), None, cx),
            )
            .h(px(29.))
            .text_size(px(11.5))
            .px(px(8.))
            .rounded_full()
        });
        div().h(px(48.)).py(px(2.)).w_full().child(
            div()
                .size_full()
                .flex()
                .items_center()
                .gap(px(3.))
                .pr(px(4.))
                .rounded(px(8.))
                .child(option)
                .children(preview),
        )
    }
}

fn voice_display_name(label: &str, voice: &Voice) -> String {
    match label.trim() {
        "" | "英语旁白" | "中文" | "默认男声" | "默认女声" => voice.name.clone(),
        _ => format!("{label} · {}", voice.name),
    }
}

fn search_key(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace() && !matches!(character, '-' | '－'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn voice_matches_query(voice: &Voice, query: &str) -> bool {
    query.is_empty()
        || search_key(&voice.name).contains(query)
        || search_key(&voice.locale).contains(query)
        || match voice.gender {
            Some(VoiceRole::Female) => "女声".contains(query),
            Some(VoiceRole::Male) => "男声".contains(query),
            None => false,
        }
        || voice.tags.iter().any(|tag| search_key(tag).contains(query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_search_matches_names_styles_genders_and_locales() {
        let voice = Voice {
            id: "xunfei:common:1".into(),
            name: "欣畅".into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: Some(VoiceRole::Female),
            avatar_url: None,
            sample_url: None,
            tags: vec!["商业广告".into()],
        };
        for query in ["欣畅", "商业广告", "女声", "en"] {
            assert!(voice_matches_query(&voice, &search_key(query)), "{query}");
        }
        assert!(!voice_matches_query(&voice, &search_key("新闻")));
    }

    #[test]
    fn voice_filters_cover_the_full_catalog_without_role_language_filtering() {
        let english = Voice {
            id: "xunfei:common:1".into(),
            name: "Amanda".into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: Some(VoiceRole::Female),
            avatar_url: None,
            sample_url: None,
            tags: vec!["多语种".into()],
        };
        let chinese = Voice {
            id: "xunfei:common:2".into(),
            name: "欣畅".into(),
            locale: "zh-CN".into(),
            language: Language::Chinese,
            gender: Some(VoiceRole::Female),
            avatar_url: None,
            sample_url: None,
            tags: vec!["商业广告".into()],
        };
        assert!(VoiceFilter::All.matches(&chinese));
        assert!(VoiceFilter::English.matches(&english));
        assert!(!VoiceFilter::English.matches(&chinese));
        assert!(VoiceFilter::Multilingual.matches(&english));
        assert!(VoiceFilter::Female.matches(&chinese));
        assert!(!VoiceFilter::Male.matches(&chinese));
    }
}

impl VoiceState {
    pub(crate) fn clear_avatars(&mut self) {
        self.avatar.clear();
    }
}
