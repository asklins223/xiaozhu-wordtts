use std::collections::BTreeMap;
use std::io::Write;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wordtts_protocol::VoiceRole;

use super::{Action, CONTEXT_DIR, Journal, Store, is_hash, read_json};
use crate::automation::suggestions::{Answer, Decision, Input, Task};

#[derive(Serialize)]
struct Label<'a> {
    id: String,
    group: &'a str,
    job: Uuid,
    field: &'a str,
    suggestion_event_id: Uuid,
    #[serde(flatten)]
    input: &'a Input,
    expected: &'a str,
    model: Option<&'a str>,
    model_answer: Option<Answer>,
    accepted_suggestion: Option<bool>,
}

impl Journal {
    pub(in crate::automation) fn write_labels(
        &self,
        store: &Store,
        job: Uuid,
        group: &str,
        output: &mut impl Write,
    ) -> Result<usize> {
        let mut suggestions: BTreeMap<Uuid, (u64, &Decision)> = BTreeMap::new();
        let mut labels = BTreeMap::new();
        for event in self.events() {
            match &event.action {
                Action::Suggestion { decision } => {
                    suggestions.insert(event.id, (event.job_version, decision));
                }
                Action::ManualChoice {
                    field,
                    catalog,
                    feedback,
                    ..
                } => {
                    let bulk = [":clipboard", ":batch", ":configuration"]
                        .iter()
                        .any(|suffix| field.ends_with(suffix));
                    for choice in feedback {
                        if choice.explicit && !bulk || choice.previous != choice.selected {
                            labels.remove(choice.field.as_str());
                        }
                        // A submitted form can carry unchanged automatic defaults.
                        if bulk || !choice.explicit {
                            continue;
                        }
                        let Some((id, (version, decision))) = choice
                            .suggestion_event_id
                            .and_then(|id| suggestions.get(&id).map(|entry| (id, entry)))
                        else {
                            continue;
                        };
                        if *version != event.job_version || choice.field != decision.field {
                            continue;
                        }
                        let (Some(input), Some(selected)) =
                            (decision.model_input.as_ref(), choice.selected.as_deref())
                        else {
                            continue;
                        };
                        if !input.valid() {
                            continue;
                        }
                        let value = if input.task == Task::Voice {
                            catalog
                                .as_deref()
                                .and_then(|hash| voice_label(store, job, hash, selected))
                        } else {
                            Some(selected)
                        };
                        let Some(expected) = value.and_then(|value| choice_id(input, value)) else {
                            continue;
                        };
                        labels.insert(
                            choice.field.as_str(),
                            Label {
                                id: format!("{}:{}", event.id, choice.field),
                                group,
                                job,
                                field: &choice.field,
                                suggestion_event_id: id,
                                input,
                                expected,
                                model: decision.model.as_deref(),
                                model_answer: decision.model_answer,
                                accepted_suggestion: choice.accepted_suggestion,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        for label in labels.values() {
            serde_json::to_writer(&mut *output, label)?;
            output.write_all(b"\n")?;
        }
        Ok(labels.len())
    }
}

fn choice_id<'a>(input: &'a Input, value: &str) -> Option<&'a str> {
    let mut matches = input
        .options
        .iter()
        .filter(|option| option.id == value || option.label == value);
    let choice = matches.next()?;
    matches.next().is_none().then_some(choice.id.as_str())
}

fn voice_label(store: &Store, job: Uuid, hash: &str, id: &str) -> Option<&'static str> {
    #[derive(Deserialize)]
    struct Voice {
        id: String,
        gender: Option<VoiceRole>,
    }

    if !is_hash(hash) {
        return None;
    }
    let path = store
        .job_dir(job)
        .join(CONTEXT_DIR)
        .join(format!("{hash}.json"));
    let voices = read_json::<Vec<Voice>>(&path).ok()?;
    match voices.into_iter().find(|voice| voice.id == id)?.gender? {
        VoiceRole::Male => Some("male"),
        VoiceRole::Female => Some("female"),
    }
}
