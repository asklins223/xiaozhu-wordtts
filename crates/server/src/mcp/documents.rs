use std::collections::HashSet;
use std::ops::Range;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationAssessment, AutomationGoal, AutomationRunRequest, AutomationState,
    AutomationStopRequest, GenerateRequest, Job, JobPage, JobProgress, Language,
    MAX_JSON_RESPONSE_BYTES, SegmentEdit, Stage, SystemInputState, VersionRequest, Voice,
    VoiceCatalogStatus, VoiceSettings, VoiceSettingsRequest,
};

use super::{ToolError, ToolResult, WordTtsMcp, reply};

#[derive(Deserialize, JsonSchema)]
pub(super) struct JobId {
    pub(super) job_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
pub(super) struct JobVersion {
    pub(super) job_id: Uuid,
    /// Latest version returned by WordTTS for the job.
    pub(super) expected_version: u64,
}

#[derive(Deserialize, JsonSchema)]
struct JobsQuery {
    #[serde(default)]
    archived: bool,
    /// Pass the next_cursor from the preceding page.
    before: Option<Uuid>,
}

#[derive(Deserialize, JsonSchema)]
struct ReadJob {
    job_id: Uuid,
    /// Zero-based offset in the document's segment order.
    #[serde(default)]
    offset: usize,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
    /// Include parsed sections, questions and answers used by the platform plan.
    #[serde(default)]
    include_review: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum VoiceLanguage {
    Chinese,
    English,
}

#[derive(Deserialize, JsonSchema)]
struct VoicesQuery {
    language: Option<VoiceLanguage>,
    /// Match a voice's ID, name, locale or tag.
    keyword: Option<String>,
    #[serde(default)]
    offset: usize,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum WorkflowGoal {
    /// Generate and verify the audio so it can be reviewed or exported.
    Audio,
    /// Generate, accept and submit to the teaching platform with read-back verification.
    Platform,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Intent {
    #[default]
    RefreshChanged,
    FillMissing,
    ReplaceRecordings,
    RegenerateAll,
}

#[derive(Deserialize, JsonSchema)]
struct SpeechReview {
    job_id: Uuid,
    operation_id: Uuid,
    /// Supply only the exact works_id explicitly verified by the user after lookup.
    confirm_match: Option<String>,
    /// Supply only after the user inspected the account and confirmed no matching submission.
    confirm_absent_name: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct StartWorkflow {
    job_id: Uuid,
    expected_version: u64,
    /// Client-generated UUID. Reuse it when retransmitting the same start call.
    request_id: Uuid,
    goal: WorkflowGoal,
    /// Preserve recordings by default. Replacements or forced regeneration may incur charges.
    #[serde(default)]
    intent: Intent,
    /// Preview only. Returns the plan_id required before paid synthesis or platform submission.
    #[serde(default)]
    preview: bool,
    plan_id: Option<String>,
    /// Set only with explicit user permission for this exact plan.
    #[serde(default)]
    submit_verified_plan: bool,
    /// Explicit takeover of a matching in-progress generation.
    adopt_generation: Option<u64>,
    /// Complete set of IDs to speak. Omit to use the current document selection.
    segment_ids: Option<Vec<u32>>,
    /// Voice settings returned by wordtts_get_job. Supports english, chinese,
    /// english_male, english_female, question_stem, role_voices, speed_percent,
    /// slot_params and role_params. Omit to reuse the saved settings.
    #[schemars(with = "Option<Map<String, Value>>")]
    settings: Option<VoiceSettings>,
}

#[derive(Deserialize, JsonSchema)]
struct StopWorkflow {
    job_id: Uuid,
    run_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
struct SaveVoiceSettings {
    job_id: Uuid,
    expected_version: u64,
    /// Voice settings object returned by wordtts_get_job, with the desired edits.
    #[schemars(with = "Map<String, Value>")]
    settings: VoiceSettings,
}

#[tool_router(router = document_tools, vis = "pub(super)")]
impl WordTtsMcp {
    #[tool(
        name = "wordtts_list_jobs",
        description = "List WordTTS jobs shared with the desktop app and find their IDs.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_jobs(&self, Parameters(args): Parameters<JobsQuery>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let mut path = format!("/jobs?archived={}", args.archived);
                    if let Some(before) = args.before {
                        path.push_str(&format!("&before={before}"));
                    }
                    api.get::<JobPage>(&path)
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_get_job",
        description = "Read WordTTS job metadata, version, voice settings and paginated segments with audio metadata. Optionally inspect the parsed textbook or exam structure.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_job(&self, Parameters(args): Parameters<ReadJob>) -> CallToolResult {
        reply(self.backend.call(move |api| {
            let job: Job = api.get(&format!("/jobs/{}", args.job_id))?;
            let total = job.manuscript.segments.len();
            let (range, next_offset) = page(total, args.offset, args.limit)?;
            let segments = &job.manuscript.segments[range];
            let audio: Vec<_> = job.audio.iter().filter(|clip| {
                segments.iter().any(|segment| segment.id == clip.segment_id)
            }).collect();
            Ok(json!({
                "job": job_info(&job),
                "segments": segments,
                "audio": audio,
                "next_offset": next_offset,
                "review": if args.include_review { job.manuscript.review.as_ref() } else { None },
            }))
        }).await)
    }

    #[tool(
        name = "wordtts_get_status",
        description = "Poll WordTTS generation, automation and platform status. Includes the browser login challenge, workflow waiting reason and current versions. Use wordtts_get_input for the plan and detailed receipts.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_status(&self, Parameters(args): Parameters<JobId>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let path = format!("/jobs/{}", args.job_id);
                    let workflow: AutomationState = api.get(&format!("{path}/workflow"))?;
                    let progress_response = api.get_file(&format!("{path}/progress"))?;
                    let generation = progress_response
                        .headers()
                        .get("x-wordtts-generation")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok());
                    let progress: JobProgress = progress_response
                        .into_body()
                        .into_with_config()
                        .limit(MAX_JSON_RESPONSE_BYTES)
                        .read_json()
                        .map_err(ToolError::internal)?;
                    let input = if progress.stage == Stage::Accepted {
                        let input: Option<SystemInputState> =
                            api.get(&format!("{path}/system-input"))?;
                        match (input, generation) {
                            (Some(state), Some(generation)) => {
                                (state.plan.audio_revision == generation && state.consistent())
                                    .then_some(state)
                            }
                            (Some(state), None) if state.consistent() => {
                                let job: Job = api.get(&path)?;
                                state.current_for(&job).then_some(state)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Ok(json!({
                        "job_id": args.job_id,
                        "generation_progress": progress,
                        "workflow": workflow,
                        "system_input": input.as_ref().map(|input| json!({
                            "version": input.version,
                            "run_id": input.run_id,
                            "status": input.status,
                            "can_run": input.can_run(),
                        })),
                    }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_list_voices",
        description = "List available Xunfei voices with their IDs. Call wordtts_refresh_voices if needs_sync is true.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_voices(&self, Parameters(args): Parameters<VoicesQuery>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let status: VoiceCatalogStatus = api.get("/voices/status")?;
                    let voices: Vec<Voice> = api.get("/voices")?;
                    voice_page(voices, args, status.needs_sync)
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_refresh_voices",
        description = "Refresh the local Xunfei voice catalog from Xunfei.",
        annotations(destructive_hint = false)
    )]
    async fn refresh_voices(&self) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let voices: Vec<Voice> = api.post("/voices/refresh", &())?;
                    Ok(json!({ "total": voices.len() }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_save_voice_settings",
        description = "Save voice IDs and speech parameters on a job, including selections for individual speakers.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn save_voice_settings(
        &self,
        Parameters(args): Parameters<SaveVoiceSettings>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let job: Job = api.put(
                        &format!("/jobs/{}/voice-settings", args.job_id),
                        &VoiceSettingsRequest {
                            expected_version: args.expected_version,
                            settings: args.settings,
                        },
                    )?;
                    Ok(json!({ "job": job_info(&job) }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_start_workflow",
        description = "Preview with preview=true first. Show the plan and submit the returned plan_id with the same scope. Default pauses for audio review. Only use submit_verified_plan with explicit permission. Poll wordtts_get_status.",
        annotations(destructive_hint = false, idempotent_hint = true)
    )]
    async fn start_workflow(&self, Parameters(args): Parameters<StartWorkflow>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let path = format!("/jobs/{}", args.job_id);
                    let job: Job = api.get(&path)?;
                    let segments = select_segments(&job, args.segment_ids)?;
                    let request = AutomationRunRequest {
                        plan_id: args.plan_id,
                        submission: if args.submit_verified_plan {
                            wordtts_protocol::SubmissionPolicy::SubmitVerifiedPlan
                        } else {
                            Default::default()
                        },
                        adopt_generation: args.adopt_generation,
                        id: args.request_id,
                        goal: match args.goal {
                            WorkflowGoal::Audio => AutomationGoal::Audio,
                            WorkflowGoal::Platform => AutomationGoal::Platform,
                        },
                        generation: GenerateRequest {
                            intent: match args.intent {
                                Intent::RefreshChanged => {
                                    wordtts_protocol::GenerationIntent::RefreshChanged
                                }
                                Intent::FillMissing => {
                                    wordtts_protocol::GenerationIntent::FillMissing
                                }
                                Intent::ReplaceRecordings => {
                                    wordtts_protocol::GenerationIntent::ReplaceRecordings
                                }
                                Intent::RegenerateAll => {
                                    wordtts_protocol::GenerationIntent::RegenerateAll
                                }
                            },
                            expected_version: args.expected_version,
                            segments,
                            settings: args.settings.unwrap_or(job.settings),
                        },
                    };
                    if args.preview {
                        let plan: wordtts_protocol::WorkflowPlan =
                            api.post(&format!("{path}/workflow/plan"), &request)?;
                        return Ok(json!({"job_id":job.id,"plan":plan}));
                    }
                    let workflow: AutomationState =
                        api.post(&format!("{path}/workflow/run"), &request)?;
                    Ok(json!({ "job_id": job.id, "request_id": request.id, "workflow": workflow }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_check_speech",
        description = "Look up a pending Xunfei work by operation_id. Leave both confirmation fields empty for lookup. Only confirm a match or absence after explicit human verification. Does not submit a generation.",
        annotations(destructive_hint = false, idempotent_hint = false)
    )]
    async fn check_speech(&self, Parameters(args): Parameters<SpeechReview>) -> CallToolResult {
        use wordtts_protocol::{SpeechCheck, SpeechResolution};
        reply(
            self.backend
                .call(move |api| {
                    let resolution = match (args.confirm_match, args.confirm_absent_name) {
                        (None, None) => SpeechResolution::Lookup,
                        (Some(works_id), None) => SpeechResolution::ConfirmMatch { works_id },
                        (None, Some(checked_name)) => {
                            SpeechResolution::ConfirmAbsent { checked_name }
                        }
                        _ => return Err(ToolError::invalid("只能选择一种核对结果")),
                    };
                    let result: Option<String> = api.post(
                        &format!("/jobs/{}/workflow/speech-check", args.job_id),
                        &SpeechCheck {
                            operation_id: args.operation_id,
                            resolution,
                        },
                    )?;
                    Ok(json!({"operation_id":args.operation_id,"works_id":result}))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_stop_workflow",
        description = "Request a safe stop for the workflow identified by run_id. Poll status to see completed output and any units awaiting reconciliation.",
        annotations(destructive_hint = false, idempotent_hint = true)
    )]
    async fn stop_workflow(&self, Parameters(args): Parameters<StopWorkflow>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.post::<AutomationState>(
                        &format!("/jobs/{}/workflow/stop", args.job_id),
                        &AutomationStopRequest {
                            run_id: args.run_id,
                        },
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_accept_audio",
        description = "Verify and accept completed audio for the current job version before preparing a manual platform entry plan.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn accept_audio(&self, Parameters(args): Parameters<JobVersion>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let job: Job = api.post(
                        &format!("/jobs/{}/accept", args.job_id),
                        &VersionRequest {
                            expected_version: args.expected_version,
                        },
                    )?;
                    Ok(json!({ "job": job_info(&job) }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_assess_document",
        description = "Inspect document-derived facts for platform destination and voice choices, with confidence and source information.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn assess_document(&self, Parameters(args): Parameters<JobId>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.get::<AutomationAssessment>(&format!("/jobs/{}/automation", args.job_id))
                })
                .await,
        )
    }
}

pub(super) fn job_info(job: &Job) -> Value {
    json!({
        "job_id": job.id,
        "version": job.version,
        "stage": job.stage,
        "archived": job.archived,
        "generation": job.generation,
        "title": job.manuscript.title,
        "filename": job.manuscript.filename,
        "format": job.manuscript.format,
        "entry_kind": job.manuscript.review.as_ref().and_then(|review| review.kind.entry_kind()),
        "total_segments": job.manuscript.segments.len(),
        "settings": job.settings,
        "generation_paused": job.generation_paused,
        "generation_stopped": job.generation_stopped,
        "error": job.error,
    })
}

pub(super) fn page(
    total: usize,
    offset: usize,
    limit: Option<usize>,
) -> ToolResult<(Range<usize>, Option<usize>)> {
    let limit = limit.unwrap_or(20);
    if !(1..=100).contains(&limit) || offset > total {
        return Err(ToolError::invalid("分页范围无效，limit 应为 1 至 100"));
    }
    let end = total.min(offset.saturating_add(limit));
    Ok((offset..end, (end < total).then_some(end)))
}

fn voice_page(mut voices: Vec<Voice>, args: VoicesQuery, needs_sync: bool) -> ToolResult<Value> {
    let language = args.language.map(|language| match language {
        VoiceLanguage::Chinese => Language::Chinese,
        VoiceLanguage::English => Language::English,
    });
    let keyword = args.keyword.map(|word| word.trim().to_lowercase());
    voices.retain(|voice| {
        language.is_none_or(|language| voice.supports_language(language))
            && keyword.as_ref().is_none_or(|word| {
                [&voice.id, &voice.name, &voice.locale]
                    .into_iter()
                    .chain(&voice.tags)
                    .any(|value| value.to_lowercase().contains(word))
            })
    });
    let (range, next_offset) = page(voices.len(), args.offset, args.limit)?;
    Ok(json!({
        "voices": &voices[range], "total": voices.len(),
        "next_offset": next_offset, "needs_sync": needs_sync,
    }))
}

fn select_segments(job: &Job, selected: Option<Vec<u32>>) -> ToolResult<Vec<SegmentEdit>> {
    let mut selection = selected
        .map(|ids| {
            let count = ids.len();
            let unique: HashSet<_> = ids.into_iter().collect();
            if unique.len() != count || unique.is_empty() {
                return Err(ToolError::invalid("朗读段落编号必须非空且不能重复"));
            }
            Ok(unique)
        })
        .transpose()?;
    let edits = job
        .manuscript
        .segments
        .iter()
        .map(|segment| SegmentEdit {
            id: segment.id,
            included: selection
                .as_mut()
                .map_or(segment.included, |ids| ids.remove(&segment.id)),
        })
        .collect();
    if selection.is_some_and(|ids| !ids.is_empty()) {
        return Err(ToolError::invalid("选择的段落编号不在任务中"));
    }
    Ok(edits)
}
