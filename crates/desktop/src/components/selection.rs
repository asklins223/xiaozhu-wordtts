use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

use gpui::{AnyElement, Rgba, canvas, fill, prelude::*, px};

use super::material::alpha;
use super::motion::Transition;
use std::time::Instant;

#[derive(Clone, Default)]
pub(crate) struct SelectionStates(Rc<RefCell<HashMap<String, SelectionState>>>);

impl SelectionStates {
    pub(crate) fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

struct SelectionState {
    selected: bool,
    opacity: Transition,
}

pub(crate) fn selection_fill(
    states: &SelectionStates,
    id: &str,
    selected: bool,
    color: Rgba,
    radius: f32,
    animate: bool,
) -> AnyElement {
    let states = states.0.clone();
    let id = id.to_owned();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let now = Instant::now();
            let mut states = states.borrow_mut();
            let state = states.entry(id.clone()).or_insert_with(|| SelectionState {
                selected,
                opacity: Transition::at(if selected { 1. } else { 0. }, now),
            });
            if state.selected != selected {
                state.selected = selected;
                state.opacity.retarget(
                    if selected { 1. } else { 0. },
                    now,
                    Duration::from_millis(if animate { 150 } else { 0 }),
                );
            }
            if !animate {
                state.opacity = Transition::at(if selected { 1. } else { 0. }, now);
            }
            let (opacity, moving) = state.opacity.sample(now);
            if moving {
                window.request_animation_frame();
            }
            if opacity > 0.001 {
                window.paint_quad(fill(bounds, alpha(color, opacity)).corner_radii(px(radius)));
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}
