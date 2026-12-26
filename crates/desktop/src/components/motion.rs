use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Point, Window, div, point, prelude::*, px,
};

pub(crate) fn ease_out(t: f32) -> f32 {
    cubic_bezier(t, (0.23, 1.), (0.32, 1.))
}

pub(crate) fn ease_layout(t: f32) -> f32 {
    cubic_bezier(t, (0.30, 0.), (0.22, 1.))
}

pub(crate) fn ease_in_out(t: f32) -> f32 {
    cubic_bezier(t, (0.77, 0.), (0.175, 1.))
}

fn cubic_bezier(t: f32, first: (f32, f32), second: (f32, f32)) -> f32 {
    if t <= 0. || t >= 1. {
        return t.clamp(0., 1.);
    }
    let axis = |u: f32, a: f32, b: f32| {
        let v = 1. - u;
        3. * v * v * u * a + 3. * v * u * u * b + u * u * u
    };
    let (mut low, mut high) = (0., 1.);
    for _ in 0..14 {
        let u = (low + high) * 0.5;
        if axis(u, first.0, second.0) < t {
            low = u;
        } else {
            high = u;
        }
    }
    axis((low + high) * 0.5, first.1, second.1)
}

#[derive(Clone, Copy)]
pub(crate) struct Transition {
    from: f32,
    target: f32,
    started: Instant,
    duration: Duration,
}

pub(crate) struct PageMotion {
    scope: Option<&'static str>,
    key: Option<u64>,
    order: u8,
    direction: f32,
    transition: Transition,
}

pub(crate) struct PageFrame {
    pub opacity: f32,
    pub offset: f32,
    pub moving: bool,
}

impl Default for PageMotion {
    fn default() -> Self {
        Self {
            scope: None,
            key: None,
            order: 0,
            direction: 1.,
            transition: Transition::at(1., Instant::now()),
        }
    }
}

impl PageMotion {
    pub fn sample(
        &mut self,
        scope: &'static str,
        key: u64,
        order: u8,
        animate: bool,
        now: Instant,
    ) -> PageFrame {
        const START_OPACITY: f32 = 0.84;
        const DISTANCE: f32 = 7.;
        if self.scope != Some(scope) {
            *self = Self {
                scope: Some(scope),
                key: Some(key),
                order,
                transition: Transition::at(1., now),
                ..Self::default()
            };
            return PageFrame {
                opacity: 1.,
                offset: 0.,
                moving: false,
            };
        }
        if self.key != Some(key) {
            self.direction = match order.cmp(&self.order) {
                std::cmp::Ordering::Less => -1.,
                std::cmp::Ordering::Equal => 0.,
                std::cmp::Ordering::Greater => 1.,
            };
            self.key = Some(key);
            self.order = order;
            self.transition = Transition::at(if animate { START_OPACITY } else { 1. }, now);
            self.transition
                .retarget(1., now, Duration::from_millis(160));
        }
        if !animate {
            self.transition = Transition::at(1., now);
        }
        let (opacity, moving) = self.transition.sample(now);
        PageFrame {
            opacity,
            offset: if animate {
                self.direction * DISTANCE * (1. - opacity) / (1. - START_OPACITY)
            } else {
                0.
            },
            moving,
        }
    }
}

impl Transition {
    pub fn at(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            target: value,
            started: now,
            duration: Duration::ZERO,
        }
    }

    pub fn retarget(&mut self, target: f32, now: Instant, duration: Duration) {
        if self.target != target {
            let (from, _) = self.sample(now);
            *self = Self {
                from,
                target,
                started: now,
                duration,
            };
        }
    }

    pub fn sample(self, now: Instant) -> (f32, bool) {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.duration || self.from == self.target {
            return (self.target, false);
        }
        let time = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        (self.from + (self.target - self.from) * ease_out(time), true)
    }
}

/// Keyed enter/exit progress for conditional surfaces: menus, disclosures, details.
#[derive(Clone, Default)]
pub(crate) struct RevealStates(Rc<RefCell<RevealBank>>);

#[derive(Default)]
struct RevealBank {
    entries: HashMap<String, Transition>,
    animating: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RevealFrame {
    pub progress: f32,
}

impl RevealFrame {
    pub fn visible(self) -> bool {
        self.progress > 0.001
    }

    pub fn offset(self, distance: f32) -> f32 {
        distance * (1. - self.progress)
    }
}

impl RevealStates {
    pub(crate) fn clear(&self) {
        let mut bank = self.0.borrow_mut();
        bank.entries.clear();
        bank.animating = false;
    }

    pub(crate) fn reset_frame(&self) {
        self.0.borrow_mut().animating = false;
    }

    pub(crate) fn animating(&self) -> bool {
        self.0.borrow().animating
    }

    pub(crate) fn sample(
        &self,
        id: impl Into<String>,
        open: bool,
        animate: bool,
        now: Instant,
        enter: Duration,
        exit: Duration,
    ) -> RevealFrame {
        let target = if open { 1. } else { 0. };
        let mut bank = self.0.borrow_mut();
        let transition = bank
            .entries
            .entry(id.into())
            // Sections that default to open first render settled.
            .or_insert_with(|| Transition::at(target, now));
        if animate {
            transition.retarget(target, now, if open { enter } else { exit });
        } else {
            *transition = Transition::at(target, now);
        }
        let (progress, moving) = transition.sample(now);
        bank.animating |= moving;
        RevealFrame { progress }
    }
}

/// Fade and slide a surface in place; the caller decides when it is mounted.
pub(crate) fn revealing(content: impl IntoElement, frame: RevealFrame, distance: f32) -> Div {
    div().opacity(frame.progress).child(translated(
        content,
        point(px(0.), px(frame.offset(distance))),
    ))
}

/// Keeps velocity across a change of target.
#[derive(Clone, Copy)]
pub(crate) struct Spring {
    from: f32,
    target: f32,
    velocity: f32,
    started: Instant,
}

impl Spring {
    pub fn at(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            target: value,
            velocity: 0.,
            started: now,
        }
    }

    pub fn retarget(&mut self, target: f32, now: Instant) {
        if self.target != target {
            let (from, velocity, _) = self.evaluate(now);
            *self = Self {
                from,
                target,
                velocity,
                started: now,
            };
        }
    }

    pub fn sample(self, now: Instant) -> (f32, bool) {
        let (value, _, moving) = self.evaluate(now);
        (value, moving)
    }

    fn evaluate(self, now: Instant) -> (f32, f32, bool) {
        const RATE: f32 = std::f32::consts::TAU / 0.20;
        let t = now.saturating_duration_since(self.started).as_secs_f32();
        let distance = self.from - self.target;
        let envelope = (-RATE * t).exp();
        let slope = self.velocity + RATE * distance;
        let displacement = distance + slope * t;
        let position = displacement * envelope;
        let velocity = (slope - RATE * displacement) * envelope;
        if t >= 0.28 || (position.abs() < 0.20 && velocity.abs() < 6.) {
            return (self.target, 0., false);
        }
        (self.target + position, velocity, true)
    }
}

// Translate in prepaint so the layout stays put and hit targets travel with the pixels.
pub(crate) fn translated(element: impl IntoElement, offset: Point<Pixels>) -> impl IntoElement {
    Translation {
        element: element.into_any_element(),
        offset,
    }
}

struct Translation {
    element: AnyElement,
    offset: Point<Pixels>,
}

impl IntoElement for Translation {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Translation {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.element.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(self.offset, |window| self.element.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_a_transition_starts_at_its_current_value() {
        let start = Instant::now();
        let reversal = start + Duration::from_millis(80);
        let mut motion = Transition::at(0., start);
        motion.retarget(1., start, Duration::from_millis(240));
        let before = motion.sample(reversal).0;
        motion.retarget(0., reversal, Duration::from_millis(150));
        assert_eq!(motion.sample(reversal), (before, true));
        assert_eq!(
            motion.sample(reversal + Duration::from_millis(150)),
            (0., false)
        );
    }

    #[test]
    fn page_changes_follow_navigation_direction() {
        let start = Instant::now();
        let mut motion = PageMotion::default();
        assert_eq!(motion.sample("input", 1, 1, true, start).opacity, 1.);
        let next = motion.sample("input", 2, 2, true, start);
        assert!(next.opacity < 1.);
        assert!(next.offset > 0.);
        let back = motion.sample("input", 1, 1, true, start);
        assert!(back.offset < 0.);
    }

    #[test]
    fn reduced_motion_finishes_page_changes_immediately() {
        let start = Instant::now();
        let mut motion = PageMotion::default();
        motion.sample("input", 1, 1, true, start);
        let frame = motion.sample("input", 2, 2, false, start);
        assert_eq!(frame.opacity, 1.);
        assert_eq!(frame.offset, 0.);
        assert!(!frame.moving);
    }

    #[test]
    fn spring_keeps_velocity_when_the_selection_reverses() {
        let start = Instant::now();
        let reversal = start + Duration::from_millis(33);
        let mut motion = Spring::at(0., start);
        motion.retarget(150., start);
        let (value, velocity, _) = motion.evaluate(reversal);
        motion.retarget(0., reversal);
        let (current, current_velocity, moving) = motion.evaluate(reversal);
        assert_eq!(current, value);
        assert!((current_velocity - velocity).abs() < 0.001);
        assert!(moving);
        assert_eq!(
            motion.sample(reversal + Duration::from_millis(280)),
            (0., false)
        );
    }

    fn reveal_sample(states: &RevealStates, open: bool, at: Instant) -> RevealFrame {
        states.sample(
            "menu",
            open,
            true,
            at,
            Duration::from_millis(160),
            Duration::from_millis(120),
        )
    }

    #[test]
    fn reveal_fades_from_closed_to_open_and_back() {
        let start = Instant::now();
        let states = RevealStates::default();
        assert_eq!(reveal_sample(&states, false, start).progress, 0.);
        states.reset_frame();
        let opening = reveal_sample(&states, true, start);
        assert_eq!(opening.progress, 0.);
        assert!(states.animating());
        let mid = reveal_sample(&states, true, start + Duration::from_millis(80));
        assert!(mid.progress > 0. && mid.progress < 1.);
        states.reset_frame();
        let open = reveal_sample(&states, true, start + Duration::from_millis(160));
        assert_eq!(open.progress, 1.);
        assert!(!states.animating());
        let closing = reveal_sample(&states, false, start + Duration::from_millis(160));
        assert!(closing.progress > 0.);
        let closed = reveal_sample(&states, false, start + Duration::from_millis(400));
        assert_eq!(closed.progress, 0.);
    }

    #[test]
    fn reveal_starts_open_for_views_that_default_to_visible() {
        let states = RevealStates::default();
        let frame = reveal_sample(&states, true, Instant::now());
        assert_eq!(frame.progress, 1.);
    }

    #[test]
    fn reveal_without_motion_settles_immediately() {
        let start = Instant::now();
        let states = RevealStates::default();
        let frame = states.sample(
            "menu",
            true,
            false,
            start,
            Duration::from_millis(160),
            Duration::from_millis(120),
        );
        assert_eq!(frame.progress, 1.);
        assert!(!states.animating());
    }

    #[test]
    fn reveal_requests_frames_until_it_settles() {
        let start = Instant::now();
        let states = RevealStates::default();
        reveal_sample(&states, false, start);
        states.reset_frame();
        reveal_sample(&states, true, start);
        assert!(states.animating());
        states.reset_frame();
        reveal_sample(&states, true, start + Duration::from_millis(200));
        assert!(!states.animating());
    }
}
