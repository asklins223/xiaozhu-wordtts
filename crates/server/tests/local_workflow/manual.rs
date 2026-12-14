use super::*;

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
        .send_json(&wordtts_protocol::VoiceSettingsRequest {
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
    let mut request = automation::request(&reopened, wordtts_protocol::AutomationGoal::Audio);
    request.generation.segments[0].included = false;
    let plan: wordtts_protocol::WorkflowPlan =
        json(server.post(&format!("/jobs/{}/workflow/plan", saved.id), &request)?)?;
    assert_eq!(plan.scheduled, vec![2]);
    let after: Job = json(server.get(&format!("/jobs/{}", saved.id))?)?;
    assert_eq!(after.version, reopened.version);
    assert_eq!(after.stage, Stage::Draft);
    assert_eq!(after.settings, reopened.settings);
    Ok(())
}
