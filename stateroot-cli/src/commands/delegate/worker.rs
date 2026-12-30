//! Native identity is local to a single execution attempt. It is never inferred
//! from the most recent peer, the assigning agent or an active plan alone.
use super::{delegations_dir, validate_key};
use crate::commands::peer::reopen;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::{
    harness_identity, local_store,
    path_identity::same_directory,
    peers::{Mailbox, Peer},
    roots, safe_io,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) const ENV: &str = "STATEROOT_WORKER_LAUNCH";

pub(crate) fn observe(mail: &Mailbox, project: &Path, peer: &Peer) -> Result<()> {
    let Ok(value) = std::env::var(ENV) else {
        return Ok(());
    };
    let (launch, harness, checkout): (String, String, PathBuf) = serde_json::from_str(&value)?;
    if peer.harness != harness_identity::normalize(&harness) || !same_directory(project, &checkout)?
    {
        return Ok(());
    }
    let file = mail.worker_path(Uuid::parse_str(&launch)?);
    let read = || -> Result<Option<Value>> {
        match fs::read(&file) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    };
    if read()?.is_some_and(|v| v == peer.address || v.is_null()) {
        return Ok(());
    }
    fs::create_dir_all(file.parent().unwrap())?;
    let _lock = safe_io::ResourceLock::acquire(file.with_extension("lock"))?;
    // A second native identity under the same launch makes it ambiguous.
    let address = match read()? {
        Some(v) if v != peer.address => Value::Null,
        _ => json!(peer.address),
    };
    safe_io::atomic_replace_json(&file, &address)?;
    Ok(())
}

fn find_launch_record(project: &Path, launch: &str) -> Option<Value> {
    let mut dirs = vec![project.to_path_buf()];
    if let Ok(owner) = roots::retained_storage_owner(project) {
        if !same_directory(project, &owner).unwrap_or(false) {
            dirs.push(owner);
        }
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(local_store::root(&dir).join("delegations")) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.len() > 1024 * 1024 {
                continue;
            }
            let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if record.get("worker_launch").and_then(Value::as_str) == Some(launch) {
                return Some(record);
            }
        }
    }
    None
}

fn plan_revision_value(record: &Value) -> Value {
    match record.get("plan_revision") {
        Some(Value::String(text)) if !text.is_empty() => json!(text),
        Some(Value::Number(number)) => json!(number),
        _ => Value::Null,
    }
}

/// The inherited identifier names one execution attempt. A different
/// checkout or a missing binding supplies no evidence of parentage.
pub(super) fn parent_launch(project: &Path) -> Option<(Uuid, String)> {
    let value = std::env::var(ENV).ok()?;
    let (launch, harness, checkout): (String, String, PathBuf) =
        serde_json::from_str(&value).ok()?;
    if !same_directory(project, &checkout).ok()? {
        return None;
    }
    Some((Uuid::parse_str(&launch).ok()?, harness))
}

pub(crate) fn operation_context(project: &Path) -> Value {
    let empty = || {
        json!({
            "worker_launch":null,"delegation_id":null,"delegation_attempt":null,
            "native_session":null,"plan_id":null,"plan_revision":null,
            "plan_digest":null,"intended_root":null,"live_plan_digest":null,
            "plan_digest_drift":null,"fork_id":null
        })
    };
    let Some((uuid, _)) = parent_launch(project) else {
        return empty();
    };
    let launch = uuid.to_string();
    let record = find_launch_record(project, &launch);
    let native_session = Mailbox::open(project)
        .ok()
        .and_then(|mail| fs::read(mail.worker_path(uuid)).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_str().map(str::to_owned));
    let plan_id = record
        .as_ref()
        .and_then(|record| record.get("plan_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let live_plan_digest = plan_id.as_deref().and_then(|id| {
        stateroot_core::plans::body_digest(&stateroot_core::plans::body_path(project, id))
    });
    let pinned_digest = record
        .as_ref()
        .and_then(|record| record.get("plan_digest"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let plan_digest = pinned_digest.clone().or_else(|| live_plan_digest.clone());
    let plan_digest_drift = match (&pinned_digest, &live_plan_digest) {
        (Some(pinned), Some(live)) => json!(pinned != live),
        _ => Value::Null,
    };
    let plan_revision = record
        .as_ref()
        .map(plan_revision_value)
        .unwrap_or(Value::Null);
    let intended_root = record
        .as_ref()
        .and_then(|record| record.get("intended_root"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let fork_id = record
        .as_ref()
        .and_then(|record| record.get("fork_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let delegation_id = record
        .as_ref()
        .and_then(|record| record.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let delegation_attempt = record
        .as_ref()
        .and_then(|record| record.get("attempt"))
        .and_then(Value::as_u64);
    json!({
        "worker_launch": launch,
        "delegation_id": delegation_id,
        "delegation_attempt": delegation_attempt,
        "native_session": native_session,
        "plan_id": plan_id,
        "plan_revision": plan_revision,
        "plan_digest": plan_digest,
        "intended_root": intended_root,
        "live_plan_digest": live_plan_digest,
        "plan_digest_drift": plan_digest_drift,
        "fork_id": fork_id
    })
}

pub(crate) fn resolve(project: &Path, mail: &Mailbox, key: &str) -> Result<Peer> {
    validate_key(key)?;
    let owner = roots::retained_storage_owner(project)?;
    let read = |dir: &Path| -> Result<Option<Value>> {
        let file = delegations_dir(dir).join(format!("{key}.json"));
        match fs::read(file) {
            Ok(data) => {
                let row: Value = serde_json::from_slice(&data)?;
                ensure!(row["id"] == key, "mismatched delegation ID");
                Ok(Some(row))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    };
    let trunk = read(&owner)?;
    if !same_directory(project, &owner)? {
        if let Some(local) = read(project)? {
            ensure!(
                trunk.as_ref().is_none_or(|r| r == &local),
                "conflicting delegation records on fork and trunk; inspect the exact address"
            );
            return identity(project, mail, &local).map(|(peer, _)| peer);
        }
    }
    let record = trunk.context("no exact delegation ID here or on trunk; inspect delegate list")?;
    identity(&owner, mail, &record).map(|(peer, _)| peer)
}

pub(super) fn describe(project: &Path, record: &Value) -> Value {
    let inspect = || -> Result<Value> {
        let mail = Mailbox::open(project)?;
        let (peer, source) = identity(project, &mail, record)?;
        let route = reopen::route_status(&mail, &peer)
            .unwrap_or_else(|_| "route inspection unavailable".into());
        Ok(
            json!({"address":peer.address,"session":peer.session,"fork":peer.fork,"source":source,"route":route}),
        )
    };
    inspect().unwrap_or_else(|e| json!({"reason":e.to_string()}))
}

fn identity(project: &Path, mail: &Mailbox, r: &Value) -> Result<(Peer, &'static str)> {
    let checkout = r["worktree"]
        .as_str()
        .map_or_else(|| project.to_owned(), |p| project.join(p));
    let harness =
        harness_identity::normalize(r["harness"].as_str().context("missing worker harness")?);
    let fork = local_store::fork_context(&checkout).map(|c| c.fork);
    ensure!(
        fork.as_deref() == r["fork_id"].as_str(),
        "worker checkout no longer matches the recorded fork"
    );
    let (peer, source) = if let Some(token) = r.get("worker_launch") {
        let path = mail.worker_path(Uuid::parse_str(token.as_str().context("invalid launch")?)?);
        let addr: Value = serde_json::from_slice(
            &fs::read(path).context("no native session observed for this attempt")?,
        )?;
        let addr = addr.as_str().context(
            "multiple native sessions observed; use an independently verified exact address",
        )?;
        (mail.resolve_recipient(addr)?, "launch")
    } else {
        (
            legacy(mail, r, &checkout, &harness, fork.as_deref())?,
            "original Claude task",
        )
    };
    ensure!(
        peer.harness == harness
            && peer.fork == fork
            && same_directory(&mail.checkout(&peer)?, &checkout)?,
        "worker identity or checkout changed"
    );
    Ok((peer, source))
}

fn legacy(
    mail: &Mailbox,
    r: &Value,
    checkout: &Path,
    harness: &str,
    fork: Option<&str>,
) -> Result<Peer> {
    #[cfg(not(target_os = "linux"))]
    let _ = (mail, r, checkout, harness, fork);
    #[cfg(target_os = "linux")]
    if harness == "claude" && r["attempt"] == 1 && r["outcome"].is_string() {
        use chrono::DateTime;
        use std::io::{BufRead, BufReader, Read};
        let start = DateTime::parse_from_rfc3339(r["ts"].as_str().context("no start time")?)?;
        let duration = r["duration_ms"].as_i64().context("no execution window")?;
        let expected = format!(
            "{}\n\n{}",
            super::SUBAGENT_CONTRACT,
            r["task"].as_str().context("no recorded task")?
        );
        let mut matched = None;
        for peer in mail
            .peers()?
            .into_iter()
            .filter(|p| p.harness == harness && p.fork.as_deref() == fork)
        {
            let elapsed = |t: &str| {
                DateTime::parse_from_rfc3339(t).is_ok_and(|t| {
                    (0..=duration.saturating_add(999)).contains(&(t - start).num_milliseconds())
                })
            };
            if !elapsed(&peer.registered_at) {
                continue;
            }
            let Some((file, _)) = reopen::native::locate(&peer, checkout)? else {
                continue;
            };
            for line in BufReader::new(fs::File::open(file)?.take(1024 * 1024)).lines() {
                let Ok(row) = serde_json::from_str::<Value>(&line?) else {
                    break;
                };
                if row["type"] != "user" {
                    continue;
                }
                if row["sessionId"] == peer.session
                    && row["isSidechain"] != true
                    && row["timestamp"].as_str().is_some_and(elapsed)
                    && row["message"]["content"] == expected
                    && row["cwd"]
                        .as_str()
                        .is_some_and(|p| same_directory(Path::new(p), checkout).unwrap_or(false))
                {
                    ensure!(
                        matched.replace(peer).is_none(),
                        "multiple original worker sessions match"
                    );
                }
                break;
            }
        }
        if let Some(peer) = matched {
            return Ok(peer);
        }
    }
    anyhow::bail!("no verified session for this legacy delegation; do not guess a recipient")
}
