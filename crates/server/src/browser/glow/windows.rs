//! Windows 浏览器窗口外圈光效辅助进程。
//!
//! 由正式后端以 `--overlay-glow <browser-pid>` 启动，跟随 DWM 给出的完整窗口边界。
//! EOF 退出，默认隐藏。只跟踪该 PID 的唯一真实可见顶层窗口；找不到、被最小化、
//! 被 DWM cloak 或窗口矩形不可靠时保持隐藏，不猜测位置。

#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
const WINDOW_TICK: Duration = Duration::from_millis(80);
#[cfg(windows)]
const ANIMATION_TICK: Duration = Duration::from_millis(33);

const BASE_MARGIN: f32 = 14.0;
const MAX_SIDE: i32 = 16_384;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowFacts {
    visible: bool,
    cloaked: bool,
    minimized: bool,
    owned: bool,
    tool: bool,
    topmost: bool,
    width: i32,
    height: i32,
}

impl WindowFacts {
    fn eligible(&self) -> bool {
        self.visible
            && !self.cloaked
            && !self.minimized
            && !self.owned
            && !self.tool
            && !self.topmost
            && self.width > 0
            && self.height > 0
            && self.width <= MAX_SIDE
            && self.height <= MAX_SIDE
    }
}

/// 只有恰好一个符合条件的顶层窗口才可绘制；否则返回 `None` 保持隐藏。
fn select_target(facts: &[WindowFacts]) -> Option<usize> {
    let matches: Vec<usize> = facts
        .iter()
        .enumerate()
        .filter(|(_, facts)| facts.eligible())
        .map(|(index, _)| index)
        .collect();
    (matches.len() == 1).then(|| matches[0])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    Skip,
    After(usize),
    Top,
}

/// `above` 是目标窗口在 Z 序中紧邻其上的窗口；把光效插到它与目标之间，
/// 保持同一层级。上方若是 TOPMOST 窗口则回到非置顶层顶部，避免被动置顶。
fn placement(above: Option<usize>, above_topmost: bool, overlay: usize) -> Placement {
    match above {
        Some(window) if window == overlay => Placement::Skip,
        Some(_) if above_topmost => Placement::Top,
        Some(window) => Placement::After(window),
        None => Placement::Top,
    }
}

fn scaled(px: f32, dpi: u32) -> f32 {
    px * dpi as f32 / 96.0
}

fn glow_margin(dpi: u32) -> i32 {
    scaled(BASE_MARGIN, dpi.clamp(96, 384)).round().max(2.0) as i32
}

fn overlay_size(width: i32, height: i32, margin: i32) -> Option<(u32, u32)> {
    if width <= 0 || height <= 0 || margin < 0 {
        return None;
    }
    let total_width = i64::from(width) + 2 * i64::from(margin);
    let total_height = i64::from(height) + 2 * i64::from(margin);
    if total_width > i64::from(MAX_SIDE)
        || total_height > i64::from(MAX_SIDE)
        || total_width * total_height > MAX_PIXELS as i64
    {
        return None;
    }
    Some((total_width as u32, total_height as u32))
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::time::Instant;

    use anyhow::{Context, Result, bail, ensure};
    use windows_sys::Win32::Foundation::{
        HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
        BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
        DeleteDC, DeleteObject, DrawTextW, FW_MEDIUM, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
        OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE,
        GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetThreadDpiAwarenessContext,
        SetProcessDpiAwarenessContext,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GW_HWNDPREV,
        GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
        HTTRANSPARENT, HWND_TOP, IsIconic, IsWindowVisible, IsZoomed, MA_NOACTIVATE, MSG,
        PM_REMOVE, PeekMessageW, RegisterClassW, SPI_GETCLIENTAREAANIMATION, SW_HIDE,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
        ShowWindow, SystemParametersInfoW, TranslateMessage, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
        UnregisterClassW, UpdateLayeredWindowIndirect, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    use super::{
        ANIMATION_TICK, Placement, WINDOW_TICK, WindowFacts, glow_margin, overlay_size, placement,
        select_target,
    };
    use crate::browser::glow::CommandLine;
    use crate::browser::glow::badge;
    use crate::browser::glow::raster::{Frame, Region};
    use crate::browser::glow::style::{STILL, breath_opacity};

    pub(super) fn run(pid: u32, receiver: Receiver<CommandLine>) -> Result<()> {
        ensure!(pid != 0, "浏览器 PID 无效");
        let configured =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if configured == 0 {
            let awareness =
                unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
            ensure!(
                awareness >= DPI_AWARENESS_PER_MONITOR_AWARE,
                "无法启用按显示器 DPI 感知，拒绝绘制"
            );
        }
        let mut overlay = Overlay::create()?;
        let mut showing = false;
        let mut animation = None;
        let mut reported = false;
        loop {
            let tick = if animation.is_some() {
                ANIMATION_TICK
            } else {
                WINDOW_TICK
            };
            match receiver.recv_timeout(tick) {
                Ok(CommandLine::Show { animated }) => {
                    showing = true;
                    let mut enabled = 1_i32;
                    unsafe {
                        SystemParametersInfoW(
                            SPI_GETCLIENTAREAANIMATION,
                            0,
                            (&mut enabled as *mut i32).cast(),
                            0,
                        )
                    };
                    animation = (animated && enabled != 0).then(Instant::now);
                }
                Ok(CommandLine::Hide) => {
                    showing = false;
                    animation = None;
                }
                Ok(CommandLine::Quit) => break,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            overlay.tick(
                pid,
                showing,
                animation.map(|start| start.elapsed().as_secs_f64()),
            )?;
            if overlay.shown != reported {
                reported = overlay.shown;
                super::super::report_visibility(reported)?;
            }
        }
        Ok(())
    }

    struct Target {
        hwnd: HWND,
        bounds: RECT,
    }

    struct Candidate {
        facts: WindowFacts,
        hwnd: HWND,
        bounds: Option<RECT>,
    }

    struct EnumState {
        pid: u32,
        candidates: Vec<Candidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        let state = unsafe { &mut *(lparam as *mut EnumState) };
        let mut pid = 0_u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != state.pid {
            return 1;
        }
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let owned = !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null();
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let tool = ex_style & WS_EX_TOOLWINDOW != 0;
        let topmost = ex_style & WS_EX_TOPMOST != 0;
        let mut cloaked = 0_u32;
        let cloaked_result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                &mut cloaked as *mut u32 as *mut c_void,
                size_of::<u32>() as u32,
            )
        };
        let cloaked = cloaked_result < 0 || cloaked != 0;
        let mut bounds: RECT = unsafe { std::mem::zeroed() };
        // DWM 扩展边框包含可见标题栏并排除不可见的缩放边框；失败按不可靠处理。
        let bounds_result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                &mut bounds as *mut RECT as *mut c_void,
                size_of::<RECT>() as u32,
            )
        };
        let bounds_ok = bounds_result >= 0;
        let (width, height) = if bounds_ok {
            (bounds.right - bounds.left, bounds.bottom - bounds.top)
        } else {
            (0, 0)
        };
        state.candidates.push(Candidate {
            facts: WindowFacts {
                visible,
                cloaked,
                minimized,
                owned,
                tool,
                topmost,
                width,
                height,
            },
            hwnd,
            bounds: bounds_ok.then_some(bounds),
        });
        1
    }

    fn unique_target(pid: u32) -> Result<Option<Target>> {
        let mut state = EnumState {
            pid,
            candidates: Vec::new(),
        };
        let enumerated =
            unsafe { EnumWindows(Some(enum_proc), &mut state as *mut EnumState as LPARAM) };
        ensure!(enumerated != 0, "无法枚举浏览器窗口");
        let facts: Vec<WindowFacts> = state.candidates.iter().map(|item| item.facts).collect();
        let Some(index) = select_target(&facts) else {
            return Ok(None);
        };
        let candidate = &state.candidates[index];
        let Some(bounds) = candidate.bounds else {
            return Ok(None);
        };
        Ok(Some(Target {
            hwnd: candidate.hwnd,
            bounds,
        }))
    }

    fn dpi_for(hwnd: HWND) -> u32 {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 { 96 } else { dpi }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct Overlay {
        hwnd: HWND,
        class: Vec<u16>,
        instance: HINSTANCE,
        surface: Option<Surface>,
        frame: Option<((u32, u32, u32, bool), Frame)>,
        badge: Option<StatusBadge>,
        opacity: u8,
        position: Option<(i32, i32)>,
        shown: bool,
    }

    impl Overlay {
        fn create() -> Result<Self> {
            let class = wide("WordTTSEdgeGlow");
            let title = wide("WordTTS Edge Glow");
            let instance = unsafe { GetModuleHandleW(ptr::null()) };
            ensure!(!instance.is_null(), "无法获取模块句柄");
            let window_class = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            ensure!(
                unsafe { RegisterClassW(&window_class) } != 0,
                "无法注册光效窗口类"
            );
            // 分层 + 命中透明保证鼠标穿透；NOACTIVATE/TOOLWINDOW 不抢焦点、不进任务栏。
            let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    instance,
                    ptr::null(),
                )
            };
            if hwnd.is_null() {
                unsafe { UnregisterClassW(class.as_ptr(), instance) };
                bail!("无法创建光效窗口");
            }
            Ok(Self {
                hwnd,
                class,
                instance,
                surface: None,
                frame: None,
                badge: None,
                opacity: 0,
                position: None,
                shown: false,
            })
        }

        fn tick(&mut self, pid: u32, want_show: bool, elapsed: Option<f64>) -> Result<()> {
            self.pump();
            if !want_show {
                self.hide();
                return Ok(());
            }
            let Some(target) = unique_target(pid)? else {
                self.hide();
                return Ok(());
            };
            let dpi = dpi_for(target.hwnd);
            let width = target.bounds.right - target.bounds.left;
            let height = target.bounds.bottom - target.bounds.top;
            let margin = glow_margin(dpi);
            let Some((total_width, total_height)) = overlay_size(width, height, margin) else {
                self.hide();
                return Ok(());
            };
            let maximized = unsafe { IsZoomed(target.hwnd) } != 0;
            let key = (width as u32, height as u32, dpi, maximized);
            let rebuild = self.frame.as_ref().is_none_or(|(cached, _)| *cached != key);
            if rebuild {
                self.frame = Some((
                    key,
                    Frame::new(width as u32, height as u32, margin as u32, dpi, maximized),
                ));
                self.badge = StatusBadge::render(total_width, total_height, margin as u32, dpi)?;
                if self.surface.as_ref().is_none_or(|surface| {
                    surface.width != total_width || surface.height != total_height
                }) {
                    self.surface = Some(Surface::new(total_width, total_height)?);
                }
            }
            let (_, frame) = self.frame.as_ref().context("缺少窗口光幕几何信息")?;
            let opacity = (elapsed.map_or(STILL, breath_opacity) * 255.0).round() as u8;
            let changed = rebuild || self.opacity != opacity;
            let surface = self.surface.as_mut().context("光效表面未建立")?;
            if changed {
                let pixels = surface.pixels();
                if rebuild {
                    pixels.fill(0);
                }
                frame.draw(pixels, opacity);
                if let Some(badge) = &self.badge {
                    badge.paint(pixels, total_width);
                }
                self.opacity = opacity;
            }
            let position = (target.bounds.left - margin, target.bounds.top - margin);
            if changed || self.position != Some(position) {
                self.update(position, self.surface.as_ref().context("光效表面未建立")?)?;
                self.position = Some(position);
            }
            if !self.shown {
                unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                self.shown = true;
            }
            if !self.ensure_z(target.hwnd) {
                self.hide();
            }
            Ok(())
        }

        fn hide(&mut self) {
            if self.shown {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.shown = false;
            }
        }

        fn ensure_z(&mut self, target: HWND) -> bool {
            let above = unsafe { GetWindow(target, GW_HWNDPREV) };
            let above_topmost = !above.is_null()
                && unsafe { GetWindowLongPtrW(above, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
            let above_id = (!above.is_null()).then_some(above as usize);
            let insert_after: HWND = match placement(above_id, above_topmost, self.hwnd as usize) {
                Placement::Skip => return true,
                Placement::Top => HWND_TOP,
                Placement::After(window) => window as HWND,
            };
            let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;
            unsafe { SetWindowPos(self.hwnd, insert_after, 0, 0, 0, 0, flags) != 0 }
        }

        fn update(&self, position: (i32, i32), surface: &Surface) -> Result<()> {
            let dst = POINT {
                x: position.0,
                y: position.1,
            };
            let size = SIZE {
                cx: surface.width as i32,
                cy: surface.height as i32,
            };
            let source = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                pptDst: &dst,
                psize: &size,
                hdcSrc: surface.dc,
                pptSrc: &source,
                pblend: &blend,
                dwFlags: ULW_ALPHA,
                ..Default::default()
            };
            // 预乘 BGRA 由 ULW_ALPHA 直接合成；从不调用 SetForegroundWindow。
            ensure!(
                unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) } != 0,
                "无法更新光效窗口"
            );
            Ok(())
        }

        fn pump(&mut self) {
            let mut message: MSG = unsafe { std::mem::zeroed() };
            while unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            unsafe {
                if !self.hwnd.is_null() {
                    DestroyWindow(self.hwnd);
                }
                if !self.instance.is_null() {
                    UnregisterClassW(self.class.as_ptr(), self.instance);
                }
            }
        }
    }

    struct StatusBadge {
        bounds: Region,
        width: u32,
        pixels: Vec<u8>,
    }

    impl StatusBadge {
        fn render(
            window_width: u32,
            window_height: u32,
            margin: u32,
            dpi: u32,
        ) -> Result<Option<Self>> {
            let scale = f64::from(dpi.clamp(96, 384)) / 96.0;
            let width = (badge::WIDTH * scale).round() as u32;
            let height = (badge::HEIGHT * scale).round() as u32;
            let inset = (badge::BOTTOM * scale).round() as u32 + margin;
            if window_width < width + margin * 2
                || window_height < (132.0 * scale).ceil() as u32 + margin * 2
            {
                return Ok(None);
            }
            let left = (window_width - width) / 2;
            let bottom = window_height - inset;
            let mut mask = Surface::new(width, height)?;
            render_label(&mut mask, scale)?;
            let mut pixels = vec![0; mask.pixels().len()];
            let radius = f64::from(height) * 0.5;
            for (index, (mask_pixel, pixel)) in mask
                .pixels()
                .chunks_exact(4)
                .zip(pixels.chunks_exact_mut(4))
                .enumerate()
            {
                let x = (index % width as usize) as f64 + 0.5;
                let y = (index / width as usize) as f64 + 0.5;
                let dx = ((x - f64::from(width) * 0.5).abs() - (f64::from(width) * 0.5 - radius))
                    .max(0.0);
                let distance = dx.hypot(y - radius) - radius;
                let coverage = (0.5 - distance).clamp(0.0, 1.0);
                let outline = coverage - (0.5 - distance - scale).clamp(0.0, 1.0);
                let dot =
                    (0.5 + 3.5 * scale - (x - 18.5 * scale).hypot(y - radius)).clamp(0.0, 1.0);
                let glyph = f64::from(mask_pixel[0]) / 255.0;
                tint(pixel, badge::BACKGROUND, coverage * 0.96);
                tint(pixel, badge::OUTLINE, outline * 0.42);
                tint(pixel, badge::SIGNAL, dot);
                tint(pixel, badge::TEXT, glyph);
            }
            Ok(Some(Self {
                bounds: Region {
                    left,
                    top: bottom - height,
                    right: left + width,
                    bottom,
                },
                width,
                pixels,
            }))
        }

        fn paint(&self, destination: &mut [u8], window_width: u32) {
            let bounds = self.bounds;
            for y in bounds.top..bounds.bottom {
                for x in bounds.left..bounds.right {
                    let offset = ((y as usize - bounds.top as usize) * self.width as usize
                        + x as usize
                        - bounds.left as usize)
                        * 4;
                    let index = (y as usize * window_width as usize + x as usize) * 4;
                    let source = &self.pixels[offset..offset + 4];
                    let remaining = u16::from(255 - source[3]);
                    for (dst, &src) in destination[index..index + 4].iter_mut().zip(source) {
                        *dst = src + ((u16::from(*dst) * remaining + 127) / 255) as u8;
                    }
                }
            }
        }
    }

    fn tint(pixel: &mut [u8], rgb: [u8; 3], alpha: f64) {
        for (channel, color) in pixel.iter_mut().zip([rgb[2], rgb[1], rgb[0], 255]) {
            *channel =
                (f64::from(*channel) * (1.0 - alpha) + f64::from(color) * alpha).round() as u8;
        }
    }

    fn render_label(mask: &mut Surface, scale: f64) -> Result<()> {
        mask.pixels().fill(0);
        let family = wide("Microsoft YaHei UI");
        let label = wide(badge::LABEL);
        let font = unsafe {
            CreateFontW(
                -(badge::FONT_SIZE * scale).round() as i32,
                0,
                0,
                0,
                FW_MEDIUM as i32,
                0,
                0,
                0,
                u32::from(DEFAULT_CHARSET),
                u32::from(OUT_DEFAULT_PRECIS),
                u32::from(CLIP_DEFAULT_PRECIS),
                u32::from(ANTIALIASED_QUALITY),
                u32::from(DEFAULT_PITCH),
                family.as_ptr(),
            )
        };
        ensure!(!font.is_null(), "无法创建控制状态字体");
        let mut bounds = RECT {
            left: (31.0 * scale).round() as i32,
            top: 0,
            right: mask.width as i32,
            bottom: mask.height as i32,
        };
        unsafe {
            let previous = SelectObject(mask.dc, font);
            SetBkMode(mask.dc, TRANSPARENT as i32);
            SetTextColor(mask.dc, 0x00ff_ffff);
            let height = DrawTextW(
                mask.dc,
                label.as_ptr(),
                -1,
                &mut bounds,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
            GdiFlush();
            SelectObject(mask.dc, previous);
            DeleteObject(font);
            ensure!(height > 0, "无法绘制控制状态文字");
        }
        Ok(())
    }

    struct Surface {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        bits: *mut u8,
        width: u32,
        height: u32,
    }

    impl Surface {
        fn new(width: u32, height: u32) -> Result<Self> {
            let screen = unsafe { GetDC(ptr::null_mut()) };
            ensure!(!screen.is_null(), "无法获取屏幕画布");
            let dc = unsafe { CreateCompatibleDC(screen) };
            unsafe { ReleaseDC(ptr::null_mut(), screen) };
            ensure!(!dc.is_null(), "无法创建光效画布");
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: width * height * 4,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                ..unsafe { std::mem::zeroed() }
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = unsafe {
                CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0)
            };
            if bitmap.is_null() || bits.is_null() {
                unsafe {
                    if !bitmap.is_null() {
                        DeleteObject(bitmap);
                    }
                    DeleteDC(dc);
                }
                bail!("无法创建光效位图");
            }
            let previous = unsafe { SelectObject(dc, bitmap) };
            Ok(Self {
                dc,
                bitmap,
                previous,
                bits: bits as *mut u8,
                width,
                height,
            })
        }

        fn pixels(&mut self) -> &mut [u8] {
            let bytes = self.width as usize * self.height as usize * 4;
            unsafe { std::slice::from_raw_parts_mut(self.bits, bytes) }
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }
}

#[cfg(windows)]
pub fn run(pid: u32) -> anyhow::Result<()> {
    platform::run(pid, super::read_commands())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(width: i32, height: i32) -> WindowFacts {
        WindowFacts {
            visible: true,
            cloaked: false,
            minimized: false,
            owned: false,
            tool: false,
            topmost: false,
            width,
            height,
        }
    }

    #[test]
    fn selects_only_a_unique_real_window() {
        assert_eq!(select_target(&[]), None);
        assert_eq!(select_target(&[facts(800, 600)]), Some(0));
        assert_eq!(
            select_target(&[facts(800, 600), facts(640, 480)]),
            None,
            "多个可见窗口时不猜测"
        );

        let mut hidden = facts(800, 600);
        hidden.visible = false;
        let mut cloaked = facts(800, 600);
        cloaked.cloaked = true;
        let mut minimized = facts(800, 600);
        minimized.minimized = true;
        let mut owned = facts(800, 600);
        owned.owned = true;
        let mut tool = facts(800, 600);
        tool.tool = true;
        let mut topmost = facts(800, 600);
        topmost.topmost = true;
        assert_eq!(
            select_target(&[hidden, cloaked, minimized, owned, tool, topmost]),
            None
        );
        assert_eq!(select_target(&[facts(0, 600)]), None);
        assert_eq!(select_target(&[facts(800, MAX_SIDE + 1)]), None);
        assert_eq!(
            select_target(&[facts(800, 600), facts(0, 0)]),
            Some(0),
            "无效窗口不参与唯一性判断"
        );
    }

    #[test]
    fn places_overlay_above_target_within_the_same_band() {
        assert_eq!(placement(None, false, 7), Placement::Top);
        assert_eq!(placement(Some(7), false, 7), Placement::Skip);
        assert_eq!(placement(Some(9), false, 7), Placement::After(9));
        assert_eq!(
            placement(Some(9), true, 7),
            Placement::Top,
            "上方窗口置顶时回到非置顶层顶部，保持本窗口非置顶"
        );
    }

    #[test]
    fn overlay_size_stays_within_limits() {
        assert_eq!(overlay_size(800, 600, 14), Some((828, 628)));
        assert_eq!(overlay_size(0, 600, 14), None);
        assert_eq!(overlay_size(800, 600, MAX_SIDE), None);
        assert_eq!(overlay_size(MAX_SIDE, MAX_SIDE, 14), None);
    }

    #[test]
    fn margin_scales_with_dpi_and_is_clamped() {
        assert_eq!(glow_margin(96), 14);
        assert_eq!(glow_margin(144), 21);
        assert_eq!(glow_margin(192), 28);
        assert_eq!(glow_margin(48), 14);
        assert_eq!(glow_margin(960), 56);
    }
}
