use super::*;

fn window(number: i64, owner_pid: i64, layer: i64) -> ListedWindow {
    ListedWindow {
        number,
        owner_pid,
        layer,
    }
}

fn bounds(x: f64, y: f64, width: f64, height: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
}

fn assert_frame(frame: CGRect, x: f64, y: f64, width: f64, height: f64) {
    assert_eq!(
        (
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height
        ),
        (x, y, width, height)
    );
}

#[test]
fn commands_match_parent_protocol() {
    assert_eq!(parse_command("show"), Some(Command::Show));
    assert_eq!(parse_command(" hide\r"), Some(Command::Hide));
    assert_eq!(parse_command("quit\n"), Some(Command::Quit));
    assert_eq!(parse_command(""), None);
    assert_eq!(parse_command("  "), None);
    // 协议只认小写；未知命令保持沉默，向前兼容新命令。
    assert_eq!(parse_command("SHOW"), None);
    assert_eq!(parse_command("pause"), None);
}

#[test]
fn target_requires_exactly_one_visible_main_window() {
    let browser = 7;
    assert_eq!(
        unique_main_window(browser, &[window(1, 99, 0), window(2, browser, 0)]),
        Some(1)
    );
    // 同一 PID 两个可见主窗口：不画，避免画错窗。
    assert_eq!(
        unique_main_window(browser, &[window(2, browser, 0), window(3, browser, 0)]),
        None
    );
    // 同进程的悬浮面板（layer 3）不算主窗口。
    assert_eq!(
        unique_main_window(browser, &[window(2, browser, 0), window(4, browser, 3)]),
        Some(0)
    );
    // 其他进程的窗口不参与。
    assert_eq!(unique_main_window(browser, &[window(5, 8, 0)]), None);
    assert_eq!(unique_main_window(browser, &[]), None);
}

#[test]
fn glow_stacks_directly_above_the_browser() {
    // 列表为 front-to-back：面板 9 紧挨在浏览器 2 前面。
    let windows = [window(9, 42, 0), window(2, 7, 0)];
    assert!(directly_above(&windows, 1, 9));
    // 中间夹了其他应用的窗口时不认为已贴紧，需要重排。
    let windows = [window(9, 42, 0), window(11, 99, 0), window(2, 7, 0)];
    assert!(!directly_above(&windows, 2, 9));
    // 浏览器在最前时没有可贴靠的前位。
    assert!(!directly_above(&[window(2, 7, 0)], 0, 9));
}

#[test]
fn main_display_conversion_uses_global_points() {
    // CG: 左上原点、y 向下；NS: 主屏左下原点、y 向上。
    assert_frame(
        frame_for_bounds(bounds(100.0, 50.0, 800.0, 600.0), 900.0),
        84.0,
        234.0,
        832.0,
        632.0,
    );
}

#[test]
fn secondary_displays_keep_global_offsets() {
    // 右侧副屏：x 超出主屏宽度，公式不变。
    assert_frame(
        frame_for_bounds(bounds(1600.0, 100.0, 600.0, 400.0), 900.0),
        1584.0,
        384.0,
        632.0,
        432.0,
    );
    // 左侧副屏：负 x。
    assert_frame(
        frame_for_bounds(bounds(-1280.0, 0.0, 1280.0, 720.0), 900.0),
        -1296.0,
        164.0,
        1312.0,
        752.0,
    );
    // 主屏上方：CG y 为负，转成 NS 的高 y。
    assert_frame(
        frame_for_bounds(bounds(0.0, -1080.0, 800.0, 1080.0), 900.0),
        -16.0,
        884.0,
        832.0,
        1112.0,
    );
    // Retina 与非 Retina 都是逻辑点：小数坐标原样保留，由 AppKit 处理缩放。
    assert_frame(
        frame_for_bounds(bounds(10.5, 20.25, 640.5, 480.25), 982.0),
        -5.5,
        465.5,
        672.5,
        512.25,
    );
}

#[test]
fn glow_colors_stay_blue() {
    // 亮蓝要求：B 明显高于 G（不是青）且明显高于 R（不是紫）。
    fn is_fresh_blue(red: f64, green: f64, blue: f64) -> bool {
        blue > 0.9 && blue > green && green > red && blue - green >= 0.15 && blue - red >= 0.3
    }
    for (name, (red, green, blue, _)) in [
        ("描边", BORDER_RGBA),
        ("光晕", GLOW_RGBA),
        ("内线", LINE_RGBA),
    ] {
        assert!(
            is_fresh_blue(red, green, blue),
            "{name}颜色偏离亮蓝（青/紫），见视觉规范 #096AFF / #9CC6FF"
        );
    }
}
