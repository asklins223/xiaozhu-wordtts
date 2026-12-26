use std::sync::{Arc, RwLock};

use anyhow::Context;
use tokio::sync::{Mutex, Semaphore};
use wordtts_protocol::{
    GenerateRequest, Language, Manuscript, Segment, SegmentEdit, SegmentKind, SourceFormat,
    VoiceSettings,
};

use super::*;

fn fixture(stage: Stage) -> Result<(tempfile::TempDir, StateData, Job, AutomationRunRequest)> {
    let directory = tempfile::tempdir()?;
    let store = Arc::new(Store::open(directory.path().into())?);
    let source = directory.path().join("source.docx");
    std::fs::write(&source, b"fixture; the manuscript below is already parsed")?;
    let job = Job {
        id: Uuid::new_v4(),
        created_at: 0,
        version: 1,
        stage,
        archived: false,
        manuscript: Manuscript {
            title: "Sample".into(),
            filename: "source.docx".into(),
            format: SourceFormat::Docx,
            review: None,
            segments: vec![Segment {
                id: 1,
                location: "test".into(),
                text: "Hello".into(),
                language: Language::English,
                kind: SegmentKind::Text,
                included: true,
                filename_stem: None,
                voice_role: None,
                script: Vec::new(),
            }],
        },
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        generation_stopped: false,
        approval: None,
        audio: Vec::new(),
        error: None,
    };
    store.create(&job, Vec::new(), None, Some((&source, SourceFormat::Docx)))?;
    let state = StateData {
        token: Arc::from("test"),
        store: store.clone(),
        voices: Arc::new(RwLock::new(Vec::new())),
        voice_refresh: Arc::new(Mutex::new(None)),
        import_slot: Arc::new(Semaphore::new(1)),
        document_phase: Default::default(),
        speech_slot: Arc::new(Semaphore::new(1)),
        input_slot: Arc::new(Semaphore::new(1)),
        textbook_catalog_sync: Arc::new(RwLock::default()),
        paper_catalog_sync: Arc::new(RwLock::default()),
        recordings: Arc::new(crate::audio_import::Recordings::default()),
    };
    let run_id = Uuid::new_v4();
    let command = AutomationRunRequest {
        plan_id: None,
        submission: Default::default(),
        adopt_generation: (stage == Stage::Generating).then_some(job.generation),
        id: run_id,
        goal: AutomationGoal::Audio,
        generation: GenerateRequest {
            intent: Default::default(),
            expected_version: job.version,
            settings: job.settings.clone(),
            segments: vec![SegmentEdit {
                id: 1,
                included: true,
            }],
        },
    };
    Ok((directory, state, job, command))
}

#[tokio::test]
async fn occupied_speech_slot_waits_before_committing_generation() -> Result<()> {
    use wordtts_protocol::{Voice, VoiceRole, XUNFEI_AMANDA};

    let (_dir, state, job, mut command) = fixture(Stage::Draft)?;
    state.voices.write().unwrap().push(Voice {
        id: XUNFEI_AMANDA.into(),
        name: "Amanda".into(),
        locale: "en-US".into(),
        language: Language::English,
        gender: Some(VoiceRole::Female),
        avatar_url: None,
        sample_url: None,
        tags: vec![],
    });
    let _busy = state.speech_slot.clone().try_acquire_owned()?;
    let plan = plan::build(&state, &job, &Journal::default(), &command)?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.scheduled, [1]);
    command.plan_id = Some(plan.plan_id);
    let _ = start(State(state.clone()), Path(job.id), Json(command)).await?;
    for _ in 0..60 {
        let run = plan::status(&state.store, job.id)?
            .run
            .context("missing run")?;
        if !run.status.is_active() {
            assert_eq!(run.status, AutomationStatus::Waiting);
            assert_eq!(run.phase, AutomationPhase::Preparing);
            assert_eq!(run.blocker, Some(AutomationBlocker::Resource));
            assert!(run.message.unwrap().contains("已有任务正在生成"));
            assert_eq!(state.store.read(job.id)?.version, job.version);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("the coordinator did not report resource contention")
}

#[tokio::test]
async fn stopping_an_adopted_generation_records_intent_checkpoint_and_manual_choice() -> Result<()>
{
    let (_dir, state, job, mut command) = fixture(Stage::Generating)?;
    let store = state.store.clone();
    let run_id = command.id;
    let mut wrong = command.clone();
    wrong.adopt_generation = None;
    assert!(plan::build(&state, &job, &Journal::default(), &wrong).is_err());
    wrong = command.clone();
    wrong.generation.settings.speed_percent += 1;
    assert!(plan::build(&state, &job, &Journal::default(), &wrong).is_err());
    let preview = plan::build(&state, &job, &Journal::default(), &command)?;
    assert!(!store.job_dir(job.id).join(journal::FILE).exists());
    assert!(
        start(State(state.clone()), Path(job.id), Json(command.clone()))
            .await
            .is_err()
    );
    command.plan_id = Some(preview.plan_id);
    let running = start(State(state.clone()), Path(job.id), Json(command)).await?;
    assert_eq!(running.0.run.unwrap().status, AutomationStatus::Running);
    let request = AutomationStopRequest { run_id };
    let _ = stop(State(state.clone()), Path(job.id), Json(request.clone())).await?;
    let _ = stop(State(state.clone()), Path(job.id), Json(request)).await?;
    let mut stopped = false;
    for _ in 0..35 {
        if load(&store, job.id)?.state.run.unwrap().status == AutomationStatus::Stopped {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(stopped, "the coordinator never recorded the actual stop");
    assert_eq!(store.read(job.id)?.stage, Stage::Failed);
    let _ = voice_choice(
        State(state),
        Path(job.id),
        Json(AutomationVoiceChoiceRequest {
            id: Uuid::new_v4(),
            field: "voice.英语旁白".into(),
            before: None,
            after: Some(wordtts_protocol::XUNFEI_AMANDA.into()),
        }),
    )
    .await?;
    let file = store.job_dir(job.id).join(journal::FILE);
    let record: serde_json::Value = crate::store::read_json(&file)?;
    let events = record["events"].as_array().context("no journal events")?;
    let actions: Vec<_> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        ["started", "stop_requested", "ended", "manual_choice"]
    );
    assert!(
        events
            .iter()
            .all(|event| event["run_id"] == run_id.to_string())
    );
    assert_eq!(events[1]["checkpoint"]["stage"], "generating");
    assert_eq!(events[2]["checkpoint"]["stage"], "failed");
    Ok(())
}

#[test]
fn workflow_cache_is_bounded_and_preserves_active_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().to_path_buf())?;
    let active_id = Uuid::from_u128(1);
    let mut active_state = AutomationState::default();
    active_state.run = Some(AutomationRun {
        id: Uuid::new_v4(),
        goal: AutomationGoal::Audio,
        status: AutomationStatus::Running,
        phase: AutomationPhase::Generating,
        message: None,
        blocker: None,
        finished_job_version: None,
        finished_input_version: None,
    });
    cache_workflow_state(&store, active_id, active_state);
    for seq in 2..=80_u128 {
        cache_workflow_state(&store, Uuid::from_u128(seq), AutomationState::default());
    }
    let cache = store.workflow_cache.lock().unwrap();
    assert_eq!(cache.len(), MAX_WORKFLOW_CACHE);
    assert!(
        cache.contains_key(&active_id),
        "运行中的任务不应在缓存淘汰时被移除"
    );
    assert!(
        !cache.contains_key(&Uuid::from_u128(2)),
        "最旧的非活动条目应被淘汰"
    );
    assert!(cache.contains_key(&Uuid::from_u128(80)));
    Ok(())
}

#[tokio::test]
async fn occupied_input_slot_waits_with_resource_blocker_before_approving_audio() -> Result<()> {
    use wordtts_protocol::{
        AudioClip, AudioFormat, ClipOrigin, ManuscriptReview, ReviewEntry, ReviewGroup, ReviewKind,
        ReviewMaterial, SubmissionPolicy, TextbookClassification, TextbookConfig, TextbookForm,
        TextbookUnitConfig,
    };

    let (_dir, state, job, mut command) = fixture(Stage::Ready)?;
    let audio_bytes = b"ID3\x04\x00\x00\x00\x00\x00\x00fixture";
    let audio_path = state.store.mp3_path(&job, 1);
    std::fs::create_dir_all(audio_path.parent().unwrap())?;
    std::fs::write(&audio_path, audio_bytes)?;
    let audio_sha = crate::speech::sha256_file(&audio_path)?;
    let job = state.store.modify(job.id, Some(job.version), |stored| {
        stored.manuscript.review = Some(ManuscriptReview::new(
            ReviewKind::Textbook,
            vec![ReviewGroup {
                title: "Section A".into(),
                groups: vec![ReviewGroup {
                    title: "句子跟读".into(),
                    entries: vec![ReviewEntry {
                        id: 1,
                        materials: vec![ReviewMaterial {
                            segment_id: 1,
                            source: None,
                            plays: None,
                            part: None,
                            sheet_column: None,
                            role: None,
                            question_prompt: false,
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        ));
        stored.audio = vec![AudioClip {
            origin: ClipOrigin::Synthesized,
            segment_id: 1,
            format: AudioFormat::Mp3,
            duration_ms: 1000,
            bytes: audio_bytes.len() as u64,
            peaks: Vec::new(),
            sha256: Some(audio_sha.clone()),
            voices: Vec::new(),
        }];
        Ok(())
    })?;

    let config = SystemInputConfig::Textbook(TextbookConfig {
        classification: TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "Unit 1".into(),
        },
        units: vec![TextbookUnitConfig {
            unit_id: "0/0".into(),
            classification: None,
            lesson: "Section A".into(),
            form: TextbookForm::RolePlay,
            name_zh: "你好".into(),
            name_en: "Hello".into(),
        }],
    });
    let mut journal = load(&state.store, job.id)?;
    journal.state.draft = Some(config.clone());
    journal.state.draft_revision = 1;
    save(&state.store, job.id, &mut journal)?;

    command.goal = AutomationGoal::Platform;
    command.submission = SubmissionPolicy::SubmitVerifiedPlan;
    let plan = wordtts_protocol::WorkflowPlan {
        plan_id: "test-plan".into(),
        job_version: job.version,
        draft_revision: 1,
        goal: AutomationGoal::Platform,
        retained: vec![1],
        recordings: Vec::new(),
        scheduled: Vec::new(),
        new_batches: Vec::new(),
        units: vec!["Hello".into()],
        receipts: vec![None],
        issues: Vec::new(),
        config: Some(config),
        settings: job.settings.clone(),
    };
    let mut journal = load(&state.store, job.id)?;
    journal.state.run = Some(AutomationRun {
        id: command.id,
        goal: AutomationGoal::Platform,
        status: AutomationStatus::Running,
        phase: AutomationPhase::Preparing,
        message: None,
        blocker: None,
        finished_job_version: None,
        finished_input_version: None,
    });
    save(&state.store, job.id, &mut journal)?;

    let _busy = state.input_slot.clone().try_acquire_owned()?;
    let error = execute(&state, job.id, command, plan).expect_err("录入槽位被占用时应等待资源释放");
    assert!(error.message.contains("平台正在同步或录入"));
    let updated = state.store.read(job.id)?;
    assert_eq!(
        updated.stage,
        Stage::Ready,
        "录入槽位被占用时不应提前自动确认音频"
    );
    assert!(updated.approval.is_none());
    let run = load(&state.store, job.id)?
        .state
        .run
        .context("missing run")?;
    assert_eq!(run.blocker, Some(AutomationBlocker::Resource));
    assert_eq!(run.phase, AutomationPhase::Input);
    Ok(())
}
