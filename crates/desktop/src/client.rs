use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::http::{Response, header};
use uuid::Uuid;
use wordtts_protocol::{
    API_VERSION, ApiError, AudioClip, AutomationAssessment, CatalogSync, ENDPOINT_FILE, Endpoint,
    EntryLookup, EntryLookupRequest, Health, Job, JobPage, JobProgress, MAX_JSON_RESPONSE_BYTES,
    MAX_UPLOAD_BYTES, PaperOptions, PaperTemplateCatalog, ReconcileRequest, RecordingImport,
    ReviewImageFormat, SystemInputRequest, SystemInputState, TextbookCatalog, TextbookInputDraft,
    VersionRequest, Voice, VoiceAssetKind, VoiceSettingsRequest, data_dir,
};

mod avatar;
mod model_import;

pub(crate) use model_import::{ModelImportProgress, ModelTransfer};

#[derive(Clone)]
pub struct Client {
    endpoint: Arc<RwLock<Endpoint>>,
    root: PathBuf,
    agent: Agent,
    avatars: Arc<avatar::AvatarCache>,
    samples: Arc<SampleCache>,
}

struct SampleCache {
    generation: AtomicU64,
    write_lock: Mutex<()>,
}

impl Default for SampleCache {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            write_lock: Mutex::new(()),
        }
    }
}

static CONNECT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug)]
pub(crate) struct IncompatibleBackend;

impl std::fmt::Display for IncompatibleBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("检测到其他版本的 WordTTS 后端正在运行，请退出后重试")
    }
}

impl std::error::Error for IncompatibleBackend {}

impl Client {
    pub fn connect() -> Result<Self> {
        Self::connect_at(&data_dir()?)
    }

    fn connect_at(root: &Path) -> Result<Self> {
        let _guard = CONNECT_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match Self::discover(root) {
            Ok(client) => return Ok(client),
            Err(error) if error.is::<IncompatibleBackend>() => return Err(error),
            Err(_) => {}
        }
        let executable =
            match std::env::var_os("WORDTTS_SERVER_PATH").filter(|path| !path.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => std::env::current_exe()?.with_file_name(if cfg!(windows) {
                    "wordtts-server.exe"
                } else {
                    "wordtts-server"
                }),
            };
        let mut command = Command::new(executable);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .context("无法启动后端，请检查安装目录")?;
        // An independently launched service might win the server lock during startup.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        let deadline = Instant::now() + Duration::from_secs(7);
        while Instant::now() < deadline {
            match Self::discover(root) {
                Ok(client) => return Ok(client),
                Err(error) if error.is::<IncompatibleBackend>() => return Err(error),
                Err(_) => {}
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        bail!("后端尚未连接")
    }

    fn discover(root: &Path) -> Result<Self> {
        let file = File::open(root.join(ENDPOINT_FILE))?;
        ensure!(file.metadata()?.len() <= 1024, "后端地址无效");
        let endpoint: Endpoint = serde_json::from_reader(BufReader::new(file))?;
        ensure!(
            endpoint.address.ip().is_loopback()
                && endpoint.token.len() == 64
                && endpoint.token.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "后端地址无效"
        );
        let endpoint_version = endpoint.version;
        let agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(1)))
            .timeout_global(Some(Duration::from_secs(150)))
            .build()
            .new_agent();
        let client = Self {
            endpoint: Arc::new(RwLock::new(endpoint)),
            root: root.to_owned(),
            agent,
            avatars: Arc::new(avatar::AvatarCache::new(root)),
            samples: Arc::new(SampleCache::default()),
        };
        let (url, authorization) = client.target("/health");
        let health: Health = read_json(
            client
                .agent
                .get(url)
                .config()
                .timeout_global(Some(Duration::from_secs(1)))
                .build()
                .header(header::AUTHORIZATION, authorization)
                .call()
                .context("无法检查本地后端状态")?,
        )?;
        if endpoint_version != API_VERSION || health.version != API_VERSION {
            return Err(IncompatibleBackend.into());
        }
        Ok(client)
    }

    pub fn voices(&self) -> Result<Vec<Voice>> {
        self.get("/voices")
    }

    pub fn refresh_voices(&self) -> Result<Vec<Voice>> {
        let (url, authorization) = self.target("/voices/refresh");
        let response = self
            .agent
            .post(url)
            .config()
            .timeout_global(Some(Duration::from_secs(42)))
            .build()
            .header(header::AUTHORIZATION, authorization)
            .send_json(())
            .context("讯飞音色暂时无法同步")?;
        read_json(response)
    }

    fn voice_asset(
        &self,
        id: &str,
        kind: VoiceAssetKind,
        job: Option<Uuid>,
    ) -> Result<Response<ureq::Body>> {
        ensure!(
            id.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b":-_".contains(&byte)),
            "音色标识无效"
        );
        let query = job.map_or_else(String::new, |id| format!("?job={id}"));
        self.get_response(&format!("/voices/{id}/{}{query}", kind.as_str()))
    }

    pub fn voice_avatar(&self, id: &str, url: &str, job: Option<Uuid>) -> Result<image::RgbaImage> {
        let generation = self.avatars.generation();
        if let Some(image) = self.avatars.load(id, url) {
            return Ok(image);
        }
        let mut response = success(self.voice_asset(id, VoiceAssetKind::Avatar, job)?)?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()?;
        let mut reader = image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        // Some provider JPEG portraits are 3750 × 3750, even in the voice list.
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let image = reader.decode()?.thumbnail(144, 144).into_rgba8();
        self.avatars.save(id, url, &image, generation);
        Ok(image)
    }

    pub fn voice_sample(&self, voice: &Voice, job: Option<Uuid>) -> Result<PathBuf> {
        let generation = self.samples.generation.load(Ordering::SeqCst);
        let directory = self.root.join("desktop-cache").join("voice-samples");
        let mut fingerprint = DefaultHasher::new();
        voice.id.hash(&mut fingerprint);
        voice.sample_url.hash(&mut fingerprint);
        let path = directory.join(format!("{:016x}.mp3", fingerprint.finish()));
        if path
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            touch_modified(&path);
            return Ok(path);
        }
        let response = success(self.voice_asset(&voice.id, VoiceAssetKind::Sample, job)?)?;
        ensure!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|value| value == "audio/mpeg"),
            "音色样音格式异常"
        );
        let _guard = self
            .samples
            .write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("音色缓存暂不可用"))?;
        ensure!(
            self.samples.generation.load(Ordering::SeqCst) == generation,
            "音色缓存已清理，请重新试听"
        );
        fs::create_dir_all(&directory)?;
        write_response(response, &path, None)?;
        prune_flat_cache(&directory, &path, 128 * 1024 * 1024);
        Ok(path)
    }

    pub fn extensions(&self) -> Result<wordtts_protocol::ExtensionsStatus> {
        self.get("/extensions")
    }

    pub fn install_asr_extension(&self) -> Result<wordtts_protocol::ExtensionsStatus> {
        self.post("/extensions/asr/install", &())
    }

    /// 清掉本机音色缩略图和样音；仍在进行中的下载不能重新写入旧缓存。
    pub fn clear_local_voice_cache(&self) -> Result<()> {
        self.avatars.clear()?;
        let _guard = self
            .samples
            .write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("音色缓存暂不可用"))?;
        self.samples.generation.fetch_add(1, Ordering::SeqCst);
        let directory = self.root.join("desktop-cache").join("voice-samples");
        if directory.is_dir() {
            std::fs::remove_dir_all(&directory)
                .with_context(|| format!("清理本机样音缓存失败：{}", directory.display()))?;
        }
        Ok(())
    }

    pub fn clear_voice_cache(&self) -> Result<wordtts_protocol::ExtensionsStatus> {
        self.post("/extensions/voice-cache/clear", &())
    }

    pub fn collection_status(&self) -> Result<wordtts_protocol::CollectionStatus> {
        self.get("/collection/status")
    }

    pub fn export_collection(&self, full: bool, target: &Path) -> Result<()> {
        let record: wordtts_protocol::CollectionExport =
            self.post(&format!("/collection/export?full={full}"), &())?;
        let response = self.get_response(&format!("/collection/exports/{}", record.id))?;
        write_response(response, target, Some((record.bytes, Some(&record.sha256))))
    }

    pub fn recent_archived(&self, archived: bool, before: Option<Uuid>) -> Result<JobPage> {
        match before {
            Some(cursor) => self.get(&format!("/jobs?archived={archived}&before={cursor}")),
            None => self.get(&format!("/jobs?archived={archived}")),
        }
    }

    pub fn archive_job(&self, id: Uuid, expected_version: u64, archived: bool) -> Result<Job> {
        let job: Job = self.post(
            &format!("/jobs/{id}/archive"),
            &serde_json::json!({"expected_version": expected_version, "archived": archived}),
        )?;
        if archived {
            self.clear_audio_cache(id);
        }
        Ok(job)
    }

    pub fn delete_job(&self, id: Uuid, version: u64) -> Result<()> {
        let (url, authorization) = self.target(&format!("/jobs/{id}?version={version}"));
        let response = self
            .agent
            .delete(url)
            .header(header::AUTHORIZATION, authorization)
            .call()
            .context("无法连接后端")?;
        // 服务端会拒绝 409（版本不符/任务不可删），必须把状态当失败。
        success(response)?;
        self.clear_audio_cache(id);
        Ok(())
    }

    pub fn job(&self, id: Uuid) -> Result<Job> {
        self.get(&format!("/jobs/{id}"))
    }

    pub fn progress(&self, id: Uuid) -> Result<JobProgress> {
        self.get(&format!("/jobs/{id}/progress"))
    }

    pub fn import_phase(&self, id: Uuid) -> Result<Option<wordtts_protocol::DocumentPhase>> {
        self.get(&format!("/imports/{id}"))
    }

    pub fn import(&self, path: &Path, import_id: Uuid) -> Result<Job> {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("文件名无法读取")?;
        let file = File::open(path).context("无法打开文档")?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "请选择一个 DOCX 或 XLSX 文件");
        let bytes = metadata.len();
        ensure!(bytes <= MAX_UPLOAD_BYTES, "文件超过 300 MB");
        let (url, authorization) = self.target("/jobs");
        let response = self
            .agent
            .post(url)
            .query("filename", filename)
            .query("import_id", import_id.to_string())
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, bytes.to_string())
            .send(&file)
            .context("无法连接后端")?;
        read_json(response)
    }

    pub(crate) fn workflow_plan(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationRunRequest,
    ) -> Result<wordtts_protocol::WorkflowPlan> {
        self.post(&format!("/jobs/{id}/workflow/plan"), request)
    }
    pub(crate) fn speech_check(
        &self,
        id: Uuid,
        request: &wordtts_protocol::SpeechCheck,
    ) -> Result<Option<String>> {
        self.post(&format!("/jobs/{id}/workflow/speech-check"), request)
    }

    pub fn generate(&self, id: Uuid, request: &wordtts_protocol::GenerateRequest) -> Result<Job> {
        self.post(&format!("/jobs/{id}/generate"), request)
    }
    pub fn save_voice_settings(&self, id: Uuid, request: &VoiceSettingsRequest) -> Result<Job> {
        let (url, authorization) = self.target(&format!("/jobs/{id}/voice-settings"));
        let response = self
            .agent
            .put(url)
            .header(header::AUTHORIZATION, authorization)
            .send_json(request)
            .context("无法保存朗读设置")?;
        read_json(response)
    }

    pub fn pause(&self, id: Uuid, expected_version: u64) -> Result<Job> {
        self.post(
            &format!("/jobs/{id}/pause"),
            &VersionRequest { expected_version },
        )
    }

    pub fn resume(&self, id: Uuid, expected_version: u64) -> Result<Job> {
        self.post(
            &format!("/jobs/{id}/resume"),
            &VersionRequest { expected_version },
        )
    }

    pub fn stop(&self, id: Uuid, expected_version: u64) -> Result<Job> {
        self.post(
            &format!("/jobs/{id}/stop"),
            &VersionRequest { expected_version },
        )
    }

    pub fn start_audio_import(
        &self,
        id: Uuid,
        expected_version: u64,
        selection: Option<&wordtts_protocol::RecordingSelection>,
        paths: &[PathBuf],
        cancelled: Arc<AtomicBool>,
    ) -> Result<RecordingImport> {
        ensure!(!cancelled.load(Ordering::Relaxed), "已取消导入");
        let files = crate::local::collect_audio_files(paths)?;
        let is_zip = |path: &Path| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
        };
        let archive;
        let mut temporary;
        if files.len() == 1 && is_zip(&files[0]) {
            archive = File::open(&files[0]).context("无法读取音频 ZIP")?;
            let bytes = archive.metadata()?.len();
            ensure!(
                bytes <= wordtts_protocol::MAX_RECORDING_TOTAL_BYTES,
                "音频总大小超过 4 GB"
            );
        } else {
            ensure!(!files.iter().any(|path| is_zip(path)), "请单独选择音频 ZIP");
            temporary = tempfile::NamedTempFile::new()?;
            let mut zip = zip::ZipWriter::new(BufWriter::new(temporary.as_file_mut()));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(true);
            let mut total = 0_u64;
            for (index, source) in files.iter().enumerate() {
                ensure!(!cancelled.load(Ordering::Relaxed), "已取消导入");
                let name = source
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("音频文件名无法读取")?;
                let file = File::open(source)?;
                let bytes = file.metadata()?.len();
                ensure!(
                    bytes <= wordtts_protocol::MAX_RECORDING_FILE_BYTES,
                    "「{name}」超过 512 MB"
                );
                total += bytes;
                ensure!(
                    total <= wordtts_protocol::MAX_RECORDING_TOTAL_BYTES,
                    "音频总大小超过 4 GB"
                );
                zip.start_file(format!("{index}/{name}"), options)?;
                let mut reader = CancellableReader {
                    inner: BufReader::new(file),
                    cancelled: cancelled.clone(),
                };
                io::copy(&mut reader, &mut zip)?;
            }
            ensure!(!cancelled.load(Ordering::Relaxed), "已取消导入");
            zip.finish()?.flush()?;
            archive = temporary.reopen()?;
        }
        let archive_len = archive.metadata()?.len();
        ensure!(!cancelled.load(Ordering::Relaxed), "已取消导入");
        let (url, authorization) = self.target(&format!("/jobs/{id}/audio-import"));
        let mut request = self
            .agent
            .post(url)
            .config()
            .timeout_global(Some(Duration::from_secs(900)))
            .build()
            .query("expected_version", &expected_version.to_string());
        if let Some(selection) = selection {
            request = request.query("selection", selection.as_str());
        }
        let body = ureq::SendBody::from_owned_reader(CancellableReader {
            inner: archive,
            cancelled,
        });
        let response = request
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/zip")
            .header(header::CONTENT_LENGTH, archive_len.to_string())
            .send(body)
            .context("无法上传录音")?;
        read_json(response)
    }

    pub fn audio_import_progress(&self, job: Uuid, batch: Uuid) -> Result<RecordingImport> {
        self.get(&format!("/jobs/{job}/audio-import/{batch}"))
    }

    pub fn close_audio_import(&self, job: Uuid, batch: Uuid) -> Result<()> {
        let (url, authorization) = self.target(&format!("/jobs/{job}/audio-import/{batch}"));
        let response = self
            .agent
            .delete(url)
            .header(header::AUTHORIZATION, authorization)
            .call()?;
        success(response).map(|_| ())
    }

    pub fn system_input(&self, id: Uuid) -> Result<Option<SystemInputState>> {
        self.get(&format!("/jobs/{id}/system-input"))
    }

    pub(crate) fn workflow(&self, id: Uuid) -> Result<wordtts_protocol::AutomationState> {
        self.get(&format!("/jobs/{id}/workflow"))
    }

    pub(crate) fn workflow_review(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationReviewRequest,
    ) -> Result<wordtts_protocol::AutomationReview> {
        self.post(&format!("/jobs/{id}/workflow/review"), request)
    }

    pub(crate) fn apply_workflow_review(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationApplyReview,
    ) -> Result<wordtts_protocol::AutomationState> {
        self.post(&format!("/jobs/{id}/workflow/review/apply"), request)
    }

    pub(crate) fn start_workflow(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationRunRequest,
    ) -> Result<wordtts_protocol::AutomationState> {
        self.post(&format!("/jobs/{id}/workflow/run"), request)
    }

    pub(crate) fn stop_workflow(
        &self,
        id: Uuid,
        run_id: Uuid,
    ) -> Result<wordtts_protocol::AutomationState> {
        self.post(
            &format!("/jobs/{id}/workflow/stop"),
            &wordtts_protocol::AutomationStopRequest { run_id },
        )
    }

    pub(crate) fn save_workflow_draft(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationDraftRequest,
    ) -> Result<wordtts_protocol::AutomationState> {
        let (url, authorization) = self.target(&format!("/jobs/{id}/workflow/draft"));
        let response = self
            .agent
            .put(url)
            .header(header::AUTHORIZATION, authorization)
            .send_json(request)
            .context("无法保存录入草稿")?;
        read_json(response)
    }

    pub(crate) fn record_voice_choice(
        &self,
        id: Uuid,
        request: &wordtts_protocol::AutomationVoiceChoiceRequest,
    ) -> Result<()> {
        self.post(&format!("/jobs/{id}/workflow/voice-choice"), request)
    }

    pub(crate) fn automation(&self, id: Uuid) -> Result<AutomationAssessment> {
        self.get(&format!("/jobs/{id}/automation"))
    }

    pub fn textbook_input_draft(&self, id: Uuid) -> Result<TextbookInputDraft> {
        self.get(&format!("/jobs/{id}/system-input/textbook-draft"))
    }

    pub(crate) fn suggest_textbook_title(
        &self,
        id: Uuid,
        request: &wordtts_protocol::TextbookTitleRequest,
    ) -> Result<wordtts_protocol::TextbookTitleSuggestion> {
        self.post(&format!("/jobs/{id}/system-input/textbook-title"), request)
    }

    pub(crate) fn textbook_catalog(
        &self,
        start: bool,
    ) -> Result<(CatalogSync, Option<TextbookCatalog>)> {
        self.catalog("/system-input/textbook-catalog", start)
    }

    pub(crate) fn paper_options(&self) -> Result<PaperOptions> {
        self.get("/system-input/paper-options")
    }

    pub(crate) fn paper_templates(
        &self,
        start: bool,
    ) -> Result<(CatalogSync, Option<PaperTemplateCatalog>)> {
        self.catalog("/system-input/paper-templates", start)
    }

    pub(crate) fn paper_template_review(
        &self,
        id: Uuid,
        request: &wordtts_protocol::PaperTemplateReviewRequest,
    ) -> Result<Option<wordtts_protocol::PaperTemplateReview>> {
        self.post(&format!("/jobs/{id}/workflow/paper-templates"), request)
    }

    fn catalog<T: DeserializeOwned>(
        &self,
        path: &str,
        start: bool,
    ) -> Result<(CatalogSync, Option<T>)> {
        let sync_path = format!("{path}/sync");
        let state = if start {
            self.post(&sync_path, &())?
        } else {
            self.get(&sync_path)?
        };
        let data = if state == CatalogSync::Running {
            None
        } else {
            self.get(path)?
        };
        Ok((state, data))
    }

    pub fn configure_system_input(
        &self,
        id: Uuid,
        request: &SystemInputRequest,
        expected_input_version: Option<u64>,
    ) -> Result<SystemInputState> {
        let path = match expected_input_version {
            Some(version) => format!("/jobs/{id}/system-input?expected_input_version={version}"),
            None => format!("/jobs/{id}/system-input"),
        };
        self.post(&path, request)
    }

    pub fn run_system_input(&self, id: Uuid, expected_version: u64) -> Result<SystemInputState> {
        self.post(
            &format!("/jobs/{id}/system-input/run"),
            &VersionRequest { expected_version },
        )
    }

    pub fn cancel_system_input(&self, id: Uuid, expected_version: u64) -> Result<SystemInputState> {
        self.post(
            &format!("/jobs/{id}/system-input/cancel"),
            &VersionRequest { expected_version },
        )
    }

    pub fn reconcile_system_input(
        &self,
        id: Uuid,
        request: &ReconcileRequest,
    ) -> Result<SystemInputState> {
        self.post(&format!("/jobs/{id}/system-input/reconcile"), request)
    }

    pub fn lookup_system_input(
        &self,
        id: Uuid,
        request: &EntryLookupRequest,
    ) -> Result<EntryLookup> {
        self.post(&format!("/jobs/{id}/system-input/lookup"), request)
    }

    pub fn accept(&self, id: Uuid, expected_version: u64) -> Result<Job> {
        self.post(
            &format!("/jobs/{id}/accept"),
            &VersionRequest { expected_version },
        )
    }

    pub fn review_image(
        &self,
        id: Uuid,
        figure: u32,
        format: ReviewImageFormat,
        cancelled: &AtomicBool,
    ) -> Result<Option<image::RgbaImage>> {
        let response = success(self.get_response(&format!("/jobs/{id}/review-images/{figure}"))?)?;
        let codec = match format {
            ReviewImageFormat::Png => image::ImageFormat::Png,
            ReviewImageFormat::Jpeg => image::ImageFormat::Jpeg,
        };
        Self::decode_review_asset(response, codec, cancelled)
    }

    pub fn review_figure(
        &self,
        id: Uuid,
        figure: u32,
        cancelled: &AtomicBool,
    ) -> Result<Option<image::RgbaImage>> {
        let response = success(self.get_response(&format!("/jobs/{id}/review-figures/{figure}"))?)?;
        Self::decode_review_asset(response, image::ImageFormat::Png, cancelled)
    }

    fn decode_review_asset(
        response: Response<ureq::Body>,
        codec: image::ImageFormat,
        cancelled: &AtomicBool,
    ) -> Result<Option<image::RgbaImage>> {
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(12 * 1024 * 1024)
            .read_to_vec()?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut decoder = image::ImageReader::with_format(io::Cursor::new(bytes), codec);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(6_000);
        limits.max_image_height = Some(6_000);
        limits.max_alloc = Some(80 * 1024 * 1024);
        decoder.limits(limits);
        let image = decoder.decode().context("无法读取配图")?;
        Ok(Some(if image.width() > 1100 || image.height() > 900 {
            image.thumbnail(1100, 900).into_rgba8()
        } else {
            image.into_rgba8()
        }))
    }

    pub fn review_layout(&self, id: Uuid) -> Result<wordtts_protocol::ReviewLayout> {
        self.get(&format!("/jobs/{id}/review-layout"))
    }

    pub fn review_page(
        &self,
        id: Uuid,
        page: u32,
        cancelled: &AtomicBool,
    ) -> Result<Option<image::RgbaImage>> {
        let response = success(self.get_response(&format!("/jobs/{id}/review-pages/{page}"))?)?;
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(12 * 1024 * 1024)
            .read_to_vec()?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let mut decoder =
            image::ImageReader::with_format(io::Cursor::new(bytes), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(6_000);
        limits.max_image_height = Some(6_000);
        limits.max_alloc = Some(80 * 1024 * 1024);
        decoder.limits(limits);
        let image = decoder.decode().context("无法读取原文页面")?;
        Ok(Some(image.into_rgba8()))
    }

    pub fn audio(&self, id: Uuid, generation: u64, clip: &AudioClip) -> Result<PathBuf> {
        let directory = self.root.join("desktop-cache").join(id.to_string());
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!(
            "{generation}-{}-preview.{}",
            clip.segment_id,
            clip.format.extension()
        ));
        if !path
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            let response = self.get_response(&format!(
                "/jobs/{id}/audio/{}?preview=true",
                clip.segment_id
            ))?;
            write_response(response, &path, None)?;
        }
        touch_modified(&path);
        if prune_due() {
            self.prune_audio_cache(&path);
        }
        Ok(path)
    }

    fn clear_audio_cache(&self, id: Uuid) {
        let _ = fs::remove_dir_all(self.root.join("desktop-cache").join(id.to_string()));
    }

    fn prune_audio_cache(&self, keep: &Path) {
        const LIMIT: u64 = 512 * 1024 * 1024;
        let Ok(entries) = fs::read_dir(self.root.join("desktop-cache")) else {
            return;
        };
        let mut files = Vec::new();
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().parse::<Uuid>().is_err()
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let Ok(entries) = fs::read_dir(entry.path()) else {
                continue;
            };
            for file in entries.flatten() {
                let name = file.file_name();
                let Some((_, extension)) =
                    name.to_str().and_then(|name| name.rsplit_once("-preview."))
                else {
                    continue;
                };
                if !matches!(extension, "mp3" | "wav") {
                    continue;
                }
                if let Ok(metadata) = file.metadata()
                    && metadata.is_file()
                {
                    files.push((
                        file.path(),
                        metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        metadata.len(),
                    ));
                }
            }
        }
        let mut total = files.iter().map(|(_, _, size)| size).sum::<u64>();
        files.sort_by_key(|(_, modified, _)| *modified);
        for (path, _, size) in files {
            if total <= LIMIT {
                break;
            }
            if path != keep && fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
                if let Some(directory) = path.parent() {
                    let _ = fs::remove_dir(directory);
                }
            }
        }
    }

    pub fn save_audio(&self, id: Uuid, clip: &AudioClip, target: &Path) -> Result<PathBuf> {
        let response = self.get_response(&format!("/jobs/{id}/audio/{}", clip.segment_id))?;
        write_response(response, target, Some((clip.bytes, clip.sha256.as_deref())))?;
        Ok(target.to_owned())
    }

    pub fn export(&self, id: Uuid, target: &Path) -> Result<PathBuf> {
        let response = self.get_response(&format!("/jobs/{id}/export"))?;
        write_response(response, target, None)?;
        Ok(target.to_owned())
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        read_json(self.get_response(path)?)
    }

    fn get_response(&self, path: &str) -> Result<Response<ureq::Body>> {
        match self.send_get(path) {
            Err(error) if is_reconnectable(&error) => {
                let client = Self::connect_at(&self.root)?;
                let endpoint = client.endpoint.read().unwrap().clone();
                *self.endpoint.write().unwrap() = endpoint;
                self.send_get(path)
            }
            response => response,
        }
    }

    fn send_get(&self, path: &str) -> Result<Response<ureq::Body>> {
        let (url, authorization) = self.target(path);
        self.agent
            .get(url)
            .header(header::AUTHORIZATION, authorization)
            .call()
            .context("无法连接后端")
    }

    fn post<T: DeserializeOwned>(&self, path: &str, request: &impl Serialize) -> Result<T> {
        let (url, authorization) = self.target(path);
        let response = self
            .agent
            .post(url)
            .header(header::AUTHORIZATION, authorization)
            .send_json(request)
            .context("无法连接后端")?;
        read_json(response)
    }

    fn target(&self, path: &str) -> (String, String) {
        let endpoint = self.endpoint.read().unwrap();
        (
            format!("http://{}/api/v1{path}", endpoint.address),
            format!("Bearer {}", endpoint.token),
        )
    }
}

/// 目录扫描不必每次下载都做：十分钟最多清一次。
fn prune_due() -> bool {
    static LAST: std::sync::OnceLock<Mutex<Option<Instant>>> = std::sync::OnceLock::new();
    let mutex = LAST.get_or_init(|| Mutex::new(None));
    let Ok(mut last) = mutex.lock() else {
        return false;
    };
    let now = Instant::now();
    if last.is_some_and(|when| now.duration_since(when) < Duration::from_secs(600)) {
        return false;
    }
    *last = Some(now);
    true
}

pub(super) fn touch_modified(path: &Path) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| File::open(path));
    if let Ok(file) = file {
        let _ = file.set_modified(SystemTime::now());
    }
}

pub(super) fn prune_flat_cache(directory: &Path, keep: &Path, limit: u64) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            files.push((
                entry.path(),
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                metadata.len(),
            ));
        }
    }
    let mut total = files.iter().map(|(_, _, size)| *size).sum::<u64>();
    if total <= limit {
        return;
    }
    files.sort_by_key(|(_, modified, _)| *modified);
    for (path, _, size) in files {
        if total <= limit {
            break;
        }
        if path != keep && fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn is_reconnectable(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<ureq::Error>() {
        Some(ureq::Error::Timeout(_)) => false,
        Some(ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Io(_)) => {
            true
        }
        Some(_) => false,
        None => false,
    }
}

struct CancellableReader<R> {
    inner: R,
    cancelled: Arc<AtomicBool>,
}

impl<R: Read> Read for CancellableReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("已取消导入"));
        }
        self.inner.read(buf)
    }
}

fn success(response: Response<ureq::Body>) -> Result<Response<ureq::Body>> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    if let Ok(error) = response
        .into_body()
        .into_with_config()
        .limit(16 * 1024)
        .read_json::<ApiError>()
    {
        bail!("{}", error.message)
    }
    bail!("操作未完成（{}）", status.as_u16())
}

fn read_json<T: DeserializeOwned>(response: Response<ureq::Body>) -> Result<T> {
    success(response)?
        .into_body()
        .into_with_config()
        .limit(MAX_JSON_RESPONSE_BYTES)
        .read_json()
        .context("后端响应无效")
}

fn write_response(
    response: Response<ureq::Body>,
    path: &Path,
    expected: Option<(u64, Option<&str>)>,
) -> Result<()> {
    let response = success(response)?;
    let reported = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .context("文件长度缺失")?;
    ensure!(
        reported > 0 && expected.is_none_or(|(bytes, _)| bytes == reported),
        "文件长度有误"
    );
    let reader = response
        .into_body()
        .into_with_config()
        .limit(reported.saturating_add(1))
        .reader();
    let sha256 = expected.and_then(|(_, sha256)| sha256);
    save_response_body(reader, path, reported, sha256)
}

fn save_response_body(
    mut reader: impl Read,
    destination: &Path,
    reported: u64,
    sha256: Option<&str>,
) -> Result<()> {
    let directory = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .context("保存路径没有文件夹")?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut output = BufWriter::new(staged.as_file_mut());
        let bytes = if let Some(expected) = sha256 {
            let mut digest = Sha256::new();
            let mut buffer = vec![0; 64 * 1024];
            let mut bytes = 0_u64;
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                bytes += count as u64;
                ensure!(bytes <= reported, "文件传输长度有误");
                digest.update(&buffer[..count]);
                output.write_all(&buffer[..count])?;
            }
            let actual = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            ensure!(
                actual.eq_ignore_ascii_case(expected),
                "下载的音频校验失败，请重新下载"
            );
            bytes
        } else {
            io::copy(&mut reader, &mut output)?
        };
        ensure!(bytes == reported, "文件传输不完整");
        output.flush()?;
    }
    staged.as_file().sync_all()?;
    staged.persist(destination).context("无法保存到所选位置")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve(
        responses: &[(&'static str, &str)],
    ) -> Result<(std::net::SocketAddr, std::thread::JoinHandle<()>)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let responses: Vec<_> = responses
            .iter()
            .map(|&(path, body)| (path, body.to_owned()))
            .collect();
        let handle = std::thread::spawn(move || {
            for (path, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                }
                let request = String::from_utf8_lossy(&request);
                assert!(request.starts_with(&format!("GET {path} ")), "{request}");
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        Ok((address, handle))
    }

    #[test]
    fn reads_recover_after_backend_endpoint_changes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let token = "a".repeat(64);
        let health = serde_json::to_string(&Health {
            version: API_VERSION,
        })?;
        let (old_address, old_server) = serve(&[("/api/v1/health", &health)])?;
        fs::write(
            root.join(ENDPOINT_FILE),
            serde_json::to_vec(&serde_json::json!({
                "version": API_VERSION,
                "address": old_address,
                "token": token,
            }))?,
        )?;
        let client = Client::connect_at(root)?;
        let clone = client.clone();
        old_server.join().unwrap();

        let (new_address, new_server) = serve(&[
            ("/api/v1/health", &health),
            (
                "/api/v1/jobs?archived=false",
                r#"{"jobs":[{"id":"01a22ca3-8d19-72ea-96f1-12f47e3013c9","title":"新后端任务","filename":"课文.docx","stage":"draft","created_at":1,"version":1,"archived":false}]}"#,
            ),
        ])?;
        fs::write(
            root.join(ENDPOINT_FILE),
            serde_json::to_vec(&serde_json::json!({
                "version": API_VERSION,
                "address": new_address,
                "token": token,
            }))?,
        )?;

        let page = clone.recent_archived(false, None)?;
        assert_eq!(page.jobs.len(), 1);
        assert_eq!(page.jobs[0].title, "新后端任务");
        assert_eq!(page.next_cursor, None);
        assert_eq!(client.endpoint.read().unwrap().address, new_address);
        new_server.join().unwrap();
        Ok(())
    }

    #[test]
    fn only_a_responding_wordtts_backend_reports_a_version_conflict() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let version = API_VERSION - 1;
        let token = "a".repeat(64);
        let health = serde_json::to_string(&Health { version })?;
        let (address, server) = serve(&[("/api/v1/health", &health)])?;
        let endpoint_file = root.join(ENDPOINT_FILE);
        fs::write(
            &endpoint_file,
            serde_json::to_vec(&Endpoint {
                version,
                address,
                token: token.clone(),
            })?,
        )?;
        assert!(
            matches!(Client::connect_at(root), Err(error) if error.is::<IncompatibleBackend>())
        );
        server.join().unwrap();

        let (address, server) = serve(&[("/api/v1/health", "{}")])?;
        let stale_endpoint = serde_json::to_vec(&Endpoint {
            version,
            address,
            token,
        })?;
        fs::write(&endpoint_file, &stale_endpoint)?;
        assert!(matches!(Client::discover(root), Err(error) if !error.is::<IncompatibleBackend>()));
        server.join().unwrap();
        assert_eq!(fs::read(endpoint_file)?, stale_endpoint);
        Ok(())
    }

    #[test]
    fn corrupt_download_never_replaces_the_existing_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("voice.mp3");
        fs::write(&target, b"previous")?;
        let correct = b"good";
        let expected = Sha256::digest(correct)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert!(save_response_body(&b"bad!"[..], &target, 4, Some(&expected)).is_err());
        assert_eq!(fs::read(&target)?, b"previous");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        save_response_body(&correct[..], &target, 4, Some(&expected))?;
        assert_eq!(fs::read(&target)?, correct);
        Ok(())
    }
}
