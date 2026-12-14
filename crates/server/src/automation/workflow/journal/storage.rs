//! A journal has one atomically replaced head. Sealed pages are immutable and
//! become visible only when the head references their digest. A reader that
//! obtained the old head can finish without seeing a partially published page.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wordtts_protocol::AutomationState;

use super::{FILE, Journal, Records, Store, VERSION, digest, is_hash};
use crate::store::{FileRevision, file_revision, write_bytes, write_json};

#[cfg(test)]
mod tests;

const DIRECTORY: &str = "automation-history";
const PAGE_EVENTS: usize = 128;
const PAGE_BYTES: usize = 256 * 1024;
const CACHE_BUDGET: usize = 32 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
pub(super) struct Page {
    sha256: String,
    pub(super) count: usize,
}

pub(super) struct Sealed {
    pub(super) records: Records,
    pub(super) ids: HashSet<Uuid>,
}

impl Sealed {
    fn new(records: Records) -> Self {
        let ids = records.events.iter().map(|e| e.id).collect();
        Self { records, ids }
    }
}

struct Cached {
    revision: FileRevision,
    page: Arc<Sealed>,
    weight: usize,
    used: Instant,
}

/// Only immutable pages are shared. Neither the file read nor JSON decoding
/// holds the cache mutex. Outstanding previews keep their own snapshot alive.
#[derive(Default)]
pub(crate) struct PageCache {
    entries: HashMap<(Uuid, String), Cached>,
    weight: usize,
}

impl PageCache {
    fn get(&mut self, key: &(Uuid, String), revision: FileRevision) -> Option<Arc<Sealed>> {
        let cached = self.entries.get_mut(key)?;
        if cached.revision != revision {
            return None;
        }
        cached.used = Instant::now();
        Some(cached.page.clone())
    }

    fn insert(
        &mut self,
        key: (Uuid, String),
        revision: FileRevision,
        page: Arc<Sealed>,
        bytes: usize,
    ) {
        // Account for fixed-size Rust variants in addition to encoded strings.
        let weight = bytes + page.records.events.len() * (size_of::<super::Event>() + 32);
        if weight > CACHE_BUDGET {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.weight -= old.weight;
        }
        while self.weight + weight > CACHE_BUDGET {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&key) {
                self.weight -= old.weight;
            }
        }
        self.weight += weight;
        self.entries.insert(
            key,
            Cached {
                revision,
                page,
                weight,
                used: Instant::now(),
            },
        );
    }

    pub(crate) fn remove_job(&mut self, id: Uuid) {
        self.entries.retain(|(job, _), _| *job != id);
        self.weight = self.entries.values().map(|entry| entry.weight).sum();
    }
}

impl Page {
    fn read(&self, store: &Store, id: Uuid) -> Result<Arc<Sealed>> {
        let path = store
            .job_dir(id)
            .join(DIRECTORY)
            .join(format!("{}.json", self.sha256));
        let key = (id, self.sha256.clone());
        let revision = file_revision(&path).context("缺少自动执行历史文件，请恢复任务目录")?;
        if let Some(page) = store.workflow_pages.lock().unwrap().get(&key, revision) {
            ensure!(
                page.records.events.len() == self.count,
                "自动执行历史条数不符"
            );
            return Ok(page);
        }
        let bytes = fs::read(path)?;
        ensure!(
            digest(&bytes) == self.sha256,
            "自动执行历史文件已损坏，请恢复任务目录"
        );
        let records: Records = serde_json::from_slice(&bytes)?;
        ensure!(records.events.len() == self.count, "自动执行历史条数不符");
        let page = Arc::new(Sealed::new(records));
        ensure!(page.ids.len() == self.count, "自动执行历史包含重复事件");
        store
            .workflow_pages
            .lock()
            .unwrap()
            .insert(key, revision, page.clone(), bytes.len());
        Ok(page)
    }
}

impl Journal {
    fn read_head(store: &Store, id: Uuid) -> Result<Self> {
        let bytes = match fs::read(store.job_dir(id).join(FILE)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Losing a head must not silently discard prior command IDs.
                let history = store.job_dir(id).join(DIRECTORY);
                match fs::read_dir(history) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                    Ok(mut entries) => {
                        ensure!(entries.next().is_none(), "自动执行索引缺失，请恢复任务目录")
                    }
                }
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        let journal: Self = match serde_json::from_slice(&bytes) {
            Ok(current) => current,
            Err(error) => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Legacy {
                    schema_version: u32,
                    state: AutomationState,
                    events: Vec<serde_json::Value>,
                }
                let Ok(mut old) = serde_json::from_slice::<Legacy>(&bytes) else {
                    return Err(error).context("自动执行记录格式错误");
                };
                ensure!(old.schema_version == 1, "自动执行记录版本不受支持");
                for event in &mut old.events {
                    if event["event"] == "started" {
                        event["plan_id"] = "".into();
                        event["submission"] =
                            serde_json::to_value(wordtts_protocol::SubmissionPolicy::default())?;
                        event["intent"] =
                            serde_json::to_value(wordtts_protocol::GenerationIntent::default())?;
                    }
                }
                let events = old
                    .events
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<Result<Vec<_>, _>>()?;
                let backup = store.job_dir(id).join("automation-v1.backup.json");
                if !backup.try_exists()? {
                    write_bytes(&backup, &bytes)?;
                }
                Self {
                    state: old.state,
                    recent: Records {
                        events,
                        ..Default::default()
                    },
                    ..Default::default()
                }
            }
        };
        ensure!(
            journal.schema_version == VERSION,
            "自动执行记录版本不受支持"
        );
        let mut seen = HashSet::new();
        let mut count = journal.recent.events.len();
        for page in &journal.pages {
            ensure!(
                page.count > 0 && is_hash(&page.sha256) && seen.insert(&page.sha256),
                "自动执行历史索引无效"
            );
            count = count
                .checked_add(page.count)
                .context("自动执行历史条数超出范围")?;
        }
        Ok(journal)
    }

    pub(in crate::automation::workflow) fn summary(
        store: &Store,
        id: Uuid,
    ) -> Result<(AutomationState, usize)> {
        let journal = Self::read_head(store, id)?;
        let count = journal.event_count();
        Ok((journal.state, count))
    }

    pub(in crate::automation::workflow) fn load(store: &Store, id: Uuid) -> Result<Self> {
        let mut journal = Self::read_head(store, id)?;
        journal.history = journal
            .pages
            .iter()
            .map(|page| page.read(store, id))
            .collect::<Result<_>>()?;
        Ok(journal)
    }

    // Only pages in the published head are committed. Interrupted writes can
    // leave an orphan file, which is never replayed or included in exports.
    pub(in crate::automation::workflow) fn save(&mut self, store: &Store, id: Uuid) -> Result<()> {
        let base = store.job_dir(id);
        let next = self
            .state
            .seq
            .checked_add(1)
            .context("自动执行版本超出范围")?;
        let mut sealed = None;
        if !self.recent.events.is_empty() {
            let bytes = serde_json::to_vec(&self.recent)?;
            let count = self.recent.events.len();
            if count >= PAGE_EVENTS || bytes.len() >= PAGE_BYTES {
                let sha256 = digest(&bytes);
                let directory = base.join(DIRECTORY);
                fs::create_dir_all(&directory)?;
                let path = directory.join(format!("{sha256}.json"));
                write_bytes(&path, &bytes)?;
                // Persist the page directory entry before publishing its digest.
                #[cfg(unix)]
                fs::File::open(&directory)?.sync_all()?;
                self.pages.push(Page {
                    sha256: sha256.clone(),
                    count,
                });
                sealed = Some((sha256, path, bytes.len(), std::mem::take(&mut self.recent)));
            }
        }
        self.state.seq = next;
        if let Err(error) = write_json(&base.join(FILE), self) {
            self.state.seq -= 1;
            if let Some((_, path, _, records)) = sealed {
                let _ = fs::remove_file(path);
                self.pages.pop();
                self.recent = records;
            }
            return Err(error);
        }
        if let Some((sha256, path, bytes, records)) = sealed {
            let page = Arc::new(Sealed::new(records));
            if let Some(revision) = file_revision(&path) {
                store.workflow_pages.lock().unwrap().insert(
                    (id, sha256),
                    revision,
                    page.clone(),
                    bytes,
                );
            }
            self.history.push(page);
        }
        Ok(())
    }
}
