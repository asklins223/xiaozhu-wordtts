use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wordtts_protocol::{AutomationDraftRequest, AutomationVoiceChoiceRequest, data_dir};

#[derive(Clone, Deserialize, Serialize)]
pub(super) enum Choice {
    Input {
        request: AutomationDraftRequest,
        base: Option<wordtts_protocol::SystemInputConfig>,
        attempts: u8,
    },
    Voice(AutomationVoiceChoiceRequest),
}

impl Choice {
    pub(super) fn id(&self) -> Uuid {
        match self {
            Self::Input { request, .. } => request.id,
            Self::Voice(r) => r.id,
        }
    }
}
pub(super) type Queue = VecDeque<(Uuid, Choice)>;

fn path() -> Result<PathBuf> {
    Ok(data_dir()?.join("desktop-automation-outbox.json"))
}

pub(super) fn load() -> Result<Queue> {
    match fs::read(path()?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Queue::new()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn save(choices: &Queue) -> Result<()> {
    let destination = path()?;
    let parent = destination.parent().unwrap();
    fs::create_dir_all(parent)?;
    let staged = parent.join(format!(".wordtts-outbox-{}.part", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&staged)?;
        serde_json::to_writer(&mut file, choices)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staged, destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result
}
