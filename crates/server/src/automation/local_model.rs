//! 导入模型的本机推理：启动 llama-server，按训练时的提示格式给出建议或译稿。

use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wordtts_protocol::Language;

use super::model;
use super::runtime;
use super::suggestions::{Answer, Decider, Task};
use crate::browser::ManagedProcess;
use crate::error::ServiceError;

static SLOT: Mutex<()> = Mutex::new(());

pub(super) fn exclusive() -> Result<MutexGuard<'static, ()>, ServiceError> {
    SLOT.try_lock()
        .map_err(|_| ServiceError::conflict("正在使用本机模型，请稍后重试"))
}

pub(super) struct LocalModel {
    _slot: MutexGuard<'static, ()>,
    _process: ManagedProcess,
    base: String,
    key: String,
    agent: ureq::Agent,
}

impl LocalModel {
    pub(super) fn start(root: &Path) -> Result<Self, ServiceError> {
        let slot = exclusive()?;
        if !model::installed(root) {
            return Err(ServiceError::conflict(model::MODEL_REQUIRED));
        }
        let executable = runtime::ensure(root)?;
        let model_file = model::path(root);
        launch(slot, &executable, &model_file).map_err(|error| {
            eprintln!("本机模型启动失败：{error:#}");
            ServiceError::conflict("本机模型暂不可用，请重试")
        })
    }

    fn infer(&self, prompt: &str, max_tokens: u32, grammar: Option<String>) -> Result<String> {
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
        let mut payload = json!({
            "messages": [{"role": "user", "content": prompt}],
            "temperature": 0, "seed": 60317, "max_tokens": max_tokens,
            "cache_prompt": false,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let constrained = grammar.is_some();
        if let Some(grammar) = grammar {
            payload["grammar"] = grammar.into();
        }
        let chat: Chat = self
            .agent
            .post(format!("{}/v1/chat/completions", self.base))
            .header("Authorization", format!("Bearer {}", self.key))
            .send_json(payload)?
            .into_body()
            .with_config()
            .limit(16 * 1024)
            .read_json()?;
        let choice = chat
            .choices
            .into_iter()
            .next()
            .context("本机模型未返回结果")?;
        // 单 token 的约束输出会以 length 结束，内容仍由语法保证只含一个字母。
        ensure!(
            constrained || choice.finish_reason == "stop",
            "本机模型输出不完整"
        );
        Ok(choice.message.content)
    }
}

impl Decider for LocalModel {
    fn choose(
        &self,
        task: Task,
        evidence: &str,
        options: &[&str],
        sync: bool,
    ) -> Result<Answer, ServiceError> {
        if options.is_empty() || options.len() > 8 {
            return Err(ServiceError::invalid("候选数量无效"));
        }
        let (prompt, letters) = render(task, evidence, options, sync);
        let content = self
            .infer(&prompt, 1, Some(format!("root ::= [{letters}]")))
            .map_err(|error| {
                eprintln!("本机模型建议失败：{error:#}");
                ServiceError::conflict("本机模型推理失败，请重试")
            })?;
        let content = content.trim();
        let mut chars = content.chars();
        let letter = match (chars.next(), chars.next()) {
            (Some(letter), None) => letter,
            _ => return Err(ServiceError::conflict("本机模型推理失败，请重试")),
        };
        if letter == 'U' {
            return Ok(Answer::Unsure);
        }
        if letter == 'S' && sync {
            return Ok(Answer::Sync);
        }
        let index = (letter as u32).wrapping_sub('A' as u32) as usize;
        if letter >= 'A' && index < options.len() {
            Ok(Answer::Option(index))
        } else {
            Err(ServiceError::conflict("本机模型推理失败，请重试"))
        }
    }
}

pub(crate) fn translate(
    root: &Path,
    source: &str,
    language: Language,
) -> Result<String, ServiceError> {
    let session = LocalModel::start(root)?;
    // 两种指令在 74 组乐学真实课名上实测各占优一个方向：中译英用旧版指令
    // （完全命中 16 对 13），英译中用续训指令（16 对 11）。
    let prompt = match language {
        Language::English => format!(
            "把这条英语教材的课名译成英文。保留作品名和作者信息，只输出课名。\n课名：{source}"
        ),
        Language::Chinese => format!(
            "把教材或读物课名翻译成简体中文。保留人物、数字和标点语气，只写译文。\n课名：{source}"
        ),
    };
    session
        .infer(&prompt, 72, None)
        .map(|content| {
            content
                .trim()
                .trim_matches(['"', '“', '”'])
                .trim()
                .to_owned()
        })
        .map_err(|error| {
            eprintln!("本机课名翻译失败：{error:#}");
            ServiceError::conflict("本机课名翻译暂不可用，请重试或手动填写")
        })
}

fn launch(slot: MutexGuard<'static, ()>, executable: &Path, model: &Path) -> Result<LocalModel> {
    let directory = tempfile::tempdir()?;
    let key_file = directory.path().join("key");
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    writeln!(crate::store::private_file(&key_file)?, "{key}")?;
    let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = reservation.local_addr()?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_millis(500)))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let mut command = Command::new(executable);
    command
        .args(["--host", "127.0.0.1", "--port", &address.port().to_string()])
        .arg("--api-key-file")
        .arg(&key_file)
        .arg("-m")
        .arg(model)
        .args([
            "--no-webui",
            "--no-webui-mcp-proxy",
            "--jinja",
            "--reasoning",
            "off",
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
    for (key, _) in std::env::vars_os() {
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
    let process = ManagedProcess::spawn(command).context("启动本机模型运行时")?;
    let base = format!("http://{address}");
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        ensure!(process.running(), "本机模型运行时提前结束");
        if agent
            .get(format!("{base}/health"))
            .header("Authorization", format!("Bearer {key}"))
            .config()
            .timeout_global(Some(Duration::from_millis(400)))
            .build()
            .call()
            .is_ok()
        {
            break;
        }
        ensure!(Instant::now() < deadline, "本机模型加载超时");
        std::thread::sleep(Duration::from_millis(75));
    }
    Ok(LocalModel {
        _slot: slot,
        _process: process,
        base,
        key,
        agent,
    })
}

fn render(task: Task, evidence: &str, options: &[&str], sync: bool) -> (String, String) {
    let instruction = match task {
        Task::Voice => {
            "判断目标说话者的配音性别。把人物描述归给正确的人。单凭台词提及别人、配音演员的称谓或有矛盾的资料无法判断。只有姓名时，常用性别不明确就待确认。"
        }
        Task::City => {
            "填写试卷适用的地级市。以文稿的考区或明确的录入要求为准。正文地点、作者驻地和旧记录不能单独确定考区。"
        }
        Task::Grade => {
            "填写试卷面向的一个年级。检查文件名、题头或明确的录入要求。理解汉字、阿拉伯数字、G 和 Grade 简写。若写了不同年级且没有哪一项适用的依据，待确认。"
        }
        Task::PaperCategory => {
            "判断文稿是完整的听说考试还是单一题型专项。综合多个不同题型的大题应选择听说考试；只有一种题型且标题指向专项时选择题型专项。依据标题和已解析的大题，不要把正文里的地点或普通练习提示当成考试类型。"
        }
        Task::PaperType => {
            "判断试卷类型。标题包含期末时选期末模拟题；明确的单元名、U数字或Unit数字表示单元测试题；阶段、期中、月考和周测表示阶段测试题。没有更具体证据时选通用的阶段测试题。"
        }
        Task::PaperTemplate => {
            "从已按地区、年级和题型筛选的候选中，选择最适合这份文稿的乐学模板。结合文稿标题、教材册别单元和题型结构。若候选仍无法区分，选择U。"
        }
    };
    let mut lines = vec![
        instruction.to_owned(),
        evidence.trim().to_owned(),
        "当前可选项".to_owned(),
    ];
    let letters: Vec<char> = (0..options.len())
        .map(|index| (b'A' + index as u8) as char)
        .collect();
    for (letter, option) in letters.iter().zip(options) {
        lines.push(format!("{letter}. {option}"));
    }
    lines.push("U. 信息不足或有歧义，待确认".into());
    if sync {
        lines.push("S. 范围明确，目录缺项，先同步".into());
    }
    lines.push("只输出一个选项字母。".into());
    let mut grammar = letters;
    grammar.push('U');
    if sync {
        grammar.push('S');
    }
    (lines.join("\n"), grammar.into_iter().collect())
}
