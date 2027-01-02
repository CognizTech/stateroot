//! `stateroot delegate` tests — async-only contract: spawn records `running`
//! and exits; the detached worker finalizes; list/status/digest observe.
//! Hermetic homes plus a fake harness CLI on PATH (mirrors the init_seed
//! auto-backend fixture; zero real harnesses, zero network).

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
    cmd.env_remove("STATEROOT_DELEGATION_DEPTH")
        .env_remove("STATEROOT_DELEGATION_MAX_DEPTH");
    cmd.env_remove("CODEX_THREAD_ID");
    cmd
}

/// Temp `bin/` holding an executable fake `claude`; returns (dir, PATH) so the
/// caller can scope the fixture's lifetime and prepend it to PATH.
#[cfg(unix)]
fn fake_claude(body: &str) -> (tempfile::TempDir, String) {
    fake_bin(&[("claude", body)])
}

/// Temp `bin/` holding the named executables; returns (dir, PATH) where the
/// fixture dir is prepended to the host PATH.
#[cfg(unix)]
fn fake_bin(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let (bin, path) = write_fakes(files);
    let path = format!("{}:{}", bin.path().display(), path);
    (bin, path)
}

/// Like [`fake_bin`], but the returned PATH holds ONLY the fixture plus the
/// system tool dirs. Command Code fixtures need this: this machine has the real
/// `command-code`/`cmdc` installed, which would otherwise satisfy the fixture.
#[cfg(unix)]
fn fake_isolated_bin(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let (bin, _) = write_fakes(files);
    let path = hermetic_path(bin.path());
    (bin, path)
}

#[cfg(unix)]
fn write_fakes(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = tempfile::tempdir().expect("bin");
    for (name, body) in files {
        let fake = bin.path().join(name);
        std::fs::write(&fake, body).expect("fake harness");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let host = std::env::var("PATH").expect("PATH");
    (bin, host)
}

/// PATH with the fixture dir plus the system tool dirs ONLY.
#[cfg(unix)]
fn hermetic_path(bin: &Path) -> String {
    format!("{}:/usr/bin:/bin", bin.display())
}

fn delegations(project: &Path) -> std::path::PathBuf {
    project.join(".stateroot/delegations")
}

#[cfg(unix)] // all call sites are unix-gated fixture tests (windows clippy: dead code)
fn read_records(project: &Path) -> Vec<serde_json::Value> {
    let dir = delegations(project);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect()
}

/// Poll the store until one record carries a final outcome (the worker is
/// detached — completion is observed, never blocked on in the CLI itself).
#[cfg(unix)] // all call sites are unix-gated fixture tests (windows clippy: dead code)
fn wait_for_outcome(project: &Path, secs: u64) -> serde_json::Value {
    for _ in 0..(secs * 10) {
        if let Some(record) = read_records(project)
            .into_iter()
            .find(|r| r.get("outcome").is_some())
        {
            return record;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("delegation did not complete within {secs}s");
}

#[cfg(unix)]
#[test]
fn finished_delegate_notifies_only_its_registered_parent() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mailbox = Mailbox::open(project.path()).unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let parent = mailbox.join("codex", &session).unwrap();
    let other = mailbox
        .join("codex", &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let (_fixture, path) = fake_claude("#!/bin/sh\ntest -z \"$CODEX_THREAD_ID\" || exit 9\nprintf '%s\\n' 'private worker output'\n");
    stateroot(config.path(), user.path(), project.path())
        .env("PATH", &path)
        .env("CODEX_THREAD_ID", &session)
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "finish the child task",
            "--key",
            "parent-notice",
        ])
        .assert()
        .success();
    let outcome = wait_for_outcome(project.path(), 35);
    assert_eq!(outcome["outcome"], "completed");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let notices = loop {
        let pending = mailbox.inbox(&parent, 2).unwrap();
        if !pending.is_empty() {
            break pending;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "parent inbox did not receive completion"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].from.harness, "stateroot");
    assert!(notices[0].one_way);
    assert!(notices[0]
        .text
        .contains("Delegation parent-notice (attempt 1) finished with status completed."));
    assert!(notices[0]
        .text
        .contains(outcome["outcome_root"].as_str().unwrap()));
    assert!(!notices[0].text.contains("private worker output"));
    assert!(mailbox.inbox(&other, 2).unwrap().is_empty());
    assert!(mailbox
        .peers()
        .unwrap()
        .iter()
        .all(|p| p.harness == "codex"));

    let payload = serde_json::json!({"session_id": session, "cwd": project.path()});
    let hook = |event: &str| {
        let output = stateroot(config.path(), user.path(), project.path())
            .args(["hook", event, "--harness", "codex"])
            .write_stdin(payload.to_string())
            .assert()
            .success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    };
    let thread = &notices[0].thread;
    assert!(!hook("PostToolUse").contains(thread));
    assert!(hook("UserPromptSubmit").contains(thread));
    assert!(!hook("UserPromptSubmit").contains(thread));
    assert!(mailbox.thread(thread).unwrap().question.presented);
}

#[cfg(unix)]
#[test]
fn tool_result_receipts_bind_each_delegate_to_its_own_native_parent() {
    use serde_json::{json, Value};
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mailbox = Mailbox::open(project.path()).unwrap();
    let pi = mailbox.join("pi", "pi-parent").unwrap();
    let cursor = mailbox.join("cursor", "cursor-parent").unwrap();
    let (_fixture, path) = fake_claude("#!/bin/sh\nprintf 'worker done\\n'\n");
    let command = || stateroot(config.path(), user.path(), project.path());
    let spawn = |key: &str, json: bool| {
        let mut cmd = command();
        cmd.env("PATH", &path).args([
            "delegate", "--to", "claude", "--task", "finish", "--key", key,
        ]);
        if json {
            cmd.arg("--json");
        }
        String::from_utf8(cmd.assert().success().get_output().stdout.clone()).unwrap()
    };
    let hook = |event: &str, harness: &str, payload: &Value| {
        command()
            .args(["hook", event, "--harness", harness])
            .write_stdin(payload.to_string())
            .assert()
            .success();
    };
    let first = spawn("pi-delegation", true);
    let json: Value = serde_json::from_str(&first).unwrap();
    let pi_receipt = uuid::Uuid::parse_str(json["launch_receipt"].as_str().unwrap()).unwrap();
    let second = spawn("cursor-delegation", false);
    let cursor_receipt = second
        .lines()
        .find_map(|line| line.strip_prefix("StateRoot delegation receipt: "))
        .and_then(|value| uuid::Uuid::parse_str(value).ok())
        .unwrap();
    let outcome = wait_for_outcome(project.path(), 35);
    assert_eq!(outcome["outcome"], "completed");

    let output = json!([{"type": "text", "text": first}]);
    hook(
        "tool_result",
        "pi",
        &json!({"cwd": project.path(), "output": output}),
    );
    hook(
        "beforeSubmitPrompt",
        "cursor",
        &json!({"workspace_roots": [project.path()], "conversation_id": cursor.session, "output": output}),
    );
    assert!(mailbox.inbox(&pi, 1).unwrap().is_empty());
    assert!(mailbox.inbox(&cursor, 1).unwrap().is_empty());

    hook(
        "tool_result",
        "pi",
        &json!({"cwd": project.path(), "session_id": pi.session, "output": output}),
    );
    hook(
        "postToolUse",
        "cursor",
        &json!({"workspace_roots": [project.path()], "conversation_id": cursor.session,
                "tool_output": json!({"stdout": second, "exitCode": 0}).to_string()}),
    );
    // A replay addressed to another conversation cannot redirect the binding.
    hook(
        "postToolUse",
        "cursor",
        &json!({"workspace_roots": [project.path()], "conversation_id": cursor.session, "output": output}),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    for (parent, key, receipt) in [
        (&pi, "pi-delegation", pi_receipt),
        (&cursor, "cursor-delegation", cursor_receipt),
    ] {
        let thread = format!("{}@{}", receipt.simple(), parent.address);
        let message = loop {
            if let Ok(exchange) = mailbox.thread(&thread) {
                break exchange.question.message;
            }
            assert!(std::time::Instant::now() < deadline, "no notice for {key}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(message.to, parent.address);
        assert!(message.text.contains(&format!("Delegation {key} ")));
        assert!(message.text.contains("Retained outcome root "));
        assert!(message.one_way);
    }
    let replay = format!("{}@{}", pi_receipt.simple(), cursor.address);
    assert!(mailbox.thread(&replay).is_err());
}

#[cfg(unix)]
#[test]
fn delegate_accepts_the_exact_parent_address_without_a_native_hook() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mailbox = Mailbox::open(project.path()).unwrap();
    let parent = mailbox.join("claude-code", "claude-parent").unwrap();
    let (_fixture, path) = fake_claude("#!/bin/sh\nexit 7\n");
    let launch = |address: &str| {
        let mut cmd = stateroot(config.path(), user.path(), project.path());
        cmd.env("PATH", &path).args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "fail",
            "--key",
            "explicit-parent",
            "--as",
            address,
        ]);
        cmd
    };
    launch("0123456789abcdef0123456789abcdef")
        .assert()
        .failure();
    assert!(read_records(project.path()).is_empty());
    launch(&parent.address).assert().success();
    let record = wait_for_outcome(project.path(), 35);
    assert_eq!(record["outcome"], "failed");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if let Some(notice) = mailbox.inbox(&parent, 1).unwrap().first() {
            assert!(notice
                .text
                .contains("explicit-parent (attempt 1) finished with status failed"));
            assert!(notice.text.contains("Exit code 7."));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no failure notice");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn spawn_returns_immediately_and_worker_completes() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    // The worker waits on a sentinel file instead of sleeping: the "running"
    // observation window below is exactly as long as the test needs — no
    // sleep to out-race on a loaded WSL/DrvFs host. (Worker cwd = project.)
    let (_bin, path) = fake_claude(
        "#!/bin/sh\nwhile [ ! -f .stateroot-delegate-test-go ]; do sleep 0.2; done\necho 'conclusion: parser wired'\n",
    );

    // The spawn path exits 0 immediately with a running record.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "slow build"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("running in background (pid "),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("observe: `stateroot delegate status"),
        "stdout: {stdout}"
    );

    // The record the parent wrote before exiting: running, with a pid.
    let records = read_records(project.path());
    assert_eq!(records.len(), 1, "records: {records:?}");
    let record = &records[0];
    assert_eq!(record["status"], "running");
    assert!(record["pid"].as_u64().expect("pid") > 0);
    let id = record["id"].as_str().expect("id").to_string();
    let log_rel = record["log"].as_str().expect("log").to_string();

    // Release the worker, then it finalizes: outcome, exit code, log body,
    // episodic lineage. The 60s window only pays out on failure.
    std::fs::write(project.path().join(".stateroot-delegate-test-go"), b"go").expect("sentinel");
    let record = wait_for_outcome(project.path(), 60);
    assert_eq!(record["outcome"], "completed");
    assert_eq!(record["exit_code"], 0);
    assert!(record.get("status").is_none(), "status replaced by outcome");
    // The worker publishes its outcome before appending episodic lineage.
    // Observe that final write before inspecting all of the worker's artifacts.
    let episodic_path = project.path().join(".stateroot/memories/episodic.jsonl");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let episodic = loop {
        let contents = std::fs::read_to_string(&episodic_path).expect("episodic");
        if contents.contains("delegated to claude: slow build → completed")
            || std::time::Instant::now() >= deadline
        {
            break contents;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(
        episodic.contains("delegated to claude: slow build → completed"),
        "episodic: {episodic}"
    );
    let log = std::fs::read_to_string(project.path().join(&log_rel)).expect("log");
    assert!(log.contains("conclusion: parser wired"), "log: {log}");
    assert!(log.contains("--- stdout ---"), "log: {log}");

    // status <id> shows the record + the tail; list shows the outcome.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "status", &id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("· completed"), "stdout: {stdout}");
    assert!(
        stdout.contains("conclusion: parser wired"),
        "stdout: {stdout}"
    );
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("claude · completed · slow build"),
        "stdout: {stdout}"
    );

    // Completions surface in the digest.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("## Recent Delegations"), "digest: {stdout}");
    assert!(
        stdout.contains("claude · completed · slow build"),
        "digest: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn live_harness_output_is_written_before_delegation_finishes() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude(
        "#!/bin/sh\necho 'live: agent started'\necho 'live: diagnostic' >&2\nwhile [ ! -f .stateroot-delegate-test-go ]; do sleep 0.1; done\necho finished\n",
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "stream"])
        .assert()
        .success();
    let record = read_records(project.path())
        .into_iter()
        .next()
        .expect("record");
    let log = project.path().join(record["log"].as_str().expect("log"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("live: agent started")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "live output never reached log"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        record.get("outcome").is_none(),
        "worker must still be running"
    );
    std::fs::write(project.path().join(".stateroot-delegate-test-go"), b"go").expect("release");
    assert_eq!(wait_for_outcome(project.path(), 20)["outcome"], "completed");
}

#[cfg(unix)]
#[test]
fn status_shows_a_bounded_log_tail() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude("#!/bin/sh\nhead -c 20480 /dev/zero | tr '\\0' 'x'\n");

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "flood"])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 20);
    assert_eq!(record["outcome"], "completed");
    let id = record["id"].as_str().expect("id");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "status", id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let full_run = "x".repeat(20_000);
    assert!(
        !stdout.contains(&full_run),
        "the status tail is bounded, never the full flood"
    );
    assert!(
        stdout.contains(&"x".repeat(500)),
        "the tail still shows the end of the flood"
    );
    let log_rel = record["log"].as_str().expect("log");
    let log_len = std::fs::read_to_string(project.path().join(log_rel))
        .expect("log")
        .len();
    assert!(
        stdout.len() < log_len,
        "status output ({}) is smaller than the full log ({log_len})",
        stdout.len()
    );
}

#[cfg(unix)]
#[test]
fn failed_children_record_failed_and_the_spawn_still_exits_zero() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) =
        fake_claude("#!/bin/sh\necho 'partial answer'\necho 'boom went wrong' >&2\nexit 3\n");

    // Async contract: the SPAWN exits 0 even when the child will fail.
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "fail on purpose"])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 20);
    assert_eq!(record["outcome"], "failed");
    assert_eq!(record["exit_code"], 3);

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("· failed ·"), "stdout: {stdout}");
    let id = record["id"].as_str().expect("id");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "status", id])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("boom went wrong"),
        "stderr in tail: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn list_does_not_reap_an_unqualified_legacy_pid() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // A running record whose pid cannot be alive (worker died pre-outcome).
    let dir = delegations(project.path());
    std::fs::create_dir_all(&dir).expect("mkdir");
    let record = serde_json::json!({
        "schema_version": "stateroot.delegation.v1",
        "id": "2026-08-26T00-00-00Z-claude",
        "ts": "2026-08-26T00:00:00Z",
        "depth": 0,
        "harness": "claude",
        "task": "never finishes",
        "command": "claude",
        "status": "running",
        "pid": 4_000_000u32,
        "log": ".stateroot/delegations/2026-08-26T00-00-00Z-claude-d0.log",
    });
    std::fs::write(
        dir.join("2026-08-26T00-00-00Z-claude.json"),
        serde_json::to_string_pretty(&record).expect("json"),
    )
    .expect("record");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("· unknown ·"), "stdout: {stdout}");
    // A legacy PID may belong to Windows while this reader is on WSL.
    let records = read_records(project.path());
    assert!(records[0].get("outcome").is_none());
    assert_eq!(records[0]["status"], "running");
}

#[cfg(unix)]
#[test]
fn delegate_refuses_past_the_depth_cap_without_spawning() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let marker = project.path().join("spawned.marker");
    let (_bin, path) = fake_claude("#!/bin/sh\ntouch \"$MARKER\"\necho spawned\n");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .env("STATEROOT_DELEGATION_DEPTH", "2")
        .env("STATEROOT_DELEGATION_MAX_DEPTH", "2")
        .env("MARKER", &marker)
        .args(["delegate", "--to", "claude", "--task", "recurse"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("delegation depth cap reached"),
        "stderr: {stderr}"
    );
    assert!(!marker.exists(), "nothing may spawn past the cap");
    assert!(
        !delegations(project.path()).exists(),
        "a refused delegation writes no records"
    );
}

#[cfg(unix)]
#[test]
fn delegate_to_copilot_spawns_and_completes() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    // Fake `copilot` CLI on PATH, echoing its argv so the template is proven.
    let bin = tempfile::tempdir().expect("bin");
    let fake = bin.path().join("copilot");
    std::fs::write(
        &fake,
        "#!/bin/sh\nprintf '%s\\n' \"copilot argv: $*\"\necho 'copilot conclusion'\n",
    )
    .expect("fake copilot");
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod");
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").expect("PATH")
    );

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "copilot",
            "--task",
            "summarize the diff",
        ])
        .assert()
        .success();

    let record = wait_for_outcome(project.path(), 60);
    assert_eq!(record["outcome"], "completed");
    assert_eq!(record["exit_code"], 0);
    let log_rel = record["log"].as_str().expect("log").to_string();
    let log = std::fs::read_to_string(project.path().join(&log_rel)).expect("log");
    // Append-only log fds (open_log_append) keep the worker's late writes
    // from overwriting finalize's sections even under sweep load.
    assert!(log.contains("--allow-all-tools"), "log: {log}");
    assert!(log.contains("--prompt="), "log: {log}");
    assert!(log.contains("copilot conclusion"), "log: {log}");
}

#[test]
fn delegate_rejects_non_cli_and_unknown_harnesses() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // cursor is handoff_only — a clear error, not a fake launch.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "--to", "cursor", "--task", "draw the owl"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("harness 'cursor' has no CLI delegation"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("cli-mode harnesses:"), "stderr: {stderr}");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "--to", "bogus", "--task", "draw the owl"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("unknown harness 'bogus'"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("cli-mode harnesses:"), "stderr: {stderr}");
    assert!(
        !delegations(project.path()).exists(),
        "refusals write no records"
    );
}

#[test]
fn digest_section_stays_absent_without_delegations() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["resume", "--force"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        !stdout.contains("## Recent Delegations"),
        "no section when the store is empty: {stdout}"
    );

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "list"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("no delegations recorded"),
        "stdout: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn same_key_never_double_spawns() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude(
        "#!/bin/sh\nwhile [ ! -f .stateroot-delegate-test-go ]; do sleep 0.2; done\necho done\n",
    );

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "t", "--key", "k1"])
        .assert()
        .success();
    // Same key while the worker is alive: re-attach, never a second spawn.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "t", "--key", "k1"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("already running"), "stdout: {stdout}");
    assert!(stdout.contains("no double-spawn"), "stdout: {stdout}");
    assert_eq!(read_records(project.path()).len(), 1, "one record only");

    // Same key after a terminal outcome is a hard error, not a respawn.
    std::fs::write(project.path().join(".stateroot-delegate-test-go"), b"go").expect("sentinel");
    let record = wait_for_outcome(project.path(), 60);
    assert_eq!(record["outcome"], "completed");
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "t", "--key", "k1"])
        .assert()
        .failure();
}

#[cfg(unix)]
#[test]
fn failed_key_retries_with_same_identity_and_preserves_attempt_history() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude("#!/bin/sh\necho transient failure >&2\nexit 1\n");

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate", "--to", "claude", "--task", "t", "--key", "retry-k1",
        ])
        .assert()
        .success();
    let first = wait_for_outcome(project.path(), 60);
    assert_eq!(first["outcome"], "failed");
    assert!(
        first["outcome_root"].is_string(),
        "terminal failure must expose its captured root before an immediate retry: {first}"
    );

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate", "--to", "claude", "--task", "t", "--key", "retry-k1",
        ])
        .assert()
        .success();
    let retried = wait_for_outcome(project.path(), 60);
    assert_eq!(retried["outcome"], "failed");
    assert_eq!(retried["attempt"], 2);
    assert_eq!(retried["retries"][0]["attempt"], 1);
    assert!(first["worker_launch"].is_string());
    assert_eq!(
        retried["retries"][0]["worker_launch"],
        first["worker_launch"]
    );
    assert_ne!(retried["worker_launch"], first["worker_launch"]);
    assert_eq!(retried["retries"][0]["outcome"], "failed");
    assert_eq!(
        read_records(project.path()).len(),
        1,
        "same key keeps one record"
    );
}

#[cfg(unix)]
#[test]
fn terminal_record_with_a_recycled_pid_still_retries() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude("#!/bin/sh\necho transient failure >&2\nexit 1\n");

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate", "--to", "claude", "--task", "t", "--key", "k-pid",
        ])
        .assert()
        .success();
    let first = wait_for_outcome(project.path(), 60);
    assert_eq!(first["outcome"], "failed");

    // Simulate pid recycling: the terminal record's dead worker pid now
    // belongs to a live, unrelated process (this test process itself).
    let dir = delegations(project.path());
    let record_path = std::fs::read_dir(&dir)
        .expect("delegations")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "json"))
        .expect("record file");
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record_path).expect("record"))
            .expect("json");
    record["pid"] = serde_json::json!(std::process::id());
    std::fs::write(
        &record_path,
        serde_json::to_string_pretty(&record).expect("write"),
    )
    .expect("rewrite");

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate", "--to", "claude", "--task", "t", "--key", "k-pid",
        ])
        .assert()
        .success();
    let retried = wait_for_outcome(project.path(), 60);
    assert_eq!(
        retried["attempt"],
        serde_json::json!(2),
        "a terminal record must retry regardless of pid liveliness"
    );
}

#[cfg(unix)]
#[test]
fn cancel_is_two_phase_and_records_cancelled_with_root() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude(
        "#!/bin/sh\nwhile [ ! -f .stateroot-delegate-test-go ]; do sleep 0.2; done\necho done\n",
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "claude", "--task", "t", "--key", "k2"])
        .assert()
        .success();

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "cancel", "k2"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("cancelled_with_root"), "stdout: {stdout}");

    let records = read_records(project.path());
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["outcome"], "cancelled_with_root");
    assert_eq!(
        record["cancel_confirmed"], true,
        "cancellation record: {record}"
    );
    assert!(
        record
            .get("outcome_root")
            .and_then(|v| v.as_str())
            .is_some(),
        "partial capture must land before the terminal record: {record:?}"
    );
    let events: Vec<&str> = record["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter_map(|e| e["event"].as_str())
        .collect();
    assert!(events.contains(&"spawn"), "{events:?}");
    assert!(events.contains(&"cancel-requested"), "{events:?}");
    assert!(events.contains(&"cancel-confirmed"), "{events:?}");

    // Second cancel reports the terminal state, changes nothing.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "cancel", "k2"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("already cancelled_with_root"),
        "stdout: {stdout}"
    );
    // Let the orphaned fake harness exit so the tempdir cleans up.
    std::fs::write(project.path().join(".stateroot-delegate-test-go"), b"go").expect("sentinel");
}

#[cfg(unix)]
#[test]
fn worktree_runs_there_and_the_record_stays_with_the_caller() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    // A REAL fork worktree (6B validation requires fork context + record).
    std::fs::write(project.path().join("seed.txt"), "seed\n").expect("seed");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .arg("snap")
        .assert()
        .success();
    let root_line = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let root_hash = root_line
        .split_whitespace()
        .find(|t| t.len() >= 12 && t.chars().all(|c| c.is_ascii_hexdigit()))
        .expect("root hash in snap output")
        .to_string();
    let worktree = tempfile::tempdir().expect("worktree parent");
    let wt_path = worktree.path().join("checkout");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["fork", &root_hash, "--worktree", &wt_path.to_string_lossy()])
        .assert()
        .success();
    let (_bin, path) = fake_claude("#!/bin/sh\necho ran-in-$(pwd)\n");

    // A worktree without .stateroot is rejected up front.
    let plain = tempfile::tempdir().expect("plain");
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "t",
            "--worktree",
            &plain.path().to_string_lossy(),
        ])
        .assert()
        .failure();

    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "t",
            "--worktree",
            &wt_path.to_string_lossy(),
            "--key",
            "k3",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 60);
    assert_eq!(record["outcome"], "completed");
    assert_eq!(
        record["worktree"].as_str().expect("worktree field"),
        wt_path.to_string_lossy().as_ref()
    );
    // The worker ran IN the worktree: the fake harness's pwd is in the log.
    let log = std::fs::read_to_string(
        project
            .path()
            .join(record["log"].as_str().expect("log rel")),
    )
    .expect("log");
    assert!(
        log.contains(&format!("ran-in-{}", wt_path.display())),
        "worker did not run in the worktree: {log}"
    );
    // The record lives with the CALLER, not the worktree.
    assert!(
        read_records(&wt_path).is_empty(),
        "worktree must not own the delegation record"
    );
}

#[cfg(unix)]
fn pid_alive_unix(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if matches!(
            stat.rsplit_once(") ")
                .and_then(|(_, fields)| fields.chars().next()),
            Some('Z' | 'X')
        ) {
            return false;
        }
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(unix)]
#[test]
fn cancel_kills_the_harness_process_tree_not_just_the_worker() {
    // Repair-plan F1 fixture (audit): `delegate cancel` that stops only the
    // worker leaves the actual harness child running orphaned — a false
    // cancellation. The whole process tree must be verified dead.
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let (_bin, path) = fake_claude(
        "#!/bin/sh\necho $$ > .stateroot-grandchild-pid\nwhile [ ! -f .stateroot-delegate-test-go ]; do sleep 0.2; done\necho done\n",
    );
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate", "--to", "claude", "--task", "t", "--key", "k-tree",
        ])
        .assert()
        .success();

    // Wait for the harness grandchild to write its pid.
    let mut grandchild = 0u32;
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(project.path().join(".stateroot-grandchild-pid"))
        {
            if let Ok(pid) = text.trim().parse::<u32>() {
                grandchild = pid;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(grandchild != 0, "harness never wrote its pid");
    assert!(pid_alive_unix(grandchild), "fixture sanity: child alive");

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "cancel", "k-tree"])
        .assert()
        .success();

    assert!(
        !pid_alive_unix(grandchild),
        "cancel reported success but harness child {grandchild} is still running"
    );

    // Cleanup in case the assertion above failed (leave no orphan behind).
    let _ = std::process::Command::new("kill")
        .args(["-9", &grandchild.to_string()])
        .status();
    std::fs::write(project.path().join(".stateroot-delegate-test-go"), b"go").expect("sentinel");
}

#[cfg(unix)]
#[test]
fn plan_delegation_provisions_one_claimed_fork_worktree() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::write(project.path().join("work.txt"), "base\n").expect("work");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["snap", "--reason", "base"])
        .assert()
        .success();
    let plan_file = project.path().join("parallel.md");
    std::fs::write(&plan_file, "# Parallel work\n\nDo the work.\n").expect("plan");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "record", "--file", &plan_file.to_string_lossy()])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let plan_id = stdout
        .split_whitespace()
        .nth(2)
        .expect("plan id")
        .to_string();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "approve", &plan_id])
        .assert()
        .success();
    let (_bin, path) = fake_isolated_bin(&[
        (
            "claude",
            "#!/bin/sh\nwhile [ ! -f .go ]; do sleep 0.2; done\nexit 1\n",
        ),
        (
            "command-code",
            "#!/bin/sh\ntest -f .go || exit 1\nprintf 'done\n' > delegated.txt\n",
        ),
    ]);
    let targets = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "targets", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&targets.get_output().stdout).unwrap();
    assert_eq!(report["schema_version"], "stateroot.delegation-targets.v1");
    let rows = report["targets"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|row| row["id"] == "commandcode" && row["available"] == true));
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--plan", &plan_id, "--to", "claude", "--json"])
        .assert()
        .success();
    let envelope: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("delegate envelope");
    let record = read_records(project.path())
        .into_iter()
        .next()
        .expect("record");
    assert_eq!(record["plan_id"], plan_id);
    let fork_id = record["fork_id"].as_str().expect("fork id");
    assert_eq!(envelope["fork_id"], fork_id);
    assert_eq!(envelope["plan_id"], plan_id);
    let worktree = record["worktree"].as_str().expect("worktree");
    assert_eq!(
        std::path::Path::new(worktree),
        project
            .path()
            .canonicalize()
            .unwrap()
            .join(".stateroot/local/worktrees")
            .join(fork_id)
    );
    assert!(
        std::path::Path::new(worktree).is_dir(),
        "worktree provisioned"
    );
    let fork: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            project
                .path()
                .join(".stateroot/forks")
                .join(format!("{fork_id}.json")),
        )
        .expect("fork record"),
    )
    .expect("fork json");
    assert_eq!(fork["plan"], plan_id);
    let active: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(worktree)
                .join(".stateroot/plans")
                .join(format!("{plan_id}.json")),
        )
        .expect("fork plan"),
    )
    .expect("plan json");
    assert_eq!(active["status"], "active");
    let record_id = record["id"].as_str().unwrap();
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "reassign",
            record_id,
            "--to",
            "commandcode",
            "--json",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "only a failed, lost or timed-out delegation",
        ));
    std::fs::write(std::path::Path::new(worktree).join(".go"), b"go").expect("release");
    assert_eq!(wait_for_outcome(project.path(), 60)["outcome"], "failed");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "reassign",
            record_id,
            "--to",
            "commandcode",
            "--json",
        ])
        .assert()
        .success();
    let reassigned: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(reassigned["id"], record_id);
    assert_eq!(reassigned["harness"], "commandcode");
    assert_eq!(reassigned["plan_id"], plan_id);
    assert_eq!(reassigned["fork_binding"], record["fork_binding"]);
    assert_eq!(reassigned["worktree"], record["worktree"]);
    assert_eq!(reassigned["retries"][0]["harness"], "claude");
    assert_eq!(wait_for_outcome(project.path(), 60)["outcome"], "completed");
    assert_eq!(read_records(project.path()).len(), 1);
    assert!(Path::new(worktree).join("delegated.txt").is_file());
    assert!(!project.path().join("delegated.txt").exists());
}

#[cfg(unix)]
#[test]
fn plan_delegation_captures_pending_source_and_binds_exact_plan_version() {
    use stateroot_core::{plans, roots};
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::write(project.path().join("api.txt"), "base\n").expect("base api");
    let (base_root, _) =
        roots::create_root(project.path(), "codex", "base", None).expect("base root");
    // A current edit exists only on disk with a pending automatic snapshot.
    std::fs::write(project.path().join("api.txt"), "pending-edit\n").expect("pending edit");
    let pending = project
        .path()
        .join(".stateroot/local/automatic-snapshot-skip.json");
    std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
    std::fs::write(
        &pending,
        serde_json::json!({
            "schema_version": "stateroot.automatic-snapshot-skip.v1",
            "generation": "fixture",
            "at": "2026-12-30T00:00:00Z",
            "detail": "fixture budget skip after API edit"
        })
        .to_string(),
    )
    .unwrap();
    let external = tempfile::tempdir().expect("external fixture");
    std::fs::write(external.path().join("ref.txt"), "external-sentinel\n").unwrap();

    let approved_body = format!(
        "# Exact launch\n\nRead and edit {}/api.txt.\n\nDeliberate external reference: {}/ref.txt\nLiteral fixture path: /literal/path/kept.txt\nVERSION-SENTINEL-APPROVED\n",
        project.path().display(),
        external.path().display()
    );
    let plan_file = external.path().join("plan.md");
    std::fs::write(&plan_file, &approved_body).unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "record", "--file", &plan_file.to_string_lossy()])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let plan_id = stdout
        .split_whitespace()
        .nth(2)
        .expect("plan id")
        .to_string();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "approve", &plan_id])
        .assert()
        .success();
    let approved_bytes = std::fs::read(plans::body_path(project.path(), &plan_id)).unwrap();
    assert_eq!(approved_bytes, approved_body.as_bytes());

    let project_display = project.path().display().to_string();
    let external_display = external.path().display().to_string();
    let script = format!(
        r#"#!/bin/sh
set -eu
printf '%s\n' "$PWD" > worker-pwd.txt
last=""
for arg in "$@"; do last="$arg"; done
printf '%s\n' "$last" > worker-prompt.txt
while [ ! -f .go ]; do sleep 0.05; done
test -f ".stateroot/plans/{plan_id}.md"
grep -q "VERSION-SENTINEL-APPROVED" ".stateroot/plans/{plan_id}.md"
if grep -q "MUTATED-TRUNK" ".stateroot/plans/{plan_id}.md"; then exit 21; fi
grep -q "{project_display}/api.txt" ".stateroot/plans/{plan_id}.md"
grep -q "{external_display}/ref.txt" ".stateroot/plans/{plan_id}.md"
grep -q "/literal/path/kept.txt" ".stateroot/plans/{plan_id}.md"
grep -q "pending-edit" api.txt
test "$(cat "{project_display}/api.txt")" = "pending-edit"
grep -q "Execution checkout" worker-prompt.txt
grep -q "{project_display}" worker-prompt.txt
printf 'fork-edited\n' > api.txt
printf 'fork-test-output\n' > worker-output.txt
printf 'external=%s\n' "$(cat "{external_display}/ref.txt")" > external-read.txt
printf 'conclusion: exact binding fixture\n'
"#
    );
    let (_bin, path) = fake_isolated_bin(&[("claude", &script)]);
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--plan", &plan_id, "--to", "claude", "--json"])
        .assert()
        .success();
    let envelope: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("envelope");
    let plan_digest = plans::body_digest(&plans::body_path(project.path(), &plan_id)).unwrap();
    let launch_revision = plans::revision(project.path(), &plan_id).unwrap();
    let graph_revision = plans::graph(project.path())
        .nodes
        .into_iter()
        .find(|node| node.id == plan_id)
        .expect("plan graph node")
        .revision;
    assert_eq!(
        launch_revision, graph_revision,
        "string PlanReadiness.revision"
    );
    assert_eq!(envelope["plan_id"], plan_id);
    assert_eq!(envelope["plan_digest"], plan_digest);
    assert_eq!(envelope["plan_revision"], launch_revision);
    assert_eq!(
        envelope["execution_binding"]["schema_version"],
        "stateroot.plan-execution-binding.v1"
    );
    assert_eq!(
        envelope["execution_binding"]["plan_revision"],
        launch_revision
    );
    assert_eq!(envelope["execution_binding"]["attempt"], 1);

    let worktree = loop {
        if let Some(record) = read_records(project.path())
            .into_iter()
            .find(|record| record["worktree"].is_string())
        {
            break record["worktree"].as_str().unwrap().to_string();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    // Change the trunk plan after the fork copy was bound and before the
    // worker runs: the requested approved version must remain in the fork.
    let trunk_plan = plans::body_path(project.path(), &plan_id);
    let mut mutated = std::fs::read(&trunk_plan).unwrap();
    mutated.extend_from_slice(b"\nMUTATED-TRUNK\n");
    std::fs::write(&trunk_plan, mutated).unwrap();
    std::fs::write(std::path::Path::new(&worktree).join(".go"), b"go").unwrap();

    let record = wait_for_outcome(project.path(), 60);
    let log = std::fs::read_to_string(project.path().join(record["log"].as_str().unwrap()))
        .unwrap_or_default();
    assert_eq!(record["outcome"], "completed", "worker log: {log}");
    assert_eq!(
        read_records(project.path()).len(),
        1,
        "one worker reservation"
    );
    let intended_root = record["intended_root"].as_str().expect("intended root");
    assert_ne!(
        intended_root, base_root.id,
        "pending API edit was captured into a fresh intended root"
    );
    assert_eq!(record["plan_id"], plan_id);
    assert_eq!(record["plan_digest"], plan_digest);
    assert_eq!(record["plan_revision"], launch_revision);
    assert_eq!(
        record["fork_binding"]["parent_root"].as_str(),
        Some(intended_root),
        "fork materialization bound to the intended root"
    );
    assert_eq!(record["fork_binding"]["plan"], plan_id);
    assert_eq!(record["execution_binding"]["plan_digest"], plan_digest);
    assert_eq!(
        record["execution_binding"]["plan_revision"],
        launch_revision
    );
    assert_eq!(record["execution_binding"]["intended_root"], intended_root);
    assert_eq!(record["execution_binding"]["target_checkout"], worktree);
    assert_eq!(record["execution_binding"]["fork"], record["fork_id"]);
    assert_eq!(
        record["execution_binding"]["fork_parent_root"],
        intended_root
    );
    assert_eq!(
        roots::latest_root(project.path()).unwrap().as_deref(),
        Some(intended_root),
        "trunk retains the captured intended root"
    );
    assert!(
        !pending.exists(),
        "the pending snapshot was resolved at launch"
    );

    let wt = std::path::Path::new(&worktree);
    assert_eq!(
        std::fs::read(wt.join(".stateroot/plans").join(format!("{plan_id}.md"))).unwrap(),
        approved_bytes
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("api.txt")).unwrap(),
        "fork-edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("worker-output.txt")).unwrap(),
        "fork-test-output\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("external-read.txt")).unwrap(),
        "external=external-sentinel\n"
    );
    let prompt = std::fs::read_to_string(wt.join("worker-prompt.txt")).unwrap();
    assert!(
        prompt.contains(&worktree),
        "prompt names checkout: {prompt}"
    );
    assert!(
        prompt.contains(&project_display),
        "prompt names source checkout: {prompt}"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("api.txt")).unwrap(),
        "pending-edit\n",
        "trunk source stayed clean"
    );
    assert!(!project.path().join("worker-output.txt").exists());
    assert!(!project.path().join("worker-prompt.txt").exists());
    assert_eq!(
        std::fs::read_to_string(&trunk_plan).unwrap(),
        format!("{approved_body}\nMUTATED-TRUNK\n"),
        "the concurrent trunk mutation remains local to the trunk"
    );
}

#[cfg(unix)]
#[test]
fn plan_delegation_refuses_body_drifted_since_approval() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let plan_file = project.path().join("plan.md");
    std::fs::write(&plan_file, "# Drift\n\napproved version\n").unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "record", "--file", &plan_file.to_string_lossy()])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let plan_id = stdout
        .split_whitespace()
        .nth(2)
        .expect("plan id")
        .to_string();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "approve", &plan_id])
        .assert()
        .success();
    std::fs::write(
        project
            .path()
            .join(format!(".stateroot/plans/{plan_id}.md")),
        "# Drift\n\nunapproved replacement\n",
    )
    .unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["delegate", "--plan", &plan_id, "--to", "claude"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("changed since approval"), "{stderr}");
    assert!(read_records(project.path()).is_empty());
    assert!(!project.path().join(".stateroot/forks").exists());
    assert!(!project.path().join(".stateroot/local/worktrees").exists());
}

#[cfg(unix)]
#[test]
fn plan_delegation_from_a_symlinked_project_uses_the_physical_fork_checkout() {
    use stateroot_core::{plans, roots};
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::write(project.path().join("seed.txt"), "base\n").unwrap();
    let (base, _) = roots::create_root(project.path(), "codex", "base", None).unwrap();
    let plan_dir = tempfile::tempdir().unwrap();
    let plan_file = plan_dir.path().join("alias-plan.md");
    std::fs::write(&plan_file, "# Alias plan\n\nEdit seed.txt.\n").unwrap();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "record", "--file", &plan_file.to_string_lossy()])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let plan_id = stdout
        .split_whitespace()
        .nth(2)
        .expect("plan id")
        .to_string();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["plan", "approve", &plan_id])
        .assert()
        .success();
    let alias_dir = tempfile::tempdir().unwrap();
    let alias = alias_dir.path().join("project-alias");
    std::os::unix::fs::symlink(project.path(), &alias).unwrap();
    let (_bin, path) = fake_isolated_bin(&[(
        "claude",
        "#!/bin/sh\nprintf 'fork-ran\\n' > worker-file.txt\n",
    )]);
    stateroot(config_home.path(), user_home.path(), &alias)
        .env("PATH", &path)
        .args(["delegate", "--plan", &plan_id, "--to", "claude"])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 60);
    assert_eq!(record["outcome"], "completed", "{record}");
    let intended_root = record["intended_root"].as_str().expect("intended root");
    assert_eq!(
        intended_root, base.id,
        "unchanged work reuses the intended root"
    );
    let worktree = std::path::Path::new(record["worktree"].as_str().expect("worktree"));
    assert_eq!(
        worktree,
        project
            .path()
            .canonicalize()
            .unwrap()
            .join(".stateroot/local/worktrees")
            .join(record["fork_id"].as_str().unwrap()),
        "managed checkout resolves the symlink to the physical project tree"
    );
    assert!(worktree.join("worker-file.txt").is_file());
    assert!(!project.path().join("worker-file.txt").exists());
    assert_eq!(
        record["plan_digest"],
        plans::body_digest(&plans::body_path(worktree, &plan_id)).unwrap()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn managed_build_lanes_propagate_exclusively_and_cancelled_consumers_stay_owned() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("Cargo.toml"),
        "[package]\nname='cache_bridge'\nversion='0.0.0'\nedition='2021'\n",
    )
    .unwrap();
    std::fs::create_dir(project.path().join("src")).unwrap();
    std::fs::write(project.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    init_project(config.path(), home.path(), project.path());
    let (base, _) =
        stateroot_core::roots::create_root(project.path(), "test", "cache bridge", None).unwrap();
    let forks = tempfile::tempdir().unwrap();
    let mut worktrees = Vec::new();
    for name in ["cache-first", "cache-second"] {
        stateroot_core::roots::fork_root(project.path(), &base.id, Some(name), "test").unwrap();
        let path = forks.path().join(name);
        stateroot_core::roots::fork_materialize(project.path(), name, &path, None).unwrap();
        worktrees.push(path);
    }
    let cache = tempfile::tempdir().unwrap();
    let (_bin,path)=fake_claude("#!/bin/sh\nif [ \"$1\" = --version ]; then echo fake; exit 0; fi\nmkdir -p \"$CARGO_TARGET_DIR\"\nprintf owned > \"$CARGO_TARGET_DIR/consumer\"\nwhile [ ! -f .stateroot-cache-test-go ]; do sleep 0.1; done\necho finished\n");
    for (n, worktree) in worktrees.iter().enumerate() {
        stateroot(config.path(), home.path(), project.path())
            .env("PATH", &path)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("STATEROOT_BUILD_LEASE")
            .env("STATEROOT_BUILD_CACHE_ROOT", cache.path())
            .env("STATEROOT_BUILD_CACHE_MAX_BYTES", "0")
            .env("STATEROOT_BUILD_CACHE_WARM_SLOTS", "0")
            .args([
                "delegate",
                "--to",
                "claude",
                "--key",
                if n == 0 {
                    "cache-first"
                } else {
                    "cache-second"
                },
                "--task",
                "exercise owned outputs",
                "--worktree",
            ])
            .arg(worktree)
            .assert()
            .success();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let observations = loop {
        let records = read_records(project.path());
        if records.len() == 2
            && records
                .iter()
                .all(|record| record["build_storage"]["cache_id"].is_string())
        {
            break records;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "managed lanes unavailable: {records:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let first = observations
        .iter()
        .find(|record| record["id"] == "cache-first")
        .unwrap()["build_storage"]["cache_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = observations
        .iter()
        .find(|record| record["id"] == "cache-second")
        .unwrap()["build_storage"]["cache_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    let current = stateroot_core::build_storage::inspect(project.path()).unwrap();
    let first_path = current
        .locations
        .iter()
        .find(|item| item.cache_id.as_deref() == Some(&first))
        .unwrap()
        .path
        .clone()
        .unwrap();
    let second_path = current
        .locations
        .iter()
        .find(|item| item.cache_id.as_deref() == Some(&second))
        .unwrap()
        .path
        .clone()
        .unwrap();
    assert_ne!(first_path, second_path);
    stateroot(config.path(), home.path(), project.path())
        .args(["delegate", "cancel", "cache-first"])
        .assert()
        .success();
    assert!(first_path.join("consumer").is_file());
    std::fs::write(worktrees[1].join(".stateroot-cache-test-go"), "go").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let records = read_records(project.path());
        if records
            .iter()
            .any(|record| record["id"] == "cache-second" && record["outcome"] == "completed")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "second worker did not finish: {records:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        first_path.join("consumer").is_file(),
        "unconfirmed cancelled ownership was not evicted under zero budget"
    );
    assert!(
        stateroot_core::build_storage::checkout_disposition(project.path(), &worktrees[0])
            .unwrap()
            .blocked
    );
}

#[cfg(unix)]
#[test]
fn explicit_cargo_output_override_remains_unmanaged_and_unchanged() {
    let (config, home) = homes();
    let project = tempfile::tempdir().unwrap();
    let outputs = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("Cargo.toml"),
        "[package]\nname='override_fixture'\nversion='0.0.0'\n",
    )
    .unwrap();
    init_project(config.path(), home.path(), project.path());
    std::fs::write(outputs.path().join("human-owned"), "preserve").unwrap();
    let (_bin, path) = fake_claude("#!/bin/sh\nprintf '%s' \"$CARGO_TARGET_DIR\"\n");
    stateroot(config.path(), home.path(), project.path())
        .env("PATH", path)
        .env("CARGO_TARGET_DIR", outputs.path())
        .env_remove("STATEROOT_BUILD_LEASE")
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "preserve native output override",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 30);
    assert_eq!(record["build_storage"]["state"], "unmanaged");
    assert!(record["build_storage"]["cache_id"].is_null());
    assert_eq!(
        std::fs::read(outputs.path().join("human-owned")).unwrap(),
        b"preserve"
    );
    let log =
        std::fs::read_to_string(project.path().join(record["log"].as_str().unwrap())).unwrap();
    let stdout = log
        .split("--- stdout ---\n")
        .nth(1)
        .unwrap()
        .split("\n\n--- stderr ---")
        .next()
        .unwrap();
    assert_eq!(Path::new(stdout.trim()), outputs.path());
}

#[test]
#[cfg(unix)]
fn direct_native_launch_keeps_unmanaged_command_ownership_until_exit() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    std::fs::write(project.path().join("source.txt"), "base").unwrap();
    let (base, _) =
        stateroot_core::roots::create_root(project.path(), "test", "base", None).unwrap();
    stateroot_core::roots::fork_root(project.path(), &base.id, Some("native-launch"), "test")
        .unwrap();
    let checkout = project
        .path()
        .parent()
        .unwrap()
        .join(format!("native-launch-{}", uuid::Uuid::now_v7()));
    stateroot_core::roots::fork_materialize(project.path(), "native-launch", &checkout, None)
        .unwrap();
    let release = project.path().join("release");
    let started = project.path().join("started");
    let (_bin,path)=fake_claude("#!/bin/sh\nprintf ready > \"$N6C_STARTED\"\nwhile [ ! -f \"$N6C_RELEASE\" ]; do sleep 0.05; done\n");
    let mut launch = std::process::Command::new(assert_cmd::cargo::cargo_bin("stateroot"))
        .args(["harness", "run", "claude", "--objective", "fixture"])
        .current_dir(&checkout)
        .env("STATEROOT_HOME", config.path())
        .env("STATEROOT_TEST_HOME", user.path())
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env("PATH", path)
        .env("N6C_STARTED", &started)
        .env("N6C_RELEASE", &release)
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if started.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(started.exists());
    let held = stateroot_core::roots::park_fork(project.path(), "native-launch");
    assert!(
        held.is_err(),
        "direct native process must keep its checkout while no Cargo manifest exists"
    );
    assert!(checkout.exists());
    std::fs::write(&release, "release").unwrap();
    assert!(launch.wait().unwrap().success());
    assert_eq!(
        stateroot_core::roots::park_fork(project.path(), "native-launch").unwrap()["state"],
        "parked"
    );
    assert!(!checkout.exists());
}

#[cfg(unix)]
#[test]
fn commandcode_delegation_launches_the_product_binary_not_the_cmd_alias() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    // Both names resolve on this host (WSL interop). The launcher must pick the
    // product name, even though `cmd` sorts earlier on no axis but habit.
    let body =
        "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> .delegate-launcher\necho 'conclusion: wired'\n";
    let (_bin, path) = fake_isolated_bin(&[("command-code", body), ("cmd", body)]);

    stateroot(config.path(), user.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "commandcode",
            "--task",
            "launcher probe",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 20);
    assert_eq!(record["outcome"], "completed", "{record}");
    let launcher = std::fs::read_to_string(project.path().join(".delegate-launcher"))
        .expect("launcher marker");
    assert!(
        launcher.contains("/command-code -p --yolo"),
        "expected the product binary, got: {launcher}"
    );
}

#[cfg(unix)]
#[test]
fn commandcode_cmd_shim_is_accepted_where_cmd_is_not_a_system_shell() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    // WSL hosts may expose only the `cmd` shim; there it is Command Code.
    let body =
        "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> .delegate-launcher\necho 'conclusion: shim'\n";
    let (_bin, path) = fake_isolated_bin(&[("cmd", body)]);

    stateroot(config.path(), user.path(), project.path())
        .env("PATH", &path)
        .args(["delegate", "--to", "commandcode", "--task", "shim probe"])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 20);
    assert_eq!(record["outcome"], "completed", "{record}");
    let launcher = std::fs::read_to_string(project.path().join(".delegate-launcher"))
        .expect("launcher marker");
    assert!(launcher.contains("/cmd -p --yolo"), "{launcher}");
}

#[cfg(unix)]
#[test]
fn commandcode_without_any_executable_reports_unavailable() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    // A PATH with no harness executable (system tools only, so probing works).
    let empty = tempfile::tempdir().unwrap();

    let out = stateroot(config.path(), user.path(), project.path())
        .env("PATH", hermetic_path(empty.path()))
        .args(["delegate", "--to", "commandcode", "--task", "nothing"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(stderr.contains("unavailable"), "stderr: {stderr}");
    assert!(
        stderr.contains("command-code, cmdc, cmd"),
        "stderr: {stderr}"
    );
    assert!(
        std::fs::read_dir(project.path().join(".stateroot/delegations"))
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "a resolution failure writes no delegation record"
    );
}

#[cfg(unix)]
#[test]
fn completed_worker_is_addressable_by_attempt_across_plan_changes() {
    use stateroot_core::{peers::Mailbox, plans};
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path();
    init_project(config.path(), user.path(), cwd);
    let mail = Mailbox::open(cwd).unwrap();
    let parent = mail.join("codex", "original").unwrap();
    let sender = mail.join("claude", "new-coordinator").unwrap();
    let (_fixture, path) = fake_isolated_bin(&[(
        "claude",
        r#"#!/bin/sh
set -eu
printf '{"session_id":"worker-abc","hook_event_name":"SessionStart"}' | "$TEST_CLI" hook session_start --harness claude-code
"#,
    )]);
    let cli = || stateroot(config.path(), user.path(), cwd);
    cli()
        .env("PATH", &path)
        .env("TEST_CLI", env!("CARGO_BIN_EXE_stateroot"))
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "perform task",
            "--key",
            "ab-worker",
            "--as",
            &parent.address,
        ])
        .assert()
        .success();
    let record = wait_for_outcome(cwd, 40);
    assert_eq!(record["outcome"], "completed");
    let status = cli()
        .args(["delegate", "status", "ab-worker", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["worker"]["session"], "worker-abc", "{data}");
    assert_eq!(
        data["coordination"]["schema_version"],
        "stateroot.delegation-coordination.v1"
    );
    assert_eq!(data["coordination"]["selector"], "delegate:ab-worker");
    assert_eq!(data["coordination"]["worker_link"]["status"], "verified");
    assert_eq!(
        data["coordination"]["worker_link"]["address"],
        data["worker"]["address"]
    );
    assert!(data["coordination"]["worker_link"]["reason"].is_null());
    assert_eq!(data["coordination"]["depth"]["worker_depth"], 1);
    assert_eq!(data["coordination"]["depth"]["remaining"], 3);
    assert!(!data["coordination"]["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note.as_str().unwrap_or("").contains("worker link unknown")));
    let listed = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let listed: serde_json::Value = serde_json::from_slice(&listed.get_output().stdout).unwrap();
    let row = listed["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "ab-worker")
        .expect("worker row");
    assert_eq!(row["worker_link"]["status"], "verified");
    assert_eq!(row["worker_link"]["address"], data["worker"]["address"]);
    assert!(listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|session| session["address"] != data["worker"]["address"]));
    let worker = mail
        .resolve_recipient(data["worker"]["address"].as_str().unwrap())
        .unwrap();
    let plan = plans::record(cwd, "new scope", "claude", None, "new scope").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let ask = |to: &str| {
        cli()
            .args([
                "peer",
                "ask",
                to,
                "take this work",
                "--as",
                &sender.address,
                "--plan",
                &plan.id,
                "--request-id",
                &id,
            ])
            .assert()
    };
    ask("delegate:ab-worker").failure();
    cli().args(["plan", "approve", &plan.id]).assert().success();
    ask("delegate:ab").failure();
    ask("delegate:ab-worker").success();
    let pending = mail.inbox(&worker, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].text.contains(&plan.id));
    assert!(pending[0].text.contains("take this work"));
    assert!(mail.inbox(&sender, 10).unwrap().is_empty());
    std::fs::remove_file(
        mail.worker_path(uuid::Uuid::parse_str(record["worker_launch"].as_str().unwrap()).unwrap()),
    )
    .unwrap();
    ask("delegate:ab-worker").success();
    assert_eq!(mail.inbox(&worker, 10).unwrap().len(), 1);
    cli()
        .args([
            "peer",
            "notify",
            "delegate:ab-worker",
            "fresh",
            "--as",
            &sender.address,
        ])
        .assert()
        .failure();
}

/// Exercise both detached launches. The intermediate CLI must not consume a generation.
#[cfg(unix)]
#[test]
fn worker_can_delegate_once_more_at_limit_two() {
    let (config, home) = homes();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    init_project(config.path(), home.path(), project);
    let (_fixture, path) = fake_claude(
        r#"#!/bin/sh
set -eu
level=$STATEROOT_DELEGATION_DEPTH
"$TEST_CLI" delegate depth --json > "level-$level.json"
case "$*" in
    *"delegation depth $level/2"*) ;;
    *) exit 9 ;;
esac
case "$level" in
  1)
    if "$TEST_CLI" delegate --to claude --task forbidden --max-depth 3; then exit 10; fi
    "$TEST_CLI" delegate --to claude --task child --key child
    ;;
  2)
    if "$TEST_CLI" delegate --to claude --task forbidden; then exit 11; fi
    ;;
  *) exit 12 ;;
esac
"#,
    );
    let invoke = || stateroot(config.path(), home.path(), project);
    let root = invoke()
        .args(["delegate", "depth", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&root.get_output().stdout).unwrap();
    assert_eq!(data["max_depth"], 4);
    invoke()
        .env("PATH", path)
        .env("TEST_CLI", env!("CARGO_BIN_EXE_stateroot"))
        .args([
            "delegate",
            "--to",
            "claude",
            "--key",
            "parent",
            "--task",
            "parent",
            "--max-depth",
            "2",
        ])
        .assert()
        .success();
    let start = std::time::Instant::now();
    let records = loop {
        let records = read_records(project);
        assert!(
            records
                .iter()
                .all(|r| r["outcome"].is_null() || r["outcome"] == "completed"),
            "{records:?}"
        );
        if records.len() == 2 && records.iter().all(|r| r["outcome"] == "completed") {
            break records;
        }
        assert!(start.elapsed().as_secs() < 45, "{records:?}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let tree = invoke()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&tree.get_output().stdout).unwrap();
    assert_eq!(report["schema_version"], "stateroot.delegation-list.v1");
    let workers = report["records"].as_array().unwrap();
    let parent = workers.iter().find(|r| r["id"] == "parent").unwrap();
    let child = workers.iter().find(|r| r["id"] == "child").unwrap();
    assert!(parent["parent_launch"].is_null());
    assert!(parent["worker_launch"].is_string());
    assert_eq!(child["parent_launch"], parent["worker_launch"]);
    assert_eq!(child["parent_harness"], "claude");
    assert_eq!(child["status"], "completed");
    assert!(child.get("log").is_none());
    for (id, level) in [("parent", 1), ("child", 2)] {
        let data: serde_json::Value = serde_json::from_slice(
            &std::fs::read(project.join(format!("level-{level}.json"))).unwrap(),
        )
        .unwrap();
        let record = records.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(data["depth"], level);
        assert_eq!(data["can_delegate"], level < 2);
        assert_eq!(record["worker_depth"], level);
        assert_eq!(record["remaining"], 2 - level);
        assert_eq!(record["max_depth"], 2);
    }
}

#[cfg(unix)]
fn argv_logging_harness(exit: &str, conclusion: &str) -> String {
    format!(
        "#!/bin/sh\n{{\n  printf 'argv:'\n  for a in \"$@\"; do printf ' [%s]' \"$a\"; done\n  printf '\\n'\n}} >> .delegate-launcher\necho '{conclusion}'\n{exit}\n"
    )
}

#[cfg(unix)]
#[test]
fn explicit_supported_runtime_selection_is_applied_and_inspected() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    std::fs::create_dir_all(project.path().join(".stateroot/skills/demo")).unwrap();
    std::fs::write(
        project.path().join(".stateroot/skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: demo skill\n---\n# Demo\n",
    )
    .unwrap();
    let (_bin, path) = fake_isolated_bin(&[(
        "claude",
        &argv_logging_harness("", "conclusion: runtime applied"),
    )]);
    let cli = || stateroot(config.path(), user.path(), project.path());
    let out = cli()
        .env("PATH", &path)
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY")
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "runtime task",
            "--key",
            "runtime-supported",
            "--model",
            "claude-sonnet-4-5",
            "--reasoning",
            "high",
            "--skill",
            "demo",
            "--json",
        ])
        .assert()
        .success();
    let envelope: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let runtime = &envelope["runtime"];
    assert_eq!(runtime["schema_version"], "stateroot.delegation-runtime.v1");
    assert_eq!(runtime["requested"]["model"], "claude-sonnet-4-5");
    assert_eq!(runtime["requested"]["reasoning"], "high");
    assert_eq!(runtime["requested"]["provider"], serde_json::Value::Null);
    assert_eq!(runtime["observed"]["applied"][0]["option"], "model");
    assert_eq!(
        runtime["observed"]["applied"][0]["argv"],
        serde_json::json!(["--model", "claude-sonnet-4-5"])
    );
    assert_eq!(
        runtime["observed"]["applied"][1]["argv"],
        serde_json::json!(["--effort", "high"])
    );
    assert_eq!(runtime["observed"]["effective"]["model"], "unknown");
    assert_eq!(runtime["adapter"]["audit_status"], "verified");
    assert_eq!(runtime["adapter"]["evidence_id"], "claude/2.1.337");
    assert_eq!(runtime["prerequisites"]["executable"]["status"], "verified");
    assert_eq!(runtime["prerequisites"]["skills"][0]["slug"], "demo");
    assert_eq!(runtime["prerequisites"]["skills"][0]["status"], "verified");
    assert_eq!(runtime["prerequisites"]["credentials"]["status"], "unknown");
    assert_eq!(runtime["prerequisites"]["credentials"]["retained"], false);

    let record = wait_for_outcome(project.path(), 40);
    assert_eq!(record["outcome"], "completed");
    let launcher = std::fs::read_to_string(project.path().join(".delegate-launcher")).unwrap();
    assert!(
        launcher.contains(
            "[--print] [--permission-mode] [bypassPermissions] [--model] [claude-sonnet-4-5] [--effort] [high] [You are a subagent"
        ),
        "launcher argv: {launcher}"
    );

    let status = cli()
        .args(["delegate", "status", "runtime-supported", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["runtime"]["status"], "matched");
    assert_eq!(data["runtime"]["evidence_current"], true);
    assert_eq!(data["runtime"]["requested"]["model"], "claude-sonnet-4-5");
    assert_eq!(
        data["runtime"]["observed"]["applied"][0]["value"],
        "claude-sonnet-4-5"
    );

    let text = cli()
        .args(["delegate", "status", "runtime-supported"])
        .assert()
        .success();
    let text = String::from_utf8(text.get_output().stdout.clone()).unwrap();
    assert!(text.contains("runtime: matched"), "status text: {text}");

    let list = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let list: serde_json::Value = serde_json::from_slice(&list.get_output().stdout).unwrap();
    let row = list["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "runtime-supported")
        .unwrap();
    assert_eq!(row["runtime_status"], "matched");
}

#[cfg(unix)]
#[test]
fn failed_key_retry_preserves_opt_in_runtime_values_and_history() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let (_bin, path) = fake_isolated_bin(&[(
        "claude",
        &argv_logging_harness("exit 1", "concern: shutting down"),
    )]);
    let cli = || stateroot(config.path(), user.path(), project.path());
    let launch = |model: Option<&str>, key: &str| {
        let mut cmd = cli();
        cmd.env("PATH", &path).args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "retry runtime",
            "--key",
            key,
        ]);
        if let Some(model) = model {
            cmd.args(["--model", model, "--reasoning", "low"]);
        }
        cmd
    };
    launch(Some("retry-model"), "retry-runtime")
        .assert()
        .success();
    let first = wait_for_outcome(project.path(), 40);
    assert_eq!(first["outcome"], "failed");
    assert_eq!(first["runtime"]["requested"]["model"], "retry-model");
    assert_eq!(first["runtime"]["requested"]["reasoning"], "low");

    launch(Some("different-model"), "retry-runtime")
        .assert()
        .failure()
        .stderr(predicates::str::contains("different request"));
    let launcher_before =
        std::fs::read_to_string(project.path().join(".delegate-launcher")).unwrap();
    assert_eq!(
        launcher_before.matches("[--model] [retry-model]").count(),
        1,
        "rejected request must not spawn: {launcher_before}"
    );

    launch(None, "retry-runtime").assert().success();
    let retried = wait_for_outcome(project.path(), 40);
    assert_eq!(retried["attempt"], 2);
    assert_eq!(retried["outcome"], "failed");
    assert_eq!(retried["runtime"]["requested"]["model"], "retry-model");
    assert_eq!(retried["runtime"]["requested"]["reasoning"], "low");
    assert_eq!(
        retried["runtime"]["observed"]["applied"][0]["value"],
        "retry-model"
    );
    assert_eq!(
        retried["retries"][0]["runtime"]["requested"]["model"],
        "retry-model"
    );
    assert_eq!(
        retried["retries"][0]["runtime"]["requested"]["reasoning"],
        "low"
    );
    let launcher = std::fs::read_to_string(project.path().join(".delegate-launcher")).unwrap();
    assert_eq!(
        launcher
            .matches("[--model] [retry-model] [--effort] [low]")
            .count(),
        2,
        "both attempts must preserve the opt-in runtime: {launcher}"
    );
}

#[cfg(unix)]
#[test]
fn unavailable_dependency_is_refused_before_reservation() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let (_bin, path) = fake_isolated_bin(&[(
        "claude",
        &argv_logging_harness("", "conclusion: should not run"),
    )]);
    stateroot(config.path(), user.path(), project.path())
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "missing skill",
            "--key",
            "missing-skill",
            "--skill",
            "no-such-skill",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unavailable"))
        .stderr(predicates::str::contains("no-such-skill"));
    assert!(
        read_records(project.path()).is_empty(),
        "missing prerequisite must not reserve a delegation"
    );
    assert!(
        !project.path().join(".delegate-launcher").exists(),
        "missing prerequisite must not launch the harness"
    );
}

#[cfg(unix)]
#[test]
fn explicit_model_names_follow_the_installed_provider_catalog() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let (_bin, path) = fake_isolated_bin(&[(
        "codebuddy",
        &argv_logging_harness(
            r#"test -z "$CODEBUDDY_SESSION_ID$WORKBUDDY_CONFIG_DIR$CODEBUDDY_CONFIG_DIR""#,
            "conclusion: codebuddy ran",
        ),
    )]);
    let cli = || stateroot(config.path(), user.path(), project.path());
    cli()
        .env("PATH", &path)
        .env("WORKBUDDY_CONFIG_DIR", user.path().join(".workbuddy-ai"))
        .env("CODEBUDDY_CONFIG_DIR", user.path().join(".workbuddy-ai"))
        .env("CODEBUDDY_SESSION_ID", uuid::Uuid::now_v7().to_string())
        .args([
            "delegate",
            "--to",
            "codebuddy",
            "--task",
            "supported model",
            "--key",
            "model-supported",
            "--model",
            "future-model",
            "--reasoning",
            "high",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 40);
    assert_eq!(record["outcome"], "completed");
    assert_eq!(record["runtime"]["requested"]["model"], "future-model");
    assert_eq!(record["runtime"]["requested"]["reasoning"], "high");
    let launcher = std::fs::read_to_string(project.path().join(".delegate-launcher")).unwrap();
    assert!(
        launcher.contains(
            "[--print] [--permission-mode] [bypassPermissions] [--model] [future-model] [--effort] [high] [You are a subagent"
        ),
        "launcher argv: {launcher}"
    );
}

#[cfg(unix)]
#[test]
fn unknown_runtime_is_reported_and_refuses_invented_flags() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let (_bin, path) =
        fake_isolated_bin(&[("devin", &argv_logging_harness("", "conclusion: devin ran"))]);
    let cli = || stateroot(config.path(), user.path(), project.path());
    let targets = cli()
        .env("PATH", &path)
        .args(["delegate", "targets", "--json"])
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&targets.get_output().stdout).unwrap();
    let devin = report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "devin")
        .unwrap();
    assert_eq!(devin["available"], true);
    assert_eq!(devin["runtime"]["status"], "unknown");
    assert_eq!(devin["runtime"]["options"]["model"]["status"], "unknown");
    assert_eq!(devin["runtime"]["evidence_id"], "devin/unknown");

    cli()
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "devin",
            "--task",
            "unknown option",
            "--key",
            "unknown-option",
            "--model",
            "some-model",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown"))
        .stderr(predicates::str::contains("refusing to invent a flag"));
    assert!(read_records(project.path()).is_empty());
    assert!(!project.path().join(".delegate-launcher").exists());

    cli()
        .env("PATH", &path)
        .args([
            "delegate",
            "--to",
            "devin",
            "--task",
            "default runtime",
            "--key",
            "default-runtime",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(project.path(), 40);
    assert_eq!(record["outcome"], "completed");
    assert_eq!(
        record["runtime"]["requested"]["model"],
        serde_json::Value::Null
    );
    assert_eq!(record["runtime"]["adapter"]["audit_status"], "unknown");
    assert!(record["runtime"]["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note.as_str().unwrap_or("").contains("unknown")));
    let status = cli()
        .args(["delegate", "status", "default-runtime", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["runtime"]["status"], "default");
}

#[cfg(unix)]
#[test]
fn status_surfaces_recorded_model_mismatch_and_rejects_stale_runtime_evidence() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let dir = delegations(project.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("runtime-mismatch.json"),
        serde_json::to_string(&serde_json::json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "runtime-mismatch",
            "harness": "claude",
            "task": "tampered observed model",
            "attempt": 1,
            "status": "running",
            "runtime": {
                "schema_version": "stateroot.delegation-runtime.v1",
                "requested": {"model": "requested-model", "provider": null, "reasoning": null},
                "observed": {
                    "applied": [{"option": "model", "value": "observed-model", "argv": [], "confirmation": "unknown"}],
                    "effective": {"model": "unknown", "provider": "unknown", "reasoning": "unknown"}
                },
                "adapter": {"harness": "claude", "evidence_id": "claude/2.1.337", "audit_status": "verified"},
                "unknowns": []
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("runtime-stale.json"),
        serde_json::to_string(&serde_json::json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "runtime-stale",
            "harness": "claude",
            "task": "prior schema",
            "attempt": 1,
            "status": "running",
            "runtime": {
                "schema_version": "stateroot.delegation-runtime.v0",
                "requested": {"model": "old-model"}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("runtime-old.json"),
        serde_json::to_string(&serde_json::json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "runtime-old",
            "harness": "claude",
            "task": "older record without runtime",
            "attempt": 1,
            "status": "running"
        }))
        .unwrap(),
    )
    .unwrap();
    let cli = || stateroot(config.path(), user.path(), project.path());
    let mismatch = cli()
        .args(["delegate", "status", "runtime-mismatch", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&mismatch.get_output().stdout).unwrap();
    assert_eq!(data["runtime"]["status"], "mismatch");
    assert_eq!(data["runtime"]["mismatches"][0]["option"], "model");
    assert_eq!(
        data["runtime"]["mismatches"][0]["requested"],
        "requested-model"
    );
    assert_eq!(
        data["runtime"]["mismatches"][0]["observed"],
        "observed-model"
    );
    let text = cli()
        .args(["delegate", "status", "runtime-mismatch"])
        .assert()
        .success();
    let text = String::from_utf8(text.get_output().stdout.clone()).unwrap();
    assert!(text.contains("runtime: mismatch"), "status text: {text}");
    assert!(text.contains("do not rely"), "status text: {text}");

    let stale = cli()
        .args(["delegate", "status", "runtime-stale", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&stale.get_output().stdout).unwrap();
    assert_eq!(data["runtime"]["status"], "unknown");
    assert_eq!(data["runtime"]["evidence_current"], false);
    assert!(data["runtime"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("not current"));
    let old = cli()
        .args(["delegate", "status", "runtime-old", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&old.get_output().stdout).unwrap();
    assert_eq!(data["runtime"]["status"], "unknown");
    assert!(data["runtime"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("older record"));
}

#[cfg(unix)]
#[test]
fn delegation_reporting_makes_unknown_worker_links_explicit() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let mail = Mailbox::open(project.path()).unwrap();
    let dir = delegations(project.path());
    std::fs::create_dir_all(&dir).unwrap();
    let unobserved = uuid::Uuid::new_v4();
    let ambiguous = uuid::Uuid::new_v4();
    for (id, launch, task) in [
        ("unobserved-link", unobserved, "unobserved worker"),
        ("ambiguous-link", ambiguous, "ambiguous worker"),
    ] {
        let record = serde_json::json!({
            "schema_version": "stateroot.delegation.v2",
            "id": id,
            "attempt": 1,
            "harness": "claude",
            "task": task,
            "worker_launch": launch.to_string(),
            "status": "running"
        });
        std::fs::write(dir.join(format!("{id}.json")), record.to_string()).unwrap();
    }
    let ambiguous_path = mail.worker_path(ambiguous);
    std::fs::create_dir_all(ambiguous_path.parent().unwrap()).unwrap();
    std::fs::write(ambiguous_path, "null").unwrap();
    let cli = || stateroot(config.path(), user.path(), project.path());

    let list = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let list: serde_json::Value = serde_json::from_slice(&list.get_output().stdout).unwrap();
    let row = |id: &str| {
        list["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("missing row {id}: {list}"))
    };
    let unobserved_row = row("unobserved-link");
    assert_eq!(unobserved_row["worker_link"]["status"], "unknown");
    assert!(unobserved_row["worker_link"]["address"].is_null());
    assert!(unobserved_row["worker_link"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("no native session observed"));
    let ambiguous_row = row("ambiguous-link");
    assert_eq!(ambiguous_row["worker_link"]["status"], "unknown");
    assert!(ambiguous_row["worker_link"]["address"].is_null());
    assert!(ambiguous_row["worker_link"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("multiple native sessions"));

    let status = cli()
        .args(["delegate", "status", "unobserved-link", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["coordination"]["selector"], "delegate:unobserved-link");
    assert_eq!(data["coordination"]["worker_link"]["status"], "unknown");
    assert!(data["coordination"]["worker_link"]["address"].is_null());
    assert!(data["coordination"]["depth"].is_null());
    let unknowns = data["coordination"]["unknowns"].as_array().unwrap();
    for needle in [
        "worker link unknown",
        "depth allowance is unknown",
        "runtime evidence unknown",
    ] {
        assert!(
            unknowns
                .iter()
                .any(|note| note.as_str().unwrap_or("").contains(needle)),
            "missing {needle}: {data}"
        );
    }

    let status = cli()
        .args(["delegate", "status", "ambiguous-link", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["coordination"]["worker_link"]["status"], "unknown");
    assert!(data["coordination"]["worker_link"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("multiple native sessions"));

    let legacy = serde_json::json!({
        "schema_version": "stateroot.delegation.v1",
        "id": "legacy-no-link",
        "ts": "2026-08-26T00:00:00Z",
        "depth": 0,
        "harness": "claude",
        "task": "legacy task",
        "command": "claude",
        "status": "running",
        "pid": 4_000_000u32,
        "log": ".stateroot/delegations/legacy-no-link.log"
    });
    std::fs::write(dir.join("legacy-no-link.json"), legacy.to_string()).unwrap();
    let status = cli()
        .args(["delegate", "status", "legacy-no-link", "--json"])
        .assert()
        .success();
    let data: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(data["coordination"]["worker_link"]["status"], "unknown");
    assert!(data["worker"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("legacy delegation"));
    let unknowns = data["coordination"]["unknowns"].as_array().unwrap();
    for needle in [
        "worker link unknown",
        "depth allowance is unknown",
        "attempt identity is unknown",
    ] {
        assert!(
            unknowns
                .iter()
                .any(|note| note.as_str().unwrap_or("").contains(needle)),
            "missing {needle}: {data}"
        );
    }
    let text = cli()
        .args(["delegate", "status", "legacy-no-link"])
        .assert()
        .success();
    let text = String::from_utf8(text.get_output().stdout.clone()).unwrap();
    assert!(text.contains("worker depth: unknown"), "{text}");
}

#[cfg(unix)]
#[test]
fn parked_fork_worker_link_agrees_unknown_in_list_and_status() {
    use stateroot_core::peers::Mailbox;

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path();
    init_project(config.path(), user.path(), cwd);
    std::fs::write(cwd.join("seed.txt"), "seed\n").unwrap();
    let snap = stateroot(config.path(), user.path(), cwd)
        .args(["snap", "--reason", "base"])
        .assert()
        .success();
    let snap_text = String::from_utf8(snap.get_output().stdout.clone()).unwrap();
    let root = snap_text
        .split_whitespace()
        .find(|token| token.len() >= 12 && token.chars().all(|ch| ch.is_ascii_hexdigit()))
        .expect("root hash in snap output")
        .to_string();
    let fork_parent = tempfile::tempdir().unwrap();
    let worktree = fork_parent.path().join("checkout");
    stateroot(config.path(), user.path(), cwd)
        .args([
            "fork",
            &root,
            "--name",
            "parked-fork",
            "--worktree",
            &worktree.to_string_lossy(),
        ])
        .assert()
        .success();
    let (_bin, path) = fake_isolated_bin(&[(
        "claude",
        r#"#!/bin/sh
set -eu
printf '{"session_id":"parked-worker","hook_event_name":"SessionStart"}' | "$TEST_CLI" hook session_start --harness claude-code
"#,
    )]);
    let cli = || stateroot(config.path(), user.path(), cwd);
    cli()
        .env("PATH", &path)
        .env("TEST_CLI", env!("CARGO_BIN_EXE_stateroot"))
        .args([
            "delegate",
            "--to",
            "claude",
            "--task",
            "parked fork worker",
            "--worktree",
            &worktree.to_string_lossy(),
            "--key",
            "parked-link",
        ])
        .assert()
        .success();
    let record = wait_for_outcome(cwd, 40);
    assert_eq!(record["outcome"], "completed", "{record}");
    let status = cli()
        .args(["delegate", "status", "parked-link", "--json"])
        .assert()
        .success();
    let before: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert_eq!(before["worker"]["session"], "parked-worker", "{before}");
    assert_eq!(before["coordination"]["worker_link"]["status"], "verified");
    let address = before["coordination"]["worker_link"]["address"]
        .as_str()
        .expect("verified address")
        .to_owned();
    assert_eq!(before["worker"]["address"].as_str(), Some(address.as_str()));
    let listed = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let before_list: serde_json::Value =
        serde_json::from_slice(&listed.get_output().stdout).unwrap();
    let row = |list: &serde_json::Value, section: &str, id: &str| -> serde_json::Value {
        list[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing {section} row {id}: {list}"))
    };
    let before_row = row(&before_list, "records", "parked-link");
    assert_eq!(before_row["worker_link"]["status"], "verified");
    assert_eq!(
        before_row["worker_link"]["address"].as_str(),
        Some(address.as_str())
    );
    assert!(before_list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|session| session["address"] != address.as_str()));
    // The registration stays usable for routing; only the recorded worker
    // link loses verified evidence when its checkout is parked.
    assert_eq!(
        Mailbox::open(cwd)
            .unwrap()
            .resolve_recipient(&address)
            .unwrap()
            .fork
            .as_deref(),
        Some("parked-fork")
    );

    cli()
        .args(["fork", "--park", "parked-fork"])
        .assert()
        .success();
    assert!(!worktree.exists(), "park removes the checkout");
    let status = cli()
        .args(["delegate", "status", "parked-link", "--json"])
        .assert()
        .success();
    let after: serde_json::Value = serde_json::from_slice(&status.get_output().stdout).unwrap();
    assert!(after["worker"]["address"].is_null(), "{after}");
    assert_eq!(after["worker"]["session"], serde_json::Value::Null);
    assert_eq!(after["coordination"]["worker_link"]["status"], "unknown");
    assert!(after["coordination"]["worker_link"]["address"].is_null());
    let listed = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let after_list: serde_json::Value =
        serde_json::from_slice(&listed.get_output().stdout).unwrap();
    let after_row = row(&after_list, "records", "parked-link");
    assert_eq!(after_row["worker_link"]["status"], "unknown");
    assert!(after_row["worker_link"]["address"].is_null());
    let reason = after_row["worker_link"]["reason"]
        .as_str()
        .expect("unknown reason");
    assert!(!reason.is_empty());
    assert_eq!(
        after["coordination"]["worker_link"]["reason"].as_str(),
        Some(reason),
        "list and status must agree on the unknown reason"
    );
    assert!(reason.contains("checkout"), "unexpected reason: {reason}");
    for private in [
        cwd.to_string_lossy().into_owned(),
        worktree.to_string_lossy().into_owned(),
    ] {
        assert!(
            !reason.contains(&private),
            "worker link reason leaked a private path: {reason}"
        );
    }
    assert!(
        after_list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["address"] == address.as_str()),
        "an unknown link must not hide the registered session: {after_list}"
    );
}

#[cfg(unix)]
#[test]
fn worker_link_requires_exact_peer_harness_checkout_and_attempt_context() {
    use serde_json::{json, Value};
    use stateroot_core::{peers::Mailbox, roots};

    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path();
    init_project(config.path(), user.path(), cwd);
    std::fs::write(cwd.join("seed.txt"), "seed\n").unwrap();
    let (base, _) = roots::create_root(cwd, "test", "base", None).unwrap();
    roots::fork_root(cwd, &base.id, Some("related-fork"), "test").unwrap();
    let fork_parent = tempfile::tempdir().unwrap();
    let fork_path = fork_parent.path().join("checkout");
    roots::fork_materialize(cwd, "related-fork", &fork_path, None).unwrap();

    let mail = Mailbox::open(cwd).unwrap();
    let valid_claude = mail.join("claude", "valid-worker").unwrap();
    let old_claude = mail.join("claude", "retry-old-worker").unwrap();
    let current_codex = mail.join("codex", "current-worker").unwrap();
    let independent = mail.join("codex", "independent-session").unwrap();
    let trunk_claude = mail.join("claude", "trunk-independent").unwrap();
    let write_link = |launch: uuid::Uuid, address: &Value| {
        let path = mail.worker_path(launch);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(address).unwrap()).unwrap();
    };
    let dir = delegations(cwd);
    std::fs::create_dir_all(&dir).unwrap();
    let launch_valid = uuid::Uuid::new_v4();
    let launch_wrong = uuid::Uuid::new_v4();
    let launch_unregistered = uuid::Uuid::new_v4();
    let launch_malformed = uuid::Uuid::new_v4();
    let launch_corrupt = uuid::Uuid::new_v4();
    let launch_wrong_fork = uuid::Uuid::new_v4();
    let launch_current = uuid::Uuid::new_v4();
    let launch_old = uuid::Uuid::new_v4();
    for (id, task, launch) in [
        ("valid-link", "valid worker", launch_valid),
        ("wrong-harness", "wrong harness peer", launch_wrong),
        (
            "unregistered-link",
            "unregistered address",
            launch_unregistered,
        ),
        ("malformed-link", "selector like link", launch_malformed),
        ("corrupt-link", "corrupt link record", launch_corrupt),
    ] {
        std::fs::write(
            dir.join(format!("{id}.json")),
            json!({
                "schema_version": "stateroot.delegation.v2",
                "id": id,
                "attempt": 1,
                "harness": "claude",
                "task": task,
                "worker_launch": launch.to_string(),
                "status": "completed",
                "outcome": "completed"
            })
            .to_string(),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join("wrong-fork.json"),
        json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "wrong-fork",
            "attempt": 1,
            "harness": "claude",
            "task": "missing fork checkout",
            "fork_id": "missing-fork",
            "worker_launch": launch_wrong_fork.to_string(),
            "status": "completed",
            "outcome": "completed"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("retry-link.json"),
        json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "retry-link",
            "attempt": 2,
            "harness": "codex",
            "task": "retried worker",
            "worker_launch": launch_current.to_string(),
            "status": "completed",
            "outcome": "completed",
            "retries": [{
                "attempt": 1,
                "harness": "claude",
                "worker_launch": launch_old.to_string(),
                "outcome": "failed"
            }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("fork-owner.json"),
        json!({
            "schema_version": "stateroot.delegation.v2",
            "id": "fork-owner",
            "attempt": 1,
            "harness": "claude",
            "task": "fork owner row",
            "fork_id": "related-fork",
            "status": "completed",
            "outcome": "completed"
        })
        .to_string(),
    )
    .unwrap();
    write_link(launch_valid, &json!(valid_claude.address));
    write_link(launch_wrong, &json!(independent.address));
    write_link(
        launch_unregistered,
        &json!("00000000000000000000000000000000"),
    );
    write_link(launch_malformed, &json!("fork:related-fork"));
    write_link(launch_corrupt, &json!("ignored"));
    write_link(launch_wrong_fork, &json!(independent.address));
    write_link(launch_current, &json!(current_codex.address));
    write_link(launch_old, &json!(old_claude.address));
    let corrupt_path = mail.worker_path(launch_corrupt);
    std::fs::write(&corrupt_path, b"{broken").unwrap();

    let fork_mail = Mailbox::open(&fork_path).unwrap();
    let fork_peer = fork_mail.join("claude", "fork-worker").unwrap();
    let launch_fork_valid = uuid::Uuid::new_v4();
    let launch_fork_wrong = uuid::Uuid::new_v4();
    write_link(launch_fork_valid, &json!(fork_peer.address));
    write_link(launch_fork_wrong, &json!(trunk_claude.address));
    let fork_dir = fork_path.join(".stateroot/delegations");
    std::fs::create_dir_all(&fork_dir).unwrap();
    for (id, task, launch) in [
        (
            "fork-child-valid",
            "valid related fork worker",
            launch_fork_valid,
        ),
        (
            "fork-child-wrong",
            "trunk peer on fork row",
            launch_fork_wrong,
        ),
    ] {
        std::fs::write(
            fork_dir.join(format!("{id}.json")),
            json!({
                "schema_version": "stateroot.delegation.v2",
                "id": id,
                "attempt": 1,
                "harness": "claude",
                "task": task,
                "caller_fork": "related-fork",
                "fork_id": "related-fork",
                "worker_launch": launch.to_string(),
                "status": "completed",
                "outcome": "completed"
            })
            .to_string(),
        )
        .unwrap();
    }

    let cli = || stateroot(config.path(), user.path(), cwd);
    let listed = cli()
        .args(["delegate", "list", "--json"])
        .assert()
        .success();
    let list: Value = serde_json::from_slice(&listed.get_output().stdout).unwrap();
    let row = |section: &str, id: &str| -> Value {
        list[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing {section} row {id}: {list}"))
    };
    let valid = row("records", "valid-link");
    assert_eq!(valid["worker_link"]["status"], "verified", "{valid}");
    assert_eq!(
        valid["worker_link"]["address"].as_str(),
        Some(valid_claude.address.as_str())
    );
    let retry = row("records", "retry-link");
    assert_eq!(retry["worker_link"]["status"], "verified", "{retry}");
    assert_eq!(
        retry["worker_link"]["address"].as_str(),
        Some(current_codex.address.as_str())
    );
    let retries = retry["retries"].as_array().unwrap();
    assert_eq!(retries.len(), 1);
    assert_eq!(retries[0]["worker_link"]["status"], "verified", "{retry}");
    assert_eq!(
        retries[0]["worker_link"]["address"].as_str(),
        Some(old_claude.address.as_str())
    );
    let related_valid = row("related", "fork-child-valid");
    assert_eq!(
        related_valid["worker_link"]["status"], "verified",
        "{related_valid}"
    );
    assert_eq!(
        related_valid["worker_link"]["address"].as_str(),
        Some(fork_peer.address.as_str())
    );
    let expected_unknowns = [
        (
            "records",
            "wrong-harness",
            "worker identity or checkout changed",
        ),
        ("records", "unregistered-link", "not a registered peer"),
        ("records", "malformed-link", "not a native session address"),
        ("records", "corrupt-link", "not valid JSON"),
        (
            "records",
            "wrong-fork",
            "no longer matches the recorded fork",
        ),
        (
            "related",
            "fork-child-wrong",
            "worker identity or checkout changed",
        ),
    ];
    let private_paths = [
        cwd.to_string_lossy().into_owned(),
        fork_path.to_string_lossy().into_owned(),
    ];
    for (section, id, needle) in expected_unknowns {
        let unknown = row(section, id);
        assert_eq!(
            unknown["worker_link"]["status"], "unknown",
            "{id}: {unknown}"
        );
        assert!(
            unknown["worker_link"]["address"].is_null(),
            "{id}: {unknown}"
        );
        let reason = unknown["worker_link"]["reason"].as_str().unwrap_or("");
        assert!(
            reason.contains(needle),
            "{id} reason {reason:?} missing {needle}"
        );
        for private in &private_paths {
            assert!(
                !reason.contains(private),
                "{id} reason leaked a private path: {reason}"
            );
        }
    }
    let sessions = list["sessions"].as_array().unwrap();
    let visible = |address: &str| sessions.iter().any(|session| session["address"] == address);
    assert!(
        visible(&independent.address),
        "independent session hidden: {list}"
    );
    assert!(
        visible(&trunk_claude.address),
        "wrong-checkout link hid independent session: {list}"
    );
    for linked in [
        &valid_claude.address,
        &old_claude.address,
        &current_codex.address,
        &fork_peer.address,
    ] {
        assert!(
            !visible(linked),
            "verified link was not collected: {linked}"
        );
    }

    let status = |cwd: &Path, id: &str| -> Value {
        let output = stateroot(config.path(), user.path(), cwd)
            .args(["delegate", "status", id, "--json"])
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let valid_status = status(cwd, "valid-link");
    assert_eq!(
        valid_status["coordination"]["worker_link"]["status"],
        "verified"
    );
    assert_eq!(
        valid_status["coordination"]["worker_link"]["address"].as_str(),
        Some(valid_claude.address.as_str())
    );
    let retry_status = status(cwd, "retry-link");
    assert_eq!(
        retry_status["coordination"]["worker_link"]["status"],
        "verified"
    );
    assert_eq!(
        retry_status["coordination"]["worker_link"]["address"].as_str(),
        Some(current_codex.address.as_str())
    );
    let wrong_status = status(cwd, "wrong-harness");
    assert!(wrong_status["worker"]["address"].is_null());
    assert_eq!(
        wrong_status["coordination"]["worker_link"]["status"],
        "unknown"
    );
    assert!(wrong_status["coordination"]["worker_link"]["address"].is_null());
    assert_eq!(
        wrong_status["coordination"]["worker_link"]["reason"],
        row("records", "wrong-harness")["worker_link"]["reason"]
    );
    let fork_status = status(&fork_path, "fork-child-valid");
    assert_eq!(
        fork_status["coordination"]["worker_link"]["status"], "verified",
        "{fork_status}"
    );
    assert_eq!(
        fork_status["coordination"]["worker_link"]["address"].as_str(),
        Some(fork_peer.address.as_str())
    );
}

#[cfg(unix)]
#[test]
fn credential_presence_is_reported_without_retaining_secrets() {
    let (config, user) = homes();
    let project = tempfile::tempdir().unwrap();
    init_project(config.path(), user.path(), project.path());
    let (_bin, path) =
        fake_isolated_bin(&[("codex", &argv_logging_harness("", "conclusion: codex ran"))]);
    let secret = "sk-test-secret-do-not-retain-12345";
    let cli = || stateroot(config.path(), user.path(), project.path());
    let present = cli()
        .env("PATH", &path)
        .env("OPENAI_API_KEY", secret)
        .env_remove("CODEX_HOME")
        .args([
            "delegate",
            "--to",
            "codex",
            "--task",
            "credential presence",
            "--key",
            "cred-present",
            "--json",
        ])
        .assert()
        .success();
    let envelope = String::from_utf8(present.get_output().stdout.clone()).unwrap();
    assert!(!envelope.contains(secret), "record must not retain secret");
    let envelope: serde_json::Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["status"],
        "verified"
    );
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["sources"][0]["name"],
        "OPENAI_API_KEY"
    );
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["sources"][0]["present"],
        true
    );
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["retained"],
        false
    );
    let record = wait_for_outcome(project.path(), 40);
    assert_eq!(record["outcome"], "completed");
    let log =
        std::fs::read_to_string(project.path().join(record["log"].as_str().expect("log"))).unwrap();
    assert!(!log.contains(secret), "log must not retain secret");

    let unavailable = cli()
        .env("PATH", &path)
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_HOME")
        .args([
            "delegate",
            "--to",
            "codex",
            "--task",
            "credential absence",
            "--key",
            "cred-unavailable",
            "--json",
        ])
        .assert()
        .success();
    let envelope: serde_json::Value =
        serde_json::from_slice(&unavailable.get_output().stdout).unwrap();
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["status"],
        "unavailable"
    );
    assert_eq!(
        envelope["runtime"]["prerequisites"]["credentials"]["sources"][0]["present"],
        false
    );
    assert_eq!(wait_for_outcome(project.path(), 40)["outcome"], "completed");
}

#[cfg(unix)]
#[test]
fn parent_retry_keeps_failed_attempt_history_but_only_offers_current_result() {
    use stateroot_core::peers::Mailbox;
    let (cfg, home) = homes();
    let dir = tempfile::tempdir().unwrap();
    let (cfg, home, cwd) = (cfg.path(), home.path(), dir.path());
    init_project(cfg, home, cwd);
    let mail = Mailbox::open(cwd).unwrap();
    let parent = mail.join("cursor", "parent-notices").unwrap();
    let (_bin,path)=fake_claude("#!/bin/sh\nif [ \"$1\" = --version ]; then echo fixture; exit 0; fi\nif [ ! -f retry-ok ]; then exit 6; fi\necho finished\n");
    let run = |number: u64| {
        stateroot(cfg, home, cwd)
            .env("PATH", &path)
            .args([
                "delegate",
                "--to",
                "claude",
                "--key",
                "retry-parent",
                "--task",
                "same work",
                "--as",
                &parent.address,
            ])
            .assert()
            .success();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            if let Some(notice) = mail
                .inbox(&parent, 10)
                .unwrap()
                .into_iter()
                .find(|m| m.links.as_ref().and_then(|l| l.worker_attempt) == Some(number))
            {
                return notice;
            }
            assert!(
                std::time::Instant::now() < end,
                "no attempt {number} notice"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let failed = run(1);
    assert!(failed.text.contains("Exit code 6."));
    std::fs::write(cwd.join("retry-ok"), "ok").unwrap();
    let current = run(2);
    let pending = mail.inbox(&parent, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].thread, current.thread);
    assert!(pending[0].text.contains("status completed"));
    let history = read_records(cwd);
    assert_eq!(history[0]["retries"][0]["outcome"], "failed");
    assert_eq!(mail.delivery(&failed).unwrap().state, "superseded");
    assert!(mail
        .offer_thread(&parent, None, &failed.thread)
        .unwrap()
        .is_none());
    // A dashboard poll, even with an inherited thread ID, is not a review.
    stateroot(cfg, home, cwd)
        .env("CURSOR_CONVERSATION_ID", &parent.session)
        .args(["delegate", "status", "retry-parent", "--json"])
        .assert()
        .success();
    assert!(mail.delivery(&current).unwrap().pending());
    // Conflicting inherited session variables must not pick a parent.
    stateroot(cfg, home, cwd)
        .env("CURSOR_CONVERSATION_ID", &parent.session)
        .env("CLAUDE_CODE_SESSION_ID", "other-session")
        .args(["delegate", "status", "retry-parent"])
        .assert()
        .success();
    assert!(mail.delivery(&current).unwrap().pending());
    stateroot(cfg, home, cwd)
        .env("CURSOR_CONVERSATION_ID", &parent.session)
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEBUDDY_SESSION_ID")
        .args(["delegate", "status", "retry-parent"])
        .assert()
        .success();
    assert_eq!(mail.delivery(&current).unwrap().state, "reviewed");
    assert!(!mail.delivery(&current).unwrap().presented);
    assert!(mail.offer(&parent, None).unwrap().is_none());
}
