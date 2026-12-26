use std::{
    collections::HashSet,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use gpui::{Pixels, Point, ScrollHandle};
use uuid::Uuid;
use wordtts_protocol::SourceSpan;

use crate::Desktop;
use crate::components::motion::Transition;
use crate::player::Player;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReviewMode {
    Result,
    Source,
    Audio,
    Entry,
}

impl ReviewMode {
    fn order(self) -> u8 {
        match self {
            Self::Result => 0,
            Self::Source => 1,
            Self::Audio => 2,
            Self::Entry => 3,
        }
    }
}

#[derive(Clone)]
pub(super) struct ReviewPanelSnapshot {
    pub(super) mode: ReviewMode,
    path: Vec<usize>,
    collapsed: HashSet<Vec<usize>>,
    entry: Option<u32>,
    source: Option<SourceSpan>,
    source_figure: Option<u32>,
    source_sheet: Option<(String, u32)>,
    sheet_column: Option<u32>,
    answers_open: bool,
    materials_open: bool,
    issues_open: bool,
    visible_page: usize,
    word_zoom: usize,
    selected: Option<u32>,
    player: Weak<Player>,
    detail_scroll: ScrollHandle,
    detail_offset: Point<Pixels>,
    result_scroll: ScrollHandle,
    result_offset: Point<Pixels>,
    sheet_horizontal: ScrollHandle,
    sheet_horizontal_offset: Point<Pixels>,
}

impl ReviewPanelSnapshot {
    pub(super) fn capture(desktop: &Desktop, mode: ReviewMode) -> Self {
        Self {
            mode,
            path: desktop.review.path.clone(),
            collapsed: desktop.review.collapsed.clone(),
            entry: desktop.review.entry,
            source: desktop.review.source,
            source_figure: desktop.review.source_figure,
            source_sheet: desktop.review.source_sheet.clone(),
            sheet_column: desktop.review.sheet_column,
            answers_open: desktop.review.answers_open,
            materials_open: desktop.review.materials_open,
            issues_open: desktop.review.issues_open,
            visible_page: desktop.review.visible_page,
            word_zoom: desktop.review.word_zoom,
            selected: desktop.selected,
            player: desktop
                .player
                .as_ref()
                .map_or_else(Weak::new, Rc::downgrade),
            detail_scroll: desktop.review.detail_scroll.clone(),
            detail_offset: desktop.review.detail_scroll.offset(),
            result_scroll: desktop.review.result_scroll.clone(),
            result_offset: desktop.review.result_scroll.offset(),
            sheet_horizontal: desktop.review.sheet_horizontal.clone(),
            sheet_horizontal_offset: desktop.review.sheet_horizontal.offset(),
        }
    }

    pub(super) fn apply(&self, desktop: &mut Desktop) {
        self.apply_fields(desktop);
        let detail_scroll = ScrollHandle::new();
        detail_scroll.set_offset(self.detail_offset);
        let result_scroll = ScrollHandle::new();
        result_scroll.set_offset(self.result_offset);
        let sheet_horizontal = ScrollHandle::new();
        sheet_horizontal.set_offset(self.sheet_horizontal_offset);
        desktop.review.detail_scroll = detail_scroll;
        desktop.review.result_scroll = result_scroll;
        desktop.review.sheet_horizontal = sheet_horizontal;
    }

    pub(super) fn restore(&self, desktop: &mut Desktop) {
        self.apply_fields(desktop);
        desktop.review.detail_scroll = self.detail_scroll.clone();
        desktop.review.result_scroll = self.result_scroll.clone();
        desktop.review.sheet_horizontal = self.sheet_horizontal.clone();
    }

    fn apply_fields(&self, desktop: &mut Desktop) {
        desktop.review.path = self.path.clone();
        desktop.review.collapsed = self.collapsed.clone();
        desktop.review.entry = self.entry;
        desktop.review.source = self.source;
        desktop.review.source_figure = self.source_figure;
        desktop.review.source_sheet = self.source_sheet.clone();
        desktop.review.sheet_column = self.sheet_column;
        desktop.review.answers_open = self.answers_open;
        desktop.review.materials_open = self.materials_open;
        desktop.review.issues_open = self.issues_open;
        desktop.review.visible_page = self.visible_page;
        desktop.review.word_zoom = self.word_zoom;
        desktop.selected = self.selected;
        desktop.player = self.player.upgrade();
    }
}

pub(super) struct ReviewPaperFrame {
    pub width: f32,
    pub incoming_opacity: f32,
    pub outgoing: Option<(ReviewPanelSnapshot, f32)>,
    pub direction: f32,
    pub moving: bool,
}

#[derive(Default)]
pub(in crate::view) struct ReviewPaperMotion {
    job: Option<Uuid>,
    mode: Option<ReviewMode>,
    snapshot: Option<ReviewPanelSnapshot>,
    outgoing: Option<ReviewPanelSnapshot>,
    width: Option<Transition>,
    incoming: Option<Transition>,
    outgoing_opacity: Option<Transition>,
    direction: f32,
}

impl ReviewPaperMotion {
    pub(super) fn follow_split(&mut self, width: f32, now: Instant) {
        self.width = Some(Transition::at(width, now));
    }

    pub(in crate::view::review) fn sample(
        &mut self,
        job: Uuid,
        mode: ReviewMode,
        target_width: f32,
        animate: bool,
        now: Instant,
    ) -> ReviewPaperFrame {
        if self.job != Some(job) {
            *self = Self::default();
            self.job = Some(job);
        }
        if self.mode != Some(mode) {
            let previous_mode = self.mode;
            let previous = self.snapshot.clone();
            let incoming_start = if previous.is_some() {
                if self
                    .outgoing
                    .as_ref()
                    .is_some_and(|panel| panel.mode == mode)
                {
                    self.outgoing_opacity
                        .map_or(0., |motion| motion.sample(now).0)
                } else {
                    0.
                }
            } else {
                1.
            };
            let outgoing_start = self.incoming.map_or(1., |motion| motion.sample(now).0);
            self.direction = match previous_mode {
                Some(previous) if previous.order() < mode.order() => 1.,
                Some(_) => -1.,
                None => 0.,
            };
            self.mode = Some(mode);
            self.outgoing = previous;
            if animate {
                let mut incoming = Transition::at(incoming_start, now);
                incoming.retarget(1., now, Duration::from_millis(240));
                let mut outgoing = Transition::at(outgoing_start, now);
                outgoing.retarget(0., now, Duration::from_millis(180));
                self.incoming = Some(incoming);
                self.outgoing_opacity = Some(outgoing);
            }
        }
        if !animate {
            self.width = Some(Transition::at(target_width, now));
            self.incoming = Some(Transition::at(1., now));
            self.outgoing_opacity = Some(Transition::at(0., now));
            self.outgoing = None;
        }
        let mut moving = false;
        let width = if let Some(mut motion) = self.width {
            if animate {
                motion.retarget(target_width, now, Duration::from_millis(320));
            }
            let (value, active) = motion.sample(now);
            moving |= active;
            self.width = Some(motion);
            value
        } else {
            self.width = Some(Transition::at(target_width, now));
            target_width
        };
        let (incoming_opacity, incoming_moving) = self
            .incoming
            .map_or((1., false), |motion| motion.sample(now));
        let (outgoing_opacity, outgoing_moving) = self
            .outgoing_opacity
            .map_or((0., false), |motion| motion.sample(now));
        moving |= incoming_moving || outgoing_moving;
        if incoming_opacity >= 1. && outgoing_opacity <= 0. {
            self.outgoing = None;
        }
        let outgoing = self
            .outgoing
            .clone()
            .map(|panel| (panel, outgoing_opacity))
            .filter(|(_, opacity)| *opacity > 0.001);
        ReviewPaperFrame {
            width,
            incoming_opacity,
            outgoing,
            direction: self.direction,
            moving,
        }
    }

    pub(in crate::view::review) fn finish(&mut self, snapshot: ReviewPanelSnapshot) {
        self.snapshot = Some(snapshot);
    }

    pub(crate) fn clear(&mut self) {
        self.job = None;
        self.mode = None;
        self.snapshot = None;
        self.outgoing = None;
        self.width = None;
        self.incoming = None;
        self.outgoing_opacity = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_tabs_keeps_the_current_workspace_width() {
        let start = Instant::now();
        let job = Uuid::new_v4();
        let mut motion = ReviewPaperMotion::default();
        motion.sample(job, ReviewMode::Result, 952., true, start);
        let source = motion.sample(
            job,
            ReviewMode::Source,
            1240.,
            true,
            start + Duration::from_millis(40),
        );
        assert_eq!(source.direction, 1.);
        let source_mid = motion.sample(
            job,
            ReviewMode::Source,
            1240.,
            true,
            start + Duration::from_millis(120),
        );
        let reversed = motion.sample(
            job,
            ReviewMode::Result,
            952.,
            true,
            start + Duration::from_millis(120),
        );
        assert_eq!(reversed.direction, -1.);
        assert_eq!(reversed.width, source_mid.width);
        assert!(reversed.moving);
    }

    #[test]
    fn reduced_motion_finishes_the_workspace_change_immediately() {
        let start = Instant::now();
        let job = Uuid::new_v4();
        let mut motion = ReviewPaperMotion::default();
        motion.sample(job, ReviewMode::Result, 952., true, start);
        let frame = motion.sample(
            job,
            ReviewMode::Source,
            1240.,
            false,
            start + Duration::from_millis(40),
        );
        assert_eq!(frame.width, 1240.);
        assert_eq!(frame.incoming_opacity, 1.);
        assert!(frame.outgoing.is_none());
        assert!(!frame.moving);
    }
}
