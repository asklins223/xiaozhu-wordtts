use std::{cell::Cell, rc::Rc, time::Instant};

use gpui::{Bounds, Div, Pixels, Stateful, canvas, fill, point, prelude::*, px, size};

use super::material::{Surface, surface};
use super::motion::Spring;
use super::{Palette, Tone};

#[derive(Clone, Default)]
pub(crate) struct SelectionMotion(Rc<Cell<Option<Selection>>>);

#[derive(Clone, Copy)]
struct Selection {
    id: &'static str,
    width: Pixels,
    left: Spring,
    right: Spring,
}

/// A shared selection surface. Each item's real layout determines the indicator geometry.
pub(crate) struct Segmented {
    selected: &'static str,
    motion: SelectionMotion,
    measured: Rc<Cell<Option<Bounds<Pixels>>>>,
    palette: Palette,
    animate: bool,
}

impl Segmented {
    pub fn new(
        selected: &'static str,
        motion: SelectionMotion,
        palette: Palette,
        animate: bool,
    ) -> Self {
        Self {
            selected,
            motion,
            measured: Rc::default(),
            palette,
            animate,
        }
    }

    // A selected quiet button would paint its hover fill over the sliding indicator.
    pub fn tone(&self, id: &str) -> Tone {
        if self.selected == id {
            Tone::Bare
        } else {
            Tone::Quiet
        }
    }

    pub fn track(&self) -> Div {
        let motion = self.motion.0.clone();
        let measured = self.measured.clone();
        let color = self.palette.indicator();
        let selected = self.selected;
        let animate = self.animate;
        let indicator = canvas(
            |bounds, _, _| bounds,
            move |_, track, window, _| {
                let Some(target) = measured.get() else {
                    return;
                };
                let now = Instant::now();
                let left = target.left() - track.left();
                let right = target.right() - track.left();
                let mut selection = motion
                    .get()
                    .filter(|old| animate && old.width == track.size.width)
                    .unwrap_or_else(|| Selection {
                        id: selected,
                        width: track.size.width,
                        left: Spring::at(left.into(), now),
                        right: Spring::at(right.into(), now),
                    });
                if selection.id != selected {
                    selection.left.retarget(left.into(), now);
                    selection.right.retarget(right.into(), now);
                    selection.id = selected;
                }
                motion.set(Some(selection));
                let (left, moving_left) = selection.left.sample(now);
                let (right, moving_right) = selection.right.sample(now);
                if moving_left || moving_right {
                    window.request_animation_frame();
                }
                let bounds = Bounds::new(
                    point(track.left() + px(left), target.top()),
                    size(px((right - left).max(1.)), target.size.height),
                );
                window.paint_quad(fill(bounds, color).corner_radii(bounds.size.height / 2.));
            },
        );
        surface(Surface::Well, self.palette)
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded_full()
            .overflow_hidden()
            .child(indicator.absolute().inset_0().size_full())
    }

    pub fn item(&self, id: &'static str, control: Stateful<Div>) -> Stateful<Div> {
        let selected = id == self.selected;
        let color = if selected {
            self.palette.selected_text
        } else {
            self.palette.muted
        };
        control
            .relative()
            .h(px(28.))
            .px(px(11.))
            .rounded_full()
            .text_color(color)
            .when(selected, |control| {
                let measured = self.measured.clone();
                control.child(
                    canvas(
                        move |bounds, _, _| measured.set(Some(bounds)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            })
    }
}
