use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::ensure;
use gpui::{Context, PathPromptOptions, Window, point, px};
use wordtts_protocol::{AutomationModelKind, ExtensionItem, ExtensionsStatus};

use crate::client::{ModelImportProgress, ModelTransfer};
use crate::{Desktop, Overlay, SettingsTab};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ExtensionRequest {
    Refresh,
    InstallAsr,
    ClearVoiceCache,
}

pub(crate) struct ModelImport {
    pub(crate) kind: AutomationModelKind,
    pub(crate) step: ModelImportStep,
}

pub(crate) enum ModelImportStep {
    Choosing,
    Transferring {
        filename: String,
        progress: Arc<ModelImportProgress>,
    },
}

pub(crate) enum ModelImportOutcome {
    Imported(String),
    Failed(String),
}

#[derive(Default)]
pub(crate) struct ExtensionSettings {
    pub(crate) status: Option<ExtensionsStatus>,
    pub(crate) request: Option<ExtensionRequest>,
    pub(crate) error: Option<String>,
    pub(crate) model_import: Option<ModelImport>,
    decision: Option<ModelImportOutcome>,
    translation: Option<ModelImportOutcome>,
    model_revision: u64,
    asr_poll_revision: u64,
}

impl ExtensionSettings {
    pub(crate) fn outcome(&self, kind: AutomationModelKind) -> Option<&ModelImportOutcome> {
        match kind {
            AutomationModelKind::Decision => self.decision.as_ref(),
            AutomationModelKind::Translation => self.translation.as_ref(),
        }
    }

    fn set_outcome(&mut self, kind: AutomationModelKind, outcome: Option<ModelImportOutcome>) {
        match kind {
            AutomationModelKind::Decision => self.decision = outcome,
            AutomationModelKind::Translation => self.translation = outcome,
        }
    }

    fn apply_status(&mut self, mut status: ExtensionsStatus, request_revision: u64) {
        // 资源查询可以与导入并行。保留查询期间刚确认写入的模型。
        if request_revision != self.model_revision
            && let Some(current) = &self.status
        {
            status.automation_model = current.automation_model.clone();
            status.translation_model = current.translation_model.clone();
        }
        self.status = Some(status);
    }

    fn confirm_import(
        &mut self,
        kind: AutomationModelKind,
        status: ExtensionsStatus,
    ) -> anyhow::Result<()> {
        let model = model_item(&status, kind);
        ensure!(model.installed, "后端未确认模型已保存，请重新导入");
        let model = model.clone();
        let current = self.status.get_or_insert(status);
        match kind {
            AutomationModelKind::Decision => current.automation_model = model,
            AutomationModelKind::Translation => current.translation_model = model,
        }
        self.model_revision += 1;
        Ok(())
    }
}

fn model_item(status: &ExtensionsStatus, kind: AutomationModelKind) -> &ExtensionItem {
    match kind {
        AutomationModelKind::Decision => &status.automation_model,
        AutomationModelKind::Translation => &status.translation_model,
    }
}

impl Desktop {
    pub(crate) fn open_extension_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.present(Overlay::Settings, window, cx);
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        self.select_settings_tab(SettingsTab::Extensions, cx);
    }

    fn showing_extension_settings(&self) -> bool {
        self.overlay == Some(Overlay::Settings) && self.settings_tab == SettingsTab::Extensions
    }

    pub(crate) fn load_extensions(&mut self, cx: &mut Context<Self>) {
        self.request_extensions(ExtensionRequest::Refresh, cx);
    }

    pub(crate) fn install_asr_extension(&mut self, cx: &mut Context<Self>) {
        self.request_extensions(ExtensionRequest::InstallAsr, cx);
    }

    pub(crate) fn clear_voice_cache(&mut self, cx: &mut Context<Self>) {
        self.request_extensions(ExtensionRequest::ClearVoiceCache, cx);
    }

    fn request_extensions(&mut self, request: ExtensionRequest, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.extension_settings.error = Some("后端尚未连接，请重试".into());
            cx.notify();
            return;
        };
        if self.extension_settings.request.is_some() {
            return;
        }
        if request == ExtensionRequest::ClearVoiceCache {
            self.stop_voice_preview();
            self.voice_ui.clear_avatars();
        }
        let revision = self.extension_settings.model_revision;
        self.extension_settings.request = Some(request);
        self.extension_settings.error = None;
        Self::request(
            cx,
            move || match request {
                ExtensionRequest::Refresh => client.extensions(),
                ExtensionRequest::InstallAsr => client.install_asr_extension(),
                ExtensionRequest::ClearVoiceCache => {
                    if let Err(error) = client.clear_local_voice_cache() {
                        eprintln!("清理本机音色缓存失败：{error:#}");
                    }
                    client.clear_voice_cache()
                }
            },
            move |this, result, cx| {
                this.extension_settings.request = None;
                match result {
                    Ok(status) => {
                        let downloading = status.asr.busy;
                        this.extension_settings.apply_status(status, revision);
                        if downloading {
                            this.poll_asr_extension(cx);
                        }
                    }
                    Err(error) => this.extension_settings.error = Some(error.to_string()),
                }
            },
        );
        cx.notify();
    }

    fn poll_asr_extension(&mut self, cx: &mut Context<Self>) {
        self.extension_settings.asr_poll_revision =
            self.extension_settings.asr_poll_revision.wrapping_add(1);
        let revision = self.extension_settings.asr_poll_revision;
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            background.timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| {
                if this.extension_settings.asr_poll_revision == revision
                    && this.showing_extension_settings()
                    && this
                        .extension_settings
                        .status
                        .as_ref()
                        .is_some_and(|status| status.asr.busy)
                {
                    this.load_extensions(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn choose_automation_model(
        &mut self,
        kind: AutomationModelKind,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() || self.extension_settings.model_import.is_some() {
            return;
        }
        self.extension_settings.model_import = Some(ModelImport {
            kind,
            step: ModelImportStep::Choosing,
        });
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format!("选择{}（.gguf）", kind.label()).into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                this.extension_settings.model_import = None;
                match result {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        let path = paths.into_iter().next().expect("选择了一个模型文件");
                        this.import_automation_model(kind, path, cx);
                    }
                    Ok(Err(error)) => {
                        eprintln!("无法打开模型文件选择窗口：{error:#}");
                        this.extension_settings.set_outcome(
                            kind,
                            Some(ModelImportOutcome::Failed(
                                "无法打开文件选择窗口，请重试".into(),
                            )),
                        );
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn import_automation_model(
        &mut self,
        kind: AutomationModelKind,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.extension_settings.set_outcome(
                kind,
                Some(ModelImportOutcome::Failed("后端尚未连接，请重试".into())),
            );
            return;
        };
        let filename = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let progress = Arc::new(ModelImportProgress::default());
        self.extension_settings.set_outcome(kind, None);
        self.extension_settings.model_import = Some(ModelImport {
            kind,
            step: ModelImportStep::Transferring {
                filename: filename.clone(),
                progress: progress.clone(),
            },
        });
        self.observe_model_transfer(progress.clone(), cx);
        Self::request(
            cx,
            move || client.import_automation_model(&path, kind, &progress),
            move |this, result, _| {
                let settings = &mut this.extension_settings;
                settings.model_import = None;
                let outcome = match result.and_then(|status| settings.confirm_import(kind, status))
                {
                    Ok(()) => ModelImportOutcome::Imported(filename),
                    Err(error) => {
                        eprintln!("导入{}失败：{error:#}", kind.label());
                        ModelImportOutcome::Failed(error.to_string())
                    }
                };
                settings.set_outcome(kind, Some(outcome));
            },
        );
    }

    fn observe_model_transfer(&self, progress: Arc<ModelImportProgress>, cx: &mut Context<Self>) {
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut previous = ModelTransfer::OpeningFile;
            loop {
                background.timer(Duration::from_millis(100)).await;
                let phase = progress.phase();
                let active = this.update(cx, |this, cx| {
                    if !matches!(
                        this.extension_settings.model_import.as_ref().map(|import| &import.step),
                        Some(ModelImportStep::Transferring { progress: current, .. }) if Arc::ptr_eq(current, &progress)
                    ) {
                        return false;
                    }
                    if phase != previous && this.showing_extension_settings() {
                        cx.notify();
                    }
                    phase != ModelTransfer::AwaitingValidation
                });
                if !active.unwrap_or(false) {
                    break;
                }
                previous = phase;
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resource_query_started_during_import_cannot_undo_confirmation() {
        let mut settings = ExtensionSettings::default();
        let mut queried = ExtensionsStatus::default();
        queried.asr.busy = true;
        let query_revision = settings.model_revision;
        let mut imported = ExtensionsStatus::default();
        imported.automation_model.installed = true;

        settings
            .confirm_import(AutomationModelKind::Decision, imported)
            .unwrap();
        settings.apply_status(queried, query_revision);

        let status = settings.status.unwrap();
        assert!(status.automation_model.installed);
        assert!(!status.translation_model.installed);
        assert!(status.asr.busy);
    }

    #[test]
    fn confirmation_requires_the_requested_model_to_be_installed() {
        let mut settings = ExtensionSettings::default();
        let mut status = ExtensionsStatus::default();
        status.automation_model.installed = true;

        assert!(
            settings
                .confirm_import(AutomationModelKind::Translation, status)
                .is_err()
        );
        assert!(settings.status.is_none());
    }
}
