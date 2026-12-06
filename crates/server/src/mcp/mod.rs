mod backend;
mod documents;
mod files;
mod input;

use std::path::{Path, PathBuf};

use anyhow::Result;
use axum::Router;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::stdio_pipes;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use rmcp::{ServerHandler, ServiceExt, tool_handler};
use serde::Serialize;
use serde_json::json;
use wordtts_protocol::{ApiError, ENDPOINT_FILE, Endpoint};

use crate::StateData;

use self::backend::Backend;

const MAX_INLINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = MAX_INLINE_BYTES.div_ceil(3) * 4 + 256 * 1024;
const HTTP_PATH: &str = "/mcp";

pub(super) fn http_routes(endpoint: Endpoint) -> Router<StateData> {
    let port = endpoint.address.port();
    let server = WordTtsMcp::new(Backend::embedded(endpoint));
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_origins([
            format!("http://127.0.0.1:{port}"),
            format!("http://localhost:{port}"),
        ])
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_MESSAGE_BYTES);
    let service = StreamableHttpService::<_, NeverSessionManager>::new(
        move || Ok(server.clone()),
        Default::default(),
        config,
    );
    Router::new().route_service(HTTP_PATH, service)
}

pub(super) fn serve_stdio(root: PathBuf) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let (read, write) = stdio_pipes();
        let transport =
            AsyncRwTransport::new_server(read, write).with_max_line_length(MAX_MESSAGE_BYTES);
        let server = WordTtsMcp::new(Backend::local(root));
        server.serve(transport).await?.waiting().await?;
        Ok(())
    });
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    result
}

pub(super) fn print_connection_info(root: &Path) -> Result<()> {
    let executable = std::env::current_exe()?;
    let url = backend::discover(root)
        .ok()
        .map(|address| format!("http://{address}{HTTP_PATH}"));
    let config = json!({
        "stdio": { "command": executable, "args": ["--mcp-stdio"] },
        "http": { "url": url, "endpoint_file": root.join(ENDPOINT_FILE) }
    });
    println!("{}", serde_json::to_string_pretty(&config)?);
    Ok(())
}

#[derive(Clone)]
struct WordTtsMcp {
    backend: Backend,
    tools: ToolRouter<Self>,
}

impl WordTtsMcp {
    fn new(backend: Backend) -> Self {
        let mut tools = Self::document_tools();
        tools.merge(Self::platform_tools());
        tools.merge(Self::file_tools());
        Self { backend, tools }
    }
}

#[tool_handler(router = self.tools)]
impl ServerHandler for WordTtsMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("wordtts", env!("CARGO_PKG_VERSION"))
                    .with_title("小猪 WordTTS"),
            )
            .with_instructions(
                "Import a DOCX or XLSX into WordTTS, use its job_id and current version, +                 then start an audio or platform workflow. Poll wordtts_get_status. +                 Complete any reported login in the local browser. For review before platform +                 submission, use the audio workflow, accept the audio, prepare and inspect +                 the input plan, then run it. For an uncertain submission, look up the +                 platform record and reconcile the affected unit before retrying.",
            )
    }
}

type ToolResult<T> = std::result::Result<T, ToolError>;

struct ToolError(ApiError);

impl ToolError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self(ApiError {
            code: code.into(),
            message: message.into(),
        })
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("MCP：{error}");
        Self::new("internal", "WordTTS 无法完成此操作，请重试")
    }
}

fn reply<T: Serialize>(result: ToolResult<T>) -> CallToolResult {
    match result.and_then(|value| serde_json::to_value(value).map_err(ToolError::internal)) {
        Ok(value) => CallToolResult::structured(value),
        Err(ToolError(error)) => CallToolResult::structured_error(json!({
            "code": error.code, "message": error.message
        })),
    }
}
