use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use uuid::Uuid;
use wordtts_protocol::{
    AudioClip, InputRunStatus, Job, JobPage, JobProgress, JobSummary, ReviewImageFormat,
    ReviewLayout, SourceFormat, Stage,
};

use crate::error::{ErrorKind, ServiceError};
use crate::source::{ExtractedImage, render::ReviewPageAsset};

pub struct Store {
    pub root: PathBuf,
    pub(super) input_write: Mutex<()>,
    automation_write: Mutex<HashSet<Uuid>>,
    workflow_changed: Condvar,
    pub(crate) workflow_cache: Mutex<BTreeMap<Uuid, wordtts_protocol::AutomationState>>,
    pub(crate) workflow_pages: Mutex<crate::automation::workflow::PageCache>,
    pub(super) model_answers: crate::automation::local_model::ModelAnswers,
    pub(super) model_identities: crate::automation::model::Identities,
    pub(super) input_runs: Mutex<BTreeMap<Uuid, Arc<crate::system_input::RunControl>>>,
    pub(super) collection_files: Mutex<()>,
    pub(super) collection_events: Mutex<crate::collection::EventLog>,
    pub(super) model_import_slot: Arc<tokio::sync::Semaphore>,
    job_write: Mutex<()>,
    states: Mutex<BTreeMap<Uuid, JobStatus>>,
    input_statuses: Mutex<BTreeMap<Uuid, (u64, InputRunStatus)>>,
    generation_changed: Condvar,
    shutting_down: AtomicBool,
}

pub(crate) struct WorkflowGuard<'a> {
    store: &'a Store,
    id: Uuid,
}
impl Drop for WorkflowGuard<'_> {
    fn drop(&mut self) {
        self.store.automation_write.lock().unwrap().remove(&self.id);
        self.store.workflow_changed.notify_all();
    }
}

struct JobStatus {
    progress: JobProgress,
    generation: u64,
    generation_started: u64,
    paused: bool,
    summary: StoredSummary,
    pending_audio: Vec<AudioClip>,
}

const AUDIO_CHECKPOINT_BATCH: usize = 32;

/// 轻量任务摘要：启动恢复和历史列表只解析它，不再读整份任务快照。
#[derive(Clone, Serialize, Deserialize)]
struct StoredSummary {
    id: Uuid,
    title: String,
    filename: String,
    stage: Stage,
    created_at: u64,
    version: u64,
    archived: bool,
    generation: u64,
    generated: usize,
    total: usize,
    #[serde(default)]
    revision: Option<FileRevision>,
}

impl StoredSummary {
    fn from_job(job: &Job) -> Self {
        Self {
            id: job.id,
            title: job.manuscript.title.clone(),
            filename: job.manuscript.filename.clone(),
            stage: job.stage,
            created_at: job.created_at,
            version: job.version,
            archived: job.archived,
            generation: job.generation,
            generated: job.audio.len(),
            total: job
                .manuscript
                .segments
                .iter()
                .filter(|segment| segment.included)
                .count(),
            revision: None,
        }
    }

    fn read_snapshot(path: &Path, revision: Option<FileRevision>) -> Result<Self> {
        #[derive(Deserialize)]
        struct Snapshot {
            id: Uuid,
            manuscript: Document,
            stage: Stage,
            created_at: u64,
            version: u64,
            #[serde(default)]
            archived: bool,
            generation: u64,
            audio: Vec<IgnoredAny>,
        }

        #[derive(Deserialize)]
        struct Document {
            title: String,
            filename: String,
            segments: Vec<Selection>,
        }

        #[derive(Deserialize)]
        struct Selection {
            included: bool,
        }

        let snapshot: Snapshot = serde_json::from_slice(&fs::read(path)?)
            .with_context(|| format!("无法读取 {}", path.display()))?;
        Ok(Self {
            id: snapshot.id,
            title: snapshot.manuscript.title,
            filename: snapshot.manuscript.filename,
            stage: snapshot.stage,
            created_at: snapshot.created_at,
            version: snapshot.version,
            archived: snapshot.archived,
            generation: snapshot.generation,
            generated: snapshot.audio.len(),
            total: snapshot
                .manuscript
                .segments
                .iter()
                .filter(|segment| segment.included)
                .count(),
            revision,
        })
    }
}

impl JobStatus {
    fn new(job: &Job, generation_started: u64) -> Self {
        Self {
            progress: progress(job),
            generation: job.generation,
            generation_started,
            paused: job.generation_paused,
            summary: StoredSummary::from_job(job),
            pending_audio: Vec::new(),
        }
    }

    fn from_summary(summary: StoredSummary) -> Self {
        Self {
            progress: JobProgress {
                version: summary.version,
                stage: summary.stage,
                generated: summary.generated,
                processed: summary.generated as f64,
                phase: None,
                total: summary.total,
                speech_login: None,
            },
            generation: summary.generation,
            generation_started: summary.version,
            paused: false,
            summary,
            pending_audio: Vec::new(),
        }
    }
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        let store = Self {
            root,
            input_write: Mutex::new(()),
            automation_write: Mutex::default(),
            workflow_changed: Condvar::new(),
            workflow_cache: Mutex::default(),
            workflow_pages: Mutex::default(),
            model_answers: Default::default(),
            model_identities: Default::default(),
            input_runs: Mutex::new(BTreeMap::new()),
            collection_files: Mutex::default(),
            collection_events: Mutex::default(),
            model_import_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            job_write: Mutex::new(()),
            states: Mutex::new(BTreeMap::new()),
            input_statuses: Mutex::new(BTreeMap::new()),
            generation_changed: Condvar::new(),
            shutting_down: AtomicBool::new(false),
        };
        fs::create_dir_all(store.root.join("jobs"))?;
        let mut states = store.states.lock().unwrap();
        for directory in fs::read_dir(store.root.join("jobs"))? {
            let directory = directory?;
            if let Some(id) = directory
                .file_name()
                .to_string_lossy()
                .strip_prefix(".deleted-")
                .and_then(|s| Uuid::parse_str(s).ok())
                && directory.file_type()?.is_dir()
            {
                store.finish_deletion(id, &directory.path())?;
                continue;
            }
            let Ok(id) = directory.file_name().to_string_lossy().parse::<Uuid>() else {
                continue;
            };
            if !directory.file_type()?.is_dir() {
                continue;
            }
            let job_path = store.job_path(id);
            let revision = file_revision(&job_path);
            let summary = read_json::<StoredSummary>(&store.summary_path(id))
                .ok()
                .filter(|summary| summary.id == id)
                .filter(|summary| revision.is_some() && summary.revision == revision);
            let rebuild = summary.is_none();
            let summary = match summary
                .map(Ok)
                .unwrap_or_else(|| StoredSummary::read_snapshot(&job_path, revision))
            {
                Ok(summary) if summary.id == id => summary,
                Ok(_) => {
                    eprintln!("忽略标识不一致的任务 {id}");
                    continue;
                }
                Err(error) => {
                    eprintln!("无法恢复任务 {id}：{error:#}");
                    continue;
                }
            };
            let status = if summary.stage == Stage::Generating {
                let mut job = match store.read(id) {
                    Ok(job) => job,
                    Err(error) => {
                        eprintln!("无法恢复生成任务 {id}：{error}");
                        continue;
                    }
                };
                job.stage = Stage::Failed;
                job.generation_paused = false;
                job.error = Some("上次生成中断，可以继续生成".into());
                job.version += 1;
                store.save(&mut job)?;
                JobStatus::new(&job, job.version)
            } else {
                if rebuild {
                    store.cache_summary(&summary);
                }
                JobStatus::from_summary(summary)
            };
            match crate::system_input::recover_file(&crate::system_input::state_path(&store, id)) {
                Ok(Some(_)) => {
                    if let Ok(Some(input)) = crate::system_input::load(&store, id) {
                        store.note_input_status(id, &input);
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("无法恢复系统录入状态 {id}：{error:#}"),
            }
            states.insert(id, status);
        }
        drop(states);
        if let Err(error) = crate::speech::composite::submit::upgrade_pending(&store) {
            eprintln!("讯飞旧记录无法升级，保留原文件并暂停提交 {error:#}");
        }
        crate::automation::workflow::recover(&store)?;
        Ok(store)
    }

    pub fn read(&self, id: Uuid) -> Result<Job, ServiceError> {
        read_json(&self.job_path(id)).map_err(|error| {
            if file_not_found(&error) {
                ServiceError::not_found("任务不存在")
            } else {
                ServiceError::internal(error)
            }
        })
    }

    pub(super) fn restore_review_paragraphs(&self, job: &mut Job) -> Result<(), ServiceError> {
        if let Some(review) = &mut job.manuscript.review
            && review.paragraphs.is_empty()
        {
            review.paragraphs = self.review_layout(job.id)?.paragraphs;
        }
        Ok(())
    }

    pub(super) fn review_layout(&self, id: Uuid) -> Result<ReviewLayout, ServiceError> {
        self.status(id)?;
        match read_json(&self.review_layout_path(id)) {
            Ok(layout) => Ok(layout),
            Err(error) if file_not_found(&error) => {
                let mut job = self.read(id)?;
                let review = job
                    .manuscript
                    .review
                    .as_mut()
                    .ok_or_else(|| ServiceError::not_found("这份任务没有解析结果"))?;
                // 快照和版式分别原子写入。旧任务可能在两次读取之间完成拆分。
                if review.paragraphs.is_empty() && review.rows.is_empty() && review.render.is_none()
                {
                    match read_json(&self.review_layout_path(id)) {
                        Ok(layout) => return Ok(layout),
                        Err(error) if file_not_found(&error) => {}
                        Err(error) => return Err(ServiceError::internal(error)),
                    }
                }
                Ok(ReviewLayout {
                    paragraphs: std::mem::take(&mut review.paragraphs),
                    rows: std::mem::take(&mut review.rows),
                    render: review.render.take(),
                })
            }
            Err(error) => Err(ServiceError::internal(error)),
        }
    }

    /// Polling only needs the cached controls, never the manuscript or unit payloads.
    pub(super) fn workflow_controls(
        &self,
        id: Uuid,
    ) -> Result<(Stage, bool, Option<InputRunStatus>), ServiceError> {
        let (stage, paused, generation) = {
            let states = self.states.lock().unwrap();
            let job = states
                .get(&id)
                .ok_or_else(|| ServiceError::not_found("任务不存在"))?;
            (job.progress.stage, job.paused, job.generation)
        };
        let input = if stage == Stage::Accepted {
            self.input_statuses
                .lock()
                .unwrap()
                .get(&id)
                .filter(|(revision, _)| *revision == generation)
                .map(|(_, status)| *status)
        } else {
            None
        };
        Ok((stage, paused, input))
    }

    pub fn status(&self, id: Uuid) -> Result<(JobProgress, u64), ServiceError> {
        self.states
            .lock()
            .unwrap()
            .get(&id)
            .map(|status| (status.progress.clone(), status.generation))
            .ok_or_else(|| ServiceError::not_found("任务不存在"))
    }

    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let _states = self.states.lock().unwrap();
        self.generation_changed.notify_all();
    }

    pub(super) fn wait_for_generation(&self, job: &Job) -> bool {
        let mut states = self.states.lock().unwrap();
        while !self.shutting_down.load(Ordering::Acquire)
            && let Some(status) = states
                .get(&job.id)
                .filter(|status| status.is_generating(job))
        {
            if !status.paused {
                return true;
            }
            states = self.generation_changed.wait(states).unwrap();
        }
        false
    }

    pub(super) fn publish_generated_clip(
        &self,
        job: &Job,
        clip: AudioClip,
        staged: &Path,
    ) -> Result<bool, ServiceError> {
        let _write = self.job_write.lock().unwrap();
        let flush = {
            let mut states = self.states.lock().unwrap();
            let Some(status) = states
                .get_mut(&job.id)
                .filter(|status| status.is_generating(job))
            else {
                return Ok(false);
            };
            fs::rename(staged, self.mp3_path(job, clip.segment_id))
                .map_err(ServiceError::internal)?;
            status.pending_audio.push(clip);
            status.progress.generated =
                (status.summary.generated + status.pending_audio.len()).min(status.summary.total);
            status.paused || status.pending_audio.len() >= AUDIO_CHECKPOINT_BATCH
        };
        if flush {
            self.save_change(self.read(job.id)?, |_| Ok(()))?;
        }
        Ok(true)
    }

    pub(super) fn checkpoint_generated_audio(&self, job: &Job) -> Result<bool, ServiceError> {
        let _write = self.job_write.lock().unwrap();
        let flush = {
            let states = self.states.lock().unwrap();
            let Some(status) = states
                .get(&job.id)
                .filter(|status| status.is_generating(job))
            else {
                return Ok(false);
            };
            !status.pending_audio.is_empty()
        };
        if flush {
            self.save_change(self.read(job.id)?, |_| Ok(()))?;
        }
        Ok(true)
    }

    pub(crate) fn workflow_lock(&self, id: Uuid) -> WorkflowGuard<'_> {
        let mut active = self.automation_write.lock().unwrap();
        while !active.insert(id) {
            active = self.workflow_changed.wait(active).unwrap();
        }
        WorkflowGuard { store: self, id }
    }

    pub(crate) fn job_versions(&self) -> Vec<(Uuid, u64)> {
        self.states
            .lock()
            .unwrap()
            .iter()
            .map(|(id, status)| (*id, status.progress.version))
            .collect()
    }

    pub(super) fn note_input_status(&self, id: Uuid, state: &wordtts_protocol::SystemInputState) {
        let mut statuses = self.input_statuses.lock().unwrap();
        if state.consistent() {
            statuses.insert(id, (state.plan.audio_revision, state.status));
        } else {
            statuses.remove(&id);
        }
    }

    pub fn create(
        &self,
        job: &Job,
        images: Vec<ExtractedImage>,
        pages: Option<ReviewPageAsset>,
        source: Option<(&Path, SourceFormat)>,
    ) -> Result<(), ServiceError> {
        let directory = self.job_dir(job.id);
        fs::create_dir(&directory).map_err(ServiceError::internal)?;
        let result = (|| -> Result<()> {
            if !images.is_empty() || pages.is_some() {
                fs::create_dir(directory.join("review"))?;
                // 页图和配图都可从原文件重建，不为每一页单独 fsync。
                for image in images {
                    let mut file =
                        private_file(&self.review_image_path(job.id, image.id, image.format))?;
                    file.write_all(&image.bytes)?;
                }
            }
            if let Some(pages) = pages {
                fs::create_dir(directory.join("review/pages"))?;
                for (index, bytes) in pages.pages.into_iter().enumerate() {
                    let mut file = private_file(&self.review_page_path(job.id, index as u32 + 1))?;
                    file.write_all(&bytes)?;
                }
            }
            if let Some((path, format)) = source {
                let mut input = File::open(path)?;
                let mut output = private_file(&self.source_path(job.id, format))?;
                io::copy(&mut input, &mut output)?;
                output.sync_all()?;
            }
            let _write = self.job_write.lock().unwrap();
            self.save(&mut job.clone())?;
            self.states
                .lock()
                .unwrap()
                .insert(job.id, JobStatus::new(job, job.version));
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&directory);
            return Err(ServiceError::internal(error));
        }
        Ok(())
    }

    pub fn modify(
        &self,
        id: Uuid,
        expected_version: Option<u64>,
        change: impl FnOnce(&mut Job) -> Result<(), ServiceError>,
    ) -> Result<Job, ServiceError> {
        let _write = self.job_write.lock().unwrap();
        let job = self.read(id)?;
        if expected_version.is_some_and(|expected| expected != job.version) {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        self.save_change(job, change)
    }

    pub fn control_generation(
        &self,
        id: Uuid,
        version: u64,
        change: impl FnOnce(&mut Job),
    ) -> Result<Job, ServiceError> {
        let _write = self.job_write.lock().unwrap();
        let job = self.read(id)?;
        if job.stage != Stage::Generating {
            return Err(ServiceError::conflict("当前任务不在生成中"));
        }
        let started = self
            .states
            .lock()
            .unwrap()
            .get(&id)
            .map_or(job.version, |status| status.generation_started);
        // Audio writes advance the job version throughout the same generation attempt.
        if !(started..=job.version).contains(&version) {
            return Err(ServiceError::conflict("生成已切换到其他版本"));
        }
        self.save_change(job, |job| {
            change(job);
            Ok(())
        })
    }

    fn save_change(
        &self,
        mut job: Job,
        change: impl FnOnce(&mut Job) -> Result<(), ServiceError>,
    ) -> Result<Job, ServiceError> {
        let was_generating = job.stage == Stage::Generating;
        if was_generating {
            let states = self.states.lock().unwrap();
            if let Some(status) = states
                .get(&job.id)
                .filter(|status| !status.pending_audio.is_empty())
            {
                let updated: HashSet<_> = status
                    .pending_audio
                    .iter()
                    .map(|clip| clip.segment_id)
                    .collect();
                job.audio.retain(|clip| !updated.contains(&clip.segment_id));
                job.audio.extend(status.pending_audio.iter().cloned());
            }
        }
        change(&mut job)?;
        job.version += 1;
        self.save(&mut job).map_err(ServiceError::internal)?;
        let mut states = self.states.lock().unwrap();
        let generation_started = states
            .get(&job.id)
            .filter(|_| was_generating && job.stage == Stage::Generating)
            .map_or(job.version, |status| status.generation_started);
        states.insert(job.id, JobStatus::new(&job, generation_started));
        self.generation_changed.notify_all();
        Ok(job)
    }

    pub fn all_jobs(&self) -> Result<Vec<Job>, ServiceError> {
        let ids: Vec<_> = self.states.lock().unwrap().keys().copied().collect();
        let mut jobs = Vec::with_capacity(ids.len());
        for id in ids {
            match self.read(id) {
                Ok(job) => jobs.push(job),
                Err(error) if matches!(error.kind, ErrorKind::NotFound) => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(jobs)
    }

    /// 按创建时间倒序分页列出任务摘要。`before` 是上一页返回的游标
    /// （该任务本身不会再出现），`None` 表示从最新开始。
    pub fn recent(&self, archived: bool, before: Option<Uuid>) -> Result<JobPage, ServiceError> {
        // 单页最多扫这么多任务，避免一页请求读遍全部分稿；
        // 扫不完时把游标交回客户端，下一页从这里继续。
        const PAGE_SIZE: usize = 30;
        const SCAN_LIMIT: usize = 200;
        // 摘要在内存里维护，扫描过程不再读盘。
        let mut page = Vec::new();
        let mut last_scanned = None;
        let exhausted = {
            let states = self.states.lock().unwrap();
            use std::ops::Bound::{Excluded, Unbounded};
            let mut history = states
                .range((Unbounded, before.map_or(Unbounded, Excluded)))
                .rev();
            for (id, status) in history.by_ref().take(SCAN_LIMIT) {
                last_scanned = Some(*id);
                if status.summary.archived != archived {
                    continue;
                }
                page.push(status.summary.clone());
                if page.len() == PAGE_SIZE {
                    break;
                }
            }
            history.next().is_none()
        };
        let input_statuses = self.input_statuses.lock().unwrap();
        let jobs = page
            .into_iter()
            .map(|summary| JobSummary {
                id: summary.id,
                title: summary.title,
                filename: summary.filename,
                stage: summary.stage,
                created_at: summary.created_at,
                version: summary.version,
                archived: summary.archived,
                entry_status: input_statuses
                    .get(&summary.id)
                    .filter(|(generation, _)| {
                        summary.stage == Stage::Accepted && *generation == summary.generation
                    })
                    .map(|(_, status)| *status),
            })
            .collect();
        Ok(JobPage {
            jobs,
            next_cursor: if exhausted { None } else { last_scanned },
        })
    }

    pub fn archive(
        &self,
        id: Uuid,
        expected_version: u64,
        archived: bool,
    ) -> Result<Job, ServiceError> {
        self.modify(id, Some(expected_version), |job| {
            if job.stage == Stage::Generating {
                return Err(ServiceError::conflict("生成中的任务不能归档"));
            }
            job.archived = archived;
            Ok(())
        })
    }

    pub fn delete(&self, id: Uuid, version: u64) -> Result<(), ServiceError> {
        let write = self.job_write.lock().unwrap();
        let job = self.read(id)?;
        if job.version != version {
            return Err(ServiceError::conflict("任务已更新，请刷新后再试"));
        }
        if matches!(
            job.stage,
            Stage::Ready | Stage::Accepted | Stage::Generating
        ) {
            return Err(ServiceError::conflict("已完成或生成中的任务不能删除"));
        }
        if !crate::speech::composite::submit::outstanding(&self.root, id)
            .map_err(ServiceError::internal)?
            .is_empty()
        {
            return Err(ServiceError::conflict(
                "请先核对或下载未完成的讯飞作品，再删除任务",
            ));
        }
        let _files = self.collection_files.lock().unwrap();
        let removed = self.job_dir(id).with_file_name(format!(".deleted-{id}"));
        fs::rename(self.job_dir(id), &removed).map_err(ServiceError::internal)?;
        self.states.lock().unwrap().remove(&id);
        self.input_statuses.lock().unwrap().remove(&id);
        drop(write);
        crate::jobs::clear_live_progress(id);
        crate::jobs::clear_export_cache(id);
        self.workflow_cache.lock().unwrap().remove(&id);
        self.workflow_pages.lock().unwrap().remove_job(id);
        self.finish_deletion(id, &removed)
            .map_err(ServiceError::internal)
    }

    fn finish_deletion(&self, id: Uuid, removed: &Path) -> Result<()> {
        crate::collection::remove_snapshot(&self.root, id)?;
        fs::remove_dir_all(removed)?;
        Ok(())
    }

    pub fn job_dir(&self, id: Uuid) -> PathBuf {
        self.root.join("jobs").join(id.to_string())
    }

    pub(super) fn job_path(&self, id: Uuid) -> PathBuf {
        self.job_dir(id).join("job.json")
    }

    fn summary_path(&self, id: Uuid) -> PathBuf {
        self.job_dir(id).join("summary.json")
    }

    pub(super) fn review_layout_path(&self, id: Uuid) -> PathBuf {
        self.job_dir(id).join("review-layout.json")
    }

    pub fn generation_dir(&self, job: &Job) -> PathBuf {
        self.job_dir(job.id)
            .join(format!("audio-{}", job.generation))
    }

    pub fn mp3_path(&self, job: &Job, segment: u32) -> PathBuf {
        self.generation_dir(job).join(format!("{segment:04}.mp3"))
    }

    pub fn clip_path(&self, job: &Job, segment: u32) -> PathBuf {
        self.mp3_path(job, segment)
    }

    pub fn source_path(&self, id: Uuid, format: SourceFormat) -> PathBuf {
        self.job_dir(id)
            .join(format!("source.{}", format.extension()))
    }

    pub fn review_image_path(&self, id: Uuid, figure: u32, format: ReviewImageFormat) -> PathBuf {
        self.job_dir(id)
            .join("review")
            .join(format!("{figure}.{}", format.extension()))
    }

    pub fn review_page_path(&self, id: Uuid, page: u32) -> PathBuf {
        self.job_dir(id)
            .join("review/pages")
            .join(format!("{page}.png"))
    }

    fn save(&self, job: &mut Job) -> Result<()> {
        if let Some(review) = &mut job.manuscript.review
            && (!review.paragraphs.is_empty() || !review.rows.is_empty() || review.render.is_some())
        {
            let layout = ReviewLayout {
                paragraphs: std::mem::take(&mut review.paragraphs),
                rows: std::mem::take(&mut review.rows),
                render: review.render.take(),
            };
            // 原文版式在整份任务存在期间保持不变，先落盘再提交轻量快照。
            write_json(&self.review_layout_path(job.id), &layout)?;
        }
        write_json(&self.job_path(job.id), job)?;
        let mut summary = StoredSummary::from_job(job);
        summary.revision = file_revision(&self.job_path(job.id));
        self.cache_summary(&summary);
        Ok(())
    }

    fn cache_summary(&self, summary: &StoredSummary) {
        if let Err(error) = write_cache_json(&self.summary_path(summary.id), summary) {
            eprintln!("无法保存任务摘要 {}：{error:#}", summary.id);
        }
    }
}

impl JobStatus {
    fn is_generating(&self, job: &Job) -> bool {
        self.progress.stage == Stage::Generating
            && self.generation == job.generation
            && self.generation_started == job.version
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct FileRevision {
    pub(crate) bytes: u64,
    pub(crate) modified: SystemTime,
    #[cfg(unix)]
    pub(crate) inode: u64,
}

pub(crate) fn file_revision(path: &Path) -> Option<FileRevision> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(path).ok()?;
    metadata.is_file().then_some(FileRevision {
        bytes: metadata.len(),
        modified: metadata.modified().ok()?,
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}

fn file_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
}

fn progress(job: &Job) -> JobProgress {
    JobProgress {
        version: job.version,
        stage: job.stage,
        generated: job.audio.len(),
        processed: job.audio.len() as f64,
        phase: None,
        total: job
            .manuscript
            .segments
            .iter()
            .filter(|segment| segment.included)
            .count(),
        speech_login: None,
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)?;
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("无法读取 {}", path.display()))
}

pub fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    replace_json(path, value, true)
}

pub(super) fn write_cache_json(path: &Path, value: &impl Serialize) -> Result<()> {
    replace_json(path, value, false)
}

fn replace_json(path: &Path, value: &impl Serialize, durable: bool) -> Result<()> {
    replace_file(path, durable, |writer| {
        Ok(serde_json::to_writer(writer, value)?)
    })
}

pub(super) fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_file(path, true, |writer| Ok(writer.write_all(bytes)?))
}

fn replace_file(
    path: &Path,
    durable: bool,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().context("文件缺少父目录")?;
    let staged = parent.join(format!(".{}.part", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut writer = BufWriter::new(private_file(&staged)?);
        write(&mut writer)?;
        writer.flush()?;
        if durable {
            writer.get_ref().sync_all()?;
        }
        fs::rename(&staged, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use wordtts_protocol::{Manuscript, SourceFormat};

    fn make_job(stage: Stage) -> Job {
        Job {
            id: Uuid::now_v7(),
            created_at: now(),
            version: 1,
            stage,
            archived: false,
            manuscript: Manuscript {
                filename: "a.docx".into(),
                title: "A".into(),
                format: SourceFormat::Docx,
                segments: Vec::new(),
                review: None,
            },
            settings: Default::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn stop_checkpoints_finished_audio_and_rejects_late_publication() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let mut job = make_job(Stage::Generating);
        job.manuscript.segments.push(wordtts_protocol::Segment {
            id: 1,
            location: "p1".into(),
            text: "Hello".into(),
            language: wordtts_protocol::Language::English,
            kind: wordtts_protocol::SegmentKind::Text,
            included: true,
            filename_stem: None,
            voice_role: None,
            script: Vec::new(),
        });
        store.create(&job, Vec::new(), None, None)?;
        let audio = store.generation_dir(&job);
        fs::create_dir(&audio)?;
        let staged = audio.join("clip.part");
        let clip = AudioClip {
            origin: wordtts_protocol::ClipOrigin::Synthesized,
            segment_id: 1,
            duration_ms: 1,
            bytes: 3,
            peaks: Vec::new(),
            format: wordtts_protocol::AudioFormat::Mp3,
            sha256: None,
            voices: Vec::new(),
        };
        fs::write(&staged, b"mp3")?;
        assert!(store.publish_generated_clip(&job, clip.clone(), &staged)?);
        assert_eq!(store.status(job.id)?.0.generated, 1);
        assert!(store.read(job.id)?.audio.is_empty());

        let paused = crate::jobs::pause(&store, job.id, job.version)?;
        assert_eq!(paused.audio.len(), 1);
        assert!(paused.generation_paused);
        let stopped = crate::jobs::stop(&store, job.id, paused.version)?;
        assert_eq!(stopped.audio.len(), 1);
        assert!(store.read(job.id)?.generation_stopped);
        assert!(!store.wait_for_generation(&job));

        fs::write(&staged, b"old")?;
        assert!(!store.publish_generated_clip(&job, clip.clone(), &staged)?);
        let restarted = store.modify(job.id, Some(stopped.version), |job| {
            job.stage = Stage::Generating;
            Ok(())
        })?;
        assert!(store.wait_for_generation(&restarted));
        assert!(!store.publish_generated_clip(&job, clip, &staged)?);
        assert_eq!(fs::read(store.mp3_path(&job, 1))?, b"mp3");
        Ok(())
    }

    #[test]
    fn restores_history_from_the_snapshot_when_its_summary_is_stale() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let mut job = make_job(Stage::Draft);
        store.create(&job, Vec::new(), None, None)?;
        // 同一次写入只能先提交任务，再刷新摘要。模拟两步之间的意外退出。
        job.stage = Stage::Generating;
        job.version += 1;
        write_json(&store.job_path(job.id), &job)?;
        drop(store);

        let restored = Store::open(directory.path().to_path_buf())?;
        let history = restored.recent(false, None)?;
        assert_eq!(history.jobs[0].stage, Stage::Failed);
        assert_eq!(history.jobs[0].version, job.version + 1);
        Ok(())
    }

    #[test]
    fn archives_and_filters_history() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let job = make_job(Stage::Failed);
        store.create(&job, Vec::new(), None, None).unwrap();
        assert_eq!(store.recent(false, None).unwrap().jobs.len(), 1);
        let archived = store.archive(job.id, 1, true).unwrap();
        assert!(archived.archived);
        assert!(store.recent(false, None).unwrap().jobs.is_empty());
        assert_eq!(store.recent(true, None).unwrap().jobs.len(), 1);
        store.archive(job.id, archived.version, false).unwrap();
        assert_eq!(store.recent(false, None).unwrap().jobs.len(), 1);
    }

    #[test]
    fn pages_history_with_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let mut ids = Vec::new();
        for _ in 0..35 {
            let job = make_job(Stage::Failed);
            store.create(&job, Vec::new(), None, None).unwrap();
            ids.push(job.id);
        }
        ids.sort_unstable();
        let first = store.recent(false, None).unwrap();
        assert_eq!(first.jobs.len(), 30);
        assert_eq!(
            first.jobs.first().unwrap().id,
            *ids.last().unwrap(),
            "最新任务排在最前"
        );
        let cursor = first.next_cursor.expect("还有第二页");
        assert_eq!(cursor, first.jobs.last().unwrap().id);
        let second = store.recent(false, Some(cursor)).unwrap();
        assert_eq!(second.jobs.len(), 5);
        assert_eq!(second.next_cursor, None);
        assert_eq!(second.jobs.last().unwrap().id, ids[0]);
    }

    #[test]
    fn refuses_to_archive_a_generating_job() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let job = make_job(Stage::Generating);
        store.create(&job, Vec::new(), None, None).unwrap();
        assert!(store.archive(job.id, 1, true).is_err());
    }

    #[test]
    fn generation_commands_use_the_active_attempt_after_clip_writes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let job = make_job(Stage::Generating);
        store.create(&job, Vec::new(), None, None)?;
        store.modify(job.id, None, |_| Ok(()))?;
        let paused = crate::jobs::pause(&store, job.id, job.version)?;
        assert!(paused.generation_paused);
        assert_eq!(
            store.workflow_controls(job.id)?,
            (Stage::Generating, true, None)
        );
        store.modify(job.id, None, |_| Ok(()))?;
        let resumed = crate::jobs::resume(&store, job.id, paused.version)?;
        assert!(!resumed.generation_paused);
        assert_eq!(
            store.workflow_controls(job.id)?,
            (Stage::Generating, false, None)
        );
        let stopped = crate::jobs::stop(&store, job.id, resumed.version)?;
        assert_eq!(stopped.stage, Stage::Failed);
        let retry = store.modify(job.id, Some(stopped.version), |job| {
            job.stage = Stage::Generating;
            Ok(())
        })?;
        assert_eq!(job.generation, retry.generation);
        assert!(crate::jobs::stop(&store, job.id, resumed.version).is_err());
        assert_eq!(store.status(job.id)?.0.stage, Stage::Generating);
        Ok(())
    }

    #[test]
    fn controls_only_expose_input_for_the_accepted_audio_revision() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        for stage in [Stage::Ready, Stage::Accepted] {
            let job = make_job(stage);
            store.create(&job, Vec::new(), None, None)?;
            for revision in [job.generation, job.generation + 1] {
                store
                    .input_statuses
                    .lock()
                    .unwrap()
                    .insert(job.id, (revision, InputRunStatus::Ambiguous));
                let expected = (stage == Stage::Accepted && revision == job.generation)
                    .then_some(InputRunStatus::Ambiguous);
                assert_eq!(store.workflow_controls(job.id)?.2, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn deletes_unfinished_but_not_finished_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let failed = make_job(Stage::Failed);
        store.create(&failed, Vec::new(), None, None).unwrap();
        let copy = store
            .root
            .join("collection/jobs")
            .join(format!("{}.json", failed.id));
        crate::collection::capture(&store, &failed);
        assert!(copy.exists());
        assert!(store.delete(failed.id, 1).is_ok());
        assert!(!copy.exists());
        let tombstone = store
            .root
            .join("jobs")
            .join(format!(".deleted-{}", failed.id));
        fs::create_dir(&tombstone).unwrap();
        fs::write(&copy, b"private").unwrap();
        Store::open(store.root.clone()).unwrap();
        assert!(!copy.exists() && !tombstone.exists());
        assert!(store.read(failed.id).is_err());
        assert!(!store.job_dir(failed.id).exists());

        let ready = make_job(Stage::Ready);
        store.create(&ready, Vec::new(), None, None).unwrap();
        assert!(store.delete(ready.id, 1).is_err());
        assert!(store.read(ready.id).is_ok());
    }

    #[test]
    fn shutdown_wakes_paused_generation_and_all_jobs_skips_missing() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Arc::new(Store::open(directory.path().to_path_buf())?);
        let mut job = make_job(Stage::Generating);
        job.generation_paused = true;
        store.create(&job, Vec::new(), None, None)?;

        let waiter_store = store.clone();
        let waiter_job = job.clone();
        let handle = std::thread::spawn(move || waiter_store.wait_for_generation(&waiter_job));
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.begin_shutdown();
        assert!(!handle.join().unwrap());

        let missing = make_job(Stage::Draft);
        store.create(&missing, Vec::new(), None, None)?;
        fs::remove_file(store.job_path(missing.id))?;
        let jobs = store.all_jobs()?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, job.id);
        Ok(())
    }
}
