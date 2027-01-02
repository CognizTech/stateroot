//! Wake a thread through its owning Codex app server. The editor and wake
//! client use the same native server and the same conversation.

use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::{
    local_store::find_project_root,
    path_identity::same_directory,
    peers::{ActivationRecord, DeliveryMode, Mailbox, Message, Peer},
    safe_io::{self, ResourceMutationGuard},
};
use std::{
    ffi::OsString,
    io::BufRead,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{self, AsyncWriteExt},
    net::UnixStream,
    process::Command,
    signal::unix::{signal, SignalKind},
    sync::mpsc,
    time::{sleep, timeout, Instant},
};
use tokio_tungstenite::{client_async, tungstenite::Message as Frame, WebSocketStream};

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNCERTAIN_WAKE: &str =
    "A prior Codex wake request has an uncertain outcome. The message is retained.";
type Socket = WebSocketStream<UnixStream>;

#[cfg(target_os = "linux")]
mod stock;

#[derive(Debug, thiserror::Error)]
#[error("Codex did not expose the requested native method")]
struct MethodUnavailable;

#[derive(Debug, thiserror::Error)]
#[error("Codex rejected the native wake request: {0}")]
struct NativeRejected(String);

async fn connect(path: &Path) -> Result<Socket> {
    ensure!(
        path.is_absolute(),
        "Codex control socket must be an absolute path"
    );
    let stream = UnixStream::connect(path)
        .await
        .context("Codex control socket unavailable")?;
    // Codex's control socket is local and owned by this OS user.
    ensure!(
        stream.peer_cred()?.uid() == unsafe { libc::geteuid() },
        "Codex control socket belongs to another OS user"
    );
    Ok(client_async("ws://localhost/", stream).await?.0)
}

enum Connection {
    Socket(Socket),
    #[cfg(target_os = "linux")]
    Stdio {
        _process: tokio::process::Child,
        input: tokio::process::ChildStdin,
        output: io::Lines<io::BufReader<tokio::process::ChildStdout>>,
    },
}

impl Connection {
    async fn send(&mut self, value: Value) -> Result<()> {
        let text = value.to_string();
        match self {
            Self::Socket(socket) => socket.send(Frame::text(text)).await?,
            #[cfg(target_os = "linux")]
            Self::Stdio { input, .. } => {
                input.write_all(text.as_bytes()).await?;
                input.write_all(b"\n").await?;
                input.flush().await?;
            }
        }
        Ok(())
    }

    async fn next(&mut self) -> Result<Option<Value>> {
        match self {
            Self::Socket(socket) => {
                while let Some(frame) = socket.next().await {
                    if let Frame::Text(line) = frame? {
                        return Ok(Some(serde_json::from_str(&line)?));
                    }
                }
                Ok(None)
            }
            #[cfg(target_os = "linux")]
            Self::Stdio { output, .. } => output
                .next_line()
                .await?
                .map(|line| Ok(serde_json::from_str(&line)?))
                .transpose(),
        }
    }
}

struct Native {
    connection: Connection,
    request: u64,
}

impl Native {
    async fn open(path: &Path) -> Result<Self> {
        Self::initialize(Connection::Socket(
            timeout(RPC_TIMEOUT, connect(path)).await??,
        ))
        .await
    }

    async fn initialize(connection: Connection) -> Result<Self> {
        let mut native = Self {
            connection,
            request: 0,
        };
        native
            .call(
                "initialize",
                json!({
                    "clientInfo":{"name":"stateroot","version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"experimentalApi":true}
                }),
            )
            .await?;
        native
            .connection
            .send(json!({"method":"initialized"}))
            .await?;
        Ok(native)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.request += 1;
        let id = self.request;
        timeout(RPC_TIMEOUT, async {
            self.connection
                .send(json!({"id":id,"method":method,"params":params}))
                .await?;
            while let Some(value) = self.connection.next().await? {
                if value["id"] == id && value.get("method").is_none() {
                    if value["error"]["code"] == -32601 {
                        return Err(MethodUnavailable.into());
                    }
                    if value.get("error").is_some_and(|error| !error.is_null()) {
                        return Err(NativeRejected(format!("{method}: {}", value["error"])).into());
                    }
                    return value.get("result").cloned().context("missing Codex result");
                }
            }
            anyhow::bail!("Codex control connection closed during {method}")
        })
        .await
        .with_context(|| format!("Codex response timed out during {method}"))?
    }

    async fn thread(&mut self, peer: &Peer, checkout: &Path) -> Result<Value> {
        ensure!(peer.harness == "codex", "the addressed peer is not Codex");
        let result = self
            .call("thread/read", json!({"threadId":peer.session}))
            .await?;
        let thread = &result["thread"];
        ensure!(
            thread["id"] == peer.session,
            "Codex returned a different thread"
        );
        let cwd = thread["cwd"]
            .as_str()
            .context("Codex thread has no working directory")?;
        let root =
            find_project_root(Path::new(cwd)).context("Codex thread is outside StateRoot")?;
        ensure!(
            same_directory(checkout, &root)?,
            "Codex thread is in another worktree"
        );
        let status = thread["status"]["type"].as_str();
        match self.connection {
            Connection::Socket(_) => ensure!(
                matches!(status, Some("idle" | "active")),
                "Codex thread is not loaded by this native server"
            ),
            #[cfg(target_os = "linux")]
            Connection::Stdio { .. } => ensure!(
                status == Some("notLoaded"),
                "Codex queue client unexpectedly owns the recipient"
            ),
        }
        Ok(thread.clone())
    }
}

pub(super) async fn bind(
    mail: &Mailbox,
    checkout: &Path,
    peer: &Peer,
    socket: &Path,
) -> Result<()> {
    Native::open(socket).await?.thread(peer, checkout).await?;
    mail.bind_codex_socket(&peer.address, socket)?;
    if let Err(error) = super::peer::recover_peer(mail, peer).await {
        tracing::debug!("Codex peer recovery unavailable: {error:#}");
    }
    Ok(())
}

struct CodexQueue {
    native: Native,
    route: &'static str,
    host: String,
}

fn client_message_id(msg: &Message) -> String {
    format!("stateroot-{}-{}", msg.thread, msg.to)
}

// Both enqueue and withdrawal must prove the current native owner, checkout
// and (for a pointer) the second project's exact session registration.
async fn connect_queue(
    mail: &Mailbox,
    peer: &Peer,
    checkout: &Path,
    ordinary: bool,
) -> Result<Option<CodexQueue>> {
    #[cfg(not(target_os = "linux"))]
    let _ = ordinary;
    let socket = mail
        .codex_target(&peer.address)?
        .map(|(_, socket, _)| socket);
    #[cfg(not(target_os = "linux"))]
    if socket.is_none() {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    let queue = stock::resolve_owner(peer)?;
    #[cfg(target_os = "linux")]
    let cross_target = match queue.as_ref() {
        Some(queue) if !same_directory(queue.root(), checkout)? => {
            ensure!(
                ordinary,
                "Codex native thread belongs to another worktree ({}) and the message is not an ordinary peer exchange",
                queue.root().display()
            );
            Some(super::peer::cross_project_codex_target(
                mail,
                peer,
                checkout,
                queue.root(),
            )?)
        }
        _ => None,
    };
    #[cfg(target_os = "linux")]
    let native_checkout = cross_target
        .as_ref()
        .map_or(checkout, |(_, _, directory)| directory.as_path());
    #[cfg(not(target_os = "linux"))]
    let native_checkout = checkout;
    #[cfg(target_os = "linux")]
    let cross_project = cross_target.is_some();
    #[cfg(not(target_os = "linux"))]
    let cross_project = false;
    #[cfg(target_os = "linux")]
    let client = queue
        .as_ref()
        .map(|q| q.connect(native_checkout))
        .transpose()?;
    #[cfg(not(target_os = "linux"))]
    let client: Option<Connection> = None;
    let (mut native, route, host) = match (client, socket) {
        (Some(connection), _) => {
            let host = queue
                .as_ref()
                .map(|q| q.host_key())
                .unwrap_or_else(|| "stock".into());
            (
                Native::initialize(connection).await?,
                if cross_project {
                    "codex-editor-queue-cross-project"
                } else {
                    "codex-editor-queue"
                },
                host,
            )
        }
        (None, Some(path)) => (
            Native::open(&path).await?,
            "codex-app-server",
            socket_host_key(&path),
        ),
        (None, None) => return Ok(None),
    };
    native.thread(peer, native_checkout).await?;
    #[cfg(target_os = "linux")]
    if let Some(queue) = &queue {
        queue.revalidate(peer, native_checkout)?;
        if let Some((target_mail, target_peer, _)) = &cross_target {
            let (verified_mail, verified_peer, verified_checkout) =
                super::peer::cross_project_codex_target(mail, peer, checkout, queue.root())?;
            ensure!(
                verified_mail.project_id() == target_mail.project_id()
                    && verified_peer.address == target_peer.address
                    && same_directory(&verified_checkout, native_checkout)?,
                "Codex editor project or session registration changed during wake"
            );
        }
    }
    Ok(Some(CodexQueue {
        native,
        route,
        host,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SocketBirth {
    seconds: i64,
    nanos: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SocketFile {
    Absent,
    Present {
        dev: u64,
        ino: u64,
        birth: Option<SocketBirth>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SocketKey {
    Absent {
        path: String,
    },
    Live {
        path: String,
        dev: u64,
        ino: u64,
        birth: Option<SocketBirth>,
    },
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostRelation {
    Unchanged,
    NewGeneration,
    Unknown,
    Absent,
}

fn socket_host_key(path: &Path) -> String {
    match socket_file(path) {
        SocketFile::Absent => format!("socket:{}:absent", path.display()),
        SocketFile::Present { dev, ino, birth } => format_socket_host_key(path, dev, ino, birth),
    }
}

fn format_socket_host_key(path: &Path, dev: u64, ino: u64, birth: Option<SocketBirth>) -> String {
    let birth = match birth {
        Some(birth) => format!("btime={}.{}", birth.seconds, birth.nanos),
        None => "btime=unknown".to_owned(),
    };
    format!("socket:{}:{dev}:{ino}:{birth}", path.display())
}

fn socket_file(path: &Path) -> SocketFile {
    use std::{os::unix::fs::MetadataExt, time::UNIX_EPOCH};
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return SocketFile::Absent;
    };
    let birth = metadata.created().ok().and_then(|created| {
        let elapsed = created.duration_since(UNIX_EPOCH).ok()?;
        let seconds = i64::try_from(elapsed.as_secs()).ok()?;
        let nanos = elapsed.subsec_nanos();
        (nanos < 1_000_000_000 && (seconds > 0 || nanos > 0))
            .then_some(SocketBirth { seconds, nanos })
    });
    SocketFile::Present {
        dev: metadata.dev(),
        ino: metadata.ino(),
        birth,
    }
}

fn parse_socket_key(key: &str) -> Option<SocketKey> {
    let rest = key.strip_prefix("socket:")?;
    if let Some(path) = rest.strip_suffix(":absent") {
        return Some(SocketKey::Absent {
            path: path.to_owned(),
        });
    }
    if let Some((head, marker)) = rest.rsplit_once(':') {
        if let Some(value) = marker.strip_prefix("btime=") {
            let Some((head, ino)) = head.rsplit_once(':') else {
                return Some(SocketKey::Invalid);
            };
            let Some((path, dev)) = head.rsplit_once(':') else {
                return Some(SocketKey::Invalid);
            };
            let (Ok(dev), Ok(ino)) = (dev.parse::<u64>(), ino.parse::<u64>()) else {
                return Some(SocketKey::Invalid);
            };
            let birth = if value == "unknown" {
                None
            } else {
                let Some((seconds, nanos)) = value.split_once('.') else {
                    return Some(SocketKey::Invalid);
                };
                let (Ok(seconds), Ok(nanos)) = (seconds.parse::<i64>(), nanos.parse::<u32>())
                else {
                    return Some(SocketKey::Invalid);
                };
                if nanos >= 1_000_000_000 {
                    return Some(SocketKey::Invalid);
                }
                Some(SocketBirth { seconds, nanos })
            };
            return Some(SocketKey::Live {
                path: path.to_owned(),
                dev,
                ino,
                birth,
            });
        }
    }
    let Some((head, ino)) = rest.rsplit_once(':') else {
        return Some(SocketKey::Invalid);
    };
    let Some((path, dev)) = head.rsplit_once(':') else {
        return Some(SocketKey::Invalid);
    };
    let (Ok(dev), Ok(ino)) = (dev.parse::<u64>(), ino.parse::<u64>()) else {
        return Some(SocketKey::Invalid);
    };
    Some(SocketKey::Live {
        path: path.to_owned(),
        dev,
        ino,
        birth: None,
    })
}

fn host_is_live(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    !matches!(parse_socket_key(host), Some(SocketKey::Absent { .. }))
}

fn host_relation(recorded: Option<&str>, current: Option<&str>) -> HostRelation {
    let Some(current) = current else {
        return HostRelation::Absent;
    };
    let (current_path, current_dev, current_ino, current_birth) = match parse_socket_key(current) {
        Some(SocketKey::Live {
            path,
            dev,
            ino,
            birth,
        }) => (path, dev, ino, birth),
        Some(SocketKey::Absent { .. }) => return HostRelation::Absent,
        Some(SocketKey::Invalid) => return HostRelation::Unknown,
        None => {
            let Some(recorded) = recorded else {
                return HostRelation::Unknown;
            };
            return if recorded == current {
                HostRelation::Unchanged
            } else {
                HostRelation::NewGeneration
            };
        }
    };
    let Some(recorded) = recorded else {
        return HostRelation::Unknown;
    };
    let (recorded_path, recorded_dev, recorded_ino, recorded_birth) =
        match parse_socket_key(recorded) {
            Some(SocketKey::Live {
                path,
                dev,
                ino,
                birth,
            }) => (path, dev, ino, birth),
            Some(SocketKey::Absent { .. }) | Some(SocketKey::Invalid) => {
                return HostRelation::Unknown;
            }
            None => return HostRelation::NewGeneration,
        };
    match (recorded_birth, current_birth) {
        (Some(recorded_birth), Some(current_birth)) => {
            if recorded_path == current_path
                && recorded_dev == current_dev
                && recorded_ino == current_ino
                && recorded_birth == current_birth
            {
                HostRelation::Unchanged
            } else {
                HostRelation::NewGeneration
            }
        }
        // A legacy path/device/inode-only key or missing creation evidence is
        // not proof of a restarted host. Keep the retained attempt intact.
        _ => HostRelation::Unknown,
    }
}

fn expected_host(mail: &Mailbox, peer: &Peer) -> Result<Option<String>> {
    #[cfg(target_os = "linux")]
    if let Some(queue) = stock::resolve_owner(peer)? {
        return Ok(Some(queue.host_key()));
    }
    Ok(mail
        .codex_target(&peer.address)?
        .map(|(_, socket, _)| socket_host_key(&socket)))
}

fn batch_client_id(messages: &[Message], peer: &Peer) -> String {
    if messages.len() == 1 {
        return client_message_id(&messages[0]);
    }
    let mut hasher = Sha256::new();
    for message in messages {
        hasher.update(message.thread.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(peer.session.as_bytes());
    hasher.update(peer.address.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    format!("stateroot-batch-{}-{}", &digest[..16], peer.address)
}

fn batch_prompt(checkout: &Path, peer: &Peer, route: &str, messages: &[Message]) -> Result<String> {
    if route == "codex-editor-queue-cross-project" {
        messages
            .iter()
            .map(|message| super::peer::cross_project_prompt(checkout, peer, message))
            .collect::<Result<Vec<_>>>()
            .map(|blocks| blocks.join("\n\n"))
    } else {
        Ok(super::peer::native_input_batch(messages))
    }
}

struct PendingRetry {
    record: ActivationRecord,
    original_prompt: String,
    original_client_id: String,
    retry_messages: Vec<Message>,
    saw_native: bool,
    allow_retry: bool,
}

enum RetryReconcile {
    Accepted(&'static str),
    Unknown(&'static str),
    ProvenAbsent(Vec<Message>),
}

async fn reconcile_pending_retry(
    mail: &Mailbox,
    peer: &Peer,
    checkout: &Path,
    retry: &PendingRetry,
) -> Result<RetryReconcile> {
    #[cfg(target_os = "linux")]
    let ordinary = retry
        .retry_messages
        .iter()
        .all(super::peer::ordinary_pointer_wake);
    #[cfg(not(target_os = "linux"))]
    let ordinary = true;
    let Some(message) = retry.retry_messages.first() else {
        return Ok(RetryReconcile::ProvenAbsent(Vec::new()));
    };
    let (guard, _) = mail.codex_wake_paths(message)?;
    let Some(_lock) = ResourceMutationGuard::acquire(guard)? else {
        return Ok(RetryReconcile::Unknown(
            "Another sender is checking native wake for this session. The message is retained.",
        ));
    };
    let Some(mut queue) = connect_queue(mail, peer, checkout, ordinary).await? else {
        return Ok(RetryReconcile::Unknown(UNCERTAIN_WAKE));
    };
    let submission = match queue
        .find_submission(peer, &retry.original_client_id, &retry.original_prompt)
        .await
    {
        Ok(found) => found,
        Err(err) => {
            tracing::debug!("Codex queue reconciliation unavailable: {err:#}");
            return Ok(RetryReconcile::Unknown(UNCERTAIN_WAKE));
        }
    };
    if let Some(id) = submission {
        for message in &retry.retry_messages {
            let (_, receipt) = mail.codex_wake_paths(message)?;
            safe_io::atomic_replace_json(
                &receipt,
                &json!({"submission":id,"route":queue.route,"host":queue.host}),
            )?;
            mail.record_native(message, queue.route, DeliveryMode::Followup, Some(&id))?;
        }
        mail.update_activation(
            peer,
            &retry.record.batch,
            Some("accepted"),
            Some(&id),
            None,
            None,
        )?;
        return Ok(RetryReconcile::Accepted(
            if queue.route == "codex-editor-queue-cross-project" {
                "Codex accepted a cross-project pointer wake. The message remains in its original inbox until acknowledged or answered there."
            } else {
                "Codex accepted a native follow-up in the addressed session."
            },
        ));
    }
    if retry.saw_native {
        return Ok(RetryReconcile::Unknown(UNCERTAIN_WAKE));
    }
    if !retry.allow_retry {
        // Missing, legacy or changed host-generation evidence cannot prove
        // the original submission is absent. Keep the retained attempt intact.
        return Ok(RetryReconcile::Unknown(UNCERTAIN_WAKE));
    }
    let retry_prompt = batch_prompt(checkout, peer, &retry.record.route, &retry.retry_messages)?;
    let retry_client_id = batch_client_id(&retry.retry_messages, peer);
    if retry_client_id == retry.original_client_id && retry_prompt != retry.original_prompt {
        return Ok(RetryReconcile::Unknown(UNCERTAIN_WAKE));
    }
    let mut dispatch_guards = Vec::new();
    for message in &retry.retry_messages {
        let Some(guard) = mail.try_dispatch(message)? else {
            return Ok(RetryReconcile::Unknown(super::peer::LIVE_RECEIVER));
        };
        dispatch_guards.push(guard);
    }
    for message in &retry.retry_messages {
        mail.reset_unpresented_native_attempt(message)?;
    }
    mail.update_activation(
        peer,
        &retry.record.batch,
        Some("released"),
        None,
        None,
        Some("retrying requested batch with identical native identity"),
    )?;
    drop(dispatch_guards);
    Ok(RetryReconcile::ProvenAbsent(retry.retry_messages.clone()))
}

pub(super) async fn wake_batch(
    mail: &Mailbox,
    peer: &Peer,
    messages: &[Message],
) -> Result<Option<&'static str>> {
    let Some((resolved, checkout)) = mail.session_target(&peer.address, "codex")? else {
        return Ok(None);
    };
    ensure!(
        resolved.address == peer.address
            && resolved.harness == peer.harness
            && resolved.session == peer.session
            && resolved.fork == peer.fork,
        "Codex recipient registration changed"
    );
    let host = expected_host(mail, &resolved)?;
    let host_live = host_is_live(host.as_deref());
    let mut candidates = messages
        .iter()
        .filter(|message| message.to == resolved.address)
        .cloned()
        .collect::<Vec<_>>();
    let mut retry: Option<PendingRetry> = None;
    let mut retry_threads: Option<Vec<String>> = None;
    let mut host_unavailable = false;
    let mut live_claim = false;
    let mut preflight_queue: Option<CodexQueue> = None;
    let mut preflight_ordinary = true;
    for record in mail.activation_pending(&resolved)? {
        if !record.route.starts_with("codex") {
            mail.update_activation(
                &resolved,
                &record.batch,
                Some("released"),
                None,
                None,
                Some("native route changed"),
            )?;
            continue;
        }
        let relation = host_relation(record.host.as_deref(), host.as_deref());
        if host_live && relation == HostRelation::NewGeneration {
            // The exact live host generation changed. Its in-memory queue
            // cannot contain the old submission anymore, so retained
            // unpresented rows may be submitted again with their exact
            // original identity and content.
            let mut unpresented = Vec::new();
            for thread in &record.threads {
                if let Some(delivery) = mail.delivery_by_thread(&resolved, thread)? {
                    if delivery.message.to == resolved.address && delivery.pending() {
                        unpresented.push(delivery.message);
                    }
                }
            }
            if preflight_queue.is_none() {
                let ordinary = unpresented.iter().all(super::peer::ordinary_pointer_wake);
                let Some(queue) = connect_queue(mail, &resolved, &checkout, ordinary).await? else {
                    host_unavailable = true;
                    continue;
                };
                preflight_ordinary = ordinary;
                preflight_queue = Some(queue);
            }
            let mut guards = Vec::new();
            let mut claimed = false;
            for message in &unpresented {
                match mail.try_dispatch(message)? {
                    Some(guard) => guards.push(guard),
                    None => {
                        claimed = true;
                        break;
                    }
                }
            }
            if claimed {
                // A live receiver still owns this row. Keep the old batch
                // intact and do not resubmit until that claim settles.
                live_claim = true;
                continue;
            }
            for message in unpresented {
                mail.reset_unpresented_native_attempt(&message)?;
                if !candidates.iter().any(|item| item.thread == message.thread) {
                    candidates.push(message);
                }
            }
            mail.update_activation(
                &resolved,
                &record.batch,
                Some("released"),
                None,
                None,
                Some("native host changed"),
            )?;
            drop(guards);
            continue;
        }
        if !host_live || relation == HostRelation::Absent {
            // Transient host absence is not proof of a restart. Keep the
            // retained attempt intact.
            host_unavailable = true;
            continue;
        }
        if relation == HostRelation::Unknown && record.host.is_none() {
            host_unavailable = true;
        }
        if record.state == "requested" && retry.is_none() {
            let mut original = Vec::new();
            let mut unpresented = Vec::new();
            let mut saw_native = false;
            for thread in &record.threads {
                let Some(delivery) = mail.delivery_by_thread(&resolved, thread)? else {
                    continue;
                };
                if delivery.message.to != resolved.address {
                    continue;
                }
                if delivery.native.is_some() {
                    saw_native = true;
                }
                if delivery.pending() {
                    unpresented.push(delivery.message.clone());
                }
                original.push(delivery.message);
            }
            if original.is_empty() || unpresented.is_empty() {
                mail.update_activation(
                    &resolved,
                    &record.batch,
                    Some("released"),
                    None,
                    None,
                    Some("presented_or_gone"),
                )?;
                continue;
            }
            // Reconcile local native evidence before considering a replay.
            let mut accepted_native: Option<String> = None;
            let mut all_accepted = true;
            for message in &original {
                let delivery = mail.delivery(message)?;
                match delivery.native.and_then(|native| native.native_id) {
                    Some(id) if !id.is_empty() => {
                        if accepted_native.as_deref().is_some_and(|old| old != id) {
                            all_accepted = false;
                        }
                        accepted_native = Some(id);
                    }
                    _ => all_accepted = false,
                }
            }
            if all_accepted {
                if let Some(id) = accepted_native {
                    mail.update_activation(
                        &resolved,
                        &record.batch,
                        Some("accepted"),
                        Some(&id),
                        None,
                        None,
                    )?;
                    continue;
                }
            }
            let original_prompt = batch_prompt(&checkout, &resolved, &record.route, &original)?;
            let original_client_id = batch_client_id(&original, &resolved);
            retry = Some(PendingRetry {
                record,
                original_prompt,
                original_client_id,
                retry_messages: unpresented,
                saw_native,
                allow_retry: host_live && relation == HostRelation::Unchanged,
            });
        }
    }
    if live_claim {
        return Ok(Some(super::peer::LIVE_RECEIVER));
    }
    if let Some(retry_batch) = retry.as_ref() {
        match reconcile_pending_retry(mail, &resolved, &checkout, retry_batch).await? {
            RetryReconcile::Accepted(detail) | RetryReconcile::Unknown(detail) => {
                return Ok(Some(detail));
            }
            RetryReconcile::ProvenAbsent(messages) => {
                candidates = messages;
                retry_threads = Some(retry_batch.record.threads.clone());
            }
        }
    }
    super::peer::sort_pending_for_wake(&mut candidates);
    // A retained follow-up must not start a second native admission while an
    // earlier accepted activation for this exact recipient is unpresented.
    if retry_threads.is_none() {
        let active = mail.activation_pending(&resolved)?;
        let accepted = active.iter().any(|record| {
            record.route.starts_with("codex")
                && record.state == "accepted"
                && host_live
                && matches!(
                    host_relation(record.host.as_deref(), host.as_deref()),
                    HostRelation::Unchanged | HostRelation::Unknown
                )
        });
        if accepted {
            let pending_steer = candidates.iter().any(|message| {
                message.mode == DeliveryMode::Steer
                    && mail.delivery(message).is_ok_and(|delivery| {
                        delivery.pending()
                            && delivery.native.is_none()
                            && delivery.state == "queued"
                    })
            });
            if !pending_steer {
                return Ok(Some(super::peer::COALESCED_WAKE));
            }
            // Explicit steering is delivered now, without coalescing it into
            // the earlier ordinary follow-up batch.
            candidates.retain(|message| message.mode == DeliveryMode::Steer);
        }
    }
    if retry_threads.is_none()
        && candidates.iter().any(|message| {
            message.mode == DeliveryMode::Steer
                && mail.delivery(message).is_ok_and(|delivery| {
                    delivery.pending() && delivery.native.is_none() && delivery.state == "queued"
                })
        })
    {
        candidates.retain(|message| message.mode == DeliveryMode::Steer);
    }
    let mut eligible = Vec::new();
    let mut saw_accepted = false;
    let mut saw_uncertain = false;
    for message in &candidates {
        if message.to != resolved.address {
            continue;
        }
        let Ok(delivery) = mail.delivery(message) else {
            continue;
        };
        if !delivery.pending() {
            continue;
        }
        let (_, receipt_path) = mail.codex_wake_paths(message)?;
        if receipt_path.try_exists()? {
            if delivery.native.is_some() {
                saw_accepted = true;
            } else {
                saw_uncertain = true;
            }
            continue;
        }
        if delivery.native.is_some() {
            saw_accepted = true;
            continue;
        }
        if delivery.state != "queued" {
            saw_uncertain = true;
            continue;
        }
        eligible.push(delivery.message);
    }
    eligible.truncate(stateroot_core::peers::MAX_BATCH_MESSAGES);
    if eligible.is_empty() {
        return Ok(Some(if saw_accepted {
            "Codex already accepted a wake request for this message."
        } else if saw_uncertain || host_unavailable {
            UNCERTAIN_WAKE
        } else if retry_threads.is_some() {
            super::peer::COALESCED_WAKE
        } else {
            "Already presented to the receiving session."
        }));
    }
    let (guard, _) = mail.codex_wake_paths(&eligible[0])?;
    let Some(_lock) = ResourceMutationGuard::acquire(guard)? else {
        return Ok(Some(
            "Another sender is checking native wake for this session.",
        ));
    };
    eligible.retain(|message| {
        mail.delivery(message).is_ok_and(|delivery| {
            delivery.pending() && delivery.native.is_none() && delivery.state == "queued"
        })
    });
    if eligible.is_empty() {
        return Ok(Some("Already presented to the receiving session."));
    }
    #[cfg(target_os = "linux")]
    let ordinary = eligible.iter().all(super::peer::ordinary_pointer_wake);
    #[cfg(not(target_os = "linux"))]
    let ordinary = true;
    let queue = if preflight_queue.is_some() && ordinary == preflight_ordinary {
        preflight_queue
    } else {
        connect_queue(mail, &resolved, &checkout, ordinary).await?
    };
    let Some(mut queue) = queue else {
        return Ok(None);
    };
    let mut _dispatch_guards = Vec::new();
    let mut live_receiver = false;
    let mut retained = Vec::new();
    for message in eligible {
        let still_queued = mail.delivery(&message).is_ok_and(|delivery| {
            delivery.pending() && delivery.native.is_none() && delivery.state == "queued"
        });
        if !still_queued {
            continue;
        }
        match mail.try_dispatch(&message)? {
            Some(guard) => {
                retained.push(message);
                _dispatch_guards.push(guard);
            }
            None => live_receiver = true,
        }
    }
    eligible = retained;
    if eligible.is_empty() {
        return Ok(Some(if live_receiver {
            super::peer::LIVE_RECEIVER
        } else {
            "Already presented to the receiving session."
        }));
    }
    let prompt = batch_prompt(&checkout, &resolved, queue.route, &eligible)?;
    let batch = uuid::Uuid::now_v7().to_string();
    mail.record_activation_messages(
        &resolved,
        &batch,
        queue.route,
        &eligible,
        "requested",
        Some(&queue.host),
        None,
    )?;
    for message in &eligible {
        let (_, receipt) = mail.codex_wake_paths(message)?;
        safe_io::atomic_replace_json(
            &receipt,
            &json!({"state":"submitting","host":queue.host,"batch":batch}),
        )?;
    }
    let client_id = batch_client_id(&eligible, &resolved);
    // Native enqueue serializes with user prompts: it can start an idle
    // thread or wait behind an active turn. It does not steer that turn.
    let result = queue
        .native
        .call(
            "thread/queue/add",
            json!({
                "threadId": resolved.session,
                "input":[{"type":"text","text":prompt}],
                "clientUserMessageId":client_id
            }),
        )
        .await;
    let result = match result {
        Err(err) if err.is::<MethodUnavailable>() => {
            // The native server definitively rejected the method, so a later
            // attempt after an upgrade is safe. Every queued message stays intact.
            for message in &eligible {
                let (_, receipt) = mail.codex_wake_paths(message)?;
                let _ = std::fs::remove_file(receipt);
            }
            mail.update_activation(
                &resolved,
                &batch,
                Some("failed"),
                None,
                None,
                Some("native method unavailable"),
            )?;
            return Ok(Some(if queue.route == "codex-editor-queue-cross-project" {
                "Queued. This Codex server does not expose the native follow-up queue; no cross-project pointer was submitted."
            } else {
                "Queued. This Codex server does not expose the native follow-up queue."
            }));
        }
        Err(err) if err.is::<NativeRejected>() => {
            for message in &eligible {
                let (_, receipt) = mail.codex_wake_paths(message)?;
                let _ = std::fs::remove_file(receipt);
            }
            mail.update_activation(
                &resolved,
                &batch,
                Some("failed"),
                None,
                None,
                Some("native request rejected"),
            )?;
            return Err(err);
        }
        Err(err) => {
            // Transport failure: accepted state is unknown. Keep the exact
            // requested batch active so the next wake retries this same
            // content and clientUserMessageId instead of admitting new mail.
            mail.update_activation(
                &resolved,
                &batch,
                None,
                None,
                None,
                Some("native submission uncertain"),
            )?;
            return Err(err);
        }
        result => result?,
    };
    let submission = &result["queuedSubmission"];
    if submission["clientUserMessageId"] != client_id {
        for message in &eligible {
            let (_, receipt) = mail.codex_wake_paths(message)?;
            let _ = std::fs::remove_file(receipt);
        }
        mail.update_activation(
            &resolved,
            &batch,
            Some("failed"),
            None,
            None,
            Some("native submission mismatch"),
        )?;
        anyhow::bail!("Codex returned a different wake submission");
    }
    let Some(id) = submission["id"].as_str().filter(|id| !id.is_empty()) else {
        for message in &eligible {
            let (_, receipt) = mail.codex_wake_paths(message)?;
            let _ = std::fs::remove_file(receipt);
        }
        mail.update_activation(
            &resolved,
            &batch,
            Some("failed"),
            None,
            None,
            Some("native submission id missing"),
        )?;
        anyhow::bail!("Codex returned no native wake submission ID");
    };
    let route = queue.route;
    for message in &eligible {
        let (_, receipt) = mail.codex_wake_paths(message)?;
        safe_io::atomic_replace_json(
            &receipt,
            &json!({"submission":id,"route":route,"host":queue.host}),
        )?;
        mail.record_native(message, route, DeliveryMode::Followup, Some(id))?;
    }
    mail.update_activation(&resolved, &batch, Some("accepted"), Some(id), None, None)?;
    // An explicit ack can win while queue/add is still returning. In that
    // case the recipient could not have seen our submission ID yet.
    let all_settled = eligible.iter().all(|message| {
        mail.delivery(message)
            .is_ok_and(|delivery| !delivery.pending())
    });
    if all_settled {
        let presented = eligible
            .iter()
            .all(|message| mail.delivery(message).is_ok_and(|leg| leg.presented));
        mail.update_activation(
            &resolved,
            &batch,
            Some(if presented { "presented" } else { "released" }),
            Some(id),
            None,
            Some("settled during submission"),
        )?;
        let withdraw_id = id.to_owned();
        withdraw_best_effort(async {
            queue
                .withdraw(&resolved, &client_id, &prompt, &withdraw_id)
                .await?;
            Ok(())
        })
        .await;
        return Ok(Some(if presented {
            "Already presented to the receiving session."
        } else {
            "Delegation outcome already settled."
        }));
    }
    Ok(Some(if route == "codex-editor-queue-cross-project" {
        "Codex accepted a cross-project pointer wake. The message remains in its original inbox until acknowledged or answered there."
    } else {
        "Codex accepted a native follow-up in the addressed session."
    }))
}
// The durable inbox acknowledgement comes first. An offline, older or
// racing server must never turn it into a failed ack or a second send.
async fn withdraw_best_effort(cleanup: impl std::future::Future<Output = Result<()>>) {
    match timeout(RPC_TIMEOUT, cleanup).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::debug!("Codex queue withdrawal unavailable: {err}"),
        Err(_) => tracing::debug!("Codex queue withdrawal timed out"),
    }
}

pub(super) async fn acknowledged(mail: &Mailbox, peer: &Peer, thread: &str) {
    if peer.harness != "codex" {
        return;
    }
    withdraw_best_effort(async {
        let leg = mail
            .delivery_by_thread(peer, thread)?
            .context("missing delivery")?;
        ensure!(
            !leg.pending() && leg.message.to == peer.address,
            "unsettled delivery"
        );
        let Some(receipt) = leg.native else {
            return Ok(());
        };
        let Some(id) = receipt.native_id.filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        if !matches!(
            receipt.route.as_str(),
            "codex-app-server"
                | "codex-editor-queue"
                | "codex-editor-queue-cross-project"
                | "codex"
        ) {
            return Ok(());
        }
        // A host submission is indivisible. Rebuild it only if every
        // sibling has independently settled under the same native receipt.
        let mut messages = Vec::new();
        if let Some(group) = leg.grouping {
            ensure!(
                !group.threads.is_empty()
                    && group.threads.len() <= stateroot_core::peers::MAX_BATCH_MESSAGES,
                "invalid native grouping"
            );
            for member in &group.threads {
                let Some(other) = mail.delivery_by_thread(peer, member)? else {
                    return Ok(());
                };
                if other.pending()
                    || other.native.as_ref().is_none_or(|native| {
                        native.native_id.as_deref() != Some(&id) || native.route != receipt.route
                    })
                    || other
                        .grouping
                        .as_ref()
                        .is_none_or(|g| g.batch != group.batch || g.threads != group.threads)
                {
                    return Ok(());
                }
                messages.push(other.message);
            }
        } else {
            messages.push(leg.message);
        }
        let checkout = mail.checkout(peer)?;
        let ordinary = messages.iter().all(super::peer::ordinary_pointer_wake);
        let Some(mut queue) = connect_queue(mail, peer, &checkout, ordinary).await? else {
            return Ok(());
        };
        // Older wake receipts used "codex" for both transports.
        ensure!(
            receipt.route == queue.route || receipt.route == "codex",
            "Codex route changed"
        );
        let client_id = batch_client_id(&messages, peer);
        let prompt = batch_prompt(&checkout, peer, queue.route, &messages)?;
        if queue.withdraw(peer, &client_id, &prompt, &id).await? {
            for message in &messages {
                mail.retire_notice(peer, message, true)?;
            }
        }
        Ok(())
    })
    .await;
}

impl CodexQueue {
    async fn find_submission(
        &mut self,
        peer: &Peer,
        client_id: &str,
        prompt: &str,
    ) -> Result<Option<String>> {
        let mut params = json!({"threadId": peer.session});
        loop {
            let page = self
                .native
                .call("thread/queue/list", params.clone())
                .await?;
            let items = page["data"]
                .as_array()
                .context("missing Codex queue page")?;
            for item in items {
                if original_submission(item, client_id, prompt) {
                    if let Some(id) = item["id"].as_str().filter(|id| !id.is_empty()) {
                        return Ok(Some(id.to_owned()));
                    }
                }
            }
            let Some(next) = page["nextCursor"].as_str() else {
                return Ok(None);
            };
            ensure!(
                !next.is_empty() && params["cursor"] != next,
                "invalid Codex queue cursor"
            );
            params["cursor"] = json!(next);
        }
    }

    async fn withdraw(
        &mut self,
        peer: &Peer,
        client_id: &str,
        prompt: &str,
        id: &str,
    ) -> Result<bool> {
        let mut params = json!({"threadId":peer.session});
        loop {
            let page = self
                .native
                .call("thread/queue/list", params.clone())
                .await?;
            let items = page["data"]
                .as_array()
                .context("missing Codex queue page")?;
            if let Some(item) = items.iter().find(|item| item["id"] == id) {
                // A queued message can be edited in the editor. Preserve
                // user changes even if both of the original IDs survive.
                if !original_submission(item, client_id, prompt) {
                    return Ok(false);
                }
                let deletion = self
                    .native
                    .call(
                        "thread/queue/delete",
                        json!({
                            "threadId": peer.session, "queuedSubmissionId": id
                        }),
                    )
                    .await?;
                return Ok(deletion.get("deleted").and_then(Value::as_bool) != Some(false));
            }
            let Some(next) = page["nextCursor"].as_str() else {
                return Ok(false);
            };
            ensure!(
                !next.is_empty() && params["cursor"] != next,
                "invalid Codex queue cursor"
            );
            params["cursor"] = json!(next);
        }
    }
}

fn original_submission(item: &Value, client_id: &str, prompt: &str) -> bool {
    if item["clientUserMessageId"] != client_id {
        return false;
    }
    let Some([part]) = item["input"].as_array().map(Vec::as_slice) else {
        return false;
    };
    part["type"] == "text"
        && part["text"] == prompt
        && part
            .get("text_elements")
            .is_none_or(|spans| spans.as_array().is_some_and(Vec::is_empty))
}

fn shell_path(path: &Path) -> Result<String> {
    let text = path.to_str().context("launcher path is not UTF-8")?;
    Ok(format!("'{}'", text.replace('\'', "'\"'\"'")))
}

pub(super) fn launcher(config: &Path, codex: &Path) -> Result<()> {
    let codex = codex
        .canonicalize()
        .context("Codex executable unavailable")?;
    ensure!(codex.is_file(), "select a Codex executable file");
    let stateroot = std::env::current_exe()?;
    std::fs::create_dir_all(config)?;
    let path = config.canonicalize()?.join("codex-peer-launcher");
    ensure!(
        codex != path && codex != stateroot,
        "select the native Codex executable"
    );
    let script = format!(
        "#!/bin/sh\nexec {} peer codex-host --codex {} -- \"$@\"\n",
        shell_path(&stateroot)?,
        shell_path(&codex)?
    );
    safe_io::atomic_replace(&path, script.as_bytes())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    println!("{}", path.display());
    Ok(())
}

async fn bind_loaded_thread(thread: Value, socket: PathBuf) -> Result<()> {
    if !matches!(thread["status"]["type"].as_str(), Some("idle" | "active")) {
        return Ok(());
    }
    let Some((session, checkout)) =
        thread["id"]
            .as_str()
            .zip(thread["cwd"].as_str())
            .and_then(|(id, cwd)| {
                uuid::Uuid::parse_str(id).ok()?;
                Some((id, find_project_root(Path::new(cwd))?))
            })
    else {
        return Ok(());
    };
    let mailbox = Mailbox::open(&checkout)?;
    let peer = mailbox.join("codex", session)?;
    mailbox.bind_codex_socket(&peer.address, &socket)?;
    if let Err(error) = super::peer::recover_peer(&mailbox, &peer).await {
        tracing::debug!("Codex restored thread peer recovery unavailable: {error:#}");
    }
    Ok(())
}

pub(crate) async fn start_server(
    mut command: Command,
    startup: Duration,
) -> Result<(tempfile::TempDir, PathBuf, tokio::process::Child)> {
    let dir = tempfile::Builder::new().prefix("sr-codex-").tempdir()?;
    let socket = dir.path().join("control.sock");
    command
        .arg("--listen")
        .arg(format!("unix://{}", socket.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    let mut server = command.spawn()?;
    let deadline = Instant::now() + startup;
    while !socket.exists() {
        ensure!(
            server.try_wait()?.is_none(),
            "Codex app server exited before listening"
        );
        ensure!(
            Instant::now() < deadline,
            "Codex app server did not open its control socket"
        );
        sleep(Duration::from_millis(25)).await;
    }
    Ok((dir, socket, server))
}

pub(crate) async fn host(codex: &Path, args: &[OsString]) -> Result<()> {
    // Only the editor's normal stdio app-server invocation is redirected.
    let app_server = args.iter().position(|arg| arg == "app-server");
    if !app_server.is_some_and(|i| {
        args[i + 1..]
            .iter()
            .all(|arg| arg == "--analytics-default-enabled" || arg == "--stdio")
    }) {
        return Err(std::process::Command::new(codex).args(args).exec().into());
    }
    let mut command = Command::new(codex);
    command.args(args.iter().filter(|arg| *arg != "--stdio"));
    let (_dir, socket, mut server) = start_server(command, RPC_TIMEOUT).await?;
    let mut ws = timeout(RPC_TIMEOUT, connect(&socket)).await??;
    let (input, mut lines) = mpsc::channel(32);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if input.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut stdout = io::stdout();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            line = lines.recv() => match line {
                Some(line) => ws.send(Frame::text(line?)).await?,
                None => break,
            },
            frame = ws.next() => match frame.transpose()? {
                Some(Frame::Text(line)) => {
                    stdout.write_all(line.as_bytes()).await?;
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                    // A restored editor thread can register before its first
                    // prompt, including mail queued before the editor reopened.
                    if line.contains("\"thread\"") {
                        if let Ok(reply) = serde_json::from_str::<Value>(&line) {
                            if let Some(thread) = reply.pointer("/result/thread") {
                                let thread = thread.clone();
                                let socket = socket.clone();
                                tokio::spawn(async move {
                                    if let Err(error) = bind_loaded_thread(thread, socket).await {
                                        tracing::debug!("Codex peer socket unavailable: {error}");
                                    }
                                });
                            }
                        }
                    }
                }
                Some(Frame::Close(_)) | None => break,
                Some(_) => {}
            },
            status = server.wait() => {
                ensure!(status?.success(), "Codex app server exited");
                return Ok(());
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    server.kill().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::CString,
        os::unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
            net::UnixListener,
        },
    };

    fn stamp(seconds: i64, nanos: u32) -> Option<SocketBirth> {
        Some(SocketBirth { seconds, nanos })
    }

    #[test]
    fn same_inode_with_distinct_creation_evidence_is_a_new_generation() {
        let path = Path::new("/tmp/codex.sock");
        let old = format_socket_host_key(path, 7, 42, stamp(1_798_828_416, 151_434_394));
        let new = format_socket_host_key(path, 7, 42, stamp(1_798_828_417, 675_434_057));
        assert!(matches!(
            parse_socket_key(&old),
            Some(SocketKey::Live {
                dev: 7,
                ino: 42,
                ..
            })
        ));
        assert!(matches!(
            parse_socket_key(&new),
            Some(SocketKey::Live {
                dev: 7,
                ino: 42,
                ..
            })
        ));
        assert_eq!(
            host_relation(Some(&old), Some(&new)),
            HostRelation::NewGeneration
        );
        assert_eq!(
            host_relation(Some(&new), Some(&old)),
            HostRelation::NewGeneration
        );
    }

    #[test]
    fn unchanged_socket_generation_is_preserved() {
        let path = Path::new("/tmp/a:b/codex.sock");
        let key = format_socket_host_key(path, 7, 42, stamp(100, 1));
        assert_eq!(
            host_relation(Some(&key), Some(&key)),
            HostRelation::Unchanged
        );
        assert!(host_is_live(Some(&key)));
    }

    #[test]
    fn legacy_socket_key_never_proves_a_new_generation() {
        let path = Path::new("/tmp/codex.sock");
        let legacy = format!("socket:{}:7:42", path.display());
        let legacy_other = format!("socket:{}:8:43", path.display());
        let current = format_socket_host_key(path, 7, 42, stamp(100, 1));
        assert_eq!(
            host_relation(Some(&legacy), Some(&current)),
            HostRelation::Unknown
        );
        assert_eq!(
            host_relation(Some(&legacy_other), Some(&current)),
            HostRelation::Unknown
        );
        assert_eq!(
            host_relation(Some(&current), Some(&legacy)),
            HostRelation::Unknown
        );
        assert_eq!(
            host_relation(Some(&legacy), Some(&legacy)),
            HostRelation::Unknown
        );
    }

    #[test]
    fn unknown_or_missing_socket_evidence_is_not_a_new_generation() {
        let path = Path::new("/tmp/codex.sock");
        let known = format_socket_host_key(path, 7, 42, stamp(100, 1));
        let unknown = format_socket_host_key(path, 7, 42, None);
        let absent = format!("socket:{}:absent", path.display());
        let invalid = format!("socket:{}:missing", path.display());
        assert_eq!(
            host_relation(Some(&known), Some(&unknown)),
            HostRelation::Unknown
        );
        assert_eq!(
            host_relation(Some(&unknown), Some(&known)),
            HostRelation::Unknown
        );
        assert_eq!(host_relation(None, Some(&known)), HostRelation::Unknown);
        assert_eq!(
            host_relation(Some(&known), Some(&invalid)),
            HostRelation::Unknown
        );
        assert_eq!(
            host_relation(Some(&known), Some(&absent)),
            HostRelation::Absent
        );
        assert_eq!(host_relation(Some(&known), None), HostRelation::Absent);
        assert!(!host_is_live(Some(&absent)));
        assert!(host_is_live(Some(&unknown)));
    }

    #[test]
    fn stock_editor_host_identity_keeps_exact_semantics() {
        let first = "stock:123:456:/home/example";
        let second = "stock:124:456:/home/example";
        assert_eq!(
            host_relation(Some(first), Some(first)),
            HostRelation::Unchanged
        );
        assert_eq!(
            host_relation(Some(first), Some(second)),
            HostRelation::NewGeneration
        );
        assert!(host_is_live(Some(first)));
    }

    #[test]
    fn metadata_touch_does_not_change_socket_host_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("codex.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        let before = socket_host_key(&path);
        assert!(host_is_live(Some(&before)));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let after_chmod = socket_host_key(&path);
        assert_eq!(before, after_chmod);
        let path_c = CString::new(path.as_os_str().as_bytes()).unwrap();
        let times = [
            libc::timespec {
                tv_sec: 1_700_000_000,
                tv_nsec: 111_111_111,
            },
            libc::timespec {
                tv_sec: 1_700_000_001,
                tv_nsec: 222_222_222,
            },
        ];
        assert_eq!(
            unsafe { libc::utimensat(libc::AT_FDCWD, path_c.as_ptr(), times.as_ptr(), 0) },
            0
        );
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(metadata.atime(), 1_700_000_000);
        assert_eq!(metadata.mtime(), 1_700_000_001);
        let after_times = socket_host_key(&path);
        assert_eq!(before, after_times);
        std::fs::remove_file(&path).unwrap();
        let absent = socket_host_key(&path);
        assert!(absent.ends_with(":absent"));
        assert!(!host_is_live(Some(&absent)));
    }
}
