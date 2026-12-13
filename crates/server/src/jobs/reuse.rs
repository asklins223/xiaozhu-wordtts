use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result};
use wordtts_protocol::{AudioClip, ClipVoice, Job, SegmentEdit, VoiceSettings};

use crate::store::{Store, read_json, write_json};

const REUSED_FILE: &str = "reused-segments.json";

pub(super) fn unchanged_clips(
    store: &Store,
    job: &Job,
    selection: &[SegmentEdit],
    settings: &VoiceSettings,
    intent: wordtts_protocol::GenerationIntent,
) -> Vec<AudioClip> {
    let included: HashMap<_, _> = job
        .manuscript
        .segments
        .iter()
        .zip(selection)
        .filter(|(_, edit)| edit.included)
        .map(|(segment, _)| (segment.id, segment))
        .collect();
    job.audio
        .iter()
        .filter(|clip| {
            let Some(segment) = included.get(&clip.segment_id) else {
                return false;
            };
            use wordtts_protocol::{ClipOrigin, GenerationIntent};
            if intent == GenerationIntent::RegenerateAll {
                return false;
            }
            if clip.origin == ClipOrigin::Imported && intent == GenerationIntent::ReplaceRecordings
            {
                return false;
            }
            if clip.origin == ClipOrigin::Imported || intent == GenerationIntent::FillMissing {
                return super::clip_valid(store, job, clip);
            }
            let mut expected = Vec::new();
            for utterance in segment.utterances() {
                let Some(id) = settings.voice_for(utterance) else {
                    return false;
                };
                let voice = ClipVoice {
                    label: utterance.label().into(),
                    voice_id: id.into(),
                    params: Some(settings.params_for(utterance)),
                };
                if !expected.contains(&voice) {
                    expected.push(voice);
                }
            }
            expected == clip.voices && super::clip_valid(store, job, clip)
        })
        .cloned()
        .collect()
}

pub(super) fn seed(store: &Store, old: &Job, next: &Job) -> Result<()> {
    let destination = store.generation_dir(next);
    if destination.exists() {
        // The current job has not advanced to this number. A previous attempt
        // can leave an unpublished audio directory after a failed snapshot save.
        fs::remove_dir_all(&destination)?;
    }
    if next.audio.is_empty() {
        return Ok(());
    }
    let staging = tempfile::tempdir_in(store.job_dir(old.id))?;
    let mut ids = Vec::new();
    for clip in &next.audio {
        let path = store.clip_path(old, clip.segment_id);
        let target = staging
            .path()
            .join(path.file_name().context("音频文件缺少名称")?);
        if fs::hard_link(&path, &target).is_err() {
            fs::copy(&path, &target)?;
        }
        ids.push(clip.segment_id);
    }
    write_json(&staging.path().join(REUSED_FILE), &ids)?;
    fs::rename(staging.path(), destination)?;
    Ok(())
}

pub(super) fn seeded(directory: &Path) -> Result<HashSet<u32>> {
    match read_json(&directory.join(REUSED_FILE)) {
        Ok(ids) => Ok(ids),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(HashSet::new())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordtts_protocol::{
        GenerateRequest, Language, Manuscript, ScriptLine, Segment, SegmentKind, SourceFormat,
        Stage, Voice, VoiceParams, VoiceRole, VoiceSettingsRequest, XUNFEI_AMANDA, XUNFEI_GEORGE,
    };

    #[test]
    fn changing_a_role_keeps_other_verified_audio_for_the_next_generation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().into())?;
        let segment = |id, speaker: &str| Segment {
            id,
            location: id.to_string(),
            text: "Hello".into(),
            language: Language::English,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: None,
            voice_role: None,
            script: vec![ScriptLine {
                text: "Hello".into(),
                speaker: Some(speaker.into()),
                role: None,
                language: Some(Language::English),
            }],
        };
        let voice = |id: &str, gender| Voice {
            id: id.into(),
            name: id.into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: Some(gender),
            avatar_url: None,
            sample_url: None,
            tags: Vec::new(),
        };
        let voices = vec![
            voice(XUNFEI_AMANDA, VoiceRole::Female),
            voice(XUNFEI_GEORGE, VoiceRole::Male),
        ];
        let mut job = Job {
            id: uuid::Uuid::new_v4(),
            created_at: 0,
            version: 1,
            stage: Stage::Failed,
            archived: false,
            manuscript: Manuscript {
                filename: "roles.docx".into(),
                title: "Roles".into(),
                format: SourceFormat::Docx,
                segments: vec![segment(1, "Emma"), segment(2, "Ethan")],
                review: None,
            },
            settings: VoiceSettings::default(),
            voice_snapshot: voices.clone(),
            generation: 1,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: Vec::new(),
            error: None,
        };
        job.settings
            .role_voices
            .insert("emma".into(), XUNFEI_AMANDA.into());
        job.settings
            .role_voices
            .insert("ethan".into(), XUNFEI_GEORGE.into());
        for (id, role, voice) in [(1, "Emma", XUNFEI_AMANDA), (2, "Ethan", XUNFEI_GEORGE)] {
            let clip = b"test clip bytes";
            job.audio.push(AudioClip {
                origin: wordtts_protocol::ClipOrigin::Synthesized,
                segment_id: id,
                duration_ms: 1000,
                bytes: clip.len() as u64,
                peaks: Vec::new(),
                format: wordtts_protocol::AudioFormat::Mp3,
                sha256: None,
                voices: vec![ClipVoice {
                    label: role.into(),
                    voice_id: voice.into(),
                    params: Some(VoiceParams::default()),
                }],
            });
        }
        store.create(&job, Vec::new(), None, None)?;
        fs::create_dir_all(store.generation_dir(&job))?;
        for id in [1, 2] {
            fs::write(store.clip_path(&job, id), b"test clip bytes")?;
        }
        let job = store.modify(job.id, Some(job.version), |job| {
            for clip in &mut job.audio {
                clip.sha256 = Some(
                    crate::speech::sha256_file(
                        &store
                            .job_dir(job.id)
                            .join("audio-1")
                            .join(format!("{:04}.mp3", clip.segment_id)),
                    )
                    .map_err(crate::error::ServiceError::internal)?,
                );
            }
            Ok(())
        })?;
        let mut settings = job.settings.clone();
        settings
            .role_voices
            .insert("emma".into(), XUNFEI_GEORGE.into());
        let saved = super::super::save_voice_settings(
            &store,
            job.id,
            VoiceSettingsRequest {
                expected_version: job.version,
                settings: settings.clone(),
            },
        )?;
        let next = super::super::prepare(
            &store,
            job.id,
            GenerateRequest {
                intent: Default::default(),
                expected_version: saved.version,
                settings,
                segments: vec![
                    SegmentEdit {
                        id: 1,
                        included: true,
                    },
                    SegmentEdit {
                        id: 2,
                        included: true,
                    },
                ],
            },
            &voices,
        )?;
        assert_eq!(
            next.audio
                .iter()
                .map(|clip| clip.segment_id)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert!(super::super::clip_valid(&store, &next, &next.audio[0]));
        assert_eq!(seeded(&store.generation_dir(&next))?, HashSet::from([2]));
        assert!(!store.clip_path(&next, 1).is_file());
        Ok(())
    }
}
