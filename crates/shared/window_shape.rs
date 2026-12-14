use gpui::{Pixels, Window, WindowBackgroundAppearance, px};

#[cfg(target_os = "windows")]
use {
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    std::ffi::c_void,
    std::mem::size_of,
    windows_sys::Win32::Foundation::HWND,
    windows_sys::Win32::Graphics::Dwm::{
        DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
    },
    windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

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

/// 窗口创建后调整系统合成行为：
/// - 关掉 gpui 给透明窗口设置的 accent 策略，它在客户区后面铺一层背景，
///   逐像素透明交给 DirectComposition 就够了；
/// - 圆角形状完全由应用内容决定，关掉 DWM 在方形窗口外框上绘制的边框与阴影。
/// Windows 10 会忽略不支持的属性。
pub(crate) fn install(window: &Window) {
    #[cfg(not(target_os = "windows"))]
    let _ = window;
    #[cfg(target_os = "windows")]
    {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = handle.hwnd.get() as HWND;
        disable_accent(hwnd);
        set_attribute(hwnd, DWMWA_NCRENDERING_POLICY, &(DWMNCRP_DISABLED as i32));
        set_attribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &(DWMWCP_DONOTROUND as i32),
        );
        set_attribute(hwnd, DWMWA_BORDER_COLOR, &DWMWA_COLOR_NONE);
    }
}

#[cfg(target_os = "windows")]
fn set_attribute(hwnd: HWND, attribute: i32, value: &impl Sized) {
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute as u32,
            value as *const _ as *const c_void,
            size_of_val(value) as u32,
        );
    }
}

#[cfg(target_os = "windows")]
fn disable_accent(hwnd: HWND) {
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        color: u32,
        animation_id: u32,
    }

    #[repr(C)]
    struct WindowCompositionAttributeData {
        attribute: u32,
        data: *mut c_void,
        size: usize,
    }

    const WCA_ACCENT_POLICY: u32 = 0x13;
    const ACCENT_DISABLED: u32 = 0;

    unsafe {
        let user32 = GetModuleHandleW(windows_sys::w!("user32.dll"));
        if user32.is_null() {
            return;
        }
        let Some(procedure) = GetProcAddress(
            user32,
            c"SetWindowCompositionAttribute".as_ptr() as *const u8,
        ) else {
            return;
        };
        let set_composition: unsafe extern "system" fn(
            HWND,
            *mut WindowCompositionAttributeData,
        ) -> i32 = std::mem::transmute(procedure);
        let mut policy = AccentPolicy {
            state: ACCENT_DISABLED,
            flags: 0,
            color: 0,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttributeData {
            attribute: WCA_ACCENT_POLICY,
            data: &mut policy as *mut AccentPolicy as *mut c_void,
            size: size_of::<AccentPolicy>(),
        };
        set_composition(hwnd, &mut data);
    }
}
