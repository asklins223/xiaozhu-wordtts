use std::fs;
use std::io::{self, ErrorKind};
use std::os::windows::{ffi::OsStringExt, fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
        },
        Threading::CreateMutexW,
    },
    UI::Shell::{
        FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT,
        SHGetKnownFolderPath, SLGP_RAWPATH, ShellLink,
    },
};
use windows::core::{GUID, HSTRING, Interface, w};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};
use xz2::read::XzDecoder;

use crate::InstallOptions;
use crate::windows_installation::{UNINSTALL_KEY, register_uninstaller};

mod removal;
pub(super) use removal::{load_removal, remove, stage_removal};

pub(super) const INSTALL_FOLDER: &str = "XiaozhuWordTTS";
const SHORTCUT_NAME: &str = "小猪 WordTTS.lnk";
const APP_EXE: &str = "wordtts-desktop.exe";
const REPARSE_POINT: u32 = 0x400;
const CREATE_NO_WINDOW: u32 = 0x08000000;
const PAYLOAD: &[u8] = include_bytes!(env!("WORDTTS_SETUP_PAYLOAD_PATH"));

pub(super) fn load() -> Result<InstallOptions> {
    let installed = installed_version()?;
    let (destination, existing) = match installed {
        Some((path, version)) => {
            ensure!(
                version <= package_version()?,
                "已安装较新版本 {version}，请使用应用内更新"
            );
            (path, true)
        }
        None => (
            known_folder(&FOLDERID_LocalAppData)?.join(INSTALL_FOLDER),
            false,
        ),
    };
    let desktop = !existing || shortcut_exists(&destination, &FOLDERID_Desktop)?;
    let start_menu = !existing || shortcut_exists(&destination, &FOLDERID_Programs)?;
    Ok(InstallOptions {
        destination,
        existing,
        desktop,
        start_menu,
    })
}

fn package_version() -> Result<Version> {
    Ok(Version::parse(env!("CARGO_PKG_VERSION"))?)
}

fn installed_version() -> Result<Option<(PathBuf, Version)>> {
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(UNINSTALL_KEY) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("无法读取现有安装信息"),
    };
    let path = PathBuf::from(key.get_value::<std::ffi::OsString, _>("InstallLocation")?);
    ensure!(path.is_absolute(), "现有安装目录无效");
    // Velopack can leave its registry entry after a failed or interrupted uninstall.
    if !path.join("Update.exe").is_file() {
        return Ok(None);
    }
    let xml = fs::read_to_string(path.join("current").join("sq.version"))
        .context("无法读取现有安装版本")?;
    let manifest = roxmltree::Document::parse(&xml)?;
    let value = |name| {
        manifest
            .descendants()
            .find(|node| node.has_tag_name(name))
            .and_then(|node| node.text())
    };
    ensure!(value("id") == Some(INSTALL_FOLDER), "现有安装目录无效");
    let version = Version::parse(value("version").context("现有安装版本无效")?)?;
    Ok(Some((path, version)))
}

pub(super) fn validate_destination(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.parent().is_some(),
        "请选择应用安装目录"
    );
    if let Some((installed, _)) = installed_version()? {
        ensure!(installed == path, "已存在安装，请使用原安装目录");
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir() && metadata.file_attributes() & REPARSE_POINT == 0,
                "安装位置必须是普通文件夹"
            );
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "安装目录已有其他文件，请选择空目录"
            );
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("无法访问安装目录"),
    }
    Ok(())
}

struct SetupLock(HANDLE);

impl SetupLock {
    fn acquire() -> Result<Self> {
        let handle = unsafe { CreateMutexW(None, false, w!(r"Local\XiaozhuWordTTS.Setup"))? };
        let lock = Self(handle);
        ensure!(
            unsafe { GetLastError() } != ERROR_ALREADY_EXISTS,
            "另一个 WordTTS 安装或卸载正在进行"
        );
        Ok(lock)
    }
}

impl Drop for SetupLock {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn install(options: &InstallOptions) -> Result<Vec<String>> {
    let _lock = SetupLock::acquire()?;
    ensure!(!PAYLOAD.is_empty(), "安装组件缺失，请重新下载安装包");
    validate_destination(&options.destination)?;
    if let Some((_, version)) = installed_version()? {
        ensure!(version <= package_version()?, "已经安装较新版本 {version}");
    }
    let stage = tempfile::tempdir().context("无法创建安装临时目录")?;
    let setup = stage.path().join("Setup.exe");
    {
        let mut file = fs::File::create_new(&setup).context("无法创建安装组件")?;
        io::copy(&mut XzDecoder::new(PAYLOAD), &mut file).context("无法解包安装组件")?;
    }
    let exit = Command::new(setup)
        .arg("--silent")
        .arg("--installto")
        .arg(&options.destination)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .context("无法启动安装组件")?;
    ensure!(
        exit.success(),
        "安装失败（{exit}），请检查目录权限和剩余磁盘空间"
    );
    let installed = installed_version()?.context("安装完成后找不到 Windows 卸载登记")?;
    ensure!(
        installed == (options.destination.clone(), package_version()?),
        "安装目录或版本校验失败"
    );
    ensure!(
        options.destination.join("current").join(APP_EXE).is_file(),
        "安装目录缺少 WordTTS 程序"
    );
    ensure!(
        options
            .destination
            .join("current/wordtts-server.exe")
            .is_file(),
        "安装目录缺少 WordTTS 后端"
    );

    let mut warnings = Vec::new();
    if let Err(error) = register_uninstaller(&options.destination) {
        warnings.push(format!(
            "卸载向导登记失败，仍可从 Windows 设置卸载。{error:#}"
        ));
    }
    warnings.extend(
        [
            (&FOLDERID_Desktop, options.desktop, "桌面快捷方式"),
            (&FOLDERID_Programs, options.start_menu, "开始菜单快捷方式"),
        ]
        .into_iter()
        .filter_map(|(folder, chosen, label)| {
            set_shortcut(&options.destination, folder, chosen)
                .err()
                .map(|error| format!("{label}处理失败：{error}"))
        }),
    );
    Ok(warnings)
}

fn launch_target(root: &Path) -> PathBuf {
    let stub = root.join(APP_EXE);
    if stub.is_file() {
        stub
    } else {
        root.join("current").join(APP_EXE)
    }
}

pub(super) fn launch(root: &Path) -> Result<()> {
    let target = launch_target(root);
    Command::new(&target)
        .current_dir(target.parent().context("找不到安装目录")?)
        .spawn()
        .context("无法打开 WordTTS")?;
    Ok(())
}

fn known_folder(id: &GUID) -> Result<PathBuf> {
    let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)? };
    let result = PathBuf::from(std::ffi::OsString::from_wide(unsafe { path.as_wide() }));
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    Ok(result)
}

struct Com;

impl Com {
    fn enter() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn shortcut_exists(root: &Path, folder: &GUID) -> Result<bool> {
    let path = known_folder(folder)?.join(SHORTCUT_NAME);
    if !path.exists() {
        return Ok(false);
    }
    let _com = Com::enter()?;
    Ok(shortcut_points_to_app(&path, root))
}

fn shortcut_points_to_app(path: &Path, root: &Path) -> bool {
    let read = || -> windows::core::Result<PathBuf> {
        let mut target = vec![0u16; 32768];
        unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell
                .cast::<IPersistFile>()?
                .Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
            shell.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        }
        let length = target
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(target.len());
        Ok(PathBuf::from(std::ffi::OsString::from_wide(
            &target[..length],
        )))
    };
    let Ok(target) = read() else { return false };
    [root.join(APP_EXE), root.join("current").join(APP_EXE)]
        .iter()
        .any(|app| {
            target == *app
                || fs::canonicalize(&target)
                    .is_ok_and(|target| fs::canonicalize(app).is_ok_and(|app| target == app))
        })
}

fn set_shortcut(root: &Path, folder: &GUID, chosen: bool) -> Result<()> {
    let _com = Com::enter()?;
    let path = known_folder(folder)?.join(SHORTCUT_NAME);
    if path.exists() {
        if !shortcut_points_to_app(&path, root) {
            if chosen {
                bail!("已有同名快捷方式");
            }
            return Ok(());
        }
        if !chosen {
            fs::remove_file(path)?;
            return Ok(());
        }
    } else if !chosen {
        return Ok(());
    }
    let target = launch_target(root);
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(target.as_os_str()))?;
        shell.SetWorkingDirectory(&HSTRING::from(root.as_os_str()))?;
        shell.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        shell.SetDescription(w!("打开小猪 WordTTS"))?;
        shell
            .cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)?;
    }
    Ok(())
}
