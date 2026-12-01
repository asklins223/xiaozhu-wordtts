use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::http::StatusCode;

const REPOSITORY: &str = "asklins223/xiaozhu-wordtts";
const MAX_KEY_BYTES: u64 = 4_096;
const MAX_POLICY_BYTES: u64 = 16_384;
const MAX_RELEASE_BYTES: u64 = 512 * 1_024;
const BUILD_RELEASE_POLICY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../release/rust-update.json"
));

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
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum UpdateMode {
    Optional,
    Force,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    state: String,
    size: u64,
}

#[derive(Clone)]
pub(crate) struct UpdateNotice {
    pub version: Version,
    pub required: bool,
    pub message: String,
    pub download_url: Option<String>,
}

pub(crate) struct StartupCheck {
    agent: Agent,
    repository_files: String,
    release_api: String,
    policy_cache: Option<PathBuf>,
}

impl StartupCheck {
    pub fn new() -> Self {
        let repository_files = format!("https://raw.githubusercontent.com/{REPOSITORY}/main");
        let release_api = format!("https://api.github.com/repos/{REPOSITORY}/releases");
        let agent = Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_global(Some(Duration::from_secs(4)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self {
            agent,
            repository_files,
            release_api,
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

    pub fn check_update(&self) -> Result<Option<UpdateNotice>> {
        let installed = parse_version(INSTALLED_VERSION)?;
        let build_policy: ReleasePolicy =
            serde_json::from_str(BUILD_RELEASE_POLICY).context("安装包的更新策略无效")?;
        let bundled = available_update(build_policy, &installed)?;
        let policy = self
            .read_json::<ReleasePolicy>(
                &format!("{}/release/rust-update.json", self.repository_files),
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
            Ok(None) => bundled,
            Err(error) => {
                return self
                    .cached_required(&installed)
                    .or(bundled)
                    .filter(|notice| notice.required)
                    .map_or(Err(error), |notice| Ok(Some(notice)));
            }
        };
        let latest: Option<GithubRelease> =
            match self.read_json(&format!("{}/latest", self.release_api), MAX_RELEASE_BYTES) {
                Ok(release) => release,
                Err(_) if policy.as_ref().is_some_and(|notice| notice.required) => None,
                Err(error) => return Err(error),
            };
        let latest_version = latest.as_ref().and_then(|release| {
            (!release.draft && !release.prerelease)
                .then(|| release.tag_name.strip_prefix("v"))
                .flatten()
                .and_then(|version| parse_version(version).ok())
        });
        let mut latest = latest
            .and_then(release_notice)
            .filter(|notice| notice.version > installed);
        if latest_version
            .as_ref()
            .is_some_and(|version| version > &installed)
            && latest.is_none()
            && policy.as_ref().is_none_or(|notice| !notice.required)
        {
            bail!("最新版本没有适用于当前设备的安装包");
        }
        if latest_version.is_none() && policy.as_ref().is_none_or(|notice| !notice.required) {
            bail!("未找到已发布的稳定版本");
        }
        if let Some(policy) = policy {
            if latest
                .as_ref()
                .is_none_or(|notice| notice.version < policy.version)
            {
                let tag = format!("v{}", policy.version);
                let release = self
                    .read_json::<GithubRelease>(
                        &format!("{}/tags/{tag}", self.release_api),
                        MAX_RELEASE_BYTES,
                    )
                    .ok()
                    .flatten()
                    .and_then(release_notice)
                    .filter(|notice| notice.version == policy.version);
                if let Some(release) = release {
                    latest = Some(release);
                } else if policy.required {
                    return Ok(Some(policy));
                }
            }
            if let Some(notice) = &mut latest {
                notice.required = policy.required;
                notice.message = policy.message;
            }
        }
        Ok(latest)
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
            .map_err(|_| anyhow::anyhow!("无法连接 GitHub，请检查网络"))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub 返回 HTTP {}",
            response.status().as_u16()
        );
        let bytes = response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|_| anyhow::anyhow!("GitHub 响应读取失败或文件过大"))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| anyhow::anyhow!("GitHub 返回的文件格式无效"))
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

fn release_notice(release: GithubRelease) -> Option<UpdateNotice> {
    if release.draft || release.prerelease {
        return None;
    }
    let version = parse_version(release.tag_name.strip_prefix("v")?).ok()?;
    let asset = release.assets.iter().find(|asset| {
        asset.name == current_platform_artifact(&version)
            && asset.state == "uploaded"
            && asset.size > 0
    })?;
    Some(UpdateNotice {
        version,
        required: false,
        message: String::new(),
        download_url: Some(format!(
            "https://github.com/{REPOSITORY}/releases/download/{}/{}",
            release.tag_name, asset.name
        )),
    })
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
    Ok(Some(UpdateNotice {
        version,
        required: policy.mode == UpdateMode::Force
            || minimum.is_some_and(|minimum| installed < &minimum),
        message: policy.message.trim().chars().take(500).collect(),
        download_url: None,
    }))
}

fn current_platform_artifact(version: &Version) -> String {
    let extension = match std::env::consts::OS {
        "macos" | "windows" => "zip",
        _ => "tar.gz",
    };
    format!(
        "xiaozhu-wordtts-{version}-{}-{}.{extension}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn startup_key_is_read_from_repository_root_and_validated() -> Result<()> {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let body = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../client-code-key.json"
        ));
        let document: KeyDocument = serde_json::from_str(body)?;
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
        check.release_api = format!("http://{address}/releases");
        check.policy_cache = cache;
        let result = check.check_update();
        server.join().expect("测试服务器异常")?;
        result
    }

    fn release(version: &str, available: bool) -> String {
        let version = Version::parse(version).unwrap();
        let assets = if available {
            vec![
                json!({"name": current_platform_artifact(&version), "state": "uploaded", "size": 10}),
            ]
        } else {
            Vec::new()
        };
        json!({"tag_name": format!("v{version}"), "draft": false, "prerelease": false, "assets": assets}).to_string()
    }

    #[test]
    fn latest_release_is_found_even_without_a_policy_version() -> Result<()> {
        let update = check_responses(vec![
            (
                "200 OK",
                json!({"version": null, "mode": "optional", "minimumSupportedVersion": null})
                    .to_string(),
            ),
            ("200 OK", release("0.9.0", true)),
        ])?
        .expect("应发现最新正式包");
        assert_eq!(update.version, Version::new(0, 9, 0));
        assert!(!update.required);
        assert!(update.download_url.unwrap().contains("v0.9.0"));
        Ok(())
    }

    #[test]
    fn force_policy_applies_to_newer_latest_release() -> Result<()> {
        let update = check_responses(vec![
            ("200 OK", json!({"version": "0.2.0", "mode": "force", "minimumSupportedVersion": null, "message": "请更新"}).to_string()),
            ("200 OK", release("0.3.0", true)),
        ])?.expect("应要求更新");
        assert_eq!(update.version, Version::new(0, 3, 0));
        assert!(update.required);
        assert_eq!(update.message, "请更新");
        Ok(())
    }

    #[test]
    fn forced_update_without_the_package_remains_required() -> Result<()> {
        let update = check_responses(vec![
            (
                "200 OK",
                json!({"version": "0.3.0", "mode": "force", "minimumSupportedVersion": null})
                    .to_string(),
            ),
            ("200 OK", release("0.2.0", true)),
            ("404 Not Found", String::new()),
        ])?
        .expect("强制更新不能因为安装包缺失而放行");
        assert_eq!(update.version, Version::new(0, 3, 0));
        assert!(update.required);
        assert!(update.download_url.is_none());
        Ok(())
    }

    #[test]
    fn missing_platform_package_is_not_reported_as_current() {
        let result = check_responses(vec![
            (
                "200 OK",
                json!({"version": null, "mode": "optional", "minimumSupportedVersion": null})
                    .to_string(),
            ),
            ("200 OK", release("0.9.0", false)),
        ]);
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("没有适用于当前设备")
        );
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
    fn unavailable_release_server_is_reported() -> Result<()> {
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
    fn release_gate_applies_force_and_minimum_only_for_a_newer_version() {
        let installed = Version::new(0, 1, 0);
        let decision = |version: &str, mode, min: Option<&str>| {
            available_update(
                ReleasePolicy {
                    version: Some(version.into()),
                    mode,
                    minimum_supported_version: min.map(str::to_owned),
                    message: String::new(),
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
