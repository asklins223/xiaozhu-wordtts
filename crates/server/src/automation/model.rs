use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use wordtts_protocol::{MAX_AUTOMATION_MODEL_BYTES, VoiceRole};

use crate::error::ServiceError;
use crate::store::write_json;

const RANKER_REVISION: &str = "workflow-ranker-v1";
const NAMES_REVISION: &str = "english-name-gender-v1";
pub(super) const MODEL_REQUIRED: &str = "请在设置的「扩展资源」中导入离线建议模型";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    schema_version: u32,
    pub(super) ranker: Model,
    pub(super) names: NameModel,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Model {
    revision: String,
    bias: f64,
    weights: [f64; 5],
    pub(super) minimum: u8,
    pub(super) gap: u8,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NameModel {
    revision: String,
    male: BTreeSet<String>,
    female: BTreeSet<String>,
}

impl NameModel {
    pub(super) fn revision(&self) -> &str {
        &self.revision
    }

    pub(super) fn gender(&self, label: &str) -> Option<VoiceRole> {
        let name = label.split_whitespace().next()?.to_ascii_lowercase();
        if self.male.contains(&name) {
            Some(VoiceRole::Male)
        } else if self.female.contains(&name) {
            Some(VoiceRole::Female)
        } else {
            None
        }
    }
}

impl Model {
    pub(super) fn revision(&self) -> &str {
        &self.revision
    }

    pub(super) fn score(&self, features: [bool; 5]) -> u8 {
        let logit = features
            .into_iter()
            .zip(self.weights)
            .filter_map(|(present, weight)| present.then_some(weight))
            .sum::<f64>()
            + self.bias;
        (100.0 / (1.0 + (-logit).exp())).round() as u8
    }
}

fn path(root: &Path) -> PathBuf {
    root.join("automation-models")
        .join("offline-suggestions-v1.json")
}

pub(crate) fn installed(root: &Path) -> bool {
    load(root).is_ok()
}

pub(super) fn load(root: &Path) -> Result<Package> {
    let mut bytes = Vec::new();
    File::open(path(root))?
        .take(MAX_AUTOMATION_MODEL_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    validate(&bytes)
}

fn validate(bytes: &[u8]) -> Result<Package> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_AUTOMATION_MODEL_BYTES,
        "模型文件为空或超出大小限制"
    );
    let package: Package = serde_json::from_slice(bytes).context("无法读取离线建议模型格式")?;
    let Package {
        schema_version,
        ranker,
        names,
    } = &package;
    ensure!(
        *schema_version == 1
            && ranker.revision == RANKER_REVISION
            && names.revision == NAMES_REVISION,
        "离线建议模型版本不兼容"
    );
    ensure!(
        ranker
            .weights
            .iter()
            .chain([&ranker.bias])
            .all(|value| value.abs() <= 100.0)
            && (1..=100).contains(&ranker.minimum)
            && (1..=100).contains(&ranker.gap),
        "录入排序模型参数无效"
    );
    ensure!(
        !names.male.is_empty()
            && !names.female.is_empty()
            && names.male.is_disjoint(&names.female)
            && names.male.iter().chain(&names.female).all(|name| {
                !name.is_empty()
                    && name.len() <= 80
                    && name.trim() == name
                    && name.to_ascii_lowercase() == *name
            }),
        "姓名识别模型数据无效"
    );
    Ok(package)
}

pub(crate) fn import(root: &Path, data: &[u8]) -> Result<(), ServiceError> {
    let package = validate(data).map_err(|error| ServiceError::invalid(error.to_string()))?;
    let target = path(root);
    fs::create_dir_all(root.join("automation-models")).map_err(ServiceError::internal)?;
    write_json(&target, &package).map_err(ServiceError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_local_models_and_preserves_the_previous_import_on_error() -> Result<()> {
        let root = tempfile::tempdir()?;
        assert!(!installed(root.path()));
        let sample = serde_json::json!({
            "schema_version": 1,
            "ranker": {
                "revision": RANKER_REVISION, "bias": -2.0, "weights": [6.0, 6.0, 6.0, 1.0, 0.0],
                "minimum": 90, "gap": 15,
            },
            "names": {"revision": NAMES_REVISION, "male": ["tom"], "female": ["emma"]},
        });
        import(root.path(), &serde_json::to_vec(&sample)?)?;
        let package = load(root.path())?;
        assert!(package.ranker.score([false, true, false, false, false]) >= package.ranker.minimum);
        assert_eq!(package.names.gender("Emma"), Some(VoiceRole::Female));

        let mut invalid = sample;
        invalid["schema_version"] = 2.into();
        assert!(import(root.path(), &serde_json::to_vec(&invalid)?).is_err());
        assert!(installed(root.path()));
        Ok(())
    }
}
