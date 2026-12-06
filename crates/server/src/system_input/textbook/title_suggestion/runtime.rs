use std::env;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wordtts_protocol::Language;

use crate::browser::ManagedProcess;
use crate::error::ServiceError;

static INFERENCE: Mutex<()> = Mutex::new(());
const MODEL_FILE: &str = "hy-mt3-1.8b.gguf";
const MODEL_SIZE: u64 = 1_348_432_160;
const SERVER_FILE: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

pub(super) fn translate(
    root: &Path,
    source: &str,
    language: Language,
) -> Result<String, ServiceError> {
    let directory = root.join("title-translation");
    let server = directory.join(SERVER_FILE);
    let model = directory.join(MODEL_FILE);
    if !server.is_file() || !model.is_file() {
        return Err(ServiceError::conflict(
            "乐学目录没有匹配译名，本机课名翻译扩展尚未配置",
        ));
    }
    if !model
        .metadata()
        .is_ok_and(|metadata| metadata.len() == MODEL_SIZE)
    {
        return Err(ServiceError::conflict(
            "课名翻译需要完整的 Hy-MT3 1.8B Q4_K_M 模型文件",
        ));
    }
    let _guard = INFERENCE
        .try_lock()
        .map_err(|_| ServiceError::conflict("正在生成其他课名的译稿，请稍后重试"))?;
    let language = match language {
        Language::Chinese => "简体中文",
        Language::English => "英文",
    };
    let prompt = format!("将下方的课文标题翻译为{language}，只输出译文。\n{source}");
    infer(&server, &model, &prompt).map_err(|error| {
        eprintln!("离线课名翻译失败：{error:#}");
        ServiceError::conflict("本机课名翻译暂不可用，请重试或手动填写")
    })
}

fn infer(server: &Path, model: &Path, prompt: &str) -> Result<String> {
    let directory = tempfile::tempdir()?;
    let key_file = directory.path().join("key");
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    writeln!(crate::store::private_file(&key_file)?, "{key}")?;
    let reservation = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let address = reservation.local_addr()?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_millis(500)))
        .timeout_global(Some(Duration::from_secs(25)))
        .build()
        .new_agent();
    let mut command = Command::new(server);
    command
        .args(["--host", "127.0.0.1", "--port", &address.port().to_string()])
        .arg("--api-key-file")
        .arg(key_file)
        .arg("-m")
        .arg(model)
        .args([
            "--no-webui",
            "--no-webui-mcp-proxy",
            "--jinja",
            "--ctx-size",
            "1024",
            "--parallel",
            "1",
            "--threads",
            "4",
            "--threads-batch",
            "4",
            "--no-mmproj",
            "--device",
            "none",
            "--n-gpu-layers",
            "0",
            "--no-kv-offload",
            "--no-op-offload",
            "--no-repack",
        ])
        .env_remove("LLAMA_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, _) in env::vars_os() {
        if key
            .to_str()
            .is_some_and(|name| name.starts_with("LLAMA_ARG_"))
        {
            command.env_remove(key);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    drop(reservation);
    let process = ManagedProcess::spawn(command).context("启动本机翻译运行时")?;
    let root = format!("http://{address}");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        ensure!(process.running(), "本机翻译运行时提前结束");
        if agent
            .get(format!("{root}/health"))
            .config()
            .timeout_global(Some(Duration::from_millis(400)))
            .build()
            .call()
            .is_ok()
        {
            break;
        }
        ensure!(Instant::now() < deadline, "本机翻译模型加载超时");
        thread::sleep(Duration::from_millis(75));
    }
    #[derive(Deserialize)]
    struct Chat {
        choices: Vec<Choice>,
    }
    #[derive(Deserialize)]
    struct Choice {
        finish_reason: String,
        message: Message,
    }
    #[derive(Deserialize)]
    struct Message {
        content: String,
    }
    let chat: Chat = agent
        .post(format!("{root}/v1/chat/completions"))
        .header("Authorization", format!("Bearer {key}"))
        .send_json(json!({
            "messages": [{"role": "user", "content": prompt}],
            "temperature": 0, "seed": 102, "max_tokens": 64, "stream": false,
        }))?
        .into_body()
        .with_config()
        .limit(16 * 1024)
        .read_json()?;
    let choice = chat
        .choices
        .into_iter()
        .next()
        .context("本机翻译未返回结果")?;
    ensure!(choice.finish_reason == "stop", "本机翻译结果不完整");
    Ok(choice.message.content)
}
