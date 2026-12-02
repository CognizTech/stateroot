//! A stock Linux/WSL Codex editor host holds the writer handle for each loaded
//! thread. Its bundled `codex queue` can wake that thread across processes.
//! Keep the native store behind the CLI; never resume a second writer.

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use stateroot_core::{
    local_store::find_project_root, path_identity::same_directory, peers::Peer,
    safe_io::native_process_start_token,
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader as AsyncReader},
    process::Command,
};

#[derive(Clone, Copy)]
struct Owner {
    pid: u32,
    birth: u64,
}

fn proc_dir(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}"))
}

fn bundled_editor(proc: &Path) -> bool {
    let Ok(exe) = fs::read_link(proc.join("exe")) else {
        return false;
    };
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let Ok(relative) = exe.strip_prefix(home) else {
        return false;
    };
    let parts: Vec<_> = relative.iter().filter_map(|p| p.to_str()).collect();
    matches!(parts.as_slice(),
        [".vscode-server" | ".vscode-server-insiders" | ".vscode" | ".vscode-insiders" | ".cursor-server" | ".cursor",
         "extensions", package, "bin", "linux-x86_64" | "linux-aarch64", "codex"]
         if package.starts_with("openai.chatgpt-"))
        && fs::metadata(proc).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
        && fs::read(proc.join("cmdline")).is_ok_and(|args| {
            args.split(|c| *c == 0).any(|arg| arg == b"app-server")
                && !args.split(|c| *c == 0).any(|arg| arg == b"--listen")
        })
}

pub(super) struct Queue {
    executable: File,
    home: PathBuf,
    owner: Owner,
}

/// Discover the live native owner only when a queued message needs delivery.
/// This works for registrations created before native queue support existed.
pub(super) fn resolve(peer: &Peer, checkout: &Path) -> Result<Option<Queue>> {
    let Ok(_) = uuid::Uuid::parse_str(&peer.session) else {
        return Ok(None);
    };
    let mut found = None;
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        if !bundled_editor(&entry.path()) {
            continue;
        }
        let Some(birth) = native_process_start_token(pid) else {
            continue;
        };
        let owner = Owner { pid, birth };
        let Ok(queue) = owner.verify(peer, checkout) else {
            continue;
        };
        ensure!(
            found.is_none(),
            "multiple Codex editors own this thread and worktree"
        );
        found = Some(queue);
    }
    Ok(found)
}

impl Owner {
    pub(super) fn verify(&self, peer: &Peer, checkout: &Path) -> Result<Queue> {
        let proc = proc_dir(self.pid);
        let executable =
            File::open(proc.join("exe")).context("Codex editor owner is unavailable")?;
        ensure!(
            native_process_start_token(self.pid) == Some(self.birth) && bundled_editor(&proc),
            "the registered Codex editor owner changed"
        );
        let session = uuid::Uuid::parse_str(&peer.session)?.to_string();
        let writer = Path::new("thread-writer-locks").join(format!("{session}.lock"));
        let descriptors: Vec<_> = fs::read_dir(proc.join("fd"))?
            .filter_map(|entry| {
                let fd = entry.ok()?.path();
                Some((fs::read_link(&fd).ok()?, fd))
            })
            .collect();
        let home = descriptors
            .iter()
            .find(|(p, _)| p.ends_with(&writer))
            .and_then(|(p, _)| p.parent()?.parent())
            .context("Codex no longer owns this loaded thread")?;
        let sessions = home.join("sessions");
        let mut rollouts = descriptors.iter().filter(|(p, _)| {
            p.starts_with(&sessions)
                && p.extension().is_some_and(|ext| ext == "jsonl")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains(&session))
        });
        let (_, rollout_fd) = rollouts
            .next()
            .context("no open native transcript for the addressed thread")?;
        let mut header = String::new();
        BufReader::new(File::open(rollout_fd)?.take(1024 * 1024)).read_line(&mut header)?;
        let meta: Value = serde_json::from_str(&header)?;
        ensure!(
            meta["type"] == "session_meta" && meta["payload"]["id"] == peer.session,
            "Codex native thread header does not match the recipient"
        );
        let cwd = meta["payload"]["cwd"]
            .as_str()
            .context("Codex native thread has no worktree")?;
        let root =
            find_project_root(Path::new(cwd)).context("Codex native thread left the project")?;
        ensure!(
            same_directory(&root, checkout)?,
            "Codex native thread belongs to a different worktree"
        );
        ensure!(
            native_process_start_token(self.pid) == Some(self.birth),
            "Codex editor owner changed"
        );
        Ok(Queue {
            executable,
            home: home.to_owned(),
            owner: *self,
        })
    }
}

impl Queue {
    pub(super) fn revalidate(&self, peer: &Peer, checkout: &Path) -> Result<()> {
        let current = self.owner.verify(peer, checkout)?;
        ensure!(
            current.home == self.home,
            "Codex editor changed its queue profile"
        );
        Ok(())
    }

    /// Only metadata reads and native enqueue use this private stdio client.
    /// Its thread stays unloaded throughout. The original editor owns the turn.
    pub(super) fn connect(&self, checkout: &Path) -> Result<super::Connection> {
        let mut process = Command::new(format!("/proc/self/fd/{}", self.executable.as_raw_fd()))
            .arg0("codex")
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(checkout)
            .env("CODEX_HOME", &self.home)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = process.stdin.take().context("missing Codex request pipe")?;
        let output = AsyncReader::new(
            process
                .stdout
                .take()
                .context("missing Codex response pipe")?,
        )
        .lines();
        Ok(super::Connection::Stdio {
            _process: process,
            input,
            output,
        })
    }
}
