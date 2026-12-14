//! The paper's right inset and the inspector's left edge share one clock.
//! Never animate the paper's max-width towards a moving target a second time.
use super::{PLAN_INSET, PLAN_WIDTH};
use crate::components::motion::ease_layout;
use crate::{Desktop, Overlay};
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
    // 并排的执行计划属于工作区，不占用弹层。查看流程、历史和设置时保留
    // 当前计划，编辑文稿或录入配置则沿用各自的返回与重新预检流程。
    pub fn arrange(&mut self, overlay: &mut Option<Overlay>, wide: bool, plan: bool) -> bool {
        match *overlay {
            Some(Overlay::Automation) if wide && plan => {
                *overlay = None;
                self.docked = true;
            }
            None if self.docked && !(wide && plan) => {
                self.docked = false;
                *overlay = Some(Overlay::Automation);
            }
            None
            | Some(Overlay::Flow | Overlay::Appearance | Overlay::History | Overlay::Settings) => {}
            Some(_) => self.docked = false,
        }
        self.docked && wide && plan
    }

    pub fn sample(&mut self, docked: bool, closing: bool, animate: bool, now: Instant) -> f32 {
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
        self.reserved()
    }

    pub fn reserved(&self) -> f32 {
        self.progress * WIDTH
    }

    pub fn right(&self) -> f32 {
        self.reserved() - PLAN_WIDTH
    }
}

impl Desktop {
    pub(crate) fn plan_docked(&self) -> bool {
        self.view_motion.split.docked
    }

    pub(crate) fn undock_plan(&mut self) {
        self.view_motion.split.docked = false;
    }

    pub(crate) fn workflow_open(&self) -> bool {
        self.plan_docked() || self.overlay == Some(Overlay::Automation)
    }

    // 关闭操作先处理最上面的弹层，再处理右侧计划。
    pub(crate) fn front_panel(&self) -> Option<Overlay> {
        self.overlay
            .or_else(|| self.plan_docked().then_some(Overlay::Automation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn docked_plan_leaves_workspace_enabled_while_flow_opens_and_closes() {
        let mut split = Split::default();
        let mut overlay = Some(Overlay::Automation);
        assert!(split.arrange(&mut overlay, true, true));
        assert!(overlay.is_none());
        overlay = Some(Overlay::Flow);
        assert!(split.arrange(&mut overlay, true, true));
        assert!(overlay == Some(Overlay::Flow));
        overlay = None;
        assert!(split.arrange(&mut overlay, true, true));
        assert!(overlay.is_none());
        overlay = Some(Overlay::SystemInput);
        assert!(!split.arrange(&mut overlay, true, true));
        assert!(!split.docked);
        assert!(overlay == Some(Overlay::SystemInput));
    }

    #[test]
    fn compact_plan_waits_for_the_foreground_panel_and_restores_on_resize() {
        let mut split = Split::default();
        let mut overlay = Some(Overlay::Automation);
        assert!(split.arrange(&mut overlay, true, true));
        overlay = Some(Overlay::Flow);
        assert!(!split.arrange(&mut overlay, false, true));
        assert!(overlay == Some(Overlay::Flow));
        overlay = None;
        assert!(!split.arrange(&mut overlay, false, true));
        assert!(overlay == Some(Overlay::Automation));
        assert!(split.arrange(&mut overlay, true, true));
        assert!(overlay.is_none());
        assert!(!split.arrange(&mut overlay, true, false));
        assert!(overlay == Some(Overlay::Automation));
        assert!(!split.docked);
    }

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
