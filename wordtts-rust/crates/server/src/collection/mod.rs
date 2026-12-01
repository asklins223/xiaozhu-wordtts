//! 本机训练数据采集：任务快照、生命周期事件、可用性分级与数据包导出。

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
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

use crate::store::{Store, now, read_json, write_json};

fn root(data: &Path) -> PathBuf {
    data.join("collection")
}

fn jobs_dir(data: &Path) -> PathBuf {
    root(data).join("jobs")
}

fn exports_dir(data: &Path) -> PathBuf {
    root(data).join("exports")
}

fn events_path(data: &Path) -> PathBuf {
    root(data).join("events.jsonl")
}

pub fn record_event(data: &Path, kind: &str, payload: Value) -> Result<()> {
    fs::create_dir_all(root(data))?;
    let line = json!({
        "at": now(),
        "kind": kind,
        "payload": payload,
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_path(data))?;
    writeln!(file, "{line}")?;
    Ok(())
}

/// 采集任务快照。重复采集同一任务会覆盖，不累积。
pub fn capture(store: &Store, job: &Job) {
    if let Err(error) = capture_inner(store, job) {
        eprintln!("训练数据采集失败：{error:#}");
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
    write_json(&jobs_dir(data).join(format!("{}.json", job.id)), &snapshot)?;
    record_event(
        data,
        "job_snapshot",
        json!({"job": job.id, "stage": job.stage, "segments": job.manuscript.segments.len(), "audio": job.audio.len()}),
    )?;
    Ok(())
}

/// 可用性分级：eligible（音频齐全且系统录入全部回读确认）、weak（已有解析但未完成）、
/// quarantine（有错误或没有任何可训练数据）。
pub fn grade(store: &Store, job: &Job) -> &'static str {
    let included = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .count();
    let input_verified = crate::system_input::load(store, job.id)
        .ok()
        .flatten()
        .is_some_and(|state| {
            state.status == InputRunStatus::Succeeded
                && !state.units.is_empty()
                && state.units.iter().all(|unit| {
                    unit.status == InputUnitStatus::Confirmed
                        && unit.receipt.as_ref().is_some_and(|receipt| !receipt.manual)
                })
        });
    if job.error.is_some() || included == 0 {
        return "quarantine";
    }
    if input_verified
        && audio_complete(store, job)
        && matches!(job.stage, Stage::Ready | Stage::Accepted)
    {
        return "eligible";
    }
    if job.manuscript.review.is_some() || !job.audio.is_empty() {
        "weak"
    } else {
        "quarantine"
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
    let mut seen = HashSet::new();
    job.audio.iter().all(|clip| {
        if !included.contains(&clip.segment_id) || !seen.insert(clip.segment_id) {
            return false;
        }
        let Some(expected) = clip.sha256.as_deref() else {
            return false;
        };
        fs::read(store.clip_path(job, clip.segment_id))
            .is_ok_and(|bytes| bytes.len() as u64 == clip.bytes && sha256(&bytes) == expected)
    })
}

pub fn status(store: &Store) -> Result<CollectionStatus> {
    let data = &store.root;
    let mut status = CollectionStatus::default();
    for job in store.all_jobs()? {
        status.tasks += 1;
        match grade(store, &job) {
            "eligible" => status.eligible += 1,
            "weak" => status.weak += 1,
            _ => status.quarantine += 1,
        }
    }
    if let Ok(events) = fs::read_to_string(events_path(data)) {
        status.events = events
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
    }
    status.bytes = directory_size(&root(data));
    status.exports = export_index(data).len();
    status.exports_recent = export_index(data).into_iter().rev().take(5).collect();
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

pub fn export(store: &Store) -> Result<CollectionExport> {
    let data = &store.root;
    let jobs = store.all_jobs()?;
    ensure!(!jobs.is_empty(), "还没有可导出的采集数据");
    for job in &jobs {
        capture_inner(store, job)?;
    }
    fs::create_dir_all(exports_dir(data))?;
    let id = format!("{}-{}", now(), Uuid::new_v4().simple());
    let zip_path = exports_dir(data).join(format!("{id}.zip"));
    let staged = exports_dir(data).join(format!(".{id}.part"));
    let file = fs::File::create(&staged)?;
    let result = (|| -> Result<()> {
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut manifest = Vec::new();
        for job in &jobs {
            let name = format!("jobs/{}.json", job.id);
            add_file(
                &mut zip,
                &mut manifest,
                name,
                &jobs_dir(data).join(format!("{}.json", job.id)),
                options,
            )?;
        }
        for job in &jobs {
            let prefix = format!("jobs/{}", job.id);
            add_file(
                &mut zip,
                &mut manifest,
                format!("{prefix}/job.json"),
                &store.job_dir(job.id).join("job.json"),
                options,
            )?;
            let source = store.source_path(job.id, job.manuscript.format);
            add_file(
                &mut zip,
                &mut manifest,
                format!("{prefix}/source.{}", job.manuscript.format.extension()),
                &source,
                options,
            )?;
            let input = store.job_dir(job.id).join("system-input.json");
            if input.is_file() {
                add_file(
                    &mut zip,
                    &mut manifest,
                    format!("{prefix}/system-input.json"),
                    &input,
                    options,
                )?;
            }
            for clip in &job.audio {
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
        if events_path(data).exists() {
            add_file(
                &mut zip,
                &mut manifest,
                "events.jsonl".into(),
                &events_path(data),
                options,
            )?;
        }
        let manifest_bytes = serde_json::to_vec_pretty(&json!({
            "version": 2,
            "tasks": jobs.len(),
            "files": manifest,
        }))?;
        zip.start_file("manifest.json", options)?;
        zip.write_all(&manifest_bytes)?;
        zip.finish()?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(staged);
        return Err(error);
    }
    fs::rename(&staged, &zip_path)?;
    let record = CollectionExport {
        id,
        created_at: now(),
        bytes: fs::metadata(&zip_path)?.len(),
        sha256: crate::speech::sha256_file(&zip_path)?,
        tasks: jobs.len(),
    };
    let mut index = export_index(data);
    index.push(record.clone());
    write_json(&exports_dir(data).join("index.json"), &index)?;
    record_event(
        data,
        "export",
        json!({"tasks": record.tasks, "bytes": record.bytes}),
    )?;
    Ok(record)
}

fn add_file(
    zip: &mut ZipWriter<fs::File>,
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

pub fn export_path(store: &Store, id: &str) -> Result<PathBuf> {
    ensure!(!id.contains('/') && !id.contains('\\'), "导出编号无效");
    let path = exports_dir(&store.root).join(format!("{id}.zip"));
    ensure!(path.exists(), "找不到这次导出的数据包");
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
            audio: vec![wordtts_protocol::AudioClip {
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
            grade(&store, &job(Stage::Failed, 1, Some("失败"))),
            "quarantine"
        );
        assert_eq!(grade(&store, &job(Stage::Draft, 0, None)), "quarantine");
        assert_eq!(grade(&store, &job(Stage::Ready, 1, None)), "weak");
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
        let record = export(&store).unwrap();
        assert!(record.bytes > 0);
        assert!(export_path(&store, &record.id).unwrap().exists());
        let zip = fs::read(export_path(&store, &record.id).unwrap()).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
        assert!(archive.by_name("manifest.json").is_ok());
        assert!(archive.by_name("jobs/").is_err());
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
        assert!(export(&store).is_err());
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
}
