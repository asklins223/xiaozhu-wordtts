use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::speech::sha256_file;
use crate::store::private_file;

const MODEL_REVISION: &str = "73eca47697f980daa3d16112404174b6b950b514";
const MODEL_REPOSITORY: &str =
    "https://modelscope.cn/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue";
const FILES: [Asset; 2] = [
    Asset {
        name: "model.int8.onnx",
        bytes: 239_233_841,
        sha256: "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
    },
    Asset {
        name: "tokens.txt",
        bytes: 315_894,
        sha256: "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
    },
];

struct Asset {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct AssetStamp {
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
}

#[derive(Clone, Eq, PartialEq)]
struct VerifiedModel {
    path: PathBuf,
    stamps: [AssetStamp; FILES.len()],
}

static VERIFIED: OnceLock<Mutex<Option<VerifiedModel>>> = OnceLock::new();

pub(crate) fn directory(root: &Path) -> PathBuf {
    root.join("recognition")
        .join(format!("sensevoice-{MODEL_REVISION}"))
}

pub(crate) fn cleanup_stale_downloads(root: &Path) {
    let Ok(entries) = fs::read_dir(root.join("recognition")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("download-")
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) fn installed(root: &Path) -> bool {
    installed_path(root).is_some()
}

pub(super) fn installed_path(root: &Path) -> Option<PathBuf> {
    let path = directory(root);
    let mut stamps = Vec::with_capacity(FILES.len());
    for asset in &FILES {
        stamps.push(asset_stamp(&path.join(asset.name), asset)?);
    }
    let stamps: [AssetStamp; FILES.len()] = stamps.try_into().ok()?;
    let candidate = VerifiedModel {
        path: path.clone(),
        stamps,
    };
    let cache = VERIFIED.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && guard.as_ref() == Some(&candidate)
    {
        return Some(path);
    }
    if FILES
        .iter()
        .all(|asset| sha256_file(&path.join(asset.name)).is_ok_and(|hash| hash == asset.sha256))
    {
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(candidate);
        }
        return Some(path);
    }
    None
}

pub(crate) fn ensure_model(
    root: &Path,
    mut report: impl FnMut(u64, u64) -> Result<()>,
) -> Result<PathBuf> {
    if let Some(path) = installed_path(root) {
        return Ok(path);
    }
    let path = directory(root);
    let parent = path.parent().context("语音识别目录无效")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(parent)?;
    let client = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(15 * 60)))
        .max_redirects(6)
        .build()
        .new_agent();
    let total = FILES.iter().map(|asset| asset.bytes).sum();
    let mut completed = 0;
    for asset in &FILES {
        report(completed, total)?;
        let url = format!("{MODEL_REPOSITORY}/resolve/{MODEL_REVISION}/{}", asset.name);
        let mut response = client
            .get(&url)
            .call()
            .map_err(|_| anyhow::anyhow!("语音识别模型下载失败，请检查网络后重试"))?;
        let target = staging.path().join(asset.name);
        let mut file = private_file(&target)?;
        let mut body = response
            .body_mut()
            .with_config()
            .limit(asset.bytes + 1)
            .reader();
        let mut buffer = vec![0_u8; 256 * 1024];
        let mut received = 0_u64;
        let mut digest = Sha256::new();
        loop {
            let bytes = body.read(&mut buffer).context("语音识别模型下载中断")?;
            if bytes == 0 {
                break;
            }
            received += bytes as u64;
            ensure!(received <= asset.bytes, "收到的语音识别模型大小不符合预期");
            digest.update(&buffer[..bytes]);
            file.write_all(&buffer[..bytes])?;
            report(completed + received, total)?;
        }
        let hash = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        ensure!(
            received == asset.bytes && hash == asset.sha256,
            "语音识别模型校验失败，请重新下载"
        );
        file.sync_all()?;
        completed += received;
    }
    if path.exists() {
        fs::remove_dir_all(&path).context("无法替换损坏的语音识别模型")?;
    }
    fs::rename(staging.path(), &path)?;
    Ok(path)
}

fn asset_stamp(path: &Path, asset: &Asset) -> Option<AssetStamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() != asset.bytes {
        return None;
    }
    Some(AssetStamp {
        bytes: metadata.len(),
        modified: metadata.modified().ok()?,
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}
