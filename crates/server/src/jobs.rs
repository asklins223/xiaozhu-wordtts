use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{Result, ensure};
use sha2::Digest;
use uuid::Uuid;
use wordtts_protocol::{
    ClipVoice, GenerateRequest, Job, Stage, Voice, VoiceSettings, VoiceSettingsRequest, VoiceSlot,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::speech::composite;
use crate::store::{FileRevision, Store, file_revision, private_file};
use crate::{error::ServiceError, speech};

mod reuse;

const MAX_EXPORT_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Eq, PartialEq)]
struct ExportValidation {
    zip_revision: FileRevision,
    clips: Vec<(u32, FileRevision, String)>,
}

struct ExportCache {
    tick: u64,
    entries: HashMap<(Uuid, u64), (u64, ExportValidation)>,
}

static EXPORT_CACHE: OnceLock<Mutex<ExportCache>> = OnceLock::new();

fn export_cache() -> &'static Mutex<ExportCache> {
    EXPORT_CACHE.get_or_init(|| {
        Mutex::new(ExportCache {
            tick: 0,
            entries: HashMap::new(),
        })
    })
}

pub(crate) fn clear_export_cache(id: Uuid) {
    if let Ok(mut cache) = export_cache().lock() {
        cache.entries.retain(|(job, _), _| *job != id);
    }
}

fn cache_export_validation(id: Uuid, generation: u64, validation: ExportValidation) {
    if let Ok(mut cache) = export_cache().lock() {
        cache.tick = cache.tick.wrapping_add(1);
        let tick = cache.tick;
        if cache.entries.len() >= MAX_EXPORT_CACHE_ENTRIES
            && !cache.entries.contains_key(&(id, generation))
            && let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(key, _)| *key)
        {
            cache.entries.remove(&oldest);
        }
        cache.entries.insert((id, generation), (tick, validation));
    }
}

static LIVE_PROGRESS: OnceLock<Mutex<HashMap<(Uuid, u64), (f64, String)>>> = OnceLock::new();

fn live_map() -> &'static Mutex<HashMap<(Uuid, u64), (f64, String)>> {
    LIVE_PROGRESS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct LiveProgressGuard(Uuid);

impl Drop for LiveProgressGuard {
    fn drop(&mut self) {
        clear_live_progress(self.0);
    }
}

pub(crate) fn set_live_progress(id: Uuid, generation: u64, processed: f64, phase: String) {
    if let Ok(mut map) = live_map().lock() {
        map.insert((id, generation), (processed, phase));
    }
}

pub(crate) fn live_progress(id: Uuid, generation: u64) -> Option<(f64, String)> {
    live_map().lock().ok()?.get(&(id, generation)).cloned()
}

pub(crate) fn clear_live_progress(id: Uuid) {
    if let Ok(mut map) = live_map().lock() {
        map.retain(|(job, _), _| *job != id);
    }
}

pub fn prepare(
    store: &Store,
    id: Uuid,
    request: GenerateRequest,
    voices: &[Voice],
) -> Result<Job, ServiceError> {
    let job = store.read(id)?;
    let (job, resume_generation) = preview(store, job, request, voices)?;
    commit_preview(store, job, resume_generation)
}

pub(crate) fn commit_preview(
    store: &Store,
    job: Job,
    resume_generation: bool,
) -> Result<Job, ServiceError> {
    let version = job.version;
    let id = job.id;
    if job.stage != Stage::Generating {
        return Ok(job);
    }
    let _input = store.input_write.lock().unwrap();
    ensure_input_idle(store, id)?;
    let job = store.modify(id, Some(version), |latest| {
        if !resume_generation {
            reuse::seed(store, latest, &job).map_err(ServiceError::internal)?;
        }
        *latest = job;
        Ok(())
    })?;
    clear_live_progress(id);
    Ok(job)
}

pub(crate) fn preview(
    store: &Store,
    mut job: Job,
    request: GenerateRequest,
    voices: &[Voice],
) -> Result<(Job, bool), ServiceError> {
    use wordtts_protocol::GenerationIntent;
    if job.version != request.expected_version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    if !matches!(
        job.stage,
        Stage::Draft | Stage::Failed | Stage::Ready | Stage::Accepted
    ) {
        return Err(ServiceError::conflict("当前任务无法重新生成"));
    }
    validate_voice_settings(&request.settings)?;
    if request.segments.len() != job.manuscript.segments.len()
        || request
            .segments
            .iter()
            .zip(&job.manuscript.segments)
            .any(|(edit, segment)| edit.id != segment.id)
    {
        return Err(ServiceError::invalid("段落选择与当前文稿不一致"));
    }
    if !request.segments.iter().any(|edit| edit.included) {
        return Err(ServiceError::invalid("请至少选一段文字"));
    }
    let same_selection = request
        .segments
        .iter()
        .zip(&job.manuscript.segments)
        .all(|(edit, segment)| edit.included == segment.included);
    if matches!(job.stage, Stage::Ready | Stage::Accepted)
        && same_selection
        && (request.intent == GenerationIntent::FillMissing
            || (job.settings == request.settings
                && request.intent == GenerationIntent::RefreshChanged))
        && verify_delivery(store, &job).is_ok()
    {
        return Ok((job, false));
    }
    // 恢复原作品沿用生成时的音色快照，即使刷新后的目录缺少旧音色。
    let original_snapshot = job.voice_snapshot.clone();
    let voices = if job.stage == Stage::Failed
        && same_selection
        && job.settings == request.settings
        && request.intent == GenerationIntent::RefreshChanged
        && !original_snapshot.is_empty()
    {
        &original_snapshot
    } else {
        voices
    };
    let mut settings = request.settings;
    if job.manuscript.review.is_some() {
        crate::source::speakers::populate(&mut job.manuscript);
    }
    keep_document_roles(&job, &mut settings);
    let mut required_slots = HashSet::new();
    let mut snapshot = Vec::<Voice>::new();
    for (edit, segment) in request.segments.iter().zip(&job.manuscript.segments) {
        if !edit.included {
            continue;
        }
        for utterance in segment.utterances() {
            let explicit = utterance.speaker.and_then(|speaker| {
                settings
                    .role_voices
                    .get(&wordtts_protocol::speaker_key(speaker))
            });
            if let Some(id) = explicit {
                let voice = voices
                    .iter()
                    .find(|voice| {
                        &voice.id == id && voice.supports_language(utterance.slot.language())
                    })
                    .ok_or_else(|| {
                        ServiceError::invalid(format!("请选择「{}」可用的音色", utterance.label()))
                    })?;
                if !snapshot.iter().any(|current| current.id == voice.id) {
                    snapshot.push(voice.clone());
                }
            } else {
                required_slots.insert(settings.fallback_slot(utterance.slot));
            }
        }
    }
    for slot in VoiceSlot::ALL
        .into_iter()
        .filter(|slot| required_slots.contains(slot))
    {
        let selected = match settings.voice(slot) {
            Some(id) => voices
                .iter()
                .find(|voice| slot.supports(voice) && voice.id == id),
            None => slot.default_voice(voices),
        }
        .ok_or_else(|| ServiceError::invalid(format!("请选择可用的{}音色", slot.label())))?;
        if !snapshot.iter().any(|current| current.id == selected.id) {
            snapshot.push(selected.clone());
        }
        settings.set_voice(slot, Some(selected.id.clone()));
    }
    let same_settings = job.settings == settings;
    let resume_generation = job.stage == Stage::Failed
        && same_selection
        && same_settings
        && !job.voice_snapshot.is_empty()
        && request.intent == GenerationIntent::RefreshChanged;
    let pending = composite::submit::outstanding(&store.root, job.id)
        .map_err(|e| ServiceError::conflict(e.to_string()))?;
    if pending
        .iter()
        .any(|item| item.works_id.is_none() || !resume_generation)
    {
        return Err(ServiceError::conflict(
            "有未完成的讯飞作品，请先核对或按原设置继续下载",
        ));
    }
    let clips = reuse::unchanged_clips(store, &job, &request.segments, &settings, request.intent);
    if matches!(job.stage, Stage::Ready | Stage::Accepted)
        && same_selection
        && clips.len() == job.audio.len()
        && verify_delivery(store, &job).is_ok()
    {
        return Ok((job, false));
    }
    job.audio = clips;
    for (edit, segment) in request.segments.iter().zip(&mut job.manuscript.segments) {
        segment.included = edit.included;
    }
    job.settings = settings;
    job.voice_snapshot = snapshot;
    if !resume_generation {
        job.generation += 1;
    }
    job.stage = Stage::Generating;
    job.generation_paused = false;
    job.generation_stopped = false;
    job.error = None;
    job.approval = None;
    Ok((job, resume_generation))
}

fn validate_voice_settings(settings: &VoiceSettings) -> Result<(), ServiceError> {
    if !settings.uses_xunfei_only() {
        return Err(ServiceError::invalid("请选择讯飞音色"));
    }
    if !settings.params_are_valid() {
        return Err(ServiceError::invalid("语速、语调和音量应在 0–100 之间"));
    }
    Ok(())
}

fn keep_document_roles(job: &Job, settings: &mut VoiceSettings) {
    let roles = job
        .manuscript
        .segments
        .iter()
        .flat_map(|segment| segment.utterances())
        .filter_map(|utterance| utterance.speaker.map(wordtts_protocol::speaker_key))
        .collect::<HashSet<_>>();
    settings.role_voices.retain(|key, _| roles.contains(key));
    settings.role_params.retain(|key, _| roles.contains(key));
}

fn ensure_input_idle(store: &Store, id: Uuid) -> Result<(), ServiceError> {
    if crate::system_input::load(store, id)
        .map_err(ServiceError::internal)?
        .is_some_and(|state| state.status.is_active())
    {
        return Err(ServiceError::conflict("请先停止正在执行的录入"));
    }
    Ok(())
}

pub fn save_voice_settings(
    store: &Store,
    id: Uuid,
    request: VoiceSettingsRequest,
) -> Result<Job, ServiceError> {
    validate_voice_settings(&request.settings)?;
    if !composite::submit::outstanding(&store.root, id)
        .map_err(|e| ServiceError::conflict(e.to_string()))?
        .is_empty()
    {
        return Err(ServiceError::conflict("请先核对或继续下载已有讯飞作品"));
    }
    let _input = store.input_write.lock().unwrap();
    ensure_input_idle(store, id)?;
    store.modify(id, Some(request.expected_version), |job| {
        if job.stage == Stage::Generating {
            return Err(ServiceError::conflict("请先停止生成再修改朗读设置"));
        }
        let mut settings = request.settings;
        if job.manuscript.review.is_some() {
            crate::source::speakers::populate(&mut job.manuscript);
        }
        keep_document_roles(job, &mut settings);
        if job.settings != settings {
            job.settings = settings;
            job.stage = Stage::Draft;
            job.approval = None;
            job.error = None;
            job.generation_stopped = false;
        }
        Ok(())
    })
}

pub fn pause(store: &Store, id: Uuid, version: u64) -> Result<Job, ServiceError> {
    store.control_generation(id, version, |job| {
        job.generation_paused = true;
    })
}

pub fn resume(store: &Store, id: Uuid, version: u64) -> Result<Job, ServiceError> {
    store.control_generation(id, version, |job| {
        job.generation_paused = false;
    })
}

pub fn stop(store: &Store, id: Uuid, version: u64) -> Result<Job, ServiceError> {
    let job = store.control_generation(id, version, |job| {
        job.stage = Stage::Failed;
        job.generation_paused = false;
        job.generation_stopped = true;
        job.error = Some("已停止生成，可以继续生成".into());
    })?;
    clear_live_progress(id);
    speech::login::cancel_job(id);
    Ok(job)
}

pub fn generate(store: &Store, job: &Job) {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| generate_clips(store, job)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("生成任务意外中断，可以继续生成")));
    if store.status(job.id).is_ok_and(|(progress, generation)| {
        progress.stage == Stage::Ready && generation == job.generation
    }) {
        // Keep the visible Xunfei window available through login, CAPTCHA, and synthesis.
        // Close it only after this generation has published every selected clip.
        speech::close_browser();
    }
    if let Err(error) = result {
        if store.status(job.id).is_ok_and(|(progress, generation)| {
            progress.stage == Stage::Generating && generation == job.generation
        }) {
            eprintln!("任务 {} 生成失败：{error:#}", job.id);
            match store.control_generation(job.id, job.version, |latest| {
                latest.stage = Stage::Failed;
                latest.generation_paused = false;
                latest.error = Some(error.to_string());
            }) {
                Ok(latest) => crate::collection::capture(store, &latest),
                Err(error) => eprintln!("无法保存生成状态：{error}"),
            }
        }
        clear_live_progress(job.id);
    }
}

pub(crate) fn planned_batches(store: &Store, job: &Job, resume: bool) -> Result<Vec<Vec<u32>>> {
    let completed = job
        .audio
        .iter()
        .map(|clip| clip.segment_id)
        .collect::<HashSet<_>>();
    if job
        .manuscript
        .segments
        .iter()
        .all(|s| !s.included || completed.contains(&s.id))
    {
        return Ok(vec![]);
    }
    let seeded = if resume {
        reuse::seeded(&store.generation_dir(job))?
    } else {
        completed.clone()
    };
    let works = planned_works(job, &seeded, &completed)?;
    composite::submit::new_batches(&store.root, job.id, job.generation, &works)
}

pub(crate) fn previous_works(store: &Store, job: &Job) -> Result<Vec<composite::plan::Work>> {
    let seeded = reuse::seeded(&store.generation_dir(job))?;
    let completed = job.audio.iter().map(|clip| clip.segment_id).collect();
    planned_works(job, &seeded, &completed)
}
fn planned_works(
    job: &Job,
    seeded: &HashSet<u32>,
    completed: &HashSet<u32>,
) -> Result<Vec<composite::plan::Work>> {
    let mut items = Vec::new();
    for segment in job.manuscript.segments.iter().filter(|segment| {
        segment.included && (!seeded.contains(&segment.id) || !completed.contains(&segment.id))
    }) {
        let mut rows = Vec::new();
        for utterance in segment.utterances() {
            let voice = job
                .settings
                .voice_for(utterance)
                .and_then(|id| job.voice_snapshot.iter().find(|voice| voice.id == id))
                .ok_or_else(|| anyhow::anyhow!("段落缺少可用音色：{}", utterance.label()))?;
            rows.push(composite::plan::Row {
                text: utterance.text.to_owned(),
                label: utterance.label().to_owned(),
                voice_id: voice.id.clone(),
                voice_name: voice.name.clone(),
                params: job.settings.params_for(utterance),
            });
        }
        items.push(composite::plan::Item::new(segment.id, rows)?);
    }
    // Plan against the full selection so a partially published work keeps its
    // submission key and cuts even when some of its clips already exist.
    let mut works = composite::plan::plan(items)?
        .into_iter()
        .filter(|work| work.item_ids().any(|id| !completed.contains(&id)))
        .collect::<Vec<_>>();
    for work in &mut works {
        let key = composite::submit::submission_key(job.id, job.generation, work);
        work.name = format!("wordtts_{}_{}", &key[..16], job.generation);
    }
    Ok(works)
}

fn generate_clips(store: &Store, job: &Job) -> Result<()> {
    let _live = LiveProgressGuard(job.id);
    let directory = store.generation_dir(job);
    fs::create_dir_all(&directory)?;
    let overall_total = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .count();
    let completed = job
        .audio
        .iter()
        .filter(|clip| clip_valid(store, job, clip))
        .map(|clip| clip.segment_id)
        .collect::<HashSet<_>>();
    let already = completed.len();
    let seeded = reuse::seeded(&directory)?;
    ensure!(
        completed.len() == job.audio.len(),
        "复用文件发生变化，请重新预检"
    );
    if already < overall_total {
        let works = planned_works(job, &seeded, &completed)?;
        let total = overall_total - already;
        let merged_dir = directory.join("composite");
        let gate = || Ok(store.wait_for_generation(job));
        let results = composite::submit::synthesize(
            store,
            job.id,
            job.generation,
            &works,
            &merged_dir,
            &gate,
            &mut |fraction, label| {
                set_live_progress(
                    job.id,
                    job.generation,
                    already as f64 + fraction * total as f64 * 0.8,
                    label,
                );
            },
        )?;
        let mut failures = Vec::new();
        let mut encoded = already;
        for (work, result) in works.iter().zip(results) {
            let merged = match result {
                Ok(merged) => merged,
                Err(error) => {
                    failures.push(format!("合并作品 {} 生成失败：{error:#}", work.id));
                    continue;
                }
            };
            if !gate()? {
                return Ok(());
            }
            let cut_result = cut_work(store, job, work, &merged, &directory, &completed);
            match cut_result {
                Ok(true) => {
                    encoded += work.item_ids().filter(|id| !completed.contains(id)).count();
                    set_live_progress(
                        job.id,
                        job.generation,
                        already as f64 + total as f64 * 0.8 + (encoded - already) as f64 * 0.2,
                        format!("已整理 {encoded}/{overall_total} 段"),
                    );
                    let pending_key =
                        composite::submit::submission_key(job.id, job.generation, work);
                    composite::submit::clear_pending(&store.root, &[pending_key])?;
                    let _ = fs::remove_file(&merged);
                    let _ = fs::remove_file(merged.with_extension("wav"));
                }
                Ok(false) => return Ok(()),
                Err(error) => {
                    failures.push(format!(
                        "合并作品 {} 切割失败：{error:#}（合并音频已保留：{}）",
                        work.id,
                        merged.display()
                    ));
                }
            }
        }
        if !failures.is_empty() {
            anyhow::bail!("{}", failures.join("；"));
        }
    }
    if !store.wait_for_generation(job) {
        return Ok(());
    }
    let delivered = store.read(job.id)?;
    check_generation(&delivered, job.generation)?;
    verify_delivery(store, &delivered)?;
    composite::submit::finish_delivered(&store.root, job.id, &delivered.audio)?;
    store.modify(job.id, None, |latest| {
        check_generation(latest, job.generation)?;
        latest.stage = Stage::Ready;
        latest.generation_paused = false;
        Ok(())
    })?;
    cleanup_stale_generations(store, job.id, job.generation);
    clear_live_progress(job.id);
    if let Ok(latest) = store.read(job.id) {
        crate::collection::capture(store, &latest);
    }
    Ok(())
}

fn cleanup_stale_generations(store: &Store, job_id: Uuid, current: u64) {
    let Ok(entries) = fs::read_dir(store.job_dir(job_id)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(generation) = name
            .to_string_lossy()
            .strip_prefix("audio-")
            .and_then(|suffix| suffix.parse::<u64>().ok())
        else {
            continue;
        };
        if generation != current && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) fn cut_work(
    store: &Store,
    job: &Job,
    work: &composite::plan::Work,
    merged: &std::path::Path,
    directory: &std::path::Path,
    completed: &HashSet<u32>,
) -> Result<bool> {
    let mut wav_path = merged.to_path_buf();
    if merged.extension().and_then(|value| value.to_str()) != Some("wav") {
        wav_path = merged.with_extension("wav");
        speech::decode_to_wav(merged, &wav_path)?;
    }
    let (samples, rate) = speech::read_mono_wav(&wav_path)?;
    let lengths = work
        .items
        .iter()
        .map(|item| item.char_count)
        .collect::<Vec<_>>();
    let (pieces, diagnostics) =
        composite::cut::cut(&samples, rate, work.items.len(), Some(&lengths))?;
    for (item, (start, end)) in work.items.iter().zip(pieces) {
        if !store.wait_for_generation(job) {
            return Ok(false);
        }
        if completed.contains(&item.segment_id) {
            continue;
        }
        let piece_path = directory.join(format!(".{}.cut.wav", item.segment_id));
        let mp3_staged = directory.join(format!(".{}.mp3.part", item.segment_id));
        let intentional_silence = item.rows.iter().all(|row| row.params.volume == 0);
        let result = (|| -> Result<bool> {
            speech::write_mono_wav(&piece_path, rate, &samples[start..end])?;
            let mut audio =
                speech::verify_generated_audio(&piece_path, item.segment_id, intentional_silence)?;
            speech::encode_mp3(&piece_path, &mp3_staged)?;
            audio.format = wordtts_protocol::AudioFormat::Mp3;
            audio.bytes = mp3_staged.metadata()?.len();
            audio.sha256 = Some(speech::sha256_file(&mp3_staged)?);
            for row in &item.rows {
                let attribution = ClipVoice {
                    label: row.label.clone(),
                    voice_id: row.voice_id.clone(),
                    params: Some(row.params),
                };
                if !audio.voices.contains(&attribution) {
                    audio.voices.push(attribution);
                }
            }
            Ok(store.publish_generated_clip(job, audio, &mp3_staged)?)
        })();
        let _ = fs::remove_file(&piece_path);
        if !matches!(result, Ok(true)) {
            let _ = fs::remove_file(mp3_staged);
            return result;
        }
    }
    if !store.checkpoint_generated_audio(job)? {
        return Ok(false);
    }
    let summary = diagnostics.summary();
    if !summary.is_empty() {
        eprintln!("切割诊断：{summary}");
    }
    Ok(true)
}

pub(super) fn clip_valid(store: &Store, job: &Job, clip: &wordtts_protocol::AudioClip) -> bool {
    let Some(expected) = clip.sha256.as_deref() else {
        return false;
    };
    store
        .clip_path(job, clip.segment_id)
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == clip.bytes)
        && speech::sha256_file(&store.clip_path(job, clip.segment_id))
            .is_ok_and(|actual| actual == expected)
}

fn check_generation(job: &Job, generation: u64) -> Result<(), ServiceError> {
    if job.stage != Stage::Generating || job.generation != generation {
        return Err(ServiceError::conflict("生成已切换到其他版本"));
    }
    Ok(())
}

pub fn accept(store: &Store, id: Uuid, version: u64) -> Result<Job, ServiceError> {
    approve(store, id, version, wordtts_protocol::AudioApproval::Manual)
}

pub(crate) fn approve(
    store: &Store,
    id: Uuid,
    version: u64,
    approval: wordtts_protocol::AudioApproval,
) -> Result<Job, ServiceError> {
    // sha256 只读快照，避免在 store.modify 的全局写锁内计算大文件摘要。
    let snapshot = store.read(id)?;
    if snapshot.version != version {
        return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
    }
    let can_confirm = |job: &Job| {
        job.stage == Stage::Ready
            || job.stage == Stage::Accepted
                && approval == wordtts_protocol::AudioApproval::Manual
                && job.approval == Some(wordtts_protocol::AudioApproval::Automatic)
    };
    if !can_confirm(&snapshot) {
        return Err(ServiceError::conflict("音频生成完毕后才能确认"));
    }
    let verified = verify_delivery(store, &snapshot)?;
    store.modify(id, Some(version), |job| {
        if !can_confirm(job) {
            return Err(ServiceError::conflict("音频生成完毕后才能确认"));
        }
        for (segment_id, hash, bytes) in &verified {
            let Some(index) = job
                .audio
                .iter()
                .position(|clip| clip.segment_id == *segment_id)
            else {
                return Err(ServiceError::conflict("部分音频已丢失，请重新生成"));
            };
            let path = store.clip_path(job, *segment_id);
            if !path
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *bytes)
            {
                return Err(ServiceError::conflict("部分音频已改变，请重新生成"));
            }
            job.audio[index].sha256 = Some(hash.clone());
        }
        job.approval = Some(approval);
        job.stage = Stage::Accepted;
        Ok(())
    })
}

pub(super) fn verify_delivery(
    store: &Store,
    snapshot: &Job,
) -> Result<Vec<(u32, String, u64)>, ServiceError> {
    let clips = snapshot
        .audio
        .iter()
        .map(|clip| (clip.segment_id, clip))
        .collect::<std::collections::HashMap<_, _>>();
    let mut verified = Vec::new();
    for segment in snapshot
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
    {
        let Some(clip) = clips.get(&segment.id) else {
            return Err(ServiceError::conflict("部分音频已丢失，请重新生成"));
        };
        let path = store.clip_path(snapshot, segment.id);
        if !path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == clip.bytes)
        {
            return Err(ServiceError::conflict("部分音频已丢失，请重新生成"));
        }
        let hash = speech::sha256_file(&path).map_err(ServiceError::internal)?;
        if clip
            .sha256
            .as_deref()
            .is_some_and(|expected| expected != hash)
        {
            return Err(ServiceError::conflict("部分音频已改变，请重新生成"));
        }
        verified.push((segment.id, hash, clip.bytes));
    }
    if verified.is_empty() {
        return Err(ServiceError::conflict("当前任务没有可交付的音频"));
    }
    Ok(verified)
}

pub fn export_archive(store: &Store, job: &Job) -> Result<PathBuf, ServiceError> {
    if !matches!(job.stage, Stage::Ready | Stage::Accepted) {
        return Err(ServiceError::conflict("音频通过核验后可以导出"));
    }
    let directory = store.generation_dir(job);
    let destination = directory.join("交付音频.zip");
    let clips = job
        .audio
        .iter()
        .map(|clip| (clip.segment_id, clip))
        .collect::<HashMap<_, _>>();
    let included: Vec<_> = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .collect();
    if destination.is_file() {
        let zip_revision = file_revision(&destination);
        let mut current = Vec::with_capacity(included.len());
        for segment in &included {
            let clip = clips
                .get(&segment.id)
                .ok_or_else(|| ServiceError::conflict("导出缺少已验收片段"))?;
            let expected = clip
                .sha256
                .as_deref()
                .ok_or_else(|| ServiceError::conflict("导出音频缺失或已改变，请重新验收"))?;
            let revision = file_revision(&store.clip_path(job, segment.id))
                .filter(|rev| rev.bytes == clip.bytes)
                .ok_or_else(|| ServiceError::conflict("导出音频缺失或已改变，请重新验收"))?;
            current.push((segment.id, revision, expected.to_owned()));
        }
        if let Some(zip_revision) = zip_revision
            && let Ok(mut guard) = export_cache().lock()
        {
            let cache = &mut *guard;
            if let Some((tick, entry)) = cache.entries.get_mut(&(job.id, job.generation))
                && entry.zip_revision == zip_revision
                && entry.clips == current
            {
                cache.tick = cache.tick.wrapping_add(1);
                *tick = cache.tick;
                return Ok(destination);
            }
        }
        for segment in &included {
            let clip = clips[&segment.id];
            if !clip_valid(store, job, clip) {
                if let Ok(mut cache) = export_cache().lock() {
                    cache.entries.remove(&(job.id, job.generation));
                }
                return Err(ServiceError::conflict("导出音频缺失或已改变，请重新验收"));
            }
        }
        if let Some(zip_revision) = zip_revision {
            cache_export_validation(
                job.id,
                job.generation,
                ExportValidation {
                    zip_revision,
                    clips: current,
                },
            );
        }
        return Ok(destination);
    }
    let staged = directory.join(format!(".{}.zip.part", Uuid::new_v4()));
    let result = (|| -> Result<Vec<(u32, FileRevision, String)>, ServiceError> {
        let mut zip = ZipWriter::new(BufWriter::new(
            private_file(&staged).map_err(ServiceError::internal)?,
        ));
        let raw = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut lines = String::new();
        let mut checksums = String::new();
        let mut excluded = String::new();
        let mut excluded_count = 0usize;
        let mut names = HashSet::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut verified = Vec::with_capacity(included.len());
        for segment in &included {
            let stem: String = segment
                .filename_stem
                .as_deref()
                .unwrap_or_default()
                .chars()
                .map(|ch| {
                    if ch.is_control()
                        || matches!(ch, '/' | '\\' | ':' | '"' | '*' | '?' | '<' | '>' | '|')
                    {
                        '_'
                    } else {
                        ch
                    }
                })
                .take(90)
                .collect();
            let stem = stem.trim_matches([' ', '.']);
            let stem = if stem.is_empty() {
                format!("{:04}", segment.id)
            } else {
                stem.to_owned()
            };
            let mut name = stem.clone();
            let mut suffix = 1;
            while !names.insert(name.to_lowercase()) {
                suffix += 1;
                name = format!("{stem}-{suffix}");
            }
            let export_name = format!("音频/{name}.mp3");
            zip.start_file(&export_name, raw)
                .map_err(ServiceError::internal)?;
            let clip = clips
                .get(&segment.id)
                .ok_or_else(|| ServiceError::conflict("导出缺少已验收片段"))?;
            let clip_path = store.clip_path(job, segment.id);
            let revision = file_revision(&clip_path)
                .filter(|rev| rev.bytes == clip.bytes)
                .ok_or_else(|| ServiceError::conflict("导出音频缺失或已改变，请重新验收"))?;
            // 复制、计长和校验一次读完，避免每个 MP3 读两遍。
            let mut source = BufReader::new(File::open(&clip_path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ServiceError::conflict("导出音频缺失或已改变，请重新验收")
                } else {
                    ServiceError::internal(error)
                }
            })?);
            let mut digest = sha2::Sha256::new();
            let mut copied = 0_u64;
            loop {
                let count = source.read(&mut buffer).map_err(ServiceError::internal)?;
                if count == 0 {
                    break;
                }
                copied += count as u64;
                if copied > clip.bytes {
                    return Err(ServiceError::conflict("导出音频不完整"));
                }
                digest.update(&buffer[..count]);
                zip.write_all(&buffer[..count])
                    .map_err(ServiceError::internal)?;
            }
            if copied != clip.bytes {
                return Err(ServiceError::conflict("导出音频不完整"));
            }
            let actual = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if clip.sha256.as_deref() != Some(actual.as_str()) {
                return Err(ServiceError::conflict("导出音频校验失败"));
            }
            verified.push((segment.id, revision, actual.clone()));
            checksums.push_str(&format!("{actual}  {export_name}\n"));
            lines.push_str(&format!(
                "{export_name} · {}\n{}\n\n",
                segment.location, segment.text
            ));
        }
        for segment in job
            .manuscript
            .segments
            .iter()
            .filter(|segment| !segment.included)
        {
            excluded_count += 1;
            excluded.push_str(&format!(
                "{} · {}\n原因：未选入本次朗读\n\n",
                segment.location, segment.text
            ));
        }
        zip.start_file("朗读清单.txt", raw)
            .map_err(ServiceError::internal)?;
        zip.write_all(lines.as_bytes())
            .map_err(ServiceError::internal)?;
        if excluded_count > 0 {
            zip.start_file("未交付清单.txt", raw)
                .map_err(ServiceError::internal)?;
            zip.write_all(format!("未交付 {excluded_count} 段\n\n{excluded}").as_bytes())
                .map_err(ServiceError::internal)?;
        }
        zip.start_file("SHA256SUMS.txt", raw)
            .map_err(ServiceError::internal)?;
        zip.write_all(checksums.as_bytes())
            .map_err(ServiceError::internal)?;
        let mut target = zip.finish().map_err(ServiceError::internal)?;
        target.flush().map_err(ServiceError::internal)?;
        target
            .get_ref()
            .sync_all()
            .map_err(ServiceError::internal)?;
        fs::rename(&staged, &destination).map_err(ServiceError::internal)?;
        Ok(verified)
    })();
    match result {
        Ok(verified) => {
            if let Some(zip_revision) = file_revision(&destination) {
                cache_export_validation(
                    job.id,
                    job.generation,
                    ExportValidation {
                        zip_revision,
                        clips: verified,
                    },
                );
            }
            Ok(destination)
        }
        Err(error) => {
            let _ = fs::remove_file(staged);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_progress_is_isolated_by_generation() {
        let id = Uuid::new_v4();
        set_live_progress(id, 1, 0.25, "第一代".into());
        set_live_progress(id, 2, 0.75, "第二代".into());
        assert_eq!(live_progress(id, 1), Some((0.25, "第一代".into())));
        assert_eq!(live_progress(id, 2), Some((0.75, "第二代".into())));
        clear_live_progress(id);
        assert_eq!(live_progress(id, 1), None);
        assert_eq!(live_progress(id, 2), None);
    }

    #[test]
    fn cleanup_stale_generations_removes_all_non_current_audio_dirs() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let id = Uuid::now_v7();
        let job_dir = store.job_dir(id);
        for generation in [1_u64, 2, 3, 4] {
            fs::create_dir_all(job_dir.join(format!("audio-{generation}")))?;
        }
        cleanup_stale_generations(&store, id, 4);
        assert!(!job_dir.join("audio-1").exists());
        assert!(!job_dir.join("audio-2").exists());
        assert!(!job_dir.join("audio-3").exists());
        assert!(job_dir.join("audio-4").exists());
        Ok(())
    }

    #[test]
    fn export_archive_caches_validation_and_returns_conflict_on_corruption() -> Result<()> {
        use wordtts_protocol::{
            AudioClip, AudioFormat, ClipOrigin, Language, Manuscript, Segment, SegmentKind,
            SourceFormat,
        };

        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().to_path_buf())?;
        let clip_bytes = b"fake-mp3-payload".to_vec();
        let mut job = Job {
            id: Uuid::now_v7(),
            created_at: crate::store::now(),
            version: 1,
            stage: Stage::Ready,
            archived: false,
            manuscript: Manuscript {
                filename: "a.docx".into(),
                title: "A".into(),
                format: SourceFormat::Docx,
                segments: vec![Segment {
                    id: 1,
                    location: "p1".into(),
                    text: "Hello world".into(),
                    language: Language::English,
                    kind: SegmentKind::Text,
                    included: true,
                    filename_stem: None,
                    voice_role: None,
                    script: Vec::new(),
                }],
                review: None,
            },
            settings: Default::default(),
            voice_snapshot: Vec::new(),
            generation: 1,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: Vec::new(),
            error: None,
        };
        store.create(&job, Vec::new(), None, None)?;
        fs::create_dir_all(store.generation_dir(&job))?;
        let clip_path = store.clip_path(&job, 1);
        fs::write(&clip_path, &clip_bytes)?;
        let hash = speech::sha256_file(&clip_path)?;
        job.audio.push(AudioClip {
            origin: ClipOrigin::Synthesized,
            segment_id: 1,
            duration_ms: 1000,
            bytes: clip_bytes.len() as u64,
            peaks: Vec::new(),
            format: AudioFormat::Mp3,
            sha256: Some(hash),
            voices: Vec::new(),
        });

        let archive = export_archive(&store, &job)?;
        assert!(archive.is_file());
        assert_eq!(export_archive(&store, &job)?, archive);

        let mut damaged = clip_bytes.clone();
        damaged[0] ^= 0xff;
        fs::write(&clip_path, &damaged)?;
        let err = export_archive(&store, &job).unwrap_err();
        assert!(matches!(err.kind, crate::error::ErrorKind::Conflict));
        clear_export_cache(job.id);
        Ok(())
    }
}
