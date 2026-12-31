use anyhow::Result;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

const VERSION: &str = "gray-subagent-runs 2";
const WORTH_SAVING: usize = 16;
const STALE_SECS: u64 = 300;
const KEEP: [&str; 25] = [
    "status",
    "child_pid",
    "child_birth",
    "session_id",
    "supervisor_pid",
    "supervisor_birth",
    "noticed",
    "cwd",
    "created",
    "finished",
    "child_session",
    "activity",
    "quota_reset",
    "error",
    "name",
    "run_id",
    "task",
    "model",
    "effort",
    "context",
    "host",
    "place",
    "provider_arg",
    "parent_run",
    "team",
];

/// What the lists show of every run. Finished runs come from an index keyed
/// by file time and size, because parsing thousands of old records again on
/// each refresh took most of a second.
pub(crate) fn rows(dir: &Path) -> Result<Vec<Value>> {
    let index = dir.with_file_name("runs-index-2");
    let text = std::fs::read_to_string(&index).unwrap_or_default();
    let mut lines = text.lines();
    let mut known = HashMap::new();
    if lines.next() == Some(VERSION) {
        for line in lines {
            if let Some((key, body)) = line.split_once('\t') {
                known.insert(key, body);
            }
        }
    }
    let mut out = Vec::new();
    let mut kept = String::from(VERSION);
    let mut added = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let time = meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
        let name = entry.file_name();
        let key = format!("{}:{time}:{}", name.to_string_lossy(), meta.len());
        let found = known
            .get(key.as_str())
            .and_then(|body| Some((serde_json::from_str(body).ok()?, *body)));
        if let Some((job, body)) = found {
            kept.push_str(&format!("\n{key}\t{body}"));
            out.push(job);
            continue;
        }
        let Some(job) = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let status = job["status"].as_str().unwrap_or("lost");
        let row = slim(&job);
        if !matches!(status, "running" | "stopping" | "waiting" | "queued") {
            kept.push_str(&format!("\n{key}\t{row}"));
            added += 1;
        }
        out.push(row);
    }
    let old = std::fs::metadata(&index)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_none_or(|age| age.as_secs() > STALE_SECS);
    if added >= WORTH_SAVING || (added > 0 && old) {
        let _ = crate::write_atomic(&index, kept.as_bytes());
    }
    Ok(out)
}

fn slim(job: &Value) -> Value {
    let mut row = Map::new();
    for key in KEEP {
        if let Some(value) = job.get(key).filter(|v| !v.is_null()) {
            row.insert(key.into(), value.clone());
        }
    }
    if job["provider_arg"].as_str().is_none_or(str::is_empty)
        && let Some(id) = job["provider_env"]["GRAY_PROVIDER_ID"].as_str()
    {
        row.insert("provider_arg".into(), id.into());
    }
    let cut = |text: &str, chars: usize| Value::String(text.chars().take(chars).collect());
    if let Some(task) = job["task"].as_str() {
        row.insert("task".into(), cut(task, 161));
    }
    if let Some(result) = job["result"].as_str() {
        row.insert("result".into(), cut(result.trim_start(), 400));
    }
    Value::Object(row)
}
