use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Context, Div, Pixels, Window, canvas, div, prelude::*, px};

use crate::components::motion::{Spring, Transition};
use crate::{Desktop, Overlay};

pub(in crate::view) struct LayerFrame {
    pub opacity: f32,
    pub lift: f32,
    pub scrim: f32,
}

#[derive(Default)]
pub(in crate::view) struct OverlayMotion {
    current: Option<Overlay>,
    transition: Option<Transition>,
    scrim: Option<Transition>,
    closing: bool,
    pub(super) settings_height: SheetHeight,
    pub(super) history_height: SheetHeight,
    sheet_size: Option<(Spring, Spring)>,
}

#[derive(Clone, Default)]
pub(super) struct SheetHeight(Rc<Cell<Option<Spring>>>);

impl SheetHeight {
    pub(super) fn fit(
        &self,
        body: Div,
        max_height: Pixels,
        animate: bool,
        loading: bool,
        now: Instant,
    ) -> Div {
        let height = self.height(animate, now);
        let motion = self.clone();
        let measurement = canvas(
            move |bounds, window, _| {
                if motion.measure(bounds.size.height, animate, loading, now) {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        div()
            .flex()
            .flex_col()
            .max_h(max_height)
            .overflow_hidden()
            .when_some(height, |viewport, height| viewport.h(height))
            // Measure the natural size independently of the animated clip.
            .child(body.relative().flex_none().child(measurement))
    }

    fn height(&self, animate: bool, now: Instant) -> Option<Pixels> {
        let spring = self.0.get().filter(|_| animate)?;
        Some(px(spring.sample(now).0.max(0.)))
    }

    fn measure(&self, height: Pixels, animate: bool, loading: bool, now: Instant) -> bool {
        let target = f32::from(height);
        let mut spring = self
            .0
            .get()
            .filter(|_| animate)
            .unwrap_or_else(|| Spring::at(target, now));
        if !loading {
            spring.retarget(target, now);
        }
        self.0.set(Some(spring));
        spring.sample(now).1
    }
}

/// Nested dialogs reuse the same sheet, so they only settle its content instead of
/// fading the whole layer out and back in.
const CONTINUING_OPACITY: f32 = 0.82;

impl OverlayMotion {
    pub(super) fn size(
        &mut self,
        target: (f32, f32),
        fixed: bool,
        animate: bool,
        window: &Window,
    ) -> (f32, f32) {
        if !fixed {
            self.sheet_size = None;
            return target;
        }
        let now = Instant::now();
        let (mut w, mut h) = self
            .sheet_size
            .filter(|_| animate)
            .unwrap_or_else(|| (Spring::at(target.0, now), Spring::at(target.1, now)));
        w.retarget(target.0, now);
        h.retarget(target.1, now);
        self.sheet_size = Some((w, h));
        let (width, moving_w) = w.sample(now);
        let (height, moving_h) = h.sample(now);
        if moving_w || moving_h {
            window.request_animation_frame();
        }
        (width, height)
    }

    pub(in crate::view) fn closing_plan(&self) -> bool {
        self.closing && self.current == Some(Overlay::Automation)
    }

    fn sample(
        &mut self,
        overlay: Overlay,
        now: Instant,
        reduced: bool,
        immediate: bool,
    ) -> (f32, f32, bool) {
        if self.current != Some(overlay) {
            if overlay == Overlay::Settings {
                self.settings_height.0.set(None);
            }
            if overlay == Overlay::History {
                self.history_height.0.set(None);
            }
            let continuing = self.current.is_some_and(Overlay::modal) && overlay.modal();
            self.current = Some(overlay);
            self.closing = false;
            let (start, duration) = if immediate {
                (1., 0)
            } else if continuing {
                (if reduced { 1. } else { CONTINUING_OPACITY }, 170)
            } else if reduced {
                (0., 120)
            } else if overlay == Overlay::Automation {
                (0., 220)
            } else if overlay.modal() {
                (0., 260)
            } else {
                (0., 190)
            };
            let mut transition = Transition::at(start, now);
            transition.retarget(1., now, Duration::from_millis(duration));
            self.transition = Some(transition);
            let mut scrim = Transition::at(if continuing { 1. } else { start }, now);
            scrim.retarget(1., now, Duration::from_millis(duration));
            self.scrim = Some(scrim);
        }
        let (opacity, moving) = self
            .transition
            .map_or((1., false), |motion| motion.sample(now));
        let (scrim, scrim_moving) = self.scrim.map_or((1., false), |motion| motion.sample(now));
        (opacity, scrim, moving || scrim_moving)
    }

    fn close(&mut self, overlay: Overlay, reduced: bool) -> bool {
        if self.current != Some(overlay) {
            return false;
        }
        if !self.closing
            && let Some(motion) = &mut self.transition
        {
            self.closing = true;
            let duration = if reduced {
                95
            } else if overlay == Overlay::Automation {
                crate::view::split::CLOSE_MS
            } else if overlay.modal() {
                170
            } else {
                130
            };
            motion.retarget(0., Instant::now(), Duration::from_millis(duration));
            if let Some(scrim) = &mut self.scrim {
                scrim.retarget(0., Instant::now(), Duration::from_millis(duration));
            }
        }
        true
    }

    fn reopen(&mut self) -> bool {
        if self.closing
            && let Some(motion) = &mut self.transition
        {
            self.closing = false;
            motion.retarget(1., Instant::now(), Duration::from_millis(160));
            if let Some(scrim) = &mut self.scrim {
                scrim.retarget(1., Instant::now(), Duration::from_millis(160));
            }
            return true;
        }
        false
    }
}

impl Overlay {
    pub(super) fn modal(self) -> bool {
        !matches!(self, Self::Appearance | Self::Flow | Self::Automation)
    }
}

impl Desktop {
    pub(in crate::view) fn overlay_frame(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<(Overlay, LayerFrame)> {
        let panel = self.front_panel();
        let plan = panel == Some(Overlay::Automation) && self.showing_plan();
        let motion = &mut self.view_motion.overlay;
        let Some(overlay) = panel else {
            *motion = OverlayMotion::default();
            return None;
        };
        let reduced = self.appearance.reduced_motion || cx.reduce_motion();
        let (opacity, scrim, moving) =
            motion.sample(overlay, Instant::now(), reduced, self.keyboard_focus);
        if moving {
            window.request_animation_frame();
        } else if motion.closing {
            let entity = cx.weak_entity();
            window.on_next_frame(move |window, app| {
                let _ = entity.update(app, |this, cx| {
                    if this.front_panel() == Some(overlay)
                        && this.view_motion.overlay.current == Some(overlay)
                        && this.view_motion.overlay.closing
                    {
                        this.dismiss_overlay(window, cx);
                    }
                });
            });
        }
        let distance = match overlay {
            Overlay::Automation if plan => 16.,
            Overlay::Automation => 6.,
            _ if overlay.modal() => 14.,
            _ => -7.,
        };
        Some((
            overlay,
            LayerFrame {
                opacity,
                lift: if reduced {
                    0.
                } else {
                    distance * (1. - opacity)
                },
                scrim,
            },
        ))
    }

    pub(crate) fn close_overlay_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.front_panel() else {
            return;
        };
        if overlay == Overlay::AutomationReview && self.saving_workflow_review() {
            return;
        }
        // These dialogs also own a live request or an editable nested step.
        let direct = matches!(
            overlay,
            Overlay::AudioImport
                | Overlay::Voices(_)
                | Overlay::SystemInputBatch
                | Overlay::SystemInputReconcile(_)
        );
        if direct
            || self.keyboard_focus
            || self.appearance.reduced_motion
            || cx.reduce_motion()
            || !self
                .view_motion
                .overlay
                .close(overlay, self.appearance.reduced_motion)
        {
            self.dismiss_overlay(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn resume_overlay_panel(&mut self, cx: &mut Context<Self>) {
        if self.view_motion.overlay.reopen() {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Overlay;

    #[test]
    fn settings_resize_continues_from_the_displayed_height_when_reversed() {
        let start = Instant::now();
        let height = SheetHeight::default();
        assert_eq!(height.height(true, start), None);
        assert!(!height.measure(px(140.), true, false, start));
        assert!(height.measure(px(330.), true, false, start));
        assert_eq!(height.height(true, start), Some(px(140.)));

        let switching = start + Duration::from_millis(60);
        let visible = height.height(true, switching).unwrap();
        assert!(visible > px(140.) && visible < px(330.));
        assert!(height.measure(px(140.), true, false, switching));
        let reversed = height.height(true, switching).unwrap();
        assert!(f32::from(reversed - visible).abs() < 0.01);
        assert_eq!(
            height.height(true, switching + Duration::from_millis(280)),
            Some(px(140.))
        );
    }

    #[test]
    fn settings_resize_uses_natural_height_with_motion_disabled() {
        let start = Instant::now();
        let height = SheetHeight::default();
        height.measure(px(140.), true, false, start);
        height.measure(px(330.), true, false, start);

        assert_eq!(height.height(false, start), None);
        assert!(!height.measure(px(240.), false, false, start));
        assert_eq!(height.height(true, start), Some(px(240.)));
    }

    #[test]
    fn settings_does_not_collapse_to_the_loading_message_between_tabs() {
        let start = Instant::now();
        let height = SheetHeight::default();
        height.measure(px(140.), true, false, start);

        assert!(!height.measure(px(18.), true, true, start));
        let loaded = start + Duration::from_millis(300);
        assert_eq!(height.height(true, loaded), Some(px(140.)));
        assert!(height.measure(px(330.), true, false, loaded));
    }

    #[test]
    fn opening_a_modal_fades_panel_and_scrim_in_together() {
        let start = Instant::now();
        let mut motion = OverlayMotion::default();
        let (panel, scrim, moving) = motion.sample(Overlay::History, start, false, false);
        assert_eq!((panel, scrim, moving), (0., 0., true));
        let settled = motion.sample(
            Overlay::History,
            start + Duration::from_millis(260),
            false,
            false,
        );
        assert_eq!(settled, (1., 1., false));
    }

    #[test]
    fn nested_dialogs_keep_the_scrim_and_settle_the_sheet() {
        let start = Instant::now();
        let mut motion = OverlayMotion::default();
        motion.sample(Overlay::SystemInput, start, false, false);
        let switched = start + Duration::from_millis(400);
        let frame = motion.sample(Overlay::SystemInputBatch, switched, false, false);
        assert_eq!((frame.0, frame.1, frame.2), (CONTINUING_OPACITY, 1., true));
        let settled = motion.sample(
            Overlay::SystemInputBatch,
            switched + Duration::from_millis(170),
            false,
            false,
        );
        assert_eq!(settled, (1., 1., false));
    }

    #[test]
    fn reduced_motion_skips_the_nested_settle() {
        let start = Instant::now();
        let mut motion = OverlayMotion::default();
        motion.sample(Overlay::SystemInput, start, true, false);
        let switched = start + Duration::from_millis(130);
        let frame = motion.sample(Overlay::SystemInputBatch, switched, true, false);
        assert_eq!(frame, (1., 1., false));
    }
}
