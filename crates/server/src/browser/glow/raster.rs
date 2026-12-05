//! Premultiplied BGRA for the Windows layered window.

use super::style::{BORDER, CURTAIN, HALO, INWARD_STOPS, curtain_depth};

const SAMPLES_PER_PIXEL: f32 = 4.0;

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(super) struct Region {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

pub(super) struct Frame {
    size: (u32, u32),
    half_sides: (f32, f32),
    radius: f32,
    band: u32,
    colors: Vec<[u8; 4]>,
}

impl Frame {
    pub(super) fn new(width: u32, height: u32, margin: u32, dpi: u32, maximized: bool) -> Self {
        let scale = f64::from(dpi.clamp(96, 384)) / 96.0;
        let radius = if maximized {
            0.0
        } else {
            (9.0 * scale).min(f64::from(width.min(height)) * 0.5)
        };
        let depth = curtain_depth(f64::from(width), f64::from(height), scale);
        let band = margin + (depth + radius).ceil() as u32 + 1;
        let band_samples = (band as f32 * SAMPLES_PER_PIXEL) as usize;
        let outside_samples = (margin as f32 * SAMPLES_PER_PIXEL) as usize;
        let colors = (0..=band_samples + outside_samples)
            .map(|index| {
                let distance = (index as f32 - band_samples as f32) / SAMPLES_PER_PIXEL;
                color(distance, f64::from(margin), depth, scale)
            })
            .collect();
        Self {
            size: (width + margin * 2, height + margin * 2),
            half_sides: (
                width as f32 * 0.5 - radius as f32,
                height as f32 * 0.5 - radius as f32,
            ),
            radius: radius as f32,
            band,
            colors,
        }
    }

    pub(super) fn draw(&self, pixels: &mut [u8], opacity: u8) {
        let (width, height) = self.size;
        let center = (width as f32 * 0.5, height as f32 * 0.5);
        let colors = self
            .colors
            .iter()
            .map(|color| {
                color.map(|channel| ((u16::from(channel) * u16::from(opacity) + 127) / 255) as u8)
            })
            .collect::<Vec<_>>();
        let row_width = width as usize * 4;

        // The center is transparent. Repaint only the strips and reuse the color lookup
        // for every pixel at the same distance from the window edge.
        for (y, row) in pixels.chunks_exact_mut(row_width).enumerate() {
            let dy = (y as f32 + 0.5 - center.1).abs() - self.half_sides.1;
            let mut paint = |start: u32, end: u32| {
                for x in start..end {
                    let dx = (x as f32 + 0.5 - center.0).abs() - self.half_sides.0;
                    let distance = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - self.radius
                    } else {
                        dx.max(dy) - self.radius
                    };
                    let sample =
                        ((distance + self.band as f32) * SAMPLES_PER_PIXEL).round() as usize;
                    let color = colors.get(sample).copied().unwrap_or_default();
                    let offset = x as usize * 4;
                    row[offset..offset + 4].copy_from_slice(&color);
                }
            };
            if y < self.band as usize || y >= height.saturating_sub(self.band) as usize {
                paint(0, width);
            } else {
                paint(0, width.min(self.band));
                paint(width.saturating_sub(self.band).max(self.band), width);
            }
        }
    }
}

fn color(distance: f32, margin: f64, depth: f64, scale: f64) -> [u8; 4] {
    let distance = f64::from(distance);
    if distance > 0.0 {
        let alpha = (1.0 - distance / margin).max(0.0).powi(2) * 0.25;
        return compose(HALO, alpha, HALO, 0.0);
    }
    let curtain = sample_inward(-distance / depth);
    let rim = (1.0 + distance / scale).max(0.0) * 0.38;
    compose(CURTAIN, curtain, BORDER, rim)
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

fn compose(base: [u8; 3], alpha: f64, top: [u8; 3], top_alpha: f64) -> [u8; 4] {
    let base_alpha = alpha * (1.0 - top_alpha);
    let channel = |index: usize| {
        (f64::from(base[index]) * base_alpha + f64::from(top[index]) * top_alpha).round() as u8
    };
    [
        channel(2),
        channel(1),
        channel(0),
        ((base_alpha + top_alpha) * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::glow::style::{HALF_CYCLE, STILL, breath_opacity};

    fn pixels(frame: &Frame, opacity: f64) -> Vec<u8> {
        let (width, height) = frame.size;
        let mut pixels = vec![0; (width * height * 4) as usize];
        frame.draw(&mut pixels, (opacity * 255.0).round() as u8);
        pixels
    }

    fn alpha(data: &[u8], frame: &Frame, x: usize, y: usize) -> u8 {
        let width = frame.size.0 as usize;
        data[(y * width + x) * 4 + 3]
    }

    #[test]
    fn all_edges_reach_through_chrome_and_fall_off_toward_the_center() {
        let frame = Frame::new(900, 720, 14, 96, false);
        let pixels = pixels(&frame, STILL);
        let at = |x, y| alpha(&pixels, &frame, x, y);
        assert!(
            at(464, 14 + 64) > 30,
            "light reaches through the Chrome toolbar"
        );
        assert!(at(14 + 64, 374) > 30);
        assert!(at(914 - 64, 374) > 30);
        assert!(at(464, 734 - 64) > 30);
        assert!(at(464, 14) > at(464, 14 + 64));
        assert!(at(464, 14 + 64) > at(464, 14 + 128));
        assert_eq!(at(464, 374), 0);
        assert_eq!(at(0, 0), 0);
        assert!(
            pixels
                .chunks_exact(4)
                .all(|p| p[..3].iter().all(|&value| value <= p[3]))
        );
    }

    #[test]
    fn all_four_edges_breathe_together_and_return_to_the_same_brightness() {
        let frame = Frame::new(900, 720, 14, 96, false);
        let dim = pixels(&frame, breath_opacity(0.0));
        let bright = pixels(&frame, breath_opacity(HALF_CYCLE));
        let end = pixels(&frame, breath_opacity(HALF_CYCLE * 2.0));
        for (x, y) in [(464, 78), (464, 669), (78, 374), (849, 374)] {
            assert!(alpha(&bright, &frame, x, y) > alpha(&dim, &frame, x, y) + 25);
        }
        assert_eq!(dim, end);
        assert_eq!(alpha(&bright, &frame, 464, 374), 0);
    }
}
