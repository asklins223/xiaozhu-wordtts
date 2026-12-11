//! 本机模型的导入与状态。判定和课名翻译使用各自的 GGUF 文件。

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use tempfile::TempPath;
use wordtts_protocol::MAX_AUTOMATION_MODEL_BYTES;

use crate::error::ServiceError;

pub(crate) use wordtts_protocol::AutomationModelKind as Slot;

const MODEL_DIR: &str = "automation-models";
const GGUF_HEADER_BYTES: usize = 24;
const METADATA_LOOKAHEAD: u64 = 64 * 1024;
const DECISION_NAME: &str = "JevStyle-v2";

pub(super) const MODEL_REQUIRED: &str = "请在设置的「扩展资源」中导入本机判定模型";
pub(super) const TRANSLATION_REQUIRED: &str = "请在设置的「扩展资源」中导入课名翻译模型";

pub(crate) fn path(root: &Path, slot: Slot) -> PathBuf {
    let file = match slot {
        Slot::Decision => "decision-model.gguf",
        Slot::Translation => "wordtts-model.gguf",
    };
    root.join(MODEL_DIR).join(file)
}

pub(super) fn model_id(slot: Slot) -> &'static str {
    match slot {
        Slot::Decision => "jev-style-2b",
        Slot::Translation => "wordtts-2b",
    }
}

pub(crate) fn staging_dir(root: &Path) -> PathBuf {
    root.join(MODEL_DIR)
}

pub(crate) fn installed(root: &Path, slot: Slot) -> bool {
    validate(&path(root, slot), slot).is_ok()
}

fn validate(path: &Path, slot: Slot) -> Result<(), ServiceError> {
    let name =
        model_name(path).ok_or_else(|| ServiceError::invalid("请选择有效的 GGUF 模型文件"))?;
    match slot {
        Slot::Decision if name != DECISION_NAME => Err(ServiceError::invalid(
            "本机判定模型请选择 Jev-Style v2 校准版 GGUF（Q4_K_M 或 Q8_0）",
        )),
        Slot::Translation if name == DECISION_NAME => Err(ServiceError::invalid(
            "这是 Jev-Style 判定模型，请导入到「本机判定模型」",
        )),
        _ => Ok(()),
    }
}

pub(crate) fn install(root: &Path, slot: Slot, staged: TempPath) -> Result<(), ServiceError> {
    validate(&staged, slot)?;
    let _guard = super::local_model::exclusive()?;
    // 临时文件在同一目录，单次替换。替换失败时保留已安装的模型。
    staged
        .persist(path(root, slot))
        .map_err(ServiceError::internal)
}

fn model_name(path: &Path) -> Option<String> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file()
        || !(GGUF_HEADER_BYTES as u64 + 1..=MAX_AUTOMATION_MODEL_BYTES as u64)
            .contains(&metadata.len())
    {
        return None;
    }
    // 模型标识位于元数据前部。只读取这一小段，避免扩展资源刷新时扫描权重。
    let mut input = BufReader::new(File::open(path).ok()?).take(METADATA_LOOKAHEAD);
    let magic = read_bytes::<4>(&mut input)?;
    let version = u32::from_le_bytes(read_bytes(&mut input)?);
    let tensors = u64::from_le_bytes(read_bytes(&mut input)?);
    let fields = u64::from_le_bytes(read_bytes(&mut input)?);
    if &magic != b"GGUF" || !(2..=3).contains(&version) || tensors == 0 || fields == 0 {
        return None;
    }
    for _ in 0..fields {
        let key = read_string(&mut input)?;
        let kind = u32::from_le_bytes(read_bytes(&mut input)?);
        if key == "general.name" {
            if kind != 8 {
                return None;
            }
            let name = read_string(&mut input)?;
            let consumed = METADATA_LOOKAHEAD - input.limit();
            return (!name.is_empty() && metadata.len() > consumed).then_some(name);
        }
        if kind == 9 {
            let element = u32::from_le_bytes(read_bytes(&mut input)?);
            let length = u64::from_le_bytes(read_bytes(&mut input)?);
            if element == 8 {
                for _ in 0..length {
                    skip(&mut input, element, 1)?;
                }
            } else {
                skip(&mut input, element, length)?;
            }
        } else {
            skip(&mut input, kind, 1)?;
        }
    }
    None
}

fn read_bytes<const N: usize>(input: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn read_string(input: &mut impl Read) -> Option<String> {
    let length = u64::from_le_bytes(read_bytes(input)?);
    if length > 1024 {
        return None;
    }
    let mut bytes = vec![0; length as usize];
    input.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

fn skip(input: &mut impl Read, kind: u32, count: u64) -> Option<()> {
    let width: u64 = match kind {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        8 => u64::from_le_bytes(read_bytes(input)?),
        10..=12 => 8,
        _ => return None,
    };
    let length = width.checked_mul(count)?;
    (io::copy(&mut input.take(length), &mut io::sink()).ok()? == length).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn stage(root: &Path, bytes: &[u8]) -> TempPath {
        let directory = staging_dir(root);
        std::fs::create_dir_all(&directory).unwrap();
        let mut staged = tempfile::NamedTempFile::new_in(directory).unwrap();
        staged.write_all(bytes).unwrap();
        staged.into_temp_path()
    }

    fn gguf(name: &str, byte: u8) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&12_u64.to_le_bytes());
        bytes.extend_from_slice(b"general.name");
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&(name.len() as u64).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(byte);
        bytes
    }

    #[test]
    fn import_rejects_swapped_formats_and_preserves_an_installed_model() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let decision = gguf(DECISION_NAME, 1);
        let translation = gguf("WordTTS translation", 2);
        let decision_slot = Slot::Decision;
        let translation_slot = Slot::Translation;

        assert!(
            install(
                root,
                decision_slot,
                stage(root, &decision[..GGUF_HEADER_BYTES])
            )
            .is_err()
        );
        install(root, decision_slot, stage(root, &decision)).unwrap();
        assert!(installed(root, decision_slot));
        assert!(!installed(root, translation_slot));

        assert!(install(root, translation_slot, stage(root, &decision)).is_err());
        assert!(install(root, decision_slot, stage(root, &translation)).is_err());
        assert_eq!(std::fs::read(path(root, decision_slot)).unwrap(), decision);
        assert!(!installed(root, translation_slot));

        install(root, translation_slot, stage(root, &translation)).unwrap();
        assert!(installed(root, translation_slot));
        let replacement = gguf(DECISION_NAME, 3);
        install(root, decision_slot, stage(root, &replacement)).unwrap();
        assert_eq!(
            std::fs::read(path(root, decision_slot)).unwrap(),
            replacement
        );
        assert_eq!(
            std::fs::read(path(root, translation_slot)).unwrap(),
            translation
        );
    }
}
