use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
};

pub(crate) const UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\XiaozhuWordTTS";
pub(crate) const UNINSTALL_EXE: &str = "wordtts-uninstall.exe";

pub(crate) fn register_uninstaller(root: &Path) -> Result<()> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(UNINSTALL_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)
        .context("无法访问 Windows 卸载登记")?;
    let registered = PathBuf::from(key.get_value::<OsString, _>("InstallLocation")?);
    ensure!(
        fs::canonicalize(&registered)? == fs::canonicalize(root)?,
        "Windows 卸载登记中的目录已变化"
    );
    let path = registered.join("current").join(UNINSTALL_EXE);
    ensure!(path.is_file(), "安装目录缺少卸载程序");
    let mut command = OsString::from("\"");
    command.push(path);
    command.push("\" --uninstall");
    key.set_value("UninstallString", &command)
        .context("无法登记 WordTTS 卸载向导")
}
