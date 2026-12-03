use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde_json::Value;

use super::Cdp;
use super::feedback::{PagePointer, PointerHost};
use super::glow::WindowGlow;

const VISUAL_BUDGET: Duration = Duration::from_millis(120);

pub(super) struct ControlFeedback {
    pointer: PagePointer,
    glow: WindowGlow,
    active: bool,
    appearance: Option<PathBuf>,
}

impl ControlFeedback {
    pub(super) fn new(browser_pid: Option<u32>, profile: &Path) -> Self {
        Self {
            pointer: PagePointer::default(),
            glow: WindowGlow::new(browser_pid.filter(|_| !cfg!(test))),
            active: false,
            appearance: profile.parent().map(|root| root.join("appearance.json")),
        }
    }

    pub(super) fn set_active(&mut self, cdp: &mut Cdp, session: &str, active: bool) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            let reduced_motion = self.appearance.as_deref().is_some_and(|path| {
                crate::store::read_json::<Value>(path)
                    .is_ok_and(|appearance| appearance["reduced_motion"] == true)
            });
            self.pointer
                .set_reduced_motion(&mut Channel::new(cdp, session), reduced_motion);
            self.glow.set_visible(true, !reduced_motion);
        } else {
            self.glow.set_visible(false, false);
            if !self.pointer.hide(&mut Channel::new(cdp, session)) {
                self.clear_pointer(cdp, session);
            }
        }
    }

    pub(super) fn point_at(&mut self, cdp: &mut Cdp, session: &str, x: f64, y: f64, clicked: bool) {
        if self.active {
            let mut channel = Channel::new(cdp, session);
            if clicked {
                self.pointer.click_at(&mut channel, x, y);
            } else {
                self.pointer.move_to(&mut channel, x, y);
            }
        }
    }

    pub(super) fn finish(&mut self, cdp: &mut Cdp, session: &str) {
        self.glow.set_visible(false, false);
        self.clear_pointer(cdp, session);
    }

    fn clear_pointer(&mut self, cdp: &mut Cdp, session: &str) {
        if !self.pointer.remove(&mut Channel::new(cdp, session))
            && !self.pointer.remove(&mut Channel::new(cdp, session))
        {
            eprintln!("未能清理浏览器内的录入提示");
        }
    }
}

struct Channel<'a> {
    cdp: &'a mut Cdp,
    session: &'a str,
    deadline: Instant,
}

impl<'a> Channel<'a> {
    fn new(cdp: &'a mut Cdp, session: &'a str) -> Self {
        Self {
            cdp,
            session,
            deadline: Instant::now() + VISUAL_BUDGET,
        }
    }
}

impl PointerHost for Channel<'_> {
    fn cdp(&mut self, method: &str, params: Value) -> Result<Value> {
        let budget = self.deadline.saturating_duration_since(Instant::now());
        ensure!(!budget.is_zero(), "浏览器反馈超时");
        self.cdp
            .call_with_budget(Some(self.session), method, params, budget)
    }
}
