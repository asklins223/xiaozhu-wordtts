use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSError, NSString, NSURL};

use super::lifecycle::BrowserProcess;

pub(super) fn launch(command: &Command) -> Result<BrowserProcess> {
    autoreleasepool(|_| {
        let bundle = Path::new(command.get_program())
            .ancestors()
            .find(|ancestor| ancestor.extension().is_some_and(|ext| ext == "app"))
            .context("可见浏览器需要安装为 macOS 应用")?;
        let path = bundle.to_str().context("浏览器应用路径无效")?;
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
        let arguments = command
            .get_args()
            .map(|argument| {
                argument
                    .to_str()
                    .map(NSString::from_str)
                    .context("浏览器启动参数无效")
            })
            .collect::<Result<Vec<_>>>()?;
        let config = NSWorkspaceOpenConfiguration::configuration();
        config.setArguments(&NSArray::from_retained_slice(&arguments));
        config.setCreatesNewApplicationInstance(true);
        config.setAllowsRunningApplicationSubstitution(false);
        config.setAddsToRecentItems(false);
        config.setActivates(false);

        let (sender, receiver) = mpsc::channel();
        let completion =
            RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
                // LaunchServices retains both objects for the duration of this callback.
                let result = if let Some(app) = unsafe { Retained::retain(app) } {
                    BrowserProcess::from_application(app).context("浏览器未返回有效进程")
                } else {
                    let description = unsafe { error.as_ref() }
                        .map(|error| error.localizedDescription().to_string())
                        .unwrap_or_default();
                    Err(anyhow!("无法启动浏览器 {description}"))
                };
                // If the caller has already timed out, dropping the returned process closes it.
                let _ = sender.send(result);
            });
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
            &url,
            &config,
            Some(&completion),
        );
        receiver
            .recv_timeout(Duration::from_secs(15))
            .context("等待浏览器启动超时")?
    })
}
