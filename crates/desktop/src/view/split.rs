//! The paper's right inset and the inspector's left edge share one clock.
//! Never animate the paper's max-width towards a moving target a second time.
use super::{PLAN_INSET, PLAN_WIDTH};
use crate::components::motion::ease_layout;
use std::time::Instant;

pub(super) const CLOSE_MS: u64 = 260;
const OPEN_MS: u64 = 340;
const WIDTH: f32 = PLAN_INSET + PLAN_WIDTH;

#[derive(Default)]
pub(super) struct Split {
    pub docked: bool,
    pub progress: f32,
    pub resizing: bool,
    from: f32,
    target: f32,
    started: Option<Instant>,
}

impl Split {
    pub fn sample(&mut self, docked: bool, closing: bool, animate: bool, now: Instant) -> f32 {
        self.docked = docked;
        let target = if docked && !closing { 1. } else { 0. };
        let old = self.progress;
        if !animate {
            self.started = None;
            self.progress = target;
        } else if target != self.target {
            self.from = self.progress;
            self.started = Some(now);
        } else if let Some(start) = self.started {
            let duration = if target > 0. { OPEN_MS } else { CLOSE_MS };
            let elapsed = now.saturating_duration_since(start).as_secs_f32();
            let t = elapsed * 1000. / duration as f32;
            if t >= 1. {
                self.progress = target;
                self.started = None;
            } else {
                self.progress = self.from + (target - self.from) * ease_layout(t);
            }
        }
        self.target = target;
        self.resizing = self.started.is_some() || old != self.progress;
        self.progress * WIDTH
    }

    pub fn right(&self) -> f32 {
        self.progress * WIDTH - PLAN_WIDTH
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn opening_and_closing_share_one_moving_edge() {
        let mut split = Split::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut previous = 0.;
        for ms in (0..=OPEN_MS).step_by(10) {
            let reserved = split.sample(true, false, true, at(ms));
            assert!((reserved - split.right() - PLAN_WIDTH).abs() < 0.001);
            assert!(reserved >= previous && reserved - previous < WIDTH * 0.10);
            previous = reserved;
        }
        assert_eq!(previous, WIDTH);
        assert_eq!(split.sample(true, true, true, at(400)), WIDTH);
        let middle = split.sample(true, true, true, at(500));
        assert!(middle > 0. && middle < WIDTH);
        assert_eq!(split.sample(true, false, true, at(501)), middle);
        assert_eq!(split.sample(true, false, true, at(900)), WIDTH);
        assert_eq!(split.sample(true, true, true, at(950)), WIDTH);
        assert_eq!(split.sample(false, false, true, at(950 + CLOSE_MS)), 0.);
    }

    #[test]
    fn reduced_motion_and_compact_windows_settle_immediately() {
        let mut split = Split::default();
        let now = Instant::now();
        assert_eq!(split.sample(true, false, false, now), WIDTH);
        assert_eq!(split.sample(false, false, false, now), 0.);
        split.sample(false, false, false, now);
        assert!(!split.resizing);
    }
}
