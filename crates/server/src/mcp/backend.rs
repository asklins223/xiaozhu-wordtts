use std::fs::File;
use std::io::{BufReader, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Serialize, de::DeserializeOwned};
use ureq::http::{Response, header};
use ureq::{Agent, AsSendBody, Body};
use wordtts_protocol::{
    API_VERSION, ApiError, ENDPOINT_FILE, Endpoint, Health, MAX_JSON_RESPONSE_BYTES,
};

use super::{ToolError, ToolResult};

#[derive(Clone)]
pub(super) struct Backend {
    agent: Agent,
    connection: Connection,
}

#[derive(Clone)]
enum Connection {
    Embedded(Arc<Endpoint>),
    Local {
        root: PathBuf,
        startup: Arc<Mutex<()>>,
    },
}

impl Backend {
    pub(super) fn embedded(endpoint: Endpoint) -> Self {
        Self {
            agent: agent(),
            connection: Connection::Embedded(Arc::new(endpoint)),
        }
    }

    pub(super) fn local(root: PathBuf) -> Self {
        Self {
            agent: agent(),
            connection: Connection::Local {
                root,
                startup: Arc::default(),
            },
        }
    }

    pub(super) async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(Api) -> ToolResult<T> + Send + 'static,
    ) -> ToolResult<T> {
        let backend = self.clone();
        tokio::task::spawn_blocking(move || {
            let (endpoint, local_files) = match backend.connection {
                Connection::Embedded(endpoint) => (endpoint, false),
                Connection::Local { root, startup } => {
                    (Arc::new(connect(&backend.agent, &root, &startup)?), true)
                }
            };
            work(Api {
                base_url: format!("http://{}/api/v1", endpoint.address),
                authorization: format!("Bearer {}", endpoint.token),
                agent: backend.agent,
                local_files,
            })
        })
        .await
        .map_err(ToolError::internal)?
    }
}

fn agent() -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(1)))
        .timeout_global(Some(Duration::from_secs(150)))
        .build()
        .new_agent()
}

pub(super) fn discover(root: &Path) -> ToolResult<SocketAddr> {
    probe(&agent(), root)?
        .map(|endpoint| endpoint.address)
        .ok_or_else(unavailable)
}

fn connect(agent: &Agent, root: &Path, startup: &Mutex<()>) -> ToolResult<Endpoint> {
    if let Some(endpoint) = probe(agent, root)? {
        return Ok(endpoint);
    }
    let _starting = startup.lock().map_err(ToolError::internal)?;
    if let Some(endpoint) = probe(agent, root)? {
        return Ok(endpoint);
    }

    let executable = std::env::current_exe().map_err(ToolError::internal)?;
    let mut command = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .env("WORDTTS_DATA_DIR", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(ToolError::internal)?;
    // The backend is shared with the app and can finish jobs after this MCP client exits.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(endpoint) = probe(agent, root)? {
            return Ok(endpoint);
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Err(unavailable())
}

fn probe(agent: &Agent, root: &Path) -> ToolResult<Option<Endpoint>> {
    let Ok(file) = File::open(root.join(ENDPOINT_FILE)) else {
        return Ok(None);
    };
    let Ok(endpoint) = serde_json::from_reader::<_, Endpoint>(BufReader::new(file.take(1024)))
    else {
        return Ok(None);
    };
    if !endpoint.address.ip().is_loopback()
        || endpoint.token.len() != 64
        || !endpoint.token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(None);
    }
    let Ok(health) = agent
        .get(format!("http://{}/api/v1/health", endpoint.address))
        .config()
        .timeout_global(Some(Duration::from_secs(1)))
        .build()
        .header(header::AUTHORIZATION, format!("Bearer {}", endpoint.token))
        .call()
        .map_err(|_| unavailable())
        .and_then(read_json::<Health>)
    else {
        return Ok(None);
    };
    if endpoint.version != API_VERSION || health.version != API_VERSION {
        return Err(ToolError::new(
            "incompatible_backend",
            "检测到其他版本的 WordTTS 后端正在运行，请退出后重试",
        ));
    }
    Ok(Some(endpoint))
}

fn unavailable() -> ToolError {
    ToolError::new(
        "backend_unavailable",
        "无法连接 WordTTS 后端，请检查应用后重试",
    )
}

pub(super) struct Api {
    base_url: String,
    authorization: String,
    agent: Agent,
    pub(super) local_files: bool,
}

impl Api {
    pub(super) fn get<T: DeserializeOwned>(&self, path: &str) -> ToolResult<T> {
        read_json(self.get_file(path)?)
    }

    pub(super) fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        value: &impl Serialize,
    ) -> ToolResult<T> {
        read_json(
            self.agent
                .post(self.url(path))
                .header(header::AUTHORIZATION, &self.authorization)
                .send_json(value)
                .map_err(|_| unavailable())?,
        )
    }

    pub(super) fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        value: &impl Serialize,
    ) -> ToolResult<T> {
        read_json(
            self.agent
                .put(self.url(path))
                .header(header::AUTHORIZATION, &self.authorization)
                .send_json(value)
                .map_err(|_| unavailable())?,
        )
    }

    pub(super) fn delete(&self, path: &str) -> ToolResult<()> {
        success(
            self.agent
                .delete(self.url(path))
                .header(header::AUTHORIZATION, &self.authorization)
                .call()
                .map_err(|_| unavailable())?,
        )?;
        Ok(())
    }

    pub(super) fn upload<T: DeserializeOwned>(
        &self,
        path: &str,
        query: (&str, &str),
        bytes: u64,
        body: impl AsSendBody,
    ) -> ToolResult<T> {
        read_json(
            self.agent
                .post(self.url(path))
                .query(query.0, query.1)
                .config()
                .timeout_global(Some(Duration::from_secs(600)))
                .build()
                .header(header::AUTHORIZATION, &self.authorization)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::CONTENT_LENGTH, bytes.to_string())
                .send(body)
                .map_err(|_| unavailable())?,
        )
    }

    pub(super) fn get_file(&self, path: &str) -> ToolResult<Response<Body>> {
        success(
            self.agent
                .get(self.url(path))
                .header(header::AUTHORIZATION, &self.authorization)
                .call()
                .map_err(|_| unavailable())?,
        )
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

fn success(response: Response<Body>) -> ToolResult<Response<Body>> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let error = response
        .into_body()
        .into_with_config()
        .limit(16 * 1024)
        .read_json::<ApiError>();
    Err(error.map_or_else(
        |_| ToolError::new("http_error", format!("WordTTS 请求失败（{status}）")),
        ToolError,
    ))
}

fn read_json<T: DeserializeOwned>(response: Response<Body>) -> ToolResult<T> {
    success(response)?
        .into_body()
        .into_with_config()
        .limit(MAX_JSON_RESPONSE_BYTES)
        .read_json()
        .map_err(ToolError::internal)
}
