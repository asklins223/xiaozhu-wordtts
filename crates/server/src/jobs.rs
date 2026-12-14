use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use sha2::Digest;
use uuid::Uuid;
use wordtts_protocol::{
    ClipVoice, GenerateRequest, Job, Stage, Voice, VoiceSettings, VoiceSettingsRequest, VoiceSlot,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::speech::composite;
use crate::store::{Store, private_file};
use crate::{error::ServiceError, speech};

mod reuse;

static LIVE_PROGRESS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<(Uuid, u64), (f64, String)>>,
> = std::sync::OnceLock::new();

fn live_map() -> &'static std::sync::Mutex<std::collections::HashMap<(Uuid, u64), (f64, String)>> {
    LIVE_PROGRESS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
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
    if job.generation > 1 {
        let previous = store
            .job_dir(job.id)
            .join(format!("audio-{}", job.generation - 1));
        let _ = fs::remove_dir_all(previous);
    }
    clear_live_progress(job.id);
    if let Ok(latest) = store.read(job.id) {
        crate::collection::capture(store, &latest);
    }
    Ok(())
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

pub fn export_archive(store: &Store, job: &Job) -> Result<PathBuf> {
    ensure!(
        matches!(job.stage, Stage::Ready | Stage::Accepted),
        "音频通过核验后可以导出"
    );
    let directory = store.generation_dir(job);
    let destination = directory.join("交付音频.zip");
    let clips = job
        .audio
        .iter()
        .map(|clip| (clip.segment_id, clip))
        .collect::<std::collections::HashMap<_, _>>();
    let included = job
        .manuscript
        .segments
        .iter()
        .filter(|segment| segment.included);
    if destination.is_file() {
        for segment in included {
            let clip = clips.get(&segment.id).context("导出缺少已验收片段")?;
            ensure!(
                clip_valid(store, job, clip),
                "导出音频缺失或已改变，请重新验收"
            );
        }
        return Ok(destination);
    }
    let staged = directory.join(format!(".{}.zip.part", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut zip = ZipWriter::new(BufWriter::new(private_file(&staged)?));
        let raw = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut lines = String::new();
        let mut checksums = String::new();
        let mut excluded = String::new();
        let mut excluded_count = 0usize;
        let mut names = HashSet::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        for segment in included {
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
            zip.start_file(&export_name, raw)?;
            let clip = clips.get(&segment.id).context("导出缺少已验收片段")?;
            // 复制、计长和校验一次读完，避免每个 MP3 读两遍。
            let mut source = BufReader::new(File::open(store.clip_path(job, segment.id))?);
            let mut digest = sha2::Sha256::new();
            let mut copied = 0_u64;
            loop {
                let count = source.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                copied += count as u64;
                ensure!(copied <= clip.bytes, "导出音频不完整");
                digest.update(&buffer[..count]);
                zip.write_all(&buffer[..count])?;
            }
            ensure!(copied == clip.bytes, "导出音频不完整");
            let actual = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            ensure!(
                clip.sha256.as_deref() == Some(actual.as_str()),
                "导出音频校验失败"
            );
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
        zip.start_file("朗读清单.txt", raw)?;
        zip.write_all(lines.as_bytes())?;
        if excluded_count > 0 {
            zip.start_file("未交付清单.txt", raw)?;
            zip.write_all(format!("未交付 {excluded_count} 段\n\n{excluded}").as_bytes())?;
        }
        zip.start_file("SHA256SUMS.txt", raw)?;
        zip.write_all(checksums.as_bytes())?;
        let mut target = zip.finish()?;
        target.flush()?;
        target.get_ref().sync_all()?;
        fs::rename(&staged, &destination)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(staged);
        return Err(error);
    }
    Ok(destination)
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
}
