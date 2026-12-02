//! Kimi Web holds its per-session writer lease while it runs a turn, and can
//! release it when the session is idle, even when the browser remains open.
//! A receiver-observed binding can survive this interval on the original server.

use super::{instances, Instance};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use stateroot_core::peers::KimiWebOwner;
use std::{collections::HashSet, fs, os::unix::fs::MetadataExt, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lease {
    version: u32,
    pid: u32,
    token: String,
    hostname: String,
    client_display_name: String,
}

fn owns_listener(pid: u32, port: u16) -> Option<bool> {
    let proc = Path::new("/proc").join(pid.to_string());
    if fs::metadata(&proc).ok()?.uid() != unsafe { libc::geteuid() } {
        return Some(false);
    }
    let endpoint_ns = fs::metadata(proc.join("ns/net")).ok()?;
    let caller_ns = fs::metadata("/proc/self/ns/net").ok()?;
    if (endpoint_ns.dev(), endpoint_ns.ino()) != (caller_ns.dev(), caller_ns.ino()) {
        return Some(false);
    }
    let port = format!("{port:04X}");
    let mut sockets = HashSet::new();
    for table in ["net/tcp", "net/tcp6"] {
        let Ok(rows) = fs::read_to_string(proc.join(table)) else {
            continue;
        };
        for row in rows.lines().skip(1) {
            let mut fields = row.split_whitespace().skip(1);
            let (ip, bound) = fields.next()?.split_once(':')?;
            let state = fields.nth(1)?;
            if state == "0A"
                && bound == port
                && matches!(ip, "0100007F" | "0000000000000000FFFF00000100007F")
            {
                sockets.insert(format!("socket:[{}]", fields.nth(5)?));
            }
        }
    }
    Some(
        fs::read_dir(proc.join("fd"))
            .ok()?
            .filter_map(Result::ok)
            .any(|entry| {
                fs::read_link(entry.path())
                    .ok()
                    .and_then(|dest| dest.to_str().map(str::to_owned))
                    .is_some_and(|dest| sockets.contains(&dest))
            }),
    )
}

fn lease_path(home: &Path, session: &str) -> Option<std::path::PathBuf> {
    // The native ID is part of the lock filename. Older/unknown forms remain
    // available through the explicit binding path.
    uuid::Uuid::parse_str(session.strip_prefix("session_")?).ok()?;
    Some(home.join("locks/sessions").join(format!("{session}.lock")))
}

fn hook_descends_from(owner: u32) -> bool {
    let mut pid = std::process::id();
    while pid > 1 {
        let parent = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                s.rsplit_once(')')?
                    .1
                    .split_whitespace()
                    .nth(1)?
                    .parse::<u32>()
                    .ok()
            });
        let Some(parent) = parent.filter(|p| *p != pid) else {
            return false;
        };
        if parent == owner {
            return true;
        }
        pid = parent;
    }
    false
}

fn lease(home: &Path, session: &str) -> Option<Lease> {
    let bytes = fs::read(lease_path(home, session)?).ok()?;
    let lease: Lease = serde_json::from_slice(&bytes).ok()?;
    if lease.version != 1
        || lease.pid == 0
        || !lease
            .hostname
            .eq_ignore_ascii_case(fs::read_to_string("/proc/sys/kernel/hostname").ok()?.trim())
        || !lease.token.starts_with(&format!("{}:", lease.pid))
    {
        return None;
    }
    Some(lease)
}

pub(super) fn foreign_hook(home: &Path, session: &str) -> bool {
    lease(home, session)
        .is_some_and(|l| l.client_display_name != "Kimi Code Web" && hook_descends_from(l.pid))
}

pub(super) fn find(home: &Path, session: &str, receiver: bool) -> Option<(Instance, KimiWebOwner)> {
    let lease = lease(home, session)?;
    if lease.client_display_name != "Kimi Code Web" || (receiver && !hook_descends_from(lease.pid))
    {
        return None;
    }
    let mut matches = instances(home)
        .ok()?
        .into_iter()
        .filter(|i| i.pid == lease.pid);
    let instance = matches.next()?;
    if matches.next().is_some()
        || instance.server_id.is_empty()
        || !owns_listener(lease.pid, instance.port)?
    {
        return None;
    }
    let owner = KimiWebOwner {
        registry_id: instance.server_id.clone(),
        lease_digest: format!("{:x}", Sha256::digest(lease.token.as_bytes())),
        receiver_bound: receiver,
    };
    Some((instance, owner))
}

pub(super) fn matches(home: &Path, session: &str, port: u16, owner: &KimiWebOwner) -> bool {
    let Some(path) = lease_path(home, session) else {
        return false;
    };
    match path.try_exists() {
        Ok(true) => {
            return find(home, session, false).is_some_and(|(instance, current)| {
                instance.port == port
                    && current.registry_id == owner.registry_id
                    && current.lease_digest == owner.lease_digest
            })
        }
        Ok(false) if owner.receiver_bound => {}
        _ => return false,
    }
    // The native hook already proved which running server owned this session.
    // During the idle lease gap, require that same live instance be unambiguous.
    let Ok(registry) = instances(home) else {
        return false;
    };
    matches!(registry.as_slice(), [i] if i.port == port
        && i.server_id == owner.registry_id && owns_listener(i.pid, i.port) == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;

    #[test]
    fn idle_lease_release_requires_a_receiver_binding_and_unique_live_server() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let session = format!("session_{}", uuid::Uuid::new_v4());
        let lock = lease_path(home, &session).unwrap();
        let registry = home.join("server/instances");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(lock.parent().unwrap()).unwrap();
        let pid = std::process::id();
        let register = |id: &str| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            fs::write(
                registry.join(format!("{id}.json")),
                json!({
                    "server_id":id,"pid":pid,"host":"127.0.0.1","port":port,
                    "heartbeat_at":chrono::Utc::now().timestamp_millis()
                })
                .to_string(),
            )
            .unwrap();
            (listener, port)
        };
        let write_lock = |token: &str| {
            fs::write(
                &lock,
                json!({
                    "version":1,"pid":pid,"token":format!("{pid}:{token}"),
                    "hostname":fs::read_to_string("/proc/sys/kernel/hostname").unwrap().trim(),
                    "clientDisplayName":"Kimi Code Web"
                })
                .to_string(),
            )
            .unwrap();
        };
        let (_listener, port) = register("owner");
        write_lock("old");
        let (_, mut owner) = find(home, &session, false).unwrap();
        assert!(matches(home, &session, port, &owner));
        write_lock("other-acquisition");
        assert!(!matches(home, &session, port, &owner));
        fs::remove_file(&lock).unwrap();
        assert!(!matches(home, &session, port, &owner));
        owner.receiver_bound = true;
        assert!(matches(home, &session, port, &owner));
        let (_competing, _) = register("other");
        assert!(!matches(home, &session, port, &owner));
    }
}
