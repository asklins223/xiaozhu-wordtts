#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app;
mod audio_import;
mod client;
mod components;
mod file_drop;
mod local;
mod player;
mod review;
mod startup;
mod system_input;
mod tray;
mod view;
mod voices;
#[path = "../../shared/window_shape.rs"]
mod window_shape;
#[cfg(windows)]
#[path = "../../shared/windows_installation.rs"]
mod windows_installation;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, KeyBinding, ListAlignment, ListState,
    PathPromptOptions, TitlebarOptions, Window, WindowBounds, WindowOptions, actions, point, px,
    size,
};
use uuid::Uuid;
use wordtts_protocol::{Job, JobProgress, SpeechLoginChallenge, Stage, Voice, VoiceSettings};

pub(crate) use app::{HistoryView, Notice, NoticeKind, fraction};
use client::Client;
use components::motion::Transition;
use components::timeline::{InlineProgress, Timeline};
use local::{Appearance, Theme};
use player::Player;
use system_input::SystemInput;
use voices::{VoiceState, VoiceTarget};

actions!(wordtts, [TabNext, TabPrevious, OpenDocument, CloseWindow]);

#[derive(Clone, Copy, Eq, PartialEq)]
enum SettingsTab {
    General,
    Extensions,
    Data,
    Version,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Overlay {
    History,
    Settings,
    Appearance,
    Flow,
    Automation,
    AutomationReview,
    ReadingSettings,
    Voices(VoiceTarget),
    AudioImport,
    SystemInput,
    SystemInputReconcile(usize),
    SystemInputBatch,
    SpeechLogin,
}

struct ReviewChanges {
    settings: VoiceSettings,
    selection: Vec<bool>,
}

struct DocumentImport {
    token: Uuid,
    phase: wordtts_protocol::DocumentPhase,
    filename: String,
    started: Instant,
}

const SAVE_NOTICE_DURATION: Duration = Duration::from_millis(3400);
const SAVE_NOTICE_FADE: Duration = Duration::from_millis(220);
const READING_DOCUMENT: &str = "正在读取文稿";
const STOPPING_GENERATION: &str = "正在停止";

struct Desktop {
    client: Option<Client>,
    catalog: Vec<Voice>,
    voice_ui: VoiceState,
    workflow: app::workflow::WorkflowUi,
    job: Option<Job>,
    adjustments: Option<ReviewChanges>,
    progress: Option<JobProgress>,
    selected: Option<u32>,
    appearance: Appearance,
    brand: Option<Arc<gpui::RenderImage>>,
    startup: startup::Startup,
    available_update: Option<startup::UpdateNotice>,
    update_state: startup::UpdateState,
    file_drop: Option<file_drop::FileDropState>,
    dialog_open: bool,
    keyboard_focus: bool,
    focus: FocusHandle,
    focus_items: HashMap<String, FocusHandle>,
    focus_after_render: Option<&'static str>,
    manuscript: ListState,
    textbook_nav: ListState,
    review: review::ReviewState,
    review_revision: u64,
    review_assets: review::AssetRequests,
    overlay: Option<Overlay>,
    return_to_settings: bool,
    audio_import_state: Option<audio_import::AudioImport>,
    system_input: SystemInput,
    speech_login: Option<SpeechLoginChallenge>,
    speech_login_dismissed: Option<Uuid>,
    pause_request: bool,
    history: HistoryView,
    collection: Option<wordtts_protocol::CollectionStatus>,
    collection_busy: bool,
    extension_settings: app::ExtensionSettings,
    settings_tab: SettingsTab,
    settings_scroll: gpui::ScrollHandle,
    settings_data_loading: bool,
    settings_data_error: Option<String>,
    busy: Option<&'static str>,
    document_import: Option<DocumentImport>,
    error: Option<String>,
    /// 当前 error 是否来自生成轮询失败，避免清掉命令类错误。
    poll_error: bool,
    poll_failures: u32,
    notice: Option<Notice>,
    player: Option<Rc<Player>>,
    inline_progress: gpui::Entity<InlineProgress>,
    timeline: gpui::Entity<Timeline>,
    view_motion: view::ViewMotion,
    loading_audio: bool,
    playback_revision: u64,
    polling_revision: u64,
    progress_motion: Transition,
    pending_document: Option<PathBuf>,
    _appearance_observer: gpui::Subscription,
    _activation_observer: gpui::Subscription,
}

impl Desktop {
    fn new(pending_document: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window_shape::install(window);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let appearance_observer = cx.observe_window_appearance(window, |_, _, cx| cx.notify());
        let activation_observer = cx.observe_window_activation(window, |_, _, cx| cx.notify());
        let this = cx.weak_entity();
        window.on_next_frame(move |_, app| {
            let _ = this.update(app, |desktop, cx| desktop.start_launch(cx));
        });
        Self {
            client: None,
            catalog: Vec::new(),
            voice_ui: VoiceState::default(),
            workflow: app::workflow::WorkflowUi::default(),
            job: None,
            adjustments: None,
            progress: None,
            selected: None,
            appearance: Appearance::load(),
            brand: components::brand(),
            startup: startup::Startup::default(),
            available_update: None,
            update_state: startup::UpdateState::Checking,
            file_drop: None,
            dialog_open: false,
            keyboard_focus: false,
            focus,
            focus_items: HashMap::new(),
            focus_after_render: None,
            manuscript: ListState::new(0, ListAlignment::Top, px(260.)),
            textbook_nav: ListState::new(0, ListAlignment::Top, px(30.)),
            review: review::ReviewState::default(),
            review_revision: 0,
            review_assets: review::AssetRequests::default(),
            overlay: None,
            return_to_settings: false,
            audio_import_state: None,
            system_input: SystemInput::default(),
            speech_login: None,
            speech_login_dismissed: None,
            pause_request: false,
            history: HistoryView::default(),
            collection: None,
            collection_busy: false,
            extension_settings: app::ExtensionSettings::default(),
            settings_tab: SettingsTab::General,
            settings_scroll: gpui::ScrollHandle::new(),
            settings_data_loading: false,
            settings_data_error: None,
            busy: None,
            document_import: None,
            error: None,
            poll_error: false,
            poll_failures: 0,
            notice: None,
            player: None,
            inline_progress: cx.new(|_| InlineProgress::default()),
            timeline: cx.new(Timeline::new),
            view_motion: view::ViewMotion::default(),
            loading_audio: false,
            playback_revision: 0,
            polling_revision: 0,
            progress_motion: Transition::at(0., Instant::now()),
            pending_document,
            _appearance_observer: appearance_observer,
            _activation_observer: activation_observer,
        }
    }

    fn request<T: Send + 'static>(
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<T> + Send + 'static,
        finish: impl FnOnce(&mut Self, Result<T>, &mut Context<Self>) + 'static,
    ) {
        let future = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let _ = this.update(cx, |desktop, cx| {
                finish(desktop, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.busy = Some("正在连接");
        self.error = None;
        let old_job = self.job.as_ref().map(|job| job.id);
        Self::request(
            cx,
            move || {
                let client = Client::connect()?;
                let catalog = client.voices()?;
                let job = old_job.map(|id| client.job(id)).transpose()?;
                Ok((client, catalog, job))
            },
            |this, result, cx| {
                this.busy = None;
                match result {
                    Ok((client, catalog, job)) => {
                        this.client = Some(client);
                        this.catalog = catalog;
                        if this.catalog.is_empty() {
                            this.refresh_voice_catalog(cx);
                        } else {
                            this.prefetch_voice_avatars(false, cx);
                        }
                        if let Some(path) = this.pending_document.take() {
                            this.import(path, cx);
                        } else if let Some(job) = job {
                            this.adopt(job, cx);
                        }
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
            },
        );
    }

    fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.client.is_none() || self.dialog_open {
            return;
        }
        self.prompt_for_document(cx);
        window.focus(&self.focus, cx);
    }

    fn prompt_for_document(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择文稿".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.dialog_open = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if desktop.busy.is_some() {
                            desktop.error = Some("当前有操作正在进行，请稍后再导入文稿".into());
                        } else if let [path] = paths.as_slice() {
                            desktop.import(path.clone(), cx);
                        } else {
                            desktop.error = Some("每次导入一份文稿".into());
                        }
                    }
                    Ok(Ok(_)) | Err(_) => {}
                    Ok(Err(error)) => desktop.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_history(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.history.loading = false;
            self.history.error = Some("后端尚未连接，请重新检查".into());
            cx.notify();
            return;
        };
        self.history.request += 1;
        self.history.loading = true;
        self.history.loading_more = false;
        self.history.error = None;
        let request = self.history.request;
        let archived = self.history.archived;
        Self::request(
            cx,
            move || client.recent_archived(archived, None),
            move |this, result, _| {
                if this.history.request == request {
                    this.history.loading = false;
                    match result {
                        Ok(page) => {
                            this.history.list.reset(page.jobs.len());
                            this.history.jobs = page.jobs.into_iter().map(Arc::new).collect();
                            this.history.next_cursor = page.next_cursor;
                        }
                        Err(error) => this.history.error = Some(error.to_string()),
                    }
                }
            },
        );
    }

    pub(crate) fn load_more_history(&mut self, cx: &mut Context<Self>) {
        if self.history.loading || self.history.loading_more {
            return;
        }
        let Some(cursor) = self.history.next_cursor else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.history.request += 1;
        let request = self.history.request;
        self.history.loading_more = true;
        let archived = self.history.archived;
        Self::request(
            cx,
            move || client.recent_archived(archived, Some(cursor)),
            move |this, result, cx| {
                if this.history.request == request {
                    this.history.loading_more = false;
                    match result {
                        Ok(page) => {
                            let known: std::collections::HashSet<Uuid> =
                                this.history.jobs.iter().map(|job| job.id).collect();
                            let old_len = this.history.jobs.len();
                            this.history.jobs.extend(
                                page.jobs
                                    .into_iter()
                                    .filter(|job| !known.contains(&job.id))
                                    .map(Arc::new),
                            );
                            this.history
                                .list
                                .splice(old_len..old_len, this.history.jobs.len() - old_len);
                            this.history.next_cursor = page.next_cursor;
                            cx.notify();
                        }
                        Err(error) => this.history.error = Some(error.to_string()),
                    }
                }
            },
        );
    }

    fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Some(Overlay::History);
        self.history.action = None;
        self.load_history(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn show_history_tab(&mut self, archived: bool, cx: &mut Context<Self>) {
        if self.history.archived != archived {
            self.history.archived = archived;
            self.history.jobs.clear();
            self.history.action = None;
            self.history.list.reset(0);
            self.load_history(cx);
        }
    }

    fn archive_history_job(
        &mut self,
        id: Uuid,
        version: u64,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        self.update_history(id, false, cx, move |client| {
            client.archive_job(id, version, archived).map(Some)
        });
    }

    fn delete_history_job(&mut self, id: Uuid, version: u64, cx: &mut Context<Self>) {
        if self.history.action == Some(app::HistoryChoice::Delete(id)) {
            self.update_history(id, true, cx, move |client| {
                client.delete_job(id, version).map(|()| None)
            });
        }
    }

    fn clear_active_job(&mut self, cx: &mut Context<Self>) {
        self.close_recording_review(cx);
        self.stop_audio();
        self.receive_speech_login(None);
        self.clear_workflow();
        self.clear_system_input();
        self.polling_revision = self.polling_revision.wrapping_add(1);
        self.poll_failures = 0;
        self.poll_error = false;
        self.job = None;
        self.adjustments = None;
        self.voice_ui.dirty = false;
        self.progress = None;
        self.selected = None;
        self.review_revision += 1;
        self.review_assets.cancel();
        self.review = review::ReviewState::default();
        self.view_motion.clear_job();
        self.focus_items.clear();
    }

    fn update_history(
        &mut self,
        id: Uuid,
        deleted: bool,
        cx: &mut Context<Self>,
        update: impl FnOnce(Client) -> anyhow::Result<Option<Job>> + Send + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.history.mutating {
            return;
        }
        self.history.mutating = true;
        self.history.action = None;
        self.history.error = None;
        Self::request(
            cx,
            move || update(client),
            move |this, result, cx| {
                this.history.mutating = false;
                match result {
                    Ok(updated) => {
                        if deleted {
                            this.discard_queued_choices(id, cx);
                        }
                        if deleted && this.job.as_ref().is_some_and(|job| job.id == id) {
                            this.clear_active_job(cx);
                        } else if let Some(job) = updated
                            && this.job.as_ref().is_some_and(|current| current.id == id)
                        {
                            this.adopt(job, cx);
                        }
                        this.load_history(cx);
                    }
                    Err(error) => this.history.error = Some(error.to_string()),
                }
            },
        );
    }

    fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Some(Overlay::Settings);
        self.select_settings_tab(self.settings_tab, cx);
        window.focus(&self.focus, cx);
    }

    fn select_settings_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.settings_tab != tab {
            self.settings_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.settings_tab = tab;
        match tab {
            SettingsTab::Extensions => self.load_extensions(cx),
            SettingsTab::Data => self.load_collection(cx),
            _ => {}
        }
        cx.notify();
    }

    pub(crate) fn load_collection(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.settings_data_loading = false;
            self.settings_data_error = Some("后端尚未连接，请重新检查".into());
            cx.notify();
            return;
        };
        if self.settings_data_loading {
            return;
        }
        self.settings_data_loading = true;
        self.settings_data_error = None;
        Self::request(
            cx,
            move || client.collection_status(),
            |this, result, _| {
                this.settings_data_loading = false;
                match result {
                    Ok(status) => this.collection = Some(status),
                    Err(error) => this.settings_data_error = Some(error.to_string()),
                }
            },
        );
    }

    fn export_collection(&mut self, full: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.collection_busy {
            return;
        }
        self.collection_busy = true;
        self.settings_data_error = None;
        let receiver = cx.prompt_for_new_path(
            &app::download_directory(),
            Some(if full {
                "WordTTS 原件和音频.zip"
            } else {
                "WordTTS 训练样本.zip"
            }),
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |desktop, cx| match result {
                Ok(Ok(Some(path))) => {
                    Self::request(
                        cx,
                        move || client.export_collection(full, &path),
                        |this, result, cx| {
                            this.collection_busy = false;
                            match result {
                                Ok(()) => this.load_collection(cx),
                                Err(error) => this.settings_data_error = Some(error.to_string()),
                            }
                        },
                    );
                }
                Ok(Err(error)) => {
                    desktop.collection_busy = false;
                    desktop.settings_data_error = Some(error.to_string());
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {
                    desktop.collection_busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_job(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.busy.is_some() || self.history.mutating {
            return;
        }
        if self.job.as_ref().is_some_and(|job| job.id == id) {
            self.overlay = None;
            cx.notify();
            return;
        }
        self.busy = Some("正在打开文稿");
        self.history.error = None;
        Self::request(
            cx,
            move || client.job(id),
            |this, result, cx| {
                this.busy = None;
                match result {
                    Ok(job) => {
                        this.close_recording_review(cx);
                        this.overlay = None;
                        this.stop_audio();
                        this.adopt(job, cx);
                    }
                    Err(error) => this.history.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.busy.is_some() || !local::supported(&path) {
            if !local::supported(&path) {
                self.error = Some("请选择 DOCX 或 XLSX 文档".into());
                cx.notify();
            }
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.close_recording_review(cx);
        self.overlay = None;
        self.undock_plan();
        self.busy = Some(READING_DOCUMENT);
        let token = Uuid::new_v4();
        self.document_import = Some(DocumentImport {
            token,
            phase: wordtts_protocol::DocumentPhase::Receiving,
            filename: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            started: Instant::now(),
        });
        self.focus_after_render = Some("document-import-loading");
        let meter = client.clone();
        cx.spawn(async move |this, cx| {
            let bg = cx.background_executor().clone();
            loop {
                bg.timer(Duration::from_millis(450)).await;
                if !this
                    .read_with(cx, |desktop, _| {
                        desktop
                            .document_import
                            .as_ref()
                            .is_some_and(|d| d.token == token)
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                let client = meter.clone();
                let result = bg.spawn(async move { client.import_phase(token) }).await;
                let _ = this.update(cx, |desktop, cx| {
                    if let Some(doc) = desktop.document_import.as_mut()
                        && doc.token == token
                    {
                        if let Ok(Some(phase)) = result {
                            doc.phase = phase;
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        self.error = None;
        self.stop_audio();
        Self::request(
            cx,
            move || client.import(&path, token),
            |this, result, cx| {
                this.document_import = None;
                if result.is_err() {
                    this.focus_after_render = Some(if this.job.is_some() {
                        "open"
                    } else {
                        "choose-file"
                    });
                }
                this.on_command_result(result, cx);
            },
        );
        cx.notify();
    }

    fn adopt(&mut self, job: Job, cx: &mut Context<Self>) {
        if self
            .job
            .as_ref()
            .is_some_and(|current| current.id == job.id && current.version > job.version)
        {
            return;
        }
        let previous = self
            .job
            .as_ref()
            .map(|job| (job.id, job.generation, job.stage));
        if previous.is_none_or(|(id, generation, _)| id != job.id || generation != job.generation) {
            self.stop_audio();
            self.notice = None;
            self.progress_motion = Transition::at(0., Instant::now());
        }
        let new_document = previous.is_none_or(|(id, _, _)| id != job.id);
        if new_document || job.stage != Stage::Generating {
            self.receive_speech_login(None);
        }
        if new_document {
            self.reset_system_input(&job);
            self.manuscript.reset(job.manuscript.segments.len());
            // 控件焦点句柄和动画缓存按文档重建，避免跨任务累计。
            self.view_motion.clear_job();
            self.focus_items.clear();
            self.review_revision += 1;
            self.review_assets.cancel();
            self.review = review::ReviewState::new(&job.manuscript);
            self.selected = job
                .manuscript
                .segments
                .iter()
                .find(|segment| segment.included)
                .map(|segment| segment.id);
        }
        if self.review.model.is_none()
            && matches!(job.stage, Stage::Ready | Stage::Accepted)
            && self
                .selected
                .is_none_or(|selected| !job.audio.iter().any(|clip| clip.segment_id == selected))
        {
            self.selected = job.audio.first().map(|clip| clip.segment_id);
        }
        let previous_progress = self.progress.take().filter(|_| {
            previous.is_some_and(|(id, generation, _)| id == job.id && generation == job.generation)
        });
        self.progress = Some(JobProgress {
            version: job.version,
            stage: job.stage,
            generated: job.audio.len(),
            processed: previous_progress
                .as_ref()
                .map_or(job.audio.len() as f64, |progress| progress.processed),
            phase: previous_progress.and_then(|progress| progress.phase),
            total: job
                .manuscript
                .segments
                .iter()
                .filter(|segment| segment.included)
                .count(),
            speech_login: self.speech_login.clone(),
        });
        self.error = None;
        let active = job.stage == Stage::Generating;
        if self.keyboard_focus
            && self.overlay.is_none()
            && previous.is_none_or(|(id, _, stage)| id != job.id || stage != job.stage)
        {
            self.focus_after_render = match job.stage {
                Stage::Draft | Stage::Failed => Some("execution-plan"),
                Stage::Ready | Stage::Accepted => Some(
                    if self.client.is_some()
                        && job
                            .manuscript
                            .review
                            .as_ref()
                            .and_then(|review| review.kind.entry_kind())
                            .is_some()
                    {
                        "system-input"
                    } else {
                        "export"
                    },
                ),
                Stage::Generating => None,
            };
        }
        self.adjustments = None;
        self.workflow.original_selection = None;
        self.voice_ui.dirty = false;
        let load_input = job.stage == Stage::Accepted
            && (new_document || previous.is_some_and(|(_, _, stage)| stage != Stage::Accepted));
        self.review.sync_audio(&job);
        self.job = Some(job);
        if new_document {
            self.open_workflow(cx);
        }
        if load_input {
            self.refresh_system_input(cx);
        }
        self.refresh_open_workflow_review(cx);
        if new_document || previous.is_some_and(|(_, _, stage)| stage == Stage::Generating) {
            self.sync_review_material(cx);
        }
        if self.review.source_open
            || self
                .review
                .model
                .as_ref()
                .is_some_and(|model| model.document.kind == wordtts_protocol::ReviewKind::Textbook)
        {
            self.ensure_review_layout(cx);
        }
        self.polling_revision += 1;
        self.poll_failures = 0;
        if active {
            self.poll(cx);
        } else {
            self.apply_deferred_required_update();
        }
    }

    fn adjust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        self.adjustments = Some(ReviewChanges {
            settings: job.settings.clone(),
            selection: job
                .manuscript
                .segments
                .iter()
                .map(|segment| segment.included)
                .collect(),
        });
        self.stop_audio();
        self.review.audio_open = false;
        self.error = None;
        self.present(Overlay::ReadingSettings, window, cx);
    }

    fn discard_reading_adjustments(&mut self, cx: &mut Context<Self>) {
        let (Some(adjustments), Some(job)) = (self.adjustments.take(), self.job.as_mut()) else {
            return;
        };
        job.settings = adjustments.settings;
        self.voice_ui.dirty = false;
        for (segment, included) in job
            .manuscript
            .segments
            .iter_mut()
            .zip(adjustments.selection)
        {
            segment.included = included;
        }
        if self.review.model.is_none()
            && self
                .selected
                .is_none_or(|id| job.audio.iter().all(|clip| clip.segment_id != id))
        {
            self.selected = job.audio.first().map(|clip| clip.segment_id);
        }
        self.error = None;
        self.invalidate_reading_plan(cx);
        if self.keyboard_focus {
            self.focus_after_render = Some("adjust-voice");
        }
        cx.notify();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        let revision = self.polling_revision;
        let wait_ms = (350_u64.saturating_mul(1_u64 << self.poll_failures.min(4))).min(5_000);
        let delay = cx
            .background_executor()
            .timer(Duration::from_millis(wait_ms));
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            delay.await;
            let still_current = this
                .update(cx, |desktop, _| desktop.polling_revision == revision)
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let result = bg
                .spawn(async move {
                    let progress = client.progress(id)?;
                    let active = progress.stage == Stage::Generating;
                    let snapshot = (!active).then(|| client.job(id)).transpose()?;
                    Ok::<_, anyhow::Error>((progress, snapshot))
                })
                .await;
            let _ = this.update(cx, |desktop, cx| {
                if desktop.polling_revision != revision {
                    return;
                }
                match result {
                    Ok((_, Some(snapshot))) => {
                        desktop.poll_failures = 0;
                        desktop.adopt(snapshot, cx);
                        cx.notify();
                    }
                    Ok((progress, None)) => {
                        desktop.poll_failures = 0;
                        let overlay = desktop.overlay;
                        desktop.receive_speech_login(progress.speech_login.clone());
                        if desktop.progress.as_ref() != Some(&progress)
                            || desktop.poll_error
                            || desktop.overlay != overlay
                        {
                            cx.notify();
                        }
                        if desktop.poll_error {
                            desktop.error = None;
                            desktop.poll_error = false;
                        }
                        desktop.progress = Some(progress);
                        desktop.poll(cx);
                    }
                    Err(error) => {
                        let incompatible = error.is::<client::IncompatibleBackend>();
                        let error = error.to_string();
                        if !desktop.poll_error || desktop.error.as_ref() != Some(&error) {
                            cx.notify();
                        }
                        desktop.poll_error = true;
                        desktop.error = Some(error);
                        if !incompatible {
                            desktop.poll_failures = desktop.poll_failures.saturating_add(1);
                            desktop.poll(cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn on_command_result(&mut self, result: Result<Job>, cx: &mut Context<Self>) {
        self.busy = None;
        self.apply_job_result(result, cx);
    }

    fn apply_job_result(&mut self, result: Result<Job>, cx: &mut Context<Self>) {
        match result {
            Ok(job) => self.adopt(job, cx),
            Err(error) => {
                let message = error.to_string();
                // 版本冲突：自动拉一次最新任务，避免 Draft 阶段只留一行红字。
                if message.contains("任务已更新") {
                    self.refresh_current_job(cx);
                }
                self.error = Some(message);
            }
        }
    }

    fn refresh_current_job(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        Self::request(
            cx,
            move || client.job(id),
            move |this, result, cx| {
                if let Ok(job) = result
                    && this.job.as_ref().is_some_and(|current| current.id == id)
                {
                    this.adopt(job, cx);
                }
            },
        );
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if self.busy.is_some()
            || !self.workflow.allows_manual_changes()
            || self.editing_plan_voices()
            || job.archived
        {
            return;
        }
        let id = job.id;
        self.workflow.reset_plan();
        let request = wordtts_protocol::GenerateRequest {
            intent: wordtts_protocol::GenerationIntent::RefreshChanged,
            expected_version: job.version,
            segments: job
                .manuscript
                .segments
                .iter()
                .map(|segment| wordtts_protocol::SegmentEdit {
                    id: segment.id,
                    included: segment.included,
                })
                .collect(),
            settings: job.settings.clone(),
        };
        self.stop_audio();
        self.busy = Some("正在开始生成");
        self.error = None;
        Self::request(
            cx,
            move || client.generate(id, &request),
            Self::on_command_result,
        );
        cx.notify();
    }

    fn set_generation_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        // 暂停/继续是即时的本地往返，直接等结果切状态，不占用 busy 提示位。
        if self.pause_request {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let (id, version) = (job.id, job.version);
        self.pause_request = true;
        self.error = None;
        Self::request(
            cx,
            move || {
                if paused {
                    client.pause(id, version)
                } else {
                    client.resume(id, version)
                }
            },
            move |this, result, cx| {
                this.pause_request = false;
                // 用户在请求途中切到了别的任务：丢弃过期结果，不把界面顶回去。
                if this.job.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                // 暂停/继续不占用 busy，不清除并发中的停止/录入忙碌锁。
                this.apply_job_result(result, cx);
            },
        );
        cx.notify();
    }

    fn stop_generation(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let (id, version) = (job.id, job.version);
        self.busy = Some(STOPPING_GENERATION);
        self.error = None;
        Self::request(
            cx,
            move || client.stop(id, version),
            move |this, result, cx| {
                if this.busy == Some(STOPPING_GENERATION) {
                    this.busy = None;
                }
                if this.job.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                this.apply_job_result(result, cx);
            },
        );
        cx.notify();
    }

    fn choose_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.busy.is_some() {
            return;
        }
        let Some(job) = self.job.as_ref() else {
            return;
        };
        let revision = (job.id, job.generation);
        let directory = app::download_directory();
        let name = app::safe_filename(&format!("{}.zip", job.manuscript.title), 96);
        self.dialog_open = true;
        let receiver = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.dialog_open = false;
                match result {
                    Ok(Ok(Some(path))) if desktop.can_save_revision(revision) => {
                        desktop.export_to(path, cx)
                    }
                    Ok(Ok(Some(_))) if desktop.busy.is_some() => {
                        desktop.error = Some("当前有操作正在进行，请稍后重新导出".into())
                    }
                    Ok(Ok(Some(_))) => desktop.error = Some("当前文稿已变动，请重新导出".into()),
                    Ok(Err(error)) => desktop.error = Some(error.to_string()),
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        window.focus(&self.focus, cx);
    }

    fn export_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let id = job.id;
        self.busy = Some("正在导出");
        self.error = None;
        self.begin_save_notice("正在导出音频");
        Self::request(
            cx,
            move || client.export(id, &path),
            |this, result, cx| {
                this.busy = None;
                match result {
                    Ok(path) => this.finish_save_notice("已导出", &path, cx),
                    Err(error) => {
                        this.notice = None;
                        this.error = Some(error.to_string());
                    }
                }
            },
        );
        cx.notify();
    }

    fn choose_segment_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open || self.busy.is_some() {
            return;
        }
        let Some(job) = self.job.as_ref() else {
            return;
        };
        let Some(selected) = self.selected else {
            return;
        };
        let Some(clip) = job.audio.iter().find(|clip| clip.segment_id == selected) else {
            return;
        };
        let revision = (job.id, job.generation);
        let stem = job
            .manuscript
            .segments
            .iter()
            .find(|segment| segment.id == selected)
            .and_then(|segment| segment.filename_stem.clone())
            .unwrap_or_else(|| format!("{selected:04}"));
        let name = app::safe_filename(&format!("{stem}.{}", clip.format.extension()), 96);
        let directory = app::download_directory();
        self.dialog_open = true;
        let receiver = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.dialog_open = false;
                match result {
                    Ok(Ok(Some(path))) if desktop.can_save_revision(revision) => {
                        desktop.save_segment_to(path, selected, cx)
                    }
                    Ok(Ok(Some(_))) if desktop.busy.is_some() => {
                        desktop.error = Some("当前有操作正在进行，请稍后重新下载".into())
                    }
                    Ok(Ok(Some(_))) => {
                        desktop.error = Some("当前文稿已变动，请重新下载音频".into())
                    }
                    Ok(Err(error)) => desktop.error = Some(error.to_string()),
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        window.focus(&self.focus, cx);
    }

    fn save_segment_to(&mut self, path: PathBuf, selected: u32, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        let Some(clip) = job
            .audio
            .iter()
            .find(|clip| clip.segment_id == selected)
            .cloned()
        else {
            return;
        };
        let id = job.id;
        self.busy = Some("正在保存音频");
        self.error = None;
        self.begin_save_notice("正在保存音频");
        Self::request(
            cx,
            move || client.save_audio(id, &clip, &path),
            |this, result, cx| {
                this.busy = None;
                match result {
                    Ok(path) => this.finish_save_notice("已保存", &path, cx),
                    Err(error) => {
                        this.notice = None;
                        this.error = Some(error.to_string());
                    }
                }
            },
        );
        cx.notify();
    }

    fn can_save_revision(&self, revision: (Uuid, u64)) -> bool {
        self.busy.is_none()
            && self.job.as_ref().is_some_and(|job| {
                (job.id, job.generation) == revision
                    && matches!(job.stage, Stage::Ready | Stage::Accepted)
            })
    }

    fn begin_save_notice(&mut self, text: &'static str) {
        self.notice = Some(Notice {
            text: text.into(),
            kind: NoticeKind::Busy,
            since: Instant::now(),
        });
    }

    fn finish_save_notice(&mut self, action: &str, path: &std::path::Path, cx: &mut Context<Self>) {
        self.show_completion_notice(app::saved_notice(action, path), cx);
    }

    fn show_completion_notice(&mut self, notice: Notice, cx: &mut Context<Self>) {
        let since = notice.since;
        self.notice = Some(notice);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor
                .timer(SAVE_NOTICE_DURATION - SAVE_NOTICE_FADE)
                .await;
            let _ = this.update(cx, |desktop, cx| {
                if desktop
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.since == since)
                {
                    cx.notify();
                }
            });
            executor.timer(SAVE_NOTICE_FADE).await;
            let _ = this.update(cx, |desktop, cx| {
                if desktop
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.since == since)
                {
                    desktop.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select_segment(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.selected != Some(id) {
            self.stop_audio();
            self.selected = Some(id);
        }
        cx.notify();
    }

    fn stop_audio(&mut self) {
        if let Some(player) = self.player.take() {
            player.pause();
        }
        self.loading_audio = false;
        self.playback_revision += 1;
        self.stop_voice_preview();
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        self.stop_voice_preview();
        if self.loading_audio {
            return;
        }
        if let Some(player) = &self.player {
            if player.playing() {
                player.pause();
                self.playback_revision += 1;
                cx.notify();
                return;
            } else if player.play() {
                self.playback_revision += 1;
                self.watch_playback(cx);
                cx.notify();
                return;
            }
            self.player = None;
        }
        let (Some(client), Some(job), Some(selected)) =
            (self.client.clone(), self.job.as_ref(), self.selected)
        else {
            return;
        };
        let Some(clip) = job
            .audio
            .iter()
            .find(|clip| clip.segment_id == selected)
            .cloned()
        else {
            return;
        };
        let (id, generation) = (job.id, job.generation);
        self.loading_audio = true;
        let revision = self.playback_revision;
        Self::request(
            cx,
            move || {
                let path = client.audio(id, generation, &clip)?;
                player::PreparedAudio::load(&path)
            },
            move |this, result, cx| {
                if this.playback_revision != revision {
                    return;
                }
                this.loading_audio = false;
                match result.and_then(Player::open_prepared) {
                    Ok(player) if player.play() => {
                        this.player = Some(Rc::new(player));
                        this.watch_playback(cx);
                    }
                    Ok(_) => this.error = Some("无法播放音频".into()),
                    Err(error) => this.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn watch_playback(&self, cx: &mut Context<Self>) {
        let revision = self.playback_revision;
        let reduced = self.appearance.reduced_motion || cx.reduce_motion();
        let interval = if reduced {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(100)
        };
        let delay = cx.background_executor().timer(interval);
        cx.spawn(async move |this, cx| {
            delay.await;
            let _ = this.update(cx, |desktop, cx| {
                if desktop.playback_revision != revision {
                    return;
                }
                if desktop
                    .player
                    .as_ref()
                    .is_some_and(|player| player.playing())
                {
                    if desktop.appearance.reduced_motion || cx.reduce_motion() {
                        cx.notify();
                    }
                    desktop.watch_playback(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.appearance.theme = theme;
        self.save_appearance(cx);
    }

    fn save_appearance(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.appearance.save() {
            eprintln!("无法保存外观：{error}");
        }
        cx.notify();
    }

    fn focus_item(&mut self, id: &str, cx: &Context<Self>) -> FocusHandle {
        self.focus_items
            .entry(id.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }
}

fn main() {
    let mut package = velopack::VelopackApp::build().set_auto_apply_on_startup(false);
    #[cfg(windows)]
    {
        // Velopack rewrites the native uninstall entry before running its update hook.
        package = package.on_after_update_fast_callback(|_| {
            if let Ok(app) = std::env::current_exe()
                && let Some(root) = app.parent().and_then(std::path::Path::parent)
                && let Err(error) = windows_installation::register_uninstaller(root)
            {
                eprintln!("无法更新卸载入口：{error:#}");
            }
        });
    }
    package.run();
    let argument = std::env::args_os().nth(1).map(PathBuf::from);
    let application = gpui_platform::application();
    application.on_reopen(tray::reopen);
    application.run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("tab", TabNext, None),
            KeyBinding::new("shift-tab", TabPrevious, None),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-o"
                } else {
                    "ctrl-o"
                },
                OpenDocument,
                None,
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-w"
                } else {
                    "ctrl-w"
                },
                CloseWindow,
                None,
            ),
        ]);
        let initial_width = 1060.;
        let initial_height = 725.;
        let bounds = Bounds::centered(None, size(px(initial_width), px(initial_height)), cx);
        let handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    show: !cfg!(target_os = "macos"),
                    titlebar: Some(TitlebarOptions {
                        title: Some("小猪 WordTTS".into()),
                        appears_transparent: cfg!(any(target_os = "macos", target_os = "windows")),
                        traffic_light_position: cfg!(target_os = "macos")
                            .then(|| point(px(16.), px(17.))),
                    }),
                    window_min_size: Some(size(px(570.), px(560.))),
                    window_background: window_shape::window_background(),
                    app_owns_titlebar_drag: cfg!(target_os = "macos"),
                    ..Default::default()
                },
                move |window, cx| {
                    #[cfg(target_os = "macos")]
                    app::configure_macos_window(window);
                    cx.new(|cx| Desktop::new(argument, window, cx))
                },
            )
            .expect("无法打开 WordTTS 窗口");
        tray::install(cx, handle);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
