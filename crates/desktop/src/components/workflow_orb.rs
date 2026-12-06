use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, MouseMoveEvent, Pixels, Subscription, Task, Window, canvas, point, prelude::*,
    px,
};

use super::Palette;
use super::motion::{Spring, Transition};

mod face;
mod paint;
pub(crate) use face::OrbMood;
use face::{Face, Gesture};
use paint::{Effect, EffectFrame, paint};

pub(crate) const DIAMETER: f32 = 46.;
pub(crate) const GAP: f32 = 11.;
pub(crate) const ROW_WIDTH: f32 = 810. + (DIAMETER + GAP) * 2.;
pub(crate) const BOTTOM: f32 = 16.;
pub(crate) const POPOVER_BOTTOM: f32 = 70.;

pub(crate) fn anchor_right(width: Pixels) -> Pixels {
    let margin = if width < px(720.) { px(12.) } else { px(25.) };
    ((width - px(ROW_WIDTH)) / 2.).max(margin)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct OrbStyle {
    pub mood: OrbMood,
    pub open: bool,
    pub reduced_motion: bool,
    pub greeting: bool,
    pub palette: Palette,
}

pub(crate) struct WorkflowOrb {
    style: OrbStyle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    gaze_x: Spring,
    gaze_y: Spring,
    compression: Spring,
    from: Face,
    target: Face,
    blend: Transition,
    animated: bool,
    beat: usize,
    waking: Waking,
    timer: Option<Task<()>>,
    effect: Option<(Effect, Instant)>,
    activation: Option<Subscription>,
}

impl WorkflowOrb {
    pub(crate) fn new(style: OrbStyle) -> Self {
        let now = Instant::now();
        let face = style.mood.face();
        Self {
            style,
            bounds: Rc::default(),
            gaze_x: Spring::at(0., now),
            gaze_y: Spring::at(0., now),
            compression: Spring::at(0., now),
            from: face,
            target: face,
            blend: Transition::at(1., now),
            animated: false,
            beat: 0,
            waking: if style.mood == OrbMood::Standby || style.greeting {
                Waking::Pending
            } else {
                Waking::Settled
            },
            timer: None,
            effect: None,
            activation: None,
        }
    }

    pub(crate) fn set_style(&mut self, style: OrbStyle, cx: &mut Context<Self>) {
        if self.style == style {
            return;
        }
        if self.style.mood != style.mood {
            self.timer = None;
            self.beat = 0;
            self.waking = if style.mood == OrbMood::Standby {
                Waking::Pending
            } else {
                Waking::Settled
            };
            self.effect = (self.animated && style.mood == OrbMood::Completed)
                .then(|| (Effect::Excited, Instant::now()));
            self.set_face(style.mood.face(), 190);
        }
        if style.greeting && !self.style.greeting && style.mood != OrbMood::Standby {
            self.waking = Waking::Pending;
        }
        if self.style.open != style.open {
            self.rest(cx);
        }
        self.style = style;
        cx.notify();
    }

    pub(crate) fn look(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(bounds) = self.bounds.get() {
            let center = bounds.center();
            let pose = |delta: Pixels| (f32::from(delta) / 8.).clamp(-1.8, 1.8);
            let now = Instant::now();
            self.gaze_x.retarget(pose(event.position.x - center.x), now);
            self.gaze_y.retarget(pose(event.position.y - center.y), now);
            cx.notify();
        }
    }

    pub(crate) fn rest(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.gaze_x.retarget(0., now);
        self.gaze_y.retarget(0., now);
        self.compression.retarget(0., now);
        cx.notify();
    }

    pub(crate) fn press(&mut self, pressed: bool, cx: &mut Context<Self>) {
        self.compression
            .retarget(if pressed { 2.1 } else { 0. }, Instant::now());
        cx.notify();
    }

    fn set_face(&mut self, face: Face, milliseconds: u64) {
        let now = Instant::now();
        self.from = self.face_at(now).0;
        self.target = face;
        self.blend = if self.animated && self.from != face {
            let mut blend = Transition::at(0., now);
            blend.retarget(1., now, Duration::from_millis(milliseconds));
            blend
        } else {
            Transition::at(1., now)
        };
    }

    fn face_at(&self, now: Instant) -> (Face, bool) {
        let (blend, moving) = self.blend.sample(now);
        (self.from.between(self.target, blend), moving)
    }

    fn schedule_gesture(&mut self, cx: &mut Context<Self>) {
        let waking = self.waking == Waking::Playing;
        let beats = if waking {
            WAKE_BEATS
        } else {
            beats_for(self.style.mood)
        };
        if !self.animated || beats.is_empty() || self.timer.is_some() {
            return;
        }
        let delay = cx
            .background_executor()
            .timer(Duration::from_millis(beats[self.beat].stay_ms));
        self.timer = Some(cx.spawn(async move |orb, cx| {
            delay.await;
            let _ = orb.update(cx, |orb, cx| {
                orb.timer = None;
                orb.beat += 1;
                if orb.beat == beats.len() {
                    orb.beat = 0;
                    if waking {
                        orb.waking = Waking::Settled;
                        orb.set_face(orb.style.mood.face(), 185);
                        cx.notify();
                        return;
                    }
                }
                let next = beats[orb.beat];
                if matches!(next.gesture, Gesture::Wake) {
                    orb.effect = Some((Effect::Waking, Instant::now()));
                }
                let mood = if waking {
                    OrbMood::Standby
                } else {
                    orb.style.mood
                };
                orb.set_face(mood.face().gesture(next.gesture), next.move_ms);
                cx.notify();
            });
        }));
    }
}

impl Render for WorkflowOrb {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.activation
            .get_or_insert_with(|| cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        let animated =
            window.is_window_active() && !self.style.reduced_motion && !cx.reduce_motion();
        let now = Instant::now();
        if self.animated != animated {
            self.animated = animated;
            if !animated {
                self.timer = None;
                self.beat = 0;
                if self.waking == Waking::Playing {
                    self.waking = Waking::Settled;
                }
                self.effect = None;
                self.set_face(self.style.mood.face(), 0);
                self.gaze_x = Spring::at(0., now);
                self.gaze_y = Spring::at(0., now);
                self.compression = Spring::at(0., now);
            }
        }
        if animated && self.waking == Waking::Pending {
            self.waking = Waking::Playing;
            self.timer = None;
            self.beat = 0;
            self.set_face(
                OrbMood::Standby.face().gesture(WAKE_BEATS[0].gesture),
                WAKE_BEATS[0].move_ms,
            );
        }
        self.schedule_gesture(cx);
        let (face, face_moving) = self.face_at(now);
        let (x, x_moving) = self.gaze_x.sample(now);
        let (y, y_moving) = self.gaze_y.sample(now);
        let (press, press_moving) = self.compression.sample(now);
        let effect = self
            .effect
            .and_then(|(kind, start)| EffectFrame::at(kind, now.saturating_duration_since(start)));
        if animated && (face_moving || x_moving || y_moving || press_moving || effect.is_some()) {
            window.request_animation_frame();
        }
        let style = self.style;
        let pointer = if animated { point(x, y) } else { point(0., 0.) };
        let press = if animated { press } else { 0. };
        let bounds_cache = self.bounds.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                bounds_cache.set(Some(bounds));
                paint(bounds.center(), face, pointer, press, style, effect, window);
            },
        )
        .size(px(DIAMETER - 4.))
    }
}

#[derive(Clone, Copy)]
struct Beat {
    gesture: Gesture,
    stay_ms: u64,
    move_ms: u64,
}

impl Beat {
    const fn new(gesture: Gesture, stay_ms: u64, move_ms: u64) -> Self {
        Self {
            gesture,
            stay_ms,
            move_ms,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Waking {
    Pending,
    Playing,
    Settled,
}

// Adapted from the reference's waking pose: close, open with a burst, blink and settle.
const WAKE_BEATS: &[Beat] = &[
    Beat::new(Gesture::Drowsy, 500, 140),
    Beat::new(Gesture::Wake, 700, 190),
    Beat::new(Gesture::Blink, 115, 75),
];

fn beats_for(mood: OrbMood) -> &'static [Beat] {
    use Gesture::*;
    const STANDBY: &[Beat] = &[
        Beat::new(Rest, 3600, 145),
        Beat::new(GlanceLeft, 950, 215),
        Beat::new(GlanceRight, 1250, 220),
    ];
    const PREPARING: &[Beat] = &[
        Beat::new(Rest, 1650, 215),
        Beat::new(GlanceRight, 1750, 230),
    ];
    const SYNTHESIZING: &[Beat] = &[
        Beat::new(Rest, 1575, 175),
        Beat::new(Nod, 470, 195),
        Beat::new(Rest, 1230, 155),
        Beat::new(Blink, 115, 75),
    ];
    const ENTERING: &[Beat] = &[Beat::new(Rest, 1480, 185), Beat::new(Scan, 760, 210)];
    const FAILED: &[Beat] = &[
        Beat::new(Rest, 1350, 220),
        Beat::new(Downcast { blink: false }, 950, 300),
        Beat::new(Downcast { blink: true }, 185, 100),
        Beat::new(Downcast { blink: false }, 870, 175),
    ];
    match mood {
        OrbMood::Standby => STANDBY,
        OrbMood::Preparing => PREPARING,
        OrbMood::Synthesizing => SYNTHESIZING,
        OrbMood::Entering => ENTERING,
        OrbMood::Failed => FAILED,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_task_lowers_its_gaze_and_blinks_on_its_own() {
        let pose = OrbMood::Failed.face();
        let beats = beats_for(OrbMood::Failed);
        let lowered = pose.gesture(beats[1].gesture);
        let blink = pose.gesture(beats[2].gesture);
        assert!(beats[0].stay_ms < 2000);
        assert!(lowered.gaze_y > pose.gaze_y);
        assert!(lowered.squash > pose.squash);
        assert!(blink.eyes[0].height < lowered.eyes[0].height);
        assert_eq!(blink.squash, lowered.squash);
    }
}
