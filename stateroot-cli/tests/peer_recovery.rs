#![cfg(unix)]
//! Focused standalone queued-peer recovery regressions over isolated local
//! mocked Codex transports. No real queues, agents, managers or credentials.

#[path = "support/mod.rs"]
mod support;

use assert_cmd::Command;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use support::{homes, init_project};

fn stateroot(config: &Path, user: &Path, cwd: &Path) -> Command {
    let mut cmd = support::stateroot(config, user, cwd);
    cmd.env_remove("STATEROOT_DELEGATION_DEPTH");
    cmd
}

fn json_run(config: &Path, user: &Path, cwd: &Path, args: &[&str]) -> Value {
    let out = stateroot(config, user, cwd).args(args).assert().success();
    serde_json::from_slice(&out.get_output().stdout).expect("json output")
}

fn join(config: &Path, user: &Path, project: &Path, harness: &str, session: &str) -> String {
    let value = json_run(
        config,
        user,
        project,
        &[
            "peer",
            "join",
            "--harness",
            harness,
            "--session",
            session,
            "--json",
        ],
    );
    value["peer"]["address"].as_str().unwrap().to_owned()
}

fn bind_codex(config: &Path, user: &Path, project: &Path, address: &str, socket: &Path) -> bool {
    stateroot(config, user, project)
        .args(["peer", "bind-codex", "--as", address, "--socket"])
        .arg(socket)
        .assert()
        .get_output()
        .status
        .success()
}

fn notify(
    config: &Path,
    user: &Path,
    project: &Path,
    to: &str,
    sender: &str,
    text: &str,
    request: &str,
) -> Value {
    json_run(
        config,
        user,
        project,
        &[
            "peer",
            "notify",
            to,
            text,
            "--as",
            sender,
            "--request-id",
            request,
            "--json",
        ],
    )
}

fn hook_codex(
    config: &Path,
    user: &Path,
    cwd: &Path,
    session: &str,
    payload_cwd: &Path,
    prompt: &Value,
    worker_launch: Option<&str>,
) -> String {
    let mut cmd = stateroot(config, user, cwd);
    if let Some(worker) = worker_launch {
        cmd.env("STATEROOT_WORKER_LAUNCH", worker);
    } else {
        cmd.env_remove("STATEROOT_WORKER_LAUNCH");
    }
    let out = cmd
        .args(["hook", "UserPromptSubmit", "--harness", "codex"])
        .write_stdin(json!({"session_id":session, "cwd":payload_cwd, "prompt":prompt}).to_string())
        .assert()
        .success();
    String::from_utf8_lossy(&out.get_output().stdout).into_owned()
}

#[derive(Clone)]
struct Inner {
    cwd: PathBuf,
    tag: &'static str,
    thread_override: Option<String>,
    accepted: Arc<AtomicUsize>,
    attempts: Arc<AtomicUsize>,
    list_calls: Arc<AtomicUsize>,
    fail_list: Arc<AtomicBool>,
    add_mode: Arc<AtomicUsize>,
    queue: Arc<Mutex<Vec<Value>>>,
    attempted: Arc<Mutex<Vec<Value>>>,
}

pub struct FakeQueue {
    pub socket: PathBuf,
    pub accepted: Arc<AtomicUsize>,
    pub attempts: Arc<AtomicUsize>,
    pub list_calls: Arc<AtomicUsize>,
    pub fail_list: Arc<AtomicBool>,
    pub add_mode: Arc<AtomicUsize>,
    pub queue: Arc<Mutex<Vec<Value>>>,
    pub attempted: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

async fn serve(listener: tokio::net::UnixListener, inner: Inner) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message as WsMessage};

    while let Ok((stream, _)) = listener.accept().await {
        let inner = inner.clone();
        tokio::spawn(async move {
            let Ok(mut socket) = accept_async(stream).await else {
                return;
            };
            while let Some(Ok(WsMessage::Text(line))) = socket.next().await {
                let call: Value = match serde_json::from_str(&line) {
                    Ok(value) => value,
                    Err(_) => return,
                };
                let id = call["id"].clone();
                let result = match call["method"].as_str() {
                    Some("initialize") => json!({}),
                    Some("initialized") => continue,
                    Some("thread/read") => {
                        let requested = call["params"]["threadId"].clone();
                        let thread = inner
                            .thread_override
                            .clone()
                            .map(Value::String)
                            .unwrap_or(requested);
                        json!({"thread":{"id":thread,"cwd":inner.cwd,"status":{"type":"active"}}})
                    }
                    Some("thread/queue/add") => {
                        inner.attempts.fetch_add(1, Ordering::SeqCst);
                        inner.attempted.lock().unwrap().push(call["params"].clone());
                        let mode = inner.add_mode.load(Ordering::SeqCst);
                        if mode == 2 {
                            return;
                        }
                        let count = inner.accepted.fetch_add(1, Ordering::SeqCst) + 1;
                        let mut item = call["params"].clone();
                        item["id"] = json!(format!("{}-submission-{count}", inner.tag));
                        item["input"][0]["text_elements"] = json!([]);
                        inner.queue.lock().unwrap().push(item.clone());
                        if mode == 1 {
                            return;
                        }
                        json!({"queuedSubmission":item})
                    }
                    Some("thread/queue/list") => {
                        inner.list_calls.fetch_add(1, Ordering::SeqCst);
                        if inner.fail_list.load(Ordering::SeqCst) {
                            let error = json!({
                                "id":id,
                                "error":{"code":-32000,"message":"fixture list unavailable"}
                            });
                            let _ = socket.send(WsMessage::text(error.to_string())).await;
                            continue;
                        }
                        let items = inner.queue.lock().unwrap().clone();
                        json!({"data":items})
                    }
                    Some("thread/queue/delete") => {
                        let key = &call["params"]["queuedSubmissionId"];
                        let mut items = inner.queue.lock().unwrap();
                        items.retain(|item| item["id"] != *key);
                        json!({"deleted":true})
                    }
                    _ => panic!("unexpected method: {}", call["method"]),
                };
                if socket
                    .send(WsMessage::text(
                        json!({"id":id,"result":result}).to_string(),
                    ))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
    }
}

impl FakeQueue {
    fn start(socket: PathBuf, cwd: PathBuf, tag: &'static str) -> Self {
        Self::start_with(socket, cwd, tag, None)
    }

    fn start_with(
        socket: PathBuf,
        cwd: PathBuf,
        tag: &'static str,
        thread_override: Option<String>,
    ) -> Self {
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind fake Codex socket");
        let accepted = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(AtomicUsize::new(0));
        let list_calls = Arc::new(AtomicUsize::new(0));
        let fail_list = Arc::new(AtomicBool::new(false));
        let add_mode = Arc::new(AtomicUsize::new(0));
        let queue = Arc::new(Mutex::new(Vec::new()));
        let attempted = Arc::new(Mutex::new(Vec::new()));
        let inner = Inner {
            cwd,
            tag,
            thread_override,
            accepted: accepted.clone(),
            attempts: attempts.clone(),
            list_calls: list_calls.clone(),
            fail_list: fail_list.clone(),
            add_mode: add_mode.clone(),
            queue: queue.clone(),
            attempted: attempted.clone(),
        };
        let task = tokio::spawn(serve(listener, inner));
        Self {
            socket,
            accepted,
            attempts,
            list_calls,
            fail_list,
            add_mode,
            queue,
            attempted,
            task,
        }
    }

    fn shutdown(self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn rewrite_activation_host(project: &Path, peer: &stateroot_core::peers::Peer, host: Value) {
    let mail = stateroot_core::peers::Mailbox::open(project).unwrap();
    let dir = mail
        .pending_dir(peer)
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for folder in ["activations", "activations/active"] {
        let folder = dir.join(folder);
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(mut value) = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .ok_or(())
            else {
                continue;
            };
            if value.get("peer").and_then(Value::as_str) != Some(peer.address.as_str()) {
                continue;
            }
            value["host"] = host.clone();
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        }
    }
    let legacy = dir.join("active-activation.json");
    if let Ok(mut value) = std::fs::read(&legacy)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .ok_or(())
    {
        if value.get("peer").and_then(Value::as_str) == Some(peer.address.as_str()) {
            value["host"] = host;
            std::fs::write(&legacy, serde_json::to_vec(&value).unwrap()).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_recovery_rejoins_exact_codex_session_across_hook_join_and_bind() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let cwd = project.path().canonicalize().unwrap();
    let socket = runtime.path().join("codex.sock");
    let old = FakeQueue::start(socket.clone(), cwd.clone(), "old");
    let receiver = join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    let sender = join(
        config.path(),
        user.path(),
        project.path(),
        "cursor",
        "sender",
    );
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &socket
    ));
    let mail = Mailbox::open(project.path()).unwrap();
    let receiver_peer = mail
        .session_peer("codex", "thread-receiver")
        .unwrap()
        .unwrap();
    let old_receiver = receiver_peer.clone();

    // A is accepted by the old native host but remains unpresented.
    let a = notify(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &sender,
        "A accepted before reconnect",
        &uuid::Uuid::now_v7().to_string(),
    );
    let a_thread = a["thread"].as_str().unwrap().to_owned();
    assert_eq!(a["delivery_state"], "accepted");
    assert!(a["native"].is_object());
    assert_eq!(old.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(old.accepted.load(Ordering::SeqCst), 1);
    let old_item = old.queue.lock().unwrap()[0].clone();
    let old_native_id = old_item["id"].as_str().unwrap().to_owned();
    old.shutdown();

    let new = FakeQueue::start(socket.clone(), cwd.clone(), "new");
    let wrong_project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), wrong_project.path());
    let wrong_cwd = wrong_project.path().canonicalize().unwrap();
    // Wrong project/session hooks cannot wake this project's exact session.
    hook_codex(
        config.path(),
        user.path(),
        wrong_project.path(),
        "thread-receiver",
        &wrong_cwd,
        &json!("unrelated project"),
        None,
    );
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-other",
        &cwd,
        &json!("other session"),
        None,
    );
    let unchanged = mail
        .delivery_by_thread(&old_receiver, &a_thread)
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.state, "accepted");
    assert_eq!(
        unchanged.native.as_ref().unwrap().native_id.as_deref(),
        Some(old_native_id.as_str())
    );
    assert!(!unchanged.presented);
    assert_eq!(new.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(new.accepted.load(Ordering::SeqCst), 0);

    // Hook rejoin of the exact native session recovers the old batch once.
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &json!("normal resumed prompt"),
        None,
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(new.accepted.load(Ordering::SeqCst), 1);
    let new_item = new.queue.lock().unwrap()[0].clone();
    assert_eq!(new_item["threadId"], "thread-receiver");
    assert_eq!(
        new_item["clientUserMessageId"],
        old_item["clientUserMessageId"]
    );
    assert_eq!(new_item["input"][0]["text"], old_item["input"][0]["text"]);
    let new_native_id = new_item["id"].as_str().unwrap().to_owned();
    let recovered = mail
        .delivery_by_thread(&old_receiver, &a_thread)
        .unwrap()
        .unwrap();
    assert_eq!(recovered.state, "accepted");
    assert_eq!(
        recovered.native.as_ref().unwrap().native_id.as_deref(),
        Some(new_native_id.as_str())
    );
    assert_eq!(mail.activation_pending(&old_receiver).unwrap().len(), 1);

    // Repeated hook rejoin against the same live host is coalesced.
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &json!("second normal prompt"),
        None,
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(new.queue.lock().unwrap().len(), 1);

    // Native presentation settles A; later rejoins cannot wake it again.
    let prompt_a = new_item["input"][0]["text"].clone();
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &prompt_a,
        None,
    );
    assert!(
        mail.delivery_by_thread(&old_receiver, &a_thread)
            .unwrap()
            .unwrap()
            .presented
    );
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &json!("after presentation"),
        None,
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);

    // C is accepted by the second host, then that host is replaced again.
    let c = notify(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &sender,
        "C accepted on second host",
        &uuid::Uuid::now_v7().to_string(),
    );
    let c_thread = c["thread"].as_str().unwrap().to_owned();
    assert_eq!(c["delivery_state"], "accepted");
    assert_eq!(new.accepted.load(Ordering::SeqCst), 2);
    let c_item = new.queue.lock().unwrap().last().unwrap().clone();
    new.shutdown();

    let third = FakeQueue::start(socket.clone(), cwd.clone(), "third");
    // Registration rejoin (peer join) recovers only the exact pending row.
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(third.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(third.accepted.load(Ordering::SeqCst), 1);
    let third_item = third.queue.lock().unwrap()[0].clone();
    assert_eq!(
        third_item["clientUserMessageId"],
        c_item["clientUserMessageId"]
    );
    assert_eq!(third_item["input"][0]["text"], c_item["input"][0]["text"]);
    assert_eq!(third_item["threadId"], "thread-receiver");
    let third_prompt = third_item["input"][0]["text"].as_str().unwrap().to_owned();
    assert!(third_prompt.contains(&c_thread));
    assert!(!third_prompt.contains(&a_thread));
    // Repeated registration rejoin coalesces.
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(third.attempts.load(Ordering::SeqCst), 1);
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &json!(third_prompt),
        None,
    );
    assert!(
        mail.delivery_by_thread(&old_receiver, &c_thread)
            .unwrap()
            .unwrap()
            .presented
    );

    // D is accepted by the third host; binding a distinct reconnected socket
    // validates the exact session/cwd and recovers the row once.
    let d = notify(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &sender,
        "D accepted before socket rebind",
        &uuid::Uuid::now_v7().to_string(),
    );
    let d_thread = d["thread"].as_str().unwrap().to_owned();
    assert_eq!(d["delivery_state"], "accepted");
    assert_eq!(third.accepted.load(Ordering::SeqCst), 2);
    let d_item = third.queue.lock().unwrap().last().unwrap().clone();
    third.shutdown();
    let next_socket = runtime.path().join("codex-rebound.sock");
    let fourth = FakeQueue::start(next_socket.clone(), cwd.clone(), "fourth");
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &next_socket
    ));
    assert_eq!(fourth.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(fourth.accepted.load(Ordering::SeqCst), 1);
    let fourth_item = fourth.queue.lock().unwrap()[0].clone();
    assert_eq!(
        fourth_item["clientUserMessageId"],
        d_item["clientUserMessageId"]
    );
    assert_eq!(fourth_item["input"][0]["text"], d_item["input"][0]["text"]);
    assert_eq!(fourth_item["threadId"], "thread-receiver");
    assert!(fourth_item["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains(&d_thread));
    // Rebinding the same socket is idempotent.
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &next_socket
    ));
    assert_eq!(fourth.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(fourth.queue.lock().unwrap().len(), 1);
    fourth.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_recovery_targets_only_the_exact_reconnected_session() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let cwd = project.path().canonicalize().unwrap();
    let socket = runtime.path().join("codex.sock");
    let old = FakeQueue::start(socket.clone(), cwd.clone(), "old");
    let worker = join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "worker-session",
    );
    let other = join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "other-session",
    );
    let sender = join(
        config.path(),
        user.path(),
        project.path(),
        "cursor",
        "sender",
    );
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &worker,
        &socket
    ));
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &other,
        &socket
    ));
    let mail = Mailbox::open(project.path()).unwrap();
    let worker_peer = mail
        .session_peer("codex", "worker-session")
        .unwrap()
        .unwrap();
    let other_peer = mail
        .session_peer("codex", "other-session")
        .unwrap()
        .unwrap();
    let w = notify(
        config.path(),
        user.path(),
        project.path(),
        &worker,
        &sender,
        "worker accepted before reconnect",
        &uuid::Uuid::now_v7().to_string(),
    );
    let w_thread = w["thread"].as_str().unwrap().to_owned();
    assert_eq!(w["delivery_state"], "accepted");
    let o = notify(
        config.path(),
        user.path(),
        project.path(),
        &other,
        &sender,
        "other accepted before reconnect",
        &uuid::Uuid::now_v7().to_string(),
    );
    let o_thread = o["thread"].as_str().unwrap().to_owned();
    assert_eq!(o["delivery_state"], "accepted");
    assert_eq!(old.accepted.load(Ordering::SeqCst), 2);
    let old_w = old
        .queue
        .lock()
        .unwrap()
        .iter()
        .find(|item| {
            item["input"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&w_thread)
        })
        .unwrap()
        .clone();
    let old_o = old
        .queue
        .lock()
        .unwrap()
        .iter()
        .find(|item| {
            item["input"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&o_thread)
        })
        .unwrap()
        .clone();
    old.shutdown();

    let new = FakeQueue::start(socket.clone(), cwd.clone(), "new");
    let launch = uuid::Uuid::now_v7().to_string();
    let worker_env = json!([launch, "codex", cwd]).to_string();
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "worker-session",
        &cwd,
        &json!("worker resumed"),
        Some(&worker_env),
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(new.accepted.load(Ordering::SeqCst), 1);
    let item = new.queue.lock().unwrap()[0].clone();
    assert_eq!(item["threadId"], "worker-session");
    assert_eq!(item["clientUserMessageId"], old_w["clientUserMessageId"]);
    assert_eq!(item["input"][0]["text"], old_w["input"][0]["text"]);
    assert!(item["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains(&w_thread));
    assert!(!item["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains(&o_thread));
    let link: Value = serde_json::from_slice(
        &std::fs::read(mail.worker_path(uuid::Uuid::parse_str(&launch).unwrap())).unwrap(),
    )
    .unwrap();
    assert_eq!(link.as_str(), Some(worker_peer.address.as_str()));
    let other_delivery = mail
        .delivery_by_thread(&other_peer, &o_thread)
        .unwrap()
        .unwrap();
    assert_eq!(other_delivery.state, "accepted");
    assert!(!other_delivery.presented);
    assert_eq!(
        other_delivery.native.as_ref().unwrap().native_id.as_deref(),
        Some(old_o["id"].as_str().unwrap())
    );
    // The unrelated peer recovered independently on its own session hook.
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "other-session",
        &cwd,
        &json!("other resumed"),
        None,
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 2);
    let items = new.queue.lock().unwrap().clone();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["threadId"], "other-session");
    assert!(items[1]["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains(&o_thread));
    new.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hook_recovery_rejects_wrong_fork_and_defers_to_live_receiver_claim() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let trunk = temp.path().join("trunk");
    let fork = temp.path().join("forked");
    init_project(config.path(), user.path(), &trunk);
    stateroot(config.path(), user.path(), &trunk)
        .args(["snap", "--reason", "recovery base"])
        .assert()
        .success();
    let base = stateroot_core::roots::latest_root(&trunk).unwrap().unwrap();
    stateroot(config.path(), user.path(), &trunk)
        .args(["fork", &base, "--name", "backend", "--worktree"])
        .arg(&fork)
        .assert()
        .success();
    let runtime = tempfile::tempdir().unwrap();
    let socket = runtime.path().join("codex.sock");
    let trunk_cwd = trunk.canonicalize().unwrap();
    let old = FakeQueue::start(socket.clone(), trunk_cwd.clone(), "old");
    let receiver = join(
        config.path(),
        user.path(),
        &trunk,
        "codex",
        "thread-receiver",
    );
    let sender = join(config.path(), user.path(), &trunk, "cursor", "sender");
    assert!(bind_codex(
        config.path(),
        user.path(),
        &trunk,
        &receiver,
        &socket
    ));
    let mail = Mailbox::open(&trunk).unwrap();
    let receiver_peer = mail
        .session_peer("codex", "thread-receiver")
        .unwrap()
        .unwrap();
    let sender_peer = mail.resolve_recipient(&sender).unwrap();
    let a = notify(
        config.path(),
        user.path(),
        &trunk,
        &receiver,
        &sender,
        "A accepted before fork test",
        &uuid::Uuid::now_v7().to_string(),
    );
    let a_thread = a["thread"].as_str().unwrap().to_owned();
    assert_eq!(a["delivery_state"], "accepted");
    let old_native = a["native"]["native_id"].as_str().unwrap().to_owned();
    old.shutdown();

    let new = FakeQueue::start(socket.clone(), trunk_cwd.clone(), "new");
    let fork_cwd = fork.canonicalize().unwrap();
    hook_codex(
        config.path(),
        user.path(),
        &fork,
        "thread-receiver",
        &fork_cwd,
        &json!("fork conversation"),
        None,
    );
    let fork_mail = Mailbox::open(&fork).unwrap();
    let fork_peer = fork_mail
        .session_peer("codex", "thread-receiver")
        .unwrap()
        .unwrap();
    assert_ne!(fork_peer.address, receiver_peer.address);
    assert_eq!(new.attempts.load(Ordering::SeqCst), 0);
    let unchanged = mail
        .delivery_by_thread(&receiver_peer, &a_thread)
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.state, "accepted");
    assert_eq!(
        unchanged.native.as_ref().unwrap().native_id.as_deref(),
        Some(old_native.as_str())
    );

    // Rejoin the exact trunk session and settle A before testing a live claim.
    hook_codex(
        config.path(),
        user.path(),
        &trunk,
        "thread-receiver",
        &trunk_cwd,
        &json!("trunk prompt"),
        None,
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    let prompt_a = new.queue.lock().unwrap()[0]["input"][0]["text"].clone();
    hook_codex(
        config.path(),
        user.path(),
        &trunk,
        "thread-receiver",
        &trunk_cwd,
        &prompt_a,
        None,
    );
    assert!(
        mail.delivery_by_thread(&receiver_peer, &a_thread)
            .unwrap()
            .unwrap()
            .presented
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);

    // A live receiver claim owns Q; recovery must not enqueue a duplicate wake.
    let q = mail
        .ask(
            &sender_peer,
            &receiver,
            "held by live receiver",
            uuid::Uuid::now_v7(),
        )
        .unwrap();
    let (_claim, claimed) = mail.offer(&receiver_peer, None).unwrap().unwrap();
    assert_eq!(claimed.thread, q.thread);
    join(
        config.path(),
        user.path(),
        &trunk,
        "codex",
        "thread-receiver",
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    let held = mail.delivery(&q).unwrap();
    assert_eq!(held.state, "queued");
    assert!(!held.presented);
    assert!(held.native.is_none());
    drop(_claim);
    // Once the claim releases, recovery proves the row eligible and wakes once.
    join(
        config.path(),
        user.path(),
        &trunk,
        "codex",
        "thread-receiver",
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 2);
    let accepted = mail.delivery(&q).unwrap();
    assert_eq!(accepted.state, "accepted");
    assert!(accepted.native.is_some());
    let prompt_q = new.queue.lock().unwrap()[1]["input"][0]["text"].clone();
    hook_codex(
        config.path(),
        user.path(),
        &trunk,
        "thread-receiver",
        &trunk_cwd,
        &prompt_q,
        None,
    );
    assert!(mail.delivery(&q).unwrap().presented);
    join(
        config.path(),
        user.path(),
        &trunk,
        "codex",
        "thread-receiver",
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 2);
    new.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ambiguous_legacy_host_evidence_never_replays_until_exact_host_is_proven() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let cwd = project.path().canonicalize().unwrap();
    let socket = runtime.path().join("codex.sock");
    let host = FakeQueue::start(socket.clone(), cwd.clone(), "host");
    let receiver = join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    let sender = join(
        config.path(),
        user.path(),
        project.path(),
        "cursor",
        "sender",
    );
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &socket
    ));
    let mail = Mailbox::open(project.path()).unwrap();
    let receiver_peer = mail
        .session_peer("codex", "thread-receiver")
        .unwrap()
        .unwrap();
    let activation_dir = mail
        .pending_dir(&receiver_peer)
        .unwrap()
        .parent()
        .unwrap()
        .join("activations/active");

    // Transport loss before acceptance leaves a requested/uncertain row.
    host.add_mode.store(2, Ordering::SeqCst);
    let u = notify(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &sender,
        "U ambiguous send",
        &uuid::Uuid::now_v7().to_string(),
    );
    let u_thread = u["thread"].as_str().unwrap().to_owned();
    assert_eq!(u["delivery_state"], "uncertain");
    assert_eq!(host.attempts.load(Ordering::SeqCst), 1);
    host.add_mode.store(0, Ordering::SeqCst);
    let attempts_after = host.attempted.lock().unwrap()[0].clone();
    let active_path = std::fs::read_dir(&activation_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .is_some_and(|value| value.get("host").and_then(Value::as_str).is_some())
        })
        .unwrap();
    let record: Value = serde_json::from_slice(&std::fs::read(&active_path).unwrap()).unwrap();
    let exact_host = record["host"].clone();

    // Ambiguous/legacy host evidence (null) may reconcile readback, but it
    // must not prove absence or replay the uncertain submission.
    rewrite_activation_host(project.path(), &receiver_peer, Value::Null);
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(host.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(host.accepted.load(Ordering::SeqCst), 0);
    let still_uncertain = mail
        .delivery_by_thread(&receiver_peer, &u_thread)
        .unwrap()
        .unwrap();
    assert_eq!(still_uncertain.state, "uncertain");
    assert!(!still_uncertain.presented);
    assert!(still_uncertain.native.is_none());
    assert_eq!(
        mail.activation_pending(&receiver_peer).unwrap()[0].state,
        "requested"
    );

    // Restoring exact same-host evidence proves absence via queue/list; the
    // one retry keeps its exact payload and native identity.
    rewrite_activation_host(project.path(), &receiver_peer, exact_host);
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(host.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(host.accepted.load(Ordering::SeqCst), 1);
    let queue = host.queue.lock().unwrap().clone();
    assert_eq!(queue.len(), 1);
    assert_eq!(
        queue[0]["clientUserMessageId"],
        attempts_after["clientUserMessageId"]
    );
    assert_eq!(
        queue[0]["input"][0]["text"],
        attempts_after["input"][0]["text"]
    );
    let accepted = mail
        .delivery_by_thread(&receiver_peer, &u_thread)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.state, "accepted");
    let prompt_u = queue[0]["input"][0]["text"].clone();
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &prompt_u,
        None,
    );
    assert!(
        mail.delivery_by_thread(&receiver_peer, &u_thread)
            .unwrap()
            .unwrap()
            .presented
    );

    // Accepted evidence with ambiguous legacy host is retained, never replay.
    let v_accepted = notify(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &sender,
        "V accepted legacy evidence",
        &uuid::Uuid::now_v7().to_string(),
    );
    let v_thread = v_accepted["thread"].as_str().unwrap().to_owned();
    assert_eq!(v_accepted["delivery_state"], "accepted");
    let v_native = v_accepted["native"]["native_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let attempts_before = host.attempts.load(Ordering::SeqCst);
    rewrite_activation_host(project.path(), &receiver_peer, Value::Null);
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    hook_codex(
        config.path(),
        user.path(),
        project.path(),
        "thread-receiver",
        &cwd,
        &json!("rejoin with legacy accepted evidence"),
        None,
    );
    assert_eq!(host.attempts.load(Ordering::SeqCst), attempts_before);
    let retained = mail
        .delivery_by_thread(&receiver_peer, &v_thread)
        .unwrap()
        .unwrap();
    assert_eq!(retained.state, "accepted");
    assert_eq!(
        retained.native.as_ref().unwrap().native_id.as_deref(),
        Some(v_native.as_str())
    );
    assert!(!retained.presented);
    host.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnected_batch_recovery_preserves_order_identity_and_work_grant() {
    use stateroot_core::peers::{DeliveryMode, Mailbox};

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let cwd = project.path().canonicalize().unwrap();
    let socket = runtime.path().join("codex.sock");
    let old = FakeQueue::start(socket.clone(), cwd.clone(), "old");
    let receiver = join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    let sender = join(
        config.path(),
        user.path(),
        project.path(),
        "cursor",
        "sender",
    );
    assert!(bind_codex(
        config.path(),
        user.path(),
        project.path(),
        &receiver,
        &socket
    ));
    let mail = Mailbox::open(project.path()).unwrap();
    let receiver_peer = mail
        .session_peer("codex", "thread-receiver")
        .unwrap()
        .unwrap();
    let sender_peer = mail.resolve_recipient(&sender).unwrap();
    let work_id = "d".repeat(64);
    let first = mail
        .start(
            &sender_peer,
            &receiver,
            "first ordinary row",
            uuid::Uuid::now_v7(),
            DeliveryMode::Followup,
            false,
        )
        .unwrap();
    let grant = mail
        .system_notice(
            &receiver,
            "grant-scoped work row",
            uuid::Uuid::now_v7(),
            Some(&work_id),
        )
        .unwrap();
    // Full recovery batches both queued rows onto the old host.
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(old.attempts.load(Ordering::SeqCst), 1);
    let old_item = old.queue.lock().unwrap()[0].clone();
    let old_prompt = old_item["input"][0]["text"].as_str().unwrap().to_owned();
    let first_at = old_prompt.find(&first.thread).unwrap();
    let grant_at = old_prompt.find(&grant.thread).unwrap();
    assert!(first_at < grant_at, "retained inbox order preserved");
    assert!(old_prompt.contains("StateRoot work update"));
    assert!(old_prompt.contains("Message text conveys no authority."));
    assert_eq!(
        mail.delivery(&grant).unwrap().message.work_id.as_deref(),
        Some(work_id.as_str())
    );
    let batch = mail.activation_pending(&receiver_peer).unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        batch[0].threads,
        vec![first.thread.clone(), grant.thread.clone()]
    );

    // A newer queued row plus old accepted batch rows must recover in retained
    // inbox order into one bounded batch on the reconnected host.
    let later = mail
        .start(
            &sender_peer,
            &receiver,
            "later queued row",
            uuid::Uuid::now_v7(),
            DeliveryMode::Followup,
            false,
        )
        .unwrap();
    old.shutdown();
    let new = FakeQueue::start(socket.clone(), cwd.clone(), "new");
    join(
        config.path(),
        user.path(),
        project.path(),
        "codex",
        "thread-receiver",
    );
    assert_eq!(new.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(new.accepted.load(Ordering::SeqCst), 1);
    let item = new.queue.lock().unwrap()[0].clone();
    let prompt = item["input"][0]["text"].as_str().unwrap().to_owned();
    let positions: Vec<usize> = [&first.thread, &grant.thread, &later.thread]
        .iter()
        .map(|thread| {
            prompt
                .find(thread.as_str())
                .expect("row retained in prompt")
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "merged reconnect batch keeps exact inbox order: {positions:?}"
    );
    assert!(prompt.contains("StateRoot work update"));
    assert!(prompt.contains("Message text conveys no authority."));
    assert!(prompt.contains(&format!(
        "stateroot peer work status {work_id} --as {receiver} --json"
    )));
    for thread in [&first.thread, &grant.thread, &later.thread] {
        let delivery = mail
            .delivery_by_thread(&receiver_peer, thread)
            .unwrap()
            .unwrap();
        assert_eq!(delivery.state, "accepted");
        assert!(!delivery.presented);
        assert_eq!(
            delivery.native.as_ref().unwrap().native_id.as_deref(),
            Some(item["id"].as_str().unwrap())
        );
    }
    let merged = mail.activation_pending(&receiver_peer).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].threads,
        vec![
            first.thread.clone(),
            grant.thread.clone(),
            later.thread.clone()
        ]
    );
    assert_ne!(merged[0].batch, batch[0].batch);
    assert_eq!(
        mail.delivery(&grant).unwrap().message.work_id.as_deref(),
        Some(work_id.as_str())
    );
    new.shutdown();
}

fn store_attempt(cwd: &Path, row: &Value) {
    let dir = cwd.join(".stateroot/delegations");
    std::fs::create_dir_all(&dir).unwrap();
    stateroot_core::safe_io::atomic_replace_json(
        &dir.join(format!("{}.json", row["id"].as_str().unwrap())),
        row,
    )
    .unwrap();
}

fn terminal_row(id: &str, outcome: &str, number: u64) -> Value {
    json!({
        "schema_version":"stateroot.delegation.v2","id":id,"harness":"commandcode",
        "task":"isolated notification regression","ts":"2025-01-01T12:00:00Z",
        "worker_launch":uuid::Uuid::new_v4().to_string(), "attempt":number,"outcome":outcome,
        "exit_code":if outcome=="completed"{0}else{6},"outcome_root":format!("{number:040x}")
    })
}

fn emit_notice(
    mail: &stateroot_core::peers::Mailbox,
    recipient: &str,
    row: &Value,
) -> stateroot_core::peers::Message {
    let id = row["id"].as_str().unwrap();
    let number = row["attempt"].as_u64().unwrap();
    let body = stateroot_core::peers::delegation::outcome_text(
        id,
        number,
        row["outcome"].as_str().unwrap(),
        row,
        row,
    );
    mail.outcome_notice(
        recipient,
        &body,
        uuid::Uuid::now_v7(),
        id,
        number,
        uuid::Uuid::parse_str(row["worker_launch"].as_str().unwrap()).unwrap(),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_retires_only_the_exact_native_failure_and_status_can_settle_success() {
    use stateroot_core::peers::Mailbox;
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let (cfg, home, cwd) = (config.path(), user.path(), project.path());
    init_project(cfg, home, cwd);
    let host = FakeQueue::start(
        runtime.path().join("queue.sock"),
        cwd.canonicalize().unwrap(),
        "notice",
    );
    let mail = Mailbox::open(cwd).unwrap();
    let parent = mail.join("codex", "parent-thread").unwrap();
    let peer = &parent.address;
    let other = mail.join("codex", "other-thread").unwrap();
    let mut first = terminal_row("build", "failed", 1);
    store_attempt(cwd, &first);
    let failure = emit_notice(&mail, peer, &first);
    assert!(bind_codex(cfg, home, cwd, peer, &host.socket));
    assert_eq!(host.accepted.load(Ordering::SeqCst), 1);
    let queued = host.queue.lock().unwrap()[0].clone();
    assert!(queued["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains("attempt 1"));
    // Preserve unrelated user input even with identical text.
    let mut user_input = queued.clone();
    user_input["id"] = json!("human");
    user_input["clientUserMessageId"] = json!("other");
    host.queue.lock().unwrap().push(user_input.clone());

    first["reserved_at"] = first["ts"].clone();
    let mut second = terminal_row("build", "completed", 2);
    second["retries"] = json!([first]);
    store_attempt(cwd, &second);
    let success = emit_notice(&mail, peer, &second);
    // Even after a worker crash the next rejoin performs the same recovery.
    join(cfg, home, cwd, "codex", "parent-thread");
    let delivered = mail.delivery(&failure).unwrap();
    assert_eq!(delivered.state, "superseded");
    assert!(!delivered.presented);
    assert_eq!(delivered.resolution.unwrap().superseded_by, Some(2));
    assert!(!mail.delivery(&success).unwrap().presented);
    assert_eq!(host.accepted.load(Ordering::SeqCst), 2);
    {
        let q = host.queue.lock().unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!(q[0], user_input);
        assert!(q[1]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("attempt 2"));
    }
    // Dashboard polling and another conversation's status view are not handling.
    json_run(cfg, home, cwd, &["delegate", "status", "build", "--json"]);
    json_run(cfg, home, cwd, &["delegate", "list", "--json"]);
    json_run(
        cfg,
        home,
        cwd,
        &[
            "delegate",
            "status",
            "build",
            "--as",
            &other.address,
            "--json",
        ],
    );
    assert_eq!(mail.inbox(&parent, 10).unwrap().len(), 1);
    assert_eq!(host.queue.lock().unwrap().len(), 2);
    let status = json_run(
        cfg,
        home,
        cwd,
        &["delegate", "status", "build", "--as", peer, "--json"],
    );
    assert_eq!(status["attempt"], 2);
    assert_eq!(mail.delivery(&success).unwrap().state, "reviewed");
    assert!(mail.inbox(&parent, 10).unwrap().is_empty());
    assert_eq!(*host.queue.lock().unwrap(), [user_input.clone()]);
    // A subsequent outcome on a different launch must still wake. Never
    // remove an edited prompt even if both submission identifiers survived.
    let third = terminal_row("other", "failed", 1);
    store_attempt(cwd, &third);
    let changed = emit_notice(&mail, peer, &third);
    join(cfg, home, cwd, "codex", "parent-thread");
    let edited = {
        let mut queue = host.queue.lock().unwrap();
        queue[1]["input"][0]["text"] = json!("my edit");
        queue[1].clone()
    };
    json_run(
        cfg,
        home,
        cwd,
        &["delegate", "list", "--as", peer, "--json"],
    );
    assert_eq!(mail.delivery(&changed).unwrap().state, "reviewed");
    join(cfg, home, cwd, "codex", "parent-thread");
    assert_eq!(*host.queue.lock().unwrap(), [user_input, edited]);
    assert_eq!(host.accepted.load(Ordering::SeqCst), 3);
    host.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_codex_user_input_repairs_a_missed_hook_without_replaying_the_notice() {
    use stateroot_core::peers::Mailbox;
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let (cfg, home, cwd) = (config.path(), user.path(), project.path());
    init_project(cfg, home, cwd);
    let host = FakeQueue::start(
        runtime.path().join("queue.sock"),
        cwd.canonicalize().unwrap(),
        "transcript",
    );
    let mail = Mailbox::open(cwd).unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let parent = mail.join("codex", &session).unwrap();
    let row = terminal_row("one", "completed", 1);
    store_attempt(cwd, &row);
    let msg = emit_notice(&mail, &parent.address, &row);
    assert!(bind_codex(cfg, home, cwd, &parent.address, &host.socket));
    let prompt = host.queue.lock().unwrap().remove(0)["input"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    let profile = home.join(".codex");
    let sessions = profile.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let transcript = sessions.join(format!("rollout-fixture-{session}.jsonl"));
    let db = rusqlite::Connection::open(profile.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT, archived INTEGER)")
        .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1,?2,0)",
        rusqlite::params![session, transcript.to_str().unwrap()],
    )
    .unwrap();
    drop(db);
    let rejoin = || {
        stateroot(cfg, home, cwd)
            .env("CODEX_HOME", &profile)
            .args(["peer", "join", "--harness", "codex", "--session", &session])
            .assert()
            .success();
    };
    let meta = json!({"type":"session_meta","payload":{"id":session,"cwd":cwd}});
    let event = json!({"timestamp":chrono::Utc::now().to_rfc3339(),"type":"event_msg","payload":{"type":"user_message","message":prompt}});
    let assistant = json!({"timestamp":event["timestamp"],"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"input_text","text":prompt}]}});
    let mut quoted = event.clone();
    quoted["payload"]["message"] = json!(format!("quoted: {prompt}"));
    let mut old = event.clone();
    old["timestamp"] = json!("2024-01-01T00:00:00Z");
    let mut moved = meta.clone();
    moved["payload"]["cwd"] = json!(runtime.path());
    for invalid in [
        format!("{meta}\n{assistant}\n{quoted}\n{old}\n"),
        format!("{moved}\n{event}\n"),
        format!("{meta}\n{event}"),
    ] {
        std::fs::write(&transcript, invalid).unwrap();
        rejoin();
        assert!(!mail.delivery(&msg).unwrap().presented);
    }
    std::fs::write(&transcript, format!("{meta}\n{event}\n")).unwrap();
    rejoin();
    rejoin();
    assert!(mail.delivery(&msg).unwrap().presented);
    assert!(mail.inbox(&parent, 1).unwrap().is_empty());
    assert_eq!(host.accepted.load(Ordering::SeqCst), 1);
    host.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_codex_submission_survives_until_all_members_settle() {
    use stateroot_core::peers::Mailbox;
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let (cfg, home, cwd) = (config.path(), user.path(), project.path());
    init_project(cfg, home, cwd);
    let host = FakeQueue::start(
        runtime.path().join("mixed.sock"),
        cwd.canonicalize().unwrap(),
        "mixed",
    );
    let mail = Mailbox::open(cwd).unwrap();
    let peer = mail.join("codex", "mixed-recipient").unwrap();
    let row = terminal_row("batch-one", "completed", 1);
    store_attempt(cwd, &row);
    let a = emit_notice(&mail, &peer.address, &row);
    let sender = mail.join("cursor", "ordinary").unwrap();
    let b = mail
        .ask(
            &sender,
            &peer.address,
            "still waiting for an answer",
            uuid::Uuid::now_v7(),
        )
        .unwrap();
    assert!(bind_codex(cfg, home, cwd, &peer.address, &host.socket));
    let original = host.queue.lock().unwrap().clone();
    assert_eq!(original.len(), 1);
    assert!(original[0]["input"][0]["text"]
        .as_str()
        .unwrap()
        .contains(&b.thread));
    json_run(
        cfg,
        home,
        cwd,
        &[
            "delegate",
            "status",
            "batch-one",
            "--as",
            &peer.address,
            "--json",
        ],
    );
    assert_eq!(mail.delivery(&a).unwrap().state, "reviewed");
    assert!(mail.delivery(&b).unwrap().pending());
    assert_eq!(*host.queue.lock().unwrap(), original);
    let brief = json_run(cfg, home, cwd, &["peer", "brief", &a.thread, "--json"]);
    assert_eq!(brief["items"][0]["requires_ack"], false);
    json_run(
        cfg,
        home,
        cwd,
        &[
            "peer",
            "reply",
            &b.thread,
            "reviewed",
            "--as",
            &peer.address,
            "--json",
        ],
    );
    assert!(host.queue.lock().unwrap().is_empty());
    assert!(mail.thread(&b.thread).unwrap().reply.is_some());
    assert_eq!(host.accepted.load(Ordering::SeqCst), 1);
    host.shutdown();
}
