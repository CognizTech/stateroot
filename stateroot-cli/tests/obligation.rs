//! `stateroot obligation` lifecycle: creation, idempotent retry, UTC and
//! relative deadlines, overdue surfacing, snooze, completion, cancellation,
//! assignment, corrupt-event preservation, concurrent appends.

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::process::Command;

use assert_cmd::assert::Assert;
use support::{homes, init_project, stateroot};

fn stdout_of(out: Assert) -> String {
    String::from_utf8(out.get_output().stdout.clone()).expect("utf8")
}

fn obligations_dir(project: &Path) -> std::path::PathBuf {
    project.join(".stateroot").join("obligations")
}

/// Extract the first obligation id from a definition file.
fn only_obligation_id(project: &Path) -> String {
    let entries: Vec<_> = std::fs::read_dir(obligations_dir(project))
        .expect("obligations dir")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected exactly one obligation definition"
    );
    let text = std::fs::read_to_string(entries[0].path()).expect("read definition");
    let value: serde_json::Value = serde_json::from_str(&text).expect("definition json");
    value["id"].as_str().expect("id").to_string()
}

#[test]
fn obligation_add_due_and_relative_and_idempotent_retry() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // RFC3339 due is normalized to UTC.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Review the campaign at +24h",
            "--due",
            "2026-10-02T12:00:00+02:00",
        ])
        .assert()
        .success();
    assert!(stdout_of(out).contains("due 2026-10-02T10:00:00Z"));

    // Relative due lands ~24h out (UTC).
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Weekly metrics review",
            "--in",
            "24h",
        ])
        .assert()
        .success();
    assert!(stdout_of(out).contains("due 20"));

    // Idempotent retry: the same operation id returns the same obligation.
    let first = stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Idempotent me",
            "--operation-id",
            "op-123",
        ])
        .assert()
        .success();
    let second = stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Idempotent me",
            "--operation-id",
            "op-123",
        ])
        .assert()
        .success();
    assert!(stdout_of(second).contains("already recorded"));
    let _ = first;
    let count = std::fs::read_dir(obligations_dir(project.path()))
        .expect("dir")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .count();
    assert_eq!(count, 3, "retry must not duplicate (3 real adds, no 4th)");

    // Bad inputs are usage errors.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "add", "--task", "x", "--in", "7x"])
        .assert()
        .failure();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "add", "--task", "x", "--due", "not-a-date"])
        .assert()
        .failure();
}

#[test]
fn obligation_overdue_snooze_done_cancel_flow() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Past-due review",
            "--due",
            "2020-01-01T00:00:00Z",
            "--assign",
            "kimi",
        ])
        .assert()
        .success();
    let id = only_obligation_id(project.path());

    // Overdue surfaces in list with the assignment.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list"])
        .assert()
        .success();
    let list = stdout_of(out);
    assert!(list.contains("due"), "list: {list}");
    assert!(list.contains("Past-due review"), "list: {list}");
    assert!(list.contains("kimi"), "list: {list}");

    // Snooze suppresses the due surfacing.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "snooze",
            &id,
            "--until",
            "2999-01-01T00:00:00Z",
        ])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list"])
        .assert()
        .success();
    let list = stdout_of(out);
    assert!(list.contains("snoozed"), "list: {list}");
    assert!(!list.contains("due  2020"), "list: {list}");

    // Done requires evidence; the receipt shows it.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "done", &id, "--evidence", ""])
        .assert()
        .failure();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "done",
            &id,
            "--evidence",
            "report published to the wiki",
        ])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "show", &id])
        .assert()
        .success();
    let show = stdout_of(out);
    assert!(show.contains("state:     done"), "show: {show}");
    assert!(
        show.contains("evidence:  report published to the wiki"),
        "show: {show}"
    );
    // Terminal obligations are hidden without --all.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list"])
        .assert()
        .success();
    assert!(stdout_of(out).contains("no obligations"));
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list", "--all"])
        .assert()
        .success();
    assert!(stdout_of(out).contains("done"));

    // Re-completing a terminal obligation is an error.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "done", &id, "--evidence", "again"])
        .assert()
        .failure();

    // Cancel records the reason.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "add", "--task", "Drop me"])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list"])
        .assert()
        .success();
    let list = stdout_of(out);
    assert!(list.contains("Drop me"), "list: {list}");
    let cancel_id = {
        let entries: Vec<_> = std::fs::read_dir(obligations_dir(project.path()))
            .expect("dir")
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .collect();
        let mut found = String::new();
        for entry in entries {
            let text = std::fs::read_to_string(entry.path()).expect("read");
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            if value["task"].as_str() == Some("Drop me") {
                found = value["id"].as_str().expect("id").to_string();
            }
        }
        assert!(!found.is_empty());
        found
    };
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "cancel", &cancel_id, "--reason", "superseded"])
        .assert()
        .success();
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "show", &cancel_id])
        .assert()
        .success();
    let show = stdout_of(out);
    assert!(show.contains("state:     cancelled"), "show: {show}");
    assert!(show.contains("superseded"), "show: {show}");
}

#[test]
fn obligation_mutation_idempotency_and_corrupt_events_preserved() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "add", "--task", "Mutate me once"])
        .assert()
        .success();
    let id = only_obligation_id(project.path());

    // Same mutation operation id twice: the second is a no-op, not a
    // duplicate event and not an error.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "done",
            &id,
            "--evidence",
            "proved",
            "--operation-id",
            "mut-1",
        ])
        .assert()
        .success();
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "done",
            &id,
            "--evidence",
            "proved",
            "--operation-id",
            "mut-1",
        ])
        .assert()
        .success();
    let events_path = obligations_dir(project.path()).join("events.jsonl");
    let events = std::fs::read_to_string(&events_path).expect("events");
    let done_events = events
        .lines()
        .filter(|l| l.contains("\"kind\":\"done\""))
        .count();
    assert_eq!(done_events, 1, "events: {events}");

    // A corrupt line is preserved on disk and counted, never deleted.
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .expect("open events");
    writeln!(file, "{{not valid json").expect("write corrupt");
    drop(file);
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["obligation", "list", "--json"])
        .assert()
        .success();
    let payload: serde_json::Value = serde_json::from_str(&stdout_of(out)).expect("json payload");
    assert_eq!(payload["corrupt_events"], 1);
    assert_eq!(payload["schema_version"], "stateroot.obligations.v1");
    let after = std::fs::read_to_string(&events_path).expect("events after");
    assert!(
        after.contains("{not valid json"),
        "corrupt line must be preserved: {after}"
    );
}

#[test]
fn obligation_concurrent_adds_lose_nothing() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Exercise a legitimate owner lasting longer than the generic short-lock
    // budget, as durable writes can do on a contended Windows filesystem.
    let held = stateroot_core::safe_io::ResourceLock::acquire(
        project
            .path()
            .join(".stateroot")
            .join(stateroot_core::obligations::LOCK_REL),
    )
    .expect("hold obligation writer");
    let mut handles = Vec::new();
    for n in 0..6 {
        let config = config_home.path().to_path_buf();
        let user = user_home.path().to_path_buf();
        let proj = project.path().to_path_buf();
        handles.push(std::thread::spawn(move || {
            stateroot(&config, &user, &proj)
                .args([
                    "obligation",
                    "add",
                    "--task",
                    &format!("concurrent task {n}"),
                ])
                .assert()
                .success();
        }));
    }
    std::thread::sleep(std::time::Duration::from_millis(1200));
    drop(held);
    for handle in handles {
        handle.join().expect("thread");
    }
    let definitions = std::fs::read_dir(obligations_dir(project.path()))
        .expect("dir")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .count();
    assert_eq!(definitions, 6);
    let events = std::fs::read_to_string(obligations_dir(project.path()).join("events.jsonl"))
        .expect("events");
    let created = events
        .lines()
        .filter(|l| l.contains("\"kind\":\"created\""))
        .count();
    assert_eq!(created, 6, "events: {events}");
}

#[test]
fn obligation_add_binds_plan_and_projection_updates() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // A due obligation lands in the machine-local continuity projection the
    // mutation-time reconcile writes.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args([
            "obligation",
            "add",
            "--task",
            "Projection check",
            "--due",
            "2020-06-01T00:00:00Z",
        ])
        .assert()
        .success();
    let projection_path = project
        .path()
        .join(".stateroot")
        .join("local/projections/continuity.v1.json");
    let text = std::fs::read_to_string(&projection_path).expect("projection written");
    let projection: serde_json::Value = serde_json::from_str(&text).expect("projection json");
    assert_eq!(projection["schema_version"], "stateroot.continuity.v1");
    let kinds: Vec<&str> = projection["attention"]
        .as_array()
        .expect("attention array")
        .iter()
        .filter_map(|item| item["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"obligation_due"), "projection: {kinds:?}");
    // Stable attention ids survive reconciles.
    let ids: Vec<&str> = projection["attention"]
        .as_array()
        .expect("attention")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.iter().any(|id| id.starts_with("obligation_due:")));

    let _ = Command::new("true");
}

#[test]
fn scheduled_work_survives_service_restart_and_stays_with_the_exact_session() {
    use stateroot_core::{obligations, peers::Mailbox};
    let (config, user) = homes();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    init_project(config.path(), user.path(), project);
    let mailbox = Mailbox::open(project).unwrap();
    let other = mailbox.join("claude", "other").unwrap();
    let target = mailbox.join("claude", "target").unwrap();
    let cli = || stateroot(config.path(), user.path(), project);
    let create = |args: &[&str]| {
        let out = cli()
            .args([
                "schedule",
                "add",
                "--actor",
                "codex",
                "--due",
                "2025-01-01T00:00:00Z",
                "--json",
            ])
            .args(args)
            .assert()
            .success();
        serde_json::from_slice::<obligations::Obligation>(&out.get_output().stdout).unwrap()
    };
    let req = [
        "--task",
        "review",
        "--assign",
        "claude-code",
        "--session",
        "target",
        "--every",
        "1h",
        "--operation-id",
        "review",
    ];
    let review = create(&req);
    assert_eq!(create(&req).id, review.id);
    assert_eq!(review.created_by, "codex");
    let mut changed = req;
    changed[5] = "other";
    cli()
        .args(["schedule", "add", "--due", "2025-01-01T00:00:00Z"])
        .args(changed)
        .assert()
        .failure();
    let skipped = create(&["--task", "cancelled", "--peer", &other.address]);
    cli()
        .args([
            "schedule",
            "cancel",
            &skipped.id,
            "--reason",
            "done elsewhere",
        ])
        .assert()
        .success();
    let later = create(&["--task", "later", "--peer", &other.address]);
    cli()
        .args([
            "schedule",
            "snooze",
            &later.id,
            "--until",
            "2099-05-10T08:00:00Z",
        ])
        .assert()
        .success();
    cli()
        .args([
            "obligation",
            "add",
            "--task",
            "legacy",
            "--assign",
            "claude",
            "--due",
            "2024-01-01T00:00:00Z",
        ])
        .assert()
        .success();
    let mut altered = review.clone();
    altered.task = "replacement".into();
    assert!(!obligations::schedule::armed(
        project,
        config.path(),
        &altered
    ));
    assert!(!obligations::schedule::armed(project, user.path(), &review));

    // Wait for the actual service to handle two distinct due tasks rather
    // than sleeping for a particular number of milliseconds on a CI host.
    for pass in 0..2 {
        let probe = create(&["--task", &format!("scan {pass}"), "--peer", &target.address]);
        let mut service = Command::new(assert_cmd::cargo::cargo_bin("stateroot"))
            .current_dir(project)
            .env("STATEROOT_HOME", config.path())
            .env("STATEROOT_TEST_HOME", user.path())
            .env("STATEROOT_TEST_CMD_PROBES", "")
            .args(["service", "run"])
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let observed = loop {
            let loaded = obligations::list(project);
            if [probe.id.as_str(), review.id.as_str()].iter().all(|id| {
                loaded
                    .iter()
                    .any(|o| o.id == *id && o.last_run.as_ref().is_some_and(|r| r.thread.is_some()))
            }) {
                break true;
            }
            if service.try_wait().unwrap().is_some() || std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let _ = service.kill();
        let _ = service.wait();
        assert!(observed, "service scan {pass} did not complete");
        let owner = stateroot_core::continuity::read_continuity_owner(config.path())
            .expect("a direct service run records ownership before publishing its heartbeat");
        assert_eq!(owner.owner, "standalone");
        assert_eq!(owner.desired_state, "running");
    }
    let inbox = mailbox.inbox(&target, 20).unwrap();
    assert_eq!(inbox.len(), 3);
    assert_eq!(
        inbox.iter().filter(|m| m.text.contains("review")).count(),
        1
    );
    assert!(mailbox.inbox(&other, 20).unwrap().is_empty());
    let current = obligations::load(project, &review.id).unwrap();
    assert!(current.due_at > review.due_at);
    let run = current.last_run.as_ref().unwrap();
    assert_eq!(run.state, "queued");
    assert!(run.evidence.is_none());
    for bad in ["wrong", ""] {
        cli()
            .args([
                "schedule",
                "done",
                &review.id,
                "--run",
                bad,
                "--evidence",
                "stale",
            ])
            .assert()
            .failure();
    }
    cli()
        .args([
            "schedule",
            "done",
            &review.id,
            "--run",
            &run.id,
            "--evidence",
            "verified",
        ])
        .assert()
        .success();
    let recorded = obligations::load(project, &review.id).unwrap();
    assert!(!recorded.state().is_terminal());
    assert_eq!(
        recorded.last_run.unwrap().evidence.as_deref(),
        Some("verified")
    );
}

#[cfg(unix)]
#[test]
fn native_schedule_move_requires_a_confirmed_pause_and_replays_once() {
    use std::os::unix::fs::PermissionsExt;
    let (config, home) = homes();
    let dir = tempfile::tempdir().unwrap();
    init_project(config.path(), home.path(), dir.path());
    let mail = stateroot_core::peers::Mailbox::open(dir.path()).unwrap();
    let target = mail.join("commandcode", "recipient").unwrap();
    let cli = || {
        let mut c = stateroot(config.path(), home.path(), dir.path());
        c.env("PATH", home.path());
        c
    };
    let binary = home.path().join("openclaw");
    std::fs::write(&binary,r#"#!/bin/sh
set -eu
if [ "$2" = disable ]; then
    [ "$3" = daily ] || exit 1
    echo disable >> calls
    if [ -e allow ]; then : > paused; fi
    exit 0
fi
[ "$2" = list ] && [ "$3" = --all ] || exit 1
enabled=true
if [ -e paused ]; then enabled=false; fi
printf '{"jobs":[{"id":"daily","enabled":%s,"schedule":{"kind":"cron","expr":"0 8 * * *","tz":"Asia/Shanghai"},"payload":{"kind":"agentTurn","message":"review"}}]}' "$enabled"
"#).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let args = [
        "schedule",
        "move",
        "openclaw",
        "daily",
        "--peer",
        &target.address,
        "--json",
    ];
    cli()
        .args(["schedule", "native", "--source", "openclaw", "--json"])
        .assert()
        .success();
    cli().args(args).arg("--preview").assert().success();
    assert!(!dir.path().join("calls").exists());
    cli().args(args).assert().failure();
    assert!(stateroot_core::obligations::list(dir.path()).is_empty());
    std::fs::write(dir.path().join("allow"), "").unwrap();
    let first = stdout_of(cli().args(args).assert().success());
    assert_eq!(first, stdout_of(cli().args(args).assert().success()));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let jobs = stateroot_core::obligations::list(dir.path());
    assert_eq!(jobs.len(), 1);
    assert!(stateroot_core::obligations::schedule::armed(
        dir.path(),
        config.path(),
        &jobs[0]
    ));
    assert!(jobs[0].due_at.as_ref().unwrap().ends_with("T00:00:00Z"));
}
