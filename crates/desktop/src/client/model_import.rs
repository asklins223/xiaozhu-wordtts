use std::fs::File;
use std::io::{self, Read, Take};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};
use ureq::http::header;
use wordtts_protocol::{AutomationModelKind, ExtensionsStatus, MAX_AUTOMATION_MODEL_BYTES};

use super::{Client, read_json};

#[derive(Default)]
pub(crate) struct ModelImportProgress {
    total: AtomicU64,
    read: AtomicU64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ModelTransfer {
    OpeningFile,
    Sending { read: u64, total: u64 },
    AwaitingValidation,
}

impl ModelImportProgress {
    pub(crate) fn phase(&self) -> ModelTransfer {
        let total = self.total.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Relaxed);
        if total == 0 {
            ModelTransfer::OpeningFile
        } else if read < total {
            ModelTransfer::Sending { read, total }
        } else {
            ModelTransfer::AwaitingValidation
        }
    }
}

struct ModelFile<'a> {
    file: Take<File>,
    progress: &'a ModelImportProgress,
}

impl Read for ModelFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buffer)?;
        if read == 0 && !buffer.is_empty() && self.file.limit() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "模型文件在导入期间被截断",
            ));
        }
        self.progress.read.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

impl Client {
    pub(crate) fn import_automation_model(
        &self,
        path: &Path,
        kind: AutomationModelKind,
        progress: &ModelImportProgress,
    ) -> Result<ExtensionsStatus> {
        let file = File::open(path).context("无法打开模型文件，请重新选择")?;
        let metadata = file.metadata().context("无法读取模型文件，请重新选择")?;
        let size = metadata.len();
        ensure!(metadata.is_file() && size > 0, "请选择非空的 GGUF 模型文件");
        ensure!(
            size <= MAX_AUTOMATION_MODEL_BYTES as u64,
            "模型文件超过 3 GiB，请重新选择"
        );
        progress.total.store(size, Ordering::Relaxed);
        let mut body = ModelFile {
            file: file.take(size),
            progress,
        };
        let (url, authorization) = self.target(&format!(
            "/extensions/automation-model/import/{}",
            kind.path_segment()
        ));
        let response = self
            .agent
            .post(url)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(900)))
            .build()
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, size.to_string())
            .send(ureq::SendBody::from_reader(&mut body))
            .context("模型传输中断，请检查文件后重试")?;
        read_json(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn counts_model_bytes_and_waits_for_validation_after_sending() -> Result<()> {
        let progress = ModelImportProgress::default();
        assert!(progress.phase() == ModelTransfer::OpeningFile);

        let mut staged = tempfile::NamedTempFile::new()?;
        staged.write_all(b"test model")?;
        let size = staged.as_file().metadata()?.len();
        progress.total.store(size, Ordering::Relaxed);
        let mut body = ModelFile {
            file: staged.reopen()?.take(size),
            progress: &progress,
        };
        let mut prefix = [0; 4];
        body.read_exact(&mut prefix)?;
        assert_eq!(&prefix, b"test");
        assert!(
            progress.phase()
                == ModelTransfer::Sending {
                    read: 4,
                    total: size
                }
        );

        let mut tail = Vec::new();
        body.read_to_end(&mut tail)?;
        assert_eq!(&tail, b" model");
        assert!(progress.phase() == ModelTransfer::AwaitingValidation);
        Ok(())
    }
}
