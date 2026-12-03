//! Cross-harness identity delivery: first usable prompt gets the digest,
//! missed session-start recovers on first prompt, and sessions stay independent.

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use assert_cmd::Command;
use support::init_project;

fn stateroot(config_home: &Path, user_home: &Path, cwd: &Path) -> Command {
    let mut cmd = support::stateroot(config_home, user_home, cwd);
    // Two sequential spawned commands can exceed the production 5s
    // debounce on slow filesystems/CI; widen it so the suite measures
    // the dedupe decision, not machine latency.
    cmd.env("STATEROOT_TEST_RETRY_DEBOUNCE_MS", "120000");
    cmd
}

fn seed_marid(config_home: &Path, user_home: &Path) {
    std::fs::create_dir_all(config_home).expect("config home");
    std::fs::write(
        config_home.join("persona.md"),
        "## Working relationship\n\nYou are Marid, a precise systems engineer.\n",
    )
    .expect("persona");
    std::fs::create_dir_all(user_home.join(".stateroot/user")).expect("user dir");
    std::fs::write(
        user_home.join(".stateroot/user/USER.md"),
        "Human: Lin. Prefers short answers unless asked for depth.\n",
    )
    .expect("USER.md");
}

fn stdout_of(cmd: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(cmd.get_output().stdout.clone()).expect("utf8")
}

fn contains_marid(text: &str) -> bool {
    text.contains("You are Marid") && text.contains("Active identity")
}

#[test]
fn no_handoff_identity_is_injected_and_recorded() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let first = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"s-none"}"#)
        .assert()
        .success();
    let first_out = stdout_of(&first);
    assert!(contains_marid(&first_out), "first inject: {first_out}");
    assert!(
        project
            .path()
            .join(".stateroot/local/digest-delivery.v1.json")
            .is_file(),
        "ledger must be written even with no handoff"
    );

    let second = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"s-none"}"#)
        .assert()
        .success();
    let second_out = stdout_of(&second);
    assert!(
        !contains_marid(&second_out),
        "same session must not reprint: {second_out}"
    );
}

#[test]
fn cursor_session_start_injects_and_prompt_submit_is_capture_only() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    // Cursor's initial additional_context channel is sessionStart; postToolUse
    // is reserved for gated fallback and post-compaction restoration.
    let start = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "cursor"])
        .write_stdin(r#"{"conversation_id":"skills-chat"}"#)
        .assert()
        .success();
    let start_out = stdout_of(&start);
    assert!(
        start_out.contains("additional_context"),
        "cursor envelope: {start_out}"
    );
    assert!(
        contains_marid(&start_out),
        "session-start must inject: {start_out}"
    );

    // beforeSubmitPrompt is continue-only upstream — capture, never inject.
    let prompt = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "beforeSubmitPrompt", "--harness", "cursor"])
        .write_stdin(r#"{"conversation_id":"skills-chat","prompt":"hi"}"#)
        .assert()
        .success();
    let prompt_out = stdout_of(&prompt);
    assert!(
        !prompt_out.contains("additional_context"),
        "beforeSubmitPrompt must not inject: {prompt_out}"
    );
}

#[test]
fn cursor_post_tool_use_reanchors_once_after_compaction() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());
    let payload = r#"{"conversation_id":"cursor-compact"}"#;

    let start = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "sessionStart", "--harness", "cursor"])
        .write_stdin(payload)
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&start)));

    // Normal post-tool traffic remains silent: this is not per-tool
    // reinjection.
    let ordinary = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "postToolUse", "--harness", "cursor"])
        .write_stdin(payload)
        .assert()
        .success();
    assert!(
        stdout_of(&ordinary).trim().is_empty(),
        "ordinary postToolUse must stay silent"
    );

    // preCompact cannot inject in Cursor; it only arms the same-session
    // record for the next event with a documented additional_context output.
    let compact = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "preCompact", "--harness", "cursor"])
        .write_stdin(payload)
        .assert()
        .success();
    assert!(
        stdout_of(&compact).trim().is_empty(),
        "preCompact is observational"
    );

    let reanchor = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "postToolUse", "--harness", "cursor"])
        .write_stdin(payload)
        .assert()
        .success();
    let reanchor_out = stdout_of(&reanchor);
    assert!(
        reanchor_out.contains("additional_context"),
        "Cursor postToolUse envelope: {reanchor_out}"
    );
    assert!(
        contains_marid(&reanchor_out),
        "post-compaction postToolUse must restore identity: {reanchor_out}"
    );

    let duplicate = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "postToolUse", "--harness", "cursor"])
        .write_stdin(payload)
        .assert()
        .success();
    assert!(
        stdout_of(&duplicate).trim().is_empty(),
        "re-anchor must be consumed exactly once"
    );
}

#[test]
fn claude_primary_delivery_makes_prompt_capture_only() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let start = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"claude-1"}"#)
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&start)));

    let prompt = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"claude-1","prompt":"hello"}"#)
        .assert()
        .success();
    let prompt_out = stdout_of(&prompt);
    assert!(
        !contains_marid(&prompt_out),
        "prompt after successful primary must stay capture-only: {prompt_out}"
    );
}

#[test]
fn two_session_ids_are_independent() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    for id in ["chat-a", "chat-b"] {
        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .args(["hook", "SessionStart", "--harness", "cursor"])
            .write_stdin(format!(r#"{{"conversation_id":"{id}"}}"#))
            .assert()
            .success();
        let text = stdout_of(&out);
        assert!(contains_marid(&text), "{id}: {text}");
    }
}

#[test]
fn persona_change_redelivers_same_session() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"same"}"#)
        .assert()
        .success();

    std::fs::write(
        config_home.path().join("persona.md"),
        "## Working relationship\n\nYou are Yinyue now.\n",
    )
    .expect("persona change");

    let again = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"same"}"#)
        .assert()
        .success();
    let out = stdout_of(&again);
    assert!(
        out.contains("You are Yinyue now."),
        "stale identity must reprint: {out}"
    );
}

#[test]
fn cross_harness_deliveries_are_independent() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"shared"}"#)
        .assert()
        .success();

    let cursor = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "cursor"])
        .write_stdin(r#"{"conversation_id":"shared"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&cursor)),
        "cursor must still inject after claude delivered"
    );
}

#[test]
fn kimi_code_injects_on_prompt_submit_not_session_start() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let start = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "kimi-code"])
        .write_stdin(r#"{"session_id":"kimi-1"}"#)
        .assert()
        .success();
    assert!(
        !contains_marid(&stdout_of(&start)),
        "kimi-code SessionStart stdout is discarded"
    );

    let prompt = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"session_id":"kimi-1"}"#)
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&prompt)));
}

#[test]
fn kimi_vscode_identity_only_path_keeps_session_identity() {
    // The kimi-code VS Code extension reports the extension host's cwd in hook
    // payloads, so hooks land in identity-only mode (no project). That path
    // once discarded the payload — every IDE session collapsed onto one bare
    // shared key, and a fresh session inherited `started=true`, receiving a
    // compressed ghost ("unchanged since last full injection") instead of the
    // FULL identity. The demo's final answer lost its voice to exactly this.
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let host = tempfile::tempdir().expect("host cwd (not a project)");
    seed_marid(config_home.path(), user_home.path());

    let session_a = stateroot(config_home.path(), user_home.path(), host.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"session_id":"session-a1","cwd":"/host"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&session_a)),
        "identity-only session A gets the FULL identity"
    );

    let session_b = stateroot(config_home.path(), user_home.path(), host.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"session_id":"session-b2","cwd":"/host"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&session_b)),
        "identity-only session B is a NEW session and gets its own FULL"
    );
}

#[test]
fn kimi_vscode_project_resolves_via_session_index() {
    // The extension host's cwd names no project, but the harness's session
    // index maps sessionId → workDir: the hook must land on the real project
    // digest, not identity-only mode.
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let host = tempfile::tempdir().expect("host cwd (not a project)");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    // The harness's own session index entry: sessionId → workDir.
    let kimi_dir = user_home.path().join(".kimi-code");
    std::fs::create_dir_all(&kimi_dir).expect("kimi dir");
    let work_dir = project.path().to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        kimi_dir.join("session_index.jsonl"),
        format!(r#"{{"sessionId":"session-ide-1","workDir":"{work_dir}"}}"#),
    )
    .expect("session index");

    let prompt = stateroot(config_home.path(), user_home.path(), host.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"session_id":"session-ide-1","cwd":"/extension/host"}"#)
        .assert()
        .success();
    let out = stdout_of(&prompt);
    assert!(
        out.contains("## Learnings"),
        "the project digest rides the hook, not identity-only: {out}"
    );
    assert!(contains_marid(&out), "persona rides too: {out}");
}

#[test]
fn kimi_acp_camelcase_session_id_keys_persona_per_session() {
    // Aliases are honored end to end: a payload carrying camelCase
    // `sessionId` must key the persona scheduler per session exactly like
    // snake_case `session_id` (the canonical alias list is shared by the
    // delivery layer, the scheduler, and the session-identity manager).
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let session_a = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"sessionId":"acp-a1"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&session_a)),
        "first camelCase session must inject FULL"
    );

    let session_b = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin(r#"{"sessionId":"acp-b2"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&session_b)),
        "a second camelCase session is a NEW session — it must get its own FULL"
    );
}

#[test]
fn kimi_acp_anonymous_sessions_each_get_identity() {
    // kimi-code under an IDE/ACP adapter fires hooks with EMPTY payloads — no
    // session id, no cwd. StateRoot manages session identity so every real
    // conversation gets its own FULL identity injection (the demo regression:
    // take two got no persona because every ACP session shared one anonymous
    // slot whose `started` flag was already set).
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    // Session one: start, then first prompt delivers FULL.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "kimi-code"])
        .write_stdin("{}")
        .assert()
        .success();
    let first = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin("{}")
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&first)),
        "session one first prompt must inject FULL"
    );

    // Same conversation: the next prompt does not repeat the FULL.
    let again = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin("{}")
        .assert()
        .success();
    assert!(
        !contains_marid(&stdout_of(&again)),
        "same session must not re-inject FULL"
    );

    // Session two (the next take): a fresh session_start rotates the managed
    // id, so this conversation gets its own FULL on its first prompt.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "kimi-code"])
        .write_stdin("{}")
        .assert()
        .success();
    let second = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "UserPromptSubmit", "--harness", "kimi-code"])
        .write_stdin("{}")
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&second)),
        "session two must get its own FULL — anonymous slots must not leak across sessions"
    );
}

#[test]
fn openclaw_prompt_build_injects_identity() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "before_prompt_build", "--harness", "openclaw"])
        .write_stdin(r#"{"session_id":"oc-1"}"#)
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&out)));
}

#[test]
fn compaction_reinjects_after_session_delivery() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"compact-1"}"#)
        .assert()
        .success();

    let compact = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "PreCompact", "--harness", "claude-code"])
        .write_stdin(r#"{"session_id":"compact-1"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&compact)),
        "compaction must re-inject identity"
    );
}

#[test]
fn legacy_hook_marker_suppresses_resume() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "claude", "--force"])
        .assert()
        .success();

    let ledger: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            project
                .path()
                .join(".stateroot/local/digest-delivery.v1.json"),
        )
        .expect("ledger"),
    )
    .expect("json");
    let fp = ledger["entries"][0]["content_fp"]
        .as_str()
        .expect("fp")
        .to_string();
    std::fs::remove_file(
        project
            .path()
            .join(".stateroot/local/digest-delivery.v1.json"),
    )
    .expect("remove ledger");
    // Same-breath timestamp: under the resume retry-debounce rule an older
    // migrated marker belongs to an earlier session and would redeliver.
    let delivered_at = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        project.path().join(".stateroot/hook-resume-delivered.json"),
        format!(
            r#"{{"harness":"claude-code","handoff_seq":0,"content_fp":"{fp}","delivered_at":"{delivered_at}"}}"#
        ),
    )
    .expect("legacy marker");

    let duplicate = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "claude"])
        .assert()
        .success();
    let out = stdout_of(&duplicate);
    assert!(out.contains("skipping duplicate"), "legacy migrate: {out}");
}

#[test]
fn sideragents_demo_both_chats_receive_marid_identity() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let skills = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "cursor"])
        .write_stdin(r#"{"conversation_id":"5d08e155-3828-403b-8a87-bf05871d083d"}"#)
        .assert()
        .success();
    let hi = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "SessionStart", "--harness", "cursor"])
        .write_stdin(r#"{"conversation_id":"5be521b7-ac2c-41f1-b2a7-676646ad3cb1"}"#)
        .assert()
        .success();

    let skills_out = stdout_of(&skills);
    let hi_out = stdout_of(&hi);
    assert!(
        contains_marid(&skills_out),
        "list-skills chat: {skills_out}"
    );
    assert!(contains_marid(&hi_out), "hi chat: {hi_out}");
    assert!(skills_out.contains("additional_context"));
    assert!(hi_out.contains("additional_context"));
}

#[test]
fn resume_without_handoff_dedupes_until_force() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let first = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "cursor"])
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&first)));

    let second = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "cursor"])
        .assert()
        .success();
    assert!(stdout_of(&second).contains("skipping duplicate"));

    let forced = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--harness", "cursor", "--force"])
        .assert()
        .success();
    assert!(contains_marid(&stdout_of(&forced)));
}

#[test]
fn pi_missed_session_start_recovers_on_first_prompt() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let prompt = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "before_agent_start", "--harness", "pi"])
        .write_stdin(r#"{"session_id":"pi-skills","prompt":"Can you list all of the skills that you have?"}"#)
        .assert()
        .success();
    let out = stdout_of(&prompt);
    assert!(
        contains_marid(&out),
        "missed session-start must recover on before_agent_start: {out}"
    );
}

#[test]
fn pi_session_start_prints_but_does_not_mark() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let start = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "session_start", "--harness", "pi"])
        .write_stdin(r#"{"session_id":"pi-1"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&start)),
        "session_start still prints (plugin discards stdout)"
    );

    let prompt = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "before_agent_start", "--harness", "pi"])
        .write_stdin(r#"{"session_id":"pi-1","prompt":"hello"}"#)
        .assert()
        .success();
    assert!(
        contains_marid(&stdout_of(&prompt)),
        "first prompt must still inject because session_start is not marked delivered"
    );
}

#[test]
fn pi_two_session_ids_are_independent() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    for id in ["pi-chat-a", "pi-chat-b"] {
        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .args(["hook", "before_agent_start", "--harness", "pi"])
            .write_stdin(format!(r#"{{"session_id":"{id}"}}"#))
            .assert()
            .success();
        let text = stdout_of(&out);
        assert!(contains_marid(&text), "{id}: {text}");
    }
}

#[test]
fn pi_demo_both_chats_receive_marid_identity() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let skills = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "before_agent_start", "--harness", "pi"])
        .write_stdin(
            r#"{"session_id":"5d08e155-3828-403b-8a87-bf05871d083d","prompt":"Can you list all of the skills that you have?"}"#,
        )
        .assert()
        .success();
    let hi = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["hook", "before_agent_start", "--harness", "pi"])
        .write_stdin(r#"{"session_id":"5be521b7-ac2c-41f1-b2a7-676646ad3cb1","prompt":"Hi"}"#)
        .assert()
        .success();

    let skills_out = stdout_of(&skills);
    let hi_out = stdout_of(&hi);
    assert!(
        contains_marid(&skills_out),
        "list-skills chat: {skills_out}"
    );
    assert!(contains_marid(&hi_out), "hi chat: {hi_out}");
}

// ---- Antigravity PreInvocation delivery (native contract) ------------------
//
// Antigravity fires SessionStart once per conversation and PreInvocation
// before EVERY model call (`invocationNum`, 0-indexed). The invocation counter
// is the host's model counter, not StateRoot's delivery state: a conversation
// StateRoot first observes at invocationNum > 0 (installed/attached mid-
// conversation, or a resumed conversation the ledger never saw) must still
// receive its one first delivery, and already-delivered conversations must
// stay silent without re-accepting the handoff.

/// Parse the native injectSteps envelope; None when stdout is not one.
fn antigravity_envelope(assert: &assert_cmd::assert::Assert) -> Option<String> {
    let text = stdout_of(assert);
    let parsed: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .map(str::to_string)
}

fn antigravity_preinvocation(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    conversation: &str,
    invocation_num: i64,
) -> assert_cmd::assert::Assert {
    stateroot(config_home, user_home, project)
        .args(["hook", "PreInvocation", "--harness", "antigravity"])
        .write_stdin(
            serde_json::json!({"conversationId": conversation, "invocationNum": invocation_num})
                .to_string(),
        )
        .assert()
        .success()
}

fn antigravity_session_start(
    config_home: &Path,
    user_home: &Path,
    project: &Path,
    conversation: &str,
) -> assert_cmd::assert::Assert {
    stateroot(config_home, user_home, project)
        .args(["hook", "SessionStart", "--harness", "antigravity"])
        .write_stdin(serde_json::json!({"conversationId": conversation}).to_string())
        .assert()
        .success()
}

fn ledger_delivery_count(project: &Path, conversation: &str) -> usize {
    let ledger: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(project.join(".stateroot/local/digest-delivery.v1.json"))
            .expect("ledger"),
    )
    .expect("json");
    ledger["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter(|entry| entry["session_id"] == serde_json::json!(conversation))
        .count()
}

#[test]
fn antigravity_session_start_and_first_preinvocation_deliver_native_envelope() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    // Real SessionStart (no invocationNum): the documented boundary.
    let start = antigravity_session_start(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-start",
    );
    let text = antigravity_envelope(&start).expect("SessionStart injectSteps envelope");
    assert!(contains_marid(&text), "SessionStart identity: {text}");

    // Legacy SessionStart-less hosts open with PreInvocation invocationNum 0.
    let zero = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-zero",
        0,
    );
    let text = antigravity_envelope(&zero).expect("invocationNum 0 injectSteps envelope");
    assert!(contains_marid(&text), "invocationNum 0 identity: {text}");
}

#[test]
fn antigravity_late_attach_mid_turn_preinvocation_delivers_once() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    // StateRoot attached after invocation 0: the first hook StateRoot ever
    // observes for this conversation already carries invocationNum 3.
    let first = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-late",
        3,
    );
    let text = antigravity_envelope(&first)
        .expect("first-seen conversation must deliver even at invocationNum 3");
    assert!(contains_marid(&text), "late-attach identity: {text}");

    // Ordinary repeats of the same conversation stay silent — no duplicate
    // first-delivery context, no handoff re-acceptance.
    for n in [4, 9] {
        let repeat = antigravity_preinvocation(
            config_home.path(),
            user_home.path(),
            project.path(),
            "conv-late",
            n,
        );
        let out = stdout_of(&repeat);
        assert!(
            out.trim().is_empty(),
            "repeat invocationNum {n} must be silent: {out}"
        );
    }
    // A duplicate SessionStart for the delivered conversation stays silent too.
    let dup = antigravity_session_start(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-late",
    );
    let out = stdout_of(&dup);
    assert!(
        out.trim().is_empty(),
        "duplicate SessionStart must be silent: {out}"
    );

    // The delivery ledger recorded exactly one delivery for the conversation.
    assert_eq!(ledger_delivery_count(project.path(), "conv-late"), 1);

    // A genuinely new conversation id first observed mid-turn is independent:
    // it has no delivery state and must receive its own first delivery.
    let other = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-other",
        7,
    );
    let text = antigravity_envelope(&other).expect("new conversation id delivers");
    assert!(contains_marid(&text), "new conversation identity: {text}");
    assert_eq!(ledger_delivery_count(project.path(), "conv-other"), 1);
    assert_eq!(ledger_delivery_count(project.path(), "conv-late"), 1);
}

#[test]
fn antigravity_identity_change_redelivers_mid_conversation() {
    let config_home = tempfile::tempdir().expect("config");
    let user_home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    seed_marid(config_home.path(), user_home.path());
    init_project(config_home.path(), user_home.path(), project.path());

    let first = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-change",
        0,
    );
    assert!(antigravity_envelope(&first).is_some());

    // Identity changed after the first delivery: a later model invocation
    // must re-deliver — model-call count never suppresses pending identity.
    std::fs::write(
        config_home.path().join("persona.md"),
        "## Working relationship\n\nYou are Yinyue now.\n",
    )
    .expect("persona change");
    let changed = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-change",
        7,
    );
    let text = antigravity_envelope(&changed)
        .expect("changed identity must re-deliver at invocationNum 7");
    assert!(text.contains("You are Yinyue now."), "new identity: {text}");

    // Settled again: the next ordinary repeat is silent.
    let repeat = antigravity_preinvocation(
        config_home.path(),
        user_home.path(),
        project.path(),
        "conv-change",
        8,
    );
    let out = stdout_of(&repeat);
    assert!(
        out.trim().is_empty(),
        "post-redelivery repeat must be silent: {out}"
    );
}

#[test]
fn constrained_handoffs_keep_work_inline_and_continue_the_exact_capture() {
    let (config, home) = support::homes();
    let project = tempfile::Builder::new()
        .prefix("project with spaces ")
        .tempdir()
        .expect("project");
    let other = tempfile::tempdir().expect("unrelated directory");
    seed_marid(config.path(), home.path());
    init_project(config.path(), home.path(), project.path());
    let cli = || stateroot(config.path(), home.path(), project.path());
    let older_constraint =
        "Only merge main into the cloud branch because private code must stay there.";
    let summary = format!(
        "Rejected approach: back-merge moves cloud-only code.\n{}\n{older_constraint}",
        "Evidence includes quotes \" and 中文 🧭. ".repeat(350)
    );
    cli()
        .args([
            "handoff",
            "write",
            "--from",
            "dsh",
            "--no-plan",
            "--objective",
            "Verify and continue the cloud sync",
            "--task",
            "Check the merge direction",
            "--context-summary",
            &summary,
            "--next",
            "Inspect the recorded source root",
        ])
        .assert()
        .success();

    let hook = |harness: &str, event: &str, session: &str| {
        // An IDE can run the hook outside the checkout named in its payload.
        let mut cmd = stateroot(config.path(), home.path(), other.path());
        if harness == "codex" {
            cmd.env("CODEX_HOME", home.path().join(".codex"));
        }
        let result = cmd
            .args(["hook", event, "--harness", harness])
            .write_stdin(serde_json::json!({"session_id":session,"cwd":project.path()}).to_string())
            .assert()
            .success();
        stdout_of(&result)
    };
    let context = |out: &str| {
        serde_json::from_str::<serde_json::Value>(out).unwrap()["hookSpecificOutput"]
            ["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let claude = context(&hook("claude-code", "SessionStart", "claude-session"));
    let checkout = |notice: &str| {
        let (_, tail) = notice.rsplit_once(" with working directory ").unwrap();
        serde_json::Deserializer::from_str(tail)
            .into_iter::<std::path::PathBuf>()
            .next()
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        checkout(&claude).canonicalize().unwrap(),
        project.path().canonicalize().unwrap()
    );
    assert!(claude.encode_utf16().count() <= 10_000);
    assert!(claude.contains("Check the merge direction"));
    assert!(contains_marid(&claude));
    assert!(claude.contains("Before acting, read required pages"));
    assert!(hook("claude-code", "SessionStart", "claude-session")
        .trim()
        .is_empty());

    let codex_home = home.path().join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    let config_path = codex_home.join("hooks.json");
    let write_limit = |limit| {
        std::fs::write(
            &config_path,
            serde_json::json!({
                "hooks": {"SessionStart": [{"hooks":[{"type":"command",
                "command":"stateroot hook session_start --harness codex",
                "additionalContextLimit":limit}]}]}
            })
            .to_string(),
        )
        .unwrap();
    };
    write_limit(512);
    let codex = context(&hook("codex", "SessionStart", "codex-session"));
    assert!(codex.len() <= 2_048);
    assert!(codex.contains("Before acting, read required pages"));
    write_limit(30);
    let compact = context(&hook("codex", "SessionStart", "codex-tiny"));
    assert!(compact.len() <= 120);
    assert!(compact.starts_with("stateroot resume --continuation "));
    let path = codex_home.join("rollout-test.jsonl");
    std::fs::write(&path, serde_json::json!({"type":"session_meta",
        "payload":{"id":"legacy-session","originator":"codex_exec","cli_version":"0.149.1","cwd":project.path()}}).to_string()).unwrap();
    std::fs::remove_file(&config_path).unwrap();
    let legacy_start = cli()
        .env("CODEX_HOME", &codex_home)
        .args(["hook", "SessionStart", "--harness", "codex"])
        .write_stdin(
            serde_json::json!({"session_id":"legacy-session","cwd":project.path(),
            "source":"startup","transcript_path":path})
            .to_string(),
        )
        .assert()
        .success();
    assert!(context(&stdout_of(&legacy_start)).contains(older_constraint));
    assert!(!context(&stdout_of(&legacy_start)).contains("--continuation"));

    write_limit(0);
    let unlimited = context(&hook("codex", "SessionStart", "codex-unlimited"));
    assert!(unlimited.contains(older_constraint));
    assert!(!unlimited.contains("--continuation"));
    let dsh = hook("dsh", "session_start", "dsh-session");
    assert!(dsh.contains(older_constraint));
    assert!(!dsh.contains("--continuation"));

    let ids: Vec<_> = [&claude, &codex]
        .iter()
        .map(|out| {
            out.split_once("--continuation ")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
    cli()
        .args([
            "handoff",
            "write",
            "--from",
            "dsh",
            "--no-plan",
            "--objective",
            "NEW_REVISION_CANARY",
            "--context-summary",
            "Different work now",
        ])
        .assert()
        .success();
    for (id, notice) in ids.into_iter().zip([&claude, &codex]) {
        let mut delivered = String::new();
        let mut cwd = checkout(notice);
        let missing = stateroot(config.path(), home.path(), other.path())
            .args(["resume", "--continuation", id, "--page", "1"])
            .assert()
            .failure();
        let error = String::from_utf8_lossy(&missing.get_output().stderr);
        assert!(error.contains("stop paging this delivery"), "{error}");
        for page in 1..10 {
            let output = stateroot(config.path(), home.path(), &cwd)
                .args(["resume", "--continuation", id, "--page", &page.to_string()])
                .assert()
                .success();
            let text = stdout_of(&output);
            assert!(text.len() <= 8_400);
            assert!(!text.contains("NEW_REVISION_CANARY"));
            delivered.push_str(&text);
            if !text.contains("Required next page") {
                break;
            }
            cwd = checkout(&text);
        }
        assert!(delivered.contains(older_constraint));
        cli()
            .args(["resume", "--continuation", id, "--page", "999"])
            .assert()
            .failure();
    }
}
