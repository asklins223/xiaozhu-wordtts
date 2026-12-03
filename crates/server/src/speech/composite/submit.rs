//! 多人配音作品编排：提交整批作品并下载合并音频。
//!
//! 逐条生成路径已删除；所有音频都来自“整批提交 → 2 秒停顿切割”。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::page;
use super::plan::Work;
use crate::speech::{sha256_file, xunfei};
use crate::store::{Store, read_json, write_json};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PendingWork {
    works_id: String,
    #[serde(default)]
    submission_uncertain: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merged_sha256: Option<String>,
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

/// 下载重试使用同一平台编号。
fn with_retries<T>(
    attempts: usize,
    backoff: Duration,
    active: &dyn Fn() -> Result<bool>,
    mut op: impl FnMut(usize) -> Result<T>,
) -> Result<T> {
    let mut attempt = 1;
    loop {
        ensure!(active()?, "已停止生成");
        match op(attempt) {
            Err(_) if attempt < attempts => wait_to_retry(backoff * attempt as u32, active)?,
            result => return result,
        }
        attempt += 1;
    }
}

fn wait_to_retry(delay: Duration, active: &dyn Fn() -> Result<bool>) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        ensure!(active()?, "已停止生成");
        let remaining = delay.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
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

/// 顺序操作同一个编辑器。已有回执的作品在其余作品提交期间可继续在讯飞合成。
pub(crate) fn synthesize(
    store: &Store,
    job_id: Uuid,
    generation: u64,
    works: &[Work],
    merged_dir: &Path,
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<Vec<Result<PathBuf>>> {
    ensure!(!works.is_empty(), "没有需要生成的作品");
    fs::create_dir_all(merged_dir)?;
    let total = works.len();
    let root = &store.root;
    let mut pending = load_pending(root)?;
    let keys = works
        .iter()
        .map(|work| submission_key(job_id, generation, work))
        .collect::<Vec<_>>();
    for (work, key) in works.iter().zip(&keys) {
        if !pending
            .get(key)
            .is_some_and(|entry| entry.submission_uncertain)
        {
            continue;
        }
        ensure!(active()?, "已停止生成");
        progress(0.0, format!("正在核对讯飞作品「{}」", work.name));
        let found = xunfei::with_page(root, job_id, active, |page, context| {
            xunfei::lookup_work_by_name(page, context, &work.name)
        });
        if let Ok(Some(id)) = found {
            pending.insert(
                key.clone(),
                PendingWork {
                    works_id: id,
                    ..Default::default()
                },
            );
            save_pending(root, &pending)?;
        }
    }
    let mut can_submit = !keys.iter().any(|key| {
        pending
            .get(key)
            .is_some_and(|entry| entry.submission_uncertain)
    });
    let mut submitted = Vec::with_capacity(total);
    for (index, work) in works.iter().enumerate() {
        ensure!(active()?, "已停止生成");
        let key = &keys[index];
        let result = match pending.get(key) {
            Some(entry) if entry.submission_uncertain => Err(anyhow!(
                "合并作品「{}」未确认 worksId，请先在讯飞作品页核对，避免重复计费",
                work.name
            )),
            Some(entry) if !entry.works_id.is_empty() => Ok(entry.works_id.clone()),
            _ if !can_submit => Err(anyhow!("批次中的其他作品需要处理，当前作品尚未提交")),
            _ => {
                progress(
                    index as f64 / total as f64 * 0.55,
                    format!(
                        "正在准备合并作品 {}/{}（{} 段）",
                        index + 1,
                        total,
                        work.items.len()
                    ),
                );
                submit_work(
                    root,
                    job_id,
                    &mut pending,
                    key,
                    work,
                    active,
                    &mut |fraction, label| {
                        progress((index as f64 + fraction) / total as f64 * 0.55, label);
                    },
                )
            }
        };
        can_submit &= result.is_ok();
        submitted.push(result);
    }

    let mut seen = HashSet::new();
    let duplicates = submitted
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .filter(|id| !seen.insert(*id))
        .collect::<HashSet<_>>();
    let mut results = Vec::with_capacity(total);
    for (index, (work, submission)) in works.iter().zip(&submitted).enumerate() {
        ensure!(active()?, "已停止生成");
        let works_id = match submission {
            Err(error) => {
                results.push(Err(anyhow!("{error:#}")));
                continue;
            }
            Ok(id) if duplicates.contains(id) => {
                results.push(Err(anyhow!(
                    "批次内出现重复 worksId {id}，无法确认本作品的音频"
                )));
                continue;
            }
            Ok(id) => id,
        };
        let merged = merged_dir.join(format!("{}.mp3", work.id.replace(':', "-")));
        let entry = pending.get(&keys[index]).context("缺少讯飞作品回执")?;
        if entry
            .merged_sha256
            .as_ref()
            .is_some_and(|expected| sha256_file(&merged).is_ok_and(|actual| &actual == expected))
        {
            results.push(Ok(merged));
            continue;
        }
        progress(
            0.55 + index as f64 / total as f64 * 0.45,
            format!("正在等待或下载合并作品 {}/{}", index + 1, total),
        );
        let result = with_retries(3, Duration::from_secs(2), active, |_| {
            xunfei::with_page(root, job_id, active, |page, request_context| {
                xunfei::download_work_audio(page, request_context, works_id, &merged, active)
            })
        });
        results.push(result.and_then(|()| {
            pending
                .get_mut(&keys[index])
                .context("缺少讯飞作品回执")?
                .merged_sha256 = Some(sha256_file(&merged)?);
            save_pending(root, &pending)?;
            Ok(merged)
        }));
    }
    Ok(results)
}

fn submit_work(
    root: &Path,
    job_id: Uuid,
    pending: &mut BTreeMap<String, PendingWork>,
    key: &str,
    work: &Work,
    active: &dyn Fn() -> Result<bool>,
    progress: &mut dyn FnMut(f64, String),
) -> Result<String> {
    for attempt in 1..=4 {
        ensure!(active()?, "已停止生成");
        let result = xunfei::with_page(root, job_id, active, |page, request_context| {
            if attempt > 1 {
                xunfei::reload_editor(page, job_id, active)?;
            }
            page::prepare_and_submit(
                page,
                request_context,
                work,
                active,
                |phase| {
                    match phase {
                        page::SubmitMark::SettingsOpen if pending.remove(key).is_some() => {}
                        page::SubmitMark::MaySubmit if !pending.contains_key(key) => {
                            pending.insert(
                                key.into(),
                                PendingWork {
                                    submission_uncertain: true,
                                    ..Default::default()
                                },
                            );
                        }
                        page::SubmitMark::Confirmed(id) => {
                            pending.insert(
                                key.into(),
                                PendingWork {
                                    works_id: id.into(),
                                    ..Default::default()
                                },
                            );
                        }
                        _ => return Ok(()),
                    }
                    save_pending(root, pending)
                },
                progress,
            )
        });
        match result {
            Err(error) if pending.contains_key(key) => {
                return Err(error.context(format!("「{}」的提交结果待核对", work.name)));
            }
            Err(error) if attempt < 4 && retryable_prepare(&error) => {
                wait_to_retry(Duration::from_secs(2 * attempt), active)?;
            }
            result => return result,
        }
    }
    unreachable!("每次提交都有终止结果")
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn retries_until_success() {
        let mut calls = 0;
        let value = with_retries(3, Duration::ZERO, &|| Ok(true), |_| {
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
    fn download_backoff_stops_when_the_job_is_cancelled() {
        let calls = std::cell::Cell::new(0);
        let result: Result<()> =
            with_retries(3, Duration::from_secs(20), &|| Ok(calls.get() == 0), |_| {
                calls.set(calls.get() + 1);
                anyhow::bail!("下载失败")
            });
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn gives_up_after_attempts() {
        let mut calls = 0;
        let result: Result<()> = with_retries(2, Duration::ZERO, &|| Ok(true), |_| {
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
