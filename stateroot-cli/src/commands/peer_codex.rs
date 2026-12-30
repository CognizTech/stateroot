//! Wake a thread through its owning Codex app server. The editor and wake
//! client use the same native server and the same conversation.

use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stateroot_core::{
    local_store::find_project_root,
    path_identity::same_directory,
    peers::{DeliveryMode, Mailbox, Message, Peer},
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
type Socket = WebSocketStream<UnixStream>;

#[cfg(target_os = "linux")]
mod stock;

#[derive(Debug, thiserror::Error)]
#[error("Codex did not expose the requested native method")]
struct MethodUnavailable;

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
                    ensure!(value.get("error").is_none(), "Codex refused {method}");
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
    Ok(())
}

struct CodexQueue {
    native: Native,
    route: &'static str,
    prompt: String,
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
    msg: &Message,
) -> Result<Option<CodexQueue>> {
    let socket = mail.codex_target(&msg.to)?.map(|(_, socket, _)| socket);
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
                super::peer::ordinary_pointer_wake(msg),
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
    let prompt = if cross_project {
        super::peer::cross_project_prompt(checkout, peer, msg)?
    } else {
        super::peer::native_input(msg)
    };
    #[cfg(not(target_os = "linux"))]
    let prompt = super::peer::native_input(msg);
    #[cfg(target_os = "linux")]
    let client = queue
        .as_ref()
        .map(|q| q.connect(native_checkout))
        .transpose()?;
    #[cfg(not(target_os = "linux"))]
    let client: Option<Connection> = None;
    let (mut native, route) = match (client, socket) {
        (Some(connection), _) => (
            Native::initialize(connection).await?,
            if cross_project {
                "codex-editor-queue-cross-project"
            } else {
                "codex-editor-queue"
            },
        ),
        (None, Some(path)) => (Native::open(&path).await?, "codex-app-server"),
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
        prompt,
    }))
}

pub(super) async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
    let Some((peer, checkout)) = mail.session_target(&msg.to, "codex")? else {
        return Ok(None);
    };
    let (guard, receipt) = mail.codex_wake_paths(msg)?;
    let Some(_lock) = ResourceMutationGuard::acquire(guard)? else {
        return Ok(Some(
            "Another sender is checking native wake for this session.",
        ));
    };
    let delivery = mail.delivery(msg)?;
    if delivery.presented {
        return Ok(Some("Already presented to the receiving session."));
    }
    let msg = &delivery.message;
    match std::fs::read(&receipt) {
        Ok(bytes) => {
            let receipt: Value = serde_json::from_slice(&bytes)?;
            return Ok(Some(
                if receipt["submission"].is_string() || receipt["turn"].is_string() {
                    "Codex already accepted a wake request for this message."
                } else {
                    "A prior Codex wake request has an uncertain outcome. The message is retained."
                },
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let Some(mut queue) = connect_queue(mail, &peer, &checkout, msg).await? else {
        return Ok(None);
    };
    if mail.delivery(msg)?.presented {
        return Ok(Some("Already presented to the receiving session."));
    }
    safe_io::atomic_replace_json(&receipt, &json!({"state":"submitting"}))?;
    let client_id = client_message_id(msg);
    // Native enqueue serializes with user prompts: it can start an idle
    // thread or wait behind an active turn. It does not steer that turn.
    let result = queue
        .native
        .call(
            "thread/queue/add",
            json!({
                "threadId":peer.session,
                "input":[{"type":"text","text":queue.prompt}],
                "clientUserMessageId":client_id
            }),
        )
        .await;
    let result = match result {
        Err(err) if err.is::<MethodUnavailable>() => {
            // The native server definitively rejected the method, so a later
            // attempt after an upgrade is safe. The queued message is intact.
            std::fs::remove_file(&receipt)?;
            return Ok(Some(if queue.route == "codex-editor-queue-cross-project" {
                "Queued. This Codex server does not expose the native follow-up queue; no cross-project pointer was submitted."
            } else {
                "Queued. This Codex server does not expose the native follow-up queue."
            }));
        }
        result => result?,
    };
    let submission = &result["queuedSubmission"];
    ensure!(
        submission["clientUserMessageId"] == client_id,
        "Codex returned a different wake submission"
    );
    let id = submission["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("Codex returned no native wake submission ID")?;
    let route = queue.route;
    safe_io::atomic_replace_json(&receipt, &json!({"submission":id,"route":route}))?;
    mail.record_native(msg, route, DeliveryMode::Followup, Some(id))?;
    // An explicit ack can win while queue/add is still returning. In that
    // case the recipient could not have seen our submission ID yet.
    if mail.delivery(msg)?.presented {
        withdraw_best_effort(queue.withdraw(&peer, msg, id)).await;
        return Ok(Some("Already presented to the receiving session."));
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
        let exchange = mail.thread(thread)?;
        let leg = if exchange.question.message.to == peer.address {
            exchange.question
        } else {
            exchange.reply.context("missing acknowledged reply")?
        };
        ensure!(
            leg.presented && leg.message.to == peer.address,
            "wrong delivery"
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
        let checkout = mail.checkout(peer)?;
        let Some(mut queue) = connect_queue(mail, peer, &checkout, &leg.message).await? else {
            return Ok(());
        };
        // Older wake receipts used "codex" for both transports.
        ensure!(
            receipt.route == queue.route || receipt.route == "codex",
            "Codex route changed"
        );
        queue.withdraw(peer, &leg.message, &id).await
    })
    .await;
}

impl CodexQueue {
    async fn withdraw(&mut self, peer: &Peer, msg: &Message, id: &str) -> Result<()> {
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
                if !original_submission(item, &client_message_id(msg), &self.prompt) {
                    return Ok(());
                }
                self.native
                    .call(
                        "thread/queue/delete",
                        json!({
                            "threadId": peer.session, "queuedSubmissionId": id
                        }),
                    )
                    .await?;
                return Ok(());
            }
            let Some(next) = page["nextCursor"].as_str() else {
                return Ok(());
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
    if mailbox.bind_codex_socket(&peer.address, &socket)? {
        for message in mailbox.inbox(&peer, usize::MAX)? {
            let (_, receipt) = mailbox.codex_wake_paths(&message)?;
            if !receipt.try_exists()? {
                super::peer::wake(&mailbox, &message).await?;
                break;
            }
        }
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
