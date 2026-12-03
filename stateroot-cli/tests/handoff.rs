//! Strict local handoff contract: temp fixtures only, using native readers.

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::io::Write as _;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{json, Value};

fn stateroot(config: &Path, home: &Path, cwd: &Path) -> Command {
    let mut command = support::stateroot(config, home, cwd);
    command.env_remove("HERMES_HOME");
    command
}

fn project() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let config = tempfile::tempdir().expect("config");
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    stateroot(config.path(), home.path(), project.path())
        .arg("init")
        .assert()
        .success();
    (config, home, project)
}

fn write_json(project: &Path, name: &str, value: &Value) -> String {
    let path = project.join(name);
    std::fs::write(&path, serde_json::to_vec(value).expect("json")).expect("input");
    path.to_string_lossy().into_owned()
}

fn current(project: &Path) -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(project.join(".stateroot/handoffs/current.json"))
            .expect("current handoff"),
    )
    .expect("handoff json")
}

fn history_count(project: &Path) -> usize {
    std::fs::read_dir(project.join(".stateroot/handoffs/history"))
        .expect("history")
        .count()
}

fn history_packets(project: &Path) -> Vec<Value> {
    std::fs::read_dir(project.join(".stateroot/handoffs/history"))
        .expect("history")
        .map(|entry| {
            let path = entry.expect("history entry").path();
            serde_json::from_slice(&std::fs::read(path).expect("history packet"))
                .expect("history json")
        })
        .collect()
}

fn write_rollout(home: &Path, name: &str, events: &[Value]) {
    let dir = home.join(".codex/sessions/2026/08/12");
    std::fs::create_dir_all(&dir).expect("sessions");
    let mut file = std::fs::File::create(dir.join(name)).expect("rollout");
    for event in events {
        writeln!(file, "{event}").expect("event");
    }
}

fn meta(id: &str, cwd: &Path, ts: &str) -> Value {
    json!({"timestamp":ts,"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":ts}})
}

#[test]
fn malformed_write_lock_can_be_inspected_and_repaired_before_another_handoff() {
    let (config, home, project) = project();
    let cli = || stateroot(config.path(), home.path(), project.path());
    let lock = project
        .path()
        .join(".stateroot/local/locks/handoff-write.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, b"").unwrap();
    let write = || {
        let mut command = cli();
        command.args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--task",
            "After lock recovery",
            "--no-plan",
        ]);
        command
    };
    write().assert().failure().stderr(predicates::str::contains(
        "stateroot handoff inspect --write-lock",
    ));

    let inspect = || {
        let output = cli()
            .args(["handoff", "inspect", "--write-lock"])
            .assert()
            .success();
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap()
    };
    let observed = inspect();
    let fingerprint = observed["fingerprint"]
        .as_str()
        .expect("observed lock fingerprint");
    assert_eq!(observed["state"], "malformed");
    cli().args(["handoff", "repair"]).assert().success();
    cli()
        .args(["handoff", "repair", "--write-lock", fingerprint])
        .assert()
        .failure();
    cli()
        .args(["handoff", "repair", "--writers-stopped"])
        .assert()
        .failure();
    cli()
        .args(["handoff", "inspect", "--write-lock", "--summary"])
        .assert()
        .failure();
    assert!(std::fs::read(&lock).unwrap().is_empty());

    // A different malformed record cannot be archived with the earlier fingerprint.
    std::fs::write(&lock, b"{broken").unwrap();
    cli()
        .args([
            "handoff",
            "repair",
            "--write-lock",
            fingerprint,
            "--writers-stopped",
        ])
        .assert()
        .failure();
    assert_eq!(std::fs::read(&lock).unwrap(), b"{broken");
    let observed = inspect();
    cli()
        .args([
            "handoff",
            "repair",
            "--write-lock",
            observed["fingerprint"].as_str().unwrap(),
            "--writers-stopped",
        ])
        .assert()
        .success();
    assert!(!lock.exists());
    write().assert().success();
    assert_eq!(current(project.path())["task"], "After lock recovery");
}

#[test]
fn handoff_numbers_are_shared_across_forks_and_routed_delivery() {
    let (config, home, project) = project();
    stateroot(config.path(), home.path(), project.path())
        .args(["snap", "--reason", "numbering baseline"])
        .assert()
        .success();
    let root = stateroot_core::roots::latest_root(project.path())
        .unwrap()
        .unwrap();
    let worktrees = tempfile::tempdir().unwrap();
    let left = worktrees.path().join("left");
    let right = worktrees.path().join("right");
    for (name, path) in [("left", &left), ("right", &right)] {
        stateroot(config.path(), home.path(), project.path())
            .args(["fork", &root, "--name", name, "--worktree"])
            .arg(path)
            .assert()
            .success();
    }
    let write = |cwd: &Path| {
        stateroot(config.path(), home.path(), cwd)
            .args([
                "handoff",
                "write",
                "--from",
                "codex",
                "--no-plan",
                "--task",
                "Numbering check",
            ])
            .assert()
            .success();
        current(cwd)["seq"].as_i64().unwrap()
    };
    let first = write(project.path());
    let returned = write(&left);
    assert_eq!(
        returned,
        first + 1,
        "a fork return must advance the shared sequence"
    );
    let left_packet = current(&left);
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "kimi",
            "--no-plan",
            "--task",
            "Routed numbering check",
            "--next",
            "Review this packet",
            "--worktree",
        ])
        .arg(&right)
        .assert()
        .success();
    assert_eq!(current(&right)["seq"].as_i64().unwrap(), returned + 1);
    assert_eq!(
        current(project.path())["seq"].as_i64().unwrap(),
        first,
        "routed delivery must not replace the sender's current packet"
    );
    assert_eq!(
        current(&left),
        left_packet,
        "existing packets stay immutable"
    );
    assert_eq!(write(&left), returned + 2);
    let mut concurrent = std::thread::scope(|scope| {
        let a = scope.spawn(|| write(&left));
        let b = scope.spawn(|| write(&right));
        [a.join().unwrap(), b.join().unwrap()]
    });
    concurrent.sort();
    assert_eq!(
        concurrent,
        [returned + 3, returned + 4],
        "simultaneous writers in different checkouts must reserve distinct numbers"
    );
}

#[test]
fn strict_input_accepts_every_content_field_and_cli_owns_envelope() {
    let (config, home, project) = project();
    let input = json!({
        "task":"Immediate boundary",
        "objective":"Durable goal from JSON",
        "current_phase":"verify",
        "implementation_status":"Implementation is ready for workspace checks",
        "context_summary":"The structured writer is complete and evidence-backed checks remain.",
        "decisions":["Keep envelope ownership local"],
        "changed_files":["src/a.rs"],
        "tests_run":["cargo test -p stateroot-cli"],
        "failures":[],
        "bugs_found":["Known rendering bug"],
        "blockers":["Waiting for fixture"],
        "open_questions":["Whether to add another harness"],
        "next_actions":["Run workspace checks"],
        "warnings":["Observed only"],
        "relevant_memories":["memory-1"],
        "relevant_skills":["skill-1"],
        "artifacts":["artifact-1"],
        "traces":["trace-1"]
    });
    let path = write_json(project.path(), "all-content.json", &input);
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "claude",
            "--input",
            &path,
            "--objective",
            "CLI objective wins",
        ])
        .assert()
        .success();

    let packet = current(project.path());
    assert_eq!(packet["objective"], "CLI objective wins");
    assert_eq!(packet["task"], input["task"]);
    for key in [
        "current_phase",
        "implementation_status",
        "context_summary",
        "decisions",
        "changed_files",
        "tests_run",
        "failures",
        "bugs_found",
        "blockers",
        "open_questions",
        "next_actions",
        "relevant_memories",
        "relevant_skills",
        "artifacts",
        "traces",
    ] {
        assert_eq!(packet[key], input[key], "field {key}");
    }
    assert!(packet["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .any(|v| v == "Observed only"));
    assert_eq!(packet["schema_version"], "stateroot.handoff.v1");
    assert_eq!(packet["project_id"], current(project.path())["project_id"]);
    assert_eq!(packet["seq"], 1);
    assert_eq!(packet["last_harness"], "codex");
    assert_eq!(packet["recommended_next_harness"], "claude");
    assert_eq!(packet["created_by_harness"], "codex");
    assert!(packet.get("created_at").is_some() && packet.get("written_at").is_some());

    for (name, extra) in [
        ("unknown", json!({"surprise":true})),
        ("envelope", json!({"schema_version":"evil"})),
        ("provenance", json!({"created_by_harness":"claude"})),
    ] {
        let mut bad = input.clone();
        bad.as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("extra").clone());
        let bad_path = write_json(project.path(), &format!("{name}.json"), &bad);
        stateroot(config.path(), home.path(), project.path())
            .args([
                "handoff", "write", "--from", "codex", "--to", "codex", "--input", &bad_path,
            ])
            .assert()
            .failure();
    }
}

#[test]
fn successive_handoffs_advance_current_and_preserve_distinct_history() {
    let (config, home, project) = project();
    for (name, task) in [("first.json", "first task"), ("second.json", "second task")] {
        let input = write_json(
            project.path(),
            name,
            &json!({
                "objective":"durable goal",
                "task":task,
                "context_summary":format!("Verified context for {task}."),
                "failures":[]
            }),
        );
        stateroot(config.path(), home.path(), project.path())
            .args([
                "handoff", "write", "--from", "codex", "--to", "codex", "--input", &input,
            ])
            .assert()
            .success();
    }

    let packet = current(project.path());
    assert_eq!(packet["seq"], 2);
    assert_eq!(packet["task"], "second task");

    let mut history = history_packets(project.path());
    history.sort_by_key(|packet| packet["seq"].as_i64().expect("history seq"));
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["seq"], 1);
    assert_eq!(history[0]["task"], "first task");
    assert_eq!(history[1]["seq"], 2);
    assert_eq!(history[1]["task"], "second task");
    assert_ne!(history[0], history[1]);
}

#[test]
fn merged_history_requires_exact_identity_and_marks_only_the_current_packet() {
    use sha2::Digest as _;

    let (config, home, project) = project();
    for task in ["original historical task", "unique newer task"] {
        stateroot(config.path(), home.path(), project.path())
            .args([
                "handoff",
                "write",
                "--from",
                "codex",
                "--no-plan",
                "--objective",
                task,
                "--task",
                task,
                "--context-summary",
                "Historical fixture evidence retained for identity checks.",
            ])
            .assert()
            .success();
    }
    let original = history_packets(project.path())
        .into_iter()
        .find(|packet| packet["seq"] == 1)
        .expect("original packet");
    let original_id = format!(
        "{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&original).unwrap())
    );
    let mut fork = original.clone();
    fork["objective"] = json!("different fork task");
    fork["task"] = json!("different fork task");
    fork["fork_id"] = json!("sibling-fork");
    fork["created_at"] = json!("2099-01-01T00:00:00Z");
    let fork_id = format!(
        "{:x}",
        sha2::Sha256::digest(serde_json::to_vec(&fork).unwrap())
    );
    write_json(
        project.path(),
        ".stateroot/handoffs/history/2099-fork.json",
        &fork,
    );
    write_json(
        project.path(),
        ".stateroot/handoffs/history/2098-identical-copy.json",
        &original,
    );
    let mut restored_current = original.clone();
    restored_current["accepted_by"] = json!(["kimi"]);
    restored_current["acceptances"] = json!([{"by":"kimi","body_sha256":original_id}]);
    restored_current["last_activity"] = json!({"at":"later checkpoint"});
    write_json(
        project.path(),
        ".stateroot/handoffs/current.json",
        &restored_current,
    );
    let history_dir = project.path().join(".stateroot/handoffs/history");
    let history_before: std::collections::BTreeMap<_, _> = std::fs::read_dir(&history_dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    let current_before =
        std::fs::read(project.path().join(".stateroot/handoffs/current.json")).unwrap();

    let list = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert_eq!(list.matches("← current").count(), 1, "{list}");
    let first = list.lines().nth(1).unwrap();
    assert!(
        first.contains(&original_id) && first.contains("← current"),
        "{list}"
    );
    assert_eq!(
        list.lines()
            .filter(|line| line.split_whitespace().next() == Some("1"))
            .count(),
        2
    );
    assert!(list.contains(&fork_id));

    let ambiguous = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show", "1"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(
        ambiguous.stdout.is_empty(),
        "must not render a guessed packet"
    );
    let error = String::from_utf8(ambiguous.stderr).unwrap();
    assert!(error.contains("ambiguous (2 distinct packets)"), "{error}");
    assert!(error.contains(&original_id) && error.contains(&fork_id));
    assert!(error.contains("fork=sibling-fork"));
    for (id, expected, other) in [
        (
            &original_id,
            "original historical task",
            "different fork task",
        ),
        (&fork_id, "different fork task", "original historical task"),
    ] {
        let output = stateroot(config.path(), home.path(), project.path())
            .args(["handoff", "show", "--id", id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let output = String::from_utf8(output).unwrap();
        assert!(
            output.contains(expected) && !output.contains(other),
            "{output}"
        );
    }
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show", "2"])
        .assert()
        .success();
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    for id in ["short", "../history", &"0".repeat(64), &"z".repeat(64)] {
        stateroot(config.path(), home.path(), project.path())
            .args(["handoff", "show", "--id", id])
            .assert()
            .failure();
    }
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show", "1", "--id", &original_id])
        .assert()
        .failure();
    let history_after: std::collections::BTreeMap<_, _> = std::fs::read_dir(history_dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert_eq!(history_before, history_after);
    assert_eq!(
        current_before,
        std::fs::read(project.path().join(".stateroot/handoffs/current.json")).unwrap()
    );
}

#[test]
fn latest_matching_native_session_enriches_without_other_harness_or_invention() {
    let (config, home, project) = project();
    write_rollout(
        home.path(),
        "rollout-old.jsonl",
        &[
            meta("old", project.path(), "2026-08-12T08:00:00Z"),
            json!({"timestamp":"2026-08-12T08:01:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old task must not win"}]}}),
            json!({"timestamp":"2026-08-12T08:02:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"old answer"}]}}),
        ],
    );
    let mut events = vec![meta("latest", project.path(), "2026-08-12T10:00:00Z")];
    for index in 1..=3 {
        events.push(json!({"timestamp":format!("2026-08-12T10:0{index}:00Z"),"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("real user prompt {index}")}]}}));
        events.push(json!({"timestamp":format!("2026-08-12T10:0{index}:30Z"),"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("assistant response {index}")}]}}));
    }
    events.extend([
        json!({"timestamp":"2026-08-12T10:04:00Z","type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","input":"*** Begin Patch\n*** Add File: src/new.rs\n*** End Patch","call_id":"p1"}}),
        json!({"timestamp":"2026-08-12T10:04:30Z","type":"response_item","payload":{"type":"function_call_output","call_id":"p1","output":"Error: compiler rejected the first attempt"}}),
        json!({"timestamp":"2026-08-12T10:05:00Z","type":"response_item","payload":{"type":"function_call","name":"update_plan","arguments":"{\"plan\":[{\"step\":\"implemented\",\"status\":\"completed\"},{\"step\":\"run final tests\",\"status\":\"in_progress\"}]}","call_id":"plan"}}),
        json!({"timestamp":"2026-08-12T10:05:30Z","type":"compacted","payload":{"message":"Newest verified compaction summary."}}),
        json!({"timestamp":"2026-08-12T10:06:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Completed the structured handoff implementation and verified its focused regression suite."}]}}),
        json!({"timestamp":"2026-08-12T10:06:30Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"done"}}),
    ]);
    write_rollout(home.path(), "rollout-latest.jsonl", &events);

    // A newer other-harness session must not leak into a codex-authored packet.
    let claude_dir = home.path().join(".claude/projects/demo");
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    std::fs::write(
        claude_dir.join("other.jsonl"),
        format!("{}\n", json!({"type":"user","message":{"role":"user","content":"CLAUDE SECRET TASK"},"timestamp":"2026-08-12T12:00:00Z","cwd":project.path(),"sessionId":"other"})),
    )
    .expect("claude session");

    let path = write_json(project.path(), "minimal.json", &json!({}));
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "codex", "--input", &path,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(packet["objective"], "real user prompt 1");
    assert_eq!(packet["task"], "real user prompt 3");
    assert_eq!(
        packet["context_summary"],
        "Newest verified compaction summary."
    );
    assert_eq!(packet["changed_files"], json!(["src/new.rs"]));
    assert_eq!(
        packet["failures"],
        json!(["Error: compiler rejected the first attempt"])
    );
    assert_eq!(packet["next_actions"], json!(["run final tests"]));
    assert_eq!(packet["plan_state"].as_array().expect("plan").len(), 2);
    assert_eq!(
        packet["progress_summaries"],
        json!(["Newest verified compaction summary."])
    );
    assert_eq!(
        packet["milestones"].as_array().expect("milestones").len(),
        1
    );
    let tail = packet["conversation_tail"].as_array().expect("tail");
    assert!(
        tail.len() >= 4,
        "full uncapped tail expected, got {}",
        tail.len()
    );
    assert!(
        tail.iter().any(|e| e["text"] == "real user prompt 2"),
        "{tail:?}"
    );
    assert!(
        tail.iter().any(|e| e["text"] == "real user prompt 3"),
        "{tail:?}"
    );
    assert!(
        tail.iter().any(|e| e["text"] == "assistant response 3"),
        "{tail:?}"
    );
    assert!(tail.iter().any(|e| e["text"]
        .as_str()
        .is_some_and(|text| text.contains("Completed the structured"))));
    assert!(packet.to_string().contains("Transcript outcome: completed"));
    assert!(packet["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .any(|warning| warning.as_str().is_some_and(
            |text| text.contains("observed from latest matching codex session latest")
        )));
    assert!(!packet.to_string().contains("CLAUDE SECRET TASK"));
    assert!(!packet.to_string().contains("old task must not win"));

    let explicit_empty = write_json(
        project.path(),
        "explicit-empty-failures.json",
        &json!({
            "objective":"goal",
            "task":"respect explicit emptiness",
            "implementation_status":"Author-verified implementation status",
            "context_summary":"The author states that no failures should be carried forward.",
            "decisions":["Author decision"],
            "changed_files":["author/file.rs"],
            "next_actions":["Author next action"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "codex",
            "--input",
            &explicit_empty,
        ])
        .assert()
        .success();
    assert_eq!(current(project.path())["failures"], json!([]));
    let packet = current(project.path());
    assert_eq!(packet["objective"], "goal");
    assert_eq!(
        packet["context_summary"],
        "The author states that no failures should be carried forward."
    );
    assert_eq!(
        packet["implementation_status"],
        "Author-verified implementation status"
    );
    assert_eq!(packet["decisions"], json!(["Author decision"]));
    assert_eq!(packet["changed_files"], json!(["author/file.rs"]));
    assert_eq!(packet["next_actions"], json!(["Author next action"]));
}

#[test]
fn quality_warnings_write_anyway_unknown_destination_still_refuses() {
    let (config, home, project) = project();
    let valid = write_json(
        project.path(),
        "valid.json",
        &json!({"objective":"goal","task":"immediate work","context_summary":"Only local author evidence is available.","next_actions":["continue"],"failures":[]}),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "claude", "--input", &valid,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert!(packet["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .any(|warning| warning
            .as_str()
            .is_some_and(|text| text.contains("no matching verified codex transcript"))));

    for (name, soft) in [
        (
            "empty-objective",
            json!({"task":"task","context_summary":"summary","next_actions":["next"]}),
        ),
        (
            "empty-task",
            json!({"objective":"goal","context_summary":"summary","next_actions":["next"]}),
        ),
        (
            "same",
            json!({"objective":"goal","task":" Same text ","context_summary":"same TEXT","next_actions":["next"]}),
        ),
        (
            "no-actions",
            json!({"objective":"goal","task":"task","context_summary":"summary","next_actions":[]}),
        ),
    ] {
        let input = write_json(project.path(), &format!("{name}.json"), &soft);
        stateroot(config.path(), home.path(), project.path())
            .args([
                "handoff", "write", "--from", "codex", "--to", "claude", "--input", &input,
            ])
            .assert()
            .success();
    }

    // Snapshot after soft (warn-not-refuse) writes; only unknown destination
    // must leave current.json untouched.
    let path = project.path().join(".stateroot/handoffs/current.json");
    let before = std::fs::read(&path).expect("before unknown dest");
    let history_before = history_count(project.path());

    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "not-a-harness",
            "--input",
            &valid,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown handoff destination"));
    assert_eq!(
        std::fs::read(&path).expect("after unknown destination"),
        before
    );
    assert_eq!(history_count(project.path()), history_before);

    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "claude-code",
            "--input",
            &valid,
        ])
        .assert()
        .success();
    assert_eq!(
        current(project.path())["recommended_next_harness"],
        "claude"
    );
    assert!(!current(project.path())["recommended_next_harness"].is_null());
    assert_eq!(history_count(project.path()), history_before + 1);
}

#[test]
fn stdin_windows_paths_bounds_dedupe_and_legacy_labels_are_stable() {
    let (config, home, project) = project();
    let long = "current state ".repeat(500);
    let stdin = json!({
        "objective":"JSON objective",
        "task":"Use Windows fixture paths",
        "context_summary":long,
        "changed_files":["C:\\work\\src\\main.rs","C:\\work\\src\\main.rs"],
        "next_actions":["Run tests","Run tests"],
        "failures":[]
    });
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "codex",
            "--input",
            "-",
            "--objective",
            "CLI durable goal",
        ])
        .write_stdin(stdin.to_string())
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(packet["objective"], "CLI durable goal");
    assert_eq!(packet["changed_files"], json!(["C:\\work\\src\\main.rs"]));
    assert_eq!(packet["next_actions"], json!(["Run tests"]));
    assert!(
        packet["context_summary"]
            .as_str()
            .expect("summary")
            .chars()
            .count()
            >= 6000
    );

    let minimal = write_json(
        project.path(),
        "legacy-input.json",
        &json!({"objective":"goal","task":"legacy migration"}),
    );
    let legacy_state = "A precise current state with exact evidence. ".repeat(60);
    let note = format!(
        "current state: {legacy_state} DECISIONS/WHY: Keep exact wording and preserve stable order. NEXT ACTIONS: (1) Run all checks; (2) Inspect the final diff FAILED APPROACHES/BUGS: First parser was unsafe."
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "codex", "--input", &minimal, "--note",
            &note,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert!(packet["context_summary"]
        .as_str()
        .expect("summary")
        .starts_with("A precise current state with exact evidence."));
    assert!(
        packet["context_summary"]
            .as_str()
            .expect("summary")
            .chars()
            .count()
            <= stateroot_core::handoff_bounds::CONTEXT_SUMMARY_MAX
    );
    assert_eq!(
        packet["decisions"],
        json!(["Keep exact wording and preserve stable order."])
    );
    assert_eq!(
        packet["next_actions"],
        json!(["Run all checks", "Inspect the final diff"])
    );
    assert_eq!(packet["failures"], json!(["First parser was unsafe."]));
    assert_ne!(packet["task"], packet["context_summary"]);
    for (key, later_labels) in [
        (
            "context_summary",
            &["DECISIONS/WHY:", "NEXT ACTIONS:", "FAILED APPROACHES/BUGS:"][..],
        ),
        (
            "decisions",
            &["NEXT ACTIONS:", "FAILED APPROACHES/BUGS:"][..],
        ),
        ("next_actions", &["FAILED APPROACHES/BUGS:"][..]),
        ("failures", &[][..]),
    ] {
        let values = if key == "context_summary" {
            vec![packet[key].as_str().expect("context summary")]
        } else {
            packet[key]
                .as_array()
                .expect("canonical array")
                .iter()
                .map(|value| value.as_str().expect("string item"))
                .collect()
        };
        assert!(!values.is_empty(), "{key}");
        for value in values {
            for later_label in later_labels {
                assert!(!value.contains(later_label), "{key}: {value}");
            }
        }
    }

    let prose = "The current state machine is stable; decisions and why they matter are ordinary prose, and next actions are discussed without exact legacy labels.";
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "codex", "--input", &minimal, "--note",
            prose,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(packet["context_summary"], prose);
    assert_eq!(packet["decisions"], json!([]));
    assert_eq!(packet["failures"], json!([]));
}

#[test]
fn detailed_context_summary_preserved_through_write_and_show() {
    let (config, home, project) = project();
    let narrative = "Verified state and rationale. ".repeat(180);
    assert!(
        narrative.chars().count() > 4000 && narrative.chars().count() < 6000,
        "fixture len {}",
        narrative.chars().count()
    );
    let input = write_json(
        project.path(),
        "detailed-handoff.json",
        &json!({
            "objective": "Ship detailed continuity",
            "task": "Validate narrative preservation",
            "context_summary": narrative,
            "decisions": ["Keep bounded detailed prose"],
            "failures": [],
            "next_actions": ["Run regression tests"]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "cursor", "--input", &input,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(
        packet["context_summary"].as_str().expect("summary"),
        narrative
    );
    assert!(!packet["warnings"]
        .as_array()
        .map(|w| w.iter().any(|item| {
            item.as_str()
                .is_some_and(|text| text.contains("context_summary truncated"))
        }))
        .unwrap_or(false));
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains(&narrative[..80]));
}

fn seed_codex_session(home: &Path, project: &Path, session_id: &str, start: &str, end: &str) {
    write_rollout(
        home,
        &format!("rollout-{session_id}.jsonl"),
        &[
            meta(session_id, project, start),
            json!({"timestamp":start,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"codex observed objective"}]}}),
            json!({"timestamp":end,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"codex progress on continuity"}]}}),
            json!({"timestamp":end,"type":"compacted","payload":{"message":"Codex verified compaction after stale handoff."}}),
            json!({"timestamp":end,"type":"event_msg","payload":{"type":"task_complete","turn_id":"done"}}),
        ],
    );
}

fn patch_handoff_written_at(project: &Path, written_at: &str) {
    let path = project.join(".stateroot/handoffs/current.json");
    let mut packet: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("current")).expect("json");
    packet["written_at"] = json!(written_at);
    packet["created_at"] = json!(written_at);
    std::fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(&packet).expect("json")),
    )
    .expect("patch");
}

#[test]
fn write_without_to_leaves_routing_null_and_skips_next_actions_requirement() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "continuity-only.json",
        &json!({
            "objective":"Continuity goal",
            "task":"Finish local module",
            "context_summary":"Detailed continuity without cross-harness routing.",
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "codex", "--input", &input])
        .assert()
        .success();
    let packet = current(project.path());
    assert!(packet["recommended_next_harness"].is_null());
    assert_eq!(packet["last_harness"], "codex");
}

#[test]
fn cross_harness_write_sets_routing_and_warns_on_empty_next_actions() {
    let (config, home, project) = project();
    let missing = write_json(
        project.path(),
        "no-actions.json",
        &json!({
            "objective":"goal",
            "task":"task",
            "context_summary":"summary for routing test",
            "next_actions":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "cursor", "--input", &missing,
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("next_actions empty"));

    let valid = write_json(
        project.path(),
        "with-actions.json",
        &json!({
            "objective":"goal",
            "task":"task",
            "context_summary":"summary for routing test",
            "next_actions":["Continue in cursor"]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "codex", "--to", "cursor", "--input", &valid,
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(packet["recommended_next_harness"], "cursor");
}

#[test]
fn finalize_after_stale_handoff_increments_seq_without_routing() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "claude-handoff.json",
        &json!({
            "objective":"Ship continuity",
            "task":"Hand off to codex",
            "context_summary":"Claude finished planning; codex should implement.",
            "next_actions":["Implement in codex"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "claude", "--to", "codex", "--input", &input,
        ])
        .assert()
        .success();
    patch_handoff_written_at(project.path(), "2026-08-12T08:00:00Z");
    seed_codex_session(
        home.path(),
        project.path(),
        "after-stale",
        "2026-08-12T11:00:00Z",
        "2026-08-12T12:00:00Z",
    );

    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "finalize", "--from", "codex"])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "finalized from verified transcript",
        ));

    let packet = current(project.path());
    assert_eq!(packet["seq"], 2);
    assert!(packet["recommended_next_harness"].is_null());
    assert_eq!(packet["created_by_harness"], "codex");
    assert_eq!(packet["last_harness"], "codex");
    assert!(packet["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .any(|item| item
            .as_str()
            .is_some_and(|text| text.contains("finalized from verified transcript"))));
    assert_eq!(
        packet["context_summary"],
        "Codex verified compaction after stale handoff."
    );
}

#[test]
fn explicit_write_blocks_finalize_over_same_seq() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "stale.json",
        &json!({
            "objective":"goal",
            "task":"stale boundary",
            "context_summary":"Stale formal handoff before codex work.",
            "next_actions":["continue"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "claude", "--to", "codex", "--input", &input,
        ])
        .assert()
        .success();
    patch_handoff_written_at(project.path(), "2026-08-12T08:00:00Z");
    seed_codex_session(
        home.path(),
        project.path(),
        "blocked",
        "2026-08-12T11:00:00Z",
        "2026-08-12T12:00:00Z",
    );

    let explicit = write_json(
        project.path(),
        "explicit-codex.json",
        &json!({
            "objective":"Author codex objective",
            "task":"Author codex task",
            "context_summary":"Explicit author-written codex handoff.",
            "next_actions":["Author next"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "codex", "--input", &explicit])
        .assert()
        .success();
    let before = current(project.path());
    assert_eq!(before["seq"], 2);
    assert_eq!(before["task"], "Author codex task");

    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "finalize", "--from", "codex"])
        .assert()
        .success()
        .stdout(predicates::str::contains("nothing to finalize"));
    assert_eq!(current(project.path())["task"], "Author codex task");
}

#[test]
fn resume_overlay_when_finalize_missed_and_no_overlay_after_finalize() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "stale.json",
        &json!({
            "objective":"goal",
            "task":"stale boundary",
            "context_summary":"Stale formal handoff before codex work.",
            "next_actions":["continue"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff", "write", "--from", "claude", "--to", "codex", "--input", &input,
        ])
        .assert()
        .success();
    patch_handoff_written_at(project.path(), "2026-08-12T08:00:00Z");
    seed_codex_session(
        home.path(),
        project.path(),
        "overlay",
        "2026-08-12T11:00:00Z",
        "2026-08-12T12:00:00Z",
    );

    let overlay = stateroot(config.path(), home.path(), project.path())
        .args(["resume", "--harness", "cursor", "--force"])
        .assert()
        .success();
    let overlay_stdout = String::from_utf8(overlay.get_output().stdout.clone()).expect("utf8");
    assert!(overlay_stdout.contains("Work since handoff #1 (observed — codex)"));
    assert!(overlay_stdout.contains("NOT a formal handoff packet"));
    assert_eq!(current(project.path())["seq"], 1);

    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "finalize", "--from", "codex"])
        .assert()
        .success();

    let after = stateroot(config.path(), home.path(), project.path())
        .args(["resume", "--harness", "cursor", "--force"])
        .assert()
        .success();
    let after_stdout = String::from_utf8(after.get_output().stdout.clone()).expect("utf8");
    assert!(!after_stdout.contains("Work since handoff #1 (observed — codex)"));
    assert_eq!(current(project.path())["seq"], 2);
}

#[test]
fn flag_only_cross_harness_write_sets_routing_from_next_flags() {
    let (config, home, project) = project();
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "claude",
            "--to",
            "cursor",
            "--objective",
            "Ship the feature",
            "--task",
            "Resume verification in the receiving harness",
            "--context-summary",
            "Verified local state is ready; cross-harness routing test.",
            "--next",
            "Run smoke tests",
            "--next",
            "Fix remaining blockers",
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(packet["recommended_next_harness"], "cursor");
    assert_eq!(
        packet["next_actions"],
        json!(["Run smoke tests", "Fix remaining blockers"])
    );
    assert_eq!(
        packet["task"],
        "Resume verification in the receiving harness"
    );
}

#[test]
fn flag_only_continuity_write_has_null_routing() {
    let (config, home, project) = project();
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "claude",
            "--objective",
            "Durable goal",
            "--task",
            "Continue current work",
            "--context-summary",
            "Continuity-only flag write without routing.",
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert!(packet["recommended_next_harness"].is_null());
}

#[test]
fn input_immediate_task_alias_accepted_on_write() {
    let (config, home, project) = project();
    let path = write_json(
        project.path(),
        "alias.json",
        &json!({
            "immediate_task": "Alias boundary task",
            "objective": "Alias objective",
            "context_summary": "Alias summary for continuity."
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "claude", "--input", &path])
        .assert()
        .success();
    assert_eq!(current(project.path())["task"], "Alias boundary task");
}

#[test]
fn input_decision_objects_coerced_on_write() {
    let (config, home, project) = project();
    let path = write_json(
        project.path(),
        "decisions.json",
        &json!({
            "objective": "goal",
            "task": "task",
            "context_summary": "summary",
            "decisions": [{"decision": "Pick Postgres", "rationale": "Team standard"}]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "claude", "--input", &path])
        .assert()
        .success();
    assert_eq!(
        current(project.path())["decisions"],
        json!(["Pick Postgres — Team standard"])
    );
}

#[test]
fn input_unknown_key_error_names_key_and_allowed_fields() {
    let (config, home, project) = project();
    let path = write_json(
        project.path(),
        "bad.json",
        &json!({
            "surprise": true,
            "objective": "goal",
            "task": "task",
            "context_summary": "summary"
        }),
    );
    let failure = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "claude", "--input", &path])
        .assert()
        .failure();
    let stderr = String::from_utf8(failure.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("unknown handoff input key(s): surprise"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("Allowed content keys"), "stderr: {stderr}");
    assert!(!project
        .path()
        .join(".stateroot/handoffs/current.json")
        .exists());
}

#[test]
fn handoff_list_is_newest_first_with_current_marked() {
    let (config, home, project) = project();
    for (name, task) in [("first.json", "first task"), ("second.json", "second task")] {
        let input = write_json(
            project.path(),
            name,
            &json!({
                "objective":"durable goal",
                "task":task,
                "context_summary":format!("Verified context for {task}."),
                "failures":[]
            }),
        );
        stateroot(config.path(), home.path(), project.path())
            .args([
                "handoff", "write", "--from", "codex", "--to", "codex", "--input", &input,
            ])
            .assert()
            .success();
    }

    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "header + 2 rows: {stdout}");
    assert!(
        lines[1].starts_with('2') && lines[1].contains("current"),
        "newest (current) first: {stdout}"
    );
    assert!(lines[2].starts_with('1'), "oldest last: {stdout}");
}

#[test]
fn failed_approaches_roundtrip_through_write_show_and_digest() {
    let (config, home, project) = project();
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--objective",
            "Ship truthful handoffs",
            "--task",
            "Record failed approaches",
            "--context-summary",
            "Structured failure records carry approach, outcome, and reason.",
            "--failed-approach",
            "Naive recursive parser → failed: blew the stack on deep input",
            "--failed-approach",
            "Arena cache → partial: warmed but inconsistent under forks",
        ])
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(
        packet["failed_approaches"],
        json!([
            {"approach":"Naive recursive parser","outcome":"failed","reason":"blew the stack on deep input"},
            {"approach":"Arena cache","outcome":"partial","reason":"warmed but inconsistent under forks"}
        ])
    );

    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("## Failed approaches"), "show: {stdout}");
    assert!(
        stdout.contains("Naive recursive parser → failed: blew the stack on deep input"),
        "show: {stdout}"
    );

    let out = stateroot(config.path(), home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("## Failed approaches"), "digest: {stdout}");
    assert!(
        stdout.contains("Arena cache → partial: warmed but inconsistent under forks"),
        "digest: {stdout}"
    );

    // An invalid outcome is refused with a clear error and writes nothing.
    let before = std::fs::read(project.path().join(".stateroot/handoffs/current.json"))
        .expect("before invalid");
    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--objective",
            "goal",
            "--task",
            "task",
            "--context-summary",
            "summary",
            "--failed-approach",
            "Mystery → exploded: no reason needed",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("invalid --failed-approach outcome 'exploded'"),
        "stderr: {stderr}"
    );
    assert_eq!(
        std::fs::read(project.path().join(".stateroot/handoffs/current.json"))
            .expect("after invalid"),
        before
    );

    // A pre-A1 packet (no failed_approaches key) still parses and renders
    // without the section.
    let mut packet = current(project.path());
    packet
        .as_object_mut()
        .expect("packet")
        .remove("failed_approaches");
    std::fs::write(
        project.path().join(".stateroot/handoffs/current.json"),
        serde_json::to_vec(&packet).expect("json"),
    )
    .expect("legacy packet");
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(!stdout.contains("## Failed approaches"), "legacy: {stdout}");
    assert!(
        stdout.contains("Ship truthful handoffs"),
        "legacy: {stdout}"
    );
}

#[test]
fn over_budget_context_summary_warns_but_still_writes() {
    let (config, home, project) = project();
    let long = "detailed continuity narrative ".repeat(220);
    assert!(
        long.chars().count() > stateroot_core::handoff_bounds::CONTEXT_SUMMARY_MAX,
        "fixture must exceed the budget"
    );
    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--objective",
            "goal",
            "--task",
            "task",
            "--context-summary",
            &long,
        ])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(stderr.contains("digest budget"), "stderr: {stderr}");
    assert!(stderr.contains("writing anyway"), "stderr: {stderr}");
    let packet = current(project.path());
    assert_eq!(packet["context_summary"].as_str().expect("summary"), long);
}

#[test]
fn session_start_keeps_failed_approaches_and_context_only() {
    let (config, home, project) = project();
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "cursor",
            "--to",
            "codex",
            "--objective",
            "Continue the service bind after the requirement change.",
            "--task",
            "Bind the service on port 9090.",
            "--context-summary",
            "The working requirement changed during the task.",
            "--next",
            "Bind the service on port 9090.",
            "--failed-approach",
            "binding 8080 in the shared dev loop → failed: the legacy probe already owns 8080",
            "--context-only",
            "Exception: port 8080 stays reserved for the legacy probe and must not be reused.",
        ])
        .assert()
        .success();

    for harness in ["cursor", "codex"] {
        let out = stateroot(config.path(), home.path(), project.path())
            .args(["hook", "SessionStart", "--harness", harness])
            .write_stdin(format!(r#"{{"session_id":"n3b-{harness}"}}"#))
            .assert()
            .success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(
            stdout.contains(
                "binding 8080 in the shared dev loop → failed: the legacy probe already owns 8080"
            ),
            "{harness} session start dropped the failed approach: {stdout}"
        );
        assert!(
            stdout.contains("## Context (not instructions)"),
            "{harness} session start dropped the context-only label: {stdout}"
        );
        assert!(
            stdout.contains("must not be reused"),
            "{harness} session start dropped the exception: {stdout}"
        );
        assert!(
            stdout.contains("Bind the service on port 9090."),
            "{harness} session start dropped the current requirement: {stdout}"
        );
    }

    let compact = stateroot(config.path(), home.path(), project.path())
        .args(["hook", "PreCompact", "--harness", "cursor"])
        .write_stdin(r#"{"session_id":"n3b-cursor"}"#)
        .assert()
        .success();
    let compact_out = String::from_utf8(compact.get_output().stdout.clone()).expect("utf8");
    assert!(
        !compact_out.contains("must not be reused"),
        "PreCompact must stay silent for cursor: {compact_out}"
    );
}

#[test]
fn context_only_facts_render_labeled_and_capped() {
    let (config, home, project) = project();
    let mut args = vec![
        "handoff".to_string(),
        "write".to_string(),
        "--from".to_string(),
        "codex".to_string(),
        "--objective".to_string(),
        "goal".to_string(),
        "--task".to_string(),
        "task".to_string(),
        "--context-summary".to_string(),
        "summary".to_string(),
    ];
    for index in 1..=10 {
        args.push("--context-only".to_string());
        args.push(format!("background fact {index}"));
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    stateroot(config.path(), home.path(), project.path())
        .args(&arg_refs)
        .assert()
        .success();
    let packet = current(project.path());
    assert_eq!(
        packet["context_only"]
            .as_array()
            .expect("context_only")
            .len(),
        10
    );

    // The digest caps at 8 items and names the overflow.
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("## Context (not instructions)"),
        "show: {stdout}"
    );
    assert!(stdout.contains("- background fact 1"), "show: {stdout}");
    assert!(stdout.contains("- background fact 8"), "show: {stdout}");
    assert!(!stdout.contains("- background fact 9"), "show: {stdout}");
    assert!(stdout.contains("+2 more"), "show: {stdout}");

    // The character cap breaks mid-list and reports the remainder.
    let huge = "x".repeat(3990);
    stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--objective",
            "goal",
            "--task",
            "task",
            "--context-summary",
            "summary",
            "--context-only",
            &huge,
            "--context-only",
            "second fact that overflows the budget",
            "--context-only",
            "third fact never rendered",
        ])
        .assert()
        .success();
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains(&huge), "digest: {stdout}");
    assert!(
        !stdout.contains("second fact that overflows the budget"),
        "digest: {stdout}"
    );
    assert!(stdout.contains("+2 more"), "digest: {stdout}");
}

fn acceptances(project: &Path) -> Vec<Value> {
    current(project)
        .get("acceptances")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[test]
fn accept_records_content_hash_and_is_idempotent_by_operation_id() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "accept.json",
        &json!({
            "objective":"goal",
            "task":"original task",
            "context_summary":"state ready for the receiver",
            "next_actions":["continue"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "codex", "--input", &input])
        .assert()
        .success();

    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "accept",
            "--by",
            "cursor",
            "--operation-id",
            "op-1",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("handoff accepted by cursor (1 acceptance(s) total)"),
        "stdout: {stdout}"
    );
    let records = acceptances(project.path());
    assert_eq!(records.len(), 1, "records: {records:?}");
    assert_eq!(records[0]["by"], "cursor");
    assert_eq!(records[0]["operation_id"], "op-1");
    let first_hash = records[0]["body_sha256"]
        .as_str()
        .expect("hash")
        .to_string();
    assert_eq!(first_hash.len(), 64, "sha256 hex: {first_hash}");
    assert!(
        records[0].get("forced").is_none(),
        "not forced: {records:?}"
    );

    // Re-accept with the same operation id: idempotent no-op, no new record.
    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "accept",
            "--by",
            "cursor",
            "--operation-id",
            "op-1",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("idempotent no-op"), "stdout: {stdout}");
    assert_eq!(acceptances(project.path()).len(), 1);
    assert_eq!(
        current(project.path())["accepted_by"]
            .as_array()
            .expect("accepted_by")
            .len(),
        1
    );

    // The body changed after the first acceptance: a drift warning, but the
    // acceptance is still recorded.
    let mut packet = current(project.path());
    packet["task"] = json!("rewritten task after acceptance");
    std::fs::write(
        project.path().join(".stateroot/handoffs/current.json"),
        format!("{}\n", serde_json::to_string_pretty(&packet).expect("json")),
    )
    .expect("drift");
    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "accept",
            "--by",
            "kimi",
            "--operation-id",
            "op-2",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("handoff body changed since the last acceptance"),
        "stderr: {stderr}"
    );
    let records = acceptances(project.path());
    assert_eq!(records.len(), 2, "records: {records:?}");
    assert_eq!(records[1]["operation_id"], "op-2");
    assert_ne!(
        records[1]["body_sha256"].as_str().expect("hash"),
        first_hash
    );

    // Idempotency wins over drift: replaying op-1 against the drifted body
    // is still a no-op.
    let out = stateroot(config.path(), home.path(), project.path())
        .args([
            "handoff",
            "accept",
            "--by",
            "cursor",
            "--operation-id",
            "op-1",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("idempotent no-op"), "stdout: {stdout}");
    assert_eq!(acceptances(project.path()).len(), 2);
}

#[test]
fn accept_refuses_stale_boundary_unless_forced() {
    let (config, home, project) = project();
    let input = write_json(
        project.path(),
        "stale-accept.json",
        &json!({
            "objective":"goal",
            "task":"stale boundary",
            "context_summary":"Formal handoff written before newer work landed.",
            "next_actions":["continue"],
            "failures":[]
        }),
    );
    stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "write", "--from", "claude", "--input", &input])
        .assert()
        .success();
    patch_handoff_written_at(project.path(), "2026-08-12T08:00:00Z");
    stateroot(config.path(), home.path(), project.path())
        .args(["checkpoint", "--note", "newer work after the handoff"])
        .assert()
        .success();

    // Fail closed: the refusal names the newer activity and the boundary.
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "accept", "--by", "codex"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("refusing to accept handoff #1"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("postdates the handoff boundary 2026-08-12T08:00:00Z"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("--force"), "stderr: {stderr}");
    assert!(acceptances(project.path()).is_empty());

    // --force overrides and the record says so.
    let out = stateroot(config.path(), home.path(), project.path())
        .args(["handoff", "accept", "--by", "codex", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("handoff accepted by codex"),
        "stdout: {stdout}"
    );
    let records = acceptances(project.path());
    assert_eq!(records.len(), 1, "records: {records:?}");
    assert_eq!(records[0]["forced"], json!(true));
}
