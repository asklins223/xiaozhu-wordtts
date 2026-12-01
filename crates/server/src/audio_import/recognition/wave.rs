use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Result, ensure};
use hound::{WavReader, WavWriter};

use super::super::continuous::AudioSpan;

pub(super) const RECOGNITION_RATE: u32 = 16_000;
const SILENCE_PEAK: u16 = 413; // -38 dBFS, equivalent to the legacy detector.
const MAX_SPANS: usize = 4_000;

pub(in crate::audio_import) struct Pcm {
    input: WavReader<BufReader<File>>,
    frames: u32,
    rate: u32,
}

impl Pcm {
    pub fn open(path: &Path) -> Result<Self> {
        let input = WavReader::open(path)?;
        let spec = input.spec();
        let frames = input.duration();
        ensure!(
            spec.channels == 1 && (8_000..=96_000).contains(&spec.sample_rate) && frames > 0,
            "音轨没有可用数据"
        );
        Ok(Self {
            input,
            frames,
            rate: spec.sample_rate,
        })
    }

    pub fn duration(&self) -> f64 {
        self.seconds(self.frames)
    }

    fn seconds(&self, frames: u32) -> f64 {
        f64::from(frames) / f64::from(self.rate)
    }

    fn frames(&self, span: AudioSpan) -> (u32, u32) {
        let to_frames = |seconds: f64| (seconds * f64::from(self.rate)).round() as u32;
        (
            to_frames(span.start).min(self.frames),
            to_frames(span.end).min(self.frames),
        )
    }

    pub fn write_ranges(&mut self, spans: &[AudioSpan], output: &Path) -> Result<()> {
        let mut writer = WavWriter::create(output, self.input.spec())?;
        for &span in spans {
            let (start, end) = self.frames(span);
            ensure!(start < end, "切割范围没有可用音频");
            self.input.seek(start)?;
            let mut samples = self.input.samples::<i16>();
            for _ in start..end {
                let sample = samples
                    .next()
                    .transpose()?
                    .ok_or_else(|| anyhow::anyhow!("音频数据提前结束"))?;
                writer.write_sample(sample)?;
            }
        }
        writer.finalize()?;
        Ok(())
    }

    pub(super) fn speech_spans(
        &mut self,
        mut active: impl FnMut() -> Result<()>,
    ) -> Result<Vec<AudioSpan>> {
        self.input.seek(0)?;
        let minimum = self.rate * 32 / 100;
        let pad_before = self.rate / 10;
        let pad_after = self.rate * 12 / 100;
        let frames = self.frames;
        let rate = self.rate;
        let to_span = |start, end| AudioSpan {
            start: f64::from(start) / f64::from(rate),
            end: f64::from(end) / f64::from(rate),
        };
        let mut first: Option<u32> = None;
        let mut last = 0;
        let mut spans = Vec::new();
        for (frame, sample) in self.input.samples::<i16>().enumerate() {
            let frame = frame as u32;
            if frame.is_multiple_of(rate) {
                active()?;
            }
            if sample?.unsigned_abs() < SILENCE_PEAK {
                continue;
            }
            if frame.saturating_sub(last) >= minimum
                && let Some(start) = first.take()
                && last - start + 1 >= minimum
            {
                spans.push(to_span(
                    start.saturating_sub(pad_before),
                    (last + 1 + pad_after).min(frames),
                ));
                ensure!(spans.len() < MAX_SPANS, "录音停顿过多，无法自动切分");
            }
            first.get_or_insert(frame);
            last = frame;
        }
        if let Some(start) = first
            && last - start + 1 >= minimum
        {
            // Keep the original end when the file ends during speech.
            let end = if frames - last >= minimum {
                last + 1 + pad_after
            } else {
                frames
            };
            spans.push(to_span(start.saturating_sub(pad_before), end.min(frames)));
        }
        Ok(spans)
    }

    pub(super) fn resampled(&mut self, span: AudioSpan) -> Result<Vec<f32>> {
        let (start, end) = self.frames(span);
        self.input.seek(start)?;
        let samples = self
            .input
            .samples::<i16>()
            .take((end - start) as usize)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(!samples.is_empty(), "音频片段为空");
        let step = f64::from(self.rate) / f64::from(RECOGNITION_RATE);
        let length = (samples.len() as f64 / step).round() as usize;
        let mut output = Vec::with_capacity(length);
        for frame in 0..length {
            let position = (frame as f64 * step).min((samples.len() - 1) as f64);
            let index = position as usize;
            let value = if self.rate > RECOGNITION_RATE {
                // Average source samples over an output period when downsampling.
                let next = ((position + step) as usize).clamp(index + 1, samples.len());
                let total = samples[index..next]
                    .iter()
                    .map(|&sample| f32::from(sample))
                    .sum::<f32>();
                total / (next - index) as f32
            } else {
                let fraction = (position - index as f64) as f32;
                let next = (index + 1).min(samples.len() - 1);
                f32::from(samples[index]) * (1.0 - fraction) + f32::from(samples[next]) * fraction
            };
            output.push(value / 32_768.0);
        }
        Ok(output)
    }
}
