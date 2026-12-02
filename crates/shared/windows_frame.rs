use std::cell::Cell;
use std::ptr::null_mut;
use std::rc::Rc;

use gpui::{Context, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HRGN, RGN_OR,
        SetWindowRgn,
    },
    UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, IsIconic, IsZoomed},
};

const CORNER_RADIUS: f32 = 16.;

pub(crate) fn install<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    let applied = Rc::new(Cell::new(None));
    let initial = applied.clone();
    window.defer(cx, move |window, _| update(window, &initial));
    cx.observe_window_bounds(window, move |_, window, cx| {
        let applied = applied.clone();
        window.defer(cx, move |window, _| update(window, &applied));
    })
    .detach();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Square,
    Rounded {
        width: i32,
        height: i32,
        client: [i32; 4],
        radius: i32,
    },
}

fn update(window: &Window, applied: &Cell<Option<Shape>>) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as HWND;
    if unsafe { IsIconic(hwnd) } != 0 {
        return;
    }
    let shape = if window.is_fullscreen() || unsafe { IsZoomed(hwnd) } != 0 {
        Shape::Square
    } else {
        let radius = (CORNER_RADIUS * window.scale_factor()).round() as i32;
        let Some(shape) = rounded_shape(hwnd, radius) else {
            return;
        };
        shape
    };
    if applied.get() != Some(shape) && apply_shape(hwnd, shape) {
        applied.set(Some(shape));
    }
}

fn rounded_shape(hwnd: HWND, radius: i32) -> Option<Shape> {
    let mut frame = RECT::default();
    let mut client = RECT::default();
    let mut origin = POINT::default();
    if unsafe { GetWindowRect(hwnd, &mut frame) } == 0
        || unsafe { GetClientRect(hwnd, &mut client) } == 0
        || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
    {
        return None;
    }
    let width = frame.right - frame.left;
    let height = frame.bottom - frame.top;
    let left = origin.x - frame.left;
    let top = origin.y - frame.top;
    let right = (left + client.right).min(width);
    let bottom = (top + client.bottom).min(height);
    let radius = radius.min((right - left) / 2).min((bottom - top) / 2);
    (radius > 0).then_some(Shape::Rounded {
        width,
        height,
        client: [left, top, right, bottom],
        radius,
    })
}

fn apply_shape(hwnd: HWND, shape: Shape) -> bool {
    let Shape::Rounded {
        width,
        height,
        client: [left, top, right, bottom],
        radius,
    } = shape
    else {
        return unsafe { SetWindowRgn(hwnd, null_mut(), 1) } != 0;
    };
    let diameter = 2 * radius;
    let region =
        Region(unsafe { CreateRoundRectRgn(left, top, right, bottom, diameter, diameter) });
    if region.0.is_null() {
        return false;
    }
    // Keep the invisible system resize borders along each straight edge.
    for [x1, y1, x2, y2] in [
        [left + radius, 0, right - radius, height],
        [0, top + radius, width, bottom - radius],
    ] {
        let edge = Region(unsafe { CreateRectRgn(x1, y1, x2, y2) });
        if edge.0.is_null() || unsafe { CombineRgn(region.0, region.0, edge.0, RGN_OR) } == 0 {
            return false;
        }
    }
    if unsafe { SetWindowRgn(hwnd, region.0, 1) } == 0 {
        return false;
    }
    // The window owns the region once SetWindowRgn succeeds.
    std::mem::forget(region);
    true
}

struct Region(HRGN);

impl Drop for Region {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0) };
        }
    }
}
