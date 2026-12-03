//! Premultiplied BGRA for the Windows layered window. Only the edge band and the
//! previous/current highlight bounds need painting once the window is aligned.

use super::track::{BORDER, CURTAIN, HALO, HIGHLIGHT, INWARD_STOPS, SPEED, Track};

type Point = (f32, f32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Region {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Region {
    pub(super) fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

pub(super) struct Frame {
    track: Track,
    scale: f32,
    margin: u32,
    size: (u32, u32),
    light_radius: f32,
    edge_band: u32,
    inner_alpha: Vec<f32>,
}

impl Frame {
    pub(super) fn new(width: u32, height: u32, margin: u32, dpi: u32, maximized: bool) -> Self {
        let scale = f64::from(dpi.clamp(96, 384)) / 96.0;
        let corner = if maximized { 0.0 } else { 9.0 * scale };
        let track = Track::new(f64::from(width), f64::from(height), corner);
        let depth = track.curtain_depth(scale);
        let inner_alpha = (0..=(depth * 4.0).ceil() as u32)
            .map(|index| sample_inward(f64::from(index) / (depth * 4.0)) as f32)
            .collect();
        Self {
            track,
            scale: scale as f32,
            margin,
            size: (width + margin * 2, height + margin * 2),
            light_radius: track.light_radius(scale) as f32,
            edge_band: margin + (depth + track.radius).ceil() as u32 + 1,
            inner_alpha,
        }
    }

    pub(super) fn light(&self, elapsed_seconds: f64) -> Point {
        let (x, y) = self
            .track
            .point(elapsed_seconds * SPEED * f64::from(self.scale));
        (x as f32 + self.margin as f32, y as f32 + self.margin as f32)
    }

    pub(super) fn full_region(&self) -> Region {
        Region {
            left: 0,
            top: 0,
            right: self.size.0,
            bottom: self.size.1,
        }
    }

    pub(super) fn dirty(&self, previous: Option<Point>, next: Option<Point>) -> Option<Region> {
        if previous == next {
            return None;
        }
        [previous, next]
            .into_iter()
            .flatten()
            .map(|(x, y)| {
                let radius = self.light_radius;
                Region {
                    left: (x - radius).floor().max(0.0) as u32,
                    top: (y - radius).floor().max(0.0) as u32,
                    right: ((x + radius).ceil() as u32).min(self.size.0),
                    bottom: ((y + radius).ceil() as u32).min(self.size.1),
                }
            })
            .reduce(Region::union)
    }

    pub(super) fn draw(&self, pixels: &mut [u8], area: Region, light: Option<Point>) {
        let (width, height) = self.size;
        let band = self.edge_band;
        let center = (width as f32 * 0.5, height as f32 * 0.5);
        let radius = self.track.radius as f32;
        let half = (
            self.track.width as f32 * 0.5 - radius,
            self.track.height as f32 * 0.5 - radius,
        );
        let light_radius_squared = self.light_radius * self.light_radius;
        for y in area.top..area.bottom {
            let py = y as f32 + 0.5;
            let dy = (py - center.1).abs() - half.1;
            let y_squared = light.map_or(0.0, |(_, sy)| (py - sy).powi(2));
            let mut paint = |start: u32, end: u32| {
                for x in start..end {
                    let px = x as f32 + 0.5;
                    let dx = (px - center.0).abs() - half.0;
                    let distance = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - radius
                    } else {
                        dx.max(dy) - radius
                    };
                    let spot = light.map_or(0.0, |(sx, _)| {
                        let remaining =
                            1.0 - ((px - sx).powi(2) + y_squared) / light_radius_squared;
                        remaining.max(0.0).powi(2)
                    });
                    let index = (y as usize * width as usize + x as usize) * 4;
                    pixels[index..index + 4].copy_from_slice(&self.color(distance, spot));
                }
            };
            if y < band || y >= height.saturating_sub(band) {
                paint(area.left, area.right);
            } else {
                paint(area.left, area.right.min(band));
                paint(
                    area.left.max(width.saturating_sub(band).max(band)),
                    area.right,
                );
            }
        }
    }

    fn color(&self, distance: f32, highlight: f32) -> [u8; 4] {
        if distance > 0.0 {
            let halo = (1.0 - distance / self.margin as f32).max(0.0).powi(2);
            return composite(HALO, halo * 0.31, HIGHLIGHT, halo * highlight * 0.22);
        }
        let depth = -distance;
        let curtain = self
            .inner_alpha
            .get((depth * 4.0) as usize)
            .copied()
            .unwrap_or_default();
        let rim = (1.0 - depth / (1.45 * self.scale)).max(0.0) * 0.50;
        if rim > 0.0 {
            composite(
                BORDER,
                curtain + rim * (1.0 - curtain),
                HIGHLIGHT,
                curtain * highlight * 0.96,
            )
        } else {
            composite(CURTAIN, curtain, HIGHLIGHT, curtain * highlight * 0.96)
        }
    }
}

fn sample_inward(depth: f64) -> f64 {
    INWARD_STOPS
        .windows(2)
        .find_map(|range| {
            let [(start, first), (end, last)] = [range[0], range[1]];
            (depth <= end).then(|| first + (last - first) * (depth - start) / (end - start))
        })
        .unwrap_or_default()
}

fn composite(base: [u8; 3], alpha: f32, light: [u8; 3], light_alpha: f32) -> [u8; 4] {
    let base_alpha = alpha * (1.0 - light_alpha);
    let channel = |index: usize| {
        (f32::from(base[index]) * base_alpha + f32::from(light[index]) * light_alpha).round() as u8
    };
    [
        channel(2),
        channel(1),
        channel(0),
        ((base_alpha + light_alpha) * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(data: &[u8], width: usize, x: usize, y: usize) -> &[u8] {
        &data[(y * width + x) * 4..(y * width + x + 1) * 4]
    }

    #[test]
    fn all_edges_reach_through_chrome_and_fall_off_toward_the_center() {
        let frame = Frame::new(900, 720, 14, 96, false);
        let (width, height) = frame.size;
        let mut pixels = vec![0; (width * height * 4) as usize];
        frame.draw(&mut pixels, frame.full_region(), Some(frame.light(0.0)));
        let at = |x, y| pixel(&pixels, width as usize, x, y)[3];
        assert!(
            at(464, 14 + 72) > 30,
            "light reaches through the Chrome toolbar"
        );
        assert!(at(14 + 72, 374) > 30);
        assert!(at(914 - 72, 374) > 30);
        assert!(at(464, 734 - 72) > 30);
        assert!(at(464, 14) > at(464, 14 + 72));
        assert!(at(464, 14 + 72) > at(464, 14 + 128));
        assert_eq!(at(464, 374), 0);
        assert_eq!(at(0, 0), 0);
        assert!(
            pixels
                .chunks_exact(4)
                .all(|pixel| pixel[..3].iter().all(|&value| value <= pixel[3]))
        );
    }

    #[test]
    fn updating_the_local_highlight_clears_its_previous_position() {
        let frame = Frame::new(900, 720, 14, 96, false);
        let (width, height) = frame.size;
        let mut current = vec![0; (width * height * 4) as usize];
        let mut expected = current.clone();
        let previous = Some(frame.light(1.4));
        let next = Some(frame.light(1.44));
        frame.draw(&mut current, frame.full_region(), previous);
        let dirty = frame.dirty(previous, next).unwrap();
        assert!(dirty.right - dirty.left < width && dirty.bottom - dirty.top < height);
        frame.draw(&mut current, dirty, next);
        frame.draw(&mut expected, frame.full_region(), next);
        assert_eq!(current, expected);
    }
}
