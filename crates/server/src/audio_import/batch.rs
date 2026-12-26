use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use tempfile::TempDir;
use uuid::Uuid;
use wordtts_protocol::{Job, MAX_RECORDING_TOTAL_BYTES, RecordingImport, RecordingPhase};

use crate::error::ServiceError;
use crate::speech;
use crate::store::Store;

use super::association::{self, Binding, IncompleteMatch, Range, Selection, Source};
use super::continuous::AudioSpan;
use super::recognition::Pcm;
use super::{check_draft, encode_clip, extract, publish};

#[derive(Default)]
pub(crate) struct Recordings(Mutex<Option<Arc<Batch>>>);

impl Recordings {
    pub fn start(&self, store: &Store, job: &Job) -> Result<Arc<Batch>, ServiceError> {
        check_draft(job)?;
        if !job
            .manuscript
            .segments
            .iter()
            .any(|segment| segment.included)
        {
            return Err(ServiceError::invalid("文稿没有需要音频的内容"));
        }
        let staging = tempdir(store)?;
        let batch = Arc::new(Batch {
            job: job.id,
            state: Mutex::new(RecordingImport {
                id: Uuid::new_v4(),
                phase: RecordingPhase::Preparing,
                completed: 0,
                total: 0,
                message: None,
                needs_asr: false,
                match_issues: Vec::new(),
            }),
            work: staging,
            cancelled: AtomicBool::new(false),
        });
        if let Some(previous) = self.0.lock().unwrap().replace(batch.clone()) {
            previous.cancel();
        }
        Ok(batch)
    }

    pub fn find(&self, job: Uuid, id: Uuid) -> Result<Arc<Batch>, ServiceError> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .filter(|batch| batch.matches(job, id))
            .cloned()
            .ok_or_else(|| ServiceError::not_found("这批录音已关闭，请重新导入"))
    }

    pub fn close(&self, job: Uuid, id: Uuid) {
        let mut active = self.0.lock().unwrap();
        if active.as_ref().is_some_and(|batch| batch.matches(job, id)) {
            let batch = active.take().unwrap();
            batch.cancel();
        }
    }

    pub fn stop(&self) {
        if let Some(batch) = self.0.lock().unwrap().take() {
            batch.cancel();
        }
    }
}

fn tempdir(store: &Store) -> Result<TempDir, ServiceError> {
    tempfile::Builder::new()
        .prefix("recordings-")
        .tempdir_in(store.root.join("staging"))
        .map_err(ServiceError::internal)
}

pub(crate) struct Batch {
    job: Uuid,
    state: Mutex<RecordingImport>,
    work: TempDir,
    cancelled: AtomicBool,
}

impl Batch {
    fn matches(&self, job: Uuid, id: Uuid) -> bool {
        self.job == job && self.state.lock().unwrap().id == id
    }

    pub fn progress(&self) -> RecordingImport {
        self.state.lock().unwrap().clone()
    }

    fn cancel(&self) {
        let state = self.state.lock().unwrap();
        if state.phase != RecordingPhase::Completed {
            self.cancelled.store(true, Ordering::Release);
        }
    }

    pub(super) fn check_active(&self) -> Result<()> {
        ensure!(!self.cancelled.load(Ordering::Acquire), "已取消录音导入");
        Ok(())
    }

    pub(super) fn report(&self, phase: RecordingPhase, completed: u64, total: u64) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        self.check_active()?;
        state.phase = phase;
        state.completed = completed;
        state.total = total;
        Ok(())
    }

    pub(super) fn wav(&self, source: u32) -> PathBuf {
        self.work.path().join(format!("source-{source:04}.wav"))
    }

    pub fn analyze(&self, store: &Store, job: &Job, archive: &Path) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            let sources = self.prepare(archive)?;
            let bindings = association::bind(self, &store.root, &job.manuscript, sources)?;
            self.save(store, job, &bindings)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            Ok(())
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("录音分析意外中断，请重新导入")));
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.phase == RecordingPhase::Completed {
            return;
        }
        if self.cancelled.load(Ordering::Acquire) {
            state.phase = RecordingPhase::Cancelled;
            return;
        }
        if let Err(error) = result {
            state.phase = RecordingPhase::Failed;
            state.needs_asr = error.is::<super::recognition::MissingModel>();
            state.message = Some(error.to_string());
            if let Some(issues) = error.downcast_ref::<IncompleteMatch>() {
                state.match_issues.clone_from(&issues.0);
            }
        }
    }

    pub fn import_legacy(
        &self,
        store: &Store,
        job: &Job,
        archive: &Path,
    ) -> Result<Job, ServiceError> {
        let sources = self
            .prepare(archive)
            .map_err(|error| ServiceError::invalid(error.to_string()))?;
        let segments = job
            .manuscript
            .segments
            .iter()
            .filter(|segment| segment.included)
            .collect::<Vec<_>>();
        if sources.len() != segments.len() {
            return Err(ServiceError::invalid("旧录音格式不支持"));
        }
        let bindings = segments
            .iter()
            .zip(&sources)
            .map(|(segment, source)| Binding {
                segment_id: segment.id,
                selection: Selection {
                    source_id: source.id,
                    ranges: vec![Range {
                        start_ms: 0,
                        end_ms: source.duration_ms,
                    }],
                },
            })
            .collect::<Vec<_>>();
        self.save(store, job, &bindings)
    }

    fn prepare(&self, archive: &Path) -> Result<Vec<Source>> {
        let mut total_bytes = 0_u64;
        let files = extract(archive, self.work.path(), || self.check_active())?;
        let total = files.len() as u64;
        files
            .into_iter()
            .enumerate()
            .map(|(index, file)| {
                self.report(RecordingPhase::Preparing, index as u64, total)?;
                let id = index as u32 + 1;
                let wav = self.wav(id);
                speech::decode_to_wav(&file.path, &wav)
                    .map_err(|error| anyhow::anyhow!("无法读取「{}」：{error}", file.name))?;
                fs::remove_file(&file.path)?;
                total_bytes = total_bytes.saturating_add(wav.metadata()?.len());
                ensure!(
                    total_bytes <= MAX_RECORDING_TOTAL_BYTES,
                    "解码后的音频总大小超过 4 GB"
                );
                let duration_ms = (Pcm::open(&wav)?.duration() * 1000.0).round() as u64;
                ensure!(duration_ms > 0, "「{}」没有可用音频", file.name);
                Ok(Source {
                    id,
                    name: file.name,
                    duration_ms,
                })
            })
            .collect()
    }

    fn save(&self, store: &Store, job: &Job, bindings: &[Binding]) -> Result<Job, ServiceError> {
        self.check_active()
            .map_err(|error| ServiceError::conflict(error.to_string()))?;
        check_draft(job)?;
        let staging = tempdir(store)?;
        let encoded = staging.path().join("encoded");
        fs::create_dir(&encoded).map_err(ServiceError::internal)?;
        let wav = staging.path().join("cut.wav");
        let total = bindings.len() as u64;
        let mut clips = Vec::with_capacity(bindings.len());
        for (index, binding) in bindings.iter().enumerate() {
            self.report(RecordingPhase::Saving, index as u64, total)
                .map_err(|error| ServiceError::conflict(error.to_string()))?;
            let spans = binding
                .selection
                .ranges
                .iter()
                .map(span)
                .collect::<Vec<_>>();
            self.cut(binding.selection.source_id, &spans, &wav)
                .map_err(ServiceError::internal)?;
            let clip =
                encode_clip(&wav, &encoded, binding.segment_id).map_err(ServiceError::internal)?;
            fs::remove_file(&wav).map_err(ServiceError::internal)?;
            clips.push(clip);
        }
        self.check_active()
            .map_err(|error| ServiceError::conflict(error.to_string()))?;
        let saved = publish(store, job, &encoded, clips)?;
        let mut state = self.state.lock().unwrap();
        state.phase = RecordingPhase::Completed;
        state.completed = state.total;
        Ok(saved)
    }

    fn cut(&self, source: u32, spans: &[AudioSpan], output: &Path) -> Result<()> {
        Pcm::open(&self.wav(source))?.write_ranges(spans, output)
    }
}

fn span(range: &Range) -> AudioSpan {
    AudioSpan {
        start: range.start_ms as f64 / 1000.0,
        end: range.end_ms as f64 / 1000.0,
    }
}
