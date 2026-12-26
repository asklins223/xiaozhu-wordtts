//! 多人配音合并音频的安全切割。
//!
//! 切点只允许落在通过双阈值静音检测的停顿中；人工插入的 2 秒停顿是定位
//! 标记。强标记数量必须与边界数一致；数量不足时仅在额外长候选不超过两个
//! 且全局对齐唯一时接受，绝不按比例猜测边界。

use anyhow::{Result, bail, ensure};

use super::BOUNDARY_MS;

pub(crate) const FRAME_MS: u32 = 20;
const SILENCE_CORE_DBFS: f64 = -50.0;
const SILENCE_EDGE_DBFS: f64 = -36.0;
const MIN_CORE_SILENCE_MS: u32 = 300;
const MIN_SAFE_SILENCE_MS: u32 = 450;
const MARKER_MIN_CORE_MS: u32 = 900;
const MARKER_STRONG_MIN_CORE_MS: u32 = 1400;
// 讯飞合并作品会在 2 秒标记两端保留合成音色的停顿，实测最长约 2.74 秒。
const MARKER_MAX_PADDING_MS: u32 = 800;
const MAX_EXTRA_LONG_MARKERS: usize = 2;
const ALIGNMENT_MIN_MARGIN: f64 = 0.25;
const ALIGNMENT_MAX_ERROR_RATIO: f64 = 1.5;
const EDGE_KEEP_MS: u32 = 90;
const EDGE_TRIM_MIN_MS: u32 = 180;
const OUTER_EDGE_KEEP_MS: u32 = 120;
const OUTER_EDGE_TRIM_MIN_MS: u32 = 600;
const MIN_OUTPUT_MS: u32 = 40;

#[derive(Clone, Debug, Default)]
pub(crate) struct CutDiagnostics {
    pub strategy: String,
    pub boundary_count: usize,
    pub candidate_count: usize,
    pub long_marker_count: usize,
    pub strong_marker_count: usize,
    pub selected_centers_ms: Vec<u64>,
    pub piece_lengths_ms: Vec<u64>,
}

impl CutDiagnostics {
    pub fn summary(&self) -> String {
        format!(
            "切割策略={}，边界={}，候选={}，长停顿={}，强标记={}，已选中心={:?}",
            self.strategy,
            self.boundary_count,
            self.candidate_count,
            self.long_marker_count,
            self.strong_marker_count,
            self.selected_centers_ms
        )
    }
}

#[derive(Clone, Debug)]
struct Run {
    start_ms: f64,
    end_ms: f64,
    center_ms: f64,
    core_length_ms: f64,
}

/// 把合并音频切成 `item_count` 段，返回每段的样本范围 `[start, end)`。
pub(crate) fn cut(
    samples: &[f32],
    rate: u32,
    item_count: usize,
    item_lengths: Option<&[usize]>,
) -> Result<(Vec<(usize, usize)>, CutDiagnostics)> {
    ensure!(rate > 0, "采样率无效");
    ensure!(item_count > 0, "没有可切割的段落");
    ensure!(!samples.is_empty(), "合并音频为空");
    let mut diagnostics = CutDiagnostics {
        boundary_count: item_count.saturating_sub(1),
        ..Default::default()
    };
    let total_ms = samples_to_ms(samples.len(), rate);
    if item_count == 1 {
        diagnostics.strategy = "outer_edge_trim".into();
        let range = trim_edge_silence(samples, rate, 0, samples.len(), true, true)?;
        diagnostics.piece_lengths_ms = vec![length_ms(range, rate)];
        return Ok((vec![range], diagnostics));
    }
    let runs = silence_runs(samples, rate);
    diagnostics.candidate_count = runs.len();
    let selected = select_markers(&runs, total_ms, item_count, item_lengths, &mut diagnostics)?;
    let mut cut_positions = Vec::with_capacity(selected.len());
    for run in &selected {
        let position = (run.center_ms * f64::from(rate) / 1000.0).round() as usize;
        cut_positions.push(position.min(samples.len()));
    }
    ensure!(
        cut_positions
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= ms_to_samples(MIN_OUTPUT_MS, rate)),
        "候选停顿之间的音频过短，无法安全恢复段落"
    );
    let boundaries = [0]
        .into_iter()
        .chain(cut_positions.iter().copied())
        .chain([samples.len()])
        .collect::<Vec<_>>();
    let mut pieces = Vec::with_capacity(item_count);
    for index in 0..item_count {
        let start = boundaries[index];
        let end = boundaries[index + 1];
        ensure!(end > start, "切割得到的音频段为空");
        pieces.push(trim_edge_silence(
            samples,
            rate,
            start,
            end,
            index == 0,
            index + 1 == item_count,
        )?);
    }
    diagnostics.piece_lengths_ms = pieces
        .iter()
        .map(|&(start, end)| length_ms((start, end), rate))
        .collect();
    Ok((pieces, diagnostics))
}

fn length_ms(range: (usize, usize), rate: u32) -> u64 {
    ((range.1 - range.0) as f64 * 1000.0 / f64::from(rate)).round() as u64
}

fn ms_to_samples(ms: u32, rate: u32) -> usize {
    (u64::from(ms) * u64::from(rate) / 1000) as usize
}

fn samples_to_ms(samples: usize, rate: u32) -> f64 {
    samples as f64 * 1000.0 / f64::from(rate)
}

fn frame_len(rate: u32) -> usize {
    (rate as usize * FRAME_MS as usize / 1000).max(1)
}

fn frame_dbfs(frame: &[f32]) -> f64 {
    if frame.is_empty() {
        return -100.0;
    }
    let energy = frame
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum::<f64>()
        / frame.len() as f64;
    if energy <= 0.0 {
        return -100.0;
    }
    20.0 * energy.sqrt().log10()
}

fn frames(samples: &[f32], rate: u32) -> Vec<(usize, usize, f64)> {
    samples
        .chunks(frame_len(rate))
        .scan(0, |offset, chunk| {
            let start = *offset;
            *offset += chunk.len();
            Some((start, *offset, frame_dbfs(chunk)))
        })
        .collect()
}

fn silence_runs(samples: &[f32], rate: u32) -> Vec<Run> {
    let frames = frames(samples, rate);
    let mut runs = Vec::new();
    let mut index = 0;
    while index < frames.len() {
        if frames[index].2 > SILENCE_CORE_DBFS {
            index += 1;
            continue;
        }
        let core_start = index;
        while index + 1 < frames.len() && frames[index + 1].2 <= SILENCE_CORE_DBFS {
            index += 1;
        }
        let core_end = index;
        let mut left = core_start;
        while left > 0 && frames[left - 1].2 <= SILENCE_EDGE_DBFS {
            left -= 1;
        }
        let mut right = core_end;
        while right + 1 < frames.len() && frames[right + 1].2 <= SILENCE_EDGE_DBFS {
            right += 1;
        }
        let core_start_ms = samples_to_ms(frames[core_start].0, rate);
        let core_end_ms = samples_to_ms(frames[core_end].1, rate);
        let start_ms = samples_to_ms(frames[left].0, rate);
        let end_ms = samples_to_ms(frames[right].1, rate);
        let core_length_ms = (core_end_ms - core_start_ms).max(0.0);
        let safe_length_ms = (end_ms - start_ms).max(0.0);
        if core_length_ms >= f64::from(MIN_CORE_SILENCE_MS)
            && safe_length_ms >= f64::from(MIN_SAFE_SILENCE_MS)
        {
            runs.push(Run {
                start_ms,
                end_ms,
                center_ms: (core_start_ms + core_end_ms) / 2.0,
                core_length_ms,
            });
        }
        index += 1;
    }
    runs
}

fn expected_positions(
    total_ms: f64,
    boundary_count: usize,
    item_lengths: Option<&[usize]>,
) -> Vec<f64> {
    let count = boundary_count;
    if count == 0 {
        return Vec::new();
    }
    let pause_budget = count as f64 * f64::from(BOUNDARY_MS);
    let (speech_ms, pause_ms) = if total_ms > pause_budget && pause_budget > 0.0 {
        (total_ms - pause_budget, f64::from(BOUNDARY_MS))
    } else {
        (total_ms, 0.0)
    };
    let lengths = item_lengths
        .map(|values| {
            values
                .iter()
                .map(|value| (*value).max(1))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if lengths.len() == count + 1 {
        let total_length: usize = lengths.iter().sum();
        if total_length > 0 {
            let mut accumulated = 0;
            let mut positions = Vec::with_capacity(count);
            for (index, length) in lengths[..count].iter().enumerate() {
                accumulated += length;
                positions.push(
                    (speech_ms * accumulated as f64 / total_length as f64
                        + (index as f64 + 0.5) * pause_ms)
                        .round(),
                );
            }
            return positions;
        }
    }
    (1..=count)
        .map(|index| {
            (speech_ms * index as f64 / (count + 1) as f64 + (index as f64 - 0.5) * pause_ms)
                .round()
        })
        .collect()
}

fn alignment_tolerances(
    total_ms: f64,
    boundary_count: usize,
    item_lengths: Option<&[usize]>,
) -> Vec<f64> {
    let count = boundary_count;
    if count == 0 {
        return Vec::new();
    }
    let pause_budget = count as f64 * f64::from(BOUNDARY_MS);
    let speech_ms = if total_ms > pause_budget {
        total_ms - pause_budget
    } else {
        total_ms
    };
    let lengths = item_lengths
        .map(|values| {
            values
                .iter()
                .map(|value| (*value).max(1))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let item_durations = if lengths.len() == count + 1 {
        let total_length: usize = lengths.iter().sum();
        if total_length > 0 {
            lengths[..count]
                .iter()
                .map(|length| speech_ms * *length as f64 / total_length as f64)
                .collect()
        } else {
            vec![speech_ms / (count + 1) as f64; count]
        }
    } else {
        vec![speech_ms / (count + 1) as f64; count]
    };
    item_durations
        .into_iter()
        .map(|duration| (duration * 0.65 + 1200.0).clamp(2200.0, 15000.0))
        .collect()
}

fn score(run: &Run, expected: f64, tolerance: f64) -> f64 {
    let position_error = (run.center_ms - expected).abs();
    let position_penalty = position_error / tolerance.max(1.0);
    let duration_penalty =
        ((run.core_length_ms - f64::from(BOUNDARY_MS)).abs() / f64::from(BOUNDARY_MS)).min(1.5);
    -(position_penalty + duration_penalty * 0.18)
}

/// 每个状态保留两条最优路径：足以发现多头候选，又不组合爆炸。
fn rank_paths(
    runs: &[Run],
    expected: &[f64],
    tolerances: &[f64],
    boundary_count: usize,
) -> Vec<(f64, Vec<usize>)> {
    if boundary_count == 0 || runs.len() < boundary_count {
        return Vec::new();
    }
    fn keep_top_two(values: Vec<(f64, Vec<usize>)>) -> Vec<(f64, Vec<usize>)> {
        let mut unique: Vec<(f64, Vec<usize>)> = Vec::new();
        for value in values {
            if let Some(existing) = unique.iter_mut().find(|existing| existing.1 == value.1) {
                if value.0 > existing.0 {
                    *existing = value;
                }
            } else {
                unique.push(value);
            }
        }
        unique.sort_by(|left, right| right.0.total_cmp(&left.0));
        unique.truncate(2);
        unique
    }
    let mut states: Vec<Vec<(f64, Vec<usize>)>> = runs
        .iter()
        .enumerate()
        .map(|(index, run)| vec![(score(run, expected[0], tolerances[0]), vec![index])])
        .collect();
    for boundary_index in 1..boundary_count {
        let mut next: Vec<Vec<(f64, Vec<usize>)>> = vec![Vec::new(); runs.len()];
        for run_index in 0..runs.len() {
            let current = score(
                &runs[run_index],
                expected[boundary_index],
                tolerances[boundary_index],
            );
            let mut options = Vec::new();
            for previous_index in 0..run_index {
                if runs[run_index].center_ms - runs[previous_index].center_ms
                    < f64::from(MIN_OUTPUT_MS)
                {
                    continue;
                }
                for (previous_score, previous_path) in &states[previous_index] {
                    let mut path = previous_path.clone();
                    path.push(run_index);
                    options.push((previous_score + current, path));
                }
            }
            next[run_index] = keep_top_two(options);
        }
        states = next;
    }
    let mut finals = Vec::new();
    for state in &states {
        finals.extend(state.iter().cloned());
    }
    keep_top_two(finals)
}

fn select_markers(
    runs: &[Run],
    total_ms: f64,
    item_count: usize,
    item_lengths: Option<&[usize]>,
    diagnostics: &mut CutDiagnostics,
) -> Result<Vec<Run>> {
    let boundary_count = item_count - 1;
    let internal = runs
        .iter()
        .filter(|run| run.start_ms > 0.0 && run.end_ms < total_ms)
        .cloned()
        .collect::<Vec<_>>();
    diagnostics.candidate_count = internal.len();
    if internal.len() < boundary_count {
        diagnostics.strategy = "insufficient_candidates".into();
        bail!(
            "合并音频只找到 {} 个内部安全停顿，需要 {boundary_count} 个",
            internal.len()
        );
    }
    let long = internal
        .iter()
        .filter(|run| run.core_length_ms >= f64::from(MARKER_MIN_CORE_MS))
        .cloned()
        .collect::<Vec<_>>();
    let strong = long
        .iter()
        .filter(|run| {
            run.core_length_ms >= f64::from(MARKER_STRONG_MIN_CORE_MS)
                && run.core_length_ms <= f64::from(BOUNDARY_MS + MARKER_MAX_PADDING_MS)
        })
        .cloned()
        .collect::<Vec<_>>();
    diagnostics.long_marker_count = long.len();
    diagnostics.strong_marker_count = strong.len();
    let (markers, strategy) = if strong.len() == boundary_count {
        (strong, "strong_markers")
    } else if strong.len() > boundary_count {
        diagnostics.strategy = "ambiguous_or_extra_markers".into();
        bail!(
            "人工停顿标记数量存在歧义：需要 {boundary_count} 个，检测到 {} 个接近 2 秒的强标记；拒绝猜测边界",
            strong.len()
        );
    } else if long.len() == boundary_count {
        (long, "exact_long_markers")
    } else if long.len() > boundary_count {
        let extra = long.len() - boundary_count;
        if extra > MAX_EXTRA_LONG_MARKERS {
            diagnostics.strategy = "ambiguous_or_extra_markers".into();
            bail!(
                "人工停顿标记数量存在歧义：需要 {boundary_count} 个，长停顿候选 {} 个；额外候选过多，拒绝猜测边界",
                long.len()
            );
        }
        (long, "aligned_long_markers")
    } else {
        diagnostics.strategy = "ambiguous_or_missing_markers".into();
        bail!(
            "人工停顿标记不足或存在歧义：需要 {boundary_count} 个，强标记 {} 个，长停顿候选 {} 个，全部安全候选 {} 个；拒绝按自然停顿猜测",
            strong.len(),
            long.len(),
            internal.len()
        );
    };
    let expected = expected_positions(total_ms, boundary_count, item_lengths);
    let tolerances = alignment_tolerances(total_ms, boundary_count, item_lengths);
    let ranked = rank_paths(&markers, &expected, &tolerances, boundary_count);
    if ranked.is_empty() {
        diagnostics.strategy = "non_contiguous_markers".into();
        bail!("安全停顿顺序不连续，拒绝按比例强行切割");
    }
    let (best_score, selected_path) = &ranked[0];
    let selected = selected_path
        .iter()
        .map(|&index| markers[index].clone())
        .collect::<Vec<_>>();
    if strategy == "aligned_long_markers" {
        let position_errors = selected
            .iter()
            .zip(&expected)
            .map(|(run, expected)| (run.center_ms - expected).abs())
            .collect::<Vec<_>>();
        let max_error_ratio = position_errors
            .iter()
            .zip(&tolerances)
            .map(|(error, tolerance)| error / tolerance.max(1.0))
            .fold(0.0_f64, f64::max);
        let second = ranked.get(1).map(|value| value.0);
        let margin = second.map(|second| best_score - second);
        if margin.is_some_and(|margin| margin < ALIGNMENT_MIN_MARGIN)
            || max_error_ratio > ALIGNMENT_MAX_ERROR_RATIO
        {
            diagnostics.strategy = "ambiguous_or_missing_markers".into();
            bail!(
                "人工停顿标记对齐存在歧义：需要 {boundary_count} 个，长停顿候选 {} 个；拒绝猜测边界",
                markers.len()
            );
        }
    }
    diagnostics.strategy = strategy.into();
    diagnostics.selected_centers_ms = selected
        .iter()
        .map(|run| run.center_ms.round() as u64)
        .collect();
    Ok(selected)
}

fn edge_silence_ms(samples: &[f32], rate: u32, start: usize, end: usize, leading: bool) -> usize {
    let slice = &samples[start..end];
    let frames = frames(slice, rate);
    let silent = |frame: &(usize, usize, f64)| frame.2 <= SILENCE_CORE_DBFS;
    let mut count = 0;
    if leading {
        for frame in &frames {
            if !silent(frame) {
                break;
            }
            count += 1;
        }
    } else {
        for frame in frames.iter().rev() {
            if !silent(frame) {
                break;
            }
            count += 1;
        }
    }
    if count == 0 {
        return 0;
    }
    let silent_samples = if leading {
        frames[count - 1].1
    } else {
        frames[frames.len() - 1].1 - frames[frames.len() - count].0
    };
    samples_to_ms(silent_samples, rate).round() as usize
}

fn trim_edge_silence(
    samples: &[f32],
    rate: u32,
    start: usize,
    end: usize,
    leading_is_outer: bool,
    trailing_is_outer: bool,
) -> Result<(usize, usize)> {
    let leading = edge_silence_ms(samples, rate, start, end, true);
    let trailing = edge_silence_ms(samples, rate, start, end, false);
    let (leading_min, leading_keep) = if leading_is_outer {
        (OUTER_EDGE_TRIM_MIN_MS as usize, OUTER_EDGE_KEEP_MS as usize)
    } else {
        (EDGE_TRIM_MIN_MS as usize, EDGE_KEEP_MS as usize)
    };
    let (trailing_min, trailing_keep) = if trailing_is_outer {
        (OUTER_EDGE_TRIM_MIN_MS as usize, OUTER_EDGE_KEEP_MS as usize)
    } else {
        (EDGE_TRIM_MIN_MS as usize, EDGE_KEEP_MS as usize)
    };
    let mut trimmed_start = start;
    let mut trimmed_end = end;
    if leading >= leading_min {
        trimmed_start = (start + ms_to_samples((leading - leading_keep) as u32, rate)).min(end);
    }
    if trailing >= trailing_min {
        let cut = ms_to_samples((trailing - trailing_keep) as u32, rate);
        trimmed_end = trimmed_end.saturating_sub(cut).max(trimmed_start);
    }
    let length_ms = (trimmed_end - trimmed_start) as f64 * 1000.0 / f64::from(rate);
    ensure!(
        length_ms >= f64::from(MIN_OUTPUT_MS),
        "切割后得到的音频段过短，可能存在首尾边界异常"
    );
    Ok((trimmed_start, trimmed_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    fn tone(ms: u32) -> Vec<f32> {
        let count = ms_to_samples(ms, RATE);
        (0..count)
            .map(|index| {
                let phase = 2.0 * std::f64::consts::PI * 440.0 * index as f64 / f64::from(RATE);
                (phase.sin() * 0.3) as f32
            })
            .collect()
    }

    fn silence(ms: u32) -> Vec<f32> {
        vec![0.0; ms_to_samples(ms, RATE)]
    }

    fn join(parts: Vec<Vec<f32>>) -> Vec<f32> {
        parts.into_iter().flatten().collect()
    }

    #[test]
    fn cuts_three_items_at_two_second_markers() {
        let samples = join(vec![
            silence(800),
            tone(1000),
            silence(2000),
            tone(1000),
            silence(2000),
            tone(1000),
            silence(800),
        ]);
        let (pieces, diagnostics) = cut(&samples, RATE, 3, Some(&[5, 5, 5])).unwrap();
        assert_eq!(pieces.len(), 3);
        assert_eq!(diagnostics.strategy, "strong_markers");
        for &(start, end) in &pieces {
            let ms = (end - start) as f64 * 1000.0 / f64::from(RATE);
            assert!(ms >= 1000.0, "每段至少包含正文：{ms}ms");
            assert!(ms <= 1250.0, "首尾保护不超过约 120/90ms：{ms}ms");
        }
    }

    #[test]
    fn recognizes_padded_markers_among_several_natural_pauses() {
        let samples = join(vec![
            tone(900),
            silence(900),
            tone(900),
            silence(2700),
            tone(900),
            silence(940),
            tone(900),
            silence(2740),
            tone(900),
            silence(900),
            tone(900),
        ]);
        let (pieces, diagnostics) = cut(&samples, RATE, 3, None).unwrap();
        assert_eq!(pieces.len(), 3);
        assert_eq!(diagnostics.strategy, "strong_markers");
        assert_eq!(diagnostics.long_marker_count, 5);
        assert_eq!(diagnostics.strong_marker_count, 2);
        assert_eq!(diagnostics.selected_centers_ms, [4050, 9510]);
    }

    #[test]
    fn refuses_to_guess_when_markers_are_short() {
        let samples = join(vec![
            tone(800),
            silence(500),
            tone(800),
            silence(500),
            tone(800),
        ]);
        let error = cut(&samples, RATE, 3, Some(&[5, 5, 5])).unwrap_err();
        assert!(error.to_string().contains("拒绝"), "{error}");
    }

    #[test]
    fn refuses_extra_strong_markers() {
        let samples = join(vec![
            tone(800),
            silence(2000),
            tone(800),
            silence(2000),
            tone(800),
            silence(2000),
            tone(800),
        ]);
        let error = cut(&samples, RATE, 3, Some(&[5, 5, 5])).unwrap_err();
        assert!(error.to_string().contains("歧义"), "{error}");
    }

    #[test]
    fn single_item_only_trims_outer_silence() {
        let samples = join(vec![silence(900), tone(1000), silence(900)]);
        let (pieces, diagnostics) = cut(&samples, RATE, 1, Some(&[5])).unwrap();
        assert_eq!(pieces.len(), 1);
        assert_eq!(diagnostics.strategy, "outer_edge_trim");
        let ms = (pieces[0].1 - pieces[0].0) as f64 * 1000.0 / f64::from(RATE);
        assert!((1100.0..=1250.0).contains(&ms), "{ms}ms");
    }

    #[test]
    fn internal_edge_trim_keeps_protection() {
        let samples = join(vec![tone(1000), silence(2000), tone(1000)]);
        let (pieces, _) = cut(&samples, RATE, 2, Some(&[5, 5])).unwrap();
        let first = (pieces[0].1 - pieces[0].0) as f64 * 1000.0 / f64::from(RATE);
        let second = (pieces[1].1 - pieces[1].0) as f64 * 1000.0 / f64::from(RATE);
        assert!((1090.0..=1100.0).contains(&first), "第一段{first}ms");
        assert!((1090.0..=1100.0).contains(&second), "第二段{second}ms");
    }

    #[test]
    fn expected_positions_align_to_pause_centers() {
        // 3 equal 1000ms speeches separated by two 2000ms pauses -> total 7000ms.
        // Pause centers sit at 2000ms (1000..3000) and 5000ms (4000..6000).
        assert_eq!(
            expected_positions(7000.0, 2, Some(&[5, 5, 5])),
            [2000.0, 5000.0]
        );
        assert_eq!(expected_positions(7000.0, 2, None), [2000.0, 5000.0]);
        // Unequal lengths [1, 3] with 4000ms speech + 2000ms pause -> pause spans 1000..3000, center 2000ms.
        assert_eq!(expected_positions(6000.0, 1, Some(&[1, 3])), [2000.0]);
    }
}
