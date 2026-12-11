//! 乐学录入按字段、题目、分节和页面步骤插入不同的随机停顿。
//! `WORDTTS_PLATFORM_INPUT_PACE` 可调整倍率（默认 1，0 关闭，最大 10）。

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use uuid::Uuid;

use crate::browser::Page;

pub(super) fn before_read(page: &Page<'_>) -> Result<()> {
    page.check_control()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Beat {
    Field,
    Item,
    Group,
    Step,
}

impl Beat {
    fn milliseconds(self, sample: u32) -> u64 {
        let (min, max) = match self {
            Self::Field => (90, 210),
            Self::Item => (450, 950),
            Self::Group => (800, 1500),
            Self::Step => (1200, 2200),
        };
        min + u64::from(sample) % (max - min + 1)
    }
}

pub(super) fn pace(page: &Page<'_>, beat: Beat) -> Result<()> {
    let scale = if cfg!(test) { 0.0 } else { pace_scale() };
    let delay = if scale == 0.0 {
        Duration::ZERO
    } else {
        let sample = Uuid::new_v4().as_u128() as u32;
        Duration::from_millis((beat.milliseconds(sample) as f64 * scale).round() as u64)
    };
    wait(delay, || {
        ensure!(!page.browser_closed(), "浏览器已关闭，任务已停止");
        page.check_control()
    })
}

fn wait(delay: Duration, mut check: impl FnMut() -> Result<()>) -> Result<()> {
    let started = Instant::now();
    loop {
        check()?;
        let remaining = delay.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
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

    #[test]
    fn samples_different_delays_at_each_scale_of_action() {
        for (beat, min, max) in [
            (Beat::Field, 90, 210),
            (Beat::Item, 450, 950),
            (Beat::Group, 800, 1500),
            (Beat::Step, 1200, 2200),
        ] {
            assert_eq!(beat.milliseconds(0), min);
            assert_eq!(beat.milliseconds((max - min) as u32), max);
            assert!((min..=max).contains(&beat.milliseconds(u32::MAX)));
        }
    }

    #[test]
    fn stop_is_checked_during_and_without_a_delay() {
        let mut checks = 0;
        assert!(
            wait(Duration::from_secs(2), || {
                checks += 1;
                ensure!(checks < 2, "录入已停止");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(checks, 2);
        assert!(wait(Duration::ZERO, || anyhow::bail!("录入已停止")).is_err());
    }
}
