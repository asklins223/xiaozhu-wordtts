use super::*;
use wordtts_protocol::{
    AutomationApplyReview, AutomationGoal, AutomationReview, AutomationReviewChoice,
    AutomationReviewKind, AutomationReviewRequest, AutomationState, VoiceParams,
    VoiceSettingsRequest, WorkflowPlan,
};

#[test]
fn a_small_catalog_can_cover_a_whole_textbook_dialogue() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("人教九上课文跟读U1.docx")?;
    let plan: WorkflowPlan = json(server.post(
        &format!("/jobs/{}/workflow/plan", job.id),
        &automation::request(&job, AutomationGoal::Audio),
    )?)?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.settings.role_voices["reporter"], XUNFEI_AMANDA);
    assert_eq!(plan.settings.role_voices["mr yan"], XUNFEI_GEORGE);
    Ok(())
}

#[test]
fn unassigned_host_inherits_the_current_default_without_opening_voice_settings() -> Result<()> {
    let server = Server::start()?;
    let doc = paragraph_docx(&[
        "课文跟读",
        "语篇跟读",
        "Auto-loving girl",
        "Host: Welcome to Youth Now!",
        "Linda: Thank you for inviting me here.",
        "Host: Tell us about yourself.",
    ])?;
    let job = server.import_bytes(DOCX, &doc)?;
    let preview = |settings: VoiceSettings| -> Result<WorkflowPlan> {
        let mut run = automation::request(&job, AutomationGoal::Audio);
        run.generation.settings = settings;
        json(server.post(&format!("/jobs/{}/workflow/plan", job.id), &run)?)
    };
    let lines: Vec<_> = job
        .manuscript
        .segments
        .iter()
        .flat_map(|s| s.utterances())
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1].speaker, Some("Host"));
    assert_eq!(lines[2].speaker, Some("Linda"));
    let mut settings = job.settings.clone();
    let plan = preview(settings.clone())?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.scheduled, [1, 2, 3, 4]);
    assert!(plan.new_batches.iter().flatten().eq(plan.scheduled.iter()));
    assert!(!plan.settings.role_voices.contains_key("host"));
    assert!(
        lines
            .iter()
            .all(|line| plan.settings.voice_for(*line) == Some(XUNFEI_AMANDA))
    );

    settings
        .role_voices
        .insert("linda".into(), XUNFEI_GEORGE.into());
    settings.role_params.insert(
        "linda".into(),
        VoiceParams {
            rate: 40,
            ..Default::default()
        },
    );
    let plan = preview(settings.clone())?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.settings.voice_for(lines[1]), Some(XUNFEI_AMANDA));
    assert_eq!(plan.settings.voice_for(lines[2]), Some(XUNFEI_GEORGE));
    assert_eq!(plan.settings.params_for(lines[2]).rate, 40);
    assert_eq!(plan.settings.voice_for(lines[3]), Some(XUNFEI_AMANDA));

    settings.english_female = Some(XUNFEI_GEORGE.into());
    let plan = preview(settings.clone())?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.settings.voice_for(lines[1]), Some(XUNFEI_GEORGE));
    settings.english_female = Some("xunfei:common:99999".into());
    let plan = preview(settings)?;
    assert!(
        plan.issues
            .iter()
            .any(|i| i.kind == wordtts_protocol::IssueKind::Voice)
    );
    Ok(())
}

#[test]
fn shared_voice_for_title_and_both_speakers_survives_review_save_and_preflight() -> Result<()> {
    let server = Server::start()?;
    let doc = paragraph_docx(&[
        "课文跟读",
        "Reading for writing",
        "语篇跟读",
        "Auto-loving girl",
        "Host: Welcome to Youth Now!",
        "Linda: Thank you for inviting me here.",
    ])?;
    let job = server.import_bytes(DOCX, &doc)?;
    let base = format!("/jobs/{}", job.id);
    let review = format!("{base}/workflow/review");
    let request = AutomationReviewRequest {
        expected_version: job.version,
        kind: AutomationReviewKind::Voices,
    };
    let offer: AutomationReview = json(server.post(&review, &request)?)?;
    let mut selected = Vec::new();
    for role in ["Host", "Linda"] {
        let (row, suggestion) = offer
            .rows
            .iter()
            .enumerate()
            .find(|(_, item)| item.label == role)
            .with_context(|| format!("missing {role} in {:?}", offer.rows))?;
        let option = suggestion
            .candidates
            .iter()
            .position(|item| item.voice_id.as_deref() == Some(XUNFEI_AMANDA))
            .context("Amanda should be available even when the title uses her voice")?;
        selected.push(AutomationReviewChoice {
            explicit: true,
            row,
            option,
        });
    }
    let applied: AutomationState = json(server.post(
        &format!("{review}/apply"),
        &AutomationApplyReview {
            id: Uuid::new_v4(),
            request,
            revision: offer.revision,
            selected,
        },
    )?)?;
    let mut settings = applied.voice_draft.context("missing voice draft")?.settings;
    settings.role_params.insert(
        "linda".into(),
        VoiceParams {
            rate: 40,
            ..Default::default()
        },
    );
    let saved: Job = json(
        server
            .agent
            .put(server.url(&format!("{base}/voice-settings")))
            .header("Authorization", server.auth())
            .send_json(&VoiceSettingsRequest {
                expected_version: job.version,
                settings,
            })?,
    )?;
    for role in ["host", "linda"] {
        assert_eq!(saved.settings.role_voices[role], XUNFEI_AMANDA);
    }
    let plan: WorkflowPlan = json(server.post(
        &format!("{base}/workflow/plan"),
        &automation::request(&saved, AutomationGoal::Audio),
    )?)?;
    assert!(!plan.blocked(), "{:?}", plan.issues);
    assert_eq!(plan.settings.role_voices, saved.settings.role_voices);
    assert_eq!(plan.scheduled, [1, 2, 3]);
    let lines: Vec<_> = saved
        .manuscript
        .segments
        .iter()
        .flat_map(|s| s.utterances())
        .collect();
    assert_eq!(lines.len(), 3);
    for (line, (speaker, rate)) in
        lines
            .into_iter()
            .zip([(None, 50), (Some("Host"), 50), (Some("Linda"), 40)])
    {
        assert_eq!(line.speaker, speaker);
        assert_eq!(plan.settings.voice_for(line), Some(XUNFEI_AMANDA));
        assert_eq!(plan.settings.params_for(line).rate, rate);
    }
    Ok(())
}

#[test]
fn plain_paragraphs_and_voice_edit_without_models_or_plan() -> Result<()> {
    let server = Server::start()?;
    let doc = paragraph_docx(&["M: Hello there.", "W: Good morning."])?;
    let job = server.import_bytes("plain.docx", &doc)?;
    assert!(job.manuscript.review.is_none());
    assert_eq!(job.manuscript.segments.len(), 2);
    assert_eq!(job.manuscript.segments[0].text, "M: Hello there.");
    let response = server
        .agent
        .put(server.url(&format!("/jobs/{}/voice-settings", job.id)))
        .header("Authorization", server.auth())
        .send_json(&VoiceSettingsRequest {
            expected_version: job.version,
            settings: job.settings,
        })?;
    let saved: Job = json(response)?;
    let reopened: Job = json(server.get(&format!("/jobs/{}", saved.id))?)?;
    assert!(
        reopened
            .manuscript
            .segments
            .iter()
            .all(|s| s.script.is_empty() && s.included)
    );
    assert!(
        !server
            .directory
            .path()
            .join("jobs")
            .join(saved.id.to_string())
            .join("automation.json")
            .exists()
    );
    let mut request = automation::request(&reopened, AutomationGoal::Audio);
    request.generation.segments[0].included = false;
    let plan: WorkflowPlan =
        json(server.post(&format!("/jobs/{}/workflow/plan", saved.id), &request)?)?;
    assert_eq!(plan.scheduled, vec![2]);
    let after: Job = json(server.get(&format!("/jobs/{}", saved.id))?)?;
    assert_eq!(after.version, reopened.version);
    assert_eq!(after.stage, Stage::Draft);
    assert_eq!(after.settings, reopened.settings);
    Ok(())
}
