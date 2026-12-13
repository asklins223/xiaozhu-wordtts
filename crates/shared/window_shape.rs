use gpui::{Pixels, Window, WindowBackgroundAppearance, px};

const CORNER_RADIUS: f32 = 16.;

/// Windows 的圆角由应用内容绘制：合成表面逐像素透明，圆角外保持透明，
/// 边缘由渲染器抗锯齿。最大化与全屏时恢复直角，其它平台交给系统窗口管理。
pub(crate) fn corner_radius(window: &Window) -> Pixels {
    if cfg!(target_os = "windows") && !window.is_maximized() && !window.is_fullscreen() {
        px(CORNER_RADIUS)
    } else {
        px(0.)
    }
}

/// Windows 使用逐像素透明的合成表面；其它平台保持不透明窗口。
pub(crate) fn window_background() -> WindowBackgroundAppearance {
    if cfg!(target_os = "windows") {
        WindowBackgroundAppearance::Transparent
    } else {
        WindowBackgroundAppearance::Opaque
    }
}
