use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wordtts_protocol::{Job, Stage, VoiceSettings};

use crate::audio_import;
use crate::source;
use crate::store::{Store, now};

pub fn import_session(session: &Path, root: &Path) -> Result<Uuid> {
    let session = session.canonicalize().context("找不到旧版任务目录")?;
    let progress = read_json(&session.join("progress.json"));
    let parsed = read_json(&session.join("parsed.json"));
    let history = read_json(&session.join("history.json"));
    ensure!(
        progress.is_some() || parsed.is_some() || history.is_some(),
        "这个目录里没有可迁移的旧版任务"
    );
    let session_id = history
        .as_ref()
        .and_then(|history| history.get("session_id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            session
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let key = Sha256::digest(session_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(32)
        .collect::<String>();
    fs::create_dir_all(root)?;
    let store = Store::open(root.to_path_buf())?;
    for entry in fs::read_dir(root.join("jobs"))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let marker = entry.path().join("legacy-session");
        if fs::read_to_string(marker).ok().as_deref() == Some(key.as_str())
            && let Ok(id) = entry.file_name().to_string_lossy().parse::<Uuid>()
        {
            return Ok(id);
        }
    }

    let source_name = ["source_path", "source_file", "source_filename"]
        .iter()
        .find_map(|field| {
            progress
                .as_ref()
                .and_then(|value| value.get(*field))
                .and_then(Value::as_str)
                .or_else(|| {
                    history
                        .as_ref()
                        .and_then(|value| value.get(*field))
                        .and_then(Value::as_str)
                })
        })
        .context("旧版任务没有记录源文档")?;
    let source_path = find_source(&session, Path::new(source_name))
        .with_context(|| format!("找不到旧版源文档：{source_name}"))?;
    let filename = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("源文档文件名无法读取")?
        .to_owned();
    let format = source::format(&filename).context("旧版源文档不是 DOCX 或 XLSX")?;
    let parsed_source = source::parse(&source_path, filename.clone(), format)?;
    let items = legacy_items(progress.as_ref(), parsed.as_ref(), history.as_ref());
    let mut manuscript = parsed_source.manuscript;
    let mut audio_paths = Vec::new();
    let segment_count = manuscript.segments.len();
    let mut matched = HashSet::new();
    for (index, segment) in manuscript.segments.iter_mut().enumerate() {
        let target = normalize(&segment.text);
        let matched_index = items
            .iter()
            .enumerate()
            .find(|(item_index, item)| {
                !matched.contains(item_index) && normalize(&item_text(item)) == target
            })
            .map(|(item_index, _)| item_index)
            .or_else(|| {
                (items.len() == segment_count && !matched.contains(&index)).then_some(index)
            });
        let item = matched_index.map(|item_index| {
            matched.insert(item_index);
            items[item_index]
        });
        let filename = item.and_then(legacy_filename);
        let audio = filename.and_then(|name| {
            let path = session.join("audio").join(name);
            path.is_file().then_some(path)
        });
        segment.included = audio.is_some();
        if let Some(path) = audio {
            audio_paths.push(path);
        }
    }
    let job = Job {
        id: Uuid::now_v7(),
        created_at: now(),
        version: 1,
        stage: Stage::Draft,
        archived: false,
        manuscript,
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 0,
        generation_paused: false,
        generation_stopped: false,
        approval: None,
        audio: Vec::new(),
        error: None,
    };
    store.create(
        &job,
        parsed_source.images,
        parsed_source.pages,
        Some((&source_path, format)),
    )?;
    let finalize = (|| -> Result<()> {
        // 先写标记再导入音频：失败时任务仍是 Draft，回滚可以干净删除。
        fs::write(store.job_dir(job.id).join("legacy-session"), key)?;
        if !audio_paths.is_empty() {
            fs::create_dir_all(root.join("staging"))?;
            let temporary = tempfile::tempdir()?;
            let archive = temporary.path().join("recordings.zip");
            write_archive(&archive, &audio_paths)?;
            let recordings = audio_import::Recordings::default();
            let batch = recordings.start(&store, &job)?;
            batch.import_legacy(&store, &job, &archive)?;
        }
        Ok(())
    })();
    if let Err(error) = finalize {
        let _ = store.delete(job.id, job.version);
        return Err(error);
    }
    Ok(job.id)
}

fn read_json(path: &Path) -> Option<Value> {
    let file = File::open(path).ok()?;
    serde_json::from_reader(BufReader::new(file)).ok()
}

fn find_source(session: &Path, source: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if source.is_absolute() {
        candidates.push(source.to_path_buf());
    }
    candidates.push(session.join(source));
    candidates.push(session.join("source").join(source));
    candidates.push(session.parent()?.join(source));
    candidates.into_iter().find(|path| path.is_file())
}

fn legacy_items<'a>(
    progress: Option<&'a Value>,
    parsed: Option<&'a Value>,
    history: Option<&'a Value>,
) -> Vec<&'a Value> {
    if let Some(items) = progress
        .and_then(|value| value.get("items"))
        .and_then(Value::as_array)
    {
        return items.iter().collect();
    }
    if let Some(groups) = parsed.and_then(Value::as_array) {
        let items = groups
            .iter()
            .filter_map(|group| group.get("items"))
            .filter_map(Value::as_array)
            .flatten()
            .collect::<Vec<_>>();
        if !items.is_empty() {
            return items;
        }
    }
    history
        .and_then(|value| value.get("files"))
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default()
}

fn item_text(item: &Value) -> String {
    ["text", "content"]
        .iter()
        .find_map(|field| item.get(*field))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn legacy_filename(item: &Value) -> Option<&str> {
    ["filename", "audio_filename", "output_filename", "file_name"]
        .iter()
        .find_map(|field| item.get(*field))
        .and_then(Value::as_str)
        .map(Path::new)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn write_archive(path: &Path, files: &[PathBuf]) -> Result<()> {
    let mut zip = zip::ZipWriter::new(BufWriter::new(File::create(path)?));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (index, source) in files.iter().enumerate() {
        let extension = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("mp3");
        zip.start_file(format!("{}.{}", index + 1, extension), options)?;
        let mut input = BufReader::new(File::open(source)?);
        std::io::copy(&mut input, &mut zip)?;
    }
    zip.finish()?.flush()?;
    Ok(())
}
