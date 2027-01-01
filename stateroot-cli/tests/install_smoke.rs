//! WS3 C7 — install/upgrade smoke against the real installer in isolated
//! homes: no pre-existing project, one and multiple harnesses, no harness
//! CLI, missing projections, interrupted update journal. Asserts exact
//! artifact identity (hook commands reference the tested binary) and the
//! typed `install --json` / `doctor --json` contracts.

// Each test binary includes this module but uses a subset of its helpers.
#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use support::stateroot;
use tempfile::TempDir;

fn homes() -> (TempDir, TempDir, TempDir) {
    (
        tempfile::tempdir().expect("config home"),
        tempfile::tempdir().expect("user home"),
        tempfile::tempdir().expect("cwd"),
    )
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

fn doctor_json(config_home: &Path, user_home: &Path, cwd: &Path) -> serde_json::Value {
    let out = stateroot(config_home, user_home, cwd)
        .args(["doctor", "--json"])
        .assert()
        .success();
    serde_json::from_slice(&out.get_output().stdout).expect("doctor json")
}

fn health_row<'a>(doc: &'a serde_json::Value, harness: &str) -> &'a serde_json::Value {
    doc["harnesses"]
        .as_array()
        .expect("harnesses")
        .iter()
        .find(|h| h["harness"] == harness)
        .unwrap_or_else(|| panic!("no health row for {harness}: {doc}"))
}

#[test]
fn buddy_profiles_keep_native_mail_and_prompt_evidence_separate() {
    use serde_json::{json, Value};
    use stateroot_core::peers::Mailbox;
    let (config, home, project) = homes();
    let work = home.path().join(".workbuddy-ai");
    let code = home.path().join(".codebuddy");
    let id = uuid::Uuid::now_v7().to_string();
    for dir in [&work, &code] {
        std::fs::create_dir(dir).unwrap();
    }
    let cli = |profile: &Path| {
        let mut c = stateroot(config.path(), home.path(), project.path());
        c.env("WORKBUDDY_CONFIG_DIR", &work)
            .env("CODEBUDDY_CONFIG_DIR", profile)
            .env("CODEBUDDY_SESSION_ID", &id)
            .env_remove("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
            .env_remove("CODEX_THREAD_ID");
        c
    };
    let doctor = |profile: &Path| -> Value {
        let result = cli(profile).args(["doctor", "--json"]).assert().success();
        serde_json::from_slice(&result.get_output().stdout).unwrap()
    };
    cli(&work).arg("init").assert().success();
    cli(&work).arg("install").assert().success();
    cli(&work)
        .args(["resume", "--harness", "codebuddy"])
        .assert()
        .success();
    let initial = doctor(&work);
    let c = &initial["conversation"];
    assert_eq!(c["harness"], "workbuddy");
    assert!(c["peer"].is_string() && c["explicit_resume"].is_string());
    assert!(c["last_capture"].is_null() && c["hook_delivery"].is_null());
    assert_eq!(c["workbuddy"]["idle_wake_verified"], false);
    cli(&work)
        .args(["peer", "join", "--harness", "codebuddy", "--session", &id])
        .assert()
        .failure();
    cli(&work)
        .args(["hook", "session_start", "--harness", "codebuddy"])
        .write_stdin(json!({"session_id":id,"hook_event_name":"SessionStart"}).to_string())
        .assert()
        .success();
    // Resume can already have delivered the digest. A start never invents
    // an observation just to make the conversation appear active.
    assert!(doctor(&work)["conversation"]["last_capture"].is_null());
    let mail = Mailbox::open(project.path()).unwrap();
    let sender = mail.join("codex", "sender").unwrap();
    let address = c["peer"].as_str().unwrap();
    mail.ask(&sender, address, "desktop-only", uuid::Uuid::now_v7())
        .unwrap();
    // Same UUID, genuinely separate CodeBuddy profile. A stale desktop
    // variable inherited by the editor must not redirect its prompt.
    cli(&code)
        .args(["resume", "--harness", "codebuddy"])
        .assert()
        .success();
    let hook = |profile: &Path, extra: Value| {
        let mut data = json!({"hook_event_name":"UserPromptSubmit","cwd":project.path(),
            "prompt":"fixture","generation_id":uuid::Uuid::now_v7().to_string()});
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let output = cli(profile)
            .args(["hook", "user_prompt_submit", "--harness", "codebuddy"])
            .write_stdin(data.to_string())
            .assert()
            .success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    };
    assert!(!hook(&code, json!({"session_id":id})).contains("desktop-only"));
    let other = doctor(&code);
    assert_eq!(other["conversation"]["harness"], "codebuddy");
    assert_ne!(other["conversation"]["peer"], address);
    assert!(other["conversation"]["last_capture"].is_string());
    cli(&work)
        .args([
            "peer",
            "inbox",
            "--as",
            other["conversation"]["peer"].as_str().unwrap(),
        ])
        .assert()
        .failure();
    assert!(doctor(&work)["conversation"]["last_capture"].is_null());
    assert!(
        !hook(&work, json!({"agent_id":"child","parent_session_id":id})).contains("desktop-only")
    );
    let sibling = uuid::Uuid::now_v7().to_string();
    assert!(!hook(&work, json!({"sessionId":sibling})).contains("desktop-only"));
    assert!(mail.session_peer("workbuddy", &sibling).unwrap().is_some());
    assert!(hook(&work, json!({})).contains("desktop-only"));
    assert!(!hook(&work, json!({"session_id":id})).contains("desktop-only"));
    let after = doctor(&work);
    let current = &after["conversation"];
    assert_eq!(current["peer"], address);
    assert!(current["hook_delivery"].is_string() && current["last_capture"].is_string());
    assert_eq!(current["workbuddy"]["separate_codebuddy_peer"], true);
    assert_eq!(
        health_row(&after["integrations"], "workbuddy")["status"],
        "observed_working"
    );
    cli(&work)
        .args(["resume", "--harness", "workbuddy", "--session", &sibling])
        .assert()
        .failure();
}

#[test]
fn buddy_repair_respects_active_profile_foreign_settings_and_exclusions() {
    use serde_json::json;
    let (config, home, project) = homes();
    let root = home.path().join("custom desktop");
    let code = home.path().join(".codebuddy");
    let legacy = home.path().join(".workbuddy");
    let modern = home.path().join(".workbuddy-ai");
    let path = root.join("settings.json");
    let cli = || {
        let mut c = stateroot(config.path(), home.path(), project.path());
        c.env("WORKBUDDY_CONFIG_DIR", &root)
            .env("CODEBUDDY_CONFIG_DIR", &root)
            .env_remove("CODEBUDDY_SESSION_ID");
        c
    };
    for dir in [&legacy, &code, &root, &modern] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(legacy.join("settings.json"), "{\"legacy\":true}").unwrap();
    let install = || {
        let out = cli().args(["install", "--json"]).assert().success();
        serde_json::from_slice::<serde_json::Value>(&out.get_output().stdout).unwrap()
    };
    install();
    let instructions = std::fs::read_to_string(root.join("CODEBUDDY.md")).unwrap();
    assert!(instructions.contains("resume --harness workbuddy --prompt-stdin"));
    assert!(!std::fs::read_to_string(code.join("CODEBUDDY.md"))
        .unwrap()
        .contains("resume --harness workbuddy"));
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::write(modern.join("settings.json"), &original).unwrap();
    let mut old: serde_json::Value =
        serde_json::from_str(&original.replace("--harness workbuddy", "--harness codebuddy"))
            .unwrap();
    old["custom"] = json!(42);
    old["hooks"]["UserPromptSubmit"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"command","command":"user-tool"}));
    std::fs::write(&path, old.to_string()).unwrap();
    let before = cli().args(["doctor", "--json"]).assert().success();
    let doc: serde_json::Value = serde_json::from_slice(&before.get_output().stdout).unwrap();
    assert_eq!(
        health_row(&doc["integrations"], "workbuddy")["hooks"]["state"],
        "missing"
    );
    assert_eq!(health_row(&install(), "workbuddy")["status"], "configured");
    let fixed = read_json(&path);
    assert_eq!(fixed["custom"], 42);
    assert_eq!(
        fixed["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "user-tool"
    );
    assert_eq!(fixed.to_string().matches("--harness workbuddy").count(), 11);
    assert!(!fixed.to_string().contains("--harness codebuddy"));
    assert!(read_json(&code.join("settings.json"))
        .to_string()
        .contains("--harness codebuddy"));
    assert_eq!(
        std::fs::read_to_string(legacy.join("settings.json")).unwrap(),
        "{\"legacy\":true}"
    );
    assert_eq!(
        std::fs::read_to_string(modern.join("settings.json")).unwrap(),
        original
    );
    let files = [
        path.clone(),
        root.join("mcp.json"),
        root.join("skills/stateroot/SKILL.md"),
        root.join("CODEBUDDY.md"),
    ];
    let snapshot = || {
        files
            .iter()
            .map(|f| std::fs::read(f).unwrap())
            .collect::<Vec<_>>()
    };
    let baseline = snapshot();
    install();
    assert_eq!(snapshot(), baseline);
    let disabled = json!({"disableAllHooks":true,"hooks":{}});
    let mcp = json!({"mcpServers":{"stateroot":{"disabled":true},"user":{"command":"user-tool"}}});
    std::fs::write(&path, disabled.to_string()).unwrap();
    std::fs::write(root.join("mcp.json"), mcp.to_string()).unwrap();
    let disabled_doc = install();
    assert_ne!(
        health_row(&disabled_doc, "workbuddy")["status"],
        "observed_working"
    );
    assert_eq!(read_json(&path), disabled);
    assert_eq!(read_json(&root.join("mcp.json")), mcp);
    let mut cfg = stateroot_core::config::load_config(config.path()).unwrap();
    cfg.excluded_harnesses.push("workbuddy".into());
    stateroot_core::config::save_config(config.path(), &cfg).unwrap();
    std::fs::write(&path, "{}").unwrap();
    let before = snapshot();
    install();
    assert_eq!(snapshot(), before);
    cli().arg("init").assert().success();
    cli()
        .args(["hook", "user_prompt_submit", "--harness", "codebuddy"])
        .write_stdin(
            json!({"cwd":project.path(),"session_id":"excluded","prompt":"excluded"}).to_string(),
        )
        .assert()
        .success()
        .stdout("");
    let mail = stateroot_core::peers::Mailbox::open(project.path()).unwrap();
    assert!(mail
        .session_peer("workbuddy", "excluded")
        .unwrap()
        .is_none());
    assert!(mail
        .session_peer("codebuddy", "excluded")
        .unwrap()
        .is_none());
}

#[test]
fn workbuddy_legacy_install_and_native_profile_precedence() {
    use serde_json::json;
    use stateroot_core::peers::Mailbox;
    let (config, home, project) = homes();
    let modern = home.path().join(".workbuddy-ai");
    let legacy = home.path().join(".workbuddy");
    let code = home.path().join(".codebuddy");
    let session = uuid::Uuid::now_v7().to_string();
    let cli = || {
        let mut c = stateroot(config.path(), home.path(), project.path());
        c.env_remove("WORKBUDDY_CONFIG_DIR")
            .env_remove("CODEBUDDY_CONFIG_DIR")
            .env_remove("CODEBUDDY_SESSION_ID");
        c
    };
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("settings.json"), "{\"original\":true}").unwrap();
    cli().arg("install").assert().success();
    let settings = std::fs::read_to_string(legacy.join("settings.json")).unwrap();
    assert_eq!(settings.matches("--harness workbuddy").count(), 11);
    assert!(!modern.exists());
    assert!(legacy.join("skills/stateroot/SKILL.md").is_file());
    std::fs::create_dir_all(
        home.path()
            .join("AppData/Local/Programs/WorkBuddyAI/versions"),
    )
    .unwrap();
    cli().arg("install").assert().success();
    assert!(modern.join("settings.json").is_file());
    assert_eq!(
        std::fs::read_to_string(legacy.join("settings.json")).unwrap(),
        settings
    );
    cli().arg("init").assert().success();
    let mail = Mailbox::open(project.path()).unwrap();
    // No profile variables from a legacy launcher. Use only an exact
    // existing transcript under the owning profile, never the UUID alone.
    for (root, expected) in [(&modern, "workbuddy"), (&code, "codebuddy")] {
        let path = root.join("projects/demo").join(format!("{session}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        let mut c = cli();
        if expected == "codebuddy" {
            c.env("WORKBUDDY_CONFIG_DIR", &modern)
                .env("CODEBUDDY_CONFIG_DIR", &modern);
        }
        c.args(["hook","user_prompt_submit","--harness","codebuddy"])
            .write_stdin(json!({"cwd":project.path(),"session_id":session,"transcript_path":path,"prompt":"native fixture"}).to_string())
            .assert().success();
        assert!(mail.session_peer(expected, &session).unwrap().is_some());
        if expected == "workbuddy" {
            assert!(mail.session_peer("codebuddy", &session).unwrap().is_none());
        }
    }
}

#[test]
fn install_with_no_harnesses_is_honest_and_empty() {
    let (config_home, user_home, cwd) = homes();
    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    // The bundled dot skill is seeded on every install and self-detects;
    // it is a configured local skill, not a connected runtime.
    assert!(stdout.contains("Installed for: dot"), "stdout: {stdout}");

    // Machine mode: no harness binary exists anywhere, so NOTHING may be
    // observed-working and every row must show the binary missing. Marker
    // (config-leftover) detection is deliberate product behavior — a row
    // may read configured from markers alone, but never working.
    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .args(["install", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let doc: serde_json::Value = serde_json::from_str(&stdout).expect("typed document");
    assert_eq!(doc["schema_version"], "stateroot.integration-health.v1");
    let rows = doc["harnesses"].as_array().expect("rows");
    assert!(
        rows.iter().any(|r| r["harness"] == "dot"),
        "the bundled dot skill row: {rows:?}"
    );
    for row in rows {
        assert_ne!(row["status"], "observed_working", "{row}");
        assert_eq!(row["binary"]["state"], "missing", "{row}");
        assert!(
            row["last_delivery"].is_null() && row["last_capture"].is_null(),
            "{row}"
        );
    }
}

#[test]
fn install_wires_one_harness_and_reports_configured_not_observed() {
    let (config_home, user_home, cwd) = homes();
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect("marker");

    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .arg("install")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("Installed for: cursor"), "stdout: {stdout}");

    // Exact artifact identity: hooks reference THIS binary, canonicalized —
    // never a bare name and never a stale target cache.
    let exe = std::fs::canonicalize(assert_cmd::cargo::cargo_bin("stateroot")).expect("exe");
    let hooks = read_json(&user_home.path().join(".cursor/hooks.json"));
    let command = hooks["hooks"]["sessionStart"][0]["command"]
        .as_str()
        .expect("hook command");
    assert!(command.ends_with(" hook session_start --harness cursor"));
    let binary = stateroot_core::harness_install::health::binary_of_command(command)
        .expect("managed executable");
    assert_eq!(
        std::fs::canonicalize(binary).expect("hook binary on disk"),
        exe
    );
    // MCP + instruction block + skill entrypoint.
    // The MCP entry is the stdio bridge on PATH (bare `stateroot`) — the
    // hook configs are what pin the exact tested binary.
    let mcp = read_json(&user_home.path().join(".cursor/mcp.json"));
    assert_eq!(mcp["mcpServers"]["stateroot"]["command"], "stateroot");
    assert_eq!(mcp["mcpServers"]["stateroot"]["args"][0], "mcp-stdio");
    let block = std::fs::read_to_string(user_home.path().join(".cursor/AGENTS.md")).expect("block");
    assert!(block.contains("<!-- stateroot:begin -->"));
    assert!(user_home
        .path()
        .join(".agents/skills/stateroot/SKILL.md")
        .is_file());

    // Typed truth: configured, never observed-working before any session.
    let doc = doctor_json(config_home.path(), user_home.path(), cwd.path());
    let row = health_row(&doc["integrations"], "cursor");
    assert_eq!(row["status"], "configured");
    assert_eq!(row["hooks"]["state"], "ok");
    assert_eq!(row["mcp"]["state"], "ok");
    assert_eq!(row["instructions"]["state"], "ok");
    assert_eq!(row["skills"]["state"], "ok");
    assert!(row["last_capture"].is_null());
}

#[test]
fn install_wires_multiple_harnesses() {
    let (config_home, user_home, cwd) = homes();
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect("cursor marker");
    std::fs::create_dir_all(user_home.path().join(".kimi-code")).expect("kimi marker");

    stateroot(config_home.path(), user_home.path(), cwd.path())
        .arg("install")
        .assert()
        .success();

    let kimi_toml_path = user_home.path().join(".kimi-code/config.toml");
    let kimi_toml = std::fs::read_to_string(&kimi_toml_path).expect("kimi config.toml");
    // Parse the generated TOML with the production health parser — the
    // command on native Windows is an escaped, absolute stateroot.exe path,
    // so a bare-substring search is wrong; the decoded command is what the
    // harness actually runs.
    let commands = stateroot_core::harness_install::health::extract_hook_commands(
        &kimi_toml_path,
        stateroot_core::harness_install::registry::HookFormat::TomlHooks,
    );
    assert!(
        !commands.is_empty(),
        "kimi toml registers stateroot hooks: {kimi_toml}"
    );
    let session_start = commands
        .iter()
        .find(|command| command.contains("hook session_start"))
        .unwrap_or_else(|| panic!("a session_start hook: {commands:?}"));
    assert!(
        session_start.ends_with("--harness kimi-code"),
        "the session_start hook binds kimi-code: {session_start}"
    );
    // The binary must BE the tested binary — Path identity, never a
    // substring of it.
    let binary = stateroot_core::harness_install::health::binary_of_command(session_start)
        .expect("hook binary");
    let exe = std::fs::canonicalize(assert_cmd::cargo::cargo_bin("stateroot")).expect("exe");
    let hook_exe = std::fs::canonicalize(Path::new(&binary)).expect("hook binary resolves on disk");
    assert_eq!(
        hook_exe,
        exe,
        "hook binary is the tested binary: {binary} vs {}",
        exe.display()
    );
    let doc = doctor_json(config_home.path(), user_home.path(), cwd.path());
    for id in ["cursor", "kimi-code"] {
        let row = health_row(&doc["integrations"], id);
        assert_eq!(row["status"], "configured", "{id}: {row}");
        assert_eq!(row["hooks"]["state"], "ok", "{id}: {row}");
    }
}

#[test]
fn missing_projection_is_specific_and_navigable() {
    let (config_home, user_home, cwd) = homes();
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect("marker");
    stateroot(config_home.path(), user_home.path(), cwd.path())
        .arg("install")
        .assert()
        .success();

    // The skill projection vanishes (user cleanup, sync conflict, …) —
    // health must name the component and the repair.
    std::fs::remove_dir_all(user_home.path().join(".agents/skills/stateroot")).expect("rm skill");
    let doc = doctor_json(config_home.path(), user_home.path(), cwd.path());
    let row = health_row(&doc["integrations"], "cursor");
    assert_eq!(row["skills"]["state"], "missing", "{row}");
    assert_eq!(row["status"], "missing", "{row}");
    assert!(
        row["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .any(|p| p.as_str().unwrap_or("").contains("skills")),
        "{row}"
    );
    assert!(
        row["repair"]
            .as_array()
            .expect("repair")
            .iter()
            .any(|r| r.as_str() == Some("stateroot install")),
        "{row}"
    );
}

#[test]
fn interrupted_update_journal_surfaces_with_repair() {
    let (config_home, user_home, cwd) = homes();
    std::fs::write(
        config_home.path().join("update-journal.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "from_version": "0.2.5",
            "to_version": "v0.2.6",
            "started_at": "2026-10-09T01:02:03Z",
            "status": "in_progress"
        }))
        .expect("json"),
    )
    .expect("journal");

    let doc = doctor_json(config_home.path(), user_home.path(), cwd.path());
    assert_eq!(doc["schema_version"], "stateroot.doctor.v1");
    let check = doc["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|c| c["label"] == "self-update")
        .expect("self-update check");
    assert_eq!(check["ok"], false);
    assert_eq!(check["repair"], "stateroot self-update");

    // Human output keeps working and names the repair.
    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .arg("doctor")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert!(stdout.contains("update interrupted"), "stdout: {stdout}");
    assert!(stdout.contains("stateroot self-update"), "stdout: {stdout}");
}

#[test]
fn install_json_keeps_stdout_clean_and_reports_on_stderr() {
    let (config_home, user_home, cwd) = homes();
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect("marker");
    let out = stateroot(config_home.path(), user_home.path(), cwd.path())
        .args(["install", "--json"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let doc: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is pure JSON");
    assert_eq!(doc["schema_version"], "stateroot.integration-health.v1");
    let row = health_row(&doc, "cursor");
    assert_eq!(row["status"], "configured");
    // Human progress moved to stderr.
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    assert!(stderr.contains("Installed for: cursor"), "stderr: {stderr}");
}

/// Telemetry spool observer (dev builds emit nothing unless forced).
fn telemetry_events(config_home: &Path) -> Vec<serde_json::Value> {
    let spool = config_home.join("local/telemetry/spool");
    let Ok(entries) = std::fs::read_dir(&spool) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect()
}

fn install_forced(
    config_home: &Path,
    user_home: &Path,
    cwd: &Path,
    args: &[&str],
) -> assert_cmd::Command {
    let mut cmd = stateroot(config_home, user_home, cwd);
    cmd.env("STATEROOT_TELEMETRY_FORCE", "1").args(args);
    cmd
}

#[test]
fn integration_telemetry_is_success_only_and_the_document_carries_the_outcome() {
    let (config_home, user_home, cwd) = homes();
    std::fs::create_dir_all(user_home.path().join(".cursor")).expect("cursor marker");
    // Break cursor's hook registration: hooks.json as a DIRECTORY makes the
    // write fail — a partial integration.
    std::fs::create_dir_all(user_home.path().join(".cursor/hooks.json")).expect("dir hooks.json");

    // Human mode: the partial install bails; machine mode: succeeds as a
    // command but the typed document carries the explicit failure.
    install_forced(
        config_home.path(),
        user_home.path(),
        cwd.path(),
        &["install"],
    )
    .assert()
    .failure();
    let out = install_forced(
        config_home.path(),
        user_home.path(),
        cwd.path(),
        &["install", "--json"],
    )
    .assert()
    .success();
    let doc: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("typed document");
    assert!(
        doc["install"]["failed"]
            .as_array()
            .expect("failed")
            .iter()
            .any(|h| h == "cursor"),
        "the partial failure is explicit in the document: {doc}"
    );
    assert_eq!(doc["install"]["cli_only"], false);

    // Success-only telemetry: NO integration_completed event may exist for
    // the failed passes.
    let events = telemetry_events(config_home.path());
    assert!(
        events.iter().all(|e| e["event"] != "integration_completed"),
        "a partial install never emits success telemetry: {events:?}"
    );

    // Positive control: repair the fixture, install again — exactly one
    // success event.
    std::fs::remove_dir_all(user_home.path().join(".cursor/hooks.json")).expect("unbreak");
    install_forced(
        config_home.path(),
        user_home.path(),
        cwd.path(),
        &["install"],
    )
    .assert()
    .success();
    let events = telemetry_events(config_home.path());
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "integration_completed")
            .count(),
        1,
        "exactly one success event after the repaired full install: {events:?}"
    );
    // …and the typed document now records a clean outcome.
    let out = install_forced(
        config_home.path(),
        user_home.path(),
        cwd.path(),
        &["install", "--json"],
    )
    .assert()
    .success();
    let doc: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("typed document");
    assert_eq!(
        doc["install"]["failed"].as_array().expect("failed").len(),
        0
    );
    assert!(
        doc["install"]["configured"]
            .as_array()
            .expect("configured")
            .iter()
            .any(|h| h == "cursor"),
        "{doc}"
    );
}

#[test]
fn no_agent_machine_is_an_explicit_cli_only_outcome() {
    let (config_home, user_home, cwd) = homes();
    let out = install_forced(
        config_home.path(),
        user_home.path(),
        cwd.path(),
        &["install", "--json"],
    )
    .assert()
    .success();
    let doc: serde_json::Value =
        serde_json::from_slice(&out.get_output().stdout).expect("typed document");
    assert_eq!(doc["install"]["cli_only"], true, "{doc}");
    assert_eq!(
        doc["install"]["failed"].as_array().expect("failed").len(),
        0
    );
    // CLI-only is NOT agent readiness: no integration_completed event.
    let events = telemetry_events(config_home.path());
    assert!(
        events.iter().all(|e| e["event"] != "integration_completed"),
        "a no-agent install is not an integration success: {events:?}"
    );
}

#[test]
fn desktop_session_evidence_is_scoped_and_resume_preserves_exact_mail() {
    use serde_json::{json, Value};
    use stateroot_core::peers::Mailbox;
    let (config, home, dir) = homes();
    let other = TempDir::new().unwrap();
    let project = dir.path();
    let id = "981bf247-f9ad-4a39-9a1b-a5b0548c1631";
    let sibling = "981bf247-f9ad-4a39-9a1b-a5b0548c1632";
    std::fs::create_dir(home.path().join(".codex")).unwrap();
    let wb = home.path().join(".workbuddy-ai");
    std::fs::create_dir_all(&wb).unwrap();
    std::fs::write(wb.join("settings.json"), r#"{"keep":true}"#).unwrap();
    std::fs::create_dir_all(
        home.path()
            .join("AppData/Local/Packages/OpenAI.Codex_2p2nqsd0c76g0"),
    )
    .unwrap();
    let mut_cmd = |config: &Path, thread: &str| {
        let mut c = stateroot(config, home.path(), project);
        c.env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "codex_work_desktop")
            .env("CODEX_THREAD_ID", thread)
            .env("CODEX_HOME", home.path().join(".codex"))
            .env("CODEBUDDY_CONFIG_DIR", &wb)
            .env("WORKBUDDY_CONFIG_DIR", &wb);
        c
    };
    mut_cmd(config.path(), id).arg("init").assert().success();
    mut_cmd(config.path(), id).arg("install").assert().success();
    assert_eq!(
        read_json(&wb.join("mcp.json"))["mcpServers"]["stateroot"]["args"][0],
        "mcp-stdio"
    );
    let mut workbuddy = mut_cmd(config.path(), id);
    let resume = workbuddy
        .env_remove("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
        .env("CODEBUDDY_SESSION_ID", sibling)
        .args(["resume", "--harness", "workbuddy"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&resume.get_output().stdout).contains(sibling));
    let settings = read_json(&wb.join("settings.json"));
    assert_eq!(settings["keep"], true);
    assert!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("--harness workbuddy")
    );
    let doctor = |cfg: &Path, thread: &str| -> Value {
        let r = mut_cmd(cfg, thread).args(["doctor", "--json"]).assert();
        serde_json::from_slice(&r.get_output().stdout).unwrap()
    };
    mut_cmd(config.path(), id)
        .args(["resume", "--harness", "codex", "--prompt-stdin"])
        .write_stdin("fixture question")
        .assert()
        .success();
    let first = doctor(config.path(), id);
    let c = &first["conversation"];
    assert_eq!(c["harness"], "chatgpt-work");
    assert!(
        c["hook_delivery"].is_null()
            && c["explicit_resume"].is_string()
            && c["last_capture"].is_string()
    );
    let mailbox = Mailbox::open(project).unwrap();
    let sender = mailbox.join("codex", "sender").unwrap();
    mailbox
        .ask(
            &sender,
            c["peer"].as_str().unwrap(),
            "addressed-once",
            uuid::Uuid::now_v7(),
        )
        .unwrap();
    let resume = |thread: &str| {
        let result = mut_cmd(config.path(), thread)
            .arg("resume")
            .assert()
            .success();
        String::from_utf8_lossy(&result.get_output().stdout).into_owned()
    };
    assert!(!resume(sibling).contains("addressed-once"));
    assert!(resume(id).contains("addressed-once"));
    assert!(!resume(id).contains("addressed-once"));
    mut_cmd(config.path(), id)
        .args(["resume", "--session", sibling])
        .assert()
        .failure();
    mut_cmd(config.path(), sibling)
        .args(["hook", "user_prompt_submit", "--harness", "codex"])
        .write_stdin(json!({"session_id":sibling,"cwd":project,"prompt":"hello"}).to_string())
        .assert()
        .success();
    let current = doctor(config.path(), sibling);
    assert!(current["conversation"]["hook_delivery"].is_string());
    assert_ne!(
        health_row(&current["integrations"], "codex")["status"],
        "observed_working"
    );
    let elsewhere = doctor(other.path(), sibling);
    assert!(elsewhere["conversation"]["hook_delivery"].is_null());
    assert!(elsewhere["conversation"]["last_capture"].is_null());
    assert_ne!(
        health_row(&elsewhere["integrations"], "chatgpt-work")["status"],
        "observed_working"
    );
}
