//! The read-only Work view joins immutable launch IDs, never similar tasks or PIDs.
//! Keep logs, local paths, prompts beyond the task preview and command output private.
use serde_json::{json, Value};
use stateroot_core::{
    delegation_status::{self, DelegationEntry},
    local_store,
    path_identity::same_directory,
    peers::Mailbox,
    roots,
};
use std::{collections::HashSet, fs, path::Path};
use uuid::Uuid;

/// A record can be copied as historical state into a fork. Include foreign
/// rows only from the verified checkout which actually made the reservation.
fn fork_rows(project: &Path, records: &[Value]) -> Vec<Value> {
    if local_store::fork_context(project).is_some() {
        return Vec::new();
    }
    let mut visited = HashSet::new();
    let mut rows = Vec::new();
    for record in records {
        let Some(name) = record["fork_id"].as_str() else {
            continue;
        };
        if !visited.insert(name) {
            continue;
        }
        let Some(path) = roots::registered_worktree_path(project, name) else {
            continue;
        };
        if !local_store::fork_context(&path).is_some_and(|ctx| ctx.fork == name)
            || !roots::retained_storage_owner(&path)
                .is_ok_and(|owner| same_directory(&owner, project).unwrap_or(false))
        {
            continue;
        }
        for (_, child) in delegation_status::read_records(&path) {
            if child["caller_fork"].as_str() == Some(name) {
                rows.push(row(&child));
            }
        }
    }
    rows
}

fn row(record: &Value) -> Value {
    let latest = record["events"].as_array().and_then(|events| events.last());
    let retries: Vec<_> = record["retries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|old| {
            json!({
                "worker_launch": old["worker_launch"],
                "parent_launch": old["parent_launch"],
                "attempt": old["attempt"],
                "worker_depth": old["worker_depth"],
                "max_depth": old["max_depth"],
                "reserved_at": old["reserved_at"],
                "ended_at": old["ended_at"],
                "outcome_root": old["outcome_root"],
                "harness": old["harness"],
                "outcome": old["outcome"]
            })
        })
        .collect();
    json!({
        "id": record["id"],
        "harness": record["harness"].as_str().unwrap_or("unknown"),
        "status": delegation_status::interpret(record).as_str(),
        "task": super::truncate(record["task"].as_str().unwrap_or(""), 512),
        "runtime_status": super::runtime::inspect_record(record)["status"],
        "worker_launch": record["worker_launch"],
        "parent_launch": record["parent_launch"],
        "parent_harness": record["parent_harness"],
        "worker_depth": record["worker_depth"],
        "max_depth": record["max_depth"],
        "remaining": record["remaining"],
        "attempt": record["attempt"],
        "retries": retries,
        "caller_fork": record["caller_fork"],
        "fork_id": record["fork_id"],
        "plan_id": record["plan_id"],
        "ts": record["ts"],
        "last_event": latest.and_then(|e| e["event"].as_str()),
        "last_activity": latest.and_then(|e| e["ts"].as_str()).or_else(|| record["ended_at"].as_str()).or_else(|| record["ts"].as_str()),
        "finished_at": record["ended_at"],
        "outcome_root": record["outcome_root"],
    })
}

pub(super) fn report(project: &Path) -> Value {
    let mut records = Vec::new();
    let mut degraded = Vec::new();
    for entry in delegation_status::read_entries(project) {
        match entry {
            DelegationEntry::Record(_, record) => records.push(row(&record)),
            DelegationEntry::Degraded { path, reason } => degraded.push(json!({
                "file": path.file_name().unwrap_or_default().to_string_lossy(),
                "reason": reason
            })),
        }
    }
    let related = fork_rows(project, &records);
    // The launch-to-peer binding is optional on older CLI versions.
    // Independent registrations are useful context but never proof of work.
    let mut sessions = Vec::new();
    if let Ok(mail) = Mailbox::open(project) {
        let mut linked = HashSet::new();
        for item in records.iter().chain(&related) {
            for attempt in
                std::iter::once(item).chain(item["retries"].as_array().into_iter().flatten())
            {
                let Some(id) = attempt["worker_launch"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                else {
                    continue;
                };
                if let Some(address) = fs::read(mail.worker_path(id))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
                {
                    linked.insert(address);
                }
            }
        }
        sessions = mail.peers().unwrap_or_default();
        sessions.retain(|peer| !linked.contains(&peer.address));
    }
    json!({
        "schema_version": "stateroot.delegation-list.v1",
        "records": records, "related": related, "sessions": sessions, "degraded": degraded,
    })
}
