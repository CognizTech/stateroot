//! Claude's FileChanged/asyncRewake hooks deliver through its own native
//! task-notification queue. Only a recorded user-row from that queue confirms
//! presentation. A crashed or cancelled submission remains indeterminate.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stateroot_core::{
    harness_install, local_store,
    peers::{DeliveryMode, Mailbox, Message, Peer},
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
}

fn receiver_dir(mail: &Mailbox, peer: &Peer) -> Result<PathBuf> {
    let pending = mail.pending_dir(peer)?;
    Ok(pending
        .parent()
        .context("missing peer directory")?
        .to_owned())
}

fn transcript_path(raw: &Path, session: &str) -> Result<PathBuf> {
    let path = raw.canonicalize()?;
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

fn reconcile(mail: &Mailbox, peer: &Peer, dir: &Path, message: &Message) -> Result<bool> {
    let witness = submission_path(dir, message);
    let bytes = match fs::read(&witness) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let issued: Submission = serde_json::from_slice(&bytes)?;
    let transcript = transcript_path(&issued.transcript, &peer.session)?;
    let file = fs::File::open(transcript)?;
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(issued.offset))?;
    let notice = super::peer::native_input(message);
    for line in reader.lines() {
        let line = line?;
        if !line.contains(&message.thread) {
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
                .context("Claude notification has no native ID")?;
            mail.record_native(
                message,
                "claude-async-rewake",
                DeliveryMode::Followup,
                Some(uuid),
            )?;
            mail.acknowledge(peer, &message.thread)?;
            return Ok(true);
        }
    }
    Ok(false)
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
    let command = harness_install::paths::hook_command("claude-code", "claude_peer");
    if !config
        .pointer("/hooks/ConfigChange")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| group["hooks"].as_array())
        .flatten()
        .any(|handler| handler["command"] == command && handler["asyncRewake"] == true)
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
    let Some(_signal) = ResourceMutationGuard::acquire(dir.join("claude-signal"))? else {
        return Ok(Some("The addressed Claude inbox is being signalled."));
    };
    let signal = dir.join(SIGNAL);
    atomic_replace_json(&signal, &json!(message.thread))?;
    if dir.join("claude-stop-waiter.guard").try_exists()?
        && ResourceMutationGuard::acquire(dir.join("claude-stop-waiter"))?.is_none()
    {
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
    for message in mail.inbox(peer, usize::MAX)? {
        if only.is_some_and(|thread| thread != message.thread) {
            continue;
        }
        if reconcile(mail, peer, dir, &message)? {
            continue;
        }
        let Some((_guard, offered)) = mail.offer_thread(peer, None, &message.thread)? else {
            continue;
        };
        if mail.delivery(&offered)?.state != "queued" {
            continue;
        }
        let _scope = stateroot_core::safe_io::ResourceLock::acquire(dir.join("claude-scope.lock"))?;
        if fs::read(dir.join(WATCH)).ok().as_deref() != generation {
            return Ok(0);
        }
        let offset = fs::metadata(transcript)?.len();
        atomic_replace_json(
            &submission_path(dir, &offered),
            &serde_json::to_value(Submission {
                transcript: transcript.to_owned(),
                offset,
            })?,
        )?;
        mail.record_receiver_attempt(&offered)?;
        eprintln!("{}", super::peer::native_input(&offered));
        return Ok(2);
    }
    Ok(0)
}

/// The hook payload comes from Claude itself. Missing or anonymous native
/// identities never fall back to the most recent conversation or active fork.
pub(super) async fn hook(payload: &Value, cwd_waiter: bool) -> Result<u8> {
    let Some(event) = payload["hook_event_name"].as_str() else {
        return Ok(0);
    };
    if !matches!(
        event,
        "SessionStart" | "SessionEnd" | "FileChanged" | "ConfigChange" | "Stop" | "CwdChanged"
    ) || (cwd_waiter && event != "CwdChanged")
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
    if event == "CwdChanged" && !cwd_waiter {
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
    if event == "SessionStart" || (event == "CwdChanged" && !cwd_waiter) {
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
    // ConfigChange can fire before the first native transcript row exists.
    if !Path::new(raw).try_exists()? {
        return Ok(0);
    }
    if cwd_waiter {
        // Claude can run both CwdChanged handlers in parallel. Only the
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
    if event == "Stop" || cwd_waiter || nominated.is_some() {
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
    if worker.is_none() && cwd_waiter {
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
