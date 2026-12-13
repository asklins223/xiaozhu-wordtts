use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wordtts_protocol::{
    AutomationDraftRequest, AutomationState, CatalogSync, EntryKind, EntryLookup,
    EntryLookupRequest, Job, PaperConfig, PaperOptions, PaperTemplateCatalog, ReconcileRequest,
    SystemInputConfig, SystemInputRequest, SystemInputState, TextbookCatalog, TextbookConfig,
    TextbookInputDraft, VersionRequest,
};

use super::backend::Api;
use super::documents::{JobId, page};
use super::{ToolError, ToolResult, WordTtsMcp, reply};

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SyncCatalog {
    Textbook,
    PaperTemplates,
}

impl SyncCatalog {
    fn path(self) -> &'static str {
        match self {
            Self::Textbook => "/system-input/textbook-catalog/sync",
            Self::PaperTemplates => "/system-input/paper-templates/sync",
        }
    }
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Catalog {
    Textbook,
    PaperTemplates,
    PaperOptions,
}

#[derive(Deserialize, JsonSchema)]
struct CatalogQuery {
    catalog: Catalog,
    /// For paper_options, omit to list provinces or pass an ID to get its cities and districts.
    /// For paper_templates, this filters templates by province.
    province_id: Option<String>,
    /// Filter by label or ID.
    keyword: Option<String>,
    #[serde(default)]
    offset: usize,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct SyncRequest {
    catalog: SyncCatalog,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "config", rename_all = "snake_case")]
enum InputTarget {
    Paper(#[schemars(schema_with = "paper_schema")] PaperConfig),
    Textbook(#[schemars(schema_with = "textbook_schema")] TextbookConfig),
}

impl InputTarget {
    fn into_config(self) -> (EntryKind, SystemInputConfig) {
        match self {
            Self::Paper(config) => (EntryKind::Paper, SystemInputConfig::Paper(config)),
            Self::Textbook(config) => (EntryKind::Textbook, SystemInputConfig::Textbook(config)),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct SaveInputDraft {
    /// Current workflow draft_revision returned by wordtts_get_status.
    expected_revision: u64,
    job_id: Uuid,
    /// Client-generated UUID. Reuse for retransmissions of the same draft.
    request_id: Uuid,
    target: InputTarget,
}

#[derive(Deserialize, JsonSchema)]
struct PrepareInput {
    job_id: Uuid,
    /// Current job version after accepting the audio.
    expected_version: u64,
    /// To revise an existing plan, supply the latest system_input version.
    expected_input_version: Option<u64>,
    target: InputTarget,
}

#[derive(Deserialize, JsonSchema)]
struct InputVersion {
    job_id: Uuid,
    /// Version of system_input returned by wordtts_get_input, prepare or reconcile.
    expected_input_version: u64,
}

#[derive(Deserialize, JsonSchema)]
struct InputUnit {
    job_id: Uuid,
    expected_input_version: u64,
    unit_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
enum ReconcileDecision {
    /// The submitted record and its contents were verified on the platform.
    ConfirmRecord { external_record_id: String },
    /// The platform was checked and the unit was not submitted.
    ConfirmNotSubmitted,
    /// The original platform draft was identified and can be resumed.
    ResumeDraft { external_record_id: String },
}

#[derive(Deserialize, JsonSchema)]
struct ReconcileInput {
    job_id: Uuid,
    expected_input_version: u64,
    unit_id: String,
    decision: ReconcileDecision,
}

#[tool_router(router = platform_tools, vis = "pub(super)")]
impl WordTtsMcp {
    #[tool(
        name = "wordtts_get_platform_catalog",
        description = "Read cached textbook classifications, paper templates or region/stage/paper-type choices. Textbook and template results include live sync status.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_platform_catalog(
        &self,
        Parameters(args): Parameters<CatalogQuery>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| platform_catalog(&api, args))
                .await,
        )
    }

    #[tool(
        name = "wordtts_sync_platform_catalog",
        description = "Start syncing textbook choices or exam templates from the teaching platform. If required, log in in the local browser and poll wordtts_get_platform_catalog.",
        annotations(destructive_hint = false)
    )]
    async fn sync_platform_catalog(
        &self,
        Parameters(args): Parameters<SyncRequest>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| api.post::<CatalogSync>(args.catalog.path(), &()))
                .await,
        )
    }

    #[tool(
        name = "wordtts_get_textbook_draft",
        description = "Derive the per-record names, forms, unit IDs and classification hints for an accepted textbook job. Fill the config using the platform catalog.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_textbook_draft(&self, Parameters(args): Parameters<JobId>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.get::<TextbookInputDraft>(&format!(
                        "/jobs/{}/system-input/textbook-draft",
                        args.job_id
                    ))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_save_input_draft",
        description = "Save an explicit textbook or paper target for the automated platform workflow. A paper draft confirms its category. Start another workflow run after correcting a waiting draft.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn save_input_draft(
        &self,
        Parameters(args): Parameters<SaveInputDraft>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let (kind, config) = args.target.into_config();
                    let request = AutomationDraftRequest {
                        expected_revision: args.expected_revision,
                        id: args.request_id,
                        field: match kind {
                            EntryKind::Paper => "paper:category",
                            EntryKind::Textbook => "textbook:configuration",
                        }
                        .into(),
                        config,
                        shown_templates: Vec::new(),
                    };
                    api.put::<AutomationState>(
                        &format!("/jobs/{}/workflow/draft", args.job_id),
                        &request,
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_prepare_input",
        description = "Validate a target against the accepted audio and prepare or revise a WordTTS platform plan for review. Follow with wordtts_run_input to submit its units.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn prepare_input(&self, Parameters(args): Parameters<PrepareInput>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let (kind, config) = args.target.into_config();
                    let mut path = format!("/jobs/{}/system-input", args.job_id);
                    if let Some(version) = args.expected_input_version {
                        path.push_str(&format!("?expected_input_version={version}"));
                    }
                    api.post::<SystemInputState>(
                        &path,
                        &SystemInputRequest {
                            expected_version: args.expected_version,
                            kind,
                            config,
                        },
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_get_input",
        description = "Read the current WordTTS platform plan, per-unit attempts, reconciliation state and verified receipts.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_input(&self, Parameters(args): Parameters<JobId>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let path = format!("/jobs/{}", args.job_id);
                    let job: Job = api.get(&path)?;
                    let input: Option<SystemInputState> =
                        api.get(&format!("{path}/system-input"))?;
                    let current = input.as_ref().is_some_and(|s| s.current_for(&job));
                    Ok(json!({ "job_id": args.job_id,
                        "system_input": input.as_ref().filter(|_| current),
                        "previous_input": input.as_ref().filter(|_| !current)
                    }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_run_input",
        description = "Submit the ready or retryable units of a prepared plan to the teaching platform. Poll wordtts_get_input for verified receipts or reconciliation.",
        annotations(destructive_hint = false)
    )]
    async fn run_input(&self, Parameters(args): Parameters<InputVersion>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.post::<SystemInputState>(
                        &format!("/jobs/{}/system-input/run", args.job_id),
                        &VersionRequest {
                            expected_version: args.expected_input_version,
                        },
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_cancel_input",
        description = "Request a safe stop of manually started platform input. Consult the recorded unit states before continuing.",
        annotations(destructive_hint = false)
    )]
    async fn cancel_input(&self, Parameters(args): Parameters<InputVersion>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.post::<SystemInputState>(
                        &format!("/jobs/{}/system-input/cancel", args.job_id),
                        &VersionRequest {
                            expected_version: args.expected_input_version,
                        },
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_lookup_input_record",
        description = "Search the teaching platform for the named unit of a saved plan. The result may require checking the record, classification or contents in the local browser.",
        annotations(read_only_hint = true)
    )]
    async fn lookup_input_record(&self, Parameters(args): Parameters<InputUnit>) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.post::<EntryLookup>(
                        &format!("/jobs/{}/system-input/lookup", args.job_id),
                        &EntryLookupRequest {
                            expected_version: args.expected_input_version,
                            unit_id: args.unit_id,
                        },
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_reconcile_input",
        description = "Record the result of checking a needs_reconcile unit on the platform. Confirm the verified record, confirm absence, or resume the original platform draft by ID.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn reconcile_input(
        &self,
        Parameters(args): Parameters<ReconcileInput>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let (external_record_id, not_submitted, resume_existing) = match args.decision {
                        ReconcileDecision::ConfirmRecord { external_record_id } => {
                            (Some(external_record_id), false, false)
                        }
                        ReconcileDecision::ConfirmNotSubmitted => (None, true, false),
                        ReconcileDecision::ResumeDraft { external_record_id } => {
                            (Some(external_record_id), false, true)
                        }
                    };
                    api.post::<SystemInputState>(
                        &format!("/jobs/{}/system-input/reconcile", args.job_id),
                        &ReconcileRequest {
                            expected_version: args.expected_input_version,
                            unit_id: args.unit_id,
                            external_record_id,
                            not_submitted,
                            resume_existing,
                        },
                    )
                })
                .await,
        )
    }
}

fn platform_catalog(api: &Api, args: CatalogQuery) -> ToolResult<Value> {
    let keyword = args
        .keyword
        .as_ref()
        .map(|keyword| keyword.trim().to_lowercase());
    let matches = |id: &str, label: &str| {
        keyword.as_ref().is_none_or(|word| {
            id.to_lowercase().contains(word) || label.to_lowercase().contains(word)
        })
    };
    match args.catalog {
        Catalog::Textbook => {
            let status: CatalogSync = api.get(SyncCatalog::Textbook.path())?;
            let catalog: Option<TextbookCatalog> = api.get("/system-input/textbook-catalog")?;
            let synced_at = catalog.as_ref().map(|catalog| catalog.synced_at);
            let mut paths = catalog.map_or_else(Vec::new, |catalog| catalog.paths);
            if keyword.is_some() {
                paths.retain(|path| {
                    [
                        &path.version,
                        &path.stage,
                        &path.grade,
                        &path.volume,
                        &path.unit,
                        &path.lesson,
                    ]
                    .into_iter()
                    .flatten()
                    .any(|choice| matches(&choice.id, &choice.label))
                });
            }
            let (range, next_offset) = page(paths.len(), args.offset, args.limit)?;
            Ok(json!({
                "paths": &paths[range], "total": paths.len(), "next_offset": next_offset,
                "synced_at": synced_at, "sync": status,
            }))
        }
        Catalog::PaperTemplates => {
            let status: CatalogSync = api.get(SyncCatalog::PaperTemplates.path())?;
            let catalog: Option<PaperTemplateCatalog> = api.get("/system-input/paper-templates")?;
            let synced_at = catalog.as_ref().map(|catalog| catalog.synced_at);
            let mut templates = catalog.map_or_else(Vec::new, |catalog| catalog.templates);
            let province_label = if let Some(id) = &args.province_id {
                let options: PaperOptions = api.get("/system-input/paper-options")?;
                options
                    .province(id)
                    .map(|province| province.choice.label.clone())
            } else {
                None
            };
            templates.retain(|template| {
                template.enabled
                    && matches(&template.choice.id, &template.choice.label)
                    && args.province_id.as_ref().is_none_or(|id| {
                        template.province.as_ref().is_some_and(|scope| {
                            &scope.id == id
                                || (scope.id == scope.label
                                    && province_label
                                        .as_ref()
                                        .is_some_and(|label| scope.label.trim() == label.trim()))
                        })
                    })
            });
            let (range, next_offset) = page(templates.len(), args.offset, args.limit)?;
            Ok(json!({
                "templates": &templates[range], "total": templates.len(), "next_offset": next_offset,
                "synced_at": synced_at, "sync": status,
            }))
        }
        Catalog::PaperOptions => {
            let options: PaperOptions = api.get("/system-input/paper-options")?;
            let province = args
                .province_id
                .as_ref()
                .map(|id| {
                    options
                        .province(id)
                        .ok_or_else(|| ToolError::invalid("请选择有效省份"))
                })
                .transpose()?;
            let provinces: Vec<_> = options
                .provinces
                .iter()
                .map(|province| &province.choice)
                .filter(|choice| matches(&choice.id, &choice.label))
                .collect();
            let (range, next_offset) = page(provinces.len(), args.offset, args.limit)?;
            Ok(json!({
                "provinces": &provinces[range], "total": provinces.len(), "next_offset": next_offset,
                "province": province, "stages": options.stages, "paper_types": options.paper_types,
                "region_snapshot": options.region_snapshot,
            }))
        }
    }
}

fn paper_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "object",
        "required": [
            "name", "category", "province_id", "province_label", "city_id", "city_label",
            "district_ids", "district_labels", "stage_id", "stage_label", "grade_id", "grade_label",
            "year", "answer_time_minutes", "template_id", "template_name"
        ],
        "properties": {
            "name": {"type":"string"},
            "category": {"enum":["question_practice", "listening_exam"]},
            "province_id": {"type":"string"}, "province_label": {"type":"string"},
            "city_id": {"type":"string"}, "city_label": {"type":"string"},
            "district_ids": {"type":"array", "items":{"type":"string"}},
            "district_labels": {"type":"array", "items":{"type":"string"}},
            "stage_id": {"type":"string"}, "stage_label": {"type":"string"},
            "grade_id": {"type":"string"}, "grade_label": {"type":"string"},
            "year": {"type":"integer", "description":"2000 to 2100 for a complete plan."},
            "answer_time_minutes": {"type":"integer", "description":"1 to 60 minutes for a complete plan."},
            "template_id": {"type":"string"}, "template_name": {"type":"string"},
            "entry_mode": {
                "description": "Default whole paper, or one practice per major heading. For by_section, set category to question_practice, leave template_id and template_name empty, and supply a template for each zero-based suite/major group path.",
                "oneOf": [
                    {"type":"object", "required":["mode"], "properties":{"mode":{"const":"whole"}}},
                    {"type":"object", "required":["mode","templates"], "properties":{
                        "mode":{"const":"by_section"},
                        "templates":{"type":"object","additionalProperties":{
                            "type":"object","required":["id","label"],
                            "properties":{"id":{"type":"string"},"label":{"type":"string"}}
                        }},
                        "names":{"type":"object","description":"Optional full record names keyed by the same suite/major path. An omitted name defaults to paper name · major heading.","additionalProperties":{"type":"string","minLength":1,"maxLength":256}}
                    }}
                ]
            },
            "paper_type_id": {"type":["string", "null"], "description":"Use the catalog for a listening exam."},
            "paper_type_label": {"type":["string", "null"]}
        }
    })
}

fn textbook_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "object",
        "required": ["version", "stage", "grade", "volume", "unit"],
        "properties": {
            "version": {"type":"string"}, "stage": {"type":"string"}, "grade": {"type":"string"},
            "volume": {"type":"string"}, "unit": {"type":"string"},
            "units": {
                "type":"array",
                "items": {
                    "type":"object", "required":["unit_id", "name_zh", "name_en", "lesson", "form"],
                    "properties": {
                        "unit_id":{"type":"string"}, "name_zh":{"type":"string"}, "name_en":{"type":"string"},
                        "lesson":{"type":"string"},
                        "form":{"enum":["synchronized", "role_play", "paragraph"]},
                        "classification":{
                            "type":["object", "null"],
                            "required":["version", "stage", "grade", "volume", "unit"],
                            "properties":{
                                "version":{"type":"string"}, "stage":{"type":"string"},
                                "grade":{"type":"string"}, "volume":{"type":"string"}, "unit":{"type":"string"}
                            }
                        }
                    }
                }
            }
        }
    })
}
