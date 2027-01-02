//! Claude's FileChanged/asyncRewake hooks deliver through its own native
//! task-notification queue. Only a recorded user-row from that queue confirms
//! presentation. A crashed or cancelled submission remains indeterminate.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stateroot_core::{
    harness_install, local_store,
    peers::{ActivationRecord, DeliveryMode, Mailbox, Message, Peer},
    safe_io::{atomic_replace_json, ResourceMutationGuard},
};
use std::{
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const SIGNAL: &str = "claude-wake.json";
const WATCH: &str = "claude-watch.json";

#[derive(Serialize, Deserialize)]
struct Submission {
    transcript: PathBuf,
    offset: u64,
    #[serde(default)]
    batch: Vec<String>,
}

fn receiver_dir(mail: &Mailbox, peer: &Peer) -> Result<PathBuf> {
    let pending = mail.pending_dir(peer)?;
    Ok(pending
        .parent()
        .context("missing peer directory")?
        .to_owned())
}

fn transcript_path(raw: &Path, session: &str) -> Result<PathBuf> {
    // A fresh editor session can start watching before its first turn
    // creates the project directory or transcript. Never create either.
    let path = match raw.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = raw
                .parent()
                .context("missing Claude transcript directory")?;
            ensure!(
                raw.is_absolute() && raw.symlink_metadata().is_err(),
                "invalid Claude transcript"
            );
            let directory = if parent.try_exists()? {
                parent.canonicalize()?
            } else {
                ensure!(
                    parent.symlink_metadata().is_err(),
                    "invalid Claude directory"
                );
                parent
                    .parent()
                    .context("missing Claude projects root")?
                    .canonicalize()?
                    .join(parent.file_name().context("missing Claude project name")?)
            };
            directory.join(raw.file_name().context("missing transcript name")?)
        }
        Err(error) => return Err(error.into()),
    };
    let root = harness_install::paths::claude_projects_root(&harness_install::home_dir()?)
        .canonicalize()?;
    ensure!(
        path.starts_with(root)
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && path.file_stem().and_then(|s| s.to_str()) == Some(session),
        "Claude transcript does not belong to the registered session"
    );
    Ok(path)
}

fn submission_path(dir: &Path, message: &Message) -> PathBuf {
    dir.join(format!("claude-issued-{}.json", message.thread))
}

fn leg_for_thread(mail: &Mailbox, peer: &Peer, thread: &str) -> Result<Message> {
    let exchange = mail.thread(thread)?;
    if exchange.question.message.to == peer.address {
        return Ok(exchange.question.message);
    }
    if let Some(reply) = exchange
        .reply
        .filter(|reply| reply.message.to == peer.address)
    {
        return Ok(reply.message);
    }
    anyhow::bail!("retained exchange has no leg for the addressed Claude peer")
}

fn reconcile(mail: &Mailbox, peer: &Peer, dir: &Path, message: &Message) -> Result<bool> {
    let witness = submission_path(dir, message);
    let bytes = match fs::read(&witness) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let issued: Submission = serde_json::from_slice(&bytes)?;
    let transcript = transcript_path(&issued.transcript, &peer.session)?;
    if !issued.transcript.try_exists()? {
        return Ok(false);
    }
    let messages: Vec<Message> = if issued.batch.is_empty() {
        vec![message.clone()]
    } else {
        issued
            .batch
            .iter()
            .map(|thread| leg_for_thread(mail, peer, thread))
            .collect::<Result<Vec<_>>>()?
    };
    let file = fs::File::open(transcript)?;
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(issued.offset))?;
    let notice = super::peer::native_input_batch(&messages);
    for line in reader.lines() {
        let line = line?;
        if !messages
            .iter()
            .any(|message| line.contains(&message.thread))
        {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if row["sessionId"] != peer.session
            || row["type"] != "user"
            || row["isSidechain"] != false
            || row["promptSource"] != "system"
            || row.pointer("/origin/kind").and_then(Value::as_str) != Some("task-notification")
            || row.pointer("/origin/producer").and_then(Value::as_str) != Some("session-task")
        {
            continue;
        }
        let Some(content) = row.pointer("/message/content").and_then(Value::as_str) else {
            continue;
        };
        let same_checkout = row["cwd"]
            .as_str()
            .and_then(|cwd| local_store::find_project_root(Path::new(cwd)))
            .zip(mail.session_target(&peer.address, "claude")?)
            .is_some_and(|(root, (_, checkout))| {
                stateroot_core::path_identity::same_directory(&root, &checkout).unwrap_or(false)
            });
        if same_checkout && content.ends_with(&format!("{notice}\n\n</system-reminder>")) {
            let uuid = row["uuid"]
                .as_str()
                .context("Claude notification has no native ID")?
                .to_owned();
            for message in &messages {
                if !mail.delivery(message)?.presented {
                    mail.record_native(
                        message,
                        "claude-async-rewake",
                        DeliveryMode::Followup,
                        Some(&uuid),
                    )?;
                    mail.acknowledge(peer, &message.thread)?;
                }
            }
            return Ok(true);
        }
    }
    Ok(false)
}

fn active_activation(mail: &Mailbox, peer: &Peer, dir: &Path) -> Result<Option<ActivationRecord>> {
    let Some(active) = mail.activation_active(peer)? else {
        return Ok(None);
    };
    if active.route == "claude-async-rewake" {
        let current = fs::read(dir.join(WATCH))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
        if active.host.as_deref() != current.as_deref() {
            mail.update_activation(
                peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("watch generation changed or restarted"),
            )?;
            return Ok(None);
        }
    }
    Ok(Some(active))
}

fn reconcile_active(mail: &Mailbox, peer: &Peer, dir: &Path) -> Result<bool> {
    let Some(active) = active_activation(mail, peer, dir)? else {
        return Ok(false);
    };
    let mut any = false;
    for thread in &active.threads {
        let Ok(message) = leg_for_thread(mail, peer, thread) else {
            continue;
        };
        if reconcile(mail, peer, dir, &message)? {
            any = true;
        }
    }
    Ok(any)
}

fn managed_receiver(handler: &Value) -> bool {
    if handler["asyncRewake"] != true || handler["type"] != "command" {
        return false;
    }
    let Some(command) = harness_install::hooks::active_command(handler) else {
        return false;
    };
    command.ends_with(" hook claude_peer --harness claude-code")
        && harness_install::health::is_stateroot_hook_command(command)
}

fn waiting(mail: &Mailbox, peer: &Peer) -> Result<bool> {
    let dir = receiver_dir(mail, peer)?;
    Ok(dir.join("claude-stop-waiter.guard").try_exists()?
        && ResourceMutationGuard::acquire(dir.join("claude-stop-waiter"))?.is_none())
}

/// A process already running before hooks were installed reloads user
/// settings, but it cannot retroactively run SessionStart. A metadata-only
/// settings event lets its managed ConfigChange callback adopt just the
/// nominated inbox. Confirm the live owner through Claude's public listing.
fn adopt_running(
    peer: &Peer,
    checkout: &Path,
    dir: &Path,
    message: &Message,
    mail: &Mailbox,
) -> Result<Option<&'static str>> {
    let home = harness_install::paths::claude_root(&harness_install::home_dir()?);
    let settings = home.join("settings.json");
    let Ok(bytes) = fs::read(&settings) else {
        return Ok(None);
    };
    let config: Value = serde_json::from_slice(&bytes)?;

    if !config
        .pointer("/hooks/ConfigChange")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group["hooks"].as_array())
        .flatten()
        .any(managed_receiver)
    {
        return Ok(None);
    }
    let Some(list) = super::bounded_run(
        "claude",
        &["agents", "--json"],
        Duration::from_secs(3),
        true,
    )
    .filter(|run| run.success) else {
        return Ok(None);
    };
    let sessions: Vec<Value> = serde_json::from_str(&list.stdout)?;
    let mut matches = sessions.iter().filter(|row| {
        row["sessionId"] == peer.session
            && row["cwd"]
                .as_str()
                .and_then(|cwd| local_store::find_project_root(Path::new(cwd)))
                .is_some_and(|root| {
                    stateroot_core::path_identity::same_directory(&root, checkout).unwrap_or(false)
                })
    });
    let Some(row) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Ok(None);
    }
    let Some(pid) = row["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) else {
        return Ok(None);
    };
    if !stateroot_core::safe_io::pid_alive(pid) {
        return Ok(None);
    }
    let Some(started) = row["startedAt"].as_u64() else {
        return Ok(None);
    };
    let owner = json!({"pid":pid,"started_at":started,"thread":message.thread});
    let stamp = dir.join("claude-config-pulse.json");
    if fs::read(&stamp)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        != Some(owner.clone())
    {
        let settings = fs::OpenOptions::new().write(true).open(&settings)?;
        // Give Claude's settings watcher a chance to load newly installed
        // callbacks before its first activation event.
        if let Ok(age) = settings.metadata()?.modified()?.elapsed() {
            if let Some(delay) = Duration::from_secs(2).checked_sub(age) {
                std::thread::sleep(delay);
            }
        }
        if mail.delivery(message)?.state != "queued" {
            return Ok(Some(
                "Claude Code is already processing the addressed notice.",
            ));
        }
        settings.set_modified(SystemTime::now())?;
        atomic_replace_json(&stamp, &owner)?;
    }
    Ok(Some("Signalled the existing Claude Code session through its managed settings hook. Awaiting native presentation."))
}

/// Signal the private peer directory. A stored signal is also the nomination
/// for one-time ConfigChange adoption of an already-open pre-upgrade session.
pub(super) fn signal(mail: &Mailbox, message: &Message) -> Result<Option<&'static str>> {
    let Some((peer, checkout)) = mail.session_target(&message.to, "claude")? else {
        return Ok(None);
    };
    let own = Mailbox::open(&checkout)?;
    let dir = receiver_dir(&own, &peer)?;
    let _ = reconcile_active(&own, &peer, &dir)?;
    if reconcile(&own, &peer, &dir, message)? {
        return Ok(Some(
            "Claude Code presented the message in the addressed session.",
        ));
    }
    let delivery = own.delivery(message)?;
    if delivery.presented {
        return Ok(Some(
            "Already presented to the receiving Claude Code session.",
        ));
    }
    if delivery.state != "queued" {
        return Ok(Some(
            "Claude wake already submitted. Awaiting matching native transcript evidence.",
        ));
    }
    if let Some(active) = active_activation(&own, &peer, &dir)? {
        let offer_guard = ResourceMutationGuard::acquire(dir.join("claude-offer"))?;
        let requested_stale = active.state == "requested" && offer_guard.is_some();
        if requested_stale {
            // A hook crashed after recording its request and before accepting
            // the native notification. Release that evidence; the retained
            // row stays pending for transcript reconciliation and new mail
            // can be signalled without resubmitting the uncertain row.
            own.update_activation(
                &peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("abandoned requested Claude submission"),
            )?;
        } else {
            let signal = dir.join(SIGNAL);
            let current = fs::read(&signal)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok());
            if current.as_deref() != Some(message.thread.as_str())
                && ResourceMutationGuard::acquire(dir.join("claude-signal"))?.is_some()
            {
                atomic_replace_json(&signal, &json!(message.thread))?;
            }
            return Ok(Some(super::peer::COALESCED_WAKE));
        }
    }
    let Some(_signal) = ResourceMutationGuard::acquire(dir.join("claude-signal"))? else {
        return Ok(Some("The addressed Claude inbox is being signalled."));
    };
    let signal = dir.join(SIGNAL);
    atomic_replace_json(&signal, &json!(message.thread))?;
    if waiting(&own, &peer)? {
        return Ok(Some(
            "Signalled the addressed Claude Code waiting hook. Awaiting native presentation.",
        ));
    }
    Ok(adopt_running(&peer, &checkout, &dir, message, &own)?.or(Some("Queued for the addressed Claude Code inbox. An armed native receiver has not been confirmed.")))
}

fn offer(
    mail: &Mailbox,
    peer: &Peer,
    dir: &Path,
    transcript: &Path,
    only: Option<&str>,
    generation: Option<&[u8]>,
) -> Result<u8> {
    let mut remaining = Vec::new();
    for message in mail.inbox(peer, usize::MAX)? {
        if only.is_some_and(|thread| thread != message.thread) {
            continue;
        }
        if reconcile(mail, peer, dir, &message)? {
            continue;
        }
        remaining.push(message);
    }
    if remaining.is_empty() {
        return Ok(0);
    }
    let Some(_offer_guard) = ResourceMutationGuard::acquire(dir.join("claude-offer"))? else {
        return Ok(0);
    };
    let mut accepted_active = false;
    let current_watch = fs::read(dir.join(WATCH))
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    for active in mail.activation_pending(peer)? {
        if active.route == "claude-async-rewake"
            && active.host.as_deref() != current_watch.as_deref()
        {
            mail.update_activation(
                peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("watch generation changed or restarted"),
            )?;
            continue;
        }
        if active.state == "requested" {
            // The accepting hook never returned. Keep each retained row
            // pending for transcript reconciliation, never resubmit it here.
            mail.update_activation(
                peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("abandoned requested Claude submission"),
            )?;
        } else if active.state == "accepted" {
            accepted_active = true;
        }
    }
    if remaining
        .iter()
        .any(|message| message.mode == DeliveryMode::Steer)
    {
        // Explicit steering is delivered without waiting behind ordinary
        // retained follow-ups.
        remaining.retain(|message| message.mode == DeliveryMode::Steer);
    } else if accepted_active {
        // One accepted notification activation stays outstanding. Its
        // retained rows must present before another activation is made.
        return Ok(0);
    }
    remaining.truncate(stateroot_core::peers::MAX_BATCH_MESSAGES);
    let mut claimed = Vec::new();
    for message in remaining {
        let Some(offer) = mail.offer_thread(peer, None, &message.thread)? else {
            continue;
        };
        if mail.delivery(&offer.1)?.state != "queued" {
            continue;
        }
        claimed.push(offer);
    }
    if claimed.is_empty() {
        return Ok(0);
    }
    let threads = claimed
        .iter()
        .map(|(_, message)| message.thread.clone())
        .collect::<Vec<_>>();
    let messages = claimed
        .iter()
        .map(|(_, message)| message.clone())
        .collect::<Vec<_>>();
    let _scope = stateroot_core::safe_io::ResourceLock::acquire(dir.join("claude-scope.lock"))?;
    if fs::read(dir.join(WATCH)).ok().as_deref() != generation {
        return Ok(0);
    }
    let offset = match fs::metadata(transcript) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    let host = fs::read(dir.join(WATCH))
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    let batch = uuid::Uuid::now_v7().to_string();
    for message in &messages {
        atomic_replace_json(
            &submission_path(dir, message),
            &serde_json::to_value(Submission {
                transcript: transcript.to_owned(),
                offset,
                batch: threads.clone(),
            })?,
        )?;
        mail.record_receiver_attempt(message)?;
    }
    mail.record_activation_messages(
        peer,
        &batch,
        "claude-async-rewake",
        &messages,
        "requested",
        host.as_deref(),
        None,
    )?;
    let _guards = claimed;
    mail.update_activation(peer, &batch, Some("accepted"), None, None, None)?;
    eprintln!("{}", super::peer::native_input_batch(&messages));
    Ok(2)
}

/// The hook payload comes from Claude itself. Missing or anonymous native
/// identities never fall back to the most recent conversation or active fork.
pub(super) async fn hook(payload: &Value, background_waiter: bool) -> Result<u8> {
    let Some(event) = payload["hook_event_name"].as_str() else {
        return Ok(0);
    };
    if !matches!(
        event,
        "SessionStart" | "SessionEnd" | "FileChanged" | "ConfigChange" | "Stop" | "CwdChanged"
    ) || (background_waiter && !matches!(event, "CwdChanged" | "SessionStart"))
    {
        return Ok(0);
    }
    let Some(session) = super::peer::observed_session("claude-code", payload) else {
        return Ok(0);
    };
    if uuid::Uuid::parse_str(session).is_err() {
        return Ok(0);
    }
    let project = |key: &str| {
        payload[key]
            .as_str()
            .and_then(|cwd| local_store::find_project_root(Path::new(cwd)))
    };
    let root = if event == "CwdChanged" {
        project("new_cwd")
    } else {
        project("cwd")
    };
    if event == "CwdChanged" && !background_waiter {
        if let Some(old) = project("old_cwd") {
            if !root.as_ref().is_some_and(|new| {
                stateroot_core::path_identity::same_directory(&old, new).unwrap_or(false)
            }) {
                let old_mail = Mailbox::open(&old)?;
                if let Some(old_peer) = old_mail.session_peer("claude", session)? {
                    let old_dir = receiver_dir(&old_mail, &old_peer)?;
                    let _scope = stateroot_core::safe_io::ResourceLock::acquire(
                        old_dir.join("claude-scope.lock"),
                    )?;
                    atomic_replace_json(&old_dir.join(WATCH), &Value::Null)?;
                }
            }
        }
        if root.is_none() {
            println!(
                "{}",
                json!({"hookSpecificOutput":{"hookEventName":"CwdChanged","watchPaths":[]}})
            );
        }
    }
    let Some(root) = root else {
        return Ok(0);
    };
    let mail = Mailbox::open(&root)?;
    let peer = super::peer::create::register(&mail, &root, "claude-code", session)?;
    let dir = receiver_dir(&mail, &peer)?;
    let signal = dir.join(SIGNAL);
    let watch = dir.join(WATCH);
    let pending = mail.pending_dir(&peer)?;

    if event == "SessionEnd" {
        let _scope = stateroot_core::safe_io::ResourceLock::acquire(dir.join("claude-scope.lock"))?;
        atomic_replace_json(&watch, &Value::Null)?;
        return Ok(0);
    }
    if matches!(event, "SessionStart" | "CwdChanged") && !background_waiter {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&signal)?;
        let _scope = stateroot_core::safe_io::ResourceLock::acquire(dir.join("claude-scope.lock"))?;
        if event == "SessionStart" || !active_generation(&watch) {
            atomic_replace_json(&watch, &json!(uuid::Uuid::new_v4().to_string()))?;
        }
        println!(
            "{}",
            json!({"hookSpecificOutput":{"hookEventName":event,"watchPaths":[pending,signal]}})
        );
        return Ok(0);
    }
    let Some(raw) = payload["transcript_path"].as_str() else {
        return Ok(0);
    };
    if background_waiter {
        // Claude can run both scope handlers in parallel. Only the
        // synchronous handler may open a binding; an obsolete waiter cannot
        // revive a checkout the session has already left.
        for _ in 0..50 {
            if active_generation(&watch) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if !active_generation(&watch) {
            return Ok(0);
        }
    }
    let generation = fs::read(&watch).ok();
    if generation
        .as_deref()
        .is_some_and(|bytes| serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v.is_null()))
    {
        return Ok(0);
    }
    let transcript = transcript_path(Path::new(raw), session)?;
    if event == "FileChanged" {
        let Some(path) = payload["file_path"].as_str().map(Path::new) else {
            return Ok(0);
        };
        if payload["event"] == "unlink" {
            return Ok(0);
        }
        let only = if path == signal {
            None
        } else if path.extension().is_some_and(|ext| ext == "json")
            && path.parent().is_some_and(|parent| {
                stateroot_core::path_identity::same_directory(parent, &pending).unwrap_or(false)
            })
        {
            path.file_stem().and_then(|name| name.to_str())
        } else {
            return Ok(0);
        };
        return offer(&mail, &peer, &dir, &transcript, only, generation.as_deref());
    }

    let changed = || {
        (
            fs::metadata(&signal).and_then(|m| m.modified()).ok(),
            fs::metadata(&pending).and_then(|m| m.modified()).ok(),
            fs::metadata(&watch).and_then(|m| m.modified()).ok(),
        )
    };
    let mut modified = changed();
    let nominated = fs::read(&signal)
        .ok()
        .and_then(|b| serde_json::from_slice::<String>(&b).ok());
    if event == "Stop" || background_waiter || nominated.is_some() {
        let code = offer(
            &mail,
            &peer,
            &dir,
            &transcript,
            if event == "ConfigChange" {
                nominated.as_deref()
            } else {
                None
            },
            generation.as_deref(),
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    // Print mode exits with its answer. Waiting here for the next turn
    // keeps the child alive after the answer and blocks its delegation.
    if std::env::var("STATEROOT_CLAUDE_ONESHOT").as_deref() == Ok("1") {
        return Ok(0);
    }
    // DrvFs can accept a native file watch without reporting an external
    // write. A single Claude-owned background hook covers that case and
    // sessions which were already running before SessionStart was installed.
    let wait_lock = dir.join("claude-stop-waiter");
    let mut worker = ResourceMutationGuard::acquire(&wait_lock)?;
    if worker.is_none() && background_waiter {
        // A very fast switch back may still have the previous generation's
        // waiter releasing the lock at its next tick.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        worker = ResourceMutationGuard::acquire(&wait_lock)?;
    }
    let Some(_worker) = worker else {
        return Ok(0);
    };
    let mut last_check = std::time::Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !dir.is_dir() {
            return Ok(0);
        }
        let next = changed();
        if next == modified && last_check.elapsed() < Duration::from_secs(30) {
            continue;
        }
        modified = next;
        last_check = std::time::Instant::now();
        // SessionEnd/clear retires the listener even if the editor process
        // remains alive and starts a different conversation in the same cwd.
        if fs::read(&watch).ok() != generation {
            return Ok(0);
        }
        let code = offer(&mail, &peer, &dir, &transcript, None, generation.as_deref())?;
        if code != 0 {
            return Ok(code);
        }
    }
}

fn active_generation(watch: &Path) -> bool {
    fs::read(watch)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receiver_recognizes_active_managed_hook_only() {
        for executable in [
            "stateroot",
            "/home/test/.local/bin/stateroot",
            "\"C:/User Apps/stateroot.exe\"",
        ] {
            let mut hook = json!({"type":"command", "asyncRewake":true,
                "command":format!("{executable} hook claude_peer --harness claude-code")});
            assert!(managed_receiver(&hook));
            hook["asyncRewake"] = json!(false);
            assert!(!managed_receiver(&hook));
        }
        for command in [
            "echo stateroot hook claude_peer --harness claude-code",
            "stateroot hook claude_peer_wait --harness claude-code",
            "stateroot hook claude_peer --harness codex",
        ] {
            assert!(!managed_receiver(
                &json!({"type":"command", "asyncRewake":true,"command":command})
            ));
        }
    }
}
