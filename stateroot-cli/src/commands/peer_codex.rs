//! Wake a thread through its owning Codex app server. The editor and wake
//! client use the same native server and the same conversation.

use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stateroot_core::{
    local_store::find_project_root,
    path_identity::same_directory,
    peers::{Kind, Mailbox, Message, Peer},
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

struct Native {
    socket: Socket,
    request: u64,
}

impl Native {
    async fn open(path: &Path) -> Result<Self> {
        let mut native = Self {
            socket: timeout(RPC_TIMEOUT, connect(path)).await??,
            request: 0,
        };
        native
            .call(
                "initialize",
                json!({"clientInfo":{"name":"stateroot","version":env!("CARGO_PKG_VERSION")}}),
            )
            .await?;
        native
            .socket
            .send(Frame::text(r#"{"method":"initialized"}"#))
            .await?;
        Ok(native)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.request += 1;
        let id = self.request;
        timeout(RPC_TIMEOUT, async {
            self.socket
                .send(Frame::text(
                    json!({"id":id,"method":method,"params":params}).to_string(),
                ))
                .await?;
            while let Some(frame) = self.socket.next().await {
                let Frame::Text(line) = frame? else { continue };
                let value: Value = serde_json::from_str(&line)?;
                if value["id"] == id && value.get("method").is_none() {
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
        ensure!(
            matches!(thread["status"]["type"].as_str(), Some("idle" | "active")),
            "Codex thread is not loaded by this native server"
        );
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

pub(super) async fn wake(mail: &Mailbox, msg: &Message) -> Result<Option<&'static str>> {
    let Some((peer, socket, checkout)) = mail.codex_target(&msg.to)? else {
        return Ok(None);
    };
    let (guard, receipt) = mail.codex_wake_paths(msg)?;
    let Some(_lock) = ResourceMutationGuard::acquire(guard)? else {
        return Ok(Some(
            "Another sender is checking native wake for this session.",
        ));
    };
    let exchange = mail.thread(&msg.thread)?;
    let presented = match msg.kind {
        Kind::Question => exchange.question.presented,
        Kind::Reply => exchange.reply.is_some_and(|delivery| delivery.presented),
    };
    if presented {
        return Ok(Some("Already presented to the receiving session."));
    }
    match std::fs::read(&receipt) {
        Ok(bytes) => {
            let receipt: Value = serde_json::from_slice(&bytes)?;
            return Ok(Some(if receipt["turn"].as_str().is_some() {
                "Codex already accepted a turn request for this message."
            } else {
                "A prior Codex wake request has an uncertain outcome. The message is retained."
            }));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let mut native = Native::open(&socket).await?;
    let thread = native.thread(&peer, &checkout).await?;
    if thread["status"]["type"] != "idle" {
        return Ok(Some(
            "Codex is active. The message is queued for its next hook.",
        ));
    }
    let prompt = format!(
        "StateRoot peer mail for this conversation. Read the attached notice and check for other pending messages with stateroot peer inbox --as {}. Continue in the existing checkout.",
        peer.address
    );
    safe_io::atomic_replace_json(&receipt, &json!({"state":"submitting"}))?;
    let result = native
        .call(
            "turn/start",
            json!({
                "threadId":peer.session,
                "input":[{"type":"text","text":prompt}],
                "clientUserMessageId":format!("stateroot-{}-{}",msg.thread,msg.to)
            }),
        )
        .await?;
    let turn = result["turn"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("Codex returned no turn receipt")?;
    safe_io::atomic_replace_json(&receipt, &json!({"turn":turn}))?;
    Ok(Some(
        "Codex accepted a turn request in the addressed session.",
    ))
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
                wake(&mailbox, &message).await?;
                break;
            }
        }
    }
    Ok(())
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
    let dir = tempfile::Builder::new().prefix("sr-codex-").tempdir()?;
    let socket = dir.path().join("control.sock");
    let mut command = Command::new(codex);
    command
        .args(args.iter().filter(|arg| *arg != "--stdio"))
        .arg("--listen")
        .arg(format!("unix://{}", socket.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    let mut server = command.spawn()?;
    let deadline = Instant::now() + RPC_TIMEOUT;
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
