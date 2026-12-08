//! 本机模型的导入与状态。模型是单个 GGUF 文件，导入后在数据目录内固定存放。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use wordtts_protocol::MAX_AUTOMATION_MODEL_BYTES;

use crate::error::ServiceError;

const MODEL_DIR: &str = "automation-models";
const MODEL_FILE: &str = "wordtts-model.gguf";
const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const GGUF_HEADER_BYTES: usize = 24;

pub(super) const MODEL_REQUIRED: &str = "请在设置的「扩展资源」中导入本机模型";
pub(super) const MODEL_LABEL: &str = "wordtts-2b";

pub(crate) fn path(root: &Path) -> PathBuf {
    root.join(MODEL_DIR).join(MODEL_FILE)
}

pub(crate) fn staging_dir(root: &Path) -> PathBuf {
    root.join(MODEL_DIR)
}

pub(crate) fn installed(root: &Path) -> bool {
    valid_file(&path(root))
}

fn valid_file(path: &Path) -> bool {
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    if !metadata.is_file() || metadata.len() > MAX_AUTOMATION_MODEL_BYTES as u64 {
        return false;
    }
    let mut header = [0_u8; GGUF_HEADER_BYTES];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && valid_header(&header)
}

/// GGUF 头部：魔数、版本、张量数量、元数据数量。只有文件头、没有张量
/// 或元数据的文件不能作为模型加载，应当在导入时拒绝。
fn valid_header(header: &[u8; GGUF_HEADER_BYTES]) -> bool {
    if &header[..4] != GGUF_MAGIC {
        return false;
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let tensors = u64::from_le_bytes(header[8..16].try_into().expect("header slice"));
    let metadata = u64::from_le_bytes(header[16..24].try_into().expect("header slice"));
    (2..=3).contains(&version) && tensors > 0 && metadata > 0
}

/// 把完整上传的文件移入模型位置。`staged` 必须在数据目录内，先校验再替换。
pub(crate) fn install(root: &Path, staged: &Path) -> Result<(), ServiceError> {
    let _slot = super::local_model::exclusive()?;
    let metadata = staged
        .metadata()
        .map_err(|_| ServiceError::invalid("无法读取模型文件"))?;
    if !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_AUTOMATION_MODEL_BYTES as u64
    {
        return Err(ServiceError::invalid("请选择有效的本机模型文件"));
    }
    let mut header = [0_u8; GGUF_HEADER_BYTES];
    File::open(staged)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|_| ServiceError::invalid("请选择有效的本机模型文件"))?;
    if !valid_header(&header) {
        return Err(ServiceError::invalid("请选择有效的本机模型文件"));
    }
    let target = path(root);
    let parent = target.parent().expect("model path has a parent");
    fs::create_dir_all(parent).map_err(ServiceError::internal)?;
    // Windows 不能直接覆盖已存在的文件；新文件已校验完成再替换旧模型。
    match fs::rename(staged, &target) {
        Ok(()) => Ok(()),
        Err(_) if target.is_file() => {
            fs::remove_file(&target).map_err(ServiceError::internal)?;
            fs::rename(staged, &target).map_err(ServiceError::internal)
        }
        Err(error) => Err(ServiceError::internal(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn model_file(root: &Path, header: &[u8]) -> PathBuf {
        let path = staging_dir(root).join("upload.gguf");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(&path).unwrap();
        file.write_all(header).unwrap();
        path
    }

    fn gguf(tensors: u64, metadata: u64) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&tensors.to_le_bytes());
        bytes.extend_from_slice(&metadata.to_le_bytes());
        bytes
    }

    #[test]
    fn accepts_only_complete_gguf_models() {
        let root = tempfile::tempdir().unwrap();
        assert!(!installed(root.path()));

        let bare = model_file(root.path(), b"GGUF\x03\0\0\0");
        assert!(install(root.path(), &bare).is_err());
        let empty = model_file(root.path(), &gguf(0, 0));
        assert!(install(root.path(), &empty).is_err());
        assert!(!installed(root.path()));

        let valid = model_file(root.path(), &gguf(320, 37));
        install(root.path(), &valid).unwrap();
        assert!(installed(root.path()));

        let invalid = model_file(root.path(), b"not a model");
        assert!(install(root.path(), &invalid).is_err());
        assert!(installed(root.path()));
    }
}
