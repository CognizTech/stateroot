//! `stateroot service`: single-instance resident loop, registry-wide
//! reconciliation, heartbeat, restart safety, bounded log, and graceful
//! degradation when OS registration is unavailable.

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::process::{Child, Command};

use support::{homes, init_project, stateroot};

/// Raw spawn (the resident loop never returns, so assert_cmd's run-to-
/// completion API does not fit).
fn spawn_service(config_home: &Path, user_home: &Path, cwd: &Path) -> Child {
    let exe = assert_cmd::cargo::cargo_bin("stateroot");
    Command::new(exe)
        .args(["service", "run"])
        .env("STATEROOT_HOME", config_home)
        .env("STATEROOT_TEST_HOME", user_home)
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("spawn service")
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_manager_descriptor_causes_zero_mutations_and_retains_controls() {
    use std::os::unix::fs::PermissionsExt as _;
    for loaded_foreign in [false, true] {
        let (config_home, user_home) = homes();
        let project = tempfile::tempdir().unwrap();
        init_project(config_home.path(), user_home.path(), project.path());
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["service", "install"])
            .assert()
            .success();
        let registration = config_home
            .path()
            .join("continuity-service.registration.json");
        let mut reg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registration).unwrap()).unwrap();
        reg["kind"] = serde_json::json!("systemd-user");
        std::fs::write(&registration, serde_json::to_vec(&reg).unwrap()).unwrap();
        let xdg = user_home.path().join("xdg");
        let dir = xdg.join("systemd/user");
        std::fs::create_dir_all(&dir).unwrap();
        let unit = dir.join("stateroot-continuity.service");
        let text = if loaded_foreign {
            format!("[Unit]\nDescription=StateRoot continuity service (deterministic local reconciliation)\n\n[Service]\nType=simple\nEnvironment=\"STATEROOT_HOME={}\"\nExecStart=\"{}\" service run\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",config_home.path().display(),reg["exe"].as_str().unwrap())
        } else {
            "foreign descriptor; mentions stateroot but is not ours\n".into()
        };
        std::fs::write(&unit, &text).unwrap();
        let bin = user_home.path().join("fake-bin");
        std::fs::create_dir(&bin).unwrap();
        let manager = bin.join("systemctl");
        std::fs::write(&manager,"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FIXTURE_MANAGER_LOG\"\ncase \"$*\" in\n *FragmentPath*) printf '%s\\n' \"$FIXTURE_UNIT\";;\n *ExecStart*) echo '{ path=/foreign/exe ; argv[]=/foreign/exe service run ; }';;\n *Environment*) printf 'STATEROOT_HOME=%s\\n' \"$STATEROOT_HOME\";;\n *is-system-running*) echo running;;\n *) echo MUTATION >> \"$FIXTURE_MANAGER_LOG\";exit 0;;\nesac\n").unwrap();
        std::fs::set_permissions(&manager, std::fs::Permissions::from_mode(0o700)).unwrap();
        let log = user_home.path().join("manager.log");
        let initial = std::fs::read(&registration).unwrap();
        let intent = std::fs::read(owner_path(config_home.path())).unwrap();
        for command in ["start", "stop", "remove", "install"] {
            let mut cmd = stateroot(config_home.path(), user_home.path(), project.path());
            cmd.env_remove("STATEROOT_TEST_CMD_PROBES")
                .env("PATH", &bin)
                .env("HOME", user_home.path())
                .env("XDG_CONFIG_HOME", &xdg)
                .env("FIXTURE_MANAGER_LOG", &log)
                .env("FIXTURE_UNIT", &unit)
                .env("STATEROOT_NO_AUTO_UPDATE", "1")
                .args(["service", command])
                .assert()
                .failure();
            assert_eq!(std::fs::read(&unit).unwrap(), text.as_bytes());
            assert_eq!(std::fs::read(&registration).unwrap(), initial);
            assert_eq!(
                std::fs::read(owner_path(config_home.path())).unwrap(),
                intent
            );
        }
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(!calls.contains("MUTATION"), "{calls}");
    }
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn same_path_replacement_rearms_verified_predecessor() {
    let (config_home, user_home) = homes();
    let mut config = stateroot_core::config::AppConfig::default();
    config.continuity.poll_interval_seconds = 5;
    stateroot_core::config::save_config(config_home.path(), &config).unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(config_home.path(), user_home.path(), project.path());
    let executable = user_home.path().join(if cfg!(windows) {
        "installed-stateroot.exe"
    } else {
        "installed-stateroot"
    });
    std::fs::copy(assert_cmd::cargo::cargo_bin("stateroot"), &executable).unwrap();
    let installed_cmd = || {
        let mut c = assert_cmd::Command::new(&executable);
        c.current_dir(project.path())
            .env("STATEROOT_HOME", config_home.path())
            .env("STATEROOT_TEST_HOME", user_home.path())
            .env("STATEROOT_TEST_CMD_PROBES", "")
            .env("STATEROOT_NO_AUTO_UPDATE", "1");
        c
    };
    installed_cmd()
        .args(["service", "install"])
        .assert()
        .success();
    let registration = config_home
        .path()
        .join("continuity-service.registration.json");
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registration).unwrap()).unwrap();
    let mut predecessor = Command::new(&executable)
        .args(["service", "run"])
        .env("STATEROOT_HOME", config_home.path())
        .env("STATEROOT_TEST_HOME", user_home.path())
        .env("STATEROOT_TEST_CMD_PROBES", "")
        .env("STATEROOT_NO_AUTO_UPDATE", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(
        || heartbeat_path(config_home.path()).exists(),
        "owned predecessor heartbeat",
    );
    let first_beat: serde_json::Value =
        serde_json::from_slice(&std::fs::read(heartbeat_path(config_home.path())).unwrap())
            .unwrap();
    let replacement = user_home.path().join("replacement");
    std::fs::copy(assert_cmd::cargo::cargo_bin("stateroot"), &replacement).unwrap();
    std::fs::rename(&executable, user_home.path().join("parked-predecessor")).unwrap();
    std::fs::rename(&replacement, &executable).unwrap();
    // A later beat must still describe the running predecessor, not the new
    // file at its original pathname. Exercise both native rename semantics.
    wait_for(
        || {
            let beat: serde_json::Value =
                serde_json::from_slice(&std::fs::read(heartbeat_path(config_home.path())).unwrap())
                    .unwrap();
            if beat["beat_at"] == first_beat["beat_at"] {
                return false;
            }
            assert_eq!(beat["exe"], first_beat["exe"]);
            assert_eq!(beat["exe_identity"], first_beat["exe_identity"]);
            true
        },
        "post-replacement predecessor heartbeat",
    );
    installed_cmd()
        .args(["service", "install"])
        .assert()
        .success();
    wait_for(
        || predecessor.try_wait().unwrap().is_some(),
        "same-path predecessor exit",
    );
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registration).unwrap()).unwrap();
    assert_eq!(before["exe"], after["exe"]);
    assert_ne!(before["exe_identity"], after["exe_identity"]);
    assert_eq!(
        Path::new(after["config_home"].as_str().unwrap()),
        config_home.path()
    );
}

fn heartbeat_path(config_home: &Path) -> std::path::PathBuf {
    config_home.join("continuity-service.heartbeat.json")
}

fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
    for _ in 0..200 {
        if predicate() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn copied_actual_heartbeat_from_other_config_never_authorizes_signal() {
    let (first_home, user_home) = homes();
    let second_home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_project(first_home.path(), user_home.path(), project.path());
    stateroot(first_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    stateroot(second_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let mut first = spawn_service(first_home.path(), user_home.path(), project.path());
    wait_for(
        || heartbeat_path(first_home.path()).exists(),
        "owned heartbeat in first config",
    );
    let copied = std::fs::read(heartbeat_path(first_home.path())).unwrap();
    std::fs::write(heartbeat_path(second_home.path()), &copied).unwrap();
    let out = stateroot(second_home.path(), user_home.path(), project.path())
        .args(["service", "stop"])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("ownership unverified"));
    assert!(
        first.try_wait().unwrap().is_none(),
        "other-config process must survive"
    );
    assert_eq!(
        std::fs::read(heartbeat_path(second_home.path())).unwrap(),
        copied
    );
    let out = stateroot(second_home.path(), user_home.path(), project.path())
        .args(["service", "status", "--json"])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(status["running"], false);
    stateroot(first_home.path(), user_home.path(), project.path())
        .args(["service", "stop"])
        .assert()
        .success();
    wait_for(
        || first.try_wait().unwrap().is_some(),
        "owned first-config exit",
    );
}

#[test]
fn service_status_json_reports_unregistered_by_default() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "status", "--json"])
        .assert()
        .success();
    let payload: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("json");
    assert_eq!(payload["schema_version"], "stateroot.service-status.v1");
    assert_eq!(payload["enabled"], true);
    assert_eq!(payload["registered"], false);
    assert_eq!(payload["running"], false);

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "status"])
        .assert()
        .success();
    let human = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(human.contains("registered: no"), "human: {human}");
}

#[test]
fn resident_loop_is_single_instance_registry_wide_and_restart_safe() {
    let (config_home, user_home) = homes();
    let project_a = tempfile::tempdir().expect("project a");
    let project_b = tempfile::tempdir().expect("project b");
    init_project(config_home.path(), user_home.path(), project_a.path());
    init_project(config_home.path(), user_home.path(), project_b.path());

    // First instance: heartbeat appears and BOTH registered projects get a
    // projection — one service reconciles the whole registry.
    let mut first = spawn_service(config_home.path(), user_home.path(), project_a.path());
    wait_for(
        || heartbeat_path(config_home.path()).exists(),
        "first heartbeat",
    );
    wait_for(
        || {
            project_a
                .path()
                .join(".stateroot/local/projections/continuity.v1.json")
                .exists()
                && project_b
                    .path()
                    .join(".stateroot/local/projections/continuity.v1.json")
                    .exists()
                && std::fs::read(heartbeat_path(config_home.path()))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|beat| beat["projects_scanned"].as_u64().unwrap_or(0) >= 2)
        },
        "registry-wide projections",
    );
    let beat: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(heartbeat_path(config_home.path())).expect("heartbeat"),
    )
    .expect("heartbeat json");
    assert_eq!(beat["schema_version"], "stateroot.continuity-heartbeat.v1");
    assert_eq!(beat["pid"], first.id());
    assert!(beat["projects_scanned"].as_u64().unwrap_or(0) >= 2);

    // Second instance: exits immediately (single-instance lock), leaving
    // the first alive.
    let second = spawn_service(config_home.path(), user_home.path(), project_a.path());
    let output = second.wait_with_output().expect("second exits");
    assert!(output.status.success());

    first.kill().expect("kill first");
    let _ = first.wait();

    // Restart-safe: the stale lock from the killed process is reclaimed and
    // a fresh instance heartbeats again.
    let _ = std::fs::remove_file(heartbeat_path(config_home.path()));
    let mut third = spawn_service(config_home.path(), user_home.path(), project_a.path());
    wait_for(
        || heartbeat_path(config_home.path()).exists(),
        "restart heartbeat",
    );
    third.kill().expect("kill third");
    let _ = third.wait();
}

#[test]
fn install_without_os_registration_degrades_gracefully() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Probes are disabled in tests, so OS registration is unavailable: the
    // service must register the detached fallback and report honestly.
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("detached") || stdout.contains("registered"),
        "install: {stdout}"
    );
    let registration: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            config_home
                .path()
                .join("continuity-service.registration.json"),
        )
        .expect("registration file"),
    )
    .expect("registration json");
    // Probes are disabled: registration calls are skipped everywhere. The
    // descriptor chosen is platform-shaped — detached (native Linux/macOS),
    // wsl-schtasks (WSL), schtasks (native Windows) — and none of them
    // actually ran anything.
    let kind = registration["kind"].as_str().expect("kind");
    assert!(
        matches!(kind, "detached" | "wsl-schtasks" | "schtasks"),
        "kind: {kind}"
    );
    if kind == "detached" {
        assert!(registration["detail"]
            .as_str()
            .expect("detail")
            .contains("degraded"));
    }

    // No real detached process was spawned under test probes: status shows
    // registered-but-not-running (degraded coverage, hooks/CLI reconcile).
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "status", "--json"])
        .assert()
        .success();
    let payload: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("json");
    assert_eq!(payload["registered"], true);
    assert_eq!(payload["running"], false);

    // Remove cleans the registration up.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "remove"])
        .assert()
        .success();
    assert!(!config_home
        .path()
        .join("continuity-service.registration.json")
        .exists());
}

#[test]
fn disabled_continuity_refuses_to_run() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    std::fs::write(
        config_home.path().join("config.toml"),
        "[continuity]\nenabled = false\n",
    )
    .expect("config");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "run"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("disabled"), "run: {stdout}");
    assert!(!heartbeat_path(config_home.path()).exists());
}

// ---------------------------------------------------------------------
// WS3 C5/C6: honest lock taxonomy, registration validation, pid ownership
// ---------------------------------------------------------------------

fn registration_path(config_home: &Path) -> std::path::PathBuf {
    config_home.join("continuity-service.registration.json")
}

/// A live lock holder is reported as already-running; unverifiable
/// contention and I/O failures are NEVER already-running (C5 error
/// taxonomy), and each OS's real taxonomy is asserted honestly.
#[test]
fn run_distinguishes_live_lock_from_io_failure() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // (a) Live owner: this test process holds the lock; the service must
    // exit 0 saying already-running.
    let lock = config_home.path().join("continuity-service.lock");
    let _guard = stateroot_core::safe_io::ResourceLock::acquire_with_budget(&lock, 1, 1)
        .expect("acquire lock");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "run"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("already running"), "run: {stdout}");
    assert!(!heartbeat_path(config_home.path()).exists());
    drop(_guard);

    // (b) Unverifiable owner, cross-platform: a regular FILE with a
    // malformed owner record occupies the lock path. The service stays
    // fail-closed and reports an unverifiable owner.
    std::fs::remove_file(&lock).ok();
    std::fs::write(&lock, "not a lock owner record").expect("malformed owner file");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "run"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("unverifiable"),
        "held-unverifiable: {stdout}"
    );
    assert!(
        !stdout.contains("already running"),
        "an unverifiable owner is never already-running: {stdout}"
    );
    std::fs::remove_file(&lock).expect("cleanup malformed owner");

    // (c) A directory at the lock path retains each platform's lock
    // behavior. Unix reports unverifiable contention and Windows reports
    // a lock I/O failure, as with exclusive file creation.
    std::fs::create_dir_all(&lock).expect("lock as dir");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "run"])
        .assert();
    if cfg!(windows) {
        let out = out.failure();
        let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
        let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(
            stderr.contains("lock I/O failure") || stdout.contains("lock I/O failure"),
            "windows maps a directory lock to an I/O failure: {stdout} {stderr}"
        );
        assert!(
            !stdout.contains("already running"),
            "an I/O failure is never already-running: {stdout}"
        );
    } else {
        let out = out.success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(
            stdout.contains("unverifiable"),
            "unix maps a directory lock to unverifiable contention: {stdout}"
        );
        assert!(
            !stdout.contains("already running"),
            "unverifiable contention is never already-running: {stdout}"
        );
    }
    std::fs::remove_dir(&lock).expect("cleanup lock dir");

    // (d) True I/O failure: the config dir is read-only, so creating the
    // lock errors — the run FAILS and never says already-running.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = config_home.path();
        let original = std::fs::metadata(dir).expect("meta").permissions();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let probe = std::fs::File::create(dir.join("probe-write"));
        if probe.is_ok() {
            // Filesystem ignored the mode (root, some mounts) — no way to
            // simulate EACCES here.
            std::fs::remove_file(dir.join("probe-write")).ok();
            std::fs::set_permissions(dir, original).ok();
            return;
        }
        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .args(["service", "run"])
            .assert()
            .failure();
        let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
        let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(
            stderr.contains("lock I/O failure") || stdout.contains("lock I/O failure"),
            "io failure must surface as an error: {stdout} {stderr}"
        );
        assert!(
            !stdout.contains("already running"),
            "an I/O failure is never already-running: {stdout}"
        );
        std::fs::set_permissions(dir, original).expect("restore");
    }
}

/// Install validates the registration against the selected binary and
/// config home (C5); a drifted exe re-registers (C6 rearm path).
#[test]
fn install_records_and_revalidates_the_selected_binary() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let reg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(registration_path(config_home.path())).expect("registration"),
    )
    .expect("registration json");
    let exe = assert_cmd::cargo::cargo_bin("stateroot");
    assert_eq!(reg["exe"].as_str().expect("exe"), exe.display().to_string());
    assert_eq!(
        reg["config_home"].as_str().expect("config_home"),
        config_home.path().display().to_string()
    );

    // Idempotent: a second install with the same binary does not rewrite.
    let before = std::fs::read_to_string(registration_path(config_home.path())).expect("reg");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("already registered"), "install: {stdout}");
    assert_eq!(
        std::fs::read_to_string(registration_path(config_home.path())).expect("reg"),
        before
    );

    // A different build stamp at the SAME path requires rearm; manager
    // ownership must stay internally consistent, not forge a foreign action.
    let mut drifted: serde_json::Value = serde_json::from_str(&before).expect("reg");
    drifted["build_version"] = serde_json::json!("previous-build-fixture");
    std::fs::write(
        registration_path(config_home.path()),
        serde_json::to_string_pretty(&drifted).expect("json"),
    )
    .expect("write drifted");
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("re-registering"), "install: {stdout}");
    let reg: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(registration_path(config_home.path())).expect("registration"),
    )
    .expect("registration json");
    assert_eq!(reg["exe"].as_str().expect("exe"), exe.display().to_string());
}

/// stop() signals only a VERIFIED service pid (C6): a live foreign pid in
/// the heartbeat (a reused number) is never killed, and stop says so.
#[cfg(unix)]
#[test]
fn stop_never_signals_an_unverified_pid() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // A live process that is NOT a stateroot service.
    let mut sleeper = Command::new("sleep")
        .arg("30")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sleep");
    let foreign_pid = sleeper.id();

    // Register detached + heartbeat pointing at the foreign pid.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    std::fs::write(
        heartbeat_path(config_home.path()),
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": "stateroot.continuity-heartbeat.v1",
            "pid": foreign_pid,
            "beat_at": "2026-10-09T00:00:00Z",
            "version": "test",
            "exe": "",
        }))
        .expect("json"),
    )
    .expect("heartbeat");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "stop"])
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stderr.contains("ownership unverified") || stdout.contains("ownership unverified"),
        "stop must refuse blind signalling: {stdout} {stderr}"
    );
    // Unknown stop retains evidence/control rather than enabling a restart
    // to duplicate an instance whose ownership was not established.
    assert!(
        sleeper.try_wait().expect("wait").is_none(),
        "foreign pid must not be signalled"
    );
    assert!(heartbeat_path(config_home.path()).exists());
    sleeper.kill().expect("kill sleep");
    let _ = sleeper.wait();
}

/// stop() on a VERIFIED service pid terminates it within the shutdown bound
/// and clears the heartbeat (orphan prevention, C6).
#[test]
fn stop_terminates_verified_service_and_clears_heartbeat() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    let mut service = spawn_service(config_home.path(), user_home.path(), project.path());
    wait_for(|| heartbeat_path(config_home.path()).exists(), "heartbeat");
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "stop"])
        .assert()
        .success();
    wait_for(
        || service.try_wait().expect("wait").is_some(),
        "service exit",
    );
    assert!(!heartbeat_path(config_home.path()).exists());
}

/// Update-rearm shape (C6): a drifted registration re-registers AND the
/// running old-binary instance is replaced through the verified stop path —
/// never two instances, never an orphan.
#[test]
fn rearm_replaces_the_running_instance() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());

    // Register detached + start a real service instance.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let mut first = spawn_service(config_home.path(), user_home.path(), project.path());
    wait_for(
        || heartbeat_path(config_home.path()).exists(),
        "first heartbeat",
    );

    // The build stamp drifts while the verified manager action remains ours.
    let reg_path = registration_path(config_home.path());
    let mut reg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&reg_path).expect("reg")).expect("json");
    reg["build_version"] = serde_json::json!("previous-build-fixture");
    std::fs::write(&reg_path, serde_json::to_string_pretty(&reg).expect("json")).expect("write");

    // Install again: re-register + the old instance is stopped (verified
    // pid), and the heartbeat is cleared for the new instance to claim.
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    wait_for(|| service_pid_gone(&mut first), "old instance exit");
    let reg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&reg_path).expect("reg")).expect("json");
    let exe = assert_cmd::cargo::cargo_bin("stateroot");
    assert_eq!(reg["exe"].as_str().expect("exe"), exe.display().to_string());
}

fn write_cloud_registration(config_home: &Path, kind: &str, cloud_exe: &Path) {
    let registration = serde_json::json!({
        "schema_version": "stateroot.continuity-registration.v1",
        "kind": kind,
        "installed_at": "2026-01-01T00:00:00Z",
        "detail": format!("Cloud fixture ({kind})"),
        "exe": cloud_exe.display().to_string(),
        "config_home": config_home.display().to_string(),
        "exe_identity": "cloud-fixture-identity",
        "build_version": "0.1.10-dev.25+cloud",
    });
    std::fs::write(
        registration_path(config_home),
        serde_json::to_vec_pretty(&registration).expect("registration json"),
    )
    .expect("write cloud registration");
}

fn write_cloud_heartbeat(config_home: &Path, cloud_exe: &Path) {
    let heartbeat = serde_json::json!({
        "schema_version": "stateroot.continuity-heartbeat.v1",
        "pid": 0,
        "beat_at": "2020-01-01T00:00:00Z",
        "version": "0.1.10-dev.25+cloud",
        "exe": cloud_exe.display().to_string(),
        "config_home": config_home.display().to_string(),
    });
    std::fs::write(
        heartbeat_path(config_home),
        serde_json::to_vec_pretty(&heartbeat).expect("heartbeat json"),
    )
    .expect("write cloud heartbeat");
}

fn current_build_version(config_home: &Path, user_home: &Path, project: &Path) -> String {
    let out = stateroot(config_home, user_home, project)
        .arg("--version")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    stdout
        .trim()
        .strip_prefix("stateroot ")
        .expect("stateroot --version prefix")
        .to_string()
}

fn preserve_settings(config_home: &Path) -> (String, u64, bool) {
    let mut config = stateroot_core::config::load_config(config_home).expect("config");
    config.user_id = "cloud-shared-settings".into();
    config.continuity.poll_interval_seconds = 17;
    config.continuity.synthesis = true;
    stateroot_core::config::save_config(config_home, &config).expect("save config");
    (
        config.user_id,
        config.continuity.poll_interval_seconds,
        config.continuity.synthesis,
    )
}

fn assert_settings(config_home: &Path, expected: &(String, u64, bool)) {
    let config = stateroot_core::config::load_config(config_home).expect("config after");
    assert_eq!(config.user_id, expected.0);
    assert_eq!(config.continuity.poll_interval_seconds, expected.1);
    assert_eq!(config.continuity.synthesis, expected.2);
    assert!(config.continuity.enabled);
}

#[test]
fn cloud_owned_continuity_is_not_taken_over_by_install_or_schedule() {
    for (label, with_registration, kind, with_heartbeat) in [
        (
            "registration only / heartbeat offline",
            true,
            "detached",
            false,
        ),
        (
            "registration and offline heartbeat",
            true,
            "wsl-schtasks",
            true,
        ),
        (
            "heartbeat-only marker / no registration",
            false,
            "detached",
            true,
        ),
    ] {
        let (config_home, user_home) = homes();
        let project = tempfile::tempdir().expect("project");
        init_project(config_home.path(), user_home.path(), project.path());
        let settings = preserve_settings(config_home.path());
        let manifest_path = project.path().join(".stateroot/manifest.json");
        let manifest_before = std::fs::read(&manifest_path).expect("manifest");
        let data_path = project.path().join(".stateroot/local/cloud-keep.txt");
        std::fs::create_dir_all(data_path.parent().expect("data parent")).expect("data dir");
        std::fs::write(&data_path, b"project-data-sentinel").expect("data");

        let cloud_exe = user_home.path().join(".local/bin/stateroot");
        std::fs::create_dir_all(cloud_exe.parent().expect("cloud parent")).expect("cloud dir");
        std::fs::write(&cloud_exe, b"cloud-binary-fixture").expect("cloud binary");

        let xdg = user_home.path().join("xdg");
        let launcher = config_home.path().join("continuity-service.launcher.vbs");
        let task = config_home.path().join("continuity-service.task.xml");
        let unit = xdg.join("systemd/user/stateroot-continuity.service");
        let plist = user_home
            .path()
            .join("Library/LaunchAgents/dev.stateroot.continuity.plist");
        let sentinels: Vec<(std::path::PathBuf, &[u8])> = vec![
            (launcher.clone(), b"cloud-launcher-sentinel"),
            (task.clone(), b"cloud-task-sentinel"),
            (unit.clone(), b"cloud-systemd-sentinel"),
            (plist.clone(), b"cloud-launchd-sentinel"),
        ];
        for (path, body) in &sentinels {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("sentinel dir");
            std::fs::write(path, body).expect("sentinel");
        }
        if with_registration {
            write_cloud_registration(config_home.path(), kind, &cloud_exe);
        }
        if with_heartbeat {
            write_cloud_heartbeat(config_home.path(), &cloud_exe);
        }
        let registration_before = std::fs::read(registration_path(config_home.path())).ok();
        let heartbeat_before = std::fs::read(heartbeat_path(config_home.path())).ok();

        // Simulate an old task invoking the wrong binary. No real manager is used.
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["service", "run"])
            .timeout(std::time::Duration::from_secs(10))
            .assert()
            .success()
            .stderr(predicates::str::contains("Cloud-owned"));
        for command in ["start", "restart"] {
            stateroot(config_home.path(), user_home.path(), project.path())
                .args(["service", command])
                .assert()
                .failure()
                .stderr(predicates::str::contains("Cloud-owned"));
        }
        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", &xdg)
            .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
            .args(["install", "--json"])
            .assert()
            .success();
        let document: serde_json::Value =
            serde_json::from_slice(&out.get_output().stdout).expect("install json");
        assert_eq!(
            document["schema_version"], "stateroot.integration-health.v1",
            "{label}"
        );
        let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
        assert!(
            stderr.contains("Cloud-owned (+cloud marker)"),
            "{label}: {stderr}"
        );
        assert!(
            stderr.contains("auto-update schedule: skipped: Cloud-owned (+cloud marker)"),
            "{label}: {stderr}"
        );
        assert_eq!(
            std::fs::read(registration_path(config_home.path())).ok(),
            registration_before,
            "{label}: registration bytes must remain untouched"
        );
        assert_eq!(
            std::fs::read(heartbeat_path(config_home.path())).ok(),
            heartbeat_before,
            "{label}: heartbeat bytes must remain untouched"
        );
        for (path, body) in &sentinels {
            assert_eq!(
                std::fs::read(path)
                    .expect("sentinel still present")
                    .as_slice(),
                *body,
                "{label}: descriptor {} mutated",
                path.display()
            );
        }
        assert_settings(config_home.path(), &settings);
        assert_eq!(
            std::fs::read(&manifest_path).expect("manifest after"),
            manifest_before,
            "{label}: project manifest changed"
        );
        assert_eq!(
            std::fs::read(&data_path).expect("data after"),
            b"project-data-sentinel",
            "{label}: project data changed"
        );
    }
}

#[test]
fn cloud_owned_heartbeat_blocks_automatic_recovery_with_current_registration() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let settings = preserve_settings(config_home.path());
    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "install"])
        .assert()
        .success();
    let reg_before = std::fs::read(registration_path(config_home.path())).expect("registration");
    let cloud_exe = user_home.path().join(".local/bin/stateroot");
    std::fs::create_dir_all(cloud_exe.parent().expect("cloud parent")).expect("cloud dir");
    std::fs::write(&cloud_exe, b"cloud-binary-fixture").expect("cloud binary");
    write_cloud_heartbeat(config_home.path(), &cloud_exe);
    let beat_before = std::fs::read(heartbeat_path(config_home.path())).expect("heartbeat");

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        !stdout.contains("continuity service started")
            && !stdout.contains("re-registering continuity service"),
        "automatic recovery/rearm must not start: {stdout}"
    );
    assert!(
        stderr.contains("Cloud-owned (+cloud marker)"),
        "missing ownership note: {stderr}"
    );
    assert_eq!(
        std::fs::read(registration_path(config_home.path())).expect("registration after"),
        reg_before
    );
    assert_eq!(
        std::fs::read(heartbeat_path(config_home.path())).expect("heartbeat after"),
        beat_before
    );
    assert_settings(config_home.path(), &settings);
}

#[test]
fn explicit_service_install_migrates_cloud_owned_service_and_preserves_settings_and_data() {
    for (label, with_registration, with_heartbeat) in [
        ("registration+offline heartbeat", true, true),
        ("registration only", true, false),
        ("heartbeat-only marker", false, true),
    ] {
        let (config_home, user_home) = homes();
        let project = tempfile::tempdir().expect("project");
        init_project(config_home.path(), user_home.path(), project.path());
        let settings = preserve_settings(config_home.path());
        let expected_version =
            current_build_version(config_home.path(), user_home.path(), project.path());
        let manifest_path = project.path().join(".stateroot/manifest.json");
        let manifest_before = std::fs::read(&manifest_path).expect("manifest");
        let data_path = project.path().join(".stateroot/local/cloud-keep.txt");
        std::fs::create_dir_all(data_path.parent().expect("parent")).expect("data dir");
        std::fs::write(&data_path, b"project-data-sentinel").expect("data");

        let cloud_exe = user_home.path().join(".local/bin/stateroot");
        std::fs::create_dir_all(cloud_exe.parent().expect("cloud parent")).expect("cloud dir");
        std::fs::write(&cloud_exe, b"cloud-binary-fixture").expect("cloud binary");
        if with_registration {
            write_cloud_registration(config_home.path(), "detached", &cloud_exe);
        }
        if with_heartbeat {
            write_cloud_heartbeat(config_home.path(), &cloud_exe);
        }
        assert!(
            stateroot_core::continuity::service_cloud_owned(config_home.path()),
            "{label}: cloud ownership fixture"
        );

        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
            .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
            .args(["service", "install"])
            .assert()
            .success();
        let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
        assert!(
            stderr.contains("migrating Cloud-owned (+cloud marker) continuity service"),
            "{label}: {stderr}"
        );

        let registration_bytes =
            std::fs::read(registration_path(config_home.path())).expect("new registration");
        let registration: stateroot_core::continuity::ServiceRegistration =
            serde_json::from_slice(&registration_bytes).expect("registration schema");
        assert!(!registration.cloud_owned(), "{label}");
        assert_eq!(registration.build_version, expected_version, "{label}");
        assert!(!registration.build_version.contains("+cloud"), "{label}");
        let exe = assert_cmd::cargo::cargo_bin("stateroot");
        assert_eq!(registration.exe, exe.display().to_string(), "{label}");
        assert_eq!(
            registration.config_home,
            config_home.path().display().to_string(),
            "{label}"
        );
        assert!(
            !stateroot_core::continuity::service_cloud_owned(config_home.path()),
            "{label}: ownership is now standalone"
        );
        assert!(
            !heartbeat_path(config_home.path()).exists(),
            "{label}: old Cloud heartbeat cleared"
        );
        assert_settings(config_home.path(), &settings);
        assert_eq!(
            std::fs::read(&manifest_path).expect("manifest after"),
            manifest_before,
            "{label}"
        );
        assert_eq!(
            std::fs::read(&data_path).expect("data after"),
            b"project-data-sentinel",
            "{label}"
        );
        let status = stateroot(config_home.path(), user_home.path(), project.path())
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
            .args(["service", "status", "--json"])
            .assert()
            .success();
        let payload: serde_json::Value =
            serde_json::from_slice(&status.get_output().stdout).expect("status json");
        assert_eq!(payload["registered"], true, "{label}");
    }
}

#[test]
fn explicit_service_install_clears_cloud_heartbeat_marker_on_current_standalone_registration() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let settings = preserve_settings(config_home.path());
    let xdg = user_home.path().join("xdg");
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
        .args(["service", "install"])
        .assert()
        .success();
    let cloud_exe = user_home.path().join(".local/bin/stateroot");
    std::fs::create_dir_all(cloud_exe.parent().expect("cloud parent")).expect("cloud dir");
    std::fs::write(&cloud_exe, b"cloud-binary-fixture").expect("cloud binary");
    write_cloud_heartbeat(config_home.path(), &cloud_exe);
    assert!(stateroot_core::continuity::service_cloud_owned(
        config_home.path()
    ));

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
        .args(["service", "install"])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("migrating Cloud-owned (+cloud marker) continuity service"),
        "{stderr}"
    );
    assert!(!stateroot_core::continuity::service_cloud_owned(
        config_home.path()
    ));
    assert!(!heartbeat_path(config_home.path()).exists());
    let registration: stateroot_core::continuity::ServiceRegistration = serde_json::from_slice(
        &std::fs::read(registration_path(config_home.path())).expect("registration"),
    )
    .expect("registration schema");
    assert!(!registration.cloud_owned());
    assert_settings(config_home.path(), &settings);
}

#[test]
fn standalone_owned_registration_is_rearmed_by_install() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let settings = preserve_settings(config_home.path());
    let expected_version =
        current_build_version(config_home.path(), user_home.path(), project.path());
    let old_exe = user_home.path().join(".local/bin/old-stateroot");
    std::fs::create_dir_all(old_exe.parent().expect("old parent")).expect("old dir");
    std::fs::write(&old_exe, b"old-standalone-binary").expect("old binary");
    let registration = serde_json::json!({
        "schema_version": "stateroot.continuity-registration.v1",
        "kind": "detached",
        "installed_at": "2026-01-01T00:00:00Z",
        "detail": "standalone fixture",
        "exe": old_exe.display().to_string(),
        "config_home": config_home.path().display().to_string(),
        "exe_identity": "old-standalone-identity",
        "build_version": "0.1.10-dev.1",
    });
    std::fs::write(
        registration_path(config_home.path()),
        serde_json::to_vec_pretty(&registration).expect("json"),
    )
    .expect("write standalone registration");
    std::fs::write(
        heartbeat_path(config_home.path()),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "stateroot.continuity-heartbeat.v1",
            "pid": 0,
            "beat_at": "2020-01-01T00:00:00Z",
            "version": "0.1.10-dev.1",
            "exe": old_exe.display().to_string(),
            "config_home": config_home.path().display().to_string(),
        }))
        .expect("heartbeat json"),
    )
    .expect("write standalone heartbeat");
    std::fs::write(
        config_home.path().join("continuity-service.owner.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "stateroot.continuity-owner.v1",
            "owner": "standalone",
            "desired_state": "running",
            "config_home": config_home.path().display().to_string(),
            "exe": old_exe.display().to_string(),
        }))
        .expect("owner json"),
    )
    .expect("write standalone owner record");
    assert!(!stateroot_core::continuity::service_cloud_owned(
        config_home.path()
    ));

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("re-registering continuity service"),
        "normal standalone rearm output: {stdout}"
    );
    let registration: stateroot_core::continuity::ServiceRegistration = serde_json::from_slice(
        &std::fs::read(registration_path(config_home.path())).expect("registrations"),
    )
    .expect("registration schema");
    let exe = assert_cmd::cargo::cargo_bin("stateroot");
    assert_eq!(registration.build_version, expected_version);
    assert_eq!(registration.exe, exe.display().to_string());
    assert_eq!(
        registration.config_home,
        config_home.path().display().to_string()
    );
    assert!(!registration.cloud_owned());
    assert!(!heartbeat_path(config_home.path()).exists());
    assert_settings(config_home.path(), &settings);
}

fn owner_path(config_home: &Path) -> std::path::PathBuf {
    config_home.join("continuity-service.owner.json")
}

fn write_owner_record(config_home: &Path, owner: &str, desired: &str, exe: &Path, profile: &Path) {
    std::fs::write(
        owner_path(config_home),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "stateroot.continuity-owner.v1",
            "owner": owner,
            "desired_state": desired,
            "config_home": profile.display().to_string(),
            "exe": exe.display().to_string(),
        }))
        .expect("owner json"),
    )
    .expect("write owner record");
}

fn write_overwritten_v1_records(config_home: &Path, exe: &Path) {
    let registration = serde_json::json!({
        "schema_version": "stateroot.continuity-registration.v1",
        "kind": "detached",
        "installed_at": "2026-01-01T00:00:00Z",
        "detail": "overwritten by legacy standalone fixture",
        "exe": exe.display().to_string(),
        "config_home": config_home.display().to_string(),
        "exe_identity": "legacy-overwrite-identity",
        "build_version": "0.3.0-dev.366",
    });
    std::fs::write(
        registration_path(config_home),
        serde_json::to_vec_pretty(&registration).expect("registration json"),
    )
    .expect("write overwritten registration");
    std::fs::write(
        heartbeat_path(config_home),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "stateroot.continuity-heartbeat.v1",
            "pid": 0,
            "beat_at": "2020-01-01T00:00:00Z",
            "version": "0.3.0-dev.366",
            "exe": exe.display().to_string(),
            "config_home": config_home.display().to_string(),
        }))
        .expect("heartbeat json"),
    )
    .expect("write overwritten heartbeat");
}

fn status_json(config_home: &Path, user_home: &Path, project: &Path) -> serde_json::Value {
    let status = stateroot(config_home, user_home, project)
        .env("HOME", user_home)
        .env("XDG_CONFIG_HOME", user_home.join("xdg"))
        .args(["service", "status", "--json"])
        .assert()
        .success();
    serde_json::from_slice(&status.get_output().stdout).expect("status json")
}

#[test]
fn durable_cloud_owner_protects_overwritten_markers_and_reports_displaced() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let settings = preserve_settings(config_home.path());
    let cloud_exe = user_home.path().join(".local/bin/stateroot");
    std::fs::create_dir_all(cloud_exe.parent().expect("cloud parent")).expect("cloud dir");
    std::fs::write(&cloud_exe, b"cloud-binary-fixture").expect("cloud binary");
    let displaced_by = user_home.path().join(".cargo/bin/stateroot");
    write_overwritten_v1_records(config_home.path(), &displaced_by);
    write_owner_record(
        config_home.path(),
        "cloud",
        "running",
        &cloud_exe,
        config_home.path(),
    );
    let registration_before = std::fs::read(registration_path(config_home.path())).expect("reg");
    let heartbeat_before = std::fs::read(heartbeat_path(config_home.path())).expect("beat");
    let owner_before = std::fs::read(owner_path(config_home.path())).expect("owner");
    assert!(stateroot_core::continuity::service_cloud_owned(
        config_home.path()
    ));

    stateroot(config_home.path(), user_home.path(), project.path())
        .args(["service", "run"])
        .timeout(std::time::Duration::from_secs(10))
        .assert()
        .success()
        .stderr(predicates::str::contains("Cloud-owned"));
    for command in ["start", "restart"] {
        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["service", command])
            .assert()
            .failure()
            .stderr(predicates::str::contains("Cloud-owned"));
    }
    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
        .arg("install")
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("Cloud-owned (durable owner record"),
        "{stderr}"
    );
    assert!(stderr.contains("Cloud distribution"), "{stderr}");
    let payload = status_json(config_home.path(), user_home.path(), project.path());
    assert_eq!(payload["owner"], "cloud");
    assert_eq!(payload["ownership_status"], "displaced");
    assert!(payload["recovery"]
        .as_str()
        .expect("recovery")
        .contains("Cloud distribution"));
    assert_eq!(
        std::fs::read(registration_path(config_home.path())).expect("reg after"),
        registration_before
    );
    assert_eq!(
        std::fs::read(heartbeat_path(config_home.path())).expect("beat after"),
        heartbeat_before
    );
    assert_eq!(
        std::fs::read(owner_path(config_home.path())).expect("owner after"),
        owner_before
    );
    assert_settings(config_home.path(), &settings);

    let migrated = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
        .args(["service", "install"])
        .assert()
        .success();
    let migrate_err = String::from_utf8(migrated.get_output().stderr.clone()).expect("utf8");
    assert!(
        migrate_err.contains("migrating Cloud-owned (durable owner record"),
        "{migrate_err}"
    );
    let owner: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner["owner"], "standalone");
    assert_eq!(owner["desired_state"], "running");
    assert_eq!(
        owner["config_home"],
        config_home.path().display().to_string()
    );
    assert!(!stateroot_core::continuity::service_cloud_owned(
        config_home.path()
    ));
    assert_settings(config_home.path(), &settings);
}

#[test]
fn missing_evidence_and_wrong_profile_stay_unknown_without_automatic_repair() {
    for (label, write_wrong_profile, same_exe) in [
        ("missing evidence", false, false),
        (
            "matching executable without ownership evidence",
            false,
            true,
        ),
        ("wrong profile", true, false),
    ] {
        let (config_home, user_home) = homes();
        let project = tempfile::tempdir().expect("project");
        init_project(config_home.path(), user_home.path(), project.path());
        let settings = preserve_settings(config_home.path());
        let legacy_exe = if same_exe {
            assert_cmd::cargo::cargo_bin("stateroot")
        } else {
            user_home.path().join("legacy-stateroot")
        };
        write_overwritten_v1_records(config_home.path(), &legacy_exe);
        if write_wrong_profile {
            write_owner_record(
                config_home.path(),
                "cloud",
                "running",
                &legacy_exe,
                Path::new("/other/profile"),
            );
        }
        let registration_before =
            std::fs::read(registration_path(config_home.path())).expect("registration");
        let heartbeat_before =
            std::fs::read(heartbeat_path(config_home.path())).expect("heartbeat");
        let owner_before = std::fs::read(owner_path(config_home.path())).ok();

        stateroot(config_home.path(), user_home.path(), project.path())
            .args(["service", "run"])
            .timeout(std::time::Duration::from_secs(10))
            .assert()
            .success()
            .stderr(predicates::str::contains("ownership unknown"));
        let out = stateroot(config_home.path(), user_home.path(), project.path())
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
            .arg("install")
            .assert()
            .success();
        let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
        assert!(
            stderr.contains("ownership unknown") || stderr.contains("Ownership is unknown"),
            "{label}: {stderr}"
        );
        let payload = status_json(config_home.path(), user_home.path(), project.path());
        assert_eq!(payload["owner"], "unknown", "{label}");
        assert_eq!(payload["ownership_status"], "unknown", "{label}");
        assert!(
            payload["recovery"]
                .as_str()
                .expect("recovery")
                .contains("owner distribution"),
            "{label}: {payload}"
        );
        assert_eq!(
            std::fs::read(registration_path(config_home.path())).expect("reg after"),
            registration_before,
            "{label}"
        );
        assert_eq!(
            std::fs::read(heartbeat_path(config_home.path())).expect("beat after"),
            heartbeat_before,
            "{label}"
        );
        assert_eq!(
            std::fs::read(owner_path(config_home.path())).ok(),
            owner_before,
            "{label}"
        );
        assert_settings(config_home.path(), &settings);

        let recovered = stateroot(config_home.path(), user_home.path(), project.path())
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
            .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
            .args(["service", "install"])
            .assert()
            .success();
        let recover_err = String::from_utf8(recovered.get_output().stderr.clone()).expect("utf8");
        assert!(
            recover_err.contains("migrating continuity service ownership unknown"),
            "{label}: {recover_err}"
        );
        let owner: serde_json::Value =
            serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
                .expect("owner json");
        assert_eq!(owner["owner"], "standalone", "{label}");
        assert_eq!(
            owner["config_home"],
            config_home.path().display().to_string(),
            "{label}"
        );
    }
}

#[test]
fn explicit_stop_survives_automatic_install_repair_and_stale_run() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let settings = preserve_settings(config_home.path());
    let cli = || {
        let mut command = stateroot(config_home.path(), user_home.path(), project.path());
        command
            .env("HOME", user_home.path())
            .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
            .env("WSL_DISTRO_NAME", "Ubuntu-Fixture");
        command
    };
    cli().args(["service", "install"]).assert().success();
    cli().args(["service", "stop"]).assert().success();
    let owner_after_stop: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner_after_stop["owner"], "standalone");
    assert_eq!(owner_after_stop["desired_state"], "stopped");
    let registration_before =
        std::fs::read(registration_path(config_home.path())).expect("registration");

    cli()
        .args(["service", "run"])
        .timeout(std::time::Duration::from_secs(10))
        .assert()
        .success()
        .stderr(predicates::str::contains("explicit intent"));
    assert!(
        !heartbeat_path(config_home.path()).exists(),
        "stale run must not rewrite a heartbeat after explicit stop"
    );
    let out = cli().arg("install").assert().success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(stderr.contains("explicit intent"), "{stderr}");
    let owner_after_auto: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner_after_auto["desired_state"], "stopped");
    assert_eq!(
        std::fs::read(registration_path(config_home.path())).expect("registration after auto"),
        registration_before
    );
    let payload = status_json(config_home.path(), user_home.path(), project.path());
    assert_eq!(payload["desired_state"], "stopped");
    assert_settings(config_home.path(), &settings);

    cli().args(["service", "start"]).assert().success();
    let owner_after_start: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner_after_start["desired_state"], "running");
}

#[test]
fn confirmed_standalone_upgrade_rearms_with_durable_owner_record() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    let expected_version =
        current_build_version(config_home.path(), user_home.path(), project.path());
    let old_exe = user_home.path().join(".local/bin/old-stateroot");
    std::fs::create_dir_all(old_exe.parent().expect("old parent")).expect("old dir");
    std::fs::write(&old_exe, b"old-standalone-binary").expect("old binary");
    write_overwritten_v1_records(config_home.path(), &old_exe);
    write_owner_record(
        config_home.path(),
        "standalone",
        "running",
        &old_exe,
        config_home.path(),
    );

    let out = stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(
        stdout.contains("re-registering continuity service"),
        "{stdout}"
    );
    let registration: stateroot_core::continuity::ServiceRegistration = serde_json::from_slice(
        &std::fs::read(registration_path(config_home.path())).expect("registration"),
    )
    .expect("registration schema");
    assert_eq!(registration.build_version, expected_version);
    let owner: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner["owner"], "standalone");
    assert_eq!(owner["desired_state"], "running");
}

#[test]
fn new_install_without_any_service_evidence_writes_standalone_owner() {
    let (config_home, user_home) = homes();
    let project = tempfile::tempdir().expect("project");
    init_project(config_home.path(), user_home.path(), project.path());
    assert!(!owner_path(config_home.path()).exists());
    stateroot(config_home.path(), user_home.path(), project.path())
        .env("HOME", user_home.path())
        .env("XDG_CONFIG_HOME", user_home.path().join("xdg"))
        .env("WSL_DISTRO_NAME", "Ubuntu-Fixture")
        .args(["service", "install"])
        .assert()
        .success();
    let owner: serde_json::Value =
        serde_json::from_slice(&std::fs::read(owner_path(config_home.path())).expect("owner"))
            .expect("owner json");
    assert_eq!(owner["schema_version"], "stateroot.continuity-owner.v1");
    assert_eq!(owner["owner"], "standalone");
    assert_eq!(owner["desired_state"], "running");
    assert_eq!(
        owner["config_home"],
        config_home.path().display().to_string()
    );
}

/// Whether the spawned child has exited (test-local reaping probe).
fn service_pid_gone(child: &mut Child) -> bool {
    child.try_wait().expect("wait").is_some()
}
