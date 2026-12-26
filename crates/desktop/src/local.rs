use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wordtts_protocol::{MAX_RECORDING_FILES, data_dir};

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: Theme,
    pub solid: bool,
    pub reduced_motion: bool,
}

impl Appearance {
    pub fn load() -> Self {
        (|| -> Result<Self> {
            let path = data_dir()?.join("appearance.json");
            let bytes = fs::read(path)?;
            Ok(serde_json::from_slice(&bytes)?)
        })()
        .unwrap_or_default()
    }

    pub fn save(self) -> Result<()> {
        let root = data_dir()?;
        fs::create_dir_all(&root)?;
        let staged = root.join(format!(".{}.part", Uuid::new_v4()));
        fs::write(&staged, serde_json::to_vec(&self)?)?;
        if let Err(error) = fs::rename(&staged, root.join("appearance.json")) {
            let _ = fs::remove_file(staged);
            return Err(error.into());
        }
        Ok(())
    }
}

pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("docx") || extension.eq_ignore_ascii_case("xlsx")
        })
}

pub fn audio_supported(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            ["zip", "mp3", "wav", "m4a", "aac", "ogg", "opus", "flac"]
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

pub fn collect_audio_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    const MAX_DEPTH: usize = 16;
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            collect_audio_directory(path, 0, MAX_DEPTH, &mut files)?;
        } else if audio_supported(path) {
            files.push(path.clone());
        }
        anyhow::ensure!(
            files.len() <= MAX_RECORDING_FILES,
            "音频文件数量超过 {MAX_RECORDING_FILES} 个"
        );
    }
    files.sort_by(|left, right| {
        left.file_name()
            .cmp(&right.file_name())
            .then(left.cmp(right))
    });
    files.dedup();
    anyhow::ensure!(!files.is_empty(), "请选择音频文件、文件夹或音频 ZIP");
    anyhow::ensure!(
        files.len() <= MAX_RECORDING_FILES,
        "音频文件数量超过 {MAX_RECORDING_FILES} 个"
    );
    Ok(files)
}

fn collect_audio_directory(
    directory: &Path,
    depth: usize,
    max_depth: usize,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    if depth > max_depth || files.len() > MAX_RECORDING_FILES {
        return Ok(());
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if depth == 0 => {
            return Err(error).context("无法读取音频文件夹");
        }
        Err(_) => return Ok(()),
    };
    for entry in entries {
        if files.len() > MAX_RECORDING_FILES {
            return Ok(());
        }
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_audio_directory(&path, depth + 1, max_depth, files)?;
        } else if file_type.is_file() && audio_supported(&path) {
            files.push(path);
        }
    }
    Ok(())
}
