pub(crate) mod config_clipboard;
mod extensions;
mod history;
pub(crate) mod workflow;

use std::path::PathBuf;
use std::time::Instant;

#[cfg(target_os = "macos")]
use gpui::Window;
use wordtts_protocol::JobProgress;

pub(crate) use extensions::{
    ExtensionRequest, ExtensionSettings, ModelImportOutcome, ModelImportStep,
};
pub(crate) use history::{HistoryChoice, HistoryView};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum NoticeKind {
    Busy,
    Success,
}

pub(crate) struct Notice {
    pub(crate) text: String,
    pub(crate) kind: NoticeKind,
    pub(crate) since: Instant,
}

pub(crate) fn saved_notice(action: &str, path: &std::path::Path) -> Notice {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Notice {
        text: format!("{action}：{name}"),
        kind: NoticeKind::Success,
        since: Instant::now(),
    }
}

pub(crate) fn download_directory() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn safe_filename(value: &str, limit: usize) -> String {
    let name: String = value
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '"' | '*' | '?' | '<' | '>' | '|') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .take(limit)
        .collect();
    if name.trim().is_empty() {
        "WordTTS".into()
    } else {
        name
    }
}

pub(crate) fn fraction(progress: &JobProgress) -> f32 {
    let done = progress.processed.max(progress.generated as f64);
    if progress.total == 0 {
        0.
    } else {
        (done / progress.total as f64).clamp(0., 1.) as f32
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn configure_macos_window(window: &Window) {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::AppKit(handle) = handle.as_raw()
    {
        // The startup flow restores the latest task itself. AppKit window
        // restoration can reenter GPUI's key-window callback during launch.
        unsafe {
            let view = handle.ns_view.cast::<AnyObject>().as_ref();
            let native: *mut AnyObject = msg_send![view, window];
            if let Some(native) = native.as_ref() {
                let _: () = msg_send![native, setRestorable: Bool::NO];
            }
        }
    }
    // GPUI queues the native activation on the main dispatcher after launch.
    window.activate_window();
}
