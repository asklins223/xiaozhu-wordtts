use std::fs::OpenOptions;
use std::io::Write;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use uuid::Uuid;

use crate::store::Store;

pub(super) fn run<T>(
    target: Option<(&Store, Uuid)>,
    step: &str,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    write(target, "start", 0, step);
    let result = action();
    write(
        target,
        if result.is_ok() { "done" } else { "error" },
        started.elapsed().as_millis(),
        step,
    );
    result
}

fn write(target: Option<(&Store, Uuid)>, status: &str, elapsed_ms: u128, step: &str) {
    let Some((store, job_id)) = target else {
        return;
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let path = store.job_dir(job_id).join("system-input.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{timestamp_ms}\t{status}\t{elapsed_ms}ms\t{step}");
    }
}
