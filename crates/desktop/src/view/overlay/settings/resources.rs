use gpui::{Context, Div, FontWeight, Stateful, div, prelude::*, px};
use wordtts_protocol::{AutomationModelKind, ExtensionItem};

use crate::Desktop;
use crate::app::{ExtensionRequest, ModelImportOutcome, ModelImportStep};
use crate::audio_import::AudioImportRetry;
use crate::client::ModelTransfer;
use crate::components::{Icon, Palette, Tone, caption, icon, title};
use crate::view::progress_bar;

impl Desktop {
    pub(super) fn settings_resources(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let mut page = div().flex().flex_col().gap(px(12.));
        if let Some(error) = self.extension_settings.error.clone() {
            page = page.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(caption(error, palette.error).min_w_0().flex_1())
                    .child(
                        self.control(
                            "settings-resources-retry",
                            "重新读取",
                            Tone::Quiet,
                            self.extension_settings.request.is_none(),
                            palette,
                            cx,
                            |this, _, cx| this.load_extensions(cx),
                        )
                        .h(px(29.)),
                    ),
            );
        }
        let Some(status) = self.extension_settings.status.clone() else {
            if self.extension_settings.request.is_some() {
                page = page.child(caption("正在读取扩展资源…", palette.muted));
            }
            return page;
        };
        page.child(resource_group(
            "本机模型",
            palette,
            [
                self.recognition_resource(&status.asr, palette, cx),
                self.automation_model_resource(
                    AutomationModelKind::Decision,
                    &status.automation_model,
                    palette,
                    cx,
                ),
                self.automation_model_resource(
                    AutomationModelKind::Translation,
                    &status.translation_model,
                    palette,
                    cx,
                ),
            ],
        ))
        .child(resource_group(
            "运行环境与缓存",
            palette,
            [
                self.browser_resource(&status.browser, palette, cx),
                self.voice_cache_resource(&status.voice_cache, palette, cx),
            ],
        ))
    }

    fn recognition_resource(
        &mut self,
        item: &ExtensionItem,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let continuing = self.audio_model_settings_requested();
        let ready = item.installed;
        let starting = self.extension_settings.request == Some(ExtensionRequest::InstallAsr);
        let busy = starting || item.busy;
        let verifying = item.busy && item.processed >= item.total && item.total > 0;
        let failed = item.error.is_some() && !ready && !busy;
        let status = if starting {
            ResourceStatus::Busy("准备下载")
        } else if verifying {
            ResourceStatus::Busy("校验中")
        } else if item.busy {
            ResourceStatus::Busy("下载中")
        } else if ready {
            ResourceStatus::Ready("已安装")
        } else if failed {
            ResourceStatus::Failed("下载失败")
        } else {
            ResourceStatus::Quiet("未安装")
        };
        let feedback = if verifying {
            Some(caption("等待校验并保存", palette.muted))
        } else if item.busy && item.processed < item.total {
            Some(byte_progress(
                "下载进度",
                item.processed,
                item.total,
                palette,
            ))
        } else if failed {
            item.error
                .as_ref()
                .map(|error| caption(error.clone(), palette.error))
        } else {
            None
        };
        let action = (!busy && (!ready || continuing)).then(|| {
            self.control(
                "settings-asr-install",
                if ready {
                    "继续导入录音"
                } else if failed {
                    "重试下载"
                } else {
                    "下载模型"
                },
                if continuing {
                    Tone::Primary
                } else {
                    Tone::Secondary
                },
                ready || self.extension_settings.request.is_none(),
                palette,
                cx,
                move |this, _, cx| {
                    if ready {
                        this.retry_audio_import(AudioImportRetry::Start, cx);
                    } else {
                        this.install_asr_extension(cx);
                    }
                },
            )
        });
        let detail = if ready || item.total == 0 {
            "离线识别录音并匹配文稿".into()
        } else {
            format!(
                "离线识别录音并匹配文稿，约 {:.0} MB",
                item.total as f64 / 1_000_000.
            )
        };
        ResourceRow {
            name: "语音识别模型",
            detail: caption(detail, palette.muted),
            status,
            action,
            feedback,
        }
        .render(palette)
    }

    fn automation_model_resource(
        &mut self,
        kind: AutomationModelKind,
        item: &ExtensionItem,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (id, description) = match kind {
            AutomationModelKind::Decision => (
                "settings-automation-model",
                "WordTTS 判定契约 GGUF，用于音色与试卷录入建议",
            ),
            AutomationModelKind::Translation => (
                "settings-translation-model",
                "WordTTS GGUF，在乐学缺少对应课名时生成译稿",
            ),
        };
        let installed = item.installed;
        let outcome = self.extension_settings.outcome(kind);
        let failed = matches!(outcome, Some(ModelImportOutcome::Failed(_)));
        let import = self
            .extension_settings
            .model_import
            .as_ref()
            .filter(|import| import.kind == kind);
        let mut detail = caption(description, palette.muted);
        let (status, feedback) = match import.map(|import| &import.step) {
            Some(ModelImportStep::Choosing) => (ResourceStatus::Busy("选择文件中"), None),
            Some(ModelImportStep::Transferring { filename, progress }) => {
                detail = caption(filename.clone(), palette.muted).truncate();
                transfer_feedback(progress.phase(), palette)
            }
            None => match outcome {
                Some(ModelImportOutcome::Imported(filename)) if installed => {
                    detail = caption(filename.clone(), palette.muted).truncate();
                    (ResourceStatus::Ready("导入成功"), None)
                }
                Some(ModelImportOutcome::Failed(error)) => {
                    let message = if installed {
                        format!(
                            "重新导入失败。{error}。现有模型仍可使用。",
                            error = error.trim_end_matches('。')
                        )
                    } else {
                        error.clone()
                    };
                    (
                        if installed {
                            ResourceStatus::Ready("已导入")
                        } else {
                            ResourceStatus::Failed("导入失败")
                        },
                        Some(caption(message, palette.error)),
                    )
                }
                _ if installed => (ResourceStatus::Ready("已导入"), None),
                _ => (ResourceStatus::Quiet("未导入"), None),
            },
        };
        let action = import.is_none().then(|| {
            self.control(
                id,
                if failed {
                    "重试导入"
                } else if installed {
                    "重新导入"
                } else {
                    "导入模型"
                },
                if installed && !failed {
                    Tone::Quiet
                } else {
                    Tone::Secondary
                },
                self.extension_settings.model_import.is_none(),
                palette,
                cx,
                move |this, _, cx| this.choose_automation_model(kind, cx),
            )
        });
        ResourceRow {
            name: kind.label(),
            detail,
            status,
            action,
            feedback,
        }
        .render(palette)
    }

    fn browser_resource(
        &mut self,
        item: &ExtensionItem,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (status, detail) = if item.installed {
            let browser = item
                .detail
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&item.detail);
            (ResourceStatus::Quiet("可用"), format!("当前使用 {browser}"))
        } else {
            (
                ResourceStatus::Quiet("未找到"),
                "支持 Chrome、Edge 和 Chromium".into(),
            )
        };
        let action = self.control(
            "settings-browser-refresh",
            "重新检测",
            Tone::Quiet,
            self.extension_settings.request.is_none(),
            palette,
            cx,
            |this, _, cx| this.load_extensions(cx),
        );
        ResourceRow {
            name: "录入浏览器",
            detail: caption(detail, palette.muted),
            status,
            action: Some(action),
            feedback: None,
        }
        .render(palette)
    }

    fn voice_cache_resource(
        &mut self,
        item: &ExtensionItem,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let clearing = self.extension_settings.request == Some(ExtensionRequest::ClearVoiceCache);
        let status = if clearing {
            ResourceStatus::Busy("清理中")
        } else if item.installed {
            ResourceStatus::Quiet("已缓存")
        } else {
            ResourceStatus::Quiet("暂无缓存")
        };
        let action = (item.installed && !clearing).then(|| {
            self.control(
                "settings-voice-cache-clear",
                "清理缓存",
                Tone::Quiet,
                self.extension_settings.request.is_none(),
                palette,
                cx,
                |this, _, cx| this.clear_voice_cache(cx),
            )
        });
        ResourceRow {
            name: "讯飞音色缓存",
            detail: caption(item.detail.clone(), palette.muted),
            status,
            action,
            feedback: None,
        }
        .render(palette)
    }
}

fn transfer_feedback(phase: ModelTransfer, palette: Palette) -> (ResourceStatus, Option<Div>) {
    match phase {
        ModelTransfer::OpeningFile => (ResourceStatus::Busy("正在读取"), None),
        ModelTransfer::Sending { read, total } => (
            ResourceStatus::Busy("导入中"),
            Some(byte_progress("传输进度", read, total, palette)),
        ),
        ModelTransfer::AwaitingValidation => (
            ResourceStatus::Busy("校验中"),
            Some(caption(
                "正在检查文件并试运行，首次可能下载推理组件",
                palette.muted,
            )),
        ),
    }
}

fn byte_progress(label: &str, read: u64, total: u64, palette: Palette) -> Div {
    let ratio = read as f64 / total as f64;
    progress_bar(
        label,
        format!("{:.0}%", (ratio * 100.).floor()),
        ratio as f32,
        palette,
    )
}

struct ResourceRow {
    name: &'static str,
    detail: Div,
    status: ResourceStatus,
    action: Option<Stateful<Div>>,
    feedback: Option<Div>,
}

impl ResourceRow {
    fn render(self, palette: Palette) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .py(px(7.))
            .child(
                div()
                    .min_h(px(42.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(title(self.name, 14.))
                            .child(self.detail),
                    )
                    .child(self.status.render(palette))
                    .child(
                        div().flex_none().w(px(96.)).children(
                            self.action
                                .map(|button| button.w_full().h(px(32.)).px(px(5.))),
                        ),
                    ),
            )
            .children(self.feedback)
    }
}

#[derive(Clone, Copy)]
enum ResourceStatus {
    Ready(&'static str),
    Busy(&'static str),
    Failed(&'static str),
    Quiet(&'static str),
}

impl ResourceStatus {
    fn render(self, palette: Palette) -> Div {
        let (label, color, weight) = match self {
            Self::Ready(label) | Self::Busy(label) => {
                (label, palette.selected_text, FontWeight::SEMIBOLD)
            }
            Self::Failed(label) => (label, palette.error, FontWeight::MEDIUM),
            Self::Quiet(label) => (label, palette.muted, FontWeight::NORMAL),
        };
        div()
            .flex_none()
            .w(px(80.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(5.))
            .children(matches!(self, Self::Ready(_)).then(|| icon(Icon::Check, color, 13.)))
            .child(caption(label, color).font_weight(weight))
    }
}

fn resource_group(
    label: &'static str,
    palette: Palette,
    rows: impl IntoIterator<Item = Div>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .child(caption(label, palette.muted).font_weight(FontWeight::MEDIUM))
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            row.when(index > 0, |row| {
                row.border_t_1().border_color(palette.border)
            })
        }))
}
