use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{Context, PathPromptOptions, Window, point, px};
use uuid::Uuid;
use wordtts_protocol::{ExtensionItem, Job, RecordingImport, RecordingPhase, Stage};

use crate::{Desktop, Notice, NoticeKind, Overlay, SettingsTab};

pub(crate) const CHECKING_AUDIO_MODEL: &str = "正在检查语音识别模型";

pub(crate) struct AudioImport {
    job: Uuid,
    version: u64,
    operation: Uuid,
    batch: Option<Uuid>,
    pending_paths: Option<Vec<PathBuf>>,
    pub source_label: Option<String>,
    pub target_count: usize,
    pub started: Instant,
    pub step: AudioImportStep,
}

pub(crate) enum AudioImportStep {
    CheckingModel,
    NeedsModel(ExtensionItem),
    ChoosingFiles,
    Sending,
    Processing(RecordingImport),
    Cancelling,
    Failed {
        message: String,
        retry: AudioImportRetry,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum AudioImportRetry {
    Start,
    Progress,
    Cancel,
}

impl Desktop {
    pub(crate) fn show_audio_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_audio_import(None, cx);
        window.focus(&self.focus, cx);
    }

    pub(crate) fn import_audio_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.begin_audio_import(Some(paths), cx);
    }

    fn begin_audio_import(&mut self, paths: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        let (Some(client), Some(job)) = (self.client.clone(), self.job.as_ref()) else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        if job.stage != Stage::Draft || !job.audio.is_empty() {
            self.error = Some("请在生成音频前导入已有录音".into());
            cx.notify();
            return;
        }
        let target_count = job
            .manuscript
            .segments
            .iter()
            .filter(|segment| segment.included)
            .count();
        if target_count == 0 {
            self.error = Some("文稿没有需要音频的内容".into());
            cx.notify();
            return;
        }
        let operation = Uuid::new_v4();
        let next = AudioImport {
            job: job.id,
            version: job.version,
            operation,
            batch: None,
            pending_paths: paths,
            source_label: None,
            target_count,
            started: Instant::now(),
            step: AudioImportStep::CheckingModel,
        };
        let keep_sheet = self.overlay == Some(Overlay::AudioImport);
        self.close_recording_review(cx);
        self.audio_import_state = Some(next);
        self.error = None;
        self.busy = Some(CHECKING_AUDIO_MODEL);
        Self::request(
            cx,
            move || client.extensions(),
            move |this, result, cx| {
                if this.current_audio_import(operation).is_none() {
                    return;
                }
                let status = match result {
                    Ok(status) => status,
                    Err(error) => {
                        eprintln!("检查录音识别模型失败：{error:#}");
                        this.fail_audio_import(
                            "无法检查语音识别模型，请重试。".into(),
                            AudioImportRetry::Start,
                        );
                        return;
                    }
                };
                let model = status.asr.clone();
                this.extensions = Some(status);
                let Some(state) = this.current_audio_import(operation) else {
                    return;
                };
                if !model.installed {
                    state.step = AudioImportStep::NeedsModel(model);
                    this.busy = None;
                    this.overlay = Some(Overlay::AudioImport);
                    this.focus_after_render = Some("audio-model-settings");
                    return;
                }
                let paths = state.pending_paths.take();
                if let Some(paths) = paths {
                    this.upload_audio_files(operation, paths, cx);
                } else {
                    this.choose_audio_files(operation, cx);
                }
            },
        );
        if !keep_sheet {
            self.overlay = None;
        }
        cx.notify();
    }

    pub(crate) fn audio_model_settings_requested(&self) -> bool {
        self.audio_import_state.as_ref().is_some_and(|state| {
            matches!(&state.step, AudioImportStep::NeedsModel(_))
                && self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.id == state.job && job.stage == Stage::Draft)
        })
    }

    pub(crate) fn open_audio_model_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.present(Overlay::Settings, window, cx);
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        self.select_settings_tab(SettingsTab::Extensions, cx);
        if self
            .extensions
            .as_ref()
            .is_some_and(|status| !status.asr.busy)
        {
            self.focus_after_render = Some("settings-asr-install");
        }
    }

    pub(crate) fn retry_audio_import(&mut self, retry: AudioImportRetry, cx: &mut Context<Self>) {
        let Some(state) = self.audio_import_state.as_mut() else {
            return;
        };
        match retry {
            AudioImportRetry::Start => {
                let paths = state.pending_paths.take();
                self.begin_audio_import(paths, cx);
            }
            AudioImportRetry::Progress => {
                let Some(batch) = state.batch else {
                    return;
                };
                let operation = state.operation;
                let job = state.job;
                self.busy = Some("正在读取导入进度");
                state.step = AudioImportStep::Sending;
                self.poll_recording_import(job, operation, batch, cx);
                cx.notify();
            }
            AudioImportRetry::Cancel => {
                self.cancel_recording_import(cx);
            }
        }
    }

    fn choose_audio_files(&mut self, operation: Uuid, cx: &mut Context<Self>) {
        let Some(state) = self.current_audio_import(operation) else {
            return;
        };
        state.step = AudioImportStep::ChoosingFiles;
        self.overlay = None;
        self.busy = Some("正在选择音频");
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("选择音频".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                if this.current_audio_import(operation).is_none() {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        this.upload_audio_files(operation, paths, cx)
                    }
                    Ok(Err(error)) => {
                        this.fail_audio_import(error.to_string(), AudioImportRetry::Start)
                    }
                    _ => {
                        this.audio_import_state = None;
                        this.busy = None;
                        this.focus_after_render = Some("import-existing-audio");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn upload_audio_files(&mut self, operation: Uuid, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(state) = self.current_audio_import(operation) else {
            return;
        };
        state.source_label = match paths.as_slice() {
            [path] => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            _ => Some(format!("{} 个音频来源", paths.len())),
        };
        state.step = AudioImportStep::Sending;
        let (job, version) = (state.job, state.version);
        self.overlay = Some(Overlay::AudioImport);
        self.busy = Some("正在导入音频");
        let worker = client.clone();
        Self::request(
            cx,
            move || worker.start_audio_import(job, version, &paths),
            move |this, result, cx| {
                let Some(state) = this.current_audio_import(operation) else {
                    if let Ok(progress) = result {
                        Self::request(
                            cx,
                            move || client.close_audio_import(job, progress.id),
                            |_, _, _| {},
                        );
                    }
                    return;
                };
                let stopping = matches!(state.step, AudioImportStep::Cancelling);
                match result {
                    Ok(progress) => {
                        let batch = progress.id;
                        state.batch = Some(batch);
                        if stopping {
                            this.cancel_audio_batch(job, operation, batch, cx);
                        } else {
                            state.step = AudioImportStep::Processing(progress);
                            this.poll_recording_import(job, operation, batch, cx);
                        }
                    }
                    Err(_) if stopping => this.dismiss_audio_import(cx),
                    Err(error) => {
                        this.fail_audio_import(error.to_string(), AudioImportRetry::Start)
                    }
                }
            },
        );
    }

    fn poll_recording_import(
        &mut self,
        id: Uuid,
        operation: Uuid,
        batch: Uuid,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let executor = cx.background_executor().clone();
        let delay = executor.timer(Duration::from_millis(220));
        cx.spawn(async move |this, cx| {
            delay.await;
            if !this
                .update(cx, |this, _| this.audio_poll_active(operation))
                .unwrap_or(false)
            {
                return;
            }
            let response = executor
                .spawn(async move { client.audio_import_progress(id, batch) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.audio_poll_active(operation) {
                    return;
                }
                match response {
                    Ok(progress) => {
                        let phase = progress.phase;
                        if let Some(state) = this.current_audio_import(operation) {
                            if matches!(&state.step, AudioImportStep::Processing(current) if current == &progress) && phase.is_processing() {
                                this.poll_recording_import(id, operation, batch, cx);
                                return;
                            }
                            state.step = AudioImportStep::Processing(progress);
                        }
                        if phase.is_processing() {
                            this.poll_recording_import(id, operation, batch, cx);
                        } else if phase == RecordingPhase::Completed {
                            this.finish_audio_import(id, operation, cx);
                        } else {
                            this.busy = None;
                            this.focus_after_render = Some("retry-audio-import");
                        }
                    }
                    Err(error) => {
                        this.fail_audio_import(error.to_string(), AudioImportRetry::Progress)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn audio_poll_active(&self, operation: Uuid) -> bool {
        self.audio_import_state.as_ref().is_some_and(|state| {
            state.operation == operation
                && matches!(
                    state.step,
                    AudioImportStep::Sending | AudioImportStep::Processing(_)
                )
        })
    }

    fn finish_audio_import(&mut self, id: Uuid, operation: Uuid, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        Self::request(
            cx,
            move || client.job(id),
            move |this, result, cx| {
                if this.current_audio_import(operation).is_none() {
                    return;
                }
                match result {
                    Ok(job) => this.complete_audio_import(job, cx),
                    Err(error) => {
                        this.fail_audio_import(error.to_string(), AudioImportRetry::Progress)
                    }
                }
            },
        );
    }

    fn complete_audio_import(&mut self, job: Job, cx: &mut Context<Self>) {
        let clips = job.audio.len();
        self.close_recording_review(cx);
        self.busy = None;
        self.overlay = None;
        self.adopt(job, cx);
        if self.review.model.is_some() {
            self.open_audio_review(cx);
            if self.keyboard_focus {
                self.focus_after_render = Some("review-mode-audio");
            }
        }
        self.show_completion_notice(
            Notice {
                text: format!("已导入 {clips} 段音频"),
                kind: NoticeKind::Success,
                since: Instant::now(),
            },
            cx,
        );
    }

    fn current_audio_import(&mut self, operation: Uuid) -> Option<&mut AudioImport> {
        self.audio_import_state.as_mut().filter(|state| {
            state.operation == operation && self.job.as_ref().is_some_and(|job| job.id == state.job)
        })
    }

    fn fail_audio_import(&mut self, message: String, retry: AudioImportRetry) {
        self.busy = None;
        self.overlay = Some(Overlay::AudioImport);
        if let Some(state) = &mut self.audio_import_state {
            state.step = AudioImportStep::Failed { message, retry };
        }
        self.focus_after_render = Some("retry-audio-import");
    }

    pub(crate) fn cancel_recording_import(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.audio_import_state.as_mut() else {
            return false;
        };
        match &state.step {
            AudioImportStep::Sending => {}
            AudioImportStep::Processing(progress) if progress.phase.is_processing() => {}
            AudioImportStep::Failed {
                retry: AudioImportRetry::Progress | AudioImportRetry::Cancel,
                ..
            } => {}
            AudioImportStep::Processing(progress)
                if progress.phase == RecordingPhase::Completed =>
            {
                return true;
            }
            AudioImportStep::Cancelling => return true,
            _ => return false,
        }
        state.step = AudioImportStep::Cancelling;
        self.busy = Some("正在取消导入");
        if let Some(batch) = state.batch {
            let (job, operation) = (state.job, state.operation);
            self.cancel_audio_batch(job, operation, batch, cx);
        }
        cx.notify();
        true
    }

    fn cancel_audio_batch(
        &mut self,
        job: Uuid,
        operation: Uuid,
        batch: Uuid,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        Self::request(
            cx,
            move || {
                client.close_audio_import(job, batch)?;
                client.job(job)
            },
            move |this, result, cx| {
                let Some(state) = this.current_audio_import(operation) else {
                    return;
                };
                match result {
                    Ok(job)
                        if job.version != state.version
                            && job.stage == Stage::Ready
                            && !job.audio.is_empty() =>
                    {
                        this.complete_audio_import(job, cx);
                    }
                    Ok(_) => this.dismiss_audio_import(cx),
                    Err(error) => {
                        this.fail_audio_import(error.to_string(), AudioImportRetry::Cancel)
                    }
                }
            },
        );
    }

    fn dismiss_audio_import(&mut self, cx: &mut Context<Self>) {
        self.audio_import_state = None;
        self.overlay = None;
        self.busy = None;
        self.focus_after_render = Some("import-existing-audio");
        cx.notify();
    }

    pub(crate) fn close_recording_review(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.audio_import_state.take() else {
            return;
        };
        if self.busy == Some(CHECKING_AUDIO_MODEL) {
            self.busy = None;
        }
        if let (Some(client), Some(batch)) = (self.client.clone(), state.batch) {
            Self::request(
                cx,
                move || client.close_audio_import(state.job, batch),
                |_, _, _| {},
            );
        }
    }
}
