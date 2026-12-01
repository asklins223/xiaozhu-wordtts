//! Windows 浏览器窗口外圈光效辅助进程。
//!
//! 由正式后端以 `--overlay-glow <browser-pid>` 启动：stdin 接收 show/hide/quit，
//! EOF 退出，默认隐藏。只跟踪该 PID 的唯一真实可见顶层窗口；找不到、被最小化、
//! 被 DWM cloak 或窗口矩形不可靠时保持隐藏，不猜测位置。
//!
//! 接入需要 windows-sys 0.61 的 features：Win32_Foundation、Win32_Graphics_Dwm、
//! Win32_Graphics_Gdi、Win32_UI_HiDpi、Win32_UI_WindowsAndMessaging、
//! Win32_System_LibraryLoader。窗口为分层、点击穿透、不激活、非置顶。
//! 本文件不改 Cargo 或主程序；接入方需补上述 features，并在创建任何窗口前调用
//! `run`（设置按显示器 DPI 感知），stdin 由调用方以管道提供。

#[cfg(windows)]
use std::time::Duration;

/// 位置与绘制复查间隔。
#[cfg(windows)]
const TICK: Duration = Duration::from_millis(80);

const BASE_MARGIN: f32 = 14.0;
const BASE_LINE: f32 = 1.5;
const BASE_RADIUS: f32 = 9.0;
const LINE_ALPHA: f32 = 150.0;
const GLOW_ALPHA: f32 = 70.0;
const GLOW_COLOR: [u8; 3] = [64, 156, 255];
const MAX_SIDE: i32 = 16_384;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Show,
    Hide,
    Quit,
    Ignore,
}

fn parse_command(line: &str) -> Command {
    match line.trim() {
        "show" => Command::Show,
        "hide" => Command::Hide,
        "quit" => Command::Quit,
        _ => Command::Ignore,
    }
}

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

/// 生成预乘 BGRA 的柔边光环：窗口外侧渐隐，内侧保留一条细亮线盖住边框和标题栏。
fn build_glow(width: u32, height: u32, margin: u32, dpi: u32) -> Vec<u8> {
    let margin_f = margin as f32;
    let window_width = width as f32;
    let window_height = height as f32;
    let line = scaled(BASE_LINE, dpi.clamp(96, 384)).max(1.0);
    let radius =
        scaled(BASE_RADIUS, dpi.clamp(96, 384)).clamp(0.0, window_width.min(window_height) * 0.5);
    let total_width = (width + margin * 2) as usize;
    let total_height = (height + margin * 2) as usize;
    let mut pixels = vec![0_u8; total_width * total_height * 4];
    let center_x = margin_f + window_width / 2.0;
    let center_y = margin_f + window_height / 2.0;
    let half_width = (window_width / 2.0 - radius).max(0.0);
    let half_height = (window_height / 2.0 - radius).max(0.0);
    for y in 0..total_height {
        let py = y as f32 + 0.5;
        for x in 0..total_width {
            let px = x as f32 + 0.5;
            let qx = (px - center_x).abs() - half_width;
            let qy = (py - center_y).abs() - half_height;
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let alpha = if outside <= 0.0 {
                let inside = -outside;
                if inside <= line {
                    LINE_ALPHA * (1.0 - inside / line)
                } else {
                    0.0
                }
            } else if outside < margin_f {
                let fade = 1.0 - outside / margin_f;
                GLOW_ALPHA * fade * fade
            } else {
                0.0
            };
            if alpha <= 0.5 {
                continue;
            }
            let alpha = alpha.min(255.0) as u8;
            let offset = (y * total_width + x) * 4;
            pixels[offset] = premultiply(GLOW_COLOR[2], alpha);
            pixels[offset + 1] = premultiply(GLOW_COLOR[1], alpha);
            pixels[offset + 2] = premultiply(GLOW_COLOR[0], alpha);
            pixels[offset + 3] = alpha;
        }
    }
    pixels
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    (u16::from(channel) * u16::from(alpha) / 255) as u8
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};

    use anyhow::{Context, Result, bail, ensure};
    use windows_sys::Win32::Foundation::{
        HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        HBITMAP, HDC, HGDIOBJ, ReleaseDC, SelectObject,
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
        HTTRANSPARENT, HWND_TOP, IsIconic, IsWindowVisible, MA_NOACTIVATE, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
        UnregisterClassW, UpdateLayeredWindow, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };

    use super::{
        Command, Placement, TICK, WindowFacts, build_glow, glow_margin, overlay_size, placement,
        select_target,
    };

    pub(super) fn run(pid: u32, receiver: Receiver<Command>) -> Result<()> {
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
        let mut shown = false;
        let mut reported = false;
        loop {
            match receiver.recv_timeout(TICK) {
                Ok(Command::Show) => shown = true,
                Ok(Command::Hide) => shown = false,
                Ok(Command::Quit) => break,
                Ok(Command::Ignore) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            overlay.tick(pid, shown)?;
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
        pixels_key: Option<(u32, u32, u32)>,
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
                pixels_key: None,
                position: None,
                shown: false,
            })
        }

        fn tick(&mut self, pid: u32, want_show: bool) -> Result<()> {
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
            let pixels_key = (width as u32, height as u32, dpi);
            if self.pixels_key != Some(pixels_key) {
                let glow = build_glow(width as u32, height as u32, margin as u32, dpi);
                let surface = match self.surface.as_mut() {
                    Some(surface)
                        if surface.width == total_width && surface.height == total_height =>
                    {
                        surface
                    }
                    _ => {
                        self.surface = Some(Surface::new(total_width, total_height)?);
                        self.surface.as_mut().unwrap()
                    }
                };
                surface.fill(&glow)?;
                self.pixels_key = Some(pixels_key);
                self.position = None;
            }
            let position = (target.bounds.left - margin, target.bounds.top - margin);
            if self.position != Some(position) {
                let surface = self.surface.as_ref().context("光效表面未建立")?;
                self.update(position, total_width, total_height, surface)?;
                self.position = Some(position);
            }
            if !self.ensure_z(target.hwnd) {
                self.hide();
                return Ok(());
            }
            if !self.shown {
                unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                self.shown = true;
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

        fn update(
            &self,
            position: (i32, i32),
            width: u32,
            height: u32,
            surface: &Surface,
        ) -> Result<()> {
            let screen = unsafe { GetDC(ptr::null_mut()) };
            ensure!(!screen.is_null(), "无法获取屏幕画布");
            let dst = POINT {
                x: position.0,
                y: position.1,
            };
            let size = SIZE {
                cx: width as i32,
                cy: height as i32,
            };
            let source = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let updated = unsafe {
                UpdateLayeredWindow(
                    self.hwnd, screen, &dst, &size, surface.dc, &source, 0, &blend, ULW_ALPHA,
                )
            };
            unsafe { ReleaseDC(ptr::null_mut(), screen) };
            // 预乘 BGRA 由 ULW_ALPHA 直接合成；从不调用 SetForegroundWindow。
            ensure!(updated != 0, "无法更新光效窗口");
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

        fn fill(&mut self, data: &[u8]) -> Result<()> {
            ensure!(
                data.len() == (self.width as usize) * (self.height as usize) * 4,
                "光效像素尺寸不一致"
            );
            unsafe { ptr::copy_nonoverlapping(data.as_ptr(), self.bits, data.len()) };
            Ok(())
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
    use std::io::BufRead;
    use std::sync::mpsc;
    use std::thread;

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let command = parse_command(&line);
            let quit = command == Command::Quit;
            if sender.send(command).is_err() || quit {
                return;
            }
        }
        let _ = sender.send(Command::Quit);
    });
    platform::run(pid, receiver)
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

    fn pixel(glow: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let offset = (y * width + x) * 4;
        [
            glow[offset],
            glow[offset + 1],
            glow[offset + 2],
            glow[offset + 3],
        ]
    }

    #[test]
    fn parses_show_hide_quit_and_ignores_unknown() {
        assert_eq!(parse_command("show"), Command::Show);
        assert_eq!(parse_command(" hide\r"), Command::Hide);
        assert_eq!(parse_command("quit\n"), Command::Quit);
        assert_eq!(parse_command(""), Command::Ignore);
        assert_eq!(parse_command("SHOW"), Command::Ignore, "协议只认小写");
        assert_eq!(parse_command("show now"), Command::Ignore);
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

    #[test]
    fn glow_is_transparent_inside_and_fades_outside() {
        let (width, height, margin) = (100_u32, 60_u32, 14_u32);
        let glow = build_glow(width, height, margin, 96);
        let total_width = (width + margin * 2) as usize;
        let total_height = (height + margin * 2) as usize;
        assert_eq!(glow.len(), total_width * total_height * 4);

        let center = pixel(
            &glow,
            total_width,
            (margin + width / 2) as usize,
            (margin + height / 2) as usize,
        );
        assert_eq!(center[3], 0, "窗口内部保持透明");
        assert_eq!(pixel(&glow, total_width, 0, 0)[3], 0, "外缘完全渐隐");

        let edge = pixel(
            &glow,
            total_width,
            margin as usize,
            (margin + height / 2) as usize,
        );
        assert!(edge[3] > 60, "边框细线可见: {}", edge[3]);
        let near = pixel(
            &glow,
            total_width,
            (margin - 1) as usize,
            (margin + height / 2) as usize,
        );
        let far = pixel(&glow, total_width, 1, (margin + height / 2) as usize);
        assert!(near[3] >= far[3], "外侧光晕向外渐隐");
        assert!(
            glow.chunks_exact(4)
                .all(|pixel| pixel[0] <= pixel[3] && pixel[1] <= pixel[3] && pixel[2] <= pixel[3]),
            "BGRA 通道保持预乘"
        );
    }
}
