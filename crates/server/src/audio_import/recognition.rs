pub(crate) mod model;
mod wave;

use std::path::Path;

use anyhow::{Context, Result, ensure};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult,
    OfflineSenseVoiceModelConfig,
};

use super::continuous::{AudioSpan, TranscriptRow};
pub(super) use wave::Pcm;
use wave::RECOGNITION_RATE;

const CONTEXT_SECONDS: f64 = 18.0;
const CONTEXT_GAP_SECONDS: f64 = 1.6;
const OPENING_SECONDS: f64 = 12.0;

#[derive(Debug)]
pub(super) struct MissingModel;
impl std::fmt::Display for MissingModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("语音识别模型不可用，请在设置的「扩展资源」中下载模型")
    }
}

pub(super) struct Recognizer {
    inner: OfflineRecognizer,
}

impl Recognizer {
    pub fn load(root: &Path) -> Result<Self> {
        let directory = model::installed_path(root).context(MissingModel)?;
        let path = |name| {
            directory
                .join(name)
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("语音识别模型的文件路径无法读取"))
        };
        let mut settings = OfflineRecognizerConfig::default();
        settings.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(path("model.int8.onnx")?),
            language: Some("auto".into()),
            use_itn: true,
        };
        settings.model_config.tokens = Some(path("tokens.txt")?);
        settings.model_config.num_threads =
            std::thread::available_parallelism().map_or(1, |value| value.get().min(4)) as i32;
        let inner = OfflineRecognizer::create(&settings).context("无法加载本地语音识别模型")?;
        Ok(Self { inner })
    }

    pub fn opening(&self, pcm: &mut Pcm) -> Result<(String, bool)> {
        let duration = pcm.duration();
        let result = self.decode(
            pcm,
            AudioSpan {
                start: 0.0,
                end: duration.min(OPENING_SECONDS),
            },
        )?;
        Ok((result.text.trim().to_owned(), duration > OPENING_SECONDS))
    }

    pub fn continuous(
        &self,
        pcm: &mut Pcm,
        mut report: impl FnMut(usize, usize) -> Result<()>,
    ) -> Result<Vec<TranscriptRow>> {
        let spans = pcm.speech_spans(|| report(0, 0))?;
        ensure!(!spans.is_empty(), "录音里没有检测到可识别的语音");
        let mut spans = spans
            .into_iter()
            .flat_map(|span| {
                // Dense speech still has to be decoded within the model's context window.
                let count = ((span.end - span.start) / CONTEXT_SECONDS).ceil() as usize;
                let step = (span.end - span.start) / count as f64;
                (0..count).map(move |index| {
                    let start = span.start + index as f64 * step;
                    AudioSpan {
                        start,
                        end: (start + step).min(span.end),
                    }
                })
            })
            .peekable();
        let mut groups: Vec<Vec<AudioSpan>> = Vec::new();
        while let Some(first) = spans.next() {
            let mut group = vec![first];
            while let Some(next) = spans.next_if(|next| {
                next.end - first.start <= CONTEXT_SECONDS + 0.001
                    && next.start - group.last().unwrap().end <= CONTEXT_GAP_SECONDS
            }) {
                group.push(next);
            }
            groups.push(group);
        }
        let total = groups.len();
        let mut rows = Vec::new();
        for (index, group) in groups.into_iter().enumerate() {
            report(index, total)?;
            rows.extend(self.recognize_group(pcm, &group));
        }
        report(total, total)?;
        Ok(rows)
    }

    fn decode(&self, pcm: &mut Pcm, span: AudioSpan) -> Result<OfflineRecognizerResult> {
        let samples = pcm.resampled(span)?;
        ensure!(samples.len() >= 2_400, "语音片段太短");
        let stream = self.inner.create_stream();
        stream.accept_waveform(RECOGNITION_RATE as i32, &samples);
        self.inner.decode(&stream);
        stream.get_result().context("语音识别未返回文字")
    }

    fn recognize_group(&self, pcm: &mut Pcm, group: &[AudioSpan]) -> Vec<TranscriptRow> {
        let first = group[0].start;
        let combined = AudioSpan {
            start: first,
            end: group.last().unwrap().end,
        };
        let combined_result = self.decode(pcm, combined);
        match combined_result {
            Ok(result) if group.len() == 1 => vec![row(combined, result.text, false)],
            Ok(result)
                if result.timestamps.as_ref().is_some_and(|timings| {
                    !timings.is_empty() && timings.len() == result.tokens.len()
                }) =>
            {
                let mut text = vec![String::new(); group.len()];
                let mut index = 0;
                for (token, timestamp) in result.tokens.into_iter().zip(result.timestamps.unwrap())
                {
                    let absolute = first + f64::from(timestamp);
                    while index + 1 < group.len()
                        && absolute > (group[index].end + group[index + 1].start) * 0.5
                    {
                        index += 1;
                    }
                    text[index].push_str(&token);
                }
                group
                    .iter()
                    .copied()
                    .zip(text)
                    .map(|(span, text)| row(span, text, false))
                    .collect()
            }
            _ => group
                .iter()
                .copied()
                .map(|span| match self.decode(pcm, span) {
                    Ok(result) => row(span, result.text, false),
                    Err(_) => row(span, String::new(), true),
                })
                .collect(),
        }
    }
}

fn row(span: AudioSpan, text: String, error: bool) -> TranscriptRow {
    TranscriptRow {
        span,
        text: text.replace('▁', " ").trim().to_owned(),
        error,
    }
}
