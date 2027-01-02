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

// WorkBuddy Code CN compares the workspace path as a string, including
// the Windows drive letter. Pass the IDE's spelling only for the same directory.
#[cfg(windows)]
fn bridge_workspace(dir: &Path) -> PathBuf {
    #[derive(serde::Deserialize)]
    struct Registration {
        cwd: PathBuf,
        #[serde(rename = "updatedAt")]
        updated_at: u64,
    }
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        if let Ok(entries) = std::fs::read_dir(home.join(".codebuddy/ide-acp")) {
            let matching = entries.flatten().filter_map(|entry| {
                let file = entry.path();
                if file.extension()?.to_str()? != "json" {
                    return None;
                }
                let registration: Registration =
                    serde_json::from_reader(std::fs::File::open(file).ok()?).ok()?;
                let cwd = &registration.cwd;
                if !cwd.is_absolute() || !cwd.to_str()?.eq_ignore_ascii_case(dir.to_str()?) {
                    return None;
                }
                path_identity::same_directory(cwd, dir)
                    .ok()?
                    .then_some(registration)
            });
            if let Some(registration) = matching.max_by_key(|item| item.updated_at) {
                return registration.cwd;
            }
        }
    }
    // A cold editor has no registration yet. VS Code uses lower-case drives.
    if let Some(value) = dir.to_str() {
        if value.as_bytes().get(1) == Some(&b':') && value.as_bytes()[0].is_ascii_uppercase() {
            let mut spelling = value.to_owned();
            spelling[..1].make_ascii_lowercase();
            if path_identity::same_directory(Path::new(&spelling), dir).unwrap_or(false) {
                return spelling.into();
            }
        }
    }
    dir.to_owned()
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
            "WorkBuddy Code CN",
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
        #[cfg(windows)]
        let bridge_dir = bridge_workspace(dir);
        #[cfg(windows)]
        let dir = bridge_dir.as_path();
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
        // The IDE may need to start its private ACP child on a cold connection.
        let limit = match method {
            "initialize" => 45,
            "session/prompt" => 300,
            _ => 12,
        };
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
                let matches = match session.get("cwd") {
                    Some(Value::String(cwd)) => path_identity::same_directory(Path::new(cwd), dir)?,
                    None | Some(Value::Null) => {
                        let home = stateroot_core::harness_install::home_dir()?;
                        stateroot_core::transcripts::codebuddy::session_matches_checkout(
                            &home,
                            dir,
                            &peer.session,
                        )
                    }
                    _ => false,
                };
                ensure!(matches, "CodeBuddy session checkout could not be verified");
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
        self.deliver_batch(mail, peer, std::slice::from_ref(msg))
            .await
    }

    pub(super) async fn deliver_batch(
        &mut self,
        mail: &Mailbox,
        peer: &Peer,
        messages: &[Message],
    ) -> Result<()> {
        let Some(_guard) = mail.try_peer_wake(peer)? else {
            return Ok(());
        };
        self.deliver_batch_locked(mail, peer, messages).await
    }

    async fn deliver_batch_locked(
        &mut self,
        mail: &Mailbox,
        peer: &Peer,
        messages: &[Message],
    ) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        ensure!(
            messages.iter().all(|message| message.to == peer.address),
            "CodeBuddy recipient changed"
        );
        // Never overwrite or race a retained activation for this exact
        // recipient. Recovery of a stale attempt happens before this call.
        if !mail.activation_pending(peer)?.is_empty() {
            return Ok(());
        }
        let mut eligible = Vec::new();
        for msg in messages {
            if mail.delivery(msg)?.state == "queued" {
                eligible.push(msg.clone());
            }
        }
        if eligible
            .iter()
            .any(|message| message.mode == DeliveryMode::Steer)
        {
            eligible.retain(|message| message.mode == DeliveryMode::Steer);
        }
        eligible.truncate(stateroot_core::peers::MAX_BATCH_MESSAGES);
        let mut _dispatch_guards = Vec::new();
        let mut retained = Vec::new();
        for msg in eligible {
            let still_queued = mail.delivery(&msg).is_ok_and(|delivery| {
                !delivery.presented && delivery.native.is_none() && delivery.state == "queued"
            });
            if !still_queued {
                continue;
            }
            if let Some(guard) = mail.try_dispatch(&msg)? {
                retained.push(msg);
                _dispatch_guards.push(guard);
            }
        }
        eligible = retained;
        if eligible.is_empty() {
            return Ok(());
        }
        let batch = uuid::Uuid::now_v7().to_string();
        mail.record_activation_messages(
            peer,
            &batch,
            "codebuddy-acp",
            &eligible,
            "requested",
            None,
            None,
        )?;
        for msg in &eligible {
            mail.record_receiver_attempt(msg)?;
        }
        let prompt = json!([{"type":"text","text":super::native_input_batch(&eligible)}]);
        let result = match self
            .call(
                "session/prompt",
                json!({"sessionId":peer.session,"prompt":prompt}),
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                mail.update_activation(
                    peer,
                    &batch,
                    Some("failed"),
                    None,
                    None,
                    Some("codebuddy prompt failed"),
                )?;
                return Err(error);
            }
        };
        // ACP v2 acknowledges insertion immediately. Generation may still be running.
        let receipt = if self.resume_method == Some("session/resume") {
            match result["messageId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
            {
                Some(id) => id.to_owned(),
                None => {
                    mail.update_activation(
                        peer,
                        &batch,
                        Some("failed"),
                        None,
                        None,
                        Some("codebuddy did not confirm insertion"),
                    )?;
                    anyhow::bail!("CodeBuddy did not confirm prompt insertion");
                }
            }
        } else {
            ensure!(
                result["stopReason"]
                    .as_str()
                    .is_some_and(|s| matches!(s, "end_turn" | "max_tokens" | "max_turn_requests")),
                "CodeBuddy did not confirm processing"
            );
            peer.session.clone()
        };
        for msg in &eligible {
            mail.record_native(msg, "codebuddy-acp", DeliveryMode::Followup, Some(&receipt))?;
        }
        mail.update_activation(peer, &batch, Some("accepted"), Some(&receipt), None, None)?;
        let checkout = Mailbox::open(&mail.checkout(peer)?)?;
        for msg in &eligible {
            checkout.acknowledge(peer, &msg.thread)?;
        }
        Ok(())
    }
}

pub(super) async fn wake_batch(
    mail: &Mailbox,
    peer: &Peer,
    messages: &[Message],
) -> Result<Option<&'static str>> {
    if messages.is_empty() {
        return Ok(None);
    }
    let Some(_guard) = mail.try_peer_wake(peer)? else {
        return Ok(Some(
            "Another sender is checking native wake for this session. The message is retained.",
        ));
    };
    // Reconcile retained evidence only after serializing this exact recipient.
    // A requested attempt from a dead sender is indeterminate: keep its row
    // pending, never blindly resend it. An accepted attempt that was not yet
    // acknowledged can be settled from its recorded native receipt.
    let checkout = Mailbox::open(&mail.checkout(peer)?)?;
    for active in mail.activation_pending(peer)? {
        if active.route != "codebuddy-acp" {
            mail.update_activation(
                peer,
                &active.batch,
                Some("released"),
                None,
                None,
                Some("native route changed"),
            )?;
            continue;
        }
        match active.state.as_str() {
            "accepted" => {
                for thread in &active.threads {
                    if let Some(delivery) = mail.delivery_by_thread(peer, thread)? {
                        if !delivery.presented
                            && delivery.message.to == peer.address
                            && delivery.native.is_some()
                        {
                            let _ = checkout.acknowledge(peer, thread);
                        }
                    }
                }
                if mail
                    .activation_pending(peer)?
                    .iter()
                    .any(|record| record.batch == active.batch)
                {
                    mail.update_activation(
                        peer,
                        &active.batch,
                        Some("released"),
                        None,
                        None,
                        Some("accepted CodeBuddy batch could not be reconciled"),
                    )?;
                }
            }
            "requested" => {
                mail.update_activation(
                    peer,
                    &active.batch,
                    Some("released"),
                    None,
                    None,
                    Some("abandoned requested CodeBuddy attempt"),
                )?;
            }
            _ => {}
        }
    }
    let mut eligible = Vec::new();
    for msg in messages {
        if msg.to == peer.address
            && mail
                .delivery(msg)
                .is_ok_and(|delivery| delivery.state == "queued")
        {
            eligible.push(msg.clone());
        }
    }
    if eligible
        .iter()
        .any(|message| message.mode == DeliveryMode::Steer)
    {
        eligible.retain(|message| message.mode == DeliveryMode::Steer);
    }
    eligible.truncate(stateroot_core::peers::MAX_BATCH_MESSAGES);
    if eligible.is_empty() {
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
    client.deliver_batch_locked(mail, peer, &eligible).await?;
    if mail
        .activation_pending(peer)?
        .iter()
        .any(|record| record.state == "accepted")
    {
        let _ = &checkout;
        return Ok(Some(super::COALESCED_WAKE));
    }
    Ok(Some(
        "Check the CodeBuddy exchange receipt for presentation.",
    ))
}
