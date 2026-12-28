//! The editor launcher speaks ACP. Its arguments differ from the standalone CLI.
use super::{Mailbox, Message, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::{path_identity, peers::DeliveryMode};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

/// Windows canonical paths carry a prefix that the editor omits when
/// matching the native workspace. Only shorten a verified drive path.
pub(super) fn workspace(dir: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(drive) = dir
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .filter(|s| s.as_bytes().get(1) == Some(&b':'))
    {
        let plain = Path::new(drive);
        if path_identity::same_directory(dir, plain).unwrap_or(false) {
            return plain;
        }
    }
    dir
}

/// Only use launchers belonging to a CodeBuddy installation with IDE CLI support.
/// In particular, never send a prompt as an editor filename on older versions.
pub(super) fn editor() -> Option<PathBuf> {
    let mut dirs: Vec<_> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    #[cfg(windows)]
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        for name in [
            "CodeBuddy CN",
            "CodeBuddy",
            "CodeBuddyCN",
            "WorkBuddy Code",
            "WorkBuddyCode",
        ] {
            dirs.push(PathBuf::from(&base).join("Programs").join(name).join("bin"));
        }
    }
    dirs.dedup();
    for dir in dirs {
        let Some(root) = dir.parent() else { continue };
        let Ok(bytes) = std::fs::read(root.join("resources/app/product.json")) else {
            continue;
        };
        let Ok(product) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(name) = product["applicationName"]
            .as_str()
            .filter(|n| matches!(*n, "buddycn" | "buddy" | "workbuddy-code" | "workbuddycode"))
        else {
            continue;
        };
        let Some(major) = product["genieVersion"]
            .as_str()
            .and_then(|v| v.split('.').next()?.parse::<u32>().ok())
        else {
            continue;
        };
        if major < 5 {
            continue;
        }
        let launcher = dir.join(if cfg!(windows) {
            format!("{name}.cmd")
        } else {
            name.to_owned()
        });
        if launcher.is_file() {
            return Some(launcher);
        }
    }
    None
}

pub(super) struct Client {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    next: u64,
    resume_method: Option<&'static str>,
}
impl Client {
    pub(super) async fn open(
        launcher: &Path,
        dir: &Path,
        env: Vec<(String, String)>,
    ) -> Result<Self> {
        let mut child = Command::new(launcher)
            .arg("--acp")
            .arg(dir)
            .current_dir(dir)
            .envs(env)
            .env_remove("CODEBUDDY_SESSION_ID")
            .env_remove("WORKBUDDY_CONFIG_DIR")
            .env_remove("CODEBUDDY_CONFIG_DIR")
            .env_remove("STATEROOT_PEER_START")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let lines = BufReader::new(child.stdout.take().context("missing ACP output")?).lines();
        let mut client = Self {
            child,
            lines,
            next: 0,
            resume_method: None,
        };
        let init = client
            .call(
                "initialize",
                json!({
                    "protocolVersion": 2,
                    "capabilities": {},
                    "info": {"name": "stateroot", "version": crate::cli::BUILD_VERSION}
                }),
            )
            .await?;
        client.resume_method = match init["protocolVersion"].as_u64() {
            Some(2) => {
                ensure!(
                    init["capabilities"]["session"].is_object(),
                    "CodeBuddy did not advertise ACP session support"
                );
                Some("session/resume")
            }
            Some(1) => {
                let caps = &init["agentCapabilities"];
                (caps["loadSession"] == true && caps["sessionCapabilities"]["list"].is_object())
                    .then_some("session/load")
            }
            _ => anyhow::bail!("unsupported CodeBuddy ACP protocol"),
        };
        Ok(client)
    }
    async fn send(&mut self, data: Value) -> Result<()> {
        let input = self.child.stdin.as_mut().context("missing ACP input")?;
        input.write_all(format!("{data}\n").as_bytes()).await?;
        input.flush().await?;
        Ok(())
    }
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let limit = if method == "session/prompt" { 300 } else { 12 };
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        timeout(Duration::from_secs(limit), async {
            self.send(request).await?;
            self.response(id, method).await
        })
        .await
        .with_context(|| format!("CodeBuddy timed out during {method}"))?
    }

    async fn response(&mut self, id: u64, method: &str) -> Result<Value> {
        loop {
            let line = self
                .lines
                .next_line()
                .await?
                .context("CodeBuddy closed the ACP connection")?;
            let reply: Value = serde_json::from_str(&line)?;
            if reply.get("method").is_some() {
                // We offer no client-side filesystem, terminal or approval services.
                if let Some(request) = reply.get("id") {
                    let error =
                        json!({"code":-32601,"message":"Use the native IDE for this operation"});
                    self.send(json!({"jsonrpc":"2.0","id":request,"error":error}))
                        .await?;
                }
                continue;
            }
            ensure!(
                reply["id"] == id && reply["jsonrpc"] == "2.0",
                "unexpected CodeBuddy ACP response"
            );
            return reply
                .get("result")
                .cloned()
                .with_context(|| format!("CodeBuddy rejected {method}"));
        }
    }

    pub(super) async fn new_session(&mut self, dir: &Path) -> Result<String> {
        let response = self
            .call("session/new", json!({"cwd":dir,"mcpServers":[]}))
            .await?;
        Ok(response["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("CodeBuddy did not return a session ID")?
            .to_owned())
    }
    async fn load(&mut self, dir: &Path, peer: &Peer) -> Result<()> {
        let method = self
            .resume_method
            .context("CodeBuddy cannot verify the requested session")?;
        let mut params = json!({"cwd":dir});
        let mut cursors = std::collections::HashSet::new();
        loop {
            let list = self.call("session/list", params.clone()).await?;
            let sessions = list["sessions"]
                .as_array()
                .context("missing ACP session list")?;
            if let Some(session) = sessions.iter().find(|s| s["sessionId"] == peer.session) {
                let cwd = session["cwd"]
                    .as_str()
                    .context("CodeBuddy session has no checkout")?;
                ensure!(
                    path_identity::same_directory(Path::new(cwd), dir)?,
                    "CodeBuddy session belongs to another checkout"
                );
                break;
            }
            let cursor = list["nextCursor"]
                .as_str()
                .context("CodeBuddy session unavailable in this checkout")?;
            ensure!(
                cursors.insert(cursor.to_owned()),
                "CodeBuddy repeated a session list cursor"
            );
            params["cursor"] = json!(cursor);
        }
        self.call(
            method,
            json!({"sessionId":peer.session,"cwd":dir,"mcpServers":[]}),
        )
        .await?;
        Ok(())
    }
    pub(super) async fn deliver(
        &mut self,
        mail: &Mailbox,
        peer: &Peer,
        msg: &Message,
    ) -> Result<()> {
        ensure!(peer.address == msg.to, "CodeBuddy recipient changed");
        let Some(_guard) = mail.try_dispatch(msg)? else {
            return Ok(());
        };
        if mail.delivery(msg)?.state != "queued" {
            return Ok(());
        }
        mail.record_receiver_attempt(msg)?;
        let prompt = json!([{"type":"text","text":super::native_input(msg)}]);
        let result = self
            .call(
                "session/prompt",
                json!({"sessionId":peer.session,"prompt":prompt}),
            )
            .await?;
        // ACP v2 acknowledges insertion immediately. Generation may still be running.
        let receipt = if self.resume_method == Some("session/resume") {
            result["messageId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .context("CodeBuddy did not confirm prompt insertion")?
        } else {
            ensure!(
                result["stopReason"]
                    .as_str()
                    .is_some_and(|s| matches!(s, "end_turn" | "max_tokens" | "max_turn_requests")),
                "CodeBuddy did not confirm processing"
            );
            &peer.session
        };
        mail.record_native(msg, "codebuddy-acp", DeliveryMode::Followup, Some(receipt))?;
        Mailbox::open(&mail.checkout(peer)?)?.acknowledge(peer, &msg.thread)?;
        Ok(())
    }
}

pub(super) async fn wake(
    mail: &Mailbox,
    peer: &Peer,
    msg: &Message,
) -> Result<Option<&'static str>> {
    if mail.delivery(msg)?.state != "queued" {
        return Ok(None);
    }
    let Some(launcher) = editor() else {
        return Ok(None);
    };
    let dir = mail.checkout(peer)?;
    if let Some(fork) = &peer.fork {
        stateroot_core::roots::validate_fork_execution(
            &stateroot_core::roots::retained_storage_owner(&dir)?,
            fork,
            &dir,
        )?;
    }
    let dir = workspace(&dir);
    let mut client = Client::open(&launcher, dir, Vec::new()).await?;
    client.load(dir, peer).await?;
    client.deliver(mail, peer, msg).await?;
    Ok(Some(
        "Check the CodeBuddy exchange receipt for presentation.",
    ))
}
