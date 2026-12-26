//! 扩展资源：语音识别模型与浏览器自动化运行时的状态和按需下载。

use std::sync::{Mutex, OnceLock};
use std::thread;

use anyhow::Result;
use wordtts_protocol::{ExtensionItem, ExtensionsStatus};

use crate::audio_import::recognition::model;
use crate::browser;
use crate::store::Store;

#[derive(Clone, Debug, Default)]
struct AsrInstall {
    busy: bool,
    processed: u64,
    total: u64,
    error: Option<String>,
}

static ASR: OnceLock<Mutex<AsrInstall>> = OnceLock::new();

fn asr_state() -> &'static Mutex<AsrInstall> {
    ASR.get_or_init(|| Mutex::new(AsrInstall::default()))
}

const ASR_TOTAL: u64 = 239_233_841 + 315_894;
const ASR_DETAIL: &str = "来源 ModelScope · 下载后本机校验 SHA-256";

pub fn status(store: &Store) -> ExtensionsStatus {
    let install = asr_state()
        .lock()
        .map(|state| state.clone())
        .unwrap_or_default();
    let installed = model::installed(&store.root);
    let detail = match (&install.error, install.busy, installed) {
        (Some(error), _, _) => format!("{ASR_DETAIL} · 上次下载失败：{error}"),
        (None, true, _) => format!("{ASR_DETAIL} · 正在下载…"),
        (None, false, true) => format!(
            "{ASR_DETAIL} · 已安装到 {}",
            model::directory(&store.root).display()
        ),
        _ => ASR_DETAIL.to_owned(),
    };
    let asr = ExtensionItem {
        installed,
        busy: install.busy,
        processed: install.processed,
        total: if install.total == 0 {
            ASR_TOTAL
        } else {
            install.total
        },
        detail,
        error: install.error,
    };
    let browser = match browser::located_executable() {
        Ok(path) => ExtensionItem {
            installed: true,
            detail: format!("使用本机浏览器：{}", path.display()),
            ..Default::default()
        },
        Err(_) => ExtensionItem {
            installed: false,
            detail: "未找到 Chrome、Edge 或 Chromium；安装后即可用于系统录入与讯飞配音".into(),
            ..Default::default()
        },
    };
    let voice_cache = voice_cache_status(store);
    ExtensionsStatus {
        asr,
        automation_model: ExtensionItem {
            installed: crate::automation::model::installed(
                &store.root,
                crate::automation::model::Slot::Decision,
            ),
            detail: "WordTTS 判定契约 GGUF · 角色音色和试卷录入建议".into(),
            ..Default::default()
        },
        translation_model: ExtensionItem {
            installed: crate::automation::model::installed(
                &store.root,
                crate::automation::model::Slot::Translation,
            ),
            detail: "WordTTS 课名 GGUF · 乐学没有对应课名时生成译稿".into(),
            ..Default::default()
        },
        browser,
        voice_cache,
    }
}

fn voice_cache_status(store: &Store) -> ExtensionItem {
    let root = &store.root;
    let catalog = root.join("xunfei-voices.json");
    let assets = root.join("xunfei-assets");
    let samples = root.join("desktop-cache/voice-samples");
    let avatars = root.join("desktop-cache/voice-avatars");
    let voices = crate::speech::voices(root).len();
    let (count, size) = [&assets, &samples, &avatars]
        .into_iter()
        .map(|path| directory_stats(path))
        .fold((0usize, 0u64), |(c, s), (dc, ds)| (c + dc, s + ds));
    ExtensionItem {
        installed: catalog.is_file() || count > 0,
        detail: if voices == 0 {
            "还没有音色缓存；首次同步目录后会保存到本机".into()
        } else {
            format!(
                "{voices} 个音色 · {count} 个头像/样音文件 · {:.1} MB",
                size as f64 / 1_048_576.0
            )
        },
        ..Default::default()
    }
}

pub fn clear_voice_cache(store: &Store) -> Result<()> {
    for path in [
        store.root.join("xunfei-assets"),
        store.root.join("desktop-cache/voice-samples"),
        store.root.join("desktop-cache/voice-avatars"),
    ] {
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(
                    anyhow::anyhow!(error).context(format!("无法清理缓存目录 {}", path.display()))
                );
            }
        }
    }
    Ok(())
}

fn directory_stats(path: &std::path::Path) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => directory_stats(&entry.path()),
            Ok(kind) if kind.is_file() => (1, entry.metadata().map(|meta| meta.len()).unwrap_or(0)),
            _ => (0, 0),
        })
        .fold((0, 0), |(c, s), (dc, ds)| (c + dc, s + ds))
}

pub fn install_asr(store: &Store) -> Result<()> {
    if model::installed(&store.root) {
        if let Ok(mut state) = asr_state().lock()
            && !state.busy
        {
            state.error = None;
            state.processed = ASR_TOTAL;
            state.total = ASR_TOTAL;
        }
        return Ok(());
    }
    {
        let mut state = asr_state()
            .lock()
            .map_err(|_| anyhow::anyhow!("扩展状态锁失效"))?;
        if state.busy {
            return Ok(());
        }
        state.busy = true;
        state.processed = 0;
        state.total = ASR_TOTAL;
        state.error = None;
    }
    let root = store.root.clone();
    thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            model::ensure_model(&root, |done, total| {
                if let Ok(mut state) = asr_state().lock() {
                    state.processed = done;
                    state.total = total;
                }
                Ok(())
            })
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("下载语音识别模型意外中断")));
        if let Ok(mut state) = asr_state().lock() {
            state.busy = false;
            match result {
                Ok(_) => {
                    state.processed = ASR_TOTAL;
                    state.total = ASR_TOTAL;
                }
                Err(error) => {
                    eprintln!("下载语音识别模型失败：{error:#}");
                    state.error = Some("无法下载或校验模型，请重试。".into());
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_stats_counts_only_files_and_sums_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.path().join("root.bin"), b"1234").unwrap();
        std::fs::write(nested.join("leaf.bin"), b"56789").unwrap();
        assert_eq!(directory_stats(dir.path()), (2, 9));
    }
}
