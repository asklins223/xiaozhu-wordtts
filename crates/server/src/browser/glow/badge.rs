pub(super) const LABEL: &str = "WordTTS 正在控制";
pub(super) const WIDTH: f64 = 162.0;
pub(super) const HEIGHT: f64 = 36.0;
pub(super) const BOTTOM: f64 = 18.0;
pub(super) const FONT_SIZE: f64 = 13.0;
pub(super) const BACKGROUND: [u8; 3] = [17, 27, 46];
pub(super) const OUTLINE: [u8; 3] = [149, 198, 255];
pub(super) const TEXT: [u8; 3] = [244, 249, 255];
pub(super) const SIGNAL: [u8; 3] = [105, 225, 255];

#[cfg(target_os = "macos")]
pub(super) mod macos;
