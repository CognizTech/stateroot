//! Bounded, checkout-local MCP tool usage evidence shared across harnesses.
//!
//! The store lives at `.stateroot/local/mcp-usage.json` (machine-local and
//! shared by every harness working in the checkout) and holds ONLY:
//! exact server name, exact tool name, a SHA-256 digest of the exact tool
//! definition object, last outcome timestamps/harness, counts by outcome, and
//! the distinct harnesses observed per outcome. It never stores tool
//! definitions, schemas, arguments, results, scripts, secrets, or
//! server-controlled filesystem paths.
//!
//! `history` is evidence-only: it resolves stored entries against the CURRENT
//! tool names and the digest of each CURRENT definition in the caller's
//! `tools` list. Changed definitions are reported as `stale_schema` with no
//! reusable evidence. The result must never be treated as authorization for
//! cached access; live tool calls still go to the server.

use super::mcp_code::digest;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stateroot_core::{
    local_store,
    safe_io::{atomic_replace, ResourceLock},
};
use std::path::{Path, PathBuf};

const MAX_STORE_BYTES: usize = 64 * 1024;
const MAX_RECORDS: usize = 128;
const STORE_SCHEMA: &str = "stateroot.mcp_usage.v1";

#[derive(Serialize, Deserialize)]
struct UsageStore {
    schema_version: String,
    recent: Vec<ToolUsage>,
}

#[derive(Serialize, Deserialize)]
struct ToolUsage {
    server: String,
    name: String,
    digest: String,
    success: OutcomeUsage,
    failure: OutcomeUsage,
}

#[derive(Default, Serialize, Deserialize)]
struct OutcomeUsage {
    count: u64,
    last_at: String,
    last_harness: String,
    harnesses: Vec<String>,
}

fn store_path(project: &Path) -> PathBuf {
    local_store::root(project).join("local/mcp-usage.json")
}

fn valid_label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

fn read_store(path: &Path) -> Result<UsageStore> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(UsageStore {
                schema_version: STORE_SCHEMA.into(),
                recent: vec![],
            })
        }
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_STORE_BYTES, "oversize MCP usage store");
    let store: UsageStore = serde_json::from_slice(&bytes)?;
    ensure!(
        store.schema_version == STORE_SCHEMA,
        "unknown MCP usage store"
    );
    Ok(store)
}

// Most recent first, independent of wall clock precision. This is a small
// reuse cache. The observation journal remains the source for raw counts.
fn encode(store: &mut UsageStore) -> Result<Vec<u8>> {
    store.recent.truncate(MAX_RECORDS);
    loop {
        let bytes = serde_json::to_vec(&store)?;
        if bytes.len() <= MAX_STORE_BYTES {
            return Ok(bytes);
        }
        store.recent.pop();
    }
}

// The first observation and outcome changes are visible immediately to
// another harness. Burst counts share one lock, read, and durable write.
#[derive(Clone, PartialEq)]
struct Observation {
    server: String,
    name: String,
    digest: String,
    harness: String,
    success: bool,
}

pub(super) struct Recorder {
    project: PathBuf,
    seen: Vec<Observation>,
    pending: Vec<(Observation, String, bool)>,
    deadline: Option<tokio::time::Instant>,
}

impl Recorder {
    pub(super) fn new(project: &Path) -> Self {
        Self {
            project: project.into(),
            seen: Vec::new(),
            pending: Vec::new(),
            deadline: None,
        }
    }

    pub(super) fn record(
        &mut self,
        server: &str,
        tool: &Value,
        harness: &str,
        success: bool,
    ) -> Result<()> {
        let Some(name) = tool["name"].as_str().filter(|n| valid_label(n)) else {
            return Ok(());
        };
        if !valid_label(server) {
            return Ok(());
        }
        let event = Observation {
            server: server.into(),
            name: name.into(),
            digest: digest(tool),
            harness: if valid_label(harness) {
                harness
            } else {
                "unknown"
            }
            .into(),
            success,
        };
        let previous = self
            .seen
            .iter()
            .position(|e| e.server == server && e.name == name);
        let repeat = previous.is_some_and(|i| self.seen[i] == event);
        if !repeat {
            if let Some(i) = previous {
                self.seen.remove(i);
            }
            if self.seen.len() >= MAX_RECORDS {
                self.seen.remove(0);
            }
            self.seen.push(event.clone());
        }
        self.pending
            .push((event, local_store::now_rfc3339(), repeat));
        let until = self
            .deadline
            .get_or_insert_with(|| tokio::time::Instant::now() + std::time::Duration::from_secs(2));
        if !repeat || self.pending.len() >= 32 || *until <= tokio::time::Instant::now() {
            self.flush()?;
        }
        Ok(())
    }

    pub(super) async fn due(&self) {
        match self.deadline {
            Some(until) => tokio::time::sleep_until(until).await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.deadline = None;
        if self.pending.is_empty() {
            return Ok(());
        }
        let events = std::mem::take(&mut self.pending);
        if let Err(error) = persist(&self.project, events) {
            self.seen.clear();
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn flush_quietly(&mut self) {
        if let Err(e) = self.flush() {
            tracing::warn!("MCP usage unavailable: {e}");
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.flush_quietly()
    }
}

fn persist(project: &Path, events: Vec<(Observation, String, bool)>) -> Result<()> {
    if !local_store::is_stateroot_dir(project) {
        return Ok(());
    }
    let path = store_path(project);
    // Don't race sibling threads through the filesystem lock. Other
    // harnesses still use the same bounded cross-process resource guard.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _lock =
        ResourceLock::acquire(local_store::root(project).join("local/locks/mcp-usage.lock"))?;
    let mut store = read_store(&path)?;
    for (event, at, repeat) in events {
        let Observation {
            server,
            name,
            digest,
            harness,
            success,
        } = event;
        let position = store
            .recent
            .iter()
            .position(|r| r.server == server && r.name == name);
        // A late flush must never replace fresh evidence for a different schema.
        if repeat && position.is_none_or(|i| store.recent[i].digest != digest) {
            continue;
        }
        let mut entry = position
            .map(|pos| store.recent.remove(pos))
            .filter(|r| r.digest == digest)
            .unwrap_or_else(|| ToolUsage {
                server,
                name,
                digest,
                success: OutcomeUsage::default(),
                failure: OutcomeUsage::default(),
            });
        let outcome = if success {
            &mut entry.success
        } else {
            &mut entry.failure
        };
        outcome.count = outcome.count.saturating_add(1);
        if at >= outcome.last_at {
            outcome.last_at = at;
            outcome.last_harness = harness.clone();
        }
        outcome.harnesses.retain(|h| h != &harness);
        outcome.harnesses.push(harness);
        if outcome.harnesses.len() > 8 {
            outcome.harnesses.remove(0);
        }
        store.recent.insert(0, entry);
    }
    atomic_replace(&path, &encode(&mut store)?)?;
    Ok(())
}

pub(super) fn history(project: &Path, server: &str, tools: &[Value]) -> Result<Value> {
    let mut successful = Vec::new();
    let mut failures = Vec::new();
    let mut stale_schema = Vec::new();
    if local_store::is_stateroot_dir(project) && valid_label(server) {
        let store = read_store(&store_path(project))?;
        for stored in store.recent.iter().filter(|r| r.server == server) {
            let name = &stored.name;
            let Some(tool) = tools.iter().find(|t| t["name"] == *name) else {
                continue;
            };
            let id = format!("{server}.{name}");
            if digest(tool) != stored.digest {
                stale_schema
                    .push(json!({"id":id,"tool":name,"reason":"stale_schema","reusable":false}));
                continue;
            }
            if stored.success.count > 0 {
                successful.push(json!({"id":id,"tool":name,"success_count":stored.success.count,
                    "last_success_at":stored.success.last_at,"last_success_harness":stored.success.last_harness,
                    "harnesses":stored.success.harnesses}));
            }
            if stored.failure.count > 0 {
                failures.push(json!({"id":id,"tool":name,"failure_count":stored.failure.count,
                    "last_failure_at":stored.failure.last_at, "last_failure_harness":stored.failure.last_harness,
                    "harnesses":stored.failure.harnesses}));
            }
        }
    }
    Ok(
        json!({"server":server,"successful":successful,"failures":failures,"stale_schema":stale_schema,"authorizes_cached_access":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        project: &Path,
        server: &str,
        tool: &Value,
        harness: &str,
        success: bool,
    ) -> Result<()> {
        Recorder::new(project).record(server, tool, harness, success)
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tmp");
        let root = dir.path().join(".stateroot");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join("manifest.json"), "{}").expect("manifest");
        dir
    }

    fn tool(name: &str, description: &str) -> Value {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": {"q": {"type": "string"}},
                "additionalProperties": false
            }
        })
    }

    fn names(list: &Value, field: &str) -> Vec<String> {
        list.as_array()
            .expect("array")
            .iter()
            .filter_map(|entry| entry.get(field).and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn non_project_is_skipped_without_creating_files() {
        let dir = tempfile::tempdir().expect("tmp");
        let definition = tool("search", "search docs");
        record(dir.path(), "docs", &definition, "claude", true).expect("skip");
        assert!(!dir.path().join(".stateroot").exists(), "no project setup");
        let result = history(dir.path(), "docs", &[definition]).expect("history");
        assert!(result["successful"].as_array().expect("array").is_empty());
        assert!(result["failures"].as_array().expect("array").is_empty());
        assert!(result["stale_schema"].as_array().expect("array").is_empty());
        assert_eq!(result["authorizes_cached_access"], false);
    }

    #[test]
    fn successful_use_is_visible_cross_harness_and_never_stores_definitions() {
        let dir = project();
        let definition = tool("search", "description-secret-token-12345");
        record(dir.path(), "docs", &definition, "claude-code", true).expect("record claude");
        record(dir.path(), "docs", &definition, "codex", true).expect("record codex");

        let result = history(dir.path(), "docs", &[definition]).expect("history");
        let successful = result["successful"].as_array().expect("successful");
        assert_eq!(successful.len(), 1);
        assert_eq!(successful[0]["id"], "docs.search");
        assert_eq!(successful[0]["tool"], "search");
        assert_eq!(successful[0]["success_count"], 2);
        let harnesses: Vec<&str> = successful[0]["harnesses"]
            .as_array()
            .expect("harnesses")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(harnesses, ["claude-code", "codex"]);
        assert!(result["failures"].as_array().expect("failures").is_empty());
        assert!(result["stale_schema"].as_array().expect("stale").is_empty());

        let raw = std::fs::read_to_string(store_path(dir.path())).expect("store");
        assert!(raw.contains("\"docs\""));
        assert!(raw.contains("\"search\""));
        assert!(!raw.contains("description-secret-token-12345"));
        assert!(!raw.contains("description"));
        assert!(!raw.contains("inputSchema"));
        assert!(!raw.contains("properties"));
        assert!(!raw.contains("additionalProperties"));
    }

    #[test]
    fn failures_are_distinct_from_successes_and_report_provenance() {
        let dir = project();
        let definition = tool("search", "search docs");
        record(dir.path(), "docs", &definition, "h1", false).expect("fail h1");
        record(dir.path(), "docs", &definition, "h2", false).expect("fail h2");
        record(dir.path(), "docs", &definition, "h3", true).expect("success h3");

        let result = history(dir.path(), "docs", &[definition]).expect("history");
        let successful = result["successful"].as_array().expect("successful");
        assert_eq!(successful.len(), 1);
        assert_eq!(successful[0]["success_count"], 1);
        assert_eq!(successful[0]["last_success_harness"], "h3");
        let failures = result["failures"].as_array().expect("failures");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0]["failure_count"], 2);
        let harnesses: Vec<&str> = failures[0]["harnesses"]
            .as_array()
            .expect("harnesses")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(harnesses, ["h1", "h2"]);
    }

    #[test]
    fn changed_definition_is_stale_schema_with_no_reusable_evidence() {
        let dir = project();
        let old = tool("search", "old description");
        record(dir.path(), "docs", &old, "claude", true).expect("old success");
        record(dir.path(), "docs", &old, "claude", false).expect("old failure");

        let changed = tool("search", "new description");
        let result = history(dir.path(), "docs", &[changed]).expect("history");
        assert!(result["successful"]
            .as_array()
            .expect("successful")
            .is_empty());
        assert!(result["failures"].as_array().expect("failures").is_empty());
        let stale = result["stale_schema"].as_array().expect("stale");
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0]["id"], "docs.search");
        assert_eq!(stale[0]["tool"], "search");
        assert_eq!(stale[0]["reason"], "stale_schema");
        assert_eq!(stale[0]["reusable"], false);
    }

    #[test]
    fn changed_schema_clears_old_evidence_once_fresh_outcome_is_recorded() {
        let dir = project();
        let old = tool("search", "old");
        record(dir.path(), "docs", &old, "claude", true).expect("old success");
        let changed = tool("search", "new");
        record(dir.path(), "docs", &changed, "codex", false).expect("new failure");

        let result = history(dir.path(), "docs", &[changed]).expect("history");
        assert!(result["successful"]
            .as_array()
            .expect("successful")
            .is_empty());
        assert!(result["stale_schema"].as_array().expect("stale").is_empty());
        let failures = result["failures"].as_array().expect("failures");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0]["failure_count"], 1);
        assert_eq!(failures[0]["last_failure_harness"], "codex");
    }

    #[test]
    fn history_resolves_current_names_and_exact_server_only() {
        let dir = project();
        let alpha = tool("alpha", "a");
        let beta = tool("beta", "b");
        record(dir.path(), "server-a", &alpha, "h1", true).expect("a alpha");
        record(dir.path(), "server-b", &alpha, "h2", true).expect("b alpha");

        let other_name =
            history(dir.path(), "server-a", std::slice::from_ref(&beta)).expect("other name");
        assert!(other_name["successful"].as_array().expect("ok").is_empty());
        assert!(other_name["stale_schema"]
            .as_array()
            .expect("ok")
            .is_empty());

        let a = history(dir.path(), "server-a", std::slice::from_ref(&alpha)).expect("a");
        assert_eq!(names(&a["successful"], "id"), ["server-a.alpha"]);
        let b = history(dir.path(), "server-b", &[alpha]).expect("b");
        assert_eq!(names(&b["successful"], "id"), ["server-b.alpha"]);
    }

    #[test]
    fn history_is_read_only_and_repeated_record_counts_increment() {
        let dir = project();
        let definition = tool("search", "search");
        let fresh =
            history(dir.path(), "docs", std::slice::from_ref(&definition)).expect("fresh history");
        assert!(fresh["successful"].as_array().expect("ok").is_empty());
        assert!(!store_path(dir.path()).exists(), "history must not write");

        record(dir.path(), "docs", &definition, "h1", true).expect("record 1");
        let before = std::fs::read(store_path(dir.path())).expect("store");
        let result =
            history(dir.path(), "docs", std::slice::from_ref(&definition)).expect("history");
        assert_eq!(result["successful"][0]["success_count"], 1);
        let after = std::fs::read(store_path(dir.path())).expect("store");
        assert_eq!(before, after, "history leaves the store byte-identical");

        record(dir.path(), "docs", &definition, "h2", true).expect("record 2");
        let result = history(dir.path(), "docs", &[definition]).expect("history 2");
        assert_eq!(result["successful"][0]["success_count"], 2);
    }

    #[test]
    fn repeated_usage_batches_and_late_counts_do_not_replace_a_new_schema() {
        let dir = project();
        let path = dir.path();
        let old = tool("search", "old");
        let new = tool("search", "new");
        let count = |def: &Value| {
            history(path, "docs", std::slice::from_ref(def)).unwrap()["successful"][0]
                ["success_count"]
                .as_u64()
                .unwrap()
        };
        let mut burst = Recorder::new(path);
        for _ in 0..5 {
            burst.record("docs", &old, "claude", true).unwrap();
        }
        assert_eq!(count(&old), 1);
        burst.flush().unwrap();
        assert_eq!(count(&old), 5);
        burst.record("docs", &old, "claude", true).unwrap();
        record(path, "docs", &new, "cursor", true).unwrap();
        drop(burst);
        assert_eq!(count(&new), 1);
        let mut last = Recorder::new(path);
        last.record("docs", &new, "cursor", true).unwrap();
        last.record("docs", &new, "cursor", true).unwrap();
        drop(last);
        assert_eq!(count(&new), 3);
    }

    #[test]
    fn bounded_cache_does_not_replace_foreign_or_damaged_state() {
        let dir = project();
        let definition = tool("search", "docs");
        record(dir.path(), "docs", &definition, "claude", true).unwrap();
        let path = store_path(dir.path());
        let mut store = read_store(&path).unwrap();
        for i in 0..MAX_RECORDS * 2 {
            let mut item: ToolUsage =
                serde_json::from_value(serde_json::to_value(&store.recent[0]).unwrap()).unwrap();
            item.name = format!("tool{i}");
            item.success.harnesses = vec!["x".repeat(100); 8];
            store.recent.push(item);
        }
        assert!(encode(&mut store).unwrap().len() <= MAX_STORE_BYTES);
        assert!(store.recent.len() <= MAX_RECORDS);
        assert_eq!(store.recent[0].name, "search");
        std::fs::write(&path, "invalid").unwrap();
        assert!(record(dir.path(), "docs", &definition, "cursor", true).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid");
    }
    #[test]
    fn concurrent_records_serialize_without_losing_counts() {
        let dir = project();
        let path = dir.path().to_path_buf();
        let definition = tool("search", "search");
        let mut threads = Vec::new();
        for thread_index in 0..4 {
            let path = path.clone();
            let definition = definition.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..5 {
                    record(
                        &path,
                        "docs",
                        &definition,
                        &format!("h{thread_index}"),
                        true,
                    )
                    .expect("record");
                }
            }));
        }
        for thread in threads {
            thread.join().expect("join");
        }
        let result = history(dir.path(), "docs", &[definition]).expect("history");
        assert_eq!(result["successful"][0]["success_count"], 20);
        let raw = std::fs::read_to_string(store_path(dir.path())).expect("store");
        serde_json::from_str::<Value>(&raw).expect("valid json");
    }
}
