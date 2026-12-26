mod audio_import;
mod automation;
mod browser;
mod collection;
mod error;
mod extensions;
mod jobs;
mod legacy;
mod mcp;
mod source;
mod speech;
mod store;
mod system_input;

use std::fs::{self, OpenOptions};
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{StreamExt, TryStreamExt};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Mutex, Semaphore};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;
use wordtts_protocol::{
    API_VERSION, ApiError, AudioFormat, AutomationAssessment, AutomationModelKind, CatalogSync,
    ENDPOINT_FILE, Endpoint, GenerateRequest, Health, Job, JobPage, MAX_AUTOMATION_MODEL_BYTES,
    MAX_UPLOAD_BYTES, PaperOptions, PaperTemplateCatalog, ReconcileRequest, RecordingImport,
    ReviewImageFormat, ReviewLayout, Stage, SystemInputRequest, SystemInputState, TextbookCatalog,
    VersionRequest, Voice, VoiceAssetKind, VoiceSettings, data_dir, xunfei_common_id,
};

use error::{ErrorKind, ServiceError};
use store::{Store, now, private_file, write_json};

#[derive(Clone)]
struct StateData {
    token: Arc<str>,
    store: Arc<Store>,
    voices: Arc<RwLock<Vec<Voice>>>,
    voice_refresh: Arc<Mutex<Option<Instant>>>,
    import_slot: Arc<Semaphore>,
    document_phase: Arc<RwLock<Option<(Uuid, wordtts_protocol::DocumentPhase)>>>,
    speech_slot: Arc<Semaphore>,
    input_slot: Arc<Semaphore>,
    textbook_catalog_sync: Arc<RwLock<CatalogSync>>,
    paper_catalog_sync: Arc<RwLock<CatalogSync>>,
    recordings: Arc<audio_import::Recordings>,
}

fn main() -> Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    if args.get(1).map(String::as_str) == Some("--automation-model") {
        return automation::training::run(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("--mcp-stdio") {
        return mcp::serve_stdio(data_dir()?);
    }
    if args.get(1).map(String::as_str) == Some("--mcp-info") {
        return mcp::print_connection_info(&data_dir()?);
    }
    if args.get(1).map(String::as_str) == Some("--overlay-glow") {
        let pid = args.get(2).context("缺少浏览器进程号")?.parse::<u32>()?;
        return browser::run_window_glow(pid);
    }
    if args.get(1).map(String::as_str) == Some("--import-legacy") {
        let session = args
            .get(2)
            .map(PathBuf::from)
            .context("用法：wordtts-server --import-legacy <旧版任务目录>")?;
        let root = data_dir()?;
        let _owner = lock_data_dir(&root)?;
        let id = legacy::import_session(&session, &root)?;
        println!("{id}");
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--import-lexue-titles") {
        let snapshot = args
            .get(2)
            .map(PathBuf::from)
            .context("用法：wordtts-server --import-lexue-titles <乐学只读配置快照>")?;
        let count =
            system_input::textbook_catalog::titles::import_snapshot(&data_dir()?, &snapshot)?;
        println!("已导入 {count} 条乐学中英文课名");
        return Ok(());
    }
    let root = data_dir()?;
    let _owner = lock_data_dir(&root)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(root));
    runtime.spawn_blocking(speech::close_browser);
    // Some jobs outlive their initiating HTTP response. Keep the data lock
    // during their bounded shutdown and until the process has stopped.
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    browser::reclaim(BROWSER_RECLAIM_TIMEOUT);
    if let Err(error) = result {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

fn lock_data_dir(root: &std::path::Path) -> Result<fs::File> {
    fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    let owner = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("server.lock"))?;
    owner
        .try_lock()
        .context("此数据目录已有 WordTTS 后端运行")?;
    Ok(owner)
}

async fn serve(root: PathBuf) -> Result<()> {
    fs::create_dir_all(root.join("staging"))?;
    for leftover in fs::read_dir(root.join("staging"))? {
        let leftover = leftover?;
        let name = leftover.file_name();
        let name = name.to_string_lossy();
        let file_type = leftover.file_type()?;
        if name.ends_with(".upload") && file_type.is_file() {
            fs::remove_file(leftover.path())?;
        } else if name.starts_with("recordings-") && file_type.is_dir() {
            fs::remove_dir_all(leftover.path())?;
        }
    }

    collection::cleanup_stale(&root);
    audio_import::recognition::model::cleanup_stale_downloads(&root);

    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let state = StateData {
        token: Arc::from(token.as_str()),
        store: Arc::new(Store::open(root.clone())?),
        voices: Arc::new(RwLock::new(speech::voices(&root))),
        voice_refresh: Arc::new(Mutex::new(None)),
        import_slot: Arc::new(Semaphore::new(1)),
        document_phase: Default::default(),
        speech_slot: Arc::new(Semaphore::new(1)),
        input_slot: Arc::new(Semaphore::new(1)),
        textbook_catalog_sync: Arc::new(RwLock::default()),
        paper_catalog_sync: Arc::new(RwLock::default()),
        recordings: Arc::new(audio_import::Recordings::default()),
    };
    let endpoint = Endpoint {
        version: API_VERSION,
        address: listener.local_addr()?,
        token,
    };
    let endpoint_file = root.join(ENDPOINT_FILE);
    write_json(&endpoint_file, &endpoint)?;
    println!("WordTTS 后端  http://{}", endpoint.address);

    let mcp = mcp::http_routes(endpoint)
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    let routes = Router::new()
        .merge(automation::workflow::routes())
        .route(
            "/health",
            get(|| async {
                Json(Health {
                    version: API_VERSION,
                })
            }),
        )
        .route("/voices", get(voices))
        .route("/voices/status", get(voice_catalog_status))
        .route("/voices/refresh", post(refresh_voices))
        .route("/voices/{id}/{kind}", get(voice_asset))
        .route("/jobs", get(recent).post(import))
        .route(
            "/imports/{id}",
            get(
                |State(state): State<StateData>, Path(id): Path<Uuid>| async move {
                    Json(
                        state
                            .document_phase
                            .read()
                            .unwrap()
                            .as_ref()
                            .filter(|(current, _)| *current == id)
                            .map(|(_, phase)| *phase),
                    )
                },
            ),
        )
        .route("/jobs/{id}", get(snapshot).delete(delete_job))
        .route("/jobs/{id}/progress", get(progress))
        .route("/jobs/{id}/archive", post(archive_job))
        .route("/extensions", get(extensions_status))
        .route("/extensions/asr/install", post(extensions_install_asr))
        .route(
            "/extensions/automation-model/import/{slot}",
            post(extensions_import_automation_model).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/extensions/voice-cache/clear",
            post(extensions_clear_voice_cache),
        )
        .route("/collection/status", get(collection_status))
        .route("/collection/export", post(collection_export))
        .route("/collection/exports/{id}", get(collection_download))
        .route("/jobs/{id}/automation", get(automation_assessment))
        .route("/jobs/{id}/generate", post(generate))
        .route("/jobs/{id}/pause", post(pause_generation))
        .route("/jobs/{id}/resume", post(resume_generation))
        .route("/jobs/{id}/stop", post(stop_generation))
        .route("/jobs/{id}/audio-import", post(import_audio))
        .route(
            "/jobs/{id}/audio-import/{batch}",
            get(audio_import_progress).delete(close_audio_import),
        )
        .route(
            "/jobs/{id}/system-input",
            get(system_input).post(start_system_input),
        )
        .route(
            "/jobs/{id}/system-input/textbook-draft",
            get(textbook_input_draft),
        )
        .merge(system_input::title_routes())
        .route("/jobs/{id}/system-input/run", post(run_system_input))
        .route("/jobs/{id}/system-input/cancel", post(cancel_system_input))
        .route("/jobs/{id}/system-input/lookup", post(lookup_system_input))
        .route(
            "/jobs/{id}/system-input/reconcile",
            post(reconcile_system_input),
        )
        .route("/system-input/textbook-catalog", get(textbook_catalog))
        .route(
            "/system-input/textbook-catalog/sync",
            get(textbook_catalog_status).post(sync_textbook_catalog),
        )
        .route("/system-input/paper-options", get(paper_options))
        .route("/system-input/paper-templates", get(paper_catalog))
        .route(
            "/system-input/paper-templates/sync",
            get(paper_catalog_status).post(sync_paper_catalog),
        )
        .route("/jobs/{id}/voice-settings", put(save_voice_settings))
        .route("/jobs/{id}/accept", post(accept))
        .route("/jobs/{id}/audio/{segment}", get(audio))
        .route("/jobs/{id}/review-images/{figure}", get(review_image))
        .route("/jobs/{id}/review-figures/{figure}", get(review_figure))
        .route("/jobs/{id}/review-pages/{page}", get(review_page))
        .route("/jobs/{id}/review-layout", get(review_layout))
        .route("/jobs/{id}/export", get(export))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state.clone());
    let (shutdown_signal, shutdown_started) = tokio::sync::oneshot::channel();
    let app = mcp.with_state(state.clone()).nest("/api/v1", routes);
    let result = tokio::select! {
        result = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown(state.store, state.recordings, shutdown_signal)) =>
        {
            result.context("后端连接中断")
        }
        _ = shutdown_deadline(shutdown_started) => {
            // 未完成的请求可以无限占住优雅关闭；到期后释放数据目录再退出。
            eprintln!(
                "后端在 {} 秒内没有完成在途请求，退出以释放数据目录",
                SHUTDOWN_GRACE.as_secs()
            );
            let _ = fs::remove_file(&endpoint_file);
            // 进程直接退出不会运行析构；只回收本进程启动的子进程。
            browser::reclaim(BROWSER_RECLAIM_TIMEOUT);
            // 锁保持到进程真正退出，避免退出瞬间被新实例抢先启动。
            std::process::exit(0);
        }
    };
    let _ = fs::remove_file(endpoint_file);
    result
}

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const BROWSER_RECLAIM_TIMEOUT: Duration = Duration::from_secs(2);

async fn shutdown_deadline(signal: tokio::sync::oneshot::Receiver<()>) {
    if signal.await.is_err() {
        std::future::pending::<()>().await;
    }
    tokio::time::sleep(SHUTDOWN_GRACE).await;
}

async fn shutdown(
    store: Arc<Store>,
    recordings: Arc<audio_import::Recordings>,
    signal: tokio::sync::oneshot::Sender<()>,
) {
    wait_for_shutdown().await;
    let _ = signal.send(());
    store.begin_shutdown();
    recordings.stop();
    speech::login::stop_waiting();
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        if let Ok(mut shutdown) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = shutdown.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn authorize(State(state): State<StateData>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if token != Some(&state.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ApiError {
                code: "unauthorized".into(),
                message: "请从桌面端连接后端".into(),
            }),
        )
            .into_response();
    }
    next.run(request).await
}

async fn voices(State(state): State<StateData>) -> Json<Vec<Voice>> {
    Json(state.voices.read().unwrap().clone())
}

async fn voice_catalog_status(
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::VoiceCatalogStatus>> {
    blocking(move || Ok(Json(speech::voice_catalog_status(&state.store.root)))).await
}

async fn refresh_voices(State(state): State<StateData>) -> ApiResult<Json<Vec<Voice>>> {
    let mut refreshed = state.voice_refresh.lock().await;
    if refreshed.is_none_or(|when| when.elapsed() >= Duration::from_secs(2)) {
        let root = state.store.root.clone();
        let voices = blocking(move || {
            speech::refresh_voices(&root).map_err(|error| {
                eprintln!("讯飞音色同步失败：{error:#}");
                ServiceError::invalid("讯飞音色暂时无法同步")
            })
        })
        .await?;
        *state.voices.write().unwrap() = voices;
        *refreshed = Some(Instant::now());
    }
    Ok(Json(state.voices.read().unwrap().clone()))
}

#[derive(Deserialize)]
struct VoiceAssetQuery {
    job: Option<Uuid>,
}

fn with_catalog_assets(mut voice: Voice, catalog: Option<Voice>) -> Voice {
    if let Some(catalog) = catalog {
        if voice.avatar_url.is_none() {
            voice.avatar_url = catalog.avatar_url;
        }
        if voice.sample_url.is_none() {
            voice.sample_url = catalog.sample_url;
        }
    }
    voice
}

async fn voice_asset(
    State(state): State<StateData>,
    Path((id, kind)): Path<(String, VoiceAssetKind)>,
    Query(query): Query<VoiceAssetQuery>,
) -> ApiResult<Response> {
    if xunfei_common_id(&id).is_none() {
        return Err(ServiceError::not_found("找不到这个音色"));
    }
    let (path, mime) = blocking(move || {
        let historical = query
            .job
            .and_then(|job| state.store.read(job).ok())
            .and_then(|job| job.voice_snapshot.into_iter().find(|voice| voice.id == id));
        let catalog_voice = state
            .voices
            .read()
            .unwrap()
            .iter()
            .find(|voice| voice.id == id)
            .cloned();
        let voice = with_catalog_assets(
            historical
                .or_else(|| catalog_voice.clone())
                .ok_or_else(|| ServiceError::not_found("找不到这个音色"))?,
            catalog_voice,
        );
        speech::voice_asset(&state.store.root, &voice, kind).map_err(|error| {
            eprintln!("音色资源暂不可用：{error:#}");
            ServiceError::not_found("音色资源暂不可用")
        })
    })
    .await?;
    send_file(path, mime).await
}

async fn extensions_status(
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::ExtensionsStatus>> {
    blocking(move || Ok(Json(extensions::status(&state.store)))).await
}

async fn extensions_install_asr(
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::ExtensionsStatus>> {
    blocking(move || {
        extensions::install_asr(&state.store).map_err(ServiceError::internal)?;
        Ok(Json(extensions::status(&state.store)))
    })
    .await
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
}

async fn extensions_import_automation_model(
    State(state): State<StateData>,
    Path(slot): Path<AutomationModelKind>,
    request: Request,
) -> ApiResult<Json<wordtts_protocol::ExtensionsStatus>> {
    if content_length(request.headers())
        .is_some_and(|length| length > MAX_AUTOMATION_MODEL_BYTES as u64)
    {
        return Err(ServiceError::upload_limit("模型文件超出大小限制"));
    }
    let permit = state
        .store
        .model_import_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("正在导入另一份模型文件"))?;
    let directory = automation::model::staging_dir(&state.store.root);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(ServiceError::internal)?;
    // 上次进程中断可能留下未完成的整份上传，一小时前的临时文件可以安全清理。
    clean_stale_model_uploads(&directory).await;
    let staged = tempfile::Builder::new()
        .prefix("upload-")
        .suffix(".gguf")
        .tempfile_in(directory)
        .map_err(ServiceError::internal)?
        .into_temp_path();
    receive_model(request, &staged).await?;
    blocking(move || {
        let _permit = permit;
        automation::model::install(&state.store.root, slot, staged)?;
        Ok(Json(extensions::status(&state.store)))
    })
    .await
}

async fn clean_stale_model_uploads(directory: &std::path::Path) {
    let Ok(mut entries) = tokio::fs::read_dir(directory).await else {
        return;
    };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60);
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("upload-") {
            continue;
        }
        let stale = entry
            .metadata()
            .await
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .is_some_and(|modified| modified < cutoff);
        if stale {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

async fn receive_model(request: Request, staged: &std::path::Path) -> Result<(), ServiceError> {
    tokio::time::timeout(Duration::from_secs(900), async {
        let mut file = tokio::fs::File::create(staged)
            .await
            .map_err(ServiceError::internal)?;
        let mut stream = request.into_body().into_data_stream();
        let mut received = 0_u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| ServiceError::invalid("模型文件读取中断"))?;
            received += chunk.len() as u64;
            if received > MAX_AUTOMATION_MODEL_BYTES as u64 {
                return Err(ServiceError::upload_limit("模型文件超出大小限制"));
            }
            file.write_all(&chunk)
                .await
                .map_err(ServiceError::internal)?;
        }
        file.sync_all().await.map_err(ServiceError::internal)?;
        Ok(())
    })
    .await
    .map_err(|_| ServiceError::invalid("模型文件上传超时"))?
}

async fn extensions_clear_voice_cache(
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::ExtensionsStatus>> {
    blocking(move || {
        extensions::clear_voice_cache(&state.store).map_err(ServiceError::internal)?;
        Ok(Json(extensions::status(&state.store)))
    })
    .await
}

async fn collection_status(
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::CollectionStatus>> {
    blocking(move || {
        collection::status(&state.store)
            .map(Json)
            .map_err(ServiceError::internal)
    })
    .await
}

#[derive(Deserialize)]
struct ExportOptions {
    #[serde(default)]
    full: bool,
}

async fn collection_export(
    Query(options): Query<ExportOptions>,
    State(state): State<StateData>,
) -> ApiResult<Json<wordtts_protocol::CollectionExport>> {
    blocking(move || collection::export(&state.store, options.full).map(Json)).await
}

async fn collection_download(
    State(state): State<StateData>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let path = blocking(move || collection::export_path(&state.store, &id)).await?;
    send_file(path, "application/zip").await
}

#[derive(Deserialize)]
struct RecentQuery {
    #[serde(default)]
    archived: bool,
    before: Option<Uuid>,
}

async fn recent(
    State(state): State<StateData>,
    Query(query): Query<RecentQuery>,
) -> ApiResult<Json<JobPage>> {
    blocking(move || state.store.recent(query.archived, query.before).map(Json)).await
}

#[derive(Deserialize)]
struct ArchiveRequest {
    expected_version: u64,
    archived: bool,
}

/// 旧任务也通过 `/review-layout` 单独提供段落、分页坐标和单元格。
fn job_response(mut job: Job) -> Json<Job> {
    if let Some(review) = job.manuscript.review.as_mut() {
        review.paragraphs = Vec::new();
        review.rows = Vec::new();
        review.render = None;
    }
    Json(job)
}

async fn archive_job(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<ArchiveRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        state
            .store
            .archive(id, request.expected_version, request.archived)
            .map(job_response)
    })
    .await
}

#[derive(Deserialize)]
struct VersionQuery {
    version: u64,
}

async fn delete_job(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Query(query): Query<VersionQuery>,
) -> ApiResult<StatusCode> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        state.store.delete(id, query.version)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn snapshot(State(state): State<StateData>, Path(id): Path<Uuid>) -> ApiResult<Json<Job>> {
    blocking(move || {
        let mut job = state.store.read(id)?;
        if job.manuscript.review.is_some() {
            source::speakers::populate(&mut job.manuscript);
        }
        Ok(job_response(job))
    })
    .await
}

async fn review_layout(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ReviewLayout>> {
    blocking(move || state.store.review_layout(id).map(Json)).await
}

async fn automation_assessment(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AutomationAssessment>> {
    blocking(move || {
        let mut job = state.store.read(id)?;
        state.store.restore_review_paragraphs(&mut job)?;
        if job.manuscript.review.is_some() {
            source::speakers::populate(&mut job.manuscript);
        }
        Ok(Json(automation::assess(&job)))
    })
    .await
}

async fn progress(State(state): State<StateData>, Path(id): Path<Uuid>) -> ApiResult<Response> {
    let (mut progress, generation) = state.store.status(id)?;
    if progress.stage == wordtts_protocol::Stage::Generating {
        progress.speech_login = speech::login::status(id);
        if let Some((processed, phase)) = jobs::live_progress(id, generation) {
            progress.processed = processed;
            progress.phase = Some(phase);
        }
    }
    let mut response = Json(progress).into_response();
    response
        .headers_mut()
        .insert("x-wordtts-generation", HeaderValue::from(generation));
    Ok(response)
}

#[derive(Deserialize)]
struct ImportQuery {
    filename: String,
    import_id: Option<Uuid>,
}

struct Upload(PathBuf);

impl Drop for Upload {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct DocumentPhaseGuard {
    phase: Arc<RwLock<Option<(Uuid, wordtts_protocol::DocumentPhase)>>>,
    token: Uuid,
}

impl Drop for DocumentPhaseGuard {
    fn drop(&mut self) {
        let mut slot = self.phase.write().unwrap_or_else(|e| e.into_inner());
        if slot.is_some_and(|(current, _)| current == self.token) {
            *slot = None;
        }
    }
}

async fn import(
    State(state): State<StateData>,
    Query(query): Query<ImportQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<Job>)> {
    let filename = query.filename;
    if filename.len() > 512
        || filename.contains(['/', '\\'])
        || filename.chars().any(char::is_control)
    {
        return Err(ServiceError::invalid("文件名无法读取"));
    }
    let format = source::format(&filename)
        .ok_or_else(|| ServiceError::invalid("请选择 DOCX 或 XLSX 文档"))?;
    if content_length(&headers).is_some_and(|length| length > MAX_UPLOAD_BYTES) {
        return Err(ServiceError::too_large());
    }
    let permit = state
        .import_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("正在导入另一份文档"))?;
    let token = query.import_id.unwrap_or_else(Uuid::new_v4);
    let phase_guard = DocumentPhaseGuard {
        phase: state.document_phase.clone(),
        token,
    };
    let meter = state.document_phase.clone();
    let mut tick = Instant::now();
    let mut last = None;
    let mut report = move |phase| {
        if let Some(previous) = last {
            eprintln!(
                "文稿导入 {token} {previous:?} {}ms",
                tick.elapsed().as_millis()
            );
        }
        tick = Instant::now();
        last = Some(phase);
        *meter.write().unwrap() = Some((token, phase));
    };
    report(wordtts_protocol::DocumentPhase::Receiving);
    let upload = Upload(
        state
            .store
            .root
            .join("staging")
            .join(format!("{}.upload", Uuid::new_v4())),
    );
    let mut target =
        tokio::fs::File::from_std(private_file(&upload.0).map_err(ServiceError::internal)?);
    let mut reader = StreamReader::new(body.into_data_stream().map_err(io::Error::other))
        .take(MAX_UPLOAD_BYTES + 1);
    let bytes = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::io::copy(&mut reader, &mut target),
    )
    .await
    .map_err(|_| ServiceError::invalid("文档上传超时"))?
    .map_err(|_| ServiceError::invalid("文档上传中断"))?;
    if bytes > MAX_UPLOAD_BYTES {
        return Err(ServiceError::too_large());
    }
    target.flush().await.map_err(ServiceError::internal)?;
    drop(target);

    blocking(move || {
        let _permit = permit;
        let _phase_guard = phase_guard;
        let document = source::parse_with_progress(&upload.0, filename, format, &mut report)
            .map_err(|error| ServiceError::invalid(error.to_string()))?;
        report(wordtts_protocol::DocumentPhase::Saving);
        let saving = Instant::now();
        let job = Job {
            id: Uuid::now_v7(),
            created_at: now(),
            version: 1,
            stage: Stage::Draft,
            archived: false,
            manuscript: document.manuscript,
            settings: VoiceSettings::default(),
            voice_snapshot: Vec::new(),
            generation: 0,
            generation_paused: false,
            generation_stopped: false,
            approval: None,
            audio: Vec::new(),
            error: None,
        };
        state.store.create(
            &job,
            document.images,
            document.pages,
            Some((&upload.0, format)),
        )?;
        collection::capture(&state.store, &job);
        eprintln!("文稿导入 {token} Saving {}ms", saving.elapsed().as_millis());
        Ok((StatusCode::CREATED, job_response(job)))
    })
    .await
}

async fn save_voice_settings(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<wordtts_protocol::VoiceSettingsRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let before = state.store.read(id)?;
        let job = jobs::save_voice_settings(&state.store, id, request)?;
        let voices = state.voices.read().unwrap();
        automation::workflow::record_voice(&state.store, &before, &job, &voices, None)?;
        Ok(job_response(job))
    })
    .await
}

async fn generate(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<GenerateRequest>,
) -> ApiResult<(StatusCode, Json<Job>)> {
    let permit = state
        .speech_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有任务在生成音频"))?;
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let voices = state.voices.read().unwrap().clone();
        let job = jobs::prepare(&state.store, id, request, &voices)?;
        if job.stage != Stage::Generating {
            return Ok((StatusCode::OK, job_response(job)));
        }
        let active = job.clone();
        drop(_automation);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            jobs::generate(&state.store, &active);
        });
        Ok((StatusCode::ACCEPTED, job_response(job)))
    })
    .await
}

#[derive(Deserialize)]
struct AudioImportQuery {
    selection: Option<wordtts_protocol::RecordingSelection>,
    expected_version: u64,
}

async fn import_audio(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Query(query): Query<AudioImportQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<RecordingImport>)> {
    let content_length = content_length(&headers);
    if content_length.is_some_and(|length| length > wordtts_protocol::MAX_RECORDING_TOTAL_BYTES) {
        return Err(ServiceError::upload_limit("音频压缩包超过 4 GB"));
    }
    let store = state.store.clone();
    let expected_version = query.expected_version;
    blocking(move || {
        let _automation = automation::workflow::manual(&store, id)?;
        let job = store.read(id)?;
        if job.version != expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        audio_import::check_draft(&job)
    })
    .await?;
    let import_permit = state
        .import_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有任务正在导入"))?;
    let upload = receive_audio_archive(&state.store, body, content_length).await?;
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let mut job = state.store.read(id)?;
        if job.version != query.expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        if let Some(selection) = query.selection {
            if job.manuscript.review.is_some() {
                return Err(ServiceError::invalid("结构化文稿应按原文音频清单匹配"));
            }
            selection
                .apply(&mut job.manuscript.segments)
                .map_err(ServiceError::invalid)?;
        }
        let batch = state.recordings.start(&state.store, &job)?;
        let progress = batch.progress();
        drop(_automation);
        tokio::task::spawn_blocking(move || {
            let _permit = import_permit;
            batch.analyze(&state.store, &job, &upload.0);
        });
        Ok((StatusCode::ACCEPTED, Json(progress)))
    })
    .await
}

async fn audio_import_progress(
    State(state): State<StateData>,
    Path((id, batch)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<RecordingImport>> {
    blocking(move || Ok(Json(state.recordings.find(id, batch)?.progress()))).await
}

async fn close_audio_import(
    State(state): State<StateData>,
    Path((id, batch)): Path<(Uuid, Uuid)>,
) -> StatusCode {
    let _ = tokio::task::spawn_blocking(move || state.recordings.close(id, batch)).await;
    StatusCode::NO_CONTENT
}

async fn receive_audio_archive(
    store: &Store,
    body: Body,
    content_length: Option<u64>,
) -> ApiResult<Upload> {
    let upload = Upload(
        store
            .root
            .join("staging")
            .join(format!("{}.upload", Uuid::new_v4())),
    );
    let mut target =
        tokio::fs::File::from_std(private_file(&upload.0).map_err(ServiceError::internal)?);
    let mut reader = StreamReader::new(body.into_data_stream().map_err(io::Error::other))
        .take(wordtts_protocol::MAX_RECORDING_TOTAL_BYTES + 1);
    let bytes = tokio::time::timeout(
        audio_archive_timeout(content_length),
        tokio::io::copy(&mut reader, &mut target),
    )
    .await
    .map_err(|_| ServiceError::invalid("音频上传超时，请重试"))?
    .map_err(|_| ServiceError::invalid("音频上传中断"))?;
    if bytes > wordtts_protocol::MAX_RECORDING_TOTAL_BYTES {
        return Err(ServiceError::upload_limit("音频压缩包超过 4 GB"));
    }
    target.flush().await.map_err(ServiceError::internal)?;
    Ok(upload)
}

fn audio_archive_timeout(content_length: Option<u64>) -> Duration {
    const BYTES_PER_SECOND: u64 = 2 * 1024 * 1024;
    let seconds = match content_length {
        Some(bytes) => bytes
            .saturating_add(BYTES_PER_SECOND - 1)
            .saturating_div(BYTES_PER_SECOND),
        None => 600,
    };
    Duration::from_secs(seconds.clamp(120, 3600))
}

async fn system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Option<SystemInputState>>> {
    blocking(move || {
        system_input::load(&state.store, id)
            .map(Json)
            .map_err(ServiceError::internal)
    })
    .await
}

#[derive(Deserialize)]
struct InputPlanQuery {
    expected_input_version: Option<u64>,
}

async fn start_system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Query(query): Query<InputPlanQuery>,
    Json(request): Json<SystemInputRequest>,
) -> ApiResult<Json<SystemInputState>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let job = state.store.read(id)?;
        if job.version != request.expected_version {
            return Err(ServiceError::conflict("任务已更新，请刷新后继续"));
        }
        if let wordtts_protocol::SystemInputConfig::Paper(config) = &request.config {
            system_input::paper_options::validate_target(&state.store, &job, config)?;
        }
        let input = match query.expected_input_version {
            Some(expected_input_version) => system_input::configure(
                &state.store,
                &job,
                request,
                system_input::PlanUpdate::Revise {
                    expected_input_version,
                },
            )?,
            None => system_input::start(&state.store, &job, request)?,
        };
        automation::workflow::input_configured(&state.store, &job, &input)?;
        Ok(Json(input))
    })
    .await
}

async fn textbook_input_draft(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<wordtts_protocol::TextbookInputDraft>> {
    blocking(move || {
        let job = state.store.read(id)?;
        system_input::textbook_draft(&job).map(Json)
    })
    .await
}

async fn textbook_catalog(
    State(state): State<StateData>,
) -> ApiResult<Json<Option<TextbookCatalog>>> {
    blocking(move || {
        system_input::textbook_catalog::load(&state.store)
            .map(Json)
            .map_err(ServiceError::internal)
    })
    .await
}

async fn textbook_catalog_status(State(state): State<StateData>) -> Json<CatalogSync> {
    Json(state.textbook_catalog_sync.read().unwrap().clone())
}

async fn sync_textbook_catalog(
    State(state): State<StateData>,
) -> ApiResult<(StatusCode, Json<CatalogSync>)> {
    sync_input_catalog(
        &state,
        state.textbook_catalog_sync.clone(),
        "教材目录",
        |store| system_input::textbook_catalog::sync(store, None),
    )
}

async fn paper_options() -> ApiResult<Json<&'static PaperOptions>> {
    system_input::paper_options::options()
        .map(Json)
        .map_err(ServiceError::internal)
}

async fn paper_catalog(
    State(state): State<StateData>,
) -> ApiResult<Json<Option<PaperTemplateCatalog>>> {
    blocking(move || {
        system_input::paper_catalog::load(&state.store)
            .map(Json)
            .map_err(ServiceError::internal)
    })
    .await
}

async fn paper_catalog_status(State(state): State<StateData>) -> Json<CatalogSync> {
    Json(state.paper_catalog_sync.read().unwrap().clone())
}

async fn sync_paper_catalog(
    State(state): State<StateData>,
) -> ApiResult<(StatusCode, Json<CatalogSync>)> {
    sync_input_catalog(
        &state,
        state.paper_catalog_sync.clone(),
        "试卷模板",
        |store| system_input::paper_catalog::sync(store, None).map(|_| CatalogSync::Ready),
    )
}

fn sync_input_catalog(
    state: &StateData,
    status: Arc<RwLock<CatalogSync>>,
    name: &'static str,
    sync: impl FnOnce(&Store) -> Result<CatalogSync> + Send + 'static,
) -> ApiResult<(StatusCode, Json<CatalogSync>)> {
    let permit = state
        .input_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有平台目录同步或系统录入任务在执行"))?;
    *status.write().unwrap() = CatalogSync::Running;
    let store = state.store.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let result = tokio::task::spawn_blocking(move || sync(&store)).await;
        *status.write().unwrap() = match result {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => CatalogSync::Failed {
                message: format!("{name}同步失败：{error}"),
            },
            Err(error) => {
                eprintln!("{name}同步任务中断：{error}");
                CatalogSync::Failed {
                    message: format!("{name}同步中断"),
                }
            }
        };
    });
    Ok((StatusCode::ACCEPTED, Json(CatalogSync::Running)))
}

async fn run_system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<(StatusCode, Json<SystemInputState>)> {
    let permit = state
        .input_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有平台目录同步或系统录入任务在执行"))?;
    let runtime = tokio::runtime::Handle::current();
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let job = state.store.read(id)?;
        jobs::verify_delivery(&state.store, &job)?;
        let input = system_input::begin_run(&state.store, &job, request.expected_version)?;
        let kind = input.plan.kind;
        drop(_automation);
        runtime.spawn_blocking(move || {
            let _permit = permit;
            system_input::run(&state.store, &job, kind);
            if let Ok(latest) = state.store.read(job.id) {
                collection::capture(&state.store, &latest);
            }
        });
        Ok((StatusCode::ACCEPTED, Json(input)))
    })
    .await
}

async fn cancel_system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<Json<SystemInputState>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        system_input::cancel(&state.store, id, request.expected_version).map(Json)
    })
    .await
}

async fn reconcile_system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<ReconcileRequest>,
) -> ApiResult<Json<SystemInputState>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let unit_id = request.unit_id.clone();
        let input = system_input::reconcile(&state.store, id, request)?;
        automation::workflow::input_reconciled(&state.store, id, &input, &unit_id)?;
        if let Ok(job) = state.store.read(id) {
            collection::capture(&state.store, &job);
        }
        Ok(Json(input))
    })
    .await
}

async fn lookup_system_input(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<wordtts_protocol::EntryLookupRequest>,
) -> ApiResult<Json<wordtts_protocol::EntryLookup>> {
    let permit = state
        .input_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| ServiceError::conflict("已有平台目录同步或系统录入任务在执行"))?;
    blocking(move || {
        let _permit = permit;
        state.store.read(id)?;
        system_input::lookup(&state.store, id, request).map(Json)
    })
    .await
}

async fn pause_generation(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = state.store.workflow_lock(id);
        jobs::pause(&state.store, id, request.expected_version).map(job_response)
    })
    .await
}

async fn resume_generation(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = state.store.workflow_lock(id);
        jobs::resume(&state.store, id, request.expected_version).map(job_response)
    })
    .await
}

async fn stop_generation(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        jobs::stop(&state.store, id, request.expected_version).map(job_response)
    })
    .await
}

async fn accept(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Json(request): Json<VersionRequest>,
) -> ApiResult<Json<Job>> {
    blocking(move || {
        let _automation = automation::workflow::manual(&state.store, id)?;
        let job = jobs::accept(&state.store, id, request.expected_version)?;
        collection::capture(&state.store, &job);
        Ok(job_response(job))
    })
    .await
}

const ARTIFACT_BYTES_HEADER: &str = "x-wordtts-artifact-bytes";

#[derive(Default, Deserialize)]
struct ArtifactQuery {
    preview: Option<bool>,
    generation: Option<u64>,
    #[serde(default)]
    offset: u64,
    length: Option<u64>,
}

impl ArtifactQuery {
    fn verify_generation(&self, job: &Job) -> ApiResult<()> {
        if self
            .generation
            .is_some_and(|generation| generation != job.generation)
        {
            return Err(ServiceError::conflict("音频已更新，请重新获取当前版本"));
        }
        Ok(())
    }
}

async fn audio(
    State(state): State<StateData>,
    Path((id, segment)): Path<(Uuid, u32)>,
    Query(query): Query<ArtifactQuery>,
) -> ApiResult<Response> {
    let slice = (query.offset, query.length);
    let (path, mime, offset) = blocking(move || {
        let job = state.store.read(id)?;
        query.verify_generation(&job)?;
        let clip = job
            .audio
            .iter()
            .find(|clip| clip.segment_id == segment)
            .ok_or_else(|| ServiceError::not_found("这段音频还没生成"))?;
        let path = state.store.clip_path(&job, segment);
        let offset = if query.preview == Some(true) && clip.format == AudioFormat::Mp3 {
            speech::mp3_preview_offset(&path).map_err(ServiceError::internal)?
        } else {
            0
        };
        Ok((path, clip.format.mime(), offset))
    })
    .await?;
    send_file_slice(path, mime, offset, slice).await
}

async fn review_image(
    State(state): State<StateData>,
    Path((id, figure)): Path<(Uuid, u32)>,
) -> ApiResult<Response> {
    // 导入时已把 PNG/JPEG 配图落盘；按实际存在的文件应答，避免每次请求解析整份任务快照。
    let found = blocking(move || {
        state.store.status(id)?;
        [ReviewImageFormat::Png, ReviewImageFormat::Jpeg]
            .into_iter()
            .map(|format| {
                (
                    state.store.review_image_path(id, figure, format),
                    format.mime(),
                )
            })
            .find(|(path, _)| path.is_file())
            .ok_or_else(|| ServiceError::not_found("这张配图无法读取"))
    })
    .await?;
    send_file(found.0, found.1).await
}

async fn review_figure(
    State(state): State<StateData>,
    Path((id, figure)): Path<(Uuid, u32)>,
) -> ApiResult<Response> {
    let path = blocking(move || {
        let job = state.store.read(id)?;
        system_input::review_figure_path(&state.store, &job, figure)
    })
    .await?;
    send_file(path, "image/png").await
}

async fn review_page(
    State(state): State<StateData>,
    Path((id, page)): Path<(Uuid, u32)>,
) -> ApiResult<Response> {
    let path = blocking(move || {
        state.store.status(id)?;
        let path = state.store.review_page_path(id, page);
        if page == 0 || !path.is_file() {
            return Err(ServiceError::not_found("原文页面不存在"));
        }
        Ok(path)
    })
    .await?;
    send_file(path, "image/png").await
}

async fn export(
    State(state): State<StateData>,
    Path(id): Path<Uuid>,
    Query(query): Query<ArtifactQuery>,
) -> ApiResult<Response> {
    let slice = (query.offset, query.length);
    let path = blocking(move || {
        let job = state.store.read(id)?;
        query.verify_generation(&job)?;
        if !matches!(job.stage, Stage::Ready | Stage::Accepted) {
            return Err(ServiceError::conflict("音频通过核验后可以导出"));
        }
        jobs::export_archive(&state.store, &job)
    })
    .await?;
    send_file_slice(path, "application/zip", 0, slice).await
}

async fn send_file(path: PathBuf, mime: &'static str) -> ApiResult<Response> {
    send_file_slice(path, mime, 0, (0, None)).await
}

async fn send_file_slice(
    path: PathBuf,
    mime: &'static str,
    preview_offset: u64,
    (offset, length): (u64, Option<u64>),
) -> ApiResult<Response> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(ServiceError::internal)?;
    let bytes = file
        .metadata()
        .await
        .map_err(ServiceError::internal)?
        .len()
        .saturating_sub(preview_offset);
    let remaining = bytes
        .checked_sub(offset)
        .ok_or_else(|| ServiceError::invalid("音频读取位置超出文件范围"))?;
    let requested_start = preview_offset.saturating_add(offset);
    if requested_start != 0 {
        file.seek(io::SeekFrom::Start(requested_start))
            .await
            .map_err(ServiceError::internal)?;
    }
    let length = length.map_or(remaining, |length| length.min(remaining));
    let mut response = Body::from_stream(ReaderStream::new(file.take(length))).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(ARTIFACT_BYTES_HEADER, HeaderValue::from(bytes));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(ServiceError::internal)?
}

type ApiResult<T> = Result<T, ServiceError>;

impl IntoResponse for ServiceError {
    fn into_response(self) -> Response {
        let (status, code) = match self.kind {
            ErrorKind::InvalidInput => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input"),
            ErrorKind::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            ErrorKind::Conflict => (StatusCode::CONFLICT, "conflict"),
            ErrorKind::UploadLimit => (StatusCode::PAYLOAD_TOO_LARGE, "upload_limit"),
            ErrorKind::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        (
            status,
            Json(ApiError {
                code: code.into(),
                message: self.message,
            }),
        )
            .into_response()
    }
}

#[cfg(test)]
mod voice_asset_tests {
    use super::*;
    use wordtts_protocol::Language;

    fn voice() -> Voice {
        Voice {
            id: "xunfei:common:10001009".into(),
            name: "英语-Amanda".into(),
            locale: "en-US".into(),
            language: Language::English,
            gender: None,
            avatar_url: None,
            sample_url: None,
            tags: Vec::new(),
        }
    }

    #[test]
    fn historical_voice_inherits_missing_catalog_assets() {
        let mut catalog = voice();
        catalog.avatar_url = Some("https://example.com/avatar.jpg".into());
        catalog.sample_url = Some("https://example.com/sample.wav".into());
        let merged = with_catalog_assets(voice(), Some(catalog));
        assert_eq!(
            merged.avatar_url.as_deref(),
            Some("https://example.com/avatar.jpg")
        );
        assert_eq!(
            merged.sample_url.as_deref(),
            Some("https://example.com/sample.wav")
        );
    }

    #[test]
    fn historical_asset_urls_take_precedence() {
        let mut snapshot = voice();
        snapshot.avatar_url = Some("https://example.com/old.jpg".into());
        let mut catalog = voice();
        catalog.avatar_url = Some("https://example.com/new.jpg".into());
        catalog.sample_url = Some("https://example.com/sample.wav".into());
        let merged = with_catalog_assets(snapshot, Some(catalog));
        assert_eq!(
            merged.avatar_url.as_deref(),
            Some("https://example.com/old.jpg")
        );
        assert_eq!(
            merged.sample_url.as_deref(),
            Some("https://example.com/sample.wav")
        );
    }
}
