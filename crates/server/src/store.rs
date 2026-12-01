use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;
use wordtts_protocol::{
    Job, JobPage, JobProgress, JobSummary, ReviewImageFormat, SourceFormat, Stage,
};

use crate::error::ServiceError;
use crate::source::{ExtractedImage, render::ReviewPageAsset};

pub struct Store {
    pub root: PathBuf,
    pub(super) input_write: Mutex<()>,
    pub(super) input_runs: Mutex<BTreeMap<Uuid, Arc<crate::system_input::RunControl>>>,
    job_write: Mutex<()>,
    states: Mutex<BTreeMap<Uuid, JobStatus>>,
}

struct JobStatus {
    progress: JobProgress,
    generation: u64,
    generation_started: u64,
}

impl JobStatus {
    fn new(job: &Job, generation_started: u64) -> Self {
        Self {
            progress: progress(job),
            generation: job.generation,
            generation_started,
        }
    }
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        let store = Self {
            root,
            input_write: Mutex::new(()),
            input_runs: Mutex::new(BTreeMap::new()),
            job_write: Mutex::new(()),
            states: Mutex::new(BTreeMap::new()),
        };
        fs::create_dir_all(store.root.join("jobs"))?;
        let mut states = store.states.lock().unwrap();
        for directory in fs::read_dir(store.root.join("jobs"))? {
            let directory = directory?;
            let Ok(id) = directory.file_name().to_string_lossy().parse::<Uuid>() else {
                continue;
            };
            if !directory.file_type()?.is_dir() {
                continue;
            }
            let mut job = match read_json::<Job>(&store.job_dir(id).join("job.json")) {
                Ok(job) if job.id == id => job,
                Ok(_) => {
                    eprintln!("忽略标识不一致的任务 {id}");
                    continue;
                }
                Err(error) => {
                    eprintln!("无法恢复任务 {id}：{error:#}");
                    continue;
                }
            };
            if job.stage == Stage::Generating {
                job.stage = Stage::Failed;
                job.generation_paused = false;
                job.error = Some("上次生成中断，可以继续生成".into());
                job.version += 1;
                store.save(&job)?;
            }
            if let Err(error) =
                crate::system_input::recover_file(&store.job_dir(id).join("system-input.json"))
            {
                eprintln!("无法恢复系统录入状态 {id}：{error:#}");
            }
            states.insert(id, JobStatus::new(&job, job.version));
        }
        drop(states);
        Ok(store)
    }

    pub fn read(&self, id: Uuid) -> Result<Job, ServiceError> {
        read_json(&self.job_dir(id).join("job.json")).map_err(|error| {
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                ServiceError::not_found("任务不存在")
            } else {
                ServiceError::internal(error)
            }
        })
    }

    pub fn status(&self, id: Uuid) -> Result<(JobProgress, u64), ServiceError> {
        self.states
            .lock()
            .unwrap()
            .get(&id)
            .map(|status| (status.progress.clone(), status.generation))
            .ok_or_else(|| ServiceError::not_found("任务不存在"))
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
                for image in images {
                    let mut file =
                        private_file(&self.review_image_path(job.id, image.id, image.format))?;
                    file.write_all(&image.bytes)?;
                    file.sync_all()?;
                }
            }
            if let Some(pages) = pages {
                fs::create_dir(directory.join("review/pages"))?;
                for (index, bytes) in pages.pages.into_iter().enumerate() {
                    let mut file = private_file(&self.review_page_path(job.id, index as u32 + 1))?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                }
            }
            if let Some((path, format)) = source {
                let mut input = File::open(path)?;
                let mut output = private_file(&self.source_path(job.id, format))?;
                io::copy(&mut input, &mut output)?;
                output.sync_all()?;
            }
            let _write = self.job_write.lock().unwrap();
            self.save(job)?;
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
        change(&mut job)?;
        job.version += 1;
        self.save(&job).map_err(ServiceError::internal)?;
        let mut states = self.states.lock().unwrap();
        let generation_started = states
            .get(&job.id)
            .filter(|_| was_generating && job.stage == Stage::Generating)
            .map_or(job.version, |status| status.generation_started);
        states.insert(job.id, JobStatus::new(&job, generation_started));
        Ok(job)
    }

    pub fn all_jobs(&self) -> Result<Vec<Job>, ServiceError> {
        let ids: Vec<_> = self.states.lock().unwrap().keys().copied().collect();
        ids.into_iter().map(|id| self.read(id)).collect()
    }

    /// 按创建时间倒序分页列出任务摘要。`before` 是上一页返回的游标
    /// （该任务本身不会再出现），`None` 表示从最新开始。
    pub fn recent(&self, archived: bool, before: Option<Uuid>) -> Result<JobPage, ServiceError> {
        // 单页最多扫这么多任务，避免一页请求读遍全部分稿；
        // 扫不完时把游标交回客户端，下一页从这里继续。
        const PAGE_SIZE: usize = 30;
        const SCAN_LIMIT: usize = 200;
        let states = self.states.lock().unwrap();
        // UUID v7 按创建时间排序，倒序即最新在前。
        let ids: Vec<Uuid> = match before {
            Some(cursor) => states.range(..cursor).rev().map(|(id, _)| *id).collect(),
            None => states.keys().rev().copied().collect(),
        };
        drop(states);
        let mut jobs = Vec::new();
        let mut last_scanned = None;
        let mut exhausted = true;
        for (index, id) in ids.iter().enumerate() {
            if index == SCAN_LIMIT {
                exhausted = false;
                break;
            }
            last_scanned = Some(*id);
            let job = self.read(*id)?;
            if job.archived != archived {
                continue;
            }
            jobs.push(JobSummary {
                id: *id,
                title: job.manuscript.title,
                filename: job.manuscript.filename,
                stage: job.stage,
                created_at: job.created_at,
                version: job.version,
                archived: job.archived,
                entry_status: crate::system_input::load(self, *id)
                    .ok()
                    .flatten()
                    .map(|state| state.status),
            });
            if jobs.len() == PAGE_SIZE {
                exhausted = index + 1 == ids.len();
                break;
            }
        }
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
        let removed = self.job_dir(id).with_file_name(format!(".deleted-{id}"));
        fs::rename(self.job_dir(id), &removed).map_err(ServiceError::internal)?;
        self.states.lock().unwrap().remove(&id);
        drop(write);
        if let Err(error) = fs::remove_dir_all(removed) {
            eprintln!("清理已删除任务 {id} 失败：{error}");
        }
        Ok(())
    }

    pub fn job_dir(&self, id: Uuid) -> PathBuf {
        self.root.join("jobs").join(id.to_string())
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

    fn save(&self, job: &Job) -> Result<()> {
        write_json(&self.job_dir(job.id).join("job.json"), job)
    }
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
    let parent = path.parent().context("文件缺少父目录")?;
    let staged = parent.join(format!(".{}.part", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut writer = BufWriter::new(private_file(&staged)?);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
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
            audio: Vec::new(),
            error: None,
        }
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
        store.modify(job.id, None, |_| Ok(()))?;
        let resumed = crate::jobs::resume(&store, job.id, paused.version)?;
        assert!(!resumed.generation_paused);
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
    fn deletes_unfinished_but_not_finished_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let failed = make_job(Stage::Failed);
        store.create(&failed, Vec::new(), None, None).unwrap();
        assert!(store.delete(failed.id, 1).is_ok());
        assert!(store.read(failed.id).is_err());
        assert!(!store.job_dir(failed.id).exists());

        let ready = make_job(Stage::Ready);
        store.create(&ready, Vec::new(), None, None).unwrap();
        assert!(store.delete(ready.id, 1).is_err());
        assert!(store.read(ready.id).is_ok());
    }
}
