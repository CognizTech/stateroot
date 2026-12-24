//! Reopen a retained peer after a qualified native owner exits.
//! Local evidence is deliberately kept beside the exact peer's mailbox.
use super::create;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use stateroot_core::{
    config, harness_install, path_identity,
    peers::{Mailbox, Message, Peer},
    roots, safe_io,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Route {
    scope: String,
    checkout: PathBuf,
    search: Vec<PathBuf>,
    owner: Owner,
    attempted: Option<String>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Owner {
    Unqualified,
    #[cfg(target_os = "linux")]
    Retained {
        transcript: PathBuf,
    },
    Managed {
        launch: String,
    },
    #[cfg(target_os = "linux")]
    Native {
        pid: u32,
        birth: u64,
        namespace: String,
        transcript: PathBuf,
    },
}

fn path(mail: &Mailbox, peer: &Peer) -> Result<PathBuf> {
    Ok(mail
        .pending_dir(peer)?
        .parent()
        .context("missing peer mailbox")?
        .join("reopen.json"))
}

fn scope(peer: &Peer) -> Result<String> {
    scope_for(peer, std::env::var_os("WSL_DISTRO_NAME"))
}

fn scope_for(peer: &Peer, distro: Option<std::ffi::OsString>) -> Result<String> {
    let home = harness_install::home_dir()?;
    let cfg = config::config_dir()?;
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    // A service must use the same native profile as the observed conversation.
    let profile = match peer.harness.as_str() {
        "codex" => harness_install::paths::codex_root(&home),
        "claude" => harness_install::paths::claude_root(&home),
        "codebuddy" => harness_install::paths::codebuddy_root(&home),
        "commandcode" => home.join(".commandcode"),
        "pi" => harness_install::paths::pi_agent_root(&home),
        _ => home.clone(),
    };
    let data = serde_json::to_vec(&(
        std::env::consts::OS,
        distro,
        path_identity::equivalent_project_key(&cfg),
        path_identity::equivalent_project_key(&profile),
        var("PI_CODING_AGENT_SESSION_DIR"),
    ))?;
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(data)))
}

impl Route {
    fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        Ok(safe_io::atomic_replace_json(
            path,
            &serde_json::to_value(self)?,
        )?)
    }

    fn local(&self, peer: &Peer, checkout: &Path) -> Result<bool> {
        if !path_identity::same_directory(&self.checkout, checkout)? {
            return Ok(false);
        }
        if self.scope == scope(peer)? {
            return Ok(true);
        }
        // Some WSL launchers scrub the distro variable. Recover only the
        // actual local distro and still compare the entire profile hash.
        #[cfg(target_os = "linux")]
        if std::env::var_os("WSL_DISTRO_NAME").is_none()
            && crate::commands::editor_extensions::is_wsl()
        {
            let distro = crate::commands::bounded_run(
                "/usr/bin/wslpath",
                &["-w", "/"],
                std::time::Duration::from_secs(1),
                true,
            )
            .filter(|output| output.success)
            .and_then(|output| {
                crate::commands::service::distro_from_host_path(output.stdout.trim())
            });
            if let Some(distro) = distro {
                return Ok(self.scope == scope_for(peer, Some(distro.into()))?);
            }
        }
        Ok(false)
    }

    fn ended(&self, mail: &Mailbox, peer: &Peer) -> Result<bool> {
        match &self.owner {
            Owner::Managed { launch } => create::ended(mail, Uuid::parse_str(launch)?, peer),
            Owner::Unqualified => Ok(false),
            #[cfg(target_os = "linux")]
            Owner::Retained { transcript } => Ok(native::matches_transcript(
                peer,
                &self.checkout,
                transcript,
            )? && native::closed_history(peer, transcript)?),
            #[cfg(target_os = "linux")]
            Owner::Native {
                pid,
                birth,
                namespace,
                transcript,
            } => {
                if safe_io::host_namespace() != Some(namespace.as_str()) {
                    // A new boot/PID namespace cannot be probed using the
                    // old PID. Re-qualify the same local native history.
                    return Ok(
                        native::matches_transcript(peer, &self.checkout, transcript)?
                            && native::closed_history(peer, transcript)?,
                    );
                }
                if safe_io::native_process_start_token(*pid) == Some(*birth)
                    || (Path::new(&format!("/proc/{pid}")).exists()
                        && safe_io::native_process_start_token(*pid).is_none())
                {
                    return Ok(false);
                }
                // A second client may have opened that transcript since the
                // observed owner exited. Inspect current native descriptors.
                Ok(
                    native::matches_transcript(peer, &self.checkout, transcript)?
                        && native::claude_live(peer)? != Some(true)
                        && !native::has_live_owner(peer, transcript)?,
                )
            }
        }
    }
}

fn record(mail: &Mailbox, peer: &Peer, checkout: &Path, owner: Owner) -> Result<()> {
    if !create::resume_supported(&peer.harness) {
        return Ok(());
    }
    let file = path(mail, peer)?;
    let _lock = safe_io::ResourceLock::acquire(file.with_extension("lock"))?;
    let previous = Route::read(&file)?;
    let scope = scope(peer)?;
    if previous
        .as_ref()
        .is_some_and(|r| r.scope == scope && r.owner == owner && r.checkout == checkout)
    {
        return Ok(());
    }
    let attempted = previous.and_then(|r| r.attempted);
    Route {
        scope,
        checkout: checkout.to_owned(),
        search: std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .collect(),
        owner,
        attempted,
    }
    .save(&file)
}

pub(super) fn managed(mail: &Mailbox, peer: &Peer, launch: Uuid, checkout: &Path) -> Result<()> {
    record(
        mail,
        peer,
        checkout,
        Owner::Managed {
            launch: launch.to_string(),
        },
    )
}

pub(super) fn observe(
    mail: &Mailbox,
    peer: &Peer,
    checkout: &Path,
    payload: &serde_json::Value,
) -> Result<()> {
    if std::env::var_os("STATEROOT_PEER_START").is_some()
        || !create::resume_supported(&peer.harness)
    {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if let Some(owner) = native::owner(peer, checkout, payload)? {
        return record(mail, peer, checkout, owner);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = payload;
    // A native hook from a manually reopened conversation invalidates an
    // earlier terminal's exit proof, even if its new owner is unavailable.
    if path(mail, peer)?.try_exists()? {
        record(mail, peer, checkout, Owner::Unqualified)?;
    }
    Ok(())
}

// A startup hook may have run before the transcript existed. Recheck the
// same native profile and checkout after exit, under the usual closure rules.
fn candidate(peer: &Peer, checkout: &Path, file: &Path) -> Result<Option<Route>> {
    let prior = Route::read(file)?;
    #[cfg(target_os = "linux")]
    {
        let eligible = match &prior {
            None => true,
            Some(r) => {
                peer.harness == "claude"
                    && r.owner == Owner::Unqualified
                    && r.attempted.is_none()
                    && r.local(peer, checkout)?
            }
        };
        if eligible {
            if let Some((transcript, native_checkout)) = native::locate(peer, checkout)? {
                if native::closed_history(peer, &transcript)? {
                    return Ok(Some(Route {
                        scope: scope(peer)?,
                        checkout: native_checkout,
                        search: std::env::split_paths(
                            &std::env::var_os("PATH").unwrap_or_default(),
                        )
                        .filter(|p| p.is_absolute())
                        .collect(),
                        owner: Owner::Retained { transcript },
                        attempted: None,
                    }));
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (peer, checkout);
    Ok(prior)
}

fn blocked_checkout(mail: &Mailbox, peer: &Peer, checkout: &Path) -> Result<Option<String>> {
    if let Some(fork) = &peer.fork {
        if let Err(e) = roots::validate_fork_execution(
            &roots::retained_storage_owner(checkout)?,
            fork,
            checkout,
        ) {
            return Ok(Some(format!("original fork cannot admit work: {e}")));
        }
    }
    if mail.peers()?.iter().any(|p| {
        p.harness == peer.harness && p.session == peer.session && p.address != peer.address
    }) {
        // A Claude worker can run tools in several forks. Only its unique
        // native transcript, current checkout and confirmed exit can settle
        // which registration can actually resume the conversation.
        #[cfg(target_os = "linux")]
        if peer.harness == "claude" {
            if let Some((transcript, _)) = native::locate(peer, checkout)? {
                if native::closed_history(peer, &transcript)? {
                    return Ok(None);
                }
            }
        }
        return Ok(Some(
            "This native session also has a registration on another checkout.".into(),
        ));
    }
    Ok(None)
}

pub(in crate::commands) fn route_status(mail: &Mailbox, peer: &Peer) -> Result<String> {
    let checkout = mail.checkout(peer)?;
    if let Some(reason) = blocked_checkout(mail, peer, &checkout)? {
        return Ok(reason);
    }
    let Some(route) = candidate(peer, &checkout, &path(mail, peer)?)? else {
        return Ok("registered, wake unconfirmed".into());
    };
    if !route.local(peer, &checkout)? {
        return Ok("different local profile or checkout".into());
    }
    if route.owner == Owner::Unqualified {
        return Ok("no verified exit evidence".into());
    }
    if route.ended(mail, peer)? {
        return Ok("closed, eligible for exact resume".into());
    }
    Ok("registered, closure unconfirmed".into())
}

pub(super) fn has_route(mail: &Mailbox, peer: &Peer) -> bool {
    create::resume_supported(&peer.harness) && path(mail, peer).is_ok_and(|p| p.is_file())
}

pub(super) fn retained(mail: &Mailbox, peer: &Peer) -> Result<bool> {
    let Some(route) = Route::read(&path(mail, peer)?)? else {
        return Ok(false);
    };
    let checkout = mail.checkout(peer)?;
    route.local(peer, &checkout)
}

/// Called for a newly requested peer send or a due scheduled occurrence.
/// Background recovery only calls this for new messages with retained launch intent.
pub(in crate::commands) fn try_start(mail: &Mailbox, msg: &Message) -> Result<Option<String>> {
    let peer = mail.resolve_recipient(&msg.to)?;
    if !create::resume_supported(&peer.harness) || msg.is_delegation_notice() {
        return Ok(None);
    }
    if mail.delivery(msg)?.state != "queued" {
        return Ok(None);
    }
    let checkout = mail.checkout(&peer)?;
    let file = path(mail, &peer)?;
    let _lock = safe_io::ResourceLock::acquire(file.with_extension("lock"))?;
    let Some(mut route) = candidate(&peer, &checkout, &file)? else {
        return Ok(None);
    };
    if !route.local(&peer, &checkout)? || !route.ended(mail, &peer)? {
        return Ok(None);
    }
    if route.attempted.as_deref() == Some(&msg.thread) {
        return Ok(Some(
            "The previous relaunch attempt is retained. Inspect the launch before retrying.".into(),
        ));
    }
    // Native routes require exact IDs and must never guess from recency.
    if Uuid::parse_str(&peer.session).is_err() {
        return Ok(None);
    }
    if mail.delivery(msg)?.state != "queued" {
        return Ok(None);
    }
    if let Some(reason) = blocked_checkout(mail, &peer, &checkout)? {
        return Ok(Some(format!("Queued. {reason}")));
    }
    let id = Uuid::now_v7();
    let search = std::env::join_paths(&route.search)?;
    // The mailbox checkout is a physical locator. The native harness may
    // index its existing transcript using the exact spelling it observed.
    let launch_dir = route.checkout.clone();
    create::reserve_reopen(mail, &peer, msg, id, &launch_dir)?;
    route.owner = Owner::Managed {
        launch: id.to_string(),
    };
    route.attempted = Some(msg.thread.clone());
    route.save(&file)?;
    drop(_lock);
    create::start_reopen(mail, id, &launch_dir, Some(&search))?;
    Ok(Some(format!("Reopening the addressed native conversation, launch {id}. The message remains queued until presentation. Inspect with stateroot peer status {id}.")))
}

#[cfg(target_os = "linux")]
pub(in crate::commands) mod native {
    use super::*;
    use serde_json::Value;
    use stateroot_core::local_store;
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;

    fn observed_checkout(cwd: &str, checkout: &Path) -> Option<PathBuf> {
        local_store::find_project_root(Path::new(cwd))
            .filter(|p| path_identity::same_directory(p, checkout).unwrap_or(false))
    }

    pub(super) fn matches_transcript(peer: &Peer, checkout: &Path, path: &Path) -> Result<bool> {
        Ok(transcript_checkout(peer, checkout, path)?.is_some())
    }

    fn transcript_checkout(peer: &Peer, checkout: &Path, path: &Path) -> Result<Option<PathBuf>> {
        let home = harness_install::home_dir()?;
        let root = match peer.harness.as_str() {
            "codex" => harness_install::paths::codex_root(&home).join("sessions"),
            "claude" => harness_install::paths::claude_projects_root(&home),
            _ => return Ok(None),
        };
        let Ok(path) = path.canonicalize() else {
            return Ok(None);
        };
        let Ok(root) = root.canonicalize() else {
            return Ok(None);
        };
        if !path.starts_with(root) || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            return Ok(None);
        }
        if !path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.ends_with(&peer.session))
        {
            return Ok(None);
        }
        let mut original = None;
        if peer.harness == "codex" {
            let file = fs::File::open(&path)?;
            let mut prefix = BufReader::new(file.take(512 * 1024)).lines();
            let Some(Ok(line)) = prefix.next() else {
                return Ok(None);
            };
            let v: Value = serde_json::from_str(&line)?;
            if v["type"] != "session_meta" || v["payload"]["id"] != peer.session {
                return Ok(None);
            }
            original = v["payload"]["cwd"]
                .as_str()
                .and_then(|cwd| observed_checkout(cwd, checkout));
            if original.is_none() {
                return Ok(None);
            }
        }
        // Inspect latest native working-directory evidence as well as the
        // original header. A moved conversation must retain its old inbox.
        let mut file = fs::File::open(&path)?;
        let len = file.metadata()?.len();
        let start = len.saturating_sub(1024 * 1024);
        file.seek(SeekFrom::Start(start))?;
        let mut rows = BufReader::new(file.take(1024 * 1024)).lines();
        if start > 0 {
            let _ = rows.next();
        }
        let mut latest = None;
        for line in rows {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            let cwd = if peer.harness == "codex" {
                if matches!(v["type"].as_str(), Some("session_meta" | "turn_context")) {
                    v["payload"]["cwd"].as_str()
                } else {
                    None
                }
            } else if v["sessionId"] == peer.session && v["isSidechain"] != true {
                v["cwd"].as_str()
            } else {
                None
            };
            if let Some(cwd) = cwd {
                latest = Some(observed_checkout(cwd, checkout));
            }
        }
        Ok(latest.unwrap_or(original))
    }

    pub(in crate::commands) fn locate(
        peer: &Peer,
        checkout: &Path,
    ) -> Result<Option<(PathBuf, PathBuf)>> {
        if Uuid::parse_str(&peer.session).is_err() {
            return Ok(None);
        }
        let home = harness_install::home_dir()?;
        let paths = match peer.harness.as_str() {
            "claude" => {
                let root = harness_install::paths::claude_projects_root(&home);
                if !root.is_dir() {
                    return Ok(None);
                }
                let mut matches = vec![];
                // Claude's encoded cwd has used different spelling on
                // different native releases. Compare the actual row's cwd.
                for (i, e) in fs::read_dir(root)?.enumerate() {
                    if i >= 4096 {
                        return Ok(None);
                    }
                    let folder = e?.path();
                    if !folder.is_dir() {
                        continue;
                    }
                    let f = folder.join(format!("{}.jsonl", peer.session));
                    if f.try_exists()? {
                        // Even a second transcript under another checkout makes
                        // the native --resume target ambiguous.
                        let Some(native_checkout) = transcript_checkout(peer, checkout, &f)? else {
                            return Ok(None);
                        };
                        matches.push((f, native_checkout));
                    }
                }
                matches
            }
            "codex" => {
                let db = harness_install::paths::codex_root(&home).join("state_5.sqlite");
                if !db.is_file() {
                    return Ok(None);
                }
                let conn = rusqlite::Connection::open_with_flags(
                    db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                conn.busy_timeout(std::time::Duration::from_millis(400))?;
                let mut stmt =
                    conn.prepare("SELECT rollout_path FROM threads WHERE id=?1 AND archived=0")?;
                let rows = stmt.query_map([&peer.session], |r| r.get::<_, String>(0))?;
                let mut paths = vec![];
                for row in rows {
                    let p = PathBuf::from(row?);
                    if let Some(native_checkout) = transcript_checkout(peer, checkout, &p)? {
                        paths.push((p, native_checkout));
                    }
                }
                paths
            }
            _ => return Ok(None),
        };
        Ok(if paths.len() == 1 {
            paths.into_iter().next()
        } else {
            None
        })
    }

    // For older registrations with no owner receipt, require exact local
    // native history and a supported native liveness inquiry.
    pub(super) fn closed_history(peer: &Peer, transcript: &Path) -> Result<bool> {
        if peer.harness == "claude" && claude_live(peer)? != Some(false) {
            return Ok(false);
        }
        Ok(!has_live_owner(peer, transcript)?)
    }

    fn parent(pid: u32) -> Option<u32> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit(')')
            .next()?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    fn has_fd(dir: &Path, target: &Path, lock: &str) -> bool {
        fs::read_dir(dir.join("fd")).is_ok_and(|fds| {
            fds.filter_map(Result::ok)
                .filter_map(|e| fs::read_link(e.path()).ok())
                .any(|p| p == target || p.ends_with(Path::new("thread-writer-locks").join(lock)))
        })
    }

    pub(super) fn claude_live(peer: &Peer) -> Result<Option<bool>> {
        if peer.harness != "claude" {
            return Ok(None);
        }
        let Some(list) = crate::commands::bounded_run(
            "claude",
            &["agents", "--json"],
            std::time::Duration::from_secs(3),
            true,
        )
        .filter(|r| r.success) else {
            return Ok(None);
        };
        let rows: Vec<Value> = serde_json::from_str(&list.stdout)?;
        Ok(Some(
            rows.iter().any(|row| row["sessionId"] == peer.session),
        ))
    }

    pub(super) fn has_live_owner(peer: &Peer, transcript: &Path) -> Result<bool> {
        let path = transcript.canonicalize()?;
        let lock = format!("{}.lock", peer.session);
        for p in fs::read_dir("/proc")? {
            let p = p?.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<u32>().ok())
                .is_some()
                && fs::metadata(&p).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
                && has_fd(&p, &path, &lock)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn owner(peer: &Peer, checkout: &Path, payload: &Value) -> Result<Option<Owner>> {
        if !matches!(peer.harness.as_str(), "codex" | "claude")
            || Uuid::parse_str(&peer.session).is_err()
        {
            return Ok(None);
        }
        let Some(raw) = payload["transcript_path"].as_str() else {
            return Ok(None);
        };
        let Ok(transcript) = Path::new(raw).canonicalize() else {
            return Ok(None);
        };
        if !matches_transcript(peer, checkout, &transcript)? {
            return Ok(None);
        }
        let lock = format!("{}.lock", peer.session);
        let mut pid = std::process::id();
        for _ in 0..12 {
            let Some(p) = parent(pid).filter(|p| *p > 1) else {
                break;
            };
            pid = p;
            let dir = PathBuf::from(format!("/proc/{pid}"));
            let executable = fs::read_link(dir.join("exe")).ok();
            let named = executable.as_ref().is_some_and(|p| {
                p.file_name().and_then(|v| v.to_str()) == Some(peer.harness.as_str())
                    || (peer.harness == "claude"
                        && p.to_string_lossy().contains("/claude/versions/"))
            });
            if named || has_fd(&dir, &transcript, &lock) {
                if let (Some(birth), Some(namespace)) = (
                    safe_io::native_process_start_token(pid),
                    safe_io::host_namespace(),
                ) {
                    return Ok(Some(Owner::Native {
                        pid,
                        birth,
                        namespace: namespace.into(),
                        transcript,
                    }));
                }
            }
        }
        Ok(None)
    }
}
