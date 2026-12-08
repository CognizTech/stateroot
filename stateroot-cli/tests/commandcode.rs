//! Command Code harness integration — CLI-level contract.
//!
//! Covers the surfaces that only exist end to end: `resume --harness
//! commandcode` (the original failure), matcher-less hook installation, native
//! session import, and the pull-only taste import.

#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use support::{homes, init_project, stateroot};

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
}

fn seed_transcript(user_home: &Path, project: &Path, session_id: &str) -> std::path::PathBuf {
    let slug = project
        .file_name()
        .expect("slug")
        .to_string_lossy()
        .to_string();
    let file = user_home
        .join(".commandcode/projects")
        .join(slug)
        .join(format!("{session_id}.jsonl"));
    let events = [
        serde_json::json!({
            "type": "session",
            "version": 3,
            "id": session_id,
            "timestamp": "2026-11-18T10:00:00.000Z",
            "cwd": project,
        }),
        serde_json::json!({
            "type": "message",
            "id": "m1",
            "parentId": null,
            "timestamp": "2026-11-18T10:00:01.000Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "Use the retained reactor-package layout for the adapter."}]},
        }),
        serde_json::json!({
            "type": "message",
            "id": "m2",
            "parentId": "m1",
            "timestamp": "2026-11-18T10:00:02.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "Adapter implemented and verified against fixtures."}]},
        }),
    ];
    let body: Vec<String> = events.iter().map(serde_json::Value::to_string).collect();
    write(&file, &(body.join("\n") + "\n"));
    // A sidecar must never be mistaken for a transcript.
    write(
        &file.with_extension("checkpoints.jsonl"),
        "{\"type\":\"checkpoint\"}\n",
    );
    file
}

#[tokio::test(flavor = "multi_thread")]
async fn commandcode_resume_delivers_a_checkpoint_while_enrichment_is_stalled() {
    use std::time::Duration;
    use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};

    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let note = "Continue from the Codex checkpoint after quota exhaustion.";
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["--actor", "codex", "checkpoint", "--note", note])
        .assert()
        .success();
    assert!(!project
        .path()
        .join(".stateroot/handoffs/current.json")
        .exists());
    write(&project.path().join("README.md"), "# Synthesis fixture");
    write(
        &config_home.path().join("config.toml"),
        "[synthesis]\nenabled = true\n",
    );

    let provider = MockServer::start().await;
    Mock::given(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_delay(Duration::from_secs(55)))
        .mount(&provider)
        .await;

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "commandcode"])
        .env("DEEPSEEK_API_KEY", "fixture-key")
        .env("STATEROOT_SYNTHESIS_API_BASE", provider.uri())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .env("STATEROOT_LOG", "stateroot=debug")
        .timeout(Duration::from_secs(30))
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains(note), "{stdout}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while provider
        .received_requests()
        .await
        .unwrap_or_default()
        .is_empty()
    {
        if tokio::time::Instant::now() >= deadline {
            let worker =
                std::fs::read_to_string(project.path().join(".stateroot/local/synthesis.log"));
            panic!(
                "no synthesis request; resume diagnostics: {}; worker log: {worker:?}",
                String::from_utf8_lossy(&out.get_output().stderr)
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Aliases resolve to the same harness (registry contract).
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "command-code"])
        .assert()
        .success();
}

#[test]
fn commandcode_tool_hook_retries_a_full_digest_with_no_output_receipt() {
    use serde_json::{json, Value};
    use stateroot_core::local_store;

    let (config, home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config.path(), home.path(), project.path());
    let note = "The Auth check is done. Continue with the retained next step.";
    stateroot(config.path(), home.path(), project.path())
        .args(["--actor", "codex", "checkpoint", "--note", note])
        .assert()
        .success();
    let call = || {
        stateroot(config.path(), home.path(), project.path())
            .args(["hook", "post_tool_use", "--harness", "commandcode"])
            .write_stdin(json!({"session_id":"retry-session","cwd":project.path()}).to_string())
            .assert()
            .success()
            .get_output()
            .stdout
            .clone()
    };
    let verify = |output: &[u8]| {
        let parsed: Value = serde_json::from_slice(output).unwrap();
        let context = parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(context.contains(note), "{context}");
    };
    verify(&call());

    // Recreate the persisted state left by an older hook killed after its
    // scheduler write and before it emitted any output.
    let injection = home.path().join(".stateroot/local/persona-injection");
    let state = std::fs::read_dir(injection)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let mut record: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(record["started"], true);
    record.as_object_mut().unwrap().remove("output_confirmed");
    std::fs::write(state, record.to_string()).unwrap();
    std::fs::remove_file(local_store::root(project.path()).join(local_store::DIGEST_DELIVERY_PATH))
        .unwrap();

    verify(&call());
    assert!(
        call().is_empty(),
        "a successful retry must settle the session"
    );
}

#[test]
fn install_writes_matcherless_hooks_mcp_and_instruction_block() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    // Detection marker: Command Code is "installed" for this hermetic home.
    std::fs::create_dir_all(user_home.path().join(".commandcode")).expect("mkdir");

    stateroot(config_home.path(), user_home.path(), project.path())
        .arg("install")
        .assert()
        .success();

    let settings = std::fs::read_to_string(user_home.path().join(".commandcode/settings.json"))
        .expect("settings.json");
    for event in ["SessionStart", "PreToolUse", "PostToolUse", "Stop"] {
        assert!(settings.contains(event), "{event} missing: {settings}");
    }
    assert!(
        !settings.contains("\"matcher\""),
        "Command Code never matches on a matcher: {settings}"
    );
    // Events Command Code does not implement must not be registered.
    assert!(!settings.contains("UserPromptSubmit"), "{settings}");
    assert!(!settings.contains("PreCompact"), "{settings}");

    let mcp =
        std::fs::read_to_string(user_home.path().join(".commandcode/mcp.json")).expect("mcp.json");
    assert!(mcp.contains("\"mcpServers\""), "{mcp}");
    assert!(mcp.contains("mcp-stdio"), "{mcp}");

    let block = std::fs::read_to_string(user_home.path().join(".commandcode/AGENTS.md"))
        .expect("AGENTS.md");
    assert!(block.contains("<!-- stateroot:begin -->"), "{block}");
}

#[test]
fn parallel_sessions_keep_assignments_and_explicit_resume_recovers_a_checkpoint() {
    use serde_json::{json, Value};
    use stateroot_core::{finalize_journal as journal, plans, roots, todo_federation, transcripts};

    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let session = "cc-session-1";
    let decision = "Use the retained reactor-package layout for the adapter.";
    let transcript = seed_transcript(user_home.path(), project.path(), session);
    let mut boundary = journal::enqueue_with_capture(
        project.path(),
        "commandcode",
        session,
        transcript.to_str(),
        &roots::lineage_refname(project.path()),
        "checkpoint-fixture",
        journal::BoundaryCapture {
            checkpoint_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    journal::transition(
        project.path(),
        &mut boundary,
        journal::Phase::Complete,
        None,
        None,
    )
    .unwrap();
    let later = "This decision was made after the checkpoint.";
    let mut full = std::fs::read_to_string(&transcript).unwrap();
    full.push_str(
        &json!({
            "type":"message", "id":"m3", "parentId":"m2", "timestamp":"2099-01-01T00:00:00Z",
            "message":{"role":"user", "content":[{"type":"text","text":later}]},
        })
        .to_string(),
    );
    full.push('\n');
    write(&transcript, &full);

    assert!(!project
        .path()
        .join(".stateroot/handoffs/current.json")
        .exists());
    let bind = |chat: &str, title: &str| {
        let plan = plans::record(project.path(), title, "codex", None, "# Plan\n").unwrap();
        plans::transition(project.path(), &plan.id, plans::PlanStatus::Approved).unwrap();
        todo_federation::record_binding(project.path(), "codex", chat, &plan.id, "fixture")
            .unwrap();
        plan.id
    };
    let first = bind("packaging-chat", "Packaging assignment");
    let second = bind("deployment-chat", "Deployment assignment");
    let hook = |chat: &str| {
        let result = stateroot(config_home.path(), user_home.path(), project.path())
            .args(["hook", "session_start", "--harness", "codex"])
            .write_stdin(json!({"session_id":chat,"cwd":project.path()}).to_string())
            .assert()
            .success();
        let context: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        context["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (chat, own, foreign) in [
        ("packaging-chat", &first, &second),
        ("deployment-chat", &second, &first),
    ] {
        let context = hook(chat);
        assert!(context.contains("**Context project**"), "{context}");
        assert!(
            context.contains(&format!("**This session's plan** `{own}`")),
            "{context}"
        );
        assert!(
            !context.contains(&format!("**This session's plan** `{foreign}`")),
            "{context}"
        );
        assert!(context.contains("Shared checkpoint activity") && context.contains(session));
        assert!(context.contains(&boundary.id));
        assert!(
            !context.contains(decision) && !context.contains(later),
            "{context}"
        );
    }
    let unassigned = "independent-chat";
    assert!(hook(unassigned).contains("Shared checkpoint activity"));
    let manual = stateroot(config_home.path(), user_home.path(), user_home.path())
        .arg("--project")
        .arg(project.path())
        .args(["resume", "--harness", "codex", "--force", "--deterministic"])
        .assert()
        .success();
    let manual = String::from_utf8_lossy(&manual.get_output().stdout);
    assert!(manual.contains(decision) && manual.contains(&boundary.id));
    assert!(!manual.contains(later));

    let recall = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["memory", "recall", "reactor-package"])
        .assert()
        .success();
    let recall = String::from_utf8_lossy(&recall.get_output().stdout);
    assert!(
        recall.contains(decision) && recall.contains(session),
        "{recall}"
    );
    let bundles = transcripts::bundle::build_bundles(
        user_home.path(),
        project.path(),
        Some(&[session.into()]),
        usize::MAX,
    );
    assert_eq!(bundles.len(), 1);
    assert_eq!(bundles[0]["harness"], "commandcode");
    assert!(bundles[0]["messages"].to_string().contains(decision));
    assert!(
        transcripts::bundle::build_bundles(
            user_home.path(),
            user_home.path(),
            Some(&[session.into()]),
            usize::MAX,
        )
        .is_empty(),
        "a foreign project must not see this session"
    );
    let other_task = "Deploy the separate fixture service.";
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--plan",
            &second,
            "--objective",
            "Deployment assignment",
            "--task",
            other_task,
        ])
        .assert()
        .success();
    write(
        &config_home.path().join("persona.md"),
        "## Working relationship\n\nUpdated fixture identity.\n",
    );
    let refreshed = hook("packaging-chat");
    assert!(refreshed.contains("Shared handoff"), "{refreshed}");
    assert!(refreshed.contains("Packaging assignment"));
    assert!(!refreshed.contains(other_task));
    assert_eq!(
        todo_federation::bound_plan_id(project.path(), "codex", "packaging-chat"),
        Some(first),
    );
    let deployment = hook("deployment-chat");
    assert!(deployment.contains(other_task), "{deployment}");
    let unassigned_context = hook(unassigned);
    assert!(unassigned_context.contains("Updated fixture identity"));
    assert!(unassigned_context.contains("Shared handoff"));
    assert!(!unassigned_context.contains(other_task));
    assert!(todo_federation::bound_plan_id(project.path(), "codex", unassigned).is_none());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "sync", "--harness", "commandcode"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("commandcode"), "stdout: {stdout}");

    let list = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["session", "list", "--harness", "commandcode"])
        .assert()
        .success();
    let listed = String::from_utf8(list.get_output().stdout.clone()).expect("utf8");
    assert!(listed.contains("cc-session-1"), "listed: {listed}");
    assert!(
        !listed.contains("checkpoints"),
        "sidecar files are not sessions: {listed}"
    );
}

#[test]
fn taste_import_is_pull_only_and_reports_dry_run() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let taste = project.path().join(".commandcode/taste/taste.md");
    write(
        &taste,
        "# Rust\n\n- Prefer const over let. Confidence: 0.95\n",
    );
    let original = std::fs::read_to_string(&taste).expect("read");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["learnings", "import-taste", "--dry-run", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("json");
    assert_eq!(doc["imported"], 1, "{doc}");
    assert_eq!(doc["harness"], "commandcode");

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["learnings", "import-taste"])
        .assert()
        .success();
    let listed = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["learnings", "list", "--status", "candidate"])
        .assert()
        .success();
    let listed_stdout = String::from_utf8(listed.get_output().stdout.clone()).expect("utf8");
    assert!(
        listed_stdout.contains("Prefer const over let"),
        "candidate imported: {listed_stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(&taste).expect("read"),
        original,
        "Command Code's taste store is never written"
    );
}
