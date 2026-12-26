use super::*;
use wordtts_protocol::{
    AudioClip, AudioFormat, EntryUnit, Manuscript, ManuscriptReview, ReviewGroup, ReviewKind,
    SourceFormat, SystemInputConfig, SystemInputPlan, TextbookConfig, TextbookForm, VoiceSettings,
};

mod practice;

#[test]
fn keeps_paper_subsections_in_one_input_unit() {
    let entry = |id, segment_id| wordtts_protocol::ReviewEntry {
        id,
        materials: vec![wordtts_protocol::ReviewMaterial {
            segment_id,
            source: None,
            plays: None,
            part: None,
            sheet_column: None,
            role: None,
            question_prompt: false,
        }],
        ..Default::default()
    };
    let groups = vec![ReviewGroup {
        title: "信息转述及询问".into(),
        groups: vec![
            ReviewGroup {
                title: "信息转述".into(),
                entries: vec![entry(1, 10)],
                ..Default::default()
            },
            ReviewGroup {
                title: "询问信息".into(),
                entries: vec![entry(2, 10)],
                ..Default::default()
            },
        ],
        ..Default::default()
    }];
    let review = ManuscriptReview::new(ReviewKind::Paper, groups);
    let units = plan::units(&review, false);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].title, "信息转述及询问");
    assert_eq!(units[0].segment_ids, [10]);
}

#[test]
fn selects_each_original_imitation_question_for_the_single_card_template() -> Result<()> {
    let name = "九上Unit1模仿朗读(1).docx";
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(name);
    let document = crate::source::parse(&file, name.into(), SourceFormat::Docx)?;
    let review = document
        .manuscript
        .review
        .as_ref()
        .context("样例缺少核对结构")?;
    assert_eq!(plan::units(review, false).len(), 1);
    let records = plan::units(review, true);
    assert_eq!(
        records
            .iter()
            .map(|unit| unit.title.as_str())
            .collect::<Vec<_>>(),
        ["第16题", "第17题"]
    );
    for (index, record) in records.iter().enumerate() {
        assert_eq!(record.segment_ids, [index as u32 + 1]);
        assert!(record.question_id.is_some());
    }
    Ok(())
}

#[test]
fn real_documents_keep_their_external_record_boundaries() -> Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/documents");
    for (name, format, number_of_units, number_of_clips) in [
        ("武汉新题型-U4.docx", SourceFormat::Docx, 1, 19),
        (
            "七上Starter Unit 1 听说测试题（2026新题型）.docx",
            SourceFormat::Docx,
            1,
            15,
        ),
        ("模仿朗读-7上-U5-U6.docx", SourceFormat::Docx, 6, 6),
        ("课文跟读-G7-3.docx", SourceFormat::Docx, 7, 71),
        (
            "沪教版七上Unit3 The Seasons课文跟读.docx",
            SourceFormat::Docx,
            5,
            74,
        ),
        (
            "课文跟读-7上-Starter Unit 1 Hello.docx",
            SourceFormat::Docx,
            7,
            37,
        ),
        ("U6单词导入模板.xlsx", SourceFormat::Xlsx, 0, 0),
    ] {
        let file = directory.join(name);
        let document = crate::source::parse(&file, name.into(), format)?;
        let review = document
            .manuscript
            .review
            .as_ref()
            .context("样例缺少核对结构")?;
        let units = plan::units(review, false);
        assert_eq!(units.len(), number_of_units, "{name}");
        let segments = units
            .iter()
            .flat_map(|unit| &unit.segment_ids)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(segments.len(), number_of_clips, "{name}");
        if number_of_units == 6 {
            let labels: Vec<_> = units.iter().map(|unit| unit.title.as_str()).collect();
            assert_eq!(
                labels,
                [
                    "U5 · 外网 · 第1稿",
                    "U5 · 外网 · 第2稿",
                    "U5 · 教材 · 第1稿",
                    "U6 · 外网 · 第1稿",
                    "U6 · 外网 · 第2稿",
                    "U6 · 教材 · 第1稿",
                ]
            );
            assert!(
                units
                    .iter()
                    .all(|unit| unit.question_id.is_some() && unit.segment_ids.len() == 1)
            );
        }
        if name.starts_with("沪教版") {
            assert!(units[4].title.ends_with(" / Section 4"));
            let final_group = plan::group_at_path(&review.groups, &units[4].group_path).unwrap();
            assert_eq!(
                final_group.entries[0]
                    .reading
                    .as_ref()
                    .unwrap()
                    .heading
                    .as_deref(),
                Some("Section 4")
            );
            let units_with_spring =
                plan::group_at_path(&review.groups, &units[1].group_path).unwrap();
            assert_eq!(
                units_with_spring.entries[1]
                    .reading
                    .as_ref()
                    .unwrap()
                    .heading
                    .as_deref(),
                Some("Spring")
            );
        } else if review.kind == ReviewKind::Textbook {
            verify_textbook_draft(document.manuscript)?;
        }
    }
    Ok(())
}

fn verify_textbook_draft(manuscript: Manuscript) -> Result<()> {
    use TextbookForm::{Paragraph, RolePlay, Synchronized};

    let audio = manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| AudioClip {
            origin: wordtts_protocol::ClipOrigin::Synthesized,
            segment_id: segment.id,
            format: AudioFormat::Mp3,
            duration_ms: 1000,
            bytes: 1024,
            peaks: Vec::new(),
            sha256: None,
            voices: Vec::new(),
        })
        .collect();
    let job = Job {
        id: Uuid::new_v4(),
        created_at: 0,
        version: 1,
        stage: Stage::Accepted,
        archived: false,
        manuscript,
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        generation_stopped: false,
        approval: None,
        audio,
        error: None,
    };
    let draft = textbook_draft(&job)?;
    let records: Vec<_> = draft
        .config
        .units
        .iter()
        .zip(&draft.units)
        .map(|(target, unit)| (target.form, target.lesson.as_str(), unit.segment_ids.len()))
        .collect();
    let book = &draft.config.classification;
    assert_eq!(
        (&*book.stage, &*book.grade, &*book.volume),
        ("初中", "七年级", "上册")
    );
    if job.manuscript.filename.contains("Starter") {
        assert_eq!(book.unit, "Starter Unit 1");
        assert_eq!(
            records,
            [
                (RolePlay, "Section A", 6),
                (RolePlay, "Section A", 3),
                (RolePlay, "Section A", 3),
                (RolePlay, "Section A", 5),
                (RolePlay, "Section B", 8),
                (RolePlay, "Section B", 6),
                (RolePlay, "Section B", 6),
            ]
        );
        for unit in draft
            .units
            .iter()
            .filter(|unit| unit.title.contains("Conversation"))
        {
            for id in &unit.segment_ids {
                let segment = job
                    .manuscript
                    .segments
                    .iter()
                    .find(|segment| segment.id == *id)
                    .unwrap();
                assert!(
                    segment
                        .utterances()
                        .all(|line| line.speaker.is_some() && !line.text.contains(": ")),
                    "{}: {:?}",
                    unit.title,
                    segment.text
                );
            }
        }
        return Ok(());
    }
    assert_eq!(book.unit, "Unit 3");
    assert_eq!(
        records,
        [
            (RolePlay, "Understanding Idea", 9),
            (Synchronized, "Understanding Idea", 8),
            (Paragraph, "Understanding Idea", 11),
            (Paragraph, "Understanding Idea", 10),
            (RolePlay, "Reading for writing", 10),
            (Synchronized, "Reading for writing", 9),
            (Paragraph, "Reading for writing", 14),
        ]
    );
    // 文稿的课时和跟读分组用于准备位置，待核对的课名留空。
    assert!(
        draft
            .config
            .units
            .iter()
            .all(|unit| unit.name_zh.is_empty() && unit.name_en.is_empty())
    );
    let mut config = draft.config;
    config.classification.version = "人教版".into();
    for unit in &mut config.units {
        unit.name_zh = format!("课文 {}", unit.lesson);
        // 旧版规则下句子跟读的英文名留空，平台必填，录入前由用户补全。
        unit.name_en = unit.lesson.clone();
    }
    config.units[1].name_en = "Custom title".into();
    let mut override_book = config.classification.clone();
    override_book.unit = "Unit 4".into();
    config.units[1].classification = Some(override_book);
    let build = |config| {
        plan::build(
            &job,
            SystemInputRequest {
                expected_version: job.version,
                kind: EntryKind::Textbook,
                config: SystemInputConfig::Textbook(config),
            },
        )
    };
    let expected = build(config.clone())?;
    config.units[0].form = Paragraph;
    config.units.reverse();
    let reordered = build(config.clone())?;
    assert_eq!(reordered.payload_hash, expected.payload_hash);
    assert_eq!(reordered.units, draft.units);
    let SystemInputConfig::Textbook(targets) = reordered.config else {
        unreachable!()
    };
    assert_eq!(targets.units[0].form, RolePlay);
    assert_eq!(targets.units[1].name_en, "Custom title");
    assert_eq!(
        targets.units[1].classification.as_ref().unwrap().unit,
        "Unit 4"
    );
    assert_eq!(targets.classification.unit, "Unit 3");
    config.units[0].unit_id = config.units[1].unit_id.clone();
    assert!(build(config).is_err());
    Ok(())
}

fn input_state(status: InputRunStatus, unit_status: InputUnitStatus) -> SystemInputState {
    let unit = EntryUnit {
        id: "0/0".into(),
        title: "unit".into(),
        group_path: vec![0, 0],
        question_id: None,
        segment_ids: vec![1],
    };
    SystemInputState {
        version: 1,
        run_id: Uuid::new_v4(),
        status,
        plan: SystemInputPlan {
            kind: EntryKind::Textbook,
            config: SystemInputConfig::Textbook(TextbookConfig::default()),
            units: vec![unit.clone()],
            audio_revision: 1,
            payload_hash: "hash".into(),
            unit_payloads: [(unit.id.clone(), "unit-hash".into())].into(),
        },
        units: vec![InputUnitState {
            unit,
            status: unit_status,
            attempts: 0,
            error: None,
            observed_record_id: None,
            external_draft: false,
            receipt: None,
        }],
    }
}

#[test]
fn only_retried_or_known_draft_units_trigger_name_preflight() {
    let mut state = input_state(InputRunStatus::Ready, InputUnitStatus::Pending);
    assert!(!has_preflight_candidates(&state));

    state.units[0].attempts = 1;
    assert!(has_preflight_candidates(&state));

    state.units[0].attempts = 0;
    state.units[0].external_draft = true;
    assert!(has_preflight_candidates(&state));

    state.units[0].observed_record_id = Some("record-1".into());
    assert!(!has_preflight_candidates(&state));
}

#[test]
fn reconciles_interrupted_submission_without_marking_it_retryable() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(STATE_FILE);
    let mut state = input_state(InputRunStatus::Running, InputUnitStatus::Submitted);
    write_json(&path, &state)?;
    recover_file(&path)?;
    state = read_json(&path)?;
    assert_eq!(state.units[0].status, InputUnitStatus::NeedsReconcile);
    assert_eq!(state.status, InputRunStatus::Ambiguous);
    assert!(!state.can_run());
    Ok(())
}

#[test]
fn unfinished_form_can_retry_after_restart() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(STATE_FILE);
    let state = input_state(InputRunStatus::Running, InputUnitStatus::InFlight);
    write_json(&path, &state)?;
    recover_file(&path)?;
    let restored: SystemInputState = read_json(&path)?;
    assert_eq!(restored.units[0].status, InputUnitStatus::Pending);
    assert_eq!(restored.status, InputRunStatus::Ready);
    assert!(restored.can_run());
    Ok(())
}

#[test]
fn blocks_duplicate_runs_until_a_submitted_unit_is_reconciled() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    let job = Job {
        id,
        created_at: 0,
        version: 1,
        stage: Stage::Accepted,
        archived: false,
        manuscript: Manuscript {
            filename: "text.docx".into(),
            title: "课文".into(),
            format: SourceFormat::Docx,
            segments: Vec::new(),
            review: None,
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
    store.create(&job, Vec::new(), None, None)?;
    let ready = input_state(InputRunStatus::Ready, InputUnitStatus::Pending);
    save(&store, id, &ready)?;
    let id_unit = &ready.units[0].unit.id;
    let mut broken = ready.clone();
    broken.plan.unit_payloads.clear();
    save(&store, id, &broken)?;
    assert!(begin_run(&store, &job, broken.version).is_err());
    save(&store, id, &ready)?;
    let running = begin_run(&store, &job, ready.version)?;
    assert_eq!(running.status, InputRunStatus::Running);
    assert!(begin_run(&store, &job, ready.version).is_err());
    assert!(begin_run(&store, &job, running.version).is_err());
    mark_in_flight(&store, id, id_unit)?;
    mark_submitted(&store, id, id_unit)?;
    observe_record(&store, id, id_unit, "987654")?;
    assert!(observe_record(&store, id, id_unit, "123456").is_err());
    let interrupted = finish_run(&store, id, Err(anyhow::anyhow!("连接中断")))?;
    assert_eq!(interrupted.status, InputRunStatus::Ambiguous);
    assert_eq!(
        interrupted.units[0].observed_record_id.as_deref(),
        Some("987654")
    );
    assert!(begin_run(&store, &job, interrupted.version).is_err());
    assert!(
        reconcile(
            &store,
            id,
            ReconcileRequest {
                expected_version: interrupted.version,
                unit_id: id_unit.clone(),
                external_record_id: Some("123456".into()),
                not_submitted: false,
                resume_existing: false,
            }
        )
        .is_err()
    );
    reconcile(
        &store,
        id,
        ReconcileRequest {
            expected_version: interrupted.version,
            unit_id: id_unit.clone(),
            external_record_id: None,
            not_submitted: true,
            resume_existing: false,
        },
    )?;
    let reviewed = load(&store, id)?.context("需要录入状态")?;
    assert!(reviewed.can_run());
    begin_run(&store, &job, reviewed.version)?;
    mark_in_flight(&store, id, id_unit)?;
    assert_eq!(load(&store, id)?.unwrap().units[0].attempts, 2);
    Ok(())
}

#[test]
fn browser_start_failure_keeps_the_reason_before_any_unit_is_submitted() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    std::fs::create_dir_all(store.job_dir(id))?;
    let running = input_state(InputRunStatus::Running, InputUnitStatus::Pending);
    save(&store, id, &running)?;
    let reason = "浏览器进程在调试端口就绪前退出";
    let result = Err(anyhow::anyhow!(reason)).context("连接外部浏览器调试端口失败");
    let failed = finish_run(&store, id, result)?;
    assert_eq!(failed.status, InputRunStatus::Failed);
    assert!(failed.can_run());
    let message = failed.units[0].error.as_deref().unwrap();
    assert!(message.contains("连接外部浏览器调试端口失败") && message.contains(reason));
    Ok(())
}

#[test]
fn cancel_preserves_stopped_state_and_allows_resume() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    let id = Uuid::new_v4();
    let job = Job {
        id,
        created_at: 0,
        version: 1,
        stage: Stage::Accepted,
        archived: false,
        manuscript: Manuscript {
            filename: "text.docx".into(),
            title: "课文".into(),
            format: SourceFormat::Docx,
            segments: Vec::new(),
            review: None,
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
    store.create(&job, Vec::new(), None, None)?;
    let ready = input_state(InputRunStatus::Ready, InputUnitStatus::Pending);
    save(&store, id, &ready)?;
    let running = begin_run(&store, &job, ready.version)?;
    let unit_id = &ready.units[0].unit.id;
    mark_in_flight(&store, id, unit_id)?;
    let stopped = cancel(&store, id, running.version)?;
    assert_eq!(stopped.status, InputRunStatus::Cancelling);
    assert!(!stopped.can_run());
    assert!(mark_submitted(&store, id, unit_id).is_err());
    let finished = finish_run(&store, id, Ok(()))?;
    assert_eq!(finished.status, InputRunStatus::Cancelled);
    assert_eq!(finished.units[0].status, InputUnitStatus::Pending);
    assert!(finished.can_run());
    assert_eq!(
        begin_run(&store, &job, finished.version)?.status,
        InputRunStatus::Running
    );
    assert!(cancel(&store, id, running.version).is_err());
    let active = load(&store, id)?.unwrap();
    let unit_id = &active.units[0].unit.id;
    mark_in_flight(&store, id, unit_id)?;
    mark_submitted(&store, id, unit_id)?;
    cancel(&store, id, active.version)?;
    observe_record(&store, id, unit_id, "86")?;
    mark_confirmed(
        &store,
        id,
        unit_id,
        EntryReceipt {
            external_record_id: "86".into(),
            canonical_key: unit_id.clone(),
            evidence_hash: "test".into(),
            verified_at: 1,
            manual: false,
        },
    )?;
    let confirmed = finish_run(&store, id, Ok(()))?;
    assert_eq!(confirmed.status, InputRunStatus::Succeeded);
    assert!(confirmed.consistent());
    let mut damaged = confirmed.clone();
    damaged.units[0].receipt.as_mut().unwrap().canonical_key = "another unit".into();
    assert!(!damaged.consistent());
    damaged.units[0].receipt = None;
    assert!(!damaged.consistent());
    assert_eq!(
        confirmed.units[0]
            .receipt
            .as_ref()
            .unwrap()
            .external_record_id,
        "86"
    );
    Ok(())
}

fn job_with_audio(mut manuscript: Manuscript) -> Job {
    let audio = manuscript
        .segments
        .iter()
        .filter(|segment| segment.included)
        .map(|segment| AudioClip {
            origin: wordtts_protocol::ClipOrigin::Synthesized,
            segment_id: segment.id,
            format: AudioFormat::Mp3,
            duration_ms: 1000,
            bytes: 1024,
            peaks: Vec::new(),
            sha256: None,
            voices: Vec::new(),
        })
        .collect();
    manuscript.review.as_mut().unwrap().issues.clear();
    Job {
        id: Uuid::new_v4(),
        created_at: 0,
        version: 1,
        stage: Stage::Accepted,
        archived: false,
        manuscript,
        settings: VoiceSettings::default(),
        voice_snapshot: Vec::new(),
        generation: 1,
        generation_paused: false,
        generation_stopped: false,
        approval: None,
        audio,
        error: None,
    }
}

pub(super) fn parsed_job(name: &str) -> Result<Job> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/documents")
        .join(name);
    let document = crate::source::parse(&path, name.into(), SourceFormat::Docx)?;
    Ok(job_with_audio(document.manuscript))
}

fn started_plan(store: &Store, job: &Job, config: SystemInputConfig) -> Result<SystemInputPlan> {
    start(
        store,
        job,
        SystemInputRequest {
            expected_version: job.version,
            kind: match config {
                SystemInputConfig::Textbook(_) => EntryKind::Textbook,
                SystemInputConfig::Paper(_) => EntryKind::Paper,
            },
            config,
        },
    )?;
    let state = load(store, job.id)?.context("缺少录入状态")?;
    Ok(state.plan)
}

#[test]
fn textbook_plan_keeps_source_units_and_audio_after_readback() -> Result<()> {
    let job = parsed_job("课文跟读-G7-3.docx")?;
    let draft = textbook_draft(&job)?;
    assert_eq!(draft.units.len(), 7);
    let clips: usize = draft.units.iter().map(|unit| unit.segment_ids.len()).sum();
    assert_eq!(clips, 71);

    // 未填写中文名称时，真实预检拒绝创建计划。
    let mut incomplete = draft.config.clone();
    incomplete.units[0].name_zh.clear();
    let error = plan::build(
        &job,
        SystemInputRequest {
            expected_version: job.version,
            kind: EntryKind::Textbook,
            config: SystemInputConfig::Textbook(incomplete),
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("中文名称"), "{error}");

    let mut config = draft.config;
    config.classification.version = "人教版".into();
    for target in &mut config.units {
        target.name_zh = format!("{} 课文", target.lesson);
        // 旧版规则下句子跟读的英文名留空，平台必填，录入前由用户补全。
        target.name_en = target.lesson.clone();
    }
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    store.create(&job, Vec::new(), None, None)?;
    let plan = started_plan(&store, &job, SystemInputConfig::Textbook(config.clone()))?;
    let state = load(&store, job.id)?.context("缺少录入状态")?;
    assert_eq!(state.plan.units.len(), 7);
    assert_eq!(state.plan.units[0].id, draft.units[0].id);
    assert_eq!(state.plan.units[2].segment_ids.len(), 11);
    assert_eq!(state.plan.units[0].segment_ids.len(), 9);
    let SystemInputConfig::Textbook(readback) = &state.plan.config else {
        anyhow::bail!("回读的计划不是课文");
    };
    assert_eq!(readback.classification.version, "人教版");
    assert_eq!(readback.classification.unit, "Unit 3");
    assert_eq!(readback.units.len(), 7);
    assert_eq!(readback.units[0].lesson, "Understanding Idea");
    assert_eq!(readback.units[4].lesson, "Reading for writing");
    assert_eq!(readback.units[0].form, TextbookForm::RolePlay);
    assert_eq!(readback.units[2].form, TextbookForm::Paragraph);
    assert_eq!(readback.units[0].name_en, "Understanding Idea");
    assert_eq!(plan.payload_hash, state.plan.payload_hash);
    Ok(())
}

#[test]
fn paper_plan_keeps_region_template_and_seven_audio_clips() -> Result<()> {
    let job = parsed_job("S1-听后应答.docx")?;
    let review = job.manuscript.review.as_ref().context("缺少核对结构")?;
    assert_eq!(review.kind, ReviewKind::Paper);
    let config = wordtts_protocol::PaperConfig {
        name: "七上 Starter Unit 1 Hello! 听后应答专项".into(),
        category: wordtts_protocol::PaperCategory::QuestionPractice,
        entry_mode: Default::default(),
        province_id: "440000".into(),
        province_label: "广东省".into(),
        city_id: "440300".into(),
        city_label: "深圳市".into(),
        district_ids: vec!["440304".into()],
        district_labels: vec!["福田区".into()],
        stage_id: "2".into(),
        stage_label: "初中".into(),
        grade_id: "7".into(),
        grade_label: "七年级".into(),
        year: 2026,
        answer_time_minutes: 20,
        template_id: "tpl-listening-response".into(),
        template_name: "S1 听后应答专项".into(),
        paper_type_id: None,
        paper_type_label: None,
    };
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().to_path_buf())?;
    store.create(&job, Vec::new(), None, None)?;
    started_plan(&store, &job, SystemInputConfig::Paper(config.clone()))?;
    let state = load(&store, job.id)?.context("缺少录入状态")?;
    assert_eq!(state.plan.units.len(), 1);
    assert_eq!(state.plan.units[0].segment_ids.len(), 7);
    let SystemInputConfig::Paper(readback) = &state.plan.config else {
        anyhow::bail!("回读的计划不是试卷");
    };
    assert_eq!(readback.template_id, "tpl-listening-response");
    assert_eq!(readback.city_label, "深圳市");
    assert_eq!(readback.district_labels, ["福田区"]);
    assert_eq!(readback.grade_label, "七年级");
    Ok(())
}

#[test]
fn browser_disconnected_detects_browser_close_and_transport_errors() {
    for message in [
        "浏览器已关闭，任务已停止",
        "浏览器在处理 Runtime.evaluate 时断开",
        "读取 Page.navigate 响应失败: Trying to work with closed connection",
        "读取 DOM.getDocument 响应失败: Broken pipe (os error 32)",
        "读取 Runtime.evaluate 响应失败: unexpected end of file",
        "连接已断开",
        "Runtime.evaluate：{\"code\":-32001,\"message\":\"Session with given id not found.\"}",
        "浏览器进程在调试端口就绪前退出",
    ] {
        let error = anyhow::anyhow!(message);
        assert!(
            browser_disconnected(&error),
            "应识别为浏览器断开错误：{message}"
        );
    }
    for message in [
        "页面控件尚未就绪或被遮挡（等待 5.0s）",
        "表单填写后回读不一致：期望 \"foo\"，实际 \"bar\"",
        "录入已停止",
    ] {
        let error = anyhow::anyhow!(message);
        assert!(
            !browser_disconnected(&error),
            "不应把普通页面错误误判为断开：{message}"
        );
    }
}
