use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    works_id: String,
    #[serde(default)]
    submission_uncertain: bool,
    merged_sha256: Option<String>,
}

fn legacy_key(job_id: Uuid, generation: u64, work: &Work) -> String {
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

// v0.1.23 只保存作品编号和摘要。先按原文、音色、代次重建键，确认账号后才允许复用。
pub(crate) fn upgrade_pending(store: &Store) -> Result<()> {
    let root = &store.root;
    let raw = match fs::read(pending_path(root)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if serde_json::from_slice::<BTreeMap<String, PendingWork>>(&raw).is_ok() {
        return Ok(());
    }
    let mut legacy: BTreeMap<String, Legacy> = serde_json::from_slice(&raw)?;
    for (key, item) in &legacy {
        ensure!(
            key.len() == 64
                && key.bytes().all(|b| b.is_ascii_hexdigit())
                && (item.submission_uncertain || !item.works_id.is_empty()),
            "旧记录损坏"
        );
    }
    let mut pending = BTreeMap::new();
    let mut candidates = Vec::new();
    for (id, _) in store.job_versions() {
        let job = store.read(id).map_err(|_| anyhow!("无法读取旧任务 {id}"))?;
        if job.generation == 0 {
            continue;
        }
        candidates.push(id);
        let Ok(works) = crate::jobs::previous_works(store, &job) else {
            continue;
        };
        for work in works {
            let key = legacy_key(id, job.generation, &work);
            if let Some(item) = legacy.remove(&key) {
                let mut entry = convert(&key, item);
                entry.job_id = id;
                entry.segments = work.item_ids().collect();
                ensure!(
                    pending
                        .insert(submission_key(id, job.generation, &work), entry)
                        .is_none(),
                    "旧作品重复"
                );
            }
        }
    }
    for (key, item) in legacy {
        let mut entry = convert(&key, item);
        entry.unresolved_jobs = candidates.clone();
        ensure!(pending.insert(key, entry).is_none(), "作品键重复");
    }
    crate::store::write_bytes(
        &root.join(format!(
            "xunfei-composite-pending-{}.backup.json",
            Uuid::new_v4()
        )),
        &raw,
    )?;
    save_pending(root, &pending)
}
fn convert(key: &str, item: Legacy) -> PendingWork {
    PendingWork {
        operation_id: Uuid::new_v4(),
        name: format!("wordtts_{}", &key[..16]),
        works_id: item.works_id,
        submission_uncertain: true,
        merged_sha256: item.merged_sha256,
        ..Default::default()
    }
}

#[test]
fn legacy_pending_is_preserved_and_does_not_block_a_new_job() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let key = "a".repeat(64);
    write_json(
        &pending_path(root),
        &serde_json::json!({(key.clone()):{"works_id":"existing"}}),
    )?;
    let original = fs::read(pending_path(root))?;
    let _store = Store::open(root.to_owned())?;
    let pending = load_pending(root)?;
    assert_eq!(pending[&key].works_id, "existing");
    assert!(pending[&key].submission_uncertain);
    check_overlap(&pending, Uuid::new_v4(), &[], &[])?;
    assert!(fs::read_dir(root)?.flatten().any(|f| {
        f.file_name().to_string_lossy().ends_with(".backup.json")
            && fs::read(f.path()).unwrap() == original
    }));
    Ok(())
}
