use std::time::Duration;

use gpui::{
    Bounds, PathBuilder, Pixels, Point, Rgba, Window, fill, linear_color_stop, linear_gradient,
    point, px, rgb, size,
};

use super::super::{material::alpha, motion::ease_out};
use super::OrbStyle;
use super::face::{Eye, Face};

#[derive(Clone, Copy)]
pub(super) enum Effect {
    Waking,
    Excited,
}

#[derive(Clone, Copy)]
pub(super) struct EffectFrame {
    kind: Effect,
    progress: f32,
}

impl EffectFrame {
    pub(super) fn at(kind: Effect, elapsed: Duration) -> Option<Self> {
        let duration = match kind {
            Effect::Waking => 0.54,
            Effect::Excited => 0.58,
        };
        let progress = elapsed.as_secs_f32() / duration;
        (progress < 1.).then_some(Self { kind, progress })
    }

    fn body(self) -> (f32, f32, f32) {
        let t = self.progress;
        match self.kind {
            Effect::Waking => (1.2 * (1. - ease_out(t)), 0., 0.),
            Effect::Excited if t < 0.14 => (0., 1.15 * ease_out(t / 0.14), 0.),
            Effect::Excited => {
                let flight = ((t - 0.14) / 0.72).min(1.);
                let hop = 4. * flight * (1. - flight);
                (2.55 * hop, -0.92 * hop, 9. * hop)
            }
        }
    }
}

pub(super) fn paint(
    center: Point<Pixels>,
    face: Face,
    pointer: Point<f32>,
    press: f32,
    style: OrbStyle,
    effect: Option<EffectFrame>,
    window: &mut Window,
) {
    let (lift, compression, tilt) = effect.map_or((0., 0., 0.), EffectFrame::body);
    let squash = face.squash + press + compression;
    let rx = 1. + squash * 0.027;
    let ry = 1. - squash * 0.043;
    let lean = face.gaze_x * 0.26;
    let (sin, cos) = (tilt + 1.4 * face.gaze_x).to_radians().sin_cos();
    let at = |x: f32, y: f32| {
        point(
            center.x + px(x * rx * cos - y * ry * sin + lean),
            center.y + px(x * rx * sin + y * ry * cos + squash * 0.56 - lift),
        )
    };
    let (top, base, eye, highlight) = if style.palette.is_dark() {
        (0x7d9dc2, 0x4e6789, 0xf6faff, 0.36)
    } else {
        (0x343b49, 0x12151c, 0xf7f9ff, 0.25)
    };
    let mut body = PathBuilder::fill();
    body.move_to(at(-1.5, -17.7));
    body.cubic_bezier_to(at(17.1, -2.1), at(7.4, -18.7), at(15.8, -10.8));
    body.cubic_bezier_to(at(7.9, 16.), at(18.6, 6.8), at(14.1, 13.1));
    body.cubic_bezier_to(at(-13.7, 11.7), at(0.2, 19.6), at(-8.7, 16.1));
    body.cubic_bezier_to(at(-15.5, -9.25), at(-19.4, 6.1), at(-20., -1.9));
    body.cubic_bezier_to(at(-1.5, -17.7), at(-12.2, -14.1), at(-8.15, -16.9));
    body.close();
    if let Ok(body) = body.build() {
        window.paint_path(
            body,
            linear_gradient(
                143.,
                linear_color_stop(rgb(top), 0.),
                linear_color_stop(rgb(base), 1.),
            ),
        );
    }

    let mut glint = PathBuilder::stroke(px(0.75));
    glint.move_to(at(-13.35, -5.7));
    glint.cubic_bezier_to(at(-4.4, -14.), at(-11.6, -10.75), at(-8., -13.05));
    if let Ok(glint) = glint.build() {
        window.paint_path(glint, alpha(rgb(0xd9e7ff), highlight));
    }

    let lift = if style.open { 0.45 } else { 0. };
    let gaze_x = (face.gaze_x + pointer.x).clamp(-3.8, 3.8);
    let gaze_y = (face.gaze_y + pointer.y).clamp(-3.65, 3.1) - lift;
    for pupil in face.eyes {
        paint_eye(pupil, rgb(eye), |x, y| at(x + gaze_x, y + gaze_y), window);
    }
    if let Some(color) = style.mood.accent(style.palette) {
        dot(window, at(10.6, 10.2), 2.1, color);
    }
    if let Some(effect) = effect {
        paint_effect(center, effect, window);
    }
}

fn paint_eye(eye: Eye, color: Rgba, at: impl Fn(f32, f32) -> Point<Pixels>, window: &mut Window) {
    let rx = eye.width / 2.;
    let ry = eye.height / 2.;
    let (sin, cos) = eye.angle.to_radians().sin_cos();
    let p = |x: f32, y: f32| at(eye.x + x * cos - y * sin, eye.y + x * sin + y * cos);
    let top = eye.arc - ry;
    let bottom = eye.arc + ry;
    let mut path = PathBuilder::fill();
    path.move_to(p(-rx, 0.));
    path.cubic_bezier_to(p(0., top), p(-rx, -0.62 * ry), p(-0.58 * rx, top));
    path.cubic_bezier_to(p(rx, 0.), p(0.58 * rx, top), p(rx, -0.62 * ry));
    path.cubic_bezier_to(p(0., bottom), p(rx, 0.62 * ry), p(0.58 * rx, bottom));
    path.cubic_bezier_to(p(-rx, 0.), p(-0.58 * rx, bottom), p(-rx, 0.62 * ry));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_effect(center: Point<Pixels>, frame: EffectFrame, window: &mut Window) {
    let at = |x: f32, y: f32| point(center.x + px(x), center.y + px(y));
    match frame.kind {
        Effect::Waking => {
            let spread = ease_out(frame.progress);
            let opacity = (1. - frame.progress) * 0.75;
            let radius = 15. + spread * 7.;
            for (angle, color) in [
                (-146_f32, 0xab9ae9),
                (-74., 0xe8b96e),
                (-18., 0x71c3ca),
                (76., 0x75cbc4),
            ] {
                let (y, x) = angle.to_radians().sin_cos();
                dot(
                    window,
                    at(x * radius, y * radius),
                    1.55 - 0.55 * spread,
                    alpha(rgb(color), opacity),
                );
            }
        }
        Effect::Excited => {
            let t = ((frame.progress - 0.2) / 0.7).clamp(0., 1.);
            let opacity = t.min(1. - t) * 1.7;
            if opacity <= 0. {
                return;
            }
            let travel = 3.3 * ease_out(t);
            for (offset, color) in [(0., 0xb399ed), (2.5, 0x75b5ec), (5., 0x6bcdca)] {
                let mut trail = PathBuilder::stroke(px(1.25));
                trail.move_to(at(-18.7 - travel, -6.4 + offset + travel * 0.5));
                trail.cubic_bezier_to(
                    at(-12.5 - travel, -12.4 + offset),
                    at(-19.9 - travel, -10.7 + offset),
                    at(-16.4 - travel, -12.2 + offset),
                );
                if let Ok(trail) = trail.build() {
                    window.paint_path(trail, alpha(rgb(color), opacity));
                }
            }
        }
    }
}

fn dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Rgba) {
    let bounds = Bounds {
        origin: point(center.x - px(radius), center.y - px(radius)),
        size: size(px(radius * 2.), px(radius * 2.)),
    };
    window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
}
