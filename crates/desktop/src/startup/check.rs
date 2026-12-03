use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::http::StatusCode;
use velopack::sources::{HttpSource, UpdateSource};

const UPDATE_SERVER: &str = "https://103.106.191.159/asklins223/xiaozhu-wordtts";
const MAX_KEY_BYTES: u64 = 4_096;
const MAX_POLICY_BYTES: u64 = 16_384;

pub(crate) const INSTALLED_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyDocument {
    version: u32,
    algorithm: String,
    key_id: String,
    key_hex: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleasePolicy {
    version: Option<String>,
    mode: UpdateMode,
    minimum_supported_version: Option<String>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    downloads: BTreeMap<String, ReleaseDownload>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ReleaseDownload {
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum UpdateMode {
    Optional,
    Force,
}

#[derive(Clone)]
pub(crate) struct UpdateNotice {
    pub version: Version,
    pub required: bool,
    pub message: String,
    pub installable: bool,
    pub download: Option<String>,
}

pub(super) struct UpdateOffer {
    pub notice: Option<UpdateNotice>,
    pub downloaded: Option<velopack::VelopackAsset>,
}

pub(crate) struct StartupCheck {
    agent: Agent,
    repository_files: String,
    package_source: Option<String>,
    policy_cache: Option<PathBuf>,
}

impl StartupCheck {
    pub fn new() -> Self {
        let agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_global(Some(Duration::from_secs(4)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self {
            agent,
            repository_files: UPDATE_SERVER.into(),
            package_source: cfg!(target_os = "windows").then(|| UPDATE_SERVER.into()),
            policy_cache: wordtts_protocol::data_dir()
                .ok()
                .map(|root| root.join("rust-update-policy.json")),
        }
    }

    pub fn verify_key(&self) -> Result<()> {
        let key: KeyDocument = self
            .read_json(
                &format!("{}/client-code-key.json", self.repository_files),
                MAX_KEY_BYTES,
            )?
            .context("启动密钥文件不存在")?;
        validate_key(&key)
    }

    pub(super) fn update_offer(&self) -> Result<UpdateOffer> {
        let local = self
            .installed_update_manager()
            .ok()
            .and_then(|manager| manager.get_update_pending_restart());
        update_offer(self.check_update(), local)
    }

    fn check_update(&self) -> Result<Option<UpdateNotice>> {
        let installed = parse_version(INSTALLED_VERSION)?;
        let policy = self
            .read_json::<ReleasePolicy>(
                &format!("{}/release.json", self.repository_files),
                MAX_POLICY_BYTES,
            )
            .and_then(|policy| {
                policy
                    .map(|policy| {
                        let decision = available_update(policy.clone(), &installed)?;
                        Ok((policy, decision))
                    })
                    .transpose()
            });
        let policy = match policy {
            Ok(Some((policy, decision))) => {
                if let Err(error) = self.save_policy(&policy) {
                    eprintln!("无法缓存更新策略：{error:#}");
                }
                decision
            }
            Ok(None) => None,
            Err(error) => {
                return self
                    .cached_required(&installed)
                    .map_or(Err(error), |notice| Ok(Some(notice)));
            }
        };
        let package = match self.check_packages() {
            Ok(package) => package,
            Err(error) => {
                return policy
                    .filter(|notice| notice.required)
                    .map_or(Err(error), |notice| Ok(Some(notice)));
            }
        };
        let mut latest = package
            .filter(|version| *version > installed)
            .map(|version| UpdateNotice {
                version,
                required: false,
                message: String::new(),
                installable: true,
                download: None,
            });
        if let Some(policy) = policy {
            if latest
                .as_ref()
                .is_none_or(|notice| notice.version < policy.version)
            {
                latest = Some(policy.clone());
            }
            if let Some(notice) = &mut latest {
                notice.required = policy.required;
                notice.message = policy.message;
            }
        }
        Ok(latest)
    }

    pub fn download_update(&self, offered: &Version) -> Result<velopack::VelopackAsset> {
        let manager = self.installed_update_manager()?;
        let check = manager
            .check_for_updates()
            .map_err(|_| anyhow::anyhow!("无法检查更新，请检查网络"))?;
        let velopack::UpdateCheck::UpdateAvailable(info) = check else {
            bail!("未发现可安装的更新");
        };
        ensure!(
            parse_version(&info.TargetFullRelease.Version)? >= *offered,
            "发布版本已变化，请重新检查更新"
        );
        ensure!(
            info.BaseRelease.is_some() && !info.DeltasToTarget.is_empty(),
            "当前版本缺少可用的 Windows 增量包，请安装新版本的完整安装包"
        );
        manager
            .download_updates(&info, None)
            .map_err(|_| anyhow::anyhow!("更新下载失败，请检查网络后重试"))?;
        Ok(info.TargetFullRelease)
    }

    pub fn schedule_update(&self, release: &velopack::VelopackAsset) -> Result<()> {
        self.installed_update_manager()?
            .wait_exit_then_apply_updates(release, false, true, Vec::<String>::new())
            .map_err(|_| anyhow::anyhow!("更新安装失败，请重新启动应用后重试"))
    }

    fn installed_update_manager(&self) -> Result<velopack::UpdateManager> {
        let source = self
            .package_source
            .as_deref()
            .context("当前运行方式不支持自动更新")?;
        Ok(update_manager(source)?)
    }

    fn check_packages(&self) -> Result<Option<Version>> {
        let Some(source) = &self.package_source else {
            return Ok(None);
        };
        let manager = match update_manager(source) {
            Ok(manager) => manager,
            Err(velopack::Error::NotInstalled(_)) => return Ok(None),
            Err(_) => bail!("无法检查更新，请检查网络"),
        };
        let check = manager
            .check_for_updates()
            .map_err(|_| anyhow::anyhow!("无法检查更新，请检查网络"))?;
        match check {
            velopack::UpdateCheck::UpdateAvailable(info)
                if info.BaseRelease.is_some() && !info.DeltasToTarget.is_empty() =>
            {
                Ok(Some(parse_version(&info.TargetFullRelease.Version)?))
            }
            _ => Ok(None),
        }
    }

    fn save_policy(&self, policy: &ReleasePolicy) -> Result<()> {
        let Some(path) = &self.policy_cache else {
            return Ok(());
        };
        let parent = path.parent().context("更新策略缓存路径无效")?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, policy)?;
        file.persist(path)?;
        Ok(())
    }

    fn cached_required(&self, installed: &Version) -> Option<UpdateNotice> {
        let path = self.policy_cache.as_ref()?;
        if std::fs::metadata(path).ok()?.len() > MAX_POLICY_BYTES {
            return None;
        }
        let policy: ReleasePolicy = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        available_update(policy, installed)
            .ok()
            .flatten()
            .filter(|notice| notice.required)
    }

    fn read_json<T: DeserializeOwned>(&self, url: &str, limit: u64) -> Result<Option<T>> {
        let mut response = self
            .agent
            .get(url)
            .header(
                "User-Agent",
                concat!("Xiaozhu-WordTTS/", env!("CARGO_PKG_VERSION")),
            )
            .header("Accept", "application/json")
            .header("Cache-Control", "no-cache, no-store")
            .call()
            .map_err(|_| anyhow::anyhow!("无法连接更新服务器，请检查网络"))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        ensure!(
            response.status() == StatusCode::OK,
            "更新服务器返回 HTTP {}",
            response.status().as_u16()
        );
        let bytes = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| anyhow::anyhow!("更新服务器响应读取失败或文件过大"))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| anyhow::anyhow!("更新服务器返回的文件格式无效"))
    }
}

fn update_offer(
    check: Result<Option<UpdateNotice>>,
    local: Option<velopack::VelopackAsset>,
) -> Result<UpdateOffer> {
    if let Some(local) = local
        && let Ok(version) = parse_version(&local.Version)
    {
        let remote = check.unwrap_or_default();
        if remote
            .as_ref()
            .is_none_or(|notice| notice.version <= version)
        {
            return Ok(UpdateOffer {
                notice: Some(UpdateNotice {
                    version,
                    required: remote.as_ref().is_some_and(|notice| notice.required),
                    message: remote.map_or_else(String::new, |notice| notice.message),
                    installable: true,
                    download: None,
                }),
                downloaded: Some(local),
            });
        }
        return Ok(UpdateOffer {
            notice: remote,
            downloaded: None,
        });
    }
    Ok(UpdateOffer {
        notice: check?,
        downloaded: None,
    })
}

fn update_manager(source: &str) -> std::result::Result<velopack::UpdateManager, velopack::Error> {
    let source = DeltaSource(HttpSource::new(source));
    velopack::UpdateManager::new(source, None, None)
}

#[derive(Clone)]
struct DeltaSource(HttpSource);

impl UpdateSource for DeltaSource {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &velopack::bundle::Manifest,
        staged_user_id: &str,
    ) -> Result<velopack::VelopackAssetFeed, velopack::Error> {
        self.0.get_release_feed(channel, app, staged_user_id)
    }

    fn download_release_entry(
        &self,
        asset: &velopack::VelopackAsset,
        file: &Path,
        progress: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        if !asset.Type.eq_ignore_ascii_case("Delta") {
            return Err(velopack::Error::NotSupported(
                "仅提供 Windows 增量包".into(),
            ));
        }
        self.0.download_release_entry(asset, file, progress)
    }
}

fn validate_key(document: &KeyDocument) -> Result<()> {
    ensure!(
        document.version == 1 && document.algorithm == "AES-256-GCM",
        "启动密钥的版本或算法无效"
    );
    ensure!(
        document.key_hex.len() == 64
            && document
                .key_hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()),
        "启动密钥的内容无效"
    );
    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&document.key_hex[start..start + 2], 16)?;
    }
    let digest = Sha256::digest(key);
    let id: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(
        document.key_id.eq_ignore_ascii_case(&id),
        "启动密钥的标识不匹配"
    );
    Ok(())
}

fn parse_version(value: &str) -> Result<Version> {
    let version = Version::parse(value).map_err(|_| anyhow::anyhow!("发布版本号无效"))?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "发布渠道需要稳定版版本号"
    );
    Ok(version)
}

fn available_update(policy: ReleasePolicy, installed: &Version) -> Result<Option<UpdateNotice>> {
    let Some(version) = policy.version else {
        if policy.mode == UpdateMode::Force || policy.minimum_supported_version.is_some() {
            bail!("更新策略缺少目标版本");
        }
        return Ok(None);
    };
    let version = parse_version(&version)?;
    let minimum = policy
        .minimum_supported_version
        .as_deref()
        .map(parse_version)
        .transpose()?;
    ensure!(
        minimum.as_ref().is_none_or(|minimum| minimum <= &version),
        "最低支持版本高于发布版本"
    );
    if version <= *installed {
        return Ok(None);
    }
    let download = policy
        .downloads
        .get(platform_key())
        .and_then(|file| installer_url(&version, &file.name));
    Ok(Some(UpdateNotice {
        version,
        required: policy.mode == UpdateMode::Force
            || minimum.is_some_and(|minimum| installed < &minimum),
        message: policy.message.trim().chars().take(500).collect(),
        installable: false,
        download,
    }))
}

fn platform_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

pub(crate) fn installer_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "下载 DMG 后打开，将应用拖到 Applications。"
    } else if cfg!(target_os = "windows") {
        "下载安装程序后运行。"
    } else {
        "下载 AppImage 后替换当前版本。"
    }
}

fn installer_url(version: &Version, name: &str) -> Option<String> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    valid.then(|| format!("{UPDATE_SERVER}/releases/download/v{version}/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn downloaded_update_is_restored_offline_and_respects_a_new_required_version() -> Result<()> {
        let local = velopack::VelopackAsset {
            Version: "0.1.4".into(),
            ..Default::default()
        };
        let offline = update_offer(Err(anyhow::anyhow!("offline")), Some(local.clone()))?;
        assert_eq!(offline.downloaded.unwrap().Version, "0.1.4");
        assert!(offline.notice.unwrap().installable);

        let mut policy = UpdateNotice {
            version: Version::parse("0.1.4")?,
            required: true,
            message: "更新".into(),
            installable: false,
            download: None,
        };
        let ready = update_offer(Ok(Some(policy.clone())), Some(local.clone()))?;
        assert!(ready.downloaded.is_some());
        assert!(ready.notice.unwrap().required);

        policy.version = Version::parse("0.1.5")?;
        let blocked = update_offer(Ok(Some(policy)), Some(local))?;
        assert!(blocked.downloaded.is_none());
        assert_eq!(blocked.notice.unwrap().version, Version::parse("0.1.5")?);
        Ok(())
    }

    #[test]
    fn startup_key_is_read_from_update_server_and_validated() -> Result<()> {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let key = [11u8; 32];
        let key_id: String = Sha256::digest(key)[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let body = json!({
            "version": 1,
            "algorithm": "AES-256-GCM",
            "keyId": key_id,
            "keyHex": key.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
        })
        .to_string();
        let document: KeyDocument = serde_json::from_str(&body)?;
        validate_key(&document)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = std::thread::spawn(move || -> Result<String> {
            let (mut connection, _) = listener.accept()?;
            connection.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = [0; 4096];
            let size = connection.read(&mut request)?;
            let first_line = String::from_utf8_lossy(&request[..size])
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            Ok(first_line)
        });
        let mut check = StartupCheck::new();
        check.agent = Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .new_agent();
        check.repository_files = format!("http://{address}");
        check.verify_key()?;
        assert_eq!(
            server.join().expect("测试服务器异常")?,
            "GET /client-code-key.json HTTP/1.1"
        );

        let invalid = KeyDocument {
            key_id: "invalid".into(),
            ..document
        };
        assert!(validate_key(&invalid).is_err());
        Ok(())
    }

    fn check_responses(responses: Vec<(&'static str, String)>) -> Result<Option<UpdateNotice>> {
        check_responses_cached(responses, None)
    }

    fn check_responses_cached(
        responses: Vec<(&'static str, String)>,
        cache: Option<PathBuf>,
    ) -> Result<Option<UpdateNotice>> {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = std::thread::spawn(move || -> Result<()> {
            for (status, body) in responses {
                let (mut connection, _) = listener.accept()?;
                connection.set_read_timeout(Some(Duration::from_secs(2)))?;
                let _ = connection.read(&mut [0; 4096])?;
                write!(
                    connection,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(())
        });
        let mut check = StartupCheck::new();
        check.agent = Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .new_agent();
        check.repository_files = format!("http://{address}");
        check.package_source = None;
        check.policy_cache = cache;
        let result = check.check_update();
        server.join().expect("测试服务器异常")?;
        result
    }

    fn no_policy() -> String {
        json!({"version": null, "mode": "optional", "minimumSupportedVersion": null}).to_string()
    }

    #[test]
    fn policy_without_target_keeps_no_update() -> Result<()> {
        assert!(check_responses(vec![("200 OK", no_policy())])?.is_none());
        Ok(())
    }

    #[test]
    fn forced_update_without_the_package_remains_required() -> Result<()> {
        let update = check_responses(vec![(
            "200 OK",
            json!({"version": "0.3.0", "mode": "force", "minimumSupportedVersion": null})
                .to_string(),
        )])?
        .expect("强制更新不能因为安装包缺失而放行");
        assert_eq!(update.version, Version::new(0, 3, 0));
        assert!(update.required);
        assert!(!update.installable);
        Ok(())
    }

    #[test]
    fn cached_force_policy_is_replaced_when_the_online_policy_changes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut check = StartupCheck::new();
        check.policy_cache = Some(directory.path().join("policy.json"));
        let policy = ReleasePolicy {
            version: Some("0.3.0".into()),
            mode: UpdateMode::Force,
            minimum_supported_version: None,
            message: "请更新".into(),
            downloads: BTreeMap::new(),
        };
        check.save_policy(&policy)?;
        assert!(check.cached_required(&Version::new(0, 1, 0)).is_some());
        assert!(check.cached_required(&Version::new(0, 3, 0)).is_none());
        check.save_policy(&ReleasePolicy {
            mode: UpdateMode::Optional,
            ..policy
        })?;
        assert!(check.cached_required(&Version::new(0, 1, 0)).is_none());
        Ok(())
    }

    #[test]
    fn invalid_online_policy_does_not_bypass_a_cached_forced_update() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache = directory.path().join("policy.json");
        std::fs::write(
            &cache,
            json!({"version": "0.3.0", "mode": "force", "minimumSupportedVersion": null})
                .to_string(),
        )?;
        let update = check_responses_cached(
            vec![(
                "200 OK",
                json!({"version": "invalid", "mode": "force", "minimumSupportedVersion": null})
                    .to_string(),
            )],
            Some(cache),
        )?
        .expect("无效策略不能绕过已缓存的强制更新");
        assert!(update.required);
        assert_eq!(update.version, Version::new(0, 3, 0));
        Ok(())
    }

    #[test]
    fn unavailable_policy_server_is_reported() -> Result<()> {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut check = StartupCheck::new();
        check.agent = Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .new_agent();
        check.repository_files = format!("http://{}", listener.local_addr()?);
        check.package_source = None;
        check.policy_cache = None;
        let server = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut connection, _) = listener.accept()?;
            connection.set_read_timeout(Some(Duration::from_secs(2)))?;
            let _ = connection.read(&mut [0; 4096])?;
            connection.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        });
        let result = check.check_update();
        server.join().expect("测试服务器异常")?;
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn policy_download_points_at_the_active_platform_installer() -> Result<()> {
        let mut downloads = BTreeMap::new();
        downloads.insert(
            platform_key().to_owned(),
            ReleaseDownload {
                name: "XiaozhuWordTTS-osx-Setup.dmg".into(),
            },
        );
        let update = available_update(
            ReleasePolicy {
                version: Some("0.1.8".into()),
                mode: UpdateMode::Optional,
                minimum_supported_version: None,
                message: String::new(),
                downloads,
            },
            &Version::new(0, 1, 7),
        )?
        .expect("应有更新");
        assert_eq!(
            update.download.as_deref(),
            Some(
                format!("{UPDATE_SERVER}/releases/download/v0.1.8/XiaozhuWordTTS-osx-Setup.dmg")
                    .as_str()
            )
        );
        Ok(())
    }

    #[test]
    fn release_gate_applies_force_and_minimum_only_for_a_newer_version() {
        let installed = Version::new(0, 1, 0);
        let decision = |version: &str, mode, min: Option<&str>| {
            available_update(
                ReleasePolicy {
                    version: Some(version.into()),
                    mode,
                    minimum_supported_version: min.map(str::to_owned),
                    message: String::new(),
                    downloads: BTreeMap::new(),
                },
                &installed,
            )
        };
        assert!(
            decision("0.1.0", UpdateMode::Force, None)
                .unwrap()
                .is_none()
        );
        assert!(
            decision("0.1.10", UpdateMode::Force, None)
                .unwrap()
                .unwrap()
                .required
        );
        assert!(
            decision("0.2.0", UpdateMode::Optional, Some("0.1.1"))
                .unwrap()
                .unwrap()
                .required
        );
        assert!(
            !decision("0.2.0", UpdateMode::Optional, Some("0.1.0"))
                .unwrap()
                .unwrap()
                .required
        );
        assert!(decision("0.2.0", UpdateMode::Optional, Some("0.2.1")).is_err());
    }
}
