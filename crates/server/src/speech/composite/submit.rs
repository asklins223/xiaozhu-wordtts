//! 多人配音作品编排：提交整批作品并下载合并音频。
//!
//! 逐条生成路径已删除；所有音频都来自“整批提交 → 2 秒停顿切割”。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::page;
use super::plan::Work;
use crate::store::{Store, read_json, write_json};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PendingWork {
    works_id: String,
    #[serde(default)]
    submission_uncertain: bool,
}

fn pending_path(root: &Path) -> PathBuf {
    root.join("xunfei-composite-pending.json")
}

fn load_pending(root: &Path) -> Result<BTreeMap<String, PendingWork>> {
    let path = pending_path(root);
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    read_json(&path).context("无法读取讯飞待提交记录，已停止以避免重复计费")
}

fn save_pending(root: &Path, pending: &BTreeMap<String, PendingWork>) -> Result<()> {
    if pending.is_empty() {
        match fs::remove_file(pending_path(root)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("无法清理讯飞待提交记录"),
        }
    } else {
        write_json(&pending_path(root), pending)
    }
}

pub(crate) fn submission_key(job_id: Uuid, generation: u64, work: &Work) -> String {
    let mut hash = Sha256::new();
    hash.update(job_id.as_bytes());
    hash.update(generation.to_le_bytes());
    for item in &work.items {
        hash.update(item.segment_id.to_le_bytes());
        for row in &item.rows {
            hash.update(row.text.as_bytes());
            hash.update([0]);
            hash.update(row.label.as_bytes());
            hash.update([0]);
            hash.update(row.voice_id.as_bytes());
            hash.update([0]);
            hash.update(row.voice_name.as_bytes());
            hash.update([0]);
            hash.update(format!("{:?}", row.params).as_bytes());
        }
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn clear_pending(root: &Path, work_ids: &[String]) -> Result<()> {
    if work_ids.is_empty() {
        return Ok(());
    }
    let mut pending = load_pending(root)?;
    for work_id in work_ids {
        pending.remove(work_id);
    }
    save_pending(root, &pending)
}

pub(crate) struct MergedWork {
    pub audio: Option<PathBuf>,
    pub error: Option<String>,
}

/// 页面提交/下载的可复现失败最多重试三次，指数退避；已点击生成但未拿到
/// worksId 的错误不允许自动重试，避免重复计费。
fn with_retries<T>(
    attempts: usize,
    backoff: Duration,
    mut op: impl FnMut(usize) -> Result<T>,
) -> Result<T> {
    let attempts = attempts.max(1);
    let mut last = None;
    for attempt in 1..=attempts {
        match op(attempt) {
            Ok(value) => return Ok(value),
            Err(error) => {
                if uncertain_submission(&error) || attempt == attempts {
                    return Err(error);
                }
                last = Some(error);
                std::thread::sleep(backoff * attempt as u32);
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("重试未执行")))
}

fn uncertain_submission(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("请勿直接重复提交") || text.contains("未确认 worksId")
}

fn retryable_prepare(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    ["未加载", "尚未就绪", "超时", "无法连接", "未找到音色卡片"]
        .iter()
        .any(|needle| text.contains(needle))
        && ![
            "选区",
            "标记",
            "回读不一致",
            "登录",
            "额度",
            "频控",
            "限流",
            "请勿",
            "未确认",
        ]
        .iter()
        .any(|needle| text.contains(needle))
}

/// 提交并下载所有合并作品；单个作品失败不阻断其它作品。
pub(crate) fn synthesize(
    store: &Store,
    job_id: Uuid,
    generation: u64,
    works: &[Work],
    merged_dir: &Path,
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<Vec<MergedWork>> {
    ensure!(!works.is_empty(), "没有需要生成的作品");
    fs::create_dir_all(merged_dir)?;
    let total = works.len();
    let root = store.root.clone();
    let mut results = Vec::with_capacity(total);
    let mut seen_works = HashSet::new();
    for (index, work) in works.iter().enumerate() {
        ensure!(active()?, "已停止生成");
        let merged = merged_dir.join(format!("{}.mp3", work.id.replace(':', "-")));
        let key = submission_key(job_id, generation, work);
        let mut pending = load_pending(&root)?;
        let works_id = match pending.get(&key) {
            Some(entry) if entry.submission_uncertain => {
                bail!(
                    "合并作品「{}」未确认 worksId，请先在讯飞作品页核对，避免重复计费",
                    work.name
                )
            }
            Some(entry) if !entry.works_id.is_empty() => entry.works_id.clone(),
            _ => {
                let label = format!("{}（{} 段）", "正在准备合并作品", work.items.len());
                progress(
                    index as f64 / total as f64,
                    format!("{label} {}", index + 1),
                );
                let mut submission_started = false;
                let mut attempt = 0;
                let works_id = loop {
                    let result = crate::speech::xunfei::with_page(
                        &root,
                        job_id,
                        active,
                        |page, request_context| {
                            page::prepare_and_submit(
                                page,
                                request_context,
                                work,
                                active,
                                |phase| {
                                    let may_submit = phase == page::SubmitMark::MaySubmit;
                                    if may_submit == submission_started {
                                        return Ok(());
                                    }
                                    if may_submit {
                                        pending.insert(
                                            key.clone(),
                                            PendingWork {
                                                works_id: String::new(),
                                                submission_uncertain: true,
                                            },
                                        );
                                    } else {
                                        pending.remove(&key);
                                    }
                                    save_pending(&root, &pending)?;
                                    submission_started = may_submit;
                                    Ok(())
                                },
                                &mut |fraction, label| {
                                    progress((index as f64 + fraction * 0.7) / total as f64, label);
                                },
                            )
                        },
                    );
                    match result {
                        Ok(id) => break id,
                        Err(error)
                            if !submission_started && attempt < 3 && retryable_prepare(&error) =>
                        {
                            attempt += 1;
                            std::thread::sleep(Duration::from_secs(2 * attempt as u64));
                        }
                        Err(error) if submission_started => {
                            let message = format!("「{}」的提交结果待核对：{error}", work.name);
                            return Err(error.context(message));
                        }
                        Err(error) => return Err(error),
                    }
                };
                pending.insert(
                    key,
                    PendingWork {
                        works_id: works_id.clone(),
                        submission_uncertain: false,
                    },
                );
                save_pending(&root, &pending)?;
                works_id
            }
        };
        ensure!(
            seen_works.insert(works_id.clone()),
            "批次内出现重复 worksId，已停止下载以避免音频错配"
        );
        ensure!(active()?, "已停止生成");
        progress(
            (index as f64 + 0.75) / total as f64,
            format!("正在下载合并作品 {}/{}", index + 1, total),
        );
        let result = with_retries(3, Duration::from_secs(2), |_| {
            ensure!(active()?, "已停止生成");
            // An expired session or a closed browser can be reopened between
            // attempts. Keep using the recorded worksId after signing in again.
            crate::speech::xunfei::with_page(&root, job_id, active, |page, request_context| {
                crate::speech::xunfei::download_work_audio(
                    page,
                    request_context,
                    &works_id,
                    &merged,
                    active,
                )
            })
        });
        results.push(match result {
            Ok(()) => {
                progress(
                    (index + 1) as f64 / total as f64,
                    format!("已下载合并作品 {}/{}", index + 1, total),
                );
                MergedWork {
                    audio: Some(merged),
                    error: None,
                }
            }
            Err(error) => MergedWork {
                audio: None,
                error: Some(format!("{error:#}")),
            },
        });
        ensure!(active()?, "已停止生成");
    }
    Ok(results)
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn retries_until_success() {
        let mut calls = 0;
        let value = with_retries(3, Duration::ZERO, |_| {
            calls += 1;
            if calls < 3 {
                anyhow::bail!("页面尚未就绪");
            }
            Ok(calls)
        })
        .unwrap();
        assert_eq!(value, 3);
        assert_eq!(calls, 3);
    }

    #[test]
    fn stops_when_submission_is_uncertain() {
        let mut calls = 0;
        let result: Result<()> = with_retries(3, Duration::ZERO, |_| {
            calls += 1;
            anyhow::bail!("讯飞已点击生成但未拿到 worksId，请勿直接重复提交")
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn gives_up_after_attempts() {
        let mut calls = 0;
        let result: Result<()> = with_retries(2, Duration::ZERO, |_| {
            calls += 1;
            anyhow::bail!("下载失败")
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn corrupt_pending_submission_blocks_resubmission() -> Result<()> {
        let directory = tempfile::tempdir()?;
        assert!(load_pending(directory.path())?.is_empty());
        std::fs::write(pending_path(directory.path()), "{broken")?;
        assert!(load_pending(directory.path()).is_err());
        Ok(())
    }

    #[test]
    fn submission_key_changes_with_job_generation_and_voice() -> Result<()> {
        use crate::speech::composite::plan::{self, Item, Row};
        use wordtts_protocol::VoiceParams;

        let work = |text: &str, voice: &str| {
            plan::plan(vec![Item::new(
                1,
                vec![Row {
                    text: text.into(),
                    label: "默认女声".into(),
                    voice_id: voice.into(),
                    voice_name: voice.into(),
                    params: VoiceParams::default(),
                }],
            )?])
            .map(|works| works[0].clone())
        };
        let first = work("Hello", "voice-a")?;
        let job = Uuid::new_v4();
        let key = submission_key(job, 1, &first);
        assert_ne!(key, submission_key(Uuid::new_v4(), 1, &first));
        assert_ne!(key, submission_key(job, 2, &first));
        assert_ne!(key, submission_key(job, 1, &work("Hello", "voice-b")?));
        assert_ne!(key, submission_key(job, 1, &work("Changed", "voice-a")?));
        Ok(())
    }
}
