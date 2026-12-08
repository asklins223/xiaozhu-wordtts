//! 本机推理运行时（llama.cpp）的定位与按需下载。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::error::ServiceError;
use crate::store::private_file;

const REVISION: &str = "b13005";
const SERVER_FILE: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum Archive {
    TarGz,
    Zip,
}

struct Asset {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
    archive: Archive,
}

const ASSET: Option<Asset> = platform_asset();

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const fn platform_asset() -> Option<Asset> {
    Some(Asset {
        name: "llama-b13005-bin-macos-arm64.tar.gz",
        bytes: 17_078_916,
        sha256: "1b43829e91fe87382ca151df535d5c9e559f815bdfd04366b9e4cc11bccd2eaa",
        archive: Archive::TarGz,
    })
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const fn platform_asset() -> Option<Asset> {
    Some(Asset {
        name: "llama-b13005-bin-win-cpu-x64.zip",
        bytes: 25_610_692,
        sha256: "f423649f6afd938946296d2bf6d58bff5a4979f2e4a5ced1ac1932b43a7709b0",
        archive: Archive::Zip,
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const fn platform_asset() -> Option<Asset> {
    Some(Asset {
        name: "llama-b13005-bin-ubuntu-x64.tar.gz",
        bytes: 23_788_505,
        sha256: "5fcce64ceae82f67775b2fecabf31fc998919dd40a550c7e360505d7dbd10dbe",
        archive: Archive::TarGz,
    })
}

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
)))]
const fn platform_asset() -> Option<Asset> {
    None
}

pub(super) fn directory(root: &Path) -> PathBuf {
    root.join("runtime").join(format!("llama-{REVISION}"))
}

fn url(asset: &Asset) -> String {
    format!(
        "https://github.com/ggml-org/llama.cpp/releases/download/{REVISION}/{}",
        asset.name
    )
}

/// 返回可执行的 llama-server 路径。优先使用随应用分发的版本，
/// 其次使用已下载的运组件，缺失时按固定版本下载并校验。
pub(super) fn ensure(root: &Path) -> Result<PathBuf, ServiceError> {
    let target = directory(root).join(SERVER_FILE);
    if target.is_file() {
        return Ok(target);
    }
    if let Ok(executable) = std::env::current_exe()
        && let Some(folder) = executable.parent()
    {
        let bundled = folder.join(SERVER_FILE);
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    let asset = ASSET.ok_or_else(|| ServiceError::conflict("当前系统暂不支持本机模型运行组件"))?;
    download_and_extract(root, &asset).map_err(|error| {
        eprintln!("本机模型运行组件准备失败：{error:#}");
        ServiceError::conflict("本机模型运行组件下载失败，请检查网络后重试")
    })?;
    if !target.is_file() {
        return Err(ServiceError::internal("本机模型运行组件不完整，请重试"));
    }
    Ok(target)
}

fn download_and_extract(root: &Path, asset: &Asset) -> Result<()> {
    let parent = root.join("runtime");
    fs::create_dir_all(&parent)?;
    let staging = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(&parent)?;
    let archive = staging.path().join(asset.name);
    let client = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(10 * 60)))
        .max_redirects(6)
        .build()
        .new_agent();
    let mut response = client
        .get(&url(asset))
        .call()
        .context("下载本机模型运行组件")?;
    let mut file = private_file(&archive)?;
    let mut body = response
        .body_mut()
        .with_config()
        .limit(asset.bytes + 1)
        .reader();
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut received = 0_u64;
    let mut digest = Sha256::new();
    loop {
        let bytes = body.read(&mut buffer).context("读取本机模型运行组件")?;
        if bytes == 0 {
            break;
        }
        received += bytes as u64;
        ensure!(received <= asset.bytes, "运行组件大小不符合预期");
        digest.update(&buffer[..bytes]);
        file.write_all(&buffer[..bytes])?;
    }
    let hash = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    ensure!(
        received == asset.bytes && hash == asset.sha256,
        "运行组件校验失败"
    );
    file.sync_all()?;
    drop(file);

    let extract = staging.path().join("extract");
    fs::create_dir_all(&extract)?;
    match asset.archive {
        Archive::TarGz => {
            let file = File::open(&archive)?;
            let decoder = flate2::read::GzDecoder::new(file);
            tar::Archive::new(decoder).unpack(&extract)?;
        }
        Archive::Zip => {
            let file = File::open(&archive)?;
            let mut zip = zip::ZipArchive::new(file)?;
            zip.extract(&extract)?;
        }
    }
    let executable = find_file(&extract, SERVER_FILE).context("运行组件缺少 llama-server")?;
    let folder = executable.parent().context("运行组件目录无效")?;
    let target = directory(root);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(folder, &target)?;
    Ok(())
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|item| item == name) {
                return Some(path);
            }
        }
    }
    None
}
