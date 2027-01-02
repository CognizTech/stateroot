//! Reconcile local delegation notices before recovery or another native wake.
//! Only actual native user input can compensate for a missing submit hook.
use super::{native_input_batch, Mailbox, Message, Peer};
use anyhow::{Context, Result};
use serde_json::Value;
use stateroot_core::{harness_install, local_store, path_identity};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Retire only this peer's own immutable system notifications. Receipts from
/// another checkout do not transfer to a session with the same native ID.
pub(super) async fn reconcile(mail: &Mailbox, peer: &Peer) -> Result<()> {
    let pending = mail.pending_notices(peer)?;
    if pending.is_empty() {
        return Ok(());
    }
    let checkout = mail.checkout(peer)?;
    let inbox = Mailbox::open(&checkout)?;
    anyhow::ensure!(
        inbox.project_id() == mail.project_id()
            && inbox.own(&peer.address, Some(&peer.harness))? == *peer,
        "notice checkout changed"
    );
    if peer.harness == "codex" {
        if let Err(err) = confirm_native(&inbox, peer, &checkout, &pending) {
            tracing::debug!("Codex delivery evidence unavailable: {err:#}");
        }
    }
    #[cfg(unix)]
    let mut retry = Vec::new();
    for message in pending {
        let delivery = inbox.delivery(&message)?;
        if delivery.resolution.is_none() {
            continue;
        }
        inbox.retire_notice(peer, &message, false)?;
        #[cfg(unix)]
        if delivery.native.is_some() && peer.harness == "codex" {
            retry.push(message.thread);
        }
    }
    #[cfg(unix)]
    if !retry.is_empty() {
        // One bounded window per recipient, including offline hosts. A busy
        // or unavailable session leaves the exact request for the next sweep.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            for thread in retry {
                super::super::peer_codex::acknowledged(&inbox, peer, &thread).await;
            }
        })
        .await;
    }
    Ok(())
}

fn transcript(peer: &Peer) -> Result<Option<PathBuf>> {
    if uuid::Uuid::parse_str(&peer.session).is_err() {
        return Ok(None);
    }
    let home = harness_install::home_dir()?;
    let profile = harness_install::paths::codex_root(&home);
    let db = profile.join("state_5.sqlite");
    if !db.is_file() {
        return Ok(None);
    }
    let db = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(100))?;
    let mut query =
        db.prepare("SELECT rollout_path FROM threads WHERE id=?1 AND archived=0 LIMIT 2")?;
    let paths = query
        .query_map([&peer.session], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let [file] = paths.as_slice() else {
        return Ok(None);
    };
    let path = Path::new(file).canonicalize()?;
    if !path.starts_with(profile.join("sessions").canonicalize()?)
        || !path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
            s.starts_with("rollout-") && s.ends_with(&format!("-{}.jsonl", peer.session))
        })
    {
        return Ok(None);
    }
    Ok(Some(path))
}

fn matching_checkout(value: &Value, checkout: &Path) -> bool {
    value
        .as_str()
        .and_then(|cwd| local_store::find_project_root(Path::new(cwd)))
        .is_some_and(|project| path_identity::same_directory(&project, checkout).unwrap_or(false))
}

fn user_prompt(row: &Value) -> Option<&str> {
    let payload = &row["payload"];
    match (row["type"].as_str()?, payload["type"].as_str()?) {
        ("event_msg", "user_message") => payload["message"].as_str(),
        ("response_item", "message") if payload["role"] == "user" => {
            let [item] = payload["content"].as_array()?.as_slice() else {
                return None;
            };
            if item["type"] != "input_text" {
                return None;
            }
            item["text"].as_str()
        }
        _ => None,
    }
}

pub(super) fn confirm_native(
    mail: &Mailbox,
    peer: &Peer,
    checkout: &Path,
    pending: &[Message],
) -> Result<()> {
    let mut expected = HashMap::new();
    for message in pending {
        let leg = mail.delivery(message)?;
        let Some(receipt) = leg.native else { continue };
        if leg.presented
            || !matches!(
                receipt.route.as_str(),
                "codex-editor-queue" | "codex-app-server" | "codex"
            )
            || receipt.native_id.as_deref().is_none_or(str::is_empty)
        {
            continue;
        }
        let Some(sent) = chrono::DateTime::parse_from_rfc3339(&message.sent_at).ok() else {
            continue;
        };
        let batch = if let Some(group) = leg.grouping {
            if group.threads.is_empty()
                || group.threads.len() > stateroot_core::peers::MAX_BATCH_MESSAGES
            {
                continue;
            }
            let mut rows = Vec::new();
            for thread in &group.threads {
                let Some(other) = mail.delivery_by_thread(peer, thread)? else {
                    break;
                };
                if other.native.as_ref().is_none_or(|other| {
                    other.native_id != receipt.native_id || other.route != receipt.route
                }) {
                    break;
                }
                rows.push(other.message);
            }
            if rows.len() != group.threads.len() {
                continue;
            }
            rows
        } else {
            vec![message.clone()]
        };
        expected
            .entry(native_input_batch(&batch))
            .or_insert_with(Vec::new)
            .push((message.thread.clone(), sent));
    }
    if expected.is_empty() {
        return Ok(());
    }
    let Some(path) = transcript(peer)? else {
        return Ok(());
    };
    // A busy conversation may stay in the queue for hours. A service
    // sweep need not parse the same tail again until the file or pending
    // deliveries change. A cache hit can never create a receipt.
    type ScanStamp = (u64, std::time::SystemTime, Vec<String>);
    static SCANS: std::sync::LazyLock<std::sync::Mutex<HashMap<PathBuf, ScanStamp>>> =
        std::sync::LazyLock::new(Default::default);
    let stamp = path.metadata().ok().and_then(|m| {
        let modified = m.modified().ok()?;
        let mut threads: Vec<_> = expected
            .values()
            .flatten()
            .map(|(id, _)| id.clone())
            .collect();
        threads.sort_unstable();
        Some((m.len(), modified, threads))
    });
    if stamp.as_ref().is_some_and(|current| {
        SCANS
            .lock()
            .is_ok_and(|map| map.get(&path) == Some(current))
    }) {
        return Ok(());
    }
    confirm_file(mail, peer, checkout, &path, expected)?;
    if let (Some(stamp), Ok(mut map)) = (stamp, SCANS.lock()) {
        if map.len() >= 128 {
            map.clear();
        }
        map.insert(path, stamp);
    }
    Ok(())
}

type NativeProofs = HashMap<String, Vec<(String, chrono::DateTime<chrono::FixedOffset>)>>;

fn confirm_file(
    mail: &Mailbox,
    peer: &Peer,
    checkout: &Path,
    path: &Path,
    mut expected: NativeProofs,
) -> Result<()> {
    let mut file = File::open(path)?;
    let mut header = String::new();
    BufReader::new((&mut file).take(512 * 1024)).read_line(&mut header)?;
    let header: Value = serde_json::from_str(&header)?;
    if header["type"] != "session_meta"
        || header["payload"]["id"] != peer.session
        || !matching_checkout(&header["payload"]["cwd"], checkout)
    {
        return Ok(());
    }
    // Never scan the whole session store. An inaccessible or truncated tail
    // leaves admission unresolved. Read only complete JSONL rows.
    const LIMIT: u64 = 2 * 1024 * 1024;
    let offset = file.metadata()?.len().saturating_sub(LIMIT);
    file.seek(SeekFrom::Start(offset))?;
    let mut tail = Vec::new();
    file.take(LIMIT).read_to_end(&mut tail)?;
    let mut same = offset == 0;
    for bytes in tail
        .split_inclusive(|b| *b == b'\n')
        .skip(usize::from(offset != 0))
    {
        if !bytes.ends_with(b"\n") {
            break;
        }
        let Ok(line) = std::str::from_utf8(bytes) else {
            continue;
        };
        if !line.contains("StateRoot peer delivery ")
            && !line.contains("session_meta")
            && !line.contains("turn_context")
        {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = &row["payload"];
        if row["type"] == "session_meta" {
            if payload["id"] != peer.session {
                return Ok(());
            }
            same = matching_checkout(&payload["cwd"], checkout);
        } else if row["type"] == "turn_context" && payload.get("cwd").is_some() {
            same = matching_checkout(&payload["cwd"], checkout);
        }
        if !same {
            continue;
        }
        let Some(prompt) = user_prompt(&row) else {
            continue;
        };
        let Some(items) = expected.get(prompt) else {
            continue;
        };
        let Some(at) = row["timestamp"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        else {
            continue;
        };
        if items.iter().any(|(_, sent)| at < *sent) {
            continue;
        }
        for (thread, _) in items {
            mail.acknowledge(peer, thread)
                .context("record verified Codex presentation")?;
        }
        expected.remove(prompt);
        if expected.is_empty() {
            break;
        }
    }
    Ok(())
}
