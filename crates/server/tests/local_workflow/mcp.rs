use std::io::{BufRead, BufReader, Write};
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use wordtts_protocol::{InputRunStatus, InputUnitStatus, SystemInputState};

use super::*;

const LEGACY: &str = "2025-11-25";
const MODERN: &str = "2026-07-28";

#[test]
fn mcp_http_requires_auth_and_accepts_both_protocol_versions() -> Result<()> {
    let server = Server::start()?;
    let init = initialize();
    assert_eq!(
        http(&server, &init, LEGACY, None, None)?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http(
            &server,
            &init,
            LEGACY,
            Some(&server.auth()),
            Some("https://other.example")
        )?
        .status(),
        StatusCode::FORBIDDEN
    );
    let init = result(http_rpc(&server, &init, LEGACY)?)?;
    assert_eq!(init["protocolVersion"], LEGACY);
    assert_eq!(init["serverInfo"]["name"], "wordtts");
    let list = request(2, "tools/list", json!({}));
    let legacy = result(http_rpc(&server, &list, LEGACY)?)?;
    let list = request(
        2,
        "tools/list",
        json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": MODERN,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "wordtts-test", "version": "1"}
            }
        }),
    );
    let modern = result(http_rpc(&server, &list, MODERN)?)?;
    for tools in [legacy, modern] {
        let tools = tools["tools"].as_array().context("missing tool list")?;
        for name in [
            "wordtts_import_document",
            "wordtts_start_workflow",
            "wordtts_check_speech",
            "wordtts_download_audio",
            "wordtts_prepare_input",
            "wordtts_run_input",
            "wordtts_reconcile_input",
        ] {
            let tool = tools
                .iter()
                .find(|tool| tool["name"] == name)
                .with_context(|| name)?;
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }

    let restricted = http_tool(
        &server,
        "wordtts_import_document",
        json!({
            "document":{"source":"file", "path":sample(XLSX)}
        }),
    )?;
    assert_eq!(tool_error(&restricted)?["code"], "invalid_input");
    let imported = tool_value(http_tool(
        &server,
        "wordtts_import_document",
        json!({
            "document":{"source":"base64", "filename":XLSX, "data": STANDARD.encode(fs::read(sample(XLSX))?)}
        }),
    )?)?;
    assert_eq!(imported["job"]["filename"], XLSX);
    assert_eq!(imported["job"]["entry_kind"], Value::Null);
    let planned = tool_value(http_tool(
        &server,
        "wordtts_start_workflow",
        json!({
            "job_id":imported["job"]["job_id"], "expected_version":imported["job"]["version"],
            "request_id":Uuid::new_v4(),"preview":true,"goal":"audio","intent":"fill_missing"
        }),
    )?)?;
    assert_eq!(planned["plan"]["plan_id"].as_str().unwrap().len(), 64);
    assert!(planned["plan"]["units"].as_array().unwrap().is_empty());
    let platform = http_tool(
        &server,
        "wordtts_start_workflow",
        json!({
            "job_id": imported["job"]["job_id"], "expected_version": imported["job"]["version"],
            "request_id": Uuid::new_v4(), "goal": "platform"
        }),
    )?;
    assert_eq!(tool_error(&platform)?["code"], "invalid_input");

    let options = tool_value(http_tool(
        &server,
        "wordtts_get_platform_catalog",
        json!({
            "catalog":"paper_options", "province_id":"440000"
        }),
    )?)?;
    assert_eq!(options["province"]["label"], "广东省");
    fs::write(
        server.directory.path().join("paper-template-catalog.json"),
        serde_json::to_vec(&json!({"synced_at":1, "templates":[{
            "id":"fixture-template", "label":"听后选择", "category":"question_practice", "enabled":true,
            "province":{"id":"广东省","label":"广东省"}
        }]}))?,
    )?;
    let templates = tool_value(http_tool(
        &server,
        "wordtts_get_platform_catalog",
        json!({
            "catalog":"paper_templates", "province_id":"440000"
        }),
    )?)?;
    assert_eq!(templates["templates"][0]["id"], "fixture-template");
    Ok(())
}

#[test]
fn mcp_shares_document_audio_input_plan_and_receipt_with_the_backend() -> Result<()> {
    let server = Server::start()?;
    let mut stdio = StdioMcp::open(&server)?;
    let doc = server.directory.path().join(DOCX);
    fs::write(&doc, textbook_docx("This sentence goes through MCP.")?)?;
    let imported = stdio.tool(
        "wordtts_import_document",
        json!({
            "document":{"source":"file", "path":doc}
        }),
    )?;
    assert_eq!(imported["job"]["entry_kind"], "textbook");
    let job_id: Uuid = serde_json::from_value(imported["job"]["job_id"].clone())?;
    let path = format!("/jobs/{job_id}");
    let job: Job = super::json(server.get(&path)?)?;
    assert_eq!(job.stage, Stage::Draft);

    let get = || -> Result<Value> {
        tool_value(http_tool(
            &server,
            "wordtts_get_status",
            json!({"job_id":job_id}),
        )?)
    };
    assert_eq!(get()?["generation_progress"]["version"], job.version);
    let recording = stdio.tool("wordtts_import_recordings", json!({
        "job_id": job_id, "expected_version": job.version,
        "archive":{"source":"base64", "filename":"sample.zip", "data": STANDARD.encode(recordings::test_archive("1.wav")?)}
    }))?;
    until(|| {
        let progress = stdio.tool(
            "wordtts_get_recording_import",
            json!({
                "job_id":job_id, "batch_id":recording["id"]
            }),
        )?;
        ensure!(progress["phase"] != "failed", "{progress}");
        Ok((progress["phase"] == "completed").then_some(()))
    })?;
    let ready: Job = super::json(server.get(&path)?)?;
    assert_eq!(ready.stage, Stage::Ready);

    let command = json!({
        "job_id":job_id, "expected_version":ready.version,
        "request_id":Uuid::new_v4(), "goal":"audio",
    });
    let run = stdio.tool("wordtts_start_workflow", command.clone())?;
    assert_eq!(run["workflow"]["run"]["id"], command["request_id"]);
    let completed = until(|| {
        let status = get()?;
        let run = &status["workflow"]["run"];
        ensure!(
            run["status"] != "waiting" && run["status"] != "failed",
            "{status}"
        );
        Ok((run["status"] == "completed").then_some(run.clone()))
    })?;
    assert_eq!(completed["finished_job_version"], ready.version);
    let repeated = stdio.tool("wordtts_start_workflow", command)?;
    assert_eq!(repeated["workflow"]["run"]["status"], "completed");

    let segment_id = ready.audio[0].segment_id;
    let first = tool_value(http_tool(
        &server,
        "wordtts_download_audio",
        json!({
            "job_id":job_id, "segment_id":segment_id, "length":1024
        }),
    )?)?;
    let next = tool_value(http_tool(
        &server,
        "wordtts_download_audio",
        json!({
            "job_id":job_id, "segment_id":segment_id, "offset":first["next_offset"],
            "generation":first["generation"]
        }),
    )?)?;
    assert_eq!(first["mime_type"], "audio/mpeg");
    assert_eq!(next["next_offset"], Value::Null);
    let mut bytes = decode_chunk(&first)?;
    bytes.extend(decode_chunk(&next)?);
    assert_eq!(
        Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        ready.audio[0].sha256.as_deref().unwrap()
    );
    let stale = http_tool(
        &server,
        "wordtts_download_audio",
        json!({
            "job_id":job_id, "segment_id":segment_id, "generation":ready.generation + 1
        }),
    )?;
    assert_eq!(tool_error(&stale)?["code"], "conflict");

    let destination = server.directory.path().join("delivery.zip");
    let archive = stdio.tool(
        "wordtts_download_audio",
        json!({
            "job_id":job_id, "generation":ready.generation, "destination":destination
        }),
    )?;
    assert_eq!(archive["mime_type"], "application/zip");
    let zip = zip::ZipArchive::new(fs::File::open(&destination)?)?;
    assert!(
        zip.file_names()
            .flatten()
            .any(|name| name.starts_with("音频/") && name.ends_with(".mp3"))
    );
    let duplicate = stdio.call(
        "wordtts_download_audio",
        json!({
            "job_id":job_id, "destination":destination
        }),
    )?;
    assert_eq!(tool_error(&duplicate)?["code"], "destination_exists");

    let stale = stdio.call(
        "wordtts_accept_audio",
        json!({
            "job_id":job_id, "expected_version":job.version
        }),
    )?;
    assert_eq!(tool_error(&stale)?["code"], "conflict");
    let accepted = stdio.tool(
        "wordtts_accept_audio",
        json!({
            "job_id":job_id, "expected_version":ready.version
        }),
    )?;
    assert_eq!(accepted["job"]["stage"], "accepted");
    let draft = stdio.tool("wordtts_get_textbook_draft", json!({"job_id":job_id}))?;
    let mut config = draft["config"].clone();
    let choices = [
        ("version", "人教版"),
        ("stage", "初中"),
        ("grade", "七年级"),
        ("volume", "上册"),
        ("unit", "第三单元"),
    ];
    for (key, label) in choices {
        config[key] = json!(label);
    }
    config["units"][0]["name_zh"] = json!("测试课文");
    config["units"][0]["name_en"] = json!("MCP lesson");
    config["units"][0]["lesson"] = json!("第一课时");
    let prepared: SystemInputState = serde_json::from_value(stdio.tool(
        "wordtts_prepare_input",
        json!({
            "job_id":job_id, "expected_version":accepted["job"]["version"],
            "target":{"kind":"textbook", "config":config}
        }),
    )?)?;
    assert_eq!(prepared.status, InputRunStatus::Ready);
    config["units"][0]["name_en"] = json!("Reviewed MCP lesson");
    let revision = json!({
        "job_id":job_id, "expected_version":accepted["job"]["version"],
        "expected_input_version":prepared.version, "target":{"kind":"textbook", "config":config}
    });
    let mut input: SystemInputState =
        serde_json::from_value(stdio.tool("wordtts_prepare_input", revision.clone())?)?;
    assert_eq!(input.version, prepared.version + 1);
    assert_eq!(input.run_id, prepared.run_id);
    assert_eq!(input.units[0].unit.segment_ids, [segment_id]);
    let obsolete = stdio.call("wordtts_prepare_input", revision)?;
    assert_eq!(tool_error(&obsolete)?["code"], "conflict");
    let stale = stdio.call(
        "wordtts_run_input",
        json!({
            "job_id":job_id, "expected_input_version":input.version + 1
        }),
    )?;
    assert_eq!(tool_error(&stale)?["code"], "conflict");

    // Reproduce an uncertain platform response using the test job's persisted state.
    input.status = InputRunStatus::Ambiguous;
    input.units[0].status = InputUnitStatus::NeedsReconcile;
    input.units[0].observed_record_id = Some("fixture-textbook-1".into());
    fs::write(
        server
            .directory
            .path()
            .join("jobs")
            .join(job_id.to_string())
            .join("system-input.json"),
        serde_json::to_vec(&input)?,
    )?;
    let receipt = stdio.tool("wordtts_reconcile_input", json!({
        "job_id":job_id, "expected_input_version":input.version, "unit_id":input.units[0].unit.id,
        "decision":{"action":"confirm_record", "external_record_id":"fixture-textbook-1"}
    }))?;
    assert_eq!(receipt["status"], "succeeded");
    let check = tool_value(http_tool(
        &server,
        "wordtts_get_input",
        json!({"job_id":job_id}),
    )?)?;
    assert_eq!(
        check["system_input"]["units"][0]["receipt"]["external_record_id"],
        "fixture-textbook-1"
    );
    assert_eq!(check["system_input"]["units"][0]["receipt"]["manual"], true);

    let catalog: serde_json::Map<_, _> = choices
        .into_iter()
        .chain([("lesson", "第一课时")])
        .map(|(key, label)| (key.to_string(), json!({"id":key, "label":label})))
        .collect();
    fs::write(
        server.directory.path().join("textbook-catalog.json"),
        serde_json::to_vec(&json!({"synced_at":1, "paths":[catalog]}))?,
    )?;
    seed_title_cache(server.directory.path())?;
    let platform = stdio.tool(
        "wordtts_start_workflow",
        json!({
            "job_id":job_id, "expected_version":accepted["job"]["version"],
            "request_id":Uuid::new_v4(), "goal":"platform"
        }),
    )?;
    let completed = until(|| {
        let status = get()?;
        let run = &status["workflow"]["run"];
        ensure!(
            run["status"] != "waiting" && run["status"] != "failed",
            "{status}"
        );
        Ok((run["status"] == "completed").then_some(status))
    })?;
    assert_eq!(completed["workflow"]["run"]["id"], platform["request_id"]);
    assert_eq!(completed["system_input"]["status"], "succeeded");
    assert_eq!(
        completed["workflow"]["run"]["finished_input_version"],
        receipt["version"]
    );
    Ok(())
}

fn decode_chunk(chunk: &Value) -> Result<Vec<u8>> {
    Ok(STANDARD.decode(chunk["data"].as_str().context("chunk missing data")?)?)
}

fn initialize() -> Value {
    request(
        1,
        "initialize",
        json!({
            "protocolVersion":LEGACY, "capabilities":{}, "clientInfo":{"name":"wordtts-test", "version":"1"}
        }),
    )
}

fn http(
    server: &Server,
    body: &Value,
    version: &str,
    auth: Option<&str>,
    origin: Option<&str>,
) -> Result<Response<Body>> {
    let mut request = server
        .agent
        .post(format!(
            "http://{}/mcp",
            server.endpoint.as_ref().unwrap().address
        ))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version);
    if version == MODERN {
        request = request.header(
            "Mcp-Method",
            body["method"].as_str().context("missing method")?,
        );
        if let Some(name) = body["params"]["name"].as_str() {
            request = request.header("Mcp-Name", name);
        }
    }
    if let Some(auth) = auth {
        request = request.header("Authorization", auth);
    }
    if let Some(origin) = origin {
        request = request.header("Origin", origin);
    }
    Ok(request.send_json(body)?)
}

fn http_rpc(server: &Server, body: &Value, version: &str) -> Result<Value> {
    let response = http(server, body, version, Some(&server.auth()), None)?;
    let status = response.status();
    let text = response.into_body().read_to_string()?;
    ensure!(
        status == StatusCode::OK,
        "{version} {} failed ({status}): {text}",
        body["method"]
    );
    Ok(serde_json::from_str(&text)?)
}

fn http_tool(server: &Server, name: &str, arguments: Value) -> Result<Value> {
    result(http_rpc(server, &call(3, name, arguments), LEGACY)?)
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    request(
        id,
        "tools/call",
        json!({"name":name, "arguments":arguments}),
    )
}

fn result(mut envelope: Value) -> Result<Value> {
    ensure!(envelope["error"].is_null(), "MCP error: {envelope}");
    Ok(envelope["result"].take())
}

fn tool_value(mut result: Value) -> Result<Value> {
    ensure!(result["isError"] != true, "tool error: {result}");
    ensure!(
        result["structuredContent"].is_object(),
        "missing tool result: {result}"
    );
    Ok(result["structuredContent"].take())
}

fn tool_error(result: &Value) -> Result<&Value> {
    ensure!(result["isError"] == true, "expected tool error: {result}");
    Ok(&result["structuredContent"])
}

struct StdioMcp {
    process: Child,
    input: ChildStdin,
    output: Receiver<Result<Value>>,
}

impl StdioMcp {
    fn open(server: &Server) -> Result<Self> {
        let mut process = Command::new(env!("CARGO_BIN_EXE_wordtts-server"))
            .arg("--mcp-stdio")
            .env("WORDTTS_DATA_DIR", server.directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = process.stdout.take().context("missing MCP stdout")?;
        let input = process.stdin.take().context("missing MCP stdin")?;
        let (send, output_rx) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let value = line
                    .map_err(anyhow::Error::from)
                    .and_then(|line| serde_json::from_str(&line).map_err(Into::into));
                if send.send(value).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Self {
            process,
            input,
            output: output_rx,
        };
        mcp.send(&initialize())?;
        assert_eq!(result(mcp.receive()?)?["protocolVersion"], LEGACY);
        mcp.send(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?;
        Ok(mcp)
    }

    fn send(&mut self, value: &Value) -> Result<()> {
        writeln!(self.input, "{value}")?;
        self.input.flush()?;
        Ok(())
    }

    fn receive(&self) -> Result<Value> {
        self.output
            .recv_timeout(Duration::from_secs(45))
            .context("MCP reply timeout")?
    }

    fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.send(&call(2, name, arguments))?;
        result(self.receive()?)
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        tool_value(self.call(name, arguments)?)
    }
}

impl Drop for StdioMcp {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
