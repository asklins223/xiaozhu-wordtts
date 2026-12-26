use std::{
    cell::Cell,
    rc::{Rc, Weak},
    sync::Arc,
};

use gpui::{
    Bounds, Context, Div, FocusHandle, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, Window, canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px,
    size,
};
use uuid::Uuid;
use wordtts_protocol::AudioClip;

use super::material::alpha;
use super::{Palette, caption};
use crate::player::Player;

pub(crate) fn progress_track(fraction: f32, palette: Palette) -> Div {
    let active = linear_gradient(
        90.,
        linear_color_stop(palette.action, 0.),
        linear_color_stop(palette.blue, 1.),
    );
    let element = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let radius = bounds.size.height / 2.;
            window.paint_quad(fill(bounds, palette.track).corner_radii(radius));
            let width = bounds.size.width * fraction.clamp(0., 1.);
            if width > px(0.) {
                let active_bounds = Bounds::new(bounds.origin, size(width, bounds.size.height));
                window.paint_quad(fill(active_bounds, active).corner_radii(radius.min(width / 2.)));
            }
        },
    )
    .size_full();
    div().w_full().h(px(4.)).flex_none().child(element)
}

#[derive(Default)]
pub(crate) struct InlineProgress {
    player: Weak<Player>,
    duration: f64,
    style: Option<(Palette, bool)>,
    playing: bool,
}

impl InlineProgress {
    pub(crate) fn set_player(
        &mut self,
        player: &Rc<Player>,
        duration: f64,
        palette: Palette,
        reduced_motion: bool,
        cx: &mut Context<Self>,
    ) {
        let playing = player.playing();
        let player = Rc::downgrade(player);
        let style = Some((palette, reduced_motion));
        if !self.player.ptr_eq(&player)
            || self.duration != duration
            || self.style != style
            || self.playing != playing
        {
            self.player = player;
            self.duration = duration;
            self.style = style;
            self.playing = playing;
            cx.notify();
        }
    }
}

impl Render for InlineProgress {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut element = div().size_full();
        if let (Some(player), Some((palette, reduced_motion))) = (self.player.upgrade(), self.style)
        {
            if player.playing() && !reduced_motion {
                window.request_animation_frame();
            }
            let fraction = (player.position() / self.duration.max(0.001)).clamp(0., 1.) as f32;
            element = element
                .rounded_full()
                .overflow_hidden()
                .bg(palette.track)
                .child(div().h_full().w(gpui::relative(fraction)).bg(palette.blue));
        }
        element
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct TimelineStyle {
    pub palette: Palette,
    pub enabled: bool,
    pub keyboard_focus: bool,
    pub reduced_motion: bool,
}

pub(crate) struct Timeline {
    focus: FocusHandle,
    source: Option<(Uuid, u64, u32)>,
    style: Option<TimelineStyle>,
    samples: Arc<[u8]>,
    duration: f64,
    player: Weak<Player>,
    playing: bool,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: Rc<Cell<bool>>,
}

impl Timeline {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            source: None,
            style: None,
            samples: Arc::from([]),
            duration: 0.,
            player: Weak::new(),
            playing: false,
            bounds: Rc::default(),
            dragging: Rc::default(),
        }
    }

    pub fn set_clip(
        &mut self,
        job: Uuid,
        generation: u64,
        clip: &AudioClip,
        player: Option<&Rc<Player>>,
        style: TimelineStyle,
        cx: &mut Context<Self>,
    ) {
        let key = (job, generation, clip.segment_id);
        let playing = player.is_some_and(|player| player.playing());
        let player = player.map_or_else(Weak::new, Rc::downgrade);
        let new_player = !self.player.ptr_eq(&player);
        let changed = self.source != Some(key)
            || self.style != Some(style)
            || new_player
            || self.playing != playing;
        if self.source != Some(key) {
            self.source = Some(key);
            self.samples = clip.peaks.as_slice().into();
            self.duration = clip.duration_ms as f64 / 1000.;
            self.dragging.set(false);
        }
        self.style = Some(style);
        if !style.enabled || new_player {
            self.dragging.set(false);
        }
        self.player = player;
        self.playing = playing;
        if changed || (playing && style.reduced_motion) {
            cx.notify();
        }
    }

    fn seek_at(&self, position: Point<Pixels>) {
        if let (Some(player), Some(bounds)) = (self.player.upgrade(), self.bounds.get())
            && bounds.size.width > px(0.)
        {
            let fraction = ((position.x - bounds.left()) / bounds.size.width).clamp(0., 1.);
            player.seek(f64::from(fraction) * self.duration);
        }
    }
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(style) = self.style else {
            return div();
        };
        let palette = style.palette;
        let player = self.player.upgrade();
        let position = player.as_ref().map_or(0., |player| player.position());
        let playing = player.as_ref().is_some_and(|player| player.playing());
        let interactive = style.enabled && player.is_some();
        if playing && !style.reduced_motion {
            window.request_animation_frame();
        }
        let layout = self.bounds.clone();
        let samples = self.samples.clone();
        let progress = (position / self.duration.max(0.001)).clamp(0., 1.) as f32;
        let show_thumb =
            interactive && (playing || self.dragging.get() || self.focus.is_focused(window));
        let entity = cx.weak_entity();
        let dragging = self.dragging.clone();
        let waveform = canvas(
            move |bounds, _, _| {
                let plot = bounds.dilate(px(-4.));
                layout.set(Some(plot));
                plot
            },
            move |_, plot, window, _| {
                paint_waveform(plot, &samples, progress, show_thumb, palette, window);
                if !interactive {
                    return;
                }
                let moving = entity.clone();
                let drag_move = dragging.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, app| {
                    if phase.capture() && drag_move.get() {
                        let _ = moving.update(app, |this, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                this.seek_at(event.position);
                            } else {
                                this.dragging.set(false);
                            }
                            cx.notify();
                        });
                    }
                });
                let released = entity.clone();
                let drag_end = dragging.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, app| {
                    if phase.capture()
                        && event.button == MouseButton::Left
                        && drag_end.replace(false)
                    {
                        let _ = released.update(app, |this, cx| {
                            this.seek_at(event.position);
                            cx.notify();
                        });
                    }
                });
            },
        )
        .size_full();

        div()
            .size_full()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .id("waveform")
                    .flex_1()
                    .min_w_0()
                    .h(px(30.))
                    .rounded(px(8.))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .when(interactive, |track| {
                        let focus = self.focus.clone();
                        track
                            .track_focus(&self.focus)
                            .cursor_pointer()
                            .when(style.keyboard_focus, |track| {
                                track.focus(move |style| style.border_color(palette.focus))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(
                                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                                        window.focus(&focus, cx);
                                        this.dragging.set(true);
                                        this.seek_at(event.position);
                                        cx.notify();
                                    },
                                ),
                            )
                            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                                let offset = match event.keystroke.key.as_str() {
                                    "left" => -1.,
                                    "right" => 1.,
                                    _ => return,
                                };
                                if let Some(player) = this.player.upgrade() {
                                    player.seek(
                                        (player.position() + offset).clamp(0., this.duration),
                                    );
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            }))
                    })
                    .child(waveform),
            )
            .child(
                caption(
                    format!("{} / {}", time(position), time(self.duration)),
                    palette.muted,
                )
                .flex_none(),
            )
    }
}

fn paint_waveform(
    bounds: Bounds<Pixels>,
    samples: &[u8],
    progress: f32,
    show_thumb: bool,
    palette: Palette,
    window: &mut Window,
) {
    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return;
    }
    let playhead = bounds.left() + bounds.size.width * progress;
    if samples.is_empty() {
        let track = Bounds::new(
            point(bounds.left(), bounds.center().y - px(1.)),
            size(bounds.size.width, px(2.)),
        );
        window.paint_quad(fill(track, palette.track).corner_radii(px(1.)));
        if playhead > bounds.left() {
            let played = Bounds::new(track.origin, size(playhead - bounds.left(), px(2.)));
            window.paint_quad(fill(played, palette.blue).corner_radii(px(1.)));
        }
    } else {
        let count = ((f32::from(bounds.size.width) / 4.) as usize).clamp(1, samples.len());
        let spacing = bounds.size.width / count as f32;
        let width = (spacing - px(1.8)).clamp(px(1.), px(3.4));
        for index in 0..count {
            let start = index * samples.len() / count;
            let end = (index + 1) * samples.len() / count;
            let peak = samples[start..end].iter().copied().max().unwrap_or(0);
            let height = px(2.)
                + (bounds.size.height - px(2.)).max(px(0.))
                    * (f32::from(peak) / 100.).clamp(0., 1.);
            let x = bounds.left() + spacing * (index as f32 + 0.5);
            let bar = Bounds::new(
                point(x - width / 2., bounds.center().y - height / 2.),
                size(width, height),
            );
            let color = if x <= playhead {
                palette.blue
            } else {
                alpha(palette.outline, 0.82)
            };
            window.paint_quad(fill(bar, color).corner_radii(width / 2.));
        }
    }
    if show_thumb {
        let marker = Bounds::new(
            point(playhead - px(1.), bounds.top() - px(2.)),
            size(px(2.), bounds.size.height + px(4.)),
        );
        window.paint_quad(fill(marker, palette.blue).corner_radii(px(1.)));
    }
}

pub(crate) fn time(seconds: f64) -> String {
    let seconds = seconds.max(0.).floor() as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
