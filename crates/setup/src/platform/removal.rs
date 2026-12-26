use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

use super::{APP_EXE, CREATE_NO_WINDOW, SetupLock, installed_version};
use crate::removal::RemovalTarget;
use crate::windows_installation::{UNINSTALL_EXE, UNINSTALL_KEY};

pub(crate) fn stage_removal() -> Result<()> {
    let (root, _) = installed_version()?.context("找不到已安装的 WordTTS")?;
    let source = std::env::current_exe()?;
    ensure!(
        fs::canonicalize(&source)? == fs::canonicalize(root.join("current").join(UNINSTALL_EXE))?,
        "请从 Windows 设置打开卸载向导"
    );
    // Velopack stops processes inside the install directory during removal.
    let stage = tempfile::Builder::new()
        .prefix("wordtts-uninstall-")
        .tempdir()
        .context("无法创建卸载临时目录")?;
    let executable = stage.path().join(UNINSTALL_EXE);
    fs::copy(source, &executable).context("无法复制卸载程序")?;
    let child = Command::new(&executable)
        .arg("--uninstall-ui")
        .env("WORDTTS_REMOVAL_ROOT", root)
        .current_dir(stage.path())
        .spawn()
        .context("无法打开 WordTTS 卸载向导")?;
    let _ = stage.keep();
    if let Some(system) = std::env::var_os("SystemRoot") {
        let system = PathBuf::from(system).join("System32");
        let _ = Command::new(system.join("WindowsPowerShell/v1.0/powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", CLEANUP_STAGE])
            .env("WORDTTS_REMOVAL_EXECUTABLE", executable)
            .env("WORDTTS_REMOVAL_PID", child.id().to_string())
            .current_dir(&system)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    Ok(())
}

const CLEANUP_STAGE: &str = r#"
$exe = $env:WORDTTS_REMOVAL_EXECUTABLE
Wait-Process -Id ([int]$env:WORDTTS_REMOVAL_PID) -ErrorAction SilentlyContinue
[IO.File]::Delete($exe)
[IO.Directory]::Delete([IO.Path]::GetDirectoryName($exe))
"#;

pub(crate) fn load_removal() -> Result<RemovalTarget> {
    let expected = std::env::var_os("WORDTTS_REMOVAL_ROOT").context("找不到待卸载的安装目录")?;
    let (root, version) = installed_version()?.context("找不到已安装的 WordTTS")?;
    ensure!(
        root.as_os_str() == expected,
        "安装目录已变化，请从 Windows 设置重新打开卸载向导"
    );
    Ok(RemovalTarget {
        root,
        version: version.to_string(),
    })
}

pub(crate) fn remove(target: &RemovalTarget) -> Result<()> {
    let _operation = SetupLock::acquire()?;
    let current = load_removal()?;
    ensure!(
        current == *target,
        "安装信息已变化，请从 Windows 设置重新打开卸载向导"
    );
    if let Some(data) = std::env::var_os("WORDTTS_DATA_DIR").filter(|path| !path.is_empty())
        && let Ok(data) = fs::canonicalize(data)
        && data.starts_with(fs::canonicalize(&target.root)?)
    {
        bail!("文稿数据目录位于安装目录内，请先移出该文件夹再卸载");
    }

    let packages = target.root.join("packages");
    fs::create_dir_all(&packages)?;
    // Probe the updater's lock to ensure no updater is running, then release the handle
    // before invoking Update.exe so Windows does not block deleting packages/ and <root>.
    let update = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_DELETE.0)
        .open(packages.join(".velopack_lock"))
        .context("无法锁定安装目录，请关闭更新程序后重试")?;
    drop(update);

    let exit = Command::new(target.root.join("Update.exe"))
        .args(["--uninstall", "--silent"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .context("无法启动卸载组件")?;
    ensure!(exit.success(), "卸载未完成（{exit}）");
    for path in [
        APP_EXE,
        "current/wordtts-desktop.exe",
        "current/wordtts-server.exe",
    ] {
        ensure!(
            !target.root.join(path).try_exists()?,
            "程序文件 {path} 仍留在安装目录，请关闭 WordTTS 后重试"
        );
    }
    match RegKey::predef(HKEY_CURRENT_USER).open_subkey(UNINSTALL_KEY) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("无法核对 Windows 卸载登记"),
        Ok(_) => bail!("Windows 卸载登记未移除"),
    }
}
