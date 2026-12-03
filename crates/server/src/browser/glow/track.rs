//! Geometry and colors shared by the native feedback panels.

use std::f64::consts::{FRAC_PI_2, PI, TAU};

pub(super) const BORDER: [u8; 3] = [88, 131, 255];
pub(super) const HALO: [u8; 3] = [101, 154, 255];
pub(super) const CURTAIN: [u8; 3] = [79, 133, 252];
pub(super) const HIGHLIGHT: [u8; 3] = [132, 222, 255];
pub(super) const SPEED: f64 = 470.0;
pub(super) const INWARD_STOPS: [(f64, f64); 5] = [
    (0.0, 0.53),
    (0.18, 0.40),
    (0.42, 0.20),
    (0.72, 0.065),
    (1.0, 0.0),
];

#[derive(Clone, Copy)]
pub(super) struct Track {
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

impl Track {
    pub(super) fn new(width: f64, height: f64, radius: f64) -> Self {
        Self {
            width,
            height,
            radius: radius.min(width.min(height) / 2.0),
        }
    }

    pub(super) fn length(self) -> f64 {
        2.0 * (self.width + self.height - 4.0 * self.radius) + TAU * self.radius
    }

    pub(super) fn light_radius(self, scale: f64) -> f64 {
        (self.width.min(self.height) * 0.48).min(320.0 * scale)
    }

    pub(super) fn curtain_depth(self, scale: f64) -> f64 {
        let shorter = self.width.min(self.height);
        (shorter * 0.22)
            .clamp(66.0 * scale, 164.0 * scale)
            .min(shorter * 0.44)
    }

    /// Clockwise arc length from the first straight segment, in top-left coordinates.
    pub(super) fn point(self, distance: f64) -> (f64, f64) {
        let Self {
            width,
            height,
            radius,
        } = self;
        let mut remaining = distance.rem_euclid(self.length());
        let arc = FRAC_PI_2 * radius;
        let horizontal = width - 2.0 * radius;
        let vertical = height - 2.0 * radius;
        let segments = [
            horizontal, arc, vertical, arc, horizontal, arc, vertical, arc,
        ];
        for (index, length) in segments.into_iter().enumerate() {
            if remaining >= length {
                remaining -= length;
                continue;
            }
            let curve = |x, y, start| {
                let angle: f64 = start + remaining / radius;
                (x + radius * angle.cos(), y + radius * angle.sin())
            };
            return match index {
                0 => (radius + remaining, 0.0),
                1 => curve(width - radius, radius, -FRAC_PI_2),
                2 => (width, radius + remaining),
                3 => curve(width - radius, height - radius, 0.0),
                4 => (width - radius - remaining, height),
                5 => curve(radius, height - radius, FRAC_PI_2),
                6 => (0.0, height - radius - remaining),
                _ => curve(radius, radius, PI),
            };
        }
        (radius, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_at_constant_distance_along_straights_and_wraps_at_the_corner() {
        let track = Track::new(120.0, 80.0, 10.0);
        assert_eq!(track.point(0.0), (10.0, 0.0));
        assert_eq!(track.point(45.0), (55.0, 0.0));
        let right = track.point(100.0 + FRAC_PI_2 * 10.0 + 20.0);
        assert!((right.0 - 120.0).abs() < 0.0001 && (right.1 - 30.0).abs() < 0.0001);
        assert_eq!(track.point(track.length()), (10.0, 0.0));
        let last = track.point(track.length() - 0.01);
        assert!((last.0 - 10.0).abs().hypot(last.1) < 0.011);
        assert_eq!(Track::new(120.0, 80.0, 0.0).point(200.0), (120.0, 80.0));
    }
}
