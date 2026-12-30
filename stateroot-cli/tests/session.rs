//! `stateroot session` tests — canonical sync/list/show plus cross-harness
//! transfer, over hermetic homes and fixture session stores (pi via
//! `PI_CODING_AGENT_DIR`, dsh via `DSH_HOME`; zero real harness data).

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use assert_cmd::Command;
use support::{homes, init_project};

/// The shared contract plus the delegation-depth guard: a spawned test
/// command must never inherit an ambient nesting depth.
fn stateroot(config_home: &Path, user_home: &Path, cwd: &Path) -> Command {
    let mut cmd = support::stateroot(config_home, user_home, cwd);
    cmd.env_remove("STATEROOT_DELEGATION_DEPTH");
    cmd
}

fn write_lines(path: &Path, lines: &[String]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, format!("{}\n", lines.join("\n"))).expect("write");
}

#[test]
fn peers_route_one_exchange_across_forks_and_keep_pending_mail_on_eof() {
    use serde_json::{json, Value};

    let (config, user) = homes();
    let temp = tempfile::tempdir().expect("worktrees");
    let trunk = temp.path().join("trunk");
    let fork = temp.path().join("backend");
    init_project(config.path(), user.path(), &trunk);
    let run = |dir: &Path, args: &[&str], input: &str| {
        let output = stateroot(config.path(), user.path(), dir)
            .args(args)
            .write_stdin(input)
            .assert()
            .success();
        String::from_utf8(output.get_output().stdout.clone()).expect("stdout")
    };
    let parse = |s: &str| serde_json::from_str::<Value>(s).expect(s);
    run(&trunk, &["snap", "--reason", "base"], "");
    let base = stateroot_core::roots::latest_root(&trunk).unwrap().unwrap();
    stateroot(config.path(), user.path(), &trunk)
        .args(["fork", &base, "--name", "backend", "--worktree"])
        .arg(&fork)
        .assert()
        .success();

    let hook = |dir: &Path, harness: &str, event: &str, payload: Value| {
        run(
            dir,
            &["hook", event, "--harness", harness],
            &payload.to_string(),
        )
    };
    let cursor = json!({"conversation_id":"frontend", "workspace_roots":[trunk]});
    let codex = json!({"session_id":"backend", "cwd":fork});
    let frontend = hook(&trunk, "cursor", "sessionStart", cursor.clone());
    let backend = hook(&fork, "codex", "SessionStart", codex.clone());
    let people = parse(&run(&trunk, &["peer", "list", "--json"], ""));
    let from = people[0]["address"].as_str().unwrap();
    let to = people[1]["address"].as_str().unwrap();
    assert!(frontend.contains(from));
    assert!(backend.contains(to));
    assert_eq!(people[1]["fork"], "backend");

    let text = format!("What is the fallback? {}", "🍌".repeat(600));
    let request = [
        "peer",
        "ask",
        to,
        &text,
        "--as",
        from,
        "--request-id",
        "01890b00-0000-7000-8000-000000000000",
        "--json",
    ];
    let question = parse(&run(&trunk, &request, ""));
    assert_eq!(question, parse(&run(&trunk, &request, "")));
    assert_eq!(question["root"], base);
    let thread = question["thread"].as_str().unwrap();
    let show = || parse(&run(&trunk, &["peer", "show", thread, "--json"], ""));
    let offered = parse(&run(&fork, &["peer", "receive", "--as", to], ""));
    assert_eq!(offered["thread"], thread);
    assert_eq!(show()["status"], "queued");

    let child_payload = json!({"session_id":"backend", "cwd":fork, "agent_id":"child"});
    assert!(!hook(&fork, "codex", "PostToolUse", child_payload).contains(thread));
    let foreign = json!({"session_id":"backend", "cwd":temp.path()});
    assert!(!hook(&fork, "codex", "PostToolUse", foreign).contains(thread));
    let delivery = parse(&hook(&fork, "codex", "PostToolUse", codex.clone()));
    let notice = delivery["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(notice.contains("What is the fallback?") && notice.contains(thread));
    assert!(notice.contains("Full text") && !notice.contains(&text));
    assert!(!hook(&fork, "codex", "PostToolUse", codex).contains(thread));
    assert_eq!(show()["status"], "presented");
    assert_eq!(show()["question"]["message"]["text"], text);

    stateroot(config.path(), user.path(), &trunk)
        .args(["peer", "reply", thread, "Wrong fork", "--as", to])
        .assert()
        .failure();
    let answer = [
        "peer",
        "reply",
        thread,
        "Use the established default.",
        "--as",
        to,
        "--json",
    ];
    let reply = parse(&run(&fork, &answer, ""));
    assert_eq!(reply["to"], from);
    assert_eq!(reply, parse(&run(&fork, &answer, "")));
    let mut stop = cursor.clone();
    stop["status"] = json!("aborted");
    stop["loop_count"] = json!(0);
    assert!(hook(&trunk, "cursor", "stop", stop.clone())
        .trim()
        .is_empty());
    stop["status"] = json!("completed");
    let followup = parse(&hook(&trunk, "cursor", "stop", stop.clone()));
    let prompt = followup["followup_message"].as_str().unwrap();
    assert!(prompt.contains(from) && prompt.contains(&format!("stateroot peer show {thread}")));
    assert_eq!(show()["reply"]["presented"], false);
    stop["loop_count"] = json!(1);
    assert!(hook(&trunk, "cursor", "stop", stop).trim().is_empty());
    let delivery = parse(&hook(&trunk, "cursor", "postToolUse", cursor));
    assert!(delivery["additional_context"]
        .as_str()
        .unwrap()
        .contains("Use the established default."));
    assert_eq!(show()["status"], "answered");
    assert_eq!(show()["reply"]["presented"], true);
    assert!(run(&trunk, &["peer", "receive", "--as", from], "").is_empty());

    // Old senders still default to follow-up. Normal and urgent offers can
    // be held independently, including while the normal native queue is busy.
    let mailbox = stateroot_core::peers::Mailbox::open(&fork).unwrap();
    let receiver = mailbox.own(to, None).unwrap();
    let mut legacy = question.clone();
    legacy.as_object_mut().unwrap().remove("mode");
    legacy.as_object_mut().unwrap().remove("one_way");
    let legacy: stateroot_core::peers::Message = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.mode, stateroot_core::peers::DeliveryMode::Followup);
    assert!(!legacy.one_way);
    let plan = stateroot_core::plans::record(
        &fork,
        "Backend contract",
        "codex",
        None,
        "# Backend contract",
    )
    .unwrap();
    run(&fork, &["plan", "approve", &plan.id], "");
    stateroot_core::todo_federation::record_binding(&fork, "codex", "backend", &plan.id, "test")
        .unwrap();
    let from_trunk = stateroot_core::peers::Mailbox::open(&trunk).unwrap();
    assert_eq!(
        from_trunk
            .resolve_recipient(&format!("plan:{}", plan.id))
            .unwrap()
            .address,
        to
    );
    let notify = |mode, id| {
        parse(&run(
            &trunk,
            &[
                "peer",
                "notify",
                "fork:backend",
                "Contract updated",
                "--as",
                from,
                "--mode",
                mode,
                "--request-id",
                id,
                "--json",
            ],
            "",
        ))
    };
    let normal_id = "01890b00-0000-7000-8000-000000000001";
    let normal = notify("followup", normal_id);
    let urgent = notify("steer", "01890b00-0000-7000-8000-000000000002");
    let (claim, offered) = mailbox.offer(&receiver, None).unwrap().unwrap();
    assert_eq!(offered.thread, normal["thread"]);
    let urgent_id = urgent["thread"].as_str().unwrap();
    let receipt = json!({"thread":urgent_id,"mode":"steer","native_id":"checked-native-message"});
    let offered = parse(&run(
        &fork,
        &["peer", "receive", "--as", to, "--mode", "steer"],
        &receipt.to_string(),
    ));
    assert_eq!(offered["thread"], urgent_id);
    let evidence = parse(&run(&trunk, &["peer", "show", urgent_id, "--json"], ""));
    assert_eq!(evidence["question"]["state"], "presented");
    assert_eq!(evidence["question"]["native"]["effective_mode"], "steer");
    assert_eq!(
        evidence["question"]["native"]["native_id"],
        "checked-native-message"
    );
    stateroot(config.path(), user.path(), &fork)
        .args(["peer", "reply", urgent_id, "unsolicited reply", "--as", to])
        .assert()
        .failure();
    drop(claim);
    let normal_thread = normal["thread"].as_str().unwrap();
    let entering = json!({"thread":normal_thread,"mode":"followup","stage":"attempting"});
    let reader = ["peer", "receive", "--as", to, "--thread", normal_thread];
    let lines = run(&fork, &reader, &entering.to_string());
    assert_eq!(parse(lines.lines().last().unwrap())["stage"], "attempting");
    let inspect_normal = || parse(&run(&trunk, &["peer", "show", normal_thread, "--json"], ""));
    assert_eq!(inspect_normal()["question"]["state"], "uncertain");
    assert!(mailbox.offer(&receiver, None).unwrap().is_none());
    let settled = json!({"thread":normal_thread,"mode":"followup","native_id":"retained-message"});
    let prior = parse(&run(&fork, &reader, &settled.to_string()));
    assert_eq!(prior["uncertain"], true);
    assert_eq!(inspect_normal()["question"]["state"], "presented");
    // A previously resolved selector stays pinned even after becoming
    // ambiguous. New requests must resolve the ambiguity themselves.
    run(
        &fork,
        &[
            "peer",
            "join",
            "--harness",
            "pi",
            "--session",
            "additional-session",
        ],
        "",
    );
    assert_eq!(notify("followup", normal_id)["to"], to);
    stateroot(config.path(), user.path(), &trunk)
        .args(["peer", "ask", "fork:backend", "Ambiguous", "--as", from])
        .assert()
        .failure();

    let unrelated = temp.path().join("unrelated");
    init_project(config.path(), user.path(), &unrelated);
    assert_eq!(
        parse(&run(&unrelated, &["peer", "list", "--json"], "")),
        json!([])
    );
    assert_eq!(
        stateroot_core::roots::latest_root(&trunk)
            .unwrap()
            .as_deref(),
        Some(base.as_str())
    );
}

#[test]
fn peer_notify_crosses_only_the_explicit_project_to_an_exact_session() {
    use serde_json::Value;
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("requesting project");
    let target = temp.path().join("owning project");
    init_project(config.path(), user.path(), &source);
    init_project(config.path(), user.path(), &target);
    let source_mail = Mailbox::open(&source).unwrap();
    let target_mail = Mailbox::open(&target).unwrap();
    let native = uuid::Uuid::new_v4().to_string();
    let sender = source_mail.join("codex", &native).unwrap();
    let lead = target_mail.join("cursor", "project-lead").unwrap();
    let other = target_mail.join("cursor", "other-session").unwrap();
    let cli = |cwd: &Path| stateroot(config.path(), user.path(), cwd);
    let alias = target_mail.join("codex", &native).unwrap();
    assert_ne!(alias.address, sender.address);
    let listed = cli(&target)
        .env("CODEX_THREAD_ID", &native)
        .env_remove("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
        .args(["peer", "list", "--json"])
        .assert()
        .success();
    let peers: Vec<Value> = serde_json::from_slice(&listed.get_output().stdout).unwrap();
    assert_eq!(
        peers
            .iter()
            .filter(|p| p["is_self"] == true)
            .map(|p| p["address"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [alias.address.as_str()]
    );
    cli(&source)
        .args([
            "peer",
            "notify",
            &alias.address,
            "misdirected",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .assert()
        .failure()
        .stderr(predicates::str::contains("your own codex session"));
    assert!(target_mail.inbox(&alias, 10).unwrap().is_empty());
    let send = [
        "peer",
        "notify",
        &lead.address,
        "Please assess this request.",
        "--as",
        &sender.address,
    ];
    cli(&source).args(send).assert().failure();
    cli(&source)
        .args(send)
        .arg("--to-project")
        .arg(temp.path())
        .assert()
        .failure()
        .stderr(predicates::str::contains("destination is not registered"));
    cli(&source)
        .args([
            "peer",
            "notify",
            "trunk:cursor",
            "Ambiguous",
            "--as",
            &sender.address,
            "--to-project",
        ])
        .arg(&target)
        .assert()
        .failure()
        .stderr(predicates::str::contains("exact peer address"));
    cli(&source)
        .args(send)
        .arg("--to-project")
        .arg(&source)
        .assert()
        .failure()
        .stderr(predicates::str::contains("within the same project"));
    assert!(target_mail.inbox(&lead, 10).unwrap().is_empty());

    let notify = |text: &str| {
        let mut command = cli(&source);
        command
            .args([
                "peer",
                "notify",
                &lead.address,
                text,
                "--as",
                &sender.address,
                "--to-project",
            ])
            .arg(&target)
            .args([
                "--request-id",
                "01890b00-0000-7000-8000-000000000009",
                "--json",
            ]);
        command
    };
    let observe = || {
        let result = notify("Please assess this request.").assert().success();
        serde_json::from_slice::<Value>(&result.get_output().stdout).unwrap()
    };
    let sent = observe();
    assert_eq!(sent["delivery_state"], "queued");
    assert_eq!(sent["from_project"]["id"], source_mail.project_id());
    assert_eq!(sent["from_project"]["sender"]["address"], sender.address);
    let thread = sent["thread"].as_str().unwrap();
    assert_eq!(observe()["thread"], thread);
    notify("Different text").assert().failure();
    assert!(source_mail.inbox(&sender, 10).unwrap().is_empty());
    assert!(target_mail.inbox(&other, 10).unwrap().is_empty());
    let pending = target_mail.inbox(&lead, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].text, "Please assess this request.");
    assert!(pending[0].root.is_none() && pending[0].plan.is_none());

    let hook = serde_json::json!({"conversation_id":lead.session, "workspace_roots":[target]});
    cli(&target)
        .args(["hook", "postToolUse", "--harness", "cursor"])
        .write_stdin(hook.to_string())
        .assert()
        .success()
        .stdout(predicates::str::contains("requesting project"))
        .stdout(predicates::str::contains(thread));
    assert!(target_mail.delivery(&pending[0]).unwrap().presented);
    assert!(target_mail.thread(thread).unwrap().reply.is_none());
}

#[test]
fn peer_inbox_finds_only_the_exact_native_session_across_forks() {
    use serde_json::{json, Value};
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let temp = tempfile::tempdir().unwrap();
    let trunk = temp.path().join("trunk");
    let fork = temp.path().join("embed");
    init_project(config.path(), user.path(), &trunk);
    let cli = || stateroot(config.path(), user.path(), &trunk);
    cli().args(["snap", "--reason", "base"]).assert().success();
    let root = stateroot_core::roots::latest_root(&trunk).unwrap().unwrap();
    cli()
        .args(["fork", &root, "--name", "embed", "--worktree"])
        .arg(&fork)
        .assert()
        .success();

    let mail = Mailbox::open(&trunk).unwrap();
    let fork_mail = Mailbox::open(&fork).unwrap();
    let cursor = mail.join("cursor", "chat").unwrap();
    let fork_cursor = fork_mail.join("cursor", "chat").unwrap();
    let reviewer = mail.join("codex", "reviewer").unwrap();
    let other_cursor = mail.join("cursor", "other-chat").unwrap();
    let claude = mail.join("claude", "chat").unwrap();
    let inbox = |args: &[&str]| {
        let output = cli().args(["peer", "inbox"]).args(args).assert().success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    };
    let session = |extra: &[&str]| -> Value {
        let mut args = vec!["--actor", "cursor", "--session", "chat", "--json"];
        args.extend_from_slice(extra);
        serde_json::from_str(&inbox(&args)).unwrap()
    };
    for recipient in [&other_cursor, &claude] {
        mail.ask(
            &reviewer,
            &recipient.address,
            "Other chat's question",
            uuid::Uuid::new_v4(),
        )
        .unwrap();
    }
    assert_eq!(session(&[]), json!([]));
    assert!(inbox(&["--session", "chat", "--actor", "cursor"]).starts_with("No pending messages"));
    assert!(inbox(&["--as", &cursor.address]).starts_with("No pending messages"));
    assert_eq!(inbox(&["--as", &cursor.address, "--json"]).trim(), "[]");
    cli()
        .args(["peer", "inbox", "--session", "chat"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--actor"));
    cli()
        .args([
            "peer",
            "inbox",
            "--session",
            "chat",
            "--actor",
            "cursor",
            "--as",
            &cursor.address,
        ])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--as"));

    // The reply returns to the original sending checkout. Trunk has a newer question.
    let review = fork_mail
        .ask(
            &fork_cursor,
            &reviewer.address,
            "Please review",
            uuid::Uuid::new_v4(),
        )
        .unwrap();
    let reply = mail
        .reply(&reviewer, &review.thread, "Review complete")
        .unwrap();
    let question = mail
        .ask(
            &reviewer,
            &cursor.address,
            "Next milestone?",
            uuid::Uuid::new_v4(),
        )
        .unwrap();
    let pending = session(&[]);
    assert_eq!(pending.as_array().unwrap().len(), 2);
    assert_eq!(pending[0]["thread"], reply.thread);
    assert_eq!(pending[0]["kind"], "reply");
    assert_eq!(pending[0]["to"], fork_cursor.address);
    assert_eq!(pending[0]["fork"], "embed");
    assert_eq!(pending[1]["thread"], question.thread);
    assert_eq!(pending[1].get("fork"), Some(&Value::Null));
    assert_eq!(session(&["--limit", "1"]), json!([pending[0]]));
    assert_eq!(session(&["--limit", "0"]), json!([]));
    assert!(!mail.delivery(&reply).unwrap().presented);
    assert!(!mail.delivery(&question).unwrap().presented);
    for (address, reason) in [
        (&claude.address, "belongs to claude"),
        (&fork_cursor.address, "this checkout is trunk"),
    ] {
        cli()
            .args(["peer", "inbox", "--as", address, "--actor", "cursor"])
            .assert()
            .failure()
            .stderr(predicates::str::contains(reason));
    }
}

#[test]
fn queued_peer_receipts_describe_hook_delivery_for_cursor_and_claude() {
    use serde_json::Value;
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mail = Mailbox::open(project.path()).unwrap();
    let sender = mail.join("codex", "sender").unwrap();
    let cli = || stateroot(config.path(), user.path(), project.path());
    for (harness, label) in [("cursor", "Cursor Desktop"), ("claude", "Claude Code")] {
        let receiver = mail.join(harness, "receiver").unwrap();
        let output = cli()
            .args([
                "peer",
                "notify",
                &receiver.address,
                "Use the existing plan.",
                "--as",
                &sender.address,
                "--json",
            ])
            .assert()
            .success();
        let sent: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(sent["delivery_state"], "queued");
        assert_eq!(sent["presented"], false);
        assert!(sent["native"].is_null());
        assert!(sent["wake_detail"].as_str().unwrap().contains(label));

        let thread = sent["thread"].as_str().unwrap();
        let message = mail.thread(thread).unwrap().question.message;
        let previous = "Queued for the receiving session. No native wake was confirmed.";
        mail.record_wake_detail(&message, previous).unwrap();
        let output = cli()
            .args(["peer", "show", thread, "--json"])
            .assert()
            .success();
        let shown: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(shown["status"], "queued");
        assert_eq!(shown["question"]["message"]["to"], receiver.address);
        assert!(shown["question"]["wake_detail"]
            .as_str()
            .unwrap()
            .contains(label));
        assert_eq!(
            mail.thread(thread).unwrap().question.wake_detail.as_deref(),
            Some(previous)
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_wake_targets_the_bound_thread_once_and_leaves_presentation_pending() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::net::UnixListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let socket = runtime.path().join("codex.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let cwd = project.path().canonicalize().unwrap();
    let other = runtime.path().canonicalize().unwrap();
    let submissions = Arc::new(AtomicUsize::new(0));
    let total = submissions.clone();
    let queue = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let queued = queue.clone();
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = accept_async(socket).await.unwrap();
            while let Some(Ok(Message::Text(line))) = socket.next().await {
                let call: Value = serde_json::from_str(&line).unwrap();
                let id = &call["id"];
                let result = match call["method"].as_str() {
                    Some("initialize") => json!({}),
                    Some("initialized") => continue,
                    Some("thread/read") => {
                        let thread = &call["params"]["threadId"];
                        let path = if thread == "thread-other" {
                            &other
                        } else {
                            &cwd
                        };
                        json!({"thread":{"id":thread,"cwd":path,"status":{"type":"active"}}})
                    }
                    Some("thread/queue/add") => {
                        assert_eq!(call["params"]["threadId"], "thread-receiver");
                        if total.fetch_add(1, Ordering::Relaxed) == 0 {
                            socket
                                .send(Message::text(
                                    json!({"id":id,"error":{"code":-32601,"message":"unsupported"}})
                                        .to_string(),
                                ))
                                .await
                                .unwrap();
                            continue;
                        }
                        let mut item = call["params"].clone();
                        item["id"] = json!(format!("submission-{}", total.load(Ordering::SeqCst)));
                        item["input"][0]["text_elements"] = json!([]);
                        queued.lock().unwrap().push(item.clone());
                        if item["input"][0]["text"]
                            .as_str()
                            .unwrap()
                            .contains("ack during add")
                        {
                            // The receiver reads the durable inbox before the sender has
                            // received a native submission ID.
                            let mail = stateroot_core::peers::Mailbox::open(&cwd).unwrap();
                            let peer = mail
                                .session_peer("codex", "thread-receiver")
                                .unwrap()
                                .unwrap();
                            let thread = item["input"][0]["text"]
                                .as_str()
                                .unwrap()
                                .split_whitespace()
                                .nth(3)
                                .unwrap();
                            mail.acknowledge(&peer, thread).unwrap();
                        }
                        json!({"queuedSubmission":item})
                    }
                    Some("thread/queue/list") => {
                        assert_eq!(call["params"]["threadId"], "thread-receiver");
                        if call["params"]["cursor"].is_null() {
                            json!({"data":[{"id":"human","clientUserMessageId":"other"}],"nextCursor":"next"})
                        } else {
                            assert_eq!(call["params"]["cursor"], "next");
                            json!({"data":*queued.lock().unwrap()})
                        }
                    }
                    Some("thread/queue/delete") => {
                        assert_eq!(call["params"]["threadId"], "thread-receiver");
                        let mut items = queued.lock().unwrap();
                        let key = &call["params"]["queuedSubmissionId"];
                        let position = items.iter().position(|item| item["id"] == *key).unwrap();
                        items.remove(position);
                        json!({"deleted":true})
                    }
                    _ => panic!("unexpected method: {}", call["method"]),
                };
                socket
                    .send(Message::text(json!({"id":id,"result":result}).to_string()))
                    .await
                    .unwrap();
            }
        }
    });
    let command = || stateroot(config.path(), user.path(), project.path());
    let join = |harness, native| {
        let output = command()
            .args([
                "peer",
                "join",
                "--harness",
                harness,
                "--session",
                native,
                "--json",
            ])
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        value["peer"]["address"].as_str().unwrap().to_owned()
    };
    let other = join("codex", "thread-other");
    command()
        .args(["peer", "bind-codex", "--as", &other, "--socket"])
        .arg(&socket)
        .assert()
        .failure();
    let receiver = join("codex", "thread-receiver");
    command()
        .args(["peer", "bind-codex", "--as", &receiver, "--socket"])
        .arg(&socket)
        .assert()
        .success();
    let sender = join("cursor", "sender");
    let request = uuid::Uuid::new_v4().to_string();
    let send = || {
        command()
            .args([
                "peer",
                "ask",
                &receiver,
                "Continue",
                "--as",
                &sender,
                "--request-id",
                &request,
            ])
            .assert()
            .success()
    };
    send().stdout(predicates::str::contains(
        "does not expose the native follow-up queue",
    ));
    let output = send();
    let output = std::str::from_utf8(&output.get_output().stdout).unwrap();
    assert!(output.contains("Codex accepted a native follow-up"));
    let thread = output.split_whitespace().nth(2).unwrap();
    send();
    assert_eq!(submissions.load(Ordering::Relaxed), 2);
    command()
        .args(["peer", "show", thread, "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains(r#""status":"queued""#));
    // Reading alone is passive. Replying acknowledges the question and
    // withdraws its queued reminder, leaving an independent notice intact.
    let notify = |text: &str| {
        let out = command()
            .args(["peer", "notify", &receiver, text, "--as", &sender, "--json"])
            .assert()
            .success();
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap()
    };
    let notice = notify("Continue");
    assert_eq!(queue.lock().unwrap().len(), 2);
    command()
        .args(["peer", "reply", thread, "Done", "--as", &receiver])
        .assert()
        .success();
    {
        let items = queue.lock().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], notice["native"]["native_id"]);
    }
    let ack = |thread: &str| {
        command()
            .args(["peer", "ack", thread, "--as", &receiver])
            .assert()
            .success();
    };
    ack(notice["thread"].as_str().unwrap());
    ack(notice["thread"].as_str().unwrap());
    assert!(queue.lock().unwrap().is_empty());

    // Incoming replies use the same thread as the outgoing question,
    // but their native receipt belongs to the other leg.
    let ask = command()
        .args([
            "peer", "ask", &sender, "Status?", "--as", &receiver, "--json",
        ])
        .assert()
        .success();
    let question: Value = serde_json::from_slice(&ask.get_output().stdout).unwrap();
    let outgoing = question["thread"].as_str().unwrap();
    command()
        .args(["peer", "reply", outgoing, "Done", "--as", &sender])
        .assert()
        .success();
    assert_eq!(queue.lock().unwrap().len(), 1);
    ack(outgoing);
    assert!(queue.lock().unwrap().is_empty());

    notify("ack during add");
    assert!(queue.lock().unwrap().is_empty());
    let edited = notify("original");
    queue.lock().unwrap()[0]["input"][0]["text"] = json!("user revision");
    ack(edited["thread"].as_str().unwrap());
    assert_eq!(
        queue.lock().unwrap()[0]["input"][0]["text"],
        "user revision"
    );
    let foreign = notify("unrelated");
    queue.lock().unwrap()[1]["clientUserMessageId"] = json!("user-message");
    ack(foreign["thread"].as_str().unwrap());
    assert_eq!(queue.lock().unwrap().len(), 2);
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kimi_web_wake_uses_the_bound_profile_and_keeps_the_delivery_receipt_separate() {
    use serde_json::{json, Value};
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    let (config, user) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config.path(), user.path(), project.path());
    let server = MockServer::start().await;
    let port = server.address().port();
    let profile = tempfile::tempdir().expect("Kimi profile");
    let instances = profile.path().join("server/instances");
    std::fs::create_dir_all(&instances).unwrap();
    std::fs::write(profile.path().join("server.token"), "test-token").unwrap();
    std::fs::write(
        instances.join("fixture.json"),
        json!({
            "host":"127.0.0.1", "port":port, "heartbeat_at":chrono::Utc::now().timestamp_millis()
        })
        .to_string(),
    )
    .unwrap();

    let session = "session_web";
    let request = |args: &[&str]| {
        let output = stateroot(config.path(), user.path(), project.path())
            .env_remove("KIMI_CODE_HOME")
            .args(args)
            .assert()
            .success();
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap()
    };
    let kimi = request(&[
        "peer",
        "join",
        "--harness",
        "kimi",
        "--session",
        session,
        "--json",
    ]);
    let target = kimi["peer"]["address"].as_str().unwrap();
    let codex = request(&[
        "peer",
        "join",
        "--harness",
        "codex",
        "--session",
        "sender",
        "--json",
    ]);
    let sender = codex["peer"]["address"].as_str().unwrap();

    Mock::given(method("GET"))
        .and(path("/api/v1/meta"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code":0,"data":{"server_id":"web-1","dangerous_bypass_auth":false}
        })))
        .mount(&server)
        .await;
    let session_path = format!("/api/v1/sessions/{session}");
    Mock::given(method("GET"))
        .and(path(&session_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code":0,"data":{"id":session,"archived":false,"metadata":{"cwd":project.path()}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{session_path}/prompts")))
        .respond_with(|accepted: &wiremock::Request| {
            let submitted: Value = serde_json::from_slice(&accepted.body).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "code":0,"data":{"prompt_id":submitted["prompt_id"],"status":"running"}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    stateroot(config.path(), user.path(), project.path())
        .env("KIMI_CODE_HOME", profile.path())
        .args([
            "peer",
            "bind-kimi-web",
            "--as",
            target,
            "--port",
            &port.to_string(),
        ])
        .assert()
        .success();
    let send = [
        "peer",
        "ask",
        target,
        "Check the test",
        "--as",
        sender,
        "--request-id",
        "01890b00-0000-7000-8000-000000000000",
        "--json",
    ];
    let first = request(&send);
    assert_eq!(first, request(&send));
    let thread = first["thread"].as_str().unwrap();
    let state = request(&["peer", "show", thread, "--json"]);
    assert_eq!(state["status"], "queued");
    assert_eq!(state["question"]["presented"], false);
    let prompts = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path().ends_with("/prompts"))
        .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(state["question"]["state"], "accepted");
    assert_eq!(prompts.len(), 1);
    assert_eq!(
        prompts[0]["prompt_id"],
        state["question"]["native"]["native_id"]
    );
    let submit_hook = |prompt: Value| {
        stateroot(config.path(), user.path(), project.path())
            .args(["hook", "user_prompt_submit", "--harness", "kimi"])
            .write_stdin(
                json!({"session_id":session,"cwd":project.path(),"prompt":prompt}).to_string(),
            )
            .assert()
            .success();
    };
    let part = &prompts[0]["content"][0];
    submit_hook(json!([part, {"type":"text","text":"another message"}]));
    assert_eq!(
        request(&["peer", "show", thread, "--json"])["question"]["presented"],
        false
    );
    submit_hook(json!([part]));
    assert_eq!(
        request(&["peer", "show", thread, "--json"])["question"]["presented"],
        true
    );
}

/// A pi session fixture about `cwd`; returns the agent dir to point
/// `PI_CODING_AGENT_DIR` at.
fn pi_fixture(cwd: &str) -> tempfile::TempDir {
    let agent = tempfile::tempdir().expect("pi agent");
    // JSON-escape the cwd — Windows paths contain backslashes, which are
    // invalid raw JSON escapes and would silently void the fixture.
    let cwd_json = serde_json::to_string(cwd).expect("cwd json");
    let lines = vec![
        format!(r#"{{"type":"session","version":3,"id":"pi-sess-1","timestamp":"2026-08-20T10:00:00.000Z","cwd":{cwd_json}}}"#),
        r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-08-20T10:00:01.000Z","message":{"role":"user","content":"write the migration","timestamp":1784272801000}}"#.to_string(),
        r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-08-20T10:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"migrating now"}],"timestamp":1784272802000}}"#.to_string(),
        r#"{"type":"model_change","id":"mc1","parentId":"m2","timestamp":"2026-08-20T10:00:03.000Z","provider":"deepseek","modelId":"deepseek-v4-flash"}"#.to_string(),
    ];
    write_lines(
        &agent
            .path()
            .join("sessions/--tmp-demo--/2026-08-20T10-00-00_pi-sess-1.jsonl"),
        &lines,
    );
    agent
}

/// A dsh session fixture about `cwd`; returns the home to point `DSH_HOME` at.
fn dsh_fixture(cwd: &str) -> tempfile::TempDir {
    let dsh_home = tempfile::tempdir().expect("dsh home");
    let cwd_json = serde_json::to_string(cwd).expect("cwd json");
    let lines = vec![
        format!(r#"{{"type":"session","version":0,"id":"dsh-sess-1","createdAt":1784272800000,"cwd":{cwd_json},"delegationDepth":0}}"#),
        r#"{"type":"turn/start","seq":0,"time":1784272801000,"data":{"turn":1}}"#.to_string(),
        r#"{"type":"user/message","seq":1,"time":1784272801001,"data":{"id":"u1","role":"user","content":[{"type":"text","text":"migrate the schema"}],"source":{"kind":"user"}},"surfaceOp":"append"}"#.to_string(),
        r#"{"type":"step/start","seq":2,"time":1784272801002,"data":{"turn":1,"step":1}}"#.to_string(),
        r#"{"type":"assistant/message","seq":3,"time":1784272801003,"data":{"turn":1,"step":1,"message":{"id":"a1","role":"assistant","content":[{"type":"text","text":"schema migrated"}],"source":{"kind":"model","provider":"deepseek","model":"deepseek-v4-flash"}}},"surfaceOp":"append"}"#.to_string(),
        r#"{"type":"step/end","seq":4,"time":1784272801004,"data":{"turn":1,"step":1}}"#.to_string(),
        r#"{"type":"turn/end","seq":5,"time":1784272801005,"data":{"turn":1,"reason":{"kind":"completed"}}}"#.to_string(),
    ];
    write_lines(
        &dsh_home
            .path()
            .join("sessions/--tmp-demo--/dsh-sess-1/session.jsonl"),
        &lines,
    );
    dsh_home
}

#[test]
fn session_sync_list_show_flow() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    let dsh_home = dsh_fixture(&cwd);

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .env("DSH_HOME", dsh_home.path())
        .args(["session", "sync"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("session sync: 2 sessions canonicalized"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("dsh: 1") && stdout.contains("pi: 1"),
        "stdout: {stdout}"
    );

    let store = project.path().join(".stateroot/local/sessions");
    assert!(store.join("pi-pi-sess-1.jsonl").is_file(), "pi store file");
    assert!(
        store.join("dsh-dsh-sess-1.jsonl").is_file(),
        "dsh store file"
    );

    // Episodic lineage.
    let episodic =
        std::fs::read_to_string(project.path().join(".stateroot/memories/episodic.jsonl"))
            .expect("episodic");
    assert!(
        episodic.contains("session sync: 2 sessions canonicalized"),
        "{episodic}"
    );

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("pi-sess-1"), "list: {stdout}");
    assert!(stdout.contains("dsh-sess-1"), "list: {stdout}");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", "pi-sess-1"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("session pi-sess-1 (pi)"), "show: {stdout}");
    assert!(stdout.contains("write the migration"), "show: {stdout}");
    assert!(stdout.contains("model_change"), "show: {stdout}");

    // Harness filter on sync.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .args(["session", "sync", "--harness", "pi"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("1 sessions canonicalized (pi: 1)"),
        "stdout: {stdout}"
    );

    // Unknown id errors honestly.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", "nope"])
        .assert()
        .failure();
}

#[test]
fn codex_native_archive_dry_run_survives_removed_live_history_and_refuses_corruption() {
    use serde_json::{json, Value};
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config_home.path(), user_home.path(), project.path());
    let native = tempfile::tempdir().unwrap();
    let cwd = project.path().canonicalize().unwrap();
    let id = "01900000-0000-7000-8000-000000000011";
    let turn = "01900000-0000-7000-8000-000000000012";
    let source = native.path().join("sessions/rollout-native-test.jsonl");
    let mut records = vec![
        json!({"type":"session_meta","payload":{"id":id,"session_id":id,"cwd":cwd,"cli_version":"0.149.1","history_mode":"legacy","model_provider":"openai"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
        json!({"type":"turn_context","payload":{"turn_id":turn,"cwd":cwd,"model":"qualified-model"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"remember synthetic context"}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}}),
    ];
    write_lines(
        &source,
        &records.iter().map(ToString::to_string).collect::<Vec<_>>(),
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(["session", "sync", "--harness", "codex"])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let row: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|l| l.strip_prefix("native archive: "))
            .expect("archive listed"),
    )
    .unwrap();
    let archive = row["archive_id"].as_str().unwrap();
    let failed_turn = "01900000-0000-7000-8000-000000000014";
    let later_turn = "01900000-0000-7000-8000-000000000015";
    records
        .push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":failed_turn}}));
    write_lines(
        &source,
        &records.iter().map(ToString::to_string).collect::<Vec<_>>(),
    );
    let partial = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(["session", "sync", "--harness", "codex"])
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&partial.get_output().stdout)
        .contains("native boundaries retained locally: 1"));
    let stderr = String::from_utf8_lossy(&partial.get_output().stderr);
    assert!(
        stderr.contains("native capture partial") && stderr.contains("in-progress native turn"),
        "{stderr}"
    );
    records.extend([
        json!({"type":"turn_context","payload":{"turn_id":failed_turn,"cwd":cwd,"model":"qualified-model"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":failed_turn,"error":{"message":"native failure","codex_error_info":"other"}}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":later_turn}}),
        json!({"type":"turn_context","payload":{"turn_id":later_turn,"cwd":cwd,"model":"qualified-model"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":later_turn}}),
    ]);
    write_lines(
        &source,
        &records.iter().map(ToString::to_string).collect::<Vec<_>>(),
    );
    let advanced = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(["session", "sync", "--harness", "codex"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&advanced.get_output().stdout)
        .contains("native boundaries retained locally: 1"));
    assert!(
        !String::from_utf8_lossy(&advanced.get_output().stderr).contains("native capture partial")
    );
    let shown = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", id])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&shown.get_output().stdout).contains(later_turn));
    let legacy_turn = "01900000-0000-7000-8000-000000000016";
    records.extend([
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":legacy_turn}}),
        json!({"type":"turn_context","payload":{"turn_id":legacy_turn,"cwd":cwd,"model":"qualified-model"}}),
        json!({"type":"event_msg","payload":{"type":"error","message":"standalone error","codex_error_info":"other"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":legacy_turn}}),
    ]);
    write_lines(
        &source,
        &records.iter().map(ToString::to_string).collect::<Vec<_>>(),
    );
    let unavailable = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(["session", "sync", "--harness", "codex"])
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&unavailable.get_output().stdout)
        .contains("native boundaries retained locally: 1"));
    assert!(String::from_utf8_lossy(&unavailable.get_output().stderr)
        .contains("raw archive retained but exact native recovery is unavailable"));
    std::fs::remove_file(&source).unwrap();
    let operation = "01900000-0000-7000-8000-000000000013";
    let args = [
        "session",
        "transfer",
        id,
        "--to",
        "codex",
        "--archive",
        archive,
        "--operation-id",
        operation,
        "--dry-run",
    ];
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(args)
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("\"native_archive_verified\": true"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\"native_fork_created\": false"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\"native_continuation_observed\": false"),
        "{stdout}"
    );
    // Canonical purge has always retained native evidence. Explicit native
    // recovery uses the full identity even without a canonical projection.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "purge", id, "--yes"])
        .assert()
        .success();
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(args)
        .assert()
        .success();
    let sources = project
        .path()
        .join(".stateroot/local/sessions/native-codex/sources");
    let retained = std::fs::read_dir(sources)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(retained, "corrupt retained bytes").unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", native.path())
        .args(args)
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("native archive corrupt"));
}

#[test]
fn claude_native_archive_is_listed_and_survives_removed_live_history() {
    use serde_json::Value;
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().canonicalize().unwrap();
    let id = "01900000-0000-7000-8000-000000000021";
    let source = user_home
        .path()
        .join(format!(".claude/projects/test-slug/{id}.jsonl"));
    let cwd_json = serde_json::to_string(&cwd).unwrap();
    let lines = vec![
        format!(
            r#"{{"type":"user","uuid":"u1","sessionId":"{id}","cwd":{cwd_json},"version":"2.1.281","timestamp":"2026-11-19T00:00:00Z","message":{{"role":"user","content":"hello"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"{id}","cwd":{cwd_json},"version":"2.1.281","timestamp":"2026-11-19T00:00:01Z","message":{{"role":"assistant","content":[{{"type":"text","text":"done"}}]}}}}"#
        ),
    ];
    write_lines(&source, &lines);

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "sync", "--harness", "claude"])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let row: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("native archive: "))
            .expect("claude archive listed"),
    )
    .unwrap();
    assert_eq!(row["source_session_id"], id);
    let archive = row["archive_id"].as_str().unwrap().to_string();

    // The live session file is gone; the retained archive is the evidence and
    // still resolves from the local store.
    std::fs::remove_file(&source).unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("native archive (claude):") && stdout.contains(&archive),
        "{stdout}"
    );
}

#[test]
fn claude_native_restore_writes_only_into_the_target_home() {
    use serde_json::Value;
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config_home.path(), user_home.path(), project.path());
    let target_home = tempfile::tempdir().unwrap();
    let cwd = project.path().canonicalize().unwrap();
    let id = "01900000-0000-7000-8000-000000000031";
    let source = user_home
        .path()
        .join(format!(".claude/projects/test-slug/{id}.jsonl"));
    let cwd_json = serde_json::to_string(&cwd).unwrap();
    write_lines(
        &source,
        &[
            format!(
                r#"{{"type":"user","uuid":"u1","sessionId":"{id}","cwd":{cwd_json},"version":"2.1.281","timestamp":"2026-11-19T00:00:00Z","message":{{"role":"user","content":"hello"}}}}"#
            ),
            format!(
                r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"{id}","cwd":{cwd_json},"version":"2.1.281","timestamp":"2026-11-19T00:00:01Z","message":{{"role":"assistant","content":[{{"type":"text","text":"done"}}]}}}}"#
            ),
        ],
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "sync", "--harness", "claude"])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let row: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("native archive: "))
            .expect("archive listed"),
    )
    .unwrap();
    let archive = row["archive_id"].as_str().unwrap().to_string();
    let operation = "01900000-0000-7000-8000-000000000032";

    let run = || {
        stateroot(config_home.path(), user_home.path(), project.path())
            .args([
                "session",
                "restore",
                &archive,
                "--operation-id",
                operation,
                "--home",
                target_home.path().to_str().unwrap(),
            ])
            .assert()
            .success()
    };
    let out = run();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let mut stream = serde_json::Deserializer::from_str(&stdout).into_iter::<Value>();
    let parsed = stream.next().expect("receipt json").expect("valid receipt");
    let destination = parsed["destination_path"].as_str().unwrap().to_string();
    assert!(destination.starts_with(target_home.path().to_str().unwrap()));
    assert!(std::path::Path::new(&destination).is_file());
    assert!(stdout.contains("claude --resume"));

    // Idempotent: the same operation yields the same destination, and the
    // source home was never written to.
    let again = run();
    let again_stdout = String::from_utf8(again.get_output().stdout.clone()).unwrap();
    assert!(again_stdout.contains(&destination));
    assert_eq!(
        std::fs::read_dir(user_home.path().join(".claude/projects/test-slug"))
            .unwrap()
            .count(),
        1,
        "restore never writes into the source home"
    );
}

#[test]
fn session_transfer_to_pi_and_dsh_with_fidelity() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    let dsh_home = dsh_fixture(&cwd);
    let target_pi = tempfile::tempdir().expect("target pi agent");
    let target_dsh = tempfile::tempdir().expect("target dsh home");

    // Sync both fixtures into the canonical store.
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .env("DSH_HOME", dsh_home.path())
        .args(["session", "sync"])
        .assert()
        .success();

    // Dry-run writes nothing but prints the plan + fidelity.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", target_pi.path())
        .args([
            "session",
            "transfer",
            "pi-sess-1",
            "--to",
            "pi",
            "--dry-run",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("would transfer session pi-sess-1 → pi"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("native"), "fidelity: {stdout}");
    assert!(stdout.contains("would write:"), "stdout: {stdout}");
    assert!(
        !target_pi.path().join("sessions").exists(),
        "dry-run must not write"
    );

    // Real transfer to pi: a real session file lands in pi's store.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", target_pi.path())
        .args(["session", "transfer", "pi-sess-1", "--to", "pi"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("transferred session pi-sess-1 → pi"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("wrote:"), "stdout: {stdout}");
    assert!(stdout.contains("resume with: pi (in "), "stdout: {stdout}");
    let written = std::fs::read_dir(target_pi.path().join("sessions"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|d| d.path().is_dir())
        .flat_map(|d| std::fs::read_dir(d.path()).ok().into_iter().flatten())
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .expect("a pi session file was written");
    let body = std::fs::read_to_string(&written).expect("written pi session");
    assert!(body.contains(r#""version":3"#), "pi v3 header: {body}");
    assert!(body.contains("write the migration"), "content: {body}");

    // Transfer a dsh canonical session to dsh: exact store layout.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("DSH_HOME", target_dsh.path())
        .args(["session", "transfer", "dsh-sess-1", "--to", "dsh"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("transferred session dsh-sess-1 → dsh"),
        "stdout: {stdout}"
    );
    let mut session_files = Vec::new();
    fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, out);
                } else if path.file_name().is_some_and(|n| n == "session.jsonl") {
                    out.push(path);
                }
            }
        }
    }
    collect(&target_dsh.path().join("sessions"), &mut session_files);
    assert_eq!(session_files.len(), 1, "one dsh session.jsonl written");
    let body = std::fs::read_to_string(&session_files[0]).expect("dsh session");
    assert!(body.contains(r#""version":0"#), "dsh v0 header: {body}");
    assert!(body.contains(r#""delegationDepth":0"#), "header: {body}");
    assert!(body.contains("migrate the schema"), "content: {body}");

    // Episodic lineage for both transfers.
    let episodic =
        std::fs::read_to_string(project.path().join(".stateroot/memories/episodic.jsonl"))
            .expect("episodic");
    assert!(
        episodic.contains("session transfer: pi-sess-1 → pi"),
        "{episodic}"
    );
    assert!(
        episodic.contains("session transfer: dsh-sess-1 → dsh"),
        "{episodic}"
    );

    // Unknown target and unknown session error honestly.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "transfer", "pi-sess-1", "--to", "cursor"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("unknown transfer target 'cursor'"),
        "stderr: {stderr}"
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "transfer", "nope", "--to", "pi"])
        .assert()
        .failure();
}

#[test]
fn session_transfer_to_claude_writes_a_native_session_file() {
    use serde_json::Value;
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .args(["session", "sync"])
        .assert()
        .success();

    // Dry run prints the plan and writes nothing.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "session",
            "transfer",
            "pi-sess-1",
            "--to",
            "claude",
            "--dry-run",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("would transfer session pi-sess-1 → claude"),
        "stdout: {stdout}"
    );
    assert!(
        !user_home.path().join(".claude/projects").exists(),
        "dry-run must not write"
    );

    // Real transfer lands in the (test) home's Claude session store.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "transfer", "pi-sess-1", "--to", "claude"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("transferred session pi-sess-1 → claude"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("resume with: claude --resume "), "{stdout}");

    let written = std::fs::read_dir(user_home.path().join(".claude/projects"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|dir| std::fs::read_dir(dir.path()).ok().into_iter().flatten())
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .expect("a Claude session file was written");
    let body = std::fs::read_to_string(&written).expect("written claude session");
    assert!(body.contains("write the migration"), "content: {body}");
    let records: Vec<Value> = body
        .lines()
        .map(|line| serde_json::from_str(line).expect("record json"))
        .collect();
    let session_id = records[0]["sessionId"].as_str().expect("session id");
    assert!(body.contains(session_id));
    assert!(records.iter().all(|r| r["sessionId"] == session_id));
    assert_eq!(
        records[0]["parentUuid"],
        Value::Null,
        "first record starts the chain"
    );
    for pair in records.windows(2) {
        assert_eq!(pair[1]["parentUuid"], pair[0]["uuid"]);
    }
}

/// Claude/codex/kimi/openclaw file fixtures plus cursor/hermes sqlite stores,
/// all about `cwd`; returns nothing — everything lives under `user_home`.
fn seed_remaining_harnesses(user_home: &Path, cwd: &str) {
    let cwd_json = serde_json::to_string(cwd).expect("cwd json");

    // claude: ~/.claude/projects/<slug>/<session>.jsonl
    write_lines(
        &user_home.join(".claude/projects/-tmp-demo/cl-sess-1.jsonl"),
        &[
            format!(r#"{{"type":"user","uuid":"u1","parentUuid":null,"message":{{"role":"user","content":"claude task"}},"timestamp":"2026-07-10T09:00:01Z","cwd":{cwd_json},"sessionId":"cl-sess-1"}}"#),
            r#"{"type":"assistant","uuid":"u2","parentUuid":"u1","message":{"role":"assistant","content":[{"type":"text","text":"claude answer"}]},"timestamp":"2026-07-10T09:00:02Z"}"#.to_string(),
        ],
    );

    // codex: ~/.codex/sessions/yyyy/mm/dd/rollout-*.jsonl
    write_lines(
        &user_home.join(".codex/sessions/2026/08/01/rollout-codex-1.jsonl"),
        &[
            format!(r#"{{"type":"session_meta","payload":{{"id":"codex-1","cwd":{cwd_json},"timestamp":"2026-08-01T10:00:00Z"}}}}"#),
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"codex task"}]},"timestamp":"2026-08-01T10:00:01Z"}"#.to_string(),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"codex answer"}]},"timestamp":"2026-08-01T10:00:02Z"}"#.to_string(),
        ],
    );

    // kimi: wire.jsonl + session_index.jsonl for the cwd binding.
    write_lines(
        &user_home.join(".kimi-code/sessions/wd_demo/kimi-1/agents/main/wire.jsonl"),
        &[
            r#"{"type":"metadata","protocol_version":"1.0","created_at":1784310494250}"#.to_string(),
            r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"kimi task"}]},"time":1784310495000}"#.to_string(),
            r#"{"type":"context.append_message","message":{"role":"assistant","content":[{"type":"text","text":"kimi answer"}]},"time":1784310496000}"#.to_string(),
        ],
    );
    write_lines(
        &user_home.join(".kimi-code/session_index.jsonl"),
        &[format!(r#"{{"sessionId":"kimi-1","workDir":{cwd_json}}}"#)],
    );

    // openclaw: ~/.openclaw/agents/main/sessions/*.jsonl
    write_lines(
        &user_home.join(".openclaw/agents/main/sessions/oc-1.jsonl"),
        &[
            format!(r#"{{"type":"session","version":1,"id":"oc-1","timestamp":"2026-07-10T09:00:00Z","cwd":{cwd_json}}}"#),
            r#"{"type":"message","id":"m1","message":{"role":"user","content":[{"type":"text","text":"openclaw task"}]}}"#.to_string(),
            r#"{"type":"message","id":"m2","message":{"role":"assistant","content":[{"type":"text","text":"openclaw answer"}]}}"#.to_string(),
        ],
    );

    // cursor: state.vscdb (composerHeaders + cursorDiskKV bubbles).
    let cursor_dir = user_home.join(".config/Cursor/User/globalStorage");
    std::fs::create_dir_all(&cursor_dir).expect("cursor dir");
    let db = rusqlite::Connection::open(cursor_dir.join("state.vscdb")).expect("cursor db");
    db.execute_batch(
        "CREATE TABLE composerHeaders (composerId TEXT, value TEXT);
         CREATE TABLE cursorDiskKV (key TEXT, value TEXT);",
    )
    .expect("cursor schema");
    db.execute(
        "INSERT INTO composerHeaders (composerId, value) VALUES ('cur-1', ?1)",
        [serde_json::json!({"type":"head","composerId":"cur-1","createdAt":1781508855958i64,"workspaceIdentifier":{"uri":{"fsPath":cwd}}}).to_string()],
    )
    .expect("cursor head");
    for (id, bubble_type, text) in [("b-1", 1, "cursor task"), ("b-2", 2, "cursor answer")] {
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                format!("bubbleId:cur-1:{id}"),
                serde_json::json!({"_v":3,"type":bubble_type,"text":text,"createdAt":"2026-07-01T10:00:01Z"}).to_string(),
            ],
        )
        .expect("bubble");
    }
    drop(db);

    // hermes: ~/.hermes/state.db (sessions + messages).
    let hermes_dir = user_home.join(".hermes");
    std::fs::create_dir_all(&hermes_dir).expect("hermes dir");
    let db = rusqlite::Connection::open(hermes_dir.join("state.db")).expect("hermes db");
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT, git_repo_root TEXT, started_at REAL, ended_at REAL);
         CREATE TABLE messages (session_id TEXT, role TEXT, content TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL);",
    )
    .expect("hermes schema");
    db.execute(
        "INSERT INTO sessions (id, cwd, git_repo_root, started_at, ended_at) VALUES ('her-1', ?1, '', 1700000000, 1700000060)",
        [cwd],
    )
    .expect("hermes session");
    for (role, content, ts) in [
        ("user", "hermes task", 1700000001.0),
        ("assistant", "hermes answer", 1700000002.0),
    ] {
        db.execute(
            "INSERT INTO messages (session_id, role, content, tool_calls, tool_name, timestamp) VALUES ('her-1', ?1, ?2, '', '', ?3)",
            rusqlite::params![role, content, ts],
        )
        .expect("hermes message");
    }
    drop(db);
}

#[test]
fn session_sync_covers_every_harness() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    let dsh_home = dsh_fixture(&cwd);
    seed_remaining_harnesses(user_home.path(), &cwd);

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .env("DSH_HOME", dsh_home.path())
        .args(["session", "sync"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("session sync: 8 sessions canonicalized"),
        "stdout: {stdout}"
    );
    for harness in [
        "claude", "codex", "cursor", "dsh", "hermes", "kimi", "openclaw", "pi",
    ] {
        assert!(
            stdout.contains(&format!("{harness}: 1")),
            "{harness} missing: {stdout}"
        );
    }

    // One canonical file per harness session.
    let store = project.path().join(".stateroot/local/sessions");
    for file in [
        "claude-cl-sess-1.jsonl",
        "codex-codex-1.jsonl",
        "cursor-cur-1.jsonl",
        "dsh-dsh-sess-1.jsonl",
        "hermes-her-1.jsonl",
        "kimi-kimi-1.jsonl",
        "openclaw-oc-1.jsonl",
        "pi-pi-sess-1.jsonl",
    ] {
        assert!(store.join(file).is_file(), "missing {file}");
    }

    // list + show handle every harness.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    for id in [
        "cl-sess-1",
        "codex-1",
        "cur-1",
        "dsh-sess-1",
        "her-1",
        "kimi-1",
        "oc-1",
        "pi-sess-1",
    ] {
        assert!(stdout.contains(id), "{id} missing from list: {stdout}");
    }
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", "kimi-1"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("session kimi-1 (kimi)"), "show: {stdout}");
    assert!(stdout.contains("kimi task"), "show: {stdout}");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "show", "cur-1"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("cursor task"), "show: {stdout}");

    // Episodic lineage counts every harness.
    let episodic =
        std::fs::read_to_string(project.path().join(".stateroot/memories/episodic.jsonl"))
            .expect("episodic");
    assert!(
        episodic.contains("session sync: 8 sessions canonicalized"),
        "{episodic}"
    );
}

#[test]
fn session_purge_stops_sync_resurrection() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    let dsh_home = dsh_fixture(&cwd);

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .env("DSH_HOME", dsh_home.path())
        .args(["session", "sync"])
        .assert()
        .success();

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "purge", "pi-sess-1", "--yes"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("purged: 1") && stdout.contains("skipped_tombstoned: 0"),
        "purge: {stdout}"
    );
    assert!(
        stdout.contains("removed: canonical file + derived index")
            && stdout.contains("retained:")
            && stdout.contains("episodic"),
        "doctrine: {stdout}"
    );
    let store = project.path().join(".stateroot/local/sessions");
    assert!(!store.join("pi-pi-sess-1.jsonl").is_file());
    assert!(store.join("dsh-dsh-sess-1.jsonl").is_file());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .env("DSH_HOME", dsh_home.path())
        .args(["session", "sync"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("skipped_tombstoned: 1"),
        "no resurrection: {stdout}"
    );
    assert!(!store.join("pi-pi-sess-1.jsonl").is_file());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(!stdout.contains("pi-sess-1"), "list hides purged: {stdout}");
    assert!(
        stdout.contains("dsh-sess-1"),
        "other harness kept: {stdout}"
    );

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "purge", "dsh-sess-1"])
        .assert()
        .failure();
}

#[test]
fn session_sync_fail_closed_on_corrupt_tombstones() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let tomb_dir = project.path().join(".stateroot/local");
    std::fs::create_dir_all(&tomb_dir).expect("local dir");
    std::fs::write(tomb_dir.join("tombstones.json"), "{nope").expect("corrupt");
    let cwd = project.path().display().to_string();
    let pi_agent = pi_fixture(&cwd);
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PI_CODING_AGENT_DIR", pi_agent.path())
        .args(["session", "sync"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("tombstones unreadable"),
        "fail-closed: {stderr}"
    );
}

/// Use the rendered plugin and real local mailbox, substituting only the editor SDK.
#[test]
fn opencode_running_session_requires_matching_native_part() {
    use stateroot_core::harness_install::{plugins::render_ts_plugin, registry::quirk};
    use stateroot_core::peers::Mailbox;

    // The fixture needs Node's built-in TypeScript loader (22.6+).
    if !std::process::Command::new("node")
        .args(["--experimental-strip-types", "--version"])
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return;
    }
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mail = Mailbox::open(project.path()).unwrap();
    let peer = mail.join("opencode", "ses_fixture").unwrap();
    let notice = mail
        .delegation_notice(&peer.address, "One idle followup", uuid::Uuid::now_v7())
        .unwrap();
    let plugin = render_ts_plugin(quirk("opencode").unwrap());
    std::fs::write(project.path().join("plugin.mts"), plugin).unwrap();
    std::fs::write(
        project.path().join("exercise.mjs"),
        r#"
import assert from 'node:assert/strict'
import { existsSync, readdirSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'
import plugin from './plugin.mts'
const directory = process.cwd(), id = 'ses_fixture', calls = []
let info = {id, directory, parentID:'child'}
const client = {session:{
  get: async () => ({data: info}),
  promptAsync: async request => calls.push(request)
}}
const hooks = await plugin.server({directory,client})
const fire = (type,properties) => hooks.event({event:{type,properties}})
const idle = () => fire('session.idle',{sessionID:id})
const inbox = process.env.INBOX
const pending = () => readdirSync(inbox).some(file => file.endsWith('.json'))
const until = async check => {
  for (let n=0; n<200 && !check(); ++n) await sleep(50)
  assert.ok(check())
}
try {
  for (info of [{id,directory,parentID:'parent'}, {id,directory:'elsewhere'},
                {id:'different',directory}, {id,directory,time:{archived:1}}]) {
    await idle()
    assert.equal(existsSync(process.env.LEASE),false)
  }
  info = {id,directory}
  await idle()
  await until(() => calls.length > 0)
  assert.equal(calls.length,1)
  assert.equal(calls[0].path.id,id)
  const {messageID,parts} = calls[0].body
  assert.ok(parts[0].text.includes('One idle followup'))
  const output = {message:{id:messageID},parts:structuredClone(parts)}
  await hooks['chat.message']({sessionID:id,messageID},output)
  assert.deepEqual(output.parts,parts)
  const part = {sessionID:id,messageID,...parts[0]}
  const record = part => fire('message.part.updated',{part})
  await record({...part,sessionID:'foreign'})
  await record({...part,messageID:'other'})
  await record({...part,text:'unrelated'})
  assert.ok(pending())
  await record(part)
  await until(() => !pending())
  await until(() => existsSync(process.env.LEASE))
  await fire('session.deleted',{info})
  assert.ok(!existsSync(process.env.LEASE))
  await fire('server.instance.disposed')
  await idle()
  assert.ok(!existsSync(process.env.LEASE))
  assert.equal(calls.length,1)
} finally { await fire('server.instance.disposed') }
"#,
    )
    .unwrap();
    let inbox = mail.pending_dir(&peer).unwrap();
    let output = std::process::Command::new("node")
        .args(["--experimental-strip-types", "exercise.mjs"])
        .env("STATEROOT_BIN", env!("CARGO_BIN_EXE_stateroot"))
        .env("STATEROOT_HOME", config.path())
        .env("STATEROOT_TEST_HOME", user.path())
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env("INBOX", &inbox)
        .env("LEASE", inbox.with_file_name("receiver-live.json"))
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let delivery = mail.delivery(&notice).unwrap();
    assert!(delivery.presented);
    assert!(delivery
        .native
        .unwrap()
        .native_id
        .unwrap()
        .starts_with("msg_"));
}

#[test]
fn every_registered_harness_can_receive_one_addressed_notice() {
    use stateroot_core::{peers::Mailbox, skill_federation};

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mail = Mailbox::open(project.path()).unwrap();
    for entry in skill_federation::load_registry().unwrap().harnesses {
        let peer = mail.join(&entry.id, "addressed").unwrap();
        let other = mail.join(&entry.id, "other").unwrap();
        let msg = mail
            .delegation_notice(
                &peer.address,
                "Review the local fixture.",
                uuid::Uuid::now_v7(),
            )
            .unwrap();
        let receive = || {
            let mut command = stateroot(config.path(), user.path(), project.path());
            command.args([
                "peer",
                "receive",
                "--as",
                &peer.address,
                "--thread",
                &msg.thread,
            ]);
            command
        };
        let offer = receive().assert().success();
        let data: serde_json::Value = serde_json::from_slice(&offer.get_output().stdout).unwrap();
        assert_eq!(data["to"], peer.address);
        assert_eq!(data["thread"], msg.thread);
        assert!(!mail.delivery(&msg).unwrap().presented);
        assert!(mail.inbox(&other, 1).unwrap().is_empty());
        receive()
            .write_stdin(format!("{}\n", msg.thread))
            .assert()
            .success();
        assert!(mail.delivery(&msg).unwrap().presented);
        assert!(mail.inbox(&peer, 1).unwrap().is_empty());
    }
}

#[test]
fn claude_rewake_requires_exact_native_transcript_evidence() {
    use serde_json::{json, Value};
    use stateroot_core::peers::{DeliveryMode, Mailbox};
    use std::io::Write;
    use uuid::Uuid;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let session = Uuid::new_v4().to_string();
    let claude = user.path().join(".claude");
    let transcripts = claude.join("projects").join("fixture");
    std::fs::create_dir_all(transcripts.parent().unwrap()).unwrap();
    let transcript = transcripts.join(format!("{session}.jsonl"));
    // The editor first opens without a transcript. Claude creates it on the first turn.
    let invoke = |command_name: &str, event: &str, file: Option<&Path>| {
        let mut command = stateroot(config.path(), user.path(), project.path());
        command
            .env("CLAUDE_CONFIG_DIR", &claude)
            .args(["hook", command_name, "--harness", "claude-code"])
            .write_stdin(
                json!({"hook_event_name":event,"session_id":session,"cwd":project.path(),
                "transcript_path":transcript,"file_path":file})
                .to_string(),
            );
        command
    };
    let hook = |event: &str, file: Option<&Path>| invoke("claude_peer", event, file);
    let startup = || invoke("claude_peer_wait", "SessionStart", None);
    let output = hook("SessionStart", None).assert().success();
    startup()
        .env("STATEROOT_CLAUDE_ONESHOT", "1")
        .timeout(std::time::Duration::from_secs(8))
        .assert()
        .success();
    let response: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let signal = Path::new(
        response
            .pointer("/hookSpecificOutput/watchPaths/1")
            .unwrap()
            .as_str()
            .unwrap(),
    );
    let mail = Mailbox::open(project.path()).unwrap();
    let receiver = mail.session_peer("claude", &session).unwrap().unwrap();
    let sender = mail.join("cursor", "other").unwrap();
    let msg = mail
        .start(
            &sender,
            &receiver.address,
            "Review the current handoff.",
            Uuid::now_v7(),
            DeliveryMode::Followup,
            true,
        )
        .unwrap();
    // No wake from a sibling's signal. The exact receiver submits only once.
    hook("FileChanged", Some(&transcript)).assert().success();
    let issued = startup()
        .env("STATEROOT_CLAUDE_ONESHOT", "1")
        .assert()
        .code(2);
    let notice = std::str::from_utf8(&issued.get_output().stderr)
        .unwrap()
        .trim();
    assert!(notice.contains(&msg.thread));
    hook("FileChanged", Some(signal)).assert().success();
    assert_eq!(
        mail.thread(&msg.thread).unwrap().question.state,
        "uncertain"
    );

    assert!(!transcripts.exists());
    std::fs::create_dir_all(&transcripts).unwrap();
    let mut stream = std::fs::File::create(&transcript).unwrap();
    let native = Uuid::new_v4().to_string();
    let row = json!({"sessionId":session, "type":"user", "isSidechain":false,"promptSource":"system",
        "origin":{"kind":"task-notification","producer":"session-task"},"uuid":native,"cwd":project.path(),
        "message":{"role":"user","content":format!("<task-notification>\n<summary>Stop hook feedback</summary>\n</task-notification>\n<system-reminder>\nStop hook blocking error from command \"FileChanged\": {notice}\n\n</system-reminder>")}});
    for (key, value) in [
        ("type", json!("queue-operation")),
        ("sessionId", json!(Uuid::new_v4().to_string())),
        ("cwd", json!(user.path())),
        ("origin", Value::Null),
    ] {
        let mut foreign = row.clone();
        foreign[key] = value;
        writeln!(stream, "{foreign}").unwrap();
    }
    stream.flush().unwrap();
    hook("FileChanged", Some(signal)).assert().success();
    assert_eq!(
        mail.thread(&msg.thread).unwrap().question.state,
        "uncertain"
    );
    writeln!(stream, "{row}").unwrap();
    stream.flush().unwrap();
    hook("FileChanged", Some(signal)).assert().success();
    let delivery = mail.thread(&msg.thread).unwrap().question;
    assert!(delivery.presented);
    assert_eq!(
        delivery.native.unwrap().native_id.as_deref(),
        Some(native.as_str())
    );
    hook("FileChanged", Some(signal)).assert().success();
    let scope = |command: &str, old: &Path, new: &Path| {
        let mut cmd = stateroot(config.path(), user.path(), project.path());
        cmd.env("CLAUDE_CONFIG_DIR", &claude)
            .args(["hook", command, "--harness", "claude-code"])
            .write_stdin(
                json!({"hook_event_name":"CwdChanged","session_id":session,"old_cwd":old,
            "new_cwd":new,"cwd":new,"transcript_path":transcript})
                .to_string(),
            );
        cmd
    };
    let state_dir = signal.parent().unwrap();
    let generation = std::fs::read(state_dir.join("claude-watch.json")).unwrap();
    let subdir = project.path().join("src");
    std::fs::create_dir(&subdir).unwrap();
    scope("claude_peer", project.path(), &subdir)
        .assert()
        .success();
    assert_eq!(
        std::fs::read(state_dir.join("claude-watch.json")).unwrap(),
        generation
    );
    let other = tempfile::tempdir().unwrap();
    let fork = other.path().join("peer-fork");
    let mut cli = stateroot(config.path(), user.path(), project.path());
    cli.args(["snap", "--reason", "scope fixture"])
        .assert()
        .success();
    let base = stateroot_core::roots::latest_root(project.path())
        .unwrap()
        .unwrap();
    stateroot(config.path(), user.path(), project.path())
        .args(["fork", &base, "--name", "scope", "--worktree"])
        .arg(&fork)
        .assert()
        .success();
    std::thread::scope(|threads| {
        let waiter = threads.spawn(|| {
            hook("Stop", None)
                .timeout(std::time::Duration::from_secs(15))
                .assert()
                .success();
        });
        let lock = state_dir.join("claude-stop-waiter");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while stateroot_core::safe_io::ResourceMutationGuard::acquire(&lock)
            .unwrap()
            .is_some()
        {
            assert!(
                std::time::Instant::now() < until,
                "original Stop waiter failed to arm"
            );
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        // A simultaneous startup reader must yield to the already armed Stop reader.
        startup()
            .timeout(std::time::Duration::from_secs(6))
            .assert()
            .success();
        assert!(
            stateroot_core::safe_io::ResourceMutationGuard::acquire(&lock)
                .unwrap()
                .is_none()
        );
        scope("claude_peer", &subdir, &fork).assert().success();
        let stale = mail
            .start(
                &sender,
                &receiver.address,
                "Old checkout only",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                true,
            )
            .unwrap();
        waiter.join().unwrap();
        assert_eq!(mail.thread(&stale.thread).unwrap().question.state, "queued");
        let destination = Mailbox::open(&fork).unwrap();
        let new_peer = destination
            .session_peer("claude", &session)
            .unwrap()
            .unwrap();
        assert_ne!(new_peer.address, receiver.address);
        let new_sender = destination.join("cursor", "scope-source").unwrap();
        let own = destination
            .start(
                &new_sender,
                &new_peer.address,
                "New checkout only",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                true,
            )
            .unwrap();
        let delivered = scope("claude_peer_wait", &subdir, &fork).assert().code(2);
        assert!(String::from_utf8_lossy(&delivered.get_output().stderr).contains(&own.thread));
    });
    scope("claude_peer", &fork, project.path())
        .assert()
        .success();
    // Consume the still-queued original-checkout notice now that the same
    // native session actually returned to its original binding.
    hook("FileChanged", Some(signal)).assert().code(2);
    hook("SessionEnd", None).assert().success();
    let later = mail
        .start(
            &sender,
            &receiver.address,
            "After the session closes.",
            Uuid::now_v7(),
            DeliveryMode::Followup,
            true,
        )
        .unwrap();
    hook("FileChanged", Some(signal)).assert().success();
    assert_eq!(mail.thread(&later.thread).unwrap().question.state, "queued");
    hook("SessionStart", None).assert().success();
    hook("FileChanged", Some(signal)).assert().code(2);
}

#[cfg(unix)]
#[test]
fn independent_peer_binds_the_new_conversation_once_on_the_selected_fork() {
    use serde_json::Value;
    use std::os::unix::fs::PermissionsExt;
    let (config, user) = homes();
    let base = tempfile::tempdir().unwrap();
    let trunk = base.path().join("project");
    let fork = base.path().join("peer work");
    let bin = base.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    init_project(config.path(), user.path(), &trunk);
    let program = bin.join("command-code");
    // Use an actual receiving hook. The harness gets a fixed startup
    // instruction. Only the targeted inbox should carry the original text.
    std::fs::write(
        &program,
        r#"#!/bin/sh
set -eu
test -t 0 && exit 9
case "$*" in *private-opening*|*--print*|*-p\ *) exit 10;; esac
test "$1" = "--yolo"
test "$2" = "--trust"
echo started >> launches
# Another hook with the public request ID cannot claim the message.
STATEROOT_PEER_START="${STATEROOT_PEER_START%%:*}:wrong" "$TEST_CLI" peer join --harness commandcode --session other-chat > /dev/null
printf '{"session_id":"%s","hook_event_name":"SessionStart"}' "$SESSION" |
  "$TEST_CLI" hook session_start --harness commandcode > opening
"#,
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cmd = |dir: &Path| {
        let mut c = stateroot(config.path(), user.path(), dir);
        c.env(
            "PATH",
            std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                .unwrap(),
        )
        .env("TEST_CLI", assert_cmd::cargo::cargo_bin("stateroot"))
        .env("SESSION", "new-independent-chat")
        .env_remove("STATEROOT_PEER_START");
        c
    };
    let run = |dir: &Path, args: &[&str]| -> Value {
        let mut c = cmd(dir);
        let out = c.arg("peer").args(args).arg("--json").assert().success();
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    };
    cmd(&trunk)
        .args(["snap", "--reason", "base"])
        .assert()
        .success();
    let root = stateroot_core::roots::latest_root(&trunk).unwrap().unwrap();
    cmd(&trunk)
        .args(["fork", &root, "--name", "backend", "--worktree"])
        .arg(&fork)
        .assert()
        .success();
    let sender = run(
        &trunk,
        &["join", "--harness", "codex", "--session", "sender"],
    );
    let from = sender["peer"]["address"].as_str().unwrap();
    let previous = run(
        &fork,
        &["join", "--harness", "commandcode", "--session", "old-chat"],
    );
    let request = "8135e85a-18d5-4b61-8021-67dc51d2893d";
    let args = [
        "create",
        "--to",
        "commandcode",
        "--as",
        from,
        "--request-id",
        request,
        "--foreground",
        "--fork",
        "backend",
        "private-opening",
    ];
    let first = run(&trunk, &args);
    assert_eq!(first["state"], "exited");
    assert_eq!(first["peer"]["fork"], "backend");
    assert_eq!(first["peer"]["session"], "new-independent-chat");
    assert_ne!(first["peer"]["address"], previous["peer"]["address"]);
    assert_eq!(first["delivery_state"], "presented");
    let opening = std::fs::read_to_string(fork.join("opening")).unwrap();
    assert_eq!(opening.matches("private-opening").count(), 1);
    assert_eq!(run(&trunk, &args), first);
    assert_eq!(
        std::fs::read_to_string(fork.join("launches")).unwrap(),
        "started\n"
    );
    let thread = first["thread"].as_str().unwrap();
    let address = first["peer"]["address"].as_str().unwrap();
    run(&fork, &["reply", thread, "done", "--as", address]);
    assert_eq!(
        run(&trunk, &["status", request])["delivery_state"],
        "answered"
    );
    let mut changed = args;
    *changed.last_mut().unwrap() = "changed";
    cmd(&trunk).arg("peer").args(changed).assert().failure();
    let mut stale = args;
    stale[6] = "1faa217d-74f0-44ef-bbe6-86c8c9cdf93a";
    cmd(&trunk)
        .env("SESSION", "old-chat")
        .arg("peer")
        .args(stale)
        .assert()
        .failure();
    assert_eq!(run(&trunk, &["status", stale[6]])["state"], "failed");
    cmd(&trunk).arg("peer").args(stale).assert().failure();
    assert_eq!(
        std::fs::read_to_string(fork.join("launches")).unwrap(),
        "started\nstarted\n"
    );
    let inbox = run(
        &fork,
        &[
            "inbox",
            "--as",
            previous["peer"]["address"].as_str().unwrap(),
        ],
    );
    assert_eq!(inbox, serde_json::json!([]));
    assert!(!trunk.join("launches").exists());
}

#[cfg(unix)]
#[test]
fn closed_managed_peer_reopens_once_and_routes_its_original_inbox() {
    use serde_json::Value;
    use std::os::unix::fs::PermissionsExt;
    let (config, user) = homes();
    let base = tempfile::tempdir().unwrap();
    let project = base.path().join("NativeProject");
    let bin = base.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    init_project(config.path(), user.path(), &project);
    let alias = base.path().join("nativeproject");
    let caller = if alias.is_dir() { &alias } else { &project };
    let native_dir = stateroot_core::path_identity::native_launch_directory(&project);
    let session = "11111111-2222-4333-8444-555555555555";
    // Test native argv and real hook delivery without model calls or relying
    // on the availability of an actual terminal multiplexer on test runners.
    for (name, text) in [
        (
            "claude",
            r#"#!/bin/sh
set -eu
test "$1" = "--permission-mode"
test "$2" = "bypassPermissions"
shift 2
printf '%s\n' "$PWD" >> launch-cwds
test "$(pwd -P)" = "$PWD"
if [ -e opening ]; then
  test "$1" = "--resume"
  test "$2" = "$SESSION"
  echo resumed >> launches
  dest=reopened
else
  echo created > launches
  dest=opening
fi
printf '{"session_id":"%s","hook_event_name":"SessionStart"}' "$SESSION" |
  "$TEST_CLI" hook session_start --harness claude-code > "$dest"
"#,
        ),
        (
            "tmux",
            r#"#!/bin/sh
set -eu
while [ "$1" != "--" ]; do shift; done
shift
"$@" >/dev/null 2>&1
"#,
        ),
    ] {
        let p = bin.join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cmd = || {
        let mut c = stateroot(config.path(), user.path(), caller);
        c.env(
            "PATH",
            std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                .unwrap(),
        )
        .env("TEST_CLI", assert_cmd::cargo::cargo_bin("stateroot"))
        .env("SESSION", session)
        .env_remove("STATEROOT_PEER_START");
        c
    };
    let run = |args: &[&str]| -> Value {
        let out = cmd()
            .arg("peer")
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    };
    let sender = run(&["join", "--harness", "codex", "--session", "sender"]);
    let from = sender["peer"]["address"].as_str().unwrap();
    let older = run(&["join", "--harness", "claude", "--session", "old-chat"]);
    let first = run(&[
        "create",
        "--to",
        "claude",
        "--as",
        from,
        "--foreground",
        "first private opening",
    ]);
    assert_eq!(first["state"], "exited");
    assert_eq!(first["peer"]["session"], session);
    assert_eq!(first["checkout"], native_dir.to_str().unwrap());
    let to = first["peer"]["address"].as_str().unwrap();
    let args = [
        "ask",
        to,
        "private cold follow-up",
        "--as",
        from,
        "--request-id",
        "615e0cd6-8508-4aac-b375-7b7dbd8ec38c",
    ];
    let exchange = run(&args);
    assert_eq!(exchange["to"], to);
    assert_eq!(run(&args)["thread"], exchange["thread"]);
    let cold = std::fs::read_to_string(project.join("reopened")).unwrap();
    assert_eq!(cold.matches("private cold follow-up").count(), 1);
    assert_eq!(
        std::fs::read_to_string(project.join("launches")).unwrap(),
        "created\nresumed\n"
    );
    assert_eq!(
        run(&["inbox", "--as", older["peer"]["address"].as_str().unwrap()]),
        serde_json::json!([])
    );
    let thread = exchange["thread"].as_str().unwrap();
    assert_eq!(run(&["show", thread])["status"], "presented");
    run(&["reply", thread, "same native session answered", "--as", to]);
    assert_eq!(run(&["show", thread])["status"], "answered");
    // Queue a new addressed message without invoking CLI send-side wake,
    // which models a sender exiting right after its durable mailbox write.
    let mail = stateroot_core::peers::Mailbox::open(&project).unwrap();
    let sender = mail.resolve_recipient(from).unwrap();
    let pending = mail
        .ask(&sender, to, "background recovery", uuid::Uuid::now_v7())
        .unwrap();
    assert!(pending.reopen_on_delivery);
    let service_env =
        std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let mut service = std::process::Command::new(assert_cmd::cargo::cargo_bin("stateroot"))
        .current_dir(&project)
        .env("STATEROOT_HOME", config.path())
        .env("STATEROOT_TEST_HOME", user.path())
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env("PATH", service_env)
        .env("TEST_CLI", assert_cmd::cargo::cargo_bin("stateroot"))
        .env("SESSION", session)
        .env_remove("STATEROOT_PEER_START")
        .args(["service", "run"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let presented = loop {
        if mail
            .thread(&pending.thread)
            .is_ok_and(|t| t.question.presented)
        {
            break true;
        }
        if service.try_wait().unwrap().is_some() || std::time::Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    // Give the host a chance to record exit before stopping the fixture.
    let _ = service.kill();
    let _ = service.wait();
    assert!(
        presented,
        "background recovery never presented the new message"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("launches")).unwrap(),
        "created\nresumed\nresumed\n"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("launch-cwds")).unwrap(),
        format!("{}\n", native_dir.display()).repeat(3)
    );
}

#[cfg(unix)]
#[test]
fn codebuddy_editor_binds_new_session_and_checks_checkout_before_followup() {
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    let (config, home) = homes();
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    init_project(config.path(), home.path(), &project);
    let bin = temp.path().join("bin");
    let app = temp.path().join("resources/app");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("product.json"),
        json!({"applicationName":"buddycn","genieVersion":"5.0.0"}).to_string(),
    )
    .unwrap();
    let launcher = bin.join("buddycn");
    std::fs::write(&launcher,r#"#!/bin/sh
set -eu
case "$0" in
  */workbuddy-code) v2=yes ;;
  *) v2=no ;;
esac
test "$1" = --acp
i=0
while read -r request; do
  i=$((i+1))
  case "$request" in
    *initialize*)
      if [ "$v2" = yes ]; then
        case "$request" in *'"protocolVersion":2'*) ;; *) exit 3 ;; esac
        result='{"protocolVersion":2,"capabilities":{"session":{}}}'
      else
        result='{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"list":{}}}}'
      fi ;;
    *session/new*) result='{"sessionId":"worker"}' ;;
    *session/list*) result="$SESSION_LIST" ;;
    *session/resume*) test "$v2" = yes; result='{}' ;;
    *session/load*) test "$v2" = no; result='{}' ;;
    *session/prompt*) printf '%s\n' "$request" >> prompts
      if [ "$v2" = yes ]; then
        result='{"messageId":"inserted-1"}'
      else
        result='{"stopReason":"end_turn"}'
      fi ;;
    *) exit 2 ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$i" "$result"
done
"#).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |args: &[&str], cwd: &Path| -> Value {
        let result = stateroot(config.path(), home.path(), &project)
            .env(
                "PATH",
                std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                    .unwrap(),
            )
            .env(
                "SESSION_LIST",
                if cwd.as_os_str().is_empty() {
                    json!({"sessions":[{"sessionId":"worker","title":"Current conversation"}]})
                } else {
                    json!({"sessions":[{"sessionId":"worker","cwd":cwd}]})
                }
                .to_string(),
            )
            .arg("peer")
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    };
    let me = run(
        &["join", "--harness", "workbuddy", "--session", "desktop"],
        &project,
    );
    let sender = me["peer"]["address"].as_str().unwrap();
    let created = run(
        &[
            "create",
            "--to",
            "codebuddy",
            "--foreground",
            "--as",
            sender,
            "opening",
        ],
        &project,
    );
    assert_eq!(created["delivery_state"], "presented");
    let ask = ["ask", "trunk:codebuddy", "--as", sender, "followup"];
    assert_eq!(run(&ask, &project)["presented"], true);
    // WorkBuddy Code CN 5.1.1 reports sessionId and title but omits cwd.
    assert_eq!(run(&ask, Path::new(""))["presented"], false);
    let transcripts = home.path().join(".codebuddy/projects/fixture");
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(
        transcripts.join("worker.jsonl"),
        json!({"sessionId":"worker", "cwd":project}).to_string(),
    )
    .unwrap();
    assert_eq!(run(&ask, Path::new(""))["presented"], true);
    std::fs::rename(&launcher, bin.join("workbuddy-code")).unwrap();
    std::fs::write(
        app.join("product.json"),
        json!({"applicationName":"workbuddy-code","genieVersion":"5.0.0"}).to_string(),
    )
    .unwrap();
    assert_eq!(run(&ask, &project)["presented"], true);
    assert_eq!(run(&ask, temp.path())["presented"], false);
    let prompts = std::fs::read_to_string(project.join("prompts")).unwrap();
    assert_eq!(prompts.lines().count(), 4);
    assert!(prompts.contains("opening") && prompts.contains("followup"));
}

#[test]
fn broadcast_freezes_distinct_sessions_and_tracks_independent_replies() {
    use stateroot_core::peers::Mailbox;
    let (config, home) = homes();
    let base = tempfile::tempdir().unwrap();
    let project = base.path().join("project");
    let fork = base.path().join("fork");
    init_project(config.path(), home.path(), &project);
    let cli = || stateroot(config.path(), home.path(), &project);
    cli().args(["snap", "--reason", "base"]).assert().success();
    let root = stateroot_core::roots::latest_root(&project)
        .unwrap()
        .unwrap();
    cli()
        .args(["fork", &root, "--name", "ui", "--worktree"])
        .arg(&fork)
        .assert()
        .success();
    let mail = Mailbox::open(&project).unwrap();
    let side = Mailbox::open(&fork).unwrap();
    let sender = mail.join("codex", "lead").unwrap();
    let api = mail.join("gemini", "api").unwrap();
    let ui = side.join("cursor", "ui").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let send = |target: &str, text: &str| {
        cli()
            .args([
                "peer",
                "broadcast",
                text,
                "--to",
                &api.address,
                "--to",
                "trunk:gemini",
                "--to",
                target,
                "--ask",
                "--as",
                &sender.address,
                "--request-id",
                &id,
                "--json",
            ])
            .assert()
    };
    send("fork:missing", "ready?").failure();
    send(&sender.address, "ready?").failure();
    assert!(mail.inbox(&api, 5).unwrap().is_empty());
    let output = send("fork:ui", "ready?").success();
    let data: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(data["recipients"].as_array().unwrap().len(), 2);
    let first = mail.inbox(&api, 5).unwrap().pop().unwrap();
    mail.reply(&api, &first.thread, "yes").unwrap();
    let later = side.join("cursor", "late").unwrap();
    send("fork:ui", "ready?").success();
    send("fork:ui", "different").failure();
    assert!(side.inbox(&later, 5).unwrap().is_empty());
    assert_eq!(side.inbox(&ui, 5).unwrap().len(), 1);
    assert!(mail.inbox(&api, 5).unwrap().is_empty());
    let report = cli()
        .args([
            "peer",
            "broadcast-status",
            &id,
            "--as",
            &sender.address,
            "--json",
        ])
        .assert()
        .success();
    let state: serde_json::Value = serde_json::from_slice(&report.get_output().stdout).unwrap();
    let rows = state["recipients"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|r| r["address"] == api.address && r["status"] == "answered"));
    assert!(rows
        .iter()
        .any(|r| r["address"] == ui.address && r["status"] == "queued"));
    assert_eq!(mail.inbox(&sender, 5).unwrap().len(), 1);
}

#[test]
fn peer_brief_preserves_results_and_independent_receipts_across_restart() {
    use serde_json::Value;
    use stateroot_core::peers::{DeliveryMode, Mailbox};
    let (config, user) = homes();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    init_project(config.path(), user.path(), dir);
    let mail = Mailbox::open(dir).unwrap();
    let lead = mail.join("codex", "lead").unwrap();
    let worker = mail.join("cursor", "worker").unwrap();
    let other = mail.join("codex", "parallel-chat").unwrap();
    let run = |args: &[&str]| {
        let out = stateroot(config.path(), user.path(), dir)
            .arg("peer")
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap()
    };
    let launch = uuid::Uuid::now_v7().to_string();
    let request = uuid::Uuid::now_v7().to_string();
    let send = || {
        run(&[
            "ask",
            &worker.address,
            "report the result",
            "--as",
            &lead.address,
            "--request-id",
            &request,
            "--worker-launch",
            &launch,
            "--worker-attempt",
            "2",
            "--delegation",
            "worker-1",
        ])
    };
    let first = send();
    let thread = first["thread"].as_str().unwrap();
    let mut correction = None;
    for relation in ["followup", "correction", "duplicate", "retry"] {
        let sent = run(&[
            "notify",
            &worker.address,
            "inspect the same source",
            "--as",
            &lead.address,
            "--relates-to",
            thread,
            "--relation",
            relation,
        ]);
        if relation == "correction" {
            correction = Some(sent["thread"].as_str().unwrap().to_owned());
        }
    }
    let urgent = mail
        .start(
            &other,
            &worker.address,
            "unrelated urgent request",
            uuid::Uuid::now_v7(),
            DeliveryMode::Steer,
            false,
        )
        .unwrap();
    let reopened = Mailbox::open(dir).unwrap();
    reopened.reply(&worker, thread, "original result").unwrap();
    assert_eq!(send()["thread"], thread);
    let group = run(&["brief", thread, "--follow", "--as", &lead.address]);
    assert_eq!(group["exchange_count"], 5);
    assert_eq!(group["message_count"], 6);
    assert_eq!(group["truncated"], false);
    let items = group["items"].as_array().unwrap();
    assert!(items
        .iter()
        .all(|i| i["links"]["worker_launch"] == launch && i["links"]["worker_attempt"] == 2));
    assert!(items
        .iter()
        .any(|i| i["role"] == "reply" && i["delivery"]["message"]["text"] == "original result"));
    assert!(items.iter().all(|i| i["thread"] != urgent.thread));
    assert_eq!(
        run(&["brief", thread, "--follow", "--limit", "2"])["truncated"],
        true
    );
    assert_eq!(
        run(&["brief", &correction.unwrap(), "--follow"])["exchange_count"],
        5
    );
    assert_eq!(reopened.inbox(&worker, 10).unwrap().len(), 5);
    assert_eq!(reopened.inbox(&lead, 10).unwrap().len(), 1);
    assert!(reopened.reply(&other, thread, "foreign result").is_err());
    assert!(reopened.reply(&worker, thread, "replacement").is_err());
    stateroot(config.path(), user.path(), dir)
        .args(["peer", "brief", thread, "--as", &other.address])
        .assert()
        .failure();
    // Same text and different origins remain two independently addressable notices.
    let mut ids = Vec::new();
    for sender in [&worker, &other] {
        ids.push(
            reopened
                .start(
                    sender,
                    &lead.address,
                    "same announcement",
                    uuid::Uuid::now_v7(),
                    DeliveryMode::Followup,
                    true,
                )
                .unwrap()
                .thread,
        );
    }
    reopened.acknowledge(&lead, &ids[0]).unwrap();
    let briefing = run(&["brief", &ids[0], &ids[1]]);
    assert_eq!(briefing["message_count"], 2);
    assert_eq!(
        briefing["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["requires_ack"] == true)
            .count(),
        1
    );
    assert!(briefing["outstanding_decisions"]
        .as_array()
        .unwrap()
        .is_empty());
}
