use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::http::{HeaderMap, header};
use uuid::Uuid;
use wordtts_protocol::{Job, MAX_RECORDING_TOTAL_BYTES, MAX_UPLOAD_BYTES, RecordingImport};

use super::backend::Api;
use super::documents::job_info;
use super::{MAX_INLINE_BYTES, ToolError, ToolResult, WordTtsMcp, reply};

const MAX_CHUNK_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "source", rename_all = "snake_case")]
enum FileSource {
    /// Send file contents inline, up to 16 MiB after decoding.
    Base64 { filename: String, data: String },
    /// Send an absolute local file path through a stdio connection.
    File { path: PathBuf },
}

impl FileSource {
    fn open(self, local_files: bool, max_bytes: u64) -> ToolResult<(String, Upload)> {
        let (name, upload) = match self {
            Self::Base64 { filename, data } => {
                if data.len() > MAX_INLINE_BYTES.div_ceil(3) * 4 {
                    return Err(inline_limit());
                }
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| ToolError::invalid("文件 Base64 格式无效"))?;
                if bytes.len() > MAX_INLINE_BYTES {
                    return Err(inline_limit());
                }
                (filename, Upload::Bytes(bytes))
            }
            Self::File { path } => {
                local_path(&path, local_files)?;
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| ToolError::invalid("无法读取文件名"))?
                    .to_owned();
                let metadata =
                    fs::metadata(&path).map_err(|_| ToolError::invalid("无法打开指定文件"))?;
                if !metadata.is_file() {
                    return Err(ToolError::invalid("请选择普通文件"));
                }
                let file = File::open(path).map_err(|_| ToolError::invalid("无法打开指定文件"))?;
                let metadata = file.metadata().map_err(ToolError::internal)?;
                if !metadata.is_file() {
                    return Err(ToolError::invalid("请选择普通文件"));
                }
                (
                    name,
                    Upload::File {
                        file,
                        length: metadata.len(),
                    },
                )
            }
        };
        let bytes = upload.len();
        if bytes == 0 {
            return Err(ToolError::invalid("文件内容为空"));
        }
        if bytes > max_bytes {
            return Err(ToolError::new(
                "upload_limit",
                format!("文件大小超过 {max_bytes} 字节"),
            ));
        }
        Ok((name, upload))
    }
}

fn inline_limit() -> ToolError {
    ToolError::new(
        "upload_limit",
        "MCP 内联文件最大为 16 MiB，请使用 stdio 本机文件上传",
    )
}

fn local_path(path: &Path, local_files: bool) -> ToolResult<()> {
    if !local_files {
        return Err(ToolError::invalid("本机文件路径仅供 stdio MCP 客户端使用"));
    }
    if !path.is_absolute() {
        return Err(ToolError::invalid("请提供绝对文件路径"));
    }
    Ok(())
}

enum Upload {
    Bytes(Vec<u8>),
    File { file: File, length: u64 },
}

impl Upload {
    fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::File { length, .. } => *length,
        }
    }

    fn send<T: DeserializeOwned>(
        self,
        api: &Api,
        path: &str,
        query: (&str, &str),
    ) -> ToolResult<T> {
        match self {
            Self::Bytes(bytes) => api.upload(path, query, bytes.len() as u64, bytes),
            Self::File { file, length } => api.upload(path, query, length, file),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct ImportDocument {
    document: FileSource,
}

#[derive(Deserialize, JsonSchema)]
struct ImportRecordings {
    job_id: Uuid,
    expected_version: u64,
    /// ZIP of recordings for the selected document segments.
    archive: FileSource,
}

#[derive(Deserialize, JsonSchema)]
struct RecordingBatch {
    job_id: Uuid,
    batch_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
struct DownloadAudio {
    job_id: Uuid,
    /// Omit to download the delivery ZIP instead of an individual clip.
    segment_id: Option<u32>,
    /// Audio generation returned by wordtts_get_job or the first chunk.
    generation: Option<u64>,
    /// Zero-based byte offset. Reuse the generation from the first chunk.
    #[serde(default)]
    offset: u64,
    /// Number of bytes per Base64 chunk. Defaults to 64 KiB.
    #[schemars(range(min = 1, max = 1048576))]
    length: Option<u64>,
    /// Absolute output file for a full streaming download through stdio. Must not exist.
    destination: Option<PathBuf>,
}

#[tool_router(router = file_tools, vis = "pub(super)")]
impl WordTtsMcp {
    #[tool(
        name = "wordtts_import_document",
        description = "Upload and parse a DOCX or XLSX into a new WordTTS job. Use the returned job_id for generation and entry.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn import_document(
        &self,
        Parameters(args): Parameters<ImportDocument>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let (filename, upload) =
                        args.document.open(api.local_files, MAX_UPLOAD_BYTES)?;
                    let job: Job = upload.send(&api, "/jobs", ("filename", &filename))?;
                    Ok(json!({ "job": job_info(&job) }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_import_recordings",
        description = "Import an existing ZIP of recordings for a WordTTS draft as an alternative to synthesis. Poll wordtts_get_recording_import for matching and publication.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn import_recordings(
        &self,
        Parameters(args): Parameters<ImportRecordings>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    let (name, upload) = args
                        .archive
                        .open(api.local_files, MAX_RECORDING_TOTAL_BYTES)?;
                    if Path::new(&name)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_none_or(|ext| !ext.eq_ignore_ascii_case("zip"))
                    {
                        return Err(ToolError::invalid("请选择 ZIP 录音压缩包"));
                    }
                    upload.send::<RecordingImport>(
                        &api,
                        &format!("/jobs/{}/audio-import", args.job_id),
                        ("expected_version", &args.expected_version.to_string()),
                    )
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_get_recording_import",
        description = "Read existing-recording import progress, matching problems and completion.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_recording_import(
        &self,
        Parameters(args): Parameters<RecordingBatch>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.get::<RecordingImport>(&format!(
                        "/jobs/{}/audio-import/{}",
                        args.job_id, args.batch_id
                    ))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_close_recording_import",
        description = "Cancel an active recording import or release the progress of a finished batch.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn close_recording_import(
        &self,
        Parameters(args): Parameters<RecordingBatch>,
    ) -> CallToolResult {
        reply(
            self.backend
                .call(move |api| {
                    api.delete(&format!(
                        "/jobs/{}/audio-import/{}",
                        args.job_id, args.batch_id
                    ))?;
                    Ok(json!({ "batch_id": args.batch_id, "closed": true }))
                })
                .await,
        )
    }

    #[tool(
        name = "wordtts_download_audio",
        description = "Retrieve an MP3 clip or the delivery ZIP. Save a complete file through stdio, page through Base64 chunks, or stream the returned api_path with the backend token.",
        annotations(destructive_hint = false, open_world_hint = false)
    )]
    async fn download_audio(&self, Parameters(args): Parameters<DownloadAudio>) -> CallToolResult {
        reply(self.backend.call(move |api| download(&api, args)).await)
    }
}

fn download(api: &Api, args: DownloadAudio) -> ToolResult<Value> {
    let path = format!("/jobs/{}", args.job_id);
    let generation = match args.generation {
        Some(generation) => generation,
        None if args.offset == 0 => api.get::<Job>(&path)?.generation,
        None => return Err(ToolError::invalid("继续读取时请提供上一段的 generation")),
    };
    let resource_path = match args.segment_id {
        Some(id) => format!("{path}/audio/{id}?generation={generation}"),
        None => format!("{path}/export?generation={generation}"),
    };
    let query = match &args.destination {
        Some(destination) => {
            local_path(destination, api.local_files)?;
            if args.offset != 0 || args.length.is_some() {
                return Err(ToolError::invalid("保存完整文件时请省略 offset 与 length"));
            }
            resource_path.clone()
        }
        None => {
            let length = args.length.unwrap_or(64 * 1024);
            if !(1..=MAX_CHUNK_BYTES).contains(&length) {
                return Err(ToolError::invalid("单次读取应为 1 至 1048576 字节"));
            }
            format!("{resource_path}&offset={}&length={length}", args.offset)
        }
    };
    let mut response = api.get_file(&query)?;
    let headers = response.headers();
    let total_bytes = read_size(headers, crate::ARTIFACT_BYTES_HEADER)?;
    let length = read_size(headers, header::CONTENT_LENGTH.as_str())?;
    let mime_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|mime| mime.to_str().ok())
        .ok_or_else(|| ToolError::internal("下载响应缺少文件类型"))?
        .to_owned();
    let mut result = json!({
        "job_id": args.job_id, "segment_id": args.segment_id, "generation": generation,
        "mime_type": mime_type, "total_bytes": total_bytes, "api_path": format!("/api/v1{resource_path}"),
    });
    let mut reader = response.body_mut().as_reader();
    if let Some(destination) = args.destination {
        save_file(&mut reader, &destination, length)?;
        result["destination"] = json!(destination);
    } else {
        let mut bytes = Vec::new();
        reader
            .take(MAX_CHUNK_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(ToolError::internal)?;
        if bytes.len() as u64 != length || length > MAX_CHUNK_BYTES {
            return Err(ToolError::internal("下载的数据长度不一致"));
        }
        let end = args.offset.saturating_add(length);
        result["offset"] = json!(args.offset);
        result["next_offset"] = json!((end < total_bytes).then_some(end));
        result["data"] = json!(STANDARD.encode(bytes));
    }
    Ok(result)
}

fn read_size(headers: &HeaderMap, name: &str) -> ToolResult<u64> {
    headers
        .get(name)
        .and_then(|bytes| bytes.to_str().ok())
        .and_then(|bytes| bytes.parse().ok())
        .ok_or_else(|| ToolError::internal("下载响应缺少文件大小"))
}

fn save_file(reader: &mut impl Read, destination: &Path, length: u64) -> ToolResult<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| ToolError::invalid("请选择文件保存位置"))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| ToolError::invalid("无法写入指定的保存目录"))?;
    let written = io::copy(reader, &mut staged).map_err(ToolError::internal)?;
    if written != length {
        return Err(ToolError::internal("保存的文件长度不一致"));
    }
    staged.persist_noclobber(destination).map_err(|error| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            ToolError::new("destination_exists", "目标文件已存在，请选择新的文件名")
        } else {
            ToolError::internal(error.error)
        }
    })?;
    Ok(())
}
