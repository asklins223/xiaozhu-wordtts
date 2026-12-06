use std::collections::HashSet;

use anyhow::{Context as _, Result, ensure};
use gpui::Context;
use wordtts_protocol::VoiceSettings;

use super::Speaker;
use crate::app::config_clipboard::TaskClipboard;
use crate::{Desktop, Overlay};

pub(super) enum ImportFeedback {
    Applied { unmatched_roles: usize },
    Failed(String),
}

impl Desktop {
    pub(crate) fn clear_voice_import_feedback(&mut self) {
        self.voice_ui.import_feedback = None;
    }

    pub(super) fn import_voice_config(&mut self, cx: &mut Context<Self>) {
        if self.overlay != Some(Overlay::ReadingSettings) || self.busy.is_some() {
            return;
        }
        let result = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| !text.trim().is_empty())
            .context("剪贴板为空，请先复制音色配置或全部配置")
            .and_then(|text| rebind_voice_config(&text, &self.speakers()));
        self.voice_ui.import_feedback = Some(match result {
            Ok((settings, unmatched_roles)) => {
                let Some(job) = self.job.as_mut() else { return };
                self.voice_ui.dirty |= job.settings != settings;
                job.settings = settings;
                self.voice_ui.param_drag = None;
                self.voice_ui.param_input = None;
                self.stop_voice_preview();
                ImportFeedback::Applied { unmatched_roles }
            }
            Err(error) => ImportFeedback::Failed(error.to_string()),
        });
        cx.notify();
    }
}

fn rebind_voice_config(text: &str, speakers: &[Speaker]) -> Result<(VoiceSettings, usize)> {
    let config: TaskClipboard =
        serde_json::from_str(text).context("剪贴板里没有有效的 WordTTS 音色配置")?;
    let mut settings = config.into_voice();
    ensure!(settings.uses_xunfei_only(), "配置中有无效的讯飞音色");
    ensure!(
        settings.params_are_valid(),
        "配置中的语速、语调或音量超出范围"
    );

    let roles: HashSet<_> = speakers
        .iter()
        .map(|speaker| speaker.key.as_str())
        .collect();
    let unmatched = settings
        .role_voices
        .keys()
        .chain(settings.role_params.keys())
        .filter(|key| !roles.contains(key.as_str()))
        .collect::<HashSet<_>>()
        .len();
    settings
        .role_voices
        .retain(|key, _| roles.contains(key.as_str()));
    settings
        .role_params
        .retain(|key, _| roles.contains(key.as_str()));
    Ok((settings, unmatched))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_input::EntryClipboardConfig;
    use wordtts_protocol::{VoiceParams, VoiceSlot, XUNFEI_AMANDA, XUNFEI_GEORGE, speaker_key};

    #[test]
    fn imports_voice_and_task_clipboards_by_role_name() -> Result<()> {
        let params = VoiceParams {
            rate: 37,
            pitch: 52,
            volume: 61,
        };
        let voice = VoiceSettings {
            english_male: Some(XUNFEI_GEORGE.into()),
            question_stem: Some(XUNFEI_AMANDA.into()),
            speed_percent: 110,
            role_voices: [
                ("alice".into(), XUNFEI_AMANDA.into()),
                ("bob".into(), XUNFEI_GEORGE.into()),
            ]
            .into(),
            role_params: [
                ("alice".into(), params),
                ("bob".into(), params),
                ("carol".into(), params),
            ]
            .into(),
            slot_params: [(VoiceSlot::EnglishMale, params)].into(),
            ..VoiceSettings::default()
        };
        let speakers = ["New Role", "  ALICE  "].map(|label| Speaker {
            label: label.into(),
            key: speaker_key(label),
            slots: vec![VoiceSlot::EnglishFemale],
        });
        let mut expected = voice.clone();
        expected.role_voices.remove("bob");
        expected.role_params.remove("bob");
        expected.role_params.remove("carol");

        for config in [
            TaskClipboard::Voice {
                voice: voice.clone(),
            },
            TaskClipboard::Task {
                voice,
                entry: EntryClipboardConfig::Textbook {
                    config: Default::default(),
                    source_records: Default::default(),
                },
            },
        ] {
            let text = serde_json::to_string(&config)?;
            assert_eq!(
                rebind_voice_config(&text, &speakers)?,
                (expected.clone(), 2)
            );
            assert!(!text.contains("segment_ids"));
        }
        Ok(())
    }

    #[test]
    fn rejects_non_voice_and_malformed_settings() -> Result<()> {
        assert!(rebind_voice_config("{}", &[]).is_err());
        let entry = EntryClipboardConfig::Textbook {
            config: Default::default(),
            source_records: Default::default(),
        };
        assert!(rebind_voice_config(&serde_json::to_string(&entry)?, &[]).is_err());
        for voice in [
            VoiceSettings {
                english: Some("unknown:123".into()),
                ..VoiceSettings::default()
            },
            VoiceSettings {
                slot_params: [(
                    VoiceSlot::English,
                    VoiceParams {
                        pitch: 101,
                        ..VoiceParams::default()
                    },
                )]
                .into(),
                ..VoiceSettings::default()
            },
        ] {
            let config = serde_json::to_string(&TaskClipboard::Voice { voice })?;
            assert!(rebind_voice_config(&config, &[]).is_err());
        }
        Ok(())
    }
}
