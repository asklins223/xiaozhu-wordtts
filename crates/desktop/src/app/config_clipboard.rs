use std::time::Instant;

use gpui::{ClipboardItem, Context};
use serde::{Deserialize, Serialize};
use wordtts_protocol::{Stage, SystemInputPlan, VoiceSettings};

use super::{Notice, NoticeKind};
use crate::Desktop;
use crate::system_input::{EntryClipboardConfig, InputCopy};

#[derive(Deserialize, Serialize)]
#[serde(tag = "wordtts_config", rename_all = "snake_case")]
pub(crate) enum TaskClipboard {
    Voice {
        voice: VoiceSettings,
    },
    Task {
        voice: VoiceSettings,
        entry: EntryClipboardConfig,
    },
}

impl TaskClipboard {
    pub(crate) fn into_voice(self) -> VoiceSettings {
        match self {
            Self::Voice { voice } | Self::Task { voice, .. } => voice,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ConfigCopy {
    Voice,
    Entry,
    All,
}

impl ConfigCopy {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Voice => "复制音色配置",
            Self::Entry => "复制录入配置",
            Self::All => "复制全部配置",
        }
    }

    fn copied_notice(self) -> &'static str {
        match self {
            Self::Voice => "已复制音色配置，可在朗读设置中导入",
            Self::Entry => "已复制录入配置，可在录入设置中导入",
            Self::All => "已复制音色和录入配置，可在对应设置中导入",
        }
    }
}

impl Desktop {
    fn current_entry_plan(&self) -> Option<&SystemInputPlan> {
        let job = self.job.as_ref()?;
        let state = self.system_input.state.as_ref()?;
        (job.stage == Stage::Accepted
            && state.plan.audio_revision == job.generation
            && !state.status.is_active())
        .then_some(&state.plan)
    }

    pub(crate) fn available_task_config_copy(&self) -> Option<ConfigCopy> {
        let job = self.job.as_ref()?;
        if self.adjustments.is_some()
            || !matches!(job.stage, Stage::Failed | Stage::Ready | Stage::Accepted)
        {
            return None;
        }
        let voice = job.stage == Stage::Failed
            || !job.voice_snapshot.is_empty()
            || job.settings != VoiceSettings::default();
        match (voice, self.current_entry_plan().is_some()) {
            (true, true) => Some(ConfigCopy::All),
            (true, false) => Some(ConfigCopy::Voice),
            (false, true) if !self.review.entry_open => Some(ConfigCopy::Entry),
            _ => None,
        }
    }

    pub(crate) fn copy_task_config(&mut self, target: ConfigCopy, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        let config = match target {
            ConfigCopy::Voice => TaskClipboard::Voice {
                voice: job.settings.clone(),
            },
            ConfigCopy::Entry => {
                if self.current_entry_plan().is_some() {
                    self.copy_system_input_result(InputCopy::Config, cx);
                }
                return;
            }
            ConfigCopy::All => {
                let Some(plan) = self.current_entry_plan() else {
                    return;
                };
                TaskClipboard::Task {
                    voice: job.settings.clone(),
                    entry: EntryClipboardConfig::from_plan(plan),
                }
            }
        };
        match serde_json::to_string_pretty(&config) {
            Ok(text) => self.write_config_to_clipboard(target, text, cx),
            Err(_) => self.error = Some("无法复制本次任务的配置，请重试".into()),
        }
        cx.notify();
    }

    pub(crate) fn write_config_to_clipboard(
        &mut self,
        target: ConfigCopy,
        text: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.system_input.copied = None;
        self.show_completion_notice(
            Notice {
                text: target.copied_notice().into(),
                kind: NoticeKind::Success,
                since: Instant::now(),
            },
            cx,
        );
    }
}
