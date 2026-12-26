//! 导入模型的本机推理：判定模型读候选字母的 logits，翻译模型按训练格式生成译稿。

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, VecDeque};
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

use super::decision_readout::{CONTEXT_TOKENS, Readout};
use super::model::{self, Identity, Slot};
use super::runtime;
use super::suggestions::{Decider, Inference, Input};
use crate::browser::ManagedProcess;
use crate::error::ServiceError;
use crate::store::{FileRevision, Store, file_revision};

static SLOT_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
pub(super) static TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn exclusive() -> Result<MutexGuard<'static, ()>, ServiceError> {
    SLOT_LOCK
        .try_lock()
        .map_err(|_| ServiceError::conflict("正在使用本机模型，请稍后重试"))
}

pub(super) fn self_test(root: &Path, slot: Slot, file: &Path) -> Result<(), ServiceError> {
    let guard = exclusive()?;
    let runtime = runtime::ensure(root)?;
    let session = launch(guard, slot, &runtime, file).map_err(|error| {
        ServiceError::conflict(format!("模型启动自检失败，原模型未替换 · {error}"))
    })?;
    match slot {
        Slot::Decision => {
            let case = Input::new(
                super::decision_readout::Task::Voice,
                "Tom: Hello!",
                [("male", "男声"), ("female", "女声")],
            )
            .expect("valid model probe");
            session
                .readout(&mut HashMap::new())
                .choose(&case)
                .map_err(|e| {
                    ServiceError::conflict(format!("判定自检失败，原模型未替换 · {}", e.message))
                })?;
        }
        Slot::Translation => {
            let result = session
                .infer("把教材课名翻译成简体中文，只输出译文。A Little Bridge", 72)
                .map_err(|error| {
                    ServiceError::conflict(format!("翻译自检失败，原模型未替换 · {error}"))
                })?;
            if !result.chars().any(|c| ('一'..='鿿').contains(&c)) {
                return Err(ServiceError::conflict("翻译自检未返回中文，原模型未替换"));
            }
        }
    }
    Ok(())
}

pub(super) struct LocalModel {
    // 字段按声明顺序析构。等子进程退出后，下一种模型才可以启动。
    _process: ManagedProcess,
    _guard: MutexGuard<'static, ()>,
    base: String,
    key: String,
    agent: ureq::Agent,
}

impl LocalModel {
    fn start(store: &Store, slot: Slot) -> Result<(Self, Identity), ServiceError> {
        let guard = SLOT_LOCK
            .lock()
            .map_err(|_| ServiceError::conflict("本机模型运行时暂不可用，请重启后重试"))?;
        let model_file = model::path(&store.root, slot);
        if model::validate(&model_file, slot).is_err() {
            return Err(ServiceError::conflict(match slot {
                Slot::Decision => model::MODEL_REQUIRED,
                Slot::Translation => model::TRANSLATION_REQUIRED,
            }));
        }
        let identity = model::identity(store, slot)?;
        let executable = runtime::ensure(&store.root)?;
        let session = launch(guard, slot, &executable, &model_file).map_err(|error| {
            eprintln!("本机模型启动失败：{error:#}");
            ServiceError::conflict("本机模型暂不可用，请重试")
        })?;
        Ok((session, identity))
    }

    pub(super) fn for_evaluation(executable: &Path, model: &Path) -> Result<Self> {
        let guard = exclusive().map_err(|error| anyhow::anyhow!("{error}"))?;
        launch(guard, Slot::Decision, executable, model)
    }

    pub(super) fn readout<'a>(&'a self, ids: &'a mut HashMap<u8, u32>) -> Readout<'a> {
        Readout::new(&self.agent, &self.base, &self.key, ids)
    }

    fn infer(&self, prompt: &str, max_tokens: u32) -> Result<String> {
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
        let payload = json!({
            "messages": [{"role": "user", "content": prompt}],
            "temperature": 0, "seed": 60317, "max_tokens": max_tokens,
            "cache_prompt": false,
            "chat_template_kwargs": {"enable_thinking": false},
        });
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
        ensure!(choice.finish_reason == "stop", "本机模型输出不完整");
        Ok(choice.message.content)
    }
}

const CACHED_ANSWERS: usize = 256;

/// 按模型文件版本缓存判定和译名。预览和采用建议使用同一个推理结果。
#[derive(Default)]
pub(crate) struct ModelAnswers {
    decisions: Mutex<VecDeque<(FileRevision, Input, Inference)>>,
    translations: Mutex<VecDeque<(FileRevision, Language, String, Translation)>>,
}

pub(super) struct DecisionModel<'a> {
    store: &'a Store,
    session: OnceCell<Result<(LocalModel, Identity), String>>,
    letter_ids: RefCell<HashMap<u8, u32>>,
}

impl<'a> DecisionModel<'a> {
    pub(super) fn available(store: &'a Store) -> Option<Self> {
        model::installed(&store.root, Slot::Decision).then(|| Self {
            store,
            session: OnceCell::new(),
            letter_ids: RefCell::default(),
        })
    }
}

impl Decider for DecisionModel<'_> {
    fn choose(&self, input: &Input) -> Result<Inference, ServiceError> {
        let path = model::path(&self.store.root, Slot::Decision);
        let cache = &self.store.model_answers.decisions;
        if let Some(revision) = file_revision(&path)
            && let Some((_, _, answer)) = cache
                .lock()
                .unwrap()
                .iter()
                .find(|(file, previous, _)| *file == revision && previous == input)
        {
            return Ok(answer.clone());
        }
        let (session, identity) = self
            .session
            .get_or_init(|| {
                LocalModel::start(self.store, Slot::Decision).map_err(|error| error.message)
            })
            .as_ref()
            .map_err(|message| ServiceError::conflict(message.clone()))?;
        let mut letter_ids = self.letter_ids.borrow_mut();
        let answer = session.readout(&mut letter_ids).choose(input)?;
        check_revision(&path, identity)?;
        let inference = Inference {
            answer,
            model_sha256: identity.sha256.clone(),
        };
        let mut answers = cache.lock().unwrap();
        if answers.len() == CACHED_ANSWERS {
            answers.pop_front();
        }
        answers.push_back((identity.revision, input.clone(), inference.clone()));
        Ok(inference)
    }
}

#[derive(Clone)]
pub(crate) struct Translation {
    pub(crate) text: String,
    pub(crate) model_sha256: String,
}

/// 复用同一个本机翻译会话处理一批未命中缓存的课名，避免逐条启停 `llama-server`。
pub(crate) struct TranslationModel<'a> {
    store: &'a Store,
    session: OnceCell<Result<(LocalModel, Identity), String>>,
}

impl<'a> TranslationModel<'a> {
    pub(crate) fn new(store: &'a Store) -> Self {
        Self {
            store,
            session: OnceCell::new(),
        }
    }

    pub(crate) fn translate(
        &self,
        source: &str,
        language: Language,
    ) -> Result<Translation, ServiceError> {
        let path = model::path(&self.store.root, Slot::Translation);
        let cache = &self.store.model_answers.translations;
        if let Some(revision) = file_revision(&path)
            && let Some((_, _, _, result)) = cache
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .find(|(file, target, title, _)| {
                    *file == revision && *target == language && title == source
                })
        {
            return Ok(result.clone());
        }
        let (session, identity) = self
            .session
            .get_or_init(|| {
                LocalModel::start(self.store, Slot::Translation).map_err(|error| error.message)
            })
            .as_ref()
            .map_err(|message| ServiceError::conflict(message.clone()))?;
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
        let text = session
            .infer(&prompt, 72)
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
            })?;
        check_revision(&path, identity)?;
        let result = Translation {
            text,
            model_sha256: identity.sha256.clone(),
        };
        let mut answers = cache.lock().unwrap_or_else(|error| error.into_inner());
        if answers.len() == CACHED_ANSWERS {
            answers.pop_front();
        }
        answers.push_back((identity.revision, language, source.into(), result.clone()));
        Ok(result)
    }
}

pub(crate) fn translate(
    store: &Store,
    source: &str,
    language: Language,
) -> Result<Translation, ServiceError> {
    TranslationModel::new(store).translate(source, language)
}

#[allow(dead_code)]
pub(crate) fn translate_batch(
    store: &Store,
    items: &[(&str, Language)],
) -> Result<Vec<Translation>, ServiceError> {
    let model = TranslationModel::new(store);
    items
        .iter()
        .map(|&(source, language)| model.translate(source, language))
        .collect()
}

fn check_revision(path: &Path, identity: &Identity) -> Result<(), ServiceError> {
    if file_revision(path) != Some(identity.revision) {
        return Err(ServiceError::conflict("本机模型文件已变更，请重试"));
    }
    Ok(())
}

fn launch(
    guard: MutexGuard<'static, ()>,
    slot: Slot,
    executable: &Path,
    model: &Path,
) -> Result<LocalModel> {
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
    let context_size = match slot {
        Slot::Decision => CONTEXT_TOKENS,
        Slot::Translation => 1024,
    }
    .to_string();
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
            "--ctx-size",
            &context_size,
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
        ]);
    // 判定模型走原生补全端点读 logits；翻译模型需要聊天模板生成译稿。
    if slot == Slot::Translation {
        command.args(["--jinja", "--reasoning", "off"]);
    }
    command
        .env_remove("LLAMA_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("LLAMA_ARG_"))
        {
            command.env_remove(name);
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
        _process: process,
        _guard: guard,
        base,
        key,
        agent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_acquires_exclusive_lock_before_ensuring_runtime() -> Result<()> {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let dir = tempfile::tempdir()?;
        let _held = SLOT_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let error = self_test(
            dir.path(),
            Slot::Translation,
            &dir.path().join("missing.gguf"),
        )
        .expect_err("持锁时自检应在准备运行时前立即返回冲突");
        assert!(
            error.message.contains("正在使用本机模型"),
            "{}",
            error.message
        );
        assert!(
            !dir.path().join("runtime").exists(),
            "持锁时不应触发运行时下载或目录变更"
        );
        Ok(())
    }

    #[test]
    fn translate_batch_reuses_cached_entries_without_starting_runtime() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().to_path_buf())?;
        let path = model::path(&store.root, Slot::Translation);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, b"fixture")?;
        let revision = file_revision(&path).context("缺少文件修订号")?;
        {
            let mut cache = store
                .model_answers
                .translations
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            cache.push_back((
                revision,
                Language::Chinese,
                "A Little Bridge".into(),
                Translation {
                    text: "一座小桥".into(),
                    model_sha256: "sha-1".into(),
                },
            ));
            cache.push_back((
                revision,
                Language::English,
                "春天的故事".into(),
                Translation {
                    text: "Story of Spring".into(),
                    model_sha256: "sha-1".into(),
                },
            ));
        }
        let results = translate_batch(
            &store,
            &[
                ("A Little Bridge", Language::Chinese),
                ("春天的故事", Language::English),
            ],
        )?;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].text, "一座小桥");
        assert_eq!(results[1].text, "Story of Spring");
        Ok(())
    }
}
