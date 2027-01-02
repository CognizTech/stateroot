//! Offline integration tests for the M1 continuity surface — tempdir
//! fixtures only, nothing network-shaped (no mock server anywhere).

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use support::stateroot;

fn seed_config_home(home: &Path) {
    std::fs::create_dir_all(home).expect("config home");
}

fn init_project(config_home: &Path, user_home: &Path, project: &Path) {
    support::init_project(config_home, user_home, project);
    std::fs::write(
        project.join("handoff-input.json"),
        r#"{"objective":"continue the project","task":"continue implementation","context_summary":"The project has captured local state ready for a receiving agent.","next_actions":["Continue from the captured state"],"failures":[]}"#,
    )
    .expect("handoff input");
}

#[test]
fn init_creates_project_and_convenience_layer() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir_all(project.path().join("sub")).expect("sub");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("init")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("initialized"), "stdout: {stdout}");
    assert!(project.path().join(".stateroot/manifest.json").is_file());
    assert!(project.path().join(".stateroot/first-run.json").is_file());
    assert!(project.path().join(".stateroot/learnings").is_dir());
    let rules =
        std::fs::read_to_string(user_home.path().join(".stateroot/rules/product-intent.md"))
            .expect("product-intent");
    assert!(
        rules.contains("Product Intent Is a Hard Constraint"),
        "shipped constitution missing: {rules}"
    );
    assert!(project
        .path()
        .join(".stateroot/project/state.json")
        .is_file());
    let agents = std::fs::read_to_string(project.path().join("AGENTS.md")).expect("AGENTS.md");
    assert!(agents.contains("stateroot"), "AGENTS.md: {agents}");
    // Registry entry exists.
    let registry = std::fs::read_to_string(config_home.path().join("projects.toml"));
    assert!(registry.is_ok(), "projects.toml must exist");

    // Idempotent second run.
    stateroot(config_home.path(), user_home.path(), project.path())
        .arg("init")
        .assert()
        .success();
}

#[test]
fn rules_sync_imports_harness_files() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    std::fs::create_dir_all(user_home.path().join(".cursor/rules")).expect("cursor rules");
    std::fs::write(
        user_home.path().join(".cursor/rules/no-foo.mdc"),
        "# Never introduce foo\n\nPrefer existing helpers over a new foo crate.\n",
    )
    .expect("cursor rule");
    std::fs::write(
        project.path().join("AGENTS.md"),
        "# Project agents\n\nKeep the parser table-driven. Do not invent a second parser.\n",
    )
    .expect("project agents");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["rules", "sync"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("product-intent"), "sync: {stdout}");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["rules", "list"])
        .assert()
        .success();
    let list = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(list.contains("product-intent"), "list: {list}");
    assert!(
        list.contains("no-foo") || list.contains("cursor"),
        "list: {list}"
    );

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["rules", "show", "product-intent"])
        .assert()
        .success();
    let shown = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        shown.contains("Product Intent Is a Hard Constraint"),
        "show: {shown}"
    );
}

#[test]
fn checkpoint_handoff_resume_and_log_flow() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // checkpoint
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "checkpoint",
            "--note",
            "wired the parser",
            "--files",
            "src/a.rs",
        ])
        .assert()
        .success();

    // handoff write → show → list → accept
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "codex",
            "--input",
            "handoff-input.json",
            "--objective",
            "ship the parser",
        ])
        .assert()
        .success();
    assert!(project
        .path()
        .join(".stateroot/handoffs/current.json")
        .is_file());
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("ship the parser"), "show: {stdout}");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("codex"), "list: {stdout}");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "accept", "--by", "codex"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("accepted"), "accept: {stdout}");

    // resume renders the handoff (first delivery this session)
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("resume")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("# StateRoot Resume"), "resume: {stdout}");
    assert!(stdout.contains("ship the parser"), "resume: {stdout}");

    // duplicate resume is deduped; --force reprints
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        // Match the controlled retry window used by digest_delivery fixtures;
        // process startup on slow native filesystems may exceed the default 5s.
        .env("STATEROOT_TEST_RETRY_DEBOUNCE_MS", "120000")
        .arg("resume")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("skipping duplicate"), "dedupe: {stdout}");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("ship the parser"), "force: {stdout}");
    let packet: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(project.path().join(".stateroot/handoffs/current.json"))
            .expect("handoff"),
    )
    .expect("handoff json");
    assert!(
        !packet["accepted_by"]
            .as_array()
            .is_some_and(|actors| actors.iter().any(|actor| actor == "statesmith")),
        "resume without --harness must not fabricate StateSmith acceptance: {packet}"
    );

    // log shows checkpoint + handoff history
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("log")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("wired the parser"), "log: {stdout}");
    assert!(stdout.contains("## Handoffs (1)"), "log: {stdout}");
}

#[test]
fn resume_injects_observed_context_pack() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::write(
        project.path().join("README.md"),
        "# SiderAgents\n\nUpgrade this live tree.\n",
    )
    .expect("readme");
    std::fs::write(
        project.path().join("YAgents_OVERVIEW.md"),
        "# Overview\n\nDefunct product direction.\n",
    )
    .expect("overview");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("## Context pack (observed)"),
        "pack heading: {stdout}"
    );
    assert!(
        stdout.contains("Repo: README.md (observed)"),
        "readme: {stdout}"
    );
    assert!(
        stdout.contains("Upgrade this live tree"),
        "readme body: {stdout}"
    );
    assert!(stdout.contains("YAgents_OVERVIEW.md"), "overview: {stdout}");
}

#[test]
fn status_and_doctor_are_local() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("status")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("project:"), "status: {stdout}");
    assert!(stdout.contains("federated skills:"), "status: {stdout}");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("doctor")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    // The continuity service is not registered in a hermetic test env —
    // degraded background coverage is a counted soft warning now, and
    // doctor says so honestly instead of claiming all checks pass.
    assert!(
        stdout.contains("checks pass with") && stdout.contains("warning"),
        "doctor: {stdout}"
    );
}

#[test]
fn hook_session_start_injects_digest_once() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "claude",
            "--input",
            "handoff-input.json",
            "--objective",
            "hook demo",
        ])
        .assert()
        .success();

    let first = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"claude-dedup-test"}"#)
        .assert()
        .success();
    let first_out = String::from_utf8(first.get_output().stdout.clone()).expect("utf8");
    assert!(
        first_out.contains("hook demo"),
        "first session_start must inject: {first_out}"
    );

    let second = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"claude-dedup-test"}"#)
        .assert()
        .success();
    let second_out = String::from_utf8(second.get_output().stdout.clone()).expect("utf8");
    assert!(
        second_out.trim().is_empty() || !second_out.contains("hook demo"),
        "duplicate session_start must not re-inject: {second_out}"
    );

    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(project.path().join(".stateroot/local/active-harness.json"))
            .expect("active harness marker"),
    )
    .expect("marker json");
    assert!(marker["harnesses"]["claude"]["recorded_at"].is_string());
}

#[test]
fn hook_session_start_injects_identity_outside_a_project() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    std::fs::write(
        config_home.path().join("persona.md"),
        "## Working relationship\n\nYou are Yinyue.\n",
    )
    .expect("persona");
    let user_home = tempfile::tempdir().expect("user home");
    let cwd = tempfile::tempdir().expect("cwd");

    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .args(["hook", "sessionStart", "--harness", "cursor"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("additional_context"),
        "cursor identity hook must use native JSON: {stdout}"
    );
    assert!(
        stdout.contains("You are Yinyue."),
        "session_start outside a project must still inject persona: {stdout}"
    );
    assert!(
        !stdout.contains("Objective:"),
        "identity-only digest must not invent project work: {stdout}"
    );

    let capture = stateroot(config_home.path(), user_home.path(), cwd.path())
        .args(["hook", "postToolUse", "--harness", "cursor"])
        .assert()
        .success();
    let capture_out = String::from_utf8(capture.get_output().stdout.clone()).expect("utf8");
    assert!(
        capture_out.trim().is_empty(),
        "capture hooks stay silent without a project: {capture_out}"
    );
}

#[test]
fn handoff_source_attribution_is_explicit_or_locally_observed() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Explicit aliases normalize to the canonical packet id.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "Codex",
            "--to",
            "cursor",
            "--input",
            "handoff-input.json",
        ])
        .assert()
        .success();
    let current = project.path().join(".stateroot/handoffs/current.json");
    let packet: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&current).expect("handoff"))
            .expect("handoff json");
    assert_eq!(packet["last_harness"], "codex");
    assert_eq!(packet["created_by_harness"], "codex");
    assert_eq!(packet["recommended_next_harness"], "cursor");
    assert_ne!(packet["last_harness"], "statesmith");

    // Resume records a canonical active marker, which is the fallback source.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "claude-code", "--force"])
        .assert()
        .success();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--to",
            "codex",
            "--input",
            "handoff-input.json",
        ])
        .assert()
        .success();
    let packet: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&current).expect("handoff"))
            .expect("handoff json");
    assert_eq!(packet["last_harness"], "claude");
    assert_eq!(packet["created_by_harness"], "claude");

    // Explicit evidence wins over the active marker.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "cursor",
            "--to",
            "codex",
            "--input",
            "handoff-input.json",
        ])
        .assert()
        .success();
    let packet: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&current).expect("handoff"))
            .expect("handoff json");
    assert_eq!(packet["last_harness"], "cursor");
    assert_eq!(packet["created_by_harness"], "cursor");
}

#[test]
fn handoff_rejects_unknown_and_missing_source() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");

    let missing_project = tempfile::tempdir().expect("missing source project");
    init_project(config_home.path(), user_home.path(), missing_project.path());
    let missing = stateroot(config_home.path(), user_home.path(), missing_project.path())
        .args(["handoff", "write", "--to", "codex"])
        .assert()
        .failure();
    let stderr = String::from_utf8(missing.get_output().stderr.clone()).expect("utf8");
    assert!(stderr.contains("pass --from <harness>"), "stderr: {stderr}");
    assert!(!missing_project
        .path()
        .join(".stateroot/handoffs/current.json")
        .exists());

    let unknown_project = tempfile::tempdir().expect("unknown source project");
    init_project(config_home.path(), user_home.path(), unknown_project.path());
    let unknown = stateroot(config_home.path(), user_home.path(), unknown_project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "not-a-harness",
            "--to",
            "codex",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8(unknown.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("unknown handoff source 'not-a-harness'"),
        "stderr: {stderr}"
    );
    assert!(!unknown_project
        .path()
        .join(".stateroot/handoffs/current.json")
        .exists());
}

#[test]
fn handoff_accept_validates_and_canonicalizes_by() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--objective",
            "obj",
            "--task",
            "task",
            "--context-summary",
            "ctx",
        ])
        .assert()
        .success();

    // Unknown accepter is refused before anything is recorded.
    let unknown = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "accept", "--by", "not-a-harness"])
        .assert()
        .failure();
    let stderr = String::from_utf8(unknown.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("unknown harness 'not-a-harness'"),
        "stderr: {stderr}"
    );

    // An alias is canonicalized into the shared record.
    let accepted = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "accept", "--by", "kimi-code"])
        .assert()
        .success();
    let stdout = String::from_utf8(accepted.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("handoff accepted by kimi (1 acceptance(s) total)"),
        "stdout: {stdout}"
    );
}

#[test]
fn resume_refreshes_active_marker_before_deduplicating_output() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "codex",
            "--to",
            "cursor",
            "--input",
            "handoff-input.json",
        ])
        .assert()
        .success();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "codex"])
        .assert()
        .success();

    let marker = project.path().join(".stateroot/local/active-harness.json");
    std::fs::remove_file(&marker).expect("remove marker to test refresh");
    let duplicate = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "codex"])
        .assert()
        .success();
    let stdout = String::from_utf8(duplicate.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("skipping duplicate"), "stdout: {stdout}");
    let marker: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(marker).expect("refreshed marker"))
            .expect("marker json");
    assert!(marker["harnesses"]["codex"]["recorded_at"].is_string());
}

#[test]
fn import_from_codex_rollout_writes_local_records() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Minimal codex rollout fixture (line 1 session_meta, then messages).
    let sessions_dir = user_home.path().join(".codex/sessions/2026/08/07");
    std::fs::create_dir_all(&sessions_dir).expect("sessions dir");
    let rollout = format!(
        "{}\n{}\n{}\n{}\n{}\n",
        serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": "sess-1",
                "cwd": project.path().display().to_string(),
                "timestamp": "2026-08-07T10:00:00Z"
            }
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "fix the importer"}]}
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"cargo test\"}", "call_id": "failed-test"}
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {"type": "function_call_output", "call_id": "failed-test", "output": "Error: importer regression failed"}
        }),
        serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done, tests pass"}]}
        })
    );
    std::fs::write(sessions_dir.join("rollout-1.jsonl"), rollout).expect("rollout");

    // dry-run writes nothing
    let spool = project.path().join(".stateroot/spool/observations.jsonl");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["import", "--dry-run"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("codex") && stdout.contains("fix the importer"),
        "dry-run: {stdout}"
    );
    assert!(!spool.exists(), "dry-run must not write the spool");

    // real import: spool + episodic + handoff + objective
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("import")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("import"), "import: {stdout}");
    assert!(spool.is_file(), "spool must exist after import");
    let handoff = std::fs::read_to_string(project.path().join(".stateroot/handoffs/current.json"))
        .expect("handoff");
    assert!(handoff.contains("fix the importer"), "handoff: {handoff}");
    let packet: serde_json::Value = serde_json::from_str(&handoff).expect("handoff json");
    assert_eq!(
        packet["failures"],
        serde_json::json!(["Error: importer regression failed"])
    );
    assert!(!packet["implementation_status"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "show"])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "Error: importer regression failed",
        ));
    let state = std::fs::read_to_string(project.path().join(".stateroot/project/state.json"))
        .expect("state");
    assert!(state.contains("fix the importer"), "state: {state}");
}

#[test]
fn install_and_setup_skills_are_local() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Harness presence via marker dirs.
    std::fs::create_dir_all(user_home.path().join(".codex")).expect(".codex");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("codex"), "install: {stdout}");
    let agents =
        std::fs::read_to_string(user_home.path().join(".codex/AGENTS.md")).expect("codex AGENTS");
    assert!(
        agents.contains("stateroot:begin") || agents.contains("StateRoot"),
        "block: {agents}"
    );

    // setup skills section: dry-run lists, writes nothing.
    let skill_dir = user_home.path().join(".hermes/skills/research/tavily");
    std::fs::create_dir_all(&skill_dir).expect("skill dir");
    std::fs::write(skill_dir.join("SKILL.md"), "---\nname: tavily\n---\n").expect("md");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["setup", "--only", "skills", "--dry-run", "--yes"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("would copy"), "setup dry-run: {stdout}");
    assert!(!project.path().join(".stateroot/skills/tavily").exists());

    // real run imports with provenance header
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["setup", "--only", "skills", "--yes"])
        .assert()
        .success();
    let imported =
        std::fs::read_to_string(project.path().join(".stateroot/skills/tavily/SKILL.md"))
            .expect("imported");
    assert!(
        imported.starts_with("<!-- imported from hermes-agent on "),
        "provenance: {imported}"
    );
}

#[test]
fn install_honors_codex_home_for_hooks_and_agents_block() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let codex_home = user_home.path().join("custom-codex");
    std::fs::create_dir_all(&codex_home).expect("codex home");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("CODEX_HOME", &codex_home)
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("codex"), "install: {stdout}");

    let hooks = codex_home.join("hooks.json");
    assert!(hooks.is_file(), "expected hooks at {}", hooks.display());
    assert!(
        !user_home.path().join(".codex/hooks.json").exists(),
        "legacy hooks path must stay empty when CODEX_HOME is set"
    );
    let agents = std::fs::read_to_string(codex_home.join("AGENTS.md")).expect("codex AGENTS");
    assert!(
        agents.contains("stateroot:begin") || agents.contains("StateRoot"),
        "block: {agents}"
    );
}

#[test]
fn learning_recorded_in_cursor_appears_in_codex_hook_digest() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let note = "Prefer small diffs over rewrites in this repo.";
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["learn", "record", note])
        .assert()
        .success();

    let cursor = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "session_start", "--harness", "cursor"])
        .assert()
        .success();
    let cursor_out = String::from_utf8(cursor.get_output().stdout.clone()).expect("utf8");
    assert!(
        cursor_out.contains(note),
        "cursor digest missing learning: {cursor_out}"
    );

    let codex = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "session_start", "--harness", "codex"])
        .assert()
        .success();
    let codex_out = String::from_utf8(codex.get_output().stdout.clone()).expect("utf8");
    assert!(
        codex_out.contains(note),
        "codex digest missing learning: {codex_out}"
    );
    assert!(
        codex_out.contains("additionalContext") || codex_out.contains("hookSpecificOutput"),
        "codex envelope: {codex_out}"
    );
}

#[test]
fn checkpoint_stays_bounded_on_dependency_heavy_trees() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Disposable dependency-heavy fixture: generated trees a checkpoint must
    // never scan end-to-end on the automatic path.
    for dir in ["node_modules/pkg-a", ".venv/lib", "dist/assets"] {
        for n in 0..100 {
            std::fs::create_dir_all(project.path().join(dir)).expect("mkdir");
            std::fs::write(
                project.path().join(dir).join(format!("f{n}.js")),
                "module.exports = 1;\n",
            )
            .expect("fixture file");
        }
    }
    let roots_dir = project.path().join(".stateroot/roots");
    let count_roots = || {
        std::fs::read_dir(&roots_dir)
            .map(|rd| rd.flatten().count())
            .unwrap_or(0)
    };
    let roots_before = count_roots();

    let started = std::time::Instant::now();
    let skipped = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["checkpoint", "--note", "heavy tree"])
        .env("STATEROOT_TEST_AUTO_SNAPSHOT_ENTRY_LIMIT", "200")
        .assert()
        .success();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(120),
        "checkpoint hung on a dependency-heavy tree"
    );
    let stdout = String::from_utf8(skipped.get_output().stdout.clone()).expect("utf8");
    let stderr = String::from_utf8(skipped.get_output().stderr.clone()).expect("utf8");
    assert!(stdout.contains("checkpoint recorded"), "stdout: {stdout}");
    assert!(
        stderr.contains("auto-snap skipped") && stderr.contains("visited entries"),
        "the skip must print the precise recovery message: {stderr}"
    );
    assert_eq!(
        count_roots(),
        roots_before,
        "budget exhaustion skips only the automatic root"
    );

    // `doctor` surfaces the retained skip with the recovery hint.
    let doctor = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("doctor")
        .assert()
        .success();
    let doctor_out = String::from_utf8(doctor.get_output().stdout.clone()).expect("utf8");
    assert!(
        doctor_out.contains("automatic snapshot"),
        "doctor must surface the skipped automatic snapshot: {doctor_out}"
    );

    // Excluding the generated trees restores normal root creation.
    std::fs::write(
        project.path().join(".gitignore"),
        "node_modules/\n.venv/\ndist/\n",
    )
    .expect("gitignore");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["checkpoint", "--note", "ignores added"])
        .env("STATEROOT_TEST_AUTO_SNAPSHOT_ENTRY_LIMIT", "200")
        .assert()
        .success();
    assert!(
        count_roots() > roots_before,
        "adding ignore rules must restore automatic root creation"
    );
}

#[test]
fn corrupt_handoff_fails_loud_and_repairs_cleanly() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "handoff",
            "write",
            "--from",
            "kimi",
            "--input",
            "handoff-input.json",
        ])
        .assert()
        .success();

    // Corrupt the current packet (trailing garbage — the field-observed
    // signature of a non-atomic rewrite).
    let current = project.path().join(".stateroot/handoffs/current.json");
    let mut bytes = std::fs::read(&current).expect("current handoff");
    bytes.extend_from_slice(b"\n garbage trailing bytes");
    std::fs::write(&current, &bytes).expect("corrupt");

    // Checkpoint stays fast and successful — episodic + bounded snap must
    // never be hostage to one unreadable file.
    let started = std::time::Instant::now();
    let cp = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["checkpoint", "--note", "during corruption"])
        .assert()
        .success();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(120),
        "checkpoint hung on a corrupt handoff"
    );
    let cp_out = String::from_utf8(cp.get_output().stdout.clone()).expect("utf8");
    assert!(cp_out.contains("checkpoint recorded"), "{cp_out}");

    // The digest banners the degradation at the very top.
    let resume = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "kimi", "--force"])
        .assert()
        .success();
    let resume_out = String::from_utf8(resume.get_output().stdout.clone()).expect("utf8");
    assert!(
        resume_out.contains("STATE DEGRADED"),
        "corruption must banner in the digest: {}",
        &resume_out[..resume_out.len().min(600)]
    );

    // Doctor prescribes the repair.
    let doctor = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("doctor")
        .assert()
        .success();
    let doc_out = String::from_utf8(doctor.get_output().stdout.clone()).expect("utf8");
    assert!(doc_out.contains("handoff repair"), "{doc_out}");

    // Supported recovery only: repair restores from history.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["handoff", "repair"])
        .assert()
        .success();
    let resumed = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "kimi", "--force"])
        .assert()
        .success();
    let resumed_out = String::from_utf8(resumed.get_output().stdout.clone()).expect("utf8");
    assert!(
        !resumed_out.contains("STATE DEGRADED"),
        "repair clears the banner"
    );
}

#[test]
fn doctor_names_heavy_dirs_with_sizes_and_ignore_lines() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // A nested generated tree (monorepo layout) above the entry threshold.
    let nested = project.path().join("server/.venv/lib");
    std::fs::create_dir_all(&nested).expect("mkdir");
    for i in 0..210 {
        std::fs::write(nested.join(format!("f{i}.py")), "x = 1\n").expect("file");
    }
    let doctor = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("doctor")
        .assert()
        .success();
    let out = String::from_utf8(doctor.get_output().stdout.clone()).expect("utf8");
    assert!(
        out.contains("server/.venv/") && out.contains(".gitignore"),
        "doctor names the nested heavy dir with a paste-ready ignore line: {out}"
    );

    // Ignored dirs stop appearing.
    std::fs::write(project.path().join(".staterootignore"), ".venv/\n").expect("ignore");
    let doctor = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("doctor")
        .assert()
        .success();
    let out = String::from_utf8(doctor.get_output().stdout.clone()).expect("utf8");
    assert!(
        !out.contains("server/.venv/"),
        "ignored heavy dir must not warn: {out}"
    );
}

fn isolate_codex(cmd: &mut assert_cmd::Command, user_home: &Path) {
    cmd.env("CODEX_HOME", user_home.join(".codex"));
}

fn write_codex_rollout(user_home: &Path, project: &Path, session: &str, body: &str) {
    let dir = user_home.join(".codex/sessions/2027/01/01");
    std::fs::create_dir_all(&dir).expect("codex sessions");
    let cwd = serde_json::to_string(&project.to_string_lossy()).expect("cwd json");
    let text = format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session}\",\"cwd\":{cwd},\"timestamp\":\"2027-01-01T00:00:00Z\"}}}}\n{body}"
    );
    std::fs::write(dir.join(format!("rollout-{session}.jsonl")), text).expect("rollout");
}

#[test]
fn usage_json_reports_codex_tokens_without_prompt_text() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    write_codex_rollout(
        user_home.path(),
        project.path(),
        "ses-cli",
        concat!(
            "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"hello user prompt\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":10,\"cached_input_tokens\":4,\"output_tokens\":3},\"total_token_usage\":{\"input_tokens\":10,\"cached_input_tokens\":4,\"output_tokens\":3}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":20,\"cached_input_tokens\":6,\"output_tokens\":4},\"total_token_usage\":{\"input_tokens\":30,\"cached_input_tokens\":10,\"output_tokens\":7}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-1\"}}\n"
        ),
    );

    let mut cmd = stateroot(config_home.path(), user_home.path(), project.path());
    isolate_codex(&mut cmd, user_home.path());
    let out = cmd.args(["usage", "--json"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("usage json");
    assert_eq!(report["schema"], "stateroot.usage.v1");
    assert_eq!(report["tokens"]["raw_input"], 30);
    assert_eq!(report["tokens"]["cached_input"], 10);
    assert_eq!(report["tokens"]["uncached_input"], 20);
    assert_eq!(report["tokens"]["output"], 7);
    assert_eq!(report["turns"]["human"], 1);
    assert_eq!(report["turns"]["model_calls"], 2);
    assert!(report.get("price").is_none());
    assert!(!stdout.contains("hello user prompt"));
}

#[test]
fn usage_empty_project_does_not_invent_zero_tokens() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let mut cmd = stateroot(config_home.path(), user_home.path(), project.path());
    isolate_codex(&mut cmd, user_home.path());
    let out = cmd.args(["usage", "--json"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("usage json");
    assert!(report.get("tokens").is_none(), "stdout: {stdout}");
    assert_eq!(report["coverage"]["tokens"], "unavailable");
    assert!(report["turns"].get("human").is_none(), "stdout: {stdout}");
    assert!(report["turns"].get("peer").is_none(), "stdout: {stdout}");

    let mut human = stateroot(config_home.path(), user_home.path(), project.path());
    isolate_codex(&mut human, user_home.path());
    let human_out = human.arg("usage").assert().success();
    let text = String::from_utf8(human_out.get_output().stdout.clone()).expect("utf8");
    assert!(text.contains("tokens  unavailable"), "{text}");
    assert!(!text.contains("raw_input=0"));
}

fn usage_json(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    args: &[&str],
) -> serde_json::Value {
    let mut cmd = stateroot(config_home, user_home, project);
    isolate_codex(&mut cmd, user_home);
    let out = cmd.args(args).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("usage json: {stdout}"))
}

fn peer_json(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    args: &[&str],
) -> serde_json::Value {
    let mut cmd = stateroot(config_home, user_home, project);
    isolate_codex(&mut cmd, user_home);
    let mut full = vec!["peer", "--json"];
    full.extend_from_slice(args);
    let out = cmd.args(full).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let value: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("peer json: {stdout}"));
    value.get("data").cloned().unwrap_or(value)
}

fn join_peer(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    harness: &str,
    session: &str,
) -> String {
    let data = peer_json(
        config_home,
        user_home,
        project,
        &["join", "--harness", harness, "--session", session],
    );
    data["peer"]["address"]
        .as_str()
        .or_else(|| data["address"].as_str())
        .unwrap_or_else(|| panic!("peer address missing: {data}"))
        .to_string()
}

#[test]
fn usage_counts_presented_peer_legs_not_shared_thread_ids() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let cursor = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "cursor",
        "11111111-1111-4111-8111-111111111111",
    );
    let workbuddy = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "workbuddy",
        "22222222-2222-4222-8222-222222222222",
    );

    let asked = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &[
            "--as",
            &cursor,
            "ask",
            &workbuddy,
            "fixture question for usage legs",
        ],
    );
    let thread = asked["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread missing: {asked}"))
        .to_string();

    peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &workbuddy, "ack", &thread],
    );
    peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &workbuddy, "reply", &thread, "fixture reply"],
    );
    peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ack", &thread],
    );
    // Retry ack must not invent another presentation.
    peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ack", &thread],
    );

    let shown = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["show", &thread],
    );
    assert_eq!(shown["question"]["presented"], true, "show: {shown}");
    assert_eq!(shown["reply"]["presented"], true, "show: {shown}");

    let report = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(report["coordination"]["messages"], 2, "report: {report}");
    assert_eq!(
        report["coordination"]["presentations"], 2,
        "report: {report}"
    );
    assert!(
        report["coordination"]
            .get("wake_requests")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            == 0
            || report["coordination"].get("wake_requests").is_none(),
        "queued desktop mail is not a unique model start: {report}"
    );
}

#[test]
fn usage_classifies_codex_peer_delivery_and_keeps_composer_followup_human() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    write_codex_rollout(
        user_home.path(),
        project.path(),
        "ses-delivery",
        concat!(
            "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"StateRoot peer delivery abcdef0123456789abcdef0123456789@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\nquestion body\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":8,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":8,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-human\",\"turn_trigger\":\"composer\"}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"continue after the delivery\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":4,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":12,\"cached_input_tokens\":0,\"output_tokens\":2}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-human\"}}\n"
        ),
    );
    write_codex_rollout(
        user_home.path(),
        project.path(),
        "ses-quote",
        concat!(
            "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t-quote\",\"turn_trigger\":\"composer\"}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"please inspect with `stateroot peer show abcdef`\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":3,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":3,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-quote\"}}\n"
        ),
    );

    let delivery = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--session", "ses-delivery"],
    );
    assert_eq!(delivery["turns"]["peer"], 1, "delivery: {delivery}");
    assert_eq!(delivery["turns"]["human"], 1, "delivery: {delivery}");
    assert_eq!(delivery["tokens"]["raw_input"], 12, "delivery: {delivery}");

    let quote = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--session", "ses-quote"],
    );
    assert_eq!(quote["turns"]["human"], 1, "quote: {quote}");
    assert_eq!(quote["turns"]["peer"], 0, "quote: {quote}");

    let report = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(report["turns"]["peer"], 1, "report: {report}");
    assert_eq!(report["turns"]["human"], 2, "report: {report}");
    assert_eq!(report["tokens"]["raw_input"], 15, "report: {report}");
    let stdout = report.to_string();
    assert!(!stdout.contains("question body"));
    assert!(!stdout.contains("continue after the delivery"));
    assert!(!stdout.contains("please inspect"));
}

#[test]
fn usage_exchange_filter_does_not_sum_unrelated_codex_sessions() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    write_codex_rollout(
        user_home.path(),
        project.path(),
        "ses-a",
        concat!(
            "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"human a\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":120,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-a\"}}\n"
        ),
    );
    write_codex_rollout(
        user_home.path(),
        project.path(),
        "ses-b",
        concat!(
            "{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"human b\"}]}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":240,\"cached_input_tokens\":0,\"output_tokens\":1},\"total_token_usage\":{\"input_tokens\":240,\"cached_input_tokens\":0,\"output_tokens\":1}}}}\n",
            "{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"t-b\"}}\n"
        ),
    );

    let cursor = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "cursor",
        "11111111-1111-4111-8111-111111111111",
    );
    let workbuddy = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "workbuddy",
        "22222222-2222-4222-8222-222222222222",
    );
    let asked = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ask", &workbuddy, "unrelated exchange"],
    );
    let thread = asked["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread missing: {asked}"))
        .to_string();

    let unfiltered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(
        unfiltered["tokens"]["raw_input"], 360,
        "unfiltered: {unfiltered}"
    );

    let filtered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--exchange", &thread],
    );
    assert!(
        filtered.get("tokens").is_none(),
        "unmapped exchange must not inherit global Codex totals: {filtered}"
    );
    assert_ne!(filtered["tokens"]["raw_input"], 360);
    let prefix = &thread[..8.min(thread.len())];
    let prefixed = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--exchange", prefix],
    );
    assert!(
        prefixed.get("tokens").is_none(),
        "ambiguous exchange prefix must not match: {prefixed}"
    );

    let planned = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--plan", "missing-plan"],
    );
    assert!(
        planned.get("tokens").is_none(),
        "unmapped plan must not inherit global Codex totals: {planned}"
    );

    let combined = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &[
            "usage",
            "--json",
            "--harness",
            "codex",
            "--exchange",
            &thread,
        ],
    );
    assert!(
        combined.get("tokens").is_none(),
        "combined harness+exchange without mapping must omit tokens: {combined}"
    );
}

fn exchange_group<'a>(report: &'a serde_json::Value, thread: &str) -> &'a serde_json::Value {
    report["groups"]["exchange"]
        .as_array()
        .unwrap_or_else(|| panic!("exchange groups missing: {report}"))
        .iter()
        .find(|row| row["key"] == thread)
        .unwrap_or_else(|| panic!("exchange group {thread} missing: {report}"))
}

#[test]
fn usage_exchange_filter_attributes_only_the_peer_turn_in_a_mixed_session() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let cursor = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "cursor",
        "11111111-1111-4111-8111-111111111111",
    );
    let workbuddy = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "workbuddy",
        "22222222-2222-4222-8222-222222222222",
    );
    let asked = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ask", &workbuddy, "mixed-turn question"],
    );
    let thread = asked["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread missing: {asked}"))
        .to_string();
    let recipient = thread
        .split_once('@')
        .map(|(_, to)| to)
        .unwrap_or_else(|| panic!("thread recipient missing: {thread}"));
    let delivery = serde_json::to_string(&format!(
        "StateRoot peer delivery {thread} for {recipient}\nqueued delivery"
    ))
    .expect("delivery json");
    let body = format!(
        concat!(
            "{{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":{delivery}}}]}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}},\"total_token_usage\":{{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}}}}}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t-human\",\"turn_trigger\":\"composer\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"continue after the delivery\"}}]}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":240,\"cached_input_tokens\":24,\"output_tokens\":10}},\"total_token_usage\":{{\"input_tokens\":360,\"cached_input_tokens\":48,\"output_tokens\":20}}}}}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t-human\"}}}}\n"
        ),
        delivery = delivery,
    );
    write_codex_rollout(user_home.path(), project.path(), "ses-mixed", &body);

    let unfiltered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(
        unfiltered["tokens"]["raw_input"], 360,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(
        unfiltered["tokens"]["cached_input"], 48,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(
        unfiltered["tokens"]["uncached_input"], 312,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(
        unfiltered["tokens"]["output"], 20,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(unfiltered["turns"]["peer"], 1, "unfiltered: {unfiltered}");
    assert_eq!(unfiltered["turns"]["human"], 1, "unfiltered: {unfiltered}");
    let unfiltered_group = exchange_group(&unfiltered, &thread);
    assert_eq!(
        unfiltered_group["tokens"]["raw_input"], 120,
        "groups.exchange must not inherit the composer follow-up: {unfiltered}"
    );

    let session_only = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--session", "ses-mixed"],
    );
    assert_eq!(
        session_only["tokens"]["raw_input"], 360,
        "session: {session_only}"
    );
    assert_eq!(session_only["turns"]["human"], 1, "session: {session_only}");
    assert_eq!(session_only["turns"]["peer"], 1, "session: {session_only}");

    let filtered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--exchange", &thread],
    );
    assert_eq!(
        filtered["tokens"]["raw_input"], 120,
        "exchange filter must keep only the peer-turn delta: {filtered}"
    );
    assert_eq!(
        filtered["tokens"]["cached_input"], 24,
        "filtered: {filtered}"
    );
    assert_eq!(
        filtered["tokens"]["uncached_input"], 96,
        "filtered: {filtered}"
    );
    assert_eq!(filtered["tokens"]["output"], 10, "filtered: {filtered}");
    assert_eq!(filtered["turns"]["peer"], 1, "filtered: {filtered}");
    assert_eq!(filtered["turns"]["human"], 0, "filtered: {filtered}");
    let filtered_group = exchange_group(&filtered, &thread);
    assert_eq!(
        filtered_group["tokens"]["raw_input"], 120,
        "filtered groups.exchange: {filtered}"
    );

    let combined = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &[
            "usage",
            "--json",
            "--harness",
            "codex",
            "--session",
            "ses-mixed",
            "--exchange",
            &thread,
        ],
    );
    assert_eq!(combined["tokens"]["raw_input"], 120, "combined: {combined}");
    assert_eq!(combined["turns"]["peer"], 1, "combined: {combined}");
    assert_eq!(combined["turns"]["human"], 0, "combined: {combined}");

    let priced = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &[
            "usage",
            "--json",
            "--exchange",
            &thread,
            "--input-rate",
            "1",
            "--output-rate",
            "2",
            "--cached-input-rate",
            "0.5",
        ],
    );
    let expected = 96.0 / 1_000_000.0 + 12.0 / 1_000_000.0 + 20.0 / 1_000_000.0;
    let units = priced["price"]["currency_units"]
        .as_f64()
        .unwrap_or_else(|| panic!("priced exchange missing: {priced}"));
    assert!((units - expected).abs() < 1e-12, "priced: {priced}");

    let stdout = unfiltered.to_string() + &filtered.to_string();
    assert!(!stdout.contains("queued delivery"));
    assert!(!stdout.contains("continue after the delivery"));
}

#[test]
fn usage_composer_quote_of_old_delivery_stays_out_of_the_exchange() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let cursor = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "cursor",
        "11111111-1111-4111-8111-111111111111",
    );
    let workbuddy = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "workbuddy",
        "22222222-2222-4222-8222-222222222222",
    );
    let asked = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ask", &workbuddy, "quote question"],
    );
    let thread = asked["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread missing: {asked}"))
        .to_string();
    let recipient = thread
        .split_once('@')
        .map(|(_, to)| to)
        .unwrap_or_else(|| panic!("thread recipient missing: {thread}"));
    let delivery = serde_json::to_string(&format!(
        "StateRoot peer delivery {thread} for {recipient}\nqueued delivery"
    ))
    .expect("delivery json");
    let quote = serde_json::to_string(&format!(
        "StateRoot peer delivery {thread} for {recipient}\ncomposer quote of the old delivery"
    ))
    .expect("quote json");
    let body = format!(
        concat!(
            "{{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t-peer\",\"turn_trigger\":\"queue\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":{delivery}}}]}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}},\"total_token_usage\":{{\"input_tokens\":120,\"cached_input_tokens\":24,\"output_tokens\":10}}}}}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t-peer\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t-quote\",\"turn_trigger\":\"composer\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:06Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":{quote}}}]}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:07Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":30,\"cached_input_tokens\":0,\"output_tokens\":2}},\"total_token_usage\":{{\"input_tokens\":150,\"cached_input_tokens\":24,\"output_tokens\":12}}}}}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:08Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t-quote\"}}}}\n"
        ),
        delivery = delivery,
        quote = quote,
    );
    write_codex_rollout(user_home.path(), project.path(), "ses-quote-mixed", &body);

    let unfiltered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(unfiltered["turns"]["peer"], 1, "unfiltered: {unfiltered}");
    assert_eq!(unfiltered["turns"]["human"], 1, "unfiltered: {unfiltered}");
    assert_eq!(
        unfiltered["tokens"]["raw_input"], 150,
        "unfiltered: {unfiltered}"
    );

    let filtered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--exchange", &thread],
    );
    assert_eq!(filtered["tokens"]["raw_input"], 120, "filtered: {filtered}");
    assert_eq!(filtered["turns"]["peer"], 1, "filtered: {filtered}");
    assert_eq!(filtered["turns"]["human"], 0, "filtered: {filtered}");
    let stdout = unfiltered.to_string() + &filtered.to_string();
    assert!(!stdout.contains("composer quote of the old delivery"));
}

#[test]
fn usage_joined_deliveries_in_one_turn_are_not_split_or_multiplied() {
    let config_home = tempfile::tempdir().expect("config home");
    seed_config_home(config_home.path());
    let user_home = tempfile::tempdir().expect("user home");
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let cursor = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "cursor",
        "11111111-1111-4111-8111-111111111111",
    );
    let workbuddy = join_peer(
        config_home.path(),
        user_home.path(),
        project.path(),
        "workbuddy",
        "22222222-2222-4222-8222-222222222222",
    );
    let first = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ask", &workbuddy, "joined first"],
    );
    let second = peer_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["--as", &cursor, "ask", &workbuddy, "joined second"],
    );
    let thread_a = first["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread a missing: {first}"))
        .to_string();
    let thread_b = second["thread"]
        .as_str()
        .unwrap_or_else(|| panic!("thread b missing: {second}"))
        .to_string();
    let recipient_a = thread_a.split_once('@').map(|(_, to)| to).unwrap();
    let recipient_b = thread_b.split_once('@').map(|(_, to)| to).unwrap();
    let joined = serde_json::to_string(&format!(
        "StateRoot peer delivery {thread_a} for {recipient_a}\nfirst notice\n\nStateRoot peer delivery {thread_b} for {recipient_b}\nsecond notice"
    ))
    .expect("joined json");
    let body = format!(
        concat!(
            "{{\"timestamp\":\"2027-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"t-join\",\"turn_trigger\":\"queue\"}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":{joined}}}]}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:03Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"last_token_usage\":{{\"input_tokens\":80,\"cached_input_tokens\":10,\"output_tokens\":4}},\"total_token_usage\":{{\"input_tokens\":80,\"cached_input_tokens\":10,\"output_tokens\":4}}}}}}}}\n",
            "{{\"timestamp\":\"2027-01-01T00:00:04Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t-join\"}}}}\n"
        ),
        joined = joined,
    );
    write_codex_rollout(user_home.path(), project.path(), "ses-join", &body);

    let unfiltered = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json"],
    );
    assert_eq!(
        unfiltered["tokens"]["raw_input"], 80,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(
        unfiltered["tokens"]["cached_input"], 10,
        "unfiltered: {unfiltered}"
    );
    assert_eq!(
        unfiltered["tokens"]["output"], 4,
        "unfiltered: {unfiltered}"
    );
    let group_a = exchange_group(&unfiltered, &thread_a);
    let group_b = exchange_group(&unfiltered, &thread_b);
    assert!(
        group_a.get("tokens").is_none(),
        "joined turn must not assign the shared charge to exchange A: {unfiltered}"
    );
    assert!(
        group_b.get("tokens").is_none(),
        "joined turn must not assign the shared charge to exchange B: {unfiltered}"
    );
    let notes = unfiltered["coverage"]["notes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        notes
            .iter()
            .any(|note| note.as_str().unwrap_or("").contains("non-attributable")),
        "joined turn needs a coverage note: {unfiltered}"
    );

    let filtered_a = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &["usage", "--json", "--exchange", &thread_a],
    );
    assert!(
        filtered_a.get("tokens").is_none(),
        "joined exchange filter must omit guessed tokens: {filtered_a}"
    );
    assert_ne!(filtered_a["tokens"]["raw_input"], 80);
    let priced = usage_json(
        config_home.path(),
        user_home.path(),
        project.path(),
        &[
            "usage",
            "--json",
            "--exchange",
            &thread_a,
            "--input-rate",
            "1",
            "--output-rate",
            "2",
        ],
    );
    assert!(
        priced.get("price").is_none(),
        "non-attributable exchange must not invent a price: {priced}"
    );
}
