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
            detail: "Jev-Style v2 校准版 GGUF · 角色音色和试卷录入建议".into(),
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
    let size = directory_size(&assets) + directory_size(&samples) + directory_size(&avatars);
    let count = count_files(&assets) + count_files(&samples) + count_files(&avatars);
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

fn count_files(path: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => 1 + count_files(&entry.path()),
            Ok(kind) if kind.is_file() => 1,
            _ => 0,
        })
        .sum()
}

fn directory_size(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => directory_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

pub fn install_asr(store: &Store) -> Result<()> {
    {
        let mut state = asr_state()
            .lock()
            .map_err(|_| anyhow::anyhow!("扩展状态锁失效"))?;
        if state.busy || model::installed(&store.root) {
            return Ok(());
        }
        state.busy = true;
        state.processed = 0;
        state.total = ASR_TOTAL;
        state.error = None;
    }
    let root = store.root.clone();
    thread::spawn(move || {
        let result = model::ensure_model(&root, |done, total| {
            if let Ok(mut state) = asr_state().lock() {
                state.processed = done;
                state.total = total;
            }
            Ok(())
        });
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
