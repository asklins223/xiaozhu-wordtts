//! Shared geometry and colors for the soft, synchronized window curtain.

pub(super) const BORDER: [u8; 3] = [119, 153, 248];
pub(super) const HALO: [u8; 3] = [132, 168, 255];
pub(super) const CURTAIN: [u8; 3] = [107, 147, 250];
pub(super) const DIM: f64 = 0.37;
pub(super) const BRIGHT: f64 = 0.96;
pub(super) const STILL: f64 = 0.68;
pub(super) const HALF_CYCLE: f64 = 2.4;
pub(super) const INWARD_STOPS: [(f64, f64); 6] = [
    (0.0, 0.50),
    (0.12, 0.41),
    (0.33, 0.27),
    (0.55, 0.13),
    (0.79, 0.035),
    (1.0, 0.0),
];

pub(super) fn curtain_depth(width: f64, height: f64, scale: f64) -> f64 {
    let shorter = width.min(height);
    (shorter * 0.22)
        .clamp(66.0 * scale, 164.0 * scale)
        .min(shorter * 0.44)
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn breath_opacity(elapsed: f64) -> f64 {
    let blend = 0.5 * (1.0 - (elapsed * std::f64::consts::PI / HALF_CYCLE).cos());
    DIM + blend * (BRIGHT - DIM)
}
