mod association;
mod batch;
mod continuous;
mod matching;
pub(crate) mod recognition;

pub(super) use batch::Recordings;

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use wordtts_protocol::{
    AudioClip, AudioFormat, Job, MAX_RECORDING_FILE_BYTES, MAX_RECORDING_FILES,
    MAX_RECORDING_TOTAL_BYTES, Stage,
};

use crate::error::ServiceError;
use crate::speech;
use crate::store::Store;

struct ImportFile {
    name: String,
    path: PathBuf,
}

pub(super) fn check_draft(job: &Job) -> Result<(), ServiceError> {
    if job.stage != Stage::Draft || !job.audio.is_empty() {
        return Err(ServiceError::conflict(
            "只有尚未生成音频的任务可以导入已有音频",
        ));
    }
    Ok(())
}

fn publish(
    store: &Store,
    job: &Job,
    encoded: &Path,
    clips: Vec<AudioClip>,
) -> Result<Job, ServiceError> {
    let automation = crate::automation::workflow::manual(store, job.id)?;
    let mut moved_to = None;
    let result = store.modify(job.id, Some(job.version), |latest| {
        check_draft(latest)?;
        latest.generation += 1;
        let destination = store.generation_dir(latest);
        // An interrupted final save can leave this generation on disk without a job reference.
        if destination.exists() {
            fs::remove_dir_all(&destination).map_err(ServiceError::internal)?;
        }
        fs::rename(encoded, &destination).map_err(ServiceError::internal)?;
        moved_to = Some(destination);
        // 匹配和编码全部成功后，选段和音频随同一版本一起发布。
        for (to, from) in latest
            .manuscript
            .segments
            .iter_mut()
            .zip(&job.manuscript.segments)
        {
            to.included = from.included;
        }
        latest.audio = clips;
        latest.approval = None;
        latest.stage = Stage::Ready;
        latest.generation_paused = false;
        latest.error = None;
        Ok(())
    });
    drop(automation);
    if result.is_err()
        && let Some(destination) = moved_to
    {
        let _ = fs::remove_dir_all(destination);
    }
    if let Ok(updated_job) = &result {
        crate::collection::capture(store, updated_job);
    }
    result
}

fn encode_clip(wav: &Path, encoded: &Path, segment_id: u32) -> Result<AudioClip> {
    let mut clip = speech::verify_audio(wav, segment_id)?;
    let mp3 = encoded.join(format!("{segment_id:04}.mp3"));
    speech::encode_mp3(wav, &mp3)?;
    clip.origin = wordtts_protocol::ClipOrigin::Imported;
    clip.format = AudioFormat::Mp3;
    clip.bytes = mp3.metadata()?.len();
    clip.sha256 = Some(speech::sha256_file(&mp3)?);
    Ok(clip)
}

fn extract(
    archive: &Path,
    destination: &Path,
    mut check_active: impl FnMut() -> Result<()>,
) -> Result<Vec<ImportFile>> {
    let file = File::open(archive).context("无法读取音频压缩包")?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).context("音频压缩包格式错误")?;
    let mut files = Vec::new();
    let mut total = 0_u64;
    let mut buffer = vec![0_u8; 256 * 1024];
    for index in 0..zip.len() {
        check_active()?;
        let mut entry = zip.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name()?;
        let components = raw_name.as_ref().split(['/', '\\']);
        if components.clone().any(|part| part == "__MACOSX") {
            continue;
        }
        let Some(name) = components.last().map(str::to_owned) else {
            continue;
        };
        if name.starts_with("._") || !audio_extension(&name) {
            continue;
        }
        ensure!(
            files.len() < MAX_RECORDING_FILES,
            "音频文件数量超过 {MAX_RECORDING_FILES} 个"
        );
        let size = entry.size();
        ensure!(size <= MAX_RECORDING_FILE_BYTES, "单个音频文件超过 512 MB");
        total = total.saturating_add(size);
        ensure!(total <= MAX_RECORDING_TOTAL_BYTES, "音频总大小超过 4 GB");
        let extension = Path::new(&name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("audio");
        let path = destination.join(format!("{index:04}.{extension}"));
        let mut target = BufWriter::new(File::create(&path)?);
        let mut copied = 0;
        loop {
            check_active()?;
            let bytes = entry.read(&mut buffer)?;
            if bytes == 0 {
                break;
            }
            copied += bytes as u64;
            ensure!(copied <= size, "压缩包中的音频大小不符");
            target.write_all(&buffer[..bytes])?;
        }
        ensure!(copied == size, "压缩包中的音频大小不符");
        target.flush()?;
        files.push(ImportFile { name, path });
    }
    ensure!(!files.is_empty(), "压缩包里没有可导入的音频");
    files.sort_by(|left, right| natural_cmp(&left.name, &right.name));
    Ok(files)
}

fn audio_extension(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            ["mp3", "wav", "m4a", "aac", "ogg", "opus", "flac"]
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

fn trailing_number(name: &str) -> Option<usize> {
    let stem = Path::new(name).file_stem()?.to_str()?;
    let digits = stem
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>();
    if digits.is_empty() {
        return None;
    }
    digits.into_iter().rev().collect::<String>().parse().ok()
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let mut left = left.chars().peekable();
    let mut right = right.chars().peekable();
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let mut a_digits = String::new();
                let mut b_digits = String::new();
                while left.peek().is_some_and(|value| value.is_ascii_digit()) {
                    a_digits.push(left.next().unwrap());
                }
                while right.peek().is_some_and(|value| value.is_ascii_digit()) {
                    b_digits.push(right.next().unwrap());
                }
                let a_number = a_digits.trim_start_matches('0');
                let b_number = b_digits.trim_start_matches('0');
                let order = a_number
                    .len()
                    .cmp(&b_number.len())
                    .then_with(|| a_number.cmp(b_number));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(a), Some(b)) => {
                let order = a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                left.next();
                right.next();
            }
        }
    }
}
