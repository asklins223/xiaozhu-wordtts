use super::*;

use std::io::{Cursor, Read};

use serde_json::Value;
use wordtts_protocol::{
    AutomationApplyReview, AutomationBlocker, AutomationDraftRequest, AutomationGoal,
    AutomationReview, AutomationReviewChoice, AutomationReviewKind, AutomationReviewRequest,
    AutomationRunRequest, AutomationState, AutomationStatus, AutomationVoiceChoiceRequest,
    CollectionExport, CollectionStatus, ExtensionsStatus, PaperChoice, PaperConfig,
    PaperTemplateReview, PaperTemplateReviewRequest, TextbookClassification, TextbookInputDraft,
    TextbookTitleOrigin, TextbookTitleRequest, TextbookTitleSuggestion,
};

fn import_test_model(server: &Server) -> Result<ExtensionsStatus> {
    import_model(
        server,
        "decision",
        ("wordtts.decision_contract", "wordtts-decision-v3"),
    )
}

fn import_model(server: &Server, slot: &str, field: (&str, &str)) -> Result<ExtensionsStatus> {
    let model = gguf(field);
    json(
        server
            .agent
            .post(server.url(&format!("/extensions/automation-model/import/{slot}")))
            .header("Authorization", server.auth())
            .header("Content-Type", "application/octet-stream")
            .send(&model[..])?,
    )
}

fn gguf(field: (&str, &str)) -> Vec<u8> {
    let mut model = b"GGUF".to_vec();
    model.extend_from_slice(&3_u32.to_le_bytes());
    model.extend_from_slice(&1_u64.to_le_bytes());
    model.extend_from_slice(&3_u64.to_le_bytes());
    for (key, value) in [
        ("general.name", "test model"),
        ("general.architecture", "qwen35"),
        field,
    ] {
        model.extend_from_slice(&(key.len() as u64).to_le_bytes());
        model.extend_from_slice(key.as_bytes());
        model.extend_from_slice(&8_u32.to_le_bytes());
        model.extend_from_slice(&(value.len() as u64).to_le_bytes());
        model.extend_from_slice(value.as_bytes());
    }
    model.extend_from_slice(&1_u64.to_le_bytes());
    model.push(b'w');
    model.extend_from_slice(&1_u32.to_le_bytes());
    model.extend_from_slice(&1_u64.to_le_bytes());
    model.extend_from_slice(&0_u32.to_le_bytes());
    model.extend_from_slice(&0_u64.to_le_bytes());
    model.resize(model.len().next_multiple_of(32) + 4, 0);
    model
}

#[test]
fn paper_plan_prioritizes_catalog_sync_and_separates_paid_batches() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("佛山七上U6（综合）(1).docx")?;
    let base = format!("/jobs/{}/workflow", job.id);
    let preview = |goal| -> Result<wordtts_protocol::WorkflowPlan> {
        json(server.post(&format!("{base}/plan"), &request(&job, goal))?)
    };
    let audio = preview(AutomationGoal::Audio)?;
    ensure!(!audio.blocked(), "{:?}", audio.issues);
    assert_eq!(audio.scheduled.len(), 24);
    assert_eq!(audio.new_batches.len(), 1);
    let platform = preview(AutomationGoal::Platform)?;
    let required: Vec<_> = platform
        .issues
        .iter()
        .filter(|i| i.kind != wordtts_protocol::IssueKind::Notice)
        .collect();
    assert_eq!(required.len(), 1, "{required:?}");
    assert_eq!(required[0].kind, wordtts_protocol::IssueKind::Catalog);
    let mut command = request(&job, AutomationGoal::Platform);
    command.submission = wordtts_protocol::SubmissionPolicy::SubmitVerifiedPlan;
    assert_eq!(
        server.post(&format!("{base}/run"), &command)?.status(),
        StatusCode::CONFLICT
    );
    let state: AutomationState = json(server.get(&base)?)?;
    assert!(state.run.is_none());
    Ok(())
}

#[test]
fn missing_catalog_precedes_unavailable_fields_for_unscoped_papers_and_textbooks() -> Result<()> {
    let server = Server::start()?;
    for (file, label) in [
        ("听后选择-7上 Starter Unit 1 Hello!.docx", "试卷模板"),
        ("模仿朗读-7上-U5-U6.docx", "试卷模板"),
        ("课文跟读-7上U2.docx", "教材目录"),
    ] {
        let job = server.import(file)?;
        let preview = |goal| -> Result<wordtts_protocol::WorkflowPlan> {
            json(server.post(
                &format!("/jobs/{}/workflow/plan", job.id),
                &request(&job, goal),
            )?)
        };
        let platform = preview(AutomationGoal::Platform)?;
        let mut required = platform
            .issues
            .iter()
            .filter(|i| i.kind != wordtts_protocol::IssueKind::Notice);
        let first = required.next().context("缺少同步入口")?;
        ensure!(
            first.kind == wordtts_protocol::IssueKind::Catalog && first.message.contains(label)
        );
        ensure!(required.next().is_none(), "{file} {:?}", platform.issues);
        ensure!(!preview(AutomationGoal::Audio)?.blocked());
    }
    Ok(())
}

#[test]
fn unavailable_voice_blocks_until_restoring_the_default() -> Result<()> {
    let server = Server::start()?;
    let dialogue = textbook_docx_with_paragraphs(&[
        "段落跟读",
        "Host: Welcome to the show.",
        "Guest: Thank you for having me.",
    ])?;
    let job = server.import_bytes(DOCX, &dialogue)?;
    let base = format!("/jobs/{}/workflow", job.id);
    let invalid = "xunfei:common:99999";
    let settings = VoiceSettings {
        role_voices: [
            ("host".into(), invalid.into()),
            ("guest".into(), invalid.into()),
        ]
        .into(),
        ..job.settings
    };
    let job: Job = json(
        server
            .agent
            .put(server.url(&format!("/jobs/{}/voice-settings", job.id)))
            .header("Authorization", server.auth())
            .send_json(&wordtts_protocol::VoiceSettingsRequest {
                expected_version: job.version,
                settings,
            })?,
    )?;
    let run = request(&job, AutomationGoal::Audio);
    let _: AutomationState = json(server.post(&format!("{base}/run"), &run)?)?;
    let waiting = until(|| {
        let state: AutomationState = json(server.get(&base)?)?;
        Ok(state
            .run
            .as_ref()
            .is_some_and(|run| run.status == AutomationStatus::Waiting)
            .then_some(state))
    })?;
    let run = waiting.run.context("workflow was not saved")?;
    assert_eq!(run.blocker, Some(AutomationBlocker::Voices));
    assert!(run.message.unwrap().contains("Host"));

    for (role, blocker) in [("host", Some(AutomationBlocker::Voices)), ("guest", None)] {
        let choice = AutomationVoiceChoiceRequest {
            id: Uuid::new_v4(),
            field: format!("role.{role}"),
            before: Some(invalid.into()),
            after: None,
        };
        let _: () = json(server.post(&format!("{base}/voice-choice"), &choice)?)?;
        let state: AutomationState = json(server.get(&base)?)?;
        assert_eq!(state.run.unwrap().blocker, blocker);
    }
    Ok(())
}

#[test]
fn rejects_model_files_that_only_carry_the_gguf_header() -> Result<()> {
    let server = Server::start()?;
    let mut bare = b"GGUF".to_vec();
    bare.extend_from_slice(&3_u32.to_le_bytes());
    let rejected = server
        .agent
        .post(server.url("/extensions/automation-model/import/decision"))
        .header("Authorization", server.auth())
        .header("Content-Type", "application/octet-stream")
        .send(&bare[..])?;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let extensions: ExtensionsStatus = json(server.get("/extensions")?)?;
    assert!(!extensions.automation_model.installed);
    Ok(())
}

fn save_draft(
    server: &Server,
    base: &str,
    request: &AutomationDraftRequest,
) -> Result<AutomationState> {
    json(
        server
            .agent
            .put(server.url(&format!("{base}/workflow/draft")))
            .header("Authorization", server.auth())
            .send_json(request)?,
    )
}

fn export_collection(server: &Server) -> Result<zip::ZipArchive<Cursor<Vec<u8>>>> {
    let export: CollectionExport =
        json(server.post("/collection/export", &serde_json::json!({}))?)?;
    let bytes = server
        .get(&format!("/collection/exports/{}", export.id))?
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_vec()?;
    Ok(zip::ZipArchive::new(Cursor::new(bytes))?)
}

pub(super) fn request(job: &Job, goal: AutomationGoal) -> AutomationRunRequest {
    AutomationRunRequest {
        plan_id: None,
        submission: Default::default(),
        adopt_generation: None,
        id: Uuid::new_v4(),
        goal,
        generation: GenerateRequest {
            intent: Default::default(),
            expected_version: job.version,
            settings: job.settings.clone(),
            segments: job
                .manuscript
                .segments
                .iter()
                .map(|segment| SegmentEdit {
                    id: segment.id,
                    included: segment.included,
                })
                .collect(),
        },
    }
}

#[test]
fn automation_resumes_verified_import_and_exports_choices_once() -> Result<()> {
    let mut server = Server::start()?;
    let job = server.import_bytes(DOCX, &textbook_docx("This is the original sentence.")?)?;
    let pending = recordings::start_import(&server, &job, "1.wav")?;
    recordings::finished_import(&server, &job, &pending)?;
    let ready: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(ready.stage, Stage::Ready);
    let base = format!("/jobs/{}/workflow", job.id);
    let choice = AutomationVoiceChoiceRequest {
        id: Uuid::new_v4(),
        field: "role.teacher".into(),
        before: None,
        after: Some(XUNFEI_AMANDA.into()),
    };
    for _ in 0..2 {
        assert_eq!(
            server
                .post(&format!("{base}/voice-choice"), &choice)?
                .status(),
            StatusCode::OK
        );
    }

    let command = request(&ready, AutomationGoal::Audio);
    let initial: AutomationState = json(server.get(&base)?)?;
    let preview: wordtts_protocol::WorkflowPlan =
        json(server.post(&format!("{base}/plan"), &command)?)?;
    assert_eq!(preview.recordings, vec![1]);
    assert!(preview.scheduled.is_empty() && preview.new_batches.is_empty());
    let mut replace = command.clone();
    replace.generation.intent = wordtts_protocol::GenerationIntent::ReplaceRecordings;
    let revised: wordtts_protocol::WorkflowPlan =
        json(server.post(&format!("{base}/plan"), &replace)?)?;
    assert_ne!(preview.plan_id, revised.plan_id);
    assert_eq!(revised.scheduled, vec![1]);
    assert_eq!(revised.new_batches, vec![vec![1]]);
    replace.plan_id = Some(preview.plan_id);
    assert_eq!(
        server.post(&format!("{base}/run"), &replace)?.status(),
        StatusCode::CONFLICT
    );
    let after: AutomationState = json(server.get(&base)?)?;
    assert_eq!(initial.seq, after.seq);
    let running: AutomationState = json(server.post(&format!("{base}/run"), &command)?)?;
    assert_eq!(running.run.unwrap().id, command.id);
    let completed = until(|| {
        let state: AutomationState = json(server.get(&base)?)?;
        let run = state.run.context("workflow was not saved")?;
        ensure!(run.status != AutomationStatus::Waiting, "{:?}", run.message);
        Ok((run.status == AutomationStatus::Completed).then_some(run))
    })?;
    assert_eq!(completed.id, command.id);
    let repeated: AutomationState = json(server.post(&format!("{base}/run"), &command)?)?;
    assert_eq!(repeated.run.unwrap().status, AutomationStatus::Completed);
    let current: Job = json(server.get(&format!("/jobs/{}", job.id))?)?;
    assert_eq!(current.generation, ready.generation);
    assert_eq!(current.audio[0].sha256, ready.audio[0].sha256);
    let extensions: ExtensionsStatus = json(server.get("/extensions")?)?;
    assert!(!extensions.automation_model.installed);
    assert!(import_test_model(&server)?.automation_model.installed);

    // Both textbook editions contain the source lesson, so the workflow must
    // wait for the user to choose an edition without opening the platform.
    let paths = ["人教版", "外研版"].map(|version| {
        serde_json::json!({
            "version": {"id": version, "label": version},
            "stage": {"id": "junior", "label": "初中"},
            "grade": {"id": "grade7", "label": "七年级"},
            "volume": {"id": "upper", "label": "上册"},
            "unit": {"id": "unit3", "label": "Unit 3"},
            "lesson": {"id": "section_a", "label": "Section A"},
        })
    });
    fs::write(
        server.directory.path().join("textbook-catalog.json"),
        serde_json::to_vec(&serde_json::json!({"synced_at": 1, "paths": paths}))?,
    )?;
    seed_title_cache(server.directory.path())?;
    let run = request(&current, AutomationGoal::Platform);
    let _: AutomationState = json(server.post(&format!("{base}/run"), &run)?)?;
    let waiting = until(|| {
        let state: AutomationState = json(server.get(&base)?)?;
        Ok(state
            .run
            .as_ref()
            .is_some_and(|run| run.status == AutomationStatus::Waiting)
            .then_some(state))
    })?;
    let first_again: AutomationState = json(server.post(&format!("{base}/run"), &command)?)?;
    assert_eq!(first_again.run.unwrap().id, command.id);
    let latest: AutomationState = json(server.get(&base)?)?;
    assert_eq!(latest.run.unwrap().id, run.id);
    let mut different = command.clone();
    different.goal = AutomationGoal::Platform;
    assert_eq!(
        server.post(&format!("{base}/run"), &different)?.status(),
        StatusCode::CONFLICT
    );
    let waiting_run = waiting.run.clone().context("workflow was not saved")?;
    assert_eq!(waiting_run.blocker, Some(AutomationBlocker::Input));
    assert!(waiting_run.message.unwrap().contains("教材分类"));
    let SystemInputConfig::Textbook(mut config) = waiting.draft.context("missing draft")? else {
        bail!("expected a textbook draft");
    };
    config.units[0].name_zh = "手动确认的课文名".into();
    let field = format!("textbook.{}.name_zh", config.units[0].unit_id);
    let manual = AutomationDraftRequest {
        expected_revision: waiting.draft_revision,
        id: Uuid::new_v4(),
        config: SystemInputConfig::Textbook(config),
        field,
        shown_templates: Vec::new(),
    };
    for _ in 0..2 {
        let _: AutomationState = json(
            server
                .agent
                .put(server.url(&format!("{base}/draft")))
                .header("Authorization", server.auth())
                .send_json(&manual)?,
        )?;
    }
    let cleared: AutomationState = json(server.get(&base)?)?;
    assert_eq!(cleared.run.unwrap().blocker, Some(AutomationBlocker::Input));
    server.restart()?;
    let state: AutomationState = json(server.get(&base)?)?;
    assert_eq!(state.run.unwrap().id, run.id);
    let SystemInputConfig::Textbook(config) = state.draft.unwrap() else {
        bail!("missing restored draft");
    };
    assert_eq!(config.units[0].name_zh, "手动确认的课文名");

    let mut stale = manual.clone();
    stale.id = Uuid::new_v4();
    let conflict = server
        .agent
        .patch(server.url(&format!("{base}/draft")))
        .header("Authorization", server.auth())
        .send_json(&stale)?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let collection: CollectionStatus = json(server.get("/collection/status")?)?;
    assert!(collection.automation_events >= 6);
    let export: CollectionExport = json(server.post("/collection/export?full=true", &())?)?;
    let response = server.get(&format!("/collection/exports/{}", export.id))?;
    let mut zip = zip::ZipArchive::new(Cursor::new(response.into_body().read_to_vec()?))?;
    let directory = format!("jobs/{}", job.id);
    let mut journal_text = String::new();
    zip.by_name(&format!("{directory}/automation.json"))?
        .read_to_string(&mut journal_text)?;
    let journal: Value = serde_json::from_str(&journal_text)?;
    let events = journal["events"].as_array().context("missing events")?;
    assert_eq!(
        events
            .iter()
            .filter(|event| event["id"] == choice.id.to_string())
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["id"] == manual.id.to_string())
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "started")
            .count(),
        2
    );
    let manual = events
        .iter()
        .find(|event| event["event"] == "manual_choice" && event["run_id"] == run.id.to_string())
        .context("manual choice lost its run")?;
    assert_eq!(manual["feedback"][0]["selected"], "手动确认的课文名");
    let reference = manual["after"]
        .as_str()
        .context("missing configuration reference")?;
    assert!(
        zip.by_name(&format!("{directory}/automation-context/{reference}.json"))
            .is_ok()
    );
    assert!(!journal_text.contains(&server.auth()));
    Ok(())
}

#[test]
fn template_feedback_export_distinguishes_a_click_from_a_bulk_draft() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("武汉新题型-U4.docx")?;
    let base = format!("/jobs/{}/workflow/draft", job.id);
    let names = ["人教版听说测试题模板", "人教听说测试题模板（新题型）"];
    let choices: Vec<PaperChoice> = names
        .iter()
        .enumerate()
        .map(|(index, name)| PaperChoice {
            id: (index + 1).to_string(),
            label: (*name).into(),
        })
        .collect();
    let config: PaperConfig = serde_json::from_value(serde_json::json!({
        "name": job.manuscript.title,
        "category": "listening_exam",
        "province_id": "420000",
        "province_label": "湖北省",
        "city_id": "420100",
        "city_label": "武汉市",
        "district_ids": [],
        "district_labels": [],
        "stage_id": "2",
        "stage_label": "初中",
        "grade_id": "8",
        "grade_label": "八年级",
        "year": 2026,
        "answer_time_minutes": 20,
        "template_id": choices[1].id,
        "template_name": choices[1].label,
    }))?;
    let templates: Vec<_> = choices.iter().zip(["听后记录并转述信息", "听后转述-新题型"])
        .map(|(choice, last_section)| {
            let question_types = ["听后选择", "听后应答", "模仿朗读", last_section]
                .map(|label| serde_json::json!({"id":label,"label":label}));
            serde_json::json!({
                "id": choice.id, "label": choice.label, "category": "listening_exam", "enabled": true,
                "province": {"id": config.province_id, "label": config.province_label},
                "city": {"id": config.city_id, "label": config.city_label},
                "stage": {"id": config.stage_id, "label": config.stage_label},
                "grade": {"id": config.grade_id, "label": config.grade_label},
                "question_types": question_types,
            })
        }).collect();
    let catalog_file = server.directory.path().join("paper-template-catalog.json");
    fs::write(
        catalog_file,
        serde_json::to_vec(&serde_json::json!({
            "templates": templates, "synced_at": 1,
        }))?,
    )?;
    let review: Option<PaperTemplateReview> = json(server.post(
        &format!("/jobs/{}/workflow/paper-templates", job.id),
        &PaperTemplateReviewRequest {
            expected_version: job.version,
            config: config.clone(),
        },
    )?)?;
    let review = review.context("missing template assessment")?;
    assert_eq!(review.matching.as_slice(), &choices[1..]);
    assert_eq!(review.recommended.as_ref(), Some(&choices[1]));
    let before: AutomationState = json(server.get(&format!("/jobs/{}/workflow", job.id))?)?;
    assert!(before.draft.is_none());

    let click = AutomationDraftRequest {
        expected_revision: 0,
        id: Uuid::new_v4(),
        field: "paper.template".into(),
        config: SystemInputConfig::Paper(config),
        shown_templates: choices.clone(),
    };
    let mut bulk = click.clone();
    bulk.id = Uuid::new_v4();
    bulk.expected_revision = 1;
    bulk.field = "paper:clipboard".into();
    for request in [&click, &click, &bulk] {
        let _: AutomationState = json(
            server
                .agent
                .put(server.url(&base))
                .header("Authorization", server.auth())
                .send_json(request)?,
        )?;
    }
    let export: CollectionExport = json(server.post("/collection/export?full=true", &())?)?;
    let response = server.get(&format!("/collection/exports/{}", export.id))?;
    let mut zip = zip::ZipArchive::new(Cursor::new(response.into_body().read_to_vec()?))?;
    let file = zip.by_name(&format!("jobs/{}/automation.json", job.id))?;
    let journal: Value = serde_json::from_reader(file)?;
    let events = journal["events"].as_array().context("missing events")?;
    let clicked: Vec<_> = events
        .iter()
        .filter(|event| event["id"] == click.id.to_string())
        .collect();
    let [clicked] = clicked.as_slice() else {
        bail!("a retried click should be exported exactly once")
    };
    assert_eq!(clicked["shown_templates"], serde_json::to_value(choices)?);
    assert!(clicked["feedback"].as_array().unwrap().iter().any(|field| {
        field["field"] == "paper.template" && field["explicit"] == true && field["selected"] == "2"
    }));
    let bulk = events
        .iter()
        .find(|event| event["id"] == bulk.id.to_string())
        .context("missing bulk draft")?;
    assert!(bulk.get("shown_templates").is_none());
    Ok(())
}

#[test]
fn textbook_title_lookup_preserves_the_draft_until_adopted() -> Result<()> {
    let server = Server::start()?;
    let job = server.import_bytes(DOCX, &textbook_docx("This is a story about a bridge.")?)?;
    let recording = recordings::start_import(&server, &job, "1.wav")?;
    recordings::finished_import(&server, &job, &recording)?;
    let base = format!("/jobs/{}", job.id);
    let ready: Job = json(server.get(&base)?)?;
    let accepted: Job = json(server.post(
        &format!("{base}/accept"),
        &VersionRequest {
            expected_version: ready.version,
        },
    )?)?;
    let draft: TextbookInputDraft =
        json(server.get(&format!("{base}/system-input/textbook-draft"))?)?;
    let unit_id = draft.config.units[0].unit_id.clone();
    let catalogue = serde_json::json!({
        "synced_at": 1, "paths": [{
            "version": {"id":"edition", "label":"人教版"},
            "stage": {"id":"stage", "label":"初中"},
            "grade": {"id":"7", "label":"七年级"},
            "volume": {"id":"upper", "label":"上册"},
            "unit": {"id":"3", "label":"Unit 3"},
            "lesson": {"id":"a", "label":"Section A"}
        }]
    });
    fs::write(
        server.directory.path().join("textbook-catalog.json"),
        serde_json::to_vec(&catalogue)?,
    )?;
    let path = server.directory.path().join("lexue-title-cache.json");
    let titles = [
        serde_json::json!({"scope":["edition","stage","7","upper","3","a"],
                           "chinese":"小桥的故事", "english":"A Little Bridge"}),
        serde_json::json!({"scope":["different","stage","7","upper","3","a"],
                           "chinese":"另一版本的名字", "english":"A Little Bridge"}),
    ];
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({"pairs":titles}))?,
    )?;
    let original = TextbookTitleRequest {
        expected_version: accepted.version,
        unit_id: unit_id.clone(),
        classification: TextbookClassification {
            version: "人教版".into(),
            stage: "初中".into(),
            grade: "七年级".into(),
            volume: "上册".into(),
            unit: "Unit03".into(),
        },
        lesson: "Section A".into(),
        name_zh: String::new(),
        name_en: "A Little Bridge".into(),
    };
    let route = format!("{base}/system-input/textbook-title");
    let response: TextbookTitleSuggestion = json(server.post(&route, &original)?)?;
    assert_eq!(response.title, "小桥的故事");
    assert_eq!(response.language, Language::Chinese);
    assert_eq!(response.origin, TextbookTitleOrigin::Published);
    let state: AutomationState = json(server.get(&format!("{base}/workflow"))?)?;
    assert!(state.draft.is_none());
    let state: Option<wordtts_protocol::SystemInputState> =
        json(server.get(&format!("{base}/system-input"))?)?;
    assert!(state.is_none());
    let after = TextbookTitleRequest {
        expected_version: accepted.version + 1,
        ..original.clone()
    };
    assert_eq!(server.post(&route, &after)?.status(), StatusCode::CONFLICT);
    let placeholder = TextbookTitleRequest {
        name_en: "Section A".into(),
        ..original.clone()
    };
    assert_eq!(
        server.post(&route, &placeholder)?.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut other = original.clone();
    other.classification.unit = "Unit 4".into();
    let mut unavailable = server.post(&route, &other)?;
    assert_eq!(unavailable.status(), StatusCode::CONFLICT);
    assert!(
        unavailable
            .body_mut()
            .read_to_string()?
            .contains("导入课名翻译模型")
    );
    let mut conflicting = titles.to_vec();
    let mut conflict = titles[0].clone();
    conflict["chinese"] = "桥的另一种译名".into();
    conflicting.push(conflict);
    fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({"pairs":conflicting}))?,
    )?;
    let mut uncertain = server.post(&route, &original)?;
    assert_eq!(uncertain.status(), StatusCode::CONFLICT);
    assert!(uncertain.body_mut().read_to_string()?.contains("多个译名"));

    let mut config = draft.config;
    config.units[0].name_zh = response.title;
    config.units[0].name_en = original.name_en;
    let adopted = AutomationDraftRequest {
        expected_revision: 0,
        config: SystemInputConfig::Textbook(config),
        id: Uuid::new_v4(),
        field: format!("textbook.{unit_id}.name_zh"),
        shown_templates: Vec::new(),
    };
    let _: AutomationState = json(
        server
            .agent
            .put(server.url(&format!("{base}/workflow/draft")))
            .header("Authorization", server.auth())
            .send_json(&adopted)?,
    )?;
    let journal: Value = serde_json::from_slice(&fs::read(
        server
            .directory
            .path()
            .join("jobs")
            .join(job.id.to_string())
            .join("automation.json"),
    )?)?;
    let events = journal["events"]
        .as_array()
        .context("missing automation events")?;
    let [suggestion, choice] = events.as_slice() else {
        bail!("expected one valid suggestion and one adoption");
    };
    assert_eq!(suggestion["decision"]["applied"], false);
    assert!(suggestion["decision"]["input_context"].is_string());
    let feedback = choice["feedback"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["field"] == adopted.field)
        .context("missing title feedback")?;
    assert_eq!(feedback["accepted_suggestion"], true);
    assert_eq!(feedback["suggestion_event_id"], suggestion["id"]);
    #[cfg(unix)]
    {
        let template = ("tokenizer.chat_template", "{{ messages }}");
        assert!(
            import_model(&server, "translation", template)?
                .translation_model
                .installed
        );
        for _ in 0..2 {
            let translated: TextbookTitleSuggestion = json(server.post(&route, &other)?)?;
            assert_eq!(translated.title, "小桥的故事");
            assert_eq!(translated.origin, TextbookTitleOrigin::LocalTranslation);
        }
        let launches = server
            .directory
            .path()
            .join("runtime/llama-b13005/translation-launches.log");
        assert_eq!(fs::read_to_string(launches)?.lines().count(), 2);
        let journal: Value = serde_json::from_slice(&fs::read(
            server
                .directory
                .path()
                .join("jobs")
                .join(job.id.to_string())
                .join("automation.json"),
        )?)?;
        let local: Vec<_> = journal["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["decision"]["evidence"] == "本机课名译稿")
            .collect();
        assert_eq!(local.len(), 1);
        let hash: String = Sha256::digest(gguf(template))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(local[0]["decision"]["model"], format!("sha256:{hash}"));
    }
    Ok(())
}

#[test]
fn review_applies_only_selected_input_and_preserves_a_later_manual_edit() -> Result<()> {
    let server = Server::start()?;
    import_test_model(&server)?;
    let job = server.import_bytes(DOCX, &textbook_docx("We walk across the little bridge.")?)?;
    let recording = recordings::start_import(&server, &job, "1.wav")?;
    recordings::finished_import(&server, &job, &recording)?;
    let base = format!("/jobs/{}", job.id);
    let ready: Job = json(server.get(&base)?)?;
    let job: Job = json(server.post(
        &format!("{base}/accept"),
        &VersionRequest {
            expected_version: ready.version,
        },
    )?)?;
    let draft: TextbookInputDraft =
        json(server.get(&format!("{base}/system-input/textbook-draft"))?)?;
    let mut config = draft.config;
    let unit_id = config.units[0].unit_id.clone();
    let empty = config.classification.clone();
    config.units[0].name_zh.clear();
    config.units[0].name_en = "A Little Bridge".into();
    config.units[0].lesson = "Section A".into();
    fs::write(
        server.directory.path().join("textbook-catalog.json"),
        serde_json::to_vec(&serde_json::json!({
            "synced_at": 1, "paths": [{
                "version": {"id":"edition", "label":"人教版"},
                "stage": {"id":"stage", "label":"初中"},
                "grade": {"id":"7", "label":"七年级"},
                "volume": {"id":"upper", "label":"上册"},
                "unit": {"id":"3", "label":"Unit 3"},
                "lesson": {"id":"a", "label":"Section A"}
            }]
        }))?,
    )?;
    fs::write(
        server.directory.path().join("lexue-title-cache.json"),
        serde_json::to_vec(&serde_json::json!({
            "pairs":[{"scope":["edition","stage","7","upper","3","a"],"chinese":"小桥的故事","english":"A Little Bridge"}]
        }))?,
    )?;
    save_draft(
        &server,
        &base,
        &AutomationDraftRequest {
            expected_revision: 0,
            id: Uuid::new_v4(),
            config: SystemInputConfig::Textbook(config.clone()),
            field: format!("textbook.{unit_id}.name_en"),
            shown_templates: Vec::new(),
        },
    )?;
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Input,
    };
    let route = format!("{base}/workflow/review");
    let offer: AutomationReview = json(server.post(&route, &request)?)?;
    let row = |label: &str| {
        offer
            .rows
            .iter()
            .position(|row| row.label.ends_with(label))
            .context("missing suggested row")
    };
    let placement = row("教材及课时")?;
    let title = row("中文名称")?;
    let original: AutomationState = json(server.get(&format!("{base}/workflow"))?)?;
    let Some(SystemInputConfig::Textbook(original)) = original.draft else {
        bail!("missing draft before accepting options")
    };
    assert_eq!(original, config);
    assert!(original.units[0].classification.is_none());

    let apply = format!("{route}/apply");
    let command = AutomationApplyReview {
        id: Uuid::new_v4(),
        request,
        revision: offer.revision.clone(),
        selected: vec![AutomationReviewChoice {
            explicit: true,
            row: placement,
            option: 0,
        }],
    };
    let adopted: AutomationState = json(server.post(&apply, &command)?)?;
    assert!(adopted.input_reviewed);
    let Some(SystemInputConfig::Textbook(mut adopted)) = adopted.draft else {
        bail!("missing adopted draft")
    };
    assert_eq!(adopted.classification, empty);
    assert_eq!(
        adopted.units[0].classification.as_ref().unwrap().unit,
        "Unit 3"
    );
    assert!(
        adopted.units[0].name_zh.is_empty(),
        "the unchecked name should remain blank"
    );
    adopted.units[0].name_zh = "用户手动确认的课名".into();
    save_draft(
        &server,
        &base,
        &AutomationDraftRequest {
            expected_revision: 2,
            id: Uuid::new_v4(),
            config: SystemInputConfig::Textbook(adopted.clone()),
            field: format!("textbook.{unit_id}.name_zh"),
            shown_templates: Vec::new(),
        },
    )?;
    let stale = AutomationApplyReview {
        id: Uuid::new_v4(),
        selected: vec![AutomationReviewChoice {
            explicit: true,
            row: title,
            option: 0,
        }],
        ..command.clone()
    };
    assert_eq!(server.post(&apply, &stale)?.status(), StatusCode::CONFLICT);
    let replay: AutomationState = json(server.post(&apply, &command)?)?;
    let Some(SystemInputConfig::Textbook(current)) = replay.draft else {
        bail!("missing draft after retry")
    };
    assert_eq!(current, adopted);
    assert!(
        json::<Option<wordtts_protocol::SystemInputState>>(
            server.get(&format!("{base}/system-input"))?
        )?
        .is_none()
    );
    Ok(())
}

#[test]
fn review_paper_keeps_unchecked_fields_and_checks_the_selected_templates_scope() -> Result<()> {
    let server = Server::start()?;
    import_test_model(&server)?;
    let job = server.import("武汉新题型-U4.docx")?;
    let imported = recordings::import_all_recordings(&server, &job)?;
    assert_eq!(
        imported.phase,
        RecordingPhase::Completed,
        "{:?}",
        imported.message
    );
    let base = format!("/jobs/{}", job.id);
    let ready: Job = json(server.get(&base)?)?;
    let job: Job = json(server.post(
        &format!("{base}/accept"),
        &VersionRequest {
            expected_version: ready.version,
        },
    )?)?;
    let layout_file = server
        .directory
        .path()
        .join("jobs")
        .join(job.id.to_string())
        .join("review-layout.json");
    let mut layout: Value = serde_json::from_slice(&fs::read(&layout_file)?)?;
    layout["paragraphs"]
        .as_array_mut()
        .context("missing source layout")?
        .insert(
            0,
            serde_json::json!({"number": 0, "text": "试卷类型：待确认"}),
        );
    fs::write(layout_file, serde_json::to_vec(&layout)?)?;
    let templates: Vec<_> = ["甲模板", "乙模板"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let question_types = ["听后选择", "听后应答", "模仿朗读", "听后转述-新题型"]
                .map(|label| serde_json::json!({"id": label, "label": label}));
            serde_json::json!({
                "id": (index + 1).to_string(), "label": name,
                "category": "listening_exam", "enabled": true,
                "province": {"id": "420000", "label": "湖北省"},
                "city": {"id": "420100", "label": "武汉市"},
                "stage": {"id": "2", "label": "初中"},
                "grade": {"id": "8", "label": "八年级"},
                "question_types": question_types,
            })
        })
        .collect();
    fs::write(
        server.directory.path().join("paper-template-catalog.json"),
        serde_json::to_vec(&serde_json::json!({"templates": templates, "synced_at": 1}))?,
    )?;
    let config: PaperConfig = serde_json::from_value(serde_json::json!({
        "name": "", "category": "listening_exam",
        "province_id": "", "province_label": "", "city_id": "", "city_label": "",
        "district_ids": [], "district_labels": [],
        "stage_id": "2", "stage_label": "初中", "grade_id": "8", "grade_label": "八年级",
        "year": 2026, "answer_time_minutes": 20, "template_id": "", "template_name": "",
    }))?;
    save_draft(
        &server,
        &base,
        &AutomationDraftRequest {
            expected_revision: 0,
            id: Uuid::new_v4(),
            config: SystemInputConfig::Paper(config.clone()),
            field: "paper:category".into(),
            shown_templates: Vec::new(),
        },
    )?;

    let route = format!("{base}/workflow/review");
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Input,
    };
    let offer: AutomationReview = json(server.post(&route, &request)?)?;
    let chosen = |label: &str, option| -> Result<_> {
        let row = offer
            .rows
            .iter()
            .position(|row| row.label == label)
            .with_context(|| format!("missing {label}: {:?}", offer.rows))?;
        Ok(AutomationReviewChoice {
            row,
            option,
            explicit: true,
        })
    };
    let template = chosen("试卷模板", 1)?;
    let labels: Vec<_> = offer.rows[template.row]
        .candidates
        .iter()
        .map(|candidate| candidate.label.as_str())
        .collect();
    assert_eq!(labels, ["甲模板", "乙模板"]);
    assert_eq!(offer.rows[template.row].recommended, None);
    let paper_type = chosen("试卷类型", 1)?;
    assert!(offer.rows[paper_type.row].recommended.is_none());
    assert_eq!(
        offer.rows[paper_type.row].candidates[paper_type.option].label,
        "期末模拟题"
    );
    let mut command = AutomationApplyReview {
        id: Uuid::new_v4(),
        request,
        revision: offer.revision.clone(),
        selected: vec![template],
    };
    let apply = format!("{route}/apply");
    assert_eq!(
        server.post(&apply, &command)?.status(),
        StatusCode::CONFLICT
    );
    let untouched: AutomationState = json(server.get(&format!("{base}/workflow"))?)?;
    let Some(SystemInputConfig::Paper(untouched)) = untouched.draft else {
        bail!("missing paper draft after a rejected selection");
    };
    assert_eq!(untouched, config);
    command.selected.push(chosen("省市及录入地区", 0)?);
    command.selected.push(paper_type);
    let applied: AutomationState = json(server.post(&apply, &command)?)?;
    let Some(SystemInputConfig::Paper(applied)) = applied.draft else {
        bail!("expected an editable paper draft");
    };
    assert_eq!(applied.template_name, "乙模板");
    assert_eq!(applied.city_label, "武汉市");
    assert!(applied.name.is_empty());
    assert_eq!(applied.year, 2026);
    assert_eq!(applied.paper_type_id.as_deref(), Some("2"));
    let journal: Value = serde_json::from_slice(&fs::read(
        server
            .directory
            .path()
            .join("jobs")
            .join(job.id.to_string())
            .join("automation.json"),
    )?)?;
    let feedback = journal["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["id"] == command.id.to_string())
        .context("missing approval feedback")?;
    assert_eq!(feedback["field"], "paper.template");
    assert_eq!(feedback["shown_templates"].as_array().unwrap().len(), 2);
    assert!(
        feedback["feedback"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| {
                field["field"] == "paper.template"
                    && field["selected"] == "2"
                    && field["explicit"] == true
            })
    );
    assert!(
        feedback["feedback"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| {
                field["field"] == "paper.type"
                    && field["selected"] == "2"
                    && field["explicit"] == true
            })
    );
    Ok(())
}

#[test]
fn review_saves_a_subset_of_roles_as_an_editable_draft() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("课文跟读-7上-Starter Unit 1 Hello.docx")?;
    let base = format!("/jobs/{}", job.id);
    let route = format!("{base}/workflow/review");
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Voices,
    };
    let before: AutomationReview = json(server.post(&route, &request)?)?;
    assert!(before.has_candidates());
    assert!(before.rows.iter().any(|row| {
        row.label.eq_ignore_ascii_case("Emma")
            && !row.candidates.is_empty()
            && row.recommended.is_none()
    }));
    let invalid = server.post(
        "/extensions/automation-model/import/decision",
        &serde_json::json!({"schema_version": 1}),
    )?;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let extensions: ExtensionsStatus = json(server.get("/extensions")?)?;
    assert!(!extensions.automation_model.installed);
    assert!(import_test_model(&server)?.automation_model.installed);
    let offer: AutomationReview = json(server.post(&route, &request)?)?;
    assert!(!offer.model_required);
    assert!(offer.rows.len() >= 2, "{:?}", offer.rows);
    for candidate in offer.rows.iter().flat_map(|row| &row.candidates) {
        let id = candidate
            .voice_id
            .as_deref()
            .context("missing catalog voice id")?;
        let voice = offer.voices.get(id).context("missing candidate profile")?;
        assert_eq!(candidate.label, voice.name);
        assert!(voice.gender.is_some() && voice.avatar_url.is_some());
    }
    assert_eq!(offer.voices[XUNFEI_AMANDA].gender, Some(VoiceRole::Female));
    assert_eq!(offer.voices[XUNFEI_GEORGE].gender, Some(VoiceRole::Male));
    let (row, suggestion) = offer
        .rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.label.eq_ignore_ascii_case("Emma"))
        .context("missing Emma's voice candidates")?;
    let command = AutomationApplyReview {
        id: Uuid::new_v4(),
        request,
        revision: offer.revision,
        selected: vec![AutomationReviewChoice {
            explicit: true,
            row,
            option: suggestion.recommended.unwrap_or(0),
        }],
    };
    let applied: AutomationState = json(server.post(&format!("{route}/apply"), &command)?)?;
    let draft = applied
        .voice_draft
        .context("missing the reviewed voice draft")?;
    assert_eq!(draft.settings.role_voices.len(), 1);
    let before = draft.settings.role_voices["emma"].clone();
    let after = if before == XUNFEI_AMANDA {
        XUNFEI_GEORGE
    } else {
        XUNFEI_AMANDA
    };
    assert_eq!(draft.settings.english, job.settings.english);
    assert_eq!(draft.settings.english_female, job.settings.english_female);
    assert_eq!(draft.settings.question_stem, job.settings.question_stem);
    let manual = AutomationVoiceChoiceRequest {
        id: Uuid::new_v4(),
        field: "role.emma".into(),
        before: Some(before),
        after: Some(after.into()),
    };
    assert_eq!(
        server
            .post(&format!("{base}/workflow/voice-choice"), &manual)?
            .status(),
        StatusCode::OK
    );
    let again: AutomationState = json(server.post(&format!("{route}/apply"), &command)?)?;
    assert_eq!(
        again.voice_draft.unwrap().settings.role_voices["emma"],
        after
    );
    let same: Job = json(server.get(&base)?)?;
    assert_eq!(same.stage, Stage::Draft);
    assert_eq!(same.settings, job.settings);
    assert!(same.audio.is_empty());
    Ok(())
}

#[test]
fn review_reuses_the_decision_on_apply() -> Result<()> {
    let mut server = Server::start()?;
    let cache = server.directory.path().join("xunfei-voices.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&cache)?)?;
    let mut voice = catalog["voices"][0].clone();
    voice["id"] = serde_json::json!("xunfei:common:99901");
    catalog["voices"].as_array_mut().unwrap().push(voice);
    fs::write(cache, serde_json::to_vec(&catalog)?)?;
    server.restart()?;
    import_test_model(&server)?;
    let dialogue = textbook_docx_with_paragraphs(&[
        "段落跟读",
        "Mr Yan: Welcome to our school.",
        "Reporter: How many students are here?",
    ])?;
    let job = server.import_bytes(DOCX, &dialogue)?;
    let route = format!("/jobs/{}/workflow/review", job.id);
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Voices,
    };
    let offer: AutomationReview = json(server.post(&route, &request)?)?;
    let (row, option) = offer
        .rows
        .iter()
        .enumerate()
        .find_map(|(index, row)| {
            row.label
                .eq_ignore_ascii_case("Mr Yan")
                .then_some((index, row.recommended?))
        })
        .context("missing a recommendation for Mr Yan")?;
    assert!(
        offer
            .rows
            .iter()
            .any(|row| row.label == "Reporter" && row.recommended.is_none())
    );
    let launches = server
        .directory
        .path()
        .join("runtime/llama-b13005/decision-launches.log");
    assert_eq!(fs::read_to_string(&launches)?.lines().count(), 2);
    let _: AutomationState = json(server.post(
        &format!("{route}/apply"),
        &AutomationApplyReview {
            id: Uuid::new_v4(),
            request,
            revision: offer.revision,
            selected: vec![AutomationReviewChoice {
                row,
                option,
                explicit: true,
            }],
        },
    )?)?;
    assert_eq!(fs::read_to_string(&launches)?.lines().count(), 2);
    Ok(())
}

#[test]
fn manual_voice_labels_export_with_the_original_judgment_input() -> Result<()> {
    let mut server = Server::start()?;
    let cache = server.directory.path().join("xunfei-voices.json");
    let mut catalog: Value = serde_json::from_slice(&fs::read(&cache)?)?;
    let mut voice = catalog["voices"][0].clone();
    voice["id"] = serde_json::json!("xunfei:common:99901");
    catalog["voices"].as_array_mut().unwrap().push(voice);
    fs::write(cache, serde_json::to_vec(&catalog)?)?;
    server.restart()?;
    let dialogue = textbook_docx_with_paragraphs(&[
        "段落跟读",
        "Mr Yan: Welcome to our school.",
        "Reporter: How many students are here?",
    ])?;
    let job = server.import_bytes(DOCX, &dialogue)?;
    let base = format!("/jobs/{}/workflow", job.id);
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Voices,
    };
    for _ in 0..2 {
        let offer: AutomationReview = json(server.post(&format!("{base}/review"), &request)?)?;
        assert!(offer.model_required);
        assert!(
            offer
                .rows
                .iter()
                .any(|row| row.label == "Reporter" && row.recommended.is_none())
        );
    }
    let choice = AutomationVoiceChoiceRequest {
        id: Uuid::new_v4(),
        field: "role.reporter".into(),
        before: None,
        after: Some(XUNFEI_AMANDA.into()),
    };
    let _: () = json(server.post(&format!("{base}/voice-choice"), &choice)?)?;
    let mut archive = export_collection(&server)?;
    let coverage: Value = serde_json::from_reader(archive.by_name("training/coverage.json")?)?;
    assert_eq!(coverage["decision_contract"], "wordtts-decision-v3");
    assert_eq!(coverage["tasks"][0]["grade"], "weak");
    assert_eq!(coverage["tasks"][0]["coverage"]["suggestions"], 1);
    assert_eq!(coverage["tasks"][0]["decision_examples"], 1);
    let mut labels = String::new();
    archive
        .by_name("training/decisions.jsonl")?
        .read_to_string(&mut labels)?;
    let label: Value = serde_json::from_str(&labels)?;
    assert_eq!(label["group"], coverage["tasks"][0]["source_text_sha256"]);
    assert_eq!(label["task"], "voice");
    assert_eq!(label["expected"], "female");
    assert!(label["model"].is_null());
    assert!(
        label["evidence"]
            .as_str()
            .unwrap()
            .contains("How many students are here?")
    );
    Ok(())
}

#[test]
fn manually_confirmed_paper_metadata_exports_decision_examples() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("武汉新题型-U4.docx")?;
    let base = format!("/jobs/{}", job.id);
    let assessment: wordtts_protocol::AutomationAssessment =
        json(server.get(&format!("{base}/automation"))?)?;
    for key in ["entry.paper_category", "entry.paper_type"] {
        assert!(
            assessment
                .facts
                .iter()
                .any(|fact| fact.key == key && fact.confidence >= 95)
        );
    }
    let config: PaperConfig = serde_json::from_value(serde_json::json!({
        "name": job.manuscript.title, "category": "listening_exam",
        "province_id": "", "province_label": "", "city_id": "", "city_label": "",
        "district_ids": [], "district_labels": [],
        "stage_id": "2", "stage_label": "初中", "grade_id": "8", "grade_label": "八年级",
        "paper_type_id": "3", "paper_type_label": "单元测试题",
        "year": 2026, "answer_time_minutes": 20, "template_id": "", "template_name": "",
    }))?;
    for (revision, field) in ["paper:clipboard", "paper:category", "paper.type"]
        .into_iter()
        .enumerate()
    {
        save_draft(
            &server,
            &base,
            &AutomationDraftRequest {
                expected_revision: revision as u64,
                id: Uuid::new_v4(),
                config: SystemInputConfig::Paper(config.clone()),
                field: field.into(),
                shown_templates: Vec::new(),
            },
        )?;
    }
    let mut labels = String::new();
    export_collection(&server)?
        .by_name("training/decisions.jsonl")?
        .read_to_string(&mut labels)?;
    let labels = labels
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(labels.len(), 2);
    let category = &labels[0];
    assert_eq!(category["task"], "paper_category");
    assert_eq!(category["expected"], "listening_exam");
    assert!(category["evidence"].as_str().unwrap().contains("听后选择"));
    assert_eq!(category["options"].as_array().unwrap().len(), 2);
    let paper_type = &labels[1];
    assert_eq!(paper_type["task"], "paper_type");
    assert_eq!(paper_type["expected"], "3");
    assert_eq!(paper_type["options"].as_array().unwrap().len(), 3);
    assert!(labels.iter().all(|label| label["model"].is_null()));
    Ok(())
}

#[test]
fn assessment_reads_declared_grade_from_saved_source_paragraphs() -> Result<()> {
    let server = Server::start()?;
    let paper = server.import("Unit5 Play by the rules信息获取专项.docx")?;
    let layout_file = server
        .directory
        .path()
        .join("jobs")
        .join(paper.id.to_string())
        .join("review-layout.json");
    let mut layout: Value = serde_json::from_slice(&fs::read(&layout_file)?)?;
    layout["paragraphs"]
        .as_array_mut()
        .context("missing source layout")?
        .insert(
            0,
            serde_json::json!({
                "number": 0, "text": "适用年级：８"
            }),
        );
    fs::write(layout_file, serde_json::to_vec(&layout)?)?;
    let assessment: wordtts_protocol::AutomationAssessment =
        json(server.get(&format!("/jobs/{}/automation", paper.id))?)?;
    assert!(
        assessment
            .facts
            .iter()
            .any(|fact| fact.key == "entry.grade" && fact.value == "八年级")
    );
    Ok(())
}

#[test]
fn preflight_preserves_import_and_waits_before_platform_write() -> Result<()> {
    let server = Server::start()?;
    let job = server.import_bytes(DOCX, &textbook_docx("A bridge in the forest.")?)?;
    let base = format!("/jobs/{}", job.id);
    let recording = recordings::start_import(&server, &job, "1.wav")?;
    recordings::finished_import(&server, &job, &recording)?;
    let ready: Job = json(server.get(&base)?)?;
    let draft: TextbookInputDraft =
        json(server.get(&format!("{base}/system-input/textbook-draft"))?)?;
    let mut config = draft.config;
    config.classification = TextbookClassification {
        version: "人教版".into(),
        stage: "初中".into(),
        grade: "七年级".into(),
        volume: "上册".into(),
        unit: "Unit 3".into(),
    };
    let unit = &mut config.units[0];
    unit.name_zh = "小桥的故事".into();
    unit.name_en = "A Little Bridge".into();
    unit.lesson = "Section A".into();
    let catalogue = serde_json::json!({
        "synced_at": 1, "paths": [{
            "version": {"id":"edition", "label":"人教版"},
            "stage": {"id":"stage", "label":"初中"},
            "grade": {"id":"7", "label":"七年级"},
            "volume": {"id":"upper", "label":"上册"},
            "unit": {"id":"3", "label":"Unit 3"},
            "lesson": {"id":"a", "label":"Section A"}
        }]
    });
    fs::write(
        server.directory.path().join("textbook-catalog.json"),
        serde_json::to_vec(&catalogue)?,
    )?;

    seed_title_cache(server.directory.path())?;
    save_draft(
        &server,
        &base,
        &AutomationDraftRequest {
            expected_revision: 0,
            id: Uuid::new_v4(),
            config: SystemInputConfig::Textbook(config),
            field: "textbook:batch".into(),
            shown_templates: vec![],
        },
    )?;
    let mut command = request(&ready, AutomationGoal::Platform);
    let plan: wordtts_protocol::WorkflowPlan =
        json(server.post(&format!("{base}/workflow/plan"), &command)?)?;
    ensure!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.units.len(), 1);
    assert_eq!(plan.recordings, vec![1]);
    assert_eq!(
        server
            .post(&format!("{base}/workflow/run"), &command)?
            .status(),
        StatusCode::CONFLICT
    );
    command.plan_id = Some(plan.plan_id);
    let _: AutomationState = json(server.post(&format!("{base}/workflow/run"), &command)?)?;
    let waited = until(|| {
        let state: AutomationState = json(server.get(&format!("{base}/workflow"))?)?;
        Ok(state.run.filter(|r| !r.status.is_active()))
    })?;
    assert_eq!(
        waited.blocker,
        Some(AutomationBlocker::AudioReview),
        "{:?}",
        waited.message
    );
    let current: Job = json(server.get(&base)?)?;
    assert_eq!(current.stage, Stage::Ready);
    assert!(current.approval.is_none());
    let input: Option<wordtts_protocol::SystemInputState> =
        json(server.get(&format!("{base}/system-input"))?)?;
    assert!(input.is_none());
    Ok(())
}

#[test]
fn input_review_compares_against_the_visible_plan_without_saving_unchecked_fields() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("模仿朗读-7上-U5-U6.docx")?;
    let route = format!("/jobs/{}/workflow", job.id);
    fs::write(
        server.directory.path().join("paper-template-catalog.json"),
        serde_json::to_vec(&serde_json::json!({"synced_at": 1, "templates": [{
            "id": "fixture", "label": "模仿朗读", "enabled": true, "category": "question_practice",
            "province": {"id":"440000","label":"广东省"}, "city":{"id":"440600","label":"佛山市"}
        }]}))?,
    )?;
    let plan: wordtts_protocol::WorkflowPlan = json(server.post(
        &format!("{route}/plan"),
        &request(&job, AutomationGoal::Platform),
    )?)?;
    let required: Vec<_> = plan
        .issues
        .iter()
        .filter(|i| i.kind != wordtts_protocol::IssueKind::Notice)
        .map(|i| i.message.as_str())
        .collect();
    assert_eq!(required, ["请选择省份"]);
    let Some(SystemInputConfig::Paper(visible)) = plan.config else {
        anyhow::bail!("missing paper")
    };
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Input,
    };
    let offer: AutomationReview = json(server.post(&format!("{route}/review"), &request)?)?;
    let row = offer
        .rows
        .iter()
        .position(|r| r.label == "试卷名称")
        .context("missing title")?;
    assert_eq!(offer.rows[row].current.as_ref(), Some(&visible.name));
    assert!(!visible.grade_id.is_empty());
    let applied: AutomationState = json(server.post(
        &format!("{route}/review/apply"),
        &AutomationApplyReview {
            id: Uuid::new_v4(),
            request,
            revision: offer.revision,
            selected: vec![AutomationReviewChoice {
                row,
                option: 0,
                explicit: true,
            }],
        },
    )?)?;
    let Some(SystemInputConfig::Paper(saved)) = applied.draft else {
        anyhow::bail!("missing draft")
    };
    assert_eq!(saved.name, visible.name);
    assert!(saved.grade_id.is_empty());
    assert!(!applied.paper_category_confirmed);
    assert!(applied.run.is_none());
    Ok(())
}
