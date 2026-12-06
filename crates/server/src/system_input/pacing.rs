//! 平台录入节奏：保留字段/题/组/阶段的自然间隔，但比旧版更快。
//!
//! 旧版每次动作固定等待 0.15–0.5 秒，长试卷会明显变慢。这里把间隔压到
//! 几十毫秒并带轻微抖动；可用 `WORDTTS_PLATFORM_INPUT_PACE` 调整倍率
//! （默认 1.0，0 关闭，最大 10）。测试中不等待，保持回归速度。

use std::time::Duration;

use crate::browser::Page;

pub(super) fn before_read(page: &Page<'_>) -> anyhow::Result<()> {
    if !cfg!(test) {
        for _ in 0..20 {
            page.check_control()?;
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    page.check_control()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Beat {
    Field,
    Item,
    Group,
    Step,
}

pub(super) fn pace(beat: Beat) {
    if cfg!(test) {
        return;
    }
    let scale = pace_scale();
    if scale <= 0.0 {
        return;
    }
    let base = match beat {
        Beat::Field => 40.0,
        Beat::Item => 90.0,
        Beat::Group => 160.0,
        Beat::Step => 260.0,
    };
    let jitter = 0.7 + (subsec_millis() % 600) as f64 / 1000.0;
    let millis = (base * scale * jitter).round().max(0.0) as u64;
    if millis > 0 {
        std::thread::sleep(Duration::from_millis(millis));
    }
}

fn subsec_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::from(elapsed.subsec_millis()))
        .unwrap_or(0)
}

fn pace_scale() -> f64 {
    parse_scale(std::env::var("WORDTTS_PLATFORM_INPUT_PACE").ok().as_deref())
}

fn parse_scale(value: Option<&str>) -> f64 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.0, 10.0))
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scale_with_bounds() {
        assert_eq!(parse_scale(None), 1.0);
        assert_eq!(parse_scale(Some("0")), 0.0);
        assert_eq!(parse_scale(Some("2.5")), 2.5);
        assert_eq!(parse_scale(Some("-3")), 0.0);
        assert_eq!(parse_scale(Some("99")), 10.0);
        assert_eq!(parse_scale(Some("nope")), 1.0);
    }
}
