use gpui::{AnyElement, AnyView, Context, Pixels, canvas, div, prelude::*, px};
use wordtts_protocol::Stage;

use crate::components::frosted_edge::playback_backdrop;
use crate::components::material::{Surface, surface};
use crate::components::timeline::TimelineStyle;
use crate::components::{Icon, Palette, Tone, icon, with_tip};
use crate::{Desktop, Overlay};

pub(super) struct FloatingPlayback {
    pub element: AnyElement,
    pub scroll_inset: Pixels,
}

impl Desktop {
    pub(super) fn scrubber(
        &mut self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<FloatingPlayback> {
        if !matches!(self.visible_stage(), Stage::Ready | Stage::Accepted)
            || matches!(self.overlay, Some(Overlay::AudioImport))
        {
            return None;
        }
        let job = self.job.as_ref()?;
        let selected = self.selected?;
        let clip = job
            .audio
            .iter()
            .find(|clip| clip.segment_id == selected)?
            .clone();
        let enabled = self.overlay.is_none();
        let playing = self.player.as_ref().is_some_and(|player| player.playing());
        let style = TimelineStyle {
            palette,
            enabled,
            keyboard_focus: self.keyboard_focus,
            reduced_motion: self.appearance.reduced_motion || cx.reduce_motion(),
        };
        self.timeline.update(cx, |timeline, cx| {
            timeline.set_clip(
                job.id,
                job.generation,
                &clip,
                self.player.as_ref(),
                style,
                cx,
            );
        });
        let timeline = AnyView::from(self.timeline.clone())
            .cached(div().flex_1().h(px(34.)).min_w_0().style().clone());
        let attribution = self.clip_voices(&clip, palette, cx);
        let label = if playing { "暂停" } else { "播放" };
        let play = with_tip(
            self.control(
                "play",
                icon(
                    if playing { Icon::Pause } else { Icon::Play },
                    if enabled && !self.loading_audio {
                        palette.on_action
                    } else {
                        palette.muted
                    },
                    15.,
                ),
                Tone::Primary,
                enabled && !self.loading_audio,
                palette,
                cx,
                |this, _, cx| this.play(cx),
            )
            .size(px(34.))
            .px_0()
            .rounded_full(),
            label,
            palette,
        );
        let save = with_tip(
            self.control(
                "save-audio",
                icon(Icon::Download, palette.muted, 16.),
                Tone::Quiet,
                enabled && self.busy.is_none(),
                palette,
                cx,
                |this, window, cx| this.choose_segment_audio(window, cx),
            )
            .size(px(34.))
            .px_0()
            .rounded_full(),
            "下载本段",
            palette,
        );
        let height = self.view_motion.playback_height.clone();
        let scroll_inset = height.get().max(px(48.)) + px(22.);
        let edge = playback_backdrop(scroll_inset + px(24.), palette);
        let measure = canvas(
            move |bounds, window, _| {
                if height.replace(bounds.size.height) != bounds.size.height {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        Some(FloatingPlayback {
            scroll_inset,
            element: div()
                .absolute()
                .inset_0()
                .child(edge)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(15.))
                        .flex()
                        .justify_center()
                        .px(px(14.))
                        .child(
                            surface(Surface::Playback, palette)
                                .id("playback-dock")
                                .relative()
                                .block_mouse_except_scroll()
                                .w_full()
                                .max_w(px(650.))
                                .flex()
                                .flex_col()
                                .gap(px(5.))
                                .px(px(8.))
                                .py(px(6.))
                                .child(measure)
                                .children(attribution.map(|voices| {
                                    div()
                                        .id("playback-voices")
                                        .flex_none()
                                        .max_h(px(72.))
                                        .overflow_y_scroll()
                                        .child(voices)
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(9.))
                                        .child(play)
                                        .child(timeline)
                                        .child(save),
                                ),
                        ),
                )
                .into_any_element(),
        })
    }
}
