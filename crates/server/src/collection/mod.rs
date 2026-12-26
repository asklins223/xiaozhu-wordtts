//! 本机训练数据采集：任务快照、生命周期事件、可用性分级与数据包导出。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wordtts_protocol::{
    CollectionExport, CollectionStatus, InputRunStatus, InputUnitStatus, Job, Stage,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::{ErrorKind, ServiceError};
use crate::store::{
    FileRevision, Store, file_revision, now, read_json, write_cache_json, write_json,
};

fn root(data: &Path) -> PathBuf {
    data.join("collection")
}

fn jobs_dir(data: &Path) -> PathBuf {
    root(data).join("jobs")
}

fn exports_dir(data: &Path) -> PathBuf {
    root(data).join("exports")
}

const EVENT_FILES: [&str; 2] = ["events.jsonl", "events.1.jsonl"];
const EVENTS_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_KEPT_EXPORTS: usize = 5;

struct PartCleanup(Option<PathBuf>);

impl PartCleanup {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn cleanup_stale(data: &Path) {
    let Ok(entries) = fs::read_dir(exports_dir(data)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            && name.ends_with(".part")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[derive(Default)]
pub(super) struct EventLog {
    count: Option<([Option<FileRevision>; 2], usize)>,
}

fn record_event(store: &Store, kind: &str, payload: Value) -> Result<()> {
    let mut log = store.collection_events.lock().unwrap();
    let data = &store.root;
    fs::create_dir_all(root(data))?;
    let [path, rotated] = EVENT_FILES.map(|name| root(data).join(name));
    let before = [file_revision(&path), file_revision(&rotated)];
    let rotate = fs::metadata(&path).is_ok_and(|meta| meta.len() >= EVENTS_ROTATE_BYTES);
    if rotate {
        fs::rename(&path, &rotated)?;
    }
    let line = json!({
        "at": now(),
        "kind": kind,
        "payload": payload,
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{line}")?;
    log.count = log
        .count
        .filter(|(revisions, _)| !rotate && *revisions == before)
        .map(|(_, count)| ([file_revision(&path), before[1]], count + 1));
    Ok(())
}

fn count_events(store: &Store) -> usize {
    let mut log = store.collection_events.lock().unwrap();
    let paths = EVENT_FILES.map(|name| root(&store.root).join(name));
    let revisions = paths.each_ref().map(|path| file_revision(path));
    if let Some((cached, count)) = log.count
        && cached == revisions
    {
        return count;
    }
    let count = paths
        .iter()
        .filter_map(|path| fs::File::open(path).ok())
        .map(|file| {
            BufReader::new(file)
                .split(b'\n')
                .map_while(Result::ok)
                .filter(|line| line.iter().any(|byte| !byte.is_ascii_whitespace()))
                .count()
        })
        .sum();
    log.count = Some((revisions, count));
    count
}

/// 采集任务快照。重复采集同一任务会覆盖，不累积。
pub fn capture(store: &Store, job: &Job) {
    if let Err(error) = capture_inner(store, job) {
        eprintln!("训练数据采集失败：{error:#}");
    }
}

pub(super) fn remove_snapshot(data: &Path, id: Uuid) -> Result<()> {
    match fs::remove_file(jobs_dir(data).join(format!("{id}.json"))) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

fn capture_inner(store: &Store, job: &Job) -> Result<()> {
    let data = &store.root;
    fs::create_dir_all(jobs_dir(data))?;
    let review = job.manuscript.review.as_ref().map(|review| {
        let counts = review.counts();
        json!({
            "kind": review.kind,
            "counts": {
                "entries": counts.entries,
                "materials": counts.materials,
                "recordings": counts.recordings,
                "figures": counts.figures,
                "words": counts.words,
                "examples": counts.examples,
            },
        })
    });
    let system_input = crate::system_input::load(store, job.id)
        .ok()
        .flatten()
        .map(|state| {
            json!({
                "status": state.status,
                "units": state.units.iter().map(|unit| json!({
                    "id": unit.unit.id,
                    "status": unit.status,
                    "attempts": unit.attempts,
                    "observed_record_id": unit.observed_record_id,
                    "receipt": unit.receipt,
                    "error": unit.error,
                })).collect::<Vec<_>>(),
            })
        });
    let snapshot = json!({
        "captured_at": now(),
        "job": {
            "id": job.id,
            "title": job.manuscript.title,
            "filename": job.manuscript.filename,
            "format": job.manuscript.format,
            "stage": job.stage,
            "generation": job.generation,
        },
        "segments": job.manuscript.segments.iter().map(|segment| json!({
            "id": segment.id,
            "location": segment.location,
            "text": segment.text,
            "kind": segment.kind,
            "included": segment.included,
            "role": segment.voice_role,
            "script": segment.script,
        })).collect::<Vec<_>>(),
        "review": review,
        "audio": job.audio.iter().map(|clip| json!({
            "segment_id": clip.segment_id,
            "duration_ms": clip.duration_ms,
            "sha256": clip.sha256,
            "voices": clip.voices,
        })).collect::<Vec<_>>(),
        "system_input": system_input,
        "error": job.error,
    });
    {
        let _files = store.collection_files.lock().unwrap();
        ensure!(
            store.status(job.id)?.0.version == job.version,
            "任务已变化，请重试"
        );
        write_json(&jobs_dir(data).join(format!("{}.json", job.id)), &snapshot)?;
    }
    record_event(
        store,
        "job_snapshot",
        json!({"job": job.id, "stage": job.stage, "segments": job.manuscript.segments.len(), "audio": job.audio.len()}),
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Grade {
    Eligible,
    Weak,
    Quarantine,
}

fn grade(store: &Store, job: &Job) -> (Grade, Option<CheckedAudio>) {
    if job.error.is_some()
        || !job
            .manuscript
            .segments
            .iter()
            .any(|segment| segment.included)
    {
        return (Grade::Quarantine, None);
    }
    let input_verified = crate::system_input::load(store, job.id)
        .ok()
        .flatten()
        .is_some_and(|state| {
            state.current_for(job)
                && state.status == InputRunStatus::Succeeded
                && !state.units.is_empty()
                && state.units.iter().all(|unit| {
                    unit.status == InputUnitStatus::Confirmed
                        && unit.receipt.as_ref().is_some_and(|receipt| !receipt.manual)
                })
        });
    let mut audio = None;
    if input_verified && matches!(job.stage, Stage::Ready | Stage::Accepted) {
        audio = Some(CheckedAudio {
            generation: job.generation,
            clips: job
                .audio
                .iter()
                .map(|clip| {
                    (
                        clip.segment_id,
                        file_revision(&store.clip_path(job, clip.segment_id)),
                    )
                })
                .collect(),
        });
        if audio_complete(store, job) {
            return (Grade::Eligible, audio);
        }
    }
    if job.manuscript.review.is_some() || !job.audio.is_empty() {
        (Grade::Weak, audio)
    } else {
        (Grade::Quarantine, audio)
    }
}

fn audio_complete(store: &Store, job: &Job) -> bool {
    let included = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| segment.id)
        .collect::<HashSet<_>>();
    if included.is_empty() || job.audio.len() != included.len() {
        return false;
    }
    let mut remaining = included;
    job.audio
        .iter()
        .all(|clip| remaining.remove(&clip.segment_id) && crate::jobs::clip_valid(store, job, clip))
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct GradeCache {
    entries: BTreeMap<Uuid, GradeEntry>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct GradeEntry {
    job_version: u64,
    job_revision: FileRevision,
    input_revision: Option<FileRevision>,
    audio: Option<CheckedAudio>,
    grade: Grade,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CheckedAudio {
    generation: u64,
    clips: Vec<(u32, Option<FileRevision>)>,
}

impl CheckedAudio {
    fn is_current(&self, store: &Store, id: Uuid) -> bool {
        let directory = store.job_dir(id).join(format!("audio-{}", self.generation));
        self.clips.iter().all(|(id, revision)| {
            *revision == file_revision(&directory.join(format!("{id:04}.mp3")))
        })
    }
}

fn grade_cache_path(data: &Path) -> PathBuf {
    root(data).join("grades.json")
}

pub fn status(store: &Store) -> Result<CollectionStatus> {
    let data = &store.root;
    let mut status = CollectionStatus::default();
    let mut cache = read_json::<GradeCache>(&grade_cache_path(data)).unwrap_or_default();
    let mut changed = false;
    let mut present = HashSet::new();
    for (id, version) in store.job_versions() {
        let job_revision = file_revision(&store.job_path(id));
        let input_revision = file_revision(&crate::system_input::state_path(store, id));
        let cached = cache
            .entries
            .get(&id)
            .filter(|entry| {
                entry.job_version == version
                    && job_revision == Some(entry.job_revision)
                    && entry.input_revision == input_revision
                    && entry
                        .audio
                        .as_ref()
                        .is_none_or(|audio| audio.is_current(store, id))
            })
            .map(|entry| entry.grade);
        let grade = match cached {
            Some(grade) => grade,
            None => {
                let job = match store.read(id) {
                    Ok(job) => job,
                    Err(error) if matches!(error.kind, ErrorKind::NotFound) => continue,
                    Err(error) => return Err(error.into()),
                };
                let (grade, audio) = grade(store, &job);
                if let Some(job_revision) = job_revision {
                    cache.entries.insert(
                        id,
                        GradeEntry {
                            job_version: job.version,
                            job_revision,
                            input_revision,
                            audio,
                            grade,
                        },
                    );
                    changed = true;
                }
                grade
            }
        };
        present.insert(id);
        status.tasks += 1;
        status.automation_events += crate::automation::workflow::event_count(store, id)?;
        match grade {
            Grade::Eligible => status.eligible += 1,
            Grade::Weak => status.weak += 1,
            Grade::Quarantine => status.quarantine += 1,
        }
    }
    let before = cache.entries.len();
    cache.entries.retain(|id, _| present.contains(id));
    if (changed || cache.entries.len() != before)
        && let Err(error) = fs::create_dir_all(root(data))
            .map_err(anyhow::Error::from)
            .and_then(|_| write_cache_json(&grade_cache_path(data), &cache))
    {
        eprintln!("无法保存采集分级缓存：{error:#}");
    }
    status.events = count_events(store);
    status.bytes = directory_size(&root(data));
    let index = export_index(data);
    status.exports = index.len();
    status.exports_recent = index.into_iter().rev().take(5).collect();
    Ok(status)
}

fn directory_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => directory_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn export_index(data: &Path) -> Vec<CollectionExport> {
    let path = exports_dir(data).join("index.json");
    read_json::<Vec<CollectionExport>>(&path).unwrap_or_default()
}

pub fn export(store: &Store, full: bool) -> Result<CollectionExport, ServiceError> {
    let data = &store.root;
    let mut jobs = store.all_jobs()?;
    jobs.retain(|job| full || !job.archived);
    if jobs.is_empty() {
        return Err(ServiceError::conflict("还没有可导出的采集数据"));
    }
    for job in jobs.iter().filter(|_| full) {
        capture_inner(store, job).map_err(|error| {
            let text = error.to_string();
            if text.contains("任务已变化") || text.contains("任务不存在") {
                ServiceError::conflict("导出期间任务已变化，请重试")
            } else {
                ServiceError::internal(error)
            }
        })?;
    }
    fs::create_dir_all(exports_dir(data)).map_err(ServiceError::internal)?;
    let id = format!("{}-{}", now(), Uuid::new_v4().simple());
    let zip_path = exports_dir(data).join(format!("{id}.zip"));
    let staged = exports_dir(data).join(format!(".{id}.part"));
    let mut cleanup = PartCleanup::new(staged.clone());
    let file = BufWriter::new(crate::store::private_file(&staged).map_err(ServiceError::internal)?);
    (|| -> Result<()> {
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut manifest = Vec::new();
        for job in jobs.iter().filter(|_| full) {
            let name = format!("jobs/{}.json", job.id);
            add_file(
                &mut zip,
                &mut manifest,
                name,
                &jobs_dir(data).join(format!("{}.json", job.id)),
                options,
            )?;
        }
        let mut training = Vec::new();
        let mut decision_labels = Vec::new();
        for job in &jobs {
            let prefix = format!("jobs/{}", job.id);
            let source = store.source_path(job.id, job.manuscript.format);
            let source_sha256 = crate::speech::sha256_file(&source)?;
            if full {
                add_file(
                    &mut zip,
                    &mut manifest,
                    format!("{prefix}/job.json"),
                    &store.job_path(job.id),
                    options,
                )?;
                let layout = store.review_layout_path(job.id);
                if layout.is_file() {
                    add_file(
                        &mut zip,
                        &mut manifest,
                        format!("{prefix}/review-layout.json"),
                        &layout,
                        options,
                    )?;
                }
                add_file(
                    &mut zip,
                    &mut manifest,
                    format!("{prefix}/source.{}", job.manuscript.format.extension()),
                    &source,
                    options,
                )?;
                let input = crate::system_input::state_path(store, job.id);
                if input.is_file() {
                    add_file(
                        &mut zip,
                        &mut manifest,
                        format!("{prefix}/system-input.json"),
                        &input,
                        options,
                    )?;
                }
            }
            {
                let normalized: Vec<String> = job
                    .manuscript
                    .segments
                    .iter()
                    .map(|segment| {
                        segment
                            .text
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect();
                let source_text_sha256 = sha256(&serde_json::to_vec(&normalized)?);
                let snapshot = crate::automation::workflow::export_data(
                    store,
                    job.id,
                    &source_text_sha256,
                    &mut decision_labels,
                    full,
                )?;
                training.push(json!({
                    "job": job.id,
                    "source_sha256": source_sha256,
                    "source_text_sha256": source_text_sha256,
                    "review_kind": job.manuscript.review.as_ref().map(|review| review.kind),
                    "grade": grade(store, job).0,
                    "decision_examples": snapshot.decision_examples,
                    "coverage": snapshot.coverage,
                }));
                if let Some(bytes) = snapshot.journal {
                    add_bytes(
                        &mut zip,
                        &mut manifest,
                        &format!("{prefix}/automation.json"),
                        &bytes,
                        options,
                    )?;
                }
                for (name, path) in snapshot.files {
                    add_file(
                        &mut zip,
                        &mut manifest,
                        format!("{prefix}/{name}"),
                        &path,
                        options,
                    )?;
                }
            }
            for clip in job.audio.iter().filter(|_| full) {
                let path = store.clip_path(job, clip.segment_id);
                add_file(
                    &mut zip,
                    &mut manifest,
                    format!(
                        "{prefix}/audio/{}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    &path,
                    options,
                )?;
            }
        }
        if full {
            let _events = store.collection_events.lock().unwrap();
            for name in EVENT_FILES {
                let path = root(data).join(name);
                if path.is_file() {
                    add_file(&mut zip, &mut manifest, name.into(), &path, options)?;
                }
            }
        }
        let coverage = serde_json::to_vec(&json!({
            "version": 2,
            "decision_contract": crate::automation::DECISION_CONTRACT,
            "tasks": training,
        }))?;
        for (name, data) in [
            ("training/coverage.json", coverage),
            ("training/decisions.jsonl", decision_labels),
        ] {
            add_bytes(&mut zip, &mut manifest, name, &data, options)?;
        }
        let manifest_bytes = serde_json::to_vec_pretty(&json!({
            "version": 3,
            "scope": if full {"full"}else{"training"},
            "tasks": jobs.len(),
            "files": manifest,
        }))?;
        zip.start_file("manifest.json", options)?;
        zip.write_all(&manifest_bytes)?;
        let mut writer = zip.finish()?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    })()
    .map_err(ServiceError::internal)?;
    let hash = crate::speech::sha256_file(&staged).map_err(ServiceError::internal)?;
    let _files = store.collection_files.lock().unwrap();
    if jobs.iter().any(|job| {
        !store
            .status(job.id)
            .is_ok_and(|(p, _)| p.version == job.version)
    }) {
        return Err(ServiceError::conflict("导出期间任务已变化，请重试"));
    }
    fs::rename(&staged, &zip_path).map_err(ServiceError::internal)?;
    cleanup.disarm();
    let record = CollectionExport {
        id,
        created_at: now(),
        bytes: fs::metadata(&zip_path)
            .map_err(ServiceError::internal)?
            .len(),
        sha256: hash,
        tasks: jobs.len(),
    };
    let mut index = export_index(data);
    index.push(record.clone());
    let stale: Vec<_> = if index.len() > MAX_KEPT_EXPORTS {
        index.drain(..index.len() - MAX_KEPT_EXPORTS).collect()
    } else {
        Vec::new()
    };
    write_json(&exports_dir(data).join("index.json"), &index).map_err(ServiceError::internal)?;
    for old in stale {
        let _ = fs::remove_file(exports_dir(data).join(format!("{}.zip", old.id)));
    }
    record_event(
        store,
        "export",
        json!({"tasks": record.tasks, "bytes": record.bytes}),
    )
    .map_err(ServiceError::internal)?;
    Ok(record)
}

fn add_bytes<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    manifest: &mut Vec<Value>,
    name: &str,
    data: &[u8],
    options: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(name, options)?;
    zip.write_all(data)?;
    manifest.push(json!({"name": name, "bytes": data.len(), "sha256": sha256(data)}));
    Ok(())
}

fn add_file<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    manifest: &mut Vec<Value>,
    name: String,
    path: &Path,
    options: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(&name, options)?;
    let mut source = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        zip.write_all(&buffer[..read])?;
        digest.update(&buffer[..read]);
        bytes += read as u64;
    }
    let sha256: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    manifest.push(json!({"name": name, "sha256": sha256, "bytes": bytes}));
    Ok(())
}

pub fn export_path(store: &Store, id: &str) -> Result<PathBuf, ServiceError> {
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.chars().any(char::is_control)
    {
        return Err(ServiceError::invalid("导出编号无效"));
    }
    let path = exports_dir(&store.root).join(format!("{id}.zip"));
    if !path.is_file() {
        return Err(ServiceError::not_found("找不到这次导出的数据包"));
    }
    Ok(path)
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{Manuscript, SourceFormat};

    fn job(stage: Stage, audio: usize, error: Option<&str>) -> Job {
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
                segments: vec![wordtts_protocol::Segment {
                    id: 1,
                    location: "p1".into(),
                    text: "Hello".into(),
                    language: wordtts_protocol::Language::English,
                    kind: wordtts_protocol::SegmentKind::Text,
                    included: true,
                    filename_stem: None,
                    voice_role: None,
                    script: Vec::new(),
                }],
                review: None,
            },
            settings: Default::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: vec![wordtts_protocol::AudioClip {
                origin: wordtts_protocol::ClipOrigin::Synthesized,
                segment_id: 1,
                duration_ms: 100,
                bytes: 3,
                peaks: vec![1],
                format: wordtts_protocol::AudioFormat::Mp3,
                sha256: None,
                voices: Vec::new(),
            }]
            .into_iter()
            .take(audio)
            .collect(),
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn grades_jobs_by_training_readiness() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        assert_eq!(
            grade(&store, &job(Stage::Failed, 1, Some("失败"))).0,
            Grade::Quarantine
        );
        assert_eq!(
            grade(&store, &job(Stage::Draft, 0, None)).0,
            Grade::Quarantine
        );
        assert_eq!(grade(&store, &job(Stage::Ready, 1, None)).0, Grade::Weak);
    }

    #[test]
    fn status_caches_older_jobs_without_a_collection_directory() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let job = job(Stage::Ready, 1, None);
        store.create(&job, Vec::new(), None, None)?;
        assert!(!root(&store.root).exists());

        assert_eq!(status(&store)?.weak, 1);
        let cache: GradeCache = read_json(&grade_cache_path(&store.root))?;
        assert_eq!(cache.entries[&job.id].grade, Grade::Weak);
        Ok(())
    }

    #[test]
    fn capture_and_export_bundle() -> Result<()> {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().to_path_buf()).unwrap();
        let job = job(Stage::Failed, 1, None);
        let source = directory.path().join("source.docx");
        fs::write(&source, b"docx")?;
        store
            .create(&job, Vec::new(), None, Some((&source, SourceFormat::Docx)))
            .unwrap();
        fs::create_dir_all(store.generation_dir(&job)).unwrap();
        fs::write(store.clip_path(&job, 1), b"mp3").unwrap();
        capture(&store, &job);
        let status = status(&store).unwrap();
        assert_eq!(status.tasks, 1);
        assert!(status.events >= 1);
        let record = export(&store, true).unwrap();
        assert!(record.bytes > 0);
        assert!(export_path(&store, &record.id).unwrap().exists());
        let zip = fs::read(export_path(&store, &record.id).unwrap()).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
        assert!(archive.by_name("manifest.json").is_ok());
        assert!(archive.by_name("jobs/").is_err());
        let minimal = export(&store, false)?;
        let zip = zip::ZipArchive::new(fs::File::open(export_path(&store, &minimal.id)?)?)?;
        assert_eq!(zip.len(), 3);
        assert!(zip.file_names().all(|name| {
            name.is_ok_and(|name| name == "manifest.json" || name.starts_with("training/"))
        }));
        Ok(())
    }

    #[test]
    fn export_fails_without_leaving_a_partial_package_when_audio_is_missing() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let job = job(Stage::Ready, 1, None);
        let source = directory.path().join("source.docx");
        fs::write(&source, b"docx")?;
        store.create(&job, Vec::new(), None, Some((&source, SourceFormat::Docx)))?;
        assert!(export(&store, true).is_err());
        assert_eq!(fs::read_dir(exports_dir(&store.root))?.count(), 0);
        Ok(())
    }

    #[test]
    fn audio_complete_requires_exact_segment_coverage_and_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let mut job = job(Stage::Ready, 1, None);
        job.audio[0].sha256 = Some(sha256(b"mp3"));
        let source = directory.path().join("source.docx");
        fs::write(&source, b"docx")?;
        store.create(&job, Vec::new(), None, Some((&source, SourceFormat::Docx)))?;
        assert!(!audio_complete(&store, &job));
        fs::create_dir_all(store.generation_dir(&job))?;
        fs::write(store.clip_path(&job, 1), b"mp3")?;
        assert!(audio_complete(&store, &job));
        job.audio[0].segment_id = 2;
        assert!(!audio_complete(&store, &job));
        Ok(())
    }

    #[test]
    fn export_prunes_older_packages_and_cleanup_removes_orphaned_parts() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let job = job(Stage::Ready, 1, None);
        let source = directory.path().join("source.docx");
        fs::write(&source, b"docx")?;
        store.create(&job, Vec::new(), None, Some((&source, SourceFormat::Docx)))?;
        fs::create_dir_all(store.generation_dir(&job))?;
        fs::write(store.clip_path(&job, 1), b"mp3")?;

        let mut ids = Vec::new();
        for _ in 0..7 {
            ids.push(export(&store, false)?.id);
        }
        assert_eq!(export_index(&store.root).len(), MAX_KEPT_EXPORTS);
        for old in &ids[..2] {
            let err = export_path(&store, old).unwrap_err();
            assert!(matches!(err.kind, ErrorKind::NotFound));
        }
        for kept in &ids[2..] {
            assert!(export_path(&store, kept)?.is_file());
        }
        let invalid = export_path(&store, "../escape").unwrap_err();
        assert!(matches!(invalid.kind, ErrorKind::InvalidInput));

        let orphan = exports_dir(&store.root).join(".orphan.part");
        fs::write(&orphan, b"partial")?;
        cleanup_stale(&store.root);
        assert!(!orphan.exists());
        Ok(())
    }
}
