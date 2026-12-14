use super::super::{Action, Event};
use super::*;
use serde_json::json;
use wordtts_protocol::{AutomationGoal, AutomationPhase, AutomationRun, AutomationStatus};

fn setup() -> Result<(tempfile::TempDir, Store, Uuid)> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().to_owned())?;
    let id = Uuid::new_v4();
    fs::create_dir_all(store.job_dir(id))?;
    Ok((dir, store, id))
}

fn event(action: Action) -> Event {
    Event {
        id: Uuid::new_v4(),
        at_ms: 0,
        run_id: None,
        job_version: 1,
        audio_revision: 0,
        action,
    }
}

fn configuration() -> Event {
    event(Action::Configuration {
        context: "x".into(),
        input_version: 1,
    })
}

fn fill(journal: &mut Journal, count: usize) {
    journal.recent.events.resize_with(count, configuration);
}

#[test]
fn sealed_commands_and_finished_runs_survive_new_saves_and_reload() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let mut journal = Journal::default();
    fill(&mut journal, PAGE_EVENTS - 1);
    journal.save(&store, id)?;
    assert!(journal.pages.is_empty());
    let last = configuration();
    let key = last.id;
    assert!(!journal.repeated(key, "start", &1)?);
    journal.recent.events.push(last);
    journal.finish_run(AutomationRun {
        id: key,
        goal: AutomationGoal::Audio,
        phase: AutomationPhase::Generating,
        status: AutomationStatus::Completed,
        message: None,
        blocker: None,
        finished_job_version: Some(1),
        finished_input_version: None,
    });
    journal.save(&store, id)?;
    assert_eq!(journal.pages.len(), 1);
    assert!(journal.recent.events.is_empty());
    assert!(journal.contains(key));
    let old_head = Journal::load(&store, id)?;
    let original = old_head.snapshot()?;
    fill(&mut journal, PAGE_EVENTS);
    journal.save(&store, id)?;
    journal.recent.events.push(configuration());
    journal.save(&store, id)?;
    assert_eq!(old_head.snapshot()?, original);
    let (state, count) = Journal::summary(&store, id)?;
    assert_eq!(state.seq, 4);
    assert_eq!(count, PAGE_EVENTS * 2 + 1);
    store.workflow_pages.lock().unwrap().remove_job(id);
    let mut loaded = Journal::load(&store, id)?;
    assert_eq!(loaded.history.len(), 2);
    assert!(loaded.repeated(key, "start", &1)?);
    assert!(loaded.repeated(key, "start", &2).is_err());
    assert_eq!(
        loaded.result(key).unwrap().status,
        AutomationStatus::Completed
    );
    let mut flat: Journal = serde_json::from_slice(&loaded.snapshot()?)?;
    assert!(flat.pages.is_empty());
    assert_eq!(flat.event_count(), count);
    assert!(
        flat.events()
            .map(|e| e.id)
            .eq(journal.events().map(|e| e.id))
    );
    assert!(flat.repeated(key, "start", &1)?);
    assert_eq!(flat.result(key).unwrap().finished_job_version, Some(1));
    Ok(())
}

#[test]
fn explicit_feedback_matches_suggestions_from_a_prior_page() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let mut journal = Journal::default();
    let suggestion = event(Action::Suggestion {
        decision: serde_json::from_value(json!({
            "field": "paper.city", "catalog": "paper", "suggested": "fs", "applied": false,
            "candidates": [{"id":"fs","label":"佛山","score":100}],
            "evidence":"佛山七上",
            "model_input":{"task":"city", "evidence":"佛山七上", "options":[
                {"id":"fs","label":"佛山"},{"id":"gz","label":"广州"}
            ]}
        }))?,
    });
    let suggested = suggestion.id;
    journal.recent.events.push(suggestion);
    fill(&mut journal, PAGE_EVENTS);
    journal.save(&store, id)?;
    let mut journal = Journal::load(&store, id)?;
    let choice = journal.feedback(1, "paper.city".into(), None, Some("fs".into()), true);
    assert_eq!(choice.suggestion_event_id, Some(suggested));
    assert_eq!(choice.accepted_suggestion, Some(true));
    journal.recent.events.push(event(Action::ManualChoice {
        field: "paper.city".into(),
        before: None,
        after: "fs".into(),
        catalog: None,
        feedback: vec![choice],
        shown_templates: vec![],
    }));
    fill(&mut journal, PAGE_EVENTS);
    journal.save(&store, id)?;
    store.workflow_pages.lock().unwrap().remove_job(id);
    let loaded = Journal::load(&store, id)?;
    assert!(loaded.explicitly_selected("paper.city", "fs"));
    assert_eq!(loaded.coverage().confirmed_suggestions, 1);
    let mut labels = Vec::new();
    assert_eq!(loaded.write_labels(&store, id, "test", &mut labels)?, 1);
    let label: serde_json::Value = serde_json::from_slice(&labels)?;
    assert_eq!(label["expected"], "fs");
    assert_eq!(label["suggestion_event_id"], suggested.to_string());
    Ok(())
}

#[test]
fn failed_publication_preserves_last_commit_and_allows_retry() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let base = store.job_dir(id);
    let mut journal = Journal::default();
    fill(&mut journal, PAGE_EVENTS - 1);
    journal.save(&store, id)?;
    let original = fs::read(base.join(FILE))?;
    // A directory at the destination forces the atomic rename to fail.
    fs::rename(base.join(FILE), base.join("prior"))?;
    fs::create_dir(base.join(FILE))?;
    fill(&mut journal, PAGE_EVENTS);
    assert!(journal.save(&store, id).is_err());
    assert_eq!(journal.state.seq, 1);
    assert_eq!(journal.recent.events.len(), PAGE_EVENTS);
    assert!(journal.pages.is_empty());
    fs::remove_dir(base.join(FILE))?;
    fs::rename(base.join("prior"), base.join(FILE))?;
    assert_eq!(fs::read(base.join(FILE))?, original);
    // Simulate a crash between durable page write and publication of the head.
    let bytes = serde_json::to_vec(&journal.recent)?;
    fs::write(
        base.join(DIRECTORY)
            .join(format!("{}.json", digest(&bytes))),
        bytes,
    )?;
    assert_eq!(Journal::load(&store, id)?.event_count(), PAGE_EVENTS - 1);
    journal.save(&store, id)?;
    let loaded = Journal::load(&store, id)?;
    assert_eq!(loaded.event_count(), PAGE_EVENTS);
    assert_eq!(loaded.state.seq, 2);
    Ok(())
}

#[test]
fn oversized_records_seal_early_and_corrupt_history_is_never_reused() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let mut journal = Journal::default();
    journal.recent.events.push(event(Action::Configuration {
        context: "a".repeat(PAGE_BYTES),
        input_version: 1,
    }));
    journal.save(&store, id)?;
    let base = store.job_dir(id);
    let head = fs::read(base.join(FILE))?;
    let path = base
        .join(DIRECTORY)
        .join(format!("{}.json", journal.pages[0].sha256));
    let original = fs::read(&path)?;
    assert_eq!(Journal::load(&store, id)?.event_count(), 1);
    fs::write(&path, b"invalid")?;
    assert!(Journal::load(&store, id).is_err());
    store.workflow_pages.lock().unwrap().remove_job(id);
    assert!(Journal::load(&store, id).is_err());
    fs::remove_file(&path)?;
    assert!(Journal::load(&store, id).is_err());
    assert_eq!(fs::read(base.join(FILE))?, head);
    fs::write(&path, original)?;
    assert!(Journal::load(&store, id).is_ok());
    journal.pages[0].count += 1;
    write_json(&base.join(FILE), &journal)?;
    assert!(Journal::load(&store, id).is_err());
    journal.pages[0].sha256 = "../other".into();
    write_json(&base.join(FILE), &journal)?;
    assert!(Journal::summary(&store, id).is_err());
    Ok(())
}

#[test]
fn a_missing_or_incompatible_head_cannot_reset_existing_history() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let path = store.job_dir(id).join(FILE);
    let mut journal = Journal::load(&store, id)?;
    assert_eq!(journal.event_count(), 0);
    fill(&mut journal, PAGE_EVENTS);
    journal.save(&store, id)?;
    let committed = fs::read(&path)?;
    fs::remove_file(&path)?;
    assert!(Journal::summary(&store, id).is_err());
    assert!(Journal::load(&store, id).is_err());
    let mut invalid: serde_json::Value = serde_json::from_slice(&committed)?;
    invalid["schema_version"] = json!(VERSION + 1);
    write_json(&path, &invalid)?;
    assert!(Journal::load(&store, id).is_err());
    fs::write(&path, committed)?;
    assert_eq!(Journal::load(&store, id)?.event_count(), PAGE_EVENTS);
    Ok(())
}

#[test]
fn loads_v1_manual_history_without_losing_events() -> Result<()> {
    let (_dir, store, id) = setup()?;
    let path = store.job_dir(id).join(FILE);
    write_json(
        &path,
        &json!({"schema_version":1,"state":AutomationState::default(),"events":[configuration()]}),
    )?;
    let old = fs::read(&path)?;
    let mut j = Journal::load(&store, id)?;
    assert_eq!(j.event_count(), 1);
    j.save(&store, id)?;
    assert_eq!(
        fs::read(store.job_dir(id).join("automation-v1.backup.json"))?,
        old
    );
    assert_eq!(Journal::load(&store, id)?.event_count(), 1);
    Ok(())
}
