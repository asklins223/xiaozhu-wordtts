//! 本机模型的导入与状态。判定和课名翻译使用各自的 GGUF 文件。

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tempfile::TempPath;
use wordtts_protocol::MAX_AUTOMATION_MODEL_BYTES;

use crate::error::ServiceError;
use crate::store::{FileRevision, Store, file_revision};

use super::decision_readout::CONTRACT;

pub(crate) use wordtts_protocol::AutomationModelKind as Slot;

const MODEL_DIR: &str = "automation-models";
const GGUF_HEADER_BYTES: usize = 24;
const METADATA_LOOKAHEAD: u64 = 128 * 1024 * 1024;
const CONTRACT_KEY: &str = "wordtts.decision_contract";

pub(super) const MODEL_REQUIRED: &str = "请在设置的「扩展资源」中导入本机判定模型";
pub(super) const TRANSLATION_REQUIRED: &str = "请在设置的「扩展资源」中导入课名翻译模型";

pub(crate) fn path(root: &Path, slot: Slot) -> PathBuf {
    let file = match slot {
        Slot::Decision => "decision-model.gguf",
        Slot::Translation => "wordtts-model.gguf",
    };
    root.join(MODEL_DIR).join(file)
}

pub(crate) fn staging_dir(root: &Path) -> PathBuf {
    root.join(MODEL_DIR)
}

pub(crate) fn installed(root: &Path, slot: Slot) -> bool {
    validate(&path(root, slot), slot).is_ok()
}

pub(super) fn validate(path: &Path, slot: Slot) -> Result<(), ServiceError> {
    let metadata =
        model_metadata(path).ok_or_else(|| ServiceError::invalid("请选择完整的 GGUF 模型文件"))?;
    match slot {
        Slot::Decision if metadata.contract.as_deref() != Some(CONTRACT) => {
            Err(ServiceError::invalid(format!(
                "本机判定模型需要按 {CONTRACT} 契约训练和评测的 GGUF"
            )))
        }
        Slot::Translation if metadata.contract.is_some() || metadata.name == "JevStyle-v2" => Err(
            ServiceError::invalid("这是判定模型，请导入到「本机判定模型」"),
        ),
        Slot::Translation if !metadata.has_chat_template => {
            Err(ServiceError::invalid("课名翻译模型需要带聊天模板的 GGUF"))
        }
        _ => Ok(()),
    }
}

pub(crate) fn install(root: &Path, slot: Slot, staged: TempPath) -> Result<(), ServiceError> {
    install_checked(root, slot, staged, |file| {
        super::local_model::self_test(root, slot, file)
    })
}

fn install_checked(
    root: &Path,
    slot: Slot,
    staged: TempPath,
    check: impl FnOnce(&Path) -> Result<(), ServiceError>,
) -> Result<(), ServiceError> {
    validate(&staged, slot)?;
    check(&staged)?;
    let _guard = super::local_model::exclusive()?;
    let target = path(root, slot);
    if installed(root, slot) {
        let dir = tempfile::tempdir_in(staging_dir(root)).map_err(ServiceError::internal)?;
        let previous = dir.path().join("previous.gguf");
        if std::fs::hard_link(&target, &previous).is_err() {
            std::fs::copy(&target, &previous).map_err(ServiceError::internal)?;
        }
        std::fs::rename(previous, target.with_extension("previous.gguf"))
            .map_err(ServiceError::internal)?;
    }
    staged.persist(target).map_err(ServiceError::internal)
}

#[derive(Clone)]
pub(super) struct Identity {
    pub(super) revision: FileRevision,
    pub(super) sha256: String,
}

#[derive(Default)]
pub(crate) struct Identities(Mutex<[Option<Identity>; 2]>);

pub(super) fn identity(store: &Store, slot: Slot) -> Result<Identity, ServiceError> {
    let path = path(&store.root, slot);
    let read_revision =
        || file_revision(&path).ok_or_else(|| ServiceError::conflict("本机模型文件已变更，请重试"));
    let revision = read_revision()?;
    let mut entries = store.model_identities.0.lock().unwrap();
    let entry = &mut entries[match slot {
        Slot::Decision => 0,
        Slot::Translation => 1,
    }];
    if let Some(identity) = entry.as_ref().filter(|entry| entry.revision == revision) {
        return Ok(identity.clone());
    }
    let sha256 = crate::speech::sha256_file(&path).map_err(ServiceError::internal)?;
    if read_revision()? != revision {
        return Err(ServiceError::conflict("本机模型文件已变更，请重试"));
    }
    let identity = Identity { revision, sha256 };
    *entry = Some(identity.clone());
    Ok(identity)
}

#[derive(Default)]
struct Metadata {
    name: String,
    architecture: String,
    contract: Option<String>,
    has_chat_template: bool,
}

fn model_metadata(path: &Path) -> Option<Metadata> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file()
        || !(GGUF_HEADER_BYTES as u64 + 1..=MAX_AUTOMATION_MODEL_BYTES as u64)
            .contains(&metadata.len())
    {
        return None;
    }
    // 聊天模板可能位于 GGUF 词表之后。只读取元数据和张量目录。
    let limit = METADATA_LOOKAHEAD.min(metadata.len());
    let mut input = BufReader::new(File::open(path).ok()?).take(limit);
    let magic = read_bytes::<4>(&mut input)?;
    let version = u32::from_le_bytes(read_bytes(&mut input)?);
    let tensors = u64::from_le_bytes(read_bytes(&mut input)?);
    let fields = u64::from_le_bytes(read_bytes(&mut input)?);
    if &magic != b"GGUF" || !(2..=3).contains(&version) || tensors == 0 || fields == 0 {
        return None;
    }
    let mut result = Metadata::default();
    let mut alignment = 32_u64;
    for _ in 0..fields {
        let key = read_string(&mut input, 1024)?;
        let kind = u32::from_le_bytes(read_bytes(&mut input)?);
        match (key.as_str(), kind) {
            ("general.name", 8) => result.name = read_string(&mut input, 1024)?,
            ("general.architecture", 8) => result.architecture = read_string(&mut input, 1024)?,
            ("general.type", 8) => {
                if read_string(&mut input, 1024)? != "model" {
                    return None;
                }
            }
            (CONTRACT_KEY, 8) if result.contract.is_none() => {
                result.contract = Some(read_string(&mut input, 1024)?);
            }
            (CONTRACT_KEY, _) => return None,
            ("tokenizer.chat_template", 8) => {
                result.has_chat_template = !read_string(&mut input, 65_536)?.trim().is_empty();
            }
            ("general.alignment", 4) => {
                alignment = u64::from(u32::from_le_bytes(read_bytes(&mut input)?));
            }
            (_, 9) => {
                let element = u32::from_le_bytes(read_bytes(&mut input)?);
                let length = u64::from_le_bytes(read_bytes(&mut input)?);
                if element == 8 {
                    for _ in 0..length {
                        skip(&mut input, element, 1)?;
                    }
                } else {
                    skip(&mut input, element, length)?;
                }
            }
            _ => skip(&mut input, kind, 1)?,
        }
    }
    if result.name.trim().is_empty()
        || result.architecture.trim().is_empty()
        || !alignment.is_power_of_two()
    {
        return None;
    }
    let mut ranges = Vec::new();
    for _ in 0..tensors {
        skip(&mut input, 8, 1)?;
        let dims = u32::from_le_bytes(read_bytes(&mut input)?);
        if !(1..=4).contains(&dims) {
            return None;
        }
        let width = u64::from_le_bytes(read_bytes(&mut input)?);
        let mut rows = 1u64;
        for _ in 1..dims {
            rows = rows.checked_mul(u64::from_le_bytes(read_bytes(&mut input)?))?;
        }
        // 每行单独量化，不能用总元素数整除来判断张量是否完整。
        let (block, bytes) = match u32::from_le_bytes(read_bytes(&mut input)?) {
            0 | 26 => (1, 4),
            1 | 25 | 30 => (1, 2),
            24 => (1, 1),
            27 | 28 => (1, 8),
            2 => (32, 18),
            3 => (32, 20),
            6 => (32, 22),
            7 => (32, 24),
            8 => (32, 34),
            9 => (32, 40),
            10 => (256, 84),
            11 => (256, 110),
            12 => (256, 144),
            13 => (256, 176),
            14 => (256, 210),
            15 => (256, 292),
            16 => (256, 66),
            17 => (256, 74),
            18 => (256, 98),
            19 => (256, 50),
            20 => (32, 18),
            21 => (256, 110),
            22 => (256, 82),
            23 => (256, 136),
            29 => (256, 56),
            // 新量化格式交由同一次安装的运行时加载与试推理验证。
            _ => (1, 0),
        };
        if width == 0 || rows == 0 || width % block != 0 {
            return None;
        }
        let size = (width / block)
            .checked_mul(rows)?
            .checked_mul(bytes)?
            .max(1);
        let offset = u64::from_le_bytes(read_bytes(&mut input)?);
        if offset % alignment != 0 {
            return None;
        }
        ranges.push((offset, offset.checked_add(size)?));
    }
    let start = (limit - input.limit()).checked_next_multiple_of(alignment)?;
    ranges.sort_unstable();
    let mut last = 0;
    for (offset, end) in ranges {
        if offset < last || start.checked_add(end)? > metadata.len() {
            return None;
        }
        last = end;
    }
    Some(result)
}

fn read_bytes<const N: usize>(input: &mut impl Read) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn read_string(input: &mut impl Read, max_bytes: u64) -> Option<String> {
    let length = u64::from_le_bytes(read_bytes(input)?);
    if length > max_bytes {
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

    fn install(root: &Path, slot: Slot, staged: TempPath) -> Result<(), ServiceError> {
        install_checked(root, slot, staged, |_| Ok(()))
    }

    fn gguf(field: (&str, &str), byte: u8) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&3_u64.to_le_bytes());
        for (key, value) in [
            ("general.name", "Jev fixture"),
            ("general.architecture", "qwen35"),
            field,
        ] {
            bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(&8_u32.to_le_bytes());
            bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.push(b'w');
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.resize(bytes.len().next_multiple_of(32), 0);
        bytes.extend_from_slice(&[byte; 4]);
        bytes
    }

    #[test]
    fn import_rejects_swapped_formats_and_preserves_an_installed_model() {
        let _serial = super::super::local_model::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let decision = gguf((CONTRACT_KEY, CONTRACT), 1);
        let wrong_contract = gguf((CONTRACT_KEY, "wordtts-decision-other"), 1);
        let translation = gguf(("tokenizer.chat_template", "{{ messages }}"), 2);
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
        assert!(install(root, decision_slot, stage(root, &wrong_contract)).is_err());
        assert!(install(root, decision_slot, stage(root, &translation)).is_err());
        assert_eq!(std::fs::read(path(root, decision_slot)).unwrap(), decision);
        assert!(!installed(root, translation_slot));

        install(root, translation_slot, stage(root, &translation)).unwrap();
        assert!(installed(root, translation_slot));
        let replacement = gguf((CONTRACT_KEY, CONTRACT), 3);
        assert!(
            install(
                root,
                decision_slot,
                stage(root, &replacement[..replacement.len() - 1])
            )
            .is_err()
        );
        assert!(
            install_checked(root, decision_slot, stage(root, &replacement), |_| Err(
                ServiceError::conflict("运行时失败")
            ))
            .is_err()
        );
        assert_eq!(std::fs::read(path(root, decision_slot)).unwrap(), decision);
        install(root, decision_slot, stage(root, &replacement)).unwrap();
        assert_eq!(
            std::fs::read(path(root, decision_slot).with_extension("previous.gguf")).unwrap(),
            decision
        );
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
